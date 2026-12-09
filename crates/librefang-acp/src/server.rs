//! Top-level ACP server: builder assembly + stdio entry point.
//!
//! [`run`] is the public entry. It clones the kernel + session-store
//! into each handler closure, chains them onto an
//! [`agent_client_protocol::Agent`] builder, runs the permission bridge
//! as a background task spawned with [`agent_client_protocol::Builder::with_spawned`],
//! and finally hands the whole thing to [`agent_client_protocol::Stdio`]
//! to drive the JSON-RPC loop until stdin EOF.

use std::sync::Arc;

use agent_client_protocol::v1::schema::{
    AgentCapabilities, CancelNotification, CloseSessionRequest, CloseSessionResponse,
    InitializeRequest, InitializeResponse, ListSessionsRequest, ListSessionsResponse,
    LoadSessionRequest, LoadSessionResponse, NewSessionRequest, NewSessionResponse,
    PromptCapabilities, PromptRequest, ResumeSessionRequest, ResumeSessionResponse,
    SessionCapabilities, SessionCloseCapabilities, SessionId as AcpSessionId, SessionInfo,
    SessionListCapabilities, SessionResumeCapabilities,
};
use agent_client_protocol::v1::Dispatch;
use agent_client_protocol::Stdio;
use agent_client_protocol::{Agent, Client, ConnectTo};
use librefang_types::agent::{AgentId, SessionId as LfSessionId};
use tracing::debug;

use crate::fs::{FsCapabilities, FsClientHandle};
use crate::permission;
use crate::prompt;
use crate::session::{SessionState, SessionStore};
use crate::terminal::{TerminalCapabilities, TerminalClientHandle};
use crate::{AcpKernel, AcpResult};

/// Run the ACP server bound to `kernel` and `agent_id` on stdio.
///
/// Returns when stdin closes (the editor has disconnected) or the
/// transport hits an unrecoverable error. Used by the `librefang acp`
/// CLI subcommand for the in-process execution mode; the
/// daemon-attached UDS path uses [`run_with_transport`] directly with
/// the connection's framed stream.
pub async fn run<K: AcpKernel>(kernel: Arc<K>, agent_id: AgentId) -> AcpResult<()> {
    run_with_transport(kernel, agent_id, Stdio::new()).await
}

/// Publish a session mapping and bind its editor reverse-RPC handles.
///
/// Replacing an active ACP id cancels the displaced prompt in
/// [`SessionStore::insert`]. Remove its registrations before publishing the
/// replacement handles so stale session state cannot retain editor access.
fn install_session<K: AcpKernel>(
    kernel: &K,
    sessions: &SessionStore,
    acp_id: AcpSessionId,
    state: SessionState,
) -> LfSessionId {
    let lf_id = state.librefang_session_id;
    if let Some(previous) = sessions.insert(acp_id.clone(), state) {
        kernel.unregister_session_fs(previous.librefang_session_id);
        kernel.unregister_session_terminal(previous.librefang_session_id);
    }
    kernel.register_session_fs(lf_id, &acp_id);
    kernel.register_session_terminal(lf_id, &acp_id);
    lf_id
}

/// Same as [`run`] but with an explicit transport. Used by integration
/// tests in `tests/acp_integration.rs` to drive the server over a
/// `tokio::io::duplex` pipe instead of real stdio.
pub async fn run_with_transport<K, T>(
    kernel: Arc<K>,
    agent_id: AgentId,
    transport: T,
) -> AcpResult<()>
where
    K: AcpKernel,
    T: ConnectTo<Agent> + Send + 'static,
{
    let sessions = SessionStore::new_arc();

    // Each builder method consumes the builder, so we clone the Arcs
    // we want each handler to own up front.
    let kernel_for_init = Arc::clone(&kernel);
    let kernel_for_new = Arc::clone(&kernel);
    let kernel_for_load = Arc::clone(&kernel);
    let kernel_for_resume = Arc::clone(&kernel);
    let kernel_for_close = Arc::clone(&kernel);
    let kernel_for_perm = Arc::clone(&kernel);
    let kernel_for_prompt = Arc::clone(&kernel);
    // Reserved for the post-loop cleanup path. The runner-level drop
    // guard below uses these to unregister any sessions that didn't
    // get an explicit `session/close` (editor crash, network drop,
    // kill -9). Without this, `kernel.acp_fs_clients` /
    // `acp_terminal_clients` would leak `Arc<dyn AcpFsClient>`
    // entries forever — and a subsequent `register_session_fs` for
    // the same deterministic SessionId would silently displace the
    // dead handle while every tool call timed out against the
    // closed transport for `FS_RPC_TIMEOUT` (60s).
    let kernel_for_cleanup = Arc::clone(&kernel);
    let sessions_for_new = Arc::clone(&sessions);
    let sessions_for_load = Arc::clone(&sessions);
    let sessions_for_resume = Arc::clone(&sessions);
    let sessions_for_list = Arc::clone(&sessions);
    let sessions_for_close = Arc::clone(&sessions);
    let sessions_for_prompt = Arc::clone(&sessions);
    let sessions_for_cancel = Arc::clone(&sessions);
    let sessions_for_perm = Arc::clone(&sessions);
    let sessions_for_cleanup = Arc::clone(&sessions);

    let outcome = Agent
        .v1()
        .name("librefang")
        // initialize ----------------------------------------------------
        .on_receive_request(
            async move |req: InitializeRequest, responder, cx: agent_client_protocol::v1::ConnectionTo<Client>| {
                debug!(client = ?req.client_info, "ACP initialize");
                // Hand the kernel a `fs/*` reverse-RPC handle so any
                // tool the runtime later runs can read / write through
                // the editor instead of the local filesystem (#3313).
                // The handle captures the editor's declared
                // capabilities so the runtime can short-circuit when
                // the editor doesn't support the operation, instead of
                // round-tripping a `method_not_found`.
                let fs_caps = FsCapabilities::from_client(&req.client_capabilities);
                kernel_for_init.set_fs_client(FsClientHandle::new(cx.clone(), fs_caps));
                let term_caps = TerminalCapabilities::from_client(&req.client_capabilities);
                kernel_for_init
                    .set_terminal_client(TerminalClientHandle::new(cx.clone(), term_caps));
                let session_caps = SessionCapabilities::new()
                    .list(SessionListCapabilities::default())
                    .resume(SessionResumeCapabilities::default())
                    .close(SessionCloseCapabilities::default());
                // Explicit declaration: this build does not yet pipe
                // image / audio / embedded resource content blocks
                // through the agent loop. `PromptCapabilities::new()`
                // defaults all three to `false`, which is what we
                // want — telling the editor up front lets it downgrade
                // or warn instead of silently dropping multimodal
                // input on the floor.
                let prompt_caps = PromptCapabilities::new();
                let agent_caps = AgentCapabilities::new()
                    .load_session(true)
                    .session_capabilities(session_caps)
                    .prompt_capabilities(prompt_caps);
                responder.respond(
                    InitializeResponse::new(req.protocol_version)
                        .agent_capabilities(agent_caps)
                        .agent_info(agent_client_protocol::v1::schema::Implementation::new(
                            "librefang",
                            env!("CARGO_PKG_VERSION"),
                        )),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        // session/new ---------------------------------------------------
        .on_receive_request(
            async move |req: NewSessionRequest, responder, _cx| {
                let new_id = next_session_id();
                let state = SessionState::for_acp_id(&new_id, req.cwd);
                let lf_id = install_session(
                    kernel_for_new.as_ref(),
                    sessions_for_new.as_ref(),
                    new_id.clone(),
                    state,
                );
                debug!(session_id = %new_id.0, librefang_id = %lf_id.0,
                       "ACP session/new");
                responder.respond(NewSessionResponse::new(new_id))
            },
            agent_client_protocol::on_receive_request!(),
        )
        // session/load --------------------------------------------------
        // Replay text turns of the persisted session as
        // `session/update` notifications so the editor's chat panel
        // rehydrates immediately on reconnect. Capped at the most
        // recent `MAX_REPLAY_TURNS` entries (see below). Tool-call
        // detail (input/output/status flips) is *not* replayed today
        // — the goal here is conversational context, not exact wire
        // reconstruction. Multimodal blocks degrade to text
        // placeholders identical to the live-prompt path.
        .on_receive_request(
            async move |req: LoadSessionRequest, responder, cx: agent_client_protocol::v1::ConnectionTo<Client>| {
                let acp_id = req.session_id;
                let state = SessionState::for_acp_id(&acp_id, req.cwd);
                let lf_id = install_session(
                    kernel_for_load.as_ref(),
                    sessions_for_load.as_ref(),
                    acp_id.clone(),
                    state,
                );
                debug!(session_id = %acp_id.0, librefang_id = %lf_id.0,
                       "ACP session/load");
                replay_session_history(&kernel_for_load, &cx, &acp_id, lf_id).await;
                responder.respond(LoadSessionResponse::default())
            },
            agent_client_protocol::on_receive_request!(),
        )
        // session/resume ------------------------------------------------
        // Resume creates or replaces the session mapping without replaying history.
        // The client already has the conversation.
        .on_receive_request(
            async move |req: ResumeSessionRequest, responder, _cx| {
                let acp_id = req.session_id;
                let state = SessionState::for_acp_id(&acp_id, req.cwd);
                let lf_id = install_session(
                    kernel_for_resume.as_ref(),
                    sessions_for_resume.as_ref(),
                    acp_id.clone(),
                    state,
                );
                debug!(session_id = %acp_id.0, librefang_id = %lf_id.0,
                       "ACP session/resume");
                responder.respond(ResumeSessionResponse::default())
            },
            agent_client_protocol::on_receive_request!(),
        )
        // session/list --------------------------------------------------
        .on_receive_request(
            async move |req: ListSessionsRequest, responder, _cx| {
                let mut sessions: Vec<SessionInfo> = sessions_for_list
                    .list()
                    .into_iter()
                    .filter(|(_, cwd)| match req.cwd.as_ref() {
                        Some(filter) => cwd == filter,
                        None => true,
                    })
                    .map(|(id, cwd)| SessionInfo::new(id, cwd))
                    .collect();
                // Stable order so test fixtures don't flap on DashMap
                // iteration nondeterminism.
                sessions.sort_by(|a, b| a.session_id.0.cmp(&b.session_id.0));
                responder.respond(ListSessionsResponse::new(sessions))
            },
            agent_client_protocol::on_receive_request!(),
        )
        // session/close -------------------------------------------------
        .on_receive_request(
            async move |req: CloseSessionRequest, responder, _cx| {
                let removed = sessions_for_close.remove(&req.session_id);
                if let Some(state) = removed.as_ref() {
                    kernel_for_close.unregister_session_fs(state.librefang_session_id);
                    kernel_for_close.unregister_session_terminal(state.librefang_session_id);
                }
                debug!(
                    session_id = %req.session_id.0,
                    removed = removed.is_some(),
                    "ACP session/close",
                );
                responder.respond(CloseSessionResponse::default())
            },
            agent_client_protocol::on_receive_request!(),
        )
        // session/prompt ------------------------------------------------
        .on_receive_request(
            async move |req: PromptRequest, responder, cx: agent_client_protocol::v1::ConnectionTo<Client>| {
                let kernel = Arc::clone(&kernel_for_prompt);
                let sessions = Arc::clone(&sessions_for_prompt);
                prompt::handle(kernel, sessions, agent_id, req, responder, cx).await
            },
            agent_client_protocol::on_receive_request!(),
        )
        // session/cancel (notification) ---------------------------------
        .on_receive_notification(
            async move |notif: CancelNotification, _cx| {
                debug!(session_id = %notif.session_id.0, "ACP session/cancel");
                sessions_for_cancel.cancel(&notif.session_id);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        // Catch-all for methods we don't yet implement (authenticate,
        // terminal/*, fs/*, …) so the editor gets a JSON-RPC
        // `method_not_found` (-32601) instead of `internal_error`
        // (-32603). Editors typically handle the former by silently
        // skipping the optional feature; `internal_error` looks like a
        // bug and surfaces a user-visible diagnostic.
        //
        // Matches all three [`Dispatch`] variants explicitly so that
        // *responses* to our own outgoing requests (the permission
        // bridge's `cx.send_request(RequestPermissionRequest)` round
        // trips, etc.) don't get rewrapped as JSON-RPC errors and
        // propagated back to the bridge.
        .on_receive_dispatch(
            async move |message: Dispatch, _cx: agent_client_protocol::v1::ConnectionTo<Client>| {
                match message {
                    Dispatch::Request(_, responder) => responder
                        .respond_with_error(agent_client_protocol::Error::method_not_found()),
                    Dispatch::Notification(_) => Ok(()),
                    Dispatch::Response(result, router) => router.route_with_result(result),
                }
            },
            agent_client_protocol::on_receive_dispatch!(),
        )
        // Background: permission bridge --------------------------------
        .with_spawned(move |cx| async move {
            let kernel = kernel_for_perm;
            let sessions = sessions_for_perm;
            permission::run_bridge(kernel, sessions, cx).await
        })
        .connect_to(transport)
        .await;

    // Drop-guard cleanup. Whether `connect_to` finished cleanly,
    // hit a transport error, or the editor crashed mid-prompt, every
    // session this connection registered must release its kernel-side
    // `fs/*` and `terminal/*` client handles — otherwise the next
    // `register_session_fs` for the same deterministic LibreFang
    // SessionId would land alongside a dead handle and runtime tools
    // would block on a closed transport for `FS_RPC_TIMEOUT` (60s)
    // before falling back. Idempotent for sessions already torn
    // down via `session/close`.
    let leftover = sessions_for_cleanup.drain_active();
    if !leftover.is_empty() {
        debug!(
            count = leftover.len(),
            "ACP run_with_transport: cleaning up sessions without explicit session/close"
        );
    }
    for (_acp_id, lf_id) in leftover {
        kernel_for_cleanup.unregister_session_fs(lf_id);
        kernel_for_cleanup.unregister_session_terminal(lf_id);
    }

    outcome?;
    Ok(())
}

/// Mint a fresh ACP `SessionId`. UUID v4 — `session/load` /
/// `session/resume` derive the kernel-side LibreFang session id
/// deterministically from this string, so a reconnecting editor
/// rejoins the same persisted session without an explicit mapping
/// table.
fn next_session_id() -> agent_client_protocol::v1::schema::SessionId {
    let uuid = uuid::Uuid::new_v4();
    agent_client_protocol::v1::schema::SessionId::new(uuid.to_string())
}

/// Maximum number of history turns we replay back to the editor on `session/load`.
/// A long-running session can accumulate thousands of messages, and dumping all of them as a flood of `session/update` notifications would delay the load response, drown the editor's UI thread, and potentially exceed the JSON-RPC peer's incoming buffer.
/// Cap at the most recent 50 turns so the user can recall context without flooding the client.
/// A future settings knob can lift this if a deployment needs a longer rehydration window.
const MAX_REPLAY_TURNS: usize = 50;

/// Pull the session's persisted message history from the kernel and emit it back to the editor as a sequence of `session/update` notifications so the editor's chat panel rehydrates on `session/load` (#3313).
/// Empty history from a new or missing kernel session is a no-op.
///
/// Capped at the most recent [`MAX_REPLAY_TURNS`] entries so a long
/// session doesn't flood the editor's incoming buffer or block the
/// load response.
///
/// User turns map to `SessionUpdate::UserMessageChunk`, assistant
/// turns to `AgentMessageChunk`. Tool-call detail isn't replayed
/// today — the goal is to give the user enough context to continue
/// the conversation, not to reconstruct every wire frame from the
/// original turn.
async fn replay_session_history<K: AcpKernel>(
    kernel: &std::sync::Arc<K>,
    cx: &agent_client_protocol::v1::ConnectionTo<Client>,
    acp_id: &agent_client_protocol::v1::schema::SessionId,
    lf_id: librefang_types::agent::SessionId,
) {
    let history = kernel.fetch_session_history(lf_id).await;
    if history.is_empty() {
        return;
    }
    use agent_client_protocol::v1::schema::{ContentBlock, ContentChunk, TextContent};
    use librefang_types::message::Role;
    let total = history.len();
    // Trim from the front so the user sees the *most recent* turns,
    // not the oldest ones that scrolled off long ago.
    let to_replay: Vec<(Role, String)> = if total > MAX_REPLAY_TURNS {
        history.into_iter().skip(total - MAX_REPLAY_TURNS).collect()
    } else {
        history
    };
    debug!(
        session_id = %acp_id.0,
        total,
        replayed = to_replay.len(),
        "ACP session/load: replaying persisted history"
    );
    for (role, text) in to_replay {
        let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
        let update = match role {
            Role::User => agent_client_protocol::v1::schema::SessionUpdate::UserMessageChunk(chunk),
            Role::Assistant => {
                agent_client_protocol::v1::schema::SessionUpdate::AgentMessageChunk(chunk)
            }
            // System messages are filtered upstream by `fetch_session_history`,
            // but be defensive — fall back to AgentMessageChunk so a
            // forwarded system message at least shows in the panel.
            Role::System => {
                agent_client_protocol::v1::schema::SessionUpdate::AgentMessageChunk(chunk)
            }
        };
        if let Err(e) = cx.send_notification(
            agent_client_protocol::v1::schema::SessionNotification::new(acp_id.clone(), update),
        ) {
            tracing::warn!(error = %e, "ACP session/load: failed to emit history chunk");
            break;
        }
    }
}
