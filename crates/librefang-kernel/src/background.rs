//! Background agent executor — runs agents autonomously on schedules, timers, and conditions.
//!
//! Supports three autonomous modes:
//! - **Continuous**: Agent self-prompts on a fixed interval.
//! - **Periodic**: Agent wakes on a cron schedule — a fixed `"every 5m"` interval, or a 5/6-field calendar expression evaluated in UTC by the cron-job engine.
//! - **Proactive**: Agent wakes when matching events fire (via the trigger engine).

use crate::triggers::TriggerPattern;
use dashmap::DashMap;
use librefang_types::agent::{AgentId, ScheduleMode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

fn lock_watchers_recover(
    watchers: &std::sync::Mutex<Vec<JoinHandle<()>>>,
) -> std::sync::MutexGuard<'_, Vec<JoinHandle<()>>> {
    watchers.lock().unwrap_or_else(|poisoned| {
        warn!("Background watcher lock poisoned; recovering inner state");
        watchers.clear_poison();
        poisoned.into_inner()
    })
}

fn track_watcher(
    watchers: &std::sync::Mutex<Vec<JoinHandle<()>>>,
    stopped: &AtomicBool,
    watcher: JoinHandle<()>,
) {
    let mut guards = lock_watchers_recover(watchers);
    guards.retain(|handle| !handle.is_finished());
    if stopped.load(Ordering::Acquire) {
        watcher.abort();
    } else {
        guards.push(watcher);
    }
}

struct AbortTaskOnDrop(tokio::task::AbortHandle);

impl Drop for AbortTaskOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Outer loop handle + any inner watcher handles spawned by that loop.
struct AgentTaskEntry {
    outer: JoinHandle<()>,
    /// Inner watcher tasks spawned by this agent's loop. These hold LLM permits
    /// and must be aborted when the agent stops so permits are released promptly.
    watchers: Arc<std::sync::Mutex<Vec<JoinHandle<()>>>>,
    /// Set before watcher cleanup begins. Registration checks it while holding
    /// the watcher lock, preventing a late watcher from escaping `stop_agent`.
    stopped: Arc<AtomicBool>,
}

fn stop_task_entry(agent_id: AgentId, entry: AgentTaskEntry) {
    entry.stopped.store(true, Ordering::Release);
    entry.outer.abort();
    let mut watchers = lock_watchers_recover(&entry.watchers);
    for watcher in watchers.drain(..) {
        watcher.abort();
    }
    debug!(id = %agent_id, "Background task entry stopped");
}

fn remove_task_if_owned(
    tasks: &DashMap<AgentId, AgentTaskEntry>,
    agent_id: AgentId,
    stopped: &Arc<AtomicBool>,
) -> Option<AgentTaskEntry> {
    tasks
        .remove_if(&agent_id, |_, entry| Arc::ptr_eq(&entry.stopped, stopped))
        .map(|(_, entry)| entry)
}

fn stop_task_if_owned(
    tasks: &DashMap<AgentId, AgentTaskEntry>,
    agent_id: AgentId,
    stopped: &Arc<AtomicBool>,
) -> bool {
    let Some(entry) = remove_task_if_owned(tasks, agent_id, stopped) else {
        return false;
    };
    stop_task_entry(agent_id, entry);
    true
}

/// Maximum number of concurrent background LLM calls across all agents.
const MAX_CONCURRENT_BG_LLM: usize = 5;

/// Compiled-in default for [`BackgroundExecutor::max_consecutive_rate_limits`]
/// when the operator has not configured it via
/// `KernelConfig.background.max_consecutive_rate_limits` (issue #5168).
///
/// See [`BackgroundExecutor`] for the rationale behind the breaker. A single
/// non-rate-limited tick resets the counter, so transient blips do not
/// permanently park a healthy agent.
pub const DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS: u32 = 5;

/// Outcome of a single background tick, reported back from the inner watcher
/// task to the scheduling loop so the loop can stop hammering a rate-limited
/// provider (issue #5168).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickOutcome {
    /// The agent turn completed, or failed for a reason other than a provider
    /// rate-limit / quota exhaustion. Resets the consecutive rate-limit count.
    Ok,
    /// The agent turn failed because the LLM provider rate-limited / exhausted
    /// quota (the runtime surfaced the `RATE_LIMIT_DEFER_MARKER`). Counts
    /// toward the configured `max_consecutive_rate_limits` cap (see
    /// [`DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS`] and
    /// `KernelConfig.background.max_consecutive_rate_limits`).
    RateLimited,
}

/// Classify a kernel `send_message_*` error string into a [`TickOutcome`].
///
/// The runtime appends [`librefang_channels::message_journal::RATE_LIMIT_DEFER_MARKER`]
/// (`[rate_limit_defer_ms]=<ms>`) to the error message *only* after the
/// in-loop retry budget for a rate-limit / overload error is exhausted, so
/// its presence is a precise, already-tested signal that this turn failed on
/// a provider limit rather than a one-off transient or a logic error.
pub fn classify_tick_error(err_msg: &str) -> TickOutcome {
    if err_msg.contains(librefang_channels::message_journal::RATE_LIMIT_DEFER_MARKER) {
        TickOutcome::RateLimited
    } else {
        TickOutcome::Ok
    }
}

/// RAII guard that clears the busy flag on drop, even if the task panics.
struct BusyGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

/// Manages background task loops for autonomous agents.
///
/// The rate-limit circuit breaker (issue #5168) stops a continuous /
/// periodic loop from re-firing forever when the LLM provider is
/// rate-limited or quota-exhausted. Without this cap, a hand agent that
/// hits a long-lived provider limit (e.g. an Ollama Cloud *weekly* quota)
/// re-runs the agent loop on every `check_interval_secs` tick forever:
/// the in-loop `call_with_retry` does its bounded 3 retries, fails with
/// the deferred rate-limit error, the error is logged and dropped, the
/// `busy` flag clears, and the next tick fires the exact same doomed call
/// again. That burns the entire quota and the loop is restarted on every
/// daemon boot (`start_background_agents`), so the zombie survives
/// restarts. A single non-rate-limited successful (or non-rate-limited
/// *failed*) tick resets the counter, so transient blips do not
/// permanently park a healthy agent. The cap is configurable via
/// `KernelConfig.background.max_consecutive_rate_limits` and defaults to
/// [`DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS`].
pub struct BackgroundExecutor {
    /// Running background task handles (outer loop + inner watcher list), keyed by agent ID.
    tasks: Arc<DashMap<AgentId, AgentTaskEntry>>,
    /// Shutdown signal receiver (from Supervisor).
    shutdown_rx: watch::Receiver<bool>,
    /// SECURITY: Global semaphore to limit concurrent background LLM calls.
    llm_semaphore: Arc<tokio::sync::Semaphore>,
    /// Per-agent pause flags: when true, background ticks are skipped.
    pause_flags: DashMap<AgentId, Arc<AtomicBool>>,
    /// Cap on consecutive rate-limited ticks before the autonomous loop
    /// for an agent self-terminates (issue #5168). `0` disables the
    /// breaker (loop re-fires forever — only safe against a provider
    /// with no quota).
    max_consecutive_rate_limits: u32,
}

impl BackgroundExecutor {
    fn install_task(&self, agent_id: AgentId, entry: AgentTaskEntry) {
        if let Some(previous) = self.tasks.insert(agent_id, entry) {
            stop_task_entry(agent_id, previous);
            info!(id = %agent_id, "Replaced prior background loop");
        }
    }

    /// Create a new executor bound to the supervisor's shutdown signal,
    /// using compiled-in defaults for every knob.
    pub fn new(shutdown_rx: watch::Receiver<bool>) -> Self {
        Self::with_concurrency(shutdown_rx, MAX_CONCURRENT_BG_LLM)
    }

    /// Create a new executor with a custom concurrency limit for background LLM calls.
    ///
    /// The rate-limit circuit-breaker cap uses
    /// [`DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS`]; use [`Self::with_config`]
    /// to override it from `KernelConfig.background`.
    pub fn with_concurrency(shutdown_rx: watch::Receiver<bool>, max_concurrent: usize) -> Self {
        Self::with_config(
            shutdown_rx,
            max_concurrent,
            DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS,
        )
    }

    /// Create a new executor with full configuration: concurrency limit
    /// for background LLM calls AND the rate-limit circuit-breaker cap
    /// (issue #5168).
    ///
    /// `max_concurrent == 0` falls back to the compiled
    /// [`MAX_CONCURRENT_BG_LLM`] default so an unset config field still
    /// produces a sane semaphore. `max_consecutive_rate_limits` is
    /// honoured verbatim — `0` disables the breaker entirely, which
    /// callers can opt into explicitly when running against a provider
    /// with no quota.
    pub fn with_config(
        shutdown_rx: watch::Receiver<bool>,
        max_concurrent: usize,
        max_consecutive_rate_limits: u32,
    ) -> Self {
        let effective = if max_concurrent == 0 {
            MAX_CONCURRENT_BG_LLM
        } else {
            max_concurrent
        };
        Self {
            tasks: Arc::new(DashMap::new()),
            shutdown_rx,
            llm_semaphore: Arc::new(tokio::sync::Semaphore::new(effective)),
            pause_flags: DashMap::new(),
            max_consecutive_rate_limits,
        }
    }

    /// Pause an agent's background loop (ticks will be skipped until resumed).
    ///
    /// Safe to call before `start_agent` — pre-creates the pause flag so that
    /// when the loop does start it begins in the paused state.
    pub fn pause_agent(&self, agent_id: AgentId) {
        self.pause_flags
            .entry(agent_id)
            .or_insert_with(|| Arc::new(AtomicBool::new(true)))
            .store(true, Ordering::SeqCst);
        info!(id = %agent_id, "Background loop paused");
    }

    /// Resume a paused agent's background loop.
    pub fn resume_agent(&self, agent_id: AgentId) {
        if let Some(flag) = self.pause_flags.get(&agent_id) {
            flag.store(false, Ordering::SeqCst);
            info!(id = %agent_id, "Background loop resumed");
        }
    }

    /// Start a background loop for an agent based on its schedule mode.
    ///
    /// For `Continuous` and `Periodic` modes, spawns a tokio task that
    /// periodically sends a self-prompt message to the agent.
    /// For `Proactive` mode, registers triggers — no dedicated task needed.
    ///
    /// `send_message` is a closure that sends a message to the given agent
    /// and returns a join handle resolving to a [`TickOutcome`]. It captures
    /// an `Arc<LibreFangKernel>` from the caller. The outcome lets the
    /// scheduling loop stop re-firing an agent that is stuck on a provider
    /// rate-limit (issue #5168) instead of burning quota forever.
    pub fn start_agent<F>(
        &self,
        agent_id: AgentId,
        agent_name: &str,
        schedule: &ScheduleMode,
        send_message: F,
    ) where
        F: Fn(AgentId, String) -> tokio::task::JoinHandle<TickOutcome> + Send + Sync + 'static,
    {
        match schedule {
            ScheduleMode::Reactive => {} // nothing to do
            ScheduleMode::Continuous {
                check_interval_secs,
                ..
            } => {
                let check_interval = (*check_interval_secs).max(MIN_BACKGROUND_INTERVAL_SECS);
                if check_interval != *check_interval_secs {
                    warn!(
                        agent = %agent_name, id = %agent_id,
                        requested = *check_interval_secs, clamped = check_interval,
                        "Continuous check_interval_secs below minimum; clamping to avoid a busy loop"
                    );
                }
                let interval = std::time::Duration::from_secs(check_interval);
                let name = agent_name.to_string();
                let mut shutdown = self.shutdown_rx.clone();
                let busy = Arc::new(AtomicBool::new(false));
                let semaphore = self.llm_semaphore.clone();
                // Reuse a pre-existing pause flag (set by pause_agent before loop start)
                // so hands paused before their loop begins stay paused.
                let paused = self
                    .pause_flags
                    .entry(agent_id)
                    .or_insert_with(|| Arc::new(AtomicBool::new(false)))
                    .clone();

                info!(
                    agent = %name, id = %agent_id,
                    interval_secs = check_interval,
                    "Starting continuous background loop"
                );

                // Consecutive rate-limit tick counter (issue #5168). Updated by
                // the inner watcher from the tick outcome; read by the loop to
                // decide when to stop hammering a rate-limited provider.
                let rate_limit_streak = Arc::new(std::sync::atomic::AtomicU32::new(0));
                let max_rate_limit_streak = self.max_consecutive_rate_limits;
                // Shared list of inner watcher handles so stop_agent can abort them.
                let watcher_handles: Arc<std::sync::Mutex<Vec<JoinHandle<()>>>> =
                    Arc::new(std::sync::Mutex::new(Vec::new()));
                let watcher_handles_loop = watcher_handles.clone();
                let stopped = Arc::new(AtomicBool::new(false));
                let stopped_loop = stopped.clone();
                let stopped_cleanup = stopped.clone();
                // Do not let the task reach self-cleanup before its ownership
                // token is present in the map. `tokio::spawn` may run on a
                // different worker before `install_task` returns.
                let (installed_tx, installed_rx) = tokio::sync::oneshot::channel();
                // Self-cleanup: when this outer loop exits (cap, shutdown, or
                // any other break path), drop the DashMap entry so a stale
                // `AgentTaskEntry` does not keep `active_count()` inflated and
                // a later `start_agent` does not silently overwrite a zombie
                // (issue #5174 review).
                let tasks_for_cleanup = self.tasks.clone();

                let handle = tokio::spawn(async move {
                    if installed_rx.await.is_err() {
                        return;
                    }
                    // Stagger first tick: random jitter (0..interval) so agents
                    // don't all load sessions into memory simultaneously at boot.
                    let jitter_secs = rand::random::<u64>() % check_interval.max(1);
                    let jitter = std::time::Duration::from_secs(jitter_secs);
                    debug!(agent = %name, jitter_secs, "Continuous loop: initial jitter");
                    tokio::time::sleep(jitter).await;

                    loop {
                        tokio::select! {
                            _ = tokio::time::sleep(interval) => {}
                            _ = shutdown.changed() => {
                                info!(agent = %name, "Continuous loop: shutdown signal received");
                                break;
                            }
                        }

                        // Rate-limit circuit breaker (issue #5168): once the
                        // agent has failed N consecutive ticks on a provider
                        // rate-limit / quota exhaustion, stop re-firing it.
                        // Continuing would burn the (possibly weekly) quota on
                        // every tick forever with no chance of success until
                        // the window resets. Terminating the loop leaves the
                        // agent idle (the same terminal state as a normal
                        // stop); an operator restart / resume gets a fresh
                        // bounded budget rather than resuming an infinite loop.
                        // `max_rate_limit_streak == 0` disables the breaker
                        // entirely (operator opt-in for quota-free providers).
                        let streak = rate_limit_streak.load(Ordering::SeqCst);
                        if max_rate_limit_streak > 0 && streak >= max_rate_limit_streak {
                            warn!(
                                agent = %name,
                                id = %agent_id,
                                consecutive_rate_limits = streak,
                                max = max_rate_limit_streak,
                                "Continuous loop: provider rate-limited for {streak} consecutive \
                                 ticks — stopping the autonomous loop to stop burning quota. \
                                 Resolve the provider quota and resume / restart the agent.",
                            );
                            break;
                        }

                        // Skip tick if agent is paused (hand pause)
                        if paused.load(Ordering::SeqCst) {
                            debug!(agent = %name, "Continuous loop: skipping tick (paused)");
                            continue;
                        }

                        // Skip if previous tick is still running
                        if busy
                            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                            .is_err()
                        {
                            debug!(agent = %name, "Continuous loop: skipping tick (busy)");
                            continue;
                        }

                        // SECURITY: Acquire global LLM concurrency permit
                        let permit = match semaphore.clone().acquire_owned().await {
                            Ok(p) => p,
                            Err(_) => {
                                busy.store(false, Ordering::SeqCst);
                                break; // Semaphore closed
                            }
                        };

                        let prompt = format!(
                            "[AUTONOMOUS TICK] You are running in continuous mode. \
                             Check your goals, review shared memory for pending tasks, \
                             and take any necessary actions. Agent: {name}"
                        );
                        debug!(agent = %name, "Continuous loop: sending self-prompt");
                        let busy_clone = busy.clone();
                        let watcher_name = name.clone();
                        let streak_clone = rate_limit_streak.clone();
                        let jh = (send_message)(agent_id, prompt);
                        let abort_jh_on_drop = AbortTaskOnDrop(jh.abort_handle());
                        // Spawn a watcher with RAII guard — busy flag clears even on panic.
                        // Track the handle so stop_agent can abort it and release the permit.
                        let watcher_jh = tokio::spawn(async move {
                            let _abort_jh_on_drop = abort_jh_on_drop;
                            let _guard = BusyGuard { flag: busy_clone };
                            let _permit = permit; // drop permit when watcher exits
                            match jh.await {
                                Ok(TickOutcome::RateLimited) => {
                                    let n = streak_clone
                                        .fetch_add(1, Ordering::SeqCst)
                                        .saturating_add(1);
                                    warn!(
                                        agent = %watcher_name,
                                        id = %agent_id,
                                        consecutive_rate_limits = n,
                                        "Continuous loop: tick failed on provider rate-limit",
                                    );
                                }
                                Ok(TickOutcome::Ok) => {
                                    // A non-rate-limited tick (success or any
                                    // other failure) clears the streak so a
                                    // transient blip cannot permanently park
                                    // an otherwise-healthy agent.
                                    streak_clone.store(0, Ordering::SeqCst);
                                }
                                Err(e) => {
                                    warn!(
                                        agent = %watcher_name,
                                        id = %agent_id,
                                        error = %e,
                                        "Continuous loop: agent tick task panicked or was aborted",
                                    );
                                }
                            }
                        });
                        track_watcher(&watcher_handles_loop, &stopped_loop, watcher_jh);
                    }

                    // Self-cleanup on any break path (cap, shutdown, semaphore
                    // closed), but only while this loop still owns the map
                    // entry. A replacement may already be registered under
                    // the same agent ID.
                    stop_task_if_owned(&tasks_for_cleanup, agent_id, &stopped_cleanup);
                });

                self.install_task(
                    agent_id,
                    AgentTaskEntry {
                        outer: handle,
                        watchers: watcher_handles,
                        stopped,
                    },
                );
                let _ = installed_tx.send(());
            }
            ScheduleMode::Periodic { cron, .. } => {
                let Some(cadence) = periodic_cadence(cron, chrono::Utc::now()) else {
                    warn!(
                        agent = %agent_name, id = %agent_id, cron = %cron,
                        "Periodic schedule is a calendar cron expression that cannot be parsed or never fires; \
                         not starting the background loop rather than guessing an interval"
                    );
                    return;
                };
                // `periodic_cadence` floors an interval at MIN_BACKGROUND_INTERVAL_SECS via `parse_cron_to_secs`; say so when that floor changed what the operator wrote.
                if matches!(cadence, PeriodicCadence::Interval(_)) {
                    let raw_interval_secs = parse_cron_to_secs_raw(cron.trim());
                    if raw_interval_secs < MIN_BACKGROUND_INTERVAL_SECS {
                        warn!(
                            agent = %agent_name, id = %agent_id, cron = %cron,
                            clamped = MIN_BACKGROUND_INTERVAL_SECS,
                            "Periodic schedule interval below minimum; clamping to avoid a busy loop"
                        );
                    }
                }
                let interval_secs = match &cadence {
                    PeriodicCadence::Interval(secs) => Some(*secs),
                    PeriodicCadence::Calendar(_) => None,
                };
                let name = agent_name.to_string();
                let cron_owned = cron.clone();
                let mut shutdown = self.shutdown_rx.clone();
                let busy = Arc::new(AtomicBool::new(false));
                let semaphore = self.llm_semaphore.clone();
                // Reuse a pre-existing pause flag (set by pause_agent before loop start)
                // so hands paused before their loop begins stay paused.
                let paused = self
                    .pause_flags
                    .entry(agent_id)
                    .or_insert_with(|| Arc::new(AtomicBool::new(false)))
                    .clone();

                info!(
                    agent = %name, id = %agent_id,
                    cron = %cron, interval_secs = ?interval_secs,
                    calendar = interval_secs.is_none(),
                    "Starting periodic background loop"
                );

                // Consecutive rate-limit tick counter (issue #5168) — same
                // circuit-breaker rationale as the continuous loop above.
                let rate_limit_streak = Arc::new(std::sync::atomic::AtomicU32::new(0));
                let max_rate_limit_streak = self.max_consecutive_rate_limits;
                // Shared list of inner watcher handles so stop_agent can abort them.
                let watcher_handles: Arc<std::sync::Mutex<Vec<JoinHandle<()>>>> =
                    Arc::new(std::sync::Mutex::new(Vec::new()));
                let watcher_handles_loop = watcher_handles.clone();
                let stopped = Arc::new(AtomicBool::new(false));
                let stopped_loop = stopped.clone();
                let stopped_cleanup = stopped.clone();
                // See the continuous loop above. Registration must happen
                // before this task can take its self-cleanup path.
                let (installed_tx, installed_rx) = tokio::sync::oneshot::channel();
                // Self-cleanup on outer-task exit — see the continuous loop
                // for the rationale (issue #5174 review).
                let tasks_for_cleanup = self.tasks.clone();

                let handle = tokio::spawn(async move {
                    if installed_rx.await.is_err() {
                        return;
                    }
                    // Stagger the first tick of an interval schedule: random jitter so agents don't spike memory together.
                    // A calendar schedule gets none — its fire times are the schedule, and the LLM semaphore already bounds a burst of agents due at the same minute.
                    if let PeriodicCadence::Interval(interval_secs) = &cadence {
                        let jitter_secs = rand::random::<u64>() % (*interval_secs).max(1);
                        let jitter = std::time::Duration::from_secs(jitter_secs);
                        debug!(agent = %name, jitter_secs, "Periodic loop: initial jitter");
                        tokio::time::sleep(jitter).await;
                    }

                    // Calendar fire this loop is waiting for, kept across sleep slices until the wall clock reaches it.
                    let mut pending_fire: Option<chrono::DateTime<chrono::Utc>> = None;
                    // Last calendar fire that ticked, so the next target is always strictly after it even if the wall clock steps back.
                    let mut last_fire: Option<chrono::DateTime<chrono::Utc>> = None;
                    loop {
                        let wait = match &cadence {
                            PeriodicCadence::Interval(secs) => {
                                std::time::Duration::from_secs(*secs)
                            }
                            PeriodicCadence::Calendar(expr) => {
                                let now = chrono::Utc::now();
                                let target = match pending_fire {
                                    Some(target) => target,
                                    None => match next_calendar_fire(expr, now, last_fire) {
                                        Some(target) => target,
                                        None => {
                                            warn!(
                                                agent = %name, id = %agent_id, cron = %expr,
                                                "Periodic loop: calendar schedule has no future fire time; stopping the loop"
                                            );
                                            break;
                                        }
                                    },
                                };
                                pending_fire = Some(target);
                                // Sleep in bounded slices and re-read the wall clock: tokio timers run on the monotonic clock, which stops while the host is suspended and ignores wall-clock steps, so one day-long sleep would land the fire hours late.
                                (target - now)
                                    .to_std()
                                    .unwrap_or_default()
                                    .min(CALENDAR_RECHECK_INTERVAL)
                            }
                        };
                        tokio::select! {
                            _ = tokio::time::sleep(wait) => {}
                            _ = shutdown.changed() => {
                                info!(agent = %name, "Periodic loop: shutdown signal received");
                                break;
                            }
                        }

                        // A calendar target ticks only once the wall clock has reached it; an earlier wake-up (a recheck slice, or a timer a hair ahead of the wall clock) goes back to sleep towards the same target, so it can neither fire early nor fire twice.
                        if let Some(target) = pending_fire {
                            if chrono::Utc::now() < target {
                                continue;
                            }
                            pending_fire = None;
                            last_fire = Some(target);
                        }

                        // Rate-limit circuit breaker (issue #5168): stop
                        // re-firing once the provider has rate-limited N
                        // consecutive ticks. See the continuous loop for the
                        // full rationale. `0` disables the breaker entirely.
                        let streak = rate_limit_streak.load(Ordering::SeqCst);
                        if max_rate_limit_streak > 0 && streak >= max_rate_limit_streak {
                            warn!(
                                agent = %name,
                                id = %agent_id,
                                consecutive_rate_limits = streak,
                                max = max_rate_limit_streak,
                                "Periodic loop: provider rate-limited for {streak} consecutive \
                                 ticks — stopping the scheduled loop to stop burning quota. \
                                 Resolve the provider quota and resume / restart the agent.",
                            );
                            break;
                        }

                        // Skip tick if agent is paused (hand pause)
                        if paused.load(Ordering::SeqCst) {
                            debug!(agent = %name, "Periodic loop: skipping tick (paused)");
                            continue;
                        }

                        if busy
                            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                            .is_err()
                        {
                            debug!(agent = %name, "Periodic loop: skipping tick (busy)");
                            continue;
                        }

                        // SECURITY: Acquire global LLM concurrency permit
                        let permit = match semaphore.clone().acquire_owned().await {
                            Ok(p) => p,
                            Err(_) => {
                                busy.store(false, Ordering::SeqCst);
                                break; // Semaphore closed
                            }
                        };

                        let prompt = format!(
                            "[SCHEDULED TICK] You are running on a periodic schedule ({cron_owned}). \
                             Perform your routine duties. Agent: {name}"
                        );
                        debug!(agent = %name, "Periodic loop: sending scheduled prompt");
                        let busy_clone = busy.clone();
                        let watcher_name = name.clone();
                        let streak_clone = rate_limit_streak.clone();
                        let jh = (send_message)(agent_id, prompt);
                        let abort_jh_on_drop = AbortTaskOnDrop(jh.abort_handle());
                        // Spawn a watcher with RAII guard — busy flag clears even on panic.
                        // Track the handle so stop_agent can abort it and release the permit.
                        let watcher_jh = tokio::spawn(async move {
                            let _abort_jh_on_drop = abort_jh_on_drop;
                            let _guard = BusyGuard { flag: busy_clone };
                            let _permit = permit; // drop permit when watcher exits
                            match jh.await {
                                Ok(TickOutcome::RateLimited) => {
                                    let n = streak_clone
                                        .fetch_add(1, Ordering::SeqCst)
                                        .saturating_add(1);
                                    warn!(
                                        agent = %watcher_name,
                                        id = %agent_id,
                                        consecutive_rate_limits = n,
                                        "Periodic loop: tick failed on provider rate-limit",
                                    );
                                }
                                Ok(TickOutcome::Ok) => {
                                    streak_clone.store(0, Ordering::SeqCst);
                                }
                                Err(e) => {
                                    warn!(
                                        agent = %watcher_name,
                                        id = %agent_id,
                                        error = %e,
                                        "Periodic loop: agent tick task panicked or was aborted",
                                    );
                                }
                            }
                        });
                        track_watcher(&watcher_handles_loop, &stopped_loop, watcher_jh);
                    }

                    // Self-cleanup on any break path (cap, shutdown, semaphore
                    // closed). See the continuous loop for the ownership
                    // rationale.
                    stop_task_if_owned(&tasks_for_cleanup, agent_id, &stopped_cleanup);
                });

                self.install_task(
                    agent_id,
                    AgentTaskEntry {
                        outer: handle,
                        watchers: watcher_handles,
                        stopped,
                    },
                );
                let _ = installed_tx.send(());
            }
            ScheduleMode::Proactive { .. } => {
                // Proactive agents rely on triggers, not a dedicated loop.
                // Triggers are registered by the kernel during spawn_agent / start_background_agents.
                debug!(agent = %agent_name, "Proactive agent — triggers handle activation");
            }
        }
    }

    /// Stop the background loop for an agent, if one is running.
    ///
    /// Aborts both the outer scheduling loop and any in-flight inner watcher
    /// tasks so that LLM semaphore permits are released immediately.
    pub fn stop_agent(&self, agent_id: AgentId) {
        self.pause_flags.remove(&agent_id);
        if let Some((_, entry)) = self.tasks.remove(&agent_id) {
            stop_task_entry(agent_id, entry);
            info!(id = %agent_id, "Background loop stopped");
        }
    }

    /// Number of actively running background loops.
    pub fn active_count(&self) -> usize {
        self.tasks.len()
    }
}

/// Parse a proactive condition string into a `TriggerPattern`.
///
/// Supported formats:
/// - `"event:agent_spawned"` → `TriggerPattern::AgentSpawned { name_pattern: "*" }`
/// - `"event:agent_terminated"` → `TriggerPattern::AgentTerminated`
/// - `"event:lifecycle"` → `TriggerPattern::Lifecycle`
/// - `"event:system"` → `TriggerPattern::System`
/// - `"memory:some_key"` → `TriggerPattern::MemoryKeyPattern { key_pattern: "some_key" }`
/// - `"all"` → `TriggerPattern::All`
pub fn parse_condition(condition: &str) -> Option<TriggerPattern> {
    let condition = condition.trim();

    if condition.eq_ignore_ascii_case("all") {
        return Some(TriggerPattern::All);
    }

    if let Some(event_kind) = condition.strip_prefix("event:") {
        let kind = event_kind.trim().to_lowercase();
        return match kind.as_str() {
            "agent_spawned" => Some(TriggerPattern::AgentSpawned {
                name_pattern: "*".to_string(),
            }),
            "agent_terminated" => Some(TriggerPattern::AgentTerminated),
            "lifecycle" => Some(TriggerPattern::Lifecycle),
            "system" => Some(TriggerPattern::System),
            "memory_update" => Some(TriggerPattern::MemoryUpdate),
            other => {
                warn!(condition = %condition, "Unknown event condition: {other}");
                None
            }
        };
    }

    if let Some(key) = condition.strip_prefix("memory:") {
        return Some(TriggerPattern::MemoryKeyPattern {
            key_pattern: key.trim().to_string(),
        });
    }

    warn!(condition = %condition, "Unrecognized proactive condition format");
    None
}

/// Smallest tick interval a continuous or periodic background loop will use.
///
/// A 0s interval turns the scheduling loop into a spin: ticks fire back to back (burning provider quota) and the paused/busy `continue` paths re-enter an already-elapsed sleep and pin a core.
const MIN_BACKGROUND_INTERVAL_SECS: u64 = 1;

/// Interval used when a cron expression cannot be parsed or overflows.
const DEFAULT_CRON_INTERVAL_SECS: u64 = 300;

/// Longest single sleep of a calendar periodic loop before it re-reads the wall clock (#8532).
const CALENDAR_RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// How a `ScheduleMode::Periodic` loop decides when to fire next (#8532).
#[derive(Debug, Clone, PartialEq, Eq)]
enum PeriodicCadence {
    /// A fixed number of seconds between ticks: the `"every <N><unit>"` form, and any expression that is neither that nor a calendar cron (which keeps the historical [`parse_cron_to_secs`] fallback).
    Interval(u64),
    /// A 5- or 6-field cron expression whose fire times come from the same calendar engine `CronJob` uses, evaluated in UTC.
    Calendar(String),
}

/// Classify a periodic schedule expression.
///
/// A 5/6-field expression used to be collapsed by [`parse_cron_to_secs`] into one fixed interval, which threw away every hour, day-of-month, month and day-of-week constraint — `"0 9 * * *"` ("daily at 09:00") ran every hour.
/// It is now handed to [`crate::cron::compute_next_run_after_opt`] instead, so it fires exactly when the expression says.
///
/// Returns `None` for a 5/6-field expression that engine cannot schedule (unparseable, or a date that never occurs such as February 30), so the caller refuses to start the loop instead of approximating an interval the operator never asked for.
fn periodic_cadence(cron: &str, now: chrono::DateTime<chrono::Utc>) -> Option<PeriodicCadence> {
    let trimmed = cron.trim();
    if trimmed.to_lowercase().starts_with("every ") {
        return Some(PeriodicCadence::Interval(parse_cron_to_secs(trimmed)));
    }
    let field_count = trimmed.split_whitespace().count();
    if field_count == 5 || field_count == 6 {
        return next_calendar_fire(trimmed, now, None)
            .map(|_| PeriodicCadence::Calendar(trimmed.to_string()));
    }
    Some(PeriodicCadence::Interval(parse_cron_to_secs(trimmed)))
}

/// Next calendar fire of `expr` strictly after both `now` and the previous fire, in UTC.
fn next_calendar_fire(
    expr: &str,
    now: chrono::DateTime<chrono::Utc>,
    last_fire: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let after = last_fire.map_or(now, |t| t.max(now));
    crate::cron::compute_next_run_after_opt(
        &librefang_types::scheduler::CronSchedule::Cron {
            expr: expr.to_string(),
            tz: None,
        },
        after,
    )
}

/// Parse a cron or interval expression into a polling interval in seconds.
///
/// The periodic background loop only uses this for the `"every <N><unit>"` form and for expressions that are not cron at all; a 5/6-field calendar expression is scheduled through [`periodic_cadence`] instead, because a single interval cannot express it.
///
/// Supported formats:
/// - `"every 30s"` → 30
/// - `"every 5m"` → 300
/// - `"every 1h"` → 3600
/// - `"every 2d"` → 172800
/// - Standard 5-field cron (e.g. `"*/15 * * * *"`) → interval derived from
///   the minute field: `*/N` → N*60, otherwise 60s for per-minute schedules.
///   Hour/day constraints are handled by the cron scheduler, not this function.
///
/// Falls back to 300 seconds (5 minutes) for unparseable expressions and for intervals that overflow `u64` seconds.
/// The result is never below [`MIN_BACKGROUND_INTERVAL_SECS`], so `"every 0s"` or `"*/0 * * * *"` yield 1.
pub fn parse_cron_to_secs(cron: &str) -> u64 {
    parse_cron_to_secs_raw(cron).max(MIN_BACKGROUND_INTERVAL_SECS)
}

/// Unfloored parse behind [`parse_cron_to_secs`].
///
/// Unit multiplications are checked so an absurd `N` falls back to the default instead of panicking in debug builds or wrapping to a tiny interval in release builds.
fn parse_cron_to_secs_raw(cron: &str) -> u64 {
    let cron_lower = cron.trim().to_lowercase();
    let scaled = |n: u64, unit_secs: u64| -> u64 {
        n.checked_mul(unit_secs).unwrap_or_else(|| {
            warn!(cron = %cron, "Cron interval overflows u64 seconds, defaulting to 300s");
            DEFAULT_CRON_INTERVAL_SECS
        })
    };

    // Try "every <N><unit>" format
    if let Some(rest) = cron_lower.strip_prefix("every ") {
        let rest = rest.trim();
        if let Some(num_str) = rest.strip_suffix('s') {
            if let Ok(n) = num_str.trim().parse::<u64>() {
                return n;
            }
        }
        if let Some(num_str) = rest.strip_suffix('m') {
            if let Ok(n) = num_str.trim().parse::<u64>() {
                return scaled(n, 60);
            }
        }
        if let Some(num_str) = rest.strip_suffix('h') {
            if let Ok(n) = num_str.trim().parse::<u64>() {
                return scaled(n, 3600);
            }
        }
        if let Some(num_str) = rest.strip_suffix('d') {
            if let Ok(n) = num_str.trim().parse::<u64>() {
                return scaled(n, 86400);
            }
        }
    }

    // Try standard 5-field cron: min hour dom month dow
    let parts: Vec<&str> = cron.split_whitespace().collect();
    if parts.len() == 5 {
        let min_field = parts[0];
        let hour_field = parts[1];

        // */N minute interval (e.g. */15 → 900s)
        if let Some(n_str) = min_field.strip_prefix("*/") {
            if let Ok(n) = n_str.parse::<u64>() {
                return scaled(n, 60);
            }
        }
        // Specific minute(s) with hour constraint → run once per hour window
        if min_field != "*" && hour_field != "*" {
            return 3600;
        }
        // Every minute
        if min_field == "*" {
            return 60;
        }
        // Specific minute, every hour
        return 3600;
    }

    warn!(cron = %cron, "Unparseable cron expression, defaulting to 300s");
    DEFAULT_CRON_INTERVAL_SECS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_cron_seconds() {
        assert_eq!(parse_cron_to_secs("every 30s"), 30);
        assert_eq!(parse_cron_to_secs("every 1s"), 1);
    }

    #[test]
    fn test_parse_cron_minutes() {
        assert_eq!(parse_cron_to_secs("every 5m"), 300);
        assert_eq!(parse_cron_to_secs("every 1m"), 60);
    }

    #[test]
    fn test_parse_cron_hours() {
        assert_eq!(parse_cron_to_secs("every 1h"), 3600);
        assert_eq!(parse_cron_to_secs("every 2h"), 7200);
    }

    #[test]
    fn test_parse_cron_days() {
        assert_eq!(parse_cron_to_secs("every 1d"), 86400);
    }

    #[test]
    fn test_parse_standard_cron() {
        assert_eq!(parse_cron_to_secs("*/5 * * * *"), 300);
        assert_eq!(parse_cron_to_secs("*/15 * * * *"), 900);
        assert_eq!(parse_cron_to_secs("*/15 21-23,0-5 * * 1-5"), 900);
        assert_eq!(parse_cron_to_secs("0 9 * * *"), 3600);
        assert_eq!(parse_cron_to_secs("* * * * *"), 60);
        assert_eq!(parse_cron_to_secs("30 * * * *"), 3600);
    }

    #[test]
    fn test_parse_cron_fallback() {
        assert_eq!(parse_cron_to_secs("gibberish"), 300);
    }

    #[test]
    fn test_parse_condition_events() {
        assert!(matches!(
            parse_condition("event:agent_spawned"),
            Some(TriggerPattern::AgentSpawned { .. })
        ));
        assert!(matches!(
            parse_condition("event:agent_terminated"),
            Some(TriggerPattern::AgentTerminated)
        ));
        assert!(matches!(
            parse_condition("event:lifecycle"),
            Some(TriggerPattern::Lifecycle)
        ));
        assert!(matches!(
            parse_condition("event:system"),
            Some(TriggerPattern::System)
        ));
        assert!(matches!(
            parse_condition("event:memory_update"),
            Some(TriggerPattern::MemoryUpdate)
        ));
    }

    #[test]
    fn test_parse_condition_memory() {
        match parse_condition("memory:agent.*.status") {
            Some(TriggerPattern::MemoryKeyPattern { key_pattern }) => {
                assert_eq!(key_pattern, "agent.*.status");
            }
            other => panic!(
                "Expected MemoryKeyPattern from parse_condition, got {:?}",
                other
            ),
        }
    }

    #[test]
    fn test_parse_condition_all() {
        assert!(matches!(parse_condition("all"), Some(TriggerPattern::All)));
    }

    #[test]
    fn test_parse_condition_unknown() {
        assert!(parse_condition("event:unknown_thing").is_none());
        assert!(parse_condition("badprefix:foo").is_none());
    }

    #[tokio::test]
    async fn test_continuous_shutdown() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let executor = BackgroundExecutor::new(shutdown_rx);
        let agent_id = AgentId::new();

        let tick_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tick_clone = tick_count.clone();

        let schedule = ScheduleMode::Continuous {
            check_interval_secs: 1, // 1 second for fast test
            peer_id: None,
        };

        executor.start_agent(agent_id, "test-agent", &schedule, move |_id, _msg| {
            let tc = tick_clone.clone();
            tokio::spawn(async move {
                tc.fetch_add(1, Ordering::SeqCst);
                TickOutcome::Ok
            })
        });

        assert_eq!(executor.active_count(), 1);

        // Wait for at least 1 tick
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert!(tick_count.load(Ordering::SeqCst) >= 1);

        // Shutdown
        let _ = shutdown_tx.send(true);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // The loop should have exited (handle finished)
        // Active count still shows the entry until stop_agent is called
        executor.stop_agent(agent_id);
        assert_eq!(executor.active_count(), 0);
    }

    #[test]
    fn parse_cron_zero_and_overflow_are_bounded() {
        assert_eq!(parse_cron_to_secs("every 0s"), 1);
        assert_eq!(parse_cron_to_secs("every 0m"), 1);
        assert_eq!(parse_cron_to_secs("*/0 * * * *"), 1);
        assert_eq!(parse_cron_to_secs(&format!("every {}d", u64::MAX)), 300);
        assert_eq!(parse_cron_to_secs(&format!("every {}m", u64::MAX)), 300);
        assert_eq!(parse_cron_to_secs(&format!("*/{} * * * *", u64::MAX)), 300);
    }

    /// Runs a loop with the given schedule for 1.5s and returns how many ticks fired.
    async fn ticks_in_1500ms(schedule: ScheduleMode) -> u64 {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let executor = BackgroundExecutor::new(shutdown_rx);
        let agent_id = AgentId::new();
        let tick_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tick_clone = tick_count.clone();
        executor.start_agent(agent_id, "zero-interval", &schedule, move |_id, _msg| {
            let tc = tick_clone.clone();
            tokio::spawn(async move {
                tc.fetch_add(1, Ordering::SeqCst);
                TickOutcome::Ok
            })
        });
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        executor.stop_agent(agent_id);
        tick_count.load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn continuous_zero_interval_does_not_spin() {
        let ticks = ticks_in_1500ms(ScheduleMode::Continuous {
            check_interval_secs: 0,
            peer_id: None,
        })
        .await;
        assert!(ticks <= 3, "zero interval fired {ticks} ticks in 1.5s");
    }

    #[tokio::test]
    async fn periodic_zero_interval_does_not_spin() {
        let ticks = ticks_in_1500ms(ScheduleMode::Periodic {
            cron: "every 0s".into(),
            peer_id: None,
        })
        .await;
        assert!(ticks <= 3, "zero interval fired {ticks} ticks in 1.5s");
    }

    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> chrono::DateTime<chrono::Utc> {
        use chrono::TimeZone;
        chrono::Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    /// #8532: a calendar expression must be scheduled as a calendar, not collapsed into one interval.
    #[test]
    fn periodic_cadence_keeps_calendar_semantics() {
        let now = utc(2026, 10, 12, 10, 0);
        assert_eq!(
            periodic_cadence("0 9 * * *", now),
            Some(PeriodicCadence::Calendar("0 9 * * *".into()))
        );
        assert_eq!(
            periodic_cadence("  30 8 * * 1 ", now),
            Some(PeriodicCadence::Calendar("30 8 * * 1".into()))
        );
        assert_eq!(
            periodic_cadence("*/15 * * * *", now),
            Some(PeriodicCadence::Calendar("*/15 * * * *".into()))
        );
        assert_eq!(
            periodic_cadence("*/5 * * * * *", now),
            Some(PeriodicCadence::Calendar("*/5 * * * * *".into()))
        );
        // The interval form and non-cron input keep their historical meaning.
        assert_eq!(
            periodic_cadence("every 5m", now),
            Some(PeriodicCadence::Interval(300))
        );
        assert_eq!(
            periodic_cadence("Every 2h", now),
            Some(PeriodicCadence::Interval(7200))
        );
        assert_eq!(
            periodic_cadence("gibberish", now),
            Some(PeriodicCadence::Interval(300))
        );
        // A calendar expression the engine cannot schedule is refused rather than approximated.
        assert_eq!(periodic_cadence("0 0 30 2 *", now), None);
        assert_eq!(periodic_cadence("61 * * * *", now), None);
    }

    /// #8532: `"0 9 * * *"` fires once a day at 09:00 UTC; the old interval mapping fired it every hour.
    #[test]
    fn daily_calendar_schedule_fires_once_per_day_at_nine() {
        let mut at = utc(2026, 10, 12, 10, 0);
        let mut last = None;
        let mut fires = Vec::new();
        for _ in 0..3 {
            let next = next_calendar_fire("0 9 * * *", at, last).expect("schedulable");
            fires.push(next);
            last = Some(next);
            at = next;
        }
        assert_eq!(
            fires,
            vec![
                utc(2026, 10, 13, 9, 0),
                utc(2026, 10, 14, 9, 0),
                utc(2026, 10, 15, 9, 0)
            ]
        );
    }

    /// #8532: day-of-week is honoured — `"30 8 * * 1"` is Mondays at 08:30, a week apart.
    #[test]
    fn weekly_calendar_schedule_honours_day_of_week() {
        // 2026-10-12 is a Monday; 10:00 is past this week's 08:30.
        let first = next_calendar_fire("30 8 * * 1", utc(2026, 10, 12, 10, 0), None).unwrap();
        assert_eq!(first, utc(2026, 10, 19, 8, 30));
        let second = next_calendar_fire("30 8 * * 1", first, Some(first)).unwrap();
        assert_eq!(second, utc(2026, 10, 26, 8, 30));
    }

    /// Once a fire has ticked, the next target is strictly after it even when the wall clock reads a hair earlier (a step back, or a timer ahead of the wall clock).
    #[test]
    fn early_wakeup_does_not_refire_the_same_calendar_slot() {
        let target = utc(2026, 10, 13, 9, 0);
        let early = target - chrono::Duration::milliseconds(5);
        let next = next_calendar_fire("0 9 * * *", early, Some(target)).unwrap();
        assert_eq!(next, utc(2026, 10, 14, 9, 0));
    }

    /// #8532: the loop actually ticks on calendar fire times.
    /// A 6-field every-second expression is due within about two seconds (the engine skips the current second); the old mapping fell back to a 300s interval with up to 300s of jitter and almost never ticked in this window.
    #[tokio::test]
    async fn periodic_calendar_loop_ticks_on_calendar_fires() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let executor = BackgroundExecutor::new(shutdown_rx);
        let agent_id = AgentId::new();
        let tick_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tick_clone = tick_count.clone();

        let schedule = ScheduleMode::Periodic {
            cron: "* * * * * *".to_string(),
            peer_id: None,
        };
        executor.start_agent(agent_id, "calendar-agent", &schedule, move |_id, _msg| {
            let tc = tick_clone.clone();
            tokio::spawn(async move {
                tc.fetch_add(1, Ordering::SeqCst);
                TickOutcome::Ok
            })
        });
        assert_eq!(executor.active_count(), 1);

        tokio::time::sleep(std::time::Duration::from_millis(3_500)).await;
        let ticks = tick_count.load(Ordering::SeqCst);
        assert!(
            (1..=4).contains(&ticks),
            "an every-second calendar schedule must tick within a few seconds, got {ticks}"
        );
        executor.stop_agent(agent_id);
    }

    /// #8532: a calendar expression that never fires must not start a loop that would tick on a guessed interval.
    #[tokio::test]
    async fn periodic_loop_is_not_started_for_an_unschedulable_calendar() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let executor = BackgroundExecutor::new(shutdown_rx);
        let schedule = ScheduleMode::Periodic {
            cron: "0 0 30 2 *".to_string(),
            peer_id: None,
        };
        executor.start_agent(AgentId::new(), "feb-30", &schedule, |_id, _msg| {
            tokio::spawn(async { TickOutcome::Ok })
        });
        assert_eq!(executor.active_count(), 0);
    }

    #[tokio::test]
    async fn test_skip_if_busy() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let executor = BackgroundExecutor::new(shutdown_rx);
        let agent_id = AgentId::new();

        let tick_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tick_clone = tick_count.clone();

        let schedule = ScheduleMode::Continuous {
            check_interval_secs: 1,
            peer_id: None,
        };

        // Each tick takes 3 seconds — should cause subsequent ticks to be skipped
        executor.start_agent(agent_id, "slow-agent", &schedule, move |_id, _msg| {
            let tc = tick_clone.clone();
            tokio::spawn(async move {
                tc.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                TickOutcome::Ok
            })
        });

        // Wait 2.5 seconds: 1 tick should fire at t=1s, second at t=2s should be skipped (busy)
        tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
        let ticks = tick_count.load(Ordering::SeqCst);
        // Should be exactly 1 because the first tick is still "busy" when the second arrives
        assert_eq!(ticks, 1, "Expected 1 tick (skip-if-busy), got {ticks}");

        executor.stop_agent(agent_id);
    }

    #[test]
    fn test_executor_active_count() {
        let (_tx, rx) = watch::channel(false);
        let executor = BackgroundExecutor::new(rx);
        assert_eq!(executor.active_count(), 0);

        // Reactive mode → no background task
        let id = AgentId::new();
        executor.start_agent(id, "reactive", &ScheduleMode::Reactive, |_id, _msg| {
            tokio::spawn(async { TickOutcome::Ok })
        });
        assert_eq!(executor.active_count(), 0);

        // Proactive mode → no dedicated task
        let id2 = AgentId::new();
        executor.start_agent(
            id2,
            "proactive",
            &ScheduleMode::Proactive {
                conditions: vec!["event:agent_spawned".to_string()],
            },
            |_id, _msg| tokio::spawn(async { TickOutcome::Ok }),
        );
        assert_eq!(executor.active_count(), 0);
    }

    #[tokio::test]
    async fn stop_agent_recovers_poisoned_watcher_lock_and_releases_permit() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let executor = BackgroundExecutor::with_concurrency(shutdown_rx, 1);
        let agent_id = AgentId::new();
        let watchers = Arc::new(std::sync::Mutex::new(Vec::new()));

        let semaphore = executor.llm_semaphore.clone();
        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel();
        let watcher = tokio::spawn(async move {
            let _permit = semaphore.acquire_owned().await.unwrap();
            let _ = acquired_tx.send(());
            std::future::pending::<()>().await;
        });
        acquired_rx.await.unwrap();
        assert_eq!(executor.llm_semaphore.available_permits(), 0);

        watchers.lock().unwrap().push(watcher);
        let poisoned_watchers = watchers.clone();
        let _ = std::panic::catch_unwind(move || {
            let _guard = poisoned_watchers.lock().unwrap();
            panic!("poison watcher lock");
        });
        assert!(watchers.is_poisoned());

        executor.tasks.insert(
            agent_id,
            AgentTaskEntry {
                outer: tokio::spawn(std::future::pending()),
                watchers: watchers.clone(),
                stopped: Arc::new(AtomicBool::new(false)),
            },
        );

        executor.stop_agent(agent_id);
        tokio::task::yield_now().await;

        assert!(!watchers.is_poisoned());
        assert_eq!(executor.llm_semaphore.available_permits(), 1);
    }

    #[tokio::test]
    async fn late_watcher_registration_is_aborted_after_stop() {
        let watchers = std::sync::Mutex::new(Vec::new());
        let stopped = AtomicBool::new(true);
        let watcher = tokio::spawn(std::future::pending::<()>());
        let abort_handle = watcher.abort_handle();

        track_watcher(&watchers, &stopped, watcher);
        tokio::task::yield_now().await;

        assert!(lock_watchers_recover(&watchers).is_empty());
        assert!(abort_handle.is_finished());
    }

    #[tokio::test]
    async fn aborting_watcher_also_aborts_tick_task() {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let tick = tokio::spawn(async move {
            let _ = started_tx.send(());
            std::future::pending::<TickOutcome>().await
        });
        let tick_abort_handle = tick.abort_handle();
        let abort_tick_on_drop = AbortTaskOnDrop(tick_abort_handle.clone());
        let watcher = tokio::spawn(async move {
            let _abort_tick_on_drop = abort_tick_on_drop;
            let _ = tick.await;
        });

        started_rx.await.unwrap();
        watcher.abort();
        let _ = watcher.await;
        tokio::task::yield_now().await;

        assert!(tick_abort_handle.is_finished());
    }

    #[test]
    fn test_classify_tick_error_detects_rate_limit_defer_marker() {
        // The runtime appends RATE_LIMIT_DEFER_MARKER only after the in-loop
        // retry budget is exhausted on a rate-limit / overload error. Its
        // presence (even wrapped in the LibreFangError Display prefix) must
        // classify as RateLimited; everything else is Ok.
        let exhausted = "LLM driver error: Rate limited after 3 retries \
                         [rate_limit_defer_ms]=300000";
        assert_eq!(classify_tick_error(exhausted), TickOutcome::RateLimited);

        let overloaded = "LLM driver error: Model overloaded after 3 retries \
                          [rate_limit_defer_ms]=60000";
        assert_eq!(classify_tick_error(overloaded), TickOutcome::RateLimited);

        // A plain rate-limit string WITHOUT the marker (e.g. an in-flight
        // retry log, or a one-off transient) must NOT trip the breaker —
        // only the exhaustion marker counts.
        assert_eq!(
            classify_tick_error("Rate limited, retrying after delay"),
            TickOutcome::Ok
        );
        assert_eq!(
            classify_tick_error("Tool execution failed: file_read — not found"),
            TickOutcome::Ok
        );
        assert_eq!(classify_tick_error(""), TickOutcome::Ok);
    }

    /// Regression for issue #5168: a hand agent whose every tick fails on a
    /// provider rate-limit (e.g. an Ollama Cloud *weekly* quota) must NOT
    /// re-fire forever. The continuous loop must stop after a bounded number
    /// of consecutive rate-limited ticks instead of burning quota until the
    /// (possibly week-long) window resets.
    #[tokio::test]
    async fn test_continuous_loop_stops_after_max_consecutive_rate_limits() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let executor = BackgroundExecutor::new(shutdown_rx);
        let agent_id = AgentId::new();

        let tick_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tick_clone = tick_count.clone();

        let schedule = ScheduleMode::Continuous {
            // Sub-second interval: without the fix this would fire dozens of
            // times in the test window; with the fix it caps out quickly.
            check_interval_secs: 1,
            peer_id: None,
        };

        // Every tick reports RateLimited, exactly as the real closure does
        // once `send_message_with_sender_context` returns the deferred
        // rate-limit error.
        executor.start_agent(agent_id, "rl-hand", &schedule, move |_id, _msg| {
            let tc = tick_clone.clone();
            tokio::spawn(async move {
                tc.fetch_add(1, Ordering::SeqCst);
                TickOutcome::RateLimited
            })
        });

        // Give the loop generous wall-clock time to either self-terminate
        // (fixed) or keep hammering (the pre-fix infinite loop). With a 1s
        // interval, an unbounded loop would tick ~9 times in 10s; the bound
        // is DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS, so a few extra ticks for
        // the jitter + in-flight watcher are expected but it must plateau.
        tokio::time::sleep(std::time::Duration::from_millis(10_000)).await;
        let ticks_a = tick_count.load(Ordering::SeqCst);

        // It must NOT be unbounded. The breaker trips at
        // DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS; allow a small slop for the
        // initial jitter tick and the one in-flight tick whose outcome lands
        // after the loop already read the (sub-threshold) streak.
        let ceiling = u64::from(DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS) + 2;
        assert!(
            ticks_a >= 1 && ticks_a <= ceiling,
            "rate-limited continuous loop must terminate bounded: got {ticks_a} \
             ticks, expected 1..={ceiling}"
        );

        // The loop has terminated: no further ticks fire even after waiting
        // several more intervals. This is the "does not re-enter forever"
        // assertion — the pre-fix loop would keep climbing here.
        tokio::time::sleep(std::time::Duration::from_millis(4_000)).await;
        let ticks_b = tick_count.load(Ordering::SeqCst);
        assert_eq!(
            ticks_a, ticks_b,
            "loop must stay terminated (no new ticks after the breaker tripped): \
             before={ticks_a} after={ticks_b}"
        );

        executor.stop_agent(agent_id);
    }

    /// A single non-rate-limited tick must reset the consecutive-rate-limit
    /// streak so a transient blip cannot permanently park a healthy agent —
    /// and so the breaker only fires on a *sustained* limit, not a flap.
    #[tokio::test]
    async fn test_intermittent_rate_limit_does_not_trip_breaker() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let executor = BackgroundExecutor::new(shutdown_rx);
        let agent_id = AgentId::new();

        let tick_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tick_clone = tick_count.clone();

        let schedule = ScheduleMode::Continuous {
            check_interval_secs: 1,
            peer_id: None,
        };

        // Alternate RateLimited / Ok forever: the streak never reaches
        // DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS, so the loop must keep running.
        executor.start_agent(agent_id, "flaky-hand", &schedule, move |_id, _msg| {
            let tc = tick_clone.clone();
            tokio::spawn(async move {
                let n = tc.fetch_add(1, Ordering::SeqCst);
                if n.is_multiple_of(2) {
                    TickOutcome::RateLimited
                } else {
                    TickOutcome::Ok
                }
            })
        });

        tokio::time::sleep(std::time::Duration::from_millis(8_000)).await;
        let ticks = tick_count.load(Ordering::SeqCst);
        // With a 1s interval over ~8s the loop should still be alive and have
        // ticked several times — well past DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS
        // — proving the Ok ticks reset the streak and the breaker did NOT fire.
        assert!(
            ticks > u64::from(DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS),
            "intermittent rate-limit must not trip the breaker: only {ticks} ticks \
             (expected > {})",
            DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS
        );

        executor.stop_agent(agent_id);
    }

    /// Regression for issue #5174 review (P1): once the rate-limit
    /// circuit breaker trips and the continuous loop self-terminates,
    /// the agent's entry MUST be removed from the `tasks` map.
    /// Otherwise `active_count()` reports a phantom live loop and a
    /// subsequent `start_agent` for the same id silently overwrites the
    /// zombie (DashMap insert is replace-semantic), losing the new
    /// outer handle.
    #[tokio::test]
    async fn tasks_map_cleared_after_rate_limit_cap_break() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        // Aggressive cap = 2 so the breaker trips inside the test window
        // without requiring DEFAULT_MAX_CONSECUTIVE_RATE_LIMITS worth of
        // wall-clock seconds.
        let executor = BackgroundExecutor::with_config(shutdown_rx, 0, 2);
        let agent_id = AgentId::new();

        let schedule = ScheduleMode::Continuous {
            check_interval_secs: 1,
            peer_id: None,
        };

        executor.start_agent(agent_id, "rl-cleanup", &schedule, |_id, _msg| {
            tokio::spawn(async move { TickOutcome::RateLimited })
        });

        // Sanity: the loop is registered before the breaker trips.
        assert_eq!(executor.active_count(), 1, "loop must register on start");

        // Generous slack for jitter + the in-flight watcher whose outcome
        // lands after the breaker reads the streak.
        tokio::time::sleep(std::time::Duration::from_millis(8_000)).await;

        // The outer task self-terminates and removes its own entry.
        assert_eq!(
            executor.active_count(),
            0,
            "tasks map must be cleaned up after the cap break"
        );

        // And a fresh start_agent on the same id is not racing a zombie.
        executor.start_agent(agent_id, "rl-cleanup-2", &schedule, |_id, _msg| {
            tokio::spawn(async move { TickOutcome::Ok })
        });
        assert_eq!(
            executor.active_count(),
            1,
            "re-starting after self-cleanup must install a fresh entry"
        );
        executor.stop_agent(agent_id);
    }

    #[tokio::test]
    async fn stale_task_cleanup_does_not_remove_replacement() {
        let tasks = DashMap::new();
        let agent_id = AgentId::new();
        let stale_stopped = Arc::new(AtomicBool::new(false));
        let current_stopped = Arc::new(AtomicBool::new(false));
        let current_outer = tokio::spawn(std::future::pending());
        let current_outer_abort = current_outer.abort_handle();
        let current_watcher = tokio::spawn(std::future::pending());
        let current_watcher_abort = current_watcher.abort_handle();
        let current = AgentTaskEntry {
            outer: current_outer,
            watchers: Arc::new(std::sync::Mutex::new(vec![current_watcher])),
            stopped: current_stopped.clone(),
        };
        tasks.insert(agent_id, current);

        assert!(
            !stop_task_if_owned(&tasks, agent_id, &stale_stopped),
            "an exiting stale loop must not remove the replacement entry"
        );
        assert_eq!(tasks.len(), 1);
        assert!(!current_stopped.load(Ordering::Acquire));

        assert!(
            stop_task_if_owned(&tasks, agent_id, &current_stopped),
            "the owning loop must still be able to stop itself"
        );
        tokio::task::yield_now().await;
        assert!(tasks.is_empty());
        assert!(current_stopped.load(Ordering::Acquire));
        assert!(current_outer_abort.is_finished());
        assert!(current_watcher_abort.is_finished());
    }

    #[tokio::test]
    async fn restarting_agent_aborts_old_loop_and_keeps_new_loop_tracked() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let executor = BackgroundExecutor::new(shutdown_rx);
        let agent_id = AgentId::new();
        let schedule = ScheduleMode::Continuous {
            check_interval_secs: 1,
            peer_id: None,
        };
        let old_ticks = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let old_ticks_for_send = old_ticks.clone();
        executor.start_agent(agent_id, "old-loop", &schedule, move |_id, _msg| {
            let ticks = old_ticks_for_send.clone();
            tokio::spawn(async move {
                ticks.fetch_add(1, Ordering::SeqCst);
                TickOutcome::Ok
            })
        });

        let new_ticks = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let new_ticks_for_send = new_ticks.clone();
        executor.start_agent(agent_id, "new-loop", &schedule, move |_id, _msg| {
            let ticks = new_ticks_for_send.clone();
            tokio::spawn(async move {
                ticks.fetch_add(1, Ordering::SeqCst);
                TickOutcome::Ok
            })
        });

        tokio::time::sleep(std::time::Duration::from_millis(2_200)).await;
        assert_eq!(
            old_ticks.load(Ordering::SeqCst),
            0,
            "the replaced loop must be aborted before it can fire"
        );
        assert!(
            new_ticks.load(Ordering::SeqCst) >= 1,
            "the replacement loop must remain active"
        );
        assert_eq!(
            executor.active_count(),
            1,
            "the replacement must retain ownership of the tracked entry"
        );

        executor.stop_agent(agent_id);
        tokio::task::yield_now().await;
        let stopped_at = new_ticks.load(Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
        assert_eq!(new_ticks.load(Ordering::SeqCst), stopped_at);
        assert_eq!(executor.active_count(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loop_that_exits_immediately_cleans_up_after_registration() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        drop(shutdown_tx);
        let executor = BackgroundExecutor::new(shutdown_rx);
        let agent_id = AgentId::new();

        executor.start_agent(
            agent_id,
            "closed-shutdown",
            &ScheduleMode::Continuous {
                check_interval_secs: 1,
                peer_id: None,
            },
            |_id, _message| tokio::spawn(async { TickOutcome::Ok }),
        );

        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while executor.active_count() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("an immediately exiting loop must remove its installed entry");
    }

    /// The cap MUST be configurable. With
    /// `max_consecutive_rate_limits = 2` the loop must terminate after
    /// roughly two rate-limited ticks — well below the compiled-in
    /// default of 5 — proving the knob actually reaches the loop
    /// (issue #5174 review).
    #[tokio::test]
    async fn configured_cap_overrides_compiled_default() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let executor = BackgroundExecutor::with_config(shutdown_rx, 0, 2);
        let agent_id = AgentId::new();

        let tick_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tick_clone = tick_count.clone();

        let schedule = ScheduleMode::Continuous {
            check_interval_secs: 1,
            peer_id: None,
        };

        executor.start_agent(agent_id, "rl-configured", &schedule, move |_id, _msg| {
            let tc = tick_clone.clone();
            tokio::spawn(async move {
                tc.fetch_add(1, Ordering::SeqCst);
                TickOutcome::RateLimited
            })
        });

        // Let the loop run long enough that a cap of DEFAULT (5) would
        // produce noticeably more ticks than a cap of 2.
        tokio::time::sleep(std::time::Duration::from_millis(8_000)).await;
        let ticks = tick_count.load(Ordering::SeqCst);

        // With cap = 2 we expect the loop to plateau around 2 ticks
        // plus the jitter / in-flight slack. Tighter than the default
        // ceiling — if the knob were ignored, this would climb past 5.
        let ceiling = 2u64 + 2; // cap + jitter/in-flight slack
        assert!(
            ticks >= 1 && ticks <= ceiling,
            "configured cap must terminate the loop early: got {ticks} \
             ticks, expected 1..={ceiling}"
        );

        // Self-cleanup also runs on the configured-cap path.
        assert_eq!(
            executor.active_count(),
            0,
            "configured-cap break path must also clean up tasks map"
        );
    }
}
