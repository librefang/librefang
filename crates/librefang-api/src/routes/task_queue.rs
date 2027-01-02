//! Task-queue HTTP handlers.
//!
//! Extracted from `routes::system` (#3749). Public paths are unchanged:
//! `/tasks`, `/tasks/status`, `/tasks/list`, `/tasks/{id}`,
//! `/tasks/{id}/retry`.

use super::AppState;
use crate::middleware::{AuthenticatedApiUser, RequestLanguage};
use crate::types::ApiErrorResponse;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use librefang_kernel::kernel_handle::KernelOpError;
use librefang_types::i18n::ErrorTranslator;
use std::collections::HashMap;
use std::sync::Arc;

/// Map a `KernelOpError` from the TaskQueue role-trait to an HTTP-ready
/// `ApiErrorResponse` (#3541 2/N).
///
/// Delegates to the central `From<KernelOpError>` mapping in
/// `crate::error` so the status-code contract stays in one place:
/// `NotFound → 404, Invalid → 400, Unavailable → 503, Serialize/Other → 500`.
/// The earlier inline body mapped `Unavailable` to 500, which contradicted
/// the documented contract on `KernelOpError::Unavailable` and stripped
/// retryability semantics from clients.
fn map_kernel_op_err(err: KernelOpError) -> ApiErrorResponse {
    ApiErrorResponse::from(err)
}

/// Build routes for the task-queue domain.
pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route(
            "/tasks",
            axum::routing::get(task_queue_list_root).post(task_queue_post_root),
        )
        .route("/tasks/status", axum::routing::get(task_queue_status))
        .route("/tasks/list", axum::routing::get(task_queue_list))
        .route(
            "/tasks/{id}",
            axum::routing::get(task_queue_get)
                .patch(task_queue_patch)
                .delete(task_queue_delete),
        )
        .route("/tasks/{id}/retry", axum::routing::post(task_queue_retry))
        // Command-queue lane occupancy (#3749 11/N: moved from system.rs).
        .route("/queue/status", axum::routing::get(queue_status))
}

/// GET /api/queue/status — Command queue status and occupancy.
#[utoipa::path(get, path = "/api/queue/status", tag = "system", responses((status = 200, description = "Queue status", body = crate::types::JsonObject)))]
pub async fn queue_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let occupancy = state.kernel.command_queue_ref().occupancy();
    let lanes: Vec<serde_json::Value> = occupancy
        .iter()
        .map(|o| {
            serde_json::json!({
                "lane": o.lane.to_string(),
                "active": o.active,
                "capacity": o.capacity,
            })
        })
        .collect();

    let kcfg2 = state.kernel.config_ref();
    let queue_cfg = &kcfg2.queue;
    Json(serde_json::json!({
        "lanes": lanes,
        "config": {
            "max_depth_per_agent": queue_cfg.max_depth_per_agent,
            "max_depth_global": queue_cfg.max_depth_global,
            "task_ttl_secs": queue_cfg.task_ttl_secs,
            "concurrency": {
                "main_lane": queue_cfg.concurrency.main_lane,
                "cron_lane": queue_cfg.concurrency.cron_lane,
                "subagent_lane": queue_cfg.concurrency.subagent_lane,
                "trigger_lane": queue_cfg.concurrency.trigger_lane,
                "default_per_agent": queue_cfg.concurrency.default_per_agent,
            },
        },
    }))
}

/// GET /api/tasks/status — Summary counts of tasks by status.
#[utoipa::path(
    get,
    path = "/api/tasks/status",
    tag = "tasks",
    summary = "Get task queue status",
    responses(
        (status = 200, description = "Get task queue status", body = crate::types::JsonObject),
    )
)]
pub async fn task_queue_status(
    State(state): State<Arc<AppState>>,
    _lang: Option<axum::Extension<RequestLanguage>>,
) -> impl IntoResponse {
    // Counted in SQL rather than by listing every task: `task_list` has no `LIMIT` and only terminal rows are ever pruned, so deriving four integers from it allocated one `serde_json::Value` per row in the table on every poll — and this is the endpoint the dashboard polls (#8219).
    match state.kernel.task_status_counts().await {
        Ok(counts) => {
            let mut pending = 0u64;
            let mut in_progress = 0u64;
            let mut completed = 0u64;
            let mut failed = 0u64;
            let mut cancelled = 0u64;
            let mut total = 0u64;
            for (status, count) in &counts {
                total += count;
                match status.as_str() {
                    "pending" => pending += count,
                    "in_progress" => in_progress += count,
                    "completed" => completed += count,
                    "failed" => failed += count,
                    // Written by `PATCH /api/tasks/{id}` and by TTL expiry of stale pending tasks, so it is a normal terminal status, not drift.
                    "cancelled" => cancelled += count,
                    unknown => {
                        // Still reported, but once per status rather than once per row — the old warning named the offending task id, which a `GROUP BY` cannot carry.
                        // The count is the more useful half: it says how far the drift has spread.
                        tracing::warn!(
                            status = unknown,
                            count,
                            "task queue status summary encountered an unknown status"
                        );
                    }
                }
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "total": total,
                    "pending": pending,
                    "in_progress": in_progress,
                    "completed": completed,
                    "failed": failed,
                    "cancelled": cancelled,
                })),
            )
        }
        Err(e) => map_kernel_op_err(e).into_json_tuple(),
    }
}

/// GET /api/tasks/list — List tasks, optionally filtered by ?status=pending|in_progress|completed|failed and windowed by ?limit= / ?offset=.
///
/// `total` is the number of rows matching the filter, not the length of the page, so a client that passes `?limit=` can tell how many more there are.
#[utoipa::path(
    get,
    path = "/api/tasks/list",
    tag = "tasks",
    summary = "List tasks filtered by status",
    params(
        ("status" = Option<String>, Query, description = "Task status"),
        ("limit" = Option<usize>, Query, description = "Maximum results to return"),
        ("offset" = Option<usize>, Query, description = "Number of results to skip"),
    ),
    responses(
        (status = 200, description = "List tasks filtered by status", body = crate::types::JsonObject),
    )
)]
pub async fn task_queue_list(
    State(state): State<Arc<AppState>>,
    _lang: Option<axum::Extension<RequestLanguage>>,
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let status_filter = params.get("status").map(|s| s.as_str());
    match state
        .kernel
        .task_list_page(
            status_filter,
            None,
            parse_page_param(params.get("limit")),
            parse_page_param(params.get("offset")),
        )
        .await
    {
        Ok((tasks, total)) => (
            StatusCode::OK,
            Json(serde_json::json!({"tasks": tasks, "total": total})),
        ),
        Err(e) => map_kernel_op_err(e).into_json_tuple(),
    }
}

/// DELETE /api/tasks/{id} — Remove a task from the queue.
#[utoipa::path(
    delete,
    path = "/api/tasks/{id}",
    tag = "tasks",
    summary = "Delete a queued task",
    params(
        ("id" = String, Path, description = "ID"),
    ),
    responses(
        (status = 204, description = "Delete a queued task"),
    )
)]
pub async fn task_queue_delete(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
) -> axum::response::Response {
    let err_task_not_found = {
        let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
        t.t("api-error-task-not-found")
    };
    match state.kernel.task_delete(&id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => ApiErrorResponse::not_found(err_task_not_found)
            .into_json_tuple()
            .into_response(),
        Err(e) => map_kernel_op_err(e).into_json_tuple().into_response(),
    }
}

/// POST /api/tasks/{id}/retry — Re-queue a completed or failed task back to pending.
///
/// In-progress tasks cannot be retried to prevent duplicate execution.
#[utoipa::path(
    post,
    path = "/api/tasks/{id}/retry",
    tag = "tasks",
    summary = "Retry a task",
    params(
        ("id" = String, Path, description = "ID"),
    ),
    responses(
        (status = 200, description = "Retry a task", body = crate::types::JsonObject),
    )
)]
pub async fn task_queue_retry(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
) -> impl IntoResponse {
    let (err_task_not_found, err_task_not_retryable) = {
        let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
        (
            t.t("api-error-task-not-found"),
            t.t("api-error-task-not-retryable"),
        )
    };
    match state.kernel.task_retry(&id).await {
        Ok(true) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "retried", "id": id})),
        ),
        Ok(false) => match state.kernel.task_get(&id).await {
            Ok(Some(_)) => guarded_update_not_applied_response(
                true,
                err_task_not_found,
                err_task_not_retryable,
            ),
            Ok(None) => guarded_update_not_applied_response(
                false,
                err_task_not_found,
                err_task_not_retryable,
            ),
            Err(e) => map_kernel_op_err(e).into_json_tuple(),
        },
        Err(e) => map_kernel_op_err(e).into_json_tuple(),
    }
}

/// Map a guarded UPDATE that matched zero rows: 409 when the task exists but its current state forbids the change, 404 when it is gone.
///
/// The substrate returns `false` for both cases, so callers re-read with `task_get` to tell them apart.
fn guarded_update_not_applied_response(
    task_exists: bool,
    not_found: String,
    not_allowed: String,
) -> (StatusCode, Json<serde_json::Value>) {
    if task_exists {
        ApiErrorResponse::conflict(not_allowed).into_json_tuple()
    } else {
        ApiErrorResponse::not_found(not_found).into_json_tuple()
    }
}

fn resolve_task_creator(
    api_user: Option<&AuthenticatedApiUser>,
    supplied: Option<&str>,
) -> Option<String> {
    api_user
        .map(|user| user.user_id.to_string())
        .or_else(|| supplied.map(str::to_string))
}

/// GET /api/tasks — List tasks with optional ?status=, ?assigned_to=, ?limit=, ?offset= filters.
///
/// This is the primary RESTful list endpoint. The legacy /api/tasks/list endpoint
/// remains for backwards compatibility.
///
/// Every filter and the window go into the SQL statement. They used to be applied to the fully materialised list — `?assigned_to=` by `retain`, `?limit=` by `truncate` — so asking for ten tasks assigned to one agent still built one `serde_json::Value` for every row in the table first, and `task_queue` only ever loses terminal rows (#8219).
/// `total` keeps its meaning: rows matching the filters before the window, not the page length.
#[utoipa::path(
    get,
    path = "/api/tasks",
    tag = "tasks",
    summary = "List tasks filtered by status or assignee",
    params(
        ("status" = Option<String>, Query, description = "Task status"),
        ("assigned_to" = Option<String>, Query, description = "Assigned agent"),
        ("limit" = Option<usize>, Query, description = "Maximum results to return"),
        ("offset" = Option<usize>, Query, description = "Number of results to skip"),
    ),
    responses(
        (status = 200, description = "List tasks filtered by status or assignee", body = crate::types::JsonObject),
    )
)]
pub async fn task_queue_list_root(
    State(state): State<Arc<AppState>>,
    _lang: Option<axum::Extension<RequestLanguage>>,
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let status_filter = params.get("status").map(|s| s.as_str());
    let assignee_filter = params.get("assigned_to").map(|s| s.as_str());
    match state
        .kernel
        .task_list_page(
            status_filter,
            assignee_filter,
            parse_page_param(params.get("limit")),
            parse_page_param(params.get("offset")),
        )
        .await
    {
        Ok((tasks, total)) => (
            StatusCode::OK,
            Json(serde_json::json!({"tasks": tasks, "total": total})),
        ),
        Err(e) => map_kernel_op_err(e).into_json_tuple(),
    }
}

/// Parse a `?limit=` / `?offset=` value, ignoring one that is not a non-negative integer.
///
/// An unparseable value means "no window" rather than an error, which is what the previous `truncate_task_page` did with `parse::<usize>().ok()`.
/// The endpoint has always treated a malformed page param as absent, and a 400 here would break clients that rely on that.
fn parse_page_param(value: Option<&String>) -> Option<u32> {
    value.and_then(|value| value.parse::<u32>().ok())
}

/// POST /api/tasks — Enqueue a task on behalf of an external caller.
///
/// Body: `{"title": "...", "description": "...", "assigned_to": "<agent-id|name>"?, "created_by": "<agent-id>"?, "priority": <int>?, "timeout_secs": <uint>?}`
///
/// Wraps `KernelHandle::task_post` so HTTP clients (skill subprocesses,
/// cron scripts, external integrations) can enqueue tasks without a
/// runtime/agent context. The agent-side `task_post` tool keeps the
/// caller's agent id automatically.
/// Authenticated HTTP requests use the caller's stable user id for
/// provenance and ignore a body-supplied `created_by` value.
///
/// `priority` orders the claim queue (higher first, ties by age) and
/// `timeout_secs` overrides `[task_board] claim_ttl_secs` for this task —
/// both are enforced by the kernel, not merely recorded.
///
/// An `assigned_to` that names no known agent is rejected with 400 rather
/// than stored: `task_claim` refuses an unknown agent, so such a row would
/// sit `pending` forever with nothing to say why.
#[utoipa::path(
    post,
    path = "/api/tasks",
    tag = "tasks",
    request_body = crate::types::JsonObject,
    responses(
        (status = 201, description = "Task enqueued", body = crate::types::JsonObject),
        (status = 400, description = "Invalid title, description, priority, timeout_secs, or unknown assignee", body = crate::types::JsonObject),
    )
)]
pub async fn task_queue_post_root(
    State(state): State<Arc<AppState>>,
    _lang: Option<axum::Extension<RequestLanguage>>,
    api_user: Option<axum::Extension<AuthenticatedApiUser>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let title = match body["title"].as_str() {
        Some(s) if !s.is_empty() => s,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "Missing or empty 'title' field"})),
            );
        }
    };
    let description = match body["description"].as_str() {
        Some(s) => s,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "Missing 'description' field"})),
            );
        }
    };
    // Absent is the neutral default; present-but-wrong-type is a client bug
    // and is rejected rather than silently coerced to the default — a caller
    // that sent `"priority": "high"` should learn that, not get a 201 for a
    // task the queue will order as if it had said nothing.
    let priority = match &body["priority"] {
        serde_json::Value::Null => 0i64,
        v => match v.as_i64() {
            Some(p) => p,
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": "Field 'priority' must be an integer (higher is claimed first)"
                    })),
                );
            }
        },
    };
    let timeout_secs = match &body["timeout_secs"] {
        serde_json::Value::Null => None,
        v => match v.as_u64().filter(|s| *s <= u32::MAX as u64) {
            Some(s) => Some(s as u32),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": "Field 'timeout_secs' must be a non-negative integer of seconds (0 = never reclaim)"
                    })),
                );
            }
        },
    };
    let assigned_to = body["assigned_to"].as_str();
    let created_by = resolve_task_creator(
        api_user.as_ref().map(|user| &user.0),
        body["created_by"].as_str(),
    );
    let opts = librefang_kernel_handle::TaskPostOptions {
        priority,
        timeout_secs,
    };
    match state
        .kernel
        .task_post(
            title,
            description,
            assigned_to,
            created_by.as_deref(),
            &opts,
        )
        .await
    {
        Ok(task_id) => (
            StatusCode::CREATED,
            Json(serde_json::json!({"id": task_id, "status": "pending"})),
        ),
        // The kernel reports an unresolvable assignee as `AgentNotFound`,
        // which maps to 404 by the shared contract. On this route the missing
        // thing is a *field of the request body*, not the addressed resource
        // (`/api/tasks` exists), so it is reported as 400 — the same shape as
        // the other body-validation failures above.
        Err(KernelOpError::AgentNotFound(name)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("Field 'assigned_to' names no known agent: '{name}'")
            })),
        ),
        Err(e) => map_kernel_op_err(e).into_json_tuple(),
    }
}

/// GET /api/tasks/{id} — Get a single task by ID including its result.
#[utoipa::path(
    get,
    path = "/api/tasks/{id}",
    tag = "tasks",
    summary = "Get a queued task",
    params(
        ("id" = String, Path, description = "ID"),
    ),
    responses(
        (status = 200, description = "Get a queued task", body = crate::types::JsonObject),
    )
)]
pub async fn task_queue_get(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
) -> impl IntoResponse {
    let err_not_found = {
        let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
        t.t("api-error-task-not-found")
    };
    match state.kernel.task_get(&id).await {
        Ok(Some(task)) => (StatusCode::OK, Json(task)),
        Ok(None) => ApiErrorResponse::not_found(err_not_found).into_json_tuple(),
        Err(e) => map_kernel_op_err(e).into_json_tuple(),
    }
}

/// PATCH /api/tasks/{id} — Update task status.
///
/// Body: `{"status": "pending"}` or `{"status": "cancelled"}`
/// - `pending`: resets a failed task so it can be re-claimed; active tasks
///   must not be re-queued because that can cause duplicate execution
/// - `cancelled`: cancels a pending/in_progress task
///
/// A transition the task's current state does not allow (for example `pending` on a completed task, or `cancelled` on an already-cancelled one) answers 409 Conflict; 404 is reserved for an id that does not exist.
#[utoipa::path(
    patch,
    path = "/api/tasks/{id}",
    tag = "tasks",
    summary = "Update task status",
    params(
        ("id" = String, Path, description = "ID"),
    ),
    request_body = crate::types::JsonObject,
    responses(
        (status = 200, description = "Update task status", body = crate::types::JsonObject),
        (status = 400, description = "Invalid request"),
    )
)]
pub async fn task_queue_patch(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let (err_not_found, err_transition) = {
        let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
        (
            t.t("api-error-task-not-found"),
            t.t("api-error-task-transition-not-allowed"),
        )
    };
    let new_status = match body["status"].as_str() {
        Some(s @ ("pending" | "cancelled")) => s.to_string(),
        Some(other) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!("Invalid status '{other}': only 'pending' and 'cancelled' are allowed")
                })),
            );
        }
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "Missing 'status' field"})),
            );
        }
    };
    match state.kernel.task_update_status(&id, &new_status).await {
        Ok(true) => (
            StatusCode::OK,
            Json(serde_json::json!({"id": id, "status": new_status})),
        ),
        Ok(false) => match state.kernel.task_get(&id).await {
            Ok(Some(_)) => guarded_update_not_applied_response(true, err_not_found, err_transition),
            Ok(None) => guarded_update_not_applied_response(false, err_not_found, err_transition),
            Err(e) => map_kernel_op_err(e).into_json_tuple(),
        },
        Err(e) => map_kernel_op_err(e).into_json_tuple(),
    }
}

#[cfg(test)]
mod tests {
    use super::{guarded_update_not_applied_response, parse_page_param, resolve_task_creator};
    use crate::middleware::{AuthenticatedApiUser, UserRole};
    use axum::http::StatusCode;
    use librefang_types::agent::UserId;

    /// A malformed `?limit=` / `?offset=` has always meant "no window", because the previous `truncate_task_page` parsed with `.ok()` and ignored a failure.
    /// Pushing the window into SQL must not turn that into a 400 for a client that has been sending `?limit=all` for years.
    #[test]
    fn a_page_param_that_is_not_a_number_is_ignored_rather_than_rejected() {
        assert_eq!(parse_page_param(Some(&"10".to_string())), Some(10));
        assert_eq!(parse_page_param(Some(&"0".to_string())), Some(0));
        assert_eq!(parse_page_param(Some(&"all".to_string())), None);
        assert_eq!(parse_page_param(Some(&"-1".to_string())), None);
        assert_eq!(parse_page_param(None), None);
    }

    #[test]
    fn retry_false_distinguishes_missing_from_active_task() {
        let (status, _) = guarded_update_not_applied_response(
            false,
            "missing".to_string(),
            "not retryable".to_string(),
        );
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, _) = guarded_update_not_applied_response(
            true,
            "missing".to_string(),
            "not retryable".to_string(),
        );
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[test]
    fn authenticated_creator_overrides_spoofed_body_value() {
        let user = AuthenticatedApiUser {
            name: "alice".to_string(),
            role: UserRole::Admin,
            user_id: UserId::from_name("alice"),
        };
        assert_eq!(
            resolve_task_creator(Some(&user), Some("spoofed-agent")),
            Some(user.user_id.to_string())
        );
        assert_eq!(
            resolve_task_creator(None, Some("legacy-agent")),
            Some("legacy-agent".to_string())
        );
    }
}
