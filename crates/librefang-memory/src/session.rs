//! Session management — load/save conversation history.

use crate::agent_tables::{execute_agent_deletes, AgentTableGroup};
use crate::substrate::{
    truncate_summary_mirror, COMPACTION_SUMMARY_KEY_PREFIX, MAX_SUMMARY_MIRROR_BYTES,
};
use chrono::Utc;
use librefang_types::agent::{AgentId, SessionId};
use librefang_types::error::{LibreFangError, LibreFangResult};
use librefang_types::message::{ContentBlock, Message, MessageContent, Role};
use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;

/// Page query behind `list_sessions_paginated` (`GET /api/sessions`, polled by the dashboard).
///
/// The usage totals are correlated subqueries, so they run only for the rows on the page and each one seeks `idx_usage_session`.
/// A `LEFT JOIN` against a `GROUP BY session_id` aggregate had to materialize the aggregate over all of `usage_events` on every request, and with no `created_at` index the sort was a full scan of `sessions` too.
/// `idx_sessions_created` (v64) now supplies the order, so `LIMIT` stops after one page.
const LIST_SESSIONS_PAGE_SQL: &str =
    "SELECT s.id, s.agent_id, s.messages, s.context_window_tokens, s.created_at, s.label,
            s.message_count,
            (SELECT COALESCE(SUM(u.cost_usd), 0.0) FROM usage_events u
              WHERE u.session_id = s.id) AS total_cost_usd,
            (SELECT COALESCE(SUM(u.input_tokens + u.output_tokens), 0) FROM usage_events u
              WHERE u.session_id = s.id) AS total_tokens
     FROM sessions s
     ORDER BY s.created_at DESC LIMIT ?1 OFFSET ?2";

/// Per-agent session counts over the 24h window for `agents_stats_24h_bulk`.
const AGENTS_SESSIONS_24H_SQL: &str = "SELECT agent_id, COUNT(*)
     FROM sessions WHERE created_at >= ?1
     GROUP BY +agent_id";

/// Per-agent cost over the 24h window for `agents_stats_24h_bulk`.
const AGENTS_COST_24H_SQL: &str = "SELECT agent_id, COALESCE(SUM(cost_usd), 0.0)
     FROM usage_events WHERE timestamp >= ?1
     GROUP BY +agent_id";

/// Derive a short display label for a session from its first user message.
///
/// Used as a fallback when a session has no explicit `label` set (the common
/// case — labels are only set when a user/agent explicitly names a session).
/// Returns `None` if the session has no user message yet, so callers can
/// keep the field nullable for fully empty sessions.
///
/// Public because `GET /api/sessions/{id}` has to resolve the label the same way `list_sessions_paginated` does (#6611); the detail route returned the bare column and so reported `null` for a session the list showed a snippet for.
/// `list_agent_sessions` deliberately does *not* apply this fallback — it skips the message blob entirely to keep the chat picker O(N), and its doc comment records that trade-off.
pub fn derive_session_label(messages: &[Message]) -> Option<String> {
    const MAX_LEN: usize = 60;
    let first_user = messages.iter().find(|m| m.role == Role::User)?;
    let text = match &first_user.content {
        MessageContent::Text(t) => t.clone(),
        MessageContent::Blocks(blocks) => {
            let mut buf = String::new();
            for block in blocks {
                if let ContentBlock::Text { text, .. } = block {
                    if !buf.is_empty() {
                        buf.push(' ');
                    }
                    buf.push_str(text);
                    if buf.len() >= MAX_LEN {
                        break;
                    }
                }
            }
            buf
        }
    };
    let normalized: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return None;
    }
    let truncated = if normalized.chars().count() > MAX_LEN {
        let mut t: String = normalized.chars().take(MAX_LEN).collect();
        t.push('…');
        t
    } else {
        normalized
    };
    Some(truncated)
}

/// Wall-clock span between the first and last message that carries a timestamp.
///
/// `None` when fewer than two stamped messages exist — an empty session, a single-turn session, or a session written before `Message::timestamp` was populated.
/// Messages without a timestamp are skipped rather than treated as "now", so a pre-timestamp session does not report a span anchored to the moment it was read.
///
/// Shared by the session list query and the single-session detail lookup so the two views cannot drift (#6611): the detail endpoint previously omitted the field entirely, and re-deriving it there would have re-created the same class of divergence one refactor later.
pub fn session_duration_ms(messages: &[Message]) -> Option<i64> {
    let mut stamps = messages.iter().filter_map(|m| m.timestamp);
    let first = stamps.next();
    // `next_back()` on the same iterator rather than `last()`: the adapter is a `DoubleEndedIterator` (`Vec::iter` + `filter_map`), so walking from the tail finds the latest stamped message without scanning the remainder.
    // `clippy::double_ended_iterator_last` enforces this.
    let last = stamps.next_back().or(first);
    match (first, last) {
        (Some(a), Some(b)) if b > a => Some((b - a).num_milliseconds()),
        _ => None,
    }
}

/// Per-session cost and token totals aggregated from `usage_events`.
///
/// Both fields are the `COALESCE`d sums, so a session with no metered events reports `0.0` / `0` rather than null — callers distinguish "ran but cost nothing" from "no metering data" via the message count, matching what the list query's `LEFT JOIN` has always produced.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SessionUsageTotals {
    /// Sum of `usage_events.cost_usd` for the session.
    pub cost_usd: f64,
    /// Sum of `usage_events.input_tokens + output_tokens` for the session.
    pub total_tokens: i64,
}

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use tracing::warn;

/// Result from a full-text session search.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SessionSearchResult {
    /// The session that matched.
    pub session_id: String,
    /// The owning agent ID.
    pub agent_id: String,
    /// A text snippet showing the matching context.
    pub snippet: String,
    /// FTS5 rank score (lower is better match).
    pub rank: f64,
}

/// A conversation session with message history.
#[derive(Debug, Clone)]
pub struct Session {
    /// Session ID.
    pub id: SessionId,
    /// Owning agent ID.
    pub agent_id: AgentId,
    /// Conversation messages.
    pub messages: Vec<Message>,
    /// Estimated token count for the context window.
    pub context_window_tokens: u64,
    /// Optional human-readable session label.
    pub label: Option<String>,
    /// The session this one was spawned from, when it was (#7752).
    ///
    /// A sub-agent run hangs off the session that asked for it: the parent can
    /// enumerate what it delegated, and deleting the parent takes its children
    /// with it, so a disposable run can leave an audit trail without leaving
    /// an orphan. `None` for every ordinary session, which is almost all of
    /// them.
    pub parent_session_id: Option<SessionId>,
    /// Per-session model override (issue #4898).
    ///
    /// When `Some`, `run_agent_loop` / `run_agent_loop_streaming` shadow
    /// the agent manifest at entry and apply this override before any
    /// LLM dispatch, so all 20+ `manifest.model.{model,provider}` read
    /// sites in the loop transparently see the resolved effective model.
    ///
    /// Format: `"<provider>/<model>"` (sets both provider and model) or
    /// `"<model>"` (model only — provider stays as agent manifest default).
    /// `None` means "use the agent default" — fully backward compatible.
    pub model_override: Option<String>,
    /// Per-session reasoning-mode override (#8591).
    ///
    /// The open-vocabulary effort token (`"none"`, `"low"`, `"medium"`,
    /// `"high"`, `"xhigh"`, `"max"`, `"minimal"`, or whatever the model's
    /// catalog entry declares) that pins this session's reasoning level.
    /// Applied per turn — after the agent/global default, before the
    /// per-message override — so the resolution order is
    /// frame > session > agent > global > compiled default.
    ///
    /// Stored as a validated `ReasoningMode` string, same shape as
    /// `model_override`: `None` means "inherit the agent/global level", fully
    /// backward compatible with sessions written before the column existed.
    pub reasoning_effort: Option<String>,
    /// Monotonically incremented on every mutation to `messages`.
    /// Used to skip redundant repair passes when the history hasn't changed.
    pub messages_generation: u64,
    /// The `messages_generation` value at the time of the last successful
    /// repair pass. `None` means the session was cold-loaded or freshly
    /// constructed and must be repaired once before skip logic can apply.
    pub last_repaired_generation: Option<u64>,
    /// Conversation identifier (channel-specific chat id / JID) when the
    /// session is scoped to a single contact — the WhatsApp or Telegram
    /// `chat_id` fed into `SessionId::for_sender_scope`. This is the
    /// *conversation* key, not the individual speaker; in group chats it
    /// identifies the group, not a particular member. Differs from
    /// `memories.peer_id`, which stores `sender_user_id` (the speaker)
    /// — a future join across the two columns must account for this.
    /// `None` for canonical / auto-dream / cron / fork / WebUI sessions
    /// that span all peers.
    ///
    /// Migration v16 (#2015) added the underlying `sessions.peer_id`
    /// column plus an `idx_sessions_peer(agent_id, peer_id)` covering
    /// index, but `save_session` did not populate it; every row inserted
    /// since v16 carried `peer_id IS NULL`, leaving the index dead weight
    /// and `SELECT ... WHERE peer_id = ?` returning nothing. Channel-
    /// derived construction sites now populate this from the inbound
    /// `SenderContext.chat_id` so per-peer queries actually work.
    pub peer_id: Option<String>,
}

/// The scalar columns of a session row, without its message history.
///
/// Ownership checks and pre-lock reads only need these, and reading them through [`SessionStore::session_meta`] skips fetching and msgpack-decoding the `messages` blob, which can be several MB for a long session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMeta {
    /// Owning agent ID.
    pub agent_id: AgentId,
    /// Per-session model override (issue #4898).
    pub model_override: Option<String>,
    /// Per-session reasoning-effort override (#8591); `None` inherits.
    pub reasoning_effort: Option<String>,
    /// Estimated token count for the context window.
    pub context_window_tokens: u64,
    /// Conversation identifier for contact-scoped sessions; see [`Session::peer_id`].
    pub peer_id: Option<String>,
}

impl Session {
    /// Append a message and bump the generation counter.
    pub fn push_message(&mut self, msg: Message) {
        self.messages.push(msg);
        self.messages_generation = self.messages_generation.wrapping_add(1);
    }

    /// Replace the entire message list and bump the generation counter.
    pub fn set_messages(&mut self, msgs: Vec<Message>) {
        self.messages = msgs;
        self.messages_generation = self.messages_generation.wrapping_add(1);
    }

    /// Extend messages with multiple entries and bump the generation counter.
    pub fn extend_messages(&mut self, msgs: impl IntoIterator<Item = Message>) {
        let before = self.messages.len();
        self.messages.extend(msgs);
        if self.messages.len() != before {
            self.messages_generation = self.messages_generation.wrapping_add(1);
        }
    }

    /// Mark messages as mutated when code must use Vec APIs directly.
    pub fn mark_messages_mutated(&mut self) {
        // `u64` wraparound would require 2^64 message-history mutations in one
        // process; that is operationally unreachable, so wrapping keeps the hot
        // path infallible without affecting the repair-skip invariant in practice.
        self.messages_generation = self.messages_generation.wrapping_add(1);
    }
}

/// Portable session export for hibernation / session state transfer.
///
/// 24-hour rolling stats for a single agent. Returned by
/// `SessionStore::agent_stats_24h` and surfaced via `GET /api/agents/{id}/stats`
/// so the dashboard can render KPI tiles without scanning the global
/// session list.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentStats24h {
    /// Sessions whose `created_at` falls within the last 24 hours.
    pub sessions_24h: u64,
    /// Sum of `usage_events.cost_usd` for the agent in the last 24 hours.
    pub cost_24h: f64,
    /// Nearest-rank P95 of `usage_events.latency_ms` over 24h. `0` when
    /// there are no samples.
    pub p95_latency_ms: u64,
    /// Sessions whose `updated_at` is within the last 5 minutes — a
    /// liveness heuristic since the schema has no explicit flag.
    pub active_now: u64,
    /// Number of latency samples backing `p95_latency_ms`.
    pub samples: u64,
    /// Same fields aggregated over the prior 24-hour window (24-48h ago)
    /// so the dashboard can render trend deltas without a second round trip.
    pub prev: AgentStatsPrev,
}

/// Prior-period rollup mirroring [`AgentStats24h`]'s window-scoped fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentStatsPrev {
    pub sessions_24h: u64,
    pub cost_24h: f64,
    pub p95_latency_ms: u64,
}

/// Contains everything needed to reconstruct a session on another instance
/// or after a context window hibernation cycle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionExport {
    /// Schema version for forward compatibility.
    pub version: u32,
    /// Human-readable agent name at export time.
    pub agent_name: String,
    /// Agent ID that owned the session.
    pub agent_id: String,
    /// Original session ID.
    pub session_id: String,
    /// Full conversation messages.
    pub messages: Vec<Message>,
    /// Estimated token count at export time.
    pub context_window_tokens: u64,
    /// Optional human-readable session label.
    pub label: Option<String>,
    /// ISO-8601 timestamp when the export was created.
    pub exported_at: String,
    /// Extensible metadata (model name, provider, custom tags, etc.).
    #[serde(default)]
    pub metadata: HashMap<String, serde_json::Value>,
}

/// Session store backed by SQLite.
#[derive(Clone)]
pub struct SessionStore {
    pool: Pool<SqliteConnectionManager>,
    /// Where the blobs of deleted sessions' artifacts are reclaimed; `None` until the boot path attaches the store.
    artifacts: Option<crate::artifact_store::ArtifactStore>,
}

/// Parse the stored `parent_session_id` back into a `SessionId`.
///
/// `None` for every ordinary session and for rows written before the column existed (v56 adds it NULL).
///
/// A malformed stored value degrades to `None` with a `warn!`, the same
/// contract `model_override` and `peer_id` use two columns over — it does
/// NOT return `Err` (#7991 review: it used to, but the column has no FK and
/// no CHECK, and every kernel call site of `get_session` collapses any `Err`
/// into "session does not exist" via a `_ =>` fallback that then overwrites
/// the whole session's message history with an empty one on the next save.
/// One malformed lineage value was costing an entire conversation).
fn parse_parent_session_id(value: Option<String>) -> Option<SessionId> {
    value.and_then(|s| match uuid::Uuid::parse_str(&s) {
        Ok(u) => Some(SessionId(u)),
        Err(e) => {
            warn!(value = %s, error = %e, "ignoring malformed sessions.parent_session_id");
            None
        }
    })
}

impl SessionStore {
    /// Create a new session store wrapping the given connection.
    pub fn new(pool: Pool<SqliteConnectionManager>) -> Self {
        Self {
            pool,
            artifacts: None,
        }
    }

    pub(crate) fn attach_artifact_store(&mut self, store: crate::artifact_store::ArtifactStore) {
        self.artifacts = Some(store);
    }

    /// Remove the blobs of artifact rows a committed session deletion dropped.
    ///
    /// The caller must have returned its connection to the pool: this takes one of its own.
    fn reclaim_artifact_blobs(&self, hashes: &std::collections::HashSet<String>) {
        if let Some(store) = &self.artifacts {
            store.reclaim_blobs(hashes);
        }
    }

    /// Best-effort reconcile of the FTS index against `sessions`.
    ///
    /// Older releases (#3451) wrote the `sessions` row and the
    /// `sessions_fts` row in two separate statements without a transaction.
    /// A crash in between left the FTS index out of sync — either missing
    /// rows for live sessions or carrying orphaned rows for sessions that
    /// were since deleted. Run this once at substrate boot to repair both
    /// classes of drift.
    ///
    /// Failures here are logged and swallowed: the database remains
    /// usable, full-text search just degrades to whatever the index
    /// currently holds.
    pub fn reconcile_fts_index(&self) {
        let Ok(conn) = self.pool.get() else {
            warn!("session FTS reconcile: failed to acquire pool connection");
            return;
        };

        // 1. Drop FTS rows whose sessions row no longer exists.
        match conn.execute(
            "DELETE FROM sessions_fts \
             WHERE session_id NOT IN (SELECT id FROM sessions)",
            [],
        ) {
            Ok(n) if n > 0 => {
                warn!(removed = n, "reconciled orphan FTS rows from sessions_fts");
            }
            Ok(_) => {}
            Err(e) => warn!(error = %e, "FTS reconcile: orphan cleanup failed"),
        }
        // The rowid map (v64) is dropped with its session by the `sessions_fts_map_ad` trigger; this sweeps any entry that predates the trigger or outlived its session another way.
        if let Err(e) = conn.execute(
            "DELETE FROM sessions_fts_map WHERE session_id NOT IN (SELECT id FROM sessions)",
            [],
        ) {
            warn!(error = %e, "FTS reconcile: rowid map cleanup failed");
        }

        // 2. Build FTS rows for sessions that don't yet have one. We don't
        //    repopulate `content` here — only the next `save_session`
        //    knows the up-to-date message text and will write it
        //    transactionally. Inserting an empty placeholder is enough to
        //    surface the gap to operators inspecting the index, but we
        //    skip that to avoid polluting search; instead we just log.
        let missing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions s \
                 WHERE NOT EXISTS (\
                     SELECT 1 FROM sessions_fts f WHERE f.session_id = s.id\
                 )",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if missing > 0 {
            warn!(
                missing,
                "sessions_fts is missing rows for live sessions; \
                 they will be reindexed on next save_session"
            );
        }
    }

    /// Read a session's scalar columns without loading its message history.
    ///
    /// Use this for ownership checks and other reads that do not need `messages`; `get_session` decodes the whole history blob.
    pub fn session_meta(&self, session_id: SessionId) -> LibreFangResult<Option<SessionMeta>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let result = conn.query_row(
            "SELECT agent_id, model_override, reasoning_effort, context_window_tokens, peer_id FROM sessions WHERE id = ?1",
            rusqlite::params![session_id.0.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1).unwrap_or(None),
                    row.get::<_, Option<String>>(2).unwrap_or(None),
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4).unwrap_or(None),
                ))
            },
        );
        match result {
            Ok((agent_str, model_override, reasoning_effort, tokens, peer_id)) => {
                let agent_id = uuid::Uuid::parse_str(&agent_str)
                    .map(AgentId)
                    .map_err(LibreFangError::memory)?;
                Ok(Some(SessionMeta {
                    agent_id,
                    model_override,
                    reasoning_effort,
                    context_window_tokens: tokens as u64,
                    peer_id,
                }))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(LibreFangError::memory(e)),
        }
    }

    /// Load a session from the database.
    pub fn get_session(&self, session_id: SessionId) -> LibreFangResult<Option<Session>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare("SELECT agent_id, messages, context_window_tokens, label, model_override, reasoning_effort, messages_generation, peer_id, parent_session_id FROM sessions WHERE id = ?1")
            .map_err(LibreFangError::memory)?;

        let result = stmt.query_row(rusqlite::params![session_id.0.to_string()], |row| {
            let agent_str: String = row.get(0)?;
            let messages_blob: Vec<u8> = row.get(1)?;
            let tokens: i64 = row.get(2)?;
            let label: Option<String> = row.get(3).unwrap_or(None);
            let model_override: Option<String> = row.get(4).unwrap_or(None);
            let reasoning_effort: Option<String> = row.get(5).unwrap_or(None);
            let messages_generation: i64 = row.get(6).unwrap_or(0);
            let peer_id: Option<String> = row.get(7).unwrap_or(None);
            let parent_str: Option<String> = row.get(8).unwrap_or(None);
            Ok((
                agent_str,
                messages_blob,
                tokens,
                label,
                model_override,
                reasoning_effort,
                messages_generation,
                peer_id,
                parent_str,
            ))
        });

        match result {
            Ok((
                agent_str,
                messages_blob,
                tokens,
                label,
                model_override,
                reasoning_effort,
                messages_generation,
                peer_id,
                parent_str,
            )) => {
                let agent_id = uuid::Uuid::parse_str(&agent_str)
                    .map(AgentId)
                    .map_err(LibreFangError::memory)?;
                let messages: Vec<Message> =
                    rmp_serde::from_slice(&messages_blob).map_err(LibreFangError::serialization)?;
                Ok(Some(Session {
                    id: session_id,
                    agent_id,
                    parent_session_id: parse_parent_session_id(parent_str),
                    messages,
                    context_window_tokens: tokens as u64,
                    label,
                    model_override,
                    reasoning_effort,
                    messages_generation: messages_generation.max(0) as u64,
                    last_repaired_generation: None,
                    peer_id,
                }))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(LibreFangError::memory(e)),
        }
    }

    /// Load a session from the database along with its `created_at` timestamp.
    pub fn get_session_with_created_at(
        &self,
        session_id: SessionId,
    ) -> LibreFangResult<Option<(Session, String)>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare("SELECT agent_id, messages, context_window_tokens, label, created_at, model_override, reasoning_effort, messages_generation, peer_id, parent_session_id FROM sessions WHERE id = ?1")
            .map_err(LibreFangError::memory)?;

        let result = stmt.query_row(rusqlite::params![session_id.0.to_string()], |row| {
            let agent_str: String = row.get(0)?;
            let messages_blob: Vec<u8> = row.get(1)?;
            let tokens: i64 = row.get(2)?;
            let label: Option<String> = row.get(3).unwrap_or(None);
            let created_at: String = row.get(4)?;
            let model_override: Option<String> = row.get(5).unwrap_or(None);
            let reasoning_effort: Option<String> = row.get(6).unwrap_or(None);
            let messages_generation: i64 = row.get(7).unwrap_or(0);
            let peer_id: Option<String> = row.get(8).unwrap_or(None);
            let parent_str: Option<String> = row.get(9).unwrap_or(None);
            Ok((
                agent_str,
                messages_blob,
                tokens,
                label,
                created_at,
                model_override,
                reasoning_effort,
                messages_generation,
                peer_id,
                parent_str,
            ))
        });

        match result {
            Ok((
                agent_str,
                messages_blob,
                tokens,
                label,
                created_at,
                model_override,
                reasoning_effort,
                messages_generation,
                peer_id,
                parent_str,
            )) => {
                let agent_id = uuid::Uuid::parse_str(&agent_str)
                    .map(AgentId)
                    .map_err(LibreFangError::memory)?;
                let messages: Vec<Message> =
                    rmp_serde::from_slice(&messages_blob).map_err(LibreFangError::serialization)?;
                Ok(Some((
                    Session {
                        id: session_id,
                        agent_id,
                        parent_session_id: parse_parent_session_id(parent_str),
                        messages,
                        context_window_tokens: tokens as u64,
                        label,
                        model_override,
                        reasoning_effort,
                        messages_generation: messages_generation.max(0) as u64,
                        last_repaired_generation: None,
                        peer_id,
                    },
                    created_at,
                )))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(LibreFangError::memory(e)),
        }
    }

    /// List the sessions this one spawned (#7752).
    ///
    /// Reads back `parent_session_id` through `idx_sessions_parent`, so a
    /// parent can enumerate what it delegated: the child's id, messages, and
    /// label. Empty for every ordinary session — the column is NULL there.
    /// Ordered by `created_at` so the delegation order is stable for callers.
    pub fn children_of(&self, session_id: SessionId) -> LibreFangResult<Vec<Session>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, agent_id, messages, context_window_tokens, label, model_override, reasoning_effort, messages_generation, peer_id \
                 FROM sessions WHERE parent_session_id = ?1 ORDER BY created_at ASC",
            )
            .map_err(LibreFangError::memory)?;

        let rows = stmt
            .query_map(rusqlite::params![session_id.0.to_string()], |row| {
                let id_str: String = row.get(0)?;
                let agent_str: String = row.get(1)?;
                let messages_blob: Vec<u8> = row.get(2)?;
                let tokens: i64 = row.get(3)?;
                let label: Option<String> = row.get(4).unwrap_or(None);
                let model_override: Option<String> = row.get(5).unwrap_or(None);
                let reasoning_effort: Option<String> = row.get(6).unwrap_or(None);
                let messages_generation: i64 = row.get(7).unwrap_or(0);
                let peer_id: Option<String> = row.get(8).unwrap_or(None);
                Ok((
                    id_str,
                    agent_str,
                    messages_blob,
                    tokens,
                    label,
                    model_override,
                    reasoning_effort,
                    messages_generation,
                    peer_id,
                ))
            })
            .map_err(LibreFangError::memory)?;

        let mut children = Vec::new();
        for row in rows {
            let (
                id_str,
                agent_str,
                messages_blob,
                tokens,
                label,
                model_override,
                reasoning_effort,
                messages_generation,
                peer_id,
            ) = row.map_err(LibreFangError::memory)?;
            let child_id = uuid::Uuid::parse_str(&id_str)
                .map(SessionId)
                .map_err(LibreFangError::memory)?;
            let agent_id = uuid::Uuid::parse_str(&agent_str)
                .map(AgentId)
                .map_err(LibreFangError::memory)?;
            let messages: Vec<Message> =
                rmp_serde::from_slice(&messages_blob).map_err(LibreFangError::serialization)?;
            children.push(Session {
                id: child_id,
                agent_id,
                // The WHERE clause guarantees the parent: every matched row
                // has parent_session_id = the queried id, and `SessionId`
                // is `Copy`, so re-stamping it here is exact rather than
                // re-selecting the column.
                parent_session_id: Some(session_id),
                messages,
                context_window_tokens: tokens as u64,
                label,
                model_override,
                reasoning_effort,
                messages_generation: messages_generation.max(0) as u64,
                last_repaired_generation: None,
                peer_id,
            });
        }
        Ok(children)
    }

    /// Hard ceiling on messages persisted per session, applied as a final
    /// defense-in-depth guard before the blob is written to SQLite.
    ///
    /// This cap exists to bound worst-case DB blob size and cold-reload RAM
    /// (introduced in #2929 to keep the 256 MB fly.io deployment from OOMing
    /// when a long-running session is loaded back in). It is intentionally
    /// set well above the runtime trim hard ceiling so it is normally inert.
    ///
    /// The runtime trim cap (`agent_loop::history::DEFAULT_MAX_HISTORY_MESSAGES`,
    /// configurable per-agent via `AgentManifest.max_history_messages` and
    /// globally via `KernelConfig.max_history_messages`, then clamped to the
    /// `agent_loop::history::MAX_HISTORY_MESSAGES` ceiling) is what actually
    /// shapes persisted history under normal operation. Pre-#5121 this
    /// persistence cap was 200, low enough that a deliberately configured
    /// `max_history_messages > 200` would silently lose context across daemon
    /// restarts. 2000 stays well above the runtime ceiling while still bounding
    /// the worst case at ~2 MB per blob assuming a ~1 KB average message.
    ///
    /// When truncation does fire, `save_session` emits a `warn!` log with
    /// `agent_id`, `session_id`, `requested_count`, and `cap` so operators
    /// are not blind to silent context loss.
    ///
    /// The value is sourced from
    /// [`librefang_types::config::MAX_PERSISTED_SESSION_MESSAGES`] (#5138)
    /// so the substrate enforcement and the config-load warning for
    /// `cron_session_max_messages` cannot drift apart.
    const MAX_PERSISTED_MESSAGES: usize = librefang_types::config::MAX_PERSISTED_SESSION_MESSAGES;

    /// Save a session to the database and update the FTS5 index.
    ///
    /// All three writes (INSERT session, DELETE FTS, INSERT FTS) are wrapped in
    /// a single transaction so a crash between them cannot leave the session row
    /// and the FTS index inconsistent.
    pub fn save_session(&self, session: &Session) -> LibreFangResult<()> {
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        // Trim the tail of the message history before serialising so the
        // stored blob never exceeds MAX_PERSISTED_MESSAGES.  We keep the
        // *most recent* messages (slice from the end) so context is preserved.
        // The cap is set well above the runtime in-memory clamp, so in
        // practice this branch only fires for misconfigured agents or
        // long-running cron sessions; when it does fire, emit a `warn!`
        // so the silent context loss surfaces in logs (#5121).
        let requested_count = session.messages.len();
        let messages_to_persist: &[Message] = if requested_count > Self::MAX_PERSISTED_MESSAGES {
            warn!(
                agent_id = %session.agent_id.0,
                session_id = %session.id.0,
                requested_count,
                cap = Self::MAX_PERSISTED_MESSAGES,
                "session history exceeds persistence cap; truncating to most-recent window"
            );
            &session.messages[requested_count - Self::MAX_PERSISTED_MESSAGES..]
        } else {
            &session.messages
        };
        let messages_blob =
            rmp_serde::to_vec_named(messages_to_persist).map_err(LibreFangError::serialization)?;
        let now = Utc::now().to_rfc3339();

        // Extract FTS content before acquiring the transaction so we don't hold
        // the lock longer than necessary for CPU-bound work.
        let content = Self::extract_text_content(messages_to_persist);
        let session_id_str = session.id.0.to_string();
        let agent_id_str = session.agent_id.0.to_string();

        // Wrap session upsert + FTS update in a single transaction so a crash between the statements cannot leave session and FTS data inconsistent.
        // BEGIN IMMEDIATE because the first statement is the `session_existed` read: a deferred transaction would start as a reader and, if another connection committed before the upsert, fail the upgrade with SQLITE_BUSY_SNAPSHOT, which the busy timeout does not retry.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;

        // `message_count` is denormalised here so `list_sessions()` can
        // render the count column without deserialising the messages blob
        // for every row (#3607). It mirrors the *persisted* slice length
        // (post-trim), which matches the count `list_sessions` previously
        // derived by decoding the blob.
        let message_count = messages_to_persist.len() as i64;

        // Whether this save creates the session. A brand-new session has no FTS row to replace, so the delete below can skip its full-index fallback scan when there is no rowid mapping (v64); every delete path removes a session's FTS row with it and `reconcile_fts_index` sweeps older orphans at boot.
        let session_existed = {
            use rusqlite::OptionalExtension;
            tx.query_row(
                "SELECT 1 FROM sessions WHERE id = ?1",
                rusqlite::params![session_id_str],
                |_| Ok(()),
            )
            .optional()
            .map_err(LibreFangError::memory)?
            .is_some()
        };

        // Persist `messages_generation` (#5138) so the repair-skip
        // optimisation in the runtime survives a reload. Without the
        // column, every cold load reset the counter to 0 and forced a
        // full repair pass on the first post-load save even when the
        // stored blob was already repaired.
        // `peer_id` was added to the schema by migration v16 for per-user
        // isolation queries, but was never written by `save_session`. Channel-
        // derived sessions now populate it from `SenderContext.chat_id` at
        // construction time, so the `idx_sessions_peer(agent_id, peer_id)`
        // index actually carries something.
        // `parent_session_id` is written on insert but deliberately NOT
        // in the DO UPDATE clause: a session's parentage is decided when
        // it is created and never changes.
        tx.execute(
            "INSERT INTO sessions (id, agent_id, messages, context_window_tokens, label, message_count, messages_generation, peer_id, parent_session_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)
             ON CONFLICT(id) DO UPDATE SET messages = ?3, context_window_tokens = ?4, label = ?5, message_count = ?6, messages_generation = ?7, peer_id = ?8, updated_at = ?10",
            rusqlite::params![
                session_id_str,
                session.agent_id.0.to_string(),
                messages_blob,
                session.context_window_tokens as i64,
                session.label.as_deref(),
                message_count,
                session.messages_generation as i64,
                session.peer_id.as_deref(),
                session.parent_session_id.as_ref().map(|p| p.0.to_string()),
                now,
            ],
        )
        .map_err(LibreFangError::memory)?;

        // Delete the existing FTS row and insert the fresh content. Failures
        // here MUST abort the transaction — previously they were logged and
        // swallowed, which committed the new sessions row while leaving the
        // FTS index pointing at stale or missing content (#3451). On rollback
        // the on-disk session is unchanged, so a subsequent save retries the
        // whole pair atomically.
        delete_session_fts_row(&tx, &session_id_str, session_existed)
            .map_err(|e| LibreFangError::memory_msg(format!("FTS delete failed: {e}")))?;

        // Always insert a FTS row, even when content is empty. The v33 migration
        // backfills a placeholder row for every session so it remains visible to
        // the index; skipping the INSERT here for empty-content sessions would
        // silently remove that placeholder and break the "at least visible" invariant.
        tx.execute(
            "INSERT INTO sessions_fts (session_id, agent_id, content) VALUES (?1, ?2, ?3)",
            rusqlite::params![session_id_str, agent_id_str, content],
        )
        .map_err(|e| LibreFangError::memory_msg(format!("FTS insert failed: {e}")))?;
        // Record where the row landed so the next save can address it by rowid (v64).
        tx.execute(
            "INSERT OR REPLACE INTO sessions_fts_map (session_id, fts_rowid) VALUES (?1, ?2)",
            rusqlite::params![session_id_str, tx.last_insert_rowid()],
        )
        .map_err(|e| LibreFangError::memory_msg(format!("FTS map update failed: {e}")))?;

        tx.commit().map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// Extract concatenated text content from a list of messages.
    ///
    /// Streams each message's text into a single pre-sized `String` instead of
    /// allocating an intermediate `Vec<String>` followed by `.join("\n")` on
    /// every save (this runs in the FTS save hot path — see `save_session`).
    /// The output is byte-identical to the previous
    /// `iter().map(text_content).filter(non-empty).collect::<Vec<_>>().join("\n")`
    /// implementation; the regression test
    /// `extract_text_content_matches_legacy_join_shape` pins that contract.
    fn extract_text_content(messages: &[Message]) -> String {
        // Capacity estimate: sum of every message's text length, plus one
        // separator byte per message (an upper bound — empties will be
        // skipped, and the final separator is never written, so we may
        // over-allocate by a handful of bytes in exchange for never
        // re-growing in the common case).
        let estimated: usize = messages.iter().map(|m| m.content.text_length() + 1).sum();
        let mut out = String::with_capacity(estimated);
        let mut first = true;
        for m in messages {
            let text = m.content.text_content();
            if text.is_empty() {
                continue;
            }
            if !first {
                out.push('\n');
            }
            out.push_str(&text);
            first = false;
        }
        out
    }

    /// Delete a session from the database and its FTS5 index entry.
    ///
    /// Both DELETEs share one transaction (#3548). Pre-fix the FTS DELETE
    /// ran outside any transaction with a `let _ =`-style warn-and-swallow,
    /// so a failure on the FTS side left the `sessions` row gone but its
    /// content still searchable through `snippet(sessions_fts, ...)` —
    /// `search_sessions` does not JOIN `sessions`. That is a privacy
    /// regression, not a recoverable hygiene issue, so we now propagate
    /// the FTS error and roll the parent DELETE back. A subsequent retry
    /// re-attempts the whole pair atomically.
    ///
    /// The delete also cascades to children (#7752): every session whose
    /// `parent_session_id` chain leads back to this one is removed, FTS
    /// rows included, so a disposable run leaves an audit trail without
    /// leaving an orphan. The cascade is application-side — v56 adds the
    /// column via `ALTER TABLE`, which SQLite cannot back with a foreign
    /// key — and the recursion uses `UNION` so a parentage cycle written
    /// by a foreign tool terminates instead of looping forever.
    ///
    /// Returns every session id actually removed (the requested id plus any
    /// cascaded descendants), so a caller with per-session side-state to
    /// reclaim — `file_read_tracker`, currently — can do it for the whole
    /// set rather than just the one id it asked for (#7991 review).
    ///
    /// This is the cascading "dashboard delete" primitive; callers that must
    /// touch exactly one row (`reset_session`) want [`Self::delete_session_only`].
    pub fn delete_session(&self, session_id: SessionId) -> LibreFangResult<Vec<SessionId>> {
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        let id_str = session_id.0.to_string();
        // BEGIN IMMEDIATE because the first statement is the `doomed` read: a deferred transaction starts as a reader and fails the upgrade at the first delete with SQLITE_BUSY whenever another connection holds the write lock, and the busy timeout does not retry that upgrade.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;
        // The seed is `?1` unconditionally, NOT `SELECT id FROM sessions
        // WHERE id = ?1`: a session whose `sessions` row is already gone (a
        // known, reconciled state — see `reconcile_fts_index`) must still be
        // in `doomed`, or a leftover FTS row for it never gets swept and
        // stays searchable via `search_sessions`, which does not JOIN
        // `sessions` — the #3548 privacy regression, recurring (#7991
        // review). `UNION` (not `UNION ALL`) so a parentage cycle written by
        // a foreign tool terminates instead of recursing forever.
        const DOOMED_CTE: &str = "WITH RECURSIVE doomed(id) AS (
                SELECT ?1 AS id
                UNION
                SELECT s.id FROM sessions s JOIN doomed d ON s.parent_session_id = d.id
            )";
        // Resolve the full doomed set BEFORE deleting anything, while the
        // subtree is still there to walk, so it can be returned to the
        // caller once the deletes below have committed.
        let removed: Vec<(SessionId, String)> = {
            let mut stmt = tx
                .prepare(&format!(
                    "{DOOMED_CTE} SELECT d.id, s.agent_id FROM doomed d \
                     JOIN sessions s ON s.id = d.id"
                ))
                .map_err(LibreFangError::memory)?;
            let rows = stmt
                .query_map(rusqlite::params![id_str], |row| {
                    let id_str: String = row.get(0)?;
                    let agent_id: String = row.get(1)?;
                    Ok((id_str, agent_id))
                })
                .map_err(LibreFangError::memory)?;
            rows.flatten()
                .filter_map(|(id, agent_id)| {
                    uuid::Uuid::parse_str(&id)
                        .ok()
                        .map(|uuid| (SessionId(uuid), agent_id))
                })
                .collect()
        };
        // The FTS delete runs first so a failure rolls the whole cascade
        // back rather than leaving `sessions` gone with `sessions_fts` still
        // pointing at the deleted content.
        tx.execute(
            &format!(
                "{DOOMED_CTE} DELETE FROM sessions_fts WHERE session_id IN (SELECT id FROM doomed)"
            ),
            rusqlite::params![id_str],
        )
        .map_err(|e| LibreFangError::memory_msg(format!("FTS delete failed: {e}")))?;
        // The captured files are part of the conversation, so they go with it, those of the children included.
        let artifact_hashes = crate::artifact_store::delete_session_rows_in_tx(
            &tx,
            &format!("{DOOMED_CTE} SELECT id FROM doomed"),
            rusqlite::params![id_str],
        )?;
        tx.execute(
            &format!("{DOOMED_CTE} DELETE FROM sessions WHERE id IN (SELECT id FROM doomed)"),
            rusqlite::params![id_str],
        )
        .map_err(LibreFangError::memory)?;
        // A deleted conversation must not leave a readable summary behind: `sessions` going away
        // is not enough for a sid the next inbound reuses (#8645 review, #3548).
        for (sid, agent_id) in &removed {
            forget_session_summaries_in_tx(&tx, agent_id, &sid.0.to_string())?;
        }
        tx.commit().map_err(LibreFangError::memory)?;
        drop(conn);
        self.reclaim_artifact_blobs(&artifact_hashes);
        Ok(removed.into_iter().map(|(sid, _)| sid).collect())
    }

    /// Delete exactly one session row and its own FTS row — no cascade.
    ///
    /// This is what [`Self::delete_session`] did before #7752 added the
    /// children cascade, and it is what `reset_session` needs: resetting a
    /// chat's own history must not also delete every sub-agent session it
    /// ever delegated to. `reset_session` used to reach for the cascading
    /// `delete_session` and silently take the whole descendant subtree down
    /// with it (#7991 review).
    pub fn delete_session_only(&self, session_id: SessionId) -> LibreFangResult<()> {
        use rusqlite::OptionalExtension;
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        let id_str = session_id.0.to_string();
        // BEGIN IMMEDIATE because the owner lookup below reads before the first delete: as a deferred transaction this failed `/new` with "FTS delete failed: database is locked" whenever the previous reset's detached summary write still held the write lock, since the busy timeout does not retry a read-to-write upgrade.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;
        // Resolve the owner while the row is still there: the summaries are keyed per agent.
        let owner: Option<String> = tx
            .query_row(
                "SELECT agent_id FROM sessions WHERE id = ?1",
                rusqlite::params![id_str],
                |row| row.get(0),
            )
            .optional()
            .map_err(LibreFangError::memory)?;
        delete_session_fts_row(&tx, &id_str, true)
            .map_err(|e| LibreFangError::memory_msg(format!("FTS delete failed: {e}")))?;
        let artifact_hashes = crate::artifact_store::delete_session_rows_in_tx(
            &tx,
            "SELECT ?1",
            rusqlite::params![id_str],
        )?;
        tx.execute(
            "DELETE FROM sessions WHERE id = ?1",
            rusqlite::params![id_str],
        )
        .map_err(LibreFangError::memory)?;
        if let Some(owner) = owner {
            forget_session_summaries_in_tx(&tx, &owner, &id_str)?;
        }
        tx.commit().map_err(LibreFangError::memory)?;
        drop(conn);
        self.reclaim_artifact_blobs(&artifact_hashes);
        Ok(())
    }

    /// Return all session IDs belonging to an agent.
    pub fn get_agent_session_ids(&self, agent_id: AgentId) -> LibreFangResult<Vec<SessionId>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare("SELECT id FROM sessions WHERE agent_id = ?1 ORDER BY created_at DESC")
            .map_err(LibreFangError::memory)?;
        let rows = stmt
            .query_map(rusqlite::params![agent_id.0.to_string()], |row| {
                let id_str: String = row.get(0)?;
                Ok(id_str)
            })
            .map_err(LibreFangError::memory)?;
        let mut ids = Vec::new();
        for id_str in rows.flatten() {
            if let Ok(uuid) = uuid::Uuid::parse_str(&id_str) {
                ids.push(SessionId(uuid));
            }
        }
        Ok(ids)
    }

    /// Count how many of this agent's sessions were last touched after the
    /// given Unix-millis timestamp. Used by auto-dream's session-count gate
    /// as a cheap proxy for "has this agent actually done anything since the
    /// last consolidation" — a no-activity dream is a waste of tokens.
    ///
    /// `since_ms = 0` means "since the epoch" (i.e. count all sessions).
    ///
    /// `exclude_session` filters out a specific session id from the count.
    /// auto-dream passes the synthetic `auto_dream` channel session id here
    /// — otherwise the dream's own turn would count as "activity" and the
    /// gate would re-open immediately, causing repeated autonomous re-dreams
    /// even when the agent has had no user or channel traffic.
    pub fn count_agent_sessions_touched_since(
        &self,
        agent_id: AgentId,
        since_ms: u64,
        exclude_session: Option<SessionId>,
    ) -> LibreFangResult<u32> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        // `updated_at` is stored as RFC3339 strings, not millis — convert
        // the timestamp on the Rust side so the comparison is a simple
        // lexicographic compare (RFC3339 sorts correctly).
        // Fall back to the epoch (not "now") if the i64 cast somehow
        // produced an out-of-range millis value — the doc comment says
        // `since_ms = 0` means "count all sessions", and an out-of-range
        // input is closer to that intent than silently returning zero
        // sessions via a "now" threshold.
        let since_rfc3339 = chrono::DateTime::<Utc>::from_timestamp_millis(since_ms as i64)
            .unwrap_or_else(|| {
                chrono::DateTime::<Utc>::from_timestamp_millis(0)
                    .expect("epoch is always a valid millis timestamp")
            })
            .to_rfc3339();
        let count: i64 = match exclude_session {
            Some(sid) => conn
                .query_row(
                    "SELECT COUNT(*) FROM sessions \
                     WHERE agent_id = ?1 AND updated_at > ?2 AND id != ?3",
                    rusqlite::params![agent_id.0.to_string(), since_rfc3339, sid.0.to_string()],
                    |row| row.get(0),
                )
                .map_err(LibreFangError::memory)?,
            None => conn
                .query_row(
                    "SELECT COUNT(*) FROM sessions WHERE agent_id = ?1 AND updated_at > ?2",
                    rusqlite::params![agent_id.0.to_string(), since_rfc3339],
                    |row| row.get(0),
                )
                .map_err(LibreFangError::memory)?,
        };
        Ok(count.max(0) as u32)
    }

    /// Like [`Self::count_agent_sessions_touched_since`], but returns session
    /// IDs (most-recently-touched first, capped at `limit`). Used by
    /// auto-dream to list concrete sessions in the consolidation prompt so
    /// the model can narrow its gather phase — matches libre-code's
    /// `listSessionsTouchedSince`.
    pub fn list_agent_sessions_touched_since(
        &self,
        agent_id: AgentId,
        since_ms: u64,
        limit: u32,
        exclude_session: Option<SessionId>,
    ) -> LibreFangResult<Vec<String>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        // Fall back to the epoch (not "now") if the i64 cast somehow
        // produced an out-of-range millis value — the doc comment says
        // `since_ms = 0` means "count all sessions", and an out-of-range
        // input is closer to that intent than silently returning zero
        // sessions via a "now" threshold.
        let since_rfc3339 = chrono::DateTime::<Utc>::from_timestamp_millis(since_ms as i64)
            .unwrap_or_else(|| {
                chrono::DateTime::<Utc>::from_timestamp_millis(0)
                    .expect("epoch is always a valid millis timestamp")
            })
            .to_rfc3339();
        let rows: Vec<String> = match exclude_session {
            Some(sid) => {
                let mut stmt = conn
                    .prepare(
                        "SELECT id FROM sessions \
                         WHERE agent_id = ?1 AND updated_at > ?2 AND id != ?3 \
                         ORDER BY updated_at DESC LIMIT ?4",
                    )
                    .map_err(LibreFangError::memory)?;
                let mapped = stmt
                    .query_map(
                        rusqlite::params![
                            agent_id.0.to_string(),
                            since_rfc3339,
                            sid.0.to_string(),
                            limit as i64
                        ],
                        |row| row.get::<_, String>(0),
                    )
                    .map_err(LibreFangError::memory)?;
                let mut ids = Vec::new();
                for row in mapped {
                    ids.push(row.map_err(LibreFangError::memory)?);
                }
                ids
            }
            None => {
                let mut stmt = conn
                    .prepare(
                        "SELECT id FROM sessions WHERE agent_id = ?1 AND updated_at > ?2 \
                         ORDER BY updated_at DESC LIMIT ?3",
                    )
                    .map_err(LibreFangError::memory)?;
                let mapped = stmt
                    .query_map(
                        rusqlite::params![agent_id.0.to_string(), since_rfc3339, limit as i64],
                        |row| row.get::<_, String>(0),
                    )
                    .map_err(LibreFangError::memory)?;
                let mut ids = Vec::new();
                for row in mapped {
                    ids.push(row.map_err(LibreFangError::memory)?);
                }
                ids
            }
        };
        Ok(rows)
    }

    /// Delete all sessions belonging to an agent and their FTS5 index entries.
    ///
    /// Both `sessions` and `sessions_fts` are removed inside the same
    /// transaction (#3470, #3501). `save_session` writes both rows
    /// atomically, and `search_sessions` reads from `sessions_fts`
    /// without joining `sessions` — so an orphan FTS row would leave
    /// the deleted agent's content searchable via `snippet(...)`. That
    /// makes write-side asymmetry a privacy regression, not just a
    /// recoverable hygiene issue.
    pub fn delete_agent_sessions(&self, agent_id: AgentId) -> LibreFangResult<()> {
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        let agent_id_str = agent_id.0.to_string();
        let tx = conn.transaction().map_err(LibreFangError::memory)?;
        let artifact_hashes = execute_session_agent_deletes(&tx, &agent_id_str)?;
        delete_compaction_mirrors_in_tx(&tx, &agent_id_str)?;
        // Every session of this agent is gone, so a canonical summary can no longer have a
        // live owner — and channel sids are deterministic, so the next inbound may reuse one.
        tx.execute(
            "UPDATE canonical_sessions SET compacted_summary = NULL, \
             compacted_summary_session_id = NULL WHERE agent_id = ?1",
            rusqlite::params![agent_id_str],
        )
        .map_err(LibreFangError::memory)?;
        tx.commit().map_err(LibreFangError::memory)?;
        drop(conn);
        self.reclaim_artifact_blobs(&artifact_hashes);
        Ok(())
    }

    /// Delete the canonical (cross-channel) session for an agent, together with the per-session
    /// compaction mirrors.
    ///
    /// The kernel calls this to drop an old model's context on a model switch. Since #8645 the
    /// prompt path falls back to a session's mirror whenever the canonical row has no summary for
    /// it, so wiping only the row would hand the pre-switch summary straight back to the next
    /// turn; both go in one transaction.
    pub fn delete_canonical_session(&self, agent_id: AgentId) -> LibreFangResult<()> {
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        let agent_id_str = agent_id.0.to_string();
        let tx = conn.transaction().map_err(LibreFangError::memory)?;
        tx.execute(
            "DELETE FROM canonical_sessions WHERE agent_id = ?1",
            rusqlite::params![agent_id_str],
        )
        .map_err(LibreFangError::memory)?;
        delete_compaction_mirrors_in_tx(&tx, &agent_id_str)?;
        tx.commit().map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// List all sessions with metadata (session_id, agent_id, message_count,
    /// created_at, label, duration_ms, cost_usd, total_tokens).
    ///
    /// `label` resolution: an explicit user-set label wins; otherwise a
    /// snippet of the first user message's text is returned so list views
    /// (Overview "Recent sessions", Sessions page, etc.) have something
    /// readable instead of "(no label)" on every row.
    ///
    /// `duration_ms` is the wall-clock span between the first and last
    /// message timestamps — `None` for empty sessions or sessions whose
    /// messages all pre-date the timestamp field. The blob round-trip is
    /// kept here because both the label fallback and `duration_ms` need
    /// fields that only live inside the serialised messages — but
    /// `message_count` itself is now read directly from the dedicated
    /// `sessions.message_count` column maintained by `save_session()`
    /// (#3607), so it stays correct even if the blob fails to decode.
    ///
    /// `cost_usd` and `total_tokens` are aggregated from `usage_events`
    /// joined on `session_id` (added in schema v30). Pre-v30 events have
    /// `session_id IS NULL` and contribute nothing — list views will show
    /// `null` for those rows, not stale data.
    pub fn list_sessions(&self) -> LibreFangResult<Vec<serde_json::Value>> {
        self.list_sessions_paginated(None, 0)
    }

    /// Total number of sessions stored.
    pub fn count_sessions(&self) -> LibreFangResult<usize> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .map_err(LibreFangError::memory)?;
        Ok(total.max(0) as usize)
    }

    /// 24-hour rolling stats for a single agent. Powers the dashboard's
    /// per-agent KPI tiles without forcing the client to scan the global
    /// session list. All values are derived directly from indexed columns
    /// (`sessions.agent_id`, `usage_events(agent_id, timestamp)`).
    ///
    /// `active_now` counts sessions whose `updated_at` falls within the
    /// last 5 minutes — a heuristic stand-in for "currently streaming"
    /// since the schema doesn't carry an explicit liveness flag.
    ///
    /// The window comparisons (`created_at >= ?`, `timestamp >= ?`) are
    /// string comparisons against `chrono::Utc::now().to_rfc3339()`.
    /// This is only safe because the rest of the codebase writes
    /// timestamps via `to_rfc3339()` in UTC, which is lexicographically
    /// monotonic. If a writer ever inserts a non-UTC offset (e.g.
    /// `+08:00`), this aggregator will silently miscount.
    pub fn agent_stats_24h(&self, agent_id: &str) -> LibreFangResult<AgentStats24h> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;

        let now = chrono::Utc::now();
        let cutoff_24h = (now - chrono::Duration::hours(24)).to_rfc3339();
        let cutoff_48h = (now - chrono::Duration::hours(48)).to_rfc3339();
        let cutoff_active = (now - chrono::Duration::minutes(5)).to_rfc3339();

        // Sessions in [now-24h, now] vs the prior period [now-48h, now-24h).
        let sessions_24h: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE agent_id = ?1 AND created_at >= ?2",
                rusqlite::params![agent_id, cutoff_24h],
                |row| row.get(0),
            )
            .map_err(LibreFangError::memory)?;
        let prev_sessions_24h: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions
                 WHERE agent_id = ?1 AND created_at >= ?2 AND created_at < ?3",
                rusqlite::params![agent_id, cutoff_48h, cutoff_24h],
                |row| row.get(0),
            )
            .map_err(LibreFangError::memory)?;

        let active_now: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE agent_id = ?1 AND updated_at >= ?2",
                rusqlite::params![agent_id, cutoff_active],
                |row| row.get(0),
            )
            .map_err(LibreFangError::memory)?;

        // usage_events.cost_usd and latency_ms are present from migration v4/v14.
        let cost_24h: f64 = conn
            .query_row(
                "SELECT COALESCE(SUM(cost_usd), 0.0) FROM usage_events
                 WHERE agent_id = ?1 AND timestamp >= ?2",
                rusqlite::params![agent_id, cutoff_24h],
                |row| row.get(0),
            )
            .map_err(LibreFangError::memory)?;
        let prev_cost_24h: f64 = conn
            .query_row(
                "SELECT COALESCE(SUM(cost_usd), 0.0) FROM usage_events
                 WHERE agent_id = ?1 AND timestamp >= ?2 AND timestamp < ?3",
                rusqlite::params![agent_id, cutoff_48h, cutoff_24h],
                |row| row.get(0),
            )
            .map_err(LibreFangError::memory)?;

        // Pull latencies for both windows. Two prepared statements keep
        // the index hits clean (agent_id, timestamp) and let us return
        // the values pre-sorted ascending so P95 is just an indexed read.
        let mut cur_lat: Vec<i64> = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT latency_ms FROM usage_events
                     WHERE agent_id = ?1 AND timestamp >= ?2 AND latency_ms > 0
                     ORDER BY latency_ms ASC",
                )
                .map_err(LibreFangError::memory)?;
            let rows = stmt
                .query_map(rusqlite::params![agent_id, cutoff_24h], |row| {
                    row.get::<_, i64>(0)
                })
                .map_err(LibreFangError::memory)?;
            for row in rows {
                cur_lat.push(row.map_err(LibreFangError::memory)?);
            }
        }
        let mut prev_lat: Vec<i64> = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT latency_ms FROM usage_events
                     WHERE agent_id = ?1 AND timestamp >= ?2 AND timestamp < ?3 AND latency_ms > 0
                     ORDER BY latency_ms ASC",
                )
                .map_err(LibreFangError::memory)?;
            let rows = stmt
                .query_map(rusqlite::params![agent_id, cutoff_48h, cutoff_24h], |row| {
                    row.get::<_, i64>(0)
                })
                .map_err(LibreFangError::memory)?;
            for row in rows {
                prev_lat.push(row.map_err(LibreFangError::memory)?);
            }
        }

        // Nearest-rank P95 over a sorted-ascending latency array.
        let p95 = |latencies: &[i64]| -> i64 {
            if latencies.is_empty() {
                0
            } else {
                let rank = ((latencies.len() as f64) * 0.95).ceil() as usize;
                let idx = rank.saturating_sub(1).min(latencies.len() - 1);
                latencies[idx]
            }
        };

        Ok(AgentStats24h {
            sessions_24h: sessions_24h.max(0) as u64,
            cost_24h,
            p95_latency_ms: p95(&cur_lat).max(0) as u64,
            active_now: active_now.max(0) as u64,
            samples: cur_lat.len() as u64,
            prev: AgentStatsPrev {
                sessions_24h: prev_sessions_24h.max(0) as u64,
                cost_24h: prev_cost_24h,
                p95_latency_ms: p95(&prev_lat).max(0) as u64,
            },
        })
    }

    /// Bulk variant of `agent_stats_24h` covering only the cheap-to-aggregate
    /// fields — `(sessions_24h, cost_24h)` — for every agent at once.
    /// Used by the agent-list endpoint to embed row-level KPI without an
    /// N+1 fan-out. P95 / active-now are intentionally excluded; row UI
    /// only needs the two coarse counts and surfacing them via a single
    /// query keeps the listing latency bounded.
    pub fn agents_stats_24h_bulk(
        &self,
    ) -> LibreFangResult<std::collections::HashMap<String, (u64, f64)>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let now = chrono::Utc::now();
        let cutoff_24h = (now - chrono::Duration::hours(24)).to_rfc3339();

        let mut out: std::collections::HashMap<String, (u64, f64)> =
            std::collections::HashMap::new();

        // Pass 1: sessions_24h grouped by agent_id.
        // The unary `+` keeps the planner from walking an `agent_id`-leading index over the whole table for the GROUP BY; it range-scans `idx_sessions_created` over the 24h window instead (v64).
        let mut stmt_s = conn
            .prepare(AGENTS_SESSIONS_24H_SQL)
            .map_err(LibreFangError::memory)?;
        let rows_s = stmt_s
            .query_map(rusqlite::params![cutoff_24h], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(LibreFangError::memory)?;
        for row in rows_s {
            let (id, n) = row.map_err(LibreFangError::memory)?;
            out.entry(id).or_insert((0, 0.0)).0 = n.max(0) as u64;
        }

        // Pass 2: cost_24h grouped by agent_id, range-scanning `idx_usage_timestamp` for the same reason.
        let mut stmt_c = conn
            .prepare(AGENTS_COST_24H_SQL)
            .map_err(LibreFangError::memory)?;
        let rows_c = stmt_c
            .query_map(rusqlite::params![cutoff_24h], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
            })
            .map_err(LibreFangError::memory)?;
        for row in rows_c {
            let (id, c) = row.map_err(LibreFangError::memory)?;
            out.entry(id).or_insert((0, 0.0)).1 = c;
        }

        Ok(out)
    }

    /// Paginated session listing. `limit = None` returns all rows from `offset` onward.
    /// Pushes LIMIT/OFFSET into SQLite so we never deserialize message blobs we won't return (#3485).
    /// See [`LIST_SESSIONS_PAGE_SQL`] for why the usage totals are correlated subqueries rather than a join.
    pub fn list_sessions_paginated(
        &self,
        limit: Option<usize>,
        offset: usize,
    ) -> LibreFangResult<Vec<serde_json::Value>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        // SQLite uses -1 for "no limit"
        let lim_sql: i64 = limit.map(|n| n as i64).unwrap_or(-1);
        let off_sql: i64 = offset as i64;
        let mut stmt = conn
            .prepare(LIST_SESSIONS_PAGE_SQL)
            .map_err(LibreFangError::memory)?;

        let rows = stmt
            .query_map(rusqlite::params![lim_sql, off_sql], |row| {
                let session_id: String = row.get(0)?;
                let agent_id: String = row.get(1)?;
                let messages_blob: Vec<u8> = row.get(2)?;
                let context_window_tokens: i64 = row.get(3)?;
                let created_at: String = row.get(4)?;
                let label: Option<String> = row.get(5)?;
                // `message_count` comes from the denormalised column maintained
                // by `save_session()` (#3607). Pre-v32 rows whose blobs failed
                // to decode during the migration backfill stay at 0 here —
                // matching the pre-fix behaviour where `unwrap_or_default()`
                // produced an empty vec and a count of 0.
                let stored_msg_count: i64 = row.get(6)?;
                let total_cost_usd: f64 = row.get(7)?;
                let total_tokens: i64 = row.get(8)?;
                let messages: Vec<Message> =
                    rmp_serde::from_slice(&messages_blob).unwrap_or_default();
                let msg_count = stored_msg_count.max(0) as usize;
                let resolved_label = label.clone().or_else(|| derive_session_label(&messages));
                // Duration spans the first to the last stamped message —
                // see `session_duration_ms`, shared with the detail lookup.
                let duration_ms: Option<i64> = session_duration_ms(&messages);
                // Cost / tokens default to 0 via COALESCE. Surface them as
                // numeric (not null) so the dashboard formatter can
                // distinguish "session existed but cost zero" from
                // "no metering data" using the message_count.
                Ok(serde_json::json!({
                    "session_id": session_id,
                    "agent_id": agent_id,
                    "message_count": msg_count,
                    "context_window_tokens": context_window_tokens.max(0),
                    "created_at": created_at,
                    "label": resolved_label,
                    "duration_ms": duration_ms,
                    "cost_usd": total_cost_usd,
                    "total_tokens": total_tokens.max(0),
                }))
            })
            .map_err(LibreFangError::memory)?;

        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(row.map_err(LibreFangError::memory)?);
        }
        Ok(sessions)
    }

    /// Cost and token totals for one session, aggregated from `usage_events`.
    ///
    /// This is the single-session form of the `LEFT JOIN` inside [`SessionStore::list_sessions_paginated`], so the detail endpoint reports the same numbers the list row shows for the same id (#6611).
    /// Events written before schema v30 carry `session_id IS NULL` and contribute nothing, which is why a pre-v30 session reports zeros rather than the owning agent's lifetime spend.
    pub fn session_usage_totals(
        &self,
        session_id: SessionId,
    ) -> LibreFangResult<SessionUsageTotals> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let (cost_usd, total_tokens) = conn
            .query_row(
                "SELECT COALESCE(SUM(cost_usd), 0.0),
                        COALESCE(SUM(input_tokens + output_tokens), 0)
                 FROM usage_events
                 WHERE session_id = ?1",
                rusqlite::params![session_id.0.to_string()],
                |row| Ok((row.get::<_, f64>(0)?, row.get::<_, i64>(1)?)),
            )
            .map_err(LibreFangError::memory)?;
        Ok(SessionUsageTotals {
            cost_usd,
            total_tokens: total_tokens.max(0),
        })
    }

    /// Create a new empty session for an agent.
    pub fn create_session(&self, agent_id: AgentId) -> LibreFangResult<Session> {
        let session = Session {
            id: SessionId::new(),
            agent_id,
            parent_session_id: None,
            messages: Vec::new(),
            context_window_tokens: 0,
            label: None,
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            // No sender context — admin / diagnostic / API path.
            peer_id: None,
        };
        self.save_session(&session)?;
        Ok(session)
    }

    /// Set (or clear) the per-session model override (#4898).
    ///
    /// `model_override = Some("provider/model")` pins the session to a
    /// specific model for subsequent LLM calls. `None` clears the override
    /// and restores the agent's manifest default.
    pub fn set_session_model_override(
        &self,
        session_id: SessionId,
        model_override: Option<&str>,
    ) -> LibreFangResult<()> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        conn.execute(
            "UPDATE sessions SET model_override = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![
                model_override,
                Utc::now().to_rfc3339(),
                session_id.0.to_string()
            ],
        )
        .map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// Set (or clear) the per-session reasoning-mode override (#8591).
    ///
    /// `reasoning_effort = Some(token)` pins this session's reasoning level for
    /// subsequent turns; `None` clears the override and restores the
    /// agent/global default. The token is validated at the API boundary
    /// (`ReasoningMode::new`); this setter stores the string as given.
    pub fn set_session_reasoning_effort(
        &self,
        session_id: SessionId,
        reasoning_effort: Option<&str>,
    ) -> LibreFangResult<()> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        conn.execute(
            "UPDATE sessions SET reasoning_effort = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![
                reasoning_effort,
                Utc::now().to_rfc3339(),
                session_id.0.to_string()
            ],
        )
        .map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// Materialize an empty session row for `(agent_id, session_id)` when one
    /// does not exist yet (#8591).
    ///
    /// Per-session pins are stored with an UPDATE on the session row, but the
    /// inbound resolver only creates that row lazily on a conversation's first
    /// turn — and it builds it with `reasoning_effort = None`. A pin set before
    /// the first message (a channel `/think high` on a fresh chat, a TUI pin on
    /// a just-spawned agent) would silently vanish. Creating the row up front
    /// makes the lazy path load it instead.
    ///
    /// Existing rows are never touched, and that guarantee is enforced by the
    /// statement itself rather than by a read-then-write check: the insert is
    /// `ON CONFLICT(id) DO NOTHING`, so a row created concurrently — a first
    /// turn committing between this call's check and its write in the previous
    /// shape — survives with its `messages`, `message_count`,
    /// `messages_generation` and `peer_id` intact. Writing through
    /// [`Self::save_session`] here would run its `DO UPDATE` clause and erase
    /// exactly that history; it must never be used on this path.
    ///
    /// Only the call that actually inserted the row (`changes() == 1`) writes
    /// the FTS placeholder row, in the same transaction. That keeps a session
    /// created by this method visible to the index. It does **not** make the
    /// invariant global: a row that already existed without an FTS row stays
    /// unindexed here, because the conflict path does nothing — that gap is
    /// closed only by [`Self::reconcile_fts_index`] at boot.
    pub fn ensure_session(&self, agent_id: AgentId, session_id: SessionId) -> LibreFangResult<()> {
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        let session_id_str = session_id.0.to_string();
        let agent_id_str = agent_id.0.to_string();
        let now = Utc::now().to_rfc3339();
        // `rmp_serde` encodes the empty message list as a one-byte array
        // marker, not an empty blob: `get_session` deserialises this column,
        // and a zero-length blob is not valid MessagePack.
        let empty_messages = rmp_serde::to_vec_named(&Vec::<Message>::new())
            .map_err(LibreFangError::serialization)?;

        // BEGIN IMMEDIATE for the same reason as `save_session`: the first
        // statement is a write, and a deferred transaction that another
        // connection beats to the lock fails with SQLITE_BUSY_SNAPSHOT, which
        // the busy timeout does not retry.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;

        tx.execute(
            "INSERT INTO sessions (id, agent_id, messages, context_window_tokens, label, message_count, messages_generation, peer_id, parent_session_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, 0, NULL, 0, 0, NULL, NULL, ?4, ?4)
             ON CONFLICT(id) DO NOTHING",
            rusqlite::params![session_id_str, agent_id_str, empty_messages, now],
        )
        .map_err(LibreFangError::memory)?;

        if tx.changes() == 1 {
            // This call created the `sessions` row, but an orphaned FTS row
            // for the same id may still exist — a session deleted without its
            // index row, or a writer that died between the two before v64.
            // Sweep by id with the fallback scan enabled so the placeholder
            // below is the only row and search cannot resolve to a duplicate.
            delete_session_fts_row(&tx, &session_id_str, true)
                .map_err(|e| LibreFangError::memory_msg(format!("FTS delete failed: {e}")))?;
            tx.execute(
                "INSERT INTO sessions_fts (session_id, agent_id, content) VALUES (?1, ?2, '')",
                rusqlite::params![session_id_str, agent_id_str],
            )
            .map_err(|e| LibreFangError::memory_msg(format!("FTS insert failed: {e}")))?;
            tx.execute(
                "INSERT OR REPLACE INTO sessions_fts_map (session_id, fts_rowid) VALUES (?1, ?2)",
                rusqlite::params![session_id_str, tx.last_insert_rowid()],
            )
            .map_err(|e| LibreFangError::memory_msg(format!("FTS map update failed: {e}")))?;
        }

        tx.commit().map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// Set the label on an existing session.
    pub fn set_session_label(
        &self,
        session_id: SessionId,
        label: Option<&str>,
    ) -> LibreFangResult<()> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        conn.execute(
            "UPDATE sessions SET label = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![label, Utc::now().to_rfc3339(), session_id.0.to_string()],
        )
        .map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// Find a session by label for a given agent.
    pub fn find_session_by_label(
        &self,
        agent_id: AgentId,
        label: &str,
    ) -> LibreFangResult<Option<Session>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, messages, context_window_tokens, label, model_override, reasoning_effort, messages_generation, peer_id, parent_session_id FROM sessions \
                 WHERE agent_id = ?1 AND label = ?2 LIMIT 1",
            )
            .map_err(LibreFangError::memory)?;

        let result = stmt.query_row(rusqlite::params![agent_id.0.to_string(), label], |row| {
            let id_str: String = row.get(0)?;
            let messages_blob: Vec<u8> = row.get(1)?;
            let tokens: i64 = row.get(2)?;
            let lbl: Option<String> = row.get(3).unwrap_or(None);
            let model_override: Option<String> = row.get(4).unwrap_or(None);
            let reasoning_effort: Option<String> = row.get(5).unwrap_or(None);
            let messages_generation: i64 = row.get(6).unwrap_or(0);
            let peer_id: Option<String> = row.get(7).unwrap_or(None);
            let parent_str: Option<String> = row.get(8).unwrap_or(None);
            Ok((
                id_str,
                messages_blob,
                tokens,
                lbl,
                model_override,
                reasoning_effort,
                messages_generation,
                peer_id,
                parent_str,
            ))
        });

        match result {
            Ok((
                id_str,
                messages_blob,
                tokens,
                lbl,
                model_override,
                reasoning_effort,
                messages_generation,
                peer_id,
                parent_str,
            )) => {
                let session_id = uuid::Uuid::parse_str(&id_str)
                    .map(SessionId)
                    .map_err(LibreFangError::memory)?;
                let messages: Vec<Message> =
                    rmp_serde::from_slice(&messages_blob).map_err(LibreFangError::serialization)?;
                Ok(Some(Session {
                    id: session_id,
                    agent_id,
                    parent_session_id: parse_parent_session_id(parent_str),
                    messages,
                    context_window_tokens: tokens as u64,
                    label: lbl,
                    model_override,
                    reasoning_effort,
                    messages_generation: messages_generation.max(0) as u64,
                    last_repaired_generation: None,
                    peer_id,
                }))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(LibreFangError::memory(e)),
        }
    }
}

impl SessionStore {
    /// List all sessions for a specific agent.
    ///
    /// Reads the denormalised `message_count` column maintained by
    /// `save_session()` (#3607) instead of deserialising every messages
    /// blob — for an agent with many long sessions this changes the
    /// per-call cost from O(N x blob_size) to O(N).
    ///
    /// Because the blob is no longer fetched, the label fallback now
    /// returns `null` when no explicit `label` column value exists for
    /// a row, instead of synthesising one from the first user message.
    /// The dashboard already tolerates `null` labels (renders the
    /// session id), and the per-agent listing is a hot path on the
    /// chat picker — preserving the derive_session_label fallback
    /// would re-introduce the per-row blob deserialisation this fix
    /// is meant to remove. The global `list_sessions_paginated` path
    /// that powers Overview "Recent sessions" still loads the blob and
    /// keeps the fallback.
    pub fn list_agent_sessions(
        &self,
        agent_id: AgentId,
    ) -> LibreFangResult<Vec<serde_json::Value>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, message_count, created_at, label \
                 FROM sessions WHERE agent_id = ?1 ORDER BY created_at DESC",
            )
            .map_err(LibreFangError::memory)?;

        let rows = stmt
            .query_map(rusqlite::params![agent_id.0.to_string()], |row| {
                let session_id: String = row.get(0)?;
                let stored_msg_count: i64 = row.get(1)?;
                let created_at: String = row.get(2)?;
                let label: Option<String> = row.get(3)?;
                Ok(serde_json::json!({
                    "session_id": session_id,
                    "message_count": stored_msg_count.max(0) as u64,
                    "created_at": created_at,
                    "label": label,
                }))
            })
            .map_err(LibreFangError::memory)?;

        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(row.map_err(LibreFangError::memory)?);
        }
        Ok(sessions)
    }

    /// Create a new session with an optional label.
    pub fn create_session_with_label(
        &self,
        agent_id: AgentId,
        label: Option<&str>,
    ) -> LibreFangResult<Session> {
        let session = Session {
            id: SessionId::new(),
            agent_id,
            parent_session_id: None,
            messages: Vec::new(),
            context_window_tokens: 0,
            label: label.map(|s| s.to_string()),
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            // No sender context — admin / diagnostic / API path.
            peer_id: None,
        };
        self.save_session(&session)?;
        Ok(session)
    }

    /// Store an LLM-generated summary, replacing older messages with the summary
    /// and keeping only the specified recent messages.
    ///
    /// This is used by the LLM-based compactor to replace text-truncation compaction
    /// with an intelligent, LLM-generated summary of older conversation history.
    ///
    /// `owning_session_id` records which session's history this summary
    /// describes (#6225) so the read path only surfaces the dashboard banner
    /// on that session, never on a different session that merely became the
    /// agent's active one.
    pub fn store_llm_summary(
        &self,
        agent_id: AgentId,
        summary: &str,
        kept_messages: Vec<Message>,
        owning_session_id: Option<SessionId>,
    ) -> LibreFangResult<()> {
        // `canonical_sessions` holds one row per agent shared by every session, so this read-modify-write runs under BEGIN IMMEDIATE like `append_canonical`.
        // Without it, another session's `append_canonical` committing between the load and the save was overwritten and lost.
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;
        let mut canonical = load_canonical_in_tx(&tx, agent_id)?;
        canonical.compacted_summary = Some(summary.to_string());
        canonical.compacted_summary_session_id = owning_session_id;
        let kept = kept_messages.into_iter().map(|message| CanonicalEntry {
            message,
            session_id: owning_session_id,
        });
        match owning_session_id {
            // Session-scoped compaction replaces only the owning session's entries (and legacy untagged ones, which the read path treats as belonging to every session).
            // Other sessions' entries are kept as they are, and the kept messages stay tagged with their owner so they do not surface in, or fold into, another session's context.
            Some(owner) => {
                canonical
                    .messages
                    .retain(|e| matches!(e.session_id, Some(s) if s != owner));
                canonical.messages.extend(kept);
            }
            // Agent-wide compaction (no owning session) replaces the whole list, as before.
            None => canonical.messages = kept.collect(),
        }
        canonical.compaction_cursor = 0;
        canonical.updated_at = Utc::now().to_rfc3339();
        save_canonical_in_tx(&tx, &canonical)?;
        tx.commit().map_err(LibreFangError::memory)?;
        Ok(())
    }
}

impl SessionStore {
    /// Delete sessions that have not been updated within `retention_days`.
    ///
    /// Returns the ids of the sessions deleted, so callers can drop process-local state keyed on them (the kernel's `file_read_tracker` buckets).
    pub fn cleanup_expired_sessions(&self, retention_days: u32) -> LibreFangResult<Vec<SessionId>> {
        if retention_days == 0 {
            return Ok(Vec::new());
        }
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        let cutoff = Utc::now() - chrono::Duration::days(i64::from(retention_days));
        let cutoff_str = cutoff.to_rfc3339();
        // Clear the FTS index rows for the same selector first, then the
        // sessions rows, inside one transaction. `search_sessions` reads
        // `sessions_fts` without joining `sessions`, so a session row deleted
        // without its FTS row leaves the content searchable — the same
        // privacy regression `delete_session` (#3548) guards against. The FTS
        // DELETE must run before the sessions DELETE so its subquery can still
        // resolve the ids being removed.
        // BEGIN IMMEDIATE: the id read below precedes the first write, and a deferred transaction would fail that upgrade with SQLITE_BUSY_SNAPSHOT (not retried by the busy timeout) whenever another connection committed in between.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;
        // Resolve the doomed ids inside the same transaction, before anything is deleted, so the returned list matches exactly what the DELETEs below remove.
        let removed = Self::select_session_owners_in_tx(
            &tx,
            "SELECT id, agent_id FROM sessions WHERE updated_at < ?1",
            rusqlite::params![cutoff_str],
        )?;
        tx.execute(
            "DELETE FROM sessions_fts WHERE session_id IN (
                SELECT id FROM sessions WHERE updated_at < ?1
            )",
            rusqlite::params![cutoff_str],
        )
        .map_err(|e| LibreFangError::memory_msg(format!("FTS delete failed: {e}")))?;
        let artifact_hashes = crate::artifact_store::delete_session_rows_in_tx(
            &tx,
            "SELECT id FROM sessions WHERE updated_at < ?1",
            rusqlite::params![cutoff_str],
        )?;
        tx.execute(
            "DELETE FROM sessions WHERE updated_at < ?1",
            rusqlite::params![cutoff_str],
        )
        .map_err(LibreFangError::memory)?;
        // This selector deletes parents by age without expanding the
        // subtree — unlike `delete_session`, it has no cascade — so a
        // child updated inside the retention window can survive its
        // parent's deletion and be left pointing at a `parent_session_id`
        // that no longer exists. NULL it out rather than cascading: bulk
        // retention cleanup deleting a live, recently-touched sub-agent
        // session because its parent aged out would be a bigger surprise
        // than a dangling reference (#7991 review).
        Self::reconcile_dangling_parent_ids(&tx)?;
        for (sid, agent_id) in &removed {
            forget_session_summaries_in_tx(&tx, agent_id, &sid.0.to_string())?;
        }
        tx.commit().map_err(LibreFangError::memory)?;
        drop(conn);
        self.reclaim_artifact_blobs(&artifact_hashes);
        Ok(removed.into_iter().map(|(sid, _)| sid).collect())
    }

    /// For each agent, keep only the newest `max_per_agent` sessions, deleting the rest.
    ///
    /// Returns the ids of the sessions deleted across all agents.
    pub fn cleanup_excess_sessions(&self, max_per_agent: u32) -> LibreFangResult<Vec<SessionId>> {
        if max_per_agent == 0 {
            return Ok(Vec::new());
        }
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;

        // Single-query approach using window functions (SQLite 3.25+).
        // ROW_NUMBER partitions by agent and ranks by recency; rows beyond
        // the limit are deleted in one pass — no N+1 per-agent queries.
        //
        // The `sessions_fts` index rows for the same over-limit selector must
        // be cleared too, in one transaction — otherwise the deleted content
        // stays searchable via `search_sessions` (which reads `sessions_fts`
        // without joining `sessions`). The FTS DELETE runs first so its
        // subquery can still resolve the ids being removed.
        let over_limit_selector = "SELECT id FROM (
                    SELECT id, ROW_NUMBER() OVER (
                        PARTITION BY agent_id ORDER BY updated_at DESC
                    ) AS rn
                    FROM sessions
                ) WHERE rn > ?1";
        // BEGIN IMMEDIATE for the same reason as `cleanup_expired_sessions`: the id read precedes the first write.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;
        let removed = Self::select_session_owners_in_tx(
            &tx,
            &format!("SELECT id, agent_id FROM sessions WHERE id IN ({over_limit_selector})"),
            rusqlite::params![max_per_agent],
        )?;
        tx.execute(
            &format!("DELETE FROM sessions_fts WHERE session_id IN ({over_limit_selector})"),
            rusqlite::params![max_per_agent],
        )
        .map_err(|e| LibreFangError::memory_msg(format!("FTS delete failed: {e}")))?;
        let artifact_hashes = crate::artifact_store::delete_session_rows_in_tx(
            &tx,
            over_limit_selector,
            rusqlite::params![max_per_agent],
        )?;
        tx.execute(
            &format!("DELETE FROM sessions WHERE id IN ({over_limit_selector})"),
            rusqlite::params![max_per_agent],
        )
        .map_err(LibreFangError::memory)?;
        // Children carry the parent's `agent_id` (they're spawned attributed
        // to the parent — see `ephemeral_spawn.rs`), so they rank against it
        // for this per-agent cap and can outrank it, leaving a dangling
        // `parent_session_id` the same way `cleanup_expired_sessions` can
        // (#7991 review — see that function's comment for why this NULLs
        // rather than cascades).
        Self::reconcile_dangling_parent_ids(&tx)?;
        for (sid, agent_id) in &removed {
            forget_session_summaries_in_tx(&tx, agent_id, &sid.0.to_string())?;
        }
        tx.commit().map_err(LibreFangError::memory)?;

        drop(conn);
        self.reclaim_artifact_blobs(&artifact_hashes);
        Ok(removed.into_iter().map(|(sid, _)| sid).collect())
    }

    /// Run a two-column `SELECT id, agent_id ...` inside `tx` and parse every row.
    ///
    /// The summary rows removed alongside a session are keyed by agent as well as by sid, so a
    /// bulk delete that only collects ids cannot clean them up (see
    /// [`forget_session_summaries_in_tx`]).
    fn select_session_owners_in_tx(
        tx: &rusqlite::Transaction<'_>,
        sql: &str,
        params: impl rusqlite::Params,
    ) -> LibreFangResult<Vec<(SessionId, String)>> {
        let mut stmt = tx.prepare(sql).map_err(LibreFangError::memory)?;
        let rows = stmt
            .query_map(params, |row| {
                let id: String = row.get(0)?;
                let agent_id: String = row.get(1)?;
                Ok((id, agent_id))
            })
            .map_err(LibreFangError::memory)?;
        let mut owners = Vec::new();
        for row in rows {
            let (id_str, agent_id) = row.map_err(LibreFangError::memory)?;
            if let Ok(uuid) = uuid::Uuid::parse_str(&id_str) {
                owners.push((SessionId(uuid), agent_id));
            }
        }
        Ok(owners)
    }

    /// NULL out any `parent_session_id` that no longer points at a live
    /// `sessions` row.
    ///
    /// Mirrors `reconcile_fts_index`'s "known, handled drift" shape, but for
    /// lineage instead of full-text search: the selectors deleting sessions
    /// in bulk here don't expand the parent/child subtree the way
    /// `delete_session` does, so an orphaned reference is an expected
    /// outcome of normal retention cleanup, not corruption — and `NOT IN
    /// (SELECT id FROM sessions)` is a no-op (zero rows touched) on every
    /// call where nothing is actually dangling.
    fn reconcile_dangling_parent_ids(tx: &rusqlite::Transaction<'_>) -> LibreFangResult<()> {
        tx.execute(
            "UPDATE sessions SET parent_session_id = NULL \
             WHERE parent_session_id IS NOT NULL \
             AND parent_session_id NOT IN (SELECT id FROM sessions)",
            [],
        )
        .map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// Delete sessions whose agent_id is not in the provided live set.
    ///
    /// Returns the number of orphan sessions deleted.
    ///
    /// Audit: cleanup-orphan-sessions-format-sql. Previously this
    /// built the IN-clause via `format!("'{}'", id.0)` and embedded
    /// the values directly into the SQL string. That was safe today
    /// because `AgentId(Uuid)` only emits `[0-9a-f-]`, but the rest
    /// of the substrate uses `?` parameter binding without
    /// exception and the moment `AgentId` is relaxed to wrap a
    /// `String` (e.g. for hand-namespaced ids) the silent SQLi door
    /// opens. Bind the values instead — same plan, no escaping
    /// dependency on the inner type.
    pub fn cleanup_orphan_sessions(&self, live_agent_ids: &[AgentId]) -> LibreFangResult<u64> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;

        if live_agent_ids.is_empty() {
            return Ok(0);
        }

        // One `?` per live agent. `repeat_n` + `join` produces the
        // canonical `?, ?, ?, …` placeholder string SQLite expects
        // inside an `IN (...)` clause.
        let placeholders = std::iter::repeat_n("?", live_agent_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        // Clear the FTS index rows for the orphan agents in the same
        // transaction — `sessions_fts` carries `agent_id`, so the same
        // `NOT IN` selector applies directly. Without this the deleted
        // agents' content stays searchable through `search_sessions`, which
        // reads `sessions_fts` without joining `sessions` (see #3501 /
        // `execute_session_agent_deletes`). The FTS DELETE runs first so it
        // is not affected by the sessions rows already being gone.
        let tx = conn
            .unchecked_transaction()
            .map_err(LibreFangError::memory)?;
        tx.execute(
            &format!("DELETE FROM sessions_fts WHERE agent_id NOT IN ({placeholders})"),
            rusqlite::params_from_iter(live_agent_ids.iter().map(|id| id.0.to_string())),
        )
        .map_err(|e| LibreFangError::memory_msg(format!("FTS delete failed: {e}")))?;
        let artifact_hashes = crate::artifact_store::delete_session_rows_in_tx(
            &tx,
            &format!("SELECT id FROM sessions WHERE agent_id NOT IN ({placeholders})"),
            rusqlite::params_from_iter(live_agent_ids.iter().map(|id| id.0.to_string())),
        )?;
        let deleted = tx
            .execute(
                &format!("DELETE FROM sessions WHERE agent_id NOT IN ({placeholders})"),
                rusqlite::params_from_iter(live_agent_ids.iter().map(|id| id.0.to_string())),
            )
            .map_err(LibreFangError::memory)?;
        tx.commit().map_err(LibreFangError::memory)?;

        drop(conn);
        self.reclaim_artifact_blobs(&artifact_hashes);
        Ok(deleted as u64)
    }
}

impl SessionStore {
    /// Full-text search across session content using FTS5.
    ///
    /// Returns matching sessions ranked by relevance. Optionally filter by agent.
    pub fn search_sessions(
        &self,
        query: &str,
        agent_id: Option<&AgentId>,
    ) -> LibreFangResult<Vec<SessionSearchResult>> {
        // Backwards-compatible default: keep historical 50-row cap for
        // callers that don't care about pagination (tests, internal kernel
        // use). New paginated callers should use `search_sessions_paginated`.
        self.search_sessions_paginated(query, agent_id, Some(50), 0)
    }

    /// Full-text search across session content using FTS5, with pagination.
    ///
    /// Pagination is pushed into SQLite via `LIMIT ?/OFFSET ?`, so unbounded
    /// result sets never materialize in memory (#3691). Network-exposed
    /// callers MUST pass `Some(n)` with a sane cap; `limit = None` is for
    /// internal use only and produces an unbounded query (it is accepted
    /// because some kernel paths already bound the result set by other
    /// means, e.g. an agent_id partition known to be small).
    ///
    /// Results are ordered by FTS rank; `session_id` is used as a stable
    /// tiebreaker so paginated windows do not duplicate or skip rows when
    /// rank ties exist.
    pub fn search_sessions_paginated(
        &self,
        query: &str,
        agent_id: Option<&AgentId>,
        limit: Option<usize>,
        offset: usize,
    ) -> LibreFangResult<Vec<SessionSearchResult>> {
        if query.is_empty() {
            return Ok(Vec::new());
        }

        // Sanitize FTS5 query: escape special characters to prevent injection.
        // FTS5 treats `*`, `"`, `NEAR`, `OR`, `AND`, `NOT` as operators.
        // Wrap each word in double quotes to treat as literal phrase tokens.
        //
        // Tokenizer alignment (#3548): the `sessions_fts` virtual table is
        // declared with `tokenize='unicode61'` (migration v33). FTS5 runs
        // the same tokenizer over the MATCH expression that produced the
        // index, so quoted-phrase queries like `"agent-id-123"` are split
        // into the same tokens (`agent`, `id`, `123`) that the insert path
        // emits — `-` is a token separator, ASCII letters are
        // case-folded, and diacritics are stripped, on both sides. We
        // therefore do NOT pre-lowercase or pre-NFKC-normalize in Rust:
        // doing so would diverge from SQLite's Unicode case-folding rules
        // for non-ASCII letters, since `str::to_lowercase` follows the
        // full Unicode tables but `unicode61` only folds the Basic
        // Latin / Latin-1 Supplement / Latin Extended-A blocks. The
        // explicit tokenizer in v33 is what makes this argument
        // contractual instead of incidental.
        let sanitized: String = query
            .split_whitespace()
            .map(|word| {
                let escaped = word.replace('"', "\"\"");
                format!("\"{escaped}\"")
            })
            .collect::<Vec<_>>()
            .join(" ");
        // A whitespace-only query has no tokens, and `MATCH ''` is an FTS5 syntax error rather than "no hits".
        if sanitized.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.pool.get().map_err(LibreFangError::memory)?;

        // SQLite treats LIMIT < 0 as "no limit" — encode `None` that way so
        // the query plan stays a single prepared statement either way.
        // Clamp `usize` defensively: a value that would overflow i64 must
        // saturate to i64::MAX (still bounded), never wrap to negative
        // and silently become "no limit".
        let limit_param: i64 = match limit {
            Some(n) => i64::try_from(n).unwrap_or(i64::MAX),
            None => -1,
        };
        let offset_param: i64 = i64::try_from(offset).unwrap_or(i64::MAX);

        let results = if let Some(aid) = agent_id {
            let mut stmt = conn
                .prepare(
                    "SELECT session_id, agent_id, snippet(sessions_fts, 2, '<b>', '</b>', '...', 32), rank
                     FROM sessions_fts
                     WHERE content MATCH ?1 AND agent_id = ?2
                     ORDER BY rank, session_id
                     LIMIT ?3 OFFSET ?4",
                )
                .map_err(LibreFangError::memory)?;

            let rows = stmt
                .query_map(
                    rusqlite::params![sanitized, aid.0.to_string(), limit_param, offset_param],
                    |row| {
                        Ok(SessionSearchResult {
                            session_id: row.get(0)?,
                            agent_id: row.get(1)?,
                            snippet: row.get(2)?,
                            rank: row.get(3)?,
                        })
                    },
                )
                .map_err(LibreFangError::memory)?;

            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| {
                warn!(error = %e, "session FTS search: row decode failed");
                LibreFangError::memory(e)
            })?
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT session_id, agent_id, snippet(sessions_fts, 2, '<b>', '</b>', '...', 32), rank
                     FROM sessions_fts
                     WHERE content MATCH ?1
                     ORDER BY rank, session_id
                     LIMIT ?2 OFFSET ?3",
                )
                .map_err(LibreFangError::memory)?;

            let rows = stmt
                .query_map(
                    rusqlite::params![sanitized, limit_param, offset_param],
                    |row| {
                        Ok(SessionSearchResult {
                            session_id: row.get(0)?,
                            agent_id: row.get(1)?,
                            snippet: row.get(2)?,
                            rank: row.get(3)?,
                        })
                    },
                )
                .map_err(LibreFangError::memory)?;

            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| {
                warn!(error = %e, "session FTS search: row decode failed");
                LibreFangError::memory(e)
            })?
        };

        Ok(results)
    }
}

/// Default number of recent messages to include from canonical session.
const DEFAULT_CANONICAL_WINDOW: usize = 50;

/// Default compaction threshold: when message count exceeds this, compact older messages.
const DEFAULT_COMPACTION_THRESHOLD: usize = 100;

/// A canonical message tagged with its originating session id for chat-scoped filtering.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CanonicalEntry {
    pub message: Message,
    #[serde(default)]
    pub session_id: Option<SessionId>,
}

/// A canonical session stores persistent cross-channel context for an agent.
///
/// Unlike regular sessions (one per channel interaction), there is one canonical
/// session per agent. All channels contribute to it, so what a user tells an agent
/// on Telegram is remembered on Discord.
#[derive(Debug, Clone)]
pub struct CanonicalSession {
    /// The agent this session belongs to.
    pub agent_id: AgentId,
    /// Full message history (post-compaction window), tagged by originating session.
    pub messages: Vec<CanonicalEntry>,
    /// Index marking how far compaction has processed.
    pub compaction_cursor: usize,
    /// Summary of compacted (older) messages.
    pub compacted_summary: Option<String>,
    /// The session whose own history produced `compacted_summary` (#6225).
    ///
    /// The canonical row is agent-scoped and outlives any individual
    /// session, but the dashboard banner must only surface the summary on
    /// the session that was actually compacted. `None` means "owned by no
    /// specific session" — legacy rows written before this column existed,
    /// or an agent that has never compacted; the read path keeps the banner
    /// hidden in that case.
    pub compacted_summary_session_id: Option<SessionId>,
    /// Last update time.
    pub updated_at: String,
}

impl SessionStore {
    /// Load the canonical session for an agent, creating one if it doesn't exist.
    pub fn load_canonical(&self, agent_id: AgentId) -> LibreFangResult<CanonicalSession> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        load_canonical_in_tx(&conn, agent_id)
    }

    /// Append new messages to the canonical session and compact if over threshold.
    ///
    /// Compaction summarizes old messages into a text summary and trims the
    /// message list. The `compaction_threshold` controls when this happens
    /// (default: 100 messages).
    pub fn append_canonical(
        &self,
        agent_id: AgentId,
        new_messages: &[Message],
        compaction_threshold: Option<usize>,
        session_id: Option<SessionId>,
    ) -> LibreFangResult<CanonicalSession> {
        // Hold the connection lock across the entire read-modify-write so concurrent
        // sessions of the same agent cannot lose each other's appended messages
        // (canonical_sessions is keyed by agent_id and stored as a single blob).
        // BEGIN IMMEDIATE escalates to a write lock at the SQLite layer too, so
        // any future cross-process caller is also serialized.
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;

        let mut canonical = load_canonical_in_tx(&tx, agent_id)?;
        canonical
            .messages
            .extend(new_messages.iter().cloned().map(|message| CanonicalEntry {
                message,
                session_id,
            }));

        let threshold = compaction_threshold.unwrap_or(DEFAULT_COMPACTION_THRESHOLD);

        // Compact if over threshold
        if canonical.messages.len() > threshold {
            let keep_count = DEFAULT_CANONICAL_WINDOW;
            let to_compact = canonical.messages.len().saturating_sub(keep_count);
            if to_compact > canonical.compaction_cursor {
                // Build a summary from the messages being compacted, but fold in ONLY the triggering session's own entries (plus legacy untagged ones), mirroring the read-path session filter in `canonical_context`.
                // The compacted_summary is agent-scoped (one row per agent) yet stamped with a single owning session, so if the fold included other sessions' content the read gate — which keys only on the owner stamp, not the content — would hand user A's private text to user B on a multi-user agent (#6493).
                // Restricting the content to the owner keeps the stamp honest.
                // Other sessions' trimmed messages go into their own sessions' summaries instead, further down.
                let compacting = &canonical.messages[canonical.compaction_cursor..to_compact];
                // Carry forward this session's own earlier summary, never another
                // session's (that would re-introduce the cross-session content the
                // fold filter below removes). When another conversation compacted
                // last and holds the canonical slot, this session's summary lives
                // only in its mirror; starting from nothing there would overwrite
                // the mirror with the new batch alone and lose everything compacted
                // before (#8645 follow-up).
                let existing = if canonical.compacted_summary_session_id == session_id {
                    canonical.compacted_summary.clone()
                } else {
                    match session_id {
                        Some(sid) => read_compaction_mirror_in_tx(
                            &tx,
                            &agent_id.0.to_string(),
                            &sid.0.to_string(),
                        )?,
                        None => None,
                    }
                };
                // Skip entries owned by a different session; an untagged (legacy) entry has no owner and folds into any session.
                let own_summary = fold_compacted_messages(
                    existing,
                    compacting
                        .iter()
                        .filter(|entry| match (&entry.session_id, &session_id) {
                            (Some(got), Some(want)) => got == want,
                            _ => true,
                        })
                        .map(|entry| &entry.message),
                );
                // The entries of other sessions leave the shared window here too.
                // Fold each session's share into that session's own summary, so a conversation does not lose compacted history because a different conversation crossed the threshold.
                // Only tagged entries have another owner: untagged (legacy) ones already went into the caller's fold above, and a caller with no session (agent-wide compaction) folded everything into the agent-wide summary, so there is nothing left to route.
                let mut others: Vec<(SessionId, Vec<&Message>)> = Vec::new();
                if let Some(caller) = session_id {
                    for entry in compacting {
                        let Some(owner) = entry.session_id.filter(|owner| *owner != caller) else {
                            continue;
                        };
                        match others.iter_mut().find(|(sid, _)| *sid == owner) {
                            Some((_, messages)) => messages.push(&entry.message),
                            None => others.push((owner, vec![&entry.message])),
                        }
                    }
                }
                let mut other_summaries: Vec<(SessionId, String)> = Vec::new();
                for (owner, messages) in others {
                    // Same carry-forward rule as the caller's: the canonical summary while that session still holds the slot, otherwise its mirror.
                    let existing = if canonical.compacted_summary_session_id == Some(owner) {
                        canonical.compacted_summary.clone()
                    } else {
                        read_compaction_mirror_in_tx(
                            &tx,
                            &agent_id.0.to_string(),
                            &owner.0.to_string(),
                        )?
                    };
                    if let Some(summary) = fold_compacted_messages(existing, messages.into_iter()) {
                        other_summaries.push((owner, summary));
                    }
                }
                // Only (re)write the summary when this session actually
                // contributed content. If the compacted batch held no entry
                // owned by the triggering session (e.g. another session crossed
                // the threshold while this one's messages were all still in the
                // window), leave the existing summary and its owner stamp
                // untouched rather than stamping an empty summary onto this
                // session. The message trim below still runs unconditionally so
                // the canonical blob cannot grow without bound.
                if let Some(full_summary) = own_summary {
                    canonical.compacted_summary = Some(full_summary);
                    // #6225: stamp the session that triggered this compaction so
                    // the read path only surfaces the banner on that session.
                    canonical.compacted_summary_session_id = session_id;
                }
                for (owner, summary) in other_summaries {
                    // A session that still holds the canonical slot (the caller contributed nothing) gets its canonical summary updated in place, owner stamp unchanged.
                    // The read path prefers that row and its next compaction carries it forward, so updating only the mirror would drop the folded content again.
                    if canonical.compacted_summary_session_id == Some(owner) {
                        canonical.compacted_summary = Some(summary.clone());
                    }
                    write_compaction_mirror_in_tx(
                        &tx,
                        &agent_id.0.to_string(),
                        &owner.0.to_string(),
                        Some(&summary),
                    )?;
                }
                canonical.compaction_cursor = to_compact;
                // Trim messages: keep only the recent window
                canonical.messages = canonical.messages.split_off(to_compact);
                canonical.compaction_cursor = 0; // reset cursor since we trimmed
            }
        }

        // The threshold path compacts without going through `store_llm_summary`, and it is the path production turns actually take, so the per-session copy belongs here too — in the same transaction that moves the canonical row (#8645).
        // Here only this session's own mirror is written from the canonical row; another conversation's mirror is never replaced by this session's summary, and only gains that conversation's own trimmed messages in the fold above.
        //
        // Unlike `store_llm_summary`'s best-effort mirror, a failure here aborts the append:
        // both writes share this transaction, and a turn that moved the summary without its
        // copy is exactly the state this fixes. Most turns compact nothing, so the helper
        // compares before it writes and leaves an up-to-date mirror alone.
        if let Some(sid) = session_id {
            if canonical.compacted_summary_session_id == Some(sid) {
                write_compaction_mirror_in_tx(
                    &tx,
                    &agent_id.0.to_string(),
                    &sid.0.to_string(),
                    canonical.compacted_summary.as_deref(),
                )?;
            }
        }
        canonical.updated_at = Utc::now().to_rfc3339();
        save_canonical_in_tx(&tx, &canonical)?;
        tx.commit().map_err(LibreFangError::memory)?;
        Ok(canonical)
    }

    /// Get recent messages from canonical session for context injection.
    ///
    /// Returns up to `window_size` recent messages (default 50), plus
    /// the compacted summary if available.
    pub fn canonical_context(
        &self,
        agent_id: AgentId,
        session_id: Option<SessionId>,
        window_size: Option<usize>,
    ) -> LibreFangResult<(Option<String>, Vec<Message>)> {
        let canonical = self.load_canonical(agent_id)?;
        let window = window_size.unwrap_or(DEFAULT_CANONICAL_WINDOW);
        // Filter by session_id: include matching entries and untagged (legacy) entries.
        let filtered: Vec<Message> = canonical
            .messages
            .iter()
            .filter(|e| match (&session_id, &e.session_id) {
                (Some(want), Some(got)) => want == got,
                (Some(_), None) => true,
                (None, _) => true,
            })
            .map(|e| e.message.clone())
            .collect();
        let start = filtered.len().saturating_sub(window);
        let recent = filtered[start..].to_vec();
        // Gate the compacted summary by its owning session, mirroring MemorySubstrate::compacted_summary_for_session (#6225).
        // The summary is agent-scoped (one row per agent, keyed by agent_id) but is built from one session's history, so returning it unconditionally on a caller that named a *different* session injects that session's content into another's prompt — a cross-user leak on a multi-user agent (#6493).
        // When a specific session is requested, surface the summary only if it is the one that owns it; a legacy row with no recorded owner, or a caller that requested no particular session (None, e.g. a full agent-wide read), keeps the prior behaviour.
        let summary = match (&session_id, &canonical.compacted_summary_session_id) {
            (Some(want), Some(owner)) if owner != want => None,
            _ => canonical.compacted_summary.clone(),
        };
        Ok((summary, recent))
    }
}

/// Fold compacted messages into a heuristic summary, after `existing`, in the threshold path's format: one `Role: text` line per message, each message cut at 200 bytes, the whole kept to its last ~4000 bytes.
///
/// Returns `None` when none of `messages` has text, so a caller can tell "nothing new to fold" from a summary that changed and leave the stored one, and its owner stamp, untouched.
fn fold_compacted_messages<'a>(
    existing: Option<String>,
    messages: impl Iterator<Item = &'a Message>,
) -> Option<String> {
    let mut summary_parts: Vec<String> = Vec::new();
    if let Some(existing) = existing.filter(|text| !text.trim().is_empty()) {
        summary_parts.push(existing);
    }
    let carried = summary_parts.len();
    for msg in messages {
        let role = match msg.role {
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::System => "System",
        };
        let text = msg.content.text_content();
        if !text.is_empty() {
            // Truncate individual messages in summary to keep it compact (UTF-8 safe)
            let truncated = if text.len() > 200 {
                format!("{}...", librefang_types::truncate_str(&text, 200))
            } else {
                text
            };
            summary_parts.push(format!("{role}: {truncated}"));
        }
    }
    if summary_parts.len() == carried {
        return None;
    }
    // Keep summary under ~4000 chars (UTF-8 safe)
    let mut full_summary = summary_parts.join("\n");
    if full_summary.len() > 4000 {
        let start = full_summary.len() - 4000;
        // Find the next char boundary at or after `start`
        let safe_start = (start..full_summary.len())
            .find(|&i| full_summary.is_char_boundary(i))
            .unwrap_or(full_summary.len());
        full_summary = full_summary[safe_start..].to_string();
    }
    Some(full_summary)
}

/// Remove `session_id`'s row from `sessions_fts`.
///
/// `session_id` is `UNINDEXED` in the FTS5 table and FTS5 has no secondary index, so `WHERE session_id = ?` scans the whole index.
/// The row is addressed by the rowid `sessions_fts_map` recorded for it instead (v64), and the `session_id` check on that one row makes a stale mapping harmless.
/// The scan remains as the fallback when the mapped row is gone, so drift is repaired rather than leaving a second searchable row behind.
/// With no mapping at all the scan runs only when `scan_if_unmapped` is set; `save_session` clears it for a session it is creating, which has no FTS row to find, so a fresh session (every `session_mode = "new"` cron fire) does not pay a full-index scan either.
fn delete_session_fts_row(
    conn: &Connection,
    session_id: &str,
    scan_if_unmapped: bool,
) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let mapped: Option<i64> = conn
        .query_row(
            "SELECT fts_rowid FROM sessions_fts_map WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .optional()?;
    let removed = match mapped {
        Some(rowid) => conn.execute(
            "DELETE FROM sessions_fts WHERE rowid = ?1 AND session_id = ?2",
            rusqlite::params![rowid, session_id],
        )?,
        None if !scan_if_unmapped => return Ok(()),
        None => 0,
    };
    if removed == 0 {
        conn.execute(
            "DELETE FROM sessions_fts WHERE session_id = ?1",
            [session_id],
        )?;
    }
    Ok(())
}

/// Delete every compaction mirror of one agent inside a write transaction (#8645).
///
/// A half-open range, not `LIKE '<prefix>%'`: in SQLite `_` matches any character and LIKE is
/// ASCII-case-insensitive, so it would also sweep agent keys such as `compaction-summary-notes`
/// or `COMPACTION_SUMMARY_x`, which the tool boundary (a case-sensitive `starts_with`) never
/// reserved (#8645 review).
fn delete_compaction_mirrors_in_tx(conn: &Connection, agent_id: &str) -> LibreFangResult<()> {
    conn.execute(
        "DELETE FROM kv_store WHERE agent_id = ?1 AND key >= ?2 AND key < ?3",
        rusqlite::params![
            agent_id,
            COMPACTION_SUMMARY_KEY_PREFIX,
            format!("{COMPACTION_SUMMARY_KEY_PREFIX}\u{10FFFF}")
        ],
    )
    .map_err(LibreFangError::memory)?;
    Ok(())
}

/// Read the compaction mirror of one session inside a transaction (#8645).
///
/// The value is JSON, as `StructuredStore::set` writes it; anything but a string is treated as
/// no mirror, matching `MemorySubstrate::per_session_summary` on the read path.
fn read_compaction_mirror_in_tx(
    conn: &Connection,
    agent_id: &str,
    session_id: &str,
) -> LibreFangResult<Option<String>> {
    use rusqlite::OptionalExtension;
    let blob: Option<Vec<u8>> = conn
        .query_row(
            "SELECT value FROM kv_store WHERE agent_id = ?1 AND key = ?2",
            rusqlite::params![
                agent_id,
                format!("{COMPACTION_SUMMARY_KEY_PREFIX}{session_id}")
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(LibreFangError::memory)?;
    let Some(blob) = blob else {
        return Ok(None);
    };
    let value: serde_json::Value =
        serde_json::from_slice(&blob).map_err(LibreFangError::serialization)?;
    Ok(value.as_str().map(str::to_string))
}

/// Upsert — or clear — the compaction mirror of one session inside a write transaction (#8645).
///
/// `append_canonical` writes the canonical summary on the threshold path, which never reaches
/// `store_llm_summary`; without this the production path would leave the mirror absent (another
/// session's compaction took the canonical slot) or stale (an older LLM compaction survived).
/// The value is stored the way `StructuredStore::set` stores it — JSON bytes — so the read path
/// does not care which writer produced the row.
fn write_compaction_mirror_in_tx(
    conn: &Connection,
    agent_id: &str,
    session_id: &str,
    summary: Option<&str>,
) -> LibreFangResult<()> {
    let key = format!("{COMPACTION_SUMMARY_KEY_PREFIX}{session_id}");
    let Some(summary) = summary.filter(|text| !text.trim().is_empty()) else {
        conn.execute(
            "DELETE FROM kv_store WHERE agent_id = ?1 AND key = ?2",
            rusqlite::params![agent_id, key],
        )
        .map_err(LibreFangError::memory)?;
        return Ok(());
    };
    let (mirror, _) = truncate_summary_mirror(summary, MAX_SUMMARY_MIRROR_BYTES);
    let blob = serde_json::to_vec(&serde_json::Value::String(mirror))
        .map_err(LibreFangError::serialization)?;
    // An unchanged mirror is left alone, so a turn that compacted nothing costs one point read
    // rather than a rewrite that bumps `version` and `updated_at`. Comparing against the stored
    // row rather than against "did this turn compact" also backfills a mirror that is missing or
    // stale, e.g. a summary written before mirrors existed.
    use rusqlite::OptionalExtension;
    let stored: Option<Vec<u8>> = conn
        .query_row(
            "SELECT value FROM kv_store WHERE agent_id = ?1 AND key = ?2",
            rusqlite::params![agent_id, key],
            |row| row.get(0),
        )
        .optional()
        .map_err(LibreFangError::memory)?;
    if stored.as_deref() == Some(blob.as_slice()) {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO kv_store (agent_id, key, value, version, updated_at) VALUES (?1, ?2, ?3, 1, ?4)
         ON CONFLICT(agent_id, key) DO UPDATE SET value = ?3, version = version + 1, updated_at = ?4",
        rusqlite::params![agent_id, key, blob, Utc::now().to_rfc3339()],
    )
    .map_err(LibreFangError::memory)?;
    Ok(())
}

/// Remove the rows that describe one session outside the session tables (#8645 review).
///
/// `kv_store` holds the per-session compaction mirror and `canonical_sessions` may hold an
/// agent-scoped summary owned by this session. Both outlive the `sessions` row and are read by
/// the next turn that lands on the same deterministic sid, so every deletion primitive — reset,
/// delete, retention prune — has to drop them in the same transaction as the row.
fn forget_session_summaries_in_tx(
    conn: &Connection,
    agent_id: &str,
    session_id: &str,
) -> LibreFangResult<()> {
    conn.execute(
        "DELETE FROM kv_store WHERE agent_id = ?1 AND key = ?2",
        rusqlite::params![
            agent_id,
            format!("{COMPACTION_SUMMARY_KEY_PREFIX}{session_id}")
        ],
    )
    .map_err(LibreFangError::memory)?;
    conn.execute(
        "UPDATE canonical_sessions SET compacted_summary = NULL, \
         compacted_summary_session_id = NULL WHERE agent_id = ?1 \
         AND compacted_summary_session_id = ?2",
        rusqlite::params![agent_id, session_id],
    )
    .map_err(LibreFangError::memory)?;
    Ok(())
}

/// Load a canonical session using an already-acquired connection (e.g. inside a transaction).
fn load_canonical_in_tx(conn: &Connection, agent_id: AgentId) -> LibreFangResult<CanonicalSession> {
    let mut stmt = conn
        .prepare(
            "SELECT messages, compaction_cursor, compacted_summary, \
             compacted_summary_session_id, updated_at \
             FROM canonical_sessions WHERE agent_id = ?1",
        )
        .map_err(LibreFangError::memory)?;

    let result = stmt.query_row(rusqlite::params![agent_id.0.to_string()], |row| {
        let messages_blob: Vec<u8> = row.get(0)?;
        let cursor: i64 = row.get(1)?;
        let summary: Option<String> = row.get(2)?;
        let summary_session_id: Option<String> = row.get(3)?;
        let updated_at: String = row.get(4)?;
        Ok((
            messages_blob,
            cursor,
            summary,
            summary_session_id,
            updated_at,
        ))
    });

    match result {
        Ok((messages_blob, cursor, summary, summary_session_id, updated_at)) => {
            // Try new format (tagged entries); fall back to legacy Vec<Message> for pre-fix rows.
            let messages: Vec<CanonicalEntry> =
                match rmp_serde::from_slice::<Vec<CanonicalEntry>>(&messages_blob) {
                    Ok(entries) => entries,
                    Err(_) => {
                        let legacy: Vec<Message> = rmp_serde::from_slice(&messages_blob)
                            .map_err(LibreFangError::serialization)?;
                        legacy
                            .into_iter()
                            .map(|message| CanonicalEntry {
                                message,
                                session_id: None,
                            })
                            .collect()
                    }
                };
            // Parse the owning-session id; a malformed value (should not
            // happen) degrades safely to None — the banner stays hidden
            // rather than erroring the whole session load.
            let compacted_summary_session_id = summary_session_id
                .and_then(|s| uuid::Uuid::parse_str(&s).ok())
                .map(SessionId);
            Ok(CanonicalSession {
                agent_id,
                messages,
                compaction_cursor: cursor as usize,
                compacted_summary: summary,
                compacted_summary_session_id,
                updated_at,
            })
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            let now = Utc::now().to_rfc3339();
            Ok(CanonicalSession {
                agent_id,
                messages: Vec::new(),
                compaction_cursor: 0,
                compacted_summary: None,
                compacted_summary_session_id: None,
                updated_at: now,
            })
        }
        Err(e) => Err(LibreFangError::memory(e)),
    }
}

/// Persist a canonical session using an already-acquired connection.
fn save_canonical_in_tx(conn: &Connection, canonical: &CanonicalSession) -> LibreFangResult<()> {
    let messages_blob =
        rmp_serde::to_vec(&canonical.messages).map_err(LibreFangError::serialization)?;
    conn.execute(
        "INSERT INTO canonical_sessions (agent_id, messages, compaction_cursor, compacted_summary, compacted_summary_session_id, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(agent_id) DO UPDATE SET messages = ?2, compaction_cursor = ?3, compacted_summary = ?4, compacted_summary_session_id = ?5, updated_at = ?6",
        rusqlite::params![
            canonical.agent_id.0.to_string(),
            messages_blob,
            canonical.compaction_cursor as i64,
            canonical.compacted_summary,
            canonical
                .compacted_summary_session_id
                .map(|s| s.0.to_string()),
            canonical.updated_at,
        ],
    )
    .map_err(LibreFangError::memory)?;
    Ok(())
}

/// A single JSONL line in the session mirror file.
#[derive(serde::Serialize)]
struct JsonlLine {
    timestamp: String,
    role: String,
    content: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_use: Option<serde_json::Value>,
}

impl SessionStore {
    /// Write a human-readable JSONL mirror of a session to disk.
    ///
    /// Best-effort: errors are returned but should be logged and never
    /// affect the primary SQLite store.
    pub fn write_jsonl_mirror(
        &self,
        session: &Session,
        sessions_dir: &Path,
    ) -> Result<(), std::io::Error> {
        std::fs::create_dir_all(sessions_dir)?;
        let path = sessions_dir.join(format!("{}.jsonl", session.id.0));
        // serde_json emits every token fragment as its own `write`, so an unbuffered file turns one mirror pass into tens of thousands of syscalls on a long session.
        let mut file = std::io::BufWriter::new(std::fs::File::create(&path)?);
        let now = Utc::now().to_rfc3339();

        for msg in &session.messages {
            let role_str = match msg.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::System => "system",
            };

            let mut text_parts: Vec<String> = Vec::new();
            let mut tool_parts: Vec<serde_json::Value> = Vec::new();

            match &msg.content {
                MessageContent::Text(t) => {
                    text_parts.push(t.clone());
                }
                MessageContent::Blocks(blocks) => {
                    for block in blocks {
                        match block {
                            ContentBlock::Text { text, .. } => {
                                text_parts.push(text.clone());
                            }
                            ContentBlock::ToolUse {
                                id, name, input, ..
                            } => {
                                tool_parts.push(serde_json::json!({
                                    "type": "tool_use",
                                    "id": id,
                                    "name": name,
                                    "input": input,
                                }));
                            }
                            ContentBlock::ToolResult {
                                tool_use_id,
                                tool_name: _,
                                content,
                                is_error,
                                ..
                            } => {
                                tool_parts.push(serde_json::json!({
                                    "type": "tool_result",
                                    "tool_use_id": tool_use_id,
                                    "content": content,
                                    "is_error": is_error,
                                }));
                            }
                            ContentBlock::Image { media_type, .. }
                            | ContentBlock::ImageFile { media_type, .. } => {
                                text_parts.push(format!("[image: {media_type}]"));
                            }
                            ContentBlock::Thinking { thinking, .. } => {
                                text_parts.push(format!(
                                    "[thinking: {}]",
                                    librefang_types::truncate_str(thinking, 200)
                                ));
                            }
                            ContentBlock::Unknown => {}
                        }
                    }
                }
            }

            let line = JsonlLine {
                timestamp: now.clone(),
                role: role_str.to_string(),
                content: serde_json::Value::String(text_parts.join("\n")),
                tool_use: if tool_parts.is_empty() {
                    None
                } else {
                    Some(serde_json::Value::Array(tool_parts))
                },
            };

            serde_json::to_writer(&mut file, &line).map_err(std::io::Error::other)?;
            file.write_all(b"\n")?;
        }

        // Flush explicitly: `BufWriter`'s drop swallows a failed final write, and this function's contract is to report I/O errors.
        file.flush()?;
        Ok(())
    }
}

/// Run every session-store DELETE for an agent inside the caller's
/// transaction. Both `sessions` and `sessions_fts` MUST be cleared
/// together — `search_sessions` reads from `sessions_fts` without
/// joining `sessions`, so an orphan FTS row leaves the deleted agent's
/// content searchable (a privacy regression, see #3501). Both are listed
/// under [`AgentTableGroup::Session`] in
/// [`AGENT_SCOPED_TABLES`](crate::agent_tables::AGENT_SCOPED_TABLES), which
/// is where the pair is kept together.
///
/// Shared by [`SessionStore::delete_agent_sessions`] and
/// [`crate::substrate::MemorySubstrate::remove_agent`] so the cascade
/// stays consistent across both entry points.
///
/// Returns the content hashes of the deleted artifact rows, whose blobs the caller reclaims after the commit.
pub(crate) fn execute_session_agent_deletes(
    tx: &rusqlite::Transaction<'_>,
    agent_id: &str,
) -> LibreFangResult<std::collections::HashSet<String>> {
    // `artifacts` is keyed by session rather than agent, so the generic per-agent delete below cannot reach it.
    let artifact_hashes = crate::artifact_store::delete_session_rows_in_tx(
        tx,
        "SELECT id FROM sessions WHERE agent_id = ?1",
        rusqlite::params![agent_id],
    )?;
    execute_agent_deletes(tx, agent_id, AgentTableGroup::Session)?;
    Ok(artifact_hashes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration::run_migrations;

    fn setup() -> SessionStore {
        let manager = r2d2_sqlite::SqliteConnectionManager::memory();
        let pool = r2d2::Pool::builder().max_size(1).build(manager).unwrap();
        run_migrations(&pool.get().unwrap()).unwrap();
        SessionStore::new(pool)
    }

    #[test]
    fn test_create_and_load_session() {
        let store = setup();
        let agent_id = AgentId::new();
        let session = store.create_session(agent_id).unwrap();

        let loaded = store.get_session(session.id).unwrap().unwrap();
        assert_eq!(loaded.agent_id, agent_id);
        assert!(loaded.messages.is_empty());
    }

    #[test]
    fn test_save_and_load_with_messages() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();
        session.messages.push(Message::user("Hello"));
        session.messages.push(Message::assistant("Hi there!"));
        store.save_session(&session).unwrap();

        let loaded = store.get_session(session.id).unwrap().unwrap();
        assert_eq!(loaded.messages.len(), 2);
    }

    #[test]
    fn test_get_missing_session() {
        let store = setup();
        let result = store.get_session(SessionId::new()).unwrap();
        assert!(result.is_none());
    }

    /// `ensure_session` materializes a row for a not-yet-used derived session
    /// id, and a second call must leave the row — and any per-session pin on
    /// it — untouched (#8591).
    #[test]
    fn ensure_session_materializes_once_and_preserves_the_pin() {
        let store = setup();
        let agent_id = AgentId::new();
        let session_id = SessionId::new();

        assert!(store.get_session(session_id).unwrap().is_none());
        store.ensure_session(agent_id, session_id).unwrap();

        let row = store
            .get_session(session_id)
            .unwrap()
            .expect("ensure_session must create the row");
        assert_eq!(row.agent_id, agent_id);
        assert!(row.messages.is_empty());
        assert!(row.reasoning_effort.is_none());

        // A pin written after the materialization survives a repeat
        // `ensure_session` (the early-return path must not touch the row).
        store
            .set_session_reasoning_effort(session_id, Some("high"))
            .unwrap();
        store.ensure_session(agent_id, session_id).unwrap();
        assert_eq!(
            store
                .get_session(session_id)
                .unwrap()
                .unwrap()
                .reasoning_effort
                .as_deref(),
            Some("high"),
        );
    }

    /// Pins that the insert path does not touch a row that already exists.
    ///
    /// The row is populated first (history, generation, peer, FTS content),
    /// then `ensure_session` runs against it. Every one of those columns must
    /// survive, and the FTS row must still be searchable rather than replaced
    /// by the empty placeholder.
    ///
    /// This is the documented intent, not a discriminating regression: the
    /// old shape started with a `get_session` early return, so it also passed
    /// here — the wiping required the row to appear between that check and
    /// `save_session`, which a single thread cannot reproduce. The old/new
    /// gap that *is* deterministic is the orphan-FTS case pinned by
    /// `ensure_session_sweeps_an_orphaned_fts_row` below.
    #[test]
    fn ensure_session_never_clobbers_an_existing_session_row() {
        let store = setup();
        let agent_id = AgentId::new();
        let session_id = SessionId::new();
        store.ensure_session(agent_id, session_id).unwrap();

        // Populate the row the way a first turn does.
        let mut session = store.get_session(session_id).unwrap().unwrap();
        session.push_message(Message::user("first turn secret"));
        session.push_message(Message::assistant("reply"));
        session.mark_messages_mutated();
        session.peer_id = Some("telegram:12345".to_string());
        let generation = session.messages_generation;
        store.save_session(&session).unwrap();

        // The racing materialization: must find the row and leave it alone.
        store.ensure_session(agent_id, session_id).unwrap();

        let row = store
            .get_session(session_id)
            .unwrap()
            .expect("the racing call must not delete the row");
        assert_eq!(
            row.messages.len(),
            2,
            "history written by the winning turn must survive"
        );
        assert_eq!(
            row.messages[0].content.text_content(),
            session.messages[0].content.text_content()
        );
        assert_eq!(
            row.messages_generation, generation,
            "messages_generation must survive"
        );
        assert_eq!(
            row.peer_id.as_deref(),
            Some("telegram:12345"),
            "peer_id must survive"
        );
        let listed = store.list_sessions().unwrap();
        let listed_row = listed
            .iter()
            .find(|s| s["session_id"] == session_id.0.to_string())
            .expect("session must be listed");
        assert_eq!(
            listed_row["message_count"].as_u64(),
            Some(2),
            "the denormalised message_count must survive"
        );

        // The FTS row must still carry the history too: a placeholder
        // replacing it would silently drop the session from search.
        let hits = store.search_sessions("secret", None).unwrap();
        assert_eq!(
            hits.len(),
            1,
            "the racing call must not overwrite the FTS row: {hits:?}"
        );
        assert_eq!(hits[0].session_id, session_id.0.to_string());
    }

    /// A materialized row is immediately visible to the FTS index (the
    /// placeholder-row invariant `save_session` maintains), and repeating the
    /// call neither duplicates that row nor rewrites the session.
    #[test]
    fn ensure_session_indexes_once_and_is_idempotent() {
        let store = setup();
        let agent_id = AgentId::new();
        let session_id = SessionId::new();

        store.ensure_session(agent_id, session_id).unwrap();
        store.ensure_session(agent_id, session_id).unwrap();

        let conn = store.pool.get().unwrap();
        let (fts_rows, map_rows): (i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM sessions_fts WHERE session_id = ?1),
                        (SELECT COUNT(*) FROM sessions_fts_map WHERE session_id = ?1)",
                [session_id.0.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(fts_rows, 1, "exactly one FTS row per session");
        assert_eq!(map_rows, 1, "exactly one rowid mapping per session");
        drop(conn);
        assert_eq!(store.count_sessions().unwrap(), 1);
    }

    /// The deterministic old/new gap: an FTS row for the id survives while the
    /// `sessions` row (and, as a pre-v64 writer could leave it, its rowid
    /// mapping) is gone.
    ///
    /// The old body called `save_session` for this state. That function
    /// computes `session_existed` from the *sessions* table, sees `false`, and
    /// skips its unmapped-FTS fallback scan — so it inserted a second index
    /// row and left the orphan in place. The insert-only body sweeps by id on
    /// every row it creates, so the orphan is replaced by the placeholder.
    /// Red on the old body: `fts_rows` was 2; green here: 1.
    #[test]
    fn ensure_session_sweeps_an_orphaned_fts_row() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();
        let session_id = session.id;
        let sid = session_id.0.to_string();
        session.push_message(Message::user("orphan secret"));
        store.save_session(&session).unwrap();

        // Reproduce the partial state: sessions row and rowid mapping gone,
        // the content-bearing FTS row left behind (and still searchable —
        // `search_sessions` does not join `sessions`).
        {
            let conn = store.pool.get().unwrap();
            conn.execute("DELETE FROM sessions WHERE id = ?1", [&sid])
                .unwrap();
            conn.execute("DELETE FROM sessions_fts_map WHERE session_id = ?1", [&sid])
                .unwrap();
            let orphaned: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sessions_fts WHERE session_id = ?1",
                    [&sid],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(orphaned, 1, "pre-condition: one orphaned FTS row");
        }
        assert_eq!(
            store.search_sessions("secret", None).unwrap().len(),
            1,
            "pre-condition: the orphan is still searchable"
        );

        store.ensure_session(agent_id, session_id).unwrap();

        let conn = store.pool.get().unwrap();
        let (session_rows, fts_rows, map_rows): (i64, i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM sessions WHERE id = ?1),
                        (SELECT COUNT(*) FROM sessions_fts WHERE session_id = ?1),
                        (SELECT COUNT(*) FROM sessions_fts_map WHERE session_id = ?1)",
                [&sid],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(session_rows, 1);
        assert_eq!(
            fts_rows, 1,
            "the orphaned FTS row must be swept, not duplicated"
        );
        assert_eq!(map_rows, 1, "the fresh row must be mapped");
        drop(conn);

        // The orphan's content must be gone with it, not left as a second hit
        // pointing at an id whose row is now empty.
        assert!(
            store.search_sessions("secret", None).unwrap().is_empty(),
            "the orphan's content must not survive the sweep"
        );
    }

    /// The race the insert-only statement exists for: several connections
    /// materialize the same `(agent, session)` at once against a file-backed
    /// pool. Every call must return `Ok`, and the transaction must leave
    /// exactly one session row, one FTS row, and one rowid mapping.
    ///
    /// This is the shape that exposed the primitive, not a red/green test:
    /// the old read-then-write also usually finished with one row because its
    /// `save_session` upsert serialised on the write lock — what it could lose
    /// was the *content* of a turn that committed in between, which needs a
    /// writer interleaved at a specific point. The barrier only forces the
    /// materializations to collide.
    #[test]
    fn ensure_session_is_safe_under_concurrent_first_calls() {
        use std::sync::{Arc, Barrier};

        const THREADS: usize = 8;

        let dir = tempfile::tempdir().unwrap();
        let manager = r2d2_sqlite::SqliteConnectionManager::file(dir.path().join("sessions.db"))
            .with_init(|c| c.execute_batch(crate::substrate::DEFAULT_CONNECTION_PRAGMAS));
        let pool = r2d2::Pool::builder()
            .max_size(THREADS as u32)
            .build(manager)
            .unwrap();
        run_migrations(&pool.get().unwrap()).unwrap();
        let store = Arc::new(SessionStore::new(pool));

        let agent_id = AgentId::new();
        let session_id = SessionId::new();
        let barrier = Arc::new(Barrier::new(THREADS));
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let store = Arc::clone(&store);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    store.ensure_session(agent_id, session_id)
                })
            })
            .collect();
        for handle in handles {
            handle
                .join()
                .expect("worker panicked")
                .expect("every concurrent ensure_session must succeed");
        }

        let sid = session_id.0.to_string();
        let conn = store.pool.get().unwrap();
        let (session_rows, fts_rows, map_rows): (i64, i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM sessions WHERE id = ?1),
                        (SELECT COUNT(*) FROM sessions_fts WHERE session_id = ?1),
                        (SELECT COUNT(*) FROM sessions_fts_map WHERE session_id = ?1)",
                [&sid],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(session_rows, 1, "exactly one sessions row");
        assert_eq!(fts_rows, 1, "exactly one FTS row");
        assert_eq!(map_rows, 1, "exactly one rowid mapping");
        drop(conn);

        let row = store.get_session(session_id).unwrap().unwrap();
        assert_eq!(row.agent_id, agent_id);
        assert!(row.messages.is_empty());
    }

    /// `reset_session` (`/new`) deletes the old session while the previous reset's detached summary write can still hold the write lock on another connection.
    /// The delete reads before it writes, so as a deferred transaction it failed the read-to-write upgrade with "FTS delete failed: database is locked" in microseconds instead of waiting under `busy_timeout`; Windows CI hit exactly that in `session_reset_scope_test`.
    #[test]
    fn delete_session_only_waits_for_a_concurrent_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let store = SessionStore::new(crate::test_support::file_backed_pool(&path));
        let session = store.create_session(AgentId::new()).unwrap();

        let holder =
            crate::test_support::hold_write_lock(&path, std::time::Duration::from_millis(300));
        store.delete_session_only(session.id).expect(
            "delete_session_only must wait for the other writer, not fail with database is locked",
        );
        holder.join().unwrap();

        assert!(store.get_session(session.id).unwrap().is_none());
    }

    /// The cascading dashboard delete has the same read-first shape: its first statement is the `doomed` descendant CTE.
    #[test]
    fn delete_session_waits_for_a_concurrent_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let store = SessionStore::new(crate::test_support::file_backed_pool(&path));
        let session = store.create_session(AgentId::new()).unwrap();

        let holder =
            crate::test_support::hold_write_lock(&path, std::time::Duration::from_millis(300));
        let deleted = store.delete_session(session.id).expect(
            "delete_session must wait for the other writer, not fail with database is locked",
        );
        holder.join().unwrap();

        assert_eq!(deleted, vec![session.id]);
        assert!(store.get_session(session.id).unwrap().is_none());
    }

    #[test]
    fn messages_generation_round_trips_across_reload_5138() {
        // #5138: the generation counter must survive a save/load cycle
        // so the runtime's repair-skip optimisation does not pay a full
        // repair pass on every cold load.
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();
        session.push_message(Message::user("a"));
        session.push_message(Message::assistant("b"));
        session.mark_messages_mutated();
        let gen_before = session.messages_generation;
        assert!(gen_before > 0, "counter should have advanced");
        store.save_session(&session).unwrap();

        // get_session
        let loaded = store.get_session(session.id).unwrap().unwrap();
        assert_eq!(
            loaded.messages_generation, gen_before,
            "messages_generation must persist (get_session)"
        );

        // get_session_with_created_at
        let (loaded2, _created) = store
            .get_session_with_created_at(session.id)
            .unwrap()
            .unwrap();
        assert_eq!(
            loaded2.messages_generation, gen_before,
            "messages_generation must persist (get_session_with_created_at)"
        );
    }

    #[test]
    fn test_delete_session() {
        let store = setup();
        let agent_id = AgentId::new();
        let session = store.create_session(agent_id).unwrap();
        let sid = session.id;
        assert!(store.get_session(sid).unwrap().is_some());
        store.delete_session(sid).unwrap();
        assert!(store.get_session(sid).unwrap().is_none());
    }

    #[test]
    fn test_delete_agent_sessions() {
        let store = setup();
        let agent_id = AgentId::new();
        let s1 = store.create_session(agent_id).unwrap();
        let s2 = store.create_session(agent_id).unwrap();
        assert!(store.get_session(s1.id).unwrap().is_some());
        assert!(store.get_session(s2.id).unwrap().is_some());
        store.delete_agent_sessions(agent_id).unwrap();
        assert!(store.get_session(s1.id).unwrap().is_none());
        assert!(store.get_session(s2.id).unwrap().is_none());
    }

    /// `delete_agent_sessions` must wipe `sessions_fts` in the same
    /// transaction as `sessions`. `search_sessions` reads from the FTS
    /// table without joining `sessions`, so any orphan FTS row remains
    /// searchable (and snippets leak content) after the owning agent
    /// is gone — a privacy regression, not a recoverable hygiene issue.
    #[test]
    fn test_delete_agent_sessions_clears_fts() {
        let store = setup();
        let agent_id = AgentId::new();

        // Seed a session whose content goes through the FTS index.
        let mut session = store.create_session(agent_id).unwrap();
        let needle = "thequickbrownfoxnonceabc123";
        session.messages.push(Message::user(needle));
        store.save_session(&session).unwrap();

        // FTS sees it.
        let pre = store.search_sessions(needle, Some(&agent_id)).unwrap();
        assert!(
            !pre.is_empty(),
            "FTS index must be populated by save_session"
        );

        store.delete_agent_sessions(agent_id).unwrap();

        // After cascade delete, the FTS index must NOT still return the
        // content. Pre-fix the FTS DELETE was best-effort outside the tx,
        // so a partial failure (or any out-of-tx race) could leave the
        // searchable orphan visible here.
        let post = store.search_sessions(needle, Some(&agent_id)).unwrap();
        assert!(
            post.is_empty(),
            "search_sessions must not return orphan FTS rows after delete_agent_sessions"
        );
    }

    #[test]
    fn test_canonical_load_creates_empty() {
        let store = setup();
        let agent_id = AgentId::new();
        let canonical = store.load_canonical(agent_id).unwrap();
        assert_eq!(canonical.agent_id, agent_id);
        assert!(canonical.messages.is_empty());
        assert!(canonical.compacted_summary.is_none());
        assert_eq!(canonical.compaction_cursor, 0);
    }

    #[test]
    fn test_canonical_append_and_load() {
        let store = setup();
        let agent_id = AgentId::new();

        // Append from "Telegram"
        let msgs1 = vec![
            Message::user("Hello from Telegram"),
            Message::assistant("Hi! I'm your agent."),
        ];
        store
            .append_canonical(agent_id, &msgs1, None, None)
            .unwrap();

        // Append from "Discord"
        let msgs2 = vec![
            Message::user("Now I'm on Discord"),
            Message::assistant("I remember you from Telegram!"),
        ];
        let canonical = store
            .append_canonical(agent_id, &msgs2, None, None)
            .unwrap();

        // Should have all 4 messages
        assert_eq!(canonical.messages.len(), 4);
    }

    #[test]
    fn test_canonical_context_window() {
        let store = setup();
        let agent_id = AgentId::new();

        // Add 10 messages
        let msgs: Vec<Message> = (0..10)
            .map(|i| Message::user(format!("Message {i}")))
            .collect();
        store.append_canonical(agent_id, &msgs, None, None).unwrap();

        // Request window of 3
        let (summary, recent) = store.canonical_context(agent_id, None, Some(3)).unwrap();
        assert_eq!(recent.len(), 3);
        assert!(summary.is_none()); // No compaction yet
    }

    #[test]
    fn test_canonical_compaction() {
        let store = setup();
        let agent_id = AgentId::new();

        // Add 120 messages (over the default 100 threshold)
        let msgs: Vec<Message> = (0..120)
            .map(|i| Message::user(format!("Message number {i} with some content")))
            .collect();
        let canonical = store
            .append_canonical(agent_id, &msgs, Some(100), None)
            .unwrap();

        // After compaction: should keep DEFAULT_CANONICAL_WINDOW (50) messages
        assert!(canonical.messages.len() <= 60); // some tolerance
        assert!(canonical.compacted_summary.is_some());
    }

    #[test]
    fn test_canonical_cross_channel_roundtrip() {
        let store = setup();
        let agent_id = AgentId::new();

        // Channel 1: user tells agent their name
        store
            .append_canonical(
                agent_id,
                &[
                    Message::user("My name is Jaber"),
                    Message::assistant("Nice to meet you, Jaber!"),
                ],
                None,
                None,
            )
            .unwrap();

        // Channel 2: different channel queries same agent
        let (summary, recent) = store.canonical_context(agent_id, None, None).unwrap();
        // The agent should have context about "Jaber" from the previous channel
        let all_text: String = recent.iter().map(|m| m.content.text_content()).collect();
        assert!(all_text.contains("Jaber"));
        assert!(summary.is_none()); // Only 2 messages, no compaction
    }

    #[test]
    fn test_canonical_context_session_scoped() {
        let store = setup();
        let agent_id = AgentId::new();
        let sid_a = SessionId::new();
        let sid_b = SessionId::new();

        store
            .append_canonical(
                agent_id,
                &[Message::user("from A-1"), Message::assistant("reply A-1")],
                None,
                Some(sid_a),
            )
            .unwrap();
        store
            .append_canonical(
                agent_id,
                &[Message::user("from B-1"), Message::assistant("reply B-1")],
                None,
                Some(sid_b),
            )
            .unwrap();

        let (_, recent_a) = store
            .canonical_context(agent_id, Some(sid_a), None)
            .unwrap();
        let text_a: String = recent_a.iter().map(|m| m.content.text_content()).collect();
        assert!(text_a.contains("A-1"));
        assert!(!text_a.contains("B-1"));

        let (_, recent_all) = store.canonical_context(agent_id, None, None).unwrap();
        assert_eq!(recent_all.len(), 4);
    }

    // #6493: the compacted summary is agent-scoped (one row per agent) but is built from a single session's history and stamped with that owning session.
    // canonical_context must surface it only to its owner, otherwise a multi-user agent leaks user A's summarized conversation into user B's prompt.
    // This mirrors the ownership check compacted_summary_for_session already applied to the dashboard banner path (#6225).
    #[test]
    fn test_canonical_context_summary_gated_by_owning_session() {
        let store = setup();
        let agent_id = AgentId::new();
        let sid_a = SessionId::new();
        let sid_b = SessionId::new();

        // User A's turn produced a compaction summary owned by session A.
        store
            .store_llm_summary(
                agent_id,
                "SECRET summary of user A's private conversation",
                vec![Message::user("A recent")],
                Some(sid_a),
            )
            .unwrap();

        // A different session (user B) must NOT receive A's summary.
        let (summary_b, _) = store
            .canonical_context(agent_id, Some(sid_b), None)
            .unwrap();
        assert_eq!(
            summary_b, None,
            "summary owned by session A must not leak into session B's context (#6493)"
        );

        // The owning session still gets its own summary.
        let (summary_a, _) = store
            .canonical_context(agent_id, Some(sid_a), None)
            .unwrap();
        assert_eq!(
            summary_a.as_deref(),
            Some("SECRET summary of user A's private conversation"),
            "the owning session must still receive its summary"
        );

        // A caller that requests no particular session (agent-wide read) keeps
        // the prior behaviour and still sees the summary.
        let (summary_none, _) = store.canonical_context(agent_id, None, None).unwrap();
        assert_eq!(
            summary_none.as_deref(),
            Some("SECRET summary of user A's private conversation"),
            "an unscoped (None) read is unchanged"
        );
    }

    // #6493: the DEFAULT heuristic compaction path (append_canonical, used when no LLM summary is configured) must not fold one session's message content into another session's summary.
    // The read gate keys only on the owner stamp, so if the heuristic summary that B's compaction stamps with owner=B contained A's messages, B would read A's private text — a cross-user leak the owner gate cannot catch because it never inspects content.
    #[test]
    fn test_append_canonical_heuristic_summary_does_not_fold_other_sessions() {
        let store = setup();
        let agent_id = AgentId::new();
        let sid_a = SessionId::new();
        let sid_b = SessionId::new();
        // Compaction fires when the blob exceeds the threshold AND there are
        // more than DEFAULT_CANONICAL_WINDOW (50) messages, since
        // to_compact = len - window. Use 55 A-messages + 10 B-messages = 65,
        // so to_compact = 15 and the compacted batch [0..15] is entirely A's
        // content — exactly the cross-session fold the fix must prevent.
        let threshold = Some(60usize);

        // User A speaks first — 55 private messages tagged to session A.
        let a_msgs: Vec<Message> = (0..55)
            .map(|i| Message::user(format!("APRIVATE secret from A number {i}")))
            .collect();
        store
            .append_canonical(agent_id, &a_msgs, threshold, Some(sid_a))
            .unwrap();

        // User B's messages push the blob to 65 > 60, so B's append triggers
        // compaction and stamps the summary with owner = B; the compacted
        // batch is A's first 15 messages.
        let b_msgs: Vec<Message> = (0..10)
            .map(|i| Message::user(format!("BPUBLIC from B number {i}")))
            .collect();
        store
            .append_canonical(agent_id, &b_msgs, threshold, Some(sid_b))
            .unwrap();

        // B reads its own context: the summary (if any) is owner=B, so the gate
        // hands it to B. It must NOT contain A's private text.
        let (summary_b, _) = store
            .canonical_context(agent_id, Some(sid_b), None)
            .unwrap();
        if let Some(s) = summary_b {
            assert!(
                !s.contains("APRIVATE"),
                "B's heuristic summary must not fold in A's private messages (#6493); got: {s}"
            );
        }
    }

    // #6493: a legacy row whose summary predates the owner column (owner is None) must not be silently withheld from every session — it falls back to the prior always-return behaviour so existing deployments are not regressed by the gate.
    #[test]
    fn test_canonical_context_legacy_ownerless_summary_still_returned() {
        let store = setup();
        let agent_id = AgentId::new();
        let sid = SessionId::new();

        // Owner column left None (legacy / pre-#6225 summary).
        store
            .store_llm_summary(agent_id, "legacy summary", vec![Message::user("x")], None)
            .unwrap();

        let (summary, _) = store.canonical_context(agent_id, Some(sid), None).unwrap();
        assert_eq!(
            summary.as_deref(),
            Some("legacy summary"),
            "an ownerless legacy summary is still returned (no owner to gate against)"
        );
    }

    #[test]
    fn test_canonical_backward_compat_legacy_blob() {
        let store = setup();
        let agent_id = AgentId::new();

        let legacy: Vec<Message> = vec![
            Message::user("legacy user"),
            Message::assistant("legacy reply"),
        ];
        let blob = rmp_serde::to_vec(&legacy).unwrap();
        let now = Utc::now().to_rfc3339();
        {
            let conn = store.pool.get().expect("session pool get");
            conn.execute(
                "INSERT INTO canonical_sessions (agent_id, messages, compaction_cursor, compacted_summary, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![agent_id.0.to_string(), blob, 0_i64, Option::<String>::None, now],
            )
            .unwrap();
        }

        let canonical = store.load_canonical(agent_id).unwrap();
        assert_eq!(canonical.messages.len(), 2);
        assert!(canonical.messages.iter().all(|e| e.session_id.is_none()));

        let (_, recent) = store.canonical_context(agent_id, None, None).unwrap();
        let text: String = recent.iter().map(|m| m.content.text_content()).collect();
        assert!(text.contains("legacy"));
    }

    #[test]
    fn test_store_llm_summary_records_owning_session_and_round_trips() {
        // #6225: store_llm_summary tags the summary with its owning session,
        // and the value survives the SQLite round-trip.
        let store = setup();
        let agent_id = AgentId::new();
        let owner = SessionId::new();

        store
            .store_llm_summary(
                agent_id,
                "owned summary",
                vec![Message::assistant("kept")],
                Some(owner),
            )
            .unwrap();

        let canonical = store.load_canonical(agent_id).unwrap();
        assert_eq!(
            canonical.compacted_summary.as_deref(),
            Some("owned summary")
        );
        assert_eq!(
            canonical.compacted_summary_session_id,
            Some(owner),
            "owning session id must survive the SQLite round-trip"
        );

        // A None owner (legacy / never-compacted) is persisted as NULL.
        store
            .store_llm_summary(agent_id, "unowned summary", vec![], None)
            .unwrap();
        let canonical = store.load_canonical(agent_id).unwrap();
        assert_eq!(canonical.compacted_summary_session_id, None);
    }

    /// A session-scoped `store_llm_summary` replaces only the owning session's canonical entries.
    /// It used to replace the whole agent-wide list with untagged kept messages, dropping every other session's entries and leaking the owner's kept text into their context.
    #[test]
    fn test_store_llm_summary_keeps_other_sessions_entries() {
        let store = setup();
        let agent_id = AgentId::new();
        let sid_a = SessionId::new();
        let sid_b = SessionId::new();

        store
            .append_canonical(agent_id, &[Message::user("A old")], None, Some(sid_a))
            .unwrap();
        store
            .append_canonical(agent_id, &[Message::user("B private")], None, Some(sid_b))
            .unwrap();

        store
            .store_llm_summary(
                agent_id,
                "summary of A",
                vec![Message::assistant("A kept")],
                Some(sid_a),
            )
            .unwrap();

        let (_, recent_b) = store
            .canonical_context(agent_id, Some(sid_b), None)
            .unwrap();
        let text_b: Vec<String> = recent_b.iter().map(|m| m.content.text_content()).collect();
        assert_eq!(
            text_b,
            vec!["B private".to_string()],
            "session B keeps its own entry and does not see A's kept message"
        );

        let (_, recent_a) = store
            .canonical_context(agent_id, Some(sid_a), None)
            .unwrap();
        let text_a: Vec<String> = recent_a.iter().map(|m| m.content.text_content()).collect();
        assert_eq!(
            text_a,
            vec!["A kept".to_string()],
            "session A's history is replaced by its kept messages"
        );
    }

    #[test]
    fn test_canonical_append_concurrent_no_message_loss() {
        // Regression for #3559: two sessions of the same agent appending
        // concurrently must not silently overwrite each other.
        let store = setup();
        let agent_id = AgentId::new();
        let sid_a = SessionId::new();
        let sid_b = SessionId::new();

        const PER_THREAD: usize = 50;
        let store_a = store.clone();
        let store_b = store.clone();
        let h_a = std::thread::spawn(move || {
            for i in 0..PER_THREAD {
                store_a
                    .append_canonical(
                        agent_id,
                        &[Message::user(format!("A-{i}"))],
                        Some(10_000), // disable compaction so all messages are observable
                        Some(sid_a),
                    )
                    .expect("append A");
            }
        });
        let h_b = std::thread::spawn(move || {
            for i in 0..PER_THREAD {
                store_b
                    .append_canonical(
                        agent_id,
                        &[Message::user(format!("B-{i}"))],
                        Some(10_000),
                        Some(sid_b),
                    )
                    .expect("append B");
            }
        });
        h_a.join().unwrap();
        h_b.join().unwrap();

        let canonical = store.load_canonical(agent_id).unwrap();
        assert_eq!(
            canonical.messages.len(),
            PER_THREAD * 2,
            "expected all {} messages from both sessions to be persisted",
            PER_THREAD * 2,
        );
        let count_a = canonical
            .messages
            .iter()
            .filter(|e| e.session_id == Some(sid_a))
            .count();
        let count_b = canonical
            .messages
            .iter()
            .filter(|e| e.session_id == Some(sid_b))
            .count();
        assert_eq!(count_a, PER_THREAD, "session A messages dropped");
        assert_eq!(count_b, PER_THREAD, "session B messages dropped");
    }

    /// `session_meta` must return the scalar columns without touching the history blob, so a corrupt or huge blob costs nothing on ownership checks.
    #[test]
    fn test_session_meta_skips_message_blob() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();
        session.context_window_tokens = 1234;
        session.peer_id = Some("chat-1".to_string());
        session.push_message(Message::user("hello"));
        store.save_session(&session).unwrap();
        store
            .set_session_model_override(session.id, Some("openai/gpt-4o"))
            .unwrap();

        let meta = store.session_meta(session.id).unwrap().unwrap();
        assert_eq!(
            meta,
            SessionMeta {
                agent_id,
                model_override: Some("openai/gpt-4o".to_string()),
                reasoning_effort: None,
                context_window_tokens: 1234,
                peer_id: Some("chat-1".to_string()),
            }
        );
        assert!(store.session_meta(SessionId::new()).unwrap().is_none());

        // A blob that cannot be decoded breaks `get_session` but not `session_meta`, proving the latter never reads it.
        store
            .pool
            .get()
            .unwrap()
            .execute(
                "UPDATE sessions SET messages = ?1 WHERE id = ?2",
                rusqlite::params![vec![0xc1u8], session.id.0.to_string()],
            )
            .unwrap();
        assert!(store.get_session(session.id).is_err());
        assert_eq!(
            store.session_meta(session.id).unwrap().unwrap().agent_id,
            agent_id
        );
    }

    /// Clearing history removes the mirrors of the conversations it deletes — and nothing else.
    /// `LIKE '<prefix>%'` would have matched `compaction-summary-notes` and
    /// `COMPACTION_SUMMARY_x` too (#8645 review).
    #[test]
    fn clearing_history_keeps_agent_keys_that_only_resemble_the_mirror_prefix() {
        let store = setup();
        let agent = AgentId::new();
        store.create_session(agent).unwrap();
        {
            let conn = store.pool.get().unwrap();
            for key in [
                "compaction_summary_owned",
                "compaction-summary-notes",
                "COMPACTION_SUMMARY_x",
            ] {
                conn.execute(
                    "INSERT INTO kv_store (agent_id, key, value, version, updated_at) \
                     VALUES (?1, ?2, ?3, 1, ?4)",
                    rusqlite::params![
                        agent.0.to_string(),
                        key,
                        b"{}".as_slice(),
                        Utc::now().to_rfc3339()
                    ],
                )
                .unwrap();
            }
        }

        store.delete_agent_sessions(agent).unwrap();

        let conn = store.pool.get().unwrap();
        let mut stmt = conn
            .prepare("SELECT key FROM kv_store WHERE agent_id = ?1 ORDER BY key")
            .unwrap();
        let keys: Vec<String> = stmt
            .query_map(rusqlite::params![agent.0.to_string()], |row| row.get(0))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(
            keys,
            vec!["COMPACTION_SUMMARY_x", "compaction-summary-notes"],
            "only keys inside the reserved prefix may be swept"
        );
    }

    /// Retention deletes whole conversations, so it must take their summaries with them
    /// (#8645 review): the mirror would otherwise stay readable in `kv_store`, and the
    /// agent-scoped canonical summary would still be owned by the sid the next inbound reuses.
    #[test]
    fn retention_cleanup_drops_the_summaries_of_the_sessions_it_removes() {
        let store = setup();
        let agent = AgentId::new();
        let session = store.create_session(agent).unwrap();
        store
            .store_llm_summary(
                agent,
                "summary of the pruned history",
                Vec::new(),
                Some(session.id),
            )
            .unwrap();
        // The test pool holds a single connection, so planting has to finish before the
        // cleanup opens its own transaction.
        {
            let conn = store.pool.get().unwrap();
            conn.execute(
                "INSERT INTO kv_store (agent_id, key, value, version, updated_at) \
                 VALUES (?1, ?2, ?3, 1, ?4)",
                rusqlite::params![
                    agent.0.to_string(),
                    format!("{COMPACTION_SUMMARY_KEY_PREFIX}{}", session.id.0),
                    b"mirror".as_slice(),
                    Utc::now().to_rfc3339()
                ],
            )
            .unwrap();
            conn.execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![
                    (Utc::now() - chrono::Duration::days(30)).to_rfc3339(),
                    session.id.0.to_string()
                ],
            )
            .unwrap();
        }

        let removed = store.cleanup_expired_sessions(1).unwrap();
        assert_eq!(removed, vec![session.id]);

        let conn = store.pool.get().unwrap();
        let mirrors: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM kv_store WHERE agent_id = ?1 AND key = ?2",
                rusqlite::params![
                    agent.0.to_string(),
                    format!("{COMPACTION_SUMMARY_KEY_PREFIX}{}", session.id.0)
                ],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            mirrors, 0,
            "the compaction mirror must not outlive its session"
        );
        drop(conn);

        let canonical = store.load_canonical(agent).unwrap();
        assert_eq!(
            canonical.compacted_summary, None,
            "a summary owned by a pruned session must be cleared"
        );
        assert_eq!(canonical.compacted_summary_session_id, None);
    }

    #[test]
    fn test_cleanup_expired_sessions() {
        let store = setup();
        let agent_id = AgentId::new();

        // Create two sessions
        let s1 = store.create_session(agent_id).unwrap();
        let s2 = store.create_session(agent_id).unwrap();

        // Manually backdate s1 to 60 days ago
        {
            let conn = store.pool.get().expect("session pool get");
            let old_date = (Utc::now() - chrono::Duration::days(60)).to_rfc3339();
            conn.execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![old_date, s1.id.0.to_string()],
            )
            .unwrap();
        }

        // Cleanup with 30-day retention
        let deleted = store.cleanup_expired_sessions(30).unwrap();
        // The returned ids are exactly the sessions removed, so callers can drop state keyed on them.
        assert_eq!(deleted, vec![s1.id]);

        // s1 should be gone, s2 should remain
        assert!(store.get_session(s1.id).unwrap().is_none());
        assert!(store.get_session(s2.id).unwrap().is_some());
    }

    #[test]
    fn test_cleanup_expired_sessions_zero_noop() {
        let store = setup();
        let agent_id = AgentId::new();
        store.create_session(agent_id).unwrap();

        // retention_days=0 should be a no-op
        let deleted = store.cleanup_expired_sessions(0).unwrap();
        assert!(deleted.is_empty());
    }

    #[test]
    fn test_cleanup_excess_sessions() {
        let store = setup();
        let agent_id = AgentId::new();

        // Create 5 sessions, staggering updated_at so ordering is deterministic
        let mut session_ids = Vec::new();
        for i in 0..5 {
            let s = store.create_session(agent_id).unwrap();
            let conn = store.pool.get().expect("session pool get");
            let date = (Utc::now() + chrono::Duration::seconds(i)).to_rfc3339();
            conn.execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![date, s.id.0.to_string()],
            )
            .unwrap();
            session_ids.push(s.id);
        }

        // Keep only 2 per agent
        let mut deleted = store.cleanup_excess_sessions(2).unwrap();
        deleted.sort_by_key(|id| id.0);
        let mut expected = session_ids[..3].to_vec();
        expected.sort_by_key(|id| id.0);
        assert_eq!(deleted, expected);

        // The 3 oldest should be gone, the 2 newest should remain
        assert!(store.get_session(session_ids[0]).unwrap().is_none());
        assert!(store.get_session(session_ids[1]).unwrap().is_none());
        assert!(store.get_session(session_ids[2]).unwrap().is_none());
        assert!(store.get_session(session_ids[3]).unwrap().is_some());
        assert!(store.get_session(session_ids[4]).unwrap().is_some());
    }

    #[test]
    fn test_cleanup_excess_sessions_zero_noop() {
        let store = setup();
        let agent_id = AgentId::new();
        store.create_session(agent_id).unwrap();

        // max_per_agent=0 should be a no-op
        let deleted = store.cleanup_excess_sessions(0).unwrap();
        assert!(deleted.is_empty());
    }

    /// The retention-cleanup paths must clear the matching `sessions_fts`
    /// rows in the same transaction as the `sessions` rows.
    /// `search_sessions` reads `sessions_fts` without joining `sessions`, so
    /// a session deleted without its FTS row leaves its content searchable —
    /// the same privacy regression `delete_session` / `delete_agent_sessions`
    /// guard against. Pre-fix each cleanup ran a bare `DELETE FROM sessions`
    /// and the FTS rows became searchable orphans.
    #[test]
    fn test_cleanup_expired_sessions_clears_fts() {
        let store = setup();
        let agent_id = AgentId::new();

        let mut session = store.create_session(agent_id).unwrap();
        let needle = "expirednoncexyz789";
        session.messages.push(Message::user(needle));
        store.save_session(&session).unwrap();

        // Backdate past the retention window without touching the FTS row.
        {
            let conn = store.pool.get().expect("session pool get");
            let old_date = (Utc::now() - chrono::Duration::days(60)).to_rfc3339();
            conn.execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![old_date, session.id.0.to_string()],
            )
            .unwrap();
        }
        assert!(
            !store
                .search_sessions(needle, Some(&agent_id))
                .unwrap()
                .is_empty(),
            "FTS index must be populated before cleanup"
        );

        let deleted = store.cleanup_expired_sessions(30).unwrap();
        assert_eq!(deleted.len(), 1);

        let post = store.search_sessions(needle, Some(&agent_id)).unwrap();
        assert!(
            post.is_empty(),
            "cleanup_expired_sessions must not leave orphan FTS rows"
        );
    }

    #[test]
    fn test_cleanup_excess_sessions_clears_fts() {
        let store = setup();
        let agent_id = AgentId::new();
        let old_needle = "excessoldnonce111";
        let new_needle = "excessnewnonce222";

        let mut s_old = store.create_session(agent_id).unwrap();
        s_old.messages.push(Message::user(old_needle));
        store.save_session(&s_old).unwrap();
        let mut s_new = store.create_session(agent_id).unwrap();
        s_new.messages.push(Message::user(new_needle));
        store.save_session(&s_new).unwrap();

        // Make s_old the older session by `updated_at` so the keep-newest-1
        // policy evicts exactly it.
        {
            let conn = store.pool.get().expect("session pool get");
            let old_date = (Utc::now() - chrono::Duration::days(1)).to_rfc3339();
            conn.execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![old_date, s_old.id.0.to_string()],
            )
            .unwrap();
        }

        let deleted = store.cleanup_excess_sessions(1).unwrap();
        assert_eq!(deleted.len(), 1);

        assert!(
            store
                .search_sessions(old_needle, Some(&agent_id))
                .unwrap()
                .is_empty(),
            "cleanup_excess_sessions must not leave orphan FTS rows for the evicted session"
        );
        assert!(
            !store
                .search_sessions(new_needle, Some(&agent_id))
                .unwrap()
                .is_empty(),
            "the retained session must stay searchable"
        );
    }

    /// Regression for #7991 review: `cleanup_expired_sessions` deletes
    /// parents by age with no cascade (unlike `delete_session`), so a
    /// child updated inside the retention window survives its parent's
    /// deletion and is left with a `parent_session_id` pointing at a row
    /// that no longer exists. Nothing reconciled that — contrast
    /// `sessions_fts`, which has `reconcile_fts_index` for exactly this
    /// class of dangling reference.
    #[test]
    fn test_cleanup_expired_sessions_nulls_dangling_parent_ids() {
        let store = setup();
        let agent_id = AgentId::new();

        let parent = store.create_session(agent_id).unwrap();
        // Built as a fresh `Session` literal and saved once, hitting the
        // INSERT branch — NOT `create_session` + mutate + a second
        // `save_session`, whose `ON CONFLICT DO UPDATE` deliberately
        // excludes `parent_session_id` (see `save_session`'s doc comment:
        // "a session's parentage is decided when it is created and never
        // changes"). A second save on an existing id would silently leave
        // the column NULL from the first INSERT, passing this test for the
        // wrong reason regardless of whether the reconcile below exists.
        let child = Session {
            id: SessionId::new(),
            agent_id,
            parent_session_id: Some(parent.id),
            messages: Vec::new(),
            context_window_tokens: 0,
            label: None,
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            peer_id: None,
        };
        store.save_session(&child).unwrap();

        // Backdate only the parent past the retention window; the child
        // stays fresh, so the plain age-based selector removes the parent
        // and leaves the child untouched.
        {
            let conn = store.pool.get().expect("pool get");
            let old_date = (Utc::now() - chrono::Duration::days(60)).to_rfc3339();
            conn.execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![old_date, parent.id.0.to_string()],
            )
            .unwrap();
        }

        let deleted = store.cleanup_expired_sessions(30).unwrap();
        assert_eq!(
            deleted.len(),
            1,
            "only the aged-out parent should be deleted"
        );

        let reloaded_child = store
            .get_session(child.id)
            .unwrap()
            .expect("the child must survive — it was not aged out");
        assert!(
            reloaded_child.parent_session_id.is_none(),
            "a parent_session_id pointing at a row that no longer exists \
             must be reconciled to None, not left dangling"
        );
    }

    /// Regression for #7991 review: `cleanup_excess_sessions` ranks
    /// sessions per `agent_id` by recency and evicts everything past the
    /// cap. Children carry the parent's `agent_id` (they're attributed to
    /// it), so they compete with it for the cap and can outrank it,
    /// leaving the same dangling `parent_session_id` as
    /// `cleanup_expired_sessions`.
    #[test]
    fn test_cleanup_excess_sessions_nulls_dangling_parent_ids() {
        let store = setup();
        let agent_id = AgentId::new();

        let parent = store.create_session(agent_id).unwrap();
        // See the sibling test above for why this is a fresh `Session`
        // literal saved once, not `create_session` + mutate + a second
        // `save_session` (the `ON CONFLICT DO UPDATE` clause excludes
        // `parent_session_id`, so a second save is a no-op on that column).
        let child = Session {
            id: SessionId::new(),
            agent_id,
            parent_session_id: Some(parent.id),
            messages: Vec::new(),
            context_window_tokens: 0,
            label: None,
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            peer_id: None,
        };
        store.save_session(&child).unwrap();

        // Age the parent so it ranks below the child under
        // `ORDER BY updated_at DESC` and gets evicted by a cap of 1.
        {
            let conn = store.pool.get().expect("pool get");
            let old_date = (Utc::now() - chrono::Duration::days(1)).to_rfc3339();
            conn.execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![old_date, parent.id.0.to_string()],
            )
            .unwrap();
        }

        let deleted = store.cleanup_excess_sessions(1).unwrap();
        assert_eq!(
            deleted.len(),
            1,
            "only the older-ranked parent should be evicted"
        );

        let reloaded_child = store
            .get_session(child.id)
            .unwrap()
            .expect("the child must survive — it outranked the parent");
        assert!(
            reloaded_child.parent_session_id.is_none(),
            "a parent_session_id pointing at a row that no longer exists \
             must be reconciled to None, not left dangling"
        );
    }

    #[test]
    fn test_cleanup_orphan_sessions_clears_fts() {
        let store = setup();
        let live = AgentId::new();
        let orphan = AgentId::new();
        let needle = "orphannoncedef456";

        let mut s = store.create_session(orphan).unwrap();
        s.messages.push(Message::user(needle));
        store.save_session(&s).unwrap();
        // A live session keeps the live set non-empty (empty set is a no-op).
        store.create_session(live).unwrap();

        assert!(
            !store
                .search_sessions(needle, Some(&orphan))
                .unwrap()
                .is_empty(),
            "FTS index must be populated before cleanup"
        );

        let deleted = store.cleanup_orphan_sessions(&[live]).unwrap();
        assert_eq!(deleted, 1);

        let post = store.search_sessions(needle, Some(&orphan)).unwrap();
        assert!(
            post.is_empty(),
            "cleanup_orphan_sessions must not leave orphan FTS rows"
        );
    }

    #[test]
    fn test_jsonl_mirror_write() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();
        session
            .messages
            .push(librefang_types::message::Message::user("Hello"));
        session
            .messages
            .push(librefang_types::message::Message::assistant("Hi there!"));
        store.save_session(&session).unwrap();

        let dir = tempfile::TempDir::new().unwrap();
        let sessions_dir = dir.path().join("sessions");
        store.write_jsonl_mirror(&session, &sessions_dir).unwrap();

        let jsonl_path = sessions_dir.join(format!("{}.jsonl", session.id.0));
        assert!(jsonl_path.exists());

        let content = std::fs::read_to_string(&jsonl_path).unwrap();
        let lines: Vec<&str> = content.trim().split('\n').collect();
        assert_eq!(lines.len(), 2);

        // Verify first line is user message
        let line1: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(line1["role"], "user");
        assert_eq!(line1["content"], "Hello");

        // Verify second line is assistant message
        let line2: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(line2["role"], "assistant");
        assert_eq!(line2["content"], "Hi there!");
        assert!(line2.get("tool_use").is_none());
    }

    #[test]
    fn test_fts_search_sessions() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();
        session
            .messages
            .push(Message::user("The quick brown fox jumps over the lazy dog"));
        session
            .messages
            .push(Message::assistant("That is a classic pangram!"));
        store.save_session(&session).unwrap();

        // Search for existing content
        let results = store.search_sessions("fox", None).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].session_id, session.id.0.to_string());

        // Search with agent filter
        let results = store.search_sessions("pangram", Some(&agent_id)).unwrap();
        assert_eq!(results.len(), 1);

        // Search with wrong agent should return nothing
        let other_agent = AgentId::new();
        let results = store.search_sessions("fox", Some(&other_agent)).unwrap();
        assert!(results.is_empty());

        // Search for non-existent content
        let results = store.search_sessions("elephant", None).unwrap();
        assert!(results.is_empty());

        // Empty query should return nothing
        let results = store.search_sessions("", None).unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn fts_search_surfaces_corrupt_result_rows() {
        let store = setup();
        let agent_id = AgentId::new();
        {
            let conn = store.pool.get().unwrap();
            conn.execute(
                "INSERT INTO sessions_fts (session_id, agent_id, content) VALUES (?1, ?2, ?3)",
                rusqlite::params![vec![0xff_u8], agent_id.0.to_string(), "corruptneedle"],
            )
            .unwrap();
        }

        assert!(store.search_sessions("corruptneedle", None).is_err());
        assert!(store
            .search_sessions("corruptneedle", Some(&agent_id))
            .is_err());
    }

    /// search_sessions_paginated must:
    ///   - clamp result count to the requested LIMIT,
    ///   - skip exactly OFFSET rows,
    ///   - produce a contiguous, non-overlapping window across pages, and
    ///   - return all rows (>50) when limit = None.
    ///
    /// These guarantees are what makes #3691's network-side cap meaningful;
    /// without them the SQL bind indices could silently drift and the
    /// paginated route would still pass the existing FTS smoke test.
    #[test]
    fn test_fts_search_sessions_paginated() {
        let store = setup();
        let agent_id = AgentId::new();

        // Insert 75 sessions so we exceed the legacy 50-row hard cap and
        // can prove an unbounded (limit=None) call returns all of them.
        const TOTAL: usize = 75;
        for i in 0..TOTAL {
            let mut session = store.create_session(agent_id).unwrap();
            session
                .messages
                .push(Message::user(format!("needle session number {i}")));
            store.save_session(&session).unwrap();
        }

        // Sanity: legacy 2-arg wrapper still caps at 50.
        let legacy = store.search_sessions("needle", Some(&agent_id)).unwrap();
        assert_eq!(legacy.len(), 50, "legacy wrapper must keep its 50-row cap");

        // limit = None returns every matching row (no LIMIT clause).
        let unbounded = store
            .search_sessions_paginated("needle", Some(&agent_id), None, 0)
            .unwrap();
        assert_eq!(
            unbounded.len(),
            TOTAL,
            "limit=None must not be silently capped"
        );

        // limit = N returns exactly N rows.
        let page = store
            .search_sessions_paginated("needle", Some(&agent_id), Some(10), 0)
            .unwrap();
        assert_eq!(page.len(), 10, "explicit limit must be honored");

        // offset skips the requested number of rows: page1 + page2 must equal
        // the first 20 rows of an unpaginated query, with no overlap.
        let page1 = store
            .search_sessions_paginated("needle", Some(&agent_id), Some(10), 0)
            .unwrap();
        let page2 = store
            .search_sessions_paginated("needle", Some(&agent_id), Some(10), 10)
            .unwrap();
        let twenty = store
            .search_sessions_paginated("needle", Some(&agent_id), Some(20), 0)
            .unwrap();

        let stitched: Vec<&String> = page1
            .iter()
            .chain(page2.iter())
            .map(|r| &r.session_id)
            .collect();
        let reference: Vec<&String> = twenty.iter().map(|r| &r.session_id).collect();
        assert_eq!(
            stitched, reference,
            "offset must produce contiguous, non-overlapping windows"
        );

        // offset past the end returns empty, never errors.
        let past_end = store
            .search_sessions_paginated("needle", Some(&agent_id), Some(10), 10_000)
            .unwrap();
        assert!(past_end.is_empty());

        // limit = 0 returns empty (it's a valid SQL LIMIT 0, not a "no cap"
        // sentinel — only None / negative produces unbounded).
        let zero = store
            .search_sessions_paginated("needle", Some(&agent_id), Some(0), 0)
            .unwrap();
        assert!(zero.is_empty(), "LIMIT 0 must return zero rows");
    }

    /// A query made only of whitespace sanitizes to an empty MATCH expression, which FTS5 rejects as a syntax error; it must return an empty result instead.
    #[test]
    fn test_fts_search_whitespace_only_query_is_empty_not_error() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();
        session.messages.push(Message::user("alpha beta gamma"));
        store.save_session(&session).unwrap();

        for q in [" ", "   ", "\t\n "] {
            assert!(store.search_sessions(q, None).unwrap().is_empty());
            assert!(store
                .search_sessions_paginated(q, Some(&agent_id), Some(10), 0)
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn test_fts_updates_on_save() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();
        session.messages.push(Message::user("alpha beta gamma"));
        store.save_session(&session).unwrap();

        let results = store.search_sessions("alpha", None).unwrap();
        assert_eq!(results.len(), 1);

        // Update session with different content
        session.messages.clear();
        session.messages.push(Message::user("delta epsilon zeta"));
        store.save_session(&session).unwrap();

        // Old content should no longer match
        let results = store.search_sessions("alpha", None).unwrap();
        assert!(results.is_empty());

        // New content should match
        let results = store.search_sessions("delta", None).unwrap();
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn test_fts_cleaned_on_delete() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();
        session
            .messages
            .push(Message::user("searchable content here"));
        store.save_session(&session).unwrap();

        let results = store.search_sessions("searchable", None).unwrap();
        assert_eq!(results.len(), 1);

        store.delete_session(session.id).unwrap();

        let results = store.search_sessions("searchable", None).unwrap();
        assert!(results.is_empty());
    }

    /// #3548 — `unicode61` treats `-` as a token separator on BOTH the
    /// insert path and the MATCH-expression tokenization path. After v33
    /// declares the tokenizer explicitly, a quoted-phrase query for a
    /// hyphenated identifier like `agent-id-123` must therefore match
    /// the same identifier indexed through `save_session`. Without the
    /// explicit tokenizer this depended on whatever default the
    /// build-time SQLite happened to use.
    #[test]
    fn test_fts_hyphenated_identifier_matches() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();
        session
            .messages
            .push(Message::user("status update for agent-id-123 hello world"));
        store.save_session(&session).unwrap();

        let results = store
            .search_sessions("agent-id-123", Some(&agent_id))
            .unwrap();
        assert_eq!(
            results.len(),
            1,
            "hyphenated identifier must match through unicode61 tokenizer"
        );

        // Case-fold check: ASCII case must not affect the match.
        let upper = store
            .search_sessions("Agent-ID-123", Some(&agent_id))
            .unwrap();
        assert_eq!(upper.len(), 1, "ASCII case-folding must round-trip");
    }

    /// #3548 — soft-delete + recreate with the same session id must not
    /// double-index. With the v33 schema and the transactional
    /// `save_session` upsert + DELETE/INSERT FTS pair, a sequence of
    /// (save, delete, save) leaves exactly one FTS row for the id.
    /// Pre-fix the FTS DELETE in `delete_session` ran outside any
    /// transaction with warn-and-swallow, so a partial failure could
    /// orphan the row and the subsequent INSERT in `save_session`
    /// would silently produce a second row keyed on the same id —
    /// `snippet(...)` would then surface stale content.
    #[test]
    fn test_fts_soft_delete_recreate_no_double_index() {
        let store = setup();
        let agent_id = AgentId::new();

        // First save: one FTS row.
        let mut session = store.create_session(agent_id).unwrap();
        session
            .messages
            .push(Message::user("first incarnation phrase"));
        store.save_session(&session).unwrap();

        let id = session.id;
        let count_after_first: i64 = {
            let conn = store.pool.get().expect("session pool get");
            conn.query_row(
                "SELECT COUNT(*) FROM sessions_fts WHERE session_id = ?1",
                rusqlite::params![id.0.to_string()],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(count_after_first, 1);

        // Delete the session — FTS row goes too.
        store.delete_session(id).unwrap();
        let count_after_delete: i64 = {
            let conn = store.pool.get().expect("session pool get");
            conn.query_row(
                "SELECT COUNT(*) FROM sessions_fts WHERE session_id = ?1",
                rusqlite::params![id.0.to_string()],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(count_after_delete, 0, "delete_session must clear FTS row");

        // Recreate with the SAME id (the `Session` carries id + messages
        // and `save_session` upserts on id) and different content.
        let recreated = Session {
            id,
            agent_id,
            parent_session_id: None,
            messages: vec![Message::user("second incarnation phrase")],
            context_window_tokens: 0,
            label: None,
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            peer_id: None,
        };
        store.save_session(&recreated).unwrap();

        // Exactly ONE FTS row, not two.
        let count_after_recreate: i64 = {
            let conn = store.pool.get().expect("session pool get");
            conn.query_row(
                "SELECT COUNT(*) FROM sessions_fts WHERE session_id = ?1",
                rusqlite::params![id.0.to_string()],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            count_after_recreate, 1,
            "recreating a deleted session must not double-index FTS"
        );

        // The new content matches; the old does not.
        let stale = store
            .search_sessions("incarnation", Some(&agent_id))
            .unwrap();
        assert_eq!(stale.len(), 1, "exactly one search hit, not two");
        let snippet = &stale[0].snippet;
        assert!(
            snippet.contains("second"),
            "snippet must reflect the recreated content, got: {snippet}"
        );
        assert!(
            !snippet.contains("first"),
            "snippet must not leak the deleted content, got: {snippet}"
        );
    }

    /// #3548 — backfill correctness. Simulates the v32-state DB: sessions
    /// rows present, no matching FTS rows. Running migrate_v33 must
    /// surface every session as an FTS row (with empty content; the
    /// next save_session reflows the real text). Hits the application
    /// path (SessionStore::search_sessions) via a fresh save afterwards
    /// to confirm the rebuilt FTS table accepts inserts and matches.
    #[test]
    fn test_fts_v33_backfill_then_save_reflows_content() {
        use crate::migration::run_migrations;

        let manager = r2d2_sqlite::SqliteConnectionManager::memory();
        let pool = r2d2::Pool::builder().max_size(1).build(manager).unwrap();
        run_migrations(&pool.get().unwrap()).unwrap();
        // Wipe FTS rows to mimic a pre-v12 / pre-fix DB. Sessions row
        // is inserted manually so we control the agent_id and the
        // messages blob shape.
        let agent_id = AgentId::new();
        let session_id = SessionId::new();
        let messages_blob =
            rmp_serde::to_vec_named(&vec![Message::user("backfill needle alphawombat42")]).unwrap();
        {
            let conn = pool.get().unwrap();
            conn.execute(
                "INSERT INTO sessions (id, agent_id, messages, context_window_tokens, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, 0, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00')",
                rusqlite::params![
                    session_id.0.to_string(),
                    agent_id.0.to_string(),
                    messages_blob,
                ],
            )
            .unwrap();
            conn.execute("DELETE FROM sessions_fts", []).unwrap();

            // Run v33 explicitly (run_migrations is a no-op since
            // user_version is already current).
            crate::migration::__test_only_run_v33(&conn);

            // FTS row is present with empty content.
            let (count, content): (i64, String) = conn
                .query_row(
                    "SELECT COUNT(*), COALESCE(MAX(content), '') FROM sessions_fts WHERE session_id = ?1",
                    rusqlite::params![session_id.0.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(count, 1, "backfill must produce exactly one FTS row");
            assert_eq!(
                content, "",
                "backfilled FTS rows have empty content until next save"
            );
        }

        // Now drive save_session to reflow the real text into FTS, then
        // search to confirm the index works end-to-end.
        let store = SessionStore::new(pool.clone());
        let session = store.get_session(session_id).unwrap().unwrap();
        store.save_session(&session).unwrap();

        let hits = store
            .search_sessions("alphawombat42", Some(&agent_id))
            .unwrap();
        assert_eq!(
            hits.len(),
            1,
            "post-backfill save_session must populate searchable content"
        );
    }

    /// Regression for the HIGH issue identified in code review (#4515):
    /// save_session previously skipped the FTS INSERT when content was empty,
    /// which silently removed the v33 backfill placeholder for sessions whose
    /// messages have no extractable text (e.g. pure tool-call flows).
    #[test]
    fn test_fts_v33_backfill_placeholder_survives_empty_content_save() {
        let agent_id = AgentId::new();
        let session_id = SessionId::new();
        let manager = r2d2_sqlite::SqliteConnectionManager::memory();
        let conn = r2d2::Pool::builder().max_size(1).build(manager).unwrap();
        {
            let c = conn.get().unwrap();
            run_migrations(&c).unwrap();
            // Empty messages vec → extract_text_content returns "".
            let messages_blob = rmp_serde::to_vec_named(&Vec::<Message>::new()).unwrap();
            c.execute(
                "INSERT INTO sessions (id, agent_id, messages, context_window_tokens, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, 0, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00')",
                rusqlite::params![session_id.0.to_string(), agent_id.0.to_string(), messages_blob],
            )
            .unwrap();
            c.execute("DELETE FROM sessions_fts", []).unwrap();
            crate::migration::__test_only_run_v33(&c);
            let count: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM sessions_fts WHERE session_id = ?1",
                    rusqlite::params![session_id.0.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "v33 backfill must produce a placeholder FTS row");
        }

        let store = SessionStore::new(conn.clone());
        let session = store.get_session(session_id).unwrap().unwrap();
        store.save_session(&session).unwrap();

        let count_after: i64 = conn
            .get()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sessions_fts WHERE session_id = ?1",
                rusqlite::params![session_id.0.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            count_after, 1,
            "save_session with empty content must preserve the FTS placeholder row"
        );
    }

    /// list_sessions surfaces per-session aggregates (cost_usd, total_tokens,
    /// duration_ms) so the Overview "Recent sessions" table can render them
    /// without a follow-up round-trip per row. Cost/tokens come from a
    /// LEFT JOIN on usage_events keyed by session_id (schema v30); duration
    /// is computed from the message timestamps already in the messages blob.
    #[test]
    fn list_sessions_includes_cost_tokens_duration_aggregates() {
        let manager = r2d2_sqlite::SqliteConnectionManager::memory();
        let conn = r2d2::Pool::builder().max_size(1).build(manager).unwrap();
        run_migrations(&conn.get().unwrap()).unwrap();
        let store = SessionStore::new(conn.clone());

        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();

        // Two messages 5s apart so duration_ms = 5000. We override the
        // timestamps Message::* would otherwise stamp at "now".
        let t0 = chrono::Utc::now();
        let t1 = t0 + chrono::Duration::seconds(5);
        let mut user = Message::user("hi");
        user.timestamp = Some(t0);
        let mut asst = Message::assistant("ack");
        asst.timestamp = Some(t1);
        session.messages.push(user);
        session.messages.push(asst);
        store.save_session(&session).unwrap();

        // Two usage_events tagged to this session: one tagged, one NULL.
        // The aggregate must include only the tagged one.
        {
            let c = conn.get().unwrap();
            c.execute(
                "INSERT INTO usage_events (id, agent_id, timestamp, model, provider, input_tokens, output_tokens, cost_usd, tool_calls, latency_ms, session_id)
                 VALUES (?1, ?2, datetime('now'), 'm', 'p', 100, 50, 0.012, 0, 0, ?3)",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    agent_id.0.to_string(),
                    session.id.0.to_string(),
                ],
            )
            .unwrap();
            c.execute(
                "INSERT INTO usage_events (id, agent_id, timestamp, model, provider, input_tokens, output_tokens, cost_usd, tool_calls, latency_ms, session_id)
                 VALUES (?1, ?2, datetime('now'), 'm', 'p', 999, 999, 9.99, 0, 0, NULL)",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    agent_id.0.to_string(),
                ],
            )
            .unwrap();
        }

        let listed = store.list_sessions().unwrap();
        let row = listed
            .iter()
            .find(|v| v["session_id"].as_str() == Some(&session.id.0.to_string()))
            .expect("created session must be listed");

        assert_eq!(row["message_count"].as_u64(), Some(2));
        // 5s span between the two stamped messages — within ~50ms tolerance.
        let duration_ms = row["duration_ms"].as_i64().expect("duration present");
        assert!(
            (4900..=5100).contains(&duration_ms),
            "duration_ms = {} not within tolerance",
            duration_ms,
        );
        assert!((row["cost_usd"].as_f64().unwrap() - 0.012).abs() < 1e-9);
        assert_eq!(row["total_tokens"].as_u64(), Some(150));
    }

    /// Issue #3607: `save_session` now writes `sessions.message_count`
    /// directly so `list_sessions()` can read it without deserialising
    /// the messages blob. This test asserts the writer keeps the column
    /// in sync across both initial INSERT and the ON CONFLICT UPDATE
    /// path, and that the per-agent listing returns the same count.
    #[test]
    fn save_session_writes_message_count_column() {
        let store = setup();
        let agent_id = AgentId::new();

        // Initial INSERT path: 3 messages.
        let mut session = store.create_session(agent_id).unwrap();
        session.messages.push(Message::user("one"));
        session.messages.push(Message::assistant("two"));
        session.messages.push(Message::user("three"));
        store.save_session(&session).unwrap();

        // The dedicated column must reflect the persisted count without
        // any blob deserialisation on the reader side.
        let stored: i64 = {
            let conn = store.pool.get().expect("session pool get");
            conn.query_row(
                "SELECT message_count FROM sessions WHERE id = ?1",
                rusqlite::params![session.id.0.to_string()],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(stored, 3, "column must mirror persisted message count");

        // list_agent_sessions reads the column — never decodes the blob.
        let listed = store.list_agent_sessions(agent_id).unwrap();
        let row = listed
            .iter()
            .find(|v| v["session_id"].as_str() == Some(&session.id.0.to_string()))
            .expect("created session must be listed");
        assert_eq!(row["message_count"].as_u64(), Some(3));

        // ON CONFLICT UPDATE path: append two more, save again, count moves.
        session.messages.push(Message::assistant("four"));
        session.messages.push(Message::user("five"));
        store.save_session(&session).unwrap();

        let after: i64 = {
            let conn = store.pool.get().expect("session pool get");
            conn.query_row(
                "SELECT message_count FROM sessions WHERE id = ?1",
                rusqlite::params![session.id.0.to_string()],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(after, 5, "ON CONFLICT UPDATE must refresh message_count");

        let listed = store.list_agent_sessions(agent_id).unwrap();
        let row = listed
            .iter()
            .find(|v| v["session_id"].as_str() == Some(&session.id.0.to_string()))
            .unwrap();
        assert_eq!(row["message_count"].as_u64(), Some(5));
    }

    /// `list_sessions_paginated` (powering `list_sessions`) must also
    /// surface the count from the column, not from the blob — so that
    /// the API response stays correct even if the messages blob is
    /// ever unreadable for a row.
    #[test]
    fn list_sessions_uses_message_count_column() {
        let store = setup();
        let agent_id = AgentId::new();

        let mut session = store.create_session(agent_id).unwrap();
        session.messages.push(Message::user("hello"));
        session.messages.push(Message::assistant("world"));
        store.save_session(&session).unwrap();

        // Corrupt the messages blob in place. The blob decode in
        // list_sessions_paginated will now produce an empty Vec via
        // unwrap_or_default(), but the dedicated column is the source
        // of truth for the count.
        {
            let conn = store.pool.get().expect("session pool get");
            conn.execute(
                "UPDATE sessions SET messages = ?1 WHERE id = ?2",
                rusqlite::params![vec![0xff_u8, 0xff], session.id.0.to_string()],
            )
            .unwrap();
        }

        let listed = store.list_sessions().unwrap();
        let row = listed
            .iter()
            .find(|v| v["session_id"].as_str() == Some(&session.id.0.to_string()))
            .expect("session must be listed");
        assert_eq!(
            row["message_count"].as_u64(),
            Some(2),
            "count column survives a corrupted messages blob",
        );
    }

    /// Sessions with no usage_events still list with cost_usd=0 and
    /// total_tokens=0 (NOT null). duration_ms is null when fewer than two
    /// timestamped messages exist.
    #[test]
    fn list_sessions_zero_aggregates_for_unmetered_session() {
        let store = setup();
        let agent_id = AgentId::new();
        let session = store.create_session(agent_id).unwrap();

        let listed = store.list_sessions().unwrap();
        let row = listed
            .iter()
            .find(|v| v["session_id"].as_str() == Some(&session.id.0.to_string()))
            .expect("created session must be listed");

        assert_eq!(row["cost_usd"].as_f64(), Some(0.0));
        assert_eq!(row["total_tokens"].as_u64(), Some(0));
        assert!(row["duration_ms"].is_null());
    }

    /// agent_stats_24h must:
    ///   - count only sessions whose created_at falls inside the 24h window,
    ///   - sum only usage_events whose timestamp falls inside it,
    ///   - return P95 latency via nearest-rank over events with latency > 0,
    ///   - count active_now from sessions touched in the last 5 minutes,
    ///   - scope every aggregate to the given agent_id.
    #[test]
    fn agent_stats_24h_aggregates_within_window() {
        let manager = r2d2_sqlite::SqliteConnectionManager::memory();
        let conn = r2d2::Pool::builder().max_size(1).build(manager).unwrap();
        run_migrations(&conn.get().unwrap()).unwrap();
        let store = SessionStore::new(conn.clone());

        let agent_id = AgentId::new();
        let other_agent = AgentId::new();

        // Three sessions for the target agent: two recent (within 24h),
        // one well outside the window. Plus one for an unrelated agent
        // to verify scoping.
        let now = chrono::Utc::now();
        let recent_a = (now - chrono::Duration::hours(2)).to_rfc3339();
        let recent_b = (now - chrono::Duration::minutes(2)).to_rfc3339();
        let stale = (now - chrono::Duration::hours(48)).to_rfc3339();

        let insert_session = |id: &str, agent: &AgentId, created: &str, updated: &str| {
            let c = conn.get().unwrap();
            c.execute(
                "INSERT INTO sessions (id, agent_id, messages, context_window_tokens, created_at, updated_at)
                 VALUES (?1, ?2, x'90', 0, ?3, ?4)",
                rusqlite::params![id, agent.0.to_string(), created, updated],
            )
            .unwrap();
        };
        let s_active = uuid::Uuid::new_v4().to_string();
        insert_session(&s_active, &agent_id, &recent_a, &recent_b); // updated_at within 5min
        let s_idle = uuid::Uuid::new_v4().to_string();
        insert_session(&s_idle, &agent_id, &recent_a, &recent_a); // updated_at >5min ago
        let s_stale = uuid::Uuid::new_v4().to_string();
        insert_session(&s_stale, &agent_id, &stale, &stale);
        let s_other = uuid::Uuid::new_v4().to_string();
        insert_session(&s_other, &other_agent, &recent_a, &recent_b);

        // Usage events: three within the window for the target agent
        // (latencies 100/200/300 → P95 nearest-rank = ceil(0.95*3)=3 → 300),
        // one outside the window (must be ignored), one for the other agent.
        let insert_event = |agent: &AgentId, ts: &str, cost: f64, latency: i64| {
            let c = conn.get().unwrap();
            c.execute(
                "INSERT INTO usage_events (id, agent_id, timestamp, model, input_tokens, output_tokens, cost_usd, tool_calls, latency_ms)
                 VALUES (?1, ?2, ?3, 'm', 10, 20, ?4, 0, ?5)",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    agent.0.to_string(),
                    ts,
                    cost,
                    latency,
                ],
            )
            .unwrap();
        };
        insert_event(&agent_id, &recent_a, 0.10, 100);
        insert_event(&agent_id, &recent_b, 0.05, 200);
        insert_event(&agent_id, &recent_b, 0.15, 300);
        insert_event(&agent_id, &stale, 9.99, 999); // outside window
        insert_event(&other_agent, &recent_a, 7.77, 777);

        let stats = store.agent_stats_24h(&agent_id.0.to_string()).unwrap();
        assert_eq!(stats.sessions_24h, 2, "only 2 sessions are within 24h");
        assert!(
            (stats.cost_24h - 0.30).abs() < 1e-9,
            "cost_24h = 0.10 + 0.05 + 0.15"
        );
        assert_eq!(
            stats.p95_latency_ms, 300,
            "nearest-rank P95 of [100,200,300]"
        );
        assert_eq!(stats.samples, 3);
        assert_eq!(stats.active_now, 1, "only s_active was touched within 5min");

        // Other-agent scoping: querying with that agent's id must return
        // only its own row, not leak the target agent's larger numbers.
        let other_stats = store.agent_stats_24h(&other_agent.0.to_string()).unwrap();
        assert_eq!(other_stats.sessions_24h, 1);
        assert!((other_stats.cost_24h - 7.77).abs() < 1e-9);
        assert_eq!(other_stats.samples, 1);

        // Empty-history agent must produce all-zero stats, not error.
        let empty_stats = store
            .agent_stats_24h(&AgentId::new().0.to_string())
            .unwrap();
        assert_eq!(empty_stats.sessions_24h, 0);
        assert_eq!(empty_stats.cost_24h, 0.0);
        assert_eq!(empty_stats.p95_latency_ms, 0);
        assert_eq!(empty_stats.samples, 0);
        assert_eq!(empty_stats.active_now, 0);
        assert_eq!(empty_stats.prev.sessions_24h, 0);
        assert_eq!(empty_stats.prev.cost_24h, 0.0);
        assert_eq!(empty_stats.prev.p95_latency_ms, 0);

        // The original test seeded only the last-24h window. Prev should
        // be all zero for the target agent; verifying that here so the
        // delta computation in the dashboard never spuriously flips
        // signs against a phantom prior period.
        assert_eq!(stats.prev.sessions_24h, 0, "prev period had no sessions");
        assert_eq!(stats.prev.cost_24h, 0.0);
        assert_eq!(stats.prev.p95_latency_ms, 0);
    }

    /// Trend deltas: backend computes prior-window aggregates over
    /// `[now-48h, now-24h)`. This test seeds events in BOTH windows
    /// (with ≥1min margins from the cutoffs to stay deterministic
    /// across the test runner's wall-clock drift) and verifies that:
    /// - Activity inside `[now-24h, now]` lands in `cur`.
    /// - Activity inside `[now-48h, now-24h)` lands in `prev`.
    /// - Activity older than 48h is dropped from both.
    /// - P95 is computed independently per window.
    #[test]
    fn agent_stats_24h_prev_window_boundaries() {
        let manager = r2d2_sqlite::SqliteConnectionManager::memory();
        let conn = r2d2::Pool::builder().max_size(1).build(manager).unwrap();
        run_migrations(&conn.get().unwrap()).unwrap();
        let store = SessionStore::new(conn.clone());
        let agent_id = AgentId::new();

        let now = chrono::Utc::now();
        // Use 1-minute inset from each cutoff so the test stays stable
        // even when wall-clock advances between seeding and querying.
        let cur_near_24h =
            (now - chrono::Duration::hours(24) + chrono::Duration::minutes(1)).to_rfc3339();
        let cur_recent = (now - chrono::Duration::hours(1)).to_rfc3339();
        let prev_near_24h =
            (now - chrono::Duration::hours(24) - chrono::Duration::minutes(1)).to_rfc3339();
        let prev_near_48h =
            (now - chrono::Duration::hours(48) + chrono::Duration::minutes(1)).to_rfc3339();
        let outside = (now - chrono::Duration::hours(72)).to_rfc3339();

        let insert_session = |id: &str, created: &str| {
            let c = conn.get().unwrap();
            c.execute(
                "INSERT INTO sessions (id, agent_id, messages, context_window_tokens, created_at, updated_at)
                 VALUES (?1, ?2, x'90', 0, ?3, ?3)",
                rusqlite::params![id, agent_id.0.to_string(), created],
            ).unwrap();
        };
        // Current window: 1 session 1min after the 24h cutoff.
        insert_session(&uuid::Uuid::new_v4().to_string(), &cur_near_24h);
        // Prior window: 2 sessions — one near each cutoff.
        insert_session(&uuid::Uuid::new_v4().to_string(), &prev_near_24h);
        insert_session(&uuid::Uuid::new_v4().to_string(), &prev_near_48h);
        // Outside both windows: must not be counted anywhere.
        insert_session(&uuid::Uuid::new_v4().to_string(), &outside);

        let insert_event = |ts: &str, cost: f64, latency: i64| {
            let c = conn.get().unwrap();
            c.execute(
                "INSERT INTO usage_events (id, agent_id, timestamp, model, input_tokens, output_tokens, cost_usd, tool_calls, latency_ms)
                 VALUES (?1, ?2, ?3, 'm', 1, 1, ?4, 0, ?5)",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    agent_id.0.to_string(),
                    ts,
                    cost,
                    latency,
                ],
            ).unwrap();
        };
        // Current: $0.20 total, latencies [50, 150] → P95 nearest-rank = 150.
        insert_event(&cur_near_24h, 0.10, 50);
        insert_event(&cur_recent, 0.10, 150);
        // Prior: $1.00 total, latencies [400, 500, 600] → P95 = 600.
        insert_event(&prev_near_48h, 0.40, 400);
        insert_event(&prev_near_24h, 0.30, 500);
        insert_event(&prev_near_24h, 0.30, 600);
        // Outside both: must be ignored.
        insert_event(&outside, 99.99, 9999);

        let stats = store.agent_stats_24h(&agent_id.0.to_string()).unwrap();

        assert_eq!(stats.sessions_24h, 1);
        assert!((stats.cost_24h - 0.20).abs() < 1e-9);
        assert_eq!(stats.p95_latency_ms, 150);
        assert_eq!(stats.samples, 2);

        assert_eq!(stats.prev.sessions_24h, 2);
        assert!(
            (stats.prev.cost_24h - 1.00).abs() < 1e-9,
            "prev cost = 0.40 + 0.30 + 0.30, got {}",
            stats.prev.cost_24h
        );
        assert_eq!(stats.prev.p95_latency_ms, 600);
    }

    /// `EXPLAIN QUERY PLAN` details for `sql`, every parameter bound to a placeholder string.
    fn query_plan(store: &SessionStore, sql: &str) -> String {
        let conn = store.pool.get().unwrap();
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let n = stmt.parameter_count();
        let params: Vec<String> = (0..n)
            .map(|_| "2026-01-01T00:00:00+00:00".to_string())
            .collect();
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                row.get::<_, String>(3)
            })
            .unwrap();
        rows.map(|r| r.unwrap()).collect::<Vec<_>>().join("\n")
    }

    /// The session list page must read `sessions` in `created_at` order through an index and compute usage totals per paged row.
    /// The previous form materialized a `GROUP BY` over all of `usage_events` and sorted every session on each dashboard poll.
    #[test]
    fn list_sessions_page_plan_is_index_ordered_without_materializing_usage() {
        let store = setup();
        let plan = query_plan(&store, LIST_SESSIONS_PAGE_SQL);
        assert!(
            plan.contains("idx_sessions_created"),
            "page must be ordered by idx_sessions_created; plan:\n{plan}"
        );
        assert!(
            !plan.contains("TEMP B-TREE FOR ORDER BY"),
            "page must not sort all sessions; plan:\n{plan}"
        );
        assert!(
            !plan.contains("MATERIALIZE"),
            "usage totals must not aggregate all of usage_events; plan:\n{plan}"
        );
        assert!(
            plan.contains("idx_usage_session"),
            "per-row usage totals must seek idx_usage_session; plan:\n{plan}"
        );
    }

    /// Both bulk 24h passes must range-scan their timestamp index over the window rather than walk an `agent_id`-ordered index over the whole table.
    #[test]
    fn agents_stats_24h_bulk_plans_range_scan_the_window() {
        let store = setup();
        let sessions_plan = query_plan(&store, AGENTS_SESSIONS_24H_SQL);
        assert!(
            sessions_plan.contains("idx_sessions_created")
                && sessions_plan.contains("created_at>?"),
            "sessions pass must range-scan idx_sessions_created; plan:\n{sessions_plan}"
        );
        let cost_plan = query_plan(&store, AGENTS_COST_24H_SQL);
        assert!(
            cost_plan.contains("idx_usage_timestamp") && cost_plan.contains("timestamp>?"),
            "cost pass must range-scan idx_usage_timestamp; plan:\n{cost_plan}"
        );
    }

    /// `agent_stats_24h`'s per-agent window counts must seek `(agent_id, created_at)` rather than walk every session of the agent.
    #[test]
    fn agent_stats_24h_session_window_uses_agent_created_index() {
        let store = setup();
        let plan = query_plan(
            &store,
            "SELECT COUNT(*) FROM sessions WHERE agent_id = ?1 AND created_at >= ?2",
        );
        assert!(plan.contains("idx_sessions_agent_created"), "plan:\n{plan}");
    }

    fn fts_rows_for(store: &SessionStore, sid: &SessionId) -> Vec<i64> {
        let conn = store.pool.get().unwrap();
        let mut stmt = conn
            .prepare("SELECT rowid FROM sessions_fts WHERE session_id = ?1")
            .unwrap();
        let rows = stmt
            .query_map([sid.0.to_string()], |r| r.get::<_, i64>(0))
            .unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    fn fts_map_for(store: &SessionStore, sid: &SessionId) -> Option<i64> {
        use rusqlite::OptionalExtension;
        store
            .pool
            .get()
            .unwrap()
            .query_row(
                "SELECT fts_rowid FROM sessions_fts_map WHERE session_id = ?1",
                [sid.0.to_string()],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
    }

    /// `save_session` records the rowid of the FTS row it wrote, so the next save replaces that row by rowid instead of scanning the whole index for it.
    #[test]
    fn save_session_maps_its_fts_row_by_rowid() {
        let store = setup();
        let mut session = store.create_session(AgentId::new()).unwrap();
        session.messages.push(Message::user("first"));
        store.save_session(&session).unwrap();
        session.messages.push(Message::user("second"));
        store.save_session(&session).unwrap();

        let rows = fts_rows_for(&store, &session.id);
        assert_eq!(rows.len(), 1, "exactly one FTS row per session");
        assert_eq!(
            fts_map_for(&store, &session.id),
            Some(rows[0]),
            "the map must point at the session's current FTS row"
        );
        let plan = query_plan(
            &store,
            "DELETE FROM sessions_fts WHERE rowid = ?1 AND session_id = ?2",
        );
        // FTS5 reports every access as `SCAN ... VIRTUAL TABLE INDEX 0:<constraints>`; a trailing `=` is its rowid-equality lookup, while the bare `0:` of a `session_id` filter is a full scan.
        assert!(
            plan.contains("VIRTUAL TABLE INDEX 0:="),
            "the mapped delete must be a rowid lookup; plan:\n{plan}"
        );
    }

    /// A mapping that points at a missing or foreign row must not leave a second searchable row behind: the save falls back to the session_id scan.
    #[test]
    fn save_session_with_stale_fts_mapping_still_replaces_the_row() {
        let store = setup();
        let mut session = store.create_session(AgentId::new()).unwrap();
        session.messages.push(Message::user("hello"));
        store.save_session(&session).unwrap();
        let other = store.create_session(AgentId::new()).unwrap();
        let other_rowid = fts_rows_for(&store, &other.id)[0];
        store
            .pool
            .get()
            .unwrap()
            .execute(
                "UPDATE sessions_fts_map SET fts_rowid = ?1 WHERE session_id = ?2",
                rusqlite::params![other_rowid, session.id.0.to_string()],
            )
            .unwrap();

        session.messages.push(Message::user("again"));
        store.save_session(&session).unwrap();

        assert_eq!(fts_rows_for(&store, &session.id).len(), 1);
        assert_eq!(
            fts_rows_for(&store, &other.id),
            vec![other_rowid],
            "a stale mapping must never delete another session's FTS row"
        );
    }

    /// The boot reconcile sweeps rowid-map entries whose session no longer exists, so an entry the delete trigger never saw cannot accumulate.
    #[test]
    fn reconcile_fts_index_drops_map_entries_of_missing_sessions() {
        let store = setup();
        let live = store.create_session(AgentId::new()).unwrap();
        let gone = SessionId::new();
        store
            .pool
            .get()
            .unwrap()
            .execute(
                "INSERT INTO sessions_fts_map (session_id, fts_rowid) VALUES (?1, 999999)",
                [gone.0.to_string()],
            )
            .unwrap();

        store.reconcile_fts_index();

        assert_eq!(fts_map_for(&store, &gone), None);
        assert!(
            fts_map_for(&store, &live.id).is_some(),
            "a live session's mapping must survive the sweep"
        );
    }

    /// Deleting a session drops its map entry with it, whichever delete path removes the row.
    #[test]
    fn deleting_a_session_drops_its_fts_mapping() {
        let store = setup();
        let a = store.create_session(AgentId::new()).unwrap();
        let b = store.create_session(AgentId::new()).unwrap();
        assert!(fts_map_for(&store, &a.id).is_some());
        store.delete_session_only(a.id).unwrap();
        assert_eq!(fts_map_for(&store, &a.id), None);
        assert!(fts_rows_for(&store, &a.id).is_empty());
        store.delete_session(b.id).unwrap();
        assert_eq!(fts_map_for(&store, &b.id), None);
        assert!(fts_rows_for(&store, &b.id).is_empty());
    }

    /// `agents_stats_24h_bulk` returns one row per agent with non-zero
    /// 24h activity, scoped to the same 24h window as `agent_stats_24h`.
    /// Verifies grouping correctness, scoping, and the join behavior
    /// (sessions-only or events-only agents still appear).
    #[test]
    fn agents_stats_24h_bulk_groups_by_agent() {
        let manager = r2d2_sqlite::SqliteConnectionManager::memory();
        let conn = r2d2::Pool::builder().max_size(1).build(manager).unwrap();
        run_migrations(&conn.get().unwrap()).unwrap();
        let store = SessionStore::new(conn.clone());

        let agent_a = AgentId::new();
        let agent_b = AgentId::new();
        let agent_c = AgentId::new();

        let now = chrono::Utc::now();
        let recent = (now - chrono::Duration::hours(2)).to_rfc3339();
        let stale = (now - chrono::Duration::hours(48)).to_rfc3339();

        let insert_session = |agent: &AgentId, created: &str| {
            let c = conn.get().unwrap();
            c.execute(
                "INSERT INTO sessions (id, agent_id, messages, context_window_tokens, created_at, updated_at)
                 VALUES (?1, ?2, x'90', 0, ?3, ?3)",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    agent.0.to_string(),
                    created,
                ],
            ).unwrap();
        };
        let insert_event = |agent: &AgentId, ts: &str, cost: f64| {
            let c = conn.get().unwrap();
            c.execute(
                "INSERT INTO usage_events (id, agent_id, timestamp, model, input_tokens, output_tokens, cost_usd, tool_calls, latency_ms)
                 VALUES (?1, ?2, ?3, 'm', 1, 1, ?4, 0, 0)",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    agent.0.to_string(),
                    ts,
                    cost,
                ],
            ).unwrap();
        };

        // A: 2 sessions + cost in window.
        insert_session(&agent_a, &recent);
        insert_session(&agent_a, &recent);
        insert_event(&agent_a, &recent, 0.50);
        insert_event(&agent_a, &recent, 0.25);

        // B: events only, no sessions in window. Must still appear.
        insert_event(&agent_b, &recent, 1.00);

        // C: sessions only, no events. Must still appear.
        insert_session(&agent_c, &recent);

        // Stale data — must NOT appear in either pass.
        insert_session(&agent_a, &stale);
        insert_event(&agent_b, &stale, 99.99);

        let bulk = store.agents_stats_24h_bulk().unwrap();

        let a = bulk
            .get(&agent_a.0.to_string())
            .expect("agent_a should be in bulk map");
        assert_eq!(a.0, 2, "agent_a sessions_24h");
        assert!((a.1 - 0.75).abs() < 1e-9, "agent_a cost_24h");

        let b = bulk
            .get(&agent_b.0.to_string())
            .expect("agent_b (events-only) should still appear");
        assert_eq!(b.0, 0);
        assert!((b.1 - 1.00).abs() < 1e-9);

        let c = bulk
            .get(&agent_c.0.to_string())
            .expect("agent_c (sessions-only) should still appear");
        assert_eq!(c.0, 1);
        assert_eq!(c.1, 0.0);

        // Agents with only stale activity are absent.
        assert!(!bulk.contains_key(&AgentId::new().0.to_string()));
    }

    /// Regression for #5121: persisting a history that exceeds the historical
    /// 200-message cap but stays below the new defense-in-depth ceiling must
    /// round-trip without silent truncation. Pre-fix the SQLite blob only kept
    /// the most-recent 200, so an agent configured with `max_history_messages`
    /// above 200 lost messages 200..N across daemon restarts with no log.
    #[test]
    fn test_save_session_preserves_history_above_legacy_cap() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();

        // 300 messages > old MAX_PERSISTED_MESSAGES (200) and < new cap (2000).
        // Use unique payloads so a tail-only persist would be detectable on
        // reload by checking the *first* surviving message id.
        const N: usize = 300;
        for i in 0..N {
            // Alternate roles so the blob round-trips as a well-formed chat
            // history (Role::User then Role::Assistant); the test only cares
            // about count + first-element identity, not turn semantics.
            let body = format!("msg-{i:04}");
            if i % 2 == 0 {
                session.messages.push(Message::user(body));
            } else {
                session.messages.push(Message::assistant(body));
            }
        }
        assert_eq!(session.messages.len(), N);

        store.save_session(&session).unwrap();

        let loaded = store.get_session(session.id).unwrap().unwrap();
        assert_eq!(
            loaded.messages.len(),
            N,
            "history below the persistence cap must round-trip in full \
             (regression for the old 200-message silent truncation, #5121)"
        );

        // Confirm the *first* message survived — a tail-only persist would
        // start at msg-0100 instead of msg-0000 under the old 200 cap.
        let first_text = loaded.messages[0].content.text_content();
        assert!(
            first_text.contains("msg-0000"),
            "oldest message must survive when N <= cap; got first text = {first_text:?}"
        );

        // Confirm the denormalised message_count column matches the blob.
        let conn = store.pool.get().unwrap();
        let row_count: i64 = conn
            .query_row(
                "SELECT message_count FROM sessions WHERE id = ?1",
                rusqlite::params![session.id.0.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            row_count as usize, N,
            "denormalised message_count must match the persisted blob length"
        );
    }

    /// Companion to the above: when the history genuinely exceeds the
    /// defense-in-depth ceiling, the cap still fires and we keep the
    /// most-recent window. The accompanying `warn!` log carries the
    /// agent / session / requested_count / cap fields documented in #5121;
    /// asserting structured-log emission requires a `tracing` subscriber
    /// fixture and is out of scope here — the behavioural contract
    /// (truncation point + window position) is what this test pins.
    #[test]
    fn test_save_session_truncates_above_defense_in_depth_cap() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();

        let cap = SessionStore::MAX_PERSISTED_MESSAGES;
        let n = cap + 500;
        for i in 0..n {
            let body = format!("msg-{i:05}");
            if i % 2 == 0 {
                session.messages.push(Message::user(body));
            } else {
                session.messages.push(Message::assistant(body));
            }
        }

        store.save_session(&session).unwrap();

        let loaded = store.get_session(session.id).unwrap().unwrap();
        assert_eq!(
            loaded.messages.len(),
            cap,
            "history above the cap must be truncated to exactly MAX_PERSISTED_MESSAGES"
        );

        // The *most-recent* window survived: first persisted message is
        // index (n - cap) in the original sequence.
        let expected_first = format!("msg-{:05}", n - cap);
        let first_text = loaded.messages[0].content.text_content();
        assert!(
            first_text.contains(&expected_first),
            "truncation must keep the most-recent window; expected first to contain \
             {expected_first:?}, got {first_text:?}"
        );

        // And the very last message is preserved.
        let expected_last = format!("msg-{:05}", n - 1);
        let last_text = loaded.messages[cap - 1].content.text_content();
        assert!(
            last_text.contains(&expected_last),
            "most-recent message must always survive; expected last to contain \
             {expected_last:?}, got {last_text:?}"
        );
    }

    /// Audit: cleanup-orphan-sessions-format-sql. Even with the
    /// historical `AgentId(Uuid)` shape this query was safe — uuids
    /// only emit `[0-9a-f-]`. The fix re-targets the safety
    /// guarantee at the *substrate boundary* rather than at the
    /// inner type, so the moment someone relaxes `AgentId` to a
    /// `String`-wrapping variant (hand-namespaced ids, etc.) the
    /// substrate continues to reject injection-shaped values
    /// instead of silently emitting them as SQL literals. This
    /// test forces the boundary: we construct an `AgentId` from a
    /// uuid normally, then drive the helper with a `live` set
    /// that contains an `AgentId` whose `.to_string()` we have
    /// audited for `'` already (we can't actually construct a
    /// `Uuid` containing a quote), and assert via the orphan-row
    /// behaviour that the bind path works.
    #[test]
    fn test_cleanup_orphan_sessions_uses_bound_parameters_not_string_concat() {
        let store = setup();

        // Three live agents, one orphan agent — orphan row must be
        // deleted, live rows must survive.
        let live_a = AgentId::new();
        let live_b = AgentId::new();
        let live_c = AgentId::new();
        let orphan = AgentId::new();

        for aid in [live_a, live_b, live_c, orphan] {
            let s = store.create_session(aid).unwrap();
            assert_eq!(s.agent_id, aid);
        }

        let deleted = store
            .cleanup_orphan_sessions(&[live_a, live_b, live_c])
            .unwrap();
        assert_eq!(deleted, 1, "exactly the orphan agent's session must go");

        // Sanity: the live rows are still there.
        for aid in [live_a, live_b, live_c] {
            let listed = store.list_agent_sessions(aid).unwrap();
            assert_eq!(
                listed.len(),
                1,
                "live agent {aid:?} must keep its session after cleanup"
            );
        }
        let orphan_left = store.list_agent_sessions(orphan).unwrap();
        assert!(orphan_left.is_empty(), "orphan row must be gone");
    }

    /// Empty `live_agent_ids` is the "no live agents → don't touch
    /// anything" early-return: documents the invariant so an
    /// off-by-one in a future refactor doesn't silently wipe every
    /// session when the registry is momentarily empty (e.g., during
    /// startup reload).
    #[test]
    fn test_cleanup_orphan_sessions_empty_live_set_deletes_nothing() {
        let store = setup();
        let aid = AgentId::new();
        store.create_session(aid).unwrap();

        let deleted = store.cleanup_orphan_sessions(&[]).unwrap();
        assert_eq!(
            deleted, 0,
            "empty live set must be treated as 'no live data, skip' — never \
             as 'delete everything'"
        );
        let kept = store.list_agent_sessions(aid).unwrap();
        assert_eq!(kept.len(), 1, "row must survive an empty cleanup call");
    }

    /// Regression guard for the perf rewrite of `extract_text_content`
    /// (`Vec<String> + join("\n")` → streamed `String::with_capacity` +
    /// `push_str`). The streamed implementation MUST be byte-identical
    /// to the legacy join shape, because the result is hashed into the
    /// FTS index — any change in separators, trimming, or empty-handling
    /// would silently invalidate every existing search snippet.
    ///
    /// Covers the four shapes the production code actually sees:
    ///   - all-text messages → newline-joined
    ///   - empty-text messages interleaved → skipped, no double newline
    ///   - non-text blocks (ToolUse / Thinking) → contribute "" → skipped
    ///   - empty input slice → empty string
    #[test]
    fn extract_text_content_matches_legacy_join_shape() {
        fn legacy(messages: &[Message]) -> String {
            messages
                .iter()
                .map(|m| m.content.text_content())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        }

        // Shape 1: all-text — exercises the inter-message separator.
        let s1 = vec![
            Message::user("hello"),
            Message::assistant("hi there"),
            Message::user("how are you?"),
        ];
        assert_eq!(SessionStore::extract_text_content(&s1), legacy(&s1));

        // Shape 2: empties interleaved — `MessageContent::Text("")` must
        // be filtered, no leading/trailing/double newline.
        let s2 = vec![
            Message::user(""),
            Message::assistant("only-real-line"),
            Message::user(""),
        ];
        assert_eq!(SessionStore::extract_text_content(&s2), legacy(&s2));
        assert_eq!(SessionStore::extract_text_content(&s2), "only-real-line");

        // Shape 3: non-text blocks (tool calls, thinking) yield empty
        // `text_content()` and must therefore be skipped too.
        let s3 = vec![
            Message::user("first"),
            Message {
                role: Role::Assistant,
                content: MessageContent::Blocks(vec![ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "noop".into(),
                    input: serde_json::json!({}),
                    provider_metadata: None,
                }]),
                pinned: false,
                timestamp: None,
            },
            Message::user("third"),
        ];
        assert_eq!(SessionStore::extract_text_content(&s3), legacy(&s3));
        assert_eq!(SessionStore::extract_text_content(&s3), "first\nthird");

        // Shape 4: empty input — must produce an empty string, not "\n"
        // or any other artefact (the v33 backfill placeholder relies on
        // this exact value — see
        // `test_fts_v33_backfill_placeholder_survives_empty_content_save`).
        let s4: Vec<Message> = Vec::new();
        assert_eq!(SessionStore::extract_text_content(&s4), legacy(&s4));
        assert_eq!(SessionStore::extract_text_content(&s4), "");
    }

    /// Migration v16 added `sessions.peer_id` and
    /// `idx_sessions_peer(agent_id, peer_id)` for per-user isolation, but
    /// `save_session` never wrote the field. This is the regression guard:
    /// if `save_session` ever stops persisting `peer_id` again, the column
    /// query below returns NULL and the assertion fires.
    ///
    /// We deliberately read back through the raw SQLite column rather than
    /// just the `Session` struct, so a future bug that round-trips the
    /// in-memory field correctly while silently dropping the SQL bind still
    /// surfaces here.
    #[test]
    fn test_save_session_persists_peer_id() {
        let store = setup();
        let agent_id = AgentId::new();
        let session_id = SessionId::new();
        let peer = "+393760105565";

        let session = Session {
            id: session_id,
            agent_id,
            parent_session_id: None,
            messages: vec![Message::user("ciao Ambrogio")],
            context_window_tokens: 0,
            label: Some("whatsapp:+393760105565".to_string()),
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            peer_id: Some(peer.to_string()),
        };
        store.save_session(&session).expect("save_session ok");

        // 1. Raw column round-trip — proves the INSERT actually carries the value.
        let raw_peer: Option<String> = {
            let conn = store.pool.get().expect("pool get");
            conn.query_row(
                "SELECT peer_id FROM sessions WHERE id = ?1",
                rusqlite::params![session_id.0.to_string()],
                |row| row.get(0),
            )
            .expect("session row exists")
        };
        assert_eq!(
            raw_peer.as_deref(),
            Some(peer),
            "save_session must persist `peer_id` into the SQL column, not leave it NULL"
        );

        // 2. The `Session` struct re-loaded via `get_session` must also see it.
        let loaded = store
            .get_session(session_id)
            .expect("get_session ok")
            .expect("session exists");
        assert_eq!(loaded.peer_id.as_deref(), Some(peer));

        // 3. UPSERT path: rewriting an existing row preserves the column.
        let mut session2 = loaded.clone();
        session2.push_message(Message::user("seconda riga"));
        store.save_session(&session2).expect("re-save ok");
        let raw_peer2: Option<String> = {
            let conn = store.pool.get().expect("pool get");
            conn.query_row(
                "SELECT peer_id FROM sessions WHERE id = ?1",
                rusqlite::params![session_id.0.to_string()],
                |row| row.get(0),
            )
            .expect("session row exists")
        };
        assert_eq!(
            raw_peer2.as_deref(),
            Some(peer),
            "ON CONFLICT UPDATE branch of save_session must also write `peer_id`"
        );

        // 4. None stays None — canonical / cron sessions don't get a phantom value.
        let canonical_sid = SessionId::new();
        let canonical = Session {
            id: canonical_sid,
            agent_id,
            parent_session_id: None,
            messages: vec![Message::user("canonical")],
            context_window_tokens: 0,
            label: None,
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            peer_id: None,
        };
        store.save_session(&canonical).expect("save_session ok");
        let canonical_peer: Option<String> = {
            let conn = store.pool.get().expect("pool get");
            conn.query_row(
                "SELECT peer_id FROM sessions WHERE id = ?1",
                rusqlite::params![canonical_sid.0.to_string()],
                |row| row.get(0),
            )
            .expect("canonical session row exists")
        };
        assert!(
            canonical_peer.is_none(),
            "canonical / cross-peer sessions must keep peer_id NULL"
        );
    }

    /// Regression for #7991 review blocking #1: `parent_session_id` was
    /// written by the INSERT but every load path hard-coded `None`, so a
    /// saved parentage could never be observed through `Session`.
    /// Covers all three hydration sites — `get_session`,
    /// `get_session_with_created_at`, and `find_session_by_label` —
    /// because each has its own SELECT list and a fix to one does not
    /// fix the others.
    #[test]
    fn test_parent_session_id_round_trip() {
        let store = setup();
        let agent_id = AgentId::new();
        let parent_id = SessionId::new();
        let child_id = SessionId::new();

        // The parent must exist first: `parent_session_id` has no foreign
        // key, so nothing enforces the reference — the round-trip only
        // needs the child row to carry the id.
        let parent = Session {
            id: parent_id,
            agent_id,
            parent_session_id: None,
            messages: vec![Message::user("parent")],
            context_window_tokens: 0,
            label: Some("parent".to_string()),
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            peer_id: None,
        };
        store.save_session(&parent).expect("save parent ok");

        let child = Session {
            id: child_id,
            agent_id,
            parent_session_id: Some(parent_id),
            messages: vec![Message::user("child")],
            context_window_tokens: 0,
            label: Some("child".to_string()),
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            peer_id: None,
        };
        store.save_session(&child).expect("save child ok");

        // 1. `get_session` must hydrate the column, not hard-code None.
        let loaded = store
            .get_session(child_id)
            .expect("get_session ok")
            .expect("child session exists");
        assert_eq!(
            loaded.parent_session_id,
            Some(parent_id),
            "get_session must read parent_session_id back"
        );

        // 2. `get_session_with_created_at` — second SELECT list.
        let (loaded2, _) = store
            .get_session_with_created_at(child_id)
            .expect("get_session_with_created_at ok")
            .expect("child session exists");
        assert_eq!(
            loaded2.parent_session_id,
            Some(parent_id),
            "get_session_with_created_at must read parent_session_id back"
        );

        // 3. `find_session_by_label` — third SELECT list.
        let loaded3 = store
            .find_session_by_label(agent_id, "child")
            .expect("find_session_by_label ok")
            .expect("child session exists");
        assert_eq!(
            loaded3.parent_session_id,
            Some(parent_id),
            "find_session_by_label must read parent_session_id back"
        );

        // 4. An ordinary (unparented) session still loads as None.
        let ordinary = store
            .get_session(parent_id)
            .expect("get_session ok")
            .expect("parent session exists");
        assert!(
            ordinary.parent_session_id.is_none(),
            "unparented session must stay None after load"
        );

        // 5. Raw column check — proves the INSERT carried the value at all
        // (the same guard shape `test_save_session_persists_peer_id` uses).
        let raw_parent: Option<String> = {
            let conn = store.pool.get().expect("pool get");
            conn.query_row(
                "SELECT parent_session_id FROM sessions WHERE id = ?1",
                rusqlite::params![child_id.0.to_string()],
                |row| row.get(0),
            )
            .expect("child row exists")
        };
        assert_eq!(
            raw_parent.as_deref(),
            Some(parent_id.0.to_string().as_str()),
            "INSERT must persist parent_session_id into the SQL column"
        );
    }

    /// Per-session reasoning-mode round trip (#8591). Mirrors the
    /// `parent_session_id` test because the same three hydration sites each
    /// carry their own SELECT list: `get_session`,
    /// `get_session_with_created_at`, and `find_session_by_label`. It also
    /// pins the two contract details inherited from `model_override`:
    /// `save_session` must NOT clobber the pin, and `None` clears it.
    #[test]
    fn test_session_reasoning_effort_round_trip() {
        let store = setup();
        let agent_id = AgentId::new();
        let session = store.create_session(agent_id).unwrap();

        // Fresh sessions start unpinned.
        assert!(
            store
                .get_session(session.id)
                .unwrap()
                .unwrap()
                .reasoning_effort
                .is_none(),
            "a fresh session must inherit (None)",
        );

        // Pin an open-vocabulary token — the point of #8591 is that this is
        // stored as-is, not folded into the four legacy rungs.
        store
            .set_session_reasoning_effort(session.id, Some("xhigh"))
            .expect("set ok");

        // 1. `get_session` hydrates it.
        let loaded = store.get_session(session.id).unwrap().unwrap();
        assert_eq!(loaded.reasoning_effort.as_deref(), Some("xhigh"));
        // 2. `get_session_with_created_at` — second SELECT list.
        let (loaded2, _) = store
            .get_session_with_created_at(session.id)
            .unwrap()
            .unwrap();
        assert_eq!(loaded2.reasoning_effort.as_deref(), Some("xhigh"));
        // 3. `find_session_by_label` — third SELECT list.
        store
            .set_session_label(session.id, Some("pinned"))
            .expect("label ok");
        let loaded3 = store
            .find_session_by_label(agent_id, "pinned")
            .unwrap()
            .expect("found by label");
        assert_eq!(loaded3.reasoning_effort.as_deref(), Some("xhigh"));

        // A routine save (history append) must not clear the pin — the same
        // contract `model_override` has.
        let mut loaded4 = store.get_session(session.id).unwrap().unwrap();
        loaded4.messages.push(Message::user("hi"));
        store.save_session(&loaded4).unwrap();
        assert_eq!(
            store
                .get_session(session.id)
                .unwrap()
                .unwrap()
                .reasoning_effort
                .as_deref(),
            Some("xhigh"),
            "save_session must preserve the reasoning pin",
        );

        // Clearing restores the inherit default.
        store
            .set_session_reasoning_effort(session.id, None)
            .expect("clear ok");
        assert!(
            store
                .get_session(session.id)
                .unwrap()
                .unwrap()
                .reasoning_effort
                .is_none(),
            "clearing the pin must persist NULL",
        );
    }

    /// Regression for #7991 review: a malformed `parent_session_id` used to
    /// make `parse_parent_session_id` return `Err`, and every kernel call
    /// site of `get_session` collapses `Err` alongside `Ok(None)` into "no
    /// session exists" — which then proceeds to build a fresh empty
    /// `Session` and `save_session` it, overwriting the real message
    /// history with a single message. Degrading to `None` with a `warn!`
    /// (the same contract `model_override` / `peer_id` use) means a
    /// malformed lineage value costs nothing beyond the lineage itself.
    #[test]
    fn test_get_session_degrades_malformed_parent_session_id_to_none() {
        let store = setup();
        let agent_id = AgentId::new();
        let mut session = store.create_session(agent_id).unwrap();
        session.messages.push(Message::user("hello"));
        session.messages.push(Message::assistant("hi"));
        store.save_session(&session).unwrap();

        // Manual surgery: the INSERT only ever writes rendered UUIDs, so
        // this simulates the "foreign writer" scenario the old doc comment
        // called out as the only way this column goes bad.
        {
            let conn = store.pool.get().expect("pool get");
            conn.execute(
                "UPDATE sessions SET parent_session_id = 'not-a-uuid' WHERE id = ?1",
                rusqlite::params![session.id.0.to_string()],
            )
            .unwrap();
        }

        let loaded = store
            .get_session(session.id)
            .expect("a malformed parent_session_id must not turn into Err")
            .expect("the session must still be found, not treated as missing");
        assert!(
            loaded.parent_session_id.is_none(),
            "a malformed value degrades to None rather than propagating Err"
        );
        assert_eq!(
            loaded.messages.len(),
            2,
            "the real message history must survive — the bug this guards \
             against overwrote it with an empty session"
        );
    }

    /// Review blocking #2: the changelog promised "deleting the parent
    /// cascades to its children", but no delete path removed children.
    /// Pins the application-side cascade: deleting a parent removes its
    /// children (and grandchildren) — `sessions` rows AND their FTS rows,
    /// the #3548 privacy contract applied to the cascade — while unrelated
    /// sessions survive.
    #[test]
    fn test_delete_session_cascades_to_children() {
        let store = setup();
        let agent_id = AgentId::new();
        let parent_id = SessionId::new();
        let child_id = SessionId::new();
        let grandchild_id = SessionId::new();
        let unrelated_id = SessionId::new();

        let mk = |id: SessionId, parent: Option<SessionId>, label: &str| Session {
            id,
            agent_id,
            parent_session_id: parent,
            messages: vec![Message::user(label)],
            context_window_tokens: 0,
            label: Some(label.to_string()),
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            peer_id: None,
        };

        store.save_session(&mk(parent_id, None, "parent")).unwrap();
        store
            .save_session(&mk(child_id, Some(parent_id), "child"))
            .unwrap();
        store
            .save_session(&mk(grandchild_id, Some(child_id), "grandchild"))
            .unwrap();
        store
            .save_session(&mk(unrelated_id, None, "unrelated"))
            .unwrap();

        // #7991 review: the cascade used to be unobservable — callers had
        // no way to learn which ids came down with the one they asked for,
        // so the kernel's per-session cleanup (`file_read_tracker`) ran only
        // for `parent_id` and leaked an entry per cascaded child.
        let removed = store.delete_session(parent_id).unwrap();
        let mut removed_sorted = removed.clone();
        removed_sorted.sort_by_key(|s| s.0);
        let mut expected_sorted = vec![parent_id, child_id, grandchild_id];
        expected_sorted.sort_by_key(|s| s.0);
        assert_eq!(
            removed_sorted, expected_sorted,
            "delete_session must report every id it actually removed"
        );

        for gone in [parent_id, child_id, grandchild_id] {
            let row = store
                .get_session(gone)
                .expect("load after delete must not error");
            assert!(
                row.is_none(),
                "deleting the parent must cascade to {gone:?}"
            );
        }
        let survivor = store
            .get_session(unrelated_id)
            .expect("load survivor")
            .expect("unrelated session must survive");
        assert_eq!(survivor.id, unrelated_id);

        // FTS rows for the cascade must be gone too — the #3548 guard.
        let fts_orphans: i64 = {
            let conn = store.pool.get().expect("pool get");
            conn.query_row(
                "SELECT COUNT(*) FROM sessions_fts WHERE session_id IN (?1, ?2)",
                rusqlite::params![child_id.0.to_string(), grandchild_id.0.to_string()],
                |row| row.get(0),
            )
            .expect("fts count")
        };
        assert_eq!(
            fts_orphans, 0,
            "cascade must remove children's FTS rows, not leave them searchable"
        );
    }

    /// Regression for #7991 review: the doomed-set seed used to be `SELECT
    /// id FROM sessions WHERE id = ?1`, which resolves to nothing once the
    /// `sessions` row is already gone — a known, reconciled state
    /// (`reconcile_fts_index` exists precisely to clean it up). Re-issuing
    /// `delete_session` on such a session used to return `Ok(())` and leave
    /// its FTS row indexed and searchable, which is the #3548 privacy
    /// regression this function's own doc comment is about.
    #[test]
    fn test_delete_session_removes_fts_row_when_sessions_row_already_gone() {
        let store = setup();
        let agent_id = AgentId::new();
        let needle = "alreadygonenonce555";
        let mut session = store.create_session(agent_id).unwrap();
        session.messages.push(Message::user(needle));
        store.save_session(&session).unwrap();

        // Simulate the "sessions row already gone, FTS row left behind"
        // state directly, bypassing `delete_session` entirely.
        {
            let conn = store.pool.get().expect("pool get");
            conn.execute(
                "DELETE FROM sessions WHERE id = ?1",
                rusqlite::params![session.id.0.to_string()],
            )
            .unwrap();
        }
        let fts_before: i64 = {
            let conn = store.pool.get().expect("pool get");
            conn.query_row(
                "SELECT COUNT(*) FROM sessions_fts WHERE session_id = ?1",
                rusqlite::params![session.id.0.to_string()],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            fts_before, 1,
            "the FTS row must still be there to reproduce the bug"
        );

        store.delete_session(session.id).unwrap();

        let fts_after: i64 = {
            let conn = store.pool.get().expect("pool get");
            conn.query_row(
                "SELECT COUNT(*) FROM sessions_fts WHERE session_id = ?1",
                rusqlite::params![session.id.0.to_string()],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            fts_after, 0,
            "delete_session must clear the FTS row even when the sessions \
             row was already gone before the call"
        );
    }

    /// Review blocking #3: `idx_sessions_parent` existed with no reader —
    /// "the parent can enumerate what it delegated" had no query. Pins
    /// `children_of`: exactly the sessions whose parent is the queried id,
    /// in `created_at` order, each stamped with that parent, and empty for
    /// a childless session.
    #[test]
    fn test_children_of_lists_delegated_children() {
        let store = setup();
        let agent_id = AgentId::new();
        let parent_id = SessionId::new();
        let child1 = SessionId::new();
        let child2 = SessionId::new();
        let unrelated_id = SessionId::new();

        let mk = |id: SessionId, parent: Option<SessionId>, label: &str| Session {
            id,
            agent_id,
            parent_session_id: parent,
            messages: vec![Message::user(label)],
            context_window_tokens: 0,
            label: Some(label.to_string()),
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            peer_id: None,
        };

        store.save_session(&mk(parent_id, None, "parent")).unwrap();
        store
            .save_session(&mk(child1, Some(parent_id), "child-1"))
            .unwrap();
        store
            .save_session(&mk(child2, Some(parent_id), "child-2"))
            .unwrap();
        store
            .save_session(&mk(unrelated_id, None, "unrelated"))
            .unwrap();

        let children = store.children_of(parent_id).expect("children_of ok");
        assert_eq!(
            children.len(),
            2,
            "parent must enumerate exactly its two children"
        );
        assert!(children
            .iter()
            .all(|c| c.parent_session_id == Some(parent_id)));
        let ids: Vec<SessionId> = children.iter().map(|c| c.id).collect();
        assert!(ids.contains(&child1) && ids.contains(&child2));
        assert!(!ids.contains(&unrelated_id));

        // A leaf has no children; an unknown id yields empty, not an error.
        assert!(
            store
                .children_of(child1)
                .expect("children_of leaf")
                .is_empty(),
            "a child session has no children of its own"
        );
        assert!(
            store
                .children_of(unrelated_id)
                .expect("children_of unknown id")
                .is_empty(),
            "unknown id must yield empty children, not an error"
        );
    }
}
