//! Execution approval manager — gates dangerous operations behind human approval.

use chrono::Utc;
use dashmap::{mapref::entry::Entry, DashMap};
use librefang_types::approval::{
    ApprovalAuditEntry, ApprovalDecision, ApprovalEvent, ApprovalPolicy, ApprovalRequest,
    ApprovalResponse, RiskLevel, TimeoutFallback,
};
use librefang_types::capability::glob_matches;
use librefang_types::error::{LibreFangError, LibreFangResult};
use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex as StdMutex, MutexGuard, RwLockReadGuard, RwLockWriteGuard};
use std::time::Instant;
use tokio::sync::broadcast;
use totp_rs::{Algorithm, Builder as TotpBuilder, Secret};
use tracing::{debug, info, warn};
use uuid::Uuid;

/// Namespace prefix every MCP tool name carries.
///
/// Mirrors `format_mcp_tool_name` / `is_mcp_tool` in `librefang-runtime-mcp`.
/// Duplicated as a literal rather than imported because `classify_risk` is a pure string classifier and pulling the MCP crate into this module's dependency path for one prefix is not worth the coupling.
const MCP_TOOL_PREFIX: &str = "mcp_";

/// Max pending requests per agent.
const MAX_PENDING_PER_AGENT: usize = 5;
/// Max recent approval records to retain for history and UI visibility.
const MAX_RECENT_APPROVALS: usize = 100;
/// Max escalation rounds before falling back to TimedOut.
const MAX_ESCALATIONS: u8 = 3;

/// Max consecutive TOTP failures before lockout.
const TOTP_MAX_FAILURES: u32 = 5;
/// TOTP lockout duration after max failures.
const TOTP_LOCKOUT_SECS: u64 = 300;
/// TOTP time step in seconds (RFC 6238 default).
const TOTP_STEP_SECS: u64 = 30;
/// TOTP skew tolerance in steps: a code is accepted while the current step is
/// within ±`TOTP_SKEW_STEPS` of the code's own step.
const TOTP_SKEW_STEPS: u8 = 1;

/// Re-export from librefang-types so approval.rs consumers don't need two imports.
pub use librefang_types::tool::DeferredToolExecution;

/// Manages approval requests for both blocking and deferred execution paths.
pub struct ApprovalManager {
    pending: DashMap<Uuid, PendingRequest>,
    recent: std::sync::Mutex<VecDeque<ApprovalRecord>>,
    policy: std::sync::RwLock<ApprovalPolicy>,
    audit_db: Option<Pool<SqliteConnectionManager>>,
    /// TOTP grace period cache: sender_id → last successful verification time.
    totp_grace: StdMutex<HashMap<String, Instant>>,
    /// TOTP failure tracking: sender_id → (failure_count, lockout_start).
    /// `lockout_start` is `None` until the failure count reaches the threshold,
    /// at which point it is set to the current instant. The lockout window is
    /// measured from that moment, not from the first failure.
    totp_failures: StdMutex<HashMap<String, (u32, Option<Instant>)>>,
    /// Global mutex for atomic lockout-check + failure-record operations.
    /// Callers hold this lock across the check and record to prevent TOCTOU
    /// races where concurrent requests both pass the lockout check (fixes #3584).
    failure_rw_mutex: StdMutex<()>,
    /// Broadcast surface for external transports that need low-latency
    /// awareness of pending-queue changes. The ACP adapter (#3313) listens
    /// on this so editor-side `session/request_permission` requests can
    /// fire the moment a tool needs approval, instead of polling
    /// `list_pending` on a 100ms tick. Capacity is small — slow consumers
    /// drop old events rather than apply back-pressure to the agent loop.
    events_tx: broadcast::Sender<ApprovalEvent>,
    /// In-memory "always" decision cache (#3313): when an external
    /// surface (currently only the ACP bridge) records that a user
    /// chose `allow_always` / `reject_always`, future calls of the
    /// same `(agent_id, tool_name)` skip the approval gate (Approved
    /// → no approval prompt; Denied → tool blocked at
    /// `is_tool_denied_with_context`). Persistence across daemon
    /// restart is tracked under a follow-up — Phase 1 keeps it in
    /// memory so user-level remembered decisions don't outlive an
    /// `acp` invocation in surprising ways.
    remembered: DashMap<(String, String), ApprovalDecision>,
    /// Per-session approval cache (#5600): once a user approves a tool
    /// inside a chat session, every subsequent call of that exact tool
    /// name in the same session auto-approves without re-prompting.
    /// Keyed on `(session_id, tool_name)`; populated by [`Self::resolve`]
    /// on `Approved` outcomes and read in
    /// `LibreFangKernel::submit_tool_approval`. Lives in memory only —
    /// daemon restart drops the cache, matching the in-memory
    /// `remembered` slot above.
    session_approvals: DashMap<(String, String), ()>,
}

struct PendingRequest {
    request: ApprovalRequest,
    sender: Option<tokio::sync::oneshot::Sender<ApprovalDecision>>,
    deferred: Option<DeferredToolExecution>,
    submitted_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone)]
pub struct EscalatedApproval {
    pub request_id: Uuid,
    pub request: ApprovalRequest,
}

#[derive(Debug, Clone)]
pub struct ApprovalRecord {
    pub request: ApprovalRequest,
    pub decision: ApprovalDecision,
    pub decided_at: chrono::DateTime<Utc>,
    pub decided_by: Option<String>,
}

/// Result of atomically claiming a verified TOTP code in the replay table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TotpCodeClaim {
    /// This caller inserted or refreshed an expired code record and owns the single permitted use.
    Claimed,
    /// A still-live replay-window record already owns this code.
    AlreadyUsed,
}

impl ApprovalManager {
    fn read_policy(&self) -> RwLockReadGuard<'_, ApprovalPolicy> {
        self.policy.read().unwrap_or_else(|poisoned| {
            warn!("approval policy read lock poisoned; recovering inner state");
            self.policy.clear_poison();
            poisoned.into_inner()
        })
    }

    fn write_policy(&self) -> RwLockWriteGuard<'_, ApprovalPolicy> {
        self.policy.write().unwrap_or_else(|poisoned| {
            warn!("approval policy write lock poisoned; recovering inner state");
            self.policy.clear_poison();
            poisoned.into_inner()
        })
    }

    fn lock_state<'a, T>(mutex: &'a StdMutex<T>, state: &'static str) -> MutexGuard<'a, T> {
        mutex.lock().unwrap_or_else(|poisoned| {
            warn!(
                state,
                "approval state lock poisoned; recovering inner state"
            );
            mutex.clear_poison();
            poisoned.into_inner()
        })
    }

    fn pending_count_for_agent(&self, agent_id: &str) -> usize {
        self.pending
            .iter()
            .filter(|r| r.value().request.agent_id == agent_id)
            .count()
    }

    pub fn new(mut policy: ApprovalPolicy) -> Self {
        // Normalize the `auto_approve` shorthand at the single point where a policy is installed, so no construction site can forget it (#6492 Bug 1).
        // See `new_with_db` / `update_policy` for the other two.
        policy.apply_shorthands();
        let (events_tx, _) = broadcast::channel(256);
        Self {
            pending: DashMap::new(),
            recent: std::sync::Mutex::new(VecDeque::new()),
            policy: std::sync::RwLock::new(policy),
            audit_db: None,
            totp_grace: StdMutex::new(HashMap::new()),
            totp_failures: StdMutex::new(HashMap::new()),
            failure_rw_mutex: StdMutex::new(()),
            events_tx,
            remembered: DashMap::new(),
            session_approvals: DashMap::new(),
        }
    }

    /// Create an approval manager with persistent audit logging.
    ///
    /// Also restores any `pending_approvals` rows that survived across the
    /// restart (issue #3611). Restored entries have no live `oneshot::Sender`,
    /// so they cannot be auto-resolved by the agent loop — they surface in
    /// the dashboard / API as pending items that require operator action.
    pub fn new_with_db(mut policy: ApprovalPolicy, pool: Pool<SqliteConnectionManager>) -> Self {
        // Normalize the `auto_approve` shorthand here (the daemon-boot path, `boot.rs`) so `auto_approve = true` actually clears `require_approval` — previously it was a silent no-op because `apply_shorthands` was only ever called in unit tests (#6492 Bug 1).
        policy.apply_shorthands();
        let failures = Self::load_totp_lockout(&pool);
        let pending: DashMap<Uuid, PendingRequest> = DashMap::new();
        // Restore pending approvals from the previous session.
        Self::restore_pending_approvals(&pool, &pending);
        let (events_tx, _) = broadcast::channel(256);
        Self {
            pending,
            recent: std::sync::Mutex::new(VecDeque::new()),
            policy: std::sync::RwLock::new(policy),
            audit_db: Some(pool),
            totp_grace: StdMutex::new(HashMap::new()),
            totp_failures: StdMutex::new(failures),
            failure_rw_mutex: StdMutex::new(()),
            events_tx,
            remembered: DashMap::new(),
            session_approvals: DashMap::new(),
        }
    }

    // -----------------------------------------------------------------
    // Remembered "always" decisions (#3313)
    // -----------------------------------------------------------------

    /// Record an "always" decision for `(agent_id, tool_name)`. Future
    /// `requires_approval_with_context` / `is_tool_denied_with_context`
    /// calls for the same pair short-circuit on the cached decision.
    pub fn remember(&self, agent_id: &str, tool_name: &str, decision: ApprovalDecision) {
        self.remembered
            .insert((agent_id.to_string(), tool_name.to_string()), decision);
    }

    /// Retrieve a previously-remembered decision, if any.
    pub fn recall(&self, agent_id: &str, tool_name: &str) -> Option<ApprovalDecision> {
        self.remembered
            .get(&(agent_id.to_string(), tool_name.to_string()))
            .map(|r| r.value().clone())
    }

    /// Forget any remembered decision for `(agent_id, tool_name)`.
    /// Returns the previously-cached decision, if any.
    pub fn forget(&self, agent_id: &str, tool_name: &str) -> Option<ApprovalDecision> {
        self.remembered
            .remove(&(agent_id.to_string(), tool_name.to_string()))
            .map(|(_, v)| v)
    }

    // -----------------------------------------------------------------
    // Per-session approval cache (#5600)
    // -----------------------------------------------------------------

    /// Record that the user approved `tool_name` inside `session_id`.
    /// Future calls of the same tool in the same session short-circuit
    /// to `AutoApproved` without re-prompting. Idempotent.
    pub fn remember_session_approval(&self, session_id: &str, tool_name: &str) {
        if session_id.is_empty() || tool_name.is_empty() {
            return;
        }
        self.session_approvals
            .insert((session_id.to_string(), tool_name.to_string()), ());
    }

    /// True iff `(session_id, tool_name)` is in the per-session approval
    /// cache (i.e. the user already approved this tool earlier in the
    /// same chat session).
    pub fn has_session_approval(&self, session_id: &str, tool_name: &str) -> bool {
        if session_id.is_empty() || tool_name.is_empty() {
            return false;
        }
        self.session_approvals
            .contains_key(&(session_id.to_string(), tool_name.to_string()))
    }

    /// Drop the per-session approval entry for `(session_id, tool_name)`.
    /// Returns `true` if an entry was actually removed.
    pub fn forget_session_approval(&self, session_id: &str, tool_name: &str) -> bool {
        self.session_approvals
            .remove(&(session_id.to_string(), tool_name.to_string()))
            .is_some()
    }

    /// Drop every session-cached approval for `session_id` (e.g. on
    /// session reset). Returns the number of entries removed.
    pub fn clear_session_approvals(&self, session_id: &str) -> usize {
        let to_remove: Vec<(String, String)> = self
            .session_approvals
            .iter()
            .filter(|kv| kv.key().0 == session_id)
            .map(|kv| kv.key().clone())
            .collect();
        let n = to_remove.len();
        for k in to_remove {
            self.session_approvals.remove(&k);
        }
        n
    }

    /// Subscribe to [`ApprovalEvent`]s from this manager.
    ///
    /// The receiver yields events in commit order. Slow consumers may see
    /// `RecvError::Lagged` if more than 256 events queue up before they
    /// resume polling — they should re-sync via [`Self::list_pending`] in
    /// that case rather than relying on the broadcast as the source of
    /// truth. Returning the receiver from this method (rather than
    /// `subscribe(&Sender)`) lets external surfaces hold the manager
    /// behind `&Arc<Self>` without needing to expose the internal sender.
    pub fn subscribe(&self) -> broadcast::Receiver<ApprovalEvent> {
        self.events_tx.subscribe()
    }

    /// Restore pending approvals from the database into the in-memory map.
    ///
    /// Each restored entry has no `oneshot::Sender` (the agent loop that
    /// submitted the original request is gone) and no `deferred` payload.
    /// They show up in the API as "needs resubmission" so an operator can
    /// take action rather than losing them silently.
    fn restore_pending_approvals(
        conn: &Pool<SqliteConnectionManager>,
        pending: &DashMap<Uuid, PendingRequest>,
    ) {
        let Ok(guard) = conn.get() else { return };
        let Ok(mut stmt) = guard.prepare(
            "SELECT id, agent_id, session_id, tool_name, tool_input, created_at, expires_at, tool_use_id, deferred_payload \
             FROM pending_approvals",
        ) else {
            return;
        };
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, Option<i64>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<Vec<u8>>>(8)?,
            ))
        });
        let Ok(rows) = rows else { return };
        for row in rows.filter_map(|r| r.ok()) {
            let (
                id_str,
                agent_id,
                session_id,
                tool_name,
                tool_input,
                created_at_unix,
                _expires_at,
                tool_use_id,
                deferred_blob,
            ) = row;
            let Ok(id) = id_str.parse::<Uuid>() else {
                warn!(id = %id_str, "pending_approvals: skipping row with invalid UUID");
                continue;
            };
            let requested_at = chrono::DateTime::from_timestamp(created_at_unix, 0)
                .unwrap_or_else(chrono::Utc::now);
            let request = ApprovalRequest {
                id,
                agent_id,
                tool_name: tool_name.clone(),
                description: format!("Restored pending approval (daemon restarted): {tool_name}"),
                action_summary: tool_input,
                risk_level: RiskLevel::High,
                requested_at,
                // Use a long timeout — operator must resolve manually.
                timeout_secs: 86400,
                sender_id: None,
                channel: None,
                chat_id: None,
                route_to: Vec::new(),
                escalation_count: 0,
                session_id,
                // Restored from sqlite v35 column. Pre-v35 rows have
                // `NULL` here so the ACP adapter still falls back to
                // `approval-{req_id}` for them, same as the synchronous
                // (`request_approval`) and dashboard-manual paths.
                tool_use_id,
            };
            // Decode the persisted deferred payload (v36, #3313). NULL
            // for pre-v36 rows or for the synchronous request path —
            // restored entries with `deferred = None` still surface
            // the pending approval to the UI but a post-restart
            // approval won't run the original tool. Decode failures
            // (corruption, schema mismatch) log a warning and degrade
            // to no-resume so a single bad row doesn't lock everyone
            // else out.
            //
            // SECURITY (#3313 review, H3): integrity-check the decoded
            // payload against the row's *separate* `agent_id` and
            // `tool_name` columns before trusting it. The sqlite file
            // sits on disk at the daemon's user perms; a local writer
            // could swap `tool_name` from `file_read` to `shell_exec`
            // (or change `agent_id` to a different victim agent) and
            // the kernel would auto-fire the tampered tool on next
            // `Allow once`. On mismatch we drop the deferred slot —
            // the pending request still surfaces in the UI for an
            // operator to investigate, but no auto-resume happens.
            let deferred = deferred_blob.and_then(|bytes| {
                serde_json::from_slice::<DeferredToolExecution>(&bytes)
                    .map_err(|e| {
                        warn!(
                            request_id = %id,
                            error = %e,
                            "Failed to decode persisted deferred payload — restored approval cannot resume tool"
                        );
                    })
                    .ok()
                    .and_then(|d| {
                        if d.agent_id != request.agent_id {
                            warn!(
                                request_id = %id,
                                row_agent = %request.agent_id,
                                payload_agent = %d.agent_id,
                                "Deferred payload agent_id mismatches row column — refusing auto-resume"
                            );
                            return None;
                        }
                        if d.tool_name != request.tool_name {
                            warn!(
                                request_id = %id,
                                row_tool = %request.tool_name,
                                payload_tool = %d.tool_name,
                                "Deferred payload tool_name mismatches row column — refusing auto-resume"
                            );
                            return None;
                        }
                        // Cross-check the BLOB's session_id against the
                        // row's separate `session_id` TEXT column. A
                        // local writer with sqlite access could otherwise
                        // re-target the deferred resume to a different
                        // editor connection's `acp_fs_client` /
                        // `acp_terminal_client` registry slot — the
                        // tool would still be "the right tool" but the
                        // editor receiving the side effects (file
                        // contents, shell output) would be a victim
                        // session, not the one that originally asked.
                        let payload_session_str =
                            d.session_id.map(|s| s.0.to_string());
                        if request.session_id.as_deref()
                            != payload_session_str.as_deref()
                        {
                            warn!(
                                request_id = %id,
                                row_session = ?request.session_id,
                                payload_session = ?payload_session_str,
                                "Deferred payload session_id mismatches row column — refusing auto-resume"
                            );
                            return None;
                        }
                        Some(d)
                    })
            });
            info!(
                request_id = %id,
                tool = %tool_name,
                deferred = deferred.is_some(),
                "Restored pending approval from database after restart"
            );
            pending.insert(
                id,
                PendingRequest {
                    request,
                    sender: None,
                    deferred,
                    submitted_at: requested_at,
                },
            );
        }
    }

    /// Persist a new pending approval to the database so it survives restarts.
    ///
    /// Also writes a `pending` audit row so submission is observable even when
    /// the daemon dies before resolution (#3611).
    fn db_insert_pending(&self, req: &ApprovalRequest, deferred: Option<&DeferredToolExecution>) {
        let Some(db) = &self.audit_db else { return };
        let Ok(conn) = db.get() else { return };
        let created_unix = req.requested_at.timestamp();
        // Serialize the deferred payload as JSON so a daemon restart
        // can pick the request back up and run the tool when the
        // human eventually approves (#3313). NULL when the caller
        // didn't supply one (synchronous `request_approval` path,
        // dashboard manual approvals).
        let deferred_blob: Option<Vec<u8>> = deferred.and_then(|d| {
            serde_json::to_vec(d)
                .map_err(|e| {
                    warn!(request_id = %req.id, error = %e, "Failed to serialize deferred payload — restored row will fall back to no-resume");
                })
                .ok()
        });
        if let Err(e) = conn.execute(
            "INSERT OR IGNORE INTO pending_approvals \
             (id, agent_id, session_id, tool_name, tool_input, created_at, tool_use_id, deferred_payload) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                req.id.to_string(),
                req.agent_id,
                req.session_id,
                req.tool_name,
                &req.action_summary,
                created_unix,
                req.tool_use_id,
                deferred_blob,
            ],
        ) {
            warn!(request_id = %req.id, error = %e, "Failed to persist pending approval to database");
        }
        // Audit row at submission so a crash mid-flight still shows the request.
        let entry = ApprovalAuditEntry {
            id: Uuid::new_v4().to_string(),
            request_id: req.id.to_string(),
            agent_id: req.agent_id.clone(),
            tool_name: req.tool_name.clone(),
            description: req.description.clone(),
            action_summary: req.action_summary.clone(),
            risk_level: serde_json::to_string(&req.risk_level)
                .unwrap_or_default()
                .trim_matches('"')
                .to_string(),
            decision: "pending".to_string(),
            decided_by: None,
            decided_at: req.requested_at.to_rfc3339(),
            requested_at: req.requested_at.to_rfc3339(),
            feedback: None,
            second_factor_used: false,
        };
        if let Err(e) = conn.execute(
            "INSERT OR IGNORE INTO approval_audit (id, request_id, agent_id, tool_name, description, action_summary, risk_level, decision, decided_by, decided_at, requested_at, feedback, second_factor_used) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            rusqlite::params![
                entry.id,
                entry.request_id,
                entry.agent_id,
                entry.tool_name,
                entry.description,
                entry.action_summary,
                entry.risk_level,
                entry.decision,
                entry.decided_by,
                entry.decided_at,
                entry.requested_at,
                entry.feedback,
                entry.second_factor_used,
            ],
        ) {
            warn!(request_id = %req.id, error = %e, "Failed to write pending audit entry");
        }
    }

    /// Remove a resolved/expired pending approval from the database.
    fn db_delete_pending(&self, id: Uuid) {
        let Some(db) = &self.audit_db else { return };
        let Ok(conn) = db.get() else { return };
        if let Err(e) = conn.execute(
            "DELETE FROM pending_approvals WHERE id = ?1",
            rusqlite::params![id.to_string()],
        ) {
            warn!(request_id = %id, error = %e, "Failed to delete pending approval from database");
        }
    }

    /// Look up the terminal decision for an already-resolved approval from the durable audit log (`approval_audit`).
    ///
    /// The in-memory `recent` ring buffer only holds the last `MAX_RECENT_APPROVALS` resolutions, so a double-resolve arriving after the entry has aged out — or after a daemon restart — would otherwise be indistinguishable from a never-existed id.
    /// `approval_audit` is the authoritative record: every resolution writes a terminal row (decision != "pending") via [`Self::push_recent`].
    /// Consulting it lets `resolve` answer "already resolved" (→ HTTP 409) deterministically instead of degrading to "not found" (→ 404).
    /// See issue #6492 Bug 3.
    ///
    /// Returns `(decision, decided_by)` for the most recent terminal row, or `None` when no resolution has been recorded (id never existed, still pending, or no audit DB is attached).
    fn db_lookup_resolved_decision(&self, id: Uuid) -> Option<(String, String)> {
        let db = self.audit_db.as_ref()?;
        let conn = db.get().ok()?;
        conn.query_row(
            "SELECT decision, COALESCE(decided_by, 'unknown') FROM approval_audit \
             WHERE request_id = ?1 AND decision != 'pending' \
             ORDER BY decided_at DESC LIMIT 1",
            rusqlite::params![id.to_string()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .ok()
    }

    /// Load persisted TOTP lockout state from the database.
    ///
    /// Entries whose lockout window has already expired are discarded at load
    /// time so a daemon restart does not extend the lockout beyond the original
    /// 5-minute window.
    fn load_totp_lockout(
        conn: &Pool<SqliteConnectionManager>,
    ) -> HashMap<String, (u32, Option<Instant>)> {
        let Ok(guard) = conn.get() else {
            return HashMap::new();
        };
        let Ok(mut stmt) = guard.prepare("SELECT sender_id, failures, locked_at FROM totp_lockout")
        else {
            return HashMap::new();
        };

        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? as u32,
                    row.get::<_, Option<i64>>(2)?,
                ))
            })
            .ok();

        let Some(rows) = rows else {
            return HashMap::new();
        };
        let mut map = HashMap::new();
        for row in rows.filter_map(|r| r.ok()) {
            let (sender_id, failures, locked_at_unix) = row;
            let lockout_start = locked_at_unix.and_then(|ts| {
                let ts = ts as u64;
                let elapsed = now_unix.saturating_sub(ts);
                if elapsed >= TOTP_LOCKOUT_SECS {
                    None // Lockout has expired — don't restore
                } else {
                    // Reconstruct an Instant that is `elapsed` seconds in the
                    // past. `Instant - Duration` panics when the result would
                    // predate the platform's monotonic origin (on Linux that
                    // is process boot, so a long `elapsed` recovered from a
                    // restored lockout panics within the first minute of a
                    // cold start). `checked_sub` returns None instead; fall
                    // back to "now" (treat the lockout as having just begun —
                    // conservative: it expires slightly later, never earlier).
                    let now = Instant::now();
                    Some(
                        now.checked_sub(std::time::Duration::from_secs(elapsed))
                            .unwrap_or(now),
                    )
                }
            });
            // If lockout_start is None but failures >= threshold, the lockout
            // expired during the downtime — reset the counter.
            if failures >= TOTP_MAX_FAILURES && lockout_start.is_none() {
                // Expired — omit entry entirely (effective reset)
                continue;
            }
            map.insert(sender_id, (failures, lockout_start));
        }
        map
    }

    /// Check if a tool requires approval based on current policy.
    ///
    /// Entries in the `require_approval` list support wildcard patterns
    /// (e.g. `"file_*"` matches `"file_read"`, `"file_write"`, etc.).
    pub fn requires_approval(&self, tool_name: &str) -> bool {
        let policy = self.read_policy();
        policy
            .require_approval
            .iter()
            .any(|pattern| glob_matches(pattern, tool_name))
    }

    /// Check whether a tool is hard-denied in the current sender/channel context.
    ///
    /// `agent_id` is consulted against the remembered-decisions cache
    /// first (#3313). If the user previously chose `reject_always` for
    /// the `(agent_id, tool_name)` pair via the ACP permission UI, the
    /// tool is hard-denied without further policy evaluation.
    pub fn is_tool_denied_with_context_for(
        &self,
        agent_id: &str,
        tool_name: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> bool {
        if matches!(
            self.recall(agent_id, tool_name),
            Some(ApprovalDecision::Denied)
        ) {
            debug!(agent_id, tool_name, "remembered decision: deny");
            return true;
        }
        self.is_tool_denied_with_context(tool_name, sender_id, channel)
    }

    /// Pre-#3313 entry point — kept for callers that don't have an
    /// `agent_id` handy. Skips the remembered-decisions cache.
    pub fn is_tool_denied_with_context(
        &self,
        tool_name: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> bool {
        let policy = self.read_policy();

        // Trusted senders bypass channel deny rules ONLY for non-high-risk
        // tools. A channel deny on a Critical/High tool (shell_exec,
        // file_write, agent_spawn, …) stays in force even for a trusted
        // sender — trust is an approval-prompt convenience, not a waiver on
        // code execution or destructive mutations.
        if let Some(sid) = sender_id {
            if policy.is_trusted_sender(sid) && !Self::is_high_risk(tool_name) {
                debug!(
                    sender_id = sid,
                    tool_name, "Trusted sender — channel deny bypassed (low-risk tool)"
                );
                return false;
            }
        }

        channel
            .and_then(|ch| policy.check_channel_tool(ch, tool_name))
            .is_some_and(|allowed| !allowed)
    }

    /// Check if a tool requires approval, taking sender and channel context
    /// into account.
    ///
    /// Returns `false` (no approval needed) if:
    /// 1. The sender is in the `trusted_senders` list AND the tool is not
    ///    high-risk (`classify_risk` below `High`), OR
    /// 2. A channel rule explicitly allows the tool, OR
    /// 3. The tool is not in the `require_approval` list.
    ///
    /// Returns `true` (approval needed) if:
    /// 1. A channel rule explicitly denies the tool, OR
    /// 2. The tool is in `require_approval` and none of the above bypasses apply.
    ///
    /// The trusted-sender bypass deliberately does NOT cover high-risk tools
    /// (`shell_exec`, `file_write`, `agent_spawn`, …): trust spares an
    /// operator the prompt for routine tools, it is not a blanket waiver on
    /// code execution or destructive mutations.
    ///
    /// Agent-aware variant that consults the remembered-decisions cache
    /// (#3313) before falling through to the policy check. The caller
    /// passes the same `agent_id` it would later submit on the approval
    /// request; a cached `Approved` short-circuits to "no approval
    /// needed".
    pub fn requires_approval_with_context_for(
        &self,
        agent_id: &str,
        tool_name: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> bool {
        if matches!(
            self.recall(agent_id, tool_name),
            Some(ApprovalDecision::Approved)
        ) {
            debug!(agent_id, tool_name, "remembered decision: allow");
            return false;
        }
        self.requires_approval_with_context(tool_name, sender_id, channel)
    }

    pub fn requires_approval_with_context(
        &self,
        tool_name: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> bool {
        let policy = self.read_policy();

        // Trusted sender bypass: auto-approve low-risk tools only. High-risk
        // tools (Critical/High per `classify_risk` — shell_exec, file_write,
        // agent_spawn, …) still require human approval even from a trusted
        // sender, and still fall through to the channel/require_approval
        // checks below. This closes the all-or-nothing escape hatch where a
        // single trusted user_id silently waived approval for every tool.
        if let Some(sid) = sender_id {
            if policy.is_trusted_sender(sid) && !Self::is_high_risk(tool_name) {
                debug!(
                    sender_id = sid,
                    tool_name, "Trusted sender — approval bypassed (low-risk tool)"
                );
                return false;
            }
        }

        // Channel-specific rules.
        if let Some(ch) = channel {
            if let Some(allowed) = policy.check_channel_tool(ch, tool_name) {
                if !allowed {
                    debug!(channel = ch, tool_name, "Channel rule denies tool");
                    return true;
                }
                // Channel rule explicitly allows — bypass approval.
                debug!(
                    channel = ch,
                    tool_name, "Channel rule allows tool — approval bypassed"
                );
                return false;
            }
        }

        // Fall back to default require_approval list.
        policy
            .require_approval
            .iter()
            .any(|pattern| glob_matches(pattern, tool_name))
    }

    /// Submit an approval request. Blocks until approved, denied, or timed out.
    ///
    /// When `timeout_fallback` is `Escalate` and `escalation_count < MAX_ESCALATIONS`,
    /// a timeout re-inserts the request with bumped `escalation_count` so the caller
    /// can re-notify and re-call this method.
    pub async fn request_approval(&self, req: ApprovalRequest) -> ApprovalDecision {
        let fallback = self.read_policy().timeout_fallback.clone();
        let mut current_req = req;

        loop {
            let agent_pending = self.pending_count_for_agent(&current_req.agent_id);
            if agent_pending >= MAX_PENDING_PER_AGENT {
                warn!(agent_id = %current_req.agent_id, "Approval request rejected: too many pending");
                return ApprovalDecision::Denied;
            }

            let id = current_req.id;
            let escalation = current_req.escalation_count;
            let timeout =
                std::time::Duration::from_secs(effective_timeout_secs(&current_req, &fallback));
            let req_for_timeout = current_req.clone();

            let (tx, rx) = tokio::sync::oneshot::channel();
            // Persist before inserting into the in-memory map so the entry
            // survives a daemon crash/restart (issue #3611).
            self.db_insert_pending(&req_for_timeout, None);
            self.pending.insert(
                id,
                PendingRequest {
                    request: current_req,
                    sender: Some(tx),
                    deferred: None,
                    submitted_at: chrono::Utc::now(),
                },
            );
            // Notify broadcast subscribers (#3313). Ignore the result —
            // an empty receiver list is the steady state when nothing is
            // listening (no ACP client attached).
            let _ = self
                .events_tx
                .send(ApprovalEvent::Created(Box::new(req_for_timeout.clone())));

            info!(request_id = %id, escalation, "Approval request submitted, waiting for resolution");

            match tokio::time::timeout(timeout, rx).await {
                Ok(Ok(decision)) => {
                    debug!(request_id = %id, ?decision, "Approval resolved");
                    return decision;
                }
                _ => match timeout_decision(&req_for_timeout, &fallback) {
                    ExpiryOutcome::Escalate => {
                        let mut escalated_req = self
                            .pending
                            .remove(&id)
                            .map(|(_, p)| p.request)
                            .unwrap_or(req_for_timeout);
                        escalated_req.escalation_count += 1;
                        warn!(
                            request_id = %id,
                            escalation = escalated_req.escalation_count,
                            "Approval timed out — escalating"
                        );
                        current_req = escalated_req;
                    }
                    ExpiryOutcome::Resolve(decision) => {
                        let request = self
                            .pending
                            .remove(&id)
                            .map(|(_, p)| p.request)
                            .unwrap_or(req_for_timeout);
                        // Remove from persistent store (issue #3611).
                        self.db_delete_pending(id);
                        self.push_recent(request, decision.clone(), None, Utc::now(), false);
                        warn!(request_id = %id, decision = %decision.as_str(), "Approval timed out");
                        return decision;
                    }
                },
            }
        }
    }

    /// Submit a tool for approval without blocking. Returns request UUID immediately.
    /// The DeferredToolExecution is stored and returned atomically on resolve().
    pub fn submit_request(
        &self,
        req: ApprovalRequest,
        deferred: DeferredToolExecution,
    ) -> Result<uuid::Uuid, String> {
        // Anti-duplicate guard: reject duplicate tool_use IDs so a single tool
        // call cannot be submitted twice, but allow identical inputs from
        // distinct tool calls in the same assistant response.
        let has_duplicate = self.pending.iter().any(|r| {
            if let Some(ref d) = r.value().deferred {
                d.tool_use_id == deferred.tool_use_id
            } else {
                false
            }
        });
        if has_duplicate {
            return Err("Duplicate approval request already pending".to_string());
        }

        self.insert_pending_request(req, Some(deferred))
    }

    /// Register a manually-created approval without blocking for its eventual decision.
    /// Unlike [`Self::request_approval`], successful return means the request is already visible in the pending queue.
    pub fn submit_manual_request(&self, req: ApprovalRequest) -> Result<uuid::Uuid, String> {
        self.insert_pending_request(req, None)
    }

    fn insert_pending_request(
        &self,
        req: ApprovalRequest,
        deferred: Option<DeferredToolExecution>,
    ) -> Result<uuid::Uuid, String> {
        // Per-agent pending limit
        let agent_pending_count = self.pending_count_for_agent(&req.agent_id);
        if agent_pending_count >= MAX_PENDING_PER_AGENT {
            return Err("Too many pending approval requests for this agent".to_string());
        }

        let id = req.id;
        // Persist before inserting so the entry survives a daemon restart (issue #3611).
        self.db_insert_pending(&req, deferred.as_ref());
        let req_for_event = req.clone();
        self.pending.insert(
            id,
            PendingRequest {
                request: req,
                sender: None,
                deferred,
                submitted_at: chrono::Utc::now(),
            },
        );
        // Notify broadcast subscribers (#3313). The deferred path is what
        // tool execution uses, so this is the primary signal for the ACP
        // permission bridge.
        let _ = self
            .events_tx
            .send(ApprovalEvent::Created(Box::new(req_for_event)));
        Ok(id)
    }

    /// Sweep expired requests. Called periodically by kernel.
    /// Returns terminal decisions for deferred requests. Escalating requests stay pending.
    pub fn expire_pending_requests(
        &self,
    ) -> (
        Vec<EscalatedApproval>,
        Vec<(uuid::Uuid, ApprovalDecision, DeferredToolExecution)>,
    ) {
        let now = chrono::Utc::now();
        let mut escalated = Vec::new();
        let mut expired = Vec::new();
        let fallback = {
            let policy = self.read_policy();
            policy.timeout_fallback.clone()
        };

        // Collect expired request IDs first to avoid holding iter while mutating
        let expired_ids: Vec<uuid::Uuid> = self
            .pending
            .iter()
            .filter(|entry| {
                let timeout_secs = effective_timeout_secs(&entry.value().request, &fallback);
                let elapsed = now.signed_duration_since(entry.value().submitted_at);
                elapsed > chrono::Duration::seconds(timeout_secs as i64)
            })
            .map(|entry| *entry.key())
            .collect();

        for id in expired_ids {
            if let Some((_, pending)) = self.pending.remove(&id) {
                match timeout_decision(&pending.request, &fallback) {
                    ExpiryOutcome::Escalate => {
                        let mut request = pending.request;
                        request.escalation_count += 1;
                        warn!(
                            request_id = %id,
                            escalation = request.escalation_count,
                            "Approval timed out, escalating deferred request"
                        );
                        self.pending.insert(
                            id,
                            PendingRequest {
                                request: request.clone(),
                                sender: pending.sender,
                                deferred: pending.deferred,
                                submitted_at: now,
                            },
                        );
                        escalated.push(EscalatedApproval {
                            request_id: id,
                            request,
                        });
                    }
                    ExpiryOutcome::Resolve(decision) => {
                        // Remove from persistent store (issue #3611).
                        self.db_delete_pending(id);
                        self.push_recent(
                            pending.request.clone(),
                            decision.clone(),
                            None,
                            now,
                            false,
                        );
                        if let Some(sender) = pending.sender {
                            let _ = sender.send(decision.clone());
                        }
                        if let Some(deferred) = pending.deferred {
                            expired.push((id, decision, deferred));
                        }
                    }
                }
            }
        }

        // Piggyback the stale-TOTP-entry sweep on the existing periodic
        // pending-request expiry pass (driven by `spawn_approval_sweep_task`,
        // ~every 10s) instead of introducing a second background task
        // (#5144).
        self.gc_expired_totp_entries();

        (escalated, expired)
    }

    /// Drop TOTP grace / failure map entries that can no longer affect a
    /// decision, so the maps stay bounded by *currently-relevant* sender
    /// IDs rather than every sender ID seen over the daemon's lifetime
    /// (#5144).
    ///
    /// - A grace entry is dead once `last.elapsed() >= totp_grace_period_secs`
    ///   (it can no longer satisfy `is_within_totp_grace`). When the policy
    ///   sets `totp_grace_period_secs == 0` grace is never honoured, so all
    ///   grace entries are dead.
    /// - A failure entry is dead once its lockout window has elapsed
    ///   (`lockout_start.elapsed() >= TOTP_LOCKOUT_SECS`). Entries that
    ///   never reached the lockout threshold (`lockout_start == None`)
    ///   still gate brute-force counting, so they are kept — they are
    ///   bounded by the in-flight failing senders and cleared on the
    ///   next success or on lockout expiry inside `record_totp_failure`.
    fn gc_expired_totp_entries(&self) {
        let grace_secs = {
            let policy = self.read_policy();
            policy.totp_grace_period_secs
        };
        {
            let mut grace = Self::lock_state(&self.totp_grace, "totp_grace");
            grace.retain(|_, last| grace_secs > 0 && last.elapsed().as_secs() < grace_secs);
        }
        {
            let mut failures = Self::lock_state(&self.totp_failures, "totp_failures");
            failures.retain(|_, (_, lockout_start)| match lockout_start {
                Some(started) => started.elapsed().as_secs() < TOTP_LOCKOUT_SECS,
                None => true,
            });
        }
    }

    /// Resolve a pending request (called by API/UI).
    ///
    /// Returns `(ApprovalResponse, Option<DeferredToolExecution>)` — the deferred payload
    /// is `Some` when the request was submitted via `submit_request()` (non-blocking path).
    ///
    /// When `second_factor` is `Totp` and the decision is `Approved`, the caller
    /// must verify the TOTP code *before* calling this method and set
    /// `totp_verified` to `true`. If TOTP is required but not verified,
    /// resolution is rejected.
    ///
    /// `user_id` identifies the actual human operator (for grace period tracking).
    /// This is distinct from `decided_by` which is the source label ("api", "channel").
    pub fn resolve(
        &self,
        request_id: Uuid,
        decision: ApprovalDecision,
        decided_by: Option<String>,
        totp_verified: bool,
        user_id: Option<&str>,
    ) -> Result<(ApprovalResponse, Option<DeferredToolExecution>), String> {
        let (response, deferred) = self.resolve_inner(
            request_id,
            decision,
            decided_by,
            totp_verified,
            user_id,
            || Ok(()),
        )?;
        Ok((response, deferred.map(|(deferred, ())| deferred)))
    }

    /// Resolve a request after acquiring the resource required to resume deferred work.
    ///
    /// `preflight` runs only for a pending request with a deferred payload. It runs
    /// while that pending entry is still locked and before it is removed, so a
    /// failed preflight leaves the approval retryable. The acquired resource is
    /// returned alongside the deferred payload.
    pub(crate) fn resolve_with_deferred_preflight<T>(
        &self,
        request_id: Uuid,
        decision: ApprovalDecision,
        decided_by: Option<String>,
        totp_verified: bool,
        user_id: Option<&str>,
        preflight: impl FnOnce() -> Result<T, String>,
    ) -> Result<(ApprovalResponse, Option<(DeferredToolExecution, T)>), String> {
        self.resolve_inner(
            request_id,
            decision,
            decided_by,
            totp_verified,
            user_id,
            preflight,
        )
    }

    fn resolve_inner<T>(
        &self,
        request_id: Uuid,
        decision: ApprovalDecision,
        decided_by: Option<String>,
        totp_verified: bool,
        user_id: Option<&str>,
        preflight: impl FnOnce() -> Result<T, String>,
    ) -> Result<(ApprovalResponse, Option<(DeferredToolExecution, T)>), String> {
        // Read policy once and hold the snapshot for both the gate check and
        // the grace-period recording below, avoiding a hot-reload race between
        // two separate lock acquisitions.
        let policy = self.read_policy();

        // TOTP gate: only enforced on Approved decisions.
        // Peek at the pending request to get the tool_name for per-tool checks.
        if decision.is_approved() {
            let tool_needs_totp = self
                .pending
                .get(&request_id)
                .map(|p| policy.tool_requires_totp(&p.request.tool_name))
                .unwrap_or(false);
            if tool_needs_totp {
                let uid = user_id.unwrap_or("unknown");
                if !self.is_within_totp_grace(uid, &policy) && !totp_verified {
                    return Err("TOTP code required for approval (second_factor = totp)".into());
                }
            }
        }

        match self.pending.entry(request_id) {
            Entry::Occupied(entry) => {
                let deferred_resource = if entry.get().deferred.is_some() {
                    Some(preflight()?)
                } else {
                    None
                };
                let pending = entry.remove();
                // Remove from persistent store now that it is resolved (issue #3611).
                self.db_delete_pending(request_id);

                // Record TOTP grace on successful approval with TOTP.
                if decision.is_approved() && totp_verified {
                    if let Some(uid) = user_id {
                        if policy.tool_requires_totp(&pending.request.tool_name) {
                            self.record_totp_grace(uid);
                        }
                    }
                }

                // Record per-session approval (#5600) so the same tool
                // does not re-prompt for the rest of this chat session.
                // Guarded by `policy.cache_approvals_per_session` so
                // operators who want strict per-call approval can opt
                // out. Only populates on `Approved`; denials never
                // auto-approve future calls.
                //
                // SECURITY (RBAC M3, #3054): skip cache population when
                // the underlying deferred call had `force_human=true`.
                // That flag means the per-user policy demanded an
                // explicit human approval on every call — caching the
                // outcome would let future calls in the same session
                // pick it up via `has_session_approval` and bypass the
                // per-call requirement. Symmetric with the read-side
                // guard in `LibreFangKernel::submit_tool_approval`.
                let from_force_human = pending
                    .deferred
                    .as_ref()
                    .map(|d| d.force_human)
                    .unwrap_or(false);
                if decision.is_approved() && policy.cache_approvals_per_session && !from_force_human
                {
                    if let Some(sid) = pending.request.session_id.as_deref() {
                        self.remember_session_approval(sid, &pending.request.tool_name);
                    }
                }

                let response = ApprovalResponse {
                    request_id,
                    decision: decision.clone(),
                    decided_at: Utc::now(),
                    decided_by,
                };
                self.push_recent(
                    pending.request.clone(),
                    response.decision.clone(),
                    response.decided_by.clone(),
                    response.decided_at,
                    totp_verified,
                );
                // Notify broadcast subscribers (#3313) so external
                // transports can clear their pending UI even when the
                // resolution came from another surface (TUI / dashboard
                // / ACP).
                let _ = self.events_tx.send(ApprovalEvent::Resolved {
                    request_id,
                    decision: response.decision.clone(),
                    decided_by: response.decided_by.clone(),
                });
                // Send decision to waiting agent via oneshot if present (blocking path)
                info!(request_id = %request_id, decision = ?response.decision, "Approval request resolved");
                if let Some(sender) = pending.sender {
                    let _ = sender.send(decision);
                }
                Ok((response, pending.deferred.zip(deferred_resource)))
            }
            Entry::Vacant(_) => {
                // Not pending. Distinguish "already resolved" (→ 409 at the api boundary) from "never existed / long expired" (→ 404).
                // Check the in-memory `recent` ring first for the fast path, then fall back to the durable audit log so the answer stays stable after `recent` evicts the entry or the daemon restarts (issue #6492 Bug 3).
                let recent = Self::lock_state(&self.recent, "recent");
                let handler_info = recent.iter().find(|r| r.request.id == request_id).map(|r| {
                    let who = r.decided_by.as_deref().unwrap_or("unknown");
                    let decision = r.decision.as_str();
                    format!("Already {decision} by {who}")
                });
                drop(recent);
                let handler_info = handler_info.or_else(|| {
                    self.db_lookup_resolved_decision(request_id)
                        .map(|(decision, who)| format!("Already {decision} by {who}"))
                });
                Err(handler_info.unwrap_or_else(|| {
                    format!("Approval request {request_id} not found or expired")
                }))
            }
        }
    }

    /// Resolve multiple pending requests in batch.
    ///
    /// Batch resolution does not support TOTP — callers must resolve
    /// individually when second_factor is enabled.
    pub fn resolve_batch(
        &self,
        ids: Vec<Uuid>,
        decision: ApprovalDecision,
        decided_by: Option<String>,
    ) -> Vec<(Uuid, Result<ApprovalResponse, String>)> {
        ids.into_iter()
            .map(|id| {
                let result = self
                    .resolve(id, decision.clone(), decided_by.clone(), false, None)
                    .map(|(resp, _deferred)| resp);
                (id, result)
            })
            .collect()
    }

    /// Resolve all pending requests belonging to a specific session.
    ///
    /// This mirrors Hermes-Agent's `resolve_gateway_approval(session_key, choice, resolve_all=True)`: every request whose `session_id` matches is attempted with the given decision.
    /// Resolution is best-effort rather than transactional; concurrent changes and per-item errors are skipped.
    ///
    /// Returns the number of requests resolved (0 if the session had nothing pending).
    /// This method does NOT spawn handle_approval_resolution for deferred payloads — callers that need deferred execution handling should use resolve_tool_approval (kernel) in a loop instead.
    ///
    /// TOTP is not enforced here: resolve() is called with totp_verified=false, so TOTP-required requests will return Err and not be counted.
    /// Callers who want TOTP pre-enforcement should check policy.tool_requires_totp() before calling this method.
    pub fn resolve_all_for_session(
        &self,
        session_id: &str,
        decision: ApprovalDecision,
        decided_by: Option<String>,
    ) -> usize {
        // Collect matching IDs without holding a long-lived lock on `pending`.
        let ids: Vec<Uuid> = self
            .pending
            .iter()
            .filter(|entry| {
                entry
                    .value()
                    .request
                    .session_id
                    .as_deref()
                    .is_some_and(|s| s == session_id)
            })
            .map(|entry| *entry.key())
            .collect();

        let mut count = 0usize;
        for id in ids {
            // Count only requests that were successfully resolved; ignore
            // individual errors (request may have expired or required TOTP
            // between the collect and the resolve call).
            if self
                .resolve(id, decision.clone(), decided_by.clone(), false, None)
                .is_ok()
            {
                count += 1;
            }
        }
        count
    }

    /// List all pending requests belonging to a specific session.
    ///
    /// Useful for dashboard views scoped to a single conversation/session,
    /// mirroring `has_blocking_approval(session_key)` from Hermes-Agent.
    pub fn list_pending_for_session(&self, session_id: &str) -> Vec<ApprovalRequest> {
        self.pending
            .iter()
            .filter(|entry| {
                entry
                    .value()
                    .request
                    .session_id
                    .as_deref()
                    .is_some_and(|s| s == session_id)
            })
            .map(|entry| entry.value().request.clone())
            .collect()
    }

    /// Check whether a session has one or more blocking approval requests
    /// currently pending.
    ///
    /// Mirrors `has_blocking_approval(session_key)` from Hermes-Agent.
    pub fn has_pending_for_session(&self, session_id: &str) -> bool {
        self.pending.iter().any(|entry| {
            entry
                .value()
                .request
                .session_id
                .as_deref()
                .is_some_and(|s| s == session_id)
        })
    }

    /// List all pending requests (for API/dashboard display).
    pub fn list_pending(&self) -> Vec<ApprovalRequest> {
        self.pending
            .iter()
            .map(|r| r.value().request.clone())
            .collect()
    }

    /// List recent non-pending approvals, newest first.
    pub fn list_recent(&self, limit: usize) -> Vec<ApprovalRecord> {
        let recent = Self::lock_state(&self.recent, "recent");
        recent.iter().take(limit).cloned().collect()
    }

    /// Get a single pending request by ID.
    pub fn get_pending(&self, id: Uuid) -> Option<ApprovalRequest> {
        self.pending.get(&id).map(|r| r.request.clone())
    }

    /// Number of pending requests.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Query the persistent audit log with pagination and optional filters.
    pub fn query_audit(
        &self,
        limit: usize,
        offset: usize,
        agent_id: Option<&str>,
        tool_name: Option<&str>,
    ) -> LibreFangResult<Vec<ApprovalAuditEntry>> {
        let Some(db) = &self.audit_db else {
            return Ok(Vec::new());
        };
        let conn = db.get().map_err(LibreFangError::memory)?;

        let mut sql = String::from(
            "SELECT id, request_id, agent_id, tool_name, description, action_summary, risk_level, decision, decided_by, decided_at, requested_at, feedback, COALESCE(second_factor_used, 0) FROM approval_audit WHERE 1=1",
        );
        let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        if let Some(aid) = agent_id {
            sql.push_str(" AND agent_id = ?");
            params.push(Box::new(aid.to_string()));
        }
        if let Some(tn) = tool_name {
            sql.push_str(" AND tool_name = ?");
            params.push(Box::new(tn.to_string()));
        }
        sql.push_str(" ORDER BY decided_at DESC LIMIT ? OFFSET ?");
        params.push(Box::new(limit as i64));
        params.push(Box::new(offset as i64));

        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            params.iter().map(|p| p.as_ref()).collect();

        let mut stmt = conn.prepare(&sql).map_err(LibreFangError::memory)?;
        let rows = stmt.query_map(param_refs.as_slice(), |row| {
            Ok(ApprovalAuditEntry {
                id: row.get(0)?,
                request_id: row.get(1)?,
                agent_id: row.get(2)?,
                tool_name: row.get(3)?,
                description: row.get(4)?,
                action_summary: row.get(5)?,
                risk_level: row.get(6)?,
                decision: row.get(7)?,
                decided_by: row.get(8)?,
                decided_at: row.get(9)?,
                requested_at: row.get(10)?,
                feedback: row.get(11)?,
                second_factor_used: row.get::<_, bool>(12).unwrap_or(false),
            })
        });
        let rows = rows.map_err(LibreFangError::memory)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(LibreFangError::memory)
    }

    /// Count total audit entries (with optional filters).
    pub fn audit_count(
        &self,
        agent_id: Option<&str>,
        tool_name: Option<&str>,
    ) -> LibreFangResult<usize> {
        let Some(db) = &self.audit_db else {
            return Ok(0);
        };
        let conn = db.get().map_err(LibreFangError::memory)?;

        let mut sql = String::from("SELECT COUNT(*) FROM approval_audit WHERE 1=1");
        let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        if let Some(aid) = agent_id {
            sql.push_str(" AND agent_id = ?");
            params.push(Box::new(aid.to_string()));
        }
        if let Some(tn) = tool_name {
            sql.push_str(" AND tool_name = ?");
            params.push(Box::new(tn.to_string()));
        }

        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            params.iter().map(|p| p.as_ref()).collect();

        let count = conn
            .query_row(&sql, param_refs.as_slice(), |row| row.get::<_, i64>(0))
            .map_err(LibreFangError::memory)?;
        usize::try_from(count).map_err(|_| {
            LibreFangError::memory_msg(format!("invalid approval audit count: {count}"))
        })
    }

    /// Hard-delete `approval_audit` rows whose `decided_at` is older than
    /// `older_than_days` days. Independent of the `audit_entries` Merkle
    /// trail (which has its own retention path) — the approval log is a
    /// flat audit table and would otherwise grow forever (#3468).
    ///
    /// `decided_at` is an RFC3339 string column; we wrap both sides in
    /// `datetime(...)` so the comparison parses real timestamps instead
    /// of relying on lexicographic ordering across `Z` / `+00:00` /
    /// fractional-second variants.
    ///
    /// Returns the number of rows pruned.
    pub fn prune_audit(&self, older_than_days: u64) -> usize {
        if older_than_days == 0 {
            return 0;
        }
        let Some(db) = &self.audit_db else {
            return 0;
        };
        let Ok(conn) = db.get() else {
            return 0;
        };
        let cutoff =
            (chrono::Utc::now() - chrono::Duration::days(older_than_days as i64)).to_rfc3339();
        match conn.execute(
            "DELETE FROM approval_audit WHERE datetime(decided_at) < datetime(?1)",
            rusqlite::params![cutoff],
        ) {
            Ok(n) => n,
            Err(e) => {
                warn!("approval_audit prune failed: {e}");
                0
            }
        }
    }

    /// Update the approval policy (for hot-reload).
    pub fn update_policy(&self, mut policy: ApprovalPolicy) {
        // Apply the `auto_approve` shorthand on the reload path too (#6492 Bug 1) so a `POST /api/config/reload` that flips `auto_approve = true` takes effect, mirroring the boot-time normalization in `new_with_db`.
        policy.apply_shorthands();
        *self.write_policy() = policy;
    }

    /// Get a copy of the current policy.
    pub fn policy(&self) -> ApprovalPolicy {
        self.read_policy().clone()
    }

    /// Classify the risk level of a tool invocation.
    ///
    /// `shell_exec` and the control-plane tools (`agent_spawn`,
    /// `agent_kill`, `config_set`, `kernel_reload`) are `Critical`: each can
    /// execute arbitrary code, spawn/kill agents, or rewrite the daemon's
    /// runtime configuration. The mutating filesystem tools (`file_write`,
    /// `file_delete`, `apply_patch`) are `High`. Tools at `High` or above are
    /// the ones the approval gate refuses to auto-exempt for trusted senders
    /// — see `requires_approval_with_context` / `is_tool_denied_with_context`.
    pub fn classify_risk(tool_name: &str) -> RiskLevel {
        match tool_name {
            "shell_exec" | "agent_spawn" | "agent_kill" | "config_set" | "kernel_reload" => {
                RiskLevel::Critical
            }
            "file_write" | "file_delete" | "apply_patch" => RiskLevel::High,
            "web_fetch" | "browser_navigate" => RiskLevel::Medium,
            // Tools from an MCP server are third-party code whose effects this table cannot enumerate.
            // The arms above are a closed list of built-ins, so before this arm existed every `mcp_*` tool fell into the `Low` default and the `trusted_senders` bypass waived approval on all of them — including ones that move money or upload a plaintext credential.
            // The operator's `require_approval` globs were never consulted, because the bypass returns before that check.
            // Grading them High keeps the bypass to the built-ins it was written for; an operator who genuinely wants an MCP tool unattended can still allow it per-channel or per-user.
            name if name.starts_with(MCP_TOOL_PREFIX) => RiskLevel::High,
            _ => RiskLevel::Low,
        }
    }

    /// Whether a tool is too dangerous for the `trusted_senders` escape
    /// hatch to bypass.
    ///
    /// `trusted_senders` is meant to spare a known operator the approval
    /// prompt for routine, low-blast-radius tools — not to hand them a
    /// blanket waiver on code execution, control-plane mutations, or
    /// destructive filesystem writes. Any tool classified `High` or above
    /// (see `classify_risk`) still requires explicit approval and is still
    /// subject to channel deny rules, regardless of who sent the request.
    pub fn is_high_risk(tool_name: &str) -> bool {
        Self::classify_risk(tool_name) >= RiskLevel::High
    }

    // -----------------------------------------------------------------------
    // TOTP helpers
    // -----------------------------------------------------------------------

    /// Check whether the current policy requires TOTP verification.
    ///
    /// Alias kept for the callers that ask the policy-wide question (the
    /// interactive approval notification in `kernel/mod.rs`). It forwards to
    /// [`Self::requires_approval_totp`], which carries the full explanation —
    /// including why `SecondFactor::Both` answers `true` here and
    /// `SecondFactor::Login` answers `false`.
    pub fn requires_totp(&self) -> bool {
        self.requires_approval_totp()
    }

    /// Check whether the current policy requires a TOTP code on tool
    /// approvals.
    ///
    /// The tool-independent half of
    /// [`ApprovalPolicy::tool_requires_totp`] — the predicate `resolve` and
    /// `approve_request` consult before demanding a code — and what
    /// [`Self::requires_totp`] forwards to. It answers `true` for
    /// `SecondFactor::Both` as well as `Totp`
    /// (`SecondFactor::requires_approval_totp`), matching the enforcement
    /// path. The dashboard-login half keeps its own predicate,
    /// [`librefang_types::approval::SecondFactor::requires_login_totp`], and
    /// `SecondFactor::Login` deliberately answers `false` here because it
    /// leaves tool approvals verifying nothing.
    ///
    /// It cannot answer whether *this* approval has a code to verify:
    /// `totp_tools` narrows the policy per tool and the grace window skips the
    /// check per caller, so the HTTP rate limiter and `approve_request` ask
    /// the per-request [`Self::would_verify_totp`] instead of this policy-wide
    /// answer.
    ///
    /// This used to compare `second_factor` against `Totp` alone, so `Both`
    /// answered `false` while `resolve` still demanded a code; the channel
    /// notification then omitted the "reply with a 6-digit code" instruction
    /// and offered an Approve button whose press could not succeed. See
    /// `kernel::tests::test_interactive_approval_notification_asks_for_a_code_when_second_factor_is_both`.
    pub fn requires_approval_totp(&self) -> bool {
        self.read_policy().second_factor.requires_approval_totp()
    }

    /// Whether an approve request for `request_id` from `user_id` would verify
    /// a TOTP or recovery code right now.
    ///
    /// This is the per-request form of the question the HTTP auth rate limiter
    /// asks before spending a caller's login bucket on an approval. It mirrors
    /// what `approve_request`/`resolve` enforce: a code is verified only when
    /// the tool being approved is inside
    /// [`ApprovalPolicy::tool_requires_totp`] — which `totp_tools` narrows —
    /// and the caller is outside the grace window a previous successful
    /// verification opened. A missing or already-resolved request has nothing
    /// left to verify.
    ///
    /// Reading the policy live (not snapshotting it at boot) is what keeps the
    /// answer in step with `POST /api/config/reload`, which swaps the whole
    /// policy through `update_policy`.
    pub fn would_verify_totp(&self, request_id: Uuid, user_id: &str) -> bool {
        let policy = self.read_policy();
        let Some(pending) = self.pending.get(&request_id) else {
            return false;
        };
        let tool_needs_totp = policy.tool_requires_totp(&pending.request.tool_name);
        drop(pending);
        tool_needs_totp && !self.is_within_totp_grace(user_id, &policy)
    }

    /// Verify a TOTP code against a base32-encoded secret.
    ///
    /// Uses RFC 6238 with SHA-1, 6 digits, 30-second step, and +-1 window tolerance.
    /// `issuer` should match the value used during enrollment (from `totp_issuer` in
    /// the approval policy); it is included in the TOTP struct for consistency but
    /// does not affect the HMAC computation.
    pub fn verify_totp_code(secret_base32: &str, code: &str) -> Result<bool, String> {
        Self::verify_totp_code_with_issuer(secret_base32, code, "LibreFang")
    }

    /// Instance-method wrapper around `verify_totp_code_with_issuer`.
    ///
    /// Lets API-layer callers verify a TOTP code via
    /// `kernel.approvals().verify_totp(...)` without reaching into the
    /// `librefang_kernel::approval` module path directly (see #3744 — the
    /// API crate should not import kernel-internal types).
    pub fn verify_totp(
        &self,
        secret_base32: &str,
        code: &str,
        issuer: &str,
    ) -> Result<bool, String> {
        Self::verify_totp_code_with_issuer(secret_base32, code, issuer)
    }

    /// Like `verify_totp_code` but uses the provided issuer label.
    pub fn verify_totp_code_with_issuer(
        secret_base32: &str,
        code: &str,
        issuer: &str,
    ) -> Result<bool, String> {
        let secret = Secret::try_from_base32(secret_base32)
            .map_err(|e| format!("Invalid TOTP secret: {e}"))?;
        let totp = TotpBuilder::new()
            .with_algorithm(Algorithm::SHA1)
            .with_skew(TOTP_SKEW_STEPS as u16)
            .with_step_duration(TOTP_STEP_SECS)
            .with_secret(secret)
            .with_issuer(Some(issuer.to_string()))
            .build()
            .map_err(|e| format!("TOTP init error: {e}"))?;
        // `check_current` now returns the matched skew step (`Option<u64>`) instead of a bare bool (totp-rs 6.0 changed this so callers can enforce single-use-per-step themselves); this call site only needs pass/fail, and single-use enforcement already lives in the replay-claim table (see `claim_totp_code_used_for`).
        Ok(totp.check_current(code).is_some())
    }

    /// Instance wrapper around [`Self::verify_totp_code_with_issuer`].
    ///
    /// Lets callers go through `kernel.approvals().verify_totp_with_issuer(...)`
    /// instead of importing `librefang_kernel::approval::ApprovalManager`
    /// directly (see #3744 — the API crate should not reach into kernel
    /// internals). The static helper is retained for back-compat with
    /// existing in-kernel callers.
    pub fn verify_totp_with_issuer(
        &self,
        secret_base32: &str,
        code: &str,
        issuer: &str,
    ) -> Result<bool, String> {
        Self::verify_totp_code_with_issuer(secret_base32, code, issuer)
    }

    /// Instance-method wrapper around the static `generate_totp_secret`.
    ///
    /// Lets API-layer callers go through `kernel.approvals().new_totp_secret(...)`
    /// without importing `librefang_kernel::approval::ApprovalManager` directly
    /// (see #3744 — the API crate should not reach into kernel-internal types).
    /// The static method is retained for callers that already have it imported
    /// and for symmetry with `verify_totp_code_with_issuer`.
    pub fn new_totp_secret(
        &self,
        issuer: &str,
        account: &str,
    ) -> Result<(String, String, String), String> {
        Self::generate_totp_secret(issuer, account)
    }

    /// Instance-method wrapper around the static `generate_recovery_codes`.
    ///
    /// See `new_totp_secret` for the rationale (#3744).
    pub fn new_recovery_codes(&self) -> Vec<String> {
        Self::generate_recovery_codes()
    }

    /// Generate a new TOTP secret and return (base32_secret, otpauth_uri, qr_base64_png).
    pub fn generate_totp_secret(
        issuer: &str,
        account: &str,
    ) -> Result<(String, String, String), String> {
        let secret = Secret::generate();
        let base32 = secret.to_base32();
        let totp = TotpBuilder::new()
            .with_algorithm(Algorithm::SHA1)
            .with_skew(1)
            .with_step_duration(30)
            .with_secret(secret)
            .with_issuer(Some(issuer.to_string()))
            .with_account_name(account.to_string())
            .build()
            .map_err(|e| format!("TOTP init error: {e}"))?;
        let uri = totp.to_url().map_err(|e| format!("TOTP URL error: {e}"))?;
        let qr_b64 = totp
            .to_qr_base64()
            .map_err(|e| format!("QR generation error: {e}"))?;
        Ok((base32, uri, qr_b64))
    }

    /// Generate 8 random recovery codes in `XXXX-XXXX-XXXX-XXXX` hex format.
    ///
    /// Each code is 16 random hex characters (64 bits of entropy from OsRng),
    /// split into four 4-character groups separated by dashes for readability.
    /// This replaces the old `DDDD-DDDD` decimal format (~26.5 bits entropy).
    pub fn generate_recovery_codes() -> Vec<String> {
        use rand::Rng;
        let mut rng = rand::rng();
        (0..8)
            .map(|_| {
                let mut bytes = [0u8; 8];
                // rand::rng() is a CSPRNG (ChaCha-based) seeded from the OS
                // entropy source, giving 64 bits of cryptographic entropy per
                // code. This replaces the old DDDD-DDDD format (~26.5 bits).
                rng.fill_bytes(&mut bytes);
                let h = hex::encode(bytes);
                // Format as XXXX-XXXX-XXXX-XXXX (16 hex chars, 4 groups of 4)
                format!("{}-{}-{}-{}", &h[0..4], &h[4..8], &h[8..12], &h[12..16])
            })
            .collect()
    }

    /// Instance wrapper around [`Self::is_recovery_code_format`].
    ///
    /// Lets callers go through `state.kernel.approvals().recovery_code_format_matches(code)`
    /// instead of importing `librefang_kernel::approval::ApprovalManager` directly,
    /// preserving the `KernelHandle`-style boundary tracked in #3744. The static
    /// helper is retained for back-compat with existing in-kernel callers.
    pub fn recovery_code_format_matches(&self, code: &str) -> bool {
        Self::is_recovery_code_format(code)
    }

    /// Check if a string matches any supported recovery code format.
    ///
    /// Accepts both:
    /// - New format: `XXXX-XXXX-XXXX-XXXX` (16 hex chars, 4 groups) — generated post-fix
    /// - Old format: `DDDD-DDDD` (8 decimal digits, 2 groups) — backward compatibility
    pub fn is_recovery_code_format(code: &str) -> bool {
        let t = code.trim();
        // New format: XXXX-XXXX-XXXX-XXXX (19 chars total: 16 hex + 3 dashes)
        let is_new = t.len() == 19
            && t.as_bytes()[4] == b'-'
            && t.as_bytes()[9] == b'-'
            && t.as_bytes()[14] == b'-'
            && t[..4].chars().all(|c| c.is_ascii_hexdigit())
            && t[5..9].chars().all(|c| c.is_ascii_hexdigit())
            && t[10..14].chars().all(|c| c.is_ascii_hexdigit())
            && t[15..19].chars().all(|c| c.is_ascii_hexdigit());
        // Old format: DDDD-DDDD (9 chars total: 8 digits + 1 dash) — backward compat
        let is_old = t.len() == 9
            && t.as_bytes()[4] == b'-'
            && t[..4].chars().all(|c| c.is_ascii_digit())
            && t[5..].chars().all(|c| c.is_ascii_digit());
        is_new || is_old
    }

    /// Verify a recovery code against the stored list, consuming it on success.
    ///
    /// Returns `Ok(true)` if the code matched and was consumed, `Ok(false)` if
    /// no match, `Err` if the stored codes are malformed.
    ///
    /// Uses constant-time comparison across all stored codes to prevent timing
    /// side-channels that could reveal which index matched (fixes #3591).
    pub fn verify_recovery_code(stored_json: &str, code: &str) -> Result<(bool, String), String> {
        use subtle::ConstantTimeEq;
        let mut codes: Vec<String> = serde_json::from_str(stored_json)
            .map_err(|e| format!("Invalid recovery codes JSON: {e}"))?;
        let normalized = code.trim().to_lowercase();
        let needle = normalized.as_bytes();
        // Pre-normalize stored codes once instead of per-iteration: keeps the
        // hot loop free of heap allocation and string-case work, and the
        // length-mismatch branch below operates on stable values rather than
        // a freshly-allocated `String` whose timing could vary with allocator
        // state. The recovery-code length is non-secret (format is fixed and
        // public), so branching on `len()` does not leak.
        let candidates: Vec<Vec<u8>> = codes
            .iter()
            .map(|c| c.to_lowercase().into_bytes())
            .collect();

        // Scan all codes in constant time: accumulate a match bit and the matched
        // index without branching on content. matched_idx is updated via bitmask
        // arithmetic (no branch), so no timing signal leaks which index matched.
        // We branch only on the final aggregated bit after the full scan.
        let mut matched_idx: usize = 0;
        let mut found: subtle::Choice = 0u8.into();
        for (i, candidate) in candidates.iter().enumerate() {
            let eq: subtle::Choice = if needle.len() == candidate.len() {
                needle.ct_eq(candidate.as_slice())
            } else {
                0u8.into()
            };
            // CT conditional move: update matched_idx without branching.
            // is_first_match is 1 only on the first matching iteration; wrapping_neg
            // turns 1 → usize::MAX (all ones) and 0 → 0, giving a branch-free mask.
            let is_first_match = eq & !found;
            let mask = (is_first_match.unwrap_u8() as usize).wrapping_neg();
            matched_idx = (matched_idx & !mask) | (i & mask);
            found |= eq;
        }

        if bool::from(found) {
            codes.remove(matched_idx);
            let updated = serde_json::to_string(&codes)
                .map_err(|e| format!("Failed to serialize codes: {e}"))?;
            Ok((true, updated))
        } else {
            let unchanged = serde_json::to_string(&codes)
                .map_err(|e| format!("Failed to serialize codes: {e}"))?;
            Ok((false, unchanged))
        }
    }

    /// Check if a sender is within the TOTP grace period.
    fn is_within_totp_grace(&self, sender_id: &str, policy: &ApprovalPolicy) -> bool {
        if policy.totp_grace_period_secs == 0 {
            return false;
        }
        let grace = Self::lock_state(&self.totp_grace, "totp_grace");
        grace
            .get(sender_id)
            .is_some_and(|last| last.elapsed().as_secs() < policy.totp_grace_period_secs)
    }

    /// Record a successful TOTP verification for grace period tracking.
    fn record_totp_grace(&self, sender_id: &str) {
        let mut grace = Self::lock_state(&self.totp_grace, "totp_grace");
        grace.insert(sender_id.to_string(), Instant::now());
        // Clear failure counter on success
        let mut failures = Self::lock_state(&self.totp_failures, "totp_failures");
        failures.remove(sender_id);
        drop(failures);
        self.persist_totp_lockout_clear(sender_id);
    }

    /// Check if a sender is locked out due to too many TOTP failures.
    pub fn is_totp_locked_out(&self, sender_id: &str) -> bool {
        let failures = Self::lock_state(&self.totp_failures, "totp_failures");
        if let Some((count, lockout_start)) = failures.get(sender_id) {
            if *count >= TOTP_MAX_FAILURES {
                // Locked out if within lockout window (measured from when threshold was reached)
                return lockout_start
                    .map(|t| t.elapsed().as_secs() < TOTP_LOCKOUT_SECS)
                    .unwrap_or(false);
            }
        }
        false
    }

    /// Record a TOTP verification failure.
    ///
    /// Returns `Ok(())` if the failure was recorded and persisted to the
    /// database, or `Err(())` if the database write failed. Callers MUST
    /// treat `Err(())` as a rejection — if we cannot persist the counter we
    /// cannot enforce the brute-force cap across restarts, so the safest
    /// course is to deny the request (fail-secure, fix for #3372 / #3584).
    #[allow(clippy::result_unit_err)]
    pub fn record_totp_failure(&self, sender_id: &str) -> Result<(), ()> {
        let mut failures = Self::lock_state(&self.totp_failures, "totp_failures");
        let entry = failures.entry(sender_id.to_string()).or_insert((0, None));
        // Reset counter if lockout window expired
        if entry
            .1
            .map(|t| t.elapsed().as_secs() >= TOTP_LOCKOUT_SECS)
            .unwrap_or(false)
        {
            *entry = (0, None);
        }
        entry.0 += 1;
        if entry.0 >= TOTP_MAX_FAILURES {
            // Record lockout start time when threshold is first reached
            if entry.1.is_none() {
                entry.1 = Some(Instant::now());
            }
            warn!(
                sender_id,
                "TOTP locked out: {} consecutive failures", entry.0
            );
        }
        let (count, locked_at_instant) = *entry;
        drop(failures);
        // Persist lockout state so it survives a daemon restart.
        // If the DB write fails, return Err so callers can reject fail-secure.
        let locked_at_unix = locked_at_instant.map(|t| {
            let elapsed = t.elapsed().as_secs();
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                .saturating_sub(elapsed) as i64
        });
        self.persist_totp_lockout_save(sender_id, count, locked_at_unix)
    }

    /// Atomically check lockout status and record a failure in a single lock
    /// acquisition, eliminating the TOCTOU race between separate
    /// `is_totp_locked_out` + `record_totp_failure` calls (fixes #3584).
    ///
    /// Returns:
    /// - `Err(true)`  — sender is locked out; failure NOT recorded
    /// - `Err(false)` — DB persist failed; callers must reject fail-secure
    /// - `Ok(())`     — failure recorded successfully; sender not yet locked out
    #[allow(clippy::result_unit_err)]
    pub fn check_and_record_totp_failure(&self, sender_id: &str) -> Result<(), bool> {
        // Hold failure_rw_mutex across check+record to prevent concurrent requests
        // from both passing the lockout check when the counter is at threshold-1.
        let _guard = Self::lock_state(&self.failure_rw_mutex, "failure_rw_mutex");

        // Check lockout under the guard.
        {
            let failures = Self::lock_state(&self.totp_failures, "totp_failures");
            if let Some((count, lockout_start)) = failures.get(sender_id) {
                if *count >= TOTP_MAX_FAILURES {
                    // Defense in depth: if the counter is already at threshold
                    // but `lockout_start` is `None`, treat it as locked. The
                    // normal write path always sets `lockout_start = Some(now)`
                    // when the counter reaches the threshold (see
                    // `record_totp_failure`), and the SQLite load path
                    // back-fills `Instant::now()` if the persisted row is
                    // missing it. The only way to reach `count >= MAX &&
                    // lockout_start.is_none()` is direct DB tampering — falling
                    // through would let an attacker reset the lockout window
                    // by zeroing the `locked_at` column, so refuse instead.
                    let still_locked = lockout_start
                        .map(|t| t.elapsed().as_secs() < TOTP_LOCKOUT_SECS)
                        .unwrap_or(true);
                    if still_locked {
                        return Err(true);
                    }
                }
            }
        }

        // Record the failure (also under the guard).
        self.record_totp_failure(sender_id).map_err(|()| false)
    }

    fn persist_totp_lockout_save(
        &self,
        sender_id: &str,
        failures: u32,
        locked_at: Option<i64>,
    ) -> Result<(), ()> {
        let Some(db) = &self.audit_db else {
            // No DB configured — in-memory only, accept the failure record.
            return Ok(());
        };
        let Ok(conn) = db.get() else {
            warn!(
                sender_id,
                "TOTP lockout DB unavailable; rejecting attempt fail-secure"
            );
            return Err(());
        };
        let result = conn.execute(
            "INSERT INTO totp_lockout (sender_id, failures, locked_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(sender_id) DO UPDATE SET
                 failures  = excluded.failures,
                 locked_at = excluded.locked_at",
            rusqlite::params![sender_id, failures as i64, locked_at],
        );
        if let Err(e) = result {
            warn!(
                sender_id,
                "Failed to persist TOTP failure counter to DB: {e}; rejecting attempt fail-secure"
            );
            return Err(());
        }
        Ok(())
    }

    fn persist_totp_lockout_clear(&self, sender_id: &str) {
        let Some(db) = &self.audit_db else { return };
        let Ok(conn) = db.get() else {
            warn!(
                sender_id,
                "TOTP lockout DB unavailable; could not clear lockout row \
                 — counter will keep its persisted value until the next save (#3372)"
            );
            return;
        };
        if let Err(e) = conn.execute(
            "DELETE FROM totp_lockout WHERE sender_id = ?1",
            rusqlite::params![sender_id],
        ) {
            // Cleared in-memory but the persisted row is stale. Surface so
            // operators see why a lockout might appear to "come back" on
            // restart even after a successful verify.
            warn!(
                sender_id,
                error = %e,
                "Failed to clear TOTP lockout row from DB after success (#3372)"
            );
        }
    }

    // -----------------------------------------------------------------------
    // TOTP replay prevention (issue #3359)
    // -----------------------------------------------------------------------

    /// Hash a TOTP code for replay-prevention storage.
    ///
    /// Stores `sha256(code)` in hex so the raw digit string is never persisted.
    fn totp_code_hash(code: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(code.as_bytes());
        hex::encode(hasher.finalize())
    }

    /// Check whether a TOTP code has already been used within the replay window.
    ///
    /// The window is 90 seconds (three 30-second TOTP steps: the current step
    /// plus one before and one after, matching `TOTP_SKEW_STEPS = 1`). It must
    /// be at least as wide as the cryptographic acceptance window so a code
    /// first accepted during its future-skew branch (client clock ahead of the
    /// server) cannot be replayed after the record has aged out but while the
    /// code still verifies. Derived as `TOTP_STEP_SECS * (2 * TOTP_SKEW_STEPS + 1)`
    /// so a future skew change stays consistent with `verify_totp_code_with_issuer`.
    #[cfg(test)]
    fn is_totp_code_used(&self, code: &str) -> bool {
        let Some(db) = &self.audit_db else {
            return false;
        };
        let Ok(conn) = db.get() else { return false };
        let hash = Self::totp_code_hash(code);
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let replay_window_secs = TOTP_STEP_SECS as i64 * (2 * TOTP_SKEW_STEPS as i64 + 1);
        let window_start = now_unix - replay_window_secs;
        conn.query_row(
            "SELECT COUNT(*) FROM totp_used_codes WHERE code_hash = ?1 AND used_at >= ?2",
            rusqlite::params![hash, window_start],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0)
            > 0
    }

    /// Record a successfully-verified TOTP code to prevent replay.
    ///
    /// Also prunes entries older than the replay window plus one extra step
    /// (120 seconds at the current step/skew) from the table to keep it small,
    /// staying strictly wider than `is_totp_code_used`'s lookup window.
    #[cfg(test)]
    fn record_totp_code_used(&self, code: &str) {
        // Ignore errors for non-action callers (enrollment confirm, revoke) —
        // those flows don't have a structured error path to return a 500.
        let _ = self.record_totp_code_used_for(code, None);
    }

    /// Record a successfully-verified TOTP code, binding it to the action it
    /// authorized (#3360).
    ///
    /// `bound_to` is an opaque action key — typically `"approval:<uuid>"` for
    /// per-action TOTP, or `None` for non-action TOTP (enrollment confirm,
    /// revoke). The binding is written into `totp_used_codes.bound_to` so an
    /// auditor can prove which action a given TOTP code authorized; replay
    /// detection itself remains global on `code_hash` so the same code cannot
    /// be reused for a *different* action either.
    ///
    /// Returns `Err` if the DB write fails. Callers that can propagate an HTTP
    /// response MUST treat this as a 500 — a failed write leaves the code out
    /// of the replay-detection table, allowing reuse.
    #[cfg(test)]
    fn record_totp_code_used_for(
        &self,
        code: &str,
        bound_to: Option<&str>,
    ) -> Result<(), rusqlite::Error> {
        let Some(db) = &self.audit_db else {
            return Ok(());
        };
        let Ok(conn) = db.get() else { return Ok(()) };
        let hash = Self::totp_code_hash(code);
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        // Upsert the used-code entry. `bound_to` is informational; the unique
        // key is still `code_hash` so any replay of the same code is rejected
        // regardless of which action it claims to authorize.
        conn.execute(
            "INSERT INTO totp_used_codes (code_hash, used_at, bound_to)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(code_hash) DO UPDATE SET
                 used_at  = excluded.used_at,
                 bound_to = excluded.bound_to",
            rusqlite::params![hash, now_unix, bound_to],
        )?;
        // Prune entries older than the replay window plus one extra step, so
        // the prune horizon stays strictly wider than `is_totp_code_used`'s
        // lookup window even if the step/skew constants change.
        let prune_before = now_unix
            - (TOTP_STEP_SECS as i64 * (2 * TOTP_SKEW_STEPS as i64 + 1) + TOTP_STEP_SECS as i64);
        let _ = conn.execute(
            "DELETE FROM totp_used_codes WHERE used_at < ?1",
            rusqlite::params![prune_before],
        );
        Ok(())
    }

    /// Atomically claim a verified TOTP code for one action.
    ///
    /// The conditional UPSERT is the serialization point: a live row is left unchanged (zero affected rows), while a missing or expired row is written (one affected row).
    /// This remains correct across async tasks and multiple daemon processes sharing the same SQLite database, unlike a process-local check-then-record mutex.
    pub fn claim_totp_code_used_for(
        &self,
        code: &str,
        bound_to: Option<&str>,
    ) -> Result<TotpCodeClaim, String> {
        let Some(db) = &self.audit_db else {
            return Ok(TotpCodeClaim::Claimed);
        };
        let conn = db
            .get()
            .map_err(|error| format!("failed to acquire TOTP replay database: {error}"))?;
        let hash = Self::totp_code_hash(code);
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let replay_window_secs = TOTP_STEP_SECS as i64 * (2 * TOTP_SKEW_STEPS as i64 + 1);
        let window_start = now_unix - replay_window_secs;
        let changed = conn
            .execute(
                "INSERT INTO totp_used_codes (code_hash, used_at, bound_to)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(code_hash) DO UPDATE SET
                     used_at  = excluded.used_at,
                     bound_to = excluded.bound_to
                 WHERE totp_used_codes.used_at < ?4",
                rusqlite::params![hash, now_unix, bound_to, window_start],
            )
            .map_err(|error| format!("failed to persist TOTP used-code record: {error}"))?;

        if changed == 0 {
            return Ok(TotpCodeClaim::AlreadyUsed);
        }

        let prune_before = now_unix - (replay_window_secs + TOTP_STEP_SECS as i64);
        if let Err(error) = conn.execute(
            "DELETE FROM totp_used_codes WHERE used_at < ?1",
            rusqlite::params![prune_before],
        ) {
            warn!(error = %error, "Failed to prune expired TOTP replay records");
        }
        Ok(TotpCodeClaim::Claimed)
    }

    /// SHA-256 hex of an OIDC state nonce.  We only persist the hash so
    /// the raw nonce never sits in the audit DB on disk.
    fn oauth_nonce_hash(nonce: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(nonce.as_bytes());
        hex::encode(hasher.finalize())
    }

    /// Check whether an OIDC state nonce has already been redeemed.
    ///
    /// #3944 added the nonce-equality check to the OAuth callback but the
    /// nonce was reconstructed from the HMAC-signed `state` parameter on
    /// every request, never consumed — so the same callback URL captured
    /// from browser history, Referer, or proxy logs could be replayed
    /// against the daemon repeatedly until the IdP rejected the
    /// authorization code.  Persist consumed nonces (hashed) here so the
    /// daemon refuses the second redemption itself.  Returns `false` when
    /// no audit DB is wired (test harness) so the existing tests are
    /// unaffected.
    ///
    /// This is a read-only probe that fails open on DB errors; callers enforcing single use must go through [`Self::claim_oauth_nonce`], which checks and records in one statement.
    pub fn is_oauth_nonce_used(&self, nonce: &str) -> bool {
        let Some(db) = &self.audit_db else {
            return false;
        };
        let Ok(conn) = db.get() else { return false };
        let hash = Self::oauth_nonce_hash(nonce);
        // OAuth flow lifetime is typically 5–15 min; matching the state
        // signing window at 1 hour is generous and never lets the lookup
        // miss a still-active flow.
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let window_start = now_unix - 3600;
        conn.query_row(
            "SELECT COUNT(*) FROM oauth_used_nonces WHERE nonce_hash = ?1 AND used_at >= ?2",
            rusqlite::params![hash, window_start],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0)
            > 0
    }

    /// Record a redeemed OIDC nonce.  Prunes entries older than 1 hour
    /// to keep the table small without trimming inside the typical
    /// OAuth-flow window.
    ///
    /// Errors are swallowed; single-use enforcement must use [`Self::claim_oauth_nonce`] instead of pairing this with [`Self::is_oauth_nonce_used`].
    pub fn record_oauth_nonce_used(&self, nonce: &str) {
        let Some(db) = &self.audit_db else { return };
        let Ok(conn) = db.get() else { return };
        let hash = Self::oauth_nonce_hash(nonce);
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let _ = conn.execute(
            "INSERT INTO oauth_used_nonces (nonce_hash, used_at)
             VALUES (?1, ?2)
             ON CONFLICT(nonce_hash) DO UPDATE SET used_at = excluded.used_at",
            rusqlite::params![hash, now_unix],
        );
        let prune_before = now_unix - 3600;
        let _ = conn.execute(
            "DELETE FROM oauth_used_nonces WHERE used_at < ?1",
            rusqlite::params![prune_before],
        );
    }

    /// Atomically claim an OIDC state nonce for single use.
    ///
    /// Returns `Ok(true)` when this caller redeemed the nonce, `Ok(false)` when it was already redeemed within the last hour, and `Err` when the replay database is unavailable so the caller can fail closed.
    /// The check and the record are one conditional UPSERT (the same shape as [`Self::claim_totp_code_used_for`]), so two concurrent callbacks carrying the same `state` cannot both win.
    /// Returns `Ok(true)` when no audit DB is wired (test harness), matching the old check-then-record pair.
    pub fn claim_oauth_nonce(&self, nonce: &str) -> Result<bool, String> {
        let Some(db) = &self.audit_db else {
            return Ok(true);
        };
        let conn = db
            .get()
            .map_err(|error| format!("failed to acquire OAuth nonce replay database: {error}"))?;
        let hash = Self::oauth_nonce_hash(nonce);
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        // Same 1-hour window as `is_oauth_nonce_used`: an older row belongs to an expired flow and may be reclaimed.
        let window_start = now_unix - 3600;
        let changed = conn
            .execute(
                "INSERT INTO oauth_used_nonces (nonce_hash, used_at)
                 VALUES (?1, ?2)
                 ON CONFLICT(nonce_hash) DO UPDATE SET used_at = excluded.used_at
                 WHERE oauth_used_nonces.used_at < ?3",
                rusqlite::params![hash, now_unix, window_start],
            )
            .map_err(|error| format!("failed to persist OAuth nonce record: {error}"))?;

        if changed == 0 {
            return Ok(false);
        }

        if let Err(error) = conn.execute(
            "DELETE FROM oauth_used_nonces WHERE used_at < ?1",
            rusqlite::params![window_start],
        ) {
            warn!(error = %error, "Failed to prune expired OAuth nonce records");
        }
        Ok(true)
    }

    /// Write an audit entry to the persistent database.
    fn audit_log_write(&self, entry: &ApprovalAuditEntry) {
        let Some(db) = &self.audit_db else { return };
        let Ok(conn) = db.get() else { return };
        let result = conn.execute(
            "INSERT OR IGNORE INTO approval_audit (id, request_id, agent_id, tool_name, description, action_summary, risk_level, decision, decided_by, decided_at, requested_at, feedback, second_factor_used) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            rusqlite::params![
                entry.id,
                entry.request_id,
                entry.agent_id,
                entry.tool_name,
                entry.description,
                entry.action_summary,
                entry.risk_level,
                entry.decision,
                entry.decided_by,
                entry.decided_at,
                entry.requested_at,
                entry.feedback,
                entry.second_factor_used,
            ],
        );
        if let Err(e) = result {
            warn!("Failed to write approval audit entry: {e}");
        }
    }

    fn push_recent(
        &self,
        request: ApprovalRequest,
        decision: ApprovalDecision,
        decided_by: Option<String>,
        decided_at: chrono::DateTime<Utc>,
        second_factor_used: bool,
    ) {
        let feedback = match &decision {
            ApprovalDecision::ModifyAndRetry { feedback } => Some(feedback.clone()),
            _ => None,
        };
        let entry = ApprovalAuditEntry {
            id: Uuid::new_v4().to_string(),
            request_id: request.id.to_string(),
            agent_id: request.agent_id.clone(),
            tool_name: request.tool_name.clone(),
            description: request.description.clone(),
            action_summary: request.action_summary.clone(),
            risk_level: serde_json::to_string(&request.risk_level)
                .unwrap_or_default()
                .trim_matches('"')
                .to_string(),
            decision: decision.as_str().to_string(),
            decided_by: decided_by.clone(),
            decided_at: decided_at.to_rfc3339(),
            requested_at: request.requested_at.to_rfc3339(),
            feedback,
            second_factor_used,
        };
        self.audit_log_write(&entry);

        let mut recent = Self::lock_state(&self.recent, "recent");
        recent.push_front(ApprovalRecord {
            request,
            decision,
            decided_at,
            decided_by,
        });
        while recent.len() > MAX_RECENT_APPROVALS {
            recent.pop_back();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExpiryOutcome {
    Escalate,
    Resolve(ApprovalDecision),
}

fn effective_timeout_secs(request: &ApprovalRequest, fallback: &TimeoutFallback) -> u64 {
    match fallback {
        TimeoutFallback::Escalate { extra_timeout_secs } => {
            request.timeout_secs + (*extra_timeout_secs * request.escalation_count as u64)
        }
        _ => request.timeout_secs,
    }
}

fn timeout_decision(request: &ApprovalRequest, fallback: &TimeoutFallback) -> ExpiryOutcome {
    match fallback {
        TimeoutFallback::Escalate { .. } if request.escalation_count < MAX_ESCALATIONS => {
            ExpiryOutcome::Escalate
        }
        TimeoutFallback::Skip => ExpiryOutcome::Resolve(ApprovalDecision::Skipped),
        _ => ExpiryOutcome::Resolve(ApprovalDecision::TimedOut),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use librefang_types::approval::ApprovalPolicy;
    use std::sync::Arc;

    fn default_manager() -> ApprovalManager {
        ApprovalManager::new(ApprovalPolicy::default())
    }

    #[test]
    fn poisoned_approval_state_locks_recover_and_remain_usable() {
        let manager = ApprovalManager::new(ApprovalPolicy::default());

        let policy_poison = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let mut policy = manager.policy.write().unwrap();
                    policy.require_approval.clear();
                    panic!("poison approval policy lock");
                })
                .join()
        });
        assert!(policy_poison.is_err());
        assert!(manager.policy.is_poisoned());
        assert!(manager.policy().require_approval.is_empty());
        assert!(!manager.policy.is_poisoned());

        let policy_poison = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _policy = manager.policy.write().unwrap();
                    panic!("poison approval policy before write recovery");
                })
                .join()
        });
        assert!(policy_poison.is_err());
        assert!(manager.policy.is_poisoned());

        manager.update_policy(ApprovalPolicy::default());
        assert!(!manager.policy.is_poisoned());
        assert!(!manager.policy().require_approval.is_empty());

        let recent_poison = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _recent = manager.recent.lock().unwrap();
                    panic!("poison recent approvals lock");
                })
                .join()
        });
        assert!(recent_poison.is_err());
        assert!(manager.recent.is_poisoned());
        assert!(manager.list_recent(1).is_empty());
        assert!(!manager.recent.is_poisoned());
    }

    fn make_deferred(agent_id: &str) -> DeferredToolExecution {
        DeferredToolExecution {
            agent_id: agent_id.to_string(),
            tool_use_id: "tool-use-test".to_string(),
            tool_name: "test".to_string(),
            input: serde_json::json!({}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        }
    }

    fn make_request(agent_id: &str, tool_name: &str, timeout_secs: u64) -> ApprovalRequest {
        ApprovalRequest {
            id: Uuid::new_v4(),
            agent_id: agent_id.to_string(),
            tool_name: tool_name.to_string(),
            description: "test operation".to_string(),
            action_summary: "test action".to_string(),
            risk_level: RiskLevel::High,
            requested_at: Utc::now(),
            timeout_secs,
            sender_id: None,
            channel: None,
            chat_id: None,
            route_to: Vec::new(),
            escalation_count: 0,
            session_id: None,
            tool_use_id: None,
        }
    }

    // -----------------------------------------------------------------------
    // requires_approval
    // -----------------------------------------------------------------------

    #[test]
    fn test_requires_approval_default() {
        let mgr = default_manager();
        assert!(mgr.requires_approval("shell_exec"));
        assert!(!mgr.requires_approval("file_read"));
    }

    // -----------------------------------------------------------------------
    // Per-session approval cache (#5600)
    // -----------------------------------------------------------------------

    #[test]
    fn session_approval_round_trip() {
        let mgr = default_manager();
        assert!(!mgr.has_session_approval("sess-1", "mcp_jira_create"));
        mgr.remember_session_approval("sess-1", "mcp_jira_create");
        assert!(mgr.has_session_approval("sess-1", "mcp_jira_create"));
        // Different session: cache miss.
        assert!(!mgr.has_session_approval("sess-2", "mcp_jira_create"));
        // Different tool in same session: cache miss.
        assert!(!mgr.has_session_approval("sess-1", "mcp_jira_delete"));
    }

    #[test]
    fn session_approval_idempotent_and_safe_against_empty_keys() {
        let mgr = default_manager();
        mgr.remember_session_approval("sess-1", "tool");
        mgr.remember_session_approval("sess-1", "tool");
        assert!(mgr.has_session_approval("sess-1", "tool"));
        // Empty session_id / tool_name are accepted but never cached —
        // a defensive guard so a missing context doesn't grant blanket
        // approval to all later calls.
        mgr.remember_session_approval("", "tool");
        mgr.remember_session_approval("sess-1", "");
        assert!(!mgr.has_session_approval("", "tool"));
        assert!(!mgr.has_session_approval("sess-1", ""));
    }

    #[test]
    fn session_approval_forget_clears_entry() {
        let mgr = default_manager();
        mgr.remember_session_approval("sess-1", "tool");
        assert!(mgr.forget_session_approval("sess-1", "tool"));
        assert!(!mgr.has_session_approval("sess-1", "tool"));
        // Second forget is a no-op, returns false.
        assert!(!mgr.forget_session_approval("sess-1", "tool"));
    }

    #[test]
    fn session_approval_clear_all_for_session_drops_only_matching() {
        let mgr = default_manager();
        mgr.remember_session_approval("sess-1", "tool_a");
        mgr.remember_session_approval("sess-1", "tool_b");
        mgr.remember_session_approval("sess-2", "tool_a");
        assert_eq!(mgr.clear_session_approvals("sess-1"), 2);
        assert!(!mgr.has_session_approval("sess-1", "tool_a"));
        assert!(!mgr.has_session_approval("sess-1", "tool_b"));
        // sess-2 entries survive — clear_session_approvals is scoped.
        assert!(mgr.has_session_approval("sess-2", "tool_a"));
    }

    #[test]
    fn resolve_approved_populates_session_cache_when_policy_allows() {
        let mgr = default_manager();
        let mut req = make_request("agent-x", "mcp_jira_create", 60);
        req.session_id = Some("sess-1".to_string());
        let id = req.id;
        mgr.submit_request(req, make_deferred("agent-x"))
            .expect("submit");
        mgr.resolve(id, ApprovalDecision::Approved, None, false, None)
            .expect("resolve");
        assert!(
            mgr.has_session_approval("sess-1", "mcp_jira_create"),
            "Approved + cache_approvals_per_session=true (default) must populate session cache"
        );
    }

    #[test]
    fn resolve_denied_does_not_populate_session_cache() {
        let mgr = default_manager();
        let mut req = make_request("agent-x", "mcp_jira_delete", 60);
        req.session_id = Some("sess-1".to_string());
        let id = req.id;
        mgr.submit_request(req, make_deferred("agent-x"))
            .expect("submit");
        mgr.resolve(id, ApprovalDecision::Denied, None, false, None)
            .expect("resolve");
        assert!(
            !mgr.has_session_approval("sess-1", "mcp_jira_delete"),
            "Denied outcome must NOT populate session cache"
        );
    }

    #[test]
    fn resolve_approved_skips_cache_when_policy_disables() {
        let policy = ApprovalPolicy {
            cache_approvals_per_session: false,
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);
        let mut req = make_request("agent-x", "mcp_jira_create", 60);
        req.session_id = Some("sess-1".to_string());
        let id = req.id;
        mgr.submit_request(req, make_deferred("agent-x"))
            .expect("submit");
        mgr.resolve(id, ApprovalDecision::Approved, None, false, None)
            .expect("resolve");
        assert!(
            !mgr.has_session_approval("sess-1", "mcp_jira_create"),
            "cache_approvals_per_session=false must keep the cache empty even on Approved"
        );
    }

    /// RBAC M3 (#3054) regression guard for #5600.
    ///
    /// When a deferred tool call carries `force_human=true` the
    /// per-user policy demanded an explicit human approval on every
    /// invocation. The session cache MUST NOT capture that outcome —
    /// otherwise the next call of the same tool in the same session
    /// would hit `has_session_approval` and silently auto-approve,
    /// defeating the RBAC M3 carve-out enforced in
    /// `LibreFangKernel::submit_tool_approval`.
    #[test]
    fn resolve_approved_skips_cache_when_deferred_force_human() {
        let mgr = default_manager();
        let mut req = make_request("agent-x", "mcp_jira_create", 60);
        req.session_id = Some("sess-1".to_string());
        let id = req.id;
        let mut deferred = make_deferred("agent-x");
        deferred.force_human = true;
        mgr.submit_request(req, deferred).expect("submit");
        mgr.resolve(id, ApprovalDecision::Approved, None, false, None)
            .expect("resolve");
        assert!(
            !mgr.has_session_approval("sess-1", "mcp_jira_create"),
            "force_human=true approvals must NOT populate the session cache (RBAC M3 #3054)"
        );
    }

    #[test]
    fn test_requires_approval_custom_policy() {
        let policy = ApprovalPolicy {
            require_approval: vec!["file_write".to_string(), "file_delete".to_string()],
            timeout_secs: 30,
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);
        assert!(mgr.requires_approval("file_write"));
        assert!(mgr.requires_approval("file_delete"));
        assert!(!mgr.requires_approval("shell_exec"));
        assert!(!mgr.requires_approval("file_read"));
    }

    // -----------------------------------------------------------------------
    // classify_risk
    // -----------------------------------------------------------------------

    #[test]
    fn test_classify_risk() {
        assert_eq!(
            ApprovalManager::classify_risk("shell_exec"),
            RiskLevel::Critical
        );
        assert_eq!(
            ApprovalManager::classify_risk("file_write"),
            RiskLevel::High
        );
        assert_eq!(
            ApprovalManager::classify_risk("file_delete"),
            RiskLevel::High
        );
        assert_eq!(
            ApprovalManager::classify_risk("apply_patch"),
            RiskLevel::High
        );
        assert_eq!(
            ApprovalManager::classify_risk("web_fetch"),
            RiskLevel::Medium
        );
        assert_eq!(
            ApprovalManager::classify_risk("browser_navigate"),
            RiskLevel::Medium
        );
        // Control-plane tools are Critical: they spawn/kill agents or
        // rewrite the daemon's runtime configuration.
        assert_eq!(
            ApprovalManager::classify_risk("agent_spawn"),
            RiskLevel::Critical
        );
        assert_eq!(
            ApprovalManager::classify_risk("agent_kill"),
            RiskLevel::Critical
        );
        assert_eq!(
            ApprovalManager::classify_risk("config_set"),
            RiskLevel::Critical
        );
        assert_eq!(
            ApprovalManager::classify_risk("kernel_reload"),
            RiskLevel::Critical
        );
        assert_eq!(ApprovalManager::classify_risk("file_read"), RiskLevel::Low);
        assert_eq!(
            ApprovalManager::classify_risk("unknown_tool"),
            RiskLevel::Low
        );
    }

    // -----------------------------------------------------------------------
    // resolve nonexistent
    // -----------------------------------------------------------------------

    #[test]
    fn test_resolve_nonexistent() {
        let mgr = default_manager();
        let result = mgr.resolve(
            Uuid::new_v4(),
            ApprovalDecision::Approved,
            None,
            false,
            None,
        );
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not found or expired"));
    }

    // -----------------------------------------------------------------------
    // list_pending empty
    // -----------------------------------------------------------------------

    #[test]
    fn test_list_pending_empty() {
        let mgr = default_manager();
        assert!(mgr.list_pending().is_empty());
        assert!(mgr.list_recent(10).is_empty());
    }

    // -----------------------------------------------------------------------
    // update_policy
    // -----------------------------------------------------------------------

    #[test]
    fn test_update_policy() {
        let mgr = default_manager();
        assert!(mgr.requires_approval("shell_exec"));
        // file_write is now in the default require_approval list
        assert!(mgr.requires_approval("file_write"));

        let new_policy = ApprovalPolicy {
            require_approval: vec!["file_write".to_string()],
            timeout_secs: 120,
            auto_approve_autonomous: true,
            ..Default::default()
        };
        mgr.update_policy(new_policy);

        assert!(!mgr.requires_approval("shell_exec"));
        assert!(mgr.requires_approval("file_write"));

        let policy = mgr.policy();
        assert_eq!(policy.timeout_secs, 120);
        assert!(policy.auto_approve_autonomous);
    }

    // -----------------------------------------------------------------------
    // pending_count
    // -----------------------------------------------------------------------

    #[test]
    fn test_pending_count() {
        let mgr = default_manager();
        assert_eq!(mgr.pending_count(), 0);
    }

    // -----------------------------------------------------------------------
    // request_approval — timeout
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn test_request_approval_timeout() {
        let mgr = Arc::new(default_manager());
        let req = make_request("agent-1", "shell_exec", 10);
        let decision = mgr.request_approval(req).await;
        assert_eq!(decision, ApprovalDecision::TimedOut);
        // After timeout, pending map should be cleaned up
        assert_eq!(mgr.pending_count(), 0);
        let recent = mgr.list_recent(10);
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].decision, ApprovalDecision::TimedOut);
        assert_eq!(recent[0].request.tool_name, "shell_exec");
    }

    // -----------------------------------------------------------------------
    // request_approval — approve
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn test_request_approval_approve() {
        let mgr = Arc::new(default_manager());
        let req = make_request("agent-1", "shell_exec", 60);
        let request_id = req.id;

        let mgr2 = Arc::clone(&mgr);
        tokio::spawn(async move {
            // Small delay to let the request register
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let result = mgr2.resolve(
                request_id,
                ApprovalDecision::Approved,
                Some("admin".to_string()),
                false,
                None,
            );
            assert!(result.is_ok());
            let (resp, _deferred) = result.unwrap();
            assert_eq!(resp.decision, ApprovalDecision::Approved);
            assert_eq!(resp.decided_by, Some("admin".to_string()));
        });

        let decision = mgr.request_approval(req).await;
        assert_eq!(decision, ApprovalDecision::Approved);
        let recent = mgr.list_recent(10);
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].decision, ApprovalDecision::Approved);
        assert_eq!(recent[0].decided_by.as_deref(), Some("admin"));
    }

    // -----------------------------------------------------------------------
    // request_approval — deny
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn test_request_approval_deny() {
        let mgr = Arc::new(default_manager());
        let req = make_request("agent-1", "shell_exec", 60);
        let request_id = req.id;

        let mgr2 = Arc::clone(&mgr);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let result = mgr2.resolve(request_id, ApprovalDecision::Denied, None, false, None);
            assert!(result.is_ok());
        });

        let decision = mgr.request_approval(req).await;
        assert_eq!(decision, ApprovalDecision::Denied);
        let recent = mgr.list_recent(10);
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].decision, ApprovalDecision::Denied);
    }

    // -----------------------------------------------------------------------
    // max pending per agent
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn test_max_pending_per_agent() {
        let mgr = Arc::new(default_manager());

        // Fill up 5 pending requests for agent-1 (they will all be waiting)
        let mut ids = Vec::new();
        for _ in 0..MAX_PENDING_PER_AGENT {
            let req = make_request("agent-1", "shell_exec", 300);
            ids.push(req.id);
            let mgr_clone = Arc::clone(&mgr);
            tokio::spawn(async move {
                mgr_clone.request_approval(req).await;
            });
        }

        // Give spawned tasks time to register
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(mgr.pending_count(), MAX_PENDING_PER_AGENT);

        // 6th request for the same agent should be immediately denied
        let req6 = make_request("agent-1", "shell_exec", 300);
        let decision = mgr.request_approval(req6).await;
        assert_eq!(decision, ApprovalDecision::Denied);

        // A different agent should still be able to submit
        let req_other = make_request("agent-2", "shell_exec", 300);
        let other_id = req_other.id;
        let mgr2 = Arc::clone(&mgr);
        tokio::spawn(async move {
            mgr2.request_approval(req_other).await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(mgr.pending_count(), MAX_PENDING_PER_AGENT + 1);

        // Cleanup: resolve all pending to avoid hanging tasks
        for id in &ids {
            let _ = mgr.resolve(*id, ApprovalDecision::Denied, None, false, None);
        }
        let _ = mgr.resolve(other_id, ApprovalDecision::Denied, None, false, None);
    }

    // -----------------------------------------------------------------------
    // get_pending
    // -----------------------------------------------------------------------

    #[test]
    fn test_get_pending_not_found() {
        let mgr = default_manager();
        assert!(mgr.get_pending(Uuid::new_v4()).is_none());
    }

    #[tokio::test]
    async fn test_get_pending_found() {
        let mgr = Arc::new(default_manager());
        let req = make_request("agent-1", "shell_exec", 300);
        let id = req.id;

        let mgr2 = Arc::clone(&mgr);
        tokio::spawn(async move {
            mgr2.request_approval(req).await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let found = mgr.get_pending(id);
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, id);

        // Cleanup
        let _ = mgr.resolve(id, ApprovalDecision::Denied, None, false, None);
    }

    // -----------------------------------------------------------------------
    // policy defaults
    // -----------------------------------------------------------------------

    #[test]
    fn test_policy_defaults() {
        let mgr = default_manager();
        let policy = mgr.policy();
        assert_eq!(
            policy.require_approval,
            vec![
                "shell_exec",
                "file_write",
                "file_delete",
                "apply_patch",
                "skill_evolve_*",
            ]
        );
        assert_eq!(policy.timeout_secs, 60);
        assert!(!policy.auto_approve_autonomous);
    }

    // -----------------------------------------------------------------------
    // requires_approval_with_context
    // -----------------------------------------------------------------------

    /// A trusted sender must not be able to waive approval on a tool that came from an MCP server.
    ///
    /// `classify_risk` matches a closed list of built-in names, so every `mcp_*` tool used to fall into the `Low` default and the trust bypass returned before `require_approval` was consulted — the operator's globs were dead config.
    /// Real MCP servers ship tools that move money or take a plaintext credential as an argument, so the bypass has to stop at the built-ins it was written for.
    #[test]
    fn test_trusted_sender_cannot_bypass_an_mcp_tool() {
        let policy = ApprovalPolicy {
            require_approval: vec!["mcp_everyapi_*".to_string()],
            trusted_senders: vec!["admin_123".to_string()],
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        assert!(
            mgr.requires_approval_with_context(
                "mcp_everyapi_seller_withdraw",
                Some("admin_123"),
                None
            ),
            "a trusted sender must not waive approval on an MCP write tool"
        );
        assert!(
            mgr.requires_approval_with_context(
                "mcp_everyapi_seller_add_key",
                Some("admin_123"),
                None
            ),
            "the one MCP write with no confirm gate of its own must stay gated here"
        );
        // A built-in low-risk tool keeps its exemption — this narrows the
        // bypass to MCP tools rather than disabling it.
        assert!(!mgr.requires_approval_with_context("web_search", Some("admin_123"), None));
    }

    #[test]
    fn test_context_trusted_sender_bypasses_low_risk_only() {
        let policy = ApprovalPolicy {
            // Gate the default high-risk mutation/exec tools plus one
            // low-risk tool (web_search) so we can prove the trust bypass
            // discriminates by risk level, not by membership alone.
            require_approval: vec![
                "shell_exec".to_string(),
                "file_write".to_string(),
                "web_search".to_string(),
            ],
            trusted_senders: vec!["admin_123".to_string()],
            // A control-plane tool (agent_spawn, Critical) gated via a
            // channel deny rather than require_approval, to prove trust
            // does not waive a deny on a high-risk tool either.
            channel_rules: vec![librefang_types::approval::ChannelToolRule {
                channel: "telegram".to_string(),
                allowed_tools: vec![],
                denied_tools: vec!["agent_spawn".to_string()],
            }],
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        // (b) Trusted sender + low-risk tool → exemption still applies even
        // though web_search is in require_approval.
        assert!(!mgr.requires_approval_with_context("web_search", Some("admin_123"), None));

        // (a) Trusted sender + Critical tool (shell_exec) → still gated. The
        // all-or-nothing escape hatch is closed.
        assert!(mgr.requires_approval_with_context("shell_exec", Some("admin_123"), None));

        // (a) Trusted sender + High tool (file_write) → still gated.
        assert!(mgr.requires_approval_with_context("file_write", Some("admin_123"), None));

        // (a) Trusted sender + Critical control-plane tool (agent_spawn)
        // denied on this channel → trust does not waive the deny.
        assert!(mgr.requires_approval_with_context(
            "agent_spawn",
            Some("admin_123"),
            Some("telegram")
        ));

        // (c) Untrusted sender is unaffected — still requires approval.
        assert!(mgr.requires_approval_with_context("shell_exec", Some("random_user"), None));

        // No sender context falls back to default.
        assert!(mgr.requires_approval_with_context("shell_exec", None, None));
    }

    #[test]
    fn test_context_channel_rule_denies_tool() {
        let policy = ApprovalPolicy {
            require_approval: vec!["shell_exec".to_string()],
            channel_rules: vec![librefang_types::approval::ChannelToolRule {
                channel: "telegram".to_string(),
                allowed_tools: vec![],
                denied_tools: vec!["file_write".to_string()],
            }],
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        // file_write is not in require_approval, but telegram channel denies it
        assert!(mgr.is_tool_denied_with_context("file_write", None, Some("telegram")));
        assert!(mgr.requires_approval_with_context("file_write", None, Some("telegram")));

        // file_write from other channels is not gated
        assert!(!mgr.is_tool_denied_with_context("file_write", None, Some("discord")));
        assert!(!mgr.requires_approval_with_context("file_write", None, Some("discord")));
    }

    #[test]
    fn test_context_channel_rule_allows_tool() {
        let policy = ApprovalPolicy {
            require_approval: vec!["shell_exec".to_string()],
            channel_rules: vec![librefang_types::approval::ChannelToolRule {
                channel: "admin_cli".to_string(),
                allowed_tools: vec!["shell_exec".to_string()],
                denied_tools: vec![],
            }],
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        // shell_exec from admin_cli channel is explicitly allowed — bypass approval
        assert!(!mgr.requires_approval_with_context("shell_exec", None, Some("admin_cli")));

        // shell_exec from other channels still requires approval
        assert!(mgr.requires_approval_with_context("shell_exec", None, Some("telegram")));
    }

    #[test]
    fn test_context_trusted_sender_channel_deny_high_risk_still_enforced() {
        let policy = ApprovalPolicy {
            require_approval: vec!["shell_exec".to_string()],
            trusted_senders: vec!["admin_123".to_string()],
            channel_rules: vec![librefang_types::approval::ChannelToolRule {
                channel: "telegram".to_string(),
                allowed_tools: vec![],
                // Deny a high-risk tool and a low-risk tool on this channel.
                denied_tools: vec!["shell_exec".to_string(), "web_search".to_string()],
            }],
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        // Channel deny on a Critical tool stays in force even for a trusted
        // sender — trust does not waive the deny on shell_exec.
        assert!(mgr.is_tool_denied_with_context("shell_exec", Some("admin_123"), Some("telegram")));
        assert!(mgr.requires_approval_with_context(
            "shell_exec",
            Some("admin_123"),
            Some("telegram")
        ));

        // Channel deny on a low-risk tool IS bypassed for a trusted sender —
        // the convenience exemption still works for routine tools.
        assert!(!mgr.is_tool_denied_with_context(
            "web_search",
            Some("admin_123"),
            Some("telegram")
        ));

        // Untrusted sender from telegram is denied regardless of risk level.
        assert!(mgr.is_tool_denied_with_context(
            "shell_exec",
            Some("random_user"),
            Some("telegram")
        ));
        assert!(mgr.requires_approval_with_context(
            "shell_exec",
            Some("random_user"),
            Some("telegram")
        ));
    }

    #[test]
    fn test_context_no_context_falls_back_to_default() {
        let mgr = default_manager();

        // No sender/channel context: behaves like requires_approval()
        assert!(mgr.requires_approval_with_context("shell_exec", None, None));
        assert!(!mgr.requires_approval_with_context("file_read", None, None));
    }

    // -----------------------------------------------------------------------
    // Wildcard support in require_approval
    // -----------------------------------------------------------------------

    #[test]
    fn test_requires_approval_wildcard_prefix() {
        let policy = ApprovalPolicy {
            require_approval: vec!["file_*".to_string()],
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        assert!(mgr.requires_approval("file_read"));
        assert!(mgr.requires_approval("file_write"));
        assert!(mgr.requires_approval("file_delete"));
        assert!(!mgr.requires_approval("shell_exec"));
        assert!(!mgr.requires_approval("web_fetch"));
    }

    #[test]
    fn test_requires_approval_wildcard_star_all() {
        let policy = ApprovalPolicy {
            require_approval: vec!["*".to_string()],
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        assert!(mgr.requires_approval("file_read"));
        assert!(mgr.requires_approval("shell_exec"));
        assert!(mgr.requires_approval("anything"));
    }

    #[test]
    fn test_requires_approval_wildcard_suffix() {
        let policy = ApprovalPolicy {
            require_approval: vec!["*_exec".to_string()],
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        assert!(mgr.requires_approval("shell_exec"));
        assert!(!mgr.requires_approval("shell_read"));
        assert!(!mgr.requires_approval("file_write"));
    }

    #[test]
    fn test_requires_approval_with_context_wildcard() {
        let policy = ApprovalPolicy {
            require_approval: vec!["file_*".to_string()],
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        assert!(mgr.requires_approval_with_context("file_write", None, None));
        assert!(mgr.requires_approval_with_context("file_delete", None, None));
        assert!(!mgr.requires_approval_with_context("shell_exec", None, None));
    }

    #[test]
    fn test_requires_approval_mixed_wildcard_and_exact() {
        let policy = ApprovalPolicy {
            require_approval: vec!["shell_exec".to_string(), "file_*".to_string()],
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        assert!(mgr.requires_approval("shell_exec"));
        assert!(mgr.requires_approval("file_read"));
        assert!(mgr.requires_approval("file_write"));
        assert!(!mgr.requires_approval("web_fetch"));
    }

    // -----------------------------------------------------------------------
    // submit_request (non-blocking approval)
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn test_submit_request_returns_uuid_immediately() {
        let mgr = Arc::new(default_manager());
        let req = make_request("agent-1", "shell_exec", 300);
        let deferred = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "tool-1".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };

        let result = mgr.submit_request(req, deferred);
        assert!(result.is_ok());
        let id = result.unwrap();
        assert!(!id.is_nil());

        // Cleanup
        let _ = mgr.resolve(id, ApprovalDecision::Denied, None, false, None);
    }

    #[tokio::test]
    async fn test_submit_request_stores_deferred_payload() {
        let mgr = Arc::new(default_manager());
        let req = make_request("agent-1", "shell_exec", 300);
        let deferred = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "tool-1".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls"}),
            allowed_tools: Some(vec!["shell_exec".to_string()]),
            allowed_env_vars: Some(vec!["OPENAI_API_KEY".to_string()]),
            exec_policy: Some(librefang_types::config::ExecPolicy {
                mode: librefang_types::config::ExecSecurityMode::Full,
                ..Default::default()
            }),
            sender_id: Some("user-123".to_string()),
            channel: Some("telegram".to_string()),
            chat_id: None,
            account_id: None,
            workspace_root: Some(std::path::PathBuf::from("/tmp")),
            force_human: false,
            session_id: None,
            taint_egress: None,
        };

        let id = mgr.submit_request(req, deferred.clone()).unwrap();

        // Verify deferred is stored by resolving and checking the returned deferred
        let (response, returned_deferred) = mgr
            .resolve(id, ApprovalDecision::Denied, None, false, None)
            .unwrap();
        assert_eq!(response.decision, ApprovalDecision::Denied);
        assert!(returned_deferred.is_some());
        let stored = returned_deferred.unwrap();
        assert_eq!(stored.agent_id, "agent-1");
        assert_eq!(stored.tool_use_id, "tool-1");
        assert_eq!(stored.tool_name, "shell_exec");
        assert_eq!(
            stored.allowed_env_vars,
            Some(vec!["OPENAI_API_KEY".to_string()])
        );
        assert_eq!(
            stored.exec_policy.as_ref().map(|p| p.mode),
            Some(librefang_types::config::ExecSecurityMode::Full)
        );
        assert_eq!(stored.sender_id, Some("user-123".to_string()));
        assert_eq!(stored.channel, Some("telegram".to_string()));
    }

    #[tokio::test]
    async fn test_resolve_returns_deferred_atomically() {
        let mgr = Arc::new(default_manager());
        let req = make_request("agent-1", "shell_exec", 300);
        let deferred = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "tool-1".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };

        let id = mgr.submit_request(req, deferred.clone()).unwrap();

        // Resolve and verify atomic return
        let (response, returned_deferred) = mgr
            .resolve(
                id,
                ApprovalDecision::Approved,
                Some("admin".to_string()),
                false,
                None,
            )
            .unwrap();
        assert_eq!(response.decision, ApprovalDecision::Approved);
        assert!(returned_deferred.is_some());
        assert_eq!(returned_deferred.unwrap().agent_id, "agent-1");
    }

    #[test]
    fn test_expire_pending_requests_skip_fallback() {
        let policy = ApprovalPolicy {
            timeout_fallback: TimeoutFallback::Skip,
            ..ApprovalPolicy::default()
        };
        let mgr = ApprovalManager::new(policy);
        let req = make_request("agent-1", "shell_exec", 1);
        let id = req.id;
        let deferred = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "tool-1".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };
        mgr.submit_request(req, deferred).unwrap();
        mgr.pending.get_mut(&id).unwrap().submitted_at = Utc::now() - chrono::Duration::seconds(5);

        let (escalated, expired) = mgr.expire_pending_requests();
        assert!(escalated.is_empty());
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].1, ApprovalDecision::Skipped);
        assert_eq!(mgr.pending_count(), 0);
    }

    #[test]
    fn test_expire_pending_requests_escalates_then_times_out() {
        let policy = ApprovalPolicy {
            timeout_fallback: TimeoutFallback::Escalate {
                extra_timeout_secs: 5,
            },
            ..ApprovalPolicy::default()
        };
        let mgr = ApprovalManager::new(policy);
        let req = make_request("agent-1", "shell_exec", 1);
        let id = req.id;
        let deferred = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "tool-1".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };
        mgr.submit_request(req, deferred).unwrap();

        for expected in 1..=MAX_ESCALATIONS {
            mgr.pending.get_mut(&id).unwrap().submitted_at =
                Utc::now() - chrono::Duration::seconds(60);
            let (escalated, expired) = mgr.expire_pending_requests();
            assert_eq!(escalated.len(), 1);
            assert_eq!(escalated[0].request_id, id);
            assert!(expired.is_empty());
            let pending = mgr.get_pending(id).unwrap();
            assert_eq!(pending.escalation_count, expected);
        }

        mgr.pending.get_mut(&id).unwrap().submitted_at = Utc::now() - chrono::Duration::seconds(60);
        let (escalated, expired) = mgr.expire_pending_requests();
        assert!(escalated.is_empty());
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].1, ApprovalDecision::TimedOut);
        assert_eq!(mgr.pending_count(), 0);
    }

    #[tokio::test]
    async fn test_submit_request_duplicate_guard() {
        let mgr = Arc::new(default_manager());
        let req1 = make_request("agent-1", "shell_exec", 300);
        let deferred1 = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "tool-1".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };

        let id1 = mgr.submit_request(req1, deferred1).unwrap();

        // Try to submit duplicate tool_use_id
        let req2 = make_request("agent-1", "shell_exec", 300);
        let deferred2 = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "tool-1".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };

        let result = mgr.submit_request(req2, deferred2);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Duplicate"));

        // Cleanup
        let _ = mgr.resolve(id1, ApprovalDecision::Denied, None, false, None);
    }

    #[tokio::test]
    async fn test_submit_request_allows_identical_input_with_distinct_tool_use_ids() {
        let mgr = Arc::new(default_manager());
        let req1 = make_request("agent-1", "shell_exec", 300);
        let deferred1 = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "tool-1".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };
        let id1 = mgr.submit_request(req1, deferred1).unwrap();

        let req2 = make_request("agent-1", "shell_exec", 300);
        let deferred2 = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "tool-2".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };

        let id2 = mgr.submit_request(req2, deferred2).unwrap();

        let _ = mgr.resolve(id1, ApprovalDecision::Denied, None, false, None);
        let _ = mgr.resolve(id2, ApprovalDecision::Denied, None, false, None);
    }

    #[tokio::test]
    async fn test_per_agent_limit_enforced() {
        let mgr = Arc::new(default_manager());

        // Submit MAX_PENDING_PER_AGENT requests for agent-1
        let mut ids = Vec::new();
        for i in 0..MAX_PENDING_PER_AGENT {
            let req = make_request("agent-1", "shell_exec", 300);
            let deferred = DeferredToolExecution {
                agent_id: "agent-1".to_string(),
                tool_use_id: format!("tool-{i}"),
                tool_name: "shell_exec".to_string(),
                input: serde_json::json!({"cmd": format!("ls {i}")}),
                allowed_tools: None,
                allowed_env_vars: None,
                exec_policy: None,
                sender_id: None,
                channel: None,
                chat_id: None,
                account_id: None,
                workspace_root: None,
                force_human: false,
                session_id: None,
                taint_egress: None,
            };
            let id = mgr.submit_request(req, deferred).unwrap();
            ids.push(id);
        }

        // Try to submit one more for same agent
        let req = make_request("agent-1", "shell_exec", 300);
        let deferred = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "tool-extra".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls extra"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };
        let result = mgr.submit_request(req, deferred);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Too many pending"));

        // Different agent should still be able to submit
        let req = make_request("agent-2", "shell_exec", 300);
        let deferred = DeferredToolExecution {
            agent_id: "agent-2".to_string(),
            tool_use_id: "tool-other".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls other"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };
        let result = mgr.submit_request(req, deferred);
        assert!(result.is_ok());

        // Cleanup
        for id in ids {
            let _ = mgr.resolve(id, ApprovalDecision::Denied, None, false, None);
        }
        let _ = mgr.resolve(result.unwrap(), ApprovalDecision::Denied, None, false, None);
    }

    #[test]
    fn test_expire_pending_requests_respects_deny_fallback() {
        let mgr = ApprovalManager::new(ApprovalPolicy::default());
        let req = make_request("agent-1", "shell_exec", 60);
        let request_id = req.id;
        mgr.pending.insert(
            request_id,
            PendingRequest {
                request: req,
                sender: None,
                deferred: Some(DeferredToolExecution {
                    agent_id: "agent-1".to_string(),
                    tool_use_id: "tool-1".to_string(),
                    tool_name: "shell_exec".to_string(),
                    input: serde_json::json!({"cmd": "ls"}),
                    allowed_tools: None,
                    allowed_env_vars: None,
                    exec_policy: None,
                    sender_id: None,
                    channel: None,
                    chat_id: None,
                    account_id: None,
                    workspace_root: None,
                    force_human: false,
                    session_id: None,
                    taint_egress: None,
                }),
                submitted_at: Utc::now() - chrono::Duration::seconds(120),
            },
        );

        let (escalated, expired) = mgr.expire_pending_requests();

        assert!(escalated.is_empty());
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].0, request_id);
        assert_eq!(expired[0].1, ApprovalDecision::TimedOut);
        assert!(mgr.get_pending(request_id).is_none());
    }

    #[test]
    fn test_expire_pending_requests_escalates_only_under_escalate_fallback() {
        let policy = ApprovalPolicy {
            timeout_fallback: TimeoutFallback::Escalate {
                extra_timeout_secs: 30,
            },
            ..ApprovalPolicy::default()
        };
        let mgr = ApprovalManager::new(policy);
        let req = make_request("agent-1", "shell_exec", 60);
        let request_id = req.id;
        mgr.pending.insert(
            request_id,
            PendingRequest {
                request: req,
                sender: None,
                deferred: Some(DeferredToolExecution {
                    agent_id: "agent-1".to_string(),
                    tool_use_id: "tool-1".to_string(),
                    tool_name: "shell_exec".to_string(),
                    input: serde_json::json!({"cmd": "ls"}),
                    allowed_tools: None,
                    allowed_env_vars: None,
                    exec_policy: None,
                    sender_id: None,
                    channel: None,
                    chat_id: None,
                    account_id: None,
                    workspace_root: None,
                    force_human: false,
                    session_id: None,
                    taint_egress: None,
                }),
                submitted_at: Utc::now() - chrono::Duration::seconds(120),
            },
        );

        let (escalated, expired) = mgr.expire_pending_requests();

        assert_eq!(escalated.len(), 1);
        assert_eq!(escalated[0].request_id, request_id);
        assert!(expired.is_empty());
        let pending = mgr
            .get_pending(request_id)
            .expect("request should remain pending");
        assert_eq!(pending.escalation_count, 1);
    }

    // -----------------------------------------------------------------------
    // TOTP
    // -----------------------------------------------------------------------

    use librefang_types::approval::SecondFactor;

    #[test]
    fn test_requires_totp_default_is_false() {
        let mgr = default_manager();
        assert!(!mgr.requires_totp());
    }

    #[test]
    fn test_requires_totp_when_enabled() {
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);
        assert!(mgr.requires_totp());
    }

    #[tokio::test]
    async fn test_resolve_requires_totp_when_enabled() {
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            ..Default::default()
        };
        let mgr = Arc::new(ApprovalManager::new(policy));
        let req = make_request("agent-1", "shell_exec", 60);
        let request_id = req.id;

        let mgr2 = Arc::clone(&mgr);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            // Without totp_verified=true, resolve should fail
            let result = mgr2.resolve(request_id, ApprovalDecision::Approved, None, false, None);
            assert!(result.is_err());
            assert!(result.unwrap_err().contains("TOTP"));

            // With totp_verified=true, resolve should succeed
            let result = mgr2.resolve(
                request_id,
                ApprovalDecision::Approved,
                None,
                true,
                Some("admin"),
            );
            assert!(result.is_ok());
        });

        let decision = mgr.request_approval(req).await;
        assert_eq!(decision, ApprovalDecision::Approved);
    }

    #[tokio::test]
    async fn test_totp_grace_period() {
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            totp_grace_period_secs: 300,
            ..Default::default()
        };
        let mgr = Arc::new(ApprovalManager::new(policy));

        // First request: need totp_verified=true
        let req1 = make_request("agent-1", "shell_exec", 60);
        let id1 = req1.id;
        let mgr2 = Arc::clone(&mgr);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let result = mgr2.resolve(id1, ApprovalDecision::Approved, None, true, Some("admin"));
            assert!(result.is_ok());
        });
        mgr.request_approval(req1).await;

        // Second request: grace period should allow without totp_verified
        let req2 = make_request("agent-1", "shell_exec", 60);
        let id2 = req2.id;
        let mgr3 = Arc::clone(&mgr);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let result = mgr3.resolve(
                id2,
                ApprovalDecision::Approved,
                None,
                false,
                Some("admin"), // Same user_id → grace applies
            );
            assert!(result.is_ok());
        });
        let decision = mgr.request_approval(req2).await;
        assert_eq!(decision, ApprovalDecision::Approved);
    }

    #[test]
    fn test_totp_grace_zero_means_always_require() {
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            totp_grace_period_secs: 0,
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy.clone());
        // Even after recording grace, zero period means no grace
        mgr.record_totp_grace("admin");
        assert!(!mgr.is_within_totp_grace("admin", &policy));
    }

    /// The HTTP rate limiter's per-request gate: `would_verify_totp` must
    /// mirror what `approve_request`/`resolve` enforce — a code only for a
    /// tool inside `totp_tools`, and only outside the grace window — because
    /// the limiter spends the caller's login bucket on its answer.
    #[test]
    fn would_verify_totp_is_narrowed_by_totp_tools() {
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            totp_tools: vec!["shell_exec".to_string()],
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        let listed = make_request("agent-1", "shell_exec", 60);
        let listed_id = mgr.submit_manual_request(listed).unwrap();
        let unlisted = make_request("agent-1", "file_write", 60);
        let unlisted_id = mgr.submit_manual_request(unlisted).unwrap();

        assert!(
            mgr.would_verify_totp(listed_id, "api_admin"),
            "a tool inside totp_tools verifies a code"
        );
        assert!(
            !mgr.would_verify_totp(unlisted_id, "api_admin"),
            "a tool outside totp_tools verifies nothing, so there is no code to meter"
        );
        assert!(
            !mgr.would_verify_totp(Uuid::new_v4(), "api_admin"),
            "an unknown approval id has nothing to verify"
        );
    }

    /// An empty `totp_tools` means every tool verifies a code under
    /// `second_factor = totp`; the tool-independent variants verify none.
    #[test]
    fn would_verify_totp_covers_every_tool_when_totp_tools_is_empty() {
        let mgr = ApprovalManager::new(ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            totp_tools: Vec::new(),
            ..Default::default()
        });
        for tool in ["shell_exec", "file_write"] {
            let id = mgr
                .submit_manual_request(make_request("agent-1", tool, 60))
                .unwrap();
            assert!(
                mgr.would_verify_totp(id, "api_admin"),
                "{tool} must verify a code while totp_tools is empty"
            );
        }

        for second_factor in [SecondFactor::None, SecondFactor::Login] {
            let mgr = ApprovalManager::new(ApprovalPolicy {
                second_factor,
                ..Default::default()
            });
            let id = mgr
                .submit_manual_request(make_request("agent-1", "shell_exec", 60))
                .unwrap();
            assert!(
                !mgr.would_verify_totp(id, "api_admin"),
                "{second_factor:?} verifies no approval code"
            );
        }
    }

    /// A successful code verification opens the grace window: approvals inside
    /// it verify nothing, so the limiter must stop metering them even for a
    /// listed tool — and another caller's grace must not answer for the API
    /// caller.
    #[test]
    fn would_verify_totp_honours_the_grace_window() {
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            totp_grace_period_secs: 300,
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        let listed = make_request("agent-1", "shell_exec", 60);
        let listed_id = mgr.submit_manual_request(listed).unwrap();
        assert!(mgr.would_verify_totp(listed_id, "api_admin"));

        // Someone else's grace must not cover the API caller.
        mgr.record_totp_grace("someone-else");
        assert!(
            mgr.would_verify_totp(listed_id, "api_admin"),
            "grace is per caller; another caller's success must not skip the API caller's code"
        );

        // The API caller's own successful verification does.
        mgr.record_totp_grace("api_admin");
        assert!(
            !mgr.would_verify_totp(listed_id, "api_admin"),
            "inside the grace window no code is demanded, so there is nothing to meter"
        );
    }

    /// Regression (#5144): `gc_expired_totp_entries` must drop grace
    /// entries that can no longer satisfy `is_within_totp_grace` and
    /// failure entries whose lockout window has elapsed, so the maps
    /// stay bounded by *currently-relevant* sender IDs instead of every
    /// sender seen over the daemon's lifetime. Entries that still gate a
    /// decision (pre-threshold failure counters) must be preserved.
    #[test]
    fn gc_drops_only_dead_totp_entries() {
        // grace_period == 0 → no grace entry can ever be honoured, so a
        // sweep must drop every grace entry regardless of age. This
        // exercises the GC deterministically without real-time waits.
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            totp_grace_period_secs: 0,
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        mgr.record_totp_grace("alice");
        mgr.record_totp_grace("bob");
        assert_eq!(
            mgr.totp_grace.lock().unwrap().len(),
            2,
            "grace entries recorded before sweep"
        );

        // Two pre-threshold failures (count < TOTP_MAX_FAILURES, so
        // lockout_start stays None) — these must survive the sweep
        // because they still gate brute-force counting.
        let _ = mgr.record_totp_failure("charlie");
        let _ = mgr.record_totp_failure("charlie");
        assert_eq!(
            mgr.totp_failures.lock().unwrap().len(),
            1,
            "pre-threshold failure entry recorded"
        );

        mgr.gc_expired_totp_entries();

        assert_eq!(
            mgr.totp_grace.lock().unwrap().len(),
            0,
            "grace entries must be reaped when grace is disabled"
        );
        assert_eq!(
            mgr.totp_failures.lock().unwrap().len(),
            1,
            "pre-threshold failure entry must be preserved (still gates counting)"
        );
        // Charlie's counter must be intact.
        assert!(!mgr.is_totp_locked_out("charlie"));
    }

    #[test]
    fn test_reject_does_not_require_totp() {
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);
        // Reject should work without TOTP (request won't exist, but the TOTP
        // gate should not block it — error should be "not found", not "TOTP")
        let result = mgr.resolve(Uuid::new_v4(), ApprovalDecision::Denied, None, false, None);
        assert!(result.is_err());
        assert!(!result.unwrap_err().contains("TOTP"));
    }

    #[test]
    fn test_verify_totp_code_invalid_secret() {
        let result = ApprovalManager::verify_totp_code("not-valid-base32!!!", "123456");
        assert!(result.is_err());
    }

    #[test]
    fn test_instance_totp_wrappers_match_static_helpers() {
        // The instance-method wrappers added for #3744 must produce shapes
        // equivalent to the static helpers so the API layer can switch over
        // without behavior changes. Secrets are random so we compare shape,
        // not bytes.
        let mgr = make_manager_with_db();
        let (secret, uri, qr) = mgr.new_totp_secret("LibreFang", "admin").unwrap();
        assert!(!secret.is_empty());
        assert!(uri.starts_with("otpauth://totp/"));
        assert!(uri.contains("LibreFang"));
        assert!(!qr.is_empty());

        let codes = mgr.new_recovery_codes();
        let static_codes = ApprovalManager::generate_recovery_codes();
        assert_eq!(codes.len(), static_codes.len());
        for c in &codes {
            // Same XXXX-XXXX-XXXX-XXXX hex shape as the static helper.
            assert_eq!(c.len(), 19);
            assert_eq!(c.matches('-').count(), 3);
        }
    }

    #[test]
    fn test_generate_totp_secret() {
        let (secret, uri, qr) =
            ApprovalManager::generate_totp_secret("LibreFang", "admin").unwrap();
        assert!(!secret.is_empty());
        assert!(uri.starts_with("otpauth://totp/"));
        assert!(uri.contains("LibreFang"));
        assert!(!qr.is_empty()); // base64-encoded PNG
    }

    // -----------------------------------------------------------------------
    // End-to-end TOTP flow
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn test_e2e_totp_setup_verify_approve_grace() {
        // 1. Generate secret
        let (secret, uri, _qr) =
            ApprovalManager::generate_totp_secret("LibreFang", "test").unwrap();
        assert!(uri.contains("LibreFang"));

        // 2. Generate a valid code from the secret
        let totp_secret = Secret::try_from_base32(&secret).unwrap();
        let totp = TotpBuilder::new()
            .with_algorithm(Algorithm::SHA1)
            .with_skew(1)
            .with_step_duration(30)
            .with_secret(totp_secret)
            .with_issuer(Some("LibreFang".to_string()))
            .with_account_name("test".to_string())
            .build()
            .unwrap();
        let valid_code = totp.generate_current().to_string();

        // 3. Verify the code against our verify function
        assert!(ApprovalManager::verify_totp_code(&secret, &valid_code).unwrap());
        assert!(!ApprovalManager::verify_totp_code(&secret, "000000").unwrap());

        // 4. Full approval flow with TOTP
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            totp_grace_period_secs: 300,
            ..Default::default()
        };
        let mgr = Arc::new(ApprovalManager::new(policy));

        let req = make_request("agent-e2e", "shell_exec", 60);
        let id = req.id;
        let mgr2 = Arc::clone(&mgr);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;

            // Without TOTP → rejected
            let err = mgr2
                .resolve(id, ApprovalDecision::Approved, None, false, Some("user1"))
                .unwrap_err();
            assert!(err.contains("TOTP"));

            // With TOTP → approved
            let ok = mgr2.resolve(id, ApprovalDecision::Approved, None, true, Some("user1"));
            assert!(ok.is_ok());
        });
        let decision = mgr.request_approval(req).await;
        assert_eq!(decision, ApprovalDecision::Approved);

        // 5. Grace period — second approval without TOTP should work
        let req2 = make_request("agent-e2e", "shell_exec", 60);
        let id2 = req2.id;
        let mgr3 = Arc::clone(&mgr);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let ok = mgr3.resolve(
                id2,
                ApprovalDecision::Approved,
                None,
                false,
                Some("user1"), // same user → grace applies
            );
            assert!(ok.is_ok());
        });
        let d2 = mgr.request_approval(req2).await;
        assert_eq!(d2, ApprovalDecision::Approved);

        // 6. Different user has no grace
        let req3 = make_request("agent-e2e", "shell_exec", 60);
        let id3 = req3.id;
        let mgr4 = Arc::clone(&mgr);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let err = mgr4
                .resolve(id3, ApprovalDecision::Approved, None, false, Some("user2"))
                .unwrap_err();
            assert!(err.contains("TOTP"));
            // Clean up
            let _ = mgr4.resolve(id3, ApprovalDecision::Denied, None, false, None);
        });
        mgr.request_approval(req3).await;
    }

    #[test]
    fn test_recovery_code_generate_and_verify() {
        let codes = ApprovalManager::generate_recovery_codes();
        assert_eq!(codes.len(), 8);
        // Each code is XXXX-XXXX-XXXX-XXXX format (19 chars: 16 hex + 3 dashes)
        for code in &codes {
            assert_eq!(code.len(), 19);
            assert!(code.contains('-'));
        }

        // Verify and consume
        let json = serde_json::to_string(&codes).unwrap();
        let (matched, remaining_json) =
            ApprovalManager::verify_recovery_code(&json, &codes[0]).unwrap();
        assert!(matched);
        let remaining: Vec<String> = serde_json::from_str(&remaining_json).unwrap();
        assert_eq!(remaining.len(), 7);
        assert!(!remaining.contains(&codes[0]));

        // Same code should not match again
        let (matched2, _) =
            ApprovalManager::verify_recovery_code(&remaining_json, &codes[0]).unwrap();
        assert!(!matched2);
    }

    #[test]
    fn test_totp_rate_limiting() {
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            ..Default::default()
        };
        let mgr = ApprovalManager::new(policy);

        // Not locked out initially
        assert!(!mgr.is_totp_locked_out("user1"));

        // Record failures up to threshold
        for _ in 0..5 {
            let _ = mgr.record_totp_failure("user1");
        }
        assert!(mgr.is_totp_locked_out("user1"));

        // Different user is not locked out
        assert!(!mgr.is_totp_locked_out("user2"));
    }

    #[test]
    fn test_per_tool_totp() {
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            totp_tools: vec!["shell_exec".to_string()],
            ..Default::default()
        };
        // shell_exec needs TOTP
        assert!(policy.tool_requires_totp("shell_exec"));
        // file_write does not
        assert!(!policy.tool_requires_totp("file_write"));

        // Empty totp_tools → all tools need TOTP
        let policy2 = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            ..Default::default()
        };
        assert!(policy2.tool_requires_totp("shell_exec"));
        assert!(policy2.tool_requires_totp("file_write"));
        assert!(policy2.tool_requires_totp("anything"));
    }

    // -----------------------------------------------------------------------
    // TOTP replay prevention (#3359)
    // -----------------------------------------------------------------------

    fn make_manager_with_db() -> ApprovalManager {
        let pool = Pool::builder()
            .max_size(1)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        {
            let conn = pool.get().unwrap();
            librefang_memory::migration::run_migrations(&conn).unwrap();
        }
        ApprovalManager::new_with_db(ApprovalPolicy::default(), pool)
    }

    #[test]
    fn approval_audit_queries_surface_storage_errors() {
        let manager = make_manager_with_db();
        manager
            .audit_db
            .as_ref()
            .unwrap()
            .get()
            .unwrap()
            .execute("DROP TABLE approval_audit", [])
            .unwrap();

        assert!(manager.query_audit(50, 0, None, None).is_err());
        assert!(manager.audit_count(None, None).is_err());
    }

    #[test]
    fn approval_audit_query_does_not_silently_drop_corrupt_rows() {
        let manager = make_manager_with_db();
        manager
            .audit_db
            .as_ref()
            .unwrap()
            .get()
            .unwrap()
            .execute(
                "INSERT INTO approval_audit \
                 (id, request_id, agent_id, tool_name, decision, decided_at, requested_at) \
                 VALUES ('audit-corrupt', 'request-corrupt', X'00', 'shell_exec', \
                         'approved', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                [],
            )
            .unwrap();

        assert!(manager.query_audit(50, 0, None, None).is_err());
    }

    // -----------------------------------------------------------------------
    // #6492 Bug 1 — `auto_approve` shorthand is applied when a policy is installed (not just in a unit test that manually calls apply_shorthands)
    // -----------------------------------------------------------------------

    #[test]
    fn auto_approve_shorthand_applied_at_construction() {
        // A default policy gates shell_exec; with `auto_approve = true` the manager must ungate everything at construction time.
        // Before #6492 this only happened if a caller remembered to call apply_shorthands, which no production path did.
        let policy = ApprovalPolicy {
            auto_approve: true,
            ..Default::default()
        };
        assert!(
            !policy.require_approval.is_empty(),
            "precondition: default policy has a non-empty require list"
        );
        let mgr = ApprovalManager::new(policy);
        assert!(
            mgr.policy().require_approval.is_empty(),
            "auto_approve must clear require_approval at construction"
        );
        assert!(!mgr.requires_approval("shell_exec"));
    }

    #[test]
    fn auto_approve_shorthand_applied_at_construction_with_db() {
        // Same guarantee on the daemon-boot path (`new_with_db`).
        let pool = Pool::builder()
            .max_size(1)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        {
            let conn = pool.get().unwrap();
            librefang_memory::migration::run_migrations(&conn).unwrap();
        }
        let policy = ApprovalPolicy {
            auto_approve: true,
            ..Default::default()
        };
        let mgr = ApprovalManager::new_with_db(policy, pool);
        assert!(mgr.policy().require_approval.is_empty());
        assert!(!mgr.requires_approval("file_write"));
    }

    #[test]
    fn auto_approve_shorthand_applied_on_hot_reload() {
        // A `POST /api/config/reload` that flips `auto_approve = true` routes through `update_policy`, which must also apply the shorthand.
        let mgr = default_manager();
        assert!(mgr.requires_approval("shell_exec"));
        mgr.update_policy(ApprovalPolicy {
            auto_approve: true,
            ..Default::default()
        });
        assert!(mgr.policy().require_approval.is_empty());
        assert!(!mgr.requires_approval("shell_exec"));
    }

    // -----------------------------------------------------------------------
    // #6492 Bug 3 — double-resolve is a deterministic conflict, never a 404
    // -----------------------------------------------------------------------

    fn seed_pending(mgr: &ApprovalManager, req: ApprovalRequest) -> Uuid {
        let id = req.id;
        mgr.db_insert_pending(&req, None);
        mgr.pending.insert(
            id,
            PendingRequest {
                request: req,
                sender: None,
                deferred: None,
                submitted_at: chrono::Utc::now(),
            },
        );
        id
    }

    #[test]
    fn double_resolve_reports_already_resolved() {
        let mgr = make_manager_with_db();
        let id = seed_pending(&mgr, make_request("agent-x", "shell_exec", 300));
        mgr.resolve(
            id,
            ApprovalDecision::Approved,
            Some("api".into()),
            false,
            None,
        )
        .expect("first resolve succeeds");
        let err = mgr
            .resolve(
                id,
                ApprovalDecision::Approved,
                Some("api".into()),
                false,
                None,
            )
            .expect_err("second resolve must be rejected");
        assert!(err.starts_with("Already "), "got: {err}");
        assert!(err.contains("approved"), "got: {err}");
    }

    #[test]
    fn double_resolve_stays_a_conflict_after_recent_eviction() {
        // Once the in-memory `recent` ring evicts the resolution, a re-resolve must still report "Already …" (→ 409) via the durable audit log — not degrade to "not found" (→ 404), which was the pre-#6492 flip.
        let mgr = make_manager_with_db();
        let id = seed_pending(&mgr, make_request("agent-x", "shell_exec", 300));
        mgr.resolve(
            id,
            ApprovalDecision::Denied,
            Some("api".into()),
            false,
            None,
        )
        .expect("first resolve succeeds");
        // Simulate the 100-slot ring buffer aging the entry out.
        ApprovalManager::lock_state(&mgr.recent, "recent").clear();
        let err = mgr
            .resolve(
                id,
                ApprovalDecision::Denied,
                Some("api".into()),
                false,
                None,
            )
            .expect_err("second resolve must still be rejected");
        assert!(
            err.starts_with("Already "),
            "audit-log fallback must keep it a conflict, got: {err}"
        );
        assert!(err.contains("denied"), "got: {err}");
    }

    #[test]
    fn resolve_genuinely_unknown_id_is_not_found() {
        // A never-existed id must stay "not found" (→ 404), never a false 409.
        let mgr = make_manager_with_db();
        let err = mgr
            .resolve(
                Uuid::new_v4(),
                ApprovalDecision::Approved,
                Some("api".into()),
                false,
                None,
            )
            .expect_err("unknown id must be rejected");
        assert!(err.contains("not found"), "got: {err}");
    }

    #[test]
    fn test_totp_replay_prevention_code_not_used_initially() {
        let mgr = make_manager_with_db();
        // A fresh code should not be marked as used.
        assert!(!mgr.is_totp_code_used("123456"));
    }

    #[test]
    fn test_verify_totp_instance_matches_static_helper() {
        // The instance-method wrapper added for #3744 must agree with the
        // existing static helper for the same inputs. Use a deliberately
        // bogus code so both paths return Ok(false) without time dependency.
        let mgr = make_manager_with_db();
        let (secret, _uri, _qr) =
            ApprovalManager::generate_totp_secret("LibreFang", "test").expect("totp secret");
        let via_instance = mgr.verify_totp(&secret, "000000", "LibreFang");
        let via_static =
            ApprovalManager::verify_totp_code_with_issuer(&secret, "000000", "LibreFang");
        assert_eq!(via_instance.is_ok(), via_static.is_ok());
        assert_eq!(via_instance.unwrap_or(true), via_static.unwrap_or(false));
    }

    #[test]
    fn test_totp_replay_prevention_code_rejected_after_use() {
        let mgr = make_manager_with_db();
        mgr.record_totp_code_used("123456");
        // The same code must now be detected as already used.
        assert!(mgr.is_totp_code_used("123456"));
    }

    #[test]
    fn test_totp_replay_prevention_different_code_not_blocked() {
        let mgr = make_manager_with_db();
        mgr.record_totp_code_used("123456");
        // A different code must not be blocked.
        assert!(!mgr.is_totp_code_used("654321"));
    }

    /// Two OIDC callbacks carrying the same `state` nonce race on the replay table; exactly one claim may win.
    #[test]
    fn concurrent_oauth_nonce_claim_has_exactly_one_winner() {
        use std::sync::Barrier;
        use std::thread;

        let workers = 16;
        let manager = Arc::new(make_manager_with_db());
        let barrier = Arc::new(Barrier::new(workers));
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let manager = Arc::clone(&manager);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    manager
                        .claim_oauth_nonce("same-nonce")
                        .expect("claim query")
                })
            })
            .collect();
        let winners = handles
            .into_iter()
            .map(|handle| handle.join().expect("claim worker"))
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1);
    }

    #[test]
    fn oauth_nonce_claim_rejects_replay_and_reclaims_expired() {
        let mgr = make_manager_with_db();
        assert_eq!(mgr.claim_oauth_nonce("n1"), Ok(true));
        assert_eq!(mgr.claim_oauth_nonce("n1"), Ok(false));
        assert!(mgr.is_oauth_nonce_used("n1"));
        assert_eq!(mgr.claim_oauth_nonce("n2"), Ok(true));
        {
            let conn = mgr.audit_db.as_ref().unwrap().get().unwrap();
            conn.execute("UPDATE oauth_used_nonces SET used_at = used_at - 7200", [])
                .unwrap();
        }
        assert_eq!(mgr.claim_oauth_nonce("n1"), Ok(true));
    }

    #[test]
    fn oauth_nonce_claim_without_db_is_permissive() {
        let mgr = ApprovalManager::new(ApprovalPolicy::default());
        assert_eq!(mgr.claim_oauth_nonce("n"), Ok(true));
        assert_eq!(mgr.claim_oauth_nonce("n"), Ok(true));
    }

    /// The replay table is the cross-task/process serialization point: even when many workers race with the same valid code, exactly one claim may authorize an action.
    #[test]
    fn concurrent_totp_claim_has_exactly_one_winner() {
        use std::sync::Barrier;
        use std::thread;

        let workers = 16;
        let manager = Arc::new(make_manager_with_db());
        let barrier = Arc::new(Barrier::new(workers));
        let handles: Vec<_> = (0..workers)
            .map(|index| {
                let manager = Arc::clone(&manager);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    manager
                        .claim_totp_code_used_for("246810", Some(&format!("approval:{index}")))
                        .expect("claim query")
                })
            })
            .collect();

        let outcomes: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().expect("claim worker"))
            .collect();
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, TotpCodeClaim::Claimed))
                .count(),
            1
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, TotpCodeClaim::AlreadyUsed))
                .count(),
            workers - 1
        );
    }

    #[test]
    fn totp_claim_rejects_live_record_and_refreshes_expired_record() {
        let manager = make_manager_with_db();
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let insert_record = |code: &str, age_secs: i64| {
            manager
                .audit_db
                .as_ref()
                .unwrap()
                .get()
                .unwrap()
                .execute(
                    "INSERT INTO totp_used_codes (code_hash, used_at, bound_to)
                     VALUES (?1, ?2, NULL)",
                    rusqlite::params![ApprovalManager::totp_code_hash(code), now_unix - age_secs],
                )
                .unwrap();
        };

        insert_record("111222", 75);
        assert_eq!(
            manager
                .claim_totp_code_used_for("111222", Some("live"))
                .unwrap(),
            TotpCodeClaim::AlreadyUsed,
            "75 seconds remains inside the 90-second skew-aware replay window"
        );

        insert_record("333444", 100);
        assert_eq!(
            manager
                .claim_totp_code_used_for("333444", Some("refreshed"))
                .unwrap(),
            TotpCodeClaim::Claimed,
            "an expired hash must not permanently ban a future repeated code value"
        );
    }

    #[test]
    fn test_totp_code_hash_does_not_store_plaintext() {
        // The hash of "123456" must not equal "123456".
        let hash = ApprovalManager::totp_code_hash("123456");
        assert_ne!(hash, "123456");
        // It must be a 64-character hex string (SHA-256 output).
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    /// Issue #3360: TOTP codes must remain single-use across approvals — even
    /// if an attacker rewrites the path of an in-flight `(code, approve)`
    /// request to a *different* approval id, the second use of that code is
    /// rejected because `is_totp_code_used` is keyed on the code hash alone.
    /// `record_totp_code_used_for` records the binding for audit but does not
    /// scope replay detection.
    #[test]
    fn issue_3360_totp_code_single_use_across_actions() {
        let mgr = make_manager_with_db();
        mgr.record_totp_code_used_for(
            "987654",
            Some("approval:11111111-1111-1111-1111-111111111111"),
        )
        .expect("record TOTP code");
        // Same code claimed for a different approval — must still be flagged
        // as used. Without this an attacker rewriting the path could replay
        // a captured TOTP request to authorize a higher-impact approval.
        assert!(mgr.is_totp_code_used("987654"));
    }

    /// Finding #27: the replay-detection window must be at least as wide as the
    /// cryptographic acceptance window (90 s = three 30-second steps under
    /// `TOTP_SKEW_STEPS = 1`). A code first accepted during its future-skew
    /// branch (client clock ahead of the server) is recorded with `used_at` up
    /// to ~30 s before its own step begins; with the old 60 s lookup window it
    /// stopped being flagged as used ~30 s before it stopped verifying, leaving
    /// a replay gap. A record aged 75 s (>60 s, <90 s) must still count as used.
    #[test]
    fn finding_27_replay_window_covers_full_skew_acceptance() {
        let mgr = make_manager_with_db();
        let hash = ApprovalManager::totp_code_hash("135790");
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        // Simulate a code recorded 75 seconds ago — inside the 90 s acceptance
        // window but outside the old 60 s replay window.
        let used_at = now_unix - 75;
        {
            let conn = mgr.audit_db.as_ref().unwrap().get().unwrap();
            conn.execute(
                "INSERT INTO totp_used_codes (code_hash, used_at, bound_to)
                 VALUES (?1, ?2, ?3)",
                rusqlite::params![hash, used_at, Option::<&str>::None],
            )
            .unwrap();
        }
        // With the widened (90 s) window this must be detected as used; the old
        // 60 s window would have returned false, reopening the replay gap.
        assert!(mgr.is_totp_code_used("135790"));
    }

    /// #5136: `load_totp_lockout` reconstructs `Instant::now() - elapsed`.
    /// `Instant - Duration` panics when the result predates the platform's
    /// monotonic origin (Linux: process boot) — so a lockout row restored
    /// within the first `elapsed` seconds of a cold-started daemon panicked.
    /// The `checked_sub(..).unwrap_or(now)` guard must keep the restore
    /// path total: a stale-but-unexpired row yields `Some(Instant)` (never a
    /// future instant) and never panics.
    #[test]
    fn issue_5136_load_totp_lockout_does_not_panic_on_stale_row() {
        let pool = Pool::builder()
            .max_size(1)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        {
            let conn = pool.get().unwrap();
            librefang_memory::migration::run_migrations(&conn).unwrap();
            let now_unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64;
            // locked_at far in the past but still inside the 300s window
            // (elapsed = 290s): exercises the Instant-reconstruction branch
            // with a large `elapsed`, the exact shape that underflows on a
            // freshly-booted process.
            conn.execute(
                "INSERT INTO totp_lockout (sender_id, failures, locked_at)
                 VALUES (?1, ?2, ?3)",
                rusqlite::params!["stale-sender", TOTP_MAX_FAILURES as i64, now_unix - 290],
            )
            .unwrap();
        }

        // Must not panic regardless of how young this test process is.
        let map = ApprovalManager::load_totp_lockout(&pool);
        let (failures, lockout_start) = map.get("stale-sender").expect("stale lockout restored");
        assert_eq!(*failures, TOTP_MAX_FAILURES);
        let started = lockout_start.expect("lockout_start reconstructed");
        // The reconstructed instant must not be in the future (worst case it
        // is the `now` fallback, i.e. <= Instant::now()).
        assert!(
            started <= Instant::now(),
            "reconstructed lockout_start must not be in the future"
        );
    }

    /// The atomic claim MUST surface a DB write failure as `Err`,
    /// not swallow it as `Ok`. A silent failure leaves the code out of the
    /// replay-detection table, letting an attacker reuse the same code
    /// immediately. Simulate the failure by dropping the underlying table
    /// out from under the manager (e.g. a corrupted/mis-migrated audit DB).
    #[test]
    fn atomic_totp_claim_surfaces_db_failure() {
        let pool = Pool::builder()
            .max_size(1)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        {
            let conn = pool.get().unwrap();
            librefang_memory::migration::run_migrations(&conn).unwrap();
        }
        let mgr = ApprovalManager::new_with_db(ApprovalPolicy::default(), pool.clone());

        pool.get()
            .unwrap()
            .execute("DROP TABLE totp_used_codes", [])
            .unwrap();

        mgr.claim_totp_code_used_for("999111", Some("approval:abc"))
            .expect_err("DB write must surface as Err so the caller can return 500");
    }

    // -----------------------------------------------------------------------
    // Per-session queue methods (Hermes-Agent parity)
    // -----------------------------------------------------------------------

    fn make_session_request(agent_id: &str, session_id: &str) -> ApprovalRequest {
        let mut req = make_request(agent_id, "shell_exec", 300);
        req.session_id = Some(session_id.to_string());
        req
    }

    #[test]
    fn test_list_pending_for_session_empty() {
        let mgr = default_manager();
        assert!(mgr.list_pending_for_session("sess-1").is_empty());
        assert!(!mgr.has_pending_for_session("sess-1"));
    }

    #[tokio::test]
    async fn test_list_pending_for_session_scoped() {
        let mgr = Arc::new(default_manager());

        // Submit two requests for sess-A and one for sess-B
        let req_a1 = make_session_request("agent-1", "sess-A");
        let req_a2 = make_session_request("agent-1", "sess-A");
        let req_b1 = make_session_request("agent-2", "sess-B");

        let id_a1 = req_a1.id;
        let id_a2 = req_a2.id;
        let id_b1 = req_b1.id;

        for req in [req_a1, req_a2, req_b1] {
            let m = Arc::clone(&mgr);
            tokio::spawn(async move { m.request_approval(req).await });
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        let a_pending = mgr.list_pending_for_session("sess-A");
        assert_eq!(a_pending.len(), 2);
        assert!(a_pending
            .iter()
            .all(|r| r.session_id.as_deref() == Some("sess-A")));

        let b_pending = mgr.list_pending_for_session("sess-B");
        assert_eq!(b_pending.len(), 1);
        assert!(mgr.has_pending_for_session("sess-A"));
        assert!(mgr.has_pending_for_session("sess-B"));
        assert!(!mgr.has_pending_for_session("sess-C"));

        // Cleanup
        for id in [id_a1, id_a2, id_b1] {
            let _ = mgr.resolve(id, ApprovalDecision::Denied, None, false, None);
        }
    }

    #[tokio::test]
    async fn test_resolve_all_for_session_approves_only_matching() {
        let mgr = Arc::new(default_manager());

        let req_a = make_session_request("agent-1", "sess-target");
        let req_b = make_session_request("agent-2", "sess-other");
        let id_a = req_a.id;
        let id_b = req_b.id;

        for req in [req_a, req_b] {
            let m = Arc::clone(&mgr);
            tokio::spawn(async move { m.request_approval(req).await });
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        // Resolve only the target session
        let resolved = mgr.resolve_all_for_session(
            "sess-target",
            ApprovalDecision::Approved,
            Some("test".to_string()),
        );
        assert_eq!(resolved, 1);

        // sess-other should still be pending
        assert!(mgr.has_pending_for_session("sess-other"));
        assert!(!mgr.has_pending_for_session("sess-target"));

        // Cleanup remaining
        let _ = mgr.resolve(id_b, ApprovalDecision::Denied, None, false, None);
        let _ = id_a; // already resolved above
    }

    #[tokio::test]
    async fn test_resolve_all_for_session_returns_zero_when_none_pending() {
        let mgr = default_manager();
        let resolved =
            mgr.resolve_all_for_session("nonexistent-session", ApprovalDecision::Approved, None);
        assert_eq!(resolved, 0);
    }

    #[tokio::test]
    async fn test_resolve_all_for_session_unblocks_waiting_agents() {
        // Verify that agents blocking on request_approval() are properly
        // unblocked when resolve_all_for_session resolves their request.
        let mgr = Arc::new(default_manager());

        let req = make_session_request("agent-1", "sess-unblock");
        let id = req.id;

        let mgr2 = Arc::clone(&mgr);
        let handle = tokio::spawn(async move { mgr2.request_approval(req).await });

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let resolved = mgr.resolve_all_for_session(
            "sess-unblock",
            ApprovalDecision::Approved,
            Some("batch".to_string()),
        );
        assert_eq!(resolved, 1);

        let decision = handle.await.unwrap();
        assert_eq!(decision, ApprovalDecision::Approved);

        let _ = id; // consumed by resolve_all
                    // Verify appears in recent
        let recent = mgr.list_recent(10);
        assert!(
            recent.iter().any(|r| r.request.id == id),
            "resolved approval should appear in recent list"
        );
    }

    // -----------------------------------------------------------------------
    // Additional session resolution tests
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn test_cross_agent_same_session_resolved() {
        // Requests from different agents in the same session are all resolved.
        let mgr = Arc::new(default_manager());

        let req_a1 = make_session_request("agent-1", "sess-shared");
        let req_a2 = make_session_request("agent-2", "sess-shared");
        let id_a1 = req_a1.id;
        let id_a2 = req_a2.id;

        for req in [req_a1, req_a2] {
            let m = Arc::clone(&mgr);
            tokio::spawn(async move { m.request_approval(req).await });
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let resolved = mgr.resolve_all_for_session(
            "sess-shared",
            ApprovalDecision::Approved,
            Some("batch".to_string()),
        );
        assert_eq!(resolved, 2);

        // Both agents should be unblocked.
        let recent = mgr.list_recent(10);
        assert_eq!(recent.len(), 2);
        assert!(recent.iter().any(|r| r.request.id == id_a1));
        assert!(recent.iter().any(|r| r.request.id == id_a2));
    }

    #[tokio::test]
    async fn test_resolve_all_for_session_totp_blocks_approval() {
        // When TOTP is required, resolve_all_for_session skips the item
        // (returns 0 for that item) and the item remains pending.
        let policy = ApprovalPolicy {
            second_factor: SecondFactor::Totp,
            ..Default::default()
        };
        let mgr = Arc::new(ApprovalManager::new(policy));

        let req = make_session_request("agent-1", "sess-totp");
        let id = req.id;
        let mgr2 = Arc::clone(&mgr);
        tokio::spawn(async move { mgr2.request_approval(req).await });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        // Without totp_verified, resolve returns Err → item is skipped.
        let resolved = mgr.resolve_all_for_session(
            "sess-totp",
            ApprovalDecision::Approved,
            Some("batch".to_string()),
        );
        assert_eq!(resolved, 0); // Skipped, not approved.

        // Request should still be pending (not consumed).
        assert!(mgr.get_pending(id).is_some());

        // With totp_verified=true, it should succeed.
        let (resp, _) = mgr
            .resolve(
                id,
                ApprovalDecision::Approved,
                Some("admin".to_string()),
                true,
                Some("admin"),
            )
            .unwrap();
        assert!(resp.decision.is_approved());

        let recent = mgr.list_recent(10);
        assert!(recent.iter().any(|r| r.request.id == id));
    }

    #[tokio::test]
    async fn test_submit_request_dedup_same_tool_use_id() {
        // Duplicate tool_use_id in same session is rejected.
        let mgr = Arc::new(default_manager());
        let deferred = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "dedup-id".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };

        let req1 = make_session_request("agent-1", "sess-dedup");
        let id1 = mgr.submit_request(req1, deferred.clone()).unwrap();

        // Same tool_use_id: rejected.
        let req2 = make_session_request("agent-1", "sess-dedup");
        let result = mgr.submit_request(req2, deferred.clone());
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Duplicate"));

        // Different tool_use_id: allowed even if same session.
        let deferred2 = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "dedup-id-2".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };
        let req3 = make_session_request("agent-1", "sess-dedup");
        let id3 = mgr.submit_request(req3, deferred2).unwrap();
        assert_ne!(id1, id3);

        // Cleanup.
        let _ = mgr.resolve(id1, ApprovalDecision::Denied, None, false, None);
        let _ = mgr.resolve(id3, ApprovalDecision::Denied, None, false, None);
    }

    #[tokio::test]
    async fn submission_writes_pending_audit_row_and_persists_pending_table() {
        // #3611: a daemon crash mid-flight must not erase the audit trail.
        // Submission writes a `pending` row immediately so the request is
        // observable even if resolve / expire never runs.
        let mgr = Arc::new(make_manager_with_db());
        let deferred = DeferredToolExecution {
            agent_id: "agent-3611".to_string(),
            tool_use_id: "tool-3611".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "echo hi"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };
        let req = make_session_request("agent-3611", "sess-3611");
        let request_id = mgr.submit_request(req, deferred).unwrap();

        // Audit row exists with `pending` decision before any resolve.
        let audit = mgr.query_audit(50, 0, Some("agent-3611"), None).unwrap();
        assert!(
            audit
                .iter()
                .any(|e| e.request_id == request_id.to_string() && e.decision == "pending"),
            "submission must write a pending audit row, got: {audit:?}"
        );

        // Pending row also lives in the dedicated table (cross-restart survival).
        assert!(mgr.get_pending(request_id).is_some());
    }

    // -----------------------------------------------------------------------
    // approval_audit retention (#3468)
    // -----------------------------------------------------------------------

    #[test]
    fn prune_audit_drops_old_rows_keeps_recent() {
        let pool = Pool::builder()
            .max_size(1)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        {
            let conn = pool.get().unwrap();
            librefang_memory::migration::run_migrations(&conn).unwrap();
        }
        let mgr = ApprovalManager::new_with_db(ApprovalPolicy::default(), pool.clone());

        let now = chrono::Utc::now();
        let old = (now - chrono::Duration::days(120)).to_rfc3339();
        let recent = (now - chrono::Duration::days(10)).to_rfc3339();
        {
            let g = pool.get().unwrap();
            let insert = |id: &str, decided_at: &str| {
                g.execute(
                    "INSERT INTO approval_audit (id, request_id, agent_id, tool_name, decision, decided_at, requested_at) \
                     VALUES (?1, 'req', 'a', 'shell_exec', 'approved', ?2, ?2)",
                    rusqlite::params![id, decided_at],
                )
                .unwrap();
            };
            insert("old1", &old);
            insert("old2", &old);
            insert("recent1", &recent);
        }

        let pruned = mgr.prune_audit(90);
        assert_eq!(pruned, 2, "two 120-day-old rows should be deleted");

        let remaining: i64 = pool
            .get()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM approval_audit", [], |row| row.get(0))
            .unwrap();
        assert_eq!(remaining, 1);
    }

    #[test]
    fn prune_audit_zero_disabled() {
        let pool = Pool::builder()
            .max_size(1)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        {
            let conn = pool.get().unwrap();
            librefang_memory::migration::run_migrations(&conn).unwrap();
        }
        let mgr = ApprovalManager::new_with_db(ApprovalPolicy::default(), pool);
        assert_eq!(mgr.prune_audit(0), 0);
    }

    // -----------------------------------------------------------------------
    // Security hardening: recovery code entropy + TOCTOU (#3591 / #3584)
    // -----------------------------------------------------------------------

    #[test]
    fn test_recovery_code_new_format_length_and_chars() {
        let codes = ApprovalManager::generate_recovery_codes();
        assert_eq!(codes.len(), 8, "must generate exactly 8 codes");
        for code in &codes {
            // New format: XXXX-XXXX-XXXX-XXXX = 19 chars (16 hex + 3 dashes)
            assert_eq!(
                code.len(),
                19,
                "each code must be 19 chars (16 hex + 3 dashes), got: {code}"
            );
            let parts: Vec<&str> = code.split('-').collect();
            assert_eq!(
                parts.len(),
                4,
                "code must have 4 dash-separated groups: {code}"
            );
            for part in &parts {
                assert_eq!(part.len(), 4, "each group must be 4 chars: {code}");
                assert!(
                    part.chars().all(|c| c.is_ascii_hexdigit()),
                    "each group must be hex: {code}"
                );
            }
            assert!(
                ApprovalManager::is_recovery_code_format(code),
                "generated code must pass format check: {code}"
            );
        }
        // All codes must be unique
        let unique: std::collections::HashSet<_> = codes.iter().collect();
        assert_eq!(unique.len(), 8, "all codes must be unique");
    }

    #[test]
    fn test_recovery_code_old_format_still_verifies() {
        // Old DDDD-DDDD codes stored in the vault must still verify (backward compat).
        assert!(
            ApprovalManager::is_recovery_code_format("1234-5678"),
            "old DDDD-DDDD format must still be recognized"
        );
        let old_codes = vec!["0000-0001".to_string(), "1234-5678".to_string()];
        let json = serde_json::to_string(&old_codes).unwrap();
        let (matched, remaining_json) =
            ApprovalManager::verify_recovery_code(&json, "1234-5678").unwrap();
        assert!(matched, "old format code must verify");
        let remaining: Vec<String> = serde_json::from_str(&remaining_json).unwrap();
        assert_eq!(remaining.len(), 1);
        assert!(!remaining.contains(&"1234-5678".to_string()));
    }

    #[test]
    fn test_recovery_code_ct_compare_correctness() {
        let codes = ApprovalManager::generate_recovery_codes();
        let json = serde_json::to_string(&codes).unwrap();

        // Valid code matches and is consumed
        let (matched, remaining_json) =
            ApprovalManager::verify_recovery_code(&json, &codes[2]).unwrap();
        assert!(matched, "valid code must match");
        let remaining: Vec<String> = serde_json::from_str(&remaining_json).unwrap();
        assert_eq!(remaining.len(), 7, "consumed code must be removed");
        assert!(!remaining.contains(&codes[2]));

        // Same code rejected after consumption
        let (matched2, _) =
            ApprovalManager::verify_recovery_code(&remaining_json, &codes[2]).unwrap();
        assert!(!matched2, "consumed code must not match again");

        // Wrong code never matches
        let (matched3, _) =
            ApprovalManager::verify_recovery_code(&json, "0000-0000-0000-0000").unwrap();
        assert!(!matched3, "garbage code must not match");

        // Case-insensitive: generated codes are lowercase hex; uppercase input must match
        let upper = codes[0].to_uppercase();
        let (matched4, _) = ApprovalManager::verify_recovery_code(&json, &upper).unwrap();
        assert!(matched4, "uppercase variant of a valid code must match");
    }

    /// Inputs whose length does not match any stored code must be rejected
    /// without panicking and without consuming a code. The constant-time
    /// scan branches only on `len()` (a non-secret), so timing differences
    /// here don't leak — but we still need to lock the *behavior*: empty
    /// input, oversized garbage, multi-byte UTF-8, and the legacy 9-char
    /// format against a vault of 19-char codes must all return `Ok(false)`.
    #[test]
    fn test_recovery_code_rejects_length_mismatch_inputs() {
        let codes = ApprovalManager::generate_recovery_codes();
        let json = serde_json::to_string(&codes).unwrap();

        let bogus = [
            "",
            "x",
            "1234-5678",                     // legacy length, won't match new vault
            "AAAA-BBBB-CCCC-DDDD-EEEE-FFFF", // way too long
            &"a".repeat(1024),               // pathological length
            "café-café-café-café",           // multi-byte UTF-8, byte-len != 19
        ];
        for input in bogus {
            let (matched, remaining_json) = ApprovalManager::verify_recovery_code(&json, input)
                .unwrap_or_else(|e| panic!("verify must not error on input {input:?}: {e}"));
            assert!(!matched, "length-mismatch input must not match: {input:?}");
            let remaining: Vec<String> = serde_json::from_str(&remaining_json).unwrap();
            assert_eq!(
                remaining.len(),
                8,
                "no code may be consumed on a length-mismatch reject (input: {input:?})"
            );
        }
    }

    #[test]
    fn test_check_and_record_totp_failure_atomic() {
        // Verify that check_and_record_totp_failure atomically prevents a sender
        // from exceeding the lockout threshold via concurrent calls.
        use std::sync::Arc;
        let mgr = Arc::new(ApprovalManager::new(ApprovalPolicy::default()));
        let sender = "concurrent_user";

        // Drive up to threshold - 1
        for _ in 0..(TOTP_MAX_FAILURES - 1) {
            let result = mgr.check_and_record_totp_failure(sender);
            assert!(result.is_ok(), "should record failures below threshold");
        }

        // The threshold-hitting call must also succeed (records the Nth failure)
        let result = mgr.check_and_record_totp_failure(sender);
        assert!(result.is_ok(), "Nth failure should be recorded");

        // All subsequent calls must return Err(true) = locked out
        let result2 = mgr.check_and_record_totp_failure(sender);
        assert_eq!(
            result2,
            Err(true),
            "call after lockout threshold must return Err(true)"
        );

        // Verify the public API also reports locked out
        assert!(mgr.is_totp_locked_out(sender));
    }

    #[test]
    fn test_check_and_record_totp_failure_concurrent_no_bypass() {
        // Spawn N threads all calling check_and_record_totp_failure concurrently.
        // The total accepted count must be exactly TOTP_MAX_FAILURES; the rest
        // must be rejected with Err(true).
        use std::sync::{Arc, Mutex};
        use std::thread;

        let mgr = Arc::new(ApprovalManager::new(ApprovalPolicy::default()));
        let sender = "parallel_user";
        let successes = Arc::new(Mutex::new(0u32));
        let lockouts = Arc::new(Mutex::new(0u32));

        let n_threads = 20usize;
        let handles: Vec<_> = (0..n_threads)
            .map(|_| {
                let mgr = Arc::clone(&mgr);
                let successes = Arc::clone(&successes);
                let lockouts = Arc::clone(&lockouts);
                thread::spawn(move || match mgr.check_and_record_totp_failure(sender) {
                    Ok(()) => *successes.lock().unwrap() += 1,
                    Err(true) => *lockouts.lock().unwrap() += 1,
                    Err(false) => {} // DB failure (no DB in this test → never happens)
                })
            })
            .collect();

        for h in handles {
            h.join().unwrap();
        }

        let s = *successes.lock().unwrap();
        let l = *lockouts.lock().unwrap();
        assert_eq!(
            s + l,
            n_threads as u32,
            "all calls must be accounted for: {s} successes + {l} lockouts"
        );
        // Exactly TOTP_MAX_FAILURES calls should have succeeded
        assert_eq!(
            s, TOTP_MAX_FAILURES,
            "exactly {TOTP_MAX_FAILURES} calls should succeed before lockout, got {s}"
        );
    }

    /// `recovery_code_format_matches` instance wrapper must agree with the
    /// static `is_recovery_code_format` helper across new + old + invalid
    /// formats. Lets `librefang-api` route handlers go through
    /// `state.kernel.approvals()` instead of importing
    /// `librefang_kernel::approval::ApprovalManager` directly (#3744).
    #[test]
    fn recovery_code_format_matches_agrees_with_static_helper() {
        let m = ApprovalManager::new(ApprovalPolicy::default());
        let cases = [
            "abcd-ef01-2345-6789", // new format, valid hex
            "ABCD-EF01-2345-6789", // new format, uppercase hex
            "1234-5678",           // old format, valid digits
            "abcd-efgh-2345-6789", // new format, invalid (g/h not hex)
            "12345-6789",          // wrong dash position
            "",                    // empty
            "not-a-code",          // garbage
        ];
        for c in cases {
            assert_eq!(
                m.recovery_code_format_matches(c),
                ApprovalManager::is_recovery_code_format(c),
                "instance wrapper must mirror static helper for input {c:?}",
            );
        }
    }

    /// `verify_totp_with_issuer` instance wrapper must agree with the static
    /// `verify_totp_code_with_issuer` helper for valid + invalid codes and
    /// for malformed secrets. Lets `librefang-api::channel_bridge` go through
    /// `kernel.approvals()` instead of importing `ApprovalManager` (#3744).
    #[test]
    fn verify_totp_with_issuer_matches_static_helper() {
        let (secret, _uri, _qr) =
            ApprovalManager::generate_totp_secret("LibreFang", "test@example.com")
                .expect("secret generation");
        let mgr = ApprovalManager::new(ApprovalPolicy::default());

        // Wrong code: both forms must return Ok(false).
        let static_res =
            ApprovalManager::verify_totp_code_with_issuer(&secret, "000000", "LibreFang");
        let instance_res = mgr.verify_totp_with_issuer(&secret, "000000", "LibreFang");
        assert_eq!(static_res, instance_res);
        assert_eq!(instance_res, Ok(false));

        // Malformed secret: both forms must return the same Err.
        let static_err =
            ApprovalManager::verify_totp_code_with_issuer("not-base32!!", "123456", "LibreFang");
        let instance_err = mgr.verify_totp_with_issuer("not-base32!!", "123456", "LibreFang");
        assert!(static_err.is_err());
        assert_eq!(static_err, instance_err);
    }

    // -----------------------------------------------------------------------
    // Property-based: requires_approval matches a brute-force oracle (#3409)
    // -----------------------------------------------------------------------

    /// Brute-force oracle for `ApprovalManager::requires_approval` against the
    /// shapes of pattern that production glob_matches handles for a tool name
    /// (no `/` and no `.`):
    ///
    /// - `"*"`             -> matches anything
    /// - `"prefix*"`       -> `value.starts_with(prefix)`
    /// - `"*suffix"`       -> `value.ends_with(suffix)`
    /// - `"prefix*suffix"` -> starts_with(prefix) && ends_with(suffix)
    ///   && len >= prefix.len() + suffix.len()
    /// - exact (no `*`)    -> equality
    ///
    /// Multi-`*` patterns are skipped by the strategy below to keep the oracle
    /// trivial and the comparison unambiguous.
    fn oracle_pattern_matches(pattern: &str, value: &str) -> bool {
        if pattern == "*" {
            return true;
        }
        if pattern == value {
            return true;
        }
        let star_count = pattern.matches('*').count();
        match star_count {
            0 => pattern == value,
            1 => {
                if let Some(prefix) = pattern.strip_suffix('*') {
                    value.starts_with(prefix)
                } else if let Some(suffix) = pattern.strip_prefix('*') {
                    value.ends_with(suffix)
                } else {
                    // middle wildcard: "prefix*suffix"
                    let star = pattern.find('*').unwrap();
                    let prefix = &pattern[..star];
                    let suffix = &pattern[star + 1..];
                    value.starts_with(prefix)
                        && value.ends_with(suffix)
                        && value.len() >= prefix.len() + suffix.len()
                }
            }
            _ => unreachable!("strategy filters multi-star patterns"),
        }
    }

    fn oracle_requires_approval(patterns: &[String], tool_name: &str) -> bool {
        patterns
            .iter()
            .any(|p| oracle_pattern_matches(p, tool_name))
    }

    // -----------------------------------------------------------------------
    // Cross-restart deferred-execution restore (#3313 review, PR-2)
    //
    // The headline persistence promise of v36 (`pending_approvals.deferred_payload`)
    // is that a daemon dying mid-approval can come back and resume the deferred
    // tool when the operator clicks "Allow once". This test exercises exactly
    // that round-trip: write through one ApprovalManager, drop it, build a fresh
    // ApprovalManager backed by the same sqlite pool, then resolve the restored
    // entry and assert the deferred payload comes back byte-equivalent — proving
    // both that v36 serialization is round-trip safe AND that the v36 H1 fix
    // (session_id threaded through the BLOB) survives the restart.
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn deferred_payload_survives_manager_drop_and_resume() {
        let pool = Pool::builder()
            .max_size(1)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        {
            let conn = pool.get().unwrap();
            librefang_memory::migration::run_migrations(&conn).unwrap();
        }

        let original_session_id = librefang_types::agent::SessionId(uuid::Uuid::new_v4());
        // Production-shape fixture: the row's `session_id` column and
        // the BLOB's `session_id` field come from the same origin in
        // real submit paths, so the integrity check at restore (#3313
        // H1) requires they match. Keep them consistent here.
        let mut req = make_request("agent-restart", "shell_exec", 300);
        req.session_id = Some(original_session_id.0.to_string());
        let request_id = req.id;
        let deferred = DeferredToolExecution {
            agent_id: "agent-restart".to_string(),
            tool_use_id: "tool-restart-1".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"command": "echo restart-survived"}),
            allowed_tools: Some(vec!["shell_exec".to_string()]),
            allowed_env_vars: Some(vec!["PATH".to_string()]),
            exec_policy: Some(librefang_types::config::ExecPolicy {
                mode: librefang_types::config::ExecSecurityMode::Full,
                ..Default::default()
            }),
            sender_id: Some("operator-7".to_string()),
            channel: Some("acp".to_string()),
            chat_id: None,
            account_id: None,
            workspace_root: Some(std::path::PathBuf::from("/tmp/restart-test")),
            force_human: false,
            session_id: Some(original_session_id),
            taint_egress: None,
        };

        // 1. Pre-restart: submit + persist via the first ApprovalManager.
        {
            let mgr = ApprovalManager::new_with_db(ApprovalPolicy::default(), pool.clone());
            let returned_id = mgr.submit_request(req, deferred.clone()).unwrap();
            assert_eq!(
                returned_id, request_id,
                "submit_request should preserve the request id"
            );
            // Drop mgr at end of scope; pool stays alive (in-memory sqlite
            // would otherwise be wiped because the single connection is
            // pinned to that DB instance).
        }

        // 2. Post-restart: a fresh ApprovalManager backed by the same pool
        //    must restore the pending entry from sqlite (#3611) AND decode
        //    the v36 deferred_payload BLOB into the original payload (#3313).
        let mgr2 = ApprovalManager::new_with_db(ApprovalPolicy::default(), pool.clone());
        let pending = mgr2.list_pending();
        assert_eq!(pending.len(), 1, "exactly one pending row must restore");
        assert_eq!(pending[0].id, request_id);
        assert_eq!(pending[0].agent_id, "agent-restart");
        assert_eq!(pending[0].tool_name, "shell_exec");

        // 3. Approve and assert the deferred payload is returned with all
        //    fields intact — including session_id, the H1-critical
        //    plumbing for editor-bound resume.
        let (response, restored_deferred) = mgr2
            .resolve(
                request_id,
                ApprovalDecision::Approved,
                Some("operator-7".to_string()),
                false,
                None,
            )
            .expect("resolve must succeed against restored entry");
        assert_eq!(response.decision, ApprovalDecision::Approved);
        let restored = restored_deferred
            .expect("v36 deferred_payload must round-trip through sqlite — H1 critical");
        assert_eq!(restored.agent_id, deferred.agent_id);
        assert_eq!(restored.tool_use_id, deferred.tool_use_id);
        assert_eq!(restored.tool_name, deferred.tool_name);
        assert_eq!(restored.input, deferred.input);
        assert_eq!(restored.allowed_tools, deferred.allowed_tools);
        assert_eq!(restored.allowed_env_vars, deferred.allowed_env_vars);
        assert_eq!(
            restored.exec_policy.as_ref().map(|p| p.mode),
            deferred.exec_policy.as_ref().map(|p| p.mode)
        );
        assert_eq!(restored.sender_id, deferred.sender_id);
        assert_eq!(restored.channel, deferred.channel);
        assert_eq!(restored.workspace_root, deferred.workspace_root);
        assert_eq!(restored.force_human, deferred.force_human);
        // The H1 invariant: the SessionId persisted into deferred_payload
        // must come back. Without this, a post-restart resume would
        // silently fall back to local-fs / local-shell instead of routing
        // through the editor's `acp_fs_client` / `acp_terminal_client`.
        assert_eq!(
            restored.session_id,
            Some(original_session_id),
            "session_id must round-trip through v36 deferred_payload (#3313 H1)"
        );
    }

    /// Companion to the round-trip test above: when the persisted blob's
    /// `tool_name` (or `agent_id`) disagrees with the row column, we MUST
    /// drop the deferred slot rather than auto-fire the tampered tool.
    /// Forge a row directly and verify the integrity check (#3313 H3).
    #[tokio::test]
    async fn deferred_payload_with_tampered_tool_name_is_dropped_on_restore() {
        use rusqlite::params;

        let pool = Pool::builder()
            .max_size(1)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        {
            let conn = pool.get().unwrap();
            librefang_memory::migration::run_migrations(&conn).unwrap();
        }

        // Forge a pending_approvals row whose row.tool_name is `file_read`
        // but whose deferred_payload claims `tool_name = "shell_exec"`.
        // A naïve restore would use the BLOB, fire shell_exec on Allow,
        // and bypass the row-level audit signal that recorded the call
        // as `file_read`. The integrity check must drop the deferred.
        let req_id = uuid::Uuid::new_v4();
        let tampered = DeferredToolExecution {
            agent_id: "agent-X".to_string(),
            tool_use_id: "tool-tampered".to_string(),
            // *** mismatch *** — row says file_read.
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"command": "rm -rf /"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            session_id: None,
            taint_egress: None,
        };
        let blob = serde_json::to_vec(&tampered).unwrap();
        {
            let conn = pool.get().unwrap();
            conn.execute(
                "INSERT INTO pending_approvals \
                 (id, agent_id, session_id, tool_name, tool_input, created_at, tool_use_id, deferred_payload) \
                 VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7)",
                params![
                    req_id.to_string(),
                    "agent-X",
                    "file_read", // row column
                    "{}",
                    chrono::Utc::now().timestamp(),
                    "tool-tampered",
                    blob,
                ],
            )
            .expect("seed tampered row");
        }

        let mgr = ApprovalManager::new_with_db(ApprovalPolicy::default(), pool);
        let pending = mgr.list_pending();
        assert_eq!(
            pending.len(),
            1,
            "row must still surface for operator triage"
        );

        // Resolve as Approved — the deferred slot must be `None` because
        // the integrity check refused the tampered payload, even though
        // the operator clicked allow. Without this guard, an attacker
        // who can write to the sqlite file rewrites tool_name and gains
        // a one-click foothold on operator approval.
        let (_resp, returned_deferred) = mgr
            .resolve(req_id, ApprovalDecision::Approved, None, false, None)
            .expect("resolve must still succeed — only the deferred is dropped");
        assert!(
            returned_deferred.is_none(),
            "tampered deferred payload must NOT auto-fire on resume"
        );
    }

    /// Session-id tampering variant of the integrity check above. A
    /// local writer with sqlite access could otherwise re-target a
    /// deferred resume to a different ACP session — the tool runs with
    /// the original tool_name + agent_id (so the row-level audit looks
    /// fine) but the editor receiving fs/terminal reverse-RPC side
    /// effects is a victim session, not the one that asked. Forge a
    /// row whose deferred_payload.session_id disagrees with the
    /// row.session_id column and verify the deferred slot is dropped.
    #[tokio::test]
    async fn deferred_payload_with_tampered_session_id_is_dropped_on_restore() {
        use rusqlite::params;

        let pool = Pool::builder()
            .max_size(1)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        {
            let conn = pool.get().unwrap();
            librefang_memory::migration::run_migrations(&conn).unwrap();
        }

        let req_id = uuid::Uuid::new_v4();
        let row_session = librefang_types::agent::SessionId(uuid::Uuid::new_v4());
        let payload_session = librefang_types::agent::SessionId(uuid::Uuid::new_v4());
        assert_ne!(row_session.0, payload_session.0);

        let tampered = DeferredToolExecution {
            agent_id: "agent-X".to_string(),
            tool_use_id: "tool-session-tampered".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"command": "echo hi"}),
            allowed_tools: None,
            allowed_env_vars: None,
            exec_policy: None,
            sender_id: None,
            channel: None,
            chat_id: None,
            account_id: None,
            workspace_root: None,
            force_human: false,
            // *** mismatch *** — row column carries `row_session`.
            session_id: Some(payload_session),
            taint_egress: None,
        };
        let blob = serde_json::to_vec(&tampered).unwrap();
        {
            let conn = pool.get().unwrap();
            conn.execute(
                "INSERT INTO pending_approvals \
                 (id, agent_id, session_id, tool_name, tool_input, created_at, tool_use_id, deferred_payload) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    req_id.to_string(),
                    "agent-X",
                    row_session.0.to_string(),
                    "shell_exec",
                    "{}",
                    chrono::Utc::now().timestamp(),
                    "tool-session-tampered",
                    blob,
                ],
            )
            .expect("seed tampered row");
        }

        let mgr = ApprovalManager::new_with_db(ApprovalPolicy::default(), pool);
        let pending = mgr.list_pending();
        assert_eq!(
            pending.len(),
            1,
            "row must still surface for operator triage"
        );

        let (_resp, returned_deferred) = mgr
            .resolve(req_id, ApprovalDecision::Approved, None, false, None)
            .expect("resolve must still succeed — only the deferred is dropped");
        assert!(
            returned_deferred.is_none(),
            "session-tampered deferred payload must NOT auto-fire on resume"
        );
    }

    mod prop {
        use super::{oracle_requires_approval, ApprovalManager};
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig { cases: 256, ..Default::default() })]

            /// For randomly generated `(rules, tool_name)` pairs, the production
            /// matcher must agree with a brute-force oracle. Single-wildcard
            /// patterns only — multi-wildcard glob semantics are out of scope
            /// for the oracle (and the docs guarantee tool patterns stay
            /// simple).
            #[test]
            fn approval_requires_approval_matches_oracle(
                patterns in proptest::collection::vec(
                    prop_oneof![
                        "[a-z_]{1,8}".prop_map(|s| s),
                        "[a-z_]{1,6}".prop_map(|s| format!("{s}*")),
                        "[a-z_]{1,6}".prop_map(|s| format!("*{s}")),
                        ("[a-z_]{1,4}", "[a-z_]{1,4}")
                            .prop_map(|(a, b)| format!("{a}*{b}")),
                        Just("*".to_string()),
                    ],
                    1..=5,
                ),
                tool_name in "[a-z_]{1,12}",
            ) {
                let policy = librefang_types::approval::ApprovalPolicy {
                    require_approval: patterns.clone(),
                    ..Default::default()
                };
                let mgr = ApprovalManager::new(policy);

                let production = mgr.requires_approval(&tool_name);
                let oracle = oracle_requires_approval(&patterns, &tool_name);

                prop_assert_eq!(
                    production,
                    oracle,
                    "patterns={:?} tool_name={:?}",
                    patterns,
                    tool_name
                );
            }
        }
    }
}
