//! [`kernel_handle::SessionWriter`] — splice content blocks into an agent's current session.
//! Used by the API attachment-upload path to inject image / file blocks ahead of the next user turn so the agent can refer to them by name.
//! Falls back to a fresh session on miss (rare; only when the registered session id has been pruned).
//!
//! Also home to [`LibreFangKernel::record_published_channel_delivery`], the writer that a scheduled delivery uses to leave a record of what it published in the target conversation's session.
//! It lives next to `append_to_session` because the two share one lock discipline and must not drift apart.

use librefang_runtime::kernel_handle;
use librefang_types::agent::{AgentId, SessionId};
use librefang_types::message::{Message, MessageContent, Role};

use super::super::LibreFangKernel;

/// How far back [`record_published_channel_delivery`] looks for an envelope already written by `channel_send` for the same publication.
///
/// This is a cost ceiling, not a semantic boundary: publication and delivery are seconds apart, so twenty messages is far more than any plausible burst of inbound traffic between them.
/// Missing the dedupe costs one extra line in a transcript — nothing is lost, nothing leaks.
const MIRROR_DEDUPE_WINDOW: usize = 20;

/// What [`LibreFangKernel::record_published_channel_delivery`] ended up doing.
///
/// Returned rather than logged so the caller can name the outcome in its own log line, with its own source label, without re-stating the resolution rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordingOutcome {
    /// The publication was appended to the conversation's session and saved.
    Recorded(SessionId),
    /// An identical `channel_send` mirror for this text was already there.
    Duplicate(SessionId),
    /// The message was staged but the session could not be saved.
    SaveFailed(SessionId),
    /// A turn is running on the chat's owning agent, so the record was skipped rather than made to wait.
    Busy(SessionId),
    /// No agent owns this channel/chat, so there is no session to write to.
    NoOwner,
}

/// Result of staging a message into a session and saving it.
///
/// `SessionWriter::append_to_session` returns nothing, so it can only log a failed save; a caller that *reports* the outcome — the publication record — has to know whether the row actually landed.
struct AppendOutcome {
    total_messages: usize,
    save_error: Option<String>,
}

/// The envelope `channel_send` writes into a chat's session for an outbound message (#4824), reproduced byte for byte.
///
/// Two writers describe one class of event — "an agent published this text into this chat" — so they must produce one shape.
/// A parser-free field such as `"kind":"cron"` was considered and rejected: no consumer reads it, and a second shape is how two writers start disagreeing about the same event.
/// The provable equality with the mirror is pinned by `cron_delivery_mirror_parity_test` in `librefang-api`.
fn publication_envelope(from: AgentId, body: &str) -> String {
    format!(
        "{{\"mirror_from\":{},\"body\":{}}}",
        serde_json::to_string(&from.to_string()).unwrap_or_else(|_| "\"unknown\"".to_string()),
        serde_json::to_string(body).unwrap_or_else(|_| "\"\"".to_string()),
    )
}

/// `(mirror_from, body)` when `text` is a mirror envelope, `None` for any other text (a real user message, an attachment-only message, plain prose).
fn parse_envelope(text: &str) -> Option<(String, String)> {
    #[derive(serde::Deserialize)]
    struct Envelope {
        mirror_from: String,
        body: String,
    }
    serde_json::from_str::<Envelope>(text)
        .ok()
        .map(|envelope| (envelope.mirror_from, envelope.body))
}

/// Does the session's tail already carry this exact publication?
///
/// Walks backwards from the newest message and stops at the first `Assistant` message (a real turn in this conversation means anything before it is history, not this publication) or after [`MIRROR_DEDUPE_WINDOW`] messages.
/// Every envelope in that stretch is compared, not only the newest one: two agents can publish the same text, and stopping at the first envelope would then miss the other agent's copy and record the text twice.
///
/// Non-envelope `User` messages are skipped rather than treated as a boundary.
/// The live case this dedupe exists for is exactly the one where the inbound router slipped a new inbound message into the chat between `channel_send`'s mirror and this delivery — it takes `agent_msg_locks[owner]`, which the turn just released, so comparing only against the newest message would miss there.
/// Stopping at `Assistant` is what keeps the rule honest the other way: a publication that repeats identical text on a schedule must record again after a real turn, or the transcript would show one publication where a human saw the message a dozen times.
fn tail_holds_publication(messages: &[Message], from: AgentId, body: &str) -> bool {
    let from = from.to_string();
    for message in messages.iter().rev().take(MIRROR_DEDUPE_WINDOW) {
        if message.role == Role::Assistant {
            return false;
        }
        if message.role != Role::User {
            continue;
        }
        let MessageContent::Text(text) = &message.content else {
            continue;
        };
        let Some((mirror_from, mirrored_body)) = parse_envelope(text) else {
            continue;
        };
        if mirror_from == from && mirrored_body == body {
            return true;
        }
    }
    false
}

impl LibreFangKernel {
    /// Leave a record of a published channel delivery in the target conversation's session, so the next turn in that chat knows what was sent.
    ///
    /// `body` is the exact text that went over the wire; `origin` is the agent that produced it, not the conversation's owner.
    /// `source` is a label for logs and diagnostics only — it never enters the envelope and never influences which session is chosen; cron passes the job name, a forward path would pass `task <id>`.
    ///
    /// Writes to the **owner's** session, resolved the same way inbound dispatch resolves it (`[[bindings]]` first, then the channel's `default_agent`).
    /// Writing to the producing agent's canonical session instead would be worse than not writing at all: the next inbound message in this chat lands in the owner's channel session, so the publication would sit in a session nobody ever reads.
    /// The accepted consequence is that a publication aimed at a chat that never received an inbound message now creates that session — bounded by `NoOwner` when the channel has neither a binding nor a `default_agent`.
    ///
    /// Lock discipline: `agent_msg_locks[owner]` **then** `session_msg_locks[sid]` when `sid` is not the owner's canonical session.
    /// That is the global acquisition order (`send_message_full`, `cron_prune_session`, `reset_one_session`), and taking it is what keeps the write from landing under a turn that is in flight on the same session: an override turn (`session_id_override`) holds only `session_msg_locks[sid]`, and its final `save_session` is a last-writer-wins upsert that would otherwise erase this record — the #8868 failure mode.
    /// Both locks are taken **without waiting**.
    /// A record is an annotation on a message that was already delivered, and every attempt to bound the wait instead — 10 s, a minute, a budget per fire — either expired during a healthy turn or multiplied the cost across the fire's targets.
    /// A chat whose owning agent has a turn in flight is therefore skipped with a `warn!` and the fire moves on.
    /// Which chats that covers depends on the turn: a canonical turn holds `agent_msg_locks[owner]` and skips every chat of that agent, while a channel turn holds only `session_msg_locks[sid]` and skips its own chat alone.
    /// Waiting for a turn is what this method no longer does; the only time it adds is one session read and one SQLite write, the latter bounded by the substrate's own busy timeout.
    ///
    /// The `held_agent_locks::scope` wrapper is load-bearing, not decoration: `append_message_to_session` skips re-locking only when it sees `is_held(owner)` on this task, and the registries are task-locals that do not exist outside a scope.
    /// Without it the write would try to take the lock this very future holds and park the worker forever.
    pub(crate) async fn record_published_channel_delivery(
        &self,
        origin: AgentId,
        source: &str,
        channel: &str,
        recipient: &str,
        account_id: Option<&str>,
        body: &str,
    ) -> RecordingOutcome {
        use librefang_runtime::held_agent_locks;
        use librefang_runtime::kernel_handle::ChannelSender as _;

        let owner = match self.resolve_channel_owner(channel, recipient, account_id) {
            Some(owner) => owner,
            None => {
                // `warn!`, not `debug!`: the message reached the human and the chat's history says nothing about it.
                // That silence is what #8862 was about on the `channel_send` side.
                tracing::warn!(
                    source = %source,
                    channel,
                    recipient,
                    "publication record: no channel owner agent found, skipping"
                );
                return RecordingOutcome::NoOwner;
            }
        };

        // A sidecar instance name (`bot-a`) is not a session scope anywhere else — inbound dispatch, `channel_session_id` and the bridge's `/new` all use the channel *type*.
        // Resolving it back keeps this record in the chat's session instead of `<instance>:<chat>` (#8862).
        let scope_channel = self
            .channel_scope_name(channel)
            .unwrap_or_else(|| channel.to_string());
        let session_id = Self::channel_session_id(owner, &scope_channel, Some(recipient), false);
        let canonical_session_id = self
            .agents
            .registry
            .get(owner)
            .map(|entry| entry.session_id);

        held_agent_locks::scope(async {
            let agent_lock = self
                .agents
                .agent_msg_locks
                .entry(owner)
                .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
                .clone();
            // Re-entry guard, the #5126 shape: when *this task* already holds the
            // owner's lock — a caller that records from inside its own turn — a
            // non-blocking acquisition would fail against itself and report a busy
            // chat that does not exist.
            //
            // This is only correct because `held_agent_locks::scope` shares the
            // outer frame's registry instead of allocating a fresh one; if it ever
            // started shadowing, this branch would silently become dead and every
            // in-turn record would report `Busy`.
            let already_held = held_agent_locks::is_held(owner);
            let _agent_guard = if already_held {
                None
            } else {
                match agent_lock.try_lock_owned() {
                    Ok(guard) => Some(guard),
                    Err(_) => {
                        tracing::warn!(
                            source = %source,
                            channel,
                            recipient,
                            session_id = %session_id,
                            "publication record: a turn is running on this agent, skipping the record"
                        );
                        return RecordingOutcome::Busy(session_id);
                    }
                }
            };
            let _held_agent = held_agent_locks::HeldLockGuard::register(owner);

            // Declared after the agent guard so drop order is session-then-agent, the reverse of acquisition.
            let _session_locks = if canonical_session_id == Some(session_id)
                || held_agent_locks::is_session_held(session_id)
            {
                None
            } else {
                let session_lock = self
                    .agents
                    .session_msg_locks
                    .entry(session_id)
                    .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
                    .clone();
                match session_lock.try_lock_owned() {
                    Ok(guard) => {
                        let held = held_agent_locks::HeldSessionLockGuard::register(session_id);
                        Some((guard, held))
                    }
                    Err(_) => {
                        tracing::warn!(
                            source = %source,
                            session_id = %session_id,
                            "publication record: a turn is running on this agent, skipping the record"
                        );
                        return RecordingOutcome::Busy(session_id);
                    }
                }
            };

            let existing = self
                .memory
                .substrate
                .get_session_async(session_id)
                .await
                .ok()
                .flatten();
            if existing
                .as_ref()
                .is_some_and(|session| tail_holds_publication(&session.messages, origin, body))
            {
                tracing::debug!(
                    source = %source,
                    session_id = %session_id,
                    "publication record: an identical mirror already covers this text"
                );
                return RecordingOutcome::Duplicate(session_id);
            }

            // `Role::User`, matching the `channel_send` mirror: the text was published *into* this conversation, not generated in it.
            // An `Assistant` message here would attribute the text to the session's owner (frequently a different agent) and fabricate a turn with no tool calls behind it.
            let message = Message {
                role: Role::User,
                content: MessageContent::Text(publication_envelope(origin, body)),
                pinned: false,
                timestamp: Some(chrono::Utc::now()),
            };

            let append = self.append_message_to_session(session_id, owner, message);
            match append.save_error {
                Some(error) => {
                    tracing::warn!(
                        source = %source,
                        session_id = %session_id,
                        error = %error,
                        "publication record: failed to save the conversation session"
                    );
                    RecordingOutcome::SaveFailed(session_id)
                }
                None => {
                    tracing::debug!(
                        source = %source,
                        session_id = %session_id,
                        origin = %origin,
                        "publication record: appended to the conversation session"
                    );
                    RecordingOutcome::Recorded(session_id)
                }
            }
        })
        .await
    }

    /// The body of [`kernel_handle::SessionWriter::append_to_session`], with the save result returned instead of only logged.
    ///
    /// `already_held` is the #5126 self-re-entry guard: when this task holds `agent_msg_locks[agent_id]` (an outer `send_message_full` frame, or the publication record that took it itself), re-acquiring would self-deadlock — `block_in_place` runs on the same task and does not release the held async mutex.
    /// The lockless path is still exclusive: holding the lock implies no other writer exists for the duration.
    fn append_message_to_session(
        &self,
        session_id: SessionId,
        agent_id: AgentId,
        message: Message,
    ) -> AppendOutcome {
        use librefang_runtime::held_agent_locks;

        let already_held = held_agent_locks::is_held(agent_id);
        let _guard: Option<tokio::sync::OwnedMutexGuard<()>> = if already_held {
            None
        } else {
            let lock = self
                .agents
                .agent_msg_locks
                .entry(agent_id)
                .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
                .clone();
            Some(tokio::task::block_in_place(|| lock.blocking_lock_owned()))
        };

        let mut session = match self.memory.substrate.get_session(session_id) {
            Ok(Some(s)) => s,
            _ => librefang_memory::session::Session {
                id: session_id,
                agent_id,
                parent_session_id: None,
                messages: Vec::new(),
                context_window_tokens: 0,
                label: None,
                model_override: None,
                reasoning_effort: None,
                messages_generation: 0,
                last_repaired_generation: None,
                peer_id: None,
            },
        };

        session.push_message(message);
        let total_messages = session.messages.len();

        AppendOutcome {
            total_messages,
            save_error: self
                .memory
                .substrate
                .save_session(&session)
                .err()
                .map(|e| e.to_string()),
        }
    }
}

impl kernel_handle::SessionWriter for LibreFangKernel {
    /// Serializes with the inbound-router and any concurrent mirror call on
    /// the same agent by acquiring `agent_msg_locks[agent_id]`.
    ///
    /// Using the agent-scoped lock (same key space as `send_message_full`'s
    /// no-override path) ensures that a concurrent `channel_send` mirror and
    /// the live inbound-routing session write cannot race the same JSONL
    /// append.  `session_msg_locks[session_id]` is a *different* key space
    /// and would not exclude the inbound-router writer.
    ///
    /// `block_in_place` is used instead of `blocking_lock()` so this method
    /// is safe to call from both async worker threads and `spawn_blocking`
    /// threads without panicking.  The SQLite write underneath is still
    /// synchronous; `block_in_place` parks the async worker while it runs.
    fn append_to_session(
        &self,
        session_id: librefang_types::agent::SessionId,
        agent_id: librefang_types::agent::AgentId,
        message: librefang_types::message::Message,
    ) {
        // The lock discipline and the #5126 self-re-entry guard live in `append_message_to_session`, shared with the publication record, which needs the save result this trait method has no way to return.
        let outcome = self.append_message_to_session(session_id, agent_id, message);
        match outcome.save_error {
            Some(e) => tracing::warn!(
                agent_id = ?agent_id,
                session_id = ?session_id,
                total_messages = outcome.total_messages,
                error = %e,
                "append_to_session: failed to save session"
            ),
            None => tracing::debug!(
                agent_id = ?agent_id,
                session_id = ?session_id,
                total_messages = outcome.total_messages,
                "append_to_session: mirrored channel_send into session"
            ),
        }
    }

    fn inject_attachment_blocks(
        &self,
        agent_id: librefang_types::agent::AgentId,
        session_id: librefang_types::agent::SessionId,
        blocks: Vec<librefang_types::message::ContentBlock>,
    ) {
        use librefang_types::message::{Message, MessageContent, Role};

        // Registry lookup is retained as an agent-existence guard so the
        // caller can't synthesize attachments for an unknown agent id, but
        // we deliberately do NOT use `entry.session_id` for the write —
        // that's exactly the cross-chat-leak bug this signature change
        // fixes (2026-05-20 incident: DM image landed in the agent's
        // most-recent group session). The session the blocks go into is
        // the explicit `session_id` chosen by the caller using the same
        // resolver `send_message_*` uses.
        if self.agents.registry.get(agent_id).is_none() {
            tracing::warn!(
                agent_id = ?agent_id,
                session_id = ?session_id,
                "inject_attachment_blocks: agent not found in registry"
            );
            return;
        }

        // Defense-in-depth: verify the target session belongs to this agent.
        // Mirrors kernel/messaging.rs session_id_override ownership check.
        if let Ok(Some(existing)) = self.memory.substrate.get_session(session_id) {
            if existing.agent_id != agent_id {
                tracing::warn!(
                    agent_id = ?agent_id,
                    session_id = ?session_id,
                    session_owner = ?existing.agent_id,
                    "inject_attachment_blocks: session belongs to a different agent"
                );
                return;
            }
        }

        // Serialize with any concurrent write to the same agent's session.
        // block_in_place is safe from both async worker threads and
        // spawn_blocking threads (unlike blocking_lock which panics in async).
        //
        // Same #5126 self-re-entry guard as `append_to_session`: if THIS
        // task already holds `agent_msg_locks[agent_id]` (an outer
        // `send_message_full` frame), re-acquiring would self-deadlock.
        // Today this method is only reached from the HTTP attachment-upload
        // path (a fresh task that holds no agent lock, so `is_held` is
        // `false` and behaviour is unchanged) — the guard is defensive
        // against any future in-turn caller and keeps both writer methods
        // consistent. Lockless rationale identical to `append_to_session`:
        // holding the lock already implies exclusive access, so the
        // read-modify-write is safe without re-locking.
        let already_held = librefang_runtime::held_agent_locks::is_held(agent_id);
        let _guard: Option<tokio::sync::OwnedMutexGuard<()>> = if already_held {
            None
        } else {
            let lock = self
                .agents
                .agent_msg_locks
                .entry(agent_id)
                .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
                .clone();
            Some(tokio::task::block_in_place(|| lock.blocking_lock_owned()))
        };

        let mut session = match self.memory.substrate.get_session(session_id) {
            Ok(Some(s)) => s,
            _ => librefang_memory::session::Session {
                id: session_id,
                agent_id,
                parent_session_id: None,
                messages: Vec::new(),
                context_window_tokens: 0,
                label: None,
                model_override: None,
                reasoning_effort: None,
                messages_generation: 0,
                last_repaired_generation: None,
                peer_id: None,
            },
        };

        let block_count = blocks.len();
        let block_kinds: Vec<&'static str> = blocks
            .iter()
            .map(|b| match b {
                librefang_types::message::ContentBlock::Image { .. } => "image",
                librefang_types::message::ContentBlock::Text { .. } => "text",
                librefang_types::message::ContentBlock::ImageFile { .. } => "image_file",
                librefang_types::message::ContentBlock::ToolUse { .. } => "tool_use",
                librefang_types::message::ContentBlock::ToolResult { .. } => "tool_result",
                librefang_types::message::ContentBlock::Thinking { .. } => "thinking",
                librefang_types::message::ContentBlock::Unknown => "unknown",
            })
            .collect();

        session.push_message(Message {
            role: Role::User,
            content: MessageContent::Blocks(blocks),
            pinned: false,
            timestamp: Some(chrono::Utc::now()),
        });

        let total_messages_after = session.messages.len();

        if let Err(e) = self.memory.substrate.save_session(&session) {
            tracing::warn!(
                agent_id = ?agent_id,
                session_id = ?session_id,
                block_count,
                error = %e,
                "inject_attachment_blocks: failed to save session"
            );
        } else {
            tracing::info!(
                agent_id = ?agent_id,
                session_id = ?session_id,
                block_count,
                block_kinds = ?block_kinds,
                total_messages_after,
                "inject_attachment_blocks: injected content blocks into session"
            );
        }
    }
}
