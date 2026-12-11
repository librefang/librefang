use async_trait::async_trait;

use super::*;

// ============================================================================
// 10. ChannelSender — outbound channel adapters (text / media / file / poll)
// ============================================================================

#[async_trait]
pub trait ChannelSender: Send + Sync {
    /// Send a message to a user on a named channel adapter (e.g., "email", "telegram").
    /// When `thread_id` is provided, the message is sent as a thread reply.
    /// When `account_id` is provided, routes through the specific configured bot with that ID.
    /// Returns a confirmation string on success.
    async fn send_channel_message(
        &self,
        channel: &str,
        recipient: &str,
        message: &str,
        thread_id: Option<&str>,
        account_id: Option<&str>,
    ) -> Result<String, KernelOpError> {
        let _ = (channel, recipient, message, thread_id, account_id);
        Err(KernelOpError::unavailable("Channel send"))
    }

    /// Send media content (image/file) to a user on a named channel adapter.
    /// `media_type` is "image" or "file", `media_url` is the URL, `caption` is optional text.
    /// When `thread_id` is provided, the media is sent as a thread reply.
    /// When `account_id` is provided, routes through the specific configured bot with that ID.
    #[allow(clippy::too_many_arguments)]
    async fn send_channel_media(
        &self,
        channel: &str,
        recipient: &str,
        media_type: &str,
        media_url: &str,
        caption: Option<&str>,
        filename: Option<&str>,
        thread_id: Option<&str>,
        account_id: Option<&str>,
    ) -> Result<String, KernelOpError> {
        let _ = (
            channel, recipient, media_type, media_url, caption, filename, thread_id, account_id,
        );
        Err(KernelOpError::unavailable("Channel media send"))
    }

    /// Send a local file (raw bytes) to a user on a named channel adapter.
    /// Used by the `channel_send` tool when `file_path` is provided.
    /// When `thread_id` is provided, the file is sent as a thread reply.
    /// When `account_id` is provided, routes through the specific configured bot with that ID.
    ///
    /// `data` is a `bytes::Bytes` so wrapping layers (metering, retry,
    /// fan-out to multiple adapters) can `clone()` it for free instead
    /// of cloning the underlying buffer. With the 10 MiB upload bump
    /// (#3514) this avoids per-send buffer copies in every wrapping
    /// layer. See issue #3553.
    #[allow(clippy::too_many_arguments)]
    async fn send_channel_file_data(
        &self,
        channel: &str,
        recipient: &str,
        data: bytes::Bytes,
        filename: &str,
        mime_type: &str,
        thread_id: Option<&str>,
        account_id: Option<&str>,
    ) -> Result<String, KernelOpError> {
        let _ = (
            channel, recipient, data, filename, mime_type, thread_id, account_id,
        );
        Err(KernelOpError::unavailable("Channel file data send"))
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_channel_poll(
        &self,
        channel: &str,
        recipient: &str,
        question: &str,
        options: &[String],
        is_quiz: bool,
        correct_option_id: Option<u8>,
        explanation: Option<&str>,
        thread_id: Option<&str>,
        account_id: Option<&str>,
    ) -> Result<(), KernelOpError> {
        let _ = (
            channel,
            recipient,
            question,
            options,
            is_quiz,
            correct_option_id,
            explanation,
            thread_id,
            account_id,
        );
        Err(KernelOpError::unavailable("Channel poll send"))
    }

    /// Upsert a group roster member (channel bridge → persistent storage).
    fn roster_upsert(
        &self,
        _channel: &str,
        _chat_id: &str,
        _user_id: &str,
        _display_name: &str,
        _username: Option<&str>,
    ) -> Result<(), KernelOpError> {
        Ok(())
    }

    /// List **every** group roster member for a `(channel, chat_id)` pair — observed and platform-enumerated alike.
    ///
    /// Each entry carries `user_id`, `display_name`, `username` and `source` (`"observed"` / `"enumerated"`).
    ///
    /// This is the `channel_members` read and it is **not** an authorization set: it includes people a platform listed who have never interacted with the agent (#7086).
    /// Anything deciding who may be privately addressed must call [`KernelHandle::roster_observed_members`].
    fn roster_members(
        &self,
        _channel: &str,
        _chat_id: &str,
    ) -> Result<Vec<serde_json::Value>, KernelOpError> {
        Ok(Vec::new())
    }

    /// List only the roster members the daemon has **observed speaking** in a `(channel, chat_id)` pair.
    ///
    /// This is the set `channel_dm` authorizes a private message against, and the reason it is a separate method rather than a filter applied at the call site: an authorization check must not be able to reach the wider list by forgetting an argument (#7086).
    ///
    /// The default returns nothing, which is the fail-closed direction — a handle that has not implemented the roster authorizes nobody.
    fn roster_observed_members(
        &self,
        _channel: &str,
        _chat_id: &str,
    ) -> Result<Vec<serde_json::Value>, KernelOpError> {
        Ok(Vec::new())
    }

    /// Remove a member from the group roster.
    fn roster_remove_member(
        &self,
        _channel: &str,
        _chat_id: &str,
        _user_id: &str,
    ) -> Result<(), KernelOpError> {
        Ok(())
    }

    /// Resolve the agent that owns a given `(channel, chat_id)` pair.
    ///
    /// Returns the `AgentId` of the agent whose channel config has
    /// `default_agent` pointing at the named channel instance.  Used by
    /// `tool_channel_send` to mirror outbound messages into the inbound-
    /// routing session so the channel-owning agent has context for the
    /// user's reply.
    ///
    /// `account_id` is the bot account the send is about to use — `channel_send`
    /// inherits the turn's own account when the model does not name one (#8525).
    /// A `[[bindings]]` rule that pins an account must be matched against that
    /// account, not against whichever instance happens to be registered under the
    /// channel string, or the outbound mirror lands in another agent's session.
    ///
    /// Returns `None` when no agent is bound to that channel (e.g. in test
    /// stubs or when the channel has no `default_agent` configured).
    fn resolve_channel_owner(
        &self,
        _channel: &str,
        _chat_id: &str,
        _account_id: Option<&str>,
    ) -> Option<librefang_types::agent::AgentId> {
        None
    }

    /// Resolve a `channel_send` target to the base channel **type** its adapter
    /// is registered under.
    ///
    /// `channel_send` accepts either a channel type (`"telegram"`) or a sidecar
    /// **instance name** (`"bot-a"`), and on a daemon that runs several
    /// instances of one type the name is the only address that resolves at all
    /// (a type-only lookup is refused as ambiguous, #8526). Session scope, on
    /// the other hand, is derived from the channel *type* on every other path:
    /// inbound dispatch, the bridge's `/new` / `/reboot` / `/compact`, and
    /// `channel_session_id`. A caller that hashes the raw argument therefore
    /// targets a different session than the one the chat is actually stored in.
    ///
    /// Returns `None` when the target does not resolve to a single registered
    /// adapter — an unknown name, a type shared by several instances on one
    /// daemon, or a handle that has no registry (a test stub). Callers then
    /// derive the scope from the argument itself, which is what they did before.
    /// A plain type on a single-instance daemon *does* resolve, to itself.
    fn channel_scope_name(&self, _channel: &str) -> Option<String> {
        None
    }
}
