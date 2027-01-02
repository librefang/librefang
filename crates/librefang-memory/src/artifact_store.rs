//! Versioned, content-addressed session artifacts.
//!
//! Every row names one version of a caller-supplied path for a session.
//! Bytes live once under `<blob_root>/blobs/<first2>/<sha256>` and are shared across sessions.
//! A new version is recorded only when the content hash differs from the latest version of that `(session, path)`.

use chrono::{DateTime, Duration, Utc};
use librefang_types::error::{LibreFangError, LibreFangResult};
use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::{OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

/// One recorded version of a session artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    /// Row id (UUID).
    pub id: String,
    /// Session the artifact belongs to.
    pub session_id: String,
    /// Message that produced this version, when there was one.
    pub message_id: Option<String>,
    /// Caller-normalised path, stored as given.
    pub path: String,
    /// SHA-256 of the blob, lowercase hex.
    pub content_hash: String,
    /// Blob size in bytes.
    pub size_bytes: i64,
    /// MIME type as reported by the caller.
    pub mime_type: Option<String>,
    /// Monotonic version per `(session, path)`, starting at 1.
    pub version: i64,
    /// Row creation time (`YYYY-MM-DD HH:MM:SS`, UTC).
    pub created_at: String,
}

/// Outcome of one [`ArtifactStore::prune`] run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneReport {
    /// Artifact rows removed.
    pub rows_deleted: usize,
    /// Unreferenced blob files removed.
    pub blobs_deleted: usize,
}

/// Outcome of one [`ArtifactStore::record_workspace_sweep`] run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Files whose current bytes were recorded.
    pub recorded: usize,
    /// True when the sweep left something out because it reached one of its [`SweepLimits`].
    pub truncated: bool,
}

/// Cap on files recorded by one workspace sweep.
pub const SWEEP_MAX_FILES: usize = 500;

/// Cap on a single file recorded by a workspace sweep.
///
/// shortcut: one flat size cap, no streaming hashing — the sweep reads the
/// whole file into memory. Raise or stream it if multi-GiB build outputs need
/// to be captured.
pub const SWEEP_MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

/// Cap on the bytes one workspace sweep reads, hashes and stores in total.
///
/// The turn waits for its sweep, so this is what keeps a command that unpacked or built something large from holding the answer back.
pub const SWEEP_MAX_TOTAL_BYTES: u64 = 200 * 1024 * 1024;

/// Cap on directories one workspace sweep opens.
pub const SWEEP_MAX_DIRS: usize = 10_000;

/// Budgets of one [`ArtifactStore::record_workspace_sweep`] run.
#[derive(Debug, Clone, Copy)]
pub struct SweepLimits {
    /// Files recorded.
    pub max_files: usize,
    /// Size of a single file; larger ones are skipped.
    pub max_file_bytes: u64,
    /// Bytes read across all files.
    pub max_total_bytes: u64,
    /// Directories opened.
    pub max_dirs: usize,
}

impl Default for SweepLimits {
    fn default() -> Self {
        Self {
            max_files: SWEEP_MAX_FILES,
            max_file_bytes: SWEEP_MAX_FILE_BYTES,
            max_total_bytes: SWEEP_MAX_TOTAL_BYTES,
            max_dirs: SWEEP_MAX_DIRS,
        }
    }
}

/// Directories never walked by [`ArtifactStore::record_workspace_sweep`].
///
/// shortcut: name-matched at any depth, not an ignore-file implementation.
const SWEEP_IGNORED_DIRS: &[&str] = &[
    ".git",
    ".identity",
    ".venv",
    "__pycache__",
    "node_modules",
    "target",
];

/// Workspace-relative, `/`-separated path for `path`, or `None` when it is
/// not a regular file inside `root` after canonicalisation.
///
/// This is the only spelling an artifact path is stored under: no leading
/// separator, no `..`, no `.` components, `/` separators on every platform.
/// A path that escapes through a symlink canonicalises outside `root` and is
/// rejected here.
pub fn workspace_relative_path(root: &std::path::Path, path: &std::path::Path) -> Option<String> {
    let canon_root = root.canonicalize().ok()?;
    let canon_path = path.canonicalize().ok()?;
    relative_below(&canon_root, &canon_path)
}

/// Workspace-relative path for a target that may not exist on disk yet.
///
/// `resolved` must be a path already returned by
/// `workspace_sandbox::resolve_sandbox_path_ext`: that resolver canonicalises
/// the deepest existing ancestor and appends the non-existent suffix, so a
/// lexical strip against the canonical root is sound here and a symlinked
/// ancestor outside the root still yields `None`. Used by the editor-buffer
/// capture path, where the buffer has not been saved.
pub fn workspace_relative_path_for_resolved(
    root: &std::path::Path,
    resolved: &std::path::Path,
) -> Option<String> {
    let canon_root = root.canonicalize().ok()?;
    let relative = relative_below(&canon_root, resolved);
    // A leaf that exists but is a symlink escaping the root was not covered
    // by the resolver's ancestor walk; re-canonicalise when possible so the
    // escape check stays the same as `workspace_relative_path`.
    if resolved.exists() {
        return workspace_relative_path(root, resolved);
    }
    relative
}

/// Shared by [`workspace_relative_path`] and the sweep: both already hold
/// paths rooted at the canonical workspace directory.
fn relative_below(canon_root: &std::path::Path, path: &std::path::Path) -> Option<String> {
    let rel = path.strip_prefix(canon_root).ok()?;
    let mut parts: Vec<&str> = Vec::new();
    for component in rel.components() {
        match component {
            std::path::Component::Normal(part) => parts.push(part.to_str()?),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Persistent artifact store backed by SQLite plus a blob directory.
///
/// Shares the connection pool every other store in `MemorySubstrate` uses.
/// The `artifacts` table is created by `migration::migrate_v67`.
#[derive(Clone)]
pub struct ArtifactStore {
    pool: Pool<SqliteConnectionManager>,
    blob_root: PathBuf,
}

/// Serialises `put` against `prune` across every store instance in this
/// process, so one store cannot delete a blob another just wrote before its
/// row was inserted. It is not cross-process: two daemons sharing a blob root
/// still need external coordination.
static OP_LOCK: Mutex<()> = Mutex::new(());

const RECORD_COLUMNS: &str =
    "id, session_id, message_id, path, content_hash, size_bytes, mime_type, version, created_at";

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<ArtifactRecord> {
    Ok(ArtifactRecord {
        id: row.get(0)?,
        session_id: row.get(1)?,
        message_id: row.get(2)?,
        path: row.get(3)?,
        content_hash: row.get(4)?,
        size_bytes: row.get(5)?,
        mime_type: row.get(6)?,
        version: row.get(7)?,
        created_at: row.get(8)?,
    })
}

fn hex_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Delete the artifact rows of the sessions that `session_ids_sql` selects, inside the transaction that deletes those sessions.
///
/// Must run before the `sessions` rows go, because the selector usually reads them.
/// Returns the content hashes the rows named; once the transaction has committed, pass them to [`ArtifactStore::reclaim_blobs`].
pub(crate) fn delete_session_rows_in_tx(
    tx: &rusqlite::Transaction<'_>,
    session_ids_sql: &str,
    params: impl rusqlite::Params,
) -> LibreFangResult<HashSet<String>> {
    let mut stmt = tx
        .prepare(&format!(
            "DELETE FROM artifacts WHERE session_id IN ({session_ids_sql}) RETURNING content_hash"
        ))
        .map_err(LibreFangError::memory)?;
    let hashes = stmt
        .query_map(params, |row| row.get(0))
        .map_err(LibreFangError::memory)?
        .collect::<Result<_, _>>()
        .map_err(LibreFangError::memory)?;
    Ok(hashes)
}

impl ArtifactStore {
    /// Wrap an existing connection pool and blob root.
    ///
    /// The caller must ensure `migration::run_migrations` has already run.
    pub fn new(pool: Pool<SqliteConnectionManager>, blob_root: PathBuf) -> Self {
        Self { pool, blob_root }
    }

    /// Store `bytes` as the next version of `(session_id, path)`.
    ///
    /// Identical content returns the existing latest row without inserting;
    /// the blob is written before the row so a failed insert leaves only an
    /// orphan blob, which the next prune removes.
    pub fn put(
        &self,
        session_id: &str,
        message_id: Option<&str>,
        path: &str,
        bytes: &[u8],
        mime_type: Option<&str>,
    ) -> LibreFangResult<ArtifactRecord> {
        let _guard = OP_LOCK.lock().expect("artifact op lock poisoned");
        let hash = hex_sha256(bytes);

        if let Some(latest) = self.latest(session_id, path)? {
            if latest.content_hash == hash {
                return Ok(latest);
            }
        }

        self.write_blob(&hash, bytes)?;

        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        // `Immediate` serialises concurrent puts for the same path, so the
        // version number cannot be chosen twice from the same latest row.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;

        if let Some(latest) =
            Self::latest_in(&tx, session_id, path).map_err(LibreFangError::memory)?
        {
            if latest.content_hash == hash {
                tx.commit().map_err(LibreFangError::memory)?;
                return Ok(latest);
            }
        }

        let latest_version: Option<i64> = tx
            .query_row(
                "SELECT MAX(version) FROM artifacts WHERE session_id = ?1 AND path = ?2",
                rusqlite::params![session_id, path],
                |row| row.get(0),
            )
            .map_err(LibreFangError::memory)?;
        let version = latest_version.unwrap_or(0) + 1;
        let id = uuid::Uuid::new_v4().to_string();

        tx.execute(
            "INSERT INTO artifacts
                (id, session_id, message_id, path, content_hash, size_bytes, mime_type, version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                id,
                session_id,
                message_id,
                path,
                hash,
                bytes.len() as i64,
                mime_type,
                version,
            ],
        )
        .map_err(LibreFangError::memory)?;

        let record = tx
            .query_row(
                &format!("SELECT {RECORD_COLUMNS} FROM artifacts WHERE id = ?1"),
                [&id],
                row_to_record,
            )
            .map_err(LibreFangError::memory)?;

        tx.commit().map_err(LibreFangError::memory)?;
        Ok(record)
    }

    /// Latest version of every path in a session, newest first.
    pub fn list(&self, session_id: &str) -> LibreFangResult<Vec<ArtifactRecord>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RECORD_COLUMNS} FROM artifacts a
                 WHERE a.session_id = ?1
                   AND a.version = (
                       SELECT MAX(b.version) FROM artifacts b
                       WHERE b.session_id = a.session_id AND b.path = a.path
                   )
                 ORDER BY a.created_at DESC, a.rowid DESC"
            ))
            .map_err(LibreFangError::memory)?;
        let rows = stmt
            .query_map([session_id], row_to_record)
            .map_err(LibreFangError::memory)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(LibreFangError::memory)
    }

    /// Every stored version of one path, oldest first.
    pub fn versions(&self, session_id: &str, path: &str) -> LibreFangResult<Vec<ArtifactRecord>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RECORD_COLUMNS} FROM artifacts
                 WHERE session_id = ?1 AND path = ?2
                 ORDER BY version ASC"
            ))
            .map_err(LibreFangError::memory)?;
        let rows = stmt
            .query_map(rusqlite::params![session_id, path], row_to_record)
            .map_err(LibreFangError::memory)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(LibreFangError::memory)
    }

    /// Fetch one version and its bytes. `None` means no such row.
    pub fn read(
        &self,
        session_id: &str,
        path: &str,
        version: i64,
    ) -> LibreFangResult<Option<(ArtifactRecord, Vec<u8>)>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let record = conn
            .query_row(
                &format!(
                    "SELECT {RECORD_COLUMNS} FROM artifacts
                     WHERE session_id = ?1 AND path = ?2 AND version = ?3"
                ),
                rusqlite::params![session_id, path, version],
                row_to_record,
            )
            .optional()
            .map_err(LibreFangError::memory)?;
        drop(conn);

        let Some(record) = record else {
            return Ok(None);
        };
        let bytes = fs::read(self.blob_path(&record.content_hash)).map_err(|e| {
            LibreFangError::memory_msg(format!(
                "artifact blob {} unreadable: {e}",
                record.content_hash
            ))
        })?;
        Ok(Some((record, bytes)))
    }

    /// Delete rows older than `retention_days`, then blobs no row references.
    ///
    /// `retention_days == 0` keeps everything and touches no files.
    pub fn prune(&self, retention_days: u32, now: DateTime<Utc>) -> LibreFangResult<PruneReport> {
        if retention_days == 0 {
            return Ok(PruneReport::default());
        }

        let _guard = OP_LOCK.lock().expect("artifact op lock poisoned");
        let cutoff = (now - Duration::days(i64::from(retention_days)))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();

        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let rows_deleted = conn
            .execute("DELETE FROM artifacts WHERE created_at < ?1", [&cutoff])
            .map_err(LibreFangError::memory)?;
        drop(conn);

        let blobs_deleted = self.sweep_unreferenced_blobs_locked()?;
        Ok(PruneReport {
            rows_deleted,
            blobs_deleted,
        })
    }

    /// Delete every blob no row references, whatever the retention.
    ///
    /// Catches what [`Self::reclaim_blobs`] could not remove after a session was deleted, which [`Self::prune`] never sees when `retention_days` is 0.
    pub fn sweep_unreferenced_blobs(&self) -> LibreFangResult<usize> {
        let _guard = OP_LOCK.lock().expect("artifact op lock poisoned");
        self.sweep_unreferenced_blobs_locked()
    }

    /// Delete the blobs in `hashes` that no row references any more.
    ///
    /// Called with what [`delete_session_rows_in_tx`] returned, after that transaction committed.
    /// The rows are already gone, so a failure is logged rather than returned: the daily retention sweep removes what is left.
    pub fn reclaim_blobs(&self, hashes: &HashSet<String>) {
        if hashes.is_empty() {
            return;
        }
        let _guard = OP_LOCK.lock().expect("artifact op lock poisoned");
        for hash in hashes {
            if let Err(e) = self.reclaim_blob_locked(hash) {
                tracing::warn!(hash, error = %e, "failed to remove the blob of a deleted session artifact");
            }
        }
    }

    fn reclaim_blob_locked(&self, hash: &str) -> LibreFangResult<()> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let referenced: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM artifacts WHERE content_hash = ?1)",
                [hash],
                |row| row.get(0),
            )
            .map_err(LibreFangError::memory)?;
        if referenced {
            return Ok(());
        }
        match fs::remove_file(self.blob_path(hash)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(LibreFangError::memory(e)),
            _ => Ok(()),
        }
    }

    /// The caller must hold `OP_LOCK`.
    fn sweep_unreferenced_blobs_locked(&self) -> LibreFangResult<usize> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare("SELECT DISTINCT content_hash FROM artifacts")
            .map_err(LibreFangError::memory)?;
        let referenced: HashSet<String> = stmt
            .query_map([], |row| row.get(0))
            .map_err(LibreFangError::memory)?
            .collect::<Result<_, _>>()
            .map_err(LibreFangError::memory)?;
        drop(stmt);
        drop(conn);

        self.delete_unreferenced_blobs(&referenced)
    }

    /// Record every regular file under `workspace_root` whose mtime is at or
    /// after `since`, skipping [`SWEEP_IGNORED_DIRS`] and files larger than
    /// `limits.max_file_bytes`, within the other budgets of `limits`.
    ///
    /// Symlinks are never followed: a directory symlink is not traversed and
    /// a file symlink is not recorded, so a link planted inside the workspace
    /// cannot pull an outside file into the store. Unreadable entries are
    /// logged and skipped; one bad file does not abort the sweep.
    pub fn record_workspace_sweep(
        &self,
        session_id: &str,
        workspace_root: &std::path::Path,
        since: SystemTime,
        limits: SweepLimits,
    ) -> LibreFangResult<SweepReport> {
        let SweepLimits {
            max_files,
            max_file_bytes,
            max_total_bytes,
            max_dirs,
        } = limits;
        if max_files == 0 {
            return Ok(SweepReport::default());
        }
        let canon_root = match workspace_root.canonicalize() {
            Ok(root) => root,
            Err(e) => {
                tracing::debug!(
                    root = %workspace_root.display(),
                    error = %e,
                    "artifact sweep skipped: workspace root unavailable"
                );
                return Ok(SweepReport::default());
            }
        };

        let mut stack = vec![canon_root.clone()];
        // At most `max_files + 1` paths: enough to record the cap and know
        // whether one more candidate was left out.
        let mut candidates: Vec<(std::path::PathBuf, u64)> = Vec::new();
        let mut dirs_opened = 0usize;
        let mut truncated = false;
        'walk: while let Some(dir) = stack.pop() {
            if dirs_opened >= max_dirs {
                truncated = true;
                break;
            }
            dirs_opened += 1;
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) => {
                    tracing::debug!(dir = %dir.display(), error = %e, "artifact sweep: unreadable directory");
                    continue;
                }
            };
            for entry in entries.flatten() {
                let file_type = match entry.file_type() {
                    Ok(file_type) => file_type,
                    Err(_) => continue,
                };
                if file_type.is_dir() {
                    let name = entry.file_name();
                    if !SWEEP_IGNORED_DIRS
                        .iter()
                        .any(|ignored| name.to_string_lossy() == *ignored)
                    {
                        stack.push(entry.path());
                    }
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }

                let path = entry.path();
                let metadata = match entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(_) => continue,
                };
                match metadata.modified() {
                    Ok(modified) if modified >= since => {}
                    _ => continue,
                }
                if metadata.len() > max_file_bytes {
                    tracing::info!(
                        path = %path.display(),
                        size_bytes = metadata.len(),
                        max_file_bytes,
                        "artifact sweep: skipping oversized file"
                    );
                    continue;
                }

                candidates.push((path, metadata.len()));
                if candidates.len() > max_files {
                    truncated = true;
                    break 'walk;
                }
            }
        }

        candidates.sort();
        let mut report = SweepReport::default();
        let mut remaining_bytes = max_total_bytes;
        for (path, size) in candidates.iter().take(max_files) {
            // A smaller file further on may still fit, so skip rather than stop.
            if *size > remaining_bytes {
                truncated = true;
                continue;
            }
            let Some(relative) = relative_below(&canon_root, path) else {
                continue;
            };
            // The file can grow between the metadata check and the read, so the read itself is bounded, one byte past the limit to notice it.
            let limit = max_file_bytes.min(remaining_bytes);
            let mut bytes = Vec::new();
            let read = fs::File::open(path)
                .and_then(|file| file.take(limit.saturating_add(1)).read_to_end(&mut bytes));
            match read {
                Ok(_) => {}
                Err(e) => {
                    tracing::debug!(path = %path.display(), error = %e, "artifact sweep: unreadable file");
                    continue;
                }
            }
            remaining_bytes = remaining_bytes.saturating_sub(bytes.len() as u64);
            if bytes.len() as u64 > limit {
                truncated = true;
                tracing::info!(
                    path = %path.display(),
                    limit,
                    "artifact sweep: skipping a file that grew past the limit"
                );
                continue;
            }
            match self.put(session_id, None, &relative, &bytes, None) {
                Ok(_) => report.recorded += 1,
                Err(e) => {
                    tracing::warn!(path = %relative, error = %e, "artifact sweep: failed to record file")
                }
            }
        }

        if truncated {
            report.truncated = true;
            tracing::warn!(
                session_id,
                max_files,
                max_total_bytes,
                max_dirs,
                "artifact sweep reached a per-turn limit; some files were not recorded"
            );
        }
        Ok(report)
    }

    fn latest(&self, session_id: &str, path: &str) -> LibreFangResult<Option<ArtifactRecord>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        Self::latest_in(&conn, session_id, path).map_err(LibreFangError::memory)
    }

    fn latest_in(
        conn: &rusqlite::Connection,
        session_id: &str,
        path: &str,
    ) -> rusqlite::Result<Option<ArtifactRecord>> {
        conn.query_row(
            &format!(
                "SELECT {RECORD_COLUMNS} FROM artifacts
                 WHERE session_id = ?1 AND path = ?2
                 ORDER BY version DESC
                 LIMIT 1"
            ),
            rusqlite::params![session_id, path],
            row_to_record,
        )
        .optional()
    }

    fn blob_path(&self, hash: &str) -> PathBuf {
        self.blob_root.join("blobs").join(&hash[..2]).join(hash)
    }

    fn write_blob(&self, hash: &str, bytes: &[u8]) -> LibreFangResult<()> {
        let path = self.blob_path(hash);
        if path.exists() {
            return Ok(());
        }

        let dir = path
            .parent()
            .expect("content-addressed blob path always has a parent");
        fs::create_dir_all(dir).map_err(|e| {
            LibreFangError::memory_msg(format!("artifact blob dir {}: {e}", dir.display()))
        })?;

        let tmp = dir.join(format!(
            ".tmp-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        if let Err(e) = fs::write(&tmp, bytes) {
            let _ = fs::remove_file(&tmp);
            return Err(LibreFangError::memory_msg(format!(
                "artifact blob write {}: {e}",
                tmp.display()
            )));
        }
        if let Err(e) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            // A concurrent writer may have completed the same hash first.
            if path.exists() {
                return Ok(());
            }
            return Err(LibreFangError::memory_msg(format!(
                "artifact blob rename {}: {e}",
                path.display()
            )));
        }
        Ok(())
    }

    fn delete_unreferenced_blobs(&self, referenced: &HashSet<String>) -> LibreFangResult<usize> {
        // `put` and `prune` take the process-wide `OP_LOCK`, so a fresh blob
        // cannot be swept between its write and its row insert. A second
        // daemon sharing the same blob directory is not covered.
        let root = self.blob_root.join("blobs");
        if !root.exists() {
            return Ok(0);
        }

        let mut deleted = 0;
        for prefix in fs::read_dir(&root).map_err(|e| {
            LibreFangError::memory_msg(format!("artifact blob dir {}: {e}", root.display()))
        })? {
            let prefix = prefix.map_err(LibreFangError::memory)?;
            if !prefix.path().is_dir() {
                continue;
            }
            for entry in fs::read_dir(prefix.path()).map_err(LibreFangError::memory)? {
                let entry = entry.map_err(LibreFangError::memory)?;
                let name = entry.file_name().to_string_lossy().into_owned();
                // Only content-addressed names are eligible: a temp file from
                // an in-flight put must not be swept.
                if name.len() == 64
                    && name.bytes().all(|b| b.is_ascii_hexdigit())
                    && !referenced.contains(&name)
                {
                    fs::remove_file(entry.path()).map_err(LibreFangError::memory)?;
                    deleted += 1;
                }
            }
        }
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::file_backed_pool;
    use chrono::TimeZone;
    use std::path::PathBuf;

    struct Harness {
        _tmp: tempfile::TempDir,
        store: ArtifactStore,
        db: PathBuf,
    }

    fn harness() -> Harness {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("memory.db");
        let store = ArtifactStore::new(file_backed_pool(&db), tmp.path().join("artifacts"));
        Harness {
            _tmp: tmp,
            store,
            db,
        }
    }

    fn blob_count(store: &ArtifactStore) -> usize {
        let root = store.blob_root.join("blobs");
        if !root.exists() {
            return 0;
        }
        fs::read_dir(root)
            .unwrap()
            .flat_map(|dir| fs::read_dir(dir.unwrap().path()).unwrap())
            .filter(|entry| entry.as_ref().unwrap().path().is_file())
            .count()
    }

    fn backdate(h: &Harness, id: &str) {
        let conn = rusqlite::Connection::open(&h.db).unwrap();
        conn.execute(
            "UPDATE artifacts SET created_at = '2020-01-01 00:00:00' WHERE id = ?1",
            [id],
        )
        .unwrap();
    }

    #[test]
    fn first_put_writes_row_and_blob() {
        let h = harness();
        let rec = h
            .store
            .put(
                "s1",
                Some("m1"),
                "notes/a.md",
                b"hello",
                Some("text/markdown"),
            )
            .unwrap();

        assert_eq!(rec.version, 1);
        assert_eq!(rec.session_id, "s1");
        assert_eq!(rec.message_id.as_deref(), Some("m1"));
        assert_eq!(rec.size_bytes, 5);
        assert_eq!(
            fs::read(h.store.blob_path(&rec.content_hash)).unwrap(),
            b"hello"
        );
    }

    #[test]
    fn identical_bytes_insert_one_row() {
        let h = harness();
        let first = h.store.put("s1", None, "a.txt", b"same", None).unwrap();
        let second = h.store.put("s1", None, "a.txt", b"same", None).unwrap();

        assert_eq!(first.id, second.id);
        assert_eq!(h.store.versions("s1", "a.txt").unwrap().len(), 1);
        assert_eq!(blob_count(&h.store), 1);
    }

    #[test]
    fn changed_bytes_create_version_two_and_keep_both_blobs() {
        let h = harness();
        let v1 = h.store.put("s1", None, "a.txt", b"one", None).unwrap();
        let v2 = h.store.put("s1", None, "a.txt", b"two", None).unwrap();

        assert_eq!(v2.version, 2);
        assert_ne!(v1.content_hash, v2.content_hash);
        assert!(h.store.blob_path(&v1.content_hash).exists());
        assert!(h.store.blob_path(&v2.content_hash).exists());
        assert_eq!(blob_count(&h.store), 2);
    }

    #[test]
    fn sessions_sharing_bytes_share_one_blob() {
        let h = harness();
        let a = h.store.put("s1", None, "a.txt", b"shared", None).unwrap();
        let b = h.store.put("s2", None, "b.txt", b"shared", None).unwrap();

        assert_eq!(a.content_hash, b.content_hash);
        assert_ne!(a.id, b.id);
        assert_eq!(blob_count(&h.store), 1);
    }

    #[test]
    fn prune_with_unlimited_retention_keeps_everything() {
        let h = harness();
        let rec = h.store.put("s1", None, "a.txt", b"keep", None).unwrap();

        let report = h.store.prune(0, Utc::now()).unwrap();

        assert_eq!(report, PruneReport::default());
        assert_eq!(h.store.versions("s1", "a.txt").unwrap().len(), 1);
        assert!(h.store.blob_path(&rec.content_hash).exists());
    }

    #[test]
    fn prune_removes_old_rows_and_unreferenced_blobs() {
        let h = harness();
        let old = h.store.put("s1", None, "a.txt", b"old", None).unwrap();
        let new = h.store.put("s1", None, "a.txt", b"new", None).unwrap();
        let other = h.store.put("s2", None, "b.txt", b"other", None).unwrap();
        backdate(&h, &old.id);
        backdate(&h, &other.id);

        let now = Utc.with_ymd_and_hms(2026, 11, 10, 12, 0, 0).unwrap();
        let report = h.store.prune(1, now).unwrap();

        assert_eq!(report.rows_deleted, 2);
        assert_eq!(report.blobs_deleted, 2);
        assert!(!h.store.blob_path(&old.content_hash).exists());
        assert!(!h.store.blob_path(&other.content_hash).exists());
        assert!(h.store.blob_path(&new.content_hash).exists());
        assert_eq!(h.store.versions("s1", "a.txt").unwrap().len(), 1);
    }

    #[test]
    fn read_returns_bytes_for_exact_version() {
        let h = harness();
        h.store.put("s1", None, "a.txt", b"first", None).unwrap();
        h.store.put("s1", None, "a.txt", b"second", None).unwrap();

        let (rec, bytes) = h.store.read("s1", "a.txt", 1).unwrap().unwrap();
        assert_eq!(rec.version, 1);
        assert_eq!(bytes, b"first");
        assert!(h.store.read("s1", "a.txt", 9).unwrap().is_none());
        assert!(h.store.read("s2", "a.txt", 1).unwrap().is_none());
    }

    #[test]
    fn list_returns_latest_per_path_newest_first() {
        let h = harness();
        h.store.put("s1", None, "b.txt", b"b1", None).unwrap();
        h.store.put("s1", None, "a.txt", b"a1", None).unwrap();
        h.store.put("s1", None, "b.txt", b"b2", None).unwrap();

        let rows = h.store.list("s1").unwrap();

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].path, "b.txt");
        assert_eq!(rows[0].version, 2);
        assert_eq!(rows[1].path, "a.txt");
        assert_eq!(rows[1].version, 1);
    }

    // ── Workspace sweep + path normalisation (T3.3) ─────────────────────

    fn backdate_file(path: &std::path::Path, when: SystemTime) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(when).unwrap();
    }

    #[test]
    fn workspace_relative_path_is_slash_separated_and_rejects_escapes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/b.txt"), b"x").unwrap();
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, b"x").unwrap();

        assert_eq!(
            workspace_relative_path(&root, &root.join("a/b.txt")).as_deref(),
            Some("a/b.txt")
        );
        // `..` that stays inside normalises away rather than being stored.
        assert_eq!(
            workspace_relative_path(&root, &root.join("a/../a/b.txt")).as_deref(),
            Some("a/b.txt")
        );
        assert_eq!(workspace_relative_path(&root, &outside), None);
        assert_eq!(
            workspace_relative_path(&root, &root),
            None,
            "the root itself has no workspace-relative spelling"
        );
    }

    #[test]
    fn relative_path_for_resolved_accepts_an_unsaved_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        fs::create_dir_all(&root).unwrap();
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, b"x").unwrap();

        // Match the sandbox resolver: only the workspace root exists for this unsaved buffer.
        let resolved = root.canonicalize().unwrap().join("notes").join("new.md");
        assert_eq!(
            workspace_relative_path_for_resolved(&root, &resolved).as_deref(),
            Some("notes/new.md")
        );
        assert_eq!(
            workspace_relative_path_for_resolved(&root, &outside),
            None,
            "a resolved path outside the root still has no relative spelling"
        );
    }

    #[cfg(unix)]
    #[test]
    fn workspace_relative_path_rejects_symlink_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        fs::create_dir_all(&root).unwrap();
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, b"secret").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link.txt")).unwrap();

        assert_eq!(
            workspace_relative_path(&root, &root.join("link.txt")),
            None,
            "a symlink that resolves outside the workspace must not be recorded"
        );
    }

    #[test]
    fn sweep_records_recent_files_and_skips_old_ignored_and_oversized() {
        let h = harness();
        let ws = h._tmp.path().join("ws");
        fs::create_dir_all(ws.join("sub")).unwrap();
        for ignored in SWEEP_IGNORED_DIRS {
            let dir = ws.join(ignored);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("fresh.txt"), b"fresh").unwrap();
        }
        fs::write(ws.join("new.txt"), b"new").unwrap();
        fs::write(ws.join("sub/nested.txt"), b"nested").unwrap();
        let old = ws.join("old.txt");
        fs::write(&old, b"old").unwrap();
        backdate_file(
            &old,
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000),
        );
        fs::write(ws.join("big.bin"), vec![b'x'; 64]).unwrap();

        let since = SystemTime::now() - std::time::Duration::from_secs(3600);
        let report = h
            .store
            .record_workspace_sweep(
                "s1",
                &ws,
                since,
                SweepLimits {
                    max_file_bytes: 8,
                    ..Default::default()
                },
            )
            .unwrap();

        assert_eq!(report.recorded, 2, "{report:?}");
        assert!(!report.truncated);
        let mut paths: Vec<String> = h
            .store
            .list("s1")
            .unwrap()
            .into_iter()
            .map(|row| row.path)
            .collect();
        paths.sort();
        assert_eq!(paths, ["new.txt", "sub/nested.txt"]);
        let (_, bytes) = h.store.read("s1", "sub/nested.txt", 1).unwrap().unwrap();
        assert_eq!(bytes, b"nested");
    }

    #[cfg(unix)]
    #[test]
    fn sweep_records_a_file_written_by_a_shell_command() {
        let h = harness();
        let ws = h._tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg("echo from-shell > shell-made.txt")
            .current_dir(&ws)
            .status()
            .expect("run sh");
        assert!(status.success());

        let since = SystemTime::now() - std::time::Duration::from_secs(60);
        let report = h
            .store
            .record_workspace_sweep("s1", &ws, since, SweepLimits::default())
            .unwrap();

        assert_eq!(report.recorded, 1, "{report:?}");
        let (_, bytes) = h.store.read("s1", "shell-made.txt", 1).unwrap().unwrap();
        assert_eq!(bytes, b"from-shell\n");
    }

    #[test]
    fn sweep_stops_at_the_file_cap_and_reports_truncation() {
        let h = harness();
        let ws = h._tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        for i in 0..3 {
            fs::write(ws.join(format!("f{i}.txt")), b"x").unwrap();
        }

        let since = SystemTime::now() - std::time::Duration::from_secs(3600);
        let report = h
            .store
            .record_workspace_sweep(
                "s1",
                &ws,
                since,
                SweepLimits {
                    max_files: 2,
                    ..Default::default()
                },
            )
            .unwrap();

        assert_eq!(report.recorded, 2);
        assert!(report.truncated);
        assert_eq!(h.store.list("s1").unwrap().len(), 2);
    }

    #[test]
    fn sweep_at_exactly_the_file_cap_is_not_truncated() {
        let h = harness();
        let ws = h._tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        for i in 0..2 {
            fs::write(ws.join(format!("f{i}.txt")), b"x").unwrap();
        }

        let since = SystemTime::now() - std::time::Duration::from_secs(3600);
        let report = h
            .store
            .record_workspace_sweep(
                "s1",
                &ws,
                since,
                SweepLimits {
                    max_files: 2,
                    ..Default::default()
                },
            )
            .unwrap();

        assert_eq!(report.recorded, 2);
        assert!(
            !report.truncated,
            "exactly max_files candidates means nothing was left out"
        );
    }

    #[test]
    fn sweep_without_an_artifact_store_root_is_a_no_op_on_a_missing_workspace() {
        let h = harness();
        let missing = h._tmp.path().join("does-not-exist");
        let report = h
            .store
            .record_workspace_sweep(
                "s1",
                &missing,
                SystemTime::UNIX_EPOCH,
                SweepLimits::default(),
            )
            .unwrap();
        assert_eq!(report, SweepReport::default());
    }

    #[test]
    fn sweep_stops_at_the_total_byte_budget_and_reports_truncation() {
        let h = harness();
        let ws = h._tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("a.bin"), [b'a'; 60]).unwrap();
        fs::write(ws.join("b.bin"), [b'b'; 60]).unwrap();
        fs::write(ws.join("c.bin"), [b'c'; 40]).unwrap();

        let since = SystemTime::now() - std::time::Duration::from_secs(3600);
        let limits = SweepLimits {
            max_total_bytes: 100,
            ..Default::default()
        };
        let report = h
            .store
            .record_workspace_sweep("s1", &ws, since, limits)
            .unwrap();

        assert!(report.truncated);
        let mut paths: Vec<String> = h
            .store
            .list("s1")
            .unwrap()
            .into_iter()
            .map(|row| row.path)
            .collect();
        paths.sort();
        assert_eq!(paths, ["a.bin", "c.bin"], "b.bin is what did not fit");
    }

    #[test]
    fn sweep_stops_at_the_directory_budget_and_reports_truncation() {
        let h = harness();
        let ws = h._tmp.path().join("ws");
        for i in 0..3 {
            let dir = ws.join(format!("d{i}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("f.txt"), b"x").unwrap();
        }
        let since = SystemTime::now() - std::time::Duration::from_secs(3600);
        // The root counts too.
        for (max_dirs, recorded, truncated) in [(3, 2, true), (4, 3, false)] {
            let limits = SweepLimits {
                max_dirs,
                ..Default::default()
            };
            let report = h
                .store
                .record_workspace_sweep(&format!("s{max_dirs}"), &ws, since, limits)
                .unwrap();
            assert_eq!(report.recorded, recorded, "{max_dirs}");
            assert_eq!(report.truncated, truncated, "{max_dirs}");
        }
    }

    #[test]
    fn reclaim_keeps_a_blob_another_session_still_references() {
        let h = harness();
        let shared = h.store.put("s1", None, "a.txt", b"shared", None).unwrap();
        h.store.put("s2", None, "b.txt", b"shared", None).unwrap();
        let own = h.store.put("s1", None, "c.txt", b"own", None).unwrap();

        let mut conn = rusqlite::Connection::open(&h.db).unwrap();
        let tx = conn.transaction().unwrap();
        let hashes = delete_session_rows_in_tx(&tx, "SELECT ?1", ["s1"]).unwrap();
        tx.commit().unwrap();
        assert_eq!(hashes.len(), 2);
        h.store.reclaim_blobs(&hashes);

        assert!(h.store.list("s1").unwrap().is_empty());
        assert!(!h.store.blob_path(&own.content_hash).exists());
        assert!(h.store.blob_path(&shared.content_hash).exists());
        assert!(h.store.read("s2", "b.txt", 1).unwrap().is_some());
    }
}
