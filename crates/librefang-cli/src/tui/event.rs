//! Event system: crossterm polling, tick timer, streaming bridges.

use crate::commands::automation::WorkflowRunOutcome;
use librefang_kernel::AgentSubsystemApi;
use librefang_kernel::LibreFangKernel;
use librefang_kernel::McpSubsystemApi;
use librefang_kernel::SkillsSubsystemApi;
use librefang_runtime::agent_loop::AgentLoopResult;
use librefang_runtime::llm_driver::StreamEvent;
use librefang_types::agent::AgentId;
use ratatui::crossterm::event::{self, Event as CtEvent, KeyEvent, KeyEventKind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::Duration;

use super::screens::{
    agents::ManifestVersion,
    audit::AuditEntry,
    channels::{ChannelAdapterInfo, ChannelFieldInfo, ChannelInstance, ConfigureRequest},
    config_editor::{parse_config_sections, ConfigSection},
    dashboard::AuditRow,
    extensions::{ExtensionHealthInfo, ExtensionInfo},
    goals::GoalInfo,
    groups::GroupInfo,
    hands::{HandInfo, HandInstanceInfo},
    logs::LogEntry,
    memory::{AgentEntry, KvPair},
    models::ModelRow,
    peers::PeerInfo,
    security::SecurityFeature,
    sessions::SessionInfo,
    settings::{
        BackupInfo, ModelInfo, ProviderInfo, TestResult, ToolInfo, VaultKeyInfo, VaultKeySource,
    },
    skills::{ClawHubResult, McpServerInfo, SkillInfo},
    templates::{self, ProviderAuth, TemplateInfo, TemplateSource},
    triggers::TriggerInfo,
    usage::{AgentUsage, ModelUsage, UsageSummary},
    workflows::{WorkflowInfo, WorkflowParamField, WorkflowParamsFetch, WorkflowRun},
};

// ── BackendRef ──────────────────────────────────────────────────────────────

/// Lightweight reference to the active backend, for passing to spawn functions.
#[derive(Clone)]
pub enum BackendRef {
    Daemon {
        base_url: String,
        /// API key for `Authorization: Bearer` auth, if the daemon requires it.
        api_key: Option<String>,
    },
    InProcess(Arc<LibreFangKernel>),
}

/// Why a TUI fetch produced no data.
///
/// The two arms need different words in front of the operator, which is the
/// whole reason they are separate: `RequiresDaemon` will never succeed while
/// the TUI is attached to an in-process kernel, so advising a retry is wrong,
/// whereas `Error` is exactly the case where retrying is right. Collapsing
/// them — or sending nothing, which is what these helpers used to do — leaves
/// one blank screen meaning all of "failed", "unsupported here" and
/// "genuinely empty" (#8141).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchFailure {
    /// The data lives behind the daemon HTTP API and the TUI is attached
    /// in-process, so there is nothing to reach.
    RequiresDaemon,
    /// The request went out and did not come back usable — transport error,
    /// non-success status, or a body that would not decode.
    Error(String),
}

/// How much of a `POST /api/config/set` write is actually in effect.
///
/// The endpoint answers HTTP 200 for all three, so `is_success()` alone cannot
/// tell them apart — and the two that are not a clean apply are exactly the ones
/// an operator must be told about, because the value on screen after the refetch
/// is read from the live kernel config rather than from `config.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigSaveOutcome {
    /// Written to `config.toml` and hot-reloaded — what is on screen is live.
    Applied,
    /// Written and accepted, but the running kernel keeps the old value until a
    /// restart (`applied_partial` / `restart_required`).
    RestartRequired,
    /// Written to `config.toml`, but the hot-reload failed and the live value is
    /// still the old one. Carries the daemon's `reload_error`.
    ReloadFailed(String),
}

// ── AppEvent ────────────────────────────────────────────────────────────────

/// Unified application event.
#[allow(clippy::large_enum_variant)] // AgentLoopResult is inherently large
pub enum AppEvent {
    /// A crossterm key press event (filtered to Press only).
    Key(KeyEvent),
    /// Periodic tick for animations (spinners, etc.).
    Tick,
    /// Terminal was resized to the given (width, height).
    Resize(u16, u16),
    /// Bracketed-paste text received from the terminal.
    Paste(String),
    /// A streaming event from the LLM (daemon SSE or kernel mpsc).
    Stream(StreamEvent),
    /// The streaming agent loop finished.
    StreamDone(Result<AgentLoopResult, String>),
    /// The kernel finished booting in the background.
    KernelReady(Arc<LibreFangKernel>),
    /// The kernel failed to boot.
    KernelError(String),
    /// An agent was successfully spawned (daemon mode).
    AgentSpawned {
        id: String,
        name: String,
    },
    /// Agent spawn failed.
    AgentSpawnError(String),
    /// Daemon detection result from background thread.
    DaemonDetected {
        url: Option<String>,
        agent_count: u64,
    },

    // ── New tab events ──────────────────────────────────────────────────────
    /// Dashboard data loaded.
    DashboardData {
        agent_count: u64,
        uptime_secs: u64,
        version: String,
        provider: String,
        model: String,
    },
    /// Audit trail loaded.
    AuditLoaded(Vec<AuditRow>),
    /// Auto-dream status loaded. Surfaces on the Dashboard's dream strip.
    DreamsLoaded {
        enabled: bool,
        rows: Vec<crate::tui::screens::dashboard::DreamRow>,
    },
    /// Channel instances and the sidecar catalog loaded together — both come
    /// from the single `GET /api/channels` listing, split by `configured`.
    ChannelListLoaded {
        instances: Vec<ChannelInstance>,
        adapters: Vec<ChannelAdapterInfo>,
    },
    /// A `[[sidecar_channels]]` instance was written. Carries the instance
    /// name, not the adapter, because that is what the operator named.
    ChannelInstanceSaved {
        instance_name: String,
        restart_required: bool,
        /// Secret field keys already exported in the daemon's own process
        /// environment. `build_spawn_env` resolves those ahead of the
        /// `secrets.env` line this save just wrote, so the value the operator
        /// typed does not take effect until the variable is unset and the
        /// daemon restarted — a "saved" with no warning would be a lie.
        shadowed_secrets: Vec<String>,
    },
    /// A `[[sidecar_channels]]` instance was removed.
    ChannelInstanceDeleted(String),
    /// A manual channel reload finished, with the number of adapters started.
    ChannelsReloaded(u64),
    /// Workflow list loaded.
    WorkflowListLoaded(Vec<WorkflowInfo>),
    /// Workflow runs loaded for a specific workflow.
    ///
    /// `runs` is `None` when the fetch did not produce a run list — a
    /// transport error, a non-2xx status, or a body that was not the expected
    /// array. The screen then keeps whatever it was already showing instead of
    /// blanking to "No runs yet", which is what a transient 500 or an expired
    /// API key used to do once per keypress and would now do every two seconds.
    ///
    /// `clear_loading` is false for the background auto-refresh. The `loading`
    /// flag belongs to a load the operator asked for and is rendered by both
    /// the workflow list and the run-result pane; a poll landing just after
    /// they launched a run would otherwise drop the run-result spinner while
    /// the run is still executing.
    WorkflowRunsLoaded {
        runs: Option<Vec<WorkflowRun>>,
        clear_loading: bool,
    },
    /// Workflow run completed.
    WorkflowRunResult(String),
    /// Workflow created successfully.
    WorkflowCreated(String),
    /// Workflow declared parameters loaded for the run-input form. Every
    /// fetch outcome arrives here — declared parameters, "declares none",
    /// or "could not consult the schema" (see [`WorkflowParamsFetch`]).
    WorkflowParamsLoaded(crate::tui::screens::workflows::WorkflowParamsFetch),
    /// Trigger list loaded.
    TriggerListLoaded(Vec<TriggerInfo>),
    /// Trigger created.
    TriggerCreated(String),
    /// Trigger deleted.
    TriggerDeleted(String),
    /// Agent killed successfully.
    AgentKilled {
        id: String,
    },
    /// Agent kill failed.
    AgentKillError(String),
    /// Generic fetch error for any tab.
    FetchError(String),

    // ── New screen events ──────────────────────────────────────────────────
    /// Sessions loaded.
    SessionsLoaded(Vec<SessionInfo>),
    /// Session deleted.
    SessionDeleted(String),
    /// Memory agents loaded (for agent selector).
    MemoryAgentsLoaded(Vec<AgentEntry>),
    MemoryConfigLoaded(crate::tui::screens::memory::MemoryConfigView),
    /// The result of a `PATCH /api/memory/config`.
    ///
    /// Carries the failure reason rather than a bare `false`: a connection
    /// error, a 400 and a 500 need different operator responses, and "Save
    /// failed" with no detail is the report that arrives as a bug with nothing
    /// to act on.
    MemoryConfigSaved(Result<(), FetchFailure>),
    /// The memory config could not be read — see [`FetchFailure`].
    ///
    /// Sent instead of staying silent: without it the Memory screen keeps
    /// whatever it had (usually nothing) and the operator cannot tell a 5xx
    /// from an empty config from a request that never went out (#8141).
    MemoryConfigFailed(FetchFailure),
    /// The agent's `[workspaces]` table, as `(name, path, mode)` rows.
    ///
    /// The middle field is the edit session the fetch was spawned for.
    /// Without it the handler could only ask "is this the first reply since
    /// the last `w`", which `w` → `Esc` → `w` resets — so a reply to the
    /// first `w` that arrived after the second one had loaded was accepted
    /// and the newer one discarded (#7835).
    AgentWorkspacesLoaded(String, u64, Vec<(String, String, String)>),
    /// The shared-folders write came back 2xx. The second field is the edit
    /// session that staged it, so a save landing after `Esc` + `w` (same
    /// agent, same sub-screen, new session) is dropped instead of closing
    /// the new editor and stamping its status line (#7835 review).
    AgentWorkspacesUpdated(String, u64),
    /// Memory KV pairs loaded.
    MemoryKvLoaded(Vec<KvPair>),
    /// Memory KV saved.
    MemoryKvSaved {
        key: String,
    },
    /// Memory KV deleted.
    MemoryKvDeleted(String),
    /// Skills loaded.
    SkillsLoaded(Vec<SkillInfo>),
    /// ClawHub results loaded.
    ClawHubLoaded(Vec<ClawHubResult>),
    /// Skill installed.
    SkillInstalled(String),
    /// Skill uninstalled.
    SkillUninstalled(String),
    /// MCP servers loaded.
    McpServersLoaded(Vec<McpServerInfo>),
    /// Templates providers loaded (auth status).
    TemplateProvidersLoaded(Vec<ProviderAuth>),
    /// Manifest-backed agent types from `GET /api/templates` (#7760).
    AgentTemplatesLoaded(Vec<TemplateInfo>),
    /// The verbatim `agent.toml` for one manifest-backed agent type.
    /// `None` means it could not be read; the screen reports that rather than spawning something it made up.
    TemplateTomlLoaded {
        name: String,
        toml: Option<String>,
    },
    /// Result of promoting an agent type to the registry.
    AgentTypePromoted {
        name: String,
        result: Result<String, String>,
    },
    /// Result of restoring an agent type from the registry.
    RegistryRestoreResult {
        name: String,
        ok: bool,
        message: String,
    },
    /// Template version history loaded — rows on success, a localized failure message otherwise.
    TemplateHistoryLoaded {
        name: String,
        result: Result<Vec<TemplateVersionRow>, String>,
    },
    /// Result of restoring a template to one specific historical version.
    TemplateVersionRestoreResult {
        name: String,
        ok: bool,
        message: String,
    },
    /// Security features loaded.
    SecurityLoaded(Vec<SecurityFeature>),
    /// Security chain verification result.
    SecurityChainVerified {
        valid: bool,
        message: String,
    },
    /// Audit entries loaded (full audit screen).
    AuditEntriesLoaded(Vec<AuditEntry>),
    /// Audit chain verified.
    AuditChainVerified(bool),
    /// Usage summary loaded.
    UsageSummaryLoaded(UsageSummary),
    /// Usage by model loaded.
    UsageByModelLoaded(Vec<ModelUsage>),
    /// Usage by agent loaded.
    UsageByAgentLoaded(Vec<AgentUsage>),
    /// Settings providers loaded.
    SettingsProvidersLoaded(Vec<ProviderInfo>),
    /// Settings models loaded.
    SettingsModelsLoaded(Vec<ModelInfo>),
    /// Settings tools loaded.
    SettingsToolsLoaded(Vec<ToolInfo>),
    /// Settings auxiliary LLM chains loaded.
    SettingsAuxiliaryLoaded(std::collections::BTreeMap<String, Vec<String>>),
    /// Provider key saved.
    ProviderKeySaved(String),
    /// Provider key deleted.
    ProviderKeyDeleted(String),
    /// Provider test result.
    ProviderTestResult(TestResult),
    /// Writable vault keys, whether each is in the vault, and where the daemon
    /// resolves it from (#8164).
    VaultKeysLoaded(Vec<VaultKeyInfo>),
    /// A vault key was stored; carries the key name and the source the daemon
    /// resolves it from *after* the write, never the value. The source is what
    /// stops the confirmation from claiming success on a host whose environment
    /// overrides the key and makes the stored value inert.
    VaultKeySaved(String, VaultKeySource),
    /// A vault key was cleared; carries the key name and the source that remains.
    /// `Environment` means the clear revoked nothing the daemon actually uses.
    VaultKeyDeleted(String, VaultKeySource),
    /// Model catalogue loaded for the Models screen (refs #7774).
    ModelCatalogLoaded(Vec<ModelRow>),
    /// One model's operator capacity limits were persisted; carries the
    /// `provider:model_id` override key.
    ModelLimitsSaved(String),
    /// One model's operator capacity limits were dropped back to the catalog.
    ModelLimitsReset(String),
    /// Config sections resolved from the schema plus the live values (#8165).
    ConfigSectionsLoaded(Vec<ConfigSection>),
    /// One `POST /api/config/set` write landed; carries the config path and how
    /// much of the write is actually in effect.
    ConfigValueSaved {
        path: String,
        outcome: ConfigSaveOutcome,
    },
    /// Backup archives listed.
    BackupsLoaded(Vec<BackupInfo>),
    /// A new archive was written.
    BackupCreated(String),
    /// An archive was deleted.
    BackupDeleted(String),
    /// A restore finished. `errors` counts entries the daemon could not write.
    BackupRestored {
        filename: String,
        restored_files: u64,
        errors: usize,
    },
    /// Peers loaded.
    PeersLoaded(Vec<PeerInfo>),
    /// User groups loaded (#7745).
    GroupsLoaded(Vec<GroupInfo>),
    /// Log entries loaded.
    LogsLoaded(Vec<LogEntry>),
    /// Goals loaded.
    GoalsLoaded(Vec<GoalInfo>),
    /// Live run state fetched for one goal.
    /// The goal's run state could not be read — see [`FetchFailure`].
    ///
    /// Distinct from `GoalRunLoaded` with an absent run: a goal that never
    /// ran legitimately answers `{"running": false}`, whereas this means the
    /// answer never arrived. The start/stop toggle keys off the live phase,
    /// so conflating the two leaves the operator unable to tell a finished
    /// run from a failed fetch (#8141).
    GoalRunFailed {
        goal_id: String,
        failure: FetchFailure,
    },
    GoalRunLoaded {
        goal_id: String,
        phase: Option<String>,
        iteration: Option<u32>,
        max_iterations: Option<u32>,
        verify_max_retries: Option<u32>,
    },
    /// Goal created.
    GoalCreated(String),
    /// Goal deleted.
    GoalDeleted(String),
    /// Goal run started.
    GoalRunStarted(String),
    /// Goal run stopped.
    GoalRunStopped(String),
    /// A goal run was checkpointed and paused.
    GoalRunPaused(String),
    /// A paused goal run was resumed from its checkpoint.
    GoalRunResumed(String),
    /// Hand definitions loaded (marketplace).
    HandsLoaded(Vec<HandInfo>),
    /// Active hand instances loaded.
    ActiveHandsLoaded(Vec<HandInstanceInfo>),
    /// Hand activated.
    HandActivated(String),
    /// Hand deactivated.
    HandDeactivated(String),
    /// Hand paused.
    HandPaused(String),
    /// Hand resumed.
    HandResumed(String),
    /// Extensions loaded (available + installed).
    ExtensionsLoaded(Vec<ExtensionInfo>),
    /// Extension health loaded.
    ExtensionHealthLoaded(Vec<ExtensionHealthInfo>),
    /// Extension installed.
    ExtensionInstalled(String),
    /// Extension removed.
    ExtensionRemoved(String),
    /// Extension reconnected.
    ExtensionReconnected(String, usize),
    /// Agent skills loaded (for edit screen).
    AgentSkillsLoaded {
        assigned: Vec<String>,
        available: Vec<String>,
    },
    /// Agent MCP servers loaded (for edit screen).
    AgentMcpServersLoaded {
        assigned: Vec<String>,
        available: Vec<String>,
    },
    /// Agent skills updated.
    AgentSkillsUpdated(String),
    /// Agent MCP servers updated.
    AgentMcpServersUpdated(String),
    /// Agent channel allowlist loaded (for edit screen).
    AgentChannelsLoaded {
        assigned: Vec<String>,
        available: Vec<String>,
    },
    /// Agent channel allowlist updated.
    AgentChannelsUpdated(String),
    /// Agent token usage loaded.
    ///
    /// Carries the id it was fetched for: the two HTTP calls behind it are
    /// sequential, so a selection change can land between the request and the
    /// answer, and figures with no id on them paint under whatever name is on
    /// screen when they arrive.
    AgentTokenUsageLoaded {
        agent_id: String,
        usage: crate::tui::screens::agents::AgentTokenUsage,
    },
    /// The agent's current inference parameters, plus the model's own limits so
    /// the editor's ladders can stop where the endpoint does. A `null` in
    /// `model` is the inherit state and stays `null` here.
    AgentModelParamsLoaded {
        model: serde_json::Value,
        context_cap: Option<u64>,
        output_cap: Option<u64>,
    },
    /// Inference parameters saved. `warnings` carries the advisory over-limit
    /// messages the endpoint returned — the values were stored as asked.
    AgentModelParamsUpdated {
        id: String,
        warnings: Vec<String>,
    },
    /// Agent model routing loaded (for the routing editor). `available` is the
    /// resolved profile catalog; `allowed_profiles` is this agent's allowlist.
    AgentModelRoutingLoaded {
        mode: String,
        allowed_profiles: Vec<String>,
        cost_budget: Option<String>,
        /// The fallback profile used when nothing else matches. Not
        /// editable from this screen — carried through so a save that
        /// only touches mode/allowlist/budget does not silently clear it
        /// (#7781 review).
        default_profile: Option<String>,
        /// The per-agent router bypass (`AgentRouterOverride::fixed`). Not
        /// editable from this screen — carried through for the same reason
        /// as `default_profile`: an InProcess save that hardcoded this to
        /// `false` would silently re-enable routing for an agent an
        /// operator opted out (#7781 review).
        fixed: bool,
        available: Vec<String>,
        /// The kernel runs in Stable mode, which runs no router, so nothing this editor saves takes effect until the mode changes (#8446).
        stable_mode: bool,
        /// `agent.toml: pinned_model`, the model Stable mode runs; `None` means the manifest model.
        pinned_model: Option<String>,
    },
    /// Agent model routing updated.
    AgentModelRoutingUpdated(String),
    /// The agent's recorded manifest snapshots, newest first.
    /// An empty vector is a real answer — an agent whose manifest was never persisted has none.
    ///
    /// `agent_id` is the agent the fetch was issued for.
    /// This pane renders another agent's entire `agent.toml`, so a response that outlived its request has to be droppable rather than displayed under whichever header is open now.
    AgentManifestHistoryLoaded {
        agent_id: String,
        versions: Vec<ManifestVersion>,
    },
    /// The agent's manifest snapshots could not be read — see [`FetchFailure`].
    ///
    /// Separate from the catch-all `FetchError` so that clearing the history pane's loading flag is scoped to a history failure, instead of any agent-tab fetch failure standing in for one.
    AgentManifestHistoryFailed {
        agent_id: String,
        failure: FetchFailure,
    },
    /// Comms topology loaded.
    CommsTopologyLoaded {
        nodes: Vec<super::screens::comms::CommsNode>,
        edges: Vec<super::screens::comms::CommsEdge>,
    },
    /// Comms events loaded.
    CommsEventsLoaded(Vec<super::screens::comms::CommsEventItem>),
    /// Comms send result.
    CommsSendResult(String),
    /// Comms task post result.
    CommsTaskResult(String),

    // ── Async chat helpers (previously blocking on the event-loop thread) ──
    /// Agent model label fetched for chat header.
    ChatModelLabelLoaded {
        agent_id: String,
        label: String,
    },
    /// Model list loaded for the model picker in chat.
    ChatModelsForPicker(Vec<super::screens::chat::ModelEntry>),
    /// Agent list loaded for the /agents chat command.
    ChatAgentListLoaded(Vec<String>),
}

/// Spawn the crossterm polling + tick thread. Returns sender + receiver.
pub fn spawn_event_thread(
    tick_rate: Duration,
) -> (mpsc::Sender<AppEvent>, mpsc::Receiver<AppEvent>) {
    let (tx, rx) = mpsc::channel();
    let poll_tx = tx.clone();

    std::thread::spawn(move || {
        loop {
            if event::poll(tick_rate).unwrap_or(false) {
                if let Ok(ev) = event::read() {
                    let sent = match ev {
                        // CRITICAL: only forward Press events — Windows sends
                        // Release and Repeat too, which causes double/triple input
                        CtEvent::Key(key) if key.kind == KeyEventKind::Press => {
                            poll_tx.send(AppEvent::Key(key))
                        }
                        CtEvent::Resize(w, h) => poll_tx.send(AppEvent::Resize(w, h)),
                        CtEvent::Paste(text) => poll_tx.send(AppEvent::Paste(text)),
                        _ => Ok(()),
                    };
                    if sent.is_err() {
                        break;
                    }
                }
            } else {
                // No event within tick_rate → send tick for spinner animations
                if poll_tx.send(AppEvent::Tick).is_err() {
                    break;
                }
            }
        }
    });

    (tx, rx)
}

// ── Stream cancellation ─────────────────────────────────────────────────────

/// A cancellation token for a background SSE/in-process stream thread.
///
/// Setting the flag to `true` causes the thread to stop reading and exit on
/// its next iteration. Dropping the token without cancelling is a no-op.
#[derive(Clone)]
pub struct StreamCancelToken(Arc<AtomicBool>);

impl StreamCancelToken {
    fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    /// Signal the stream thread to stop.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

// ── Original spawn functions ────────────────────────────────────────────────

/// Detect daemon in a background thread (non-blocking).
pub fn spawn_daemon_detect(tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || {
        let url = crate::find_daemon();
        let mut agent_count = 0u64;

        if let Some(ref u) = url {
            if let Ok(client) = crate::http_client::client_builder()
                .timeout(Duration::from_secs(2))
                .build()
            {
                if let Ok(resp) = client.get(format!("{u}/api/status")).send() {
                    if let Ok(body) = resp.json::<serde_json::Value>() {
                        agent_count = body["agent_count"].as_u64().unwrap_or(0);
                    }
                }
            }
        }

        let _ = tx.send(AppEvent::DaemonDetected { url, agent_count });
    });
}

/// Process-lifetime tokio runtime for the TUI's long-lived background tasks.
///
/// The TUI's `main()` is plain `fn main()` and its event loop is synchronous, so async work is normally done on throwaway per-operation runtimes.
/// That does not work for the kernel's `spawn_*` sweep loops: they must be spawned from a runtime context (`Handle::current()`) **and** the runtime has to outlive the spawn call, otherwise the loop is aborted the moment the throwaway runtime drops.
///
/// The `OnceLock` is never dropped (statics aren't), so tasks spawned onto this handle live until the process exits.
fn tui_runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("librefang-tui-bg")
            // Same 2 MiB -> 8 MiB worker stack rationale as the daemon and the desktop embedded server (refs #6659): the TUI's in-process mode (`InProcess(Arc<LibreFangKernel>)`) runs the same `agent_send` / workflow-step turn chain as those, so it can restack the same fat frames.
            .thread_stack_size(8 * 1024 * 1024)
            .build()
            .expect("Failed to create Tokio runtime")
    })
}

/// Run `fut` to completion on the shared TUI runtime.
///
/// The replacement for the per-operation `Runtime::new()` the TUI used to build.
/// Besides the obvious cost of standing up a thread pool per click, a throwaway runtime **aborts every task detached during the call** the moment it drops — `reset_session` spawns the session-summary write that way, so `/new` was silently dropping summaries.
/// Running on a runtime that outlives the call lets those tasks finish.
///
/// # Panics
///
/// `block_on` panics when called from a thread that is already driving tokio tasks ("Cannot start a runtime from within a runtime").
/// Every TUI caller is either the main thread or a `std::thread::spawn`'d worker, neither of which is a runtime worker thread, so this is safe here — but do not call it from inside an async task.
pub(crate) fn block_on_tui<F: std::future::Future>(fut: F) -> F::Output {
    tui_runtime().block_on(fut)
}

/// Spawn the kernel's long-lived background sweep loops onto the TUI runtime.
///
/// Call this from the sync TUI event loop once the kernel is ready.
/// The `EnterGuard` is scoped to this function because that is all that needs a runtime context — the sweep loop itself runs on the runtime's own worker threads once spawned.
pub fn spawn_kernel_background_tasks(kernel: Arc<LibreFangKernel>) {
    let _guard = tui_runtime().enter();
    kernel.spawn_approval_sweep_task();
}

/// Spawn a background thread that boots the kernel.
pub fn spawn_kernel_boot(config: Option<std::path::PathBuf>, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || {
        // Boot inside the process-lifetime runtime's context so any tokio::spawn calls during boot (e.g. publish_event via set_self_handle) find the reactor *and* survive past this thread — a throwaway runtime here would abort them on drop.
        let _guard = tui_runtime().enter();

        match LibreFangKernel::boot(config.as_deref()) {
            Ok(k) => {
                let k = Arc::new(k);
                k.set_self_handle();
                let _ = tx.send(AppEvent::KernelReady(k));
            }
            Err(e) => {
                let _ = tx.send(AppEvent::KernelError(format!("{e}")));
            }
        }
    });
}

/// Spawn a background thread for in-process streaming.
///
/// Returns a [`StreamCancelToken`] that the caller can use to abort the stream
/// when the user navigates away or starts a new chat session.
pub fn spawn_inprocess_stream(
    kernel: Arc<LibreFangKernel>,
    agent_id: AgentId,
    message: String,
    tx: mpsc::Sender<AppEvent>,
) -> StreamCancelToken {
    let token = StreamCancelToken::new();
    let cancel = token.clone();
    std::thread::Builder::new()
        .name("librefang-tui-stream".into())
        // This thread runs `block_on_tui`, so the outermost agent turn is polled on *its* stack, not on `tui_runtime()`'s worker threads -- `thread_stack_size` on that runtime's builder does not cover it, same gap the desktop server thread had (refs #6659).
        // `send_message_streaming_with_routing` is the same `agent_send` / workflow-step turn chain the daemon and desktop size for, so give this thread the same headroom.
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            // The shared runtime, not a throwaway: the agent loop detaches tasks (tool executions, memory writes) that must outlive this turn.
            match block_on_tui(kernel.send_message_streaming_with_routing(agent_id, &message, None))
            {
                Ok((mut rx, handle)) => {
                    block_on_tui(async {
                        while let Some(ev) = rx.recv().await {
                            if cancel.is_cancelled() {
                                break;
                            }
                            if tx.send(AppEvent::Stream(ev)).is_err() {
                                return;
                            }
                        }
                        if cancel.is_cancelled() {
                            return;
                        }
                        let result = handle
                            .await
                            .map_err(|e| e.to_string())
                            .and_then(|r| r.map_err(|e| e.to_string()));
                        let _ = tx.send(AppEvent::StreamDone(result));
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::StreamDone(Err(format!("{e}"))));
                }
            }
        })
        .expect("failed to spawn librefang-tui-stream thread");
    token
}

/// Spawn a background thread for daemon SSE streaming.
///
/// Returns a [`StreamCancelToken`] that the caller can use to abort the stream
/// when the user navigates away or starts a new chat session.
pub fn spawn_daemon_stream(
    base_url: String,
    agent_id: String,
    message: String,
    api_key: Option<String>,
    tx: mpsc::Sender<AppEvent>,
) -> StreamCancelToken {
    let token = StreamCancelToken::new();
    let cancel = token.clone();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Read};

        let client = make_daemon_client_with_timeout(api_key.as_deref(), Duration::from_secs(300));

        let url = format!("{base_url}/api/agents/{agent_id}/message/stream");
        let resp = client
            .post(&url)
            .json(&serde_json::json!({"message": message}))
            .send();

        let resp = match resp {
            Ok(r) if r.status().is_success() => r,
            Ok(_) => {
                let fallback = daemon_fallback(&base_url, &agent_id, &message, api_key.as_deref());
                let _ = tx.send(AppEvent::StreamDone(fallback));
                return;
            }
            Err(e) => {
                let _ = tx.send(AppEvent::StreamDone(Err(crate::i18n::t_args(
                    "tui-event-stream-connection-failed",
                    &[("error", &e.to_string())],
                ))));
                return;
            }
        };

        struct RespReader(reqwest::blocking::Response);
        impl Read for RespReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0.read(buf)
            }
        }

        // Accumulate usage across all iterations (tool-use loops send
        // multiple ContentComplete events — one per LLM call).  Do NOT
        // return early on "done": true — the SSE stream continues until
        // the server closes the connection after the agent loop finishes.
        let mut total_input_tokens: u64 = 0;
        let mut total_output_tokens: u64 = 0;

        let reader = BufReader::new(RespReader(resp));
        for line in reader.lines() {
            if cancel.is_cancelled() {
                return;
            }
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            if line.is_empty() || line.starts_with("event:") {
                continue;
            }
            if let Some(data) = line.strip_prefix("data: ") {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(data) {
                    if let Some(content) = json.get("content").and_then(|c| c.as_str()) {
                        let _ = tx.send(AppEvent::Stream(StreamEvent::TextDelta {
                            text: content.to_string(),
                        }));
                    }
                    if let Some(tool) = json.get("tool").and_then(|t| t.as_str()) {
                        if json.get("input").is_none() {
                            let _ = tx.send(AppEvent::Stream(StreamEvent::ToolUseStart {
                                id: String::new(),
                                name: tool.to_string(),
                            }));
                        } else {
                            let _ = tx.send(AppEvent::Stream(StreamEvent::ToolUseEnd {
                                id: String::new(),
                                name: tool.to_string(),
                                input: json["input"].clone(),
                            }));
                        }
                    }
                    if json.get("done").and_then(|d| d.as_bool()) == Some(true) {
                        let usage = json.get("usage").cloned().unwrap_or_default();
                        total_input_tokens += usage
                            .get("input_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        total_output_tokens += usage
                            .get("output_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        // Forward as ContentComplete so the UI can update
                        // token display, but do NOT terminate — the agent
                        // loop may continue with tool results.
                        let _ = tx.send(AppEvent::Stream(StreamEvent::ContentComplete {
                            stop_reason: librefang_types::message::StopReason::EndTurn,
                            usage: librefang_types::message::TokenUsage {
                                input_tokens: total_input_tokens,
                                output_tokens: total_output_tokens,
                                ..Default::default()
                            },
                        }));
                    }
                }
            }
        }

        // Connection closed — agent loop is truly done.
        let _ = tx.send(AppEvent::StreamDone(Ok(AgentLoopResult {
            queued: None,
            hit_iteration_cap: false,
            truncated_by_continuation: false,
            response: String::new(),
            total_usage: librefang_types::message::TokenUsage {
                input_tokens: total_input_tokens,
                output_tokens: total_output_tokens,
                ..Default::default()
            },
            iterations: 0,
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
            // TUI doesn't use the session-slice index; N/A.
            new_messages_start: 0,
            skill_evolution_suggested: false,
            owner_notice: None,
            // The TUI streams over the daemon's SSE bridge, which does
            // not surface the fallback-chain provider tag. Metering on
            // the daemon side has already billed against the right
            // provider; no value to forward here.
            actual_provider: None,
            actual_model: None,
        })));
    });
    token
}

/// Blocking fallback for daemon chat (non-streaming).
fn daemon_fallback(
    base_url: &str,
    agent_id: &str,
    message: &str,
    api_key: Option<&str>,
) -> Result<AgentLoopResult, String> {
    let client = make_daemon_client_with_timeout(api_key, Duration::from_secs(120));

    let resp = client
        .post(format!("{base_url}/api/agents/{agent_id}/message"))
        .json(&serde_json::json!({"message": message}))
        .send()
        .map_err(|e| e.to_string())?;

    let body: serde_json::Value = resp.json().map_err(|e| e.to_string())?;

    if let Some(response) = body.get("response").and_then(|r| r.as_str()) {
        let input_tokens = body["input_tokens"].as_u64().unwrap_or(0);
        let output_tokens = body["output_tokens"].as_u64().unwrap_or(0);
        Ok(AgentLoopResult {
            queued: None,
            hit_iteration_cap: false,
            truncated_by_continuation: false,
            response: response.to_string(),
            total_usage: librefang_types::message::TokenUsage {
                input_tokens,
                output_tokens,
                ..Default::default()
            },
            iterations: body["iterations"].as_u64().unwrap_or(0) as u32,
            cost_usd: body["cost_usd"].as_f64(),
            silent: false,
            directives: Default::default(),
            decision_traces: Vec::new(),
            memories_saved: Vec::new(),
            memories_used: Vec::new(),
            memory_conflicts: Vec::new(),
            provider_not_configured: false,
            experiment_context: None,
            latency_ms: 0,
            // TUI doesn't use the session-slice index; N/A.
            new_messages_start: 0,
            skill_evolution_suggested: false,
            owner_notice: None,
            // Daemon's `POST /agents/<id>/message` JSON shape does not
            // include the fallback-chain provider tag. Metering on the
            // daemon side has already billed against the right
            // provider; no value to forward here.
            actual_provider: None,
            actual_model: None,
        })
    } else {
        Err(daemon_error_reason(&body)
            .unwrap_or("Unknown error")
            .to_string())
    }
}

/// Spawn a background thread that spawns an agent on the daemon.
pub fn spawn_daemon_agent(
    base_url: String,
    toml_content: String,
    api_key: Option<String>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || {
        let client = make_daemon_client_with_timeout(api_key.as_deref(), Duration::from_secs(30));

        let resp = client
            .post(format!("{base_url}/api/agents"))
            .json(&serde_json::json!({"manifest_toml": toml_content}))
            .send();

        match resp {
            Ok(r) => {
                let body: serde_json::Value = r.json().unwrap_or_default();
                if let Some(id) = body.get("agent_id").and_then(|v| v.as_str()) {
                    let name = body["name"].as_str().unwrap_or("agent").to_string();
                    let _ = tx.send(AppEvent::AgentSpawned {
                        id: id.to_string(),
                        name,
                    });
                } else {
                    let _ = tx.send(AppEvent::AgentSpawnError(
                        body["error"]
                            .as_str()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| {
                                crate::i18n::t("tui-event-agent-spawn-failed-fallback")
                            }),
                    ));
                }
            }
            Err(e) => {
                let _ = tx.send(AppEvent::AgentSpawnError(format!("{e}")));
            }
        }
    });
}

// ── New spawn functions for tabs ────────────────────────────────────────────

/// Fetch dashboard data in background.
pub fn spawn_fetch_dashboard(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());

            send_fetched(&tx, || {
                let body = fetch_json(client.get(format!("{base_url}/api/status")).send(), || {
                    crate::i18n::t("tui-event-dashboard-status-fetch-failed")
                })?;
                Ok(parse_dashboard_status(&body))
            });

            // Try to fetch audit trail
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/audit/recent")).send(),
                    || crate::i18n::t("tui-event-dashboard-audit-fetch-failed"),
                )?;
                Ok(AppEvent::AuditLoaded(parse_audit_rows(&body)))
            });

            // Try to fetch auto-dream status. Silent skip on any failure —
            // this endpoint is optional and the dashboard should keep
            // working if auto-dream is not wired up.
            // The status is consulted first: a rejection's JSON error body would otherwise decode as `enabled: false`, reporting a failure as "auto-dream is off".
            if let Ok(resp) = daemon_response(
                client
                    .get(format!("{base_url}/api/auto-dream/status"))
                    .send(),
                String::new,
            ) {
                if let Ok(body) = resp.json::<serde_json::Value>() {
                    let enabled = body
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let rows: Vec<crate::tui::screens::dashboard::DreamRow> = body
                        .get("agents")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|a| {
                                    let progress = a.get("progress")?;
                                    if progress.is_null() {
                                        return None;
                                    }
                                    Some(crate::tui::screens::dashboard::DreamRow {
                                        agent_name: a
                                            .get("agent_name")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("?")
                                            .to_string(),
                                        status: progress
                                            .get("status")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("?")
                                            .to_string(),
                                        phase: progress
                                            .get("phase")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string(),
                                        memories_touched: progress
                                            .get("memories_touched")
                                            .and_then(|v| v.as_array())
                                            .map(|a| a.len() as u32)
                                            .unwrap_or(0),
                                        tool_use_count: progress
                                            .get("tool_use_count")
                                            .and_then(|v| v.as_u64())
                                            .unwrap_or(0)
                                            as u32,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let _ = tx.send(AppEvent::DreamsLoaded { enabled, rows });
                }
            }
        }
        BackendRef::InProcess(kernel) => {
            let count = kernel.agent_registry_ref().count() as u64;
            let _ = tx.send(AppEvent::DashboardData {
                agent_count: count,
                uptime_secs: 0,
                version: env!("CARGO_PKG_VERSION").to_string(),
                provider: String::new(),
                model: String::new(),
            });
            // In-process mode doesn't have a REST audit endpoint yet
            let _ = tx.send(AppEvent::AuditLoaded(Vec::new()));

            // Pull auto-dream status directly off the kernel.
            // Without this the DREAMS strip never receives data in standalone TUI mode (no daemon), even though the local kernel's dream flow is fully active.
            // `current_status` is async, so drive it on the shared TUI runtime.
            let status = block_on_tui(librefang_kernel::auto_dream::current_status(&kernel));
            let rows: Vec<crate::tui::screens::dashboard::DreamRow> = status
                .agents
                .iter()
                .filter_map(|a| {
                    let progress = a.progress.as_ref()?;
                    let status_str = match progress.status {
                        librefang_kernel::auto_dream::DreamStatus::Running => "running",
                        librefang_kernel::auto_dream::DreamStatus::Completed => "completed",
                        librefang_kernel::auto_dream::DreamStatus::Failed => "failed",
                        librefang_kernel::auto_dream::DreamStatus::Aborted => "aborted",
                    };
                    Some(crate::tui::screens::dashboard::DreamRow {
                        agent_name: a.agent_name.clone(),
                        status: status_str.to_string(),
                        phase: progress.phase.clone(),
                        memories_touched: progress.memories_touched.len() as u32,
                        tool_use_count: progress.tool_use_count,
                    })
                })
                .collect();
            let _ = tx.send(AppEvent::DreamsLoaded {
                enabled: status.enabled,
                rows,
            });
        }
    });
}

/// Split a `GET /api/channels` listing into configured instances and the
/// catalog of adapters an operator can add.
///
/// The listing mixes two row shapes under one `items` array and `configured`
/// is the only discriminator. It matters which one a row is, because `name`
/// means different things in each: on a configured row it is the
/// `[[sidecar_channels]].name` the operator chose, on a catalog row it is the
/// adapter key. Reading a configured row's `name` as an adapter is the #8055 /
/// #8063 bug, so the split happens here, once, and the two shapes land in
/// separate types that cannot be confused downstream.
///
/// Pure so it can be tested without a daemon.
pub fn parse_channel_list(
    body: &serde_json::Value,
) -> (Vec<ChannelInstance>, Vec<ChannelAdapterInfo>) {
    let items = body
        .get("items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut instances = Vec::new();
    let mut adapters = Vec::new();
    for row in &items {
        let name = row["name"].as_str().unwrap_or_default().to_string();
        if name.is_empty() {
            continue;
        }
        let fields = parse_channel_fields(&row["fields"]);
        if row["configured"].as_bool() == Some(true) {
            instances.push(ChannelInstance {
                // `channel_type` is absent on entries that never set it, and
                // the daemon then treats the name as the type — mirror that
                // fallback rather than leaving the adapter blank.
                adapter: row["channel_type"]
                    .as_str()
                    .filter(|t| !t.is_empty())
                    .unwrap_or(name.as_str())
                    .to_string(),
                name,
                agent: row["agent"].as_str().map(str::to_string),
                supervised: row["supervised"].as_bool().unwrap_or(false),
                connected: row["connected"].as_bool().unwrap_or(false),
                last_error: row["last_error"].as_str().map(str::to_string),
                messages_received: row["messages_received"].as_u64().unwrap_or(0),
                messages_sent: row["messages_sent"].as_u64().unwrap_or(0),
                fields,
            });
        } else {
            adapters.push(ChannelAdapterInfo {
                display_name: row["display_name"]
                    .as_str()
                    .filter(|d| !d.is_empty())
                    .unwrap_or(name.as_str())
                    .to_string(),
                name,
                fields,
                schema_error: row["schema_error"].as_str().map(str::to_string),
            });
        }
    }
    // The catalog is served in declaration order; sort it so the picker is
    // stable and alphabetical regardless of how the daemon listed it.
    adapters.sort_by(|a, b| a.name.cmp(&b.name));
    (instances, adapters)
}

fn parse_channel_fields(fields: &serde_json::Value) -> Vec<ChannelFieldInfo> {
    fields
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|f| {
                    let key = f["key"].as_str().unwrap_or_default().to_string();
                    ChannelFieldInfo {
                        label: f["label"]
                            .as_str()
                            .filter(|l| !l.is_empty())
                            .unwrap_or(key.as_str())
                            .to_string(),
                        key,
                        field_type: f["type"].as_str().unwrap_or("text").to_string(),
                        required: f["required"].as_bool().unwrap_or(false),
                        placeholder: f["placeholder"].as_str().unwrap_or_default().to_string(),
                        advanced: f["advanced"].as_bool().unwrap_or(false),
                        options: f["options"]
                            .as_array()
                            .map(|o| {
                                o.iter()
                                    .filter_map(|v| v.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default(),
                        // Secrets come back with `has_value` and no `value`;
                        // the daemon never echoes a stored secret.
                        value: f["value"].as_str().unwrap_or_default().to_string(),
                        has_value: f["has_value"].as_bool().unwrap_or(false),
                    }
                })
                .filter(|f: &ChannelFieldInfo| !f.key.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Fetch configured channel instances + the sidecar catalog in background.
pub fn spawn_fetch_channels(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            match client.get(format!("{base_url}/api/channels")).send() {
                Ok(resp) if resp.status().is_success() => {
                    let body: serde_json::Value = resp.json().unwrap_or_default();
                    let (instances, adapters) = parse_channel_list(&body);
                    let _ = tx.send(AppEvent::ChannelListLoaded {
                        instances,
                        adapters,
                    });
                }
                // A 401 / 423 / 500 body carries no `items`, so parsing it
                // anyway would render as "No channel instances configured" —
                // an empty daemon and a rejected request must not look alike.
                Ok(resp) => {
                    let status = resp.status();
                    let payload: serde_json::Value = resp.json().unwrap_or_default();
                    let message = payload
                        .pointer("/error/message")
                        .and_then(|v| v.as_str())
                        .or_else(|| payload["message"].as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| status.to_string());
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-channel-instances-fetch-failed",
                        &[("error", &message)],
                    )));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-channel-instances-fetch-failed",
                        &[("error", &e.to_string())],
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-channels-not-available-in-process",
            )));
        }
    });
}

/// Write one `[[sidecar_channels]]` instance in background.
///
/// The adapter goes in the path and the instance name in the body — see
/// [`ConfigureRequest`], which is the only thing that decides either.
pub fn spawn_save_channel_instance(
    backend: BackendRef,
    request: ConfigureRequest,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            // The write touches secrets.env, config.toml and then restarts the
            // sidecar children, so it gets the longer timeout.
            let client =
                make_daemon_client_with_timeout(api_key.as_deref(), Duration::from_secs(20));
            let url = format!("{base_url}{}", request.path());
            match client.post(&url).json(&request.body()).send() {
                Ok(resp) => {
                    let status = resp.status();
                    let payload: serde_json::Value = resp.json().unwrap_or_default();
                    if status.is_success() && payload["status"].as_str() == Some("saved") {
                        let _ = tx.send(AppEvent::ChannelInstanceSaved {
                            instance_name: request.instance_name,
                            restart_required: payload["restart_required"]
                                .as_bool()
                                .unwrap_or(false),
                            shadowed_secrets: payload["shadowed_secrets"]
                                .as_array()
                                .map(|keys| {
                                    keys.iter()
                                        .filter_map(|k| k.as_str().map(str::to_string))
                                        .collect()
                                })
                                .unwrap_or_default(),
                        });
                    } else {
                        // The daemon's own message names the offending field
                        // or the 409 conflict; it is far more useful than a
                        // status code. `ApiErrorResponse` publishes it nested
                        // and flat, so try both.
                        let message = payload
                            .pointer("/error/message")
                            .and_then(|v| v.as_str())
                            .or_else(|| payload["message"].as_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| status.to_string());
                        let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                            "tui-event-channel-save-failed",
                            &[("name", &request.instance_name), ("error", &message)],
                        )));
                    }
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-channel-save-failed",
                        &[("name", &request.instance_name), ("error", &e.to_string())],
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-channels-not-available-in-process",
            )));
        }
    });
}

/// Remove one `[[sidecar_channels]]` instance in background.
///
/// Keyed by the instance name: `DELETE /api/channels/sidecar/{name}` matches
/// the `name` key of the block it deletes, so passing an adapter here would
/// delete whichever instance happens to carry the adapter's name — or 404.
pub fn spawn_delete_channel_instance(
    backend: BackendRef,
    instance_name: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client =
                make_daemon_client_with_timeout(api_key.as_deref(), Duration::from_secs(20));
            let url = format!("{base_url}/api/channels/sidecar/{instance_name}");
            match client.delete(&url).send() {
                Ok(resp) if resp.status().is_success() => {
                    let _ = tx.send(AppEvent::ChannelInstanceDeleted(instance_name));
                }
                Ok(resp) => {
                    let status = resp.status();
                    let payload: serde_json::Value = resp.json().unwrap_or_default();
                    let message = payload
                        .pointer("/error/message")
                        .and_then(|v| v.as_str())
                        .or_else(|| payload["message"].as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| status.to_string());
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-channel-delete-failed",
                        &[("name", &instance_name), ("error", &message)],
                    )));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-channel-delete-failed",
                        &[("name", &instance_name), ("error", &e.to_string())],
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-channels-not-available-in-process",
            )));
        }
    });
}

/// Re-read `[[sidecar_channels]]` and restart the sidecar children.
pub fn spawn_reload_channels(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client =
                make_daemon_client_with_timeout(api_key.as_deref(), Duration::from_secs(30));
            match client
                .post(format!("{base_url}/api/channels/reload"))
                .json(&serde_json::json!({}))
                .send()
            {
                Ok(resp) if resp.status().is_success() => {
                    let payload: serde_json::Value = resp.json().unwrap_or_default();
                    let started = payload["started"].as_u64().unwrap_or(0);
                    let _ = tx.send(AppEvent::ChannelsReloaded(started));
                }
                Ok(resp) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-channels-reload-failed",
                        &[("error", &resp.status().to_string())],
                    )));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-channels-reload-failed",
                        &[("error", &e.to_string())],
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-channels-not-available-in-process",
            )));
        }
    });
}

/// Fetch workflow list in background.
pub fn spawn_fetch_workflows(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());

            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/workflows")).send(),
                    || crate::i18n::t("tui-event-workflows-fetch-failed"),
                )?;
                Ok(AppEvent::WorkflowListLoaded(parse_workflows(&body)))
            });
        }
        BackendRef::InProcess(_kernel) => {
            // Workflows in in-process mode - return empty for now
            let _ = tx.send(AppEvent::WorkflowListLoaded(Vec::new()));
        }
    });
}

/// Render a run's `state` cell from the run-list payload.
///
/// `WorkflowRunState` is an externally tagged enum, so its data-carrying
/// variant serializes as an object (`{"paused": {"reason": …}}`) rather than a
/// string. Reading it with `as_str()` alone printed `?` for every paused run —
/// precisely the run where "which step is it on" matters most, since it is
/// stopped at an operator step waiting for a human.
fn run_state_label(state: &serde_json::Value) -> String {
    state
        .as_str()
        .map(str::to_string)
        .or_else(|| state.as_object().and_then(|o| o.keys().next()).cloned())
        .unwrap_or_else(|| "?".to_string())
}

/// Wall-clock duration of a run, from the `started_at` / `completed_at` pair
/// the run-list payload already carries.
///
/// The payload has no `duration` key and never had one, so this column read an
/// empty string on every row until it was derived here.
/// A run still in flight has no `completed_at`; it gets an empty cell rather
/// than a figure that would be stale the moment it was drawn.
fn run_duration_label(run: &serde_json::Value) -> String {
    let parse = |k: &str| {
        run[k]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    };
    let (Some(started), Some(completed)) = (parse("started_at"), parse("completed_at")) else {
        return String::new();
    };
    let secs = (completed - started).num_seconds().max(0);
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m{:02}s", secs / 60, secs % 60),
        _ => format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60),
    }
}

/// Fetch workflow runs in background.
///
/// `clear_loading` is passed through to [`AppEvent::WorkflowRunsLoaded`]; the
/// auto-refresh passes `false` so it never writes the screen-wide spinner flag.
///
/// Exactly one event is sent on every path, including the failures. A silent
/// return would leave an operator-initiated load's spinner up forever, which is
/// what happened with the daemon stopped.
pub fn spawn_fetch_workflow_runs(
    backend: BackendRef,
    workflow_id: String,
    tx: mpsc::Sender<AppEvent>,
    clear_loading: bool,
) {
    std::thread::spawn(move || {
        let runs = match backend {
            BackendRef::Daemon { base_url, api_key } => {
                let client = make_daemon_client(api_key.as_deref());
                client
                    .get(format!("{base_url}/api/workflows/{workflow_id}/runs"))
                    .send()
                    .ok()
                    // The daemon answers errors with a JSON body, so
                    // `json::<Value>()` succeeds on a 401 or a 500 just as it
                    // does on the run list. Consult the status before the body.
                    .filter(|resp| resp.status().is_success())
                    .and_then(|resp| resp.json::<serde_json::Value>().ok())
                    .and_then(|body| body.as_array().map(|arr| parse_workflow_runs(arr)))
            }
            BackendRef::InProcess(_) => Some(Vec::new()),
        };
        let _ = tx.send(AppEvent::WorkflowRunsLoaded {
            runs,
            clear_loading,
        });
    });
}

/// Map the run-list payload onto the rows the run history draws, newest first.
///
/// `GET /api/workflows/{id}/runs` is backed by `engine.list_runs(None)`, which
/// iterates a `DashMap` and so has no ordering at all. Leaving it unordered
/// makes the retained list selection meaningless under auto-refresh: a run
/// created while the operator is watching lands at an arbitrary position and
/// shifts every row below it, moving the highlight onto a different run than
/// the one they were following.
///
/// `started_at` is compared as text rather than parsed: the daemon writes it
/// with `DateTime<Utc>::to_rfc3339()`, so every value is fixed-width down to
/// the seconds and carries the same `+00:00` offset, which makes lexicographic
/// order chronological. The run id breaks ties so two runs started in the same
/// instant keep a stable position between polls instead of inheriting the
/// `DashMap`'s order.
fn parse_workflow_runs(arr: &[serde_json::Value]) -> Vec<WorkflowRun> {
    let mut runs: Vec<WorkflowRun> = arr
        .iter()
        .map(|r| WorkflowRun {
            id: r["id"].as_str().unwrap_or("?").to_string(),
            state: run_state_label(&r["state"]),
            started_at: r["started_at"].as_str().unwrap_or("").to_string(),
            duration: run_duration_label(r),
            steps_completed: r["steps_completed"].as_u64().unwrap_or(0) as usize,
            // Absent or null for anything the daemon does not report as
            // running — that gate lives in `WorkflowRun::live_step_index` and
            // is deliberately not second-guessed here.
            current_step_index: r["current_step_index"].as_u64().map(|i| i as usize),
            total_steps: r["total_steps"].as_u64().unwrap_or(0) as usize,
        })
        .collect();
    runs.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    runs
}

/// Fetch a workflow's declared `input_schema` parameters for the run-input form.
///
/// Every outcome sends `WorkflowParamsLoaded`, in daemon and in-process mode
/// alike: declared parameters, "declares none", or "could not consult the
/// schema" (see [`WorkflowParamsFetch`]). The form then renders one editable
/// row per declared parameter, the bare-string box, or the bare-string box
/// plus a status line that says the schema was not consulted - never a
/// silent fallback to free text.
pub fn spawn_fetch_workflow_params(
    backend: BackendRef,
    workflow_id: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || {
        let fetch = match backend {
            BackendRef::Daemon { base_url, api_key } => {
                let client = make_daemon_client(api_key.as_deref());
                client
                    .get(format!("{base_url}/api/workflows/{workflow_id}"))
                    .send()
                    .ok()
                    .filter(|r| r.status().is_success())
                    .and_then(|r| r.json::<serde_json::Value>().ok())
                    .map(|body| {
                        match body.get("input_schema").and_then(|v| v.as_array()) {
                            // A 200 with a declared schema - possibly empty, which
                            // still means the workflow has no parameters.
                            Some(arr) => {
                                let params = arr
                                    .iter()
                                    .filter_map(|p| {
                                        let name = p.get("name")?.as_str()?.to_string();
                                        Some(WorkflowParamField {
                                            name,
                                            param_type: p
                                                .get("param_type")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("string")
                                                .to_string(),
                                            required: p
                                                .get("required")
                                                .and_then(|v| v.as_bool())
                                                .unwrap_or(true),
                                            description: p
                                                .get("description")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("")
                                                .to_string(),
                                            value: String::new(),
                                        })
                                    })
                                    .collect::<Vec<_>>();
                                WorkflowParamsFetch::Loaded(params)
                            }
                            // A 200 whose body carries no `input_schema` array: the
                            // kernel omits the key when the workflow declares
                            // nothing (skip_serializing_if), so this is "declares
                            // none", not a failure.
                            None => WorkflowParamsFetch::None,
                        }
                    })
                    .unwrap_or(WorkflowParamsFetch::Failed)
            }
            // In-process mode has no daemon HTTP API to consult, so the schema
            // cannot be known. Say so instead of silently pretending it was.
            BackendRef::InProcess(_) => WorkflowParamsFetch::Failed,
        };
        let _ = tx.send(AppEvent::WorkflowParamsLoaded(fetch));
    });
}
/// Render one workflow-run response for the Workflows screen.
///
/// Reading `output` and nothing else meant a 202 (still running) and a 422 (the run failed) both rendered the generic "completed" line, so the screen announced success on every failure.
/// The classification is shared with `librefang workflow run` so the two surfaces cannot drift apart again.
fn workflow_run_result_message(status: reqwest::StatusCode, body: &serde_json::Value) -> String {
    match crate::commands::automation::classify_workflow_run(status, body) {
        WorkflowRunOutcome::Completed { output, .. } => output.to_string(),
        WorkflowRunOutcome::Accepted { run_id } => {
            crate::i18n::t_args("tui-event-workflow-still-running", &[("id", run_id)])
        }
        WorkflowRunOutcome::Failed { error } => crate::i18n::t_args(
            "tui-event-workflow-run-failed",
            &[("status", &status.to_string()), ("detail", error)],
        ),
    }
}

/// Run a workflow in background.
pub fn spawn_run_workflow(
    backend: BackendRef,
    workflow_id: String,
    input: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            // Both the client timeout and the wait come from `commands::automation` so this screen cannot ask the daemon for a different deadline than `librefang workflow run` does for the same workflow (#8170).
            let client = make_daemon_client_with_timeout(
                api_key.as_deref(),
                Duration::from_secs(crate::commands::automation::WORKFLOW_RUN_CLIENT_TIMEOUT_SECS),
            );

            match client
                .post(format!(
                    "{base_url}/{}",
                    crate::commands::automation::workflow_run_path(&workflow_id)
                ))
                .json(&serde_json::json!({"input": input}))
                .send()
            {
                Ok(resp) => {
                    let status = resp.status();
                    let body: serde_json::Value = resp.json().unwrap_or_default();
                    let _ = tx.send(AppEvent::WorkflowRunResult(workflow_run_result_message(
                        status, &body,
                    )));
                }
                // The request never left, so there is no run status to report.
                // `spawn_create_workflow` already established `-` as the
                // status placeholder for that case, and the same key carries
                // it here rather than a hardcoded English line that no locale
                // can translate.
                Err(e) => {
                    let _ = tx.send(AppEvent::WorkflowRunResult(crate::i18n::t_args(
                        "tui-event-workflow-run-failed",
                        &[("status", "-"), ("detail", &transport_detail(&e))],
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::WorkflowRunResult(crate::i18n::t(
                "tui-event-workflow-exec-not-available-in-process",
            )));
        }
    });
}

/// Why the workflow creator's raw `steps` field could not become a request body.
///
/// Kept separate from its rendered message so the parser stays a pure
/// function the unit tests can exercise without initialising the locale
/// bundles.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StepsJsonError {
    /// The operator advanced past the steps field without typing anything.
    Empty,
    /// The text is not JSON at all; carries serde's position-bearing message.
    NotJson(String),
    /// Valid JSON, but a scalar or an object where the API wants an array.
    NotArray,
}

impl StepsJsonError {
    fn message(&self) -> String {
        match self {
            StepsJsonError::Empty => crate::i18n::t("tui-event-workflow-steps-empty"),
            StepsJsonError::NotJson(detail) => {
                crate::i18n::t_args("tui-event-workflow-steps-invalid", &[("error", detail)])
            }
            StepsJsonError::NotArray => crate::i18n::t("tui-event-workflow-steps-not-array"),
        }
    }
}

/// Turn the creator's serialized `steps` into the array `POST /api/workflows` expects.
///
/// The wizard used to collect the steps as a raw JSON string, and that string was forwarded as a JSON *string*.
/// `create_workflow` reads `req["steps"].as_array()`, so every submission was rejected with `Missing 'steps' array` and the TUI could not create a workflow at all (#7869).
/// The per-step editor (#7724) now builds the array itself, so this is the last check before the wire rather than the only one: it still refuses anything that is not an array, so a regression in the editor surfaces as a message naming the problem instead of a bare HTTP failure.
pub(crate) fn parse_workflow_steps_json(raw: &str) -> Result<serde_json::Value, StepsJsonError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StepsJsonError::Empty);
    }
    let value: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| StepsJsonError::NotJson(e.to_string()))?;
    if !value.is_array() {
        return Err(StepsJsonError::NotArray);
    }
    Ok(value)
}

/// Create a workflow in background.
pub fn spawn_create_workflow(
    backend: BackendRef,
    name: String,
    description: String,
    steps_json: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let steps = match parse_workflow_steps_json(&steps_json) {
                Ok(steps) => steps,
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(e.message()));
                    return;
                }
            };
            let client =
                make_daemon_client_with_timeout(api_key.as_deref(), Duration::from_secs(10));

            match client
                .post(format!("{base_url}/api/workflows"))
                .json(&serde_json::json!({
                    "name": name,
                    "description": description,
                    "steps": steps,
                }))
                .send()
            {
                Ok(resp) if resp.status().is_success() => {
                    let body: serde_json::Value = resp.json().unwrap_or_default();
                    // `create_workflow` answers with `workflow_id`; reading
                    // `id` meant every success reported the placeholder.
                    let id = body["workflow_id"]
                        .as_str()
                        .or_else(|| body["id"].as_str())
                        .unwrap_or("created")
                        .to_string();
                    let _ = tx.send(AppEvent::WorkflowCreated(id));
                }
                Ok(resp) => {
                    // A 400 from the step parser used to be reported as a
                    // successful creation, leaving the operator hunting for a
                    // workflow that was never registered.
                    let status = resp.status().to_string();
                    let detail = resp.text().unwrap_or_default();
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-workflow-create-failed",
                        &[("status", &status), ("detail", &detail)],
                    )));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-workflow-create-failed",
                        &[("status", "-"), ("detail", &e.to_string())],
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-workflow-create-not-available-in-process",
            )));
        }
    });
}

/// Fetch triggers in background.
pub fn spawn_fetch_triggers(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());

            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/triggers")).send(),
                    || crate::i18n::t("tui-event-triggers-fetch-failed"),
                )?;
                Ok(AppEvent::TriggerListLoaded(parse_triggers(&body)))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::TriggerListLoaded(Vec::new()));
        }
    });
}

/// Create a trigger in background.
pub fn spawn_create_trigger(
    backend: BackendRef,
    agent_id: String,
    pattern_type: String,
    pattern_param: String,
    prompt: String,
    max_fires: u64,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client =
                make_daemon_client_with_timeout(api_key.as_deref(), Duration::from_secs(10));

            match client
                .post(format!("{base_url}/api/triggers"))
                .json(&serde_json::json!({
                    "agent_id": agent_id,
                    "pattern_type": pattern_type,
                    "pattern_param": pattern_param,
                    "prompt": prompt,
                    "max_fires": max_fires,
                }))
                .send()
            {
                Ok(resp) => {
                    let body: serde_json::Value = resp.json().unwrap_or_default();
                    let id = body["id"].as_str().unwrap_or("created").to_string();
                    let _ = tx.send(AppEvent::TriggerCreated(id));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(format!("Create trigger: {e}")));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-trigger-create-not-available-in-process",
            )));
        }
    });
}

/// Delete a trigger in background.
pub fn spawn_delete_trigger(backend: BackendRef, trigger_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());

            let outcome = daemon_response(
                client
                    .delete(format!("{base_url}/api/triggers/{trigger_id}"))
                    .send(),
                || {
                    crate::i18n::t_args(
                        "tui-event-trigger-delete-failed",
                        &[("trigger_id", &trigger_id)],
                    )
                },
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::TriggerDeleted(trigger_id));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-trigger-delete-not-available-in-process",
            )));
        }
    });
}

/// Kill an agent in background (for detail view action).
pub fn spawn_kill_agent(backend: BackendRef, agent_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());

            let outcome = daemon_response(
                client
                    .delete(format!("{base_url}/api/agents/{agent_id}"))
                    .send(),
                || crate::i18n::t_args("tui-event-agent-kill-failed", &[("agent_id", &agent_id)]),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::AgentKilled { id: agent_id });
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::AgentKillError(message));
                }
            }
        }
        BackendRef::InProcess(kernel) => {
            // Try to parse as UUID-based AgentId
            if let Ok(uuid) = uuid::Uuid::parse_str(&agent_id) {
                let aid = AgentId(uuid);
                match kernel.kill_agent(aid) {
                    Ok(()) => {
                        let _ = tx.send(AppEvent::AgentKilled { id: agent_id });
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::AgentKillError(format!("{e}")));
                    }
                }
            } else {
                let _ = tx.send(AppEvent::AgentKillError(crate::i18n::t_args(
                    "tui-event-agent-invalid-id",
                    &[("agent_id", &agent_id)],
                )));
            }
        }
    });
}

/// Fetch skill assignment for an agent.
pub fn spawn_fetch_agent_skills(backend: BackendRef, agent_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            if let Ok(resp) = client
                .get(format!("{base_url}/api/agents/{agent_id}/skills"))
                .send()
            {
                if let Ok(body) = resp.json::<serde_json::Value>() {
                    let assigned: Vec<String> = body["assigned"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    let available: Vec<String> = body["available"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    let _ = tx.send(AppEvent::AgentSkillsLoaded {
                        assigned,
                        available,
                    });
                    return;
                }
            }
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-skills-fetch-failed",
            )));
        }
        BackendRef::InProcess(kernel) => {
            if let Ok(uuid) = uuid::Uuid::parse_str(&agent_id) {
                let aid = librefang_types::agent::AgentId(uuid);
                let assigned = kernel
                    .agent_registry_ref()
                    .get(aid)
                    .map(|e| e.manifest.skills.clone())
                    .unwrap_or_default();
                let available = kernel
                    .skill_registry_ref()
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .skill_names();
                let _ = tx.send(AppEvent::AgentSkillsLoaded {
                    assigned,
                    available,
                });
            }
        }
    });
}

/// Fetch MCP server assignment for an agent.
pub fn spawn_fetch_agent_mcp_servers(
    backend: BackendRef,
    agent_id: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            if let Ok(resp) = client
                .get(format!("{base_url}/api/agents/{agent_id}/mcp_servers"))
                .send()
            {
                if let Ok(body) = resp.json::<serde_json::Value>() {
                    let assigned: Vec<String> = body["assigned"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    let available: Vec<String> = body["available"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    let _ = tx.send(AppEvent::AgentMcpServersLoaded {
                        assigned,
                        available,
                    });
                    return;
                }
            }
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-mcp-fetch-failed",
            )));
        }
        BackendRef::InProcess(kernel) => {
            if let Ok(uuid) = uuid::Uuid::parse_str(&agent_id) {
                let aid = librefang_types::agent::AgentId(uuid);
                let assigned = kernel
                    .agent_registry_ref()
                    .get(aid)
                    .map(|e| e.manifest.mcp_servers.clone())
                    .unwrap_or_default();
                let mut available = Vec::new();
                if let Ok(mcp_tools) = kernel.tools_ref().lock() {
                    let configured_servers: Vec<String> = kernel
                        .effective_servers_ref()
                        .read()
                        .map(|servers| servers.iter().map(|s| s.name.clone()).collect())
                        .unwrap_or_default();
                    let mut seen = std::collections::HashSet::new();
                    for tool in mcp_tools.iter() {
                        if let Some(server) = librefang_runtime::mcp::resolve_mcp_server_from_known(
                            &tool.name,
                            configured_servers.iter().map(String::as_str),
                        ) {
                            if seen.insert(server.to_string()) {
                                available.push(server.to_string());
                            }
                        }
                    }
                }
                let _ = tx.send(AppEvent::AgentMcpServersLoaded {
                    assigned,
                    available,
                });
            }
        }
    });
}

/// Read the agent's `[workspaces]` table out of its manifest TOML.
///
/// Goes through `GET /api/agents/{id}/manifest` rather than the JSON agent
/// detail, because the detail response does not carry the workspace
/// declarations at all.
///
/// Only `path`-based declarations become rows: a `mount` entry is not a
/// shared folder under `workspaces_dir` and the editor has no field for it,
/// so it is hidden here and carried through verbatim by
/// [`spawn_update_agent_workspaces`] instead of being silently rewritten as
/// an empty `path`.
/// `generation` is the caller's edit session, echoed back on the reply so a
/// late response to an earlier `w` can be told apart from this one's.
pub fn spawn_fetch_agent_workspaces(
    backend: BackendRef,
    agent_id: String,
    generation: u64,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            // A failed GET, an unreadable body and a manifest that does not
            // parse each reach the operator as an error instead of an empty
            // editor that reads as "no shared folders".
            let parsed: Result<toml::Value, String> = daemon_response(
                client
                    .get(format!("{base_url}/api/agents/{agent_id}/manifest"))
                    .send(),
                || crate::i18n::t("tui-event-workspaces-manifest-read-failed"),
            )
            .and_then(|r| {
                r.text()
                    .map_err(|_| crate::i18n::t("tui-event-workspaces-manifest-read-failed"))
            })
            .and_then(|text| {
                toml::from_str::<toml::Value>(&text)
                    .map_err(|_| crate::i18n::t("tui-event-workspaces-manifest-read-failed"))
            });
            match parsed {
                Ok(value) => {
                    let entries = workspaces_editor_rows(&value);
                    let _ = tx.send(AppEvent::AgentWorkspacesLoaded(
                        agent_id, generation, entries,
                    ));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-workspaces-not-available-in-process",
            )));
        }
    });
}

/// Canonicalize a manifest `mode` string to the spelling
/// `GET /api/agents/{id}/manifest` actually serializes (`readwrite` /
/// `readonly`), collapsing the deserialize-only `WorkspaceMode` aliases
/// (`rw`, `r`, `read`, `read-write`, `read-only` —
/// `librefang-types/src/agent.rs`) into it. Downstream code compares
/// against these two canonical spellings only.
fn canonical_workspace_mode(raw: &str) -> &'static str {
    match raw {
        "r" | "read" | "read-only" | "readonly" => "readonly",
        _ => "readwrite",
    }
}

/// Path-based workspace rows for the editor, as `(name, path, mode)`.
///
/// Declarations without a string `path` (mount-based, or malformed) are not
/// rows the editor can render, so they are skipped here and preserved
/// verbatim on save. A declaration carrying a `mount` key is skipped for the
/// same reason even when it also carries a `path`: rendering it as an
/// editable row and writing it back would drop the `mount` (#7835 review).
/// A manifest without a `[workspaces]` table yields no rows.
fn workspaces_editor_rows(manifest: &toml::Value) -> Vec<(String, String, String)> {
    manifest
        .get("workspaces")
        .and_then(|w| w.as_table())
        .map(|t| {
            t.iter()
                .filter_map(|(name, decl)| {
                    if decl.get("mount").is_some() {
                        return None;
                    }
                    let path = decl.get("path").and_then(toml::Value::as_str)?;
                    let mode = decl
                        .get("mode")
                        .and_then(toml::Value::as_str)
                        .map(canonical_workspace_mode)
                        .unwrap_or("readwrite");
                    Some((name.clone(), path.to_string(), mode.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Write the edited shared folders back.
///
/// `PATCH /api/agents/{id}` with `manifest_toml` replaces the whole manifest,
/// so the current one is fetched first and only its `[workspaces]` table is
/// replaced. Sending a manifest built from the editor alone would silently
/// drop every field the editor does not render.
///
/// The read-modify-write has no lost-update protection: `PATCH
/// /api/agents/{id}` carries no version or ETag precondition, so a manifest
/// written between the GET and the PATCH is overwritten with a stale base.
/// Any surface adopting this pattern inherits that limitation — closing it
/// needs a manifest generation counter on the endpoint.
pub fn spawn_update_agent_workspaces(
    backend: BackendRef,
    agent_id: String,
    workspaces: Vec<(String, String, String)>,
    generation: u64,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome: Result<(), String> = (|| {
                let resp = daemon_response(
                    client
                        .get(format!("{base_url}/api/agents/{agent_id}/manifest"))
                        .send(),
                    || crate::i18n::t("tui-event-workspaces-manifest-read-failed"),
                )?;
                let text = resp
                    .text()
                    .map_err(|_| crate::i18n::t("tui-event-workspaces-manifest-read-failed"))?;
                let toml_content =
                    rebuild_manifest_with_workspaces(&text, &workspaces).map_err(|e| match e {
                        WorkspacesRebuildError::ManifestUnreadable => {
                            crate::i18n::t("tui-event-workspaces-manifest-read-failed")
                        }
                        WorkspacesRebuildError::DuplicateName(name) => crate::i18n::t_args(
                            "tui-event-workspaces-duplicate-name",
                            &[("name", &name)],
                        ),
                        WorkspacesRebuildError::RejectedRow(name) => crate::i18n::t_args(
                            "tui-agents-workspaces-row-invalid",
                            &[("name", &name)],
                        ),
                    })?;
                daemon_response(
                    client
                        .patch(format!("{base_url}/api/agents/{agent_id}"))
                        .json(&serde_json::json!({"manifest_toml": toml_content}))
                        .send(),
                    || crate::i18n::t("tui-event-workspaces-update-failed"),
                )?;
                Ok(())
            })();
            match outcome {
                Ok(()) => {
                    let _ = tx.send(AppEvent::AgentWorkspacesUpdated(agent_id, generation));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-workspaces-not-available-in-process",
            )));
        }
    });
}

/// Why a manifest could not be rebuilt with the editor's `[workspaces]` rows.
#[derive(Debug)]
enum WorkspacesRebuildError {
    /// The fetched manifest is not valid TOML.
    ManifestUnreadable,
    /// Two rows (or a row and a preserved declaration) claim the same name;
    /// saving would make one silently win, so the write is refused.
    DuplicateName(String),
    /// A row's name or path cannot become a declaration the kernel resolves,
    /// so the write is refused rather than persisted and quietly skipped.
    RejectedRow(String),
}

/// Whether an editor row cannot become a `[workspaces]` declaration.
///
/// The authority is `resolve_workspace_decl` on the kernel side
/// (`crates/librefang-kernel/src/kernel/workspace_setup.rs`): a `path` that is
/// absolute or carries `..` is answered with a `tracing::warn!` and a `None`,
/// so the declaration is written to `agent.toml` and then skipped — the agent
/// never gets the folder and the only trace is a daemon log line.
/// A *name* is unusable for the same reason when the runtime cannot address it:
/// `expand_workspace_alias` matches `@name/rest` on the segment before the
/// first `/`, so a name carrying punctuation serializes to a manifest the
/// kernel accepts and the agent can never reach. Mirrors the dashboard's
/// `WORKSPACE_ALIAS_SAFE_NAME` and `isAbsoluteWorkspacePath` checks.
pub(crate) fn workspace_row_is_invalid(name: &str, path: &str) -> bool {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return true;
    }
    if path.is_empty() {
        return true;
    }
    // `Prefix` covers `C:foo`, which `is_absolute()` reports as false on a
    // non-Windows host while `<root>.join(rel)` still yields a path outside
    // the root — the same trap the kernel's own component walk guards.
    std::path::Path::new(path).components().any(|c| {
        matches!(
            c,
            std::path::Component::Prefix(_)
                | std::path::Component::RootDir
                | std::path::Component::ParentDir
        )
    })
}

/// Rebuild the manifest with its `[workspaces]` table replaced by the
/// editor's rows, leaving every other table untouched.
///
/// Declarations the editor does not render — anything without a string
/// `path` (mount-based, or malformed) — are carried over verbatim rather
/// than dropped, so a save cannot turn a mount into an empty `path`.
/// `mode` is written only when it is not the kernel default `readwrite`
/// (accepting the same aliases `canonical_workspace_mode` does), so a
/// manifest that relies on the default does not gain an explicit key.
/// Duplicate folder names are refused instead of silently last-wins.
fn rebuild_manifest_with_workspaces(
    manifest_toml: &str,
    workspaces: &[(String, String, String)],
) -> Result<String, WorkspacesRebuildError> {
    let mut value: toml::Value =
        toml::from_str(manifest_toml).map_err(|_| WorkspacesRebuildError::ManifestUnreadable)?;
    let table = value
        .as_table_mut()
        .ok_or(WorkspacesRebuildError::ManifestUnreadable)?;
    // Copy the declarations the editor does not render before replacing the
    // table, so they survive the save untouched. "Not rendered" is the exact
    // complement of `workspaces_editor_rows`: no string `path`, or a `mount`
    // key (even beside a `path`), which the row model has no field for.
    let preserved: Vec<(String, toml::Value)> = table
        .get("workspaces")
        .and_then(toml::Value::as_table)
        .map(|t| {
            t.iter()
                .filter(|(_, decl)| {
                    decl.get("mount").is_some()
                        || decl.get("path").and_then(toml::Value::as_str).is_none()
                })
                .map(|(name, decl)| (name.clone(), decl.clone()))
                .collect()
        })
        .unwrap_or_default();
    // A row the manifest already carries is exempt from the check only while
    // it still matches that declaration exactly: same name, same path.
    //
    // The name half is the one that bit: `resolve_workspace_decl` never inspects a name, and
    // `expand_workspace_alias` resolves `@name/rest` by exact string equality on the segment
    // before the first `/` — so the kernel accepts a name this editor's rule refuses, and
    // `[workspaces."team.docs"]` is legal today. The folder *is* delivered; it is only the
    // `@team.docs/...` shorthand that misses. Applying the rule to a row the operator did not
    // introduce refuses the *whole* save, so adding an unrelated folder to such an agent was
    // impossible, and the two escapes were worse than the trap: delete the row, or rename it and
    // break every `@team.docs/...` path the agent already uses.
    //
    // The path half is exempt for the same reason and is the likelier of the two to be found on
    // disk: this check exists because rows with an absolute or `..` path were *written* by an
    // earlier version of this editor, `resolve_workspace_decl` warned and skipped them, and the
    // operator had no way to remove them without losing the rest of the form.
    // Exempting them cannot make an inert row worse — it is written back byte-identical and the
    // kernel skips it exactly as it does today.
    //
    // The pair, not the name, is what gets exempted: exempting by name alone let an operator
    // change the path of an exempt row — `legacy` -> `/srv/data` retyped as `../outside`, or
    // `team.docs` -> `shared/docs` as `/etc` — while both checks still saw the pre-existing name,
    // the PATCH answered 200, and the kernel dropped the declaration with only a `WARN`. An
    // edited path is a row this session typed and goes through the check; a path edited to a
    // *valid* value still passes, because the check only refuses invalid shapes (#7835 review).
    //
    // What is typed here still has to be addressable; both halves are pinned by
    // `rebuild_refuses_a_row_the_kernel_would_only_warn_about` above and
    // `rebuild_keeps_a_pre_existing_row_the_alias_rule_would_refuse` below.
    let already_declared: std::collections::HashMap<String, String> = table
        .get("workspaces")
        .and_then(toml::Value::as_table)
        .map(|t| {
            t.iter()
                .filter(|(_, decl)| decl.get("mount").is_none())
                .filter_map(|(name, decl)| {
                    Some((name.clone(), decl.get("path")?.as_str()?.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut ws = toml::map::Map::new();
    for (name, path, mode) in workspaces {
        let pre_existing = already_declared.get(name).map(String::as_str) == Some(path.as_str());
        if !pre_existing && workspace_row_is_invalid(name, path) {
            return Err(WorkspacesRebuildError::RejectedRow(name.clone()));
        }
        let mut entry = toml::map::Map::new();
        entry.insert("path".to_string(), toml::Value::String(path.clone()));
        let mode = canonical_workspace_mode(mode);
        if mode != "readwrite" {
            entry.insert("mode".to_string(), toml::Value::String(mode.to_string()));
        }
        if ws.insert(name.clone(), toml::Value::Table(entry)).is_some() {
            return Err(WorkspacesRebuildError::DuplicateName(name.clone()));
        }
    }
    for (name, decl) in preserved {
        if ws.insert(name.clone(), decl).is_some() {
            return Err(WorkspacesRebuildError::DuplicateName(name));
        }
    }
    table.insert("workspaces".to_string(), toml::Value::Table(ws));
    toml::to_string(&value).map_err(|_| WorkspacesRebuildError::ManifestUnreadable)
}

pub fn spawn_update_agent_skills(
    backend: BackendRef,
    agent_id: String,
    skills: Vec<String>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .put(format!("{base_url}/api/agents/{agent_id}/skills"))
                    .json(&serde_json::json!({"skills": skills}))
                    .send(),
                || crate::i18n::t("tui-event-skills-update-failed"),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::AgentSkillsUpdated(agent_id));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(kernel) => {
            if let Ok(uuid) = uuid::Uuid::parse_str(&agent_id) {
                let aid = librefang_types::agent::AgentId(uuid);
                match kernel.set_agent_skills(aid, skills) {
                    Ok(()) => {
                        let _ = tx.send(AppEvent::AgentSkillsUpdated(agent_id));
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                            "tui-event-skills-update-error",
                            &[("error", &e.to_string())],
                        )));
                    }
                }
            }
        }
    });
}

/// Fetch an agent's inference parameters, and the limits of the model it points at.
///
/// Daemon-only: the editor writes through `PATCH /api/agents/{id}/config`, which
/// is where the advisory limit check lives, so an in-process TUI reports that
/// rather than writing the registry behind the endpoint's back.
pub fn spawn_fetch_agent_model_params(
    backend: BackendRef,
    agent_id: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let Ok(resp) = client
                .get(format!("{base_url}/api/agents/{agent_id}"))
                .send()
            else {
                let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                    "tui-event-model-params-fetch-failed",
                )));
                return;
            };
            let Ok(body) = resp.json::<serde_json::Value>() else {
                let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                    "tui-event-model-params-fetch-failed",
                )));
                return;
            };
            let model = body["model"].clone();
            // The model's own limits, when the catalog knows them. An unknown
            // limit leaves the ladder untrimmed — a limit nobody measured is
            // not a ceiling (#7780).
            let (context_cap, output_cap) = model_limits(
                &client,
                &base_url,
                model["provider"].as_str().unwrap_or(""),
                model["model"].as_str().unwrap_or(""),
            );
            let _ = tx.send(AppEvent::AgentModelParamsLoaded {
                model,
                context_cap,
                output_cap,
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-model-params-daemon-only",
            )));
        }
    });
}

/// Largest page `GET /api/agents/{id}/manifest-history` will serve.
///
/// Asked for in full because the endpoint has no offset parameter: whatever the first response omits cannot be paged to afterwards, and the store keeps far fewer snapshots per agent than this anyway.
const MANIFEST_HISTORY_LIMIT: u32 = 200;

/// Map a `GET /api/agents/{id}/manifest-history` 200 body to the pane's rows.
///
/// A body without a `versions` array is a broken answer, not an agent with no history: reporting an empty pane would hide the malformed response behind "nothing recorded".
fn manifest_versions_from_body(body: &serde_json::Value) -> Result<Vec<ManifestVersion>, String> {
    let Some(versions) = body["versions"].as_array() else {
        return Err(crate::i18n::t("tui-event-manifest-history-fetch-failed"));
    };
    Ok(versions
        .iter()
        .map(|v| ManifestVersion {
            timestamp: v["timestamp"].as_str().unwrap_or_default().to_string(),
            change_source: v["change_source"].as_str().unwrap_or_default().to_string(),
            manifest_toml: v["manifest_toml"].as_str().unwrap_or_default().to_string(),
        })
        .collect())
}

/// Read an agent's snapshots straight from the substrate, for the in-process backend.
///
/// Snapshots are written into the substrate by the same kernel the in-process TUI holds, so it can read them directly — including rows a daemon wrote in an earlier session against the same `~/.librefang`.
/// Unlike the model-params fetch this is modelled on, there is no advisory limit check that only the endpoint performs; it is a pure read.
fn manifest_versions_from_store(
    store: &librefang_memory::ManifestVersionStore,
    agent_id: &str,
    limit: usize,
) -> Result<Vec<ManifestVersion>, String> {
    store
        .list_for_agent(agent_id, limit)
        .map(|rows| {
            rows.into_iter()
                .map(|r| ManifestVersion {
                    timestamp: r.timestamp,
                    change_source: r.change_source,
                    manifest_toml: r.manifest_toml,
                })
                .collect()
        })
        .map_err(|e| e.to_string())
}

/// Fetch an agent's recorded manifest snapshots for the view-only history pane.
pub fn spawn_fetch_agent_manifest_history(
    backend: BackendRef,
    agent_id: String,
    tx: mpsc::Sender<AppEvent>,
) {
    let limit = MANIFEST_HISTORY_LIMIT;
    std::thread::spawn(move || {
        let fail = |tx: &mpsc::Sender<AppEvent>, failure: FetchFailure| {
            let _ = tx.send(AppEvent::AgentManifestHistoryFailed {
                agent_id: agent_id.clone(),
                failure,
            });
        };
        let versions = match backend {
            BackendRef::Daemon { base_url, api_key } => {
                let client = make_daemon_client(api_key.as_deref());
                // A bad agent id is answered by the endpoint (400 for a non-UUID, 404 for one it does not know), so the reason it gives is reported instead of a generic failure.
                fetch_json(
                    client
                        .get(format!(
                            "{base_url}/api/agents/{agent_id}/manifest-history?limit={limit}"
                        ))
                        .send(),
                    || crate::i18n::t("tui-event-manifest-history-fetch-failed"),
                )
                .and_then(|body| manifest_versions_from_body(&body))
            }
            BackendRef::InProcess(kernel) => {
                use librefang_kernel::KernelApi;
                let store =
                    librefang_memory::ManifestVersionStore::new(kernel.memory_substrate().pool());
                manifest_versions_from_store(&store, &agent_id, limit as usize)
            }
        };
        let versions = match versions {
            Ok(versions) => versions,
            Err(message) => {
                fail(&tx, FetchFailure::Error(message));
                return;
            }
        };
        let _ = tx.send(AppEvent::AgentManifestHistoryLoaded {
            agent_id: agent_id.clone(),
            versions,
        });
    });
}

/// Look up a model's declared limits, returning `None` for either when the
/// catalog does not vouch for it.
fn model_limits(
    client: &reqwest::blocking::Client,
    base_url: &str,
    provider: &str,
    model: &str,
) -> (Option<u64>, Option<u64>) {
    if model.is_empty() {
        return (None, None);
    }
    let Ok(resp) = client.get(format!("{base_url}/api/models/{model}")).send() else {
        return (None, None);
    };
    let Ok(body) = resp.json::<serde_json::Value>() else {
        return (None, None);
    };
    // Only trust the entry when it is the model this agent actually points at
    // and the catalog marks its capacities as sourced.
    let same_provider = provider.is_empty() || body["provider"].as_str().unwrap_or("") == provider;
    if !same_provider || !body["limits_known"].as_bool().unwrap_or(true) {
        return (None, None);
    }
    (
        body["context_window"].as_u64().filter(|v| *v > 0),
        body["max_output_tokens"].as_u64().filter(|v| *v > 0),
    )
}

/// Persist edited inference parameters through the config endpoint.
///
/// `None` is sent as a JSON `null`, which the endpoint reads as "hand this
/// field back to inherit".
pub fn spawn_update_agent_model_params(
    backend: BackendRef,
    agent_id: String,
    changes: Vec<(String, Option<f64>)>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let mut payload = serde_json::Map::new();
            for (key, value) in changes {
                // The token counts are integers on the wire; the sampling knobs
                // are floats. Sending 8192.0 where the schema says u32 is a 400.
                let json = match value {
                    None => serde_json::Value::Null,
                    Some(v) if is_token_count(&key) => serde_json::json!(v.max(0.0) as u64),
                    Some(v) => serde_json::json!(v),
                };
                payload.insert(key, json);
            }
            let client = make_daemon_client(api_key.as_deref());
            match client
                .patch(format!("{base_url}/api/agents/{agent_id}/config"))
                .json(&serde_json::Value::Object(payload))
                .send()
            {
                Ok(resp) if resp.status().is_success() => {
                    let warnings = resp
                        .json::<serde_json::Value>()
                        .ok()
                        .and_then(|b| b["warnings"].as_array().cloned())
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|w| w["message"].as_str().map(String::from))
                        .collect();
                    let _ = tx.send(AppEvent::AgentModelParamsUpdated {
                        id: agent_id,
                        warnings,
                    });
                }
                _ => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                        "tui-event-model-params-update-failed",
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-model-params-daemon-only",
            )));
        }
    });
}

/// Whether a config key carries a whole-token count rather than a sampling float.
fn is_token_count(key: &str) -> bool {
    // `top_k` is not a token budget, but it is a `u32` on the route for the same reason: `40.0` is rejected where the schema says an integer.
    matches!(
        key,
        "max_tokens" | "context_window" | "max_output_tokens" | "top_k"
    )
}

/// Update an agent's MCP servers.
pub fn spawn_update_agent_mcp_servers(
    backend: BackendRef,
    agent_id: String,
    servers: Vec<String>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .put(format!("{base_url}/api/agents/{agent_id}/mcp_servers"))
                    .json(&serde_json::json!({"mcp_servers": servers}))
                    .send(),
                || crate::i18n::t("tui-event-mcp-update-failed"),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::AgentMcpServersUpdated(agent_id));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(kernel) => {
            if let Ok(uuid) = uuid::Uuid::parse_str(&agent_id) {
                let aid = librefang_types::agent::AgentId(uuid);
                match kernel.set_agent_mcp_servers(aid, servers) {
                    Ok(()) => {
                        let _ = tx.send(AppEvent::AgentMcpServersUpdated(agent_id));
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                            "tui-event-mcp-update-error",
                            &[("error", &e.to_string())],
                        )));
                    }
                }
            }
        }
    });
}

/// Fetch the channel allowlist for an agent (#7742).
///
/// `GET /api/agents/{id}/channels` had no client anywhere in the tree — not here, not in the
/// dashboard — so assigning a channel to a running agent meant hand-editing `agent.toml`.
/// The in-process branch reads the same two sources the HTTP handler does: the manifest for
/// `assigned`, and `sidecar_channels` for the catalogue of `channel_type` strings to offer.
pub fn spawn_fetch_agent_channels(
    backend: BackendRef,
    agent_id: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            if let Ok(resp) = client
                .get(format!("{base_url}/api/agents/{agent_id}/channels"))
                .send()
            {
                if let Ok(body) = resp.json::<serde_json::Value>() {
                    let read = |key: &str| -> Vec<String> {
                        body[key]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|v| v.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    let _ = tx.send(AppEvent::AgentChannelsLoaded {
                        assigned: read("assigned"),
                        available: read("available"),
                    });
                    return;
                }
            }
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-channels-fetch-failed",
            )));
        }
        BackendRef::InProcess(kernel) => {
            if let Ok(uuid) = uuid::Uuid::parse_str(&agent_id) {
                let aid = librefang_types::agent::AgentId(uuid);
                let assigned = kernel
                    .agent_registry_ref()
                    .get(aid)
                    .map(|e| e.manifest.channels.clone())
                    .unwrap_or_default();
                let mut available: Vec<String> = kernel
                    .config_ref()
                    .sidecar_channels
                    .iter()
                    .map(|sc| sc.channel_type.clone().unwrap_or_else(|| sc.name.clone()))
                    .collect();
                // A channel already on the manifest but no longer configured must still be
                // offered, or opening the editor and saving would silently drop it.
                for name in &assigned {
                    if !available.contains(name) {
                        available.push(name.clone());
                    }
                }
                let _ = tx.send(AppEvent::AgentChannelsLoaded {
                    assigned,
                    available,
                });
            }
        }
    });
}

/// Update an agent's channel allowlist.
///
/// An empty list is a legitimate value, not a no-op: `AgentManifest::channels` treats empty as
/// "every channel", so clearing the selection widens access rather than revoking it.
pub fn spawn_update_agent_channels(
    backend: BackendRef,
    agent_id: String,
    channels: Vec<String>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .put(format!("{base_url}/api/agents/{agent_id}/channels"))
                    .json(&serde_json::json!({"channels": channels}))
                    .send(),
                || crate::i18n::t("tui-event-channels-update-failed"),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::AgentChannelsUpdated(agent_id));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(kernel) => {
            if let Ok(uuid) = uuid::Uuid::parse_str(&agent_id) {
                let aid = librefang_types::agent::AgentId(uuid);
                match kernel.set_agent_channels(aid, channels) {
                    Ok(()) => {
                        let _ = tx.send(AppEvent::AgentChannelsUpdated(agent_id));
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                            "tui-event-channels-update-error",
                            &[("error", &e.to_string())],
                        )));
                    }
                }
            }
        }
    });
}

pub fn spawn_fetch_agent_token_usage(
    backend: BackendRef,
    agent_id: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || {
        let (base_url, api_key) = match backend {
            BackendRef::Daemon { base_url, api_key } => (base_url, api_key),
            BackendRef::InProcess(kernel) => {
                let Ok(uuid) = uuid::Uuid::parse_str(&agent_id) else {
                    return;
                };
                let aid = librefang_types::agent::AgentId(uuid);
                let Some(entry) = kernel.agent_registry_ref().get(aid) else {
                    return;
                };
                let tools = kernel.available_tools(aid);
                let total_tokens = librefang_kernel::compactor::estimate_token_count(
                    &[],
                    Some(&entry.manifest.model.system_prompt),
                    Some(tools.as_slice()),
                ) as u64;
                let recent = librefang_kernel::KernelApi::memory_substrate(kernel.as_ref())
                    .usage()
                    .list_agent_events_recent(aid, 5)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|r| (r.model, r.input_tokens, r.output_tokens, r.cost_usd))
                    .collect();
                let usage = crate::tui::screens::agents::AgentTokenUsage {
                    total_tokens,
                    recent,
                };
                let _ = tx.send(AppEvent::AgentTokenUsageLoaded { agent_id, usage });
                return;
            }
        };
        let client = make_daemon_client(api_key.as_deref());
        let mut usage = crate::tui::screens::agents::AgentTokenUsage::default();
        match daemon_response(
            client
                .get(format!("{base_url}/api/agents/{agent_id}"))
                .send(),
            || crate::i18n::t("tui-agents-token-usage-failed"),
        )
        .and_then(|r| r.json::<serde_json::Value>().map_err(|e| e.to_string()))
        {
            Ok(body) => match body["injected_footprint_tokens"].as_u64() {
                Some(n) => usage.total_tokens = n,
                None => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                        "tui-agents-token-usage-failed",
                    )));
                    return;
                }
            },
            Err(message) => {
                let _ = tx.send(AppEvent::FetchError(message));
                return;
            }
        }
        match daemon_response(
            client
                .get(format!("{base_url}/api/agents/{agent_id}/events?limit=5"))
                .send(),
            || crate::i18n::t("tui-agents-token-usage-failed"),
        )
        .and_then(|r| r.json::<serde_json::Value>().map_err(|e| e.to_string()))
        {
            Ok(body) => {
                usage.recent = body["events"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|c| {
                                Some((
                                    c["model"].as_str()?.to_string(),
                                    c["input_tokens"].as_u64().unwrap_or(0),
                                    c["output_tokens"].as_u64().unwrap_or(0),
                                    c["cost_usd"].as_f64().unwrap_or(0.0),
                                ))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
            }
            Err(message) => {
                let _ = tx.send(AppEvent::FetchError(message));
                return;
            }
        }
        let _ = tx.send(AppEvent::AgentTokenUsageLoaded { agent_id, usage });
    });
}

/// Fetch an agent's model routing settings **and** the profile catalog.
///
/// Both in one call because the editor is unusable with either half missing:
/// without the catalog there is nothing to tick, and without the agent's own
/// settings the editor would show whatever the previous screen left behind and
/// could save a value the operator never chose.
pub fn spawn_fetch_agent_model_routing(
    backend: BackendRef,
    agent_id: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());

            let available: Vec<String> = client
                .get(format!("{base_url}/api/model-router/profiles"))
                .send()
                .ok()
                .and_then(|r| r.json::<serde_json::Value>().ok())
                .map(|body| {
                    body["profiles"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|p| p["name"].as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .unwrap_or_default();

            if let Ok(resp) = client
                .get(format!("{base_url}/api/agents/{agent_id}/model_routing"))
                .send()
            {
                if let Ok(body) = resp.json::<serde_json::Value>() {
                    let mode = body["mode"].as_str().unwrap_or("fixed").to_string();
                    let allowed_profiles: Vec<String> = body["allowed_profiles"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    let cost_budget = body["cost_budget"].as_str().map(String::from);
                    let default_profile = body["default_profile"].as_str().map(String::from);
                    let fixed = body["fixed"].as_bool().unwrap_or(false);
                    let stable_mode = body["routing_inert_reason"].as_str() == Some("stable_mode");
                    let pinned_model = body["pinned_model"].as_str().map(String::from);
                    let _ = tx.send(AppEvent::AgentModelRoutingLoaded {
                        mode,
                        allowed_profiles,
                        cost_budget,
                        default_profile,
                        fixed,
                        available,
                        stable_mode,
                        pinned_model,
                    });
                    return;
                }
            }
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-model-routing-fetch-failed",
            )));
        }
        BackendRef::InProcess(kernel) => {
            let Ok(uuid) = uuid::Uuid::parse_str(&agent_id) else {
                let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                    "tui-event-model-routing-fetch-failed",
                )));
                return;
            };
            let aid = librefang_types::agent::AgentId(uuid);
            let Some(entry) = kernel.agent_registry_ref().get(aid) else {
                let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                    "tui-event-model-routing-fetch-failed",
                )));
                return;
            };

            let cfg = kernel.config_snapshot();
            let available = librefang_kernel::model_router::ProfileCatalog::load_cached(
                cfg.home_dir.as_path(),
                &cfg.model_router,
            )
            .names();

            let mode = match entry.manifest.model.mode {
                librefang_types::agent::ModelMode::Fixed => "fixed",
                librefang_types::agent::ModelMode::Flexible => "flexible",
            }
            .to_string();
            let router_override = entry.manifest.model.router_override.as_ref();
            let allowed_profiles = router_override
                .map(|o| o.allowed_profiles.iter().cloned().collect())
                .unwrap_or_default();
            let cost_budget = router_override
                .and_then(|o| o.cost_budget)
                .map(|t| t.as_str().to_string());
            let default_profile = router_override.and_then(|o| o.default_profile.clone());
            let fixed = router_override.map(|o| o.fixed).unwrap_or(false);
            // Same test the kernel's model selection applies, against the same live config snapshot (#8446).
            let stable_mode = cfg.mode == librefang_types::config::KernelMode::Stable;

            let _ = tx.send(AppEvent::AgentModelRoutingLoaded {
                mode,
                allowed_profiles,
                cost_budget,
                default_profile,
                fixed,
                available,
                stable_mode,
                pinned_model: entry.manifest.pinned_model.clone(),
            });
        }
    });
}

/// Persist an agent's model routing mode and router override.
///
/// `default_profile` and `fixed` are not editable from this screen; they are
/// the values the preceding [`spawn_fetch_agent_model_routing`] loaded,
/// threaded through so a save of mode/allowlist/budget does not clear them
/// (#7781 review).
#[allow(clippy::too_many_arguments)]
pub fn spawn_update_agent_model_routing(
    backend: BackendRef,
    agent_id: String,
    mode: String,
    allowed_profiles: Vec<String>,
    cost_budget: Option<String>,
    default_profile: Option<String>,
    fixed: bool,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            match client
                .put(format!("{base_url}/api/agents/{agent_id}/model_routing"))
                .json(&serde_json::json!({
                    "mode": mode,
                    "allowed_profiles": allowed_profiles,
                    "cost_budget": cost_budget,
                }))
                .send()
            {
                Ok(resp) if resp.status().is_success() => {
                    let _ = tx.send(AppEvent::AgentModelRoutingUpdated(agent_id));
                }
                _ => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                        "tui-event-model-routing-update-failed",
                    )));
                }
            }
        }
        BackendRef::InProcess(kernel) => {
            if let Ok(uuid) = uuid::Uuid::parse_str(&agent_id) {
                let aid = librefang_types::agent::AgentId(uuid);
                let flexible = mode == "flexible";
                let router_mode = if flexible {
                    librefang_types::agent::ModelMode::Flexible
                } else {
                    librefang_types::agent::ModelMode::Fixed
                };
                let router_override =
                    flexible.then(|| librefang_types::model_profile::AgentRouterOverride {
                        fixed,
                        allowed_profiles: allowed_profiles.into_iter().collect(),
                        cost_budget: cost_budget
                            .as_deref()
                            .and_then(librefang_types::model_profile::CostTier::parse),
                        default_profile,
                    });
                match kernel.set_agent_model_routing(aid, router_mode, router_override) {
                    Ok(()) => {
                        let _ = tx.send(AppEvent::AgentModelRoutingUpdated(agent_id));
                    }
                    Err(_) => {
                        let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                            "tui-event-model-routing-update-failed",
                        )));
                    }
                }
            }
        }
    });
}

// ── New screen spawn functions ───────────────────────────────────────────────

/// Build a blocking reqwest client for daemon calls.
///
/// When `api_key` is `Some`, attaches an `Authorization: Bearer <key>` default
/// header so every request through this client is authenticated.
fn make_daemon_client(api_key: Option<&str>) -> reqwest::blocking::Client {
    make_daemon_client_with_timeout(api_key, Duration::from_secs(5))
}

/// Build a blocking reqwest client for daemon calls with a custom timeout.
///
/// When `api_key` is `Some`, attaches an `Authorization: Bearer <key>` default
/// header so every request through this client is authenticated.
fn make_daemon_client_with_timeout(
    api_key: Option<&str>,
    timeout: Duration,
) -> reqwest::blocking::Client {
    let mut builder = crate::http_client::client_builder().timeout(timeout);
    if let Some(key) = api_key {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Ok(val) = reqwest::header::HeaderValue::from_str(&format!("Bearer {key}")) {
            headers.insert(reqwest::header::AUTHORIZATION, val);
        }
        builder = builder.default_headers(headers);
    }
    builder
        .build()
        .unwrap_or_else(|_| crate::http_client::new_client())
}

/// The reason a non-success daemon response gives, as a line for the operator.
///
/// The daemon answers a rejected request with a JSON body carrying the reason, and that reason is the whole diagnosis — `YAML parse error at line 3` for a broken marketplace skill, `skill not found on registry` for a slug that no longer exists.
/// A screen that discards it and prints its own generic line spends the operator a debugging round trip: the message reads like the daemon fell over, so they go looking for a fault in their own installation when the daemon already named a fault in someone else's artefact.
///
/// When the body carries no usable reason, the status line is the only thing actually known, so that is what gets reported rather than an invented cause.
fn daemon_error_detail(status: reqwest::StatusCode, body: Option<&serde_json::Value>) -> String {
    body.and_then(daemon_error_reason)
        .map(flatten_to_one_line)
        .filter(|reason| !reason.is_empty())
        .unwrap_or_else(|| {
            crate::i18n::t_args(
                "tui-event-daemon-http-status",
                &[("status", &status_line(status))],
            )
        })
}

/// Pull the reason out of whichever error envelope the daemon used.
///
/// Two shapes are in service and both have to be read.
/// `librefang-api`'s standard `ApiErrorResponse` nests the reason as `error.message` and mirrors it at the top level as `message` (`crates/librefang-api/src/types.rs`) — that is what every route behind backups, sessions, memory KV, model overrides, provider keys, hands and `DELETE /api/agents/{id}` returns, so it covers most of this module's call sites.
/// The ad-hoc `Json(json!({"error": reason}))` tuples used by ClawHub install and the agent-config routes put a bare string at `error` instead.
/// Reading only the bare string leaves the majority of endpoints reporting nothing but a status code, which is the whole defect this helper exists to remove; `spawn_restore_backup` in this module already read both shapes.
fn daemon_error_reason(body: &serde_json::Value) -> Option<&str> {
    let error = body.get("error");
    error
        .and_then(|v| v.as_str())
        .or_else(|| {
            error
                .and_then(|v| v.get("message"))
                .and_then(|v| v.as_str())
        })
        .or_else(|| body.get("message").and_then(|v| v.as_str()))
}

/// `409 Conflict` rather than a bare `409`.
///
/// The reason phrase costs nothing and is half of what a status code tells the operator, and the module's other status-reporting handler (`spawn_create_workflow`) already prints it.
fn status_line(status: reqwest::StatusCode) -> String {
    match status.canonical_reason() {
        Some(reason) => format!("{} {reason}", status.as_str()),
        None => status.as_str().to_string(),
    }
}

/// Flatten a daemon reason onto the single line a status area can show.
///
/// The bytes are not always the daemon's own: a rejected ClawHub install echoes the registry's `SkillError` verbatim, so a third party chooses them.
/// A newline breaks the one-line status area and an escape byte reaches the terminal through ratatui's cell buffer, so control characters collapse to spaces and runs of whitespace fold together.
fn flatten_to_one_line(text: &str) -> String {
    let uncontrolled: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    uncontrolled
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A transport failure, with the cause `reqwest`'s own `Display` leaves out.
///
/// `reqwest::Error`'s `Display` prints the kind and the URL and stops — `error sending request for url (http://127.0.0.1:4545/api/backups)` — keeping the part that decides the operator's next step (`Connection refused`: the daemon is not running; `operation timed out`: it is running but wedged) on the `source()` chain.
/// Without walking the chain every transport failure renders identically, which is the same loss of information as the generic line this helper replaced.
fn transport_detail(error: &reqwest::Error) -> String {
    let mut line = error.to_string();
    let mut next = std::error::Error::source(error);
    while let Some(cause) = next {
        let text = cause.to_string();
        if !text.is_empty() && !line.contains(&text) {
            line.push_str(": ");
            line.push_str(&text);
        }
        next = cause.source();
    }
    flatten_to_one_line(&line)
}

/// Join an operation's generic summary line to the reason behind it.
fn with_detail(summary: String, detail: String) -> String {
    crate::i18n::t_args(
        "tui-event-daemon-failure-detail",
        &[("summary", &summary), ("detail", &detail)],
    )
}

/// Collapse a daemon call into either its response or the line to show the operator.
///
/// Every caller used to write `Ok(resp) if resp.status().is_success() => … , _ => <generic line>`, which threw away two different things at once: the reason the daemon put in the body, and the distinction between *the daemon rejected this* and *the request never reached the daemon* — two problems with two different next steps, reported identically.
///
/// `summary` is called only on failure, so the localized generic line is built only when it is going to be shown.
fn daemon_response(
    outcome: Result<reqwest::blocking::Response, reqwest::Error>,
    summary: impl FnOnce() -> String,
) -> Result<reqwest::blocking::Response, String> {
    match outcome {
        Ok(resp) if resp.status().is_success() => Ok(resp),
        Ok(resp) => {
            let status = resp.status();
            let body = resp.json::<serde_json::Value>().ok();
            Err(with_detail(
                summary(),
                daemon_error_detail(status, body.as_ref()),
            ))
        }
        // The request never left, so there is no daemon verdict to report; the
        // transport error is the actionable part.
        Err(e) => Err(with_detail(summary(), transport_detail(&e))),
    }
}

/// Collapse a daemon read into its decoded JSON body or the line to show the operator.
///
/// This is [`daemon_response`] plus the decode step every list fetch needs.
/// A 200 whose body is not JSON (a proxy's login page, a truncated answer) is a failure with its own detail, not an empty list.
///
/// `summary` is `Fn` rather than `FnOnce` because either step can fail and both need the same summary line.
fn fetch_json(
    outcome: Result<reqwest::blocking::Response, reqwest::Error>,
    summary: impl Fn() -> String,
) -> Result<serde_json::Value, String> {
    daemon_response(outcome, &summary)?
        .json::<serde_json::Value>()
        .map_err(|e| with_detail(summary(), transport_detail(&e)))
}

// ── Response parsers ────────────────────────────────────────────────────────
//
// Each parser reads the exact shape its handler emits; the fixtures in `api_shape_tests` are copied from those handlers' `json!` output.
// List rows go through `api_json::list_items`, which accepts the paginated `items` envelope, a named collection, or a bare array.

fn str_field(v: &serde_json::Value, key: &str, fallback: &str) -> String {
    v[key].as_str().unwrap_or(fallback).to_string()
}

/// `GET /api/status`.
fn parse_dashboard_status(body: &serde_json::Value) -> AppEvent {
    AppEvent::DashboardData {
        agent_count: body["agent_count"].as_u64().unwrap_or(0),
        uptime_secs: body["uptime_seconds"].as_u64().unwrap_or(0),
        version: str_field(body, "version", "?"),
        provider: str_field(body, "default_provider", ""),
        model: str_field(body, "default_model", ""),
    }
}

/// `GET /api/audit/recent` for the dashboard panel.
fn parse_audit_rows(body: &serde_json::Value) -> Vec<AuditRow> {
    crate::api_json::list_items(body, None)
        .iter()
        .map(|r| AuditRow {
            timestamp: str_field(r, "timestamp", ""),
            agent: str_field(r, "agent_id", ""),
            action: str_field(r, "action", ""),
            detail: str_field(r, "detail", ""),
        })
        .collect()
}

/// `GET /api/audit/recent` for the audit screen; each entry's own chain hash is shown in the hash column.
fn parse_audit_entries(body: &serde_json::Value) -> Vec<AuditEntry> {
    crate::api_json::list_items(body, None)
        .iter()
        .map(|e| AuditEntry {
            timestamp: str_field(e, "timestamp", ""),
            action: str_field(e, "action", ""),
            agent: str_field(e, "agent_id", ""),
            detail: str_field(e, "detail", ""),
            tip_hash: str_field(e, "hash", ""),
        })
        .collect()
}

/// `GET /api/workflows`.
fn parse_workflows(body: &serde_json::Value) -> Vec<WorkflowInfo> {
    crate::api_json::list_items(body, None)
        .iter()
        .map(|wf| WorkflowInfo {
            id: str_field(wf, "id", "?"),
            name: str_field(wf, "name", "?"),
            steps: wf["steps"].as_u64().unwrap_or(0) as usize,
            created: str_field(wf, "created_at", ""),
        })
        .collect()
}

/// `GET /api/triggers`, which answers `{"triggers":[...],"total":N}` with the pattern serialised from its enum.
fn parse_triggers(body: &serde_json::Value) -> Vec<TriggerInfo> {
    crate::api_json::list_items(body, Some("triggers"))
        .iter()
        .map(|tr| TriggerInfo {
            id: str_field(tr, "id", "?"),
            agent_id: str_field(tr, "agent_id", "?"),
            pattern: crate::api_json::display_value(&tr["pattern"], "?"),
            fires: tr["fire_count"].as_u64().unwrap_or(0),
            enabled: tr["enabled"].as_bool().unwrap_or(true),
        })
        .collect()
}

/// `GET /api/sessions`; rows carry the agent's id but not its name, so the id stands in for the name column.
fn parse_sessions(body: &serde_json::Value) -> Vec<SessionInfo> {
    crate::api_json::list_items(body, None)
        .iter()
        .map(|s| {
            let agent_id = str_field(s, "agent_id", "");
            SessionInfo {
                id: str_field(s, "session_id", ""),
                agent_name: s["agent_name"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| agent_id.clone()),
                agent_id,
                message_count: s["message_count"].as_u64().unwrap_or(0),
                created: str_field(s, "created_at", ""),
            }
        })
        .collect()
}

/// `GET /api/usage/summary`.
fn parse_usage_summary(body: &serde_json::Value) -> UsageSummary {
    UsageSummary {
        total_input_tokens: body["total_input_tokens"].as_u64().unwrap_or(0),
        total_output_tokens: body["total_output_tokens"].as_u64().unwrap_or(0),
        total_cost_usd: body["total_cost_usd"].as_f64().unwrap_or(0.0),
        total_calls: body["call_count"].as_u64().unwrap_or(0),
    }
}

/// `GET /api/usage/by-model`, which answers `{"models":[...]}`.
fn parse_usage_by_model(body: &serde_json::Value) -> Vec<ModelUsage> {
    crate::api_json::list_items(body, Some("models"))
        .iter()
        .map(|m| ModelUsage {
            model_id: str_field(m, "model", ""),
            input_tokens: m["total_input_tokens"].as_u64().unwrap_or(0),
            output_tokens: m["total_output_tokens"].as_u64().unwrap_or(0),
            cost_usd: m["total_cost_usd"].as_f64().unwrap_or(0.0),
            calls: m["call_count"].as_u64().unwrap_or(0),
        })
        .collect()
}

/// `GET /api/usage` (per-agent rows).
fn parse_usage_by_agent(body: &serde_json::Value) -> Vec<AgentUsage> {
    crate::api_json::list_items(body, None)
        .iter()
        .map(|a| AgentUsage {
            agent_name: str_field(a, "name", ""),
            agent_id: str_field(a, "agent_id", ""),
            total_tokens: a["total_tokens"].as_u64().unwrap_or(0),
            cost_usd: a["total_cost_usd"].as_f64().unwrap_or(0.0),
            tool_calls: a["tool_calls"].as_u64().unwrap_or(0),
        })
        .collect()
}

/// `GET /api/peers`; the agent count is the length of each peer's `agents` list.
fn parse_peers(body: &serde_json::Value) -> Vec<PeerInfo> {
    crate::api_json::list_items(body, None)
        .iter()
        .map(|p| PeerInfo {
            node_id: str_field(p, "node_id", ""),
            node_name: str_field(p, "node_name", ""),
            address: str_field(p, "address", ""),
            state: str_field(p, "state", ""),
            agent_count: p["agents"]
                .as_array()
                .map(|a| a.len() as u64)
                .or_else(|| p["agent_count"].as_u64())
                .unwrap_or(0),
            protocol_version: crate::api_json::display_value(&p["protocol_version"], ""),
        })
        .collect()
}

/// `GET /api/audit/recent` for the logs screen.
fn parse_log_entries(body: &serde_json::Value) -> Vec<LogEntry> {
    crate::api_json::list_items(body, None)
        .iter()
        .map(|e| {
            let action = str_field(e, "action", "");
            let detail = str_field(e, "detail", "");
            let level = super::screens::logs::classify_level(&action, &detail);
            LogEntry {
                timestamp: str_field(e, "timestamp", ""),
                level,
                action,
                detail,
                agent: str_field(e, "agent_id", ""),
            }
        })
        .collect()
}

/// `GET /api/agents` for the memory screen's agent picker.
fn parse_memory_agents(body: &serde_json::Value) -> Vec<AgentEntry> {
    crate::api_json::list_items(body, None)
        .iter()
        .map(|a| AgentEntry {
            id: str_field(a, "id", ""),
            name: str_field(a, "name", ""),
        })
        .collect()
}

/// `GET /api/skills`; `runtime` is the Debug name of the runtime enum and `source` an object tagged by `type`.
fn parse_skills(body: &serde_json::Value) -> Vec<SkillInfo> {
    crate::api_json::list_items(body, None)
        .iter()
        .map(|s| SkillInfo {
            name: str_field(s, "name", ""),
            runtime: str_field(s, "runtime", "").to_lowercase(),
            source: s["source"]["type"]
                .as_str()
                .or_else(|| s["source"].as_str())
                .unwrap_or("")
                .to_string(),
            description: str_field(s, "description", ""),
        })
        .collect()
}

/// `GET /api/mcp/servers`, which lists every configured server under `configured` and the live connections, with their tool counts, under `connected`.
fn parse_mcp_servers(body: &serde_json::Value) -> Vec<McpServerInfo> {
    let live = crate::api_json::list_items(body, Some("connected"));
    crate::api_json::list_items(body, Some("configured"))
        .iter()
        .map(|s| {
            let name = str_field(s, "name", "");
            let conn = live
                .iter()
                .find(|c| c["name"].as_str() == Some(name.as_str()));
            McpServerInfo {
                connected: conn.and_then(|c| c["connected"].as_bool()).unwrap_or(false),
                tool_count: conn.and_then(|c| c["tools_count"].as_u64()).unwrap_or(0) as usize,
                name,
            }
        })
        .collect()
}

/// `GET /api/tools`, which answers `{"tools":[...],"total":N}`.
fn parse_tools(body: &serde_json::Value) -> Vec<ToolInfo> {
    crate::api_json::list_items(body, Some("tools"))
        .iter()
        .map(|t| ToolInfo {
            name: str_field(t, "name", ""),
            description: str_field(t, "description", ""),
        })
        .collect()
}

/// `GET /api/hands`, which answers the paginated `{items,total,...}` envelope.
fn parse_hands(body: &serde_json::Value) -> Vec<HandInfo> {
    crate::api_json::list_items(body, Some("hands"))
        .iter()
        .map(|h| HandInfo {
            id: str_field(h, "id", ""),
            name: str_field(h, "name", ""),
            description: str_field(h, "description", ""),
            category: str_field(h, "category", ""),
            icon: str_field(h, "icon", ""),
            requirements_met: h["requirements_met"].as_bool().unwrap_or(false),
        })
        .collect()
}

/// Run a fetch and send exactly one event for it: its success event, or `FetchError` with the reason.
///
/// The list fetches in this module each used to decide on their own which event to send, and sending the success event was the path of least resistance: an `if let Ok(...)` with no `else` compiled without complaint and sent nothing at all when the request failed, and a fallback to an empty payload rendered a 500 as "nothing here" (#8154).
/// Taking the fetch as a closure that returns `Result` moves that decision here, once.
/// A helper cannot produce its event without also saying what happens when the request fails, and `?` on [`fetch_json`] is the short way to say it.
fn send_fetched(tx: &mpsc::Sender<AppEvent>, fetch: impl FnOnce() -> Result<AppEvent, String>) {
    let _ = tx.send(fetch().unwrap_or_else(AppEvent::FetchError));
}

/// Fetch sessions list.
pub fn spawn_fetch_sessions(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/sessions")).send(),
                    || crate::i18n::t("tui-event-sessions-fetch-failed"),
                )?;
                Ok(AppEvent::SessionsLoaded(parse_sessions(&body)))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::SessionsLoaded(Vec::new()));
        }
    });
}

/// Delete a session.
pub fn spawn_delete_session(backend: BackendRef, session_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .delete(format!("{base_url}/api/sessions/{session_id}"))
                    .send(),
                || {
                    crate::i18n::t_args(
                        "tui-event-session-delete-failed",
                        &[("session_id", &session_id)],
                    )
                },
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::SessionDeleted(session_id));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-session-management-not-available-in-process",
            )));
        }
    });
}

/// Fetch agents for memory screen agent selector.
/// Fetch the memory configuration for the terminal's config panel.
///
/// Reads `effective_extraction_model` and `extraction_model_source` rather
/// than the raw `extraction_model`: unset means "inherit the kernel default",
/// so the raw field answers "nobody chose one" instead of naming the model
/// that runs after every reply.
///
/// Daemon-only. The in-process backend has no HTTP surface to ask, and the
/// panel says so rather than showing a blank as if it were configuration.
///
/// Every exit path sends an event. The screen renders `config: None`
/// identically for "not fetched yet", "the daemon refused" and "we are
/// in-process", so a silent return is indistinguishable from still-loading
/// (#8141).
pub fn spawn_fetch_memory_config(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || {
        let BackendRef::Daemon { base_url, api_key } = backend else {
            let _ = tx.send(AppEvent::MemoryConfigFailed(FetchFailure::RequiresDaemon));
            return;
        };
        let client = make_daemon_client(api_key.as_deref());
        let resp = match client.get(format!("{base_url}/api/memory/config")).send() {
            Ok(r) => r,
            Err(e) => {
                let _ = tx.send(AppEvent::MemoryConfigFailed(FetchFailure::Error(
                    e.to_string(),
                )));
                return;
            }
        };
        let status = resp.status();
        if !status.is_success() {
            let _ = tx.send(AppEvent::MemoryConfigFailed(FetchFailure::Error(
                status.to_string(),
            )));
            return;
        }
        let body = match resp.json::<serde_json::Value>() {
            Ok(b) => b,
            Err(e) => {
                let _ = tx.send(AppEvent::MemoryConfigFailed(FetchFailure::Error(
                    e.to_string(),
                )));
                return;
            }
        };
        let pm = &body["proactive_memory"];
        let view = crate::tui::screens::memory::MemoryConfigView {
            embedding_provider: body["embedding_provider"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            embedding_model: body["embedding_model"].as_str().unwrap_or("").to_string(),
            auto_memorize: pm["auto_memorize"].as_bool().unwrap_or(false),
            auto_retrieve: pm["auto_retrieve"].as_bool().unwrap_or(false),
            effective_extraction_model: pm["effective_extraction_model"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            // The raw setting travels alongside it, because it is the only one
            // of the two a save may write back: the resolved name has already
            // lost its provider prefix, and is `[default_model]`'s when nothing
            // was configured at all.
            configured_extraction_model: pm["extraction_model"].as_str().map(str::to_string),
            extraction_model_inherited: pm["extraction_model_source"].as_str()
                == Some("inherited_default"),
        };
        let _ = tx.send(AppEvent::MemoryConfigLoaded(view));
    });
}

/// Read the outcome of a memory-config PATCH out of its response body.
///
/// `memory_config_patch` returns `(StatusCode::OK, Json(body))` on every path
/// that got as far as writing the file, and its contract says clients MUST
/// inspect `body.status`: `"applied"` is a clean save, `"partial"` means the
/// TOML reached disk but `reload_config()` rejected it, leaving the running
/// kernel on the boot snapshot with the validator output in `reload_error`.
/// Reading the HTTP status alone reports that as a clean "Saved" while nothing
/// the operator changed is in effect.
///
/// Split out of the request thread so the discrimination is testable without
/// standing up an HTTP server.
fn interpret_memory_config_patch_body(json: &serde_json::Value) -> Result<(), FetchFailure> {
    if json["status"].as_str() == Some("applied") {
        return Ok(());
    }
    let mut reason = crate::i18n::t("tui-memory-config-save-partial");
    if let Some(err) = json["reload_error"].as_str() {
        reason.push_str(": ");
        reason.push_str(err);
    }
    Err(FetchFailure::Error(reason))
}

/// Write the memory configuration back.
///
/// `extraction_model` is `None` when the operator did not edit it, and the
/// field is then left out of the PATCH entirely: the endpoint only writes the
/// keys a request carries, so omitting it is what keeps a boolean-only save
/// from rewriting the model. Sending the panel's displayed name instead would
/// strip a `provider/` prefix, pin a model that was inheriting, or overwrite a
/// change that is still waiting for a restart to take effect.
pub fn spawn_save_memory_config(
    backend: BackendRef,
    auto_memorize: bool,
    auto_retrieve: bool,
    extraction_model: Option<String>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || {
        let BackendRef::Daemon { base_url, api_key } = backend else {
            // Without this the panel sits on "Saving..." forever: nothing is
            // spawned, no event arrives, and the operator has no way to tell
            // the save is never going to happen.
            let _ = tx.send(AppEvent::MemoryConfigSaved(Err(
                FetchFailure::RequiresDaemon,
            )));
            return;
        };
        // This write reads config.toml, rewrites it, and runs a full
        // `reload_config()` that can rebuild the embedding/extraction
        // drivers and rescan skills — the 5 s default is a read timeout
        // sized for a GET, not for this.
        let client = make_daemon_client_with_timeout(api_key.as_deref(), Duration::from_secs(30));
        let mut proactive_memory = serde_json::json!({
            "auto_memorize": auto_memorize,
            "auto_retrieve": auto_retrieve,
        });
        if let Some(model) = extraction_model.as_deref().map(str::trim) {
            // An emptied field is not a request to configure the empty string,
            // and the endpoint has no "unset" for this key — leave it alone.
            if !model.is_empty() {
                proactive_memory["extraction_model"] = serde_json::Value::String(model.to_string());
            }
        }
        let body = serde_json::json!({ "proactive_memory": proactive_memory });
        let result = match client
            .patch(format!("{base_url}/api/memory/config"))
            .json(&body)
            .send()
        {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    // The endpoint's contract: PATCH returns 200 on every
                    // path that reached disk, and `body.status` — not the
                    // HTTP status — discriminates a clean save ("applied")
                    // from one where the write succeeded but the live
                    // reload failed ("partial", `restart_required: true`).
                    // Treating 200 alone as success reports that case as a
                    // clean "Saved" with the daemon still on the boot
                    // snapshot.
                    match resp.json::<serde_json::Value>() {
                        Ok(json) => interpret_memory_config_patch_body(&json),
                        Err(e) => Err(FetchFailure::Error(e.to_string())),
                    }
                } else {
                    // The body is where the API explains a 400; a status line
                    // reading "400 Bad Request" alone does not say which field.
                    let body = resp.text().unwrap_or_default();
                    let detail = body.trim();
                    let mut reason = status.to_string();
                    if !detail.is_empty() {
                        reason.push_str(": ");
                        reason.push_str(detail);
                    }
                    Err(FetchFailure::Error(reason))
                }
            }
            Err(e) => Err(FetchFailure::Error(e.to_string())),
        };
        let _ = tx.send(AppEvent::MemoryConfigSaved(result));
    });
}

pub fn spawn_fetch_memory_agents(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(client.get(format!("{base_url}/api/agents")).send(), || {
                    crate::i18n::t("tui-event-agents-fetch-failed")
                })?;
                Ok(AppEvent::MemoryAgentsLoaded(parse_memory_agents(&body)))
            });
        }
        BackendRef::InProcess(kernel) => {
            let agents: Vec<AgentEntry> = kernel
                .agent_registry_ref()
                .list()
                .iter()
                .map(|e| AgentEntry {
                    id: format!("{}", e.id),
                    name: e.name.clone(),
                })
                .collect();
            let _ = tx.send(AppEvent::MemoryAgentsLoaded(agents));
        }
    });
}

/// Fetch KV pairs for an agent.
pub fn spawn_fetch_memory_kv(backend: BackendRef, agent_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(
                    client
                        .get(format!("{base_url}/api/memory/agents/{agent_id}/kv"))
                        .send(),
                    || crate::i18n::t_args("tui-event-kv-fetch-failed", &[("agent_id", &agent_id)]),
                )?;
                let pairs: Vec<KvPair> = if let Some(obj) = body.as_object() {
                    obj.iter()
                        .map(|(k, v)| KvPair {
                            key: k.clone(),
                            value: v.as_str().unwrap_or(&v.to_string()).to_string(),
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                Ok(AppEvent::MemoryKvLoaded(pairs))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::MemoryKvLoaded(Vec::new()));
        }
    });
}

/// Save a KV pair.
pub fn spawn_save_memory_kv(
    backend: BackendRef,
    agent_id: String,
    key: String,
    value: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .put(crate::commands::monitoring::memory_kv_url(
                        &base_url, &agent_id, &key,
                    ))
                    .json(&serde_json::json!({"value": value}))
                    .send(),
                || crate::i18n::t("tui-event-kv-save-failed"),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::MemoryKvSaved { key });
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-kv-not-available-in-process",
            )));
        }
    });
}

/// Delete a KV pair.
pub fn spawn_delete_memory_kv(
    backend: BackendRef,
    agent_id: String,
    key: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .delete(crate::commands::monitoring::memory_kv_url(
                        &base_url, &agent_id, &key,
                    ))
                    .send(),
                || crate::i18n::t("tui-event-kv-delete-failed"),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::MemoryKvDeleted(key));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-kv-not-available-in-process",
            )));
        }
    });
}

/// Fetch installed skills.
pub fn spawn_fetch_skills(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(client.get(format!("{base_url}/api/skills")).send(), || {
                    crate::i18n::t("tui-event-skills-fetch-failed")
                })?;
                Ok(AppEvent::SkillsLoaded(parse_skills(&body)))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::SkillsLoaded(Vec::new()));
        }
    });
}

/// Search ClawHub marketplace.
pub fn spawn_search_clawhub(backend: BackendRef, query: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let encoded: String = query
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' || c == '~' {
                        c.to_string()
                    } else {
                        format!("%{:02X}", c as u32)
                    }
                })
                .collect();
            let url = format!("{base_url}/api/clawhub/search?q={encoded}");
            send_fetched(&tx, || {
                let body = fetch_json(client.get(&url).send(), || {
                    crate::i18n::t("tui-event-clawhub-search-failed")
                })?;
                let results = parse_clawhub_results(&body);
                Ok(AppEvent::ClawHubLoaded(results))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::ClawHubLoaded(Vec::new()));
        }
    });
}

/// Browse ClawHub marketplace.
pub fn spawn_browse_clawhub(backend: BackendRef, sort: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let url = format!("{base_url}/api/clawhub/browse?sort={sort}");
            send_fetched(&tx, || {
                let body = fetch_json(client.get(&url).send(), || {
                    crate::i18n::t("tui-event-clawhub-browse-failed")
                })?;
                let results = parse_clawhub_results(&body);
                Ok(AppEvent::ClawHubLoaded(results))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::ClawHubLoaded(Vec::new()));
        }
    });
}

fn parse_clawhub_results(body: &serde_json::Value) -> Vec<ClawHubResult> {
    // API returns {"items": [...]} wrapper, fall back to bare array for compat
    let items = body
        .get("items")
        .and_then(|v| v.as_array())
        .or_else(|| body.as_array());

    items
        .map(|arr| {
            let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
            arr.iter()
                .map(|r| ClawHubResult {
                    name: r["name"].as_str().unwrap_or("").to_string(),
                    slug: r["slug"].as_str().unwrap_or("").to_string(),
                    description: r["description"].as_str().unwrap_or("").to_string(),
                    downloads: r["downloads"].as_u64().unwrap_or(0),
                    runtime: r["runtime"].as_str().unwrap_or("").to_string(),
                })
                // The index serves the same skill under more than one display
                // casing ("Prd" and "prd"), and the install call addresses a
                // skill by slug — so the duplicates are one skill, not two.
                // Left as-is the browse list showed it twice and a single
                // install press lit the pending state on every copy.
                //
                // Keyed on the lowercased slug, and first-wins: the index is
                // returned in relevance order, so the first spelling of a slug
                // is the one the server ranked highest.
                .filter(|entry| seen.insert(entry.slug.to_lowercase()))
                .collect()
        })
        .unwrap_or_default()
}

/// Install a skill from ClawHub.
pub fn spawn_install_skill(backend: BackendRef, slug: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .post(format!("{base_url}/api/clawhub/install"))
                    .json(&serde_json::json!({"slug": slug}))
                    .send(),
                || crate::i18n::t_args("tui-event-skill-install-failed", &[("slug", &slug)]),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::SkillInstalled(slug));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-skill-install-not-available-in-process",
            )));
        }
    });
}

/// Uninstall a skill.
pub fn spawn_uninstall_skill(backend: BackendRef, name: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .post(format!("{base_url}/api/skills/uninstall"))
                    .json(&serde_json::json!({"name": name}))
                    .send(),
                || crate::i18n::t_args("tui-event-skill-uninstall-failed", &[("name", &name)]),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::SkillUninstalled(name));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-skill-uninstall-not-available-in-process",
            )));
        }
    });
}

/// Fetch MCP servers.
pub fn spawn_fetch_mcp_servers(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/mcp/servers")).send(),
                    || crate::i18n::t("tui-event-mcp-fetch-failed"),
                )?;
                Ok(AppEvent::McpServersLoaded(parse_mcp_servers(&body)))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::McpServersLoaded(Vec::new()));
        }
    });
}

/// Fetch provider auth status for templates screen.
/// Reject a template name that could escape the templates directory or the URL path.
/// Mirrors `validate_template_name` in the API so a name the daemon would refuse fails here too instead of producing a confusing 404.
/// Names only ever originate from a directory listing, so this is belt-and-braces.
fn is_safe_template_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn workspace_agents_dir() -> std::path::PathBuf {
    librefang_kernel::config::librefang_home()
        .join("workspaces")
        .join("agents")
}

/// Operator-authored agent types, one flat `{name}.toml` each — the same directory
/// `POST`/`PUT /api/templates` writes (#7740).
fn agent_types_dir() -> std::path::PathBuf {
    librefang_types::agent_type_store::agent_types_dir_in(
        &librefang_kernel::config::librefang_home(),
    )
}

/// Resolve one agent type's manifest path, agent-types first.
///
/// Mirrors the precedence `GET /api/templates/{name}` uses, so the in-process backend
/// and the daemon backend spawn from the same document for the same row.
fn local_agent_type_path(name: &str) -> Option<std::path::PathBuf> {
    let own = agent_types_dir().join(format!("{name}.toml"));
    if own.is_file() {
        return Some(own);
    }
    let workspace = workspace_agents_dir().join(name).join("agent.toml");
    workspace.is_file().then_some(workspace)
}

/// Read the agent types on disk.
/// The in-process backend has no HTTP surface to ask, so it reads the same directory `GET /api/templates` serves.
fn local_agent_templates() -> Vec<TemplateInfo> {
    // Same two sources, and the same precedence, as `GET /api/templates`.
    let mut out = Vec::new();
    collect_agent_type_files(&agent_types_dir(), &mut out);
    collect_workspace_agent_manifests(&workspace_agents_dir(), &mut out);
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.name == b.name);
    out
}

/// Read `agent-types/{name}.toml` — the documents the write verbs own.
fn collect_agent_type_files(dir: &std::path::Path, out: &mut Vec<TemplateInfo>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_safe_template_name(name) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        push_template_info(name.to_string(), &content, &path, out);
    }
}

/// Read `workspaces/agents/{name}/agent.toml` — every live agent is spawnable-from too.
fn collect_workspace_agent_manifests(dir: &std::path::Path, out: &mut Vec<TemplateInfo>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_safe_template_name(&name) {
            continue;
        }
        let manifest_path = entry.path().join("agent.toml");
        let Ok(content) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        push_template_info(name, &content, &manifest_path, out);
    }
}

fn push_template_info(
    name: String,
    content: &str,
    path: &std::path::Path,
    out: &mut Vec<TemplateInfo>,
) {
    match toml::from_str::<librefang_types::agent::AgentManifest>(content) {
        Ok(manifest) => out.push(TemplateInfo {
            name,
            description: manifest.description,
            category: templates::MANIFEST_CATEGORY.to_string(),
            provider: manifest.model.provider,
            model: manifest.model.model,
            source: TemplateSource::Manifest,
        }),
        // Naming the file turns "my agent type vanished" into a one-line diagnosis instead of a silent absence.
        Err(e) => tracing::warn!(
            "skipping agent template {}: invalid manifest: {e}",
            path.display()
        ),
    }
}

fn parse_api_templates(body: &serde_json::Value) -> Vec<TemplateInfo> {
    body["templates"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let name = t["name"].as_str()?.to_string();
                    Some(TemplateInfo {
                        name,
                        description: t["description"].as_str().unwrap_or_default().to_string(),
                        category: templates::MANIFEST_CATEGORY.to_string(),
                        provider: t["provider"].as_str().unwrap_or("default").to_string(),
                        model: t["model"].as_str().unwrap_or("default").to_string(),
                        source: TemplateSource::Manifest,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Fetch the operator-created agent types (#7760).
///
/// The templates screen used to render a compiled-in list and nothing else, so `GET /api/templates` was never called and every agent type an operator created was invisible.
pub fn spawn_fetch_agent_templates(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => send_fetched(&tx, || {
            let client = make_daemon_client(api_key.as_deref());
            let body = fetch_json(
                client.get(format!("{base_url}/api/templates")).send(),
                || crate::i18n::t("tui-event-templates-fetch-failed"),
            )?;
            Ok(AppEvent::AgentTemplatesLoaded(parse_api_templates(&body)))
        }),
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::AgentTemplatesLoaded(local_agent_templates()));
        }
    });
}

/// Fetch one agent type's `agent.toml` verbatim, for spawning.
///
/// The screen used to string-format a manifest from the row's name and description and pin a fixed tool list onto it, so every agent type spawned from there got shell plus filesystem write plus network regardless of what its real manifest declared (#7760).
/// Reading the real file is the fix.
pub fn spawn_fetch_template_toml(backend: BackendRef, name: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || {
        let toml = if !is_safe_template_name(&name) {
            None
        } else {
            match backend {
                BackendRef::Daemon { base_url, api_key } => {
                    let client = make_daemon_client(api_key.as_deref());
                    client
                        .get(format!("{base_url}/api/templates/{name}/toml"))
                        .send()
                        .ok()
                        .filter(|resp| resp.status().is_success())
                        .and_then(|resp| resp.text().ok())
                }
                BackendRef::InProcess(_) => {
                    local_agent_type_path(&name).and_then(|p| std::fs::read_to_string(p).ok())
                }
            }
        };
        let _ = tx.send(AppEvent::TemplateTomlLoaded { name, toml });
    });
}

/// Promote an agent type to the registry via `POST /api/templates/{name}/promote`.
pub fn spawn_promote_agent_type(backend: BackendRef, name: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || {
        let result = match backend {
            BackendRef::Daemon { base_url, api_key } => {
                let client = make_daemon_client(api_key.as_deref());
                // Template names are validated to [A-Za-z0-9_-] so no URL encoding needed.
                match client
                    .post(format!("{base_url}/api/templates/{name}/promote"))
                    .json(&serde_json::json!({}))
                    .send()
                {
                    Ok(resp) if resp.status().is_success() => resp
                        .json::<serde_json::Value>()
                        .ok()
                        .and_then(|v| v["pr_url"].as_str().map(|s| s.to_string()))
                        .ok_or_else(|| crate::i18n::t("tui-event-promote-missing-pr-url")),
                    Ok(resp) => {
                        let status = resp.status();
                        let detail = resp.text().unwrap_or_default();
                        Err(crate::i18n::t_args(
                            "tui-event-promote-http-error",
                            &[
                                ("status", &status.to_string()),
                                ("detail", &detail.chars().take(200).collect::<String>()),
                            ],
                        ))
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
            BackendRef::InProcess(_) => {
                Err(crate::i18n::t("tui-event-promote-not-available-in-process"))
            }
        };
        let _ = tx.send(AppEvent::AgentTypePromoted { name, result });
    });
}

/// One row of a template's version history, as served by `GET /api/templates/{name}/history`.
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateVersionRow {
    pub id: String,
    pub timestamp: String,
    pub change_source: String,
}

/// Parse the body of `GET /api/templates/{name}/history` into display rows.
/// The endpoint answers `{"versions": [{id, template_name, timestamp, manifest_toml, change_source}, …]}` —
/// a missing or non-array `versions` envelope is an error, not an empty list, because a failed
/// request must not render the same "no history" state as an empty list.
/// This guarantee stops at the envelope: within one row, a missing or non-string `id` /
/// `timestamp` / `change_source` falls back to a placeholder (`"?"` / `"unknown"`) rather than
/// erroring, so a daemon that renamed a row field renders placeholders instead of surfacing the
/// shape mismatch.
pub(crate) fn parse_template_history(
    body: &serde_json::Value,
) -> Result<Vec<TemplateVersionRow>, String> {
    let items = body
        .get("versions")
        .ok_or_else(|| crate::i18n::t("tui-templates-history-shape"))?
        .as_array()
        .ok_or_else(|| crate::i18n::t("tui-templates-history-shape"))?;
    items
        .iter()
        .map(|v| {
            Ok(TemplateVersionRow {
                // The id is an integer in the current API but the row type is display-only,
                // so both a JSON number and a string are accepted without printing quotes.
                id: match v.get("id") {
                    Some(serde_json::Value::Number(n)) => n.to_string(),
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => "?".to_string(),
                },
                timestamp: v
                    .get("timestamp")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                change_source: v
                    .get("change_source")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
            })
        })
        .collect()
}

pub fn spawn_restore_from_registry(backend: BackendRef, name: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || {
        let (ok, message) = if !is_safe_template_name(&name) {
            (false, crate::i18n::t("tui-templates-restore-invalid-name"))
        } else {
            match backend {
                BackendRef::Daemon { base_url, api_key } => {
                    let client = make_daemon_client(api_key.as_deref());
                    let outcome = client
                        .post(format!("{base_url}/api/templates/{name}/restore"))
                        .send();
                    match daemon_response(outcome, || {
                        crate::i18n::t("tui-templates-restore-failed")
                    }) {
                        Ok(_) => (true, crate::i18n::t("tui-templates-restore-success")),
                        Err(message) => (false, message),
                    }
                }
                BackendRef::InProcess(_) => {
                    (false, crate::i18n::t("tui-templates-restore-daemon-only"))
                }
            }
        };
        let _ = tx.send(AppEvent::RegistryRestoreResult { name, ok, message });
    });
}

/// Restore a template to one specific historical version, via
/// `POST /api/templates/{name}/history/{version_id}/restore`.
///
/// Distinct from [`spawn_restore_from_registry`], which restores the registry's
/// current definition through `/restore` rather than a chosen version.
pub fn spawn_restore_template_version(
    backend: BackendRef,
    name: String,
    version_id: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || {
        let (ok, message) = if !is_safe_template_name(&name) || !is_safe_template_name(&version_id)
        {
            (false, crate::i18n::t("tui-templates-restore-invalid-name"))
        } else {
            match backend {
                BackendRef::Daemon { base_url, api_key } => {
                    let client = make_daemon_client(api_key.as_deref());
                    let outcome = client
                        .post(format!(
                            "{base_url}/api/templates/{name}/history/{version_id}/restore"
                        ))
                        .send();
                    match daemon_response(outcome, || {
                        crate::i18n::t("tui-templates-version-restore-failed")
                    }) {
                        Ok(_) => (true, crate::i18n::t("tui-templates-restore-success")),
                        Err(message) => (false, message),
                    }
                }
                BackendRef::InProcess(_) => {
                    (false, crate::i18n::t("tui-templates-restore-daemon-only"))
                }
            }
        };
        let _ = tx.send(AppEvent::TemplateVersionRestoreResult { name, ok, message });
    });
}

pub fn spawn_fetch_template_history(backend: BackendRef, name: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || {
        let result = if !is_safe_template_name(&name) {
            Err(crate::i18n::t("tui-templates-restore-invalid-name"))
        } else {
            match backend {
                BackendRef::Daemon { base_url, api_key } => {
                    let client = make_daemon_client(api_key.as_deref());
                    let outcome = client
                        .get(format!("{base_url}/api/templates/{name}/history"))
                        .send();
                    match daemon_response(outcome, || {
                        crate::i18n::t("tui-templates-history-failed")
                    }) {
                        Ok(resp) => match resp.json::<serde_json::Value>() {
                            Ok(body) => parse_template_history(&body),
                            Err(e) => Err(e.to_string()),
                        },
                        Err(message) => Err(message),
                    }
                }
                BackendRef::InProcess(_) => {
                    Err(crate::i18n::t("tui-templates-history-daemon-only"))
                }
            }
        };
        let _ = tx.send(AppEvent::TemplateHistoryLoaded { name, result });
    });
}

pub fn spawn_fetch_template_providers(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/providers")).send(),
                    || crate::i18n::t("tui-event-providers-fetch-failed"),
                )?;
                // API returns { "providers": [...], "total": N }
                let arr = body["providers"].as_array();
                let providers: Vec<ProviderAuth> = arr
                    .map(|arr| {
                        arr.iter()
                            .map(|p| {
                                let auth = p["auth_status"].as_str().unwrap_or("missing");
                                ProviderAuth {
                                    name: p["id"].as_str().unwrap_or("").to_string(),
                                    configured: auth == "configured" || auth == "not_required",
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(AppEvent::TemplateProvidersLoaded(providers))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::TemplateProvidersLoaded(Vec::new()));
        }
    });
}

/// Fetch security status.
pub fn spawn_fetch_security(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/security")).send(),
                    || crate::i18n::t("tui-event-security-fetch-failed"),
                )?;
                let features: Vec<SecurityFeature> = body
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|f| {
                                use super::screens::security::SecuritySection;
                                let section = match f["section"].as_str().unwrap_or("core") {
                                    "configurable" => SecuritySection::Configurable,
                                    "monitoring" => SecuritySection::Monitoring,
                                    _ => SecuritySection::Core,
                                };
                                SecurityFeature {
                                    name: f["name"].as_str().unwrap_or("").to_string(),
                                    active: f["active"].as_bool().unwrap_or(true),
                                    description: f["description"]
                                        .as_str()
                                        .unwrap_or("")
                                        .to_string(),
                                    section,
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                // An empty answer keeps the builtin defaults. That decision is the handler's, so the spinner still comes down.
                Ok(AppEvent::SecurityLoaded(features))
            });
        }
        BackendRef::InProcess(_) => {
            // The builtin defaults seeded by `SecurityState::new()` are the answer here; an empty list tells the handler to keep them and bring the spinner down, which sending nothing left up forever.
            let _ = tx.send(AppEvent::SecurityLoaded(Vec::new()));
        }
    });
}

/// Verify audit chain.
pub fn spawn_verify_chain(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            match client.get(format!("{base_url}/api/audit/verify")).send() {
                Ok(resp) => {
                    let body: serde_json::Value = resp.json().unwrap_or_default();
                    let valid = body["valid"].as_bool().unwrap_or(false);
                    let message = body["message"]
                        .as_str()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| {
                            crate::i18n::t("tui-event-security-verification-complete")
                        });
                    let _ = tx.send(AppEvent::SecurityChainVerified { valid, message });
                    let _ = tx.send(AppEvent::AuditChainVerified(valid));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::SecurityChainVerified {
                        valid: false,
                        message: format!("{e}"),
                    });
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::SecurityChainVerified {
                valid: true,
                message: crate::i18n::t("tui-event-security-chain-not-applicable"),
            });
        }
    });
}

/// Fetch audit entries (for dedicated audit screen).
pub fn spawn_fetch_audit(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(
                    client
                        .get(format!("{base_url}/api/audit/recent?n=200"))
                        .send(),
                    || crate::i18n::t("tui-event-audit-fetch-failed"),
                )?;
                Ok(AppEvent::AuditEntriesLoaded(parse_audit_entries(&body)))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::AuditEntriesLoaded(Vec::new()));
        }
    });
}

/// Fetch usage summary.
pub fn spawn_fetch_usage(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            // Summary
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/usage/summary")).send(),
                    || crate::i18n::t("tui-event-usage-summary-fetch-failed"),
                )?;
                Ok(AppEvent::UsageSummaryLoaded(parse_usage_summary(&body)))
            });
            // By model
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/usage/by-model")).send(),
                    || crate::i18n::t("tui-event-usage-by-model-fetch-failed"),
                )?;
                Ok(AppEvent::UsageByModelLoaded(parse_usage_by_model(&body)))
            });
            // By agent
            send_fetched(&tx, || {
                let body = fetch_json(client.get(format!("{base_url}/api/usage")).send(), || {
                    crate::i18n::t("tui-event-usage-by-agent-fetch-failed")
                })?;
                Ok(AppEvent::UsageByAgentLoaded(parse_usage_by_agent(&body)))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::UsageSummaryLoaded(UsageSummary::default()));
            let _ = tx.send(AppEvent::UsageByModelLoaded(Vec::new()));
            let _ = tx.send(AppEvent::UsageByAgentLoaded(Vec::new()));
        }
    });
}

/// Fetch settings providers.
pub fn spawn_fetch_providers(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/providers")).send(),
                    || crate::i18n::t("tui-event-providers-fetch-failed"),
                )?;
                // API returns { "providers": [...], "total": N }
                let arr = body["providers"].as_array();
                let providers: Vec<ProviderInfo> = arr
                    .map(|arr| {
                        arr.iter()
                            .map(|p| {
                                let auth = p["auth_status"].as_str().unwrap_or("missing");
                                let key_required = p["key_required"].as_bool().unwrap_or(true);
                                let configured = auth == "configured" || auth == "not_required";
                                let is_local =
                                    p["is_local"].as_bool().unwrap_or(false) || !key_required;
                                ProviderInfo {
                                    name: p["id"].as_str().unwrap_or("").to_string(),
                                    configured,
                                    env_var: p["api_key_env"].as_str().unwrap_or("").to_string(),
                                    is_local,
                                    reachable: if is_local {
                                        p["reachable"].as_bool()
                                    } else {
                                        None
                                    },
                                    latency_ms: if is_local {
                                        p["latency_ms"].as_u64()
                                    } else {
                                        None
                                    },
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(AppEvent::SettingsProvidersLoaded(providers))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::SettingsProvidersLoaded(Vec::new()));
        }
    });
}

/// Fetch settings models.
///
/// `GET /api/models` answers with `{ "models": [...], "total": n, "available": n }`.
/// Reading the body as a bare array — which this did — yields `None` on every
/// call, so the Settings > Models list rendered empty against a healthy daemon.
/// The chat model picker below already reads `body["models"]`; this is the same
/// shape.
/// The cost keys are the API's own (`input_cost_per_m` / `output_cost_per_m`);
/// the `cost_input` / `cost_output` names read here appear nowhere in the
/// response, so the prices column was pinned to `$0.00/$0.00`.
pub fn spawn_fetch_models(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(client.get(format!("{base_url}/api/models")).send(), || {
                    crate::i18n::t("tui-event-models-load-failed")
                })?;
                let models: Vec<ModelInfo> = body["models"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|m| ModelInfo {
                                id: m["id"].as_str().unwrap_or("").to_string(),
                                provider: m["provider"].as_str().unwrap_or("").to_string(),
                                tier: m["tier"].as_str().unwrap_or("").to_string(),
                                context_window: m["context_window"].as_u64().unwrap_or(0),
                                cost_input: m["input_cost_per_m"].as_f64().unwrap_or(0.0),
                                cost_output: m["output_cost_per_m"].as_f64().unwrap_or(0.0),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(AppEvent::SettingsModelsLoaded(models))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::SettingsModelsLoaded(Vec::new()));
        }
    });
}

/// Fetch the model catalogue for the Models screen, with each entry's effective
/// and catalog-declared capacity limits side by side (refs #7774).
///
/// `context_window` / `max_output_tokens` on the row are the values in force
/// after the operator override; `limits_catalog` carries what the registry or a
/// discovery probe declared. The screen needs both — the difference is what
/// tells an operator a model has been corrected, and what a reset restores.
pub fn spawn_fetch_model_catalog(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            match client.get(format!("{base_url}/api/models")).send() {
                Ok(resp) => {
                    if let Ok(body) = resp.json::<serde_json::Value>() {
                        let mut models: Vec<ModelRow> = body["models"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .map(|m| ModelRow {
                                        id: m["id"].as_str().unwrap_or("").to_string(),
                                        provider: m["provider"].as_str().unwrap_or("").to_string(),
                                        tier: m["tier"].as_str().unwrap_or("").to_string(),
                                        context_window_effective: m["context_window"]
                                            .as_u64()
                                            .unwrap_or(0),
                                        context_window_catalog: m["limits_catalog"]
                                            ["context_window"]
                                            .as_u64()
                                            .unwrap_or(0),
                                        max_output_tokens_effective: m["max_output_tokens"]
                                            .as_u64()
                                            .unwrap_or(0),
                                        max_output_tokens_catalog: m["limits_catalog"]
                                            ["max_output_tokens"]
                                            .as_u64()
                                            .unwrap_or(0),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        // The catalogue arrives in whatever order the providers
                        // were merged in; a stable sort keeps the cursor from
                        // landing on a different model after a refresh.
                        models.sort_by(|a, b| {
                            (a.provider.as_str(), a.id.as_str())
                                .cmp(&(b.provider.as_str(), b.id.as_str()))
                        });
                        let _ = tx.send(AppEvent::ModelCatalogLoaded(models));
                    }
                }
                Err(_) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                        "tui-event-models-load-failed",
                    )));
                    let _ = tx.send(AppEvent::ModelCatalogLoaded(Vec::new()));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-models-not-available-in-process",
            )));
            let _ = tx.send(AppEvent::ModelCatalogLoaded(Vec::new()));
        }
    });
}

/// Read the stored override document for one model, so a write can merge into
/// it instead of replacing it.
///
/// `PUT /api/models/overrides/{id}` takes a whole `ModelOverrides` document and
/// clears every field the body omits, so submitting only the two capacity
/// limits would silently drop the temperature, top-p and reasoning-effort
/// settings stored under the same key.
///
/// A read that fails (transport error, non-2xx, or a body that is not a JSON object) is an `Err` carrying the line built by `summary`, never an empty document.
/// Falling back to `{}` here is exactly the data loss the merge exists to prevent: the caller would then PUT a document holding only the limits, or DELETE the whole entry on reset.
fn read_model_overrides(
    client: &reqwest::blocking::Client,
    base_url: &str,
    key: &str,
    summary: impl Fn() -> String,
) -> Result<serde_json::Value, String> {
    let doc = fetch_json(
        client
            .get(format!("{base_url}/api/models/overrides/{key}"))
            .send(),
        &summary,
    )?;
    if doc.is_object() {
        Ok(doc)
    } else {
        Err(summary())
    }
}

/// Persist one model's operator capacity limits (refs #7774).
///
/// `None` for a limit removes that field, which lets the catalog answer again.
/// Everything else already stored under the key is carried across untouched.
pub fn spawn_save_model_limits(
    backend: BackendRef,
    key: String,
    context_window: Option<u64>,
    max_output_tokens: Option<u64>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let summary =
                || crate::i18n::t_args("tui-event-model-limits-save-failed", &[("model", &key)]);
            let mut doc = match read_model_overrides(&client, &base_url, &key, summary) {
                Ok(doc) => doc,
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                    return;
                }
            };
            set_or_clear(&mut doc, "context_window", context_window);
            set_or_clear(&mut doc, "max_output_tokens", max_output_tokens);
            let outcome = daemon_response(
                client
                    .put(format!("{base_url}/api/models/overrides/{key}"))
                    .json(&doc)
                    .send(),
                summary,
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::ModelLimitsSaved(key));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-models-not-available-in-process",
            )));
        }
    });
}

/// Drop one model's capacity-limit overrides so the catalog answers again.
///
/// Only the two limit fields are removed: the inference parameters under the
/// same key are a different concern and this screen does not own them. When
/// nothing is left, the whole entry is deleted so the file does not accumulate
/// empty documents.
pub fn spawn_reset_model_limits(backend: BackendRef, key: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let summary =
                || crate::i18n::t_args("tui-event-model-limits-reset-failed", &[("model", &key)]);
            let mut doc = match read_model_overrides(&client, &base_url, &key, summary) {
                Ok(doc) => doc,
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                    return;
                }
            };
            set_or_clear(&mut doc, "context_window", None);
            set_or_clear(&mut doc, "max_output_tokens", None);
            let empty = doc.as_object().map(|o| o.is_empty()).unwrap_or(true);
            let outcome = if empty {
                client
                    .delete(format!("{base_url}/api/models/overrides/{key}"))
                    .send()
            } else {
                client
                    .put(format!("{base_url}/api/models/overrides/{key}"))
                    .json(&doc)
                    .send()
            };
            let outcome = daemon_response(outcome, summary);
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::ModelLimitsReset(key));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-models-not-available-in-process",
            )));
        }
    });
}

/// Write `value` into `doc`, or remove the key entirely when it is `None`.
///
/// Removing rather than writing `null` matters: the field is
/// `skip_serializing_if = "Option::is_none"` on the way out, and leaving a
/// `null` behind would round-trip as a set-but-empty override.
fn set_or_clear(doc: &mut serde_json::Value, field: &str, value: Option<u64>) {
    let Some(obj) = doc.as_object_mut() else {
        return;
    };
    match value {
        Some(v) => {
            obj.insert(field.to_string(), serde_json::json!(v));
        }
        None => {
            obj.remove(field);
        }
    }
}

/// Fetch settings tools.
pub fn spawn_fetch_tools(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(client.get(format!("{base_url}/api/tools")).send(), || {
                    crate::i18n::t("tui-event-tools-fetch-failed")
                })?;
                Ok(AppEvent::SettingsToolsLoaded(parse_tools(&body)))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::SettingsToolsLoaded(Vec::new()));
        }
    });
}

/// Save a provider API key.
pub fn spawn_save_provider_key(
    backend: BackendRef,
    name: String,
    api_key: zeroize::Zeroizing<String>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon {
            base_url,
            api_key: daemon_api_key,
        } => {
            let client = make_daemon_client(daemon_api_key.as_deref());
            let outcome = daemon_response(
                client
                    .post(format!("{base_url}/api/providers/{name}/key"))
                    .json(&serde_json::json!({"key": api_key.as_str()}))
                    .send(),
                || crate::i18n::t_args("tui-event-provider-save-key-failed", &[("name", &name)]),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::ProviderKeySaved(name));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-provider-key-management-not-available-in-process",
            )));
        }
    });
}

/// Delete a provider API key.
pub fn spawn_delete_provider_key(backend: BackendRef, name: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .delete(format!("{base_url}/api/providers/{name}/key"))
                    .send(),
                || crate::i18n::t_args("tui-event-provider-delete-key-failed", &[("name", &name)]),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::ProviderKeyDeleted(name));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-provider-key-management-not-available-in-process",
            )));
        }
    });
}

/// Fetch the writable vault keys, whether each is in the vault, and where the
/// daemon resolves it from (#8164).
///
/// The response carries names, a boolean and a source; there is no read-back
/// endpoint, so nothing here can ever receive a stored value to leak.
///
/// Failures go through [`daemon_response`] like every sibling fetcher, because
/// the alternative is worse than a missing list: an empty `Vec` reaches
/// `draw_vault` as `tui-settings-vault-empty`, telling an operator whose role
/// the daemon just refused — or whose daemon is not running at all — that this
/// build has no writable vault keys. The dashboard half of #8164 reports the
/// `403` explicitly, and the two surfaces have to agree about the same
/// response.
pub fn spawn_fetch_vault_keys(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client.get(format!("{base_url}/api/vault/keys")).send(),
                || crate::i18n::t("tui-event-vault-list-failed"),
            );
            match outcome {
                Ok(resp) => {
                    let keys = resp
                        .json::<serde_json::Value>()
                        .ok()
                        .and_then(|body| {
                            body["keys"].as_array().map(|arr| {
                                arr.iter()
                                    .map(|entry| VaultKeyInfo {
                                        key: entry["key"].as_str().unwrap_or("").to_string(),
                                        set: entry["set"].as_bool().unwrap_or(false),
                                        source: VaultKeySource::from_wire(
                                            entry["source"].as_str().unwrap_or_default(),
                                        ),
                                    })
                                    .collect()
                            })
                        })
                        .unwrap_or_default();
                    let _ = tx.send(AppEvent::VaultKeysLoaded(keys));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-vault-not-available-in-process",
            )));
        }
    });
}

/// The `source` a vault write response reports, defaulting to `Unset` when the
/// body cannot be read.
///
/// A body that will not parse is not evidence of an environment override, and
/// claiming one would be its own wrong answer; the subsequent list refresh is
/// what corrects the pane either way.
fn response_source(resp: reqwest::blocking::Response) -> VaultKeySource {
    resp.json::<serde_json::Value>()
        .ok()
        .and_then(|body| body["source"].as_str().map(VaultKeySource::from_wire))
        .unwrap_or_default()
}

/// Percent-encode a vault key for use as a path segment.
///
/// #8164's design goal is that adding a name to the server-side `WRITABLE_KEYS`
/// allowlist surfaces it in both the dashboard and the TUI with no client
/// change. The namespace that allowlist guards already holds
/// `mcp-oauth:{server_url}:client_secret`-shaped names, so an entry containing
/// `/`, `:` or `%` would work from the dashboard — which goes through
/// `encodeURIComponent` — and silently address the wrong path, or miss the
/// route entirely, from here. `urlencoding::encode` renders `/` as `%2F`,
/// which is what keeps the two halves in agreement.
fn encode_path_segment(segment: &str) -> String {
    urlencoding::encode(segment).into_owned()
}

/// Store a secret under a writable vault key.
///
/// `value` is moved into the request body and dropped with the closure; it is
/// never logged, and the success event carries only the key name.
pub fn spawn_set_vault_key(
    backend: BackendRef,
    key: String,
    value: zeroize::Zeroizing<String>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .put(format!(
                        "{base_url}/api/vault/keys/{}",
                        encode_path_segment(&key)
                    ))
                    .json(&serde_json::json!({ "value": value.as_str() }))
                    .send(),
                || crate::i18n::t_args("tui-event-vault-save-failed", &[("key", &key)]),
            );
            match outcome {
                Ok(resp) => {
                    let _ = tx.send(AppEvent::VaultKeySaved(key, response_source(resp)));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-vault-not-available-in-process",
            )));
        }
    });
}

/// Clear a writable vault key.
pub fn spawn_delete_vault_key(backend: BackendRef, key: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .delete(format!(
                        "{base_url}/api/vault/keys/{}",
                        encode_path_segment(&key)
                    ))
                    .send(),
                || crate::i18n::t_args("tui-event-vault-delete-failed", &[("key", &key)]),
            );
            match outcome {
                Ok(resp) => {
                    let _ = tx.send(AppEvent::VaultKeyDeleted(key, response_source(resp)));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-vault-not-available-in-process",
            )));
        }
    });
}

/// Fetch the backup archives the daemon holds.
/// Load the config editor: the schema that says which sections and fields
/// exist, and the redacted config that says what they currently hold (#8165).
///
/// Both in one thread and one event, because a section list without values
/// (or values without the writable verdict) is not a state the screen can draw.
pub fn spawn_fetch_config_sections(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let schema = daemon_response(
                client.get(format!("{base_url}/api/config/schema")).send(),
                || crate::i18n::t("tui-event-config-schema-failed"),
            );
            // A body this parser cannot read is not an empty schema: swallowing it
            // renders "No configuration sections available. The daemon must be
            // running." — pointing the operator at the one thing that is not wrong,
            // since the daemon answered. Report what actually failed instead.
            let schema: serde_json::Value = match schema {
                Ok(resp) => match resp.json::<serde_json::Value>() {
                    Ok(body) => body,
                    Err(error) => {
                        let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                            "tui-event-config-schema-unreadable",
                            &[("error", &error.to_string())],
                        )));
                        return;
                    }
                },
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                    return;
                }
            };
            let values =
                daemon_response(client.get(format!("{base_url}/api/config")).send(), || {
                    crate::i18n::t("tui-event-config-failed")
                });
            let values: serde_json::Value = match values {
                Ok(resp) => match resp.json::<serde_json::Value>() {
                    Ok(body) => body,
                    Err(error) => {
                        let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                            "tui-event-config-unreadable",
                            &[("error", &error.to_string())],
                        )));
                        return;
                    }
                },
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                    return;
                }
            };
            let _ = tx.send(AppEvent::ConfigSectionsLoaded(parse_config_sections(
                &schema, &values,
            )));
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-config-need-daemon",
            )));
        }
    });
}

/// Write one config leaf through `POST /api/config/set`.
///
/// The path allowlist, the secret scrub and the on-disk merge all live behind
/// that endpoint, so this is the same write the dashboard performs — including
/// its refusals, which arrive here as the error text the daemon wrote.
pub fn spawn_set_config_value(
    backend: BackendRef,
    path: String,
    value: serde_json::Value,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .post(format!("{base_url}/api/config/set"))
                    .json(&serde_json::json!({"path": path, "value": value}))
                    .send(),
                || crate::i18n::t_args("tui-event-config-set-failed", &[("path", &path)]),
            );
            match outcome {
                Ok(resp) => {
                    // The endpoint answers 200 for three different outcomes, and the
                    // refetch below reads the live kernel config rather than the
                    // file — so on a failed reload the list comes back showing the
                    // *old* value under a "Saved" message, with the reason discarded.
                    // An unreadable body cannot be classified, and the write did
                    // return 2xx, so it is reported as a plain apply.
                    let body = resp
                        .json::<serde_json::Value>()
                        .unwrap_or(serde_json::Value::Null);
                    let outcome = match body["status"].as_str() {
                        Some("saved_reload_failed") => ConfigSaveOutcome::ReloadFailed(
                            body["reload_error"]
                                .as_str()
                                .unwrap_or_default()
                                .to_string(),
                        ),
                        Some("applied_partial") => ConfigSaveOutcome::RestartRequired,
                        _ if body["restart_required"].as_bool().unwrap_or(false) => {
                            ConfigSaveOutcome::RestartRequired
                        }
                        _ => ConfigSaveOutcome::Applied,
                    };
                    let _ = tx.send(AppEvent::ConfigValueSaved { path, outcome });
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-config-need-daemon",
            )));
        }
    });
}

pub fn spawn_fetch_backups(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome =
                daemon_response(client.get(format!("{base_url}/api/backups")).send(), || {
                    crate::i18n::t("tui-event-backups-list-failed")
                });
            match outcome {
                Ok(resp) => {
                    let body: serde_json::Value = resp.json().unwrap_or_default();
                    let _ = tx.send(AppEvent::BackupsLoaded(parse_backup_list(&body)));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-backups-need-daemon",
            )));
        }
    });
}

/// Fetch auxiliary LLM chains from `GET /api/config`.
pub fn spawn_fetch_auxiliary(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            // `send()` returning `Ok` says nothing about status: a 401 or 500 body
            // deserialises into `serde_json::Value` perfectly well, `llm.auxiliary`
            // is then absent, and the pane renders every task as "(not configured)"
            // — telling an operator with a rejected request that their chains are
            // empty. And a transport error used to send no event at all, stranding
            // the spinner `refresh_settings_auxiliary` had already armed. Both go
            // through `daemon_response` like every sibling helper (#8059 review).
            let outcome =
                daemon_response(client.get(format!("{base_url}/api/config")).send(), || {
                    crate::i18n::t("tui-event-aux-fetch-failed")
                });
            let resp = match outcome {
                Ok(resp) => resp,
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                    return;
                }
            };
            match resp.json::<serde_json::Value>() {
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(with_detail(
                        crate::i18n::t("tui-event-aux-fetch-failed"),
                        transport_detail(&e),
                    )));
                }
                Ok(body) => {
                    // Enumerate the task list from the kernel (#8059 review): the
                    // config document only carries configured tasks, so a list
                    // hand-maintained in event.rs would go stale when a new
                    // `AuxTask` variant lands. The schema's `x-aux-tasks` is
                    // compile-guarded by the `AuxTask::ALL` completeness test.
                    // A failed or malformed schema fetch used to fall through to an
                    // empty list in silence, leaving the operator looking at only the
                    // tasks they had already configured with nothing to say a task is
                    // missing rather than absent (same class of bug as #8144). Report
                    // it and still render what the config document does carry.
                    let known_tasks: Vec<String> = match client
                        .get(format!("{base_url}/api/config/schema"))
                        .send()
                        .and_then(|r| r.json::<serde_json::Value>())
                    {
                        Ok(schema) => match schema.get("x-aux-tasks").and_then(|v| v.as_array()) {
                            Some(a) => a
                                .iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect(),
                            None => {
                                let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                                    "tui-event-aux-tasks-schema-missing",
                                )));
                                Vec::new()
                            }
                        },
                        Err(e) => {
                            let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                                "tui-event-aux-tasks-fetch-failed",
                                &[("error", &e.to_string())],
                            )));
                            Vec::new()
                        }
                    };
                    let mut aux = std::collections::BTreeMap::new();
                    if let Some(obj) = body
                        .get("llm")
                        .and_then(|l| l.get("auxiliary"))
                        .and_then(|a| a.as_object())
                    {
                        for (task, chain) in obj {
                            if let Some(arr) = chain.as_array() {
                                let entries: Vec<String> = arr
                                    .iter()
                                    .filter_map(|v| v.as_str().map(String::from))
                                    .collect();
                                aux.insert(task.clone(), entries);
                            }
                        }
                    }
                    // Serve the kernel's task list: fill in every task the
                    // schema enumerates but the operator has not configured,
                    // so a new AuxTask variant appears without a code change
                    // here (#8059 review).
                    for task in known_tasks {
                        aux.entry(task).or_default();
                    }
                    let _ = tx.send(AppEvent::SettingsAuxiliaryLoaded(aux));
                }
            }
        }
        BackendRef::InProcess(kernel) => {
            let mut aux = std::collections::BTreeMap::new();
            let config = kernel.config_ref();
            for (task, chain) in &config.llm.auxiliary.tasks {
                aux.insert(task.as_str().to_string(), chain.clone());
            }
            // Same enumeration source as the daemon path
            // (schema `x-aux-tasks`): compile-guarded `AuxTask::ALL`.
            for task in librefang_types::config::AuxTask::ALL {
                aux.entry(task.as_str().to_string()).or_default();
            }
            let _ = tx.send(AppEvent::SettingsAuxiliaryLoaded(aux));
        }
    });
}

/// Save an auxiliary LLM chain via `POST /api/config/set`.
pub fn spawn_save_aux_chain(
    backend: BackendRef,
    task: String,
    chain: Vec<String>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon {
            ref base_url,
            ref api_key,
        } => {
            let client = make_daemon_client(api_key.as_deref());
            let body = serde_json::json!({
                "path": format!("llm.auxiliary.{task}"),
                "value": chain,
            });
            // `llm.auxiliary.<task>` has several legitimate rejections — 403 from
            // `is_writable_config_path`, 400 when the chain does not deserialise,
            // 409 on a corrupt config.toml, 423 under a managed config. Discarding
            // the result and refetching re-rendered the old chain, so a refused
            // save was indistinguishable from an edit that did not take
            // (#8059 review).
            let outcome = daemon_response(
                client
                    .post(format!("{base_url}/api/config/set"))
                    .json(&body)
                    .send(),
                || crate::i18n::t_args("tui-event-aux-save-failed", &[("task", &task)]),
            );
            match outcome {
                Ok(_) => {
                    spawn_fetch_auxiliary(
                        BackendRef::Daemon {
                            base_url: base_url.clone(),
                            api_key: api_key.clone(),
                        },
                        tx,
                    );
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            // Reporting, not blanking: sending an empty map here made
            // `SettingsAuxiliaryLoaded` rebuild `aux_tasks` from zero keys, so the
            // pane replaced nine populated rows with "No auxiliary tasks
            // configured." — a false statement about the operator's config, on top
            // of silently dropping the edit (#8059 review).
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-aux-save-not-available-in-process",
            )));
        }
    });
}

/// Read `GET /api/backups` into the rows the settings screen draws.
///
/// `created_at` and `components` are both `null` when the archive's
/// `manifest.json` could not be read, so the file's own `modified_at` is the
/// fallback timestamp and the component list stays empty — which the restore
/// form reads as "restore everything", matching the endpoint's own default.
fn parse_backup_list(body: &serde_json::Value) -> Vec<BackupInfo> {
    body["backups"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|b| BackupInfo {
                    filename: b["filename"].as_str().unwrap_or_default().to_string(),
                    size_bytes: b["size_bytes"].as_u64().unwrap_or(0),
                    created_at: b["created_at"]
                        .as_str()
                        .or_else(|| b["modified_at"].as_str())
                        .unwrap_or_default()
                        .to_string(),
                    components: b["components"]
                        .as_array()
                        .map(|c| {
                            c.iter()
                                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Create a new backup archive.
pub fn spawn_create_backup(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            // A backup walks the whole home directory, so it outlives the
            // default client timeout on any non-trivial install.
            let client =
                make_daemon_client_with_timeout(api_key.as_deref(), Duration::from_secs(300));
            let outcome =
                daemon_response(client.post(format!("{base_url}/api/backup")).send(), || {
                    crate::i18n::t("tui-event-backup-create-failed")
                });
            match outcome {
                Ok(resp) => {
                    let body: serde_json::Value = resp.json().unwrap_or_default();
                    let filename = body["filename"].as_str().unwrap_or_default().to_string();
                    let _ = tx.send(AppEvent::BackupCreated(filename));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-backups-need-daemon",
            )));
        }
    });
}

/// Delete one backup archive.
pub fn spawn_delete_backup(backend: BackendRef, filename: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .delete(format!("{base_url}/api/backups/{filename}"))
                    .send(),
                || {
                    crate::i18n::t_args(
                        "tui-event-backup-delete-failed",
                        &[("filename", &filename)],
                    )
                },
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::BackupDeleted(filename));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-backups-need-daemon",
            )));
        }
    });
}

/// Restore one backup archive.
///
/// `body` is built by `settings::restore_request_body`, which is what decides
/// whether `components` is present at all — the endpoint reads an absent field
/// as "everything" and rejects `[]`, so the shape must not be reassembled here.
pub fn spawn_restore_backup(
    backend: BackendRef,
    body: serde_json::Value,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || {
        let filename = body["filename"].as_str().unwrap_or_default().to_string();
        match backend {
            BackendRef::Daemon { base_url, api_key } => {
                // Restoring decompresses and writes the whole archive, so it
                // gets the same generous timeout the create side does.
                let client =
                    make_daemon_client_with_timeout(api_key.as_deref(), Duration::from_secs(300));
                // The daemon's own message carries why (an unknown component
                // name, a missing manifest), and `daemon_response` is what
                // reads it out of either error envelope.
                let outcome = daemon_response(
                    client
                        .post(format!("{base_url}/api/restore"))
                        .json(&body)
                        .send(),
                    || {
                        crate::i18n::t_args(
                            "tui-event-backup-restore-failed",
                            &[("filename", &filename)],
                        )
                    },
                );
                match outcome {
                    Ok(resp) => {
                        let payload: serde_json::Value = resp.json().unwrap_or_default();
                        let _ = tx.send(AppEvent::BackupRestored {
                            filename,
                            restored_files: payload["restored_files"].as_u64().unwrap_or(0),
                            errors: payload["errors"].as_array().map_or(0, |e| e.len()),
                        });
                    }
                    Err(message) => {
                        let _ = tx.send(AppEvent::FetchError(message));
                    }
                }
            }
            BackendRef::InProcess(_) => {
                let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                    "tui-event-backups-need-daemon",
                )));
            }
        }
    });
}

/// Test a provider connection.
pub fn spawn_test_provider(backend: BackendRef, name: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client =
                make_daemon_client_with_timeout(api_key.as_deref(), Duration::from_secs(15));
            let start = std::time::Instant::now();
            match client
                .post(format!("{base_url}/api/providers/{name}/test"))
                .send()
            {
                Ok(resp) => {
                    let latency = start.elapsed().as_millis() as u64;
                    let success = resp.status().is_success();
                    let body: serde_json::Value = resp.json().unwrap_or_default();
                    let message = body["message"]
                        .as_str()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| {
                            if success {
                                crate::i18n::t("tui-event-provider-connection-ok")
                            } else {
                                crate::i18n::t("tui-event-provider-test-failed")
                            }
                        });
                    let _ = tx.send(AppEvent::ProviderTestResult(TestResult {
                        provider: name,
                        success,
                        latency_ms: latency,
                        message,
                    }));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::ProviderTestResult(TestResult {
                        provider: name,
                        success: false,
                        latency_ms: 0,
                        message: format!("{e}"),
                    }));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::ProviderTestResult(TestResult {
                provider: name,
                success: false,
                latency_ms: 0,
                message: crate::i18n::t("tui-event-provider-test-not-available-in-process"),
            }));
        }
    });
}

/// Fetch user groups (#7745).
///
/// `GET /api/groups` is admitted for every authenticated role by the middleware's generic GET rule, not gated at Admin, so a Viewer-scoped TUI sees the same roster any other role does.
/// The write verbs are Owner-only and this screen does not offer them, so no role hits a wall of permission errors here.
pub fn spawn_fetch_groups(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(client.get(format!("{base_url}/api/groups")).send(), || {
                    crate::i18n::t("tui-event-groups-fetch-failed")
                })?;
                let groups: Vec<GroupInfo> = body
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|g| GroupInfo {
                                name: g["name"].as_str().unwrap_or("").to_string(),
                                description: g["description"].as_str().unwrap_or("").to_string(),
                                member_count: g["member_count"].as_u64().unwrap_or(0),
                                roles: g["roles"]
                                    .as_array()
                                    .map(|r| {
                                        r.iter()
                                            .filter_map(|v| v.as_str())
                                            .collect::<Vec<_>>()
                                            .join(",")
                                    })
                                    .unwrap_or_default(),
                                has_unregistered_members: g["unknown_members"]
                                    .as_array()
                                    .map(|u| !u.is_empty())
                                    .unwrap_or(false),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(AppEvent::GroupsLoaded(groups))
            });
        }
        // Groups live in `config.toml`, which the in-process backend has no
        // HTTP surface for; the daemon path is the only one that can answer.
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::GroupsLoaded(Vec::new()));
        }
    });
}

/// Fetch peers.
pub fn spawn_fetch_peers(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(client.get(format!("{base_url}/api/peers")).send(), || {
                    crate::i18n::t("tui-event-peers-fetch-failed")
                })?;
                Ok(AppEvent::PeersLoaded(parse_peers(&body)))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::PeersLoaded(Vec::new()));
        }
    });
}

/// Fetch log entries (uses audit endpoint, polled frequently).
pub fn spawn_fetch_logs(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(
                    client
                        .get(format!("{base_url}/api/audit/recent?n=200"))
                        .send(),
                    || crate::i18n::t("tui-event-logs-fetch-failed"),
                )?;
                Ok(AppEvent::LogsLoaded(parse_log_entries(&body)))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::LogsLoaded(Vec::new()));
        }
    });
}

// ── Goals events ────────────────────────────────────────────────────────────

/// Fetch the goals list.
pub fn spawn_fetch_goals(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(client.get(format!("{base_url}/api/goals")).send(), || {
                    crate::i18n::t("tui-event-goals-fetch-failed")
                })?;
                // `GET /api/goals` answers with a `PaginatedResponse`
                // (`{"items": [...]}`); the bare-array fallback keeps an
                // older daemon working.
                let goals: Vec<GoalInfo> = body
                    .get("items")
                    .and_then(|v| v.as_array())
                    .or_else(|| body.as_array())
                    .map(|arr| arr.iter().map(goal_from_json).collect())
                    .unwrap_or_default();
                Ok(AppEvent::GoalsLoaded(goals))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::GoalsLoaded(Vec::new()));
        }
    });
}

/// Read one goal document into a [`GoalInfo`].
///
/// Run state is deliberately absent: the stored document never carries it, so
/// it is fetched per goal by [`spawn_fetch_goal_run`] when the detail pane opens.
fn goal_from_json(g: &serde_json::Value) -> GoalInfo {
    GoalInfo {
        id: g["id"].as_str().unwrap_or_default().to_string(),
        title: g["title"].as_str().unwrap_or_default().to_string(),
        description: g["description"].as_str().unwrap_or_default().to_string(),
        status: g["status"].as_str().unwrap_or_default().to_string(),
        progress: g["progress"].as_u64().unwrap_or(0).min(100) as u8,
        agent_id: g["agent_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        // Absent on every goal written before loop engineering existed, which
        // is the same thing as opted out.
        loop_engineering: g["loop_engineering"].as_bool().unwrap_or(false),
        verify_agent_id: g["verify_agent_id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        evaluator_model: g["evaluator_model"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        tick_interval_secs: g["tick_interval_secs"].as_u64(),
        run_phase: None,
        run_iteration: None,
        run_max_iterations: None,
        run_verify_max_retries: None,
    }
}

/// Fetch the live run state for a single goal.
///
/// Every exit path sends an event. The start/stop toggle keys off the live
/// phase rather than the goal document's `status`, so a silent return leaves
/// the toggle acting on a stale or absent phase and the operator cannot tell
/// a finished run from a failed fetch (#8141).
pub fn spawn_fetch_goal_run(backend: BackendRef, goal_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || {
        let fail = |tx: &mpsc::Sender<AppEvent>, goal_id: String, failure: FetchFailure| {
            let _ = tx.send(AppEvent::GoalRunFailed { goal_id, failure });
        };

        let BackendRef::Daemon { base_url, api_key } = backend else {
            fail(&tx, goal_id, FetchFailure::RequiresDaemon);
            return;
        };
        let client = make_daemon_client(api_key.as_deref());
        let resp = match client
            .get(format!("{base_url}/api/goals/{goal_id}/run"))
            .send()
        {
            Ok(r) => r,
            Err(e) => {
                fail(&tx, goal_id, FetchFailure::Error(e.to_string()));
                return;
            }
        };
        let status = resp.status();
        if !status.is_success() {
            fail(&tx, goal_id, FetchFailure::Error(status.to_string()));
            return;
        }
        let body = match resp.json::<serde_json::Value>() {
            Ok(b) => b,
            Err(e) => {
                fail(&tx, goal_id, FetchFailure::Error(e.to_string()));
                return;
            }
        };
        // A goal that never ran answers `{"running": false}` with no `run`
        // object, which correctly leaves every field `None`. That is a
        // successful read of "no run", not a failure — hence `GoalRunLoaded`.
        let run = &body["run"];
        let _ = tx.send(AppEvent::GoalRunLoaded {
            goal_id,
            phase: run["phase"].as_str().map(str::to_string),
            iteration: run["iteration"].as_u64().map(|v| v as u32),
            max_iterations: run["max_iterations"].as_u64().map(|v| v as u32),
            verify_max_retries: run["verify_max_retries"].as_u64().map(|v| v as u32),
        });
    });
}

/// Create a goal.
#[allow(clippy::too_many_arguments)]
pub fn spawn_create_goal(
    backend: BackendRef,
    title: String,
    description: String,
    agent_id: String,
    loop_engineering: bool,
    verify_agent_id: String,
    evaluator_model: String,
    tick_interval_secs: Option<u64>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let mut body = serde_json::json!({
                "title": title,
                "description": description,
                "agent_id": agent_id,
                "loop_engineering": loop_engineering,
            });
            // Omitted rather than sent blank: the daemon rejects a
            // `verify_agent_id` that is not a UUID outright, so an empty
            // string would turn "no verifier" into a 400.
            if !verify_agent_id.is_empty() {
                body["verify_agent_id"] = serde_json::Value::String(verify_agent_id);
            }
            if !evaluator_model.is_empty() {
                body["evaluator_model"] = serde_json::Value::String(evaluator_model);
            }
            // Omitted rather than sent as null: the goal document only carries
            // the field when it overrides the default cadence.
            if let Some(secs) = tick_interval_secs {
                body["tick_interval_secs"] = serde_json::json!(secs);
            }
            match client
                .post(format!("{base_url}/api/goals"))
                .json(&body)
                .send()
            {
                Ok(resp) if resp.status().is_success() => {
                    let resp_body: serde_json::Value = resp.json().unwrap_or_default();
                    let id = resp_body["id"].as_str().unwrap_or_default().to_string();
                    let _ = tx.send(AppEvent::GoalCreated(id));
                }
                Ok(resp) => {
                    let _ = tx.send(AppEvent::FetchError(api_error_text(
                        resp,
                        "tui-goal-create-failed",
                    )));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-goal-create-error",
                        &[("error", &e.to_string())],
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-goal-inproc-unavailable",
            )));
        }
    });
}

/// Delete a goal.
pub fn spawn_delete_goal(backend: BackendRef, goal_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            match client
                .delete(format!("{base_url}/api/goals/{goal_id}"))
                .send()
            {
                Ok(resp) if resp.status().is_success() => {
                    let _ = tx.send(AppEvent::GoalDeleted(goal_id));
                }
                Ok(resp) => {
                    let _ = tx.send(AppEvent::FetchError(api_error_text(
                        resp,
                        "tui-goal-delete-failed",
                    )));
                }
                Err(_) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                        "tui-goal-delete-failed",
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-goal-inproc-unavailable",
            )));
        }
    });
}

/// Start a goal run.
pub fn spawn_start_goal_run(
    backend: BackendRef,
    goal_id: String,
    verify_max_retries: Option<u32>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let request = client.post(format!("{base_url}/api/goals/{goal_id}/start"));
            // The body is optional on this route, and the run's verification
            // configuration otherwise comes from the goal document, so a start
            // with no budget to state stays a bodyless POST.
            let request = match verify_max_retries {
                Some(rounds) => request.json(&serde_json::json!({ "verify_max_retries": rounds })),
                None => request,
            };
            match request.send() {
                Ok(resp) if resp.status().is_success() => {
                    let _ = tx.send(AppEvent::GoalRunStarted(goal_id));
                }
                Ok(resp) => {
                    // The daemon's own message is the useful one here — it
                    // names the cause, e.g. an unassigned or unparsable agent.
                    let _ = tx.send(AppEvent::FetchError(api_error_text(
                        resp,
                        "tui-goal-start-failed",
                    )));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-goal-start-error",
                        &[("error", &e.to_string())],
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-goal-inproc-unavailable",
            )));
        }
    });
}

/// Stop a goal run.
pub fn spawn_stop_goal_run(backend: BackendRef, goal_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            match client
                .post(format!("{base_url}/api/goals/{goal_id}/stop"))
                .send()
            {
                Ok(resp) if resp.status().is_success() => {
                    let _ = tx.send(AppEvent::GoalRunStopped(goal_id));
                }
                Ok(resp) => {
                    let _ = tx.send(AppEvent::FetchError(api_error_text(
                        resp,
                        "tui-goal-stop-failed",
                    )));
                }
                Err(_) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t("tui-goal-stop-failed")));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-goal-inproc-unavailable",
            )));
        }
    });
}

/// Pause a running goal, checkpointing its iteration count and progress.
///
/// `POST /api/goals/{id}/pause`. The daemon signals the loop rather than
/// aborting it, so success here means "the pause was accepted", not "the loop
/// has already stopped" — the phase the detail pane shows afterwards comes from
/// the refresh, not from this response.
pub fn spawn_pause_goal_run(backend: BackendRef, goal_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            match client
                .post(format!("{base_url}/api/goals/{goal_id}/pause"))
                .send()
            {
                Ok(resp) if resp.status().is_success() => {
                    let _ = tx.send(AppEvent::GoalRunPaused(goal_id));
                }
                Ok(resp) => {
                    let _ = tx.send(AppEvent::FetchError(api_error_text(
                        resp,
                        "tui-goal-pause-failed",
                    )));
                }
                Err(_) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                        "tui-goal-pause-failed",
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-goal-inproc-unavailable",
            )));
        }
    });
}

/// Resume a paused goal from its checkpoint.
///
/// `POST /api/goals/{id}/resume` with no body, which is the daemon's "keep the
/// cap the paused run was already under" path. Re-budgeting a resumed run is a
/// deliberate act and belongs to a surface that can ask for the number, not to
/// a single keypress.
pub fn spawn_resume_goal_run(backend: BackendRef, goal_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            match client
                .post(format!("{base_url}/api/goals/{goal_id}/resume"))
                .send()
            {
                Ok(resp) if resp.status().is_success() => {
                    let _ = tx.send(AppEvent::GoalRunResumed(goal_id));
                }
                Ok(resp) => {
                    let _ = tx.send(AppEvent::FetchError(api_error_text(
                        resp,
                        "tui-goal-resume-failed",
                    )));
                }
                Err(_) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                        "tui-goal-resume-failed",
                    )));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-goal-inproc-unavailable",
            )));
        }
    });
}

/// The `error` field of a failed daemon response, or the given fallback message.
fn api_error_text(resp: reqwest::blocking::Response, fallback_key: &str) -> String {
    let body: serde_json::Value = resp.json().unwrap_or_default();
    body["error"]
        .as_str()
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| crate::i18n::t(fallback_key))
}

// ── Hands events ────────────────────────────────────────────────────────────

/// Fetch hand definitions (marketplace).
pub fn spawn_fetch_hands(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(client.get(format!("{base_url}/api/hands")).send(), || {
                    crate::i18n::t("tui-event-hands-fetch-failed")
                })?;
                Ok(AppEvent::HandsLoaded(parse_hands(&body)))
            });
        }
        BackendRef::InProcess(kernel) => {
            let defs = kernel.hand_registry_ref().list_definitions();
            let hands: Vec<HandInfo> = defs
                .iter()
                .map(|d| {
                    let reqs_met = kernel
                        .hand_registry_ref()
                        .check_requirements(&d.id)
                        .map(|r| r.iter().all(|(_, ok)| *ok))
                        .unwrap_or(false);
                    HandInfo {
                        id: d.id.clone(),
                        name: d.name.clone(),
                        description: d.description.clone(),
                        category: d.category.to_string(),
                        icon: d.icon.clone(),
                        requirements_met: reqs_met,
                    }
                })
                .collect();
            let _ = tx.send(AppEvent::HandsLoaded(hands));
        }
    });
}

/// Fetch active hand instances.
pub fn spawn_fetch_active_hands(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/hands/active")).send(),
                    || crate::i18n::t("tui-event-active-hands-fetch-failed"),
                )?;
                let instances: Vec<HandInstanceInfo> = body["instances"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|i| HandInstanceInfo {
                                instance_id: i["instance_id"].as_str().unwrap_or("").to_string(),
                                hand_id: i["hand_id"].as_str().unwrap_or("").to_string(),
                                status: i["status"].as_str().unwrap_or("").to_string(),
                                agent_name: i["agent_name"].as_str().unwrap_or("").to_string(),
                                agent_id: i["agent_id"].as_str().unwrap_or("").to_string(),
                                activated_at: i["activated_at"].as_str().unwrap_or("").to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(AppEvent::ActiveHandsLoaded(instances))
            });
        }
        BackendRef::InProcess(kernel) => {
            let instances: Vec<HandInstanceInfo> = kernel
                .hand_registry_ref()
                .list_instances()
                .iter()
                .map(|i| HandInstanceInfo {
                    instance_id: i.instance_id.to_string(),
                    hand_id: i.hand_id.clone(),
                    status: i.status.to_string(),
                    agent_name: i.agent_name().to_string(),
                    agent_id: i.agent_id().map(|a| a.to_string()).unwrap_or_default(),
                    activated_at: i.activated_at.to_rfc3339(),
                })
                .collect();
            let _ = tx.send(AppEvent::ActiveHandsLoaded(instances));
        }
    });
}

/// Activate a hand.
pub fn spawn_activate_hand(backend: BackendRef, hand_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .post(format!("{base_url}/api/hands/{hand_id}/activate"))
                    .json(&serde_json::json!({}))
                    .send(),
                || crate::i18n::t("tui-event-hand-activation-failed"),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::HandActivated(hand_id));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(kernel) => {
            match kernel.activate_hand(&hand_id, std::collections::HashMap::new()) {
                Ok(_) => {
                    let _ = tx.send(AppEvent::HandActivated(hand_id));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-hand-activation-failed-error",
                        &[("error", &e.to_string())],
                    )));
                }
            }
        }
    });
}

/// Deactivate a hand instance.
pub fn spawn_deactivate_hand(backend: BackendRef, instance_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .delete(format!("{base_url}/api/hands/instances/{instance_id}"))
                    .send(),
                || {
                    crate::i18n::t_args(
                        "tui-event-hand-deactivate-failed",
                        &[("instance_id", &instance_id)],
                    )
                },
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::HandDeactivated(instance_id));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(kernel) => match uuid::Uuid::parse_str(&instance_id) {
            Ok(uuid) => match kernel.deactivate_hand(uuid) {
                Ok(()) => {
                    let _ = tx.send(AppEvent::HandDeactivated(instance_id));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-hand-deactivate-failed-error",
                        &[("error", &e.to_string())],
                    )));
                }
            },
            Err(e) => {
                let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                    "tui-event-hand-invalid-instance-id",
                    &[("error", &e.to_string())],
                )));
            }
        },
    });
}

/// Pause a hand instance.
pub fn spawn_pause_hand(backend: BackendRef, instance_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .post(format!(
                        "{base_url}/api/hands/instances/{instance_id}/pause"
                    ))
                    .send(),
                || {
                    crate::i18n::t_args(
                        "tui-event-hand-pause-failed",
                        &[("instance_id", &instance_id)],
                    )
                },
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::HandPaused(instance_id));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(kernel) => match uuid::Uuid::parse_str(&instance_id) {
            Ok(uuid) => match kernel.pause_hand(uuid) {
                Ok(()) => {
                    let _ = tx.send(AppEvent::HandPaused(instance_id));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-hand-pause-failed-error",
                        &[("error", &e.to_string())],
                    )));
                }
            },
            Err(e) => {
                let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                    "tui-event-hand-invalid-instance-id",
                    &[("error", &e.to_string())],
                )));
            }
        },
    });
}

/// Resume a hand instance.
pub fn spawn_resume_hand(backend: BackendRef, instance_id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .post(format!(
                        "{base_url}/api/hands/instances/{instance_id}/resume"
                    ))
                    .send(),
                || {
                    crate::i18n::t_args(
                        "tui-event-hand-resume-failed",
                        &[("instance_id", &instance_id)],
                    )
                },
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::HandResumed(instance_id));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(kernel) => match uuid::Uuid::parse_str(&instance_id) {
            Ok(uuid) => match kernel.resume_hand(uuid) {
                Ok(()) => {
                    let _ = tx.send(AppEvent::HandResumed(instance_id));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                        "tui-event-hand-resume-failed-error",
                        &[("error", &e.to_string())],
                    )));
                }
            },
            Err(e) => {
                let _ = tx.send(AppEvent::FetchError(crate::i18n::t_args(
                    "tui-event-hand-invalid-instance-id",
                    &[("error", &e.to_string())],
                )));
            }
        },
    });
}

// ── Extension spawn functions ───────────────────────────────────────────────

/// Fetch all extensions (available + installed).
pub fn spawn_fetch_extensions(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/mcp/catalog")).send(),
                    || crate::i18n::t("tui-event-extensions-fetch-failed"),
                )?;
                let extensions: Vec<ExtensionInfo> = body["entries"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|e| {
                                let id = e["id"].as_str().unwrap_or("").to_string();
                                let installed = e["installed"].as_bool().unwrap_or(false);
                                ExtensionInfo {
                                    id: id.clone(),
                                    name: e["name"].as_str().unwrap_or("").to_string(),
                                    description: e["description"]
                                        .as_str()
                                        .unwrap_or("")
                                        .to_string(),
                                    icon: e["icon"].as_str().unwrap_or("").to_string(),
                                    category: e["category"].as_str().unwrap_or("").to_string(),
                                    installed,
                                    status: if installed {
                                        "installed".to_string()
                                    } else {
                                        "available".to_string()
                                    },
                                    tags: e["tags"]
                                        .as_array()
                                        .map(|t| {
                                            t.iter()
                                                .filter_map(|v| v.as_str().map(String::from))
                                                .collect()
                                        })
                                        .unwrap_or_default(),
                                    has_oauth: e["has_oauth"].as_bool().unwrap_or(false),
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(AppEvent::ExtensionsLoaded(extensions))
            });
        }
        BackendRef::InProcess(kernel) => {
            let installed_ids: std::collections::HashSet<String> = kernel
                .config_ref()
                .mcp_servers
                .iter()
                .filter_map(|s| s.template_id.clone())
                .collect();
            let catalog = kernel.mcp_catalog_load();
            let extensions: Vec<ExtensionInfo> = catalog
                .list()
                .iter()
                .map(|t| {
                    let installed = installed_ids.contains(&t.id);
                    ExtensionInfo {
                        id: t.id.clone(),
                        name: t.name.clone(),
                        description: t.description.clone(),
                        icon: t.icon.clone(),
                        category: t.category.to_string(),
                        installed,
                        status: if installed {
                            "installed".to_string()
                        } else {
                            "available".to_string()
                        },
                        tags: t.tags.clone(),
                        has_oauth: t.oauth.is_some(),
                    }
                })
                .collect();
            let _ = tx.send(AppEvent::ExtensionsLoaded(extensions));
        }
    });
}

/// Fetch extension health data.
pub fn spawn_fetch_extension_health(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/mcp/health")).send(),
                    || crate::i18n::t("tui-event-extension-health-fetch-failed"),
                )?;
                let entries: Vec<ExtensionHealthInfo> = body["health"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|h| ExtensionHealthInfo {
                                id: h["id"].as_str().unwrap_or("").to_string(),
                                status: h["status"].as_str().unwrap_or("").to_string(),
                                tool_count: h["tool_count"].as_u64().unwrap_or(0) as usize,
                                last_ok: h["last_ok"].as_str().unwrap_or("").to_string(),
                                last_error: h["last_error"].as_str().unwrap_or("").to_string(),
                                consecutive_failures: h["consecutive_failures"]
                                    .as_u64()
                                    .unwrap_or(0)
                                    as u32,
                                reconnecting: h["reconnecting"].as_bool().unwrap_or(false),
                                connected_since: h["connected_since"]
                                    .as_str()
                                    .unwrap_or("")
                                    .to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(AppEvent::ExtensionHealthLoaded(entries))
            });
        }
        BackendRef::InProcess(kernel) => {
            let health = kernel.health().all_health();
            let entries: Vec<ExtensionHealthInfo> = health
                .iter()
                .map(|h| ExtensionHealthInfo {
                    id: h.id.clone(),
                    status: h.status.to_string(),
                    tool_count: h.tool_count,
                    last_ok: h.last_ok.map(|t| t.to_rfc3339()).unwrap_or_default(),
                    last_error: h.last_error.clone().unwrap_or_default(),
                    consecutive_failures: h.consecutive_failures,
                    reconnecting: h.reconnecting,
                    connected_since: h
                        .connected_since
                        .map(|t| t.to_rfc3339())
                        .unwrap_or_default(),
                })
                .collect();
            let _ = tx.send(AppEvent::ExtensionHealthLoaded(entries));
        }
    });
}

/// Install an extension.
pub fn spawn_install_extension(backend: BackendRef, id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .post(format!("{base_url}/api/mcp/servers"))
                    .json(&serde_json::json!({"template_id": id}))
                    .send(),
                || crate::i18n::t_args("tui-event-extension-install-failed", &[("id", &id)]),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::ExtensionInstalled(id));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-extension-install-not-supported",
            )));
        }
    });
}

/// Remove an extension.
///
/// Routes through `/api/extensions/uninstall` rather than
/// `DELETE /api/mcp/servers/{name}` because the UI list carries the
/// catalog `entry.id` (template_id), and that can diverge from the
/// configured server name (user renamed it, or the catalog entry id
/// doesn't match the final server name). The extensions endpoint
/// resolves either form; the MCP endpoint only accepts the exact name.
pub fn spawn_remove_extension(backend: BackendRef, id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .post(format!("{base_url}/api/extensions/uninstall"))
                    .json(&serde_json::json!({ "name": id }))
                    .send(),
                || crate::i18n::t_args("tui-event-extension-remove-failed", &[("id", &id)]),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::ExtensionRemoved(id));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-extension-remove-not-supported",
            )));
        }
    });
}

/// Reconnect an extension's MCP server.
pub fn spawn_reconnect_extension(backend: BackendRef, id: String, tx: mpsc::Sender<AppEvent>) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let outcome = daemon_response(
                client
                    .post(format!("{base_url}/api/mcp/servers/{id}/reconnect"))
                    .send(),
                || crate::i18n::t_args("tui-event-extension-reconnect-failed", &[("id", &id)]),
            );
            match outcome {
                Ok(resp) => {
                    let tool_count = resp
                        .json::<serde_json::Value>()
                        .ok()
                        .and_then(|b| b["tool_count"].as_u64())
                        .unwrap_or(0) as usize;
                    let _ = tx.send(AppEvent::ExtensionReconnected(id, tool_count));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::FetchError(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::FetchError(crate::i18n::t(
                "tui-event-extension-reconnect-not-supported",
            )));
        }
    });
}

/// Fetch comms topology + events.
pub fn spawn_fetch_comms(backend: BackendRef, tx: mpsc::Sender<AppEvent>) {
    use super::screens::comms::{CommsEdge, CommsEventItem, CommsNode};

    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            // Fetch topology
            send_fetched(&tx, || {
                let body = fetch_json(
                    client.get(format!("{base_url}/api/comms/topology")).send(),
                    || crate::i18n::t("tui-event-comms-topology-fetch-failed"),
                )?;
                let nodes: Vec<CommsNode> = body["nodes"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|n| CommsNode {
                                id: n["id"].as_str().unwrap_or("").to_string(),
                                name: n["name"].as_str().unwrap_or("").to_string(),
                                state: n["state"].as_str().unwrap_or("").to_string(),
                                model: n["model"].as_str().unwrap_or("").to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let edges: Vec<CommsEdge> = body["edges"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|e| CommsEdge {
                                from: e["from"].as_str().unwrap_or("").to_string(),
                                to: e["to"].as_str().unwrap_or("").to_string(),
                                kind: e["kind"].as_str().unwrap_or("").to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(AppEvent::CommsTopologyLoaded { nodes, edges })
            });
            // Fetch events
            send_fetched(&tx, || {
                let body = fetch_json(
                    client
                        .get(format!("{base_url}/api/comms/events?limit=100"))
                        .send(),
                    || crate::i18n::t("tui-event-comms-events-fetch-failed"),
                )?;
                let events: Vec<CommsEventItem> = body
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|e| CommsEventItem {
                                id: e["id"].as_str().unwrap_or("").to_string(),
                                timestamp: e["timestamp"].as_str().unwrap_or("").to_string(),
                                kind: e["kind"].as_str().unwrap_or("").to_string(),
                                source_name: e["source_name"].as_str().unwrap_or("").to_string(),
                                target_name: e["target_name"].as_str().unwrap_or("").to_string(),
                                detail: e["detail"].as_str().unwrap_or("").to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(AppEvent::CommsEventsLoaded(events))
            });
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::CommsTopologyLoaded {
                nodes: Vec::new(),
                edges: Vec::new(),
            });
            let _ = tx.send(AppEvent::CommsEventsLoaded(Vec::new()));
        }
    });
}

/// Send a message between agents via comms endpoint.
pub fn spawn_comms_send(
    backend: BackendRef,
    from: String,
    to: String,
    msg: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let body = serde_json::json!({
                "from_agent_id": from,
                "to_agent_id": to,
                "message": msg,
            });
            let outcome = daemon_response(
                client
                    .post(format!("{base_url}/api/comms/send"))
                    .json(&body)
                    .send(),
                || crate::i18n::t("tui-event-comms-send-failed"),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::CommsSendResult(crate::i18n::t(
                        "tui-event-comms-message-sent",
                    )));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::CommsSendResult(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::CommsSendResult(crate::i18n::t(
                "tui-event-comms-send-not-supported-in-process",
            )));
        }
    });
}

/// Post a task via comms endpoint.
pub fn spawn_comms_task(
    backend: BackendRef,
    title: String,
    desc: String,
    assign: String,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || match backend {
        BackendRef::Daemon { base_url, api_key } => {
            let client = make_daemon_client(api_key.as_deref());
            let mut body = serde_json::json!({
                "title": title,
                "description": desc,
            });
            if !assign.is_empty() {
                body["assigned_to"] = serde_json::Value::String(assign);
            }
            let outcome = daemon_response(
                client
                    .post(format!("{base_url}/api/comms/task"))
                    .json(&body)
                    .send(),
                || crate::i18n::t("tui-event-comms-post-failed"),
            );
            match outcome {
                Ok(_) => {
                    let _ = tx.send(AppEvent::CommsTaskResult(crate::i18n::t(
                        "tui-event-comms-task-posted",
                    )));
                }
                Err(message) => {
                    let _ = tx.send(AppEvent::CommsTaskResult(message));
                }
            }
        }
        BackendRef::InProcess(_) => {
            let _ = tx.send(AppEvent::CommsTaskResult(crate::i18n::t(
                "tui-event-comms-post-not-supported-in-process",
            )));
        }
    });
}

/// Fetch the model label for a daemon agent (used when entering chat).
/// Sends `ChatModelLabelLoaded` so the event loop can update `chat.model_label`
/// without blocking the render/input thread.
pub fn spawn_fetch_agent_model_label(
    base_url: String,
    agent_id: String,
    api_key: Option<String>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || {
        let client = make_daemon_client(api_key.as_deref());
        send_fetched(&tx, || {
            let body = fetch_json(
                client
                    .get(format!("{base_url}/api/agents/{agent_id}"))
                    .send(),
                || {
                    crate::i18n::t_args(
                        "tui-event-agent-model-label-fetch-failed",
                        &[("agent_id", &agent_id)],
                    )
                },
            )?;
            let label = crate::api_json::agent_model_label(&body);
            Ok(AppEvent::ChatModelLabelLoaded { agent_id, label })
        });
    });
}

/// Fetch the model list from the daemon for the chat model picker.
/// Sends `ChatModelsForPicker` so the event loop can open the picker
/// without blocking the render/input thread.
pub fn spawn_fetch_models_for_picker(
    base_url: String,
    api_key: Option<String>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || {
        let client = make_daemon_client(api_key.as_deref());
        send_fetched(&tx, || {
            let body = fetch_json(client.get(format!("{base_url}/api/models")).send(), || {
                crate::i18n::t("tui-event-models-load-failed")
            })?;
            let models: Vec<super::screens::chat::ModelEntry> = body["models"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter(|m| m["available"].as_bool().unwrap_or(false))
                        .map(|m| super::screens::chat::ModelEntry {
                            id: m["id"].as_str().unwrap_or("").to_string(),
                            display_name: m["display_name"].as_str().unwrap_or("").to_string(),
                            provider: m["provider"].as_str().unwrap_or("").to_string(),
                            tier: m["tier"].as_str().unwrap_or("Balanced").to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(AppEvent::ChatModelsForPicker(models))
        });
    });
}

/// Fetch the agent list from the daemon for the /agents chat command.
/// Sends `ChatAgentListLoaded` so the event loop can push the reply
/// without blocking the render/input thread.
pub fn spawn_fetch_agents_for_chat(
    base_url: String,
    api_key: Option<String>,
    tx: mpsc::Sender<AppEvent>,
) {
    std::thread::spawn(move || {
        let client = make_daemon_client(api_key.as_deref());
        send_fetched(&tx, || {
            let body = fetch_json(client.get(format!("{base_url}/api/agents")).send(), || {
                crate::i18n::t("tui-event-agents-fetch-failed")
            })?;
            let arr = if let Some(arr) = body.as_array() {
                arr.clone()
            } else if let Some(items) = body.get("items").and_then(|v| v.as_array()) {
                items.clone()
            } else {
                Vec::new()
            };
            let lines: Vec<String> = arr
                .iter()
                .map(|a| {
                    format!(
                        "{} [{}] {}",
                        a["name"].as_str().unwrap_or("?"),
                        a["state"].as_str().unwrap_or("?"),
                        a["model_name"].as_str().unwrap_or("?"),
                    )
                })
                .collect();
            Ok(AppEvent::ChatAgentListLoaded(lines))
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    // ── manifest history fetch: body and store mapping ────────────────────

    /// A 200 without a `versions` array is a malformed answer and must surface as a failure, not as an agent with no history.
    #[test]
    fn a_history_body_without_versions_is_an_error() {
        assert_eq!(
            manifest_versions_from_body(&serde_json::json!({})),
            Err(crate::i18n::t("tui-event-manifest-history-fetch-failed"))
        );
        assert!(manifest_versions_from_body(&serde_json::json!({ "versions": null })).is_err());
    }

    #[test]
    fn an_empty_versions_array_is_an_empty_history() {
        assert_eq!(
            manifest_versions_from_body(&serde_json::json!({ "versions": [] })),
            Ok(Vec::new())
        );
    }

    #[test]
    fn a_populated_history_body_keeps_order_and_fields() {
        let body = serde_json::json!({
            "versions": [
                { "id": 2, "timestamp": "2026-09-07 10:00:00", "change_source": "restore", "manifest_toml": "name = \"b\"" },
                { "id": 1, "timestamp": "2026-09-06 09:00:00", "change_source": "api", "manifest_toml": "name = \"a\"" },
            ]
        });
        assert_eq!(
            manifest_versions_from_body(&body),
            Ok(vec![
                ManifestVersion {
                    timestamp: "2026-09-07 10:00:00".to_string(),
                    change_source: "restore".to_string(),
                    manifest_toml: "name = \"b\"".to_string(),
                },
                ManifestVersion {
                    timestamp: "2026-09-06 09:00:00".to_string(),
                    change_source: "api".to_string(),
                    manifest_toml: "name = \"a\"".to_string(),
                },
            ])
        );
    }

    /// The in-process backend reads the same substrate the kernel writes, newest first, scoped to the agent asked for.
    #[test]
    fn the_in_process_history_read_returns_the_agents_rows_newest_first() {
        let substrate = librefang_memory::MemorySubstrate::open_in_memory(0.1).unwrap();
        let store = librefang_memory::ManifestVersionStore::new(substrate.pool());
        store
            .record_version("agent_a", "a", "name = \"a\"\nversion = 1", "api")
            .unwrap();
        store
            .record_version("agent_a", "a", "name = \"a\"\nversion = 2", "restore")
            .unwrap();
        store
            .record_version("agent_b", "b", "name = \"b\"", "api")
            .unwrap();

        let versions = manifest_versions_from_store(&store, "agent_a", 200).unwrap();

        assert_eq!(
            versions
                .iter()
                .map(|v| (v.change_source.as_str(), v.manifest_toml.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("restore", "name = \"a\"\nversion = 2"),
                ("api", "name = \"a\"\nversion = 1"),
            ]
        );
        assert!(manifest_versions_from_store(&store, "agent_unknown", 200)
            .unwrap()
            .is_empty());
    }

    // ── the memory-config PATCH reports its outcome in the body ───────────

    /// The clean case, and the only one that may clear the unsaved marker.
    #[test]
    fn an_applied_memory_config_patch_is_a_success() {
        let body = serde_json::json!({ "status": "applied", "restart_required": false });

        assert!(interpret_memory_config_patch_body(&body).is_ok());
    }

    /// The endpoint answers 200 here too: the file was written but the live
    /// reload failed, so the kernel is still running the boot snapshot.
    /// Reporting it as "Saved" tells the operator their change is in effect
    /// when none of it is.
    #[test]
    fn a_partial_memory_config_patch_is_not_a_success() {
        let body = serde_json::json!({
            "status": "partial",
            "restart_required": true,
            "reload_error": "invalid type: string, expected u64 for key `queue.depth`",
        });

        match interpret_memory_config_patch_body(&body) {
            Err(FetchFailure::Error(reason)) => assert!(
                reason.contains("invalid type: string"),
                "the validator output is the only thing that says what to fix, got {reason:?}"
            ),
            other => panic!("a partial save must not read as success, got {other:?}"),
        }
    }

    // ── fetch helpers must never exit silently (#8141) ─────────────────────

    /// Port 1 on loopback refuses immediately, so this exercises the
    /// transport-error path without a mock server and without a timeout.
    fn unreachable_daemon() -> BackendRef {
        BackendRef::Daemon {
            base_url: "http://127.0.0.1:1".to_string(),
            api_key: None,
        }
    }

    /// A tiny raw-socket stand-in for a daemon that answers exactly one
    /// request with a fixed JSON body, then closes. Enough to exercise how a
    /// caller parses a *response shape*, which `unreachable_daemon` cannot —
    /// that one only ever produces a transport error.
    fn one_shot_json_server(body: &'static str) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf); // request content is irrelevant here
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    /// A memory-config fetch that cannot reach the daemon must say so.
    ///
    /// Before #8141 this returned without sending anything, and the Memory
    /// screen kept its spinner and its empty `config` — visually identical to
    /// "still loading" and to "the daemon says there is no config".
    #[test]
    fn memory_config_fetch_reports_an_unreachable_daemon() {
        let (tx, rx) = mpsc::channel();
        spawn_fetch_memory_config(unreachable_daemon(), tx);

        let ev = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("an unreachable daemon must still produce an event");
        match ev {
            AppEvent::MemoryConfigFailed(FetchFailure::Error(reason)) => {
                assert!(!reason.is_empty(), "the failure must carry a reason");
            }
            // `AppEvent` has no `Debug` (it carries `Arc<LibreFangKernel>` and
            // `AgentLoopResult`), so the wrong-variant message cannot print it.
            _ => panic!("expected MemoryConfigFailed(FetchFailure::Error), got another AppEvent"),
        }
    }

    /// Same for the workflow run history. The auto-refresh sets an in-flight
    /// flag before spawning, and only the event clears it — a path that
    /// returned silently would wedge the poll after its first failure, and an
    /// operator-initiated load would keep its spinner up forever.
    /// `runs: None` is what says "nothing to show for this attempt", so the
    /// screen keeps the rows it already had.
    #[test]
    fn workflow_runs_fetch_reports_an_unreachable_daemon() {
        let (tx, rx) = mpsc::channel();
        spawn_fetch_workflow_runs(unreachable_daemon(), "wf-1".to_string(), tx, true);

        let ev = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("an unreachable daemon must still produce an event");
        match ev {
            AppEvent::WorkflowRunsLoaded {
                runs,
                clear_loading,
            } => {
                assert!(
                    runs.is_none(),
                    "a failed fetch must not report an empty run list as a result"
                );
                assert!(clear_loading, "the operator's own load owns the spinner");
            }
            _ => panic!("expected WorkflowRunsLoaded, got another AppEvent"),
        }
    }

    /// `WorkflowRunState` is externally tagged, so `Paused` arrives as an
    /// object rather than a string. Reading it with `as_str()` alone printed
    /// `?` in the State column for every paused run — the one case where
    /// "which step is it on" matters most, because it is stopped at an
    /// operator step waiting for a human.
    #[test]
    fn a_paused_run_shows_its_state_rather_than_a_question_mark() {
        assert_eq!(run_state_label(&serde_json::json!("running")), "running");
        assert_eq!(
            run_state_label(&serde_json::json!({
                "paused": {
                    "resume_token_hash": "deadbeef",
                    "reason": "waiting on approval",
                    "paused_at": "2026-09-09T10:00:00+00:00",
                }
            })),
            "paused"
        );
        assert_eq!(run_state_label(&serde_json::Value::Null), "?");
    }

    /// The run-list payload has no `duration` key, so the column read an empty
    /// string on every row until it was derived from the timestamps it does
    /// carry.
    #[test]
    fn duration_is_derived_from_the_timestamps_the_payload_carries() {
        let finished = serde_json::json!({
            "started_at": "2026-09-09T10:00:00+00:00",
            "completed_at": "2026-09-09T10:02:05+00:00",
        });
        assert_eq!(run_duration_label(&finished), "2m05s");

        // Still in flight: no `completed_at`, so no figure rather than one
        // that would be stale the moment it was drawn.
        let running = serde_json::json!({ "started_at": "2026-09-09T10:00:00+00:00" });
        assert_eq!(run_duration_label(&running), "");
    }

    /// `list_runs(None)` iterates a `DashMap`, so the payload arrives in no
    /// order at all. Under a two-second auto-refresh that makes the retained
    /// selection meaningless: a run created while the operator watches lands
    /// at an arbitrary position and shifts the rows below it, moving the
    /// highlight onto a run they were not following.
    #[test]
    fn the_run_history_is_ordered_newest_first() {
        let payload = vec![
            serde_json::json!({"id": "mid",    "started_at": "2026-09-09T10:01:00+00:00"}),
            serde_json::json!({"id": "oldest", "started_at": "2026-09-09T09:00:00+00:00"}),
            serde_json::json!({"id": "newest", "started_at": "2026-09-09T11:30:00+00:00"}),
        ];
        let runs = parse_workflow_runs(&payload);
        assert_eq!(
            runs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["newest", "mid", "oldest"]
        );
    }

    /// Same instant, two runs: the order has to come from somewhere stable, or
    /// the two rows swap between polls and the highlight follows.
    #[test]
    fn runs_started_in_the_same_instant_keep_a_stable_order() {
        let at = "2026-09-09T10:00:00+00:00";
        let forward = parse_workflow_runs(&[
            serde_json::json!({"id": "a", "started_at": at}),
            serde_json::json!({"id": "b", "started_at": at}),
        ]);
        let reversed = parse_workflow_runs(&[
            serde_json::json!({"id": "b", "started_at": at}),
            serde_json::json!({"id": "a", "started_at": at}),
        ]);
        assert_eq!(
            forward.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            reversed.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            "the payload's own order must not decide the rows"
        );
    }

    /// A vault listing that cannot reach the daemon must report a failure, not an empty list.
    ///
    /// Every failure used to collapse into `VaultKeysLoaded(vec![])`: a non-2xx body has no
    /// `keys` array so `.as_array()` was `None`, and a transport error took the `Err(_) =>
    /// Vec::new()` arm. `draw_vault` renders that as `tui-settings-vault-empty` — "This daemon
    /// exposes no writable vault keys" — so an operator the daemon refused by role, or one whose
    /// daemon is not running, was told this build has no vault keys at all.
    #[test]
    fn vault_keys_fetch_reports_an_unreachable_daemon() {
        let (tx, rx) = mpsc::channel();
        spawn_fetch_vault_keys(unreachable_daemon(), tx);

        let ev = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("an unreachable daemon must still produce an event");
        match ev {
            AppEvent::FetchError(reason) => {
                assert!(!reason.is_empty(), "the failure must carry a reason");
            }
            AppEvent::VaultKeysLoaded(keys) => panic!(
                "an unreachable daemon must not be reported as an empty vault listing (got {} keys)",
                keys.len()
            ),
            _ => panic!("expected FetchError, got another AppEvent"),
        }
    }

    /// The TUI must address the same URL the dashboard's `encodeURIComponent` produces.
    ///
    /// #8164's premise is that adding a name to the server-side allowlist surfaces it in both
    /// surfaces with no client change, and the namespace already holds
    /// `mcp-oauth:{server_url}:client_secret`-shaped names. Interpolating one raw would request a
    /// different path than the dashboard, or miss the route entirely.
    #[test]
    fn vault_key_path_segments_are_percent_encoded() {
        assert_eq!(encode_path_segment("GITHUB_TOKEN"), "GITHUB_TOKEN");
        assert_eq!(
            encode_path_segment("mcp-oauth:https://evil.example/x:client_secret"),
            "mcp-oauth%3Ahttps%3A%2F%2Fevil.example%2Fx%3Aclient_secret",
            "a `/` in a key must not become a path separator"
        );
        assert_eq!(
            encode_path_segment("a%2Fb"),
            "a%252Fb",
            "an existing `%` must be escaped once"
        );
    }

    /// Same for a goal's run state, and the event must name the goal so the
    /// status line can be specific about which row is stale.
    #[test]
    fn goal_run_fetch_reports_an_unreachable_daemon() {
        let (tx, rx) = mpsc::channel();
        spawn_fetch_goal_run(unreachable_daemon(), "goal-42".to_string(), tx);

        let ev = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("an unreachable daemon must still produce an event");
        match ev {
            AppEvent::GoalRunFailed { goal_id, failure } => {
                assert_eq!(goal_id, "goal-42");
                assert!(
                    matches!(failure, FetchFailure::Error(ref r) if !r.is_empty()),
                    "expected a transport error carrying a reason, got {failure:?}"
                );
            }
            _ => panic!("expected GoalRunFailed, got another AppEvent"),
        }
    }

    /// A `200` whose body has no `injected_footprint_tokens` (an older
    /// daemon, or a future key rename) must not be read as a confident
    /// zero — that is indistinguishable from a real zero footprint, which is
    /// exactly the number the operator pressed `$` to see.
    #[test]
    fn token_usage_fetch_reports_a_missing_footprint_field_rather_than_a_fake_zero() {
        let base_url = one_shot_json_server(r#"{"id":"agent-1"}"#);
        let (tx, rx) = mpsc::channel();
        spawn_fetch_agent_token_usage(
            BackendRef::Daemon {
                base_url,
                api_key: None,
            },
            "agent-1".to_string(),
            tx,
        );

        let ev = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("a 200 missing injected_footprint_tokens must still produce an event");
        match ev {
            AppEvent::FetchError(reason) => {
                assert!(!reason.is_empty(), "the failure must carry a reason");
            }
            _ => panic!("expected FetchError, got another AppEvent"),
        }
    }

    /// The two failure kinds must stay distinguishable at the type level.
    ///
    /// This is the whole reason `FetchFailure` is an enum rather than a
    /// `String`: `RequiresDaemon` will never succeed on retry and `Error`
    /// usually will, so the handler picks different words for each. A later
    /// refactor that collapses them to one string would compile fine and
    /// quietly restore the "one blank screen means three things" problem.
    #[test]
    fn the_two_fetch_failure_kinds_are_not_interchangeable() {
        assert_ne!(
            FetchFailure::RequiresDaemon,
            FetchFailure::Error("connection refused".to_string())
        );
    }

    #[test]
    fn workspace_rows_skip_mount_declarations() {
        // `mode = "r"` here is the deserialize-only `WorkspaceMode` alias, not
        // what the live API renders (`readonly`) — exercising it proves the
        // editor's read path normalizes both spellings the same way.
        let manifest: toml::Value = toml::from_str(
            r#"
[workspaces.library]
path = "shared/library"
mode = "r"

[workspaces.vault]
mount = "/data/vault"
mode = "r"
"#,
        )
        .unwrap();
        let rows = workspaces_editor_rows(&manifest);
        assert_eq!(
            rows,
            vec![(
                "library".to_string(),
                "shared/library".to_string(),
                "readonly".to_string()
            )]
        );
    }

    #[test]
    fn workspace_rows_default_mode_to_readwrite() {
        let manifest: toml::Value = toml::from_str(
            r#"
[workspaces.library]
path = "shared/library"
"#,
        )
        .unwrap();
        let rows = workspaces_editor_rows(&manifest);
        assert_eq!(
            rows,
            vec![(
                "library".to_string(),
                "shared/library".to_string(),
                "readwrite".to_string()
            )]
        );
    }

    #[test]
    fn workspace_rows_normalize_the_canonical_api_spelling_too() {
        // This is what `GET /api/agents/{id}/manifest` actually serializes —
        // `WorkspaceMode`'s aliases are deserialize-only, so the live wire
        // format never contains `r` / `rw`. NOT evidence of the alias fix by
        // itself: the pre-fix code (`as_str().unwrap_or("rw")`) already
        // passed a canonical `"readonly"` through unchanged, so this only
        // guards against a future normalization step mishandling the
        // canonical case. `workspace_rows_skip_mount_declarations` and
        // `workspace_rows_default_mode_to_readwrite` are what demonstrate
        // the fix — they fail against the pre-fix code.
        let manifest: toml::Value = toml::from_str(
            r#"
[workspaces.library]
path = "shared/library"
mode = "readonly"
"#,
        )
        .unwrap();
        let rows = workspaces_editor_rows(&manifest);
        assert_eq!(rows[0].2, "readonly");
    }

    #[test]
    fn rebuild_preserves_mount_declarations_and_other_tables() {
        let manifest = r#"
name = "deanna"
[skills]
review = true
[workspaces.library]
path = "shared/library"
[workspaces.vault]
mount = "/data/vault"
mode = "r"
"#;
        let rebuilt = rebuild_manifest_with_workspaces(
            manifest,
            &[(
                "library".to_string(),
                "shared/library".to_string(),
                "rw".to_string(),
            )],
        )
        .unwrap();
        let value: toml::Value = toml::from_str(&rebuilt).unwrap();
        // Every table the editor does not render survives the save.
        assert_eq!(value["skills"]["review"].as_bool(), Some(true));
        let vault = &value["workspaces"]["vault"];
        assert_eq!(
            vault.get("mount").and_then(toml::Value::as_str),
            Some("/data/vault")
        );
        assert_eq!(vault.get("mode").and_then(toml::Value::as_str), Some("r"));
        // The edited row is written through.
        assert_eq!(
            value["workspaces"]["library"]["path"].as_str(),
            Some("shared/library")
        );
        // The default mode is not materialized as an explicit key.
        assert_eq!(value["workspaces"]["library"].get("mode"), None);
    }

    /// A declaration carrying both `mount` and `path` is still mount-based:
    /// the row model has no field for the mount, so rendering it as an
    /// editable row and writing it back would silently drop the mount —
    /// turning a declaration the kernel resolves as a mount into a plain
    /// `path` one, or vice versa (#7835 review).
    #[test]
    fn a_mount_declaration_is_not_an_editable_row_even_beside_a_path() {
        let manifest = r#"
name = "deanna"
[workspaces.vault]
mount = "/data/vault"
path = "shared/legacy"
mode = "readonly"
"#;

        assert!(
            workspaces_editor_rows(&toml::from_str(manifest).unwrap()).is_empty(),
            "the editor cannot render a mount; it must not offer a row that would erase it"
        );

        let rebuilt = rebuild_manifest_with_workspaces(
            manifest,
            &[(
                "library".to_string(),
                "shared/library".to_string(),
                "readwrite".to_string(),
            )],
        )
        .unwrap();
        let value: toml::Value = toml::from_str(&rebuilt).unwrap();
        let vault = &value["workspaces"]["vault"];
        assert_eq!(
            vault.get("mount").and_then(toml::Value::as_str),
            Some("/data/vault"),
            "the mount key must survive the save"
        );
        assert_eq!(
            vault.get("path").and_then(toml::Value::as_str),
            Some("shared/legacy"),
            "the declaration is preserved verbatim, not rewritten as a row"
        );
        assert_eq!(
            value["workspaces"]["library"]["path"].as_str(),
            Some("shared/library")
        );
    }

    #[test]
    fn rebuild_writes_explicit_mode_when_not_the_default() {
        let manifest = "name = \"deanna\"\n";
        let rebuilt = rebuild_manifest_with_workspaces(
            manifest,
            &[(
                "library".to_string(),
                "shared/library".to_string(),
                // The alias, not the canonical spelling — the write path
                // must normalize it the same way the read path does.
                "r".to_string(),
            )],
        )
        .unwrap();
        let value: toml::Value = toml::from_str(&rebuilt).unwrap();
        assert_eq!(
            value["workspaces"]["library"]["mode"].as_str(),
            Some("readonly")
        );
    }

    #[test]
    fn rebuild_refuses_duplicate_folder_names() {
        let manifest = "name = \"deanna\"\n";
        let err = rebuild_manifest_with_workspaces(
            manifest,
            &[
                ("library".to_string(), "a".to_string(), "rw".to_string()),
                ("library".to_string(), "b".to_string(), "rw".to_string()),
            ],
        )
        .err()
        .unwrap();
        assert!(matches!(err, WorkspacesRebuildError::DuplicateName(n) if n == "library"));
    }

    #[test]
    fn rebuild_refuses_a_row_that_collides_with_a_preserved_mount() {
        let manifest = r#"
[workspaces.vault]
mount = "/data/vault"
"#;
        let err = rebuild_manifest_with_workspaces(
            manifest,
            &[("vault".to_string(), "shared".to_string(), "rw".to_string())],
        )
        .err()
        .unwrap();
        assert!(matches!(err, WorkspacesRebuildError::DuplicateName(n) if n == "vault"));
    }

    /// The shapes `resolve_workspace_decl` answers with a `tracing::warn!` and
    /// a `None`: the row is written to `agent.toml` and then skipped, so the
    /// PATCH returns 200, the TUI reports the folders saved, and the agent
    /// silently never gets the folder. Refusing here is what turns that into a
    /// message instead.
    #[test]
    fn rebuild_refuses_a_row_the_kernel_would_only_warn_about() {
        let manifest = "name = \"deanna\"\n";
        for (name, path) in [
            ("library", "/srv/data"),
            ("library", "../shared"),
            ("library", "a/../b"),
            ("lib/rary", "shared/library"),
            ("lib rary", "shared/library"),
        ] {
            let err = rebuild_manifest_with_workspaces(
                manifest,
                &[(name.to_string(), path.to_string(), "rw".to_string())],
            )
            .err()
            .unwrap_or_else(|| panic!("{name:?} + {path:?} must be refused"));
            assert!(
                matches!(err, WorkspacesRebuildError::RejectedRow(ref n) if n == name),
                "{name:?} + {path:?} produced {err:?}"
            );
        }
    }

    /// A row the manifest already carries is not this editor's to police.
    ///
    /// Both shapes are here. `[workspaces."team.docs"]` is the name half: the kernel accepts it,
    /// the agent gets the folder, and only the `@team.docs/…` shorthand misses — so refusing the
    /// whole save over it blocked adding any unrelated folder, and the two escapes were worse
    /// than the trap (delete the row, or rename it and break every `@team.docs/…` in use).
    /// `path = "/srv/data"` is the path half: an earlier version of this editor wrote such rows,
    /// the kernel warns and skips them, and the operator could not remove one without losing the
    /// rest of the form.
    ///
    /// What the operator *types* is still checked in both halves — see
    /// `rebuild_refuses_a_row_the_kernel_would_only_warn_about` above.
    #[test]
    fn rebuild_keeps_a_pre_existing_row_the_alias_rule_would_refuse() {
        let manifest = r#"
[workspaces."team.docs"]
path = "shared/docs"

[workspaces.legacy]
path = "/srv/data"

[workspaces.library]
path = "shared/library"
"#;
        let out = rebuild_manifest_with_workspaces(
            manifest,
            &[
                (
                    "team.docs".to_string(),
                    "shared/docs".to_string(),
                    "rw".to_string(),
                ),
                (
                    "legacy".to_string(),
                    "/srv/data".to_string(),
                    "rw".to_string(),
                ),
                (
                    "library".to_string(),
                    "shared/library".to_string(),
                    "rw".to_string(),
                ),
                (
                    "added".to_string(),
                    "shared/added".to_string(),
                    "rw".to_string(),
                ),
            ],
        )
        .expect("a pre-existing row must not refuse the save");

        let parsed: toml::Value = toml::from_str(&out).unwrap();
        let ws = parsed
            .get("workspaces")
            .and_then(toml::Value::as_table)
            .unwrap();
        assert!(
            ws.contains_key("team.docs"),
            "the pre-existing name was dropped: {out}"
        );
        assert_eq!(
            ws.get("legacy")
                .and_then(|d| d.get("path"))
                .and_then(toml::Value::as_str),
            Some("/srv/data"),
            "the inert row was not written back byte-identical: {out}"
        );
        assert!(
            ws.contains_key("added"),
            "the operator's new row is missing: {out}"
        );
    }

    /// Exempting by name alone exempted every path on that name too: a
    /// pre-existing row with an inert `/srv/data` path could be retyped as
    /// `../outside`, both checks still saw the pre-existing name, the PATCH
    /// answered 200, and the kernel dropped the declaration with only a
    /// `WARN` — the agent silently never got the folder. Only the pair that
    /// still matches the manifest is exempt; an edited path is checked, and
    /// editing it to a valid value still passes (#7835 review).
    #[test]
    fn rebuild_checks_a_pre_existing_row_whose_path_was_changed() {
        let manifest = r#"
[workspaces.legacy]
path = "/srv/data"
"#;
        let err = rebuild_manifest_with_workspaces(
            manifest,
            &[(
                "legacy".to_string(),
                "../outside".to_string(),
                "rw".to_string(),
            )],
        )
        .expect_err("an edited path on a pre-existing name must be refused");
        assert!(matches!(err, WorkspacesRebuildError::RejectedRow(ref n) if n == "legacy"));

        // The untouched pair remains exempt, inert path included.
        rebuild_manifest_with_workspaces(
            manifest,
            &[(
                "legacy".to_string(),
                "/srv/data".to_string(),
                "rw".to_string(),
            )],
        )
        .expect("the untouched pair must not refuse the save");

        // And an edited path that is valid is still writable, name unchanged.
        let out = rebuild_manifest_with_workspaces(
            manifest,
            &[(
                "legacy".to_string(),
                "shared/legacy".to_string(),
                "rw".to_string(),
            )],
        )
        .expect("a valid edited path must still pass");
        let value: toml::Value = toml::from_str(&out).unwrap();
        assert_eq!(
            value["workspaces"]["legacy"]["path"].as_str(),
            Some("shared/legacy")
        );
    }

    /// The two rules the dashboard applies to the same field
    /// (`WORKSPACE_ALIAS_SAFE_NAME` and `isAbsoluteWorkspacePath`), pinned on
    /// the CLI side so the two surfaces cannot drift apart. The CLI is the
    /// looser of the two today, and this is the check that closes it.
    #[test]
    fn workspace_row_validity_matches_the_dashboard() {
        for (name, path) in [
            ("library", "shared/library"),
            ("my-folder_2", "a/b"),
            ("A1", "x"),
        ] {
            assert!(
                !workspace_row_is_invalid(name, path),
                "{name:?}/{path:?} must be accepted"
            );
        }
        for (name, path) in [
            ("", "shared"),
            ("library", ""),
            ("lib rary", "shared"),
            ("lib/rary", "shared"),
            ("library", "/abs"),
            ("library", "../up"),
            ("library", "a/../b"),
        ] {
            assert!(
                workspace_row_is_invalid(name, path),
                "{name:?}/{path:?} must be refused"
            );
        }
    }

    /// `GET /api/channels` mixes configured instances and catalog adapters in
    /// one array, and `name` means a different thing in each. Getting the
    /// split wrong is the #8055 / #8063 identifier mix-up, so it is pinned
    /// here rather than left to the caller.
    #[test]
    fn the_channel_listing_splits_instances_from_catalog_adapters() {
        let body = serde_json::json!({
            "items": [
                {
                    "name": "telegram-support",
                    "channel_type": "telegram",
                    "configured": true,
                    "agent": "support-bot",
                    "supervised": true,
                    "connected": true,
                    "messages_received": 12,
                    "messages_sent": 7,
                    "last_error": "circuit break at 03:12",
                    "fields": [
                        {
                            "key": "TELEGRAM_BOT_TOKEN",
                            "label": "Bot Token",
                            "type": "secret",
                            "required": true,
                            "has_value": true
                        },
                        {
                            "key": "ALLOWED_USERS",
                            "label": "Allowed users",
                            "type": "list",
                            "advanced": true,
                            "value": "1,2"
                        }
                    ]
                },
                {
                    "name": "ntfy",
                    "display_name": "ntfy",
                    "configured": false,
                    "fields": [],
                    "schema_error": "librefang-sdk not installed"
                },
                {
                    "name": "feishu",
                    "display_name": "Feishu / Lark",
                    "configured": false,
                    "fields": [{
                        "key": "FEISHU_REGION",
                        "label": "Region",
                        "type": "select",
                        "options": ["cn", "intl"]
                    }]
                }
            ],
            "total": 3
        });

        let (instances, adapters) = parse_channel_list(&body);

        assert_eq!(instances.len(), 1);
        let instance = &instances[0];
        assert_eq!(instance.name, "telegram-support");
        assert_eq!(
            instance.adapter, "telegram",
            "the adapter comes from channel_type, never from the instance name"
        );
        assert_eq!(instance.agent.as_deref(), Some("support-bot"));
        assert_eq!(instance.messages_received, 12);
        assert_eq!(instance.messages_sent, 7);
        assert_eq!(
            instance.health(),
            crate::tui::screens::channels::InstanceHealth::Degraded,
            "a connected instance with a sticky error is degraded, not dead"
        );
        // The secret is flagged as set but never carries a value.
        assert!(instance.fields[0].has_value);
        assert!(instance.fields[0].value.is_empty());
        assert_eq!(instance.fields[1].value, "1,2");
        assert!(instance.fields[1].advanced);

        // Catalog rows are sorted, so the picker order does not depend on the
        // daemon's declaration order.
        let names: Vec<&str> = adapters.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["feishu", "ntfy"]);
        assert_eq!(adapters[0].display_name, "Feishu / Lark");
        assert_eq!(adapters[0].fields[0].options, vec!["cn", "intl"]);
        assert_eq!(
            adapters[1].schema_error.as_deref(),
            Some("librefang-sdk not installed")
        );
    }

    /// A configured entry may omit `channel_type`, and the daemon then reads
    /// its name as the type — the TUI has to agree or the configure path for
    /// that instance would be empty.
    #[test]
    fn a_configured_row_without_a_channel_type_uses_its_name_as_the_adapter() {
        let body = serde_json::json!({
            "items": [{ "name": "ntfy", "configured": true, "fields": [] }]
        });
        let (instances, adapters) = parse_channel_list(&body);
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].adapter, "ntfy");
        assert!(adapters.is_empty());
    }

    /// A row the daemon could not name is unusable in either direction: it
    /// cannot be deleted and it cannot be configured. Dropping it beats
    /// rendering a blank line the cursor can land on.
    #[test]
    fn nameless_and_shapeless_rows_are_dropped() {
        let body = serde_json::json!({
            "items": [
                { "configured": true, "fields": [] },
                { "name": "", "configured": false },
                {
                    "name": "telegram",
                    "configured": true,
                    "fields": [{ "label": "no key here", "type": "text" }]
                }
            ]
        });
        let (instances, adapters) = parse_channel_list(&body);
        assert_eq!(instances.len(), 1, "only the named row survives");
        assert_eq!(instances[0].name, "telegram");
        assert!(
            instances[0].fields.is_empty(),
            "a schema field with no key cannot be sent, so it is not offered"
        );
        assert!(adapters.is_empty());
        // Absent liveness keys read as "not supervised" rather than panicking.
        assert!(!instances[0].supervised);
    }

    /// An empty or malformed body must not panic the render loop.
    #[test]
    fn a_missing_items_array_yields_two_empty_lists() {
        let (instances, adapters) = parse_channel_list(&serde_json::json!({}));
        assert!(instances.is_empty());
        assert!(adapters.is_empty());
    }

    /// `GET /api/backups` nests its rows under `backups`, and the settings
    /// screen reads `created_at` and `components` straight out of each one.
    #[test]
    fn backup_rows_parse_out_of_the_listing_envelope() {
        let body = serde_json::json!({
            "backups": [{
                "filename": "librefang-backup-20260101-000000.zip",
                "path": "/home/u/.librefang/backups/librefang-backup-20260101-000000.zip",
                "size_bytes": 8192,
                "modified_at": "2026-01-02T00:00:00Z",
                "components": ["config", "skills"],
                "librefang_version": "2026.8.19",
                "created_at": "2026-01-01T00:00:00Z"
            }],
            "total": 1
        });
        let rows = parse_backup_list(&body);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].filename, "librefang-backup-20260101-000000.zip");
        assert_eq!(rows[0].size_bytes, 8192);
        assert_eq!(
            rows[0].created_at, "2026-01-01T00:00:00Z",
            "the manifest timestamp must win over the file's mtime"
        );
        assert_eq!(rows[0].components, vec!["config", "skills"]);
    }

    /// An archive whose `manifest.json` could not be read reports `created_at`
    /// and `components` as `null`. Falling back to the file's own mtime keeps
    /// the row dated, and the empty component list is what makes the restore
    /// form omit `components` — the endpoint's own "restore everything".
    #[test]
    fn a_manifestless_row_falls_back_to_the_file_mtime() {
        let body = serde_json::json!({
            "backups": [{
                "filename": "hand-rolled.zip",
                "size_bytes": 10,
                "modified_at": "2026-03-04T05:06:07Z",
                "components": null,
                "librefang_version": null,
                "created_at": null
            }],
            "total": 1
        });
        let rows = parse_backup_list(&body);
        assert_eq!(rows[0].created_at, "2026-03-04T05:06:07Z");
        assert!(rows[0].components.is_empty());
    }

    #[test]
    fn an_empty_listing_parses_to_no_rows() {
        let rows = parse_backup_list(&serde_json::json!({"backups": [], "total": 0}));
        assert!(rows.is_empty());
    }

    /// The workflow creator's raw `steps` field must reach the API as a JSON
    /// array. It used to be forwarded as a JSON string, which
    /// `create_workflow` rejects with `Missing 'steps' array` — the wizard
    /// could not create anything.
    #[test]
    fn workflow_steps_json_parses_into_an_array() {
        let steps = parse_workflow_steps_json(
            r#"[{"name":"draft","agent_name":"writer","prompt":"{{input}}","session_mode":"new"}]"#,
        )
        .expect("a JSON array must parse");
        let array = steps.as_array().expect("must stay an array");
        assert_eq!(array.len(), 1);
        assert_eq!(array[0]["agent_name"], "writer");
        assert_eq!(
            array[0]["session_mode"], "new",
            "the per-step session override must survive the parse untouched"
        );
    }

    /// The Workflows screen used to read `output` and nothing else, so the generic "completed" line was printed for a 202 that had not finished and for a 422 that had failed.
    /// A failure must never render as a completion.
    #[test]
    fn a_failed_run_is_not_rendered_as_completed() {
        let message = workflow_run_result_message(
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            &serde_json::json!({"error": "workflow_failed", "detail": "step 'draft' timed out"}),
        );

        assert!(
            message.contains("step 'draft' timed out"),
            "the run's reason must reach the screen: {message}"
        );
        assert_ne!(
            message,
            crate::i18n::t("tui-event-workflow-completed"),
            "a failed run must not render as a completed one"
        );
    }

    #[test]
    fn an_accepted_run_names_the_run_id_to_poll() {
        let message = workflow_run_result_message(
            reqwest::StatusCode::ACCEPTED,
            &serde_json::json!({"run_id": "3f1c-run", "status": "running"}),
        );

        assert!(
            message.contains("3f1c-run"),
            "a still-running launch must name the run so it stays traceable: {message}"
        );
        assert_ne!(
            message,
            crate::i18n::t("tui-event-workflow-completed"),
            "a run that has not finished must not claim to have completed"
        );
    }

    #[test]
    fn a_finished_run_shows_its_output_verbatim() {
        let message = workflow_run_result_message(
            reqwest::StatusCode::OK,
            &serde_json::json!({"run_id": "3f1c-run", "output": "the summary"}),
        );

        assert_eq!(message, "the summary");
    }

    #[test]
    fn workflow_steps_json_tolerates_surrounding_whitespace() {
        assert!(parse_workflow_steps_json("  [ ]  \n").is_ok());
    }

    #[test]
    fn workflow_steps_json_rejects_the_shapes_the_api_would_reject() {
        assert_eq!(
            parse_workflow_steps_json("   "),
            Err(StepsJsonError::Empty),
            "an untouched field must be named as empty, not sent as a doomed request"
        );
        assert_eq!(
            parse_workflow_steps_json(r#"{"name":"draft"}"#),
            Err(StepsJsonError::NotArray),
            "a bare step object is the likeliest typo and must be caught here"
        );
        assert!(
            matches!(
                parse_workflow_steps_json("[{name: draft}]"),
                Err(StepsJsonError::NotJson(_))
            ),
            "malformed JSON must carry serde's message rather than a bare failure"
        );
    }

    /// The TUI's sweep loops must survive the call that spawned them.
    ///
    /// The original bug had two halves: `spawn_approval_sweep_task` was called from the runtime-free TUI main thread (panic), and the only runtime in sight — the throwaway one in `spawn_kernel_boot` — was dropped when the boot thread returned, which would have aborted the loop anyway.
    /// This pins the second half: a task spawned under the guard keeps running after the guard is dropped.
    #[test]
    fn tui_runtime_tasks_outlive_the_spawning_scope() {
        let flag = Arc::new(AtomicBool::new(false));
        let flag_task = Arc::clone(&flag);

        {
            let _guard = tui_runtime().enter();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                flag_task.store(true, Ordering::SeqCst);
            });
        } // guard dropped here — a throwaway runtime would abort the task

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !flag.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            flag.load(Ordering::SeqCst),
            "task spawned on the TUI runtime was aborted after its spawning scope ended"
        );
    }

    /// Tasks detached *during* a `block_on_tui` call must survive its return.
    ///
    /// This is the `/new` data-loss bug in miniature.
    /// `reset_session` is async and internally does `Handle::try_current()` + `handle.spawn(...)` to write the session summary off the return path.
    /// When the TUI drove it with a throwaway `Runtime::new()`, that runtime dropped as soon as `block_on` returned and took the not-yet-finished summary write with it — no panic, no warning, just a missing summary.
    #[test]
    fn block_on_tui_detached_tasks_survive_the_call() {
        let flag = Arc::new(AtomicBool::new(false));
        let flag_task = Arc::clone(&flag);

        block_on_tui(async move {
            // Same shape as save_session_summary: detach and return immediately.
            tokio::runtime::Handle::current().spawn(async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                flag_task.store(true, Ordering::SeqCst);
            });
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !flag.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            flag.load(Ordering::SeqCst),
            "task detached during block_on_tui was aborted when the call returned"
        );
    }

    /// The ClawHub index serves the same skill under more than one display
    /// casing. Install addresses a skill by slug, so those rows are one skill.
    #[test]
    fn the_index_yields_one_row_per_slug_whatever_its_casing() {
        let body = serde_json::json!({
            "items": [
                {"name": "Prd", "slug": "Prd", "description": "first", "downloads": 9, "runtime": "python"},
                {"name": "prd", "slug": "prd", "description": "second", "downloads": 4, "runtime": "python"},
                {"name": "other", "slug": "other", "description": "third", "downloads": 1, "runtime": "node"}
            ]
        });

        let results = parse_clawhub_results(&body);

        assert_eq!(
            results.len(),
            2,
            "`Prd` and `prd` are one skill; the list showed it twice"
        );
        // First-wins: the index comes back in relevance order, so the row the
        // server ranked highest is the one kept.
        assert_eq!(results[0].slug, "Prd");
        assert_eq!(results[0].description, "first");
        assert_eq!(results[1].slug, "other");
    }

    /// Deduping must not reach across slugs — two genuinely different skills
    /// that merely share a display name are still two rows.
    #[test]
    fn distinct_slugs_survive_even_when_their_names_collide() {
        let body = serde_json::json!({
            "items": [
                {"name": "deploy", "slug": "deploy-k8s", "description": "a", "downloads": 2, "runtime": "python"},
                {"name": "deploy", "slug": "deploy-nomad", "description": "b", "downloads": 3, "runtime": "python"}
            ]
        });

        let results = parse_clawhub_results(&body);

        assert_eq!(results.len(), 2);
    }

    /// The bare-array shape (no `items` envelope) goes through the same path.
    #[test]
    fn the_bare_array_shape_is_deduped_too() {
        let body = serde_json::json!([
            {"name": "Prd", "slug": "PRD", "description": "a", "downloads": 1, "runtime": "python"},
            {"name": "prd", "slug": "prd", "description": "b", "downloads": 1, "runtime": "python"}
        ]);

        assert_eq!(parse_clawhub_results(&body).len(), 1);
    }

    /// A rejected ClawHub install comes back as a 4xx whose body names the real
    /// fault, and that name is the whole diagnosis. Discarding it costs the
    /// operator a debugging round trip against their own installation for a
    /// fault the daemon already located in someone else's skill.
    #[test]
    fn a_rejected_install_reports_the_reason_the_daemon_gave() {
        let detail = daemon_error_detail(
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            Some(&serde_json::json!({"error": "YAML parse error at line 3"})),
        );

        assert_eq!(detail, "YAML parse error at line 3");
    }

    /// Most of this module's endpoints answer with `ApiErrorResponse`, which
    /// nests the reason at `error.message` instead of putting a bare string at
    /// `error`. Reading only the bare-string shape left every backup, session,
    /// memory-KV, model-override, provider-key and hand failure reporting a
    /// status code and nothing else.
    #[test]
    fn the_standard_api_error_envelope_is_read() {
        let detail = daemon_error_detail(
            reqwest::StatusCode::CONFLICT,
            Some(&serde_json::json!({
                "error": {
                    "code": "delete_confirmation_required",
                    "message": "Re-issue with confirm=true to proceed.",
                    "request_id": "abc",
                },
                "message": "Re-issue with confirm=true to proceed.",
                "code": "delete_confirmation_required",
            })),
        );

        assert_eq!(detail, "Re-issue with confirm=true to proceed.");
    }

    /// The flat `message` mirror is the same envelope seen by a client that
    /// only got the compatibility half, so it counts as the daemon's verdict
    /// too.
    #[test]
    fn the_flat_message_mirror_is_read() {
        let detail = daemon_error_detail(
            reqwest::StatusCode::FORBIDDEN,
            Some(&serde_json::json!({"message": "Only the owner may write this key"})),
        );

        assert_eq!(detail, "Only the owner may write this key");
    }

    /// With no reason in any of the shapes the daemon uses, the status line is
    /// the only thing actually known, so it has to be reported rather than
    /// replaced by an invented cause — and it carries the reason phrase, which
    /// is free and is half the diagnosis.
    #[test]
    fn a_body_without_a_reason_falls_back_to_the_status() {
        let detail = daemon_error_detail(
            reqwest::StatusCode::BAD_GATEWAY,
            Some(&serde_json::json!({"upstream": "clawhub", "retryable": true})),
        );

        assert!(
            detail.contains("502"),
            "the status is all that is known and must survive: {detail}"
        );
        assert!(
            detail.contains("Bad Gateway"),
            "the reason phrase is free and belongs on the line: {detail}"
        );
        assert!(
            !detail.contains("clawhub"),
            "only the error envelope is the daemon's verdict; nothing else may be read as one: {detail}"
        );
    }

    /// A reason is not always the daemon's own text — a rejected ClawHub
    /// install echoes the registry's `SkillError` — so a multi-line or
    /// control-character body must not reach the terminal buffer intact.
    #[test]
    fn a_multiline_reason_is_flattened_onto_one_line() {
        let detail = daemon_error_detail(
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            Some(&serde_json::json!({"error": "YAML parse error\n\tat line 3\u{1b}[31m"})),
        );

        assert_eq!(detail, "YAML parse error at line 3 [31m");
    }

    /// An empty or blank `error` is worse than no field at all — it renders as
    /// a failure line that trails off — so it takes the status fallback too.
    #[test]
    fn a_blank_error_field_falls_back_to_the_status() {
        assert!(daemon_error_detail(
            reqwest::StatusCode::BAD_REQUEST,
            Some(&serde_json::json!({"error": "   "})),
        )
        .contains("400"));
    }

    /// `error` is not always a string or an object: a proxy or a
    /// non-LibreFang service in front of the daemon can put a number, a null
    /// or a list there. Nothing may be `Display`ed out of the wrong shape and
    /// nothing may panic — the status is what is actually known, so it is what
    /// gets reported.
    #[test]
    fn a_non_string_error_field_falls_back_to_the_status() {
        for body in [
            serde_json::json!({"error": 42}),
            serde_json::json!({"error": null}),
            serde_json::json!({"error": true}),
            serde_json::json!({"error": ["a", "b"]}),
            serde_json::json!({"error": {"code": "nope"}}),
            serde_json::json!({"error": {"message": 7}}),
        ] {
            let detail = daemon_error_detail(reqwest::StatusCode::SERVICE_UNAVAILABLE, Some(&body));

            assert_eq!(
                detail, "HTTP 503 Service Unavailable",
                "a non-string reason must not be rendered: {body}"
            );
        }
    }

    /// The bare `error` string wins over the nested mirror when a route sends
    /// both, so a route that deliberately narrows the message is not overruled
    /// by the envelope's generic half.
    #[test]
    fn the_bare_error_string_wins_over_the_nested_message() {
        let detail = daemon_error_detail(
            reqwest::StatusCode::FORBIDDEN,
            Some(&serde_json::json!({
                "error": "Security scan blocked this skill",
                "message": "Forbidden",
            })),
        );

        assert_eq!(detail, "Security scan blocked this skill");
    }

    /// A body that is not JSON at all (an HTML error page from a proxy, an
    /// empty 404) parses to nothing, and the status still has to reach the
    /// screen.
    #[test]
    fn an_unparseable_body_falls_back_to_the_status() {
        assert!(daemon_error_detail(reqwest::StatusCode::NOT_FOUND, None).contains("404"));
    }

    /// The failure line has to keep both halves: which operation failed, and
    /// why. Either alone leaves the operator guessing.
    #[test]
    fn the_failure_line_names_the_operation_and_the_reason() {
        let message = with_detail(
            crate::i18n::t_args("tui-event-skill-install-failed", &[("slug", "prd")]),
            daemon_error_detail(
                reqwest::StatusCode::NOT_FOUND,
                Some(&serde_json::json!({"error": "skill not found on registry"})),
            ),
        );

        assert!(message.contains("prd"), "which install failed: {message}");
        assert!(
            message.contains("skill not found on registry"),
            "why it failed: {message}"
        );
    }

    // ── Config editor: what the daemon's 200 actually meant ─────────────────

    /// A one-shot HTTP server that answers `responses` in order and then stops.
    ///
    /// The config paths are exercised through the real `spawn_*` functions rather
    /// than through an extracted classifier, so deleting the classification from
    /// the production path fails these tests rather than leaving them green.
    fn serve(responses: Vec<(u16, &'static str)>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for (status, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                // Read just enough to let the client finish sending; the request
                // itself does not matter to what is being asserted.
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let response = format!(
                    "HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        base
    }

    fn daemon(base_url: String) -> BackendRef {
        BackendRef::Daemon {
            base_url,
            api_key: None,
        }
    }

    fn next_event(rx: &mpsc::Receiver<AppEvent>) -> AppEvent {
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("the fetch thread must send exactly one event")
    }

    /// `unwrap_or_default()` on a `serde_json::Value` yields `Null`, so a 200 with
    /// a body this parser cannot read became an empty schema — and the screen then
    /// said "No configuration sections available. The daemon must be running."
    /// The daemon *is* running; it answered. The operator was pointed at the one
    /// thing that was not wrong.
    #[test]
    fn an_unreadable_schema_body_reports_the_parse_failure_not_an_empty_schema() {
        // A valid second response is queued deliberately. Without it, the old
        // `unwrap_or_default()` code reaches a closed listener on the `/api/config`
        // request and reports *that* failure — the test would then pass against the
        // very code it exists to catch.
        let base = serve(vec![(200, "this is not json at all"), (200, "{}")]);
        let (tx, rx) = mpsc::channel();

        spawn_fetch_config_sections(daemon(base), tx);

        match next_event(&rx) {
            AppEvent::FetchError(message) => assert!(
                !message.is_empty(),
                "the deserialisation detail must reach the operator"
            ),
            AppEvent::ConfigSectionsLoaded(sections) => panic!(
                "an unreadable body must not pass for an empty schema, got {} sections",
                sections.len()
            ),
            _ => panic!("expected FetchError"),
        }
    }

    /// Same swallow one hunk down, on `GET /api/config`.
    #[test]
    fn an_unreadable_config_body_reports_the_parse_failure() {
        let base = serve(vec![(200, "{}"), (200, "<html>proxy error</html>")]);
        let (tx, rx) = mpsc::channel();

        spawn_fetch_config_sections(daemon(base), tx);

        match next_event(&rx) {
            AppEvent::FetchError(message) => {
                assert!(!message.is_empty(), "the reason must reach the operator")
            }
            _ => panic!("an unreadable /api/config body must not pass for empty values"),
        }
    }

    /// `POST /api/config/set` answers **200** for `saved_reload_failed`. The TUI
    /// reported "Saved {path}" and refetched — and `GET /api/config` reads the live
    /// kernel config, not the file, so the list came back showing the *old* value
    /// under a success message with `reload_error` discarded.
    #[test]
    fn a_failed_reload_is_not_reported_as_a_clean_save() {
        let base = serve(vec![(
            200,
            r#"{"status":"saved_reload_failed","reload_error":"port 4545 already bound"}"#,
        )]);
        let (tx, rx) = mpsc::channel();

        spawn_set_config_value(daemon(base), "api.port".to_string(), 4545.into(), tx);

        match next_event(&rx) {
            AppEvent::ConfigValueSaved { path, outcome } => {
                assert_eq!(path, "api.port");
                assert_eq!(
                    outcome,
                    ConfigSaveOutcome::ReloadFailed("port 4545 already bound".to_string()),
                    "the daemon's reload_error must survive to the status line"
                );
            }
            _ => panic!("expected ConfigValueSaved"),
        }
    }

    /// `applied_partial` — saved, restart required — was reported identically to a
    /// clean apply.
    #[test]
    fn a_restart_required_save_says_so_rather_than_claiming_it_is_live() {
        let base = serve(vec![(
            200,
            r#"{"status":"applied_partial","restart_required":true}"#,
        )]);
        let (tx, rx) = mpsc::channel();

        spawn_set_config_value(daemon(base), "api.bind".to_string(), "0.0.0.0".into(), tx);

        match next_event(&rx) {
            AppEvent::ConfigValueSaved { outcome, .. } => assert_eq!(
                outcome,
                ConfigSaveOutcome::RestartRequired,
                "a save that needs a restart must not read as live"
            ),
            _ => panic!("expected ConfigValueSaved"),
        }
    }

    /// The clean case still reads as a clean save, so the discrimination is not
    /// just "always warn".
    #[test]
    fn a_clean_apply_is_still_reported_as_applied() {
        let base = serve(vec![(200, r#"{"status":"applied"}"#)]);
        let (tx, rx) = mpsc::channel();

        spawn_set_config_value(
            daemon(base),
            "skills.auto_update".to_string(),
            true.into(),
            tx,
        );

        match next_event(&rx) {
            AppEvent::ConfigValueSaved { outcome, .. } => {
                assert_eq!(outcome, ConfigSaveOutcome::Applied)
            }
            _ => panic!("expected ConfigValueSaved"),
        }
    }

    /// The reviewer's regression: the endpoint answers an object with a
    /// `versions` array, but the old code deserialized the body straight into
    /// `Vec<Value>` and let `unwrap_or_default()` swallow the mismatch — the
    /// screen showed "no history" against a populated response.
    #[test]
    fn history_parse_reads_the_real_envelope_and_rows() {
        let body = serde_json::json!({
            "versions": [{
                "id": 7,
                "template_name": "payroll",
                "timestamp": "2026-09-02T08:34:21Z",
                "manifest_toml": "name = \"payroll\"\n",
                "change_source": "update"
            }]
        });
        let rows = parse_template_history(&body).expect("the served shape must parse");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "7");
        assert_eq!(rows[0].timestamp, "2026-09-02T08:34:21Z");
        assert_eq!(rows[0].change_source, "update");
    }

    // ── every list fetch reports its failure (#8154) ────────────────────────

    /// The daemon's standard `ApiErrorResponse` envelope, with a reason no helper could invent.
    const REJECTION: &str = r#"{"error":{"message":"store is locked by another writer"},"message":"store is locked by another writer"}"#;

    /// Every event a fetch thread sends, in order, until the thread exits and drops its sender.
    fn all_events(rx: &mpsc::Receiver<AppEvent>) -> Vec<AppEvent> {
        let mut events = Vec::new();
        loop {
            match rx.recv_timeout(std::time::Duration::from_secs(10)) {
                Ok(ev) => events.push(ev),
                Err(mpsc::RecvTimeoutError::Disconnected) => return events,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!("the fetch thread did not finish within 10s")
                }
            }
        }
    }

    /// A 500 answer to a list fetch must come back as `FetchError` carrying the daemon's reason.
    ///
    /// `spawn_fetch_sessions` is the clean example of the class that sent nothing: `if let Ok(resp)` then `if let Ok(body)`, no `else` on either, and a 500 with a JSON body decoded happily into "no sessions".
    #[test]
    fn sessions_fetch_reports_a_daemon_rejection() {
        let base = serve(vec![(500, REJECTION)]);
        let (tx, rx) = mpsc::channel();

        spawn_fetch_sessions(daemon(base), tx);

        match next_event(&rx) {
            AppEvent::FetchError(message) => assert!(
                message.contains("store is locked by another writer"),
                "the daemon's reason is the diagnosis and must reach the operator: {message}"
            ),
            AppEvent::SessionsLoaded(_) => {
                panic!("a 500 must not render as an empty session list")
            }
            _ => panic!("expected FetchError"),
        }
    }

    /// A refused connection is a different failure from a rejection and must say so.
    ///
    /// The port was bound and then released, so nothing is listening on it.
    #[test]
    fn sessions_fetch_reports_a_refused_connection() {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            listener.local_addr().expect("addr").port()
        };
        let (tx, rx) = mpsc::channel();

        spawn_fetch_sessions(daemon(format!("http://127.0.0.1:{port}")), tx);

        match next_event(&rx) {
            AppEvent::FetchError(message) => assert!(
                message.contains("/api/sessions"),
                "the transport failure must name what could not be reached: {message}"
            ),
            _ => panic!("a refused connection must produce FetchError"),
        }
    }

    /// The `stall` class: a guarded send with no fallback arm, so a failure sent nothing at all.
    #[test]
    fn hands_fetch_reports_a_daemon_rejection() {
        let base = serve(vec![(500, REJECTION)]);
        let (tx, rx) = mpsc::channel();

        spawn_fetch_hands(daemon(base), tx);

        match next_event(&rx) {
            AppEvent::FetchError(message) => {
                assert!(
                    message.contains("store is locked by another writer"),
                    "{message}"
                )
            }
            _ => panic!("expected FetchError"),
        }
    }

    /// The `both` class: the daemon arm guarded on `if let Ok`, the in-process arm sent an empty list.
    #[test]
    fn workflows_fetch_reports_a_daemon_rejection() {
        let base = serve(vec![(500, REJECTION)]);
        let (tx, rx) = mpsc::channel();

        spawn_fetch_workflows(daemon(base), tx);

        match next_event(&rx) {
            AppEvent::FetchError(message) => {
                assert!(
                    message.contains("store is locked by another writer"),
                    "{message}"
                )
            }
            AppEvent::WorkflowListLoaded(_) => {
                panic!("a 500 must not render as an empty workflow list")
            }
            _ => panic!("expected FetchError"),
        }
    }

    /// A 200 whose body is not JSON is a failure too, not an empty list.
    #[test]
    fn an_undecodable_success_body_is_reported_not_rendered_empty() {
        let base = serve(vec![(200, "<html>proxy login</html>")]);
        let (tx, rx) = mpsc::channel();

        spawn_fetch_triggers(daemon(base), tx);

        match next_event(&rx) {
            AppEvent::FetchError(message) => assert!(!message.is_empty()),
            AppEvent::TriggerListLoaded(_) => {
                panic!("an unreadable body must not render as an empty trigger list")
            }
            _ => panic!("expected FetchError"),
        }
    }

    /// A helper that makes several requests reports each one on its own, so one failing sub-request does not hide the others' data.
    #[test]
    fn usage_fetch_reports_a_failed_summary_and_still_loads_the_rest() {
        let base = serve(vec![(500, REJECTION), (200, "[]"), (200, "[]")]);
        let (tx, rx) = mpsc::channel();

        spawn_fetch_usage(daemon(base), tx);

        let events = all_events(&rx);
        assert_eq!(events.len(), 3, "one event per request");
        assert!(matches!(events[0], AppEvent::FetchError(_)));
        assert!(matches!(events[1], AppEvent::UsageByModelLoaded(_)));
        assert!(matches!(events[2], AppEvent::UsageByAgentLoaded(_)));
    }

    /// The sweep: every list fetch in this module, against a daemon that rejects every request.
    ///
    /// Each must send at least one event, and every event it sends must be `FetchError`.
    /// A helper that returns silently fails the first assertion; one that turns a rejection into an empty list fails the second.
    /// The dashboard's auto-dream probe is optional by design and stays silent, which this allows: it adds no event.
    #[test]
    fn every_list_fetch_reports_a_rejecting_daemon() {
        type Fetch = Box<dyn Fn(BackendRef, mpsc::Sender<AppEvent>)>;
        let fetches: Vec<(&str, Fetch)> = vec![
            ("dashboard", Box::new(spawn_fetch_dashboard)),
            ("workflows", Box::new(spawn_fetch_workflows)),
            ("triggers", Box::new(spawn_fetch_triggers)),
            ("sessions", Box::new(spawn_fetch_sessions)),
            ("memory_agents", Box::new(spawn_fetch_memory_agents)),
            (
                "memory_kv",
                Box::new(|b, tx| spawn_fetch_memory_kv(b, "a-1".to_string(), tx)),
            ),
            ("skills", Box::new(spawn_fetch_skills)),
            (
                "search_clawhub",
                Box::new(|b, tx| spawn_search_clawhub(b, "pdf".to_string(), tx)),
            ),
            (
                "browse_clawhub",
                Box::new(|b, tx| spawn_browse_clawhub(b, "trending".to_string(), tx)),
            ),
            ("mcp_servers", Box::new(spawn_fetch_mcp_servers)),
            ("agent_templates", Box::new(spawn_fetch_agent_templates)),
            (
                "template_providers",
                Box::new(spawn_fetch_template_providers),
            ),
            ("security", Box::new(spawn_fetch_security)),
            ("audit", Box::new(spawn_fetch_audit)),
            ("usage", Box::new(spawn_fetch_usage)),
            ("providers", Box::new(spawn_fetch_providers)),
            ("models", Box::new(spawn_fetch_models)),
            ("tools", Box::new(spawn_fetch_tools)),
            ("groups", Box::new(spawn_fetch_groups)),
            ("peers", Box::new(spawn_fetch_peers)),
            ("logs", Box::new(spawn_fetch_logs)),
            ("goals", Box::new(spawn_fetch_goals)),
            ("hands", Box::new(spawn_fetch_hands)),
            ("active_hands", Box::new(spawn_fetch_active_hands)),
            ("extensions", Box::new(spawn_fetch_extensions)),
            ("extension_health", Box::new(spawn_fetch_extension_health)),
            ("comms", Box::new(spawn_fetch_comms)),
            (
                "agent_model_label",
                Box::new(|b, tx| {
                    let BackendRef::Daemon { base_url, api_key } = b else {
                        unreachable!()
                    };
                    spawn_fetch_agent_model_label(base_url, "a-1".to_string(), api_key, tx)
                }),
            ),
            (
                "models_for_picker",
                Box::new(|b, tx| {
                    let BackendRef::Daemon { base_url, api_key } = b else {
                        unreachable!()
                    };
                    spawn_fetch_models_for_picker(base_url, api_key, tx)
                }),
            ),
            (
                "agents_for_chat",
                Box::new(|b, tx| {
                    let BackendRef::Daemon { base_url, api_key } = b else {
                        unreachable!()
                    };
                    spawn_fetch_agents_for_chat(base_url, api_key, tx)
                }),
            ),
        ];

        for (name, fetch) in fetches {
            // Three rejections cover the helpers that make several requests.
            let base = serve(vec![(500, REJECTION), (500, REJECTION), (500, REJECTION)]);
            let (tx, rx) = mpsc::channel();

            fetch(daemon(base), tx);

            let events = all_events(&rx);
            assert!(
                !events.is_empty(),
                "{name}: a rejected fetch must send an event, not return silently"
            );
            for ev in events {
                match ev {
                    AppEvent::FetchError(message) => assert!(
                        message.contains("store is locked by another writer"),
                        "{name}: the daemon's reason must reach the operator: {message}"
                    ),
                    _ => panic!("{name}: a rejected fetch sent a success event"),
                }
            }
        }
    }

    // ── Request-recording stub for write paths ─────────────────────────────

    /// A stub daemon that answers `responses` in order and reports each request line (`"PUT /api/... HTTP/1.1"`) on the returned channel before answering it.
    /// A request that would have followed the last answer is refused by the closed listener, so the caller still sees it as a transport error rather than hanging.
    fn recording_server(
        responses: Vec<(&'static str, &'static str)>,
    ) -> (String, mpsc::Receiver<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let (seen_tx, seen_rx) = mpsc::channel();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for (status, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let _ = seen_tx.send(head.lines().next().unwrap_or_default().to_string());
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (base, seen_rx)
    }

    /// A failed read of the stored overrides must abort the write.
    ///
    /// `PUT /api/models/overrides/{id}` replaces the whole document, so merging the limits into `{}` after a 502 would wipe the stored temperature, top-p and reasoning effort.
    #[test]
    fn save_model_limits_does_not_put_after_failed_read() {
        let (base, seen) = recording_server(vec![
            ("502 Bad Gateway", "<html>bad gateway</html>"),
            ("200 OK", "{}"),
        ]);
        let (tx, rx) = mpsc::channel();
        spawn_save_model_limits(
            daemon(base),
            "openai:gpt-4o".to_string(),
            Some(64000),
            None,
            tx,
        );
        match next_event(&rx) {
            AppEvent::FetchError(message) => assert!(!message.is_empty()),
            _ => panic!("a failed read must surface as FetchError, not as a saved limit"),
        }
        let requests: Vec<String> = seen.try_iter().collect();
        assert_eq!(requests.len(), 1, "only the GET may be sent: {requests:?}");
        assert!(requests[0].starts_with("GET "), "{requests:?}");
    }

    /// The reset path needs the same guard even more: a failed read left an empty document, which made it DELETE the whole entry.
    #[test]
    fn reset_model_limits_does_not_delete_after_failed_read() {
        let (base, seen) = recording_server(vec![
            ("502 Bad Gateway", "<html>bad gateway</html>"),
            ("200 OK", "{}"),
        ]);
        let (tx, rx) = mpsc::channel();
        spawn_reset_model_limits(daemon(base), "openai:gpt-4o".to_string(), tx);
        match next_event(&rx) {
            AppEvent::FetchError(message) => assert!(!message.is_empty()),
            _ => panic!("a failed read must surface as FetchError, not as a reset"),
        }
        let requests: Vec<String> = seen.try_iter().collect();
        assert_eq!(requests.len(), 1, "only the GET may be sent: {requests:?}");
        assert!(requests[0].starts_with("GET "), "{requests:?}");
    }

    /// Memory KV keys are free-form, and agents store keys such as `notes/2026`; the TUI must address them as one encoded path segment.
    #[test]
    fn memory_kv_save_and_delete_percent_encode_the_key() {
        let (base, seen) = recording_server(vec![("200 OK", "{}"), ("200 OK", "{}")]);
        let (tx, rx) = mpsc::channel();
        spawn_save_memory_kv(
            daemon(base.clone()),
            "a1".to_string(),
            "notes/2026?x".to_string(),
            "v".to_string(),
            tx.clone(),
        );
        match next_event(&rx) {
            AppEvent::MemoryKvSaved { key } => assert_eq!(key, "notes/2026?x"),
            _ => panic!("expected MemoryKvSaved"),
        }
        spawn_delete_memory_kv(
            daemon(base),
            "a1".to_string(),
            "notes/2026?x".to_string(),
            tx,
        );
        match next_event(&rx) {
            AppEvent::MemoryKvDeleted(key) => assert_eq!(key, "notes/2026?x"),
            _ => panic!("expected MemoryKvDeleted"),
        }
        let requests: Vec<String> = seen.try_iter().collect();
        assert_eq!(
            requests,
            vec![
                "PUT /api/memory/agents/a1/kv/notes%2F2026%3Fx HTTP/1.1".to_string(),
                "DELETE /api/memory/agents/a1/kv/notes%2F2026%3Fx HTTP/1.1".to_string(),
            ]
        );
    }
}

#[cfg(test)]
mod api_shape_tests {
    //! Fixtures are copied from the daemon handlers' `json!` output; before these parsers each list read a bare array or a stale key, so a populated daemon rendered empty tabs.
    use super::*;
    use serde_json::json;

    #[test]
    fn dashboard_status_reads_status_handler_keys() {
        let body = json!({
            "status": "running", "version": "1.0", "agent_count": 3,
            "default_provider": "openai", "default_model": "gpt-4o", "uptime_seconds": 42,
        });
        match parse_dashboard_status(&body) {
            AppEvent::DashboardData {
                agent_count,
                uptime_secs,
                provider,
                model,
                ..
            } => {
                assert_eq!((agent_count, uptime_secs), (3, 42));
                assert_eq!((provider.as_str(), model.as_str()), ("openai", "gpt-4o"));
            }
            _ => panic!("expected DashboardData"),
        }
    }

    fn audit_body() -> serde_json::Value {
        json!({
            "items": [{"seq": 7, "timestamp": "2026-10-01T00:00:00Z", "agent_id": "agent-1", "action": "ToolInvoke", "detail": "ls", "outcome": "ok", "hash": "abc"}],
            "total": 1, "offset": 0, "limit": 50, "tip_hash": "abc",
        })
    }

    #[test]
    fn audit_rows_read_items_envelope_and_agent_id() {
        let rows = parse_audit_rows(&audit_body());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].agent, "agent-1");
        let entries = parse_audit_entries(&audit_body());
        assert_eq!(entries.len(), 1);
        assert_eq!(
            (entries[0].agent.as_str(), entries[0].tip_hash.as_str()),
            ("agent-1", "abc")
        );
    }

    #[test]
    fn workflows_read_paginated_envelope() {
        let body = json!({"items": [{"id": "w1", "name": "build", "steps": 2, "created_at": "2026-10-01T00:00:00Z"}], "total": 1, "offset": 0, "limit": null});
        let wfs = parse_workflows(&body);
        assert_eq!(wfs.len(), 1);
        assert_eq!(
            (wfs[0].steps, wfs[0].created.as_str()),
            (2, "2026-10-01T00:00:00Z")
        );
    }

    #[test]
    fn triggers_read_named_collection() {
        let body = json!({"triggers": [{"id": "t1", "agent_id": "a1", "pattern": {"agent_spawned": {"name_pattern": "*"}}, "enabled": false, "fire_count": 5}], "total": 1});
        let trs = parse_triggers(&body);
        assert_eq!(trs.len(), 1);
        assert_eq!(trs[0].fires, 5);
        assert!(!trs[0].enabled);
        assert!(
            trs[0].pattern.contains("agent_spawned"),
            "{}",
            trs[0].pattern
        );
    }

    #[test]
    fn sessions_read_paginated_envelope() {
        let body = json!({"items": [{"session_id": "s1", "agent_id": "a1", "message_count": 4, "created_at": "2026-10-01T00:00:00Z", "label": null}], "total": 1, "offset": 0, "limit": 50});
        let ss = parse_sessions(&body);
        assert_eq!(ss.len(), 1);
        assert_eq!(
            (
                ss[0].id.as_str(),
                ss[0].agent_name.as_str(),
                ss[0].message_count
            ),
            ("s1", "a1", 4)
        );
        assert_eq!(ss[0].created, "2026-10-01T00:00:00Z");
    }

    #[test]
    fn usage_parsers_read_budget_handler_shapes() {
        let summary = parse_usage_summary(
            &json!({"total_input_tokens": 10, "total_output_tokens": 20, "total_cost_usd": 0.5, "call_count": 3, "total_tool_calls": 1}),
        );
        assert_eq!(summary.total_calls, 3);

        let models = parse_usage_by_model(
            &json!({"models": [{"model": "gpt-4o", "total_cost_usd": 0.5, "total_input_tokens": 10, "total_output_tokens": 20, "call_count": 3}]}),
        );
        assert_eq!(models.len(), 1);
        assert_eq!(
            (
                models[0].model_id.as_str(),
                models[0].input_tokens,
                models[0].output_tokens,
                models[0].calls
            ),
            ("gpt-4o", 10, 20, 3)
        );

        let agents = parse_usage_by_agent(
            &json!({"items": [{"agent_id": "a1", "name": "coder", "total_tokens": 30, "total_cost_usd": 0.5, "tool_calls": 2}], "total": 1, "offset": 0, "limit": null}),
        );
        assert_eq!(agents.len(), 1);
        assert_eq!(
            (agents[0].agent_name.as_str(), agents[0].cost_usd),
            ("coder", 0.5)
        );
    }

    #[test]
    fn peers_read_paginated_envelope() {
        let body = json!({"items": [{"node_id": "n1", "node_name": "box", "address": "1.2.3.4:9", "state": "Connected", "agents": [{"id": "x", "name": "y"}, {"id": "z", "name": "w"}], "connected_at": "t", "protocol_version": 1}], "total": 1, "offset": 0, "limit": null});
        let ps = parse_peers(&body);
        assert_eq!(ps.len(), 1);
        assert_eq!(
            (ps[0].agent_count, ps[0].protocol_version.as_str()),
            (2, "1")
        );
    }

    #[test]
    fn logs_read_audit_items_envelope() {
        let entries = parse_log_entries(&audit_body());
        assert_eq!(entries.len(), 1);
        assert_eq!(
            (entries[0].agent.as_str(), entries[0].action.as_str()),
            ("agent-1", "ToolInvoke")
        );
    }

    #[test]
    fn memory_agents_read_paginated_envelope() {
        let body = json!({"items": [{"id": "a1", "name": "coder", "state": "Running"}], "total": 1, "offset": 0, "limit": 50});
        let agents = parse_memory_agents(&body);
        assert_eq!(agents.len(), 1);
        assert_eq!(
            (agents[0].id.as_str(), agents[0].name.as_str()),
            ("a1", "coder")
        );
    }

    #[test]
    fn skills_read_paginated_envelope_and_tagged_source() {
        let body = json!({"items": [{"name": "web", "description": "d", "runtime": "Python", "source": {"type": "clawhub", "slug": "web", "version": "1"}}], "total": 1, "offset": 0, "limit": null, "categories": []});
        let skills = parse_skills(&body);
        assert_eq!(skills.len(), 1);
        assert_eq!(
            (skills[0].runtime.as_str(), skills[0].source.as_str()),
            ("python", "clawhub")
        );
    }

    #[test]
    fn mcp_servers_join_configured_with_live_connections() {
        let body = json!({
            "configured": [{"name": "fs", "transport": null}, {"name": "git", "transport": null}],
            "connected": [{"name": "fs", "tools_count": 4, "tools": [], "connected": true}],
            "total_configured": 2, "total_connected": 1,
        });
        let servers = parse_mcp_servers(&body);
        assert_eq!(servers.len(), 2);
        assert_eq!(
            (
                servers[0].name.as_str(),
                servers[0].connected,
                servers[0].tool_count
            ),
            ("fs", true, 4)
        );
        assert_eq!(
            (
                servers[1].name.as_str(),
                servers[1].connected,
                servers[1].tool_count
            ),
            ("git", false, 0)
        );
    }

    #[test]
    fn tools_read_named_collection() {
        let body = json!({"tools": [{"name": "shell_exec", "description": "run", "input_schema": {}, "source": "builtin"}], "total": 1});
        let tools = parse_tools(&body);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "shell_exec");
    }

    #[test]
    fn hands_read_paginated_envelope() {
        let body = json!({"items": [{"id": "h1", "name": "Researcher", "description": "d", "category": "research", "icon": "R", "requirements_met": true}], "total": 1, "offset": 0, "limit": null});
        let hands = parse_hands(&body);
        assert_eq!(hands.len(), 1);
        assert!(hands[0].requirements_met);
        assert_eq!(hands[0].category, "research");
    }
}
