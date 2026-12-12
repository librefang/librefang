//! Integration tests for the per-conversation turn queue routes.
//!
//! Refs #8849 — the queue's storage and gate live in the kernel; the operator
//! surface is four routes. These tests drive the production router
//! (`server::build_router`) with `tower::ServiceExt::oneshot`, so the real auth
//! middleware and handlers are in play, and seed the lane through the same
//! `TurnQueueStore` the gate writes through. No LLM call happens: a queued row
//! is only replayed by a runner. The first test ends with a `resume`, which
//! spawns the drainer on purpose; nothing is asserted after it, and the
//! harness's `Drop` shuts the kernel down.
//!
//! Routes covered:
//!   GET    /api/agents/{id}/queue            (list, 400 without session_id)
//!   POST   /api/agents/{id}/queue/pause      (read back as paused)
//!   POST   /api/agents/{id}/queue/resume     (read back as running)
//!   DELETE /api/agents/{id}/queue/{admission} (discard, 404 for another agent)
//!
//! Run: cargo test -p librefang-api --test turn_queue_routes_test

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use librefang_api::routes::AppState;
use librefang_api::server;
use librefang_kernel::LibreFangKernel;
use librefang_memory::TurnQueueStore;
use librefang_types::agent::{AgentId, AgentManifest, SessionId};
use librefang_types::config::{DefaultModelConfig, KernelConfig};
use std::sync::Arc;
use tower::ServiceExt;

const TEST_TOKEN: &str = "test-secret";

struct Harness {
    app: axum::Router,
    state: Arc<AppState>,
    _tmp: tempfile::TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.state.kernel.shutdown();
    }
}

async fn boot() -> Harness {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("data")).expect("data dir");
    let config = KernelConfig {
        home_dir: tmp.path().to_path_buf(),
        data_dir: tmp.path().join("data"),
        api_key: TEST_TOKEN.to_string(),
        default_model: DefaultModelConfig {
            provider: "ollama".to_string(),
            model: "test-model".to_string(),
            api_key_env: "OLLAMA_API_KEY".to_string(),
            base_url: None,
            message_timeout_secs: 300,
            extra_params: Default::default(),
            cli_profile_dirs: Vec::new(),
        },
        ..KernelConfig::default()
    };
    let kernel = Arc::new(LibreFangKernel::boot_with_config(config).expect("kernel boot"));
    kernel.set_self_handle();
    let (app, state) = server::build_router(kernel, "127.0.0.1:0".parse().expect("addr")).await;
    Harness {
        app,
        state,
        _tmp: tmp,
    }
}

fn spawn_agent(state: &Arc<AppState>, name: &str) -> AgentId {
    let manifest = AgentManifest {
        name: name.to_string(),
        source_template: None,
        ..AgentManifest::default()
    };
    state
        .kernel
        .spawn_agent_typed(manifest)
        .expect("spawn_agent")
}

fn store(state: &Arc<AppState>) -> TurnQueueStore {
    TurnQueueStore::new(state.kernel.memory_substrate().pool())
}

fn request(method: Method, path: &str, body: Option<serde_json::Value>) -> Request<Body> {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {TEST_TOKEN}"));
    match body {
        Some(value) => builder
            .header("content-type", "application/json")
            .body(Body::from(value.to_string()))
            .expect("request"),
        None => builder.body(Body::empty()).expect("request"),
    }
}

async fn call(app: &axum::Router, req: Request<Body>) -> (StatusCode, serde_json::Value) {
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, value)
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_routes_list_pause_resume_and_discard() {
    let harness = boot().await;
    let agent = spawn_agent(&harness.state, "queue-routes");
    let session = SessionId::new();
    let queue = store(&harness.state);

    // An empty lane reads cleanly.
    let (status, lane) = call(
        &harness.app,
        request(
            Method::GET,
            &format!("/api/agents/{agent}/queue?session_id={session}"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(lane["paused"], false);
    assert_eq!(lane["pending"].as_array().expect("pending").len(), 0);

    // Enqueue two turns the way the gate does, then list them in order.
    let first = queue
        .enqueue(
            &agent.to_string(),
            &session.to_string(),
            "operator",
            "webui",
            "first queued",
        )
        .expect("enqueue first");
    queue
        .enqueue(
            &agent.to_string(),
            &session.to_string(),
            "operator",
            "webui",
            "second queued",
        )
        .expect("enqueue second");
    let (status, lane) = call(
        &harness.app,
        request(
            Method::GET,
            &format!("/api/agents/{agent}/queue?session_id={session}"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let pending = lane["pending"].as_array().expect("pending");
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0]["admission_id"], first.admission_id.as_str());
    assert_eq!(pending[0]["body"], "first queued");
    assert_eq!(pending[1]["body"], "second queued");

    // Pause with work queued, and read it back: the rows stay listed.
    let (status, _) = call(
        &harness.app,
        request(
            Method::POST,
            &format!("/api/agents/{agent}/queue/pause"),
            Some(serde_json::json!({ "session_id": session.to_string() })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, lane) = call(
        &harness.app,
        request(
            Method::GET,
            &format!("/api/agents/{agent}/queue?session_id={session}"),
            None,
        ),
    )
    .await;
    assert_eq!(lane["paused"], true);
    assert_eq!(lane["pending"].as_array().expect("pending").len(), 2);

    // Discard the head; the list reflects it.
    let (status, body) = call(
        &harness.app,
        request(
            Method::DELETE,
            &format!("/api/agents/{agent}/queue/{}", first.admission_id),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["discarded"], first.admission_id.as_str());
    let (_, lane) = call(
        &harness.app,
        request(
            Method::GET,
            &format!("/api/agents/{agent}/queue?session_id={session}"),
            None,
        ),
    )
    .await;
    assert_eq!(lane["pending"].as_array().expect("pending").len(), 1);

    // Resume last: this is the call that spawns a drainer, so nothing after
    // it may assume the lane is still holding the remaining row untouched.
    let (status, body) = call(
        &harness.app,
        request(
            Method::POST,
            &format!("/api/agents/{agent}/queue/resume"),
            Some(serde_json::json!({ "session_id": session.to_string() })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // Read the resumed state from the answer, not from the lane: the drainer
    // this call starts may already have claimed the remaining row.
    assert_eq!(body["paused"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn discard_cannot_reach_another_agents_lane() {
    let harness = boot().await;
    let owner = spawn_agent(&harness.state, "queue-owner");
    let other = spawn_agent(&harness.state, "queue-other");
    let session = SessionId::new();
    let entry = store(&harness.state)
        .enqueue(
            &owner.to_string(),
            &session.to_string(),
            "operator",
            "webui",
            "owned",
        )
        .expect("enqueue");

    let (status, _) = call(
        &harness.app,
        request(
            Method::DELETE,
            &format!("/api/agents/{other}/queue/{}", entry.admission_id),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The row is still there for its owner.
    assert_eq!(
        store(&harness.state)
            .lane(&owner.to_string(), &session.to_string())
            .expect("lane")
            .len(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_agent_or_missing_session_is_rejected() {
    let harness = boot().await;
    let (status, _) = call(
        &harness.app,
        request(
            Method::GET,
            "/api/agents/not-a-uuid/queue?session_id=x",
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let agent = spawn_agent(&harness.state, "queue-bad-session");
    let (status, _) = call(
        &harness.app,
        request(Method::GET, &format!("/api/agents/{agent}/queue"), None),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
