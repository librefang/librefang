//! `KernelApi` — the trait surface consumed by the HTTP API layer (#3566).
//!
//! ## Why this exists
//!
//! `librefang-api` historically held `Arc<LibreFangKernel>` in `AppState`,
//! which means every public inherent method on the kernel struct was
//! automatically part of the HTTP layer's coupling surface. Renaming any
//! kernel internal forced edits in `routes/`, the API layer could not be
//! versioned independently of the kernel, and route tests could not stub
//! the kernel without dragging the whole runtime along.
//!
//! `KernelApi` is the *single explicit contract* between the API and the
//! kernel. `AppState.kernel` is `Arc<dyn KernelApi>`; routes call methods
//! through this trait. The trait is the only place where the API↔kernel
//! coupling is permitted, so widening it is an explicit choice rather than
//! an accidental side-effect of adding a method on `LibreFangKernel`.
//!
//! Distinction from [`crate::kernel_handle`]: that crate exposes
//! kernel-ops needed by the *runtime* (so an agent loop can call back
//! into the kernel without a circular crate dep). `KernelApi` is the
//! analogous trait for the *HTTP layer*. The two trait surfaces overlap
//! conceptually but their scopes diverge — the runtime cares about
//! agent/memory/task primitives, while the API cares about admin /
//! observability surface (audit, config, MCP wiring, hot-reload, …).

// `register_trigger_with_target` and `send_message_with_incognito` mirror
// the kernel-inherent signatures verbatim — both already exceed clippy's
// 7-arg threshold on the kernel side. Splitting the trait method into a
// builder would diverge the trait surface from the inherent surface and
// break the "trait is a thin facade" invariant of #3566. Per-method
// `#[allow(clippy::too_many_arguments)]` is applied at each call site
// rather than as a module-level blanket so unrelated methods that
// accidentally creep over 7 args still trip the lint.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use librefang_types::agent::{
    AgentId, AgentManifest, ResetScope, RunningSessionSnapshot, SessionId,
};
use librefang_types::error::LibreFangResult;

use crate::approval::ApprovalManager;
use crate::audit::AuditLog;
use crate::auth::AuthManager;
use crate::auto_dream::{AbortOutcome, AutoDreamStatus};
use crate::config_reload::ReloadPlan;
use crate::cron::CronScheduler;
use crate::error::{KernelError, KernelResult};
use crate::event_bus::EventBus;
use crate::inbox::InboxStatus;
use crate::kernel_handle::KernelHandle;
use crate::pairing::PairingManager;
use crate::registry::AgentRegistry;
use crate::scheduler::AgentScheduler;
use crate::session_lifecycle::SessionLifecycleBus;
use crate::session_stream_hub::SessionStreamHub;
use crate::supervisor::Supervisor;
use crate::trajectory::TrajectoryBundle;
use crate::triggers::{Trigger, TriggerId, TriggerMatch, TriggerPattern};
use crate::workflow::WorkflowEngine;
use crate::DeliveryTracker;
use crate::LibreFangKernel;

use librefang_kernel_metering::MeteringEngine;
use librefang_memory::MemorySubstrate;
use librefang_types::config::{AgentBinding, BudgetConfig, KernelConfig};
use librefang_types::tool::ToolDefinition;

/// HTTP-API-facing kernel trait.
///
/// `AppState.kernel` is `Arc<dyn KernelApi>`. Routes interact with the
/// kernel exclusively through this trait — there is no `state.kernel.X`
/// path that bypasses it.
///
/// Extends [`KernelHandle`] (the runtime-facing super-trait that bundles
/// every role trait) so `Arc<dyn KernelApi>` can upcast to
/// `Arc<dyn KernelHandle>` (and to any individual role trait) for the
/// runtime-call paths the dashboard uses (e.g. proxying task-board /
/// channel-send / approval-resolve through the same kernel object).
#[async_trait]
pub trait KernelApi: KernelHandle + Send + Sync {
    // ====================================================================
    // Subsystem accessors — return refs/handles to internal subsystems.
    // ====================================================================

    fn agent_registry(&self) -> &AgentRegistry;
    fn agent_identities(&self) -> &Arc<crate::agent_identity_registry::AgentIdentityRegistry>;
    fn approvals(&self) -> &ApprovalManager;
    fn audit(&self) -> &Arc<AuditLog>;
    fn auth_manager(&self) -> &AuthManager;
    fn browser(&self) -> &librefang_runtime::browser::BrowserManager;
    fn cron(&self) -> &CronScheduler;
    fn delivery(&self) -> &DeliveryTracker;
    fn event_bus_ref(&self) -> &EventBus;
    fn hands(&self) -> &librefang_hands::registry::HandRegistry;
    fn home_dir(&self) -> &Path;
    /// Path of the `config.toml` this daemon loaded — see [`LibreFangKernel::config_path`].
    fn config_path(&self) -> &Path;
    /// What the deployment's provisioning tree owns right now, with per-resource drift (#6695).
    fn provisioning_status(&self) -> crate::provisioning::ProvisioningStatus;
    /// Provenance for one provisioned resource, or `None` when it is runtime-owned.
    ///
    /// The lookup every resource write guard performs, so it reads an in-memory snapshot and never touches the filesystem.
    fn provisioned_resource(
        &self,
        kind: crate::provisioning::ResourceKind,
        name: &str,
    ) -> Option<crate::provisioning::ResourceProvenance>;
    fn media(&self) -> &librefang_runtime::media_understanding::MediaEngine;
    fn media_drivers(&self) -> &librefang_runtime::media::MediaDriverCache;
    fn memory_substrate(&self) -> &Arc<MemorySubstrate>;

    /// Effective session a send would land in, resolved exactly as the send
    /// path resolves it (`session_mode`, sender context, explicit override).
    ///
    /// Surfaces that must act per conversation before dispatching — the turn
    /// queue gate is the first — read the lane through this instead of
    /// re-deriving it from the manifest, so the gate and the turn cannot
    /// disagree about which session a message belongs to.
    fn dispatch_session_id(
        &self,
        agent_id: librefang_types::agent::AgentId,
        sender_context: Option<&librefang_channels::types::SenderContext>,
        session_mode_override: Option<librefang_types::agent::SessionMode>,
        session_id_override: Option<librefang_types::agent::SessionId>,
    ) -> Option<librefang_types::agent::SessionId>;

    /// Whether a turn is running right now for this `(agent, session)`, probing the lock a send with `session_scoped` would take.
    fn turn_in_flight(
        &self,
        agent_id: librefang_types::agent::AgentId,
        session_id: librefang_types::agent::SessionId,
        session_scoped: bool,
    ) -> bool;

    /// Start draining a lane that was paused (or whose runner exited).
    fn nudge_turn_queue(
        &self,
        agent_id: librefang_types::agent::AgentId,
        session_id: librefang_types::agent::SessionId,
    );
    fn metering_ref(&self) -> &Arc<MeteringEngine>;
    fn pairing_ref(&self) -> &PairingManager;
    fn proactive_memory_store(&self) -> Option<&Arc<librefang_memory::ProactiveMemoryStore>>;
    /// What boot actually wired memory extraction to (#7828 follow-up).
    ///
    /// Reporting surfaces read this instead of re-deriving "which model
    /// extracts memories" from `config_ref()`. A re-derivation names the
    /// configured model even when no LLM is running at all — the store was
    /// never built, a sidecar took over, or the driver failed to build and
    /// extraction dropped to substring matching — which is precisely the class
    /// of silent divergence the feature exists to surface.
    ///
    /// `None` only if boot never reached the proactive-memory step.
    fn extraction_model_resolution(
        &self,
    ) -> Option<&crate::kernel::subsystems::memory::MemoryExtractionResolution>;
    fn processes(&self) -> &Arc<librefang_runtime::process_manager::ProcessManager>;
    fn process_registry(&self) -> &Arc<librefang_runtime::process_registry::ProcessRegistry>;
    fn scheduler_ref(&self) -> &AgentScheduler;
    fn session_lifecycle_bus(&self) -> Arc<SessionLifecycleBus>;
    fn session_stream_hub(&self) -> Arc<SessionStreamHub>;
    fn supervisor_ref(&self) -> &Supervisor;
    fn templates(&self) -> &crate::workflow::WorkflowTemplateRegistry;
    fn tts(&self) -> &librefang_runtime::tts::TtsEngine;
    fn web_tools(&self) -> &librefang_runtime::web_search::WebToolsContext;
    fn workflow_engine(&self) -> &WorkflowEngine;

    // ====================================================================
    // Workflow step agent resolution (#7712)
    // ====================================================================

    /// Resolve a workflow step's agent reference for a real run, returning
    /// `(agent id, agent name, inherit_parent_context)`.
    ///
    /// Every workflow driver in the API layer routes through this rather than
    /// re-implementing the `match` over [`StepAgent`]: the variants are a
    /// kernel-side policy (in particular `ByType`'s find-or-spawn, which the
    /// API layer has no way to perform), and a driver carrying its own copy
    /// silently reports "agent not found" for any variant it has not been
    /// taught about.
    fn resolve_step_agent(
        &self,
        agent_ref: &crate::workflow::StepAgent,
    ) -> Option<(AgentId, String, bool)>;

    /// Resolve a workflow step's agent reference **without** side effects,
    /// for dry runs and previews.
    ///
    /// Identical to [`Self::resolve_step_agent`] except that a `type`
    /// reference with no registered instance is previewed from its template
    /// instead of spawned — a dry run is documented as side-effect free.
    fn preview_step_agent(
        &self,
        agent_ref: &crate::workflow::StepAgent,
    ) -> Option<(AgentId, String, bool)>;

    // ====================================================================
    // Autonomous goal runner (#5744)
    // ====================================================================

    /// Start a long-horizon autonomous run driving `agent_id` toward
    /// `goal_id`. `max_iterations` bounds the run (default
    /// [`librefang_types::goal::DEFAULT_GOAL_MAX_ITERATIONS`]).
    ///
    /// `loop_engineering` opts the run into the verifier gate and the
    /// evaluator; the three arguments after it are inert without it.
    #[allow(clippy::too_many_arguments)]
    fn start_goal_run(
        &self,
        goal_id: librefang_types::goal::GoalId,
        agent_id: AgentId,
        max_iterations: Option<u32>,
        loop_engineering: bool,
        verify_agent_id: Option<AgentId>,
        verify_max_retries: Option<u32>,
        evaluator_model: Option<String>,
    ) -> crate::goal_runner::GoalRunStart;
    /// Stop an active goal run. Returns whether a run was stopped.
    fn stop_goal_run(&self, goal_id: librefang_types::goal::GoalId) -> bool;
    /// Stop an active goal run from a caller that has already written the goal
    /// document, barring the iteration in flight from writing over it.
    ///
    /// See [`LibreFangKernel::goal_run_stop_after_goal_write`].
    fn stop_goal_run_after_goal_write(&self, goal_id: librefang_types::goal::GoalId) -> bool;
    /// Pause an active goal run, checkpointing progress for a later resume.
    fn pause_goal_run(&self, goal_id: librefang_types::goal::GoalId) -> bool;
    /// Resume a goal run from its pause checkpoint.
    ///
    /// Takes the same loop-engineering arguments as [`Self::start_goal_run`]:
    /// the checkpoint records the run's progress, not its verifier
    /// configuration, so a resume that did not carry them would silently drop
    /// the gate the operator configured on the goal.
    #[allow(clippy::too_many_arguments)]
    fn resume_goal_run(
        &self,
        goal_id: librefang_types::goal::GoalId,
        agent_id: AgentId,
        max_iterations: Option<u32>,
        loop_engineering: bool,
        verify_agent_id: Option<AgentId>,
        verify_max_retries: Option<u32>,
        evaluator_model: Option<String>,
    ) -> crate::goal_runner::GoalRunStart;
    /// Snapshot the observable state of a goal's run, if one is active.
    fn goal_run_state(
        &self,
        goal_id: librefang_types::goal::GoalId,
    ) -> Option<librefang_types::goal::GoalRunState>;

    // `*_ref` accessors that expose internal state for mutation. These are
    // necessary for routes that need to read or mutate live kernel state
    // (model catalog, MCP wiring, event bus, …).
    fn command_queue_ref(&self) -> &librefang_runtime::command_lane::CommandQueue;
    fn config_ref(&self) -> arc_swap::Guard<Arc<KernelConfig>>;
    fn config_snapshot(&self) -> Arc<KernelConfig>;
    fn context_engine_ref(&self) -> Option<&dyn librefang_runtime::context_engine::ContextEngine>;
    fn default_model_override_ref(
        &self,
    ) -> &std::sync::RwLock<Option<librefang_types::config::DefaultModelConfig>>;
    fn mcp_auth_states_ref(&self) -> &librefang_runtime::mcp_oauth::McpAuthStates;
    fn mcp_connections_ref(
        &self,
    ) -> &tokio::sync::Mutex<Vec<librefang_runtime::mcp::McpConnection>>;
    fn mcp_tools_ref(&self) -> &std::sync::Mutex<Vec<ToolDefinition>>;
    fn model_catalog_ref(
        &self,
    ) -> &arc_swap::ArcSwap<librefang_runtime::model_catalog::ModelCatalog>;
    fn oauth_provider_ref(
        &self,
    ) -> Arc<dyn librefang_runtime::mcp_oauth::McpOAuthProvider + Send + Sync>;
    fn peer_node_ref(&self) -> Option<&Arc<librefang_wire::PeerNode>>;
    fn peer_registry_ref(&self) -> Option<&librefang_wire::PeerRegistry>;
    fn skill_registry_ref(&self) -> &std::sync::RwLock<librefang_skills::registry::SkillRegistry>;

    /// Per-provider credential-pool snapshots, sorted by provider name.
    ///
    /// Backs the `GET /api/credential-pools` HTTP endpoint and the
    /// `librefang auth pool list` CLI command. The returned snapshots are
    /// redacted (no raw API keys). See issue #4965.
    fn credential_pool_summaries(
        &self,
    ) -> std::collections::BTreeMap<String, crate::kernel::subsystems::llm::CredentialPoolSummary>;

    // ====================================================================
    // Config / lifecycle
    // ====================================================================

    fn budget_config(&self) -> BudgetConfig;
    /// Mutate the live budget config in-place. The closure is called under
    /// the kernel's internal lock; keep it short and side-effect-free
    /// outside of `BudgetConfig` mutation.
    fn update_budget_config(&self, f: &dyn Fn(&mut BudgetConfig));
    fn shutdown(&self);
    fn clear_driver_cache(&self);
    fn relocate_legacy_agent_dirs(&self);
    fn validate_config_for_reload(&self, config: &KernelConfig) -> Result<(), Vec<String>>;
    async fn reload_config(&self) -> Result<ReloadPlan, String>;

    // ====================================================================
    // Vault — sensitive secret read/write/recovery.
    // ====================================================================

    fn vault_get(&self, key: &str) -> Option<String>;
    fn vault_set(&self, key: &str, value: &str) -> Result<(), String>;
    fn vault_remove(&self, key: &str) -> Result<bool, String>;
    fn vault_redeem_recovery_code(&self, code: &str) -> Result<bool, String>;

    // ====================================================================
    // Per-user LLM provider credentials (#6460).
    //
    // These forward to the inherent `LibreFangKernel` methods in
    // `user_provider_credentials.rs`. Only the write / list / remove half
    // is exposed here — the plaintext getter (`get_user_provider_key`) is
    // deliberately kept `pub(crate)` on the concrete kernel and is NOT on
    // this trait, so the HTTP layer can never read a stored key back out.
    // ====================================================================

    fn set_user_provider_key(
        &self,
        user_id: librefang_types::agent::UserId,
        provider: &str,
        api_key: &str,
    ) -> Result<(), String>;
    fn remove_user_provider_key(
        &self,
        user_id: librefang_types::agent::UserId,
        provider: &str,
    ) -> Result<bool, String>;
    fn list_user_provider_keys(&self, user_id: librefang_types::agent::UserId) -> Vec<String>;

    // ====================================================================
    // MCP install façade — routes through the kernel's cached vault and
    // catalog so HTTP request handlers don't open vault.enc and run the
    // unlock-time Argon2id KDF on every install request (#3598). The trait
    // exposes the high-level installer; the underlying `vault_handle` stays
    // an inherent method to keep the trait surface small.
    //
    // Both halves of the return type are `librefang-types`-owned
    // (`IntegrationOutcome` / `IntegrationError`), not the extensions-crate
    // `InstallResult` / `ExtensionResult`, so a mock / alternate kernel can
    // implement this trait without depending on `librefang-extensions` at all.
    // The real kernel impl converts via the `From<InstallResult>` /
    // `From<ExtensionError>` bridges defined in that crate. The remaining
    // extension-typed surfaces on other `KernelApi` methods are tracked under
    // the broader kernel-depends-on-extensions refactor.
    // ====================================================================

    fn install_integration(
        &self,
        template_id: &str,
        provided_keys: &std::collections::HashMap<String, String>,
    ) -> Result<
        librefang_types::integration::IntegrationOutcome,
        librefang_types::integration::IntegrationError,
    >;

    // ====================================================================
    // Inbox / auto-dream observability
    // ====================================================================

    fn inbox_status(&self) -> InboxStatus;
    async fn auto_dream_status(&self) -> AutoDreamStatus;
    async fn auto_dream_abort(&self, agent_id: AgentId) -> AbortOutcome;
    fn auto_dream_set_enabled(&self, agent_id: AgentId, enabled: bool) -> LibreFangResult<()>;

    // ====================================================================
    // Agent lifecycle / sessions
    // ====================================================================

    /// Spawn a new agent from an already-parsed [`AgentManifest`]. Distinct
    /// from `AgentControl::spawn_agent` (which takes a TOML string and is
    /// the runtime-side variant) — routes parse the manifest before calling
    /// in so they can return validation errors with line/col info.
    fn spawn_agent_typed(&self, manifest: AgentManifest) -> KernelResult<AgentId>;
    /// Kill an agent by typed [`AgentId`]. Distinct from
    /// `AgentControl::kill_agent` (which takes a `&str`) — routes already
    /// hold a typed id and we don't want to round-trip through string
    /// parsing.
    fn kill_agent_typed(&self, agent_id: AgentId) -> KernelResult<()>;
    fn kill_agent_with_purge(&self, agent_id: AgentId, purge_identity: bool) -> KernelResult<()>;
    fn stop_agent_run(&self, agent_id: AgentId) -> KernelResult<bool>;
    fn stop_session_run(&self, agent_id: AgentId, session_id: SessionId) -> KernelResult<bool>;
    fn suspend_agent(&self, agent_id: AgentId) -> KernelResult<()>;
    fn resume_agent(&self, agent_id: AgentId) -> KernelResult<()>;
    /// Compact the agent's canonical session. `force = true` bypasses the
    /// message/token threshold gates (user-initiated `/compact`); `force =
    /// false` applies the normal auto-compaction guard.
    async fn compact_agent_session(&self, agent_id: AgentId, force: bool) -> KernelResult<String>;
    /// Compact a specific session id; channel `/compact` calls this with the
    /// per-channel session so it doesn't accidentally summarise the agent's
    /// registry-pointer session (#4868). `force = true` bypasses threshold
    /// gates for user-initiated compaction.
    async fn compact_agent_session_with_id(
        &self,
        agent_id: AgentId,
        session_id: Option<SessionId>,
        force: bool,
    ) -> KernelResult<String>;
    /// Reset an agent's session(s). See [`ResetScope`] for the agent-wide vs.
    /// per-session split (#4868). Async because it acquires the same
    /// per-agent / per-session message lock that `send_message_full` holds,
    /// to serialize against in-flight turns.
    async fn reset_session(&self, agent_id: AgentId, scope: ResetScope) -> KernelResult<usize>;
    /// Hard-reboot an agent's session(s) — no summary saved. See
    /// [`ResetScope`] for the agent-wide vs. per-session split (#4868).
    async fn reboot_session(&self, agent_id: AgentId, scope: ResetScope) -> KernelResult<usize>;
    async fn clear_agent_history(&self, agent_id: AgentId) -> KernelResult<()>;
    /// Delete a single session by id, cascading to every descendant
    /// session, and any process-local side-state keyed on the ids removed
    /// (currently the per-session `file_read_tracker` bucket — see
    /// `librefang_runtime::file_read_tracker::forget_session`). Use this in
    /// preference to calling `memory_substrate().delete_session(...)`
    /// directly so the side-state map does not leak across the daemon's
    /// lifetime. Returns every session id actually removed.
    async fn delete_session(&self, session_id: SessionId) -> KernelResult<Vec<SessionId>>;
    /// Run the `[session] retention_days` policy, dropping process-local state for every session removed. Returns the count removed.
    fn prune_expired_sessions(&self, retention_days: u32) -> KernelResult<u64>;
    /// Run the `[session] max_sessions_per_agent` policy, dropping process-local state for every session removed. Returns the count removed.
    fn prune_excess_sessions(&self, max_per_agent: u32) -> KernelResult<u64>;
    fn list_agent_sessions(&self, agent_id: AgentId) -> KernelResult<Vec<serde_json::Value>>;
    fn create_agent_session(
        &self,
        agent_id: AgentId,
        label: Option<&str>,
    ) -> KernelResult<serde_json::Value>;
    fn switch_agent_session(&self, agent_id: AgentId, session_id: SessionId) -> KernelResult<()>;
    fn export_session(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
    ) -> KernelResult<librefang_memory::session::SessionExport>;
    fn import_session(
        &self,
        agent_id: AgentId,
        export: librefang_memory::session::SessionExport,
    ) -> KernelResult<SessionId>;
    fn export_session_trajectory(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
    ) -> KernelResult<TrajectoryBundle>;
    /// Persist an agent's manifest to `agent.toml` and record the write in its version history under `change_source` (the call site's own tag for what changed).
    /// See [`LibreFangKernel::persist_manifest_to_disk`].
    fn persist_manifest_to_disk(&self, agent_id: AgentId, change_source: &str);
    fn reload_agent_from_disk(&self, agent_id: AgentId) -> KernelResult<()>;
    /// Apply a caller-supplied manifest to a running agent and persist it.
    /// `change_source` tags the version-history snapshot this write records (`api` for the control plane, `restore` for the history-restore route).
    fn update_manifest(
        &self,
        agent_id: AgentId,
        new_manifest: AgentManifest,
        change_source: &str,
    ) -> KernelResult<()>;
    /// Apply a stored manifest snapshot and reconcile the runtime side effects the per-field setters run but `update_manifest` skips: background-loop stop/start on a schedule change, named-workspace creation on a workspaces change, canonical-session invalidation on a model or endpoint change, and declarative trigger reconciliation.
    /// See [`LibreFangKernel::restore_manifest_snapshot`] for the full contract.
    ///
    /// Deliberately has no default body: falling back to `update_manifest` would skip the `enabled` pin and every reconciliation above, so an implementor that forgot to override it would silently disable a live agent on a `suspend` row restore.
    fn restore_manifest_snapshot(
        self: Arc<Self>,
        agent_id: AgentId,
        new_manifest: AgentManifest,
        change_source: &str,
    ) -> KernelResult<()>;
    /// Rename an agent and carry the new name into its IDENTITY.md front matter.
    /// See [`LibreFangKernel::rename_agent`] for the full contract.
    fn rename_agent(&self, agent_id: AgentId, new_name: String) -> KernelResult<()>;
    /// Write an agent's personality into its IDENTITY.md front matter (#8447).
    /// See [`LibreFangKernel::set_agent_personality`] for the full contract.
    fn set_agent_personality(
        &self,
        agent_id: AgentId,
        personality: &librefang_types::agent::AgentPersonality,
    ) -> KernelResult<()>;
    fn set_agent_skills(&self, agent_id: AgentId, skills: Vec<String>) -> KernelResult<()>;
    fn set_agent_mcp_servers(&self, agent_id: AgentId, servers: Vec<String>) -> KernelResult<()>;
    fn set_agent_channels(&self, agent_id: AgentId, channels: Vec<String>) -> KernelResult<()>;
    /// Update an agent's model selection mode and per-agent router override.
    /// See [`LibreFangKernel::set_agent_model_routing`] for the full contract.
    fn set_agent_model_routing(
        &self,
        agent_id: AgentId,
        mode: librefang_types::agent::ModelMode,
        router_override: Option<librefang_types::model_profile::AgentRouterOverride>,
    ) -> KernelResult<()>;

    /// Replace an agent's named-workspace declarations, rewriting its `TOOLS.md`
    /// so the model is told about an alias the sandbox already accepts.
    fn set_agent_workspaces(
        &self,
        agent_id: AgentId,
        workspaces: std::collections::HashMap<String, librefang_types::agent::WorkspaceDecl>,
    ) -> KernelResult<()>;
    /// Update an agent's schedule mode and restart its background loop so
    /// the change takes effect immediately, without a daemon restart.
    /// See [`LibreFangKernel::set_agent_schedule`] for the full contract.
    fn set_agent_schedule(
        self: Arc<Self>,
        agent_id: AgentId,
        schedule: librefang_types::agent::ScheduleMode,
    ) -> KernelResult<()>;
    /// Update tool filters.
    /// Every argument is a tri-state: `None` leaves the stored value alone, `Some(_)` writes it.
    /// `disabled` is the `tools_disabled` master switch (#7742).
    fn set_agent_tool_filters(
        &self,
        agent_id: AgentId,
        capabilities_tools: Option<Vec<String>>,
        allowlist: Option<Vec<String>>,
        blocklist: Option<Vec<String>>,
        disabled: Option<bool>,
    ) -> KernelResult<()>;
    fn list_running_sessions(&self, agent_id: AgentId) -> Vec<RunningSessionSnapshot>;
    fn running_session_ids(&self) -> std::collections::HashSet<SessionId>;
    fn verify_signed_manifest(&self, signed_json: &str) -> KernelResult<String>;
    fn available_tools(&self, agent_id: AgentId) -> Arc<Vec<ToolDefinition>>;
    /// Skills and MCP servers the agent declares but cannot use right now (#7713).
    ///
    /// Async because the MCP half is resolved against the live connection pool, not the configured server list — a server that is configured and unreachable must read as pending.
    async fn pending_skill_and_mcp_declarations(
        &self,
        agent_id: AgentId,
    ) -> crate::kernel::PendingSkillMcpDeclarations;

    // ====================================================================
    // Messaging
    // ====================================================================

    async fn send_message(
        &self,
        agent_id: AgentId,
        message: &str,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult>;
    async fn send_message_ephemeral(
        &self,
        agent_id: AgentId,
        message: &str,
        sender_context: Option<&librefang_channels::types::SenderContext>,
        owner: Option<librefang_types::agent::UserId>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult>;
    /// Send a message to an agent with an optional per-call `session_mode` override.
    ///
    /// The default implementation delegates to [`KernelApi::send_message`] when
    /// the override is `None`, so test mocks of `KernelApi` keep compiling
    /// without manually implementing this method. When `Some(_)` is requested
    /// the default refuses with `InvalidInput` rather than silently dropping
    /// the override — silent fallback is the bug class this method exists to
    /// prevent. Production impls (`LibreFangKernel`) override and honor the
    /// per-step / per-trigger session_mode resolver.
    async fn send_message_with_session_mode(
        &self,
        agent_id: AgentId,
        message: &str,
        session_mode_override: Option<librefang_types::agent::SessionMode>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult> {
        if let Some(mode) = session_mode_override {
            return Err(KernelError::LibreFang(
                librefang_types::error::LibreFangError::InvalidInput(format!(
                    "KernelApi::send_message_with_session_mode: this impl does not honor \
                     session_mode_override={mode:?}; override the method on your KernelApi impl"
                )),
            ));
        }
        self.send_message(agent_id, message).await
    }

    // ====================================================================
    // Hands
    // ====================================================================

    fn activate_hand(
        &self,
        hand_id: &str,
        config: std::collections::HashMap<String, serde_json::Value>,
    ) -> KernelResult<librefang_hands::HandInstance>;
    fn deactivate_hand(&self, instance_id: uuid::Uuid) -> KernelResult<()>;
    /// Save a hand instance's `[[settings]]` values and re-render them into the live agents' system prompts.
    /// Prefer this over `hands().update_config(..)` plus `persist_hand_state()`: the bare registry write persists the values but leaves every running agent on the prompt it was activated with (#6636).
    fn update_hand_config(
        &self,
        instance_id: uuid::Uuid,
        config: std::collections::HashMap<String, serde_json::Value>,
    ) -> KernelResult<librefang_hands::HandInstance>;
    fn pause_hand(&self, instance_id: uuid::Uuid) -> KernelResult<()>;
    fn resume_hand(&self, instance_id: uuid::Uuid) -> KernelResult<()>;
    fn reload_hands(&self) -> (usize, usize);
    fn invalidate_hand_route_cache(&self);
    fn persist_hand_state(&self);
    fn clear_hand_agent_runtime_override(&self, agent_id: AgentId) -> KernelResult<()>;
    fn trigger_all_hands(&self);

    // ====================================================================
    // MCP — connection lifecycle (Arc<Self> receivers because they spawn
    // background tasks that need a strong self-reference).
    // ====================================================================

    fn mcp_health(&self) -> &librefang_extensions::health::HealthMonitor;
    fn mcp_catalog_load(&self) -> arc_swap::Guard<Arc<librefang_extensions::catalog::McpCatalog>>;
    async fn connect_mcp_servers(self: Arc<Self>);
    async fn disconnect_mcp_server(&self, name: &str) -> bool;
    async fn retry_mcp_connection(self: Arc<Self>, server_name: &str);
    async fn reload_mcp_servers(self: Arc<Self>) -> Result<usize, String>;
    async fn reconnect_mcp_server(
        self: Arc<Self>,
        id: &str,
    ) -> Result<usize, crate::McpReconnectError>;

    // ====================================================================
    // Triggers / workflows / events
    // ====================================================================

    fn list_triggers(&self, agent_id: Option<AgentId>) -> Vec<Trigger>;
    fn get_trigger(&self, trigger_id: TriggerId) -> Option<Trigger>;
    #[allow(clippy::too_many_arguments)]
    fn register_trigger_with_target(
        &self,
        agent_id: AgentId,
        pattern: TriggerPattern,
        prompt_template: String,
        max_fires: u64,
        target_agent: Option<AgentId>,
        cooldown_secs: Option<u64>,
        session_mode: Option<librefang_types::agent::SessionMode>,
        workflow_id: Option<String>,
    ) -> KernelResult<TriggerId>;
    fn remove_trigger(&self, trigger_id: TriggerId) -> bool;
    fn update_trigger(
        &self,
        trigger_id: TriggerId,
        patch: crate::triggers::TriggerPatch,
    ) -> Option<Trigger>;
    async fn register_workflow(
        &self,
        workflow: crate::workflow::Workflow,
    ) -> crate::workflow::WorkflowId;
    /// Run a workflow by typed id. Distinct from
    /// `WorkflowRunner::run_workflow` (which takes `&str`) — routes hold a
    /// typed `WorkflowId` and want the typed `WorkflowRunId` back.
    async fn run_workflow_typed(
        &self,
        workflow_id: crate::workflow::WorkflowId,
        input: String,
    ) -> KernelResult<(crate::workflow::WorkflowRunId, String)>;
    async fn dry_run_workflow(
        &self,
        workflow_id: crate::workflow::WorkflowId,
        input: String,
    ) -> KernelResult<Vec<crate::workflow::DryRunStep>>;
    /// Publish a typed [`Event`](librefang_types::event::Event) and return
    /// the matched trigger fires. Distinct from `EventBus::publish_event`
    /// (which takes `(event_type: &str, payload: Value)`).
    async fn publish_typed_event(&self, event: librefang_types::event::Event) -> Vec<TriggerMatch>;

    // ====================================================================
    // Agent bindings (channel ↔ agent mapping)
    // ====================================================================

    fn list_bindings(&self) -> Vec<AgentBinding>;
    fn add_binding(&self, binding: AgentBinding);
    fn remove_binding(&self, index: usize) -> Option<AgentBinding>;

    // ====================================================================
    // Skills / driver caches / model catalog
    // ====================================================================

    fn reload_skills(&self) -> crate::SkillReloadOutcome;
    /// Approve a pending skill candidate and, for a CREATE, auto-assign the
    /// promoted skill to the creating agent's allowlist (#5844). Promotion runs
    /// through `evolution::create_skill` (re-running the prompt-injection scan)
    /// and the registry is hot-reloaded before returning.
    fn approve_pending_skill(
        &self,
        id: &str,
    ) -> Result<librefang_skills::evolution::EvolutionResult, crate::skill_workshop::WorkshopError>;
    fn model_catalog_load(
        &self,
    ) -> arc_swap::Guard<Arc<librefang_runtime::model_catalog::ModelCatalog>>;
    /// Mutate the live model catalog. The closure is invoked under the
    /// kernel's internal lock; if the caller needs the closure's return
    /// value, capture it via `&mut Option<R>` from the surrounding scope.
    fn model_catalog_update(
        &self,
        f: &mut dyn FnMut(&mut librefang_runtime::model_catalog::ModelCatalog),
    );

    // ====================================================================
    // Background spawning
    // ====================================================================

    fn start_background_for_agent(
        self: Arc<Self>,
        agent_id: AgentId,
        name: &str,
        schedule: &librefang_types::agent::ScheduleMode,
    );

    /// Count of currently-running background loops. Exposed for tests that
    /// need to assert schedule changes actually start / stop the loop (the
    /// silent-drop regression from #4984). See
    /// [`LibreFangKernel::background_active_count`].
    fn background_active_count(&self) -> usize;

    // ====================================================================
    // Additional kernel-inherent methods used by API/WS/server.rs.
    //
    // (Methods on the role traits — TaskQueue, PromptStore, ChannelSender,
    // ApprovalGate, CronControl, ApiAuth, EventBus, … — are reachable via
    // the `KernelHandle` super-trait, so they are not duplicated here. Routes
    // that call e.g. `state.kernel.task_get(&id)` resolve through TaskQueue;
    // bring the role traits into scope with
    // `use librefang_kernel::kernel_handle::prelude::*;`.)
    // ====================================================================

    fn agent_has_active_session(&self, agent_id: AgentId) -> bool;
    fn a2a_agents(&self) -> &std::sync::Mutex<Vec<(String, librefang_runtime::a2a::AgentCard)>>;
    fn a2a_tasks(&self) -> &librefang_runtime::a2a::A2aTaskStore;
    fn context_report(
        &self,
        agent_id: AgentId,
    ) -> KernelResult<librefang_runtime::compactor::ContextReport>;
    fn context_report_for_session(
        &self,
        agent_id: AgentId,
        session_id: Option<SessionId>,
    ) -> KernelResult<librefang_runtime::compactor::ContextReport>;
    fn effective_mcp_servers_ref(
        &self,
    ) -> &std::sync::RwLock<Vec<librefang_types::config::McpServerConfigEntry>>;
    fn embedding(
        &self,
    ) -> Option<&Arc<dyn librefang_runtime::embedding::EmbeddingDriver + Send + Sync>>;
    async fn inject_message_for_session(
        &self,
        agent_id: AgentId,
        session_id: Option<SessionId>,
        message: &str,
    ) -> KernelResult<bool>;
    fn provider_unconfigured_flag(&self) -> &std::sync::atomic::AtomicBool;
    fn session_usage_cost(&self, agent_id: AgentId) -> KernelResult<(u64, u64, f64)>;
    fn set_agent_model(
        &self,
        agent_id: AgentId,
        model: &str,
        explicit_provider: Option<&str>,
    ) -> KernelResult<()>;
    /// Returns a per-agent partial-failure list `(agent_name, error)`; empty means every eligible agent migrated cleanly.
    /// `old_model` narrows the match to agents pinned to that model too — see the `LibreFangKernel::sync_default_model_agents` doc comment for when to pass `Some`/`None`.
    fn sync_default_model_agents(
        &self,
        old_provider: &str,
        old_model: Option<&str>,
        dm: &librefang_types::config::DefaultModelConfig,
    ) -> Vec<(String, String)>;
    async fn notify_model_migrated(
        &self,
        agent_id: &str,
        provider: &str,
        old_model: &str,
        new_model: &str,
        reason: &str,
    );
    fn traces(&self) -> &dashmap::DashMap<AgentId, Vec<librefang_types::tool::DecisionTrace>>;
    fn update_hand_agent_runtime_override(
        &self,
        agent_id: AgentId,
        override_config: librefang_hands::HandAgentRuntimeOverride,
    ) -> KernelResult<()>;

    // ====================================================================
    // Streaming + handle-aware send_message variants.
    // ====================================================================

    async fn send_message_with_handle(
        &self,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult>;
    async fn send_message_with_handle_and_blocks(
        &self,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
        content_blocks: Option<Vec<librefang_types::message::ContentBlock>>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult>;
    #[allow(clippy::too_many_arguments)]
    async fn send_message_with_incognito(
        &self,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
        sender_context: Option<librefang_channels::types::SenderContext>,
        thinking_override: librefang_types::config::ThinkingOverride,
        session_id_override: Option<SessionId>,
        incognito: bool,
        owner: Option<librefang_types::agent::UserId>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult>;
    async fn send_message_streaming_with_routing(
        self: Arc<Self>,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
    ) -> KernelResult<(
        tokio::sync::mpsc::Receiver<librefang_runtime::llm_driver::StreamEvent>,
        tokio::task::JoinHandle<KernelResult<librefang_runtime::agent_loop::AgentLoopResult>>,
    )>;
    // Trait takes `Option<SenderContext>` by value (not by reference) because
    // callers across crate boundaries (api, channel_bridge) typically build a
    // fresh `SenderContext` per request and pass ownership in. The matching
    // inherent impl on `LibreFangKernel` takes `Option<&SenderContext>` and
    // the trait impl bridges via `.as_ref()` — see line ~1330 below. This
    // avoids forcing a clone at every call site while keeping the inherent
    // signature borrow-flexible for internal callers that already hold a
    // reference. Do not "unify" by making both by-ref or both by-value
    // without auditing every callsite.
    #[allow(clippy::too_many_arguments)]
    async fn send_message_streaming_with_incognito(
        self: Arc<Self>,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
        sender_context: Option<librefang_channels::types::SenderContext>,
        thinking_override: librefang_types::config::ThinkingOverride,
        session_id_override: Option<SessionId>,
        incognito: bool,
        owner: Option<librefang_types::agent::UserId>,
    ) -> KernelResult<(
        tokio::sync::mpsc::Receiver<librefang_runtime::llm_driver::StreamEvent>,
        tokio::task::JoinHandle<KernelResult<librefang_runtime::agent_loop::AgentLoopResult>>,
    )>;
    async fn send_message_streaming_with_sender_context_routing_thinking_and_session(
        self: Arc<Self>,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
        sender: librefang_channels::types::SenderContext,
        thinking_override: Option<bool>,
        session_id_override: Option<SessionId>,
    ) -> KernelResult<(
        tokio::sync::mpsc::Receiver<librefang_runtime::llm_driver::StreamEvent>,
        tokio::task::JoinHandle<KernelResult<librefang_runtime::agent_loop::AgentLoopResult>>,
    )>;
    /// Streaming WebSocket entry point carrying the frame's open-vocabulary
    /// `reasoning_effort` token (#8591), alongside the legacy `thinking` boolean.
    ///
    /// A separate method rather than a wider signature on the sibling above:
    /// the channel bridge's per-conversation `/think` toggle knows only the
    /// boolean, and widening would have forced it (and every other existing
    /// caller) through a mechanical change for no behavioural reason.
    #[allow(clippy::too_many_arguments)]
    async fn send_message_streaming_with_reasoning_effort(
        self: Arc<Self>,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
        sender: librefang_channels::types::SenderContext,
        thinking_override: Option<bool>,
        reasoning_effort: Option<librefang_types::config::ReasoningMode>,
        session_id_override: Option<SessionId>,
    ) -> KernelResult<(
        tokio::sync::mpsc::Receiver<librefang_runtime::llm_driver::StreamEvent>,
        tokio::task::JoinHandle<KernelResult<librefang_runtime::agent_loop::AgentLoopResult>>,
    )>;

    // ====================================================================
    // Spawn-tasks / probe — Arc<Self> receivers.
    // ====================================================================

    fn spawn_key_validation(self: Arc<Self>);
    async fn auto_dream_trigger_manual(
        self: Arc<Self>,
        agent_id: AgentId,
    ) -> crate::auto_dream::TriggerOutcome;
    async fn probe_local_provider(
        self: Arc<Self>,
        provider_id: &str,
        base_url: &str,
        log_offline_as_warn: bool,
    ) -> librefang_runtime::provider_health::ProbeResult;

    // ====================================================================
    // Additional channel / trigger / engine accessors and send_message
    // variants used by channel_bridge and routes.
    // ====================================================================

    fn channel_adapters_ref(
        &self,
    ) -> &dashmap::DashMap<String, Arc<dyn librefang_channels::types::ChannelAdapter>>;
    async fn deliver_cron_output(
        self: Arc<Self>,
        agent_id: AgentId,
        job_name: &str,
        output: &str,
        silent: bool,
        delivery: &librefang_types::scheduler::CronDelivery,
        delivery_targets: &[librefang_types::scheduler::CronDeliveryTarget],
    );
    fn trigger_engine(&self) -> &crate::triggers::TriggerEngine;
    fn broadcast_ref(&self) -> &librefang_types::config::BroadcastConfig;
    fn auto_reply(&self) -> &crate::auto_reply::AutoReplyEngine;
    async fn one_shot_llm_call(&self, model: &str, prompt: &str) -> Result<String, String>;
    async fn send_message_with_blocks(
        &self,
        agent_id: AgentId,
        message: &str,
        blocks: Vec<librefang_types::message::ContentBlock>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult>;
    /// `thinking_override` carries the conversation's `/think` preference (`None` = agent/global default). Channel turns resolve it per conversation, so it has to ride the send call rather than be read off the agent (#7140).
    async fn send_message_with_sender_context(
        &self,
        agent_id: AgentId,
        message: &str,
        sender: librefang_channels::types::SenderContext,
        thinking_override: Option<bool>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult>;
    /// Fire a stored cron job's message now, under the same sender context and session a scheduled fire would use.
    ///
    /// A manual replay is a fire, so it must not be a different kind of turn: resolving the job's owner and its `session_mode` here, rather than in each caller, is what keeps one job from having two memory owners or — for `session_mode = "new"` — a replay that reads and pollutes the shared `(agent, "cron")` history the schedule depends on.
    /// `caller` says who is asking: a job that declares an owner may only be fired by that peer, because the fire attributes its memory rows to the owner and a stranger's replay would author them in someone else's name.
    /// [`crate::cron::ReplayCaller::Operator`] is an authenticated operator surface (the dashboard's "Run now", a CLI) and may fire any job; [`crate::cron::ReplayCaller::Unknown`] is a channel message whose adapter resolved no identity and is refused an owned job, because "we do not know who this is" is not the same claim as "this is an operator".
    /// The job's own `timeout_secs` is applied when it sets one; the pre-fire session prune the tick performs is not, so a replay can grow the shared cron session until the next tick trims it.
    /// A `CronAction::Workflow` job is rejected: it runs through the workflow engine, not as an agent turn.
    async fn run_cron_job_message(
        &self,
        job_id: librefang_types::scheduler::CronJobId,
        caller: crate::cron::ReplayCaller<'_>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult>;
    /// Multimodal counterpart of [`KernelApi::send_message_with_sender_context`]; `thinking_override` has the same per-conversation meaning.
    async fn send_message_with_blocks_and_sender(
        &self,
        agent_id: AgentId,
        message: &str,
        blocks: Vec<librefang_types::message::ContentBlock>,
        sender: librefang_channels::types::SenderContext,
        thinking_override: Option<bool>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult>;

    // ====================================================================
    // Test-only / boot-only kernel ops surfaced for integration tests
    // (`tests/api_integration_test.rs`, `network_routes_integration`, …).
    // ====================================================================

    fn data_dir(&self) -> &Path;
    fn install_peer_registry_for_test(
        &self,
        registry: librefang_wire::PeerRegistry,
    ) -> Result<(), librefang_wire::PeerRegistry>;
    fn set_self_handle(self: Arc<Self>);

    // ====================================================================
    // Async task tracker (#4983) — exposed on KernelApi so integration
    // tests can drive the registry through the same trait object the
    // dashboard and route handlers use, instead of needing the
    // concrete `LibreFangKernel`.
    // ====================================================================

    /// Register a pending async task. Returns the typed
    /// [`librefang_types::task::TaskHandle`] the spawning agent stashes
    /// to correlate the eventual completion event.
    fn register_async_task(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
        kind: librefang_types::task::TaskKind,
        chat_id: Option<String>,
        account_id: Option<String>,
    ) -> librefang_types::task::TaskHandle;

    /// Mark a registered async task as terminated with `status`. The
    /// kernel removes the registry entry (delete-on-delivery) and
    /// either injects an
    /// [`librefang_types::tool::AgentLoopSignal::TaskCompleted`] mid-turn
    /// or, if no agent loop is currently attached for the originating
    /// session, spawns a fresh turn whose body is the rendered
    /// completion text. Idempotent — a second call for the same id is
    /// a no-op.
    async fn complete_async_task(
        &self,
        task_id: librefang_types::task::TaskId,
        status: librefang_types::task::TaskStatus,
    ) -> KernelResult<bool>;

    /// Test introspection: number of currently-registered async tasks.
    #[doc(hidden)]
    fn pending_async_task_count(&self) -> usize;

    /// Test introspection: borrow the per-(agent, session) injection
    /// senders dashmap so tests can attach a synthetic receiver without
    /// driving a full agent loop. Lives next to the async task tracker
    /// surface because step-3 integration tests need it to assert
    /// mid-turn delivery from the `complete_async_task` path.
    ///
    /// `#[doc(hidden)]` and named `_ref` so it does not appear in the
    /// public `KernelApi` docs and production route handlers do not
    /// reach for it. Future cleanup (#5033 review nit) should split
    /// this into a `KernelApiTestExt` trait gated by a `test-support`
    /// feature; kept on the main trait for now to match the existing
    /// `set_self_handle` / `install_peer_registry_for_test` precedent.
    #[doc(hidden)]
    fn injection_senders_ref(
        &self,
    ) -> &dashmap::DashMap<
        (AgentId, SessionId),
        tokio::sync::mpsc::Sender<librefang_types::tool::AgentLoopSignal>,
    >;
}

#[async_trait]
impl KernelApi for LibreFangKernel {
    // -- Subsystem accessors --
    fn agent_registry(&self) -> &AgentRegistry {
        <Self as crate::AgentSubsystemApi>::agent_registry_ref(self)
    }
    fn agent_identities(&self) -> &Arc<crate::agent_identity_registry::AgentIdentityRegistry> {
        <Self as crate::AgentSubsystemApi>::identities_ref(self)
    }
    fn approvals(&self) -> &ApprovalManager {
        <Self as crate::GovernanceSubsystemApi>::approvals(self)
    }
    fn audit(&self) -> &Arc<AuditLog> {
        <Self as crate::MeteringSubsystemApi>::audit_log(self)
    }
    fn auth_manager(&self) -> &AuthManager {
        <Self as crate::SecuritySubsystemApi>::auth_ref(self)
    }
    fn browser(&self) -> &librefang_runtime::browser::BrowserManager {
        <Self as crate::MediaSubsystemApi>::browser(self)
    }
    fn cron(&self) -> &CronScheduler {
        <Self as crate::WorkflowSubsystemApi>::cron_ref(self)
    }
    fn delivery(&self) -> &DeliveryTracker {
        <Self as crate::MeshSubsystemApi>::delivery(self)
    }
    fn event_bus_ref(&self) -> &EventBus {
        <Self as crate::EventSubsystemApi>::event_bus_ref(self)
    }
    fn hands(&self) -> &librefang_hands::registry::HandRegistry {
        <Self as crate::SkillsSubsystemApi>::hand_registry_ref(self)
    }
    fn home_dir(&self) -> &Path {
        Self::home_dir(self)
    }
    fn config_path(&self) -> &Path {
        Self::config_path(self)
    }
    fn provisioning_status(&self) -> crate::provisioning::ProvisioningStatus {
        Self::provisioning_status(self)
    }
    fn provisioned_resource(
        &self,
        kind: crate::provisioning::ResourceKind,
        name: &str,
    ) -> Option<crate::provisioning::ResourceProvenance> {
        Self::provisioned_resource(self, kind, name)
    }
    fn media(&self) -> &librefang_runtime::media_understanding::MediaEngine {
        <Self as crate::MediaSubsystemApi>::media_engine(self)
    }
    fn media_drivers(&self) -> &librefang_runtime::media::MediaDriverCache {
        <Self as crate::MediaSubsystemApi>::drivers(self)
    }
    fn memory_substrate(&self) -> &Arc<MemorySubstrate> {
        <Self as crate::MemorySubsystemApi>::substrate_ref(self)
    }

    fn dispatch_session_id(
        &self,
        agent_id: librefang_types::agent::AgentId,
        sender_context: Option<&librefang_channels::types::SenderContext>,
        session_mode_override: Option<librefang_types::agent::SessionMode>,
        session_id_override: Option<librefang_types::agent::SessionId>,
    ) -> Option<librefang_types::agent::SessionId> {
        LibreFangKernel::dispatch_session_id(
            self,
            agent_id,
            sender_context,
            session_mode_override,
            session_id_override,
        )
    }
    fn turn_in_flight(
        &self,
        agent_id: librefang_types::agent::AgentId,
        session_id: librefang_types::agent::SessionId,
        session_scoped: bool,
    ) -> bool {
        LibreFangKernel::turn_in_flight(self, agent_id, session_id, session_scoped)
    }
    fn nudge_turn_queue(
        &self,
        agent_id: librefang_types::agent::AgentId,
        session_id: librefang_types::agent::SessionId,
    ) {
        LibreFangKernel::nudge_turn_queue(self, agent_id, session_id)
    }
    fn metering_ref(&self) -> &Arc<MeteringEngine> {
        <Self as crate::MeteringSubsystemApi>::metering_engine(self)
    }
    fn pairing_ref(&self) -> &PairingManager {
        <Self as crate::SecuritySubsystemApi>::pairing_ref(self)
    }
    fn proactive_memory_store(&self) -> Option<&Arc<librefang_memory::ProactiveMemoryStore>> {
        <Self as crate::MemorySubsystemApi>::proactive_store(self)
    }
    fn extraction_model_resolution(
        &self,
    ) -> Option<&crate::kernel::subsystems::memory::MemoryExtractionResolution> {
        <Self as crate::MemorySubsystemApi>::extraction_resolution(self)
    }
    fn processes(&self) -> &Arc<librefang_runtime::process_manager::ProcessManager> {
        <Self as crate::ProcessSubsystemApi>::process_manager_ref(self)
    }
    fn process_registry(&self) -> &Arc<librefang_runtime::process_registry::ProcessRegistry> {
        <Self as crate::ProcessSubsystemApi>::process_registry_ref(self)
    }
    fn scheduler_ref(&self) -> &AgentScheduler {
        <Self as crate::AgentSubsystemApi>::scheduler_ref(self)
    }
    fn session_lifecycle_bus(&self) -> Arc<SessionLifecycleBus> {
        Self::session_lifecycle_bus(self)
    }
    fn session_stream_hub(&self) -> Arc<SessionStreamHub> {
        Self::session_stream_hub(self)
    }
    fn supervisor_ref(&self) -> &Supervisor {
        <Self as crate::AgentSubsystemApi>::supervisor_ref(self)
    }
    fn templates(&self) -> &crate::workflow::WorkflowTemplateRegistry {
        <Self as crate::WorkflowSubsystemApi>::templates_ref(self)
    }
    fn tts(&self) -> &librefang_runtime::tts::TtsEngine {
        <Self as crate::MediaSubsystemApi>::tts(self)
    }
    fn web_tools(&self) -> &librefang_runtime::web_search::WebToolsContext {
        <Self as crate::MediaSubsystemApi>::web_tools(self)
    }
    fn workflow_engine(&self) -> &WorkflowEngine {
        <Self as crate::WorkflowSubsystemApi>::engine_ref(self)
    }
    fn resolve_step_agent(
        &self,
        agent_ref: &crate::workflow::StepAgent,
    ) -> Option<(AgentId, String, bool)> {
        LibreFangKernel::resolve_step_agent(self, agent_ref)
    }
    fn preview_step_agent(
        &self,
        agent_ref: &crate::workflow::StepAgent,
    ) -> Option<(AgentId, String, bool)> {
        LibreFangKernel::preview_step_agent(self, agent_ref)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_goal_run(
        &self,
        goal_id: librefang_types::goal::GoalId,
        agent_id: AgentId,
        max_iterations: Option<u32>,
        loop_engineering: bool,
        verify_agent_id: Option<AgentId>,
        verify_max_retries: Option<u32>,
        evaluator_model: Option<String>,
    ) -> crate::goal_runner::GoalRunStart {
        self.goal_run_start(
            goal_id,
            agent_id,
            max_iterations,
            loop_engineering,
            verify_agent_id,
            verify_max_retries,
            evaluator_model,
        )
    }
    fn stop_goal_run(&self, goal_id: librefang_types::goal::GoalId) -> bool {
        self.goal_run_stop(goal_id)
    }
    fn stop_goal_run_after_goal_write(&self, goal_id: librefang_types::goal::GoalId) -> bool {
        self.goal_run_stop_after_goal_write(goal_id)
    }
    fn pause_goal_run(&self, goal_id: librefang_types::goal::GoalId) -> bool {
        self.goal_run_pause(goal_id)
    }
    fn resume_goal_run(
        &self,
        goal_id: librefang_types::goal::GoalId,
        agent_id: AgentId,
        max_iterations: Option<u32>,
        loop_engineering: bool,
        verify_agent_id: Option<AgentId>,
        verify_max_retries: Option<u32>,
        evaluator_model: Option<String>,
    ) -> crate::goal_runner::GoalRunStart {
        self.goal_run_resume(
            goal_id,
            agent_id,
            max_iterations,
            loop_engineering,
            verify_agent_id,
            verify_max_retries,
            evaluator_model,
        )
    }
    fn goal_run_state(
        &self,
        goal_id: librefang_types::goal::GoalId,
    ) -> Option<librefang_types::goal::GoalRunState> {
        self.goal_run_status(goal_id)
    }

    fn command_queue_ref(&self) -> &librefang_runtime::command_lane::CommandQueue {
        <Self as crate::WorkflowSubsystemApi>::command_queue_ref(self)
    }
    fn config_ref(&self) -> arc_swap::Guard<Arc<KernelConfig>> {
        Self::config_ref(self)
    }
    fn config_snapshot(&self) -> Arc<KernelConfig> {
        Self::config_snapshot(self)
    }
    fn context_engine_ref(&self) -> Option<&dyn librefang_runtime::context_engine::ContextEngine> {
        Self::context_engine_ref(self)
    }
    fn default_model_override_ref(
        &self,
    ) -> &std::sync::RwLock<Option<librefang_types::config::DefaultModelConfig>> {
        <Self as crate::LlmSubsystemApi>::default_model_override_ref(self)
    }
    fn mcp_auth_states_ref(&self) -> &librefang_runtime::mcp_oauth::McpAuthStates {
        <Self as crate::McpSubsystemApi>::auth_states_ref(self)
    }
    fn mcp_connections_ref(
        &self,
    ) -> &tokio::sync::Mutex<Vec<librefang_runtime::mcp::McpConnection>> {
        <Self as crate::McpSubsystemApi>::connections_ref(self)
    }
    fn mcp_tools_ref(&self) -> &std::sync::Mutex<Vec<ToolDefinition>> {
        <Self as crate::McpSubsystemApi>::tools_ref(self)
    }
    fn model_catalog_ref(
        &self,
    ) -> &arc_swap::ArcSwap<librefang_runtime::model_catalog::ModelCatalog> {
        <Self as crate::LlmSubsystemApi>::model_catalog_swap(self)
    }
    fn oauth_provider_ref(
        &self,
    ) -> Arc<dyn librefang_runtime::mcp_oauth::McpOAuthProvider + Send + Sync> {
        Arc::clone(<Self as crate::McpSubsystemApi>::oauth_provider_ref(self))
    }
    fn peer_node_ref(&self) -> Option<&Arc<librefang_wire::PeerNode>> {
        <Self as crate::MeshSubsystemApi>::peer_node_ref(self)
    }
    fn peer_registry_ref(&self) -> Option<&librefang_wire::PeerRegistry> {
        <Self as crate::MeshSubsystemApi>::peer_registry_ref(self)
    }
    fn skill_registry_ref(&self) -> &std::sync::RwLock<librefang_skills::registry::SkillRegistry> {
        <Self as crate::SkillsSubsystemApi>::skill_registry_ref(self)
    }

    fn credential_pool_summaries(
        &self,
    ) -> std::collections::BTreeMap<String, crate::kernel::subsystems::llm::CredentialPoolSummary>
    {
        <Self as crate::LlmSubsystemApi>::credential_pool_summaries(self)
    }

    // -- Config / lifecycle --
    fn budget_config(&self) -> BudgetConfig {
        <Self as crate::MeteringSubsystemApi>::current_budget(self)
    }
    fn update_budget_config(&self, f: &dyn Fn(&mut BudgetConfig)) {
        Self::update_budget_config(self, f);
    }
    fn shutdown(&self) {
        Self::shutdown(self);
    }
    fn clear_driver_cache(&self) {
        <Self as crate::LlmSubsystemApi>::clear_driver_cache(self);
    }
    fn relocate_legacy_agent_dirs(&self) {
        Self::relocate_legacy_agent_dirs(self);
    }
    fn validate_config_for_reload(&self, config: &KernelConfig) -> Result<(), Vec<String>> {
        Self::validate_config_for_reload(self, config)
    }
    async fn reload_config(&self) -> Result<ReloadPlan, String> {
        Self::reload_config(self).await
    }

    // -- Vault --
    fn vault_get(&self, key: &str) -> Option<String> {
        Self::vault_get(self, key)
    }
    fn vault_set(&self, key: &str, value: &str) -> Result<(), String> {
        Self::vault_set(self, key, value)
    }
    fn vault_remove(&self, key: &str) -> Result<bool, String> {
        Self::vault_remove(self, key)
    }
    fn vault_redeem_recovery_code(&self, code: &str) -> Result<bool, String> {
        Self::vault_redeem_recovery_code(self, code)
    }

    // -- Per-user LLM provider credentials (#6460) --
    fn set_user_provider_key(
        &self,
        user_id: librefang_types::agent::UserId,
        provider: &str,
        api_key: &str,
    ) -> Result<(), String> {
        Self::set_user_provider_key(self, user_id, provider, api_key)
    }
    fn remove_user_provider_key(
        &self,
        user_id: librefang_types::agent::UserId,
        provider: &str,
    ) -> Result<bool, String> {
        Self::remove_user_provider_key(self, user_id, provider)
    }
    fn list_user_provider_keys(&self, user_id: librefang_types::agent::UserId) -> Vec<String> {
        Self::list_user_provider_keys(self, user_id)
    }

    // -- MCP install façade --
    fn install_integration(
        &self,
        template_id: &str,
        provided_keys: &std::collections::HashMap<String, String>,
    ) -> Result<
        librefang_types::integration::IntegrationOutcome,
        librefang_types::integration::IntegrationError,
    > {
        // The inherent method keeps returning the extensions-crate
        // `ExtensionResult<InstallResult>`; convert both halves to the
        // dependency-free `librefang-types` types at the trait boundary via the
        // `From<InstallResult>` / `From<ExtensionError>` bridges in
        // `librefang-extensions`.
        Self::install_integration(self, template_id, provided_keys)
            .map(Into::into)
            .map_err(Into::into)
    }

    // -- Inbox / auto-dream --
    fn inbox_status(&self) -> InboxStatus {
        Self::inbox_status(self)
    }
    async fn auto_dream_status(&self) -> AutoDreamStatus {
        Self::auto_dream_status(self).await
    }
    async fn auto_dream_abort(&self, agent_id: AgentId) -> AbortOutcome {
        Self::auto_dream_abort(self, agent_id).await
    }
    fn auto_dream_set_enabled(&self, agent_id: AgentId, enabled: bool) -> LibreFangResult<()> {
        Self::auto_dream_set_enabled(self, agent_id, enabled)
    }

    // -- Agent lifecycle --
    fn spawn_agent_typed(&self, manifest: AgentManifest) -> KernelResult<AgentId> {
        Self::spawn_agent(self, manifest)
    }
    fn kill_agent_typed(&self, agent_id: AgentId) -> KernelResult<()> {
        Self::kill_agent(self, agent_id)
    }
    fn kill_agent_with_purge(&self, agent_id: AgentId, purge_identity: bool) -> KernelResult<()> {
        Self::kill_agent_with_purge(self, agent_id, purge_identity)
    }
    fn stop_agent_run(&self, agent_id: AgentId) -> KernelResult<bool> {
        Self::stop_agent_run(self, agent_id)
    }
    fn stop_session_run(&self, agent_id: AgentId, session_id: SessionId) -> KernelResult<bool> {
        Self::stop_session_run(self, agent_id, session_id)
    }
    fn suspend_agent(&self, agent_id: AgentId) -> KernelResult<()> {
        Self::suspend_agent(self, agent_id)
    }
    fn resume_agent(&self, agent_id: AgentId) -> KernelResult<()> {
        Self::resume_agent(self, agent_id)
    }
    async fn compact_agent_session(&self, agent_id: AgentId, force: bool) -> KernelResult<String> {
        Self::compact_agent_session(self, agent_id, force).await
    }
    async fn compact_agent_session_with_id(
        &self,
        agent_id: AgentId,
        session_id: Option<SessionId>,
        force: bool,
    ) -> KernelResult<String> {
        Self::compact_agent_session_with_id(self, agent_id, session_id, force).await
    }
    async fn reset_session(&self, agent_id: AgentId, scope: ResetScope) -> KernelResult<usize> {
        Self::reset_session(self, agent_id, scope).await
    }
    async fn reboot_session(&self, agent_id: AgentId, scope: ResetScope) -> KernelResult<usize> {
        Self::reboot_session(self, agent_id, scope).await
    }
    async fn clear_agent_history(&self, agent_id: AgentId) -> KernelResult<()> {
        Self::clear_agent_history(self, agent_id).await
    }
    async fn delete_session(&self, session_id: SessionId) -> KernelResult<Vec<SessionId>> {
        Self::delete_session(self, session_id).await
    }
    fn prune_expired_sessions(&self, retention_days: u32) -> KernelResult<u64> {
        Self::prune_expired_sessions(self, retention_days)
    }
    fn prune_excess_sessions(&self, max_per_agent: u32) -> KernelResult<u64> {
        Self::prune_excess_sessions(self, max_per_agent)
    }
    fn list_agent_sessions(&self, agent_id: AgentId) -> KernelResult<Vec<serde_json::Value>> {
        Self::list_agent_sessions(self, agent_id)
    }
    fn create_agent_session(
        &self,
        agent_id: AgentId,
        label: Option<&str>,
    ) -> KernelResult<serde_json::Value> {
        Self::create_agent_session(self, agent_id, label)
    }
    fn switch_agent_session(&self, agent_id: AgentId, session_id: SessionId) -> KernelResult<()> {
        Self::switch_agent_session(self, agent_id, session_id)
    }
    fn export_session(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
    ) -> KernelResult<librefang_memory::session::SessionExport> {
        Self::export_session(self, agent_id, session_id)
    }
    fn import_session(
        &self,
        agent_id: AgentId,
        export: librefang_memory::session::SessionExport,
    ) -> KernelResult<SessionId> {
        Self::import_session(self, agent_id, export)
    }
    fn export_session_trajectory(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
    ) -> KernelResult<TrajectoryBundle> {
        Self::export_session_trajectory(self, agent_id, session_id)
    }
    fn persist_manifest_to_disk(&self, agent_id: AgentId, change_source: &str) {
        Self::persist_manifest_to_disk(self, agent_id, change_source);
    }
    fn reload_agent_from_disk(&self, agent_id: AgentId) -> KernelResult<()> {
        Self::reload_agent_from_disk(self, agent_id)
    }
    fn update_manifest(
        &self,
        agent_id: AgentId,
        new_manifest: AgentManifest,
        change_source: &str,
    ) -> KernelResult<()> {
        Self::update_manifest(self, agent_id, new_manifest, change_source)
    }
    fn restore_manifest_snapshot(
        self: Arc<Self>,
        agent_id: AgentId,
        new_manifest: AgentManifest,
        change_source: &str,
    ) -> KernelResult<()> {
        LibreFangKernel::restore_manifest_snapshot(&self, agent_id, new_manifest, change_source)
    }
    fn rename_agent(&self, agent_id: AgentId, new_name: String) -> KernelResult<()> {
        Self::rename_agent(self, agent_id, new_name)
    }
    fn set_agent_personality(
        &self,
        agent_id: AgentId,
        personality: &librefang_types::agent::AgentPersonality,
    ) -> KernelResult<()> {
        Self::set_agent_personality(self, agent_id, personality)
    }
    fn set_agent_skills(&self, agent_id: AgentId, skills: Vec<String>) -> KernelResult<()> {
        Self::set_agent_skills(self, agent_id, skills)
    }
    fn set_agent_mcp_servers(&self, agent_id: AgentId, servers: Vec<String>) -> KernelResult<()> {
        Self::set_agent_mcp_servers(self, agent_id, servers)
    }
    fn set_agent_model_routing(
        &self,
        agent_id: AgentId,
        mode: librefang_types::agent::ModelMode,
        router_override: Option<librefang_types::model_profile::AgentRouterOverride>,
    ) -> KernelResult<()> {
        Self::set_agent_model_routing(self, agent_id, mode, router_override)
    }

    fn set_agent_channels(&self, agent_id: AgentId, channels: Vec<String>) -> KernelResult<()> {
        Self::set_agent_channels(self, agent_id, channels)
    }

    fn set_agent_workspaces(
        &self,
        agent_id: AgentId,
        workspaces: std::collections::HashMap<String, librefang_types::agent::WorkspaceDecl>,
    ) -> KernelResult<()> {
        Self::set_agent_workspaces(self, agent_id, workspaces)
    }
    fn set_agent_schedule(
        self: Arc<Self>,
        agent_id: AgentId,
        schedule: librefang_types::agent::ScheduleMode,
    ) -> KernelResult<()> {
        LibreFangKernel::set_agent_schedule(&self, agent_id, schedule)
    }
    fn set_agent_tool_filters(
        &self,
        agent_id: AgentId,
        capabilities_tools: Option<Vec<String>>,
        allowlist: Option<Vec<String>>,
        blocklist: Option<Vec<String>>,
        disabled: Option<bool>,
    ) -> KernelResult<()> {
        Self::set_agent_tool_filters(
            self,
            agent_id,
            capabilities_tools,
            allowlist,
            blocklist,
            disabled,
        )
    }
    fn list_running_sessions(&self, agent_id: AgentId) -> Vec<RunningSessionSnapshot> {
        Self::list_running_sessions(self, agent_id)
    }
    fn running_session_ids(&self) -> std::collections::HashSet<SessionId> {
        Self::running_session_ids(self)
    }
    fn verify_signed_manifest(&self, signed_json: &str) -> KernelResult<String> {
        Self::verify_signed_manifest(self, signed_json)
    }
    fn available_tools(&self, agent_id: AgentId) -> Arc<Vec<ToolDefinition>> {
        Self::available_tools(self, agent_id)
    }

    async fn pending_skill_and_mcp_declarations(
        &self,
        agent_id: AgentId,
    ) -> crate::kernel::PendingSkillMcpDeclarations {
        Self::pending_skill_and_mcp_declarations(self, agent_id).await
    }

    async fn send_message(
        &self,
        agent_id: AgentId,
        message: &str,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult> {
        Self::send_message(self, agent_id, message).await
    }
    async fn send_message_ephemeral(
        &self,
        agent_id: AgentId,
        message: &str,
        sender_context: Option<&librefang_channels::types::SenderContext>,
        owner: Option<librefang_types::agent::UserId>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult> {
        // Forward the caller's owner (the API handler passes the authenticated
        // user; runtime callers pass None → daemon-global credential) (#6460).
        Self::send_message_ephemeral(self, agent_id, message, sender_context, owner).await
    }
    async fn send_message_with_session_mode(
        &self,
        agent_id: AgentId,
        message: &str,
        session_mode_override: Option<librefang_types::agent::SessionMode>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult> {
        Self::send_message_with_session_mode(self, agent_id, message, session_mode_override).await
    }

    // -- Hands --
    fn activate_hand(
        &self,
        hand_id: &str,
        config: std::collections::HashMap<String, serde_json::Value>,
    ) -> KernelResult<librefang_hands::HandInstance> {
        Self::activate_hand(self, hand_id, config)
    }
    fn deactivate_hand(&self, instance_id: uuid::Uuid) -> KernelResult<()> {
        Self::deactivate_hand(self, instance_id)
    }
    fn update_hand_config(
        &self,
        instance_id: uuid::Uuid,
        config: std::collections::HashMap<String, serde_json::Value>,
    ) -> KernelResult<librefang_hands::HandInstance> {
        Self::update_hand_config(self, instance_id, config)
    }
    fn pause_hand(&self, instance_id: uuid::Uuid) -> KernelResult<()> {
        Self::pause_hand(self, instance_id)
    }
    fn resume_hand(&self, instance_id: uuid::Uuid) -> KernelResult<()> {
        Self::resume_hand(self, instance_id)
    }
    fn reload_hands(&self) -> (usize, usize) {
        Self::reload_hands(self)
    }
    fn invalidate_hand_route_cache(&self) {
        Self::invalidate_hand_route_cache(self);
    }
    fn persist_hand_state(&self) {
        Self::persist_hand_state(self);
    }
    fn clear_hand_agent_runtime_override(&self, agent_id: AgentId) -> KernelResult<()> {
        Self::clear_hand_agent_runtime_override(self, agent_id)
    }
    fn trigger_all_hands(&self) {
        Self::trigger_all_hands(self);
    }

    // -- MCP --
    fn mcp_health(&self) -> &librefang_extensions::health::HealthMonitor {
        <Self as crate::McpSubsystemApi>::health(self)
    }
    fn mcp_catalog_load(&self) -> arc_swap::Guard<Arc<librefang_extensions::catalog::McpCatalog>> {
        <Self as crate::McpSubsystemApi>::mcp_catalog_load(self)
    }
    async fn connect_mcp_servers(self: Arc<Self>) {
        LibreFangKernel::connect_mcp_servers(&self).await;
    }
    async fn disconnect_mcp_server(&self, name: &str) -> bool {
        Self::disconnect_mcp_server(self, name).await
    }
    async fn retry_mcp_connection(self: Arc<Self>, server_name: &str) {
        LibreFangKernel::retry_mcp_connection(&self, server_name).await;
    }
    async fn reload_mcp_servers(self: Arc<Self>) -> Result<usize, String> {
        LibreFangKernel::reload_mcp_servers(&self).await
    }
    async fn reconnect_mcp_server(
        self: Arc<Self>,
        id: &str,
    ) -> Result<usize, crate::McpReconnectError> {
        LibreFangKernel::reconnect_mcp_server(&self, id).await
    }

    // -- Triggers / workflows / events --
    fn list_triggers(&self, agent_id: Option<AgentId>) -> Vec<Trigger> {
        Self::list_triggers(self, agent_id)
    }
    fn get_trigger(&self, trigger_id: TriggerId) -> Option<Trigger> {
        Self::get_trigger(self, trigger_id)
    }
    #[allow(clippy::too_many_arguments)]
    fn register_trigger_with_target(
        &self,
        agent_id: AgentId,
        pattern: TriggerPattern,
        prompt_template: String,
        max_fires: u64,
        target_agent: Option<AgentId>,
        cooldown_secs: Option<u64>,
        session_mode: Option<librefang_types::agent::SessionMode>,
        workflow_id: Option<String>,
    ) -> KernelResult<TriggerId> {
        Self::register_trigger_with_target(
            self,
            agent_id,
            pattern,
            prompt_template,
            max_fires,
            target_agent,
            cooldown_secs,
            session_mode,
            workflow_id,
        )
    }
    fn remove_trigger(&self, trigger_id: TriggerId) -> bool {
        Self::remove_trigger(self, trigger_id)
    }
    fn update_trigger(
        &self,
        trigger_id: TriggerId,
        patch: crate::triggers::TriggerPatch,
    ) -> Option<Trigger> {
        Self::update_trigger(self, trigger_id, patch)
    }
    async fn register_workflow(
        &self,
        workflow: crate::workflow::Workflow,
    ) -> crate::workflow::WorkflowId {
        Self::register_workflow(self, workflow).await
    }
    async fn run_workflow_typed(
        &self,
        workflow_id: crate::workflow::WorkflowId,
        input: String,
    ) -> KernelResult<(crate::workflow::WorkflowRunId, String)> {
        Self::run_workflow(self, workflow_id, input).await
    }
    async fn dry_run_workflow(
        &self,
        workflow_id: crate::workflow::WorkflowId,
        input: String,
    ) -> KernelResult<Vec<crate::workflow::DryRunStep>> {
        Self::dry_run_workflow(self, workflow_id, input).await
    }
    async fn publish_typed_event(&self, event: librefang_types::event::Event) -> Vec<TriggerMatch> {
        Self::publish_event(self, event).await
    }

    // -- Bindings --
    fn list_bindings(&self) -> Vec<AgentBinding> {
        Self::list_bindings(self)
    }
    fn add_binding(&self, binding: AgentBinding) {
        Self::add_binding(self, binding);
    }
    fn remove_binding(&self, index: usize) -> Option<AgentBinding> {
        Self::remove_binding(self, index)
    }

    // -- Skills / driver caches / model catalog --
    fn reload_skills(&self) -> crate::SkillReloadOutcome {
        Self::reload_skills(self)
    }
    fn approve_pending_skill(
        &self,
        id: &str,
    ) -> Result<librefang_skills::evolution::EvolutionResult, crate::skill_workshop::WorkshopError>
    {
        Self::approve_pending_skill(self, id)
    }
    fn model_catalog_load(
        &self,
    ) -> arc_swap::Guard<Arc<librefang_runtime::model_catalog::ModelCatalog>> {
        <Self as crate::LlmSubsystemApi>::model_catalog_load(self)
    }
    fn model_catalog_update(
        &self,
        f: &mut dyn FnMut(&mut librefang_runtime::model_catalog::ModelCatalog),
    ) {
        Self::model_catalog_update(self, |catalog| f(catalog));
    }

    // -- Background spawning --
    fn start_background_for_agent(
        self: Arc<Self>,
        agent_id: AgentId,
        name: &str,
        schedule: &librefang_types::agent::ScheduleMode,
    ) {
        LibreFangKernel::start_background_for_agent(&self, agent_id, name, schedule);
    }

    fn background_active_count(&self) -> usize {
        LibreFangKernel::background_active_count(self)
    }

    // -- Additional inherent methods --
    fn agent_has_active_session(&self, agent_id: AgentId) -> bool {
        Self::agent_has_active_session(self, agent_id)
    }
    fn a2a_agents(&self) -> &std::sync::Mutex<Vec<(String, librefang_runtime::a2a::AgentCard)>> {
        <Self as crate::MeshSubsystemApi>::a2a_agents(self)
    }
    fn a2a_tasks(&self) -> &librefang_runtime::a2a::A2aTaskStore {
        <Self as crate::MeshSubsystemApi>::a2a_tasks(self)
    }
    fn context_report(
        &self,
        agent_id: AgentId,
    ) -> KernelResult<librefang_runtime::compactor::ContextReport> {
        Self::context_report(self, agent_id)
    }
    fn context_report_for_session(
        &self,
        agent_id: AgentId,
        session_id: Option<SessionId>,
    ) -> KernelResult<librefang_runtime::compactor::ContextReport> {
        Self::context_report_for_session(self, agent_id, session_id)
    }
    fn effective_mcp_servers_ref(
        &self,
    ) -> &std::sync::RwLock<Vec<librefang_types::config::McpServerConfigEntry>> {
        <Self as crate::McpSubsystemApi>::effective_servers_ref(self)
    }
    fn embedding(
        &self,
    ) -> Option<&Arc<dyn librefang_runtime::embedding::EmbeddingDriver + Send + Sync>> {
        <Self as crate::LlmSubsystemApi>::embedding(self)
    }
    async fn inject_message_for_session(
        &self,
        agent_id: AgentId,
        session_id: Option<SessionId>,
        message: &str,
    ) -> KernelResult<bool> {
        Self::inject_message_for_session(self, agent_id, session_id, message).await
    }
    fn provider_unconfigured_flag(&self) -> &std::sync::atomic::AtomicBool {
        Self::provider_unconfigured_flag(self)
    }
    fn session_usage_cost(&self, agent_id: AgentId) -> KernelResult<(u64, u64, f64)> {
        Self::session_usage_cost(self, agent_id)
    }
    fn set_agent_model(
        &self,
        agent_id: AgentId,
        model: &str,
        explicit_provider: Option<&str>,
    ) -> KernelResult<()> {
        Self::set_agent_model(self, agent_id, model, explicit_provider)
    }
    fn sync_default_model_agents(
        &self,
        old_provider: &str,
        old_model: Option<&str>,
        dm: &librefang_types::config::DefaultModelConfig,
    ) -> Vec<(String, String)> {
        Self::sync_default_model_agents(self, old_provider, old_model, dm)
    }
    async fn notify_model_migrated(
        &self,
        agent_id: &str,
        provider: &str,
        old_model: &str,
        new_model: &str,
        reason: &str,
    ) {
        Self::notify_model_migrated(self, agent_id, provider, old_model, new_model, reason).await;
    }
    fn traces(&self) -> &dashmap::DashMap<AgentId, Vec<librefang_types::tool::DecisionTrace>> {
        <Self as crate::AgentSubsystemApi>::traces(self)
    }
    fn update_hand_agent_runtime_override(
        &self,
        agent_id: AgentId,
        override_config: librefang_hands::HandAgentRuntimeOverride,
    ) -> KernelResult<()> {
        Self::update_hand_agent_runtime_override(self, agent_id, override_config)
    }

    // -- Streaming + handle-aware send_message variants --
    async fn send_message_with_handle(
        &self,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult> {
        Self::send_message_with_handle(self, agent_id, message, kernel_handle).await
    }
    async fn send_message_with_handle_and_blocks(
        &self,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
        content_blocks: Option<Vec<librefang_types::message::ContentBlock>>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult> {
        Self::send_message_with_handle_and_blocks(
            self,
            agent_id,
            message,
            kernel_handle,
            content_blocks,
        )
        .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn send_message_with_incognito(
        &self,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
        sender_context: Option<librefang_channels::types::SenderContext>,
        thinking_override: librefang_types::config::ThinkingOverride,
        session_id_override: Option<SessionId>,
        incognito: bool,
        owner: Option<librefang_types::agent::UserId>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult> {
        Self::send_message_with_incognito(
            self,
            agent_id,
            message,
            kernel_handle,
            sender_context.as_ref(),
            thinking_override,
            session_id_override,
            incognito,
            owner,
        )
        .await
    }
    async fn send_message_streaming_with_routing(
        self: Arc<Self>,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
    ) -> KernelResult<(
        tokio::sync::mpsc::Receiver<librefang_runtime::llm_driver::StreamEvent>,
        tokio::task::JoinHandle<KernelResult<librefang_runtime::agent_loop::AgentLoopResult>>,
    )> {
        LibreFangKernel::send_message_streaming_with_routing(
            &self,
            agent_id,
            message,
            kernel_handle,
        )
        .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn send_message_streaming_with_incognito(
        self: Arc<Self>,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
        sender_context: Option<librefang_channels::types::SenderContext>,
        thinking_override: librefang_types::config::ThinkingOverride,
        session_id_override: Option<SessionId>,
        incognito: bool,
        owner: Option<librefang_types::agent::UserId>,
    ) -> KernelResult<(
        tokio::sync::mpsc::Receiver<librefang_runtime::llm_driver::StreamEvent>,
        tokio::task::JoinHandle<KernelResult<librefang_runtime::agent_loop::AgentLoopResult>>,
    )> {
        LibreFangKernel::send_message_streaming_with_incognito(
            &self,
            agent_id,
            message,
            kernel_handle,
            sender_context.as_ref(),
            thinking_override,
            session_id_override,
            incognito,
            owner,
        )
        .await
    }
    async fn send_message_streaming_with_sender_context_routing_thinking_and_session(
        self: Arc<Self>,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
        sender: librefang_channels::types::SenderContext,
        thinking_override: Option<bool>,
        session_id_override: Option<SessionId>,
    ) -> KernelResult<(
        tokio::sync::mpsc::Receiver<librefang_runtime::llm_driver::StreamEvent>,
        tokio::task::JoinHandle<KernelResult<librefang_runtime::agent_loop::AgentLoopResult>>,
    )> {
        LibreFangKernel::send_message_streaming_with_sender_context_routing_thinking_and_session(
            &self,
            agent_id,
            message,
            kernel_handle,
            &sender,
            thinking_override,
            session_id_override,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_message_streaming_with_reasoning_effort(
        self: Arc<Self>,
        agent_id: AgentId,
        message: &str,
        kernel_handle: Option<Arc<dyn crate::kernel_handle::KernelHandle>>,
        sender: librefang_channels::types::SenderContext,
        thinking_override: Option<bool>,
        reasoning_effort: Option<librefang_types::config::ReasoningMode>,
        session_id_override: Option<SessionId>,
    ) -> KernelResult<(
        tokio::sync::mpsc::Receiver<librefang_runtime::llm_driver::StreamEvent>,
        tokio::task::JoinHandle<KernelResult<librefang_runtime::agent_loop::AgentLoopResult>>,
    )> {
        LibreFangKernel::send_message_streaming_with_reasoning_effort(
            &self,
            agent_id,
            message,
            kernel_handle,
            &sender,
            thinking_override,
            reasoning_effort,
            session_id_override,
        )
        .await
    }

    // -- Spawn-tasks / probe --
    fn spawn_key_validation(self: Arc<Self>) {
        LibreFangKernel::spawn_key_validation(self);
    }
    async fn auto_dream_trigger_manual(
        self: Arc<Self>,
        agent_id: AgentId,
    ) -> crate::auto_dream::TriggerOutcome {
        LibreFangKernel::auto_dream_trigger_manual(self, agent_id).await
    }
    async fn probe_local_provider(
        self: Arc<Self>,
        provider_id: &str,
        base_url: &str,
        log_offline_as_warn: bool,
    ) -> librefang_runtime::provider_health::ProbeResult {
        LibreFangKernel::probe_local_provider(&self, provider_id, base_url, log_offline_as_warn)
            .await
    }

    // -- Channel / trigger / engine accessors and send_message variants --
    fn channel_adapters_ref(
        &self,
    ) -> &dashmap::DashMap<String, Arc<dyn librefang_channels::types::ChannelAdapter>> {
        <Self as crate::MeshSubsystemApi>::channel_adapters_ref(self)
    }
    async fn deliver_cron_output(
        self: Arc<Self>,
        agent_id: AgentId,
        job_name: &str,
        output: &str,
        silent: bool,
        delivery: &librefang_types::scheduler::CronDelivery,
        delivery_targets: &[librefang_types::scheduler::CronDeliveryTarget],
    ) {
        LibreFangKernel::deliver_cron_output(
            &self,
            agent_id,
            job_name,
            output,
            silent,
            delivery,
            delivery_targets,
        )
        .await;
    }
    fn trigger_engine(&self) -> &crate::triggers::TriggerEngine {
        <Self as crate::WorkflowSubsystemApi>::triggers_ref(self)
    }
    fn broadcast_ref(&self) -> &librefang_types::config::BroadcastConfig {
        <Self as crate::MeshSubsystemApi>::broadcast_ref(self)
    }
    fn auto_reply(&self) -> &crate::auto_reply::AutoReplyEngine {
        Self::auto_reply(self)
    }
    async fn one_shot_llm_call(&self, model: &str, prompt: &str) -> Result<String, String> {
        Self::one_shot_llm_call(self, model, prompt).await
    }
    async fn send_message_with_blocks(
        &self,
        agent_id: AgentId,
        message: &str,
        blocks: Vec<librefang_types::message::ContentBlock>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult> {
        Self::send_message_with_blocks(self, agent_id, message, blocks).await
    }
    async fn send_message_with_sender_context(
        &self,
        agent_id: AgentId,
        message: &str,
        sender: librefang_channels::types::SenderContext,
        thinking_override: Option<bool>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult> {
        Self::send_message_with_sender_context_and_thinking(
            self,
            agent_id,
            message,
            &sender,
            thinking_override,
        )
        .await
    }
    async fn run_cron_job_message(
        &self,
        job_id: librefang_types::scheduler::CronJobId,
        caller: crate::cron::ReplayCaller<'_>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult> {
        use crate::cron::ReplayCaller;
        use librefang_types::error::LibreFangError;
        use librefang_types::scheduler::CronAction;

        let job = self.cron().get_job(job_id).ok_or_else(|| {
            KernelError::LibreFang(LibreFangError::ResourceNotFound {
                kind: "cron job".to_string(),
                id: job_id.to_string(),
            })
        })?;
        // The fire writes its rows under `peer_id`, so only the owner — or an authenticated operator — may replay an owned job.
        // A channel caller whose identity did not resolve is refused rather than trusted: the alternative lets "we do not know who this is" author rows in the owner's name.
        let permitted = match (job.peer_id.as_deref(), caller) {
            (None, _) | (Some(_), ReplayCaller::Operator) => true,
            (Some(owner), ReplayCaller::Peer(peer)) => owner == peer,
            (Some(_), ReplayCaller::Unknown) => false,
        };
        if !permitted {
            return Err(KernelError::LibreFang(LibreFangError::CapabilityDenied(
                format!("cron job {job_id} belongs to another sender"),
            )));
        }
        // Only the chat command has ever fired a `SystemEvent` job as an agent turn; the tick and the dashboard route both publish it to the event bus instead. This keeps each path's existing behaviour rather than silently changing one of them.
        let (message, timeout_secs) = match &job.action {
            CronAction::AgentTurn {
                message,
                timeout_secs,
                ..
            } => (message.clone(), *timeout_secs),
            CronAction::SystemEvent { text } => (text.clone(), None),
            CronAction::Workflow { .. } => {
                return Err(KernelError::LibreFang(LibreFangError::InvalidInput(
                    "a workflow schedule runs through the workflow engine, not as an agent turn"
                        .to_string(),
                )))
            }
        };
        let manifest_session_mode = self
            .agents
            .registry
            .get(job.agent_id)
            .map(|entry| entry.manifest.session_mode);
        let fire_session =
            crate::cron::cron_fire_session(&job, manifest_session_mode, chrono::Utc::now());
        let sender = crate::cron::cron_sender_context(&job);
        let fire = self.send_message_full(
            job.agent_id,
            &message,
            self.kernel_handle(),
            None,
            Some(&sender),
            fire_session.session_mode_override,
            None,
            fire_session.session_id_override,
        );
        // Only a job that set `timeout_secs` is bounded: an unset value has always meant "no limit" here, and inventing the tick's 120 s default would newly abort long operator-triggered runs.
        match timeout_secs {
            Some(secs) => {
                match tokio::time::timeout(std::time::Duration::from_secs(secs), fire).await {
                    Ok(result) => result,
                    Err(_) => Err(KernelError::LibreFang(LibreFangError::Internal(format!(
                        "cron job {job_id} timed out after {secs}s"
                    )))),
                }
            }
            None => fire.await,
        }
    }
    async fn send_message_with_blocks_and_sender(
        &self,
        agent_id: AgentId,
        message: &str,
        blocks: Vec<librefang_types::message::ContentBlock>,
        sender: librefang_channels::types::SenderContext,
        thinking_override: Option<bool>,
    ) -> KernelResult<librefang_runtime::agent_loop::AgentLoopResult> {
        Self::send_message_with_blocks_and_sender(
            self,
            agent_id,
            message,
            blocks,
            &sender,
            thinking_override,
        )
        .await
    }

    // -- Test-only / boot-only ops --
    fn data_dir(&self) -> &Path {
        Self::data_dir(self)
    }
    fn install_peer_registry_for_test(
        &self,
        registry: librefang_wire::PeerRegistry,
    ) -> Result<(), librefang_wire::PeerRegistry> {
        Self::install_peer_registry_for_test(self, registry)
    }
    fn set_self_handle(self: Arc<Self>) {
        LibreFangKernel::set_self_handle(&self);
    }

    // -- Async task tracker (#4983) --
    fn register_async_task(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
        kind: librefang_types::task::TaskKind,
        chat_id: Option<String>,
        account_id: Option<String>,
    ) -> librefang_types::task::TaskHandle {
        LibreFangKernel::register_async_task_on(
            self, agent_id, session_id, kind, chat_id, account_id,
        )
    }
    async fn complete_async_task(
        &self,
        task_id: librefang_types::task::TaskId,
        status: librefang_types::task::TaskStatus,
    ) -> KernelResult<bool> {
        LibreFangKernel::complete_async_task(self, task_id, status).await
    }
    fn pending_async_task_count(&self) -> usize {
        LibreFangKernel::pending_async_task_count(self)
    }
    fn injection_senders_ref(
        &self,
    ) -> &dashmap::DashMap<
        (AgentId, SessionId),
        tokio::sync::mpsc::Sender<librefang_types::tool::AgentLoopSignal>,
    > {
        <Self as crate::EventSubsystemApi>::injection_senders_ref(self)
    }
}
