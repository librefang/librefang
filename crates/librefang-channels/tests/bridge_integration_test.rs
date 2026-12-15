//! Integration tests for the BridgeManager dispatch pipeline.
//!
//! These tests create a mock channel adapter (with injectable messages)
//! and a mock kernel handle, wire them through the real BridgeManager,
//! and verify the full dispatch pipeline works end-to-end.
//!
//! No external services are contacted — all communication is in-process
//! via real tokio channels and tasks.

use async_trait::async_trait;
use futures::Stream;
use librefang_channels::bridge::{AutoReplyOutcome, BridgeManager, ChannelBridgeHandle};
use librefang_channels::router::AgentRouter;
use librefang_channels::types::{
    AgentPhase, ChannelAdapter, ChannelContent, ChannelMessage, ChannelType, ChannelUser,
    LifecycleReaction, SenderContext,
};
use librefang_types::agent::AgentId;
use librefang_types::config::ChannelOverrides;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};

// ---------------------------------------------------------------------------
// Test helper - condition-based polling
// ---------------------------------------------------------------------------
//
// Replace fixed `sleep(100ms)` waits with a deadline-bounded poll so the
// dispatch pipeline gets exactly as much time as it needs (and tests fail
// fast on regression rather than flaking on slow CI runners). The 2-second
// budget is well above the ~tens-of-ms the in-process pipeline actually
// needs, but tight enough that a stuck dispatch surfaces quickly.
async fn wait_until<F>(label: &str, mut cond: F)
where
    F: FnMut() -> bool,
{
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !cond() {
        if std::time::Instant::now() >= deadline {
            panic!("wait_until timed out after 2s: {label}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

// ---------------------------------------------------------------------------
// Mock Adapter — injects test messages, captures sent responses
// ---------------------------------------------------------------------------

struct MockAdapter {
    name: String,
    channel_type: ChannelType,
    /// Receiver consumed by start() — wrapped as a Stream.
    rx: Mutex<Option<mpsc::Receiver<ChannelMessage>>>,
    /// Captures all messages sent via send().
    sent: Arc<Mutex<Vec<(String, String)>>>,
    shutdown_tx: watch::Sender<bool>,
    /// Per-instance overrides the bridge reads via `channel_overrides()`.
    /// `None` mirrors a sidecar with no command policy (allow-all fallback).
    overrides: Option<ChannelOverrides>,
    /// What `suppress_error_responses()` answers. False mirrors the in-process
    /// adapters; true mirrors a public feed that must not receive error text.
    suppress_errors: bool,
}

impl MockAdapter {
    /// Create a new mock adapter. Returns (adapter, sender) — use the sender
    /// to inject test messages into the adapter's stream.
    fn new(name: &str, channel_type: ChannelType) -> (Arc<Self>, mpsc::Sender<ChannelMessage>) {
        Self::new_with_overrides(name, channel_type, None)
    }

    /// Like `new`, but the adapter carries per-instance `ChannelOverrides`
    /// (as a sidecar built from `[[sidecar_channels]]` would). The bridge
    /// prefers these over the kernel-level lookup, so command-policy gating
    /// can be exercised end-to-end.
    fn new_with_overrides(
        name: &str,
        channel_type: ChannelType,
        overrides: Option<ChannelOverrides>,
    ) -> (Arc<Self>, mpsc::Sender<ChannelMessage>) {
        Self::build(name, channel_type, overrides, 256, false)
    }

    /// Like `new`, but the adapter declines error responses (a public feed).
    fn new_suppressing_error_responses(
        name: &str,
        channel_type: ChannelType,
    ) -> (Arc<Self>, mpsc::Sender<ChannelMessage>) {
        Self::build(name, channel_type, None, 256, true)
    }

    /// Like `new`, but the adapter's inbound channel is bounded at `capacity`
    /// rather than 256, so a test can observe the bridge's dispatch cap
    /// pushing back on the stream instead of the queue absorbing the burst.
    fn new_with_capacity(
        name: &str,
        channel_type: ChannelType,
        capacity: usize,
    ) -> (Arc<Self>, mpsc::Sender<ChannelMessage>) {
        Self::build(name, channel_type, None, capacity, false)
    }

    fn build(
        name: &str,
        channel_type: ChannelType,
        overrides: Option<ChannelOverrides>,
        capacity: usize,
        suppress_errors: bool,
    ) -> (Arc<Self>, mpsc::Sender<ChannelMessage>) {
        let (tx, rx) = mpsc::channel(capacity);
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);

        let adapter = Arc::new(Self {
            name: name.to_string(),
            channel_type,
            rx: Mutex::new(Some(rx)),
            sent: Arc::new(Mutex::new(Vec::new())),
            shutdown_tx,
            overrides,
            suppress_errors,
        });
        (adapter, tx)
    }

    /// Get a copy of all sent responses as (platform_id, text) pairs.
    fn get_sent(&self) -> Vec<(String, String)> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl ChannelAdapter for MockAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn channel_type(&self) -> ChannelType {
        self.channel_type.clone()
    }

    async fn start(
        &self,
    ) -> Result<
        Pin<Box<dyn Stream<Item = ChannelMessage> + Send>>,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        let rx = self
            .rx
            .lock()
            .unwrap()
            .take()
            .expect("start() called more than once");
        let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
        Ok(Box::pin(stream))
    }

    async fn send(
        &self,
        user: &ChannelUser,
        content: ChannelContent,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let text = match content {
            ChannelContent::Text(t) => t,
            ChannelContent::Interactive { text, ref buttons } => {
                // Flatten button labels into the text for test inspection.
                let labels: Vec<String> = buttons
                    .iter()
                    .flat_map(|row| row.iter().map(|b| b.label.clone()))
                    .collect();
                if labels.is_empty() {
                    text
                } else {
                    format!("{text}\n{}", labels.join(", "))
                }
            }
            _ => return Ok(()),
        };
        self.sent
            .lock()
            .unwrap()
            .push((user.platform_id.clone(), text));
        Ok(())
    }

    async fn stop(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let _ = self.shutdown_tx.send(true);
        Ok(())
    }

    fn channel_overrides(&self) -> Option<ChannelOverrides> {
        self.overrides.clone()
    }

    fn suppress_error_responses(&self) -> bool {
        self.suppress_errors
    }
}

// ---------------------------------------------------------------------------
// Mock Kernel Handle — echoes messages, serves agent lists
// ---------------------------------------------------------------------------

struct MockHandle {
    agents: Mutex<Vec<(AgentId, String)>>,
    /// Records all messages sent to agents: (agent_id, message).
    received: Arc<Mutex<Vec<(AgentId, String)>>>,
    /// When true, `check_auto_reply` fires for every message. Off by default
    /// so the dispatch tests that predate auto-reply keep their no-auto-reply
    /// path.
    auto_reply: bool,
    /// When set, `check_auto_reply` reports exactly this outcome after
    /// recording the claimed turn. Used to drive the arms where the engine
    /// claims the message but has no reply to deliver (`Fired(None)`) or the
    /// turn failed (`Failed`) — the states the bridge must not mistake for
    /// "auto-reply did not fire".
    auto_reply_outcome: Option<AutoReplyOutcome>,
    /// Records the `SenderContext` the bridge handed to `check_auto_reply`,
    /// so a test can assert what identity the auto-reply turn was launched
    /// on behalf of.
    auto_reply_sender: Arc<Mutex<Option<SenderContext>>>,
    /// Captures every `record_delivery` call as `(success, error)` so a test
    /// can assert how the bridge booked the turn.
    deliveries: DeliveryLog,
}

impl MockHandle {
    fn new(agents: Vec<(AgentId, String)>) -> Self {
        Self {
            agents: Mutex::new(agents),
            received: Arc::new(Mutex::new(Vec::new())),
            auto_reply: false,
            auto_reply_outcome: None,
            auto_reply_sender: Arc::new(Mutex::new(None)),
            deliveries: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// A copy of every `record_delivery` call as `(success, error)`.
    fn deliveries(&self) -> Vec<(bool, Option<String>)> {
        self.deliveries.lock().unwrap().clone()
    }

    /// Like `new`, but `check_auto_reply` fires and records the `SenderContext`
    /// it is given.
    fn with_auto_reply(agents: Vec<(AgentId, String)>) -> Self {
        Self {
            auto_reply: true,
            ..Self::new(agents)
        }
    }

    /// Like `with_auto_reply`, but the claimed turn reports `outcome` instead
    /// of the sender-echoing reply — the silent / failed shapes.
    fn with_auto_reply_outcome(agents: Vec<(AgentId, String)>, outcome: AutoReplyOutcome) -> Self {
        Self {
            auto_reply: true,
            auto_reply_outcome: Some(outcome),
            ..Self::new(agents)
        }
    }
}

#[async_trait]
impl ChannelBridgeHandle for MockHandle {
    async fn send_message(&self, agent_id: AgentId, message: &str) -> Result<String, String> {
        self.received
            .lock()
            .unwrap()
            .push((agent_id, message.to_string()));
        Ok(format!("Echo: {message}"))
    }

    /// Mirrors the production handle: the auto-reply decision and the turn it
    /// launches both belong to the sender the message arrived from. The identity
    /// is echoed into the reply text so a test can follow it end-to-end, and
    /// recorded so it can be asserted directly.
    async fn check_auto_reply(
        &self,
        agent_id: AgentId,
        message: &str,
        sender: &SenderContext,
    ) -> AutoReplyOutcome {
        if !self.auto_reply {
            return AutoReplyOutcome::NotFired;
        }
        *self.auto_reply_sender.lock().unwrap() = Some(sender.clone());
        self.received
            .lock()
            .unwrap()
            .push((agent_id, format!("auto-reply: {message}")));
        if let Some(outcome) = &self.auto_reply_outcome {
            return outcome.clone();
        }
        AutoReplyOutcome::Fired(Some(format!(
            "auto-reply to {}/{}",
            sender.channel, sender.user_id
        )))
    }

    async fn find_agent_by_name(&self, name: &str) -> Result<Option<AgentId>, String> {
        let agents = self.agents.lock().unwrap();
        Ok(agents.iter().find(|(_, n)| n == name).map(|(id, _)| *id))
    }

    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(self.agents.lock().unwrap().clone())
    }

    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("mock: spawn not implemented".to_string())
    }

    async fn record_delivery(
        &self,
        _agent_id: AgentId,
        _channel: &str,
        _recipient: &str,
        success: bool,
        error: Option<&str>,
        _thread_id: Option<&str>,
    ) {
        self.deliveries
            .lock()
            .unwrap()
            .push((success, error.map(String::from)));
    }
    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {
        // Test mock: no event bus to forward to.
    }
}

// ---------------------------------------------------------------------------
// Helper to create a ChannelMessage
// ---------------------------------------------------------------------------

fn make_text_msg(channel: ChannelType, user_id: &str, text: &str) -> ChannelMessage {
    ChannelMessage {
        channel,
        platform_message_id: "msg1".to_string(),
        sender: ChannelUser {
            platform_id: user_id.to_string(),
            display_name: "TestUser".to_string(),
            librefang_user: None,
        },
        content: ChannelContent::Text(text.to_string()),
        target_agent: None,
        timestamp: chrono::Utc::now(),
        is_group: false,
        thread_id: None,
        metadata: HashMap::new(),
    }
}

fn make_command_msg(
    channel: ChannelType,
    user_id: &str,
    cmd: &str,
    args: Vec<&str>,
) -> ChannelMessage {
    ChannelMessage {
        channel,
        platform_message_id: "msg1".to_string(),
        sender: ChannelUser {
            platform_id: user_id.to_string(),
            display_name: "TestUser".to_string(),
            librefang_user: None,
        },
        content: ChannelContent::Command {
            name: cmd.to_string(),
            args: args.into_iter().map(String::from).collect(),
        },
        target_agent: None,
        timestamp: chrono::Utc::now(),
        is_group: false,
        thread_id: None,
        metadata: HashMap::new(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Test that text messages are dispatched to the correct agent and responses
/// are sent back through the adapter.
#[tokio::test]
async fn test_bridge_dispatch_text_message() {
    let agent_id = AgentId::new();
    let handle = Arc::new(MockHandle::new(vec![(agent_id, "coder".to_string())]));
    let router = Arc::new(AgentRouter::new());

    // Pre-route the user to the agent
    router.set_user_default("user1".to_string(), agent_id);

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    // Inject a text message
    tx.send(make_text_msg(
        ChannelType::Telegram,
        "user1",
        "Hello agent!",
    ))
    .await
    .unwrap();

    // Wait until the async dispatch loop produces the response.
    wait_until("text message dispatch", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;

    // Verify: adapter received the echo response
    let sent = adapter_ref.get_sent();
    assert_eq!(sent.len(), 1, "Expected 1 response, got {}", sent.len());
    assert_eq!(sent[0].0, "user1");
    assert_eq!(sent[0].1, "Echo: Hello agent!");

    // Verify: handle received the message
    {
        let received = handle.received.lock().unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].0, agent_id);
        assert_eq!(received[0].1, "Hello agent!");
    }

    manager.stop().await;
}

/// Regression: an auto-reply turn must be launched with the sender's identity.
///
/// The auto-reply branch used to `return` before `build_sender_context`, so the
/// turn ran with no `SenderContext` at all. The tool authorization gate derives
/// its `(channel, sender_id)` pair from that context — with neither, every tool
/// outside the guest read-only allowlist resolves to `NeedsApproval`, i.e. an
/// agent that can execute nothing.
///
/// This asserts the two values the gate reads (`channel` + `user_id`) actually
/// reach the handle that runs the turn.
#[tokio::test]
async fn auto_reply_turn_carries_sender_identity() {
    let agent_id = AgentId::new();
    let handle = Arc::new(MockHandle::with_auto_reply(vec![(
        agent_id,
        "coder".to_string(),
    )]));
    let router = Arc::new(AgentRouter::new());

    // The platform id the production incident carried: a Telegram DM sender.
    router.set_user_default("34387719".to_string(), agent_id);

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_text_msg(ChannelType::Telegram, "34387719", "status?"))
        .await
        .unwrap();

    wait_until("auto-reply dispatch", || !adapter_ref.get_sent().is_empty()).await;

    let sender = handle
        .auto_reply_sender
        .lock()
        .unwrap()
        .clone()
        .expect("auto-reply fired without ever receiving a SenderContext");

    assert_eq!(
        sender.user_id, "34387719",
        "the auto-reply turn lost the sender id — the tool gate reads this as an \
         unrecognised sender and forces every non-read-only tool into approval"
    );
    assert_eq!(
        sender.channel, "telegram",
        "the auto-reply turn lost the channel — the tool gate needs it to resolve \
         the sender's RBAC binding"
    );
    assert_eq!(
        sender.chat_id.as_deref(),
        Some("34387719"),
        "the DM chat id must ride along so the turn addresses the conversation it \
         arrived on"
    );

    // The identity survived all the way to the reply delivered to the user.
    let sent = adapter_ref.get_sent();
    assert_eq!(sent.len(), 1, "expected 1 auto-reply, got {}", sent.len());
    assert_eq!(sent[0].0, "34387719");
    assert_eq!(sent[0].1, "auto-reply to telegram/34387719");

    manager.stop().await;
}

/// Regression: a silent auto-reply turn must not be re-dispatched through the
/// ordinary turn, and must not deliver an empty bubble.
///
/// `check_auto_reply` answered `Option<String>`, so a turn that ran but was
/// silent (`Ok("")`) came back as the same `None` the bridge reads as "the
/// engine never claimed the message". It then ran the ordinary turn on top of
/// the auto-reply one — the same user message landed in the same channel
/// session twice and cost a second LLM turn. A *failed* turn gets its own test
/// (`failed_auto_reply_reports_the_error_without_re_dispatching`): it must
/// surface the failure rather than stay silent.
///
/// The claim itself is observable at the handle: the mock records the auto-reply
/// turn when `check_auto_reply` runs, and the ordinary turn when `send_message`
/// runs. Exactly one of those records may exist.
///
/// The silent turn still counts as a delivery: the ordinary fallback books the
/// same shape as successful (it skips only the send for an empty response), so
/// the two paths must agree on the metric.
#[tokio::test]
async fn claimed_auto_reply_without_a_reply_is_not_re_dispatched() {
    let agent_id = AgentId::new();
    let handle = Arc::new(MockHandle::with_auto_reply_outcome(
        vec![(agent_id, "coder".to_string())],
        AutoReplyOutcome::Fired(None),
    ));
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("34387719".to_string(), agent_id);

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_text_msg(ChannelType::Telegram, "34387719", "status?"))
        .await
        .unwrap();

    // The engine must have claimed the message...
    wait_until("auto-reply claimed the message", || {
        !handle.received.lock().unwrap().is_empty()
    })
    .await;

    // ...and the ordinary turn must never run on top of it. A re-dispatched
    // turn is a synchronous mock call, so give it a bounded window to show
    // up and fail fast if it does; the fixed path stays quiet.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(200);
    while tokio::time::Instant::now() < deadline {
        let received = handle.received.lock().unwrap().clone();
        assert_eq!(
            received.len(),
            1,
            "the claimed auto-reply turn was re-dispatched as the ordinary \
             turn, so the user message lands in the same channel session twice and \
             costs a second LLM turn; handle calls: {received:?}"
        );
        assert!(
            !received[0].1.starts_with("Echo:"),
            "the record is the ordinary turn, not the auto-reply claim: {received:?}"
        );
        let sent = adapter_ref.get_sent();
        assert!(
            sent.is_empty(),
            "a silent auto-reply must deliver nothing; got {sent:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    assert_eq!(
        handle.deliveries(),
        vec![(true, None)],
        "a silent auto-reply must record a successful delivery — the ordinary \
         fallback books the same shape, and the metrics must not read as if no \
         turn ran"
    );

    manager.stop().await;
}

/// Regression: a failed auto-reply turn must reach the user and the delivery
/// metrics — and must not be re-dispatched through the ordinary turn.
///
/// `Failed` used to share the silent arm's bare `return`, so the error bubble
/// and the `record_delivery(false)` the ordinary path books on a kernel failure
/// were both dropped: the user saw nothing and delivery metrics read as if no
/// turn had been attempted. The message is spent either way; what must not come
/// back is the second dispatch.
#[tokio::test]
async fn failed_auto_reply_reports_the_error_without_re_dispatching() {
    for suppress_errors in [false, true] {
        let agent_id = AgentId::new();
        let error = "agent 'coder' is not available".to_string();
        let handle = Arc::new(MockHandle::with_auto_reply_outcome(
            vec![(agent_id, "coder".to_string())],
            AutoReplyOutcome::Failed(error.clone()),
        ));
        let router = Arc::new(AgentRouter::new());
        router.set_user_default("34387719".to_string(), agent_id);

        let (adapter, tx) = if suppress_errors {
            MockAdapter::new_suppressing_error_responses("test-adapter", ChannelType::Telegram)
        } else {
            MockAdapter::new("test-adapter", ChannelType::Telegram)
        };
        let adapter_ref = adapter.clone();

        let mut manager = BridgeManager::new(handle.clone(), router);
        manager.start_adapter(adapter.clone()).await.unwrap();

        tx.send(make_text_msg(ChannelType::Telegram, "34387719", "status?"))
            .await
            .unwrap();

        // The engine claimed the message and the bridge booked the failure.
        wait_until("failed auto-reply delivery record", || {
            !handle.deliveries().is_empty()
        })
        .await;

        // The ordinary turn must never run on top of the claim: exactly one
        // handle call, the auto-reply one.
        let received = handle.received.lock().unwrap().clone();
        assert_eq!(
            received.len(),
            1,
            "the failed auto-reply turn was re-dispatched as the ordinary turn, \
             duplicating the user message and paying a second LLM turn; handle \
             calls: {received:?}"
        );
        assert!(
            !received[0].1.starts_with("Echo:"),
            "the record is the ordinary turn, not the auto-reply claim: {received:?}"
        );

        let expected = format!("Agent error: {error}");
        let deliveries = handle.deliveries();
        assert_eq!(
            deliveries.len(),
            1,
            "expected exactly one record_delivery call, got {deliveries:?}"
        );
        assert!(
            !deliveries[0].0,
            "a failed auto-reply turn must record the delivery as failed, got {deliveries:?}"
        );
        assert_eq!(
            deliveries[0].1.as_deref(),
            Some(expected.as_str()),
            "the delivery record must carry the error string"
        );

        let sent = adapter_ref.get_sent();
        if suppress_errors {
            assert!(
                sent.is_empty(),
                "a suppress_error_responses adapter must not receive the error bubble; \
                 got {sent:?}"
            );
        } else {
            assert_eq!(
                sent,
                vec![("34387719".to_string(), expected)],
                "the failed auto-reply turn must deliver the error bubble"
            );
        }

        manager.stop().await;
    }
}

/// Regression: a failed auto-reply whose channel default is stale must
/// re-resolve the agent by name and retry, like the ordinary kernel-failure
/// arm does.
///
/// The auto-reply failure arm used to format the error and book the failed
/// delivery itself, so `try_reresolution` never ran. Once the channel's default
/// agent was respawned under a new id, every inbound message got
/// `Agent error: Agent not found: <old id>` and the router kept pointing at the
/// dead id forever.
#[tokio::test]
async fn failed_auto_reply_re_resolves_a_stale_channel_default() {
    let stale_id = AgentId::new();
    let fresh_id = AgentId::new();
    let error = format!("Agent not found: {stale_id}");
    let handle = Arc::new(MockHandle::with_auto_reply_outcome(
        vec![(fresh_id, "coder".to_string())],
        AutoReplyOutcome::Failed(error),
    ));
    let router = Arc::new(AgentRouter::new());
    // The channel default is the dead id the engine resolved; its configured
    // name is what re-resolution looks the live agent up by.
    router.set_channel_default_with_name("telegram".to_string(), stale_id, "coder".to_string());
    router.set_user_default("34387719".to_string(), stale_id);

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router.clone());
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_text_msg(ChannelType::Telegram, "34387719", "status?"))
        .await
        .unwrap();

    // The retry must run and book its outcome before the test can assert on
    // the delivery record.
    wait_until("stale auto-reply retry delivery", || {
        !handle.deliveries().is_empty()
    })
    .await;

    // The retry's reply reached the user instead of the stale-id error bubble.
    let sent = adapter_ref.get_sent();
    assert_eq!(
        sent,
        vec![("34387719".to_string(), "Echo: status?".to_string())],
        "the re-resolved retry must deliver its reply, not an error bubble"
    );

    // Two handle calls: the auto-reply claim on the stale id, then the retry
    // on the re-resolved one.
    let received = handle.received.lock().unwrap().clone();
    assert_eq!(
        received.last().map(|(id, _)| *id),
        Some(fresh_id),
        "the retry must run under the re-resolved agent id; calls: {received:?}"
    );

    // The router now points at the live agent, so the next message skips the
    // dead id entirely.
    assert_eq!(
        router.channel_default("telegram"),
        Some(fresh_id),
        "a successful re-resolution must update the router's channel default"
    );

    assert_eq!(
        handle.deliveries(),
        vec![(true, None)],
        "the successful retry must book exactly one successful delivery"
    );

    manager.stop().await;
}

/// Test that /agents command returns the list of running agents.
#[tokio::test]
async fn test_bridge_dispatch_agents_command() {
    let agent_id = AgentId::new();
    let handle = Arc::new(MockHandle::new(vec![
        (agent_id, "coder".to_string()),
        (AgentId::new(), "researcher".to_string()),
    ]));
    let router = Arc::new(AgentRouter::new());

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Discord);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    // Send /agents command as ChannelContent::Command
    tx.send(make_command_msg(
        ChannelType::Discord,
        "user1",
        "agents",
        vec![],
    ))
    .await
    .unwrap();

    wait_until("agents command", || !adapter_ref.get_sent().is_empty()).await;

    let sent = adapter_ref.get_sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].1.contains("coder"),
        "Response should list 'coder', got: {}",
        sent[0].1
    );
    assert!(
        sent[0].1.contains("researcher"),
        "Response should list 'researcher', got: {}",
        sent[0].1
    );

    manager.stop().await;
}

/// Test the /help command returns help text.
#[tokio::test]
async fn test_bridge_dispatch_help_command() {
    let handle = Arc::new(MockHandle::new(vec![]));
    let router = Arc::new(AgentRouter::new());

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Slack);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle, router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_command_msg(
        ChannelType::Slack,
        "user1",
        "help",
        vec![],
    ))
    .await
    .unwrap();

    wait_until("help command", || !adapter_ref.get_sent().is_empty()).await;

    let sent = adapter_ref.get_sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].1.contains("/agents"), "Help should mention /agents");
    assert!(sent[0].1.contains("/agent"), "Help should mention /agent");

    manager.stop().await;
}

/// Test /agent <name> command selects the agent and updates the router.
#[tokio::test]
async fn test_bridge_dispatch_agent_select_command() {
    let agent_id = AgentId::new();
    let handle = Arc::new(MockHandle::new(vec![(agent_id, "coder".to_string())]));
    let router = Arc::new(AgentRouter::new());

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle, router.clone());
    manager.start_adapter(adapter.clone()).await.unwrap();

    // User selects "coder" agent
    tx.send(make_command_msg(
        ChannelType::Telegram,
        "user42",
        "agent",
        vec!["coder"],
    ))
    .await
    .unwrap();

    wait_until("agent select command", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;

    let sent = adapter_ref.get_sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].1.contains("Now talking to agent: coder"),
        "Expected selection confirmation, got: {}",
        sent[0].1
    );

    // Verify router was updated — user42 should now route to agent_id
    let resolved = router.resolve(&ChannelType::Telegram, "user42", None);
    assert_eq!(resolved, Some(agent_id));

    manager.stop().await;
}

/// Regression (#5931): a sidecar with `command_policy = "allowlist"` and an
/// empty `allowed_commands` must FAIL CLOSED — every command is gated, not
/// allowed. We build the overrides through the real `SidecarAdapter` so the
/// `overrides_from_sidecar_config` mapping is exercised end-to-end, then drive
/// a `/agent coder` command through the live bridge dispatch path and assert
/// it was NOT honoured (router unchanged) and was instead forwarded to the
/// agent as plain text (`/agent coder`).
#[tokio::test]
async fn test_bridge_allowlist_empty_fails_closed_gates_command_5931() {
    use librefang_channels::sidecar::SidecarAdapter;
    use librefang_channels::types::ChannelAdapter as _;

    // The real sidecar config → overrides path: allowlist + empty list.
    let sidecar_cfg: librefang_types::config::SidecarChannelConfig =
        serde_json::from_value(serde_json::json!({
            "name": "public-bot",
            "command": "true",
            "command_policy": "allowlist",
        }))
        .expect("SidecarChannelConfig from json");
    let sidecar = SidecarAdapter::new(&sidecar_cfg, std::env::temp_dir());
    let overrides = sidecar
        .channel_overrides()
        .expect("allowlist policy yields per-instance overrides");
    assert!(
        overrides.disable_commands,
        "empty allowlist must map to disable_commands (fail-closed)"
    );

    let agent_id = AgentId::new();
    let handle = Arc::new(MockHandle::new(vec![(agent_id, "coder".to_string())]));
    let router = Arc::new(AgentRouter::new());
    // Pre-route the user so the forwarded text has somewhere to land.
    router.set_user_default("user42".to_string(), agent_id);

    let (adapter, tx) =
        MockAdapter::new_with_overrides("public-bot", ChannelType::Telegram, Some(overrides));
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router.clone());
    manager.start_adapter(adapter.clone()).await.unwrap();

    // A privileged command an end user must not be able to run on a public bot.
    tx.send(make_command_msg(
        ChannelType::Telegram,
        "user42",
        "agent",
        vec!["coder"],
    ))
    .await
    .unwrap();

    wait_until("gated command forwarded as text", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;

    // The command was GATED: it was forwarded to the agent verbatim, not
    // executed as a `/agent` switch (which would have replied with a selection
    // confirmation).
    let sent = adapter_ref.get_sent();
    assert_eq!(sent.len(), 1, "expected exactly one reply, got {sent:?}");
    assert_eq!(
        sent[0].1, "Echo: /agent coder",
        "blocked command must be forwarded to the agent as plain text, got: {}",
        sent[0].1
    );
    assert!(
        !sent[0].1.contains("Now talking to agent"),
        "command must NOT have been honoured as an agent switch: {}",
        sent[0].1
    );

    // The agent received the raw slash text, confirming it was treated as input.
    {
        let received = handle.received.lock().unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].1, "/agent coder");
    }

    manager.stop().await;
}

/// Test that unrouted messages (no agent assigned) get a helpful error.
#[tokio::test]
async fn test_bridge_dispatch_no_agent_assigned() {
    let handle = Arc::new(MockHandle::new(vec![]));
    let router = Arc::new(AgentRouter::new());

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle, router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    // Send message with no agent routed
    tx.send(make_text_msg(ChannelType::Telegram, "user1", "hello"))
        .await
        .unwrap();

    wait_until("no agent assigned reply", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;

    let sent = adapter_ref.get_sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].1.contains("No agents available"),
        "Expected 'No agents available' message, got: {}",
        sent[0].1
    );

    manager.stop().await;
}

/// Test that slash commands embedded in text (/agents, /help) are handled as commands.
#[tokio::test]
async fn test_bridge_dispatch_slash_command_in_text() {
    let agent_id = AgentId::new();
    let handle = Arc::new(MockHandle::new(vec![(agent_id, "writer".to_string())]));
    let router = Arc::new(AgentRouter::new());

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle, router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    // Send "/agents" as plain text (not as a Command variant)
    tx.send(make_text_msg(ChannelType::Telegram, "user1", "/agents"))
        .await
        .unwrap();

    wait_until("slash command in text", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;

    let sent = adapter_ref.get_sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].1.contains("writer"),
        "Should list the 'writer' agent, got: {}",
        sent[0].1
    );

    manager.stop().await;
}

/// Test /status command returns uptime info.
#[tokio::test]
async fn test_bridge_dispatch_status_command() {
    let handle = Arc::new(MockHandle::new(vec![
        (AgentId::new(), "a".to_string()),
        (AgentId::new(), "b".to_string()),
    ]));
    let router = Arc::new(AgentRouter::new());

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle, router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_command_msg(
        ChannelType::Telegram,
        "user1",
        "status",
        vec![],
    ))
    .await
    .unwrap();

    wait_until("status command", || !adapter_ref.get_sent().is_empty()).await;

    let sent = adapter_ref.get_sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].1.contains("2 agent(s) running"),
        "Expected uptime info, got: {}",
        sent[0].1
    );

    manager.stop().await;
}

/// Test the full lifecycle: start adapter, send messages, stop adapter.
#[tokio::test]
async fn test_bridge_manager_lifecycle() {
    let agent_id = AgentId::new();
    let handle = Arc::new(MockHandle::new(vec![(agent_id, "bot".to_string())]));
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("user1".to_string(), agent_id);

    let (adapter, tx) = MockAdapter::new("lifecycle-adapter", ChannelType::WebChat);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle, router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    // Send multiple messages
    for i in 0..5 {
        tx.send(make_text_msg(
            ChannelType::WebChat,
            "user1",
            &format!("message {i}"),
        ))
        .await
        .unwrap();
    }

    wait_until("lifecycle 5 messages", || adapter_ref.get_sent().len() >= 5).await;

    let sent = adapter_ref.get_sent();
    assert_eq!(sent.len(), 5, "Expected 5 responses, got {}", sent.len());

    for (i, (_, text)) in sent.iter().enumerate() {
        assert_eq!(*text, format!("Echo: message {i}"));
    }

    // Stop — should complete without hanging
    manager.stop().await;
}

/// Test multiple adapters running simultaneously in the same BridgeManager.
#[tokio::test]
async fn test_bridge_multiple_adapters() {
    let agent_id = AgentId::new();
    let handle = Arc::new(MockHandle::new(vec![(agent_id, "multi".to_string())]));
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("tg_user".to_string(), agent_id);
    router.set_user_default("dc_user".to_string(), agent_id);

    let (tg_adapter, tg_tx) = MockAdapter::new("telegram", ChannelType::Telegram);
    let (dc_adapter, dc_tx) = MockAdapter::new("discord", ChannelType::Discord);
    let tg_ref = tg_adapter.clone();
    let dc_ref = dc_adapter.clone();

    let mut manager = BridgeManager::new(handle, router);
    manager.start_adapter(tg_adapter).await.unwrap();
    manager.start_adapter(dc_adapter).await.unwrap();

    // Send to Telegram adapter
    tg_tx
        .send(make_text_msg(
            ChannelType::Telegram,
            "tg_user",
            "from telegram",
        ))
        .await
        .unwrap();

    // Send to Discord adapter
    dc_tx
        .send(make_text_msg(
            ChannelType::Discord,
            "dc_user",
            "from discord",
        ))
        .await
        .unwrap();

    wait_until("multi adapter dispatch", || {
        !tg_ref.get_sent().is_empty() && !dc_ref.get_sent().is_empty()
    })
    .await;

    let tg_sent = tg_ref.get_sent();
    assert_eq!(tg_sent.len(), 1);
    assert_eq!(tg_sent[0].1, "Echo: from telegram");

    let dc_sent = dc_ref.get_sent();
    assert_eq!(dc_sent.len(), 1);
    assert_eq!(dc_sent[0].1, "Echo: from discord");

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// Mock Streaming Adapter — supports_streaming() returns true, captures
// streamed text via send_streaming().
// ---------------------------------------------------------------------------

struct MockStreamingAdapter {
    name: String,
    channel_type: ChannelType,
    rx: Mutex<Option<mpsc::Receiver<ChannelMessage>>>,
    /// Captures text assembled from streaming deltas.
    streamed: Arc<Mutex<Vec<(String, String)>>>,
    /// Captures text sent via the non-streaming send() path.
    sent: Arc<Mutex<Vec<(String, String)>>>,
    shutdown_tx: watch::Sender<bool>,
}

impl MockStreamingAdapter {
    fn new(name: &str, channel_type: ChannelType) -> (Arc<Self>, mpsc::Sender<ChannelMessage>) {
        let (tx, rx) = mpsc::channel(256);
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let adapter = Arc::new(Self {
            name: name.to_string(),
            channel_type,
            rx: Mutex::new(Some(rx)),
            streamed: Arc::new(Mutex::new(Vec::new())),
            sent: Arc::new(Mutex::new(Vec::new())),
            shutdown_tx,
        });
        (adapter, tx)
    }

    fn get_streamed(&self) -> Vec<(String, String)> {
        self.streamed.lock().unwrap().clone()
    }

    fn get_sent(&self) -> Vec<(String, String)> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl ChannelAdapter for MockStreamingAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn channel_type(&self) -> ChannelType {
        self.channel_type.clone()
    }

    async fn start(
        &self,
    ) -> Result<
        Pin<Box<dyn Stream<Item = ChannelMessage> + Send>>,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        let rx = self
            .rx
            .lock()
            .unwrap()
            .take()
            .expect("start() called more than once");
        let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
        Ok(Box::pin(stream))
    }

    async fn send(
        &self,
        user: &ChannelUser,
        content: ChannelContent,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if let ChannelContent::Text(text) = content {
            self.sent
                .lock()
                .unwrap()
                .push((user.platform_id.clone(), text));
        }
        Ok(())
    }

    async fn stop(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let _ = self.shutdown_tx.send(true);
        Ok(())
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn send_streaming(
        &self,
        user: &ChannelUser,
        mut delta_rx: mpsc::Receiver<String>,
        _thread_id: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut full_text = String::new();
        while let Some(delta) = delta_rx.recv().await {
            full_text.push_str(&delta);
        }
        if !full_text.is_empty() {
            self.streamed
                .lock()
                .unwrap()
                .push((user.platform_id.clone(), full_text));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Mock Handle with streaming support — emits deltas one token at a time.
// ---------------------------------------------------------------------------

struct MockStreamingHandle {
    agents: Mutex<Vec<(AgentId, String)>>,
    received: Arc<Mutex<Vec<(AgentId, String)>>>,
}

impl MockStreamingHandle {
    fn new(agents: Vec<(AgentId, String)>) -> Self {
        Self {
            agents: Mutex::new(agents),
            received: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl ChannelBridgeHandle for MockStreamingHandle {
    async fn send_message(&self, agent_id: AgentId, message: &str) -> Result<String, String> {
        self.received
            .lock()
            .unwrap()
            .push((agent_id, message.to_string()));
        Ok(format!("Echo: {message}"))
    }

    async fn send_message_streaming(
        &self,
        agent_id: AgentId,
        message: &str,
    ) -> Result<mpsc::Receiver<String>, String> {
        self.received
            .lock()
            .unwrap()
            .push((agent_id, message.to_string()));
        let (tx, rx) = mpsc::channel(16);
        // Emit the response as individual word deltas.
        let words: Vec<String> = format!("Echo: {message}")
            .split(' ')
            .map(|w| format!("{w} "))
            .collect();
        tokio::spawn(async move {
            for word in words {
                if tx.send(word).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }

    async fn find_agent_by_name(&self, name: &str) -> Result<Option<AgentId>, String> {
        let agents = self.agents.lock().unwrap();
        Ok(agents.iter().find(|(_, n)| n == name).map(|(id, _)| *id))
    }

    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(self.agents.lock().unwrap().clone())
    }

    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("mock: spawn not implemented".to_string())
    }
    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {
        // Test mock: no event bus to forward to.
    }
}

// ---------------------------------------------------------------------------
// Streaming Tests
// ---------------------------------------------------------------------------

/// Test that a streaming-capable adapter's `send_streaming` is called
/// instead of `send` when the handle provides streaming support.
#[tokio::test]
async fn test_bridge_streaming_adapter_uses_send_streaming() {
    let agent_id = AgentId::new();
    let handle = Arc::new(MockStreamingHandle::new(vec![(
        agent_id,
        "streamer".to_string(),
    )]));
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("user1".to_string(), agent_id);

    let (adapter, tx) = MockStreamingAdapter::new("stream-adapter", ChannelType::Telegram);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_text_msg(
        ChannelType::Telegram,
        "user1",
        "hello stream",
    ))
    .await
    .unwrap();

    wait_until("streaming adapter delivers", || {
        !adapter_ref.get_streamed().is_empty()
    })
    .await;

    // send_streaming should have been called (not send)
    let streamed = adapter_ref.get_streamed();
    assert_eq!(
        streamed.len(),
        1,
        "Expected 1 streamed response, got {}",
        streamed.len()
    );
    assert_eq!(streamed[0].0, "user1");
    assert!(
        streamed[0].1.contains("hello stream"),
        "Streamed text should contain the echo, got: {}",
        streamed[0].1
    );

    // Non-streaming send() should NOT have been called for the response
    let sent = adapter_ref.get_sent();
    assert_eq!(
        sent.len(),
        0,
        "send() should not be called when streaming succeeds, got {} calls",
        sent.len()
    );

    manager.stop().await;
}

/// Test that a non-streaming adapter falls back to `send()` even when the
/// kernel handle supports streaming.
#[tokio::test]
async fn test_bridge_non_streaming_adapter_falls_back_to_send() {
    let agent_id = AgentId::new();
    let handle = Arc::new(MockStreamingHandle::new(vec![(
        agent_id,
        "basic".to_string(),
    )]));
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("user1".to_string(), agent_id);

    // Use the plain MockAdapter which does NOT support streaming
    let (adapter, tx) = MockAdapter::new("basic-adapter", ChannelType::Discord);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_text_msg(
        ChannelType::Discord,
        "user1",
        "no streaming here",
    ))
    .await
    .unwrap();

    wait_until("non-streaming fallback send", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;

    // Regular send() should have been called since the adapter doesn't support streaming
    let sent = adapter_ref.get_sent();
    assert_eq!(
        sent.len(),
        1,
        "Expected 1 sent response, got {}",
        sent.len()
    );
    assert_eq!(sent[0].0, "user1");
    assert!(
        sent[0].1.contains("no streaming here"),
        "Response should contain echo, got: {}",
        sent[0].1
    );

    manager.stop().await;
}

/// Test that the default `send_streaming` implementation on `ChannelAdapter`
/// collects all deltas and sends the assembled text via `send()`.
#[tokio::test]
async fn test_default_send_streaming_collects_and_sends() {
    // The default `send_streaming` on ChannelAdapter collects all deltas
    // then calls `self.send()`. We test this using the plain MockAdapter
    // (which does NOT override send_streaming) by calling it directly.

    let (adapter, _tx) = MockAdapter::new("default-stream", ChannelType::Slack);
    let user = ChannelUser {
        platform_id: "u1".to_string(),
        display_name: "Tester".to_string(),
        librefang_user: None,
    };

    let (delta_tx, delta_rx) = mpsc::channel::<String>(16);

    // Send deltas in a background task
    tokio::spawn(async move {
        for word in &["Hello", " ", "world", "!"] {
            delta_tx.send(word.to_string()).await.unwrap();
        }
        // drop delta_tx to close the channel
    });

    // Call the default send_streaming implementation
    adapter.send_streaming(&user, delta_rx, None).await.unwrap();

    // The default impl should have called send() with the full assembled text
    let sent = adapter.get_sent();
    assert_eq!(sent.len(), 1, "Expected 1 sent message, got {}", sent.len());
    assert_eq!(sent[0].0, "u1");
    assert_eq!(sent[0].1, "Hello world!");
}

// ---------------------------------------------------------------------------
// Mock Handle that emits PROGRESS lines on the streaming-with-status path.
// ---------------------------------------------------------------------------

/// MockHandle whose `send_message_streaming_with_sender_status` synthesises
/// a delta stream containing a "🔧 tool_name" progress line followed by the
/// model's prose — mirroring what `start_stream_text_bridge_with_status`
/// would produce in production. Lets us verify that the
/// dispatch_message non-streaming-adapter branch (V2) actually surfaces
/// progress markers to adapters like Discord/Slack/Matrix.
struct MockProgressHandle {
    agents: Mutex<Vec<(AgentId, String)>>,
}

impl MockProgressHandle {
    fn new(agents: Vec<(AgentId, String)>) -> Self {
        Self {
            agents: Mutex::new(agents),
        }
    }
}

#[async_trait]
impl ChannelBridgeHandle for MockProgressHandle {
    async fn send_message(&self, _agent_id: AgentId, message: &str) -> Result<String, String> {
        Ok(format!("Echo: {message}"))
    }

    async fn find_agent_by_name(&self, name: &str) -> Result<Option<AgentId>, String> {
        let agents = self.agents.lock().unwrap();
        Ok(agents.iter().find(|(_, n)| n == name).map(|(id, _)| *id))
    }

    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(self.agents.lock().unwrap().clone())
    }

    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("mock: spawn not implemented".to_string())
    }

    async fn send_message_streaming_with_sender_status(
        &self,
        _agent_id: AgentId,
        _message: &str,
        _sender: &librefang_channels::types::SenderContext,
    ) -> Result<
        (
            mpsc::Receiver<String>,
            tokio::sync::oneshot::Receiver<Result<(), String>>,
        ),
        String,
    > {
        let (tx, rx) = mpsc::channel(16);
        let (status_tx, status_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            // Mirror what start_stream_text_bridge would inject for a real
            // ToolUseStart followed by post-tool prose.
            let _ = tx.send("\n\n🔧 `web_search`\n".to_string()).await;
            let _ = tx.send("Found 3 results.".to_string()).await;
            drop(tx);
            let _ = status_tx.send(Ok(()));
        });
        Ok((rx, status_rx))
    }
    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {
        // Test mock: no event bus to forward to.
    }
}

/// Verify that a non-streaming adapter (Discord/Slack/Matrix/...) receives
/// the progress markers as part of the consolidated response message.
/// This is the V2 contract: progress is surfaced on every channel, not
/// just Telegram, via the shared dispatch_message → streaming-with-status
/// → send_response pipeline.
#[tokio::test]
async fn test_bridge_non_streaming_adapter_sees_progress_markers() {
    let agent_id = AgentId::new();
    let handle: Arc<dyn ChannelBridgeHandle> = Arc::new(MockProgressHandle::new(vec![(
        agent_id,
        "tool-user".to_string(),
    )]));
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("user1".to_string(), agent_id);

    let (adapter, tx) = MockAdapter::new("discord-mock", ChannelType::Discord);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_text_msg(
        ChannelType::Discord,
        "user1",
        "search for rust async",
    ))
    .await
    .unwrap();

    // Wait for the consolidated reply to land.
    wait_until("progress marker reply", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;

    let sent = adapter_ref.get_sent();
    assert_eq!(
        sent.len(),
        1,
        "Expected 1 consolidated reply, got {}",
        sent.len()
    );
    assert_eq!(sent[0].0, "user1");
    assert!(
        sent[0].1.contains("🔧") && sent[0].1.contains("web_search"),
        "Expected progress marker in non-streaming reply, got: {:?}",
        sent[0].1
    );
    assert!(
        sent[0].1.contains("Found 3 results."),
        "Expected post-tool prose in reply, got: {:?}",
        sent[0].1
    );

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// ToolUse lifecycle reaction on the non-streaming-adapter path (#6451)
// ---------------------------------------------------------------------------
//
// The non-streaming-adapter branch of `dispatch_message` mirrors the streaming
// path: each `\n\n🔧 <tool>\n\n` marker in the accumulated delta stream is
// surfaced as an `AgentPhase::ToolUse` reaction via `send_reaction`, so a
// non-streaming adapter that consumes reactions (the Slack sidecar's
// multi-step task display) can build a per-tool step list.
// `test_bridge_non_streaming_adapter_sees_progress_markers` above only asserts
// the marker text lands in the consolidated reply — it never exercises the
// reaction call. This test records reactions through a non-streaming adapter
// and asserts the ToolUse phase (carrying the tool name) reaches
// `send_reaction`.

/// Non-streaming adapter that records every lifecycle reaction it receives.
/// Mirrors `MockAdapter` (also non-streaming) but captures the reactions the
/// default no-op `send_reaction` would otherwise drop.
struct ReactionRecordingAdapter {
    name: String,
    channel_type: ChannelType,
    rx: Mutex<Option<mpsc::Receiver<ChannelMessage>>>,
    /// Every reaction, paired with the `message_id` it targeted.
    /// The id is what the Slack sidecar keys its receipt on (#6731), so a test that asserts "this message got no reaction" needs it recorded.
    reactions: Arc<Mutex<Vec<(String, LifecycleReaction)>>>,
    shutdown_tx: watch::Sender<bool>,
}

impl ReactionRecordingAdapter {
    fn new(name: &str, channel_type: ChannelType) -> (Arc<Self>, mpsc::Sender<ChannelMessage>) {
        let (tx, rx) = mpsc::channel(256);
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let a = Arc::new(Self {
            name: name.to_string(),
            channel_type,
            rx: Mutex::new(Some(rx)),
            reactions: Arc::new(Mutex::new(Vec::new())),
            shutdown_tx,
        });
        (a, tx)
    }

    fn get_reactions(&self) -> Vec<LifecycleReaction> {
        self.reactions
            .lock()
            .unwrap()
            .iter()
            .map(|(_, r)| r.clone())
            .collect()
    }

    /// Phases recorded for one `message_id`, in arrival order.
    fn phases_for(&self, message_id: &str) -> Vec<AgentPhase> {
        self.reactions
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| id == message_id)
            .map(|(_, r)| r.phase.clone())
            .collect()
    }
}

#[async_trait]
impl ChannelAdapter for ReactionRecordingAdapter {
    fn name(&self) -> &str {
        &self.name
    }
    fn channel_type(&self) -> ChannelType {
        self.channel_type.clone()
    }
    async fn start(
        &self,
    ) -> Result<
        Pin<Box<dyn Stream<Item = ChannelMessage> + Send>>,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        let rx = self
            .rx
            .lock()
            .unwrap()
            .take()
            .expect("start() called more than once");
        Ok(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)))
    }
    async fn send(
        &self,
        _user: &ChannelUser,
        _content: ChannelContent,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }
    async fn send_reaction(
        &self,
        _user: &ChannelUser,
        message_id: &str,
        reaction: &LifecycleReaction,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.reactions
            .lock()
            .unwrap()
            .push((message_id.to_string(), reaction.clone()));
        Ok(())
    }
    async fn stop(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let _ = self.shutdown_tx.send(true);
        Ok(())
    }
}

/// Handle whose streaming API emits a tool marker delta in the exact shape
/// `extract_tool_marker_name` recognizes — a standalone `tx.send` of
/// `\n\n🔧 <tool>\n\n`, matching the real producer
/// (`channel_bridge.rs`: `format!("\n\n🔧 {pretty}\n\n")`). `MockProgressHandle`
/// above deliberately emits a differently-shaped marker (single trailing
/// newline, backticks) that does NOT match, so it can drive the text-in-reply
/// assertion but not the reaction assertion.
struct MockToolReactionHandle {
    agents: Mutex<Vec<(AgentId, String)>>,
}

impl MockToolReactionHandle {
    fn new(agents: Vec<(AgentId, String)>) -> Self {
        Self {
            agents: Mutex::new(agents),
        }
    }
}

#[async_trait]
impl ChannelBridgeHandle for MockToolReactionHandle {
    async fn send_message(&self, _agent_id: AgentId, message: &str) -> Result<String, String> {
        Ok(format!("Echo: {message}"))
    }

    async fn find_agent_by_name(&self, name: &str) -> Result<Option<AgentId>, String> {
        let agents = self.agents.lock().unwrap();
        Ok(agents.iter().find(|(_, n)| n == name).map(|(id, _)| *id))
    }

    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(self.agents.lock().unwrap().clone())
    }

    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("mock: spawn not implemented".to_string())
    }

    async fn send_message_streaming_with_sender_status(
        &self,
        _agent_id: AgentId,
        _message: &str,
        _sender: &librefang_channels::types::SenderContext,
    ) -> Result<
        (
            mpsc::Receiver<String>,
            tokio::sync::oneshot::Receiver<Result<(), String>>,
        ),
        String,
    > {
        let (tx, rx) = mpsc::channel(16);
        let (status_tx, status_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            // Standalone marker delta in the exact shape the api bridge injects
            // on `ToolUseStart` — must be its own `tx.send` with blank lines on
            // both sides for `extract_tool_marker_name` to recognize it.
            let _ = tx.send("\n\n🔧 web_search\n\n".to_string()).await;
            let _ = tx.send("Found 3 results.".to_string()).await;
            drop(tx);
            let _ = status_tx.send(Ok(()));
        });
        Ok((rx, status_rx))
    }
    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {}
}

/// A non-streaming adapter must receive the per-tool `AgentPhase::ToolUse`
/// reaction (carrying the tool name) followed by the terminal `Done` reaction.
/// This locks the non-streaming-adapter lifecycle emission that #6451 added so
/// the Slack sidecar's step list keeps getting per-tool signals.
#[tokio::test]
async fn test_non_streaming_adapter_receives_tool_use_reaction() {
    let agent_id = AgentId::new();
    let handle: Arc<dyn ChannelBridgeHandle> = Arc::new(MockToolReactionHandle::new(vec![(
        agent_id,
        "tool-user".to_string(),
    )]));
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("user1".to_string(), agent_id);

    let (adapter, tx) = ReactionRecordingAdapter::new("slack-mock", ChannelType::Slack);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_text_msg(
        ChannelType::Slack,
        "user1",
        "search for rust async",
    ))
    .await
    .unwrap();

    // Wait until the ToolUse reaction lands.
    wait_until("tool_use reaction", || {
        adapter_ref
            .get_reactions()
            .iter()
            .any(|r| matches!(&r.phase, AgentPhase::ToolUse { .. }))
    })
    .await;

    let reactions = adapter_ref.get_reactions();
    let tool_use = reactions
        .iter()
        .find(|r| matches!(&r.phase, AgentPhase::ToolUse { .. }))
        .expect("a ToolUse reaction should have reached send_reaction");
    match &tool_use.phase {
        AgentPhase::ToolUse { tool_name } => {
            assert_eq!(
                tool_name, "web_search",
                "ToolUse reaction must carry the tool name extracted from the marker"
            );
        }
        other => panic!("expected ToolUse phase, got {other:?}"),
    }

    // The turn still terminates with a Done reaction after the tool phase.
    wait_until("done reaction", || {
        adapter_ref
            .get_reactions()
            .iter()
            .any(|r| matches!(&r.phase, AgentPhase::Done))
    })
    .await;

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// Group gating emits NO lifecycle reaction (#6731)
// ---------------------------------------------------------------------------
//
// The Slack sidecar's eyes/check receipt keys off the `Queued` lifecycle phase rather than off receiving a message, which is only correct if a message the bridge declines to answer produces no lifecycle signal at all.
// Mention-only group gating is the path #6731 was reported on: `dispatch_message` returns at the `!should_process_group_message` arm, well before the first `send_lifecycle_reaction(Queued)` call.
// This test pins that contract so a future refactor that moved the reaction above the gate would resurrect the permanently-stuck eyes on the Slack side.

/// Handle that reports `group_policy = mention_only` as a per-agent override, the way an `agent.toml` `[channel_overrides]` block does.
/// The trait default returns `None`, so without this the bridge sees no policy and processes every group message.
struct MockMentionOnlyHandle {
    agents: Mutex<Vec<(AgentId, String)>>,
}

impl MockMentionOnlyHandle {
    fn new(agents: Vec<(AgentId, String)>) -> Self {
        Self {
            agents: Mutex::new(agents),
        }
    }
}

#[async_trait]
impl ChannelBridgeHandle for MockMentionOnlyHandle {
    async fn send_message(&self, _agent_id: AgentId, message: &str) -> Result<String, String> {
        Ok(format!("Echo: {message}"))
    }

    async fn find_agent_by_name(&self, name: &str) -> Result<Option<AgentId>, String> {
        let agents = self.agents.lock().unwrap();
        Ok(agents.iter().find(|(_, n)| n == name).map(|(id, _)| *id))
    }

    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(self.agents.lock().unwrap().clone())
    }

    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("mock: spawn not implemented".to_string())
    }

    async fn agent_channel_overrides(&self, _agent_id: AgentId) -> Option<ChannelOverrides> {
        Some(ChannelOverrides {
            group_policy: Some(librefang_types::config::GroupPolicy::MentionOnly),
            ..Default::default()
        })
    }

    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {}
}

/// Build a group message with an explicit platform message id, so a test can tell one message's reactions from another's.
fn make_group_msg(
    channel: ChannelType,
    group_id: &str,
    message_id: &str,
    text: &str,
    was_mentioned: bool,
) -> ChannelMessage {
    let mut metadata = HashMap::new();
    if was_mentioned {
        metadata.insert("was_mentioned".to_string(), serde_json::json!(true));
    }
    ChannelMessage {
        channel,
        platform_message_id: message_id.to_string(),
        sender: ChannelUser {
            platform_id: group_id.to_string(),
            display_name: "GroupUser".to_string(),
            librefang_user: None,
        },
        content: ChannelContent::Text(text.to_string()),
        target_agent: None,
        timestamp: chrono::Utc::now(),
        is_group: true,
        thread_id: None,
        metadata,
    }
}

#[tokio::test]
async fn test_group_gating_skip_emits_no_lifecycle_reaction_6731() {
    let agent_id = AgentId::new();
    let handle: Arc<dyn ChannelBridgeHandle> = Arc::new(MockMentionOnlyHandle::new(vec![(
        agent_id,
        "gated".to_string(),
    )]));
    let router = Arc::new(AgentRouter::new());
    // Group messages resolve on `sender.platform_id`, which for a group is the chat id (see `resolve_or_fallback`'s binding-keys comment).
    router.set_user_default("G01".to_string(), agent_id);

    let (adapter, tx) = ReactionRecordingAdapter::new("slack-mock", ChannelType::Slack);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    // Unaddressed first, then an addressed one.
    // Both are dispatched on the same serialized adapter stream, so once the addressed message has reached its terminal phase the unaddressed one has had its full turn to produce a reaction — no sleeps needed to prove the absence.
    tx.send(make_group_msg(
        ChannelType::Slack,
        "G01",
        "skip-1",
        "just chatting among ourselves",
        false,
    ))
    .await
    .unwrap();
    tx.send(make_group_msg(
        ChannelType::Slack,
        "G01",
        "pass-1",
        "hey bot, do the thing",
        true,
    ))
    .await
    .unwrap();

    // Positive control: the addressed message really did run a turn, so the harness and the override are both wired correctly.
    wait_until("done reaction for the addressed message", || {
        adapter_ref
            .phases_for("pass-1")
            .iter()
            .any(|p| matches!(p, AgentPhase::Done))
    })
    .await;

    // The gated-out message never got a lifecycle signal, so the Slack sidecar never adds an eyes it would have no way to clear.
    assert!(
        adapter_ref.phases_for("skip-1").is_empty(),
        "a mention-only-gated group message must produce no lifecycle reaction, got {:?}",
        adapter_ref.phases_for("skip-1")
    );

    manager.stop().await;
}

#[tokio::test]
async fn test_group_gating_pass_emits_queued_then_done_6731() {
    let agent_id = AgentId::new();
    let handle: Arc<dyn ChannelBridgeHandle> = Arc::new(MockMentionOnlyHandle::new(vec![(
        agent_id,
        "gated".to_string(),
    )]));
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("G01".to_string(), agent_id);

    let (adapter, tx) = ReactionRecordingAdapter::new("slack-mock", ChannelType::Slack);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_group_msg(
        ChannelType::Slack,
        "G01",
        "pass-1",
        "hey bot, do the thing",
        true,
    ))
    .await
    .unwrap();

    wait_until("done reaction", || {
        adapter_ref
            .phases_for("pass-1")
            .iter()
            .any(|p| matches!(p, AgentPhase::Done))
    })
    .await;

    // Queued must arrive, and arrive first: it is what the Slack sidecar hangs the eyes on, and a Done without a preceding Queued would leave a turn with a check and no in-progress marker.
    let phases = adapter_ref.phases_for("pass-1");
    assert!(
        matches!(phases.first(), Some(AgentPhase::Queued)),
        "the first lifecycle phase of a dispatched turn must be Queued, got {phases:?}"
    );
    assert!(
        matches!(phases.last(), Some(AgentPhase::Done)),
        "a successful turn must end on Done, got {phases:?}"
    );

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// Mock adapter that ALWAYS fails send_streaming — used to exercise the
// buffered_text fallback branch that V2 added.
// ---------------------------------------------------------------------------

struct MockFailingStreamingAdapter {
    name: String,
    channel_type: ChannelType,
    rx: Mutex<Option<mpsc::Receiver<ChannelMessage>>>,
    sent: Arc<Mutex<Vec<(String, String)>>>,
    shutdown_tx: watch::Sender<bool>,
}

impl MockFailingStreamingAdapter {
    fn new(name: &str, channel_type: ChannelType) -> (Arc<Self>, mpsc::Sender<ChannelMessage>) {
        let (tx, rx) = mpsc::channel(256);
        let (shutdown_tx, _) = watch::channel(false);
        let a = Arc::new(Self {
            name: name.to_string(),
            channel_type,
            rx: Mutex::new(Some(rx)),
            sent: Arc::new(Mutex::new(Vec::new())),
            shutdown_tx,
        });
        (a, tx)
    }

    fn get_sent(&self) -> Vec<(String, String)> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl ChannelAdapter for MockFailingStreamingAdapter {
    fn name(&self) -> &str {
        &self.name
    }
    fn channel_type(&self) -> ChannelType {
        self.channel_type.clone()
    }
    async fn start(
        &self,
    ) -> Result<
        Pin<Box<dyn Stream<Item = ChannelMessage> + Send>>,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        let rx = self.rx.lock().unwrap().take().expect("start once");
        Ok(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)))
    }
    async fn send(
        &self,
        user: &ChannelUser,
        content: ChannelContent,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if let ChannelContent::Text(text) = content {
            self.sent
                .lock()
                .unwrap()
                .push((user.platform_id.clone(), text));
        }
        Ok(())
    }
    async fn stop(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let _ = self.shutdown_tx.send(true);
        Ok(())
    }
    fn supports_streaming(&self) -> bool {
        true
    }
    async fn send_streaming(
        &self,
        _user: &ChannelUser,
        mut delta_rx: mpsc::Receiver<String>,
        _thread_id: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // Drain so the bridge's tee task can populate buffered_text, then fail.
        while delta_rx.recv().await.is_some() {}
        Err("simulated transport failure".into())
    }
}

// ---------------------------------------------------------------------------
// Mock handle that emits some progress/text deltas and then reports a
// terminal kernel error via the `_status` oneshot — exercises the
// "send_streaming Err + kernel Err" outcome on the Telegram-style path.
// ---------------------------------------------------------------------------

struct MockKernelErrorHandle {
    agents: Mutex<Vec<(AgentId, String)>>,
}

impl MockKernelErrorHandle {
    fn new(agents: Vec<(AgentId, String)>) -> Self {
        Self {
            agents: Mutex::new(agents),
        }
    }
}

#[async_trait]
impl ChannelBridgeHandle for MockKernelErrorHandle {
    async fn send_message(&self, _agent_id: AgentId, message: &str) -> Result<String, String> {
        Ok(format!("Echo: {message}"))
    }
    async fn find_agent_by_name(&self, name: &str) -> Result<Option<AgentId>, String> {
        let agents = self.agents.lock().unwrap();
        Ok(agents.iter().find(|(_, n)| n == name).map(|(id, _)| *id))
    }
    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(self.agents.lock().unwrap().clone())
    }
    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("mock: spawn not implemented".to_string())
    }
    async fn send_message_streaming_with_sender_status(
        &self,
        _agent_id: AgentId,
        _message: &str,
        _sender: &librefang_channels::types::SenderContext,
    ) -> Result<
        (
            mpsc::Receiver<String>,
            tokio::sync::oneshot::Receiver<Result<(), String>>,
        ),
        String,
    > {
        let (tx, rx) = mpsc::channel(16);
        let (status_tx, status_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _ = tx.send("\n\n🔧 `web_search`\n".to_string()).await;
            let _ = tx.send("partial answer".to_string()).await;
            drop(tx);
            // Report kernel failure AFTER the text channel drains —
            // mirrors how start_stream_text_bridge_with_status orders its
            // sends in production.
            let _ = status_tx.send(Err("rate limit hit".to_string()));
        });
        Ok((rx, status_rx))
    }
    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {
        // Test mock: no event bus to forward to.
    }
}

/// Exercises the Telegram-path 4th outcome introduced in V2:
///   send_streaming Err + kernel Err
/// Expected behavior:
///   - No fallback `send()` call is made (kernel errored AND adapter
///     opts into suppress_error_responses below — but even without that,
///     buffer is consumed by drain).
///   - `record_delivery` is called with success=false.
///
/// We construct a streaming adapter whose `send_streaming` always returns
/// Err and whose handle reports a kernel error after the stream drains.
/// The bridge should detect both failures and route to the AgentPhase::Error
/// branch; the buffered fallback should NOT post anything because there is
/// no clean output to deliver.
#[tokio::test]
async fn test_bridge_streaming_adapter_kernel_and_transport_both_fail() {
    let agent_id = AgentId::new();
    let handle: Arc<dyn ChannelBridgeHandle> = Arc::new(MockKernelErrorHandle::new(vec![(
        agent_id,
        "rate-limited".to_string(),
    )]));
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("user1".to_string(), agent_id);

    let (adapter, tx) = MockFailingStreamingAdapter::new("flaky-telegram", ChannelType::Telegram);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_text_msg(ChannelType::Telegram, "user1", "go search"))
        .await
        .unwrap();

    wait_until("kernel+transport fail fallback", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;

    let sent = adapter_ref.get_sent();
    // The fallback path delivers buffered text via send_response (NOT
    // suppressed because Telegram is not in suppress_error_responses).
    // It must label the fallback delivery with the kernel error string so
    // metrics reflect "kernel failed" — but the user-facing text still
    // contains the partial output we accumulated.
    assert_eq!(
        sent.len(),
        1,
        "Expected exactly one fallback send() containing the buffered text, got {}",
        sent.len()
    );
    assert!(
        sent[0].1.contains("partial answer"),
        "Fallback text should include the deltas accumulated before failure, got: {:?}",
        sent[0].1
    );
    assert!(
        sent[0].1.contains("🔧"),
        "Fallback text should preserve progress markers, got: {:?}",
        sent[0].1
    );

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// Mock handle that emits text deltas + reports kernel SUCCESS via the
// status oneshot. Combined with MockFailingStreamingAdapter (always
// returns Err on send_streaming) this exercises the V3 Bug 1 fix:
// outcome 3 = send_streaming Err + kernel Ok must record_delivery as
// success=true with NO err string (the fallback send_response delivered
// the buffered text; the transport-side stream error is not relevant to
// delivery accounting).
// ---------------------------------------------------------------------------

type DeliveryLog = Arc<Mutex<Vec<(bool, Option<String>)>>>;

struct MockKernelOkHandle {
    agents: Mutex<Vec<(AgentId, String)>>,
    /// Captures every record_delivery call so the test can assert on
    /// (success, err) pairing, which is the exact contract Bug 1 broke.
    deliveries: DeliveryLog,
}

impl MockKernelOkHandle {
    fn new(agents: Vec<(AgentId, String)>) -> Self {
        Self {
            agents: Mutex::new(agents),
            deliveries: Arc::new(Mutex::new(Vec::new())),
        }
    }
    fn deliveries(&self) -> Vec<(bool, Option<String>)> {
        self.deliveries.lock().unwrap().clone()
    }
}

#[async_trait]
impl ChannelBridgeHandle for MockKernelOkHandle {
    async fn send_message(&self, _agent_id: AgentId, message: &str) -> Result<String, String> {
        Ok(format!("Echo: {message}"))
    }
    async fn find_agent_by_name(&self, name: &str) -> Result<Option<AgentId>, String> {
        let agents = self.agents.lock().unwrap();
        Ok(agents.iter().find(|(_, n)| n == name).map(|(id, _)| *id))
    }
    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(self.agents.lock().unwrap().clone())
    }
    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("mock: spawn not implemented".to_string())
    }
    async fn record_delivery(
        &self,
        _agent_id: AgentId,
        _channel: &str,
        _recipient: &str,
        success: bool,
        error: Option<&str>,
        _thread_id: Option<&str>,
    ) {
        self.deliveries
            .lock()
            .unwrap()
            .push((success, error.map(String::from)));
    }
    async fn send_message_streaming_with_sender_status(
        &self,
        _agent_id: AgentId,
        _message: &str,
        _sender: &librefang_channels::types::SenderContext,
    ) -> Result<
        (
            mpsc::Receiver<String>,
            tokio::sync::oneshot::Receiver<Result<(), String>>,
        ),
        String,
    > {
        let (tx, rx) = mpsc::channel(16);
        let (status_tx, status_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _ = tx.send("clean reply text".to_string()).await;
            drop(tx);
            // Kernel succeeded — bridge.rs Bug 1 path must NOT smuggle
            // the transport-side send_streaming error into the record's
            // err field.
            let _ = status_tx.send(Ok(()));
        });
        Ok((rx, status_rx))
    }
    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {
        // Test mock: no event bus to forward to.
    }
}

/// Bug 1 (review-driven fix): the Telegram-path outcome 3
///   send_streaming Err + kernel Ok
/// previously recorded delivery as (success=true, err=Some(stream_e)).
/// Success=true + err=Some is a contradictory metric — when the kernel
/// succeeded and the fallback send_response delivered the real reply,
/// the transport-side stream error is irrelevant. After the fix, err
/// must be None whenever success=true.
#[tokio::test]
async fn test_bridge_streaming_adapter_kernel_ok_transport_fail_records_clean_success() {
    let agent_id = AgentId::new();
    let handle_concrete = Arc::new(MockKernelOkHandle::new(vec![(
        agent_id,
        "happy-agent".to_string(),
    )]));
    let handle: Arc<dyn ChannelBridgeHandle> = handle_concrete.clone();
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("user1".to_string(), agent_id);

    let (adapter, tx) = MockFailingStreamingAdapter::new("flaky-telegram-2", ChannelType::Telegram);
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_text_msg(ChannelType::Telegram, "user1", "ping"))
        .await
        .unwrap();

    wait_until("kernel-ok transport-fail fallback", || {
        !adapter_ref.get_sent().is_empty() && !handle_concrete.deliveries().is_empty()
    })
    .await;

    // Fallback send_response must have delivered the text.
    let sent = adapter_ref.get_sent();
    assert_eq!(
        sent.len(),
        1,
        "Expected fallback send to fire when send_streaming Err'd, got {}",
        sent.len()
    );
    assert!(
        sent[0].1.contains("clean reply text"),
        "Fallback should deliver the buffered text, got: {:?}",
        sent[0].1
    );

    // The metric contract: success=true MUST come with err=None.
    let deliveries = handle_concrete.deliveries();
    assert_eq!(
        deliveries.len(),
        1,
        "Expected exactly one record_delivery call, got {}",
        deliveries.len()
    );
    let (success, err) = &deliveries[0];
    assert!(
        *success,
        "Kernel succeeded — record_delivery success must be true, got {success}"
    );
    assert!(
        err.is_none(),
        "When kernel succeeded the transport stream error must NOT leak into the err field, got {err:?}"
    );

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// Approval listener (#4875)
// ---------------------------------------------------------------------------
//
// Regression coverage for `BridgeManager::start_approval_listener`: prior to
// #4875 the listener was dead code (no caller in the codebase), so approval
// requests fired by the kernel never reached channel adapters.

/// Mock kernel handle that exposes a real `tokio::broadcast` channel as its
/// event bus. The accompanying `sender` lets tests inject `Event` instances
/// as if the kernel had emitted them.
struct EventBusHandle {
    sender: tokio::sync::broadcast::Sender<Arc<librefang_types::event::Event>>,
}

impl EventBusHandle {
    fn new() -> (
        Self,
        tokio::sync::broadcast::Sender<Arc<librefang_types::event::Event>>,
    ) {
        let (sender, _) = tokio::sync::broadcast::channel(16);
        (
            Self {
                sender: sender.clone(),
            },
            sender,
        )
    }
}

#[async_trait]
impl ChannelBridgeHandle for EventBusHandle {
    async fn send_message(&self, _agent_id: AgentId, _message: &str) -> Result<String, String> {
        Err("not used by approval-listener test".to_string())
    }

    async fn find_agent_by_name(&self, _name: &str) -> Result<Option<AgentId>, String> {
        Ok(None)
    }

    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(Vec::new())
    }

    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("not used by approval-listener test".to_string())
    }

    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {}

    async fn subscribe_events(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<Arc<librefang_types::event::Event>>> {
        Some(self.sender.subscribe())
    }
}

/// Mock adapter that overrides `notification_recipients()` to expose a
/// configured operator user, mirroring how a sidecar adapter exposes its
/// `allowed_users`. Optionally carries an `account_id` so the bridge's
/// approval scoping (#4985) can resolve the right router channel key for
/// multi-bot configurations.
struct NotifyingAdapter {
    name: String,
    recipients: Vec<ChannelUser>,
    sent: Arc<Mutex<Vec<(String, String)>>>,
    account_id: Option<String>,
    /// The transport-reported alias (`ready` account id) of a sidecar whose
    /// config name is `account_id` — the value it may stamp into inbound
    /// `metadata["account_id"]` (#8418).
    reported_account_id: Option<String>,
    channel_type: ChannelType,
    /// Every `send` fails, the way a Telegram bot that is not a member of the
    /// target chat fails. The attempt is still recorded, so a test can assert
    /// both that the adapter tried and that the listener did not count the
    /// attempt as coverage (#8228).
    fail_sends: bool,
}

impl NotifyingAdapter {
    fn new(name: &str, recipients: Vec<ChannelUser>) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_string(),
            recipients,
            sent: Arc::new(Mutex::new(Vec::new())),
            account_id: None,
            reported_account_id: None,
            channel_type: ChannelType::Telegram,
            fail_sends: false,
        })
    }

    fn with_account(name: &str, account_id: &str, recipients: Vec<ChannelUser>) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_string(),
            recipients,
            sent: Arc::new(Mutex::new(Vec::new())),
            account_id: Some(account_id.to_string()),
            reported_account_id: None,
            channel_type: ChannelType::Telegram,
            fail_sends: false,
        })
    }

    /// Like `with_account`, but the transport reports a different account id
    /// in its `ready` event — the dingtalk / email / google_chat shape where
    /// the config name and the inbound-stamped `metadata["account_id"]`
    /// diverge (#8418).
    fn with_reported_account(
        name: &str,
        account_id: &str,
        reported_account_id: &str,
        recipients: Vec<ChannelUser>,
    ) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_string(),
            recipients,
            sent: Arc::new(Mutex::new(Vec::new())),
            account_id: Some(account_id.to_string()),
            reported_account_id: Some(reported_account_id.to_string()),
            channel_type: ChannelType::Telegram,
            fail_sends: false,
        })
    }

    /// Like `with_account`, but every send fails.
    fn failing_with_account(name: &str, account_id: &str) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_string(),
            recipients: Vec::new(),
            sent: Arc::new(Mutex::new(Vec::new())),
            account_id: Some(account_id.to_string()),
            reported_account_id: None,
            channel_type: ChannelType::Telegram,
            fail_sends: true,
        })
    }

    /// Build an adapter on a non-Telegram channel type with an `account_id`
    /// override — used by the scoping regression test that pins the
    /// listener's key construction is not Telegram-specific.
    fn with_channel_and_account(
        name: &str,
        channel_type: ChannelType,
        account_id: &str,
        recipients: Vec<ChannelUser>,
    ) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_string(),
            recipients,
            sent: Arc::new(Mutex::new(Vec::new())),
            account_id: Some(account_id.to_string()),
            reported_account_id: None,
            channel_type,
            fail_sends: false,
        })
    }

    fn get_sent(&self) -> Vec<(String, String)> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl ChannelAdapter for NotifyingAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn channel_type(&self) -> ChannelType {
        self.channel_type.clone()
    }

    async fn start(
        &self,
    ) -> Result<
        Pin<Box<dyn Stream<Item = ChannelMessage> + Send>>,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        // No inbound messages — the listener test only exercises the outbound
        // notification path. Return an immediately-closed stream so
        // `start_adapter`'s dispatch loop is well-behaved.
        let (_tx, rx) = mpsc::channel::<ChannelMessage>(1);
        let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
        Ok(Box::pin(stream))
    }

    async fn send(
        &self,
        user: &ChannelUser,
        content: ChannelContent,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if let ChannelContent::Text(t) = content {
            self.sent
                .lock()
                .unwrap()
                .push((user.platform_id.clone(), t));
        }
        if self.fail_sends {
            return Err("simulated transport failure".into());
        }
        Ok(())
    }

    async fn stop(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }

    fn notification_recipients(&self) -> Vec<ChannelUser> {
        self.recipients.clone()
    }

    fn account_id(&self) -> Option<&str> {
        self.account_id.as_deref()
    }

    fn reported_account_id(&self) -> Option<&str> {
        self.reported_account_id.as_deref()
    }
}

/// End-to-end check: with the listener wired up, an `ApprovalRequested`
/// event flowing through the kernel's event bus reaches every channel
/// adapter's configured recipients with a formatted text notification.
#[tokio::test]
async fn test_approval_listener_delivers_to_configured_recipients() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);
    let agent_id = AgentId::new();
    // #4985: bind the channel default to the requesting agent so the scoping
    // check in the listener allows delivery through this adapter.
    let router = AgentRouter::new();
    router.set_channel_default("telegram".to_string(), agent_id);
    let router = Arc::new(router);
    let adapter = NotifyingAdapter::new(
        "telegram-mock",
        vec![ChannelUser {
            platform_id: "555".to_string(),
            display_name: String::new(),
            librefang_user: None,
        }],
    );
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();
    manager.start_approval_listener().await;

    // Subscribers join the broadcast lazily — give the listener task a tick
    // to wire itself up before we emit. Without this, the very first send()
    // would race the spawn and silently drop.
    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    let approval = ApprovalRequestedEvent {
        request_id: "abcdef0123456789".to_string(),
        agent_id: agent_id.0.to_string(),
        tool_name: "shell_exec".to_string(),
        description: "rm -rf /tmp/foo".to_string(),
        risk_level: "high".to_string(),
        ..Default::default()
    };
    let event = Arc::new(Event::new(
        AgentId::new(),
        EventTarget::System,
        EventPayload::ApprovalRequested(approval),
    ));
    event_tx
        .send(event)
        .expect("broadcast send: listener should be subscribed");

    wait_until("approval notification delivered", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;

    let sent = adapter_ref.get_sent();
    assert_eq!(sent.len(), 1, "expected one notification, got {sent:?}");
    let (to, text) = &sent[0];
    assert_eq!(to, "555", "notification went to wrong recipient");
    assert!(
        text.contains("abcdef01"),
        "notification should include 8-char approval id prefix, got: {text}"
    );
    assert!(
        text.contains("shell_exec"),
        "notification should name the tool, got: {text}"
    );
    assert!(
        text.contains("/approve") && text.contains("/reject"),
        "notification should include approve/reject hints, got: {text}"
    );

    manager.stop().await;
}

/// Adapter with no configured recipients (empty `allowed_users` equivalent)
/// must not crash the listener and must produce no `send()` calls — the
/// approval has nowhere to land on that channel.
#[tokio::test]
async fn test_approval_listener_skips_adapter_without_recipients() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);
    let agent_id = AgentId::new();
    let router = AgentRouter::new();
    router.set_channel_default("telegram".to_string(), agent_id);
    let router = Arc::new(router);
    let adapter = NotifyingAdapter::new("telegram-no-users", Vec::new());
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            AgentId::new(),
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "deadbeef".to_string(),
                agent_id: agent_id.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "ls".to_string(),
                risk_level: "low".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    // Give the listener task time to process the event and skip delivery.
    // 100ms is well above the in-process dispatch latency; a regression that
    // mistakenly sends to an empty recipient list would already have written
    // to `sent` by then.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        adapter_ref.get_sent().is_empty(),
        "adapter with no recipients must not receive notifications, got: {:?}",
        adapter_ref.get_sent()
    );

    manager.stop().await;
}

/// #4985 regression guard.
///
/// Before this fix, every `ApprovalRequested` event was broadcast to every
/// running adapter's notification recipients, regardless of which agent
/// triggered it — so a tool approval from agent A leaked into the bot/chat
/// of unrelated agent B. The fix scopes delivery through the router's
/// per-channel agent binding.
///
/// This test wires two adapters bound to two different agents via
/// `AgentRouter::set_channel_default` on account-qualified channel keys
/// (`telegram:bot-a` and `telegram:bot-b`), emits an approval for agent A,
/// and asserts that only adapter A's recipient received the notification.
#[tokio::test]
async fn test_approval_listener_scopes_delivery_to_requesting_agent_adapter() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_a = AgentId::new();
    let agent_b = AgentId::new();

    // Two Telegram bots in the same daemon, each bound to a different agent
    // via account-qualified channel keys — the same shape
    // channel_bridge.rs uses for multi-bot Telegram configs.
    let router = AgentRouter::new();
    router.set_channel_default("telegram:bot-a".to_string(), agent_a);
    router.set_channel_default("telegram:bot-b".to_string(), agent_b);
    let router = Arc::new(router);

    let adapter_a = NotifyingAdapter::with_account(
        "telegram",
        "bot-a",
        vec![ChannelUser {
            platform_id: "user-a".to_string(),
            display_name: String::new(),
            librefang_user: None,
        }],
    );
    let adapter_b = NotifyingAdapter::with_account(
        "telegram",
        "bot-b",
        vec![ChannelUser {
            platform_id: "user-b".to_string(),
            display_name: String::new(),
            librefang_user: None,
        }],
    );
    let adapter_a_ref = adapter_a.clone();
    let adapter_b_ref = adapter_b.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter_a.clone()).await.unwrap();
    manager.start_adapter(adapter_b.clone()).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    // Emit an approval triggered by agent A only.
    event_tx
        .send(Arc::new(Event::new(
            agent_a,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "abcdef0123456789".to_string(),
                agent_id: agent_a.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "rm -rf /tmp/foo".to_string(),
                risk_level: "high".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    wait_until("approval delivered to adapter A", || {
        !adapter_a_ref.get_sent().is_empty()
    })
    .await;

    // Give the listener some additional time to (incorrectly) deliver to
    // adapter B before asserting the negative. 100ms is well above the
    // in-process dispatch latency.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let sent_a = adapter_a_ref.get_sent();
    let sent_b = adapter_b_ref.get_sent();

    assert_eq!(
        sent_a.len(),
        1,
        "adapter bound to requesting agent should receive exactly one approval notification, got: {sent_a:?}"
    );
    assert_eq!(
        sent_a[0].0, "user-a",
        "approval should land in adapter A's configured recipient"
    );
    assert!(
        sent_b.is_empty(),
        "#4985: adapter bound to a DIFFERENT agent must NOT receive the approval notification, got: {sent_b:?}"
    );

    manager.stop().await;
}

/// #8160 regression: direct routing carries only the channel type, so it must
/// still honor each adapter's account-qualified agent binding. Otherwise every
/// adapter of the same type sends the approval keyboard to the originating
/// chat, even when that adapter belongs to a different agent.
#[tokio::test]
async fn test_approval_listener_direct_route_scopes_to_requesting_agent_adapter() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_a = AgentId::new();
    let agent_b = AgentId::new();
    let router = AgentRouter::new();
    router.set_channel_default("telegram:bot-a".to_string(), agent_a);
    router.set_channel_default("telegram:bot-b".to_string(), agent_b);
    let router = Arc::new(router);

    let adapter_a = NotifyingAdapter::with_account("telegram-a", "bot-a", Vec::new());
    let adapter_b = NotifyingAdapter::with_account("telegram-b", "bot-b", Vec::new());
    let adapter_a_ref = adapter_a.clone();
    let adapter_b_ref = adapter_b.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter_a).await.unwrap();
    manager.start_adapter(adapter_b).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            agent_a,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "8160aaaa11112222".to_string(),
                agent_id: agent_a.0.to_string(),
                tool_name: "file_write".to_string(),
                description: "write a file".to_string(),
                risk_level: "high".to_string(),
                sender_id: Some("user-1".to_string()),
                channel: Some("telegram".to_string()),
                chat_id: Some("originating-chat".to_string()),
            }),
        )))
        .expect("broadcast send");

    wait_until("approval delivered through originating adapter", || {
        !adapter_a_ref.get_sent().is_empty()
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let sent_a = adapter_a_ref.get_sent();
    assert_eq!(
        sent_a.len(),
        1,
        "the adapter bound to the requesting agent should direct-route once: {sent_a:?}",
    );
    assert_eq!(sent_a[0].0, "originating-chat");
    assert!(
        adapter_b_ref.get_sent().is_empty(),
        "an adapter bound to another agent must not direct-route the same approval: {:?}",
        adapter_b_ref.get_sent(),
    );

    manager.stop().await;
}

/// #4985 follow-up: an adapter with no router binding (no
/// `channel_default` set for its channel key) is suppressed rather than
/// leaked to. Pre-fix code would have broadcast to it; the post-fix
/// listener treats "no bound agent" as "I cannot scope this safely, drop".
#[tokio::test]
async fn test_approval_listener_skips_unbound_adapter() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);
    let agent_id = AgentId::new();

    // Router has no channel_default for "telegram" — the adapter is
    // effectively unbound.
    let router = Arc::new(AgentRouter::new());

    let adapter = NotifyingAdapter::new(
        "telegram-unbound",
        vec![ChannelUser {
            platform_id: "operator".to_string(),
            display_name: String::new(),
            librefang_user: None,
        }],
    );
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            agent_id,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "feedface".to_string(),
                agent_id: agent_id.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "ls".to_string(),
                risk_level: "low".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        adapter_ref.get_sent().is_empty(),
        "unbound adapter must not receive approval notifications, got: {:?}",
        adapter_ref.get_sent()
    );

    manager.stop().await;
}

/// Defense-in-depth: a malformed `agent_id` on the event drops the
/// notification rather than reverting to the pre-fix broadcast.
///
/// Note: PR #4994 follow-up raised the log level for this branch from WARN
/// to ERROR (a misconfigured `require_approval` caller emitting a non-UUID
/// silently swallowed every approval — the failure mode #4875 was about).
/// The log-level assertion is left as a comment rather than a hard check
/// because `tracing_test` is not a dependency of `librefang-channels`;
/// introducing it just to assert level emission would inflate the test
/// dep graph for no real coverage gain.
#[tokio::test]
async fn test_approval_listener_drops_malformed_agent_id() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);
    let agent_id = AgentId::new();
    let router = AgentRouter::new();
    router.set_channel_default("telegram".to_string(), agent_id);
    let router = Arc::new(router);

    let adapter = NotifyingAdapter::new(
        "telegram-mock",
        vec![ChannelUser {
            platform_id: "555".to_string(),
            display_name: String::new(),
            librefang_user: None,
        }],
    );
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            AgentId::new(),
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "abcdef0123456789".to_string(),
                agent_id: "not-a-uuid".to_string(),
                tool_name: "shell_exec".to_string(),
                description: "rm -rf /tmp/foo".to_string(),
                risk_level: "high".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        adapter_ref.get_sent().is_empty(),
        "malformed agent_id must drop the notification rather than broadcast, got: {:?}",
        adapter_ref.get_sent()
    );

    manager.stop().await;
}

/// PR #4994 follow-up regression: in a mixed config (one single-bot adapter
/// + one account-qualified adapter on the same channel type), the
/// qualified adapter must NOT fall back to the bare-key binding. The bare
/// `telegram` default was set by the single-bot adapter for agent X; the
/// multi-bot adapter is not registered in `channel_defaults` and so MUST
/// receive nothing — pre-fix listener code did `account_id ?
/// qualified-lookup : bare-lookup` with `.or_else()` fallback to bare,
/// which leaked the approval to the multi-bot adapter when its requesting
/// agent happened to match the bare-key binding.
#[tokio::test]
async fn test_approval_listener_does_not_fall_back_from_qualified_to_bare_key() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();

    // Only the bare `telegram` key is bound. The account-qualified
    // `telegram:bot-b` key is intentionally absent.
    let router = AgentRouter::new();
    router.set_channel_default("telegram".to_string(), agent_x);
    let router = Arc::new(router);

    // Single-bot adapter: account_id = None → looked up under bare
    // `telegram` key, which IS bound to agent_x.
    let adapter_single = NotifyingAdapter::new(
        "telegram-single",
        vec![ChannelUser {
            platform_id: "user-single".to_string(),
            display_name: String::new(),
            librefang_user: None,
        }],
    );
    // Multi-bot adapter: account_id = Some("bot-b") → MUST look up under
    // `telegram:bot-b` only. No fallback to bare `telegram` is allowed,
    // otherwise an approval for agent_x leaks here too.
    let adapter_multi = NotifyingAdapter::with_account(
        "telegram-multi",
        "bot-b",
        vec![ChannelUser {
            platform_id: "user-multi".to_string(),
            display_name: String::new(),
            librefang_user: None,
        }],
    );
    let adapter_single_ref = adapter_single.clone();
    let adapter_multi_ref = adapter_multi.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter_single.clone()).await.unwrap();
    manager.start_adapter(adapter_multi.clone()).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            agent_x,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "deadbeef00000000".to_string(),
                agent_id: agent_x.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "rm -rf /tmp/foo".to_string(),
                risk_level: "high".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    wait_until("approval delivered to single-bot adapter", || {
        !adapter_single_ref.get_sent().is_empty()
    })
    .await;

    // 100ms grace window for an (incorrect) bare-fallback delivery before
    // asserting the negative — well above in-process dispatch latency.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let sent_single = adapter_single_ref.get_sent();
    let sent_multi = adapter_multi_ref.get_sent();

    assert_eq!(
        sent_single.len(),
        1,
        "single-bot adapter bound to agent_x via bare `telegram` key should receive the approval, got: {sent_single:?}"
    );
    assert!(
        sent_multi.is_empty(),
        "PR #4994: account-qualified adapter MUST NOT fall back to bare-key binding — the multi-bot adapter has no `telegram:bot-b` entry and must receive nothing, got: {sent_multi:?}"
    );

    manager.stop().await;
}

/// PR #4994 follow-up: the scoping mechanism is channel-type-agnostic.
/// Any adapter that overrides `account_id()` must produce a qualified key;
/// the listener must build the right key for any such adapter. This test
/// uses a mock adapter on `ChannelType::Discord` with
/// `account_id = Some("guild-1")` and asserts the qualified key
/// `discord:guild-1` is the one that gates delivery.
#[tokio::test]
async fn test_approval_listener_scopes_to_non_telegram_multibot_adapter() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_a = AgentId::new();
    let agent_b = AgentId::new();

    // Two Discord adapters bound to different agents via account-qualified
    // keys. Approval for agent A must only reach adapter A.
    let router = AgentRouter::new();
    router.set_channel_default("discord:guild-1".to_string(), agent_a);
    router.set_channel_default("discord:guild-2".to_string(), agent_b);
    let router = Arc::new(router);

    let adapter_a = NotifyingAdapter::with_channel_and_account(
        "discord-a",
        ChannelType::Discord,
        "guild-1",
        vec![ChannelUser {
            platform_id: "admin-a".to_string(),
            display_name: String::new(),
            librefang_user: None,
        }],
    );
    let adapter_b = NotifyingAdapter::with_channel_and_account(
        "discord-b",
        ChannelType::Discord,
        "guild-2",
        vec![ChannelUser {
            platform_id: "admin-b".to_string(),
            display_name: String::new(),
            librefang_user: None,
        }],
    );
    let adapter_a_ref = adapter_a.clone();
    let adapter_b_ref = adapter_b.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter_a.clone()).await.unwrap();
    manager.start_adapter(adapter_b.clone()).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            agent_a,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "cafef00d12345678".to_string(),
                agent_id: agent_a.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "rm -rf /tmp/foo".to_string(),
                risk_level: "high".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    wait_until("approval delivered to discord adapter A", || {
        !adapter_a_ref.get_sent().is_empty()
    })
    .await;

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let sent_a = adapter_a_ref.get_sent();
    let sent_b = adapter_b_ref.get_sent();

    assert_eq!(
        sent_a.len(),
        1,
        "discord adapter bound to agent A via `discord:guild-1` should receive the approval, got: {sent_a:?}"
    );
    assert_eq!(sent_a[0].0, "admin-a");
    assert!(
        sent_b.is_empty(),
        "discord adapter bound to agent B via `discord:guild-2` must NOT receive an approval triggered by agent A, got: {sent_b:?}"
    );

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// #5002 — binding-aware approval scoping
// ---------------------------------------------------------------------------
//
// PR #4994 / #4985 closed the cross-agent broadcast leak by gating delivery
// on `router.channel_default(<channel_key>)`. That works when an adapter has
// a `default_agent` configured, but adapters that route purely via
// `AgentBinding` (`default_agent = None` on the adapter, per-user / per-chat
// agents via bindings) have no `channel_defaults` entry — so `channel_default`
// returns `None` and the post-#4985 listener silently drops every approval
// raised by the bound agent.
//
// The fix in #5002 falls back to `AgentRouter::bound_recipients_for_agent`
// when `channel_default` does not cover the requesting agent: it walks the
// binding list, picks every binding whose `agent` resolves to the requesting
// agent on this adapter's `(channel_type, account_id)`, and delivers to each
// binding's `peer_id`. Fan-out is across ALL such bindings (multi-chat
// agents get approvals in every bound chat).
//
// Trait extension question: we deliberately did NOT add a method to
// `ChannelAdapter` — the binding store lives on `AgentRouter`, which the
// bridge already holds, and querying it directly keeps adapters
// platform-implementation-only.

/// #5002 happy path: an adapter with `default_agent = None` plus an
/// `AgentBinding` targeting agent X on chat Z delivers approvals for X to Z.
/// Pre-fix code returned `None` from `channel_default` and silently dropped.
#[tokio::test]
async fn test_approval_listener_falls_back_to_agent_binding_when_default_unset() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();
    let agent_name = "binder-x";

    // Router has NO channel_default for `telegram` — only an AgentBinding
    // routing chat `chat-z` to `binder-x`. Reproduces the #5002 repro:
    //   1. Telegram adapter with default_agent = None
    //   2. AgentBinding maps chat-z → agent X
    //   3. Agent X fires `require_approval`
    //   4. Pre-fix: nothing arrives in chat-z.
    let router = AgentRouter::new();
    router.register_agent(agent_name.to_string(), agent_x);
    router.load_bindings(&[librefang_types::config::AgentBinding {
        agent: agent_name.to_string(),
        match_rule: librefang_types::config::BindingMatchRule {
            channel: Some("telegram".to_string()),
            peer_id: Some("chat-z".to_string()),
            ..Default::default()
        },
    }]);
    let router = Arc::new(router);

    // Adapter has no static `notification_recipients` — the binding is the
    // only delivery target. Mirrors a Telegram bot config with empty
    // `allowed_users` but per-user `AgentBinding` routing.
    let adapter = NotifyingAdapter::new("telegram-binding-only", Vec::new());
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            agent_x,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "5002aaaa11112222".to_string(),
                agent_id: agent_x.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "rm -rf /tmp/foo".to_string(),
                risk_level: "high".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    wait_until("approval delivered to bound chat", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;

    let sent = adapter_ref.get_sent();
    assert_eq!(
        sent.len(),
        1,
        "expected one notification to the bound chat, got: {sent:?}"
    );
    assert_eq!(
        sent[0].0, "chat-z",
        "approval should land in the binding's `peer_id`"
    );
    assert!(
        sent[0].1.contains("5002aaaa"),
        "notification body should include the approval id prefix, got: {}",
        sent[0].1
    );

    manager.stop().await;
}

/// #8418: a sidecar whose config `name` differs from the account id its
/// subprocess reports in `ready`. Inbound messages from such adapters
/// (dingtalk / email / google_chat) carry the reported id in
/// `metadata["account_id"]`, so a per-account binding keyed to that id matches
/// inbound routing. The approval listener only has the adapter — config name
/// in `account_id()`, reported id in `reported_account_id()` — so it must
/// match the binding through either identity, or the same binding that routes
/// inbound messages silently drops every approval for its agent.
#[tokio::test]
async fn test_approval_listener_matches_a_binding_keyed_by_the_reported_account_id() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();

    let router = AgentRouter::new();
    router.register_agent("binder-mail".to_string(), agent_x);
    router.load_bindings(&[librefang_types::config::AgentBinding {
        agent: "binder-mail".to_string(),
        match_rule: librefang_types::config::BindingMatchRule {
            channel: Some("telegram".to_string()),
            // The id the adapter reports in `ready`, not the config name.
            account_id: Some("acct-1".to_string()),
            peer_id: Some("chat-mail".to_string()),
            ..Default::default()
        },
    }]);
    let router = Arc::new(router);

    let adapter = NotifyingAdapter::with_reported_account("mail", "mail", "acct-1", Vec::new());
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter).await.unwrap();
    manager.start_approval_listener().await;
    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            agent_x,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "8418aaaa11112222".to_string(),
                agent_id: agent_x.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "rm -rf /tmp/foo".to_string(),
                risk_level: "high".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    wait_until(
        "approval delivered to the reported-id binding's chat",
        || !adapter_ref.get_sent().is_empty(),
    )
    .await;

    let sent = adapter_ref.get_sent();
    assert_eq!(
        sent.len(),
        1,
        "expected one notification to the bound chat, got: {sent:?}"
    );
    assert_eq!(
        sent[0].0, "chat-mail",
        "the binding keyed by the adapter-reported account id must receive the approval"
    );
    assert!(
        sent[0].1.contains("8418aaaa"),
        "notification body should include the approval id prefix, got: {}",
        sent[0].1
    );

    manager.stop().await;
}

/// #5002 cross-agent guard: same setup as the happy-path test, but the
/// approval is for a DIFFERENT agent (no binding covering it). The fix must
/// NOT re-introduce the cross-agent broadcast #4985 closed — even though
/// the adapter has `default_agent = None`, an approval for an unrelated
/// agent must not be delivered.
#[tokio::test]
async fn test_approval_listener_binding_fallback_does_not_leak_cross_agent() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();
    let agent_y = AgentId::new(); // not bound on this adapter

    let router = AgentRouter::new();
    router.register_agent("binder-x".to_string(), agent_x);
    router.load_bindings(&[librefang_types::config::AgentBinding {
        agent: "binder-x".to_string(),
        match_rule: librefang_types::config::BindingMatchRule {
            channel: Some("telegram".to_string()),
            peer_id: Some("chat-z".to_string()),
            ..Default::default()
        },
    }]);
    let router = Arc::new(router);

    let adapter = NotifyingAdapter::new("telegram-binding-only", Vec::new());
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    // Approval for agent Y (which has NO binding on this adapter).
    event_tx
        .send(Arc::new(Event::new(
            agent_y,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "5002bbbb33334444".to_string(),
                agent_id: agent_y.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "ls".to_string(),
                risk_level: "low".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    // 100ms is well above in-process dispatch latency — a regression that
    // mistakenly broadcasts would already have hit `sent` by now.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        adapter_ref.get_sent().is_empty(),
        "#5002 fan-out fallback must NOT re-leak cross-agent approvals (#4985 regression), got: {:?}",
        adapter_ref.get_sent()
    );

    manager.stop().await;
}

/// #5002 multi-chat fan-out: an agent bound to two chats Z1 and Z2 on the
/// same adapter receives the approval in BOTH. Picking one arbitrarily
/// would be wrong (issue text agrees) — the operator deliberately created
/// every binding, so every binding gets the notification.
#[tokio::test]
async fn test_approval_listener_fans_out_to_all_bound_chats() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();

    let router = AgentRouter::new();
    router.register_agent("binder-x".to_string(), agent_x);
    router.load_bindings(&[
        librefang_types::config::AgentBinding {
            agent: "binder-x".to_string(),
            match_rule: librefang_types::config::BindingMatchRule {
                channel: Some("telegram".to_string()),
                peer_id: Some("chat-z1".to_string()),
                ..Default::default()
            },
        },
        librefang_types::config::AgentBinding {
            agent: "binder-x".to_string(),
            match_rule: librefang_types::config::BindingMatchRule {
                channel: Some("telegram".to_string()),
                peer_id: Some("chat-z2".to_string()),
                ..Default::default()
            },
        },
    ]);
    let router = Arc::new(router);

    let adapter = NotifyingAdapter::new("telegram-binding-only", Vec::new());
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            agent_x,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "5002cccc55556666".to_string(),
                agent_id: agent_x.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "rm -rf /tmp/foo".to_string(),
                risk_level: "high".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    wait_until("approval delivered to both bound chats", || {
        adapter_ref.get_sent().len() >= 2
    })
    .await;

    // Give the listener some slack to (incorrectly) deliver a 3rd copy
    // before asserting exactly-2. A regression that double-sends would
    // show up here.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let sent = adapter_ref.get_sent();
    assert_eq!(
        sent.len(),
        2,
        "expected fan-out to both bound chats, got: {sent:?}"
    );
    let mut destinations: Vec<&str> = sent.iter().map(|(to, _)| to.as_str()).collect();
    destinations.sort();
    assert_eq!(
        destinations,
        vec!["chat-z1", "chat-z2"],
        "approval should fan out to every chat the requesting agent is bound to, got: {destinations:?}"
    );

    manager.stop().await;
}

/// #5002 unit-style coverage at the router boundary: `AgentBinding`s with
/// no `peer_id` (e.g. catch-all "every telegram message goes to agent X")
/// are NOT delivery targets — they have no chat to send to. The listener
/// must skip them, otherwise the fan-out fallback would attempt to
/// `send()` with an empty `platform_id`.
#[tokio::test]
async fn test_approval_listener_skips_binding_with_no_peer_id() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();

    let router = AgentRouter::new();
    router.register_agent("binder-x".to_string(), agent_x);
    // Channel-only binding — covers every chat on `telegram`, but names
    // no specific peer.
    router.load_bindings(&[librefang_types::config::AgentBinding {
        agent: "binder-x".to_string(),
        match_rule: librefang_types::config::BindingMatchRule {
            channel: Some("telegram".to_string()),
            ..Default::default()
        },
    }]);
    let router = Arc::new(router);

    let adapter = NotifyingAdapter::new("telegram-binding-only", Vec::new());
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            agent_x,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "5002dddd77778888".to_string(),
                agent_id: agent_x.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "ls".to_string(),
                risk_level: "low".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        adapter_ref.get_sent().is_empty(),
        "binding without peer_id names no chat — listener must skip it rather than send to an empty platform_id, got: {:?}",
        adapter_ref.get_sent()
    );

    manager.stop().await;
}

/// #5002 account_id scoping: a binding scoped to `(channel=telegram,
/// account_id=bot-a)` must NOT fire approvals on a different bot
/// (`bot-b`). Mirrors the #4985 multi-bot leak shape but at the binding
/// layer rather than the `channel_default` layer.
#[tokio::test]
async fn test_approval_listener_binding_respects_account_id_scope() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();

    let router = AgentRouter::new();
    router.register_agent("binder-x".to_string(), agent_x);
    router.load_bindings(&[librefang_types::config::AgentBinding {
        agent: "binder-x".to_string(),
        match_rule: librefang_types::config::BindingMatchRule {
            channel: Some("telegram".to_string()),
            account_id: Some("bot-a".to_string()),
            peer_id: Some("chat-z".to_string()),
            ..Default::default()
        },
    }]);
    let router = Arc::new(router);

    // Two Telegram bots, both with `default_agent = None`. Only bot-a has
    // a binding to agent X.
    let adapter_a = NotifyingAdapter::with_account("telegram-a", "bot-a", Vec::new());
    let adapter_b = NotifyingAdapter::with_account("telegram-b", "bot-b", Vec::new());
    let adapter_a_ref = adapter_a.clone();
    let adapter_b_ref = adapter_b.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter_a.clone()).await.unwrap();
    manager.start_adapter(adapter_b.clone()).await.unwrap();
    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            agent_x,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "5002eeee9999aaaa".to_string(),
                agent_id: agent_x.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "rm".to_string(),
                risk_level: "high".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    wait_until("approval delivered to bot-a", || {
        !adapter_a_ref.get_sent().is_empty()
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let sent_a = adapter_a_ref.get_sent();
    let sent_b = adapter_b_ref.get_sent();
    assert_eq!(
        sent_a.len(),
        1,
        "bot-a binding should fire, got: {sent_a:?}"
    );
    assert_eq!(sent_a[0].0, "chat-z");
    assert!(
        sent_b.is_empty(),
        "bot-b has no matching binding (account_id mismatch); approval must not leak there, got: {sent_b:?}"
    );

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// #8227: "approval reached nobody" is a verdict on the whole fan-out
// ---------------------------------------------------------------------------
//
// The #5002 `WARN` sat inside `for adapter in &adapters`, so it described one
// adapter's turn while being phrased as a verdict on the approval. On a host
// running one sidecar per agent — a supported configuration — every approval
// logged N-1 lines claiming it had been dropped, while the Nth adapter
// delivered it. The guarantee #5002 wanted (a genuinely undeliverable approval
// is never silently swallowed) is preserved by evaluating the same condition
// once, after the loop.

thread_local! {
    static WARN_SINK: std::cell::RefCell<Option<Arc<Mutex<Vec<String>>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Process-global subscriber that forwards `WARN`/`ERROR` events to the sink of
/// whichever thread raised them, if that thread registered one.
///
/// The obvious shape — a subscriber per test via
/// `tracing::subscriber::set_default` — is thread-local, but `tracing` caches
/// callsite interest *globally*: a sibling test dropping its guard can leave a
/// callsite cached as "never", after which the event never reaches the
/// thread-local subscriber at all. That is not hypothetical; it made these two
/// tests pass under `--test-threads=1` and time out in the parallel run.
/// Answering `enabled` from a permanent global keeps interest at "sometimes",
/// so the decision is taken per event, and the thread-local sink still keeps
/// concurrent tests from seeing each other's warnings.
struct WarnRouter;

struct WarnVisitor(String);

impl tracing::field::Visit for WarnVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={:?}", field.name(), value));
    }
}

impl tracing::Subscriber for WarnRouter {
    fn enabled(&self, meta: &tracing::Metadata<'_>) -> bool {
        *meta.level() <= tracing::Level::WARN
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        WARN_SINK.with(|sink| {
            if let Some(events) = sink.borrow().as_ref() {
                let mut visitor = WarnVisitor(format!("[{}]", event.metadata().level()));
                event.record(&mut visitor);
                events.lock().unwrap().push(visitor.0);
            }
        });
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Captures `WARN`/`ERROR` events raised on this thread for as long as it lives.
///
/// `#[tokio::test]` runs a current-thread runtime, so the listener task spawned
/// by `start_approval_listener` is polled on the test's own thread and its
/// events land in this spy.
struct WarnSpy(Arc<Mutex<Vec<String>>>);

impl WarnSpy {
    fn install() -> Self {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            tracing::subscriber::set_global_default(WarnRouter)
                .expect("nothing else installs a global subscriber in this test binary");
        });
        let events = Arc::new(Mutex::new(Vec::new()));
        WARN_SINK.with(|sink| *sink.borrow_mut() = Some(events.clone()));
        Self(events)
    }

    fn seen(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl Drop for WarnSpy {
    fn drop(&mut self) {
        WARN_SINK.with(|sink| *sink.borrow_mut() = None);
    }
}

/// Two adapters, only the second covering the requesting agent: the approval is
/// delivered, so the fan-out must produce no warning at all.
#[tokio::test]
async fn test_approval_fanout_is_silent_when_a_later_adapter_covers_the_agent() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();

    // No `channel_default` anywhere: both adapters route purely via bindings,
    // and only `bot-b` has one covering agent X. `bot-a` is iterated first, so
    // pre-fix it warns before `bot-b` gets its turn.
    let router = AgentRouter::new();
    router.register_agent("binder-x".to_string(), agent_x);
    router.load_bindings(&[librefang_types::config::AgentBinding {
        agent: "binder-x".to_string(),
        match_rule: librefang_types::config::BindingMatchRule {
            channel: Some("telegram".to_string()),
            account_id: Some("bot-b".to_string()),
            peer_id: Some("chat-z".to_string()),
            ..Default::default()
        },
    }]);
    let router = Arc::new(router);

    let adapter_a = NotifyingAdapter::with_account("telegram-a", "bot-a", Vec::new());
    let adapter_b = NotifyingAdapter::with_account("telegram-b", "bot-b", Vec::new());
    let adapter_b_ref = adapter_b.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter_a).await.unwrap();
    manager.start_adapter(adapter_b).await.unwrap();

    // Installed only now: adapter startup warns about the test double having
    // no webhook routes, which has nothing to do with the fan-out. Scoping the
    // spy to the listener keeps the assertion literally "zero warnings" rather
    // than a substring filter that could hide a second, differently-worded one.
    let spy = WarnSpy::install();

    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            agent_x,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "8227aaaa00001111".to_string(),
                agent_id: agent_x.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "rm".to_string(),
                risk_level: "high".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    wait_until("approval delivered to bot-b", || {
        !adapter_b_ref.get_sent().is_empty()
    })
    .await;
    // The uncovered adapter's turn is over by the time the covered one has
    // sent, but give the listener room in case iteration order ever changes.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let seen = spy.seen();
    assert!(
        seen.is_empty(),
        "#8227: a delivered approval must not warn about the adapters that did not cover it, got: {seen:#?}"
    );

    manager.stop().await;
}

/// No adapter covers the requesting agent: the #5002 guarantee still holds, but
/// the operator gets exactly one warning naming the approval, not one per
/// adapter.
#[tokio::test]
async fn test_approval_fanout_warns_exactly_once_when_no_adapter_covers_the_agent() {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();
    let agent_other = AgentId::new();

    // The only binding covers a different agent, so neither adapter has a
    // delivery target for agent X's approval.
    let router = AgentRouter::new();
    router.register_agent("binder-other".to_string(), agent_other);
    router.load_bindings(&[librefang_types::config::AgentBinding {
        agent: "binder-other".to_string(),
        match_rule: librefang_types::config::BindingMatchRule {
            channel: Some("telegram".to_string()),
            peer_id: Some("chat-other".to_string()),
            ..Default::default()
        },
    }]);
    let router = Arc::new(router);

    let adapter_a = NotifyingAdapter::with_account("telegram-a", "bot-a", Vec::new());
    let adapter_b = NotifyingAdapter::with_account("telegram-b", "bot-b", Vec::new());

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter_a).await.unwrap();
    manager.start_adapter(adapter_b).await.unwrap();

    // See the sibling test: the spy goes in after adapter startup so the count
    // is the fan-out's own warnings and nothing else.
    let spy = WarnSpy::install();

    manager.start_approval_listener().await;

    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(Event::new(
            agent_x,
            EventTarget::System,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                request_id: "8227bbbb22223333".to_string(),
                agent_id: agent_x.0.to_string(),
                tool_name: "shell_exec".to_string(),
                description: "rm".to_string(),
                risk_level: "high".to_string(),
                ..Default::default()
            }),
        )))
        .expect("broadcast send");

    wait_until("undeliverable approval warned", || !spy.seen().is_empty()).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let seen = spy.seen();
    assert_eq!(
        seen.len(),
        1,
        "#8227: an undeliverable approval must warn once for the whole fan-out, got: {seen:#?}"
    );
    assert!(
        seen[0].contains("8227bbbb22223333") && seen[0].contains(&agent_x.0.to_string()),
        "the warning must stay actionable — request id and requesting agent, got: {}",
        seen[0]
    );

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// Approval fan-out: direct-route scoping and remedy wording (#8228)
// ---------------------------------------------------------------------------

/// Build the `ApprovalRequested` event the direct-route tests below send.
fn approval_event_from_chat(
    request_id: &str,
    agent: AgentId,
    sender_id: Option<&str>,
    channel: Option<&str>,
) -> librefang_types::event::Event {
    use librefang_types::event::{ApprovalRequestedEvent, Event, EventPayload, EventTarget};

    Event::new(
        agent,
        EventTarget::System,
        EventPayload::ApprovalRequested(ApprovalRequestedEvent {
            request_id: request_id.to_string(),
            agent_id: agent.0.to_string(),
            tool_name: "shell_exec".to_string(),
            description: "rm".to_string(),
            risk_level: "high".to_string(),
            sender_id: sender_id.map(str::to_string),
            channel: channel.map(str::to_string),
            ..Default::default()
        }),
    )
}

/// Three Telegram sidecars, one per agent — the deployment #8227 was reported
/// on. An approval carrying `sender_id` + `channel` must be delivered by the
/// sidecar that routes the requesting agent and attempted by no other.
///
/// Pre-#8228 the direct-route guard tested only `src_channel == ct_str`, so all
/// three bots sent the keyboard to the same `chat_id`: the two that are not in
/// that chat each failed and logged a WARN — the N-1-warnings-per-approval
/// symptom #8227 is about, under a different message — and a sibling bot that
/// *is* in the chat delivered a duplicate approval keyboard.
#[tokio::test]
async fn test_approval_direct_route_is_scoped_to_the_adapter_routing_the_agent() {
    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_1 = AgentId::new();
    let agent_2 = AgentId::new();
    let agent_3 = AgentId::new();

    // One account-qualified `channel_default` per sidecar, which is what
    // `[[sidecar_channels]] default_agent` produces at bridge boot.
    let router = AgentRouter::new();
    router.set_channel_default("telegram:bot-1".to_string(), agent_1);
    router.set_channel_default("telegram:bot-2".to_string(), agent_2);
    router.set_channel_default("telegram:bot-3".to_string(), agent_3);
    let router = Arc::new(router);

    let adapter_1 = NotifyingAdapter::with_account("telegram-1", "bot-1", Vec::new());
    let adapter_2 = NotifyingAdapter::with_account("telegram-2", "bot-2", Vec::new());
    let adapter_3 = NotifyingAdapter::with_account("telegram-3", "bot-3", Vec::new());
    let (ref_1, ref_2, ref_3) = (adapter_1.clone(), adapter_2.clone(), adapter_3.clone());

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter_1).await.unwrap();
    manager.start_adapter(adapter_2).await.unwrap();
    manager.start_adapter(adapter_3).await.unwrap();

    let spy = WarnSpy::install();
    manager.start_approval_listener().await;
    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(approval_event_from_chat(
            "8228aaaa00001111",
            agent_1,
            Some("chat-1"),
            Some("telegram"),
        )))
        .expect("broadcast send");

    wait_until("approval delivered to bot-1", || {
        !ref_1.get_sent().is_empty()
    })
    .await;
    // The siblings' turns are over by now, but give the listener room in case
    // iteration order ever changes.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(
        ref_1.get_sent().len(),
        1,
        "the sidecar routing agent-1 must deliver the approval to the originating chat"
    );
    assert_eq!(
        ref_1.get_sent()[0].0,
        "chat-1",
        "the direct route must target the originating chat"
    );
    assert!(
        ref_2.get_sent().is_empty() && ref_3.get_sent().is_empty(),
        "#8228: sidecars that do not route the requesting agent must not send to its chat, got bot-2={:?} bot-3={:?}",
        ref_2.get_sent(),
        ref_3.get_sent()
    );
    assert!(
        spy.seen().is_empty(),
        "a delivered approval must not warn, got: {:#?}",
        spy.seen()
    );

    manager.stop().await;
}

/// #8418 activation check: `SidecarAdapter::account_id()` now returns the
/// config name, which is the key the router is seeded with, so the
/// `channel_default` lookup resolves on sidecar hosts for the first time and
/// `narrow_direct_route` (#8228) actually engages.
///
/// Scenario the narrow check cannot see through: agent-x was reached by
/// @-mention in `chat-c` through bot-a (whose own default is agent-y), while
/// agent-x's configured default adapter is sibling bot-b, which is not in
/// `chat-c`. Pre-#8408 `narrow_direct_route` was always false there, every
/// same-channel bot attempted the direct send, and bot-a — the one actually
/// in the chat — delivered. Once bot-b resolves as "routes agent-x", the
/// narrow set drops bot-a, so delivery would depend on bot-b succeeding in a
/// chat it is not a member of.
#[tokio::test]
async fn test_approval_for_mentioned_agent_still_reaches_the_origin_chat() {
    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();
    let agent_y = AgentId::new();

    let router = AgentRouter::new();
    // bot-a carried the @-mention traffic for agent-x; its own default is
    // agent-y. Agent-x's configured default adapter is the sibling bot-b.
    router.set_channel_default("telegram:bot-a".to_string(), agent_y);
    router.set_channel_default("telegram:bot-b".to_string(), agent_x);
    let router = Arc::new(router);

    // bot-a is in `chat-c` (sends succeed); bot-b is not (every send fails,
    // the way a bot absent from the target chat fails).
    let adapter_a = NotifyingAdapter::with_account("telegram-a", "bot-a", Vec::new());
    let adapter_b = NotifyingAdapter::failing_with_account("telegram-b", "bot-b");
    let (ref_a, ref_b) = (adapter_a.clone(), adapter_b.clone());

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter_a).await.unwrap();
    manager.start_adapter(adapter_b).await.unwrap();

    let spy = WarnSpy::install();
    manager.start_approval_listener().await;
    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(approval_event_from_chat(
            "8418bbbb33334444",
            agent_x,
            Some("chat-c"),
            Some("telegram"),
        )))
        .expect("broadcast send");

    wait_until("approval fan-out settled", || {
        !ref_a.get_sent().is_empty() || !ref_b.get_sent().is_empty()
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(
        ref_a.get_sent().len(),
        1,
        "the bot that carried the @-mention is in the origin chat and must deliver, got: {:?}; \
         sibling bot attempts: {:?}",
        ref_a.get_sent(),
        ref_b.get_sent()
    );
    assert_eq!(
        ref_a.get_sent()[0].0,
        "chat-c",
        "the approval must land in the originating chat"
    );
    assert!(
        !spy.seen()
            .iter()
            .any(|w| w.contains("Approval reached no channel")),
        "the approval was delivered, so the aggregate warning must not fire, got: {:#?}",
        spy.seen()
    );

    manager.stop().await;
}

/// A binding with no `peer_id` matches every peer, so it routes inbound
/// messages to its agent while `bound_recipients_for_agent` — which requires a
/// `peer_id` to have a delivery target — returns nothing for it. Broadcast
/// routes have the same shape.
///
/// So "this adapter has a `channel_default` or a `peer_id` binding for the
/// agent" is evidence of routing but not a precondition for it, and the
/// direct route must not be made conditional on it: `ApprovalRequestedEvent`
/// documents `sender_id` as needing "no `notification_recipients` /
/// `AgentBinding` configuration". Scoping is applied only when some adapter on
/// the originating channel does show that evidence; here none does, so the
/// pre-#8228 fast path stands and the approval is delivered rather than
/// dropped with a warning.
#[tokio::test]
async fn test_approval_direct_route_survives_a_binding_without_peer_id() {
    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();

    let router = AgentRouter::new();
    router.register_agent("binder-x".to_string(), agent_x);
    // No `channel_default`, and the binding gates on the channel only — every
    // Telegram peer routes to agent X, and no peer is named as a target.
    router.load_bindings(&[librefang_types::config::AgentBinding {
        agent: "binder-x".to_string(),
        match_rule: librefang_types::config::BindingMatchRule {
            channel: Some("telegram".to_string()),
            ..Default::default()
        },
    }]);
    let router = Arc::new(router);

    let adapter = NotifyingAdapter::with_account("telegram-a", "bot-a", Vec::new());
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter).await.unwrap();

    let spy = WarnSpy::install();
    manager.start_approval_listener().await;
    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(approval_event_from_chat(
            "8228cccc44445555",
            agent_x,
            Some("chat-x"),
            Some("telegram"),
        )))
        .expect("broadcast send");

    wait_until("approval delivered via the direct route", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;

    assert_eq!(
        adapter_ref.get_sent()[0].0,
        "chat-x",
        "the approval must reach the originating chat"
    );
    assert!(
        spy.seen().is_empty(),
        "a delivered approval must not warn, got: {:#?}",
        spy.seen()
    );

    manager.stop().await;
}

/// Claiming coverage on an *attempted* direct send rather than a delivered one
/// lets a run where every send failed suppress the #5002 guarantee entirely.
/// The aggregate warning must still fire, and must say delivery failed instead
/// of blaming routing config that is present and correct.
#[tokio::test]
async fn test_approval_direct_route_failure_does_not_claim_coverage() {
    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();

    let router = AgentRouter::new();
    router.set_channel_default("telegram:bot-a".to_string(), agent_x);
    let router = Arc::new(router);

    let adapter = NotifyingAdapter::failing_with_account("telegram-a", "bot-a");
    let adapter_ref = adapter.clone();

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter).await.unwrap();

    let spy = WarnSpy::install();
    manager.start_approval_listener().await;
    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    event_tx
        .send(Arc::new(approval_event_from_chat(
            "8228dddd66667777",
            agent_x,
            Some("chat-x"),
            Some("telegram"),
        )))
        .expect("broadcast send");

    wait_until("direct send attempted", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;
    wait_until("undeliverable approval warned", || {
        spy.seen()
            .iter()
            .any(|w| w.contains("Approval reached no channel"))
    })
    .await;

    let aggregate = spy
        .seen()
        .into_iter()
        .find(|w| w.contains("Approval reached no channel"))
        .expect("checked by wait_until above");
    assert!(
        aggregate.contains("delivery failed") || aggregate.contains("every send failed"),
        "#8228: a failed send must not be reported as missing routing config, got: {aggregate}"
    );
    assert!(
        !aggregate.contains("no adapter has a channel_default"),
        "routing is configured here — the operator must not be sent to channel_default, got: {aggregate}"
    );
    // The remedy varies per occurrence, so it belongs in a field: interpolated
    // into the message it splits one condition into four strings and every
    // backend that aggregates by message loses the count (#8228 review).
    assert!(
        aggregate.contains("message=Approval reached no channel "),
        "the event message must stay a constant; the varying remedy belongs in its \
         own field, got: {aggregate}"
    );
    assert!(
        aggregate.contains("remedy="),
        "the remedy must still reach the operator, as a field, got: {aggregate}"
    );

    manager.stop().await;
}

/// `notification_recipients()` defaulting to empty is documented as correct for
/// adapters with no stable operator inbox, so an approval that reaches an
/// adapter routing the requesting agent but exposing no recipients is *not* a
/// routing misconfiguration. The pre-#8228 aggregate asserted the routing
/// remedy unconditionally and sent the operator to the one part of the config
/// that needs no change.
///
/// The warning must also name the adapter, `account_id` and channel that the
/// #5002 per-adapter WARN carried: `adapters=N` alone gives no way to tell
/// which channels were even considered.
#[tokio::test]
async fn test_approval_warning_blames_recipients_not_routing_and_names_adapters() {
    let (handle, event_tx) = EventBusHandle::new();
    let handle = Arc::new(handle);

    let agent_x = AgentId::new();

    // Routing is present and correct on both sidecars; neither exposes an
    // operator inbox.
    let router = AgentRouter::new();
    router.set_channel_default("telegram:bot-a".to_string(), agent_x);
    router.set_channel_default("telegram:bot-b".to_string(), agent_x);
    let router = Arc::new(router);

    let mut manager = BridgeManager::new(handle.clone(), router);
    manager
        .start_adapter(NotifyingAdapter::with_account(
            "telegram-a",
            "bot-a",
            Vec::new(),
        ))
        .await
        .unwrap();
    manager
        .start_adapter(NotifyingAdapter::with_account(
            "telegram-b",
            "bot-b",
            Vec::new(),
        ))
        .await
        .unwrap();

    let spy = WarnSpy::install();
    manager.start_approval_listener().await;
    wait_until("approval listener subscribed", || {
        event_tx.receiver_count() >= 1
    })
    .await;

    // No `sender_id` / `channel`: a cron- or trigger-raised approval, which is
    // the path the aggregate's wording was wrong on.
    event_tx
        .send(Arc::new(approval_event_from_chat(
            "8228eeee88889999",
            agent_x,
            None,
            None,
        )))
        .expect("broadcast send");

    wait_until("undeliverable approval warned", || !spy.seen().is_empty()).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let seen = spy.seen();
    assert_eq!(
        seen.len(),
        1,
        "still exactly one warning for the whole fan-out, got: {seen:#?}"
    );
    assert!(
        seen[0].contains("notification_recipients"),
        "#8228: routing is correct here — the remedy is the adapter's recipients list, got: {}",
        seen[0]
    );
    assert!(
        !seen[0].contains("no adapter has a channel_default"),
        "the operator must not be sent to channel_default config that needs no change, got: {}",
        seen[0]
    );
    for expected in ["telegram-a", "bot-a", "telegram-b", "bot-b", "telegram"] {
        assert!(
            seen[0].contains(expected),
            "#8228: the warning must name the adapters it considered — missing {expected:?} in: {}",
            seen[0]
        );
    }

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// Broadcast dispatch session scope (#7140)
// ---------------------------------------------------------------------------

/// Records, per agent, the sender scope each dispatched turn carried.
///
/// `None` means the turn reached the kernel without a `SenderContext` at all,
/// which is what makes the difference visible: the kernel's session resolver
/// only derives the per-chat `SessionId::for_sender_scope` when a sender
/// context is present, and otherwise falls back to the agent's canonical
/// `entry.session_id` — the session the dashboard chat writes to, and one no
/// channel command can address.
struct ScopeRecordingHandle {
    agents: Mutex<Vec<(AgentId, String)>>,
    #[allow(clippy::type_complexity)]
    scopes: Arc<Mutex<Vec<(AgentId, Option<(String, Option<String>)>)>>>,
}

impl ScopeRecordingHandle {
    fn new(agents: Vec<(AgentId, String)>) -> Self {
        Self {
            agents: Mutex::new(agents),
            scopes: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl ChannelBridgeHandle for ScopeRecordingHandle {
    async fn send_message(&self, agent_id: AgentId, message: &str) -> Result<String, String> {
        self.scopes.lock().unwrap().push((agent_id, None));
        Ok(format!("Echo: {message}"))
    }

    async fn send_message_with_sender(
        &self,
        agent_id: AgentId,
        message: &str,
        sender: &librefang_channels::types::SenderContext,
    ) -> Result<String, String> {
        self.scopes.lock().unwrap().push((
            agent_id,
            Some((sender.channel.clone(), sender.chat_id.clone())),
        ));
        Ok(format!("Echo: {message}"))
    }

    async fn find_agent_by_name(&self, name: &str) -> Result<Option<AgentId>, String> {
        let agents = self.agents.lock().unwrap();
        Ok(agents.iter().find(|(_, n)| n == name).map(|(id, _)| *id))
    }

    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(self.agents.lock().unwrap().clone())
    }

    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("mock: spawn not implemented".to_string())
    }

    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {
        // Test mock: no event bus to forward to.
    }
}

/// A broadcast turn must be session-scoped like every other channel turn.
///
/// Before #7140 the broadcast fan-out was the one channel dispatch that sent
/// without a `SenderContext`, so every turn landed on the agent's canonical
/// session while `/new` cleared the per-chat one: the reset acked success on
/// an empty session and the visible conversation kept its history.
#[tokio::test]
async fn broadcast_dispatch_carries_the_per_chat_session_scope() {
    let alice = AgentId::new();
    let bob = AgentId::new();
    let handle = Arc::new(ScopeRecordingHandle::new(vec![
        (alice, "alice".to_string()),
        (bob, "bob".to_string()),
    ]));
    let scopes = handle.scopes.clone();

    let router = Arc::new(AgentRouter::new());
    router.register_agent("alice".to_string(), alice);
    router.register_agent("bob".to_string(), bob);
    let mut routes = HashMap::new();
    routes.insert(
        "vip_user".to_string(),
        vec!["alice".to_string(), "bob".to_string()],
    );
    router.load_broadcast(librefang_types::config::BroadcastConfig {
        strategy: librefang_types::config::BroadcastStrategy::Sequential,
        routes,
    });

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_text_msg(
        ChannelType::Telegram,
        "vip_user",
        "Hello both",
    ))
    .await
    .unwrap();

    wait_until("broadcast dispatch", || scopes.lock().unwrap().len() == 2).await;

    let recorded = scopes.lock().unwrap().clone();
    for (agent_id, scope) in &recorded {
        assert_eq!(
            scope
                .as_ref()
                .map(|(c, chat)| (c.as_str(), chat.as_deref())),
            Some(("telegram", Some("vip_user"))),
            "broadcast target {agent_id} was dispatched without the per-chat sender scope",
        );
    }
    let mut reached: Vec<AgentId> = recorded.iter().map(|(id, _)| *id).collect();
    reached.sort_by_key(|a| a.to_string());
    let mut expected = vec![alice, bob];
    expected.sort_by_key(|a| a.to_string());
    assert_eq!(
        reached, expected,
        "both broadcast targets must receive the turn"
    );

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// Dispatch cap must be backpressure, not a cap on parked tasks
// ---------------------------------------------------------------------------

/// A handle whose turns never finish, so every dispatch that reaches it keeps
/// its dispatch permit for the duration of the test.
struct SaturatingHandle {
    agent_id: AgentId,
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
    /// Created with zero permits and never topped up — acquiring it pends forever.
    never_released: tokio::sync::Semaphore,
}

#[async_trait]
impl ChannelBridgeHandle for SaturatingHandle {
    async fn send_message(&self, _agent_id: AgentId, _message: &str) -> Result<String, String> {
        self.in_flight
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _forever = self.never_released.acquire().await;
        Ok("unreachable".to_string())
    }

    async fn find_agent_by_name(&self, _name: &str) -> Result<Option<AgentId>, String> {
        Ok(Some(self.agent_id))
    }

    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(vec![(self.agent_id, "coder".to_string())])
    }

    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("mock: spawn not implemented".to_string())
    }

    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {
        // Test mock: no event bus to forward to.
    }
}

/// The per-adapter dispatch cap must bound how many messages leave the adapter
/// stream, not merely how many are simultaneously inside `dispatch_message`.
///
/// The permit used to be acquired inside the spawned task, so the intake loop
/// drained the stream at line rate and turned every inbound message into a
/// detached task parked on the permit queue: memory and reply latency grew with
/// the burst, and the adapter's own bounded channel never applied any pressure.
/// With the permit taken before the message is handed off, a saturated adapter
/// stops being read and its bounded channel fills, which is what lets the
/// adapter's overflow policy decide what happens to the excess.
#[tokio::test]
async fn test_dispatch_cap_backpressures_the_adapter_stream() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Mirrors the bridge's per-adapter `Semaphore::new(32)`.
    const CAP: usize = 32;
    const QUEUE: usize = 4;
    const TOTAL: usize = CAP + QUEUE + 16;

    let agent_id = AgentId::new();
    let in_flight = Arc::new(AtomicUsize::new(0));
    let handle = Arc::new(SaturatingHandle {
        agent_id,
        in_flight: Arc::clone(&in_flight),
        never_released: tokio::sync::Semaphore::new(0),
    });
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("user1".to_string(), agent_id);

    let (adapter, tx) = MockAdapter::new_with_capacity("saturating", ChannelType::Telegram, QUEUE);
    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    // Feed from a separate task so the test can see how far the producer gets:
    // once the cap is saturated the intake loop stops pulling, the adapter's
    // bounded channel fills, and `send` stops completing.
    let accepted = Arc::new(AtomicUsize::new(0));
    let accepted_by_producer = Arc::clone(&accepted);
    let producer = tokio::spawn(async move {
        for i in 0..TOTAL {
            let msg = make_text_msg(ChannelType::Telegram, "user1", &format!("burst {i}"));
            if tx.send(msg).await.is_err() {
                break;
            }
            accepted_by_producer.fetch_add(1, Ordering::SeqCst);
        }
    });

    wait_until("every dispatch permit taken", || {
        in_flight.load(Ordering::SeqCst) >= CAP
    })
    .await;

    // Unfixed, the loop keeps spawning one parked task per message and the
    // producer runs to completion in this window.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let taken = accepted.load(Ordering::SeqCst);
    assert!(
        taken <= CAP + QUEUE + 1,
        "the dispatch cap must stop the intake loop from draining the stream, \
         but {taken} of {TOTAL} messages were accepted",
    );
    assert!(
        !producer.is_finished(),
        "the producer must still be blocked on the adapter's bounded channel",
    );

    manager.abort();
    producer.abort();
}

// ---------------------------------------------------------------------------
// #7140: commands and chat must agree on the agent a conversation talks to
// ---------------------------------------------------------------------------

/// Kernel handle modelling the #5671 channel-instance binding store: an instance default (the `[[sidecar_channels]] agent` seed) plus a writable per-conversation override table, so `/agent` can be observed persisting a selection the chat path then honours.
struct ConversationBindingHandle {
    agents: Vec<(AgentId, String)>,
    instance: String,
    instance_default: AgentId,
    /// `(instance, conversation_id) -> (agent_id, bound_by)` written by `set_conversation_override`.
    overrides: Mutex<HashMap<(String, String), (AgentId, String)>>,
    /// Every agent a chat turn was dispatched to.
    received: Mutex<Vec<AgentId>>,
    /// Every agent a `/new` reset reached.
    resets: Mutex<Vec<AgentId>>,
}

#[async_trait]
impl ChannelBridgeHandle for ConversationBindingHandle {
    async fn send_message(&self, agent_id: AgentId, message: &str) -> Result<String, String> {
        self.received.lock().unwrap().push(agent_id);
        Ok(format!("Echo: {message}"))
    }

    async fn find_agent_by_name(&self, name: &str) -> Result<Option<AgentId>, String> {
        Ok(self
            .agents
            .iter()
            .find(|(_, n)| n == name)
            .map(|(id, _)| *id))
    }

    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(self.agents.clone())
    }

    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("mock: spawn not implemented".to_string())
    }

    async fn resolve_conversation_override(
        &self,
        instance: &str,
        conversation_id: &str,
    ) -> Option<AgentId> {
        self.overrides
            .lock()
            .unwrap()
            .get(&(instance.to_string(), conversation_id.to_string()))
            .map(|(id, _)| *id)
    }

    async fn set_conversation_override(
        &self,
        instance: &str,
        conversation_id: &str,
        agent_id: AgentId,
        bound_by: &str,
    ) -> Result<(), String> {
        self.overrides.lock().unwrap().insert(
            (instance.to_string(), conversation_id.to_string()),
            (agent_id, bound_by.to_string()),
        );
        Ok(())
    }

    async fn resolve_instance_default(&self, instance: &str) -> Option<AgentId> {
        (instance == self.instance).then_some(self.instance_default)
    }

    async fn reset_channel_session(
        &self,
        agent_id: AgentId,
        channel: &str,
        _chat_id: Option<&str>,
        _is_internal_system: bool,
    ) -> Result<String, String> {
        self.resets.lock().unwrap().push(agent_id);
        Ok(format!(
            "Session reset for this {channel} chat. Other surfaces untouched."
        ))
    }

    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {
        // Test mock: no event bus to forward to.
    }
}

fn with_account(mut msg: ChannelMessage, instance: &str) -> ChannelMessage {
    msg.metadata.insert(
        "account_id".to_string(),
        serde_json::Value::String(instance.to_string()),
    );
    msg
}

/// Regression for #7140 root causes 2 and 3, driven through the real `BridgeManager`.
/// A sidecar instance whose default is agent A: `/new` has to reset A (the agent chat goes to), `/agent B` has to persist a per-conversation override, and from then on chat and `/new` both have to reach B.
/// Before the fix `/new` resolved through the router alone and found nothing, and `/agent B` wrote only a router user default that the instance default outranks, so chat kept going to A while the ack said "Now talking to agent: B".
#[tokio::test]
async fn test_agent_command_sticks_and_commands_follow_chat_routing() {
    let agent_a = AgentId::new();
    let agent_b = AgentId::new();
    let handle = Arc::new(ConversationBindingHandle {
        agents: vec![
            (agent_a, "alpha".to_string()),
            (agent_b, "beta".to_string()),
        ],
        instance: "tg-bot".to_string(),
        instance_default: agent_a,
        overrides: Mutex::new(HashMap::new()),
        received: Mutex::new(Vec::new()),
        resets: Mutex::new(Vec::new()),
    });
    let router = Arc::new(AgentRouter::new());
    let (adapter, tx) = MockAdapter::new("binding-adapter", ChannelType::Telegram);
    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    // 1. `/new` before any selection resets the instance default, the agent chat is routed to.
    tx.send(with_account(
        make_command_msg(ChannelType::Telegram, "peer-1", "new", vec![]),
        "tg-bot",
    ))
    .await
    .unwrap();
    wait_until("first /new reply", || !adapter.get_sent().is_empty()).await;
    assert_eq!(
        handle.resets.lock().unwrap().clone(),
        vec![agent_a],
        "/new must reset the agent the conversation's chat resolves to; replies: {:?}",
        adapter.get_sent(),
    );

    // 2. `/agent beta` persists a per-conversation override under the same keys the chat path reads.
    tx.send(with_account(
        make_command_msg(ChannelType::Telegram, "peer-1", "agent", vec!["beta"]),
        "tg-bot",
    ))
    .await
    .unwrap();
    wait_until("/agent reply", || adapter.get_sent().len() >= 2).await;
    assert_eq!(adapter.get_sent()[1].1, "Now talking to agent: beta");
    assert_eq!(
        handle
            .overrides
            .lock()
            .unwrap()
            .get(&("tg-bot".to_string(), "peer-1".to_string()))
            .cloned(),
        Some((agent_b, "user:peer-1".to_string())),
        "/agent must write the per-conversation binding the chat path consults",
    );

    // 3. The next ordinary message reaches the selected agent, not the instance default.
    tx.send(with_account(
        make_text_msg(ChannelType::Telegram, "peer-1", "hello"),
        "tg-bot",
    ))
    .await
    .unwrap();
    wait_until("chat reply", || adapter.get_sent().len() >= 3).await;
    assert_eq!(
        handle.received.lock().unwrap().clone(),
        vec![agent_b],
        "chat must follow the /agent selection",
    );

    // 4. And `/new` now resets the agent the user is actually talking to.
    tx.send(with_account(
        make_command_msg(ChannelType::Telegram, "peer-1", "new", vec![]),
        "tg-bot",
    ))
    .await
    .unwrap();
    wait_until("second /new reply", || adapter.get_sent().len() >= 4).await;
    assert_eq!(
        handle.resets.lock().unwrap().clone(),
        vec![agent_a, agent_b]
    );

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// Model-picker button callbacks honour RBAC and the channel command policy
// ---------------------------------------------------------------------------

/// Handle whose RBAC denies one platform user and which records every `set_model` call.
struct ModelGateHandle {
    agent: AgentId,
    denied_user: Option<String>,
    set_model_calls: Arc<Mutex<Vec<(AgentId, String)>>>,
}

#[async_trait]
impl ChannelBridgeHandle for ModelGateHandle {
    async fn send_message(&self, _agent_id: AgentId, message: &str) -> Result<String, String> {
        Ok(format!("Echo: {message}"))
    }
    async fn find_agent_by_name(&self, _name: &str) -> Result<Option<AgentId>, String> {
        Ok(None)
    }
    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(vec![(self.agent, "coder".to_string())])
    }
    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("mock: spawn not implemented".to_string())
    }
    async fn set_model(&self, agent_id: AgentId, model: &str) -> Result<String, String> {
        self.set_model_calls
            .lock()
            .unwrap()
            .push((agent_id, model.to_string()));
        Ok("ok".to_string())
    }
    async fn authorize_channel_user(
        &self,
        _channel_type: &str,
        platform_id: &str,
        _action: &str,
    ) -> Result<(), String> {
        match &self.denied_user {
            Some(u) if u == platform_id => Err("not a member".to_string()),
            _ => Ok(()),
        }
    }
    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {}
}

fn make_model_callback(user_id: &str, action: &str) -> ChannelMessage {
    let mut metadata = HashMap::new();
    metadata.insert("message_id".to_string(), serde_json::json!("4242"));
    ChannelMessage {
        channel: ChannelType::Telegram,
        platform_message_id: "4242".to_string(),
        sender: ChannelUser {
            platform_id: user_id.to_string(),
            display_name: "TestUser".to_string(),
            librefang_user: None,
        },
        content: ChannelContent::ButtonCallback {
            action: action.to_string(),
            message_text: None,
        },
        target_agent: None,
        timestamp: chrono::Utc::now(),
        is_group: false,
        thread_id: None,
        metadata,
    }
}

/// A `model:` button callback from a user RBAC rejects must not switch the agent's model.
#[tokio::test]
async fn model_button_callback_is_rejected_for_unauthorized_user() {
    let agent = AgentId::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let handle = Arc::new(ModelGateHandle {
        agent,
        denied_user: Some("intruder".to_string()),
        set_model_calls: calls.clone(),
    });
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("intruder".to_string(), agent);

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
    let adapter_ref = adapter.clone();
    let mut manager = BridgeManager::new(handle, router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_model_callback("intruder", "model:most-expensive"))
        .await
        .unwrap();

    wait_until("access-denied reply", || !adapter_ref.get_sent().is_empty()).await;
    let sent = adapter_ref.get_sent();
    assert!(
        sent[0].1.starts_with("Access denied"),
        "unauthorized callback must be denied, got {sent:?}"
    );
    assert!(
        calls.lock().unwrap().is_empty(),
        "set_model must not run for an unauthorized user"
    );

    manager.stop().await;
}

/// A `model:` button callback must not switch the model when the channel blocks `/model`.
#[tokio::test]
async fn model_button_callback_respects_blocked_model_command() {
    let agent = AgentId::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let handle = Arc::new(ModelGateHandle {
        agent,
        denied_user: None,
        set_model_calls: calls.clone(),
    });
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("member".to_string(), agent);

    let (adapter, tx) = MockAdapter::new_with_overrides(
        "test-adapter",
        ChannelType::Telegram,
        Some(ChannelOverrides {
            blocked_commands: vec!["model".to_string()],
            ..Default::default()
        }),
    );
    let adapter_ref = adapter.clone();
    let mut manager = BridgeManager::new(handle, router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_model_callback("member", "model:most-expensive"))
        .await
        .unwrap();

    wait_until("disabled-command reply", || {
        !adapter_ref.get_sent().is_empty()
    })
    .await;
    let sent = adapter_ref.get_sent();
    assert!(
        sent[0].1.contains("/model is disabled"),
        "blocked /model callback must be refused, got {sent:?}"
    );
    assert!(
        calls.lock().unwrap().is_empty(),
        "set_model must not run when /model is blocked on the channel"
    );

    manager.stop().await;
}

/// The gate must not break the authorized path: an allowed member's `model:` callback still switches the model.
#[tokio::test]
async fn model_button_callback_switches_model_for_authorized_user() {
    let agent = AgentId::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let handle = Arc::new(ModelGateHandle {
        agent,
        denied_user: Some("intruder".to_string()),
        set_model_calls: calls.clone(),
    });
    let router = Arc::new(AgentRouter::new());
    router.set_user_default("member".to_string(), agent);

    let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
    let mut manager = BridgeManager::new(handle, router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    tx.send(make_model_callback("member", "model:fast-model"))
        .await
        .unwrap();

    wait_until("set_model call", || !calls.lock().unwrap().is_empty()).await;
    assert_eq!(
        calls.lock().unwrap().clone(),
        vec![(agent, "fast-model".to_string())]
    );

    manager.stop().await;
}

// ---------------------------------------------------------------------------
// #8704 — attachment fallback text must not carry the Telegram bot token
// ---------------------------------------------------------------------------

fn make_content_msg(
    channel: ChannelType,
    user_id: &str,
    id: &str,
    content: ChannelContent,
) -> ChannelMessage {
    ChannelMessage {
        channel,
        platform_message_id: id.to_string(),
        sender: ChannelUser {
            platform_id: user_id.to_string(),
            display_name: "TestUser".to_string(),
            librefang_user: None,
        },
        content,
        target_agent: None,
        timestamp: chrono::Utc::now(),
        is_group: false,
        thread_id: None,
        metadata: HashMap::new(),
    }
}

/// The Telegram sidecars hand the daemon `…/file/bot<id>:<secret>/<path>` URLs, because the Bot API carries the credential in the path rather than an auth header.
///
/// With `message_debounce_ms` at its default of `0` — the fast path in `BridgeManager::start_adapter` — the agent never sees `content_to_text`'s placeholder: it sees the fallback string built inline in `dispatch_message`, which is also what `message_journal.jsonl` records (`content: text.clone()`).
/// That is the site the incident went through, so it needs its own test rather than the helper's unit tests.
///
/// The loopback URL is refused by the SSRF guard before a socket is opened, so the download fails deterministically and dispatch falls back to the text.
#[tokio::test]
async fn attachment_fallback_does_not_leak_the_telegram_bot_token() {
    const SECRET: &str = "AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw";
    let url = format!("http://127.0.0.1:9/file/bot123456:{SECRET}/voice/file_7.oga");

    let cases = vec![
        ChannelContent::Image {
            url: url.clone(),
            caption: None,
            mime_type: None,
        },
        ChannelContent::File {
            url: url.clone(),
            filename: "report.pdf".to_string(),
        },
        ChannelContent::Voice {
            url: url.clone(),
            duration_seconds: 4,
            caption: None,
        },
        ChannelContent::Video {
            url: url.clone(),
            caption: None,
            duration_seconds: 9,
            filename: None,
        },
        ChannelContent::Audio {
            url: url.clone(),
            caption: None,
            duration_seconds: 9,
            title: None,
            performer: None,
        },
        ChannelContent::Animation {
            url: url.clone(),
            caption: None,
            duration_seconds: 3,
        },
        // Both branches of every `match caption` render the URL, so the same six run with a caption: a mask lost in only the `Some(_)` branch has to fail here.
        ChannelContent::Image {
            url: url.clone(),
            caption: Some("a cat".to_string()),
            mime_type: None,
        },
        ChannelContent::Voice {
            url: url.clone(),
            duration_seconds: 4,
            caption: Some("listen".to_string()),
        },
        ChannelContent::Video {
            url: url.clone(),
            caption: Some("watch".to_string()),
            duration_seconds: 9,
            filename: None,
        },
        ChannelContent::Audio {
            url: url.clone(),
            caption: Some("track".to_string()),
            duration_seconds: 9,
            title: None,
            performer: None,
        },
        ChannelContent::Animation {
            url: url.clone(),
            caption: Some("lol".to_string()),
            duration_seconds: 3,
        },
    ];

    let spy = WarnSpy::install();

    for content in cases {
        let label = format!("{content:?}");
        let agent_id = AgentId::new();
        let handle = Arc::new(MockHandle::new(vec![(agent_id, "coder".to_string())]));
        let router = Arc::new(AgentRouter::new());
        router.set_user_default("user1".to_string(), agent_id);

        let (adapter, tx) = MockAdapter::new("test-adapter", ChannelType::Telegram);
        let mut manager = BridgeManager::new(handle.clone(), router);
        manager.start_adapter(adapter.clone()).await.unwrap();

        tx.send(make_content_msg(
            ChannelType::Telegram,
            "user1",
            "msg-1",
            content,
        ))
        .await
        .unwrap();

        wait_until("attachment fallback dispatch", || {
            !handle.received.lock().unwrap().is_empty()
        })
        .await;

        let received = handle.received.lock().unwrap().clone();
        assert_eq!(received.len(), 1, "expected one turn for {label}");
        let prompt = &received[0].1;
        assert!(
            !prompt.contains(SECRET),
            "the bot token reached the agent through the attachment fallback for {label}: {prompt}"
        );
        assert!(
            prompt.contains("bot123456:<redacted>"),
            "the fallback must keep the masked URL shape for {label}, got: {prompt}"
        );

        let warns = spy.seen().join("\n");
        assert!(
            !warns.contains(SECRET),
            "a warning emitted while handling {label} leaked the token: {warns}"
        );

        manager.stop().await;
    }
}

// ---------------------------------------------------------------------------
// `/schedule add` owner (#8711)
// ---------------------------------------------------------------------------

/// Records the `sender_id` the bridge hands to `/schedule add`.
///
/// The unit test in `bridge.rs` starts at `handle_command`, so it cannot see the step before it — `sender_user_id(message)`, which resolves the individual speaker out of a group message's metadata.
/// Swapping that for `sender.platform_id` anywhere in the dispatch is exactly the drift this handle exists to catch, and both dispatch paths now share `run_command` so there is one place to get it wrong.
struct ScheduleOwnerHandle {
    seen: Mutex<Vec<Option<String>>>,
}

#[async_trait]
impl ChannelBridgeHandle for ScheduleOwnerHandle {
    async fn send_message(&self, _agent_id: AgentId, _message: &str) -> Result<String, String> {
        Ok(String::new())
    }
    async fn find_agent_by_name(&self, _name: &str) -> Result<Option<AgentId>, String> {
        Ok(Some(AgentId::new()))
    }
    async fn list_agents(&self) -> Result<Vec<(AgentId, String)>, String> {
        Ok(Vec::new())
    }
    async fn spawn_agent_by_name(&self, _manifest_name: &str) -> Result<AgentId, String> {
        Err("spawn not implemented in mock".to_string())
    }
    async fn manage_schedule_text(
        &self,
        _action: &str,
        _args: &[String],
        sender_id: Option<&str>,
    ) -> String {
        self.seen
            .lock()
            .unwrap()
            .push(sender_id.map(str::to_string));
        "recorded".to_string()
    }
    fn record_consumer_lag(&self, _n: u64, _ctx: &'static str) {
        // Test mock: no event bus to forward to.
    }
}

/// `/schedule add` must own the job for the person who typed it, resolved from the message the way every other per-user decision is.
/// In a group the `platform_id` is the room, so a command path reading it directly would attribute one member's schedule to the whole chat — and, since the job's fires write memory under that peer, to nobody in particular once strict peer recall filters on it.
#[tokio::test]
async fn schedule_add_through_the_inbound_path_uses_the_resolved_sender_id() {
    use librefang_channels::bridge::SENDER_USER_ID_KEY;

    let handle = Arc::new(ScheduleOwnerHandle {
        seen: Mutex::new(Vec::new()),
    });
    let router = Arc::new(AgentRouter::new());
    let (adapter, tx) = MockAdapter::new("schedule-owner-adapter", ChannelType::Slack);
    let mut manager = BridgeManager::new(handle.clone(), router);
    manager.start_adapter(adapter.clone()).await.unwrap();

    let mut msg = make_command_msg(
        ChannelType::Slack,
        "C0DESIGN",
        "schedule",
        vec!["add", "coder", "0", "9", "*", "*", "*", "probe"],
    );
    msg.is_group = true;
    msg.metadata.insert(
        SENDER_USER_ID_KEY.to_string(),
        serde_json::Value::String("U09ABC".to_string()),
    );
    tx.send(msg).await.unwrap();
    wait_until("schedule add reached the handle", || {
        !handle.seen.lock().unwrap().is_empty()
    })
    .await;

    assert_eq!(
        handle.seen.lock().unwrap().clone(),
        vec![Some("U09ABC".to_string())],
        "the speaker resolved out of the group metadata owns the job; the room id must never become the owner"
    );
}
