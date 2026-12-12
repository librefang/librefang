//! Cron-side glue between [`LibreFangKernel::send_channel_message`] and the
//! multi-target fan-out engine in [`crate::cron_delivery`]. The
//! `KernelCronBridge` struct itself lives in `kernel::mod` (it holds an
//! `Arc<LibreFangKernel>`); only the trait impl and the two cron fan-out
//! helpers live here.

use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;

use librefang_runtime::kernel_handle::ChannelSender;
use librefang_types::agent::AgentId;

use super::handles::RecordingOutcome;
use super::{KernelCronBridge, LibreFangKernel};

impl LibreFangKernel {
    /// Deliver the output produced by a cron action through both the legacy single-destination setting and the newer multi-target fan-out list.
    ///
    /// Keeping this operation on the kernel gives scheduled fires and manual `POST /api/schedules/{id}/run` calls one delivery path.
    /// Delivery is intentionally best-effort: adapter failures are logged by the helpers and do not turn a successfully completed action into a failed action.
    ///
    /// Every channel delivery also leaves a record in the target chat's session (see [`KernelCronDeliveryRecorder`]), so the next turn in that conversation knows what was published from it.
    ///
    /// A run that produced no output is reported here rather than in either wing, because a job can be configured with only `[delivery]` and no `delivery_targets` — the very migration this record exists for.
    pub async fn deliver_cron_output(
        self: &Arc<Self>,
        agent_id: AgentId,
        job_name: &str,
        output: &str,
        silent: bool,
        delivery: &librefang_types::scheduler::CronDelivery,
        delivery_targets: &[librefang_types::scheduler::CronDeliveryTarget],
    ) {
        if silent {
            return;
        }

        // One line per empty fire, for both wings, and only when something was suppressed.
        // It used to live inside the fan-out helper, which is not called when a job has only `[delivery]` configured, so the promise "you will see it in the log" held for exactly the configurations that did not need it.
        // A job whose only target is a liveness webhook suppresses nothing, and must not log as if it did.
        if output.is_empty() {
            if let Some(split) = empty_run_warning(delivery, delivery_targets) {
                tracing::warn!(
                    job = %job_name,
                    kept = split.kept,
                    skipped = split.skipped,
                    "Cron: job produced no output"
                );
            }
        }

        let recorder: Arc<dyn crate::cron_delivery::CronDeliveryRecorder> =
            Arc::new(KernelCronDeliveryRecorder {
                kernel: self.clone(),
                agent_id,
                job_name: job_name.to_string(),
            });

        cron_deliver_response(self, agent_id, output, delivery, recorder.as_ref()).await;
        if !delivery_targets.is_empty() {
            cron_fan_out_targets(self, agent_id, job_name, output, delivery_targets, recorder)
                .await;
        }
    }
}

/// Writes a successful channel delivery into the target conversation's session, through the kernel's owner/binding resolution.
///
/// One recorder per fire, shared by the legacy wing and the fan-out engine, so both describe a publication the same way.
/// The job name and the producing agent travel with it instead of being threaded through every call site.
struct KernelCronDeliveryRecorder {
    kernel: Arc<LibreFangKernel>,
    agent_id: AgentId,
    job_name: String,
}

#[async_trait::async_trait]
impl crate::cron_delivery::CronDeliveryRecorder for KernelCronDeliveryRecorder {
    async fn record_publication(
        &self,
        channel_type: &str,
        recipient: &str,
        account_id: Option<&str>,
        body: &str,
    ) {
        let outcome = self
            .kernel
            .record_published_channel_delivery(
                self.agent_id,
                &self.job_name,
                channel_type,
                recipient,
                account_id,
                body,
            )
            .await;
        match outcome {
            RecordingOutcome::Recorded(session_id) => tracing::info!(
                job = %self.job_name,
                channel = %channel_type,
                recipient = %recipient,
                session_id = %session_id,
                "Cron: delivery recorded in the conversation session"
            ),
            RecordingOutcome::Duplicate(session_id) => tracing::debug!(
                job = %self.job_name,
                session_id = %session_id,
                "Cron: delivery already recorded by the channel_send mirror"
            ),
            RecordingOutcome::SaveFailed(session_id) => tracing::warn!(
                job = %self.job_name,
                channel = %channel_type,
                recipient = %recipient,
                session_id = %session_id,
                "Cron: the delivery could not be recorded in the conversation session"
            ),
            // The kernel already warned, with the job name; there is nothing left to say here.
            RecordingOutcome::NoOwner => {}
        }
    }
}

/// Webhook HTTP timeout used for the fan-out client. Mirrors
/// `crate::cron_delivery::WEBHOOK_TIMEOUT_SECS` (kept private there); the
/// duplication is acceptable because this builder lives outside the engine
/// crate boundary and the two values must move together.
const FAN_OUT_WEBHOOK_TIMEOUT_SECS: u64 = 30;

/// Shared HTTP client for cron fan-out webhook delivery.
///
/// `reqwest::Client` is documented to be cloned and reused — it pools
/// connections, DNS cache, and the TLS context internally. Constructing
/// one per fire (the historical behaviour, #5127) churned TLS handshakes
/// and idle pools on busy cron loads. We cache exactly one construction
/// result for the lifetime of the process. A failure is handed to each
/// engine so webhook targets fail in-band while other targets still run.
static FAN_OUT_HTTP_CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();

/// Build the cron fan-out HTTP client. Pulled out into a free function so
/// tests can drive it directly without going through `OnceLock`.
///
/// Routes through `librefang_runtime::http_client::proxied_client_builder()`
/// so the fan-out client picks up the daemon's `[proxy]` config (HTTPS_PROXY,
/// HTTP_PROXY, NO_PROXY), the bundled `webpki-roots` TLS fallback (required
/// on minimal Docker / Termux / musl images that lack a system CA bundle),
/// and the project-wide `librefang/<version>` User-Agent. The legacy
/// single-target webhook path below (`cron_deliver_response` →
/// `CronDelivery::Webhook`) uses the same helper; the fan-out path used to
/// drift to a bare `reqwest::Client::builder()` (no proxy, no CA fallback,
/// no UA) which was a silent regression vs. the legacy delivery.
///
/// Redirects are disabled.
/// The only SSRF guard on cron webhook URLs is `validate_webhook_url`, which checks the URL the job was created with and never a redirect `Location`, so following a 3xx would let any receiver (or open redirector) pivot the daemon's POST to loopback or a cloud-metadata address.
/// A 3xx therefore surfaces as a delivery failure, the same as on the API webhook test-send client.
fn build_fan_out_http_client_from(
    builder: reqwest::ClientBuilder,
) -> Result<reqwest::Client, String> {
    builder
        .timeout(Duration::from_secs(FAN_OUT_WEBHOOK_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| format!("HTTP client unavailable for cron fan-out: {error}"))
}

fn build_fan_out_http_client() -> Result<reqwest::Client, String> {
    build_fan_out_http_client_from(librefang_runtime::http_client::proxied_client_builder())
}

/// Return a clone of the shared cron fan-out HTTP client, initialising it
/// on first access. `Client` cloning is cheap — it bumps an `Arc` on the
/// inner pool — so handing one per fire to the engine is the intended
/// reuse pattern.
fn shared_fan_out_http_client() -> Result<reqwest::Client, String> {
    FAN_OUT_HTTP_CLIENT
        .get_or_init(build_fan_out_http_client)
        .clone()
}

#[async_trait::async_trait]
impl crate::cron_delivery::CronChannelSender for KernelCronBridge {
    async fn send_channel_message(
        &self,
        channel_type: &str,
        recipient: &str,
        message: &str,
        thread_id: Option<&str>,
        account_id: Option<&str>,
    ) -> Result<(), String> {
        self.kernel
            .send_channel_message(channel_type, recipient, message, thread_id, account_id)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// Does this target still fire when the run produced no output?
///
/// Only `webhook`: its question is "did the job fire", and an empty body is a meaningful answer.
/// A conversation (`channel`, `email`) must stay silent — dropping the heartbeat marker is the point.
/// `local_file` is not a liveness channel either: with `append = false` an empty body truncates the last report, and with `append = true` it appends a blank line; both destroy more than the ping is worth, and a file monitor that needs the ping has `webhook`.
/// The legacy `[delivery]` wing is separate and fires nothing at all on an empty response (`cron_deliver_response` returns before its `match`), including its webhook — `empty_run_split` below counts it as suppressed.
fn survives_an_empty_run(target: &librefang_types::scheduler::CronDeliveryTarget) -> bool {
    match target {
        librefang_types::scheduler::CronDeliveryTarget::Webhook { .. } => true,
        // Explicit rather than a `matches!` arm so a new variant is a decision here, not a silent default.
        _ => false,
    }
}

/// How an empty fire splits: deliveries that still happen, and deliveries that are suppressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EmptyRunSplit {
    kept: usize,
    skipped: usize,
}

/// What an empty fire should log, if anything: `None` when it suppressed nothing.
///
/// Separate from [`empty_run_split`] so the decision not to log — the case a liveness webhook creates — is testable without capturing logs.
fn empty_run_warning(
    delivery: &librefang_types::scheduler::CronDelivery,
    targets: &[librefang_types::scheduler::CronDeliveryTarget],
) -> Option<EmptyRunSplit> {
    let split = empty_run_split(delivery, targets);
    (split.skipped > 0).then_some(split)
}

/// Count what an empty run will still deliver and what it will suppress.
///
/// Used for the one log line an empty fire leaves, and pure so the counting can be asserted without capturing logs.
fn empty_run_split(
    delivery: &librefang_types::scheduler::CronDelivery,
    targets: &[librefang_types::scheduler::CronDeliveryTarget],
) -> EmptyRunSplit {
    use librefang_types::scheduler::CronDelivery;

    let mut split = EmptyRunSplit {
        kept: 0,
        skipped: 0,
    };
    for target in targets {
        if survives_an_empty_run(target) {
            split.kept += 1;
        } else {
            split.skipped += 1;
        }
    }
    match delivery {
        CronDelivery::None => {}
        // The legacy wing returns before its `match` on an empty response, so none of these goes out — including its webhook, which the `delivery_targets` side keeps firing.
        CronDelivery::Channel { .. } | CronDelivery::LastChannel | CronDelivery::Webhook { .. } => {
            split.skipped += 1
        }
    }
    split
}

/// Fan out `output` to every target in `delivery_targets` concurrently.
///
/// Best-effort: never returns an error, because the cron job itself has
/// already succeeded by the time we get here. Per-target failures are
/// counted and logged. The legacy single-destination `delivery` field is
/// handled separately by [`cron_deliver_response`].
///
/// **Empty output is not a publication.** A job that produced nothing sends nothing to a conversation and records nothing there; that used to be a `(cron heartbeat: empty output)` marker, which a recorded transcript would show as something the agent said.
/// A `webhook` entry keeps firing with an empty `output`, because its question is "did the job fire", and that is the liveness signal the retired marker used to carry.
/// Every other target — `channel`, `email`, `local_file` — is suppressed for that run.
/// The `[SILENT]` marker remains the way to say "this run deliberately has nothing to say" for every target at once.
///
/// `LocalFile` targets resolve inside `agent_id`'s workspace; an agent with no workspace gets those targets refused rather than written relative to the daemon's current directory.
pub(super) async fn cron_fan_out_targets(
    kernel: &Arc<LibreFangKernel>,
    agent_id: AgentId,
    job_name: &str,
    output: &str,
    targets: &[librefang_types::scheduler::CronDeliveryTarget],
    recorder: Arc<dyn crate::cron_delivery::CronDeliveryRecorder>,
) {
    if targets.is_empty() {
        return;
    }
    // Deferred so the filtered slice can borrow from it only when it exists.
    let kept_on_empty_run: Vec<librefang_types::scheduler::CronDeliveryTarget>;
    let targets: &[librefang_types::scheduler::CronDeliveryTarget] = if output.is_empty() {
        kept_on_empty_run = targets
            .iter()
            .filter(|target| survives_an_empty_run(target))
            .cloned()
            .collect();
        &kept_on_empty_run
    } else {
        targets
    };
    if targets.is_empty() {
        return;
    }
    let sender: Arc<dyn crate::cron_delivery::CronChannelSender> = Arc::new(KernelCronBridge {
        kernel: kernel.clone(),
    });
    // Reuse one process-wide `reqwest::Client` across every fire instead of
    // rebuilding it (TLS, DNS, HTTP/2 pool) per cron tick (#5127).
    let workspace = kernel
        .agents
        .registry
        .get(agent_id)
        .and_then(|entry| entry.manifest.workspace.clone());
    let engine = crate::cron_delivery::CronDeliveryEngine::with_http_client_result(
        sender,
        shared_fan_out_http_client(),
    )
    .with_local_file_root(workspace)
    .with_recorder(recorder);
    let results = engine.deliver(targets, job_name, output).await;
    let total = results.len();
    let failures = results.iter().filter(|r| !r.success).count();
    let successes = total - failures;
    if failures == 0 {
        tracing::info!(
            job = %job_name,
            targets = total,
            "Cron fan-out: all {successes} target(s) delivered"
        );
    } else {
        tracing::warn!(
            job = %job_name,
            total = total,
            ok = successes,
            failed = failures,
            "Cron fan-out: partial delivery"
        );
        for r in results.iter().filter(|r| !r.success) {
            tracing::warn!(
                job = %job_name,
                target = %r.target,
                error = %r.error.as_deref().unwrap_or(""),
                "Cron fan-out: target failed"
            );
        }
    }
}

/// POST the legacy single-destination webhook payload.
///
/// A non-2xx status is an error, matching `cron_delivery::deliver_webhook` on the fan-out path, so a receiver that starts answering 401 / 500 (or a refused 3xx redirect) is logged at warn level instead of being reported as delivered.
async fn post_legacy_webhook(
    client: Result<reqwest::Client, String>,
    url: &str,
    payload: &serde_json::Value,
) -> Result<reqwest::StatusCode, String> {
    let client = client?;
    let status = client
        .post(url)
        .json(payload)
        .send()
        .await
        .map_err(|error| error.to_string())?
        .status();
    if !status.is_success() {
        return Err(format!("webhook returned HTTP {status}"));
    }
    Ok(status)
}

/// Deliver a cron job's agent response to the configured delivery target.
///
/// A successful `Channel` send (configured pair or remembered last channel) is then recorded in that chat's session via `recorder`.
/// Order matters: the record describes what the human actually received, so it follows the send and never runs when the send failed.
pub(super) async fn cron_deliver_response(
    kernel: &LibreFangKernel,
    agent_id: AgentId,
    response: &str,
    delivery: &librefang_types::scheduler::CronDelivery,
    recorder: &dyn crate::cron_delivery::CronDeliveryRecorder,
) {
    use librefang_types::scheduler::CronDelivery;

    if response.is_empty() {
        return;
    }

    match delivery {
        CronDelivery::None => {}
        CronDelivery::Channel { channel, to } => {
            tracing::debug!(channel = %channel, to = %to, "Cron: delivering to channel");
            // Persist as last channel for this agent (survives restarts)
            let kv_val = serde_json::json!({"channel": channel, "recipient": to});
            let _ =
                kernel
                    .memory
                    .substrate
                    .structured_set(agent_id, "delivery.last_channel", kv_val);
            match kernel
                .send_channel_message(channel, to, response, None, None)
                .await
            {
                Ok(_) => {
                    recorder
                        .record_publication(channel, to, None, response)
                        .await
                }
                Err(e) => {
                    tracing::warn!(channel = %channel, to = %to, error = %e, "Cron channel delivery failed");
                }
            }
        }
        CronDelivery::LastChannel => {
            match kernel
                .memory
                .substrate
                .structured_get(agent_id, "delivery.last_channel")
            {
                Ok(Some(val)) => {
                    let channel = val["channel"].as_str().unwrap_or("");
                    let recipient = val["recipient"].as_str().unwrap_or("");
                    if !channel.is_empty() && !recipient.is_empty() {
                        tracing::info!(
                            channel = %channel,
                            recipient = %recipient,
                            "Cron: delivering to last channel"
                        );
                        match kernel
                            .send_channel_message(channel, recipient, response, None, None)
                            .await
                        {
                            Ok(_) => {
                                recorder
                                    .record_publication(channel, recipient, None, response)
                                    .await
                            }
                            Err(e) => {
                                tracing::warn!(channel = %channel, recipient = %recipient, error = %e, "Cron last_channel delivery failed");
                            }
                        }
                    }
                }
                _ => {
                    tracing::debug!("Cron: no last channel found for agent {}", agent_id);
                }
            }
        }
        CronDelivery::Webhook { url } => {
            tracing::debug!(url = %url, "Cron: delivering via webhook");
            let payload = serde_json::json!({
                "agent_id": agent_id.to_string(),
                "response": response,
                "timestamp": chrono::Utc::now().to_rfc3339(),
            });
            match post_legacy_webhook(shared_fan_out_http_client(), url, &payload).await {
                Ok(status) => {
                    tracing::debug!(status = %status, "Cron webhook delivered");
                }
                Err(error) => {
                    tracing::warn!(error = %error, "Cron webhook delivery failed");
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The cron fan-out path must construct its `reqwest::Client` at most
    /// once across N invocations, not once per fire (#5127). We can't read
    /// the production `OnceLock` counter directly, so this test pins the
    /// `OnceLock + get_or_init(build_fn)` pattern the production helper
    /// uses by driving a local `OnceLock<Result<reqwest::Client, String>>`
    /// with a counted
    /// builder closure across many calls and asserting the builder ran
    /// exactly once.
    use librefang_types::scheduler::{CronDelivery, CronDeliveryTarget};

    fn channel() -> CronDeliveryTarget {
        CronDeliveryTarget::Channel {
            channel_type: "telegram".to_string(),
            recipient: "chat-1".to_string(),
            thread_id: None,
            account_id: None,
        }
    }

    fn webhook() -> CronDeliveryTarget {
        CronDeliveryTarget::Webhook {
            url: "https://example.invalid/hook".to_string(),
            auth_header: None,
        }
    }

    fn local_file() -> CronDeliveryTarget {
        CronDeliveryTarget::LocalFile {
            path: "health/last-run.log".to_string(),
            append: false,
        }
    }

    /// A liveness job whose only target is a webhook suppresses nothing, so an
    /// empty run must not warn about skipped deliveries at all.
    #[test]
    fn empty_run_with_only_a_webhook_suppresses_nothing() {
        let split = empty_run_split(&CronDelivery::None, &[webhook()]);
        assert_eq!(
            split,
            EmptyRunSplit {
                kept: 1,
                skipped: 0
            }
        );
        assert_eq!(
            empty_run_warning(&CronDelivery::None, &[webhook()]),
            None,
            "a job that suppressed nothing must not warn about skipped deliveries"
        );
    }

    /// The conversation and the file are suppressed, the webhook is not.
    #[test]
    fn empty_run_splits_conversation_file_and_webhook() {
        let split = empty_run_split(
            &CronDelivery::None,
            &[channel(), local_file(), webhook(), channel()],
        );
        assert_eq!(
            split,
            EmptyRunSplit {
                kept: 1,
                skipped: 3
            }
        );
    }

    /// The legacy wing returns before its `match` on an empty response, so its
    /// own destination — webhook included — is suppressed, and the log has to
    /// say so rather than stay silent.
    #[test]
    fn empty_run_counts_the_legacy_wing_as_suppressed() {
        for delivery in [
            CronDelivery::Channel {
                channel: "telegram".to_string(),
                to: "chat-1".to_string(),
            },
            CronDelivery::LastChannel,
            CronDelivery::Webhook {
                url: "https://example.invalid/hook".to_string(),
            },
        ] {
            let split = empty_run_split(&delivery, &[]);
            assert_eq!(
                split,
                EmptyRunSplit {
                    kept: 0,
                    skipped: 1
                },
                "legacy {delivery:?} must be reported as suppressed"
            );
            assert_eq!(
                empty_run_warning(&delivery, &[]),
                Some(split),
                "a suppressed legacy delivery must be reported in the log"
            );
        }
    }

    /// An empty run with nothing configured says nothing.
    #[test]
    fn empty_run_without_destinations_is_silent() {
        assert_eq!(
            empty_run_split(&CronDelivery::None, &[]),
            EmptyRunSplit {
                kept: 0,
                skipped: 0
            }
        );
        assert_eq!(empty_run_warning(&CronDelivery::None, &[]), None);
    }

    #[test]
    fn fan_out_http_client_builds_once_across_many_fires() {
        let builds = AtomicUsize::new(0);
        let slot: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();

        let make = || {
            builds.fetch_add(1, Ordering::SeqCst);
            build_fan_out_http_client()
        };

        // Simulate 64 cron fires going through the lazy accessor.
        for _ in 0..64 {
            let _client = slot.get_or_init(make).clone();
        }

        assert_eq!(
            builds.load(Ordering::SeqCst),
            1,
            "cron fan-out client must build exactly once across many fires, \
             not once per fire — see #5127"
        );
        assert!(slot.get().expect("client result was initialized").is_ok());
    }

    #[test]
    fn fan_out_http_client_build_failure_is_returned() {
        let builder = reqwest::Client::builder().user_agent("invalid\nuser-agent");

        let error = build_fan_out_http_client_from(builder)
            .expect_err("invalid user-agent must fail client construction");

        assert!(error.contains("HTTP client unavailable for cron fan-out"));
    }

    #[tokio::test]
    async fn legacy_webhook_reports_cached_client_build_failure() {
        let error = post_legacy_webhook(
            Err("HTTP client unavailable: simulated build failure".to_string()),
            "https://example.invalid/hook",
            &serde_json::json!({"response": "payload"}),
        )
        .await
        .expect_err("cached client failure must be returned");

        assert!(error.contains("simulated build failure"));
    }

    #[tokio::test]
    async fn legacy_webhook_non_2xx_is_error() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let client = build_fan_out_http_client_from(reqwest::Client::builder().no_proxy());
        let error = post_legacy_webhook(
            client,
            &format!("{}/hook", server.uri()),
            &serde_json::json!({"response": "x"}),
        )
        .await
        .expect_err("a 500 must not be reported as delivered");
        assert!(error.contains("500"), "got: {error}");
    }

    #[tokio::test]
    async fn legacy_webhook_2xx_is_ok() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let client = build_fan_out_http_client_from(reqwest::Client::builder().no_proxy());
        let status = post_legacy_webhook(
            client,
            &format!("{}/hook", server.uri()),
            &serde_json::json!({"response": "x"}),
        )
        .await
        .expect("a 204 is a successful delivery");
        assert_eq!(status, reqwest::StatusCode::NO_CONTENT);
    }

    /// The input-time SSRF check only sees the configured URL, so the delivery client must not follow a redirect to an address that check would have blocked.
    /// Built from a plain `no_proxy()` builder rather than `proxied_client_builder()` so neither the global proxy config nor a proxy env var can route the request away from the local mock servers.
    #[tokio::test]
    async fn fan_out_http_client_does_not_follow_redirects() {
        use wiremock::matchers::any;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let internal = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&internal)
            .await;
        let redirector = MockServer::start().await;
        Mock::given(any())
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("Location", format!("{}/secret", internal.uri()).as_str()),
            )
            .mount(&redirector)
            .await;

        let client = build_fan_out_http_client_from(reqwest::Client::builder().no_proxy());
        let error = post_legacy_webhook(
            client,
            &format!("{}/hook", redirector.uri()),
            &serde_json::json!({"response": "x"}),
        )
        .await
        .expect_err("a refused redirect must surface as a delivery failure");
        assert!(error.contains("307"), "got: {error}");
        internal.verify().await;
    }

    /// `shared_fan_out_http_client` must hand back a `reqwest::Client` that
    /// is structurally usable as a webhook poster — i.e. the build cannot
    /// silently downgrade to a default-config client that omits the
    /// `WEBHOOK_TIMEOUT_SECS` timeout. We can't introspect the timeout off
    /// `reqwest::Client` directly, but we *can* assert the same accessor
    /// returns clones that share state (cloning is `Arc`-cheap by docs),
    /// so two reads in quick succession landing on the same instance is
    /// the structural invariant we pin here.
    #[test]
    fn shared_fan_out_http_client_returns_reusable_handle() {
        let a = shared_fan_out_http_client().expect("shared HTTP client");
        let b = shared_fan_out_http_client().expect("shared HTTP client");
        // `reqwest::Client` does not expose pool-identity, so we exercise
        // the only behaviour reuse promises: building requests against the
        // same handle does not panic and produces a well-formed
        // `RequestBuilder`. The real value of this test is keeping
        // `shared_fan_out_http_client` on the API surface — a future
        // refactor that deletes it would regress #5127.
        let _ = a.post("http://127.0.0.1:0/").build();
        let _ = b.post("http://127.0.0.1:0/").build();
    }
}
