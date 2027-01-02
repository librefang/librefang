//! Proactive memory (mem0-style) API routes.

use std::sync::Arc;

use super::AppState;

/// Build routes for the memory/KV domain.
pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        // Global proactive memory endpoints
        .route(
            "/memory",
            axum::routing::get(memory_list).post(memory_add),
        )
        .route("/memory/search", axum::routing::get(memory_search))
        .route("/memory/stats", axum::routing::get(memory_stats))
        .route(
            "/memory/config",
            axum::routing::get(memory_config_get).patch(memory_config_patch),
        )
        .route("/memory/cleanup", axum::routing::post(memory_cleanup))
        .route("/memory/decay", axum::routing::post(memory_decay))
        .route(
            "/memory/bulk-delete",
            axum::routing::post(memory_bulk_delete),
        )
        .route(
            "/memory/items/{memory_id}",
            axum::routing::put(memory_update).delete(memory_delete),
        )
        .route(
            "/memory/items/{memory_id}/history",
            axum::routing::get(memory_history),
        )
        .route(
            "/memory/user/{user_id}",
            axum::routing::get(memory_get_user),
        )
        // Per-agent proactive memory endpoints
        .route(
            "/memory/agents/{id}",
            axum::routing::get(memory_list_agent).delete(memory_reset_agent),
        )
        .route(
            "/memory/agents/{id}/search",
            axum::routing::get(memory_search_agent),
        )
        .route(
            "/memory/agents/{id}/stats",
            axum::routing::get(memory_stats_agent),
        )
        .route(
            "/memory/agents/{id}/level/{level}",
            axum::routing::delete(memory_clear_level),
        )
        .route(
            "/memory/agents/{id}/duplicates",
            axum::routing::get(memory_duplicates),
        )
        .route(
            "/memory/agents/{id}/consolidate",
            axum::routing::post(memory_consolidate),
        )
        .route(
            "/memory/agents/{id}/count",
            axum::routing::get(memory_count_agent),
        )
        .route(
            "/memory/agents/{id}/relations",
            axum::routing::get(memory_query_relations).post(memory_store_relations),
        )
        .route(
            "/memory/agents/{id}/export",
            axum::routing::get(memory_export_agent),
        )
        .route(
            "/memory/agents/{id}/import",
            axum::routing::post(memory_import_agent),
        )
        // Agent KV store (#3749 11/N: moved from system.rs).
        .route("/memory/agents/{id}/kv", axum::routing::get(get_agent_kv))
        .route(
            "/memory/agents/{id}/kv/{key}",
            axum::routing::get(get_agent_kv_key)
                .put(set_agent_kv_key)
                .delete(delete_agent_kv_key),
        )
        .route(
            "/agents/{id}/memory/export",
            axum::routing::get(export_agent_memory),
        )
        .route(
            "/agents/{id}/memory/import",
            axum::routing::post(import_agent_memory),
        )
}
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use librefang_types::agent::AgentId;
use librefang_types::i18n::ErrorTranslator;
use librefang_types::memory::ProactiveMemory;

use crate::extractors::AgentIdPath;
use crate::middleware::RequestLanguage;
use crate::types::ApiErrorResponse;
// ---------------------------------------------------------------------------
// Query / path helpers
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
pub struct MemorySearchQuery {
    pub q: String,
    pub level: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    10
}

fn parse_memory_level_filter(
    level: Option<&str>,
) -> Result<Option<librefang_types::memory::MemoryLevel>, String> {
    match level {
        None => Ok(None),
        Some("user") => Ok(Some(librefang_types::memory::MemoryLevel::User)),
        Some("session") => Ok(Some(librefang_types::memory::MemoryLevel::Session)),
        Some("agent") => Ok(Some(librefang_types::memory::MemoryLevel::Agent)),
        Some(_) => Err("Invalid memory level; expected user, session, or agent".to_string()),
    }
}

#[derive(serde::Deserialize)]
pub struct MemoryListQuery {
    pub category: Option<String>,
    pub level: Option<String>,
    #[serde(default)]
    pub offset: usize,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryAddBody {
    pub messages: Vec<serde_json::Value>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryUpdateBody {
    pub content: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn get_pm_store(
    state: &AppState,
) -> Result<Arc<librefang_memory::ProactiveMemoryStore>, (StatusCode, Json<serde_json::Value>)> {
    state
        .kernel
        .proactive_memory_store()
        .cloned()
        .ok_or_else(|| {
            ApiErrorResponse::internal("Proactive memory is not enabled").into_json_tuple()
        })
}

fn default_user_id() -> String {
    "00000000-0000-0000-0000-000000000000".to_string()
}

/// Map a [`librefang_types::error::LibreFangError`] to the appropriate HTTP status code.
///
/// Previously every failure was mapped to 500 (#3661). This function now returns
/// semantically correct codes for `InvalidInput` (400), `AgentNotFound` /
/// `SessionNotFound` (404), `CapabilityDenied` / `AuthDenied` (403), and
/// `QuotaExceeded` (429) so the dashboard can distinguish client errors
/// from server errors and surface actionable messages.
///
/// Type-based matching (rather than `Display` prefix matching) ensures the
/// classification doesn't silently break if a `#[error(...)]` template ever
/// changes — the compiler will flag a missing arm.
fn internal_error<E>(e: E) -> (StatusCode, Json<serde_json::Value>)
where
    E: Into<MemoryRouteError>,
{
    e.into().into_response_tuple()
}

/// Internal classification helper. Owns its message so 4xx bodies can echo
/// caller-supplied input back without ambiguity. 5xx bodies return a
/// generic "Internal server error" to avoid leaking deployment detail
/// (DB paths, internal trace IDs, low-level error chains).
enum MemoryRouteError {
    InvalidInput(String),
    NotFound(String),
    Forbidden(String),
    QuotaExceeded(String),
    Internal(String),
}

impl MemoryRouteError {
    fn into_response_tuple(self) -> (StatusCode, Json<serde_json::Value>) {
        let (status, body_msg) = match self {
            MemoryRouteError::InvalidInput(m) => (StatusCode::BAD_REQUEST, m),
            MemoryRouteError::NotFound(m) => (StatusCode::NOT_FOUND, m),
            MemoryRouteError::Forbidden(m) => (StatusCode::FORBIDDEN, m),
            MemoryRouteError::QuotaExceeded(m) => (StatusCode::TOO_MANY_REQUESTS, m),
            MemoryRouteError::Internal(m) => {
                tracing::error!("Memory operation failed: {m}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error".to_string(),
                )
            }
        };
        (status, Json(serde_json::json!({ "error": body_msg })))
    }
}

// Type-based mapping: stable against Display-template changes.
impl From<librefang_types::error::LibreFangError> for MemoryRouteError {
    fn from(e: librefang_types::error::LibreFangError) -> Self {
        use librefang_types::error::LibreFangError as E;
        match e {
            E::InvalidInput(m) => MemoryRouteError::InvalidInput(format!("Invalid input: {m}")),
            E::AgentNotFound(m) => MemoryRouteError::NotFound(format!("Agent not found: {m}")),
            E::SessionNotFound(m) => MemoryRouteError::NotFound(format!("Session not found: {m}")),
            E::CapabilityDenied(m) => {
                MemoryRouteError::Forbidden(format!("Capability denied: {m}"))
            }
            E::AuthDenied(m) => MemoryRouteError::Forbidden(format!("Auth denied: {m}")),
            E::QuotaExceeded(m) => {
                MemoryRouteError::QuotaExceeded(format!("Resource quota exceeded: {m}"))
            }
            // All other variants are server-side or systemic; collapse to 500.
            other => MemoryRouteError::Internal(other.to_string()),
        }
    }
}

// Fallback for `anyhow::Error`-style call sites: keep prefix-based hint
// for messages already shaped like a `LibreFangError`, otherwise treat
// as an internal failure.
impl From<anyhow::Error> for MemoryRouteError {
    fn from(e: anyhow::Error) -> Self {
        classify_by_message(e.to_string())
    }
}

impl From<String> for MemoryRouteError {
    fn from(s: String) -> Self {
        classify_by_message(s)
    }
}

impl From<&str> for MemoryRouteError {
    fn from(s: &str) -> Self {
        classify_by_message(s.to_string())
    }
}

fn classify_by_message(msg: String) -> MemoryRouteError {
    if msg.starts_with("Invalid input:") {
        MemoryRouteError::InvalidInput(msg)
    } else if msg.starts_with("Agent not found:") || msg.starts_with("Session not found:") {
        MemoryRouteError::NotFound(msg)
    } else if msg.starts_with("Capability denied:") || msg.starts_with("Auth denied:") {
        MemoryRouteError::Forbidden(msg)
    } else if msg.starts_with("Resource quota exceeded:") {
        MemoryRouteError::QuotaExceeded(msg)
    } else {
        MemoryRouteError::Internal(msg)
    }
}

// Test helper: keep the legacy string-based entry-point for the
// `map_memory_error_*` regression tests.
#[cfg(test)]
fn map_memory_error(msg: String) -> (StatusCode, Json<serde_json::Value>) {
    classify_by_message(msg).into_response_tuple()
}

/// Build a [`MemoryNamespaceGuard`] for the current request from the
/// authenticated user's RBAC profile (RBAC M3, #3054 Phase 2).
///
/// Resolution order:
/// 1. `axum::Extension<AuthenticatedApiUser>` set by the auth middleware
///    when a per-user API key matched — look up that user by name in the
///    kernel's `AuthManager` and use their resolved `UserMemoryAccess`.
/// 2. No authenticated user (loopback dev / single-user mode, or any
///    request the auth middleware allowed through without binding a
///    user) → fall back to a **fail-closed Viewer-equivalent** guard:
///    read access is limited to the `proactive` namespace, all writes,
///    deletes, exports, and PII access are denied.
///
/// SECURITY (PR #3205 follow-up — Issue #6 fail-open fix): the previous
/// fallback granted **owner-equivalent** access (`readable=["*"]`,
/// `writable=["*"]`, `pii_access=true`, `export_allowed=true`,
/// `delete_allowed=true`) to anonymous loopback callers. That meant any
/// process with `127.0.0.1` access (or any deployment with
/// `LIBREFANG_ALLOW_NO_AUTH=1`) could exfiltrate every memory fragment
/// — including PII — and bulk-delete/export memories without
/// attribution. Other admin-gated RBAC endpoints (`/api/audit/query`,
/// `/api/budget/users/*`, `/api/authz/effective/*`) already reject
/// anonymous callers outright with `PermissionDenied` audit rows.
///
/// We pick the slightly looser "Viewer-equivalent" fallback (rather
/// than a hard 403) so the loopback dashboard SPA — which today hits
/// these endpoints with no Bearer token — keeps working for the
/// non-sensitive read path. Dangerous capabilities (PII, export, write,
/// delete, `kv:*`/`shared:*` namespaces) all fail closed: the guarded
/// store calls return `AuthDenied` → 403 to the client. To regain the
/// previous broad access, configure at least one user with an API key +
/// an `Owner`/`Admin` role and use that token; the auth middleware will
/// attach `AuthenticatedApiUser` and the matching ACL applies.
fn guard_for_request(
    state: &AppState,
    extensions: &axum::http::Extensions,
) -> librefang_memory::namespace_acl::MemoryNamespaceGuard {
    guard_for_user(
        state,
        extensions.get::<crate::middleware::AuthenticatedApiUser>(),
    )
}

/// Same fail-closed logic as [`guard_for_request`] but takes the user
/// directly. Used by handlers that extract `Option<Extension<...>>` instead
/// of pulling the whole [`axum::extract::Request`].
///
/// Resolution order for an attributed user:
///   1. Explicit `memory_access` block on the registered user (kernel ACL).
///   2. Role-default ACL when the user is attributed but not registered —
///      this is the path the middleware-synthesised "root" user takes
///      (Owner role, never registered in `AuthManager`).
///   3. Fail-closed anonymous fallback (only when no `AuthenticatedApiUser`
///      was attached at all — e.g. loopback no-token dashboard SPA).
fn guard_for_user(
    state: &AppState,
    api_user: Option<&crate::middleware::AuthenticatedApiUser>,
) -> librefang_memory::namespace_acl::MemoryNamespaceGuard {
    use librefang_memory::namespace_acl::MemoryNamespaceGuard;

    if let Some(api_user) = api_user {
        let user_id = librefang_types::agent::UserId::from_name(&api_user.name);
        if let Some(acl) = state.kernel.auth_manager().memory_acl_for(user_id) {
            return MemoryNamespaceGuard::new(acl);
        }
        return MemoryNamespaceGuard::new(role_default_memory_acl(api_user.role));
    }
    MemoryNamespaceGuard::new(anonymous_fallback_acl())
}

/// Role-default memory ACL — mirrors `default_memory_acl` in
/// `librefang_kernel::auth` (kept private there). Inlined here so the
/// API-layer fail-closed contract is self-contained and visible at the
/// only call site, exactly like [`anonymous_fallback_acl`].
fn role_default_memory_acl(
    role: crate::middleware::UserRole,
) -> librefang_types::user_policy::UserMemoryAccess {
    use crate::middleware::UserRole;
    match role {
        UserRole::Owner | UserRole::Admin => librefang_types::user_policy::UserMemoryAccess {
            readable_namespaces: vec!["*".into()],
            writable_namespaces: vec!["*".into()],
            pii_access: true,
            export_allowed: true,
            delete_allowed: true,
        },
        UserRole::User => librefang_types::user_policy::UserMemoryAccess {
            readable_namespaces: vec!["proactive".into(), "kv:*".into(), "wiki".into()],
            writable_namespaces: vec!["kv:*".into(), "wiki".into()],
            pii_access: false,
            export_allowed: false,
            delete_allowed: false,
        },
        UserRole::Viewer => anonymous_fallback_acl(),
    }
}

/// Least-privilege ACL handed out when the request has no authenticated
/// `AuthenticatedApiUser` (anonymous loopback / `LIBREFANG_ALLOW_NO_AUTH=1`).
///
/// Mirrors `librefang_kernel::auth::default_memory_acl(UserRole::Viewer)`
/// — read-only access to the `proactive` namespace, no PII, no writes,
/// no exports, no deletes. We deliberately do NOT call into the kernel
/// helper directly; inlining here keeps the API-layer fail-closed
/// contract self-contained and visible at the only call site. See the
/// SECURITY note on [`guard_for_request`].
fn anonymous_fallback_acl() -> librefang_types::user_policy::UserMemoryAccess {
    librefang_types::user_policy::UserMemoryAccess {
        readable_namespaces: vec!["proactive".into()],
        writable_namespaces: vec![],
        pii_access: false,
        export_allowed: false,
        delete_allowed: false,
    }
}

/// Convert an `AuthDenied` error to a 403 JSON response **and** record a
/// `PermissionDenied` audit row.
///
/// The reviewer of PR #3205 flagged that memory ACL denials at the API
/// layer were silently dropped from the audit chain, while the parallel
/// `routes/audit.rs`, `routes/budget.rs`, `routes/authz.rs`, and the
/// global auth middleware all emit a `PermissionDenied` row. This helper
/// closes that gap so a privilege probe against `/api/memory*` shows up
/// in `/api/audit` and the `audit.log` chain.
///
/// Anonymous (loopback / no-auth mode) callers are recorded with
/// `user_id = None` and the reason string in the detail field — same
/// shape as `routes/audit.rs::require_admin`.
fn auth_denied(
    state: &AppState,
    extensions: &axum::http::Extensions,
    reason: impl std::fmt::Display,
) -> (StatusCode, Json<serde_json::Value>) {
    auth_denied_for(
        state,
        extensions.get::<crate::middleware::AuthenticatedApiUser>(),
        reason,
    )
}

/// User-direct variant of [`auth_denied`] for handlers that extract
/// `Option<Extension<AuthenticatedApiUser>>` rather than the whole request.
fn auth_denied_for(
    state: &AppState,
    api_user: Option<&crate::middleware::AuthenticatedApiUser>,
    reason: impl std::fmt::Display,
) -> (StatusCode, Json<serde_json::Value>) {
    let reason_str = reason.to_string();
    let (user_id, detail) = match api_user {
        Some(u) => (
            Some(u.user_id),
            format!(
                "memory denied for {} (role={}): {reason_str}",
                u.name, u.role
            ),
        ),
        None => (
            None,
            format!("memory denied for anonymous caller: {reason_str}"),
        ),
    };
    state.kernel.audit().record_with_context(
        "system",
        librefang_kernel::audit::AuditAction::PermissionDenied,
        detail,
        "denied",
        user_id,
        Some("api".to_string()),
    );
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({"error": reason_str})),
    )
}

// ---------------------------------------------------------------------------
// GET /api/memory/search?q=...&limit=10
// ---------------------------------------------------------------------------

/// Search proactive memories by semantic similarity.
#[utoipa::path(
    get,
    path = "/api/memory/search",
    tag = "proactive-memory",
    params(
        ("q" = String, Query, description = "Search query"),
        ("level" = Option<String>, Query, description = "Optional memory level filter"),
        ("limit" = usize, Query, description = "Max results (default 10)"),
    ),
    responses(
        (status = 200, description = "Search results", body = crate::types::JsonObject),
        (status = 400, description = "Invalid memory level filter")
    )
)]
pub async fn memory_search(
    State(state): State<Arc<AppState>>,
    Query(params): Query<MemorySearchQuery>,
    request: axum::extract::Request,
) -> impl IntoResponse {
    let level = match parse_memory_level_filter(params.level.as_deref()) {
        Ok(level) => level,
        Err(message) => return ApiErrorResponse::bad_request(message).into_json_tuple(),
    };

    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let guard = guard_for_request(&state, request.extensions());
    let limit = params.limit.min(100);
    // Search across ALL agents so the dashboard shows all memories
    match store
        .search_dashboard_with_guard(&params.q, None, level, limit, &guard)
        .await
    {
        Ok(items) => (
            StatusCode::OK,
            Json(serde_json::json!({ "memories": items })),
        ),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied(&state, request.extensions(), reason)
        }
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// GET /api/memory?category=...
// ---------------------------------------------------------------------------

/// List all proactive memories, optionally filtered by category, with pagination.
///
/// When proactive memory is disabled in config, returns an empty list with
/// `proactive_enabled: false` (HTTP 200) so the dashboard can render an
/// explanatory note instead of treating a config state as a server error.
#[utoipa::path(
    get,
    path = "/api/memory",
    tag = "proactive-memory",
    params(
        ("category" = Option<String>, Query, description = "Optional category filter"),
        ("level" = Option<String>, Query, description = "Optional memory level filter"),
        ("offset" = Option<usize>, Query, description = "Pagination offset (default 0)"),
        ("limit" = Option<usize>, Query, description = "Page size (default 10, max 100)"),
    ),
    responses(
        (status = 200, description = "Paginated memory list", body = crate::types::JsonObject),
        (status = 400, description = "Invalid memory level filter")
    )
)]
pub async fn memory_list(
    State(state): State<Arc<AppState>>,
    Query(params): Query<MemoryListQuery>,
    request: axum::extract::Request,
) -> impl IntoResponse {
    let level = match parse_memory_level_filter(params.level.as_deref()) {
        Ok(level) => level,
        Err(message) => return ApiErrorResponse::bad_request(message).into_json_tuple(),
    };

    // Graceful degradation: proactive memory disabled → empty list, not 500.
    let Some(store) = state.kernel.proactive_memory_store().cloned() else {
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "memories": [],
                "total": 0,
                "offset": params.offset,
                "limit": params.limit.min(100),
                "proactive_enabled": false,
            })),
        );
    };

    let guard = guard_for_request(&state, request.extensions());
    let limit = params.limit.min(100);
    let offset = params.offset;

    // List across ALL agents so the dashboard shows all memories. Filtering,
    // counting, and pagination happen in one SQL snapshot; do not route this
    // through the recall API, whose candidate cap would hide older rows.
    match store
        .list_page_with_guard(
            None,
            params.category.as_deref(),
            level,
            offset,
            limit,
            &guard,
        )
        .await
    {
        Ok((page, total)) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "memories": page,
                "total": total,
                "offset": offset,
                "limit": limit,
                "proactive_enabled": true,
            })),
        ),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied(&state, request.extensions(), reason)
        }
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// GET /api/memory/:user_id
// ---------------------------------------------------------------------------

/// Get all memories for a specific user.
#[utoipa::path(
    get,
    path = "/api/memory/user/{user_id}",
    tag = "proactive-memory",
    params(("user_id" = String, Path, description = "User ID")),
    responses((status = 200, description = "User memories", body = crate::types::JsonObject))
)]
pub async fn memory_get_user(
    State(state): State<Arc<AppState>>,
    Path(user_id): Path<String>,
    request: axum::extract::Request,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let guard = guard_for_request(&state, request.extensions());
    match store.get_with_guard(&user_id, &guard).await {
        Ok(items) => (
            StatusCode::OK,
            Json(serde_json::json!({ "memories": items })),
        ),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied(&state, request.extensions(), reason)
        }
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// POST /api/memory
// ---------------------------------------------------------------------------

/// Add memories from messages (uses extraction pipeline).
#[utoipa::path(
    post,
    path = "/api/memory",
    tag = "proactive-memory",
    request_body = crate::types::JsonObject,
    responses((status = 201, description = "Memories added", body = crate::types::JsonObject))
)]
pub async fn memory_add(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Json(body): Json<MemoryAddBody>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);

    // In the proactive memory system, user_id maps to agent_id internally.
    // If agent_id is provided, prefer it; otherwise use user_id.
    let effective_id = body
        .agent_id
        .or(body.user_id)
        .unwrap_or_else(default_user_id);

    match store
        .add_with_guard(&body.messages, &effective_id, &guard)
        .await
    {
        Ok(items) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "added": items.len(), "memories": items })),
        ),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied_for(&state, user_ref, reason)
        }
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// PUT /api/memory/:memory_id
// ---------------------------------------------------------------------------

/// Update a memory's content by ID.
#[utoipa::path(
    put,
    path = "/api/memory/items/{memory_id}",
    tag = "proactive-memory",
    params(("memory_id" = String, Path, description = "Memory ID")),
    request_body = crate::types::JsonObject,
    responses((status = 200, description = "Memory updated", body = crate::types::JsonObject))
)]
pub async fn memory_update(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(memory_id): Path<String>,
    Json(body): Json<MemoryUpdateBody>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);
    // PUT mutates content in place → write capability on `proactive`.
    if let librefang_memory::namespace_acl::NamespaceGate::Deny(reason) =
        guard.check_write("proactive")
    {
        return auth_denied_for(&state, user_ref, reason);
    }

    if body.content.trim().is_empty() {
        return ApiErrorResponse::bad_request("Content must not be empty").into_json_tuple();
    }

    // Look up the real agent_id that owns this memory so KV cleanup works correctly
    let real_agent_id = match store.find_agent_id_for_memory(&memory_id) {
        Ok(Some(aid)) => aid.0.to_string(),
        Ok(None) => {
            return ApiErrorResponse::not_found("Memory not found").into_json_tuple();
        }
        Err(e) => {
            return internal_error(e);
        }
    };

    match store
        .update(&memory_id, &real_agent_id, &body.content)
        .await
    {
        Ok(true) => (
            StatusCode::OK,
            Json(serde_json::json!({"updated": true, "memory_id": memory_id})),
        ),
        Ok(false) => ApiErrorResponse::not_found("Memory not found").into_json_tuple(),
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// DELETE /api/memory/:memory_id
// ---------------------------------------------------------------------------

/// Delete a specific memory by ID.
#[utoipa::path(
    delete,
    path = "/api/memory/items/{memory_id}",
    tag = "proactive-memory",
    params(("memory_id" = String, Path, description = "Memory ID")),
    responses((status = 200, description = "Memory deleted", body = crate::types::JsonObject))
)]
pub async fn memory_delete(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(memory_id): Path<String>,
) -> axum::response::Response {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);

    // Look up the real agent_id that owns this memory so KV cleanup works correctly
    let real_agent_id = match store.find_agent_id_for_memory(&memory_id) {
        Ok(Some(aid)) => aid.0.to_string(),
        Ok(None) => {
            return ApiErrorResponse::not_found("Memory not found")
                .into_json_tuple()
                .into_response();
        }
        Err(e) => {
            return internal_error(e).into_response();
        }
    };

    match store
        .delete_with_guard(&memory_id, &real_agent_id, &guard)
        .await
    {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => ApiErrorResponse::not_found("Memory not found")
            .into_json_tuple()
            .into_response(),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied_for(&state, user_ref, reason).into_response()
        }
        Err(e) => internal_error(e).into_response(),
    }
}

// ---------------------------------------------------------------------------
// POST /api/memory/bulk-delete — Delete multiple memories at once
// ---------------------------------------------------------------------------

/// Bulk-delete multiple memories by ID.
#[utoipa::path(
    post,
    path = "/api/memory/bulk-delete",
    tag = "proactive-memory",
    request_body = crate::types::JsonObject,
    responses((status = 200, description = "Bulk delete results", body = crate::types::JsonObject))
)]
pub async fn memory_bulk_delete(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);

    let ids: Vec<String> = match body.get("ids").and_then(|v| v.as_array()) {
        Some(arr) => arr
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        None => {
            return ApiErrorResponse::bad_request("missing 'ids' array").into_json_tuple();
        }
    };

    let mut deleted = 0usize;
    let mut failed = 0usize;
    let mut denied = false;
    let mut denial_reason: Option<String> = None;
    for id in &ids {
        let agent_id = match store.find_agent_id_for_memory(id) {
            Ok(Some(aid)) => aid.0.to_string(),
            _ => {
                failed += 1;
                continue;
            }
        };
        match store.delete_with_guard(id, &agent_id, &guard).await {
            Ok(true) => deleted += 1,
            Ok(false) => failed += 1,
            Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
                denied = true;
                denial_reason = Some(reason);
                break;
            }
            Err(_) => failed += 1,
        }
    }

    if denied {
        // Single ACL denial fails the whole batch — Viewer can't delete
        // anything, and partial success would be misleading.
        return auth_denied_for(
            &state,
            user_ref,
            denial_reason.unwrap_or_else(|| "bulk-delete denied".to_string()),
        );
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "deleted": deleted,
            "failed": failed,
            "total": ids.len(),
        })),
    )
}

// ---------------------------------------------------------------------------
// GET /api/memory/stats
// ---------------------------------------------------------------------------

/// Get memory statistics across all agents.
///
/// When proactive memory is disabled, returns `{stats: null, proactive_enabled: false}`
/// at HTTP 200 — disabled is a config state, not an error.
#[utoipa::path(
    get,
    path = "/api/memory/stats",
    tag = "proactive-memory",
    responses((status = 200, description = "Memory statistics", body = crate::types::JsonObject))
)]
pub async fn memory_stats(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    // Graceful degradation: proactive memory disabled → null stats, not 500.
    let Some(store) = state.kernel.proactive_memory_store().cloned() else {
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "stats": null,
                "proactive_enabled": false,
            })),
        );
    };

    // Aggregate stats across ALL agents so the dashboard shows global totals.
    // Merge `proactive_enabled: true` into the stats object so callers can
    // branch on a single field regardless of which path returned.
    match store.stats_all().await {
        Ok(stats) => {
            let mut value = serde_json::json!(stats);
            if let Some(obj) = value.as_object_mut() {
                let counts = match store.count_by_agent() {
                    Ok(counts) => counts,
                    Err(error) => return internal_error(error),
                };
                obj.insert(
                    "proactive_enabled".to_string(),
                    serde_json::Value::Bool(true),
                );
                obj.insert("by_agent".to_string(), serde_json::json!(counts));
            }
            (StatusCode::OK, Json(value))
        }
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// DELETE /api/memory/agents/:agent_id — Reset all memories for an agent
// ---------------------------------------------------------------------------

/// Delete all proactive memories for a specific agent.
#[utoipa::path(
    delete,
    path = "/api/memory/agents/{id}",
    tag = "proactive-memory",
    params(("id" = String, Path, description = "Agent ID")),
    responses((status = 200, description = "Memories reset", body = crate::types::JsonObject))
)]
pub async fn memory_reset_agent(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(agent_id): Path<String>,
) -> axum::response::Response {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);

    match store.reset_with_guard(&agent_id, &guard) {
        Ok(_count) => StatusCode::NO_CONTENT.into_response(),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied_for(&state, user_ref, reason).into_response()
        }
        Err(e) => internal_error(e).into_response(),
    }
}

// ---------------------------------------------------------------------------
// DELETE /api/memory/agents/:agent_id/level/:level
// ---------------------------------------------------------------------------

/// Clear memories at a specific level (user/session/agent) for an agent.
#[utoipa::path(
    delete,
    path = "/api/memory/agents/{id}/level/{level}",
    tag = "proactive-memory",
    params(
        ("id" = String, Path, description = "Agent ID"),
        ("level" = String, Path, description = "Memory level: user, session, or agent"),
    ),
    responses((status = 200, description = "Memories cleared at level", body = crate::types::JsonObject))
)]
pub async fn memory_clear_level(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path((agent_id, level_str)): Path<(String, String)>,
) -> axum::response::Response {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);

    // Validate the level string before conversion to avoid silently
    // defaulting to Session and deleting the wrong memories.
    let level = match level_str.to_lowercase().as_str() {
        "user" | "user_memory" | "session" | "session_memory" | "agent" | "agent_memory" => {
            librefang_types::memory::MemoryLevel::from(level_str.as_str())
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!(
                        "Invalid memory level '{}'. Must be one of: user, session, agent",
                        level_str
                    )
                })),
            )
                .into_response();
        }
    };

    match store.clear_level_with_guard(&agent_id, level, &guard) {
        Ok(_count) => StatusCode::NO_CONTENT.into_response(),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied_for(&state, user_ref, reason).into_response()
        }
        Err(e) => internal_error(e).into_response(),
    }
}

// ---------------------------------------------------------------------------
// GET /api/memory/agents/:agent_id?offset=0&limit=20
// ---------------------------------------------------------------------------

/// List memories for a specific agent with pagination.
#[utoipa::path(
    get,
    path = "/api/memory/agents/{id}",
    tag = "proactive-memory",
    params(
        ("id" = String, Path, description = "Agent ID"),
        ("category" = Option<String>, Query, description = "Optional category filter"),
        ("level" = Option<String>, Query, description = "Optional memory level filter"),
        ("offset" = Option<usize>, Query, description = "Pagination offset (default 0)"),
        ("limit" = Option<usize>, Query, description = "Page size (default 10, max 100)"),
    ),
    responses(
        (status = 200, description = "Paginated agent memory list", body = crate::types::JsonObject),
        (status = 400, description = "Invalid memory level filter")
    )
)]
pub async fn memory_list_agent(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    Query(params): Query<MemoryListQuery>,
    request: axum::extract::Request,
) -> impl IntoResponse {
    let level = match parse_memory_level_filter(params.level.as_deref()) {
        Ok(level) => level,
        Err(message) => return ApiErrorResponse::bad_request(message).into_json_tuple(),
    };

    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let guard = guard_for_request(&state, request.extensions());
    let limit = params.limit.min(100);
    let offset = params.offset;

    match store
        .list_page_with_guard(
            Some(&agent_id),
            params.category.as_deref(),
            level,
            offset,
            limit,
            &guard,
        )
        .await
    {
        Ok((page, total)) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "memories": page,
                "total": total,
                "offset": offset,
                "limit": limit,
            })),
        ),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied(&state, request.extensions(), reason)
        }
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// GET /api/memory/agents/:agent_id/search?q=...&limit=10
// ---------------------------------------------------------------------------

/// Search memories scoped to a specific agent.
#[utoipa::path(
    get,
    path = "/api/memory/agents/{id}/search",
    tag = "proactive-memory",
    params(
        ("id" = String, Path, description = "Agent ID"),
        ("q" = String, Query, description = "Search query"),
        ("level" = Option<String>, Query, description = "Optional memory level filter"),
        ("limit" = usize, Query, description = "Max results (default 10)"),
    ),
    responses(
        (status = 200, description = "Search results", body = crate::types::JsonObject),
        (status = 400, description = "Invalid memory level filter")
    )
)]
pub async fn memory_search_agent(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    Query(params): Query<MemorySearchQuery>,
    request: axum::extract::Request,
) -> impl IntoResponse {
    let level = match parse_memory_level_filter(params.level.as_deref()) {
        Ok(level) => level,
        Err(message) => return ApiErrorResponse::bad_request(message).into_json_tuple(),
    };

    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let guard = guard_for_request(&state, request.extensions());
    let limit = params.limit.min(100);
    match store
        .search_dashboard_with_guard(&params.q, Some(&agent_id), level, limit, &guard)
        .await
    {
        Ok(items) => (
            StatusCode::OK,
            Json(serde_json::json!({ "memories": items })),
        ),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied(&state, request.extensions(), reason)
        }
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// GET /api/memory/agents/:agent_id/stats
// ---------------------------------------------------------------------------

/// Get memory statistics for a specific agent.
#[utoipa::path(
    get,
    path = "/api/memory/agents/{id}/stats",
    tag = "proactive-memory",
    params(("id" = String, Path, description = "Agent ID")),
    responses((status = 200, description = "Agent memory statistics", body = crate::types::JsonObject))
)]
pub async fn memory_stats_agent(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    match store.stats(&agent_id).await {
        Ok(stats) => (StatusCode::OK, Json(serde_json::json!(stats))),
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// GET /api/memory/agents/:agent_id/duplicates
// ---------------------------------------------------------------------------

/// Find duplicate/near-duplicate memories for an agent.
#[utoipa::path(
    get,
    path = "/api/memory/agents/{id}/duplicates",
    tag = "proactive-memory",
    params(("id" = String, Path, description = "Agent ID")),
    responses((status = 200, description = "Duplicate memory groups", body = crate::types::JsonObject))
)]
pub async fn memory_duplicates(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    // Duplicate groups are memory contents, so this read needs the same
    // namespace gate and PII redaction every other memory read gets — it was
    // the one `/api/memory` read that had neither (#7808).
    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);

    match store
        .find_duplicates_with_guard(&agent_id, None, &guard)
        .await
    {
        Ok(groups) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "duplicate_groups": groups.len(),
                "groups": groups,
            })),
        ),
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// GET /api/memory/:memory_id/history
// ---------------------------------------------------------------------------

/// Get the version history of a specific memory.
#[utoipa::path(
    get,
    path = "/api/memory/items/{memory_id}/history",
    tag = "proactive-memory",
    params(("memory_id" = String, Path, description = "Memory ID")),
    responses((status = 200, description = "Memory version history", body = crate::types::JsonObject))
)]
pub async fn memory_history(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(memory_id): Path<String>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    // Prior versions of a memory are memory content, so this read takes the same `proactive` namespace gate as every sibling read.
    // It was the one memory read that built no guard at all: a caller whose ACL excludes `proactive` was answered 200 here and 403 on `GET /api/memory`, and the denial that never happened left no `PermissionDenied` audit row either.
    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);
    if let librefang_memory::namespace_acl::NamespaceGate::Deny(reason) =
        guard.check_read("proactive")
    {
        return auth_denied_for(&state, user_ref, reason);
    }

    match store.history(&memory_id) {
        Ok(Some(history)) => {
            let count = history.len();
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "memory_id": memory_id,
                    "versions": history,
                    "version_count": count,
                })),
            )
        }
        // Absent memory → 404, matching the sibling PUT / DELETE on the same id.
        // A malformed id arrives as `InvalidInput` and `internal_error` maps it to 400; neither is a server fault worth a 500 and an ERROR log line.
        Ok(None) => ApiErrorResponse::not_found("Memory not found").into_json_tuple(),
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// POST /api/memory/agents/:agent_id/consolidate
// ---------------------------------------------------------------------------

/// Consolidate memories for an agent: merge duplicates, cleanup stale entries.
#[utoipa::path(
    post,
    path = "/api/memory/agents/{id}/consolidate",
    tag = "proactive-memory",
    params(("id" = String, Path, description = "Agent ID")),
    responses((status = 200, description = "Consolidation result", body = crate::types::JsonObject))
)]
pub async fn memory_consolidate(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);

    // Consolidate merges and soft-deletes duplicate memories → delete
    // capability. The gate lives in `consolidate_with_guard` so this route and
    // the agent-callable `memory_semantic_consolidate` tool cannot drift apart
    // on what consolidation costs (#7808).
    match store.consolidate_with_guard(&agent_id, &guard).await {
        Ok(merged) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "consolidated": true,
                "merged_count": merged,
            })),
        ),
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// POST /api/memory/cleanup
// ---------------------------------------------------------------------------

/// Clean up expired session-level memories across all agents.
///
/// Deletes session memories older than `session_ttl_hours` (default 24).
/// Only session-level memories are affected — user and agent memories are persistent.
#[utoipa::path(
    post,
    path = "/api/memory/cleanup",
    tag = "proactive-memory",
    responses((status = 200, description = "Cleanup result", body = crate::types::JsonObject))
)]
pub async fn memory_cleanup(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);
    // cleanup_expired soft-deletes session memories across every agent → delete capability.
    if let librefang_memory::namespace_acl::NamespaceGate::Deny(reason) =
        guard.check_delete("proactive")
    {
        return auth_denied_for(&state, user_ref, reason);
    }

    match store.cleanup_expired() {
        Ok(deleted) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "cleaned_up": true,
                "deleted_count": deleted,
                "session_ttl_hours": store.config().session_ttl_hours,
            })),
        ),
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// GET /api/memory/agents/:agent_id/export
// ---------------------------------------------------------------------------

/// Export all proactive memories for an agent as JSON.
#[utoipa::path(
    get,
    path = "/api/memory/agents/{id}/export",
    tag = "proactive-memory",
    params(("id" = String, Path, description = "Agent ID")),
    responses((status = 200, description = "Exported memories", body = crate::types::JsonObject))
)]
pub async fn memory_export_agent(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);

    match store.export_all_with_guard(&agent_id, &guard) {
        Ok(items) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "agent_id": agent_id,
                "count": items.len(),
                "memories": items,
            })),
        ),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied_for(&state, user_ref, reason)
        }
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// POST /api/memory/agents/:agent_id/import
// ---------------------------------------------------------------------------

/// Import proactive memories for an agent from JSON.
#[utoipa::path(
    post,
    path = "/api/memory/agents/{id}/import",
    tag = "proactive-memory",
    params(("id" = String, Path, description = "Agent ID")),
    request_body = crate::types::JsonObject,
    responses((status = 200, description = "Import result", body = crate::types::JsonObject))
)]
pub async fn memory_import_agent(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(agent_id): Path<String>,
    Json(body): Json<Vec<librefang_memory::MemoryExportItem>>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);

    match store
        .import_memories_with_guard(&agent_id, body, &guard)
        .await
    {
        Ok(count) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "imported": count,
                "agent_id": agent_id,
            })),
        ),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied_for(&state, user_ref, reason)
        }
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// POST /api/memory/decay
// ---------------------------------------------------------------------------

/// Trigger manual confidence decay across all memories.
///
/// Applies time-based exponential decay: memories not accessed recently
/// lose confidence, while frequently accessed memories get boosted.
/// Normally runs automatically during maintenance, but this endpoint
/// allows triggering it on demand.
#[utoipa::path(
    post,
    path = "/api/memory/decay",
    tag = "proactive-memory",
    responses((status = 200, description = "Decay result", body = crate::types::JsonObject))
)]
pub async fn memory_decay(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);

    match store.decay_confidence_with_guard(&guard) {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "decayed": true,
                "decay_rate": store.config().confidence_decay_rate,
            })),
        ),
        Err(librefang_types::error::LibreFangError::AuthDenied(reason)) => {
            auth_denied_for(&state, user_ref, reason)
        }
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// GET /api/memory/agents/:agent_id/count?level=user
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
pub struct MemoryCountQuery {
    pub level: Option<String>,
}

/// Count memories for an agent, optionally filtered by level (user/session/agent).
#[utoipa::path(
    get,
    path = "/api/memory/agents/{id}/count",
    tag = "proactive-memory",
    params(
        ("id" = String, Path, description = "Agent ID"),
        ("level" = Option<String>, Query, description = "Memory level filter (user, session, agent)"),
    ),
    responses((status = 200, description = "Memory count", body = crate::types::JsonObject))
)]
pub async fn memory_count_agent(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    Query(params): Query<MemoryCountQuery>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let level = params.level.as_deref().and_then(|l| match l {
        "user" => Some(librefang_types::memory::MemoryLevel::User),
        "session" => Some(librefang_types::memory::MemoryLevel::Session),
        "agent" => Some(librefang_types::memory::MemoryLevel::Agent),
        _ => None,
    });

    match store.count(&agent_id, level) {
        Ok(count) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "agent_id": agent_id,
                "count": count,
                "level": params.level,
            })),
        ),
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// POST /api/memory/agents/:agent_id/relations
// ---------------------------------------------------------------------------

/// Store relation triples into the knowledge graph for an agent.
///
/// Accepts an array of `{ subject, subject_type, relation, object, object_type }` triples.
/// Deduplicates automatically: existing identical relations are skipped.
#[utoipa::path(
    post,
    path = "/api/memory/agents/{id}/relations",
    tag = "proactive-memory",
    params(("id" = String, Path, description = "Agent ID")),
    request_body = crate::types::JsonObject,
    responses((status = 200, description = "Relations stored", body = crate::types::JsonObject))
)]
pub async fn memory_store_relations(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(agent_id): Path<String>,
    Json(triples): Json<Vec<librefang_types::memory::RelationTriple>>,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let user_ref = api_user.as_ref().map(|e| &e.0);
    let guard = guard_for_user(&state, user_ref);
    if let librefang_memory::namespace_acl::NamespaceGate::Deny(reason) =
        guard.check_write("proactive")
    {
        return auth_denied_for(&state, user_ref, reason);
    }

    let count = triples.len();
    // This admin/dashboard endpoint is authenticated by API user, not a
    // channel peer, so relations it writes are shared/unscoped (#6494); a
    // per-user write arrives through the agent's knowledge tools instead.
    store.store_relations(&triples, &agent_id, None);

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "agent_id": agent_id,
            "triples_processed": count,
        })),
    )
}

// ---------------------------------------------------------------------------
// GET /api/memory/agents/:agent_id/relations?source=...&relation=...&target=...
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
pub struct RelationQueryParams {
    pub source: Option<String>,
    pub relation: Option<String>,
    pub target: Option<String>,
    /// Optional per-user scope (#6494): when set, only that user's triples are
    /// returned; omitted means the whole agent graph (every user's rows).
    pub peer_id: Option<String>,
}

/// Query the knowledge graph for relations matching a pattern.
///
/// All query parameters are optional — omitting all returns up to 100 relations.
/// Results include full source entity, relation, and target entity for each match.
#[utoipa::path(
    get,
    path = "/api/memory/agents/{id}/relations",
    tag = "proactive-memory",
    params(
        ("id" = String, Path, description = "Agent ID"),
        ("source" = Option<String>, Query, description = "Source entity name or ID"),
        ("relation" = Option<String>, Query, description = "Relation type"),
        ("target" = Option<String>, Query, description = "Target entity name or ID"),
        ("peer_id" = Option<String>, Query, description = "Restrict results to one peer of this agent"),
    ),
    responses((status = 200, description = "Matching relations", body = crate::types::JsonObject))
)]
pub async fn memory_query_relations(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    Query(params): Query<RelationQueryParams>,
    request: axum::extract::Request,
) -> impl IntoResponse {
    let store = match get_pm_store(&state) {
        Ok(s) => s,
        Err(e) => return e,
    };

    // Reject empty / whitespace-only agent ids so the scoped query never
    // degrades into an unscoped scan across every agent's graph.
    if agent_id.trim().is_empty() {
        return ApiErrorResponse::bad_request("Agent ID must not be empty").into_json_tuple();
    }

    // Relations live in the `proactive` namespace — gate the read exactly
    // like the sibling search/list endpoints so a caller without proactive
    // read access is denied (and the denial is audited).
    let guard = guard_for_request(&state, request.extensions());
    if let librefang_memory::namespace_acl::NamespaceGate::Deny(reason) =
        guard.check_read("proactive")
    {
        return auth_denied(&state, request.extensions(), reason);
    }

    // Parse optional relation type
    let relation_type = params.relation.as_deref().and_then(|r| {
        serde_json::from_str::<librefang_types::memory::RelationType>(&format!("\"{}\"", r)).ok()
    });

    let pattern = librefang_types::memory::GraphPattern {
        source: params.source,
        relation: relation_type,
        target: params.target,
        max_depth: 1,
    };

    // Scope to the path agent id so one agent's endpoint never returns
    // another agent's triples (the write path is already per-agent). An
    // optional `?peer_id=` further narrows the read to one user (#6494).
    match store.query_relations_for_agent(pattern, &agent_id, params.peer_id.as_deref()) {
        Ok(matches) => {
            let results: Vec<serde_json::Value> = matches
                .iter()
                .map(|m| {
                    serde_json::json!({
                        "source": {
                            "id": m.source.id,
                            "name": m.source.name,
                            "entity_type": m.source.entity_type,
                        },
                        "relation": {
                            "type": m.relation.relation,
                            "confidence": m.relation.confidence,
                        },
                        "target": {
                            "id": m.target.id,
                            "name": m.target.name,
                            "entity_type": m.target.entity_type,
                        },
                    })
                })
                .collect();
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "matches": results,
                    "count": results.len(),
                })),
            )
        }
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------------------
// GET /api/memory/config — Get memory configuration
// ---------------------------------------------------------------------------

#[utoipa::path(get, path = "/api/memory/config", tag = "memory", responses((status = 200, description = "Memory configuration", body = crate::types::JsonObject)))]
pub async fn memory_config_get(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let config = state.kernel.config_ref();

    // `extraction_model` unset means "inherit the kernel default", and that
    // used to be all a caller could learn: an absent field, with no way to ask
    // which model was actually doing the work. That gap cost a live deployment
    // hours — an agent conversing on a fast model had its memory extraction
    // silently inheriting a slow reasoning model, and no surface could show
    // it.
    //
    // The answer is read from the resolution boot recorded, never re-derived
    // from `config` here. Re-deriving reintroduces the same bug one level up:
    // it hands back the configured (or inherited) spec unsplit, and it reports
    // that model as effective even when no LLM extracts anything at all —
    // extraction switched off, an `extractor_sidecar` taking over, or the
    // driver failing to build so extraction silently fell back to substring
    // matching. Two derivations of "which model extracts memories" can
    // disagree, and the one an operator reads is then the one that is wrong.
    let resolution = state.kernel.extraction_model_resolution();
    let effective = resolution.and_then(|r| r.effective_target());

    Json(serde_json::json!({
        "embedding_provider": config.memory.embedding_provider,
        "embedding_model": &config.memory.embedding_model,
        "embedding_api_key_env": config.memory.embedding_api_key_env,
        "decay_rate": config.memory.decay_rate,
        "proactive_memory": {
            "enabled": config.proactive_memory.enabled,
            "auto_memorize": config.proactive_memory.auto_memorize,
            "auto_retrieve": config.proactive_memory.auto_retrieve,
            // The raw setting, read live. It can legitimately differ from the
            // resolved fields below: `POST /api/config/reload` swaps the
            // `[proactive_memory]` table onto the running store but does not
            // rebuild the extraction driver, so after such an edit this is what
            // the file says and `effective_extraction_model` is what is running.
            "extraction_model": &config.proactive_memory.extraction_model,
            // Provider and model as boot resolved them — already split, so a
            // `provider/model` spec answers "which provider" and names the
            // model in the form the upstream API receives.
            //
            // `null` whenever no model runs: extraction inactive, a sidecar
            // doing the work, or the driver having failed to build so
            // extraction fell back to substring matching. Naming a model as
            // *effective* in that last case is the misreport this whole field
            // exists to prevent — what was attempted is named in
            // `extraction_degraded_reason`.
            "effective_extraction_model": effective.map(|t| t.model.as_str()),
            "effective_extraction_provider": effective.map(|t| t.provider.as_str()),
            // "configured" when `extraction_model` was set at boot, otherwise
            // "inherited_default" — the operator never picked this, it came
            // from `[default_model]`. Still answerable after a failed driver
            // build, so it reads the resolved target rather than the effective
            // one.
            "extraction_model_source": resolution
                .and_then(|r| r.resolved_target())
                .map(|t| t.source()),
            // What actually extracts: "llm", "sidecar", "degraded_substring"
            // (the driver failed to build — no model at all), "inactive"
            // (nothing extracts), or "unknown" if boot never got that far.
            "extraction_status": resolution.map_or("unknown", |r| r.status()),
            // The single question a model name alone cannot answer. `null` only
            // for "unknown", where claiming either answer would be a guess.
            "extraction_llm_active": resolution.map(|r| r.llm_active()),
            // Why extraction lost its LLM, when it did.
            "extraction_degraded_reason": resolution.and_then(|r| r.degraded_reason()),
            // The out-of-process extractor's command, when one is what runs.
            // Naming it is the sidecar's equivalent of naming the model.
            "extraction_sidecar_command": match resolution {
                Some(librefang_kernel::MemoryExtractionResolution::Sidecar { command }) => {
                    Some(command.as_str())
                }
                _ => None,
            },
            // Whether a memory is recallable only from the conversation that produced it (#7605).
            // It governs whether one visitor's turn on a shared agent can be auto-retrieved into another visitor's turn, so an operator who cannot read it here cannot audit their own isolation posture without opening `config.toml` on the host.
            "session_scoped_recall": config.proactive_memory.session_scoped_recall,
            "max_retrieve": config.proactive_memory.max_retrieve,
        },
    }))
}

// ---------------------------------------------------------------------------
// PATCH /api/memory/config — Update memory configuration (writes config.toml)
// ---------------------------------------------------------------------------

fn apply_optional_string_patch(
    table: &mut toml::map::Map<String, toml::Value>,
    request: &serde_json::Value,
    key: &str,
) {
    match request.get(key) {
        Some(serde_json::Value::String(value)) => {
            table.insert(key.to_string(), toml::Value::String(value.clone()));
        }
        Some(serde_json::Value::Null) => {
            table.remove(key);
        }
        _ => {}
    }
}

#[utoipa::path(patch, path = "/api/memory/config", tag = "memory", request_body = crate::types::JsonObject, responses((status = 200, description = "Memory configuration updated", body = crate::types::JsonObject)))]
pub async fn memory_config_patch(
    State(state): State<Arc<AppState>>,
    Json(req): Json<serde_json::Value>,
) -> impl IntoResponse {
    if let Some(locked) = crate::routes::guard_config_write(state.kernel.config_path()) {
        return locked;
    }

    // Keep the complete read-modify-write-reload transaction under the shared config lock.
    // Otherwise two unrelated dashboard saves can read the same snapshot and the later write silently reverts the earlier one.
    let _config_guard = state.config_write_lock.lock().await;
    let config_path = state.kernel.config_path().to_path_buf();

    let content = match tokio::fs::read_to_string(&config_path).await {
        Ok(c) => c,
        Err(e) => {
            return ApiErrorResponse::internal_scrub(e).into_json_tuple();
        }
    };
    let mut table: toml::Value = match toml::from_str(&content) {
        Ok(t) => t,
        Err(e) => {
            return ApiErrorResponse::internal_scrub(e).into_json_tuple();
        }
    };

    let root = table.as_table_mut().unwrap();

    // Update [memory] section. `entry(..).or_insert_with` only inserts the
    // default table when the key is ABSENT; if config.toml already holds a
    // scalar at `memory` (e.g. a hand-edited `memory = 5`), `as_table_mut`
    // returns None. Fail gracefully instead of panicking (the pre-existing
    // `.unwrap()` turned a malformed-config edit into a 500 with a panic log).
    let memory_tbl = match root
        .entry("memory")
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
    {
        Some(t) => t,
        None => {
            return ApiErrorResponse::bad_request(
                "config.toml has a non-table `[memory]` entry; expected a table",
            )
            .into_json_tuple();
        }
    };
    apply_optional_string_patch(memory_tbl, &req, "embedding_provider");
    apply_optional_string_patch(memory_tbl, &req, "embedding_model");
    apply_optional_string_patch(memory_tbl, &req, "embedding_api_key_env");
    if let Some(v) = req.get("decay_rate").and_then(|v| v.as_f64()) {
        memory_tbl.insert("decay_rate".into(), toml::Value::Float(v));
    }

    // Update [proactive_memory] section
    if let Some(pm) = req.get("proactive_memory") {
        let pm_tbl = match root
            .entry("proactive_memory")
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
            .as_table_mut()
        {
            Some(t) => t,
            None => {
                return ApiErrorResponse::bad_request(
                    "config.toml has a non-table `[proactive_memory]` entry; expected a table",
                )
                .into_json_tuple();
            }
        };
        if let Some(v) = pm.get("enabled").and_then(|v| v.as_bool()) {
            pm_tbl.insert("enabled".into(), toml::Value::Boolean(v));
        }
        if let Some(v) = pm.get("auto_memorize").and_then(|v| v.as_bool()) {
            pm_tbl.insert("auto_memorize".into(), toml::Value::Boolean(v));
        }
        if let Some(v) = pm.get("auto_retrieve").and_then(|v| v.as_bool()) {
            pm_tbl.insert("auto_retrieve".into(), toml::Value::Boolean(v));
        }
        if let Some(v) = pm.get("extraction_model").and_then(|v| v.as_str()) {
            pm_tbl.insert(
                "extraction_model".into(),
                toml::Value::String(v.to_string()),
            );
        }
        if let Some(v) = pm.get("session_scoped_recall").and_then(|v| v.as_bool()) {
            pm_tbl.insert("session_scoped_recall".into(), toml::Value::Boolean(v));
        }
        if let Some(v) = pm.get("max_retrieve").and_then(|v| v.as_u64()) {
            pm_tbl.insert("max_retrieve".into(), toml::Value::Integer(v as i64));
        }
    }

    let new_content = match toml::to_string_pretty(&table) {
        Ok(content) => content,
        Err(e) => return ApiErrorResponse::internal_scrub(e).into_json_tuple(),
    };
    let write_path = config_path.clone();
    let write_result = tokio::task::spawn_blocking(move || {
        crate::atomic_write(&write_path, new_content.as_bytes())
    })
    .await;
    match write_result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return ApiErrorResponse::internal_scrub(e).into_json_tuple(),
        Err(e) => {
            return ApiErrorResponse::internal_scrub(format!(
                "memory config write task failed: {e}"
            ))
            .into_json_tuple();
        }
    }

    // M12: hot-reload the new config so the running kernel picks up the
    // change without an operator restart. Pre-fix the endpoint just
    // wrote the file and returned `restart_required: true`, which
    // confused dashboard users who saw GET return new values but the
    // live behaviour (ProactiveMemoryStore::config, decay engine, etc.)
    // stayed on the boot snapshot.
    //
    // **Response contract — clients MUST inspect `body.status`, not
    // just the HTTP status.** PATCH always returns 200 OK on disk
    // write; `status` discriminates:
    //   - `"applied"` — file written + live config hot-reloaded.
    //                   `restart_required` reflects whether any
    //                   diff field needed a restart anyway.
    //   - `"partial"` — file written but live reload failed (e.g.
    //                   operator hand-edited an unrelated section
    //                   into an invalid shape between PATCH writes).
    //                   The new values are on disk for the next boot;
    //                   `reload_error` carries the validator output
    //                   for the operator. `restart_required` is
    //                   always `true` in this branch.
    //
    // Review-followup #3: 207 / 500 were both considered for the
    // partial case and both rejected. 500 implies the operator's
    // PATCH was rejected, which is false — the disk write succeeded.
    // 207 Multi-Status is awkward for a single-resource PATCH and
    // would force every existing client to re-classify success. The
    // body-status pattern mirrors `import_agent_memory` (the
    // post-#3832 partial-import contract).
    let reload_result = state.kernel.reload_config().await;
    let (status, restart_required, reload_error) = match reload_result {
        Ok(plan) => ("applied", plan.restart_required, None),
        Err(e) => {
            tracing::warn!("Memory config PATCH wrote disk but reload failed: {e}");
            ("partial", true, Some(e))
        }
    };

    tracing::info!(status, "Memory config updated via API");

    // Return the canonical entity (matches GET /api/memory/config shape) sourced
    // from the freshly-written TOML table so callers can `setQueryData` without a
    // follow-up GET. See issue #3832.
    let memory_section = table.get("memory").and_then(|v| v.as_table());
    let proactive_section = table.get("proactive_memory").and_then(|v| v.as_table());

    let toml_str = |t: Option<&toml::map::Map<String, toml::Value>>, k: &str| -> Option<String> {
        t.and_then(|m| m.get(k))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    let toml_bool = |t: Option<&toml::map::Map<String, toml::Value>>, k: &str| -> Option<bool> {
        t.and_then(|m| m.get(k)).and_then(|v| v.as_bool())
    };
    let toml_f64 = |t: Option<&toml::map::Map<String, toml::Value>>, k: &str| -> Option<f64> {
        t.and_then(|m| m.get(k)).and_then(|v| v.as_float())
    };
    let toml_u64 = |t: Option<&toml::map::Map<String, toml::Value>>, k: &str| -> Option<u64> {
        t.and_then(|m| m.get(k))
            .and_then(|v| v.as_integer())
            .and_then(|n| u64::try_from(n).ok())
    };

    let provider_cleared = req
        .get("embedding_provider")
        .is_some_and(serde_json::Value::is_null);
    let model_cleared = req
        .get("embedding_model")
        .is_some_and(serde_json::Value::is_null);
    let api_key_env_cleared = req
        .get("embedding_api_key_env")
        .is_some_and(serde_json::Value::is_null);
    let live = state.kernel.config_ref();
    let body = serde_json::json!({
        "embedding_provider": if provider_cleared {
            None
        } else {
            toml_str(memory_section, "embedding_provider")
                .or_else(|| live.memory.embedding_provider.clone())
        },
        "embedding_model": if model_cleared {
            librefang_types::config::MemoryConfig::default().embedding_model
        } else {
            toml_str(memory_section, "embedding_model")
                .unwrap_or_else(|| live.memory.embedding_model.clone())
        },
        "embedding_api_key_env": if api_key_env_cleared {
            None
        } else {
            toml_str(memory_section, "embedding_api_key_env")
                .or_else(|| live.memory.embedding_api_key_env.clone())
        },
        "decay_rate": toml_f64(memory_section, "decay_rate")
            .unwrap_or(live.memory.decay_rate),
        "proactive_memory": {
            "enabled": toml_bool(proactive_section, "enabled")
                .unwrap_or(live.proactive_memory.enabled),
            "auto_memorize": toml_bool(proactive_section, "auto_memorize")
                .unwrap_or(live.proactive_memory.auto_memorize),
            "auto_retrieve": toml_bool(proactive_section, "auto_retrieve")
                .unwrap_or(live.proactive_memory.auto_retrieve),
            "extraction_model": toml_str(proactive_section, "extraction_model")
                .or_else(|| live.proactive_memory.extraction_model.clone()),
            "session_scoped_recall": toml_bool(proactive_section, "session_scoped_recall")
                .unwrap_or(live.proactive_memory.session_scoped_recall),
            "max_retrieve": toml_u64(proactive_section, "max_retrieve")
                .unwrap_or(live.proactive_memory.max_retrieve as u64),
        },
        "status": status,
        "restart_required": restart_required,
        "reload_error": reload_error,
    });
    drop(live);

    (StatusCode::OK, Json(body))
}

// ---------------------------------------------------------------------------
// Agent KV store endpoints (#3749 11/N: moved from system.rs).
// ---------------------------------------------------------------------------

/// Owner-or-admin scoping for the per-agent KV store.
///
/// Returns `Err((status, body))` when the caller is authenticated but is
/// neither an admin nor the agent's author — caller propagates that pair
/// through `into_json_tuple`-style returns. Anonymous (no extension) and
/// admin callers always succeed.
///
/// The list endpoint already enforced this; the single-key get / set /
/// delete and the export / import handlers were missed in the original
/// `system.rs` implementation, which let any authenticated user read or
/// mutate `user.preferences`, `oncall.contact`, `api.tokens`, etc. on
/// any agent as long as they knew the key name.
fn assert_kv_owner_or_admin(
    state: &AppState,
    agent_id: librefang_types::agent::AgentId,
    api_user: Option<&axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    t: &ErrorTranslator,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    let Some(user) = api_user else {
        return Ok(());
    };
    use crate::middleware::UserRole;
    if user.0.role >= UserRole::Admin {
        return Ok(());
    }
    let owned = state
        .kernel
        .agent_registry()
        .get(agent_id)
        .map(|e| e.manifest.author.eq_ignore_ascii_case(&user.0.name))
        .unwrap_or(false);
    if owned {
        Ok(())
    } else {
        Err(ApiErrorResponse::not_found(t.t("api-error-agent-not-found")).into_json_tuple())
    }
}

/// Whether `key` is in the platform's reserved compaction-mirror namespace (#8645).
///
/// `compaction_summary_<sid>` rows are per-conversation summaries the prompt path trusts as the
/// conversation's own history, and the memory tools already refuse the prefix. The REST KV
/// surface is the other way in: listing or exporting them hands one conversation's summary to
/// whoever reads the agent's KV, and writing or importing one plants a summary that a later turn
/// on that sid injects into its prompt. The rows are platform state rather than agent memory, so
/// they are hidden from listings and exports and refused on writes.
fn is_reserved_kv_key(key: &str) -> bool {
    key.starts_with(librefang_memory::COMPACTION_SUMMARY_KEY_PREFIX)
}

fn reserved_kv_key_error(key: &str) -> (StatusCode, Json<serde_json::Value>) {
    ApiErrorResponse::bad_request(format!(
        "key '{key}' uses the reserved '{}' prefix",
        librefang_memory::COMPACTION_SUMMARY_KEY_PREFIX
    ))
    .into_json_tuple()
}

/// GET /api/memory/agents/:id/kv — List KV pairs for an agent.
#[utoipa::path(get, path = "/api/memory/agents/{id}/kv", tag = "memory", params(("id" = String, Path, description = "Agent ID")), responses((status = 200, description = "Agent KV store", body = crate::types::JsonObject)))]
pub async fn get_agent_kv(
    State(state): State<Arc<AppState>>,
    AgentIdPath(agent_id): AgentIdPath,
    lang: Option<axum::Extension<RequestLanguage>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
) -> impl IntoResponse {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    if let Err(resp) = assert_kv_owner_or_admin(&state, agent_id, api_user.as_ref(), &t) {
        // #3511: tag the ACL-denial response with the resolved agent_id.
        return crate::extensions::with_agent_id(agent_id, resp);
    }
    let body = match state.kernel.memory_substrate().list_kv(agent_id) {
        Ok(pairs) => {
            let kv: Vec<serde_json::Value> = pairs
                .into_iter()
                .filter(|(k, _)| !is_reserved_kv_key(k))
                .map(|(k, v)| serde_json::json!({"key": k, "value": v}))
                .collect();
            (StatusCode::OK, Json(serde_json::json!({"kv_pairs": kv}))).into_response()
        }
        Err(e) => {
            tracing::warn!("Memory list_kv failed: {e}");
            ApiErrorResponse::internal(t.t("api-error-memory-operation-failed"))
                .into_json_tuple()
                .into_response()
        }
    };
    // #3511: tag response so request_logging middleware can emit `agent_id`.
    crate::extensions::with_agent_id(agent_id, body)
}

/// GET /api/memory/agents/:id/kv/:key — Get a specific KV value.
#[utoipa::path(get, path = "/api/memory/agents/{id}/kv/{key}", tag = "memory", params(("id" = String, Path, description = "Agent ID"), ("key" = String, Path, description = "Key name")), responses((status = 200, description = "KV value", body = crate::types::JsonObject)))]
pub async fn get_agent_kv_key(
    State(state): State<Arc<AppState>>,
    Path((id, key)): Path<(String, String)>,
    lang: Option<axum::Extension<RequestLanguage>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
) -> axum::response::Response {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(aid) => aid,
        Err(_) => {
            return ApiErrorResponse::bad_request(t.t("api-error-agent-invalid-id"))
                .into_json_tuple()
                .into_response();
        }
    };
    if let Err(resp) = assert_kv_owner_or_admin(&state, agent_id, api_user.as_ref(), &t) {
        return crate::extensions::with_agent_id(agent_id, resp);
    }
    let body = match state
        .kernel
        .memory_substrate()
        .structured_get(agent_id, &key)
    {
        Ok(Some(val)) => (
            StatusCode::OK,
            Json(serde_json::json!({"key": key, "value": val})),
        )
            .into_response(),
        Ok(None) => ApiErrorResponse::not_found(t.t("api-error-kv-key-not-found"))
            .into_json_tuple()
            .into_response(),
        Err(e) => {
            tracing::warn!("Memory get failed for key '{key}': {e}");
            ApiErrorResponse::internal(t.t("api-error-memory-operation-failed"))
                .into_json_tuple()
                .into_response()
        }
    };
    // #3511: tag response so request_logging middleware can emit `agent_id`.
    crate::extensions::with_agent_id(agent_id, body)
}

/// PUT /api/memory/agents/:id/kv/:key — Set a KV value.
#[utoipa::path(put, path = "/api/memory/agents/{id}/kv/{key}", tag = "memory", params(("id" = String, Path, description = "Agent ID"), ("key" = String, Path, description = "Key name")), request_body = crate::types::JsonObject, responses((status = 200, description = "KV value set", body = crate::types::JsonObject)))]
pub async fn set_agent_kv_key(
    State(state): State<Arc<AppState>>,
    Path((id, key)): Path<(String, String)>,
    lang: Option<axum::Extension<RequestLanguage>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Json(body): Json<serde_json::Value>,
) -> axum::response::Response {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(aid) => aid,
        Err(_) => {
            return ApiErrorResponse::bad_request(t.t("api-error-agent-invalid-id"))
                .into_json_tuple()
                .into_response();
        }
    };
    if let Err(resp) = assert_kv_owner_or_admin(&state, agent_id, api_user.as_ref(), &t) {
        return crate::extensions::with_agent_id(agent_id, resp);
    }
    if is_reserved_kv_key(&key) {
        return crate::extensions::with_agent_id(
            agent_id,
            reserved_kv_key_error(&key).into_response(),
        );
    }
    let value = body.get("value").cloned().unwrap_or(body);

    let body = match state
        .kernel
        .memory_substrate()
        .structured_set(agent_id, &key, value)
    {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "stored", "key": key})),
        )
            .into_response(),
        Err(e) => {
            tracing::warn!("Memory set failed for key '{key}': {e}");
            ApiErrorResponse::internal(t.t("api-error-memory-operation-failed"))
                .into_json_tuple()
                .into_response()
        }
    };
    // #3511: tag response so request_logging middleware can emit `agent_id`.
    crate::extensions::with_agent_id(agent_id, body)
}

/// DELETE /api/memory/agents/:id/kv/:key — Delete a KV value.
#[utoipa::path(delete, path = "/api/memory/agents/{id}/kv/{key}", tag = "memory", params(("id" = String, Path, description = "Agent ID"), ("key" = String, Path, description = "Key name")), responses((status = 200, description = "KV key deleted")))]
pub async fn delete_agent_kv_key(
    State(state): State<Arc<AppState>>,
    Path((id, key)): Path<(String, String)>,
    lang: Option<axum::Extension<RequestLanguage>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
) -> axum::response::Response {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(aid) => aid,
        Err(_) => {
            return ApiErrorResponse::bad_request(t.t("api-error-agent-invalid-id"))
                .into_json_tuple()
                .into_response();
        }
    };
    if let Err(resp) = assert_kv_owner_or_admin(&state, agent_id, api_user.as_ref(), &t) {
        return crate::extensions::with_agent_id(agent_id, resp);
    }
    let body = match state
        .kernel
        .memory_substrate()
        .structured_delete(agent_id, &key)
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => {
            tracing::warn!("Memory delete failed for key '{key}': {e}");
            ApiErrorResponse::internal(t.t("api-error-memory-operation-failed"))
                .into_json_tuple()
                .into_response()
        }
    };
    // #3511: tag response so request_logging middleware can emit `agent_id`.
    crate::extensions::with_agent_id(agent_id, body)
}

/// GET /api/agents/:id/memory/export — Export all KV memory for an agent as JSON.
#[utoipa::path(get, path = "/api/agents/{id}/memory/export", tag = "memory", params(("id" = String, Path, description = "Agent ID")), responses((status = 200, description = "Exported memory", body = crate::types::JsonObject)))]
pub async fn export_agent_memory(
    State(state): State<Arc<AppState>>,
    AgentIdPath(agent_id): AgentIdPath,
    lang: Option<axum::Extension<RequestLanguage>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
) -> impl IntoResponse {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));

    // Verify agent exists. The owner-or-admin check below would already
    // hide unknown agents from non-admins via 404, but admins skip the
    // scope check entirely, so we still need this branch to give them a
    // clean 404 instead of falling through to a `list_kv` against a
    // non-existent id.
    if state.kernel.agent_registry().get(agent_id).is_none() {
        return crate::extensions::with_agent_id(
            agent_id,
            ApiErrorResponse::not_found(t.t("api-error-agent-not-found")).into_json_tuple(),
        );
    }
    if let Err(resp) = assert_kv_owner_or_admin(&state, agent_id, api_user.as_ref(), &t) {
        return crate::extensions::with_agent_id(agent_id, resp);
    }

    let body = match state.kernel.memory_substrate().list_kv(agent_id) {
        Ok(pairs) => {
            let kv_map: serde_json::Map<String, serde_json::Value> = pairs
                .into_iter()
                .filter(|(k, _)| !is_reserved_kv_key(k))
                .collect();
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "agent_id": agent_id.0.to_string(),
                    "version": 1,
                    "kv": kv_map,
                })),
            )
                .into_response()
        }
        Err(e) => {
            tracing::warn!("Memory export failed for agent {agent_id}: {e}");
            ApiErrorResponse::internal(t.t("api-error-kv-export-failed"))
                .into_json_tuple()
                .into_response()
        }
    };
    // #3511: tag response so request_logging middleware can emit `agent_id`.
    crate::extensions::with_agent_id(agent_id, body)
}

/// POST /api/agents/:id/memory/import — Import KV memory from JSON into an agent.
///
/// Accepts a JSON body with a `kv` object mapping string keys to JSON values.
/// Optionally accepts `clear_existing: true` to wipe existing memory before import.
///
/// **Response contract — clients MUST inspect `body.status`, not just the
/// HTTP status code.** A 200 may indicate either:
///   - `{ "status": "imported", "keys_imported": N }` — every key written.
///   - `{ "status": "partial", "keys_imported": N, "failed_keys": [...] }` —
///     one or more keys failed at the substrate layer; the rest were
///     written. The endpoint deliberately does not surface partial as
///     207 Multi-Status to avoid breaking existing callers that gate on
///     `status == 200`. Treat any non-`"imported"` body status as a
///     soft failure that requires retrying the listed keys.
#[utoipa::path(
    post,
    path = "/api/agents/{id}/memory/import",
    tag = "memory",
    params(("id" = String, Path, description = "Agent ID")),
    request_body = crate::types::JsonObject,
    responses(
        (status = 200, description = "Memory imported (status=\"imported\") OR partial \
            failure (status=\"partial\" with failed_keys list — clients must check body)",
            body = crate::types::JsonObject),
        (status = 400, description = "Missing or malformed `kv` object"),
        (status = 404, description = "Agent not found, or caller is not the agent's author and not an admin"),
        (status = 500, description = "Backend failure clearing existing memory before import")
    )
)]
pub async fn import_agent_memory(
    State(state): State<Arc<AppState>>,
    AgentIdPath(agent_id): AgentIdPath,
    lang: Option<axum::Extension<RequestLanguage>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));

    // Verify agent exists (admins skip the owner check below, so we still
    // need this branch for them — see `export_agent_memory`).
    if state.kernel.agent_registry().get(agent_id).is_none() {
        return crate::extensions::with_agent_id(
            agent_id,
            ApiErrorResponse::not_found(t.t("api-error-agent-not-found")).into_json_tuple(),
        );
    }
    if let Err(resp) = assert_kv_owner_or_admin(&state, agent_id, api_user.as_ref(), &t) {
        return crate::extensions::with_agent_id(agent_id, resp);
    }

    let kv = match body.get("kv").and_then(|v| v.as_object()) {
        Some(obj) => obj.clone(),
        None => {
            return crate::extensions::with_agent_id(
                agent_id,
                ApiErrorResponse::bad_request(t.t("api-error-kv-missing-kv-object"))
                    .into_json_tuple(),
            );
        }
    };

    // Refuse the whole import before anything is cleared or written, so a rejected body leaves
    // the agent's memory exactly as it was.
    if let Some(key) = kv.keys().find(|k| is_reserved_kv_key(k)) {
        return crate::extensions::with_agent_id(agent_id, reserved_kv_key_error(key));
    }

    let clear_existing = body
        .get("clear_existing")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // Clear existing memory if requested
    if clear_existing {
        match state.kernel.memory_substrate().list_kv(agent_id) {
            Ok(existing) => {
                // The compaction mirrors are not part of the KV surface this endpoint exposes,
                // so clearing it leaves them to the session lifecycle that owns them.
                for (key, _) in existing.into_iter().filter(|(k, _)| !is_reserved_kv_key(k)) {
                    if let Err(e) = state
                        .kernel
                        .memory_substrate()
                        .structured_delete(agent_id, &key)
                    {
                        tracing::warn!("Failed to delete key '{key}' during import clear: {e}");
                    }
                }
            }
            Err(e) => {
                tracing::warn!("Failed to list existing KV during import clear: {e}");
                return crate::extensions::with_agent_id(
                    agent_id,
                    ApiErrorResponse::internal(t.t("api-error-kv-import-clear-failed"))
                        .into_json_tuple(),
                );
            }
        }
    }

    let mut imported = 0u64;
    let mut errors = Vec::new();

    for (key, value) in &kv {
        match state
            .kernel
            .memory_substrate()
            .structured_set(agent_id, key, value.clone())
        {
            Ok(()) => imported += 1,
            Err(e) => {
                tracing::warn!("Memory import failed for key '{key}': {e}");
                errors.push(key.clone());
            }
        }
    }

    let body = if errors.is_empty() {
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "imported",
                "keys_imported": imported,
            })),
        )
    } else {
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "partial",
                "keys_imported": imported,
                "failed_keys": errors,
            })),
        )
    };
    // #3511: tag response so request_logging middleware can emit `agent_id`.
    crate::extensions::with_agent_id(agent_id, body)
}

#[cfg(test)]
mod tests {
    //! Regression tests for PR #3205 follow-ups.
    //!
    //! - **Issue #6 (fail-open)**: anonymous request (no
    //!   `AuthenticatedApiUser` extension) must get a Viewer-equivalent
    //!   ACL, NOT the historical owner-equivalent fallback.
    //!   `anonymous_fallback_*` tests pin that contract.
    //! - **Issue #8b (missing audit emit)**: a memory ACL denial at the
    //!   API layer must record a `PermissionDenied` audit row, matching
    //!   `routes/audit.rs`, `routes/budget.rs`, `routes/authz.rs`, and
    //!   the global auth middleware. `auth_denied_emits_audit_*` tests
    //!   pin that contract.
    //!
    //! `anonymous_fallback_*` tests exercise the helper directly because
    //! constructing a real [`AppState`] requires booting an entire
    //! kernel; `auth_denied_*` tests do boot a kernel because we need to
    //! observe the audit chain.
    use super::*;
    use librefang_kernel::audit::AuditAction;
    use librefang_kernel::MemorySubsystemApi;
    use librefang_memory::namespace_acl::{MemoryNamespaceGuard, NamespaceGate};
    use librefang_types::config::KernelConfig;

    #[test]
    fn optional_string_patch_removes_explicit_nulls() {
        let mut table = toml::map::Map::new();
        table.insert(
            "embedding_provider".to_string(),
            toml::Value::String("openai".to_string()),
        );
        table.insert(
            "embedding_model".to_string(),
            toml::Value::String("old-model".to_string()),
        );
        let request = serde_json::json!({
            "embedding_provider": null,
            "embedding_model": "new-model",
        });

        apply_optional_string_patch(&mut table, &request, "embedding_provider");
        apply_optional_string_patch(&mut table, &request, "embedding_model");

        assert!(!table.contains_key("embedding_provider"));
        assert_eq!(
            table.get("embedding_model").and_then(toml::Value::as_str),
            Some("new-model")
        );
    }

    #[test]
    fn anonymous_fallback_denies_pii_export_and_delete() {
        let acl = anonymous_fallback_acl();
        assert!(
            !acl.pii_access,
            "anonymous fallback must NOT expose PII (was true pre-fix — Issue #6)"
        );
        assert!(
            !acl.export_allowed,
            "anonymous fallback must NOT allow bulk export"
        );
        assert!(
            !acl.delete_allowed,
            "anonymous fallback must NOT allow delete"
        );
        assert!(
            acl.writable_namespaces.is_empty(),
            "anonymous fallback must NOT permit writes, got {:?}",
            acl.writable_namespaces
        );
        assert_eq!(
            acl.readable_namespaces,
            vec!["proactive".to_string()],
            "anonymous fallback must only allow reading the `proactive` namespace"
        );
    }

    /// 5xx responses must NOT echo the underlying error message back to
    /// the client.  Internal failures can carry deployment detail (DB
    /// path, internal trace ID, low-level error chain) that should not
    /// cross the API boundary.  The original `internal_error` returned
    /// "Internal server error"; #3661 unintentionally regressed that
    /// when it added the 4xx mapping.
    #[test]
    fn map_memory_error_does_not_leak_internal_message_on_500() {
        let (status, body) =
            map_memory_error("connection refused: /home/foo/.librefang/memory.db".to_string());
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        let v: serde_json::Value = serde_json::to_value(body.0).unwrap();
        let echoed = v["error"].as_str().unwrap_or("");
        assert_eq!(
            echoed, "Internal server error",
            "5xx body must be generic; leaked internal detail: {echoed}"
        );
        assert!(
            !echoed.contains(".librefang"),
            "5xx body must not contain filesystem paths"
        );
    }

    /// 4xx responses keep echoing the message — the content is shaped
    /// from caller input (Invalid input, agent IDs in 404, quota state
    /// in 429), so callers benefit from the detail without information
    /// disclosure risk.
    #[test]
    fn map_memory_error_echoes_message_for_4xx() {
        let (status, body) = map_memory_error("Invalid input: payload too large".to_string());
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let v: serde_json::Value = serde_json::to_value(body.0).unwrap();
        assert_eq!(
            v["error"].as_str().unwrap_or(""),
            "Invalid input: payload too large"
        );

        let (status, body) =
            map_memory_error("Agent not found: 11111111-2222-3333-4444-555555555555".to_string());
        assert_eq!(status, StatusCode::NOT_FOUND);
        let v: serde_json::Value = serde_json::to_value(body.0).unwrap();
        assert!(v["error"]
            .as_str()
            .unwrap_or("")
            .starts_with("Agent not found:"));

        let (status, _) = map_memory_error("Capability denied: shell_exec".to_string());
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, _) = map_memory_error("Resource quota exceeded: 1500 / 1000".to_string());
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    }

    #[test]
    fn anonymous_fallback_guard_gates_match_acl_intent() {
        let guard = MemoryNamespaceGuard::new(anonymous_fallback_acl());

        assert!(matches!(
            guard.check_read("proactive"),
            NamespaceGate::Allow
        ));

        assert!(matches!(
            guard.check_read("kv:secrets"),
            NamespaceGate::Deny(_)
        ));
        assert!(matches!(
            guard.check_read("shared:any"),
            NamespaceGate::Deny(_)
        ));
        assert!(matches!(guard.check_read("kg"), NamespaceGate::Deny(_)));
        assert!(matches!(
            guard.check_write("proactive"),
            NamespaceGate::Deny(_)
        ));
        assert!(matches!(
            guard.check_export("proactive"),
            NamespaceGate::Deny(_)
        ));
        assert!(matches!(
            guard.check_delete("proactive"),
            NamespaceGate::Deny(_)
        ));
        assert!(
            !guard.pii_access_allowed(),
            "fallback guard must redact PII"
        );
    }

    /// Minimal `AppState` for unit-testing the audit-emit path of
    /// [`auth_denied`]. Mirrors the fixture in `routes/agents/mod.rs` but
    /// keeps fields to the bare minimum we touch here.
    fn audit_test_app_state() -> (Arc<AppState>, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let home_dir = tmp.path().join("librefang-memory-audit-test");
        std::fs::create_dir_all(&home_dir).unwrap();

        let config = KernelConfig {
            home_dir: home_dir.clone(),
            data_dir: home_dir.join("data"),
            ..KernelConfig::default()
        };

        let kernel = Arc::new(crate::routes::boot_test_kernel(config));
        let idempotency_store: Arc<
            dyn librefang_memory::idempotency::IdempotencyStore + Send + Sync,
        > = Arc::new(librefang_memory::idempotency::SqliteIdempotencyStore::new(
            kernel.substrate_ref().pool(),
        ));
        let passkey_store: Arc<dyn librefang_memory::passkey_store::PasskeyStore + Send + Sync> =
            Arc::new(librefang_memory::passkey_store::SqlitePasskeyStore::new(
                kernel.substrate_ref().pool(),
            ));
        let state = Arc::new(AppState {
            kernel,
            started_at: std::time::Instant::now(),
            readiness_requires_embedding: false,
            bridge_manager: arc_swap::ArcSwap::new(std::sync::Arc::new(None)),
            channels_config: tokio::sync::RwLock::new(Default::default()),
            shutdown_notify: Arc::new(tokio::sync::Notify::new()),
            clawhub_cache: dashmap::DashMap::new(),
            skillhub_cache: dashmap::DashMap::new(),
            provider_probe_cache: librefang_kernel::provider_health::ProbeCache::new(),
            provider_test_cache: dashmap::DashMap::new(),
            webhook_store: crate::webhook_store::WebhookStore::load(
                home_dir.join("data").join("webhooks.json"),
            ),
            active_sessions: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
            media_drivers: librefang_kernel::media::MediaDriverCache::new(),
            webhook_router: Arc::new(tokio::sync::RwLock::new(Arc::new(axum::Router::new()))),
            api_key_lock: Arc::new(tokio::sync::RwLock::new(String::new())),
            master_key: Default::default(),
            dashboard_auth_enabled: Default::default(),
            user_api_keys: Arc::new(tokio::sync::RwLock::new(Vec::new())),
            config_write_lock: tokio::sync::Mutex::new(()),
            pending_a2a_agents: dashmap::DashMap::new(),
            auth_login_limiter: std::sync::Arc::new(crate::rate_limiter::AuthLoginLimiter::new()),
            gcra_limiter: crate::rate_limiter::create_rate_limiter(0),
            gcra_tokens_per_minute: 1,
            trusted_proxies: Arc::new(crate::client_ip::TrustedProxies::default()),
            trust_forwarded_for: false,
            idempotency_store,
            passkey_store,
            passkey_engine: None,
        });
        (state, tmp)
    }

    /// Reviewer claim (PR #3205 follow-up #8b): a memory ACL denial at
    /// the API layer must emit a `PermissionDenied` audit row, matching
    /// `routes/audit.rs`, `routes/budget.rs`, `routes/authz.rs`, and the
    /// global auth middleware. Without this, a privilege probe against
    /// `/api/memory*` was silently dropped from the chain.
    ///
    /// Anonymous (loopback / no-auth) variant — the row is recorded with
    /// `user_id = None`.
    #[tokio::test(flavor = "multi_thread")]
    async fn auth_denied_emits_audit_row_for_anonymous() {
        let (state, _tmp) = audit_test_app_state();
        let extensions = axum::http::Extensions::new();

        let before = state.kernel.audit().len();
        let (status, _body) = auth_denied(
            &state,
            &extensions,
            "namespace 'kv:secrets' is not readable for the current user",
        );
        assert_eq!(status, StatusCode::FORBIDDEN);

        let entries = state.kernel.audit().recent(8);
        assert!(
            state.kernel.audit().len() > before,
            "auth_denied must append at least one audit entry"
        );
        let last = entries.last().expect("audit log must have a tail entry");
        assert!(matches!(last.action, AuditAction::PermissionDenied));
        assert_eq!(last.outcome, "denied");
        assert!(
            last.detail.contains("anonymous"),
            "anonymous detail should mark the caller: got {:?}",
            last.detail
        );
        assert!(
            last.detail.contains("kv:secrets"),
            "detail should carry the rejected namespace reason: got {:?}",
            last.detail
        );
        assert!(
            last.user_id.is_none(),
            "anonymous denial must not attribute a user_id"
        );
        assert_eq!(last.channel.as_deref(), Some("api"));
    }

    /// Authenticated-but-denied variant — the row carries the attributed
    /// `user_id` so an admin can see *who* tried to read what.
    #[tokio::test(flavor = "multi_thread")]
    async fn auth_denied_emits_audit_row_for_authenticated_user() {
        use crate::middleware::AuthenticatedApiUser;
        use crate::middleware::UserRole;
        use librefang_types::agent::UserId;

        let (state, _tmp) = audit_test_app_state();
        let mut extensions = axum::http::Extensions::new();
        let user_id = UserId::from_name("alice");
        extensions.insert(AuthenticatedApiUser {
            name: "alice".to_string(),
            role: UserRole::User,
            user_id,
        });

        let (status, _body) = auth_denied(&state, &extensions, "kv:secrets not readable");
        assert_eq!(status, StatusCode::FORBIDDEN);

        let last = state
            .kernel
            .audit()
            .recent(4)
            .into_iter()
            .last()
            .expect("audit must have a tail entry");
        assert!(matches!(last.action, AuditAction::PermissionDenied));
        assert_eq!(last.user_id, Some(user_id));
        assert!(
            last.detail.contains("alice"),
            "authenticated detail should name the user: got {:?}",
            last.detail
        );
    }
}
