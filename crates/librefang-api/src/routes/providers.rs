//! Model catalog, provider management, and Copilot OAuth handlers.

/// Build routes for the model/provider domain.
pub fn router() -> axum::Router<std::sync::Arc<super::AppState>> {
    axum::Router::new()
        .route("/models", axum::routing::get(list_models))
        .route(
            "/models/aliases",
            axum::routing::get(list_aliases).post(create_alias),
        )
        .route(
            "/models/aliases/{alias}",
            axum::routing::delete(delete_alias),
        )
        .route("/models/custom", axum::routing::post(add_custom_model))
        .route(
            "/models/custom/{*id}",
            axum::routing::delete(remove_custom_model),
        )
        .route(
            "/models/overrides/{*id}",
            axum::routing::get(get_model_overrides)
                .put(set_model_overrides)
                .delete(delete_model_overrides),
        )
        .route("/models/{*id}", axum::routing::get(get_model))
        .route(
            "/model-router/profiles",
            axum::routing::get(list_model_router_profiles),
        )
        .route("/providers", axum::routing::get(list_providers))
        .route("/catalog/update", axum::routing::post(catalog_update))
        .route("/catalog/status", axum::routing::get(catalog_status))
        .route(
            "/providers/ollama/detect",
            axum::routing::get(detect_ollama),
        )
        .route(
            "/providers/github-copilot/oauth/start",
            axum::routing::post(copilot_oauth_start),
        )
        .route(
            "/providers/github-copilot/oauth/poll/{poll_id}",
            axum::routing::get(copilot_oauth_poll),
        )
        .route(
            "/providers/{name}/key",
            axum::routing::post(set_provider_key).delete(delete_provider_key),
        )
        .route(
            "/providers/{name}/enable",
            axum::routing::post(enable_provider),
        )
        .route("/providers/{name}/test", axum::routing::post(test_provider))
        .route(
            "/providers/{name}/url",
            axum::routing::put(set_provider_url),
        )
        // Opt a custom OpenAI-compatible provider into live model discovery (#6702).
        .route(
            "/providers/{name}/discovery",
            axum::routing::put(set_provider_discovery),
        )
        .route("/providers/{name}", axum::routing::get(get_provider))
        .route(
            "/providers/{name}/default",
            axum::routing::post(set_default_provider),
        )
        // Credential pools (#4965) — list per-provider key-rotation pool
        // status, with redacted snapshots and cooldown/usage telemetry.
        .route(
            "/credential-pools",
            axum::routing::get(list_credential_pools),
        )
}

use super::skills::{remove_secret_env, write_secret_env};
use super::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use dashmap::DashMap;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use crate::types::ApiErrorResponse;

/// Serializes the read-modify-write cycle on `data/provider_discovery.json` between concurrent PUTs (#8411).
///
/// The handler mutates the in-memory preference, loads a fresh catalog snapshot, and saves it; without this lock, two PUTs can interleave so the older snapshot lands last and drops the newer preference, even though both callers were answered 200.
static DISCOVERY_PREFS_WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn scrubbed_provider_error(
    operation: &'static str,
    error: impl std::fmt::Display,
) -> (StatusCode, Json<serde_json::Value>) {
    tracing::error!(%error, operation, "provider operation failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({"error": "Internal server error"})),
    )
}

pub(crate) fn parse_codex_configured_model(body: &str) -> Option<String> {
    let value: toml::Value = toml::from_str(body).ok()?;
    let model = value.get("model")?.as_str()?.trim();
    (!model.is_empty()).then(|| model.to_string())
}

pub(crate) fn detect_codex_configured_model() -> Option<String> {
    // Honour CODEX_HOME like the Codex CLI does so we read the same config file it will run with.
    let codex_dir = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))?;
    parse_codex_configured_model(&std::fs::read_to_string(codex_dir.join("config.toml")).ok()?)
}

/// Parse Claude Code's configured model from a `settings.json` body — top-level `model`, else `env.ANTHROPIC_MODEL`; reads only the id, never the token beside it.
pub(crate) fn parse_claude_code_settings_model(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let from = |v: Option<&serde_json::Value>| {
        v.and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    from(value.get("model"))
        .or_else(|| from(value.get("env").and_then(|e| e.get("ANTHROPIC_MODEL"))))
}

/// Read the model Claude Code is configured to run: `ANTHROPIC_MODEL` env first, then a `settings.json` `model` resolved from `config_dir_override` (the active CLI-profile dir), else `CLAUDE_CONFIG_DIR`, else `~/.claude` — matching what the spawned CLI actually reads. Surfaces e.g. a Kimi id pointed at via `ANTHROPIC_BASE_URL`.
pub(crate) fn detect_claude_code_configured_model(
    config_dir_override: Option<&std::path::Path>,
) -> Option<String> {
    if let Some(model) = std::env::var("ANTHROPIC_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(model);
    }
    let config_dir = config_dir_override
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from))
        .or_else(|| dirs::home_dir().map(|h| h.join(".claude")))?;
    parse_claude_code_settings_model(
        &std::fs::read_to_string(config_dir.join("settings.json")).ok()?,
    )
}

/// Parse the active model name from a Gemini-CLI-style `settings.json` body (used by Gemini CLI and its Qwen Code fork): the nested `model.name` field.
pub(crate) fn parse_gemini_style_settings_model(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let name = value.get("model")?.get("name")?.as_str()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Read the model Gemini CLI is configured to run: `GEMINI_MODEL` env first (its documented precedence), then `~/.gemini/settings.json` `model.name`; surfaces a Gemini model the catalog doesn't ship (e.g. a 3.x preview).
pub(crate) fn detect_gemini_cli_configured_model() -> Option<String> {
    if let Some(model) = std::env::var("GEMINI_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(model);
    }
    let dir = dirs::home_dir()?.join(".gemini");
    parse_gemini_style_settings_model(&std::fs::read_to_string(dir.join("settings.json")).ok()?)
}

/// Read the model Qwen Code is configured to run: `~/.qwen/settings.json` `model.name` (the documented active-model selector for the Gemini-CLI fork); surfaces an OpenAI-compatible id pointed at via its `modelProviders`.
pub(crate) fn detect_qwen_code_configured_model() -> Option<String> {
    let dir = dirs::home_dir()?.join(".qwen");
    parse_gemini_style_settings_model(&std::fs::read_to_string(dir.join("settings.json")).ok()?)
}

/// Expand a leading `~/` against the home dir (mirrors the kernel's CLI-profile path resolution in boot.rs).
fn expand_tilde(path: &str) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    std::path::PathBuf::from(path)
}

/// First Claude Code CLI-profile dir (with `~/` expansion) when `default_model` has claude-code profile rotation active — the `settings.json` the spawned CLI actually reads. `None` otherwise, so detection falls back to `CLAUDE_CONFIG_DIR` / `~/.claude`.
fn claude_code_profile_config_dir(
    default_model: &librefang_types::config::DefaultModelConfig,
) -> Option<std::path::PathBuf> {
    if !matches!(
        default_model.provider.as_str(),
        "claude_code" | "claude-code"
    ) {
        return None;
    }
    default_model
        .cli_profile_dirs
        .first()
        .map(|p| expand_tilde(p))
}

/// Detect, for every CLI passthrough provider, the model it is configured to run (read live from the tool's own config), as `(provider_id, label, model)`. `claude_profile_dir` is the resolved first profile dir from active claude-code rotation so detection reads the same `settings.json` the spawned CLI uses.
fn detect_cli_configured_models_blocking(
    claude_profile_dir: Option<&std::path::Path>,
) -> Vec<(&'static str, &'static str, String)> {
    let mut out = Vec::new();
    if let Some(m) = detect_codex_configured_model() {
        out.push(("codex-cli", "Codex CLI", m));
    }
    if let Some(m) = detect_claude_code_configured_model(claude_profile_dir) {
        out.push(("claude-code", "Claude Code", m));
    }
    if let Some(m) = detect_gemini_cli_configured_model() {
        out.push(("gemini-cli", "Gemini CLI", m));
    }
    if let Some(m) = detect_qwen_code_configured_model() {
        out.push(("qwen-code", "Qwen Code", m));
    }
    out
}

async fn detect_cli_configured_models(
    claude_profile_dir: Option<std::path::PathBuf>,
) -> Vec<(&'static str, &'static str, String)> {
    match tokio::task::spawn_blocking(move || {
        detect_cli_configured_models_blocking(claude_profile_dir.as_deref())
    })
    .await
    {
        Ok(models) => models,
        Err(error) => {
            tracing::warn!(%error, "CLI model config detection task failed");
            Vec::new()
        }
    }
}

/// Synthesized catalog row for a CLI provider's live-detected model, or `None` when the id is already a catalog model (`id_already_known`) or filtered out by `available_only`. Dedup is against the *whole* catalog, not the (possibly tier-filtered) response slice, so a `?tier=custom` query can't re-surface a catalog default as a sentinel-0 row. Pure (no FS/env) so dedup/filter/shape stay unit-testable.
fn synthesized_cli_model_row(
    provider: &str,
    label: &str,
    configured: &str,
    id_already_known: bool,
    available: bool,
    available_only: bool,
) -> Option<serde_json::Value> {
    if id_already_known || (available_only && !available) {
        return None;
    }
    Some(serde_json::json!({
        "id": format!("{provider}/{configured}"),
        "display_name": format!("{configured} ({label})"),
        "provider": provider,
        "tier": "custom",
        "modality": "text",
        // Unknown at config-read time; the agent loop resolves the real window
        // from model_metadata when the CLI runs. `0` is the catalog's documented
        // "unknown" sentinel.
        "context_window": 0,
        "max_output_tokens": 0,
        "input_cost_per_m": 0.0,
        "output_cost_per_m": 0.0,
        "pricing_known": true,
        // The zeroes above are unknown, not inapplicable — this row is built from a CLI config file that states no capacity at all.
        "limits_known": false,
        // Text CLI models have no per-image pricing, but emit the keys (null) so
        // the row's shape matches every catalog row in the same response.
        "image_input_cost_per_m": serde_json::Value::Null,
        "image_output_cost_per_m": serde_json::Value::Null,
        "supports_tools": true,
        "supports_vision": false,
        "supports_streaming": true,
        "supports_thinking": false,
        "capabilities_catalog": {
            "supports_tools": true,
            "supports_vision": false,
            "supports_streaming": true,
            "supports_thinking": false,
        },
        // Emit the key so this row's shape matches every catalog row in the
        // same response (#7774). Both sides are the "unknown" sentinel: there
        // is no catalog entry behind a synthesized CLI row to revert to.
        "limits_catalog": {
            "context_window": 0,
            "max_output_tokens": 0,
        },
        "aliases": [],
        "available": available,
        // Marks this row as derived from the live CLI config rather than the
        // static catalog (UI/debug hint, and the dashboard's "not deletable" signal).
        "source": "cli_config",
    }))
}

#[utoipa::path(
    get,
    path = "/api/models",
    tag = "models",
    operation_id = "list_all_models",
    params(
        ("provider" = Option<String>, Query, description = "Filter by provider"),
        ("tier" = Option<String>, Query, description = "Filter by model tier"),
        ("available" = Option<bool>, Query, description = "Only show available models"),
    ),
    responses(
        (status = 200, description = "List available models", body = Vec<serde_json::Value>)
    )
)]
pub async fn list_models(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let provider_filter = params.get("provider").map(|s| s.to_lowercase());
    let tier_filter = params.get("tier").map(|s| s.to_lowercase());
    let available_only = params
        .get("available")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);
    let openrouter_in_scope = provider_filter
        .as_deref()
        .map(|provider| provider == "openrouter")
        .unwrap_or(true);
    if openrouter_in_scope {
        if let Err(error) = crate::openrouter_catalog::refresh_if_stale(&state.kernel).await {
            tracing::warn!(%error, "OpenRouter live catalog unavailable; using checked-in snapshot");
        }
    }
    let everyapi_in_scope = provider_filter
        .as_deref()
        .map(|provider| provider == "everyapi")
        .unwrap_or(true);
    if everyapi_in_scope {
        if let Err(error) = crate::everyapi_catalog::refresh_if_stale(&state.kernel).await {
            tracing::warn!(%error, "EveryAPI live catalog unavailable; using registered snapshot");
        }
    }
    // Every other provider used to be served from the checked-in catalogue alone, which has nothing to show for a self-hosted OpenAI-compatible gateway: the model ids there are the operator's own, so no snapshot can ship them (#7775).
    // The probe below is the same `/models` listing the periodic loop and `GET /api/providers` already query — this handler previously only *read* `provider_probe_cache` for the #3191 filter and never filled it, so a `/api/models` call that arrived before either of those had run reported the gateway as having no models at all.
    refresh_discovered_models(&state, provider_filter.as_deref()).await;
    let cli_tier_ok = tier_filter
        .as_deref()
        .map(|t| t == "custom")
        .unwrap_or(true);
    let cli_configured_models = if cli_tier_ok {
        let claude_profile_dir =
            claude_code_profile_config_dir(&state.kernel.config_ref().default_model);
        detect_cli_configured_models(claude_profile_dir).await
    } else {
        Vec::new()
    };
    let catalog = state.kernel.model_catalog_ref().load();

    // Pre-compute the live-discovered model ID set per local provider so we
    // can hide static catalog entries whose IDs aren't actually exposed by
    // the user's running daemon. Issue #3191: a user pointing the `ollama`
    // provider slot at Lemonade Server saw `gemma4` (a real Ollama tag, but
    // not on Lemonade) listed in the Models page, picked it, and got
    // "model not found" from the chat call. The catalog still ships static
    // entries for upstream-known Ollama models — those are correct for an
    // actual Ollama install, but wrong for any other OpenAI-compatible
    // server that happens to be configured under the same provider slot.
    //
    // Policy:
    //   - probe cache hit + reachable + non-empty discovered list → only
    //     keep catalog entries whose ID matches a discovered name.
    //   - probe failed / cache miss → keep all static entries (don't make
    //     things worse than the pre-fix state when we can't see live).
    //   - Custom-tier models (user-added via /api/models/custom) always pass
    //     through — they're explicit user intent, not catalog inheritance.
    use std::collections::HashSet;
    // Index each discovered name both verbatim and with `:latest` stripped so static entries survive whether Ollama returns `llama3.2` or `llama3.2:latest`.
    fn strip_latest(s: &str) -> &str {
        s.strip_suffix(":latest").unwrap_or(s)
    }
    let live_models_per_provider: std::collections::HashMap<String, HashSet<String>> = catalog
        .list_providers()
        .iter()
        .filter(|p| librefang_kernel::provider_health::discovers_models(p))
        .filter_map(|p| {
            let probe = state.provider_probe_cache.get(&p.id)?;
            if !probe.reachable || probe.discovered_models.is_empty() {
                return None;
            }
            let mut set: HashSet<String> = HashSet::new();
            for s in &probe.discovered_models {
                let lower = s.to_lowercase();
                set.insert(strip_latest(&lower).to_string());
                set.insert(lower);
            }
            Some((p.id.to_lowercase(), set))
        })
        .collect();

    let mut models: Vec<serde_json::Value> = catalog
        .list_models()
        .iter()
        .filter(|m| {
            if let Some(ref p) = provider_filter {
                if m.provider.to_lowercase() != *p {
                    return false;
                }
            }
            if let Some(ref t) = tier_filter {
                if m.tier.to_string() != *t {
                    return false;
                }
            }
            if available_only {
                let provider = catalog.get_provider(&m.provider);
                if let Some(p) = provider {
                    if !p.auth_status.is_available() {
                        return false;
                    }
                }
            }
            // Live-discovered filter for local providers (see comment above).
            if m.tier != librefang_types::model_catalog::ModelTier::Custom {
                if let Some(live_set) = live_models_per_provider.get(&m.provider.to_lowercase()) {
                    let lower = m.id.to_lowercase();
                    let bare = strip_latest(&lower);
                    if !live_set.contains(&lower) && !live_set.contains(bare) {
                        return false;
                    }
                }
            }
            true
        })
        .map(|m| {
            // Custom models from unknown providers are assumed available
            let available = catalog
                .get_provider(&m.provider)
                .map(|p| p.auth_status.is_available())
                .unwrap_or(m.tier == librefang_types::model_catalog::ModelTier::Custom);
            // Effective `supports_*` reflects user overrides; `capabilities_catalog` ships the raw default for revert-target UIs. Refs #4745.
            let eff = catalog.effective_capabilities(m);
            // Effective reasoning-effort policy (#8591): the declared set plus
            // the off flags, resolved through any operator override.
            let reasoning = catalog.effective_reasoning_policy(m);
            // Same shape for the capacity limits: `context_window` /
            // `max_output_tokens` carry the effective value and `limits_catalog`
            // the raw registry-or-probe one, so the dashboard can render both
            // the value in force and the value a revert would restore. Refs #7774.
            let lim = catalog.effective_limits(m);
            serde_json::json!({
                "id": m.id,
                "display_name": m.display_name,
                "provider": m.provider,
                "tier": m.tier,
                "modality": m.modality,
                "context_window": lim.context_window.unwrap_or(0),
                "max_output_tokens": lim.max_output_tokens.unwrap_or(0),
                "input_cost_per_m": m.input_cost_per_m,
                "output_cost_per_m": m.output_cost_per_m,
                "pricing_known": m.pricing_known,
                "limits_known": m.limits_known,
                // The provenance of `supports_vision`, resolved through any operator override (refs #7957).
                // `"unknown"` means the flag above was inferred from the model's name and nothing acted on it —
                // the request-build gate keeps sending images. A dashboard can prompt for a declaration
                // instead of presenting a guess as a capability.
                "vision_support": catalog.vision_support(m).as_str(),
                "image_input_cost_per_m": m.image_input_cost_per_m,
                "image_output_cost_per_m": m.image_output_cost_per_m,
                "supports_tools": eff.supports_tools,
                "supports_vision": eff.supports_vision,
                "supports_streaming": eff.supports_streaming,
                "supports_thinking": eff.supports_thinking,
                "capabilities_catalog": {
                    "supports_tools": m.supports_tools,
                    "supports_vision": m.supports_vision,
                    "supports_streaming": m.supports_streaming,
                    "supports_thinking": m.supports_thinking,
                },
                "limits_catalog": {
                    "context_window": m.context_window,
                    "max_output_tokens": m.max_output_tokens,
                },
                // The reasoning-effort policy in force (#8591). `offered` is
                // what a selection surface should render: the graded set plus
                // `none` when the model allows it.
                "supported_efforts": reasoning.supported_efforts,
                "default_effort": reasoning.default_effort,
                "off_allowed": reasoning.off_allowed,
                "mandatory": reasoning.mandatory,
                "offered_efforts": reasoning.offered(),
                "aliases": m.aliases,
                "available": available,
            })
        })
        .collect();

    // Surface the model each CLI passthrough provider is configured to run, read live from its own config (DeepSeek via Codex's config.toml, a Kimi id via Claude Code's ANTHROPIC_MODEL / settings.json, a Gemini preview via GEMINI_MODEL, an OpenAI-compatible id via Qwen Code) since the static catalog only ships the tool's defaults. Synthesized rows are `custom` tier, so honour an explicit tier filter.
    if cli_tier_ok {
        for (provider, label, configured) in cli_configured_models {
            let in_scope = provider_filter
                .as_deref()
                .map(|p| p == provider)
                .unwrap_or(true);
            if !in_scope {
                continue;
            }
            // Dedup against the WHOLE catalog (not the tier-filtered `models`
            // slice), so a configured id matching a catalog default is never
            // re-emitted as a sentinel-0 row under e.g. ?tier=custom.
            let model_id = format!("{provider}/{configured}");
            let id_already_known = catalog.find_model(&model_id).is_some();
            let available = catalog
                .get_provider(provider)
                .map(|p| p.auth_status.is_available())
                .unwrap_or(false);
            if let Some(row) = synthesized_cli_model_row(
                provider,
                label,
                &configured,
                id_already_known,
                available,
                available_only,
            ) {
                models.push(row);
            }
        }
    }

    // `total` / `available` count the static catalog only — the per-response synthesized CLI rows are deliberately not added.
    let total = catalog.list_models().len();
    let available_count = catalog.available_models().len();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "models": models,
            "total": total,
            "available": available_count,
        })),
    )
}

#[utoipa::path(get, path = "/api/models/aliases", tag = "models", responses((status = 200, description = "List model aliases", body = crate::types::JsonObject)))]
pub async fn list_aliases(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let aliases = state
        .kernel
        .model_catalog_ref()
        .load()
        .list_aliases()
        .clone();
    let entries: Vec<serde_json::Value> = aliases
        .iter()
        .map(|(alias, model_id)| {
            serde_json::json!({
                "alias": alias,
                "model_id": model_id,
            })
        })
        .collect();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "aliases": entries,
            "total": entries.len(),
        })),
    )
}

/// POST /api/models/aliases — Create a new alias mapping.
///
/// Body: `{ "alias": "my-alias", "model_id": "gpt-4o" }`
#[utoipa::path(post, path = "/api/models/aliases", tag = "models", request_body = crate::types::JsonObject, responses((status = 200, description = "Alias created", body = crate::types::JsonObject)))]
pub async fn create_alias(
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let alias = body
        .get("alias")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let model_id = body
        .get("model_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    if alias.is_empty() {
        return ApiErrorResponse::bad_request("Missing required field: alias").into_json_tuple();
    }
    if model_id.is_empty() {
        return ApiErrorResponse::bad_request("Missing required field: model_id").into_json_tuple();
    }

    let mut added = false;
    state.kernel.model_catalog_update(&mut |catalog| {
        added = catalog.add_alias(&alias, &model_id);
    });
    if !added {
        return ApiErrorResponse::conflict(format!("Alias '{}' already exists", alias))
            .into_json_tuple();
    }

    // Persist to disk. If the save fails, roll back the in-memory add so the
    // catalog stays consistent with what's on disk — otherwise the caller
    // sees "created" now but the alias vanishes on the next daemon restart.
    let aliases_path = state.kernel.home_dir().join("aliases.toml");
    if let Err(e) = state
        .kernel
        .model_catalog_load()
        .save_aliases(&aliases_path)
    {
        tracing::warn!("Failed to persist aliases: {e}");
        let alias_for_rollback = alias.clone();
        state.kernel.model_catalog_update(&mut move |catalog| {
            catalog.remove_alias(&alias_for_rollback);
        });
        return ApiErrorResponse::internal_scrub(e).into_json_tuple();
    }

    (
        StatusCode::CREATED,
        Json(serde_json::json!({
            "alias": alias.to_lowercase(),
            "model_id": model_id,
            "status": "created"
        })),
    )
}

/// DELETE /api/models/aliases/{alias} — Remove an alias mapping.
#[utoipa::path(delete, path = "/api/models/aliases/{alias}", tag = "models", params(("alias" = String, Path, description = "Alias name")), responses((status = 200, description = "Alias deleted")))]
pub async fn delete_alias(
    State(state): State<Arc<AppState>>,
    Path(alias): Path<String>,
) -> axum::response::Response {
    // Snapshot the mapped model ID before removing so we can restore it if
    // the subsequent persist fails — keeps the in-memory catalog consistent
    // with disk across failure paths.
    let mut snapshot: Option<String> = None;
    let mut removed = false;
    state.kernel.model_catalog_update(&mut |catalog| {
        snapshot = catalog.list_aliases().get(&alias.to_lowercase()).cloned();
        removed = catalog.remove_alias(&alias);
    });
    if !removed {
        return ApiErrorResponse::not_found(format!("Alias '{}' not found", alias))
            .into_json_tuple()
            .into_response();
    }

    let aliases_path = state.kernel.home_dir().join("aliases.toml");
    if let Err(e) = state
        .kernel
        .model_catalog_load()
        .save_aliases(&aliases_path)
    {
        tracing::warn!("Failed to persist aliases: {e}");
        if let Some(model_id) = snapshot {
            let alias_for_rollback = alias.clone();
            state.kernel.model_catalog_update(&mut move |catalog| {
                catalog.add_alias(&alias_for_rollback, &model_id);
            });
        }
        return ApiErrorResponse::internal_scrub(e)
            .into_json_tuple()
            .into_response();
    }

    StatusCode::NO_CONTENT.into_response()
}

#[utoipa::path(get, path = "/api/models/{id}", tag = "models", params(("id" = String, Path, description = "Model ID")), responses((status = 200, description = "Model details", body = crate::types::JsonObject)))]
pub async fn get_model(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if id.starts_with("openrouter/") || id.starts_with("openrouter:") {
        let _ = crate::openrouter_catalog::refresh_if_missing(&state.kernel).await;
    }
    // No everyapi arm here: OpenRouter's catalog ids are stored prefixed
    // (`openrouter/<vendor>/<model>`), but `models connect everyapi` registers
    // bare ids (`claude-sonnet-5`). `find_model` matches on the id verbatim,
    // so an `everyapi/`- or `everyapi:`-qualified path can only ever 404 —
    // gating a refresh on it would fetch the gateway exclusively for requests
    // that cannot resolve. Gating on the bare id instead is also wrong: those
    // ids collide with `anthropic` / `gemini` entries, so an unrelated model
    // lookup would hit the gateway.
    let catalog = state.kernel.model_catalog_ref().load();
    match catalog.find_model(&id) {
        Some(m) => {
            let available = catalog
                .get_provider(&m.provider)
                .map(|p| p.auth_status.is_available())
                .unwrap_or(m.tier == librefang_types::model_catalog::ModelTier::Custom);
            let override_key = format!("{}:{}", m.provider, m.id);
            let overrides = catalog.get_overrides(&override_key);
            // Effective `supports_*` reflects user overrides; `capabilities_catalog` ships the raw default for revert-target UIs. Refs #4745.
            let eff = catalog.effective_capabilities(m);
            // Effective reasoning-effort policy (#8591), so the GET view and
            // the list view report the same declared set.
            let reasoning = catalog.effective_reasoning_policy(m);
            // Effective capacity limits, with the raw catalog values under
            // `limits_catalog`. Refs #7774.
            let lim = catalog.effective_limits(m);
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "id": m.id,
                    "display_name": m.display_name,
                    "provider": m.provider,
                    "tier": m.tier,
                    "modality": m.modality,
                    "context_window": lim.context_window.unwrap_or(0),
                    "max_output_tokens": lim.max_output_tokens.unwrap_or(0),
                    "input_cost_per_m": m.input_cost_per_m,
                    "output_cost_per_m": m.output_cost_per_m,
                    "pricing_known": m.pricing_known,
                    "limits_known": m.limits_known,
                    // The provenance of `supports_vision`, resolved through any operator override (refs #7957).
                    // `"unknown"` means the flag above was inferred from the model's name and nothing acted on it —
                    // the request-build gate keeps sending images. A dashboard can prompt for a declaration
                    // instead of presenting a guess as a capability.
                    "vision_support": catalog.vision_support(m).as_str(),
                    "image_input_cost_per_m": m.image_input_cost_per_m,
                    "image_output_cost_per_m": m.image_output_cost_per_m,
                    "supports_tools": eff.supports_tools,
                    "supports_vision": eff.supports_vision,
                    "supports_streaming": eff.supports_streaming,
                    "supports_thinking": eff.supports_thinking,
                    "capabilities_catalog": {
                        "supports_tools": m.supports_tools,
                        "supports_vision": m.supports_vision,
                        "supports_streaming": m.supports_streaming,
                        "supports_thinking": m.supports_thinking,
                    },
                    "limits_catalog": {
                        "context_window": m.context_window,
                        "max_output_tokens": m.max_output_tokens,
                    },
                    // The reasoning-effort policy in force (#8591).
                    "supported_efforts": reasoning.supported_efforts,
                    "default_effort": reasoning.default_effort,
                    "off_allowed": reasoning.off_allowed,
                    "mandatory": reasoning.mandatory,
                    "offered_efforts": reasoning.offered(),
                    "aliases": m.aliases,
                    "available": available,
                    "overrides": overrides,
                })),
            )
        }
        None => {
            // A live-detected CLI model that GET /api/models surfaces (e.g.
            // codex-cli/deepseek-chat) is not in the catalog, so find_model
            // misses it. Resolve it the same way list_models does so the list
            // and detail endpoints agree on the ids the API advertises.
            drop(catalog);
            let claude_dir =
                claude_code_profile_config_dir(&state.kernel.config_ref().default_model);
            for (provider, label, configured) in detect_cli_configured_models(claude_dir).await {
                if format!("{provider}/{configured}").eq_ignore_ascii_case(&id) {
                    let catalog = state.kernel.model_catalog_ref().load();
                    let available = catalog
                        .get_provider(provider)
                        .map(|p| p.auth_status.is_available())
                        .unwrap_or(false);
                    if let Some(mut row) = synthesized_cli_model_row(
                        provider,
                        label,
                        &configured,
                        false,
                        available,
                        false,
                    ) {
                        // get_model rows carry an `overrides` object like catalog rows.
                        row["overrides"] = serde_json::json!({});
                        return (StatusCode::OK, Json(row));
                    }
                }
            }
            ApiErrorResponse::not_found(format!("Model '{}' not found", id)).into_json_tuple()
        }
    }
}

// ── Per-model overrides ─────────────────────────────────────────────────────

/// GET /api/models/overrides/{id} — Get inference parameter overrides for a model.
#[utoipa::path(
    get,
    path = "/api/models/overrides/{id}",
    tag = "models",
    params(("id" = String, Path, description = "Override key, `provider:model_id`")),
    responses((status = 200, description = "The model's stored overrides, or `{}` when none are set", body = crate::types::JsonObject))
)]
pub async fn get_model_overrides(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let catalog = state.kernel.model_catalog_ref().load();
    match catalog.get_overrides(&id) {
        Some(o) => (StatusCode::OK, Json(serde_json::to_value(o).unwrap())),
        None => (StatusCode::OK, Json(serde_json::json!({}))),
    }
}

/// PUT /api/models/overrides/{id} — Set inference parameter overrides for a model.
///
/// The body is a whole `ModelOverrides` document, not a patch: a field omitted
/// from the body is cleared. Alongside the inference parameters it carries the
/// operator's capacity-limit corrections, `context_window` and
/// `max_output_tokens` (#7774) — both editable at any time, and both surviving a
/// registry sync because they live in `model_overrides.json` rather than on the
/// catalog entry the sync rewrites.
#[utoipa::path(
    put,
    path = "/api/models/overrides/{id}",
    tag = "models",
    params(("id" = String, Path, description = "Override key, `provider:model_id`")),
    request_body = crate::types::JsonObject,
    responses(
        (status = 200, description = "The persisted overrides", body = crate::types::JsonObject),
        (status = 500, description = "Overrides could not be persisted")
    )
)]
pub async fn set_model_overrides(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<librefang_types::model_catalog::ModelOverrides>,
) -> impl IntoResponse {
    // The four reasoning-policy overrides (#8591) are written to the provider
    // wire verbatim, so a structurally invalid token must be refused at the
    // boundary rather than persisted (#8616 review). This is the same gate the
    // catalog entry applies to its own declaration.
    if let Err(e) = body.validate_reasoning() {
        return ApiErrorResponse::bad_request(format!("Invalid reasoning override: {e}"))
            .into_json_tuple();
    }
    let overrides_path = state
        .kernel
        .home_dir()
        .join("data")
        .join("model_overrides.json");
    // RCU: capture previous + apply override. The closure may retry on CAS,
    // so we clone `body` per attempt; final returned `previous` matches the
    // attempt that won the CAS.
    let id_for_closure = id.clone();
    let body_for_closure = body.clone();
    let mut previous = None;
    state.kernel.model_catalog_update(&mut |catalog| {
        previous = catalog.get_overrides(&id_for_closure).cloned();
        catalog.set_overrides(id_for_closure.clone(), body_for_closure.clone());
    });
    // Persist outside the RCU loop (disk IO must happen exactly once).
    let snapshot = state.kernel.model_catalog_load();
    if let Err(e) = snapshot.save_overrides(&overrides_path) {
        drop(snapshot);
        tracing::warn!("Failed to persist model overrides: {e}");
        // Best-effort rollback. Race window: a concurrent set on the same id
        // between the apply rcu and this rollback would be clobbered. Disk
        // IO failures are rare enough that the simpler model is acceptable.
        let id_for_rollback = id.clone();
        state
            .kernel
            .model_catalog_update(&mut move |catalog| match &previous {
                Some(prev) => {
                    catalog.set_overrides(id_for_rollback.clone(), prev.clone());
                }
                None => {
                    catalog.remove_overrides(&id_for_rollback);
                }
            });
        return ApiErrorResponse::internal_scrub(e).into_json_tuple();
    }
    // Return the persisted overrides entity so callers can `setQueryData`
    // without a follow-up GET. (Refs #3832.)
    let persisted = snapshot.get_overrides(&id).cloned().unwrap_or_default();
    (
        StatusCode::OK,
        Json(serde_json::to_value(persisted).unwrap_or_else(|_| serde_json::json!({}))),
    )
}

/// DELETE /api/models/overrides/{id} — Remove inference parameter overrides for a model.
#[utoipa::path(
    delete,
    path = "/api/models/overrides/{id}",
    tag = "models",
    params(("id" = String, Path, description = "Override key, `provider:model_id`")),
    responses((status = 204, description = "Overrides removed"))
)]
pub async fn delete_model_overrides(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> axum::response::Response {
    let overrides_path = state
        .kernel
        .home_dir()
        .join("data")
        .join("model_overrides.json");
    let id_for_closure = id.clone();
    let mut previous = None;
    state.kernel.model_catalog_update(&mut |catalog| {
        previous = catalog.get_overrides(&id_for_closure).cloned();
        let _ = catalog.remove_overrides(&id_for_closure);
    });
    if let Err(e) = state
        .kernel
        .model_catalog_load()
        .save_overrides(&overrides_path)
    {
        // Same contract as `set_model_overrides`: a removal that did not reach disk would silently come back on the next restart, so restore the in-memory entry and report the failure instead of a 204.
        tracing::warn!("Failed to persist model overrides: {e}");
        if let Some(prev) = previous {
            let id_for_rollback = id.clone();
            state.kernel.model_catalog_update(&mut move |catalog| {
                catalog.set_overrides(id_for_rollback.clone(), prev.clone());
            });
        }
        return ApiErrorResponse::internal_scrub(e)
            .into_json_tuple()
            .into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

/// Attach local-provider probe results to a JSON entry and optionally merge
/// discovered models into the catalog.
/// Whether a failed probe should downgrade the reported `auth_status` to `missing`.
///
/// For a built-in local provider, reachability is the whole availability story: it needs no key, so a daemon that is not answering is the only way it can be unusable, and showing "needs setup" is right.
/// An opted-in custom provider (#6702) goes through the same probe, but its `/models` listing is a discovery convenience rather than proof that its key works — a gateway that proxies `/chat/completions` without serving `/models` is an ordinary shape, and #6702's own use case.
/// Downgrading it would report a working, correctly keyed provider as unconfigured purely because the operator turned discovery on, so the probe's `reachable` / `error_message` fields carry that signal instead.
fn probe_failure_downgrades_auth(provider_id: &str) -> bool {
    librefang_kernel::provider_health::is_local_provider(provider_id)
}

/// Merge a probe's live `/models` listing into the catalog so the discovered ids become selectable models rather than a count in a probe response.
///
/// Does nothing when the probe found no models, so an unreachable gateway or one that does not serve a listing leaves the checked-in catalogue alone.
fn merge_probe_into_catalog(
    probe: &librefang_kernel::provider_health::ProbeResult,
    provider_id: &str,
    kernel: &dyn librefang_kernel::KernelApi,
) {
    if probe.discovered_models.is_empty() {
        return;
    }
    // Pre-compute the merged info outside the RCU closure: the closure
    // may re-run on CAS retry (#3384) so all allocation happens here once.
    let info: Vec<librefang_kernel::provider_health::DiscoveredModelInfo> =
        if probe.discovered_model_info.is_empty() {
            probe
                .discovered_models
                .iter()
                .map(librefang_kernel::provider_health::DiscoveredModelInfo::bare)
                .collect()
        } else {
            probe.discovered_model_info.clone()
        };
    kernel.model_catalog_update(&mut |cat| {
        cat.merge_discovered_models(provider_id, &info);
    });
}

/// Query the live `/models` listing of every provider that participates in model discovery and merge what it serves into the catalog, so `/api/models` reflects a self-hosted gateway's own model ids instead of only the checked-in snapshot (#7775).
///
/// `provider_filter` is the already-lowercased `?provider=` query value; only that provider is probed when one is given, matching how the OpenRouter and EveryAPI refreshers scope themselves.
///
/// Failures are non-fatal by construction: `probe_provider_cached` reports an unreachable result instead of erroring, the merge is skipped, and the response falls back to the checked-in catalogue.
/// The 60-second [`ProbeCache`](librefang_kernel::provider_health::ProbeCache) TTL is what keeps a dashboard that polls the Models page from turning every poll into a round-trip to the operator's own infrastructure, and it is the same cache `GET /api/providers` already fills on every dashboard load.
async fn refresh_discovered_models(state: &AppState, provider_filter: Option<&str>) {
    // `local_provider_probe_targets` is the single definition of "participates in discovery" — built-in local ids plus `discover_models` opt-ins, with an empty base URL and user-suppressed providers excluded.
    // Going through it keeps this handler from drifting away from the periodic probe loop.
    let targets: Vec<(String, String, Option<String>)> = {
        let catalog = state.kernel.model_catalog_ref().load();
        catalog
            .local_provider_probe_targets()
            .into_iter()
            .filter(|(id, _)| provider_filter.is_none_or(|f| f == id.to_lowercase()))
            .map(|(id, base_url)| {
                let api_key = catalog.get_provider(&id).and_then(provider_api_key);
                (id, base_url, api_key)
            })
            .collect()
    };
    if targets.is_empty() {
        return;
    }
    let probes = futures::future::join_all(targets.iter().map(|(id, base_url, api_key)| {
        librefang_kernel::provider_health::probe_provider_cached(
            id,
            base_url,
            api_key.as_deref(),
            &state.provider_probe_cache,
        )
    }))
    .await;
    for ((id, _, _), probe) in targets.iter().zip(probes) {
        if probe.discovered_models.is_empty() {
            // `debug!`, not `warn!`: a built-in local id that is simply not running is the expected steady state and this handler can be called on every dashboard poll, so warning here would be a line per request forever.
            // The operator-facing report lives on `GET /api/providers` (`reachable` / `error_message`) and the periodic probe loop already warns for the providers the default/fallback chain actually depends on.
            tracing::debug!(
                provider = %id,
                error = probe.error.as_deref().unwrap_or("no models listed"),
                "live model discovery returned nothing; using checked-in catalog"
            );
            continue;
        }
        merge_probe_into_catalog(&probe, id, &*state.kernel);
    }
}

fn attach_probe_result(
    entry: &mut serde_json::Value,
    probe: &librefang_kernel::provider_health::ProbeResult,
    provider_id: &str,
    kernel: &dyn librefang_kernel::KernelApi,
) {
    // `is_local` is a claim about WHERE the provider runs, not about whether it
    // was probed. A custom provider that opted into discovery (#6702) is probed
    // through the same helper but may well be a remote GPU box, so only the
    // built-in local ids get the label — the probe results below are attached
    // either way.
    if librefang_kernel::provider_health::is_local_provider(provider_id) {
        entry["is_local"] = serde_json::json!(true);
    }
    entry["reachable"] = serde_json::json!(probe.reachable);
    entry["latency_ms"] = serde_json::json!(probe.latency_ms);
    if !probe.discovered_models.is_empty() {
        entry["discovered_models"] = serde_json::json!(&probe.discovered_models);
        merge_probe_into_catalog(probe, provider_id, kernel);
    }
    if !probe.discovered_model_info.is_empty() {
        entry["discovered_model_info"] = serde_json::json!(&probe.discovered_model_info);
    }
    if let Some(err) = &probe.error {
        entry["error_message"] = serde_json::json!(err);
    }
    entry["last_tested"] = serde_json::json!(&probe.probed_at);
}

/// Resolve the environment variable that holds a provider's API key: the
/// catalog-declared `api_key_env` when it is non-empty, else the
/// `{PROVIDER}_API_KEY` convention that `set_provider_key` derives for
/// entries that declare none.
fn provider_api_key_env(provider: &librefang_types::model_catalog::ProviderInfo) -> String {
    if provider.api_key_env.trim().is_empty() {
        format!("{}_API_KEY", provider.id.to_uppercase().replace('-', "_"))
    } else {
        provider.api_key_env.clone()
    }
}

/// The API key currently set for a provider in the process environment, or
/// `None` when unset / empty.
fn provider_api_key(provider: &librefang_types::model_catalog::ProviderInfo) -> Option<String> {
    std::env::var(provider_api_key_env(provider))
        .ok()
        .filter(|v| !v.trim().is_empty())
}

/// Whether a non-empty API key is present for this provider (#6703).
///
/// `auth_status` cannot answer this for a `key_required = false` provider:
/// `detect_auth` short-circuits those to `NotRequired` / `LocalOffline`
/// regardless of whether a key is set, so a self-hosted vLLM behind auth looked
/// identical to a bare localhost one and the dashboard could not offer to
/// replace or remove the key it was already sending. Reports presence only —
/// never the value.
fn provider_key_present(provider: &librefang_types::model_catalog::ProviderInfo) -> bool {
    provider_api_key(provider).is_some()
}

/// Resolve the effective max-output-token limit shown for a provider on the
/// dashboard (issue #6209). The headline value is the provider's
/// representative model's per-request output cap: the user's `max_tokens`
/// override when set, then the operator's `max_output_tokens` override
/// (#7774), otherwise the model's catalog `max_output_tokens`.
///
/// `max_tokens` stays ahead of `max_output_tokens` because it is the cap the
/// operator asked to be *sent on the wire*; `max_output_tokens` corrects what
/// the model is *capable* of, which is the better fallback than the catalog but
/// not a substitute for an explicit per-request choice.
///
/// "Representative model" is the provider's default model
/// (`default_model_for_provider`) when one exists, falling back to the first
/// catalog model for the provider. Returns `None` when the provider has no
/// usable model or the representative model declares no output limit (e.g. an
/// image-only provider), so the dashboard renders "-".
fn provider_max_output_tokens(
    catalog: &librefang_kernel::model_catalog::ModelCatalog,
    provider_id: &str,
) -> Option<u64> {
    let models = catalog.models_by_provider(provider_id);
    if models.is_empty() {
        return None;
    }
    let default_id = catalog.default_model_for_provider(provider_id);
    let model = default_id
        .as_deref()
        .and_then(|id| models.iter().copied().find(|m| m.id == id))
        .or_else(|| models.first().copied())?;
    let key = format!("{}:{}", model.provider, model.id);
    let override_max = catalog
        .get_overrides(&key)
        .and_then(|o| o.max_tokens)
        .map(u64::from);
    // `effective_limits` already ranks the `max_output_tokens` override above
    // the catalog entry and filters both sides' zeros.
    override_max.or(catalog.effective_limits(model).max_output_tokens)
}

/// GET /api/model-router/profiles — List the resolved model-router profiles.
///
/// The catalog is the builtin asset with `~/.librefang/model_profiles.toml`
/// merged over it, so this is what the router will actually match against —
/// not just the compiled-in defaults. Profiles come back ordered by name.
///
/// `enabled` reports whether `[model_router]` is switched on kernel-wide; the
/// profile list is returned either way so an operator can review the catalog
/// before flipping the switch.
#[utoipa::path(
    get,
    path = "/api/model-router/profiles",
    tag = "models",
    responses(
        (status = 200, description = "List resolved model-router profiles", body = crate::types::JsonObject)
    )
)]
pub async fn list_model_router_profiles(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.kernel.config_snapshot();
    let catalog = librefang_kernel::model_router::ProfileCatalog::load_cached(
        cfg.home_dir.as_path(),
        &cfg.model_router,
    );
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "enabled": cfg.model_router.enabled,
            "default_profile": cfg.model_router.default_profile,
            "profiles": catalog.profiles(),
        })),
    )
}

/// GET /api/providers — List all providers with auth status.
///
/// For local providers (ollama, vllm, lmstudio), also probes reachability and
/// discovers available models via their health endpoints.
///
/// Probes run **concurrently** and results are **cached for 60 seconds** so the
/// endpoint responds instantly on repeated dashboard loads even when local
/// services are offline.
#[utoipa::path(
    get,
    path = "/api/providers",
    tag = "models",
    responses(
        (status = 200, description = "List configured providers", body = Vec<serde_json::Value>)
    )
)]
pub async fn list_providers(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    crate::openrouter_catalog::refresh_if_missing_in_background(&state.kernel);
    crate::everyapi_catalog::refresh_if_missing_in_background(&state.kernel);
    // Snapshot both the provider list and the matching suppression flags
    // from the same catalog load — racing a `delete_provider_key` /
    // `enable_provider` mid-iteration would otherwise let the JSON show a
    // provider with `auth_status: "missing"` AND `suppressed: false` (or
    // vice versa), giving the dashboard inconsistent state to render.
    let (provider_list, suppressed_ids, max_output_tokens_by_provider): (
        Vec<librefang_types::model_catalog::ProviderInfo>,
        std::collections::HashSet<String>,
        std::collections::HashMap<String, u64>,
    ) = {
        let catalog = state.kernel.model_catalog_ref().load();
        let providers = catalog.list_providers().to_vec();
        let suppressed: std::collections::HashSet<String> = providers
            .iter()
            .filter(|p| catalog.is_suppressed(&p.id))
            .map(|p| p.id.clone())
            .collect();
        // Resolve each provider's headline max-output-token limit while the
        // catalog snapshot is live so it stays consistent with the rest of
        // the entry (issue #6209).
        let max_output: std::collections::HashMap<String, u64> = providers
            .iter()
            .filter_map(|p| provider_max_output_tokens(&catalog, &p.id).map(|v| (p.id.clone(), v)))
            .collect();
        (providers, suppressed, max_output)
    };

    // Collect local providers that need probing
    let local_providers: Vec<(usize, String, String, Option<String>)> = provider_list
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            librefang_kernel::provider_health::discovers_models(p) && !p.base_url.is_empty()
        })
        .map(|(i, p)| {
            // Read the provider's api_key for the probe. Local providers fronted
            // by an authenticating reverse proxy (Open WebUI, LiteLLM, etc.) need
            // this Bearer token forwarded; bare-localhost setups have nothing in
            // the env so the probe runs unauthenticated as before.
            (i, p.id.clone(), p.base_url.clone(), provider_api_key(p))
        })
        .collect();

    // Fire all probes concurrently (cached results return instantly)
    let cache = &state.provider_probe_cache;
    let probe_futures: Vec<_> = local_providers
        .iter()
        .map(|(_, id, url, api_key)| {
            librefang_kernel::provider_health::probe_provider_cached(
                id,
                url,
                api_key.as_deref(),
                cache,
            )
        })
        .collect();
    let probe_results = futures::future::join_all(probe_futures).await;

    // Index probe results by provider list position for O(1) lookup
    let mut probe_map: HashMap<usize, librefang_kernel::provider_health::ProbeResult> =
        HashMap::with_capacity(local_providers.len());
    for ((idx, _, _, _), result) in local_providers.iter().zip(probe_results) {
        probe_map.insert(*idx, result);
    }

    let mut providers: Vec<serde_json::Value> = Vec::with_capacity(provider_list.len());

    for (i, p) in provider_list.iter().enumerate() {
        let mut entry = serde_json::json!({
            "id": p.id,
            "display_name": p.display_name,
            "auth_status": p.auth_status,
            "model_count": p.model_count,
            "key_required": p.key_required,
            "api_key_env": p.api_key_env,
            "base_url": p.base_url,
            "proxy_url": p.proxy_url,
            "media_capabilities": p.media_capabilities,
            "is_custom": p.is_custom,
            "suppressed": suppressed_ids.contains(&p.id),
            "is_coding_agent": librefang_kernel::drivers::is_coding_agent_provider(&p.id),
            "max_output_tokens": max_output_tokens_by_provider.get(&p.id),
            "discover_models": p.discover_models,
            "key_present": provider_key_present(p),
        });

        // Attach region map so the dashboard can show available regions
        if !p.regions.is_empty() {
            let regions: serde_json::Map<String, serde_json::Value> = p
                .regions
                .iter()
                .map(|(name, rc)| {
                    (
                        name.clone(),
                        serde_json::json!({
                            "base_url": rc.base_url,
                            "api_key_env": rc.api_key_env,
                        }),
                    )
                })
                .collect();
            entry["regions"] = serde_json::Value::Object(regions);

            // Mark which region is active (if configured via [provider_regions])
            if let Some(active) = state.kernel.config_ref().provider_regions.get(&p.id) {
                entry["active_region"] = serde_json::json!(active);
            }
        }

        // Attach the probe result, and for a built-in local provider downgrade
        // auth_status when the service is not reachable so the dashboard shows
        // "needs setup" instead of "configured".
        if let Some(probe) = probe_map.remove(&i) {
            attach_probe_result(&mut entry, &probe, &p.id, &*state.kernel);
            if !probe.reachable && probe_failure_downgrades_auth(&p.id) {
                entry["auth_status"] = serde_json::json!("missing");
            }
        } else if librefang_kernel::provider_health::is_local_provider(&p.id) {
            // Local HTTP provider with no probe result yet — still label it local.
            entry["is_local"] = serde_json::json!(true);
        }

        // Attach cached manual test result if no probe already set it.
        // TTL: 10 minutes — stale results are ignored.
        if let Some(ref_entry) = state.provider_test_cache.get(&p.id) {
            let result = ref_entry.value();
            if result.is_fresh() {
                if entry.get("latency_ms").is_none() || entry["latency_ms"].is_null() {
                    entry["latency_ms"] = serde_json::json!(result.latency_ms);
                }
                entry["last_tested"] = serde_json::json!(result.tested_rfc3339);
                entry["reachable"] = serde_json::json!(result.reachable);
            }
        }

        providers.push(entry);
    }

    let total = providers.len();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "providers": providers,
            "total": total,
        })),
    )
}

/// Returns providers list for the dashboard snapshot endpoint.
pub(crate) async fn providers_snapshot(state: &Arc<AppState>) -> Vec<serde_json::Value> {
    // Same single-load suppression snapshot as `list_providers` — see the
    // comment there for the rationale.
    let (provider_list, suppressed_ids, max_output_tokens_by_provider): (
        Vec<librefang_types::model_catalog::ProviderInfo>,
        std::collections::HashSet<String>,
        std::collections::HashMap<String, u64>,
    ) = {
        let catalog = state.kernel.model_catalog_ref().load();
        let providers = catalog.list_providers().to_vec();
        let suppressed: std::collections::HashSet<String> = providers
            .iter()
            .filter(|p| catalog.is_suppressed(&p.id))
            .map(|p| p.id.clone())
            .collect();
        let max_output: std::collections::HashMap<String, u64> = providers
            .iter()
            .filter_map(|p| provider_max_output_tokens(&catalog, &p.id).map(|v| (p.id.clone(), v)))
            .collect();
        (providers, suppressed, max_output)
    };

    let local_providers: Vec<(usize, String, String, Option<String>)> = provider_list
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            librefang_kernel::provider_health::discovers_models(p) && !p.base_url.is_empty()
        })
        .map(|(i, p)| {
            // See sibling site above — same env-var resolution so Open WebUI
            // / LiteLLM-fronted local providers get a Bearer token attached.
            (i, p.id.clone(), p.base_url.clone(), provider_api_key(p))
        })
        .collect();

    let cache = &state.provider_probe_cache;
    let probe_futures: Vec<_> = local_providers
        .iter()
        .map(|(_, id, url, api_key)| {
            librefang_kernel::provider_health::probe_provider_cached(
                id,
                url,
                api_key.as_deref(),
                cache,
            )
        })
        .collect();
    let probe_results = futures::future::join_all(probe_futures).await;

    let mut probe_map: HashMap<usize, librefang_kernel::provider_health::ProbeResult> =
        HashMap::with_capacity(local_providers.len());
    for ((idx, _, _, _), result) in local_providers.iter().zip(probe_results) {
        probe_map.insert(*idx, result);
    }

    let mut providers: Vec<serde_json::Value> = Vec::with_capacity(provider_list.len());
    for (i, p) in provider_list.iter().enumerate() {
        let mut entry = serde_json::json!({
            "id": p.id,
            "display_name": p.display_name,
            "auth_status": p.auth_status,
            "model_count": p.model_count,
            "key_required": p.key_required,
            "api_key_env": p.api_key_env,
            "base_url": p.base_url,
            "proxy_url": p.proxy_url,
            "media_capabilities": p.media_capabilities,
            "is_custom": p.is_custom,
            "suppressed": suppressed_ids.contains(&p.id),
            "is_coding_agent": librefang_kernel::drivers::is_coding_agent_provider(&p.id),
            "max_output_tokens": max_output_tokens_by_provider.get(&p.id),
            "discover_models": p.discover_models,
            "key_present": provider_key_present(p),
        });
        if let Some(probe) = probe_map.remove(&i) {
            attach_probe_result(&mut entry, &probe, &p.id, &*state.kernel);
            if !probe.reachable && probe_failure_downgrades_auth(&p.id) {
                entry["auth_status"] = serde_json::json!("missing");
            }
        } else if librefang_kernel::provider_health::is_local_provider(&p.id) {
            entry["is_local"] = serde_json::json!(true);
        }
        providers.push(entry);
    }

    providers
}

/// GET /api/providers/{name} — Get details for a single provider.
#[utoipa::path(
    get,
    path = "/api/providers/{name}",
    tag = "models",
    params(("name" = String, Path, description = "Provider identifier")),
    responses(
        (status = 200, description = "Provider details", body = crate::types::JsonObject),
        (status = 404, description = "Provider not found")
    )
)]
pub async fn get_provider(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    if name == "openrouter" {
        let _ = crate::openrouter_catalog::refresh_if_stale(&state.kernel).await;
    }
    if name == "everyapi" {
        let _ = crate::everyapi_catalog::refresh_if_stale(&state.kernel).await;
    }
    let (provider, models, max_output_tokens) = {
        let catalog = state.kernel.model_catalog_ref().load();
        match catalog.get_provider(&name) {
            Some(p) => {
                let max_output_tokens = provider_max_output_tokens(&catalog, &name);
                let models: Vec<serde_json::Value> = catalog
                    .models_by_provider(&name)
                    .iter()
                    .map(|m| {
                        // Effective `supports_*` reflects user overrides; `capabilities_catalog` ships the raw default for revert-target UIs. Refs #4745.
                        let eff = catalog.effective_capabilities(m);
                        // Effective capacity limits, raw values under `limits_catalog`. Refs #7774.
                        let lim = catalog.effective_limits(m);
                        serde_json::json!({
                            "id": m.id,
                            "display_name": m.display_name,
                            "tier": m.tier,
                            "modality": m.modality,
                            "context_window": lim.context_window.unwrap_or(0),
                            "max_output_tokens": lim.max_output_tokens.unwrap_or(0),
                            "input_cost_per_m": m.input_cost_per_m,
                            "output_cost_per_m": m.output_cost_per_m,
                            "pricing_known": m.pricing_known,
                            "limits_known": m.limits_known,
                            // The provenance of `supports_vision`, resolved through any operator override (refs #7957).
                            // `"unknown"` means the flag above was inferred from the model's name and nothing acted on it —
                            // the request-build gate keeps sending images. A dashboard can prompt for a declaration
                            // instead of presenting a guess as a capability.
                            "vision_support": catalog.vision_support(m).as_str(),
                            "image_input_cost_per_m": m.image_input_cost_per_m,
                            "image_output_cost_per_m": m.image_output_cost_per_m,
                            "supports_tools": eff.supports_tools,
                            "supports_vision": eff.supports_vision,
                            "supports_streaming": eff.supports_streaming,
                            "supports_thinking": eff.supports_thinking,
                            "capabilities_catalog": {
                                "supports_tools": m.supports_tools,
                                "supports_vision": m.supports_vision,
                                "supports_streaming": m.supports_streaming,
                                "supports_thinking": m.supports_thinking,
                            },
                            "limits_catalog": {
                                "context_window": m.context_window,
                                "max_output_tokens": m.max_output_tokens,
                            },
                        })
                    })
                    .collect();
                (p.clone(), models, max_output_tokens)
            }
            None => {
                return ApiErrorResponse::not_found(format!("Provider '{}' not found", name))
                    .into_json_tuple();
            }
        }
    };

    let mut entry = serde_json::json!({
        "id": provider.id,
        "display_name": provider.display_name,
        "auth_status": provider.auth_status,
        "model_count": provider.model_count,
        "key_required": provider.key_required,
        "api_key_env": provider.api_key_env,
        "base_url": provider.base_url,
        "proxy_url": provider.proxy_url,
        "models": models,
        "max_output_tokens": max_output_tokens,
        "discover_models": provider.discover_models,
        "key_present": provider_key_present(&provider),
    });

    // For discovery-participating providers, run a probe and attach the result
    if librefang_kernel::provider_health::discovers_models(&provider)
        && !provider.base_url.is_empty()
    {
        let cache = &state.provider_probe_cache;
        // Forward the api_key when present so reverse-proxy-fronted local
        // providers (Open WebUI, LiteLLM) get a valid Bearer token.
        let api_key = provider_api_key(&provider);
        let probe = librefang_kernel::provider_health::probe_provider_cached(
            &provider.id,
            &provider.base_url,
            api_key.as_deref(),
            cache,
        )
        .await;

        attach_probe_result(&mut entry, &probe, &provider.id, &*state.kernel);
        if !probe.reachable && probe_failure_downgrades_auth(&provider.id) {
            entry["auth_status"] = serde_json::json!("missing");
        }
    } else if librefang_kernel::provider_health::is_local_provider(&provider.id) {
        entry["is_local"] = serde_json::json!(true);
    }

    (StatusCode::OK, Json(entry))
}

/// POST /api/models/custom — Add a custom model to the catalog.
///
/// Persists to `~/.librefang/custom_models.json` and makes the model immediately
/// available in the catalog.
#[utoipa::path(post, path = "/api/models/custom", tag = "models", request_body = crate::types::JsonObject, responses((status = 200, description = "Custom model added", body = crate::types::JsonObject)))]
pub async fn add_custom_model(
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let id = body
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let default_provider = state.kernel.config_ref().default_model.provider.clone();
    let provider = body
        .get("provider")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or(default_provider);
    let context_window = body
        .get("context_window")
        .and_then(|v| v.as_u64())
        .unwrap_or(128_000);
    let max_output = body
        .get("max_output_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(8_192);

    if id.is_empty() {
        return ApiErrorResponse::bad_request("Missing required field: id").into_json_tuple();
    }

    // #8616 review: the reasoning declaration is written to the provider wire
    // verbatim, so a present key must be exactly what it claims. Previously
    // `["high", 5]` silently became `["high"]` and
    // `"supported_efforts": "extra high"` (wrong JSON type) silently became
    // "no declaration" — a 200 for input the operator could only have sent by
    // mistake.
    let supported_efforts = match body.get("supported_efforts") {
        None => Vec::new(),
        Some(serde_json::Value::Array(items)) => {
            let mut tokens = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                match item.as_str() {
                    Some(token) => tokens.push(token.to_string()),
                    None => {
                        return ApiErrorResponse::bad_request(format!(
                            "supported_efforts[{idx}] must be a string, got {item}"
                        ))
                        .into_json_tuple()
                    }
                }
            }
            tokens
        }
        Some(other) => {
            return ApiErrorResponse::bad_request(format!(
                "supported_efforts must be an array of strings, got {other}"
            ))
            .into_json_tuple()
        }
    };
    let default_effort = match body.get("default_effort") {
        None => None,
        Some(serde_json::Value::String(token)) => Some(token.clone()),
        Some(other) => {
            return ApiErrorResponse::bad_request(format!(
                "default_effort must be a string, got {other}"
            ))
            .into_json_tuple()
        }
    };

    let display = body
        .get("display_name")
        .and_then(|v| v.as_str())
        .unwrap_or(&id)
        .to_string();

    let modality = match body.get("modality").and_then(|v| v.as_str()) {
        Some("image") => librefang_types::model_catalog::Modality::Image,
        Some("audio") => librefang_types::model_catalog::Modality::Audio,
        Some("video") => librefang_types::model_catalog::Modality::Video,
        Some("music") => librefang_types::model_catalog::Modality::Music,
        _ => librefang_types::model_catalog::Modality::Text,
    };

    let entry = librefang_types::model_catalog::ModelCatalogEntry {
        id: id.clone(),
        display_name: display,
        provider: provider.clone(),
        tier: librefang_types::model_catalog::ModelTier::Custom,
        modality,
        context_window,
        max_output_tokens: max_output,
        input_cost_per_m: body
            .get("input_cost_per_m")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0),
        output_cost_per_m: body
            .get("output_cost_per_m")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0),
        pricing_known: true,
        // A custom model is a hand-entered declaration: the operator states the limits, and `validate()` below rejects a text entry that omits them.
        limits_known: true,
        image_input_cost_per_m: body.get("image_input_cost_per_m").and_then(|v| v.as_f64()),
        image_output_cost_per_m: body.get("image_output_cost_per_m").and_then(|v| v.as_f64()),
        supports_tools: body
            .get("supports_tools")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        supports_vision: body
            .get("supports_vision")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        // A custom model is a hand-entered declaration, but only about the fields the operator
        // actually filled in. An omitted `supports_vision` is silence, not a declaration of
        // blindness, so it is recorded as unknown and the request-build gate keeps sending images
        // (refs #7957). Recording the `unwrap_or(false)` above as a fact would strip a vision
        // model's images with no error the moment someone added it without ticking the box.
        vision_known: body
            .get("supports_vision")
            .and_then(|v| v.as_bool())
            .is_some(),
        supports_streaming: body
            .get("supports_streaming")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        supports_thinking: body
            .get("supports_thinking")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        reasoning_echo_policy: librefang_types::model_catalog::ReasoningEchoPolicy::default(),
        // Optional open-vocabulary declaration (#8591). Absent means "the
        // operator declared nothing": the canonical set is advertised, and
        // the drivers keep the legacy `max` spelling until a list says
        // otherwise. Parsed strictly above (#8616 review).
        supported_efforts,
        default_effort,
        // `off_allowed` defaults to true; an explicitly sent value wins.
        off_allowed: body
            .get("off_allowed")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        mandatory: body
            .get("mandatory")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        aliases: vec![],
    };

    // Same modality-aware gate the catalog loaders apply: text entries
    // must have nonzero context_window and max_output_tokens. Reject
    // synchronously so misconfigured custom models can't enter the
    // catalog and propagate `0` into compaction / budget math.
    if let Err(e) = entry.validate() {
        return ApiErrorResponse::bad_request(e).into_json_tuple();
    }

    let entry_for_closure = entry.clone();
    let mut added = false;
    state.kernel.model_catalog_update(&mut |catalog| {
        added = catalog.add_custom_model(entry_for_closure.clone());
    });
    if !added {
        return ApiErrorResponse::conflict(format!(
            "Model '{}' already exists for provider '{}'",
            id, provider
        ))
        .into_json_tuple();
    }

    // Persist to disk. If save fails, roll back the in-memory add so the
    // catalog stays consistent with what's on disk — otherwise the caller
    // sees "added" now but the model vanishes on the next daemon restart.
    let custom_path = state
        .kernel
        .home_dir()
        .join("data")
        .join("custom_models.json");
    if let Err(e) = state
        .kernel
        .model_catalog_load()
        .save_custom_models(&custom_path)
    {
        tracing::warn!("Failed to persist custom models: {e}");
        // Scope the rollback to this request's (id, provider) so a same-id custom model under another provider survives.
        // `remove_custom_model` prunes aliases left without a target; put back any that existed before this request so the rollback undoes only the add.
        let id_for_rollback = id.clone();
        let provider_for_rollback = provider.clone();
        state.kernel.model_catalog_update(&mut move |catalog| {
            let aliases = aliases_targeting(catalog, &id_for_rollback);
            catalog.remove_custom_model(&id_for_rollback, Some(&provider_for_rollback));
            for (alias, target) in &aliases {
                catalog.add_alias(alias, target);
            }
        });
        return ApiErrorResponse::internal_scrub(e).into_json_tuple();
    }

    (
        StatusCode::CREATED,
        Json(serde_json::json!({
            "id": id,
            "provider": provider,
            "status": "added"
        })),
    )
}

/// Alias mappings whose target is `model_id` (case-insensitive), so a failed-persist rollback can restore what `remove_custom_model` pruned.
fn aliases_targeting(
    catalog: &librefang_kernel::model_catalog::ModelCatalog,
    model_id: &str,
) -> Vec<(String, String)> {
    catalog
        .list_aliases()
        .iter()
        .filter(|(_, target)| target.eq_ignore_ascii_case(model_id))
        .map(|(alias, target)| (alias.clone(), target.clone()))
        .collect()
}

/// DELETE /api/models/custom/{id} — Remove a custom model.
#[utoipa::path(delete, path = "/api/models/custom/{id}", tag = "models", params(("id" = String, Path, description = "Model ID")), responses((status = 200, description = "Custom model removed")))]
pub async fn remove_custom_model(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(model_id): axum::extract::Path<String>,
) -> axum::response::Response {
    // Keep every removed entry so all of them can be restored if the subsequent persist fails, which keeps the in-memory catalog consistent with disk across failure paths.
    // The aliases pointing at this ID are kept too, because `remove_custom_model` prunes the ones it leaves without a target.
    let model_id_for_closure = model_id.clone();
    let mut removed = Vec::new();
    let mut pruned_aliases = Vec::new();
    state.kernel.model_catalog_update(&mut |catalog| {
        pruned_aliases = aliases_targeting(catalog, &model_id_for_closure);
        removed = catalog.remove_custom_model(&model_id_for_closure, None);
    });
    if removed.is_empty() {
        return ApiErrorResponse::not_found(format!("Custom model '{}' not found", model_id))
            .into_json_tuple()
            .into_response();
    }

    let custom_path = state
        .kernel
        .home_dir()
        .join("data")
        .join("custom_models.json");
    if let Err(e) = state
        .kernel
        .model_catalog_load()
        .save_custom_models(&custom_path)
    {
        tracing::warn!("Failed to persist custom models: {e}");
        state.kernel.model_catalog_update(&mut move |catalog| {
            for entry in &removed {
                catalog.add_custom_model(entry.clone());
            }
            for (alias, target) in &pruned_aliases {
                catalog.add_alias(alias, target);
            }
        });
        return ApiErrorResponse::internal_scrub(e)
            .into_json_tuple()
            .into_response();
    }

    StatusCode::NO_CONTENT.into_response()
}

// ── A2A (Agent-to-Agent) Protocol Endpoints ─────────────────────────

#[utoipa::path(
    post,
    path = "/api/providers/{name}/key",
    tag = "models",
    params(("name" = String, Path, description = "Provider name")),
    request_body = crate::types::JsonObject,
    responses(
        (status = 200, description = "API key set", body = crate::types::JsonObject),
        (status = 207, description = "API key saved and default provider switched, but one or more agents could not be migrated; response includes `sync_failures`", body = crate::types::JsonObject),
    )
)]
pub async fn set_provider_key(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    // Managed mode (#6695) refuses the whole request, not just the config write.
    // This handler writes `secrets.env` at the top and only *conditionally* reaches `persist_default_model` further down — the auto-switch branches depend on whether the current default already has a working key, which the caller cannot predict.
    // A guard at the config write would therefore refuse a request that had already rewritten `secrets.env` and mutated the process environment, and would return 200 or 423 for the identical request depending on daemon state.
    // Refusing first keeps the request atomic and the contract documentable: in a managed deployment provider credentials come from the environment or secret manifest, not from this route.
    if let Some(locked) = crate::routes::guard_config_write(state.kernel.config_path()) {
        return locked;
    }

    // Shape-check the path-supplied provider name BEFORE we derive an env
    // var from it. See `docs/issues/set-provider-key-arbitrary-names.md`.
    if let Err(msg) = crate::validation::check_provider_name_shape(&name) {
        return ApiErrorResponse::bad_request(msg).into_json_tuple();
    }

    let key = match body["key"].as_str() {
        Some(k) if !k.trim().is_empty() => k.trim().to_string(),
        _ => {
            return ApiErrorResponse::bad_request("Missing or empty 'key' field").into_json_tuple();
        }
    };

    // Look up env var from catalog; for unknown/custom providers derive one.
    // The catalog hit is the trust path (operator-curated `api_key_env`);
    // the derive path crosses a second gate (`check_derived_env_var`) so
    // path-supplied names can only land env vars that match the
    // `^[A-Z][A-Z0-9_]{0,63}_API_KEY$` shape — see
    // `docs/issues/set-provider-key-arbitrary-names.md`.
    let env_var = {
        let catalog = state.kernel.model_catalog_ref().load();
        let from_catalog = catalog
            .get_provider(&name)
            .map(|p| p.api_key_env.clone())
            .filter(|env| !env.trim().is_empty());
        match from_catalog {
            Some(env) => env,
            None => {
                // Custom provider — derive env var: MY_PROVIDER → MY_PROVIDER_API_KEY.
                let derived = format!("{}_API_KEY", name.to_uppercase().replace('-', "_"));
                if let Err(msg) = crate::validation::check_derived_env_var(&derived) {
                    return ApiErrorResponse::bad_request(msg).into_json_tuple();
                }
                derived
            }
        }
    };

    // Write to secrets.env file
    let secrets_path = state.kernel.home_dir().join("secrets.env");
    if let Err(e) = write_secret_env(&secrets_path, &env_var, &key) {
        return ApiErrorResponse::internal_scrub(e).into_json_tuple();
    }

    // Set env var in current process so detect_auth picks it up. Serialized
    // through the process-global env write guard (#5142) — `spawn_blocking`
    // does NOT serialize concurrent env mutations, it fans out across the
    // blocking pool.
    crate::secrets_env::set_env_var_guarded(env_var.clone(), key.clone()).await;

    // Re-enable fallback detection (user is adding a key, undo any prior suppress)
    // and refresh auth status.
    {
        let suppressed_path = state
            .kernel
            .home_dir()
            .join("data")
            .join("suppressed_providers.json");
        let name_for_closure = name.clone();
        state.kernel.model_catalog_update(&mut move |catalog| {
            catalog.unsuppress_provider(&name_for_closure);
            catalog.save_suppressed(&suppressed_path);
            catalog.detect_auth();
        });
    }

    // OpenRouter's model inventory changes frequently.
    // Refresh it before choosing or migrating a default so a delisted static entry can never be selected during this request.
    // Other providers keep the existing background-validation path.
    if name == "openrouter" {
        let base_url = {
            let catalog = state.kernel.model_catalog_ref().load();
            catalog
                .get_provider(&name)
                .map(|provider| provider.base_url.clone())
                .unwrap_or_default()
        };
        if !base_url.is_empty() {
            let result =
                librefang_kernel::model_catalog::probe_api_key(&name, &base_url, &key).await;
            let key_status = result.key_valid.map(|valid| {
                if valid {
                    librefang_types::model_catalog::AuthStatus::ValidatedKey
                } else {
                    librefang_types::model_catalog::AuthStatus::InvalidKey
                }
            });
            let available_models = result.available_models;
            let live_models = result.live_models;
            let model_list_fetched = result.model_list_fetched;
            let provider_id = name.clone();
            state.kernel.model_catalog_update(&mut move |catalog| {
                if let Some(status) = key_status {
                    catalog.set_provider_auth_status(&provider_id, status);
                }
                if model_list_fetched {
                    catalog.reconcile_live_provider_models(
                        &provider_id,
                        available_models.clone(),
                        live_models.clone(),
                    );
                }
            });
        }
    }

    // Kick off a background probe to validate the new key immediately so the
    // dashboard reflects ValidatedKey / InvalidKey without waiting for restart.
    state.kernel.clone().spawn_key_validation();

    // Auto-switch default provider if current default has no working key.
    // This fixes the common case where a user adds e.g. a Gemini key via dashboard
    // but their agent still tries to use the previous provider (which has no key).
    //
    // Read the effective default from the hot-reload override (if set) rather than
    // the stale boot-time config — a previous set_provider_key call may have already
    // switched the default.
    let (current_provider, current_model, current_key_env) = {
        let guard = state
            .kernel
            .default_model_override_ref()
            .read()
            .unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(dm) => (
                dm.provider.clone(),
                dm.model.clone(),
                dm.api_key_env.clone(),
            ),
            None => {
                let dm = state.kernel.config_ref().default_model.clone();
                (dm.provider, dm.model, dm.api_key_env)
            }
        }
    };
    let current_has_key = if current_key_env.is_empty() {
        false
    } else {
        std::env::var(&current_key_env)
            .ok()
            .filter(|v| !v.is_empty())
            .is_some()
    };
    let mut migrated_model: Option<(String, String)> = None;
    let switched = if !current_has_key && current_provider != name {
        // Find a default model for the newly-keyed provider
        let default_model = {
            let catalog = state.kernel.model_catalog_ref().load();
            catalog.automatic_default_model_for_provider(&name)
        };
        if let Some(model_id) = default_model {
            // Update config.toml to persist the switch
            let config_path = state.kernel.config_path().to_path_buf();
            if let Err(e) = persist_default_model(&config_path, &name, &model_id, &env_var) {
                tracing::warn!("Failed to persist default_model to config.toml: {e}");
            }

            // Hot-update the in-memory default model override so resolve_driver()
            // immediately creates drivers for the new provider — no restart needed.
            {
                let new_dm = librefang_types::config::DefaultModelConfig {
                    provider: name.clone(),
                    model: model_id,
                    api_key_env: env_var.clone(),
                    base_url: None,
                    ..Default::default()
                };
                let mut guard = state
                    .kernel
                    .default_model_override_ref()
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                *guard = Some(new_dm);
            }
            true
        } else {
            false
        }
    } else if current_provider == name {
        // If the current OpenRouter default was a free model that disappeared, migrate it to another live free model.
        // Never replace it with a paid model automatically.
        let replacement = {
            let catalog = state.kernel.model_catalog_ref().load();
            (name == "openrouter"
                && librefang_kernel::model_catalog::is_free_openrouter_model(&current_model)
                && catalog.is_model_available(&name, &current_model) == Some(false))
            .then(|| catalog.closest_free_openrouter_model(&current_model))
            .flatten()
        };
        if let Some(model_id) = replacement {
            let old_model = current_model.clone();
            let config_path = state.kernel.config_path().to_path_buf();
            if let Err(e) = persist_default_model(&config_path, &name, &model_id, &env_var) {
                tracing::warn!("Failed to persist default_model to config.toml: {e}");
            }
            let mut guard = state
                .kernel
                .default_model_override_ref()
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let base = guard
                .clone()
                .unwrap_or_else(|| state.kernel.config_ref().default_model.clone());
            *guard = Some(librefang_types::config::DefaultModelConfig {
                model: model_id.clone(),
                api_key_env: env_var.clone(),
                ..base
            });
            migrated_model = Some((old_model, model_id));
            false
        } else {
            // User is saving a key for the current default provider.
            // The env var is already set above, but `default_model_override` must carry the correct `api_key_env` so `resolve_driver` reads it.
            let needs_update = {
                let guard = state
                    .kernel
                    .default_model_override_ref()
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                match guard.as_ref() {
                    Some(dm) => dm.api_key_env != env_var,
                    None => state.kernel.config_ref().default_model.api_key_env != env_var,
                }
            };
            if needs_update {
                let mut guard = state
                    .kernel
                    .default_model_override_ref()
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let base = guard
                    .clone()
                    .unwrap_or_else(|| state.kernel.config_ref().default_model.clone());
                *guard = Some(librefang_types::config::DefaultModelConfig {
                    api_key_env: env_var.clone(),
                    ..base
                });
            }
            false
        }
    } else {
        false
    };

    // Reset log-once flag so future provider removal gets logged again
    state
        .kernel
        .provider_unconfigured_flag()
        .store(false, std::sync::atomic::Ordering::Relaxed);

    // Trigger all active hands so they resume immediately
    state.kernel.trigger_all_hands();

    // If the effective default changed, update registry entries for agents that were using the old default so they immediately pick up the new provider/model.
    if switched || migrated_model.is_some() {
        let new_dm = {
            let guard = state
                .kernel
                .default_model_override_ref()
                .read()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .clone()
                .unwrap_or_else(|| state.kernel.config_ref().default_model.clone())
        };
        // `switched` is a full provider switch: every dashboard agent on the old provider should move regardless of which model it was on, so pass `None`.
        // `migrated_model` is an intra-provider free-model migration: only agents pinned to the specific delisted model should move, so narrow by `old_model`.
        let old_model_for_sync = migrated_model.as_ref().map(|(old, _)| old.as_str());
        let sync_failures =
            state
                .kernel
                .sync_default_model_agents(&current_provider, old_model_for_sync, &new_dm);
        if !sync_failures.is_empty() {
            if let Some((old_model, new_model)) = migrated_model.as_ref() {
                state
                    .kernel
                    .notify_model_migrated(
                        "system",
                        &name,
                        old_model,
                        new_model,
                        "the previous free model is no longer listed by the provider",
                    )
                    .await;
            }
            let mut resp = serde_json::json!({"status": "saved", "provider": name});
            if switched {
                resp["switched_default"] = serde_json::json!(true);
            }
            if let Some((old_model, new_model)) = migrated_model.as_ref() {
                resp["model_migrated"] = serde_json::json!(true);
                resp["old_model"] = serde_json::json!(old_model);
                resp["new_model"] = serde_json::json!(new_model);
            }
            resp["sync_failures"] = serde_json::json!(sync_failures
                .iter()
                .map(|(agent, err)| serde_json::json!({"agent": agent, "error": err}))
                .collect::<Vec<_>>());
            resp["message"] = if let Some((old_model, new_model)) = migrated_model.as_ref() {
                serde_json::json!(format!(
                    "API key saved and OpenRouter default model migrated from '{old_model}' to \
                     '{new_model}', but {} agent(s) could not be migrated and remain pinned to \
                     the old model on disk.",
                    sync_failures.len()
                ))
            } else {
                serde_json::json!(format!(
                    "API key saved and default provider switched to '{name}', but {} agent(s) \
                     could not be migrated and remain pinned to the old provider on disk.",
                    sync_failures.len()
                ))
            };
            // Mixed outcome: the key was saved but the fan-out half-applied.
            // 207 surfaces the partial failure instead of a lying 200.
            return (StatusCode::MULTI_STATUS, Json(resp));
        }
    }

    let mut resp = serde_json::json!({"status": "saved", "provider": name});
    if switched {
        resp["switched_default"] = serde_json::json!(true);
        resp["message"] = serde_json::json!(format!(
            "API key saved and default provider switched to '{}'.",
            name
        ));
    }
    if let Some((old_model, new_model)) = migrated_model {
        state
            .kernel
            .notify_model_migrated(
                "system",
                &name,
                &old_model,
                &new_model,
                "the previous free model is no longer listed by the provider",
            )
            .await;
        resp["model_migrated"] = serde_json::json!(true);
        resp["old_model"] = serde_json::json!(old_model);
        resp["new_model"] = serde_json::json!(new_model);
        resp["message"] = serde_json::json!(format!(
            "API key saved and OpenRouter default model migrated from '{old_model}' to \
             '{new_model}' because the previous free model is no longer available."
        ));
    }

    (StatusCode::OK, Json(resp))
}

/// DELETE /api/providers/{name}/key — Remove an API key for a provider.
#[utoipa::path(delete, path = "/api/providers/{name}/key", tag = "models", params(("name" = String, Path, description = "Provider name")), responses((status = 200, description = "API key deleted")))]
pub async fn delete_provider_key(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> axum::response::Response {
    // Shape-check the path-supplied provider name BEFORE we derive an env
    // var from it. Mirrors `set_provider_key`; without this gate an admin
    // could ask the daemon to `remove_var("STRIPE_API_KEY")` (etc.) on the
    // live process. See `docs/issues/set-provider-key-arbitrary-names.md`.
    if let Err(msg) = crate::validation::check_provider_name_shape(&name) {
        return ApiErrorResponse::bad_request(msg)
            .into_json_tuple()
            .into_response();
    }

    let env_var = {
        let catalog = state.kernel.model_catalog_ref().load();
        let from_catalog = catalog
            .get_provider(&name)
            .map(|p| p.api_key_env.clone())
            .filter(|env| !env.trim().is_empty());
        match from_catalog {
            Some(env) => env,
            None => {
                // Custom/unknown provider — derive env var from convention.
                let derived = format!("{}_API_KEY", name.to_uppercase().replace('-', "_"));
                if let Err(msg) = crate::validation::check_derived_env_var(&derived) {
                    return ApiErrorResponse::bad_request(msg)
                        .into_json_tuple()
                        .into_response();
                }
                derived
            }
        }
    };

    if env_var.is_empty() {
        return ApiErrorResponse::bad_request("Provider does not require an API key")
            .into_json_tuple()
            .into_response();
    }

    // Remove from secrets.env
    let secrets_path = state.kernel.home_dir().join("secrets.env");
    if let Err(e) = remove_secret_env(&secrets_path, &env_var) {
        return ApiErrorResponse::internal_scrub(e)
            .into_json_tuple()
            .into_response();
    }

    // Remove from process environment. `std::env::remove_var` carries the
    // same writer/reader UB contract as `set_var`; serialize it through the
    // SAME process-global env write guard (#5142) so a remove can never race
    // a concurrent guarded `set_var`. `spawn_blocking` does NOT serialize.
    crate::secrets_env::remove_env_var_guarded(env_var.clone()).await;

    // Suppress fallback/CLI detection for this provider and refresh auth
    {
        let suppressed_path = state
            .kernel
            .home_dir()
            .join("data")
            .join("suppressed_providers.json");
        let name_for_closure = name.clone();
        state.kernel.model_catalog_update(&mut move |catalog| {
            catalog.suppress_provider(&name_for_closure);
            catalog.clear_provider_available_models(&name_for_closure);
            catalog.save_suppressed(&suppressed_path);
            catalog.detect_auth();
        });
    }

    StatusCode::NO_CONTENT.into_response()
}

/// POST /api/providers/{name}/enable — Re-enable a previously suppressed
/// provider.
///
/// Pairs with DELETE /api/providers/{name}/key, which writes the provider
/// id into `suppressed_providers.json` so `detect_auth` stops promoting
/// the row back to `Configured` / `NotRequired` / `AutoDetected` via
/// CLI binary probes, local HTTP probes, or alias env vars. For
/// CLI-shape providers (`claude-code`, `codex-cli`, `gemini-cli`,
/// `qwen-code`) the existing `set_provider_key` / `set_provider_url`
/// un-suppress side-effects don't apply — there's no key or URL to
/// set — so without this endpoint a user who clicked "remove key" on a
/// CLI provider had no UI to revert. This endpoint is the explicit
/// re-enable signal and works uniformly for every provider shape.
///
/// Idempotent: calling on a non-suppressed provider is a no-op aside
/// from the `detect_auth` refresh.
#[utoipa::path(
    post,
    path = "/api/providers/{name}/enable",
    tag = "models",
    params(("name" = String, Path, description = "Provider name")),
    responses(
        (status = 200, description = "Provider re-enabled", body = crate::types::JsonObject),
    ),
)]
pub async fn enable_provider(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    let suppressed_path = state
        .kernel
        .home_dir()
        .join("data")
        .join("suppressed_providers.json");
    let name_for_closure = name.clone();
    state.kernel.model_catalog_update(&mut move |catalog| {
        // Skip the disk write when nothing is suppressed — `save_suppressed`
        // unlinks the file when the set is empty, so an unconditional save
        // would touch the FS on every idempotent call.
        if catalog.is_suppressed(&name_for_closure) {
            catalog.unsuppress_provider(&name_for_closure);
            catalog.save_suppressed(&suppressed_path);
        }
        catalog.detect_auth();
    });

    // Kick off a background probe so any key still present in the
    // environment is re-validated and reflected as `ValidatedKey`
    // without waiting for the user's next dashboard refresh.
    state.kernel.clone().spawn_key_validation();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "enabled",
            "provider": name,
        })),
    )
}

/// PUT /api/providers/{name}/discovery — Toggle live model discovery (#6702).
///
/// Body: `{ "discover_models": true }`.
///
/// Model discovery used to be reachable only through the hard-coded local
/// provider ids, so a custom OpenAI-compatible endpoint registered under its
/// own id stayed at `model_count: 0` forever with no UI action to change that.
/// Flipping the flag here puts the provider on exactly the same probe path as
/// a built-in local one: the periodic probe loop, `POST .../test`, and the
/// live-model filter applied to `/api/models`.
///
/// The preference is operator state, so it is stored where the operator's other provider preferences already live — `data/provider_discovery.json` — and applied over the catalog at boot.
/// It deliberately does not go into the provider's own `providers/{name}.toml`: the boot-time registry sync rewrites those files from the registry, and no registry-shipped file carries `discover_models` at all, so a toggle written there was cleared by the next restart (#8407).
/// The setting therefore survives restarts for every provider, built-in ids included.
#[utoipa::path(
    put,
    path = "/api/providers/{name}/discovery",
    tag = "models",
    params(("name" = String, Path, description = "Provider identifier")),
    request_body = crate::types::JsonObject,
    responses(
        (status = 200, description = "Discovery setting updated", body = crate::types::JsonObject),
        (status = 400, description = "Invalid provider name or request body"),
        (status = 404, description = "Provider not found")
    )
)]
pub async fn set_provider_discovery(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    // The name becomes a key in the preference file and is matched against
    // provider ids, so gate its shape — same boundary as `set_provider_key`.
    if let Err(msg) = crate::validation::check_provider_name_shape(&name) {
        return ApiErrorResponse::bad_request(msg).into_json_tuple();
    }

    let discover = match body.get("discover_models").and_then(|v| v.as_bool()) {
        Some(v) => v,
        None => {
            return ApiErrorResponse::bad_request("Missing or non-boolean 'discover_models' field")
                .into_json_tuple();
        }
    };

    // `data/` is where the operator's other provider state lives
    // (`model_overrides.json`, `suppressed_providers.json`) and a directory the
    // registry sync never writes to, which is what makes the setting durable
    // (#8407).
    let prefs_path = state
        .kernel
        .home_dir()
        .join("data")
        .join("provider_discovery.json");
    // Serialize the whole mutate-snapshot-save cycle: the write happens outside the RCU closure so the closure's retries cannot leave a sticky error, but that leaves the snapshot free to race — with two concurrent PUTs, the older snapshot can land last and drop the newer preference even though its caller was answered 200 (#8411).
    let _write_guard = DISCOVERY_PREFS_WRITE_LOCK.lock().await;

    // Mutate the catalog inside the RCU closure and do the disk write outside
    // it. The closure may run more than once under contention, so the write has
    // to happen exactly once, after the mutation commits; keeping it inside also
    // left a failed attempt's error sticky, turning a later successful toggle
    // into a 500.
    let mut applied = false;
    let mut previous_flag = false;
    let mut previous_pref = None;
    state.kernel.model_catalog_update(&mut |catalog| {
        previous_flag = catalog
            .get_provider(&name)
            .map(|p| p.discover_models)
            .unwrap_or(false);
        previous_pref = catalog.provider_discover_preference(&name);
        applied = catalog.set_provider_discover_preference(&name, discover);
    });
    if !applied {
        return ApiErrorResponse::not_found(format!("Provider '{}' not found", name))
            .into_json_tuple();
    }

    // Persist from the snapshot the mutation above committed. Surface a failed
    // write instead of answering 200: the in-memory flip already happened, and a
    // preference that never reached disk comes back as "off" on the next boot —
    // the failure this endpoint exists to end (#7776, #8407).
    let snapshot = state.kernel.model_catalog_load();
    if let Err(e) = snapshot.save_discover_prefs(&prefs_path) {
        // Roll the flip back on a failed save, exactly like `add_custom_model` / `remove_custom_model`: a caller told the write failed must not leave discovery running until the next restart, which would then silently revert it (#8411).
        tracing::warn!("Failed to persist provider discovery preference: {e}");
        let name_for_rollback = name.clone();
        state.kernel.model_catalog_update(&mut move |catalog| {
            catalog.restore_provider_discover_preference(
                &name_for_rollback,
                previous_flag,
                previous_pref,
            );
        });
        return ApiErrorResponse::internal_scrub(e).into_json_tuple();
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "ok",
            "provider": name,
            "discover_models": discover,
        })),
    )
}

/// POST /api/providers/{name}/test — Test a provider's connectivity.
#[utoipa::path(post, path = "/api/providers/{name}/test", tag = "models", params(("name" = String, Path, description = "Provider name")), responses((status = 200, description = "Provider test result", body = crate::types::JsonObject)))]
pub async fn test_provider(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    let (env_var, base_url, key_required, discovers) = {
        let catalog = state.kernel.model_catalog_ref().load();
        match catalog.get_provider(&name) {
            Some(p) => (
                p.api_key_env.clone(),
                p.base_url.clone(),
                p.key_required,
                librefang_kernel::provider_health::discovers_models(p),
            ),
            None => {
                return ApiErrorResponse::not_found(format!("Unknown provider '{}'", name))
                    .into_json_tuple();
            }
        }
    };

    // ── CLI-based providers (no HTTP base URL) ──
    // Only treat as CLI provider if key is not required (true CLI providers
    // like claude-code, gemini-cli). Providers with key_required but empty
    // base_url are API providers missing configuration (e.g. OpenRouter proxied).
    if base_url.is_empty() && !key_required {
        let cli_start = Instant::now();
        let cli_ok = librefang_kernel::drivers::cli_provider_available(name.as_str());
        let cli_latency = cli_start.elapsed().as_millis();
        state.provider_test_cache.insert(
            name.clone(),
            super::ProviderTestResult::new(cli_latency, cli_ok),
        );
        return if cli_ok {
            (
                StatusCode::OK,
                Json(serde_json::json!({"status":"ok","provider":name,"latency_ms":cli_latency})),
            )
        } else {
            (
                StatusCode::OK,
                Json(
                    serde_json::json!({"status":"error","provider":name,"error":"CLI not found in PATH"}),
                ),
            )
        };
    }

    // ── Discovery providers (Ollama / vLLM / LM Studio / lemonade, plus any
    // provider that opted in via `discover_models`) ──
    // Delegate to the kernel's shared probe helper so the on-demand test
    // updates `auth_status` in the catalog (NotRequired on success,
    // LocalOffline on failure) and merges the discovered model list. Before
    // this, the endpoint only refreshed an in-memory cache — users could start
    // Ollama after LibreFang booted and the dashboard would stay stuck on
    // `local_offline` forever.
    // An opted-in provider without a base URL falls through to the
    // "Provider base URL not configured" branch below rather than probing an
    // empty URL; the built-in local ids keep their historical path verbatim so
    // an existing install sees no change.
    if discovers
        && (!base_url.is_empty() || librefang_kernel::provider_health::is_local_provider(&name))
    {
        let result = state
            .kernel
            .clone()
            .probe_local_provider(
                &name, &base_url, false, // user-triggered test — don't escalate to warn!
            )
            .await;
        let latency = result.latency_ms as u128;
        state.provider_test_cache.insert(
            name.clone(),
            super::ProviderTestResult::new(latency, result.reachable),
        );
        return if result.reachable {
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "ok",
                    "provider": name,
                    "latency_ms": latency,
                    "discovered_models": result.discovered_models.len(),
                })),
            )
        } else {
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "error",
                    "provider": name,
                    "latency_ms": latency,
                    "error": result.error.unwrap_or_else(|| "unreachable".to_string()),
                })),
            )
        };
    }

    // API providers with no base_url configured cannot be tested.
    if base_url.is_empty() {
        return ApiErrorResponse::bad_request("Provider base URL not configured").into_json_tuple();
    }

    // Treat empty-string env vars the same as missing — an env var set to ""
    // (e.g. `DEEPSEEK_API_KEY=` in secrets.env) should not bypass the guard.
    let api_key = std::env::var(&env_var)
        .ok()
        .filter(|k| !k.trim().is_empty());
    if key_required && api_key.is_none() && !env_var.is_empty() {
        return ApiErrorResponse::bad_request("Provider API key not configured").into_json_tuple();
    }

    let api_key_val = api_key.unwrap_or_default();

    // OpenRouter's model list is public and therefore cannot validate an API key.
    // Probe `/key` for authentication and refresh `/models` separately.
    // The shared runtime helper combines both operations.
    if name == "openrouter" {
        let start = Instant::now();
        let result =
            librefang_kernel::model_catalog::probe_api_key(&name, &base_url, &api_key_val).await;
        let latency_ms = start.elapsed().as_millis();
        let refreshed_models = result.live_models.len();
        let model_list_fetched = result.model_list_fetched;
        let key_valid = result.key_valid;
        let available_models = result.available_models;
        let live_models = result.live_models;
        state.kernel.model_catalog_update(&mut move |catalog| {
            if let Some(valid) = key_valid {
                let status = if valid {
                    librefang_types::model_catalog::AuthStatus::ValidatedKey
                } else {
                    librefang_types::model_catalog::AuthStatus::InvalidKey
                };
                catalog.set_provider_auth_status("openrouter", status);
            }
            if model_list_fetched {
                catalog.reconcile_live_provider_models(
                    "openrouter",
                    available_models.clone(),
                    live_models.clone(),
                );
            }
        });
        state.provider_test_cache.insert(
            name.clone(),
            super::ProviderTestResult::new(latency_ms, key_valid.is_some() || model_list_fetched),
        );

        return match key_valid {
            Some(true) => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "ok",
                    "provider": name,
                    "latency_ms": latency_ms,
                    "models_refreshed": refreshed_models,
                })),
            ),
            Some(false) => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "error",
                    "provider": name,
                    "error": "Authentication failed (HTTP 401/403)",
                    "models_refreshed": refreshed_models,
                })),
            ),
            None => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "error",
                    "provider": name,
                    "error": "OpenRouter key validation was inconclusive",
                    "models_refreshed": refreshed_models,
                })),
            ),
        };
    }

    // Reuse the shared probe HTTP client instead of building a fresh
    // `reqwest::Client` per request. Each rebuild paid a TLS-config init +
    // root-cert-chain load (~50–100 ms) on top of the actual handshake,
    // and that cost was being **counted as provider latency** below — so
    // a single `byteplus_coding 230 ms` round-trip surfaced on the
    // dashboard as `~500 ms` purely from the rebuilt client. Sharing the
    // pool also lets the second click reuse the warm TLS session.
    let client = librefang_kernel::provider_health::probe_client();
    let start = std::time::Instant::now();

    // ── Bedrock: AWS Signature auth — can't test with simple HTTP ──
    if name == "bedrock" || name == "aws-bedrock" {
        state
            .provider_test_cache
            .insert(name.clone(), super::ProviderTestResult::new(0, true));
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ok",
                "provider": name,
                "latency_ms": 0,
                "note": "AWS Bedrock uses IAM auth; key presence verified"
            })),
        );
    }

    // ── Provider-specific test URL ──
    // Anthropic-format providers (anthropic + byteplus_coding +
    // volcengine_coding + …) all probe via `/v1/models` with x-api-key
    // headers. Look up the registered ApiFormat instead of duplicating
    // the registry's name list here, so future Anthropic-protocol
    // providers don't need a parallel edit in this file.
    let api_format = librefang_llm_drivers::drivers::provider_api_format(&name);
    let is_anthropic_shape = matches!(
        api_format,
        Some(librefang_llm_drivers::drivers::ApiFormat::Anthropic)
    );
    // Native-Ollama providers expose model discovery at `/api/tags`, not
    // `/v1/models`. The registry reports `ApiFormat::Ollama` after #4810
    // so probing routes off api_format rather than the provider name —
    // any future Ollama-protocol server (e.g. Lemonade) auto-inherits
    // the right probe URL.
    let is_ollama_shape = matches!(
        api_format,
        Some(librefang_llm_drivers::drivers::ApiFormat::Ollama)
    );
    let test_url_str = if is_anthropic_shape {
        format!("{}/v1/models", base_url.trim_end_matches('/'))
    } else if is_ollama_shape {
        format!("{}/api/tags", base_url.trim_end_matches('/'))
    } else {
        match name.as_str() {
            "gemini" | "google" => format!(
                "{}/v1beta/models?key={}",
                base_url.trim_end_matches('/'),
                api_key_val
            ),
            "chatgpt" => format!("{}/me", base_url.trim_end_matches('/')),
            "github-copilot" => format!("{}/models", base_url.trim_end_matches('/')),
            "elevenlabs" => format!("{}/user", base_url.trim_end_matches('/')),
            _ => format!("{}/models", base_url.trim_end_matches('/')),
        }
    };

    let mut req = client.get(&test_url_str);
    if is_anthropic_shape {
        req = req
            .header("x-api-key", &api_key_val)
            .header("anthropic-version", "2023-06-01");
    } else if is_ollama_shape {
        // Local Ollama doesn't require auth; tunnelled / hosted Ollama
        // accepts a Bearer token (via `OLLAMA_API_KEY`). Send it only
        // when present so the localhost happy path stays unchanged.
        if !api_key_val.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", api_key_val));
        }
    } else {
        match name.as_str() {
            "gemini" | "google" => {
                // Key is in query param, no header needed
            }
            "github-copilot" => {
                req = req.header("Authorization", format!("token {}", api_key_val));
            }
            "elevenlabs" => {
                req = req.header("xi-api-key", &api_key_val);
            }
            _ => {
                if !api_key_val.is_empty() {
                    req = req.header("Authorization", format!("Bearer {}", api_key_val));
                }
            }
        }
    }

    let result = req.send().await;

    let status_code = match result {
        Ok(resp) => resp.status().as_u16(),
        Err(e) => {
            return (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "error",
                    "provider": name,
                    "error": format!("Connection failed: {e}"),
                })),
            );
        }
    };

    // Any HTTP response (even 400/404/500) means the service is reachable.
    // Only connection failures (handled above as Err) indicate unreachable.
    // Treat auth errors (401/403) specially — key is wrong.
    let latency_ms = start.elapsed().as_millis();

    // Cache test result so GET /api/providers can show latency for all providers.
    state.provider_test_cache.insert(
        name.clone(),
        super::ProviderTestResult::new(latency_ms, true),
    );

    // For Anthropic-protocol providers, 401/403/404 on /v1/models is a
    // **listing-endpoint-not-exposed** signal, not an auth failure. The
    // BytePlus and Volcengine "coding plan" tokens, for instance, work
    // fine for /v1/messages (the real chat path) but the same key gets
    // a 401 from /v1/models because that endpoint isn't part of the
    // coding-plan scope. Reporting "Authentication failed" makes the
    // dashboard show a red "broken provider" tile when the key is in
    // fact valid for actual inference. Treat the same status codes that
    // the background `probe_provider` already treats as `Ok` here too —
    // both paths now converge on the same Anthropic-shape semantics.
    if !is_anthropic_shape && (status_code == 401 || status_code == 403) {
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "error",
                "provider": name,
                "error": format!("Authentication failed (HTTP {})", status_code),
            })),
        )
    } else {
        // Any other HTTP response (200, 400, 404, 429, 500, etc.) means
        // the service is reachable. Report success with the status code.
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ok",
                "provider": name,
                "latency_ms": latency_ms,
            })),
        )
    }
}

/// PUT /api/providers/{name}/url — Set a custom base URL for a provider.
#[utoipa::path(put, path = "/api/providers/{name}/url", tag = "models", params(("name" = String, Path, description = "Provider name")), request_body = crate::types::JsonObject, responses((status = 200, description = "Provider URL set", body = crate::types::JsonObject)))]
pub async fn set_provider_url(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    // Managed mode (#6695): `[provider_urls]` and `[provider_proxy_urls]` are deployment configuration, persisted below at `upsert_provider_url` / `upsert_provider_proxy_url`.
    // Refuse before the in-memory catalog is mutated, so a refused request leaves neither the file nor the live catalog moved — otherwise the running daemon would drift from the manifest with nothing on disk to show for it.
    if let Some(locked) = crate::routes::guard_config_write(state.kernel.config_path()) {
        return locked;
    }

    // Accept any provider name — custom providers are supported via OpenAI-compatible format.
    let base_url_raw = match body["base_url"].as_str() {
        Some(u) if !u.trim().is_empty() => u.trim().to_string(),
        _ => {
            return ApiErrorResponse::bad_request("Missing or empty 'base_url' field")
                .into_json_tuple();
        }
    };

    // Validate URL scheme
    if !base_url_raw.starts_with("http://") && !base_url_raw.starts_with("https://") {
        return ApiErrorResponse::bad_request("base_url must start with http:// or https://")
            .into_json_tuple();
    }

    // Normalize for the common vLLM / LM Studio mistake: users paste
    // `http://host:port` (no path) and the OpenAI driver then hits
    // `/chat/completions` instead of `/v1/chat/completions`, getting a 404.
    // If the user gave us a host-only URL (path is empty or just "/"),
    // append `/v1` so OpenAI-compatible endpoints work out of the box.
    // Custom paths (`/api/openai`, `/openai/v1`, etc.) are left alone.
    // Issue #3138.
    //
    // Native-Ollama providers (#4810) speak `/api/chat` — appending `/v1`
    // would produce `/v1/api/chat` and break the deployment. Skip the
    // append when the provider is registered as Ollama-shape so paste
    // flows like `http://192.168.1.10:11434` keep working.
    let is_ollama_shape = matches!(
        librefang_llm_drivers::drivers::provider_api_format(&name),
        Some(librefang_llm_drivers::drivers::ApiFormat::Ollama)
    );
    let base_url = if is_ollama_shape {
        base_url_raw.trim_end_matches('/').to_string()
    } else {
        normalize_base_url(&base_url_raw)
    };

    // Optional proxy_url in same request
    let proxy_url = body["proxy_url"].as_str().map(|s| s.trim().to_string());
    if let Some(ref pu) = proxy_url {
        if !pu.is_empty()
            && !pu.starts_with("http://")
            && !pu.starts_with("https://")
            && !pu.starts_with("socks5://")
            && !pu.starts_with("socks5h://")
        {
            return ApiErrorResponse::bad_request(
                "proxy_url must start with http://, https://, socks5://, or socks5h://",
            )
            .into_json_tuple();
        }
    }

    // Persist both sections as one read-modify-write transaction. The shared
    // lock prevents another config endpoint from committing a stale snapshot,
    // while spawn_blocking keeps config parsing and the fsync-backed atomic
    // replacement off the Tokio worker.
    let config_path = state.kernel.config_path().to_path_buf();
    let _config_guard = state.config_write_lock.lock().await;
    let persist_name = name.clone();
    let persist_base_url = base_url.clone();
    let persist_proxy_url = proxy_url.clone();
    let persist_result = tokio::task::spawn_blocking(move || {
        upsert_provider_urls(
            &config_path,
            &persist_name,
            &persist_base_url,
            persist_proxy_url.as_deref(),
        )
        .map_err(|error| error.to_string())
    })
    .await;
    match persist_result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return ApiErrorResponse::internal_scrub(error).into_json_tuple(),
        Err(error) => {
            return ApiErrorResponse::internal_scrub(format!(
                "provider URL persistence task failed: {error}"
            ))
            .into_json_tuple();
        }
    }
    drop(_config_guard);

    // Commit the live catalog only after config.toml is durable. A failed
    // write therefore leaves both disk and runtime on the previous URL.
    // Reconfiguring the URL is also an explicit signal that the user wants
    // this provider active, so undo suppression from a prior key deletion.
    {
        let name_for_closure = name.clone();
        let base_url_for_closure = base_url.clone();
        let proxy_url_for_closure = proxy_url.clone();
        let suppressed_path = state
            .kernel
            .home_dir()
            .join("data")
            .join("suppressed_providers.json");
        state.kernel.model_catalog_update(&mut move |catalog| {
            catalog.set_provider_url(&name_for_closure, &base_url_for_closure);
            if let Some(ref pu) = proxy_url_for_closure {
                catalog.set_provider_proxy_url(&name_for_closure, pu);
            }
            // Skip the unsuppress + disk write when nothing is suppressed —
            // otherwise every URL edit (including those on already-active
            // providers) issues a no-op `remove_file` on
            // `suppressed_providers.json`.
            if catalog.is_suppressed(&name_for_closure) {
                catalog.unsuppress_provider(&name_for_closure);
                catalog.save_suppressed(&suppressed_path);
            }
            catalog.detect_auth();
        });
    }

    // Probe reachability at the new URL. Forward the configured api_key so
    // reverse-proxy-fronted endpoints (Open WebUI, LiteLLM, etc.) accept
    // the listing request — without this, they return 401 even when the
    // backing model server is healthy.
    let probe_env_var = {
        let catalog = state.kernel.model_catalog_ref().load();
        catalog
            .get_provider(&name)
            .map(|p| p.api_key_env.clone())
            .filter(|env| !env.trim().is_empty())
            .unwrap_or_else(|| format!("{}_API_KEY", name.to_uppercase().replace('-', "_")))
    };
    let probe_api_key = std::env::var(&probe_env_var)
        .ok()
        .filter(|v| !v.trim().is_empty());
    let probe = librefang_kernel::provider_health::probe_provider(
        &name,
        &base_url,
        probe_api_key.as_deref(),
    )
    .await;

    // Merge discovered models into catalog
    if !probe.discovered_models.is_empty() {
        // Pre-compute info outside the RCU closure (closure may retry on CAS).
        let info: Vec<librefang_kernel::provider_health::DiscoveredModelInfo> =
            if probe.discovered_model_info.is_empty() {
                probe
                    .discovered_models
                    .iter()
                    .map(librefang_kernel::provider_health::DiscoveredModelInfo::bare)
                    .collect()
            } else {
                probe.discovered_model_info.clone()
            };
        state.kernel.model_catalog_update(&mut |catalog| {
            catalog.merge_discovered_models(&name, &info);
        });
    }

    let mut resp = serde_json::json!({
        "status": "saved",
        "provider": name,
        "base_url": base_url,
        "reachable": probe.reachable,
        "latency_ms": probe.latency_ms,
    });
    if !probe.discovered_models.is_empty() {
        resp["discovered_models"] = serde_json::json!(probe.discovered_models);
    }
    if !probe.discovered_model_info.is_empty() {
        resp["discovered_model_info"] = serde_json::json!(probe.discovered_model_info);
    }

    (StatusCode::OK, Json(resp))
}

/// POST /api/providers/{name}/default — Set a provider as the default model provider.
///
/// Looks up the best default model for the given provider and updates both
/// the in-memory override and config.toml so it persists across restarts.
#[utoipa::path(
    post,
    path = "/api/providers/{name}/default",
    tag = "models",
    params(("name" = String, Path, description = "Provider identifier")),
    request_body(content = Option<crate::types::JsonObject>, content_type = "application/json", description = "Optional `{ \"model\": \"model-id\" }` to override the auto-selected default"),
    responses(
        (status = 200, description = "Default provider updated", body = crate::types::JsonObject),
        (status = 207, description = "Default provider updated, but one or more agents could not be migrated; response includes `sync_failures`", body = crate::types::JsonObject),
        (status = 400, description = "No model found for provider"),
        (status = 404, description = "Provider not found")
    )
)]
pub async fn set_default_provider(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    body: Option<axum::Json<serde_json::Value>>,
) -> impl IntoResponse {
    // Managed mode (#6695): the whole point of this route is to persist `[default_model]` into config.toml (`persist_default_model` below), which a managed deployment owns.
    // The guard runs before the catalog refreshes because those issue outbound HTTP to OpenRouter / EveryAPI — a refused request should cost nothing, and refreshing a catalog we are about to refuse to act on is pure waste.
    // Refusing here also keeps the in-memory `default_model_override` aligned with the file: the persist failure below is only a `warn!`, so without the guard a managed deployment would answer 200 and hot-switch the live default while the manifest kept saying otherwise — the exact silent drift managed mode exists to prevent.
    if let Some(locked) = crate::routes::guard_config_write(state.kernel.config_path()) {
        return locked;
    }

    if name == "openrouter" {
        let _ = crate::openrouter_catalog::refresh_if_stale(&state.kernel).await;
    }
    // `librefang models connect everyapi --set-default` lands here, so the
    // gateway's current model list decides which id becomes the daemon
    // default. Refresh before selecting; the availability guard below stays
    // OpenRouter-only (rejecting an everyapi model here would be a new 400
    // path, not part of making the catalog fresh).
    if name == "everyapi" {
        let _ = crate::everyapi_catalog::refresh_if_stale(&state.kernel).await;
    }
    // Accept optional {"model": "model-id"} body to override the auto-selected model.
    // This is needed for providers like ollama where models are dynamic and may
    // not be in the static catalog.
    let user_model = body
        .as_ref()
        .and_then(|b| b.get("model"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(String::from);

    // Verify the provider exists in the catalog
    let (default_model, env_var) = {
        let catalog = state.kernel.model_catalog_ref().load();
        let provider = match catalog.get_provider(&name) {
            Some(p) => p.clone(),
            None => {
                return ApiErrorResponse::not_found(format!("Provider '{}' not found", name))
                    .into_json_tuple();
            }
        };
        if let Some(ref model_id) = user_model {
            if name == "openrouter" {
                let openrouter_catalog_is_fresh = !catalog.live_provider_models_are_stale(
                    "openrouter",
                    librefang_kernel::model_catalog::OPENROUTER_MODEL_CATALOG_TTL,
                );
                if openrouter_catalog_is_fresh
                    && catalog.is_model_available(&name, model_id) == Some(false)
                {
                    return ApiErrorResponse::bad_request(format!(
                        "Model '{model_id}' is not available from provider '{name}'"
                    ))
                    .into_json_tuple();
                }
            }
        }
        let model_id = user_model.or_else(|| catalog.automatic_default_model_for_provider(&name));
        (model_id, provider.api_key_env.clone())
    };

    let model_id = match default_model {
        Some(id) => id,
        None => {
            return ApiErrorResponse::bad_request(format!(
                "No models found for provider '{}'. Specify a model in the request body: {{\"model\": \"model-name\"}}",
                name
            ))
            .into_json_tuple();
        }
    };

    // Update config.toml to persist the switch
    let config_path = state.kernel.config_path().to_path_buf();
    let persisted = match persist_default_model(&config_path, &name, &model_id, &env_var) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("Failed to persist default_model to config.toml: {e}");
            false
        }
    };

    // Read old default before updating, so sync_default_model_agents knows what to migrate
    let old_provider = {
        let guard = state
            .kernel
            .default_model_override_ref()
            .read()
            .unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(dm) => dm.provider.clone(),
            None => state.kernel.config_ref().default_model.provider.clone(),
        }
    };

    // Hot-update the in-memory default model override
    let new_dm = librefang_types::config::DefaultModelConfig {
        provider: name.clone(),
        model: model_id.clone(),
        api_key_env: env_var.clone(),
        base_url: None,
        ..Default::default()
    };
    {
        let mut guard = state
            .kernel
            .default_model_override_ref()
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(new_dm.clone());
    }

    // Update registry entries for agents that were tracking the old default.
    // This is an explicit user-driven default change (possibly same provider, different model), so every dashboard agent following the old default moves — pass `None` rather than narrowing to a specific old model.
    let sync_failures = state
        .kernel
        .sync_default_model_agents(&old_provider, None, &new_dm);

    let mut body = serde_json::json!({
        "status": "updated",
        "provider": name,
        "model": model_id,
        "api_key_env": env_var,
        "persisted": persisted,
    });
    if sync_failures.is_empty() {
        (StatusCode::OK, Json(body))
    } else {
        body["sync_failures"] = serde_json::json!(sync_failures
            .iter()
            .map(|(agent, err)| serde_json::json!({"agent": agent, "error": err}))
            .collect::<Vec<_>>());
        // Some agents stayed pinned to the old provider on disk — surface
        // the partial failure instead of a lying 200 (#5137).
        (StatusCode::MULTI_STATUS, Json(body))
    }
}

/// Safely persist the `[default_model]` section into config.toml using proper
/// TOML serialization (avoids format-string injection).
///
/// Read failures other than `NotFound` are propagated rather than silently
/// degrading to an empty config — the previous `unwrap_or_default()` path
/// would destroy every operator-authored section (e.g. `[email]`,
/// `[telegram]`, `[proxy]`) on any transient `EACCES` / `EIO` because the
/// rewrite then serialized a fresh table that contained only
/// `[default_model]`. See #5116. The on-disk replacement still goes through
/// [`crate::atomic_write`] so a crash between the temp-write and the rename
/// can never leave a partially-written `config.toml`.
fn persist_default_model(
    config_path: &std::path::Path,
    provider: &str,
    model: &str,
    api_key_env: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut dm_table = toml::map::Map::new();
    dm_table.insert(
        "provider".to_string(),
        toml::Value::String(provider.to_string()),
    );
    dm_table.insert("model".to_string(), toml::Value::String(model.to_string()));
    dm_table.insert(
        "api_key_env".to_string(),
        toml::Value::String(api_key_env.to_string()),
    );

    // Read existing config. A missing file is fine — the daemon may write
    // config.toml for the first time here — but any *other* read error
    // (permission denied, I/O failure) must abort: degrading to an empty
    // string would wipe out every other operator-authored section on
    // rewrite (refs #5116).
    let content = match std::fs::read_to_string(config_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(Box::new(e)),
    };
    let mut doc: toml::Value = if content.trim().is_empty() {
        toml::Value::Table(toml::map::Map::new())
    } else {
        toml::from_str(&content)?
    };
    let root = doc.as_table_mut().ok_or("Config is not a TOML table")?;
    root.insert("default_model".to_string(), toml::Value::Table(dm_table));
    let toml_str = toml::to_string_pretty(&doc)?;
    crate::atomic_write(config_path, toml_str.as_bytes())?;
    Ok(())
}

/// Normalize a user-supplied provider base URL.
///
/// `http://host:port` (no path) and `http://host:port/` are rewritten to
/// `http://host:port/v1` because every OpenAI-compatible local server we
/// support (Ollama, vLLM, LM Studio, LlamaSwap, llama-server, etc.) serves
/// its chat-completions endpoint at `/v1/chat/completions`. Without the
/// normalisation the OpenAI driver produces `/chat/completions` and the
/// server returns HTTP 404 — see issue #3138.
///
/// Custom paths (`/api/openai`, `/openai/v1`, `/router/some/path`) are left
/// untouched: if a user explicitly typed a path we trust it.
fn normalize_base_url(input: &str) -> String {
    let trimmed = input.trim().trim_end_matches('/').to_string();
    // After scheme there must be host[:port][/path…]. Find the first '/'
    // after the scheme separator to know whether a path was supplied.
    let after_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    let has_path = after_scheme.find('/').is_some();
    if has_path {
        // User supplied an explicit path — respect it.
        trimmed
    } else {
        // Bare host[:port] — assume OpenAI-compatible default.
        format!("{trimmed}/v1")
    }
}

// ── Credential pools (#4965) ────────────────────────────────────────────────

/// Render a `CredentialPoolStrategy` into the snake_case string used in
/// `config.toml`. Kept inline so the API JSON shape matches the config TOML
/// exactly — `round_robin`, never `RoundRobin` — and so we never depend on
/// `Debug` formatting (which would silently change response shape on a
/// future variant rename).
fn strategy_label(s: &librefang_llm_drivers::PoolStrategy) -> &'static str {
    use librefang_llm_drivers::PoolStrategy;
    match s {
        PoolStrategy::FillFirst => "fill_first",
        PoolStrategy::RoundRobin => "round_robin",
        PoolStrategy::Random => "random",
        PoolStrategy::LeastUsed => "least_used",
    }
}

/// GET /api/credential-pools — Per-provider credential pool snapshot.
///
/// Returns an array of provider pools (sorted by provider name) with their
/// strategy, available/total key counts, and per-credential redacted
/// snapshots. The raw API key is never serialized — only a `key_hint`
/// (last 4 chars prefixed by `****`) and per-key telemetry are included.
///
/// Each credential entry has the shape:
/// ```json
/// {
///   "label": "Primary",
///   "key_hint": "****abcd",
///   "priority": 10,
///   "request_count": 42,
///   "is_exhausted": false,
///   "cooldown_remaining_secs": null
/// }
/// ```
/// `cooldown_remaining_secs` is `null` while available, a non-negative
/// integer (seconds) while in a 429/402/5xx cooldown, or the literal
/// string `"permanent"` for keys marked permanently invalid by an auth
/// failure (the kernel encodes this as the `u64::MAX` sentinel
/// internally; this endpoint converts it to `"permanent"` so SDK
/// consumers do not encounter a `2^64 - 1` magic number).
///
/// Labels are carried with each materialized credential, so partial
/// env-var resolution (a configured pool entry whose env var is unset at
/// boot time) never shifts a label onto the wrong key/cooldown row.
///
/// Issue #4965: backs the dashboard Providers page credential-pools card
/// and the `librefang auth pool list` CLI command.
#[utoipa::path(
    get,
    path = "/api/credential-pools",
    tag = "models",
    operation_id = "list_credential_pools",
    responses(
        (status = 200, description = "Per-provider credential pool snapshots. \
            Each entry has `provider`, `strategy` (snake_case: \
            fill_first / round_robin / random / least_used), \
            `available_count`, `total_count`, and `credentials[]` with \
            fields `label`, `key_hint` (last 4 chars prefixed by `****`), \
            `priority`, `request_count`, `is_exhausted`, and \
            `cooldown_remaining_secs` (null | non-negative integer seconds \
            | literal string \"permanent\").",
         body = Vec<serde_json::Value>)
    )
)]
pub async fn list_credential_pools(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    // `credential_pool_summaries` is part of the `KernelApi` trait that
    // `AppState::kernel` already implements via the inherent forward in
    // `subsystem_forwards.rs` — the method is in scope on `state.kernel`
    // without an explicit `use` import.
    let summaries = state.kernel.credential_pool_summaries();

    let mut out: Vec<serde_json::Value> = Vec::with_capacity(summaries.len());
    for (_provider, summary) in summaries {
        let credentials: Vec<serde_json::Value> = summary
            .credentials
            .iter()
            .map(|c| {
                // The label travels with the credential inside the pool
                // (see PooledCredential::label), so a missing env-var skip
                // at boot can never shift labels onto the wrong row.
                let cooldown = c.cooldown_remaining_secs.map(|secs| {
                    if secs == u64::MAX {
                        serde_json::json!("permanent")
                    } else {
                        serde_json::json!(secs)
                    }
                });
                serde_json::json!({
                    "label": c.label,
                    "key_hint": c.key_hint,
                    "priority": c.priority,
                    "request_count": c.request_count,
                    "is_exhausted": c.is_exhausted,
                    "cooldown_remaining_secs": cooldown,
                })
            })
            .collect();
        out.push(serde_json::json!({
            "provider": summary.provider,
            "strategy": strategy_label(&summary.strategy),
            "available_count": summary.available_count,
            "total_count": summary.total_count,
            "credentials": credentials,
        }));
    }

    (StatusCode::OK, Json(out))
}

#[cfg(test)]
#[test]
fn normalize_base_url_appends_v1_for_bare_host() {
    assert_eq!(
        normalize_base_url("http://192.168.1.10:11434"),
        "http://192.168.1.10:11434/v1"
    );
    assert_eq!(
        normalize_base_url("http://192.168.1.10:11434/"),
        "http://192.168.1.10:11434/v1"
    );
    assert_eq!(
        normalize_base_url("http://localhost:8000"),
        "http://localhost:8000/v1"
    );
}

#[cfg(test)]
#[test]
fn normalize_base_url_preserves_explicit_path() {
    assert_eq!(
        normalize_base_url("http://192.168.1.10:11434/v1"),
        "http://192.168.1.10:11434/v1"
    );
    assert_eq!(
        normalize_base_url("http://192.168.1.10:11434/v1/"),
        "http://192.168.1.10:11434/v1"
    );
    assert_eq!(
        normalize_base_url("https://api.openai.com/v1"),
        "https://api.openai.com/v1"
    );
    assert_eq!(
        normalize_base_url("https://example.com/api/openai"),
        "https://example.com/api/openai"
    );
}

#[cfg(test)]
#[test]
fn normalize_base_url_trims_whitespace() {
    assert_eq!(
        normalize_base_url("  http://localhost:11434  "),
        "http://localhost:11434/v1"
    );
}

/// Upsert a provider URL and optional proxy URL in one config.toml replacement.
fn upsert_provider_urls(
    config_path: &std::path::Path,
    provider: &str,
    url: &str,
    proxy_url: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    if config_path.file_name().and_then(|n| n.to_str()) != Some("config.toml") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid config path '{}'", config_path.display()),
        )
        .into());
    }
    // Block path-traversal (`..`) but allow Windows drive-letter prefixes
    if config_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("unsafe config path '{}'", config_path.display()),
        )
        .into());
    }

    let content = if config_path.exists() {
        std::fs::read_to_string(config_path)?
    } else {
        String::new()
    };

    let mut doc: toml::Value = if content.trim().is_empty() {
        toml::Value::Table(toml::map::Map::new())
    } else {
        toml::from_str(&content)?
    };

    let root = doc.as_table_mut().ok_or("Config is not a TOML table")?;

    if !root.contains_key("provider_urls") {
        root.insert(
            "provider_urls".to_string(),
            toml::Value::Table(toml::map::Map::new()),
        );
    }
    let urls_table = root
        .get_mut("provider_urls")
        .and_then(|v| v.as_table_mut())
        .ok_or("provider_urls is not a table")?;

    urls_table.insert(provider.to_string(), toml::Value::String(url.to_string()));

    if let Some(proxy_url) = proxy_url {
        if !root.contains_key("provider_proxy_urls") {
            root.insert(
                "provider_proxy_urls".to_string(),
                toml::Value::Table(toml::map::Map::new()),
            );
        }
        let table = root
            .get_mut("provider_proxy_urls")
            .and_then(|v| v.as_table_mut())
            .ok_or("provider_proxy_urls is not a table")?;

        if proxy_url.is_empty() {
            table.remove(provider);
        } else {
            table.insert(
                provider.to_string(),
                toml::Value::String(proxy_url.to_string()),
            );
        }
    }

    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let toml_str = toml::to_string_pretty(&doc)?;
    crate::atomic_write(config_path, toml_str.as_bytes())?;
    Ok(())
}

// ══════════════════════════════════════════════════════════════════════
// GitHub Copilot OAuth Device Flow
// ══════════════════════════════════════════════════════════════════════

/// State for an in-progress device flow.
struct CopilotFlowState {
    device_code: String,
    interval: u64,
    expires_at: Instant,
}

/// Active device flows, keyed by poll_id. Auto-expire after the flow's TTL.
static COPILOT_FLOWS: LazyLock<DashMap<String, CopilotFlowState>> = LazyLock::new(DashMap::new);

/// POST /api/providers/github-copilot/oauth/start
///
/// Initiates a GitHub device flow for Copilot authentication.
/// Returns a user code and verification URI that the user visits in their browser.
#[utoipa::path(post, path = "/api/providers/github-copilot/oauth/start", tag = "models", responses((status = 200, description = "OAuth flow started", body = crate::types::JsonObject)))]
pub async fn copilot_oauth_start() -> impl IntoResponse {
    // Clean up expired flows first
    COPILOT_FLOWS.retain(|_, state| state.expires_at > Instant::now());

    match librefang_kernel::copilot_oauth::start_device_flow().await {
        Ok(resp) => {
            let poll_id = uuid::Uuid::new_v4().to_string();

            COPILOT_FLOWS.insert(
                poll_id.clone(),
                CopilotFlowState {
                    device_code: resp.device_code,
                    interval: resp.interval,
                    expires_at: Instant::now() + std::time::Duration::from_secs(resp.expires_in),
                },
            );

            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "user_code": resp.user_code,
                    "verification_uri": resp.verification_uri,
                    "poll_id": poll_id,
                    "expires_in": resp.expires_in,
                    "interval": resp.interval,
                })),
            )
        }
        Err(e) => scrubbed_provider_error("copilot_oauth_start", e),
    }
}

/// GET /api/providers/github-copilot/oauth/poll/{poll_id}
///
/// Poll the status of a GitHub device flow.
/// Returns `pending`, `complete`, `expired`, `denied`, or `error`.
/// On `complete`, saves the token to secrets.env and sets GITHUB_TOKEN.
#[utoipa::path(get, path = "/api/providers/github-copilot/oauth/poll/{poll_id}", tag = "models", params(("poll_id" = String, Path, description = "Poll ID")), responses((status = 200, description = "OAuth poll result", body = crate::types::JsonObject)))]
pub async fn copilot_oauth_poll(
    State(state): State<Arc<AppState>>,
    Path(poll_id): Path<String>,
) -> impl IntoResponse {
    let flow = match COPILOT_FLOWS.get(&poll_id) {
        Some(f) => f,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"status": "not_found", "error": "Unknown poll_id"})),
            )
        }
    };

    if flow.expires_at <= Instant::now() {
        drop(flow);
        COPILOT_FLOWS.remove(&poll_id);
        return (
            StatusCode::OK,
            Json(serde_json::json!({"status": "expired"})),
        );
    }

    let device_code = flow.device_code.clone();
    drop(flow);

    match librefang_kernel::copilot_oauth::poll_device_flow(&device_code).await {
        librefang_kernel::copilot_oauth::DeviceFlowStatus::Pending => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "pending"})),
        ),
        librefang_kernel::copilot_oauth::DeviceFlowStatus::Complete { access_token } => {
            // Save to secrets.env
            let secrets_path = state.kernel.home_dir().join("secrets.env");
            if let Err(e) = write_secret_env(&secrets_path, "GITHUB_TOKEN", &access_token) {
                let (status, Json(mut body)) = scrubbed_provider_error("copilot_token_persist", e);
                body["status"] = serde_json::Value::String("error".to_string());
                return (status, Json(body));
            }

            // Set in current process. Serialized through the process-global
            // env write guard (#5142) — `spawn_blocking` does NOT serialize
            // concurrent env mutations.
            crate::secrets_env::set_env_var_guarded("GITHUB_TOKEN", access_token.to_string()).await;

            // Refresh auth detection
            state.kernel.model_catalog_update(&mut |catalog| {
                catalog.detect_auth();
            });

            // Clean up flow state
            COPILOT_FLOWS.remove(&poll_id);

            (
                StatusCode::OK,
                Json(serde_json::json!({"status": "complete"})),
            )
        }
        librefang_kernel::copilot_oauth::DeviceFlowStatus::SlowDown { new_interval } => {
            // Update interval
            if let Some(mut f) = COPILOT_FLOWS.get_mut(&poll_id) {
                f.interval = new_interval;
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({"status": "pending", "interval": new_interval})),
            )
        }
        librefang_kernel::copilot_oauth::DeviceFlowStatus::Expired => {
            COPILOT_FLOWS.remove(&poll_id);
            (
                StatusCode::OK,
                Json(serde_json::json!({"status": "expired"})),
            )
        }
        librefang_kernel::copilot_oauth::DeviceFlowStatus::AccessDenied => {
            COPILOT_FLOWS.remove(&poll_id);
            (
                StatusCode::OK,
                Json(serde_json::json!({"status": "denied"})),
            )
        }
        librefang_kernel::copilot_oauth::DeviceFlowStatus::Error(e) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "error", "error": e})),
        ),
    }
}

// ---------------------------------------------------------------------------
// Catalog sync endpoints
// ---------------------------------------------------------------------------

/// POST /api/catalog/update — Sync model catalog from the remote repository.
///
/// Downloads the latest catalog TOML files from GitHub and caches them locally.
/// After syncing, the kernel's in-memory catalog is refreshed.
#[utoipa::path(post, path = "/api/catalog/update", tag = "models", responses((status = 200, description = "Catalog updated", body = crate::types::JsonObject)))]
pub async fn catalog_update(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.kernel.config_ref();
    let mirror = &cfg.registry.registry_mirror;
    let host = cfg.registry.registry_host.as_deref();
    // `true`, not `cfg.registry.auto_sync`: this handler is an explicit operator request to fetch, and `auto_sync` gates only the automatic paths.
    match librefang_kernel::catalog_sync::sync_catalog_to(
        state.kernel.home_dir(),
        mirror,
        host,
        true,
    )
    .await
    {
        Ok(result) => {
            // Refresh the in-memory catalog so the new models are available immediately
            {
                let home_dir = state.kernel.home_dir().to_path_buf();
                let cfg = state.kernel.config_ref();
                let provider_regions = cfg.provider_regions.clone();
                let provider_urls = cfg.provider_urls.clone();
                drop(cfg);
                state.kernel.model_catalog_update(&mut move |catalog| {
                    catalog.load_cached_catalog_for(&home_dir);
                    if !provider_regions.is_empty() {
                        let region_urls = catalog.resolve_region_urls(&provider_regions);
                        if !region_urls.is_empty() {
                            catalog.apply_url_overrides(&region_urls);
                        }
                    }
                    if !provider_urls.is_empty() {
                        catalog.apply_url_overrides(&provider_urls);
                    }
                    catalog.detect_auth();
                });
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "ok",
                    "files_downloaded": result.files_downloaded,
                    "models_count": result.models_count,
                    "timestamp": result.timestamp,
                })),
            )
                .into_response()
        }
        Err(e) => {
            let (status, Json(mut body)) = scrubbed_provider_error("catalog_update", e);
            body["status"] = serde_json::Value::String("error".to_string());
            body["message"] = body["error"].take();
            body.as_object_mut().expect("JSON object").remove("error");
            (status, Json(body)).into_response()
        }
    }
}

/// GET /api/catalog/status — Check last catalog sync time.
#[utoipa::path(get, path = "/api/catalog/status", tag = "models", responses((status = 200, description = "Catalog sync status", body = crate::types::JsonObject)))]
pub async fn catalog_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let last_sync = librefang_kernel::catalog_sync::last_sync_time_for(state.kernel.home_dir());
    Json(serde_json::json!({
        "last_sync": last_sync,
    }))
}

/// GET /api/providers/ollama/detect — Probe localhost for Ollama availability
#[utoipa::path(
    get,
    path = "/api/providers/ollama/detect",
    tag = "models",
    summary = "Check for a local Ollama server",
    responses(
        (status = 200, description = "Check for a local Ollama server", body = crate::types::JsonObject),
    )
)]
pub async fn detect_ollama() -> impl IntoResponse {
    let client = match librefang_kernel::http_client::client_builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return Json(serde_json::json!({ "available": false, "models": [] }));
        }
    };

    // Use 127.0.0.1 instead of localhost: on dual-stack hosts (macOS)
    // localhost resolves to ::1 first and Ollama binds IPv4 only, causing
    // probes to fail without reliable IPv4 fallback.
    match client.get("http://127.0.0.1:11434/api/tags").send().await {
        Ok(resp) if resp.status().is_success() => {
            let body: serde_json::Value = resp.json().await.unwrap_or_else(|e| {
                tracing::warn!("Ollama responded but JSON parse failed: {e}");
                serde_json::Value::Null
            });
            let models: Vec<String> = body["models"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m["name"].as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            Json(serde_json::json!({ "available": true, "models": models }))
        }
        _ => Json(serde_json::json!({ "available": false, "models": [] })),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        parse_claude_code_settings_model, parse_codex_configured_model,
        parse_gemini_style_settings_model, scrubbed_provider_error, synthesized_cli_model_row,
        upsert_provider_urls,
    };
    use crate::routes::agent_templates::{get_profile, list_profiles};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use axum::{Json, Router};
    use tower::ServiceExt;

    #[test]
    fn provider_internal_errors_do_not_expose_source_details() {
        let secret = "/private/home/secrets.env: permission denied; upstream body=token-value";
        let (status, Json(body)) = scrubbed_provider_error("test", secret);

        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["error"], "Internal server error");
        assert!(!body.to_string().contains(secret));
        assert!(!body.to_string().contains("secrets.env"));
        assert!(!body.to_string().contains("token-value"));
    }

    #[test]
    fn provider_urls_persist_together_without_clobbering_other_sections() {
        let temp = tempfile::tempdir().unwrap();
        let config_path = temp.path().join("config.toml");
        std::fs::write(
            &config_path,
            "[auth]\nmode = \"required\"\n\n[provider_urls]\nexisting = \"https://old.example/v1\"\n",
        )
        .unwrap();

        upsert_provider_urls(
            &config_path,
            "custom",
            "https://api.example/v1",
            Some("socks5://127.0.0.1:1080"),
        )
        .unwrap();

        let config: toml::Value =
            toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        assert_eq!(config["auth"]["mode"].as_str(), Some("required"));
        assert_eq!(
            config["provider_urls"]["existing"].as_str(),
            Some("https://old.example/v1")
        );
        assert_eq!(
            config["provider_urls"]["custom"].as_str(),
            Some("https://api.example/v1")
        );
        assert_eq!(
            config["provider_proxy_urls"]["custom"].as_str(),
            Some("socks5://127.0.0.1:1080")
        );
    }

    #[test]
    fn empty_provider_proxy_removes_only_that_provider() {
        let temp = tempfile::tempdir().unwrap();
        let config_path = temp.path().join("config.toml");
        std::fs::write(
            &config_path,
            "[provider_proxy_urls]\ncustom = \"http://old.example\"\nother = \"http://keep.example\"\n",
        )
        .unwrap();

        upsert_provider_urls(&config_path, "custom", "https://api.example/v1", Some("")).unwrap();

        let config: toml::Value =
            toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        assert!(config["provider_proxy_urls"].get("custom").is_none());
        assert_eq!(
            config["provider_proxy_urls"]["other"].as_str(),
            Some("http://keep.example")
        );
    }

    #[test]
    fn codex_config_extracts_top_level_model_past_provider_blocks() {
        // Verbatim shape of a Codex config.toml pointed at DeepSeek: the
        // top-level `model` precedes a `[model_providers.<id>]` block that also
        // carries a `name`/`model`-shaped key. The parser must read the ROOT
        // `model` and not be confused by nested table keys.
        let body = r#"
model = "deepseek-chat"
model_provider = "deepseek"
model_reasoning_effort = "medium"

[model_providers.deepseek]
name = "deepseek"
base_url = "https://api.deepseek.com/v1"
wire_api = "chat"
env_key = "DEEPSEEK_API_KEY"
"#;
        assert_eq!(
            parse_codex_configured_model(body).as_deref(),
            Some("deepseek-chat")
        );
    }

    #[test]
    fn codex_config_trims_and_handles_provider_only() {
        // Leading/trailing whitespace is trimmed; a lone provider block with no
        // top-level model yields None (nothing to surface).
        assert_eq!(
            parse_codex_configured_model("model = \"  gpt-5.5  \"\n").as_deref(),
            Some("gpt-5.5")
        );
        assert_eq!(
            parse_codex_configured_model("[model_providers.x]\nname = \"x\"\n"),
            None
        );
    }

    #[test]
    fn codex_config_rejects_empty_and_invalid() {
        // Empty model value, missing key, and non-TOML all degrade to None.
        assert_eq!(parse_codex_configured_model("model = \"\"\n"), None);
        assert_eq!(parse_codex_configured_model("model = \"   \"\n"), None);
        assert_eq!(parse_codex_configured_model(""), None);
        assert_eq!(
            parse_codex_configured_model("model_provider = \"trc\"\n"),
            None
        );
        assert_eq!(parse_codex_configured_model("this is not toml {{{"), None);
        // A non-string `model` (wrong type) must not panic.
        assert_eq!(parse_codex_configured_model("model = 42\n"), None);
    }

    #[test]
    fn claude_code_settings_prefers_top_level_model_then_env() {
        // Top-level `model` wins.
        assert_eq!(
            parse_claude_code_settings_model(r#"{"model": "kimi-k2-0905-preview"}"#).as_deref(),
            Some("kimi-k2-0905-preview")
        );
        // Falls back to env.ANTHROPIC_MODEL when no top-level model — and never
        // surfaces the auth token sitting beside it.
        let body = r#"{"env": {"ANTHROPIC_BASE_URL": "https://api.moonshot.cn/anthropic", "ANTHROPIC_AUTH_TOKEN": "sk-secret", "ANTHROPIC_MODEL": "kimi-k2-turbo"}}"#;
        assert_eq!(
            parse_claude_code_settings_model(body).as_deref(),
            Some("kimi-k2-turbo")
        );
        // Top-level wins over the env block when both are present.
        let both = r#"{"model": "kimi-top", "env": {"ANTHROPIC_MODEL": "kimi-env"}}"#;
        assert_eq!(
            parse_claude_code_settings_model(both).as_deref(),
            Some("kimi-top")
        );
    }

    #[test]
    fn claude_code_settings_rejects_empty_and_invalid() {
        assert_eq!(parse_claude_code_settings_model(r#"{"model": ""}"#), None);
        assert_eq!(
            parse_claude_code_settings_model(r#"{"model": "   "}"#),
            None
        );
        assert_eq!(parse_claude_code_settings_model("{}"), None);
        assert_eq!(parse_claude_code_settings_model(r#"{"model": 42}"#), None);
        assert_eq!(parse_claude_code_settings_model("not json {{{"), None);
        // An env block without ANTHROPIC_MODEL yields nothing.
        assert_eq!(
            parse_claude_code_settings_model(r#"{"env": {"ANTHROPIC_BASE_URL": "x"}}"#),
            None
        );
    }

    #[test]
    fn gemini_style_settings_reads_nested_model_name() {
        // Gemini CLI / Qwen Code store the active model as nested `model.name`.
        assert_eq!(
            parse_gemini_style_settings_model(r#"{"model": {"name": "gemini-3-pro-preview"}}"#)
                .as_deref(),
            Some("gemini-3-pro-preview")
        );
        assert_eq!(
            parse_gemini_style_settings_model(
                r#"{"model": {"name": "qwen3-coder-plus"}, "security": {}}"#
            )
            .as_deref(),
            Some("qwen3-coder-plus")
        );
        // Missing/empty/wrong-shape/invalid all degrade to None — a settings
        // file that pins no model (only general/ui/mcpServers keys) surfaces
        // nothing rather than a bogus row.
        assert_eq!(
            parse_gemini_style_settings_model(r#"{"general": {}, "mcpServers": {}}"#),
            None
        );
        assert_eq!(
            parse_gemini_style_settings_model(r#"{"model": {"name": "  "}}"#),
            None
        );
        assert_eq!(
            parse_gemini_style_settings_model(r#"{"model": "flat"}"#),
            None
        );
        assert_eq!(parse_gemini_style_settings_model("not json {{{"), None);
    }

    #[test]
    fn cli_row_synthesizes_with_expected_shape() {
        // A configured DeepSeek model not already in the catalog (id_already_known=false)
        // yields a `codex-cli/<model>` row tagged as `cli_config`-sourced.
        let row = synthesized_cli_model_row(
            "codex-cli",
            "Codex CLI",
            "deepseek-chat",
            false,
            true,
            false,
        )
        .expect("a fresh model must synthesize a row");
        assert_eq!(row["id"], "codex-cli/deepseek-chat");
        assert_eq!(row["provider"], "codex-cli");
        assert_eq!(row["display_name"], "deepseek-chat (Codex CLI)");
        assert_eq!(row["source"], "cli_config");
        assert_eq!(row["available"], true);
        // Picking this row gives the agent `codex-cli/deepseek-chat`, which the
        // driver strips to `--model deepseek-chat` — the end-to-end contract.
        assert_eq!(row["tier"], "custom");
        // Image-cost keys are present (null) so the shape matches catalog rows.
        assert!(row.get("image_input_cost_per_m").is_some());
        assert!(row["image_input_cost_per_m"].is_null());
        assert!(row.get("image_output_cost_per_m").is_some());

        // The same helper serves claude-code (e.g. a Kimi id via ANTHROPIC_BASE_URL).
        let cc = synthesized_cli_model_row(
            "claude-code",
            "Claude Code",
            "kimi-k2-0905-preview",
            false,
            true,
            false,
        )
        .expect("claude-code model must synthesize a row");
        assert_eq!(cc["id"], "claude-code/kimi-k2-0905-preview");
        assert_eq!(cc["display_name"], "kimi-k2-0905-preview (Claude Code)");
    }

    #[test]
    fn cli_row_dedups_against_known_catalog_id() {
        // When the configured model is already a catalog model (id_already_known=true),
        // no duplicate/sentinel row is synthesized — the caller passes the result of a
        // whole-catalog find_model lookup, so this holds even under ?tier=custom.
        assert!(
            synthesized_cli_model_row("codex-cli", "Codex CLI", "gpt-5.5", true, true, false)
                .is_none()
        );
        // A genuinely catalog-absent model still synthesizes.
        assert!(synthesized_cli_model_row(
            "codex-cli",
            "Codex CLI",
            "deepseek-chat",
            false,
            true,
            false
        )
        .is_some());
    }

    #[test]
    fn cli_row_respects_available_only_filter() {
        // available=false + available_only=true → suppressed; without the
        // filter it is still listed (marked unavailable) so the UI can show it.
        assert!(synthesized_cli_model_row(
            "codex-cli",
            "Codex CLI",
            "deepseek-chat",
            false,
            false,
            true
        )
        .is_none());
        let row = synthesized_cli_model_row(
            "codex-cli",
            "Codex CLI",
            "deepseek-chat",
            false,
            false,
            false,
        )
        .expect("unavailable model still listed when not filtering");
        assert_eq!(row["available"], false);
    }

    fn profile_router() -> Router {
        Router::new()
            .route("/api/profiles", get(list_profiles))
            .route("/api/profiles/{name}", get(get_profile))
    }

    #[tokio::test]
    async fn test_get_profile_found() {
        let app = profile_router();

        for name in &[
            "minimal",
            "coding",
            "research",
            "messaging",
            "automation",
            "full",
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("/api/profiles/{name}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();

            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "profile '{name}' should exist"
            );

            let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["name"], *name);
            assert!(
                json["tools"].is_array(),
                "tools should be an array for '{name}'"
            );
        }
    }

    #[tokio::test]
    async fn test_get_profile_not_found() {
        let app = profile_router();

        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/profiles/nonexistent")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not found"));
    }

    #[test]
    fn test_provider_json_includes_media_capabilities() {
        let provider = librefang_types::model_catalog::ProviderInfo {
            id: "openai".into(),
            display_name: "OpenAI".into(),
            media_capabilities: vec!["image_generation".into(), "text_to_speech".into()],
            ..Default::default()
        };
        let json = serde_json::json!({
            "id": provider.id,
            "display_name": provider.display_name,
            "media_capabilities": provider.media_capabilities,
        });
        let caps = json["media_capabilities"].as_array().unwrap();
        assert_eq!(caps.len(), 2);
        assert_eq!(caps[0], "image_generation");
        assert_eq!(caps[1], "text_to_speech");
    }

    #[tokio::test]
    async fn test_list_profiles_returns_all() {
        let app = profile_router();

        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/profiles")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);

        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let arr = json.as_array().unwrap();
        assert_eq!(arr.len(), 6);
    }
}
