//! Cron scheduler tick loop — extracted from kernel/mod.rs.
//!
//! Fires due cron jobs every 15 seconds, dispatching `SystemEvent` /
//! `AgentTurn` / `Workflow` actions via the shared `cron_lane` semaphore.
//! Lifted out of an inline `spawn_logged("cron_scheduler", async move { … })`
//! so the body — historically the longest closure in mod.rs and the
//! landing zone for #4683 et al. — can be edited and reviewed in
//! isolation. Behaviour-preserving (vs. origin/main): the body is moved
//! byte-for-byte; only the outer wrapper changed (closure → free
//! `pub(super) async fn`). Includes the #4683 SummarizeTrim path.

use std::sync::Arc;

use librefang_types::agent::{AgentId, AgentState, SessionId};
use librefang_types::event::{Event, EventPayload, EventTarget};

use tracing::{debug, warn};

use super::cron_compaction::{
    apply_cron_prune, cron_clamp_keep_recent, cron_compute_keep_count,
    cron_resolve_compaction_mode, try_summarize_trim,
};
use super::cron_script::cron_script_wake_gate;
use super::{
    resolve_cron_max_messages, resolve_cron_max_tokens, resolve_cron_warn_threshold, spawn_logged,
    LibreFangKernel,
};

/// Record the outcome of an `AgentTurn` fire whose agent loop returned `Ok`.
///
/// A turn that exhausted its iteration budget returns `Ok` with a partial answer (#8556), but it did not finish the job.
/// Recording it as a success would reset `consecutive_errors`, so a job that caps on every fire would never be auto-disabled and would keep spending up to `max_iterations` LLM calls each time; it is recorded as a failure instead, while the caller still delivers the partial output.
fn record_agent_turn_outcome(
    scheduler: &crate::cron::CronScheduler,
    job_id: librefang_types::scheduler::CronJobId,
    result: &librefang_runtime::agent_loop::AgentLoopResult,
) {
    if result.hit_iteration_cap {
        scheduler.record_failure(
            job_id,
            &format!(
                "hit the iteration cap after {} iterations before finishing (partial response delivered)",
                result.iterations
            ),
        );
    } else {
        scheduler.record_success(job_id);
    }
}

/// Drive the cron scheduler tick loop until the kernel begins shutdown.
///
/// Captured state (formerly closure captures): `kernel: Arc<Self>`. The
/// per-tick `cron_sem` and per-job `kernel_job` clones are still
/// constructed inside the loop body, unchanged.
pub(super) async fn run_cron_scheduler_loop(kernel: Arc<LibreFangKernel>) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
    // Use Skip to avoid burst-firing after a long job blocks the loop.
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut persist_counter = 0u32;
    interval.tick().await; // Skip first immediate tick
    loop {
        interval.tick().await;
        if kernel.agents.supervisor.is_shutting_down() {
            // This is the scheduler's last chance to flush execution state.
            // Keep shutdown moving, but never hide the durability failure.
            if let Err(error) = kernel.workflows.cron_scheduler.persist() {
                warn!(%error, "failed to persist cron scheduler during shutdown");
            }
            break;
        }

        let due = kernel.workflows.cron_scheduler.due_jobs();
        dispatch_due_jobs(&kernel, due).await;

        // Periodic persist as a safety net (every ~5 minutes / 20 ticks * 15s)
        persist_counter += 1;
        if persist_counter >= 20 {
            persist_counter = 0;
            if let Err(e) = kernel.workflows.cron_scheduler.persist() {
                tracing::warn!("Cron persist failed: {e}");
            }
        }
    }
}

/// Dispatch one tick's worth of due jobs.
///
/// Every `AgentTurn` and `Workflow` fire is spawned, so this returns without waiting for any job's own work (lane permit, wake-gate script, LLM turn, workflow run).
/// Only `SystemEvent` publishing runs inline, and that is a cheap in-process broadcast.
pub(super) async fn dispatch_due_jobs(
    kernel: &Arc<LibreFangKernel>,
    due: Vec<librefang_types::scheduler::CronJob>,
) {
    // Snapshot the cron_lane semaphore once per tick so we
    // can move an Arc clone into each spawned job task (#3738).
    let cron_sem = kernel
        .workflows
        .command_queue
        .semaphore_for_lane(librefang_runtime::command_lane::Lane::Cron);
    // Inline branches change job state (a one-shot `record_success` / `record_skipped` removes the job) without a spawned task to persist afterwards.
    // Left to the 20-tick periodic flush, a crash in that window restored the old jobs.json and re-fired the job.
    let mut inline_state_changed = false;
    for job in due {
        let job_id = job.id;
        let agent_id = job.agent_id;
        let job_name = job.name.clone();

        match &job.action {
            librefang_types::scheduler::CronAction::SystemEvent { text } => {
                tracing::debug!(job = %job_name, "Cron: firing system event");
                let payload_bytes = match serde_json::to_vec(&serde_json::json!({
                    "type": format!("cron.{}", job_name),
                    "text": text,
                    "job_id": job_id.to_string(),
                })) {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        // Publishing an empty payload here would emit an
                        // event subscribers can't decode and the cron
                        // fire would look "successful" — record the
                        // failure and skip this job's tick instead
                        // (#5137).
                        tracing::error!(
                            job = %job_name,
                            job_id = %job_id,
                            error = %e,
                            "Cron: failed to encode system event payload; skipping fire"
                        );
                        kernel
                            .workflows
                            .cron_scheduler
                            .record_failure(job_id, &format!("payload encode failed: {e}"));
                        inline_state_changed = true;
                        continue;
                    }
                };
                let event = Event::new(
                    AgentId::new(), // system-originated
                    EventTarget::Broadcast,
                    EventPayload::Custom(payload_bytes),
                );
                kernel.publish_event(event).await;
                kernel.workflows.cron_scheduler.record_success(job_id);
                inline_state_changed = true;
            }
            librefang_types::scheduler::CronAction::AgentTurn {
                message,
                timeout_secs,
                pre_check_script,
                ..
            } => {
                tracing::debug!(job = %job_name, agent = %agent_id, "Cron: firing agent turn");

                // Bug #3839: skip cron fires for Suspended agents.
                // Check agent state before running pre_check_script or
                // dispatching any message — a Suspended agent cannot run,
                // and recording success here would be misleading.
                let is_suspended = kernel
                    .agents
                    .registry
                    .get(agent_id)
                    .map(|e| e.state == AgentState::Suspended)
                    .unwrap_or(false);
                if is_suspended {
                    warn!(
                        job = %job_name,
                        agent = %agent_id,
                        "Cron: agent is Suspended, skipping fire"
                    );
                    kernel.workflows.cron_scheduler.record_skipped(job_id);
                    inline_state_changed = true;
                    continue;
                }

                // The wake gate itself runs inside the spawned task below, so a slow or hung pre_check_script cannot stall the rest of this tick's dispatch.
                // Resolve the agent workspace here so cron_script_wake_gate can restrict the child's cwd to the agent's own directory.
                let pre_check_owned = pre_check_script.clone();
                let agent_ws = if pre_check_owned.is_some() {
                    kernel
                        .agents
                        .registry
                        .get(agent_id)
                        .and_then(|e| e.manifest.workspace.clone())
                } else {
                    None
                };

                let timeout_s = timeout_secs.unwrap_or(120);
                let timeout = std::time::Duration::from_secs(timeout_s);
                let delivery = job.delivery.clone();
                let delivery_targets = job.delivery_targets.clone();
                let kh: std::sync::Arc<dyn librefang_runtime::kernel_handle::KernelHandle> =
                    kernel.clone();
                // Cron jobs synthesize their SenderContext locally
                // so memory/peer lookups still see channel="cron".
                //
                // Session resolution by `job.session_mode`:
                //   * None / Some(Persistent) — all fires share
                //     the agent's `(agent, channel="cron")`
                //     persistent session (historical default).
                //   * Some(New) — each fire receives a fresh
                //     deterministic session via
                //     `SessionId::for_cron_run(agent, run_key)`.
                //     We pass it as `session_id_override` (rather
                //     than relying on `session_mode_override`
                //     alone) because the channel-derived branch
                //     in `send_message_full` would otherwise
                //     win over the mode override and route
                //     every fire back to the persistent
                //     `(agent, "cron")` session — see
                //     CLAUDE.md note on cron + session_mode.
                //
                // Resolution order (#3597): per-job override >
                // agent manifest default > historical persistent.
                // When the job has no per-job `session_mode` set
                // (`None`), we fall back to the agent manifest's
                // `session_mode` so that agents with
                // `session_mode = "new"` in agent.toml get
                // per-fire isolation for cron jobs as well.
                // Snapshot the manifest's declared session_mode
                // separately so the trace below can show what
                // the agent.toml actually asked for, in
                // addition to the per-job override.
                let manifest_session_mode = kernel
                    .agents
                    .registry
                    .get(agent_id)
                    .map(|entry| entry.manifest.session_mode);
                let fire_session =
                    crate::cron::cron_fire_session(&job, manifest_session_mode, chrono::Utc::now());
                let effective_session_mode = fire_session.effective_mode;
                let wants_new_session = fire_session.session_id_override.is_some();
                // #3692: emit a structured event recording how
                // the cron fire's session id was resolved, so
                // operators can grep logs to confirm whether
                // their `session_mode = "new"` (per-job or
                // manifest) was honored — or silently ignored
                // because neither path set it.
                let resolution_source = if job.session_mode.is_some() {
                    "cron-job-override"
                } else if manifest_session_mode == Some(librefang_types::agent::SessionMode::New) {
                    "cron-manifest-fallback"
                } else {
                    "cron-default-persistent"
                };
                debug!(
                    agent_id = %agent_id,
                    job = %job_name,
                    resolution_source = resolution_source,
                    job_session_mode = ?job.session_mode,
                    manifest_session_mode = ?manifest_session_mode,
                    effective_session_mode = ?effective_session_mode,
                    "cron session_mode resolved"
                );
                let sender_ctx_owned = Some(crate::cron::cron_sender_context(&job));
                let mode_override = fire_session.session_mode_override;
                let fire_session_override = fire_session.session_id_override;
                let message_owned = message.clone();

                // Spawn each AgentTurn job concurrently, bounded
                // by the `cron_lane` semaphore (#3738).  We
                // acquire the permit INSIDE the spawn so a
                // saturated lane queues spawned tasks rather
                // than blocking the tick loop — the previous
                // design awaited the permit here and stalled
                // the entire `for job in due` dispatch behind
                // any single slow fire.
                let cron_sem_for_job = cron_sem.clone();
                let kernel_job = kernel.clone();
                // Shadow so outer `job_name` survives the move
                // for the post-arm per-job persist warn.
                let job_name = job_name.clone();
                spawn_logged("cron_agent_turn", async move {
                    // Acquire the lane permit before any work
                    // so concurrent fires are still capped.
                    let _permit = match cron_sem_for_job.acquire_owned().await {
                        Ok(p) => p,
                        Err(_) => {
                            tracing::error!(
                                job = %job_name,
                                "Cron lane semaphore closed; skipping fire"
                            );
                            return;
                        }
                    };

                    // Wake-gate: run pre_check_script and check for {"wakeAgent": false} in the last non-empty output line.
                    // Runs after the lane permit so concurrent gate scripts are capped by the same Cron lane semaphore as turns.
                    if let Some(script_path) = pre_check_owned.as_deref() {
                        if !cron_pre_check_gate(
                            &job_name,
                            script_path,
                            kernel_job.home_dir(),
                            agent_ws.as_deref(),
                        )
                        .await
                        {
                            tracing::info!(
                                job = %job_name,
                                "cron: script gate wakeAgent=false, skipping agent"
                            );
                            kernel_job.workflows.cron_scheduler.record_success(job_id);
                            return;
                        }
                    }

                    // Prune (or summarize-and-trim) the persistent cron
                    // session before firing if the user has configured a
                    // size cap, and emit a tracing::warn! when the
                    // post-compaction size is approaching the provider
                    // context window (#3693).
                    if !wants_new_session {
                        let cfg_snap = kernel_job.config.load();
                        let max_tokens_raw = cfg_snap.cron_session_max_tokens;
                        let max_messages_raw = cfg_snap.cron_session_max_messages;
                        let warn_fraction = cfg_snap.cron_session_warn_fraction;
                        let warn_fallback = cfg_snap.cron_session_warn_total_tokens;
                        let compaction_mode = cfg_snap.cron_session_compaction_mode;
                        let keep_recent_cfg = cfg_snap.cron_session_compaction_keep_recent.max(1);
                        drop(cfg_snap);
                        let max_messages = resolve_cron_max_messages(max_messages_raw);
                        let max_tokens = resolve_cron_max_tokens(max_tokens_raw);
                        let warn_threshold =
                            resolve_cron_warn_threshold(max_tokens, warn_fallback, warn_fraction);
                        if max_tokens.is_some()
                            || max_messages.is_some()
                            || warn_threshold.is_some()
                        {
                            let cron_sid = SessionId::for_channel(agent_id, "cron");
                            // #3443 / cron-prune-lock-across-llm-await:
                            // the per-agent and per-session mutexes are
                            // acquired around each read-then-write cycle so
                            // cron sends and sibling prune fires cannot
                            // clobber each other's keep-set. **The locks
                            // MUST NOT be held across
                            // `try_summarize_trim().await`** — under a
                            // congested provider the LLM call can stall
                            // for tens of seconds, and the persistent
                            // `(agent, "cron")` lock would jam every
                            // sibling cron fire for the duration. Instead:
                            //
                            //   1. Take both locks (agent then session),
                            //      snapshot the messages and record
                            //      `messages_generation`.
                            //   2. Drop both locks.
                            //   3. Run `try_summarize_trim` lock-free.
                            //   4. Re-acquire both locks; if
                            //      `messages_generation` is unchanged,
                            //      apply the trim result; otherwise drop
                            //      our result (a concurrent fire won the
                            //      write-back) and log the conflict.
                            //
                            // `Session.messages_generation` (memory crate)
                            // is the canonical CAS counter and is already
                            // bumped by `set_messages` /
                            // `mark_messages_mutated`, so no new state is
                            // introduced.
                            let prune_lock = kernel_job
                                .agents
                                .session_msg_locks
                                .entry(cron_sid)
                                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                                .clone();
                            cron_prune_session(
                                &kernel_job,
                                agent_id,
                                cron_sid,
                                &job_name,
                                prune_lock,
                                max_tokens,
                                max_messages,
                                warn_threshold,
                                warn_fallback,
                                compaction_mode,
                                keep_recent_cfg,
                            )
                            .await;
                        }
                    }

                    let sender_ctx = sender_ctx_owned.as_ref();
                    match tokio::time::timeout(
                        timeout,
                        kernel_job.send_message_full(
                            agent_id,
                            &message_owned,
                            kh,
                            None,
                            sender_ctx,
                            mode_override,
                            None,
                            fire_session_override,
                        ),
                    )
                    .await
                    {
                        Ok(Ok(result)) => {
                            if result.hit_iteration_cap {
                                tracing::warn!(job = %job_name, iterations = result.iterations, "Cron job hit the iteration cap; delivering the partial response");
                            } else {
                                tracing::info!(job = %job_name, "Cron job completed successfully");
                            }
                            record_agent_turn_outcome(
                                &kernel_job.workflows.cron_scheduler,
                                job_id,
                                &result,
                            );
                            // Persist last_run before delivery
                            // so a slow/failed channel push
                            // can't strand last_run on disk.
                            if let Err(e) = kernel_job.workflows.cron_scheduler.persist() {
                                tracing::warn!(job = %job_name, "Cron post-run persist failed: {e}");
                            }
                            kernel_job
                                .deliver_cron_output(
                                    agent_id,
                                    &job_name,
                                    &result.response,
                                    result.silent,
                                    &delivery,
                                    &delivery_targets,
                                )
                                .await;
                        }
                        Ok(Err(e)) => {
                            let err_msg = format!("{e}");
                            tracing::warn!(job = %job_name, error = %err_msg, "Cron job failed");
                            kernel_job
                                .workflows
                                .cron_scheduler
                                .record_failure(job_id, &err_msg);
                            if let Err(e) = kernel_job.workflows.cron_scheduler.persist() {
                                tracing::warn!(job = %job_name, "Cron post-run persist failed: {e}");
                            }
                        }
                        Err(_) => {
                            tracing::warn!(job = %job_name, timeout_s, "Cron job timed out");
                            kernel_job
                                .workflows
                                .cron_scheduler
                                .record_failure(job_id, &format!("timed out after {timeout_s}s"));
                            if let Err(e) = kernel_job.workflows.cron_scheduler.persist() {
                                tracing::warn!(job = %job_name, "Cron post-run persist failed: {e}");
                            }
                        }
                    }
                }); // end tokio::spawn for AgentTurn
            }
            librefang_types::scheduler::CronAction::Workflow {
                workflow_id,
                input,
                timeout_secs,
            } => {
                tracing::debug!(job = %job_name, workflow = %workflow_id, "Cron: firing workflow");
                let input_text = input.clone().unwrap_or_default();
                let delivery = job.delivery.clone();
                let delivery_targets = job.delivery_targets.clone();
                let timeout_s = timeout_secs.unwrap_or(300);
                let timeout = std::time::Duration::from_secs(timeout_s);
                let workflow_id_owned = workflow_id.clone();

                // Spawn the workflow fire so a long-running
                // workflow does not block the cron tick loop
                // (#3738). Concurrency is capped by the
                // shared cron_lane semaphore acquired inside
                // the spawned task.
                let cron_sem_for_job = cron_sem.clone();
                let kernel_job = kernel.clone();
                let job_name = job_name.clone();
                tokio::spawn(async move {
                    let _permit = match cron_sem_for_job.acquire_owned().await {
                        Ok(p) => p,
                        Err(_) => {
                            tracing::error!(
                                job = %job_name,
                                "Cron lane semaphore closed; skipping workflow fire"
                            );
                            return;
                        }
                    };

                    // Resolve workflow by UUID first, then by name (case-insensitive,
                    // matching WorkflowRunner::run_workflow and the trigger-workflow
                    // dispatch path so cron/tool/trigger all agree on the same name).
                    let resolved_id = if let Ok(uuid) = uuid::Uuid::parse_str(&workflow_id_owned) {
                        Some(crate::workflow::WorkflowId(uuid))
                    } else {
                        let name_lower = workflow_id_owned.to_lowercase();
                        let workflows = kernel_job.workflows.engine.list_workflows().await;
                        workflows
                            .iter()
                            .find(|w| w.name.to_lowercase() == name_lower)
                            .map(|w| w.id)
                    };

                    match resolved_id {
                        Some(wf_id) => {
                            // The job's timeout goes into the run rather than around it: an outer `tokio::time::timeout` would drop the run's own timeout branch, leaving a timed-out run stuck in `Running` forever.
                            // On expiry the run is failed in place and the error ("Workflow timed out after Ns") is recorded below, still classified as a timeout.
                            match kernel_job
                                .run_workflow_with_timeout(wf_id, input_text, timeout)
                                .await
                            {
                                Ok((run_id, output)) => {
                                    // `run_workflow` returns `Ok` for a run that finished and for a run that suspended itself at a human-in-the-loop gate alike.
                                    // The fire itself succeeded either way, which is what `record_success` records — but the delivered body must not present the pre-gate artifact as the job's result, or the reviewer the gate was raised for never learns there is anything to review.
                                    let paused_reason =
                                        kernel_job.workflows.engine.paused_reason(run_id).await;
                                    let delivered = match &paused_reason {
                                        Some(reason) => {
                                            tracing::info!(job = %job_name, run_id = %run_id, %reason, "Cron workflow paused at a human-in-the-loop gate");
                                            format!("[workflow paused awaiting a human — {reason}; not finished]\n{output}")
                                        }
                                        None => {
                                            tracing::info!(job = %job_name, "Cron workflow completed successfully");
                                            output.clone()
                                        }
                                    };
                                    kernel_job.workflows.cron_scheduler.record_success(job_id);
                                    if let Err(e) = kernel_job.workflows.cron_scheduler.persist() {
                                        tracing::warn!(job = %job_name, "Cron post-run persist failed: {e}");
                                    }
                                    kernel_job
                                        .deliver_cron_output(
                                            agent_id,
                                            &job_name,
                                            &delivered,
                                            false,
                                            &delivery,
                                            &delivery_targets,
                                        )
                                        .await;
                                }
                                Err(e) => {
                                    let err_msg = format!("{e}");
                                    tracing::warn!(job = %job_name, error = %err_msg, timeout_s, "Cron workflow failed");
                                    kernel_job
                                        .workflows
                                        .cron_scheduler
                                        .record_failure(job_id, &err_msg);
                                    if let Err(e) = kernel_job.workflows.cron_scheduler.persist() {
                                        tracing::warn!(job = %job_name, "Cron post-run persist failed: {e}");
                                    }
                                }
                            }
                        }
                        None => {
                            let err_msg = format!("workflow not found: {workflow_id_owned}");
                            tracing::warn!(job = %job_name, error = %err_msg, "Cron workflow lookup failed");
                            kernel_job
                                .workflows
                                .cron_scheduler
                                .record_failure(job_id, &err_msg);
                            if let Err(e) = kernel_job.workflows.cron_scheduler.persist() {
                                tracing::warn!(job = %job_name, "Cron post-run persist failed: {e}");
                            }
                        }
                    }
                });
            }
        }
    }
    if inline_state_changed {
        if let Err(e) = kernel.workflows.cron_scheduler.persist() {
            tracing::warn!("Cron persist after inline fires failed: {e}");
        }
    }
}

/// Enforce the `<home_dir>/scripts/` allowlist on a job's `pre_check_script`, then run it as the wake gate.
///
/// Add-time validation already rejects paths outside the allowlist, but jobs persisted before that check existed, or edited by hand in `cron_jobs.json`, reach the tick loop without it (load re-validates with no home directory).
/// A path that fails the check is never executed; the agent is woken instead, matching the gate's fail-open contract for every other script error.
/// The canonicalized path is what gets spawned, so the checked file is the executed file.
async fn cron_pre_check_gate(
    job_name: &str,
    script_path: &str,
    home_dir: &std::path::Path,
    agent_workspace: Option<&std::path::Path>,
) -> bool {
    match librefang_types::scheduler::validate_pre_check_script(script_path, home_dir) {
        Ok(resolved) => {
            let resolved = resolved.to_string_lossy();
            cron_script_wake_gate(job_name, &resolved, agent_workspace).await
        }
        Err(error) => {
            warn!(
                job = %job_name,
                script = %script_path,
                %error,
                "cron: pre_check_script rejected by the scripts allowlist; not running it, waking agent"
            );
            true
        }
    }
}

/// What the lock-held planning phase decided to do.
///
/// Returned from `cron_prune_plan` so the SummarizeTrim branch can release
/// the mutex *before* awaiting the LLM call. The cheap branches (Prune,
/// nothing-to-do, warn-only) are fully resolved while the lock is held.
enum CronPrunePlan {
    /// Nothing left to do — either no session exists, no compaction is
    /// needed, and the warn block (if any) already fired under the lock.
    Done,
    /// SummarizeTrim was selected. The LLM call must run lock-free; the
    /// snapshot here is what we pass to `try_summarize_trim`, and
    /// `snapshot_generation` is the `Session.messages_generation` value at
    /// snapshot time — checked under a re-acquired lock before the
    /// trimmed result is written back (CAS).
    SummarizeTrim {
        snapshot: Vec<librefang_types::message::Message>,
        effective_keep_recent: usize,
        keep_count: usize,
        model: String,
        echo_policy: librefang_types::model_catalog::ReasoningEchoPolicy,
        snapshot_generation: u64,
    },
}

/// Acquire the two lock namespaces that serialize cron-session write-back.
/// The global order is agent first, then session; message sends use the same
/// order, so prune cannot blind-overwrite a concurrent appended turn or form
/// an AB-BA cycle.
async fn acquire_cron_prune_write_locks(
    agent_lock: Arc<tokio::sync::Mutex<()>>,
    session_lock: Arc<tokio::sync::Mutex<()>>,
) -> (
    tokio::sync::OwnedMutexGuard<()>,
    tokio::sync::OwnedMutexGuard<()>,
) {
    let agent_guard = agent_lock.lock_owned().await;
    let session_guard = session_lock.lock_owned().await;
    (agent_guard, session_guard)
}

/// Cron-session prune / compaction with the lock released across the LLM
/// `try_summarize_trim` await.
///
/// See the in-place comment in `run_cron_scheduler_loop` (the call site)
/// for the full rationale — the short version is that holding the
/// per-session mutex across a slow provider call stalls every sibling
/// cron fire for the same `(agent, "cron")` session. We split the work
/// into three phases:
///
///   1. **Plan** under the lock: load the session, decide what to do,
///      and either finish (Prune / nothing) or return a snapshot for the
///      LLM call along with the current `messages_generation`.
///   2. **Summarize** lock-free.
///   3. **Apply** under a re-acquired lock, gated by a generation-counter
///      CAS so a concurrent writer's result is never silently overwritten.
#[allow(clippy::too_many_arguments)]
async fn cron_prune_session(
    kernel_job: &Arc<LibreFangKernel>,
    agent_id: AgentId,
    cron_sid: SessionId,
    job_name: &str,
    prune_lock: Arc<tokio::sync::Mutex<()>>,
    max_tokens: Option<u64>,
    max_messages: Option<usize>,
    warn_threshold: Option<u64>,
    warn_fallback: Option<u64>,
    compaction_mode: librefang_types::config::CronCompactionMode,
    keep_recent_cfg: usize,
) {
    let agent_lock = kernel_job
        .agents
        .agent_msg_locks
        .entry(agent_id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();

    // Phase 1 — plan under both write locks. The cheap Prune path performs
    // its blind storage upsert here, so it must serialize with persistent
    // cron message sends on the agent lock as well as sibling compaction on
    // the session lock.
    let plan = {
        let (_agent_guard, _session_guard) =
            acquire_cron_prune_write_locks(agent_lock.clone(), prune_lock.clone()).await;
        cron_prune_plan(
            kernel_job,
            agent_id,
            cron_sid,
            job_name,
            max_tokens,
            max_messages,
            warn_threshold,
            warn_fallback,
            compaction_mode,
            keep_recent_cfg,
        )
        .await
    };

    let (snapshot, effective_keep_recent, keep_count, model, echo_policy, snapshot_generation) =
        match plan {
            CronPrunePlan::Done => return,
            CronPrunePlan::SummarizeTrim {
                snapshot,
                effective_keep_recent,
                keep_count,
                model,
                echo_policy,
                snapshot_generation,
            } => (
                snapshot,
                effective_keep_recent,
                keep_count,
                model,
                echo_policy,
                snapshot_generation,
            ),
        };

    // Phase 2 — summarize lock-free. Tens of seconds on a congested
    // provider; sibling cron fires for this same `(agent, "cron")`
    // session must not be blocked here.
    let new_messages_opt = try_summarize_trim(
        &snapshot,
        effective_keep_recent,
        {
            // `model` above is the agent's, so the driver has to be one that
            // can serve it: an explicitly configured aux chain, else the
            // agent's own — never `AuxClient`'s process-wide primary (#8093).
            // The registry lookup that produced `model` already established the
            // agent is present; if it has gone since, fall back to the aux
            // resolution rather than skipping the trim.
            match kernel_job.agents.registry.get(agent_id) {
                Some(e) => kernel_job
                    .side_task_driver(&e.manifest, librefang_types::config::AuxTask::Compression),
                None => kernel_job
                    .llm
                    .aux_client
                    .load()
                    .driver_for(librefang_types::config::AuxTask::Compression),
            }
        },
        &model,
        echo_policy,
    )
    .await;

    // Phase 3 — re-acquire and CAS on `messages_generation`. If another
    // fire already wrote to this session (its `set_messages` /
    // `mark_messages_mutated` bumped the counter), our trimmed result is
    // based on a stale snapshot and we drop it; the concurrent writer wins.
    //
    // The persistent `(agent, "cron")` message send goes through
    // `send_message_full` with `session_id_override = None`, which serializes
    // on `agent_msg_locks[agent_id]` — a DIFFERENT lock namespace than
    // `prune_lock` (`session_msg_locks[cron_sid]`). Because `save_session` is a
    // blind last-writer-wins upsert with no storage-level generation CAS, the
    // in-memory generation re-check below cannot exclude a message-send commit
    // that lands between it and our write-back while that writer holds only the
    // agent lock. Acquire `agent_msg_locks[agent_id]` here as the OUTER guard
    // (before `prune_lock`) so the whole re-check-then-write-back cycle is
    // mutually exclusive with the persistent-cron send; without it, an appended
    // cron turn committed in that window would be silently overwritten by our
    // trim result. Ordering is agent-lock-then-session-lock, matching the
    // global acquisition order in `send_message_full`; `session_msg_locks[cron_sid]`
    // is only ever held by the prune itself (no message send uses `cron_sid` as
    // a `session_id_override`), so no session-then-agent path exists on this
    // pair and there is no AB-BA cycle. The guard is dropped when this function
    // returns, before the fire's own `send_message_full` call re-acquires the
    // agent lock, so there is no self-re-entry on the non-reentrant mutex.
    let (_agent_guard, _session_guard) =
        acquire_cron_prune_write_locks(agent_lock, prune_lock).await;
    let mut session = match kernel_job.memory.substrate.get_session(cron_sid) {
        Ok(Some(s)) => s,
        Ok(None) | Err(_) => {
            // Session disappeared (race with reset) — nothing to write back.
            return;
        }
    };
    if session.messages_generation != snapshot_generation {
        tracing::info!(
            agent_id = %agent_id,
            session_id = %cron_sid,
            job = %job_name,
            snapshot_generation,
            current_generation = session.messages_generation,
            "cron SummarizeTrim: session changed during LLM call; \
             a concurrent writer won the write-back, dropping our result"
        );
        return;
    }

    match new_messages_opt {
        Some(new_messages) => {
            let kept = new_messages.len();
            session.set_messages(new_messages);
            tracing::info!(
                agent_id = %agent_id,
                session_id = %cron_sid,
                job = %job_name,
                kept,
                "cron session summarize-and-trim complete"
            );
        }
        None => {
            // LLM unavailable, returned a fallback placeholder, or the
            // tool-pair adjustment left nothing to summarize — fall back
            // to a plain prune so the fire is not blocked. `keep_count`
            // was computed from the snapshot; the generation CAS above
            // guarantees the live session is identical, so this drop_count
            // is still correct.
            tracing::warn!(
                agent_id = %agent_id,
                session_id = %cron_sid,
                job = %job_name,
                "cron SummarizeTrim: LLM summarization failed or returned empty; \
                 falling back to Prune"
            );
            let drop_count = session.messages.len() - keep_count;
            apply_cron_prune(&mut session, drop_count);
        }
    }

    // Post-compaction approach-warn (#3693), now against the post-trim
    // session under the re-acquired lock so it sees the freshest state.
    cron_emit_warn_threshold(
        agent_id,
        cron_sid,
        job_name,
        &session,
        warn_threshold,
        max_tokens,
        warn_fallback,
        /* post_compaction = */ true,
    );

    let _ = kernel_job
        .memory
        .substrate
        .save_session_async(&session)
        .await;
}

/// Under-lock planning step. Either resolves a cheap (no-LLM) compaction
/// path fully (and returns `Done`), or returns a snapshot for the
/// SummarizeTrim path that will run lock-free.
#[allow(clippy::too_many_arguments)]
async fn cron_prune_plan(
    kernel_job: &Arc<LibreFangKernel>,
    agent_id: AgentId,
    cron_sid: SessionId,
    job_name: &str,
    max_tokens: Option<u64>,
    max_messages: Option<usize>,
    warn_threshold: Option<u64>,
    warn_fallback: Option<u64>,
    compaction_mode: librefang_types::config::CronCompactionMode,
    keep_recent_cfg: usize,
) -> CronPrunePlan {
    let mut session = match kernel_job.memory.substrate.get_session(cron_sid) {
        Ok(Some(s)) => s,
        Ok(None) | Err(_) => return CronPrunePlan::Done,
    };

    let keep_count = cron_compute_keep_count(&session.messages, max_messages, max_tokens);
    let needs_compaction = keep_count < session.messages.len();

    if !needs_compaction {
        // Even with no compaction we still want to fire the
        // post-compaction warn so operators see the trend.
        cron_emit_warn_threshold(
            agent_id,
            cron_sid,
            job_name,
            &session,
            warn_threshold,
            max_tokens,
            warn_fallback,
            /* post_compaction = */ false,
        );
        return CronPrunePlan::Done;
    }

    use librefang_types::config::CronCompactionMode;
    // #4683 review: re-route SummarizeTrim → Prune when the cap is too
    // tight for [summary] + 1-msg-tail (keep_count < 2). Without this,
    // SummarizeTrim would always write 2 messages back into a session
    // whose cap permits at most keep_count, and the next fire would
    // re-enter SummarizeTrim → endless aux LLM round-trips with no
    // convergence.
    let effective_compaction_mode = cron_resolve_compaction_mode(compaction_mode, keep_count);
    if compaction_mode == CronCompactionMode::SummarizeTrim
        && effective_compaction_mode == CronCompactionMode::Prune
    {
        tracing::warn!(
            agent_id = %agent_id,
            session_id = %cron_sid,
            job = %job_name,
            keep_count,
            "cron SummarizeTrim: cap too tight for [summary] + tail (keep_count < 2); falling back to Prune"
        );
    }

    match effective_compaction_mode {
        CronCompactionMode::Prune => {
            // Fully resolved under the lock — no await.
            let drop_count = session.messages.len() - keep_count;
            apply_cron_prune(&mut session, drop_count);
            cron_emit_warn_threshold(
                agent_id,
                cron_sid,
                job_name,
                &session,
                warn_threshold,
                max_tokens,
                warn_fallback,
                /* post_compaction = */ true,
            );
            let _ = kernel_job
                .memory
                .substrate
                .save_session_async(&session)
                .await;
            CronPrunePlan::Done
        }
        CronCompactionMode::SummarizeTrim => {
            // Snapshot + drop lock; the LLM call runs lock-free and a
            // re-acquired lock + generation CAS guards the write-back.
            //
            // Model: use the agent's model when available, otherwise an
            // empty string. `try_summarize_trim` fast-fails on empty
            // model names so we skip the LLM call (and the resulting
            // lock-free await) entirely and route straight to the
            // plain-prune fallback in the apply phase. Missing the
            // agent from the registry mid-cron is a symptom of a
            // registry / scheduler inconsistency worth surfacing.
            let model = match kernel_job.agents.registry.get(agent_id) {
                Some(e) => librefang_runtime::agent_loop::strip_provider_prefix(
                    &e.manifest.model.model,
                    &e.manifest.model.provider,
                ),
                None => {
                    tracing::warn!(
                        agent_id = %agent_id,
                        session_id = %cron_sid,
                        job = %job_name,
                        "cron SummarizeTrim: agent missing from registry; \
                         skipping LLM summary and falling back to plain prune"
                    );
                    String::new()
                }
            };
            let effective_keep_recent = cron_clamp_keep_recent(keep_recent_cfg, keep_count);
            let echo_policy = kernel_job.lookup_reasoning_echo_policy(&model);
            CronPrunePlan::SummarizeTrim {
                snapshot: session.messages.clone(),
                effective_keep_recent,
                keep_count,
                model,
                echo_policy,
                snapshot_generation: session.messages_generation,
            }
        }
    }
}

/// Emit the post-compaction "approaching context budget" warn (#3693).
///
/// Lifted from the inline block so both the lock-held cheap-path and the
/// re-acquired lock-held SummarizeTrim path can call it against the
/// freshest `session.messages` snapshot they hold.
#[allow(clippy::too_many_arguments)]
fn cron_emit_warn_threshold(
    agent_id: AgentId,
    cron_sid: SessionId,
    job_name: &str,
    session: &librefang_memory::session::Session,
    warn_threshold: Option<u64>,
    max_tokens: Option<u64>,
    warn_fallback: Option<u64>,
    post_compaction: bool,
) {
    let Some(threshold) = warn_threshold else {
        return;
    };
    use librefang_runtime::compactor::estimate_token_count;
    let estimated = estimate_token_count(&session.messages, None, None) as u64;
    if estimated < threshold {
        return;
    }
    let budget = max_tokens.or(warn_fallback);
    // `post_compaction` distinguishes "we just shrank and the session is
    // still over the soft threshold" (real signal — the current fire's
    // content is large) from "the session was already over threshold
    // before any compaction" (operator should tighten the cap). After
    // SummarizeTrim succeeds, the synthetic summary message can itself
    // be large enough to keep the estimate above threshold, so this warn
    // landing right after a successful compaction is expected — not a bug.
    tracing::warn!(
        agent_id = %agent_id,
        session_id = %cron_sid,
        job = %job_name,
        tokens = estimated,
        threshold = threshold,
        budget = ?budget,
        messages = session.messages.len(),
        post_compaction = post_compaction,
        "cron session approaching context budget — \
         consider lowering cron_session_max_tokens, \
         enabling cron_session_max_messages, or \
         setting session_mode = \"new\" on this job"
    );
}

#[cfg(test)]
mod tests {
    //! Structural tests for the `cron_prune_session` lock-release pattern introduced by the cron-prune-lock-across-llm-await fix.
    //! These tests do not construct a full `LibreFangKernel`; instead they reproduce the exact mutex + generation-CAS shape used in the helper above and assert the two load-bearing invariants:
    //!
    //!   1. Two concurrent prune fires must be able to stand inside the summarize await at the same moment, which is what proves the lock is **not** held across it.
    //!      A `tokio::sync::Barrier` states that structurally, so real serialization deadlocks and is reported rather than being inferred from a wall-clock budget.
    //!   2. When a concurrent writer bumps `messages_generation` during the lock-free window, the loser's CAS check fires and its trimmed result is dropped instead of overwriting the winner.
    //!
    //! Full end-to-end coverage against a real kernel + LLM driver lives
    //! in `crates/librefang-kernel/tests/cron_compaction_test.rs` and the
    //! `librefang-api` integration suite.

    use super::acquire_cron_prune_write_locks;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Mutex;

    /// Mirror of the production three-phase pattern, with an injected slow
    /// "summarize" closure standing in for `try_summarize_trim`. Returns
    /// `(applied, snapshot_at_lock)` so tests can assert both the CAS
    /// decision and the snapshot freshness.
    async fn prune_with_seam<F, Fut>(
        lock: Arc<Mutex<()>>,
        shared_generation: Arc<std::sync::atomic::AtomicU64>,
        summarize: F,
    ) -> (bool, u64)
    where
        F: FnOnce(u64) -> Fut,
        Fut: std::future::Future<Output = u64>,
    {
        use std::sync::atomic::Ordering;

        // Phase 1: lock + snapshot.
        let snapshot_generation = {
            let _g = lock.lock().await;
            shared_generation.load(Ordering::Acquire)
        };

        // Phase 2: lock-free await.
        let new_value = summarize(snapshot_generation).await;

        // Phase 3: re-acquire + CAS.
        let _g = lock.lock().await;
        let current = shared_generation.load(Ordering::Acquire);
        if current != snapshot_generation {
            return (false, snapshot_generation);
        }
        shared_generation.fetch_add(1, Ordering::Release);
        // (Production code would apply `new_value` to the session here.)
        let _ = new_value;
        (true, snapshot_generation)
    }

    /// Two concurrent fires must be able to stand inside the summarize await at the same moment.
    ///
    /// That is the whole property: phase 2 runs lock-free, so the second fire's phase 1 cannot be blocked by the first fire still summarizing.
    /// The barrier states it structurally — it releases only once both fires have arrived, so if the lock were ever held across the await the second could never arrive, the first would wait forever, and the timeout below turns that deadlock into a named failure.
    ///
    /// An earlier version measured wall-clock instead, asserting two 200ms fires finished in under 350ms.
    /// That reads as the same claim but is not: it also fails when a loaded runner simply delays a sleep, which is what it did on CI at 432ms with nothing wrong with the lock.
    /// A timing bound cannot separate "serialized" from "descheduled", and on a shared two-core runner executing the whole suite in parallel the two are indistinguishable.
    /// The timeout here is generous precisely because it is no longer measuring anything — it only has to outlast scheduling noise, since real serialization never completes at all.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cron_prune_release_lock_across_summarize_concurrent() {
        let lock = Arc::new(Mutex::new(()));
        let gen_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let inside_summarize = Arc::new(tokio::sync::Barrier::new(2));

        let spawn_fire = |barrier: Arc<tokio::sync::Barrier>| {
            let lock = lock.clone();
            let gen = gen_counter.clone();
            tokio::spawn(async move {
                prune_with_seam(lock, gen, move |snap| async move {
                    barrier.wait().await;
                    snap
                })
                .await
            })
        };

        let task_a = spawn_fire(inside_summarize.clone());
        let task_b = spawn_fire(inside_summarize.clone());

        let (res_a, res_b) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(task_a, task_b)
        })
        .await
        .expect(
            "the two fires never stood inside summarize together, so the prune lock is being held across the await",
        );

        res_a.expect("task A panicked");
        res_b.expect("task B panicked");
    }

    /// When the generation counter is bumped during the lock-free window
    /// (simulating a concurrent writer landing its own trim), the second
    /// CAS check must fire and the loser's apply must be skipped.
    #[tokio::test(flavor = "multi_thread")]
    async fn cron_prune_cas_drops_stale_writeback() {
        use std::sync::atomic::Ordering;

        let lock = Arc::new(Mutex::new(()));
        let gen_counter = Arc::new(std::sync::atomic::AtomicU64::new(7));

        // Run a single "fire" whose summarize step bumps the generation
        // mid-flight (as if another fire wrote between our snapshot and
        // our re-acquisition).
        let gen_for_seam = gen_counter.clone();
        let (applied, snapshot) = prune_with_seam(lock, gen_counter.clone(), |snap| async move {
            // Concurrent writer: bump the counter while the seam owner
            // is mid-await. In production this is another cron fire
            // that completed its own apply phase.
            gen_for_seam.fetch_add(1, Ordering::Release);
            snap
        })
        .await;

        assert_eq!(snapshot, 7, "snapshot must reflect the pre-bump generation");
        assert!(
            !applied,
            "the loser's apply must be skipped after a concurrent generation bump"
        );
        // Generation reflects only the concurrent writer's bump, not ours.
        assert_eq!(
            gen_counter.load(Ordering::Acquire),
            8,
            "loser must not have bumped the generation again"
        );
    }

    /// Without a concurrent bump, the single-fire CAS path completes
    /// normally and the generation advances by one (our own apply).
    #[tokio::test(flavor = "multi_thread")]
    async fn cron_prune_cas_applies_when_uncontended() {
        use std::sync::atomic::Ordering;

        let lock = Arc::new(Mutex::new(()));
        let gen_counter = Arc::new(std::sync::atomic::AtomicU64::new(3));

        let (applied, snapshot) = prune_with_seam(lock, gen_counter.clone(), |snap| async move {
            // No bump from a sibling writer.
            tokio::time::sleep(Duration::from_millis(10)).await;
            snap
        })
        .await;

        assert_eq!(snapshot, 3);
        assert!(applied, "uncontested single fire must apply its result");
        assert_eq!(gen_counter.load(Ordering::Acquire), 4);
    }

    /// Structural mirror of finding #22: the persistent `(agent, "cron")`
    /// message send serializes on `agent_msg_locks[agent_id]`, a DIFFERENT
    /// lock than the prune's `session_msg_locks[cron_sid]`. Because
    /// `save_session` is a blind last-writer-wins upsert with no storage-level
    /// generation CAS, the prune's phase-3 in-memory generation re-check is not
    /// atomic with its write-back: a message-send commit that lands between the
    /// re-check and the blind save silently loses its appended turn — unless
    /// the prune's phase-3 also holds the agent lock.
    ///
    /// This reproduces the exact interleaving (send commits inside the prune's
    /// re-check → write-back window) and asserts the appended cron turn survives
    /// ONLY when phase 3 holds the agent lock. Like the sibling tests it does
    /// not construct a full `LibreFangKernel`; it reproduces the two-lock +
    /// blind-upsert shape of `cron_prune_session` phase 3.
    async fn prune_phase3_race(hold_agent_lock: bool) -> Vec<String> {
        // agent_msg_locks[agent_id] and session_msg_locks[cron_sid] analogues.
        let agent_lock = Arc::new(Mutex::new(()));
        let session_lock = Arc::new(Mutex::new(()));
        // "Storage": (messages, generation). Blind last-writer-wins, no
        // storage-level CAS — exactly like `save_session`.
        let store = Arc::new(std::sync::Mutex::new((vec!["m0".to_string()], 0u64)));

        // Phase 1 — snapshot under the session lock.
        let snapshot_gen = {
            let _s = session_lock.lock().await;
            store.lock().unwrap().1
        };
        // Phase 2 — summarize lock-free; the trim drops the old message.
        let trimmed: Vec<String> = vec!["m0-summary".to_string()];

        // Coordination so the send commits inside the prune's re-check →
        // write-back window rather than before it (before it, the generation
        // CAS would catch the change and drop the trim — the benign outcome).
        let send_may_go = Arc::new(tokio::sync::Notify::new());
        let send_done = Arc::new(tokio::sync::Notify::new());

        // The concurrent persistent-cron message send: it serializes on the
        // agent lock, appends its turn, bumps the generation, and commits.
        let a_send = agent_lock.clone();
        let store_send = store.clone();
        let may = send_may_go.clone();
        let done = send_done.clone();
        let send = tokio::spawn(async move {
            may.notified().await; // wait until the prune is mid-phase-3
            let _ag = a_send.lock().await; // parks here iff the prune holds it
            let mut s = store_send.lock().unwrap();
            s.0.push("cron-turn".to_string());
            s.1 += 1;
            drop(s);
            done.notify_one();
        });

        // Phase 3 — re-check + write-back. The fix acquires the agent lock
        // (outer) before the session lock so the send above cannot interleave.
        let _agent_g = if hold_agent_lock {
            Some(agent_lock.clone().lock_owned().await)
        } else {
            None
        };
        let _session_g = session_lock.lock().await;
        let current = store.lock().unwrap().1;
        // Let the send attempt its commit now — inside our window.
        send_may_go.notify_one();
        if hold_agent_lock {
            // Fix: we hold the agent lock, so the send is parked and cannot
            // commit until we release. Give it time to (fail to) run.
            tokio::time::sleep(Duration::from_millis(50)).await;
        } else {
            // Buggy shape: no agent lock held, so the send commits now.
            send_done.notified().await;
        }
        if current == snapshot_gen {
            // Blind overwrite modelling `set_messages` + `save_session`.
            let mut s = store.lock().unwrap();
            s.0 = trimmed;
            s.1 = current + 1;
        }
        drop(_session_g);
        drop(_agent_g);

        send.await.expect("send task panicked");
        let final_messages = store.lock().unwrap().0.clone();
        final_messages
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cron_prune_phase3_agent_lock_preserves_appended_turn() {
        // With the fix (phase 3 holds the agent lock) the send's appended turn
        // survives the prune's blind write-back.
        let with_fix = prune_phase3_race(true).await;
        assert!(
            with_fix.iter().any(|m| m == "cron-turn"),
            "appended cron turn was lost despite phase 3 holding the agent lock \
             (final messages: {with_fix:?})"
        );

        // Without the agent lock in phase 3 the same interleaving silently
        // drops the appended turn — this is the bug the fix prevents.
        let without_fix = prune_phase3_race(false).await;
        assert!(
            !without_fix.iter().any(|m| m == "cron-turn"),
            "expected the pre-fix shape to lose the appended turn, but it \
             survived (final messages: {without_fix:?}) — the test no longer \
             reproduces finding #22"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cron_prune_write_locks_are_acquired_agent_then_session() {
        let agent_lock = Arc::new(Mutex::new(()));
        let session_lock = Arc::new(Mutex::new(()));
        let session_guard = session_lock.lock().await;
        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();

        let task_agent_lock = agent_lock.clone();
        let task_session_lock = session_lock.clone();
        let task = tokio::spawn(async move {
            let guards = acquire_cron_prune_write_locks(task_agent_lock, task_session_lock).await;
            acquired_tx.send(()).unwrap();
            release_rx.await.unwrap();
            drop(guards);
        });

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if agent_lock.try_lock().is_err() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("prune helper never acquired the agent lock");

        drop(session_guard);
        acquired_rx.await.unwrap();
        assert!(
            agent_lock.try_lock().is_err(),
            "agent lock must remain held for the full prune write section"
        );
        release_tx.send(()).unwrap();
        task.await.unwrap();
        assert!(agent_lock.try_lock().is_ok());
        assert!(session_lock.try_lock().is_ok());
    }
}

#[cfg(test)]
mod agent_turn_outcome_tests {
    use super::*;
    use crate::cron::CronScheduler;
    use librefang_runtime::agent_loop::AgentLoopResult;
    use librefang_types::scheduler::{CronAction, CronDelivery, CronJob, CronJobId, CronSchedule};

    fn recurring_job(sched: &CronScheduler) -> CronJobId {
        let job = CronJob {
            id: CronJobId::new(),
            agent_id: AgentId::new(),
            name: "capped-job".into(),
            enabled: true,
            schedule: CronSchedule::Every { every_secs: 3600 },
            action: CronAction::SystemEvent {
                text: "ping".into(),
            },
            delivery: CronDelivery::None,
            delivery_targets: Vec::new(),
            peer_id: None,
            session_mode: None,
            created_at: chrono::Utc::now(),
            last_run: None,
            next_run: None,
            owner: None,
        };
        sched.add_job(job, false).unwrap()
    }

    #[test]
    fn capped_agent_turn_counts_toward_auto_disable() {
        let tmp = tempfile::tempdir().unwrap();
        let sched = CronScheduler::new(tmp.path(), 100);
        let id = recurring_job(&sched);
        let capped = AgentLoopResult {
            hit_iteration_cap: true,
            truncated_by_continuation: false,
            iterations: 50,
            response: "partial".into(),
            ..Default::default()
        };

        for _ in 0..crate::cron::MAX_CONSECUTIVE_ERRORS {
            record_agent_turn_outcome(&sched, id, &capped);
        }

        let meta = sched.get_meta(id).unwrap();
        assert_eq!(meta.consecutive_errors, crate::cron::MAX_CONSECUTIVE_ERRORS);
        assert!(
            meta.last_status
                .as_deref()
                .is_some_and(|s| s.starts_with("error: hit the iteration cap after 50 iterations")),
            "unexpected last_status: {:?}",
            meta.last_status
        );
        assert!(
            !meta.job.enabled && meta.auto_disabled,
            "a job that caps on every fire must be auto-disabled like any repeatedly failing job"
        );
    }

    #[test]
    fn completed_agent_turn_resets_the_error_counter() {
        let tmp = tempfile::tempdir().unwrap();
        let sched = CronScheduler::new(tmp.path(), 100);
        let id = recurring_job(&sched);
        let capped = AgentLoopResult {
            hit_iteration_cap: true,
            truncated_by_continuation: false,
            ..Default::default()
        };
        record_agent_turn_outcome(&sched, id, &capped);
        assert_eq!(sched.get_meta(id).unwrap().consecutive_errors, 1);

        record_agent_turn_outcome(&sched, id, &AgentLoopResult::default());

        let meta = sched.get_meta(id).unwrap();
        assert_eq!(meta.consecutive_errors, 0);
        assert_eq!(meta.last_status.as_deref(), Some("ok"));
    }
}

#[cfg(all(test, unix))]
mod dispatch_tests {
    //! Tests for `dispatch_due_jobs` and the fire-time `pre_check_script` gate against a booted kernel.

    use super::{cron_pre_check_gate, dispatch_due_jobs};
    use crate::kernel::LibreFangKernel;
    use librefang_types::config::KernelConfig;
    use librefang_types::scheduler::{CronAction, CronDelivery, CronJob, CronJobId, CronSchedule};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::time::Duration;

    fn write_executable(path: &std::path::Path, body: &str) {
        std::fs::write(path, body).unwrap();
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }

    fn job(agent_id: librefang_types::agent::AgentId, name: &str, action: CronAction) -> CronJob {
        CronJob {
            id: CronJobId::new(),
            agent_id,
            name: name.into(),
            enabled: true,
            schedule: CronSchedule::Cron {
                expr: "0 * * * *".into(),
                tz: None,
            },
            action,
            delivery: CronDelivery::None,
            delivery_targets: Vec::new(),
            peer_id: None,
            owner: None,
            session_mode: None,
            created_at: chrono::Utc::now(),
            last_run: None,
            next_run: None,
        }
    }

    /// A job persisted before add-time validation covered `pre_check_script` (or hand-edited on disk) must not get its out-of-allowlist script executed at fire time.
    #[tokio::test]
    async fn pre_check_gate_refuses_script_outside_allowlist() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("scripts")).unwrap();
        let marker = home.path().join("ran");
        let outside = home.path().join("outside.sh");
        write_executable(
            &outside,
            &format!(
                "#!/bin/sh\ntouch '{}'\necho '{{\"wakeAgent\": false}}'\n",
                marker.display()
            ),
        );

        let wake = cron_pre_check_gate("job", &outside.to_string_lossy(), home.path(), None).await;

        assert!(
            wake,
            "a rejected gate path must fail open and wake the agent"
        );
        assert!(
            !marker.exists(),
            "a script outside <home>/scripts must never be executed"
        );
    }

    #[tokio::test]
    async fn pre_check_gate_runs_script_inside_allowlist() {
        let home = tempfile::tempdir().unwrap();
        let scripts = home.path().join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        write_executable(
            &scripts.join("gate.sh"),
            "#!/bin/sh\necho '{\"wakeAgent\": false}'\n",
        );

        let wake = cron_pre_check_gate("job", "gate.sh", home.path(), None).await;

        assert!(
            !wake,
            "an allowlisted gate answering wakeAgent=false must skip the agent"
        );
    }

    /// A slow wake-gate script must not hold up dispatch of the other jobs due in the same tick.
    ///
    /// Asserted structurally rather than by wall-clock: when `dispatch_due_jobs` returns, the gated job must still be pending (its gate script is still sleeping in the spawned task) while the system event behind it is already recorded.
    /// Before the gate moved into the spawned task, dispatch awaited the script inline, so the gated job was already recorded by the time dispatch returned.
    #[tokio::test(flavor = "multi_thread")]
    async fn slow_pre_check_script_does_not_block_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let home_dir = dir.path().to_path_buf();
        std::fs::create_dir_all(home_dir.join("data")).unwrap();
        let scripts = home_dir.join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        let gate = scripts.join("slow-gate.sh");
        write_executable(&gate, "#!/bin/sh\nsleep 3\necho '{\"wakeAgent\": false}'\n");

        let config = KernelConfig {
            home_dir: home_dir.clone(),
            data_dir: home_dir.join("data"),
            ..KernelConfig::default()
        };
        let kernel =
            Arc::new(LibreFangKernel::boot_with_config(config).expect("Kernel should boot"));
        let agent_id = kernel
            .agents
            .registry
            .list()
            .iter()
            .find(|a| a.name == "assistant")
            .expect("assistant should exist")
            .id;

        let gated = job(
            agent_id,
            "slow-gate",
            CronAction::AgentTurn {
                message: "hi".into(),
                model_override: None,
                timeout_secs: None,
                pre_check_script: Some(gate.to_string_lossy().into_owned()),
                pre_script: None,
                silent_marker: None,
            },
        );
        let event = job(
            agent_id,
            "after-gate",
            CronAction::SystemEvent { text: "x".into() },
        );
        let scheduler = &kernel.workflows.cron_scheduler;
        let gated_id = scheduler.add_job(gated, false).unwrap();
        let event_id = scheduler.add_job(event, false).unwrap();
        let due = vec![
            scheduler.get_job(gated_id).unwrap(),
            scheduler.get_job(event_id).unwrap(),
        ];

        dispatch_due_jobs(&kernel, due).await;

        assert_eq!(
            scheduler.get_meta(event_id).unwrap().last_status.as_deref(),
            Some("ok"),
            "the system event queued behind the gated job must be dispatched in the same call"
        );
        assert_eq!(
            scheduler.get_meta(gated_id).unwrap().last_status,
            None,
            "dispatch must not wait for the gate script to finish"
        );

        // The gate still runs in the spawned fire and records success when it skips the agent.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if scheduler.get_meta(gated_id).unwrap().last_status.as_deref() == Some("ok") {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "gated job never recorded its wakeAgent=false skip"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        kernel.shutdown();
    }

    /// An inline `SystemEvent` fire must reach `cron_jobs.json` before `dispatch_due_jobs` returns, not on the next 20-tick periodic flush, or a crash in that window re-fires the job on restart.
    #[tokio::test(flavor = "multi_thread")]
    async fn inline_system_event_fire_is_persisted_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let home_dir = dir.path().to_path_buf();
        std::fs::create_dir_all(home_dir.join("data")).unwrap();
        let config = KernelConfig {
            home_dir: home_dir.clone(),
            data_dir: home_dir.join("data"),
            ..KernelConfig::default()
        };
        let kernel =
            Arc::new(LibreFangKernel::boot_with_config(config).expect("Kernel should boot"));
        let agent_id = kernel
            .agents
            .registry
            .list()
            .iter()
            .find(|a| a.name == "assistant")
            .expect("assistant should exist")
            .id;

        let scheduler = &kernel.workflows.cron_scheduler;
        let event_id = scheduler
            .add_job(
                job(
                    agent_id,
                    "inline-event",
                    CronAction::SystemEvent { text: "x".into() },
                ),
                false,
            )
            .unwrap();
        scheduler.persist().unwrap();
        let due = vec![scheduler.get_job(event_id).unwrap()];

        dispatch_due_jobs(&kernel, due).await;

        let reloaded = crate::cron::CronScheduler::new(&home_dir, 100);
        reloaded.load().unwrap();
        assert_eq!(
            reloaded.get_meta(event_id).unwrap().last_status.as_deref(),
            Some("ok"),
            "the inline fire's state must be on disk when dispatch returns"
        );

        kernel.shutdown();
    }
}

/// The `peer_id` of every episodic row whose content contains `needle`.
///
/// Read straight from the substrate because that column is the assertion's subject and it is not echoed on `MemoryFragment`; the recall below is then the user-visible half of the same fact.
/// Substrate errors panic here rather than returning an empty list: "no row" and "the pool or the query is broken" would otherwise be the same observation, and the failure would be reported as the cron path's fault.
#[cfg(test)]
fn episodic_row_peers(kernel: &LibreFangKernel, needle: &str) -> Vec<Option<String>> {
    let conn = kernel
        .memory
        .substrate
        .pool()
        .get()
        .expect("substrate pool must be open");
    let mut stmt = conn
        .prepare(
            "SELECT peer_id FROM memories WHERE scope = ?1 AND content LIKE ?2 ORDER BY created_at DESC",
        )
        .expect("episodic peer query must prepare");
    let pattern = format!("%{needle}%");
    let rows = stmt
        .query_map((librefang_types::memory::EPISODIC_SCOPE, &pattern), |row| {
            row.get::<_, Option<String>>(0)
        })
        .expect("episodic peer query must run");
    rows.map(|row| row.expect("peer_id must decode")).collect()
}

/// Shut the kernel down when the test's body ends, however it ends.
///
/// `Vec<Option<String>>` assertions panic on the unhappy path, and a panic would otherwise drop the `TempDir` underneath a kernel whose background loops are still running — turning an assertion failure into an unrelated I/O panic.
#[cfg(test)]
pub(super) struct ShutdownOnDrop(pub(super) Arc<LibreFangKernel>);

#[cfg(test)]
impl Drop for ShutdownOnDrop {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

/// Poll for the episodic row a fired turn writes, since `dispatch_due_jobs` returns before any job's turn finishes.
#[cfg(test)]
pub(super) async fn await_cron_episodic_row(
    kernel: &LibreFangKernel,
    needle: &str,
) -> Vec<Option<String>> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let peers = episodic_row_peers(kernel, needle);
        if !peers.is_empty() {
            return peers;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cron fire wrote no episodic row containing {needle} within 30s"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

#[cfg(test)]
pub(super) mod peer_owner_tests {
    //! #8711: a cron job that declares its owner must write memory that owner can recall, and one that declares none must keep writing unowned rows.
    //!
    //! The chain under test is `CronJob.peer_id` → `cron_sender_context` → `SenderContext.user_id` → the turn's `sender_user_id` → the episodic row's `peer_id`.
    //! Every link existed before this test but none of it was covered, which is why the gap in #8711 was read as "nothing populates or reads the field": the read lives in this file, not in `cron.rs`, where the issue looked.

    use super::{await_cron_episodic_row, dispatch_due_jobs, ShutdownOnDrop};
    use crate::kernel::LibreFangKernel;
    use librefang_types::agent::{AgentId, AgentManifest, ModelConfig};
    use librefang_types::config::{DefaultModelConfig, KernelConfig};
    use librefang_types::memory::Memory;
    use librefang_types::memory::{MemoryFilter, EPISODIC_SCOPE};
    use librefang_types::scheduler::{CronAction, CronDelivery, CronJob, CronJobId, CronSchedule};
    use std::sync::Arc;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    pub(in crate::kernel) const OWNER: &str = "tg-owner-8711";

    /// Boot a kernel whose agent answers from a mock OpenAI-compatible backend, so a cron fire runs the real agent loop and the real episodic write without dialling a provider.
    pub(in crate::kernel) async fn kernel_with_agent(
    ) -> (Arc<LibreFangKernel>, tempfile::TempDir, AgentId, MockServer) {
        let backend = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "chatcmpl-8711",
                "object": "chat.completion",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "acknowledged" },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7 }
            })))
            .mount(&backend)
            .await;

        let tmp = tempfile::tempdir().unwrap();
        let home_dir = tmp.path().to_path_buf();
        std::fs::create_dir_all(home_dir.join("data")).unwrap();
        let config = KernelConfig {
            home_dir: home_dir.clone(),
            data_dir: home_dir.join("data"),
            default_model: DefaultModelConfig::driverless(),
            ..KernelConfig::default()
        };
        let kernel = Arc::new(LibreFangKernel::boot_with_config(config).expect("kernel boots"));
        LibreFangKernel::set_self_handle(&kernel);

        let manifest = AgentManifest {
            name: "cron-owner-agent".to_string(),
            description: "cron peer ownership regression".to_string(),
            author: "test".to_string(),
            module: "builtin:chat".to_string(),
            model: ModelConfig {
                provider: "testprov".to_string(),
                model: "mock-8711".to_string(),
                base_url: Some(backend.uri()),
                ..Default::default()
            },
            ..Default::default()
        };
        let agent_id = kernel.spawn_agent(manifest).expect("agent spawns");
        (kernel, tmp, agent_id, backend)
    }

    fn agent_turn_job(agent_id: AgentId, message: &str, peer_id: Option<&str>) -> CronJob {
        CronJob {
            id: CronJobId::new(),
            agent_id,
            name: "cron-owner-probe".to_string(),
            enabled: true,
            schedule: CronSchedule::Every { every_secs: 3600 },
            action: CronAction::AgentTurn {
                message: message.to_string(),
                model_override: None,
                timeout_secs: Some(60),
                pre_check_script: None,
                pre_script: None,
                silent_marker: None,
            },
            delivery: CronDelivery::None,
            delivery_targets: Vec::new(),
            peer_id: peer_id.map(str::to_string),
            session_mode: None,
            created_at: chrono::Utc::now(),
            last_run: None,
            next_run: None,
            owner: None,
        }
    }

    /// Dispatch one job through the real cron path and wait for the episodic row its turn writes.
    async fn fire_and_await_row(
        kernel: &Arc<LibreFangKernel>,
        job: CronJob,
        probe: &str,
    ) -> Vec<Option<String>> {
        let job_id = kernel
            .workflows
            .cron_scheduler
            .add_job(job, false)
            .expect("job is accepted");
        let due = vec![kernel
            .workflows
            .cron_scheduler
            .get_job(job_id)
            .expect("job was stored")];
        dispatch_due_jobs(kernel, due).await;
        await_cron_episodic_row(kernel, probe).await
    }

    pub(in crate::kernel) async fn recall_as(
        kernel: &LibreFangKernel,
        agent_id: AgentId,
        probe: &str,
        peer: &str,
    ) -> usize {
        kernel
            .memory
            .substrate
            .recall(
                probe,
                10,
                Some(MemoryFilter {
                    agent_id: Some(agent_id),
                    scope: Some(EPISODIC_SCOPE.to_string()),
                    peer_id: Some(peer.to_string()),
                    ..Default::default()
                }),
            )
            .await
            .expect("recall runs")
            .len()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cron_fire_with_a_peer_writes_a_row_its_owner_can_recall() {
        let (kernel, _tmp, agent_id, _backend) = kernel_with_agent().await;
        let _shutdown = ShutdownOnDrop(kernel.clone());
        let probe = "cron-owner-probe-alpha";
        // `-`-separated so the LIKE/FTS fallback and the tokenising path both find it, whatever the substrate picks.
        let message = format!("{probe} report status");

        let peers = fire_and_await_row(
            &kernel,
            agent_turn_job(agent_id, &message, Some(OWNER)),
            probe,
        )
        .await;

        assert_eq!(
            peers,
            vec![Some(OWNER.to_string())],
            "a job with `peer_id` must write its episodic row under that peer, not NULL"
        );
        assert_eq!(
            recall_as(&kernel, agent_id, probe, OWNER).await,
            1,
            "the owner's peer-scoped recall must find the row the job's fire wrote"
        );
        assert_eq!(
            recall_as(&kernel, agent_id, probe, "tg-someone-else").await,
            0,
            "another peer must not see it — the strict `peer_id = ?` predicate is the isolation boundary and this PR does not touch it"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cron_fire_without_a_peer_keeps_writing_an_unowned_row() {
        let (kernel, _tmp, agent_id, _backend) = kernel_with_agent().await;
        let _shutdown = ShutdownOnDrop(kernel.clone());
        let probe = "cron-owner-probe-beta";
        let message = format!("{probe} report status");

        let peers =
            fire_and_await_row(&kernel, agent_turn_job(agent_id, &message, None), probe).await;

        assert_eq!(
            peers,
            vec![None],
            "a job that declares no owner must keep the historical unowned row — this PR adds no writer, it only stops dropping an owner that was declared"
        );
        assert_eq!(
            recall_as(&kernel, agent_id, probe, OWNER).await,
            0,
            "an unowned row stays invisible to a peer-scoped recall, which is the policy part of #8711 this PR deliberately leaves alone"
        );
    }
}
