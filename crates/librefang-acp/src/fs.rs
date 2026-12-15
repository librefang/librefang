//! `fs/*` reverse-RPC helpers (#3313).
//!
//! The Agent Client Protocol exposes `fs/read_text_file` and
//! `fs/write_text_file` as **agent → client** requests: the editor is
//! the file source, not the agent's local filesystem. From inside a
//! LibreFang tool the runtime needs to be able to "read this file"
//! and have the request flow over the same JSON-RPC connection that
//! the editor opened, so the editor reads the file with whatever
//! authority it has (current buffer, in-memory edits, virtual
//! filesystems, …) instead of the agent process's view of the disk.
//!
//! This module hides the protocol crate's transport types behind a
//! pair of small async APIs:
//!
//! * [`FsClientHandle`] — a thin wrapper around
//!   [`agent_client_protocol::v1::ConnectionTo<Client>`] that exposes
//!   `read_text_file` / `write_text_file` and the editor's declared
//!   capabilities. Cloneable so each agent turn can grab a snapshot
//!   without re-touching the connection.
//! * [`FsCapabilities`] — flat bools mirroring the ACP
//!   `FileSystemCapabilities` schema, so consumers don't have to
//!   reach into the protocol crate.
//!
//! The `kernel-adapter` feature wires these into [`crate::KernelAdapter`]
//! so the LibreFang kernel can route a runtime tool call back through
//! the editor.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol::v1::schema::{
    ClientCapabilities, ReadTextFileRequest, WriteTextFileRequest,
};
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::Client;
use async_trait::async_trait;
use librefang_kernel_handle::{AcpFsClient, KernelOpError, KernelResult};

use crate::AcpError;

/// Hard upper bound on every `fs/*` reverse-RPC. The runtime tool that
/// triggered this call is blocking the agent loop while it awaits;
/// without a cap a hung / disconnected editor would freeze the session
/// indefinitely. 60s mirrors `permission::PERMISSION_TIMEOUT` (60s) so
/// the failure mode is consistent across reverse-RPC families. On
/// timeout the caller falls back to local-fs (matching the
/// `Unavailable` semantics).
const FS_RPC_TIMEOUT: Duration = Duration::from_secs(60);

/// Editor-declared filesystem capabilities, captured at `initialize` time.
///
/// Mirrors [`agent_client_protocol::v1::schema::FileSystemCapabilities`]
/// but as a flat plain-old-data struct so callers in `librefang-kernel`
/// and `librefang-runtime` don't pull in the ACP schema crate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FsCapabilities {
    /// Editor accepts `fs/read_text_file` requests.
    pub read_text_file: bool,
    /// Editor accepts `fs/write_text_file` requests.
    pub write_text_file: bool,
}

impl FsCapabilities {
    pub(crate) fn from_client(caps: &ClientCapabilities) -> Self {
        Self {
            read_text_file: caps.fs.read_text_file,
            write_text_file: caps.fs.write_text_file,
        }
    }
}

/// Handle that issues `fs/*` requests to the connected ACP client.
///
/// Internally holds an [`Arc`] over the protocol connection so it can
/// be cloned freely into per-session task spawns. The [`FsCapabilities`]
/// snapshot lets the runtime decide up front whether the editor will
/// even accept the request — calling `read_text_file` on an editor
/// that didn't advertise the capability still works (the protocol
/// permits it) but most clients will reply with
/// `method_not_found`, so the runtime can short-circuit when it
/// already knows the capability is off.
#[derive(Clone)]
pub struct FsClientHandle {
    inner: Arc<FsClientInner>,
    /// The editor-facing ACP session this handle serves, set by [`Self::with_session`].
    /// ACP requires every `fs/*` request to name the session it belongs to, and editors resolve that id to a thread or project before serving it, so the kernel-side trait impl refuses to send a request without one.
    session_id: Option<agent_client_protocol::v1::schema::SessionId>,
}

struct FsClientInner {
    cx: ConnectionTo<Client>,
    caps: FsCapabilities,
}

impl FsClientHandle {
    pub(crate) fn new(cx: ConnectionTo<Client>, caps: FsCapabilities) -> Self {
        Self {
            inner: Arc::new(FsClientInner { cx, caps }),
            session_id: None,
        }
    }

    /// A copy of this handle bound to `session_id`, the ACP session the editor minted.
    /// The kernel registers one bound handle per session, and its `AcpFsClient` impl names that session on every request.
    pub fn with_session(&self, session_id: agent_client_protocol::v1::schema::SessionId) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            session_id: Some(session_id),
        }
    }

    /// The ACP session this handle is bound to, or `Unavailable` when it is not bound, so the runtime falls back to local fs instead of sending a request the editor cannot attribute.
    fn bound_session_id(&self) -> Result<agent_client_protocol::v1::schema::SessionId, AcpError> {
        self.session_id
            .clone()
            .ok_or_else(|| AcpError::unavailable("fs client is not bound to an ACP session"))
    }

    /// Editor-declared capabilities. Returned by value — callers that
    /// hold the handle long-term should re-read on each turn since a
    /// future Phase-2 reinitialize might update them.
    pub fn capabilities(&self) -> FsCapabilities {
        self.inner.caps
    }

    /// Issue an `fs/read_text_file` request and await the response.
    ///
    /// `line` is 1-based per the ACP schema; both `line` and `limit`
    /// are optional. Errors propagate the protocol-level error
    /// verbatim — an editor that doesn't support the capability will
    /// typically return JSON-RPC `method_not_found`.
    pub async fn read_text_file(
        &self,
        session_id: agent_client_protocol::v1::schema::SessionId,
        path: PathBuf,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String, AcpError> {
        let mut req = ReadTextFileRequest::new(session_id, path);
        req.line = line;
        req.limit = limit;
        let sent = self.inner.cx.send_request(req);
        let (tx, rx) = tokio::sync::oneshot::channel();
        sent.on_receiving_result(async move |result| {
            let _ = tx.send(result);
            Ok(())
        })
        .map_err(AcpError::Transport)?;
        match tokio::time::timeout(FS_RPC_TIMEOUT, rx).await {
            Ok(Ok(Ok(resp))) => Ok(resp.content),
            Ok(Ok(Err(e))) => Err(AcpError::Transport(e)),
            Ok(Err(_)) => Err(AcpError::unavailable(
                "fs/read_text_file response channel dropped",
            )),
            Err(_) => Err(AcpError::unavailable("fs/read_text_file timed out")),
        }
    }

    /// Issue an `fs/write_text_file` request and await the response.
    pub async fn write_text_file(
        &self,
        session_id: agent_client_protocol::v1::schema::SessionId,
        path: PathBuf,
        content: String,
    ) -> Result<(), AcpError> {
        let req = WriteTextFileRequest::new(session_id, path, content);
        let sent = self.inner.cx.send_request(req);
        let (tx, rx) = tokio::sync::oneshot::channel();
        sent.on_receiving_result(async move |result| {
            let _ = tx.send(result);
            Ok(())
        })
        .map_err(AcpError::Transport)?;
        match tokio::time::timeout(FS_RPC_TIMEOUT, rx).await {
            Ok(Ok(Ok(_resp))) => Ok(()),
            Ok(Ok(Err(e))) => Err(AcpError::Transport(e)),
            Ok(Err(_)) => Err(AcpError::unavailable(
                "fs/write_text_file response channel dropped",
            )),
            Err(_) => Err(AcpError::unavailable("fs/write_text_file timed out")),
        }
    }
}

/// Bridge into [`librefang_kernel_handle::AcpFsClient`] so the kernel
/// can route runtime tool calls through the editor without depending
/// on the ACP schema crate.
///
/// The kernel keys its registry by LibreFang `SessionId`, so each registered handle carries the editor-facing ACP session id it was bound to with [`FsClientHandle::with_session`] and puts it on the wire.
#[async_trait]
impl AcpFsClient for FsClientHandle {
    async fn read_text_file(
        &self,
        path: PathBuf,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> KernelResult<String> {
        let session_id = self.bound_session_id().map_err(acp_to_kernel_err)?;
        FsClientHandle::read_text_file(self, session_id, path, line, limit)
            .await
            .map_err(acp_to_kernel_err)
    }

    async fn write_text_file(&self, path: PathBuf, content: String) -> KernelResult<()> {
        let session_id = self.bound_session_id().map_err(acp_to_kernel_err)?;
        FsClientHandle::write_text_file(self, session_id, path, content)
            .await
            .map_err(acp_to_kernel_err)
    }

    fn capabilities(&self) -> (bool, bool) {
        let caps = FsClientHandle::capabilities(self);
        (caps.read_text_file, caps.write_text_file)
    }
}

fn acp_to_kernel_err(e: AcpError) -> KernelOpError {
    match e {
        AcpError::Unavailable(reason) => KernelOpError::unavailable(reason),
        other => KernelOpError::Internal(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::FileSystemCapabilities;

    #[test]
    fn fs_capabilities_default_is_disabled() {
        let caps = FsCapabilities::default();
        assert!(!caps.read_text_file);
        assert!(!caps.write_text_file);
    }

    #[test]
    fn fs_capabilities_from_client_picks_up_both_flags() {
        let mut client_caps = ClientCapabilities::default();
        let mut fs = FileSystemCapabilities::default();
        fs.read_text_file = true;
        fs.write_text_file = true;
        client_caps.fs = fs;
        let caps = FsCapabilities::from_client(&client_caps);
        assert!(caps.read_text_file);
        assert!(caps.write_text_file);
    }

    #[test]
    fn fs_capabilities_from_client_picks_up_partial() {
        let mut client_caps = ClientCapabilities::default();
        let mut fs = FileSystemCapabilities::default();
        fs.read_text_file = true;
        fs.write_text_file = false;
        client_caps.fs = fs;
        let caps = FsCapabilities::from_client(&client_caps);
        assert!(caps.read_text_file);
        assert!(!caps.write_text_file);
    }

    #[test]
    fn unavailable_reverse_rpc_maps_to_kernel_unavailable() {
        let error = acp_to_kernel_err(AcpError::unavailable("fs request timed out"));
        assert!(matches!(
            error,
            KernelOpError::Unavailable(reason) if reason == "fs request timed out"
        ));
    }

    #[test]
    fn protocol_and_internal_errors_do_not_enable_local_fallback() {
        let error = acp_to_kernel_err(AcpError::internal("unexpected response"));
        assert!(matches!(
            error,
            KernelOpError::Internal(reason)
                if reason == "internal acp error: unexpected response"
        ));
    }
}
