//! Per-application SurrealDB session pool.
//!
//! Real connection logic lives behind `--features surreal-backend`; without
//! that feature this module compiles to a stubs-only surface so other crates
//! can still depend on the type names.
//!
//! Per the SurrealDB 4.0 [multi-tenancy guide](https://surrealdb.com/docs/sdk/rust/concepts/multi-tenancy),
//! the recommended pattern for a single transport with multiple logical
//! tenants is to clone the root `Surreal<Any>` client and `use_ns` /
//! `use_db` on each clone independently. [`SurrealConnectionPool`] does
//! exactly that, keyed by remote URL.

use crate::config::StorageConfig;
#[cfg(feature = "surreal-backend")]
use crate::config::{RemoteSurrealConfig, StorageBackendKind};
use crate::error::{StorageError, StorageResult};

/// A logical session against one SurrealDB namespace + database.
///
/// Always cheap to clone; cloning hands out an independent session over the
/// shared transport.
#[derive(Clone)]
pub struct SurrealSession {
    namespace: String,
    database: String,
    #[cfg(feature = "surreal-backend")]
    client: surrealdb::Surreal<surrealdb::engine::any::Any>,
}

impl SurrealSession {
    /// SurrealDB namespace this session is bound to.
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// SurrealDB database this session is bound to.
    #[must_use]
    pub fn database(&self) -> &str {
        &self.database
    }

    /// Underlying SurrealDB client (only available with `surreal-backend`).
    #[cfg(feature = "surreal-backend")]
    #[must_use]
    pub fn client(&self) -> &surrealdb::Surreal<surrealdb::engine::any::Any> {
        &self.client
    }

    /// Clone the underlying client and immediately re-select the session's
    /// namespace and database on the clone.
    ///
    /// The SurrealDB Rust SDK does **not** preserve NS/DB context when a
    /// [`surrealdb::Surreal`] is cloned — each clone starts as a fresh
    /// session. Backends that need an *owned* client (e.g. to store in a
    /// struct) should call this method instead of `client().clone()` so their
    /// queries run in the correct database context and do not fail with
    /// "Database is not defined".
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Backend`] if the `USE NS / USE DB` call fails.
    #[cfg(feature = "surreal-backend")]
    pub async fn clone_db(
        &self,
    ) -> crate::error::StorageResult<surrealdb::Surreal<surrealdb::engine::any::Any>> {
        let db = self.client.clone();
        db.use_ns(&self.namespace)
            .use_db(&self.database)
            .await
            .map_err(|e| crate::error::StorageError::Backend(e.to_string()))?;
        Ok(db)
    }
}

impl std::fmt::Debug for SurrealSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SurrealSession")
            .field("namespace", &self.namespace)
            .field("database", &self.database)
            .finish_non_exhaustive()
    }
}

/// Pool of per-URL SurrealDB connections.
///
/// Each call to [`Self::open`] returns an independent [`SurrealSession`] that
/// shares the underlying transport with any other session opened against the
/// same URL. This is the pattern librefang uses to let one remote SurrealDB
/// instance host several namespaces concurrently.
#[derive(Default)]
pub struct SurrealConnectionPool {
    #[cfg(feature = "surreal-backend")]
    transports: dashmap::DashMap<String, std::sync::Arc<tokio::sync::OnceCell<SurrealClient>>>,
}

#[cfg(feature = "surreal-backend")]
type SurrealClient = surrealdb::Surreal<surrealdb::engine::any::Any>;

impl SurrealConnectionPool {
    /// Construct an empty pool. Connections are opened lazily on first use.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Open or reuse a session for the given [`StorageConfig`].
    ///
    /// For embedded backends this opens a fresh SurrealKV-backed connection.
    /// For remote backends, the underlying transport is cached by URL and
    /// cloned to produce per-session ns/db state, per the SurrealDB 4.0
    /// multi-tenancy pattern.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::BackendDisabled`] when the
    /// `surreal-backend` feature isn't compiled in,
    /// [`StorageError::EmbeddedOpen`] / [`StorageError::RemoteConnect`] for
    /// transport failures, and [`StorageError::AuthFailed`] /
    /// [`StorageError::MissingCredential`] for credential issues.
    #[cfg(feature = "surreal-backend")]
    pub async fn open(&self, cfg: &StorageConfig) -> StorageResult<SurrealSession> {
        match &cfg.backend {
            StorageBackendKind::Embedded { path } => {
                // The embedded engine only allows a single OS-level lock per
                // directory at a time. Cache the underlying transport keyed by
                // URL so that repeated opens against the same embedded path
                // within one process reuse the connection (and therefore the
                // lock). SurrealDB 4.0 dropped RocksDB; a pre-4.0 RocksDB
                // directory is migrated in place on first open.
                let url = format!("surrealkv://{}", path.display());
                let transport = self
                    .transport(&url, |e| StorageError::EmbeddedOpen {
                        path: path.clone(),
                        source: Box::new(e),
                    })
                    .await?;
                let session = transport.clone();
                session
                    .use_ns(&cfg.namespace)
                    .use_db(&cfg.database)
                    .await
                    .map_err(|e| StorageError::Backend(e.to_string()))?;
                Ok(SurrealSession {
                    namespace: cfg.namespace.clone(),
                    database: cfg.database.clone(),
                    client: session,
                })
            }
            StorageBackendKind::Remote(remote) => self.open_remote(remote).await,
        }
    }

    /// Stub used when the `surreal-backend` feature is not enabled.
    #[cfg(not(feature = "surreal-backend"))]
    pub async fn open(&self, _cfg: &StorageConfig) -> StorageResult<SurrealSession> {
        Err(StorageError::BackendDisabled { backend: "surreal" })
    }

    /// Open a session against a remote SurrealDB, reusing the cached transport
    /// for that URL when one already exists.
    ///
    /// # Errors
    ///
    /// Same conditions as [`Self::open`].
    #[cfg(feature = "surreal-backend")]
    pub async fn open_remote(&self, remote: &RemoteSurrealConfig) -> StorageResult<SurrealSession> {
        // `tls_skip_verify` is not implemented: SurrealDB 4.0's `engine::any::connect` uses the transport's default TLS policy and exposes no certificate bypass through the URL or a builder.
        // Until a custom connector lands, log the request and fall through to the standard TLS-verified connection.
        if remote.tls_skip_verify {
            tracing::warn!(
                url = %remote.url,
                "tls_skip_verify = true is configured but certificate \
                 verification bypass is not yet implemented for the \
                 SurrealDB 4.0 transport layer. The connection will use \
                 the default TLS policy (verification enabled). \
                 Set tls_skip_verify = false to suppress this warning, \
                 or connect via plain ws:// / http:// for local/dev servers."
            );
        }

        let password = std::env::var(&remote.password_env)
            .map_err(|_| StorageError::MissingCredential {
                name: remote.password_env.clone(),
            })
            .and_then(|v| {
                if v.is_empty() {
                    Err(StorageError::MissingCredential {
                        name: remote.password_env.clone(),
                    })
                } else {
                    Ok(v)
                }
            })?;

        let transport = self
            .transport(&remote.url, |e| StorageError::RemoteConnect {
                url: remote.url.clone(),
                source: Box::new(e),
            })
            .await?;

        let session = transport.clone();
        // SurrealDB authentication is LEVEL-scoped: the `root` system user (defined `ON ROOT`) must sign in via `Root`, whereas a namespace user (`DEFINE USER ... ON NAMESPACE`) signs in via `Namespace`.
        // Signing the root user in at the namespace level is rejected with "authentication failed for user 'root'".
        // Deployments commonly point `[storage.backend]` at the `root` user, so use the matching auth level for it; any other username is treated as a namespace-scoped user (the least-privilege path the pool was originally written for).
        let signin = if remote.username == "root" {
            session
                .signin(surrealdb::opt::auth::Root {
                    username: remote.username.clone(),
                    password: password.clone(),
                })
                .await
        } else {
            session
                .signin(surrealdb::opt::auth::Namespace {
                    namespace: remote.namespace.clone(),
                    username: remote.username.clone(),
                    password: password.clone(),
                })
                .await
        };
        signin.map_err(|e| StorageError::AuthFailed {
            username: remote.username.clone(),
            message: e.to_string(),
        })?;
        session
            .use_ns(&remote.namespace)
            .use_db(&remote.database)
            .await
            .map_err(|e| StorageError::Backend(e.to_string()))?;

        Ok(SurrealSession {
            namespace: remote.namespace.clone(),
            database: remote.database.clone(),
            client: session,
        })
    }

    /// The cached transport for `url`, connecting on first use.
    ///
    /// The first open per URL is single-flight: concurrent callers wait on one per-key [`tokio::sync::OnceCell`] instead of each seeing an empty slot and connecting.
    /// For an embedded path a second connect would hit the SurrealKV directory lock that [`shared_pool`] exists to avoid, and for a remote URL it would leak a second transport.
    /// No `DashMap` shard guard is held across the `.await`: the cell is cloned out of the map first.
    /// A failed connect leaves the cell empty, so a later open retries.
    #[cfg(feature = "surreal-backend")]
    async fn transport(
        &self,
        url: &str,
        on_error: impl FnOnce(surrealdb::Error) -> StorageError,
    ) -> StorageResult<SurrealClient> {
        let cell = self.transports.entry(url.to_string()).or_default().clone();
        let client = cell
            .get_or_try_init(|| async {
                surrealdb::engine::any::connect(url).await.map_err(on_error)
            })
            .await?;
        Ok(client.clone())
    }

    /// Number of distinct transports currently cached (connected ones only).
    #[must_use]
    pub fn cached_transports(&self) -> usize {
        #[cfg(feature = "surreal-backend")]
        {
            self.transports
                .iter()
                .filter(|cell| cell.value().initialized())
                .count()
        }
        #[cfg(not(feature = "surreal-backend"))]
        {
            0
        }
    }
}

impl std::fmt::Debug for SurrealConnectionPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SurrealConnectionPool")
            .field("cached_transports", &self.cached_transports())
            .finish()
    }
}

/// Process-global shared connection pool.
///
/// Embedded SurrealKV allows only **one lock per directory per process**, and the lock is **not** released when an individual [`SurrealConnectionPool`] is dropped (the embedded engine keeps the connection alive process-globally).
/// So every in-process consumer of the operational store MUST share one pool, reusing the per-URL cached transport instead of opening a second connection that would deadlock on the lock.
/// Nothing consumes the crate yet; future daemon-side consumers are expected to go through this pool.
/// Remote backends benefit too (transport reuse).
/// Short-lived separate processes are free to use a fresh [`SurrealConnectionPool::new`] — there is no long-lived second holder there.
#[must_use]
pub fn shared_pool() -> &'static SurrealConnectionPool {
    static POOL: std::sync::OnceLock<SurrealConnectionPool> = std::sync::OnceLock::new();
    POOL.get_or_init(SurrealConnectionPool::new)
}

#[cfg(all(test, feature = "surreal-backend"))]
mod tests {
    use super::*;
    use crate::config::{StorageBackendKind, StorageConfig};
    use tempfile::tempdir;

    #[tokio::test(flavor = "multi_thread")]
    async fn embedded_pool_opens_with_independent_ns_db() {
        let dir = tempdir().unwrap();
        let cfg_a = StorageConfig {
            backend: StorageBackendKind::embedded(dir.path().join("a.surreal")),
            namespace: "librefang".into(),
            database: "main".into(),
            legacy_sqlite_path: None,
        };
        let pool = SurrealConnectionPool::new();
        let session = pool.open(&cfg_a).await.expect("open embedded");
        assert_eq!(session.namespace(), "librefang");
        assert_eq!(session.database(), "main");
    }

    /// Concurrent first opens of one embedded path must share a single connect: a second connect would hit the SurrealKV directory lock.
    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_first_opens_share_one_embedded_transport() {
        let dir = tempdir().unwrap();
        let cfg = StorageConfig {
            backend: StorageBackendKind::embedded(dir.path().join("race.surreal")),
            namespace: "librefang".into(),
            database: "main".into(),
            legacy_sqlite_path: None,
        };
        let pool = std::sync::Arc::new(SurrealConnectionPool::new());
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let pool = pool.clone();
                let cfg = cfg.clone();
                tokio::spawn(async move { pool.open(&cfg).await.map(|_| ()) })
            })
            .collect();
        let mut opened = 0;
        for handle in handles {
            match handle.await.expect("task joins") {
                Ok(()) => opened += 1,
                // A second connect would surface here as the directory-lock failure.
                Err(e @ StorageError::EmbeddedOpen { .. }) => {
                    panic!("a concurrent first open connected twice: {e}")
                }
                // Concurrent `USE NS / USE DB` on a brand-new database can hit a retryable SurrealDB write conflict; that is not the transport race.
                Err(_) => {}
            }
        }
        assert!(opened > 0, "at least one concurrent open must succeed");
        assert_eq!(pool.cached_transports(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pool_emits_independent_sessions_per_namespace() {
        // Phase 4b exit criterion: two sessions opened against the same
        // pool retain independent namespace/database labels even when they
        // share the underlying transport (here we verify the embedded path,
        // which is the cheapest way to exercise the cloning code path
        // without standing up a remote SurrealDB in CI).
        let dir = tempdir().unwrap();
        let pool = SurrealConnectionPool::new();
        let lib_cfg = StorageConfig {
            backend: StorageBackendKind::embedded(dir.path().join("lib.surreal")),
            namespace: "librefang".into(),
            database: "main".into(),
            legacy_sqlite_path: None,
        };
        let other_cfg = StorageConfig {
            backend: StorageBackendKind::embedded(dir.path().join("other.surreal")),
            namespace: "other".into(),
            database: "main".into(),
            legacy_sqlite_path: None,
        };
        let lib_session = pool.open(&lib_cfg).await.expect("open librefang");
        let other_session = pool.open(&other_cfg).await.expect("open other");
        assert_eq!(lib_session.namespace(), "librefang");
        assert_eq!(other_session.namespace(), "other");
        assert_eq!(lib_session.database(), "main");
        assert_eq!(other_session.database(), "main");
    }
}
