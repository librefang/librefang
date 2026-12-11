//! WebSocket handler for real-time agent chat.
//!
//! Provides a persistent bidirectional channel between the client
//! and an agent. Messages are exchanged as JSON:
//!
//! Client → Server: `{"type":"message","content":"...","message_id":"..."}` (`message_id` optional)
//! Server → Client: `{"type":"typing","state":"start|tool|stop"}`
//! Server → Client: `{"type":"text_delta","content":"..."}`
//! Server → Client: `{"type":"response","content":"...","input_tokens":N,"output_tokens":N,"iterations":N}`
//! Server → Client: `{"type":"error","content":"...","code":"..."}` (`code` is present for classified agent/LLM failures)
//! Server → Client: `{"type":"agents_updated","agents":[...]}`
//! Server → Client: `{"type":"silent_complete"}` (agent chose NO_REPLY)
//! Server → Client: `{"type":"canvas","canvas_id":"...","html":"...","title":"..."}`
//!
//! When the client supplies a `message_id` on a `message` frame, every terminal frame for that turn (`response`, `silent_complete`, `error`) echoes it back (#6390).
//! Terminal frames can arrive after the client has already started a newer turn on the same socket — post-turn work such as proactive-memory extraction delays them past the next user send — and the echoed id lets the client bind a late frame to the turn that owns it instead of the newest one.

use crate::routes::AppState;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::extract::{ConnectInfo, Path, State, WebSocketUpgrade};
use axum::http::{HeaderMap, Uri};
use axum::response::IntoResponse;
use dashmap::DashMap;
use futures::stream::SplitSink;
use futures::{SinkExt, StreamExt};
use librefang_channels::types::SenderContext;
use librefang_kernel::goal_runner::create_and_start_goal;
use librefang_kernel::kernel_handle::prelude::*;
use librefang_kernel::llm_driver::{StreamEvent, PHASE_RESPONSE_COMPLETE};
use librefang_kernel::llm_errors;
use librefang_kernel::KernelApi;
use librefang_types::agent::{AgentId, ResetScope, SessionId};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};
use url::{Host, Url};

// ---------------------------------------------------------------------------
// Verbose Level
// ---------------------------------------------------------------------------

/// Per-connection tool detail verbosity.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(u8)]
enum VerboseLevel {
    /// Suppress tool details (only tool name + success/fail).
    Off = 0,
    /// Truncated tool details.
    On = 1,
    /// Full tool details (default).
    Full = 2,
}

impl VerboseLevel {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Off,
            1 => Self::On,
            _ => Self::Full,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Off => Self::On,
            Self::On => Self::Full,
            Self::Full => Self::Off,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Full => "full",
        }
    }
}

// ---------------------------------------------------------------------------
// Connection Tracking
// ---------------------------------------------------------------------------

/// Global connection tracker (DashMap<IpAddr, AtomicUsize>).
pub fn ws_tracker() -> &'static DashMap<IpAddr, AtomicUsize> {
    static TRACKER: std::sync::OnceLock<DashMap<IpAddr, AtomicUsize>> = std::sync::OnceLock::new();
    TRACKER.get_or_init(DashMap::new)
}

/// RAII guard that decrements the connection count on drop.
pub struct WsConnectionGuard {
    ip: IpAddr,
}

impl Drop for WsConnectionGuard {
    fn drop(&mut self) {
        // Decrement under the read guard, release it, then remove the entry
        // ONLY if the counter is still zero — the predicate runs under the
        // entry's write lock inside `remove_if`. The previous unconditional
        // `remove(&ip)` decided from a STALE read: between `drop(entry)` and
        // `remove`, a concurrent `try_acquire_ws_slot` could take the shard
        // write lock, find the still-present entry, bump it to 1 and hand out
        // a live guard — then the pending `remove` deleted that live
        // connection's entry, leaving it untracked and letting a single IP
        // exceed `max_ws_per_ip`. `remove_if`'s predicate re-checks the count
        // under the write lock, so a concurrent bump-to-1 makes it false and
        // the entry is retained (two racing drops to 0 are still fine: the
        // first deletes, the second finds no entry).
        let hit_zero = match ws_tracker().get(&self.ip) {
            Some(entry) => entry.value().fetch_sub(1, Ordering::Relaxed) <= 1,
            None => false,
        };
        if hit_zero {
            ws_tracker().remove_if(&self.ip, |_, v| v.load(Ordering::Relaxed) == 0);
        }
    }
}

/// Try to acquire a WS connection slot for the given IP.
/// Returns None if the IP has reached `max_ws_per_ip`.
pub fn try_acquire_ws_slot(ip: IpAddr, max_ws_per_ip: usize) -> Option<WsConnectionGuard> {
    let entry = ws_tracker()
        .entry(ip)
        .or_insert_with(|| AtomicUsize::new(0));
    let current = entry.value().fetch_add(1, Ordering::Relaxed);
    if current >= max_ws_per_ip {
        entry.value().fetch_sub(1, Ordering::Relaxed);
        return None;
    }
    Some(WsConnectionGuard { ip })
}

pub fn ws_query_param(uri: &Uri, key: &str) -> Option<String> {
    let query = uri.query()?;
    url::form_urlencoded::parse(query.as_bytes()).find_map(|(param, value)| {
        if param == key {
            Some(value.into_owned())
        } else {
            None
        }
    })
}

/// Extract the auth token from a WebSocket upgrade request.
///
/// SECURITY (#3610, #3963): Accepts EITHER:
///   1. `Authorization: Bearer <token>` header (non-browser clients), OR
///   2. `Sec-WebSocket-Protocol: bearer.<token>` sub-protocol (browser clients;
///      browsers cannot set custom headers on the WS upgrade request).
///
/// The `?token=` query-parameter form was removed in #3610 because query
/// strings appear verbatim in proxy access logs, browser history, and Referer
/// headers, leaking the credential.
///
/// The `uri` parameter is kept for API compatibility but is no longer consulted.
pub fn ws_auth_token(headers: &HeaderMap, _uri: &Uri) -> Option<String> {
    if let Some(token) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(ToOwned::to_owned)
    {
        return Some(token);
    }

    // Sec-WebSocket-Protocol trick (#3963): the dashboard sends
    // `bearer.<token>` as a sub-protocol so the token never appears in URLs,
    // proxy logs, browser history, or Referer headers. Handlers using this
    // path MUST also call `ws_bearer_protocol` and pass the result to
    // `WebSocketUpgrade::protocols(...)` so the server echoes the protocol
    // back; browsers reject the handshake otherwise.
    headers
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.split(',')
                .map(str::trim)
                .find(|p| p.starts_with("bearer."))
                .and_then(|p| p.strip_prefix("bearer."))
                .map(ToOwned::to_owned)
        })
}

/// If the client requested a `bearer.<token>` sub-protocol, return the exact
/// protocol string (with `bearer.` prefix) so the WebSocket upgrade response
/// can echo it back via `WebSocketUpgrade::protocols(...)`. Browsers REJECT
/// WebSocket handshakes whose response does not echo at least one of the
/// requested sub-protocols.
pub fn ws_bearer_protocol(headers: &HeaderMap) -> Option<String> {
    headers
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.split(',')
                .map(str::trim)
                .find(|p| p.starts_with("bearer."))
                .map(ToOwned::to_owned)
        })
}

/// Validates the WebSocket `Origin` header against allowed origins.
///
/// Returns `Ok(())` when any of these hold, in order:
///
/// 1. No `Origin` header at all — a non-browser client (curl, a native app), which cannot be driven cross-site.
/// 2. A loopback origin (`localhost` / `127.0.0.1` / `::1`) on the listen port.
/// 3. The origin names the same **literal IP address and port** as this request's own `Host` header — see `origin_is_self`.
///    A hostname never satisfies this rule, however exactly it matches; hostname and TLS-proxy deployments list their public origin in `cors_origin` instead.
/// 4. `extra_origins` contains `"*"` and `allow_remote` is set.
/// 5. `extra_origins` contains an entry whose scheme, host and port all match the origin.
///
/// Returns `Err(reason)` if an `Origin` is present and none of the above match.
pub fn validate_ws_origin(
    headers: &HeaderMap,
    listen_port: Option<u16>,
    extra_origins: &[String],
    allow_remote: bool,
) -> Result<(), String> {
    let origin = match headers.get("origin") {
        Some(v) => v.to_str().map_err(|_| "Invalid origin header encoding")?,
        None => return Ok(()),
    };

    let parsed = Url::parse(origin).map_err(|_| format!("Invalid origin URL: {origin}"))?;
    let origin_scheme = parsed.scheme();
    let origin_host = parsed
        .host_str()
        .ok_or_else(|| format!("Origin missing host: {origin}"))?;
    let parsed_host = parsed
        .host()
        .ok_or_else(|| format!("Origin missing host: {origin}"))?;
    if origin_scheme != "http" && origin_scheme != "https" {
        return Err(format!("Origin {origin} not in allowed list"));
    }

    let origin_port = parsed
        .port()
        .unwrap_or_else(|| default_port_for_scheme(origin_scheme));

    // Only loopback hosts (localhost / 127.0.0.1 / ::1) on the same port
    // are auto-allowed. Fail closed when listen_port is unknown — otherwise
    // a malformed api_listen would cause us to trust the wrong localhost:port.
    if let Some(lp) = listen_port {
        if origin_port == lp {
            let normalized = normalize_origin_host(origin_host);
            if normalized.eq_ignore_ascii_case("localhost") {
                return Ok(());
            }
        }
    }

    // The daemon's own non-loopback address, reached directly by IP (#7777).
    if origin_is_self(headers, &parsed_host, origin_port, origin_scheme) {
        return Ok(());
    }

    // Wildcard "*" means allow all origins — only permitted when allow_remote is true.
    // NOTE: The scheme check above (http/https only) runs before this wildcard path,
    // so non-http schemes are always rejected regardless of wildcard.
    if allow_remote && extra_origins.iter().any(|o| o == "*") {
        return Ok(());
    }

    for extra in extra_origins {
        let extra_parsed =
            Url::parse(extra).map_err(|_| format!("Invalid extra origin URL: {extra}"))?;
        let extra_scheme = extra_parsed.scheme();
        let extra_host = extra_parsed
            .host_str()
            .ok_or_else(|| format!("Origin missing host in allowed origin: {extra}"))?;
        let extra_port = extra_parsed
            .port()
            .unwrap_or_else(|| default_port_for_scheme(extra_scheme));

        let normalized_extra_host = normalize_origin_host(extra_host);

        if normalized_extra_host.eq_ignore_ascii_case(normalize_origin_host(origin_host))
            && extra_scheme == origin_scheme
            && origin_port == extra_port
        {
            return Ok(());
        }
    }

    Err(format!("Origin {origin} not in allowed list"))
}

fn normalize_origin_host(host: &str) -> &str {
    match host {
        "localhost" | "127.0.0.1" | "::1" | "[::1]" => "localhost",
        _ => host,
    }
}

/// The default port a scheme implies when the URL or `Host` header omits one.
fn default_port_for_scheme(scheme: &str) -> u16 {
    if scheme == "https" {
        443
    } else {
        80
    }
}

/// Whether the `Origin` names the same **literal IP address** and port that this request was itself addressed to.
///
/// This is the rule that lets a daemon on `0.0.0.0:4545`, opened at `http://192.168.1.161:4545`, accept its own dashboard's WebSocket (#7777).
///
/// The implicit allow is restricted to IP literals on purpose, and the restriction is the entire security content of this function.
/// `Host` is not something the daemon asserted — it is derived from whatever URL the page dialled, and the page chooses that URL.
/// So `Host == Origin` on a *hostname* proves only that the page came from a name that currently resolves to this address, which is precisely what DNS rebinding arranges: an attacker serves a page from `attacker.example`, rebinds that name to the daemon's loopback or LAN address, and the browser then sends `Host: attacker.example:4545` beside `Origin: http://attacker.example:4545` with nothing forged.
/// Treating that pair as proof of same-origin would hand any such page a WebSocket and defeat the cross-site hijacking guard from #3731.
///
/// An IP literal has no name in the middle to rebind.
/// For the two sides to match, the page must have been served by whatever answers on that address and port — which, since this request arrived there, is this daemon.
///
/// Deployments reached through a hostname or a TLS-terminating proxy are therefore not covered here and must list their public origin in `cors_origin`.
/// The scheme is not compared, because `Host` carries none and behind a TLS terminator the browser's `https` cannot be reconstructed from the plaintext hop; the origin's scheme only supplies the default port when `Host` omits one.
/// `X-Forwarded-Host` is deliberately ignored — it is attacker-controlled unless the peer is a verified proxy, and this function has no view of the peer.
fn origin_is_self(
    headers: &HeaderMap,
    origin_host: &Host<&str>,
    origin_port: u16,
    origin_scheme: &str,
) -> bool {
    // A hostname origin is never self-evident, so there is nothing to compare against.
    if !matches!(origin_host, Host::Ipv4(_) | Host::Ipv6(_)) {
        return false;
    }

    let Some(host_header) = headers.get("host").and_then(|value| value.to_str().ok()) else {
        return false;
    };

    // `Host` is `host[:port]` with no scheme; borrow the origin's to parse it,
    // which also normalises `192.168.1.5` / `[fd00::1]` the same way the origin
    // was normalised so the comparison is on addresses rather than on spelling.
    let Ok(self_url) = Url::parse(&format!("{origin_scheme}://{host_header}")) else {
        return false;
    };
    let Some(self_host) = self_url.host() else {
        return false;
    };
    if !matches!(self_host, Host::Ipv4(_) | Host::Ipv6(_)) {
        return false;
    }

    let self_port = self_url
        .port()
        .unwrap_or_else(|| default_port_for_scheme(origin_scheme));

    self_host == *origin_host && self_port == origin_port
}

// ---------------------------------------------------------------------------
// Connection Locality Detection
// ---------------------------------------------------------------------------

pub struct ConnectionLocality {
    pub source_ip: IpAddr,
    pub is_loopback: bool,
    pub is_proxied: bool,
    pub forwarded_ip: Option<IpAddr>,
}

impl ConnectionLocality {
    pub fn is_local(&self) -> bool {
        self.is_loopback && !self.is_proxied
    }
}

pub fn detect_connection_locality(addr: &SocketAddr, headers: &HeaderMap) -> ConnectionLocality {
    let source_ip = addr.ip();
    let is_loopback = source_ip.is_loopback();

    let proxy_headers = [
        "x-forwarded-for",
        "x-real-ip",
        "cf-connecting-ip",
        "fly-client-ip",
        "true-client-ip",
    ];

    let is_proxied = proxy_headers.iter().any(|h| headers.contains_key(*h));

    let forwarded_ip = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .and_then(|v| v.trim().parse().ok())
        .or_else(|| {
            headers
                .get("x-real-ip")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse().ok())
        })
        .or_else(|| {
            headers
                .get("cf-connecting-ip")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse().ok())
        });

    debug!(
        source_ip = %source_ip,
        is_loopback,
        is_proxied,
        forwarded_ip = ?forwarded_ip,
        "WS connection locality detected"
    );

    ConnectionLocality {
        source_ip,
        is_loopback,
        is_proxied,
        forwarded_ip,
    }
}

// ---------------------------------------------------------------------------
// WS Upgrade Handler
// ---------------------------------------------------------------------------

/// GET /api/agents/:id/ws — Upgrade to WebSocket for real-time chat.
///
/// SECURITY: Authenticates via `Authorization: Bearer <token>` header only.
/// The `?token=` query-parameter form has been removed (#3610) because query
/// strings appear in proxy access logs and browser history, leaking the token.
pub async fn agent_ws(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    uri: axum::http::Uri,
) -> impl IntoResponse {
    // SECURITY: Authenticate WebSocket upgrades (bypasses HTTP middleware).
    // Single snapshot for the user-key and dashboard flags, so they come from
    // the same hot-reload generation (#3744 review #2). The master credential
    // is read from the live handles instead — those are written from one
    // snapshot by `refresh_master_credential`, so this is still a coherent
    // view, not a mix of generations.
    let auth_snap = librefang_kernel::kernel_handle::ApiAuth::auth_snapshot(state.kernel.as_ref());
    // Master credential comes from the live handles on `AppState`, NOT from a
    // fresh `master_credential(&auth_snap)` (#6613). Resolving it from a
    // snapshot re-runs the env / `vault:` indirection per upgrade, and for a
    // `vault:NAME` value that means constructing a `CredentialVault`, reading
    // the keyring, and AEAD-decrypting the file — twice on this path, since
    // `valid_api_tokens` resolves it again — on a route reachable before any
    // credential has been presented. The handles hold the already-resolved
    // value and are rewritten from one snapshot by
    // `server::refresh_master_credential` on boot, `POST /api/config/reload`,
    // the config-file watcher, and a dashboard credential change, so they are
    // as current as the snapshot without the per-connection cost.
    let master_tokens = state.api_key_lock.read().await.clone();
    let master_hash = state.master_key.hash().await;
    let user_api_keys = crate::server::configured_user_api_keys(&auth_snap);
    let dashboard_auth = crate::server::has_dashboard_credentials(&auth_snap);
    // NOT `!valid_tokens.is_empty()` (#6613): a daemon whose master key is
    // configured only as `api_key_hash` lists no plaintext token, so that test
    // would report "no auth configured" and fall into the loopback bypass
    // below on a daemon that is fully bearer-gated.
    let auth_required = crate::server::master_auth_required(
        &master_tokens,
        &master_hash,
        &user_api_keys,
        dashboard_auth,
    );

    // Mirror middleware: when no auth is configured, only allow loopback
    // unless the operator opted in via LIBREFANG_ALLOW_NO_AUTH=1.
    // SECURITY: Closes openfang #1034 B2 — empty api_key used to permit
    // unauthenticated WS upgrades from any origin.
    if !auth_required {
        let is_loopback = addr.ip().is_loopback();
        let allow_no_auth = std::env::var("LIBREFANG_ALLOW_NO_AUTH")
            .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "on"))
            .unwrap_or(false);
        if !is_loopback && !allow_no_auth {
            warn!(
                ip = %addr.ip(),
                "WebSocket upgrade rejected: no api_key configured and origin is not loopback"
            );
            return axum::http::StatusCode::UNAUTHORIZED.into_response();
        }
    }

    let root_user = || crate::middleware::AuthenticatedApiUser {
        name: "root".to_string(),
        role: crate::middleware::UserRole::Owner,
        user_id: librefang_types::agent::UserId(crate::middleware::ROOT_API_KEY_USER_ID),
    };
    // Mirror the HTTP middleware's no-auth attribution.
    // Uploads created by the local dashboard in this mode are owned by the synthetic root principal, so the WS path must carry the same identity when attaching them.
    let mut authenticated_user = (!auth_required).then(root_user);
    if auth_required {
        // SECURITY (#3610): Loud reject if a client still sends `?token=` in
        // the WS URL. The credential leaks into proxy access logs and browser
        // history; we removed support in #3610 but this fail-closed branch
        // catches stale dashboards / scripted clients that haven't migrated
        // to the `bearer.<token>` sub-protocol or `Authorization` header.
        if ws_query_param(&uri, "token").is_some() {
            warn!(
                ip = %addr.ip(),
                "WebSocket upgrade rejected: ?token= query param removed in #3610 — \
                 use the Sec-WebSocket-Protocol bearer.<token> sub-protocol instead"
            );
            return axum::http::StatusCode::UNAUTHORIZED.into_response();
        }
        let provided_token = ws_auth_token(&headers, &uri);
        let mut session_auth = false;
        let mut user_key_auth = false;
        let mut api_auth = false;
        if let Some(token_str) = provided_token.as_deref() {
            // SECURITY: constant-time comparison against the plaintext
            // composite first (`matches_master_token`, shared with the HTTP
            // middleware and the terminal upgrade), then the master
            // `api_key_hash` (#6613) — same order and rationale as the
            // middleware: a plaintext-configured daemon never pays the hash
            // verify, and a hash-only daemon has an empty composite so the
            // hash is the only match it can make.
            api_auth = crate::server::matches_master_token(&master_tokens, token_str)
                || crate::server::master_hash_matches(&master_hash, token_str).await;
            let mut sessions = state.active_sessions.write().await;
            sessions.retain(|_, st| {
                !crate::password_hash::is_token_expired(
                    st,
                    crate::password_hash::DEFAULT_SESSION_TTL_SECS,
                )
            });
            let session = sessions
                .get(&crate::password_hash::hash_device_token(token_str))
                .cloned();
            session_auth = session.is_some();
            if let Some(session) = session {
                if let (Some(name), Some(role)) = (session.user_name, session.user_role) {
                    authenticated_user = Some(crate::middleware::AuthenticatedApiUser {
                        user_id: librefang_types::agent::UserId::from_name(&name),
                        name,
                        role: crate::middleware::UserRole::from_str_role(&role),
                    });
                }
            }
            drop(sessions);

            // Check per-user API keys. `find_user_api_key` keeps the Argon2id verifies off the async worker; skipped when the master key already matched, since root attribution wins below anyway.
            if !session_auth && !api_auth {
                if let Some(user) =
                    crate::server::find_user_api_key(&user_api_keys, token_str).await
                {
                    user_key_auth = true;
                    authenticated_user = Some(crate::middleware::AuthenticatedApiUser {
                        name: user.name,
                        role: user.role,
                        user_id: user.user_id,
                    });
                }
            }
            if api_auth {
                authenticated_user = Some(root_user());
            }
        }

        if !api_auth && !session_auth && !user_key_auth {
            warn!("WebSocket upgrade rejected: invalid auth");
            return axum::http::StatusCode::UNAUTHORIZED.into_response();
        }
    }

    // SECURITY: Validate the Origin header to prevent cross-site WebSocket
    // hijacking (#3731). validate_ws_origin is defined in this module but was
    // previously never called from the upgrade handler. Non-browser clients
    // (curl, native apps) omit Origin and are allowed through unconditionally.
    {
        let cfg = state.kernel.config_ref();
        let listen_port = cfg
            .api_listen
            .parse::<std::net::SocketAddr>()
            .ok()
            .map(|a| a.port());
        let allow_remote = std::env::var("LIBREFANG_ALLOW_NO_AUTH")
            .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "on"))
            .unwrap_or(false);
        if let Err(reason) =
            validate_ws_origin(&headers, listen_port, &cfg.cors_origin, allow_remote)
        {
            warn!(reason = %reason, "WebSocket upgrade rejected: Origin validation failed");
            return axum::http::StatusCode::FORBIDDEN.into_response();
        }
    }

    // SECURITY: Enforce per-IP WebSocket connection limit.
    //
    // When the daemon sits behind a trusted reverse proxy, the TCP peer
    // is the proxy and every browser collapses onto the same per-IP
    // bucket. Use the configured allowlist to swap the peer for the
    // real client IP from forwarding headers — gated on
    // `trust_forwarded_for` AND a peer match in `trusted_proxies`, so
    // an unproxied direct hit can never spoof. See `client_ip` module.
    //
    // The compiled allowlist + master switch live on `AppState` (built
    // once at boot in `server.rs`) so this upgrade path never re-parses
    // the raw config strings — and never re-emits the malformed-entry
    // warning per upgrade.
    let ip = crate::client_ip::resolve_real_client_ip(
        addr.ip(),
        &headers,
        &state.trusted_proxies,
        state.trust_forwarded_for,
    );
    let max_ws_per_ip = state.kernel.config_ref().rate_limit.max_ws_per_ip;

    let guard = match try_acquire_ws_slot(ip, max_ws_per_ip) {
        Some(g) => g,
        None => {
            warn!(ip = %ip, max_ws_per_ip, "WebSocket rejected: too many connections from IP");
            return axum::http::StatusCode::TOO_MANY_REQUESTS.into_response();
        }
    };

    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return axum::http::StatusCode::BAD_REQUEST.into_response();
        }
    };

    // Verify agent exists.
    // Retry up to 5 times with 200ms backoff to handle a timing race where
    // the client connects before the agent finishes registering (#804).
    {
        let mut found = state.kernel.agent_registry().get(agent_id).is_some();
        if !found {
            for attempt in 1..=4 {
                debug!(
                    agent_id = %id,
                    attempt,
                    "Agent not found yet, retrying in 200ms"
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
                if state.kernel.agent_registry().get(agent_id).is_some() {
                    found = true;
                    break;
                }
            }
        }
        if !found {
            warn!(agent_id = %id, "Agent not found after 5 lookup attempts");
            return axum::http::StatusCode::NOT_FOUND.into_response();
        }
    }

    // Owner-scoping (#6753), mirroring `routes::agents::messaging::send_message`.
    // `min_role_for_privileged_get` in `middleware.rs` lowers `/api/agents/{id}/ws` to `User` on the stated theory that the socket is equivalent to `POST /api/agents/{id}/message`, and it is — but the REST twin pairs that role with an explicit ownership check, and this handler had only an existence check.
    // Without this a non-owner could drive a full LLM turn — tool execution and budget spend included — on another user's agent by guessing/enumerating its UUID, and over a socket that also carries the `/model`, `/new`, `/compact` and `/stop` commands.
    // The refusal is the same not-found shape the REST twin returns rather than a 403, so a `User` who does not own the agent cannot use the status to confirm that the id exists.
    {
        let api_user = authenticated_user.clone().map(axum::Extension);
        if !crate::routes::can_access_agent(&state, agent_id, api_user.as_ref()) {
            warn!(
                agent_id = %id,
                user = authenticated_user.as_ref().map(|u| u.name.as_str()).unwrap_or("<none>"),
                "WebSocket upgrade rejected: agent is not accessible to this user"
            );
            return axum::http::StatusCode::NOT_FOUND.into_response();
        }
    }

    // Optional per-connection explicit session_id override (issue #2959).
    // When present, every send on this socket targets the given session —
    // two browser tabs on the same agent with different `?session_id=` values
    // no longer race each other's sessions. We validate at upgrade time so
    // the client sees a rejected handshake rather than a connected-then-dropped
    // socket.
    let explicit_session: Option<SessionId> = match ws_query_param(&uri, "session_id") {
        None => None,
        Some(raw) => match raw.parse::<SessionId>() {
            Ok(sid) => match state.kernel.memory_substrate().get_session(sid) {
                Ok(Some(s)) if s.agent_id == agent_id => Some(sid),
                Ok(Some(_)) | Ok(None) => {
                    warn!(
                        agent_id = %agent_id,
                        "WebSocket upgrade rejected: session_id invalid for agent"
                    );
                    return axum::http::StatusCode::BAD_REQUEST.into_response();
                }
                Err(e) => {
                    warn!(error = %e, "WebSocket upgrade rejected: memory error resolving session");
                    return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            },
            Err(_) => {
                return axum::http::StatusCode::BAD_REQUEST.into_response();
            }
        },
    };

    let id_str = id.clone();
    // #3963: If the client authenticated via the `bearer.<token>` sub-protocol,
    // we MUST echo it back; browsers reject the handshake otherwise.
    let upgrade = match ws_bearer_protocol(&headers) {
        Some(proto) => ws.protocols([proto]),
        None => ws,
    };
    upgrade
        .on_upgrade(move |socket| {
            let client = WsClientContext {
                client_ip: ip,
                explicit_session,
                authenticated_user,
            };
            handle_agent_ws(socket, state, agent_id, id_str, guard, client)
        })
        .into_response()
}

// ---------------------------------------------------------------------------
// WS Connection Handler
// ---------------------------------------------------------------------------

/// Handle a WebSocket connection to an agent.
///
/// The `_guard` is an RAII handle that decrements the per-IP connection
/// counter when this function returns (connection closes).
struct WsClientContext {
    client_ip: IpAddr,
    explicit_session: Option<SessionId>,
    authenticated_user: Option<crate::middleware::AuthenticatedApiUser>,
}

async fn handle_agent_ws(
    socket: WebSocket,
    state: Arc<AppState>,
    agent_id: AgentId,
    id_str: String,
    _guard: WsConnectionGuard,
    client: WsClientContext,
) {
    let client_ip = client.client_ip;
    let explicit_session = client.explicit_session;
    // Per-connection identity. Lets us distinguish concurrent reconnects
    // (same agent_id, different conn_id) from a single client retrying.
    let conn_id = uuid::Uuid::new_v4().simple().to_string();
    let connected_at = std::time::Instant::now();
    info!(
        agent_id = %id_str,
        conn_id = %conn_id,
        client_ip = %client_ip,
        explicit_session = ?explicit_session.map(|s| s.to_string()),
        "WebSocket connected"
    );

    // Reason for the eventual disconnect — set at each exit point so the
    // closing log line tells you whether it was a client close, an idle
    // timeout, a protocol error, or stream EOF.
    let mut disconnect_reason: &'static str = "stream_end";

    let (sender, mut receiver) = socket.split();
    let sender = Arc::new(Mutex::new(sender));

    // Per-connection verbose level (default: Full)
    let verbose = Arc::new(AtomicU8::new(VerboseLevel::Full as u8));

    // Send initial connection confirmation. If this very first frame fails
    // the peer is already unreachable — there is no useful work left to do,
    // so close the socket with a 1011 server-error frame and stop (#5137).
    if send_json_or_close(
        &sender,
        &serde_json::json!({
            "type": "connected",
            "agent_id": id_str,
        }),
    )
    .await
    .is_err()
    {
        info!(
            agent_id = %id_str,
            conn_id = %conn_id,
            "WebSocket closed before any message handled (initial frame send failed)"
        );
        return;
    }

    // Spawn background task: event-driven agent list updates (#3513).
    //
    // Replaces the previous per-client 5s polling loop, which rebuilt and
    // hashed the entire agent list for every connected dashboard tab on
    // every tick (50 agents x 10 tabs = 500 manifest reads + serializations
    // every 5s, even when nothing changed). We now subscribe to a single
    // shared broadcast on `AgentRegistry` and only rebuild the snapshot when
    // a real mutation fires. A 200ms debounce coalesces bursts (one user
    // action can trigger several mutations in rapid succession), and a
    // `last_hash` comparison preserves the existing belt-and-suspenders
    // suppression for no-op mutations.
    //
    // Initial snapshot is sent once on connect so a freshly opened tab
    // doesn't have to wait for the next mutation to populate the agent list.
    let sender_clone = Arc::clone(&sender);
    let state_clone = Arc::clone(&state);
    let update_handle = tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;

        let mut rx = state_clone.kernel.agent_registry().subscribe_changes();
        let mut last_hash: u64 = 0;

        // Helper closure: snapshot, hash, and send on change.
        // Returns Err(()) when the websocket peer is gone (terminate task).
        async fn snapshot_and_send(
            state: &Arc<AppState>,
            sender: &Arc<Mutex<SplitSink<WebSocket, Message>>>,
            last_hash: &mut u64,
        ) -> Result<(), ()> {
            let agents: Vec<serde_json::Value> = state
                .kernel
                .agent_registry()
                .list()
                .into_iter()
                .map(|e| {
                    serde_json::json!({
                        "id": e.id.to_string(),
                        "name": e.name,
                        "state": format!("{:?}", e.state),
                        "model_provider": e.manifest.model.provider,
                        "model_name": e.manifest.model.model,
                    })
                })
                .collect();

            // Belt-and-suspenders: even though broadcasts only fire on real
            // mutations, a no-op mutation (e.g. update_skills with the same
            // list) still publishes — suppress those at the send boundary.
            let mut hasher = DefaultHasher::new();
            for a in &agents {
                serde_json::to_string(a)
                    .unwrap_or_default()
                    .hash(&mut hasher);
            }
            let new_hash = hasher.finish();
            if new_hash == *last_hash {
                return Ok(());
            }
            *last_hash = new_hash;

            // Drive the send through the close-on-error helper so a failure
            // here pushes a 1011 close frame to the peer instead of leaving
            // the main loop pumping on a half-broken socket (#5137). The
            // outer task signals teardown via `Err(())` as before.
            if send_json_or_close(
                sender,
                &serde_json::json!({
                    "type": "agents_updated",
                    "agents": agents,
                }),
            )
            .await
            .is_err()
            {
                return Err(());
            }
            Ok(())
        }

        // 1) Initial snapshot — guarantees a freshly connected dashboard tab
        //    sees the current agent list without waiting for a mutation.
        if snapshot_and_send(&state_clone, &sender_clone, &mut last_hash)
            .await
            .is_err()
        {
            return;
        }

        // 2) Event loop: wait for a registry change, debounce, then snapshot.
        const DEBOUNCE: Duration = Duration::from_millis(200);
        loop {
            // Block until something happens.
            match rx.recv().await {
                Ok(()) => {}
                // Lagged means the channel buffer overflowed before we got
                // to drain it — perfectly fine, just snapshot the current
                // state and keep listening (we don't care about individual
                // events, only that "something changed").
                Err(RecvError::Lagged(_)) => {}
                // Sender dropped (kernel teardown) — exit cleanly.
                Err(RecvError::Closed) => break,
            }

            // 3) Debounce: drain further events that arrive within the
            //    debounce window so a burst of N mutations only produces
            //    one snapshot+send instead of N.
            let deadline = tokio::time::Instant::now() + DEBOUNCE;
            loop {
                match tokio::time::timeout_at(deadline, rx.recv()).await {
                    Ok(Ok(())) => continue,
                    Ok(Err(RecvError::Lagged(_))) => continue,
                    Ok(Err(RecvError::Closed)) => return,
                    Err(_) => break, // debounce window elapsed
                }
            }

            if snapshot_and_send(&state_clone, &sender_clone, &mut last_hash)
                .await
                .is_err()
            {
                break; // Client disconnected
            }
        }
    });

    // Per-connection rate limiting (configurable via [rate_limit])
    let rl_cfg = state.kernel.config_ref().rate_limit.clone();
    let max_per_min: usize = rl_cfg.ws_messages_per_minute as usize;
    let ws_idle_timeout = Duration::from_secs(rl_cfg.ws_idle_timeout_secs);
    let mut msg_times: Vec<std::time::Instant> = Vec::new();
    let window: Duration = Duration::from_secs(60);

    // Track last activity for idle timeout
    let mut last_activity = std::time::Instant::now();

    // Frames read off the socket while a turn was running, replayed by the loop
    // below before it reads the socket again so ordering is preserved.
    //
    // Bounded by bytes, not by count: deferring is what removed the
    // backpressure that used to cap this. While a turn ran the daemon stopped
    // reading, so the kernel socket buffer capped what a peer could have
    // outstanding; reading into a queue instead means a peer can push into
    // process memory as fast as it likes, and `WebSocketUpgrade` here never
    // calls `max_message_size`, so tungstenite's 64 MiB default frame ceiling
    // applies. The budget is one minute of full-size messages at the
    // configured rate limit, which no honest client reaches.
    const MAX_DEFERRED_BYTES: usize = 64 * 1024 * 16;
    let mut deferred: std::collections::VecDeque<Message> = std::collections::VecDeque::new();
    let mut deferred_bytes: usize = 0;

    // Liveness probe. Deliberately separate from `last_activity`: an answered
    // Ping must NOT count as activity, or an open browser tab would auto-Pong
    // forever and `ws_idle_timeout_secs` could never fire again.
    let ping_interval = Duration::from_secs(rl_cfg.ws_ping_interval_secs);
    let pings_enabled = !ping_interval.is_zero();
    // Set when a Ping goes out, cleared by any frame from the peer. Still set at
    // the next tick means one whole interval passed with nothing received, which
    // is the only bounded evidence a half-open socket ever produces — a write
    // into one succeeds locally until the TCP retransmit budget runs out.
    let mut awaiting_pong = false;

    // Main message loop with idle timeout
    loop {
        // A frame read off the socket while a turn was running is dispatched by
        // the same `match` below as a freshly-read one, and before the socket is
        // read again, so a message sent mid-turn keeps its place in the order.
        let msg = if let Some(queued) = deferred.pop_front() {
            deferred_bytes = deferred_bytes.saturating_sub(frame_len(&queued));
            Ok(queued)
        } else {
            tokio::select! {
            msg = receiver.next() => {
                match msg {
                    Some(m) => m,
                    // Init value of `disconnect_reason` ("stream_end") is read here.
                    None => break,
                }
            }
            _ = tokio::time::sleep(ws_idle_timeout.saturating_sub(last_activity.elapsed())) => {
                let timeout_secs = ws_idle_timeout.as_secs();
                info!(agent_id = %id_str, conn_id = %conn_id, timeout_secs, "WebSocket idle timeout");
                // Best-effort notify the peer; we're closing the socket either
                // way. Drive the send through the helper so we always emit a
                // close frame (the previous swallowed error left the socket
                // half-open if the notify itself failed — #5137).
                let _ = send_json_or_close(
                    &sender,
                    &serde_json::json!({
                        "type": "error",
                        "content": format!("Connection closed due to inactivity ({timeout_secs}s timeout)"),
                    }),
                ).await;
                disconnect_reason = "idle_timeout";
                break;
            }
            // Paused while a turn runs, because `handle_text_message` awaits the
            // whole turn below and this loop is not polling `receiver` then — no
            // Pong could be observed and a healthy connection would be closed
            // mid-answer. That window already has outbound stream deltas, so a
            // failing write covers it.
            _ = tokio::time::sleep(ping_interval), if pings_enabled => {
                if awaiting_pong {
                    info!(
                        agent_id = %id_str,
                        conn_id = %conn_id,
                        interval_secs = ping_interval.as_secs(),
                        "WebSocket peer did not answer a ping"
                    );
                    disconnect_reason = "heartbeat_timeout";
                    break;
                }
                let send_failed = {
                    let mut s = sender.lock().await;
                    s.send(Message::Ping(Default::default())).await.is_err()
                };
                if send_failed {
                    disconnect_reason = "send_error";
                    break;
                }
                awaiting_pong = true;
                continue;
            }
            }
        };

        let msg = match msg {
            Ok(m) => m,
            Err(e) => {
                debug!(agent_id = %id_str, conn_id = %conn_id, error = %e, "WebSocket receive error");
                disconnect_reason = "receive_error";
                break;
            }
        };

        // Any frame at all proves the peer is answering, including the Pong that
        // lands in the catch-all arm below.
        awaiting_pong = false;

        match msg {
            Message::Text(text) => {
                last_activity = std::time::Instant::now();

                // SECURITY: Reject oversized WebSocket messages (64KB max)
                const MAX_WS_MSG_SIZE: usize = 64 * 1024;
                if text.len() > MAX_WS_MSG_SIZE {
                    if send_json_or_close(
                        &sender,
                        &serde_json::json!({
                            "type": "error",
                            "content": "Message too large (max 64KB)",
                        }),
                    )
                    .await
                    .is_err()
                    {
                        disconnect_reason = "send_error";
                        break;
                    }
                    continue;
                }

                // SECURITY: Per-connection rate limiting
                let now = std::time::Instant::now();
                msg_times.retain(|t| now.duration_since(*t) < window);
                if msg_times.len() >= max_per_min {
                    if send_json_or_close(
                        &sender,
                        &serde_json::json!({
                            "type": "error",
                            "content": format!("Rate limit exceeded. Max {max_per_min} messages per minute."),
                        }),
                    )
                    .await
                    .is_err()
                    {
                        disconnect_reason = "send_error";
                        break;
                    }
                    continue;
                }
                msg_times.push(now);

                // Behaviour change (`trusted_proxies` + `trust_forwarded_for`):
                // when both flags are configured AND the TCP peer matches the
                // allowlist, `client_ip` is the resolved real client IP from
                // forwarding headers, not `addr.ip()`. That value is forwarded
                // into `SenderContext.user_id` below — meaning per-`user_id`
                // kernel state (channel-sender keying, audit attribution,
                // session continuity for code paths that key on it) re-keys
                // from "proxy IP" to "real client IP" on the very first
                // request after operators flip the flags on. No-op when the
                // flags are off (defaults).
                // The turn used to be awaited here with the loop not polling
                // `receiver`, which cost two things the client cannot work
                // around. A liveness probe went unanswered — no client in this
                // tree sends one yet, precisely because there was no point, and
                // the dashboard falls back to a 180 s inactivity watchdog. And a
                // peer that left was invisible: navigating away from a chat
                // tears the socket down, the daemon stayed parked in `.await`,
                // and the connection task — with the `WsConnectionGuard` slot it
                // holds — outlived its reader until the turn ended on its own.
                //
                // Poll the socket alongside the turn instead. Pings are
                // answered, every other frame is deferred so ordering is
                // unchanged, and a peer going away ends the wait here. The
                // agent loop is a task the kernel already spawned, so dropping
                // this future detaches rather than cancels it: the turn
                // finishes and persists to the session, which is what puts the
                // answer there when the operator comes back.
                let turn = handle_text_message(&sender, &state, agent_id, &text, &verbose, &client);
                tokio::pin!(turn);
                let mut peer_gone: Option<&'static str> = None;
                let turn_outcome = loop {
                    tokio::select! {
                        finished = &mut turn => break finished,
                        incoming = receiver.next() => match incoming {
                            None => {
                                peer_gone = Some("stream_end");
                                break Ok(());
                            }
                            Some(Err(e)) => {
                                debug!(agent_id = %id_str, conn_id = %conn_id, error = %e, "WebSocket receive error during a turn");
                                peer_gone = Some("receive_error");
                                break Ok(());
                            }
                            Some(Ok(Message::Close(_))) => {
                                peer_gone = Some("client_close");
                                break Ok(());
                            }
                            // `try_lock`, never `lock().await`. The turn holds this
                            // same mutex across its own `.await` while it writes a
                            // frame, and the body of a `select!` branch runs outside
                            // the macro's poll — so awaiting the lock here would stop
                            // polling `turn`, and the task that owns the lock would
                            // never run again. A peer whose socket has stopped
                            // draining is exactly when both happen at once. Busy
                            // means "answer it after the turn", which is what the
                            // code did before this branch existed.
                            Some(Ok(Message::Ping(payload))) => {
                                match sender.try_lock() {
                                    Ok(mut s) => {
                                        if s.send(Message::Pong(payload)).await.is_err() {
                                            drop(s);
                                            close_ws_server_error(&sender, "server send failed")
                                                .await;
                                            peer_gone = Some("send_error");
                                            break Ok(());
                                        }
                                        last_activity = std::time::Instant::now();
                                    }
                                    Err(_) => deferred.push_back(Message::Ping(payload)),
                                }
                            }
                            Some(Ok(Message::Text(probe))) if is_liveness_ping(&probe) => {
                                match sender.try_lock() {
                                    Ok(mut s) => {
                                        let pong = serde_json::json!({"type": "pong"}).to_string();
                                        if s.send(Message::Text(pong.into())).await.is_err() {
                                            drop(s);
                                            close_ws_server_error(&sender, "server send failed")
                                                .await;
                                            peer_gone = Some("send_error");
                                            break Ok(());
                                        }
                                        // A probe answered mid-turn is proof the link
                                        // carries traffic, so it counts as activity.
                                        // Without this a turn longer than the idle
                                        // timeout closes the socket the moment it
                                        // ends, however many probes were answered.
                                        last_activity = std::time::Instant::now();
                                    }
                                    Err(_) => deferred.push_back(Message::Text(probe)),
                                }
                            }
                            // Not dropped: replayed by the outer loop before it
                            // reads the socket again, so a message sent while a
                            // turn ran still arrives, and in order.
                            //
                            // Bounded, because deferring is what removed the
                            // backpressure that used to cap this. Before, a turn
                            // meant the daemon stopped reading and the kernel socket
                            // buffer capped what a peer could have outstanding; now
                            // it drains into process memory as fast as the peer
                            // pushes, and tungstenite's default frame ceiling is
                            // 64 MiB.
                            Some(Ok(other)) => {
                                deferred_bytes = deferred_bytes.saturating_add(frame_len(&other));
                                if deferred_bytes > MAX_DEFERRED_BYTES {
                                    warn!(
                                        agent_id = %id_str,
                                        conn_id = %conn_id,
                                        deferred_bytes,
                                        limit = MAX_DEFERRED_BYTES,
                                        "WebSocket peer queued more mid-turn than the deferral budget allows"
                                    );
                                    // Best-effort, and `try_lock` for the same
                                    // reason as the probe branches: the turn may
                                    // be holding the sink. We are tearing the
                                    // connection down either way.
                                    if let Ok(mut s) = sender.try_lock() {
                                        let _ = s
                                            .send(Message::Close(Some(CloseFrame {
                                                code: 1009,
                                                reason:
                                                    "too much data queued while a turn was running"
                                                        .into(),
                                            })))
                                            .await;
                                    }
                                    peer_gone = Some("deferred_overflow");
                                    break Ok(());
                                }
                                deferred.push_back(other);
                            }
                        }
                    }
                };
                if let Some(reason) = peer_gone {
                    info!(
                        agent_id = %id_str,
                        conn_id = %conn_id,
                        reason,
                        "WebSocket peer left during a turn — detaching; the agent loop finishes and persists"
                    );
                    disconnect_reason = reason;
                    break;
                }
                if turn_outcome.is_err() {
                    // A frame send failed inside the handler; the helper has
                    // already pushed a 1011 close frame, so just tear down the
                    // main loop with an explicit reason (#5137).
                    disconnect_reason = "send_error";
                    break;
                }
            }
            Message::Close(frame) => {
                let close_code = frame
                    .as_ref()
                    .map(|f| f.code.to_string())
                    .unwrap_or_else(|| "<none>".to_string());
                let close_reason_text = frame
                    .as_ref()
                    .map(|f| f.reason.to_string())
                    .unwrap_or_default();
                info!(
                    agent_id = %id_str,
                    conn_id = %conn_id,
                    close_code = %close_code,
                    close_reason = %close_reason_text,
                    "WebSocket closed by client"
                );
                disconnect_reason = "client_close";
                break;
            }
            Message::Ping(data) => {
                last_activity = std::time::Instant::now();
                let mut s = sender.lock().await;
                let _ = s.send(Message::Pong(data)).await;
            }
            _ => {} // Ignore binary and pong
        }
    }

    // Cleanup
    update_handle.abort();
    info!(
        agent_id = %id_str,
        conn_id = %conn_id,
        reason = %disconnect_reason,
        duration_secs = connected_at.elapsed().as_secs(),
        "WebSocket disconnected"
    );
}

// ---------------------------------------------------------------------------
// Message Handler
// ---------------------------------------------------------------------------

/// Maximum accepted length for a client-supplied `message_id`.
/// The id is echoed verbatim on terminal frames; the cap keeps a hostile client from inflating every outbound frame.
const MAX_MESSAGE_ID_LEN: usize = 128;

/// Echo the client's `message_id` onto an outbound terminal frame (#6390).
/// See the module docs for why terminal frames need turn correlation.
fn stamp_message_id(mut frame: serde_json::Value, message_id: Option<&str>) -> serde_json::Value {
    if let Some(mid) = message_id {
        frame["message_id"] = serde_json::Value::String(mid.to_string());
    }
    frame
}

/// Handle a text message from the WebSocket client.
///
/// Returns `Err(WsClosed)` when a frame send has failed and the helper has
/// already pushed a 1011 close frame — the caller MUST stop pumping the main
/// loop in that case (#5137). Successful handling (including validation
/// errors that were reported back to the client) returns `Ok(())`.
/// Payload size of a frame, for the mid-turn deferral budget.
///
/// A close frame carries no payload worth accounting for — the loop is about to
/// end anyway — so it counts as zero.
fn frame_len(msg: &Message) -> usize {
    match msg {
        Message::Text(t) => t.len(),
        Message::Binary(b) => b.len(),
        Message::Ping(p) | Message::Pong(p) => p.len(),
        Message::Close(_) => 0,
    }
}

/// Whether a text frame is a client's `{"type":"ping"}` liveness probe.
///
/// Only consulted while a turn is running, where the main loop answers the
/// probe itself instead of deferring it: a probe the daemon parks until the
/// turn ends is one the client has already timed out on, and it closes a
/// healthy socket mid-answer. Every other frame is deferred and replayed.
fn is_liveness_ping(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v.get("type")?.as_str().map(|t| t == "ping"))
        .unwrap_or(false)
}

/// The canonical ids of every configured `[[users]]` entry, from the same
/// auth snapshot the kernel's RBAC gate resolves against.
///
/// `webui_sender_identity` uses this so the API layer only ever stamps an
/// identity the kernel will actually resolve; the two must agree or the
/// stamped sender id changes the peer-memory namespace and audit attribution
/// for a user the gate then refuses to honour (#8431).
fn registered_user_ids(
    kernel: &dyn KernelApi,
) -> std::collections::HashSet<librefang_types::agent::UserId> {
    kernel
        .auth_snapshot()
        .config_users
        .iter()
        .map(|u| librefang_types::agent::UserId::from_name(&u.name))
        .collect()
}

/// The sender identity the dashboard chat stamps into a turn's `SenderContext`.
///
/// A caller whose credential names a real `[[users]]` entry — a per-user api
/// key, or a dashboard session whose `dashboard_user` also names one — is
/// attributed by their canonical [`UserId`]: the same id the RBAC tool gate
/// resolves, so the user's own policy applies to the turn's tool calls instead
/// of the guest gate (#8409). The check is membership in `[[users]]`, not
/// merely "the credential resolved": the default `dashboard_user` /
/// `dashboard_pass` pair is a config-level credential that names no `[[users]]`
/// entry, and stamping `UserId::from_name(dashboard_user)` for it would move
/// the sender off the client IP without the gate ever honouring the id
/// (#8431).
///
/// Everything else — the master key and its `ROOT_API_KEY_USER_ID` sentinel,
/// loopback without credentials, an unattributed legacy session, a dashboard
/// credential that names no `[[users]]` entry — keeps the raw client IP, which
/// resolves to nothing and gates as a guest exactly as before.
///
/// Returns `(sender_id, display_name)`.
fn webui_sender_identity(
    registered_users: &std::collections::HashSet<librefang_types::agent::UserId>,
    authenticated_user: Option<&crate::middleware::AuthenticatedApiUser>,
    client_ip: IpAddr,
) -> (String, String) {
    match authenticated_user.filter(|u| registered_users.contains(&u.user_id)) {
        Some(user) => (user.user_id.to_string(), user.name.clone()),
        None => (client_ip.to_string(), "Web UI".to_string()),
    }
}

/// Parse the optional per-message `reasoning_effort` token from a chat frame
/// (#8591).
///
/// - absent / `null` → `None`: inherit the session, agent, or global level.
/// - a string → the validated token, verbatim. The vocabulary is open, so a
///   well-formed token the four-value enum could not express (`medium`,
///   `minimal`, `xhigh`) is accepted here and travelled through the kernel
///   chain; malformed input (empty, whitespace) is a client error.
/// - anything else → client error.
///
/// `reasoning_mode` is accepted as a deprecated alias key, with
/// `reasoning_effort` winning when a frame carries both.
///
/// Rejection is an error frame, not a silent drop: mirroring the HTTP route's
/// 400 on the same key, because silently ignoring the requested level is how a
/// turn reasons at the wrong depth with no signal an operator would see.
fn parse_reasoning_effort(
    parsed: &serde_json::Value,
) -> Result<Option<librefang_types::config::ReasoningMode>, String> {
    match parsed
        .get("reasoning_effort")
        .or_else(|| parsed.get("reasoning_mode"))
    {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(token)) => {
            librefang_types::config::ReasoningMode::new(token.clone())
                .map(Some)
                .map_err(|e| format!("Invalid 'reasoning_effort': {e}"))
        }
        Some(other) => Err(format!(
            "Invalid 'reasoning_effort': expected a string, got {other}"
        )),
    }
}

async fn handle_text_message(
    sender: &Arc<Mutex<SplitSink<WebSocket, Message>>>,
    state: &Arc<AppState>,
    agent_id: AgentId,
    text: &str,
    verbose: &Arc<AtomicU8>,
    client: &WsClientContext,
) -> Result<(), WsClosed> {
    // Parse the message
    let parsed: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => {
            // Treat plain text as a message
            serde_json::json!({"type": "message", "content": text})
        }
    };

    let msg_type = parsed["type"].as_str().unwrap_or("message");

    match msg_type {
        "message" => {
            // Optional client-supplied correlation id, echoed on every terminal frame of this turn (#6390 — see module docs).
            let message_id: Option<String> = parsed["message_id"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= MAX_MESSAGE_ID_LEN)
                .map(String::from);

            let raw_content = match parsed["content"].as_str() {
                Some(c) if !c.trim().is_empty() => c.to_string(),
                _ => {
                    return send_json_or_close(
                        sender,
                        &stamp_message_id(
                            serde_json::json!({
                                "type": "error",
                                "content": "Missing or empty 'content' field",
                            }),
                            message_id.as_deref(),
                        ),
                    )
                    .await;
                }
            };

            // Per-message toggles from the chat UI.
            // `thinking`: override deep-thinking for this call (None = manifest default).
            // `reasoning_effort`: open-vocabulary reasoning token for this call (#8591),
            // e.g. `"none" | "low" | "medium" | "high" | "xhigh" | "max" | "minimal"`.
            // It wins over `thinking` when both are present, and over the session /
            // agent / global defaults (frame > session > agent > global > compiled).
            // `show_thinking`: whether to surface thinking deltas/content to the UI.
            let thinking_override: Option<bool> = parsed["thinking"].as_bool();
            let reasoning_effort = match parse_reasoning_effort(&parsed) {
                Ok(mode) => mode,
                Err(message) => {
                    return send_json_or_close(
                        sender,
                        &stamp_message_id(
                            serde_json::json!({
                                "type": "error",
                                "content": message,
                            }),
                            message_id.as_deref(),
                        ),
                    )
                    .await;
                }
            };
            let show_thinking: bool = parsed["show_thinking"].as_bool().unwrap_or(true);

            // Sanitize inbound user input
            let content = sanitize_user_input(&raw_content);
            if content.is_empty() {
                return send_json_or_close(
                    sender,
                    &stamp_message_id(
                        serde_json::json!({
                            "type": "error",
                            "content": "Message content is empty after sanitization",
                        }),
                        message_id.as_deref(),
                    ),
                )
                .await;
            }

            // Reject messages when provider API key is missing
            {
                let registry = state.kernel.agent_registry();
                if let Some(entry) = registry.get(agent_id) {
                    let dm = {
                        let dm_override = state
                            .kernel
                            .default_model_override_ref()
                            .read()
                            .unwrap_or_else(|e| e.into_inner());
                        crate::routes::agents::effective_default_model(
                            &state.kernel.config_ref().default_model,
                            dm_override.as_ref(),
                        )
                    };
                    let provider = if entry.manifest.model.provider.is_empty()
                        || entry.manifest.model.provider == "default"
                    {
                        &dm.provider
                    } else {
                        &entry.manifest.model.provider
                    };
                    let is_missing = state
                        .kernel
                        .model_catalog_ref()
                        .load()
                        .get_provider(provider)
                        .map(|p| !p.auth_status.is_available())
                        .unwrap_or(false);
                    if is_missing {
                        return send_json_or_close(
                            sender,
                            &stamp_message_id(
                                serde_json::json!({
                                    "type": "error",
                                    "content": format!("API key not configured for provider '{}'. Set it in Settings > Providers.", provider),
                                }),
                                message_id.as_deref(),
                            ),
                        )
                        .await;
                    }
                }
            }

            // Snapshot the configured `[[users]]` ids once for this turn, so
            // the attachment injection and the text dispatch stamp the same
            // identity (#8431).
            let registered_users = registered_user_ids(state.kernel.as_ref());

            // Resolve file attachments into image content blocks. The
            // WebUI chat uses `use_canonical_session: true`, so the
            // kernel session resolver falls back to `entry.session_id`
            // — passing the same shape to
            // `inject_attachments_into_session` keeps the attachment
            // and the text dispatch on the same session. `explicit_session`
            // (per-tab `?session_id=`) wins as override when present.
            let mut has_images = false;
            if let Some(attachments) = parsed["attachments"].as_array() {
                let refs: Vec<crate::types::AttachmentRef> = attachments
                    .iter()
                    .filter_map(|a| serde_json::from_value(a.clone()).ok())
                    .collect();
                if !refs.is_empty() {
                    let image_blocks =
                        match crate::routes::resolve_attachments(
                            state,
                            &refs,
                            client.authenticated_user.as_ref(),
                        )
                        .await
                        {
                            Ok(blocks) => blocks,
                            Err(_) => {
                                return send_json_or_close(sender, &stamp_message_id(
                                    serde_json::json!({
                                        "type": "error",
                                        "content": "You are not authorized to access this upload",
                                        "code": "upload_access_denied"
                                    }),
                                    message_id.as_deref(),
                                ))
                                .await;
                            }
                        };
                    if !image_blocks.is_empty() {
                        has_images = true;
                        let (webui_sender_id, webui_display_name) = webui_sender_identity(
                            &registered_users,
                            client.authenticated_user.as_ref(),
                            client.client_ip,
                        );
                        let webui_sender = librefang_channels::types::SenderContext {
                            channel: librefang_kernel::SYSTEM_CHANNEL_WEBUI.to_string(),
                            user_id: webui_sender_id,
                            display_name: webui_display_name,
                            use_canonical_session: true,
                            ..Default::default()
                        };
                        let fallback_session_id = state
                            .kernel
                            .agent_registry()
                            .get(agent_id)
                            .map(|e| e.session_id)
                            .unwrap_or_default();
                        crate::routes::inject_attachments_into_session(
                            state.kernel.as_ref(),
                            agent_id,
                            Some(&webui_sender),
                            client.explicit_session,
                            fallback_session_id,
                            image_blocks,
                        );
                    }
                }
            }

            // Warn if the model doesn't support vision but images were attached
            if has_images {
                let model_name = state
                    .kernel
                    .agent_registry()
                    .get(agent_id)
                    .map(|e| e.manifest.model.model.clone())
                    .unwrap_or_default();
                // Refs #4745: respect user-configured vision override so the
                // CLI/WS warning matches what the dashboard shows. If the user
                // explicitly forced `supports_vision = true` for a model whose
                // catalog declared it false (because the provider's
                // `capabilities` field is wrong), we should let the image
                // request through.
                //
                // Refs #7957: warn only when something that *knows* said the model is text-only.
                // The previous `unwrap_or(false)` warned on a catalog miss and on a flag inferred
                // from the model's name, so an operator running a vision-capable model behind a
                // gateway was told it "cannot analyze images" while the request went through and
                // worked. This warning has to agree with the agent loop's redaction gate, and that
                // gate fires on `Unsupported` alone.
                let vision = state
                    .kernel
                    .model_catalog_ref()
                    .load()
                    .vision_support_for(&model_name);
                if !vision.allows_images() {
                    send_json_or_close(
                        sender,
                        &serde_json::json!({
                            "type": "command_result",
                            "message": format!(
                                "**Vision not supported** — the current model `{}` cannot analyze images. \
                                 Switch to a vision-capable model (e.g. `gemini-2.5-flash`, `claude-sonnet-4-20250514`, `gpt-4o`) \
                                 with `/model <name>` for image analysis.",
                                model_name
                            ),
                        }),
                    )
                    .await?;
                }
            }

            // Send typing lifecycle: start
            send_json_or_close(
                sender,
                &serde_json::json!({
                    "type": "typing",
                    "state": "start",
                }),
            )
            .await?;

            // Send message to agent with streaming
            let kernel_handle: Arc<dyn KernelHandle> = state.kernel.clone();
            // Identity precedence: an authenticated caller whose credential
            // names a `[[users]]` entry is attributed by that identity (the
            // RBAC tool gate reads it — #8409); the unauthenticated paths keep
            // the client IP, which resolves to nothing and guest-gates.
            let (webui_sender_id, webui_display_name) = webui_sender_identity(
                &registered_users,
                client.authenticated_user.as_ref(),
                client.client_ip,
            );
            let sender_ctx = SenderContext {
                channel: librefang_kernel::SYSTEM_CHANNEL_WEBUI.to_string(),
                // Authenticated callers: the caller's canonical `UserId`, so
                // per-user RBAC state — audit attribution, channel-sender
                // keying, memory peer scoping — keys on the person, not the
                // network location. Unauthenticated callers: the raw client IP
                // (behaviour change (`trusted_proxies` + `trust_forwarded_for`):
                // when both flags are configured AND the TCP peer matches the
                // allowlist, this is the resolved real client IP, not the proxy
                // peer. Any kernel-side per-`user_id` state re-keys from proxy
                // IP to real client IP the moment the flags flip on. No-op when
                // the flags are off (defaults).)
                user_id: webui_sender_id,
                display_name: webui_display_name,
                is_group: false,
                was_mentioned: false,
                thread_id: None,
                account_id: None,
                // Dashboard chat shares storage with canonical `entry.session_id`
                // so GET /session, list_agent_sessions, switch_agent_session,
                // and agent_send all see the same conversation history.
                use_canonical_session: true,
                // Trusted internal system path. The reserved `"webui"` channel
                // here is the kernel's own, not external input; flag it so the
                // session resolver never rewrites it to `ext-webui` (audit:
                // cron-channel-name-not-reserved). Currently the
                // `use_canonical_session` flag above already bypasses the
                // channel-derived branch, but this keeps the trust signal
                // explicit and correct if that bypass is ever removed.
                is_internal_system: true,
                ..Default::default()
            };
            match state
                .kernel
                .clone()
                .send_message_streaming_with_reasoning_effort(
                    agent_id,
                    &content,
                    Some(kernel_handle),
                    sender_ctx.clone(),
                    thinking_override,
                    reasoning_effort,
                    client.explicit_session,
                )
                .await
            {
                Ok((mut rx, handle)) => {
                    // Forward stream events to WebSocket with debouncing
                    let sender_stream = Arc::clone(sender);
                    let verbose_clone = Arc::clone(verbose);
                    let rl = state.kernel.config_ref();
                    let debounce_chars = rl.rate_limit.ws_debounce_chars;
                    let debounce_ms = rl.rate_limit.ws_debounce_ms;
                    let show_thinking_stream = show_thinking;
                    // Set by the stream forwarder when it maps the runtime's
                    // `response_complete` phase to an early `typing:stop`.
                    // The post-handle branch reads it to avoid sending a
                    // duplicate `typing:stop` (an idempotent no-op on the
                    // client, but a wasted WS frame + re-render).
                    let early_stop_sent = Arc::new(AtomicBool::new(false));
                    let early_stop_sent_stream = Arc::clone(&early_stop_sent);
                    let stream_task = tokio::spawn(async move {
                        let mut text_buffer = String::new();
                        let far_future = tokio::time::Instant::now() + Duration::from_secs(86400);
                        let mut flush_deadline = far_future;

                        loop {
                            let sleep = tokio::time::sleep_until(flush_deadline);
                            tokio::pin!(sleep);

                            tokio::select! {
                                event = rx.recv() => {
                                    let vlevel = VerboseLevel::from_u8(
                                        verbose_clone.load(Ordering::Relaxed),
                                    );
                                    match event {
                                        None => {
                                            // Stream ended — flush remaining text
                                            let _ = flush_text_buffer(
                                                &sender_stream,
                                                &mut text_buffer,
                                            )
                                            .await;
                                            break;
                                        }
                                        Some(ev) => {
                                            if let StreamEvent::TextDelta { ref text } = ev {
                                                text_buffer.push_str(text);
                                                if text_buffer.len() >= debounce_chars {
                                                    if flush_text_buffer(
                                                        &sender_stream,
                                                        &mut text_buffer,
                                                    )
                                                    .await
                                                    .is_err()
                                                    {
                                                        break;
                                                    }
                                                    flush_deadline = far_future;
                                                } else if flush_deadline >= far_future {
                                                    flush_deadline =
                                                        tokio::time::Instant::now()
                                                            + Duration::from_millis(debounce_ms);
                                                }
                                            } else {
                                                // Flush pending text before non-text events
                                                if flush_text_buffer(
                                                    &sender_stream,
                                                    &mut text_buffer,
                                                )
                                                .await
                                                .is_err()
                                                {
                                                    break;
                                                }
                                                flush_deadline = far_future;

                                                // Send typing indicator for tool events. Treat a
                                                // failure here the same as the main event send below:
                                                // the helper closes the socket with 1011 and we
                                                // bail out of the stream forwarder loop (#5137).
                                                if let StreamEvent::ToolUseStart {
                                                    ref name, ..
                                                } = ev
                                                {
                                                    if send_json_or_close(
                                                        &sender_stream,
                                                        &serde_json::json!({
                                                            "type": "typing",
                                                            "state": "tool",
                                                            "tool": name,
                                                        }),
                                                    )
                                                    .await
                                                    .is_err()
                                                    {
                                                        break;
                                                    }
                                                }

                                                // Map event to JSON with verbose filtering
                                                if let Some(json) = map_stream_event(
                                                    &ev,
                                                    vlevel,
                                                    show_thinking_stream,
                                                ) {
                                                    if let StreamEvent::PhaseChange { phase, .. } = &ev {
                                                        if phase == PHASE_RESPONSE_COMPLETE {
                                                            early_stop_sent_stream
                                                                .store(true, Ordering::Release);
                                                        }
                                                    }
                                                    if send_json_or_close(&sender_stream, &json)
                                                        .await
                                                        .is_err()
                                                    {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                _ = &mut sleep => {
                                    // Timer fired — flush text buffer
                                    if flush_text_buffer(
                                        &sender_stream,
                                        &mut text_buffer,
                                    )
                                    .await
                                    .is_err()
                                    {
                                        break;
                                    }
                                    flush_deadline = far_future;
                                }
                            }
                        }
                    });

                    // Wait for the agent loop to complete
                    match handle.await {
                        Ok(Ok(result)) => {
                            // Wait for the stream forwarder to drain remaining
                            // events and flush its text buffer.  The agent loop
                            // has finished so its `tx` is dropped, which makes
                            // `rx.recv()` return `None` and the task exits
                            // naturally.  We give it up to 5 s before aborting
                            // as a safety net.
                            match tokio::time::timeout(Duration::from_secs(30), stream_task).await {
                                Ok(Ok(())) => {}
                                Ok(Err(join_err)) => {
                                    warn!(error = %join_err, "stream forwarder join failed");
                                }
                                Err(_) => {
                                    warn!("stream forwarder did not finish within 30 s — aborting before sending response");
                                }
                            }

                            // Send typing lifecycle: stop (skipped if the
                            // stream forwarder already emitted it via the
                            // `response_complete` phase).
                            if !early_stop_sent.load(Ordering::Acquire) {
                                send_json_or_close(
                                    sender,
                                    &serde_json::json!({
                                        "type": "typing",
                                        "state": "stop",
                                    }),
                                )
                                .await?;
                            }

                            // NO_REPLY: agent intentionally chose not to reply
                            if result.silent {
                                return send_json_or_close(
                                    sender,
                                    &stamp_message_id(
                                        serde_json::json!({
                                            "type": "silent_complete",
                                            "input_tokens": result.total_usage.input_tokens,
                                            "output_tokens": result.total_usage.output_tokens,
                                        }),
                                        message_id.as_deref(),
                                    ),
                                )
                                .await;
                            }

                            // Extract reasoning trace (optional) and strip
                            // <think>...</think> blocks from model output
                            // (e.g. MiniMax, DeepSeek reasoning tokens).
                            let thinking_trace = if show_thinking {
                                extract_think_content(&result.response)
                            } else {
                                None
                            };
                            let cleaned_response = strip_think_tags(&result.response);

                            // Guard: ensure we never send an empty response
                            let content = if cleaned_response.trim().is_empty() {
                                format!(
                                    "[The agent completed processing but returned no text response. ({} in / {} out | {} iter)]",
                                    result.total_usage.input_tokens,
                                    result.total_usage.output_tokens,
                                    result.iterations,
                                )
                            } else {
                                cleaned_response
                            };

                            // Estimate context pressure from last call
                            let per_call = if result.iterations > 0 {
                                result.total_usage.input_tokens / result.iterations as u64
                            } else {
                                result.total_usage.input_tokens
                            };
                            let ctx_pct = (per_call as f64 / 200_000.0 * 100.0).min(100.0);
                            let pressure = if ctx_pct > 85.0 {
                                "critical"
                            } else if ctx_pct > 70.0 {
                                "high"
                            } else if ctx_pct > 50.0 {
                                "medium"
                            } else {
                                "low"
                            };

                            let mut resp_json = serde_json::json!({
                                "type": "response",
                                "content": content,
                                "input_tokens": result.total_usage.input_tokens,
                                "output_tokens": result.total_usage.output_tokens,
                                "iterations": result.iterations,
                                "cost_usd": result.cost_usd,
                                "context_pressure": pressure,
                            });
                            // #8556: a capped turn still delivers its partial answer, so flag it for the client rather than leaving it indistinguishable from a finished turn.
                            if result.hit_iteration_cap {
                                resp_json["hit_iteration_cap"] = serde_json::json!(true);
                            }
                            if !result.memories_saved.is_empty() {
                                resp_json["memories_saved"] =
                                    serde_json::json!(result.memories_saved);
                            }
                            if !result.memories_used.is_empty() {
                                resp_json["memories_used"] =
                                    serde_json::json!(result.memories_used);
                            }
                            if !result.memory_conflicts.is_empty() {
                                resp_json["memory_conflicts"] =
                                    serde_json::json!(result.memory_conflicts);
                            }
                            if let Some(ref t) = thinking_trace {
                                resp_json["thinking"] = serde_json::json!(t);
                            }
                            // When the client connected without a ?session_id=
                            // param it rides the canonical pointer, which may
                            // flip across restarts.  Emit the session the kernel
                            // actually used so the frontend can pin ?sessionId=
                            // in the URL — making subsequent navigations and
                            // reloads land on the same conversation.
                            if client.explicit_session.is_none() {
                                if let Some(entry) = state.kernel.agent_registry().get(agent_id) {
                                    resp_json["session_id"] =
                                        serde_json::json!(entry.session_id.to_string());
                                }
                            }
                            send_json_or_close(
                                sender,
                                &stamp_message_id(resp_json, message_id.as_deref()),
                            )
                            .await?;
                        }
                        Ok(Err(e)) => {
                            // Let the stream forwarder drain before
                            // sending the error so partial content is
                            // still delivered to the client.
                            let _ = tokio::time::timeout(Duration::from_secs(2), stream_task).await;
                            warn!("Agent message failed: {e}");
                            send_json_or_close(
                                sender,
                                &serde_json::json!({
                                    "type": "typing", "state": "stop",
                                }),
                            )
                            .await?;
                            let user_error = classify_streaming_error(&e);
                            send_json_or_close(
                                sender,
                                &stamp_message_id(
                                    serde_json::json!({
                                        "type": "error",
                                        "content": user_error.message,
                                        "code": user_error.code,
                                    }),
                                    message_id.as_deref(),
                                ),
                            )
                            .await?;
                        }
                        Err(e) => {
                            // Let the stream forwarder drain before
                            // sending the error so partial content is
                            // still delivered to the client.
                            let _ = tokio::time::timeout(Duration::from_secs(2), stream_task).await;
                            warn!("Agent task panicked: {e}");
                            send_json_or_close(
                                sender,
                                &serde_json::json!({
                                    "type": "typing", "state": "stop",
                                }),
                            )
                            .await?;
                            send_json_or_close(
                                sender,
                                &stamp_message_id(
                                    serde_json::json!({
                                        "type": "error",
                                        "content": "Internal error occurred",
                                    }),
                                    message_id.as_deref(),
                                ),
                            )
                            .await?;
                        }
                    }
                }
                Err(e) => {
                    warn!("Streaming setup failed: {e}");
                    send_json_or_close(
                        sender,
                        &serde_json::json!({
                            "type": "typing", "state": "stop",
                        }),
                    )
                    .await?;
                    let user_error = classify_streaming_error(&e);
                    send_json_or_close(
                        sender,
                        &stamp_message_id(
                            serde_json::json!({
                                "type": "error",
                                "content": user_error.message,
                                "code": user_error.code,
                            }),
                            message_id.as_deref(),
                        ),
                    )
                    .await?;
                }
            }
        }
        "command" => {
            let cmd = parsed["command"].as_str().unwrap_or("");
            let args = parsed["args"].as_str().unwrap_or("");
            let response = handle_command(sender, state, agent_id, cmd, args, verbose).await;
            send_json_or_close(sender, &response).await?;
        }
        "ping" => {
            send_json_or_close(sender, &serde_json::json!({"type": "pong"})).await?;
        }
        other => {
            warn!(msg_type = other, "Unknown WebSocket message type");
            send_json_or_close(
                sender,
                &serde_json::json!({
                    "type": "error",
                    "content": format!("Unknown message type: {other}"),
                }),
            )
            .await?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Command Handler
// ---------------------------------------------------------------------------

/// Handle a WS command and return the response JSON.
async fn handle_command(
    sender: &Arc<Mutex<SplitSink<WebSocket, Message>>>,
    state: &Arc<AppState>,
    agent_id: AgentId,
    cmd: &str,
    args: &str,
    verbose: &Arc<AtomicU8>,
) -> serde_json::Value {
    match cmd {
        "new" => match state.kernel.create_agent_session(agent_id, None) {
            Ok(info) => match info.get("session_id").and_then(|v| v.as_str()) {
                Some(sid) if !sid.is_empty() => serde_json::json!({
                    "type": "command_result",
                    "command": "new",
                    "message": "New session created.",
                    "session_id": sid,
                }),
                // The kernel returned success but no session_id — treat as a
                // hard failure rather than emitting an empty string the
                // dashboard would silently swallow (frontend reads `sid`
                // truthy and skips the navigate, leaving the URL stale on the
                // old session). Surface explicitly so the user sees the bug.
                _ => serde_json::json!({
                    "type": "error",
                    "content": "New session failed: kernel returned no session_id",
                }),
            },
            Err(e) => {
                serde_json::json!({"type": "error", "content": format!("New session failed: {e}")})
            }
        },
        "reset" => match state
            .kernel
            .reset_session(agent_id, ResetScope::Agent)
            .await
        {
            Ok(_) => {
                serde_json::json!({"type": "command_result", "command": "reset", "message": "Session reset. Chat history cleared."})
            }
            Err(e) => serde_json::json!({"type": "error", "content": format!("Reset failed: {e}")}),
        },
        "reboot" => match state
            .kernel
            .reboot_session(agent_id, ResetScope::Agent)
            .await
        {
            Ok(_) => {
                serde_json::json!({"type": "command_result", "command": "reboot", "message": "Session rebooted. Context cleared."})
            }
            Err(e) => {
                serde_json::json!({"type": "error", "content": format!("Reboot failed: {e}")})
            }
        },
        "compact" => {
            let kernel = Arc::clone(&state.kernel);
            let sender_task = Arc::clone(sender);
            tokio::spawn(async move {
                match kernel.compact_agent_session(agent_id, true).await {
                    Ok(msg) => {
                        let _ = send_json(
                            &sender_task,
                            &serde_json::json!({
                                "type": "compaction:complete",
                                "command": "compact",
                                "message": msg,
                            }),
                        )
                        .await;
                    }
                    Err(e) => {
                        let _ = send_json(
                            &sender_task,
                            &serde_json::json!({
                                "type": "compaction:error",
                                "command": "compact",
                                "content": format!("Compaction failed: {e}"),
                            }),
                        )
                        .await;
                    }
                }
            });
            serde_json::json!({
                "type": "compaction:started",
                "command": "compact",
                "message": "Compaction started.",
            })
        }
        "stop" => match state.kernel.stop_agent_run(agent_id) {
            Ok(true) => {
                serde_json::json!({"type": "command_result", "command": cmd, "message": "Run cancelled."})
            }
            Ok(false) => {
                serde_json::json!({"type": "command_result", "command": cmd, "message": "No active run to cancel."})
            }
            Err(e) => serde_json::json!({"type": "error", "content": format!("Stop failed: {e}")}),
        },
        "model" => {
            if args.is_empty() {
                if let Some(entry) = state.kernel.agent_registry().get(agent_id) {
                    serde_json::json!({"type": "command_result", "command": cmd, "message": format!("Current model: {} (provider: {})", entry.manifest.model.model, entry.manifest.model.provider)})
                } else {
                    serde_json::json!({"type": "error", "content": "Agent not found"})
                }
            } else {
                match state.kernel.set_agent_model(agent_id, args, None) {
                    Ok(()) => {
                        if let Some(entry) = state.kernel.agent_registry().get(agent_id) {
                            let model = &entry.manifest.model.model;
                            let provider = &entry.manifest.model.provider;
                            serde_json::json!({
                                "type": "command_result",
                                "command": cmd,
                                "message": format!("Model switched to: {model} (provider: {provider})"),
                                "model": model,
                                "provider": provider
                            })
                        } else {
                            serde_json::json!({"type": "command_result", "command": cmd, "message": format!("Model switched to: {args}")})
                        }
                    }
                    Err(e) => {
                        serde_json::json!({"type": "error", "content": format!("Model switch failed: {e}")})
                    }
                }
            }
        }
        "usage" => match state.kernel.session_usage_cost(agent_id) {
            Ok((input, output, cost)) => {
                let mut msg = format!(
                    "Session usage: ~{input} in / ~{output} out (~{} total)",
                    input + output
                );
                if cost > 0.0 {
                    msg.push_str(&format!(" | ${cost:.4}"));
                }
                serde_json::json!({"type": "command_result", "command": cmd, "message": msg})
            }
            Err(e) => {
                serde_json::json!({"type": "error", "content": format!("Usage query failed: {e}")})
            }
        },
        "context" => match state.kernel.context_report(agent_id) {
            Ok(report) => {
                let formatted = librefang_kernel::compactor::format_context_report(&report);
                serde_json::json!({
                    "type": "command_result",
                    "command": cmd,
                    "message": formatted,
                    "context_pressure": format!("{:?}", report.pressure).to_lowercase(),
                })
            }
            Err(e) => {
                serde_json::json!({"type": "error", "content": format!("Context report failed: {e}")})
            }
        },
        "verbose" => {
            let new_level = match args.to_lowercase().as_str() {
                "off" => VerboseLevel::Off,
                "on" => VerboseLevel::On,
                "full" => VerboseLevel::Full,
                _ => {
                    // Cycle to next level
                    let current = VerboseLevel::from_u8(verbose.load(Ordering::Relaxed));
                    current.next()
                }
            };
            verbose.store(new_level as u8, Ordering::Relaxed);
            serde_json::json!({
                "type": "command_result",
                "command": cmd,
                "message": format!("Verbose level: **{}**", new_level.label()),
            })
        }
        "queue" => {
            let is_running = state.kernel.agent_has_active_session(agent_id);
            let msg = if is_running {
                "Agent is processing a request..."
            } else {
                "Agent is idle."
            };
            serde_json::json!({"type": "command_result", "command": cmd, "message": msg})
        }
        "budget" => {
            let budget = state.kernel.budget_config();
            let status = match state.kernel.metering_ref().budget_status(&budget) {
                Ok(status) => status,
                Err(error) => {
                    tracing::error!(%error, "failed to query budget status");
                    return serde_json::json!({
                        "type": "error",
                        "content": "Budget status is temporarily unavailable.",
                    });
                }
            };
            let fmt = |v: f64| -> String {
                if v > 0.0 {
                    format!("${v:.2}")
                } else {
                    "unlimited".to_string()
                }
            };
            let msg = format!(
                "Hourly: ${:.4} / {}  |  Daily: ${:.4} / {}  |  Monthly: ${:.4} / {}",
                status.hourly_spend,
                fmt(status.hourly_limit),
                status.daily_spend,
                fmt(status.daily_limit),
                status.monthly_spend,
                fmt(status.monthly_limit),
            );
            serde_json::json!({"type": "command_result", "command": cmd, "message": msg})
        }
        "peers" => {
            let msg = if !state.kernel.config_ref().network_enabled {
                "OFP network disabled.".to_string()
            } else {
                match state.kernel.peer_registry_ref() {
                    Some(registry) => {
                        let peers = registry.all_peers();
                        if peers.is_empty() {
                            "No peers connected.".to_string()
                        } else {
                            peers
                                .iter()
                                .map(|p| format!("{} — {} ({:?})", p.node_id, p.address, p.state))
                                .collect::<Vec<_>>()
                                .join("\n")
                        }
                    }
                    None => "OFP peer node not started.".to_string(),
                }
            };
            serde_json::json!({"type": "command_result", "command": cmd, "message": msg})
        }
        "a2a" => {
            let agents = crate::lock_a2a_agents(state.kernel.a2a_agents());
            let msg = if agents.is_empty() {
                "No external A2A agents discovered.".to_string()
            } else {
                agents
                    .iter()
                    .map(|(url, card)| format!("{} — {}", card.name, url))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            serde_json::json!({"type": "command_result", "command": cmd, "message": msg})
        }
        "goal" => goal_command_response(state.kernel.as_ref(), agent_id, args),
        _ => serde_json::json!({"type": "error", "content": format!("Unknown command: {cmd}")}),
    }
}

/// `/goal <description> [--loop-engineering]` — create an autonomous goal and
/// start driving it.
fn goal_command_response(
    kernel: &dyn KernelApi,
    agent_id: AgentId,
    args: &str,
) -> serde_json::Value {
    let Some((description, loop_engineering)) = librefang_types::goal::parse_goal_args(args) else {
        return serde_json::json!({
            "type": "error",
            "content": librefang_channels::commands::lookup("goal")
                .map(|def| def.usage())
                .unwrap_or_default(),
        });
    };
    match create_and_start_goal(kernel, agent_id, &description, loop_engineering) {
        Ok(launch) => serde_json::json!({
            "type": "command_result",
            "command": "goal",
            "message": launch.message(&description),
            "goal_id": launch.goal_id.to_string(),
            "started": launch.started,
        }),
        Err(e) => serde_json::json!({"type": "error", "content": e}),
    }
}

// ---------------------------------------------------------------------------
// Stream Event Mapping (verbose-aware)
// ---------------------------------------------------------------------------

/// Map a stream event to a JSON value, applying verbose filtering.
fn map_stream_event(
    event: &StreamEvent,
    verbose: VerboseLevel,
    show_thinking: bool,
) -> Option<serde_json::Value> {
    match event {
        StreamEvent::TextDelta { .. } => None, // Handled by debounce buffer
        StreamEvent::ThinkingDelta { text } => {
            if show_thinking {
                Some(serde_json::json!({
                    "type": "thinking_delta",
                    "content": text,
                }))
            } else {
                None
            }
        }
        StreamEvent::ToolUseStart { id, name } => Some(serde_json::json!({
            "type": "tool_start",
            "id": id,
            "tool": name,
        })),
        StreamEvent::ToolUseEnd { name, input, .. } if name == "canvas_present" => {
            let html = input.get("html").and_then(|v| v.as_str()).unwrap_or("");
            let title = input
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Canvas");
            Some(serde_json::json!({
                "type": "canvas",
                "canvas_id": uuid::Uuid::new_v4().to_string(),
                "html": html,
                "title": title,
            }))
        }
        StreamEvent::ToolUseEnd { id, name, input } => match verbose {
            VerboseLevel::Off => None,
            VerboseLevel::On => {
                let input_preview: String = serde_json::to_string(input)
                    .unwrap_or_default()
                    .chars()
                    .take(100)
                    .collect();
                Some(serde_json::json!({
                    "type": "tool_end",
                    "id": id,
                    "tool": name,
                    "input": input_preview,
                }))
            }
            VerboseLevel::Full => {
                let input_preview: String = serde_json::to_string(input)
                    .unwrap_or_default()
                    .chars()
                    .take(500)
                    .collect();
                Some(serde_json::json!({
                    "type": "tool_end",
                    "id": id,
                    "tool": name,
                    "input": input_preview,
                }))
            }
        },
        StreamEvent::ToolExecutionResult {
            name,
            result_preview,
            is_error,
        } => match verbose {
            VerboseLevel::Off => Some(serde_json::json!({
                "type": "tool_result",
                "tool": name,
                "is_error": is_error,
            })),
            VerboseLevel::On => {
                let truncated: String = result_preview.chars().take(200).collect();
                Some(serde_json::json!({
                    "type": "tool_result",
                    "tool": name,
                    "result": truncated,
                    "is_error": is_error,
                }))
            }
            VerboseLevel::Full => Some(serde_json::json!({
                "type": "tool_result",
                "tool": name,
                "result": result_preview,
                "is_error": is_error,
            })),
        },
        StreamEvent::PhaseChange { phase, detail } => {
            // Special case: `response_complete` fires when the LLM has emitted
            // the final text but the agent loop is still doing post-processing
            // (session save, proactive memory). Map to an early `typing:stop`
            // so the dashboard can unblock the input while the later
            // `response` event (with tokens/cost) is still in flight.
            if phase == PHASE_RESPONSE_COMPLETE {
                Some(serde_json::json!({
                    "type": "typing",
                    "state": "stop",
                }))
            } else {
                Some(serde_json::json!({
                    "type": "phase",
                    "phase": phase,
                    "detail": detail,
                }))
            }
        }
        StreamEvent::Queued { admission_id } => Some(serde_json::json!({
            "type": "queued",
            "admission_id": admission_id,
        })),
        _ => None, // Skip ToolInputDelta, ContentComplete
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Flush accumulated text buffer as a single text_delta event.
///
/// Mirrors the close-on-send-failure policy of every other outbound frame
/// (#5137): a failed flush emits a 1011 close frame and is reported back to
/// the caller as `Err(WsClosed)` so the stream forwarder can break its loop.
async fn flush_text_buffer(
    sender: &Arc<Mutex<SplitSink<WebSocket, Message>>>,
    buffer: &mut String,
) -> Result<(), WsClosed> {
    if buffer.is_empty() {
        return Ok(());
    }
    let result = send_json_or_close(
        sender,
        &serde_json::json!({
            "type": "text_delta",
            "content": buffer.as_str(),
        }),
    )
    .await;
    buffer.clear();
    result
}

/// Helper to send a JSON value over WebSocket.
pub async fn send_json(
    sender: &Arc<Mutex<SplitSink<WebSocket, Message>>>,
    value: &serde_json::Value,
) -> Result<(), axum::Error> {
    // Don't send `""` on encode failure — the client would receive an empty
    // frame it can't decode and silently stall. Surface the error so the
    // caller can close the socket with a server-error code (#5137).
    let text = serde_json::to_string(value).map_err(axum::Error::new)?;
    let mut s = sender.lock().await;
    s.send(Message::Text(text.into()))
        .await
        .map_err(axum::Error::new)
}

/// Send a server-error close frame (RFC 6455 code 1011) to the peer.
///
/// Used after a `send_json` failure: the transport is already broken or the
/// payload could not be serialized, so the only useful next step is to tell
/// the client we are terminating the connection. Errors from the close write
/// itself are intentionally swallowed — by definition we are already on the
/// failure path, and the surrounding handler is about to drop the socket.
async fn close_ws_server_error(
    sender: &Arc<Mutex<SplitSink<WebSocket, Message>>>,
    reason: &'static str,
) {
    let mut s = sender.lock().await;
    let _ = s
        .send(Message::Close(Some(CloseFrame {
            code: 1011,
            reason: reason.into(),
        })))
        .await;
}

/// Sentinel type returned when a WebSocket send has failed and the socket
/// was closed with a 1011 server-error frame. Callers should propagate it
/// with `?` so the connection loop terminates promptly (#5137).
#[derive(Debug, Clone, Copy)]
pub struct WsClosed;

/// Attempt to send a JSON value; on failure, log + close the socket with a
/// 1011 server-error frame and return `Err(WsClosed)` so the caller can
/// propagate with `?`. A successful send returns `Ok(())`.
async fn send_json_or_close(
    sender: &Arc<Mutex<SplitSink<WebSocket, Message>>>,
    value: &serde_json::Value,
) -> Result<(), WsClosed> {
    match send_json(sender, value).await {
        Ok(()) => Ok(()),
        Err(e) => {
            warn!(error = %e, "WebSocket send_json failed; closing connection");
            close_ws_server_error(sender, "server send failed").await;
            Err(WsClosed)
        }
    }
}

/// Sanitize inbound user input.
///
/// - If content looks like a JSON envelope, extract the `content` field.
/// - Strip control characters (except \n, \t).
/// - Trim excessive whitespace.
fn sanitize_user_input(content: &str) -> String {
    // If content looks like a JSON envelope, try to extract the content field
    if content.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(content) {
            if let Some(inner) = val.get("content").and_then(|v| v.as_str()) {
                return sanitize_text(inner);
            }
        }
    }
    sanitize_text(content)
}

/// Strip control characters and normalize whitespace.
fn sanitize_text(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect::<String>()
        .trim()
        .to_string()
}

/// Classify a streaming/setup error into a user-friendly message.
///
/// Uses the proper LLM error classifier from `librefang_kernel::llm_errors`
/// for comprehensive 20-provider coverage with actionable advice.
// Accepts any `Display` error so this module does not have to depend on `librefang_kernel::error::KernelError` directly.
// Keeping the API↔kernel boundary thin (see #3744) — the function only ever formats and classifies the error for the WebSocket protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ClassifiedStreamingError {
    message: String,
    code: &'static str,
}

fn streaming_error(message: impl Into<String>, code: &'static str) -> ClassifiedStreamingError {
    ClassifiedStreamingError {
        message: message.into(),
        code,
    }
}

fn classify_streaming_error(err: &dyn std::fmt::Display) -> ClassifiedStreamingError {
    let inner = format!("{err}");

    // Check for agent-specific errors first (not LLM errors)
    if inner.contains("Agent not found") {
        return streaming_error(
            "Agent not found. It may have been stopped or deleted.",
            "agent_not_found",
        );
    }
    // Internal usage-budget cap (LibreFangError::QuotaExceeded), distinct from a
    // provider 429/billing error that merely contains the word "quota". Match the
    // exact thiserror Display prefix so provider strings fall through to the
    // classifier below (RateLimit / Billing), not this branch.
    if let Some(detail_start) = inner.find("Resource quota exceeded:") {
        // The kernel already computed which cap was breached and by how much — "Agent <id> exceeded hourly cost quota: $0.0123 + $0.0045 / $0.0100", i.e. spent + this call / limit.
        // Dropping that left the operator with advice to "raise the matching limit" and no way to learn which one or what it is currently set to (#7352).
        let detail = inner[detail_start + "Resource quota exceeded:".len()..].trim();
        let guidance = "Usage budget reached for this window. This is a token, cost, or tool-call cap, not a full context window \u{2014} /compact will NOT help. Wait for the relevant window to reset, or raise the matching agent resource limit in its manifest or the matching [budget] limit in config.toml.";
        let message = if detail.is_empty() {
            guidance.to_string()
        } else {
            format!("{guidance} ({detail})")
        };
        return streaming_error(&message, "budget_exceeded");
    }

    // Use the LLM error classifier for everything else
    let status = extract_status_code(&inner);
    let classified = llm_errors::classify_error(&inner, status);

    // Build a user-facing message. The classified.sanitized_message now
    // includes a redacted excerpt of the raw error (issue #493 fix), so we
    // use it as the base and only override for cases that need extra context.
    match classified.category {
        llm_errors::LlmErrorCategory::ContextOverflow => streaming_error(
            "Context is full. Try /compact or /new.",
            "context_length_exceeded",
        ),
        llm_errors::LlmErrorCategory::RateLimit => {
            let message = if let Some(delay_ms) = classified.suggested_delay_ms {
                let secs = (delay_ms / 1000).max(1);
                format!("Rate limited. Wait ~{secs}s and try again.")
            } else {
                "Rate limited. Wait a moment and try again.".to_string()
            };
            streaming_error(message, "rate_limited")
        }
        llm_errors::LlmErrorCategory::Billing => streaming_error(
            format!("Billing issue. {}", classified.sanitized_message),
            "billing_error",
        ),
        llm_errors::LlmErrorCategory::Auth => {
            // Show the actual error detail so users can diagnose (issue #493).
            // The sanitized_message already redacts secrets.
            streaming_error(classified.sanitized_message.clone(), "auth_error")
        }
        llm_errors::LlmErrorCategory::ModelNotFound => {
            let message = if inner.contains("localhost:11434") || inner.contains("ollama") {
                "Model not found on Ollama. Run `ollama pull <model>` first. Use /model to see options.".to_string()
            } else {
                format!(
                    "{}. Use /model to see options.",
                    classified.sanitized_message
                )
            };
            streaming_error(message, "model_not_found")
        }
        llm_errors::LlmErrorCategory::Format => {
            // Claude Code CLI errors have actionable messages — pass them through
            let message = if inner.contains("Claude Code CLI") || inner.contains("claude auth") {
                classified.raw_message.clone()
            } else {
                classified.sanitized_message.clone()
            };
            streaming_error(message, "format_error")
        }
        _ => streaming_error(classified.sanitized_message, "llm_error"),
    }
}

/// Try to extract an HTTP status code from an error string.
fn extract_status_code(s: &str) -> Option<u16> {
    // "API error (NNN):" — the format produced by LlmError::Api Display impl
    if let Some(idx) = s.find("API error (") {
        let after = &s[idx + 11..];
        let num: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(code) = num.parse::<u16>() {
            return Some(code);
        }
    }
    // "status: NNN"
    if let Some(idx) = s.find("status: ") {
        let after = &s[idx + 8..];
        let num: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(code) = num.parse() {
            return Some(code);
        }
    }
    // "HTTP NNN"
    if let Some(idx) = s.find("HTTP ") {
        let after = &s[idx + 5..];
        let num: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(code) = num.parse() {
            return Some(code);
        }
    }
    // "StatusCode(NNN)"
    if let Some(idx) = s.find("StatusCode(") {
        let after = &s[idx + 11..];
        let num: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(code) = num.parse() {
            return Some(code);
        }
    }
    None
}

/// Strip `<think>...</think>` blocks from model output.
///
/// Some models (MiniMax, DeepSeek, etc.) wrap their reasoning in `<think>` tags.
/// These are internal chain-of-thought and shouldn't be shown to the user.
pub fn strip_think_tags(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut remaining = text;
    while let Some(start) = remaining.find("<think>") {
        result.push_str(&remaining[..start]);
        if let Some(end) = remaining[start..].find("</think>") {
            remaining = &remaining[(start + end + 8)..]; // 8 = "</think>".len()
        } else {
            // Unclosed <think> tag — strip to end
            remaining = "";
            break;
        }
    }
    result.push_str(remaining);
    result
}

/// Extract the concatenated content of all `<think>...</think>` blocks from
/// a model response. Returns `None` when no thinking blocks are present.
///
/// Paired with [`strip_think_tags`] so callers can surface the reasoning to
/// the UI separately from the final answer.
pub fn extract_think_content(text: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    let mut remaining = text;
    while let Some(start) = remaining.find("<think>") {
        let after_open = &remaining[start + 7..]; // 7 = "<think>".len()
        if let Some(end) = after_open.find("</think>") {
            let thought = after_open[..end].trim();
            if !thought.is_empty() {
                parts.push(thought);
            }
            remaining = &after_open[end + 8..]; // 8 = "</think>".len()
        } else {
            // Unclosed — take everything after the opener as the thought.
            let thought = after_open.trim();
            if !thought.is_empty() {
                parts.push(thought);
            }
            break;
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// A queued turn must reach the browser as its own frame: without it the
    /// WS client sees a turn that opened and closed with no output.
    #[test]
    fn queued_event_maps_to_a_queued_frame() {
        let frame = map_stream_event(
            &StreamEvent::Queued {
                admission_id: "adm-1".to_string(),
            },
            VerboseLevel::On,
            false,
        )
        .expect("a queued event must produce a frame");
        assert_eq!(frame["type"], "queued");
        assert_eq!(frame["admission_id"], "adm-1");
    }

    #[test]
    fn test_ws_module_loads() {
        // Verify module compiles and loads correctly
        let _ = VerboseLevel::Off;
    }

    // ── Dashboard chat sender identity (#8409) ──────────────────────────

    fn api_user(name: &str, sentinel: bool) -> crate::middleware::AuthenticatedApiUser {
        crate::middleware::AuthenticatedApiUser {
            name: name.to_string(),
            role: crate::middleware::UserRole::Owner,
            user_id: if sentinel {
                librefang_types::agent::UserId(crate::middleware::ROOT_API_KEY_USER_ID)
            } else {
                librefang_types::agent::UserId::from_name(name)
            },
        }
    }

    const LOOPBACK: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    fn registered(names: &[&str]) -> std::collections::HashSet<librefang_types::agent::UserId> {
        names
            .iter()
            .map(|n| librefang_types::agent::UserId::from_name(n))
            .collect()
    }

    /// A per-user api key or a dashboard session whose `dashboard_user` names
    /// a real `[[users]]` entry is attributed by the caller's canonical id —
    /// the one the RBAC tool gate resolves — and the display name is the
    /// person.
    #[test]
    fn webui_sender_identity_attributes_an_authenticated_user() {
        let (sender_id, display_name) = webui_sender_identity(
            &registered(&["alice"]),
            Some(&api_user("alice", false)),
            LOOPBACK,
        );
        assert_eq!(
            sender_id,
            librefang_types::agent::UserId::from_name("alice").to_string()
        );
        assert_eq!(display_name, "alice");
    }

    /// A resolved credential that names no `[[users]]` entry — the default
    /// `dashboard_user` / `dashboard_pass` pair — must not be attributed: the
    /// kernel gate resolves nothing for that id, so stamping it would only
    /// move the sender off the client IP (peer-memory namespace, audit) while
    /// the turn still guest-gated (#8431).
    #[test]
    fn webui_sender_identity_keeps_the_client_ip_for_an_unregistered_credential() {
        let (sender_id, display_name) = webui_sender_identity(
            &registered(&["someone-else"]),
            Some(&api_user("dashboard_user", false)),
            LOOPBACK,
        );
        assert_eq!(sender_id, LOOPBACK.to_string());
        assert_eq!(display_name, "Web UI");
    }

    /// The root sentinel (master key, loopback no-auth) names no `[[users]]`
    /// entry by contract, so the raw client IP is kept — resolving the name
    /// "root" would collide with a real `[users] name = "root"` entry and the
    /// gate must keep treating this caller as unrecognised.
    #[test]
    fn webui_sender_identity_keeps_the_client_ip_for_the_root_sentinel() {
        let (sender_id, display_name) = webui_sender_identity(
            &registered(&["root"]),
            Some(&api_user("root", true)),
            LOOPBACK,
        );
        assert_eq!(sender_id, LOOPBACK.to_string());
        assert_eq!(display_name, "Web UI");
    }

    /// An unattributed legacy session carries no identity at all; same
    /// fall-through as the sentinel.
    #[test]
    fn webui_sender_identity_keeps_the_client_ip_when_unauthenticated() {
        let (sender_id, display_name) =
            webui_sender_identity(&registered(&["alice"]), None, LOOPBACK);
        assert_eq!(sender_id, LOOPBACK.to_string());
        assert_eq!(display_name, "Web UI");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn goal_command_creates_and_reports_the_goal() {
        let app = librefang_testing::TestAppState::with_builder(
            librefang_testing::MockKernelBuilder::new(),
        );
        let kernel = app.state.kernel.clone();
        let agent_id = AgentId::new();

        let response = goal_command_response(kernel.as_ref(), agent_id, "ship the release");
        assert_eq!(
            response["type"], "command_result",
            "unexpected response: {response}"
        );
        assert_eq!(response["command"], "goal");
        let goal_id = response["goal_id"].as_str().expect("goal_id missing");

        let stored = kernel
            .memory_substrate()
            .structured_get(
                librefang_types::goal::goals_storage_agent_id(),
                librefang_types::goal::GOALS_STORAGE_KEY,
            )
            .expect("goal store unreadable")
            .expect("no goals persisted");
        let goals = stored.as_array().expect("goals is not an array");
        let goal = goals
            .iter()
            .find(|g| g["id"].as_str() == Some(goal_id))
            .expect("created goal not found in the store");
        assert_eq!(goal["description"], "ship the release");
        assert_eq!(goal["agent_id"], agent_id.to_string());
        assert_eq!(goal["loop_engineering"], false);
        assert_eq!(goal["status"], "pending");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn goal_command_strips_the_loop_engineering_flag() {
        let app = librefang_testing::TestAppState::with_builder(
            librefang_testing::MockKernelBuilder::new(),
        );
        let kernel = app.state.kernel.clone();

        let response = goal_command_response(
            kernel.as_ref(),
            AgentId::new(),
            "ship the release --loop-engineering",
        );
        let goal_id = response["goal_id"].as_str().expect("goal_id missing");

        let stored = kernel
            .memory_substrate()
            .structured_get(
                librefang_types::goal::goals_storage_agent_id(),
                librefang_types::goal::GOALS_STORAGE_KEY,
            )
            .unwrap()
            .unwrap();
        let goal = stored
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["id"].as_str() == Some(goal_id))
            .expect("created goal not found in the store");
        assert_eq!(goal["description"], "ship the release");
        assert_eq!(goal["loop_engineering"], true);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn goal_command_without_a_description_returns_usage() {
        let app = librefang_testing::TestAppState::with_builder(
            librefang_testing::MockKernelBuilder::new(),
        );
        let response = goal_command_response(app.state.kernel.as_ref(), AgentId::new(), "   ");
        assert_eq!(response["type"], "error");
        assert_eq!(
            response["content"],
            "Usage: /goal <description> [--loop-engineering]"
        );
    }

    /// #6390: terminal frames echo the client's `message_id` so the dashboard can bind a late frame to the turn that owns it.
    /// Without an id the frame stays untouched — pre-correlation clients see the old shape.
    #[test]
    fn stamp_message_id_echoes_the_turn_correlation_id() {
        let stamped = stamp_message_id(
            serde_json::json!({"type": "response", "content": "hi"}),
            Some("bot-123"),
        );
        assert_eq!(stamped["message_id"], "bot-123");
        assert_eq!(stamped["type"], "response");
        assert_eq!(stamped["content"], "hi");

        let unstamped = stamp_message_id(serde_json::json!({"type": "error"}), None);
        assert!(unstamped.get("message_id").is_none());
    }

    #[test]
    fn test_extract_think_content_none_when_absent() {
        assert!(extract_think_content("plain answer").is_none());
        assert!(extract_think_content("").is_none());
    }

    #[test]
    fn test_extract_think_content_single_block() {
        let raw = "before<think>reasoning here</think>after";
        assert_eq!(
            extract_think_content(raw).as_deref(),
            Some("reasoning here")
        );
    }

    #[test]
    fn test_extract_think_content_multiple_blocks() {
        let raw = "<think>step one</think>mid<think>step two</think>end";
        assert_eq!(
            extract_think_content(raw).as_deref(),
            Some("step one\n\nstep two")
        );
    }

    #[test]
    fn test_extract_think_content_unclosed_tag() {
        let raw = "intro<think>tail thoughts never closed";
        assert_eq!(
            extract_think_content(raw).as_deref(),
            Some("tail thoughts never closed")
        );
    }

    #[test]
    fn test_extract_and_strip_are_complementary() {
        let raw = "hello <think>secret</think> world";
        assert_eq!(strip_think_tags(raw), "hello  world");
        assert_eq!(extract_think_content(raw).as_deref(), Some("secret"));
    }

    #[test]
    fn test_verbose_level_cycle() {
        assert_eq!(VerboseLevel::Off.next(), VerboseLevel::On);
        assert_eq!(VerboseLevel::On.next(), VerboseLevel::Full);
        assert_eq!(VerboseLevel::Full.next(), VerboseLevel::Off);
    }

    #[test]
    fn test_verbose_level_roundtrip() {
        for v in [VerboseLevel::Off, VerboseLevel::On, VerboseLevel::Full] {
            assert_eq!(VerboseLevel::from_u8(v as u8), v);
        }
    }

    #[test]
    fn test_verbose_level_labels() {
        assert_eq!(VerboseLevel::Off.label(), "off");
        assert_eq!(VerboseLevel::On.label(), "on");
        assert_eq!(VerboseLevel::Full.label(), "full");
    }

    // Regression for #3744: classify_streaming_error must accept any Display
    // type, so this module no longer needs to import KernelError.
    #[test]
    fn test_classify_streaming_error_accepts_any_display() {
        // A plain &str (not a KernelError) is sufficient.
        let error = classify_streaming_error(&"Agent not found");
        assert!(error.message.contains("Agent not found"));
        assert_eq!(error.code, "agent_not_found");

        // A custom Display impl also works.
        struct E;
        impl std::fmt::Display for E {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("Resource quota exceeded: example")
            }
        }
        let error = classify_streaming_error(&E);
        assert!(error.message.to_lowercase().contains("usage budget"));
        assert_eq!(error.code, "budget_exceeded");
    }

    /// The kernel names the cap and its value; the surface must not drop that.
    /// Without it the message tells an operator to raise "the matching limit" while withholding which limit and what it is set to, which is what left #7352 unanswerable from the error alone.
    #[test]
    fn test_classify_streaming_error_budget_names_the_cap_that_was_hit() {
        let error = classify_streaming_error(
            &"Resource quota exceeded: Agent scout exceeded hourly cost quota: $0.0123 + $0.0045 / $0.0100",
        );
        assert_eq!(error.code, "budget_exceeded");
        assert!(error.message.contains("Usage budget"), "{}", error.message);
        assert!(
            error.message.contains("hourly cost quota"),
            "{}",
            error.message
        );
        assert!(error.message.contains("$0.0100"), "{}", error.message);
        assert!(error.message.contains("scout"), "{}", error.message);
    }

    /// A bare prefix with no detail must still produce the guidance alone, never a dangling empty parenthetical.
    #[test]
    fn test_classify_streaming_error_budget_without_detail_is_unchanged() {
        let error = classify_streaming_error(&"Resource quota exceeded:");
        assert_eq!(error.code, "budget_exceeded");
        assert!(error.message.contains("Usage budget"));
        assert!(!error.message.contains("()"), "{}", error.message);
    }

    #[test]
    fn test_classify_streaming_error_internal_budget_is_honest() {
        // The internal LibreFangError::QuotaExceeded Display prefix maps to the
        // honest usage-budget message that does NOT recommend /compact or /new,
        // because those clear context / the in-memory token tracker, not the
        // persisted cost/usage windows that raised this error.
        let error = classify_streaming_error(
            &"Resource quota exceeded: Global hourly budget exceeded: $5 / $5",
        );
        assert!(error.message.contains("Usage budget"));
        assert!(error.message.contains("agent resource limit"));
        assert!(error.message.contains("[budget] limit"));
        // It mentions /compact only to steer the user away from it, never as a remedy.
        assert!(error.message.contains("/compact will NOT help"));
        assert!(!error.message.contains("/new"));
        assert_eq!(error.code, "budget_exceeded");
    }

    #[test]
    fn test_classify_streaming_error_provider_quota_is_rate_limited() {
        // A provider 429 that merely contains the word "quota" must NOT be
        // hijacked by the internal-budget branch; it falls through to the LLM
        // classifier and is reported as a rate limit.
        let error = classify_streaming_error(&"API error (429): You exceeded your current quota");
        assert!(error.message.contains("Rate limited"));
        assert!(!error.message.contains("Usage budget"));
        assert_eq!(error.code, "rate_limited");
    }

    #[test]
    fn test_classify_streaming_error_provider_billing() {
        // A provider 402/billing error maps to the Billing branch.
        let error = classify_streaming_error(&"API error (402): billing");
        assert!(error.message.contains("Billing issue"));
        assert_eq!(error.code, "billing_error");
    }

    #[test]
    fn test_classify_streaming_error_context_overflow_has_structured_code() {
        let error = classify_streaming_error(
            &"API error (400): This model's maximum context length is 8192 tokens",
        );
        assert_eq!(error.message, "Context is full. Try /compact or /new.");
        assert_eq!(error.code, "context_length_exceeded");
    }

    #[test]
    fn test_sanitize_user_input_plain_text() {
        assert_eq!(sanitize_user_input("hello world"), "hello world");
    }

    #[test]
    fn test_sanitize_user_input_strips_control_chars() {
        assert_eq!(sanitize_user_input("hello\x00world"), "helloworld");
        // Newlines and tabs are preserved
        assert_eq!(sanitize_user_input("hello\nworld"), "hello\nworld");
        assert_eq!(sanitize_user_input("hello\tworld"), "hello\tworld");
    }

    #[test]
    fn test_sanitize_user_input_extracts_json_content() {
        let envelope = r#"{"type":"message","content":"actual message"}"#;
        assert_eq!(sanitize_user_input(envelope), "actual message");
    }

    #[test]
    fn test_sanitize_user_input_leaves_non_envelope_json() {
        // JSON that doesn't have a content field is left as-is (after control-char stripping)
        let json = r#"{"key":"value"}"#;
        assert_eq!(sanitize_user_input(json), r#"{"key":"value"}"#);
    }

    /// Regression (#6441 follow-up): the per-IP WS slot tracker must keep the
    /// entry while any guard is alive and only remove it once the count is
    /// genuinely zero (via `remove_if`). A unique TEST-NET-3 IP isolates this
    /// from the shared global tracker.
    #[test]
    fn ws_slot_tracker_retains_entry_while_connections_live() {
        let ip: std::net::IpAddr = "203.0.113.7".parse().unwrap();
        ws_tracker().remove(&ip); // clean slate

        let g1 = try_acquire_ws_slot(ip, 2).expect("first slot");
        let g2 = try_acquire_ws_slot(ip, 2).expect("second slot");
        assert!(try_acquire_ws_slot(ip, 2).is_none(), "cap of 2 reached");

        // Dropping one guard leaves the entry present (g2 still live) — the
        // old unconditional remove could have deleted it under a race.
        drop(g1);
        assert!(
            ws_tracker().get(&ip).is_some(),
            "entry must survive while another connection is live"
        );
        // A freed slot can be re-acquired, but never beyond the cap.
        let g3 = try_acquire_ws_slot(ip, 2).expect("re-acquire freed slot");
        assert!(try_acquire_ws_slot(ip, 2).is_none(), "cap still holds at 2");

        drop(g2);
        drop(g3);
        // Back to zero → entry removed.
        let count = ws_tracker()
            .get(&ip)
            .map(|e| e.value().load(Ordering::Relaxed))
            .unwrap_or(0);
        assert_eq!(count, 0, "count must return to zero after all guards drop");
    }

    #[test]
    fn test_extract_status_code() {
        assert_eq!(extract_status_code("status: 429, body: ..."), Some(429));
        assert_eq!(
            extract_status_code("HTTP 503 Service Unavailable"),
            Some(503)
        );
        assert_eq!(extract_status_code("StatusCode(401)"), Some(401));
        assert_eq!(extract_status_code("some random error"), None);
        // LlmError::Api Display format (issue #493 fix)
        assert_eq!(
            extract_status_code("LLM driver error: API error (403): quota exceeded"),
            Some(403)
        );
        assert_eq!(
            extract_status_code("API error (401): invalid api key"),
            Some(401)
        );
    }

    #[test]
    fn test_ws_query_param_decodes_percent_encoded_values() {
        let uri: Uri = "/api/terminal/ws?token=abc%2Bdef%2Fghi%3D&cols=120"
            .parse()
            .unwrap();
        assert_eq!(
            ws_query_param(&uri, "token").as_deref(),
            Some("abc+def/ghi=")
        );
        assert_eq!(ws_query_param(&uri, "cols").as_deref(), Some("120"));
    }

    /// SECURITY (#3610): `ws_auth_token` only accepts `Authorization: Bearer`.
    /// Providing a token via `?token=` in the query string MUST be rejected
    /// (returns `None`) so that credentials are not logged in proxy access logs.
    #[test]
    fn test_ws_auth_token_header_only() {
        // Bearer header is accepted.
        let uri: Uri = "/api/terminal/ws".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer header-token".parse().unwrap());
        assert_eq!(
            ws_auth_token(&headers, &uri).as_deref(),
            Some("header-token")
        );
    }

    #[test]
    fn test_ws_auth_token_query_param_rejected() {
        // ?token= in query string must NOT be extracted (security fix #3610).
        let uri: Uri = "/api/terminal/ws?token=query-token".parse().unwrap();
        assert_eq!(ws_auth_token(&HeaderMap::new(), &uri), None);
    }

    #[test]
    fn test_ws_auth_token_no_token_returns_none() {
        let uri: Uri = "/api/terminal/ws".parse().unwrap();
        assert_eq!(ws_auth_token(&HeaderMap::new(), &uri), None);
    }

    #[test]
    fn test_percent_decode_round_trip() {
        use crate::percent_decode;
        assert_eq!(percent_decode("abc%2Bdef"), "abc+def");
        assert_eq!(percent_decode("a%2Fb%3D"), "a/b=");
        // Literal `+` is preserved (not converted to space).
        assert_eq!(percent_decode("abc+def"), "abc+def");
        // Mixed: literal `+` and percent-encoded `/` together.
        assert_eq!(percent_decode("a+b%2Fc"), "a+b/c");
        // Lowercase hex.
        assert_eq!(percent_decode("%2b%2f%3d"), "+/=");
        // Malformed escape: leave as-is.
        assert_eq!(percent_decode("%ZZ"), "%ZZ");
        // Trailing `%` with no hex pair: leave as-is.
        assert_eq!(percent_decode("abc%"), "abc%");
    }

    #[test]
    fn test_sanitize_trims_whitespace() {
        assert_eq!(sanitize_user_input("  hello  "), "hello");
    }

    #[test]
    fn test_strip_think_tags() {
        assert_eq!(
            strip_think_tags("<think>reasoning here</think>The answer is 42."),
            "The answer is 42."
        );
        assert_eq!(
            strip_think_tags("Hello <think>\nsome thinking\n</think> world"),
            "Hello  world"
        );
        assert_eq!(strip_think_tags("No thinking here"), "No thinking here");
        assert_eq!(
            strip_think_tags(
                "<think>all thinking
</think>"
            ),
            ""
        );
    }

    /// The header pair a real browser sends on a WebSocket handshake.
    ///
    /// `Origin` is the page's, `Host` is the authority from the URL the page
    /// dialled. Tests that set only `Origin` cannot exercise the self-origin rule
    /// at all, because it returns early when `Host` is absent.
    fn browser_headers(origin: &str, host: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("origin", origin.parse().unwrap());
        headers.insert("host", host.parse().unwrap());
        headers
    }

    #[test]
    fn validate_ws_origin_missing_origin_allowed() {
        let headers = HeaderMap::new();
        let result = validate_ws_origin(&headers, Some(4545), &[], false);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_ws_origin_localhost_valid() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "http://localhost:4545".parse().unwrap());
        let result = validate_ws_origin(&headers, Some(4545), &[], false);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_ws_origin_127_0_0_1_valid() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "http://127.0.0.1:4545".parse().unwrap());
        let result = validate_ws_origin(&headers, Some(4545), &[], false);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_ws_origin_ipv6_loopback_valid() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "http://[::1]:4545".parse().unwrap());
        let result = validate_ws_origin(&headers, Some(4545), &[], false);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_ws_origin_wrong_host_port_mismatch_rejected() {
        // Port mismatch: origin port 9999 != listen_port 4545
        let mut headers = HeaderMap::new();
        headers.insert("origin", "http://evil.com:9999".parse().unwrap());
        let result = validate_ws_origin(&headers, Some(4545), &[], false);
        assert!(result.is_err());
    }

    #[test]
    fn validate_ws_origin_lan_ip_addressed_to_a_different_host_rejected() {
        // A LAN IP origin is not blanket-allowed just because its port matches the
        // listen port: it is allowed only when the request was itself addressed to
        // that same address. Here the browser dialled 10.0.0.7 and the page came
        // from 192.168.1.5, which is a cross-site request.
        //
        // The `host` header is what makes this test mean anything. Without it
        // `origin_is_self` returns early and the assertion passes for a reason no
        // real browser ever produces, since every browser sends `Host`.
        let mut headers = browser_headers("http://192.168.1.5:4545", "10.0.0.7:4545");
        let result = validate_ws_origin(&headers, Some(4545), &[], false);
        assert!(result.is_err());

        // Same origin, no `Host` at all: still rejected, so the rule fails closed
        // rather than treating an absent header as a match.
        headers.remove("host");
        assert!(validate_ws_origin(&headers, Some(4545), &[], false).is_err());
    }

    #[test]
    fn validate_ws_origin_arbitrary_host_same_port_rejected() {
        // Any hostname with matching port is rejected without explicit allowed_origins,
        // and it stays rejected when the request's own `Host` header names that same
        // hostname — which is the pairing a real browser sends and the one an attacker
        // gets for free from DNS rebinding.
        let headers = browser_headers("http://myserver.local:8080", "myserver.local:8080");
        let result = validate_ws_origin(&headers, Some(8080), &[], false);
        assert!(result.is_err());
    }

    #[test]
    fn validate_ws_origin_lan_ip_allowed_via_extra_origins() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "http://192.168.1.5:4545".parse().unwrap());
        let result = validate_ws_origin(
            &headers,
            Some(4545),
            &["http://192.168.1.5:4545".to_string()],
            false,
        );
        assert!(result.is_ok());
    }

    #[test]
    fn validate_ws_origin_port_mismatch_rejected() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "http://localhost:9999".parse().unwrap());
        let result = validate_ws_origin(&headers, Some(4545), &[], false);
        assert!(result.is_err());
    }

    #[test]
    fn validate_ws_origin_https_with_default_port_allowed() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "https://localhost".parse().unwrap());
        let result = validate_ws_origin(&headers, Some(443), &[], false);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_ws_origin_extra_origins_valid() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "http://my.domain.com:8080".parse().unwrap());
        let result = validate_ws_origin(
            &headers,
            Some(4545),
            &["http://my.domain.com:8080".to_string()],
            false,
        );
        assert!(result.is_ok());
    }

    #[test]
    fn validate_ws_origin_extra_origins_scheme_mismatch() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "http://my.domain.com".parse().unwrap());
        let result = validate_ws_origin(
            &headers,
            Some(4545),
            &["https://my.domain.com".to_string()],
            false,
        );
        assert!(result.is_err());
    }

    #[test]
    fn validate_ws_origin_wildcard_allows_any_http_origin() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "http://evil.example:9999".parse().unwrap());
        // Wildcard + allow_remote=false should be rejected
        let result = validate_ws_origin(&headers, Some(4545), &["*".to_string()], false);
        assert!(result.is_err());
        // Wildcard + allow_remote=true should be allowed
        let result = validate_ws_origin(&headers, Some(4545), &["*".to_string()], true);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_ws_origin_wildcard_allows_any_https_origin() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "https://evil.example".parse().unwrap());
        // Wildcard + allow_remote=false should be rejected
        let result = validate_ws_origin(&headers, Some(4545), &["*".to_string()], false);
        assert!(result.is_err());
        // Wildcard + allow_remote=true should be allowed
        let result = validate_ws_origin(&headers, Some(4545), &["*".to_string()], true);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_ws_origin_wildcard_rejects_non_http_scheme() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "file://evil.example".parse().unwrap());
        let result = validate_ws_origin(&headers, Some(4545), &["*".to_string()], true);
        assert!(result.is_err());
    }

    #[test]
    fn validate_ws_origin_wildcard_rejects_malformed_origin() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "not-a-url".parse().unwrap());
        let result = validate_ws_origin(&headers, Some(4545), &["*".to_string()], true);
        assert!(result.is_err());
    }

    #[test]
    fn validate_ws_origin_accepts_the_servers_own_lan_origin() {
        // The reported defect from #7777, reduced: a daemon bound to 0.0.0.0:4545
        // and opened at http://192.168.1.161:4545 must accept its own dashboard's
        // socket with nothing configured.
        let headers = browser_headers("http://192.168.1.161:4545", "192.168.1.161:4545");
        assert!(validate_ws_origin(&headers, Some(4545), &[], false).is_ok());
    }

    #[test]
    fn validate_ws_origin_self_rule_matches_ipv6_literal_host() {
        // Both sides go through `Url`, so the comparison is on the parsed address
        // and the bracket/zero-compression spelling does not have to agree.
        let headers = browser_headers("http://[fd00::1]:4545", "[fd00:0:0:0:0:0:0:1]:4545");
        assert!(validate_ws_origin(&headers, Some(4545), &[], false).is_ok());
    }

    #[test]
    fn validate_ws_origin_self_rule_holds_on_a_port_other_than_listen_port() {
        // Port-mapped or proxied to a different external port: the rule compares the
        // origin against the request's own `Host`, not against `listen_port`.
        let headers = browser_headers("http://192.168.1.161:8443", "192.168.1.161:8443");
        assert!(validate_ws_origin(&headers, Some(4545), &[], false).is_ok());
    }

    #[test]
    fn validate_ws_origin_self_rule_bridges_a_portless_host_header() {
        // `Host` omits the port on the scheme default, so the origin's scheme supplies it.
        let headers = browser_headers("https://192.168.1.161", "192.168.1.161");
        assert!(validate_ws_origin(&headers, Some(4545), &[], false).is_ok());
    }

    #[test]
    fn validate_ws_origin_self_rule_requires_the_same_port() {
        let headers = browser_headers("http://192.168.1.161:4545", "192.168.1.161:9999");
        assert!(validate_ws_origin(&headers, Some(4545), &[], false).is_err());
    }

    #[test]
    fn validate_ws_origin_rebound_hostname_rejected_unless_explicitly_allowed() {
        // The DNS-rebinding case, and the reason the implicit allow is restricted to
        // IP literals. The attacker serves a page from a name they own, rebinds that
        // name to this daemon's address, and the browser then sends matching `Host`
        // and `Origin` with nothing forged. Equality here is not evidence that this
        // daemon served the page, so it must not open the socket.
        let headers = browser_headers("http://attacker.example:4545", "attacker.example:4545");
        assert!(
            validate_ws_origin(&headers, Some(4545), &[], false).is_err(),
            "matching Host and Origin on a hostname must not imply same-origin"
        );

        // The escape hatch for a legitimate hostname deployment: list it.
        assert!(validate_ws_origin(
            &headers,
            Some(4545),
            &["http://attacker.example:4545".to_string()],
            false,
        )
        .is_ok());
    }

    #[test]
    fn validate_ws_origin_tls_proxy_hostname_requires_explicit_cors_origin() {
        // A dashboard behind a TLS terminator is a hostname deployment and is not
        // covered by the self rule, however exactly `Host` and `Origin` agree.
        // Nothing distinguishes it from the rebinding case above at this layer, so
        // the operator names the origin instead.
        let headers = browser_headers("https://dash.example.com", "dash.example.com");
        assert!(validate_ws_origin(&headers, Some(4545), &[], false).is_err());
        assert!(validate_ws_origin(
            &headers,
            Some(4545),
            &["https://dash.example.com".to_string()],
            false,
        )
        .is_ok());
    }

    #[test]
    fn validate_ws_origin_cross_site_origin_carrying_our_host_rejected() {
        // The #3731 guard: a cross-site page reaching this daemon sends its own
        // Origin next to our Host, so the two differ and the self rule declines.
        let headers = browser_headers("http://evil.example", "192.168.1.161:4545");
        assert!(validate_ws_origin(&headers, Some(4545), &[], false).is_err());
    }

    #[test]
    fn validate_ws_origin_self_rule_ignores_x_forwarded_host() {
        // `X-Forwarded-Host` is attacker-controlled unless the peer is a verified
        // proxy, and this function has no view of the peer.
        let mut headers = browser_headers("http://192.168.1.161:4545", "10.0.0.7:4545");
        headers.insert("x-forwarded-host", "192.168.1.161:4545".parse().unwrap());
        assert!(validate_ws_origin(&headers, Some(4545), &[], false).is_err());
    }

    #[test]
    fn validate_ws_origin_self_rule_ignores_a_malformed_host_header() {
        let headers = browser_headers("http://192.168.1.161:4545", "not a host::");
        assert!(validate_ws_origin(&headers, Some(4545), &[], false).is_err());
    }

    #[test]
    fn detect_locality_direct_loopback() {
        use std::net::SocketAddr;
        let addr: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let headers = HeaderMap::new();
        let locality = detect_connection_locality(&addr, &headers);
        assert!(locality.is_local());
        assert!(!locality.is_proxied);
        assert!(locality.forwarded_ip.is_none());
    }

    #[test]
    fn detect_locality_loopback_with_xff() {
        use std::net::SocketAddr;
        let addr: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "8.8.8.8".parse().unwrap());
        let locality = detect_connection_locality(&addr, &headers);
        assert!(!locality.is_local());
        assert!(locality.is_proxied);
    }

    #[test]
    fn detect_locality_direct_remote() {
        use std::net::SocketAddr;
        let addr: SocketAddr = "8.8.8.8:12345".parse().unwrap();
        let headers = HeaderMap::new();
        let locality = detect_connection_locality(&addr, &headers);
        assert!(!locality.is_local());
        assert!(!locality.is_proxied);
    }

    #[test]
    fn detect_locality_ipv6_loopback() {
        use std::net::SocketAddr;
        let addr: SocketAddr = "[::1]:12345".parse().unwrap();
        let headers = HeaderMap::new();
        let locality = detect_connection_locality(&addr, &headers);
        assert!(locality.is_local());
    }

    #[test]
    fn detect_locality_x_real_ip_sets_forwarded() {
        use std::net::SocketAddr;
        let addr: SocketAddr = "10.0.0.1:12345".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", "1.2.3.4".parse().unwrap());
        let locality = detect_connection_locality(&addr, &headers);
        assert!(locality.is_proxied);
        assert_eq!(locality.forwarded_ip.unwrap().to_string(), "1.2.3.4");
    }

    #[test]
    fn detect_locality_xff_first_ip_parsed() {
        use std::net::SocketAddr;
        let addr: SocketAddr = "10.0.0.1:12345".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            "1.1.1.1, 8.8.8.8, 9.9.9.9".parse().unwrap(),
        );
        let locality = detect_connection_locality(&addr, &headers);
        assert_eq!(locality.forwarded_ip.unwrap().to_string(), "1.1.1.1");
    }

    #[test]
    fn issue_3610_query_token_visibility_helper() {
        // Regression: ws_query_param still surfaces a `?token=` parameter so
        // upgrade handlers can fail-closed on it (#3610). The helper itself is
        // not the security boundary — the handler must reject — but if this
        // ever returns None for a present `token` param the fail-closed gate
        // would silently degrade.
        let uri: Uri = "/api/terminal/ws?token=leaked".parse().unwrap();
        assert_eq!(ws_query_param(&uri, "token").as_deref(), Some("leaked"));
        let uri: Uri = "/api/terminal/ws?cols=120".parse().unwrap();
        assert_eq!(ws_query_param(&uri, "token"), None);
    }

    /// The mid-turn branch answers this frame itself instead of deferring it,
    /// so the predicate has to be the message *type* and nothing else. A
    /// substring match would answer a chat message that merely says "ping" and
    /// swallow it: the operator's message would never reach the agent, and the
    /// client would get a `pong` it never asked for.
    #[test]
    fn liveness_ping_is_recognised_by_type_not_by_content() {
        assert!(is_liveness_ping(r#"{"type":"ping"}"#));
        assert!(is_liveness_ping(r#"{"type": "ping", "id": 7}"#));

        // A real turn that happens to be about pings.
        assert!(!is_liveness_ping(
            r#"{"type":"message","content":"ping the server and tell me the latency"}"#
        ));
        assert!(!is_liveness_ping(r#"{"type":"message","content":"ping"}"#));
        // `type` nested somewhere else must not count.
        assert!(!is_liveness_ping(
            r#"{"type":"command","args":{"type":"ping"}}"#
        ));

        // Shapes the loop can legitimately receive.
        assert!(!is_liveness_ping("ping"));
        assert!(!is_liveness_ping(""));
        assert!(!is_liveness_ping("{not json"));
        assert!(!is_liveness_ping(r#"{"type":42}"#));
    }

    /// The per-message `reasoning_effort` (#8591) is an open token, not a
    /// four-value enum: an absent key inherits, a malformed token is a client
    /// error, and an open-vocabulary token travels verbatim. The deprecated
    /// `reasoning_mode` key is accepted; `reasoning_effort` wins when a frame
    /// carries both.
    #[test]
    fn parse_reasoning_effort_accepts_the_open_vocabulary() {
        // Absent / null → inherit.
        assert_eq!(
            parse_reasoning_effort(&serde_json::json!({})).unwrap(),
            None
        );
        assert_eq!(
            parse_reasoning_effort(&serde_json::json!({"reasoning_effort": null})).unwrap(),
            None
        );

        // Legacy four plus the rungs the enum could not express.
        for token in ["none", "low", "medium", "high", "xhigh", "max", "minimal"] {
            let parsed = parse_reasoning_effort(&serde_json::json!({"reasoning_effort": token}))
                .unwrap()
                .expect("token present");
            assert_eq!(parsed.as_str(), token, "token {token}");
        }

        // Deprecated alias key: accepted, and the canonical key wins.
        assert_eq!(
            parse_reasoning_effort(&serde_json::json!({"reasoning_mode": "medium"}))
                .unwrap()
                .expect("alias token present")
                .as_str(),
            "medium",
        );
        assert_eq!(
            parse_reasoning_effort(
                &serde_json::json!({"reasoning_mode": "low", "reasoning_effort": "xhigh"})
            )
            .unwrap()
            .expect("token present")
            .as_str(),
            "xhigh",
            "the canonical key must win over the alias",
        );

        // Malformed input is rejected loudly rather than dropped.
        for bad in [
            serde_json::json!({"reasoning_effort": ""}),
            serde_json::json!({"reasoning_effort": "high low"}),
            serde_json::json!({"reasoning_effort": 3}),
        ] {
            assert!(
                parse_reasoning_effort(&bad).is_err(),
                "frame {bad} must be rejected"
            );
        }
    }
}
