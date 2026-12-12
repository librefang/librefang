//! MCP subsystem — connection pool, OAuth, tool cache, server catalog,
//! health monitor, and the rendered-summary cache.
//!
//! Bundles every MCP-related field that previously sat as a flat
//! cluster on `LibreFangKernel`. The `mcp_` prefix is kept on inner
//! fields so the migration is purely mechanical
//! (`self.mcp_X` → `self.mcp.mcp_X`).

use std::sync::Arc;

use arc_swap::ArcSwap;
use librefang_extensions::catalog::McpCatalog;
use librefang_extensions::health::HealthMonitor;
use librefang_runtime::mcp::McpConnection;
use librefang_runtime::mcp_oauth::{McpAuthStates, McpOAuthProvider};
use librefang_types::config::McpServerConfigEntry;
use librefang_types::tool::ToolDefinition;
use std::sync::atomic::AtomicU64;

pub(crate) const MAX_MCP_SUMMARY_CACHE_ENTRIES: usize = 256;

/// Focused MCP API.
pub trait McpSubsystemApi: Send + Sync {
    /// `ArcSwap`-backed catalog handle.
    fn mcp_catalog_swap(&self) -> &ArcSwap<McpCatalog>;
    /// Cheap atomic snapshot of the catalog.
    fn mcp_catalog_load(&self) -> arc_swap::Guard<Arc<McpCatalog>>;
    /// MCP server health monitor.
    fn health(&self) -> &HealthMonitor;
    /// MCP connection pool.
    fn connections_ref(&self) -> &tokio::sync::Mutex<Vec<McpConnection>>;
    /// Per-server OAuth authentication state.
    fn auth_states_ref(&self) -> &McpAuthStates;
    /// Pluggable OAuth provider.
    fn oauth_provider_ref(&self) -> &Arc<dyn McpOAuthProvider + Send + Sync>;
    /// MCP tool definitions cache.
    fn tools_ref(&self) -> &std::sync::Mutex<Vec<ToolDefinition>>;
    /// Effective MCP server list.
    fn effective_servers_ref(&self) -> &std::sync::RwLock<Vec<McpServerConfigEntry>>;
}

/// MCP cluster — see module docs.
pub struct McpSubsystem {
    /// MCP server connections (lazily initialized at start_background_agents).
    pub(crate) mcp_connections: tokio::sync::Mutex<Vec<McpConnection>>,
    /// One connect lock per server name — see [`McpSubsystem::connection_lock`].
    pub(crate) mcp_connection_locks:
        std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Barrier between a whole-list replacement and individual server connects.
    ///
    /// Connect, retry and reconnect paths hold a *read* guard for the duration of their dial; a config hot reload that replaces the MCP server list holds the *write* guard, so it observes no half-applied result (a `NeedsAuth` published after it cleared the auth map) while unrelated servers are free to connect concurrently.
    /// This is the read/write split of the global mutex it replaces (#8864): the mutual exclusion it has to provide is against a list swap, not between two servers.
    pub(crate) mcp_connect_barrier: tokio::sync::RwLock<()>,
    /// Per-server MCP OAuth authentication state.
    pub(crate) mcp_auth_states: McpAuthStates,
    /// Pluggable OAuth provider for MCP server authorization flows.
    pub(crate) mcp_oauth_provider: Arc<dyn McpOAuthProvider + Send + Sync>,
    /// MCP tool definitions cache (populated after connections are
    /// established).
    pub(crate) mcp_tools: std::sync::Mutex<Vec<ToolDefinition>>,
    /// Bounded rendered MCP summary cache keyed by allowlist + mcp_generation.
    ///
    /// `BTreeMap`, not `HashMap` (#3298): cached values are the rendered
    /// strings this crate hands straight to the LLM system prompt, and
    /// this crate's taboo list bans `HashMap` in any field that ends up
    /// there. Iteration order is moot here (the cache is only ever
    /// point-looked-up by key, never iterated to build output), but the
    /// rule is enforced at the type level so a future caller that *does*
    /// iterate it can't reintroduce nondeterminism silently.
    pub(crate) mcp_summary_cache:
        parking_lot::Mutex<std::collections::BTreeMap<String, (u64, String)>>,
    /// MCP catalog — read-only set of server templates shipped by the
    /// registry. Lock-free reads via `ArcSwap`; writes use `rcu()`.
    pub(crate) mcp_catalog: ArcSwap<McpCatalog>,
    /// MCP server health monitor.
    ///
    /// `Arc` (not owned by value) so the tool-call dispatch path can hold a
    /// reporter into it: every live `McpConnection` carries an
    /// `McpTransportHealthReporter` built from a clone of this handle, which is
    /// how a transport wedge discovered mid-tool-call reaches auto-reconnect
    /// (#7963). No cycle — the monitor holds nothing back.
    pub(crate) mcp_health: Arc<HealthMonitor>,
    /// Effective MCP server list — mirrors `config.mcp_servers`. Kept as
    /// its own field so hot-reload and tests can snapshot the list
    /// atomically.
    pub(crate) effective_mcp_servers: std::sync::RwLock<Vec<McpServerConfigEntry>>,
    /// Generation counter for MCP tool definitions — bumped whenever
    /// `mcp_tools` is modified (connect, disconnect, rebuild). Used by
    /// the tool list cache.
    pub(crate) mcp_generation: AtomicU64,
}

impl McpSubsystem {
    pub(crate) fn new(
        mcp_oauth_provider: Arc<dyn McpOAuthProvider + Send + Sync>,
        mcp_catalog: McpCatalog,
        mcp_health: Arc<HealthMonitor>,
        effective_mcp_servers: Vec<McpServerConfigEntry>,
    ) -> Self {
        Self {
            mcp_connections: tokio::sync::Mutex::new(Vec::new()),
            mcp_connection_locks: std::sync::Mutex::new(std::collections::HashMap::new()),
            mcp_connect_barrier: tokio::sync::RwLock::new(()),
            mcp_auth_states: tokio::sync::Mutex::new(std::collections::HashMap::new()),
            mcp_oauth_provider,
            mcp_tools: std::sync::Mutex::new(Vec::new()),
            mcp_summary_cache: parking_lot::Mutex::new(std::collections::BTreeMap::new()),
            mcp_catalog: ArcSwap::from_pointee(mcp_catalog),
            mcp_health,
            effective_mcp_servers: std::sync::RwLock::new(effective_mcp_servers),
            mcp_generation: AtomicU64::new(0),
        }
    }

    /// The lock that serialises connect, retry, reconnect and disconnect of one MCP server, creating it on first use.
    ///
    /// The invariant the old subsystem-wide mutex protected is per server — "at most one live connection per server" — so a per-server lock expresses it exactly, while a global one additionally makes every server wait behind whichever server is slowest.
    /// In #8864 that cost was total: a wrapper process that never answered `initialize` held the lock for the whole bootstrap walk, the 19 servers behind it in the config were never dialled, and `POST /api/mcp/servers/{id}/reconnect` parked on the lock instead of failing.
    ///
    /// Entries are never evicted.
    /// Eviction would have to prove no task still holds a clone, and a caller that gets a fresh lock while an older clone is in flight is exactly the duplicate connection this lock exists to prevent; the key set is bounded by the configured server list plus whatever names an operator adds and removes by hand.
    pub(crate) fn connection_lock(&self, name: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .mcp_connection_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            locks
                .entry(name.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }
}

impl McpSubsystemApi for McpSubsystem {
    #[inline]
    fn mcp_catalog_swap(&self) -> &ArcSwap<McpCatalog> {
        &self.mcp_catalog
    }

    #[inline]
    fn mcp_catalog_load(&self) -> arc_swap::Guard<Arc<McpCatalog>> {
        self.mcp_catalog.load()
    }

    #[inline]
    fn health(&self) -> &HealthMonitor {
        &self.mcp_health
    }

    #[inline]
    fn connections_ref(&self) -> &tokio::sync::Mutex<Vec<McpConnection>> {
        &self.mcp_connections
    }

    #[inline]
    fn auth_states_ref(&self) -> &McpAuthStates {
        &self.mcp_auth_states
    }

    #[inline]
    fn oauth_provider_ref(&self) -> &Arc<dyn McpOAuthProvider + Send + Sync> {
        &self.mcp_oauth_provider
    }

    #[inline]
    fn tools_ref(&self) -> &std::sync::Mutex<Vec<ToolDefinition>> {
        &self.mcp_tools
    }

    #[inline]
    fn effective_servers_ref(&self) -> &std::sync::RwLock<Vec<McpServerConfigEntry>> {
        &self.effective_mcp_servers
    }
}
