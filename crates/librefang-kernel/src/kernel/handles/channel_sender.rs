//! [`kernel_handle::ChannelSender`] — send text / media / file / poll content to a registered channel adapter, plus roster CRUD.
//! Every outbound send resolves its adapter through the single [`resolve_channel_adapter`] helper, whose precedence rules are the security-relevant part of this module.
//! [`resolve_channel_adapter`] is `pub(in crate::kernel)` because two callers outside this trait impl must resolve identically or they silently diverge from the send they guard: the interactive approval notification in `kernel::mod` and the owner-notification gate in `kernel::assistant_routing`.
//!
//! Every channel runs out-of-process as a sidecar; the per-channel
//! `default_agent` lookup is therefore single-pass over
//! `cfg.sidecar_channels` via [`sidecar_default_agent`].

use std::sync::Arc;

use dashmap::DashMap;
use librefang_channels::types::ChannelAdapter;
use librefang_runtime::kernel_handle;
use tracing::debug;

use super::super::LibreFangKernel;

/// Resolve the channel adapter an outbound send must route through, given the `(channel, account_id)` pair the originating turn was stamped with.
///
/// Resolution order, most specific first:
///
/// 1. `"<channel>:<account_id>"`, when an `account_id` is known — the account-qualified registration key.
/// 2. `"<channel>"`, **only** when no `account_id` is known — the bare key, which the bridge fills with an adapter's instance name.
/// 3. A scan for the one registered adapter whose `channel_type()` equals `channel`, disambiguated by `account_id`.
///
/// Step 3 is what makes a channel instance whose **name differs from its adapter type** reachable at all (#8055).
/// The bridge registers every adapter under `adapter.name()` — the `[[sidecar_channels]] name`, e.g. `"slack-hr"` — plus `"<name>:<account_id>"`, and it sources that `account_id` from the same `name`.
/// Inbound turns, meanwhile, are stamped with the *channel type* (`"slack"`, via `channel_type_str(adapter.channel_type())` in `librefang_channels::bridge`).
/// Under the common `<adapter>-<team>` naming convention the two never meet, so steps 1 and 2 both missed and the post-approval reply path, `channel_dm`, and every auto-filled `channel_send` failed with `Channel 'slack' with account_id 'slack-hr' not found. Available: ["slack-hr", "slack-hr:slack-hr"]` — the agent's reply was produced, persisted, and never delivered.
///
/// The bare key in step 2 keeps its pre-existing meaning: it names the instance the bridge registered under the channel string, and callers with no account context — approval notifications, owner notify, cron and binding targets — must keep resolving through it even when several adapters share the channel type (#8525 review).
/// The #8525 wrong-instance capture is closed at the send site, where `channel_send` defaults an unqualified send to the turn's own `sender_account_id`, not by refusing the key here.
///
/// Two adapters of one channel type are two different tenants, so ambiguity is an error rather than an arbitrary pick:
///
/// * With an `account_id`, a candidate must actually carry it — as its own `account_id()`, as its registration `name` (which is where the bridge reads the value from: `channel_bridge.rs` passes `Some(sidecar_config.name.clone())`), or as the transport-reported alias `ChannelAdapter::reported_account_id()`. The alias is the sidecar's `ready` account id, which adapters stamp into inbound `metadata["account_id"]`; because `account_id()` answers the config `name` since #8408, a `channel_send` / `channel_dm` auto-filled from that metadata would otherwise stop resolving whenever the reported id differs from the name.
/// * Without one, the scan resolves only when exactly one adapter of that channel type is registered.
///   A bare `"slack"` on a two-workspace daemon keeps erroring instead of choosing a tenant at random.
///
/// A known-but-unmatched `account_id` never falls back to the bare key.
/// That fallback is the leak the approval listener in `librefang_channels::bridge` documents at length: in a mixed config (one single-bot adapter and one multi-bot adapter on the same channel type) it would point a qualified miss at the *other* tenant's adapter and deliver into that tenant's chat.
///
/// This widens no authorization.
/// The cross-chat (#6117) and cross-account (#6443) dispatch guards live upstream in `librefang_runtime::tool_runner::channel` and run before any of this; every pair that resolves here is one that already names a specific registered instance.
pub(in crate::kernel) fn resolve_channel_adapter(
    adapters: &DashMap<String, Arc<dyn ChannelAdapter>>,
    channel: &str,
    account_id: Option<&str>,
) -> Result<Arc<dyn ChannelAdapter>, String> {
    // An empty `account_id` is "unknown", not "an account named the empty string" — every caller filtered it this way before the helper existed.
    let account_id = account_id.filter(|s| !s.is_empty());

    match account_id {
        Some(aid) => {
            if let Some(hit) = adapters.get(&format!("{channel}:{aid}")) {
                return Ok(hit.clone());
            }
        }
        None => {
            // The bare key is authoritative when present: it names the instance the bridge registered under the channel string, and account-less callers (approval notifications, owner notify, cron targets) depend on it even while sibling instances of the type exist (#8525 review).
            // An agent reply on a multi-instance daemon no longer reaches this path with an empty account, because the runtime's `channel_send` inherits the turn's own `sender_account_id` first.
            if let Some(hit) = adapters.get(channel) {
                return Ok(hit.clone());
            }
        }
    }

    let mut candidates: Vec<Arc<dyn ChannelAdapter>> = Vec::new();
    for entry in adapters.iter() {
        let adapter = entry.value();
        if librefang_channels::router::channel_type_to_str(&adapter.channel_type()) != channel {
            continue;
        }
        if let Some(aid) = account_id {
            if adapter.account_id() != Some(aid)
                && adapter.name() != aid
                && adapter.reported_account_id() != Some(aid)
            {
                continue;
            }
        }
        // One adapter is registered under both its bare and its qualified key, so identity — not name — is what distinguishes "seen twice" from "two instances that happen to share a name".
        if candidates.iter().any(|c| Arc::ptr_eq(c, adapter)) {
            continue;
        }
        candidates.push(Arc::clone(adapter));
    }

    if candidates.len() == 1 {
        return Ok(candidates.swap_remove(0));
    }
    Err(adapter_lookup_error(
        adapters,
        channel,
        account_id,
        candidates.len(),
    ))
}

/// Render the miss from [`resolve_channel_adapter`] as an operator-readable message.
///
/// The registered keys are **sorted** before rendering.
/// `DashMap` iteration order varies per process, and this list is the only place an operator sees how the daemon actually keyed its adapters — an unstable order made the #8055 reports hard to compare against each other.
fn adapter_lookup_error(
    adapters: &DashMap<String, Arc<dyn ChannelAdapter>>,
    channel: &str,
    account_id: Option<&str>,
    ambiguous: usize,
) -> String {
    let mut available: Vec<String> = adapters.iter().map(|e| e.key().clone()).collect();
    available.sort();
    if ambiguous > 1 {
        // Naming the account is already the caller's most specific option, so telling it to pass one is only useful when it did not.
        return match account_id {
            Some(aid) => format!(
                "Channel '{channel}' with account_id '{aid}' is ambiguous: {ambiguous} registered adapters of that channel type answer to that account, so routing could reach the wrong one. Address the instance by its registered name instead. Available: {available:?}"
            ),
            None => format!(
                "Channel '{channel}' is ambiguous: {ambiguous} registered adapters share that channel type, so routing by type alone could reach the wrong account. Name the instance directly, or pass the account_id of the instance to send through. Available: {available:?}"
            ),
        };
    }
    match account_id {
        Some(aid) => format!(
            "Channel '{channel}' with account_id '{aid}' not found. Available: {available:?}"
        ),
        None => format!("Channel '{channel}' not found. Available channels: {available:?}"),
    }
}

/// Resolve the `default_agent` name for a sidecar channel matching `channel`.
///
/// Matched in two passes, most specific first.
/// The first pass compares the entry's `name` — the identity `channel_send`
/// carries once a daemon runs several instances of one channel type, where a
/// type-only lookup is refused as ambiguous (#8526).
///
/// The second pass compares the entry's effective channel name — its
/// `channel_type`, falling back to `name` — mirroring how `channel_bridge`
/// derives the `ChannelType`, and takes the first matching entry that carries a
/// non-empty `default_agent`; deterministic because `sidecar_channels` is an
/// ordered `Vec`.
/// It runs when the first pass matched an instance that declares no
/// `default_agent`, and when the argument is a channel type rather than a name.
///
/// This is the *instance* lookup only. A caller that must reproduce inbound
/// dispatch's full chain still owes the system-default tier — the first sidecar
/// that declares an agent at all — which `resolve_channel_owner` adds.
/// The `channel_send` mirror introduced in #4824 routes through this lookup
/// post-sidecar-migration.
fn sidecar_default_agent<'a>(
    sidecar_channels: &'a [librefang_types::config::SidecarChannelConfig],
    channel: &str,
) -> Option<&'a str> {
    // An exact instance-name match wins over the by-type scan.
    //
    // On a daemon that runs several instances of one channel type, `channel_send`
    // must address the instance by name — a type-only lookup is refused as
    // ambiguous (#8526) — so `channel` here is the `[[sidecar_channels]] name`.
    // Matching by type alone therefore found no entry at all, and the mirror was
    // skipped silently (#8862). When the entry has no `channel_type`, `name` is
    // already the effective key and the first pass covers it.
    //
    // A matched instance that declares **no** `default_agent` yields `None` here.
    // The caller then asks the by-type pass, because that is where inbound lands
    // for the same config: an instance without an `agent` has no instance
    // default, so the router answers with the channel's system default — the
    // first sidecar of that type that declares one (#8862 review).
    let by_name = sidecar_channels.iter().find_map(|entry| {
        if entry.name == channel {
            entry.agent.as_deref().filter(|s| !s.is_empty())
        } else {
            None
        }
    });
    if by_name.is_some() {
        return by_name;
    }
    sidecar_channels.iter().find_map(|entry| {
        let entry_channel = entry.channel_type.as_deref().unwrap_or(entry.name.as_str());
        if entry_channel == channel {
            entry.agent.as_deref().filter(|s| !s.is_empty())
        } else {
            None
        }
    })
}

/// Wire shape of one roster row, as both roster reads hand it to the tool layer.
///
/// `source` rides along on every entry rather than only on the full listing: `channel_members` renders it so the model can see which people it may privately address, and a row that lost its classification in transit would read as addressable.
fn roster_member_json(member: librefang_memory::roster_store::RosterMember) -> serde_json::Value {
    serde_json::json!({
        "user_id": member.user_id,
        "display_name": member.display_name,
        "username": member.username,
        "source": member.source.as_str(),
    })
}

/// Decide the exact text an outbound send puts on the wire.
///
/// An adapter that declares [`ChannelAdapter::owns_formatting`] converts Markdown itself and must therefore receive raw Markdown — the same gate `librefang_channels::bridge::send_response` applies on the inbound reply path.
/// Formatting here as well converted `**bold**` into `<b>bold</b>`, and the Telegram sidecar then escaped the angle brackets on both of its send paths, so the recipient saw the markup as literal text; ordinary prose containing `<`, `>` or `&` was entity-escaped twice for the same reason.
///
/// For an adapter that does not own formatting, a per-channel `output_format` override wins (#6445), falling back to the channel default.
fn outbound_wire_text(adapter: &dyn ChannelAdapter, channel: &str, message: &str) -> String {
    if adapter.owns_formatting() {
        return message.to_string();
    }
    let format = adapter
        .channel_overrides()
        .and_then(|ov| ov.output_format)
        .unwrap_or_else(|| {
            librefang_channels::formatter::default_output_format_for_channel(channel)
        });
    librefang_channels::formatter::format_for_channel(message, format)
}

/// Resolve a `channel_send` target — a channel type or a sidecar instance name —
/// to the base channel type every other path derives session scope from.
///
/// Returns `None` when the target does not resolve to a single registered
/// adapter: an unknown name, a type shared by several instances on one daemon,
/// or a registry that has not been populated yet.
fn channel_scope_name_from(
    adapters: &DashMap<String, Arc<dyn ChannelAdapter>>,
    channel: &str,
) -> Option<String> {
    let adapter = resolve_channel_adapter(adapters, channel, None).ok()?;
    Some(librefang_channels::router::channel_type_to_str(&adapter.channel_type()).to_string())
}

#[async_trait::async_trait]
impl kernel_handle::ChannelSender for LibreFangKernel {
    async fn send_channel_message(
        &self,
        channel: &str,
        recipient: &str,
        message: &str,
        thread_id: Option<&str>,
        account_id: Option<&str>,
    ) -> Result<String, kernel_handle::KernelOpError> {
        // `self.config.load_full()` was previously read here for the
        // wecom-specific output-format override; removed in the
        // wecom-sidecar migration (the sidecar handles its own
        // formatting via `msgtype: "markdown"` frames).
        let adapter = resolve_channel_adapter(&self.mesh.channel_adapters, channel, account_id)?;

        let user = librefang_channels::types::ChannelUser {
            platform_id: recipient.to_string(),
            display_name: recipient.to_string(),
            librefang_user: None,
        };

        let formatted = outbound_wire_text(adapter.as_ref(), channel, message);

        let content = librefang_channels::types::ChannelContent::Text(formatted);

        if let Some(tid) = thread_id {
            adapter
                .send_in_thread(&user, content, tid)
                .await
                .map_err(|e| format!("Channel send failed: {e}"))?;
        } else {
            adapter
                .send(&user, content)
                .await
                .map_err(|e| format!("Channel send failed: {e}"))?;
        }

        Ok(format!("Message sent to {} via {}", recipient, channel))
    }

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
    ) -> Result<String, kernel_handle::KernelOpError> {
        let adapter = resolve_channel_adapter(&self.mesh.channel_adapters, channel, account_id)?;

        let user = librefang_channels::types::ChannelUser {
            platform_id: recipient.to_string(),
            display_name: recipient.to_string(),
            librefang_user: None,
        };

        let content = match media_type {
            "image" => librefang_channels::types::ChannelContent::Image {
                url: media_url.to_string(),
                caption: caption.map(|s| s.to_string()),
                mime_type: None,
            },
            "file" => librefang_channels::types::ChannelContent::File {
                url: media_url.to_string(),
                filename: filename.unwrap_or("file").to_string(),
            },
            _ => {
                return Err(kernel_handle::KernelOpError::InvalidInput(format!(
                    "media_type: Unsupported media type: '{media_type}'. Use 'image' or 'file'."
                )));
            }
        };

        if let Some(tid) = thread_id {
            adapter
                .send_in_thread(&user, content, tid)
                .await
                .map_err(|e| format!("Channel media send failed: {e}"))?;
        } else {
            adapter
                .send(&user, content)
                .await
                .map_err(|e| format!("Channel media send failed: {e}"))?;
        }

        Ok(format!(
            "{} sent to {} via {}",
            media_type, recipient, channel
        ))
    }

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
    ) -> Result<String, kernel_handle::KernelOpError> {
        let adapter = resolve_channel_adapter(&self.mesh.channel_adapters, channel, account_id)?;

        let user = librefang_channels::types::ChannelUser {
            platform_id: recipient.to_string(),
            display_name: recipient.to_string(),
            librefang_user: None,
        };

        // `ChannelContent::FileData` still carries `Vec<u8>` (changing it
        // is out of scope for #3553 — that's a follow-up that touches
        // every channel adapter). `Vec::from(Bytes)` is O(1) when the
        // Bytes uniquely owns its allocation, which is the common case
        // here (caller built it via `Bytes::from(vec)` straight from
        // `tokio::fs::read`).
        let content = librefang_channels::types::ChannelContent::FileData {
            data: Vec::from(data),
            filename: filename.to_string(),
            mime_type: mime_type.to_string(),
        };

        if let Some(tid) = thread_id {
            adapter
                .send_in_thread(&user, content, tid)
                .await
                .map_err(|e| format!("Channel file send failed: {e}"))?;
        } else {
            adapter
                .send(&user, content)
                .await
                .map_err(|e| format!("Channel file send failed: {e}"))?;
        }

        Ok(format!(
            "File '{}' sent to {} via {}",
            filename, recipient, channel
        ))
    }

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
    ) -> Result<(), kernel_handle::KernelOpError> {
        let adapter = resolve_channel_adapter(&self.mesh.channel_adapters, channel, account_id)?;

        let user = librefang_channels::types::ChannelUser {
            platform_id: recipient.to_string(),
            display_name: recipient.to_string(),
            librefang_user: None,
        };

        let content = librefang_channels::types::ChannelContent::Poll {
            question: question.to_string(),
            options: options.to_vec(),
            is_quiz,
            correct_option_id,
            explanation: explanation.map(|s| s.to_string()),
        };

        if let Some(tid) = thread_id {
            adapter
                .send_in_thread(&user, content, tid)
                .await
                .map_err(|e| format!("Channel poll send failed: {e}"))?;
        } else {
            adapter
                .send(&user, content)
                .await
                .map_err(|e| format!("Channel poll send failed: {e}"))?;
        }

        Ok(())
    }

    fn roster_upsert(
        &self,
        channel: &str,
        chat_id: &str,
        user_id: &str,
        display_name: &str,
        username: Option<&str>,
    ) -> Result<(), kernel_handle::KernelOpError> {
        self.memory
            .substrate
            .roster()
            .upsert(channel, chat_id, user_id, display_name, username)
    }

    fn roster_members(
        &self,
        channel: &str,
        chat_id: &str,
    ) -> Result<Vec<serde_json::Value>, kernel_handle::KernelOpError> {
        let members = self.memory.substrate.roster().members(channel, chat_id)?;
        Ok(members.into_iter().map(roster_member_json).collect())
    }

    fn roster_observed_members(
        &self,
        channel: &str,
        chat_id: &str,
    ) -> Result<Vec<serde_json::Value>, kernel_handle::KernelOpError> {
        let members = self
            .memory
            .substrate
            .roster()
            .observed_members(channel, chat_id)?;
        Ok(members.into_iter().map(roster_member_json).collect())
    }

    fn roster_remove_member(
        &self,
        channel: &str,
        chat_id: &str,
        user_id: &str,
    ) -> Result<(), kernel_handle::KernelOpError> {
        self.memory
            .substrate
            .roster()
            .remove_member(channel, chat_id, user_id)
    }

    fn channel_scope_name(&self, channel: &str) -> Option<String> {
        channel_scope_name_from(&self.mesh.channel_adapters, channel)
    }

    fn resolve_channel_owner(
        &self,
        channel: &str,
        chat_id: &str,
        account_id: Option<&str>,
    ) -> Option<librefang_types::agent::AgentId> {
        // Binding-first owner resolution (#4824 / #6022).
        //
        // The outbound `channel_send` mirror must land on the SAME agent that
        // owns the inbound conversation. When a `[[bindings]]` `peer_id` rule
        // routes a specific `(channel, chat_id)` to a non-default agent, the
        // inbound reply is delivered to the bound agent — so the mirror has to
        // resolve through the bindings too, not just the channel
        // `default_agent`. Matching purely on `default_agent` (the pre-fix
        // behaviour) wrote the mirror to the wrong session and the bound agent
        // never saw its own outbound context — the exact gap #4824 set out to
        // close.
        //
        // We reuse `BindingMatchRule::matches` — the same matcher the inbound
        // `MessageRouter` uses — so the two paths cannot drift. The outbound
        // direction knows the conversation (`chat_id`) and the bot account the
        // send is about to use; `guild_id` and `roles` stay unknown, matching the
        // inbound-for-outbound semantics already used by
        // `bound_recipients_for_agent`.
        //
        // We must NOT rely on the kernel binding store being
        // specificity-sorted: only the runtime `add_binding` path sorts
        // (`bindings_and_handle.rs`), while the config-boot store
        // (`MeshSubsystem::new`, populated from `config.bindings` in file
        // order) is left unsorted. The inbound `MessageRouter` keeps its own
        // separately-sorted copy (`router.rs::load_bindings`), so taking the
        // *first* match here would resolve the outbound mirror to a broad
        // binding declared earlier in config while the inbound reply routes to
        // a more-specific one — re-opening the exact cross-agent leak #6022 set
        // out to close. Select the highest-specificity match explicitly so the
        // result is independent of store order.
        //
        // Tie-break to mirror the inbound router exactly: `load_bindings`
        // (`router.rs`) does a *stable* descending sort by specificity and
        // takes the first match, so among bindings of equal specificity the
        // one declared earliest in config wins. We therefore fold with a
        // strict `>` (replace only on strictly-greater specificity), keeping
        // the first equal-specificity match — `max_by_key` would keep the
        // *last*, drifting from inbound on a tie.
        // Bindings are declared against the channel *type* — `channel = "telegram"`
        // — and may additionally pin the bot **account**. Inbound dispatch takes
        // that account from the sidecar's stamped `metadata["account_id"]`, which
        // is the sidecar's config `name` unless the adapter reports its own id
        // (`reported_account_id`, #8408 / #8418).
        // `channel_send` may arrive with a sidecar instance name instead (and on
        // a daemon running several instances of one type it must), so the target
        // is resolved through the adapter registry first, and the binding scan
        // then tries, in order: the account the send actually uses, the
        // instance's config name, and the reported alias.
        // Without that a name-addressed send matches no binding at all — or, for
        // an `account_id`-scoped binding, never matches one — and the mirror
        // resolves to the instance's `default_agent` instead, which is the
        // cross-agent gap #6022 closed (#8862).
        // Resolve the target exactly as the send does — with the account it is
        // about to use. `channel_send` inherits the turn's own account when the
        // model names none (#8525), so resolving the bare key here would pick
        // whichever instance happens to be registered under the channel string
        // and, with it, another agent's binding.
        let adapter =
            resolve_channel_adapter(&self.mesh.channel_adapters, channel, account_id).ok();
        let binding_channel = match &adapter {
            Some(adapter) => {
                librefang_channels::router::channel_type_to_str(&adapter.channel_type()).to_string()
            }
            None => channel.to_string(),
        };
        // The identities inbound dispatch can stamp: the account the send uses,
        // the instance's config `name` (#8408), and the transport-reported alias
        // (#8418). Tried in that order; the wildcard pass comes last.
        let mut accounts: Vec<Option<String>> = Vec::new();
        let mut push_account = |candidate: Option<String>| {
            if let Some(value) = candidate {
                if !accounts
                    .iter()
                    .any(|existing| existing.as_deref() == Some(&value))
                {
                    accounts.push(Some(value));
                }
            }
        };
        push_account(account_id.map(str::to_string));
        if let Some(adapter) = &adapter {
            push_account(Some(adapter.name().to_string()));
            push_account(adapter.reported_account_id().map(str::to_string));
        }
        accounts.push(None);

        let bound_agent = {
            let bindings = super::super::bindings_and_handle::lock_bindings(&self.mesh.bindings);
            let mut best: Option<&librefang_types::config::AgentBinding> = None;
            for account in accounts {
                for b in bindings.iter().filter(|b| {
                    b.match_rule
                        .matches(&binding_channel, account.as_deref(), chat_id, None, &[])
                }) {
                    if best
                        .is_none_or(|cur| b.match_rule.specificity() > cur.match_rule.specificity())
                    {
                        best = Some(b);
                    }
                }
                if best.is_some() {
                    break;
                }
            }
            best.map(|b| b.agent.clone())
        };
        if let Some(agent_name) = bound_agent {
            if let Some(entry) = self.agents.registry.find_by_name(&agent_name) {
                debug!(
                    channel,
                    chat_id,
                    agent = %agent_name,
                    agent_id = %entry.id,
                    "channel_send mirror: resolved owner via binding"
                );
                return Some(entry.id);
            }
            // A binding named an agent that is not currently registered; fall
            // through to the channel default rather than dropping the mirror.
            debug!(
                channel,
                chat_id,
                agent = %agent_name,
                "channel_send mirror: binding matched but agent not registered, falling back to channel default_agent"
            );
        }

        // Fallback: every channel runs as a sidecar; the `default_agent`
        // lookup is a single pass over `cfg.sidecar_channels`.
        // Ask about the instance the send actually leaves through, not about the
        // raw argument: a type-addressed send on a daemon that also has an
        // instance *named* like the type resolves — and is delivered — through
        // the account's instance (#8525), so the raw string would name the other
        // one and hand the mirror to its agent (or to nobody).
        let cfg = self.config.load_full();
        let fallback_channel = adapter
            .as_ref()
            .map(|adapter| adapter.name().to_string())
            .unwrap_or_else(|| channel.to_string());
        let fallback_agent = sidecar_default_agent(&cfg.sidecar_channels, &fallback_channel)
            .or_else(|| {
                // Only a registered instance can have an instance default to miss:
                // an unknown channel has no adapter, and inbound would never route
                // it, so the system default does not apply.
                adapter.as_ref()?;
                // An instance that declares no `agent` has no instance default, so
                // inbound answers that conversation with the **system** default.
                // That default is not per channel type: the bridge seeds it from
                // the first sidecar that declares an agent, whatever its type
                // (`channel_bridge.rs`), and the router falls straight to it.
                // Reproduce that rather than scanning by type — on a mixed-type
                // config the two differ, and the mirror must follow the agent that
                // actually answers the chat (#8862 review).
                cfg.sidecar_channels
                    .iter()
                    .filter_map(|entry| entry.agent.as_deref().filter(|agent| !agent.is_empty()))
                    .find(|agent| self.agents.registry.find_by_name(agent).is_some())
            });
        match fallback_agent {
            Some(agent_name) => {
                debug!(
                    channel,
                    chat_id,
                    agent_name = %agent_name,
                    "channel_send mirror: no binding matched, using channel default_agent"
                );
                self.agents.registry.find_by_name(agent_name).map(|e| e.id)
            }
            None => {
                debug!(
                    channel,
                    chat_id,
                    "channel_send mirror: no binding and no default_agent, owner unresolved"
                );
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        channel_scope_name_from, outbound_wire_text, resolve_channel_adapter, sidecar_default_agent,
    };
    use dashmap::DashMap;
    use librefang_channels::types::{
        ChannelAdapter, ChannelContent, ChannelMessage, ChannelType, ChannelUser,
    };
    use librefang_types::config::{ChannelOverrides, OutputFormat, SidecarChannelConfig};
    use std::pin::Pin;
    use std::sync::Arc;

    /// Build a `SidecarChannelConfig` from a minimal JSON shape — `name` and
    /// `command` are required; everything else (incl. the restart knobs) fills
    /// from serde defaults. `SidecarChannelConfig` derives no `Default`.
    fn sc(json: serde_json::Value) -> SidecarChannelConfig {
        serde_json::from_value(json).expect("valid SidecarChannelConfig")
    }

    /// #8862: a caller that names the instance must reach that instance's own
    /// `default_agent`, not the first sibling that shares its channel type.
    /// A named instance without a `default_agent` falls through to the type pass,
    /// which is where inbound's system default lands for the same config — the
    /// mirror has to follow the conversation, not go silent (#8862 review).
    #[test]
    fn sidecar_default_agent_prefers_an_exact_instance_name() {
        let chans = vec![
            sc(serde_json::json!({
                "name": "bot-a", "command": "python3", "channel_type": "telegram",
                "default_agent": "agent-a",
            })),
            sc(serde_json::json!({
                "name": "bot-b", "command": "python3", "channel_type": "telegram",
                "default_agent": "agent-b",
            })),
        ];
        assert_eq!(sidecar_default_agent(&chans, "bot-b"), Some("agent-b"));
        assert_eq!(sidecar_default_agent(&chans, "bot-a"), Some("agent-a"));
        // The type still resolves through the first matching entry.
        assert_eq!(sidecar_default_agent(&chans, "telegram"), Some("agent-a"));

        let chans = vec![
            sc(serde_json::json!({
                "name": "bot-a", "command": "python3", "channel_type": "telegram",
            })),
            sc(serde_json::json!({
                "name": "bot-b", "command": "python3", "channel_type": "telegram",
                "default_agent": "agent-b",
            })),
        ];
        // A name match without an agent yields `None`; the by-type fallback is the
        // caller's, because only it knows the instance's channel type.
        assert_eq!(sidecar_default_agent(&chans, "bot-a"), None);
        // With nobody declaring an agent, there is no owner at all.
        let chans = vec![sc(serde_json::json!({
            "name": "bot-a", "command": "python3", "channel_type": "telegram",
        }))];
        assert_eq!(sidecar_default_agent(&chans, "bot-a"), None);
    }

    /// #8862: the resolution that turns an instance name into the channel type
    /// every other path derives scope from.
    /// Nothing else exercises it against a real registry — the runtime mirror
    /// test substitutes the answer — so an inert implementation would leave the
    /// whole suite green.
    #[test]
    fn channel_scope_name_maps_an_instance_to_its_channel_type() {
        let adapters: DashMap<String, Arc<dyn ChannelAdapter>> = DashMap::new();
        for name in ["bot-a", "bot-b"] {
            let adapter: Arc<dyn ChannelAdapter> = Arc::new(AliasAdapter {
                name,
                account_id: Some(name),
                reported: Some(name),
            });
            register(&adapters, &adapter);
        }

        assert_eq!(
            channel_scope_name_from(&adapters, "bot-b").as_deref(),
            Some("telegram"),
            "an instance name resolves to its adapter's channel type"
        );
        assert_eq!(
            channel_scope_name_from(&adapters, "telegram"),
            None,
            "a type shared by two instances does not resolve to one of them"
        );
        assert_eq!(
            channel_scope_name_from(&adapters, "bot-missing"),
            None,
            "an unknown name resolves to nothing"
        );
    }

    #[test]
    fn sidecar_default_agent_matches_by_channel_type_then_name() {
        // `channel_type` is the effective channel key when present.
        let chans = vec![sc(serde_json::json!({
            "name": "my-slack",
            "command": "python3",
            "channel_type": "slack",
            "default_agent": "ops",
        }))];
        assert_eq!(sidecar_default_agent(&chans, "slack"), Some("ops"));
        // No entry for "discord" → None.
        assert_eq!(sidecar_default_agent(&chans, "discord"), None);

        // Falls back to `name` when `channel_type` is absent.
        let chans = vec![sc(serde_json::json!({
            "name": "telegram",
            "command": "python3",
            "default_agent": "tg-bot",
        }))];
        assert_eq!(sidecar_default_agent(&chans, "telegram"), Some("tg-bot"));
    }

    #[test]
    fn sidecar_default_agent_skips_entries_without_agent_and_is_first_match() {
        let chans = vec![
            // Matches the channel but carries no default_agent → skipped.
            sc(serde_json::json!({
                "name": "slack-a", "command": "python3", "channel_type": "slack",
            })),
            // First matching entry WITH an agent wins.
            sc(serde_json::json!({
                "name": "slack-b", "command": "python3", "channel_type": "slack",
                "default_agent": "first",
            })),
            sc(serde_json::json!({
                "name": "slack-c", "command": "python3", "channel_type": "slack",
                "default_agent": "second",
            })),
        ];
        assert_eq!(sidecar_default_agent(&chans, "slack"), Some("first"));

        // An empty default_agent string is treated as unset.
        let chans = vec![sc(serde_json::json!({
            "name": "slack", "command": "python3", "channel_type": "slack",
            "default_agent": "",
        }))];
        assert_eq!(sidecar_default_agent(&chans, "slack"), None);
    }

    /// Minimal adapter fake: only the formatting-relevant methods carry behaviour.
    struct FormattingAdapter {
        owns_formatting: bool,
        overrides: Option<ChannelOverrides>,
    }

    #[async_trait::async_trait]
    impl ChannelAdapter for FormattingAdapter {
        fn name(&self) -> &str {
            "telegram"
        }

        fn channel_type(&self) -> ChannelType {
            ChannelType::Telegram
        }

        async fn start(
            &self,
        ) -> Result<
            Pin<Box<dyn futures::Stream<Item = ChannelMessage> + Send>>,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            Ok(Box::pin(futures::stream::empty()))
        }

        async fn send(
            &self,
            _user: &ChannelUser,
            _content: ChannelContent,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            Ok(())
        }

        async fn stop(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            Ok(())
        }

        fn owns_formatting(&self) -> bool {
            self.owns_formatting
        }

        fn channel_overrides(&self) -> Option<ChannelOverrides> {
            self.overrides.clone()
        }
    }

    /// A sidecar declares `owns_formatting()`, so an agent-initiated send must
    /// hand it raw Markdown. Formatting it here too produced `<b>bold</b>` on
    /// the wire, which the Telegram sidecar escaped again — the recipient saw
    /// the tags as text — and entity-escaped ordinary `<` / `>` / `&` twice.
    #[test]
    fn outbound_send_leaves_formatting_to_an_adapter_that_owns_it() {
        let adapter = FormattingAdapter {
            owns_formatting: true,
            overrides: None,
        };
        assert_eq!(
            outbound_wire_text(&adapter, "telegram", "**bold** and 5 < 6 && a > b"),
            "**bold** and 5 < 6 && a > b",
        );

        // An explicit per-sidecar `output_format` does not override the
        // adapter's own claim on formatting either — the second pass is what
        // corrupts the text, whichever side chose the format.
        let adapter = FormattingAdapter {
            owns_formatting: true,
            overrides: Some(ChannelOverrides {
                output_format: Some(OutputFormat::TelegramHtml),
                ..Default::default()
            }),
        };
        assert_eq!(
            outbound_wire_text(&adapter, "telegram", "**bold**"),
            "**bold**",
        );
    }

    /// An adapter that does not own formatting still gets the channel default,
    /// and a per-channel `output_format` override still wins over it (#6445).
    #[test]
    fn outbound_send_still_formats_for_an_adapter_that_does_not_own_it() {
        let adapter = FormattingAdapter {
            owns_formatting: false,
            overrides: None,
        };
        assert_eq!(
            outbound_wire_text(&adapter, "telegram", "**bold**"),
            "<b>bold</b>",
        );

        let adapter = FormattingAdapter {
            owns_formatting: false,
            overrides: Some(ChannelOverrides {
                output_format: Some(OutputFormat::PlainText),
                ..Default::default()
            }),
        };
        assert_eq!(outbound_wire_text(&adapter, "telegram", "**bold**"), "bold");
    }

    /// Adapter fake for `resolve_channel_adapter`: the three identities are
    /// independent, so a test can give the transport-reported alias a value
    /// (`"ready-acct"`) the config name never has.
    struct AliasAdapter {
        name: &'static str,
        account_id: Option<&'static str>,
        reported: Option<&'static str>,
    }

    #[async_trait::async_trait]
    impl ChannelAdapter for AliasAdapter {
        fn name(&self) -> &str {
            self.name
        }

        fn channel_type(&self) -> ChannelType {
            ChannelType::Telegram
        }

        async fn start(
            &self,
        ) -> Result<
            Pin<Box<dyn futures::Stream<Item = ChannelMessage> + Send>>,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            Ok(Box::pin(futures::stream::empty()))
        }

        async fn send(
            &self,
            _user: &ChannelUser,
            _content: ChannelContent,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            Ok(())
        }

        async fn stop(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            Ok(())
        }

        fn account_id(&self) -> Option<&str> {
            self.account_id
        }

        fn reported_account_id(&self) -> Option<&str> {
            self.reported
        }
    }

    /// The registry exactly as the bridge writes it: the instance name and the
    /// name-qualified key, both sourced from the config name — never from the
    /// `ready` value (#5955 / #8408).
    fn register(
        adapters: &DashMap<String, Arc<dyn ChannelAdapter>>,
        adapter: &Arc<dyn ChannelAdapter>,
    ) {
        let name = adapter.name().to_string();
        adapters.insert(name.clone(), adapter.clone());
        adapters.insert(format!("{name}:{name}"), adapter.clone());
    }

    /// A sidecar's `ready` account id is a resolution alias, not a routing
    /// identity: a `channel_send` / `channel_dm` auto-filled from the inbound
    /// `metadata["account_id"]` must still find its instance after
    /// `account_id()` moved to the config name (#8408 review).
    #[test]
    fn resolve_channel_adapter_matches_the_reported_account_alias() {
        let adapters: DashMap<String, Arc<dyn ChannelAdapter>> = DashMap::new();
        let adapter: Arc<dyn ChannelAdapter> = Arc::new(AliasAdapter {
            name: "bot-a",
            account_id: Some("bot-a"),
            reported: Some("ready-acct"),
        });
        register(&adapters, &adapter);

        // The id the adapter reports in `ready` and stamps into its messages'
        // metadata resolves to its own instance, even though no key and no
        // `account_id()` / `name()` carries it.
        let hit = resolve_channel_adapter(&adapters, "telegram", Some("ready-acct"))
            .expect("the reported account id must resolve to its own instance");
        assert!(Arc::ptr_eq(&hit, &adapter));

        // The routing identities keep resolving unchanged.
        let by_name = resolve_channel_adapter(&adapters, "telegram", Some("bot-a"))
            .expect("the config name must keep resolving");
        assert!(Arc::ptr_eq(&by_name, &adapter));
        let bare = resolve_channel_adapter(&adapters, "telegram", None)
            .expect("the sole adapter of the type must keep resolving without an account");
        assert!(Arc::ptr_eq(&bare, &adapter));
    }

    /// The alias is a match, not a wildcard: an account id no identity carries
    /// still fails, and the error keeps naming the miss.
    #[test]
    fn resolve_channel_adapter_still_rejects_an_unknown_account() {
        let adapters: DashMap<String, Arc<dyn ChannelAdapter>> = DashMap::new();
        let adapter: Arc<dyn ChannelAdapter> = Arc::new(AliasAdapter {
            name: "bot-a",
            account_id: Some("bot-a"),
            reported: Some("ready-acct"),
        });
        register(&adapters, &adapter);

        let err = match resolve_channel_adapter(&adapters, "telegram", Some("other-acct")) {
            Ok(_) => panic!("an unknown account id must not resolve"),
            Err(e) => e,
        };
        assert!(
            err.contains("not found"),
            "the miss must stay operator-readable, got: {err}"
        );
    }

    /// An alias that collides with another instance's routing name is two
    /// candidates, not a pick: ambiguity stays an error so a send cannot land
    /// in the wrong tenant.
    #[test]
    fn resolve_channel_adapter_treats_an_alias_collision_as_ambiguous() {
        let adapters: DashMap<String, Arc<dyn ChannelAdapter>> = DashMap::new();
        let aliased: Arc<dyn ChannelAdapter> = Arc::new(AliasAdapter {
            name: "bot-a",
            account_id: Some("bot-a"),
            reported: Some("shared-id"),
        });
        register(&adapters, &aliased);
        let named: Arc<dyn ChannelAdapter> = Arc::new(AliasAdapter {
            name: "shared-id",
            account_id: Some("shared-id"),
            reported: None,
        });
        register(&adapters, &named);

        let err = match resolve_channel_adapter(&adapters, "telegram", Some("shared-id")) {
            Ok(_) => panic!("an id carried by two instances must stay ambiguous"),
            Err(e) => e,
        };
        assert!(
            err.contains("ambiguous"),
            "the collision must surface as ambiguity, got: {err}"
        );
    }
}
