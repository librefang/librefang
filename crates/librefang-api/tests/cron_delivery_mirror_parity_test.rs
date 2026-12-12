//! The cron delivery record and the `channel_send` mirror describe the same
//! class of event — "an agent published this text into this chat" — from two
//! writers that do not share code. These two tests are the pin that keeps them
//! agreeing:
//!
//!   1. The envelope is byte-identical (same field order, same JSON escaping,
//!      same `mirror_from` attribution).
//!   2. A publication addressed by sidecar *instance* name lands in the same
//!      session as an in-turn send to that instance — i.e. the record resolves
//!      the instance back to the channel type, exactly as the mirror does
//!      (#8862).
//!
//! `channel_send`'s mirror helper is `pub(super)` inside `librefang-runtime`, so
//! the mirror is exercised the way production reaches it: through
//! `POST /api/tools/{name}/invoke`. `agent_id` travels as a **query** parameter
//! (`invoke_tool` reads `params.get("agent_id")`); without it the route passes
//! `caller_agent_id: None`, the mirror silently skips, and test 1 would compare
//! the record against an empty session and pass for the wrong reason.
//!
//! Run: cargo test -p librefang-api --test cron_delivery_mirror_parity_test

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures::Stream;
use librefang_api::{routes::AppState, server};
use librefang_channels::types::{
    ChannelAdapter, ChannelContent, ChannelMessage, ChannelType, ChannelUser,
};
use librefang_kernel::{KernelApi, LibreFangKernel};
use librefang_types::agent::{AgentId, AgentManifest, SessionId};
use librefang_types::config::{
    DefaultModelConfig, KernelConfig, SidecarChannelConfig, ToolInvokeConfig,
};
use librefang_types::message::MessageContent;
use librefang_types::scheduler::{CronDelivery, CronDeliveryTarget};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct RecordingChannelAdapter {
    name: String,
    channel_type: ChannelType,
    account_id: Option<String>,
    sent: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl ChannelAdapter for RecordingChannelAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn channel_type(&self) -> ChannelType {
        self.channel_type.clone()
    }

    fn account_id(&self) -> Option<&str> {
        self.account_id.as_deref()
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

struct Harness {
    app: axum::Router,
    kernel: Arc<dyn KernelApi>,
    sent: Arc<Mutex<Vec<String>>>,
    _state: Arc<AppState>,
    _tmp: tempfile::TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.kernel.shutdown();
    }
}

/// Boot a daemon whose single channel is a `[[sidecar_channels]]` entry, with
/// the `channel_send` tool enabled for out-of-band invocation.
async fn boot(name: &str, channel_type: &str, default_agent: &str) -> Harness {
    let tmp = tempfile::tempdir().expect("tempdir");
    librefang_kernel::registry_sync::seed_registry_fixture_for_tests(tmp.path());

    let sidecar: SidecarChannelConfig = serde_json::from_value(serde_json::json!({
        "name": name,
        "command": "python3",
        "channel_type": channel_type,
        "default_agent": default_agent,
    }))
    .expect("valid SidecarChannelConfig");

    let config = KernelConfig {
        home_dir: tmp.path().to_path_buf(),
        data_dir: tmp.path().join("data"),
        default_model: DefaultModelConfig {
            provider: "ollama".to_string(),
            model: "test-model".to_string(),
            api_key_env: "OLLAMA_API_KEY".to_string(),
            base_url: None,
            message_timeout_secs: 300,
            extra_params: std::collections::BTreeMap::new(),
            cli_profile_dirs: Vec::new(),
        },
        tool_invoke: ToolInvokeConfig {
            enabled: true,
            allowlist: vec!["channel_send".into()],
        },
        sidecar_channels: vec![sidecar],
        ..KernelConfig::default()
    };

    let kernel = LibreFangKernel::boot_with_config(config).expect("kernel boot");
    let kernel = Arc::new(kernel);
    Arc::clone(&kernel).set_self_handle();

    let sent = Arc::new(Mutex::new(Vec::new()));

    let kernel_dyn: Arc<dyn KernelApi> = kernel.clone();
    let (app, state) = server::build_router(kernel_dyn, "127.0.0.1:0".parse().expect("addr")).await;

    // Registered *after* the router: `build_router` brings up the channel
    // bridge, which keys the adapter map from `[[sidecar_channels]]` and would
    // otherwise replace this stub with a real (process-backed) adapter.
    let adapter: Arc<dyn ChannelAdapter> = Arc::new(RecordingChannelAdapter {
        name: name.to_string(),
        channel_type: ChannelType::Custom(channel_type.to_string()),
        // The bridge stamps a sidecar's config `name` as its account id; a
        // channel whose name *is* its type has no separate account.
        account_id: (name != channel_type).then(|| name.to_string()),
        sent: Arc::clone(&sent),
    });
    kernel
        .channel_adapters_ref()
        .insert(name.to_string(), Arc::clone(&adapter));
    kernel
        .channel_adapters_ref()
        .insert(format!("{name}:{name}"), adapter);

    Harness {
        app,
        kernel,
        sent,
        _state: state,
        _tmp: tmp,
    }
}

fn spawn_agent(h: &Harness, name: &str) -> AgentId {
    h.kernel
        .spawn_agent_typed(AgentManifest {
            name: name.to_string(),
            source_template: None,
            ..AgentManifest::default()
        })
        .expect("spawn fixture agent")
}

/// `POST /api/tools/channel_send/invoke?agent_id=<uuid>` — the production
/// out-of-band route, and the only way to reach the mirror from here.
async fn invoke_channel_send(
    h: &Harness,
    caller: AgentId,
    body: serde_json::Value,
) -> (StatusCode, String) {
    let mut req = Request::builder()
        .method("POST")
        .uri(format!("/api/tools/channel_send/invoke?agent_id={caller}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            0,
        ))));

    let resp = h.app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body bytes");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

fn envelope(from: AgentId, body: &str) -> String {
    format!(
        "{{\"mirror_from\":{},\"body\":{}}}",
        serde_json::to_string(&from.to_string()).unwrap(),
        serde_json::to_string(body).unwrap(),
    )
}

fn messages(h: &Harness, session_id: SessionId) -> Vec<String> {
    h.kernel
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

async fn deliver(h: &Harness, job_agent: AgentId, body: &str, target: CronDeliveryTarget) {
    h.kernel
        .clone()
        .deliver_cron_output(
            job_agent,
            "parity-job",
            body,
            false,
            &CronDelivery::None,
            &[target],
        )
        .await;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// One event, one representation: the scheduler's record and the in-turn mirror
/// must write the same bytes, so the model never sees the same kind of event
/// described two ways.
#[tokio::test(flavor = "multi_thread")]
async fn envelope_is_byte_identical_to_the_channel_send_mirror() {
    let h = boot("telegram", "telegram", "chat-owner").await;
    let owner = spawn_agent(&h, "chat-owner");
    let job_agent = spawn_agent(&h, "job-agent");

    let (status, body) = invoke_channel_send(
        &h,
        job_agent,
        serde_json::json!({
            "channel": "telegram",
            "recipient": "chat-a",
            "message": "identical text",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "channel_send must succeed: {body}");

    deliver(
        &h,
        job_agent,
        "identical text",
        CronDeliveryTarget::Channel {
            channel_type: "telegram".to_string(),
            recipient: "chat-b".to_string(),
            thread_id: None,
            account_id: None,
        },
    )
    .await;

    let mirror_session =
        LibreFangKernel::channel_session_id(owner, "telegram", Some("chat-a"), false);
    let record_session =
        LibreFangKernel::channel_session_id(owner, "telegram", Some("chat-b"), false);
    let mirrored = messages(&h, mirror_session);
    let recorded = messages(&h, record_session);

    assert_eq!(
        mirrored.len(),
        1,
        "the mirror must actually have written something, or this pin compares \
         the record against an empty session: {mirrored:?}"
    );
    assert_eq!(
        recorded, mirrored,
        "the cron record must be byte-identical to the channel_send mirror"
    );
    assert_eq!(recorded, vec![envelope(job_agent, "identical text")]);
    assert_eq!(
        h.sent.lock().unwrap().as_slice(),
        ["chat-a:identical text", "chat-b:identical text"],
        "both publications really went over the wire"
    );
}

/// A send addressed by sidecar instance name and a scheduled publication to the
/// same instance must land in one session — the chat's session — even though
/// the instance is not the scope name anywhere else.
#[tokio::test(flavor = "multi_thread")]
async fn cron_and_mirror_share_one_session_for_a_named_instance() {
    let h = boot("bot-a", "telegram", "chat-owner").await;
    let owner = spawn_agent(&h, "chat-owner");
    let job_agent = spawn_agent(&h, "job-agent");

    let (status, body) = invoke_channel_send(
        &h,
        job_agent,
        serde_json::json!({
            "channel": "bot-a",
            "recipient": "chat-c",
            "message": "from the turn",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "channel_send must succeed: {body}");

    deliver(
        &h,
        job_agent,
        "from the scheduler",
        CronDeliveryTarget::Channel {
            channel_type: "bot-a".to_string(),
            recipient: "chat-c".to_string(),
            thread_id: None,
            account_id: None,
        },
    )
    .await;

    let session = LibreFangKernel::channel_session_id(owner, "telegram", Some("chat-c"), false);
    let texts = messages(&h, session);
    assert_eq!(
        texts,
        vec![
            envelope(job_agent, "from the turn"),
            envelope(job_agent, "from the scheduler"),
        ],
        "both publications belong to the chat's session, not to an \
         <instance>:<chat> id no inbound turn reads"
    );

    let instance_scoped = SessionId::for_sender_scope(owner, "bot-a", Some("chat-c"));
    assert!(
        messages(&h, instance_scoped).is_empty(),
        "nothing may be written under the instance-scoped id"
    );
    assert_eq!(
        h.sent.lock().unwrap().as_slice(),
        ["chat-c:from the turn", "chat-c:from the scheduler"],
        "the instance really carried both publications"
    );
}
