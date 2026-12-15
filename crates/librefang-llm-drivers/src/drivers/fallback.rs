//! Fallback driver — tries multiple LLM drivers in sequence.
//!
//! If the primary driver fails with a non-retryable error, the fallback driver
//! moves to the next driver in the chain.

use crate::drivers::fallback_chain::{exhaustion_reason_for, exhaustion_until_for};
use crate::drivers::fallback_reasoning::{realign_reasoning, ReasoningResolver};
use crate::llm_driver::{
    CompletionRequest, CompletionResponse, LlmDriver, LlmError, ProviderExhaustionDetail,
    StreamEvent,
};
use async_trait::async_trait;
use librefang_llm_driver::exhaustion::{ExhaustionReason, ProviderExhaustionStore};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tracing::{info, warn};

/// A driver that wraps multiple LLM drivers and tries each in order.
///
/// On failure (including rate-limit and overload), moves to the next driver.
/// Only returns an error when ALL drivers in the chain are exhausted.
/// Each driver is paired with the model name it should use.
///
/// Health-aware: tracks per-driver EWMA latency and consecutive errors.
/// On each request, the driver list is dynamically reordered: a healthy primary always stays first, the remaining healthy drivers follow sorted by measured latency, and unhealthy drivers come last.
///
/// Exhaustion-aware (#4807): when constructed with
/// [`Self::with_exhaustion_store`] and per-slot provider names supplied
/// via [`Self::with_models_and_providers`] (or registered later via
/// [`Self::set_provider_names`]), the driver pre-skips slots that have
/// been marked exhausted by the operator-budget gate or by a sibling
/// chain, and marks slots itself after rate-limit / quota / auth
/// failures. Slots with empty provider names are excluded from store
/// participation (back-compat for tests).
pub struct FallbackDriver {
    drivers: Vec<DriverEntry>,
    /// Shared provider-exhaustion store (#4807). When `Some`, pre-skip
    /// and post-failure-mark logic runs alongside the EWMA reordering;
    /// `None` preserves the historical un-gated behaviour.
    exhaustion_store: Option<ProviderExhaustionStore>,
    /// Catalog lookup used to re-resolve a fallback slot's reasoning policy
    /// when `req.model` is rewritten (#8616 review). `None` keeps the
    /// undeclared-policy behaviour of [`realign_reasoning`].
    reasoning_resolver: Option<ReasoningResolver>,
}

struct DriverEntry {
    driver: Arc<dyn LlmDriver>,
    model_name: String,
    /// Provider name used as the exhaustion-store key. Empty for slots
    /// that were not registered against the store (legacy constructors,
    /// tests).
    provider_name: String,
    /// The slot model's own output ceiling, if known.
    ///
    /// `max_tokens` on the request is resolved once, against the primary model, and `FallbackModel` carries no budget of its own — so a failover that only rewrites `req.model` hands the fallback a budget above its ceiling, which the provider rejects.
    /// `None` leaves the request's own value alone (no known ceiling, or legacy callers).
    max_tokens_cap: Option<u32>,
    /// Exponentially weighted moving average latency in ms.
    ewma_latency_ms: AtomicU64,
    /// Consecutive error count. Reset to 0 on success or after the
    /// [`HEALTH_RECOVERY_MS`] cooldown elapses since the last failure.
    consecutive_errors: AtomicU64,
    /// Wall-clock ms since UNIX epoch of the most recent failure. `0`
    /// means "never failed". Used by [`FallbackDriver::maybe_recover`] to
    /// clear stale unhealthy state so a driver that recovered from a
    /// transient outage rejoins the healthy pool without needing an
    /// explicit success event.
    last_failure_at_ms: AtomicU64,
}

/// Penalty added to EWMA when a driver errors (makes it sort lower).
const ERROR_PENALTY_MS: u64 = 30_000;
/// EWMA smoothing factor (0.3 = new sample is 30% of the result).
const EWMA_ALPHA: f64 = 0.3;
/// How long a driver stays "unhealthy" with no new failures before it is
/// lazily restored to the healthy pool. Five minutes matches typical
/// provider rate-limit windows and transient-outage durations.
const HEALTH_RECOVERY_MS: u64 = 5 * 60 * 1000;

impl FallbackDriver {
    /// Create a new fallback driver from an ordered chain of (driver, model_name) pairs.
    ///
    /// The first entry is the primary; subsequent are fallbacks.
    ///
    /// # Panics
    /// Panics if `drivers` is empty — at least one driver must be provided.
    pub fn new(drivers: Vec<Arc<dyn LlmDriver>>) -> Self {
        assert!(
            !drivers.is_empty(),
            "FallbackDriver requires at least one driver"
        );
        Self {
            drivers: drivers
                .into_iter()
                .map(|d| DriverEntry {
                    driver: d,
                    model_name: String::new(),
                    provider_name: String::new(),
                    max_tokens_cap: None,
                    ewma_latency_ms: AtomicU64::new(0),
                    consecutive_errors: AtomicU64::new(0),
                    last_failure_at_ms: AtomicU64::new(0),
                })
                .collect(),
            exhaustion_store: None,
            reasoning_resolver: None,
        }
    }

    /// Create a new fallback driver with explicit model names for each driver.
    ///
    /// # Panics
    /// Panics if `drivers` is empty — at least one driver must be provided.
    pub fn with_models(drivers: Vec<(Arc<dyn LlmDriver>, String)>) -> Self {
        assert!(
            !drivers.is_empty(),
            "FallbackDriver requires at least one driver"
        );
        Self {
            drivers: drivers
                .into_iter()
                .map(|(d, m)| DriverEntry {
                    driver: d,
                    model_name: m,
                    provider_name: String::new(),
                    max_tokens_cap: None,
                    ewma_latency_ms: AtomicU64::new(0),
                    consecutive_errors: AtomicU64::new(0),
                    last_failure_at_ms: AtomicU64::new(0),
                })
                .collect(),
            exhaustion_store: None,
            reasoning_resolver: None,
        }
    }

    /// Create a new fallback driver with explicit model AND provider
    /// names for each driver. Provider names are the keys against which
    /// the exhaustion store records skip / mark events. Empty provider
    /// names are accepted (the slot then never participates in the
    /// store) for forward-compat with mixed configurations.
    ///
    /// # Panics
    /// Panics if `drivers` is empty.
    pub fn with_models_and_providers(drivers: Vec<(Arc<dyn LlmDriver>, String, String)>) -> Self {
        assert!(
            !drivers.is_empty(),
            "FallbackDriver requires at least one driver"
        );
        Self {
            drivers: drivers
                .into_iter()
                .map(|(d, model, provider)| DriverEntry {
                    driver: d,
                    model_name: model,
                    provider_name: provider,
                    max_tokens_cap: None,
                    ewma_latency_ms: AtomicU64::new(0),
                    consecutive_errors: AtomicU64::new(0),
                    last_failure_at_ms: AtomicU64::new(0),
                })
                .collect(),
            exhaustion_store: None,
            reasoning_resolver: None,
        }
    }

    /// Attach a shared [`ProviderExhaustionStore`] so this driver
    /// participates in the same budget-aware skip view as the rest of
    /// the kernel (#4807). Slots whose `provider_name` is empty
    /// continue to be invoked without store interaction — only slots
    /// registered via [`Self::with_models_and_providers`] or
    /// [`Self::set_provider_names`] are gated.
    pub fn with_exhaustion_store(mut self, store: ProviderExhaustionStore) -> Self {
        self.exhaustion_store = Some(store);
        self
    }

    /// Attach a catalog lookup so a failover re-resolves the reasoning policy
    /// (and echo policy) for the model the slot will actually call (#8616
    /// review).
    ///
    /// Without it, [`realign_reasoning`] applies the undeclared policy: the
    /// pre-#8591 rungs survive, and a rung only the primary model declared is
    /// dropped instead of being forwarded to a different provider/model.
    pub fn with_reasoning_resolver(mut self, resolver: ReasoningResolver) -> Self {
        self.reasoning_resolver = Some(resolver);
        self
    }

    /// Cap the `max_tokens` sent to each slot at that slot's own output ceiling.
    ///
    /// The request's `max_tokens` is resolved once, for the agent's primary model, and a [`librefang_types::agent::FallbackModel`] carries no budget of its own, so a failover rewrites only `req.model`.
    /// Without a per-slot cap a primary with a 64k-128k output ceiling hands the same oversized budget to a smaller fallback model and the provider rejects the request.
    /// `None` for a slot means no known ceiling: the request's own value is sent unchanged.
    /// Slots beyond the iterator's length keep `None`.
    pub fn with_slot_max_tokens_caps<I>(mut self, caps: I) -> Self
    where
        I: IntoIterator<Item = Option<u32>>,
    {
        for (entry, cap) in self.drivers.iter_mut().zip(caps) {
            entry.max_tokens_cap = cap;
        }
        self
    }

    /// Set provider names on slots after construction. Used by callers
    /// that build the driver with [`Self::with_models`] and then learn
    /// the provider name afterwards. The slice length must match the
    /// driver count; trailing entries default to empty.
    pub fn set_provider_names<I, S>(&mut self, names: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for (entry, name) in self.drivers.iter_mut().zip(names) {
            entry.provider_name = name.into();
        }
    }

    /// Current wall-clock time in ms since UNIX epoch, or `0` if the system
    /// clock is earlier than the epoch (never happens on real systems).
    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    /// Lazily restore a driver to the healthy pool when its last failure
    /// was more than [`HEALTH_RECOVERY_MS`] ago. Resets the consecutive
    /// error counter and strips the accumulated EWMA penalty so the driver
    /// competes for the head of the order on latency again.
    ///
    /// Called from [`Self::health_order`] on every dispatch — we cannot
    /// rely on a background task because `FallbackDriver` has no lifecycle
    /// of its own.
    fn maybe_recover(entry: &DriverEntry, now_ms: u64) {
        let errors = entry.consecutive_errors.load(Ordering::Relaxed);
        if errors == 0 {
            return;
        }
        let last = entry.last_failure_at_ms.load(Ordering::Relaxed);
        if last == 0 {
            return;
        }
        if now_ms.saturating_sub(last) < HEALTH_RECOVERY_MS {
            return;
        }
        // Compare-and-swap so concurrent dispatchers don't double-subtract
        // the penalty. If another thread already recovered the entry, the
        // store will no-op and the `errors` value we read is stale.
        if entry
            .consecutive_errors
            .compare_exchange(errors, 0, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            let cur = entry.ewma_latency_ms.load(Ordering::Relaxed);
            // Strip the accumulated error penalty. This subtraction is only
            // correct as long as `ERROR_PENALTY_MS` is added once per error
            // *additively* on the failure path (see line ~205). If the
            // penalty formula ever becomes multiplicative, exponential, or
            // otherwise non-linear in `errors`, this restore math will
            // silently under- or over-correct — change both sites together.
            let restored = cur.saturating_sub(ERROR_PENALTY_MS.saturating_mul(errors));
            entry.ewma_latency_ms.store(restored, Ordering::Relaxed);
            info!(
                model = %entry.model_name,
                errors_cleared = errors,
                "Fallback driver recovered after cooldown — rejoining healthy pool"
            );
        }
    }

    /// Build a health-aware ordering of driver indices.
    ///
    /// Healthy drivers (consecutive_errors == 0) come first and unhealthy drivers follow.
    /// Among healthy drivers the primary (index 0) is always first: the fallbacks are usually different models, so a fast backup must never silently replace the operator's configured primary while it is healthy.
    /// The remaining healthy drivers are sorted by EWMA latency, where an EWMA of 0 means "never measured" and sorts after every measured slot rather than as the fastest.
    /// Unhealthy drivers are sorted by EWMA, which carries the per-error penalty.
    ///
    /// Before ordering we give every unhealthy driver a chance to recover if
    /// enough time has elapsed since its last failure — this is what keeps a
    /// driver that was rate-limited from being stuck unhealthy forever.
    fn health_order(&self) -> Vec<usize> {
        let now = Self::now_ms();
        for entry in &self.drivers {
            Self::maybe_recover(entry, now);
        }
        // Snapshot every sort key once: the atomics can change under concurrent requests, and a comparator that reloads them mid-sort is not a total order (which `sort` may panic on).
        let mut keyed: Vec<((bool, bool, u64), usize)> = self
            .drivers
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let healthy = entry.consecutive_errors.load(Ordering::Relaxed) == 0;
                let latency = entry.ewma_latency_ms.load(Ordering::Relaxed);
                let key = if healthy {
                    // Healthy: primary first, then measured latency, with "never measured" (0) after every measured slot.
                    let measured_latency = if latency == 0 { u64::MAX } else { latency };
                    (false, i != 0, measured_latency)
                } else {
                    // Unhealthy: after every healthy slot, ordered by EWMA (which carries the per-error penalty).
                    (true, false, latency)
                };
                (key, i)
            })
            .collect();
        keyed.sort_unstable();
        keyed.into_iter().map(|(_, i)| i).collect()
    }
}

impl FallbackDriver {
    /// Record an exhaustion-class failure against the shared store, if
    /// any. Mirrors `FallbackChain`'s policy so both wrappers stamp
    /// slots with consistent reason/backoff.
    fn record_exhaustion(&self, entry: &DriverEntry, err: &LlmError) -> Option<ExhaustionReason> {
        let Some(store) = &self.exhaustion_store else {
            return None;
        };
        if entry.provider_name.is_empty() {
            return None;
        }
        let reason = err.failover_reason();
        let exhaust_reason = exhaustion_reason_for(&reason)?;
        let until = exhaustion_until_for(err, &reason);
        store.mark_exhausted(entry.provider_name.clone(), exhaust_reason, until);
        Some(exhaust_reason)
    }

    /// Return why this slot should be pre-skipped when an attached store reports it exhausted; no-op otherwise.
    fn slot_exhaustion(&self, entry: &DriverEntry) -> Option<ExhaustionReason> {
        let Some(store) = &self.exhaustion_store else {
            return None;
        };
        if entry.provider_name.is_empty() {
            return None;
        }
        store
            .record_skip(&entry.provider_name)
            .map(|rec| rec.reason)
    }

    fn terminal_error(
        &self,
        mut details: Vec<ProviderExhaustionDetail>,
        last_exhaustion_error: Option<LlmError>,
        last_unaccounted_error: Option<LlmError>,
    ) -> LlmError {
        if let Some(err) = last_unaccounted_error {
            return err;
        }
        if self.exhaustion_store.is_some() && details.len() == self.drivers.len() {
            details.sort_by(|a, b| {
                a.provider_id
                    .cmp(&b.provider_id)
                    .then_with(|| a.reason.as_metric_label().cmp(b.reason.as_metric_label()))
            });
            return LlmError::AllProvidersExhausted {
                details,
                cause: last_exhaustion_error.map(Box::new),
            };
        }

        last_exhaustion_error.unwrap_or_else(|| LlmError::Api {
            status: 0,
            message: "FallbackDriver: all providers exhausted".to_string(),
            code: None,
        })
    }
}

#[async_trait]
impl LlmDriver for FallbackDriver {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let mut last_exhaustion_error = None;
        let mut last_unaccounted_error = None;
        let mut exhaustion_details = Vec::new();
        let order = self.health_order();

        for &i in &order {
            let entry = &self.drivers[i];

            // Pre-attempt skip: store reports the slot exhausted (#4807).
            if let Some(reason) = self.slot_exhaustion(entry) {
                exhaustion_details.push(ProviderExhaustionDetail {
                    provider_id: entry.provider_name.clone(),
                    reason,
                });
                continue;
            }

            let mut req = request.clone();
            if !entry.model_name.is_empty() {
                req.model = entry.model_name.clone();
                // The primary model's reasoning policy/token describe a
                // different model (#8616 review) — re-resolve them for this
                // slot before the request leaves the wrapper.
                realign_reasoning(
                    &mut req,
                    &entry.provider_name,
                    self.reasoning_resolver.as_ref(),
                );
            }
            if let Some(cap) = entry.max_tokens_cap {
                req.max_tokens = req.max_tokens.min(cap);
            }

            let start = std::time::Instant::now();
            match entry.driver.complete(req).await {
                Ok(mut response) => {
                    let latency = start.elapsed().as_millis() as u64;
                    let prev = entry.ewma_latency_ms.load(Ordering::Relaxed);
                    let new = if prev == 0 {
                        latency
                    } else {
                        (EWMA_ALPHA * latency as f64 + (1.0 - EWMA_ALPHA) * prev as f64) as u64
                    };
                    entry.ewma_latency_ms.store(new, Ordering::Relaxed);
                    entry.consecutive_errors.store(0, Ordering::Relaxed);
                    // Stamp the slot that actually served the request
                    // (review nit 10). Only stamp when we know the
                    // slot's provider name AND the inner driver hasn't
                    // already stamped (preserves attribution from a
                    // wrapped FallbackChain).
                    if response.actual_provider.is_none() && !entry.provider_name.is_empty() {
                        response.actual_provider = Some(entry.provider_name.clone());
                    }
                    return Ok(response);
                }
                Err(e) => {
                    entry.consecutive_errors.fetch_add(1, Ordering::Relaxed);
                    entry
                        .last_failure_at_ms
                        .store(Self::now_ms(), Ordering::Relaxed);
                    let prev = entry.ewma_latency_ms.load(Ordering::Relaxed);
                    entry
                        .ewma_latency_ms
                        .store(prev.saturating_add(ERROR_PENALTY_MS), Ordering::Relaxed);
                    warn!(
                        driver_index = i,
                        provider = %entry.provider_name,
                        model = %entry.model_name,
                        error = %e,
                        consecutive_errors = entry.consecutive_errors.load(Ordering::Relaxed),
                        "Fallback driver failed, trying next"
                    );
                    if let Some(reason) = self.record_exhaustion(entry, &e) {
                        exhaustion_details.push(ProviderExhaustionDetail {
                            provider_id: entry.provider_name.clone(),
                            reason,
                        });
                        last_exhaustion_error = Some(e);
                    } else {
                        last_unaccounted_error = Some(e);
                    }
                }
            }
        }

        Err(self.terminal_error(
            exhaustion_details,
            last_exhaustion_error,
            last_unaccounted_error,
        ))
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        tx: tokio::sync::mpsc::Sender<StreamEvent>,
    ) -> Result<CompletionResponse, LlmError> {
        let mut last_exhaustion_error = None;
        let mut last_unaccounted_error = None;
        let mut exhaustion_details = Vec::new();
        let order = self.health_order();

        for &i in &order {
            let entry = &self.drivers[i];

            if let Some(reason) = self.slot_exhaustion(entry) {
                exhaustion_details.push(ProviderExhaustionDetail {
                    provider_id: entry.provider_name.clone(),
                    reason,
                });
                continue;
            }

            let mut req = request.clone();
            if !entry.model_name.is_empty() {
                req.model = entry.model_name.clone();
                // The primary model's reasoning policy/token describe a
                // different model (#8616 review) — re-resolve them for this
                // slot before the request leaves the wrapper.
                realign_reasoning(
                    &mut req,
                    &entry.provider_name,
                    self.reasoning_resolver.as_ref(),
                );
            }
            if let Some(cap) = entry.max_tokens_cap {
                req.max_tokens = req.max_tokens.min(cap);
            }

            // Intercept the event stream so we can tell whether any observable content has already reached the caller before deciding whether failover is safe.
            // If a provider forwards content and then errors mid-stream, failing through to the next driver on the same caller `tx` would concatenate a second full response onto the partial output already delivered — producing garbage.
            // In that case propagate the error instead of failing over.
            // Mirrors the guard in `FallbackChain::stream`.
            let (content_emitted_tx, content_emitted_rx) = watch::channel(false);
            let (intercept_tx, mut intercept_rx) = tokio::sync::mpsc::channel::<StreamEvent>(32);
            let tx_relay = tx.clone();
            let content_flag = content_emitted_tx.clone();
            let relay_handle = tokio::spawn(async move {
                while let Some(event) = intercept_rx.recv().await {
                    // Any event representing observable LLM output to the caller.
                    // PhaseChange is metadata-only and excluded — same set as FallbackChain::stream.
                    let is_content = matches!(
                        &event,
                        StreamEvent::TextDelta { .. }
                            | StreamEvent::ToolUseStart { .. }
                            | StreamEvent::ToolInputDelta { .. }
                            | StreamEvent::ToolUseEnd { .. }
                            | StreamEvent::ThinkingDelta { .. }
                            | StreamEvent::ContentComplete { .. }
                            | StreamEvent::ToolExecutionResult { .. }
                    );
                    if is_content {
                        let _ = content_flag.send(true);
                    }
                    if tx_relay.send(event).await.is_err() {
                        // Downstream caller dropped the receiver; close the relay inbound so the wrapped driver's next send fails and it aborts the upstream stream (#3769).
                        tracing::debug!(
                            "FallbackDriver(stream): downstream receiver dropped; cancelling inner driver"
                        );
                        intercept_rx.close();
                        break;
                    }
                }
            });

            let start = std::time::Instant::now();
            match entry.driver.stream(req, intercept_tx).await {
                Ok(mut response) => {
                    // Drain buffered relay events before returning so none are silently dropped when the handle is discarded.
                    let _ = relay_handle.await;
                    let latency = start.elapsed().as_millis() as u64;
                    let prev = entry.ewma_latency_ms.load(Ordering::Relaxed);
                    let new = if prev == 0 {
                        latency
                    } else {
                        (EWMA_ALPHA * latency as f64 + (1.0 - EWMA_ALPHA) * prev as f64) as u64
                    };
                    entry.ewma_latency_ms.store(new, Ordering::Relaxed);
                    entry.consecutive_errors.store(0, Ordering::Relaxed);
                    if response.actual_provider.is_none() && !entry.provider_name.is_empty() {
                        response.actual_provider = Some(entry.provider_name.clone());
                    }
                    return Ok(response);
                }
                Err(e) => {
                    // Wait for the relay to finish draining before reading the content flag to avoid a TOCTOU race (events buffered in the mpsc but not yet forwarded).
                    let _ = relay_handle.await;
                    // If the provider already forwarded content to the caller, failing over would corrupt the output — propagate immediately, and do NOT penalize the slot's health or mark it exhausted: it served content and this is not a failover, so demoting it from rotation for future unrelated requests would be spurious.
                    // Mirrors FallbackChain::stream, which returns before mark_exhausted for the same reason.
                    // (Checked before the health/exhaustion bookkeeping — the divergence #6512 review [0] flagged.)
                    if *content_emitted_rx.borrow() {
                        return Err(e);
                    }
                    entry.consecutive_errors.fetch_add(1, Ordering::Relaxed);
                    entry
                        .last_failure_at_ms
                        .store(Self::now_ms(), Ordering::Relaxed);
                    let prev = entry.ewma_latency_ms.load(Ordering::Relaxed);
                    entry
                        .ewma_latency_ms
                        .store(prev.saturating_add(ERROR_PENALTY_MS), Ordering::Relaxed);
                    warn!(
                        driver_index = i,
                        provider = %entry.provider_name,
                        model = %entry.model_name,
                        error = %e,
                        consecutive_errors = entry.consecutive_errors.load(Ordering::Relaxed),
                        "Fallback driver (stream) failed, trying next"
                    );
                    if let Some(reason) = self.record_exhaustion(entry, &e) {
                        exhaustion_details.push(ProviderExhaustionDetail {
                            provider_id: entry.provider_name.clone(),
                            reason,
                        });
                        last_exhaustion_error = Some(e);
                    } else {
                        last_unaccounted_error = Some(e);
                    }
                }
            }
        }

        Err(self.terminal_error(
            exhaustion_details,
            last_exhaustion_error,
            last_unaccounted_error,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm_driver::CompletionResponse;
    use librefang_types::message::{ContentBlock, StopReason, TokenUsage};

    struct FailDriver;

    #[async_trait]
    impl LlmDriver for FailDriver {
        async fn complete(&self, _req: CompletionRequest) -> Result<CompletionResponse, LlmError> {
            Err(LlmError::Api {
                status: 500,
                message: "Internal error".to_string(),
                code: None,
            })
        }
    }

    struct OkDriver;

    #[async_trait]
    impl LlmDriver for OkDriver {
        async fn complete(&self, _req: CompletionRequest) -> Result<CompletionResponse, LlmError> {
            Ok(CompletionResponse {
                text_synthesized_from_thinking: false,
                content: vec![ContentBlock::Text {
                    text: "OK".to_string(),
                    provider_metadata: None,
                }],
                stop_reason: StopReason::EndTurn,
                tool_calls: vec![],
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..Default::default()
                },
                actual_provider: None,
                actual_model: None,
            })
        }
    }

    /// Serves every request successfully and keeps each one it was handed.
    #[derive(Default)]
    struct RecordingOkDriver {
        seen: std::sync::Mutex<Vec<CompletionRequest>>,
    }

    impl RecordingOkDriver {
        fn seen(&self) -> Vec<CompletionRequest> {
            self.seen.lock().unwrap().clone()
        }
    }

    fn ok_response() -> CompletionResponse {
        CompletionResponse {
            text_synthesized_from_thinking: false,
            content: vec![ContentBlock::Text {
                text: "OK".to_string(),
                provider_metadata: None,
            }],
            stop_reason: StopReason::EndTurn,
            tool_calls: vec![],
            usage: TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            },
            actual_provider: None,
            actual_model: None,
        }
    }

    #[async_trait]
    impl LlmDriver for RecordingOkDriver {
        async fn complete(
            &self,
            request: CompletionRequest,
        ) -> Result<CompletionResponse, LlmError> {
            self.seen.lock().unwrap().push(request);
            Ok(ok_response())
        }
        async fn stream(
            &self,
            request: CompletionRequest,
            _tx: tokio::sync::mpsc::Sender<StreamEvent>,
        ) -> Result<CompletionResponse, LlmError> {
            self.seen.lock().unwrap().push(request);
            Ok(ok_response())
        }
    }

    /// A streaming driver that forwards one observable delta to the caller and then fails mid-stream — the exact shape that makes blind failover unsafe.
    struct PartialThenFailStream;

    #[async_trait]
    impl LlmDriver for PartialThenFailStream {
        async fn complete(&self, _req: CompletionRequest) -> Result<CompletionResponse, LlmError> {
            unreachable!("this mock is only exercised through stream()")
        }
        async fn stream(
            &self,
            _req: CompletionRequest,
            tx: tokio::sync::mpsc::Sender<StreamEvent>,
        ) -> Result<CompletionResponse, LlmError> {
            let _ = tx
                .send(StreamEvent::TextDelta {
                    text: "partial".to_string(),
                })
                .await;
            Err(LlmError::Api {
                status: 503,
                message: "dropped mid-stream".to_string(),
                code: None,
            })
        }
    }

    /// A streaming driver that would produce a full second response if reached.
    struct SecondaryOkStream;

    #[async_trait]
    impl LlmDriver for SecondaryOkStream {
        async fn complete(&self, _req: CompletionRequest) -> Result<CompletionResponse, LlmError> {
            unreachable!("this mock is only exercised through stream()")
        }
        async fn stream(
            &self,
            _req: CompletionRequest,
            tx: tokio::sync::mpsc::Sender<StreamEvent>,
        ) -> Result<CompletionResponse, LlmError> {
            let _ = tx
                .send(StreamEvent::TextDelta {
                    text: "SECONDARY".to_string(),
                })
                .await;
            Ok(CompletionResponse {
                text_synthesized_from_thinking: false,
                content: vec![ContentBlock::Text {
                    text: "SECONDARY".to_string(),
                    provider_metadata: None,
                }],
                stop_reason: StopReason::EndTurn,
                tool_calls: vec![],
                usage: TokenUsage::default(),
                actual_provider: None,
                actual_model: None,
            })
        }
    }

    /// Regression: once a provider has forwarded observable content to the caller and then errors, `FallbackDriver::stream` must NOT fail over — running the next driver on the same caller `tx` would concatenate a second full response onto the partial output already delivered, so the caller must instead receive the primary's error and only its partial delta.
    /// Mirrors the guarantee `FallbackChain::stream` already provides.
    #[tokio::test]
    async fn stream_does_not_fail_over_after_content_emitted() {
        let fb = FallbackDriver::with_models(vec![
            (
                Arc::new(PartialThenFailStream) as Arc<dyn LlmDriver>,
                "primary".to_string(),
            ),
            (
                Arc::new(SecondaryOkStream) as Arc<dyn LlmDriver>,
                "secondary".to_string(),
            ),
        ]);

        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let result = fb.stream(test_request(), tx).await;

        assert!(
            result.is_err(),
            "must propagate the primary's error, not fail over after partial content"
        );

        let mut texts = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let StreamEvent::TextDelta { text } = ev {
                texts.push(text);
            }
        }
        assert_eq!(
            texts,
            vec!["partial".to_string()],
            "the secondary must never run once the primary emitted content"
        );
        // #6512 review [0]: a provider that served content then hit a transient error must NOT be health-penalized — it is not a failover.
        assert_eq!(
            fb.drivers[0].consecutive_errors.load(Ordering::Relaxed),
            0,
            "a content-emitting provider must not be penalized on the propagate path"
        );
    }

    #[tokio::test]
    async fn unhealthy_driver_recovers_after_cooldown() {
        // Seed the primary's health state directly to simulate three
        // accumulated failures. We can't get there via dispatch: after the
        // first failure health_order() reroutes to the healthy secondary,
        // so the primary would never accrue a second error through complete().
        let fb = FallbackDriver::with_models(vec![
            (
                Arc::new(FailDriver) as Arc<dyn LlmDriver>,
                "fail".to_string(),
            ),
            (Arc::new(OkDriver) as Arc<dyn LlmDriver>, "ok".to_string()),
        ]);

        let primary = &fb.drivers[0];
        primary.consecutive_errors.store(3, Ordering::Relaxed);
        primary
            .last_failure_at_ms
            .store(FallbackDriver::now_ms(), Ordering::Relaxed);
        primary
            .ewma_latency_ms
            .store(ERROR_PENALTY_MS * 3, Ordering::Relaxed);

        assert_eq!(primary.consecutive_errors.load(Ordering::Relaxed), 3);
        let penalised = primary.ewma_latency_ms.load(Ordering::Relaxed);
        assert!(penalised >= ERROR_PENALTY_MS * 3);

        // Simulate the cooldown elapsing by calling maybe_recover with a
        // fabricated future timestamp.
        let future = primary.last_failure_at_ms.load(Ordering::Relaxed) + HEALTH_RECOVERY_MS + 1;
        FallbackDriver::maybe_recover(primary, future);

        assert_eq!(
            primary.consecutive_errors.load(Ordering::Relaxed),
            0,
            "consecutive_errors must be cleared after cooldown"
        );
        let recovered = primary.ewma_latency_ms.load(Ordering::Relaxed);
        assert!(
            recovered < penalised,
            "EWMA penalty must be stripped on recovery ({penalised} → {recovered})"
        );
    }

    #[tokio::test]
    async fn recover_is_noop_within_cooldown() {
        let fb = FallbackDriver::with_models(vec![
            (
                Arc::new(FailDriver) as Arc<dyn LlmDriver>,
                "fail".to_string(),
            ),
            (Arc::new(OkDriver) as Arc<dyn LlmDriver>, "ok".to_string()),
        ]);
        let _ = fb.complete(test_request()).await;
        let primary = &fb.drivers[0];
        let last = primary.last_failure_at_ms.load(Ordering::Relaxed);

        // One second after the failure — well inside the cooldown window.
        FallbackDriver::maybe_recover(primary, last + 1_000);

        assert_eq!(
            primary.consecutive_errors.load(Ordering::Relaxed),
            1,
            "error counter must stay set until cooldown elapses"
        );
    }

    fn test_request() -> CompletionRequest {
        CompletionRequest {
            model: "test".to_string(),
            messages: std::sync::Arc::new(vec![]),
            tools: std::sync::Arc::new(vec![]),
            max_tokens: 100,
            temperature: 0.0,
            system: None,
            thinking: None,
            prompt_caching: false,
            cache_ttl: None,
            prompt_cache_strategy: None,
            response_format: None,
            timeout_secs: None,
            extra_body: None,
            agent_id: None,
            session_id: None,
            step_id: None,
            reasoning_echo_policy: librefang_types::model_catalog::ReasoningEchoPolicy::default(),

            ..Default::default()
        }
    }

    #[tokio::test]
    async fn test_fallback_primary_succeeds() {
        let driver = FallbackDriver::new(vec![
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
            Arc::new(FailDriver) as Arc<dyn LlmDriver>,
        ]);
        let result = driver.complete(test_request()).await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap().text(), "OK");
    }

    /// A failover must not carry the primary's output ceiling into a smaller fallback model.
    /// `FallbackModel` has no `max_tokens` and the slot rewrite replaces only `req.model`, so without the per-slot cap the fallback receives a budget above its own ceiling and the provider rejects the request.
    /// The primary's 65536 is clamped to the fallback's 8192.
    #[tokio::test]
    async fn fallback_slot_clamps_max_tokens_to_its_own_ceiling() {
        let recorder = Arc::new(RecordingOkDriver::default());
        let fb = FallbackDriver::with_models_and_providers(vec![
            (
                Arc::new(FailDriver) as Arc<dyn LlmDriver>,
                String::new(),
                "primary".to_string(),
            ),
            (
                recorder.clone() as Arc<dyn LlmDriver>,
                "small-model".to_string(),
                "small".to_string(),
            ),
        ])
        .with_slot_max_tokens_caps([None, Some(8_192)]);

        let mut request = test_request();
        request.max_tokens = 65_536;
        let response = fb
            .complete(request)
            .await
            .expect("the healthy fallback must serve the request");
        assert_eq!(response.text(), "OK");

        let seen = recorder.seen();
        assert_eq!(seen.len(), 1, "only the fallback slot may record");
        assert_eq!(seen[0].model, "small-model");
        assert_eq!(
            seen[0].max_tokens, 8_192,
            "the primary's 65536 ceiling must be clamped to the fallback model's 8192"
        );
    }

    /// The streaming path rewrites the request the same way and must clamp the same field; otherwise a failover after a transient error would still reject on the smaller model.
    #[tokio::test]
    async fn fallback_slot_clamps_max_tokens_on_the_streaming_path_too() {
        let recorder = Arc::new(RecordingOkDriver::default());
        let fb = FallbackDriver::with_models_and_providers(vec![
            (
                Arc::new(FailDriver) as Arc<dyn LlmDriver>,
                String::new(),
                "primary".to_string(),
            ),
            (
                recorder.clone() as Arc<dyn LlmDriver>,
                "small-model".to_string(),
                "small".to_string(),
            ),
        ])
        .with_slot_max_tokens_caps([None, Some(8_192)]);

        let mut request = test_request();
        request.max_tokens = 65_536;
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        fb.stream(request, tx)
            .await
            .expect("the healthy fallback must serve the stream");

        let seen = recorder.seen();
        assert_eq!(seen.len(), 1, "only the fallback slot may record");
        assert_eq!(
            seen[0].max_tokens, 8_192,
            "the streaming failover must clamp the budget too"
        );
    }

    /// A slot with no known ceiling keeps the request's own budget: the cap is per slot, not a blanket rewrite of every request.
    #[tokio::test]
    async fn fallback_slot_without_a_ceiling_keeps_the_request_budget() {
        let recorder = Arc::new(RecordingOkDriver::default());
        let fb = FallbackDriver::with_models_and_providers(vec![
            (
                Arc::new(FailDriver) as Arc<dyn LlmDriver>,
                String::new(),
                "primary".to_string(),
            ),
            (
                recorder.clone() as Arc<dyn LlmDriver>,
                "small-model".to_string(),
                "small".to_string(),
            ),
        ])
        .with_slot_max_tokens_caps([None, None]);

        let mut request = test_request();
        request.max_tokens = 65_536;
        fb.complete(request)
            .await
            .expect("the healthy fallback must serve the request");

        assert_eq!(
            recorder.seen()[0].max_tokens,
            65_536,
            "an unknown ceiling must not clamp the request"
        );
    }

    #[tokio::test]
    async fn test_fallback_primary_fails_secondary_succeeds() {
        let driver = FallbackDriver::new(vec![
            Arc::new(FailDriver) as Arc<dyn LlmDriver>,
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
        ]);
        let result = driver.complete(test_request()).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_fallback_all_fail() {
        let driver = FallbackDriver::new(vec![
            Arc::new(FailDriver) as Arc<dyn LlmDriver>,
            Arc::new(FailDriver) as Arc<dyn LlmDriver>,
        ]);
        let result = driver.complete(test_request()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_rate_limit_falls_through() {
        struct RateLimitDriver;

        #[async_trait]
        impl LlmDriver for RateLimitDriver {
            async fn complete(
                &self,
                _req: CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                Err(LlmError::RateLimited {
                    retry_after_ms: 5000,
                    message: None,
                })
            }
        }

        let driver = FallbackDriver::new(vec![
            Arc::new(RateLimitDriver) as Arc<dyn LlmDriver>,
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
        ]);
        let result = driver.complete(test_request()).await;
        // Rate limit should fall through to the OkDriver fallback
        assert!(result.is_ok());
        assert_eq!(result.unwrap().text(), "OK");
    }

    #[tokio::test]
    async fn test_rate_limit_all_fail() {
        struct RateLimitDriver;

        #[async_trait]
        impl LlmDriver for RateLimitDriver {
            async fn complete(
                &self,
                _req: CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                Err(LlmError::RateLimited {
                    retry_after_ms: 5000,
                    message: None,
                })
            }
        }

        let driver = FallbackDriver::new(vec![
            Arc::new(RateLimitDriver) as Arc<dyn LlmDriver>,
            Arc::new(RateLimitDriver) as Arc<dyn LlmDriver>,
        ]);
        let result = driver.complete(test_request()).await;
        // All drivers rate-limited — error should bubble up
        assert!(matches!(result, Err(LlmError::RateLimited { .. })));
    }

    // ── Health-aware reordering tests ───────────────────────────────

    #[tokio::test]
    async fn test_health_order_prefers_healthy_driver() {
        // Primary (index 0) = FailDriver, Secondary (index 1) = OkDriver
        let driver = FallbackDriver::new(vec![
            Arc::new(FailDriver) as Arc<dyn LlmDriver>,
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
        ]);

        // First call: primary fails, secondary succeeds
        let _ = driver.complete(test_request()).await;

        // Now primary has consecutive_errors=1, secondary has 0
        assert_eq!(
            driver.drivers[0].consecutive_errors.load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            driver.drivers[1].consecutive_errors.load(Ordering::Relaxed),
            0
        );

        // health_order should now prefer secondary (index 1) first
        let order = driver.health_order();
        assert_eq!(order[0], 1, "healthy driver should come first");
        assert_eq!(order[1], 0, "unhealthy driver should come second");
    }

    #[tokio::test]
    async fn test_consecutive_errors_reset_on_success() {
        use std::sync::atomic::AtomicBool;

        /// A driver that fails once, then succeeds on subsequent calls.
        struct RecoverDriver {
            failed: AtomicBool,
        }

        #[async_trait]
        impl LlmDriver for RecoverDriver {
            async fn complete(
                &self,
                _req: CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                if !self.failed.swap(true, Ordering::Relaxed) {
                    Err(LlmError::Api {
                        status: 503,
                        message: "temporary".to_string(),
                        code: None,
                    })
                } else {
                    Ok(CompletionResponse {
                        text_synthesized_from_thinking: false,
                        content: vec![ContentBlock::Text {
                            text: "recovered".to_string(),
                            provider_metadata: None,
                        }],
                        stop_reason: StopReason::EndTurn,
                        tool_calls: vec![],
                        usage: TokenUsage {
                            input_tokens: 1,
                            output_tokens: 1,
                            ..Default::default()
                        },
                        actual_provider: None,
                        actual_model: None,
                    })
                }
            }
        }

        let driver = FallbackDriver::new(vec![
            Arc::new(RecoverDriver {
                failed: AtomicBool::new(false),
            }) as Arc<dyn LlmDriver>,
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
        ]);

        // First call: primary fails (errors=1), falls through to OkDriver
        let r1 = driver.complete(test_request()).await;
        assert!(r1.is_ok());
        assert_eq!(
            driver.drivers[0].consecutive_errors.load(Ordering::Relaxed),
            1
        );

        // Second call: health_order puts OkDriver first, but primary
        // (RecoverDriver) will now succeed when tried. Let's force it
        // by making a third request after the RecoverDriver is healthy.
        // Actually on 2nd call, OkDriver (index 1) is healthy and comes first,
        // so it succeeds directly. Let's verify primary is still errored.
        let r2 = driver.complete(test_request()).await;
        assert!(r2.is_ok());

        // Now manually reset to simulate the primary being tried again.
        // Since RecoverDriver's `failed` is true, next call returns Ok.
        // Reset consecutive_errors to 0 to let health_order try primary first.
        driver.drivers[0]
            .consecutive_errors
            .store(0, Ordering::Relaxed);
        driver.drivers[0]
            .ewma_latency_ms
            .store(0, Ordering::Relaxed);

        let r3 = driver.complete(test_request()).await;
        assert!(r3.is_ok());
        // Primary should have succeeded and errors should remain 0
        assert_eq!(
            driver.drivers[0].consecutive_errors.load(Ordering::Relaxed),
            0
        );
    }

    #[tokio::test]
    async fn test_ewma_latency_tracked_on_success() {
        let driver = FallbackDriver::new(vec![Arc::new(OkDriver) as Arc<dyn LlmDriver>]);

        // Before any calls, EWMA should be 0
        assert_eq!(driver.drivers[0].ewma_latency_ms.load(Ordering::Relaxed), 0);

        let _ = driver.complete(test_request()).await;

        // After a successful call, EWMA should be > 0 (at least 0ms for fast in-mem)
        // It could be 0 if the call was instant, so just verify it didn't error
        let ewma = driver.drivers[0].ewma_latency_ms.load(Ordering::Relaxed);
        // EWMA is set (first call sets it to raw latency, could be 0 for instant)
        assert!(ewma < 1000, "EWMA should be reasonable, got {ewma}");
    }

    #[tokio::test]
    async fn test_error_penalty_increases_ewma() {
        let driver = FallbackDriver::new(vec![
            Arc::new(FailDriver) as Arc<dyn LlmDriver>,
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
        ]);

        let _ = driver.complete(test_request()).await;

        // FailDriver (index 0) should have ERROR_PENALTY_MS added
        let ewma = driver.drivers[0].ewma_latency_ms.load(Ordering::Relaxed);
        assert!(
            ewma >= ERROR_PENALTY_MS,
            "error penalty should inflate EWMA, got {ewma}"
        );
    }

    #[tokio::test]
    async fn test_health_order_sorts_fallbacks_by_ewma_when_healthy() {
        let driver = FallbackDriver::new(vec![
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
        ]);

        // The primary is slow, fallback 1 is slower than fallback 2.
        driver.drivers[0]
            .ewma_latency_ms
            .store(5000, Ordering::Relaxed);
        driver.drivers[1]
            .ewma_latency_ms
            .store(900, Ordering::Relaxed);
        driver.drivers[2]
            .ewma_latency_ms
            .store(100, Ordering::Relaxed);

        let order = driver.health_order();
        assert_eq!(
            order,
            vec![0, 2, 1],
            "a healthy primary stays first; fallbacks are sorted by latency"
        );
    }

    /// Regression: an untried fallback has EWMA 0, which used to sort as "fastest" and took over all traffic as soon as the primary recorded its first real latency.
    #[tokio::test]
    async fn test_health_order_keeps_primary_first_after_its_first_success() {
        let driver = FallbackDriver::with_models(vec![
            (
                Arc::new(OkDriver) as Arc<dyn LlmDriver>,
                "primary".to_string(),
            ),
            (
                Arc::new(OkDriver) as Arc<dyn LlmDriver>,
                "backup-a".to_string(),
            ),
            (
                Arc::new(OkDriver) as Arc<dyn LlmDriver>,
                "backup-b".to_string(),
            ),
        ]);

        // The primary served one request at 8 s; the fallbacks were never called.
        driver.drivers[0]
            .ewma_latency_ms
            .store(8000, Ordering::Relaxed);
        // backup-b served a request once while the primary was down.
        driver.drivers[2]
            .ewma_latency_ms
            .store(1200, Ordering::Relaxed);

        let order = driver.health_order();
        assert_eq!(
            order,
            vec![0, 2, 1],
            "primary first, then the measured fallback, then the never-measured one"
        );
    }

    #[tokio::test]
    async fn test_health_order_healthy_always_before_unhealthy() {
        let driver = FallbackDriver::new(vec![
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
        ]);

        // Driver 0: unhealthy (errors=3) but low EWMA
        driver.drivers[0]
            .consecutive_errors
            .store(3, Ordering::Relaxed);
        driver.drivers[0]
            .ewma_latency_ms
            .store(10, Ordering::Relaxed);

        // Driver 1: healthy (errors=0) but high EWMA
        driver.drivers[1]
            .consecutive_errors
            .store(0, Ordering::Relaxed);
        driver.drivers[1]
            .ewma_latency_ms
            .store(9999, Ordering::Relaxed);

        let order = driver.health_order();
        assert_eq!(
            order[0], 1,
            "healthy driver should come first even with higher latency"
        );
    }

    #[test]
    #[should_panic(expected = "FallbackDriver requires at least one driver")]
    fn test_new_empty_drivers_panics() {
        let _driver = FallbackDriver::new(vec![]);
    }

    #[test]
    #[should_panic(expected = "FallbackDriver requires at least one driver")]
    fn test_with_models_empty_drivers_panics() {
        let _driver = FallbackDriver::with_models(vec![]);
    }

    #[tokio::test]
    async fn test_ewma_saturating_add_does_not_overflow() {
        // Single FailDriver so health_order must try it
        let driver = FallbackDriver::new(vec![Arc::new(FailDriver) as Arc<dyn LlmDriver>]);

        // Set EWMA near u64::MAX to test saturation
        driver.drivers[0]
            .ewma_latency_ms
            .store(u64::MAX - 1, Ordering::Relaxed);

        // This call will fail, triggering saturating_add(ERROR_PENALTY_MS)
        let _ = driver.complete(test_request()).await;

        let ewma = driver.drivers[0].ewma_latency_ms.load(Ordering::Relaxed);
        assert_eq!(ewma, u64::MAX, "EWMA should saturate at u64::MAX");
    }

    // ── #4807 exhaustion-store integration ───────────────────────────

    /// When the shared store reports a slot exhausted, that slot's
    /// driver must NOT be invoked even though `FallbackDriver`'s health
    /// view would otherwise prefer it.
    #[tokio::test]
    async fn exhausted_slot_is_skipped_via_store() {
        use librefang_llm_driver::exhaustion::{ExhaustionReason, ProviderExhaustionStore};
        use std::sync::atomic::AtomicUsize;
        use std::time::{Duration, Instant};

        struct CountingFailDriver(AtomicUsize);

        #[async_trait]
        impl LlmDriver for CountingFailDriver {
            async fn complete(
                &self,
                _req: CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(LlmError::Api {
                    status: 500,
                    message: "should not be called".to_string(),
                    code: None,
                })
            }
        }

        let store = ProviderExhaustionStore::new();
        store.mark_exhausted(
            "p1",
            ExhaustionReason::BudgetExceeded,
            Some(Instant::now() + Duration::from_secs(60)),
        );

        let p1_driver = Arc::new(CountingFailDriver(AtomicUsize::new(0)));
        let p1_calls = Arc::clone(&p1_driver);
        let fb = FallbackDriver::with_models_and_providers(vec![
            (
                p1_driver as Arc<dyn LlmDriver>,
                "model-a".to_string(),
                "p1".to_string(),
            ),
            (
                Arc::new(OkDriver) as Arc<dyn LlmDriver>,
                "model-b".to_string(),
                "p2".to_string(),
            ),
        ])
        .with_exhaustion_store(store);

        let resp = fb.complete(test_request()).await.unwrap();
        assert_eq!(resp.text(), "OK", "p2 should have served the request");
        assert_eq!(
            p1_calls.0.load(Ordering::SeqCst),
            0,
            "exhausted p1 must NOT be invoked"
        );
        // Nit 10: the successful slot's provider name rides along on
        // the response so downstream billing attributes spend to p2.
        assert_eq!(resp.actual_provider.as_deref(), Some("p2"));
    }

    /// A rate-limit / auth / credit failure must mark the slot in the
    /// shared store so subsequent requests skip it.
    #[tokio::test]
    async fn rate_limit_failure_marks_slot_in_store() {
        use librefang_llm_driver::exhaustion::{ExhaustionReason, ProviderExhaustionStore};

        struct RateLimitDriver;

        #[async_trait]
        impl LlmDriver for RateLimitDriver {
            async fn complete(
                &self,
                _req: CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                Err(LlmError::RateLimited {
                    retry_after_ms: 1,
                    message: None,
                })
            }
        }

        let store = ProviderExhaustionStore::new();
        let fb = FallbackDriver::with_models_and_providers(vec![
            (
                Arc::new(RateLimitDriver) as Arc<dyn LlmDriver>,
                "model-a".to_string(),
                "p1".to_string(),
            ),
            (
                Arc::new(OkDriver) as Arc<dyn LlmDriver>,
                "model-b".to_string(),
                "p2".to_string(),
            ),
        ])
        .with_exhaustion_store(store.clone());

        let resp = fb.complete(test_request()).await.unwrap();
        assert_eq!(resp.actual_provider.as_deref(), Some("p2"));

        let rec = store.is_exhausted("p1").expect("p1 must be flagged");
        assert_eq!(rec.reason, ExhaustionReason::RateLimited);
    }

    /// Slots without a provider name (legacy `with_models`) never
    /// participate in the store — confirms back-compat for callers that
    /// haven't migrated.
    #[tokio::test]
    async fn empty_provider_name_skips_store_interaction() {
        use librefang_llm_driver::exhaustion::ProviderExhaustionStore;

        let store = ProviderExhaustionStore::new();
        let fb = FallbackDriver::with_models(vec![(
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
            "model".to_string(),
        )])
        .with_exhaustion_store(store.clone());

        let resp = fb.complete(test_request()).await.unwrap();
        // No provider name means no actual_provider stamp.
        assert!(resp.actual_provider.is_none());
        // And the store stays empty even after the call.
        assert_eq!(store.live_count(), 0);
    }

    #[tokio::test]
    async fn all_pre_skipped_complete_returns_typed_exhaustion_details() {
        use librefang_llm_driver::exhaustion::{ExhaustionReason, ProviderExhaustionStore};
        use std::time::{Duration, Instant};

        let store = ProviderExhaustionStore::new();
        store.mark_exhausted(
            "p1",
            ExhaustionReason::AuthFailed,
            Some(Instant::now() + Duration::from_secs(60)),
        );
        store.mark_exhausted(
            "p2",
            ExhaustionReason::RateLimited,
            Some(Instant::now() + Duration::from_secs(60)),
        );
        let fb = FallbackDriver::with_models_and_providers(vec![
            (
                Arc::new(OkDriver) as Arc<dyn LlmDriver>,
                "model-a".to_string(),
                "p1".to_string(),
            ),
            (
                Arc::new(OkDriver) as Arc<dyn LlmDriver>,
                "model-b".to_string(),
                "p2".to_string(),
            ),
        ])
        .with_exhaustion_store(store);

        let err = fb.complete(test_request()).await.unwrap_err();
        match err {
            LlmError::AllProvidersExhausted { details, cause } => {
                assert_eq!(details.len(), 2);
                assert_eq!(details[0].provider_id, "p1");
                assert_eq!(details[0].reason, ExhaustionReason::AuthFailed);
                assert_eq!(details[1].provider_id, "p2");
                assert_eq!(details[1].reason, ExhaustionReason::RateLimited);
                assert!(cause.is_none());
            }
            other => panic!("expected AllProvidersExhausted, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn all_pre_skipped_stream_returns_typed_exhaustion_details() {
        use librefang_llm_driver::exhaustion::{ExhaustionReason, ProviderExhaustionStore};
        use std::time::{Duration, Instant};

        let store = ProviderExhaustionStore::new();
        store.mark_exhausted(
            "p1",
            ExhaustionReason::BudgetExceeded,
            Some(Instant::now() + Duration::from_secs(60)),
        );
        let fb = FallbackDriver::with_models_and_providers(vec![(
            Arc::new(OkDriver) as Arc<dyn LlmDriver>,
            "model-a".to_string(),
            "p1".to_string(),
        )])
        .with_exhaustion_store(store);
        let (tx, _rx) = tokio::sync::mpsc::channel(1);

        let err = fb.stream(test_request(), tx).await.unwrap_err();
        match err {
            LlmError::AllProvidersExhausted { details, cause } => {
                assert_eq!(details.len(), 1);
                assert_eq!(details[0].provider_id, "p1");
                assert_eq!(details[0].reason, ExhaustionReason::BudgetExceeded);
                assert!(cause.is_none());
            }
            other => panic!("expected AllProvidersExhausted, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn attempted_exhaustion_preserves_details_and_last_cause() {
        use librefang_llm_driver::exhaustion::{ExhaustionReason, ProviderExhaustionStore};
        use std::time::{Duration, Instant};

        struct RateLimitDriver;

        #[async_trait]
        impl LlmDriver for RateLimitDriver {
            async fn complete(
                &self,
                _req: CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                Err(LlmError::RateLimited {
                    retry_after_ms: 5000,
                    message: None,
                })
            }
        }

        let store = ProviderExhaustionStore::new();
        store.mark_exhausted(
            "p1",
            ExhaustionReason::AuthFailed,
            Some(Instant::now() + Duration::from_secs(60)),
        );
        let fb = FallbackDriver::with_models_and_providers(vec![
            (
                Arc::new(OkDriver) as Arc<dyn LlmDriver>,
                "model-a".to_string(),
                "p1".to_string(),
            ),
            (
                Arc::new(RateLimitDriver) as Arc<dyn LlmDriver>,
                "model-b".to_string(),
                "p2".to_string(),
            ),
        ])
        .with_exhaustion_store(store);

        let err = fb.complete(test_request()).await.unwrap_err();
        match err {
            LlmError::AllProvidersExhausted { details, cause } => {
                assert_eq!(details.len(), 2);
                assert_eq!(details[0].provider_id, "p1");
                assert_eq!(details[0].reason, ExhaustionReason::AuthFailed);
                assert_eq!(details[1].provider_id, "p2");
                assert_eq!(details[1].reason, ExhaustionReason::RateLimited);
                assert!(matches!(
                    cause.as_deref(),
                    Some(LlmError::RateLimited { .. })
                ));
            }
            other => panic!("expected AllProvidersExhausted, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn non_exhaustion_failure_is_not_wrapped_as_chain_exhaustion() {
        use librefang_llm_driver::exhaustion::{ExhaustionReason, ProviderExhaustionStore};
        use std::time::{Duration, Instant};

        let store = ProviderExhaustionStore::new();
        store.mark_exhausted(
            "p1",
            ExhaustionReason::BudgetExceeded,
            Some(Instant::now() + Duration::from_secs(60)),
        );
        let fb = FallbackDriver::with_models_and_providers(vec![
            (
                Arc::new(OkDriver) as Arc<dyn LlmDriver>,
                "model-a".to_string(),
                "p1".to_string(),
            ),
            (
                Arc::new(FailDriver) as Arc<dyn LlmDriver>,
                "model-b".to_string(),
                "p2".to_string(),
            ),
        ])
        .with_exhaustion_store(store);

        let err = fb.complete(test_request()).await.unwrap_err();
        assert!(matches!(err, LlmError::Api { status: 500, .. }));
    }

    #[tokio::test]
    async fn later_exhaustion_does_not_overwrite_non_exhaustion_failure() {
        use librefang_llm_driver::exhaustion::ProviderExhaustionStore;

        struct RateLimitDriver;

        #[async_trait]
        impl LlmDriver for RateLimitDriver {
            async fn complete(
                &self,
                _req: CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                Err(LlmError::RateLimited {
                    retry_after_ms: 5000,
                    message: None,
                })
            }
        }

        let fb = FallbackDriver::with_models_and_providers(vec![
            (
                Arc::new(FailDriver) as Arc<dyn LlmDriver>,
                "model-a".to_string(),
                "p1".to_string(),
            ),
            (
                Arc::new(RateLimitDriver) as Arc<dyn LlmDriver>,
                "model-b".to_string(),
                "p2".to_string(),
            ),
        ])
        .with_exhaustion_store(ProviderExhaustionStore::new());

        let err = fb.complete(test_request()).await.unwrap_err();
        assert!(matches!(err, LlmError::Api { status: 500, .. }));
    }

    /// #8616 review: a failover rewrites `req.model`, so a rung that only the primary model declared must not travel to a different provider/model.
    /// Without a catalog resolver the undeclared policy applies: the four pre-#8591 rungs survive, `xhigh` is coerced to `high` as it would be for an undeclared primary, and the primary's echo policy is reset.
    #[tokio::test]
    async fn failover_coerces_a_rung_only_the_primary_model_declared() {
        use librefang_types::config::{ReasoningEffortPolicy, ReasoningMode, ThinkingConfig};
        use librefang_types::model_catalog::ReasoningEchoPolicy;

        let fallback = Arc::new(RecordingOkDriver::default());
        let fb = FallbackDriver::with_models_and_providers(vec![
            (
                Arc::new(FailDriver) as Arc<dyn LlmDriver>,
                String::new(),
                "primary".to_string(),
            ),
            (
                fallback.clone() as Arc<dyn LlmDriver>,
                "fallback-model".to_string(),
                "fallback".to_string(),
            ),
        ]);

        let primary_policy = ReasoningEffortPolicy {
            supported_efforts: ["minimal", "low", "medium", "high", "xhigh"]
                .iter()
                .map(|t| (*t).to_string())
                .collect(),
            ..Default::default()
        };
        let mut req = CompletionRequest {
            model: "primary-model".to_string(),
            thinking: Some(ThinkingConfig {
                reasoning_effort: Some(ReasoningMode::new("xhigh").unwrap()),
                ..Default::default()
            }),
            reasoning_policy: primary_policy.clone(),
            reasoning_echo_policy: ReasoningEchoPolicy::Echo,
            ..Default::default()
        };
        req.model = "primary-model".to_string();

        fb.complete(req).await.expect("the fallback slot serves");

        let seen = fallback.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].model, "fallback-model");
        assert_eq!(
            seen[0]
                .thinking
                .as_ref()
                .and_then(|t| t.reasoning_effort.as_ref())
                .map(|m| m.as_str()),
            Some("high"),
            "xhigh must be coerced for a model that never declared it, as on the primary path",
        );
        assert_eq!(
            seen[0].reasoning_policy,
            ReasoningEffortPolicy::default(),
            "the primary's declared set must not leak to the fallback",
        );
        assert_eq!(
            seen[0].reasoning_echo_policy,
            ReasoningEchoPolicy::None,
            "the primary's echo policy describes another wire format",
        );

        // A pre-#8591 rung is safe everywhere and survives the switch.
        let mut req = CompletionRequest {
            model: "primary-model".to_string(),
            thinking: Some(ThinkingConfig {
                reasoning_effort: Some(ReasoningMode::high()),
                ..Default::default()
            }),
            reasoning_policy: primary_policy.clone(),
            ..Default::default()
        };
        req.model = "primary-model".to_string();
        fb.complete(req).await.expect("the fallback slot serves");
        let seen = fallback.seen();
        assert_eq!(
            seen.last()
                .unwrap()
                .thinking
                .as_ref()
                .and_then(|t| t.reasoning_effort.as_ref())
                .map(|m| m.as_str()),
            Some("high"),
            "a legacy rung every driver can spell keeps travelling",
        );
    }

    /// With a catalog resolver attached, the fallback slot's own declared set
    /// coerces the token instead of dropping it, and its echo policy replaces
    /// the primary's.
    #[tokio::test]
    async fn failover_reresolves_the_policy_from_the_catalog() {
        use librefang_types::config::{ReasoningEffortPolicy, ReasoningMode, ThinkingConfig};
        use librefang_types::model_catalog::ReasoningEchoPolicy;

        let fallback = Arc::new(RecordingOkDriver::default());
        let resolver: ReasoningResolver = Arc::new(|provider: &str, model: &str| {
            assert_eq!(provider, "fallback");
            assert_eq!(model, "fallback-model");
            (
                ReasoningEffortPolicy {
                    supported_efforts: vec!["low".to_string(), "high".to_string()],
                    ..Default::default()
                },
                ReasoningEchoPolicy::Strip,
            )
        });
        let fb = FallbackDriver::with_models_and_providers(vec![
            (
                Arc::new(FailDriver) as Arc<dyn LlmDriver>,
                String::new(),
                "primary".to_string(),
            ),
            (
                fallback.clone() as Arc<dyn LlmDriver>,
                "fallback-model".to_string(),
                "fallback".to_string(),
            ),
        ])
        .with_reasoning_resolver(resolver);

        let req = CompletionRequest {
            model: "primary-model".to_string(),
            thinking: Some(ThinkingConfig {
                reasoning_effort: Some(ReasoningMode::new("xhigh").unwrap()),
                ..Default::default()
            }),
            reasoning_echo_policy: ReasoningEchoPolicy::Echo,
            ..Default::default()
        };

        fb.complete(req).await.expect("the fallback slot serves");

        let seen = fallback.seen();
        assert_eq!(
            seen[0]
                .thinking
                .as_ref()
                .and_then(|t| t.reasoning_effort.as_ref())
                .map(|m| m.as_str()),
            Some("high"),
            "xhigh must be coerced to the fallback model's nearest rung",
        );
        assert_eq!(seen[0].reasoning_echo_policy, ReasoningEchoPolicy::Strip);
        assert_eq!(
            seen[0].reasoning_policy.supported_efforts,
            vec!["low".to_string(), "high".to_string()],
        );
    }
}
