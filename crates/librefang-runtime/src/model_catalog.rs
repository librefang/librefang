//! Model catalog — registry of known models with metadata, pricing, and auth detection.
//!
//! Provides a comprehensive catalog of 130+ builtin models across 28 providers,
//! with alias resolution, auth status detection, and pricing lookups.

use librefang_types::agent::ModelConfig;
use librefang_types::inference_params::{
    resolve_inference_params, KnownLimit, ResolvedInferenceParams,
};
use librefang_types::model_catalog::{
    AliasesCatalogFile, AuthStatus, EffectiveCapabilities, EffectiveLimits, LimitSource,
    ModelCatalogEntry, ModelCatalogFile, ModelOverrides, ModelTier, ProviderCatalogToml,
    ProviderInfo, VisionSupport,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};
use tracing::warn;

const OPENROUTER_BUILD_SNAPSHOT: &str = include_str!("../openrouter-models.snapshot.json");
pub const OPENROUTER_MODEL_CATALOG_TTL: Duration = Duration::from_secs(15 * 60);

/// The model catalog — registry of all known models and providers.
///
/// `Clone` is required by the kernel's `ArcSwap<ModelCatalog>` storage
/// (#3384): writes use the RCU pattern (clone snapshot → mutate → store)
/// so the structurally-large catalog (130+ models × 28 providers + per-model
/// overrides) is duplicated only on the rare `&mut self` paths
/// (`set_provider_auth_status`, `merge_discovered_models`, …) and never on
/// the hot read paths.
#[derive(Clone)]
pub struct ModelCatalog {
    models: Vec<ModelCatalogEntry>,
    aliases: HashMap<String, String>,
    /// The catalog's providers.
    ///
    /// Append through [`ModelCatalog::push_provider`], never directly: it applies the operator's discovery preference, and a provider that skips it is one the preference store has an opinion about and nobody applies (#8407).
    providers: Vec<ProviderInfo>,
    /// Providers whose model list was successfully fetched from their live API during this process.
    /// Kept separately from `available_models` so an empty successful response is distinguishable from "not probed yet".
    live_model_providers: HashSet<String>,
    live_model_fetched_at: HashMap<String, Instant>,
    /// Providers whose fallback/CLI detection is suppressed by the user
    /// (i.e. the user explicitly removed the key via the dashboard).
    suppressed_providers: HashSet<String>,
    /// Per-provider live-discovery preference, keyed by provider id (#8407).
    ///
    /// Operator state rather than catalog metadata: `discover_models` used to live
    /// only in the provider's own TOML, which the boot-time registry sync rewrites
    /// from the registry on every start — and no registry file carries that key, so
    /// the rewrite cleared it and discovery went off behind the operator's back.
    /// Kept beside the other operator-owned files under `data/` and applied over
    /// the loaded catalog by [`ModelCatalog::load_discover_prefs`].
    discover_prefs: BTreeMap<String, bool>,
    /// `discover_models` as *declared* in each provider file, keyed by provider id.
    ///
    /// [`ProviderInfo::discover_models`] defaults to `false`, so once a file has
    /// been parsed an omitted key and an explicit `false` are the same value.
    /// The divergence warning in [`Self::load_discover_prefs`] needs exactly
    /// that difference: a file that says nothing must not be reported as
    /// disagreeing with the store, while one whose author wrote `false` must
    /// be. Only files that declare the key appear here.
    declared_discover_flags: BTreeMap<String, bool>,
    /// Per-model inference parameter overrides, keyed by "provider:model_id".
    overrides: HashMap<String, ModelOverrides>,
}

/// Whether a model's name marks it as an embedding model, which is neither a chat model nor a vision model.
///
/// Shared by [`infer_capabilities`] and [`resolve_discovered_capabilities`] so the two cannot disagree about which side of the short-circuit a name falls on.
fn is_embedding_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("embed") || lower.contains("embedding")
}

/// Infer (supports_vision, supports_tools, supports_thinking) from a model's
/// name and the `families` array returned by Ollama's `/api/tags`.
///
/// Rules:
/// - `families` contains "clip"  → vision model (LLaVA, BakLLaVA, Moondream, …)
/// - name contains "embed"       → embedding model; tools/thinking N/A
/// - name contains known thinking-model patterns → supports_thinking
fn infer_capabilities(name: &str, families: Option<&[String]>) -> (bool, bool, bool) {
    let lower = name.to_lowercase();

    // Embedding check runs first and short-circuits the rest.
    // A vision-encoder used for embeddings (e.g. a hypothetical "clip-embed")
    // is still not a chat vision model, so the families check is intentionally
    // skipped for embedding models.
    if is_embedding_name(name) {
        return (false, false, false);
    }

    let supports_vision = families
        .map(|fs| fs.iter().any(|f| f.to_lowercase() == "clip"))
        .unwrap_or(false);

    // Name-based heuristics for thinking/reasoning models.
    // Note: `qwen3` matches all Qwen3 variants, including non-thinking ones —
    // Ollama does not distinguish thinking vs standard mode in `families`.
    let supports_thinking = lower.contains("qwq")
        || lower.contains("deepseek-r1")
        || lower.contains("/r1")
        || lower.contains(":r1")
        || lower.contains("qwen3")
        || lower.contains("marco-o1");

    (supports_vision, true, supports_thinking)
}

/// What one probe learned about a discovered model's capabilities, and how much of it it actually *knows* (refs #7957).
///
/// [`Self::vision_known`] is the field that makes this a struct rather than the tuple it used to be.
/// Before #7957 the resolver returned three bare booleans, so a `supports_vision: false` inferred from a model's name was indistinguishable at the call site from one a provider had declared — and `merge_discovered_models` wrote both into the catalog as the same fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DiscoveredCapabilities {
    supports_vision: bool,
    /// Whether [`Self::supports_vision`] came from something that knows, rather than from the name heuristic.
    /// Written straight through to `ModelCatalogEntry::vision_known`.
    vision_known: bool,
    supports_tools: bool,
    supports_streaming: bool,
    supports_thinking: bool,
}

/// Resolve a discovered model's capabilities, preferring what the provider declared over what its name suggests.
///
/// The rule for vision is one line, and #7957 is what made it worth stating: **`vision_known` is true if and only if the provider declared the capability.**
/// `reported_vision` is that declaration — an OpenAI-compatible gateway's per-model `supports_vision` flag, or an Ollama `capabilities` array the server actually sent (see `provider_health::parse_ollama_tags`, which deliberately reports `None` for the array it synthesizes from the model name).
/// Everything else — the name heuristic in [`infer_capabilities`], the synthesized Ollama array, an entry the probe learned nothing about — is a guess, and a guess resolves to [`VisionSupport::Unknown`] at the request-build gate and keeps sending images.
///
/// That is the whole defect. An operator-run gateway names its models `team-default` or `fast` or an internal ticket id; the heuristic answered anyway; a wrong `false` reached `redact_images_for_text_only`, which replaced each picture with its on-disk path and let the turn succeed looking like it had worked.
fn resolve_discovered_capabilities(
    name: &str,
    families: Option<&[String]>,
    capabilities: &[String],
    reported_vision: Option<bool>,
    reported_tools: Option<bool>,
) -> DiscoveredCapabilities {
    let has = |wanted: &str| capabilities.iter().any(|c| c.eq_ignore_ascii_case(wanted));
    // The `capabilities` array, when present, is the more specific signal for the value of each
    // flag; the name heuristic covers the case where there is no array at all.
    let (is_embedding, inferred_vision, supports_thinking) = if capabilities.is_empty() {
        let (vision, _, thinking) = infer_capabilities(name, families);
        (is_embedding_name(name), vision, thinking)
    } else if has("embedding") {
        (true, false, false)
    } else {
        (false, has("vision"), has("thinking"))
    };

    // `tools`/`completion` is the default for any non-embedding chat model.
    // Ollama ≥0.7 emits an explicit `tools` capability for tool-aware models;
    // older daemons just emit `completion`. We treat any non-embedding model
    // as tool-capable to preserve the prior behaviour (`!is_embedding`) and
    // because most modern chat models expose tool calls via the OpenAI shape.
    // A gateway that states `supports_function_calling` overrides that assumption; an absent flag
    // leaves it exactly as it was.
    let supports_tools = !is_embedding && reported_tools.unwrap_or(true);

    DiscoveredCapabilities {
        supports_vision: reported_vision.unwrap_or(inferred_vision),
        vision_known: reported_vision.is_some(),
        supports_tools,
        // Streaming tracks "is a chat model", not "has tools" — the two were the same expression
        // before `supports_tools` became overridable, and conflating them would let a gateway's
        // `supports_function_calling: false` also mark the model non-streaming, which it never said.
        supports_streaming: !is_embedding,
        supports_thinking,
    }
}

fn strip_catalog_provider_prefix<'a>(provider: &str, model: &'a str) -> &'a str {
    model
        .strip_prefix(provider)
        .and_then(|rest| rest.strip_prefix('/').or_else(|| rest.strip_prefix(':')))
        .unwrap_or(model)
}

pub fn is_free_openrouter_model(model: &str) -> bool {
    model.ends_with(":free")
        || strip_catalog_provider_prefix("openrouter", model) == "openrouter/free"
}

#[derive(Debug, Clone, PartialEq)]
struct OpenRouterModelIdentity {
    author: String,
    family: String,
    total_parameter_billions: Option<f64>,
    active_parameter_billions: Option<f64>,
}

fn openrouter_model_identity(id: &str, display_name: &str) -> OpenRouterModelIdentity {
    let normalized = strip_catalog_provider_prefix("openrouter", id)
        .trim_end_matches(":free")
        .to_ascii_lowercase();
    let (author, slug) = normalized
        .split_once('/')
        .unwrap_or(("", normalized.as_str()));
    let family = slug
        .split(|character: char| !character.is_ascii_alphabetic())
        .find(|part| !part.is_empty())
        .unwrap_or(slug)
        .to_string();
    let (mut total_parameter_billions, mut active_parameter_billions) =
        extract_parameter_scale(&normalized);
    if total_parameter_billions.is_none() || active_parameter_billions.is_none() {
        let display_scale = extract_parameter_scale(&display_name.to_ascii_lowercase());
        total_parameter_billions = total_parameter_billions.or(display_scale.0);
        active_parameter_billions = active_parameter_billions.or(display_scale.1);
    }

    OpenRouterModelIdentity {
        author: author.to_string(),
        family,
        total_parameter_billions,
        active_parameter_billions,
    }
}

fn extract_parameter_scale(value: &str) -> (Option<f64>, Option<f64>) {
    let bytes = value.as_bytes();
    let mut total = None;
    let mut active = None;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'b' || index == 0 {
            continue;
        }
        let mut start = index;
        while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
            start -= 1;
        }
        if start == index {
            continue;
        }
        let has_digit = bytes[start..index].iter().any(u8::is_ascii_digit);
        let is_active = start > 0
            && bytes[start - 1] == b'a'
            && (start == 1 || !bytes[start - 2].is_ascii_alphanumeric());
        let valid_boundary = start == 0 || !bytes[start - 1].is_ascii_alphanumeric() || is_active;
        if has_digit && valid_boundary {
            if let Ok(parameters) = value[start..index].parse::<f64>() {
                if parameters.is_finite() && parameters > 0.0 {
                    if is_active {
                        active.get_or_insert(parameters);
                    } else {
                        total.get_or_insert(parameters);
                    }
                }
            }
        }
    }
    (total, active)
}

fn relative_parameter_distance(left: Option<f64>, right: Option<f64>) -> (bool, u64) {
    match (left, right) {
        (Some(left), Some(right)) => {
            let distance = (left / right).ln().abs();
            (false, (distance * 1_000_000.0).round() as u64)
        }
        _ => (true, u64::MAX),
    }
}

fn replace_provider_snapshot(
    models: &mut Vec<ModelCatalogEntry>,
    provider: &str,
    mut snapshot: Vec<ModelCatalogEntry>,
) {
    let curated: HashMap<String, ModelCatalogEntry> = models
        .iter()
        .filter(|model| model.provider == provider && model.tier != ModelTier::Custom)
        .map(|model| (model.id.to_lowercase(), model.clone()))
        .collect();
    for model in &mut snapshot {
        if let Some(existing) = curated.get(&model.id.to_lowercase()) {
            model.tier = existing.tier;
            model.reasoning_echo_policy = existing.reasoning_echo_policy;
            model.aliases.clone_from(&existing.aliases);
        }
    }

    let mut seen: HashSet<String> = models
        .iter()
        .filter(|model| model.provider == provider && model.tier == ModelTier::Custom)
        .map(|model| model.id.to_lowercase())
        .collect();
    snapshot.retain(|model| model.provider == provider && seen.insert(model.id.to_lowercase()));
    snapshot.sort_by(|a, b| a.id.cmp(&b.id));

    models.retain(|model| model.provider != provider || model.tier == ModelTier::Custom);
    models.extend(snapshot);
}

impl ModelCatalog {
    /// Construct a catalog directly from owned entries without going
    /// through TOML loading. Used by:
    /// - this crate's sibling-module unit tests (`model_metadata`, etc.)
    ///   for deterministic fixture injection;
    /// - `librefang-testing::MockKernelBuilder::with_catalog_seed` (#4796)
    ///   so integration tests can pin a known catalog without depending
    ///   on the network-fed `registry_sync` baseline.
    ///
    /// Only assembles owned data — no invariant beyond the alias-lowering
    /// rule — so exposing it outside `cfg(test)` is safe. Production
    /// paths still go through `ModelCatalog::new()` and the
    /// `registry_sync` pipeline; this constructor exists purely as a
    /// fixture-building seam.
    pub fn from_entries(models: Vec<ModelCatalogEntry>, providers: Vec<ProviderInfo>) -> Self {
        let mut aliases: HashMap<String, String> = HashMap::new();
        for m in &models {
            for alias in &m.aliases {
                aliases
                    .entry(alias.to_lowercase())
                    .or_insert_with(|| m.id.clone());
            }
        }
        Self {
            models,
            aliases,
            providers,
            live_model_providers: HashSet::new(),
            live_model_fetched_at: HashMap::new(),
            suppressed_providers: HashSet::new(),
            discover_prefs: BTreeMap::new(),
            declared_discover_flags: BTreeMap::new(),
            overrides: HashMap::new(),
        }
    }
}

/// One provider-catalog TOML file as handed to [`ModelCatalog::from_sources`].
struct CatalogSource {
    /// Raw file contents.
    content: String,
    /// Whether the file is user-added rather than registry-shipped; copied onto
    /// the resulting [`ProviderInfo`].
    is_custom: bool,
    /// Where the content came from, for diagnostics only. A parse failure has
    /// to name the offending file or the operator is left grepping (#7776).
    origin: String,
}

/// Fold a second `[provider]` record for an already-seen id into the first.
///
/// The invariant that matters: an absent value never overwrites a present one.
/// A partial overlay — a file carrying `id` plus one flag — therefore adds its
/// flag without erasing the `base_url`, `api_key_env` or `display_name` that
/// the fuller record supplies (#7776). Where both records carry a value the
/// later file wins, which is arbitrary but no worse than the previous
/// behaviour of keeping two entries and letting `read_dir` order decide which
/// one lookups found.
///
/// This deliberately operates on [`ProviderCatalogToml`] rather than the
/// converted [`ProviderInfo`]: conversion back-fills the omitted fields (an
/// absent `api_key_env` becomes the derived `{ID}_API_KEY`), and after that
/// step "absent" is indistinguishable from "explicitly set to the default" —
/// so a partial overlay would silently overwrite the operator's own values.
fn merge_provider_record(existing: &mut ProviderCatalogToml, incoming: ProviderCatalogToml) {
    fn take_non_empty(existing: &mut String, incoming: String) {
        if !incoming.is_empty() {
            *existing = incoming;
        }
    }
    take_non_empty(&mut existing.display_name, incoming.display_name);
    take_non_empty(&mut existing.api_key_env, incoming.api_key_env);
    take_non_empty(&mut existing.base_url, incoming.base_url);
    if incoming.signup_url.is_some() {
        existing.signup_url = incoming.signup_url;
    }
    if !incoming.regions.is_empty() {
        existing.regions = incoming.regions;
    }
    if !incoming.media_capabilities.is_empty() {
        existing.media_capabilities = incoming.media_capabilities;
    }
    // `key_required` and `discover_models` both default when absent, so neither
    // can distinguish "omitted" from "explicitly the default". Combine them so
    // the result does not depend on `read_dir` order: any file declaring the
    // provider keyless makes it keyless, any file opting in enables discovery.
    existing.key_required &= incoming.key_required;
    existing.discover_models |= incoming.discover_models;
}

/// Read `discover_models` exactly as a provider file declares it, if it declares it at all.
///
/// [`ProviderCatalogToml`] defaults the key to `false`, so the parsed value
/// cannot tell "the author wrote `false`" from "this file never mentions it".
/// The divergence warning needs that distinction; this reads it back off the
/// same bytes the catalog is built from, once per file.
fn declared_discover_models(content: &str) -> Option<bool> {
    toml::from_str::<toml::Value>(content)
        .ok()?
        .get("provider")?
        .get("discover_models")?
        .as_bool()
}

impl ModelCatalog {
    /// Create a new catalog by loading providers from `home_dir/providers/`
    /// and aliases from `home_dir/aliases.toml`.
    ///
    /// Providers whose TOML filename also exists in
    /// `home_dir/registry/providers/` are marked as built-in; the rest are
    /// flagged `is_custom = true` so the dashboard can show a real delete
    /// control for them.
    pub fn new(home_dir: &std::path::Path) -> Self {
        let providers_dir = home_dir.join("providers");
        let registry_providers_dir = home_dir.join("registry").join("providers");
        Self::new_from_dir_with_registry(&providers_dir, Some(&registry_providers_dir))
    }

    /// Create a catalog by loading all `*.toml` files from a specific directory.
    ///
    /// Also loads `aliases.toml` from the parent of `providers_dir` if present.
    /// All loaded providers are marked `is_custom = false` (safe default —
    /// callers that want custom detection should use
    /// [`Self::new_from_dir_with_registry`] or [`Self::new`]).
    pub fn new_from_dir(providers_dir: &std::path::Path) -> Self {
        Self::new_from_dir_with_registry(providers_dir, None)
    }

    /// Same as [`Self::new_from_dir`] but with a registry-providers directory
    /// used to classify each loaded provider as built-in vs user-added.
    pub fn new_from_dir_with_registry(
        providers_dir: &std::path::Path,
        registry_providers_dir: Option<&std::path::Path>,
    ) -> Self {
        // Built-in filename set for custom classification.
        //
        // Tri-state semantics:
        //   - `None` registry dir passed, or `read_dir` on it failed
        //     (missing / corrupt / unreadable cache) → classification
        //     unavailable, fall back to is_custom=false for every provider.
        //     This keeps the delete button hidden, which is the safe
        //     default — a user can always remove an API key via the edit
        //     dialog's "Remove Key" control.
        //   - `Some(set)` successful read, even if `set` is empty → trust
        //     the classification. An empty registry dir genuinely means
        //     every provider is user-added.
        let builtin_filenames: Option<std::collections::HashSet<std::ffi::OsString>> =
            registry_providers_dir.and_then(|dir| {
                std::fs::read_dir(dir).ok().map(|entries| {
                    entries
                        .flatten()
                        .filter_map(|e| {
                            let path = e.path();
                            if path.extension().is_some_and(|ext| ext == "toml") {
                                path.file_name().map(|n| n.to_os_string())
                            } else {
                                None
                            }
                        })
                        .collect()
                })
            });

        let mut sources: Vec<CatalogSource> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(providers_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "toml") {
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        let is_custom = match (&builtin_filenames, path.file_name()) {
                            (Some(set), Some(name)) => !set.contains(name),
                            _ => false,
                        };
                        sources.push(CatalogSource {
                            content,
                            is_custom,
                            origin: path.display().to_string(),
                        });
                    }
                }
            }
        }
        let aliases_source = providers_dir
            .parent()
            .and_then(|p| std::fs::read_to_string(p.join("aliases.toml")).ok());
        Self::from_sources(&sources, aliases_source.as_deref())
    }

    /// Build a catalog from pre-loaded TOML source strings.
    ///
    /// Each source is tagged with an `is_custom` flag that is copied onto
    /// the corresponding [`ProviderInfo`].
    fn from_sources(sources: &[CatalogSource], aliases_source: Option<&str>) -> Self {
        let mut models: Vec<ModelCatalogEntry> = Vec::new();
        // Accumulated in TOML shape so the merge below can still tell an absent
        // field from a defaulted one; converted to `ProviderInfo` after the loop.
        let mut raw_providers: Vec<(ProviderCatalogToml, bool)> = Vec::new();
        // What each file *declares* for `discover_models` — see the field's
        // doc. Keyed by the id in that file's `[provider]` table.
        let mut declared_discover_flags: BTreeMap<String, bool> = BTreeMap::new();
        for CatalogSource {
            content,
            is_custom,
            origin,
        } in sources
        {
            let file = match toml::from_str::<ModelCatalogFile>(content) {
                Ok(f) => f,
                Err(e) => {
                    // A syntax error here previously reverted to defaults with
                    // no log — a misconfigured custom provider just vanished.
                    // Name the file: without it the operator has no way to tell
                    // which of a dozen catalog TOMLs was dropped (#7776).
                    tracing::warn!(path = %origin, %e, "provider catalog TOML ignored: parse failed");
                    continue;
                }
            };
            let provider_id = file.provider.as_ref().map(|p| p.id.clone());
            // Record the declaration itself, not the parsed default: the
            // divergence warning below has to tell "the author wrote `false`"
            // from "this file never mentions the key". `true` wins across
            // files, mirroring the flag's own merge rule.
            if let Some(id) = provider_id.as_ref() {
                if let Some(flag) = declared_discover_models(content) {
                    declared_discover_flags
                        .entry(id.clone())
                        .and_modify(|existing| *existing |= flag)
                        .or_insert(flag);
                }
            }
            if let Some(p) = file.provider {
                match raw_providers
                    .iter_mut()
                    .find(|(existing, _)| existing.id == p.id)
                {
                    // Two files declaring the same provider id used to produce
                    // two entries, of which `get_provider` returned whichever
                    // `read_dir` happened to yield first. Merge instead, and
                    // never let an absent value win over a present one — a
                    // partial overlay must be able to flip one flag without
                    // erasing the endpoint the full record carries (#7776).
                    Some((existing, existing_is_custom)) => {
                        merge_provider_record(existing, p);
                        // Custom only when no contributing file is
                        // registry-shipped: if one is, the boot-time registry
                        // sync owns the file and a dashboard delete cannot stick.
                        *existing_is_custom &= *is_custom;
                    }
                    None => raw_providers.push((p, *is_custom)),
                }
            }
            for mut model in file.models {
                // Back-fill provider from the [provider] section when
                // the model entry omits it (common in registry TOML files).
                if model.provider.is_empty() {
                    if let Some(ref pid) = provider_id {
                        model.provider = pid.clone();
                    }
                }
                // Reject malformed text entries (zero context_window /
                // max_output_tokens) so we fail at parse instead of
                // silently feeding 0 into compaction / budget math.
                if let Err(e) = model.validate() {
                    tracing::warn!("Skipping invalid catalog entry: {e}");
                    continue;
                }
                models.push(model);
            }
        }

        let mut providers: Vec<ProviderInfo> = raw_providers
            .into_iter()
            .map(|(record, is_custom)| {
                let mut info: ProviderInfo = record.into();
                info.is_custom = is_custom;
                info
            })
            .collect();

        // Builds embed the version-controlled OpenRouter `/models` snapshot.
        // It is a fallback snapshot only: runtime refreshes do not treat it as live-confirmed and replace it after the first successful API fetch.
        // A scheduled workflow refreshes the file without making builds depend on network access.
        if let Ok(body) = serde_json::from_str::<serde_json::Value>(OPENROUTER_BUILD_SNAPSHOT) {
            let snapshot = parse_openrouter_model_entries(&body);
            if !snapshot.is_empty() {
                replace_provider_snapshot(&mut models, "openrouter", snapshot);
            }
        }

        let mut aliases: HashMap<String, String> = aliases_source
            .and_then(|s| toml::from_str::<AliasesCatalogFile>(s).ok())
            .map(|f| {
                f.aliases
                    .into_iter()
                    .map(|(k, v)| (k.to_lowercase(), v))
                    .collect()
            })
            .unwrap_or_default();

        // Auto-register aliases defined on model entries
        for model in &models {
            for alias in &model.aliases {
                let lower = alias.to_lowercase();
                aliases.entry(lower).or_insert_with(|| model.id.clone());
            }
        }

        // Set model counts on providers
        for provider in &mut providers {
            provider.model_count = models.iter().filter(|m| m.provider == provider.id).count();
        }

        Self {
            models,
            aliases,
            providers,
            live_model_providers: HashSet::new(),
            live_model_fetched_at: HashMap::new(),
            suppressed_providers: HashSet::new(),
            discover_prefs: BTreeMap::new(),
            declared_discover_flags,
            overrides: HashMap::new(),
        }
    }

    /// Detect which providers have API keys configured.
    ///
    /// Checks `std::env::var()` for each provider's API key env var.
    /// Only checks presence — never reads or stores the actual secret.
    pub fn detect_auth(&mut self) {
        for provider in &mut self.providers {
            // Suppression — set by `delete_provider_key` when the user
            // explicitly hides a provider from the configured page (#4803).
            // For non-key-required providers (CLI, local HTTP) the rest of
            // this loop would unconditionally re-detect them as available,
            // defeating the user's intent. Honour suppression up front so
            // "remove key" works regardless of provider shape.
            let suppressed = self.suppressed_providers.contains(&provider.id);

            // CLI-based providers: no API key needed, but we probe for CLI
            // installation so the dashboard shows "Configured" vs "Not Installed".
            if crate::drivers::is_cli_provider(&provider.id) {
                provider.auth_status = if suppressed {
                    AuthStatus::Missing
                } else if crate::drivers::cli_provider_available(&provider.id) {
                    AuthStatus::Configured
                } else {
                    AuthStatus::CliNotInstalled
                };
                continue;
            }

            // Managed EveryAPI credentials live behind EveryAPI's local credential-process command rather than in a LibreFang env var.
            // No env var can describe this entry's auth, so the whole status is owned by the API refresh path — including demotion when the credential process later disappears.
            // Probing `api_key_env` here would otherwise promote a CLI-managed entry on the strength of an unrelated key and send its refresh down the explicit-key branch.
            if provider.id == "everyapi" && provider.cli_managed && !suppressed {
                continue;
            }

            if !provider.key_required {
                if suppressed {
                    // User explicitly hid this provider. Holding it as
                    // Missing keeps it out of the configured grid until
                    // `unsuppress_provider` runs (e.g. via `set_provider_url`).
                    provider.auth_status = AuthStatus::Missing;
                    continue;
                }
                // Local providers (ollama, vllm, etc.) have their status set by
                // the async probe at startup. Only set NotRequired as a fallback
                // when the probe hasn't run yet (status still Missing).
                // LocalOffline means the probe ran and found the service down —
                // do NOT reset it here, or offline providers would re-appear in
                // the model switcher after any unrelated detect_auth() call.
                if crate::provider_health::is_local_provider(&provider.id) {
                    if provider.auth_status == AuthStatus::Missing {
                        provider.auth_status = AuthStatus::NotRequired;
                    }
                    // LocalOffline: leave unchanged — owned by the probe
                } else if !provider.base_url.is_empty() {
                    // Has a base_url, no key needed (e.g. custom local proxy).
                    provider.auth_status = AuthStatus::NotRequired;
                }
                // Otherwise (no key required, no base_url, not local/CLI):
                // leave as Missing — these providers are only usable through
                // hosting platforms like OpenRouter and cannot be called directly.
                continue;
            }

            // Primary: check the provider's declared env var (non-empty after trim).
            //
            // GITHUB_TOKEN is a generic PAT shared by multiple services (Copilot,
            // GitHub Models, git operations, CI/CD). Its mere presence does NOT
            // prove the user has access to a specific provider, so we do not
            // auto-detect it as "Configured".  Users who actually want these
            // providers will authenticate via the dashboard OAuth flow, which
            // validates access before marking the provider as configured.
            //
            // `suppressed` gates this the same way it gates the alias path
            // below and the CLI / keyless branches above. Without it, a
            // provider the operator removed is promoted straight back to
            // `Configured` on the next boot by any credential left in the
            // environment — a shell profile, a systemd unit, a Docker `-e`.
            // That is the "it came back on its own" report: `delete_provider_key`
            // unsets the process variable, but nothing can unset the one the
            // daemon inherits, so suppression is the only record of intent.
            let has_key = if suppressed || provider.api_key_env == "GITHUB_TOKEN" {
                false
            } else {
                std::env::var(&provider.api_key_env).is_ok_and(|v| !v.trim().is_empty())
            };

            // Secondary: recognised alias env var. Only officially documented
            // aliases count (e.g. Google AI Studio docs both `GEMINI_API_KEY`
            // and `GOOGLE_API_KEY` as equivalent). This is NOT a CLI-to-API
            // mapping — both are explicit API keys the user set.
            //
            // LibreFang intentionally does NOT promote a CLI login (Claude
            // Code, Codex, Gemini CLI, Qwen Code) to "configured" for the
            // corresponding API provider. CLI auth and API-key auth are
            // surfaced as separate providers so the user sees exactly what
            // they configured — CLI logins show up under `claude-code` /
            // `codex-cli` / `gemini-cli` / `qwen-code`, API keys under
            // `anthropic` / `openai` / `gemini` / `qwen`.
            let has_key_alias = if suppressed {
                false
            } else {
                provider.id == "gemini"
                    && std::env::var("GOOGLE_API_KEY").is_ok_and(|v| !v.trim().is_empty())
            };

            provider.auth_status = if has_key {
                AuthStatus::Configured
            } else if has_key_alias {
                AuthStatus::AutoDetected
            } else {
                AuthStatus::Missing
            };
            tracing::debug!(
                provider = %provider.id,
                has_key,
                has_key_alias,
                auth_status = %provider.auth_status,
                "detect_auth result"
            );
        }
    }

    /// Collect providers that need background key validation.
    ///
    /// Returns `(provider_id, base_url, api_key_env)` for every provider
    /// whose current auth status is `Configured` (key present, not yet validated).
    ///
    /// Suppressed providers are excluded. Filtering here rather than at each
    /// write-back site is what makes the exclusion total: the validation task
    /// has two branches that write auth status, and the OpenRouter one is
    /// taken on every normal run because `probe_api_key` fetches that model
    /// list unauthenticated, so `model_list_fetched` is true with or without a
    /// key. A guard on only the other branch would never fire for it.
    pub fn providers_needing_validation(&self) -> Vec<(String, String, String)> {
        self.providers
            .iter()
            .filter(|p| {
                !self.suppressed_providers.contains(&p.id)
                    && (p.auth_status == AuthStatus::Configured
                        || p.auth_status == AuthStatus::AutoDetected)
            })
            .map(|p| (p.id.clone(), p.base_url.clone(), p.api_key_env.clone()))
            .collect()
    }

    /// Update the `auth_status` of a single provider after background validation.
    pub fn set_provider_auth_status(&mut self, provider_id: &str, status: AuthStatus) {
        if let Some(p) = self.providers.iter_mut().find(|p| p.id == provider_id) {
            p.auth_status = status;
        }
    }

    /// Store the list of models confirmed available via live probe.
    pub fn set_provider_available_models(&mut self, provider_id: &str, models: Vec<String>) {
        self.live_model_providers.insert(provider_id.to_string());
        self.live_model_fetched_at
            .insert(provider_id.to_string(), Instant::now());
        if let Some(p) = self.providers.iter_mut().find(|p| p.id == provider_id) {
            p.available_models = models;
        }
    }

    /// Forget live model availability after a provider is deconfigured.
    pub fn clear_provider_available_models(&mut self, provider_id: &str) {
        self.live_model_providers.remove(provider_id);
        self.live_model_fetched_at.remove(provider_id);
        if let Some(p) = self.providers.iter_mut().find(|p| p.id == provider_id) {
            p.available_models.clear();
        }
    }

    /// Whether this process has successfully fetched a provider's live model list.
    /// Build-time and registry snapshots deliberately return false.
    pub fn has_live_provider_models(&self, provider_id: &str) -> bool {
        self.live_model_providers.contains(provider_id)
    }

    /// Whether a live model list is missing or older than `max_age`.
    /// This is only a freshness signal; callers decide which user action is allowed to trigger network refresh.
    pub fn live_provider_models_are_stale(&self, provider_id: &str, max_age: Duration) -> bool {
        self.live_model_fetched_at
            .get(provider_id)
            .is_none_or(|fetched_at| fetched_at.elapsed() >= max_age)
    }

    /// Check whether a model is confirmed available on its provider.
    /// Returns `None` if the provider hasn't been probed yet (no data),
    /// `Some(true)` if the model is in the probed list, `Some(false)` if not.
    pub fn is_model_available(&self, provider_id: &str, model: &str) -> Option<bool> {
        if !self.live_model_providers.contains(provider_id) {
            return None;
        }
        if self.models.iter().any(|entry| {
            entry.provider == provider_id
                && entry.tier == ModelTier::Custom
                && strip_catalog_provider_prefix(provider_id, &entry.id)
                    == strip_catalog_provider_prefix(provider_id, model)
        }) {
            return Some(true);
        }
        let p = self.providers.iter().find(|p| p.id == provider_id)?;
        let requested = strip_catalog_provider_prefix(provider_id, model);
        Some(
            p.available_models.iter().any(|m| {
                m == requested || strip_catalog_provider_prefix(provider_id, m) == requested
            }),
        )
    }

    /// List all models in the catalog.
    pub fn list_models(&self) -> &[ModelCatalogEntry] {
        &self.models
    }

    /// Find a model by canonical ID restricted to a specific provider.
    ///
    /// Same model ID can exist under multiple providers with different
    /// `context_window` values (e.g. `claude-opus-4-7` is 1M on
    /// `anthropic` but 128K on `copilot`). [`Self::find_model`] is
    /// provider-blind and may return the first match — this method
    /// resolves the ambiguity when the caller knows which provider the
    /// agent is targeting.
    ///
    /// Resolution order:
    /// 1. Exact `(provider, id)` match (case-insensitive on both).
    /// 2. Exact `(provider, alias)` match resolved via the alias map.
    /// 3. `None`. Callers fall back to [`Self::find_model`] for
    ///    cross-provider lookup.
    ///
    /// `provider` matches case-insensitively. An empty `provider`
    /// disables the provider filter and behaves like
    /// [`Self::find_model`].
    pub fn find_model_for_provider(
        &self,
        provider: &str,
        id_or_alias: &str,
    ) -> Option<&ModelCatalogEntry> {
        if provider.is_empty() {
            return self.find_model(id_or_alias);
        }
        let want_provider = provider.to_lowercase();
        let want_id = id_or_alias.to_lowercase();

        // Pass 1: exact (provider, id) match. Custom-tier wins, otherwise
        // first occurrence (mirrors the precedence in `find_model`).
        let mut found: Option<&ModelCatalogEntry> = None;
        for m in &self.models {
            if m.provider.to_lowercase() == want_provider && m.id.to_lowercase() == want_id {
                if m.tier == ModelTier::Custom {
                    return Some(m);
                }
                if found.is_none() {
                    found = Some(m);
                }
            }
        }
        if let Some(entry) = found {
            return Some(entry);
        }

        // Pass 2: alias resolution restricted to the provider.
        if let Some(canonical) = self.aliases.get(&want_id) {
            return self
                .models
                .iter()
                .find(|m| m.provider.to_lowercase() == want_provider && m.id == *canonical);
        }

        None
    }

    /// Resolve a catalog entry for a manifest's `(provider, model)` pair,
    /// reconciling the provider-prefix mismatch that OpenRouter (#6423) — and
    /// any provider whose live catalog ids are stored as `{provider}/{raw_id}`
    /// — exhibits.
    ///
    /// The two agent-creation paths persist the manifest `model` differently:
    /// boot auto-detect stores the canonical prefixed id
    /// (`openrouter/tencent/hy3:free`), while the dashboard model-picker
    /// (`set_agent_model`) strips the `{provider}/` prefix and stores the bare
    /// `tencent/hy3:free`. The catalog entry is keyed by the prefixed id in
    /// both cases, so a bare manifest model misses under both
    /// [`Self::find_model`] (provider-blind) and
    /// [`Self::find_model_for_provider`] (exact id) — the caller then falls
    /// back to `UNKNOWN_MODEL_CONTEXT_WINDOW`, producing the wrong context
    /// denominator and mis-sized budgets.
    ///
    /// Resolution order:
    /// 1. `(provider, model)` exact — already-prefixed manifests, and every
    ///    provider whose catalog ids are NOT prefixed.
    /// 2. `(provider, "{provider}/{model}")` — re-qualify a bare manifest model
    ///    against a prefixed catalog id (the OpenRouter case). Skipped when
    ///    `model` already carries the `{provider}/` prefix.
    /// 3. provider-blind [`Self::find_model`] — legacy cross-provider fallback,
    ///    so no lookup that resolved before this method existed regresses.
    pub fn find_model_for_manifest(
        &self,
        provider: &str,
        model: &str,
    ) -> Option<&ModelCatalogEntry> {
        if provider.is_empty() {
            return self.find_model(model);
        }
        if let Some(entry) = self.find_model_for_provider(provider, model) {
            return Some(entry);
        }
        let prefix = format!("{provider}/").to_lowercase();
        if !model.to_lowercase().starts_with(&prefix) {
            let qualified = format!("{provider}/{model}");
            if let Some(entry) = self.find_model_for_provider(provider, &qualified) {
                return Some(entry);
            }
        }
        self.find_model(model)
    }

    /// Strictly provider-scoped lookup for a model a request is being
    /// *re-targeted* at — a fallback slot (#8616 review).
    ///
    /// [`Self::find_model_for_manifest`] ends with a provider-blind
    /// [`Self::find_model`] so historical manifest lookups keep resolving.
    /// That fallback is wrong for a failover: with only `openai:m` in the
    /// catalog, `find_model_for_manifest("customgw", "m")` returns the
    /// `openai` entry, so a failover to `customgw:m` would inherit a token
    /// (`xhigh`) that only `openai:m` declared and send it to a different
    /// provider/model. This method therefore treats a provider miss as
    /// undeclared.
    ///
    /// Resolution order:
    /// 1. `(provider, model)` exact.
    /// 2. `(provider, "{provider}/{model}")` — catalogs that key prefixed ids
    ///    (the OpenRouter case), skipped when `model` already carries the
    ///    prefix.
    /// 3. `None`.
    ///
    /// An empty provider cannot be scoped, so it keeps the provider-blind
    /// match; production chain entries always carry a provider name.
    pub fn find_model_for_failover(
        &self,
        provider: &str,
        model: &str,
    ) -> Option<&ModelCatalogEntry> {
        if provider.is_empty() {
            return self.find_model(model);
        }
        if let Some(entry) = self.find_model_for_provider(provider, model) {
            return Some(entry);
        }
        let prefix = format!("{provider}/").to_lowercase();
        if !model.to_lowercase().starts_with(&prefix) {
            let qualified = format!("{provider}/{model}");
            if let Some(entry) = self.find_model_for_provider(provider, &qualified) {
                return Some(entry);
            }
        }
        None
    }

    /// The resolver a fallback wrapper uses to re-target a request's reasoning
    /// metadata at the model it will actually call (#8616 review).
    ///
    /// Uses the strict provider-scoped lookup, for the reason
    /// [`Self::find_model_for_failover`] documents: a provider miss is
    /// undeclared, because borrowing a same-id entry from another provider is
    /// exactly the leak this resolver exists to prevent.
    pub fn failover_reasoning_resolver(
        catalog: std::sync::Arc<Self>,
    ) -> librefang_llm_drivers::drivers::fallback_reasoning::ReasoningResolver {
        std::sync::Arc::new(move |provider: &str, model: &str| {
            // Operator declarations live on the canonical entry: an agent that
            // says `kimi` must see the policy declared for `moonshot`.
            let lower = provider.to_ascii_lowercase();
            let provider = librefang_llm_drivers::drivers::canonical_provider_name(&lower);
            match catalog.find_model_for_failover(provider, model) {
                Some(entry) => (
                    catalog.effective_reasoning_policy(entry),
                    entry.reasoning_echo_policy,
                ),
                None => (
                    librefang_types::config::ReasoningEffortPolicy::default(),
                    librefang_types::model_catalog::ReasoningEchoPolicy::default(),
                ),
            }
        })
    }

    /// Find a model by its canonical ID, display name, or alias.
    pub fn find_model(&self, id_or_alias: &str) -> Option<&ModelCatalogEntry> {
        let lower = id_or_alias.to_lowercase();
        // Direct ID match — prefer Custom tier entries over builtins so that
        // user-defined custom models (from custom_models.json) take precedence
        // when the same model ID exists under a different provider (#983).
        {
            let mut found: Option<&ModelCatalogEntry> = None;
            for m in &self.models {
                if m.id.to_lowercase() == lower {
                    if m.tier == ModelTier::Custom {
                        // Custom model always wins — return immediately
                        return Some(m);
                    }
                    if found.is_none() {
                        found = Some(m);
                    }
                }
            }
            if let Some(entry) = found {
                return Some(entry);
            }
        }
        // Display-name match for dashboard/UI payloads that send labels.
        if let Some(entry) = self
            .models
            .iter()
            .find(|m| m.display_name.to_lowercase() == lower)
        {
            return Some(entry);
        }
        // Alias resolution
        if let Some(canonical) = self.aliases.get(&lower) {
            return self.models.iter().find(|m| m.id == *canonical);
        }
        None
    }

    /// Resolve an alias to a canonical model ID, or None if not an alias.
    pub fn resolve_alias(&self, alias: &str) -> Option<&str> {
        self.aliases.get(&alias.to_lowercase()).map(|s| s.as_str())
    }

    /// List all providers.
    pub fn list_providers(&self) -> &[ProviderInfo] {
        &self.providers
    }

    /// Get a provider by ID.
    pub fn get_provider(&self, provider_id: &str) -> Option<&ProviderInfo> {
        self.providers.iter().find(|p| p.id == provider_id)
    }

    /// List models from a specific provider.
    pub fn models_by_provider(&self, provider: &str) -> Vec<&ModelCatalogEntry> {
        self.models
            .iter()
            .filter(|m| m.provider == provider)
            .collect()
    }

    /// Return the default model ID for a provider (first model in catalog order).
    pub fn default_model_for_provider(&self, provider: &str) -> Option<String> {
        // Check aliases first — e.g. "minimax" alias resolves to "MiniMax-M2.7"
        if let Some(model_id) = self.aliases.get(provider) {
            return Some(model_id.clone());
        }
        // Fall back to the first model registered for this provider
        self.models
            .iter()
            .find(|m| m.provider == provider)
            .map(|m| m.id.clone())
            // The registry has no provider file for TrustedRouter or MartLLM, so a fresh install
            // has no entry to pick from.
            .or_else(|| match provider {
                "trustedrouter" => Some("trustedrouter/auto".to_string()),
                "martllm" => Some("deepseek/deepseek-v4-flash".to_string()),
                _ => None,
            })
    }

    /// Return a model that may be selected without explicit user consent.
    ///
    /// OpenRouter's catalog mixes free and paid models and changes frequently.
    /// Automatic setup prefers the live snapshot and falls back to a checked-in free model when the live fetch fails.
    /// Paid OpenRouter models remain available for explicit selection.
    pub fn automatic_default_model_for_provider(&self, provider: &str) -> Option<String> {
        if provider != "openrouter" {
            return self.default_model_for_provider(provider);
        }
        self.models
            .iter()
            .find(|m| m.provider == provider && is_free_openrouter_model(&m.id))
            .map(|m| m.id.clone())
    }

    /// Find the closest available free OpenRouter replacement for a delisted model.
    ///
    /// OpenRouter does not publish parameter count as a dedicated field, so model IDs and display names are parsed best-effort.
    /// Selection is deterministic: same family, same author, nearest parameter scale, nearest context window, then lexical model ID.
    pub fn closest_free_openrouter_model(&self, current_model: &str) -> Option<String> {
        let current = openrouter_model_identity(current_model, current_model);
        let current_context = self
            .find_model(current_model)
            .map(|model| model.context_window)
            .unwrap_or_default();

        self.models
            .iter()
            .filter(|model| {
                model.provider == "openrouter"
                    && model.id != current_model
                    && is_free_openrouter_model(&model.id)
                    && self.is_model_available("openrouter", &model.id) != Some(false)
            })
            .min_by_key(|model| {
                let candidate = openrouter_model_identity(&model.id, &model.display_name);
                let context_distance = if current_context == 0 || model.context_window == 0 {
                    u64::MAX
                } else {
                    current_context.abs_diff(model.context_window)
                };
                (
                    candidate.family != current.family,
                    candidate.author != current.author,
                    current.active_parameter_billions.is_some()
                        && candidate.active_parameter_billions.is_none(),
                    relative_parameter_distance(
                        current.total_parameter_billions,
                        candidate.total_parameter_billions,
                    ),
                    relative_parameter_distance(
                        current.active_parameter_billions,
                        candidate.active_parameter_billions,
                    ),
                    context_distance,
                    model.id.as_str(),
                )
            })
            .map(|model| model.id.clone())
    }

    /// List models that are available (from configured providers only).
    pub fn available_models(&self) -> Vec<&ModelCatalogEntry> {
        let configured: Vec<&str> = self
            .providers
            .iter()
            .filter(|p| p.auth_status.is_available())
            .map(|p| p.id.as_str())
            .collect();
        self.models
            .iter()
            .filter(|m| configured.contains(&m.provider.as_str()))
            .collect()
    }

    /// Get pricing for a model: (input_cost_per_million, output_cost_per_million).
    pub fn pricing(&self, model_id: &str) -> Option<(f64, f64)> {
        self.find_model(model_id)
            .filter(|model| model.pricing_known)
            .map(|model| (model.input_cost_per_m, model.output_cost_per_m))
    }

    /// List all alias mappings.
    pub fn list_aliases(&self) -> &HashMap<String, String> {
        &self.aliases
    }

    /// Add a custom alias mapping from `alias` to `model_id`.
    ///
    /// The alias is stored in lowercase. Returns `false` if the alias already
    /// exists (use `remove_alias` first to overwrite).
    pub fn add_alias(&mut self, alias: &str, model_id: &str) -> bool {
        let lower = alias.to_lowercase();
        if self.aliases.contains_key(&lower) {
            return false;
        }
        self.aliases.insert(lower, model_id.to_string());
        true
    }

    /// Remove a custom alias by name.
    ///
    /// Returns `true` if the alias was found and removed.
    pub fn remove_alias(&mut self, alias: &str) -> bool {
        self.aliases.remove(&alias.to_lowercase()).is_some()
    }

    /// Mark a provider as suppressed — fallback/CLI detection will be skipped
    /// for this provider until `unsuppress_provider` is called.
    pub fn suppress_provider(&mut self, id: &str) {
        self.suppressed_providers.insert(id.to_string());
    }

    /// Remove a provider from the suppressed set, re-enabling fallback/CLI detection.
    pub fn unsuppress_provider(&mut self, id: &str) {
        self.suppressed_providers.remove(id);
    }

    /// Whether `id` is currently in the suppressed-providers set.
    ///
    /// Background loops that bypass `detect_auth` (notably
    /// `probe_all_local_providers_once`, which writes `set_provider_auth_status`
    /// directly) need this check so an unrelated tick does not silently
    /// un-do a user's "remove key" action.
    pub fn is_suppressed(&self, id: &str) -> bool {
        self.suppressed_providers.contains(id)
    }

    /// Return `(id, base_url)` for every provider that the periodic probe loop
    /// should poll: the built-in local HTTP ids plus any provider that opted in
    /// via `discover_models` (#6702). Filters out providers the user has
    /// explicitly suppressed — without this, the next probe tick would
    /// overwrite the `Missing` status set by `delete_provider_key` with
    /// `NotRequired`/`LocalOffline` and the provider would re-appear in
    /// the configured grid (#4803).
    pub fn local_provider_probe_targets(&self) -> Vec<(String, String)> {
        self.providers
            .iter()
            .filter(|p| {
                crate::provider_health::discovers_models(p)
                    && !p.base_url.is_empty()
                    && !self.suppressed_providers.contains(&p.id)
            })
            .map(|p| (p.id.clone(), p.base_url.clone()))
            .collect()
    }

    /// Record the operator's discovery preference for a provider and apply it (#8407).
    ///
    /// The write half of [`Self::load_discover_prefs`]: the preference is operator state, so it is stored beside the other operator-owned files under `data/` rather than in the provider TOML the registry sync rewrites.
    /// Returns `false` when the provider is unknown, so the caller can answer 404 instead of persisting a preference nothing reads.
    pub fn set_provider_discover_preference(&mut self, provider: &str, discover: bool) -> bool {
        match self.providers.iter_mut().find(|p| p.id == provider) {
            Some(p) => {
                p.discover_models = discover;
                self.discover_prefs.insert(provider.to_string(), discover);
                true
            }
            None => false,
        }
    }

    /// The operator's recorded discovery preference for a provider, if the store has an entry (#8411).
    ///
    /// The caller needs the previous entry to undo [`Self::set_provider_discover_preference`] when its persistence fails.
    pub fn provider_discover_preference(&self, provider: &str) -> Option<bool> {
        self.discover_prefs.get(provider).copied()
    }

    /// Undo [`Self::set_provider_discover_preference`] after the preference failed to reach disk (#8411).
    ///
    /// Restores both halves of the previous state: the provider's `discover_models` value, and the store entry — the one that was there before, or no entry when there was none.
    /// The caller holds the same write serialization across the failed save and this restore, so no other writer can observe or build on the intermediate state.
    pub fn restore_provider_discover_preference(
        &mut self,
        provider: &str,
        previous_flag: bool,
        previous_pref: Option<bool>,
    ) {
        if let Some(p) = self.providers.iter_mut().find(|p| p.id == provider) {
            p.discover_models = previous_flag;
        }
        match previous_pref {
            Some(previous) => {
                self.discover_prefs.insert(provider.to_string(), previous);
            }
            None => {
                self.discover_prefs.remove(provider);
            }
        }
    }

    /// Load per-provider discovery preferences and apply them over the catalog (#8407).
    ///
    /// A missing file is not an error — it is the state of every install that never touched the setting.
    /// A malformed one is reported and ignored rather than falling back to the TOML values, because that silent fallback is the failure this file exists to prevent.
    /// A stored preference that disagrees with a value the provider file declares is applied anyway — the store has the last word — but logged at `WARN`, naming both values and the way to change the winner; the disagreement is otherwise invisible, and the file reads as if it were in force.
    pub fn load_discover_prefs(&mut self, path: &std::path::Path) {
        let data = match std::fs::read_to_string(path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(path = %path.display(), %e, "provider discovery preferences ignored: read failed");
                return;
            }
        };
        match serde_json::from_str::<BTreeMap<String, bool>>(&data) {
            Ok(prefs) => {
                // The store outranks the files by design, but silently: an
                // operator who edits `discover_models` in a provider file the
                // store has an entry for watches the edit do nothing. Name the
                // disagreement and who wins, so the file does not read as live.
                for (id, stored) in &prefs {
                    if let Some(declared) = self.declared_discover_flags.get(id) {
                        if declared != stored {
                            tracing::warn!(
                                "provider {id}: the provider file declares discover_models = \
                                 {declared}, but {} records {stored}; the stored preference \
                                 wins, because it is applied after the catalog files. Change it \
                                 through PUT /api/providers/{id}/discovery, or delete the {id} \
                                 entry from that file to let the provider file decide again.",
                                path.display()
                            );
                        }
                    }
                }
                self.discover_prefs = prefs;
                self.apply_discover_prefs();
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), %e, "provider discovery preferences ignored: parse failed");
            }
        }
    }

    /// Persist the discovery preferences to a JSON file, creating its directory if needed.
    /// Removes the file when nothing is recorded.
    ///
    /// The write is staged in a temp file beside the target and renamed into place, so a crash cannot leave a torn file behind.
    /// That matters twice over: a torn write would be discarded as "parse failed" on the next boot, and the next adoption or PUT would then replace it with a single entry, losing every other preference — explicit `false`s included (#8411).
    /// Returns the error instead of swallowing it: a preference that fails to reach disk comes back as "discovery off" on the next boot, which is the failure this store exists to prevent.
    pub fn save_discover_prefs(&self, path: &std::path::Path) -> std::io::Result<()> {
        if self.discover_prefs.is_empty() {
            return match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            };
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json =
            serde_json::to_string_pretty(&self.discover_prefs).map_err(std::io::Error::other)?;
        crate::mcp_migrate::durable_atomic_write(path, json.as_bytes())
    }

    /// Adopt `discover_models = true` out of the provider files, once per provider (#8407).
    ///
    /// An install that enabled discovery before this change carries the flag only in `providers/*.toml`, which the sync rewrites — without this read it would lose the setting on the first boot after upgrading, which is the bug itself.
    /// A provider already present in the store is left alone, so an explicit `false` is never re-adopted as `true`.
    /// Each adoption is logged at `WARN`, because it transfers the decision from the file to the store: a hand edit to the flag stops mattering after this, and the message says so and names the supported way to change it.
    /// The sync can overwrite such a file before this boot read runs — see [`Self::capture_legacy_discover_flag`], which adopts from the bytes at the moment of that overwrite so the read here is never the first to find the declaration gone (#8411).
    /// Returns how many were adopted, for the caller to log.
    pub fn adopt_legacy_discover_flags(&mut self, path: &std::path::Path) -> usize {
        let adopted: Vec<String> = self
            .providers
            .iter()
            .filter(|p| p.discover_models && !self.discover_prefs.contains_key(&p.id))
            .map(|p| p.id.clone())
            .collect();
        if adopted.is_empty() {
            return 0;
        }
        for id in &adopted {
            tracing::warn!(
                "provider {id}: adopting the legacy discover_models = true from its provider \
                 file into {} — no preference was recorded for it. From now on the stored \
                 preference decides, and editing the provider file no longer changes discovery; \
                 use PUT /api/providers/{id}/discovery with discover_models = false, or delete \
                 the {id} entry from that file, to turn discovery off.",
                path.display()
            );
            self.discover_prefs.insert(id.clone(), true);
        }
        if let Err(e) = self.save_discover_prefs(path) {
            // Non-fatal at boot: the adopted values are applied in memory, and the
            // next boot retries the read from the provider files.
            tracing::warn!(path = %path.display(), %e, "adopted provider discovery preferences could not be persisted");
        }
        adopted.len()
    }

    /// Capture a legacy `discover_models = true` out of a provider file that is
    /// about to be overwritten, so the boot adoption cannot lose it (#8411).
    ///
    /// [`Self::adopt_legacy_discover_flags`] reads the flag off the provider
    /// files at boot, but the boot's registry sync runs first and its pre-digest
    /// adoption replaces the very file that declares it: by the time the catalog
    /// is loaded the declaration is gone, and the preference was lost with no
    /// store entry and no warning — the exact failure the adoption exists to
    /// prevent. `registry_sync` calls this with the bytes of the file it is
    /// about to replace, before the write.
    ///
    /// The flag takes the route it would have taken at boot: the store records
    /// it once (an existing entry is left alone, so an explicit `false` is never
    /// re-adopted as `true`), the same `WARN` explains the transfer, and the
    /// boot's [`Self::load_discover_prefs`] applies it on this same boot.
    ///
    /// Returns `true` when an entry was recorded.
    pub fn capture_legacy_discover_flag(store_path: &std::path::Path, provider_file: &str) -> bool {
        // Build the same single-file catalog the boot loads, so the adoption
        // rules — declaration vs. default, WARN, idempotence — are one code
        // path and cannot drift apart.
        let mut catalog = Self::from_sources(
            &[CatalogSource {
                content: provider_file.to_string(),
                is_custom: false,
                origin: "<provider file being overwritten by the registry sync>".to_string(),
            }],
            None,
        );
        catalog.load_discover_prefs(store_path);
        catalog.adopt_legacy_discover_flags(store_path) > 0
    }

    /// Add a provider to the catalog, applying the operator's discovery preference to it.
    ///
    /// The one place a provider enters the catalog, and it has to stay that way.
    /// [`Self::apply_discover_prefs`] only reaches the providers that exist when it runs, and several paths create providers *after* it — the `[provider_urls]` and region overlays through [`Self::set_provider_url`], the EveryAPI wiring, a merged catalog file — so stamping here is what makes "the store has an opinion about this provider" and "this provider carries it" the same statement, whatever creates it and whenever (#8407).
    /// A provider the store says nothing about keeps whatever the caller built.
    fn push_provider(&mut self, mut provider: ProviderInfo) {
        if let Some(discover) = self.discover_prefs.get(&provider.id) {
            provider.discover_models = *discover;
        }
        self.providers.push(provider);
    }

    /// Push the stored preferences onto the providers currently loaded.
    fn apply_discover_prefs(&mut self) {
        // Move the map aside so the loop can hold `providers` mutably; restored below.
        let prefs = std::mem::take(&mut self.discover_prefs);
        for p in self.providers.iter_mut() {
            if let Some(discover) = prefs.get(&p.id) {
                p.discover_models = *discover;
            }
        }
        self.discover_prefs = prefs;
    }

    /// Load the suppressed-providers list from a JSON file.
    pub fn load_suppressed(&mut self, path: &std::path::Path) {
        let data = match std::fs::read_to_string(path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(path = %path.display(), %e, "suppressed-providers file ignored: read failed");
                return;
            }
        };
        match serde_json::from_str::<Vec<String>>(&data) {
            Ok(list) => self.suppressed_providers = list.into_iter().collect(),
            Err(e) => {
                // A malformed file previously reverted to defaults silently —
                // previously suppressed providers reappeared with no log.
                tracing::warn!(path = %path.display(), %e, "suppressed-providers file ignored: parse failed");
            }
        }
    }

    /// Persist the suppressed-providers list to a JSON file.
    /// Removes the file when the set is empty.
    pub fn save_suppressed(&self, path: &std::path::Path) {
        if self.suppressed_providers.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        let mut list: Vec<&String> = self.suppressed_providers.iter().collect();
        list.sort();
        if let Ok(json) = serde_json::to_string_pretty(&list) {
            let _ = std::fs::write(path, json);
        }
    }

    // ── Per-model overrides ──────────────────────────────────────────

    /// Get inference parameter overrides for a model.
    /// Key format: "provider:model_id".
    pub fn get_overrides(&self, key: &str) -> Option<&ModelOverrides> {
        self.overrides.get(key)
    }

    /// Set inference parameter overrides for a model.
    /// Removes the entry if `overrides.is_empty()`.
    pub fn set_overrides(&mut self, key: String, overrides: ModelOverrides) {
        if overrides.is_empty() {
            self.overrides.remove(&key);
        } else {
            self.overrides.insert(key, overrides);
        }
    }

    /// Remove inference parameter overrides for a model.
    pub fn remove_overrides(&mut self, key: &str) -> bool {
        self.overrides.remove(key).is_some()
    }

    /// Compute the effective capabilities for a catalog entry, applying any
    /// user override on top of the catalog-declared values (refs #4745).
    ///
    /// Override key matches the persistence shape `provider:model_id`. Each
    /// `Option<bool>` field on `ModelOverrides`: `None` defers to the catalog,
    /// `Some(v)` forces the capability to `v`.
    pub fn effective_capabilities(&self, entry: &ModelCatalogEntry) -> EffectiveCapabilities {
        let key = format!("{}:{}", entry.provider, entry.id);
        let o = self.overrides.get(&key);
        EffectiveCapabilities {
            supports_tools: o
                .and_then(|x| x.supports_tools)
                .unwrap_or(entry.supports_tools),
            supports_vision: o
                .and_then(|x| x.supports_vision)
                .unwrap_or(entry.supports_vision),
            supports_streaming: o
                .and_then(|x| x.supports_streaming)
                .unwrap_or(entry.supports_streaming),
            supports_thinking: o
                .and_then(|x| x.supports_thinking)
                .unwrap_or(entry.supports_thinking),
        }
    }

    /// Look up a model by id-or-alias and return its effective capabilities.
    /// Returns `None` if no such model exists in the catalog.
    pub fn effective_capabilities_for(&self, id_or_alias: &str) -> Option<EffectiveCapabilities> {
        self.find_model(id_or_alias)
            .map(|m| self.effective_capabilities(m))
    }

    /// The reasoning-effort policy in force for an entry (#8591).
    ///
    /// An operator override in `model_overrides.json` wins field by field —
    /// including `Some(vec![])`, which declares "no effort enum" for a
    /// budget-controlled model — and `None` defers to the entry's own
    /// declaration. This is what the kernel's coercion and any selection
    /// surface must read; the entry's raw fields stay the catalog's own
    /// statement.
    pub fn effective_reasoning_policy(
        &self,
        entry: &ModelCatalogEntry,
    ) -> librefang_types::config::ReasoningEffortPolicy {
        let key = format!("{}:{}", entry.provider, entry.id);
        let o = self.overrides.get(&key);
        librefang_types::config::ReasoningEffortPolicy {
            supported_efforts: o
                .and_then(|x| x.supported_efforts.clone())
                .unwrap_or_else(|| entry.supported_efforts.clone()),
            default_effort: o
                .and_then(|x| x.default_effort.clone())
                .or_else(|| entry.default_effort.clone()),
            off_allowed: o.and_then(|x| x.off_allowed).unwrap_or(entry.off_allowed),
            mandatory: o.and_then(|x| x.mandatory).unwrap_or(entry.mandatory),
        }
    }

    /// Resolve what is actually *known* about an entry's image-input support, applying any operator override (refs #7957).
    ///
    /// Precedence, highest first:
    ///
    /// 1. An operator override in `model_overrides.json` — a human stated it, so it is knowledge in both directions.
    /// 2. The entry's own `supports_vision`, but only when `vision_known` says a source declared it.
    /// 3. [`VisionSupport::Unknown`] — the entry's boolean came from a name heuristic and carries no information.
    ///
    /// This is the vision counterpart to [`Self::effective_limits`], and it exists for the same reason #7774 gave `EffectiveLimits` a `LimitSource`: the value and its provenance have to be computed in one pass over the same override map and entry, or a caller reads a guess and treats it as a declaration.
    pub fn vision_support(&self, entry: &ModelCatalogEntry) -> VisionSupport {
        let key = format!("{}:{}", entry.provider, entry.id);
        let overridden = self
            .overrides
            .get(&key)
            .and_then(|o| o.supports_vision)
            .map(|v| {
                if v {
                    VisionSupport::Supported
                } else {
                    VisionSupport::Unsupported
                }
            });
        if let Some(from_operator) = overridden {
            return from_operator;
        }
        match (entry.vision_known, entry.supports_vision) {
            (true, true) => VisionSupport::Supported,
            (true, false) => VisionSupport::Unsupported,
            (false, _) => VisionSupport::Unknown,
        }
    }

    /// Look up a model by id-or-alias and resolve its image-input support.
    ///
    /// A catalog **miss** is [`VisionSupport::Unknown`], not `Unsupported` — an unknown or
    /// user-defined model has never been degraded by this gate and must not start being.
    /// Since #7957 a catalog *hit* whose flag is only inferred resolves to `Unknown` as well,
    /// so the hit path is no longer more confident than the miss path.
    pub fn vision_support_for(&self, id_or_alias: &str) -> VisionSupport {
        self.find_model(id_or_alias)
            .map(|m| self.vision_support(m))
            .unwrap_or(VisionSupport::Unknown)
    }

    /// Compute the effective capacity limits for a catalog entry, applying any
    /// operator override on top of the catalog-declared values (refs #7774).
    ///
    /// Precedence, per limit: operator override (`model_overrides.json`) >
    /// catalog entry (registry-declared or probe-discovered) > `None`.
    /// A zero on either side is "unknown", never a limit — `ModelCatalogEntry`
    /// documents that rule for its own fields, and an override of `0` gets the
    /// same treatment so a cleared dashboard field cannot pin a model's window
    /// to zero tokens.
    pub fn effective_limits(&self, entry: &ModelCatalogEntry) -> EffectiveLimits {
        let key = format!("{}:{}", entry.provider, entry.id);
        let o = self.overrides.get(&key);
        let (context_window, context_window_source) = rank_limit(
            o.and_then(|x| x.context_window).filter(|v| *v > 0),
            known(entry.context_window),
        );
        let (max_output_tokens, max_output_tokens_source) = rank_limit(
            o.and_then(|x| x.max_output_tokens).filter(|v| *v > 0),
            known(entry.max_output_tokens),
        );
        EffectiveLimits {
            context_window,
            context_window_source,
            max_output_tokens,
            max_output_tokens_source,
        }
    }

    /// Resolve a manifest's `(provider, model)` pair to its effective capacity
    /// limits, **without requiring the model to be in the catalog** (refs #7774).
    ///
    /// This is the shape the operator override exists for. The reported case is
    /// a gateway-served model that no catalog knows: `find_model_for_manifest`
    /// misses, so an override attached to a catalog *entry* would be
    /// unreachable — but the override map is keyed by `provider:model_id` and
    /// needs no entry to exist.
    ///
    /// Two keys are consulted, in order: the manifest's own
    /// `provider:model` (what every surface writes, and the only key available
    /// for a model with no entry), then the resolved entry's
    /// `provider:id` when the catalog reconciled the pair to a differently
    /// spelled id (an OpenRouter manifest naming a bare model resolves to a
    /// `openrouter/<vendor>/<model>` entry, #6423). The manifest key wins so
    /// the value the operator typed against the id they see is the one that
    /// takes effect.
    pub fn effective_limits_for_manifest(&self, provider: &str, model: &str) -> EffectiveLimits {
        let entry = self.find_model_for_manifest(provider, model);
        let manifest_key = format!("{provider}:{model}");
        let entry_key = entry.map(|e| format!("{}:{}", e.provider, e.id));
        let mut candidates: Vec<&ModelOverrides> = Vec::with_capacity(2);
        if let Some(o) = self.overrides.get(&manifest_key) {
            candidates.push(o);
        }
        if let Some(k) = entry_key.filter(|k| *k != manifest_key) {
            if let Some(o) = self.overrides.get(&k) {
                candidates.push(o);
            }
        }
        let pick = |f: fn(&ModelOverrides) -> Option<u64>| -> Option<u64> {
            candidates.iter().filter_map(|o| f(o)).find(|v| *v > 0)
        };
        let (context_window, context_window_source) = rank_limit(
            pick(|o| o.context_window),
            entry.and_then(|e| known(e.context_window)),
        );
        let (max_output_tokens, max_output_tokens_source) = rank_limit(
            pick(|o| o.max_output_tokens),
            entry.and_then(|e| known(e.max_output_tokens)),
        );
        EffectiveLimits {
            context_window,
            context_window_source,
            max_output_tokens,
            max_output_tokens_source,
        }
    }

    /// Resolve a model's per-turn inference parameters against this catalog.
    ///
    /// Wraps [`resolve_inference_params`] with the two lookups that need the catalog: the `provider:model` override key and the model's effective output ceiling ([`KnownLimit::from_effective_limits`]).
    /// `execute_llm_agent` resolves the turn with this method, and the pre-call budget holds in `messaging.rs` size themselves from the same answer, so the estimate and the request agree on the `max_tokens` this turn will send.
    /// Pure and side-effect-free: reading the catalog is all it does, and the caller decides whether to apply the result.
    pub fn resolve_turn_inference_params(&self, model: &ModelConfig) -> ResolvedInferenceParams {
        let override_key = format!("{}:{}", model.provider, model.model);
        let limits = self.effective_limits_for_manifest(&model.provider, &model.model);
        let known_max_output = KnownLimit::from_effective_limits(&limits);
        resolve_inference_params(model, self.get_overrides(&override_key), known_max_output)
    }

    /// Load model overrides from a JSON file.
    pub fn load_overrides(&mut self, path: &std::path::Path) {
        let data = match std::fs::read_to_string(path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(path = %path.display(), %e, "model-overrides file ignored: read failed");
                return;
            }
        };
        match serde_json::from_str::<HashMap<String, ModelOverrides>>(&data) {
            Ok(mut map) => {
                // The reasoning-policy tokens are hand-editable and go to the
                // wire verbatim (#8616 review): drop an unspellable one with a
                // warning instead of failing the whole file or letting it
                // reach a provider request. `validate()` on the catalog entry
                // rejects the same shape at load time; this is the overrides
                // layer's equivalent.
                for (key, overrides) in map.iter_mut() {
                    let dropped = overrides.sanitize_reasoning();
                    if !dropped.is_empty() {
                        tracing::warn!(
                            path = %path.display(),
                            model = %key,
                            tokens = ?dropped,
                            "model-overrides file declares invalid reasoning tokens; dropped"
                        );
                    }
                }
                self.overrides = map;
            }
            Err(e) => {
                // A syntax error previously reverted to defaults with no log,
                // silently dropping the operator's per-model tuning.
                tracing::warn!(path = %path.display(), %e, "model-overrides file ignored: parse failed");
            }
        }
    }

    /// Persist model overrides to a JSON file.
    /// Removes the file when no overrides are set.
    pub fn save_overrides(&self, path: &std::path::Path) -> Result<(), String> {
        if self.overrides.is_empty() {
            let _ = std::fs::remove_file(path);
            return Ok(());
        }
        let json = serde_json::to_string_pretty(&self.overrides)
            .map_err(|e| format!("Failed to serialize model overrides: {e}"))?;
        std::fs::write(path, json)
            .map_err(|e| format!("Failed to write model overrides file: {e}"))?;
        Ok(())
    }

    /// Set a custom base URL for a provider, overriding the default.
    ///
    /// Returns `true` if the provider was found and updated.
    pub fn set_provider_url(&mut self, provider: &str, url: &str) -> bool {
        if let Some(p) = self.providers.iter_mut().find(|p| p.id == provider) {
            p.base_url = url.to_string();
            // Repointing an auto-managed EveryAPI entry is an explicit user override.
            // Stop replacing its endpoint with the CLI-managed URL.
            if provider == "everyapi" && !p.is_custom {
                p.is_custom = true;
                p.cli_managed = false;
                p.auth_status = AuthStatus::Configured;
            }
            true
        } else {
            // Custom provider — add a new entry so it appears in /api/providers
            let env_var = librefang_types::model_catalog::default_api_key_env(provider);
            self.push_provider(ProviderInfo {
                id: provider.to_string(),
                display_name: provider.to_string(),
                api_key_env: env_var,
                base_url: url.to_string(),
                key_required: true,
                auth_status: AuthStatus::Missing,
                model_count: 0,
                signup_url: None,
                regions: std::collections::HashMap::new(),
                media_capabilities: Vec::new(),
                available_models: Vec::new(),
                // Added at runtime via set_provider_url → always custom.
                is_custom: true,
                // Credentials come from the derived env var above.
                cli_managed: false,
                proxy_url: None,
                // Discovery is opt-in — a bare `[provider_urls]` entry says
                // nothing about whether the endpoint serves `/models` (#6702).
                discover_models: false,
            });
            // Re-detect auth for the newly added provider
            self.detect_auth();
            true
        }
    }

    /// Register or refresh the built-in EveryAPI provider discovered through EveryAPI's local credential process.
    ///
    /// User-created provider entries and explicit suppression always win.
    /// Returns `true` only when managed registration is active.
    pub fn ensure_managed_everyapi(&mut self, base_url: &str) -> bool {
        const PROVIDER_ID: &str = "everyapi";
        if self.suppressed_providers.contains(PROVIDER_ID) {
            return false;
        }
        let base_url = base_url.trim().trim_end_matches('/');
        if base_url.is_empty() {
            return false;
        }
        if let Some(provider) = self.providers.iter_mut().find(|p| p.id == PROVIDER_ID) {
            if provider.is_custom {
                return false;
            }
            provider.base_url = base_url.to_string();
            provider.auth_status = AuthStatus::AutoDetected;
            // Boot only reaches this call after ruling out every explicit source, so adopting a registry-shipped entry here is correct.
            // Runtime callers arrive through `resolve_managed_credential`, which is gated on this same flag — so an entry that was never CLI-managed can no longer be repointed at the CLI's endpoint.
            provider.cli_managed = true;
            return true;
        }
        self.push_provider(ProviderInfo {
            id: PROVIDER_ID.to_string(),
            display_name: "EveryAPI".to_string(),
            api_key_env: "EVERYAPI_API_KEY".to_string(),
            base_url: base_url.to_string(),
            key_required: true,
            auth_status: AuthStatus::AutoDetected,
            model_count: 0,
            signup_url: Some("https://everyapi.ai".to_string()),
            regions: std::collections::HashMap::new(),
            media_capabilities: Vec::new(),
            available_models: Vec::new(),
            is_custom: false,
            cli_managed: true,
            proxy_url: None,
            discover_models: false,
        });
        true
    }

    /// Register an explicitly configured EveryAPI endpoint/key source.
    /// Unlike CLI-managed discovery, this entry is custom and is never rewritten from the EveryAPI credential process.
    pub fn ensure_explicit_everyapi(
        &mut self,
        base_url: &str,
        api_key_env: &str,
        credential_present: bool,
    ) -> bool {
        const PROVIDER_ID: &str = "everyapi";
        if self.suppressed_providers.contains(PROVIDER_ID) {
            return false;
        }
        let base_url = base_url.trim().trim_end_matches('/');
        let api_key_env = api_key_env.trim();
        if base_url.is_empty() || api_key_env.is_empty() {
            return false;
        }
        if let Some(provider) = self.providers.iter_mut().find(|p| p.id == PROVIDER_ID) {
            provider.base_url = base_url.to_string();
            provider.api_key_env = api_key_env.to_string();
            provider.auth_status = if credential_present {
                AuthStatus::Configured
            } else {
                AuthStatus::Missing
            };
            provider.is_custom = true;
            // Explicit configuration takes the entry back from CLI-managed discovery: its credentials now come from `api_key_env`.
            provider.cli_managed = false;
            return true;
        }
        self.push_provider(ProviderInfo {
            id: PROVIDER_ID.to_string(),
            display_name: "EveryAPI".to_string(),
            api_key_env: api_key_env.to_string(),
            base_url: base_url.to_string(),
            key_required: true,
            auth_status: if credential_present {
                AuthStatus::Configured
            } else {
                AuthStatus::Missing
            },
            model_count: 0,
            signup_url: Some("https://everyapi.ai".to_string()),
            regions: std::collections::HashMap::new(),
            media_capabilities: Vec::new(),
            available_models: Vec::new(),
            is_custom: true,
            cli_managed: false,
            proxy_url: None,
            discover_models: false,
        });
        true
    }

    /// Apply a batch of provider URL overrides from config.
    ///
    /// Each entry maps a provider ID to a custom base URL.
    /// Unknown providers are automatically added as custom OpenAI-compatible entries.
    /// Providers with explicit URL overrides are marked as configured since
    /// the user intentionally set them up (e.g. local proxies, custom endpoints).
    pub fn apply_url_overrides(&mut self, overrides: &BTreeMap<String, String>) {
        for (provider, url) in overrides {
            if self.set_provider_url(provider, url) {
                // Mark as configured so models from this provider show as available
                if let Some(p) = self.providers.iter_mut().find(|p| p.id == *provider) {
                    if p.auth_status == AuthStatus::Missing {
                        p.auth_status = AuthStatus::Configured;
                    }
                }
            }
        }
    }

    /// Set a per-provider proxy URL override.
    pub fn set_provider_proxy_url(&mut self, provider: &str, proxy_url: &str) {
        if let Some(p) = self.providers.iter_mut().find(|p| p.id == provider) {
            p.proxy_url = if proxy_url.is_empty() {
                None
            } else {
                Some(proxy_url.to_string())
            };
        }
    }

    /// Apply a batch of per-provider proxy URL overrides from config.
    pub fn apply_proxy_url_overrides(&mut self, overrides: &BTreeMap<String, String>) {
        for (provider, proxy_url) in overrides {
            self.set_provider_proxy_url(provider, proxy_url);
        }
    }

    /// Resolve provider region selections into URL overrides.
    ///
    /// For each entry in `region_selections` (provider ID → region name), looks up
    /// the region URL from the provider's `regions` map. Returns a map of provider
    /// IDs to resolved URLs that can be applied via [`apply_url_overrides`].
    ///
    /// Entries where the provider or region is not found are skipped with a warning.
    pub fn resolve_region_urls(
        &self,
        region_selections: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let mut resolved = BTreeMap::new();
        for (provider_id, region_name) in region_selections {
            if let Some(provider) = self.get_provider(provider_id) {
                if let Some(region_cfg) = provider.regions.get(region_name) {
                    resolved.insert(provider_id.clone(), region_cfg.base_url.clone());
                } else {
                    warn!(
                        "provider_regions: unknown region '{}' for provider '{}' \
                         (available: {:?})",
                        region_name,
                        provider_id,
                        provider.regions.keys().collect::<Vec<_>>()
                    );
                }
            } else {
                warn!(
                    "provider_regions: unknown provider '{}' — not found in catalog",
                    provider_id
                );
            }
        }
        resolved
    }

    /// Resolve provider region selections into API key env var overrides.
    ///
    /// For each entry in `region_selections` (provider ID → region name), looks up
    /// the region's `api_key_env` from the provider's `regions` map. Only returns
    /// entries where the region defines a custom `api_key_env`.
    ///
    /// The returned map can be merged into `config.provider_api_keys` so that
    /// [`KernelConfig::resolve_api_key_env`] picks up region-specific env vars.
    pub fn resolve_region_api_keys(
        &self,
        region_selections: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let mut resolved = BTreeMap::new();
        for (provider_id, region_name) in region_selections {
            if let Some(provider) = self.get_provider(provider_id) {
                if let Some(region_cfg) = provider.regions.get(region_name) {
                    if let Some(api_key_env) = &region_cfg.api_key_env {
                        resolved.insert(provider_id.clone(), api_key_env.clone());
                    }
                } else {
                    warn!(
                        "provider_regions: unknown region '{}' for provider '{}' \
                         (available: {:?})",
                        region_name,
                        provider_id,
                        provider.regions.keys().collect::<Vec<_>>()
                    );
                }
            } else {
                warn!(
                    "provider_regions: unknown provider '{}' — not found in catalog",
                    provider_id
                );
            }
        }
        resolved
    }

    /// List models filtered by tier.
    pub fn models_by_tier(&self, tier: ModelTier) -> Vec<&ModelCatalogEntry> {
        self.models.iter().filter(|m| m.tier == tier).collect()
    }

    /// Merge dynamically discovered models from a local provider.
    ///
    /// Accepts enriched metadata from Ollama's `/api/tags` response to infer
    /// capabilities (vision via the "clip" family, embeddings, thinking models).
    /// Falls back to conservative defaults when metadata is absent.
    /// Also updates the provider's `model_count`.
    ///
    /// # Token limits
    ///
    /// Capacity comes from the probe and is never guessed (#7780).
    /// Until this method stopped hardcoding `context_window: 131_072` / `max_output_tokens: 16_384`, a model behind an OpenAI-compatible gateway entered the catalog with a fabricated ceiling that every surface then presented as discovered fact, and that `manifest_helpers::resolve_context_window` accepted as a real value because its only test is `> 0`.
    /// The agent loop built that turn's `ContextBudget` from it, so an 8K model reached through a gateway got a 131K budget: compaction never fired, the prompt was packed past what the provider accepts, and the request failed *after* the input tokens were billed.
    /// The opposite error is just as silent — a 1M model clamped to 131K compacts away prompt content nobody asked to drop.
    ///
    /// # Vision capability
    ///
    /// The same rule, for the same reason, applies to `supports_vision` since #7957.
    /// An OpenAI-compatible gateway's `/v1/models` entry that declares `supports_vision` is believed in both directions and the entry is stamped `vision_known: true`; an Ollama `capabilities` array counts as a declaration too.
    /// When nothing declared it, `supports_vision` still carries [`infer_capabilities`]'s reading of the model's *name*, but the entry is stamped `vision_known: false` — and the request-build gate then treats it as [`librefang_types::model_catalog::VisionSupport::Unknown`] and sends the images anyway.
    /// A model behind a gateway is named by its operator (`team-default`, `fast`, a ticket id), so the heuristic is guessing; a wrong `false` used to reach `redact_images_for_text_only`, which swapped each image for its on-disk path and let the turn succeed looking like it had worked.
    ///
    /// So an entry gets numbers only when the endpoint supplied them.
    /// When it did not, both fields stay `0` and `limits_known` is `false`, and the `> 0` guards already present throughout the budget math fall through to `UNKNOWN_MODEL_CONTEXT_WINDOW` — whose warning names `agent.toml: model.context_window` as the operator's fix.
    /// A conservative window with a loud warning is recoverable; an invented one is not visible from either end.
    pub fn merge_discovered_models(
        &mut self,
        provider: &str,
        model_info: &[crate::provider_health::DiscoveredModelInfo],
    ) {
        // Index existing entries for this provider by lowercase ID so we can
        // both skip duplicates and selectively upgrade Local-tier entries
        // whose capability flags were inferred from a stale signal (e.g.
        // a previous probe before the user upgraded to Ollama ≥0.7, or a
        // first probe that lacked the explicit `capabilities` array).
        let mut existing_local: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut existing_non_local: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for (idx, m) in self.models.iter().enumerate() {
            if m.provider != provider {
                continue;
            }
            let key = m.id.to_lowercase();
            if m.tier == ModelTier::Local {
                existing_local.insert(key, idx);
            } else {
                existing_non_local.insert(key);
            }
        }

        let mut added = 0usize;
        for info in model_info {
            let key = info.name.to_lowercase();
            // A registry-shipped (non-Local) entry already covers this ID —
            // its curated metadata (pricing, context window, tested caps)
            // takes precedence over what a local probe reports.
            if existing_non_local.contains(&key) {
                continue;
            }
            let caps = resolve_discovered_capabilities(
                &info.name,
                info.families.as_deref(),
                &info.capabilities,
                info.supports_vision,
                info.supports_function_calling,
            );
            let DiscoveredCapabilities {
                supports_vision,
                vision_known,
                supports_tools,
                supports_streaming,
                supports_thinking,
            } = caps;
            let reported_context = info.context_window.filter(|v| *v > 0);
            let reported_max_output = info.max_output_tokens.filter(|v| *v > 0);
            let limits_known = reported_context.is_some() || reported_max_output.is_some();
            // Price arrives as a pair or not at all: the two figures come from the same gateway row, so a payload that states one and not the other is not a price the catalog can record without inventing its counterpart.
            let reported_price = info
                .input_cost_per_m
                .filter(|cost| cost.is_finite() && *cost >= 0.0)
                .zip(
                    info.output_cost_per_m
                        .filter(|cost| cost.is_finite() && *cost >= 0.0),
                );
            // Upgrade the previously-discovered Local entry in place when the
            // current probe reports stronger capabilities. An *inferred* capability never
            // downgrades: a transient probe that drops the `capabilities` array (e.g. an
            // older proxy in front of an upgraded Ollama) must not flip a
            // vision-capable model back to non-vision.
            // A *declared* one does replace what is there — see the `vision_known` branch below.
            if let Some(&idx) = existing_local.get(&key) {
                let entry = &mut self.models[idx];
                // A declared capability replaces whatever is on the entry, in either direction:
                // the provider has stated a fact, and a stale guess (or a stale declaration from
                // before the operator reconfigured the gateway) must not outrank it.
                // A *guess* still only ever upgrades, which is what the never-downgrade rule below
                // was always protecting — a probe that drops the `capabilities` array reports
                // `vision_known: false` and therefore cannot flip a known-vision model to blind.
                if vision_known {
                    entry.supports_vision = supports_vision;
                    entry.vision_known = true;
                } else if supports_vision {
                    entry.supports_vision = true;
                }
                if supports_thinking {
                    entry.supports_thinking = true;
                }
                if supports_tools {
                    entry.supports_tools = true;
                }
                if supports_streaming && !entry.supports_streaming {
                    entry.supports_streaming = true;
                }
                // Capacity follows the same never-downgrade rule as the capability flags, for the same reason: a probe that drops the capacity keys (an older proxy in front of an upgraded gateway) must not erase a number an earlier probe did report.
                // Only what is still unknown gets filled in.
                // Assigning `unwrap_or(0)` back onto a field that is already `0` is a no-op, which keeps this to one branch per field instead of a nested `if let`.
                if entry.context_window == 0 {
                    entry.context_window = reported_context.unwrap_or(0);
                }
                if entry.max_output_tokens == 0 {
                    entry.max_output_tokens = reported_max_output.unwrap_or(0);
                }
                if limits_known {
                    entry.limits_known = true;
                }
                // Price follows the same declared-wins rule the capability flags above use, and for the same reason: the gateway is stating a fact about its own model, so it replaces whatever a previous probe recorded.
                // Silence changes nothing.
                if let Some((input, output)) = reported_price {
                    entry.input_cost_per_m = input;
                    entry.output_cost_per_m = output;
                    entry.pricing_known = true;
                }
                continue;
            }
            let display = format!("{} ({})", info.name, provider);
            // `0` is the catalog's documented "unknown" encoding for both fields, and `limits_known` records *why* it is zero — so a surface can tell "this model has no token context" (image / audio) apart from "nobody told us this model's context".
            // See the `# Token limits` section above.
            self.models.push(ModelCatalogEntry {
                id: info.name.clone(),
                display_name: display,
                provider: provider.to_string(),
                tier: ModelTier::Local,
                context_window: reported_context.unwrap_or(0),
                max_output_tokens: reported_max_output.unwrap_or(0),
                limits_known,
                input_cost_per_m: reported_price.map_or(0.0, |(input, _)| input),
                output_cost_per_m: reported_price.map_or(0.0, |(_, output)| output),
                // `Default` says `true` for registry entries that predate the field and carry real
                // numbers; a probe result is not a declaration, so a gateway's silence about price
                // must record the absence instead of defaulting to free.
                // That rule is for operator-defined gateways only: one can be a paid proxy, which
                // is exactly what its silence leaves unknown and what metering's fallback to the
                // $1/$3 default rate is for. A *built-in local* provider serves its own weights,
                // so the same silence means free — `0.0/0.0` with `pricing_known: true`. Without
                // this split, pulling an untracked Ollama tag billed local inference at the
                // default rate and could exhaust a spend cap (#8369). The gate is the same one
                // `provider_health` uses to decide whether `/model/info` is even worth a request.
                pricing_known: reported_price.is_some()
                    || !crate::provider_health::is_operator_defined_gateway(provider),
                supports_tools,
                supports_vision,
                // The whole point of #7957: a freshly discovered gateway model records *whether*
                // its vision flag is a fact. `Default` says `true` because a registry entry that
                // omits the field is a curated declaration; a probe result is not, unless the
                // provider actually declared it, so this must be written explicitly.
                vision_known,
                supports_streaming,
                supports_thinking,
                aliases: Vec::new(),
                ..Default::default()
            });
            added += 1;
        }

        // Update model count on the provider
        if added > 0 {
            if let Some(p) = self.providers.iter_mut().find(|p| p.id == provider) {
                p.model_count = self
                    .models
                    .iter()
                    .filter(|m| m.provider == provider)
                    .count();
            }
        }
    }

    /// Replace a provider's registry snapshot with a successful live API response.
    /// Explicit custom entries survive reconciliation.
    /// All registry-derived entries are replaced so delisted models disappear.
    pub fn reconcile_live_provider_models(
        &mut self,
        provider: &str,
        available_models: Vec<String>,
        live_models: Vec<ModelCatalogEntry>,
    ) {
        replace_provider_snapshot(&mut self.models, provider, live_models);
        self.set_provider_available_models(provider, available_models);

        if let Some(p) = self.providers.iter_mut().find(|p| p.id == provider) {
            p.model_count = self
                .models
                .iter()
                .filter(|model| model.provider == provider)
                .count();
        }
    }

    /// Add a custom model at runtime.
    ///
    /// Returns `true` if the model was added, `false` if a model with the same
    /// ID **and** provider already exists (case-insensitive).
    pub fn add_custom_model(&mut self, entry: ModelCatalogEntry) -> bool {
        let lower_id = entry.id.to_lowercase();
        let lower_provider = entry.provider.to_lowercase();
        if self
            .models
            .iter()
            .any(|m| m.id.to_lowercase() == lower_id && m.provider.to_lowercase() == lower_provider)
        {
            return false;
        }
        for alias in &entry.aliases {
            let lower = alias.to_lowercase();
            self.aliases
                .entry(lower)
                .or_insert_with(|| entry.id.clone());
        }
        let provider = entry.provider.clone();
        self.models.push(entry);

        // Update provider model count
        if let Some(p) = self.providers.iter_mut().find(|p| p.id == provider) {
            p.model_count = self
                .models
                .iter()
                .filter(|m| m.provider == provider)
                .count();
        }
        true
    }

    /// Remove custom models by ID, optionally narrowed to one provider (both case-insensitive).
    ///
    /// Only removes models with `Custom` tier to prevent accidental deletion of builtin models.
    /// With `provider: None` every Custom entry with that ID is removed, whatever its provider.
    /// Recomputes `model_count` for each affected provider and drops the aliases the removed entries registered once their target ID no longer names any model.
    /// Returns the removed entries, so a caller can restore exactly those on rollback.
    pub fn remove_custom_model(
        &mut self,
        model_id: &str,
        provider: Option<&str>,
    ) -> Vec<ModelCatalogEntry> {
        let lower_id = model_id.to_lowercase();
        let lower_provider = provider.map(str::to_lowercase);
        let (removed, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.models).into_iter().partition(|m| {
                m.tier == ModelTier::Custom
                    && m.id.to_lowercase() == lower_id
                    && lower_provider
                        .as_deref()
                        .is_none_or(|p| m.provider.to_lowercase() == p)
            });
        self.models = kept;
        if removed.is_empty() {
            return removed;
        }

        let affected: std::collections::BTreeSet<&str> =
            removed.iter().map(|m| m.provider.as_str()).collect();
        for provider in affected {
            if let Some(p) = self.providers.iter_mut().find(|p| p.id == provider) {
                p.model_count = self
                    .models
                    .iter()
                    .filter(|m| m.provider == provider)
                    .count();
            }
        }

        // Only the aliases the removed entries registered themselves are pruned, and only while they still point at the removed ID.
        // An alias survives while any model (a builtin, or the same ID under another provider) still has that ID.
        // Aliases created through the alias API are left alone: they are persisted separately in aliases.toml, and the delete-then-re-add edit flow must not silently lose them.
        let target_gone = !self.models.iter().any(|m| m.id.to_lowercase() == lower_id);
        if target_gone {
            for alias in removed.iter().flat_map(|m| &m.aliases) {
                let key = alias.to_lowercase();
                if self
                    .aliases
                    .get(&key)
                    .is_some_and(|target| target.to_lowercase() == lower_id)
                {
                    self.aliases.remove(&key);
                }
            }
        }
        removed
    }

    /// Load custom models from a JSON file.
    ///
    /// Merges them into the catalog. Skips models that already exist.
    /// A missing file is normal and silent. Any other read failure, or a parse failure, is logged at WARN.
    /// On a parse failure the file is also renamed aside, so the next `save_custom_models` cannot overwrite the operator's only copy with just the models still in memory.
    pub fn load_custom_models(&mut self, path: &std::path::Path) {
        let data = match std::fs::read_to_string(path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(path = %path.display(), %e, "custom-models file ignored: read failed");
                return;
            }
        };
        let entries = match serde_json::from_str::<Vec<ModelCatalogEntry>>(&data) {
            Ok(entries) => entries,
            Err(e) => {
                tracing::warn!(path = %path.display(), %e, "custom-models file ignored: parse failed");
                let aside = path.with_extension(format!(
                    "json.corrupt-{}",
                    chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
                ));
                match std::fs::rename(path, &aside) {
                    Ok(()) => tracing::warn!(
                        path = %path.display(),
                        aside = %aside.display(),
                        "unparseable custom-models file moved aside; fix it and move it back to restore those models"
                    ),
                    Err(re) => tracing::warn!(
                        path = %path.display(),
                        aside = %aside.display(),
                        error = %re,
                        "failed to move unparseable custom-models file aside; the next custom-model add or delete will overwrite it"
                    ),
                }
                return;
            }
        };
        for entry in entries {
            // Same schema gate the TOML loaders apply: a hand-edited file can
            // carry a zero window or an unspellable reasoning token, and both
            // would otherwise reach request-building (#8616 review).
            if let Err(e) = entry.validate() {
                tracing::warn!(
                    path = %path.display(),
                    model = %entry.id,
                    provider = %entry.provider,
                    error = %e,
                    "Skipping invalid custom model entry"
                );
                continue;
            }
            self.add_custom_model(entry);
        }
    }

    /// Save all custom-tier models to a JSON file.
    ///
    /// Writes a sibling temp file and renames it over `path`, so a crash mid-write cannot leave a truncated file.
    pub fn save_custom_models(&self, path: &std::path::Path) -> Result<(), String> {
        let custom: Vec<&ModelCatalogEntry> = self
            .models
            .iter()
            .filter(|m| m.tier == ModelTier::Custom)
            .collect();
        let json = serde_json::to_string_pretty(&custom)
            .map_err(|e| format!("Failed to serialize custom models: {e}"))?;
        // A unique temp name per call, so two concurrent saves cannot rename each other's half-written file into place.
        let tmp = path.with_extension(format!("json.tmp-{}", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, json)
            .map_err(|e| format!("Failed to write custom models file: {e}"))?;
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("Failed to replace custom models file: {e}")
        })?;
        Ok(())
    }

    /// Save the alias map to an `aliases.toml` file in the format read at boot.
    ///
    /// Serialises the full alias map (both user-added and model-registered
    /// aliases) so `create_alias` / `delete_alias` survive a daemon restart.
    /// Round-trips through [`AliasesCatalogFile`], the same struct the boot
    /// loader deserialises in `from_sources` and `load_cached_catalog`.
    pub fn save_aliases(&self, path: &std::path::Path) -> Result<(), String> {
        let file = AliasesCatalogFile {
            aliases: self.aliases.clone(),
        };
        let toml = toml::to_string_pretty(&file)
            .map_err(|e| format!("Failed to serialize aliases: {e}"))?;
        std::fs::write(path, toml).map_err(|e| format!("Failed to write aliases file: {e}"))?;
        Ok(())
    }

    /// Load a single TOML catalog file and merge its contents into the catalog.
    ///
    /// The file may contain an optional `[provider]` section and a `[[models]]`
    /// array. This is the unified format shared between the main repository
    /// (`catalog/providers/*.toml`) and the community model-catalog repository
    /// (`providers/*.toml`).
    ///
    /// Models that already exist (by ID + provider) are skipped.
    /// If a `[provider]` section is present and the provider is not yet
    /// registered, it is added.
    pub fn load_catalog_file(&mut self, path: &std::path::Path) -> Result<usize, String> {
        let data = std::fs::read_to_string(path)
            .map_err(|e| format!("Failed to read catalog file {}: {e}", path.display()))?;
        let file: ModelCatalogFile = toml::from_str(&data)
            .map_err(|e| format!("Failed to parse catalog file {}: {e}", path.display()))?;
        Ok(self.merge_catalog_file(file))
    }

    /// Merge a parsed [`ModelCatalogFile`] into the catalog.
    ///
    /// Returns the number of new models added.
    pub fn merge_catalog_file(&mut self, file: ModelCatalogFile) -> usize {
        // Merge provider info if present
        let file_provider_id = file.provider.as_ref().map(|p| p.id.clone());
        if let Some(prov_toml) = file.provider {
            let provider_id = prov_toml.id.clone();
            if self.providers.iter().any(|p| p.id == provider_id) {
                // Update existing provider's base_url and display_name if they differ
                if let Some(existing) = self.providers.iter_mut().find(|p| p.id == provider_id) {
                    existing.base_url = prov_toml.base_url;
                    existing.display_name = prov_toml.display_name;
                    // Keep the previous env var when catalog payload omits/empties it.
                    if !prov_toml.api_key_env.trim().is_empty() {
                        existing.api_key_env = prov_toml.api_key_env;
                    }
                    existing.key_required = prov_toml.key_required;
                    // A provider file is an explicit configuration, so it takes the entry back from CLI-managed discovery.
                    //
                    // Unconditional, and specifically not tied to the `api_key_env` branch above: this function has already overwritten `base_url` either way, so leaving the entry CLI-managed would let the next credential refresh rewrite the endpoint the file just set.
                    // Only EveryAPI ever sets the flag, so clearing it is a no-op for every other provider.
                    existing.cli_managed = false;
                }
            } else {
                self.push_provider(prov_toml.into());
            }
        }

        // Merge models
        let mut added = 0usize;
        for mut model in file.models {
            // Back-fill provider from the [provider] section when the model
            // entry omits it (common in community catalog files).
            if model.provider.is_empty() {
                if let Some(ref pid) = file_provider_id {
                    model.provider = pid.clone();
                } else {
                    // No provider info at all — skip this model
                    continue;
                }
            }
            // Modality-aware schema gate (see ModelCatalogEntry::validate).
            if let Err(e) = model.validate() {
                tracing::warn!("Skipping invalid catalog entry: {e}");
                continue;
            }
            let lower_id = model.id.to_lowercase();
            let lower_provider = model.provider.to_lowercase();
            if self.models.iter().any(|m| {
                m.id.to_lowercase() == lower_id && m.provider.to_lowercase() == lower_provider
            }) {
                continue;
            }
            // Register aliases from the model
            for alias in &model.aliases {
                let lower = alias.to_lowercase();
                self.aliases
                    .entry(lower)
                    .or_insert_with(|| model.id.clone());
            }
            let provider_id = model.provider.clone();
            self.models.push(model);
            added += 1;

            // Update provider model count
            if let Some(p) = self.providers.iter_mut().find(|p| p.id == provider_id) {
                p.model_count = self
                    .models
                    .iter()
                    .filter(|m| m.provider == provider_id)
                    .count();
            }
        }
        added
    }

    /// Load all `*.toml` catalog files from a directory.
    ///
    /// This handles both the builtin `catalog/providers/` directory and the
    /// cached community catalog at `~/.librefang/cache/catalog/providers/`.
    /// Also loads an `aliases.toml` file if present in the directory or its
    /// parent.
    ///
    /// Returns the total number of new models added.
    pub fn load_cached_catalog(&mut self, dir: &std::path::Path) -> Result<usize, String> {
        if !dir.is_dir() {
            return Ok(0);
        }

        let mut total_added = 0usize;

        // Load all *.toml files in the directory
        let entries = std::fs::read_dir(dir)
            .map_err(|e| format!("Failed to read directory {}: {e}", dir.display()))?;

        for entry in entries {
            let entry = entry.map_err(|e| format!("Failed to read dir entry: {e}"))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("toml") {
                match self.load_catalog_file(&path) {
                    Ok(n) => total_added += n,
                    Err(e) => {
                        tracing::warn!("Skipping catalog file {}: {e}", path.display());
                    }
                }
            }
        }

        // Try loading aliases.toml from the directory or its parent
        for aliases_path in &[
            dir.join("aliases.toml"),
            dir.parent()
                .map(|p| p.join("aliases.toml"))
                .unwrap_or_default(),
        ] {
            if aliases_path.is_file() {
                match std::fs::read_to_string(aliases_path) {
                    Ok(data) => match toml::from_str::<AliasesCatalogFile>(&data) {
                        Ok(aliases_file) => {
                            for (alias, canonical) in aliases_file.aliases {
                                self.aliases
                                    .entry(alias.to_lowercase())
                                    .or_insert(canonical);
                            }
                        }
                        Err(e) => {
                            // A syntax error here previously dropped every
                            // alias silently — model lookups by alias then
                            // 404'd with no explanation.
                            tracing::warn!(
                                path = %aliases_path.display(),
                                %e,
                                "aliases.toml ignored: parse failed"
                            );
                        }
                    },
                    Err(e) => {
                        tracing::warn!(
                            path = %aliases_path.display(),
                            %e,
                            "aliases.toml ignored: read failed"
                        );
                    }
                }
                break;
            }
        }

        Ok(total_added)
    }

    /// Load cached catalog from the shared registry checkout at
    /// `home_dir/registry/providers/`.
    ///
    /// Prior to the registry-unify refactor this read from
    /// `home_dir/cache/catalog/providers/`, which was a copy of the same
    /// data. Reading `registry/providers/` directly eliminates the copy
    /// step and guarantees the catalog is never staler than what
    /// `registry_sync` last pulled.
    pub fn load_cached_catalog_for(&mut self, home_dir: &std::path::Path) {
        let providers_dir = home_dir.join("registry").join("providers");
        if providers_dir.exists() {
            match self.load_cached_catalog(&providers_dir) {
                Ok(n) => {
                    if n > 0 {
                        tracing::info!("Loaded {n} cached community models");
                    }
                }
                Err(e) => tracing::warn!("Failed to load cached catalog: {e}"),
            }
        }
    }

    /// Load user-defined models from `home_dir/model_catalog.toml`.
    ///
    /// User models override builtins and cached models by ID.
    pub fn load_user_catalog_for(&mut self, home_dir: &std::path::Path) {
        let user_catalog = home_dir.join("model_catalog.toml");
        if user_catalog.exists() {
            match self.load_catalog_file(&user_catalog) {
                Ok(n) => {
                    if n > 0 {
                        tracing::info!(
                            "Loaded {n} user-defined models from {}",
                            user_catalog.display()
                        );
                    }
                }
                Err(e) => tracing::warn!("Failed to load user model catalog: {e}"),
            }
        }
    }
}

impl Default for ModelCatalog {
    fn default() -> Self {
        let home = resolve_home_dir();
        Self::new(&home)
    }
}

/// Resolve the librefang home directory from `LIBREFANG_HOME` or `~/.librefang`.
///
/// Used only as a fallback for `Default` impl and standalone usage.
/// Kernel code should always pass `config.home_dir` explicitly.
fn resolve_home_dir() -> std::path::PathBuf {
    std::env::var("LIBREFANG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            dirs::home_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join(".librefang")
        })
}

// ---------------------------------------------------------------------------
// Unit tests for infer_capabilities
// ---------------------------------------------------------------------------

#[cfg(test)]
mod infer_capabilities_tests {
    use super::infer_capabilities;

    fn families(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn embedding_model_has_no_capabilities() {
        assert_eq!(
            infer_capabilities("nomic-embed-text:latest", None),
            (false, false, false)
        );
        assert_eq!(
            infer_capabilities("bge-embedding:latest", None),
            (false, false, false)
        );
        // embedding check wins even when families contains "clip"
        assert_eq!(
            infer_capabilities("clip-embed:latest", Some(&families(&["clip"]))),
            (false, false, false)
        );
    }

    #[test]
    fn vision_model_detected_via_clip_family() {
        assert_eq!(
            infer_capabilities("llava:latest", Some(&families(&["llama", "clip"]))),
            (true, true, false)
        );
        assert_eq!(
            infer_capabilities("moondream:latest", Some(&families(&["clip"]))),
            (true, true, false)
        );
        // clip family match is case-insensitive
        assert_eq!(
            infer_capabilities("llava:7b", Some(&families(&["CLIP"]))),
            (true, true, false)
        );
    }

    #[test]
    fn plain_chat_model_gets_tools_only() {
        assert_eq!(
            infer_capabilities("llama3.2:latest", Some(&families(&["llama"]))),
            (false, true, false)
        );
        assert_eq!(infer_capabilities("mistral:7b", None), (false, true, false));
    }

    #[test]
    fn thinking_models_detected_by_name() {
        assert_eq!(
            infer_capabilities("deepseek-r1:8b", None),
            (false, true, true)
        );
        assert_eq!(infer_capabilities("qwq:32b", None), (false, true, true));
        assert_eq!(infer_capabilities("qwen3:8b", None), (false, true, true));
        assert_eq!(
            infer_capabilities("marco-o1:latest", None),
            (false, true, true)
        );
        // :r1 tag variant
        assert_eq!(
            infer_capabilities("some-model:r1", None),
            (false, true, true)
        );
        // /r1 path variant
        assert_eq!(
            infer_capabilities("vendor/r1:latest", None),
            (false, true, true)
        );
    }

    #[test]
    fn vision_and_thinking_can_combine() {
        // hypothetical future model that is both vision + thinking
        let fs = families(&["llama", "clip"]);
        let (vision, tools, thinking) = infer_capabilities("deepseek-r1-vision:latest", Some(&fs));
        assert!(vision);
        assert!(tools);
        assert!(thinking);
    }
}

// ---------------------------------------------------------------------------
// Background key validation
// ---------------------------------------------------------------------------

/// Probe a single provider's API key via a lightweight `GET /models` request.
///
/// Returns:
/// - `Some(true)`  — HTTP 2xx or 429 (rate-limited = key is valid)
/// - `Some(false)` — HTTP 401 or 403 (key rejected by provider)
/// - `None`        — network error, 404, 5xx, etc. (don't update status)
///
/// Result of probing a provider's API key.
#[derive(Debug)]
pub struct ProbeResult {
    /// Whether the key is valid (true), invalid (false), or unknown (None).
    pub key_valid: Option<bool>,
    /// Model IDs available on this provider (empty if key invalid or models
    /// could not be listed, e.g. rate-limited or non-OpenAI-compatible).
    pub available_models: Vec<String>,
    /// Rich live entries when the provider exposes model metadata.
    ///
    /// OpenRouter returns context, pricing, modalities, and supported parameters from `/models`; these entries replace its static snapshot.
    pub live_models: Vec<ModelCatalogEntry>,
    /// True only when `/models` returned a successful, parseable list.
    pub model_list_fetched: bool,
}

#[derive(Debug)]
pub struct ProviderModelSnapshot {
    pub available_models: Vec<String>,
    pub live_models: Vec<ModelCatalogEntry>,
}

/// Fetch OpenRouter's public model catalog without using an API key.
///
/// Key validation is intentionally separate.
/// `/models` is public, so a 200 response proves catalog reachability rather than configured-key validity.
pub async fn fetch_openrouter_model_snapshot(
    base_url: &str,
) -> Result<ProviderModelSnapshot, String> {
    fetch_openrouter_model_snapshot_with_client(crate::provider_health::probe_client(), base_url)
        .await
}

async fn fetch_openrouter_model_snapshot_with_client(
    client: &reqwest::Client,
    base_url: &str,
) -> Result<ProviderModelSnapshot, String> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("OpenRouter model request failed: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!(
            "OpenRouter model request returned HTTP {}",
            status.as_u16()
        ));
    }

    let body = response
        .json::<serde_json::Value>()
        .await
        .map_err(|error| format!("OpenRouter model response was invalid JSON: {error}"))?;
    let available_models = extract_available_model_ids(&body)
        .filter(|models| !models.is_empty())
        .ok_or_else(|| "OpenRouter model response contained no models".to_string())?;
    let live_models = parse_openrouter_model_entries(&body);
    if live_models.is_empty() {
        return Err("OpenRouter model response contained no usable models".to_string());
    }

    Ok(ProviderModelSnapshot {
        available_models,
        live_models,
    })
}

pub async fn probe_api_key(provider_id: &str, base_url: &str, api_key: &str) -> ProbeResult {
    let client = crate::provider_health::probe_client();

    if provider_id.eq_ignore_ascii_case("openrouter") {
        let auth_url = format!("{}/key", base_url.trim_end_matches('/'));
        let (auth_response, snapshot) = tokio::join!(
            client
                .get(auth_url)
                .header("Authorization", format!("Bearer {api_key}"))
                .send(),
            fetch_openrouter_model_snapshot_with_client(client, base_url),
        );
        let key_valid = match auth_response {
            Ok(response) => match response.status().as_u16() {
                200..=299 | 429 => Some(true),
                401 | 403 => Some(false),
                _ => None,
            },
            Err(_) => None,
        };
        let (available_models, live_models, model_list_fetched) = match snapshot {
            Ok(snapshot) => (snapshot.available_models, snapshot.live_models, true),
            Err(_) => (Vec::new(), Vec::new(), false),
        };
        return ProbeResult {
            key_valid,
            available_models,
            live_models,
            model_list_fetched,
        };
    }

    let url = format!("{}/models", base_url.trim_end_matches('/'));

    let req = match provider_id.to_lowercase().as_str() {
        "anthropic" => client
            .get(&url)
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01"),
        "gemini" => client.get(&url).header("x-goog-api-key", api_key),
        _ => client
            .get(&url)
            .header("Authorization", format!("Bearer {api_key}")),
    };

    let resp = match req.send().await {
        Ok(r) => r,
        Err(_) => {
            return ProbeResult {
                key_valid: None,
                available_models: Vec::new(),
                live_models: Vec::new(),
                model_list_fetched: false,
            }
        }
    };

    let status = resp.status().as_u16();
    tracing::debug!(provider = %provider_id, http_status = status, "provider key probe");

    match status {
        200..=299 => {
            // Key is valid — try to extract model IDs from the response body.
            let body = resp.json::<serde_json::Value>().await.ok();
            let extracted_models = body.as_ref().and_then(extract_available_model_ids);
            let model_list_fetched = extracted_models.is_some();
            let models = extracted_models.unwrap_or_default();
            let live_models = if provider_id.eq_ignore_ascii_case("openrouter") {
                body.as_ref()
                    .map(parse_openrouter_model_entries)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            ProbeResult {
                key_valid: Some(true),
                available_models: models,
                live_models,
                model_list_fetched,
            }
        }
        429 => ProbeResult {
            key_valid: Some(true), // rate-limited but key is valid
            available_models: Vec::new(),
            live_models: Vec::new(),
            model_list_fetched: false,
        },
        401 | 403 => ProbeResult {
            key_valid: Some(false),
            available_models: Vec::new(),
            live_models: Vec::new(),
            model_list_fetched: false,
        },
        _ => ProbeResult {
            key_valid: None, // transient / unknown — don't penalise
            available_models: Vec::new(),
            live_models: Vec::new(),
            model_list_fetched: false,
        },
    }
}

fn extract_available_model_ids(body: &serde_json::Value) -> Option<Vec<String>> {
    // OpenAI-compatible format: { "data": [{ "id": "gpt-4o" }, ...] }
    // Gemini format: { "models": [{ "name": "models/gemini-..." }, ...] }
    if let Some(arr) = body.get("data").and_then(|d| d.as_array()) {
        Some(
            arr.iter()
                .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(String::from))
                .collect(),
        )
    } else {
        body.get("models").and_then(|d| d.as_array()).map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    m.get("name")
                        .or_else(|| m.get("id"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.strip_prefix("models/").unwrap_or(s).to_string())
                })
                .collect()
        })
    }
}

/// A catalog / override capacity limit as `Option`: `0` means "unknown" and
/// must never reach budget math as a limit (refs #7774, and the rule
/// `ModelCatalogEntry::context_window` documents for its own fields).
fn known(value: u64) -> Option<u64> {
    (value > 0).then_some(value)
}

/// Rank one capacity limit's two candidate layers and report which answered
/// (refs #7774).
///
/// The operator override outranks the catalog because it exists to correct it.
/// Value and [`LimitSource`] come out of the same expression so they cannot
/// disagree: a caller that recomputed the provenance separately would
/// eventually label an override as a catalog value, which is precisely the
/// confusion #7774's item 5 is about.
fn rank_limit(
    override_value: Option<u64>,
    catalog_value: Option<u64>,
) -> (Option<u64>, LimitSource) {
    match (override_value, catalog_value) {
        (Some(v), _) => (Some(v), LimitSource::Override),
        (None, Some(v)) => (Some(v), LimitSource::Catalog),
        (None, None) => (None, LimitSource::Unknown),
    }
}

fn parse_openrouter_model_entries(body: &serde_json::Value) -> Vec<ModelCatalogEntry> {
    let Some(models) = body.get("data").and_then(|data| data.as_array()) else {
        return Vec::new();
    };

    models
        .iter()
        .filter_map(|model| {
            let raw_id = model.get("id")?.as_str()?.trim();
            if raw_id.is_empty() {
                return None;
            }

            let context_window = model
                .get("context_length")
                .and_then(serde_json::Value::as_u64)
                .filter(|value| *value > 0)
                .unwrap_or(131_072);
            let max_output_tokens = model
                .pointer("/top_provider/max_completion_tokens")
                .and_then(serde_json::Value::as_u64)
                .filter(|value| *value > 0)
                .unwrap_or_else(|| context_window.min(16_384));
            let supported_parameters = model
                .get("supported_parameters")
                .and_then(serde_json::Value::as_array);
            let supports_parameter = |wanted: &str| {
                supported_parameters.is_some_and(|parameters| {
                    parameters
                        .iter()
                        .any(|parameter| parameter.as_str() == Some(wanted))
                })
            };
            // A present `input_modalities` array is OpenRouter declaring the model's inputs, and it
            // is authoritative in both directions. An absent one is OpenRouter saying nothing, so
            // the resulting `false` is a placeholder and `vision_known` records that (#7957) —
            // otherwise a listing shape change would silently mark every model blind and strip
            // images from requests that used to carry them.
            let input_modalities = model
                .pointer("/architecture/input_modalities")
                .and_then(serde_json::Value::as_array);
            let supports_vision = input_modalities.is_some_and(|modalities| {
                modalities
                    .iter()
                    .any(|modality| modality.as_str() == Some("image"))
            });

            let input_cost_per_m = openrouter_price_per_million(model, "prompt");
            let output_cost_per_m = openrouter_price_per_million(model, "completion");
            Some(ModelCatalogEntry {
                id: format!("openrouter/{raw_id}"),
                display_name: model
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or(raw_id)
                    .to_string(),
                provider: "openrouter".to_string(),
                tier: ModelTier::Balanced,
                context_window,
                max_output_tokens,
                input_cost_per_m: input_cost_per_m.unwrap_or_default(),
                output_cost_per_m: output_cost_per_m.unwrap_or_default(),
                pricing_known: input_cost_per_m.is_some() && output_cost_per_m.is_some(),
                supports_tools: supports_parameter("tools"),
                supports_vision,
                vision_known: input_modalities.is_some(),
                supports_streaming: true,
                supports_thinking: supports_parameter("reasoning")
                    || supports_parameter("include_reasoning"),
                aliases: Vec::new(),
                ..Default::default()
            })
        })
        .collect()
}

fn openrouter_price_per_million(model: &serde_json::Value, field: &str) -> Option<f64> {
    model
        .get("pricing")
        .and_then(|pricing| pricing.get(field))
        .and_then(serde_json::Value::as_str)
        .and_then(|price| price.parse::<f64>().ok())
        .filter(|price| price.is_finite() && *price >= 0.0)
        .map(|price| price * 1_000_000.0)
}

#[cfg(test)]
mod tests;
