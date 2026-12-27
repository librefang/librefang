//! SQLite structured store for key-value pairs and agent persistence.

use crate::agent_tables::{execute_agent_deletes, AgentTableGroup};
use chrono::Utc;
use librefang_types::agent::{AgentEntry, AgentId};
use librefang_types::error::{LibreFangError, LibreFangResult};
use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use tracing::error;

/// Hard ceiling on a single serialized KV value, enforced inside
/// [`StructuredStore::set`] / [`StructuredStore::modify`] /
/// [`StructuredStore::set_returning_existed`] so no call path can land an
/// unbounded blob (#5138). 256 KiB comfortably holds the largest legitimate
/// structured payloads (goal arrays, peer KV) while keeping worst-case row
/// size, WAL replay, and cold-load RAM bounded. An over-limit write is
/// rejected with [`LibreFangError::InvalidInput`] *before* the INSERT runs,
/// so a coerced agent cannot wedge the substrate with a 100 MB array.
pub const MAX_KV_VALUE_BYTES: usize = 256 * 1024;

/// Reject a serialized value that exceeds [`MAX_KV_VALUE_BYTES`].
fn check_value_size(blob: &[u8], key: &str) -> LibreFangResult<()> {
    if blob.len() > MAX_KV_VALUE_BYTES {
        return Err(LibreFangError::InvalidInput(format!(
            "memory value for key '{key}' is {} bytes, exceeds the {MAX_KV_VALUE_BYTES}-byte limit",
            blob.len()
        )));
    }
    Ok(())
}

/// Structured store backed by SQLite for key-value operations and agent storage.
#[derive(Clone)]
pub struct StructuredStore {
    pool: Pool<SqliteConnectionManager>,
}

impl StructuredStore {
    /// Create a new structured store wrapping the given connection pool.
    pub fn new(pool: Pool<SqliteConnectionManager>) -> Self {
        Self { pool }
    }

    /// Get a value from the key-value store.
    pub fn get(&self, agent_id: AgentId, key: &str) -> LibreFangResult<Option<serde_json::Value>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare("SELECT value FROM kv_store WHERE agent_id = ?1 AND key = ?2")
            .map_err(LibreFangError::memory)?;
        let result = stmt.query_row(rusqlite::params![agent_id.0.to_string(), key], |row| {
            let blob: Vec<u8> = row.get(0)?;
            Ok(blob)
        });
        match result {
            Ok(blob) => {
                let value: serde_json::Value =
                    serde_json::from_slice(&blob).map_err(LibreFangError::serialization)?;
                Ok(Some(value))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(LibreFangError::memory(e)),
        }
    }

    /// Set a value in the key-value store.
    pub fn set(
        &self,
        agent_id: AgentId,
        key: &str,
        value: serde_json::Value,
    ) -> LibreFangResult<()> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let blob = serde_json::to_vec(&value).map_err(LibreFangError::serialization)?;
        check_value_size(&blob, key)?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO kv_store (agent_id, key, value, version, updated_at) VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT(agent_id, key) DO UPDATE SET value = ?3, version = version + 1, updated_at = ?4",
            rusqlite::params![agent_id.0.to_string(), key, blob, now],
        )
        .map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// Atomic read-modify-write of a single KV key under a `BEGIN IMMEDIATE`
    /// write transaction (#5138).
    ///
    /// Loads the current value (or `None`), hands it to `f`, and persists the
    /// returned value — all inside one SQLite write lock, so two concurrent
    /// `modify` calls on the same key serialize instead of clobbering each
    /// other (the lost-update / last-writer-wins race that the goals routes
    /// and `goal_update` previously had with a plain `get` → mutate → `set`).
    /// `BEGIN IMMEDIATE` escalates to a write lock immediately, mirroring the
    /// proven `SessionStore::append_canonical` shape for the identical
    /// single-shared-blob pattern.
    ///
    /// `f` may return an error to abort the transaction without writing; the
    /// error is propagated and the row is left unchanged. `f`'s `Ok` payload
    /// is also returned to the caller so handlers can echo the mutated entity
    /// without a second read.
    pub fn modify<T>(
        &self,
        agent_id: AgentId,
        key: &str,
        f: impl FnOnce(Option<serde_json::Value>) -> LibreFangResult<(serde_json::Value, T)>,
    ) -> LibreFangResult<T> {
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;

        let current: Option<serde_json::Value> = {
            let mut stmt = tx
                .prepare("SELECT value FROM kv_store WHERE agent_id = ?1 AND key = ?2")
                .map_err(LibreFangError::memory)?;
            let row = stmt.query_row(rusqlite::params![agent_id.0.to_string(), key], |row| {
                let blob: Vec<u8> = row.get(0)?;
                Ok(blob)
            });
            match row {
                Ok(blob) => {
                    Some(serde_json::from_slice(&blob).map_err(LibreFangError::serialization)?)
                }
                Err(rusqlite::Error::QueryReturnedNoRows) => None,
                Err(e) => return Err(LibreFangError::memory(e)),
            }
        };

        let (new_value, out) = f(current)?;
        let blob = serde_json::to_vec(&new_value).map_err(LibreFangError::serialization)?;
        check_value_size(&blob, key)?;
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO kv_store (agent_id, key, value, version, updated_at) VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT(agent_id, key) DO UPDATE SET value = ?3, version = version + 1, updated_at = ?4",
            rusqlite::params![agent_id.0.to_string(), key, blob, now],
        )
        .map_err(LibreFangError::memory)?;
        tx.commit().map_err(LibreFangError::memory)?;
        Ok(out)
    }

    /// Set a value and report whether the key already existed, atomically
    /// (#5138).
    ///
    /// The existence check and the write run inside one `BEGIN IMMEDIATE`
    /// transaction, so the returned `bool` reflects the state the write
    /// actually replaced — not a pre-read that could race with a concurrent
    /// first-time write. `memory_store` uses this to publish
    /// `MemoryUpdate{Created|Updated}` based on the committed transition
    /// rather than a stale `had_old` snapshot.
    ///
    /// Returns `true` if a prior value was overwritten, `false` if this
    /// created the key.
    pub fn set_returning_existed(
        &self,
        agent_id: AgentId,
        key: &str,
        value: serde_json::Value,
    ) -> LibreFangResult<bool> {
        let blob = serde_json::to_vec(&value).map_err(LibreFangError::serialization)?;
        check_value_size(&blob, key)?;
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;
        let existed: bool = tx
            .query_row(
                "SELECT 1 FROM kv_store WHERE agent_id = ?1 AND key = ?2",
                rusqlite::params![agent_id.0.to_string(), key],
                |_| Ok(()),
            )
            .map(|_| true)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(false),
                other => Err(LibreFangError::memory(other)),
            })?;
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO kv_store (agent_id, key, value, version, updated_at) VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT(agent_id, key) DO UPDATE SET value = ?3, version = version + 1, updated_at = ?4",
            rusqlite::params![agent_id.0.to_string(), key, blob, now],
        )
        .map_err(LibreFangError::memory)?;
        tx.commit().map_err(LibreFangError::memory)?;
        Ok(existed)
    }

    /// Delete a value from the key-value store.
    pub fn delete(&self, agent_id: AgentId, key: &str) -> LibreFangResult<()> {
        self.delete_returning_existed(agent_id, key).map(|_| ())
    }

    /// Delete a value and report whether there was one, from the same statement that removes it.
    pub fn delete_returning_existed(&self, agent_id: AgentId, key: &str) -> LibreFangResult<bool> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let removed = conn
            .execute(
                "DELETE FROM kv_store WHERE agent_id = ?1 AND key = ?2",
                rusqlite::params![agent_id.0.to_string(), key],
            )
            .map_err(LibreFangError::memory)?;
        Ok(removed > 0)
    }

    /// Get wrapper guarded by a [`MemoryNamespaceGuard`]. The namespace
    /// presented to the guard is `kv:<key>` so callers can express
    /// per-prefix policies (e.g. `readable_namespaces = ["kv:user_*"]`).
    pub fn get_with_guard(
        &self,
        agent_id: AgentId,
        key: &str,
        guard: &crate::namespace_acl::MemoryNamespaceGuard,
    ) -> LibreFangResult<Option<serde_json::Value>> {
        let namespace = format!("kv:{key}");
        if let crate::namespace_acl::NamespaceGate::Deny(reason) = guard.check_read(&namespace) {
            return Err(LibreFangError::AuthDenied(reason));
        }
        self.get(agent_id, key)
    }

    /// Set wrapper guarded by a [`MemoryNamespaceGuard`].
    pub fn set_with_guard(
        &self,
        agent_id: AgentId,
        key: &str,
        value: serde_json::Value,
        guard: &crate::namespace_acl::MemoryNamespaceGuard,
    ) -> LibreFangResult<()> {
        let namespace = format!("kv:{key}");
        if let crate::namespace_acl::NamespaceGate::Deny(reason) = guard.check_write(&namespace) {
            return Err(LibreFangError::AuthDenied(reason));
        }
        self.set(agent_id, key, value)
    }

    /// Delete wrapper guarded by a [`MemoryNamespaceGuard`]. Honours
    /// `delete_allowed` in addition to the write check.
    pub fn delete_with_guard(
        &self,
        agent_id: AgentId,
        key: &str,
        guard: &crate::namespace_acl::MemoryNamespaceGuard,
    ) -> LibreFangResult<()> {
        let namespace = format!("kv:{key}");
        if let crate::namespace_acl::NamespaceGate::Deny(reason) = guard.check_delete(&namespace) {
            return Err(LibreFangError::AuthDenied(reason));
        }
        self.delete(agent_id, key)
    }

    /// List all key-value pairs for an agent.
    pub fn list_kv(&self, agent_id: AgentId) -> LibreFangResult<Vec<(String, serde_json::Value)>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare("SELECT key, value FROM kv_store WHERE agent_id = ?1 ORDER BY key")
            .map_err(LibreFangError::memory)?;
        let rows = stmt
            .query_map(rusqlite::params![agent_id.0.to_string()], |row| {
                let key: String = row.get(0)?;
                let blob: Vec<u8> = row.get(1)?;
                Ok((key, blob))
            })
            .map_err(LibreFangError::memory)?;

        let mut pairs = Vec::new();
        for row in rows {
            let (key, blob) = row.map_err(LibreFangError::memory)?;
            // Audit: json-text-silent-parse-fallback. The previous code
            // fell back to a `Value::String` reconstructed from the raw
            // bytes when JSON decode failed, laundering corrupted blobs
            // into the agent's LLM context as plausible-looking strings.
            // Skip the row with a loud log so the operator can audit /
            // repair it; under no circumstance fabricate a value here.
            let value: serde_json::Value = match serde_json::from_slice(&blob) {
                Ok(v) => v,
                Err(e) => {
                    error!(
                        agent_id = %agent_id.0,
                        key = %key,
                        table = "kv_store",
                        column = "value",
                        error = %e,
                        "corrupt JSON blob in kv_store; skipping row in list_kv"
                    );
                    continue;
                }
            };
            pairs.push((key, value));
        }
        Ok(pairs)
    }

    /// List only keys for an agent (without values).
    pub fn list_keys(&self, agent_id: AgentId) -> LibreFangResult<Vec<String>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare("SELECT key FROM kv_store WHERE agent_id = ?1 ORDER BY key")
            .map_err(LibreFangError::memory)?;
        let rows = stmt
            .query_map(rusqlite::params![agent_id.0.to_string()], |row| {
                let key: String = row.get(0)?;
                Ok(key)
            })
            .map_err(LibreFangError::memory)?;

        let mut keys = Vec::new();
        for row in rows {
            let key = row.map_err(LibreFangError::memory)?;
            keys.push(key);
        }
        Ok(keys)
    }

    /// Keys of `agent_id` that begin with `prefix`, in byte order, at most `limit` of them, skipping the rows covered by `exclude_prefix`.
    ///
    /// A half-open range on `key` rather than `LIKE '<prefix>%'`: `kv_store`'s primary key is `(agent_id, key)` with the default BINARY collation, and SQLite only rewrites a `LIKE` into a range scan when the pattern's collation matches the column's — the default `LIKE` is ASCII case-insensitive, so this pattern would fall back to scanning every row of the agent (SQLite's "The LIKE Optimization").
    /// Comparing the prefix as a value also keeps the index usable without the escaping a `GLOB` pattern would need, because `*`, `?` and `[` carry no meaning in a comparison.
    ///
    /// The upper bound is the prefix followed by the largest Unicode scalar value.
    /// Every string that continues the prefix sorts below it, and every string that diverges from the prefix at an earlier byte sorts above it, so the range selects exactly the keys the prefix covers (a key literally equal to prefix + `U+10FFFF` and nothing else, or one that continues *past* that scalar, would be missed — a valid Rust `str` cannot contain a larger scalar, and no other continuation avoids the bound).
    ///
    /// `exclude_prefix` removes a second contiguous range from the result, and it exists because `limit` is applied by the query: a caller that filters rows out *after* the fact hands `limit` slots to rows it will discard, and then reports fewer keys than the store could have given it (#8625 review).
    /// The kernel's per-peer key framing is written inside the owning agent's namespace, so the no-peer scope has to exclude it here rather than downstream.
    /// Doing it in the same statement keeps the scan on the primary-key index: `EXPLAIN QUERY PLAN` still reports `SEARCH kv_store USING COVERING INDEX sqlite_autoindex_kv_store_1 (agent_id=? AND key>? AND key<?)`.
    pub fn list_keys_with_prefix(
        &self,
        agent_id: AgentId,
        prefix: &str,
        exclude_prefix: Option<&str>,
        limit: usize,
    ) -> LibreFangResult<Vec<String>> {
        let exclude: Vec<&str> = exclude_prefix.into_iter().collect();
        self.list_keys_with_prefix_excluding(agent_id, prefix, &exclude, limit)
    }

    /// [`Self::list_keys_with_prefix`] with more than one excluded range.
    ///
    /// The unscoped tool scope hides two disjoint regions — the `peer:` framing and the
    /// platform's `compaction_summary_` mirrors (#8645) — and a single exclusion slot cannot
    /// express both. Passing every hidden prefix here keeps `limit` counting only rows the caller can
    /// actually address, exactly as the one-prefix form does for the peer framing.
    pub fn list_keys_with_prefix_excluding(
        &self,
        agent_id: AgentId,
        prefix: &str,
        exclude_prefixes: &[&str],
        limit: usize,
    ) -> LibreFangResult<Vec<String>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let upper = format!("{prefix}\u{10FFFF}");
        // Each exclusion removes its own half-open range, so the scan stays on the
        // primary-key index regardless of how many ranges the caller hides.
        let mut sql = String::from(
            "SELECT key FROM kv_store \
             WHERE agent_id = ?1 AND key >= ?2 AND key < ?3",
        );
        let mut values = vec![
            rusqlite::types::Value::Text(agent_id.0.to_string()),
            rusqlite::types::Value::Text(prefix.to_string()),
            rusqlite::types::Value::Text(upper),
        ];
        for (i, excluded) in exclude_prefixes.iter().enumerate() {
            let lo = 4 + i * 2;
            sql.push_str(&format!(" AND NOT (key >= ?{lo} AND key < ?{})", lo + 1));
            values.push(rusqlite::types::Value::Text((*excluded).to_string()));
            values.push(rusqlite::types::Value::Text(format!(
                "{excluded}\u{10FFFF}"
            )));
        }
        sql.push_str(&format!(
            " ORDER BY key LIMIT ?{}",
            4 + exclude_prefixes.len() * 2
        ));
        values.push(rusqlite::types::Value::Integer(limit as i64));

        let mut stmt = conn.prepare(&sql).map_err(LibreFangError::memory)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(values), |row| {
                let key: String = row.get(0)?;
                Ok(key)
            })
            .map_err(LibreFangError::memory)?;

        let mut keys = Vec::new();
        for row in rows {
            let key = row.map_err(LibreFangError::memory)?;
            keys.push(key);
        }
        Ok(keys)
    }

    /// Save an agent entry to the database.
    pub fn save_agent(&self, entry: &AgentEntry) -> LibreFangResult<()> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        // Use named-field encoding so new fields with #[serde(default)] are
        // handled gracefully when the struct evolves between versions.
        let manifest_blob =
            rmp_serde::to_vec_named(&entry.manifest).map_err(LibreFangError::serialization)?;
        let state_str =
            serde_json::to_string(&entry.state).map_err(LibreFangError::serialization)?;
        let now = Utc::now().to_rfc3339();

        // NOTE(#5138): the `session_id` / `identity` / `source_toml_path`
        // columns are NO LONGER added here. They were previously fired as
        // three `let _ = ALTER TABLE agents ADD COLUMN ...` on every
        // `save_agent`, swallowing the "duplicate column" error on the
        // common path. That bypassed the migration ladder entirely — the
        // columns never appeared in any `migrate_vN`, so `user_version` and
        // the `migrations` audit trail never reflected them, and deleting an
        // `ALTER` in a refactor would silently break fresh installs that
        // never had the column. They are now declared in `migrate_v40`,
        // which runs once at substrate boot inside the laddered transaction.

        let identity_json =
            serde_json::to_string(&entry.identity).map_err(LibreFangError::serialization)?;
        let source_toml_path = entry
            .source_toml_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());

        // Lineage (#7930, schema v54).
        // `parent_recorded` is written as `1` unconditionally: reaching this line means a live `AgentEntry` stated its parentage, so `parent_id IS NULL` on this row from now on means "no parent", not "never asked".
        // Rows still carrying the migration's `DEFAULT 0` are the ones written before v54, and only those.
        //
        // `entry.children` is deliberately NOT written anywhere — it is derived from other rows' `parent_id` on read.
        // See `migrate_v54`, decision 2.
        let parent_id = entry.parent.as_ref().map(|p| p.0.to_string());

        conn.execute(
            "INSERT INTO agents (id, name, manifest, state, created_at, updated_at, session_id, identity, source_toml_path, parent_id, parent_recorded)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1)
             ON CONFLICT(id) DO UPDATE SET name = ?2, manifest = ?3, state = ?4, updated_at = ?6, session_id = ?7, identity = ?8, source_toml_path = ?9, parent_id = ?10, parent_recorded = 1",
            rusqlite::params![
                entry.id.0.to_string(),
                entry.name,
                manifest_blob,
                state_str,
                entry.created_at.to_rfc3339(),
                now,
                entry.session_id.0.to_string(),
                identity_json,
                source_toml_path,
                parent_id,
            ],
        )
        .map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// Agent ids whose `parent_id` is `agent_id`, sorted for a stable snapshot.
    ///
    /// This is the derivation behind [`AgentEntry::children`] (#7930): there is no `children` column, so the child list is recomputed from the authoritative `parent_id` edges on every read.
    /// `idx_agents_parent_id` (schema v54) makes it an index lookup rather than the full-table blob scan it would be if lineage lived inside the `manifest` msgpack.
    ///
    /// Sorted by id text so repeated reads of an unchanged database produce byte-identical output — child lists reach LLM prompts via the topology view, and unordered iteration there silently invalidates provider prompt caches (#3298).
    fn child_ids_of(conn: &rusqlite::Connection, agent_id: &str) -> LibreFangResult<Vec<AgentId>> {
        let mut stmt = conn
            .prepare("SELECT id FROM agents WHERE parent_id = ?1 ORDER BY id")
            .map_err(LibreFangError::memory)?;
        let rows = stmt
            .query_map(rusqlite::params![agent_id], |row| row.get::<_, String>(0))
            .map_err(LibreFangError::memory)?;
        let mut out = Vec::new();
        for row in rows {
            let id_str = row.map_err(LibreFangError::memory)?;
            if let Ok(uuid) = uuid::Uuid::parse_str(&id_str) {
                out.push(AgentId(uuid));
            }
        }
        Ok(out)
    }

    /// Load an agent entry from the database.
    pub fn load_agent(&self, agent_id: AgentId) -> LibreFangResult<Option<AgentEntry>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;

        // Widest form first, narrowing on prepare failure.
        // `parent_id` / `parent_recorded` (schema v54, #7930) are the newest pair, so they head the fallback chain; a database that has not crossed v54 falls through to the pre-existing 9-column form and reports every agent's lineage as unknown rather than as root.
        let mut stmt = conn
            .prepare("SELECT id, name, manifest, state, created_at, updated_at, session_id, identity, source_toml_path, parent_id, parent_recorded FROM agents WHERE id = ?1")
            .or_else(|_| {
                conn.prepare("SELECT id, name, manifest, state, created_at, updated_at, session_id, identity, source_toml_path FROM agents WHERE id = ?1")
            })
            .or_else(|_| {
                conn.prepare("SELECT id, name, manifest, state, created_at, updated_at, session_id, identity FROM agents WHERE id = ?1")
                    .or_else(|_| {
                        conn.prepare("SELECT id, name, manifest, state, created_at, updated_at, session_id FROM agents WHERE id = ?1")
                    })
                    .or_else(|_| {
                        // Fallback without session_id/source_toml_path columns for old DBs
                        conn.prepare("SELECT id, name, manifest, state, created_at, updated_at FROM agents WHERE id = ?1")
                    })
            })
            .map_err(LibreFangError::memory)?;

        let col_count = stmt.column_count();
        let result = stmt.query_row(rusqlite::params![agent_id.0.to_string()], |row| {
            let manifest_blob: Vec<u8> = row.get(2)?;
            let state_str: String = row.get(3)?;
            let created_str: String = row.get(4)?;
            let name: String = row.get(1)?;
            let session_id_str: Option<String> = if col_count >= 7 {
                row.get(6).ok()
            } else {
                None
            };
            let identity_str: Option<String> = if col_count >= 8 {
                row.get(7).ok()
            } else {
                None
            };
            let source_toml_path: Option<String> = if col_count >= 9 {
                row.get(8).ok()
            } else {
                None
            };
            // #7930: absent columns (pre-v54 DB) and a row carrying the migration's `DEFAULT 0` both mean "lineage never recorded".
            let parent_id_str: Option<String> = if col_count >= 10 {
                row.get(9).ok().flatten()
            } else {
                None
            };
            let parent_recorded: bool = if col_count >= 11 {
                row.get::<_, i64>(10).unwrap_or(0) != 0
            } else {
                false
            };
            Ok((
                name,
                manifest_blob,
                state_str,
                created_str,
                session_id_str,
                identity_str,
                source_toml_path,
                parent_id_str,
                parent_recorded,
            ))
        });

        match result {
            Ok((
                name,
                manifest_blob,
                state_str,
                created_str,
                session_id_str,
                identity_str,
                source_toml_path,
                parent_id_str,
                parent_recorded,
            )) => {
                let mut manifest: librefang_types::agent::AgentManifest =
                    rmp_serde::from_slice(&manifest_blob).map_err(LibreFangError::serialization)?;
                // Migrate legacy hand agents: if manifest.is_hand is not set but
                // the agent looks like a hand (tags or name convention), fix it now.
                if !manifest.is_hand {
                    let looks_like_hand = manifest
                        .tags
                        .iter()
                        .any(|t: &String| t.starts_with("hand:"))
                        || name.contains(':');
                    if looks_like_hand {
                        manifest.is_hand = true;
                    }
                }
                let state =
                    serde_json::from_str(&state_str).map_err(LibreFangError::serialization)?;
                let created_at = chrono::DateTime::parse_from_rfc3339(&created_str)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now());
                let session_id = session_id_str
                    .and_then(|s| uuid::Uuid::parse_str(&s).ok())
                    .map(librefang_types::agent::SessionId)
                    .unwrap_or_else(librefang_types::agent::SessionId::new);
                let identity = identity_str
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default();
                let is_hand = manifest.is_hand;
                // #7930: `parent` comes from the column; `children` is derived from the inverse edges, never stored.
                let parent = parent_id_str
                    .as_deref()
                    .and_then(|s| uuid::Uuid::parse_str(s).ok())
                    .map(AgentId);
                let children = Self::child_ids_of(&conn, &agent_id.0.to_string())?;
                Ok(Some(AgentEntry {
                    id: agent_id,
                    name,
                    manifest,
                    state,
                    mode: Default::default(),
                    created_at,
                    last_active: Utc::now(),
                    parent,
                    parent_unknown: !parent_recorded,
                    children,
                    session_id,
                    source_toml_path: source_toml_path.map(std::path::PathBuf::from),
                    tags: vec![],
                    identity,
                    onboarding_completed: false,
                    onboarding_completed_at: None,
                    is_hand,
                    ..Default::default()
                }))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(LibreFangError::memory(e)),
        }
    }

    /// Remove an agent from the database, cascading to all agent-scoped tables.
    ///
    /// SQLite foreign keys are not enforced (`PRAGMA foreign_keys=OFF` default)
    /// and none of these tables declared `ON DELETE CASCADE`, so prior to
    /// this function rows keyed by `agent_id` would accumulate indefinitely
    /// after agent deletion. All DELETEs run inside a single transaction so
    /// a mid-cascade failure leaves no half-removed state.
    ///
    /// NOTE: most callers should use [`MemorySubstrate::remove_agent`]
    /// instead, which wraps sessions + structured cascade in one tx (#3501).
    /// This method does NOT touch `sessions` / `sessions_fts`.
    ///
    /// Tables covered: agents, kv_store, task_queue, memories,
    /// canonical_sessions, usage_events, entities, relations,
    /// approval_audit, prompt_versions, prompt_experiments (plus their
    /// dependent experiment_variants and experiment_metrics rows), and
    /// events via source_agent. Deliberately NOT covered: `audit_entries`
    /// (append-only WORM Merkle trail, #6553).
    pub fn remove_agent(&self, agent_id: AgentId) -> LibreFangResult<()> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let id = agent_id.0.to_string();
        let tx = conn
            .unchecked_transaction()
            .map_err(LibreFangError::memory)?;
        execute_structured_agent_deletes(&tx, &id)?;
        tx.commit().map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// Load all agent entries from the database.
    ///
    /// Uses lenient deserialization (via `serde_compat`) to handle schema-mismatched
    /// fields gracefully. When an agent is loaded with lenient defaults, it is
    /// automatically re-saved to upgrade the stored blob. Duplicate agent names
    /// are deduplicated (first occurrence wins).
    pub fn load_all_agents(&self) -> LibreFangResult<Vec<AgentEntry>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;

        // Try the widest column set first, falling back gracefully.
        // The `parent_id` / `parent_recorded` pair (schema v54, #7930) is newest and therefore first; a database that has not crossed v54 falls through and every agent hydrates with `parent_unknown: true`.
        let mut stmt = conn
            .prepare(
                "SELECT id, name, manifest, state, created_at, updated_at, session_id, identity, source_toml_path, parent_id, parent_recorded FROM agents",
            )
            .or_else(|_| {
                conn.prepare("SELECT id, name, manifest, state, created_at, updated_at, session_id, identity, source_toml_path FROM agents")
            })
            .or_else(|_| {
                conn.prepare("SELECT id, name, manifest, state, created_at, updated_at, session_id, identity FROM agents")
            })
            .or_else(|_| {
                conn.prepare("SELECT id, name, manifest, state, created_at, updated_at, session_id FROM agents")
            })
            .or_else(|_| {
                conn.prepare("SELECT id, name, manifest, state, created_at, updated_at FROM agents")
            })
            .map_err(LibreFangError::memory)?;

        let col_count = stmt.column_count();
        let rows = stmt
            .query_map([], |row| {
                let id_str: String = row.get(0)?;
                let name: String = row.get(1)?;
                let manifest_blob: Vec<u8> = row.get(2)?;
                let state_str: String = row.get(3)?;
                let created_str: String = row.get(4)?;
                let session_id_str: Option<String> = if col_count >= 7 {
                    row.get(6).ok()
                } else {
                    None
                };
                let identity_str: Option<String> = if col_count >= 8 {
                    row.get(7).ok()
                } else {
                    None
                };
                let source_toml_path: Option<String> = if col_count >= 9 {
                    row.get(8).ok()
                } else {
                    None
                };
                // #7930: a missing column (pre-v54 DB) and a `DEFAULT 0` row both mean "lineage never recorded for this agent".
                let parent_id_str: Option<String> = if col_count >= 10 {
                    row.get(9).ok().flatten()
                } else {
                    None
                };
                let parent_recorded: bool = if col_count >= 11 {
                    row.get::<_, i64>(10).unwrap_or(0) != 0
                } else {
                    false
                };
                Ok((
                    id_str,
                    name,
                    manifest_blob,
                    state_str,
                    created_str,
                    session_id_str,
                    identity_str,
                    source_toml_path,
                    parent_id_str,
                    parent_recorded,
                ))
            })
            .map_err(LibreFangError::memory)?;

        let mut agents = Vec::new();
        let mut seen_names = std::collections::HashSet::new();
        let mut repair_queue: Vec<(String, Vec<u8>, String)> = Vec::new();

        for row in rows {
            let (
                id_str,
                name,
                manifest_blob,
                state_str,
                created_str,
                session_id_str,
                identity_str,
                source_toml_path,
                parent_id_str,
                parent_recorded,
            ) = match row {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("Skipping agent row with read error: {e}");
                    continue;
                }
            };

            // Deduplicate: skip agents with names we've already seen
            let name_lower = name.to_lowercase();
            if !seen_names.insert(name_lower) {
                tracing::info!(agent = %name, id = %id_str, "Skipping duplicate agent name");
                continue;
            }

            let agent_id = match uuid::Uuid::parse_str(&id_str).map(librefang_types::agent::AgentId)
            {
                Ok(id) => id,
                Err(e) => {
                    tracing::warn!(agent = %name, "Skipping agent with bad UUID '{id_str}': {e}");
                    continue;
                }
            };

            let mut manifest: librefang_types::agent::AgentManifest = match rmp_serde::from_slice(
                &manifest_blob,
            ) {
                Ok(m) => m,
                Err(e) => {
                    tracing::warn!(
                        agent = %name, id = %id_str,
                        "Skipping agent with incompatible manifest (schema may have changed): {e}"
                    );
                    continue;
                }
            };

            // Migrate legacy hand agents: if manifest.is_hand is not set but the
            // agent looks like a hand (tags or name convention), fix it now so
            // the repaired blob persists the correct value.
            if !manifest.is_hand {
                let looks_like_hand = manifest
                    .tags
                    .iter()
                    .any(|t: &String| t.starts_with("hand:"))
                    || name.contains(':');
                if looks_like_hand {
                    manifest.is_hand = true;
                }
            }

            // Auto-repair: re-serialize with current schema and queue for update.
            // This upgrades the stored blob so future boots don't hit lenient paths.
            let new_blob =
                rmp_serde::to_vec_named(&manifest).map_err(LibreFangError::serialization)?;
            if new_blob != manifest_blob {
                tracing::debug!(
                    agent = %name, id = %id_str,
                    "Auto-repaired agent manifest (schema upgraded)"
                );
                repair_queue.push((id_str.clone(), new_blob, name.clone()));
            }

            let state = match serde_json::from_str(&state_str) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(agent = %name, "Skipping agent with bad state: {e}");
                    continue;
                }
            };
            let created_at = chrono::DateTime::parse_from_rfc3339(&created_str)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            let session_id = session_id_str
                .and_then(|s| uuid::Uuid::parse_str(&s).ok())
                .map(librefang_types::agent::SessionId)
                .unwrap_or_else(librefang_types::agent::SessionId::new);

            let identity = identity_str
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();

            let is_hand = manifest.is_hand;
            // #7930: `parent` from the column.
            // `children` is filled in below, once every row has been read, by inverting these edges in memory — there is no `children` column to disagree with them.
            let parent = parent_id_str
                .as_deref()
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
                .map(librefang_types::agent::AgentId);
            agents.push(AgentEntry {
                id: agent_id,
                name,
                manifest,
                state,
                mode: Default::default(),
                created_at,
                last_active: Utc::now(),
                parent,
                parent_unknown: !parent_recorded,
                children: vec![],
                session_id,
                source_toml_path: source_toml_path.map(std::path::PathBuf::from),
                tags: vec![],
                identity,
                onboarding_completed: false,
                onboarding_completed_at: None,
                is_hand,
                ..Default::default()
            });
        }

        // Derive `children` by inverting the `parent` edges just read (#7930).
        //
        // Doing it here rather than with a per-agent `WHERE parent_id = ?` keeps the whole rehydration at one table scan, and — more importantly — derives the child lists from exactly the set of rows that survived the skip-and-continue filters above.
        // A row dropped for a bad UUID or an undeserialisable manifest therefore cannot appear as somebody's child, which a second independent query against the table would have let happen.
        //
        // `BTreeMap` rather than `HashMap`: child lists reach LLM prompts through the topology view, and HashMap iteration order varies per process, which invalidates provider prompt caches on unchanged content (#3298).
        // Keyed by the inner `Uuid` because `AgentId` is deliberately not `Ord`.
        let mut children_by_parent: std::collections::BTreeMap<uuid::Uuid, Vec<AgentId>> =
            std::collections::BTreeMap::new();
        for agent in &agents {
            if let Some(parent_id) = agent.parent {
                children_by_parent
                    .entry(parent_id.0)
                    .or_default()
                    .push(agent.id);
            }
        }
        for list in children_by_parent.values_mut() {
            list.sort_by_key(|id| id.0);
        }
        for agent in &mut agents {
            if let Some(children) = children_by_parent.get(&agent.id.0) {
                agent.children = children.clone();
            }
        }

        // Apply queued repairs (re-save upgraded blobs)
        for (id_str, new_blob, name) in repair_queue {
            if let Err(e) = conn.execute(
                "UPDATE agents SET manifest = ?1 WHERE id = ?2",
                rusqlite::params![new_blob, id_str],
            ) {
                tracing::warn!(agent = %name, "Failed to auto-repair agent blob: {e}");
            }
        }

        Ok(agents)
    }

    /// List all agents in the database.
    pub fn list_agents(&self) -> LibreFangResult<Vec<(String, String, String)>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare("SELECT id, name, state FROM agents")
            .map_err(LibreFangError::memory)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(LibreFangError::memory)?;
        let mut agents = Vec::new();
        for row in rows {
            agents.push(row.map_err(LibreFangError::memory)?);
        }
        Ok(agents)
    }
}

/// Run every structured-store DELETE for an agent inside the caller's
/// transaction. [`StructuredStore::remove_agent`] and
/// [`crate::substrate::MemorySubstrate::remove_agent`] both share this
/// helper, and the tables come from
/// [`AGENT_SCOPED_TABLES`](crate::agent_tables::AGENT_SCOPED_TABLES), so a new
/// agent-scoped table only has to be added in one place — and everything
/// that asks whether an agent still has rows sees it too.
///
/// The two subquery-scoped deletes below are not `(table, column)` shaped,
/// so they are spelled out here rather than listed in the constant. They
/// must run before `prompt_experiments` is cleared — otherwise the
/// `IN (SELECT ...)` matches nothing.
pub(crate) fn execute_structured_agent_deletes(
    tx: &rusqlite::Transaction<'_>,
    agent_id: &str,
) -> LibreFangResult<()> {
    for stmt in [
        "DELETE FROM experiment_metrics \
         WHERE experiment_id IN (SELECT id FROM prompt_experiments WHERE agent_id = ?1)",
        "DELETE FROM experiment_variants \
         WHERE experiment_id IN (SELECT id FROM prompt_experiments WHERE agent_id = ?1)",
    ] {
        tx.execute(stmt, rusqlite::params![agent_id])
            .map_err(LibreFangError::memory)?;
    }
    execute_agent_deletes(tx, agent_id, AgentTableGroup::Structured)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration::run_migrations;

    fn setup() -> StructuredStore {
        let pool = Pool::builder()
            .max_size(1)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        run_migrations(&pool.get().unwrap()).unwrap();
        StructuredStore::new(pool)
    }

    /// File-backed store with a multi-connection pool so two threads can
    /// genuinely contend for the SQLite write lock. An in-memory
    /// `:memory:` DB with `max_size(1)` cannot exercise the race the
    /// transactional `modify` fixes.
    ///
    /// The pragmas must match what a file-backed store actually runs with in production, and they must be applied via `with_init` rather than to one connection pulled from the pool after `build()`: r2d2 defaults `min_idle` to `max_size`, so it eagerly opens up to 8 connections in the background and every subsequent checkout can hand out a fresh one on demand.
    ///
    /// `busy_timeout` alone is not enough, and a pool configured with only that flaked on Windows CI with "database is locked" (`SQLITE_BUSY`).
    /// Without `journal_mode=WAL` the database runs in rollback-journal mode, where committing a `BEGIN IMMEDIATE` transaction has to promote RESERVED to EXCLUSIVE and therefore has to wait for every other connection to drop its SHARED read lock.
    /// SQLite deliberately does *not* invoke the busy handler on that promotion path — two connections each waiting for the other to release a read lock would deadlock — so it returns `SQLITE_BUSY` immediately and the timeout never applies.
    /// Every file-backed pool in production is built with `DEFAULT_CONNECTION_PRAGMAS`, which selects WAL, where writers serialise on a single write lock that the busy handler *does* cover; the only pools without it are `:memory:` ones pinned to `max_size(1)`, which cannot contend at all.
    /// Configuring the test differently from production meant this regression test exercised a lock-escalation path the store is never deployed on.
    fn setup_file_backed(path: &std::path::Path) -> StructuredStore {
        let pool = Pool::builder()
            .max_size(8)
            .build(SqliteConnectionManager::file(path).with_init(|c| {
                c.execute_batch(crate::substrate::DEFAULT_CONNECTION_PRAGMAS)?;
                // Longer than the 5 s production default: CI runners are slow and 24 threads contend far harder than any real workload.
                c.busy_timeout(std::time::Duration::from_secs(30))
            }))
            .unwrap();
        run_migrations(&pool.get().unwrap()).unwrap();
        StructuredStore::new(pool)
    }

    #[test]
    fn file_backed_test_pool_runs_in_wal_like_production() {
        // Guard for the #7905 main-red: `modify_concurrent_appends_lose_no_writes_5138` contends 24 threads on one key, and in rollback-journal mode the commit-time RESERVED -> EXCLUSIVE promotion returns SQLITE_BUSY without ever consulting the busy handler.
        // The pool has already been "fixed" once by raising busy_timeout, which cannot help on that path.
        // Pin the journal mode so the next edit to the helper cannot silently drop back to a configuration production never uses.
        let tmp = tempfile::tempdir().unwrap();
        let store = setup_file_backed(&tmp.path().join("kv.db"));
        let conn = store.pool.get().unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            mode.to_ascii_lowercase(),
            "wal",
            "the file-backed test pool must use the production pragmas"
        );
    }

    #[test]
    fn modify_concurrent_appends_lose_no_writes_5138() {
        // Regression for #5138: a plain get -> mutate -> set on a single
        // shared key drops one of two concurrent appends (last writer
        // wins). `modify` runs the RMW under BEGIN IMMEDIATE so both
        // appends must survive.
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("kv.db");
        let store = setup_file_backed(&db);
        let agent = AgentId::new();
        store.set(agent, "arr", serde_json::json!([])).unwrap();

        let n = 24usize;
        std::thread::scope(|s| {
            for i in 0..n {
                let store = store.clone();
                s.spawn(move || {
                    store
                        .modify(agent, "arr", |cur| {
                            let mut v = match cur {
                                Some(serde_json::Value::Array(a)) => a,
                                _ => Vec::new(),
                            };
                            v.push(serde_json::json!(i));
                            Ok((serde_json::Value::Array(v), ()))
                        })
                        .unwrap();
                });
            }
        });

        let final_arr = match store.get(agent, "arr").unwrap() {
            Some(serde_json::Value::Array(a)) => a,
            other => panic!("expected array, got {other:?}"),
        };
        assert_eq!(
            final_arr.len(),
            n,
            "every concurrent append must persist; lost-update race not fixed"
        );
        let mut seen: Vec<u64> = final_arr.iter().map(|v| v.as_u64().unwrap()).collect();
        seen.sort_unstable();
        let expected: Vec<u64> = (0..n as u64).collect();
        assert_eq!(seen, expected, "no individual write may be clobbered");
    }

    #[test]
    fn modify_error_aborts_without_writing_5138() {
        let store = setup();
        let agent = AgentId::new();
        store.set(agent, "k", serde_json::json!("orig")).unwrap();
        let err = store.modify(agent, "k", |_cur| {
            Err::<(serde_json::Value, ()), _>(LibreFangError::InvalidInput("nope".into()))
        });
        assert!(matches!(err, Err(LibreFangError::InvalidInput(_))));
        // Row unchanged — the aborted tx must not have written.
        assert_eq!(
            store.get(agent, "k").unwrap(),
            Some(serde_json::json!("orig"))
        );
    }

    #[test]
    fn set_returning_existed_reports_atomic_transition_5138() {
        let store = setup();
        let agent = AgentId::new();
        // First write: key did not exist -> false (Created).
        assert!(!store
            .set_returning_existed(agent, "k", serde_json::json!(1))
            .unwrap());
        // Second write: key existed -> true (Updated).
        assert!(store
            .set_returning_existed(agent, "k", serde_json::json!(2))
            .unwrap());
        assert_eq!(store.get(agent, "k").unwrap(), Some(serde_json::json!(2)));
    }

    #[test]
    fn kv_value_size_cap_rejects_oversized_blob_5138() {
        let store = setup();
        let agent = AgentId::new();
        // Build a value whose serialized form exceeds MAX_KV_VALUE_BYTES.
        let big = "x".repeat(MAX_KV_VALUE_BYTES + 1);
        let v = serde_json::json!(big);
        let err = store.set(agent, "k", v.clone());
        assert!(
            matches!(err, Err(LibreFangError::InvalidInput(_))),
            "oversized set must be rejected, got {err:?}"
        );
        // The over-limit write must not have landed a row.
        assert_eq!(store.get(agent, "k").unwrap(), None);
        // Same guard via modify and set_returning_existed.
        assert!(matches!(
            store.modify(agent, "k", |_| Ok((v.clone(), ()))),
            Err(LibreFangError::InvalidInput(_))
        ));
        assert!(matches!(
            store.set_returning_existed(agent, "k", v),
            Err(LibreFangError::InvalidInput(_))
        ));
        // A value at exactly the limit is accepted.
        let ok_blob_str = "y".repeat(MAX_KV_VALUE_BYTES - 16);
        store
            .set(agent, "k2", serde_json::json!(ok_blob_str))
            .expect("value within the cap must be accepted");
    }

    #[test]
    fn test_kv_set_get() {
        let store = setup();
        let agent_id = AgentId::new();
        store
            .set(agent_id, "test_key", serde_json::json!("test_value"))
            .unwrap();
        let value = store.get(agent_id, "test_key").unwrap();
        assert_eq!(value, Some(serde_json::json!("test_value")));
    }

    #[test]
    fn test_kv_get_missing() {
        let store = setup();
        let agent_id = AgentId::new();
        let value = store.get(agent_id, "nonexistent").unwrap();
        assert!(value.is_none());
    }

    #[test]
    fn list_keys_with_prefix_selects_only_the_covered_keys() {
        let store = setup();
        let agent_id = AgentId::new();
        for key in [
            "ab", "abc", "abd", "abz",
            // A key that *contains* the prefix but does not start with it: the range must not degenerate into an infix match.
            "zab", "a", "b",
        ] {
            store.set(agent_id, key, serde_json::json!(1)).unwrap();
        }

        let mut found = store
            .list_keys_with_prefix(agent_id, "ab", None, 10)
            .unwrap();
        assert_eq!(found, ["ab", "abc", "abd", "abz"]);

        // `key >= prefix` also means the bare prefix itself is a candidate.
        let single = store
            .list_keys_with_prefix(agent_id, "a", None, 10)
            .unwrap();
        assert_eq!(single, ["a", "ab", "abc", "abd", "abz"]);

        found = store
            .list_keys_with_prefix(agent_id, "abd", None, 10)
            .unwrap();
        assert_eq!(found, ["abd"]);

        // Nothing above the prefix that diverges from it earlier: `zab` sorts after `ab` and would be in the range of a `key >= prefix` without the upper bound.
        assert!(!found.contains(&"zab".to_string()));
    }

    #[test]
    fn list_keys_with_prefix_respects_limit_and_orders_by_key() {
        let store = setup();
        let agent_id = AgentId::new();
        for key in ["k1", "k2", "k3", "k4"] {
            store.set(agent_id, key, serde_json::json!(1)).unwrap();
        }

        assert_eq!(
            store.list_keys_with_prefix(agent_id, "k", None, 2).unwrap(),
            ["k1", "k2"]
        );
        assert!(store
            .list_keys_with_prefix(agent_id, "k", None, 0)
            .unwrap()
            .is_empty());
    }

    /// The exclusion exists because `LIMIT` runs inside the query: rows a caller will discard downstream must not be handed the slots (#8625 review).
    /// These keys are shaped like the kernel's per-peer framing, where that is not a hypothetical — the framing lives inside the owning agent's namespace.
    #[test]
    fn list_keys_with_prefix_excludes_the_given_prefix_before_applying_the_limit() {
        let store = setup();
        let agent_id = AgentId::new();
        for key in ["peer:p1:k1", "peer:p1:k2", "peerA-global", "peel", "peers"] {
            store.set(agent_id, key, serde_json::json!(1)).unwrap();
        }

        // Without the exclusion the two peer rows eat the limit and the key the caller can actually address is never reached.
        assert_eq!(
            store
                .list_keys_with_prefix(agent_id, "peer", None, 2)
                .unwrap(),
            ["peer:p1:k1", "peer:p1:k2"]
        );
        assert_eq!(
            store
                .list_keys_with_prefix(agent_id, "peer", Some("peer:"), 2)
                .unwrap(),
            ["peerA-global", "peers"]
        );

        // The limit counts rows that survive the exclusion, not rows scanned.
        assert_eq!(
            store
                .list_keys_with_prefix(agent_id, "pee", Some("peer:"), 1)
                .unwrap(),
            ["peel"]
        );
        assert_eq!(
            store
                .list_keys_with_prefix(agent_id, "pee", Some("peer:"), 10)
                .unwrap(),
            ["peel", "peerA-global", "peers"]
        );
    }

    #[test]
    fn list_keys_with_prefix_exclusion_outside_the_range_changes_nothing() {
        let store = setup();
        let agent_id = AgentId::new();
        for key in ["ab", "abc"] {
            store.set(agent_id, key, serde_json::json!(1)).unwrap();
        }

        // An excluded range above the search range leaves every row in place...
        assert_eq!(
            store
                .list_keys_with_prefix(agent_id, "ab", Some("zz"), 10)
                .unwrap(),
            ["ab", "abc"]
        );
        // ...and so does one below it, because the search range already starts past it.
        assert_eq!(
            store
                .list_keys_with_prefix(agent_id, "ab", Some("aa"), 10)
                .unwrap(),
            ["ab", "abc"]
        );

        // The degenerate case is the empty prefix, which covers every row; no caller reaches it (the kernel passes either `None` or its reserved framing).
        assert!(store
            .list_keys_with_prefix(agent_id, "ab", Some(""), 10)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn list_keys_with_prefix_is_scoped_to_the_agent() {
        let store = setup();
        let agent_a = AgentId::new();
        let agent_b = AgentId::new();
        store
            .set(agent_a, "shared-name-a", serde_json::json!(1))
            .unwrap();
        store
            .set(agent_b, "shared-name-b", serde_json::json!(1))
            .unwrap();

        assert_eq!(
            store
                .list_keys_with_prefix(agent_a, "shared", None, 10)
                .unwrap(),
            ["shared-name-a"]
        );
        assert_eq!(
            store
                .list_keys_with_prefix(agent_b, "shared", None, 10)
                .unwrap(),
            ["shared-name-b"]
        );
    }

    #[test]
    fn list_keys_with_prefix_covers_non_ascii_prefixes() {
        let store = setup();
        let agent_id = AgentId::new();
        for key in ["заметка-один", "заметка-два", "проект"] {
            store.set(agent_id, key, serde_json::json!(1)).unwrap();
        }

        // Byte order (BINARY collation) puts `-два` before `-один`: `д` is D0 B4 and `о` is D0 BE.
        assert_eq!(
            store
                .list_keys_with_prefix(agent_id, "заметка", None, 10)
                .unwrap(),
            ["заметка-два", "заметка-один"]
        );
        // A prefix ending mid-character is not a valid `str` and cannot be requested; the char-level prefix above is the only shape callers use.
        assert_eq!(
            store
                .list_keys_with_prefix(agent_id, "за", None, 10)
                .unwrap(),
            ["заметка-два", "заметка-один"]
        );
        assert!(store
            .list_keys_with_prefix(agent_id, "ит", None, 10)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn test_kv_delete() {
        let store = setup();
        let agent_id = AgentId::new();
        store
            .set(agent_id, "to_delete", serde_json::json!(42))
            .unwrap();
        store.delete(agent_id, "to_delete").unwrap();
        let value = store.get(agent_id, "to_delete").unwrap();
        assert!(value.is_none());
    }

    #[test]
    fn test_kv_update() {
        let store = setup();
        let agent_id = AgentId::new();
        store.set(agent_id, "key", serde_json::json!("v1")).unwrap();
        store.set(agent_id, "key", serde_json::json!("v2")).unwrap();
        let value = store.get(agent_id, "key").unwrap();
        assert_eq!(value, Some(serde_json::json!("v2")));
    }

    #[test]
    fn kv_namespace_guard_blocks_unauthorised_read() {
        use crate::namespace_acl::MemoryNamespaceGuard;
        use librefang_types::user_policy::UserMemoryAccess;

        let store = setup();
        let agent_id = AgentId::new();
        store
            .set(agent_id, "secret", serde_json::json!("treasure map"))
            .unwrap();

        // Guard with no read access at all.
        let guard = MemoryNamespaceGuard::new(UserMemoryAccess::default());
        let err = store.get_with_guard(agent_id, "secret", &guard);
        assert!(matches!(
            err,
            Err(librefang_types::error::LibreFangError::AuthDenied(_))
        ));
    }

    #[test]
    fn kv_namespace_guard_allows_matching_prefix() {
        use crate::namespace_acl::MemoryNamespaceGuard;
        use librefang_types::user_policy::UserMemoryAccess;

        let store = setup();
        let agent_id = AgentId::new();
        store
            .set(agent_id, "user_alice", serde_json::json!("hello"))
            .unwrap();

        let guard = MemoryNamespaceGuard::new(UserMemoryAccess {
            readable_namespaces: vec!["kv:user_*".into()],
            ..Default::default()
        });
        let v = store
            .get_with_guard(agent_id, "user_alice", &guard)
            .unwrap();
        assert_eq!(v, Some(serde_json::json!("hello")));

        // A different key prefix is denied.
        store
            .set(agent_id, "internal", serde_json::json!("nope"))
            .unwrap();
        assert!(matches!(
            store.get_with_guard(agent_id, "internal", &guard),
            Err(librefang_types::error::LibreFangError::AuthDenied(_))
        ));
    }

    #[test]
    fn kv_namespace_guard_delete_requires_flag() {
        use crate::namespace_acl::MemoryNamespaceGuard;
        use librefang_types::user_policy::UserMemoryAccess;

        let store = setup();
        let agent_id = AgentId::new();
        store.set(agent_id, "tmp", serde_json::json!(1)).unwrap();

        // Write access without delete_allowed → blocked.
        let no_delete = MemoryNamespaceGuard::new(UserMemoryAccess {
            readable_namespaces: vec!["*".into()],
            writable_namespaces: vec!["*".into()],
            delete_allowed: false,
            ..Default::default()
        });
        assert!(matches!(
            store.delete_with_guard(agent_id, "tmp", &no_delete),
            Err(librefang_types::error::LibreFangError::AuthDenied(_))
        ));

        // delete_allowed → succeeds.
        let with_delete = MemoryNamespaceGuard::new(UserMemoryAccess {
            readable_namespaces: vec!["*".into()],
            writable_namespaces: vec!["*".into()],
            delete_allowed: true,
            ..Default::default()
        });
        store
            .delete_with_guard(agent_id, "tmp", &with_delete)
            .unwrap();
        assert!(store.get(agent_id, "tmp").unwrap().is_none());
    }

    #[test]
    fn test_save_and_load_agent_source_toml_path() {
        let store = setup();
        let agent_id = AgentId::new();
        let entry = AgentEntry {
            id: agent_id,
            name: "test-agent".to_string(),
            manifest: librefang_types::agent::AgentManifest::default(),
            state: librefang_types::agent::AgentState::Running,
            mode: Default::default(),
            created_at: Utc::now(),
            last_active: Utc::now(),
            parent: None,
            children: vec![],
            session_id: librefang_types::agent::SessionId::new(),
            source_toml_path: Some(std::path::PathBuf::from("/tmp/test-agent/agent.toml")),
            tags: vec![],
            identity: Default::default(),
            onboarding_completed: false,
            onboarding_completed_at: None,
            is_hand: false,
            ..Default::default()
        };

        store.save_agent(&entry).unwrap();
        let loaded = store.load_agent(agent_id).unwrap().unwrap();
        assert_eq!(
            loaded.source_toml_path,
            Some(std::path::PathBuf::from("/tmp/test-agent/agent.toml"))
        );
    }

    // ---------------------------------------------------------------------
    // Agent lineage persistence (#7930)
    // ---------------------------------------------------------------------

    /// Build a minimal saveable entry with a given id and parent.
    fn lineage_entry(id: AgentId, name: &str, parent: Option<AgentId>) -> AgentEntry {
        AgentEntry {
            id,
            name: name.to_string(),
            manifest: librefang_types::agent::AgentManifest::default(),
            state: librefang_types::agent::AgentState::Running,
            created_at: Utc::now(),
            last_active: Utc::now(),
            parent,
            session_id: librefang_types::agent::SessionId::new(),
            ..Default::default()
        }
    }

    /// The exact regression from #7930: before schema v54 there was no column for `parent`, so this round-trip returned `None` for a child agent and the API reported `parent_agent_id: null` for it after every restart.
    #[test]
    fn agent_parent_survives_a_store_round_trip() {
        let store = setup();
        let parent_id = AgentId::new();
        let child_id = AgentId::new();

        store
            .save_agent(&lineage_entry(parent_id, "parent", None))
            .unwrap();
        store
            .save_agent(&lineage_entry(child_id, "child", Some(parent_id)))
            .unwrap();

        let loaded = store.load_agent(child_id).unwrap().unwrap();
        assert_eq!(
            loaded.parent,
            Some(parent_id),
            "the child's parent link must survive reload — this is #7930"
        );
        assert!(
            !loaded.parent_unknown,
            "a row written after v54 has authoritative lineage"
        );

        let all = store.load_all_agents().unwrap();
        let child = all.iter().find(|a| a.id == child_id).unwrap();
        assert_eq!(
            child.parent,
            Some(parent_id),
            "load_all_agents is the boot path — it must agree with load_agent"
        );
    }

    /// A root agent saved after v54 reports `None` *authoritatively*: the API may render it as a top-level agent, which it may not do for a pre-v54 row (see `pre_v54_agent_row_reports_unknown_lineage_not_root`).
    #[test]
    fn root_agent_saved_after_v54_is_a_known_root() {
        let store = setup();
        let id = AgentId::new();
        store.save_agent(&lineage_entry(id, "solo", None)).unwrap();

        let loaded = store.load_agent(id).unwrap().unwrap();
        assert_eq!(loaded.parent, None);
        assert!(
            !loaded.parent_unknown,
            "a genuine root agent must be distinguishable from an unrecorded one"
        );
    }

    /// `children` has no column — it is recomputed from the `parent_id` edges.
    #[test]
    fn children_are_derived_from_parent_edges_and_sorted() {
        let store = setup();
        let parent_id = AgentId::new();
        let mut child_ids = vec![AgentId::new(), AgentId::new(), AgentId::new()];

        store
            .save_agent(&lineage_entry(parent_id, "parent", None))
            .unwrap();
        for (i, cid) in child_ids.iter().enumerate() {
            store
                .save_agent(&lineage_entry(*cid, &format!("child-{i}"), Some(parent_id)))
                .unwrap();
        }
        // An unrelated root agent must not be swept into the child list.
        store
            .save_agent(&lineage_entry(AgentId::new(), "unrelated", None))
            .unwrap();

        child_ids.sort_by_key(|id| id.0);

        let loaded = store.load_agent(parent_id).unwrap().unwrap();
        assert_eq!(
            loaded.children, child_ids,
            "load_agent must derive children from parent_id, sorted by id"
        );

        let all = store.load_all_agents().unwrap();
        let parent = all.iter().find(|a| a.id == parent_id).unwrap();
        assert_eq!(
            parent.children, child_ids,
            "load_all_agents must derive the same list as load_agent"
        );
        let unrelated = all.iter().find(|a| a.name == "unrelated").unwrap();
        assert!(unrelated.children.is_empty());
    }

    /// Re-pointing a child at a new parent must move it, not duplicate it.
    /// This is what a stored `children` column could not have guaranteed: `spawn_agent_inner` appends to the parent's in-memory list and persists only the child row, so the old parent's stored list would have kept the child forever.
    #[test]
    fn reparenting_moves_the_child_rather_than_duplicating_it() {
        let store = setup();
        let old_parent = AgentId::new();
        let new_parent = AgentId::new();
        let child_id = AgentId::new();

        store
            .save_agent(&lineage_entry(old_parent, "old-parent", None))
            .unwrap();
        store
            .save_agent(&lineage_entry(new_parent, "new-parent", None))
            .unwrap();
        store
            .save_agent(&lineage_entry(child_id, "child", Some(old_parent)))
            .unwrap();
        store
            .save_agent(&lineage_entry(child_id, "child", Some(new_parent)))
            .unwrap();

        assert_eq!(
            store.load_agent(old_parent).unwrap().unwrap().children,
            Vec::<AgentId>::new(),
            "the old parent must lose the child — two stored copies could not have agreed"
        );
        assert_eq!(
            store.load_agent(new_parent).unwrap().unwrap().children,
            vec![child_id]
        );
        assert_eq!(
            store.load_agent(child_id).unwrap().unwrap().parent,
            Some(new_parent)
        );
    }

    /// A row written before schema v54 must report lineage as *unknown*.
    /// Reading it as a root agent would replace #7930's wrong `null` with a confidently wrong "this agent has no parent".
    #[test]
    fn pre_v54_agent_row_reports_unknown_lineage_not_root() {
        let store = setup();
        let id = AgentId::new();
        store
            .save_agent(&lineage_entry(id, "legacy", None))
            .unwrap();

        // Reproduce exactly what `ALTER TABLE agents ADD COLUMN parent_recorded INTEGER NOT NULL DEFAULT 0` leaves behind for a row that already existed.
        {
            let conn = store.pool.get().unwrap();
            conn.execute(
                "UPDATE agents SET parent_id = NULL, parent_recorded = 0 WHERE id = ?1",
                rusqlite::params![id.0.to_string()],
            )
            .unwrap();
        }

        let loaded = store.load_agent(id).unwrap().unwrap();
        assert_eq!(loaded.parent, None);
        assert!(
            loaded.parent_unknown,
            "a pre-v54 row must NOT start claiming to be a root agent"
        );

        let all = store.load_all_agents().unwrap();
        let legacy = all.iter().find(|a| a.id == id).unwrap();
        assert!(
            legacy.parent_unknown,
            "load_all_agents (the boot path) must agree that the lineage is unknown"
        );
    }

    /// Saving a pre-v54 row again promotes it out of "unknown": the caller just stated its lineage, so `parent_recorded` flips to 1.
    #[test]
    fn re_saving_a_pre_v54_row_records_its_lineage() {
        let store = setup();
        let id = AgentId::new();
        store
            .save_agent(&lineage_entry(id, "legacy", None))
            .unwrap();
        {
            let conn = store.pool.get().unwrap();
            conn.execute(
                "UPDATE agents SET parent_recorded = 0 WHERE id = ?1",
                rusqlite::params![id.0.to_string()],
            )
            .unwrap();
        }
        assert!(store.load_agent(id).unwrap().unwrap().parent_unknown);

        store
            .save_agent(&lineage_entry(id, "legacy", None))
            .unwrap();
        assert!(
            !store.load_agent(id).unwrap().unwrap().parent_unknown,
            "an explicit save states the lineage, so the row is no longer unknown"
        );
    }

    /// Regression guard for the audit item
    /// `agent-cascade-delete-missing-tables`: every table with an
    /// `agent_id` column MUST be purged when an agent is deleted.
    /// Walks `sqlite_master` for every user table, then `PRAGMA
    /// table_info` for each, to discover the agent-keyed set; seeds
    /// one row per table for the target agent and one row per table
    /// for an unrelated control agent; runs the cascade; asserts the
    /// target's rows are gone but the control's survive. A new
    /// agent-keyed table added in a future migration without a
    /// corresponding `DELETE FROM <table> WHERE agent_id = ?1` line
    /// in `execute_structured_agent_deletes` (or the sibling
    /// `execute_session_agent_deletes` for `sessions`) will cause
    /// this test to fail at the assertion below with the offending
    /// table name printed, blocking the regression at CI time.
    ///
    /// Excluded tables (audit doc listed but they are not in fact
    /// agent-scoped at this layer):
    ///
    /// - `paired_devices` — no `agent_id` column (devices are
    ///   operator-scoped, not per-agent); they continue to
    ///   authenticate against the operator's API key, not any
    ///   particular agent. Bearer-token-replay-against-deleted-agent
    ///   is therefore not the right framing — that path is governed
    ///   by paired-device lifecycle, not agent lifecycle.
    /// - `idempotency_keys` — no `agent_id` column; keys are scoped
    ///   by request `Idempotency-Key` value, not by agent.
    /// - `workflow_runs` — `workflow_id` column exists, but there
    ///   is no `workflows.agent_id` mapping at the
    ///   `librefang-memory` layer (workflow definitions live in
    ///   `librefang-kernel` + YAML on disk). Per-agent scoping must
    ///   be done at the kernel layer if it is ever needed; out of
    ///   scope for this fix.
    #[test]
    fn agent_cascade_purges_every_agent_keyed_table() {
        // If `column` carries a `CHECK (<column> IN ('a','b',...))` allow-list
        // in `table`'s schema, return the first permitted literal. The generic
        // seeder below uses it so a CHECK-constrained enum column (e.g.
        // `goal_runs.phase`) gets a value the DB accepts instead of a `seed-N`
        // placeholder that would trip the constraint. Returns None for any
        // other CHECK shape, so it can only help — never regress — existing
        // tables.
        fn check_in_first_literal(
            conn: &rusqlite::Connection,
            table: &str,
            column: &str,
        ) -> Option<String> {
            let sql: String = conn
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type='table' AND name=?1",
                    [table],
                    |row| row.get(0),
                )
                .ok()?;
            let needle = format!("{column} IN (");
            let start = sql.find(&needle)? + needle.len();
            let rest = &sql[start..];
            let open = rest.find('\'')? + 1;
            let close = rest[open..].find('\'')? + open;
            Some(rest[open..close].to_string())
        }

        // Use the substrate's own remove path so we exercise the
        // exact transaction that runs in production (it invokes
        // both `execute_session_agent_deletes` and
        // `execute_structured_agent_deletes` in one tx).
        let pool = Pool::builder()
            .max_size(2)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        run_migrations(&pool.get().unwrap()).unwrap();

        let conn = pool.get().unwrap();

        // Discover every user table.
        let user_tables: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT name FROM sqlite_master \
                     WHERE type='table' \
                       AND name NOT LIKE 'sqlite_%' \
                       AND name NOT LIKE '%_fts%' \
                       AND name NOT IN ('migrations')",
                )
                .unwrap();
            stmt.query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert!(
            user_tables.len() > 10,
            "schema discovery sanity: expected many tables, found {}",
            user_tables.len()
        );

        // Discover the agent-keyed subset. A column named `agent_id`
        // is the canonical signal; `source_agent` is the historical
        // alias in `events` (already purged by the cascade).
        let mut agent_keyed: Vec<String> = Vec::new();
        for table in &user_tables {
            let mut stmt = conn
                .prepare(&format!("PRAGMA table_info({table})"))
                .unwrap();
            let cols: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            if cols.iter().any(|c| c == "agent_id" || c == "source_agent") {
                agent_keyed.push(table.clone());
            }
        }
        // Sanity: we know at least these are agent-keyed. If the
        // schema regresses below this floor the test is wrong, not
        // production.
        for must_have in ["audit_entries", "kv_store", "memories", "pending_approvals"] {
            assert!(
                agent_keyed.iter().any(|t| t == must_have),
                "schema sanity: expected {must_have} in agent-keyed set; got {agent_keyed:?}",
            );
        }

        // Tables that carry an agent-scoping column but are deliberately
        // NOT purged by the agent cascade. Keep this list tiny and
        // documented — any discovered agent-keyed table that is neither
        // cascaded nor listed here trips the purge assertion below.
        //
        // Note: `group_roster` (v28) is intentionally absent here. It has
        // NO `agent_id` / `source_agent` column at all (it is keyed by
        // `channel_type` + `chat_id` + `user_id`; rows model group-chat
        // membership, not agent ownership), so the discovery loop above
        // never adds it to `agent_keyed` and there is nothing to exempt.
        // Removing an agent must not delete a chat's roster.
        // `audit_entries` is agent-keyed but is the append-only WORM Merkle
        // trail — purging an agent must never delete its rows (that opens a
        // hash-chain gap that trips `security verify`), so it is intentionally
        // excluded from the cascade (#6553). Its preservation is asserted
        // separately in `agent_purge_preserves_audit_entries_worm_6553`.
        let not_cascaded: std::collections::HashSet<&str> = ["audit_entries"].into_iter().collect();

        // The agent-scoping column for a given table.
        let id_col = |table: &str| -> &'static str {
            match table {
                "agents" => "id",
                "events" => "source_agent",
                _ => "agent_id",
            }
        };

        // Tables the cascade is expected to purge: every discovered
        // agent-keyed table minus the documented exceptions, plus
        // `agents` itself (keyed by `id`, not discovered above).
        // `agents` goes FIRST so it exists before we seed tables that
        // foreign-key it (e.g. prompt_experiments.agent_id → agents.id);
        // foreign_keys is ON in this build.
        let mut to_purge: Vec<String> = vec!["agents".to_string()];
        to_purge.extend(
            agent_keyed
                .iter()
                .filter(|t| !not_cascaded.contains(t.as_str()))
                .cloned(),
        );

        // Seed one *valid, complete* row per purge-expected table for two
        // distinct agents — the target (removed) and a control (must
        // survive). The previous version inserted only the agent column
        // with `INSERT OR IGNORE`, so every table with another NOT NULL
        // column silently seeded zero rows and the purge assertion was
        // vacuous. Walk the schema and supply a distinct value for every
        // NOT NULL column instead.
        let target = AgentId::new();
        let control = AgentId::new();
        let target_str = target.to_string();
        let control_str = control.to_string();

        // Monotonic counter → every supplied value is unique, so UNIQUE
        // constraints never collide between the two seeded rows.
        let mut seq: i64 = 0;

        for ag in [&target_str, &control_str] {
            for table in &to_purge {
                let agent_col = id_col(table);
                // (name, declared_type, notnull) for every column.
                let info: Vec<(String, String, bool)> = {
                    let mut stmt = conn
                        .prepare(&format!("PRAGMA table_info({table})"))
                        .unwrap();
                    stmt.query_map([], |row| {
                        Ok((
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, i64>(3)? != 0,
                        ))
                    })
                    .unwrap()
                    .map(|r| r.unwrap())
                    .collect()
                };

                let mut cols: Vec<String> = Vec::new();
                let mut vals: Vec<rusqlite::types::Value> = Vec::new();
                for (name, decl_type, notnull) in &info {
                    if name == agent_col {
                        cols.push(name.clone());
                        vals.push(rusqlite::types::Value::Text((*ag).clone()));
                        continue;
                    }
                    if !notnull {
                        continue; // nullable → leave NULL
                    }
                    seq += 1;
                    let upper = decl_type.to_uppercase();
                    let v = if let Some(allowed) = check_in_first_literal(&conn, table, name) {
                        rusqlite::types::Value::Text(allowed)
                    } else if upper.contains("INT") {
                        rusqlite::types::Value::Integer(seq)
                    } else if upper.contains("REAL")
                        || upper.contains("FLOA")
                        || upper.contains("DOUB")
                    {
                        rusqlite::types::Value::Real(seq as f64)
                    } else if upper.contains("BLOB") {
                        rusqlite::types::Value::Blob(format!("seed-{seq}").into_bytes())
                    } else {
                        rusqlite::types::Value::Text(format!("seed-{seq}"))
                    };
                    cols.push(name.clone());
                    vals.push(v);
                }

                let placeholders = (1..=cols.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "INSERT INTO {table} ({}) VALUES ({placeholders})",
                    cols.join(", ")
                );
                conn.execute(&sql, rusqlite::params_from_iter(vals.iter()))
                    .unwrap_or_else(|e| {
                        panic!("seed insert failed for table '{table}': {e}\n  sql: {sql}")
                    });
            }
        }

        // Pre-cascade guard: prove the seed actually landed a target row
        // in every purge-expected table — this is exactly what the old
        // test lacked, which made the post-cascade `== 0` trivially true.
        for table in &to_purge {
            let col = id_col(table);
            let seeded: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE {col} = ?1"),
                    rusqlite::params![&target_str],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                seeded >= 1,
                "seed produced no target row in '{table}'; its purge assertion \
                 would be vacuous",
            );
        }

        // Run the cascade in a transaction (mirrors substrate.rs:1446-1447).
        let mut tx_conn = pool.get().unwrap();
        let tx = tx_conn.transaction().unwrap();
        crate::session::execute_session_agent_deletes(&tx, &target_str).unwrap();
        execute_structured_agent_deletes(&tx, &target_str).unwrap();
        tx.commit().unwrap();

        // Post-cascade: every purge-expected table loses the target's
        // rows and keeps the control's.
        for table in &to_purge {
            let col = id_col(table);
            let target_count: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE {col} = ?1"),
                    rusqlite::params![&target_str],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                target_count, 0,
                "cascade missed target rows in agent-keyed table '{table}' (col={col}) — \
                 add a `DELETE FROM {table} WHERE {col} = ?1` line in \
                 execute_structured_agent_deletes (or execute_session_agent_deletes \
                 if session-scoped); if the table is intentionally not agent-scoped, \
                 add it to `not_cascaded` with a reason",
            );
            let control_count: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE {col} = ?1"),
                    rusqlite::params![&control_str],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                control_count, 1,
                "cascade over-deleted: control agent's row vanished from '{table}'",
            );
        }
    }

    /// #6553: purging an agent's identity must NOT delete its `audit_entries`
    /// rows. That table is the append-only WORM Merkle trail `security verify`
    /// walks — each row's `prev_hash` links to the prior row's `hash`, so
    /// deleting an agent's rows opens a gap that breaks the chain downstream,
    /// indistinguishable from tampering. The row survives with its now-orphaned
    /// `agent_id`; the rest of the agent-scoped cascade (proved by the
    /// completeness test above) is unaffected.
    #[test]
    fn agent_purge_preserves_audit_entries_worm_6553() {
        let pool = Pool::builder()
            .max_size(2)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        run_migrations(&pool.get().unwrap()).unwrap();
        let conn = pool.get().unwrap();

        let target = AgentId::new();
        let control = AgentId::new();
        let target_str = target.to_string();
        let control_str = control.to_string();

        // Seed one WORM audit row for each agent (schema per migration v8).
        for (seq, ag, hash) in [(1_i64, &target_str, "hashA"), (2, &control_str, "hashB")] {
            conn.execute(
                "INSERT INTO audit_entries \
                 (seq, timestamp, agent_id, action, detail, outcome, prev_hash, hash) \
                 VALUES (?1, '2026-07-23T00:00:00Z', ?2, 'AgentKill', \
                         'purge_identity=true', 'ok', 'prev', ?3)",
                rusqlite::params![seq, ag, hash],
            )
            .unwrap();
        }

        // Purge the target agent through the full structured cascade.
        let mut tx_conn = pool.get().unwrap();
        let tx = tx_conn.transaction().unwrap();
        execute_structured_agent_deletes(&tx, &target_str).unwrap();
        tx.commit().unwrap();

        // The purged agent's audit row must survive (WORM), and the control
        // agent's row is of course untouched — no gap in the Merkle trail.
        let target_audit: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM audit_entries WHERE agent_id = ?1",
                rusqlite::params![&target_str],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            target_audit, 1,
            "agent purge deleted audit_entries rows — breaks the WORM Merkle chain (#6553)",
        );
        let total_audit: i64 = conn
            .query_row("SELECT COUNT(*) FROM audit_entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            total_audit, 2,
            "audit trail lost rows on agent purge (#6553)"
        );
    }

    /// Regression for the audit item `json-text-silent-parse-fallback`.
    ///
    /// Pre-fix, `list_kv` decoded a row whose `value` BLOB was not valid
    /// JSON by **fabricating** a `Value::String` out of the raw bytes
    /// (falling all the way to `Value::Null` only on a non-UTF-8 blob).
    /// That laundered corrupted blobs into the agent's LLM context as
    /// plausible-looking strings. After the fix, the corrupted row is
    /// skipped with a loud `error!` log and the healthy row beside it
    /// still surfaces — under no circumstance does a fabricated string
    /// appear in the result set.
    #[test]
    fn list_kv_skips_corrupt_blob_instead_of_fabricating_string() {
        let store = setup();
        let agent = AgentId::new();
        // Healthy row written through the normal API.
        store
            .set(agent, "healthy", serde_json::json!({"ok": true}))
            .unwrap();
        // Corrupt row written directly under the API, simulating a
        // manual SQL edit or upstream serde drift that left the blob
        // un-decodable as JSON but still valid UTF-8 (the worst case
        // for the old code — it would have fabricated `Value::String`).
        {
            let conn = store.pool.get().unwrap();
            conn.execute(
                "INSERT INTO kv_store (agent_id, key, value, version, updated_at)
                 VALUES (?1, ?2, ?3, 1, ?4)",
                rusqlite::params![
                    agent.0.to_string(),
                    "corrupt",
                    b"this is not json".as_slice(),
                    Utc::now().to_rfc3339(),
                ],
            )
            .unwrap();
        }

        let pairs = store.list_kv(agent).unwrap();
        // Healthy row survives; corrupt row is dropped, never fabricated.
        assert_eq!(pairs.len(), 1, "corrupt row must be skipped, not coerced");
        assert_eq!(pairs[0].0, "healthy");
        assert!(
            !pairs.iter().any(|(k, v)| k == "corrupt"
                || matches!(v, serde_json::Value::String(s) if s == "this is not json")),
            "list_kv must never fabricate a Value::String from undecodable bytes"
        );
    }
}
