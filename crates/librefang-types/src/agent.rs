//! Agent-related types: identity, manifests, state, and scheduling.

use crate::tool::ToolDefinition;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use uuid::Uuid;

/// Metadata key for stable prefix mode flag.
pub const STABLE_PREFIX_MODE_METADATA_KEY: &str = "stable_prefix_mode";

/// Metadata key carrying the bot account / tenant the current turn arrived on
/// (#6443). The kernel stamps it from `SenderContext.account_id`; the runtime
/// agent loop reads it and threads it into the `channel_send` cross-account
/// (cross-tenant) dispatch guard. Canonicalized as a shared constant — unlike
/// the sibling `sender_*` literals — because it is load-bearing for a security
/// boundary: a typo divergence between the stamp and read sites would silently
/// disable the guard with the whole test suite still green.
pub const SENDER_ACCOUNT_ID_METADATA_KEY: &str = "sender_account_id";

/// Manifest-metadata keys the kernel owns and (re-)stamps on every turn from a
/// verified `SenderContext`.
///
/// They are reserved: an `agent.toml` may declare them, but the kernel strips
/// them before the runtime reads `manifest.metadata`, so only the identity a
/// turn's real `SenderContext` carries can ever reach the per-sender tool gate,
/// the memory ACL and the peer-scoped `peer:{user_id}:` namespace (#8409
/// review). A forged `sender_channel = "webui"` plus a target's derivable
/// `UserId::from_name` UUID would otherwise re-introduce, for the `webui`
/// channel, exactly the sender-identity forgery #7744 closed for the REST body
/// path.
pub const RESERVED_SENDER_METADATA_KEYS: &[&str] = &[
    "sender_user_id",
    "sender_channel",
    "sender_chat_id",
    "sender_chat_scope",
    "sender_display_name",
    SENDER_ACCOUNT_ID_METADATA_KEY,
];

/// Remove every [`RESERVED_SENDER_METADATA_KEYS`] entry from a manifest's
/// metadata.
///
/// Call immediately before stamping a turn's verified `SenderContext`, so a
/// value left on the manifest cannot survive a sender-less turn.
pub fn strip_reserved_sender_metadata(metadata: &mut HashMap<String, serde_json::Value>) {
    for key in RESERVED_SENDER_METADATA_KEYS {
        metadata.remove(*key);
    }
}

/// Stable namespace for deriving deterministic [`UserId`] values from
/// [`UserConfig::name`]. Generated once and frozen — changing this constant
/// rotates every existing `UserId` and breaks audit-log correlation across
/// the whole fleet, so it must never be changed.
pub const LIBREFANG_USER_NAMESPACE: Uuid =
    Uuid::from_u128(0x4c46_4147_5f55_5345_525f_4e53_5f76_3501);

/// Unique identifier for a user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UserId(pub Uuid);

impl UserId {
    /// Generate a new random UserId.
    ///
    /// Prefer [`UserId::from_name`] for users that come from configuration —
    /// random UUIDs change on every restart, which makes audit-log
    /// correlation across daemon restarts impossible.
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Derive a stable UserId from a user's configured name.
    ///
    /// Uses UUID v5 with [`LIBREFANG_USER_NAMESPACE`] so the same name
    /// always maps to the same id — across restarts, across config reloads,
    /// across nodes. Renaming a user produces a new id (intentionally —
    /// rename = new identity, old audit history stays attached to the old id).
    pub fn from_name(name: &str) -> Self {
        Self(Uuid::new_v5(&LIBREFANG_USER_NAMESPACE, name.as_bytes()))
    }
}

impl Default for UserId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for UserId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for UserId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(Uuid::parse_str(s)?))
    }
}

/// Model routing configuration — auto-selects cheap/mid/expensive models by complexity.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ModelRoutingConfig {
    /// Model to use for simple queries.
    pub simple_model: String,
    /// Model to use for medium-complexity queries.
    pub medium_model: String,
    /// Model to use for complex queries.
    pub complex_model: String,
    /// Token count threshold: below this = simple.
    pub simple_threshold: u32,
    /// Token count threshold: above this = complex.
    pub complex_threshold: u32,
}

impl Default for ModelRoutingConfig {
    fn default() -> Self {
        Self {
            simple_model: "claude-haiku-4-5-20251001".to_string(),
            medium_model: "claude-sonnet-4-20250514".to_string(),
            complex_model: "claude-sonnet-4-20250514".to_string(),
            simple_threshold: 100,
            complex_threshold: 500,
        }
    }
}

/// Autonomous agent configuration — guardrails for 24/7 agents.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AutonomousConfig {
    /// Cron expression for quiet hours (e.g., "0 22 * * *" to "0 6 * * *").
    pub quiet_hours: Option<String>,
    /// Maximum iterations per invocation (overrides global MAX_ITERATIONS).
    pub max_iterations: u32,
    /// Maximum restarts before the agent is permanently stopped.
    pub max_restarts: u32,
    /// Heartbeat interval in seconds.
    pub heartbeat_interval_secs: u64,
    /// Per-agent heartbeat timeout override in seconds.
    /// When set, the agent is considered unresponsive after this many seconds
    /// of inactivity, instead of using `heartbeat_interval_secs * 2`.
    #[serde(default)]
    pub heartbeat_timeout_secs: Option<u32>,
    /// Per-agent override for how many recent heartbeat turns to keep
    /// when pruning NO_REPLY heartbeat messages from session context.
    #[serde(default)]
    pub heartbeat_keep_recent: Option<usize>,
    /// Where this agent's unresponsive alert is delivered — the per-agent shorthand for the `health_check_failed` notification.
    ///
    /// Written either as a bare channel (`"telegram"`), whose recipient is taken from the `owner` user's `channel_bindings` entry for that channel, or as `"<channel>:<recipient>"` (`"telegram:123456"`), which addresses a recipient directly.
    /// It is consulted *after* a `[[notification.agent_rules]]` entry listing `health_check_failed` — that form carries several targets and thread ids, so it stays authoritative — and *before* the global `[notification] alert_channels` fallback.
    /// A value that cannot be turned into a target is logged and ignored, leaving the `[notification]` routing to deliver the alert.
    ///
    /// This is the unresponsive-transition alert only; nothing pushes a periodic "still alive" status anywhere.
    /// Resolution lives in `librefang_kernel::heartbeat::resolve_heartbeat_channel`.
    pub heartbeat_channel: Option<String>,
    /// After this many consecutive *block-only* iterations (every tool result
    /// a soft loop-guard block, no success, no hard error, no assistant prose)
    /// the agent loop forces one tools-stripped completion so the model emits
    /// a real reply instead of looping silently to `max_iterations` (#5979).
    /// `Some(0)` or `None` disables the behaviour; defaults to
    /// `Some(DEFAULT_BLOCK_STALL_DEGRADE_AFTER)`.
    #[serde(default = "AutonomousConfig::default_block_stall_degrade_after")]
    pub block_stall_degrade_after: Option<u32>,
}

impl AutonomousConfig {
    /// Default cap on LLM iterations per agent-loop invocation. Policy
    /// constant shared with `librefang-runtime` — see `agent_loop::MAX_ITERATIONS`
    /// which re-exports this value so the runtime's own fallback path
    /// stays in lockstep with the manifest default.
    pub const DEFAULT_MAX_ITERATIONS: u32 = 50;

    /// Default number of consecutive block-only iterations tolerated before
    /// the loop degrades to one tools-stripped completion (#5979). Two means
    /// the model gets one chance to self-correct after the first block stall;
    /// the second triggers the graceful reply.
    pub const DEFAULT_BLOCK_STALL_DEGRADE_AFTER: u32 = 2;

    fn default_block_stall_degrade_after() -> Option<u32> {
        Some(Self::DEFAULT_BLOCK_STALL_DEGRADE_AFTER)
    }
}

impl Default for AutonomousConfig {
    fn default() -> Self {
        Self {
            quiet_hours: None,
            max_iterations: Self::DEFAULT_MAX_ITERATIONS,
            max_restarts: 10,
            heartbeat_interval_secs: 30,
            heartbeat_timeout_secs: None,
            heartbeat_keep_recent: None,
            heartbeat_channel: None,
            block_stall_degrade_after: Some(Self::DEFAULT_BLOCK_STALL_DEGRADE_AFTER),
        }
    }
}

/// Hook event types that can be intercepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// Fires before a tool call is executed. Handler can block the call.
    BeforeToolCall,
    /// Fires after a tool call completes.
    AfterToolCall,
    /// Fires after tool execution to allow rewriting the result string.
    /// The first handler returning Ok(Some(s)) wins; others are skipped.
    TransformToolResult,
    /// Fires before the system prompt is constructed.
    BeforePromptBuild,
    /// Fires after the agent loop completes.
    AgentLoopEnd,
}

/// Reserved prefix for synthetic operator-node "agent" names emitted by
/// the workflow engine (#4980). The dry-run preview and step results
/// label operator nodes (Wait / Gate / Approval / Transform / Branch)
/// with names like `_operator:wait` so the dashboard can distinguish
/// them from real agents. A user-supplied agent name that collides
/// with this prefix would make the run history ambiguous (is
/// `_operator:wait` the builtin step or a hand-rolled agent that
/// happens to share the name?), so the prefix is reserved at the
/// registry boundary.
pub const RESERVED_OPERATOR_AGENT_NAME_PREFIX: &str = "_operator:";

/// Reject agent names that collide with the reserved `_operator:`
/// namespace used by workflow operator-node step results (#4980).
///
/// Returns `Err(LibreFangError::InvalidInput)` ready to be propagated
/// through `spawn_agent` / `update_name` / any other manifest entry
/// point. Empty / whitespace-only names are NOT rejected here — that
/// is a separate concern handled by the registry's `find_by_name`
/// callers and the boot-time manifest loader.
pub fn validate_agent_name(name: &str) -> Result<(), crate::error::LibreFangError> {
    if name.starts_with(RESERVED_OPERATOR_AGENT_NAME_PREFIX) {
        return Err(crate::error::LibreFangError::InvalidInput(format!(
            "Agent name {name:?} uses reserved namespace \
             '{RESERVED_OPERATOR_AGENT_NAME_PREFIX}' \
             (operator-node synthetic names — see #4980)"
        )));
    }
    Ok(())
}

/// Unique identifier for an agent instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentId(pub Uuid);

impl AgentId {
    /// Fixed namespace UUID for all deterministic agent ID derivation.
    /// Uses a single namespace with typed prefixes to avoid collisions
    /// between agents, hands, and hand-roles sharing the same name.
    const NAMESPACE: Uuid = Uuid::from_bytes([
        0x9b, 0x6a, 0xe3, 0x2d, 0x7a, 0x4f, 0x4c, 0x1e, 0x8d, 0x0f, 0xa1, 0xb2, 0xc3, 0xd4, 0xe5,
        0xf6,
    ]);

    /// Generate a new random AgentId.
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Generate a deterministic AgentId from an agent name.
    ///
    /// Uses UUID v5 (SHA-1) so the same agent name always produces the same
    /// ID across daemon restarts, preserving session history associations.
    pub fn from_name(name: &str) -> Self {
        Self(Uuid::new_v5(
            &Self::NAMESPACE,
            format!("agent:{name}").as_bytes(),
        ))
    }

    /// Generate a deterministic AgentId for a hand.
    ///
    /// Uses UUID v5 with a `hand:` prefix so the same `hand_id`
    /// always maps to the same UUID across daemon restarts.
    pub fn from_hand_id(hand_id: &str) -> Self {
        // Backward compat: existing hands used bare hand_id without prefix.
        // Keep the same input to preserve existing IDs.
        Self(Uuid::new_v5(&Self::NAMESPACE, hand_id.as_bytes()))
    }

    /// Generate a deterministic agent ID for a specific role within a multi-agent hand instance.
    ///
    /// **Backward compatibility**: when `instance_id` is `None`, uses the legacy
    /// hash format `"{hand_id}:{role}"` so that existing single-instance hands
    /// keep their original agent IDs (no orphaned cron jobs, memory keys, etc.).
    /// When `instance_id` is `Some`, uses `"{hand_id}:{role}:{instance_id}"` so
    /// that multiple instances of the same hand each get unique, deterministic IDs.
    pub fn from_hand_agent(hand_id: &str, role: &str, instance_id: Option<Uuid>) -> Self {
        let input = match instance_id {
            Some(id) => format!("{hand_id}:{role}:{id}"),
            None => format!("{hand_id}:{role}"),
        };
        Self(Uuid::new_v5(&Self::NAMESPACE, input.as_bytes()))
    }
}

impl Default for AgentId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for AgentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for AgentId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(Uuid::parse_str(s)?))
    }
}

/// Unique identifier for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(pub Uuid);

/// Fixed UUID v5 namespace for deriving per-channel session IDs.
/// Generated once via `uuidgen`, never changes — ensures deterministic session
/// keys across restarts. Intentionally NOT an RFC 4122 well-known namespace
/// (DNS/URL/OID/X500) to avoid collisions with other UUID v5 consumers.
const CHANNEL_SESSION_NAMESPACE: uuid::Uuid = uuid::Uuid::from_bytes([
    0xa3, 0x4e, 0x7c, 0x01, 0x8f, 0x2b, 0x4d, 0x6a, 0x91, 0x5c, 0xd7, 0x3e, 0xf4, 0x0a, 0xb8, 0x52,
]);

/// Distinct UUID v5 namespace for per-fire cron session IDs. Disjoint from
/// `CHANNEL_SESSION_NAMESPACE` so a `for_cron_run` id can never collide with
/// a `for_channel` id even if input strings happen to coincide.
const CRON_RUN_SESSION_NAMESPACE: uuid::Uuid = uuid::Uuid::from_bytes([
    0x7e, 0x91, 0x2c, 0x4f, 0xb5, 0xa3, 0x48, 0xd1, 0xa0, 0x6c, 0xe2, 0x83, 0x1f, 0x57, 0xc4, 0x09,
]);

/// Distinct UUID v5 namespace for per-fire trigger session IDs.
/// audit: trigger-new-session-non-deterministic — random `SessionId::new()`
/// minted at `triggers_and_workflow.rs` dispatch made "trigger X fired at T"
/// log lines impossible to correlate to a specific SessionId. Mirror the
/// cron `for_cron_run` design: derive deterministic v5 UUID from
/// `(agent, trigger_id, fire_time)`. Disjoint from both
/// `CHANNEL_SESSION_NAMESPACE` and `CRON_RUN_SESSION_NAMESPACE` so a
/// `for_trigger_fire` id can never collide with any other session-key
/// flavour even if input strings happen to coincide.
/// Generated via `uuidgen`: e1e39b22-c416-4e06-93a5-60657b06e003.
const TRIGGER_FIRE_SESSION_NAMESPACE: uuid::Uuid = uuid::Uuid::from_bytes([
    0xe1, 0xe3, 0x9b, 0x22, 0xc4, 0x16, 0x4e, 0x06, 0x93, 0xa5, 0x60, 0x65, 0x7b, 0x06, 0xe0, 0x03,
]);

/// Distinct UUID v5 namespace for the built-in Task Board assignee wake.
///
/// The wake is synthesized by the kernel rather than produced by a stored trigger, so there is no `TriggerId` to key `for_trigger_fire` on.
/// Keying on the task instead keeps the id reproducible from a log line, and a dedicated namespace keeps it disjoint from every other session flavour.
/// Generated via `uuidgen`: 1cdd0042-32fd-4bac-91b0-b0eed5af0404.
const TASK_WAKE_SESSION_NAMESPACE: uuid::Uuid = uuid::Uuid::from_bytes([
    0x1c, 0xdd, 0x00, 0x42, 0x32, 0xfd, 0x4b, 0xac, 0x91, 0xb0, 0xb0, 0xee, 0xd5, 0xaf, 0x04, 0x04,
]);

impl SessionId {
    /// Create a new random SessionId.
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Derive a deterministic session ID from an agent ID and channel name.
    ///
    /// Uses UUID v5 (SHA-1 based) so the same `(agent_id, channel)` pair always
    /// produces the same `SessionId`, even across process restarts.
    pub fn for_channel(agent_id: AgentId, channel: &str) -> Self {
        let name = format!("{}:{}", agent_id.0, channel.to_lowercase());
        Self(uuid::Uuid::new_v5(
            &CHANNEL_SESSION_NAMESPACE,
            name.as_bytes(),
        ))
    }

    /// Derive the per-channel `SessionId` for a `(channel, chat_id)` pair
    /// using the canonical scope construction shared by the kernel's inbound
    /// resolver and the channel-bridge `/new` / `/reboot` / `/compact`
    /// commands. Empty `chat_id` collapses to channel-only — matching what
    /// `build_sender_context` does when `sender.platform_id` is empty.
    ///
    /// This is the single source of truth for the scope formula. The
    /// inbound message resolver (`kernel/messaging.rs::send_message_full`,
    /// the dispatch resolver in `kernel/mod.rs::resolve_dispatch_session_id`,
    /// and the agent-execution path in `kernel/agent_execution.rs`) plus
    /// the channel-bridge reset helper in `librefang-api::channel_bridge`
    /// all call this so they cannot drift. Without this helper, the
    /// scope-derivation literal lived inline in 4 places — any one of
    /// them silently disagreeing would re-introduce #4868 (channel `/new`
    /// deleting the wrong sid).
    pub fn for_sender_scope(agent_id: AgentId, channel: &str, chat_id: Option<&str>) -> Self {
        // `compose_sender_scope` returns `None` only when `channel` is
        // empty, which is callers' responsibility to avoid (the kernel's
        // channel branch already guards `!ctx.channel.is_empty()` before
        // reaching here). Falling back to the bare channel preserves the
        // pre-helper behaviour without panicking on a degenerate input.
        let scope = compose_sender_scope(channel, chat_id).unwrap_or_else(|| channel.to_string());
        Self::for_channel(agent_id, &scope)
    }

    /// Derive a per-fire cron session id keyed by `(agent, run_key)`.
    ///
    /// Used when a cron job is configured with `session_mode = "new"` and
    /// each fire must land on its own isolated session — prior fires must
    /// not leak context into the current run, and the agent's persistent
    /// `(agent, "cron")` session must stay untouched.
    ///
    /// `run_key` should uniquely identify the fire (typical choice:
    /// `"<job_uuid>:<rfc3339_timestamp>"`). Lower-cased before hashing so
    /// a caller's case quirks don't fan id space. Determinism (vs.
    /// `SessionId::new()`) makes a fire's session id reproducible from logs
    /// for debugging.
    pub fn for_cron_run(agent_id: AgentId, run_key: &str) -> Self {
        let name = format!("{}:{}", agent_id.0, run_key.to_lowercase());
        Self(uuid::Uuid::new_v5(
            &CRON_RUN_SESSION_NAMESPACE,
            name.as_bytes(),
        ))
    }

    /// Derive a per-fire trigger session id keyed by
    /// `(agent, trigger_id, fire_time)`.
    ///
    /// audit: trigger-new-session-non-deterministic — used when an event
    /// trigger fires with `SessionMode::New` (manifest default or
    /// per-trigger override). The dispatcher previously minted a random
    /// `SessionId::new()`, which made it impossible to correlate a
    /// "trigger X fired at T" log line to the actual SessionId for
    /// diagnostics. Mirrors `for_cron_run` so log-driven debugging on
    /// triggers behaves the same as cron.
    ///
    /// `trigger_id` is taken as a raw `Uuid` to avoid a layering inversion:
    /// the concrete `TriggerId` newtype lives in `librefang-kernel`, which
    /// depends on this crate. The dispatcher passes the id carried by
    /// `TriggerMatchSource::Registered` (`tid.0`); `TriggerMatch` has had no
    /// `trigger_id` field of its own since issue #6728, because a synthesized
    /// match has no trigger behind it.
    /// `fire_time` is the moment the dispatcher resolved the match; the
    /// kernel event bus already carries `Event::timestamp` for this.
    pub fn for_trigger_fire(
        agent_id: AgentId,
        trigger_id: uuid::Uuid,
        fire_time: DateTime<Utc>,
    ) -> Self {
        let name = format!(
            "{}:{}:{}",
            agent_id.0,
            trigger_id,
            fire_time.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        );
        Self(uuid::Uuid::new_v5(
            &TRIGGER_FIRE_SESSION_NAMESPACE,
            name.as_bytes(),
        ))
    }

    /// Derive a per-task session id for the built-in Task Board assignee wake.
    ///
    /// Used when the wake resolves to `SessionMode::New` and each fire must land on its own isolated session.
    /// The built-in wake has no stored trigger, so `for_trigger_fire`'s `(agent, trigger_id, fire_time)` key has nothing to bind to; `(agent, task_id, fire_time)` is the natural substitute and keeps the id reproducible from the post-time log line.
    ///
    /// `task_id` is taken as `&str` rather than `Uuid` because the substrate stores task ids as opaque strings (`memory::substrate::task_post` mints them, but nothing in the type system pins the shape).
    /// Lower-cased before hashing, mirroring `for_cron_run`.
    pub fn for_task_wake(agent_id: AgentId, task_id: &str, fire_time: DateTime<Utc>) -> Self {
        let name = format!(
            "{}:{}:{}",
            agent_id.0,
            task_id.to_lowercase(),
            fire_time.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        );
        Self(uuid::Uuid::new_v5(
            &TASK_WAKE_SESSION_NAMESPACE,
            name.as_bytes(),
        ))
    }

    /// Derive a session ID from a structured (channel, account, conversation) key.
    ///
    /// Backward compatible with `for_channel`: when `account` is empty, the
    /// resulting id is identical to `for_channel(agent, channel)` if
    /// `conversation` is also empty, or to `for_channel(agent, format!("{channel}:{conversation}"))`
    /// when only `conversation` is set. This preserves existing session ids for
    /// channels that never carried an account dimension.
    ///
    /// When `account` is non-empty, a `v2:` byte prefix is mixed in so the
    /// hash space is disjoint from the legacy format — avoids collisions even
    /// if a real channel/account ever lines up textually with a legacy scope.
    pub fn from_route_key(
        agent_id: AgentId,
        channel: &str,
        account: &str,
        conversation: &str,
    ) -> Self {
        if account.is_empty() {
            let scope = if conversation.is_empty() {
                channel.to_string()
            } else {
                format!("{channel}:{conversation}")
            };
            return Self::for_channel(agent_id, &scope);
        }
        let name = format!(
            "v2:{}:{}:{}:{}",
            agent_id.0,
            channel.to_lowercase(),
            account.to_lowercase(),
            conversation.to_lowercase()
        );
        Self(uuid::Uuid::new_v5(
            &CHANNEL_SESSION_NAMESPACE,
            name.as_bytes(),
        ))
    }
}

/// Canonical scope-string formula shared by [`SessionId::for_sender_scope`]
/// and the kernel's `sender_chat_scope` metadata stamp (#5227).
///
/// Returns `Some("<channel>:<chat_id>")` when both fields are non-empty,
/// `Some("<channel>")` when chat_id is absent/empty, and `None` when
/// channel itself is empty (no scope to compose).
///
/// Keeping the two consumers in lockstep is load-bearing: if the kernel's
/// session-id derivation and the runtime's memory-scope filter ever
/// disagree on this formula, a memory written under one chat will leak
/// into the SessionId-isolated history of the OTHER chat — exactly the
/// regression #5227 set out to close. Both call sites take a
/// `(channel, chat_id)` pair via this helper rather than re-inlining
/// `format!("{ch}:{cid}")`.
pub fn compose_sender_scope(channel: &str, chat_id: Option<&str>) -> Option<String> {
    if channel.is_empty() {
        return None;
    }
    Some(match chat_id {
        Some(cid) if !cid.is_empty() => format!("{channel}:{cid}"),
        _ => channel.to_string(),
    })
}

impl std::str::FromStr for SessionId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        uuid::Uuid::parse_str(s).map(SessionId)
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Scope passed to `reset_session` / `reboot_session` so callers can choose
/// between agent-wide nuke and single-session reset (#4868).
///
/// Channel `/new` / `/reboot` use `Session(for_channel(agent, channel:chat))`
/// so resetting in one chat does not wipe transcripts on every other surface
/// the same agent serves. Dashboard / explicit "reset agent" surfaces use
/// `Agent` to preserve the historical full-wipe semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResetScope {
    /// Reset every session belonging to this agent (default + per-channel).
    Agent,
    /// Reset exactly one session id; sibling sessions are untouched.
    Session(SessionId),
}

/// Snapshot of a single in-flight (agent, session) loop, returned by
/// `GET /api/agents/{id}/runtime`.
///
/// The state field is intentionally a single `Running` variant for now —
/// fine-grained sub-states (`WaitingLLM` / `ExecutingTool(name)`) require
/// the agent loop to write back its current step, which is a separate
/// follow-up. The wire format leaves room for that without a breaking
/// change: deserialisers should treat unknown variants as opaque.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningSessionSnapshot {
    /// The session that's currently executing.
    pub session_id: SessionId,
    /// When the loop was spawned.
    pub started_at: DateTime<Utc>,
    /// Coarse-grained execution state.
    #[serde(default)]
    pub state: RunningSessionState,
}

/// Coarse-grained execution state for a `RunningSessionSnapshot`. Only
/// `Running` is emitted today; the enum exists so callers can pattern-match
/// instead of hard-coding strings, and so future fine-grained states slot
/// in without breaking the wire format.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunningSessionState {
    /// Loop has been spawned and not yet completed.
    #[default]
    Running,
}

/// How sessions are resolved for non-channel (automated) invocations.
///
/// Controls whether background ticks, triggers, and `agent_send` calls
/// reuse the agent's persistent session or create a fresh one each time.
///
/// **Strict-variant deserialization** (audit:
/// session-mode-deserialize-fallback). serde's standard derive errors
/// hard on unknown variants — there is no `#[serde(other)]` arm here
/// and `#[default]` does NOT serve as a fallback for unknown variant
/// strings (it only fires when `#[serde(default)]` is set on a
/// container or field and the entire key is missing). The tests
/// `session_mode_*` below pin this contract so a future refactor
/// that adds a permissive `#[serde(other)]` arm gets caught — silently
/// re-mapping `session_mode = "New"` (capitalised typo) to
/// `Persistent` would run the operator straight into CLAUDE.md's
/// warning that "concurrent writes to a single persistent session
/// are undefined."
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    /// Reuse the agent's persistent session (default, backward-compatible).
    #[default]
    Persistent,
    /// Create a fresh session for each invocation.
    New,
}

/// Model selection mode for an agent.
///
/// Like [`SessionMode`] above, this deserializes strictly: there is no
/// `#[serde(other)]` arm, so `mode = "Flexible"` (capitalised typo) is a hard
/// parse error rather than a silent downgrade to `Fixed`. A typo that quietly
/// pinned the agent back to its manifest model would be invisible — the agent
/// would keep working, just never routed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelMode {
    /// Always use the provider/model in [`ModelConfig`]. Default, and
    /// fully backward-compatible with manifests written before routing existed.
    #[default]
    Fixed,
    /// Let the profile router pick the model for each turn.
    /// Only honoured when `[model_router] enabled = true` in `config.toml`.
    Flexible,
}

/// Web search augmentation mode.
///
/// Controls whether the agent loop automatically searches the web using the
/// user's message and injects results into the LLM context before the call.
/// This enables models that don't support tool/function calling (e.g. Ollama
/// Gemma4) to benefit from web search without needing to invoke the `web_search` tool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSearchAugmentationMode {
    /// Disabled.
    Off,
    /// Augment only when the model catalog reports `supports_tools == false` (default).
    #[default]
    Auto,
    /// Always search the web before every LLM call.
    Always,
}

/// The current lifecycle state of an agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// Agent has been created but not yet started.
    #[default]
    Created,
    /// Agent is actively running and processing events.
    Running,
    /// Agent is paused and not processing events.
    Suspended,
    /// Agent has been terminated and cannot be resumed.
    Terminated,
    /// Agent crashed and is awaiting recovery.
    Crashed,
}

/// Permission-based operational mode for an agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    /// Read-only: agent can observe but cannot call any tools.
    Observe,
    /// Restricted: agent can only call read-only tools (file_read, file_list, memory_recall, web_fetch, web_search).
    Assist,
    /// Unrestricted: agent can use all granted tools.
    #[default]
    Full,
}

impl AgentMode {
    /// Filter a tool list based on this mode.
    pub fn filter_tools(&self, tools: Vec<ToolDefinition>) -> Vec<ToolDefinition> {
        match self {
            Self::Observe => vec![],
            Self::Assist => {
                let read_only = [
                    "file_read",
                    "file_list",
                    "memory_list",
                    "memory_recall",
                    "web_fetch",
                    "web_search",
                    "agent_list",
                ];
                tools
                    .into_iter()
                    .filter(|t| read_only.contains(&t.name.as_str()))
                    .collect()
            }
            Self::Full => tools,
        }
    }
}

/// How an agent is scheduled to run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleMode {
    /// Agent wakes up when a message/event arrives (default).
    #[default]
    Reactive,
    /// Agent wakes up on a cron schedule.
    ///
    /// `cron` is either a fixed interval (`"every 30s"`, `"every 5m"`, `"every 2h"`, `"every 1d"`) or a 5/6-field cron expression whose fire times are evaluated in UTC, e.g. `"0 9 * * *"` for daily at 09:00 UTC (#8532).
    /// A 5/6-field expression that does not parse or never fires leaves the loop unstarted with a `WARN`; use a cron job (`cron_create`) when a timezone is needed.
    Periodic {
        cron: String,
        /// Who owns the turns this schedule fires (#8872); see [`ScheduleMode::owner_peer_id`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
    },
    /// Agent monitors conditions and acts when thresholds are met.
    Proactive { conditions: Vec<String> },
    /// Agent runs in a persistent loop.
    Continuous {
        #[serde(default = "default_check_interval")]
        check_interval_secs: u64,
        /// Who owns the turns this schedule fires (#8872); see [`ScheduleMode::owner_peer_id`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
    },
}

impl ScheduleMode {
    /// The sender the background loop's self-prompted turns run as, when the manifest names one (#8872).
    ///
    /// Memory recall is per sender on a turn that has one, so the episodic rows an autonomous loop writes are recallable only by the identity they were written under.
    /// Without this field a loop's turns carry no human sender, and nothing they memorize is visible to the person the agent works for when that person talks to it through a channel.
    /// Setting it — `[schedule.periodic] peer_id = "<platform user id>"`, or the same key under `[schedule.continuous]` — makes the loop's turns run as that sender, the way a cron job created from a chat runs as the person who created it (#5773).
    ///
    /// Empty or whitespace-only values are treated as unset.
    /// `Reactive` and `Proactive` have no loop, so they have no owner to declare.
    pub fn owner_peer_id(&self) -> Option<&str> {
        match self {
            ScheduleMode::Periodic { peer_id, .. } | ScheduleMode::Continuous { peer_id, .. } => {
                peer_id.as_deref().map(str::trim).filter(|p| !p.is_empty())
            }
            ScheduleMode::Reactive | ScheduleMode::Proactive { .. } => None,
        }
    }
}

fn default_check_interval() -> u64 {
    300
}

/// Resource limits for an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceQuota {
    /// Maximum WASM memory in bytes.
    pub max_memory_bytes: u64,
    /// Maximum CPU time per invocation in milliseconds.
    pub max_cpu_time_ms: u64,
    /// Maximum tool calls per minute.
    pub max_tool_calls_per_minute: u32,
    /// Maximum LLM tokens per hour.
    ///
    /// - `None` = not configured (inherit global default from `[budget]`).
    /// - `Some(0)` = explicitly unlimited.
    /// - `Some(n)` = limit to `n` tokens per hour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_llm_tokens_per_hour: Option<u64>,
    /// Fraction of the hourly token budget allowed in any single minute.
    ///
    /// - `None` = not configured (uses compiled default `0.2`, i.e. 1/5 of hourly budget).
    /// - `Some(r)` = allow `r × max_llm_tokens_per_hour` tokens per minute.
    ///
    /// Clamped to `0.01..=1.0` at enforcement time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_ratio: Option<f32>,
    /// Maximum bytes the agent may pull in over the network per rolling hour. `0` = unlimited, matching `max_tool_calls_per_minute`.
    ///
    /// Charged against the response bodies the agent's own outbound tools read: `web_fetch`, `web_fetch_to_file`, the WASM `net_fetch` host call, and MCP tool results.
    /// Once the rolling hour sits at or above the cap the agent's next `web_fetch` / `web_fetch_to_file` / `web_search` / MCP call is refused; a transfer already in flight finishes and is counted.
    /// Headless-browser navigation and search-provider JSON responses are outside the meter — `docs/architecture/network-byte-quota.md` enumerates exactly what is counted and what is not.
    pub max_network_bytes_per_hour: u64,
    /// Maximum cost in USD per hour.
    pub max_cost_per_hour_usd: f64,
    /// Maximum cost in USD per day (0.0 = unlimited).
    pub max_cost_per_day_usd: f64,
    /// Maximum cost in USD per month (0.0 = unlimited).
    pub max_cost_per_month_usd: f64,
}

impl Default for ResourceQuota {
    fn default() -> Self {
        Self {
            max_memory_bytes: 256 * 1024 * 1024, // 256 MB
            max_cpu_time_ms: 30_000,             // 30 seconds
            max_tool_calls_per_minute: 60,
            max_llm_tokens_per_hour: None, // inherit global default
            burst_ratio: None,             // inherit compiled default (0.2 = 1/5)
            max_network_bytes_per_hour: 100 * 1024 * 1024, // 100 MB
            max_cost_per_hour_usd: 0.0,    // unlimited by default
            max_cost_per_day_usd: 0.0,     // unlimited
            max_cost_per_month_usd: 0.0,   // unlimited
        }
    }
}

impl ResourceQuota {
    /// Return the effective hourly token limit as a plain `u64`.
    ///
    /// * `None` and `Some(0)` both yield `0` (unlimited).
    /// * `Some(n)` yields `n`.
    ///
    /// Callers that enforce the limit should skip enforcement when the
    /// returned value is `0`.
    pub fn effective_token_limit(&self) -> u64 {
        self.max_llm_tokens_per_hour.unwrap_or(0)
    }

    /// Resolved burst ratio: agent override > global default > 0.2.
    /// Clamped to [0.01, 1.0]. NaN/Inf fall back to 0.2.
    pub fn effective_burst_ratio(&self, global_default: f32) -> f32 {
        let raw = self.burst_ratio.unwrap_or(if global_default > 0.0 {
            global_default
        } else {
            0.2
        });
        if !raw.is_finite() {
            return 0.2;
        }
        raw.clamp(0.01, 1.0)
    }
}

/// Agent priority level for scheduling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Priority {
    /// Low priority.
    Low = 0,
    /// Normal priority (default).
    #[default]
    Normal = 1,
    /// High priority.
    High = 2,
    /// Critical priority.
    Critical = 3,
}

/// Named tool presets — expand to tool lists + derived capabilities.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolProfile {
    Minimal,
    Coding,
    Research,
    Messaging,
    Automation,
    #[default]
    Full,
    Custom,
}

impl ToolProfile {
    /// Expand profile to tool name list.
    pub fn tools(&self) -> Vec<String> {
        match self {
            Self::Minimal => vec!["file_read", "file_list"],
            Self::Coding => vec![
                "file_read",
                "file_write",
                "file_list",
                "shell_exec",
                "web_fetch",
            ],
            Self::Research => vec!["web_fetch", "web_search", "file_read", "file_write"],
            Self::Messaging => vec![
                "agent_send",
                "agent_list",
                "channel_send",
                // Targeted delivery (#7086): an agent allowed to reply into a shared group but not to reach one member privately has to broadcast a notice meant for one person.
                "channel_dm",
                // The read half of the channel surface (#7086): an agent that may reply into a shared group but cannot enumerate its members has no way to attribute a request to the person who made it.
                "channel_members",
                "memory_store",
                "memory_list",
                "memory_delete",
                "memory_recall",
            ],
            Self::Automation => vec![
                "file_read",
                "file_write",
                "file_list",
                "shell_exec",
                "web_fetch",
                "web_search",
                "agent_send",
                "agent_list",
                "channel_send",
                "channel_dm",
                "channel_members",
                "memory_store",
                "memory_list",
                "memory_delete",
                "memory_recall",
            ],
            Self::Full | Self::Custom => vec!["*"],
        }
        .into_iter()
        .map(String::from)
        .collect()
    }

    /// Derive ManifestCapabilities implied by this profile.
    pub fn implied_capabilities(&self) -> ManifestCapabilities {
        let tools = self.tools();
        let has_net = tools.iter().any(|t| t.starts_with("web_") || t == "*");
        let has_shell = tools.iter().any(|t| t == "shell_exec" || t == "*");
        let has_agent = tools.iter().any(|t| t.starts_with("agent_") || t == "*");
        let has_memory = tools.iter().any(|t| t.starts_with("memory_") || t == "*");
        ManifestCapabilities {
            tools,
            network: if has_net { vec!["*".into()] } else { vec![] },
            shell: if has_shell { vec!["*".into()] } else { vec![] },
            agent_spawn: has_agent,
            agent_message: if has_agent { vec!["*".into()] } else { vec![] },
            memory_read: Some(if has_memory {
                vec!["*".into()]
            } else {
                vec!["self.*".into()]
            }),
            memory_write: Some(vec!["self.*".into()]),
            ofp_discover: false,
            ofp_connect: vec![],
            // A tool profile says nothing about which provider services a
            // modality — that stays inherited from the global block.
            routing: crate::media::CapabilityRouting::default(),
        }
    }
}

/// System default for [`ModelConfig::max_tokens`] when neither the agent, the per-model override, nor the model's own registry entry sets one.
///
/// The registry entry is asked first — see [`crate::inference_params::resolve_inference_params`] — so this figure decides only the case the catalog cannot answer.
/// It is 32768 rather than something smaller because an unspecified output budget means "as much as the endpoint will give me", and a reasoning model has to fit its thinking *and* its reply inside it: a budget that runs out before any text is emitted yields no reply rather than a short one.
pub const DEFAULT_MODEL_MAX_TOKENS: u32 = 32_768;

/// System default for [`ModelConfig::temperature`] when neither the agent nor the model sets one.
pub const DEFAULT_MODEL_TEMPERATURE: f32 = 0.7;

/// LLM model configuration for an agent.
///
/// The sampling knobs (`max_tokens`, `temperature`, `top_p`, `frequency_penalty`, `presence_penalty`, `top_k`, `min_p`, `repeat_penalty`) are **preferences**, and each is tri-state.
/// `Some(v)` is an explicit agent-level choice and beats the per-model override in [`crate::model_catalog::ModelOverrides`]; `None` means "inherit", so the model override applies, and failing that the system default.
/// The specific setting winning over the general one is what lets two instances of the same agent type run the same model at different temperatures.
///
/// The knob deliberately absent here is `reasoning_effort`.
/// That one is not a preference but a fact about the endpoint — a gateway that rejects the parameter rejects every turn that carries it (#7770) — so it stays model-level-only and the model level always wins, including over an `extra_params["reasoning_effort"]` entry written by hand.
///
/// [`Self::context_window`] and [`Self::max_output_tokens`] are **limits**, not preferences, and follow the opposite rule: they describe what the endpoint can do, they are never merged into the request as sampling parameters, and a `max_tokens` above a *known* limit is reported to the operator rather than silently clamped (see [`crate::inference_params::check_output_limit`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelConfig {
    /// Model selection mode. `"fixed"` (default) always uses the
    /// provider/model below; `"flexible"` lets the profile router pick per
    /// turn. Only honoured when `[model_router] enabled = true` in
    /// `config.toml`.
    #[serde(default)]
    pub mode: ModelMode,
    /// Per-agent router constraints, applied when `mode = "flexible"`.
    /// Ignored entirely in `"fixed"` mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router_override: Option<crate::model_profile::AgentRouterOverride>,
    /// LLM provider name.
    pub provider: String,
    /// Model identifier.
    #[serde(alias = "name")]
    pub model: String,
    /// Maximum tokens to request for the completion. `None` = inherit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Sampling temperature. `None` = inherit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Top-p / nucleus sampling (0.0–1.0). `None` = inherit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    /// Frequency penalty (-2.0–2.0). `None` = inherit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f32>,
    /// Presence penalty (-2.0–2.0). `None` = inherit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f32>,
    /// Top-k sampling: consider only the `k` most likely tokens (≥ 1). `None` = inherit.
    ///
    /// Anthropic, Gemini and llama.cpp-derived runtimes have it; OpenAI does not, so the OpenAI-format driver sends it only to the local servers and gateways known to read it (see `LocalSamplerDialect`) (#8290).
    ///
    /// Parsing is lenient (see [`crate::serde_compat::top_k_lenient`]) because this key used to live in the untyped `extra_params`: an integral float such as `40.0` is `40`, and `0` or a negative value such as vLLM's / llama.cpp's `-1` ("disabled") reads as `None`.
    /// `None` omits `top_k` from every request, which on vLLM is the runtime's own "disabled" default; llama.cpp and Ollama instead fall back to their built-in default (`40`), so turning top-k off there takes a `k` at least the vocabulary size.
    /// A non-integral float or a non-number is dropped to `None` with a `WARN` rather than failing the whole manifest.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::serde_compat::top_k_lenient"
    )]
    pub top_k: Option<u32>,
    /// Minimum-probability (min-p) sampling (0.0–1.0): drop tokens less likely than this fraction of the top token's probability. `None` = inherit.
    ///
    /// A llama.cpp / Ollama / vLLM parameter; hosted APIs other than those do not have it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::serde_compat::f32_lenient"
    )]
    pub min_p: Option<f32>,
    /// Repetition penalty (0.01–2.0, `1.0` = off), applied over recently generated tokens. `None` = inherit.
    ///
    /// Distinct from [`Self::frequency_penalty`]: it is multiplicative and llama.cpp applies it over a sliding window, so the two are not interchangeable.
    /// The stored key is llama.cpp's name; the drivers translate it where a runtime spells it differently (vLLM's `repetition_penalty`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::serde_compat::f32_lenient"
    )]
    pub repeat_penalty: Option<f32>,
    /// System prompt for the agent.
    pub system_prompt: String,
    /// Optional API key environment variable name.
    pub api_key_env: Option<String>,
    /// Optional base URL override for the provider.
    pub base_url: Option<String>,
    /// Optional override for this model's context window (in tokens).
    ///
    /// When set, takes precedence over registry / runtime-probed values.
    /// Use it to force a value when the model's actual context differs
    /// from what the catalog reports (e.g. a self-hosted Ollama model
    /// configured with `num_ctx` smaller than the model's nominal
    /// length, or a vLLM endpoint with a custom `--max-model-len`).
    ///
    /// `None` (the default) means "let the runtime resolve it from the
    /// registry, persisted cache, or live `/v1/models` probe".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Optional override for this model's maximum output tokens.
    ///
    /// Same precedence and semantics as [`Self::context_window`]. Useful
    /// when a self-hosted endpoint advertises a smaller usable cap than
    /// the catalog default (e.g. a quantised checkpoint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Provider-specific extension parameters that are flattened directly
    /// into the API request body.
    ///
    /// For example, Qwen 3.6's `enable_memory` parameter for agent memory
    /// support. When serialized, these keys are merged into the top-level
    /// API request body via `#[serde(flatten)]`. If a key conflicts with a
    /// standard field (e.g. `temperature`), the `extra_params` value takes
    /// precedence because it is serialized last.
    ///
    /// `BTreeMap` (not `HashMap`) so the flattened key order is deterministic
    /// across processes — this map reaches the LLM wire request, and unstable
    /// key order silently invalidates provider prompt caches (#3298).
    #[serde(default, flatten)]
    pub extra_params: std::collections::BTreeMap<String, serde_json::Value>,
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            mode: ModelMode::default(),
            router_override: None,
            provider: "default".to_string(),
            model: "default".to_string(),
            max_tokens: None,
            temperature: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            top_k: None,
            min_p: None,
            repeat_penalty: None,
            system_prompt: "You are a helpful AI agent.".to_string(),
            api_key_env: None,
            base_url: None,
            context_window: None,
            max_output_tokens: None,
            extra_params: std::collections::BTreeMap::new(),
        }
    }
}

impl ModelConfig {
    /// The `max_tokens` to send when no per-model override participates.
    ///
    /// Call this only on a manifest that has already been through
    /// [`crate::inference_params::resolve_inference_params`], or from a code path
    /// that has no catalog in hand (the agent loop's fallback).
    pub fn effective_max_tokens(&self) -> u32 {
        self.max_tokens.unwrap_or(DEFAULT_MODEL_MAX_TOKENS)
    }

    /// The `temperature` to send when no per-model override participates.
    /// See [`Self::effective_max_tokens`].
    pub fn effective_temperature(&self) -> f32 {
        self.temperature.unwrap_or(DEFAULT_MODEL_TEMPERATURE)
    }
}

/// A fallback model entry in a chain.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FallbackModel {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    /// Provider-specific extension parameters that are flattened directly
    /// into the API request body. `BTreeMap` keeps the flattened key order
    /// deterministic for prompt-cache stability (#3298).
    #[serde(default, flatten)]
    pub extra_params: std::collections::BTreeMap<String, serde_json::Value>,
}

/// Serialize a `HashMap` field in key order.
///
/// Each `HashMap` gets its own random hasher seed, so serializing one directly emits its entries in a different order every time.
/// The manifest's map fields are written to `agent.toml` and recorded in the manifest version history, where two snapshots of the same content would then differ only in key order — the history's exact-text dedup misses them and a diff between neighbouring rows shows changes that never happened.
/// Sorting at serialization keeps the in-memory type and every caller unchanged.
fn serialize_sorted_map<S, K, V>(map: &HashMap<K, V>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
    K: Serialize + Ord,
    V: Serialize,
{
    serializer.collect_map(map.iter().collect::<std::collections::BTreeMap<_, _>>())
}

/// Tool configuration within an agent manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolConfig {
    /// Tool-specific configuration parameters.
    #[serde(serialize_with = "serialize_sorted_map")]
    pub params: HashMap<String, serde_json::Value>,
}

/// Reconciliation policy for triggers present in the runtime store but
/// missing from the manifest's `[[triggers]]` list (#5014).
///
/// Triggers created at runtime via `POST /api/triggers` or
/// `librefang trigger create` coexist with declarative TOML triggers.
/// When `reconcile_orphans` is set on an agent, the kernel checks every
/// runtime-only trigger owned by that agent on spawn / reload and applies
/// this policy:
///
/// - `Keep` (default): runtime-only triggers are preserved untouched.
///   This is the conservative default — a missing TOML entry never
///   silently deletes a trigger an operator created via API/CLI.
/// - `Warn`: emit a `WARN` log naming the orphan trigger id and pattern,
///   but keep it. Useful when migrating an existing deployment to
///   declarative triggers — operators can see what's outside the TOML
///   without losing live state.
/// - `Delete`: remove runtime-only triggers from the store. Use this
///   when `agent.toml` is the canonical source of truth and ad-hoc
///   API-created triggers should be reaped on the next reconcile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrphanPolicy {
    /// Leave runtime-only triggers in place (default).
    #[default]
    Keep,
    /// Emit a warning log for each runtime-only trigger and keep it.
    Warn,
    /// Remove runtime-only triggers from the store.
    Delete,
}

/// Declarative event trigger in `agent.toml` (#5014).
///
/// Mirrors the wire shape of the runtime
/// [`librefang_kernel::triggers::Trigger`] for the operator-facing fields,
/// so a manifest entry round-trips through the same JSON serialization
/// that `POST /api/triggers` accepts. The runtime-managed fields (`id`,
/// `created_at`, `fire_count`, `last_fired_at`) are intentionally absent
/// — they are state, not configuration.
///
/// The `pattern` field stays as a `serde_json::Value` so that adding new
/// `TriggerPattern` variants in the kernel does not require coordinated
/// edits to this crate; deserialization happens at reconcile time, after
/// the same `preprocess_pattern_json` normalisation the API route uses.
///
/// Example:
/// ```toml
/// [[triggers]]
/// pattern = { task_posted = {} }
/// prompt_template = "New task: {{event}}"
/// max_fires = 0
/// cooldown_secs = 0
/// session_mode = "persistent"
/// enabled = true
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ManifestTrigger {
    /// Event pattern this trigger matches. See
    /// [`librefang_kernel::triggers::TriggerPattern`] for the variant set.
    /// Carried as a `serde_json::Value` so the manifest crate does not
    /// have to depend on the kernel.
    ///
    /// A `[[triggers]]` block that omits `pattern` deserializes to
    /// `Value::Null` because of the struct-level `#[serde(default)]`, and
    /// TOML has no representation for null — serializing such a manifest
    /// fails with `unsupported unit type`, which took the *entire*
    /// `agent.toml` write down with it.
    /// The kernel already treats a null pattern as inert (`reconcile_manifest_triggers`
    /// skips it with a `warn!` and moves on), so the honest round trip is to
    /// emit nothing and read it back as null again — the alternative was an
    /// agent whose every manifest field silently stopped being persistable.
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub pattern: serde_json::Value,
    /// Prompt template sent to the LLM when the trigger fires.
    /// `{{event}}` is replaced with the rendered event description.
    pub prompt_template: String,
    /// Maximum number of times this trigger may fire (`0` = unlimited).
    pub max_fires: u64,
    /// Cooldown in seconds before the trigger may fire again
    /// (`0` = engine default, see `TriggersConfig.cooldown_secs`).
    pub cooldown_secs: u64,
    /// Per-trigger session mode override. `None` inherits the agent
    /// manifest's `session_mode`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_mode: Option<SessionMode>,
    /// Optional cross-session wake target — the triggered message is
    /// routed to this agent (by **name**, resolved at reconcile time)
    /// instead of the manifest's owning agent. Empty string is treated
    /// as unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_agent: Option<String>,
    /// Optional workflow id to fire instead of dispatching a message.
    /// `prompt_template` is still rendered and used as the workflow's
    /// initial input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    /// Whether this trigger is enabled.
    pub enabled: bool,
}

impl Default for ManifestTrigger {
    fn default() -> Self {
        Self {
            pattern: serde_json::Value::Null,
            prompt_template: String::new(),
            max_fires: 0,
            cooldown_secs: 0,
            session_mode: None,
            target_agent: None,
            workflow_id: None,
            enabled: true,
        }
    }
}

/// Tag prefixes the kernel owns rather than the operator.
///
/// These three are written by hand-role activation (`kernel/hands_lifecycle.rs`) and are the only tags any code branches on.
/// `hand:` and `hand_role:` route the agent's workspace under `hands/<hand>/<role>` instead of `agents/<name>`, and `hand:` alone marks an agent autonomous for idle-wake purposes, decides whether a tool call needs an approval gate, and scopes structured memory.
/// An operator who could add or drop one would be relocating a workspace and re-deciding an approval boundary through a field that reads like free-form metadata, so `merge_agent_tags` keeps them out of operator reach in both directions.
///
/// Lives here, next to [`AgentManifest::tags`], so every surface that has to
/// tell a kernel-owned tag from an operator one — the kernel's tag merge and the
/// API's save-as-agent-type snapshot — reads one definition rather than two.
pub const SYSTEM_TAG_PREFIXES: [&str; 3] = ["hand:", "hand_instance:", "hand_role:"];

/// Whether a tag belongs to the kernel rather than the operator.
#[must_use]
pub fn is_system_tag(tag: &str) -> bool {
    SYSTEM_TAG_PREFIXES
        .iter()
        .any(|prefix| tag.starts_with(prefix))
}

/// Complete agent manifest — defines everything about an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentManifest {
    /// Human-readable agent name.
    pub name: String,
    /// Semantic version.
    pub version: String,
    /// Description of what this agent does.
    pub description: String,
    /// Author identifier.
    pub author: String,
    /// The principal this agent acts for when no authenticated human is behind the turn (#7744).
    ///
    /// Written as an operator spec string — `user:alice`, `group:oncall`, or a bare `alice` meaning `user:alice` — and parsed by [`crate::principal::Principal::from_spec`].
    /// It is deliberately **not** a required field: making it required would invalidate every existing `agent.toml`, and an ownership model that cannot be adopted incrementally is not adopted at all.
    ///
    /// This is a *fallback*, not an override.
    /// A turn started by an authenticated caller is acting for that caller, and what it creates belongs to them; this value answers the other case — cron fires, triggers, workflow steps and autonomous ticks, where there is no human on the turn and the alternative is stamping nothing.
    /// A malformed spec is reported as a `WARN` once at resolution and treated as absent rather than failing the turn, because an unparseable owner must not take an agent down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Template this agent was created from, if any (#8018).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_template: Option<String>,
    /// Path to the agent module (WASM or Python file).
    pub module: String,
    /// Scheduling mode.
    pub schedule: ScheduleMode,
    /// Session mode for automated (non-channel) invocations.
    /// Controls whether triggers, `agent_send` calls, cron agent turns and workflow steps reuse the agent's persistent session or create a fresh one.
    /// `Continuous` / `Periodic` background ticks are not among them: they run under the reserved `"autonomous"` channel, so the channel branch below always lands them on the `(agent, "autonomous")` session.
    ///
    /// Resolved session id precedence (highest first):
    /// 1. Explicit `session_id_override` from the dispatch caller (HTTP /
    ///    multi-tab UIs, fork plumbing) — always wins.
    /// 2. Per-trigger override (`Trigger.session_mode`) — honored for
    ///    event triggers and `agent_send`.
    /// 3. Channel branch — ALWAYS uses
    ///    `SessionId::for_channel(agent, "channel:chat")`, overriding both
    ///    per-trigger and manifest values whenever a non-empty
    ///    `SenderContext.channel` is present (and `use_canonical_session`
    ///    is false).
    /// 4. Cron — synthesizes `SenderContext{channel:"cron"}` and takes
    ///    the channel branch, so all cron fires for an agent share one
    ///    `(agent, "cron")` session unless the per-job `session_mode` is
    ///    set to `New`. The cron dispatcher sidesteps the channel branch
    ///    by passing an explicit `session_id_override` derived from the
    ///    job id and fire timestamp; manifest-level `session_mode = "new"`
    ///    is also consulted as a fallback when the per-job override is
    ///    unset.
    /// 5. Manifest `session_mode` — final fallback; honored by event
    ///    triggers and `agent_send` when no higher-priority signal
    ///    applies.
    ///
    /// Diagnostic: when the channel branch or the cron path overrides a
    /// non-default manifest setting, the kernel emits a
    /// `tracing::debug!` event with `resolution_source` set to
    /// `"channel-derived"`, `"cron-job-override"`, or
    /// `"cron-manifest-fallback"` so operators can grep logs to confirm
    /// why a `session_mode = "new"` declaration is or is not being
    /// honored.
    #[serde(default)]
    pub session_mode: SessionMode,
    /// LLM model configuration.
    pub model: ModelConfig,
    /// Fallback model chain — tried in order if the primary model fails.
    /// `None` means "inherit global fallback_providers"; `Some([])` means
    /// "disable all fallbacks for this agent".
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::serde_compat::option_vec_lenient"
    )]
    pub fallback_models: Option<Vec<FallbackModel>>,
    /// Resource quotas.
    pub resources: ResourceQuota,
    /// Priority level.
    pub priority: Priority,
    /// Capability grants (parsed into Capability enum by kernel).
    pub capabilities: ManifestCapabilities,
    /// Named tool profile — expands to tool list + derived capabilities.
    #[serde(default)]
    pub profile: Option<ToolProfile>,
    /// Tool-specific configurations.
    #[serde(
        default,
        deserialize_with = "crate::serde_compat::map_lenient",
        serialize_with = "serialize_sorted_map"
    )]
    pub tools: HashMap<String, ToolConfig>,
    /// Installed skill references (empty = all skills available).
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub skills: Vec<String>,
    /// Explicitly disable all skills, overriding the empty-list = all-skills default.
    #[serde(default)]
    pub skills_disabled: bool,
    /// MCP server allowlist.
    ///
    /// - `[]` (empty / unset) → **no** MCP servers. The agent sees zero MCP
    ///   tools and the MCP server summary is omitted from its prompt. This is
    ///   a real allowlist, not a wildcard — an unconfigured agent must not
    ///   silently inherit every globally-connected server's tools (#5855).
    /// - `["*"]` → all connected MCP servers (explicit opt-in).
    /// - `["a", "b"]` → only servers `a` and `b`.
    ///
    /// Use [`Self::mcp_disabled`] to additionally guarantee no MCP tools even
    /// if `["*"]` or a non-empty list is set.
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub mcp_servers: Vec<String>,
    /// Channel allowlist — restricts which configured channels this agent can
    /// receive messages from. Uses the `channel_type` string (e.g. `"telegram"`,
    /// `"discord"`, `"slack"`). Empty = all channels (backward-compatible default).
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub channels: Vec<String>,
    /// Explicitly disable all MCP server tools for this agent. Mirrors
    /// `skills_disabled`. Since #5855, `mcp_servers = []` already means "no
    /// servers", so this flag is the belt-and-braces guarantee: it forces zero
    /// MCP tools even when `mcp_servers = ["*"]` or a non-empty allowlist is set.
    ///
    /// **Scope**: this flag hides MCP tools and the MCP server summary from
    /// *this agent's* LLM prompt only. MCP servers defined in `KernelConfig`
    /// still start globally if any other agent uses them — no server process
    /// is stopped or skipped.
    ///
    /// **Hot-reload**: takes effect on the next `available_tools()` call after
    /// the per-agent tools cache is evicted. `reload_agent_from_disk` (the
    /// file-watcher path) evicts it automatically, so toggling `mcp_disabled`
    /// in `agent.toml` at runtime takes effect without an agent respawn.
    #[serde(default)]
    pub mcp_disabled: bool,
    /// Custom metadata.
    #[serde(
        default,
        deserialize_with = "crate::serde_compat::map_lenient",
        serialize_with = "serialize_sorted_map"
    )]
    pub metadata: HashMap<String, serde_json::Value>,
    /// Tags for agent discovery and categorization.
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub tags: Vec<String>,
    /// Model routing configuration — auto-select models by complexity.
    #[serde(default)]
    pub routing: Option<ModelRoutingConfig>,
    /// Autonomous agent configuration — guardrails for 24/7 agents.
    #[serde(default)]
    pub autonomous: Option<AutonomousConfig>,
    /// Pinned model override (used in Stable mode).
    #[serde(default)]
    pub pinned_model: Option<String>,
    /// Agent workspace directory. Auto-created on spawn.
    /// Default: `{workspaces_dir}/{agent_name}-{agent_id_prefix}/`
    #[serde(default)]
    pub workspace: Option<PathBuf>,
    /// Whether to generate workspace identity files (SOUL.md, USER.md, etc.) on creation.
    #[serde(default = "default_true")]
    pub generate_identity_files: bool,
    /// Named shared workspaces this agent can access.
    ///
    /// Each entry maps a symbolic name to a directory path (relative to `workspaces_dir`)
    /// and an access mode. Multiple agents can declare the same path — they share the
    /// directory without identity-file collisions because identity files live in the
    /// agent's private home (`.identity/`), not in the shared workspace.
    ///
    /// ```toml
    /// [workspaces]
    /// library  = { path = "shared/library",  mode = "rw" }
    /// archive  = { path = "shared/archive",  mode = "r"  }
    /// ```
    #[serde(default, serialize_with = "serialize_sorted_map")]
    pub workspaces: HashMap<String, WorkspaceDecl>,
    /// Per-agent exec policy override. If None, uses global exec_policy.
    /// Accepts string shorthand ("allow", "deny", "full", "allowlist") or full table.
    #[serde(default, deserialize_with = "crate::serde_compat::exec_policy_lenient")]
    pub exec_policy: Option<crate::config::ExecPolicy>,
    /// Tool allowlist — only these tools are available (empty = all tools).
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub tool_allowlist: Vec<String>,
    /// Tool blocklist — these tools are excluded (applied after allowlist).
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub tool_blocklist: Vec<String>,
    /// Explicitly disable all tools, overriding profile / capability / filter expansion.
    #[serde(default)]
    pub tools_disabled: bool,
    /// Desired LLM response format (structured output).
    ///
    /// When set, the agent loop passes this to the LLM driver so the model
    /// returns output in the requested format (plain JSON or schema-constrained).
    #[serde(default)]
    pub response_format: Option<crate::config::ResponseFormat>,
    /// Whether this agent is enabled. Disabled agents are not spawned on startup.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Plugin allowlist — only these plugins are available (empty = all plugins).
    /// When set, only plugins whose names appear in this list will be loaded
    /// for this agent. When empty (default), all installed plugins are available.
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub allowed_plugins: Vec<String>,
    /// Whether this agent inherits context from the parent workflow when
    /// executed as a subagent. When true (default), previous step outputs
    /// are prepended to the prompt. Set to false to run steps in isolation.
    #[serde(default = "default_true")]
    pub inherit_parent_context: bool,
    /// Per-agent extended thinking configuration.
    /// Overrides the global `[thinking]` config when set.
    #[serde(default)]
    pub thinking: Option<crate::config::ThinkingConfig>,
    /// Per-agent context injections. Merged with global `session.context_injection`
    /// entries when a session starts. Agent-level injections are appended after
    /// global ones within each position group.
    #[serde(default)]
    pub context_injection: Vec<crate::config::ContextInjection>,
    /// Whether this agent was spawned by a Hand. Persisted in the manifest so
    /// it survives restarts without requiring tag-based detection.
    #[serde(default)]
    pub is_hand: bool,
    /// Web search augmentation mode — automatically search the web using the
    /// user's message and inject results into the LLM context before the call.
    /// Useful for models that don't support tool/function calling (e.g. Ollama).
    #[serde(default)]
    pub web_search_augmentation: WebSearchAugmentationMode,
    /// Whether this agent participates in background auto-dream consolidation.
    /// When true AND the global `[auto_dream] enabled = true` config is set,
    /// the scheduler periodically asks this agent to reflect on and
    /// consolidate its own memory. Off by default — opt-in per agent because
    /// consolidation costs tokens.
    #[serde(default)]
    pub auto_dream_enabled: bool,
    /// Optional override for `[auto_dream] min_hours`. When `Some`, this
    /// agent's time gate uses this value instead of the global setting —
    /// useful for heterogeneous fleets where a chatty agent wants shorter
    /// intervals and a quiet agent wants longer. `None` inherits the global.
    #[serde(default)]
    pub auto_dream_min_hours: Option<f64>,
    /// Optional override for `[auto_dream] min_sessions`. Same semantics as
    /// `auto_dream_min_hours`. `Some(0)` explicitly disables the session
    /// gate for this agent (still subject to time / lock gates).
    #[serde(default)]
    pub auto_dream_min_sessions: Option<u32>,
    /// Whether to surface tool execution progress (`🔧 tool_name`,
    /// `⚠️ tool_name failed`) inside the channel reply. When `true`
    /// (default), the streaming bridge injects short progress lines into
    /// the user-facing text so they can see what the agent is doing.
    /// Set to `false` for agents whose output should stay pristine —
    /// e.g. agents posting to public timelines, or agents whose responses
    /// are consumed by downstream parsers that would choke on the markers.
    #[serde(default = "default_true")]
    pub show_progress: bool,
    /// Whether background skill evolution review runs after each turn.
    /// Defaults to `true`. Set to `false` for A2A worker agents or any
    /// agent where responsiveness to triggers matters more than automatic
    /// skill distillation — skipping evolution means the agent never holds
    /// the background LLM budget or concurrency semaphore after a turn.
    #[serde(default = "default_true")]
    pub auto_evolve: bool,
    /// Per-agent channel behavior overrides (dm_policy, group_policy, etc.).
    /// When set, these take priority over the channel-level `ChannelOverrides`
    /// for this specific agent. Follows the same pattern as `exec_policy`.
    #[serde(default)]
    pub channel_overrides: Option<crate::config::ChannelOverrides>,
    /// Per-agent override for the message-history trim cap. When set,
    /// takes precedence over `KernelConfig.max_history_messages` and the
    /// compiled-in default (`agent_loop::history::DEFAULT_MAX_HISTORY_MESSAGES`).
    /// `None` means inherit from kernel config / default. Runtime clamps values
    /// below 4 up to the safe-trim floor and values above 500 down to the hard
    /// ceiling, emitting a `warn!` log with `agent`, `requested`, and `applied`.
    #[serde(default)]
    pub max_history_messages: Option<usize>,
    /// Trigger-dispatch-only: cap on concurrent invocations from the
    /// kernel's event-trigger fan-out (`TaskPosted` / `MessageReceived`
    /// / …). Channel messages, cron jobs, and `agent_send` are NOT
    /// throttled by this knob — they continue to serialize at the
    /// existing per-agent / per-session locks inside `send_message_full`.
    /// Despite the unqualified field name, the scope is intentionally
    /// narrow.
    ///
    /// `None` means inherit from `KernelConfig.queue.concurrency.default_per_agent`
    /// (today: 1). `Some(1)` is identical to the legacy per-agent
    /// serialization behavior. `Some(0)` is treated as `Some(1)` (the
    /// resolver floors at 1 — `0` would deadlock the agent).
    ///
    /// Concurrent fires only make sense when each fire runs in its own
    /// session, so caps `> 1` require `session_mode = "new"` on the
    /// **manifest** (per-trigger `session_mode` overrides do NOT unlock
    /// the cap — the per-agent semaphore is sized once from the
    /// manifest default). `persistent` + cap `> 1` is auto-clamped to
    /// `1` with a `WARN` log; parallel writes to a single persistent
    /// session's history are undefined.
    ///
    /// Hot-reload: the per-agent semaphore is sized on first dispatch
    /// and is NOT invalidated by `manifest_swap`. To pick up a new cap
    /// the agent must be killed and respawned (or the daemon restarted);
    /// an in-place activate / status flip silently retains the old
    /// capacity.
    #[serde(default)]
    pub max_concurrent_invocations: Option<u32>,
    /// Per-agent override for the built-in Task Board assignee wake (issue #6728).
    /// `None` inherits `KernelConfig.task_board.assignee_wake`.
    ///
    /// `Some(false)` is the only way to suppress the built-in wake for this agent: the absence of a stored trigger, or a stored trigger that is disabled or fire-exhausted, deliberately does **not** suppress it — treating a dead record as suppression is what let an addressed task sit `pending` indefinitely with nothing in the log.
    ///
    /// Set this when something other than the agent itself drains the board on its behalf (an external claimer against the HTTP claim route, or a human triaging by hand) and an autonomous wake would race it.
    #[serde(default)]
    pub assignee_wake: Option<bool>,
    /// If true, the agent's `context.md` is read once at session start and
    /// reused. Default is `false`: the runtime re-reads `context.md` before
    /// every turn so external writers (cron jobs, integrations) reach the LLM
    /// on the next message.
    #[serde(default)]
    pub cache_context: bool,
    /// Per-agent tool-execution backend override (#3332).
    ///
    /// Resolution order: this field > `KernelConfig.tool_exec.kind` >
    /// compiled-in default (`local`). The backend selected here is used
    /// for shell / docker_exec / tool process spawns originating from
    /// this agent. Setting this to `ssh` or `daytona` requires the
    /// matching subtable in `config.toml: [tool_exec.ssh]` /
    /// `[tool_exec.daytona]` so the runtime knows where to dispatch.
    /// `None` means inherit from kernel config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_exec_backend: Option<crate::tool_exec::BackendKind>,
    /// Skill workshop (#3328): passive after-turn capture of reusable
    /// workflows from successful interactions. Default disabled — opt-in
    /// per agent via `[skill_workshop]` in `agent.toml`.
    #[serde(default)]
    pub skill_workshop: SkillWorkshopConfig,
    /// Per-agent override for the kernel-global `[proactive_memory]`
    /// policy (#4870). Each field of
    /// [`crate::memory::ProactiveMemoryOverrides`] is an `Option<bool>`
    /// that, when set, supersedes the matching field in
    /// `KernelConfig.proactive_memory` for this agent only. Default is
    /// all-`None` (inherit global). Boot caveat: the global
    /// `proactive_memory.enabled = false` still short-circuits store
    /// construction, so this knob is primarily a per-agent opt-out
    /// vector — see the struct doc for details.
    #[serde(default)]
    pub proactive_memory: crate::memory::ProactiveMemoryOverrides,
    /// Per-agent override for the kernel-global `[compaction]` policy
    /// (#4976). Each field of [`CompactionOverrides`] is an `Option`
    /// that, when set, supersedes the matching field in
    /// `KernelConfig.compaction` for this agent only. Default `None`
    /// means inherit global for every field.
    ///
    /// Use case: a chat agent with short exchanges wants aggressive
    /// pruning (low `keep_recent`), while a workflow orchestrator with
    /// long multi-tool sessions wants high `keep_recent` and a larger
    /// summary budget. The global config can no longer be one-size-
    /// fits-all once both agents share a daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<CompactionOverrides>,
    /// Per-agent override for the kernel-global `[context_engine]`
    /// selection (#6264). When `Some(_)`, this agent's context engine
    /// (memory recall, prompt assembly, compaction wrapping) is built
    /// from this manifest config instead of `KernelConfig.context_engine`.
    /// `None` (the default) inherits the kernel-global engine.
    ///
    /// Resolution order — identical in shape to `compaction` /
    /// `proactive_memory` / `skill_workshop` (#5476):
    /// 1. this field (`agent.toml` `[context_engine]`, or `HAND.toml`
    ///    `[agents.<name>.context_engine]`) — when `Some(_)`
    /// 2. `config.toml` `[context_engine]` — kernel-global default
    /// 3. compiled-in `ContextEngineTomlConfig::default()` ("default" engine)
    ///
    /// Use case: one agent runs a `sidecar` recall engine while the rest
    /// of the daemon stays on the default in-process engine, without
    /// forcing every agent onto the heavier path. Like
    /// `tool_exec_backend`, a manifest change is picked up on respawn —
    /// the engine is built lazily per resolved config and cached for the
    /// process lifetime (#6264).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_engine: Option<crate::config::ContextEngineTomlConfig>,
    /// Per-agent override for the kernel-global `[rl_export]` toggle
    /// (#3331). When `enabled` is `Some`, it supersedes
    /// `KernelConfig.rl_export.enabled` for this agent only. `None`
    /// (the default) inherits the global. The export **target** itself
    /// is not overridable per-agent — only whether this agent
    /// participates — so a single deployment exports every opted-in
    /// agent's trajectories to one configured upstream.
    #[serde(default)]
    pub rl_export: RlExportOverride,
    /// Declarative event triggers (#5014) — symmetric to runtime
    /// triggers created via `POST /api/triggers`. On agent spawn or
    /// reload the kernel reconciles this list against the existing
    /// `trigger_jobs.json` store: missing entries are created,
    /// matching entries are left alone, and entries whose
    /// configuration drifted (prompt template, max_fires,
    /// cooldown_secs, session_mode, target_agent, workflow_id,
    /// enabled) are updated in place — TOML wins. Triggers created via
    /// API / CLI are NOT touched unless `reconcile_orphans = "delete"`
    /// is set explicitly.
    ///
    /// Empty list (the default) means "no declarative triggers";
    /// runtime triggers continue to work unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<ManifestTrigger>,
    /// Policy for runtime triggers that are owned by this agent but
    /// have no matching entry in `triggers` (#5014). See
    /// [`OrphanPolicy`] for the three options. Default is `Keep` —
    /// the conservative path that never deletes a runtime-only trigger
    /// silently. Set to `Delete` to make `agent.toml` the canonical
    /// source of truth.
    #[serde(default)]
    pub reconcile_orphans: OrphanPolicy,
    /// Async task tracker (#4983) per-agent settings. Controls how
    /// long the agent is willing to wait on a `workflow_start`
    /// (and, later, `agent_send_async` / external-webhook) operation
    /// before the kernel cancels it on the agent's behalf, and
    /// whether a timeout cancellation surfaces as a synthetic
    /// `TaskCompletionEvent` in the agent's session (so the agent
    /// can apologise to the user / retry / escalate) or is silently
    /// dropped.
    ///
    /// Defaults are conservative: no global timeout, notification
    /// on timeout = `true`. Step-1 / step-2 design decision: timeout
    /// ownership stays with the agent that spawned the task — the
    /// kernel does not impose a hard ceiling.
    #[serde(default)]
    pub async_tasks: AsyncTasksConfig,
}

/// Per-agent override for the kernel-global `[compaction]` configuration
/// (#4976). Mirrors the user-facing fields of
/// [`crate::config::CompactionTomlConfig`] as `Option<_>` so a manifest
/// can override individual knobs while inheriting the rest from
/// `KernelConfig.compaction`.
///
/// Internal algorithmic knobs (`base_chunk_ratio`, `safety_margin`,
/// `summarization_overhead_tokens`, …) live only on the runtime
/// `CompactionConfig` and are intentionally not exposed here — they are
/// implementation details of the summarisation algorithm, not policy.
///
/// Resolution order at compaction time:
/// 1. agent.toml `[compaction]` field (this struct) — when `Some(_)`
/// 2. config.toml `[compaction]` — global default
/// 3. compiled-in defaults inside `CompactionTomlConfig::default()`
///
/// Example in `agent.toml` (all fields optional):
/// ```toml
/// [compaction]
/// max_summary_tokens = 8192
/// keep_recent = 20
/// threshold_messages = 50
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct CompactionOverrides {
    /// Override `threshold_messages` — message count that triggers compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_messages: Option<usize>,
    /// Override `keep_recent` — recent messages preserved verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_recent: Option<usize>,
    /// Override `max_summary_tokens` — token budget for the summary output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_summary_tokens: Option<usize>,
    /// Override `token_threshold_ratio` — fraction of the model's
    /// context window that triggers token-based compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_threshold_ratio: Option<f64>,
    /// Override `max_chunk_chars` — maximum chars per summarisation chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chunk_chars: Option<usize>,
    /// Override `max_retries` — max retry attempts for LLM summarisation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    /// Override `aggregate_developer_loops` — collapse consecutive developer-tool loops during compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate_developer_loops: Option<bool>,
    /// Override `max_loop_steps_before_aggregate` — min consecutive developer-tool steps before aggregation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_loop_steps_before_aggregate: Option<u32>,
    /// Override `strip_reasoning_after_turns` — strip reasoning from assistant messages older than N turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_reasoning_after_turns: Option<u32>,
}

impl CompactionOverrides {
    /// Merge this per-agent override on top of the kernel-global
    /// `CompactionTomlConfig`. For each field, `Some(_)` on the override
    /// wins; `None` falls through to the global value.
    ///
    /// Returns a fresh `CompactionTomlConfig` — the global is not mutated,
    /// so different agents can produce different merged configs from the
    /// same global snapshot.
    pub fn resolve(
        &self,
        global: &crate::config::CompactionTomlConfig,
    ) -> crate::config::CompactionTomlConfig {
        // Clamp ratio overrides into a sane window. Values outside [0.0, 1.0]
        // either disable compaction (>1.0 → never triggers) or fire on every
        // message (≤0.0). Either way the operator typed a typo, not a real
        // policy — fall back to a clamped value rather than misbehaving.
        let token_threshold_ratio = self
            .token_threshold_ratio
            .map(|r| r.clamp(0.0, 1.0))
            .unwrap_or(global.token_threshold_ratio);
        crate::config::CompactionTomlConfig {
            threshold_messages: self.threshold_messages.unwrap_or(global.threshold_messages),
            keep_recent: self.keep_recent.unwrap_or(global.keep_recent),
            max_summary_tokens: self.max_summary_tokens.unwrap_or(global.max_summary_tokens),
            token_threshold_ratio,
            max_chunk_chars: self.max_chunk_chars.unwrap_or(global.max_chunk_chars),
            max_retries: self.max_retries.unwrap_or(global.max_retries),
            aggregate_developer_loops: self
                .aggregate_developer_loops
                .unwrap_or(global.aggregate_developer_loops),
            max_loop_steps_before_aggregate: self
                .max_loop_steps_before_aggregate
                .unwrap_or(global.max_loop_steps_before_aggregate),
            strip_reasoning_after_turns: self
                .strip_reasoning_after_turns
                .unwrap_or(global.strip_reasoning_after_turns),
        }
    }

    /// True when no field is set — equivalent to `Default::default()`.
    /// Call sites can use this to skip the resolve dance entirely for
    /// the common "no override" case.
    pub fn is_empty(&self) -> bool {
        self.threshold_messages.is_none()
            && self.keep_recent.is_none()
            && self.max_summary_tokens.is_none()
            && self.token_threshold_ratio.is_none()
            && self.max_chunk_chars.is_none()
            && self.max_retries.is_none()
            && self.aggregate_developer_loops.is_none()
            && self.max_loop_steps_before_aggregate.is_none()
            && self.strip_reasoning_after_turns.is_none()
    }
}

/// Access mode for a named workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceMode {
    /// Full read-write access (default).
    #[default]
    #[serde(alias = "rw", alias = "read-write")]
    ReadWrite,
    /// Read-only access — write tool calls are rejected by the kernel.
    #[serde(alias = "r", alias = "read", alias = "read-only")]
    ReadOnly,
}

/// Declaration of a named workspace in `agent.toml`.
///
/// Exactly one of `path` or `mount` must be set:
/// * `path` — relative to the configured `workspaces_dir`. The kernel
///   creates the directory if it does not exist. This is the original
///   shared-workspace mechanism and is the right choice for directories
///   that LibreFang owns.
/// * `mount` — an absolute path to a directory that already exists on
///   the host (e.g. an Obsidian vault). The kernel never creates the
///   target. The path must canonicalize to a prefix of one of the
///   `allowed_mount_roots` entries in `config.toml`; otherwise the
///   declaration is rejected at boot. See issue #3230.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WorkspaceDecl {
    /// Path relative to `workspaces_dir` (e.g. `"shared/library"`).
    /// Mutually exclusive with `mount`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Absolute path to an existing host directory (e.g. an Obsidian
    /// vault). Mutually exclusive with `path`. Must be whitelisted via
    /// `config.toml: allowed_mount_roots`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount: Option<PathBuf>,
    /// Access mode. Defaults to read-write.
    #[serde(default)]
    pub mode: WorkspaceMode,
}

impl WorkspaceDecl {
    /// Whether this declaration targets a directory outside `workspaces_dir`.
    /// External targets require an entry in `config.toml: allowed_mount_roots`.
    pub fn is_external_mount(&self) -> bool {
        self.mount.is_some()
    }
}

fn default_true() -> bool {
    true
}

impl Default for AgentManifest {
    fn default() -> Self {
        Self {
            name: "unnamed".to_string(),
            version: crate::VERSION.to_string(),
            description: String::new(),
            author: String::new(),
            owner: None,
            source_template: None,
            module: "builtin:chat".to_string(),
            schedule: ScheduleMode::default(),
            session_mode: SessionMode::default(),
            model: ModelConfig::default(),
            fallback_models: None,
            resources: ResourceQuota::default(),
            priority: Priority::default(),
            capabilities: ManifestCapabilities::default(),
            profile: None,
            tools: HashMap::new(),
            skills: Vec::new(),
            skills_disabled: false,
            mcp_servers: Vec::new(),
            channels: Vec::new(),
            mcp_disabled: false,
            metadata: HashMap::new(),
            tags: Vec::new(),
            routing: None,
            autonomous: None,
            pinned_model: None,
            workspace: None,
            generate_identity_files: true,
            workspaces: HashMap::new(),
            exec_policy: None,
            tool_allowlist: Vec::new(),
            tool_blocklist: Vec::new(),
            tools_disabled: false,
            response_format: None,
            enabled: true,
            allowed_plugins: Vec::new(),
            inherit_parent_context: true,
            thinking: None,
            context_injection: Vec::new(),
            is_hand: false,
            web_search_augmentation: WebSearchAugmentationMode::default(),
            auto_dream_enabled: false,
            auto_dream_min_hours: None,
            auto_dream_min_sessions: None,
            show_progress: true,
            auto_evolve: true,
            max_concurrent_invocations: None,
            assignee_wake: None,
            channel_overrides: None,
            max_history_messages: None,
            cache_context: false,
            tool_exec_backend: None,
            skill_workshop: SkillWorkshopConfig::default(),
            proactive_memory: crate::memory::ProactiveMemoryOverrides::default(),
            rl_export: RlExportOverride::default(),
            compaction: None,
            context_engine: None,
            triggers: Vec::new(),
            reconcile_orphans: OrphanPolicy::default(),
            async_tasks: AsyncTasksConfig::default(),
        }
    }
}

/// Per-agent async-task tracker settings (#4983).
///
/// Lives on `AgentManifest.async_tasks`, deserialised from the
/// `[async_tasks]` table in `agent.toml`. Both fields default to the
/// safest values: no timeout (the agent's spawn caller passes the
/// deadline if one is needed) and notify-on-timeout enabled (so a
/// timeout cancellation surfaces in the session rather than being
/// silently dropped).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AsyncTasksConfig {
    /// Default wall-clock timeout in seconds applied to async tasks
    /// the agent spawns when its own call site does not pass an
    /// explicit deadline. `None` means no kernel-imposed default —
    /// the task runs until the underlying executor (workflow engine,
    /// peer agent) returns. This default matches the step-1
    /// "timeout ownership is agent-side" decision.
    ///
    /// Operators that want a safety net on a chatty agent can set
    /// e.g. `default_timeout_secs = 600` to make sure no async task
    /// silently hangs forever.
    pub default_timeout_secs: Option<u64>,
    /// Whether to inject a synthetic `TaskCompletionEvent`
    /// (with `TaskStatus::Failed("timeout after Ns")`) into the
    /// originating session when a task hits the timeout above.
    /// Default `true`: timeouts are user-visible so the agent can
    /// react (apologise, retry, escalate). Setting to `false`
    /// drops the event silently — operationally meaningful only
    /// for batch agents whose sessions are never read by a human.
    pub notify_on_timeout: bool,
}

impl Default for AsyncTasksConfig {
    fn default() -> Self {
        Self {
            default_timeout_secs: None,
            notify_on_timeout: true,
        }
    }
}

/// Capability declarations in a manifest (human-readable TOML format).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ManifestCapabilities {
    /// Allowed network hosts (e.g., ["api.anthropic.com:443"]).
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub network: Vec<String>,
    /// Allowed tool IDs.
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub tools: Vec<String>,
    /// Memory read scopes, or `None` when the manifest never mentioned the key.
    ///
    /// The distinction is load-bearing (#7605).
    /// Everywhere else in a manifest an empty list reads as "undeclared, therefore unrestricted" — `capabilities.tools = []` grants every tool — so an operator who writes `memory_read = []` to lock an agent out of memory gets the opposite of what they typed.
    /// Keeping the tri-state lets `memory_read = []` mean "declared, and it grants nothing" while an absent key keeps the historical open default for the many manifests that never had a `[capabilities]` block.
    ///
    /// Read it through [`ManifestCapabilities::allows_own_memory_read`] rather than matching on the `Option` at call sites.
    #[serde(
        default,
        deserialize_with = "crate::serde_compat::option_vec_lenient_deny",
        skip_serializing_if = "Option::is_none"
    )]
    pub memory_read: Option<Vec<String>>,
    /// Memory write scopes, or `None` when the manifest never mentioned the key.
    /// See [`Self::memory_read`] for why this is an `Option` and not a plain `Vec`.
    #[serde(
        default,
        deserialize_with = "crate::serde_compat::option_vec_lenient_deny",
        skip_serializing_if = "Option::is_none"
    )]
    pub memory_write: Option<Vec<String>>,
    /// Whether this agent can spawn sub-agents.
    pub agent_spawn: bool,
    /// Agent message patterns (e.g., ["*"] or ["agent-name"]).
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub agent_message: Vec<String>,
    /// Allowed shell commands.
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub shell: Vec<String>,
    /// Whether this agent can discover remote agents via OFP.
    pub ofp_discover: bool,
    /// Allowed OFP peer patterns.
    #[serde(default, deserialize_with = "crate::serde_compat::vec_lenient")]
    pub ofp_connect: Vec<String>,
    /// Per-agent media capability routing — the same keys the kernel-global
    /// `[capabilities]` block in `config.toml` accepts, flattened into this
    /// block so `agent.toml` spells it identically:
    ///
    /// ```toml
    /// [capabilities]
    /// tools = ["*"]
    /// image_understanding = "openai/gpt-4o"   # this agent's model can't see
    /// ```
    ///
    /// Absent keys inherit the global block (see
    /// [`crate::media::MediaConfig::with_capability_routing`]); the whole
    /// struct defaulting to empty is what "inherit everything" looks like on
    /// disk.
    #[serde(flatten)]
    pub routing: crate::media::CapabilityRouting,
}

impl ManifestCapabilities {
    /// Whether this manifest permits reading the agent's own semantic-memory store (#7605).
    ///
    /// `None` — the manifest never declared `memory_read` — is permissive, matching how every other capability list in a manifest reads when absent.
    /// A declared list must contain a scope that covers the store; `memory_read = []` therefore denies, which is the whole point of keeping the tri-state.
    ///
    /// This governs the **automatic** recall path.
    /// The `memory_semantic_*` tool gate (#7808) answers the same question from the kernel-resolved `Capability::MemoryRead` list, where the declared-empty case has already collapsed into "no entries" and stays open for backwards compatibility.
    pub fn allows_own_memory_read(&self) -> bool {
        scope_list_covers_own_memory(self.memory_read.as_deref())
    }

    /// Whether this manifest permits writing the agent's own semantic-memory store (#7605).
    /// See [`Self::allows_own_memory_read`]; `memory_write = []` blocks automatic memorization.
    pub fn allows_own_memory_write(&self) -> bool {
        scope_list_covers_own_memory(self.memory_write.as_deref())
    }
}

fn scope_list_covers_own_memory(scopes: Option<&[String]>) -> bool {
    match scopes {
        None => true,
        Some(scopes) => scopes
            .iter()
            .any(|s| crate::capability::scope_covers_own_memory(s)),
    }
}

/// Per-agent override for the kernel-global `[rl_export]` policy (#3331).
///
/// Only the participation toggle is overridable per-agent; the export
/// destination is a deployment-wide concern that stays on
/// `KernelConfig.rl_export.target`. `enabled = Some(false)` opts a single
/// agent out of an otherwise-global export; `Some(true)` opts one agent in
/// when the global default is off. `None` (the default) inherits the
/// global toggle.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RlExportOverride {
    /// Override the master `[rl_export] enabled` switch for this agent.
    /// `None` inherits the kernel-global value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Skill workshop configuration (#3328).
///
/// Controls passive, after-turn capture of reusable workflows from
/// successful interactions. When the user spends multiple turns teaching
/// the agent a multi-step workflow, the workshop detects the teaching
/// signal (`from now on, always X` / `no, do it like Y` / repeated tool
/// patterns) and stores a draft skill in
/// `~/.librefang/skills/pending/<agent_id>/<uuid>.toml` for review.
///
/// **Default on with the conservative knob set** (`enabled=true`,
/// `auto_capture=true`, `review_mode="heuristic"` so no LLM call,
/// `approval_policy="pending"` so no auto-promote, `max_pending=20`).
/// Candidates land in `pending/` and wait for human review via
/// `librefang skill pending approve <id>` (CLI) or the Skills page
/// (dashboard). With `approval_policy = "auto"`, the workshop still
/// writes the candidate to `pending/` first — for the audit trail and
/// to give the prompt-injection scan a place to fail loudly — and then
/// promotes it through `evolution::create_skill` and removes the
/// pending file. Either way the active skill goes through the same
/// `SkillVerifier::scan_prompt_content` gate that guards marketplace
/// skills.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillWorkshopConfig {
    /// Master switch. When `false`, the after-turn hook is a no-op for
    /// this agent (no scanning, no LLM call, no disk write).
    pub enabled: bool,
    /// When `true`, the after-turn hook runs the heuristic / LLM
    /// capture pass. When `false`, the hook short-circuits before
    /// scanning, so no new candidates are produced — the
    /// approval-side CLI / dashboard / API still work over whatever
    /// is already in `pending/`. Independent of `enabled` so an
    /// operator can pause capture on a single agent during a busy
    /// session without flipping the master switch.
    pub auto_capture: bool,
    /// What the workshop does with a positively-classified candidate.
    pub approval_policy: ApprovalPolicy,
    /// How candidates are classified.
    pub review_mode: ReviewMode,
    /// Maximum number of pending candidates retained per agent. When the
    /// limit is reached, the oldest candidate (by `captured_at`) is
    /// deleted before the new one is written. Set to `0` to skip the
    /// disk write entirely (the scanner still runs; if you want to
    /// skip the scan as well, use `auto_capture = false`).
    pub max_pending: u32,
    /// Optional time-to-live for pending candidates, in days. When set
    /// to `Some(n)` with `n > 0`, `save_candidate` prunes any pending
    /// candidate whose `captured_at` is older than `n` days before
    /// writing the new one — bounds the worst case where a user opts
    /// in but never reviews the pending tree. `None` (default) and
    /// `Some(0)` both keep the historical behaviour: candidates only
    /// age out when the per-agent `max_pending` cap evicts them by
    /// LRU. `Some(0)` is treated as "disabled" rather than "expire
    /// everything" because the latter would be a footgun for an
    /// operator who configured zero expecting the disabled meaning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_pending_age_days: Option<u32>,
    /// How background skill evolution (`auto_evolve` / `background_skill_review`)
    /// routes its mutations.
    ///
    /// - [`EvolutionMode::Free`] (default) preserves today's behavior: a
    ///   `create` goes to the pending queue (#5800) while an `update` / `patch`
    ///   to an already-approved skill applies directly.
    /// - [`EvolutionMode::Controlled`] sends *every* mutation — create, update,
    ///   and patch — to the pending queue so a human approves each one. The
    ///   update/patch then crosses the same `SkillVerifier` prompt-injection
    ///   scan that `save_candidate` runs for creates (#5844).
    ///
    /// Per-agent only: lives in `agent.toml` / `HAND.toml [agents.<name>]`,
    /// never `config.toml` (#5476).
    #[serde(default)]
    pub evolution_mode: EvolutionMode,
}

impl Default for SkillWorkshopConfig {
    fn default() -> Self {
        // Default-OFF — opt-in per the original #3328 acceptance
        // criteria. Operators who want the workshop set
        // `[skill_workshop] enabled = true` in `agent.toml`. The
        // remaining knobs document the conservative shape the
        // workshop takes once it IS turned on: heuristic-only review
        // (no LLM cost), pending policy (every candidate waits for
        // human approve / reject), 20-candidate cap.
        Self {
            enabled: false,
            auto_capture: true,
            approval_policy: ApprovalPolicy::Pending,
            review_mode: ReviewMode::Heuristic,
            max_pending: 20,
            // No TTL by default — the cap is the only aging mechanism
            // unless the operator opts in.
            max_pending_age_days: None,
            // `free` preserves today's behavior: creates queue (#5800),
            // updates/patches apply directly. Opt into `controlled` to
            // route every mutation through the pending queue (#5844).
            evolution_mode: EvolutionMode::Free,
        }
    }
}

/// How background skill evolution routes its mutations (#5819 / #5844).
///
/// Resolved per-agent from `SkillWorkshopConfig::evolution_mode` (set in
/// `agent.toml` / `HAND.toml [agents.<name>]`, never `config.toml` — #5476).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvolutionMode {
    /// Default — preserves today's behavior. A reviewer `create` is routed
    /// to the pending queue (#5800); an `update` / `patch` to an existing,
    /// already-approved skill applies directly via `evolution::update_skill`
    /// / `patch_skill`.
    #[default]
    Free,
    /// Every **background** (`auto_evolve` / `background_skill_review`)
    /// mutation — create, update, and patch — is routed to the pending queue
    /// for explicit human approval; updates/patches cross the same
    /// `SkillVerifier` prompt-injection scan creates already do (#5844).
    ///
    /// Scope is the background reviewer path (`resolve_evolution_mode`) only.
    /// An agent's own explicit `skill_evolve_*` tool calls are a deliberate
    /// surface and still apply directly — exactly as `skill_evolve_create`
    /// always has — so this is not a blanket registry-write lock.
    Controlled,
}

/// What happens to a positively-classified skill workshop candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalPolicy {
    /// Default. Write the candidate to
    /// `~/.librefang/skills/pending/<agent_id>/<uuid>.toml`. The skill
    /// is not loaded into the active registry until a user approves it.
    #[default]
    Pending,
    /// Bypass review — write directly to `~/.librefang/skills/active/`
    /// and reload the skill registry. The same prompt-injection scan
    /// that gates marketplace skills still applies. Intended for trust-
    /// established power-user setups; do not enable on shared accounts.
    Auto,
}

/// How a skill workshop candidate is classified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMode {
    /// Cheap pattern match only — no LLM call, no token spend.
    #[default]
    Heuristic,
    /// Heuristic gate first; only candidates that pass the heuristic
    /// are forwarded to a cheap auxiliary LLM
    /// (`AuxTask::SkillWorkshopReview`) for confirmation and
    /// refinement. The LLM may reject a candidate that the heuristic
    /// accepted, but it cannot resurrect one the heuristic dropped —
    /// keeps the LLM call rate bounded by the heuristic's hit rate.
    /// `both` from openclaw's vocabulary is accepted as an alias and
    /// is functionally identical: a parallel "run both gates
    /// independently and union accepts" mode would require feeding
    /// the LLM raw turn text without a heuristic seed and is
    /// out-of-scope for the current pipeline.
    #[serde(
        alias = "threshold-llm",
        alias = "threshold_llm",
        alias = "both",
        alias = "Both"
    )]
    ThresholdLlm,
    /// Run the heuristic scanners but drop every hit before writing
    /// to disk. No new candidates are produced. Use `auto_capture =
    /// false` instead if you want to also skip the regex scan; this
    /// variant exists for the test path that wants the scanner code
    /// exercised without polluting the pending tree.
    None,
}

/// Human-readable session label (e.g., "support inbox", "research").
/// Max 128 chars, alphanumeric + spaces + hyphens + underscores only.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct SessionLabel(String);

impl SessionLabel {
    /// Create a new validated session label.
    pub fn new(label: &str) -> Result<Self, crate::error::LibreFangError> {
        let trimmed = label.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return Err(crate::error::LibreFangError::InvalidInput(
                "Session label must be 1-128 chars".into(),
            ));
        }
        if !trimmed
            .chars()
            .all(|c| c.is_alphanumeric() || c == ' ' || c == '-' || c == '_')
        {
            return Err(crate::error::LibreFangError::InvalidInput(
                "Session label contains invalid chars".into(),
            ));
        }
        Ok(Self(trimmed.to_string()))
    }

    /// Get the label as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SessionLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// An agent's appearance — emoji, avatar, colour — as the registry stores it and the dashboard draws it.
///
/// Personality is deliberately not here (#8447).
/// It lives in the front matter of `{workspace}/.identity/IDENTITY.md`, the file the prompt injects, so a copy in the registry could only ever disagree with what the agent sees; see [`AgentPersonality`].
/// Rows persisted before that split still carry `archetype` / `vibe` / `greeting_style` keys, which deserialize fine and are ignored.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentIdentity {
    /// Single emoji character for quick visual identification.
    pub emoji: Option<String>,
    /// Avatar URL (http/https) or data URI.
    pub avatar_url: Option<String>,
    /// Hex color code (e.g., "#FF5C00") for UI accent.
    pub color: Option<String>,
}

/// An agent's personality: the keys of `{workspace}/.identity/IDENTITY.md`'s front matter that the identity PATCH routes write (#8447).
///
/// Unlike [`AgentIdentity`] this is not stored in the registry, because the file is injected into the system prompt and is therefore the only place a personality value has any effect.
/// `None` means "not provided" and leaves the file's current line alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentPersonality {
    /// Archetype: "researcher", "coder", "assistant", "writer", "devops", "support", "analyst".
    pub archetype: Option<String>,
    /// Personality vibe: "professional", "friendly", "technical", "creative", "concise", "mentor".
    pub vibe: Option<String>,
    /// Greeting style: "warm", "formal", "playful", "brief".
    pub greeting_style: Option<String>,
}

impl AgentPersonality {
    /// The provided fields as `(front-matter key, value)` pairs, always in the same order so the same request produces the same file.
    pub fn front_matter_fields(&self) -> Vec<(&'static str, &str)> {
        [
            ("archetype", &self.archetype),
            ("vibe", &self.vibe),
            ("greeting_style", &self.greeting_style),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.as_deref().map(|value| (key, value)))
        .collect()
    }

    /// The first provided field whose value contains a line break, which would smuggle a second key into the front matter.
    pub fn multiline_field(&self) -> Option<&'static str> {
        self.front_matter_fields()
            .into_iter()
            .find(|(_, value)| value.contains(['\n', '\r']))
            .map(|(key, _)| key)
    }
}

/// A registered agent entry in the kernel's registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentEntry {
    /// Unique agent ID.
    pub id: AgentId,
    /// Human-readable name.
    pub name: String,
    /// Full manifest.
    pub manifest: AgentManifest,
    /// Current lifecycle state.
    pub state: AgentState,
    /// Permission-based operational mode.
    #[serde(default)]
    pub mode: AgentMode,
    /// When the agent was created.
    pub created_at: DateTime<Utc>,
    /// When the agent was last active.
    pub last_active: DateTime<Utc>,
    /// Parent agent (if spawned by another agent).
    ///
    /// Persisted since schema v54 (#7930) as the `agents.parent_id` column.
    /// Read `None` together with [`Self::parent_unknown`]: `None` means "this agent has no parent" only when `parent_unknown` is `false`.
    pub parent: Option<AgentId>,
    /// Child agents spawned by this agent.
    ///
    /// **Derived, never stored.**
    /// There is no `children` column; the store reconstructs this from the `parent_id` of every other row (`WHERE parent_id = ?`, served by `idx_agents_parent_id`).
    /// Two stored copies of one relationship can disagree, and this pair already would have: `spawn_agent_inner` pushes onto the parent's in-memory list but persists only the child row.
    /// Sorted by agent id so the list is byte-identical across reloads (#3298).
    pub children: Vec<AgentId>,
    /// `true` when [`Self::parent`] is `None` because nothing was ever recorded, as opposed to because the agent genuinely has no parent.
    ///
    /// Set only by the store, and only for a row written before schema v54 (#7930) added `agents.parent_id`.
    /// Such a row has `parent_recorded = 0` and its lineage is unrecoverable — it must not be reported as a root agent, which is what a bare `parent: None` would imply.
    ///
    /// The polarity is deliberate.
    /// `false` (the `Default` / `#[serde(default)]` value) means "recorded and authoritative", which is correct for every entry built in memory by the kernel, since it knows the lineage it just assigned.
    /// A `parent_recorded`-style field would have defaulted to the unsafe answer and silently mislabelled live agents as unknown.
    #[serde(default)]
    pub parent_unknown: bool,
    /// Active session ID.
    pub session_id: SessionId,
    /// Original TOML manifest path, if this agent was spawned from disk.
    #[serde(default)]
    pub source_toml_path: Option<PathBuf>,
    /// Tags for categorization.
    pub tags: Vec<String>,
    /// Visual identity for dashboard display.
    #[serde(default)]
    pub identity: AgentIdentity,
    /// Whether onboarding (bootstrap) has been completed.
    #[serde(default)]
    pub onboarding_completed: bool,
    /// When onboarding was completed.
    #[serde(default)]
    pub onboarding_completed_at: Option<DateTime<Utc>>,
    /// Whether this agent was spawned by a Hand (true) or is a regular agent (false).
    #[serde(default)]
    pub is_hand: bool,

    // -----------------------------------------------------------------------
    // Session auto-reset state (mirrors hermes-agent SessionEntry flags)
    // -----------------------------------------------------------------------
    /// When `true`, the next call to `execute_llm_agent` will force a hard
    /// reset (cleared message history) before processing the message.
    /// The session_id is kept; only the stored messages are wiped.
    /// Set by operator action or stuck-loop recovery.  Takes priority over
    /// `resume_pending`.
    ///
    /// Named `force_session_wipe` (not `suspended`) to avoid confusion with
    /// `AgentState::Suspended` / `suspend_agent()`.
    #[serde(default)]
    pub force_session_wipe: bool,

    /// When `true`, the agent was interrupted by a restart/shutdown but
    /// recovery is expected.  Unlike `suspended`, the existing `session_id`
    /// is preserved and the agent continues on the same transcript.
    /// Cleared after the next successful turn.
    #[serde(default)]
    pub resume_pending: bool,

    /// The reason for the most recent automatic session reset, if any.
    /// `None` until the first auto-reset occurs.
    #[serde(default)]
    pub reset_reason: Option<crate::config::SessionResetReason>,

    /// Sticky flag: `true` once the agent has processed at least one real
    /// inbound message, channel event, or autonomous tick.
    ///
    /// Used by the heartbeat monitor (`crate::heartbeat::check_agents`) to
    /// distinguish agents that have genuinely been alive (and may now be
    /// hanging) from agents that were spawned but never received any work
    /// — the latter must not be flagged unresponsive, which would push them
    /// into a crash-recover loop (openfang #844).
    ///
    /// Replaces the older time-window heuristic
    /// (`last_active - created_at <= IDLE_GRACE_SECS`) which was fragile
    /// because administrative `set_state` / metadata writes also bump
    /// `last_active`. Bookkeeping bumps must NOT flip this flag — only
    /// real message-dispatch paths.
    #[serde(default)]
    pub has_processed_message: bool,
}

impl Default for AgentEntry {
    fn default() -> Self {
        let now = chrono::Utc::now();
        Self {
            id: AgentId::default(),
            name: String::new(),
            manifest: AgentManifest::default(),
            state: AgentState::Created,
            mode: AgentMode::default(),
            created_at: now,
            last_active: now,
            parent: None,
            children: Vec::new(),
            // `false` = "parent is recorded and authoritative".
            // Only the store's hydration path flips this, and only for a pre-v54 row (#7930).
            parent_unknown: false,
            session_id: SessionId::default(),
            source_toml_path: None,
            tags: Vec::new(),
            identity: AgentIdentity::default(),
            onboarding_completed: false,
            onboarding_completed_at: None,
            is_hand: false,
            force_session_wipe: false,
            resume_pending: false,
            reset_reason: None,
            has_processed_message: false,
        }
    }
}

/// A stored prompt version for an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptVersion {
    #[serde(default)]
    pub id: Uuid,
    #[serde(default)]
    pub agent_id: AgentId,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub content_hash: String,
    pub system_prompt: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub variables: Vec<String>,
    #[serde(default = "chrono::Utc::now")]
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub created_by: String,
    #[serde(default)]
    pub is_active: bool,
    pub description: Option<String>,
}

/// Success criteria for an A/B experiment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuccessCriteria {
    #[serde(default)]
    pub require_user_helpful: bool,
    #[serde(default)]
    pub require_no_tool_errors: bool,
    #[serde(default)]
    pub require_non_empty: bool,
    pub custom_min_score: Option<u8>,
}

impl Default for SuccessCriteria {
    fn default() -> Self {
        Self {
            require_user_helpful: true,
            require_no_tool_errors: true,
            require_non_empty: true,
            custom_min_score: None,
        }
    }
}

/// A/B experiment for prompt testing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptExperiment {
    #[serde(default)]
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub agent_id: AgentId,
    #[serde(default)]
    pub status: ExperimentStatus,
    #[serde(default)]
    pub traffic_split: Vec<u8>,
    #[serde(default)]
    pub success_criteria: SuccessCriteria,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    #[serde(default = "chrono::Utc::now")]
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub variants: Vec<ExperimentVariant>,
}

/// Variant within an experiment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExperimentVariant {
    #[serde(default)]
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub prompt_version_id: Uuid,
    pub description: Option<String>,
}

/// Experiment status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ExperimentStatus {
    #[default]
    Draft,
    Running,
    Paused,
    Completed,
}

/// Metrics per experiment variant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExperimentVariantMetrics {
    pub variant_id: Uuid,
    pub variant_name: String,
    pub total_requests: u64,
    pub successful_requests: u64,
    pub failed_requests: u64,
    pub success_rate: f64,
    pub avg_latency_ms: f64,
    pub avg_cost_usd: f64,
    pub total_cost_usd: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    // The dashboard's schedule-preservation reasoning cites this rejection:
    // an unknown key anywhere inside [schedule] is a document the daemon
    // refuses to load, so what the editor preserves there is never a field
    // it was reading — the slot exists for forward compatibility and the
    // editor's fidelity duty, not for config the daemon reads today. Pinned
    // here because the wording is load-bearing for that comment.
    #[test]
    fn schedule_variant_rejects_unknown_keys() {
        let err = toml::from_str::<AgentManifest>(
            "name = \"x\"\n\n[schedule.periodic]\ncron = \"0 9 * * *\"\nzz = 7\n",
        )
        .expect_err("an unknown key inside a schedule variant must be rejected");
        assert!(
            err.to_string()
                .contains("unexpected keys in table: zz, available keys: cron, peer_id"),
            "unexpected message: {err}"
        );
    }

    /// #8872: a loop schedule may name the sender its turns run as; the key is optional, blank means unset, and an absent one is not written back.
    #[test]
    fn schedule_owner_peer_id_parses_and_round_trips() {
        let m: AgentManifest = toml::from_str(
            "name = \"x\"\n\n[schedule.periodic]\ncron = \"0 9 * * *\"\npeer_id = \"tg-42\"\n",
        )
        .unwrap();
        assert_eq!(m.schedule.owner_peer_id(), Some("tg-42"));
        let back: AgentManifest = toml::from_str(&toml::to_string_pretty(&m).unwrap()).unwrap();
        assert_eq!(back.schedule, m.schedule);

        let m: AgentManifest = toml::from_str(
            "name = \"x\"\n\n[schedule.continuous]\ncheck_interval_secs = 60\npeer_id = \"  \"\n",
        )
        .unwrap();
        assert_eq!(m.schedule.owner_peer_id(), None, "blank is unset");

        let m: AgentManifest =
            toml::from_str("name = \"x\"\n\n[schedule.continuous]\ncheck_interval_secs = 60\n")
                .unwrap();
        assert_eq!(m.schedule.owner_peer_id(), None);
        assert!(
            !toml::to_string_pretty(&m).unwrap().contains("peer_id"),
            "an undeclared owner must not be written into agent.toml"
        );
        assert_eq!(
            ScheduleMode::Proactive { conditions: vec![] }.owner_peer_id(),
            None
        );
    }

    /// #8409 review: an `agent.toml` that declares a reserved sender key must
    /// not keep it — the kernel strips these before the runtime reads manifest
    /// metadata, so a forged `sender_channel = "webui"` plus a target's
    /// derivable `UserId` UUID cannot assume that user's policy. Remove the
    /// loop in `strip_reserved_sender_metadata` and this test fails.
    #[test]
    fn strip_reserved_sender_metadata_removes_forged_identity() {
        let mut metadata = HashMap::new();
        metadata.insert(
            "sender_channel".to_string(),
            serde_json::Value::String("webui".to_string()),
        );
        metadata.insert(
            "sender_user_id".to_string(),
            serde_json::Value::String(UserId::from_name("victim").to_string()),
        );
        metadata.insert(
            SENDER_ACCOUNT_ID_METADATA_KEY.to_string(),
            serde_json::Value::String("acct".to_string()),
        );
        // A non-reserved key is left alone.
        metadata.insert(
            "keep_me".to_string(),
            serde_json::Value::String("yes".to_string()),
        );

        strip_reserved_sender_metadata(&mut metadata);

        for key in RESERVED_SENDER_METADATA_KEYS {
            assert!(
                !metadata.contains_key(*key),
                "reserved sender key `{key}` survived the strip"
            );
        }
        assert_eq!(
            metadata.get("keep_me").and_then(|v| v.as_str()),
            Some("yes"),
            "the strip must only touch reserved sender keys"
        );
    }

    #[test]
    fn test_agent_id_uniqueness() {
        let id1 = AgentId::new();
        let id2 = AgentId::new();
        assert_ne!(id1, id2);
    }

    #[test]
    fn test_agent_id_display() {
        let id = AgentId::new();
        let display = format!("{}", id);
        assert!(!display.is_empty());
        assert_eq!(display.len(), 36); // UUID v4 string length
    }

    #[test]
    fn test_agent_id_from_hand_id_deterministic() {
        let a = AgentId::from_hand_id("browser");
        let b = AgentId::from_hand_id("browser");
        assert_eq!(a, b, "same hand_id must produce same AgentId");
    }

    #[test]
    fn test_agent_id_from_hand_id_differs_per_hand() {
        let a = AgentId::from_hand_id("browser");
        let b = AgentId::from_hand_id("coder");
        assert_ne!(a, b, "different hand_ids must produce different AgentIds");
    }

    #[test]
    fn test_agent_id_serialization() {
        let id = AgentId::new();
        let json = serde_json::to_string(&id).unwrap();
        let deserialized: AgentId = serde_json::from_str(&json).unwrap();
        assert_eq!(id, deserialized);
    }

    #[test]
    fn test_default_resource_quota() {
        let quota = ResourceQuota::default();
        assert_eq!(quota.max_memory_bytes, 256 * 1024 * 1024);
        assert_eq!(quota.max_cpu_time_ms, 30_000);
    }

    #[test]
    fn test_user_id_uniqueness() {
        let u1 = UserId::new();
        let u2 = UserId::new();
        assert_ne!(u1, u2);
    }

    #[test]
    fn test_user_id_roundtrip() {
        let u = UserId::new();
        let json = serde_json::to_string(&u).unwrap();
        let back: UserId = serde_json::from_str(&json).unwrap();
        assert_eq!(u, back);
    }

    #[test]
    fn test_user_id_from_name_is_stable() {
        // Same name → same id, across calls. This is the contract that lets
        // audit log entries survive daemon restarts.
        assert_eq!(UserId::from_name("Alice"), UserId::from_name("Alice"));
        assert_eq!(UserId::from_name(""), UserId::from_name(""));
    }

    #[test]
    fn test_user_id_from_name_differs_per_name() {
        assert_ne!(UserId::from_name("Alice"), UserId::from_name("Bob"));
        // Case-sensitive — caller controls normalization.
        assert_ne!(UserId::from_name("alice"), UserId::from_name("Alice"));
    }

    #[test]
    fn test_user_id_from_name_is_v5() {
        // UUID v5 (SHA-1 + namespace) — version nibble must be 5.
        let id = UserId::from_name("Alice");
        assert_eq!(id.0.get_version_num(), 5);
    }

    #[test]
    fn test_model_routing_config_defaults() {
        let cfg = ModelRoutingConfig::default();
        assert!(!cfg.simple_model.is_empty());
        assert!(cfg.simple_threshold < cfg.complex_threshold);
    }

    #[test]
    fn test_model_routing_config_serde() {
        let cfg = ModelRoutingConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let back: ModelRoutingConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.simple_model, cfg.simple_model);
    }

    #[test]
    fn test_autonomous_config_defaults() {
        let cfg = AutonomousConfig::default();
        assert_eq!(cfg.max_iterations, AutonomousConfig::DEFAULT_MAX_ITERATIONS);
        assert_eq!(cfg.max_restarts, 10);
        assert_eq!(cfg.heartbeat_interval_secs, 30);
        assert!(cfg.quiet_hours.is_none());
    }

    #[test]
    fn test_default_max_iterations_is_policy_constant() {
        // Tripwire: if anyone changes the policy cap, at least one test must
        // break so a second reviewer sees the intent.
        assert_eq!(AutonomousConfig::DEFAULT_MAX_ITERATIONS, 50);
    }

    #[test]
    fn test_autonomous_config_serde() {
        let cfg = AutonomousConfig {
            quiet_hours: Some("0 22 * * *".to_string()),
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AutonomousConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.quiet_hours, Some("0 22 * * *".to_string()));
    }

    #[test]
    fn test_manifest_with_routing_and_autonomous() {
        let manifest = AgentManifest {
            source_template: None,
            routing: Some(ModelRoutingConfig::default()),
            autonomous: Some(AutonomousConfig::default()),
            pinned_model: Some("sonnet".into()),
            ..Default::default()
        };
        let json = serde_json::to_string(&manifest).unwrap();
        let back: AgentManifest = serde_json::from_str(&json).unwrap();
        assert!(back.routing.is_some());
        assert!(back.autonomous.is_some());
        assert_eq!(back.pinned_model, Some("sonnet".to_string()));
    }

    #[test]
    fn test_agent_manifest_serialization() {
        let manifest = AgentManifest {
            name: "test-agent".to_string(),
            source_template: None,
            description: "A test agent".to_string(),
            author: "test".to_string(),
            module: "test.wasm".to_string(),
            tags: vec!["test".to_string()],
            ..Default::default()
        };
        let json = serde_json::to_string(&manifest).unwrap();
        let deserialized: AgentManifest = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.name, "test-agent");
        assert_eq!(deserialized.tags, vec!["test".to_string()]);
    }

    // ----- ToolProfile tests -----

    #[test]
    fn effective_burst_ratio_defaults_to_one_fifth() {
        let q = ResourceQuota::default();
        assert!((q.effective_burst_ratio(0.0) - 0.2).abs() < f32::EPSILON);
    }

    #[test]
    fn effective_burst_ratio_uses_global_default() {
        let q = ResourceQuota::default();
        assert!((q.effective_burst_ratio(0.5) - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn effective_burst_ratio_agent_overrides_global() {
        let q = ResourceQuota {
            burst_ratio: Some(0.3),
            ..Default::default()
        };
        assert!((q.effective_burst_ratio(0.8) - 0.3).abs() < f32::EPSILON);
    }

    #[test]
    fn effective_burst_ratio_clamps_below_minimum() {
        let q = ResourceQuota {
            burst_ratio: Some(0.0),
            ..Default::default()
        };
        assert!((q.effective_burst_ratio(0.0) - 0.01).abs() < f32::EPSILON);
    }

    #[test]
    fn effective_burst_ratio_clamps_above_one() {
        let q = ResourceQuota {
            burst_ratio: Some(2.5),
            ..Default::default()
        };
        assert!((q.effective_burst_ratio(0.0) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn effective_burst_ratio_nan_falls_back_to_default() {
        let q = ResourceQuota {
            burst_ratio: Some(f32::NAN),
            ..Default::default()
        };
        assert!((q.effective_burst_ratio(0.0) - 0.2).abs() < f32::EPSILON);
    }

    #[test]
    fn test_tool_profile_minimal() {
        let tools = ToolProfile::Minimal.tools();
        assert_eq!(tools, vec!["file_read", "file_list"]);
    }

    #[test]
    fn test_tool_profile_coding() {
        let tools = ToolProfile::Coding.tools();
        assert!(tools.contains(&"file_read".to_string()));
        assert!(tools.contains(&"shell_exec".to_string()));
        assert!(tools.contains(&"web_fetch".to_string()));
        assert_eq!(tools.len(), 5);
    }

    #[test]
    fn test_tool_profile_research() {
        let tools = ToolProfile::Research.tools();
        assert!(tools.contains(&"web_fetch".to_string()));
        assert!(tools.contains(&"web_search".to_string()));
        assert_eq!(tools.len(), 4);
    }

    #[test]
    fn test_tool_profile_messaging() {
        let tools = ToolProfile::Messaging.tools();
        assert!(tools.contains(&"agent_send".to_string()));
        assert!(tools.contains(&"channel_send".to_string()));
        assert!(tools.contains(&"memory_recall".to_string()));
        // Targeted delivery ships with the broadcast send (#7086).
        assert!(tools.contains(&"channel_dm".to_string()));
        // The roster read ships with the send (#7086).
        assert!(tools.contains(&"channel_members".to_string()));
        // An agent that may store a key may remove it again (#8910).
        assert!(tools.contains(&"memory_delete".to_string()));
        assert_eq!(tools.len(), 9);
    }

    #[test]
    fn test_tool_profile_automation() {
        let tools = ToolProfile::Automation.tools();
        assert!(tools.contains(&"channel_send".to_string()));
        assert!(tools.contains(&"channel_dm".to_string()));
        assert!(tools.contains(&"channel_members".to_string()));
        // An agent that may store a key may remove it again (#8910).
        assert!(tools.contains(&"memory_delete".to_string()));
        assert_eq!(tools.len(), 15);
    }

    #[test]
    fn test_tool_profile_full() {
        let tools = ToolProfile::Full.tools();
        assert_eq!(tools, vec!["*"]);
    }

    /// #7605: `memory_read = []` in `agent.toml` must be distinguishable from
    /// an absent key, or the operator's explicit lockout reads as the
    /// permissive default that every other capability list uses when missing.
    #[test]
    fn declared_empty_memory_scopes_deny_while_an_absent_key_stays_open() {
        let absent: ManifestCapabilities = toml::from_str("tools = []").expect("parse");
        assert_eq!(absent.memory_read, None);
        assert_eq!(absent.memory_write, None);
        assert!(
            absent.allows_own_memory_read(),
            "a manifest with no [capabilities] memory keys keeps the historical open default"
        );
        assert!(absent.allows_own_memory_write());

        let declared_empty: ManifestCapabilities =
            toml::from_str("memory_read = []\nmemory_write = []").expect("parse");
        assert_eq!(declared_empty.memory_read, Some(vec![]));
        assert!(
            !declared_empty.allows_own_memory_read(),
            "regression #7605: memory_read = [] must block automatic recall"
        );
        assert!(
            !declared_empty.allows_own_memory_write(),
            "regression #7605: memory_write = [] must block automatic memorization"
        );
    }

    /// A wrong-shaped memory scope (`memory_read = false`) used to deserialize to `None`, the unrestricted default — the opposite of what the operator wrote.
    /// It must deny instead, and a bare string must keep its single scope.
    #[test]
    fn wrong_shaped_memory_scopes_fail_closed() {
        let caps: ManifestCapabilities = toml::from_str(
            "memory_read = false
memory_write = 0",
        )
        .expect("parse");
        assert_eq!(caps.memory_read, Some(vec![]));
        assert!(!caps.allows_own_memory_read());
        assert!(!caps.allows_own_memory_write());

        let single: ManifestCapabilities =
            toml::from_str("memory_read = \"kv:*\"\ntools = \"web_fetch\"").expect("parse");
        assert_eq!(single.memory_read, Some(vec!["kv:*".to_string()]));
        assert!(!single.allows_own_memory_read());
        assert_eq!(single.tools, vec!["web_fetch".to_string()]);
    }

    #[test]
    fn declared_memory_scopes_are_matched_against_the_agents_own_store() {
        let wildcard: ManifestCapabilities =
            toml::from_str("memory_read = [\"*\"]\nmemory_write = [\"self.*\"]").expect("parse");
        assert!(wildcard.allows_own_memory_read());
        assert!(wildcard.allows_own_memory_write());

        // A grant that names an unrelated namespace is a declaration that
        // does not reach this store.
        let elsewhere: ManifestCapabilities =
            toml::from_str("memory_read = [\"kv:*\"]\nmemory_write = [\"kv:*\"]").expect("parse");
        assert!(!elsewhere.allows_own_memory_read());
        assert!(!elsewhere.allows_own_memory_write());

        let named: ManifestCapabilities =
            toml::from_str("memory_read = [\"proactive\"]").expect("parse");
        assert!(named.allows_own_memory_read());
    }

    /// The tri-state has to survive the msgpack / JSON round-trips a manifest
    /// takes through the session store and the REST layer: an undeclared list
    /// that came back as `Some([])` would silently switch memory off.
    #[test]
    fn undeclared_memory_scopes_survive_a_serde_roundtrip_as_undeclared() {
        let caps = ManifestCapabilities::default();
        let json = serde_json::to_string(&caps).expect("serialize");
        assert!(
            !json.contains("memory_read"),
            "an undeclared list must not be emitted, or reading it back would declare it: {json}"
        );
        let back: ManifestCapabilities = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.memory_read, None);
        assert!(back.allows_own_memory_read());

        let declared = ManifestCapabilities {
            memory_read: Some(vec![]),
            ..Default::default()
        };
        let json = serde_json::to_string(&declared).expect("serialize");
        let back: ManifestCapabilities = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.memory_read, Some(vec![]));
        assert!(!back.allows_own_memory_read());
    }

    #[test]
    fn test_tool_profile_implied_capabilities_coding() {
        let caps = ToolProfile::Coding.implied_capabilities();
        assert!(caps.network.contains(&"*".to_string())); // web_fetch
        assert!(caps.shell.contains(&"*".to_string())); // shell_exec
        assert!(!caps.agent_spawn); // no agent_* tools
        assert!(caps.agent_message.is_empty());
    }

    #[test]
    fn test_tool_profile_implied_capabilities_messaging() {
        let caps = ToolProfile::Messaging.implied_capabilities();
        assert!(caps.network.is_empty());
        assert!(caps.shell.is_empty());
        assert!(caps.agent_spawn);
        assert!(caps.agent_message.contains(&"*".to_string()));
        assert!(caps
            .memory_read
            .as_deref()
            .is_some_and(|r| r.contains(&"*".to_string())));
    }

    #[test]
    fn test_tool_profile_implied_capabilities_minimal() {
        let caps = ToolProfile::Minimal.implied_capabilities();
        assert!(caps.network.is_empty());
        assert!(caps.shell.is_empty());
        assert!(!caps.agent_spawn);
        assert_eq!(
            caps.memory_read.as_deref(),
            Some(&["self.*".to_string()][..])
        );
    }

    #[test]
    fn test_tool_profile_serde_roundtrip() {
        let profile = ToolProfile::Coding;
        let json = serde_json::to_string(&profile).unwrap();
        assert_eq!(json, "\"coding\"");
        let back: ToolProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ToolProfile::Coding);
    }

    // ----- AgentMode tests -----

    #[test]
    fn test_agent_mode_default() {
        assert_eq!(AgentMode::default(), AgentMode::Full);
    }

    #[test]
    fn test_agent_mode_observe_filters_all() {
        let tools = vec![
            ToolDefinition {
                name: "file_read".into(),
                description: String::new(),
                input_schema: serde_json::Value::Null,
            },
            ToolDefinition {
                name: "shell_exec".into(),
                description: String::new(),
                input_schema: serde_json::Value::Null,
            },
        ];
        let filtered = AgentMode::Observe.filter_tools(tools);
        assert!(filtered.is_empty());
    }

    #[test]
    fn test_agent_mode_assist_filters_write_tools() {
        let tools = vec![
            ToolDefinition {
                name: "file_read".into(),
                description: String::new(),
                input_schema: serde_json::Value::Null,
            },
            ToolDefinition {
                name: "file_write".into(),
                description: String::new(),
                input_schema: serde_json::Value::Null,
            },
            ToolDefinition {
                name: "shell_exec".into(),
                description: String::new(),
                input_schema: serde_json::Value::Null,
            },
            ToolDefinition {
                name: "web_fetch".into(),
                description: String::new(),
                input_schema: serde_json::Value::Null,
            },
            ToolDefinition {
                name: "memory_recall".into(),
                description: String::new(),
                input_schema: serde_json::Value::Null,
            },
        ];
        let filtered = AgentMode::Assist.filter_tools(tools);
        assert_eq!(filtered.len(), 3);
        let names: Vec<&str> = filtered.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"file_read"));
        assert!(names.contains(&"web_fetch"));
        assert!(names.contains(&"memory_recall"));
        assert!(!names.contains(&"file_write"));
        assert!(!names.contains(&"shell_exec"));
    }

    #[test]
    fn test_agent_mode_full_passes_all() {
        let tools = vec![
            ToolDefinition {
                name: "file_read".into(),
                description: String::new(),
                input_schema: serde_json::Value::Null,
            },
            ToolDefinition {
                name: "shell_exec".into(),
                description: String::new(),
                input_schema: serde_json::Value::Null,
            },
        ];
        let filtered = AgentMode::Full.filter_tools(tools);
        assert_eq!(filtered.len(), 2);
    }

    #[test]
    fn test_agent_mode_serde_roundtrip() {
        let mode = AgentMode::Assist;
        let json = serde_json::to_string(&mode).unwrap();
        assert_eq!(json, "\"assist\"");
        let back: AgentMode = serde_json::from_str(&json).unwrap();
        assert_eq!(back, AgentMode::Assist);
    }

    // ----- FallbackModel tests -----

    #[test]
    fn test_fallback_model_serde() {
        let fb = FallbackModel {
            provider: "groq".to_string(),
            model: "llama-3.3-70b".to_string(),
            api_key_env: Some("GROQ_API_KEY".to_string()),
            base_url: None,
            extra_params: std::collections::BTreeMap::new(),
        };
        let json = serde_json::to_string(&fb).unwrap();
        let back: FallbackModel = serde_json::from_str(&json).unwrap();
        assert_eq!(back.provider, "groq");
        assert_eq!(back.model, "llama-3.3-70b");
        assert_eq!(back.api_key_env, Some("GROQ_API_KEY".to_string()));
    }

    #[test]
    fn test_manifest_with_new_fields() {
        let manifest = AgentManifest {
            source_template: None,
            profile: Some(ToolProfile::Coding),
            fallback_models: Some(vec![FallbackModel {
                provider: "groq".to_string(),
                model: "llama-3.3-70b".to_string(),
                api_key_env: None,
                base_url: None,
                extra_params: std::collections::BTreeMap::new(),
            }]),
            ..Default::default()
        };
        let json = serde_json::to_string(&manifest).unwrap();
        let back: AgentManifest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.profile, Some(ToolProfile::Coding));
        assert_eq!(back.fallback_models.as_deref().map(|v| v.len()), Some(1));
    }

    // ----- fallback_models three-state TOML parse tests (#5112) -----

    #[test]
    fn test_fallback_models_absent_key_yields_none() {
        // A manifest TOML with NO `fallback_models` key at all must deserialize
        // to `None` (= inherit global fallback_providers chain).
        let toml_str = r#"
            name = "test-agent"
            [model]
            provider = "anthropic"
            model = "claude-3-haiku-20240307"
        "#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert!(
            manifest.fallback_models.is_none(),
            "absent fallback_models key must produce None, got: {:?}",
            manifest.fallback_models
        );
    }

    #[test]
    fn test_fallback_models_explicit_empty_yields_some_empty_and_roundtrips() {
        // `fallback_models = []` (inline TOML array syntax) must deserialize to
        // `Some(vec![])` — opting the agent out of the global fallback chain.
        // The roundtrip back to JSON must preserve `Some(vec![])` (i.e.
        // `skip_serializing_if = "Option::is_none"` must NOT drop it).
        let toml_str = r#"
            name = "test-agent"
            fallback_models = []
            [model]
            provider = "anthropic"
            model = "claude-3-haiku-20240307"
        "#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert!(
            manifest.fallback_models.as_ref().map(|v| v.is_empty()) == Some(true),
            "explicit fallback_models = [] must produce Some(vec![]), got: {:?}",
            manifest.fallback_models
        );

        // Round-trip: serialize to JSON then deserialize again.
        let json = serde_json::to_string(&manifest).unwrap();
        // Some(vec![]) serializes as `"fallback_models":[]` — the key must be present.
        assert!(
            json.contains("fallback_models"),
            "serialized JSON must contain the fallback_models key when Some(vec![]); json={json}"
        );
        let back: AgentManifest = serde_json::from_str(&json).unwrap();
        assert!(
            back.fallback_models.as_ref().map(|v| v.is_empty()) == Some(true),
            "roundtrip must preserve Some(vec![]), got: {:?}",
            back.fallback_models
        );
    }

    #[test]
    fn test_agent_entry_with_mode() {
        let entry = AgentEntry {
            id: AgentId::new(),
            name: "test".to_string(),
            manifest: AgentManifest::default(),
            state: AgentState::Running,
            mode: AgentMode::Assist,
            created_at: Utc::now(),
            last_active: Utc::now(),
            parent: None,
            children: vec![],
            session_id: SessionId::new(),
            source_toml_path: None,
            tags: vec![],
            identity: AgentIdentity::default(),
            onboarding_completed: false,
            onboarding_completed_at: None,
            is_hand: false,
            ..Default::default()
        };
        let json = serde_json::to_string(&entry).unwrap();
        let back: AgentEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back.mode, AgentMode::Assist);
    }

    #[test]
    fn test_agent_identity_default() {
        let id = AgentIdentity::default();
        assert!(id.emoji.is_none());
        assert!(id.avatar_url.is_none());
        assert!(id.color.is_none());
    }

    #[test]
    fn test_agent_identity_serde_roundtrip() {
        let id = AgentIdentity {
            emoji: Some("\u{1F916}".to_string()),
            avatar_url: Some("https://example.com/avatar.png".to_string()),
            color: Some("#FF5C00".to_string()),
        };
        let json = serde_json::to_string(&id).unwrap();
        let back: AgentIdentity = serde_json::from_str(&json).unwrap();
        assert_eq!(back.emoji, Some("\u{1F916}".to_string()));
        assert_eq!(back.color, Some("#FF5C00".to_string()));
    }

    /// A registry row persisted before #8447 still carries the three personality keys; it must load, keeping its appearance.
    #[test]
    fn test_agent_identity_ignores_legacy_personality_keys() {
        let id: AgentIdentity = serde_json::from_str(
            r##"{"emoji":"x","color":"#000000","archetype":"coder","vibe":"calm","greeting_style":"brief"}"##,
        )
        .unwrap();
        assert_eq!(id.emoji.as_deref(), Some("x"));
        assert_eq!(id.color.as_deref(), Some("#000000"));
    }

    #[test]
    fn test_agent_personality_front_matter_fields_are_ordered_and_skip_omitted() {
        let personality = AgentPersonality {
            greeting_style: Some("brief".to_string()),
            archetype: Some("coder".to_string()),
            vibe: None,
        };
        assert_eq!(
            personality.front_matter_fields(),
            vec![("archetype", "coder"), ("greeting_style", "brief")]
        );
        assert!(AgentPersonality::default().front_matter_fields().is_empty());
    }

    #[test]
    fn test_agent_personality_multiline_field() {
        let personality = AgentPersonality {
            vibe: Some("calm\r\nname: x".to_string()),
            ..AgentPersonality::default()
        };
        assert_eq!(personality.multiline_field(), Some("vibe"));
        assert_eq!(AgentPersonality::default().multiline_field(), None);
    }

    #[test]
    fn test_agent_identity_deserialize_missing_fields() {
        // AgentIdentity should deserialize from empty JSON thanks to #[serde(default)]
        let id: AgentIdentity = serde_json::from_str("{}").unwrap();
        assert!(id.emoji.is_none());
    }

    #[test]
    fn test_agent_entry_identity_in_serde() {
        let entry = AgentEntry {
            id: AgentId::new(),
            name: "bot".to_string(),
            manifest: AgentManifest::default(),
            state: AgentState::Running,
            mode: AgentMode::default(),
            created_at: Utc::now(),
            last_active: Utc::now(),
            parent: None,
            children: vec![],
            session_id: SessionId::new(),
            source_toml_path: None,
            tags: vec![],
            identity: AgentIdentity {
                emoji: Some("\u{1F525}".to_string()),
                avatar_url: None,
                color: Some("#00FF00".to_string()),
            },
            onboarding_completed: false,
            onboarding_completed_at: None,
            is_hand: false,
            ..Default::default()
        };
        let json = serde_json::to_string(&entry).unwrap();
        let back: AgentEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back.identity.emoji, Some("\u{1F525}".to_string()));
        assert_eq!(back.identity.color, Some("#00FF00".to_string()));
        assert!(back.identity.avatar_url.is_none());
    }

    // ----- SessionLabel tests -----

    #[test]
    fn test_session_label_valid() {
        let label = SessionLabel::new("support inbox").unwrap();
        assert_eq!(label.as_str(), "support inbox");
    }

    #[test]
    fn test_session_label_with_hyphens_underscores() {
        let label = SessionLabel::new("my-session_2024").unwrap();
        assert_eq!(label.as_str(), "my-session_2024");
    }

    #[test]
    fn test_session_label_trims_whitespace() {
        let label = SessionLabel::new("  research  ").unwrap();
        assert_eq!(label.as_str(), "research");
    }

    #[test]
    fn test_session_label_rejects_empty() {
        assert!(SessionLabel::new("").is_err());
        assert!(SessionLabel::new("   ").is_err());
    }

    #[test]
    fn test_session_label_rejects_too_long() {
        let long = "a".repeat(129);
        assert!(SessionLabel::new(&long).is_err());
    }

    #[test]
    fn test_session_label_rejects_special_chars() {
        assert!(SessionLabel::new("hello@world").is_err());
        assert!(SessionLabel::new("path/traversal").is_err());
        assert!(SessionLabel::new("<script>").is_err());
    }

    #[test]
    fn test_session_label_serde_roundtrip() {
        let label = SessionLabel::new("test label").unwrap();
        let json = serde_json::to_string(&label).unwrap();
        let back: SessionLabel = serde_json::from_str(&json).unwrap();
        assert_eq!(label, back);
    }

    // ----- generate_identity_files field tests -----

    #[test]
    fn test_manifest_generate_identity_files_default_true() {
        let manifest = AgentManifest::default();
        assert!(manifest.generate_identity_files);
    }

    #[test]
    fn test_manifest_generate_identity_files_serde() {
        let json = r#"{"name":"test","generate_identity_files":false}"#;
        let manifest: AgentManifest = serde_json::from_str(json).unwrap();
        assert!(!manifest.generate_identity_files);
    }

    #[test]
    fn test_manifest_generate_identity_files_defaults_on_missing() {
        let json = r#"{"name":"test"}"#;
        let manifest: AgentManifest = serde_json::from_str(json).unwrap();
        assert!(manifest.generate_identity_files);
    }

    // ----- ModelConfig alias tests -----

    #[test]
    fn test_model_config_name_alias_toml() {
        let toml_str = r#"
name = "llama-3.3-70b-versatile"
provider = "groq"
"#;
        let cfg: ModelConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.model, "llama-3.3-70b-versatile");
        assert_eq!(cfg.provider, "groq");
    }

    #[test]
    fn test_model_config_model_field_still_works() {
        let toml_str = r#"
model = "gpt-4o"
provider = "openai"
"#;
        let cfg: ModelConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.model, "gpt-4o");
        assert_eq!(cfg.provider, "openai");
    }

    // ----- Multi-line system_prompt TOML tests (wizard generateToml output) -----

    #[test]
    fn test_manifest_multiline_system_prompt_toml() {
        // This is the exact TOML format the dashboard wizard generateToml() now produces
        let toml_str = r#"
name = "brand-guardian"
module = "builtin:chat"

[model]
provider = "google"
model = "gemini-3-flash-preview"
system_prompt = """
You are Brand Guardian, an expert brand strategist.

Your Core Mission:
- Develop brand strategy including purpose, vision, mission, values
- Design complete visual identity systems
- Establish brand voice and messaging architecture

Critical Rules:
- Establish comprehensive brand foundation before tactical implementation
- Ensure all brand elements work as a cohesive system
"""
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert_eq!(manifest.name, "brand-guardian");
        assert_eq!(manifest.model.provider, "google");
        assert_eq!(manifest.model.model, "gemini-3-flash-preview");
        assert!(manifest.model.system_prompt.contains("Brand Guardian"));
        assert!(manifest.model.system_prompt.contains("Critical Rules:"));
        // Verify newlines are preserved
        assert!(manifest.model.system_prompt.contains('\n'));
    }

    #[test]
    fn test_manifest_multiline_system_prompt_with_quotes() {
        // System prompt containing double quotes (common in persona prompts)
        let toml_str = r#"
name = "test-agent"

[model]
provider = "groq"
model = "llama-3.3-70b-versatile"
system_prompt = """
You are a "helpful" assistant.
When users say "hello", respond warmly.
"""
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert!(manifest.model.system_prompt.contains("\"helpful\""));
        assert!(manifest.model.system_prompt.contains("\"hello\""));
    }

    #[test]
    fn test_manifest_multiline_system_prompt_with_code_blocks() {
        // System prompt containing markdown-style code blocks
        let toml_str = r#"
name = "coder"

[model]
provider = "deepseek"
model = "deepseek-chat"
system_prompt = """
You are a coding assistant.

Example output format:
```python
def hello():
    print("world")
```

Always use proper indentation.
"""
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert!(manifest.model.system_prompt.contains("```python"));
        assert!(manifest.model.system_prompt.contains("def hello()"));
    }

    #[test]
    fn test_manifest_single_line_system_prompt_still_works() {
        // Ensure the old single-line format still parses fine
        let toml_str = r#"
name = "simple"

[model]
provider = "groq"
model = "llama-3.3-70b-versatile"
system_prompt = "You are a helpful assistant."
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert_eq!(manifest.model.system_prompt, "You are a helpful assistant.");
    }

    #[test]
    fn test_manifest_wizard_custom_profile_with_capabilities() {
        // Full wizard output when profile=custom with capabilities block
        let toml_str = r#"
name = "brand-guardian"
module = "builtin:chat"

[model]
provider = "google"
model = "gemini-3-flash-preview"
system_prompt = """
You are Brand Guardian.
Protect brand consistency across all touchpoints.
"""

[capabilities]
memory_read = ["*"]
memory_write = ["self.*"]
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert_eq!(manifest.name, "brand-guardian");
        assert!(manifest.model.system_prompt.contains("Brand Guardian"));
        assert_eq!(
            manifest.capabilities.memory_read,
            Some(vec!["*".to_string()])
        );
        assert_eq!(
            manifest.capabilities.memory_write,
            Some(vec!["self.*".to_string()])
        );
    }

    /// The per-agent `[capabilities]` block carries both the historical tool /
    /// memory grants and the flattened media routing keys, and neither side
    /// may swallow the other. An unknown key must stay non-fatal — this block
    /// is hand-edited.
    #[test]
    fn test_manifest_capabilities_block_holds_grants_and_media_routing_together() {
        use crate::media::MediaCapability;

        let toml_str = r#"
name = "profesor"
module = "builtin:chat"

[capabilities]
tools = ["memory_recall", "web_fetch"]
memory_read = ["*"]
image_understanding = "openai/gpt-4o"
speech_to_text = { provider = "groq" }
some_future_key = "ignored"
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert_eq!(
            manifest.capabilities.tools,
            vec!["memory_recall".to_string(), "web_fetch".to_string()]
        );
        assert_eq!(
            manifest.capabilities.memory_read,
            Some(vec!["*".to_string()])
        );

        let vision = manifest
            .capabilities
            .routing
            .get(MediaCapability::ImageUnderstanding)
            .expect("vision routed");
        assert_eq!(vision.provider.as_deref(), Some("openai"));
        assert_eq!(vision.model.as_deref(), Some("gpt-4o"));

        let stt = manifest
            .capabilities
            .routing
            .get(MediaCapability::SpeechToText)
            .expect("stt routed");
        assert_eq!(stt.provider.as_deref(), Some("groq"));
        assert_eq!(stt.model, None);
    }

    /// A manifest that says nothing about media must produce an empty routing
    /// block — that is what inheriting resolves to at the merge step.
    #[test]
    fn test_manifest_capabilities_media_routing_defaults_to_inherit() {
        let manifest: AgentManifest =
            toml::from_str("name = \"plain\"\nmodule = \"builtin:chat\"\n").unwrap();
        assert!(manifest.capabilities.routing.is_empty());
    }

    #[test]
    fn test_manifest_allowed_plugins_default_empty() {
        let manifest = AgentManifest::default();
        assert!(manifest.allowed_plugins.is_empty());
    }

    #[test]
    fn test_manifest_allowed_plugins_from_toml() {
        let toml_str = r#"
name = "restricted-agent"
allowed_plugins = ["web-search", "code-exec"]

[model]
provider = "groq"
model = "llama-3.3-70b-versatile"
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert_eq!(manifest.name, "restricted-agent");
        assert_eq!(
            manifest.allowed_plugins,
            vec!["web-search".to_string(), "code-exec".to_string()]
        );
    }

    #[test]
    fn test_manifest_allowed_plugins_omitted_in_toml() {
        let toml_str = r#"
name = "unrestricted-agent"

[model]
provider = "groq"
model = "llama-3.3-70b-versatile"
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert!(manifest.allowed_plugins.is_empty());
    }

    #[test]
    fn test_manifest_allowed_plugins_roundtrip_json() {
        let manifest = AgentManifest {
            source_template: None,
            allowed_plugins: vec!["qdrant-recall".to_string(), "web-search".to_string()],
            ..Default::default()
        };
        let json = serde_json::to_string(&manifest).unwrap();
        let back: AgentManifest = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back.allowed_plugins,
            vec!["qdrant-recall".to_string(), "web-search".to_string()]
        );
    }

    #[test]
    fn test_manifest_thinking_config_default_is_none() {
        let manifest = AgentManifest::default();
        assert!(manifest.thinking.is_none());
    }

    #[test]
    fn test_manifest_thinking_config_roundtrip_json() {
        let manifest = AgentManifest {
            source_template: None,
            thinking: Some(crate::config::ThinkingConfig {
                budget_tokens: 5000,
                stream_thinking: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let json = serde_json::to_string(&manifest).unwrap();
        let back: AgentManifest = serde_json::from_str(&json).unwrap();
        let tc = back.thinking.unwrap();
        assert_eq!(tc.budget_tokens, 5000);
        assert!(tc.stream_thinking);
    }

    /// #8290: `top_k` / `min_p` / `repeat_penalty` in an agent's `[model]` table used to fall into the flattened `extra_params` map, the only place they could live.
    /// They now parse onto their typed fields, so an existing `agent.toml` migrates without an edit, and they survive both the TOML and the JSON (API) round trip.
    #[test]
    fn test_manifest_local_samplers_round_trip_on_typed_fields() {
        let toml_str = r#"
            name = "local"
            [model]
            provider = "ollama"
            model = "qwen3:8b"
            top_k = 40
            min_p = 0.05
            repeat_penalty = 1.1
            enable_memory = true
        "#;
        let manifest: AgentManifest = toml::from_str(toml_str).expect("parse agent.toml");
        let m = &manifest.model;
        assert_eq!(m.top_k, Some(40));
        assert_eq!(m.min_p, Some(0.05));
        assert_eq!(m.repeat_penalty, Some(1.1));
        for key in ["top_k", "min_p", "repeat_penalty"] {
            assert!(
                !m.extra_params.contains_key(key),
                "{key} fell into extra_params"
            );
        }
        // Unrelated provider keys still go to the escape hatch.
        assert_eq!(
            m.extra_params.get("enable_memory"),
            Some(&serde_json::json!(true))
        );

        let toml_back: AgentManifest =
            toml::from_str(&toml::to_string(&manifest).expect("serialize agent.toml"))
                .expect("reparse agent.toml");
        let json_back: AgentManifest =
            serde_json::from_str(&serde_json::to_string(&manifest).unwrap()).unwrap();
        for back in [&toml_back, &json_back] {
            assert_eq!(back.model.top_k, Some(40));
            assert_eq!(back.model.min_p, Some(0.05));
            assert_eq!(back.model.repeat_penalty, Some(1.1));
        }

        // Unset stays absent on the way out rather than serializing as a value.
        let plain = toml::to_string(&AgentManifest::default()).unwrap();
        for key in ["top_k", "min_p", "repeat_penalty"] {
            assert!(
                !plain.contains(key),
                "{key} serialized while unset: {plain}"
            );
        }
    }

    /// #8290: the untyped `extra_params` these keys used to live in accepted any value, so an `agent.toml` or a stored msgpack manifest can carry `top_k = -1` (vLLM / llama.cpp "disabled"), a float `top_k = 40.0`, or a non-number.
    /// None of those may fail the manifest — on boot a failed msgpack decode skips the agent entirely.
    #[test]
    fn test_manifest_legacy_sampler_spellings_do_not_fail_the_load() {
        // (top_k, min_p, repeat_penalty) as written by hand -> expected typed values.
        type Written = (serde_json::Value, serde_json::Value, serde_json::Value);
        type Expected = (Option<u32>, Option<f32>, Option<f32>);
        let cases: [(Written, Expected); 5] = [
            (
                (
                    serde_json::json!(-1),
                    serde_json::json!(0.05),
                    serde_json::json!(1.1),
                ),
                (None, Some(0.05), Some(1.1)),
            ),
            (
                (
                    serde_json::json!(40.0),
                    serde_json::json!(0),
                    serde_json::json!(1),
                ),
                (Some(40), Some(0.0), Some(1.0)),
            ),
            (
                (
                    serde_json::json!(0),
                    serde_json::json!("0.05"),
                    serde_json::json!(true),
                ),
                (None, None, None),
            ),
            (
                (
                    serde_json::json!(40.5),
                    serde_json::json!(0.1),
                    serde_json::json!(1.05),
                ),
                (None, Some(0.1), Some(1.05)),
            ),
            (
                (
                    serde_json::json!("40"),
                    serde_json::json!(0.2),
                    serde_json::json!(1.2),
                ),
                (None, Some(0.2), Some(1.2)),
            ),
        ];
        for ((top_k, min_p, repeat_penalty), (want_k, want_min_p, want_rp)) in cases {
            let check = |m: &ModelConfig, via: &str| {
                assert_eq!(m.top_k, want_k, "top_k {top_k} via {via}");
                assert_eq!(m.min_p, want_min_p, "min_p {min_p} via {via}");
                assert_eq!(
                    m.repeat_penalty, want_rp,
                    "repeat_penalty {repeat_penalty} via {via}"
                );
            };

            // agent.toml.
            let toml_str = format!(
                "name = \"local\"\n[model]\nprovider = \"vllm\"\nmodel = \"m\"\ntop_k = {}\nmin_p = {}\nrepeat_penalty = {}\n",
                toml::Value::try_from(&top_k).unwrap(),
                toml::Value::try_from(&min_p).unwrap(),
                toml::Value::try_from(&repeat_penalty).unwrap(),
            );
            let manifest: AgentManifest = toml::from_str(&toml_str)
                .unwrap_or_else(|e| panic!("agent.toml rejected:\n{toml_str}\n{e}"));
            check(&manifest.model, "toml");

            // A manifest persisted before the fields were typed: the values sit in `extra_params` and are written by the same `to_vec_named` the SQLite store uses.
            let mut legacy = AgentManifest::default();
            legacy
                .model
                .extra_params
                .insert("top_k".into(), top_k.clone());
            legacy
                .model
                .extra_params
                .insert("min_p".into(), min_p.clone());
            legacy
                .model
                .extra_params
                .insert("repeat_penalty".into(), repeat_penalty.clone());
            let blob = rmp_serde::to_vec_named(&legacy).unwrap();
            let back: AgentManifest = rmp_serde::from_slice(&blob)
                .unwrap_or_else(|e| panic!("stored manifest rejected for top_k {top_k}: {e}"));
            check(&back.model, "msgpack");
        }

        // Valid values serialize exactly as before and survive the msgpack round trip unchanged.
        let mut valid = AgentManifest::default();
        valid.model.top_k = Some(40);
        valid.model.min_p = Some(0.05);
        valid.model.repeat_penalty = Some(1.1);
        let toml_out = toml::to_string(&valid).unwrap();
        assert!(toml_out.contains("top_k = 40\n"), "{toml_out}");
        let back: AgentManifest =
            rmp_serde::from_slice(&rmp_serde::to_vec_named(&valid).unwrap()).unwrap();
        assert_eq!(back.model.top_k, Some(40));
        assert_eq!(back.model.min_p, Some(0.05));
        assert_eq!(back.model.repeat_penalty, Some(1.1));
    }

    /// Per-agent knobs live in `agent.toml`, not `config.toml` (CLAUDE.md #5476),
    /// so `reasoning_effort` has to survive a manifest TOML round trip inside the
    /// existing `[thinking]` table (#7946).
    #[test]
    fn test_manifest_thinking_reasoning_effort_round_trips_through_toml() {
        let toml_str = r#"
            name = "researcher"
            [thinking]
            budget_tokens = 4096
            reasoning_effort = "max"
        "#;
        let manifest: AgentManifest = toml::from_str(toml_str).expect("parse agent.toml");
        let tc = manifest.thinking.as_ref().expect("thinking table parsed");
        assert_eq!(
            tc.reasoning_effort,
            Some(crate::config::ReasoningMode::max())
        );
        assert_eq!(tc.budget_tokens, 4096);

        // And back out again, so an API round trip (PATCH → agent.toml → boot
        // reconciliation) cannot drop it.
        let back: AgentManifest =
            serde_json::from_str(&serde_json::to_string(&manifest).unwrap()).unwrap();
        assert_eq!(
            back.thinking.unwrap().reasoning_effort,
            Some(crate::config::ReasoningMode::max()),
        );
    }

    /// An agent that omits `reasoning_effort` keeps the pre-#7946 shape: absent,
    /// not defaulted to a mode.
    #[test]
    fn test_manifest_thinking_without_reasoning_effort_stays_absent() {
        let toml_str = r#"
            name = "plain"
            [thinking]
            budget_tokens = 4096
        "#;
        let manifest: AgentManifest = toml::from_str(toml_str).expect("parse agent.toml");
        assert_eq!(manifest.thinking.unwrap().reasoning_effort, None);
    }

    #[test]
    fn test_per_agent_thinking_overrides_global() {
        let global = crate::config::ThinkingConfig {
            budget_tokens: 10_000,
            stream_thinking: false,
            ..Default::default()
        };
        let per_agent = crate::config::ThinkingConfig {
            budget_tokens: 5_000,
            stream_thinking: true,
            ..Default::default()
        };

        let mut manifest = AgentManifest::default();

        // Per-agent is None → should fall back to global
        assert!(manifest.thinking.is_none());
        let resolved = manifest.thinking.clone().unwrap_or_else(|| global.clone());
        assert_eq!(resolved.budget_tokens, 10_000);

        // Per-agent is set → should override global
        manifest.thinking = Some(per_agent);
        let resolved = manifest.thinking.clone().unwrap_or(global);
        assert_eq!(resolved.budget_tokens, 5_000);
        assert!(resolved.stream_thinking);
    }

    #[test]
    fn test_model_config_extra_params_roundtrip() {
        let mut extra = std::collections::BTreeMap::new();
        extra.insert("enable_memory".to_string(), serde_json::json!(true));
        extra.insert("memory_max_window".to_string(), serde_json::json!(50));

        let config = ModelConfig {
            mode: ModelMode::Fixed,
            router_override: None,
            provider: "qwen".to_string(),
            model: "qwen3.6".to_string(),
            max_tokens: Some(4096),
            temperature: Some(0.7),
            system_prompt: "test".to_string(),
            extra_params: extra,
            ..Default::default()
        };

        // Serialize to TOML
        let toml_str = toml::to_string(&config).unwrap();
        assert!(toml_str.contains("enable_memory = true"));
        assert!(toml_str.contains("memory_max_window = 50"));

        // Deserialize back
        let parsed: ModelConfig = toml::from_str(&toml_str).unwrap();
        assert_eq!(
            parsed.extra_params.get("enable_memory").unwrap(),
            &serde_json::json!(true)
        );
        assert_eq!(
            parsed.extra_params.get("memory_max_window").unwrap(),
            &serde_json::json!(50)
        );
    }

    #[test]
    fn test_model_config_extra_params_empty_by_default() {
        let config = ModelConfig::default();
        assert!(config.extra_params.is_empty());
    }

    #[test]
    fn test_session_id_for_channel_deterministic() {
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let s1 = SessionId::for_channel(agent, "telegram");
        let s2 = SessionId::for_channel(agent, "telegram");
        assert_eq!(
            s1, s2,
            "Same (agent, channel) must produce identical SessionId"
        );
    }

    #[test]
    fn test_session_id_for_channel_differs_by_channel() {
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let telegram = SessionId::for_channel(agent, "telegram");
        let whatsapp = SessionId::for_channel(agent, "whatsapp");
        assert_ne!(
            telegram, whatsapp,
            "Different channels must produce different SessionIds"
        );
    }

    #[test]
    fn test_session_id_for_channel_differs_by_agent() {
        let agent_a =
            AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let agent_b =
            AgentId(uuid::Uuid::parse_str("f1f2f3f4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let sa = SessionId::for_channel(agent_a, "telegram");
        let sb = SessionId::for_channel(agent_b, "telegram");
        assert_ne!(
            sa, sb,
            "Different agents must produce different SessionIds for same channel"
        );
    }

    #[test]
    fn test_session_id_for_channel_cron_distinct() {
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let cron = SessionId::for_channel(agent, "cron");
        let telegram = SessionId::for_channel(agent, "telegram");
        let whatsapp = SessionId::for_channel(agent, "whatsapp");
        assert_ne!(cron, telegram, "Cron session must differ from telegram");
        assert_ne!(cron, whatsapp, "Cron session must differ from whatsapp");
    }

    #[test]
    fn test_session_id_for_channel_is_uuid_v5() {
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let sid = SessionId::for_channel(agent, "telegram");
        assert_eq!(sid.0.get_version_num(), 5, "SessionId must be UUID v5");
    }

    /// #5227 follow-up — `compose_sender_scope` is the canonical
    /// formula shared by `SessionId::for_sender_scope` and the kernel's
    /// `sender_chat_scope` metadata stamp. If the two ever drift,
    /// memories written under one chat would leak into the SessionId-
    /// isolated history of the OTHER chat — re-opening the original
    /// bug but for non-WhatsApp adapters. This test pins all four
    /// behavioural cases so any future change to the formula has to
    /// own both sides.
    #[test]
    fn compose_sender_scope_formula_5227() {
        // Bare channel — chat_id absent or empty collapses to the
        // channel string verbatim (matches `for_channel` semantics).
        assert_eq!(
            compose_sender_scope("telegram", None),
            Some("telegram".to_string()),
        );
        assert_eq!(
            compose_sender_scope("telegram", Some("")),
            Some("telegram".to_string()),
        );

        // Chat-qualified — `<channel>:<chat_id>`.
        assert_eq!(
            compose_sender_scope("telegram", Some("group--999")),
            Some("telegram:group--999".to_string()),
        );

        // Already-qualified channel (WhatsApp gateway path) +
        // chat_id None — passes through.
        assert_eq!(
            compose_sender_scope("whatsapp:+15551234567@s.whatsapp.net", None),
            Some("whatsapp:+15551234567@s.whatsapp.net".to_string()),
        );

        // Empty channel is `None` — kernel inject sites guard against
        // this before reaching the helper, but the helper itself stays
        // defensive so callers can safely propagate the result via
        // `if let Some(scope) = compose_sender_scope(...) { ... }`.
        assert_eq!(compose_sender_scope("", None), None);
        assert_eq!(compose_sender_scope("", Some("anything")), None);
    }

    /// #5227 follow-up — verify the two consumers of the formula
    /// actually agree byte-for-byte. The session-id path goes
    /// `for_sender_scope -> compose_sender_scope -> for_channel`;
    /// the memory-stamp path stamps the raw `compose_sender_scope`
    /// output. Both consumers running through the helper guarantees
    /// they cannot drift, but it's cheap to assert the equality
    /// explicitly so a refactor that re-inlines one side is caught.
    #[test]
    fn compose_sender_scope_matches_for_sender_scope_5227() {
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        for (channel, chat_id) in [
            ("telegram", Some("dm-7777")),
            ("telegram", Some("group--999")),
            ("slack", Some("C012345")),
            ("slack", Some("D012345")),
            ("whatsapp:+15551234567@s.whatsapp.net", None),
            ("whatsapp", None),
            ("discord", Some("ch-1")),
        ] {
            let scope = compose_sender_scope(channel, chat_id)
                .expect("non-empty channel composes successfully");
            assert_eq!(
                SessionId::for_sender_scope(agent, channel, chat_id),
                SessionId::for_channel(agent, &scope),
                "for_sender_scope and for_channel(compose_sender_scope) must agree \
                 for (channel={channel}, chat_id={chat_id:?})"
            );
        }
    }

    #[test]
    fn session_id_from_str_parses_uuid() {
        use std::str::FromStr;
        let s = "550e8400-e29b-41d4-a716-446655440000";
        let sid = SessionId::from_str(s).expect("valid uuid");
        assert_eq!(sid.0.to_string(), s);
    }

    #[test]
    fn session_id_from_str_rejects_garbage() {
        use std::str::FromStr;
        assert!(SessionId::from_str("not-a-uuid").is_err());
    }

    #[test]
    fn for_cron_run_deterministic() {
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let a = SessionId::for_cron_run(agent, "job-uuid:2026-04-25T10:00:00Z");
        let b = SessionId::for_cron_run(agent, "job-uuid:2026-04-25T10:00:00Z");
        assert_eq!(a, b);
    }

    #[test]
    fn for_cron_run_distinguishes_fires() {
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let fire_a = SessionId::for_cron_run(agent, "job-uuid:2026-04-25T10:00:00Z");
        let fire_b = SessionId::for_cron_run(agent, "job-uuid:2026-04-25T10:05:00Z");
        assert_ne!(
            fire_a, fire_b,
            "different fires must yield different sessions"
        );
    }

    #[test]
    fn for_cron_run_distinct_from_for_channel_cron() {
        // Same input string, different namespaces → different UUIDs. Prevents
        // a per-fire cron session from ever colliding with the persistent
        // (agent, channel="cron") session.
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let persistent = SessionId::for_channel(agent, "cron");
        let isolated = SessionId::for_cron_run(agent, "cron");
        assert_ne!(persistent, isolated);
    }

    // audit: trigger-new-session-non-deterministic
    // The tests below pin the contract for `SessionId::for_trigger_fire`.
    // Mirrors `for_cron_run_*` and `fire_session_override_new_matches_for_cron_run_contract_3657`
    // (in `librefang-kernel/src/cron.rs`). Any change to derivation shape
    // (timestamp precision, separator, ordering, namespace) must update all of
    // these in lockstep — random `SessionId::new()` regressed log-correlation
    // once, and a quiet shape change would silently repeat that.

    #[test]
    fn for_trigger_fire_deterministic() {
        use chrono::TimeZone;
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let trigger_id = uuid::Uuid::parse_str("b2b3b4b5-c2c3-d2d3-e2e3-f2f3f4f5f6f7").unwrap();
        let t = chrono::Utc.with_ymd_and_hms(2026, 4, 25, 10, 0, 0).unwrap();
        let a = SessionId::for_trigger_fire(agent, trigger_id, t);
        let b = SessionId::for_trigger_fire(agent, trigger_id, t);
        assert_eq!(
            a, b,
            "same (agent, trigger_id, fire_time) must yield identical SessionId"
        );
    }

    #[test]
    fn for_trigger_fire_distinguishes_fire_time() {
        use chrono::TimeZone;
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let trigger_id = uuid::Uuid::parse_str("b2b3b4b5-c2c3-d2d3-e2e3-f2f3f4f5f6f7").unwrap();
        let t1 = chrono::Utc.with_ymd_and_hms(2026, 4, 25, 10, 0, 0).unwrap();
        let t2 = chrono::Utc.with_ymd_and_hms(2026, 4, 25, 10, 0, 1).unwrap();
        assert_ne!(
            SessionId::for_trigger_fire(agent, trigger_id, t1),
            SessionId::for_trigger_fire(agent, trigger_id, t2),
            "different fire_times must yield different SessionIds"
        );
    }

    #[test]
    fn for_trigger_fire_distinguishes_trigger_id() {
        use chrono::TimeZone;
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let t = chrono::Utc.with_ymd_and_hms(2026, 4, 25, 10, 0, 0).unwrap();
        let tid_a = uuid::Uuid::parse_str("b2b3b4b5-c2c3-d2d3-e2e3-f2f3f4f5f6f7").unwrap();
        let tid_b = uuid::Uuid::parse_str("c3c4c5c6-d3d4-e3e4-f3f4-a3a4a5a6a7a8").unwrap();
        assert_ne!(
            SessionId::for_trigger_fire(agent, tid_a, t),
            SessionId::for_trigger_fire(agent, tid_b, t),
            "different trigger_ids at the same instant must yield different SessionIds"
        );
    }

    #[test]
    fn for_trigger_fire_distinguishes_agent() {
        use chrono::TimeZone;
        let agent_a =
            AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let agent_b =
            AgentId(uuid::Uuid::parse_str("d4d5d6d7-e4e5-f4f5-a4a5-b4b5b6b7b8b9").unwrap());
        let trigger_id = uuid::Uuid::parse_str("b2b3b4b5-c2c3-d2d3-e2e3-f2f3f4f5f6f7").unwrap();
        let t = chrono::Utc.with_ymd_and_hms(2026, 4, 25, 10, 0, 0).unwrap();
        assert_ne!(
            SessionId::for_trigger_fire(agent_a, trigger_id, t),
            SessionId::for_trigger_fire(agent_b, trigger_id, t),
            "different agents must yield different SessionIds for the same trigger fire"
        );
    }

    #[test]
    fn for_trigger_fire_distinct_namespace_from_cron_and_channel() {
        use chrono::TimeZone;
        // Distinct namespaces guarantee: even if a future caller hands
        // identical input strings to all three derivation flavours, the
        // resulting SessionIds cannot collide. This pins
        // TRIGGER_FIRE_SESSION_NAMESPACE as semantically disjoint from
        // CHANNEL_SESSION_NAMESPACE and CRON_RUN_SESSION_NAMESPACE.
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        // Use the trigger_id's UUID *string* as the colliding input for the
        // other two namespaces — purely to force the same byte sequence.
        let trigger_id = uuid::Uuid::parse_str("b2b3b4b5-c2c3-d2d3-e2e3-f2f3f4f5f6f7").unwrap();
        let t = chrono::Utc.with_ymd_and_hms(2026, 4, 25, 10, 0, 0).unwrap();
        let trigger_sid = SessionId::for_trigger_fire(agent, trigger_id, t);
        let cron_sid = SessionId::for_cron_run(
            agent,
            &format!(
                "{}:{}",
                trigger_id,
                t.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
            ),
        );
        let channel_sid = SessionId::for_channel(
            agent,
            &format!(
                "{}:{}",
                trigger_id,
                t.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
            ),
        );
        assert_ne!(trigger_sid, cron_sid);
        assert_ne!(trigger_sid, channel_sid);
        assert_ne!(cron_sid, channel_sid);
    }

    #[test]
    fn from_route_key_empty_account_matches_for_channel() {
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        // Plain channel, no conversation: must equal for_channel(agent, channel).
        assert_eq!(
            SessionId::from_route_key(agent, "telegram", "", ""),
            SessionId::for_channel(agent, "telegram"),
        );
        // Channel + conversation, empty account: must equal for_channel(agent, "channel:conv")
        // — preserves legacy `format!("{channel}:{chat_id}")` scope.
        assert_eq!(
            SessionId::from_route_key(agent, "telegram", "", "12345"),
            SessionId::for_channel(agent, "telegram:12345"),
        );
    }

    #[test]
    fn from_route_key_separates_accounts() {
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let alice = SessionId::from_route_key(agent, "telegram", "alice", "12345");
        let bob = SessionId::from_route_key(agent, "telegram", "bob", "12345");
        assert_ne!(
            alice, bob,
            "Different accounts on same channel+conversation must yield different sessions"
        );
        // And neither should collide with the legacy account-less id.
        let legacy = SessionId::from_route_key(agent, "telegram", "", "12345");
        assert_ne!(alice, legacy);
        assert_ne!(bob, legacy);
    }

    #[test]
    fn from_route_key_normalizes_case() {
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let mixed = SessionId::from_route_key(agent, "Telegram", "Alice", "ABC");
        let lower = SessionId::from_route_key(agent, "telegram", "alice", "abc");
        assert_eq!(
            mixed, lower,
            "channel/account/conversation must be case-insensitive"
        );
    }

    #[test]
    fn from_route_key_deterministic() {
        let agent = AgentId(uuid::Uuid::parse_str("a1a2a3a4-b1b2-c1c2-d1d2-e1e2e3e4e5e6").unwrap());
        let a = SessionId::from_route_key(agent, "matrix", "alice@example.org", "!room:server");
        let b = SessionId::from_route_key(agent, "matrix", "alice@example.org", "!room:server");
        assert_eq!(a, b);
    }

    // ── WorkspaceDecl: path / mount mutual-exclusion (#3230) ──────────────

    #[test]
    fn workspace_decl_path_only_deserializes() {
        let s = r#"path = "shared/library"
mode = "rw"
"#;
        let d: WorkspaceDecl = toml::from_str(s).unwrap();
        assert_eq!(
            d.path.as_deref(),
            Some(std::path::Path::new("shared/library"))
        );
        assert!(d.mount.is_none());
        assert_eq!(d.mode, WorkspaceMode::ReadWrite);
        assert!(!d.is_external_mount());
    }

    #[test]
    fn workspace_decl_mount_only_deserializes() {
        let s = r#"mount = "/Users/me/Obsidian"
mode = "r"
"#;
        let d: WorkspaceDecl = toml::from_str(s).unwrap();
        assert_eq!(
            d.mount.as_deref(),
            Some(std::path::Path::new("/Users/me/Obsidian"))
        );
        assert!(d.path.is_none());
        assert_eq!(d.mode, WorkspaceMode::ReadOnly);
        assert!(d.is_external_mount());
    }

    /// Both fields can deserialize together — the kernel rejects the
    /// combination at boot (see `resolve_workspace_decl`). Schema-level
    /// rejection would break agent.toml hot-reload from the dashboard
    /// (the user couldn't even see the validation error in context).
    #[test]
    fn workspace_decl_both_fields_deserialize_runtime_rejects() {
        let s = r#"path = "rel"
mount = "/abs"
"#;
        let d: WorkspaceDecl = toml::from_str(s).unwrap();
        assert!(d.path.is_some() && d.mount.is_some());
    }

    #[test]
    fn workspace_decl_neither_field_deserializes() {
        let s = "mode = \"r\"\n";
        let d: WorkspaceDecl = toml::from_str(s).unwrap();
        assert!(d.path.is_none() && d.mount.is_none());
    }

    // ── mcp_disabled field (#4808) ─────────────────────────────────────────

    #[test]
    fn mcp_disabled_default_is_false() {
        let manifest = AgentManifest::default();
        assert!(!manifest.mcp_disabled, "mcp_disabled must default to false");
    }

    #[test]
    fn mcp_disabled_toml_roundtrip() {
        let toml_str = r#"
name = "no-mcp-agent"
mcp_disabled = true

[model]
provider = "anthropic"
model = "claude-3-haiku-20240307"
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert!(
            manifest.mcp_disabled,
            "mcp_disabled must survive TOML deserialization"
        );

        let re_serialized = toml::to_string(&manifest).unwrap();
        let re_parsed: AgentManifest = toml::from_str(&re_serialized).unwrap();
        assert!(
            re_parsed.mcp_disabled,
            "mcp_disabled must survive TOML roundtrip"
        );
    }

    #[test]
    fn mcp_disabled_json_roundtrip() {
        let manifest = AgentManifest {
            source_template: None,
            mcp_disabled: true,
            mcp_servers: vec!["foo".to_string()],
            ..Default::default()
        };
        let json = serde_json::to_string(&manifest).unwrap();
        let back: AgentManifest = serde_json::from_str(&json).unwrap();
        assert!(
            back.mcp_disabled,
            "mcp_disabled must survive JSON roundtrip"
        );
        assert_eq!(back.mcp_servers, vec!["foo".to_string()]);
    }

    #[test]
    fn mcp_disabled_absent_from_toml_is_false() {
        // When the field is omitted from TOML, serde(default) should give false.
        let toml_str = r#"
name = "normal-agent"

[model]
provider = "anthropic"
model = "claude-3-haiku-20240307"
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert!(
            !manifest.mcp_disabled,
            "mcp_disabled must be false when absent from TOML"
        );
    }

    // ----- #4976: per-agent compaction overrides -----

    #[test]
    fn compaction_overrides_all_none_returns_global_unchanged() {
        let global = crate::config::CompactionTomlConfig::default();
        let overrides = CompactionOverrides::default();
        let merged = overrides.resolve(&global);
        assert_eq!(merged.threshold_messages, global.threshold_messages);
        assert_eq!(merged.keep_recent, global.keep_recent);
        assert_eq!(merged.max_summary_tokens, global.max_summary_tokens);
        assert_eq!(merged.token_threshold_ratio, global.token_threshold_ratio);
        assert_eq!(merged.max_chunk_chars, global.max_chunk_chars);
        assert_eq!(merged.max_retries, global.max_retries);
        assert!(overrides.is_empty());
    }

    #[test]
    fn compaction_overrides_partial_only_overrides_set_fields() {
        let global = crate::config::CompactionTomlConfig {
            threshold_messages: 30,
            keep_recent: 10,
            max_summary_tokens: 1024,
            token_threshold_ratio: 0.7,
            max_chunk_chars: 80_000,
            max_retries: 3,
            ..Default::default()
        };
        let overrides = CompactionOverrides {
            keep_recent: Some(20),
            max_summary_tokens: Some(8192),
            ..Default::default()
        };
        let merged = overrides.resolve(&global);
        // Override wins:
        assert_eq!(merged.keep_recent, 20);
        assert_eq!(merged.max_summary_tokens, 8192);
        // Falls through to global:
        assert_eq!(merged.threshold_messages, 30);
        assert_eq!(merged.token_threshold_ratio, 0.7);
        assert_eq!(merged.max_chunk_chars, 80_000);
        assert_eq!(merged.max_retries, 3);
        assert!(!overrides.is_empty());
    }

    #[test]
    fn compaction_overrides_all_some_overrides_every_field() {
        let global = crate::config::CompactionTomlConfig::default();
        let overrides = CompactionOverrides {
            threshold_messages: Some(50),
            keep_recent: Some(20),
            max_summary_tokens: Some(8192),
            token_threshold_ratio: Some(0.5),
            max_chunk_chars: Some(120_000),
            max_retries: Some(5),
            ..Default::default()
        };
        let merged = overrides.resolve(&global);
        assert_eq!(merged.threshold_messages, 50);
        assert_eq!(merged.keep_recent, 20);
        assert_eq!(merged.max_summary_tokens, 8192);
        assert!((merged.token_threshold_ratio - 0.5).abs() < f64::EPSILON);
        assert_eq!(merged.max_chunk_chars, 120_000);
        assert_eq!(merged.max_retries, 5);
    }

    #[test]
    fn compaction_overrides_toml_roundtrip_partial() {
        // Issue #4976 example: partial overrides parse cleanly.
        let toml_str = r#"
name = "orchestrator"

[model]
provider = "anthropic"
model = "claude-3-sonnet-20240229"

[compaction]
max_summary_tokens = 8192
keep_recent = 20
threshold_messages = 50
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        let overrides = manifest
            .compaction
            .expect("compaction section must be parsed");
        assert_eq!(overrides.max_summary_tokens, Some(8192));
        assert_eq!(overrides.keep_recent, Some(20));
        assert_eq!(overrides.threshold_messages, Some(50));
        // Unset fields stay None — they fall through to global at resolve time.
        assert_eq!(overrides.token_threshold_ratio, None);
        assert_eq!(overrides.max_chunk_chars, None);
        assert_eq!(overrides.max_retries, None);
    }

    #[test]
    fn compaction_overrides_absent_from_toml_is_none() {
        // No `[compaction]` section → field is None → resolve() inherits global.
        let toml_str = r#"
name = "chat-agent"

[model]
provider = "anthropic"
model = "claude-3-haiku-20240307"
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert!(
            manifest.compaction.is_none(),
            "missing [compaction] must deserialize to None, not Default::default()"
        );
    }

    // -- ManifestTrigger / OrphanPolicy (#5014) --------------------------------

    #[test]
    fn manifest_triggers_default_empty_orphan_keep() {
        // No [[triggers]] block → empty Vec, orphan policy = Keep (conservative).
        let toml_str = r#"
name = "chat-agent"

[model]
provider = "anthropic"
model = "claude-3-haiku-20240307"
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert!(manifest.triggers.is_empty());
        assert_eq!(manifest.reconcile_orphans, OrphanPolicy::Keep);
    }

    #[test]
    fn manifest_triggers_parse_full_shape() {
        // Full [[triggers]] block: every operator-facing field set.
        let toml_str = r#"
name = "task-watcher"
reconcile_orphans = "delete"

[model]
provider = "anthropic"
model = "claude-3-haiku-20240307"

[[triggers]]
pattern = { task_posted = {} }
prompt_template = "New task: {{event}}"
max_fires = 0
cooldown_secs = 30
session_mode = "new"
target_agent = "writer"
enabled = true

[[triggers]]
pattern = { content_match = { substring = "deploy" } }
prompt_template = "Deploy mentioned: {{event}}"
max_fires = 5
cooldown_secs = 0
enabled = false
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert_eq!(manifest.triggers.len(), 2);
        assert_eq!(manifest.reconcile_orphans, OrphanPolicy::Delete);

        let t1 = &manifest.triggers[0];
        assert_eq!(t1.prompt_template, "New task: {{event}}");
        assert_eq!(t1.max_fires, 0);
        assert_eq!(t1.cooldown_secs, 30);
        assert_eq!(t1.session_mode, Some(SessionMode::New));
        assert_eq!(t1.target_agent.as_deref(), Some("writer"));
        assert!(t1.enabled);

        let t2 = &manifest.triggers[1];
        assert_eq!(t2.prompt_template, "Deploy mentioned: {{event}}");
        assert_eq!(t2.max_fires, 5);
        assert_eq!(t2.cooldown_secs, 0);
        assert!(t2.session_mode.is_none());
        assert!(t2.target_agent.is_none());
        assert!(!t2.enabled);
    }

    #[test]
    fn manifest_trigger_defaults_per_field() {
        // Only `pattern` and `prompt_template` are required in practice — the
        // others should fall through to `#[serde(default)]` values.
        let toml_str = r#"
name = "minimal"

[model]
provider = "anthropic"
model = "claude-3-haiku-20240307"

[[triggers]]
pattern = { task_posted = {} }
prompt_template = "x"
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert_eq!(manifest.triggers.len(), 1);
        let t = &manifest.triggers[0];
        assert_eq!(t.max_fires, 0);
        assert_eq!(t.cooldown_secs, 0);
        assert!(t.session_mode.is_none());
        assert!(t.target_agent.is_none());
        assert!(t.workflow_id.is_none());
        // Default for `enabled` is true — operators rarely declare a
        // trigger they want disabled at boot.
        assert!(t.enabled);
    }

    #[test]
    fn orphan_policy_serde_round_trip() {
        for policy in [OrphanPolicy::Keep, OrphanPolicy::Warn, OrphanPolicy::Delete] {
            let json = serde_json::to_string(&policy).unwrap();
            let back: OrphanPolicy = serde_json::from_str(&json).unwrap();
            assert_eq!(policy, back);
        }
    }

    #[test]
    fn orphan_policy_toml_string_form() {
        // Mirrors how SessionMode parses ("persistent"/"new") — snake_case.
        let toml_str = r#"
name = "x"
reconcile_orphans = "warn"

[model]
provider = "anthropic"
model = "claude-3-haiku-20240307"
"#;
        let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
        assert_eq!(manifest.reconcile_orphans, OrphanPolicy::Warn);
    }

    #[test]
    fn manifest_trigger_round_trip_toml() {
        // Build a manifest in Rust, serialise to TOML, parse back — every
        // declarative-trigger field must survive the round-trip.
        let manifest = AgentManifest {
            name: "rt".to_string(),
            source_template: None,
            reconcile_orphans: OrphanPolicy::Warn,
            triggers: vec![ManifestTrigger {
                // `task_posted` is a struct variant that accepts the empty
                // table form — the same shape `normalize_manifest_pattern_json`
                // canonicalises strings into.
                pattern: serde_json::json!({ "task_posted": {} }),
                prompt_template: "Saw event: {{event}}".to_string(),
                max_fires: 3,
                cooldown_secs: 60,
                session_mode: Some(SessionMode::New),
                target_agent: Some("downstream".to_string()),
                workflow_id: None,
                enabled: true,
            }],
            ..AgentManifest::default()
        };

        let toml_str = toml::to_string(&manifest).unwrap();
        let back: AgentManifest = toml::from_str(&toml_str).unwrap();
        assert_eq!(back.reconcile_orphans, OrphanPolicy::Warn);
        assert_eq!(back.triggers.len(), 1);
        let t = &back.triggers[0];
        assert_eq!(t.prompt_template, "Saw event: {{event}}");
        assert_eq!(t.max_fires, 3);
        assert_eq!(t.cooldown_secs, 60);
        assert_eq!(t.session_mode, Some(SessionMode::New));
        assert_eq!(t.target_agent.as_deref(), Some("downstream"));
        assert!(t.workflow_id.is_none());
        assert!(t.enabled);
    }

    #[test]
    fn validate_agent_name_accepts_ordinary_names() {
        // Sanity: typical agent names pass — only the reserved prefix is
        // gated, the validator must not regress into a stricter charset
        // check that surprises existing manifests.
        assert!(validate_agent_name("chat-agent").is_ok());
        assert!(validate_agent_name("assistant").is_ok());
        assert!(validate_agent_name("hand:role").is_ok());
        assert!(validate_agent_name("_internal").is_ok());
        assert!(validate_agent_name("").is_ok());
        // Substring, not prefix — must not match.
        assert!(validate_agent_name("foo_operator:bar").is_ok());
    }

    #[test]
    fn validate_agent_name_rejects_operator_prefix() {
        // #4980 nit: a user-supplied agent named `_operator:foo` would
        // collide with the synthetic step-result labels the workflow
        // engine emits for Wait/Gate/Approval/Transform/Branch nodes,
        // making run history ambiguous. Reject at the registry boundary.
        for name in [
            "_operator:foo",
            "_operator:wait",
            "_operator:gate",
            "_operator:approval",
            "_operator:transform",
            "_operator:branch",
            "_operator:",
        ] {
            let err = validate_agent_name(name).expect_err(name);
            let msg = err.to_string();
            assert!(
                msg.contains("reserved namespace") && msg.contains("_operator:"),
                "rejection for {name:?} should mention the reserved namespace; got: {msg}"
            );
        }
    }

    /// Audit: session-mode-deserialize-fallback. Pin serde's
    /// strict-variant behaviour for `SessionMode`. A future refactor
    /// that adds `#[serde(other)]` to silence "unknown variant" errors
    /// would silently re-map operator typos (`"New"`, `"Default"`,
    /// `""`) to whatever the catch-all arm chose — most likely
    /// `Persistent` — and the operator who intended `New` semantics
    /// would land on CLAUDE.md's "concurrent writes to a single
    /// persistent session are undefined" warning.
    #[test]
    fn session_mode_deserializes_lowercase_persistent_and_new() {
        let p: SessionMode = serde_json::from_str("\"persistent\"").unwrap();
        assert_eq!(p, SessionMode::Persistent);
        let n: SessionMode = serde_json::from_str("\"new\"").unwrap();
        assert_eq!(n, SessionMode::New);
    }

    #[test]
    fn session_mode_rejects_capitalised_variant_strings() {
        // snake_case rename means uppercase / TitleCase variant names
        // are NOT valid. The dispute resolution in the audit doc rests
        // on this contract.
        let err = serde_json::from_str::<SessionMode>("\"New\"").unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("unknown variant"),
            "TitleCase `\"New\"` must error with `unknown variant`, got: {msg}"
        );
        let err = serde_json::from_str::<SessionMode>("\"PERSISTENT\"").unwrap_err();
        assert!(err.to_string().contains("unknown variant"));
    }

    #[test]
    fn session_mode_rejects_empty_string_and_typos() {
        // Common operator mistakes: blank, near-misses.
        for bad in ["\"\"", "\"presistent\"", "\"none\"", "\"default\""] {
            let err = serde_json::from_str::<SessionMode>(bad).unwrap_err();
            assert!(
                err.to_string().contains("unknown variant"),
                "{bad} must be rejected as unknown variant, got: {err}"
            );
        }
    }

    /// `Option<SessionMode>` with `#[serde(default)]` is the
    /// per-trigger / per-cron-job override shape. `#[serde(default)]`
    /// fires only when the entire key is missing — an explicit
    /// `session_mode = "New"` typo still errors hard. This test
    /// pins the boundary.
    #[test]
    fn optional_session_mode_default_fires_on_missing_key_not_unknown_string() {
        #[derive(serde::Deserialize, Debug)]
        struct Wrap {
            #[serde(default)]
            session_mode: Option<SessionMode>,
        }
        // Key absent → None via #[serde(default)].
        let w: Wrap = toml::from_str("").unwrap();
        assert!(w.session_mode.is_none());
        // Key present but capitalised → hard error, not silent None.
        let err =
            toml::from_str::<Wrap>("session_mode = \"New\"").expect_err("must reject capitalised");
        assert!(
            err.to_string().contains("unknown variant"),
            "explicit `session_mode = \"New\"` must error, not fall back to None / Persistent: {err}"
        );
    }

    /// Every map field of the manifest must serialize in key order regardless of insertion order, or two identical manifests produce different `agent.toml` text and the version history records spurious changes (#8504).
    #[test]
    fn manifest_map_fields_serialize_in_key_order() {
        let keys = [
            "zeta", "alpha", "mu", "beta", "omega", "gamma", "kappa", "delta",
        ];
        let build = |order: &[&str]| {
            let mut manifest = AgentManifest {
                name: "sorted-maps".to_string(),
                ..Default::default()
            };
            for key in order {
                manifest
                    .metadata
                    .insert((*key).to_string(), serde_json::json!(key));
                let mut params = HashMap::new();
                for inner in order {
                    params.insert((*inner).to_string(), serde_json::json!(1));
                }
                manifest
                    .tools
                    .insert((*key).to_string(), ToolConfig { params });
                manifest.workspaces.insert(
                    (*key).to_string(),
                    WorkspaceDecl {
                        path: Some(PathBuf::from(format!("shared/{key}"))),
                        mount: None,
                        mode: WorkspaceMode::default(),
                    },
                );
            }
            toml::to_string_pretty(&manifest).expect("manifest serializes")
        };

        let forward = build(&keys);
        let mut reversed_keys = keys;
        reversed_keys.reverse();
        assert_eq!(forward, build(&reversed_keys));

        let mut sorted = keys;
        sorted.sort_unstable();
        let positions: Vec<usize> = sorted
            .iter()
            .map(|key| {
                forward
                    .find(&format!("[workspaces.{key}]"))
                    .unwrap_or_else(|| panic!("workspace {key} missing:\n{forward}"))
            })
            .collect();
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "workspaces must be emitted in key order:\n{forward}"
        );
    }
}
