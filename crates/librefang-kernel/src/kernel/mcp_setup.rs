//! Cluster pulled out of mod.rs in #4713 phase 3c.
//!
//! Hosts the MCP (Model Context Protocol) server lifecycle: initial
//! connection, disconnect/retry on failure, hot-reload of the server
//! list after config changes, and the long-running health-monitor
//! loop that watches for stalled / dead connections.
//!
//! Sibling submodule of `kernel::mod`. The public methods retain their
//! existing visibility (they're called from the API crate and config-
//! reload paths). `run_mcp_health_loop` is bumped to `pub(crate)` so
//! the spawn site in `kernel::mod` can reach it after the move.

use std::sync::Arc;

use super::*;
use crate::McpSubsystemApi;

/// Sentinel `McpConnection::connect` returns instead of an error message when the server
/// answered 401 and supports OAuth: the PKCE flow is UI-driven, so the daemon only records
/// the state and waits. Not a connect failure, and both readers in this module have to
/// recognise it — named once here rather than spelled out at each site.
const OAUTH_NEEDS_AUTH: &str = "OAUTH_NEEDS_AUTH";

/// How many configured MCP servers a bootstrap or hot-reload walk dials at once.
///
/// Bounded rather than unbounded because every `stdio` server is a process spawn — some are `npx -y` launchers that resolve a package on a cold cache — and 22 simultaneous spawns on the daemon's boot path are an outage of their own.
/// Four is the compromise between the serial walk this replaces and that spike: a stall now costs one of four slots for at most `MCP_INITIALIZE_TIMEOUT` (120 s) instead of blocking every server behind it indefinitely (#8864), and a healthy list still walks in roughly a quarter of the serial time.
const MAX_CONCURRENT_MCP_CONNECTS: usize = 4;

/// Coerce the trait-borrowed `Arc<dyn McpOAuthProvider + Send + Sync>` to
/// the unsized `Arc<dyn McpOAuthProvider>` that `McpServerConfig` expects.
fn oauth_provider_clone(
    kernel: &LibreFangKernel,
) -> Arc<dyn librefang_runtime::mcp_oauth::McpOAuthProvider> {
    let with_bounds: Arc<dyn librefang_runtime::mcp_oauth::McpOAuthProvider + Send + Sync> =
        Arc::clone(kernel.oauth_provider_ref());
    with_bounds
}

/// Why [`LibreFangKernel::reconnect_mcp_server`] did not produce a live connection.
///
/// Typed rather than a formatted `String` so the API layer can answer with the right status without matching on prose.
/// Every one of these used to arrive as `Err(String)` and left `POST /api/mcp/servers/{name}/reconnect` no choice but 500 — including [`Self::ConnectFailed`], which is an external dependency that did not answer and is not a fault of this daemon at all.
///
/// The variants carry only what is safe to hand a caller.
/// A raw MCP error can quote a URL with a token in its query or an authenticated server's response body, which is why the route still refuses to echo one; [`Self::ConnectFailed`] instead names the failure class and the endpoint an operator configured themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpReconnectError {
    /// No entry with this id exists in the effective server set.
    NotConfigured { id: String },
    /// The entry exists but declares no transport, so there is nothing to dial.
    NoTransport { id: String },
    /// The server is in [`McpAuthState::NeedsAuth`](librefang_runtime::mcp_oauth::McpAuthState::NeedsAuth) and the operator has not completed the OAuth flow.
    NeedsAuth { id: String },
    /// The connection attempt reached [`McpConnection::connect`](librefang_runtime::mcp::McpConnection::connect) and failed — a process that would not spawn, a handshake that never completed, an endpoint that refused.
    ///
    /// The underlying error text stays in the `ERROR` log and in `GET /api/mcp/health`'s `last_error`; what travels here is the class plus [`transport`](Self::transport_kind) and [`target`](Self::target).
    ConnectFailed {
        id: String,
        /// Transport kind as configured: `stdio`, `sse`, `http` or `http_compat`.
        transport: &'static str,
        /// The dialed endpoint with its secret-bearing parts removed — see [`connect_target`].
        target: String,
    },
}

impl McpReconnectError {
    /// Transport kind, when the failure got far enough to know one.
    pub fn transport_kind(&self) -> Option<&'static str> {
        match self {
            Self::ConnectFailed { transport, .. } => Some(transport),
            _ => None,
        }
    }

    /// The scrubbed endpoint, when the failure got far enough to have dialed one.
    pub fn target(&self) -> Option<&str> {
        match self {
            Self::ConnectFailed { target, .. } => Some(target),
            _ => None,
        }
    }
}

impl std::fmt::Display for McpReconnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfigured { id } => write!(f, "No MCP config found for server '{id}'"),
            Self::NoTransport { id } => write!(f, "MCP server '{id}' has no transport configured"),
            Self::NeedsAuth { id } => write!(
                f,
                "MCP server '{id}' requires OAuth authorization before reconnecting"
            ),
            Self::ConnectFailed {
                id,
                transport,
                target,
            } => write!(
                f,
                "MCP server '{id}' did not answer over {transport} transport ({target})"
            ),
        }
    }
}

impl std::error::Error for McpReconnectError {}

/// Transport kind label for [`McpReconnectError::ConnectFailed`] and the audit entry.
///
/// Exhaustive rather than a literal at each construction site so a new `McpTransport` variant fails to compile instead of silently reporting the wrong kind.
///
/// Keyed on the runtime `McpTransport` rather than the config-side `McpTransportEntry` so the one pair of helpers serves both callers: the typed error, which still holds the config entry, and `connect_mcp_wired`, which has already translated it.
pub(super) fn transport_kind(transport: &librefang_runtime::mcp::McpTransport) -> &'static str {
    use librefang_runtime::mcp::McpTransport;
    match transport {
        McpTransport::Stdio { .. } => "stdio",
        McpTransport::Sse { .. } => "sse",
        McpTransport::Http { .. } => "http",
        McpTransport::HttpCompat { .. } => "http_compat",
    }
}

/// What was dialed, with the parts that can carry a credential removed.
///
/// For `stdio` that is the program name **without its arguments** — `npx`, not `npx -y @scope/server --token=…`.
/// For the URL transports it is scheme, host and port only: no path, no query, no userinfo.
/// Both halves are values the operator typed into their own MCP config and can already read back from `GET /api/mcp/servers`; the arguments and the query string are where a token actually lives, so they stay out.
///
/// A URL that will not parse degrades to its scheme (or `invalid-url`) rather than falling back to the raw string, because the whole point is that the raw string is the thing that may hold the secret.
///
/// **The asymmetry is deliberate**: a URL loses its path, a `stdio` command keeps its own.
/// A `command` like `/opt/secrets/mcp-abc123/bin/server` therefore travels in full.
/// The two paths are not the same kind of thing — a URL path is chosen by the server operator and routinely carries session or token segments, while the command path is what the local operator typed as the program to run and *is* the answer to "which server failed", the one detail that makes a stdio failure actionable at all.
/// Dropping it to a bare basename would leave two servers running `server` from different directories indistinguishable.
pub(super) fn connect_target(transport: &librefang_runtime::mcp::McpTransport) -> String {
    use librefang_runtime::mcp::McpTransport;
    match transport {
        McpTransport::Stdio { command, .. } => command.clone(),
        McpTransport::Sse { url } | McpTransport::Http { url } => scrub_url(url),
        McpTransport::HttpCompat { base_url, .. } => scrub_url(base_url),
    }
}

/// Reduce a URL to `scheme://host[:port]`, dropping userinfo, path, query and fragment.
///
/// Built up from `scheme()` and `host_str()` rather than taken from `Url::authority()`, which would be the obvious way to fold these three lines into one: `authority()` **includes** `user:password@`, so that refactor would silently start leaking userinfo.
/// `raw_reconnect_error_never_reaches_the_client` covers that with a userinfo fixture.
fn scrub_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => match parsed.host_str() {
            Some(host) => match parsed.port() {
                Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
                None => format!("{}://{host}", parsed.scheme()),
            },
            None => parsed.scheme().to_string(),
        },
        Err(_) => "invalid-url".to_string(),
    }
}

/// What [`LibreFangKernel::connect_mcp_server_entry`] did with one configured server.
///
/// The connect paths differ only in how they *word* an outcome, so the outcome travels back to them and the side effects stay in one place.
enum McpConnectOutcome {
    /// A live connection was published; `tools` is how many tools it contributed.
    Connected { tools: usize },
    /// Another connect path already holds a live connection for this server, so this dial was skipped.
    AlreadyConnected,
    /// The server is in `NeedsAuth` — either already was, or just answered 401 and wants the UI-driven OAuth flow.
    /// Not a failure: the caller must not report it as one, or a server waiting for a sign-in reads as broken on every boot.
    NeedsAuth,
    /// The entry declares no transport, so there is nothing to dial.
    NoTransport,
    /// The server is no longer in the effective list — removed or renamed while this walk was in flight.
    NotConfigured,
    /// The dial failed; the error has already reached the health monitor and the audit log.
    Failed { error: String },
}

impl LibreFangKernel {
    /// Connect an MCP server and wire its transport-health reporter (#7963).
    ///
    /// Every connect site in the kernel goes through here rather than calling `McpConnection::connect` directly, because a connection built without a reporter silently loses auto-reconnect: its tool-call failures reach no health record, so `should_reconnect` never fires and the server stays wedged until the daemon restarts.
    /// That was the whole of #7963, and one choke point is what keeps a future connect site from reintroducing it.
    ///
    /// `pub(super)` because the fifth connect site — the per-agent workspace-scoped pool in `accessors.rs` — lives in a sibling module and needs the same wiring.
    pub(super) async fn connect_mcp_wired(
        &self,
        config: librefang_runtime::mcp::McpServerConfig,
    ) -> Result<librefang_runtime::mcp::McpConnection, String> {
        let reporter = crate::mcp_health_reporter::KernelMcpHealthReporter::shared(Arc::clone(
            &self.mcp.mcp_health,
        ));
        let name = config.name.clone();
        let transport = transport_kind(&config.transport);
        let target = connect_target(&config.transport);
        librefang_runtime::mcp::McpConnection::connect(config)
            .await
            .map(|conn| conn.with_health_reporter(reporter))
            .inspect_err(|e| {
                // `OAUTH_NEEDS_AUTH` is not a failure: it is the connect path's signal
                // that the server answered 401 and the PKCE flow belongs to the UI, which
                // `connect_mcp_servers` turns into `McpAuthState::NeedsAuth` one frame up.
                // Auditing it as a connect failure would mark a server that is working
                // exactly as designed as broken, once per boot and once per reload for as
                // long as the operator has not signed in.
                if e != OAUTH_NEEDS_AUTH {
                    self.audit_mcp_connect_failure(&name, transport, &target);
                }
            })
    }

    /// Record a failed MCP connect in the audit trail so it reaches the dashboard's Logs page.
    ///
    /// Until this existed the only trace of an MCP server that would not start was a `tracing` `ERROR` in the daemon's journal.
    /// The Logs page reads `GET /api/audit/recent`, and `/api/logs/stream` streams the same audit entries — neither has ever carried the daemon's `tracing` output — so the screen an operator opens when something breaks was empty by construction while the daemon was writing errors.
    /// Emitting here rather than at the HTTP handler covers every connect path at once: boot, `reload_mcp_servers`, the operator's reconnect, the health loop's auto-reconnect and the per-agent pool in `accessors.rs` all funnel through this one method, which the #7963 drift guard already forces them to.
    ///
    /// `outcome` leads with `error` because that is what the dashboard's `auditLogLevel` reads to colour a row — the level is derived from the outcome text, not from the action.
    ///
    /// **This does not flood the audit log**, which is the reason it needs no rate limiting: `reconnect_attempts` is reset only by `mark_ok`, and `should_reconnect` requires it to stay under `max_reconnect_attempts` (10), so a server that is permanently broken contributes roughly eleven entries per daemon lifetime plus one per operator click.
    fn audit_mcp_connect_failure(&self, name: &str, transport: &'static str, target: &str) {
        use crate::MeteringSubsystemApi;
        MeteringSubsystemApi::audit_log(self).record(
            "system",
            crate::audit::AuditAction::McpConnect,
            format!("MCP server '{name}' ({transport}: {target})"),
            "error: connect failed",
        );
    }

    async fn mcp_connection_requires_auth(&self, server_name: &str) -> bool {
        matches!(
            self.mcp.mcp_auth_states.lock().await.get(server_name),
            Some(librefang_runtime::mcp_oauth::McpAuthState::NeedsAuth)
        )
    }

    /// Whether this server already holds a live connection in the daemon-global pool.
    async fn mcp_connection_is_live(&self, server_name: &str) -> bool {
        self.mcp
            .mcp_connections
            .lock()
            .await
            .iter()
            .any(|c| c.name() == server_name)
    }

    /// Translate a configured MCP server entry into the config the transport layer dials.
    ///
    /// `None` means the entry declares no transport, so there is nothing to dial.
    /// The transport kind and its credential-scrubbed target come back alongside because [`Self::reconnect_mcp_server`] has to name both in [`McpReconnectError::ConnectFailed`] *after* the config has moved into the dial, and re-deriving them there would be a second match to keep in step with this one.
    fn mcp_server_config_from_entry(
        self: &Arc<Self>,
        server_config: &librefang_types::config::McpServerConfigEntry,
    ) -> Option<(
        librefang_runtime::mcp::McpServerConfig,
        &'static str,
        String,
    )> {
        use librefang_runtime::mcp::{McpServerConfig, McpTransport};
        use librefang_types::config::McpTransportEntry;

        let dialed = match server_config.transport.as_ref()? {
            McpTransportEntry::Stdio { command, args } => McpTransport::Stdio {
                command: command.clone(),
                args: args.clone(),
            },
            McpTransportEntry::Sse { url } => McpTransport::Sse { url: url.clone() },
            McpTransportEntry::Http { url } => McpTransport::Http { url: url.clone() },
            McpTransportEntry::HttpCompat {
                base_url,
                headers,
                tools,
            } => McpTransport::HttpCompat {
                base_url: base_url.clone(),
                headers: headers.clone(),
                tools: tools.clone(),
            },
        };
        let kind = transport_kind(&dialed);
        let target = connect_target(&dialed);

        Some((
            McpServerConfig {
                name: server_config.name.clone(),
                transport: dialed,
                timeout_secs: server_config.timeout_secs,
                env: server_config.env.clone(),
                headers: server_config.headers.clone(),
                oauth_provider: Some(oauth_provider_clone(self)),
                oauth_config: server_config.oauth.clone(),
                taint_scanning: server_config.taint_scanning,
                taint_policy: server_config.taint_policy.clone(),
                taint_rule_sets: self.snapshot_taint_rules(),
                roots: self.mcp_roots_for_server(server_config),
            },
            kind,
            target,
        ))
    }

    /// Publish a freshly dialled connection: it joins the pool, its tools join the cache, and the server is marked healthy.
    ///
    /// The two pool steps share the `mcp_connections` lock, because [`Self::take_mcp_connections`] rebuilds the tool cache from whatever the pool holds.
    /// A cache extension that is not ordered against that rebuild can be wiped by a rebuild that started between the extension and the push, which leaves a live server whose tools no agent can call.
    ///
    /// `report_ok` belongs here and not to the callers: it is the only thing that moves a health record to `Ready`, and `GET /api/mcp/servers` derives `total_connected` from that status, so a connect path that skipped it would leave a healthy server indistinguishable from one nobody had dialled — the exact reading #8864 was diagnosed from.
    /// Returns the connection's tool count.
    async fn publish_mcp_connection(&self, conn: librefang_runtime::mcp::McpConnection) -> usize {
        let tool_count = conn.tools().len();
        let name = conn.name().to_string();
        let mut conns = self.mcp.mcp_connections.lock().await;
        if let Ok(mut tools) = self.mcp.mcp_tools.lock() {
            tools.extend(conn.tools().iter().cloned());
            self.mcp
                .mcp_generation
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        conns.push(conn);
        self.mcp.mcp_health.report_ok(&name, tool_count);
        tool_count
    }

    /// Dial one configured MCP server and publish it if it answers.
    ///
    /// Holds the barrier's read side and that server's own connect lock for the whole dial, and reads the config from `effective_mcp_servers` while it holds both.
    /// The read side is what makes that read authoritative: a list swap needs the write side, so neither a hot reload nor another reload can replace or delete this entry while the dial is in flight, and a walk that snapshotted its server list minutes ago cannot publish a connection for a server an operator has since removed (#8864).
    /// The guard is here rather than around a whole walk because a boot walk lasts as long as its slowest handshake, and a queued writer would then park every reader behind it — the `/reconnect` stall this issue is about, in a narrower window.
    ///
    /// "Needs auth" and "already connected" are re-checked under those locks: two paths can both find a server unconnected before either dials, and the loser has to discover that it lost instead of publishing a second connection for the same name.
    ///
    /// Every side effect the connect paths share lives here so they cannot drift apart: the OAuth sentinel becomes `NeedsAuth`, a failure reaches the health monitor, a success reaches the pool, the tool cache and the health record.
    /// Logging stays with the caller, which is the only part the boot, hot-reload and OAuth-retry paths word differently.
    async fn connect_mcp_server_entry(self: &Arc<Self>, server_name: &str) -> McpConnectOutcome {
        let _barrier = self.mcp.mcp_connect_barrier.read().await;
        let server_op = self.mcp.connection_lock(server_name);
        let _server_op = server_op.lock().await;

        let server_config = {
            let effective = self
                .mcp
                .effective_mcp_servers
                .read()
                .unwrap_or_else(|e| e.into_inner());
            effective.iter().find(|s| s.name == server_name).cloned()
        };
        let Some(server_config) = server_config else {
            return McpConnectOutcome::NotConfigured;
        };
        if self.mcp_connection_requires_auth(server_name).await {
            // Parked here too, not only in the sentinel arm below: reaching this arm means an earlier attempt already recorded `NeedsAuth`, so the server is waiting on a sign-in, and a record an earlier failure left in `Error` would keep the health loop retrying something it cannot connect.
            self.mcp.mcp_health.mark_awaiting_auth(server_name);
            return McpConnectOutcome::NeedsAuth;
        }
        if self.mcp_connection_is_live(server_name).await {
            return McpConnectOutcome::AlreadyConnected;
        }
        let Some((mcp_config, _, _)) = self.mcp_server_config_from_entry(&server_config) else {
            return McpConnectOutcome::NoTransport;
        };

        match self.connect_mcp_wired(mcp_config).await {
            Ok(conn) => McpConnectOutcome::Connected {
                tools: self.publish_mcp_connection(conn).await,
            },
            Err(e) => {
                // The OAuth-needed signal is not a connect failure: the server answered 401 and the PKCE flow belongs to the UI, which records the state and waits for the operator.
                // Reporting it as one would put a working-as-designed server into `Error`, which is also what makes the health loop tear down the connection a completed sign-in just established.
                // It is parked as `Setup` instead, the status for a configured server whose credentials are the thing in the way.
                if e == OAUTH_NEEDS_AUTH {
                    info!(
                        server = %server_name,
                        "MCP server requires OAuth — waiting for UI-driven auth"
                    );
                    self.mcp.mcp_auth_states.lock().await.insert(
                        server_name.to_string(),
                        librefang_runtime::mcp_oauth::McpAuthState::NeedsAuth,
                    );
                    self.mcp.mcp_health.mark_awaiting_auth(server_name);
                    return McpConnectOutcome::NeedsAuth;
                }
                self.mcp.mcp_health.report_error(server_name, e.clone());
                McpConnectOutcome::Failed { error: e }
            }
        }
    }

    /// Connect to all configured MCP servers and cache their tool definitions.
    ///
    /// Idempotent: servers that already have a live connection are skipped.
    /// Called at boot and after hot-reload adds/updates MCP server config.
    ///
    /// Servers are dialled with bounded concurrency ([`MAX_CONCURRENT_MCP_CONNECTS`]) instead of one after another, because a server that stalls must not stop the ones behind it from ever being attempted (#8864).
    /// The walk still returns only after every server has settled, so the "MCP: N tools available" line below stays a whole-list statement.
    ///
    /// The server list read here is only a work queue: each dial re-reads the entry it is about to connect, under the barrier's read side, so a snapshot that goes stale mid-walk cannot publish a server that has since been removed or reconfigured.
    pub async fn connect_mcp_servers(self: &Arc<Self>) {
        use futures::StreamExt;

        let servers = self
            .mcp
            .effective_mcp_servers
            .read()
            .map(|s| s.clone())
            .unwrap_or_default();

        // Cheap sequential pre-pass: both checks take locks that must not be held across a dial, and every dial re-checks them under its own server lock anyway.
        let mut pending = Vec::with_capacity(servers.len());
        for server_config in servers {
            if self.mcp_connection_requires_auth(&server_config.name).await {
                continue;
            }
            // Skip servers that already have a live connection (idempotent).
            if self.mcp_connection_is_live(&server_config.name).await {
                continue;
            }
            pending.push(server_config.name);
        }

        futures::stream::iter(pending)
            .for_each_concurrent(MAX_CONCURRENT_MCP_CONNECTS, |server_name| async move {
                match self.connect_mcp_server_entry(&server_name).await {
                    McpConnectOutcome::Connected { tools } => {
                        info!(server = %server_name, tools, "MCP server connected")
                    }
                    McpConnectOutcome::Failed { error } => warn!(
                        server = %server_name,
                        error = %error,
                        "Failed to connect to MCP server"
                    ),
                    McpConnectOutcome::NoTransport => warn!(
                        name = %server_name,
                        "MCP server has no transport configured, skipping"
                    ),
                    McpConnectOutcome::NeedsAuth
                    | McpConnectOutcome::AlreadyConnected
                    | McpConnectOutcome::NotConfigured => {}
                }
            })
            .await;

        let tool_count = self.mcp.mcp_tools.lock().map(|t| t.len()).unwrap_or(0);
        if tool_count > 0 {
            info!(
                "MCP: {tool_count} tools available from {} server(s)",
                self.mcp.mcp_connections.lock().await.len()
            );
        }
    }

    /// Remove every live connection named `name`, rebuild the tool cache from the connections that remain, and return the removed ones so the caller can close them after the lock is released.
    ///
    /// The cache is rebuilt rather than pruned by the `mcp_{server}_` prefix because normalized server names can share a prefix: `github` would otherwise also match every `mcp_github_enterprise_*` tool of a still-connected `github-enterprise`.
    /// Bumps `mcp_generation` when anything was removed.
    async fn take_mcp_connections(&self, name: &str) -> Vec<librefang_runtime::mcp::McpConnection> {
        let mut conns = self.mcp.mcp_connections.lock().await;
        let mut extracted = Vec::new();
        let mut i = 0;
        while i < conns.len() {
            if conns[i].name() == name {
                extracted.push(conns.remove(i));
            } else {
                i += 1;
            }
        }
        if !extracted.is_empty() {
            if let Ok(mut tools) = self.mcp.mcp_tools.lock() {
                tools.clear();
                for conn in conns.iter() {
                    tools.extend(conn.tools().iter().cloned());
                }
            }
            self.mcp
                .mcp_generation
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        extracted
    }

    /// Disconnect an MCP server by name, removing it from the live connection list.
    ///
    /// The removed `McpConnection` is closed explicitly before this returns.
    /// Returns `true` if a connection was found and removed.
    pub async fn disconnect_mcp_server(&self, name: &str) -> bool {
        // This server's lock, not a subsystem-wide one: a connect of some other server must not delay a disconnect that a hot-reload or an operator is waiting on (#8864).
        // Taking it is still what makes "wait for the in-flight connect of *this* server before removing it" hold.
        let server_op = self.mcp.connection_lock(name);
        let _server_op = server_op.lock().await;
        // Extract the matching connection(s) so we can close them explicitly rather than relying on the implicit Drop path.
        // Explicit close ensures the underlying stdio child process is reaped before we return, which prevents subprocess leaks on hot-reload. (#3800)
        let removed_conns = self.take_mcp_connections(name).await;

        let removed = !removed_conns.is_empty();
        if removed {
            // A record still saying `Ready` after its connection is gone outlives what it described: `GET /api/mcp/health` keeps reporting the server as up with a tool count and a `connected_since`, and the catalog tile stays "ready".
            // `GET /api/mcp/servers` enumerates the live pool, so it never shows this record in the first place.
            self.mcp.mcp_health.mark_not_connected(name);
            info!(server = %name, "MCP server disconnected");

            // Close each extracted connection after releasing the lock.
            // For stdio connections this waits for the rmcp service task to
            // finish and the child process to be killed. (#3800)
            for conn in removed_conns {
                conn.close().await;
            }
        }
        removed
    }

    /// Retry connecting one MCP server after the UI-driven OAuth flow stored tokens.
    ///
    /// The dial, its guards and every shared side effect belong to `connect_mcp_server_entry`: it holds the barrier's read side, re-checks "needs auth" and "already connected" under that server's connect lock, and publishes or reports the outcome.
    /// What is left here is the wording of the outcome plus the auth state the retry ends in.
    ///
    /// No barrier guard is held around that call, and none must be: the entry takes the read side itself for the handshake, and tokio's `RwLock` is write-preferring, so a second read acquired by this task and then a third inside the entry is the deadlock its own documentation warns about — a queued writer waits for this task's read to drop while this task waits behind that writer for its next one.
    /// The auth-state write below re-acquires the read side *after* the entry returned, which keeps it ordered against a config swap without nesting one read inside another.
    pub async fn retry_mcp_connection(self: &Arc<Self>, server_name: &str) {
        match self.connect_mcp_server_entry(server_name).await {
            McpConnectOutcome::Connected { tools } => {
                info!(
                    server = %server_name,
                    tools,
                    "MCP server connected after OAuth"
                );
                self.record_mcp_auth_state(
                    server_name,
                    librefang_runtime::mcp_oauth::McpAuthState::Authorized {
                        expires_at: None,
                        tokens: None,
                    },
                )
                .await;
            }
            McpConnectOutcome::Failed { error } => {
                warn!(
                    server = %server_name,
                    error = %error,
                    "MCP server retry after OAuth failed"
                );
                self.record_mcp_auth_state(
                    server_name,
                    librefang_runtime::mcp_oauth::McpAuthState::Error {
                        message: format!("Connection failed after auth: {error}"),
                    },
                )
                .await;
            }
            McpConnectOutcome::NoTransport => {
                warn!(server = %server_name, "MCP server has no transport for retry")
            }
            McpConnectOutcome::NotConfigured => {
                warn!(server = %server_name, "MCP server config not found for retry")
            }
            // Both mean another path already answered this retry's question — the server wants a sign-in, or it just got connected.
            McpConnectOutcome::NeedsAuth | McpConnectOutcome::AlreadyConnected => {}
        }
    }

    /// Record the auth state a post-OAuth retry ended in, under the barrier's read side.
    ///
    /// The read side is what orders this write against a config swap: [`Self::reload_mcp_servers`] clears the auth state of every server it removes or reconfigures, and does so under the write side, so a retry cannot write in the middle of that.
    /// It does not make the write authoritative for a server the swap already removed — a state recorded for a name the list no longer holds stays until the name is added again, which clears it — and that residue is harmless because every reader of this map keys it by a name the config still carries.
    /// Taking the read here rather than around the dial is deliberate; see [`Self::retry_mcp_connection`].
    async fn record_mcp_auth_state(
        &self,
        server_name: &str,
        state: librefang_runtime::mcp_oauth::McpAuthState,
    ) {
        let _barrier = self.mcp.mcp_connect_barrier.read().await;
        self.mcp
            .mcp_auth_states
            .lock()
            .await
            .insert(server_name.to_string(), state);
    }

    /// Reload MCP server configs and (re)connect every server in config.toml.
    ///
    /// Called by `POST /api/mcp/reload` and by the API handlers for
    /// `POST/PUT/DELETE /api/mcp/servers[/{id}]` after they mutate config.toml.
    ///
    /// Returns the number of *newly connected* servers (not the total count).
    pub async fn reload_mcp_servers(self: &Arc<Self>) -> Result<usize, String> {
        use futures::StreamExt;

        let cfg = self.config.load_full();
        // 1. Reload the MCP catalog from disk (new templates may have landed
        //    after `registry_sync`). Atomic swap — readers never blocked.
        let catalog_count = self.mcp_catalog_reload(&cfg.home_dir);

        // 2. Effective server list = config.mcp_servers merged with the
        //    DB-backed `mcp_server_configs` table (DB wins by name), mirroring
        //    the boot-time overlay via the shared `merge_over` helper. Without
        //    this, a runtime DB write (`mcp_runtime_store = "db"`, #6113) would
        //    only take effect after a restart, and a hot-reload would drop the
        //    DB-backed servers the boot merge had applied. Empty table = the
        //    file-only list, unchanged.
        let new_configs = {
            let store = librefang_memory::McpConfigStore::new(self.memory.substrate.pool());
            match store.merge_over(cfg.mcp_servers.clone()) {
                Ok((merged, _added, _overridden)) => merged,
                Err(e) => {
                    warn!("reload_mcp_servers: failed to merge DB-backed MCP configs: {e}");
                    cfg.mcp_servers.clone()
                }
            }
        };

        // 3. Apply the new list and drop the auth state it invalidates, under the *write* side of the barrier.
        //
        // This path is itself a whole-list swap, not just a bystander: a dial holds the read side for its own handshake, so holding the write side here means nothing can be mid-connect while the list and the auth map are replaced, and no dial can start until this finishes.
        // Without it, a dial that pre-checked before the reset could publish a `NeedsAuth` for a server whose config just changed, the spawned reconnect would skip the server it found freshly connected under the old config, and two concurrent reloads could lose one list update to the other (#8864).
        let (already_connected, new_servers) = {
            let _swap = self.mcp.mcp_connect_barrier.write().await;

            let auth_state_resets = {
                let old_configs = self
                    .mcp
                    .effective_mcp_servers
                    .read()
                    .map(|servers| servers.clone())
                    .unwrap_or_default();
                let old_by_name: std::collections::HashMap<&str, _> = old_configs
                    .iter()
                    .map(|server| (server.name.as_str(), server))
                    .collect();
                let new_by_name: std::collections::HashMap<&str, _> = new_configs
                    .iter()
                    .map(|server| (server.name.as_str(), server))
                    .collect();
                let mut resets = std::collections::HashSet::new();
                for old in &old_configs {
                    match new_by_name.get(old.name.as_str()) {
                        None => {
                            resets.insert(old.name.clone());
                        }
                        Some(new)
                            if serde_json::to_value(old).ok() != serde_json::to_value(new).ok() =>
                        {
                            resets.insert(old.name.clone());
                        }
                        Some(_) => {}
                    }
                }
                for new in &new_configs {
                    if !old_by_name.contains_key(new.name.as_str()) {
                        resets.insert(new.name.clone());
                    }
                }
                resets
            };
            if !auth_state_resets.is_empty() {
                let mut auth_states = self.mcp.mcp_auth_states.lock().await;
                for name in &auth_state_resets {
                    auth_states.remove(name);
                }
            }

            // Servers that aren't already connected, and the pool as it stood before the swap.
            let already_connected: Vec<String> = self
                .mcp
                .mcp_connections
                .lock()
                .await
                .iter()
                .map(|c| c.name().to_string())
                .collect();
            let new_servers: Vec<String> = new_configs
                .iter()
                .filter(|s| !already_connected.contains(&s.name))
                .map(|s| s.name.clone())
                .collect();

            // Update the effective list; bump mcp_generation inside the same write lock so cached summaries invalidate atomically.
            if let Ok(mut effective) = self.mcp.effective_mcp_servers.write() {
                *effective = new_configs;
                self.mcp
                    .mcp_generation
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }

            (already_connected, new_servers)
        };

        // 4. Connect new servers — same bounded concurrency as the boot walk, so a reload that adds several servers is not serialised behind every single handshake (#8864).
        // By value, not `new_servers.iter()`: a borrowed item makes the stream's closure outlive-infer over one concrete lifetime, and `reload_mcp_servers` then no longer satisfies its `async fn` signature in `kernel_api.rs`.
        let connected_count = futures::stream::iter(new_servers)
            .map(|server_name| async move {
                if self.mcp_connection_requires_auth(&server_name).await {
                    return 0usize;
                }
                // Registered before the dial because `report_ok` / `report_error` only update a record that already exists.
                self.mcp.mcp_health.register(&server_name);
                match self.connect_mcp_server_entry(&server_name).await {
                    McpConnectOutcome::Connected { tools } => {
                        info!(
                            server = %server_name,
                            tools,
                            "MCP server connected (hot-reload)"
                        );
                        1
                    }
                    McpConnectOutcome::Failed { error } => {
                        warn!(
                            server = %server_name,
                            error = %error,
                            "Failed to connect MCP server"
                        );
                        0
                    }
                    McpConnectOutcome::NoTransport => {
                        warn!(
                            name = %server_name,
                            "MCP server has no transport configured, skipping"
                        );
                        0
                    }
                    // `NotConfigured` leaves the record this arm's `register` made, and that residue is deliberate: between that `register` and this arm another reload may have re-added the name, and unregistering here would then drop a record whose dial is about to report `Ready` — the "live server indistinguishable from one nobody dialled" reading, which is worse than an `Available` record for a name the list does not carry.
                    McpConnectOutcome::NeedsAuth
                    | McpConnectOutcome::AlreadyConnected
                    | McpConnectOutcome::NotConfigured => 0,
                }
            })
            .buffer_unordered(MAX_CONCURRENT_MCP_CONNECTS)
            .fold(0usize, |total, connected| async move { total + connected })
            .await;

        // 5. Remove connections for servers no longer in config
        let removed: Vec<String> = already_connected
            .iter()
            .filter(|name| {
                let effective = self
                    .mcp
                    .effective_mcp_servers
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                !effective.iter().any(|s| &s.name == *name)
            })
            .cloned()
            .collect();

        // Counted rather than taken from `removed.len()`: a name another reload re-added since the swap is skipped, and the summary below should not claim it was torn down.
        let mut removed_count = 0usize;
        if !removed.is_empty() {
            // Extract the connections to remove so we can close them explicitly
            // after releasing the lock, preventing subprocess leaks on hot-reload. (#3800)
            //
            // Each removal holds that server's own connect lock, so a reconnect that is
            // mid-dial cannot publish a connection for a server this walk has just decided
            // no longer exists — the race the subsystem-wide mutex used to close by
            // blocking everything.
            let mut conns_to_close: Vec<librefang_runtime::mcp::McpConnection> = Vec::new();
            for name in &removed {
                // Steps 4 and 5 sit outside the barrier, so by now another reload may have re-added this name and dialled it: the `removed` set was computed from a list that is no longer authoritative.
                // Re-checking under the read side makes it authoritative for the removal itself, so a name that is configured again keeps its fresh connection and health record instead of losing both behind that reload's back.
                let _barrier = self.mcp.mcp_connect_barrier.read().await;
                let still_absent = {
                    let effective = self
                        .mcp
                        .effective_mcp_servers
                        .read()
                        .unwrap_or_else(|e| e.into_inner());
                    !effective.iter().any(|s| &s.name == name)
                };
                if !still_absent {
                    debug!(server = %name, "MCP server is configured again — keeping its connection");
                    continue;
                }
                let server_op = self.mcp.connection_lock(name);
                let _server_op = server_op.lock().await;
                conns_to_close.extend(self.take_mcp_connections(name).await);
                self.mcp.mcp_health.unregister(name);
                removed_count += 1;
                info!(server = %name, "MCP server disconnected (removed)");
            }
            // Close extracted connections after releasing the lock. (#3800)
            for conn in conns_to_close {
                conn.close().await;
            }
        }

        info!(
            "MCP reload: catalog={catalog_count}, {connected_count} new connections, {removed_count} removed"
        );
        Ok(connected_count)
    }

    /// Reconnect a single MCP server by id.
    ///
    /// The error is [`McpReconnectError`] rather than a formatted string so callers can tell an external server that would not answer from a config problem on this side — see that type for why the distinction reaches HTTP.
    pub async fn reconnect_mcp_server(
        self: &Arc<Self>,
        id: &str,
    ) -> Result<usize, McpReconnectError> {
        // The barrier's read side makes the config lookup below authoritative for the rest of this call: a list swap needs the write side, so the entry cannot be replaced or removed underneath a reconnect.
        // Only this server's lock is taken, not a subsystem-wide one: an operator (or the health loop) recovering one server must not queue behind a connect of an unrelated one — that is what made `POST /api/mcp/servers/{id}/reconnect` hang for minutes in #8864 instead of returning a result.
        let _barrier = self.mcp.mcp_connect_barrier.read().await;

        // Validated before the per-server lock is allocated: `connection_lock` never evicts (an evicted entry could hand two callers different locks for one name), so an unvalidated id would leave a permanent map entry.
        let server_config = {
            let effective = self
                .mcp
                .effective_mcp_servers
                .read()
                .unwrap_or_else(|e| e.into_inner());
            effective.iter().find(|s| s.name == id).cloned()
        };
        let server_config =
            server_config.ok_or_else(|| McpReconnectError::NotConfigured { id: id.to_string() })?;

        let server_op = self.mcp.connection_lock(id);
        let _server_op = server_op.lock().await;
        if self.mcp_connection_requires_auth(id).await {
            return Err(McpReconnectError::NeedsAuth { id: id.to_string() });
        }

        // Disconnect the existing connection if any, and close it before dialing the replacement.
        // Dropping it would only schedule a detached cleanup, so a stdio child holding an exclusive resource (lock file, port, browser profile) could still be alive when the new one starts. (#3800)
        for conn in self.take_mcp_connections(id).await {
            conn.close().await;
        }

        self.mcp.mcp_health.mark_reconnecting(id);

        // The transport kind and scrubbed target come back from the builder because the failure arm below has to name them after the config has moved into the dial.
        let Some((mcp_config, failed_transport, failed_target)) =
            self.mcp_server_config_from_entry(&server_config)
        else {
            let error = McpReconnectError::NoTransport { id: id.to_string() };
            self.mcp.mcp_health.report_error(id, error.to_string());
            return Err(error);
        };

        match self.connect_mcp_wired(mcp_config).await {
            Ok(conn) => {
                // `publish_mcp_connection` is the one place that turns a connection into a `Ready` record; repeating it here would only invite a future caller to keep one of the two in step with a third.
                let tool_count = self.publish_mcp_connection(conn).await;
                info!(
                    server = %id,
                    tools = tool_count,
                    "MCP server reconnected"
                );
                // Cardinality: server label is the operator-configured MCP
                // server id (bounded set), outcome is one of two fixed
                // values. (#3495)
                metrics::counter!(
                    "librefang_mcp_reconnect_total",
                    "server" => id.to_string(),
                    "outcome" => "success",
                )
                .increment(1);
                Ok(tool_count)
            }
            Err(e) => {
                metrics::counter!(
                    "librefang_mcp_reconnect_total",
                    "server" => id.to_string(),
                    "outcome" => "failure",
                )
                .increment(1);
                // The same sentinel `connect_mcp_server_entry` special-cases above:
                // the server answered 401 and wants the UI-driven PKCE flow. Reporting
                // that as "the server did not answer" would send the operator hunting a
                // network fault when what they owe it is a sign-in. The pre-check above
                // only catches a server *already* in `NeedsAuth`; this is the reconnect
                // that discovers it.
                //
                // Checked before `report_error`, not after: this arm used to record the
                // sentinel as a failure and then recognise it, which left the record in
                // `Error` and made the health loop retry a server that cannot connect
                // until a human signs in — while `GET /api/mcp/health` kept reporting it as an error.
                if e == OAUTH_NEEDS_AUTH {
                    self.mcp.mcp_auth_states.lock().await.insert(
                        id.to_string(),
                        librefang_runtime::mcp_oauth::McpAuthState::NeedsAuth,
                    );
                    self.mcp.mcp_health.mark_awaiting_auth(id);
                    return Err(McpReconnectError::NeedsAuth { id: id.to_string() });
                }
                self.mcp.mcp_health.report_error(id, e.to_string());
                Err(McpReconnectError::ConnectFailed {
                    id: id.to_string(),
                    transport: failed_transport,
                    target: failed_target,
                })
            }
        }
    }

    /// Background loop that checks MCP server health and auto-reconnects.
    pub(crate) async fn run_mcp_health_loop(self: &Arc<Self>) {
        let interval_secs = self.mcp.mcp_health.config().check_interval_secs;
        if interval_secs == 0 {
            return;
        }

        let mut interval = tokio::time::interval(std::time::Duration::from_secs(interval_secs));
        interval.tick().await; // skip first immediate tick

        loop {
            interval.tick().await;

            // Check each registered server
            let health_entries = self.mcp.mcp_health.all_health();
            for entry in health_entries {
                // Try reconnect for errored servers
                if self.mcp.mcp_health.should_reconnect(&entry.id) {
                    let backoff = self
                        .mcp
                        .mcp_health
                        .backoff_duration(entry.reconnect_attempts);
                    debug!(
                        server = %entry.id,
                        attempt = entry.reconnect_attempts + 1,
                        backoff_secs = backoff.as_secs(),
                        "Auto-reconnecting MCP server"
                    );
                    tokio::time::sleep(backoff).await;

                    if let Err(e) = self.reconnect_mcp_server(&entry.id).await {
                        debug!(server = %entry.id, error = %e, "Auto-reconnect failed");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// Every `.rs` file under this crate's `src/`, read from disk at test time.
    ///
    /// Read from disk rather than `include_str!` because the invariant below is about files this module has never heard of — a `include_str!` list can only pin the connect sites someone already remembered to add to it, which is precisely the drift being guarded against.
    fn crate_sources() -> Vec<(PathBuf, String)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
            let entries = std::fs::read_dir(dir)
                .unwrap_or_else(|e| panic!("reading {} failed: {e}", dir.display()));
            for entry in entries {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let body = std::fs::read_to_string(&path)
                        .unwrap_or_else(|e| panic!("reading {} failed: {e}", path.display()));
                    out.push((path, body));
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut out = Vec::new();
        walk(&root, &mut out);
        out
    }

    /// Drift guard for #7963: every MCP connect site in this crate must go through `connect_mcp_wired`, which attaches the transport-health reporter.
    ///
    /// A connection built by a bare `connect` compiles and works — it just silently has no health reporter, so its tool-call failures reach no health record and auto-reconnect never fires for that server.
    /// That failure mode is invisible at runtime until a server wedges and stays wedged, which is exactly the two days of broken tool calls #7963 reported, so it is pinned here instead.
    ///
    /// The guard scans the whole crate rather than a hand-maintained module list, because a hand-maintained list is the same class of omission it is meant to catch: the first version of this test scanned only `mcp_setup.rs` and so did not notice that `accessors.rs::build_agent_mcp_pool` — the per-agent workspace-scoped pool `execute_llm_agent`, `ephemeral_spawn` and the messaging path *prefer* over the daemon-global one — still had its own bare `connect`.
    ///
    /// Needles are assembled from fragments so this test's own source does not count as a match against the files it scans.
    #[test]
    fn every_connect_site_wires_the_transport_health_reporter() {
        let direct_connect = concat!("McpConnection", "::connect(");
        let helper_call = concat!("self.connect_mcp", "_wired(");
        let helper_decl = concat!("fn connect_mcp", "_wired");
        let attach = concat!("with_health", "_reporter");

        let sources = crate_sources();
        assert!(
            sources.len() > 20,
            "the source walk found only {} files — it is not scanning the crate, so every \
             assertion below would pass vacuously",
            sources.len()
        );

        let mut direct_sites: Vec<String> = Vec::new();
        let mut helper_calls = 0usize;
        let mut helper_declared_in = None;
        for (path, body) in &sources {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            for _ in 0..body.matches(direct_connect).count() {
                direct_sites.push(name.clone());
            }
            helper_calls += body.matches(helper_call).count();
            if body.contains(helper_decl) && body.contains(attach) {
                helper_declared_in = Some(name);
            }
        }

        assert_eq!(
            helper_declared_in.as_deref(),
            Some("mcp_setup.rs"),
            "the wiring helper must be declared, and must attach the health reporter, in \
             mcp_setup.rs — without it the counts below mean nothing"
        );
        assert_eq!(
            direct_sites,
            vec!["mcp_setup.rs".to_string()],
            "exactly one bare `connect` may exist in this crate: the one inside the wiring \
             helper in mcp_setup.rs. Route every other connect site through \
             `connect_mcp_wired` so the #7963 health reporter is always attached."
        );
        // Call sites, not connect paths: boot connect, hot reload and OAuth retry share one
        // site now, so this counts the shared funnel, `reconnect_mcp_server` and the
        // per-agent pool. The path coverage lives in the assertion above it — exactly one
        // bare `connect` — which no additional site can bypass.
        assert!(
            helper_calls >= 3,
            "expected at least three `connect_mcp_wired` call sites (the shared \
             `connect_mcp_server_entry` funnel, `reconnect_mcp_server` and the per-agent \
             pool), found {helper_calls}"
        );
    }
}

#[cfg(test)]
mod prefix_overlap_tests {
    use super::super::LibreFangKernel;
    use librefang_types::config::{
        HttpCompatToolConfig, KernelConfig, McpServerConfigEntry, McpTransportEntry,
    };
    use std::sync::Arc;

    fn http_compat_server(name: &str, base_url: &str) -> McpServerConfigEntry {
        McpServerConfigEntry {
            name: name.to_string(),
            template_id: None,
            transport: Some(McpTransportEntry::HttpCompat {
                base_url: base_url.to_string(),
                headers: Vec::new(),
                tools: vec![HttpCompatToolConfig {
                    name: "probe".to_string(),
                    path: "/probe".to_string(),
                    ..Default::default()
                }],
            }),
            timeout_secs: 5,
            env: Vec::new(),
            headers: Vec::new(),
            oauth: None,
            taint_scanning: true,
            taint_policy: None,
        }
    }

    fn tool_names(kernel: &LibreFangKernel) -> Vec<String> {
        let mut names: Vec<String> = kernel
            .mcp
            .mcp_tools
            .lock()
            .unwrap()
            .iter()
            .map(|t| t.name.clone())
            .collect();
        names.sort();
        names
    }

    /// `github` and `github-enterprise` normalize to tool prefixes `mcp_github_` and `mcp_github_enterprise_`, so the first is a prefix of the second.
    /// Removing one server must leave the other's tools in the cache, both on disconnect and on reconnect.
    #[tokio::test(flavor = "multi_thread")]
    async fn removing_a_server_keeps_tools_of_a_server_whose_name_extends_it() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let backend = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&backend)
            .await;

        let tmp = tempfile::tempdir().unwrap();
        let mut config = KernelConfig {
            home_dir: tmp.path().to_path_buf(),
            data_dir: tmp.path().join("data"),
            ..KernelConfig::default()
        };
        config
            .mcp_servers
            .push(http_compat_server("github", &backend.uri()));
        config
            .mcp_servers
            .push(http_compat_server("github-enterprise", &backend.uri()));

        let kernel = Arc::new(LibreFangKernel::boot_with_config(config).expect("boot"));
        kernel.connect_mcp_servers().await;
        assert_eq!(
            tool_names(&kernel),
            vec!["mcp_github_enterprise_probe", "mcp_github_probe"]
        );

        kernel
            .reconnect_mcp_server("github")
            .await
            .expect("reconnect");
        assert_eq!(
            tool_names(&kernel),
            vec!["mcp_github_enterprise_probe", "mcp_github_probe"],
            "reconnecting github must not drop or duplicate github-enterprise's tools"
        );

        assert!(kernel.disconnect_mcp_server("github").await);
        assert_eq!(
            tool_names(&kernel),
            vec!["mcp_github_enterprise_probe"],
            "disconnecting github must not remove github-enterprise's tools"
        );
        let remaining: Vec<String> = kernel
            .mcp
            .mcp_connections
            .lock()
            .await
            .iter()
            .map(|c| c.name().to_string())
            .collect();
        assert_eq!(remaining, vec!["github-enterprise"]);
        kernel.shutdown();
    }
}
