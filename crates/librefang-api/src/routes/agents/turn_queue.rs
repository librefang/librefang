//! Per-conversation turn queue: list, discard, pause, resume, and the runner
//! that drains a lane once the conversation is free.
//!
//! The storage lives in the memory substrate (`TurnQueueStore`, migration 68)
//! so a queued turn survives a restart of the app or the daemon. The gate that
//! decides *whether* a message is queued is in `messaging.rs`, next to the
//! streaming dispatch it guards; this module is the operator surface plus the
//! worker that walks the queue.

use super::AppState;
use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;
use axum::Json;
use librefang_memory::{QueueState, TurnQueueEntry, TurnQueueStore};
use librefang_types::agent::{AgentId, SessionId};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Store handle over the shared memory pool.
pub(crate) fn store(state: &AppState) -> TurnQueueStore {
    TurnQueueStore::new(state.kernel.memory_substrate().pool())
}

/// One queued turn as the dashboard renders it.
#[derive(Debug, Serialize)]
pub struct QueueEntryView {
    pub admission_id: String,
    pub body: String,
    pub sender_id: String,
    pub channel: String,
    pub created_at: String,
}

impl From<TurnQueueEntry> for QueueEntryView {
    fn from(entry: TurnQueueEntry) -> Self {
        Self {
            admission_id: entry.admission_id,
            body: entry.body,
            sender_id: entry.sender_id,
            channel: entry.channel,
            created_at: entry.created_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct LaneView {
    pub paused: bool,
    pub pending: Vec<QueueEntryView>,
    pub lost: Vec<QueueEntryView>,
}

#[derive(Debug, Deserialize)]
pub struct LaneQuery {
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct LaneBody {
    pub session_id: Option<String>,
}

type ApiUser = Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>;

/// Parse the agent id and apply owner scoping in one place, so every queue route answers a non-owner exactly like an unknown agent: 404, never the lane.
///
/// A queued turn's body is the operator's message text, so the lane is as private as the session it belongs to.
fn owned_agent(
    state: &AppState,
    raw: &str,
    api_user: &ApiUser,
) -> Result<AgentId, axum::response::Response> {
    let agent_id = raw
        .parse::<uuid::Uuid>()
        .map(AgentId)
        .map_err(|_| super::ApiErrorResponse::bad_request("invalid agent id").into_response())?;
    if !crate::routes::can_access_agent(state, agent_id, api_user.as_ref()) {
        return Err(super::ApiErrorResponse::not_found("agent not found").into_response());
    }
    Ok(agent_id)
}

fn parse_session(raw: Option<&str>) -> Result<SessionId, String> {
    match raw {
        Some(s) => s
            .parse::<uuid::Uuid>()
            .map(SessionId)
            .map_err(|_| "invalid session_id: must be a UUID".to_string()),
        None => Err("session_id is required".to_string()),
    }
}

/// GET `/agents/{id}/queue?session_id=…` — the lane as the operator sees it.
#[utoipa::path(
    get,
    path = "/api/agents/{id}/queue",
    tag = "agents",
    summary = "Inspect the turn queue for an agent session",
    operation_id = "get_agent_queue",
    params(
        ("id" = String, Path, description = "ID"),
        ("session_id" = Option<String>, Query, description = "Session ID. Defaults to the main session"),
    ),
    responses(
        (status = 200, description = "Inspect the turn queue for an agent session", body = crate::types::JsonObject),
    )
)]
pub async fn get_lane(
    State(state): State<Arc<AppState>>,
    api_user: ApiUser,
    Path(id): Path<String>,
    Query(query): Query<LaneQuery>,
) -> impl IntoResponse {
    let agent_id = match owned_agent(&state, &id, &api_user) {
        Ok(agent_id) => agent_id,
        Err(response) => return response,
    };
    let Ok(session_id) = parse_session(query.session_id.as_deref()) else {
        return super::ApiErrorResponse::bad_request("session_id is required").into_response();
    };
    let store = store(&state);
    let (agent, session) = (agent_id.to_string(), session_id.to_string());
    let lane = (|| -> librefang_types::error::LibreFangResult<LaneView> {
        Ok(LaneView {
            paused: store.is_paused(&agent, &session)?,
            pending: store
                .lane(&agent, &session)?
                .into_iter()
                .map(Into::into)
                .collect(),
            lost: store
                .list_state(&agent, &session, QueueState::Lost)?
                .into_iter()
                .map(Into::into)
                .collect(),
        })
    })();
    match lane {
        Ok(lane) => Json(lane).into_response(),
        Err(e) => {
            tracing::warn!(error = %e, "failed to read the turn queue");
            super::ApiErrorResponse::internal("failed to read the turn queue").into_response()
        }
    }
}

/// DELETE `/agents/{id}/queue/{admission_id}` — drop a queued or lost turn.
#[utoipa::path(
    delete,
    path = "/api/agents/{id}/queue/{admission_id}",
    tag = "agents",
    summary = "Discard a queued turn by admission ID",
    operation_id = "discard_agent_turn",
    params(
        ("id" = String, Path, description = "ID"),
        ("admission_id" = String, Path, description = "Admission ID"),
    ),
    responses(
        (status = 200, description = "Discard a queued turn by admission ID", body = crate::types::JsonObject),
    )
)]
pub async fn discard(
    State(state): State<Arc<AppState>>,
    api_user: ApiUser,
    Path((id, admission_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let agent_id = match owned_agent(&state, &id, &api_user) {
        Ok(agent_id) => agent_id,
        Err(response) => return response,
    };
    let store = store(&state);
    match store.discard(&agent_id.to_string(), &admission_id) {
        Ok(true) => Json(serde_json::json!({ "discarded": admission_id })).into_response(),
        Ok(false) => super::ApiErrorResponse::not_found("no such queued turn").into_response(),
        Err(e) => {
            tracing::warn!(agent = %agent_id, error = %e, "failed to discard a queued turn");
            super::ApiErrorResponse::internal("failed to discard the queued turn").into_response()
        }
    }
}

/// POST `/agents/{id}/queue/pause` — hold the lane; nothing is claimed.
#[utoipa::path(
    post,
    path = "/api/agents/{id}/queue/pause",
    tag = "agents",
    summary = "Pause an agent session queue",
    operation_id = "pause_agent_queue",
    params(
        ("id" = String, Path, description = "ID"),
    ),
    request_body = LaneBody,
    responses(
        (status = 200, description = "Pause an agent session queue", body = crate::types::JsonObject),
    )
)]
pub async fn pause(
    State(state): State<Arc<AppState>>,
    api_user: ApiUser,
    Path(id): Path<String>,
    Json(body): Json<LaneBody>,
) -> impl IntoResponse {
    set_paused(state, api_user, id, body, true).await
}

/// POST `/agents/{id}/queue/resume` — release the lane and start draining.
#[utoipa::path(
    post,
    path = "/api/agents/{id}/queue/resume",
    tag = "agents",
    summary = "Resume an agent session queue",
    operation_id = "resume_agent_queue",
    params(
        ("id" = String, Path, description = "ID"),
    ),
    request_body = LaneBody,
    responses(
        (status = 200, description = "Resume an agent session queue", body = crate::types::JsonObject),
    )
)]
pub async fn resume(
    State(state): State<Arc<AppState>>,
    api_user: ApiUser,
    Path(id): Path<String>,
    Json(body): Json<LaneBody>,
) -> impl IntoResponse {
    set_paused(state, api_user, id, body, false).await
}

async fn set_paused(
    state: Arc<AppState>,
    api_user: ApiUser,
    id: String,
    body: LaneBody,
    paused: bool,
) -> impl IntoResponse {
    let agent_id = match owned_agent(&state, &id, &api_user) {
        Ok(agent_id) => agent_id,
        Err(response) => return response,
    };
    let Ok(session_id) = parse_session(body.session_id.as_deref()) else {
        return super::ApiErrorResponse::bad_request("session_id is required").into_response();
    };
    let store = store(&state);
    let (agent, session) = (agent_id.to_string(), session_id.to_string());
    let outcome = if paused {
        store.pause(&agent, &session)
    } else {
        store.resume(&agent, &session)
    };
    match outcome {
        Ok(()) => {
            if !paused {
                // Resuming is also the nudge that restarts the drainer: while
                // the lane was paused every runner exited on its next claim.
                state.kernel.nudge_turn_queue(agent_id, session_id);
            }
            Json(serde_json::json!({ "paused": paused })).into_response()
        }
        Err(e) => {
            tracing::warn!(agent = %agent_id, error = %e, "failed to change the lane pause");
            super::ApiErrorResponse::internal("failed to change the lane pause").into_response()
        }
    }
}
