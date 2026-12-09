//! `terminal/*` reverse-RPC helpers (#3313).
//!
//! ACP's `terminal/*` family is a five-method state machine that lets
//! the agent ask the editor to host a PTY: `terminal/create` → returns
//! a `TerminalId`, `terminal/output` polls captured stdio, `terminal/
//! wait_for_exit` blocks until the command finishes, `terminal/kill`
//! kills the process without releasing the terminal, `terminal/release`
//! drops the terminal entirely.
//!
//! The runtime side wraps the five-call dance into a single
//! `run_command_to_completion` helper that mirrors the synchronous
//! `shell_exec` semantics LibreFang's runtime tool already exposes —
//! create, wait for exit, snapshot output, release. The intermediate
//! `terminal/output` polling and `kill` are wired but only exposed for
//! callers that need finer-grained control.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Hard upper bound on most `terminal/*` reverse-RPCs. Mirrors the
/// `fs/*` and `permission` cap so a hung / disconnected editor
/// doesn't freeze the runtime indefinitely.
const TERMINAL_RPC_TIMEOUT: Duration = Duration::from_secs(60);

/// Long-running cap on `terminal/wait_for_exit` — the call legitimately
/// blocks while the user's command runs. 10 minutes mirrors the
/// upper bound `shell_exec`'s subprocess fallback respects on most
/// platforms (gives long compiles / lints time to finish, but caps
/// the worst-case agent-loop freeze if a command hangs and the
/// editor never sends `terminal/kill`).
const TERMINAL_WAIT_TIMEOUT: Duration = Duration::from_secs(600);

use agent_client_protocol::v1::schema::{
    ClientCapabilities, CreateTerminalRequest, EnvVariable, KillTerminalRequest,
    ReleaseTerminalRequest, SessionId as AcpSessionId, TerminalExitStatus, TerminalId,
    TerminalOutputRequest, WaitForTerminalExitRequest,
};
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::Client;
use async_trait::async_trait;
use librefang_kernel_handle::{
    AcpTerminalClient, AcpTerminalRunResult, KernelOpError, KernelResult,
};

use crate::AcpError;

/// Editor-declared terminal capabilities, captured at `initialize`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TerminalCapabilities {
    /// Editor accepts `terminal/*` requests.
    pub terminal: bool,
}

impl TerminalCapabilities {
    pub(crate) fn from_client(caps: &ClientCapabilities) -> Self {
        Self {
            terminal: caps.terminal,
        }
    }
}

/// Handle that issues `terminal/*` requests to the connected ACP client.
#[derive(Clone)]
pub struct TerminalClientHandle {
    inner: Arc<TerminalClientInner>,
    /// The editor-facing ACP session this handle serves, set by [`Self::with_session`].
    /// Editors resolve the `sessionId` of a `terminal/*` request to the thread that owns the PTY, so the kernel-side trait impl refuses to run a command without one.
    session_id: Option<AcpSessionId>,
}

struct TerminalClientInner {
    cx: ConnectionTo<Client>,
    caps: TerminalCapabilities,
}

impl TerminalClientHandle {
    pub(crate) fn new(cx: ConnectionTo<Client>, caps: TerminalCapabilities) -> Self {
        Self {
            inner: Arc::new(TerminalClientInner { cx, caps }),
            session_id: None,
        }
    }

    /// A copy of this handle bound to `session_id`, the ACP session the editor minted.
    /// The kernel registers one bound handle per session, and its `AcpTerminalClient` impl names that session on every request.
    pub fn with_session(&self, session_id: AcpSessionId) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            session_id: Some(session_id),
        }
    }

    pub fn capabilities(&self) -> TerminalCapabilities {
        self.inner.caps
    }

    /// `terminal/create` — ask the editor to host a new PTY.
    pub async fn create(
        &self,
        session_id: AcpSessionId,
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        cwd: Option<PathBuf>,
        output_byte_limit: Option<u64>,
    ) -> Result<TerminalId, AcpError> {
        let mut req = CreateTerminalRequest::new(session_id, command);
        req.args = args;
        req.env = env
            .into_iter()
            .map(|(name, value)| EnvVariable::new(name, value))
            .collect();
        req.cwd = cwd;
        req.output_byte_limit = output_byte_limit;
        let sent = self.inner.cx.send_request(req);
        let (tx, rx) = tokio::sync::oneshot::channel();
        sent.on_receiving_result(async move |result| {
            let _ = tx.send(result);
            Ok(())
        })
        .map_err(AcpError::Transport)?;
        match tokio::time::timeout(TERMINAL_RPC_TIMEOUT, rx).await {
            Ok(Ok(Ok(resp))) => Ok(resp.terminal_id),
            Ok(Ok(Err(e))) => Err(AcpError::Transport(e)),
            Ok(Err(_)) => Err(AcpError::internal(
                "terminal/create response channel dropped",
            )),
            Err(_) => Err(AcpError::internal("terminal/create timed out")),
        }
    }

    /// `terminal/wait_for_exit` — block until the PTY's command exits.
    pub async fn wait_for_exit(
        &self,
        session_id: AcpSessionId,
        terminal_id: TerminalId,
    ) -> Result<TerminalExitStatus, AcpError> {
        let req = WaitForTerminalExitRequest::new(session_id, terminal_id);
        let sent = self.inner.cx.send_request(req);
        let (tx, rx) = tokio::sync::oneshot::channel();
        sent.on_receiving_result(async move |result| {
            let _ = tx.send(result);
            Ok(())
        })
        .map_err(AcpError::Transport)?;
        match tokio::time::timeout(TERMINAL_WAIT_TIMEOUT, rx).await {
            Ok(Ok(Ok(resp))) => Ok(resp.exit_status),
            Ok(Ok(Err(e))) => Err(AcpError::Transport(e)),
            Ok(Err(_)) => Err(AcpError::internal(
                "terminal/wait_for_exit response channel dropped",
            )),
            Err(_) => Err(AcpError::internal("terminal/wait_for_exit timed out")),
        }
    }

    /// `terminal/output` — snapshot stdout/stderr captured so far.
    pub async fn output(
        &self,
        session_id: AcpSessionId,
        terminal_id: TerminalId,
    ) -> Result<(String, bool, Option<TerminalExitStatus>), AcpError> {
        let req = TerminalOutputRequest::new(session_id, terminal_id);
        let sent = self.inner.cx.send_request(req);
        let (tx, rx) = tokio::sync::oneshot::channel();
        sent.on_receiving_result(async move |result| {
            let _ = tx.send(result);
            Ok(())
        })
        .map_err(AcpError::Transport)?;
        match tokio::time::timeout(TERMINAL_RPC_TIMEOUT, rx).await {
            Ok(Ok(Ok(resp))) => Ok((resp.output, resp.truncated, resp.exit_status)),
            Ok(Ok(Err(e))) => Err(AcpError::Transport(e)),
            Ok(Err(_)) => Err(AcpError::internal(
                "terminal/output response channel dropped",
            )),
            Err(_) => Err(AcpError::internal("terminal/output timed out")),
        }
    }

    /// `terminal/kill` — kill the PTY's process without releasing the
    /// terminal (so subsequent `output` calls still work).
    pub async fn kill(
        &self,
        session_id: AcpSessionId,
        terminal_id: TerminalId,
    ) -> Result<(), AcpError> {
        let req = KillTerminalRequest::new(session_id, terminal_id);
        let sent = self.inner.cx.send_request(req);
        let (tx, rx) = tokio::sync::oneshot::channel();
        sent.on_receiving_result(async move |result| {
            let _ = tx.send(result);
            Ok(())
        })
        .map_err(AcpError::Transport)?;
        match tokio::time::timeout(TERMINAL_RPC_TIMEOUT, rx).await {
            Ok(Ok(Ok(_))) => Ok(()),
            Ok(Ok(Err(e))) => Err(AcpError::Transport(e)),
            Ok(Err(_)) => Err(AcpError::internal("terminal/kill response channel dropped")),
            Err(_) => Err(AcpError::internal("terminal/kill timed out")),
        }
    }

    /// `terminal/release` — drop the terminal entirely. Required after
    /// every `terminal/create` to free editor-side resources.
    pub async fn release(
        &self,
        session_id: AcpSessionId,
        terminal_id: TerminalId,
    ) -> Result<(), AcpError> {
        let req = ReleaseTerminalRequest::new(session_id, terminal_id);
        let sent = self.inner.cx.send_request(req);
        let (tx, rx) = tokio::sync::oneshot::channel();
        sent.on_receiving_result(async move |result| {
            let _ = tx.send(result);
            Ok(())
        })
        .map_err(AcpError::Transport)?;
        match tokio::time::timeout(TERMINAL_RPC_TIMEOUT, rx).await {
            Ok(Ok(Ok(_))) => Ok(()),
            Ok(Ok(Err(e))) => Err(AcpError::Transport(e)),
            Ok(Err(_)) => Err(AcpError::internal(
                "terminal/release response channel dropped",
            )),
            Err(_) => Err(AcpError::internal("terminal/release timed out")),
        }
    }
}

/// Bridge into [`librefang_kernel_handle::AcpTerminalClient`] so the
/// kernel can route runtime tool calls through the editor without
/// depending on the ACP schema crate.
#[async_trait]
impl AcpTerminalClient for TerminalClientHandle {
    async fn run_command(
        &self,
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        cwd: Option<PathBuf>,
        output_byte_limit: Option<u64>,
    ) -> KernelResult<AcpTerminalRunResult> {
        // Five-call dance: create → wait_for_exit → output → release.
        // We need the terminal id alive across all four, and we always
        // release at the end (even on intermediate failure) so the
        // editor doesn't leak terminals.
        let sid = self.session_id.clone().ok_or_else(|| {
            KernelOpError::unavailable("terminal client is not bound to an ACP session")
        })?;
        let terminal_id = self
            .create(sid.clone(), command, args, env, cwd, output_byte_limit)
            .await
            .map_err(map_err)?;
        let result = self
            .wait_then_collect(sid.clone(), terminal_id.clone())
            .await;
        // Release regardless of success — log a warning on failure but
        // don't surface it as the call's error since the run already
        // produced a result we want to return.
        if let Err(e) = self.release(sid, terminal_id).await {
            tracing::warn!(error = %e, "ACP terminal/release failed (terminal may be leaked)");
        }
        result
    }

    fn capabilities(&self) -> bool {
        TerminalClientHandle::capabilities(self).terminal
    }
}

impl TerminalClientHandle {
    async fn wait_then_collect(
        &self,
        sid: AcpSessionId,
        terminal_id: TerminalId,
    ) -> KernelResult<AcpTerminalRunResult> {
        let exit = self
            .wait_for_exit(sid.clone(), terminal_id.clone())
            .await
            .map_err(map_err)?;
        let (output, truncated, _post_exit) =
            self.output(sid, terminal_id).await.map_err(map_err)?;
        Ok(AcpTerminalRunResult {
            output,
            truncated,
            exit_code: exit.exit_code.map(|c| c as i32),
            signal: exit.signal,
        })
    }
}

fn map_err(e: AcpError) -> KernelOpError {
    KernelOpError::Internal(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_capabilities_default_is_disabled() {
        let caps = TerminalCapabilities::default();
        assert!(!caps.terminal);
    }

    #[test]
    fn terminal_capabilities_from_client_picks_up_flag() {
        let mut client_caps = ClientCapabilities::default();
        client_caps.terminal = true;
        assert!(TerminalCapabilities::from_client(&client_caps).terminal);
    }

    #[test]
    fn terminal_capabilities_from_client_off_by_default() {
        let client_caps = ClientCapabilities::default();
        assert!(!TerminalCapabilities::from_client(&client_caps).terminal);
    }
}
