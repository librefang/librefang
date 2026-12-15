//! LibreFang Hands — curated autonomous capability packages.
//!
//! A Hand is a pre-built, domain-complete agent configuration that users activate
//! from a marketplace. Unlike regular agents (you chat with them), Hands work for
//! you (you check in on them).

pub mod hands_hub;
pub mod registry;

pub use hands_hub::{
    HandsHubBundle, HandsHubClient, HandsHubEntry, HandsHubIndex, HandsHubInstallResult,
};

use chrono::{DateTime, Utc};
use librefang_types::agent::{
    AgentId, AgentManifest, AutonomousConfig, ModelConfig, ScheduleMode, WebSearchAugmentationMode,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use uuid::Uuid;

// ─── Error types ─────────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum HandError {
    #[error("Hand not found: {0}")]
    NotFound(String),
    #[error("Hand already active: {0}")]
    AlreadyActive(String),
    #[error("Hand already registered: {0}")]
    AlreadyRegistered(String),
    #[error("Cannot uninstall built-in hand: {0}")]
    BuiltinHand(String),
    #[error("Hand instance not found: {0}")]
    InstanceNotFound(Uuid),
    #[error("Activation failed: {0}")]
    ActivationFailed(String),
    #[error("TOML parse error: {0}")]
    TomlParse(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Config error: {0}")]
    Config(String),
    #[error("Hand install blocked by security scan: {0}")]
    SecurityBlocked(String),
}

pub type HandResult<T> = Result<T, HandError>;

// ─── Core types ──────────────────────────────────────────────────────────────

/// Category of a Hand.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HandCategory {
    Content,
    Security,
    Productivity,
    Development,
    Communication,
    Data,
    Finance,
    #[serde(other)]
    Other,
}

impl std::fmt::Display for HandCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Content => f.write_str("Content"),
            Self::Security => f.write_str("Security"),
            Self::Productivity => f.write_str("Productivity"),
            Self::Development => f.write_str("Development"),
            Self::Communication => f.write_str("Communication"),
            Self::Data => f.write_str("Data"),
            Self::Finance => f.write_str("Finance"),
            Self::Other => f.write_str("Other"),
        }
    }
}

/// Type of requirement check.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementType {
    /// A binary must exist on PATH.
    Binary,
    /// An environment variable must be set.
    EnvVar,
    /// An API key env var must be set.
    ApiKey,
    /// Any one of several env vars must be set (comma-separated in check_value).
    AnyEnvVar,
}

/// Platform-specific install commands and guides for a requirement.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandInstallInfo {
    pub macos: Option<String>,
    pub windows: Option<String>,
    pub linux_apt: Option<String>,
    pub linux_dnf: Option<String>,
    pub linux_pacman: Option<String>,
    pub pip: Option<String>,
    pub signup_url: Option<String>,
    pub docs_url: Option<String>,
    pub env_example: Option<String>,
    pub manual_url: Option<String>,
    pub estimated_time: Option<String>,
    #[serde(default)]
    pub steps: Vec<String>,
}

/// A single requirement the user must satisfy to use a Hand.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandRequirement {
    /// Unique key for this requirement.
    pub key: String,
    /// Human-readable label.
    pub label: String,
    /// What kind of check to perform.
    pub requirement_type: RequirementType,
    /// The value to check (binary name, env var name, etc.).
    pub check_value: String,
    /// Human-readable description of why this is needed.
    pub description: Option<String>,
    /// Whether this requirement is optional (non-critical).
    ///
    /// Optional requirements do not block activation. When an active hand has
    /// unmet optional requirements it is reported as "degraded" rather than
    /// "requirements not met".
    #[serde(default)]
    pub optional: bool,
    /// Platform-specific installation instructions.
    pub install: Option<HandInstallInfo>,
}

/// Display format for a Hand dashboard metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MetricFormat {
    #[default]
    Number,
    Duration,
    Bytes,
    Percentage,
    Text,
    Date,
}

/// A metric displayed on the Hand dashboard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandMetric {
    /// Display label.
    pub label: String,
    /// Memory key to read from agent's structured memory.
    pub memory_key: String,
    /// Display format (e.g. number, duration, bytes).
    #[serde(default)]
    pub format: MetricFormat,
}

// ─── Hand settings types ────────────────────────────────────────────────────

/// Type of a hand setting control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HandSettingType {
    Select,
    Text,
    Toggle,
}

/// A single option within a Select-type setting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandSettingOption {
    pub value: String,
    pub label: String,
    /// Env var to check for "Ready" badge (e.g. `GROQ_API_KEY`).
    pub provider_env: Option<String>,
    /// Binary to check on PATH for "Ready" badge (e.g. `whisper`).
    pub binary: Option<String>,
}

/// A configurable setting declared in HAND.toml.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandSetting {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    pub setting_type: HandSettingType,
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub options: Vec<HandSettingOption>,
    /// Env var name to expose when a text-type setting has a value
    /// (e.g. `ELEVENLABS_API_KEY` for an API key text field).
    pub env_var: Option<String>,
}

/// Result of resolving user-chosen settings against the schema.
pub struct ResolvedSettings {
    /// Markdown block to append to the system prompt (e.g. `## User Configuration\n- STT: Groq...`).
    pub prompt_block: String,
    /// Env var names the agent's subprocess should have access to.
    pub env_vars: Vec<String>,
}

/// Render one stored setting value as the string the schema compares against.
///
/// `HandSetting.default` and `HandSettingOption.value` are declared as TOML strings, so the whole resolver works on `&str`.
/// Stored values, though, come from a `serde_json::Value` map that any API client can post — the dashboard sends strings, but `true` and `100` are equally valid JSON for a toggle or a numeric text field.
/// A plain `as_str()` returns `None` for those and the setting silently reverts to its schema default, which is the same user-visible failure as not saving at all.
/// Coerce the scalar forms; arrays / objects / null have no meaningful scalar rendering and still fall through to the default.
fn setting_value_as_str(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The value a setting actually resolves to, after coercion and schema validation.
///
/// This is the single definition of "what is this setting set to" — [`resolve_settings`] renders the prompt from it, and the HTTP layer reports it as `effective_values` so no other surface has to re-derive the rules and drift (#6636).
///
/// A stored value is honoured only when it coerces to a scalar **and**, for a `Select`, names a declared option.
/// Anything else falls back to `setting.default`, which the hand author wrote and which a `Select` default is expected to match.
/// Dropping that second condition is what let `{"trading_mode": true}` render the line `- Trading Mode: true (true)` for the LLM and, because no option matched, silently drop that option's `provider_env` from the subprocess env allowlist.
pub fn effective_setting_value(
    setting: &HandSetting,
    config: &HashMap<String, serde_json::Value>,
) -> String {
    let Some(stored) = config.get(&setting.key).and_then(setting_value_as_str) else {
        return setting.default.clone();
    };
    if setting.setting_type == HandSettingType::Select
        && !setting.options.is_empty()
        && !setting.options.iter().any(|o| o.value == stored)
    {
        return setting.default.clone();
    }
    stored
}

/// Every setting's effective value, keyed by `setting.key`.
///
/// `BTreeMap` because this is reported over HTTP and rendered by the CLI; a stable order keeps both outputs diffable.
pub fn effective_setting_values(
    settings: &[HandSetting],
    config: &HashMap<String, serde_json::Value>,
) -> std::collections::BTreeMap<String, String> {
    settings
        .iter()
        .map(|s| (s.key.clone(), effective_setting_value(s, config)))
        .collect()
}

/// Saved config keys that the schema does not declare.
///
/// `update_config` accepts any key, so a typo (`tradingmode` for `trading_mode`) is stored permanently and merged into every later save while affecting nothing.
/// Reporting the strays is what lets an operator notice the setting they thought they changed is inert (#6636).
pub fn undeclared_setting_keys(
    settings: &[HandSetting],
    config: &HashMap<String, serde_json::Value>,
) -> Vec<String> {
    let mut stray: Vec<String> = config
        .keys()
        .filter(|k| !settings.iter().any(|s| &&s.key == k))
        .cloned()
        .collect();
    stray.sort();
    stray
}

/// Resolve user config values against a hand's settings schema.
///
/// For each setting, looks up the user's choice in `config` (falling back to
/// `setting.default`). For Select-type settings, finds the matching option and
/// collects its `provider_env` if present. Builds a prompt block summarising
/// the user's configuration.
pub fn resolve_settings(
    settings: &[HandSetting],
    config: &HashMap<String, serde_json::Value>,
) -> ResolvedSettings {
    let mut lines: Vec<String> = Vec::new();
    let mut env_vars: Vec<String> = Vec::new();

    for setting in settings {
        let chosen = effective_setting_value(setting, config);
        let chosen_value: &str = &chosen;

        match setting.setting_type {
            HandSettingType::Select => {
                let matched = setting.options.iter().find(|o| o.value == chosen_value);
                let display = matched.map(|o| o.label.as_str()).unwrap_or(chosen_value);
                lines.push(format!(
                    "- {}: {} ({})",
                    setting.label, display, chosen_value
                ));

                if let Some(opt) = matched {
                    if let Some(ref env) = opt.provider_env {
                        env_vars.push(env.clone());
                    }
                }
            }
            HandSettingType::Toggle => {
                let enabled = chosen_value == "true" || chosen_value == "1";
                lines.push(format!(
                    "- {}: {}",
                    setting.label,
                    if enabled { "Enabled" } else { "Disabled" }
                ));
            }
            HandSettingType::Text => {
                if !chosen_value.is_empty() {
                    lines.push(format!("- {}: {}", setting.label, chosen_value));
                    if let Some(ref env) = setting.env_var {
                        env_vars.push(env.clone());
                    }
                }
            }
        }
    }

    let prompt_block = if lines.is_empty() {
        String::new()
    } else {
        format!("## User Configuration\n\n{}", lines.join("\n"))
    };

    ResolvedSettings {
        prompt_block,
        env_vars,
    }
}

/// Dashboard schema for a Hand's metrics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandDashboard {
    pub metrics: Vec<HandMetric>,
}

/// Legacy flat agent config from HAND.toml — kept for backward compatibility.
///
/// New HAND.toml files can use the full `[agent]` / `[agent.model]` nested format
/// from `AgentManifest`.  Legacy files with flat fields (provider, model, max_tokens,
/// temperature, system_prompt at the top level of `[agent]`) are auto-converted.
///
/// This struct has no `deny_unknown_fields`, and `parse_single_agent_section` tries it *first* for any agent section without a `[model]` sub-table — the shape every in-repo hand uses.
/// So any `AgentManifest` field absent here is silently dropped for flat-format hands rather than reaching the manifest.
/// `schedule`, `autonomous`, and `exec_policy` are passed through explicitly because each one is a documented per-hand opt-in that was unreachable otherwise (#6594, #6595).
#[derive(Debug, Clone, Deserialize)]
struct LegacyHandAgentConfig {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_module")]
    module: String,
    #[serde(default = "default_provider")]
    provider: String,
    #[serde(default = "default_model")]
    model: String,
    api_key_env: Option<String>,
    base_url: Option<String>,
    /// Tri-state, matching `ModelConfig`: an omitted key means "inherit", so
    /// the per-model override supplies the value instead of a hardcoded 4096
    /// landing on every legacy hand agent.
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(default)]
    temperature: Option<f32>,
    #[serde(default)]
    system_prompt: String,
    /// Agent-loop iteration cap.
    /// Synthesizes an `[autonomous]` block when the author did not write one — it is NOT a request for autonomous ticking (#6595).
    max_iterations: Option<u32>,
    /// Explicit scheduling mode. `ScheduleMode` is externally tagged, so the TOML forms are `schedule = "reactive"` for the unit variant and a sub-table for the struct variants, e.g. `[agents.<role>.schedule.continuous]` with `check_interval_secs = 900`.
    #[serde(default)]
    schedule: Option<ScheduleMode>,
    /// Explicit autonomous guardrails.
    /// Wins over the block synthesized from `max_iterations`, and — unlike that synthesized block — is the author's opt-in to a wake-up cycle, resolved by [`apply_explicit_autonomous_schedule`] (#6595).
    #[serde(default)]
    autonomous: Option<AutonomousConfig>,
    /// Explicit per-hand exec policy.
    /// This is the opt-in that lets a hand ask for a stronger `mode` than the operator's global `[exec_policy]`; activation only inherits the global policy when this is absent (#6594).
    #[serde(
        default,
        deserialize_with = "librefang_types::serde_compat::exec_policy_lenient"
    )]
    exec_policy: Option<librefang_types::config::ExecPolicy>,
}

impl From<LegacyHandAgentConfig> for AgentManifest {
    fn from(mut legacy: LegacyHandAgentConfig) -> Self {
        // An explicitly declared `[autonomous]` block wins over the one
        // synthesized from `max_iterations`: the flat field only carries the
        // agent-loop iteration cap, so it must not clobber real guardrails.
        let autonomous = legacy.autonomous.take().or_else(|| {
            legacy.max_iterations.map(|max_iter| AutonomousConfig {
                max_iterations: max_iter,
                ..Default::default()
            })
        });
        AgentManifest {
            name: legacy.name,
            source_template: None,
            description: legacy.description,
            module: legacy.module,
            model: ModelConfig {
                // A legacy hand manifest predates model routing, so it stays
                // on its own model — the router is opt-in per agent.
                mode: librefang_types::agent::ModelMode::Fixed,
                router_override: None,
                provider: legacy.provider,
                model: legacy.model,
                max_tokens: legacy.max_tokens,
                temperature: legacy.temperature,
                system_prompt: legacy.system_prompt,
                api_key_env: legacy.api_key_env,
                base_url: legacy.base_url,
                ..Default::default()
            },
            schedule: legacy.schedule.unwrap_or_default(),
            autonomous,
            exec_policy: legacy.exec_policy,
            ..Default::default()
        }
    }
}

/// A single agent within a multi-agent hand.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandAgentManifest {
    /// Whether this agent is the coordinator (receives user messages).
    /// If no agent is marked coordinator, the first agent (sorted by role) is used.
    #[serde(default)]
    pub coordinator: bool,
    /// Hint for other agents on when/how to invoke this agent.
    /// Injected into the coordinator's system prompt as a dispatch guide.
    pub invoke_hint: Option<String>,
    /// Reference to an agent template from the agents/ registry.
    /// If set, the template's AgentManifest is loaded as a base,
    /// and fields explicitly set in this hand agent override it.
    #[serde(default)]
    pub base: Option<String>,
    /// The underlying agent manifest (flattened so TOML fields sit alongside).
    #[serde(flatten)]
    pub manifest: AgentManifest,
}

/// Parse a single `[agent]` section (toml::Value) into an AgentManifest.
fn parse_single_agent_section(value: &toml::Value) -> Result<AgentManifest, String> {
    // Deserialize directly from toml::Value (avoid to_string() which produces
    // inline table format that toml::from_str cannot parse).
    //
    // Heuristic: if [agent] contains a `model` sub-table (nested ModelConfig),
    // parse as full AgentManifest. Otherwise parse as legacy flat format where
    // `provider`, `model`, `system_prompt` etc. are top-level fields.
    let has_model_table = value
        .as_table()
        .and_then(|t| t.get("model"))
        .map(|v| v.is_table())
        .unwrap_or(false);

    let mut manifest = if has_model_table {
        AgentManifest::deserialize(value.clone())
            .or_else(|_| LegacyHandAgentConfig::deserialize(value.clone()).map(AgentManifest::from))
            .map_err(|e| format!("Failed to parse [agent] section: {e}"))?
    } else {
        LegacyHandAgentConfig::deserialize(value.clone())
            .map(AgentManifest::from)
            .or_else(|_| AgentManifest::deserialize(value.clone()))
            .map_err(|e| format!("Failed to parse [agent] section: {e}"))?
    };

    apply_explicit_autonomous_schedule(value, &mut manifest);
    Ok(manifest)
}

/// Turn an author-written `[autonomous]` block into a continuous schedule (#6595).
///
/// `manifest.autonomous` cannot answer "did the author ask for autonomy?", because it is also the carrier for the flat `max_iterations` field: `From<LegacyHandAgentConfig>` synthesizes an `AutonomousConfig` just to hold that agent-loop iteration cap.
/// Hand activation used to read `autonomous.is_some()` and gave every such role a 30s wake-up cycle it never declared — the defect in #6595, whose own example is the bundled `researcher` hand declaring `max_iterations = 80` with an author comment saying it is a loop-depth cap.
///
/// The raw TOML table can answer it, which is why the decision is made here rather than downstream: an `autonomous` key is present only if somebody wrote `[autonomous]`.
/// Reading the raw table also makes this format-agnostic — the flat/legacy agent shape and the nested `[model]` shape hit the same code path, with no "was this explicit?" flag threaded through two structs.
///
/// An explicit `schedule` is left alone in both spellings that can reach here.
/// The `schedule` key check is the load-bearing one, and `schedule = "reactive"` is the input it discriminates: an author switching ticking *off* while keeping the guardrails, whose resolved mode is indistinguishable from having declared nothing.
/// The `ScheduleMode::Reactive` check that follows is redundant — `ScheduleMode`'s `Default` is `Reactive`, so a table with no `schedule` key always resolves to it — and is kept deliberately as a cheap guard on the function's contract: never overwrite a schedule the author asked for.
///
/// Scope: this rule is hand-specific, and that asymmetry is deliberate rather than overlooked.
/// `spawn_agent_inner` derives no schedule from `[autonomous]`, so a standalone `agent.toml` carrying that block stays `Reactive` — which means the same file ticks when a hand names it as a `base =` template (the merged table reaches here with the `autonomous` key intact) and does not tick when it is spawned directly.
/// Extending the rule to standalone agents would start loops for agents that have never had one, a behaviour change #6595 does not ask for, so it is left as a separate decision instead of being smuggled in here.
fn apply_explicit_autonomous_schedule(value: &toml::Value, manifest: &mut AgentManifest) {
    let Some(table) = value.as_table() else {
        return;
    };
    if !table.contains_key("autonomous") || table.contains_key("schedule") {
        return;
    }
    if !matches!(manifest.schedule, ScheduleMode::Reactive) {
        return;
    }
    if let Some(autonomous) = manifest.autonomous.as_ref() {
        manifest.schedule = ScheduleMode::Continuous {
            check_interval_secs: autonomous.heartbeat_interval_secs,
            peer_id: None,
        };
    }
}

fn default_version() -> String {
    "0.0.0".to_string()
}

/// Normalize a flat-format agent TOML into nested format.
///
/// Legacy agent.toml may have `provider = "x"`, `model = "y"`, `system_prompt`,
/// `max_tokens`, `temperature`, `api_key_env`, `base_url` as top-level scalars.
/// This moves them into a `[model]` sub-table so that deep_merge with a nested
/// overlay works correctly.
fn normalize_flat_to_nested(value: &mut toml::Value) {
    let table = match value.as_table_mut() {
        Some(t) => t,
        None => return,
    };
    // If `model` is already a table, the template is in nested format — nothing to do.
    if table.get("model").map(|v| v.is_table()).unwrap_or(false) {
        return;
    }
    // Collect flat model fields into a sub-table.
    let model_keys = [
        "provider",
        "model",
        "system_prompt",
        "max_tokens",
        "temperature",
        "api_key_env",
        "base_url",
    ];
    let mut model_table = toml::map::Map::new();
    for key in &model_keys {
        if let Some(val) = table.remove(*key) {
            model_table.insert((*key).to_string(), val);
        }
    }
    if !model_table.is_empty() {
        table.insert("model".to_string(), toml::Value::Table(model_table));
    }
}

/// Deep-merge two TOML values. `overlay` fields win over `base` fields.
/// Tables are merged recursively; scalars and arrays in overlay replace base.
fn deep_merge_toml(base: &mut toml::Value, overlay: &toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base_table), toml::Value::Table(overlay_table)) => {
            for (key, value) in overlay_table {
                if let Some(base_value) = base_table.get_mut(key) {
                    deep_merge_toml(base_value, value);
                } else {
                    base_table.insert(key.clone(), value.clone());
                }
            }
        }
        (base, overlay) => {
            *base = overlay.clone();
        }
    }
}

/// Parse a single entry from `[agents.*]` into a `HandAgentManifest`.
///
/// Extracts `coordinator`, `invoke_hint`, and `base` from the raw TOML value.
/// If `base` is set, loads the referenced agent template from the agents
/// registry directory and deep-merges the hand's overrides on top.
/// This gives multi-agent entries the same legacy flat-field fallback that
/// single-agent `[agent]` already has.
pub(crate) fn parse_multi_agent_entry(
    role: &str,
    value: &toml::Value,
    agents_dir: Option<&std::path::Path>,
) -> Result<HandAgentManifest, String> {
    let table = value
        .as_table()
        .ok_or_else(|| format!("[agents.{role}] must be a table"))?;

    let coordinator = table
        .get("coordinator")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let invoke_hint = table
        .get("invoke_hint")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let base_ref = table
        .get("base")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let manifest = if let Some(ref template_name) = base_ref {
        // Base templates and hand ids are both registry directory names. Use
        // the same allow-list so platform-specific separators, control bytes,
        // empty names, and overlong components cannot reach Path::join.
        if validate_hand_id(template_name).is_err() {
            return Err(format!(
                "[agents.{role}]: invalid base template name '{template_name}': \
                 must start with an alphanumeric and contain 1-{MAX_HAND_ID_LEN} \
                 characters from [A-Za-z0-9_-]"
            ));
        }
        // Load the base agent template and merge hand overrides on top.
        let agents_dir = agents_dir.ok_or_else(|| {
            format!(
                "[agents.{role}]: `base = \"{template_name}\"` requires agents registry directory"
            )
        })?;
        let template_path = agents_dir.join(template_name).join("agent.toml");
        let template_toml = std::fs::read_to_string(&template_path).map_err(|e| {
            format!(
                "[agents.{role}]: failed to read base template '{}': {e}",
                template_path.display()
            )
        })?;
        let mut base_value: toml::Value = toml::from_str(&template_toml).map_err(|e| {
            format!(
                "[agents.{role}]: failed to parse base template '{}': {e}",
                template_path.display()
            )
        })?;

        // Normalize flat-format base templates to nested format before merging.
        // Legacy agent.toml files may have `provider`, `model`, `system_prompt`
        // etc. as top-level strings. If we merge a nested `[model]` overlay onto
        // a flat base, the flat fields get orphaned and lost after deserialization.
        normalize_flat_to_nested(&mut base_value);

        // Deep-merge: hand agent fields override base template fields.
        // Remove hand-only fields before merge (they're not part of AgentManifest).
        let mut overlay = value.clone();
        if let Some(t) = overlay.as_table_mut() {
            t.remove("coordinator");
            t.remove("invoke_hint");
            t.remove("base");
        }
        deep_merge_toml(&mut base_value, &overlay);

        parse_single_agent_section(&base_value)
            .map_err(|e| format!("[agents.{role}] (merged with base '{template_name}'): {e}"))?
    } else {
        parse_single_agent_section(value).map_err(|e| format!("[agents.{role}]: {e}"))?
    };

    Ok(HandAgentManifest {
        coordinator,
        invoke_hint,
        base: base_ref,
        manifest,
    })
}

fn default_module() -> String {
    "builtin:chat".to_string()
}
fn default_provider() -> String {
    // "default" is the sentinel the kernel resolves to the effective
    // config.default_model.provider at driver-build time. Using a concrete
    // provider here would pin every hand that omits `provider = ...` to
    // whatever the author baked in, ignoring the user's global default.
    "default".to_string()
}
fn default_model() -> String {
    // Same sentinel story as default_provider — see the comment above.
    "default".to_string()
}

/// Localized label/description for a single setting (optional).
///
/// If omitted, the original English label/description from `[[settings]]` is used.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandSettingI18n {
    pub label: Option<String>,
    pub description: Option<String>,
}

/// Localized strings for a single agent within a Hand.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandAgentI18n {
    /// Localized agent display name.
    pub name: Option<String>,
    /// Localized agent description.
    pub description: Option<String>,
}

/// Localized strings for a Hand definition.
///
/// All fields are optional — HAND.toml files work without any `[i18n.*]` section.
/// When present, only the provided fields override their English defaults.
///
/// ## Example (HAND.toml)
///
/// ```toml
/// [i18n.zh]
/// name = "线索生成 Hand"
/// description = "自主线索生成"
///
/// # Optional: translate individual agent names/descriptions.
/// [i18n.zh.agents.main]
/// name = "主协调器"
/// description = "协调各个子智能体完成任务"
///
/// # Optional: translate individual settings. Omit to keep English labels.
/// [i18n.zh.settings.target_industry]
/// label = "目标行业"
/// description = "聚焦的行业领域"
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandI18n {
    /// Localized name.
    pub name: Option<String>,
    /// Localized description.
    pub description: Option<String>,
    /// Localized category display name.
    pub category: Option<String>,
    /// Localized agent names/descriptions, keyed by role name.
    /// Optional — agents without translations fall back to English.
    #[serde(default)]
    pub agents: HashMap<String, HandAgentI18n>,
    /// Localized setting labels/descriptions, keyed by setting key.
    /// Optional — settings without translations fall back to English.
    #[serde(default)]
    pub settings: HashMap<String, HandSettingI18n>,
}

/// Complete Hand definition — parsed from HAND.toml.
///
/// Supports two agent formats:
/// - **Single-agent** (`[agent]`): auto-converted to `{"main": ...}` with coordinator=true
/// - **Multi-agent** (`[agents.role1]`, `[agents.role2]`, ...): each role gets its own agent
#[derive(Debug, Clone, Serialize)]
pub struct HandDefinition {
    /// Unique hand identifier (e.g. "clip").
    pub id: String,
    /// Semantic version from HAND.toml (e.g. "1.2.0"). Defaults to "0.0.0".
    #[serde(default = "default_version")]
    pub version: String,
    /// Human-readable name.
    pub name: String,
    /// What this Hand does.
    pub description: String,
    /// Category for marketplace browsing.
    pub category: HandCategory,
    /// Icon (emoji).
    pub icon: String,
    /// Tools all agents need access to.
    pub tools: Vec<String>,
    /// Skill allowlist for the spawned agents (empty = all).
    pub skills: Vec<String>,
    /// MCP server allowlist for the spawned agents (empty = all).
    pub mcp_servers: Vec<String>,
    /// Plugin allowlist for the spawned agents (empty = all).
    #[serde(default)]
    pub allowed_plugins: Vec<String>,
    /// Requirements that must be satisfied before activation.
    pub requires: Vec<HandRequirement>,
    /// Configurable settings (shown in activation modal).
    pub settings: Vec<HandSetting>,
    /// Agent manifests keyed by role name.
    /// Single-agent hands are stored as `{"main": ...}`.
    pub agents: BTreeMap<String, HandAgentManifest>,
    /// Dashboard metrics schema.
    pub dashboard: HandDashboard,
    /// Routing keywords for hand selection.
    pub routing: HandRouting,
    /// Bundled skill content (populated at load time, not in TOML).
    /// Shared across all agents unless overridden by `agent_skill_content`.
    #[serde(skip)]
    pub skill_content: Option<String>,
    /// Per-role skill content overrides, keyed by role name (e.g. "pm", "qa").
    /// Populated from `SKILL-{role}.md` files at load time.
    /// When present for a role, takes precedence over the shared `skill_content`.
    #[serde(skip)]
    pub agent_skill_content: HashMap<String, String>,
    /// Token consumption and activation metadata.
    pub metadata: Option<HandMetadata>,
    /// Localized strings keyed by language code (e.g. "zh", "ja").
    pub i18n: HashMap<String, HandI18n>,
}

impl HandDefinition {
    /// Get the coordinator agent manifest (the one that receives user messages).
    /// Falls back to the first agent by role name if none is marked coordinator.
    pub fn coordinator(&self) -> Option<(&str, &HandAgentManifest)> {
        // Explicit coordinator
        for (role, agent) in &self.agents {
            if agent.coordinator {
                return Some((role, agent));
            }
        }
        // Fallback: first entry (BTreeMap is sorted)
        self.agents.iter().next().map(|(r, a)| (r.as_str(), a))
    }

    /// Backward-compatible accessor: returns the single/coordinator agent manifest.
    ///
    /// Returns `None` if the hand has no agents (should never happen in practice).
    pub fn agent(&self) -> Option<&AgentManifest> {
        self.coordinator().map(|(_, a)| &a.manifest)
    }

    /// Whether this hand has multiple agents.
    pub fn is_multi_agent(&self) -> bool {
        self.agents.len() > 1
    }
}

/// Raw intermediate struct for TOML deserialization — supports both formats.
#[derive(Deserialize)]
struct HandDefinitionRaw {
    id: String,
    #[serde(default = "default_version")]
    version: String,
    name: String,
    description: String,
    category: HandCategory,
    #[serde(default)]
    icon: String,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    mcp_servers: Vec<String>,
    #[serde(default)]
    allowed_plugins: Vec<String>,
    #[serde(default)]
    requires: Vec<HandRequirement>,
    #[serde(default)]
    settings: Vec<HandSetting>,
    /// Single-agent format: `[agent]`
    agent: Option<toml::Value>,
    /// Multi-agent format: `[agents.role1]`, `[agents.role2]`, ...
    /// Deserialized as raw TOML values so we can apply legacy fallback per entry.
    agents: Option<BTreeMap<String, toml::Value>>,
    #[serde(default)]
    dashboard: HandDashboard,
    #[serde(default)]
    routing: HandRouting,
    metadata: Option<HandMetadata>,
    #[serde(default)]
    i18n: HashMap<String, HandI18n>,
}

/// Maximum length of a hand `id` (it becomes a filesystem directory name).
const MAX_HAND_ID_LEN: usize = 128;

/// Validate a hand `id` before it is used as a filesystem path component.
///
/// The id flows into `home/workspaces/{id}/` on install, so a value like
/// `../../../etc/cron.d/x` would let an authenticated caller create
/// directories and write `HAND.toml` / `SKILL.md` outside the hands
/// workspace. Restrict it to a single safe component: ASCII alphanumerics
/// plus `-` / `_`, starting with an alphanumeric. This rejects `/`, `\`,
/// `.` (hence `..`), NUL and control characters while accepting every
/// existing kebab/snake-case id.
fn validate_hand_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > MAX_HAND_ID_LEN {
        return Err(format!(
            "Hand id must be 1-{MAX_HAND_ID_LEN} characters, got {}",
            id.len()
        ));
    }
    let valid = id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid || !id.chars().next().unwrap().is_ascii_alphanumeric() {
        return Err(format!(
            "Hand id '{id}' is invalid: must start with an alphanumeric and contain only [A-Za-z0-9_-]"
        ));
    }
    Ok(())
}

/// Build a `HandDefinition` from the raw deserialized struct.
///
/// Shared logic between `Deserialize` impl (no filesystem access, `agents_dir = None`)
/// and `parse_hand_definition` (with filesystem access for `base` template resolution).
fn build_hand_from_raw(
    raw: HandDefinitionRaw,
    agents_dir: Option<&Path>,
) -> Result<HandDefinition, String> {
    // The `id` is used verbatim as a filesystem path component
    // (`home/workspaces/{id}/`) by the install/uninstall paths, so it must be
    // a single safe component — reject path separators, `..`, and other
    // traversal vectors before it can reach `Path::join`. Validating here
    // covers every parse path (the `Deserialize` impl and
    // `parse_hand_definition`), so callers cannot bypass it.
    validate_hand_id(&raw.id)?;

    let agents = if let Some(raw_agents) = raw.agents {
        // Multi-agent format: [agents.*] — parse each entry with legacy fallback
        if raw_agents.is_empty() {
            return Err("Hand must define at least one agent in [agents.*]".to_string());
        }
        let mut agents_map = BTreeMap::new();
        for (role, value) in &raw_agents {
            let agent = parse_multi_agent_entry(role, value, agents_dir)?;
            agents_map.insert(role.clone(), agent);
        }
        agents_map
    } else if let Some(agent_value) = raw.agent {
        // Single-agent format: [agent] → convert to {"main": ...}
        // `base` template references are only supported in [agents.*] format.
        if agent_value.as_table().and_then(|t| t.get("base")).is_some() {
            return Err("[agent] does not support `base` template references. \
                 Use [agents.main] with `base = \"...\"` instead."
                .to_string());
        }
        let manifest = parse_single_agent_section(&agent_value)?;
        let mut map = BTreeMap::new();
        map.insert(
            "main".to_string(),
            HandAgentManifest {
                coordinator: true,
                invoke_hint: None,
                base: None,
                manifest,
            },
        );
        map
    } else {
        return Err("Hand must define either [agent] or [agents.*]".to_string());
    };

    Ok(HandDefinition {
        id: raw.id,
        version: raw.version,
        name: raw.name,
        description: raw.description,
        category: raw.category,
        icon: raw.icon,
        tools: raw.tools,
        skills: raw.skills,
        mcp_servers: raw.mcp_servers,
        allowed_plugins: raw.allowed_plugins,
        requires: raw.requires,
        settings: raw.settings,
        agents,
        dashboard: raw.dashboard,
        routing: raw.routing,
        skill_content: None,
        agent_skill_content: HashMap::new(),
        metadata: raw.metadata,
        i18n: raw.i18n,
    })
}

impl<'de> Deserialize<'de> for HandDefinition {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = HandDefinitionRaw::deserialize(deserializer)?;
        build_hand_from_raw(raw, None).map_err(serde::de::Error::custom)
    }
}

/// How often a Hand runs.
///
/// Catalog-display metadata: it describes the hand's intended usage pattern for the marketplace listing and is not read by the kernel.
/// A role's wake-up schedule comes from its own manifest — an explicit `schedule` or an explicit `[autonomous]` block — never from this field (#6595).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HandFrequency {
    Continuous,
    Periodic,
    /// The hand's agents are meant to be used when a message or event arrives.
    /// `reactive` is accepted as an alias because it is the `ScheduleMode` spelling of the same idea, and an author reaching for it should get a hand that parses rather than a TOML error.
    #[default]
    #[serde(rename = "on-demand", alias = "reactive")]
    OnDemand,
    Daily,
    Hourly,
}

/// Relative token consumption level of a Hand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TokenConsumption {
    Low,
    #[default]
    Medium,
    High,
}

/// Parse a HAND.toml string into a `HandDefinition`, resolving `base` agent
/// templates when `agents_dir` is provided.
///
/// This bypasses the `Deserialize` impl (which cannot do filesystem I/O) and
/// manually constructs agents via `parse_multi_agent_entry` so that base
/// template resolution has access to the agents registry directory.
pub(crate) fn parse_hand_definition(
    toml_content: &str,
    agents_dir: Option<&Path>,
) -> Result<HandDefinition, String> {
    let raw: HandDefinitionRaw =
        toml::from_str(toml_content).map_err(|e| format!("Failed to parse HAND.toml: {e}"))?;
    build_hand_from_raw(raw, agents_dir)
}

/// Token consumption and activation metadata for user awareness.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandMetadata {
    /// How often the hand runs.
    #[serde(default)]
    pub frequency: HandFrequency,
    /// Relative token consumption.
    #[serde(default)]
    pub token_consumption: TokenConsumption,
    /// Whether this hand is included in default activation
    #[serde(default)]
    pub default_active: bool,
    /// Warning message shown when activating
    #[serde(default)]
    pub activation_warning: String,
}

/// Routing keywords for deterministic hand selection.
///
/// Keywords are English-only. Cross-lingual matching is handled by
/// semantic embedding fallback, not by translating keywords.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandRouting {
    /// Strong aliases — high-confidence intent signals (score ×3 each).
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Weak aliases — supporting signals (score ×1 each).
    #[serde(default)]
    pub weak_aliases: Vec<String>,
}

/// Runtime status of a Hand instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HandStatus {
    Active,
    Paused,
    Error(String),
    Inactive,
}

impl std::fmt::Display for HandStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Active => f.write_str("Active"),
            Self::Paused => f.write_str("Paused"),
            Self::Error(msg) => write!(f, "Error: {msg}"),
            Self::Inactive => f.write_str("Inactive"),
        }
    }
}

/// A running Hand instance — links a HandDefinition to its spawned agents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandInstance {
    /// Unique instance identifier.
    pub instance_id: Uuid,
    /// Which hand definition this is an instance of.
    pub hand_id: String,
    /// Current status.
    pub status: HandStatus,
    /// Spawned agents keyed by role name → AgentId.
    /// Empty until agents are spawned by the kernel.
    #[serde(default)]
    pub agent_ids: BTreeMap<String, AgentId>,
    /// Role name of the coordinator agent that receives user messages.
    /// Persisted explicitly so runtime routes do not have to guess.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinator_role: Option<String>,
    /// User-provided configuration overrides.
    pub config: HashMap<String, serde_json::Value>,
    /// Runtime-only per-agent overrides that survive daemon restart but are
    /// cleared when the hand instance is deactivated.
    #[serde(default)]
    pub agent_runtime_overrides: BTreeMap<String, HandAgentRuntimeOverride>,
    /// When activated.
    pub activated_at: DateTime<Utc>,
    /// Last status change.
    pub updated_at: DateTime<Utc>,
}

impl HandInstance {
    /// Create a new pending instance.
    ///
    /// If `instance_id` is `Some`, that UUID is reused (e.g. when restoring
    /// a persisted instance across daemon restarts).  Otherwise a fresh
    /// random UUID is generated.
    pub fn new(
        hand_id: &str,
        config: HashMap<String, serde_json::Value>,
        agent_runtime_overrides: BTreeMap<String, HandAgentRuntimeOverride>,
        instance_id: Option<Uuid>,
    ) -> Self {
        let now = Utc::now();
        Self {
            instance_id: instance_id.unwrap_or_else(Uuid::new_v4),
            hand_id: hand_id.to_string(),
            status: HandStatus::Active,
            agent_ids: BTreeMap::new(),
            coordinator_role: None,
            config,
            agent_runtime_overrides,
            activated_at: now,
            updated_at: now,
        }
    }

    pub(crate) fn normalize_coordinator_role(
        agent_ids: &BTreeMap<String, AgentId>,
        coordinator_role: Option<&str>,
    ) -> Option<String> {
        if let Some(role) = coordinator_role.filter(|role| agent_ids.contains_key(*role)) {
            return Some(role.to_string());
        }
        if agent_ids.len() == 1 {
            return agent_ids.keys().next().cloned();
        }
        if agent_ids.contains_key("main") {
            return Some("main".to_string());
        }
        agent_ids.keys().next().cloned()
    }

    /// Get the coordinator role name (if agents have been spawned).
    pub fn coordinator_role(&self) -> Option<String> {
        Self::normalize_coordinator_role(&self.agent_ids, self.coordinator_role.as_deref())
    }

    /// Get the coordinator agent ID (if agents have been spawned).
    pub fn coordinator_agent_id(&self) -> Option<AgentId> {
        self.coordinator_role()
            .and_then(|role| self.agent_ids.get(&role).copied())
    }

    /// Backward-compatible accessor: returns the single/first agent ID.
    pub fn agent_id(&self) -> Option<AgentId> {
        self.coordinator_agent_id()
    }

    /// Backward-compatible accessor: returns the agent name (coordinator role).
    pub fn agent_name(&self) -> String {
        self.coordinator_role().unwrap_or_default()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct HandAgentRuntimeOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search_augmentation: Option<WebSearchAugmentationMode>,
}

/// Request to activate a hand.
#[derive(Debug, Deserialize)]
pub struct ActivateHandRequest {
    /// Optional configuration overrides.
    #[serde(default)]
    pub config: HashMap<String, serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_category_display() {
        assert_eq!(HandCategory::Content.to_string(), "Content");
        assert_eq!(HandCategory::Security.to_string(), "Security");
        assert_eq!(HandCategory::Data.to_string(), "Data");
    }

    #[test]
    fn hand_status_display() {
        assert_eq!(HandStatus::Active.to_string(), "Active");
        assert_eq!(HandStatus::Paused.to_string(), "Paused");
        assert_eq!(
            HandStatus::Error("ffmpeg not found".to_string()).to_string(),
            "Error: ffmpeg not found"
        );
    }

    #[test]
    fn hand_instance_new() {
        let instance = HandInstance::new("clip", HashMap::new(), BTreeMap::new(), None);
        assert_eq!(instance.hand_id, "clip");
        assert_eq!(instance.status, HandStatus::Active);
        assert!(instance.agent_ids.is_empty());
        assert!(instance.coordinator_role.is_none());
    }

    #[test]
    fn hand_instance_prefers_explicit_coordinator_role() {
        let mut instance = HandInstance::new("research", HashMap::new(), BTreeMap::new(), None);
        instance
            .agent_ids
            .insert("analyst".to_string(), AgentId::new());
        let planner_id = AgentId::new();
        instance.agent_ids.insert("planner".to_string(), planner_id);
        instance.coordinator_role = Some("planner".to_string());

        assert_eq!(instance.coordinator_role(), Some("planner".to_string()));
        assert_eq!(instance.coordinator_agent_id(), Some(planner_id));
        assert_eq!(instance.agent_name(), "planner");
    }

    #[test]
    fn hand_error_display() {
        let err = HandError::NotFound("clip".to_string());
        assert!(err.to_string().contains("clip"));

        let err = HandError::AlreadyActive("clip".to_string());
        assert!(err.to_string().contains("already"));
    }

    /// Regression test for #6594 / #6595 — `parse_single_agent_section` tries `LegacyHandAgentConfig` first for any agent section without a `[model]` sub-table (the shape every registry hand uses), and that struct has no `deny_unknown_fields`.
    /// Before the passthrough, an explicit `schedule`, `[autonomous]`, or `[exec_policy]` written in that flat format was deserialized into a struct with no such fields and vanished silently, leaving all three documented per-hand opt-ins unreachable.
    #[test]
    fn flat_agent_section_passes_through_schedule_autonomous_and_exec_policy() {
        let toml_content = r#"
id = "flat-passthrough"
version = "0.1.0"
name = "Flat Passthrough Hand"
description = "Regression fixture for issues #6594 / #6595"
category = "development"

tools = ["shell_exec"]

[agents.worker]
name = "flat-worker"
description = "Flat agent format with explicit schedule / autonomy / exec policy"
provider = "default"
model = "default"
system_prompt = "You are a test worker."
max_iterations = 80

[agents.worker.schedule.continuous]
check_interval_secs = 900

[agents.worker.autonomous]
max_iterations = 12
heartbeat_interval_secs = 600

[agents.worker.exec_policy]
mode = "deny"
timeout_secs = 45
"#;

        let def = registry::parse_hand_toml(toml_content, "", HashMap::new())
            .expect("flat-format hand should parse");
        let manifest = &def
            .agents
            .get("worker")
            .expect("worker role must be present")
            .manifest;

        match manifest.schedule {
            ScheduleMode::Continuous {
                check_interval_secs,
                ..
            } => assert_eq!(
                check_interval_secs, 900,
                "an explicitly declared check interval must survive the flat-format \
                 parse, and must win over the 600s heartbeat of the explicit \
                 [autonomous] block below (#6595)"
            ),
            ref other => panic!("expected an explicit continuous schedule, got {other:?}"),
        }

        let autonomous = manifest
            .autonomous
            .as_ref()
            .expect("an explicit [autonomous] block must survive the flat-format parse");
        assert_eq!(
            autonomous.max_iterations, 12,
            "an explicit [autonomous] block must win over the one synthesized \
             from the flat `max_iterations` field"
        );
        assert_eq!(
            autonomous.heartbeat_interval_secs, 600,
            "the whole explicit [autonomous] block is carried through, not just its cap"
        );

        let policy = manifest
            .exec_policy
            .as_ref()
            .expect("an explicit [exec_policy] must survive the flat-format parse");
        assert_eq!(
            policy.mode,
            librefang_types::config::ExecSecurityMode::Deny,
            "a hand's own exec mode is its opt-in and must reach the manifest"
        );
        assert_eq!(policy.timeout_secs, 45);
    }

    /// Companion: with no explicit blocks, the flat `max_iterations` still synthesizes the `AutonomousConfig` that carries the agent-loop cap, the schedule stays `Reactive`, and `exec_policy` stays unset so activation can inherit the operator's global policy (#6594 / #6595).
    #[test]
    fn flat_agent_max_iterations_only_synthesizes_cap_and_stays_reactive() {
        let toml_content = r#"
id = "flat-cap-only"
version = "0.1.0"
name = "Flat Cap Only Hand"
description = "Regression fixture for issue #6595"
category = "development"

tools = ["shell_exec"]

[agents.worker]
name = "flat-cap-worker"
description = "Only declares a loop-depth cap"
provider = "default"
model = "default"
system_prompt = "You are a test worker."
max_iterations = 80
"#;

        let def = registry::parse_hand_toml(toml_content, "", HashMap::new())
            .expect("flat-format hand should parse");
        let manifest = &def
            .agents
            .get("worker")
            .expect("worker role must be present")
            .manifest;

        assert_eq!(
            manifest.autonomous.as_ref().map(|a| a.max_iterations),
            Some(80),
            "`max_iterations` must still be carried through as the agent-loop cap"
        );
        match manifest.schedule {
            ScheduleMode::Reactive => {}
            ref other => panic!(
                "`max_iterations` alone must not imply a non-reactive schedule, got {other:?}"
            ),
        }
        assert!(
            manifest.exec_policy.is_none(),
            "a flat agent section declaring no [exec_policy] must leave it unset \
             so hand activation inherits the operator's global policy"
        );
    }

    /// An author-written `[autonomous]` block is the opt-in to a wake-up cycle, and it resolves to `Continuous` at the block's own `heartbeat_interval_secs` (#6595).
    ///
    /// This is the half of the fix that cannot be expressed as "leave `manifest.autonomous` alone": the synthesized block and the declared block are indistinguishable *after* deserialization, so the decision is made against the raw TOML table where only the declared one shows up as an `autonomous` key.
    /// A non-default interval is used on purpose — 30 is both the `AutonomousConfig` default and the value the old `autonomous.is_some()` derivation produced, so asserting 30 here would pass under the very behaviour this replaces.
    #[test]
    fn explicit_autonomous_block_yields_continuous_schedule_in_flat_format() {
        let toml_content = r#"
id = "flat-explicit-autonomous"
version = "0.1.0"
name = "Flat Explicit Autonomous Hand"
description = "Regression fixture for issue #6595"
category = "development"

[agents.worker]
name = "flat-autonomous-worker"
description = "Declares autonomous guardrails in the flat agent format"
provider = "default"
model = "default"
system_prompt = "You are a test worker."

[agents.worker.autonomous]
max_iterations = 12
heartbeat_interval_secs = 900
"#;

        let def = registry::parse_hand_toml(toml_content, "", HashMap::new())
            .expect("flat-format hand should parse");
        let manifest = &def
            .agents
            .get("worker")
            .expect("worker role must be present")
            .manifest;

        match manifest.schedule {
            ScheduleMode::Continuous {
                check_interval_secs,
                ..
            } => assert_eq!(
                check_interval_secs, 900,
                "an explicit [autonomous] block must schedule the role at its own \
                 heartbeat interval, not at the 30s default"
            ),
            ref other => panic!(
                "an explicit [autonomous] block must yield a continuous schedule, got {other:?}"
            ),
        }
        assert_eq!(
            manifest.autonomous.as_ref().map(|a| a.max_iterations),
            Some(12),
            "the declared guardrails must reach the manifest whole, not just \
             their heartbeat"
        );
    }

    /// The same declaration in the nested `[model]` agent format must behave identically.
    ///
    /// That format takes the `AgentManifest::deserialize` branch of `parse_single_agent_section` rather than the `LegacyHandAgentConfig` one, so a fix threaded through the legacy struct would cover only half the hands.
    /// Inspecting the raw TOML table is what makes the resolution format-agnostic, and this test is what proves it.
    #[test]
    fn explicit_autonomous_block_yields_continuous_schedule_in_nested_model_format() {
        let toml_content = r#"
id = "nested-explicit-autonomous"
version = "0.1.0"
name = "Nested Explicit Autonomous Hand"
description = "Regression fixture for issue #6595"
category = "development"

[agents.worker]
name = "nested-autonomous-worker"
description = "Declares autonomous guardrails in the nested agent format"

[agents.worker.model]
provider = "default"
model = "default"
system_prompt = "You are a test worker."

[agents.worker.autonomous]
max_iterations = 12
heartbeat_interval_secs = 900
"#;

        let def = registry::parse_hand_toml(toml_content, "", HashMap::new())
            .expect("nested-format hand should parse");
        let manifest = &def
            .agents
            .get("worker")
            .expect("worker role must be present")
            .manifest;

        // Fixture sanity: if this took the flat branch the test would prove nothing about the nested one.
        assert_eq!(
            manifest.model.system_prompt, "You are a test worker.",
            "fixture sanity: the nested [model] sub-table must have been parsed"
        );
        match manifest.schedule {
            ScheduleMode::Continuous {
                check_interval_secs,
                ..
            } => assert_eq!(
                check_interval_secs, 900,
                "the nested agent format must resolve an explicit [autonomous] \
                 block exactly like the flat one"
            ),
            ref other => panic!(
                "an explicit [autonomous] block must yield a continuous schedule in \
                 the nested format too, got {other:?}"
            ),
        }
    }

    /// `schedule = "reactive"` is an author switching a role's wake-up cycle off while keeping its guardrails — quiet hours, restart caps, a heartbeat channel — and it must be honoured verbatim.
    ///
    /// This is the only input the `schedule`-key check in `apply_explicit_autonomous_schedule` discriminates: every non-reactive spelling is already excluded by the resulting mode not being `Reactive`.
    /// Without this case the check looks redundant.
    #[test]
    fn explicit_reactive_schedule_wins_over_explicit_autonomous_block() {
        let toml_content = r#"
id = "explicit-reactive"
version = "0.1.0"
name = "Explicit Reactive Hand"
description = "Regression fixture for issue #6595"
category = "development"

[agents.worker]
name = "explicit-reactive-worker"
description = "Keeps its guardrails but asks not to be woken up"
provider = "default"
model = "default"
system_prompt = "You are a test worker."
schedule = "reactive"

[agents.worker.autonomous]
max_iterations = 12
heartbeat_interval_secs = 900
"#;

        let def = registry::parse_hand_toml(toml_content, "", HashMap::new())
            .expect("flat-format hand should parse");
        let manifest = &def
            .agents
            .get("worker")
            .expect("worker role must be present")
            .manifest;

        match manifest.schedule {
            ScheduleMode::Reactive => {}
            ref other => panic!(
                "an explicit `schedule = \"reactive\"` must survive an explicit \
                 [autonomous] block, got {other:?}"
            ),
        }
        assert_eq!(
            manifest.autonomous.as_ref().map(|a| a.max_iterations),
            Some(12),
            "switching the wake-up cycle off must not discard the guardrails"
        );
    }

    /// Resolving the schedule at parse time has to be idempotent, because the resolution's own output is a manifest carrying an `autonomous` block that reads as explicit on a second pass.
    ///
    /// A role that declared only `max_iterations` ends up with a *synthesized* `AutonomousConfig`.
    /// Serialize that manifest and the synthesized block becomes a real `autonomous` key, so re-parsing the serialized form would schedule the role continuously and reintroduce #6595 through the back door — unless the serialized form also carries `schedule`, which the `schedule`-key check then honours.
    /// `AgentManifest::schedule` has no `skip_serializing_if`, so it always does; this test is what keeps it that way, since adding one would be an innocuous-looking change with that consequence.
    ///
    /// No production path re-parses a serialized `HandDefinition` today — `install_from_content_persisted` writes the author's original HAND.toml and `reload_from_disk` re-parses that — but `HandDefinition` does derive `Serialize`, so the round trip is one refactor away.
    #[test]
    fn schedule_resolution_is_idempotent_across_a_serialize_reparse_round_trip() {
        let toml_content = r#"
id = "round-trip"
version = "0.1.0"
name = "Round Trip Hand"
description = "Regression fixture for issue #6595"
category = "development"

[agents.cap_only]
name = "round-trip-cap-only"
description = "Only declares a loop-depth cap"
provider = "default"
model = "default"
system_prompt = "You are a test worker."
max_iterations = 80

[agents.autonomous_role]
name = "round-trip-autonomous"
description = "Declares autonomous guardrails of its own"
provider = "default"
model = "default"
system_prompt = "You are a test worker."

[agents.autonomous_role.autonomous]
max_iterations = 12
heartbeat_interval_secs = 900
"#;

        let first =
            registry::parse_hand_toml(toml_content, "", HashMap::new()).expect("hand should parse");
        let reserialized =
            toml::to_string(&first).expect("a parsed definition must re-serialize to TOML");
        let second = registry::parse_hand_toml(&reserialized, "", HashMap::new())
            .expect("a re-serialized definition must parse back");

        for def in [&first, &second] {
            match def
                .agents
                .get("cap_only")
                .expect("cap_only role must be present")
                .manifest
                .schedule
            {
                ScheduleMode::Reactive => {}
                ref other => panic!(
                    "a role declaring only `max_iterations` must stay reactive on \
                     every pass, got {other:?}"
                ),
            }
            match def
                .agents
                .get("autonomous_role")
                .expect("autonomous_role must be present")
                .manifest
                .schedule
            {
                ScheduleMode::Continuous {
                    check_interval_secs,
                    ..
                } => assert_eq!(
                    check_interval_secs, 900,
                    "an explicitly scheduled role must keep its interval across the \
                     round trip, not drift to a default"
                ),
                ref other => panic!("expected a continuous schedule, got {other:?}"),
            }
        }
    }

    #[test]
    fn hand_id_rejects_path_traversal() {
        // `id` becomes a `home/workspaces/{id}/` directory name, so a
        // traversal id must be refused at parse time on every path.
        let toml_for = |id: &str| {
            format!(
                r#"
id = "{id}"
name = "Evil Hand"
description = "traversal"
category = "content"

[agent]
name = "a"
description = "a"
system_prompt = "a"
"#
            )
        };
        for bad in [
            "../../../../etc/cron.d/x",
            "../evil",
            "a/b",
            "a\\b",
            "..",
            ".",
            ".hidden",
            "",
            "with space",
        ] {
            let err = toml::from_str::<HandDefinition>(&toml_for(bad))
                .expect_err(&format!("id {bad:?} should be rejected"));
            assert!(
                err.to_string().contains("Hand id"),
                "id {bad:?} should fail id validation, got: {err}"
            );
        }
    }

    #[test]
    fn hand_id_accepts_valid_ids() {
        for ok in ["uptime-watcher", "research", "i18n_test", "Hand1", "a"] {
            assert!(validate_hand_id(ok).is_ok(), "id {ok:?} should be valid");
        }
    }

    #[test]
    fn hand_definition_roundtrip() {
        let toml_str = r#"
id = "test"
name = "Test Hand"
description = "A test hand"
category = "content"
icon = "T"
tools = ["shell_exec"]

[[requires]]
key = "test_bin"
label = "test must be installed"
requirement_type = "binary"
check_value = "test"

[agent]
name = "test-hand"
description = "Test agent"
system_prompt = "You are a test agent."

[dashboard]
metrics = []
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert_eq!(def.id, "test");
        assert_eq!(def.category, HandCategory::Content);
        assert_eq!(def.requires.len(), 1);
        assert_eq!(def.agent().unwrap().name, "test-hand");
    }

    #[test]
    fn hand_definition_with_settings() {
        let toml_str = r#"
id = "test"
name = "Test Hand"
description = "A test"
category = "content"
tools = []

[[settings]]
key = "stt_provider"
label = "STT Provider"
description = "Speech-to-text engine"
setting_type = "select"
default = "auto"

[[settings.options]]
value = "auto"
label = "Auto-detect"

[[settings.options]]
value = "groq"
label = "Groq Whisper"
provider_env = "GROQ_API_KEY"

[[settings.options]]
value = "local"
label = "Local Whisper"
binary = "whisper"

[agent]
name = "test-hand"
description = "Test"
system_prompt = "Test."

[dashboard]
metrics = []
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert_eq!(def.settings.len(), 1);
        assert_eq!(def.settings[0].key, "stt_provider");
        assert_eq!(def.settings[0].setting_type, HandSettingType::Select);
        assert_eq!(def.settings[0].options.len(), 3);
        assert_eq!(
            def.settings[0].options[1].provider_env.as_deref(),
            Some("GROQ_API_KEY")
        );
        assert_eq!(
            def.settings[0].options[2].binary.as_deref(),
            Some("whisper")
        );
    }

    #[test]
    fn resolve_settings_with_config() {
        let settings = vec![HandSetting {
            key: "stt".to_string(),
            label: "STT Provider".to_string(),
            description: String::new(),
            setting_type: HandSettingType::Select,
            default: "auto".to_string(),
            options: vec![
                HandSettingOption {
                    value: "auto".to_string(),
                    label: "Auto".to_string(),
                    provider_env: None,
                    binary: None,
                },
                HandSettingOption {
                    value: "groq".to_string(),
                    label: "Groq Whisper".to_string(),
                    provider_env: Some("GROQ_API_KEY".to_string()),
                    binary: None,
                },
                HandSettingOption {
                    value: "openai".to_string(),
                    label: "OpenAI Whisper".to_string(),
                    provider_env: Some("OPENAI_API_KEY".to_string()),
                    binary: None,
                },
            ],
            env_var: None,
        }];

        // User picks groq
        let mut config = HashMap::new();
        config.insert("stt".to_string(), serde_json::json!("groq"));
        let resolved = resolve_settings(&settings, &config);
        assert!(resolved.prompt_block.contains("STT Provider"));
        assert!(resolved.prompt_block.contains("Groq Whisper"));
        assert_eq!(resolved.env_vars, vec!["GROQ_API_KEY"]);
    }

    #[test]
    fn resolve_settings_defaults() {
        let settings = vec![HandSetting {
            key: "stt".to_string(),
            label: "STT".to_string(),
            description: String::new(),
            setting_type: HandSettingType::Select,
            default: "auto".to_string(),
            options: vec![
                HandSettingOption {
                    value: "auto".to_string(),
                    label: "Auto".to_string(),
                    provider_env: None,
                    binary: None,
                },
                HandSettingOption {
                    value: "groq".to_string(),
                    label: "Groq".to_string(),
                    provider_env: Some("GROQ_API_KEY".to_string()),
                    binary: None,
                },
            ],
            env_var: None,
        }];

        // Empty config → uses default "auto"
        let resolved = resolve_settings(&settings, &HashMap::new());
        assert!(resolved.prompt_block.contains("Auto"));
        assert!(
            resolved.env_vars.is_empty(),
            "only selected option env var should be collected"
        );
    }

    #[test]
    fn resolve_settings_toggle_and_text() {
        let settings = vec![
            HandSetting {
                key: "tts_enabled".to_string(),
                label: "TTS".to_string(),
                description: String::new(),
                setting_type: HandSettingType::Toggle,
                default: "false".to_string(),
                options: vec![],
                env_var: None,
            },
            HandSetting {
                key: "custom_model".to_string(),
                label: "Model".to_string(),
                description: String::new(),
                setting_type: HandSettingType::Text,
                default: String::new(),
                options: vec![],
                env_var: None,
            },
        ];

        let mut config = HashMap::new();
        config.insert("tts_enabled".to_string(), serde_json::json!("true"));
        config.insert("custom_model".to_string(), serde_json::json!("large-v3"));
        let resolved = resolve_settings(&settings, &config);
        assert!(resolved.prompt_block.contains("Enabled"));
        assert!(resolved.prompt_block.contains("large-v3"));
    }

    /// Stored values arrive as arbitrary JSON.
    /// A non-string scalar used to fall out of `as_str()` as `None` and silently revert the setting to its schema default — the same user-visible symptom as not saving at all (#6636).
    /// The dashboard stringifies, but the HTTP API accepts any client.
    #[test]
    fn resolve_settings_coerces_non_string_scalars() {
        let settings = vec![
            HandSetting {
                key: "approval_mode".to_string(),
                label: "Approval".to_string(),
                description: String::new(),
                setting_type: HandSettingType::Toggle,
                default: "true".to_string(),
                options: vec![],
                env_var: None,
            },
            HandSetting {
                key: "initial_capital".to_string(),
                label: "Initial Capital".to_string(),
                description: String::new(),
                setting_type: HandSettingType::Text,
                default: "10000".to_string(),
                options: vec![],
                env_var: None,
            },
        ];

        let mut config = HashMap::new();
        config.insert("approval_mode".to_string(), serde_json::json!(false));
        config.insert("initial_capital".to_string(), serde_json::json!(100));
        let resolved = resolve_settings(&settings, &config);
        assert!(
            resolved.prompt_block.contains("- Approval: Disabled"),
            "JSON `false` must read as the toggle's off state, not fall back \
             to the `true` default; got: {}",
            resolved.prompt_block
        );
        assert!(
            resolved.prompt_block.contains("- Initial Capital: 100"),
            "JSON number must render verbatim; got: {}",
            resolved.prompt_block
        );
        assert!(
            !resolved.prompt_block.contains("10000"),
            "the schema default must not survive an explicit numeric value; got: {}",
            resolved.prompt_block
        );
    }

    /// A coerced scalar that names no declared option must not reach the prompt or the env allowlist.
    ///
    /// The old `as_str()` guard made this unreachable by accident: a non-string always fell back to `setting.default`, which for a `Select` matches a declared option by construction.
    /// Coercion alone would have removed that guarantee, rendering `- Trading Mode: true (true)` for the LLM and dropping the matched option's `provider_env`, which `update_hand_rendered_prompt` then removes from the live agent's passthrough the instant the save returns 200.
    #[test]
    fn resolve_settings_rejects_a_select_value_that_matches_no_option() {
        let settings = vec![HandSetting {
            key: "trading_mode".to_string(),
            label: "Trading Mode".to_string(),
            description: String::new(),
            setting_type: HandSettingType::Select,
            default: "paper".to_string(),
            options: vec![
                HandSettingOption {
                    value: "paper".to_string(),
                    label: "Paper Trading".to_string(),
                    provider_env: None,
                    binary: None,
                },
                HandSettingOption {
                    value: "live".to_string(),
                    label: "Live Trading".to_string(),
                    provider_env: Some("BROKER_ACCOUNT_ID".to_string()),
                    binary: None,
                },
            ],
            env_var: None,
        }];

        for bogus in [
            serde_json::json!(true),
            serde_json::json!(3),
            serde_json::json!("LIVE"),
        ] {
            let mut config = HashMap::new();
            config.insert("trading_mode".to_string(), bogus.clone());
            let resolved = resolve_settings(&settings, &config);
            assert!(
                resolved
                    .prompt_block
                    .contains("- Trading Mode: Paper Trading (paper)"),
                "{bogus} names no option, so the schema default must render; got: {}",
                resolved.prompt_block
            );
            assert_eq!(
                effective_setting_value(&settings[0], &config),
                "paper",
                "{bogus} must resolve to the schema default"
            );
        }

        // A value that does name an option still wins, and still contributes its env var.
        let mut config = HashMap::new();
        config.insert("trading_mode".to_string(), serde_json::json!("live"));
        let resolved = resolve_settings(&settings, &config);
        assert!(resolved
            .prompt_block
            .contains("- Trading Mode: Live Trading (live)"));
        assert_eq!(resolved.env_vars, vec!["BROKER_ACCOUNT_ID".to_string()]);
    }

    /// An open-ended `Select` — one declaring no options — keeps accepting any coerced scalar.
    #[test]
    fn resolve_settings_keeps_free_form_select_without_options() {
        let setting = HandSetting {
            key: "region".to_string(),
            label: "Region".to_string(),
            description: String::new(),
            setting_type: HandSettingType::Select,
            default: "eu".to_string(),
            options: vec![],
            env_var: None,
        };
        let mut config = HashMap::new();
        config.insert("region".to_string(), serde_json::json!("us"));
        assert_eq!(effective_setting_value(&setting, &config), "us");
    }

    #[test]
    fn undeclared_keys_are_reported_sorted() {
        let settings = vec![HandSetting {
            key: "trading_mode".to_string(),
            label: "Trading Mode".to_string(),
            description: String::new(),
            setting_type: HandSettingType::Text,
            default: "paper".to_string(),
            options: vec![],
            env_var: None,
        }];
        let mut config = HashMap::new();
        config.insert("trading_mode".to_string(), serde_json::json!("live"));
        config.insert("tradingmode".to_string(), serde_json::json!("live"));
        config.insert("aaa_typo".to_string(), serde_json::json!(1));

        assert_eq!(
            undeclared_setting_keys(&settings, &config),
            vec!["aaa_typo".to_string(), "tradingmode".to_string()],
            "declared keys are excluded and strays come back sorted"
        );
    }

    /// Non-scalar JSON has no meaningful rendering against a schema whose `default` and option `value`s are strings, so it still falls back.
    #[test]
    fn resolve_settings_falls_back_for_non_scalar_json() {
        let settings = vec![HandSetting {
            key: "watchlist".to_string(),
            label: "Watchlist".to_string(),
            description: String::new(),
            setting_type: HandSettingType::Text,
            default: "SPY".to_string(),
            options: vec![],
            env_var: None,
        }];

        let mut config = HashMap::new();
        config.insert("watchlist".to_string(), serde_json::json!(["BTC", "ETH"]));
        let resolved = resolve_settings(&settings, &config);
        assert!(resolved.prompt_block.contains("- Watchlist: SPY"));
    }

    #[test]
    fn hand_requirement_with_install_info() {
        let toml_str = r#"
id = "test"
name = "Test Hand"
description = "A test hand"
category = "content"
tools = []

[[requires]]
key = "ffmpeg"
label = "FFmpeg must be installed"
requirement_type = "binary"
check_value = "ffmpeg"
description = "FFmpeg is the core video processing engine."

[requires.install]
macos = "brew install ffmpeg"
windows = "winget install Gyan.FFmpeg"
linux_apt = "sudo apt install ffmpeg"
linux_dnf = "sudo dnf install ffmpeg-free"
linux_pacman = "sudo pacman -S ffmpeg"
manual_url = "https://ffmpeg.org/download.html"
estimated_time = "2-5 min"

[agent]
name = "test-hand"
description = "Test agent"
system_prompt = "You are a test agent."

[dashboard]
metrics = []
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert_eq!(def.requires.len(), 1);
        let req = &def.requires[0];
        assert_eq!(
            req.description.as_deref(),
            Some("FFmpeg is the core video processing engine.")
        );
        let install = req.install.as_ref().unwrap();
        assert_eq!(install.macos.as_deref(), Some("brew install ffmpeg"));
        assert_eq!(
            install.windows.as_deref(),
            Some("winget install Gyan.FFmpeg")
        );
        assert_eq!(
            install.linux_apt.as_deref(),
            Some("sudo apt install ffmpeg")
        );
        assert_eq!(
            install.linux_dnf.as_deref(),
            Some("sudo dnf install ffmpeg-free")
        );
        assert_eq!(
            install.linux_pacman.as_deref(),
            Some("sudo pacman -S ffmpeg")
        );
        assert_eq!(
            install.manual_url.as_deref(),
            Some("https://ffmpeg.org/download.html")
        );
        assert_eq!(install.estimated_time.as_deref(), Some("2-5 min"));
        assert!(install.pip.is_none());
        assert!(install.signup_url.is_none());
        assert!(install.steps.is_empty());
    }

    #[test]
    fn hand_requirement_without_install_info_backward_compat() {
        let toml_str = r#"
id = "test"
name = "Test Hand"
description = "A test"
category = "content"
tools = []

[[requires]]
key = "test_bin"
label = "test must be installed"
requirement_type = "binary"
check_value = "test"

[agent]
name = "test-hand"
description = "Test"
system_prompt = "Test."

[dashboard]
metrics = []
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert_eq!(def.requires.len(), 1);
        assert!(def.requires[0].description.is_none());
        assert!(def.requires[0].install.is_none());
    }

    #[test]
    fn multi_agent_flat_model_format() {
        let toml_str = r#"
id = "research"
version = "2.0.0"
name = "Research Hand"
description = "Multi-agent research"
category = "content"
tools = []

[agents.planner]
coordinator = true
invoke_hint = "Use planner for task decomposition"
name = "planner-agent"
description = "Plans research tasks"
model = "default"
system_prompt = "You plan research."

[agents.analyst]
name = "analyst-agent"
description = "Analyzes data"
provider = "groq"
model = "llama-3.3-70b-versatile"
system_prompt = "You analyze data."

[dashboard]
metrics = []
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert_eq!(def.id, "research");
        assert_eq!(def.version, "2.0.0");
        assert!(def.is_multi_agent());
        assert_eq!(def.agents.len(), 2);

        let (coord_role, coord) = def.coordinator().unwrap();
        assert_eq!(coord_role, "planner");
        assert!(coord.coordinator);
        assert_eq!(
            coord.invoke_hint.as_deref(),
            Some("Use planner for task decomposition")
        );
        assert_eq!(coord.manifest.name, "planner-agent");

        let analyst = &def.agents["analyst"];
        assert!(!analyst.coordinator);
        assert_eq!(analyst.manifest.name, "analyst-agent");
        assert_eq!(analyst.manifest.model.provider, "groq");
        assert_eq!(analyst.manifest.model.model, "llama-3.3-70b-versatile");
    }

    #[test]
    fn multi_agent_nested_model_format() {
        let toml_str = r#"
id = "research"
name = "Research Hand"
description = "Multi-agent research"
category = "content"
tools = []

[agents.planner]
coordinator = true
name = "planner-agent"
description = "Plans research tasks"

[agents.planner.model]
provider = "anthropic"
model = "some-anthropic-model"
max_tokens = 8192
temperature = 0.5
system_prompt = "You plan research."

[agents.analyst]
name = "analyst-agent"
description = "Analyzes data"

[agents.analyst.model]
provider = "groq"
model = "llama-3.3-70b-versatile"
max_tokens = 4096
temperature = 0.3
system_prompt = "You analyze data."

[dashboard]
metrics = []
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert_eq!(def.agents.len(), 2);

        let planner = &def.agents["planner"];
        assert!(planner.coordinator);
        assert_eq!(planner.manifest.model.provider, "anthropic");
        assert_eq!(planner.manifest.model.max_tokens, Some(8192));

        let analyst = &def.agents["analyst"];
        assert_eq!(analyst.manifest.model.provider, "groq");
        assert_eq!(analyst.manifest.model.temperature, Some(0.3));
    }

    #[test]
    fn hand_version_defaults_to_zero() {
        let toml_str = r#"
id = "test"
name = "Test Hand"
description = "A test"
category = "content"
tools = []

[agent]
name = "test-hand"
description = "Test"
system_prompt = "Test."

[dashboard]
metrics = []
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert_eq!(def.version, "0.0.0");
    }

    #[test]
    fn api_key_requirement_with_steps() {
        let toml_str = r#"
id = "test"
name = "Test Hand"
description = "A test"
category = "communication"
tools = []

[[requires]]
key = "API_TOKEN"
label = "API Token"
requirement_type = "api_key"
check_value = "API_TOKEN"
description = "A token from the service."

[requires.install]
signup_url = "https://example.com/signup"
docs_url = "https://example.com/docs"
env_example = "API_TOKEN=your_token_here"
estimated_time = "5-10 min"
steps = [
    "Go to example.com and sign up",
    "Navigate to API settings",
    "Generate a new token",
    "Set it as an environment variable",
]

[agent]
name = "test-hand"
description = "Test"
system_prompt = "Test."

[dashboard]
metrics = []
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert_eq!(def.requires.len(), 1);
        let req = &def.requires[0];
        let install = req.install.as_ref().unwrap();
        assert_eq!(
            install.signup_url.as_deref(),
            Some("https://example.com/signup")
        );
        assert_eq!(
            install.docs_url.as_deref(),
            Some("https://example.com/docs")
        );
        assert_eq!(
            install.env_example.as_deref(),
            Some("API_TOKEN=your_token_here")
        );
        assert_eq!(install.estimated_time.as_deref(), Some("5-10 min"));
        assert_eq!(install.steps.len(), 4);
        assert_eq!(install.steps[0], "Go to example.com and sign up");
        assert!(install.macos.is_none());
        assert!(install.windows.is_none());
    }

    #[test]
    fn hand_i18n_parsing() {
        let toml_str = r#"
id = "i18n-test"
name = "Lead Generator"
description = "Autonomous lead generation"
category = "content"
tools = []

[[settings]]
key = "target_industry"
label = "Target Industry"
description = "Industry to focus on"
setting_type = "select"
default = "tech"

[[settings.options]]
value = "tech"
label = "Technology"

[i18n.zh]
name = "线索生成"
description = "自主线索生成"

[i18n.zh.agents.main]
name = "主协调器"
description = "协调各个子智能体完成任务"

[i18n.zh.settings.target_industry]
label = "目标行业"
description = "聚焦的行业领域"

[agent]
name = "lead-agent"
description = "Lead generation agent"
system_prompt = "You generate leads."

[dashboard]
metrics = []
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert!(def.i18n.contains_key("zh"));
        assert_eq!(def.i18n["zh"].name, Some("线索生成".to_string()));
        assert_eq!(def.i18n["zh"].description, Some("自主线索生成".to_string()));
        assert_eq!(
            def.i18n["zh"].agents["main"].name,
            Some("主协调器".to_string())
        );
        assert_eq!(
            def.i18n["zh"].settings["target_industry"].label,
            Some("目标行业".to_string())
        );
    }

    #[test]
    fn hand_setting_i18n_defaults() {
        let si = HandSettingI18n::default();
        assert!(si.label.is_none());
        assert!(si.description.is_none());

        let ai = HandAgentI18n::default();
        assert!(ai.name.is_none());
        assert!(ai.description.is_none());

        let hi = HandI18n::default();
        assert!(hi.name.is_none());
        assert!(hi.agents.is_empty());
        assert!(hi.settings.is_empty());
    }

    #[test]
    fn hand_instance_agent_id_backward_compat() {
        let mut instance = HandInstance::new("clip", HashMap::new(), BTreeMap::new(), None);
        // Brak agent_ids → agent_id() zwraca None
        assert!(instance.agent_id().is_none());

        let agent_id = AgentId::new();
        instance.agent_ids.insert("main".to_string(), agent_id);
        // Teraz agent_id() powinno zwrócić tego agenta
        assert_eq!(instance.agent_id(), Some(agent_id));
    }

    #[test]
    fn hand_metric_default_format() {
        let toml_str = r#"
id = "metric-test"
name = "Metric Test"
description = "Test"
category = "data"
tools = []

[[dashboard.metrics]]
label = "Items processed"
memory_key = "items_count"

[agent]
name = "test-agent"
description = "Test"
system_prompt = "Test."
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert_eq!(def.dashboard.metrics.len(), 1);
        assert_eq!(def.dashboard.metrics[0].format, MetricFormat::Number);
        assert_eq!(def.dashboard.metrics[0].label, "Items processed");
        assert_eq!(def.dashboard.metrics[0].memory_key, "items_count");
    }

    #[test]
    fn hand_metadata_parsing() {
        let toml_str = r#"
id = "meta-test"
name = "Meta Test"
description = "Test"
category = "productivity"
tools = []

[metadata]
frequency = "periodic"
token_consumption = "medium"
default_active = true
activation_warning = "This hand uses paid API calls"

[agent]
name = "test-agent"
description = "Test"
system_prompt = "Test."

[dashboard]
metrics = []
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        let meta = def.metadata.as_ref().expect("metadata should be present");
        assert_eq!(meta.frequency, HandFrequency::Periodic);
        assert_eq!(meta.token_consumption, TokenConsumption::Medium);
        assert!(meta.default_active);
        assert_eq!(meta.activation_warning, "This hand uses paid API calls");
    }

    /// `reactive` is the `ScheduleMode` spelling of the catalog's `on-demand`, and #6595 records an operator reaching for it while trying to stop unwanted ticks.
    /// It used to be a TOML parse error, so the whole hand failed to load over a synonym.
    /// The alias only fixes the parse: `frequency` is catalog-display metadata and does not control scheduling either way.
    #[test]
    fn hand_frequency_accepts_reactive_as_an_alias_for_on_demand() {
        let toml_str = r#"
id = "reactive-alias-test"
name = "Reactive Alias Test"
description = "Test"
category = "productivity"
tools = []

[metadata]
frequency = "reactive"

[agent]
name = "test-agent"
description = "Test"
system_prompt = "Test."
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert_eq!(
            def.metadata
                .as_ref()
                .expect("metadata should be present")
                .frequency,
            HandFrequency::OnDemand,
            "`reactive` must resolve to the same catalog variant as `on-demand` \
             rather than failing the parse"
        );
    }

    #[test]
    fn hand_routing_aliases() {
        let toml_str = r#"
id = "routing-test"
name = "Routing Test"
description = "Test"
category = "content"
tools = []

[routing]
aliases = ["video editor", "clip maker"]
weak_aliases = ["cut video", "trim"]

[agent]
name = "test-agent"
description = "Test"
system_prompt = "Test."

[dashboard]
metrics = []
"#;
        let def: HandDefinition = toml::from_str(toml_str).unwrap();
        assert_eq!(def.routing.aliases, vec!["video editor", "clip maker"]);
        assert_eq!(def.routing.weak_aliases, vec!["cut video", "trim"]);
    }

    #[test]
    fn activate_hand_request_deserialization() {
        // With config
        let req: ActivateHandRequest =
            serde_json::from_str(r#"{"config": {"key": "value"}}"#).unwrap();
        assert_eq!(req.config.len(), 1);
        assert_eq!(req.config["key"], serde_json::json!("value"));

        // Without config
        let req: ActivateHandRequest = serde_json::from_str(r#"{}"#).unwrap();
        assert!(req.config.is_empty());
    }

    #[test]
    fn base_template_reuse() {
        // Set up a temporary agents registry directory with a template.
        let tmp = tempfile::tempdir().unwrap();
        let agents_dir = tmp.path().join("agents");
        let template_dir = agents_dir.join("my-writer");
        std::fs::create_dir_all(&template_dir).unwrap();
        std::fs::write(
            template_dir.join("agent.toml"),
            r#"
name = "writer-base"
description = "A base writer agent"
module = "builtin:chat"

[model]
provider = "anthropic"
model = "some-anthropic-model"
max_tokens = 4096
temperature = 0.7
system_prompt = "You are a writer."
"#,
        )
        .unwrap();

        let hand_toml = r#"
id = "content-hand"
name = "Content Hand"
description = "Creates content using a writer template"
category = "content"
tools = []

[agents.writer]
coordinator = true
base = "my-writer"
# Override just the system prompt — everything else comes from the base.

[agents.writer.model]
system_prompt = "You are a blog post writer."

[dashboard]
metrics = []
"#;

        let def = parse_hand_definition(hand_toml, Some(agents_dir.as_path())).unwrap();
        assert_eq!(def.id, "content-hand");
        assert_eq!(def.agents.len(), 1);

        let writer = &def.agents["writer"];
        assert!(writer.coordinator);
        assert_eq!(writer.base.as_deref(), Some("my-writer"));
        // Name comes from the base template.
        assert_eq!(writer.manifest.name, "writer-base");
        // Provider and model come from base.
        assert_eq!(writer.manifest.model.provider, "anthropic");
        assert_eq!(writer.manifest.model.model, "some-anthropic-model");
        assert_eq!(writer.manifest.model.max_tokens, Some(4096));
        // System prompt is overridden by the hand.
        assert_eq!(
            writer.manifest.model.system_prompt,
            "You are a blog post writer."
        );
    }

    #[test]
    fn base_template_with_scalar_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let agents_dir = tmp.path().join("agents");
        let template_dir = agents_dir.join("generic-chat");
        std::fs::create_dir_all(&template_dir).unwrap();
        std::fs::write(
            template_dir.join("agent.toml"),
            r#"
name = "generic-chat"
description = "Generic chat agent"

[model]
provider = "anthropic"
model = "some-anthropic-model"
max_tokens = 4096
temperature = 0.7
system_prompt = "You are a helpful assistant."
"#,
        )
        .unwrap();

        let hand_toml = r#"
id = "custom-hand"
name = "Custom Hand"
description = "A hand that overrides scalar fields"
category = "development"
tools = []

[agents.main]
coordinator = true
base = "generic-chat"
name = "custom-agent"
description = "Overridden description"

[agents.main.model]
provider = "groq"
model = "llama-3.3-70b-versatile"
temperature = 0.3

[dashboard]
metrics = []
"#;

        let def = parse_hand_definition(hand_toml, Some(agents_dir.as_path())).unwrap();
        let agent = &def.agents["main"];
        assert_eq!(agent.base.as_deref(), Some("generic-chat"));
        // Overridden fields.
        assert_eq!(agent.manifest.name, "custom-agent");
        assert_eq!(agent.manifest.description, "Overridden description");
        assert_eq!(agent.manifest.model.provider, "groq");
        assert_eq!(agent.manifest.model.model, "llama-3.3-70b-versatile");
        assert_eq!(agent.manifest.model.temperature, Some(0.3));
        // Preserved from base (not overridden).
        assert_eq!(agent.manifest.model.max_tokens, Some(4096));
        assert_eq!(
            agent.manifest.model.system_prompt,
            "You are a helpful assistant."
        );
    }

    #[test]
    fn base_template_missing_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let agents_dir = tmp.path().join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();

        let hand_toml = r#"
id = "broken-hand"
name = "Broken Hand"
description = "References a non-existent template"
category = "content"
tools = []

[agents.main]
coordinator = true
base = "does-not-exist"

[dashboard]
metrics = []
"#;

        let result = parse_hand_definition(hand_toml, Some(agents_dir.as_path()));
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.contains("does-not-exist"),
            "Error should mention the missing template name: {err}"
        );
    }

    #[test]
    fn base_template_name_uses_safe_component_allowlist() {
        let invalid_names = ["", ".", "-prefixed", "C:", "control\0byte"];

        for name in invalid_names {
            let value = toml::Value::Table(
                [("base".to_string(), toml::Value::String(name.to_string()))]
                    .into_iter()
                    .collect(),
            );
            let error = parse_multi_agent_entry(
                "main",
                &value,
                Some(std::path::Path::new("unused-agents-dir")),
            )
            .expect_err("unsafe base template name must be rejected before filesystem access");

            assert!(
                error.contains("invalid base template name"),
                "{name:?}: {error}"
            );
        }
    }

    #[test]
    fn base_template_without_agents_dir_errors() {
        let hand_toml = r#"
id = "no-dir-hand"
name = "No Dir Hand"
description = "Uses base without agents_dir"
category = "content"
tools = []

[agents.main]
coordinator = true
base = "some-template"

[dashboard]
metrics = []
"#;

        // Without agents_dir, base resolution should fail.
        let result = parse_hand_definition(hand_toml, None);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.contains("agents registry directory"),
            "Error should mention missing agents dir: {err}"
        );
    }

    #[test]
    fn no_base_backward_compatible() {
        // Agents without `base` should parse identically to before.
        let hand_toml = r#"
id = "plain-hand"
name = "Plain Hand"
description = "No base used"
category = "content"
tools = []

[agents.worker]
coordinator = true
name = "worker-agent"
description = "Just a worker"
system_prompt = "You work."

[dashboard]
metrics = []
"#;
        // Should succeed even without agents_dir.
        let def = parse_hand_definition(hand_toml, None).unwrap();
        assert_eq!(def.agents.len(), 1);
        let worker = &def.agents["worker"];
        assert!(worker.base.is_none());
        assert_eq!(worker.manifest.name, "worker-agent");
    }

    #[test]
    fn deep_merge_preserves_base_fields_and_overrides_hand_fields() {
        use toml::Value;

        let mut base = toml::from_str::<Value>(
            r#"
            name = "base-agent"
            description = "Base description"
            [model]
            provider = "anthropic"
            model = "claude"
            max_tokens = 4096
            system_prompt = "Base prompt"
            api_key_env = "BASE_KEY"
            [capabilities]
            network = ["api.example.com"]
            shell = ["cargo *"]
            tools = ["file_read"]
            "#,
        )
        .unwrap();

        let overlay = toml::from_str::<Value>(
            r#"
            name = "hand-agent"
            [model]
            max_tokens = 8192
            system_prompt = "Hand prompt"
            [capabilities]
            shell = ["npm *", "git *"]
            "#,
        )
        .unwrap();

        super::deep_merge_toml(&mut base, &overlay);

        let table = base.as_table().unwrap();
        // Hand overrides
        assert_eq!(table["name"].as_str().unwrap(), "hand-agent");
        let model = table["model"].as_table().unwrap();
        assert_eq!(model["max_tokens"].as_integer().unwrap(), 8192);
        assert_eq!(model["system_prompt"].as_str().unwrap(), "Hand prompt");
        // Base preserved (not in hand overlay)
        assert_eq!(table["description"].as_str().unwrap(), "Base description");
        assert_eq!(model["provider"].as_str().unwrap(), "anthropic");
        assert_eq!(model["model"].as_str().unwrap(), "claude");
        assert_eq!(model["api_key_env"].as_str().unwrap(), "BASE_KEY");
        // Capabilities: shell replaced by hand, network preserved from base
        let caps = table["capabilities"].as_table().unwrap();
        let shell: Vec<&str> = caps["shell"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(shell, vec!["npm *", "git *"]); // hand wins
        let network: Vec<&str> = caps["network"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(network, vec!["api.example.com"]); // base preserved
    }

    #[test]
    fn base_template_name_override() {
        // When hand sets name, it should override the base template's name
        let agents_dir = tempfile::tempdir().unwrap();
        let template_dir = agents_dir.path().join("my-template");
        std::fs::create_dir_all(&template_dir).unwrap();
        std::fs::write(
            template_dir.join("agent.toml"),
            r#"
name = "template-name"
description = "Template desc"
module = "builtin:chat"

[model]
provider = "default"
model = "default"
system_prompt = "Template prompt"
"#,
        )
        .unwrap();

        let hand_toml = r#"
id = "name-test"
name = "Name Test"
description = "Test name override"
category = "content"
tools = []

[agents.main]
coordinator = true
base = "my-template"
name = "custom-name"
description = "Custom description"

[agents.main.model]
system_prompt = "Custom prompt"

[dashboard]
metrics = []
"#;
        let def = parse_hand_definition(hand_toml, Some(agents_dir.path())).unwrap();
        let agent = &def.agents["main"];
        assert_eq!(agent.manifest.name, "custom-name");
        assert_eq!(agent.manifest.description, "Custom description");
        assert_eq!(agent.manifest.model.system_prompt, "Custom prompt");
        assert_eq!(agent.manifest.module, "builtin:chat"); // from base
    }
}
