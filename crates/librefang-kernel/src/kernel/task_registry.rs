//! Async task tracker registry (#4983).
//!
//! The kernel maintains a `HashMap<TaskId, PendingTask>` so async
//! operations spawned by an agent (workflow runs today, agent delegations
//! later) can deliver their terminal result back into the originating
//! agent session as a synthetic system message — without the agent having
//! to poll, and without bricking the conversation loop while the
//! operation runs. See `librefang_types::task` for the data shapes.
//!
//! ## Design
//!
//! - **Delete on delivery** — the registry entry is removed as soon as
//!   the `TaskCompletionEvent` is built and the injection attempt has
//!   completed. There is no retention window and no replay; the session
//!   history is the durable record.
//! - **Timeout ownership is agent-side** — the kernel does not impose a
//!   global default and does not garbage-collect on its own. The agent
//!   that registered the task is responsible for cancelling it; the
//!   `[async_tasks]` config block (`default_timeout_secs`,
//!   `notify_on_timeout`) configures the spawn-side behaviour.
//! - **Error shape is `TaskStatus::Failed(String)`** — conservative free
//!   form. A richer typed-error variant will land as an additive enum
//!   arm.
//!
//! ## Lifecycle
//!
//! ```text
//!   register_async_task(agent, session, kind) -> TaskHandle
//!         |
//!         | (workflow / delegation runs in background)
//!         v
//!   complete_async_task(task_id, terminal_status)
//!         |
//!         | (looks up agent_id + session_id from the registry,
//!         |  builds TaskCompletionEvent, removes the entry,
//!         |  injects AgentLoopSignal::TaskCompleted into the
//!         |  per-(agent, session) channel via the existing #956 path)
//!         v
//!   Agent loop wakes up (or mid-turn injects) and surfaces the result.
//! ```
//!
//! `complete_async_task` is idempotent: calling it twice for the same
//! `TaskId` is a no-op on the second call (the entry was already
//! removed). This guards against retry races between the workflow engine
//! and any future supervisor that watches for terminal states.

use chrono::Utc;
use librefang_types::agent::{AgentId, SessionId};
use librefang_types::task::{TaskCompletionEvent, TaskHandle, TaskId, TaskKind, TaskStatus};
use librefang_types::tool::AgentLoopSignal;
use tracing::{debug, info, warn};

use super::messaging::SavedResponse;
use super::subsystems::events::PendingTask;
use super::LibreFangKernel;

/// Render a `TaskCompletionEvent` as the human-readable system text
/// that the wake-idle path passes to `send_message_full` as the new
/// turn's body. Mirrors `librefang_runtime::agent_loop::format_task_completion_text`
/// so the session history reads consistently regardless of which path
/// surfaced the result.
///
/// Duplicated rather than shared because the runtime crate cannot
/// re-export back into the kernel (the runtime depends on
/// `librefang-kernel-handle`, not on the kernel directly). The format
/// is stable across the two sites by convention — covered by
/// `kernel_and_runtime_renderers_produce_identical_bytes` in
/// `crates/librefang-api/tests/async_task_tracker_runtime_test.rs`
/// and `workflow_timeout_text_format_is_stable` in
/// `crates/librefang-kernel/src/kernel/handles/workflow_runner.rs`.
pub(super) fn format_task_completion_text(event: &TaskCompletionEvent) -> String {
    let kind_str = match &event.handle.kind {
        TaskKind::Workflow { run_id } => format!("workflow (run {run_id})"),
        TaskKind::Delegation { agent_id, .. } => format!("delegation to agent {agent_id}"),
        TaskKind::Process { pid } => format!("process (pid {pid})"),
    };
    let status_str = match &event.status {
        TaskStatus::Completed(value) => {
            let rendered = value.to_string();
            // When the delegation spawn spilled the result to the artifact
            // store, surface the real handle so the caller can read the
            // full content instead of receiving a truncated preview that
            // provokes a hallucinated hash.
            if let Some(handle) = value.get("artifact_handle").and_then(|v| v.as_str()) {
                let preview = librefang_types::truncate_str(&rendered, 300);
                format!(
                    "completed (full result spilled). Preview: {preview}\nUse read_artifact(\"{handle}\") to read the complete response.",
                )
            } else {
                format!("completed. Output: {rendered}")
            }
        }
        TaskStatus::Failed(msg) => {
            let preview = librefang_types::truncate_str(msg, 300);
            format!("failed: {preview}")
        }
        TaskStatus::Cancelled => "cancelled".to_string(),
        TaskStatus::Pending => "pending (unexpected in completion event)".to_string(),
        TaskStatus::Running => "running (unexpected in completion event)".to_string(),
    };
    format!(
        "[System] [ASYNC_RESULT] task {id} ({kind}) {status}",
        id = event.handle.id,
        kind = kind_str,
        status = status_str,
    )
}

impl LibreFangKernel {
    /// Register a new async task in the kernel registry and return the
    /// typed `TaskHandle` the spawning agent should stash to correlate the
    /// eventual `TaskCompletionEvent`.
    ///
    /// The caller is expected to call [`Self::complete_async_task`] when
    /// the underlying operation terminates (Ok, Err, or Cancelled).
    ///
    /// Wrapped under a `parking_lot::Mutex` rather than `DashMap` so the
    /// "look up, remove, then send" sequence in `complete_async_task` can
    /// be expressed atomically without holding a shard lock across the
    /// `try_send` boundary.
    ///
    /// **Idempotency-of-registration (#5033 review).** A `kind` that is
    /// `TaskKind::Workflow { run_id }` or `TaskKind::Delegation { agent_id,
    /// prompt_hash }` is deduped against the existing registry contents:
    /// if a matching live entry is present (same `run_id` for workflows,
    /// same `(agent_id, prompt_hash)` pair for delegations) we return the
    /// existing handle instead of minting a fresh `TaskId`. This complements
    /// the existing idempotency-of-completion contract — without it,
    /// `workflow_start` returning the same `run_id` (engine-dependent
    /// behaviour) would silently orphan one of the two registry entries
    /// at completion time. The scan is O(n) over a small in-memory map,
    /// kept cheap by the lock scope already required for insertion.
    ///
    /// **Cross-caller dedupe semantics (#5033 re-review).** The match key
    /// is purely `kind`-structural and intentionally ignores the caller
    /// `(agent_id, session_id)`. The two registration paths reach this
    /// design point from different directions:
    ///
    /// - **Workflow**: `run_id` is minted 1:1 by `WorkflowEngine::create_run`
    ///   so two distinct sessions cannot legitimately race on the same
    ///   id. The single production caller (`start_workflow_async_tracked`
    ///   in `kernel/handles/workflow_runner.rs`) calls `create_run`
    ///   immediately before this registration, so the only way a second
    ///   caller could match an existing workflow entry is if it
    ///   re-registers against the same engine run — in which case sharing
    ///   the handle is the correct behaviour, not a bug.
    /// - **Delegation**: `prompt_hash` is opaque to the kernel (see the
    ///   docstring at `librefang_types::task::TaskKind::Delegation`) and
    ///   chosen by the caller. Two callers sending the same
    ///   `(target_agent, prompt_hash)` will share a single registry
    ///   handle and the completion event will be delivered to **only the
    ///   first caller's `(agent_id, session_id)`** (whichever attached
    ///   the registry entry). This is the documented contract: dedupe is
    ///   cross-session-idempotent across the `prompt_hash` namespace.
    ///   Callers that need per-session isolation must salt their
    ///   `prompt_hash` (e.g. include the calling session id in the hash
    ///   input) — the kernel does not silently distinguish them.
    ///
    /// Picking `kind`-only over `(kind, caller)` was deliberate: salting
    /// is cheap at the caller side, and the alternative (silently minting
    /// two entries for one underlying delegation) leaks a phantom pending
    /// task in the registry when the upstream operation is idempotent on
    /// its side too. The cross-session share is pinned by the test
    /// `register_dedupe_is_cross_session_for_delegation_kind` in
    /// `crates/librefang-kernel/tests/async_task_tracker_test.rs`.
    pub fn register_async_task(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
        kind: TaskKind,
        chat_id: Option<String>,
    ) -> TaskHandle {
        self.register_async_task_inner(agent_id, session_id, kind, chat_id, None)
            .0
    }

    /// [`Self::register_async_task`] that also records the adapter instance the
    /// originating turn arrived on, so a completion forward addresses the bot the
    /// conversation belongs to instead of the agent's home adapter.
    pub fn register_async_task_on(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
        kind: TaskKind,
        chat_id: Option<String>,
        account_id: Option<String>,
    ) -> TaskHandle {
        self.register_async_task_inner(agent_id, session_id, kind, chat_id, account_id)
            .0
    }

    /// [`Self::register_async_task`] that also reports whether this call created the registry entry (`true`) or returned an existing one through the `kind` dedupe (`false`).
    ///
    /// Callers that start the underlying work themselves (the async `agent_send` path) must not start it again when `created` is `false`: the operation is already in flight and its single completion event is shared.
    pub(crate) fn register_async_task_inner(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
        kind: TaskKind,
        chat_id: Option<String>,
        account_id: Option<String>,
    ) -> (TaskHandle, bool) {
        let mut guard = self.events.async_tasks.lock();

        // Dedupe by `kind`. The match is structural — same run_id for a
        // workflow, same (agent, prompt_hash) for a delegation — and
        // deliberately ignores the caller `(agent_id, session_id)`. See
        // the docstring on `register_async_task` for the cross-session
        // share contract. Callers that legitimately want two distinct
        // registrations against the same underlying operation should
        // pass a distinguishing field (different prompt_hash for
        // delegations); workflow registrations are 1:1 with engine run
        // ids by construction.
        let existing = guard.values().find_map(|pending| {
            let matches = match (&pending.handle.kind, &kind) {
                (TaskKind::Workflow { run_id: a }, TaskKind::Workflow { run_id: b }) => a == b,
                (
                    TaskKind::Delegation {
                        agent_id: a_agent,
                        prompt_hash: a_hash,
                    },
                    TaskKind::Delegation {
                        agent_id: b_agent,
                        prompt_hash: b_hash,
                    },
                ) => a_agent == b_agent && a_hash == b_hash,
                // Two registrations for the same live OS pid are the same
                // background process — share the handle rather than mint a
                // second entry that would orphan on completion.
                (TaskKind::Process { pid: a }, TaskKind::Process { pid: b }) => a == b,
                _ => false,
            };
            if matches {
                Some(pending.handle.clone())
            } else {
                None
            }
        });

        if let Some(handle) = existing {
            debug!(
                task_id = %handle.id,
                agent_id = %agent_id,
                session_id = %session_id,
                "Async task already registered for this kind — returning existing handle"
            );
            return (handle, false);
        }

        let handle = TaskHandle {
            id: TaskId::new(),
            kind,
            started_at: Utc::now(),
        };
        let entry = PendingTask {
            handle: handle.clone(),
            agent_id,
            session_id,
            chat_id,
            account_id,
        };
        guard.insert(handle.id, entry);
        debug!(
            task_id = %handle.id,
            agent_id = %agent_id,
            session_id = %session_id,
            "Async task registered"
        );
        (handle, true)
    }

    /// Mark an in-flight async task as terminated with `status` and
    /// inject a `TaskCompletionEvent` into the originating session.
    ///
    /// Returns:
    /// - `Ok(true)` if the task was found and the completion event was
    ///   delivered to at least one live agent-loop receiver (mid-turn
    ///   injection succeeded).
    /// - `Ok(false)` if the task was found and removed but neither the
    ///   mid-turn injection channel had a live receiver nor the
    ///   wake-idle path could spawn a new turn. The kernel still
    ///   consumed the entry (delete-on-delivery contract).
    /// - `Ok(false)` if the task id was not in the registry. Idempotent:
    ///   a second call for the same id (e.g. retry-after-error in the
    ///   workflow supervisor) hits this branch and no-ops.
    ///
    /// **Delivery paths (#4983).**
    /// 1. **Mid-turn injection** — if the originating session has an
    ///    active agent loop with an injection channel attached, the
    ///    `TaskCompletionEvent` is sent as an `AgentLoopSignal::TaskCompleted`
    ///    through the existing #956 channel. The loop renders it as a
    ///    `[System] [ASYNC_RESULT]` text and processes it on the next
    ///    iteration of the current turn.
    /// 2. **Wake-idle** — if no receiver is attached, the kernel
    ///    spawns a fresh turn via `send_message_full` with the same
    ///    `[System] [ASYNC_RESULT]` text pinned to the originating
    ///    session, so the agent wakes up and acts on the result.
    ///    Spawned in a detached `tokio::task` so completion delivery
    ///    is fire-and-forget — the spawning workflow does not block
    ///    on the agent's response.
    ///
    /// `status` should be one of the terminal variants
    /// (`Completed` / `Failed` / `Cancelled`); the kernel will surface
    /// `Pending` and `Running` defensively but they are not semantically
    /// terminal and indicate caller bugs.
    pub async fn complete_async_task(
        &self,
        task_id: TaskId,
        status: TaskStatus,
    ) -> Result<bool, crate::error::KernelError> {
        // Atomically remove the entry. `parking_lot::Mutex` guards keep
        // the section non-async-friendly; drop the guard before we touch
        // the async injection channel.
        let entry = {
            let mut guard = self.events.async_tasks.lock();
            guard.remove(&task_id)
        };
        let Some(entry) = entry else {
            debug!(
                task_id = %task_id,
                "complete_async_task: id not found (already completed or never registered)"
            );
            return Ok(false);
        };

        match &status {
            TaskStatus::Completed(_) | TaskStatus::Failed(_) | TaskStatus::Cancelled => {}
            TaskStatus::Pending | TaskStatus::Running => {
                warn!(
                    task_id = %task_id,
                    "complete_async_task called with non-terminal status; surfacing anyway"
                );
            }
        }

        let event = TaskCompletionEvent {
            handle: entry.handle.clone(),
            status,
            completed_at: Utc::now(),
        };

        // Inject through the same `(agent, session)` channel that
        // mid-turn message injection (#956) uses. When the loop is idle,
        // there is no receiver attached — fall through to the wake-idle
        // path below. Channel-full (Backpressure) also falls through
        // rather than bubbling: the completion event still needs to
        // surface, and the wake-idle path spawns a fresh turn that
        // does not depend on the live injection channel having room.
        let injected = match self
            .inject_task_completion_signal(entry.agent_id, entry.session_id, event.clone())
            .await
        {
            Ok(b) => b,
            Err(crate::error::KernelError::Backpressure(reason)) => {
                warn!(
                    task_id = %task_id,
                    agent_id = %entry.agent_id,
                    session_id = %entry.session_id,
                    reason = %reason,
                    "TaskCompleted mid-turn channel full — falling back to wake-idle"
                );
                false
            }
            Err(e) => return Err(e),
        };

        if injected {
            info!(
                task_id = %task_id,
                agent_id = %entry.agent_id,
                session_id = %entry.session_id,
                "Async task completion queued for the running loop (mid-turn path)"
            );
            // A completion that arrived from a conversation the operator can
            // see needs no publication of its own: the turn's answer reaches
            // that conversation when the turn ends, recorded as an `assistant`
            // message. The `[System] [ASYNC_RESULT]` marker is the agent's
            // signal, not the agent's words — publishing it would hand the human
            // a kernel directive, and its own record only appears on the next
            // iteration of the loop, i.e. *after* the send (#8862).
            //
            // What is left is the destination resolution of #6266: a turn that
            // came in from the web UI carries no `chat_id` (the WS sender sets
            // none and uses the canonical session), so the operator's only way
            // to see the result is the home channel's configured
            // `default_conversation`. Nobody else writes this text there and no
            // turn is running in it, so the forward *is* the publication — it is
            // sent, then recorded in that conversation's session (#8862). No
            // configured conversation means no well-defined destination: skip
            // rather than guess a recipient.
            if entry.chat_id.as_deref().is_none_or(str::is_empty) {
                if let Some(kernel_arc) = self.self_handle.get().and_then(|w| w.upgrade()) {
                    // First statement of the branch, before the destination lookup
                    // and the formatting: the drain runs on another thread and only
                    // needs to know that this completion is spoken for here, so every
                    // instruction between the queue insert and this mark is a window
                    // where it would publish the same marker again.
                    self.events.mark_completion_published(task_id);
                    if let Some(chat_id) =
                        kernel_arc.resolve_agent_default_conversation(entry.agent_id)
                    {
                        let body = format_task_completion_text(&event);
                        // The fallback destination is the home adapter's own
                        // conversation, so it keeps the home instance and not the
                        // account recorded with the (absent) inbound turn.
                        // The address itself is resolved inside the call: the
                        // channel key alone cannot name the agent's own bot when
                        // the daemon runs several adapters of one type.
                        let source = format!("task {task_id}");
                        let published = kernel_arc
                            .forward_and_record(entry.agent_id, &chat_id, &body, None, &source)
                            .await;
                        let delivered = matches!(&published, Ok(true));
                        if !delivered {
                            self.events.unmark_completion_published(&task_id);
                        }
                        let _ = published.map_err(|e| {
                            tracing::warn!(
                                task_id = %task_id,
                                chat_id = %chat_id,
                                error = %e,
                                "Async task: failed to forward completion to the configured \
                                 home conversation (mid-turn path)"
                            );
                        });
                        if !delivered {
                            // Nothing reached the operator, and the drain is not a
                            // guaranteed second publisher either: it takes this
                            // completion only if it has not already read the mark and
                            // dropped the event (the mark was just put back above),
                            // and it runs at most once. So the wake-idle turn is what
                            // keeps a failed publication from reaching nobody: it
                            // generates an answer, and its forward is guarded like any
                            // other.
                            if !self.spawn_wake_idle_turn(
                                entry.agent_id,
                                entry.session_id,
                                &event,
                                entry.chat_id.clone(),
                                entry.account_id.clone(),
                            ) {
                                tracing::warn!(
                                    task_id = %task_id,
                                    reason = "wake_idle_not_spawned",
                                    "Async task: publication failed and the wake-idle turn could not be spawned; the completion reached nobody"
                                );
                            }
                        }
                    } else {
                        // No configured conversation to publish into: put the mark
                        // back so nothing suppresses the completion on account of a
                        // branch that had nowhere to send.
                        self.events.unmark_completion_published(&task_id);
                    }
                }
            }
            return Ok(true);
        }

        // Wake-idle path (#4983). Spawn a fresh turn so the
        // agent processes the result without the operator having to
        // poke it manually. Detached so the workflow that called
        // `complete_async_task` returns immediately.
        let woken = self.spawn_wake_idle_turn(
            entry.agent_id,
            entry.session_id,
            &event,
            entry.chat_id.clone(),
            entry.account_id.clone(),
        );
        info!(
            task_id = %task_id,
            agent_id = %entry.agent_id,
            session_id = %entry.session_id,
            mid_turn = false,
            wake_idle_spawned = woken,
            "Async task completion delivered (idle path)"
        );
        Ok(woken)
    }

    /// Step-3 wake-idle path: when no live agent-loop receiver is
    /// attached to the originating session, spawn a fresh turn whose
    /// content is the rendered task-completion text. The agent loop
    /// then processes the result on its next iteration as if a
    /// `[System]` message had arrived through any other channel.
    ///
    /// Returns `true` if a wake-up turn was spawned (no guarantee on
    /// the resulting turn's outcome — that's the agent's
    /// responsibility), `false` if the kernel self-handle has not
    /// been initialised yet (boot-time race; the entry has already
    /// been consumed from the registry per the delete-on-delivery
    /// contract, so the event is dropped).
    ///
    /// **Concurrency (#5033 review).** The spawned turn passes through
    /// the same two semaphores that the trigger dispatcher acquires
    /// before `send_message_full`:
    ///   1. Global `Lane::Trigger` semaphore (`queue.concurrency.trigger_lane`).
    ///   2. Per-agent semaphore (`max_concurrent_invocations` →
    ///      `queue.concurrency.default_per_agent`).
    ///
    /// The third dimension (`session_msg_locks` inside
    /// `send_message_full`) is acquired by the inner call as it is for
    /// every other code path. Without these two acquisitions a batch
    /// agent that fires N `workflow_start` calls would have N wake-idle
    /// turns spawn in parallel on completion, silently bypassing
    /// operator-set fan-out caps.
    fn spawn_wake_idle_turn(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
        event: &TaskCompletionEvent,
        chat_id: Option<String>,
        account_id: Option<String>,
    ) -> bool {
        let kernel_arc = match self.self_handle.get().and_then(|w| w.upgrade()) {
            Some(arc) => arc,
            None => {
                tracing::warn!(
                    agent_id = %agent_id,
                    session_id = %session_id,
                    "Async task wake-idle: kernel self-handle not yet initialised; dropping completion"
                );
                return false;
            }
        };

        // Render the same text shape the runtime's
        // `format_task_completion_text` produces for the mid-turn path,
        // so the session history reads consistently regardless of how
        // the agent surfaced the result.
        let body = format_task_completion_text(event);
        // The adapter the conversation arrived on, used **for the forward only**.
        // The spawned turn itself keeps the home channel's context, whose
        // `account_id` is deliberately `None` (see `resolve_agent_home_channel`):
        // stamping it would switch the #6443 cross-account guard on for a turn
        // that arrived from nowhere. Consequence: a delegation issued *from* this
        // wake-idle turn records no account and forwards through the home
        // adapter — the limitation this PR removes one level up.
        let entry_account_id = account_id;

        // Resolve both semaphores synchronously on the caller's task so
        // they survive the spawn. `agent_concurrency_for` clones the
        // shared `Arc<Semaphore>` (created lazily once per agent), and
        // `semaphore_for_lane` returns the kernel-wide trigger lane's
        // owned handle.
        let trigger_sem = kernel_arc
            .workflows
            .command_queue
            .semaphore_for_lane(librefang_runtime::command_lane::Lane::Trigger);
        let agent_sem = kernel_arc.agent_concurrency_for(agent_id);

        tokio::spawn(async move {
            // (1) Global trigger-lane permit. Held across the entire
            //     spawned turn so a wake-idle storm cannot starve
            //     trigger-dispatch and agent_send traffic.
            let _lane_permit = match trigger_sem.acquire_owned().await {
                Ok(p) => p,
                Err(_) => {
                    tracing::debug!(
                        agent_id = %agent_id,
                        session_id = %session_id,
                        "Async task wake-idle: Lane::Trigger semaphore closed (shutdown)"
                    );
                    return;
                }
            };
            // (2) Per-agent permit. Same resolver the trigger dispatcher
            //     uses, so `max_concurrent_invocations` applies to the
            //     wake-idle dimension uniformly with the other dispatchers.
            let _agent_permit = match agent_sem.acquire_owned().await {
                Ok(p) => p,
                Err(_) => {
                    tracing::debug!(
                        agent_id = %agent_id,
                        session_id = %session_id,
                        "Async task wake-idle: per-agent semaphore closed (shutdown)"
                    );
                    return;
                }
            };

            let handle = kernel_arc.kernel_handle();
            // Resolve the agent's home channel so the wake-idle turn
            // has sender context and can forward the response.
            let mut sender_ctx = kernel_arc.resolve_agent_home_channel(agent_id);
            if let (Some(ref mut ctx), Some(cid)) = (sender_ctx.as_mut(), chat_id.as_ref()) {
                ctx.chat_id = Some(cid.clone());
            }
            match kernel_arc
                .send_message_full(
                    agent_id,
                    &body,
                    handle,
                    None,
                    sender_ctx.as_ref(),
                    None,
                    None,
                    Some(session_id),
                )
                .await
            {
                Ok(result) => {
                    tracing::warn!(
                        agent_id = %agent_id,
                        session_id = %session_id,
                        has_chat_id = chat_id.is_some(),
                        response_len = result.response.len(),
                        "Async task wake-idle turn completed"
                    );
                    // Forward the agent's response to the home channel.
                    // Without this the response is produced inside the
                    // loop but discarded by the spawn — the bridge is
                    // not in the call path.
                    // The turn just saved this response into `session_id`, so
                    // the forward delivers something already recorded — and only
                    // to a conversation that owns that session, with the save
                    // readable back from it (#8862). `forward_saved_response`
                    // owns both checks; a mismatch is a skip, not an error.
                    if !result.response.is_empty() {
                        if let Some(ref peer_id) = chat_id {
                            // The account recorded with the task is the adapter the conversation arrived on, so the forward goes out through that bot rather than the agent's home one.
                            // The home adapter stays the fallback for tasks registered without an account (workflows, processes, callerless sends).
                            let saved = SavedResponse {
                                text: &result.response,
                                session_id,
                                new_messages_start: result.new_messages_start,
                                hit_iteration_cap: result.hit_iteration_cap,
                            };
                            let _ = kernel_arc
                                .forward_saved_response(
                                    agent_id,
                                    &saved,
                                    peer_id,
                                    entry_account_id.as_deref(),
                                )
                                .await
                                .map_err(|e| {
                                    tracing::warn!(
                                        agent_id = %agent_id,
                                        peer = %peer_id,
                                        error = %e,
                                        "Async task wake-idle: failed to forward response to channel"
                                    );
                                });
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        agent_id = %agent_id,
                        session_id = %session_id,
                        "Async task wake-idle turn failed: {e}"
                    );
                }
            }
        });
        true
    }

    /// Wrap a `TaskCompletionEvent` in `AgentLoopSignal::TaskCompleted`
    /// and send it through the per-(agent, session) injection channel.
    ///
    /// Returns the same delivered/no-receiver semantics as
    /// `inject_message_for_session`: `Ok(true)` if at least one live
    /// receiver accepted the signal, `Ok(false)` if no receiver was
    /// attached for this session, `Err(Backpressure)` if every live
    /// receiver was full.
    async fn inject_task_completion_signal(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
        event: TaskCompletionEvent,
    ) -> Result<bool, crate::error::KernelError> {
        let signal = AgentLoopSignal::TaskCompleted { event };

        // Grab the matching sender (if any). Step 2 keeps a tight scope —
        // we deliberately do NOT fan out across sibling sessions of the
        // same agent the way `inject_message_for_session` does for
        // `session_id = None`. The completion is addressed at exactly
        // the originating session and nowhere else.
        let target = self
            .events
            .injection_senders
            .get(&(agent_id, session_id))
            .map(|entry| (*entry.key(), entry.value().clone()));

        let Some((key, tx)) = target else {
            debug!(
                agent_id = %agent_id,
                session_id = %session_id,
                "TaskCompleted: no live injection receiver — caller will fall back to wake-idle"
            );
            return Ok(false);
        };

        match tx.try_send(signal) {
            Ok(()) => Ok(true),
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                warn!(
                    agent_id = %agent_id,
                    session_id = %session_id,
                    "TaskCompleted injection channel full — applying backpressure"
                );
                Err(crate::error::KernelError::Backpressure(format!(
                    "TaskCompleted injection channel for {key:?} is full"
                )))
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                // Receiver dropped between lookup and send — clean up
                // the stale sender entry, same as
                // `inject_message_for_session` does.
                self.events.injection_senders.remove(&key);
                debug!(
                    agent_id = %agent_id,
                    session_id = %session_id,
                    "TaskCompleted injection channel closed — sender removed"
                );
                Ok(false)
            }
        }
    }

    /// Boot-recovery hook (#5033 review). For each run id in `recovered`
    /// (returned by `WorkflowEngine::recover_stale_running_runs`), drain
    /// any matching `TaskKind::Workflow { run_id }` entry from the
    /// async-task registry and synthesize a `TaskStatus::Failed(
    /// "interrupted by daemon restart")` completion event into the
    /// originating session's injection channel.
    ///
    /// Synchronous: only touches `events.async_tasks` (a `parking_lot::Mutex`)
    /// and `events.injection_senders` (a `DashMap`). Does **not** call
    /// the async wake-idle path: at boot the kernel's `self_handle` is
    /// not yet wrapped in an `Arc`, so a wake-idle spawn would no-op
    /// regardless. Channel-full / closed-receiver / no-receiver paths
    /// log and drop — the agent that registered the task will not see
    /// an event in those cases, but the registry entry is still
    /// consumed (delete-on-delivery contract).
    ///
    /// Empty `recovered` is a zero-cost no-op. Empty registry (the
    /// common cold-boot case where async_tasks is in-memory and was
    /// just constructed) walks no entries.
    ///
    /// `#[doc(hidden)] pub` rather than `pub(crate)` so the
    /// out-of-crate integration test
    /// `recovery_synthesizes_failed_event_for_matching_pending_workflow`
    /// in `crates/librefang-kernel/tests/async_task_tracker_test.rs`
    /// can pin the contract end-to-end. Production callers should
    /// reach this through the boot hook only.
    #[doc(hidden)]
    pub fn synthesize_task_failures_for_recovered_runs(
        &self,
        recovered: &[librefang_types::task::WorkflowRunId],
    ) {
        use librefang_types::task::{TaskStatus, WorkflowRunId};

        if recovered.is_empty() {
            return;
        }

        // Pull the matching `(TaskId, PendingTask)` pairs out under the
        // registry lock and drop the guard before touching the
        // injection senders. The lock scope is the same delete-on-delivery
        // shape as `complete_async_task` — atomically remove, then send.
        let recovered_set: std::collections::HashSet<WorkflowRunId> =
            recovered.iter().copied().collect();
        let drained: Vec<PendingTask> = {
            let mut guard = self.events.async_tasks.lock();
            let matching_ids: Vec<TaskId> = guard
                .iter()
                .filter_map(|(id, pending)| match &pending.handle.kind {
                    librefang_types::task::TaskKind::Workflow { run_id }
                        if recovered_set.contains(run_id) =>
                    {
                        Some(*id)
                    }
                    _ => None,
                })
                .collect();
            matching_ids
                .into_iter()
                .filter_map(|id| guard.remove(&id))
                .collect()
        };

        if drained.is_empty() {
            return;
        }

        let now = Utc::now();
        for entry in drained {
            let event = TaskCompletionEvent {
                handle: entry.handle.clone(),
                status: TaskStatus::Failed(
                    "workflow run interrupted by daemon restart".to_string(),
                ),
                completed_at: now,
            };
            let signal = AgentLoopSignal::TaskCompleted { event };
            let target = self
                .events
                .injection_senders
                .get(&(entry.agent_id, entry.session_id))
                .map(|e| (*e.key(), e.value().clone()));

            match target {
                Some((_, tx)) => match tx.try_send(signal) {
                    Ok(()) => {
                        info!(
                            task_id = %entry.handle.id,
                            agent_id = %entry.agent_id,
                            session_id = %entry.session_id,
                            "Recovery: synthesized Failed completion for restart-interrupted workflow"
                        );
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                        warn!(
                            task_id = %entry.handle.id,
                            agent_id = %entry.agent_id,
                            session_id = %entry.session_id,
                            "Recovery: injection channel full — restart-Failed event dropped (registry entry already consumed)"
                        );
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                        warn!(
                            task_id = %entry.handle.id,
                            agent_id = %entry.agent_id,
                            session_id = %entry.session_id,
                            "Recovery: injection channel closed — restart-Failed event dropped (registry entry already consumed)"
                        );
                    }
                },
                None => {
                    warn!(
                        task_id = %entry.handle.id,
                        agent_id = %entry.agent_id,
                        session_id = %entry.session_id,
                        "Recovery: no live injection receiver — restart-Failed event dropped (registry entry already consumed). Agent must reconcile from session history."
                    );
                }
            }
        }
    }

    /// Test helper — number of currently-registered async tasks.
    ///
    /// Exposed as `pub` (not `pub(crate)`) only so integration tests in
    /// `crates/librefang-kernel/tests/` (which are compiled as an
    /// out-of-crate binary) can read the registry size without going
    /// through the `KernelApi` trait. Marked `#[doc(hidden)]` so it
    /// stays off the public docs surface; new production callers should
    /// go through `KernelApi::pending_async_task_count`.
    #[doc(hidden)]
    pub fn pending_async_task_count(&self) -> usize {
        self.events.async_tasks.lock().len()
    }

    /// Test helper — peek at a pending task by id without removing it.
    /// Returns `None` if the id is not registered.
    ///
    /// Same visibility rationale as
    /// [`Self::pending_async_task_count`]: `#[doc(hidden)] pub` for
    /// out-of-crate integration tests, hidden from the rustdoc surface.
    #[doc(hidden)]
    pub fn lookup_async_task(&self, task_id: TaskId) -> Option<TaskHandle> {
        self.events
            .async_tasks
            .lock()
            .get(&task_id)
            .map(|entry| entry.handle.clone())
    }
}
