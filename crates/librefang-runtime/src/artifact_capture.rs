//! Session artifact capture (plan task T3.3).
//!
//! Two layers, per operator decision D4:
//!
//! 1. **Immediate capture.** A successful `file_write` / `apply_patch` /
//!    `web_fetch_to_file` hands the resulting bytes to the kernel's
//!    [`ArtifactRecorder`] for the current session. The tool already holds
//!    (or just wrote) the bytes, so this costs one hash + blob write.
//! 2. **End-of-turn sweep.** If any shell/command tool was *dispatched*
//!    during the turn, the agent loop asks the kernel to walk the workspace
//!    for files modified since the first such dispatch. That catches
//!    `echo > f`, `curl -o`, and anything a script wrote. Turns that ran no
//!    command skip the walk entirely, which keeps the common path cheap.
//!
//! Container / mount interception is out of scope here: a file written inside
//! a container filesystem never becomes visible to this layer. Follow-up.

use crate::kernel_handle::prelude::*;
use librefang_types::agent::SessionId;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime};

/// mtime slack subtracted from the dispatch time before comparing.
///
/// Filesystem timestamp granularity can put a genuinely new file just short
/// of the boundary; two seconds covers that.
const SWEEP_SLACK: Duration = Duration::from_secs(2);

/// Largest file the immediate path records.
///
/// shortcut: one flat cap; the immediate path holds the file in memory
/// already, so this only stops a pathologically large `file_write` from
/// turning into a second large allocation in the store.
const MAX_IMMEDIATE_CAPTURE_BYTES: u64 = 50 * 1024 * 1024;

/// When each session first dispatched a shell/command tool that no sweep has covered yet.
///
/// Keyed by session rather than carried as a task-local because wrapping the
/// whole agent-loop future in another `.scope()` pushed a downstream test's
/// async-block layout past rustc's recursion limit.
///
/// The time matters because turns on one session can overlap (a fork shares its parent's session id) and because a deferred approval runs its command between turns: whoever sweeps next has to reach back to the command, not to its own start.
fn shell_dispatches() -> &'static Mutex<HashMap<SessionId, SystemTime>> {
    static REG: OnceLock<Mutex<HashMap<SessionId, SystemTime>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(HashMap::new()))
}

fn recover_lock<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("artifact capture registry lock poisoned; recovering state");
            let guard = poisoned.into_inner();
            lock.clear_poison();
            guard
        }
    }
}

/// Note that a command was dispatched, keeping the earliest time no sweep has covered yet.
///
/// Called on *dispatch*, not success: a command that failed may still have
/// written a file before failing, and the sweep is the only thing that sees
/// it. A tool call with no session id (the MCP bridge) is ignored.
///
/// A deferred-approval resume restores the originating session id, so it is noted here as well.
/// No agent-loop end follows that dispatch; the next turn on the session sweeps from it.
///
/// Incognito turns never reach this function: dispatch passes
/// `capture_artifacts = false` for them.
pub fn note_shell_tool(session_id: Option<SessionId>) {
    if let Some(session_id) = session_id {
        recover_lock(shell_dispatches())
            .entry(session_id)
            .or_insert_with(SystemTime::now);
    }
}

/// When the first command to sweep for was dispatched on `session_id`, or `None` when there was none.
///
/// Called once at the end of a turn, which clears the entry.
/// A fork (`is_fork`) leaves it in place: a command of its parent may still be writing, and only the parent's own later sweep sees that.
/// Sweeping the same files twice records nothing new.
pub fn pending_sweep_start(session_id: SessionId, is_fork: bool) -> Option<SystemTime> {
    let mut dispatches = recover_lock(shell_dispatches());
    if is_fork {
        dispatches.get(&session_id).copied()
    } else {
        dispatches.remove(&session_id)
    }
}

/// Tools whose dispatch means "a command may have written into the workspace".
pub fn is_shell_tool(tool_name: &str) -> bool {
    matches!(tool_name, "shell_exec" | "process_start" | "docker_exec")
}

/// End-of-turn sweep, when [`pending_sweep_start`] found a command to sweep for.
///
/// Runs the blocking kernel-side walk on a blocking thread so a large
/// workspace does not park an async worker.
pub async fn sweep_turn_artifacts(
    kernel: &Arc<dyn KernelHandle>,
    session_id: SessionId,
    workspace_root: &Path,
    first_dispatch: Option<SystemTime>,
) {
    let Some(first_dispatch) = first_dispatch else {
        return;
    };
    let since = first_dispatch
        .checked_sub(SWEEP_SLACK)
        .unwrap_or(first_dispatch);
    let kernel = Arc::clone(kernel);
    let root = workspace_root.to_path_buf();
    let joined = tokio::task::spawn_blocking(move || {
        kernel.sweep_workspace_artifacts(session_id, &root, since)
    })
    .await;
    match joined {
        Ok(Ok(recorded)) => {
            tracing::debug!(recorded, "artifact sweep finished");
        }
        Ok(Err(e)) => tracing::warn!(error = %e, "artifact sweep failed"),
        Err(e) => tracing::warn!(error = %e, "artifact sweep task failed"),
    }
}

/// Where an immediate capture records, owned so that it can move to a blocking thread.
struct CaptureTarget {
    kernel: Arc<dyn KernelHandle>,
    session_id: SessionId,
    root: PathBuf,
    additional_roots: Vec<PathBuf>,
}

impl CaptureTarget {
    fn new(
        kernel: Option<&Arc<dyn KernelHandle>>,
        session_id: Option<SessionId>,
        workspace_root: Option<&Path>,
        additional_roots: &[&Path],
    ) -> Option<Self> {
        Some(Self {
            kernel: Arc::clone(kernel?),
            session_id: session_id?,
            root: workspace_root?.to_path_buf(),
            additional_roots: additional_roots.iter().map(|p| p.to_path_buf()).collect(),
        })
    }

    /// Hashing, the blob write, and the wait for the store's process-wide lock all block, so they stay off the async workers.
    /// Awaited by the caller, which keeps the versions of one path in the order the tools wrote them.
    async fn run(self, capture: impl FnOnce(&Self) + Send + 'static) {
        if let Err(e) = tokio::task::spawn_blocking(move || capture(&self)).await {
            tracing::warn!(error = %e, "artifact capture task failed");
        }
    }

    fn resolve(&self, raw_path: &str) -> Option<PathBuf> {
        let additional_roots: Vec<&Path> =
            self.additional_roots.iter().map(PathBuf::as_path).collect();
        crate::workspace_sandbox::resolve_sandbox_path_ext(raw_path, &self.root, &additional_roots)
            .ok()
    }

    /// Record a file by reading it back from disk.
    ///
    /// A file that was deleted, is not a regular file, or exceeds the immediate cap is skipped silently.
    fn record_from_disk(&self, raw_path: &str) {
        let Some(resolved) = self.resolve(raw_path) else {
            return;
        };
        let Ok(metadata) = std::fs::metadata(&resolved) else {
            return;
        };
        if !metadata.is_file() || metadata.len() > MAX_IMMEDIATE_CAPTURE_BYTES {
            return;
        }
        if let Ok(bytes) = std::fs::read(&resolved) {
            self.record(&resolved, &bytes);
        }
    }

    fn record(&self, resolved: &Path, bytes: &[u8]) {
        if bytes.len() as u64 > MAX_IMMEDIATE_CAPTURE_BYTES {
            return;
        }
        let Some(relative) = librefang_memory::artifact_store::workspace_relative_path_for_resolved(
            &self.root, resolved,
        ) else {
            // shortcut: only paths under the primary workspace root have a stable
            // workspace-relative spelling. A write into a named workspace is
            // skipped until artifact paths grow a mount-qualified form.
            return;
        };
        if let Err(e) = self
            .kernel
            .record_artifact(self.session_id, &relative, bytes, None)
        {
            tracing::warn!(path = %relative, error = %e, "failed to record session artifact");
        }
    }
}

/// Record bytes a file tool just wrote.
///
/// `raw_path` is the model-supplied path; it is resolved through the same
/// workspace sandbox the tool used, and anything that escapes (or resolves
/// into a named workspace outside the primary root, which has no
/// workspace-relative spelling) is skipped rather than recorded under a
/// misleading path.
pub async fn capture_written_bytes(
    kernel: Option<&Arc<dyn KernelHandle>>,
    session_id: Option<SessionId>,
    workspace_root: Option<&Path>,
    raw_path: Option<&str>,
    additional_roots: &[&Path],
    bytes: &[u8],
) {
    let (Some(target), Some(raw_path)) = (
        CaptureTarget::new(kernel, session_id, workspace_root, additional_roots),
        raw_path,
    ) else {
        return;
    };
    // Checked before the copy that moving the bytes to another thread needs.
    if bytes.len() as u64 > MAX_IMMEDIATE_CAPTURE_BYTES {
        return;
    }
    let raw_path = raw_path.to_string();
    let bytes = bytes.to_vec();
    target
        .run(move |target| {
            if let Some(resolved) = target.resolve(&raw_path) {
                target.record(&resolved, &bytes);
            }
        })
        .await;
}

/// Record a file tool's target by reading it back from disk.
///
/// Used where the tool only returns a summary (`web_fetch_to_file`).
pub async fn capture_file_from_disk(
    kernel: Option<&Arc<dyn KernelHandle>>,
    session_id: Option<SessionId>,
    workspace_root: Option<&Path>,
    raw_path: Option<&str>,
    additional_roots: &[&Path],
) {
    let (Some(target), Some(raw_path)) = (
        CaptureTarget::new(kernel, session_id, workspace_root, additional_roots),
        raw_path,
    ) else {
        return;
    };
    let raw_path = raw_path.to_string();
    target
        .run(move |target| target.record_from_disk(&raw_path))
        .await;
}

/// Record the files an `apply_patch` run touched, after it succeeded.
///
/// Takes the ops the dispatcher already parsed and alias-expanded, so the
/// recorded targets are exactly the paths the call wrote to.
/// `DeleteFile` has no bytes left to record. `UpdateFile` with a `move_to`
/// is recorded at its destination; the old path no longer exists and its
/// previous content is already in the store if it had been captured before.
pub async fn capture_patch_ops(
    kernel: Option<&Arc<dyn KernelHandle>>,
    session_id: Option<SessionId>,
    workspace_root: Option<&Path>,
    ops: &[crate::apply_patch::PatchOp],
    additional_roots: &[&Path],
) {
    use crate::apply_patch::PatchOp;
    let Some(target) = CaptureTarget::new(kernel, session_id, workspace_root, additional_roots)
    else {
        return;
    };
    let written: Vec<String> = ops
        .iter()
        .filter_map(|op| match op {
            PatchOp::AddFile { path, .. } => Some(path.to_string()),
            PatchOp::UpdateFile { path, move_to, .. } => {
                Some(move_to.as_ref().unwrap_or(path).to_string())
            }
            PatchOp::DeleteFile { .. } => None,
        })
        .collect();
    target
        .run(move |target| {
            for path in &written {
                target.record_from_disk(path);
            }
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_tools_are_recognised() {
        for name in ["shell_exec", "process_start", "docker_exec"] {
            assert!(is_shell_tool(name), "{name} must trigger a sweep");
        }
        for name in ["file_write", "file_read", "apply_patch", "web_fetch"] {
            assert!(!is_shell_tool(name), "{name} must not trigger a sweep");
        }
    }

    #[test]
    fn the_first_dispatch_is_kept_per_session_and_taken_once() {
        let first = SessionId::new();
        let second = SessionId::new();

        assert_eq!(pending_sweep_start(first, false), None);
        let before = SystemTime::now();
        note_shell_tool(Some(first));
        let after = SystemTime::now();
        std::thread::sleep(Duration::from_millis(5));
        note_shell_tool(Some(first));

        assert_eq!(pending_sweep_start(second, false), None);
        let start = pending_sweep_start(first, false).expect("a command was dispatched");
        assert!(
            before <= start && start <= after,
            "a later command must not move the start past the first one"
        );
        assert_eq!(
            pending_sweep_start(first, false),
            None,
            "the next turn must not sweep again"
        );
    }

    /// A fork that ends first must reach back to its parent's command and still leave the parent its own sweep.
    #[test]
    fn a_fork_does_not_take_the_sweep_from_its_parent() {
        let session = SessionId::new();
        note_shell_tool(Some(session));

        let fork = pending_sweep_start(session, true);
        assert!(fork.is_some());
        assert_eq!(pending_sweep_start(session, false), fork);
    }

    #[test]
    fn note_shell_tool_without_a_session_is_a_no_op() {
        // Must not panic when a tool runs outside a session-bound turn (MCP
        // bridge, deferred approval resume).
        note_shell_tool(None);
    }
}
