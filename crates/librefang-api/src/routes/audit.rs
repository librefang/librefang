//! RBAC M5 — admin-only audit query and export endpoints.
//!
//! All audit endpoints are deliberately gated to `UserRole::Admin+` with an actual credential because audit access leaks sensitive identity / action data — the role check happens in-handler (the global auth middleware only enforces "is this a recognised token", not "may this caller see audit").
//!
//! Filtering is performed against the complete retained in-memory window.
//! When SQLite contains an older prefix evicted by the memory soft cap,
//! query responses and export headers disclose that the visible history is
//! truncated. No filter value is interpolated into SQL.

use super::AppState;
use crate::middleware::{AuthenticatedApiUser, TrustedNoAuthCaller, UserRole};
use crate::types::ApiErrorResponse;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use librefang_kernel::audit::AuditEntry;
use librefang_types::agent::UserId;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;

/// Build admin-gated audit query / export routes.
pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/audit/query", axum::routing::get(audit_query))
        .route("/audit/export", axum::routing::get(audit_export))
        .route("/audit/recent", axum::routing::get(audit_recent))
        .route("/audit/verify", axum::routing::get(audit_verify))
}

/// Filter parameters shared by `/api/audit/query` and `/api/audit/export`.
///
/// Every filter is optional — an empty query string returns the most
/// recent rows. `from` / `to` accept RFC-3339 timestamps; both the entry
/// timestamp and the bounds are parsed to `DateTime<Utc>` and compared as
/// instants, so `Z` and `+00:00` (and any other valid offset) round-trip
/// equivalently.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct AuditFilter {
    pub user: Option<String>,
    pub action: Option<String>,
    pub agent: Option<String>,
    pub channel: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub limit: Option<u32>,
}

/// Pre-parsed time bounds for the filter pass. Computed once per request
/// in the handler and passed to [`apply_filter`] so we don't re-parse
/// `from` / `to` for every entry in the in-memory pool.
type TimeBounds = (Option<DateTime<Utc>>, Option<DateTime<Utc>>);

/// Parse `from` / `to` strings as RFC-3339 instants. Returns an `Err`
/// with a human-readable message if either side is malformed — the
/// handler turns that into a 400 instead of silently dropping rows the
/// way the previous lexicographic-string comparison did when offsets
/// disagreed (`Z` vs `+00:00` collated differently).
fn parse_time_bounds(filter: &AuditFilter) -> Result<TimeBounds, String> {
    fn parse(label: &str, s: &str) -> Result<DateTime<Utc>, String> {
        DateTime::parse_from_rfc3339(s)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|e| format!("invalid RFC-3339 timestamp for `{label}` ({s:?}): {e}"))
    }
    let from = filter
        .from
        .as_deref()
        .map(|s| parse("from", s))
        .transpose()?;
    let to = filter.to.as_deref().map(|s| parse("to", s)).transpose()?;
    Ok((from, to))
}

/// Default cap on result-set size — matches `/api/audit/recent` and keeps
/// JSON responses below the dashboard's 1MB axum body limit even when
/// every detail string is large.
const DEFAULT_AUDIT_QUERY_LIMIT: u32 = 200;
const MAX_AUDIT_QUERY_LIMIT: u32 = 5000;

/// Reject the request unless the caller is an authenticated `Admin`+.
///
/// **Anonymous callers are rejected outright.**
/// For trusted loopback / `LIBREFANG_ALLOW_NO_AUTH=1` requests, the middleware injects both a synthetic Owner and a `TrustedNoAuthCaller` marker.
/// Low-value endpoints accept that compatibility identity, but the hash-chained audit log carries every past attribution and detail string and is too sensitive for that blanket trust — a co-resident process at `127.0.0.1` would otherwise be able to exfiltrate the entire chain.
/// Operators that want audit access in a no-auth deployment must configure at least one user with an admin api_key.
///
/// Returns `Some(response)` when the request should be aborted with 403.
///
/// Also gates `GET /api/logs/stream` (`routes/logs.rs`), which streams the same ledger rows.
pub(crate) fn require_admin(
    state: &AppState,
    api_user: Option<&AuthenticatedApiUser>,
    trusted_no_auth: bool,
) -> Option<Response> {
    if trusted_no_auth {
        state.kernel.audit().record_with_context(
            "system",
            librefang_kernel::audit::AuditAction::PermissionDenied,
            "audit endpoint denied for trusted no-auth caller",
            "denied",
            None,
            Some("api".to_string()),
        );
        return Some(
            ApiErrorResponse::forbidden("Admin credential required for audit access")
                .into_response(),
        );
    }
    match api_user {
        Some(u) if u.role >= UserRole::Admin => None,
        Some(u) => {
            // Authenticated but under-privileged — record with attribution.
            state.kernel.audit().record_with_context(
                "system",
                librefang_kernel::audit::AuditAction::PermissionDenied,
                format!("audit endpoint denied for role {}", u.role),
                "denied",
                Some(u.user_id),
                Some("api".to_string()),
            );
            Some(
                ApiErrorResponse::forbidden("Admin role required for audit access").into_response(),
            )
        }
        None => {
            // Anonymous (loopback / no-auth mode) — record without attribution.
            state.kernel.audit().record_with_context(
                "system",
                librefang_kernel::audit::AuditAction::PermissionDenied,
                "audit endpoint denied for anonymous caller",
                "denied",
                None,
                Some("api".to_string()),
            );
            Some(
                ApiErrorResponse::forbidden(
                    "Authenticated Admin role required for audit access (configure an admin api_key)",
                )
                .into_response(),
            )
        }
    }
}

/// In-memory filter pass.
///
/// We pull entries from `AuditLog::recent(MAX)` and filter in Rust rather
/// than rebuilding a parameterised SQL `WHERE` against `audit_entries`,
/// for two reasons:
///   1. The audit log is bounded by retention (`/api/audit/prune`) so
///      the in-memory copy is small in practice.
///   2. `AuditLog` already enforces hash-chain consistency on read —
///      bypassing that and going straight to the table would skip
///      verification on the very rows we are returning.
///
/// SQL injection surface is zero because we never build SQL from user
/// input here. `rusqlite::params!` is used in `librefang-memory` for
/// the DB-backed paths.
fn apply_filter(
    entry: &AuditEntry,
    f: &AuditFilter,
    bounds: TimeBounds,
    derived_user_id: Option<&str>,
) -> bool {
    if let Some(ref u) = f.user {
        let uid_str = entry.user_id.map(|u| u.to_string()).unwrap_or_default();
        if uid_str != *u && derived_user_id != Some(uid_str.as_str()) {
            return false;
        }
    }
    if let Some(ref a) = f.action {
        if !entry.action.to_string().eq_ignore_ascii_case(a) {
            return false;
        }
    }
    if let Some(ref a) = f.agent {
        if entry.agent_id != *a {
            return false;
        }
    }
    if let Some(ref ch) = f.channel {
        if entry.channel.as_deref() != Some(ch.as_str()) {
            return false;
        }
    }
    let (from_dt, to_dt) = bounds;
    if from_dt.is_some() || to_dt.is_some() {
        // Entry timestamps come from `Utc::now().to_rfc3339()` so this
        // parse should never fail on entries we wrote ourselves; a row
        // we cannot parse is treated as outside any explicit range so
        // operators don't get garbage matches when corruption is the
        // real story.
        let entry_dt = match DateTime::parse_from_rfc3339(&entry.timestamp) {
            Ok(dt) => dt.with_timezone(&Utc),
            Err(_) => return false,
        };
        if let Some(from) = from_dt {
            if entry_dt < from {
                return false;
            }
        }
        if let Some(to) = to_dt {
            if entry_dt > to {
                return false;
            }
        }
    }
    true
}

/// Resolve the optional user-name form once per request instead of once
/// per audit entry. UUID input continues to match directly in
/// [`apply_filter`]; deriving a second UUID here is harmless and keeps the
/// filter representation uniform.
fn derived_filter_user_id(filter: &AuditFilter) -> Option<String> {
    filter
        .user
        .as_deref()
        .map(UserId::from_name)
        .map(|id| id.to_string())
}

/// GET /api/audit/query — admin-only filtered audit log.
#[utoipa::path(
    get,
    path = "/api/audit/query",
    tag = "system",
    params(
        ("user" = Option<String>, Query, description = "Filter by user id (UUID) or name"),
        ("action" = Option<String>, Query, description = "Filter by AuditAction variant name (case-insensitive)"),
        ("agent" = Option<String>, Query, description = "Filter by agent id"),
        ("channel" = Option<String>, Query, description = "Filter by channel (telegram, api, …)"),
        ("from" = Option<String>, Query, description = "ISO-8601 lower bound (inclusive)"),
        ("to" = Option<String>, Query, description = "ISO-8601 upper bound (inclusive)"),
        ("limit" = Option<u32>, Query, description = "Max rows (default 200, hard cap 5000)"),
    ),
    responses((status = 200, description = "Filtered audit log entries", body = crate::types::JsonObject))
)]
pub async fn audit_query(
    State(state): State<Arc<AppState>>,
    Query(filter): Query<AuditFilter>,
    api_user: Option<axum::Extension<AuthenticatedApiUser>>,
    trusted_no_auth: Option<axum::Extension<TrustedNoAuthCaller>>,
) -> Response {
    let api_user_ref = api_user.as_ref().map(|e| &e.0);
    if let Some(deny) = require_admin(&state, api_user_ref, trusted_no_auth.is_some()) {
        return deny;
    }

    let bounds = match parse_time_bounds(&filter) {
        Ok(b) => b,
        Err(msg) => return ApiErrorResponse::bad_request(msg).into_response(),
    };

    let limit = filter
        .limit
        .unwrap_or(DEFAULT_AUDIT_QUERY_LIMIT)
        .clamp(1, MAX_AUDIT_QUERY_LIMIT);

    // Scan the complete retained chain before applying filters. A fixed
    // look-back window silently omitted older matches while presenting the
    // response as complete. Audit retention already bounds this collection.
    let audit = state.kernel.audit();
    let (pool, persisted_len) = audit.retained_snapshot();
    let history_truncated = persisted_len > pool.len();
    let derived_user_id = derived_filter_user_id(&filter);

    let mut filtered: Vec<&AuditEntry> = pool
        .iter()
        .filter(|e| apply_filter(e, &filter, bounds, derived_user_id.as_deref()))
        .collect();
    // `recent` returns oldest-first within the slice; reverse for newest-first.
    filtered.reverse();
    let total = filtered.len();
    filtered.truncate(limit as usize);

    let items: Vec<serde_json::Value> = filtered
        .iter()
        .map(|e| {
            serde_json::json!({
                "seq": e.seq,
                "timestamp": e.timestamp,
                "agent_id": e.agent_id,
                "action": e.action.to_string(),
                "detail": e.detail,
                "outcome": e.outcome,
                "user_id": e.user_id.map(|u| u.to_string()),
                "channel": e.channel,
                "hash": e.hash,
            })
        })
        .collect();

    Json(serde_json::json!({
        "items": items,
        "total": total,
        "offset": 0,
        "limit": limit,
        "history_truncated": history_truncated,
    }))
    .into_response()
}

/// GET /api/audit/export — same filters as `/audit/query`, streamed.
///
/// `format` defaults to JSON. CSV emits a fixed header row and escapes
/// every cell with the standard "double-the-quote-and-wrap" rules so
/// detail strings containing commas / newlines / quotes round-trip
/// safely through Excel and the standard `csv` Rust crate.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ExportFormat {
    pub format: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/audit/export",
    tag = "system",
    params(
        ("format" = Option<String>, Query, description = "json (default) or csv"),
        ("user" = Option<String>, Query, description = "Filter by user id"),
        ("action" = Option<String>, Query, description = "Filter by AuditAction variant"),
        ("agent" = Option<String>, Query, description = "Filter by agent id"),
        ("channel" = Option<String>, Query, description = "Filter by channel"),
        ("from" = Option<String>, Query, description = "ISO-8601 lower bound"),
        ("to" = Option<String>, Query, description = "ISO-8601 upper bound"),
        ("limit" = Option<u32>, Query, description = "Max rows (default 5000, hard cap 50000)"),
    ),
    responses((status = 200, description = "Audit export (JSON or CSV)", body = String))
)]
pub async fn audit_export(
    State(state): State<Arc<AppState>>,
    Query(filter): Query<AuditFilter>,
    Query(fmt): Query<ExportFormat>,
    api_user: Option<axum::Extension<AuthenticatedApiUser>>,
    trusted_no_auth: Option<axum::Extension<TrustedNoAuthCaller>>,
) -> Response {
    let api_user_ref = api_user.as_ref().map(|e| &e.0);
    if let Some(deny) = require_admin(&state, api_user_ref, trusted_no_auth.is_some()) {
        return deny;
    }

    let bounds = match parse_time_bounds(&filter) {
        Ok(b) => b,
        Err(msg) => return ApiErrorResponse::bad_request(msg).into_response(),
    };

    // Export tolerates a higher row cap than `/query` because the result
    // is chunked over the wire (note: the body is still materialised in
    // memory before streaming — see `stream_json` / `stream_csv`).
    const EXPORT_DEFAULT: u32 = 5_000;
    const EXPORT_MAX: u32 = 50_000;
    let limit = filter.limit.unwrap_or(EXPORT_DEFAULT).clamp(1, EXPORT_MAX);

    let audit = state.kernel.audit();
    let (pool, persisted_len) = audit.retained_snapshot();
    let history_truncated = persisted_len > pool.len();
    let derived_user_id = derived_filter_user_id(&filter);
    let mut filtered: Vec<AuditEntry> = pool
        .into_iter()
        .filter(|e| apply_filter(e, &filter, bounds, derived_user_id.as_deref()))
        .collect();
    filtered.reverse();
    filtered.truncate(limit as usize);

    match fmt.format.as_deref().unwrap_or("json") {
        "csv" => stream_csv(filtered, history_truncated),
        "json" => stream_json(filtered, history_truncated),
        other => {
            ApiErrorResponse::bad_request(format!("Unsupported format: {other}")).into_response()
        }
    }
}

/// Stream JSON array as a chunked body. Each entry is encoded
/// independently and joined with `,` so we never hold the full Vec<Value>
/// in a single serde_json buffer at once.
fn stream_json(entries: Vec<AuditEntry>, history_truncated: bool) -> Response {
    use futures::stream;

    // Pre-build the chunks. The body remains chunked over the wire — the
    // browser / client receives the array progressively — but we don't
    // need a generator runtime since the full filtered set was already
    // materialised by `audit_export`. This keeps the stream tiny in
    // dependencies and avoids pulling `async-stream` into the workspace.
    let mut chunks: Vec<Result<Vec<u8>, std::io::Error>> = Vec::with_capacity(entries.len() + 2);
    chunks.push(Ok(b"[".to_vec()));
    let mut first = true;
    for e in entries {
        let value = serde_json::json!({
            "seq": e.seq,
            "timestamp": e.timestamp,
            "agent_id": e.agent_id,
            "action": e.action.to_string(),
            "detail": e.detail,
            "outcome": e.outcome,
            "user_id": e.user_id.map(|u| u.to_string()),
            "channel": e.channel,
            "hash": e.hash,
            "prev_hash": e.prev_hash,
        });
        let mut buf = Vec::with_capacity(256);
        if !first {
            buf.push(b',');
        }
        first = false;
        // `serde_json::to_writer` into a `Vec<u8>` is infallible —
        // the only error path is the underlying `io::Write`, and
        // `Vec<u8>::write_all` never fails. Pre-fix this was
        // `let _ = …` which silently swallowed the (theoretical)
        // error and produced an output chunk containing only `,`,
        // making the whole document invalid JSON
        // (`[ , {...}, , {...} ]`). The invariant matters because
        // a future refactor that swaps the writer for a real
        // `tokio::io::AsyncWrite` (S3 streaming, gzip pipe, …)
        // would silently corrupt every export. The `.expect` makes
        // the invariant load-bearing — any future writer-swap that
        // CAN fail is forced to handle the error rather than
        // inheriting the silent-corruption behaviour.
        // (audit: audit-export-malformed-json)
        serde_json::to_writer(&mut buf, &value)
            .expect("serializing serde_json::Value into Vec<u8> is infallible");
        chunks.push(Ok(buf));
    }
    chunks.push(Ok(b"]".to_vec()));

    let body_stream = stream::iter(chunks);
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/json")
        .header("content-disposition", "attachment; filename=\"audit.json\"")
        .header(
            "x-librefang-audit-history-truncated",
            if history_truncated { "true" } else { "false" },
        )
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| {
            ApiErrorResponse::internal("Failed to build streaming response").into_response()
        })
}

/// Emit CSV with a fixed schema: `seq,timestamp,agent_id,action,detail,outcome,user_id,channel,hash,prev_hash`.
/// Header row is first; every cell is wrapped in `"…"` if it contains a
/// comma, quote, CR, or LF (RFC 4180). Existing quotes inside a cell are
/// doubled. This pins the format so downstream parsers (Excel, csv-rs,
/// pandas) all parse the export identically.
pub(crate) fn stream_csv(entries: Vec<AuditEntry>, history_truncated: bool) -> Response {
    use futures::stream;

    let mut chunks: Vec<Result<Vec<u8>, std::io::Error>> = Vec::with_capacity(entries.len() + 1);
    chunks.push(Ok(
        b"seq,timestamp,agent_id,action,detail,outcome,user_id,channel,hash,prev_hash\n".to_vec(),
    ));
    for e in entries {
        // `prev_hash` is appended as the last column so a downstream
        // verifier can replay the SHA-256 chain off the dump alone (see
        // `librefang-runtime::audit::compute_hash`). Without it, the
        // export is unverifiable — the whole point of the hash chain.
        let line = format!(
            "{},{},{},{},{},{},{},{},{},{}\n",
            e.seq,
            csv_escape(&e.timestamp),
            csv_escape(&e.agent_id),
            csv_escape(&e.action.to_string()),
            csv_escape(&e.detail),
            csv_escape(&e.outcome),
            csv_escape(&e.user_id.map(|u| u.to_string()).unwrap_or_default()),
            csv_escape(e.channel.as_deref().unwrap_or("")),
            csv_escape(&e.hash),
            csv_escape(&e.prev_hash),
        );
        chunks.push(Ok(line.into_bytes()));
    }
    let body_stream = stream::iter(chunks);
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/csv; charset=utf-8")
        .header("content-disposition", "attachment; filename=\"audit.csv\"")
        .header(
            "x-librefang-audit-history-truncated",
            if history_truncated { "true" } else { "false" },
        )
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| {
            ApiErrorResponse::internal("Failed to build streaming response").into_response()
        })
}

/// RFC 4180 cell escaping. A cell is wrapped in double quotes when it
/// contains any of `, " \r \n` and any embedded `"` is doubled. Cells
/// without those characters are emitted verbatim.
///
/// Additionally, cells whose first character is one of `=`, `+`, `-`, `@`,
/// TAB, or CR are prefixed with a single quote `'` *inside* the quoted
/// value to neutralise CSV-formula injection (CWE-1236). Without this, a
/// username like `=cmd|"calc"!A1` round-trips through Excel/Google Sheets
/// as a live formula. The leading-quote workaround is the OWASP-recommended
/// mitigation; downstream consumers that genuinely need the literal value
/// can strip the leading quote.
fn csv_escape(s: &str) -> String {
    let needs_formula_guard = s
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r'));
    let needs_quoting = needs_formula_guard
        || s.contains(',')
        || s.contains('"')
        || s.contains('\n')
        || s.contains('\r');
    if !needs_quoting {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 3);
    out.push('"');
    if needs_formula_guard {
        // Prepend an apostrophe inside the quoted value: spreadsheet apps
        // strip the leading apostrophe on display but treat the cell as
        // text rather than a formula.
        out.push('\'');
    }
    for ch in s.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// Audit endpoints (moved from system.rs as part of #3749 system split)
// ---------------------------------------------------------------------------

/// GET /api/audit/recent — Get recent audit log entries.
#[utoipa::path(
    get,
    path = "/api/audit/recent",
    tag = "system",
    params(
        ("n" = Option<usize>, Query, description = "Number of recent entries (maximum 1000)"),
    ),
    responses((status = 200, description = "Recent audit entries", body = Vec<serde_json::Value>))
)]
pub async fn audit_recent(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<AuthenticatedApiUser>>,
    trusted_no_auth: Option<axum::Extension<TrustedNoAuthCaller>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if let Some(deny) = require_admin(
        &state,
        api_user.as_ref().map(|e| &e.0),
        trusted_no_auth.is_some(),
    ) {
        return deny;
    }
    let n: usize = params
        .get("n")
        .and_then(|v| v.parse().ok())
        .unwrap_or(50)
        .min(1000); // Cap at 1000

    let entries = state.kernel.audit().recent(n);
    let tip = state.kernel.audit().tip_hash();

    let items: Vec<serde_json::Value> = entries
        .iter()
        .map(|e| {
            serde_json::json!({
                "seq": e.seq,
                "timestamp": e.timestamp,
                "agent_id": e.agent_id,
                "action": e.action.to_string(),
                "detail": e.detail,
                "outcome": e.outcome,
                "hash": e.hash,
            })
        })
        .collect();

    let total = state.kernel.audit().len();
    Json(serde_json::json!({
        "items": items,
        "total": total,
        "offset": 0,
        "limit": n,
        "tip_hash": tip,
    }))
    .into_response()
}

/// GET /api/audit/verify — Verify the audit chain integrity.
#[utoipa::path(get, path = "/api/audit/verify", tag = "system", responses((status = 200, description = "Audit verification result", body = crate::types::JsonObject)))]
pub async fn audit_verify(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<AuthenticatedApiUser>>,
    trusted_no_auth: Option<axum::Extension<TrustedNoAuthCaller>>,
) -> Response {
    if let Some(deny) = require_admin(
        &state,
        api_user.as_ref().map(|e| &e.0),
        trusted_no_auth.is_some(),
    ) {
        return deny;
    }
    let audit = state.kernel.audit();
    let entry_count = audit.len();
    // External tip-anchor surfacing (see SECURITY.md "Audit"). When
    // anchor_path() is None the chain is self-consistent only — the UI
    // shows "anchor: none" rather than misleading "anchor: ok".
    let anchor_path = audit
        .anchor_path()
        .map(|p| p.to_string_lossy().into_owned());
    let anchor_enabled = anchor_path.is_some();
    match audit.verify_integrity() {
        Ok(()) => {
            let mut body = serde_json::json!({
                "valid": true,
                "entries": entry_count,
                "tip_hash": audit.tip_hash(),
                "anchor_enabled": anchor_enabled,
                "anchor_path": anchor_path,
                // verify_integrity() already reconciles the anchor file
                // against the in-DB tip; reaching this branch means
                // either no anchor is configured or it matched.
                "anchor_status": if anchor_enabled { "ok" } else { "none" },
            });
            if entry_count == 0 {
                // SECURITY: Warn that an empty audit log has no forensic value
                body["warning"] = serde_json::Value::String(
                    "Audit log is empty — no events have been recorded yet".to_string(),
                );
            }
            Json(body).into_response()
        }
        Err(msg) => {
            // verify_integrity() does not distinguish a broken chain from an
            // anchor mismatch. Report a neutral error state rather than
            // asserting that the anchor diverged when the chain itself may
            // be the failure.
            let anchor_status = if anchor_enabled { "error" } else { "none" };
            Json(serde_json::json!({
                "valid": false,
                "error": msg,
                "entries": entry_count,
                "anchor_enabled": anchor_enabled,
                "anchor_path": anchor_path,
                "anchor_status": anchor_status,
            }))
            .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use librefang_kernel::audit::{AuditAction, AuditEntry};

    fn entry(
        seq: u64,
        agent: &str,
        action: AuditAction,
        detail: &str,
        user: Option<UserId>,
        channel: Option<&str>,
    ) -> AuditEntry {
        AuditEntry {
            seq,
            timestamp: format!("2026-04-26T00:00:{:02}+00:00", seq.min(59)),
            agent_id: agent.to_string(),
            action,
            detail: detail.to_string(),
            outcome: "ok".to_string(),
            user_id: user,
            channel: channel.map(String::from),
            prev_hash: "0".repeat(64),
            hash: "f".repeat(64),
        }
    }

    fn no_bounds() -> TimeBounds {
        (None, None)
    }

    fn filter_matches(entry: &AuditEntry, filter: &AuditFilter, bounds: TimeBounds) -> bool {
        let derived_user_id = derived_filter_user_id(filter);
        apply_filter(entry, filter, bounds, derived_user_id.as_deref())
    }

    #[test]
    fn test_filter_by_user_uuid_and_name() {
        let alice = UserId::from_name("Alice");
        let e = entry(
            0,
            "agent-1",
            AuditAction::ToolInvoke,
            "x",
            Some(alice),
            Some("api"),
        );

        // UUID match
        let f = AuditFilter {
            user: Some(alice.to_string()),
            ..Default::default()
        };
        assert!(filter_matches(&e, &f, no_bounds()));

        // Name match (re-derived via UserId::from_name)
        let f = AuditFilter {
            user: Some("Alice".to_string()),
            ..Default::default()
        };
        assert!(filter_matches(&e, &f, no_bounds()));

        // Different name must NOT match
        let f = AuditFilter {
            user: Some("Bob".to_string()),
            ..Default::default()
        };
        assert!(!filter_matches(&e, &f, no_bounds()));
    }

    #[test]
    fn test_filter_by_action_case_insensitive() {
        let e = entry(0, "agent-1", AuditAction::PermissionDenied, "x", None, None);
        let f = AuditFilter {
            action: Some("permissiondenied".to_string()),
            ..Default::default()
        };
        assert!(filter_matches(&e, &f, no_bounds()));
        let f = AuditFilter {
            action: Some("ToolInvoke".to_string()),
            ..Default::default()
        };
        assert!(!filter_matches(&e, &f, no_bounds()));
    }

    #[test]
    fn test_filter_by_agent_channel_and_time_range() {
        let e = entry(
            5,
            "agent-7",
            AuditAction::ToolInvoke,
            "x",
            None,
            Some("telegram"),
        );

        // Agent + channel positive
        let f = AuditFilter {
            agent: Some("agent-7".to_string()),
            channel: Some("telegram".to_string()),
            ..Default::default()
        };
        assert!(filter_matches(&e, &f, no_bounds()));

        // Agent mismatch
        let f = AuditFilter {
            agent: Some("agent-9".to_string()),
            ..Default::default()
        };
        assert!(!filter_matches(&e, &f, no_bounds()));

        // Time range — `from` is inclusive, compared as parsed instants.
        let f = AuditFilter {
            from: Some("2026-04-26T00:00:00+00:00".to_string()),
            to: Some("2026-04-26T00:00:10+00:00".to_string()),
            ..Default::default()
        };
        let bounds = parse_time_bounds(&f).expect("valid RFC-3339");
        assert!(filter_matches(&e, &f, bounds));
        let f = AuditFilter {
            from: Some("2027-01-01T00:00:00+00:00".to_string()),
            ..Default::default()
        };
        let bounds = parse_time_bounds(&f).expect("valid RFC-3339");
        assert!(!filter_matches(&e, &f, bounds));
    }

    #[test]
    fn test_time_range_normalises_z_and_offset_suffix() {
        // Regression: lexicographic compare of RFC-3339 strings classifies
        // `Z` (0x5A) as greater than `+00:00` (0x2B), so an operator that
        // pasted `from=…T00:00:05Z` would silently miss entries written
        // with the `+00:00` offset that chrono emits. Parsed-instant
        // compare must treat both as the same wall-clock moment.
        let e = entry(
            5, // → "2026-04-26T00:00:05+00:00"
            "agent-7",
            AuditAction::ToolInvoke,
            "x",
            None,
            None,
        );
        // Bound exactly equal to the entry's instant, expressed with `Z`.
        let f = AuditFilter {
            from: Some("2026-04-26T00:00:05Z".to_string()),
            to: Some("2026-04-26T00:00:05Z".to_string()),
            ..Default::default()
        };
        let bounds = parse_time_bounds(&f).expect("Z-suffixed RFC-3339 must parse");
        assert!(
            filter_matches(&e, &f, bounds),
            "Z-suffixed bound equal to entry instant must include the entry"
        );
    }

    #[test]
    fn test_parse_time_bounds_rejects_garbage() {
        let f = AuditFilter {
            from: Some("not a date".to_string()),
            ..Default::default()
        };
        assert!(parse_time_bounds(&f).is_err());
    }

    #[test]
    fn test_csv_escape_pins_format() {
        // Plain — verbatim.
        assert_eq!(csv_escape("hello"), "hello");
        // Comma — wrapped.
        assert_eq!(csv_escape("a,b"), "\"a,b\"");
        // Embedded quote — doubled and wrapped.
        assert_eq!(csv_escape("He said \"hi\""), "\"He said \"\"hi\"\"\"");
        // Newline — wrapped.
        assert_eq!(csv_escape("line1\nline2"), "\"line1\nline2\"");
    }

    #[test]
    fn test_csv_escape_neutralises_formula_injection() {
        // CWE-1236: a cell whose first character is =, +, -, @, TAB, or CR
        // is interpreted as a formula by Excel and Google Sheets. The
        // OWASP-recommended mitigation is to prepend an apostrophe inside
        // a quoted cell — the spreadsheet strips the apostrophe on display
        // but treats the value as text.
        assert_eq!(csv_escape("=cmd|\"calc\"!A1"), "\"'=cmd|\"\"calc\"\"!A1\"");
        assert_eq!(csv_escape("=SUM(A1:A2)"), "\"'=SUM(A1:A2)\"");
        assert_eq!(csv_escape("+1234567890"), "\"'+1234567890\"");
        assert_eq!(csv_escape("-1+1"), "\"'-1+1\"");
        assert_eq!(csv_escape("@SUM(1,1)"), "\"'@SUM(1,1)\"");
        assert_eq!(csv_escape("\thidden"), "\"'\thidden\"");
        // Inner-position formula sentinels are NOT prefixed (only first char).
        assert_eq!(csv_escape("a=b"), "a=b");
        assert_eq!(csv_escape("foo+bar"), "foo+bar");
    }

    /// Drain a streaming `Response` body to a UTF-8 `String`. Used by the
    /// export-roundtrip tests below — `Body::from_stream` doesn't expose a
    /// sync `to_bytes`, so we go through `http_body_util::BodyExt::collect`.
    async fn body_to_string(resp: Response) -> String {
        use http_body_util::BodyExt;
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("collect streaming body")
            .to_bytes();
        String::from_utf8(bytes.to_vec()).expect("UTF-8")
    }

    /// JSON export must include `prev_hash` for every entry. Without it,
    /// Regression for audit `audit-export-malformed-json` — stream
    /// `stream_json` through `serde_json::from_slice::<Vec<Value>>`
    /// on every multi-entry export and confirm the result parses.
    /// Pre-fix, `let _ = serde_json::to_writer` would emit a chunk
    /// containing only `,` on a write error, producing
    /// `[ , {...}, , {...} ]` (invalid JSON). The `expect()`
    /// upgrade pins that invariant; this test pins the EXTERNAL
    /// contract (every export is parseable as a JSON array of
    /// objects with the expected fields) so a future
    /// writer-swap regression that re-introduces silent corruption
    /// fails here.
    #[tokio::test]
    async fn test_stream_json_multi_entry_is_well_formed() {
        let mut entries = Vec::new();
        for i in 1..=5u64 {
            let mut e = entry(
                i,
                "agent-1",
                AuditAction::ToolInvoke,
                &format!("detail-{i}"),
                None,
                None,
            );
            // Include realistic prev_hash / hash so the per-row
            // payload is not trivially small.
            e.prev_hash = format!("{:0>64}", i.saturating_sub(1));
            e.hash = format!("{:0>64}", i);
            entries.push(e);
        }
        let resp = stream_json(entries, false);
        let body = body_to_string(resp).await;
        // The full document must parse as `Vec<Value>` without any
        // `,,` or trailing-comma artefacts.
        let parsed: Vec<serde_json::Value> = serde_json::from_str(&body)
            .unwrap_or_else(|e| panic!("export must be valid JSON array; got {e}; body={body}"));
        assert_eq!(parsed.len(), 5, "every entry must round-trip");
        for (i, row) in parsed.iter().enumerate() {
            assert!(
                row.is_object(),
                "row {i} must be a JSON object; got {row:?}",
            );
            assert!(row["detail"].is_string());
            assert!(row["hash"].is_string());
        }
    }

    /// a downstream verifier can't replay the SHA-256 chain off the dump
    /// — defeating the integrity guarantee the chain exists for.
    #[tokio::test]
    async fn test_stream_json_includes_prev_hash() {
        let mut e = entry(7, "agent-1", AuditAction::ToolInvoke, "x", None, None);
        e.prev_hash = "a".repeat(64);
        e.hash = "b".repeat(64);

        let resp = stream_json(vec![e], false);
        let body = body_to_string(resp).await;
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("valid JSON array");
        let first = &parsed[0];
        assert_eq!(
            first["prev_hash"],
            serde_json::Value::String("a".repeat(64)),
            "prev_hash must round-trip on the JSON export so verifiers can replay the chain"
        );
        assert_eq!(first["hash"], serde_json::Value::String("b".repeat(64)));
    }

    /// CSV export must carry `prev_hash` as the last column. The header
    /// row schema is part of the public download contract — pin both the
    /// header and the per-row value here.
    #[tokio::test]
    async fn test_stream_csv_includes_prev_hash_column() {
        let mut e = entry(7, "agent-1", AuditAction::ToolInvoke, "x", None, None);
        e.prev_hash = "a".repeat(64);
        e.hash = "b".repeat(64);

        let resp = stream_csv(vec![e], false);
        let body = body_to_string(resp).await;
        let mut lines = body.lines();
        let header = lines.next().unwrap_or("");
        assert_eq!(
            header, "seq,timestamp,agent_id,action,detail,outcome,user_id,channel,hash,prev_hash",
            "CSV header must end with `prev_hash` so the chain is verifiable"
        );
        let row = lines.next().unwrap_or("");
        assert!(
            row.ends_with(&format!(",{},{}", "b".repeat(64), "a".repeat(64))),
            "CSV row must end with `…,hash,prev_hash`; got {row:?}"
        );
    }

    #[test]
    fn audit_exports_disclose_incomplete_in_memory_history() {
        for response in [stream_json(Vec::new(), true), stream_csv(Vec::new(), true)] {
            assert_eq!(
                response
                    .headers()
                    .get("x-librefang-audit-history-truncated")
                    .and_then(|value| value.to_str().ok()),
                Some("true")
            );
        }
    }

    #[test]
    fn test_filter_does_not_match_via_sql_injection_attempt() {
        // The filter is a Rust string compare — there is no SQL anywhere
        // in this path. A classic injection probe must just be treated
        // as a literal that fails to match.
        let e = entry(0, "agent-1", AuditAction::ToolInvoke, "x", None, None);
        let f = AuditFilter {
            agent: Some("' OR 1=1 --".to_string()),
            ..Default::default()
        };
        assert!(!filter_matches(&e, &f, no_bounds()));
    }
}
