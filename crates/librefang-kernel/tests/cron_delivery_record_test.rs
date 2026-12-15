//! A declared cron delivery must leave a record in the target conversation's
//! session, so the next agent turn in that chat knows what was published.
//!
//! What this file pins, through the real entry point
//! (`LibreFangKernel::deliver_cron_output`) and a real channel adapter:
//!
//!   1. The legacy `delivery: CronDelivery::Channel` wing records after a
//!      successful send — the wing the bug report was about.
//!   2. A successful non-channel target (`webhook`, `local_file`) is *not*
//!      recorded: those have no conversation.
//!   3. Both wings publishing the same text into the same chat collapse into one
//!      record, because the human saw one message either way.
//!   4. `silent` runs and empty output publish nothing, so they record nothing
//!      and do not create a session. The old `(cron heartbeat: empty output)`
//!      marker would show up here as a phantom message.
//!
//! No daemon, no LLM, no network: the adapter is a stub and the webhook target
//! points at a local mock.
//!
//! Run: cargo test -p librefang-kernel --test cron_delivery_record_test

use async_trait::async_trait;
use futures::Stream;
use librefang_channels::types::{
    ChannelAdapter, ChannelContent, ChannelMessage, ChannelType, ChannelUser,
};
use librefang_kernel::{KernelApi, LibreFangKernel};
use librefang_types::agent::{AgentId, AgentManifest, SessionId};
use librefang_types::config::{KernelConfig, MemoryConfig, SidecarChannelConfig};
use librefang_types::message::MessageContent;
use librefang_types::scheduler::{CronDelivery, CronDeliveryTarget};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// Adapter that records what the delivery path handed it.
struct RecordingChannelAdapter {
    name: String,
    channel_type: ChannelType,
    sent: Arc<Mutex<Vec<String>>>,
    /// Refuse every send, the way a dead token or an unparseable recipient does.
    fail: bool,
}

impl RecordingChannelAdapter {
    fn new(channel_type: &str, sent: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            name: channel_type.to_string(),
            channel_type: ChannelType::Custom(channel_type.to_string()),
            sent,
            fail: false,
        }
    }

    fn failing(channel_type: &str, sent: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            fail: true,
            ..Self::new(channel_type, sent)
        }
    }
}

#[async_trait]
impl ChannelAdapter for RecordingChannelAdapter {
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
        Ok(Box::pin(futures::stream::empty()))
    }

    async fn send(
        &self,
        user: &ChannelUser,
        content: ChannelContent,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if self.fail {
            return Err(format!("mock: forced failure on '{}'", self.name).into());
        }
        if let ChannelContent::Text(text) = content {
            self.sent
                .lock()
                .expect("recording adapter lock")
                .push(format!("{}:{text}", user.platform_id));
        }
        Ok(())
    }

    async fn stop(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }
}

/// Boot a kernel whose only channel is a `[[sidecar_channels]]` entry named
/// `telegram`, with the given `default_agent` — the shape the daemon runs in
/// production, and the only way `resolve_channel_owner` finds a fallback.
fn boot(default_agent: Option<&str>) -> (Arc<LibreFangKernel>, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home_dir = tmp.path().to_path_buf();
    let data_dir = home_dir.join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir");
    std::fs::create_dir_all(home_dir.join("workspaces").join("agents")).expect("workspaces");

    let mut entry = serde_json::json!({
        "name": "telegram",
        "command": "python3",
        "channel_type": "telegram",
    });
    if let Some(agent) = default_agent {
        entry["default_agent"] = serde_json::json!(agent);
    }
    let sidecar: SidecarChannelConfig =
        serde_json::from_value(entry).expect("valid SidecarChannelConfig");

    let config = KernelConfig {
        home_dir,
        data_dir: data_dir.clone(),
        network_enabled: false,
        memory: MemoryConfig {
            sqlite_path: Some(data_dir.join("test.db")),
            ..Default::default()
        },
        sidecar_channels: vec![sidecar],
        ..KernelConfig::default()
    };
    let kernel = LibreFangKernel::boot_with_config(config).expect("kernel boots");
    (Arc::new(kernel), tmp)
}

fn spawn_agent(kernel: &Arc<LibreFangKernel>, name: &str, workspace: Option<PathBuf>) -> AgentId {
    kernel
        .spawn_agent_typed(AgentManifest {
            name: name.to_string(),
            workspace,
            source_template: None,
            ..AgentManifest::default()
        })
        .expect("spawn fixture agent")
}

fn envelope(from: AgentId, body: &str) -> String {
    format!(
        "{{\"mirror_from\":{},\"body\":{}}}",
        serde_json::to_string(&from.to_string()).unwrap(),
        serde_json::to_string(body).unwrap(),
    )
}

fn messages(kernel: &Arc<LibreFangKernel>, session_id: SessionId) -> Vec<String> {
    kernel
        .memory_substrate()
        .get_session(session_id)
        .expect("get_session")
        .map(|session| {
            session
                .messages
                .iter()
                .map(|m| match &m.content {
                    MessageContent::Text(text) => text.clone(),
                    other => other.text_content().to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The reported bug: a job with `delivery = { channel = … }` sends the text and
/// leaves no trace in the conversation, so the next turn in that chat has no
/// idea what was published from it.
#[tokio::test(flavor = "multi_thread")]
async fn legacy_channel_delivery_is_recorded_in_the_chat_session() {
    let (kernel, _tmp) = boot(Some("chat-owner"));
    let sent = Arc::new(Mutex::new(Vec::new()));
    kernel.channel_adapters_ref().insert(
        "telegram".to_string(),
        Arc::new(RecordingChannelAdapter::new("telegram", sent.clone())),
    );

    let owner = spawn_agent(&kernel, "chat-owner", None);
    let job_agent = spawn_agent(&kernel, "job-agent", None);

    // No fan-out targets: this is the legacy wing on its own.
    let delivery = CronDelivery::Channel {
        channel: "telegram".to_string(),
        to: "chat-9".to_string(),
    };
    kernel
        .clone()
        .deliver_cron_output(
            job_agent,
            "hourly-digest",
            "scheduled hello",
            false,
            &delivery,
            &[],
        )
        .await;

    assert_eq!(
        sent.lock().unwrap().as_slice(),
        ["chat-9:scheduled hello"],
        "the legacy wing still sends exactly as before"
    );

    let session_id = LibreFangKernel::channel_session_id(owner, "telegram", Some("chat-9"), false);
    assert_eq!(
        messages(&kernel, session_id),
        vec![envelope(job_agent, "scheduled hello")],
        "the sent text must be recorded in the chat's own session"
    );
}

/// A successful `webhook` / `local_file` target has no conversation, so it must
/// not produce a transcript line — and the two wings publishing identical text
/// into the same chat are one publication as far as the transcript goes.
#[tokio::test(flavor = "multi_thread")]
async fn non_channel_targets_are_not_recorded_and_duplicate_wings_record_once() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (kernel, tmp) = boot(Some("chat-owner"));
    let sent = Arc::new(Mutex::new(Vec::new()));
    kernel.channel_adapters_ref().insert(
        "telegram".to_string(),
        Arc::new(RecordingChannelAdapter::new("telegram", sent.clone())),
    );

    let workspace = tmp.path().join("workspaces").join("agents").join("job");
    std::fs::create_dir_all(&workspace).unwrap();
    let owner = spawn_agent(&kernel, "chat-owner", None);
    let job_agent = spawn_agent(&kernel, "job-agent", Some(workspace.clone()));

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let delivery = CronDelivery::Channel {
        channel: "telegram".to_string(),
        to: "chat-9".to_string(),
    };
    let targets = vec![
        CronDeliveryTarget::Channel {
            channel_type: "telegram".to_string(),
            recipient: "chat-9".to_string(),
            thread_id: None,
            account_id: None,
        },
        CronDeliveryTarget::Webhook {
            url: format!("{}/hook", server.uri()),
            auth_header: None,
        },
        CronDeliveryTarget::LocalFile {
            path: "out.txt".to_string(),
            append: true,
        },
    ];
    kernel
        .clone()
        .deliver_cron_output(
            job_agent,
            "hourly-digest",
            "scheduled hello",
            false,
            &delivery,
            &targets,
        )
        .await;

    assert_eq!(
        sent.lock().unwrap().len(),
        2,
        "legacy wing plus the channel fan-out target — sends are unchanged"
    );
    assert!(
        workspace.join("out.txt").exists(),
        "the local_file target really succeeded, so the assertion below is about a successful non-channel target"
    );

    let session_id = LibreFangKernel::channel_session_id(owner, "telegram", Some("chat-9"), false);
    assert_eq!(
        messages(&kernel, session_id),
        vec![envelope(job_agent, "scheduled hello")],
        "one record for two identical publications; webhook and file leave nothing"
    );
}

/// Nothing was published, so nothing may be recorded — and no session may be
/// created for a chat that only ever received an empty run.
#[tokio::test(flavor = "multi_thread")]
async fn silent_and_empty_output_leave_no_record() {
    let (kernel, _tmp) = boot(Some("chat-owner"));
    let sent = Arc::new(Mutex::new(Vec::new()));
    kernel.channel_adapters_ref().insert(
        "telegram".to_string(),
        Arc::new(RecordingChannelAdapter::new("telegram", sent.clone())),
    );

    let owner = spawn_agent(&kernel, "chat-owner", None);
    let job_agent = spawn_agent(&kernel, "job-agent", None);
    let delivery = CronDelivery::None;
    let targets = vec![CronDeliveryTarget::Channel {
        channel_type: "telegram".to_string(),
        recipient: "chat-9".to_string(),
        thread_id: None,
        account_id: None,
    }];

    kernel
        .clone()
        .deliver_cron_output(job_agent, "hourly", "", false, &delivery, &targets)
        .await;
    kernel
        .clone()
        .deliver_cron_output(job_agent, "hourly", "silenced", true, &delivery, &targets)
        .await;

    assert!(
        sent.lock().unwrap().is_empty(),
        "neither an empty run nor a silent one may send anything"
    );

    let session_id = LibreFangKernel::channel_session_id(owner, "telegram", Some("chat-9"), false);
    assert!(
        messages(&kernel, session_id).is_empty(),
        "the retired heartbeat marker must not reappear as a phantom publication"
    );
}

/// A send that failed published nothing, so the conversation must stay empty.
///
/// The fan-out wing has its own test for this; the legacy wing — the one this
/// PR was written for — did not, and a record added above the `match` would
/// have written "the agent said this" about a message nobody received.
#[tokio::test(flavor = "multi_thread")]
async fn failed_legacy_send_is_not_recorded() {
    let (kernel, _tmp) = boot(Some("chat-owner"));
    let sent = Arc::new(Mutex::new(Vec::new()));
    kernel.channel_adapters_ref().insert(
        "telegram".to_string(),
        Arc::new(RecordingChannelAdapter::failing("telegram", sent.clone())),
    );

    let owner = spawn_agent(&kernel, "chat-owner", None);
    let job_agent = spawn_agent(&kernel, "job-agent", None);

    let delivery = CronDelivery::Channel {
        channel: "telegram".to_string(),
        to: "chat-9".to_string(),
    };
    kernel
        .clone()
        .deliver_cron_output(
            job_agent,
            "hourly",
            "never delivered",
            false,
            &delivery,
            &[],
        )
        .await;

    assert!(
        sent.lock().unwrap().is_empty(),
        "the adapter refused the send"
    );
    let session_id = LibreFangKernel::channel_session_id(owner, "telegram", Some("chat-9"), false);
    assert!(
        messages(&kernel, session_id).is_empty(),
        "a failed delivery must not be recorded as published"
    );
}

/// An empty run is not a publication, but a liveness webhook still hears the fire.
///
/// The conversation and the file are suppressed: a file target would either truncate the last report (`append = false`) or append a blank line (`append = true`), which destroys more than the ping is worth.
#[tokio::test(flavor = "multi_thread")]
async fn empty_output_keeps_webhooks_firing_and_leaves_files_alone() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (kernel, tmp) = boot(Some("chat-owner"));
    let sent = Arc::new(Mutex::new(Vec::new()));
    kernel.channel_adapters_ref().insert(
        "telegram".to_string(),
        Arc::new(RecordingChannelAdapter::new("telegram", sent.clone())),
    );

    let workspace = tmp.path().join("workspaces").join("agents").join("job");
    std::fs::create_dir_all(workspace.join("health")).unwrap();
    let liveness = workspace.join("health").join("last-run.log");
    std::fs::write(&liveness, "previous run output\n").unwrap();
    let appended = workspace.join("health").join("audit.log");
    std::fs::write(&appended, "previous run output\n").unwrap();

    let owner = spawn_agent(&kernel, "chat-owner", None);
    let job_agent = spawn_agent(&kernel, "job-agent", Some(workspace.clone()));

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let targets = vec![
        CronDeliveryTarget::Channel {
            channel_type: "telegram".to_string(),
            recipient: "chat-9".to_string(),
            thread_id: None,
            account_id: None,
        },
        CronDeliveryTarget::Webhook {
            url: format!("{}/hook", server.uri()),
            auth_header: None,
        },
        CronDeliveryTarget::LocalFile {
            path: "health/last-run.log".to_string(),
            // The default, and the shape that used to truncate.
            append: false,
        },
        CronDeliveryTarget::LocalFile {
            path: "health/audit.log".to_string(),
            // Appending mode: harmless in content terms, but a blank line is
            // not a signal either, so it must stay untouched too.
            append: true,
        },
    ];
    kernel
        .clone()
        .deliver_cron_output(
            job_agent,
            "hourly",
            "",
            false,
            &CronDelivery::None,
            &targets,
        )
        .await;

    assert!(
        sent.lock().unwrap().is_empty(),
        "a conversation receives nothing when the run had nothing to say"
    );
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        1,
        "a liveness webhook must still see the fire"
    );
    assert_eq!(
        std::fs::read_to_string(&liveness).unwrap(),
        "previous run output\n",
        "an empty run must not truncate the last report a machine reads"
    );
    assert_eq!(
        std::fs::read_to_string(&appended).unwrap(),
        "previous run output\n",
        "an empty run must not append a blank line to a file it cannot say anything about"
    );
    let session_id = LibreFangKernel::channel_session_id(owner, "telegram", Some("chat-9"), false);
    assert!(messages(&kernel, session_id).is_empty());
}
