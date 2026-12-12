//! Multi-destination cron output delivery.
//!
//! A single [`CronJob`](librefang_types::scheduler::CronJob) may declare
//! zero or more [`CronDeliveryTarget`]s on its `delivery_targets` field.
//! After the job fires and produces output, the [`CronDeliveryEngine`] fans
//! out the same payload to every target concurrently. Failures in one
//! target do not abort delivery to the others — every target's outcome is
//! returned in a [`DeliveryResult`].
//!
//! The legacy single-destination `delivery` field on `CronJob` is left
//! untouched and still handled by `cron_deliver_response` in `kernel/mod.rs`.
//! The fan-out engine runs *in addition* to legacy delivery.

use async_trait::async_trait;
use futures::future::join_all;
use librefang_types::scheduler::CronDeliveryTarget;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, warn};

/// Webhook HTTP timeout. Matches the legacy single-target cron webhook
/// delivery in `cron_deliver_response`.
const WEBHOOK_TIMEOUT_SECS: u64 = 30;

/// Per-target wall-clock timeout for fan-out delivery. Slow targets must
/// not block the others — `join_all` waits for the longest future, so each
/// `deliver_one` call is wrapped in `tokio::time::timeout` to bound how
/// long any single target can stall the overall fan-out.
const PER_TARGET_TIMEOUT_SECS: u64 = 60;

/// Wall clock the delivery path will spend on the *publication record* before giving it up, for the whole pass rather than per target.
///
/// The record's cost is waiting for the locks of a turn that is in flight on the same agent or session, and no constant bounds such a turn: `message_timeout_secs` is an inactivity timeout for CLI drivers, the HTTP drivers bound one request each, and a turn is many requests plus tools.
/// So this is not derived from any turn bound, because there is none to derive from.
/// It is a deliberate cap on how long a fire — and an HTTP caller of `/api/schedules/{id}/run` — will wait for a busy chat, after which the publication is simply not recorded and a `warn!` names it.
/// That trade is the whole design: the message reached the human, the record is an annotation, and an annotation must not hold a scheduler lane for minutes.
const RECORD_BUDGET_SECS: u64 = 60;

/// The budget for one record pass, see [`RECORD_BUDGET_SECS`].
pub(crate) fn record_budget() -> Duration {
    Duration::from_secs(RECORD_BUDGET_SECS)
}

/// Record one publication, giving up after `budget`. Returns `false` on timeout.
///
/// One implementation for both wings: each passes whatever is left of the fire's record deadline, so the two wings spend one budget between them rather than one each.
/// `false` means "not recorded" — never an error, because the message itself is already out, and a spent budget is decided here rather than left to whether `timeout(0, …)` happens to see the first poll, so both wings agree that an expired budget records nothing.
pub(crate) async fn record_with_budget(
    recorder: &dyn CronDeliveryRecorder,
    channel_type: &str,
    recipient: &str,
    account_id: Option<&str>,
    body: &str,
    budget: Duration,
) -> bool {
    if budget.is_zero() {
        return false;
    }
    tokio::time::timeout(
        budget,
        recorder.record_publication(channel_type, recipient, account_id, body),
    )
    .await
    .is_ok()
}

/// Per-target delivery outcome returned by [`CronDeliveryEngine::deliver`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryResult {
    /// Human-readable target description (`"channel:telegram -> chat_123"`,
    /// `"webhook:https://..."`, `"file:/tmp/out.log"`, `"email:alice@x"`).
    pub target: String,
    /// Whether delivery succeeded.
    pub success: bool,
    /// Error message if `success` is `false`.
    pub error: Option<String>,
}

impl DeliveryResult {
    fn ok(target: String) -> Self {
        Self {
            target,
            success: true,
            error: None,
        }
    }

    fn err(target: String, msg: String) -> Self {
        Self {
            target,
            success: false,
            error: Some(msg),
        }
    }
}

/// Minimal channel-send abstraction the fan-out engine depends on.
///
/// Defined locally instead of reusing `librefang_channels::bridge::
/// ChannelBridgeHandle` because the bridge trait is keyed by `AgentId` and
/// does not expose a `(channel_type, recipient, message)` send. The kernel
/// implements this with a thin shim over `LibreFangKernel::send_channel_message`;
/// tests provide a mock.
#[async_trait]
pub trait CronChannelSender: Send + Sync {
    /// Deliver `message` via the channel adapter named `channel_type` to
    /// `recipient`. `thread_id` selects an in-channel thread/topic when the
    /// adapter supports it; `account_id` disambiguates between multiple
    /// configured accounts of the same channel (via the
    /// `<channel>:<account_id>` adapter-key suffix). Returns
    /// `Err(human_readable_reason)` on failure.
    async fn send_channel_message(
        &self,
        channel_type: &str,
        recipient: &str,
        message: &str,
        thread_id: Option<&str>,
        account_id: Option<&str>,
    ) -> Result<(), String>;
}

/// Records a successful channel publication in the target conversation's
/// session, so the next turn in that chat knows what was sent.
///
/// Kept as a trait — like [`CronChannelSender`] — so the recording path can be
/// asserted from this module's unit tests without booting a kernel or a channel
/// adapter.
#[async_trait]
pub trait CronDeliveryRecorder: Send + Sync {
    /// `channel_type` is the adapter key the send used (`"telegram"`, or a sidecar instance name such as `"bot-a"`); `account_id` the account it went out through; `body` is the exact text handed to [`CronChannelSender::send_channel_message`].
    ///
    /// Called only for a `Channel` target whose send returned `Ok`, after the send.
    /// Implementations are best-effort: a failure here must never make the caller report the delivery as failed.
    ///
    /// `thread_id` is not a parameter: a thread takes no part in the session scope (same as inbound dispatch), so the record lands in the chat's session and one record covers every topic of that chat.
    async fn record_publication(
        &self,
        channel_type: &str,
        recipient: &str,
        account_id: Option<&str>,
        body: &str,
    );
}

/// Fan-out delivery engine for cron job output.
///
/// Holds a reference to a [`CronChannelSender`] (for adapter-based delivery)
/// and a shared HTTP client (for webhook delivery). Constructed once per
/// fan-out invocation; stateless across firings.
pub struct CronDeliveryEngine {
    /// Sender used to invoke channel adapters (Telegram, Slack, Email, ...).
    channel_sender: Arc<dyn CronChannelSender>,
    /// Shared HTTP client for webhook delivery, or the construction error
    /// that webhook targets should report without blocking other targets.
    http: Result<reqwest::Client, String>,
    /// Directory that `LocalFile` target paths resolve against: the owning agent's workspace.
    /// `None` means the job has no resolvable workspace, and every `LocalFile` target is refused rather than written relative to the daemon's current directory.
    local_file_root: Option<PathBuf>,
    /// Optional sink that writes a successful channel publication into the
    /// conversation's session. `None` (the historical behaviour, and every
    /// unit test that does not care) leaves delivery byte-identical.
    recorder: Option<Arc<dyn CronDeliveryRecorder>>,
    /// Wall clock allowed for the record pass of one fire; [`RECORD_BUDGET_SECS`] by default, and the remaining slice of that budget when the caller already spent part of it on the legacy wing or a test shortened it.
    record_timeout: Duration,
}

impl CronDeliveryEngine {
    /// Build a new engine using the given channel sender and a fresh
    /// `reqwest::Client`. A construction failure is retained and reported
    /// by webhook targets. Channel, file, and email targets remain usable.
    ///
    /// The client does not follow redirects; see the SECURITY note on `deliver_webhook`.
    pub fn new(channel_sender: Arc<dyn CronChannelSender>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(WEBHOOK_TIMEOUT_SECS))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| format!("HTTP client unavailable: {error}"));
        Self::with_http_client_result(channel_sender, http)
    }

    /// Build a new engine with an explicit HTTP client — used by tests.
    pub fn with_http_client(
        channel_sender: Arc<dyn CronChannelSender>,
        http: reqwest::Client,
    ) -> Self {
        Self::with_http_client_result(channel_sender, Ok(http))
    }

    /// Build an engine from a cached HTTP-client construction result.
    ///
    /// The kernel uses this to cache both successful construction and a
    /// failure without panicking from its process-wide lazy initializer.
    pub(crate) fn with_http_client_result(
        channel_sender: Arc<dyn CronChannelSender>,
        http: Result<reqwest::Client, String>,
    ) -> Self {
        Self {
            channel_sender,
            http,
            local_file_root: None,
            recorder: None,
            record_timeout: Duration::from_secs(RECORD_BUDGET_SECS),
        }
    }

    /// Record successful channel publications into the target conversation's
    /// session via `recorder`.
    ///
    /// Without this the text reaches the human but no trace of it survives in
    /// the chat's history, so the next agent turn in that conversation has no
    /// idea what was published from it — the same gap the `channel_send`
    /// mirror (#4824) closed for in-turn sends.
    pub fn with_recorder(mut self, recorder: Arc<dyn CronDeliveryRecorder>) -> Self {
        self.recorder = Some(recorder);
        self
    }

    /// Set the record budget for this pass.
    ///
    /// The kernel passes what is left of the fire-wide deadline, so a job with both a legacy `[delivery]` and `delivery_targets` spends one budget across the two wings rather than one each; tests shorten it instead of waiting for the real one.
    pub(crate) fn with_record_budget(mut self, budget: Duration) -> Self {
        self.record_timeout = budget;
        self
    }

    /// Resolve `LocalFile` targets against `root` (the owning agent's workspace).
    ///
    /// Without a root every `LocalFile` target fails, because the documented contract is a workspace-relative path and there is no other directory it may safely land in.
    pub fn with_local_file_root(mut self, root: Option<PathBuf>) -> Self {
        self.local_file_root = root;
        self
    }

    /// Deliver `output` to every target concurrently.
    ///
    /// Returns a `Vec<DeliveryResult>` with one entry per target in the same
    /// order as the input slice. One target failing does not short-circuit
    /// the others — the job already succeeded, delivery is best-effort.
    /// Each target is also bounded by [`PER_TARGET_TIMEOUT_SECS`] so a slow
    /// adapter or a hung HTTP socket cannot stretch the whole fan-out
    /// indefinitely; a timed-out target is reported as a failure with an
    /// explicit "delivery timed out" error.
    ///
    /// Once every send has settled, each successful `Channel` target is recorded through [`Self::with_recorder`]'s sink — after the wire, never instead of it, and never changing a [`DeliveryResult`].
    pub async fn deliver(
        &self,
        targets: &[CronDeliveryTarget],
        job_name: &str,
        output: &str,
    ) -> Vec<DeliveryResult> {
        if targets.is_empty() {
            return Vec::new();
        }
        let timeout = Duration::from_secs(PER_TARGET_TIMEOUT_SECS);
        let futures = targets.iter().map(|t| {
            let desc = describe_target(t);
            let fut = self.deliver_one(t, job_name, output);
            async move {
                match tokio::time::timeout(timeout, fut).await {
                    Ok(res) => res,
                    Err(_) => {
                        warn!(
                            target = %desc,
                            timeout_secs = PER_TARGET_TIMEOUT_SECS,
                            "Cron fan-out: target timed out"
                        );
                        DeliveryResult::err(
                            desc,
                            format!("delivery timed out after {PER_TARGET_TIMEOUT_SECS}s"),
                        )
                    }
                }
            }
        });
        let results = join_all(futures).await;

        // Record what was actually published — the tail of the fan-out, not `deliver_one`, for three reasons.
        // First, it is one sequential pass, so a duplicated target key cannot race another `deliver_one` into writing the same publication twice.
        // Second, the target variant is checked here, so `Email` (an address, not a conversation) and the machine destinations can never be recorded even though they go through `send_channel_message` too.
        // Third, the sends and their `DeliveryResult`s stay byte-identical: a problem with the record only produces a `warn!`.
        if let Some(recorder) = self.recorder.as_deref() {
            let mut recorded: HashSet<(&str, &str, Option<&str>)> = HashSet::new();
            let record_deadline = tokio::time::Instant::now() + self.record_timeout;
            for (attempt, (target, result)) in targets.iter().zip(results.iter()).enumerate() {
                if !result.success {
                    continue;
                }
                let CronDeliveryTarget::Channel {
                    channel_type,
                    recipient,
                    account_id,
                    ..
                } = target
                else {
                    continue;
                };
                let key = (
                    channel_type.as_str(),
                    recipient.as_str(),
                    account_id.as_deref(),
                );
                // Two entries for the same conversation are one publication as far as the transcript is concerned: the human sees two identical messages, and a second identical record would only teach the next turn that the job said it twice.
                // `thread_id` is deliberately not part of the key: a thread does not take part in the session id either (same as inbound dispatch), so two topics of one chat still land in one session and one record describes them.
                // The *sends* are still both made; collapsing them is a configuration-semantics change, not this one.
                if !recorded.insert(key) {
                    warn!(
                        target = %result.target,
                        "Cron fan-out: duplicate channel target; recording once"
                    );
                    continue;
                }
                // One deadline for the whole pass, not one per target: N targets must not multiply the time a fire — or an HTTP caller of a manual run — spends waiting for a busy chat.
                let remaining =
                    record_deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    let unrecorded = targets[attempt..]
                        .iter()
                        .filter(|target| matches!(target, CronDeliveryTarget::Channel { .. }))
                        .count();
                    warn!(
                        target = %result.target,
                        unrecorded,
                        "Cron fan-out: the record budget for this delivery was spent; the remaining conversations are not recorded (the messages themselves were delivered)"
                    );
                    break;
                }
                if !record_with_budget(
                    recorder,
                    channel_type,
                    recipient,
                    account_id.as_deref(),
                    output,
                    remaining,
                )
                .await
                {
                    warn!(
                        target = %result.target,
                        budget = ?self.record_timeout,
                        "Cron fan-out: recording the delivery in the conversation session ran out of budget (the message itself was delivered)"
                    );
                }
            }
        }

        results
    }

    /// Deliver to a single target. Never panics.
    async fn deliver_one(
        &self,
        target: &CronDeliveryTarget,
        job_name: &str,
        output: &str,
    ) -> DeliveryResult {
        match target {
            CronDeliveryTarget::Channel {
                channel_type,
                recipient,
                thread_id,
                account_id,
            } => {
                let desc = describe_target(target);
                match self
                    .channel_sender
                    .send_channel_message(
                        channel_type,
                        recipient,
                        output,
                        thread_id.as_deref(),
                        account_id.as_deref(),
                    )
                    .await
                {
                    Ok(()) => {
                        debug!(target = %desc, "Cron fan-out: channel delivery ok");
                        DeliveryResult::ok(desc)
                    }
                    Err(e) => {
                        warn!(target = %desc, error = %e, "Cron fan-out: channel delivery failed");
                        DeliveryResult::err(desc, e)
                    }
                }
            }
            CronDeliveryTarget::Webhook { url, auth_header } => {
                let desc = format!("webhook:{url}");
                let http = match &self.http {
                    Ok(http) => http,
                    Err(error) => {
                        warn!(target = %desc, error = %error, "Cron fan-out: webhook delivery failed");
                        return DeliveryResult::err(desc, error.clone());
                    }
                };
                match deliver_webhook(http, url, auth_header.as_deref(), job_name, output).await {
                    Ok(()) => {
                        debug!(target = %desc, "Cron fan-out: webhook delivery ok");
                        DeliveryResult::ok(desc)
                    }
                    Err(e) => {
                        warn!(target = %desc, error = %e, "Cron fan-out: webhook delivery failed");
                        DeliveryResult::err(desc, e)
                    }
                }
            }
            CronDeliveryTarget::LocalFile { path, append } => {
                let desc = format!("file:{path}");
                let written = match self.local_file_root.as_deref() {
                    Some(root) => deliver_local_file(root, Path::new(path), *append, output).await,
                    None => Err(
                        "local_file target refused: the owning agent has no workspace to resolve it against"
                            .to_string(),
                    ),
                };
                match written {
                    Ok(()) => {
                        debug!(target = %desc, "Cron fan-out: file write ok");
                        DeliveryResult::ok(desc)
                    }
                    Err(e) => {
                        warn!(target = %desc, error = %e, "Cron fan-out: file write failed");
                        DeliveryResult::err(desc, e)
                    }
                }
            }
            CronDeliveryTarget::Email {
                to,
                subject_template,
            } => {
                let desc = format!("email:{to}");
                let subject = render_subject(subject_template.as_deref(), job_name);
                // TODO(#3102): the existing email channel adapter takes
                // `(channel_type, recipient, message)` only — it does not
                // expose a dedicated `subject` parameter on the trait. As
                // a stop-gap we prepend the rendered subject as the first
                // line of the body so the recipient sees it; adapters that
                // already extract a leading `Subject:` header line will
                // surface it as the real RFC 5322 subject. Otherwise the
                // subject lands inside the body. A follow-up PR should add
                // a typed `subject` parameter to the email adapter and
                // route it through here so it lands in the actual headers.
                let body = format!("{subject}\n\n{output}");
                match self
                    .channel_sender
                    .send_channel_message("email", to, &body, None, None)
                    .await
                {
                    Ok(()) => {
                        debug!(target = %desc, "Cron fan-out: email delivery ok");
                        DeliveryResult::ok(desc)
                    }
                    Err(e) => {
                        warn!(target = %desc, error = %e, "Cron fan-out: email delivery failed");
                        DeliveryResult::err(desc, e)
                    }
                }
            }
        }
    }
}

/// Stable, log-friendly description of a delivery target. Mirrors the
/// `target` field on `DeliveryResult` so timeout fallbacks and successful
/// deliveries report the same identifier in logs / API responses.
fn describe_target(target: &CronDeliveryTarget) -> String {
    match target {
        CronDeliveryTarget::Channel {
            channel_type,
            recipient,
            thread_id,
            account_id,
        } => {
            let mut s = format!("channel:{channel_type} -> {recipient}");
            if let Some(t) = thread_id.as_deref() {
                if !t.is_empty() {
                    s.push_str(&format!(" (thread={t})"));
                }
            }
            if let Some(a) = account_id.as_deref() {
                if !a.is_empty() {
                    s.push_str(&format!(" [account={a}]"));
                }
            }
            s
        }
        CronDeliveryTarget::Webhook { url, .. } => format!("webhook:{url}"),
        CronDeliveryTarget::LocalFile { path, .. } => format!("file:{path}"),
        CronDeliveryTarget::Email { to, .. } => format!("email:{to}"),
    }
}

/// Render an email subject from an optional template. `{job}` is the only
/// supported placeholder; everything else passes through unchanged.
fn render_subject(template: Option<&str>, job_name: &str) -> String {
    match template {
        Some(t) if !t.is_empty() => t.replace("{job}", job_name),
        _ => format!("Cron: {job_name}"),
    }
}

/// POST a JSON payload `{ job, output, timestamp }` to `url` and optionally
/// attach an `Authorization` header. Returns `Err(msg)` on non-2xx or
/// network failure.
/// SECURITY: this layer trusts the URL it is handed. The real safety net
/// against `Webhook { url: "http://169.254.169.254/..." }` (cloud metadata
/// exfiltration) and `http://127.0.0.1:4545/api/agents` (loopback pivot) lives
/// in `CronJob::validate_delivery_targets()`, which rejects untrusted input
/// before it ever reaches the scheduler. Mirroring `deliver_local_file`, the
/// runtime check that used to live here was symbolic — it never resolved DNS
/// (a documented TOCTOU we accept), so it duplicated the input-time check
/// without adding real protection, and it broke unit tests that legitimately
/// post to a `127.0.0.1:<port>` mock server via direct `engine.deliver()`.
///
/// Because the input-time check only ever sees the configured URL and never a redirect `Location`, every client handed to this function must disable redirects (`CronDeliveryEngine::new` and the kernel's shared fan-out client both do).
/// A 3xx then comes back as `webhook returned HTTP 3xx` instead of being followed to an address the validator would have rejected.
async fn deliver_webhook(
    http: &reqwest::Client,
    url: &str,
    auth_header: Option<&str>,
    job_name: &str,
    output: &str,
) -> Result<(), String> {
    let payload = serde_json::json!({
        "job": job_name,
        "output": output,
        "timestamp": chrono::Utc::now().to_rfc3339(),
    });
    let mut req = http.post(url).json(&payload);
    if let Some(auth) = auth_header {
        req = req.header("Authorization", auth);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("webhook send failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("webhook returned HTTP {status}"));
    }
    Ok(())
}

/// Append or overwrite `output` at `rel_path`, resolved inside `root`.
/// Creates missing parent directories. Returns `Err(msg)` on any I/O failure or containment violation.
///
/// SECURITY: `CronJob::validate_delivery_targets()` only checks the configured string (relative, no `..`), and jobs can be authored by an agent through `cron_create`.
/// The path is therefore re-checked here and joined onto the owning agent's workspace, never onto the daemon's current directory, so a target such as `.ssh/authorized_keys` cannot reach `$HOME` when the daemon was started from there.
/// Containment is checked on canonical paths both before and after creating parent directories, so a symlinked directory inside the workspace cannot redirect the write, and a symlink at the final path is refused.
/// A symlink swapped in between the check and the open is a TOCTOU this layer accepts.
async fn deliver_local_file(
    root: &Path,
    rel_path: &Path,
    append: bool,
    output: &str,
) -> Result<(), String> {
    if rel_path.as_os_str().is_empty()
        || rel_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(format!(
            "path rejected: must be workspace-relative with no '..' component: {}",
            rel_path.display()
        ));
    }
    let file_name = rel_path
        .file_name()
        .ok_or_else(|| format!("path rejected: no file name in {}", rel_path.display()))?
        .to_owned();
    let canonical_root = tokio::fs::canonicalize(root)
        .await
        .map_err(|e| format!("workspace {} unavailable: {e}", root.display()))?;
    let parent = match rel_path.parent() {
        Some(p) => canonical_root.join(p),
        None => canonical_root.clone(),
    };
    let ensure_inside = |dir: &Path| -> Result<(), String> {
        if dir.starts_with(&canonical_root) {
            Ok(())
        } else {
            Err(format!(
                "path rejected: {} escapes the agent workspace",
                rel_path.display()
            ))
        }
    };
    // Check the deepest existing ancestor before creating anything, so a symlinked directory cannot make `create_dir_all` build directories outside the workspace.
    let mut existing = parent.as_path();
    while tokio::fs::symlink_metadata(existing).await.is_err() {
        existing = existing
            .parent()
            .ok_or_else(|| format!("path rejected: {}", rel_path.display()))?;
    }
    let canonical_existing = tokio::fs::canonicalize(existing)
        .await
        .map_err(|e| format!("resolve parent dir failed: {e}"))?;
    ensure_inside(&canonical_existing)?;
    tokio::fs::create_dir_all(&parent)
        .await
        .map_err(|e| format!("create parent dir failed: {e}"))?;
    let canonical_parent = tokio::fs::canonicalize(&parent)
        .await
        .map_err(|e| format!("resolve parent dir failed: {e}"))?;
    ensure_inside(&canonical_parent)?;
    let path = canonical_parent.join(file_name);
    if let Ok(meta) = tokio::fs::symlink_metadata(&path).await {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "path rejected: {} is a symlink",
                rel_path.display()
            ));
        }
    }
    // The workspace root holds the agent's persisted `agent.toml`, which boot adopts as its manifest, so a cron job must not be able to rewrite its own capabilities through a delivery target.
    librefang_runtime::workspace_sandbox::deny_own_manifest_write(&path, &canonical_root)?;
    let path = path.as_path();
    if append {
        use tokio::io::AsyncWriteExt;
        let mut f = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .await
            .map_err(|e| format!("open failed: {e}"))?;
        f.write_all(output.as_bytes())
            .await
            .map_err(|e| format!("write failed: {e}"))?;
        // Newline separator between runs makes tailing nicer.
        f.write_all(b"\n")
            .await
            .map_err(|e| format!("write newline failed: {e}"))?;
    } else {
        tokio::fs::write(path, output.as_bytes())
            .await
            .map_err(|e| format!("write failed: {e}"))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Captured arguments of a single `send_channel_message` invocation.
    /// The trailing `Option<String>` slots track the new `thread_id` and
    /// `account_id` plumbing so tests can assert they round-trip from
    /// `CronDeliveryTarget::Channel` through the engine.
    type SenderCall = (String, String, String, Option<String>, Option<String>);

    /// Mock channel sender that records every call. Optionally fails for
    /// specific channel names.
    struct MockSender {
        calls: Mutex<Vec<SenderCall>>,
        fail_on_channel: Option<String>,
    }

    impl MockSender {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                fail_on_channel: None,
            })
        }

        fn failing_on(channel: &str) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                fail_on_channel: Some(channel.to_string()),
            })
        }

        fn calls(&self) -> Vec<SenderCall> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl CronChannelSender for MockSender {
        async fn send_channel_message(
            &self,
            channel_type: &str,
            recipient: &str,
            message: &str,
            thread_id: Option<&str>,
            account_id: Option<&str>,
        ) -> Result<(), String> {
            self.calls.lock().unwrap().push((
                channel_type.to_string(),
                recipient.to_string(),
                message.to_string(),
                thread_id.map(str::to_string),
                account_id.map(str::to_string),
            ));
            if let Some(ref failing) = self.fail_on_channel {
                if failing == channel_type {
                    return Err(format!("mock: forced failure on '{channel_type}'"));
                }
            }
            Ok(())
        }
    }

    fn test_engine(sender: Arc<MockSender>) -> CronDeliveryEngine {
        CronDeliveryEngine::new(sender)
    }

    /// Engine whose `LocalFile` targets resolve inside `root`, the way the kernel roots them at the owning agent's workspace.
    fn rooted_engine(sender: Arc<MockSender>, root: &Path) -> CronDeliveryEngine {
        CronDeliveryEngine::new(sender).with_local_file_root(Some(root.to_path_buf()))
    }

    fn local_file(path: &str, append: bool) -> CronDeliveryTarget {
        CronDeliveryTarget::LocalFile {
            path: path.to_string(),
            append,
        }
    }

    // -- LocalFile: overwrite ------------------------------------------------

    #[tokio::test]
    async fn localfile_overwrite_creates_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("out.txt");
        let target = local_file("out.txt", false);

        let engine = rooted_engine(MockSender::new(), tmp.path());
        let results = engine.deliver(&[target], "job-x", "hello world").await;

        assert_eq!(results.len(), 1);
        assert!(results[0].success, "error: {:?}", results[0].error);
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content, "hello world");
    }

    #[tokio::test]
    async fn localfile_overwrite_replaces_existing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("replace.txt");
        std::fs::write(&path, "OLD CONTENT").unwrap();

        let target = local_file("replace.txt", false);
        let engine = rooted_engine(MockSender::new(), tmp.path());
        let results = engine.deliver(&[target], "job-x", "NEW").await;

        assert!(results[0].success);
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content, "NEW");
    }

    // -- LocalFile: append ---------------------------------------------------

    #[tokio::test]
    async fn localfile_append_adds_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("log.txt");
        let target = local_file("log.txt", true);
        let engine = rooted_engine(MockSender::new(), tmp.path());

        engine
            .deliver(std::slice::from_ref(&target), "job", "first")
            .await;
        engine.deliver(&[target], "job", "second").await;

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(
            content.contains("first") && content.contains("second"),
            "expected both lines in appended file, got: {content:?}"
        );
    }

    #[tokio::test]
    async fn localfile_creates_missing_parent_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested/deep/out.log");
        let target = local_file("nested/deep/out.log", true);
        let engine = rooted_engine(MockSender::new(), tmp.path());
        let results = engine.deliver(&[target], "job", "payload").await;

        assert!(results[0].success, "error: {:?}", results[0].error);
        assert!(path.exists(), "nested file should have been created");
    }

    // -- LocalFile: workspace containment ------------------------------------

    /// A relative path must land inside the agent workspace, never relative to the daemon's current directory.
    #[tokio::test]
    async fn localfile_relative_path_resolves_inside_workspace_root() {
        let tmp = tempfile::tempdir().unwrap();
        let name = format!("cron-root-check-{}.txt", uuid::Uuid::new_v4());
        let engine = rooted_engine(MockSender::new(), tmp.path());
        let results = engine
            .deliver(&[local_file(&name, false)], "job", "payload")
            .await;

        assert!(results[0].success, "error: {:?}", results[0].error);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join(&name)).unwrap(),
            "payload"
        );
        assert!(
            !std::env::current_dir().unwrap().join(&name).exists(),
            "file must not be written relative to the process CWD"
        );
    }

    #[tokio::test]
    async fn localfile_without_workspace_root_is_refused() {
        let name = format!("cron-no-root-{}.txt", uuid::Uuid::new_v4());
        let engine = test_engine(MockSender::new());
        let results = engine
            .deliver(&[local_file(&name, true)], "job", "payload")
            .await;

        assert!(!results[0].success);
        assert!(!std::env::current_dir().unwrap().join(&name).exists());
    }

    #[tokio::test]
    async fn localfile_absolute_and_traversal_paths_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let abs = outside.path().join("abs.txt");
        let engine = rooted_engine(MockSender::new(), tmp.path());
        let targets = vec![
            local_file(&abs.to_string_lossy(), false),
            local_file("../escape.txt", false),
        ];
        let results = engine.deliver(&targets, "job", "payload").await;

        assert!(results.iter().all(|r| !r.success), "{results:?}");
        assert!(!abs.exists());
        assert!(!tmp.path().parent().unwrap().join("escape.txt").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn localfile_symlinked_dir_cannot_escape_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("link")).unwrap();
        let engine = rooted_engine(MockSender::new(), tmp.path());
        let targets = vec![
            local_file("link/authorized_keys", true),
            local_file("link/new/dir/out.txt", true),
        ];
        let results = engine.deliver(&targets, "job", "payload").await;

        assert!(results.iter().all(|r| !r.success), "{results:?}");
        assert!(!outside.path().join("authorized_keys").exists());
        assert!(
            !outside.path().join("new").exists(),
            "no directory may be created outside the workspace"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn localfile_symlinked_file_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        std::os::unix::fs::symlink(&victim, tmp.path().join("out.txt")).unwrap();
        let engine = rooted_engine(MockSender::new(), tmp.path());
        let results = engine
            .deliver(&[local_file("out.txt", true)], "job", "payload")
            .await;

        assert!(!results[0].success);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
    }

    /// The workspace root holds the agent's own `agent.toml`; a delivery target must not rewrite it under any spelling Win32 or a case-insensitive volume maps onto it.
    #[tokio::test]
    async fn localfile_refuses_the_agents_own_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = tmp.path().join("agent.toml");
        std::fs::write(&manifest, "name = \"a\"\n").unwrap();
        let engine = rooted_engine(MockSender::new(), tmp.path());
        let aliases = [
            "agent.toml",
            "./agent.toml",
            "AGENT.toml",
            "agent.toml.",
            "agent.toml ",
            "agent.toml::$DATA",
        ];
        let targets: Vec<_> = aliases
            .iter()
            .flat_map(|name| [local_file(name, false), local_file(name, true)])
            .collect();
        let results = engine.deliver(&targets, "job", "[capabilities]").await;

        assert!(results.iter().all(|r| !r.success), "{results:?}");
        assert!(results.iter().all(|r| r
            .error
            .as_deref()
            .is_some_and(|e| e.contains("own manifest"))));
        assert_eq!(
            std::fs::read_to_string(&manifest).unwrap(),
            "name = \"a\"\n"
        );
        let entries: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("agent.toml")]);

        // A manifest-named file below the root is not the agent's manifest and stays writable.
        let nested = engine
            .deliver(&[local_file("reports/agent.toml", false)], "job", "ok")
            .await;
        assert!(nested[0].success, "error: {:?}", nested[0].error);
    }

    // -- Webhook -------------------------------------------------------------

    #[tokio::test]
    async fn webhook_sends_payload() {
        let (port, rx) = spawn_mock_http_server(200, "OK").await;
        let url = format!("http://127.0.0.1:{port}/hook");

        let target = CronDeliveryTarget::Webhook {
            url: url.clone(),
            auth_header: Some("Bearer test-token".to_string()),
        };
        let engine = test_engine(MockSender::new());
        let results = engine
            .deliver(&[target], "daily-report", "result body")
            .await;

        assert!(results[0].success, "error: {:?}", results[0].error);

        let captured = rx.await.expect("mock server never received a request");
        assert!(
            captured.body.contains("\"job\":\"daily-report\""),
            "payload missing job name, got: {}",
            captured.body
        );
        assert!(
            captured.body.contains("\"output\":\"result body\""),
            "payload missing output, got: {}",
            captured.body
        );
        assert!(
            captured.body.contains("\"timestamp\""),
            "payload missing timestamp, got: {}",
            captured.body
        );
        assert!(
            captured
                .headers
                .iter()
                .any(|h| h.eq_ignore_ascii_case("authorization: Bearer test-token")),
            "missing auth header, got: {:?}",
            captured.headers
        );
    }

    #[tokio::test]
    async fn webhook_reports_non_2xx() {
        let (port, _rx) = spawn_mock_http_server(500, "Internal Server Error").await;
        let url = format!("http://127.0.0.1:{port}/hook");

        let target = CronDeliveryTarget::Webhook {
            url,
            auth_header: None,
        };
        let engine = test_engine(MockSender::new());
        let results = engine.deliver(&[target], "job", "output").await;

        assert!(!results[0].success);
        let err = results[0].error.as_deref().unwrap_or("");
        assert!(err.contains("500"), "expected 500 in error, got: {err}");
    }

    // -- Channel target ------------------------------------------------------

    #[tokio::test]
    async fn channel_target_invokes_sender() {
        let sender = MockSender::new();
        let engine = test_engine(sender.clone());
        let target = CronDeliveryTarget::Channel {
            channel_type: "slack".to_string(),
            recipient: "C12345".to_string(),
            thread_id: None,
            account_id: None,
        };
        let results = engine.deliver(&[target], "alerts", "fire").await;
        assert!(results[0].success, "error: {:?}", results[0].error);
        let calls = sender.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "slack");
        assert_eq!(calls[0].1, "C12345");
        assert_eq!(calls[0].2, "fire");
        assert!(calls[0].3.is_none(), "thread_id should be None when unset");
        assert!(calls[0].4.is_none(), "account_id should be None when unset");
    }

    #[tokio::test]
    async fn channel_target_passes_thread_and_account() {
        // Regression: thread_id and account_id must reach the channel
        // sender so multi-account / threaded adapters can route correctly.
        let sender = MockSender::new();
        let engine = test_engine(sender.clone());
        let target = CronDeliveryTarget::Channel {
            channel_type: "slack".to_string(),
            recipient: "C12345".to_string(),
            thread_id: Some("1700000000.000100".to_string()),
            account_id: Some("workspace-b".to_string()),
        };
        let results = engine.deliver(&[target], "alerts", "fire").await;
        assert!(results[0].success, "error: {:?}", results[0].error);
        let calls = sender.calls();
        assert_eq!(calls[0].3.as_deref(), Some("1700000000.000100"));
        assert_eq!(calls[0].4.as_deref(), Some("workspace-b"));
        // The descriptor should include the routing hints so log scrapers
        // can correlate failures with the configured target.
        assert!(
            results[0].target.contains("thread="),
            "expected thread hint in descriptor, got {:?}",
            results[0].target
        );
        assert!(
            results[0].target.contains("account="),
            "expected account hint in descriptor, got {:?}",
            results[0].target
        );
    }

    // -- Publication record --------------------------------------------------

    /// Captured `record_publication` arguments: `(channel_type, recipient,
    /// account_id, body)`.
    type RecordCall = (String, String, Option<String>, String);

    struct RecordingRecorder {
        calls: Mutex<Vec<RecordCall>>,
        /// When set, the call sleeps this long before being captured — used to
        /// drive the record timeout without a real wait.
        delay: Option<Duration>,
        /// How many calls were started, whether or not they completed: the
        /// difference between "waited once" and "waited once per target".
        started: std::sync::atomic::AtomicUsize,
    }

    impl RecordingRecorder {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                delay: None,
                started: std::sync::atomic::AtomicUsize::new(0),
            })
        }

        fn slow(delay: Duration) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                delay: Some(delay),
                started: std::sync::atomic::AtomicUsize::new(0),
            })
        }

        fn calls(&self) -> Vec<RecordCall> {
            self.calls.lock().unwrap().clone()
        }

        fn started(&self) -> usize {
            self.started.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl CronDeliveryRecorder for RecordingRecorder {
        async fn record_publication(
            &self,
            channel_type: &str,
            recipient: &str,
            account_id: Option<&str>,
            body: &str,
        ) {
            self.started
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(delay) = self.delay {
                tokio::time::sleep(delay).await;
            }
            self.calls.lock().unwrap().push((
                channel_type.to_string(),
                recipient.to_string(),
                account_id.map(str::to_string),
                body.to_string(),
            ));
        }
    }

    fn channel_target(
        channel_type: &str,
        recipient: &str,
        thread_id: Option<&str>,
        account_id: Option<&str>,
    ) -> CronDeliveryTarget {
        CronDeliveryTarget::Channel {
            channel_type: channel_type.to_string(),
            recipient: recipient.to_string(),
            thread_id: thread_id.map(str::to_string),
            account_id: account_id.map(str::to_string),
        }
    }

    /// The record is a fact about the wire, so it is written after the send,
    /// with exactly the arguments the send used and exactly the output text.
    #[tokio::test]
    async fn channel_target_records_after_success() {
        let recorder = RecordingRecorder::new();
        let engine = test_engine(MockSender::new()).with_recorder(recorder.clone());
        let target = channel_target("telegram", "chat-1", Some("42"), Some("bot-a"));

        let results = engine.deliver(&[target], "job", "published text").await;

        assert!(results[0].success, "error: {:?}", results[0].error);
        assert_eq!(
            recorder.calls(),
            vec![(
                "telegram".to_string(),
                "chat-1".to_string(),
                Some("bot-a".to_string()),
                "published text".to_string(),
            )],
            "one publication record, carrying the send's own routing arguments"
        );
    }

    /// A failed send published nothing, so there is nothing to record.
    #[tokio::test]
    async fn failed_channel_target_is_not_recorded() {
        let recorder = RecordingRecorder::new();
        let engine =
            test_engine(MockSender::failing_on("telegram")).with_recorder(recorder.clone());

        let results = engine
            .deliver(
                &[channel_target("telegram", "chat-1", None, None)],
                "job",
                "x",
            )
            .await;

        assert!(!results[0].success);
        assert!(
            recorder.calls().is_empty(),
            "a failed delivery must not be recorded as published: {:?}",
            recorder.calls()
        );
    }

    /// Only `Channel` targets describe a conversation. `Webhook` and
    /// `LocalFile` succeed without one and must not be recorded — a filter on
    /// `success` alone would write a transcript line for a file append.
    #[tokio::test]
    async fn webhook_and_file_targets_are_not_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let (port, _rx) = spawn_mock_http_server(200, "OK").await;
        let recorder = RecordingRecorder::new();
        let engine = rooted_engine(MockSender::new(), tmp.path()).with_recorder(recorder.clone());

        let targets = vec![
            CronDeliveryTarget::Webhook {
                url: format!("http://127.0.0.1:{port}/hook"),
                auth_header: None,
            },
            local_file("out.txt", false),
            channel_target("telegram", "chat-1", None, None),
        ];
        let results = engine.deliver(&targets, "job", "payload").await;

        assert!(results.iter().all(|r| r.success), "{results:?}");
        assert_eq!(
            recorder.calls().len(),
            1,
            "only the channel target describes a conversation: {:?}",
            recorder.calls()
        );
        assert_eq!(recorder.calls()[0].1, "chat-1");
    }

    /// Two identical channel targets are one publication as far as the
    /// transcript goes — but still two sends: collapsing the sends is a
    /// separate configuration-semantics change.
    #[tokio::test]
    async fn duplicate_channel_targets_record_once() {
        let sender = MockSender::new();
        let recorder = RecordingRecorder::new();
        let engine = test_engine(sender.clone()).with_recorder(recorder.clone());

        let targets = vec![
            channel_target("telegram", "chat-1", None, None),
            channel_target("telegram", "chat-1", None, None),
            channel_target("telegram", "chat-2", None, None),
        ];
        let results = engine.deliver(&targets, "job", "payload").await;

        assert_eq!(results.len(), 3, "one result per configured target");
        assert_eq!(sender.calls().len(), 3, "sends are unchanged");
        let recipients: Vec<String> = recorder.calls().into_iter().map(|c| c.1).collect();
        assert_eq!(recipients, vec!["chat-1".to_string(), "chat-2".to_string()]);
    }

    /// An expired budget records nothing, and says so the same way on both
    /// wings: leaving it to `timeout(0, …)` would depend on whether the first
    /// poll of the recorder happened to be ready.
    #[tokio::test]
    async fn an_expired_budget_attempts_no_record() {
        let recorder = RecordingRecorder::new();
        assert!(
            !record_with_budget(
                &*recorder,
                "telegram",
                "chat-1",
                None,
                "text",
                Duration::ZERO,
            )
            .await
        );
        assert_eq!(
            recorder.started(),
            0,
            "a spent budget must not start a record at all"
        );
    }

    /// The budget covers the whole record pass, not one target: three busy
    /// chats must not cost three budgets inside a scheduler lane.
    #[tokio::test]
    async fn record_budget_is_shared_across_the_pass() {
        let recorder = RecordingRecorder::slow(Duration::from_millis(200));
        let engine = test_engine(MockSender::new())
            .with_recorder(recorder.clone())
            .with_record_budget(Duration::from_millis(30));

        let targets = vec![
            channel_target("telegram", "chat-1", None, None),
            channel_target("telegram", "chat-2", None, None),
            channel_target("telegram", "chat-3", None, None),
        ];
        let results = engine.deliver(&targets, "job", "payload").await;

        assert!(results.iter().all(|r| r.success), "{results:?}");
        assert_eq!(
            recorder.started(),
            1,
            "a per-target budget would start all three records"
        );
        assert!(recorder.calls().is_empty());
    }

    /// A thread is not a session boundary, so two targets that differ only by
    /// topic are one publication in the transcript — and one record.
    #[tokio::test]
    async fn thread_targets_of_one_chat_record_once() {
        let sender = MockSender::new();
        let recorder = RecordingRecorder::new();
        let engine = test_engine(sender.clone()).with_recorder(recorder.clone());

        let targets = vec![
            channel_target("telegram", "chat-1", Some("topic-a"), None),
            channel_target("telegram", "chat-1", Some("topic-b"), None),
        ];
        let results = engine.deliver(&targets, "job", "payload").await;

        assert_eq!(results.len(), 2, "one result per configured target");
        assert_eq!(
            sender.calls().len(),
            2,
            "both topics still receive the message"
        );
        assert_eq!(
            recorder.calls().len(),
            1,
            "one chat, one session, one record: {:?}",
            recorder.calls()
        );
    }

    /// A record that does not land within its budget is a logging problem, not
    /// a delivery problem: the message reached the human.
    #[tokio::test]
    async fn recorder_timeout_does_not_fail_delivery() {
        let recorder = RecordingRecorder::slow(Duration::from_millis(500));
        let engine = test_engine(MockSender::new())
            .with_recorder(recorder.clone())
            .with_record_budget(Duration::from_millis(20));

        let results = engine
            .deliver(
                &[channel_target("telegram", "chat-1", None, None)],
                "job",
                "x",
            )
            .await;

        assert!(
            results[0].success,
            "a slow record must never turn a successful delivery into a failure"
        );
        assert!(
            recorder.calls().is_empty(),
            "the timed-out record must not be reported as written"
        );
    }

    /// The recorded body is the text the adapter was given — not the job name
    /// and not the target descriptor.
    #[tokio::test]
    async fn output_is_the_recorded_body() {
        let recorder = RecordingRecorder::new();
        let engine = test_engine(MockSender::new()).with_recorder(recorder.clone());

        engine
            .deliver(
                &[channel_target("telegram", "chat-1", None, None)],
                "job-name",
                "line one\nline {two}",
            )
            .await;

        assert_eq!(recorder.calls()[0].3, "line one\nline {two}");
    }

    // -- Email target --------------------------------------------------------

    #[tokio::test]
    async fn email_target_routes_through_email_channel() {
        let sender = MockSender::new();
        let engine = test_engine(sender.clone());
        let target = CronDeliveryTarget::Email {
            to: "alice@example.com".to_string(),
            subject_template: Some("Daily: {job}".to_string()),
        };
        let results = engine.deliver(&[target], "report", "the body").await;
        assert!(results[0].success, "error: {:?}", results[0].error);
        let calls = sender.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "email");
        assert_eq!(calls[0].1, "alice@example.com");
        assert!(calls[0].2.starts_with("Daily: report"));
        assert!(calls[0].2.contains("the body"));
    }

    // -- Mixed success/failure (failure isolation) --------------------------

    #[tokio::test]
    async fn mixed_targets_one_success_one_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let ok_path = tmp.path().join("ok.txt");

        let targets = vec![
            // Will succeed (file write).
            local_file("ok.txt", false),
            // Will fail (mock sender rejects 'slack').
            CronDeliveryTarget::Channel {
                channel_type: "slack".to_string(),
                recipient: "C1".to_string(),
                thread_id: None,
                account_id: None,
            },
        ];

        let sender = MockSender::failing_on("slack");
        let engine = rooted_engine(sender, tmp.path());
        let results = engine.deliver(&targets, "job", "payload").await;

        assert_eq!(results.len(), 2);
        assert!(
            results[0].success,
            "file delivery should succeed: {:?}",
            results[0].error
        );
        assert!(
            !results[1].success,
            "channel delivery should fail, but got success"
        );
        assert!(results[1]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("forced failure"));

        // File was still written even though the other target failed —
        // failure isolation invariant.
        assert_eq!(std::fs::read_to_string(&ok_path).unwrap(), "payload");
    }

    #[tokio::test]
    async fn unavailable_http_client_only_fails_webhook_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let ok_path = tmp.path().join("ok.txt");
        let targets = vec![
            CronDeliveryTarget::Webhook {
                url: "https://example.invalid/hook".to_string(),
                auth_header: None,
            },
            local_file("ok.txt", false),
        ];
        let engine = CronDeliveryEngine::with_http_client_result(
            MockSender::new(),
            Err("HTTP client unavailable: simulated build failure".to_string()),
        )
        .with_local_file_root(Some(tmp.path().to_path_buf()));

        let results = engine.deliver(&targets, "job", "payload").await;

        assert_eq!(results.len(), 2);
        assert!(!results[0].success);
        assert!(results[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("simulated build failure"));
        assert!(results[1].success, "error: {:?}", results[1].error);
        assert_eq!(std::fs::read_to_string(ok_path).unwrap(), "payload");
    }

    #[tokio::test]
    async fn empty_targets_returns_empty_vec() {
        let engine = test_engine(MockSender::new());
        let results = engine.deliver(&[], "job", "x").await;
        assert!(results.is_empty());
    }

    /// A blocking sender used to verify the per-target timeout actually
    /// short-circuits a stuck delivery.
    struct StallSender;
    #[async_trait]
    impl CronChannelSender for StallSender {
        async fn send_channel_message(
            &self,
            _channel_type: &str,
            _recipient: &str,
            _message: &str,
            _thread_id: Option<&str>,
            _account_id: Option<&str>,
        ) -> Result<(), String> {
            // Sleep well past PER_TARGET_TIMEOUT_SECS using tokio time so
            // `tokio::time::pause` (start_paused) can advance the clock
            // instantly without making the test wall-clock-slow.
            tokio::time::sleep(Duration::from_secs(PER_TARGET_TIMEOUT_SECS * 10)).await;
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn per_target_timeout_isolates_stuck_target() {
        // A stuck target must not block sibling targets and must surface as
        // a timeout-flavoured failure rather than hanging the whole fan-out.
        let tmp = tempfile::tempdir().unwrap();
        let ok_path = tmp.path().join("ok.txt");
        let stall = Arc::new(StallSender);
        let engine =
            CronDeliveryEngine::new(stall).with_local_file_root(Some(tmp.path().to_path_buf()));

        let targets = vec![
            local_file("ok.txt", false),
            CronDeliveryTarget::Channel {
                channel_type: "stuck".to_string(),
                recipient: "rcp".to_string(),
                thread_id: None,
                account_id: None,
            },
        ];
        let results = engine.deliver(&targets, "job", "payload").await;

        assert_eq!(results.len(), 2);
        assert!(results[0].success, "file write should still succeed");
        assert!(
            !results[1].success,
            "stuck channel must be reported as failure"
        );
        let err = results[1].error.as_deref().unwrap_or("");
        assert!(
            err.contains("timed out"),
            "expected timeout error, got: {err:?}"
        );
        // File side-effect proves the file delivery completed even though
        // the channel target was hung.
        assert_eq!(std::fs::read_to_string(&ok_path).unwrap(), "payload");
    }

    // -- Subject rendering ---------------------------------------------------

    #[test]
    fn render_subject_substitutes_placeholder() {
        assert_eq!(render_subject(Some("Cron: {job}"), "daily"), "Cron: daily");
        assert_eq!(
            render_subject(Some("no placeholder"), "x"),
            "no placeholder"
        );
        assert_eq!(render_subject(None, "daily"), "Cron: daily");
        assert_eq!(render_subject(Some(""), "daily"), "Cron: daily");
    }

    /// `CronDeliveryEngine::new` must not follow a redirect off the validated URL onto an internal address.
    #[tokio::test]
    async fn webhook_does_not_follow_redirects() {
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
                    .insert_header("Location", format!("{}/pwn", internal.uri()).as_str()),
            )
            .mount(&redirector)
            .await;

        let target = CronDeliveryTarget::Webhook {
            url: format!("{}/hook", redirector.uri()),
            auth_header: None,
        };
        let results = test_engine(MockSender::new())
            .deliver(&[target], "job-redirect", "payload")
            .await;

        assert_eq!(results.len(), 1);
        assert!(!results[0].success, "a 307 must not count as delivered");
        let error = results[0].error.as_deref().unwrap_or("");
        assert!(error.contains("307"), "got: {error}");
        internal.verify().await;
    }

    // -- Minimal HTTP mock ---------------------------------------------------

    struct CapturedRequest {
        headers: Vec<String>,
        body: String,
    }

    /// Spawn a tiny TCP server that serves exactly one request, parses the
    /// HTTP/1.1 request line + headers + body, then responds with the given
    /// status code and reason phrase. Returns `(port, oneshot_rx)` where the
    /// oneshot resolves once the request has been received.
    async fn spawn_mock_http_server(
        status: u16,
        reason: &'static str,
    ) -> (u16, tokio::sync::oneshot::Receiver<CapturedRequest>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel();

        tokio::spawn(async move {
            let (mut stream, _) = match listener.accept().await {
                Ok(s) => s,
                Err(_) => return,
            };

            // Read until we have full headers and the declared body.
            let mut buf = Vec::with_capacity(4096);
            let mut tmp = [0u8; 1024];
            let mut headers_end = None;
            let mut content_length: Option<usize> = None;
            loop {
                let n = match stream.read(&mut tmp).await {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(_) => return,
                };
                buf.extend_from_slice(&tmp[..n]);
                if headers_end.is_none() {
                    if let Some(pos) = find_subsequence(&buf, b"\r\n\r\n") {
                        headers_end = Some(pos + 4);
                        // Parse Content-Length.
                        let head_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in head_str.lines() {
                            if let Some(v) = line.strip_prefix("Content-Length: ") {
                                content_length = v.trim().parse::<usize>().ok();
                            } else if let Some(v) = line.strip_prefix("content-length: ") {
                                content_length = v.trim().parse::<usize>().ok();
                            }
                        }
                    }
                }
                if let (Some(end), Some(cl)) = (headers_end, content_length) {
                    if buf.len() >= end + cl {
                        break;
                    }
                }
                if headers_end.is_some() && content_length.is_none() {
                    break;
                }
            }

            // Split into headers + body.
            let head_end = headers_end.unwrap_or(buf.len());
            let head_str = String::from_utf8_lossy(&buf[..head_end.saturating_sub(4)]).to_string();
            let body_bytes = if head_end < buf.len() {
                &buf[head_end..]
            } else {
                &[][..]
            };
            let body = String::from_utf8_lossy(body_bytes).to_string();
            let headers: Vec<String> = head_str.lines().skip(1).map(|l| l.to_string()).collect();

            // Send response.
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.flush().await;

            let _ = tx.send(CapturedRequest { headers, body });
        });

        (port, rx)
    }

    fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }
}
