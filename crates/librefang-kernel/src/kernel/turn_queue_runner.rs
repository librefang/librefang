//! The turn-queue gate and its runner.
//!
//! Every dispatch funnels through one of two places — the non-streaming
//! [`crate::LibreFangKernel::send_message_full_inner`] and the streaming
//! `send_message_streaming_with_sender_and_opts` — and both take a per-session
//! (or per-agent) serialization lock for the whole agent loop. Before the
//! queue, a second message for the same conversation simply parked on that
//! mutex: the caller waited for the length of the running turn and the message
//! was lost entirely if the daemon or the app restarted while it waited.
//!
//! The gate here runs right after the session is resolved and before the lock
//! is taken. If a turn is already running for that conversation, the message
//! goes to the durable queue (`memory::turn_queue`) and the caller gets an
//! immediate, honest answer: a `Queued` stream event (or `AgentLoopResult::
//! queued` on the non-streaming path) with the admission id. A runner drains
//! the lane as soon as the conversation is free.
//!
//! The runner calls back into the same streaming entry point, so it must not
//! re-queue its own work: it runs under [`QUEUE_BYPASS`], a task-local scope
//! (the same shape `held_agent_locks` uses) that makes the gate a no-op for the
//! turn it is executing.

use crate::kernel::LibreFangKernel;
use librefang_channels::types::SenderContext;
use librefang_memory::TurnQueueStore;
use librefang_types::agent::{AgentId, SessionId};
use std::sync::Arc;
use std::time::{Duration, Instant};

tokio::task_local! {
    /// Set while the runner is executing a turn it claimed from the queue.
    static QUEUE_BYPASS: ();
}

/// How often the runner re-probes a busy conversation.
const BUSY_POLL: Duration = Duration::from_millis(250);

/// How long the runner keeps waiting for a busy conversation before giving up.
/// The next enqueue, pause/resume or restart starts a fresh runner.
const BUSY_WAIT_LIMIT: Duration = Duration::from_secs(60 * 60);

/// How many times a queued turn is retried when it cannot start at all
/// (typically: the boot sweep outran the agent registry).
const MAX_START_ATTEMPTS: u32 = 5;

/// Backoff between those attempts.
const START_RETRY: Duration = Duration::from_secs(2);

impl LibreFangKernel {
    /// Queue `message` if `session_id` already has a turn running.
    ///
    /// Returns the admission id when the message was queued, `None` when the
    /// conversation is free and the caller should dispatch normally. Never
    /// fails the send: a queue write error is logged and the caller proceeds,
    /// because dropping the message would be worse than parking on the lock.
    pub(crate) fn enqueue_if_conversation_busy(
        &self,
        agent_id: AgentId,
        session_id: SessionId,
        session_scoped: bool,
        sender_context: Option<&SenderContext>,
        message: &str,
    ) -> Option<String> {
        if QUEUE_BYPASS.try_with(|_| ()).is_ok() {
            return None;
        }
        // Only the dashboard queues. Every other caller keeps waiting on the
        // conversation lock exactly as before, because a queued turn is
        // replayed with no caller present: an `agent_send` would get an empty
        // result back as its peer's "reply", a cron fire or a channel message
        // would lose its answer, and a send that carried content blocks could
        // not replay them. The dashboard speaks the reserved `webui` channel
        // and reads the answer back over the session stream.
        if sender_context.is_none_or(|ctx| ctx.channel != crate::SYSTEM_CHANNEL_WEBUI) {
            return None;
        }
        let store = TurnQueueStore::new(self.memory.substrate.pool());
        // Queue when a turn holds the lock, and also when the lane still has queued work: a runner claims its row before it takes the lock, so a direct dispatch in that window would overtake the queue.
        let lane_has_work = store
            .has_pending_or_in_flight(&agent_id.to_string(), &session_id.to_string())
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "could not read the turn queue lane; probing the lock only");
                false
            });
        if !lane_has_work && !self.turn_in_flight(agent_id, session_id, session_scoped) {
            return None;
        }
        let (sender_id, channel) = match sender_context {
            Some(ctx) => (ctx.user_id.as_str(), ctx.channel.as_str()),
            None => ("", ""),
        };
        match store.enqueue(
            &agent_id.to_string(),
            &session_id.to_string(),
            sender_id,
            channel,
            message,
        ) {
            Ok(entry) => {
                if let Some(kernel) = self.self_handle.get().and_then(|weak| weak.upgrade()) {
                    Self::spawn_turn_queue_runner(kernel, agent_id, session_id);
                }
                Some(entry.admission_id)
            }
            Err(e) => {
                tracing::warn!(
                    agent = %agent_id,
                    session = %session_id,
                    error = %e,
                    "turn queue write failed; dispatching on the lock instead",
                );
                None
            }
        }
    }

    /// Boot sweep for the queue: demote interrupted turns and restart a
    /// runner for every lane that still has pending work.
    ///
    /// Called from `set_self_handle`, which is the first point where an `Arc`
    /// exists — spawning a runner during `boot_with_config` would either drop
    /// the `self_handle` nudge or need a kernel that is not yet in an `Arc`.
    pub(crate) fn recover_turn_queue_after_boot(&self) {
        let store = TurnQueueStore::new(self.memory.substrate.pool());
        match store.mark_lost_in_flight() {
            Ok(0) => {}
            Ok(count) => tracing::info!("Marked {count} interrupted queued turn(s) as lost"),
            Err(e) => tracing::warn!(error = %e, "could not recover the turn queue"),
        }
        match store.lanes_with_pending() {
            Ok(lanes) => {
                for (agent, session) in lanes {
                    if let (Ok(agent_id), Ok(session_id)) =
                        (agent.parse::<AgentId>(), session.parse::<SessionId>())
                    {
                        self.nudge_turn_queue(agent_id, session_id);
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "could not list pending turn queues"),
        }
    }

    /// Start a drainer for a lane, when one may already be running.
    ///
    /// Called when a lane is resumed, and by the gate on every enqueue.
    pub(crate) fn nudge_turn_queue(&self, agent_id: AgentId, session_id: SessionId) {
        if let Some(kernel) = self.self_handle.get().and_then(|weak| weak.upgrade()) {
            Self::spawn_turn_queue_runner(kernel, agent_id, session_id);
        }
    }

    /// Drain one lane until it is empty, paused, or the conversation stays busy
    /// past [`BUSY_WAIT_LIMIT`].
    ///
    /// Several runners may exist for one lane (two enqueues spawned two); that
    /// is safe because `claim_next` is a single `Immediate` transaction, so a
    /// runner that loses the claim finds nothing and exits.
    pub(crate) fn spawn_turn_queue_runner(
        kernel: Arc<LibreFangKernel>,
        agent_id: AgentId,
        session_id: SessionId,
    ) {
        tokio::spawn(async move {
            let started = Instant::now();
            let mut attempts = 0u32;
            loop {
                // The runner replays with `session_id` as an explicit override, so it takes whichever lock that override selects.
                let session_scoped = kernel.takes_session_lock(agent_id, Some(session_id));
                if kernel.turn_in_flight(agent_id, session_id, session_scoped) {
                    if started.elapsed() > BUSY_WAIT_LIMIT {
                        tracing::warn!(
                            agent = %agent_id,
                            session = %session_id,
                            "turn queue runner gave up waiting for a busy conversation",
                        );
                        return;
                    }
                    tokio::time::sleep(BUSY_POLL).await;
                    continue;
                }
                let store = TurnQueueStore::new(kernel.memory.substrate.pool());
                let (agent, session) = (agent_id.to_string(), session_id.to_string());
                let claimed = match store.claim_next(&agent, &session) {
                    Ok(Some(entry)) => entry,
                    Ok(None) => return,
                    Err(e) => {
                        tracing::warn!(error = %e, "turn queue claim failed");
                        return;
                    }
                };
                // Replay under the identity the message was queued with: a
                // queued dashboard turn must keep its `webui` channel and
                // sender, or it loses RBAC attribution, audit sender and the
                // per-sender memory scope.
                let replay_sender = SenderContext {
                    channel: claimed.channel.clone(),
                    user_id: claimed.sender_id.clone(),
                    use_canonical_session: true,
                    ..SenderContext::default()
                };
                let ran = QUEUE_BYPASS
                    .scope(
                        (),
                        kernel.clone().send_message_streaming_with_incognito(
                            agent_id,
                            &claimed.body,
                            None,
                            Some(&replay_sender),
                            librefang_types::config::ThinkingOverride::Inherit,
                            Some(session_id),
                            false,
                            None,
                        ),
                    )
                    .await;
                match ran {
                    Ok((mut rx, handle)) => {
                        // The turn persists its own history; nobody watches
                        // this stream, so drain it and wait for the loop.
                        while rx.recv().await.is_some() {}
                        // A panicked loop, or a turn that ran and returned an
                        // error, has an unknown outcome nobody received (no
                        // caller is watching a replayed turn): demote it to
                        // `lost` instead of deleting it, so the operator sees
                        // it and decides. Nothing is retried silently.
                        match handle.await {
                            Ok(Ok(_)) => {}
                            Ok(Err(e)) => {
                                tracing::warn!(
                                    agent = %agent_id,
                                    admission = %claimed.admission_id,
                                    "queued turn failed: {e}; marking it lost",
                                );
                                let _ = store.mark_lost(&agent, &claimed.admission_id);
                                attempts = 0;
                                continue;
                            }
                            Err(_) => {
                                tracing::warn!(
                                    agent = %agent_id,
                                    admission = %claimed.admission_id,
                                    "queued turn panicked; marking it lost",
                                );
                                let _ = store.mark_lost(&agent, &claimed.admission_id);
                                attempts = 0;
                                continue;
                            }
                        }
                    }
                    Err(e) => {
                        // The turn never started. During boot this is the
                        // common case: the sweep can outrun the agent
                        // registry. Put the row back and retry a few times
                        // instead of deleting work that never ran.
                        tracing::warn!(
                            agent = %agent_id,
                            admission = %claimed.admission_id,
                            "queued turn could not start, requeueing: {e}",
                        );
                        let _ = store.requeue(&agent, &claimed.admission_id);
                        attempts += 1;
                        if attempts >= MAX_START_ATTEMPTS {
                            tracing::warn!(
                                agent = %agent_id,
                                "queued turn still could not start after {attempts} attempts; \
                                 leaving it pending",
                            );
                            return;
                        }
                        tokio::time::sleep(START_RETRY).await;
                        continue;
                    }
                }
                attempts = 0;
                if let Err(e) = store.complete(&claimed.admission_id) {
                    tracing::warn!(error = %e, "failed to clear a finished queued turn");
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bypass must be scoped to the runner's turn and must not leak.
    #[tokio::test]
    async fn bypass_is_scoped_to_the_current_task() {
        let inside = QUEUE_BYPASS.scope((), async { QUEUE_BYPASS.try_with(|_| ()).is_ok() });
        assert!(inside.await);
        assert!(QUEUE_BYPASS.try_with(|_| ()).is_err());
    }
}
