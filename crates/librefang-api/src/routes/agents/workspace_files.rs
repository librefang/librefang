use super::*;
use std::io::Read;
// `std::path::Path` is spelled out at each use: `super::*` already brings in
// `axum::extract::Path`, and the two collide in the handler signatures below.
use std::path::PathBuf;

// The workspace is whatever the agent's tools write into: build output, virtual
// environments, generated artifacts. A preview surface only needs a bounded,
// read-only view of it, so the walk and the read are both capped and neither
// follows anything out of the workspace.
const MAX_LIST_ENTRIES: usize = 400;
const MAX_WALK_DIRS: usize = 4_000;
const MAX_LIST_DEPTH: usize = 4;
const MAX_READ_BYTES: u64 = 256 * 1024;
const BINARY_SNIFF_BYTES: usize = 8 * 1024;
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".identity",
    ".venv",
    "__pycache__",
    "node_modules",
    "target",
];

/// GET /api/agents/{id}/workspace — List files in an agent's workspace.
#[utoipa::path(
    get,
    path = "/api/agents/{id}/workspace",
    tag = "agents",
    params(("id" = String, Path, description = "Agent ID")),
    responses(
        (status = 200, description = "List files in an agent workspace", body = crate::types::JsonObject)
    )
)]
pub async fn list_workspace_files(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
) -> impl IntoResponse {
    let resolved_lang = super::resolve_lang(lang.as_ref());
    let t = ErrorTranslator::new(resolved_lang);
    let workspace = match resolve_workspace(&state, &id, api_user.as_ref()) {
        Ok(workspace) => workspace,
        Err(ResolveError::InvalidId) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": t.t("api-error-agent-invalid-id")})),
            );
        }
        Err(ResolveError::NotVisible) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": t.t("api-error-agent-not-found")})),
            );
        }
        Err(ResolveError::NoWorkspace) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": t.t("api-error-agent-no-workspace")})),
            );
        }
    };

    // `ErrorTranslator` is `!Send`, so it is dropped before the `.await`
    // (`routes/agents/files.rs:60`, #3579).
    drop(t);
    let listing = match tokio::task::spawn_blocking(move || list_workspace(&workspace)).await {
        Ok(listing) => listing,
        Err(error) => {
            let t = ErrorTranslator::new(resolved_lang);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": scrub_500(&error, &t)})),
            );
        }
    };

    (
        StatusCode::OK,
        Json(serde_json::json!({ "files": listing.files, "truncated": listing.truncated })),
    )
}

/// GET /api/agents/{id}/workspace/{path} — Read one workspace file as text.
#[utoipa::path(
    get,
    path = "/api/agents/{id}/workspace/{path}",
    tag = "agents",
    params(
        ("id" = String, Path, description = "Agent ID"),
        ("path" = String, Path, description = "Path inside the agent workspace"),
    ),
    responses(
        (status = 200, description = "Read a workspace file", body = crate::types::JsonObject)
    )
)]
pub async fn read_workspace_file(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path((id, rel)): Path<(String, String)>,
    lang: Option<axum::Extension<RequestLanguage>>,
) -> impl IntoResponse {
    let resolved_lang = super::resolve_lang(lang.as_ref());
    let t = ErrorTranslator::new(resolved_lang);
    let workspace = match resolve_workspace(&state, &id, api_user.as_ref()) {
        Ok(workspace) => workspace,
        Err(ResolveError::InvalidId) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": t.t("api-error-agent-invalid-id")})),
            );
        }
        Err(ResolveError::NotVisible) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": t.t("api-error-agent-not-found")})),
            );
        }
        Err(ResolveError::NoWorkspace) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": t.t("api-error-agent-no-workspace")})),
            );
        }
    };

    drop(t);
    let read = match tokio::task::spawn_blocking(move || read_workspace(&workspace, &rel)).await {
        Ok(read) => read,
        Err(error) => {
            let t = ErrorTranslator::new(resolved_lang);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": scrub_500(&error, &t)})),
            );
        }
    };
    let t = ErrorTranslator::new(resolved_lang);

    match read {
        Ok(file) => (StatusCode::OK, Json(file)),
        Err(WorkspaceFileError::NotFound) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": t.t("api-error-file-not-found")})),
        ),
    }
}

/// Why the workspace could not be resolved. The HTTP shape and the translated
/// message stay in the handlers: this function borrows nothing that the
/// handler's `ErrorTranslator` (which is `!Send`) would have to outlive an
/// `.await` for.
enum ResolveError {
    InvalidId,
    NotVisible,
    NoWorkspace,
}

/// Resolve the agent and its workspace, with the same 404 shape as the
/// identity-file routes: an agent the caller cannot see and an agent without a
/// workspace are both reported as not found.
fn resolve_workspace(
    state: &Arc<AppState>,
    id: &str,
    api_user: Option<&axum::Extension<crate::middleware::AuthenticatedApiUser>>,
) -> Result<PathBuf, ResolveError> {
    let Ok(agent_id) = id.parse() else {
        return Err(ResolveError::InvalidId);
    };
    let Some(entry) = state.kernel.agent_registry().get(agent_id) else {
        return Err(ResolveError::NotVisible);
    };
    if !super::super::can_access_agent(state, agent_id, api_user) {
        return Err(ResolveError::NotVisible);
    }
    match entry.manifest.workspace {
        Some(ref ws) => Ok(ws.clone()),
        None => Err(ResolveError::NoWorkspace),
    }
}

#[derive(Debug, thiserror::Error)]
enum WorkspaceFileError {
    #[error("not found")]
    NotFound,
}

/// What one walk of the workspace found.
#[derive(Default)]
struct WorkspaceListing {
    files: Vec<serde_json::Value>,
    /// The walk stopped at `MAX_LIST_ENTRIES` or `MAX_WALK_DIRS` with something left to visit, so `files` is an arbitrary subset.
    truncated: bool,
}

/// Files below `workspace`, depth-first, sorted by path, capped by entry count
/// and depth. Symlinks are never followed: the workspace root is the boundary
/// the caller is allowed to read, and a link out of it would cross it.
fn list_workspace(workspace: &std::path::Path) -> WorkspaceListing {
    let root = match workspace.canonicalize() {
        Ok(root) => root,
        Err(_) => return WorkspaceListing::default(),
    };
    let mut found = Vec::new();
    let mut stack = Vec::<(PathBuf, usize)>::new();
    let mut dirs_opened = 0usize;
    let mut truncated = false;
    if let Ok(meta) = root.metadata() {
        if meta.is_dir() {
            stack.push((root.clone(), 0));
        }
    }

    'walk: while let Some((dir, depth)) = stack.pop() {
        // The entry cap bounds the answer, not the work: without a budget here, a
        // workspace with tens of thousands of directories would make one request
        // read every one of them. The budget is far above the entry cap so that
        // it only stops on a tree too wide to show 400 files of anyway.
        if dirs_opened >= MAX_WALK_DIRS {
            truncated = true;
            break 'walk;
        }
        dirs_opened += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if file_type.is_dir() {
                if SKIP_DIRS.contains(&name.as_str()) || depth + 1 >= MAX_LIST_DEPTH {
                    continue;
                }
                stack.push((path, depth + 1));
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            // Checked on the next file rather than after the last push, so a workspace with exactly the cap is not reported as cut short.
            if found.len() >= MAX_LIST_ENTRIES {
                truncated = true;
                break 'walk;
            }
            let Ok(rel) = path.strip_prefix(&root) else {
                continue;
            };
            if let Ok(meta) = path.metadata() {
                found.push(serde_json::json!({
                    "path": rel.to_string_lossy().replace('\\', "/"),
                    "size_bytes": meta.len(),
                    "modified_at_unix": meta
                        .modified()
                        .map(|t| t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs())
                        .unwrap_or(0),
                }));
            }
        }
    }

    sort_by_path(&mut found);
    WorkspaceListing {
        files: found,
        truncated,
    }
}

fn sort_by_path(found: &mut [serde_json::Value]) {
    found.sort_by(|a, b| {
        a["path"]
            .as_str()
            .unwrap_or("")
            .cmp(b["path"].as_str().unwrap_or(""))
    });
}

/// Read `rel` inside `workspace` as text. The answer always says how big the
/// file is and whether the content was cut short, so a large or binary file is
/// a 200 with no `content` rather than an error the caller has to interpret.
fn read_workspace(
    workspace: &std::path::Path,
    rel: &str,
) -> Result<serde_json::Value, WorkspaceFileError> {
    if rel.is_empty() || rel.contains('\0') {
        return Err(WorkspaceFileError::NotFound);
    }
    // Refused before any filesystem call: `join` lets an absolute path replace the root, and canonicalizing a caller-chosen path would probe the host (on Windows, a UNC path would even contact another machine).
    if !std::path::Path::new(rel).components().all(|component| {
        matches!(
            component,
            std::path::Component::Normal(_) | std::path::Component::CurDir
        )
    }) {
        return Err(WorkspaceFileError::NotFound);
    }
    let root = workspace
        .canonicalize()
        .map_err(|_| WorkspaceFileError::NotFound)?;
    // The path is lexically inside the workspace here; a symlink on the way can still lead out, which the canonicalized prefix check below catches.
    let candidate = root.join(rel);
    let target = candidate
        .canonicalize()
        .map_err(|_| WorkspaceFileError::NotFound)?;
    // A path that resolves outside the workspace answers as not found, not
    // as forbidden: a 403 would reveal that the file exists outside.
    if !target.starts_with(&root) {
        return Err(WorkspaceFileError::NotFound);
    }
    let meta = target
        .metadata()
        .map_err(|_| WorkspaceFileError::NotFound)?;
    if !meta.is_file() {
        return Err(WorkspaceFileError::NotFound);
    }

    let file = std::fs::File::open(&target).map_err(|_| WorkspaceFileError::NotFound)?;
    // `take(..)` into `read_to_end` rather than one `read` call: a read can come
    // back short on a regular file, and that would be handed back as if the file
    // were complete.
    let mut buffer = Vec::new();
    file.take(MAX_READ_BYTES + 1)
        .read_to_end(&mut buffer)
        .map_err(|_| WorkspaceFileError::NotFound)?;
    let truncated = buffer.len() as u64 > MAX_READ_BYTES || meta.len() > MAX_READ_BYTES;
    buffer.truncate(MAX_READ_BYTES as usize);

    let binary = buffer[..buffer.len().min(BINARY_SNIFF_BYTES)].contains(&0);
    let rel = target
        .strip_prefix(&root)
        .unwrap_or(target.as_path())
        .to_string_lossy()
        .replace('\\', "/");

    Ok(serde_json::json!({
        "path": rel,
        "size_bytes": meta.len(),
        "binary": binary,
        "truncated": truncated,
        "content": if binary { serde_json::Value::Null } else { serde_json::Value::String(String::from_utf8_lossy(&buffer).into_owned()) },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(workspace: &std::path::Path, rel: &str, bytes: &[u8]) {
        let path = workspace.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn paths(workspace: &std::path::Path) -> Vec<String> {
        list_workspace(workspace)
            .files
            .iter()
            .map(|file| file["path"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn lists_nested_files_and_skips_build_directories() {
        let temp = tempfile::tempdir().unwrap();
        touch(temp.path(), "notes/report.md", b"hello");
        touch(temp.path(), ".identity/SOUL.md", b"identity");
        touch(temp.path(), "node_modules/pkg/index.js", b"dep");
        touch(temp.path(), ".git/config", b"git");

        assert_eq!(paths(temp.path()), vec!["notes/report.md"]);
    }

    #[test]
    fn caps_entries_and_depth() {
        let temp = tempfile::tempdir().unwrap();
        for index in 0..(MAX_LIST_ENTRIES + 20) {
            touch(temp.path(), &format!("many/file-{index}.txt"), b"x");
        }
        touch(temp.path(), "a/b/c/d/deep.txt", b"x");
        let listing = list_workspace(temp.path());
        assert_eq!(listing.files.len(), MAX_LIST_ENTRIES);
        assert!(listing.truncated);
        assert!(!paths(temp.path()).iter().any(|p| p.ends_with("deep.txt")));
    }

    #[test]
    fn a_workspace_at_exactly_the_cap_is_not_truncated() {
        let temp = tempfile::tempdir().unwrap();
        for index in 0..MAX_LIST_ENTRIES {
            touch(temp.path(), &format!("many/file-{index}.txt"), b"x");
        }
        let listing = list_workspace(temp.path());
        assert_eq!(listing.files.len(), MAX_LIST_ENTRIES);
        assert!(!listing.truncated);
    }

    #[test]
    fn reaching_the_directory_budget_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        for index in 0..MAX_WALK_DIRS {
            std::fs::create_dir(temp.path().join(format!("d{index}"))).unwrap();
        }
        // The root is the one directory more than the budget.
        assert!(list_workspace(temp.path()).truncated);
    }

    #[test]
    fn reads_a_file_inside_the_workspace() {
        let temp = tempfile::tempdir().unwrap();
        touch(temp.path(), "notes/report.md", b"hello");

        let file = read_workspace(temp.path(), "notes/report.md").unwrap();
        assert_eq!(file["content"], "hello");
        assert_eq!(file["size_bytes"], 5);
        assert_eq!(file["truncated"], false);
        assert_eq!(file["binary"], false);
    }

    #[cfg(unix)]
    fn symlink_file(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    fn symlink_file(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_file(target, link)
    }
    #[cfg(unix)]
    fn symlink_dir(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    fn symlink_dir(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_dir(target, link)
    }

    /// One temp directory holding the workspace and, beside it, what must stay unreachable.
    fn workspace_with_an_outside() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(workspace.join("notes/sub")).unwrap();
        touch(&outside, "secret.txt", b"secret");
        (temp, workspace, outside)
    }

    #[test]
    fn refuses_paths_that_escape_the_workspace() {
        let (_temp, workspace, outside) = workspace_with_an_outside();
        touch(&workspace, "notes/report.md", b"hello");
        let absolute = outside.join("secret.txt");
        for rel in [
            "../outside/secret.txt",
            "notes/sub/../../../outside/secret.txt",
            // Stays inside, but `..` is refused lexically rather than resolved.
            "notes/sub/../report.md",
            absolute.to_str().unwrap(),
        ] {
            // The OS itself resolves every one of these, so only the refusal can be what answers.
            assert!(workspace.join(rel).is_file(), "{rel} must exist");
            assert!(
                matches!(
                    read_workspace(&workspace, rel),
                    Err(WorkspaceFileError::NotFound)
                ),
                "{rel}"
            );
        }
        assert!(read_workspace(&workspace, "./notes/report.md").is_ok());
    }

    #[test]
    fn a_followed_symlink_still_cannot_leave_the_workspace() {
        let (_temp, workspace, outside) = workspace_with_an_outside();
        symlink_file(
            &outside.join("secret.txt"),
            &workspace.join("notes/sub/link"),
        )
        .unwrap();
        symlink_dir(&outside, &workspace.join("link")).unwrap();

        // These paths are lexically fine, so the canonicalized prefix check is what rejects them.
        for rel in ["notes/sub/link", "link/secret.txt"] {
            assert!(workspace.join(rel).is_file(), "{rel} must resolve");
            assert!(
                matches!(
                    read_workspace(&workspace, rel),
                    Err(WorkspaceFileError::NotFound)
                ),
                "{rel}"
            );
        }
        // Listing never follows a link, so neither shows up there.
        assert!(paths(&workspace).is_empty());
    }

    #[test]
    fn marks_oversized_and_binary_files_without_failing() {
        let temp = tempfile::tempdir().unwrap();
        let big = "y".repeat(MAX_READ_BYTES as usize + 400);
        touch(temp.path(), "big.txt", big.as_bytes());
        touch(temp.path(), "blob.bin", b"\x00\x01\x02binary");

        let file = read_workspace(temp.path(), "big.txt").unwrap();
        assert_eq!(file["truncated"], true);
        assert_eq!(file["size_bytes"], big.len() as u64);
        assert_eq!(
            file["content"].as_str().unwrap().len(),
            MAX_READ_BYTES as usize
        );

        let binary = read_workspace(temp.path(), "blob.bin").unwrap();
        assert_eq!(binary["binary"], true);
        assert!(binary["content"].is_null());
        // `\x00\x01\x02` plus "binary".
        assert_eq!(binary["size_bytes"], 9);
    }
}
