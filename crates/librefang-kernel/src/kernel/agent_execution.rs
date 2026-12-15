//! Cluster pulled out of mod.rs in #4713 phase 3d.
//!
//! Hosts the per-turn execution dispatch surface: `execute_wasm_agent`,
//! `execute_python_agent`, and the giant `execute_llm_agent` core that
//! resolves model routing, builds prompt context, runs the agent loop,
//! and posts metering / session updates. Plus two small helpers used by
//! `execute_llm_agent`: `should_reuse_cached_route` and
//! `is_brief_acknowledgement`.
//!
//! Sibling submodule of `kernel::mod`, so it retains access to
//! `LibreFangKernel`'s private fields and inherent methods without any
//! visibility surgery.

use super::*;
use crate::kernel::llm_drivers::resolve_effective_fallbacks;
use crate::kernel::prompt_context::{attach_current_time_msg, current_time_precise_for_prompt};
use crate::registry::clear_stale_provider_overrides;
use crate::MeteringSubsystemApi;
use librefang_skills::SkillError;

/// The agent a call's cost rolls up to (#7714).
///
/// A worker spawned by another agent spends on its spawner's behalf, so the
/// spawner needs that cost on its own budget line rather than scattered
/// across throwaway children it cannot enumerate. A top-level agent has no
/// parent and bills to itself, which is the pre-#7714 behaviour for every
/// agent.
///
/// This deliberately does **not** touch the quota subject. `UsageRecord::agent_id`
/// stays the executing agent at every write site, so the pre-call
/// `check_quota(agent_id, &entry.manifest.resources)` and the post-call
/// `check_all_and_record(&record, &manifest.resources, ..)` keep asking about
/// the same agent against that same agent's ceiling. Re-pointing `agent_id`
/// at the parent instead would have made the pre-call check read the child's
/// spend and the post-call check read the parent's, both compared against the
/// child's limits — attribution and enforcement have to stay independent
/// dimensions.
pub(crate) fn billed_agent_for(entry: &AgentEntry) -> AgentId {
    entry.parent.unwrap_or(entry.id)
}

/// Detect + strip the cron `[SILENT]` marker at the start of a message.
///
/// Returns `(message_for_llm, is_silent)`.
/// - `is_silent` is true only when `is_internal_cron` AND the marker is
///   the first non-whitespace token. The prefix anchor stops cron
///   prompt templates that interpolate runtime data (channel content,
///   tool output, user-supplied variables) from accidentally
///   suppressing the run because the interpolated payload happened to
///   contain a literal `[SILENT]` substring.
/// - When `is_silent` is true the returned `message_for_llm` has the
///   single leading `[SILENT]` token removed and is re-trimmed. If
///   stripping would leave the message empty the unstripped (but
///   trimmed) message is returned so the LLM still receives a
///   non-empty turn.
/// - When `is_silent` is false the returned `message_for_llm` is just
///   `message.trim()`.
///
/// Audit: silent-marker-substring-match.
pub(crate) fn strip_silent_cron_marker(message: &str, is_internal_cron: bool) -> (String, bool) {
    let is_silent = is_internal_cron && message.trim_start().starts_with("[SILENT]");
    if !is_silent {
        return (message.trim().to_string(), false);
    }
    let stripped = message
        .trim_start()
        .strip_prefix("[SILENT]")
        .unwrap_or(message)
        .trim()
        .to_string();
    if stripped.is_empty() {
        (message.trim().to_string(), true)
    } else {
        (stripped, true)
    }
}

/// Which of the mutually exclusive model-selection paths a turn takes.
///
/// LibreFang has two routers that both rewrite `manifest.model`, so exactly
/// one may run per turn. This enum names the outcome so the precedence rule
/// is a testable value rather than the shape of an if/else chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelSelectionPath {
    /// Stable mode. `pinned_model` is applied when set, and **no** router runs
    /// either way — Stable exists precisely to freeze model choice, so a
    /// router silently overriding it would defeat the mode.
    Stable,
    /// The profile router (`[model_router]` plus `mode = "flexible"`).
    Profile,
    /// The tier router (`[routing]` / `[default_routing]`).
    Tier,
    /// Neither router applies; the agent keeps the model in its own manifest.
    ManifestModel,
}

/// Resolve the model-selection path, in precedence order.
///
/// Precedence, highest first:
///
/// 1. **Stable mode** — an operator who pinned the deployment outranks both
///    routers.
/// 2. **Profile router** — opt-in per agent via `mode = "flexible"`, so an
///    agent that asked for it has made the more specific choice than a
///    kernel-wide `[default_routing]` block.
/// 3. **Tier router** — the pre-existing `simple` / `medium` / `complex`
///    router, which applies to any agent with a `[routing]` block or when
///    `[default_routing]` is set kernel-wide.
/// 4. **Manifest model** — nothing applies.
///
/// The two routers are complementary rather than redundant: the tier router
/// scores the assembled `CompletionRequest` (token count, tool count, code
/// markers, conversation depth) and maps it onto three fixed model slots,
/// while the profile router matches the task's *tags* against named profiles
/// that also carry a cost tier and a complexity ceiling. The tier router asks
/// "how hard is this?"; the profile router also asks "what kind of work is
/// this, and what may this agent afford?".
pub(crate) fn model_selection_path(
    is_stable: bool,
    profile_router_applies: bool,
    tier_router_applies: bool,
) -> ModelSelectionPath {
    if is_stable {
        ModelSelectionPath::Stable
    } else if profile_router_applies {
        ModelSelectionPath::Profile
    } else if tier_router_applies {
        ModelSelectionPath::Tier
    } else {
        ModelSelectionPath::ManifestModel
    }
}

/// Apply a routed [`librefang_types::model_profile::ModelProfile`] onto an
/// agent's [`librefang_types::agent::ModelConfig`] (#7781 review).
///
/// Extracted out of the inline `ModelSelectionPath::Profile` branch so the
/// endpoint-switch contract has a unit test that does not require booting a
/// kernel or making an LLM call.
pub(crate) fn apply_routed_profile(
    model: &mut librefang_types::agent::ModelConfig,
    profile: librefang_types::model_profile::ModelProfile,
) {
    let provider_changed = model.provider != profile.provider;
    // Computed before either field is overwritten below. A profile can name
    // the exact provider/model the agent already has (matched through
    // `default_profile`, or a tag hit that happens to land on the current
    // model) — in that case the endpoint did not change, and clearing the
    // limits would wipe a manually-set context_window/max_output_tokens for
    // no reason (#7781 review).
    let model_changed = provider_changed || model.model != profile.model;

    // #7781 review: a provider change must also drop the per-agent
    // api_key_env / base_url overrides — they described the previous
    // provider's endpoint and would send the routed request to the
    // wrong place with the wrong credentials. The dashboard's model picker
    // now goes through the same helper (`AgentRegistry::switch_model_provider`,
    // called by `set_agent_model`) rather than restating the field list.
    if provider_changed {
        clear_stale_provider_overrides(model);
    }
    model.provider = profile.provider;
    model.model = profile.model;
    // `context_window` / `max_output_tokens` are limits that describe what
    // the *endpoint* can do, not preferences of the agent (`ModelConfig`'s
    // doc, librefang-types/src/agent.rs). Only touch them when the endpoint
    // actually changed, or when the profile carries its own value to
    // replace the old one with — a profile silent on a limit for an
    // endpoint that did not change must leave the agent's own override in
    // place, not fall back to "no limit" (#7781 review).
    if model_changed || profile.context_window.is_some() {
        model.context_window = profile.context_window;
    }
    if model_changed || profile.max_output_tokens.is_some() {
        model.max_output_tokens = profile.max_output_tokens;
    }
}

/// Apply a tier-routed model id onto an agent's `ModelConfig` (#7781
/// review).
///
/// Unlike [`apply_routed_profile`], the tier router only ever produces a
/// model id string — there is no `ModelProfile` carrying a replacement
/// provider, credential, or limit, so a provider change has nothing to
/// substitute and clearing the stale overrides is the whole fix.
fn apply_tier_routed_model(
    model: &mut librefang_types::agent::ModelConfig,
    routed_model: &str,
    new_provider: Option<&str>,
) {
    model.model = routed_model.to_string();
    if let Some(new_provider) = new_provider {
        if new_provider != model.provider {
            clear_stale_provider_overrides(model);
            model.provider = new_provider.to_string();
        }
    }
}

/// Resolve a routed profile's model id against the catalog, in place.
///
/// Returns `true` when routing must be declined (extracted out of
/// `route_to_profile` for a unit test that does not need a live kernel or
/// on-disk catalog, #7781 review):
///
/// - `false` (proceed) — the id resolved to a catalog alias (mutates
///   `profile.model` to the resolved id), OR the catalog already lists this
///   exact model for this provider, OR the provider is local (accepts any
///   model string), OR the provider is not declared at all — no
///   `providers/*.toml` for it exists, so nothing here has ever described
///   it and the id cannot be judged either way.
/// - `true` (decline) — the provider is remote and declared (an operator or
///   the registry sync described it, whether or not its model list has
///   synced yet), but this id matches none of its models. Posting an
///   unresolved alias like the literal string `"sonnet"` to such a
///   provider would 404 on every routed turn, and the credential gate
///   below cannot see that failure coming — including the unsynced-catalog
///   case (fresh offline install, no registry volume), which is exactly
///   the deployment the shipped builtin profiles need this gate to help
///   most (#7781 review): declared-but-empty is not the same as
///   never-declared, and only the latter is unjudgeable.
fn model_resolution_declines_routing(
    model_catalog: &librefang_runtime::model_catalog::ModelCatalog,
    profile: &mut librefang_types::model_profile::ModelProfile,
) -> bool {
    if let Some(resolved) = model_catalog.resolve_alias(&profile.model) {
        profile.model = resolved.to_string();
        return false;
    }
    // Provider-aware: `find_model` alone matches on id/alias across every
    // provider, so a profile pairing `provider = "openai"` with an
    // Anthropic id would resolve and then get posted to the wrong provider
    // (#7781 review). `find_model_for_manifest` tries the provider-scoped
    // lookups first, but — documented on the method itself — still falls
    // back to the same provider-blind `find_model` as its last resort, for
    // callers that depend on that legacy leniency. This gate does not want
    // that fallback: a hit is only a match here when it actually landed on
    // this provider's own catalog entry.
    if model_catalog
        .find_model_for_manifest(&profile.provider, &profile.model)
        .is_some_and(|entry| entry.provider.eq_ignore_ascii_case(&profile.provider))
    {
        return false;
    }
    let is_local = librefang_runtime::provider_health::is_local_provider(&profile.provider);
    let provider_declared = model_catalog.get_provider(&profile.provider).is_some();
    !is_local && provider_declared
}

impl LibreFangKernel {
    // -----------------------------------------------------------------------
    // Module dispatch: WASM / Python / LLM
    // -----------------------------------------------------------------------

    /// Execute a WASM module agent.
    ///
    /// Loads the `.wasm` or `.wat` file, maps manifest capabilities into
    /// `SandboxConfig`, and runs through the `WasmSandbox` engine.
    pub(crate) async fn execute_wasm_agent(
        &self,
        entry: &AgentEntry,
        message: &str,
        kernel_handle: Arc<dyn KernelHandle>,
    ) -> KernelResult<AgentLoopResult> {
        let module_path = entry.manifest.module.strip_prefix("wasm:").unwrap_or("");
        let wasm_path = self.resolve_module_path(module_path);

        info!(agent = %entry.name, path = %wasm_path.display(), "Executing WASM agent");

        let wasm_bytes = tokio::fs::read(&wasm_path).await.map_err(|e| {
            KernelError::LibreFang(LibreFangError::Internal(format!(
                "Failed to read WASM module '{}': {e}",
                wasm_path.display()
            )))
        })?;

        // Map manifest capabilities to sandbox capabilities
        let caps = manifest_to_capabilities(&entry.manifest);
        let sandbox_config = SandboxConfig {
            fuel_limit: entry.manifest.resources.max_cpu_time_ms * 100_000,
            max_memory_bytes: entry.manifest.resources.max_memory_bytes as usize,
            capabilities: caps,
            timeout_secs: Some(30),
        };

        let input = serde_json::json!({
            "message": message,
            "agent_id": entry.id.to_string(),
            "agent_name": entry.name,
        });

        let result = self
            .wasm_sandbox
            .execute(
                &wasm_bytes,
                input,
                sandbox_config,
                Some(kernel_handle),
                &entry.id.to_string(),
            )
            .await
            // #3711 (2-of-21): propagate the typed `SandboxError` instead
            // of collapsing it to `LibreFangError::Internal(String)`.
            // Display output ("WASM execution failed: …") is preserved
            // byte-for-byte by the format on `KernelError::WasmSandbox`,
            // so existing log/UI strings remain identical while upstream
            // callers gain the ability to match on typed variants
            // (e.g., `FuelExhausted` → CPU-budget quota error).
            .map_err(KernelError::from)?;

        // Extract response text from WASM output JSON
        let response = result
            .output
            .get("response")
            .and_then(|v| v.as_str())
            .or_else(|| result.output.get("text").and_then(|v| v.as_str()))
            .or_else(|| result.output.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| serde_json::to_string(&result.output).unwrap_or_default());

        info!(
            agent = %entry.name,
            fuel_consumed = result.fuel_consumed,
            "WASM agent execution complete"
        );

        Ok(AgentLoopResult {
            queued: None,
            hit_iteration_cap: false,
            truncated_by_continuation: false,
            response,
            total_usage: librefang_types::message::TokenUsage {
                input_tokens: 0,
                output_tokens: 0,
                ..Default::default()
            },
            iterations: 1,
            cost_usd: None,
            silent: false,
            directives: Default::default(),
            decision_traces: Vec::new(),
            memories_saved: Vec::new(),
            memories_used: Vec::new(),
            memory_conflicts: Vec::new(),
            provider_not_configured: false,
            experiment_context: None,
            latency_ms: 0,
            // WASM agents don't mutate the session; N/A.
            new_messages_start: 0,
            skill_evolution_suggested: false,
            owner_notice: None,
            actual_provider: None,
            actual_model: None,
        })
    }

    /// Execute a Python script agent.
    ///
    /// Delegates to `python_runtime::run_python_agent()` via subprocess.
    pub(crate) async fn execute_python_agent(
        &self,
        entry: &AgentEntry,
        agent_id: AgentId,
        message: &str,
    ) -> KernelResult<AgentLoopResult> {
        let script_path = entry.manifest.module.strip_prefix("python:").unwrap_or("");
        let resolved_path = self.resolve_module_path(script_path);

        info!(agent = %entry.name, path = %resolved_path.display(), "Executing Python agent");

        let config = PythonConfig {
            timeout_secs: (entry.manifest.resources.max_cpu_time_ms / 1000).max(30),
            working_dir: Some(
                resolved_path
                    .parent()
                    .unwrap_or(Path::new("."))
                    .to_string_lossy()
                    .to_string(),
            ),
            ..PythonConfig::default()
        };

        let context = serde_json::json!({
            "agent_name": entry.name,
            "system_prompt": entry.manifest.model.system_prompt,
        });

        let result = python_runtime::run_python_agent(
            &resolved_path.to_string_lossy(),
            &agent_id.to_string(),
            message,
            &context,
            &config,
        )
        .await
        // #3711 (4-of-21): propagate the typed `PythonError` instead of
        // collapsing it to `LibreFangError::Internal(String)`. Display
        // output ("Python execution failed: …") is preserved byte-for-byte
        // by the format on `KernelError::Python`, so existing log/UI
        // strings remain identical while upstream callers gain the ability
        // to match on typed variants (e.g., `Timeout` → 408, `ScriptError`
        // → 422).
        .map_err(KernelError::from)?;

        info!(agent = %entry.name, "Python agent execution complete");

        Ok(AgentLoopResult {
            queued: None,
            hit_iteration_cap: false,
            truncated_by_continuation: false,
            response: result.response,
            total_usage: librefang_types::message::TokenUsage {
                input_tokens: 0,
                output_tokens: 0,
                ..Default::default()
            },
            cost_usd: None,
            iterations: 1,
            silent: false,
            directives: Default::default(),
            decision_traces: Vec::new(),
            memories_saved: Vec::new(),
            memories_used: Vec::new(),
            memory_conflicts: Vec::new(),
            provider_not_configured: false,
            experiment_context: None,
            latency_ms: 0,
            // Python agents don't mutate the session; N/A.
            new_messages_start: 0,
            skill_evolution_suggested: false,
            owner_notice: None,
            actual_provider: None,
            actual_model: None,
        })
    }

    pub(crate) fn should_reuse_cached_route(message: &str) -> bool {
        Self::should_skip_intent_classification(message) && !Self::is_brief_acknowledgement(message)
    }

    fn is_brief_acknowledgement(message: &str) -> bool {
        let trimmed = message.trim();
        let lower = trimmed.to_ascii_lowercase();
        matches!(
            lower.as_str(),
            "ok" | "okay"
                | "thanks"
                | "thank you"
                | "thx"
                | "cool"
                | "great"
                | "nice"
                | "got it"
                | "sounds good"
        ) || matches!(
            trimmed,
            "好的" | "谢谢" | "谢了" | "收到" | "了解" | "行" | "好" | "多谢"
        )
    }

    /// Pre-dispatch per-provider budget gate (#5980, restoring #4807's
    /// intended design).
    ///
    /// Evaluates the operator-set `[budget.providers.<id>]` cap for
    /// `provider` against the rolling-window usage *before* the LLM call is
    /// dispatched. The primary effect is a side effect: when the cap is
    /// breached, `MeteringEngine::check_provider_budget` flags the provider
    /// as `BudgetExceeded` in the shared `ProviderExhaustionStore`. A
    /// multi-provider agent's `FallbackDriver` (built store-aware in
    /// `resolve_driver`) then `record_skip`s that slot on dispatch and fails
    /// over to the next provider, so the rolling counter cannot run multiples
    /// past the cap.
    ///
    /// Returns `true` when the provider is now over its cap (flagged
    /// exhausted), `false` otherwise. The caller uses this to hard-return
    /// `QuotaExceeded` for the single-provider case (#5980): an agent with no
    /// viable fallback chain has nowhere to skip to, so the store flag alone
    /// is a no-op and the call would otherwise dispatch past the cap anyway.
    /// When a fallback chain exists the caller must NOT hard-return — it
    /// relies on the store-aware `FallbackDriver` to skip the exhausted slot,
    /// preserving the #4807 philosophy.
    ///
    /// A zero cap is "unlimited" and short-circuits inside
    /// `check_provider_budget`, so this is a cheap `false`-returning no-op for
    /// the common unconfigured case.
    pub(crate) fn flag_provider_budget_if_exhausted(&self, provider: &str) -> bool {
        if provider.is_empty() {
            return false;
        }
        let budget = self.current_budget();
        let Some(provider_budget) = budget.providers.get(provider) else {
            return false;
        };
        // Flags the shared `ProviderExhaustionStore` as a side effect when the
        // cap is already crossed (the multi-provider path consumes this).
        // `Err(QuotaExceeded)` ⇒ over cap ⇒ `true`; `Ok(())` ⇒ within cap.
        matches!(
            self.metering
                .engine
                .check_provider_budget(provider, provider_budget),
            Err(LibreFangError::QuotaExceeded(_))
        )
    }

    /// Decide whether a budget-exhausted provider must hard-block the call.
    ///
    /// Pure helper factored out for unit-testing the call-site decision
    /// (#5980). A provider that is over its per-provider cap blocks the
    /// dispatch only when the agent has no viable fallback chain — i.e. the
    /// effective fallback list is empty (single-provider agent). When
    /// fallbacks exist the store-aware `FallbackDriver` skips the exhausted
    /// slot instead, so we do not hard-return.
    pub(crate) fn provider_exhausted_blocks_call(
        &self,
        exhausted: bool,
        manifest: &librefang_types::agent::AgentManifest,
        cfg: &librefang_types::config::KernelConfig,
    ) -> bool {
        exhausted
            && resolve_effective_fallbacks(&manifest.fallback_models, &cfg.fallback_providers)
                .is_empty()
    }

    /// Choose the model for one turn: the Stable-mode `pinned_model`, a `[model_router]` profile, or tier routing on the agent's `routing` / `[default_routing]`.
    ///
    /// Shared by `execute_llm_agent` and the streaming dispatch path so both run the same selection; the streaming path once skipped it entirely, so every dashboard chat and channel message ran on the manifest's base model.
    pub(crate) fn apply_model_selection(
        &self,
        manifest: &mut librefang_types::agent::AgentManifest,
        message: &str,
        tools: &[librefang_types::tool::ToolDefinition],
        cfg: &librefang_types::config::KernelConfig,
    ) {
        let is_stable = cfg.mode == librefang_types::config::KernelMode::Stable;

        // Resolve both routers' candidates before choosing between them, so the precedence decision is a single explicit call rather than the shape of an if/else chain.
        // Neither resolution makes an LLM call: the profile router scores heuristically against a cached catalog, and the tier config is a plain struct clone.
        let routed_profile = if is_stable {
            None
        } else {
            self.route_to_profile(manifest, message, cfg)
        };
        // Cloned rather than borrowed because the branches below mutate
        // `manifest`, which `manifest.routing.as_ref()` would keep borrowed.
        let tier_routing_config = if is_stable {
            None
        } else {
            manifest
                .routing
                .clone()
                .or_else(|| cfg.default_routing.clone())
        };

        let selection_path = model_selection_path(
            is_stable,
            routed_profile.is_some(),
            tier_routing_config.is_some(),
        );

        if selection_path == ModelSelectionPath::Stable {
            // In Stable mode: use pinned_model if set, otherwise default model
            if let Some(ref pinned) = manifest.pinned_model {
                info!(
                    agent = %manifest.name,
                    pinned_model = %pinned,
                    "Stable mode: using pinned model"
                );
                manifest.model.model = pinned.clone();
            }
        } else if let (ModelSelectionPath::Profile, Some(profile)) =
            (selection_path, routed_profile)
        {
            apply_routed_profile(&mut manifest.model, profile);
        } else if let (ModelSelectionPath::Tier, Some(routing_config)) =
            (selection_path, tier_routing_config)
        {
            let mut router = ModelRouter::new(routing_config.clone());
            // Resolve aliases (e.g. "sonnet" -> "claude-sonnet-4-20250514") before scoring
            router.resolve_aliases(&self.llm.model_catalog.load());
            // Build a probe request to score complexity
            let probe_model =
                strip_provider_prefix(&manifest.model.model, &manifest.model.provider);
            let echo_policy = self.lookup_reasoning_echo_policy(&probe_model);
            let probe = CompletionRequest {
                model: probe_model,
                messages: std::sync::Arc::new(vec![librefang_types::message::Message::user(
                    message,
                )]),
                tools: std::sync::Arc::new(tools.to_vec()),
                max_tokens: manifest.model.effective_max_tokens(),
                temperature: manifest.model.effective_temperature(),
                system: Some(manifest.model.system_prompt.clone()),
                thinking: None,
                prompt_caching: false,
                cache_ttl: None,
                prompt_cache_strategy: None,
                response_format: None,
                timeout_secs: None,
                extra_body: None,
                agent_id: None,
                session_id: None,
                step_id: None,
                reasoning_echo_policy: echo_policy,

                ..Default::default()
            };
            let (complexity, routed_model) = router.select_model(&probe);
            // Check if the routed model's provider has a valid API key.
            // If not, keep the current (default) provider instead of switching to one the user hasn't configured.
            let mut use_routed = true;
            let cat = self.llm.model_catalog.load();
            {
                if let Some(entry) = cat.find_model(&routed_model) {
                    if entry.provider != manifest.model.provider {
                        let key_env = cfg.resolve_api_key_env(&entry.provider);
                        if std::env::var(&key_env).is_err() {
                            warn!(
                                agent = %manifest.name,
                                routed_model = %routed_model,
                                provider = %entry.provider,
                                "Model routing skipped — provider API key not configured, using default"
                            );
                            use_routed = false;
                        }
                    }
                }
            }
            if use_routed {
                info!(
                    agent = %manifest.name,
                    complexity = %complexity,
                    routed_model = %routed_model,
                    "Model routing applied"
                );
                let cat = self.llm.model_catalog.load();
                let new_provider = cat.find_model(&routed_model).map(|e| e.provider.as_str());
                apply_tier_routed_model(&mut manifest.model, &routed_model, new_provider);
            }
        }
    }

    /// Pick a [`ModelProfile`](librefang_types::model_profile::ModelProfile)
    /// for this turn, or `None` to leave the agent's own model in place.
    ///
    /// Returns `None` — meaning "not routed" — whenever any of these hold:
    ///
    /// - `[model_router] enabled = false` in `config.toml` (the default).
    /// - The agent's manifest is not `mode = "flexible"` (the default).
    /// - No permitted profile matched and no permitted fallback existed.
    /// - The selected profile's provider has no API key configured.
    ///
    /// The last guard mirrors the tier router a few lines below: routing an
    /// agent onto a provider the operator never configured would turn a
    /// cost optimisation into a hard failure on every turn.
    pub fn route_to_profile(
        &self,
        manifest: &librefang_types::agent::AgentManifest,
        message: &str,
        cfg: &librefang_types::config::KernelConfig,
    ) -> Option<librefang_types::model_profile::ModelProfile> {
        use librefang_types::agent::ModelMode;

        if !cfg.model_router.enabled || manifest.model.mode != ModelMode::Flexible {
            return None;
        }

        let complexity = crate::model_router::evaluate_complexity_heuristic(message);
        let catalog = crate::model_router::ProfileCatalog::load_cached(
            cfg.home_dir.as_path(),
            &cfg.model_router,
        );
        let (matched, decision) = crate::model_router::match_profile(
            message,
            &complexity,
            catalog.profiles(),
            &cfg.model_router,
            manifest.model.router_override.as_ref(),
        );

        let Some(profile) = matched else {
            debug!(
                agent = %manifest.name,
                ?decision,
                complexity = complexity.score,
                "Profile routing declined — keeping the agent's own model"
            );
            return None;
        };

        // Resolve catalog aliases ("sonnet" -> "claude-sonnet-4-…") so the
        // builtin profiles do not pin dated model snapshots.
        let mut profile = profile.clone();
        let model_catalog = self.llm.model_catalog.load();
        if model_resolution_declines_routing(&model_catalog, &mut profile) {
            warn!(
                agent = %manifest.name,
                profile = %profile.name,
                provider = %profile.provider,
                unresolved_model = %profile.model,
                "Profile routing skipped — the catalog lists this provider and does not know this model id; using the agent's own model"
            );
            return None;
        }

        if profile.provider != manifest.model.provider {
            let provider = &profile.provider;
            let is_local = librefang_runtime::provider_health::is_local_provider(provider);
            let has_pool = self.llm.credential_pools.contains_key(provider.as_str());
            let has_key = || {
                let key_env = self.resolve_non_default_api_key_env(cfg, provider);
                std::env::var(&key_env).is_ok()
            };
            if !is_local && !has_pool && !has_key() {
                warn!(
                    agent = %manifest.name,
                    profile = %profile.name,
                    provider = %profile.provider,
                    "Profile routing skipped — provider API key not configured, using the agent's own model"
                );
                return None;
            }
        }

        info!(
            agent = %manifest.name,
            profile = %profile.name,
            provider = %profile.provider,
            model = %profile.model,
            complexity = complexity.score,
            ?decision,
            "Profile routing applied"
        );
        Some(profile)
    }

    /// Reject a turn when the agent is at or over a per-agent cost quota, announcing the enforcement as `SystemEvent::QuotaEnforced`.
    ///
    /// Every pre-dispatch per-agent quota check goes through here so the event cannot be forgotten at one site: the desktop app turns it into an OS notification, and `quota` system-keyword triggers match on it.
    /// Sync because the streaming entry point is sync; the event goes to the bus and the trigger evaluator directly rather than through `publish_event`.
    pub(crate) fn enforce_agent_cost_quota(
        &self,
        agent_id: AgentId,
        quota: &librefang_types::agent::ResourceQuota,
    ) -> KernelResult<()> {
        let Some(breach) = self
            .metering
            .engine
            .quota_breach(agent_id, quota)
            .map_err(KernelError::LibreFang)?
        else {
            return Ok(());
        };
        use librefang_types::event::{Event, EventPayload, EventTarget, SystemEvent};
        let event = Event::new(
            agent_id,
            EventTarget::System,
            EventPayload::System(SystemEvent::QuotaEnforced {
                agent_id,
                spent: breach.spent,
                limit: breach.limit,
            }),
        );
        self.evaluate_lifecycle_triggers_sync(&event);
        self.events.event_bus.publish_sync(event);
        Err(KernelError::LibreFang(breach.into_error(agent_id)))
    }

    /// Execute the default LLM-based agent loop.
    #[instrument(
        skip_all,
        fields(
            agent.id = %agent_id,
            agent.name = %entry.manifest.name,
            message.len = message.len(),
            channel = sender_context.map(|c| c.channel.as_str()).unwrap_or("direct"),
        ),
    )]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_llm_agent(
        &self,
        entry: &AgentEntry,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Arc<dyn KernelHandle>,
        content_blocks: Option<Vec<librefang_types::message::ContentBlock>>,
        sender_context: Option<&SenderContext>,
        session_mode_override: Option<librefang_types::agent::SessionMode>,
        thinking_override: librefang_types::config::ThinkingOverride,
        session_id_override: Option<SessionId>,
        upstream_interrupt: Option<librefang_runtime::interrupt::SessionInterrupt>,
        incognito: bool,
        // The authenticated human owner of this turn, if any (#6460). Used to
        // select that user's own provider credential. `None` on every path
        // without a single authenticated initiator — channel messages, cron
        // fires, agent-to-agent sends, and forks — which fall back to the
        // daemon-global credential. A fork must never inherit its parent's
        // owner or the sub-agent's spend would be mis-attributed.
        owner: Option<librefang_types::agent::UserId>,
    ) -> KernelResult<AgentLoopResult> {
        let cfg = self.config.load_full();
        // Check metering quota before starting
        self.enforce_agent_cost_quota(agent_id, &entry.manifest.resources)?;

        // Sticky-flip: this is the single chokepoint for "agent processed a
        // real message" — any inbound message, channel event, autonomous
        // tick, cron fire, or fork that produces an LLM call routes here.
        // The heartbeat monitor uses this flag (not a time window) to
        // decide whether an idle agent should be flagged unresponsive.
        // Idempotent: subsequent calls only refresh `last_active`.
        self.agents.registry.mark_processed_message(agent_id);

        // Derive session ID. Resolution order (highest priority first):
        //
        // 1. Explicit override from the HTTP caller (multi-tab / multi-session UIs).
        //    Safety check: if the session exists and belongs to a different agent,
        //    reject with an error so sessions can never bleed across agents.
        // 2. Channel-derived deterministic ID: `SessionId::for_channel(agent, scope)`
        //    where scope = "<channel>:<chat_id>" (or just "<channel>"). Prevents
        //    context bleed between group and DM on the same (agent, channel).
        // 3. Session-mode fallback: per-trigger override > agent manifest default.
        //    `use_canonical_session` forces Persistent so the dashboard WS always
        //    persists to `entry.session_id`.
        // Alongside the resolved id, track whether it was freshly minted THIS
        // call (an ephemeral `SessionId::new()` from the mode-branch `New`).
        // Only such a session has nothing to reset. The channel branch and an
        // explicit override both resolve to sessions that persist across
        // invocations, so keying the reset skip on the requested `session_mode`
        // was wrong: a channel message to a `session_mode = "new"` agent uses a
        // persistent `for_sender_scope` session (the channel branch ignores
        // session_mode) yet was silently excluded from the reset policy.
        let (effective_session_id, session_freshly_minted) = if let Some(sid) = session_id_override
        {
            // Column-only read: the ownership check needs the owner, not the decoded history, which is loaded once below.
            if let Some(existing) = self
                .memory
                .substrate
                .session_meta(sid)
                .map_err(KernelError::LibreFang)?
            {
                if existing.agent_id != agent_id {
                    return Err(KernelError::LibreFang(LibreFangError::InvalidInput(
                        format!("session {} belongs to a different agent", sid),
                    )));
                }
            }
            (sid, false)
        } else {
            match sender_context {
                Some(ctx) if !ctx.channel.is_empty() && !ctx.use_canonical_session => {
                    // Audit: cron-channel-name-not-reserved. Shared with the
                    // dispatch (`resolve_dispatch_session_id`) and streaming
                    // resolvers, and with the channel bridge's reset handlers
                    // (#7701), so a raw external `ctx.channel` matching a
                    // reserved system channel (cron / autonomous / webui)
                    // cannot collide with the internal system session and
                    // `/new` cannot address a different session than this one.
                    // See `channel_session_id`.
                    let derived = LibreFangKernel::channel_session_id(
                        agent_id,
                        &ctx.channel,
                        ctx.chat_id.as_deref(),
                        ctx.is_internal_system,
                    );
                    // #3692: surface when the channel branch silently
                    // overrides a non-default manifest `session_mode`.
                    // The `execute_llm_agent` path is reached by
                    // channel bridges (always) and by the cron
                    // dispatcher (synthetic `SenderContext{channel:
                    // "cron"}`), so this is the canonical place where
                    // the manifest declaration gets dropped on the
                    // floor. Logged at `debug!` when the manifest /
                    // per-trigger override actually disagrees with the
                    // channel-derived id; `trace!` otherwise.
                    let requested_mode =
                        session_mode_override.unwrap_or(entry.manifest.session_mode);
                    if matches!(requested_mode, librefang_types::agent::SessionMode::New) {
                        debug!(
                            agent_id = %agent_id,
                            effective_session_id = %derived,
                            resolution_source = "channel-derived",
                            requested_session_mode = ?requested_mode,
                            channel = %ctx.channel,
                            chat_id = ctx.chat_id.as_deref().unwrap_or(""),
                            "session_mode override ignored: channel branch derives a deterministic SessionId::for_channel(agent, channel:chat)"
                        );
                    } else {
                        tracing::trace!(
                            agent_id = %agent_id,
                            effective_session_id = %derived,
                            resolution_source = "channel-derived",
                            requested_session_mode = ?requested_mode,
                            channel = %ctx.channel,
                            "session resolved via channel branch"
                        );
                    }
                    // Channel-derived ids are deterministic and persist across
                    // messages — subject to the reset policy.
                    (derived, false)
                }
                _ => {
                    let mode = session_mode_override.unwrap_or(entry.manifest.session_mode);
                    match mode {
                        librefang_types::agent::SessionMode::Persistent => {
                            (entry.session_id, false)
                        }
                        // The only genuinely-ephemeral, freshly-minted case.
                        librefang_types::agent::SessionMode::New => (SessionId::new(), true),
                    }
                }
            }
        };

        // Derive `peer_id` for the freshly-materialised session row from the
        // same `SenderContext.chat_id` that fed `SessionId::for_sender_scope`
        // above. Mirrors the channel-branch population in `send_message_full`
        // — see the comment there for the migration-v16 backstory. Canonical
        // / explicit-override paths keep `None`.
        //
        // `send_message_full_inner` adds a `!loop_opts.is_fork` clause to this
        // match so forks keep `peer_id = None`. We deliberately omit it here:
        // forks never reach `execute_llm_agent`. The fork dispatch path in
        // `send_message_streaming_with_sender_and_opts` builds its own
        // `LoopOptions { is_fork: true, .. }` (messaging.rs ~1724) and calls
        // `agent_loop` directly, bypassing this function. Conversely, the
        // `loop_opts` constructed below in this same function hardcodes
        // `is_fork: false` — see the `LoopOptions { is_fork: false, .. }`
        // literal further down. If a future refactor routes fork traffic
        // through `execute_llm_agent`, plumb `is_fork` into this match
        // (mirroring messaging.rs) so the same skip applies.
        let peer_id_for_new_session: Option<String> = match sender_context {
            Some(ctx)
                if !ctx.channel.is_empty()
                    && !ctx.use_canonical_session
                    && session_id_override.is_none() =>
            {
                ctx.chat_id.clone()
            }
            _ => None,
        };
        let mut session = self
            .memory
            .substrate
            .get_session(effective_session_id)
            .map_err(KernelError::LibreFang)?
            .unwrap_or_else(|| librefang_memory::session::Session {
                id: effective_session_id,
                agent_id,
                parent_session_id: None,
                messages: Vec::new(),
                context_window_tokens: 0,
                label: None,
                model_override: None,
                reasoning_effort: None,
                messages_generation: 0,
                last_repaired_generation: None,
                peer_id: peer_id_for_new_session.clone(),
            });
        // Existing pre-v16-writer rows: backfill on first touch when the
        // current turn supplies a peer; never trample an already-set value.
        if session.peer_id.is_none() && peer_id_for_new_session.is_some() {
            session.peer_id = peer_id_for_new_session;
        }
        // Evaluate the global session reset policy against this agent's
        // last_active timestamp.  The `force_session_wipe` flag on the entry
        // acts as an operator-forced hard-wipe signal that always wins
        // regardless of the configured mode.
        //
        // When a reset is required:
        //   - `session.messages` is cleared so the LLM starts a fresh context.
        //   - The registry entry's `force_session_wipe` / `resume_pending`
        //     flags and `reset_reason` are updated in-place.
        //
        // `mode = "off"` (the default) is a no-op — fully backward compatible.
        //
        // Skip entirely only when the session was freshly minted THIS call (a
        // genuinely ephemeral `SessionId::new()`): there is nothing to reset,
        // and mutating the `force_session_wipe` / `resume_pending` flags would
        // corrupt state for the persistent session path. A persistent session
        // — whether channel-derived, an explicit override, or `Persistent`
        // mode — is always evaluated by the policy (it correctly no-ops on a
        // just-created session and resets a stale one). Keying this on the
        // requested `session_mode` was wrong: a channel message to a
        // `session_mode = "new"` agent runs on a persistent `for_sender_scope`
        // session yet was silently excluded from the reset policy.
        {
            use crate::session_policy::SessionResetPolicyExt;
            let skip_reset = session_freshly_minted;
            if !skip_reset {
                let policy = cfg.session.reset.clone();
                let last_active: std::time::SystemTime = entry.last_active.into();
                if let Some(reason) = policy.should_reset(last_active, entry.force_session_wipe) {
                    tracing::info!(
                        agent_id = %agent_id,
                        agent = %entry.name,
                        reason = %reason,
                        event = "session_reset",
                        "Auto-resetting session per policy"
                    );
                    if !session.messages.is_empty() {
                        session.messages.clear();
                        session.mark_messages_mutated();
                    }
                    // Persist the cleared session immediately so the next
                    // invocation loads an empty transcript from storage rather
                    // than re-loading the stale pre-reset messages.  Without
                    // this the downstream "persist if anything was injected"
                    // guard (which is skipped when there are no injections)
                    // would leave the storage copy untouched and the reset
                    // would be invisible to subsequent calls.
                    if let Err(e) = self.memory.substrate.save_session_async(&session).await {
                        tracing::warn!(
                            agent_id = %agent_id,
                            error = %e,
                            "Failed to persist session after auto-reset"
                        );
                    }
                    let _ = self
                        .agents
                        .registry
                        .update_session_reset_state(agent_id, reason);
                    // Persist the updated entry so the reset state survives a crash.
                    // Other registry updates (update_skills, update_mcp_servers, etc.)
                    // follow the same pattern: update + save_agent.
                    if let Some(updated) = self.agents.registry.get(agent_id) {
                        if let Err(e) = self.memory.substrate.save_agent_async(&updated).await {
                            tracing::warn!(
                                agent_id = %agent_id,
                                error = %e,
                                "Failed to persist agent entry after auto-reset"
                            );
                        }
                    }
                }
            }
        }
        // ───────────────────────────────────────────────────────────────────

        let tools = self.available_tools(agent_id);
        let tools = entry.mode.filter_tools((*tools).clone());

        info!(
            agent = %entry.name,
            agent_id = %agent_id,
            tool_count = tools.len(),
            tool_names = ?tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            "Tools selected for LLM request"
        );

        // Apply model routing if configured (disabled in Stable mode)
        let mut manifest = entry.manifest.clone();

        // Resolve `default/default` only in this per-execution copy.
        // The registry and persisted manifest retain the sentinel so later global model changes take effect without rewriting the agent.
        {
            let is_default_provider =
                super::manifest_helpers::is_default_provider_sentinel(&manifest.model.provider);
            let is_default_model =
                manifest.model.model.is_empty() || manifest.model.model == "default";
            if is_default_provider && is_default_model {
                let override_guard = read_config_override(
                    &self.llm.default_model_override,
                    "default_model_override",
                );
                let dm = override_guard.as_ref().unwrap_or(&cfg.default_model);
                // Provider, credential pin and endpoint pin all come from the
                // effective default. The pins are REPLACED, not preserved: a
                // stale `api_key_env` from the previous default provider would
                // otherwise be sent to the new one (401; see
                // `inherit_default_provider`). Mirrors the sentinel guard in
                // `resolve_driver_for_owner`, which applies to its own manifest
                // copy.
                super::manifest_helpers::inherit_default_provider(&mut manifest.model, dm);
                if !dm.model.is_empty() {
                    manifest.model.model = dm.model.clone();
                }
                for (key, value) in &dm.extra_params {
                    manifest
                        .model
                        .extra_params
                        .entry(key.clone())
                        .or_insert(value.clone());
                }
            }
        }

        // Apply per-session model override (#4898). Runs after default-model
        // resolution so it takes precedence over both the manifest default and
        // the global default override. Running here (in the kernel dispatcher)
        // means every downstream consumer — billing, router, metering — sees
        // the effective model, not just the agent loop.
        if let Some(override_str) = session.model_override.as_deref() {
            librefang_runtime::agent_loop::apply_session_model_override_to_manifest(
                &mut manifest,
                override_str,
            )
            .map_err(KernelError::LibreFang)?;
        }

        // Backfill thinking config from global config if per-agent is not set
        // and the catalog does not mark the model as non-reasoning (#6398).
        if manifest.thinking.is_none()
            && super::manifest_helpers::global_thinking_backfill_allowed(
                &self.llm.model_catalog.load(),
                &manifest.model.provider,
                &manifest.model.model,
            )
        {
            manifest.thinking = cfg.thinking.clone();
        }

        // Apply the per-session reasoning override (#8591): the rung between
        // agent/global and per-call. After the backfill so it beats the agent
        // or global level, before `apply_thinking_override` so a per-message
        // token still wins — frame > session > agent > global > compiled.
        if let Some(token) = session.reasoning_effort.as_deref() {
            super::manifest_helpers::apply_session_reasoning_effort(&mut manifest, token);
        }

        // Apply per-call thinking override (from API request). The frame is
        // the top rung, so an explicit `thinking: false` clears a session pin
        // set above; an untouched frame resolves to `Inherit` and keeps it.
        // The resulting token stays uncoerced until model selection below has
        // settled the model this turn will call.
        apply_thinking_override(&mut manifest, thinking_override);

        // Lazy backfill: create workspace for existing agents spawned before workspaces
        if manifest.workspace.is_none() {
            let workspace_dir =
                backfill_workspace_dir(&cfg, &manifest.tags, &manifest.name, agent_id)?;
            if let Err(e) = ensure_workspace(&workspace_dir) {
                warn!(agent_id = %agent_id, "Failed to backfill workspace: {e}");
            } else {
                migrate_identity_files(&workspace_dir);
                manifest.workspace = Some(workspace_dir);
                // Persist updated workspace in registry
                let _ = self
                    .agents
                    .registry
                    .update_workspace(agent_id, manifest.workspace.clone());
            }
        }

        // Build the structured system prompt via prompt_builder.
        // Workspace metadata and skill summaries are cached to avoid redundant
        // filesystem I/O and skill registry iteration on every message.
        {
            let mcp_tool_count = self.mcp.mcp_tools.lock().map(|t| t.len()).unwrap_or(0);
            let shared_id = shared_memory_agent_id();
            let stable_prefix_mode = cfg.stable_prefix_mode;
            // Apply the same peer-scoping that `memory_store` uses on write so
            // the key we read actually matches what the agent stored.  When
            // sender_context carries a non-empty user_id (e.g. the WebUI client
            // IP or a channel user identifier) the key is `peer:{id}:user_name`;
            // for system / autonomous / cron turns (no sender) we fall back to
            // the unscoped `"user_name"` key — same as the write side.
            let peer_id = sender_context
                .map(|s| s.user_id.as_str())
                .filter(|s| !s.is_empty());
            // peer_scoped_key escapes colon-bearing peer_ids and rejects only
            // empty ones (#5119 / #6100); on a malformed peer_id we skip the
            // user_name lookup with a WARN so prompt assembly stays
            // best-effort rather than failing the turn.
            let user_name = match peer_scoped_key("user_name", peer_id) {
                Ok(user_name_key) => self
                    .memory
                    .substrate
                    .structured_get(shared_id, &user_name_key)
                    .ok()
                    .flatten()
                    .and_then(|v| v.as_str().map(String::from)),
                Err(e) => {
                    tracing::warn!(
                        peer_id = ?peer_id,
                        error = %e,
                        "skipping user_name lookup: invalid peer_id namespace"
                    );
                    None
                }
            };

            let peer_agents: Vec<(String, String, String)> =
                self.agents.registry.peer_agents_summary();

            // Use cached workspace metadata (identity files + workspace context)
            let ws_meta = if let Some(workspace) = manifest.workspace.as_ref() {
                Some(
                    self.cached_workspace_metadata_async(workspace, manifest.autonomous.is_some())
                        .await,
                )
            } else {
                None
            };

            // Use cached skill metadata (summary + prompt context)
            let skill_meta = if manifest.skills_disabled {
                None
            } else {
                Some(self.cached_skill_metadata(&manifest.skills))
            };

            let is_subagent_flag = manifest
                .metadata
                .get("is_subagent")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let agent_id_str = agent_id.0.to_string();
            // One pass over `tools` produces both the name list (for the
            // hook payload + `PromptContext::granted_tools`) and the
            // description hint map (for `PromptContext::granted_tool_hints`).
            // Avoids three separate walks per send (#4805 review).
            let (granted_tool_names, granted_tool_hints) =
                librefang_runtime::prompt_builder::collect_granted_tool_names_and_hints(&tools);
            let hook_ctx = librefang_runtime::hooks::HookContext {
                agent_name: &manifest.name,
                agent_id: agent_id_str.as_str(),
                event: librefang_types::agent::HookEvent::BeforePromptBuild,
                data: serde_json::json!({
                    "phase": "build",
                    "call_site": "execute_llm",
                    "user_message": message,
                    "session_id": effective_session_id.to_string(),
                    "channel_type": sender_context.map(|s| s.channel.clone()),
                    "is_group": sender_context.map(|s| s.is_group).unwrap_or(false),
                    "is_subagent": is_subagent_flag,
                    "granted_tools": granted_tool_names,
                }),
            };
            let dynamic_sections = self.governance.hooks.collect_prompt_sections(&hook_ctx);

            // Re-read context.md per turn (cache_context=true to opt out).
            // Pre-loaded off the runtime worker via tokio::fs — see #3579.
            let context_md = match manifest.workspace.as_ref() {
                Some(w) => {
                    librefang_runtime::agent_context::load_context_md_async(
                        w,
                        manifest.cache_context,
                    )
                    .await
                }
                None => None,
            };

            let prompt_ctx = librefang_runtime::prompt_builder::PromptContext {
                agent_name: manifest.name.clone(),
                agent_description: manifest.description.clone(),
                base_system_prompt: manifest.model.system_prompt.clone(),
                granted_tools: granted_tool_names,
                granted_tool_hints,
                recalled_memories: vec![], // Recalled in agent_loop, not here
                skill_summary: skill_meta
                    .as_ref()
                    .map(|s| s.skill_summary.clone())
                    .unwrap_or_default(),
                skill_count: skill_meta.as_ref().map(|s| s.skill_count).unwrap_or(0),
                skill_prompt_context: skill_meta
                    .as_ref()
                    .map(|s| s.skill_prompt_context.clone())
                    .unwrap_or_default(),
                skill_config_section: skill_meta
                    .as_ref()
                    .map(|s| s.skill_config_section.clone())
                    .unwrap_or_default(),
                mcp_summary: if mcp_tool_count > 0 && !manifest.mcp_disabled {
                    self.build_mcp_summary(&manifest.mcp_servers)
                } else {
                    String::new()
                },
                workspace_path: manifest.workspace.as_ref().map(|p| p.display().to_string()),
                soul_md: ws_meta.as_ref().and_then(|m| m.soul_md.clone()),
                user_md: ws_meta.as_ref().and_then(|m| m.user_md.clone()),
                memory_md: ws_meta.as_ref().and_then(|m| m.memory_md.clone()),
                canonical_context: if stable_prefix_mode {
                    None
                } else {
                    self.memory
                        .substrate
                        .canonical_context(agent_id, Some(effective_session_id), None)
                        .ok()
                        .and_then(|(s, _)| s)
                },
                user_name,
                channel_type: sender_context.map(|s| s.channel.clone()),
                sender_display_name: sender_context.map(|s| s.display_name.clone()),
                sender_user_id: sender_context.map(|s| s.user_id.clone()),
                is_group: sender_context.map(|s| s.is_group).unwrap_or(false),
                was_mentioned: sender_context.map(|s| s.was_mentioned).unwrap_or(false),
                is_subagent: is_subagent_flag,
                is_autonomous: manifest.autonomous.is_some(),
                agents_md: ws_meta.as_ref().and_then(|m| m.agents_md.clone()),
                bootstrap_md: ws_meta.as_ref().and_then(|m| m.bootstrap_md.clone()),
                workspace_context: ws_meta.as_ref().and_then(|m| m.workspace_context.clone()),
                identity_md: ws_meta.as_ref().and_then(|m| m.identity_md.clone()),
                heartbeat_md: ws_meta.as_ref().and_then(|m| m.heartbeat_md.clone()),
                tools_md: ws_meta.as_ref().and_then(|m| m.tools_md.clone()),
                peer_agents,
                current_date: Some(
                    // Date only — omitting the clock time keeps the system prompt
                    // stable across the ~1 440 turns in a day so LLM providers
                    // (Anthropic, OpenAI) can cache it.  A per-minute timestamp
                    // invalidates the prompt cache every 60 s, doubling effective
                    // token cost (issue #3700).
                    chrono::Local::now()
                        .format("%A, %B %d, %Y (%Y-%m-%d %Z)")
                        .to_string(),
                ),
                current_time_precise: current_time_precise_for_prompt(stable_prefix_mode),
                active_goals: self.active_goals_for_prompt(agent_id),
                context_md,
                dynamic_sections,
            };
            manifest.model.system_prompt =
                librefang_runtime::prompt_builder::build_system_prompt(&prompt_ctx);
            // Pass stable_prefix_mode flag to the agent loop via metadata
            manifest.metadata.insert(
                STABLE_PREFIX_MODE_METADATA_KEY.to_string(),
                serde_json::json!(stable_prefix_mode),
            );
            // Store canonical context separately for injection as user message
            // (keeps system prompt stable across turns for provider prompt caching)
            if let Some(cc_msg) =
                librefang_runtime::prompt_builder::build_canonical_context_message(&prompt_ctx)
            {
                manifest.metadata.insert(
                    "canonical_context_msg".to_string(),
                    serde_json::Value::String(cc_msg),
                );
            }
            // Same rationale as canonical_context_msg above: precise time
            // travels as a per-turn user message, not the cached system
            // prompt (#8131).
            attach_current_time_msg(&mut manifest, &prompt_ctx);

            // Pass prompt_caching config to the agent loop via metadata.
            manifest.metadata.insert(
                "prompt_caching".to_string(),
                serde_json::Value::Bool(cfg.prompt_caching),
            );
            // Pass the prompt-cache strategy (#4970) as a string —
            // the agent loop parses it back into a `PromptCacheStrategy`.
            manifest.metadata.insert(
                "prompt_cache_strategy".to_string(),
                serde_json::Value::String(cfg.prompt_cache.strategy.to_string()),
            );
            manifest.metadata.insert(
                "prompt_cache_ttl_hint_secs".to_string(),
                serde_json::Value::from(cfg.prompt_cache.cache_ttl_hint_secs),
            );

            // Pass privacy config to the agent loop via metadata.
            if let Ok(privacy_json) = serde_json::to_value(&cfg.privacy) {
                manifest
                    .metadata
                    .insert("privacy".to_string(), privacy_json);
            }
        }

        // Stable-mode pinning, profile routing and tier routing, shared with the streaming path.
        self.apply_model_selection(&mut manifest, message, &tools, &cfg);

        // An explicit session `/model` pick (#4898) wins over that selection, as on the streaming path; without this re-application, routing or a Stable `pinned_model` overwrote it here, so one session ran on different models depending on whether the turn came from the dashboard or from a channel, trigger, cron or `agent_send`.
        // The application above stays so the thinking backfill reads the overridden model; applying it twice is idempotent.
        if let Some(override_str) = session.model_override.as_deref() {
            librefang_runtime::agent_loop::apply_session_model_override_to_manifest(
                &mut manifest,
                override_str,
            )
            .map_err(KernelError::LibreFang)?;
        }

        // Coercion (#8591): the catalog's declared policy is authoritative, so the effective token (after every override, the per-call frame included) is coerced against the model this turn will actually call.
        // It must run after model selection and the session `/model` re-application above, as on the streaming path: coercing against the pre-routing model rewrote the token into that model's set, and neither the agent loop's per-model policy nor the driver backstop can recover the original once routing picked a model with a different declared set.
        // A token outside the set is mapped to the nearest supported rung with a warning, never forwarded and never 400-ed.
        let reasoning_policy =
            self.lookup_reasoning_policy(&manifest.model.provider, &manifest.model.model);
        super::manifest_helpers::coerce_reasoning_effort_to_model(&mut manifest, &reasoning_policy);

        // Resolve this turn's inference parameters from the agent manifest and
        // the per-model override that matches the final model.
        //
        // Placed AFTER model routing so the override matches the model that
        // will actually be called, not the pre-routing one (e.g. routing may
        // switch sonnet → haiku).
        //
        // Priority: agent manifest > per-model override > registry ceiling
        // (for `max_tokens`) > system defaults, for the sampling preferences.
        // This block used to run the chain the other way round, which meant
        // tuning the temperature of a shared model silently overwrote it for
        // every agent using that model — two instances of one agent type could
        // not hold different temperatures.
        // The inversion was load-bearing only because `ModelConfig` had no
        // "inherit" state: every agent carried a concrete 4096 / 0.7, so
        // letting the manifest win would have made per-model overrides
        // unreachable. Tri-state `Option` fields on `ModelConfig` removed that
        // constraint, so the chain now runs in the order operators expect.
        //
        // `reasoning_effort` is deliberately excluded from that reordering —
        // see `librefang_types::inference_params` for why the model level has
        // to keep winning there (#7770).
        //
        // `ModelCatalog::resolve_turn_inference_params` owns the two lookups that need the catalog: the `provider:model` override key and the model's *effective* ceiling (the operator's `model_overrides.json` correction if one exists, otherwise the matched entry's own `max_output_tokens`, #7774).
        // The pre-call holds in `messaging.rs` call the same method, so the estimate and the request cannot drift.
        //
        // Shared with the other two dispatch paths (`messaging::send_message_ephemeral`,
        // `messaging::send_message_streaming_with_sender_context_routing_thinking_and_session`)
        // and the ephemeral worker spawn (#8112) — see
        // `manifest_helpers::apply_resolved_inference_params` for why calling
        // this from only one of the four used to matter.
        super::manifest_helpers::apply_resolved_inference_params(
            &self.llm.model_catalog.load(),
            &mut manifest.model,
        );

        // #5980: pre-dispatch per-provider budget gate. The provider name is
        // now finalized (model routing + key-availability fallback above), so
        // flag the shared `ProviderExhaustionStore` if this provider's
        // operator cap is already crossed. A multi-provider agent's
        // `FallbackDriver` (built store-aware in `resolve_driver`) skips the
        // exhausted slot and fails over; a single-provider agent has nowhere
        // to skip to, so we hard-return `QuotaExceeded` rather than dispatch
        // past the cap.
        let provider = manifest.model.provider.clone();
        let exhausted = self.flag_provider_budget_if_exhausted(&provider);
        if self.provider_exhausted_blocks_call(exhausted, &manifest, &cfg) {
            return Err(KernelError::LibreFang(LibreFangError::QuotaExceeded(
                format!(
                    "Provider '{provider}' hourly budget exhausted and the agent has no fallback chain"
                ),
            )));
        }

        let driver = self.resolve_driver_for_owner(&manifest, owner)?;

        // Resolve the context window: agent.toml override > per-model operator
        // override > catalog > session (#6568, #7774). See
        // `manifest_helpers::resolve_context_window` for why the manifest
        // override has to come first.
        let ctx_window = super::manifest_helpers::resolve_context_window(
            &self.llm.model_catalog.load(),
            &manifest.model,
            Some(session.context_window_tokens),
        )
        .map(|resolved| resolved.tokens);

        // Inject model_supports_tools for auto web search augmentation.
        // Refs #4745: honour user capability overrides via effective_capabilities.
        if let Some(supports) = Some(self.llm.model_catalog.load()).and_then(|cat| {
            cat.find_model_for_manifest(&manifest.model.provider, &manifest.model.model)
                .map(|m| cat.effective_capabilities(m).supports_tools)
        }) {
            manifest.metadata.insert(
                "model_supports_tools".to_string(),
                serde_json::Value::Bool(supports),
            );
        }

        // Snapshot skill registry before async call (RwLockReadGuard is !Send)
        let mut skill_snapshot = self
            .skills
            .skill_registry
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot();

        // Load workspace-scoped skills (override global skills with same name).
        // No `.exists()` guard: `load_workspace_skills` returns `Ok(0)` for a missing directory, and gating on existence made the log volume depend on whether an empty directory happened to be there (#7964).
        if let Some(ref workspace) = manifest.workspace {
            match skill_snapshot.load_workspace_skills(&workspace.join("skills")) {
                Ok(_) => {}
                // A frozen registry is a configured steady state (Stable mode),
                // not a fault — debug, not warn, or it fires every turn forever.
                Err(SkillError::RegistryFrozen(detail)) => {
                    debug!(agent_id = %agent_id, "Stable mode: {detail}");
                }
                Err(e) => {
                    warn!(agent_id = %agent_id, "Failed to load workspace skills: {e}");
                }
            }
        }

        // Strip the [SILENT] marker before the message reaches the LLM. The
        // marker is a system-level signal for the kernel; the LLM should never
        // see it in the conversation. Stripping must happen before link-context
        // expansion so the expanded string is also clean.
        // Only active for internal cron calls (is_internal_cron flag) AND
        // only when the marker is at the start of the message — the
        // `is_internal_cron` gate prevents external callers from
        // triggering this path, and the prefix anchor stops a cron
        // prompt that templates in runtime data (channel content,
        // user-supplied variables) from accidentally suppressing
        // history because the interpolated payload happened to contain
        // the literal `[SILENT]` substring (audit:
        // silent-marker-substring-match).
        let is_internal_cron = sender_context.is_some_and(|ctx| ctx.is_internal_cron);
        let (message_for_llm, is_silent_cron) = strip_silent_cron_marker(message, is_internal_cron);

        // Build link context from user message (auto-extract URLs for the agent)
        let message_with_links = if let Some(link_ctx) =
            librefang_runtime::link_understanding::build_link_context(&message_for_llm, &cfg.links)
        {
            format!("{message_for_llm}{link_ctx}")
        } else {
            message_for_llm
        };

        // Inject sender context into manifest metadata so the tool runner can
        // use it for per-sender trust and channel-specific authorization rules.
        // First drop any reserved sender keys the manifest itself declared: only
        // a turn's verified `SenderContext` may speak for a sender, otherwise an
        // `agent.toml` could name `webui` plus a target's derivable `UserId`
        // UUID and assume that user's policy on a sender-less turn (#8409
        // review).
        librefang_types::agent::strip_reserved_sender_metadata(&mut manifest.metadata);
        if let Some(ctx) = sender_context {
            if !ctx.user_id.is_empty() {
                manifest.metadata.insert(
                    "sender_user_id".to_string(),
                    serde_json::Value::String(ctx.user_id.clone()),
                );
            }
            if !ctx.channel.is_empty() {
                manifest.metadata.insert(
                    "sender_channel".to_string(),
                    serde_json::Value::String(ctx.channel.clone()),
                );
            }
            // Approval-flow group-chat support — mirror the stamp in
            // `kernel::messaging::send_message_full_inner`. Without
            // this, channel-initiated tool calls that flow through
            // this path (the lower-level `execute_llm_agent` entry)
            // would lose the chat_id and the approval listener would
            // fall back to routing via sender_id (= human's
            // platform_id), which collapses group chats into DMs.
            if let Some(ref cid) = ctx.chat_id {
                if !cid.is_empty() {
                    manifest.metadata.insert(
                        "sender_chat_id".to_string(),
                        serde_json::Value::String(cid.clone()),
                    );
                }
            }
            // #6443: stamp the bot account / tenant the turn arrived on —
            // mirror `kernel::messaging::send_message_full_inner`. Enables the
            // runtime's cross-account (cross-tenant) `channel_send` guard.
            if let Some(ref acct) = ctx.account_id {
                if !acct.is_empty() {
                    manifest.metadata.insert(
                        librefang_types::agent::SENDER_ACCOUNT_ID_METADATA_KEY.to_string(),
                        serde_json::Value::String(acct.clone()),
                    );
                }
            }
            // #5227: stamp the chat-qualified scope (same formula as
            // `SessionId::for_sender_scope`). See `kernel::messaging::
            // send_message_full_inner` for the rationale and the list of
            // adapters that depend on this for cross-chat memory isolation.
            if let Some(scope) =
                librefang_types::agent::compose_sender_scope(&ctx.channel, ctx.chat_id.as_deref())
            {
                manifest.metadata.insert(
                    "sender_chat_scope".to_string(),
                    serde_json::Value::String(scope),
                );
            }
            if !ctx.display_name.is_empty() {
                manifest.metadata.insert(
                    "sender_display_name".to_string(),
                    serde_json::Value::String(ctx.display_name.clone()),
                );
            }
            if ctx.is_group {
                manifest
                    .metadata
                    .insert("is_group".to_string(), serde_json::Value::Bool(true));
            }
        }

        let proactive_memory = self.memory.proactive_memory.get().cloned();

        // Set up mid-turn injection channel.
        let injection_rx = self.setup_injection_channel(agent_id, effective_session_id);

        // Session-scoped interrupt for tool-level cancellation.  Cloned into
        // each ToolExecutionContext so that cancelling the session (via
        // interrupt.cancel()) aborts in-flight tools without affecting other
        // concurrent sessions. When this child turn was invoked on behalf of
        // a parent session (e.g. via `agent_send` during a parent's tool
        // batch), `upstream_interrupt` carries the parent's handle so a
        // parent /stop cascades down to this subagent. See issue #3044.
        let session_interrupt = match upstream_interrupt.as_ref() {
            Some(up) => librefang_runtime::interrupt::SessionInterrupt::new_with_upstream(up),
            None => librefang_runtime::interrupt::SessionInterrupt::new(),
        };
        // Register in session_interrupts so stop_agent_run / stop_session_run
        // can call cancel() even when the caller uses the non-streaming
        // send_message() path. Map keyed by (agent, session) post-#3172 so
        // concurrent sessions for one agent don't overwrite each other.
        self.agents
            .session_interrupts
            .insert((agent_id, effective_session_id), session_interrupt.clone());
        // Which of the two serialization locks `send_message_full_inner` holds for this turn, the only caller of this function: `session_msg_locks[effective_session_id]` when it scoped the lock to an explicit session, `agent_msg_locks[agent_id]` otherwise.
        // Both registrations are live here because that caller runs under `held_agent_locks::scope`, which is what lets the compactor skip re-acquiring the held lock instead of parking on it.
        let agent_scoped =
            !librefang_runtime::held_agent_locks::is_session_held(effective_session_id);

        // Pre-turn auto-compaction (#8507). Before this the non-streaming sender never compacted, so its sessions only ever got trimmed.
        // `execute_llm_agent` never runs a fork (see `system_call: false` below), so no fork guard is needed.
        // The reload inside drops the in-memory `peer_id` backfill above, which is only persisted by the loop's save, so carry it across.
        {
            let peer_id = session.peer_id.clone();
            let config = librefang_runtime::compactor::CompactionConfig::from_toml_with_overrides(
                &cfg.compaction,
                manifest.compaction.as_ref(),
            );
            self.auto_compact_before_turn(
                agent_id,
                &mut session,
                &manifest.model.system_prompt,
                &tools,
                &config,
                agent_scoped,
            )
            .await;
            if session.peer_id.is_none() {
                session.peer_id = peer_id;
            }
        }

        // #4976: merge per-agent [compaction] overrides on top of the
        // kernel-global config so the in-loop ContextCompressor honours
        // this agent's keep_recent / max_summary_tokens /
        // token_threshold_ratio.
        let compaction_snapshot = match manifest.compaction.as_ref() {
            Some(o) if !o.is_empty() => o.resolve(&cfg.compaction),
            _ => cfg.compaction.clone(),
        };
        let loop_opts = librefang_runtime::agent_loop::LoopOptions {
            is_fork: false,
            incognito,
            allowed_tools: None,
            interrupt: Some(session_interrupt),
            max_iterations: cfg.agent_max_iterations,
            max_history_messages: cfg.max_history_messages,
            memory_fact_budget_percent: cfg.memory_fact_budget_percent,
            aux_client: Some(self.llm.aux_client.load_full()),
            parent_session_id: None,
            tool_results_config: Some(cfg.tool_results.clone()),
            compaction_config: Some(compaction_snapshot),
            gateway_compression: Some(cfg.gateway_compression.clone()),
            parallel_tools_config: Some(cfg.parallel_tools.clone()),
            canvas_config: Some(cfg.canvas.clone()),
            tts_config: Some(cfg.tts.clone()),
            // `execute_llm_agent` never runs a fork (see the peer_id
            // invariant test) — always a user-facing / trigger turn.
            system_call: false,
            // #7744: the principal this turn acts for, resolved once, here,
            // from the same authenticated `owner` that already chose the
            // provider credential at `resolve_driver_for_owner` above and
            // attributes the spend at `billed_user_id` below. One identity,
            // three consumers, rather than three that can disagree.
            acting_principal: librefang_types::principal::resolve_acting_principal(
                owner,
                manifest.owner.as_deref(),
                cfg.default_owner_principal(),
            ),
            tool_channel_off: None,
        };

        // Build a per-execution MCP pool that includes the agent workspace as
        // a root. Falls back to the global pool if the workspace adds nothing
        // new or if all connections fail.
        let agent_mcp = self
            .build_agent_mcp_pool(manifest.workspace.as_deref())
            .await;
        let effective_mcp = agent_mcp.as_ref().unwrap_or(&self.mcp.mcp_connections);

        // Fire external agent:start hook (fire-and-forget, never blocks execution).
        {
            let preview: String = message.chars().take(200).collect();
            self.governance.external_hooks.fire(
                crate::hooks::ExternalHookEvent::AgentStart,
                serde_json::json!({
                    "agent_id": agent_id.to_string(),
                    "agent_name": entry.name,
                    "session_id": effective_session_id.0.to_string(),
                    "message_preview": preview,
                }),
            );
        }

        let start_time = std::time::Instant::now();
        let result = run_agent_loop(
            &manifest,
            &message_with_links,
            &mut session,
            &self.memory.substrate,
            driver,
            &tools,
            Some(kernel_handle),
            Some(&skill_snapshot),
            Some(effective_mcp),
            Some(&self.media.web_ctx),
            Some(&self.media.browser_ctx),
            self.llm.embedding_driver.as_deref(),
            manifest.workspace.as_deref(),
            None, // on_phase callback
            Some(&self.media.media_engine),
            Some(&self.media.media_drivers),
            if cfg.tts.enabled {
                Some(&self.media.tts_engine)
            } else {
                None
            },
            if cfg.docker.enabled {
                Some(&cfg.docker)
            } else {
                None
            },
            Some(&self.governance.hooks),
            ctx_window,
            Some(&self.processes.manager),
            self.checkpoint_manager.clone(),
            Some(&self.processes.registry),
            content_blocks,
            proactive_memory,
            self.context_engine_for_agent(&manifest),
            Some(&injection_rx),
            &loop_opts,
        )
        .await;

        if let Err(error) = &result {
            self.refresh_openrouter_catalog_after_model_not_found(&manifest, error);
        }

        // Tear down first, then settle what the loop never read: the queue survives the sender.
        // Draining first would leave a window where a still-registered sender hands `try_send` a success that the teardown then throws away.
        self.teardown_injection_channel(agent_id, effective_session_id);
        self.settle_unconsumed_completions(
            agent_id,
            effective_session_id,
            &injection_rx,
            sender_context,
        )
        .await;

        // Clean up the interrupt handle regardless of outcome — the map must
        // not retain stale entries that would suppress cancellation on the
        // next run for the same (agent, session) pair.
        self.agents
            .session_interrupts
            .remove(&(agent_id, effective_session_id));

        let latency_ms = start_time.elapsed().as_millis() as u64;

        // Fire external agent:end hook (fire-and-forget) before checking result.
        // This ensures the hook fires even when the agent loop returns an error,
        // matching the principle that "agent:end" fires on loop completion.
        let hook_payload = if let Ok(ref r) = result {
            serde_json::json!({
                "agent_id": agent_id.to_string(),
                "agent_name": entry.name,
                "session_id": effective_session_id.0.to_string(),
                "latency_ms": latency_ms,
                "success": true,
                "input_tokens": r.total_usage.input_tokens,
                "output_tokens": r.total_usage.output_tokens,
            })
        } else {
            serde_json::json!({
                "agent_id": agent_id.to_string(),
                "agent_name": entry.name,
                "session_id": effective_session_id.0.to_string(),
                "latency_ms": latency_ms,
                "success": false,
            })
        };
        self.governance
            .external_hooks
            .fire(crate::hooks::ExternalHookEvent::AgentEnd, hook_payload);

        let result = result.map_err(KernelError::LibreFang)?;

        // Cron [SILENT] marker: if the cron prompt contains "[SILENT]", the
        // agent intends this job to be maintenance-only. Strip the assistant
        // response from session history so it does not pollute the conversation
        // context for future turns. The prompt is checked on the original
        // `message` parameter (before any link-context additions) so the
        // marker placement is unambiguous to the job author.
        //
        // Gated to internal cron callers only (is_internal_cron flag) so
        // that a regular user sending "[SILENT]" in chat does not accidentally
        // suppress their own session history. The channel field cannot be
        // trusted because external callers can set it via the API.
        //
        // Session write: we still save the session — we just remove the
        // assistant turn from it first so the next cron fire does not see the
        // suppressed response in its context window.
        // Canonical append: skipped entirely for silent cron turns.
        // Use the same `is_silent_cron` decision the LLM-side branch
        // used: prefix-anchored, internal-cron-only. A substring match
        // here would diverge from `message_for_llm` and could silently
        // suppress the assistant turn even when the LLM saw the
        // unstripped message.
        let skip_canonical_append = if is_silent_cron {
            // Remove the last assistant message from the in-memory session so
            // it is not included in the re-saved version.
            let removed = session
                .messages
                .iter()
                .rposition(|msg| msg.role == librefang_types::message::Role::Assistant)
                .map(|idx| {
                    session.messages.remove(idx);
                    session.mark_messages_mutated();
                    true
                })
                .unwrap_or(false);

            if removed {
                // Persist the stripped session. agent_loop already called
                // save_session internally; this second save overwrites that
                // with the version that has the assistant turn removed.
                if let Err(e) = self.memory.substrate.save_session_async(&session).await {
                    warn!("cron [SILENT]: failed to persist stripped session: {e}");
                }
            }
            tracing::info!(
                event = "cron_silent_job_completed",
                agent = %entry.name,
                agent_id = %agent_id,
                stripped = removed,
                "[SILENT] cron job completed — assistant response suppressed from session history"
            );
            true
        } else {
            false
        };

        // Post-turn auto-compaction (#8507), mirroring the streaming sender.
        // It needs an owned kernel handle for the background task; without one (a kernel never wrapped by `set_self_handle`) the next turn's pre-loop check still compacts.
        if let Some(kernel) = self.self_handle.get().and_then(|weak| weak.upgrade()) {
            kernel.spawn_compaction_after_turn(
                agent_id,
                &session,
                &manifest.model.system_prompt,
                &tools,
                manifest.compaction.as_ref(),
                agent_scoped,
            );
        }

        // Append new messages to canonical session for cross-channel memory.
        // Use run_agent_loop's own start index (post-trim) instead of one
        // captured here — the loop may trim session history and make a
        // locally-captured index stale (see #2067). Clamp defensively.
        // Skipped for [SILENT] cron turns — we stripped the assistant message
        // from the session above and do not want it in canonical context.
        if !skip_canonical_append {
            let start = result.new_messages_start.min(session.messages.len());
            if start < session.messages.len() {
                let new_messages = session.messages[start..].to_vec();
                if let Err(e) = self
                    .memory
                    .substrate
                    .append_canonical_async(
                        agent_id,
                        &new_messages,
                        None,
                        Some(effective_session_id),
                    )
                    .await
                {
                    warn!("Failed to update canonical session: {e}");
                }
            }
        }

        // Write JSONL session mirror to workspace
        if let Some(ref workspace) = manifest.workspace {
            if let Err(e) = self
                .memory
                .substrate
                .write_jsonl_mirror_async(session.clone(), workspace.join("sessions"))
                .await
            {
                warn!("Failed to write JSONL session mirror: {e}");
            }
            // Append daily memory log (best-effort)
            append_daily_memory_log(workspace, &result.response);
        }

        // Atomically check quotas and record usage in a single SQLite
        // transaction to prevent the TOCTOU race where concurrent requests
        // both pass the pre-check before either records its spend.
        let model = &manifest.model.model;
        let cost = MeteringEngine::estimate_cost_with_catalog(
            &self.llm.model_catalog.load(),
            model,
            result.total_usage.input_tokens,
            result.total_usage.output_tokens,
            result.total_usage.cache_read_input_tokens,
            result.total_usage.cache_creation_input_tokens,
        );
        // RBAC M5: derive user/channel attribution from the inbound sender
        // so per-user budgets and audit events can roll up per call.
        let attribution_user_id: Option<UserId> =
            sender_context.and_then(|sc| self.security.auth.identify(&sc.channel, &sc.user_id));
        let attribution_channel: Option<String> = sender_context.map(|sc| sc.channel.clone());
        // #6460: when an authenticated API caller owns this turn, their vault key is what gets billed upstream (see `resolve_driver_for_owner` above), so usage attribution and per-user budget enforcement must key on that owner.
        // A plain authenticated POST carries no `sender_id`, so `attribution_user_id` is `None` and the owner's spend would otherwise be recorded unattributed and never gated against their budget.
        // The owner wins when present; sender-derived attribution stays the fallback for owner-less paths (channel / cron / agent_send).
        // Forks never reach `execute_llm_agent` (see the fork short-circuit at the top of this method), so the raw owner needs no fork-nulling here.
        let billed_user_id: Option<UserId> = owner.or(attribution_user_id);
        // #4807 review nit 10: when the LLM fallback chain redirected
        // the request to an alternative slot, bill the *actual* serving
        // provider rather than the manifest-nominated one. The agent
        // loop forwards `actual_provider` off the response's
        // `CompletionResponse.actual_provider` field, which
        // `FallbackDriver` / `FallbackChain` populate on success.
        let billed_provider = result
            .actual_provider
            .clone()
            .unwrap_or_else(|| manifest.model.provider.clone());
        let usage_record = librefang_memory::usage::UsageRecord {
            agent_id,
            provider: billed_provider,
            // #6134: honour `actual_model` so a driver that resolved its own
            // model (e.g. codex-cli) records the model it actually ran. Mirrors
            // the streaming path's UsageRecord construction.
            model: result.actual_model.clone().unwrap_or_else(|| model.clone()),
            input_tokens: result.total_usage.input_tokens,
            output_tokens: result.total_usage.output_tokens,
            cost_usd: cost,
            tool_calls: result.decision_traces.len() as u32,
            latency_ms,
            user_id: billed_user_id,
            channel: attribution_channel.clone(),
            session_id: Some(effective_session_id),
            // #7714: a step agent (or any spawned worker) bills its spend to
            // the agent that spawned it, so the spawner keeps budget
            // visibility over work done on its behalf. `agent_id` above is
            // untouched and remains the quota subject — see `billed_agent_for`.
            billed_agent_id: Some(billed_agent_for(entry)),
        };
        if let Err(e) = self.metering.engine.check_all_and_record(
            &usage_record,
            &manifest.resources,
            &self.current_budget(),
        ) {
            // Quota exceeded after the LLM call — log but still return the
            // result (the tokens were already consumed by the provider).
            tracing::warn!(
                agent_id = %agent_id,
                error = %e,
                "Post-call quota check failed; usage recorded anyway to keep accounting accurate"
            );
            // Hash-chain audit: BudgetExceeded surfaces in `/api/audit/query`
            // so an operator can correlate the denial with the user / channel.
            self.metering.audit_log.record_with_context(
                agent_id.to_string(),
                librefang_runtime::audit::AuditAction::BudgetExceeded,
                format!("{e}"),
                "denied",
                billed_user_id,
                attribution_channel.clone(),
            );
            // Fall back to plain record so the cost is not lost from tracking
            let _ = self.metering.engine.record(&usage_record);
        } else if let Some(uid) = billed_user_id {
            // RBAC M5: per-user budget enforcement, post-call (matches the
            // global / per-agent / per-provider semantics — the row was
            // already persisted above so `query_user_*` includes this
            // call). A breach trips BudgetExceeded for downstream gating
            // and dashboard visibility; the current response is returned
            // unchanged because the tokens are already billed.
            if let Some(user_budget) = self.security.auth.budget_for(uid) {
                if let Err(e) = self.metering.engine.check_user_budget(uid, &user_budget) {
                    tracing::warn!(
                        agent_id = %agent_id,
                        user = %uid,
                        error = %e,
                        "Per-user budget check failed"
                    );
                    self.metering.audit_log.record_with_context(
                        agent_id.to_string(),
                        librefang_runtime::audit::AuditAction::BudgetExceeded,
                        format!("{e}"),
                        "denied",
                        Some(uid),
                        attribution_channel.clone(),
                    );
                }
            }
        }

        // Populate cost on the result based on usage_footer mode
        let mut result = result;
        result.latency_ms = latency_ms;
        match cfg.usage_footer {
            librefang_types::config::UsageFooterMode::Off => {
                result.cost_usd = None;
            }
            librefang_types::config::UsageFooterMode::Cost
            | librefang_types::config::UsageFooterMode::Full => {
                result.cost_usd = if cost > 0.0 { Some(cost) } else { None };
            }
            librefang_types::config::UsageFooterMode::Tokens => {
                // Tokens are already in result.total_usage, omit cost
                result.cost_usd = None;
            }
        }

        // Fire-and-forget: ask the auxiliary cheap-tier model to generate a
        // short title for this session if it doesn't have one yet.  Spawned
        // AFTER the response is delivered so it never competes with the
        // user's turn for model attention; failures / timeouts are silent.
        self.spawn_session_label_generation(agent_id, effective_session_id);

        Ok(result)
    }
}

#[cfg(test)]
mod model_selection_precedence_tests {
    use super::{model_selection_path, ModelSelectionPath};

    /// Stable mode outranks both routers, even when both would otherwise
    /// apply. An operator who pinned the deployment gets what they pinned.
    #[test]
    fn stable_mode_outranks_both_routers() {
        for profile in [false, true] {
            for tier in [false, true] {
                assert_eq!(
                    model_selection_path(true, profile, tier),
                    ModelSelectionPath::Stable,
                    "stable must win (profile={profile}, tier={tier})"
                );
            }
        }
    }

    /// The headline precedence rule: when both routers apply to the same
    /// turn, the profile router wins, because it is opt-in per agent and the
    /// tier router can be a kernel-wide default the agent never asked for.
    #[test]
    fn profile_router_wins_over_the_tier_router() {
        assert_eq!(
            model_selection_path(false, true, true),
            ModelSelectionPath::Profile
        );
    }

    /// With the profile router off (disabled kernel-wide, `mode = "fixed"`,
    /// or no permitted profile matched), the tier router keeps working
    /// exactly as it did before the profile layer existed.
    #[test]
    fn tier_router_still_runs_when_no_profile_applies() {
        assert_eq!(
            model_selection_path(false, false, true),
            ModelSelectionPath::Tier
        );
    }

    /// The profile router does not require a tier config to be present.
    #[test]
    fn profile_router_runs_without_any_tier_config() {
        assert_eq!(
            model_selection_path(false, true, false),
            ModelSelectionPath::Profile
        );
    }

    /// Nothing configured is the untouched-deployment case: the agent keeps
    /// the model in its own manifest.
    #[test]
    fn no_router_leaves_the_manifest_model_alone() {
        assert_eq!(
            model_selection_path(false, false, false),
            ModelSelectionPath::ManifestModel
        );
    }

    /// Exhaustive: every input combination maps to exactly one path, and the
    /// mapping is total. Guards against a future edit that adds a branch and
    /// accidentally leaves a combination unhandled.
    #[test]
    fn every_combination_resolves_to_exactly_one_path() {
        let mut seen = Vec::new();
        for stable in [false, true] {
            for profile in [false, true] {
                for tier in [false, true] {
                    seen.push(model_selection_path(stable, profile, tier));
                }
            }
        }
        assert_eq!(seen.len(), 8);
        assert!(seen.contains(&ModelSelectionPath::Stable));
        assert!(seen.contains(&ModelSelectionPath::Profile));
        assert!(seen.contains(&ModelSelectionPath::Tier));
        assert!(seen.contains(&ModelSelectionPath::ManifestModel));
    }
}

/// Regression tests for `apply_routed_profile` (#7781 review): a profile
/// switch must not leave any part of the previous endpoint's identity
/// behind — neither its credentials nor its limits.
#[cfg(test)]
mod apply_routed_profile_tests {
    use super::apply_routed_profile;
    use librefang_types::agent::ModelConfig;
    use librefang_types::model_profile::{CostTier, ModelProfile};

    fn profile(provider: &str, model: &str) -> ModelProfile {
        ModelProfile {
            name: "test-profile".to_string(),
            tags: Default::default(),
            provider: provider.to_string(),
            model: model.to_string(),
            context_window: None,
            max_output_tokens: None,
            cost_tier: CostTier::Medium,
            priority: 0,
            max_complexity: 1.0,
            description: None,
        }
    }

    fn model_with_stale_state() -> ModelConfig {
        ModelConfig {
            provider: "cloudverse".to_string(),
            model: "old-model".to_string(),
            api_key_env: Some("CLOUDVERSE_API_KEY".to_string()),
            base_url: Some("https://cloudverse.example/v1".to_string()),
            context_window: Some(8_000),
            max_output_tokens: Some(2_000),
            ..ModelConfig::default()
        }
    }

    /// A profile that does not carry `max_output_tokens` must clear the
    /// previous model's value rather than leaving the old endpoint's cap in
    /// place — the same rule already applied to `context_window`.
    #[test]
    fn profile_without_max_output_tokens_clears_the_stale_limit() {
        let mut model = model_with_stale_state();
        apply_routed_profile(&mut model, profile("openrouter", "new-model"));

        assert_eq!(model.context_window, None);
        assert_eq!(model.max_output_tokens, None);
    }

    /// A profile that does carry `max_output_tokens` overwrites the stale
    /// value with the new endpoint's limit.
    #[test]
    fn profile_with_max_output_tokens_overwrites_the_stale_limit() {
        let mut model = model_with_stale_state();
        let mut p = profile("openrouter", "new-model");
        p.context_window = Some(128_000);
        p.max_output_tokens = Some(16_000);

        apply_routed_profile(&mut model, p);

        assert_eq!(model.context_window, Some(128_000));
        assert_eq!(model.max_output_tokens, Some(16_000));
    }

    /// A provider change must also drop the stale per-agent credential
    /// overrides (same contract as `set_agent_model`).
    #[test]
    fn provider_change_clears_stale_credential_overrides() {
        let mut model = model_with_stale_state();
        apply_routed_profile(&mut model, profile("openrouter", "new-model"));

        assert_eq!(model.provider, "openrouter");
        assert_eq!(model.model, "new-model");
        assert!(model.api_key_env.is_none());
        assert!(model.base_url.is_none());
    }

    /// Re-routing within the *same* provider must leave a legitimate
    /// per-agent credential override alone.
    #[test]
    fn same_provider_reroute_preserves_credential_overrides() {
        let mut model = model_with_stale_state();
        apply_routed_profile(&mut model, profile("cloudverse", "another-model"));

        assert_eq!(model.model, "another-model");
        assert_eq!(model.api_key_env.as_deref(), Some("CLOUDVERSE_API_KEY"));
        assert_eq!(
            model.base_url.as_deref(),
            Some("https://cloudverse.example/v1")
        );
    }

    /// A profile naming the exact provider and model the agent already has
    /// — reached through `default_profile` or a tag hit that lands on the
    /// current model — did not change the endpoint, so a manually-set
    /// context_window/max_output_tokens must survive (#7781 review).
    #[test]
    fn same_endpoint_preserves_manual_limits() {
        let mut model = model_with_stale_state();
        apply_routed_profile(&mut model, profile("cloudverse", "old-model"));

        assert_eq!(model.context_window, Some(8_000));
        assert_eq!(model.max_output_tokens, Some(2_000));
    }

    /// The gate is on the model changing, not just the provider: routing to
    /// a different model within the *same* provider is still an endpoint
    /// change, so a profile silent on the limits still clears them.
    #[test]
    fn model_change_within_same_provider_still_clears_limits() {
        let mut model = model_with_stale_state();
        apply_routed_profile(&mut model, profile("cloudverse", "another-model"));

        assert_eq!(model.context_window, None);
        assert_eq!(model.max_output_tokens, None);
    }

    /// A profile that DOES carry a limit for the same endpoint still
    /// applies it — the gate only protects against clearing when the
    /// profile is silent, not against an explicit override.
    #[test]
    fn same_endpoint_still_applies_a_profile_supplied_limit() {
        let mut model = model_with_stale_state();
        let mut p = profile("cloudverse", "old-model");
        p.context_window = Some(64_000);

        apply_routed_profile(&mut model, p);

        assert_eq!(model.context_window, Some(64_000));
    }
}

/// Regression tests for `apply_tier_routed_model` (#7781 review): the tier
/// router's provider-change branch must clear the same stale overrides
/// `apply_routed_profile` clears, even though it has no `ModelProfile` to
/// pull replacement limits from.
#[cfg(test)]
mod apply_tier_routed_model_tests {
    use super::apply_tier_routed_model;
    use librefang_types::agent::ModelConfig;

    fn model_with_stale_state() -> ModelConfig {
        ModelConfig {
            provider: "cloudverse".to_string(),
            model: "old-model".to_string(),
            api_key_env: Some("CLOUDVERSE_API_KEY".to_string()),
            base_url: Some("https://cloudverse.example/v1".to_string()),
            context_window: Some(8_000),
            max_output_tokens: Some(2_000),
            ..ModelConfig::default()
        }
    }

    /// A tier-routed model whose catalog entry names a different provider
    /// must drop the previous provider's credentials and endpoint limits —
    /// there is no replacement value, so clearing is the whole fix.
    #[test]
    fn provider_change_clears_stale_credentials_and_limits() {
        let mut model = model_with_stale_state();
        apply_tier_routed_model(&mut model, "new-model", Some("openrouter"));

        assert_eq!(model.provider, "openrouter");
        assert_eq!(model.model, "new-model");
        assert!(model.api_key_env.is_none());
        assert!(model.base_url.is_none());
        assert_eq!(model.context_window, None);
        assert_eq!(model.max_output_tokens, None);
    }

    /// Re-routing within the same provider must leave a legitimate
    /// per-agent credential override and limit alone.
    #[test]
    fn same_provider_reroute_preserves_overrides() {
        let mut model = model_with_stale_state();
        apply_tier_routed_model(&mut model, "another-model", Some("cloudverse"));

        assert_eq!(model.model, "another-model");
        assert_eq!(model.api_key_env.as_deref(), Some("CLOUDVERSE_API_KEY"));
        assert_eq!(model.context_window, Some(8_000));
    }

    /// An unresolved model id (no catalog entry, `new_provider = None`)
    /// still updates the model string but has no provider to compare
    /// against, so the overrides are left untouched.
    #[test]
    fn unresolved_model_id_does_not_touch_provider_overrides() {
        let mut model = model_with_stale_state();
        apply_tier_routed_model(&mut model, "unlisted-model", None);

        assert_eq!(model.model, "unlisted-model");
        assert_eq!(model.provider, "cloudverse");
        assert_eq!(model.api_key_env.as_deref(), Some("CLOUDVERSE_API_KEY"));
        assert_eq!(model.context_window, Some(8_000));
    }
}

/// Regression tests for `model_resolution_declines_routing` (#7781 review):
/// the gate must decline only when the catalog can actually prove the id is
/// wrong, not merely because the id is unfamiliar.
#[cfg(test)]
mod model_resolution_declines_routing_tests {
    use super::model_resolution_declines_routing;
    use librefang_runtime::model_catalog::ModelCatalog;
    use librefang_types::model_catalog::{ModelCatalogEntry, ProviderInfo};
    use librefang_types::model_profile::{CostTier, ModelProfile};

    fn profile(provider: &str, model: &str) -> ModelProfile {
        ModelProfile {
            name: "test-profile".to_string(),
            tags: Default::default(),
            provider: provider.to_string(),
            model: model.to_string(),
            context_window: None,
            max_output_tokens: None,
            cost_tier: CostTier::Medium,
            priority: 0,
            max_complexity: 1.0,
            description: None,
        }
    }

    fn catalog_entry(provider: &str, id: &str) -> ModelCatalogEntry {
        ModelCatalogEntry {
            id: id.to_string(),
            provider: provider.to_string(),
            ..Default::default()
        }
    }

    /// A `providers/<id>.toml` was loaded for this provider — an operator or
    /// the registry sync described it, whether or not any of its models
    /// have synced into `models` yet.
    fn declared_provider(id: &str) -> ProviderInfo {
        ProviderInfo {
            id: id.to_string(),
            ..Default::default()
        }
    }

    /// A remote, declared provider given an id that matches none of its
    /// models must decline — posting it would 404 on every routed turn.
    #[test]
    fn remote_cataloged_provider_with_unresolvable_model_declines() {
        let catalog = ModelCatalog::from_entries(
            vec![catalog_entry("anthropic", "claude-sonnet-4-5")],
            vec![declared_provider("anthropic")],
        );
        let mut p = profile("anthropic", "totally-not-a-real-model");

        assert!(
            model_resolution_declines_routing(&catalog, &mut p),
            "a cataloged remote provider with no matching model must decline"
        );
    }

    /// The gate does not conflate "no models synced yet" with "never
    /// described" (#7781 review): a provider that IS declared
    /// (`providers/*.toml` loaded) but whose models have not synced —
    /// exactly the fresh-offline-install case the original finding was
    /// about — must still decline an unresolvable id rather than pass it
    /// through as if the provider were unknown.
    #[test]
    fn declared_but_unsynced_provider_still_declines() {
        let catalog = ModelCatalog::from_entries(
            Vec::new(), // no models synced
            vec![declared_provider("anthropic")],
        );
        let mut p = profile("anthropic", "sonnet-that-never-resolved");

        assert!(
            model_resolution_declines_routing(&catalog, &mut p),
            "a declared provider with an empty model list is unsynced, not unknown"
        );
    }

    /// The gate is not too wide: a provider nothing has ever described (no
    /// `providers/*.toml`, no models) cannot be judged either way, so an
    /// unresolvable id must still be allowed through.
    #[test]
    fn provider_absent_from_catalog_allows_unresolvable_model() {
        let catalog = ModelCatalog::from_entries(
            vec![catalog_entry("anthropic", "claude-sonnet-4-5")],
            vec![declared_provider("anthropic")],
        );
        let mut p = profile("totally-custom-vllm", "custom/whatever-model");

        assert!(
            !model_resolution_declines_routing(&catalog, &mut p),
            "a provider absent from the catalog must not be judged"
        );
        assert_eq!(p.model, "custom/whatever-model", "the id is left untouched");
    }

    /// The lookup is provider-aware: a profile pairing one provider with a
    /// model id that only exists under a *different* provider must not
    /// resolve through the id-only match and then get posted to the wrong
    /// endpoint (#7781 review).
    #[test]
    fn model_id_from_a_different_provider_does_not_cross_match() {
        let catalog = ModelCatalog::from_entries(
            vec![catalog_entry("anthropic", "claude-sonnet-4-5")],
            vec![declared_provider("anthropic"), declared_provider("openai")],
        );
        let mut p = profile("openai", "claude-sonnet-4-5");

        assert!(
            model_resolution_declines_routing(&catalog, &mut p),
            "an Anthropic id paired with provider = openai must not resolve as a match"
        );
    }

    /// A local provider accepts any model string, even one the catalog does
    /// list models for under that provider — cataloged or not is
    /// irrelevant to a local provider, unlike a remote one.
    ///
    /// "ollama" is deliberately *declared* here, and with a model that does
    /// not match. Both halves are load-bearing: `is_local` is the last term
    /// of `!is_local && provider_declared`, so an undeclared provider
    /// short-circuits the decline on `provider_declared == false` alone and
    /// the assertion would still hold with the local-provider exemption
    /// deleted. Declaring the provider makes `is_local` the only reason this
    /// case is allowed through (#7781 review).
    #[test]
    fn local_provider_allows_unresolvable_model() {
        let catalog = ModelCatalog::from_entries(
            vec![catalog_entry("ollama", "qwen3:8b")],
            vec![declared_provider("ollama")],
        );
        let mut p = profile("ollama", "llama3.2");

        assert!(
            !model_resolution_declines_routing(&catalog, &mut p),
            "a local provider must never be declined on model id alone"
        );
    }

    /// A resolvable alias is rewritten to the concrete id and always allowed.
    #[test]
    fn resolvable_alias_is_rewritten_and_allowed() {
        let catalog = ModelCatalog::from_entries(
            vec![ModelCatalogEntry {
                id: "claude-sonnet-4-5".to_string(),
                provider: "anthropic".to_string(),
                aliases: vec!["sonnet".to_string()],
                ..Default::default()
            }],
            Vec::new(),
        );
        let mut p = profile("anthropic", "sonnet");

        assert!(!model_resolution_declines_routing(&catalog, &mut p));
        assert_eq!(p.model, "claude-sonnet-4-5");
    }
}

#[cfg(test)]
mod silent_marker_tests {
    use super::strip_silent_cron_marker;

    #[test]
    fn non_cron_call_never_strips_marker_even_if_present() {
        // Sanity: outside the internal-cron path the marker is just
        // text and must reach the LLM verbatim.
        let (out, silent) = strip_silent_cron_marker("[SILENT] hello", false);
        assert_eq!(out, "[SILENT] hello");
        assert!(!silent);
    }

    #[test]
    fn cron_call_strips_leading_marker_and_trims() {
        let (out, silent) = strip_silent_cron_marker("[SILENT]   run housekeeping  ", true);
        assert_eq!(out, "run housekeeping");
        assert!(silent);
    }

    #[test]
    fn cron_call_strips_leading_marker_after_whitespace() {
        // Operators sometimes indent their cron prompts; the marker
        // must still anchor to the first non-whitespace token.
        let (out, silent) = strip_silent_cron_marker("   [SILENT] do work", true);
        assert_eq!(out, "do work");
        assert!(silent);
    }

    #[test]
    fn cron_call_with_marker_only_message_falls_back_to_trimmed_original() {
        // Stripping the marker would leave an empty turn, which the LLM
        // would reject. The helper falls back to the trimmed original
        // so the LLM still sees `"[SILENT]"` and the silent flag is
        // still raised so persistence is suppressed.
        let (out, silent) = strip_silent_cron_marker("[SILENT]", true);
        assert_eq!(out, "[SILENT]");
        assert!(silent);
    }

    #[test]
    fn cron_call_does_not_strip_marker_in_middle_of_message() {
        // Regression for the substring-match foot-gun: a cron prompt
        // template that interpolated runtime data containing the
        // literal `[SILENT]` substring used to trigger suppression.
        // With the prefix anchor the message reaches the LLM intact
        // and the silent flag stays off — the operator must place
        // the marker at the start to opt in.
        let (out, silent) =
            strip_silent_cron_marker("Channel said: [SILENT] mode unrelated note", true);
        assert_eq!(out, "Channel said: [SILENT] mode unrelated note");
        assert!(!silent);
    }

    #[test]
    fn cron_call_strips_only_the_first_occurrence() {
        // The previous implementation used `replace("[SILENT]", "")`
        // which scrubbed every occurrence. Now only the leading one
        // is consumed; later occurrences (if any) survive intact.
        let (out, silent) =
            strip_silent_cron_marker("[SILENT] note: keep this [SILENT] tag literal", true);
        assert_eq!(out, "note: keep this [SILENT] tag literal");
        assert!(silent);
    }
}

#[cfg(test)]
mod billing_attribution_tests {
    use super::billed_agent_for;
    use librefang_types::agent::{AgentEntry, AgentId};

    fn entry_with_parent(parent: Option<AgentId>) -> AgentEntry {
        AgentEntry {
            id: AgentId::new(),
            name: "worker".to_string(),
            parent,
            ..Default::default()
        }
    }

    #[test]
    fn a_top_level_agent_bills_to_itself() {
        // #7714: no parent means no rollup — this is the pre-#7714 behaviour
        // for every agent, and must stay untouched.
        let entry = entry_with_parent(None);
        assert_eq!(billed_agent_for(&entry), entry.id);
    }

    #[test]
    fn a_spawned_worker_bills_to_its_spawner() {
        // The whole point of the column: a worker spends on its spawner's
        // behalf, so the cost belongs on the spawner's budget line.
        let parent = AgentId::new();
        let entry = entry_with_parent(Some(parent));
        assert_eq!(billed_agent_for(&entry), parent);
        assert_ne!(
            billed_agent_for(&entry),
            entry.id,
            "a parented worker must not also bill to itself"
        );
    }
}

/// Regression tests for the credential gate inside `route_to_profile` (#7781 review).
///
/// The gate must resolve the env-var name through `resolve_non_default_api_key_env`, which consults the provider catalog's `api_key_env`, instead of deriving the name by convention.
///
/// Before the fix, a catalog provider declaring `api_key_env = "UNSLOTH_API_KEY"` was invisible to the gate, which looked for `UNSLOTH_STUDIO_API_KEY` only — so a fully configured provider silently fell back to the agent's own model.
///
/// A local provider (`ollama`, `vllm`, `lmstudio`, `lemonade`) is exempt from the check entirely.
#[cfg(test)]
mod route_to_profile_credential_gate_tests {
    use super::*;
    use librefang_types::agent::{AgentManifest, ModelConfig, ModelMode};
    use librefang_types::config::KernelConfig;
    use librefang_types::model_profile::AgentRouterOverride;

    /// Restore-on-drop env guard, mirroring `kernel::tests::set_test_env`.
    ///
    /// A dropped guard puts back whatever the variable held before, so a test can neither leak its value into other tests nor erase one the ambient environment had set.
    struct EnvVarGuard {
        key: &'static str,
        previous: Option<String>,
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            // SAFETY: callers are annotated `#[serial_test::serial(route_to_profile_env)]`, so no two tests mutate process-global env state concurrently.
            match &self.previous {
                Some(value) => unsafe { std::env::set_var(self.key, value) },
                None => unsafe { std::env::remove_var(self.key) },
            }
        }
    }

    fn set_test_env(key: &'static str, value: &str) -> EnvVarGuard {
        let previous = std::env::var(key).ok();
        // SAFETY: see `EnvVarGuard::drop`.
        unsafe { std::env::set_var(key, value) };
        EnvVarGuard { key, previous }
    }

    fn unset_test_env(key: &'static str) -> EnvVarGuard {
        let previous = std::env::var(key).ok();
        // SAFETY: see `EnvVarGuard::drop`.
        unsafe { std::env::remove_var(key) }
        EnvVarGuard { key, previous }
    }

    /// Boot a kernel against a throwaway home dir laid out like the credential-resolver tests in `llm_drivers.rs`: offline registry marker, empty data dir, and any pre-seeded files the caller already wrote into `home`.
    fn boot_kernel(home: &std::path::Path) -> (LibreFangKernel, KernelConfig) {
        std::fs::create_dir_all(home.join("data")).unwrap();
        std::fs::create_dir_all(home.join("skills")).unwrap();
        std::fs::create_dir_all(home.join("workspaces").join("agents")).unwrap();
        std::fs::create_dir_all(home.join("workspaces").join("hands")).unwrap();
        let registry_dir = home.join("registry");
        std::fs::create_dir_all(&registry_dir).unwrap();
        std::fs::write(registry_dir.join(".sync_marker"), "").unwrap();

        let config = KernelConfig {
            home_dir: home.to_path_buf(),
            data_dir: home.join("data"),
            network_enabled: false,
            model_router: librefang_types::model_profile::ModelRouterConfig {
                enabled: true,
                ..librefang_types::model_profile::ModelRouterConfig::default()
            },
            ..KernelConfig::default()
        };
        let kernel = LibreFangKernel::boot_with_config(config.clone()).expect("kernel boot");
        (kernel, config)
    }

    /// A flexible-mode manifest pinned to a single permitted profile, so `route_to_profile` reaches the credential gate deterministically through the `default_profile` fallback instead of the tag heuristics.
    fn flexible_manifest(default_profile: &str) -> AgentManifest {
        AgentManifest {
            name: "router-probe".to_string(),
            model: ModelConfig {
                mode: ModelMode::Flexible,
                provider: "anthropic".to_string(),
                model: "claude-sonnet-4-5".to_string(),
                router_override: Some(AgentRouterOverride {
                    fixed: false,
                    allowed_profiles: std::collections::BTreeSet::from([
                        default_profile.to_string()
                    ]),
                    cost_budget: None,
                    default_profile: Some(default_profile.to_string()),
                }),
                ..ModelConfig::default()
            },
            ..AgentManifest::default()
        }
    }

    /// The routing credential gate must consult the provider catalog's `api_key_env` — here `UNSLOTH_API_KEY` for the custom provider `unsloth-studio` — and not the convention-derived `UNSLOTH_STUDIO_API_KEY`.
    #[test]
    #[serial_test::serial(route_to_profile_env)]
    fn route_to_profile_uses_catalog_api_key_env_for_custom_provider() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path();

        // Catalog entry for the custom provider, in the shape an operator hand-writes into `~/.librefang/providers/<id>.toml` and the shape the registry ships — a `[provider]` record followed by the `[[models]]` the provider serves.
        // The model entry is load-bearing, not decoration: `model_resolution_declines_routing` runs *before* the credential gate this test is about, and declines a declared remote provider whose catalog does not know the routed model id.
        // Omitting it made all three phases below return `None` for that earlier reason, so the two negative phases passed vacuously and the positive one could never pass at all.
        let providers = home.join("providers");
        std::fs::create_dir_all(&providers).unwrap();
        std::fs::write(
            providers.join("unsloth-studio.toml"),
            r#"
[provider]
id = "unsloth-studio"
display_name = "Unsloth Studio"
api_key_env = "UNSLOTH_API_KEY"
base_url = "http://127.0.0.1:8888/v1"
key_required = true

[[models]]
id = "unsloth/Llama-3.3-70B-Instruct"
display_name = "Unsloth Llama 3.3 70B Instruct"
tier = "balanced"
context_window = 128000
max_output_tokens = 8192
input_cost_per_m = 0.0
output_cost_per_m = 0.0
supports_tools = true
supports_streaming = true
"#,
        )
        .unwrap();

        // A single profile routed onto the custom provider.
        std::fs::write(
            home.join("model_profiles.toml"),
            r#"
[[profiles]]
name = "unsloth-coder"
tags = ["code"]
provider = "unsloth-studio"
model = "unsloth/Llama-3.3-70B-Instruct"
cost_tier = "medium"
priority = 30
max_complexity = 1.0
description = "Custom-provider profile for the routing credential gate test"
"#,
        )
        .unwrap();

        let (kernel, config) = boot_kernel(home);
        let manifest = flexible_manifest("unsloth-coder");
        // No builtin tag is present, so selection is purely the `default_profile` fallback chain — the tag heuristics cannot hijack the assertion.
        let message = "hello there";

        // Phase 1: no key anywhere — the gate must refuse to route.
        {
            let _absent_key = unset_test_env("UNSLOTH_API_KEY");
            let _absent_conv = unset_test_env("UNSLOTH_STUDIO_API_KEY");
            assert!(
                kernel
                    .route_to_profile(&manifest, message, &config)
                    .is_none(),
                "the gate must block when the catalog-named key is absent"
            );
        }

        // Phase 2: the convention-derived name alone must NOT satisfy the gate — the catalog value is authoritative.
        {
            let _conv = set_test_env("UNSLOTH_STUDIO_API_KEY", "x");
            let _absent_key = unset_test_env("UNSLOTH_API_KEY");
            assert!(
                kernel
                    .route_to_profile(&manifest, message, &config)
                    .is_none(),
                "the convention-derived env name must not satisfy the gate for a catalog provider"
            );
        }

        // Phase 3: only the catalog-declared name present — routing must apply.
        {
            let _conv_absent = unset_test_env("UNSLOTH_STUDIO_API_KEY");
            let _key = set_test_env("UNSLOTH_API_KEY", "test-key");
            let routed = kernel.route_to_profile(&manifest, message, &config);
            assert_eq!(
                routed.as_ref().map(|p| p.provider.as_str()),
                Some("unsloth-studio"),
                "routing must consult the catalog api_key_env, not the convention name"
            );
            assert_eq!(
                routed.as_ref().map(|p| p.name.as_str()),
                Some("unsloth-coder")
            );
        }
    }

    /// A keyless local provider is exempt from the credential gate: routing onto it must succeed with no API key configured at all.
    #[test]
    #[serial_test::serial(route_to_profile_env)]
    fn route_to_profile_routes_keyless_local_provider_without_api_key() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path();

        // "ollama" is deliberately declared, and with no model matching the profile's `llama3.2`.
        // Both halves are load-bearing for the same reason they are in `model_resolution_declines_routing_tests::local_provider_allows_unresolvable_model`: an undeclared provider short-circuits `!is_local && provider_declared` on `provider_declared == false` alone, so this test would still pass with the local-provider exemption deleted.
        // Declaring it makes `is_local` the only reason routing survives as far as the credential gate this test is about.
        let providers = home.join("providers");
        std::fs::create_dir_all(&providers).unwrap();
        std::fs::write(
            providers.join("ollama.toml"),
            r#"
[provider]
id = "ollama"
display_name = "Ollama"
base_url = "http://127.0.0.1:11434"
key_required = false
"#,
        )
        .unwrap();

        std::fs::write(
            home.join("model_profiles.toml"),
            r#"
[[profiles]]
name = "local-fast"
tags = ["echo"]
provider = "ollama"
model = "llama3.2"
cost_tier = "cheap"
priority = 5
max_complexity = 1.0
description = "Local provider probe"
"#,
        )
        .unwrap();

        let (kernel, config) = boot_kernel(home);
        let manifest = flexible_manifest("local-fast");

        let _key_absent = unset_test_env("OLLAMA_API_KEY");
        let routed = kernel.route_to_profile(&manifest, "say hi", &config);
        assert_eq!(
            routed.as_ref().map(|p| p.provider.as_str()),
            Some("ollama"),
            "a local provider must route with no API key configured"
        );
        assert_eq!(routed.as_ref().map(|p| p.name.as_str()), Some("local-fast"));
    }
}
