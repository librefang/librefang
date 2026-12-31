//! All configuration struct and enum type definitions, including Default impls and associated helper functions.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use super::DEFAULT_API_LISTEN;

/// Hard ceiling on messages persisted per session, enforced by
/// `librefang_memory::session::SessionStore::save_session` before the
/// blob is written to SQLite (#5121 / #5138).
///
/// This is the single source of truth shared between the substrate (which
/// enforces it) and config validation (which warns when an operator's
/// `cron_session_max_messages` exceeds it, since the substrate will
/// silently truncate beyond this point regardless of the cron cap). 2000
/// keeps a worst-case session blob at roughly ~2 MB while leaving room
/// for unusually long cron-driven sessions.
pub const MAX_PERSISTED_SESSION_MESSAGES: usize = 2000;

/// DM (direct message) policy for a channel.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DmPolicy {
    /// Respond to all DMs.
    #[default]
    Respond,
    /// Only respond to DMs from allowed users.
    AllowedOnly,
    /// Ignore all DMs.
    Ignore,
}

/// Group message policy for a channel.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum GroupPolicy {
    /// Respond to all group messages.
    All,
    /// Only respond when mentioned (@bot).
    #[default]
    MentionOnly,
    /// Only respond to slash commands.
    CommandsOnly,
    /// Ignore all group messages.
    Ignore,
}

/// Prefix style applied to outbound agent messages on a channel.
///
/// When enabled, the channel bridge wraps the responding agent's reply with
/// its name so end-users can tell which agent authored the message when
/// multiple agents share the same channel. Default is `Off` to preserve
/// existing behavior.
///
/// Platform-native identity (e.g. Slack per-message bot username override,
/// Discord embed author field) is intentionally out of scope here.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PrefixStyle {
    /// No prefix — byte-identical to pre-feature behavior.
    #[default]
    Off,
    /// Plain bracketed name: `[agent-name] text`.
    Bracket,
    /// Bold bracketed name via markdown: `**[agent-name]** text`.
    /// Renders bold on platforms that support markdown (Discord, Telegram
    /// markdown mode, Slack mrkdwn treats it as bold too).
    BoldBracket,
}

/// Output format hint for channel-specific message formatting.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    /// Standard Markdown (default).
    #[default]
    Markdown,
    /// Telegram HTML subset.
    TelegramHtml,
    /// Slack mrkdwn format.
    SlackMrkdwn,
    /// Plain text (no formatting).
    PlainText,
}

/// Auto-routing strategy for a channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutoRouteStrategy {
    /// Disable auto-routing entirely (default). Channel messages always go to
    /// the configured agent without keyword/semantic classification.
    #[default]
    Off,
    /// Only route if the cache already has an entry; never trigger LLM
    /// classification on the first message.
    ExplicitOnly,
    /// Use the cached route for up to `auto_route_ttl_minutes`; re-classify
    /// via LLM once the TTL expires.
    StickyTtl,
    /// Use a cheap metadata heuristic to decide whether the cached route is
    /// still valid; fall back to full LLM classification after
    /// `auto_route_divergence_count` consecutive mismatches.
    StickyHeuristic,
}

/// Per-channel behavior overrides.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ChannelOverrides {
    /// Model override (uses agent's default if None).
    #[serde(default)]
    pub model: Option<String>,
    /// System prompt override.
    #[serde(default)]
    pub system_prompt: Option<String>,
    /// DM policy.
    /// `None` means no DM gating is configured — DMs flow, matching the historical behaviour when the whole `ChannelOverrides` was absent.
    /// This must stay distinct from `Some(DmPolicy::Respond)` so that setting an unrelated field (e.g. `threading`) does not silently materialize a DM policy the operator never wrote (#6445).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dm_policy: Option<DmPolicy>,
    /// Group message policy.
    /// `None` means no group gating is configured — every group message is processed, matching the historical behaviour when the whole `ChannelOverrides` was absent.
    /// This must stay distinct from `Some(GroupPolicy::MentionOnly)` (the enum default): before #6445, writing any single override field silently flipped an unset group policy to `MentionOnly` and dropped all non-mention group traffic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_policy: Option<GroupPolicy>,
    /// Extra `regex`-crate patterns (full syntax, not globs) that widen the mention gate in group chats — a message matching any of them wakes the agent as if it had been @mentioned.
    /// As a *gate* these are consulted only under mention-only semantics: an explicit `group_policy = "mention_only"`, or an unset `group_policy` together with a non-empty list here (setting patterns is itself a gating decision, so it resolves to mention-only).
    /// Under `commands_only` / `ignore` the policy decides on its own and the list is not read at all.
    /// `all` is the exception, and it is not a gating one: with `reply_precheck = true` the list is handed to the reply-intent classifier as the bot's aliases and interpolated into its prompt, so the patterns still shape whether the bot answers even though they gate nothing.
    /// A pattern broken by the escaping trap below therefore degrades the classifier's alias list too, not just the mention gate.
    /// Prefer a TOML **literal** (single-quoted) string: `group_trigger_patterns = ['(?i)\bvivi\b']`.
    /// In a TOML *basic* (double-quoted) string `\b` is the backspace escape, so `"(?i)\bvivi\b"` silently becomes `(?i)<U+0008>vivi<U+0008>` — which the regex crate accepts as a literal, so it compiles without error and then never matches anything (#6732).
    /// The double-quoted form needs every backslash doubled: `"(?i)\\bvivi\\b"`.
    /// A pattern that is unparseable, or that contains a control character from a mis-read escape, is reported with a `WARN` naming the agent when its manifest is accepted; it never blocks the spawn.
    #[serde(default)]
    pub group_trigger_patterns: Vec<String>,
    /// Enable LLM-based reply-intent precheck for group messages.
    /// When true and the group is processed unconditionally — an explicit `group_policy = "all"`, or an unset `group_policy` with no `group_trigger_patterns` (the #6445 "process all" default) — a lightweight classifier decides whether to reply before running the full agent loop.
    /// Has no effect under mention-only / commands-only / ignore gating, where the policy itself already filters group traffic.
    #[serde(default)]
    pub reply_precheck: bool,
    /// Model override for the reply precheck classifier (default: agent's model).
    #[serde(default)]
    pub reply_precheck_model: Option<String>,
    /// Global rate limit for this channel (messages per minute, 0 = unlimited).
    #[serde(default)]
    pub rate_limit_per_minute: u32,
    /// Per-user rate limit (messages per minute, 0 = unlimited).
    #[serde(default)]
    pub rate_limit_per_user: u32,
    /// Enable thread replies.
    #[serde(default)]
    pub threading: bool,
    /// Output format override.
    #[serde(default)]
    pub output_format: Option<OutputFormat>,
    /// Usage footer mode override.
    #[serde(default)]
    pub usage_footer: Option<UsageFooterMode>,
    /// Typing indicator mode override.
    #[serde(default)]
    pub typing_mode: Option<TypingMode>,
    /// Message debounce window in milliseconds. Default: 0 (disabled).
    #[serde(default)]
    pub message_debounce_ms: u64,
    /// Maximum time to buffer messages before forcing a dispatch. Default: 30000ms.
    #[serde(default = "default_message_debounce_max_ms")]
    pub message_debounce_max_ms: u64,
    /// Maximum number of messages to buffer per sender before forcing dispatch. Default: 64.
    #[serde(default = "default_message_debounce_max_buffer")]
    pub message_debounce_max_buffer: usize,
    /// Remove the reaction emoji on task completion instead of showing a
    /// "done" reaction.  When `true`, the bot clears all its reactions once
    /// the response is delivered, keeping the chat cleaner.  Default: `false`
    /// (show the done reaction for backward compatibility).
    #[serde(default)]
    pub clear_done_reaction: bool,
    /// When `true`, all built-in slash commands (`/agent`, `/new`, `/help`, …)
    /// are disabled on this channel and any leading-slash text is forwarded
    /// to the agent as normal message content. Use this for public-facing
    /// bots where end users must not be able to switch agents or reset
    /// sessions. Takes precedence over `allowed_commands` / `blocked_commands`.
    #[serde(default)]
    pub disable_commands: bool,
    /// Whitelist of built-in command names (without the leading `/`) that
    /// are allowed on this channel. When non-empty, any command outside this
    /// list is treated as normal text and forwarded to the agent. Leave
    /// empty to fall back to `blocked_commands`.
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    /// Blacklist of built-in command names (without the leading `/`) that
    /// are blocked on this channel. Applied only when `allowed_commands` is
    /// empty. Blocked commands are treated as normal text and forwarded to
    /// the agent.
    #[serde(default)]
    pub blocked_commands: Vec<String>,
    /// Auto-routing strategy for this channel. Defaults to `off` (no routing).
    #[serde(default)]
    pub auto_route: AutoRouteStrategy,
    /// How long (in minutes) a cached route stays valid for `sticky_ttl` strategy.
    #[serde(default = "default_auto_route_ttl")]
    pub auto_route_ttl_minutes: u32,
    /// Minimum heuristic confidence score (0–10) before a route is cached for
    /// `sticky_heuristic` strategy.
    #[serde(default = "default_auto_route_confidence")]
    pub auto_route_confidence_threshold: u32,
    /// Extra score added to the cached route in `sticky_heuristic` to prefer
    /// stability over churn.
    #[serde(default = "default_auto_route_bonus")]
    pub auto_route_sticky_bonus: u32,
    /// How many consecutive heuristic mismatches trigger a full LLM
    /// re-classification in `sticky_heuristic` mode.
    #[serde(default = "default_auto_route_divergence")]
    pub auto_route_divergence_count: u32,
    /// Prefix outbound messages with the responding agent's name.
    ///
    /// Defaults to `PrefixStyle::Off` so enabling this feature is opt-in per
    /// channel and existing configs keep their current output byte-for-byte.
    #[serde(default)]
    pub prefix_agent_name: PrefixStyle,
    /// Whether thread-ownership claiming applies to this channel. When set
    /// to `false`, every routed agent dispatches even if another agent
    /// already replied in the same thread — useful for "broadcast" channels
    /// where multiple agents are intended to chime in together. Default
    /// `true`: a single agent owns each `(channel, thread)` for the
    /// configured TTL (and an explicit @-mention re-claims for the new
    /// agent). DMs always bypass the registry. See #3334.
    #[serde(default = "default_thread_ownership_enabled")]
    pub thread_ownership_enabled: bool,
    /// How long (in seconds) a conversation-ownership claim stays valid before
    /// the next agent may take over a thread. Overrides the registry default
    /// for this channel only. A value of `0` is clamped up to one second by
    /// the registry. Default `600` (#5323). The refresh-on-holder and
    /// re-claim-on-@-mention semantics from #3334 are unchanged.
    #[serde(default = "default_conversation_ownership_ttl_seconds")]
    pub conversation_ownership_ttl_seconds: u64,
    /// When `true`, direct messages also participate in the conversation
    /// ownership registry (keyed per peer), so a DM that rotates agents after
    /// the TTL is held stable. Default `false`: DMs bypass the registry, the
    /// historical behaviour (#3334).
    #[serde(default)]
    pub conversation_ownership_include_dms: bool,
}

fn default_thread_ownership_enabled() -> bool {
    true
}

fn default_conversation_ownership_ttl_seconds() -> u64 {
    600
}

impl Default for ChannelOverrides {
    fn default() -> Self {
        Self {
            model: None,
            system_prompt: None,
            dm_policy: None,
            group_policy: None,
            group_trigger_patterns: Vec::new(),
            reply_precheck: false,
            reply_precheck_model: None,
            rate_limit_per_minute: 0,
            rate_limit_per_user: 0,
            threading: false,
            output_format: None,
            usage_footer: None,
            typing_mode: None,
            message_debounce_ms: 0,
            message_debounce_max_ms: 30000,
            message_debounce_max_buffer: 64,
            clear_done_reaction: false,
            disable_commands: false,
            allowed_commands: Vec::new(),
            blocked_commands: Vec::new(),
            auto_route: AutoRouteStrategy::Off,
            auto_route_ttl_minutes: default_auto_route_ttl(),
            auto_route_confidence_threshold: default_auto_route_confidence(),
            auto_route_sticky_bonus: default_auto_route_bonus(),
            auto_route_divergence_count: default_auto_route_divergence(),
            prefix_agent_name: PrefixStyle::Off,
            thread_ownership_enabled: true,
            conversation_ownership_ttl_seconds: default_conversation_ownership_ttl_seconds(),
            conversation_ownership_include_dms: false,
        }
    }
}

fn default_message_debounce_max_ms() -> u64 {
    30000
}

fn default_message_debounce_max_buffer() -> usize {
    64
}

fn default_auto_route_ttl() -> u32 {
    30
}

fn default_auto_route_confidence() -> u32 {
    6
}

fn default_auto_route_bonus() -> u32 {
    4
}

fn default_auto_route_divergence() -> u32 {
    2
}

/// Controls what usage info appears in response footers.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum UsageFooterMode {
    /// Don't show usage info.
    Off,
    /// Show token counts only.
    Tokens,
    /// Show estimated cost only.
    Cost,
    /// Show tokens + cost (default).
    #[default]
    Full,
}

/// Kernel operating mode.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum KernelMode {
    /// Conservative mode — no auto-updates, pinned models, stability-first.
    Stable,
    /// Default balanced mode.
    #[default]
    Default,
    /// Developer mode — experimental features enabled.
    Dev,
}

/// CLI update channel (like Apple software update channels).
///
/// Controls which GitHub releases are considered for `librefang update`:
/// - **Stable**: only non-prerelease tags (default).
/// - **Beta**: stable + beta tags (excludes `-rc`).
/// - **Rc**: all tags including release candidates.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
    Rc,
}

impl std::fmt::Display for UpdateChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stable => write!(f, "stable"),
            Self::Beta => write!(f, "beta"),
            Self::Rc => write!(f, "rc"),
        }
    }
}

impl std::str::FromStr for UpdateChannel {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "stable" => Ok(Self::Stable),
            "beta" => Ok(Self::Beta),
            "rc" => Ok(Self::Rc),
            _ => Err(format!(
                "unknown update channel: {s} (expected: stable, beta, rc)"
            )),
        }
    }
}

/// User configuration for RBAC multi-user support.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct UserConfig {
    /// User display name.
    pub name: String,
    /// User role (owner, admin, user, viewer).
    #[serde(default = "default_role")]
    pub role: String,
    /// Channel bindings: maps channel platform IDs to this user.
    /// e.g., {"telegram": "123456", "discord": "987654"}
    #[serde(default)]
    pub channel_bindings: HashMap<String, String>,
    /// Optional API key hash for API authentication.
    #[serde(default)]
    pub api_key_hash: Option<String>,
    /// RBAC M5: per-user spend caps. `None` means "no per-user cap" — the
    /// user is still bounded by global / per-agent / per-provider budgets.
    /// See [`UserBudgetConfig`] for the supported windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<UserBudgetConfig>,
    /// Per-user tool allow/deny lists. Layered ON TOP of the per-agent
    /// `ToolPolicy` and any channel rules in `ApprovalPolicy`.
    /// `None` means "no per-user policy — defer to other layers".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_policy: Option<crate::user_policy::UserToolPolicy>,
    /// Bulk allow/deny by `ToolGroup` category (groups are declared in
    /// `KernelConfig.tool_policy.groups`). Lets admins say
    /// `denied_groups = ["dangerous"]` without listing each tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_categories: Option<crate::user_policy::UserToolCategories>,
    /// Memory namespace ACL — controls reads/writes to memory scopes
    /// (`proactive`, `kv:*`, etc.) and PII redaction. `None` means
    /// "use the role default ACL".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_access: Option<crate::user_policy::UserMemoryAccess>,
    /// Per-channel tool overrides for THIS user. Keyed by channel adapter
    /// name (e.g. `"telegram"`, `"discord"`). Layers on top of the global
    /// `ApprovalPolicy.channel_rules` — both must agree to allow.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub channel_tool_rules: HashMap<String, crate::user_policy::ChannelToolPolicy>,
    /// A short glyph the operator picked to stand for this user in the dashboard (#8339).
    ///
    /// Free-form text rather than an enum or a validated emoji table: the set of glyphs a person may want is not something this daemon should have an opinion about, and the value only ever reaches a DOM text node.
    /// The write path bounds its length and refuses control characters — the two properties that matter for a value that is stored in `config.toml` and rendered — and nothing else.
    ///
    /// `None` (or an absent key) means "no glyph chosen", which the dashboard renders as the user's initial.
    /// The avatar *image* deliberately does not live here: it is a file on disk, and whether one exists is answered by probing the directory rather than by a second copy of the answer that can fall out of step with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
}

/// Longest emoji accepted, in `char`s.
///
/// A single glyph is one `char` for the common case and several for the ones built by joining or by a variation selector — `👨‍👩‍👧‍👦` is seven code points, `🏳️‍🌈` is six — so the ceiling is set to clear the widest sequence a picker emits with room to spare, and to stay far below the point where the value stops being a glyph and becomes a string someone is smuggling into `config.toml`.
pub const MAX_EMOJI_CHARS: usize = 32;

/// Normalize a user's identity emoji, or say why it was refused (#8339).
///
/// Lives beside the field it constrains rather than in the API crate, because a value reaches [`UserConfig::emoji`] two ways — `PATCH /api/users/{name}/identity`, and an operator editing `config.toml` — and only the first had a check.
/// `validate_config_for_reload` in the kernel calls this for every row, so a hand-edited file is *reported* as soon as anything reloads it or writes it back through the API, and the two paths cannot drift apart because there is one implementation.
///
/// Neither hand-edit door refuses the value (#8339 review follow-up).
/// A hand-edit that is only ever *loaded*, by `load_config` at boot, is not checked because refusing to start the daemon over a long glyph is a worse outcome than rendering one.
/// A hand-edit that is rewritten through the API is checked but not refused, because a pre-existing value failing that check blocked every unrelated config write until the file was fixed by hand; the write path that actually owns the field still bounds it before persisting, and an unbounded glyph is stored in a file operators read and rendered into a DOM text node, not interpreted.
///
/// `None` and an empty-or-whitespace string both mean "clear the stored emoji".
///
/// Nothing here checks that the value *is* an emoji, and that is deliberate: deciding "is this a glyph" needs an emoji table that would go stale against Unicode, and the properties that actually matter for a value stored in `config.toml` and rendered into a DOM text node are its length and the absence of control or invisible/bidi formatting characters.
/// A `Z` is therefore accepted as an emoji. It renders as a `Z`.
pub fn validate_emoji(emoji: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = emoji else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let len = trimmed.chars().count();
    if len > MAX_EMOJI_CHARS {
        return Err(format!(
            "emoji must be at most {MAX_EMOJI_CHARS} characters; this one is {len}"
        ));
    }
    if trimmed.chars().any(|c| {
        c.is_control()
            || crate::text::INJECTION_SIGNAL_CHARS.contains(&c)
            || ('\u{E0000}'..='\u{E007F}').contains(&c)
    }) {
        return Err(
            "emoji must not contain control or invisible/bidi formatting characters".to_string(),
        );
    }
    Ok(Some(trimmed.to_string()))
}

#[cfg(test)]
mod validate_emoji_tests {
    use super::validate_emoji;

    #[test]
    fn refuses_invisible_and_bidi_formatting_characters() {
        // U+202E (right-to-left override) reverses everything rendered after it
        // in the row; U+200B is an invisible padding character; U+2066 opens a
        // bidi isolate. None is `char::is_control`, so the old check let them
        // through.
        for bad in ["\u{202E}\u{200B}", "\u{200B}\u{200B}", "a\u{2066}b"] {
            assert!(
                validate_emoji(Some(bad)).is_err(),
                "{bad:?} must be refused as an invisible/bidi format character"
            );
        }
    }

    #[test]
    fn refuses_the_tag_block() {
        // U+E0000-U+E007F is a coordinated smuggling channel; the filename
        // guard already refuses it, and the emoji is written into config.toml
        // and rendered into the DOM.
        assert!(validate_emoji(Some("\u{E0041}\u{E0042}")).is_err());
    }

    #[test]
    fn accepts_the_emoji_sequence_chars_the_set_excludes() {
        // A family emoji joins four people with U+200D, and U+FE0F requests
        // emoji presentation; both are legitimate in an emoji and must not be
        // caught by the invisible-character check.
        assert_eq!(
            validate_emoji(Some("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"))
                .expect("a ZWJ family emoji is a valid emoji"),
            Some("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}".to_string())
        );
        assert!(validate_emoji(Some("\u{2764}\u{FE0F}")).is_ok());
    }

    #[test]
    fn clears_empty_and_keeps_ordinary_glyphs() {
        assert_eq!(validate_emoji(None).expect("none is not an error"), None);
        assert_eq!(validate_emoji(Some("   ")).expect("blank clears"), None);
        assert_eq!(
            validate_emoji(Some(" Z ")).expect("an ordinary glyph is accepted"),
            Some("Z".to_string())
        );
    }
}

fn default_role() -> String {
    "user".to_string()
}

/// A named collection of users, declared as `[[groups]]` in `config.toml`.
///
/// A group exists so a permission or an ownership decision can name a team instead of a person.
/// The support rota, the on-call shift, the project team and the department all outlive the individuals filling them, and every one of them is currently expressible only by enumerating names (#7745).
///
/// # Membership is flat — groups do not nest
///
/// This is a deliberate decision, not an omission.
/// A `GroupConfig` has `members` (user names) and no parent or child pointer, so the set of principals a group denotes is exactly its `members` list and resolving it is a single lookup that cannot cycle, cannot fan out, and cannot change cost as the deployment grows.
/// Nesting would buy expressiveness that the two consumers of this type do not ask for: #7744 needs `Principal::Group(name)` to answer "does this user belong", and #7746 maps an external identity provider's group claim onto a local group — and every IdP hands us the *flattened* effective membership on each login precisely because it has already resolved its own hierarchy.
/// Re-deriving a hierarchy locally from flattened claims would be guesswork, and maintaining a second one by hand would drift from the IdP's.
/// The cost of the decision is that an operator who wants `platform-oncall ⊂ platform` lists the members in both groups, or grants both groups the same entry in `roles`; the benefit is that membership resolution stays O(members), is trivially deterministic, and has no cycle-detection code to get wrong.
/// If a deployment ever produces a concrete case that flat membership cannot express, adding a `parent` field is a backwards-compatible change — a group that names no parent behaves exactly as it does today.
///
/// # Relationship to roles
///
/// `roles` is not a new vocabulary.
/// It holds the same role strings that [`BindingContext::roles`](../../librefang_channels/router/struct.BindingContext.html) already carries through channel-binding resolution and that [`ChannelRoleMapping`] already produces from platform-native roles, so a group can confer a role on its members without a third parallel notion of identity growing beside the two that exist.
/// [`KernelConfig::roles_for_user`] is the resolver: it returns each group the user belongs to *by name* plus every string in that group's `roles`, so a binding rule can gate on the group directly (`roles = ["oncall"]` matches membership in the `oncall` group) without the operator restating the group name inside its own `roles` list.
///
/// # Dangling members are tolerated
///
/// A name in `members` need not resolve to a `[[users]]` entry.
/// #7746 syncs membership from an IdP on every login, and the claim can name a person before that person has ever authenticated here and therefore before any local user row exists; rejecting the write would make the group the thing that has to be repaired by hand, which is the failure mode groups exist to remove.
/// Deleting a user does strip that name from every group it appears in, so a *removed* member never lingers — the tolerance is for names that have not arrived yet, not for names that have left.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct GroupConfig {
    /// Group name. Unique across `[[groups]]`, and the string a
    /// `Principal::Group` / a binding `match_rule.roles` entry names.
    pub name: String,
    /// Free-text description of what the group is for. Operator-facing
    /// only; nothing branches on it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// User names belonging to this group. Stored sorted and de-duplicated
    /// so the on-disk `config.toml` and every prompt-facing stringification
    /// are byte-identical across writes (#3298).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
    /// Role strings conferred on every member, in the same vocabulary as
    /// [`ChannelRoleMapping`] and `BindingContext.roles`. Stored sorted and
    /// de-duplicated for the same determinism reason as `members`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
}

impl GroupConfig {
    /// True when `user` is a member of this group. Case-sensitive, matching
    /// how `UserConfig.name` is compared everywhere else in the codebase.
    pub fn has_member(&self, user: &str) -> bool {
        self.members.iter().any(|m| m == user)
    }
}

impl Default for UserConfig {
    fn default() -> Self {
        // Mirrors the per-field `#[serde(default)]` attributes above so a
        // hand-built `UserConfig::default()` matches what
        // `serde::from_str("name = \"x\"")` would produce. Tests use
        // `UserConfig { name: ..., role: ..., api_key_hash: ...,
        // ..Default::default() }` to avoid restating every optional
        // RBAC field at every fixture site.
        Self {
            name: String::new(),
            role: default_role(),
            channel_bindings: HashMap::new(),
            api_key_hash: None,
            budget: None,
            tool_policy: None,
            tool_categories: None,
            memory_access: None,
            channel_tool_rules: HashMap::new(),
            emoji: None,
        }
    }
}

/// RBAC M5: per-user spending budget.
///
/// Mirrors the global [`BudgetConfig`] window structure (hourly / daily /
/// monthly) so the same cost-attribution pipeline can enforce both. Set
/// any limit to `0.0` for "unlimited on that window". `alert_threshold`
/// is the fraction of any limit at which the metering layer should emit
/// a `BudgetExceeded` audit pre-warning (default 0.8, clamped to 0..=1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
#[serde(default)]
pub struct UserBudgetConfig {
    /// Maximum cost in USD per hour for this user (0.0 = unlimited).
    pub max_hourly_usd: f64,
    /// Maximum cost in USD per day for this user (0.0 = unlimited).
    pub max_daily_usd: f64,
    /// Maximum cost in USD per month for this user (0.0 = unlimited).
    pub max_monthly_usd: f64,
    /// Alert threshold (0..=1). Metering surfaces a BudgetExceeded audit
    /// when *any* window reaches this fraction of its limit. Defaults to
    /// 0.8 — same default as the global budget — for consistency.
    pub alert_threshold: f64,
}

impl Default for UserBudgetConfig {
    fn default() -> Self {
        Self {
            max_hourly_usd: 0.0,
            max_daily_usd: 0.0,
            max_monthly_usd: 0.0,
            alert_threshold: 0.8,
        }
    }
}

/// Maps platform-native group/server roles (Telegram admin, Discord guild role,
/// Slack workspace owner, etc.) to LibreFang `UserRole` values.
///
/// Resolution order in `AuthManager::resolve_role_for_sender` is:
/// 1. Explicit `UserConfig.role` for a registered user — wins outright.
/// 2. Channel-derived role from this mapping — applied when the user is
///    recognised on a platform but has no explicit `UserConfig` role.
/// 3. Default-deny — fall through to `guest`.
///
/// All sub-tables are optional — a missing channel just means "no
/// channel-derived role" for that platform. Each per-channel struct keeps
/// platform-shaped fields rather than a single uniform schema because the
/// underlying APIs disagree about role granularity (Telegram has 3 fixed
/// statuses, Discord has named guild roles, Slack collapses to
/// owner/admin/member/guest).
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ChannelRoleMapping {
    /// Telegram chat-status → LibreFang role mapping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram: Option<TelegramRoleMapping>,
    /// Discord guild-role → LibreFang role mapping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discord: Option<DiscordRoleMapping>,
    /// Slack workspace-role → LibreFang role mapping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slack: Option<SlackRoleMapping>,
}

impl ChannelRoleMapping {
    /// Returns true when no platform mapping is configured.
    pub fn is_empty(&self) -> bool {
        self.telegram.is_none() && self.discord.is_none() && self.slack.is_none()
    }
}

/// Telegram-side mapping. Telegram exposes three statuses for a member of a
/// chat: `creator`, `administrator`, `member` (plus `restricted`/`left`/
/// `kicked` which we collapse into "no derived role").
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TelegramRoleMapping {
    /// LibreFang role assigned when Telegram reports `status = "administrator"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_role: Option<String>,
    /// LibreFang role assigned when Telegram reports `status = "creator"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_role: Option<String>,
    /// LibreFang role assigned when Telegram reports `status = "member"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_role: Option<String>,
}

/// Discord-side mapping. A user may hold any number of guild roles
/// simultaneously; the resolver walks **every** role the user has,
/// looks each one up in `role_map`, and picks the **highest-privilege**
/// match (`Owner` > `Admin` > `User` > `Viewer`). Declaration order
/// in `config.toml` is irrelevant — the privilege ordering on the
/// LibreFang side decides the winner. This protects against Discord-
/// side role ordering (which is outside our control) deciding the
/// effective LibreFang permissions.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct DiscordRoleMapping {
    /// Discord role name → LibreFang role string (`owner` / `admin` /
    /// `user` / `viewer` / `guest`). Iteration order is irrelevant —
    /// the translator scans every match the user holds and returns the
    /// most privileged. Typo'd LibreFang role strings (e.g. `"admn"`)
    /// are silently skipped, falling back to default-deny `Viewer`.
    pub role_map: HashMap<String, String>,
}

/// Slack-side mapping. Slack's `users.info` exposes `is_owner` /
/// `is_admin` / `is_restricted` / `is_ultra_restricted`. Precedence
/// (owner > admin > guest > member) was collapsed inside the Rust
/// channel adapter (`SlackAdapter::parse_users_info_response`) into
/// a single platform token before this mapping ever saw it. Since
/// Slack migrated to a sidecar in v2026.5, live `users.info` role
/// lookup is unavailable; this mapping is parsed but currently
/// inert until a sidecar-side role-query protocol lands. The
/// translator here is a flat lookup, not a precedence ladder. Each
/// step is optional — leave a field unset to fall through to
/// default-deny `Viewer` for that platform tier.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SlackRoleMapping {
    /// LibreFang role for `is_owner = true` users.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_role: Option<String>,
    /// LibreFang role for `is_admin = true` users.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_role: Option<String>,
    /// LibreFang role for regular workspace members.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_role: Option<String>,
    /// LibreFang role for single/multi-channel guests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_role: Option<String>,
}

/// Web search provider selection.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SearchProvider {
    /// Brave Search API.
    Brave,
    /// Tavily AI-agent-native search.
    Tavily,
    /// Perplexity AI search.
    Perplexity,
    /// Jina AI search.
    Jina,
    /// Keenable web search (works without an API key; a key is optional).
    Keenable,
    /// DuckDuckGo HTML (no API key needed).
    DuckDuckGo,
    /// SearXNG self-hosted search (no API key needed).
    Searxng,
    /// Auto-select based on available API keys (Tavily → Brave → Jina → Keenable → Perplexity → Searxng → DuckDuckGo; Keenable only when its API key is set).
    #[default]
    Auto,
}

/// Web tools configuration (search + fetch).
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct WebConfig {
    /// Which search provider to use.
    pub search_provider: SearchProvider,
    /// Cache TTL in minutes (0 = disabled).
    pub cache_ttl_minutes: u64,
    /// HTTP timeout for all web search requests (seconds).
    /// Recommended: 15 for most providers, 30+ for Jina.
    #[serde(default = "default_search_timeout_secs")]
    pub timeout_secs: u64,
    /// Brave Search configuration.
    pub brave: BraveSearchConfig,
    /// Tavily Search configuration.
    pub tavily: TavilySearchConfig,
    /// Perplexity Search configuration.
    pub perplexity: PerplexitySearchConfig,
    /// Jina Search configuration.
    pub jina: JinaSearchConfig,
    /// Keenable Search configuration.
    pub keenable: KeenableSearchConfig,
    /// SearXNG self-hosted search configuration.
    pub searxng: SearxngSearchConfig,
    /// Web fetch configuration.
    pub fetch: WebFetchConfig,
}

fn default_search_timeout_secs() -> u64 {
    15
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            search_provider: SearchProvider::default(),
            cache_ttl_minutes: 15,
            timeout_secs: default_search_timeout_secs(),
            brave: BraveSearchConfig::default(),
            tavily: TavilySearchConfig::default(),
            perplexity: PerplexitySearchConfig::default(),
            jina: JinaSearchConfig::default(),
            keenable: KeenableSearchConfig::default(),
            searxng: SearxngSearchConfig::default(),
            fetch: WebFetchConfig::default(),
        }
    }
}

/// Brave Search API configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct BraveSearchConfig {
    /// Env var name holding the API key.
    pub api_key_env: String,
    /// Maximum results to return.
    pub max_results: usize,
    /// Country code for search localization (e.g., "US").
    pub country: String,
    /// Search language (e.g., "en").
    pub search_lang: String,
    /// Freshness filter (e.g., "pd" = past day, "pw" = past week).
    pub freshness: String,
}

impl Default for BraveSearchConfig {
    fn default() -> Self {
        Self {
            api_key_env: "BRAVE_API_KEY".to_string(),
            max_results: 5,
            country: String::new(),
            search_lang: String::new(),
            freshness: String::new(),
        }
    }
}

/// Tavily Search API configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct TavilySearchConfig {
    /// Env var name holding the API key.
    pub api_key_env: String,
    /// Search depth: "basic" or "advanced".
    pub search_depth: String,
    /// Maximum results to return.
    pub max_results: usize,
    /// Include AI-generated answer summary.
    pub include_answer: bool,
}

impl Default for TavilySearchConfig {
    fn default() -> Self {
        Self {
            api_key_env: "TAVILY_API_KEY".to_string(),
            search_depth: "basic".to_string(),
            max_results: 5,
            include_answer: true,
        }
    }
}

/// Perplexity Search API configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct PerplexitySearchConfig {
    /// Env var name holding the API key.
    pub api_key_env: String,
    /// Model to use for search (e.g., "sonar").
    pub model: String,
}

impl Default for PerplexitySearchConfig {
    fn default() -> Self {
        Self {
            api_key_env: "PERPLEXITY_API_KEY".to_string(),
            model: "sonar".to_string(),
        }
    }
}

/// Keenable Search API configuration.
///
/// Keenable works without an API key through its public endpoint; when the env var named by `api_key_env` is set, the keyed endpoint is used instead.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct KeenableSearchConfig {
    /// Env var name holding the (optional) API key.
    pub api_key_env: String,
}

impl Default for KeenableSearchConfig {
    fn default() -> Self {
        Self {
            api_key_env: "KEENABLE_API_KEY".to_string(),
        }
    }
}

/// Jina Search API configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct JinaSearchConfig {
    /// Env var name holding the API key.
    pub api_key_env: String,
    /// Maximum results to return.
    pub max_results: usize,
    /// Country/region code for geolocation (e.g., "US").
    pub country: String,
    /// Language code (e.g., "en").
    pub language: String,
    /// Use EU endpoint (https://eu.s.jina.ai/) instead of global.
    pub use_eu_endpoint: bool,
    /// Disable Jina server-side cache.
    pub no_cache: bool,
}

impl Default for JinaSearchConfig {
    fn default() -> Self {
        Self {
            api_key_env: "JINA_API_KEY".to_string(),
            max_results: 5,
            country: String::new(),
            language: String::new(),
            use_eu_endpoint: false,
            no_cache: false,
        }
    }
}

/// SearXNG self-hosted search configuration.
///
/// Requires only a `url`; SearXNG public instances reject `limit` and the
/// LLM-facing `max_results` is taken from the per-call `tool_args` (the
/// runtime truncates client-side after fetching).
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct SearxngSearchConfig {
    /// Base URL of the SearXNG instance (e.g., "https://search.example.com").
    /// Empty means the provider is disabled.
    pub url: String,
}

/// Web fetch configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct WebFetchConfig {
    /// Maximum characters to return in content.
    pub max_chars: usize,
    /// Maximum response body size in bytes.
    pub max_response_bytes: usize,
    /// HTTP request timeout in seconds.
    pub timeout_secs: u64,
    /// Enable HTML→Markdown readability extraction.
    pub readability: bool,
    /// Hosts/CIDRs that are exempt from SSRF blocking (e.g. internal services in K8s).
    /// Cloud metadata endpoints (169.254.x.x, etc.) remain blocked unconditionally.
    #[serde(default)]
    pub ssrf_allowed_hosts: Vec<String>,
    /// Maximum bytes a single `web_fetch_to_file` download may write to disk.
    /// Caps response size before the body reaches the workspace; an agent-supplied
    /// `max_bytes` parameter is further clamped down to this value, never up.
    #[serde(default = "default_web_fetch_to_file_max_bytes")]
    pub max_file_bytes: u64,
}

fn default_web_fetch_to_file_max_bytes() -> u64 {
    50 * 1024 * 1024
}

impl Default for WebFetchConfig {
    fn default() -> Self {
        Self {
            max_chars: 50_000,
            max_response_bytes: 10 * 1024 * 1024, // 10 MB
            timeout_secs: 30,
            readability: true,
            ssrf_allowed_hosts: vec![],
            max_file_bytes: default_web_fetch_to_file_max_bytes(),
        }
    }
}

/// Browser automation configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct BrowserConfig {
    /// Enable the built-in CDP browser tools (browser_navigate, browser_click,
    /// etc.).  Set to `false` when using an external browser MCP server such as
    /// CamoFox, which replaces these tools with its own set.
    pub enabled: bool,
    /// Run browser in headless mode (no visible window).
    pub headless: bool,
    /// Viewport width in pixels.
    pub viewport_width: u32,
    /// Viewport height in pixels.
    pub viewport_height: u32,
    /// Per-action timeout in seconds.
    pub timeout_secs: u64,
    /// Idle timeout — auto-close session after this many seconds of inactivity.
    pub idle_timeout_secs: u64,
    /// Maximum concurrent browser sessions.
    pub max_sessions: usize,
    /// Path to Chromium/Chrome binary. Auto-detected if None.
    pub chromium_path: Option<String>,
    /// Remote CDP endpoint to attach to instead of spawning a local Chromium.
    ///
    /// Accepted formats:
    /// - `ws://host:port/…` — direct WebSocket attach.
    ///   Both page-level and browser-level endpoints work: librefang asks `Target.getTargetInfo` which it is, and on a browser-level endpoint creates a target with `Target.createTarget`, attaches to it with `Target.attachToTarget` (flattened), and routes later commands through the returned `sessionId`.
    ///   Required by CDP servers that expose no Chrome-style HTTP discovery routes, such as Lightpanda.
    /// - `http://host:port` — HTTP discovery endpoint; librefang calls `/json/new` to create a fresh tab and connects to the returned WebSocket URL.
    ///
    /// When set, `headless`, `chromium_path`, and local-process discovery are
    /// ignored. Browser lifecycle (start/stop) is the operator's responsibility.
    ///
    /// **Security**: CDP is unauthenticated. Never expose the debugging port on a
    /// public interface. Use SSH tunnels, WireGuard, or a trusted-network path.
    #[serde(default)]
    pub cdp_endpoint: Option<String>,
    /// Environment variable that holds a bearer token for the CDP endpoint.
    ///
    /// Some CDP proxies (e.g. Browserless) require `Authorization: Bearer <token>`
    /// on the WebSocket upgrade request. Set this to the name of an env var that
    /// contains the token (e.g. `"LIBREFANG_CDP_TOKEN"`); librefang reads the
    /// value at connect time and never logs it.
    #[serde(default)]
    pub cdp_auth_token_env: Option<String>,
    /// Maximum characters of extracted page content returned by `browser_navigate` / `browser_read_page`, before the truncation marker.
    ///
    /// This is a real ceiling on what reaches the model: the script cuts the content short enough that appending `... (truncated, N chars total)` still lands within the limit, so an operator can size this against a context window without accounting for the marker separately.
    ///
    /// The default of 50,000 characters is roughly 12–15k tokens, which suits a 200k-context model and is actively hostile to a 32k local one — the reason this is a knob rather than a compile-time constant (#6624).
    /// A mainstream Wikipedia article overruns it.
    #[serde(default = "default_max_content_chars")]
    pub max_content_chars: usize,
}

fn default_max_content_chars() -> usize {
    50_000
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            headless: true,
            viewport_width: 1280,
            viewport_height: 720,
            timeout_secs: 30,
            idle_timeout_secs: 300,
            max_sessions: 5,
            chromium_path: None,
            cdp_endpoint: None,
            cdp_auth_token_env: None,
            max_content_chars: default_max_content_chars(),
        }
    }
}

/// Config hot-reload mode.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ReloadMode {
    /// No automatic reloading.
    Off,
    /// Full restart on config change.
    Restart,
    /// Hot-reload safe sections only (channels, skills, heartbeat).
    Hot,
    /// Hot-reload where possible, flag restart-required otherwise.
    #[default]
    Hybrid,
}

/// Configuration for config file watching and hot-reload.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ReloadConfig {
    /// Reload mode. Default: hybrid.
    pub mode: ReloadMode,
    /// Debounce window in milliseconds. Default: 500.
    pub debounce_ms: u64,
}

impl Default for ReloadConfig {
    fn default() -> Self {
        Self {
            mode: ReloadMode::default(),
            debounce_ms: 500,
        }
    }
}

/// API and WebSocket rate limiting configuration.
///
/// Controls GCRA token-bucket rate limiting for HTTP API requests and
/// per-connection limits for WebSocket connections.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct RateLimitConfig {
    /// API token budget per minute per IP (GCRA algorithm). Default: 500.
    #[serde(default = "default_api_requests_per_minute")]
    pub api_requests_per_minute: u32,
    /// Retry-After header value in seconds when rate limited. Default: 60.
    #[serde(default = "default_retry_after_secs")]
    pub retry_after_secs: u64,
    /// Maximum concurrent WebSocket connections per IP. Default: 5.
    #[serde(default = "default_max_ws_per_ip")]
    pub max_ws_per_ip: usize,
    /// Maximum WebSocket messages per minute per connection. Default: 10.
    #[serde(default = "default_ws_messages_per_minute")]
    pub ws_messages_per_minute: u32,
    /// Maximum terminal WebSocket input messages per minute per connection.
    /// Default: 3600.
    ///
    /// Terminal sessions send one WebSocket message per keystroke, so the
    /// generic `ws_messages_per_minute = 10` (sized for chat WS where a
    /// "message" is a whole utterance) is two orders of magnitude too low
    /// for an interactive PTY — typing `vim` + `:wq` in vim already
    /// exhausts the budget and the session appears to freeze. 3600/min
    /// (60/sec ≈ 720 WPM) covers any human typing speed plus TUI
    /// navigation bursts while still capping pathological floods.
    #[serde(default = "default_ws_terminal_messages_per_minute")]
    pub ws_terminal_messages_per_minute: u32,
    /// WebSocket idle timeout in seconds (close after inactivity). Default: 1800.
    #[serde(default = "default_ws_idle_timeout_secs")]
    pub ws_idle_timeout_secs: u64,
    /// WebSocket ping interval in seconds. Default: 30. Set to 0 to disable.
    ///
    /// The server sends a Ping frame after this much silence from the peer and closes the connection if a further interval passes with still nothing received, so a half-open socket is detected in at most twice this value.
    /// Without it the only thing that ever discovers a dead peer is a failing write, which means a connection sitting idle between turns — the state a chat socket spends most of its life in — is never probed at all.
    /// Detection is deliberately not tied to `ws_idle_timeout_secs`: an answered Ping must not count as activity, or an open browser tab would keep the idle timeout from ever firing.
    #[serde(default = "default_ws_ping_interval_secs")]
    pub ws_ping_interval_secs: u64,
    /// Text delta debounce interval in milliseconds. Default: 100.
    #[serde(default = "default_ws_debounce_ms")]
    pub ws_debounce_ms: u64,
    /// Flush text buffer when it exceeds this many characters. Default: 200.
    #[serde(default = "default_ws_debounce_chars")]
    pub ws_debounce_chars: usize,
    /// Max login attempts per IP per 15-minute window on auth endpoints
    /// (`/api/auth/dashboard-login`, `/api/auth/login*`,
    /// `/api/auth/introspect`, `/api/auth/refresh`, the OAuth callback and the
    /// passkey ceremonies), plus two of the endpoints that verify a TOTP or
    /// recovery code: `/api/approvals/totp/confirm` always counts, and
    /// `/api/approvals/{id}/approve` counts only while approving that request
    /// would verify a code.
    ///
    /// An approval verifies a code only when `approval.second_factor` is `totp`
    /// or `both`, the tool being approved is inside `approval.totp_tools` (all
    /// tools when the list is empty), the caller is outside the TOTP grace
    /// window a previous successful verification opened, and the id names a
    /// pending request — an unknown or already-resolved id verifies nothing.
    /// With the default `none`, or a tool outside a narrowed `totp_tools`, an
    /// approval verifies nothing, and metering it would spend this login budget
    /// on approvals that already succeeded and lock a working operator out.
    ///
    /// `/api/approvals/totp/setup` (the `current_code` a re-enrollment sends)
    /// and `/api/approvals/totp/revoke` verify codes as well and are
    /// deliberately not counted here: each is an Owner-only write performed
    /// once, and each already fails closed on its own TOTP lockout — five
    /// failed codes, then a five-minute refusal — so this budget would only
    /// lengthen that brake.
    ///
    /// Default: 10. Set to 0 to disable the per-IP auth rate limiter.
    #[serde(default = "default_auth_rate_limit_per_ip")]
    pub auth_rate_limit_per_ip: u32,
}

fn default_api_requests_per_minute() -> u32 {
    500
}
fn default_retry_after_secs() -> u64 {
    60
}
fn default_max_ws_per_ip() -> usize {
    5
}
fn default_ws_messages_per_minute() -> u32 {
    10
}
fn default_ws_terminal_messages_per_minute() -> u32 {
    3600
}
fn default_ws_idle_timeout_secs() -> u64 {
    1800
}
/// 30 s keeps detection (two intervals, 60 s) under the dashboard's 180 s duplicate-resend watchdog, so a dead socket is closed and the client's own recovery runs before that watchdog re-sends the message over HTTP.
/// It is also under the 60 s `proxy_read_timeout` most reverse proxies default to, so the same frame doubles as the keep-alive those deployments need.
fn default_ws_ping_interval_secs() -> u64 {
    30
}
fn default_ws_debounce_ms() -> u64 {
    100
}
fn default_ws_debounce_chars() -> usize {
    200
}
fn default_auth_rate_limit_per_ip() -> u32 {
    10
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            api_requests_per_minute: default_api_requests_per_minute(),
            retry_after_secs: default_retry_after_secs(),
            max_ws_per_ip: default_max_ws_per_ip(),
            ws_messages_per_minute: default_ws_messages_per_minute(),
            ws_terminal_messages_per_minute: default_ws_terminal_messages_per_minute(),
            ws_idle_timeout_secs: default_ws_idle_timeout_secs(),
            ws_ping_interval_secs: default_ws_ping_interval_secs(),
            ws_debounce_ms: default_ws_debounce_ms(),
            ws_debounce_chars: default_ws_debounce_chars(),
            auth_rate_limit_per_ip: default_auth_rate_limit_per_ip(),
        }
    }
}

/// Webhook trigger authentication configuration.
///
/// Controls the `/hooks/wake` and `/hooks/agent` endpoints for external
/// systems to trigger agent actions.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct WebhookTriggerConfig {
    /// Enable webhook trigger endpoints. Default: false.
    pub enabled: bool,
    /// Env var name holding the bearer token (NOT the token itself).
    /// MUST be set if enabled=true. Token must be >= 32 chars.
    pub token_env: String,
    /// Max payload size in bytes. Default: 65536.
    pub max_payload_bytes: usize,
    /// Rate limit: max requests per minute per IP. Default: 30.
    pub rate_limit_per_minute: u32,
}

impl Default for WebhookTriggerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            token_env: "LIBREFANG_WEBHOOK_TOKEN".to_string(),
            max_payload_bytes: 65536,
            rate_limit_per_minute: 30,
        }
    }
}

/// Credential selection strategy for a credential pool.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CredentialPoolStrategy {
    /// Always try the highest-priority available key first.
    #[default]
    FillFirst,
    /// Cycle through available keys in priority order.
    RoundRobin,
    /// Choose a random available key.
    Random,
    /// Choose the key with the fewest successful requests so far.
    LeastUsed,
}

/// A single API key entry inside a [`CredentialPoolConfig`].
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CredentialPoolKeyConfig {
    /// Environment variable holding the API key.
    pub api_key_env: String,
    /// Human-readable label for this key (e.g. "Primary", "Backup").
    pub label: String,
    /// Higher-priority keys are tried first in FillFirst / RoundRobin.
    /// Defaults to 0.
    #[serde(default)]
    pub priority: u32,
}

/// Multi-key credential pool for a single provider.
///
/// Configurable in `config.toml` as `[[credential_pools]]`:
/// ```toml
/// [[credential_pools]]
/// provider = "openai"
/// strategy = "round_robin"
///
/// [[credential_pools.keys]]
/// api_key_env = "OPENAI_API_KEY_1"
/// label = "Primary"
/// priority = 10
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CredentialPoolConfig {
    /// Provider name (e.g., "openai", "anthropic").
    pub provider: String,
    /// Key selection strategy.
    #[serde(default)]
    pub strategy: CredentialPoolStrategy,
    /// List of API keys in the pool.
    pub keys: Vec<CredentialPoolKeyConfig>,
}

/// Fallback provider chain — tried in order if the primary provider fails.
///
/// Configurable in `config.toml` under `[[fallback_providers]]`:
/// ```toml
/// [[fallback_providers]]
/// provider = "ollama"
/// model = "llama3.2:latest"
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FallbackProviderConfig {
    /// Provider name (e.g., "ollama", "groq").
    pub provider: String,
    /// Model to use from this provider.
    pub model: String,
    /// Environment variable for API key (empty for local providers).
    #[serde(default)]
    pub api_key_env: String,
    /// Base URL override (uses catalog default if None).
    #[serde(default)]
    pub base_url: Option<String>,
}

/// Side-task category for the auxiliary LLM client.
///
/// Each variant maps to a separate fallback chain in `[llm.auxiliary]` so
/// users can pick a cheap model per task without polluting the primary
/// agent's provider list. See `librefang_runtime::aux_client` for the
/// resolution algorithm and the published default chains.
#[derive(
    Debug,
    Clone,
    Copy,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AuxTask {
    /// LLM-driven context compression (history summarisation).
    Compression,
    /// Session / trajectory title generation.
    Title,
    /// Search-result summarisation.
    Search,
    /// Image / video / vision-capable description.
    Vision,
    /// Browser-tool vision-driven page understanding.
    BrowserVision,
    /// Tool-result history fold (#3347 3/N): summarise stale tool results
    /// from turns older than `history_fold_after_turns` into a compact stub.
    Fold,
    /// Skill workshop (#3328) candidate review: classify whether a
    /// captured workflow is worth promoting to a draft skill, and refine
    /// its name / one-line summary if so. Cheap classification call,
    /// runs at most once per turn that produced a heuristic match.
    SkillReview,
    /// Skill workshop (#3328) — separate aux slot from `SkillReview` so
    /// the workshop's after-turn capture review can be costed and
    /// configured independently of the existing `background_skill_review`
    /// pipeline (which also resolves through `SkillReview`). Operators
    /// can disable one without disabling the other; budget tooling sees
    /// distinct line items.
    SkillWorkshopReview,
    /// Session-end summary (#4869): on `reset_session` / `/new`, the
    /// kernel asks the auxiliary LLM to produce a real summary of the
    /// session that's about to be deleted (`kv_store` keyed by the
    /// session id, plus a markdown file in the agent's workspace). The
    /// pre-#4869 implementation built the summary from the last 10
    /// `Text`-only user messages, which collapsed to "thanks / sure"
    /// pleasantries on any non-trivial conversation. Routing through
    /// `[llm.auxiliary]` keeps the cost on the cheap tier; when no aux
    /// chain resolves, the kernel falls back to the historical trivial
    /// summary and logs a WARN so operators see the degraded path.
    SessionSummary,
}

impl AuxTask {
    /// Stable string slug used in TOML and logs.
    pub fn as_str(&self) -> &'static str {
        match self {
            AuxTask::Compression => "compression",
            AuxTask::Title => "title",
            AuxTask::Search => "search",
            AuxTask::Vision => "vision",
            AuxTask::BrowserVision => "browser_vision",
            AuxTask::Fold => "fold",
            AuxTask::SkillReview => "skill_review",
            AuxTask::SkillWorkshopReview => "skill_workshop_review",
            AuxTask::SessionSummary => "session_summary",
        }
    }

    /// Every task, in declaration order.
    ///
    /// Served as `x-aux-tasks` on `GET /api/config/schema` so the dashboard
    /// and TUI editors enumerate the task list from the kernel instead of
    /// keeping a hand-copied list that drifts when a variant is added
    /// (#8059 review). `as_str` above is an exhaustive match, so a new
    /// variant cannot compile until it has a slug; the
    /// `all_slugs_covered_by_all_const` test below then fails until `ALL`
    /// picks it up.
    pub const ALL: [AuxTask; 9] = [
        AuxTask::Compression,
        AuxTask::Title,
        AuxTask::Search,
        AuxTask::Vision,
        AuxTask::BrowserVision,
        AuxTask::Fold,
        AuxTask::SkillReview,
        AuxTask::SkillWorkshopReview,
        AuxTask::SessionSummary,
    ];
}

impl std::fmt::Display for AuxTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Auxiliary LLM client configuration — one cheap-tier fallback chain per
/// side task.
///
/// Each entry is a list of `provider:model` references resolved in order
/// against the user's already-configured credentials. A task with no entries
/// (or whose entries cannot be initialised because the relevant API keys are
/// missing) silently falls back to the primary driver — the auxiliary client
/// is purely a routing optimisation, never a permission gate.
///
/// ```toml
/// [llm.auxiliary]
/// compression    = ["openrouter:anthropic/claude-3-5-haiku", "anthropic:haiku"]
/// title          = ["openrouter:meta-llama/llama-3.1-8b-instruct", "groq:llama-3.1-8b-instant"]
/// search         = ["openrouter:anthropic/claude-3-5-haiku", "openai:gpt-4o-mini"]
/// vision         = ["anthropic:sonnet", "openai:gpt-4o-mini"]
/// browser_vision = ["anthropic:sonnet", "openai:gpt-4o-mini"]
/// ```
///
/// Uses `BTreeMap` rather than `HashMap` so serialised output is
/// deterministic (see issue #3298).
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct AuxiliaryConfig {
    /// Per-task ordered chain of `provider:model` references.
    pub tasks: BTreeMap<AuxTask, Vec<String>>,
}

impl AuxiliaryConfig {
    /// Build an empty config (every task falls back to the primary driver).
    pub fn empty() -> Self {
        Self {
            tasks: BTreeMap::new(),
        }
    }

    /// Lookup the configured chain for `task`, if any.
    pub fn chain_for(&self, task: AuxTask) -> Option<&[String]> {
        self.tasks.get(&task).map(|v| v.as_slice())
    }

    /// Whether this config has any user-supplied entries.
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }
}

/// Top-level `[llm]` section. Currently only carries `auxiliary` — primary
/// driver configuration still lives in `[default_model]` / `[[fallback_providers]]`
/// so this struct exists purely to namespace future LLM-routing knobs.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct LlmConfig {
    /// Per-task auxiliary fallback chains. See [`AuxiliaryConfig`].
    pub auxiliary: AuxiliaryConfig,
}

/// Configuration for a self-hosted / custom-URL text-to-speech provider.
///
/// Points TTS at any OpenAI-compatible `/v1/audio/speech` endpoint — e.g. a
/// local `openedai-speech` server, a Piper HTTP wrapper, or any other service
/// that accepts the same JSON request shape. No new dependencies are needed.
///
/// ## Example (`config.toml`)
/// ```toml
/// [tts]
/// enabled = true
/// provider = "local-piper"
///
/// [tts.custom]
/// base_url = "http://localhost:5000/v1/audio/speech"
/// # api_key_env = "MY_LOCAL_TTS_KEY"  # omit for keyless servers  # pragma: allowlist secret
/// key_required = false
/// model = "tts-1"
/// voice = "en_US-lessac-medium"
/// format = "mp3"
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct CustomTtsConfig {
    /// Full URL of the OpenAI-compatible TTS endpoint.
    /// E.g. `"http://localhost:5000/v1/audio/speech"`.
    pub base_url: String,
    /// Environment variable that holds the API key for this endpoint.
    /// When empty (default), no `Authorization` header is sent.
    #[serde(default)]
    pub api_key_env: String,
    /// When `true`, the request is rejected immediately if the env var named
    /// by `api_key_env` is not set. When `false` (default), a missing key
    /// simply means no auth header is added — suitable for keyless local
    /// servers.
    #[serde(default)]
    pub key_required: bool,
    /// Model identifier forwarded to the endpoint. Default: `"tts-1"`.
    #[serde(default = "default_custom_tts_model")]
    pub model: String,
    /// Voice identifier forwarded to the endpoint. Default: `"alloy"`.
    #[serde(default = "default_custom_tts_voice")]
    pub voice: String,
    /// Audio format: "mp3", "opus", "aac", "flac", "wav". Default: `"mp3"`.
    #[serde(default = "default_custom_tts_format")]
    pub format: String,
}

fn default_custom_tts_model() -> String {
    "tts-1".to_string()
}

fn default_custom_tts_voice() -> String {
    "alloy".to_string()
}

fn default_custom_tts_format() -> String {
    "mp3".to_string()
}

impl Default for CustomTtsConfig {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            api_key_env: String::new(),
            key_required: false,
            model: default_custom_tts_model(),
            voice: default_custom_tts_voice(),
            format: default_custom_tts_format(),
        }
    }
}

/// Accepted values of the `text_to_speech` tool's `output_format` argument,
/// and therefore of the `[tts] output_format` operator default that supplies
/// it. Single source for the tool's JSON-schema `enum` and for the config
/// validation warning, so the two cannot drift apart (#8272).
pub const TTS_OUTPUT_FORMATS: [&str; 2] = ["mp3", "ogg_opus"];

/// Fallback for the `text_to_speech` tool's `output_format` when neither the
/// tool call nor `[tts] output_format` names one. Kept at `"mp3"` so an
/// existing deployment that sets nothing keeps its current behaviour.
pub const DEFAULT_TTS_OUTPUT_FORMAT: &str = "mp3";

/// Text-to-speech configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct TtsConfig {
    /// Enable TTS. Default: false.
    pub enabled: bool,
    /// Operator default for the `text_to_speech` tool's `output_format`
    /// argument — the container the tool finally writes to `output/`, applied
    /// to every provider. One of [`TTS_OUTPUT_FORMATS`]. Unset (`None`) keeps
    /// the built-in [`DEFAULT_TTS_OUTPUT_FORMAT`]; an `output_format` passed in
    /// the tool call always wins over this.
    ///
    /// `"mp3"` is the name of the no-op, not a conversion target: it keeps
    /// whatever the provider returned, so a provider configured to emit Opus
    /// still emits Opus. Only `"ogg_opus"` triggers a conversion.
    ///
    /// Set it to `"ogg_opus"` when the audio is destined for a messaging
    /// channel: a voice note has to be Ogg/Opus, and most providers return MP3,
    /// which such a channel rejects. Synthesis still reports success in that
    /// case — the file exists, it simply cannot be delivered — so without this
    /// key the mismatch surfaces only as a reply that never arrives (#8272).
    /// The conversion runs through ffmpeg and falls back to the provider format
    /// when ffmpeg is missing.
    ///
    /// Distinct from `[tts.elevenlabs] output_format`: that one is a provider
    /// query parameter with its own vocabulary (`opus_48000_32`, …) and already
    /// defaults to Opus (#6116), so ElevenLabs needs no conversion step here.
    pub output_format: Option<String>,
    /// Default provider: "openai", "elevenlabs", "google_tts", or any custom
    /// name. When set to a name other than the three built-in ones, the
    /// `[tts.custom]` block must supply the endpoint URL.
    pub provider: Option<String>,
    /// OpenAI TTS settings.
    pub openai: TtsOpenAiConfig,
    /// ElevenLabs TTS settings.
    pub elevenlabs: TtsElevenLabsConfig,
    /// Google Cloud TTS settings.
    pub google: TtsGoogleConfig,
    /// Custom / self-hosted TTS endpoint configuration.
    ///
    /// Used when `provider` is set to a name that is not one of the built-in
    /// providers (`openai`, `elevenlabs`, `google_tts`). The request is
    /// forwarded to an OpenAI-compatible `/v1/audio/speech` endpoint.
    #[serde(default)]
    pub custom: CustomTtsConfig,
    /// Max text length for TTS (chars). Default: 4096.
    pub max_text_length: usize,
    /// Timeout per TTS request in seconds. Default: 30.
    pub timeout_secs: u64,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            output_format: None,
            provider: None,
            openai: TtsOpenAiConfig::default(),
            elevenlabs: TtsElevenLabsConfig::default(),
            google: TtsGoogleConfig::default(),
            custom: CustomTtsConfig::default(),
            max_text_length: 4096,
            timeout_secs: 30,
        }
    }
}

/// OpenAI TTS settings.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct TtsOpenAiConfig {
    /// Voice: alloy, echo, fable, onyx, nova, shimmer. Default: "alloy".
    pub voice: String,
    /// Model: "tts-1" or "tts-1-hd". Default: "tts-1".
    pub model: String,
    /// Output format: "mp3", "opus", "aac", "flac". Default: "mp3".
    pub format: String,
    /// Speed: 0.25 to 4.0. Default: 1.0.
    pub speed: f32,
}

impl Default for TtsOpenAiConfig {
    fn default() -> Self {
        Self {
            voice: "alloy".to_string(),
            model: "tts-1".to_string(),
            format: "mp3".to_string(),
            speed: 1.0,
        }
    }
}

/// ElevenLabs TTS settings.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct TtsElevenLabsConfig {
    /// Voice ID. Default: "21m00Tcm4TlvDq8ikWAM" (Rachel).
    pub voice_id: String,
    /// Model ID. Default: "eleven_monolingual_v1".
    pub model_id: String,
    /// Stability (0.0-1.0). Default: 0.5.
    pub stability: f32,
    /// Similarity boost (0.0-1.0). Default: 0.75.
    pub similarity_boost: f32,
    /// Output format passed as the `?output_format=` query parameter.
    /// Default `"opus_48000_32"` — an Ogg/Opus stream that WhatsApp accepts as
    /// a PTT voice-note without transcoding; ElevenLabs would otherwise return
    /// MP3, which the mautrix-whatsapp/Beeper bridge rejects (#6116).
    /// Other values: `mp3_44100_128`, `mp3_22050_32`, `opus_24000_32`,
    /// `pcm_16000`, `pcm_44100`, `ulaw_8000`.
    pub output_format: String,
}

impl Default for TtsElevenLabsConfig {
    fn default() -> Self {
        Self {
            voice_id: "21m00Tcm4TlvDq8ikWAM".to_string(),
            model_id: "eleven_monolingual_v1".to_string(),
            stability: 0.5,
            similarity_boost: 0.75,
            output_format: "opus_48000_32".to_string(),
        }
    }
}

/// Google Cloud TTS settings.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct TtsGoogleConfig {
    /// Voice name (e.g. "en-US-Standard-F", "pl-PL-Wavenet-A"). Default: "en-US-Standard-F".
    pub voice: String,
    /// Language code (e.g. "en-US", "pl-PL"). Default: "en-US".
    pub language_code: String,
    /// Speaking rate: 0.25 to 4.0. Default: 1.0.
    pub speaking_rate: f32,
    /// Pitch adjustment: -20.0 to 20.0. Default: 0.0.
    pub pitch: f32,
    /// Output format: "mp3", "opus", "wav". Default: "mp3".
    pub format: String,
}

impl Default for TtsGoogleConfig {
    fn default() -> Self {
        Self {
            voice: "en-US-Standard-F".to_string(),
            language_code: "en-US".to_string(),
            speaking_rate: 1.0,
            pitch: 0.0,
            format: "mp3".to_string(),
        }
    }
}

/// Docker container sandbox configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct DockerSandboxConfig {
    /// Enable Docker sandbox. Default: false.
    pub enabled: bool,
    /// Docker image for exec sandbox. Default: "python:3.12-slim".
    pub image: String,
    /// Container name prefix. Default: "librefang-sandbox".
    pub container_prefix: String,
    /// Working directory inside container. Default: "/workspace".
    pub workdir: String,
    /// Network mode: "none", "bridge", or custom. Default: "none".
    pub network: String,
    /// Memory limit (e.g., "256m", "1g"). Default: "512m".
    pub memory_limit: String,
    /// CPU limit (e.g., 0.5, 1.0, 2.0). Default: 1.0.
    pub cpu_limit: f64,
    /// Max execution time in seconds. Default: 60.
    pub timeout_secs: u64,
    /// Read-only root filesystem. Default: true.
    pub read_only_root: bool,
    /// Additional capabilities to add. Default: empty (drop all).
    pub cap_add: Vec<String>,
    /// tmpfs mounts. Default: ["/tmp:size=64m"].
    pub tmpfs: Vec<String>,
    /// PID limit. Default: 100.
    pub pids_limit: u32,
    /// Docker sandbox mode: off, non_main, all. Default: off.
    #[serde(default)]
    pub mode: DockerSandboxMode,
    /// Container lifecycle scope. Default: session.
    #[serde(default)]
    pub scope: DockerScope,
    /// Settling time before a container released by one agent may be handed to a different agent; applies to scope = shared only, and never to an agent re-acquiring its own container. Default: 300.
    #[serde(default = "default_reuse_cool_secs")]
    pub reuse_cool_secs: u64,
    /// Idle timeout — destroy pooled containers after N seconds of inactivity; 0 disables. Default: 86400 (24h).
    #[serde(default = "default_docker_idle_timeout")]
    pub idle_timeout_secs: u64,
    /// Maximum age, measured from container creation rather than from the last release, before forced destruction (seconds); 0 disables. Default: 604800 (7 days).
    #[serde(default = "default_docker_max_age")]
    pub max_age_secs: u64,
    /// Paths blocked from bind mounting.
    #[serde(default)]
    pub blocked_mounts: Vec<String>,
}

fn default_reuse_cool_secs() -> u64 {
    300
}
fn default_docker_idle_timeout() -> u64 {
    86400
}
fn default_docker_max_age() -> u64 {
    604800
}

impl Default for DockerSandboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            image: "python:3.12-slim".to_string(),
            container_prefix: "librefang-sandbox".to_string(),
            workdir: "/workspace".to_string(),
            network: "none".to_string(),
            memory_limit: "512m".to_string(),
            cpu_limit: 1.0,
            timeout_secs: 60,
            read_only_root: true,
            cap_add: Vec::new(),
            tmpfs: vec!["/tmp:size=64m".to_string()],
            pids_limit: 100,
            mode: DockerSandboxMode::Off,
            scope: DockerScope::Session,
            reuse_cool_secs: default_reuse_cool_secs(),
            idle_timeout_secs: default_docker_idle_timeout(),
            max_age_secs: default_docker_max_age(),
            blocked_mounts: Vec::new(),
        }
    }
}

/// Device pairing configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct PairingConfig {
    /// Enable device pairing. Default: false.
    pub enabled: bool,
    /// Max paired devices. Default: 10.
    pub max_devices: usize,
    /// Pairing token expiry in seconds. Default: 300 (5 min).
    pub token_expiry_secs: u64,
    /// Public base URL the QR code points mobile clients at, e.g.
    /// `https://librefang.example.com`. When set, takes precedence over
    /// the request `Host` header — required for HTTPS reverse-proxy
    /// deployments where trusting client-supplied `X-Forwarded-Proto`
    /// would let any authenticated dashboard caller forge the scheme.
    /// When `None`, the daemon falls back to `Host` + the runtime scheme.
    pub public_base_url: Option<String>,
    /// Push notification provider: "none", "ntfy", "gotify".
    pub push_provider: String,
    /// Ntfy server URL (if push_provider = "ntfy").
    pub ntfy_url: Option<String>,
    /// Ntfy topic (if push_provider = "ntfy").
    pub ntfy_topic: Option<String>,
}

impl Default for PairingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_devices: 10,
            token_expiry_secs: 300,
            public_base_url: None,
            push_provider: "none".to_string(),
            ntfy_url: None,
            ntfy_topic: None,
        }
    }
}

/// Skills configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct SkillsConfig {
    /// Whether user-installed skills from the skills directory are loaded. Default: true.
    pub load_user: bool,
    /// Extra skill directories to scan in addition to `~/.librefang/skills/`.
    /// Each entry must be an absolute path. Scanned read-only after the
    /// primary skills dir; local skills with the same name win.
    #[serde(default)]
    pub extra_dirs: Vec<std::path::PathBuf>,
    /// Names of skills to skip at load time. Useful for quickly disabling
    /// a skill (agent-evolved or marketplace-installed) without deleting
    /// its directory. Matching is case-sensitive on the skill manifest name.
    #[serde(default)]
    pub disabled: Vec<String>,
    /// Operator-side gate over skill `env_passthrough` requests: glob
    /// patterns that block matching env-var names regardless of what the
    /// skill manifest declares. Defaults to a deny list covering common
    /// credential conventions (`*_KEY`, `*_TOKEN`, `*_PASSWORD`, `*_SECRET`,
    /// `*_API_KEY`, `AWS_*`, `GITHUB_*`). Set to an empty list to disable
    /// the operator deny check; the built-in `FORBIDDEN_PASSTHROUGH` and
    /// kernel-reserved hard blocks still apply.
    #[serde(default = "default_env_passthrough_denied_patterns")]
    pub env_passthrough_denied_patterns: Vec<String>,
    /// Per-skill explicit allow overrides. Lets the operator grant a
    /// specific skill an env var that would otherwise be blocked by
    /// `env_passthrough_denied_patterns`. Cannot bypass the built-in
    /// `FORBIDDEN_PASSTHROUGH` hard block.
    ///
    /// Example: `{ "gog" = ["GOG_KEYRING_PASSWORD"] }`.
    #[serde(default)]
    pub env_passthrough_per_skill: std::collections::HashMap<String, Vec<String>>,
    /// Upstream registry repository, in GitHub `owner/name` form, targeted
    /// by the "Propose to Registry" actions for skills
    /// (`POST /api/skills/{name}/propose`) and agent types
    /// (`POST /api/templates/{name}/promote`). When unset the API falls
    /// back to the built-in default (`librefang/librefang-registry`). The
    /// proposal flow forks this repo under the authenticated GitHub user,
    /// pushes the files to a branch, and opens a pull request back
    /// upstream.
    #[serde(default)]
    pub registry_repo: Option<String>,
    /// GitHub-side settings for the promotion flow that `registry_repo`
    /// names its target for.
    /// Every field defaults to the behaviour the flow had before the section
    /// existed, so an installation that omits `[skills.promotion]` entirely is
    /// unaffected.
    #[serde(default)]
    pub promotion: RegistryPromotionConfig,
}

/// How the promotion flow gets a branch onto the registry repository.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RegistryPromotionMode {
    /// Fork the upstream registry under the promoting account, push the
    /// branch to that fork, and open a cross-repository pull request.
    /// This is what the flow has always done.
    #[default]
    Fork,
    /// Push the branch straight to the upstream registry and open a
    /// same-repository pull request.
    /// Requires the token to carry write access to the registry, and is the
    /// mode to pick when the registry is an internal repository nobody is
    /// meant to fork.
    DirectPush,
}

/// GitHub-side settings for promoting a skill or an agent type to the
/// registry repository named by `skills.registry_repo`.
///
/// The engine lives in `librefang-skills::registry_pr` and is shared by
/// `POST /api/skills/{name}/propose` and `POST /api/templates/{name}/promote`.
/// Each field is optional and, when unset, reproduces exactly what the flow
/// did before this section existed: `api.github.com`, a fork under whoever
/// owns the token, the fork's own default branch as the PR base, a
/// path-derived head-branch prefix, and no explicit commit author.
///
/// `api_base_url` and `release_org` are also read by the release path — `librefang skill publish` and the GitHub-releases fallback of `librefang skill install` (`librefang-skills::marketplace`) — so one setting points both flows at the same GitHub, GitHub Enterprise Server included (#8180).
/// That path creates a release on a repository and uploads an asset to it rather than opening a pull request, and ignores every other field here.
///
/// The GitHub token is deliberately *not* configured here.
/// It continues to resolve from the `GITHUB_TOKEN` environment variable and
/// then the vault, so no credential is readable back out of `GET /api/config`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct RegistryPromotionConfig {
    /// Base URL of the GitHub REST API, without a trailing slash.
    /// Defaults to `https://api.github.com`.
    /// Set it to something like `https://github.example.com/api/v3` to promote
    /// against a GitHub Enterprise Server installation, which the flow could
    /// not reach at all while the host was a compiled-in constant.
    /// Must be `https://` — plain `http` is accepted only for loopback hosts —
    /// and it is not writable through `POST /api/config/set`: the promotion
    /// flow attaches the repo-scoped GitHub token to every request built from
    /// it, so the value is an edit-on-disk destination field (#8179 review).
    #[serde(default)]
    pub api_base_url: Option<String>,
    /// Account or organisation the fork is created under.
    /// Defaults to the login `GET /user` reports for the token, which is the
    /// right answer whenever the fork belongs to the token's owner and the
    /// wrong one whenever an organisation owns it.
    /// Ignored in `direct_push` mode, where there is no fork.
    #[serde(default)]
    pub fork_owner: Option<String>,
    /// GitHub organisation or account that holds one repository per skill, which `librefang skill publish` creates its releases on and the marketplace install fallback downloads them from.
    /// Defaults to `librefang-skills`.
    /// Only the default repository is derived from it: `skill publish --repo owner/name` still names the repository outright.
    /// Unused by the promotion flow, which targets `skills.registry_repo`.
    /// Like `api_base_url` it is not writable through `POST /api/config/set`, because it picks the repository the operator's GitHub token uploads release assets to (#8180).
    #[serde(default)]
    pub release_org: Option<String>,
    /// Branch the pull request targets on the upstream registry, and the
    /// branch the head branch is cut from.
    /// Defaults to the default branch of the repository being pushed to.
    #[serde(default)]
    pub base_branch: Option<String>,
    /// First path component of the generated head branch name, which is
    /// otherwise `<prefix>/<name>-<timestamp>`.
    /// Defaults to `skill` for skill promotions and to the registry directory
    /// (`agent-types`, …) for everything else.
    #[serde(default)]
    pub head_branch_prefix: Option<String>,
    /// Name recorded as the commit author and committer.
    /// Takes effect only together with `commit_author_email`; with either half
    /// missing, no author is sent and GitHub attributes the commit to the
    /// account that owns the token.
    #[serde(default)]
    pub commit_author_name: Option<String>,
    /// Email recorded as the commit author and committer.
    /// See `commit_author_name` — both are required for either to apply.
    #[serde(default)]
    pub commit_author_email: Option<String>,
    /// Whether to fork the registry or push to it directly.
    #[serde(default)]
    pub mode: RegistryPromotionMode,
}

/// Operator-side gate over skill `env_passthrough` requests.
///
/// The skill manifest declares which host env vars the skill *wants*; this
/// policy is the operator's final say on which of those requests get
/// granted. Constructed from `[skills]` config at the call site in the
/// runtime; the resolution algorithm lives in `librefang-skills::loader`.
///
/// Resolution order (applied per-skill):
///
/// 1. Hard block: names in the built-in `FORBIDDEN_PASSTHROUGH` list
///    (`LD_PRELOAD`, `PYTHONPATH`, …) — never overridable.
/// 2. Hard block: names the kernel sets explicitly per-runtime
///    (`PATH`, `HOME`, `PYTHONIOENCODING`, …).
/// 3. Operator deny: names matching `denied_patterns` are dropped *unless*
///    listed in `per_skill_overrides[skill_name]`.
/// 4. Anything else is forwarded to the subprocess.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvPassthroughPolicy {
    /// Glob patterns that block matching env-var names regardless of skill
    /// manifest. Operators can override per-skill via `per_skill_overrides`.
    pub denied_patterns: Vec<String>,
    /// Per-skill explicit allow overrides. Keyed by skill manifest name.
    /// Cannot bypass the built-in `FORBIDDEN_PASSTHROUGH` hard block.
    pub per_skill_overrides: std::collections::HashMap<String, Vec<String>>,
}

impl EnvPassthroughPolicy {
    /// Construct a policy from a `[skills]` config block, or `None` when the
    /// config carries neither deny patterns nor per-skill overrides. Returning
    /// `None` lets the caller (and `KernelHandle::skill_env_passthrough_policy`)
    /// skip the operator-gate plumbing entirely — only the built-in
    /// `FORBIDDEN_PASSTHROUGH` and kernel-reserved hard blocks apply in that
    /// case. Note that `SkillsConfig::default()` ships with a non-empty deny
    /// list, so the default config still produces `Some(...)`; `None` only
    /// arises when an operator has explicitly cleared both fields.
    pub fn from_skills_config(cfg: &SkillsConfig) -> Option<Self> {
        if cfg.env_passthrough_denied_patterns.is_empty()
            && cfg.env_passthrough_per_skill.is_empty()
        {
            return None;
        }
        Some(Self {
            denied_patterns: cfg.env_passthrough_denied_patterns.clone(),
            per_skill_overrides: cfg.env_passthrough_per_skill.clone(),
        })
    }
}

fn default_env_passthrough_denied_patterns() -> Vec<String> {
    vec![
        "*_KEY".to_string(),
        "*_TOKEN".to_string(),
        "*_PASSWORD".to_string(),
        "*_SECRET".to_string(),
        "*_API_KEY".to_string(),
        "AWS_*".to_string(),
        "GITHUB_*".to_string(),
    ]
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            load_user: true,
            extra_dirs: Vec::new(),
            disabled: Vec::new(),
            env_passthrough_denied_patterns: default_env_passthrough_denied_patterns(),
            env_passthrough_per_skill: std::collections::HashMap::new(),
            registry_repo: None,
            promotion: RegistryPromotionConfig::default(),
        }
    }
}

/// Extensions & integrations configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ExtensionsConfig {
    /// Enable auto-reconnect for MCP integrations.
    pub auto_reconnect: bool,
    /// Maximum reconnect attempts before giving up.
    pub reconnect_max_attempts: u32,
    /// Maximum backoff duration in seconds.
    pub reconnect_max_backoff_secs: u64,
    /// Health check interval in seconds.
    pub health_check_interval_secs: u64,
}

impl Default for ExtensionsConfig {
    fn default() -> Self {
        Self {
            auto_reconnect: true,
            reconnect_max_attempts: 10,
            reconnect_max_backoff_secs: 300,
            health_check_interval_secs: 60,
        }
    }
}

/// Credential vault configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct VaultConfig {
    /// Whether the vault is enabled (auto-detected if vault.enc exists).
    pub enabled: bool,
    /// Custom vault file path (default: ~/.librefang/vault.enc).
    pub path: Option<PathBuf>,
    /// Whether to store the vault master key in the OS keyring
    /// (Linux Secret Service / macOS Keychain / Windows Credential Manager).
    ///
    /// `None` = use the platform default. macOS defaults to `false` because
    /// the Keychain ACL is per-binary signature: every `cargo build` produces
    /// a new signature and triggers a fresh "allow" prompt on daemon
    /// restart. Linux and Windows default to `true`.
    ///
    /// The env var `LIBREFANG_VAULT_NO_KEYRING=1` overrides this setting
    /// and forces the file-based fallback regardless of the config or
    /// platform default. The fallback path is resolved via
    /// `dirs::data_local_dir()`:
    /// - macOS: `~/Library/Application Support/librefang/.keyring`
    /// - Linux: `~/.local/share/librefang/.keyring`
    /// - Windows: `%LOCALAPPDATA%\librefang\.keyring`
    ///
    /// The file is AES-256-GCM-wrapped with an Argon2id-derived
    /// machine-fingerprint key and stored mode 0600.
    pub use_os_keyring: Option<bool>,
}

impl Default for VaultConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            path: None,
            use_os_keyring: None,
        }
    }
}

/// Agent binding — routes specific channel/account/peer patterns to agents.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentBinding {
    /// Target agent name or ID.
    pub agent: String,
    /// Match criteria (all specified fields must match).
    pub match_rule: BindingMatchRule,
}

/// Match rule for agent bindings. All specified (non-None) fields must match.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct BindingMatchRule {
    /// Channel type (e.g., "discord", "telegram", "slack").
    pub channel: Option<String>,
    /// Specific account/bot ID within the channel.
    pub account_id: Option<String>,
    /// Peer/user ID for DM routing.
    pub peer_id: Option<String>,
    /// Guild/server ID (Discord/Slack).
    pub guild_id: Option<String>,
    /// Role-based routing (user must have at least one).
    #[serde(default)]
    pub roles: Vec<String>,
}

impl BindingMatchRule {
    /// Calculate specificity score for binding priority ordering.
    /// Higher = more specific = checked first.
    pub fn specificity(&self) -> u32 {
        let mut score = 0u32;
        if self.peer_id.is_some() {
            score += 8;
        }
        if self.guild_id.is_some() {
            score += 4;
        }
        if !self.roles.is_empty() {
            score += 2;
        }
        if self.account_id.is_some() {
            score += 2;
        }
        if self.channel.is_some() {
            score += 1;
        }
        score
    }

    /// Returns true when every specified (non-`None` / non-empty) field of this rule matches the supplied context.
    /// Unset fields act as wildcards, and `roles` matches when the rule's role list is empty or intersects the provided roles.
    /// This is the single source of truth for binding matching, shared by the inbound channel router and the outbound `channel_send` mirror's owner resolution so the two can never drift.
    pub fn matches(
        &self,
        channel: &str,
        account_id: Option<&str>,
        peer_id: &str,
        guild_id: Option<&str>,
        roles: &[String],
    ) -> bool {
        // All specified fields must match.
        if let Some(ref ch) = self.channel {
            if ch.as_str() != channel {
                return false;
            }
        }
        if let Some(ref acc) = self.account_id {
            match account_id {
                Some(ctx_acc) => {
                    if acc.as_str() != ctx_acc {
                        return false;
                    }
                }
                None => return false,
            }
        }
        if let Some(ref pid) = self.peer_id {
            if pid.as_str() != peer_id {
                return false;
            }
        }
        if let Some(ref gid) = self.guild_id {
            match guild_id {
                Some(ctx_gid) => {
                    if gid.as_str() != ctx_gid {
                        return false;
                    }
                }
                None => return false,
            }
        }
        if !self.roles.is_empty() {
            // User must have at least one of the specified roles.
            let has_role = self
                .roles
                .iter()
                .any(|r| roles.iter().any(|cr| cr.as_str() == r.as_str()));
            if !has_role {
                return false;
            }
        }
        true
    }
}

/// Broadcast config — send same message to multiple agents.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct BroadcastConfig {
    /// Broadcast strategy.
    pub strategy: BroadcastStrategy,
    /// Map of peer_id -> list of agent names to receive the message.
    pub routes: HashMap<String, Vec<String>>,
}

/// Broadcast delivery strategy.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum BroadcastStrategy {
    /// Send to all agents simultaneously.
    #[default]
    Parallel,
    /// Send to agents one at a time in order.
    Sequential,
}

/// Auto-reply engine configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct AutoReplyConfig {
    /// Enable auto-reply engine. Default: false.
    pub enabled: bool,
    /// Max concurrent auto-reply tasks. Default: 3.
    pub max_concurrent: usize,
    /// Default timeout per reply in seconds. Default: 120.
    pub timeout_secs: u64,
    /// Patterns that suppress auto-reply (e.g., "/stop", "/pause").
    pub suppress_patterns: Vec<String>,
}

impl Default for AutoReplyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_concurrent: 3,
            timeout_secs: 120,
            suppress_patterns: vec!["/stop".to_string(), "/pause".to_string()],
        }
    }
}

/// File-based input inbox configuration.
///
/// When enabled, the kernel polls a directory for text files and dispatches
/// their contents as messages to agents.  Files are moved to a `processed/`
/// subdirectory after delivery.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct InboxConfig {
    /// Enable inbox watcher. Default: false.
    pub enabled: bool,
    /// Directory to watch. Default: `~/.librefang/inbox/`
    pub directory: Option<String>,
    /// Poll interval in seconds. Default: 5.
    pub poll_interval_secs: u64,
    /// Default agent name to send files to when no `agent:` directive is found.
    pub default_agent: Option<String>,
}

impl Default for InboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            directory: None,
            poll_interval_secs: 5,
            default_agent: None,
        }
    }
}

/// Default OTLP gRPC endpoint — matches the port the bundled observability
/// stack (Tempo / OTel collector) binds when
/// `auto_start_observability_stack = true`.
pub const DEFAULT_OTLP_ENDPOINT: &str = "http://localhost:4317";

/// Telemetry / observability configuration.
///
/// ```toml
/// [telemetry]
/// enabled = true                              # OpenTelemetry OTLP tracing
/// otlp_endpoint = "http://localhost:4317"
/// service_name = "librefang"
/// sample_rate = 1.0
/// prometheus_enabled = true                   # Prometheus metrics at /api/metrics
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct TelemetryConfig {
    /// Enable OpenTelemetry OTLP tracing export.
    pub enabled: bool,
    /// OTLP gRPC endpoint (default: "http://localhost:4317").
    pub otlp_endpoint: String,
    /// Service name reported to the OTel collector.
    pub service_name: String,
    /// Trace sampling rate (0.0 to 1.0). Default: 1.0 (sample everything).
    pub sample_rate: f64,
    /// Enable Prometheus metrics endpoint at /api/metrics.
    pub prometheus_enabled: bool,
    /// Auto-start the bundled observability Docker stack (Grafana, Prometheus,
    /// Tempo, OTel collector) on daemon boot. Default: `false`.
    ///
    /// Off by default because spinning up four containers on every `librefang
    /// start` is a strong implicit side-effect — operators usually prefer
    /// `librefang start` to leave the host untouched. Existing dashboards /
    /// custom OTel collectors keep working as long as `otlp_endpoint` points
    /// at them; the stack is only useful for the bundled local view.
    ///
    /// Issue #3136.
    pub auto_start_observability_stack: bool,
    /// Emit `x-librefang-{agent,session,step}-id` HTTP headers on outbound
    /// OpenAI-compatible LLM requests so observability sidecars (logging
    /// gateways, audit proxies, OTel collectors that shape spans from request
    /// metadata) can correlate request log records to the originating agent /
    /// session / agent-loop iteration without parsing the JSON body.
    /// Default: `true`.
    ///
    /// Set to `false` to suppress all three headers wire-side regardless of
    /// whether the kernel populated `CompletionRequest`'s caller-id fields.
    /// Useful for operators with strict zero-egress policies (regulated
    /// tenants, EU healthcare) who want no LibreFang-internal identifiers
    /// crossing the upstream-provider boundary, even though the IDs are
    /// opaque UUIDs / integers and carry no PII.
    ///
    /// Currently consulted only by the OpenAI-compatible driver. Other
    /// drivers (Anthropic, Gemini, Bedrock, Vertex, ChatGPT, Copilot,
    /// Claude Code, Codex, Gemini CLI, Qwen Code) do not emit these headers
    /// today; when they grow per-driver header-emission support, they will
    /// honour the same flag.
    pub emit_caller_trace_headers: bool,
}

impl TelemetryConfig {
    /// Whether OTLP exporter init should be skipped because no collector is
    /// reachable. Returns `true` when:
    ///
    /// - `otlp_endpoint` is empty (operator opted out), OR
    /// - `otlp_endpoint` is the default `http://localhost:4317` AND the bundled
    ///   observability stack is not actually running — either the operator
    ///   didn't opt in (`auto_start_observability_stack = false`), or they
    ///   opted in but startup failed (Docker missing, port conflict, compose
    ///   error). In both cases nothing listens on 4317 and the
    ///   `BatchSpanProcessor` would spam `ConnectionRefused` every export
    ///   interval.
    ///
    /// `stack_running` reflects the runtime fact, not the config intent — call
    /// sites pass `Some(handle).is_some()` (or equivalent) after attempting
    /// startup. Operators with an external collector on the default port
    /// should set `otlp_endpoint` to the collector's address to opt back in;
    /// the bundled-stack opt-in only helps when the stack actually comes up.
    pub fn otlp_export_disabled(&self, stack_running: bool) -> bool {
        if self.otlp_endpoint.is_empty() {
            return true;
        }
        self.otlp_endpoint == DEFAULT_OTLP_ENDPOINT && !stack_running
    }
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            otlp_endpoint: DEFAULT_OTLP_ENDPOINT.to_string(),
            service_name: "librefang".to_string(),
            sample_rate: 1.0,
            prometheus_enabled: true,
            auto_start_observability_stack: false,
            emit_caller_trace_headers: true,
        }
    }
}

/// Configuration for prompt versioning and A/B testing.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct PromptIntelligenceConfig {
    /// Enable prompt versioning and A/B testing. Default: false.
    pub enabled: bool,
    /// Retained for compatibility; effectively always `true`.
    /// The SHA-256 `content_hash` is load-bearing — it drives prompt-version dedup and is stored NOT NULL — so it is always computed regardless of this flag.
    /// Setting it to `false` is ignored and logs a warning at boot.
    /// Default: true.
    pub hash_prompts: bool,
    /// Maximum number of versions to keep per agent. Default: 50.
    pub max_versions_per_agent: u32,
}

impl Default for PromptIntelligenceConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            hash_prompts: true,
            max_versions_per_agent: 50,
        }
    }
}

/// Canvas (Agent-to-UI) configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct CanvasConfig {
    /// Enable canvas tool. Default: false.
    pub enabled: bool,
    /// Max HTML size in bytes. Default: 512KB.
    pub max_html_bytes: usize,
    /// Allowed HTML tags (empty = all safe tags allowed).
    #[serde(default)]
    pub allowed_tags: Vec<String>,
}

impl Default for CanvasConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_html_bytes: 512 * 1024,
            allowed_tags: Vec::new(),
        }
    }
}

/// Shell/exec security mode.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ExecSecurityMode {
    /// Block all shell execution.
    #[serde(alias = "none", alias = "disabled")]
    Deny,
    /// Only allow commands in safe_bins or allowed_commands.
    #[default]
    #[serde(alias = "restricted")]
    Allowlist,
    /// Allow all commands (unsafe, dev only).
    #[serde(alias = "allow", alias = "all", alias = "unrestricted")]
    Full,
}

/// Shell/exec security policy.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ExecPolicy {
    /// Security mode: "deny" blocks all, "allowlist" only allows listed,
    /// "full" allows all (unsafe, dev only).
    pub mode: ExecSecurityMode,
    /// Commands that bypass allowlist (stdin-only utilities).
    pub safe_bins: Vec<String>,
    /// Opt-in: in `allowlist` mode, let a `shell_exec` whose every base
    /// command is a declared `safe_bin` also skip the human-approval prompt.
    /// Default `false` preserves today's posture — `safe_bins` membership only
    /// satisfies the allowlist gate, and an approved-but-required tool still
    /// prompts. When `true`, a command like `env` (every chained base in
    /// `safe_bins`) executes without prompting, while any non-safe base
    /// (e.g. `env; curl …`) still routes through approval.
    ///
    /// Security trade-off when enabling: you are replacing the per-command approval prompt with the argument-blind allowlist + dangerous-command denylist.
    /// So a read-capable `safe_bin` (`cat`, `tail`, `head`) can read arbitrary files into the agent's context with no prompt — only put a binary in `safe_bins` if you accept that for *any* arguments.
    /// Never put a shell wrapper (`sh`, `bash`, `zsh`) in `safe_bins`: it would let the outer base pass while the real command hides in `-c "…"`.
    /// (The skip is gated to a strict subset of the execution allowlist — metacharacters and wrappers are still rejected — but the approval prompt is gone.)
    #[serde(default)]
    pub safe_bins_skip_approval: bool,
    /// Whether `mode = "full"` also waives the global `approval.require_approval` list for `shell_exec`.
    ///
    /// Default `true` preserves the historical coupling, and the default is deliberately NOT flipped (#6594).
    /// Two facts make a flipped default a breaking change for ordinary installs: `ApprovalPolicy::default()` puts `shell_exec` in `require_approval`, and `Kernel::spawn` promotes any standalone agent whose `capabilities.tools` contains `shell_exec` or `*` and which declares no `exec_policy` to `mode = "full"`.
    /// So on a default install this waiver is the only reason ordinary agents run shell commands unattended, and flipping it would make every install prompt on every command.
    ///
    /// Set `false` to hold both positions at once — unrestricted commands that still prompt.
    /// `Full` then waives only allowlist *validation*, and `require_approval` is honoured exactly as it is for any other mode.
    /// This overrides a coupling that was deliberate rather than accidental: `Full` skipping the approval queue was documented behaviour, and `false` narrows `Full` to what its name describes — a command-validation mode — leaving who-must-confirm to `[approval]`.
    ///
    /// Independent of this flag in both positions: a per-user RBAC `NeedsApproval` still forces the approval queue, and the dangerous-command denylist still screens every command under `full`.
    #[serde(default = "default_full_mode_skips_approval")]
    pub full_mode_skips_approval: bool,
    /// Global command allowlist (when mode = allowlist).
    pub allowed_commands: Vec<String>,
    /// Commands that are refused in every mode, e.g. `["git"]` to let an agent run anything except git (#8536).
    ///
    /// Applies to `shell_exec` and `process_start` under both `allowlist` and `full`, and wins over `safe_bins` and `allowed_commands`.
    /// Entries are bare executable names; matching ignores ASCII case, a leading directory (`/usr/bin/git`), quoting (`"git"`, `g\it`) and a Windows `.exe` / `.cmd` / `.bat` / `.com` suffix.
    /// A command is refused when a denied name sits in command position in any segment of a chain, pipeline, subshell or command substitution, when it follows a prefix runner such as `env`, `sudo`, `nohup`, `timeout` or `xargs`, or when it appears anywhere in the arguments of a shell wrapper (`bash -c "…"`, `cmd /c …`).
    ///
    /// This guards against an agent reaching for the command, not against an agent determined to evade it: a script file, an interpreter (`python -c`), `find -exec`, an alias, or a command name assembled in a variable is not inspected.
    /// When that matters, use `mode = "allowlist"`, or remove the binary from the daemon's `PATH`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_commands: Vec<String>,
    /// Environment variables explicitly allowed to pass through to `shell_exec`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_env_vars: Vec<String>,
    /// Max execution timeout in seconds. Default: 30.
    pub timeout_secs: u64,
    /// Max output size in bytes. Default: 100KB.
    pub max_output_bytes: usize,
    /// No-output idle timeout in seconds. When > 0, kills processes that
    /// produce no stdout/stderr output for this duration. Default: 30.
    #[serde(default = "default_no_output_timeout")]
    pub no_output_timeout_secs: u64,
}

fn default_no_output_timeout() -> u64 {
    30
}

fn default_full_mode_skips_approval() -> bool {
    true
}

impl Default for ExecPolicy {
    fn default() -> Self {
        Self {
            mode: ExecSecurityMode::default(),
            safe_bins: vec![
                "sleep", "true", "false", "cat", "sort", "uniq", "cut", "tr", "head", "tail", "wc",
                "date", "echo", "printf", "basename", "dirname", "pwd", "env",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            safe_bins_skip_approval: false,
            full_mode_skips_approval: default_full_mode_skips_approval(),
            allowed_commands: Vec::new(),
            denied_commands: Vec::new(),
            allowed_env_vars: Vec::new(),
            timeout_secs: 30,
            max_output_bytes: 100 * 1024,
            no_output_timeout_secs: default_no_output_timeout(),
        }
    }
}

// ---------------------------------------------------------------------------
// Gap 2: No-output idle timeout for subprocess sandbox
// ---------------------------------------------------------------------------

/// Reason a subprocess was terminated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminationReason {
    /// Process exited normally.
    Exited(i32),
    /// Absolute timeout exceeded.
    AbsoluteTimeout,
    /// No output timeout exceeded.
    NoOutputTimeout,
}

// ---------------------------------------------------------------------------
// Gap 3: Auth profile rotation — multi-key per provider
// ---------------------------------------------------------------------------

/// A named authentication profile for a provider.
///
/// Multiple profiles can be configured per provider to enable key rotation
/// when one key gets rate-limited or has billing issues.
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AuthProfile {
    /// Profile name (e.g., "primary", "secondary").
    pub name: String,
    /// Environment variable holding the API key.
    pub api_key_env: String,
    /// Priority (lower = preferred). Default: 0.
    #[serde(default)]
    pub priority: u32,
}

/// SECURITY: Custom Debug impl redacts env var name.
impl std::fmt::Debug for AuthProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthProfile")
            .field("name", &self.name)
            .field("api_key_env", &"<redacted>")
            .field("priority", &self.priority)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Gap 5: Docker sandbox maturity
// ---------------------------------------------------------------------------

/// Docker sandbox activation mode.
///
/// **Not wired into tool dispatch.** Nothing in the daemon matches on this value: `shell_exec` and `process_start` run as subprocesses on the daemon host whatever it is set to, and the only way into a container remains the separate `docker_exec` tool the model chooses for itself (#8220).
/// The rest of `[docker]` — `enabled`, `scope`, `reuse_cool_secs`, `idle_timeout_secs`, `max_age_secs`, and the image / limits — is live and governs `docker_exec`'s containers.
/// [`Self::is_wired_into_dispatch`] is the single source of truth for that, and the kernel warns at boot when a mode that does nothing is configured.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DockerSandboxMode {
    /// Docker sandbox disabled.
    #[default]
    Off,
    /// Only use Docker for non-main agents.
    NonMain,
    /// Use Docker for all agents.
    All,
}

impl DockerSandboxMode {
    /// The mode's wire name, as it is written in `config.toml`.
    pub fn as_str(self) -> &'static str {
        match self {
            DockerSandboxMode::Off => "off",
            DockerSandboxMode::NonMain => "non_main",
            DockerSandboxMode::All => "all",
        }
    }

    /// Whether selecting this mode actually changes where a tool call runs.
    ///
    /// Only `Off` does today, in the degenerate sense that it asks for nothing: no execution path matches on `[docker] mode`, so `non_main` and `all` are configuration an operator can set, read back from `GET /api/config`, and get nothing from (#8220).
    /// Callers use this to warn an operator whose configuration is being silently ignored — the boot warning in `librefang-kernel`'s `boot.rs`.
    ///
    /// Written as an exhaustive match rather than a comparison against `Off` so that adding a variant, or wiring an existing one into dispatch, forces this answer to be revisited instead of inheriting a default.
    /// This mirrors [`crate::tool_exec::BackendKind::is_wired_into_dispatch`], which carries the same shape for the same reason (#8221) — the two gaps are adjacent and an operator reaching for OS-level isolation can land on either.
    pub fn is_wired_into_dispatch(self) -> bool {
        match self {
            DockerSandboxMode::Off => true,
            DockerSandboxMode::NonMain | DockerSandboxMode::All => false,
        }
    }
}

/// Docker container lifecycle scope.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DockerScope {
    /// Container per (agent, session), reused by every tool call in that session.
    #[default]
    Session,
    /// Container per agent, reused across that agent's sessions.
    Agent,
    /// Container per (config, workspace), reused by any agent that mounts the same workspace.
    Shared,
}

// ---------------------------------------------------------------------------
// Gap 6: Typing indicator modes
// ---------------------------------------------------------------------------

/// Typing indicator behavior mode.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TypingMode {
    /// Send typing indicator immediately on message receipt (default).
    #[default]
    Instant,
    /// Send typing indicator only when first text delta arrives.
    Message,
    /// Send typing indicator only during LLM reasoning.
    Thinking,
    /// Never send typing indicators.
    Never,
}

// ---------------------------------------------------------------------------
// Gap 7: Thinking level support
// ---------------------------------------------------------------------------

/// The built-in reasoning-effort tokens LibreFang's own drivers and
/// documentation name — the industry-convergent superset.
///
/// Not a whitelist and not an offer: the set a model actually accepts is
/// catalog data ([`crate::model_catalog::ModelCatalogEntry::supported_efforts`]),
/// and a request outside it is coerced to the nearest supported rung (#8591).
/// `provider-default` is deliberately absent: it is the **absence** of a
/// value, not a level. This constant exists for `canonical_reasoning_rank`
/// (the coercion distance measure), `is_canonical`, and the tests that pin the
/// legacy wire spellings. Providers carry rungs this list does not name (a
/// gateway may declare others), which is why selection surfaces must read the
/// catalog rather than this array.
pub const CANONICAL_REASONING_EFFORTS: [&str; 7] =
    ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// The tokens every driver knew before #8591 introduced the open vocabulary.
///
/// A request may safely keep one of these when it is re-targeted at a model
/// whose catalog entry declares nothing, because each driver already has a
/// wire spelling for them. The newer rungs (`minimal`, `medium`, `xhigh`) are
/// only meaningful against a model that *declared* them, so they must not leak
/// across a failover onto an undeclared model (#8616 review).
pub const LEGACY_REASONING_EFFORTS: [&str; 4] = ["none", "low", "high", "max"];

/// How hard the model should reason on a turn (#7946, #8591).
///
/// `budget_tokens` cannot express two things operators need.
/// It cannot say "do not reason at all" — a sub-1024 budget merely omits the opt-in, which leaves a model that reasons by default (every DeepSeek V4 id) reasoning anyway — and it cannot reach rungs other providers name differently (`xhigh`, `minimal`), because the bucket mapping in the OpenAI-compatible driver tops out at `high`.
/// This type is the direct control: it names the provider's own token, and each driver puts that token on the wire.
///
/// **Why a validated string and not an extended enum** (#8591):
/// the vocabulary is per-model *data* — declared by the catalog entry
/// (`ModelCatalogEntry::supported_efforts`) or by the gateway behind it — and
/// the requirement is that the chosen token travels verbatim.
/// An enum would have to enumerate every provider's rungs and would fold every
/// token it does not know; a new token would need a LibreFang release plus
/// driver changes, which is exactly the primitive behaviour this type fixes.
/// The price of the string form is that validation is structural (non-empty,
/// bounded, no whitespace) rather than a closed-set rejection — the closed set
/// is per-model and enforced where the model is known: the catalog's declared
/// policy coerces a token outside it to the nearest supported rung, with a
/// warning, before the wire.
///
/// **Naming note**: the type keeps the name `ReasoningMode` from #7946 while
/// the user-facing key is `reasoning_effort` (#8591) — the public surfaces
/// (TOML, REST, WS) use the effort spelling and accept `reasoning_mode` as a
/// deprecated alias; renaming the Rust type would churn ~50 call sites in
/// driver wire code for no wire-visible change.
///
/// The four pre-#8591 spellings (`none` / `low` / `high` / `max`) remain valid
/// and keep their per-family wire spellings; `none` keeps its exact
/// "explicit non-think toggle" semantics, and `unset` still means "no mode,
/// fall back to the `budget_tokens` bucket".
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(try_from = "String")]
#[schemars(transparent)]
pub struct ReasoningMode(String);

/// Longest accepted reasoning token. The longest real rung this codebase knows
/// is `minimal`; the bound exists so a malformed config cannot smuggle an
/// unbounded string into logs / wire bodies, not to police vocabulary.
const MAX_REASONING_MODE_LEN: usize = 32;

impl ReasoningMode {
    /// Validate and wrap a provider reasoning token.
    ///
    /// Structural validation only — the vocabulary is per-model and
    /// catalog-declared, so this deliberately does not reject a token merely
    /// because LibreFang has never heard of it. What it does reject is input
    /// that cannot be a token: empty, over-long, or carrying whitespace /
    /// control characters. Accepted tokens are trimmed and ASCII-lowercased,
    /// because every provider effort vocabulary this type spells on the wire
    /// is lowercase.
    pub fn new(token: impl Into<String>) -> Result<Self, String> {
        let token = token.into();
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err("reasoning mode must not be empty".to_string());
        }
        if trimmed.len() > MAX_REASONING_MODE_LEN {
            return Err(format!(
                "reasoning mode must be at most {MAX_REASONING_MODE_LEN} characters, got {}",
                trimmed.len()
            ));
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        {
            return Err(format!(
                "reasoning mode {trimmed:?} must be a single token (ASCII letters, digits, '-', '_', '.')"
            ));
        }
        // Provider effort vocabularies are lowercase (#8616 review): `"High"`
        // must land on the same rung as `"high"` rather than rank as a
        // non-canonical token and fall to the floor during coercion.
        Ok(Self(trimmed.to_ascii_lowercase()))
    }

    /// The mode's canonical string, identical to its serde representation.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is the explicit non-think toggle.
    ///
    /// `none` is the only token with driver-side off semantics; every other
    /// token, known or not, is passed through as an effort.
    pub fn is_none(&self) -> bool {
        self.0 == "none"
    }

    /// Whether this token is one of the pre-#8591 / canonical rungs.
    pub fn is_canonical(&self) -> bool {
        CANONICAL_REASONING_EFFORTS.contains(&self.0.as_str())
    }

    /// Do not reason — the wire-level "non-think" toggle.
    pub fn none() -> Self {
        Self("none".to_string())
    }

    /// Reason briefly.
    pub fn low() -> Self {
        Self("low".to_string())
    }

    /// Reason at the provider's normal full effort.
    pub fn high() -> Self {
        Self("high".to_string())
    }

    /// Reason at the provider's highest available effort.
    pub fn max() -> Self {
        Self("max".to_string())
    }
}

impl TryFrom<String> for ReasoningMode {
    type Error = String;

    fn try_from(token: String) -> Result<Self, Self::Error> {
        Self::new(token)
    }
}

impl std::fmt::Display for ReasoningMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The canonical rank of a reasoning-effort token, used for coercion.
///
/// The canonical superset is `none | minimal | low | medium | high | xhigh |
/// max` — the industry-convergent vocabulary (OpenRouter / LiteLLM / Vercel).
/// `None` for a token outside the superset, which is legal: a model may declare
/// gateway-specific rungs. Such a token can never be a coercion *source*
/// distance target, only a target when the policy says so.
pub fn canonical_reasoning_rank(token: &str) -> Option<usize> {
    CANONICAL_REASONING_EFFORTS.iter().position(|t| *t == token)
}

/// How a model's reasoning-effort capability is declared, and how a request
/// outside that declaration is coerced (#8591).
///
/// Mirrors the shape the comparative study settles on (OpenRouter's per-model
/// metadata): [`Self::supported_efforts`] is the authoritative set,
/// [`Self::default_effort`] names the model's own default for selection
/// surfaces, [`Self::off_allowed`] says whether reasoning can be turned off,
/// and [`Self::mandatory`] says the model always reasons.
///
/// An entry that declares nothing (`supported_efforts` empty) is **undeclared**
/// — not "supports everything": [`Self::coerce`] constrains a request to the
/// four pre-#8591 rungs (`none` / `low` / `high` / `max`), which every driver
/// can carry, so a rung only a declared entry offers (`minimal`, `medium`,
/// `xhigh`) cannot be retargeted onto a model that never published it. Budget-based
/// families (Gemini 2.5, legacy Anthropic, Qwen with a budget control) live in
/// that state by design: their control is `budget_tokens`, never the enum, and
/// the two are never emitted together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ReasoningEffortPolicy {
    /// The graded effort tokens the model accepts, verbatim. `none` may be
    /// listed, but [`Self::off_allowed`] is the authoritative bit for off.
    /// Empty = undeclared.
    pub supported_efforts: Vec<String>,
    /// The model's own default rung, when the provider publishes one.
    ///
    /// Informational for selection surfaces and the fallback coercion target
    /// for a request outside the canonical vocabulary; it is **not** sent when
    /// the caller left the effort unset — absence means "provider default".
    pub default_effort: Option<String>,
    /// Whether the model can be told not to reason (`none`). Default `true`.
    pub off_allowed: bool,
    /// Whether reasoning is mandatory (the model always reasons, e.g. R1-like
    /// ids). `true` removes `none` from the offer exactly like
    /// `off_allowed = false`. Default `false`.
    pub mandatory: bool,
}

impl Default for ReasoningEffortPolicy {
    fn default() -> Self {
        Self {
            supported_efforts: Vec::new(),
            default_effort: None,
            off_allowed: true,
            mandatory: false,
        }
    }
}

/// The result of applying a model's [`ReasoningEffortPolicy`] to a requested
/// token: the token that may go on the wire, plus the original when it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffortCoercion {
    /// The effective token — always inside the declared set, or inside the
    /// four legacy rungs when the policy is undeclared.
    pub effective: ReasoningMode,
    /// `Some(original)` when the request was coerced, for the caller's warning.
    pub coerced_from: Option<String>,
}

impl ReasoningEffortPolicy {
    /// Whether this policy declares a vocabulary at all.
    ///
    /// A non-empty `supported_efforts` is the declaration; a lone
    /// `default_effort` is informational (an entry may publish its default
    /// without enumerating the rungs), so it does not turn an unknown model
    /// into a declared one.
    pub fn is_declared(&self) -> bool {
        !self.supported_efforts.is_empty()
    }

    /// Whether `none` may be requested. False when the model has no off
    /// toggle (`off_allowed = false`) or reasons unconditionally (`mandatory`).
    pub fn none_allowed(&self) -> bool {
        self.off_allowed && !self.mandatory
    }

    /// The graded tokens (everything but `none`), in declared order.
    ///
    /// Structurally invalid declarations are skipped. `supported_efforts` is
    /// operator/catalog data and may come from a hand-edited
    /// `model_overrides.json` or a custom model; a token such as
    /// `"high effort"` cannot be put on the wire at all, so treating it as a
    /// rung would only panic the coercion or emit a malformed request. This
    /// is non-destructive: the raw declaration is left for display, while the
    /// selection surface offers only tokens the wire can carry.
    pub fn graded_efforts(&self) -> Vec<&str> {
        self.supported_efforts
            .iter()
            .map(String::as_str)
            .filter(|t| *t != "none" && ReasoningMode::new(*t).is_ok())
            .collect()
    }

    /// The lowest graded rung, by canonical rank; the first declared one when
    /// none of them is canonical. This is the coercion target for `none` on a
    /// model that cannot be switched off.
    pub fn min_graded(&self) -> Option<&str> {
        self.graded_efforts()
            .into_iter()
            .min_by_key(|t| canonical_reasoning_rank(t).unwrap_or(usize::MAX))
    }

    /// What a UI should offer for this model: the graded tokens plus `none`
    /// when the model allows it. Empty when the policy is undeclared — an
    /// undeclared model must not be offered a rung on the strength of a guess.
    pub fn offered(&self) -> Vec<String> {
        if !self.is_declared() {
            return Vec::new();
        }
        // Only tokens that pass the same structural validation every request
        // token must pass: offering `"high effort"` in a picker would only
        // produce a request the API boundary rejects.
        let mut out: Vec<String> = self
            .graded_efforts()
            .into_iter()
            .map(str::to_string)
            .collect();
        if self.none_allowed() {
            out.insert(0, "none".to_string());
        }
        out
    }

    /// Coerce a requested token to what this model accepts (#8591, #8616
    /// review).
    ///
    /// Rules, in order:
    /// 1. Undeclared policy → constrain to the four pre-#8591 rungs
    ///    (`none`, `low`, `high`, `max`), which every driver can carry, using
    ///    the same nearest-rung rule below. An undeclared model is not
    ///    "supports everything": a rung only a declared entry offers
    ///    (`minimal`, `medium`, `xhigh`) must not reach a wire that never
    ///    published it.
    /// 2. `none` on a model that cannot be switched off → the lowest graded
    ///    rung (`none` is not offered at all on such a model).
    /// 3. A token inside the set → itself, verbatim.
    /// 4. A token outside the set → the **nearest** supported rung by canonical
    ///    distance, ties resolved downward (`xhigh` → `high`), which is the
    ///    Vercel / LiteLLM pattern; a token outside the canonical vocabulary
    ///    falls back to `default_effort`, else the lowest rung.
    pub fn coerce(&self, requested: &ReasoningMode) -> EffortCoercion {
        if !self.is_declared() {
            // The legacy rungs as a declared policy, so the rules below apply
            // unchanged. The model's `off_allowed` / `mandatory` bits still
            // shape the `none` case.
            let legacy = ReasoningEffortPolicy {
                supported_efforts: LEGACY_REASONING_EFFORTS
                    .iter()
                    .map(|t| (*t).to_string())
                    .collect(),
                default_effort: self.default_effort.clone(),
                off_allowed: self.off_allowed,
                mandatory: self.mandatory,
            };
            return legacy.coerce(requested);
        }

        let verbatim = |r: &ReasoningMode| EffortCoercion {
            effective: r.clone(),
            coerced_from: None,
        };
        // `to` comes from `supported_efforts`, which is operator/catalog data:
        // a custom model or `model_overrides.json` can declare a string that
        // is not a token (`"high effort"`). Coercion must never panic on that
        // input — a malformed declaration degrades to the requested token,
        // which is itself structurally valid by construction.
        let coerced = |to: &str, from: &ReasoningMode| match ReasoningMode::new(to) {
            Ok(effective) => EffortCoercion {
                effective,
                coerced_from: Some(from.as_str().to_string()),
            },
            Err(_) => verbatim(from),
        };

        if requested.is_none() {
            if self.none_allowed() {
                return verbatim(requested);
            }
            // The model cannot be turned off: asking for `none` is a request
            // for "as little as possible", which is the lowest graded rung.
            return match self.min_graded() {
                Some(min) => coerced(min, requested),
                // A set that declares only `none` while forbidding it is
                // contradictory; `none` is inside the set, so it still goes.
                None => verbatim(requested),
            };
        }

        if self
            .supported_efforts
            .iter()
            .any(|t| t == requested.as_str())
        {
            return verbatim(requested);
        }

        let target = self.nearest_graded(requested.as_str());
        match target {
            Some(t) => coerced(t, requested),
            // Declared but with no usable target: the requested token is the
            // only thing left; the driver decides whether its wire can carry
            // it (e.g. Anthropic's legacy map).
            None => verbatim(requested),
        }
    }

    /// The supported graded token closest to `token` by canonical distance.
    ///
    /// Ties resolve to the lower rung (`xhigh` with only `high` and `max`
    /// available → `high`), and a token outside the canonical vocabulary
    /// prefers `default_effort` when that is supported, else the lowest rung.
    fn nearest_graded(&self, token: &str) -> Option<&str> {
        let graded = self.graded_efforts();
        let Some(rank) = canonical_reasoning_rank(token) else {
            // Not a canonical token: we cannot measure distance. Prefer the
            // model's own default, then the floor.
            if let Some(default) = self.default_effort.as_deref() {
                if graded.contains(&default) {
                    return Some(default);
                }
            }
            return self.min_graded();
        };
        graded
            .into_iter()
            .filter_map(|t| canonical_reasoning_rank(t).map(|r| (t, r)))
            .min_by_key(|(_, r)| (r.abs_diff(rank), *r))
            .map(|(t, _)| t)
    }

    /// Resolve the effort to send after a request is re-targeted at another model — a failover slot, a session model switch (#8616 review).
    ///
    /// Reusing the primary model's token is wrong: the new model may declare a narrower set, or nothing at all, so a rung only the primary declared (`xhigh`, `medium`, `minimal`) must not leak onto its wire.
    /// This is exactly [`Self::coerce`], so a model reached through failover gets the same effort it would get as the primary: a declared policy coerces to its nearest declared rung, and an undeclared one to the nearest of the four pre-#8591 rungs every driver can carry.
    pub fn resolve_for_model_switch(&self, requested: &ReasoningMode) -> ReasoningMode {
        self.coerce(requested).effective
    }
}

/// A per-call reasoning override, resolved from the request body before it
/// reaches the kernel (#7946).
///
/// Not a config field — it is the shape the per-message API's two override
/// keys collapse into, so that everything below the HTTP boundary threads one
/// value instead of two that can disagree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ThinkingOverride {
    /// No per-call override: use the agent manifest, else the global config.
    #[default]
    Inherit,
    /// Legacy `thinking: true`.
    /// Ensures reasoning is requested at the inherited budget without pinning a mode.
    Enable,
    /// Legacy `thinking: false`.
    /// Clears the manifest's thinking config for this turn.
    Disable,
    /// An explicit `reasoning_effort` from the caller.
    Mode(ReasoningMode),
}

impl ThinkingOverride {
    /// Collapse the per-message API's two override keys into one value.
    ///
    /// `reasoning_effort` wins over the older boolean when a caller sends both: it is
    /// strictly more specific, and a client that has learned to send it is not also
    /// relying on the boolean to mean something different.
    pub fn resolve(thinking: Option<bool>, reasoning_effort: Option<ReasoningMode>) -> Self {
        match (reasoning_effort, thinking) {
            (Some(mode), _) => ThinkingOverride::Mode(mode),
            (None, Some(true)) => ThinkingOverride::Enable,
            (None, Some(false)) => ThinkingOverride::Disable,
            (None, None) => ThinkingOverride::Inherit,
        }
    }
}

impl From<Option<bool>> for ThinkingOverride {
    fn from(thinking: Option<bool>) -> Self {
        ThinkingOverride::resolve(thinking, None)
    }
}

/// Extended thinking configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ThinkingConfig {
    /// Maximum tokens for thinking (budget).
    pub budget_tokens: u32,
    /// Whether to stream thinking tokens to the client.
    pub stream_thinking: bool,
    /// Explicit reasoning effort (#7946).
    ///
    /// When set it wins over the [`Self::budget_tokens`] bucket mapping for
    /// drivers that honour it; when `None` the budget bucket is used, which is
    /// the pre-#7946 behaviour.
    ///
    /// The value is the provider-facing effort token (`#8591`): the four
    /// pre-existing spellings plus whatever the model's catalog entry declares
    /// (`xhigh`, `medium`, `minimal`, …), passed to the wire verbatim.
    ///
    /// The TOML key is `reasoning_effort`; `reasoning_mode` — the key this
    /// field shipped under during #7946 — is accepted as a deprecated alias so
    /// existing manifests keep loading unchanged (#8591). A table carrying
    /// both keys fails to deserialize as a duplicate field rather than
    /// silently choosing one.
    #[serde(default, alias = "reasoning_mode")]
    pub reasoning_effort: Option<ReasoningMode>,
}

impl Default for ThinkingConfig {
    fn default() -> Self {
        Self {
            budget_tokens: 10_000,
            stream_thinking: false,
            reasoning_effort: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Gap 8: Structured output / response format
// ---------------------------------------------------------------------------

/// Desired response format from the LLM.
///
/// - `Text` — default free-form text (no constraint).
/// - `Json` — ask the model to respond with valid JSON (`json_object` mode).
/// - `JsonSchema` — constrain output to a specific JSON Schema (OpenAI
///   `json_schema` mode; for providers without native support the schema is
///   injected into the system prompt).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseFormat {
    /// Free-form text (default behaviour).
    #[default]
    Text,
    /// Valid JSON object (no schema constraint).
    Json,
    /// JSON output that must conform to the supplied schema.
    JsonSchema {
        /// Schema name (sent to OpenAI as `json_schema.name`).
        name: String,
        /// The JSON Schema definition.
        schema: serde_json::Value,
        /// Whether to enable strict schema adherence (OpenAI).
        #[serde(default)]
        strict: Option<bool>,
    },
}

/// Backpressure policy when the bounded inbound message buffer is full.
///
/// Selected via [`SidecarChannelConfig::overflow`].
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SidecarOverflowPolicy {
    /// Apply backpressure: the reader awaits buffer space (default).
    /// Correct for chat — dropping a user message is worse than
    /// slowing the producer.
    #[default]
    Block,
    /// Shed load: drop the just-arrived message when the buffer is
    /// full (counted + rate-limited warn). For high-volume,
    /// loss-tolerant notification sidecars.
    ///
    /// Note: a tokio mpsc can't evict the *oldest* entry from the
    /// producer side, so this drops the newest. Named for intent
    /// (shed load).
    DropNewest,
}

/// Built-in slash-command policy for a sidecar channel.
///
/// Ports the in-process `[channels.<name>.overrides]` command gating
/// (`disable_commands` / `allowed_commands` / `blocked_commands`, #2063)
/// to the sidecar architecture (#5841). A command that the policy
/// rejects is **not** answered with an error — it is forwarded to the
/// agent as plain text, so public-facing bots never reveal the
/// existence of an internal command system to end users.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SidecarCommandPolicy {
    /// All built-in slash commands are honoured (current default
    /// behaviour — preserves backward compatibility).
    #[default]
    Allow,
    /// All built-in slash commands are disabled; any leading-slash text
    /// is forwarded to the agent as normal content. Use for
    /// public-facing bots where end users must not be able to switch
    /// agents or reset sessions.
    Disable,
    /// Only the commands in `allowed_commands` are honoured; everything
    /// else is forwarded as plain text.
    Allowlist,
    /// Every command except those in `blocked_commands` is honoured; the
    /// blocked ones are forwarded as plain text.
    Blocklist,
}

/// Configuration for a sidecar channel adapter (external process-based).
///
/// Sidecar adapters allow external processes written in any language to act as
/// channel adapters. Communication uses newline-delimited JSON over stdin/stdout.
///
/// Configure in config.toml:
/// ```toml
/// [[sidecar_channels]]
/// name = "my-telegram"
/// command = "python3"
/// args = ["-m", "librefang.sidecar.adapters.telegram"]
/// env = { TELEGRAM_BOT_TOKEN = "xxx" }
/// agent = "coder"                  # default agent for this channel
/// available_agents = ["coder", "triage"]  # optional /agent whitelist
/// ```
///
/// The `agent` key was previously named `default_agent`; the old name is still accepted as a deserialization alias so existing configs keep loading unchanged (#5671).
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SidecarChannelConfig {
    /// Display name for this adapter.
    pub name: String,
    /// Command to execute (e.g., "python3", "/usr/local/bin/my-adapter").
    pub command: String,
    /// Arguments to pass to the command.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables to pass to the subprocess.
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Channel type identifier (defaults to Custom(name)).
    #[serde(default)]
    pub channel_type: Option<String>,
    /// Default agent name for incoming messages on this sidecar channel.
    ///
    /// When set, seeds the `AgentRouter.channel_defaults` map at boot so
    /// inbound messages with no explicit binding route to this agent. This
    /// mirrors the `default_agent` field that lived on the per-channel
    /// in-process configs (`TelegramConfig`, `WhatsAppConfig`, …) before the
    /// sidecar migration (#5241 / #5294). Without this, the resolver falls
    /// through to the non-deterministic "first available agent" branch in
    /// `resolve_or_fallback`, which silently routes traffic to a different
    /// agent whenever a new agent is spawned.
    ///
    /// Renamed from `default_agent` in #5671; the old key is still accepted via `#[serde(alias = "default_agent")]` so existing configs keep deserializing.
    /// Remains `Option<String>` for now — mandatory enforcement is a later boot-validation PR.
    #[serde(default, alias = "default_agent")]
    pub agent: Option<String>,
    /// Whitelist of agent names this channel is allowed to route to.
    ///
    /// Reserved for the forthcoming `/agent` command (#5671): when non-empty it gates which agents an inbound `/agent <name>` switch may select on this channel.
    /// Empty (the default) means "no whitelist" — the `/agent` gate is open, preserving today's behaviour.
    /// Not yet consulted anywhere; this PR only lands the schema field.
    #[serde(default)]
    pub available_agents: Vec<String>,
    /// Restart the subprocess automatically when it exits unexpectedly.
    #[serde(default = "default_sidecar_restart")]
    pub restart: bool,
    /// Initial restart backoff in ms (doubles per consecutive failure).
    #[serde(default = "default_sidecar_restart_initial_backoff_ms")]
    pub restart_initial_backoff_ms: u64,
    /// Cap on the restart backoff in ms.
    #[serde(default = "default_sidecar_restart_max_backoff_ms")]
    pub restart_max_backoff_ms: u64,
    /// Consecutive failures before the supervisor gives up (circuit-break).
    #[serde(default = "default_sidecar_restart_max_retries")]
    pub restart_max_retries: u32,
    /// Stable uptime (secs) after which the failure counter resets.
    #[serde(default = "default_sidecar_restart_reset_after_secs")]
    pub restart_reset_after_secs: u64,
    /// How long (secs) to wait for the adapter's `ready` before
    /// treating the spawn as failed.
    #[serde(default = "default_sidecar_ready_timeout_secs")]
    pub ready_timeout_secs: u64,
    /// Grace period (secs) for a clean exit on `stop()` before SIGKILL.
    #[serde(default = "default_sidecar_shutdown_grace_secs")]
    pub shutdown_grace_secs: u64,
    /// Bounded inbound message buffer (also the backpressure point).
    #[serde(default = "default_sidecar_message_buffer")]
    pub message_buffer: usize,
    /// What to do when `message_buffer` is full.
    #[serde(default)]
    pub overflow: SidecarOverflowPolicy,
    /// Built-in slash-command policy for this channel (#5841). Ports the
    /// in-process `disable_commands` / `allowed_commands` /
    /// `blocked_commands` gating to sidecars. Defaults to `allow` so
    /// existing configs keep honouring every command. A rejected command
    /// is forwarded to the agent as plain text, never answered with an
    /// "unknown command" error.
    #[serde(default)]
    pub command_policy: SidecarCommandPolicy,
    /// Whitelist of built-in command names (without the leading `/`)
    /// consulted when `command_policy = "allowlist"`. Entries may be
    /// written with or without a leading slash.
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    /// Blacklist of built-in command names (without the leading `/`)
    /// consulted when `command_policy = "blocklist"`. Entries may be
    /// written with or without a leading slash.
    #[serde(default)]
    pub blocked_commands: Vec<String>,
    /// Inbound message-coalescing window in milliseconds (#5841 / #4441).
    /// When > 0, messages from the same sender arriving within the window
    /// are buffered and dispatched as a single batched context, so a user
    /// who forwards several messages in rapid succession produces one
    /// agent invocation instead of racing concurrent ones on the same
    /// session. Default `0` (disabled).
    #[serde(default)]
    pub message_coalesce_window_ms: u64,
    /// Default outbound conversation id for this channel (#6266).
    ///
    /// The platform-native conversation identifier (Telegram chat_id,
    /// Discord channel id, …) the agent should fall back to when it
    /// produces a result that needs to reach this channel but the
    /// originating turn carried no inbound conversation — e.g. an async
    /// delegation kicked off from the web UI, whose turn has no
    /// `chat_id`. Without it, the mid-turn delegation-completion forward
    /// (`complete_async_task` in `kernel/task_registry.rs`) is skipped
    /// for web-UI-originated turns and the result surfaces only in the
    /// web-UI session, never on the agent's channel.
    ///
    /// `None` (the default) means "no well-defined default destination":
    /// the forward stays a no-op in the ambiguous case rather than
    /// guessing a recipient. Set it to the owner / home chat to opt in.
    #[serde(default)]
    pub default_conversation: Option<String>,
    /// Per-channel DM policy for this sidecar instance (#6445).
    /// `None` (the default) inherits the bridge default — DMs flow — and, crucially, is distinct from an explicit value so setting only one behavioural knob here does not materialize a policy the operator never wrote.
    /// Projected onto `ChannelOverrides.dm_policy` only when `Some`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dm_policy: Option<DmPolicy>,
    /// Per-channel group policy for this sidecar instance (#6445).
    /// `None` (the default) inherits the bridge default — every group message is processed.
    /// Projected onto `ChannelOverrides.group_policy` only when `Some`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_policy: Option<GroupPolicy>,
    /// Enable thread replies for this sidecar instance (#6445).
    /// `None` (the default) inherits the bridge default (off).
    /// Projected onto `ChannelOverrides.threading` only when `Some`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threading: Option<bool>,
    /// Output-format override for this sidecar instance (#6445).
    /// `None` (the default) inherits the channel default.
    /// Projected onto `ChannelOverrides.output_format` only when `Some`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_format: Option<OutputFormat>,
}

fn default_sidecar_restart() -> bool {
    true
}

fn default_sidecar_restart_initial_backoff_ms() -> u64 {
    500
}

fn default_sidecar_restart_max_backoff_ms() -> u64 {
    30_000
}

fn default_sidecar_restart_max_retries() -> u32 {
    10
}

fn default_sidecar_restart_reset_after_secs() -> u64 {
    60
}

fn default_sidecar_ready_timeout_secs() -> u64 {
    30
}

fn default_sidecar_shutdown_grace_secs() -> u64 {
    5
}

fn default_sidecar_message_buffer() -> usize {
    256
}

// ---------------------------------------------------------------------------
// Session auto-reset policy types
// ---------------------------------------------------------------------------

/// Which automatic-reset strategy is active for a session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionResetMode {
    /// No automatic reset. Sessions persist indefinitely. (default)
    #[default]
    Off,
    /// Reset after `idle_minutes` of inactivity.
    Idle,
    /// Reset once per day at `daily_at_hour` (local clock, 0-23).
    Daily,
    /// Reset when *either* idle or daily condition is satisfied.
    Both,
}

/// Why a session was last reset (stored on [`AgentEntry`] for observability).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionResetReason {
    /// Last-active exceeded `idle_minutes`.
    Idle,
    /// The daily fixed-time boundary was crossed.
    Daily,
    /// Session was flagged `suspended` (forced by operator / stuck-loop recovery).
    Suspended,
    /// Manual reset requested via API or CLI.
    Manual,
}

impl std::fmt::Display for SessionResetReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Idle => f.write_str("idle"),
            Self::Daily => f.write_str("daily"),
            Self::Suspended => f.write_str("suspended"),
            Self::Manual => f.write_str("manual"),
        }
    }
}

/// Per-session auto-reset policy.
///
/// Configured inside `[session.reset]` in `config.toml`:
/// ```toml
/// [session.reset]
/// mode = "idle"
/// idle_minutes = 1440   # 24 h
///
/// # or
/// mode = "both"
/// idle_minutes = 60
/// daily_at_hour = 4
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct SessionResetPolicy {
    /// Which reset strategy (or strategies) to apply.
    pub mode: SessionResetMode,
    /// Inactivity threshold in minutes for `Idle` / `Both` modes.
    /// Default: 1440 (24 hours).
    pub idle_minutes: u64,
    /// Hour of day (0–23, local clock) at which the `Daily` / `Both` reset fires.
    /// Default: 4 (04:00 local).
    pub daily_at_hour: u8,
}

impl Default for SessionResetPolicy {
    fn default() -> Self {
        Self {
            mode: SessionResetMode::Off,
            idle_minutes: 1440,
            daily_at_hour: 4,
        }
    }
}

// ---------------------------------------------------------------------------

/// Session retention policy configuration.
///
/// Controls automatic cleanup of idle or excess sessions and optional
/// startup prompt injection.
/// Configure in `config.toml`:
/// ```toml
/// [session]
/// retention_days = 30
/// max_sessions_per_agent = 100
/// cleanup_interval_hours = 24
/// reset_prompt = "You are a helpful coding assistant. Always respond in English."
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct SessionConfig {
    /// Maximum age for idle sessions before automatic cleanup (days, 0 = unlimited).
    pub retention_days: u32,
    /// Maximum number of sessions per agent (oldest pruned first, 0 = unlimited).
    pub max_sessions_per_agent: u32,
    /// How often the cleanup job runs (in hours).
    pub cleanup_interval_hours: u32,
    /// Optional message injected as the first system message when a new session
    /// starts or when the session is reset. Useful for setting up persistent
    /// context or instructions across all agents.
    #[serde(default)]
    pub reset_prompt: Option<String>,
    /// Context injections applied to every new or reset session.
    /// Each entry specifies content, a positional slot, and an optional condition.
    #[serde(default)]
    pub context_injection: Vec<ContextInjection>,
    /// Optional shell script to run when a new session is created (fire-and-forget).
    #[serde(default)]
    pub on_session_start_script: Option<String>,
    /// Automatic session-reset policy (idle timeout and/or daily fixed-time reset).
    /// Default: `mode = "off"` — no automatic resets, fully backward-compatible.
    #[serde(default)]
    pub reset: SessionResetPolicy,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            retention_days: 0,
            max_sessions_per_agent: 0,
            cleanup_interval_hours: 24,
            reset_prompt: None,
            context_injection: Vec::new(),
            on_session_start_script: None,
            reset: SessionResetPolicy::default(),
        }
    }
}

/// Artifact store configuration (exposed in the `[artifacts]` TOML section).
///
/// Session artifacts are content-addressed blobs on disk plus a versioned
/// SQLite row per `(session, path)`. Blobs shared by several sessions are
/// stored once, so pruning is driven by rows and only removes blobs no row
/// references any more.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ArtifactConfig {
    /// Age in days after which artifacts are pruned (0 = keep everything).
    pub retention_days: u32,
    /// Blob storage directory. `None` means `<home_dir>/artifacts`.
    pub blob_dir: Option<String>,
}

impl Default for ArtifactConfig {
    fn default() -> Self {
        Self {
            retention_days: 90,
            blob_dir: None,
        }
    }
}

impl ArtifactConfig {
    /// Resolve the effective blob root against the kernel's home directory.
    ///
    /// `blob_dir` honours a leading `~` / `~/...`; when unset the root is
    /// `<home_dir>/artifacts`. Kept next to [`MemoryWikiConfig::resolved_vault_path`]
    /// and using the same expansion so operator path config behaves the same
    /// in both sections.
    pub fn resolved_blob_dir(&self, home_dir: &std::path::Path) -> std::path::PathBuf {
        match &self.blob_dir {
            Some(dir) => expand_tilde(std::path::Path::new(dir)),
            None => home_dir.join("artifacts"),
        }
    }
}

/// Session compaction configuration (exposed in `[compaction]` TOML section).
///
/// Controls when and how the LLM-based history compaction runs.
/// Internal algorithmic ratios (base_chunk_ratio, safety_margin, etc.) are kept
/// as private constants inside the runtime compactor and are not exposed here.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct CompactionTomlConfig {
    /// Number of messages that triggers compaction (default: 30).
    #[serde(default = "default_compaction_threshold")]
    pub threshold_messages: usize,
    /// Number of recent messages to preserve verbatim (default: 10).
    #[serde(default = "default_compaction_keep_recent")]
    pub keep_recent: usize,
    /// Maximum tokens for summary output (default: 1024).
    #[serde(default = "default_compaction_max_summary_tokens")]
    pub max_summary_tokens: usize,
    /// Token threshold ratio to trigger compaction (default: 0.7).
    /// Compaction fires when estimated session tokens exceed this fraction
    /// of the model's context window.
    #[serde(default = "default_compaction_token_threshold_ratio")]
    pub token_threshold_ratio: f64,
    /// Maximum characters per summarization chunk (default: 80000).
    #[serde(default = "default_compaction_max_chunk_chars")]
    pub max_chunk_chars: usize,
    /// Maximum retries for LLM summarization (default: 3).
    #[serde(default = "default_compaction_max_retries")]
    pub max_retries: u32,
    /// Aggregate consecutive developer-tool loops (edit/run/test) during compaction (default: false).
    #[serde(default = "default_compaction_aggregate_developer_loops")]
    pub aggregate_developer_loops: bool,
    /// Minimum consecutive developer-tool steps before loop aggregation triggers (default: 5).
    #[serde(default = "default_compaction_max_loop_steps_before_aggregate")]
    pub max_loop_steps_before_aggregate: u32,
    /// Strip reasoning from assistant messages older than this many turns during compaction; 0 disables (default: 0).
    #[serde(default = "default_compaction_strip_reasoning_after_turns")]
    pub strip_reasoning_after_turns: u32,
}

fn default_compaction_threshold() -> usize {
    30
}
fn default_compaction_keep_recent() -> usize {
    10
}
fn default_compaction_max_summary_tokens() -> usize {
    1024
}
fn default_compaction_token_threshold_ratio() -> f64 {
    0.7
}
fn default_compaction_max_chunk_chars() -> usize {
    80_000
}
fn default_compaction_max_retries() -> u32 {
    3
}
fn default_compaction_aggregate_developer_loops() -> bool {
    false
}
fn default_compaction_max_loop_steps_before_aggregate() -> u32 {
    5
}
fn default_compaction_strip_reasoning_after_turns() -> u32 {
    0
}

impl Default for CompactionTomlConfig {
    fn default() -> Self {
        Self {
            threshold_messages: default_compaction_threshold(),
            keep_recent: default_compaction_keep_recent(),
            max_summary_tokens: default_compaction_max_summary_tokens(),
            token_threshold_ratio: default_compaction_token_threshold_ratio(),
            max_chunk_chars: default_compaction_max_chunk_chars(),
            max_retries: default_compaction_max_retries(),
            aggregate_developer_loops: default_compaction_aggregate_developer_loops(),
            max_loop_steps_before_aggregate: default_compaction_max_loop_steps_before_aggregate(),
            strip_reasoning_after_turns: default_compaction_strip_reasoning_after_turns(),
        }
    }
}

/// Gateway-level safety-net compression (exposed in `[gateway_compression]`
/// TOML section). Runs at the top of the agent loop, *before* the first LLM
/// call and *before* the LLM-based [`CompactionTomlConfig`] runs.
///
/// Purpose: catch sessions that grew between turns (overnight Telegram
/// backlog, cron-job output piling up, etc.) and have already exceeded the
/// model's context window when the next turn starts. Without this pass the
/// first LLM call would 400 with "context too long" before the agent-level
/// compactor ever gets a chance to run.
///
/// Trade-off vs. [`CompactionTomlConfig`]:
/// - Gateway pass: cheap (rough token estimation, no LLM call), runs at a
///   *higher* threshold (default 0.85), prunes tool results + drops oldest
///   non-pinned messages.
/// - Agent-level compactor: LLM-summarises, runs at a *lower* threshold
///   (default 0.70). Owns history compaction proper.
///
/// The gateway pass aims to bring the session below ~0.80 so the agent-level
/// compactor can run normally on the next iteration. It never calls the LLM.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct GatewayCompressionConfig {
    /// Master switch. Default ON. Set to `false` to disable the gateway
    /// safety-net pass entirely (the agent-level compactor still runs).
    #[serde(default = "default_gateway_compression_enabled")]
    pub enabled: bool,
    /// Trigger ratio: gateway pass fires when estimated session tokens
    /// exceed `context_window * threshold_ratio` (default: 0.85). Must be
    /// strictly greater than [`CompactionTomlConfig::token_threshold_ratio`]
    /// (default 0.70) so the agent-level compactor gets first crack.
    #[serde(default = "default_gateway_compression_threshold_ratio")]
    pub threshold_ratio: f32,
    /// Tool results larger than this character count get stubbed (default:
    /// 200). Stubbing preserves `tool_use_id` pairing so the assistant ↔
    /// tool-result chain stays well-formed for the provider.
    #[serde(default = "default_gateway_compression_max_tool_result_chars")]
    pub max_tool_result_chars: usize,
    /// Number of most-recent messages always kept verbatim (default: 5).
    /// Older non-pinned messages are dropped first if stubbing tool results
    /// alone does not bring the estimate below the threshold.
    #[serde(default = "default_gateway_compression_keep_recent")]
    pub keep_recent_messages: usize,
}

fn default_gateway_compression_enabled() -> bool {
    true
}
fn default_gateway_compression_threshold_ratio() -> f32 {
    0.85
}
fn default_gateway_compression_max_tool_result_chars() -> usize {
    200
}
fn default_gateway_compression_keep_recent() -> usize {
    5
}

impl Default for GatewayCompressionConfig {
    fn default() -> Self {
        Self {
            enabled: default_gateway_compression_enabled(),
            threshold_ratio: default_gateway_compression_threshold_ratio(),
            max_tool_result_chars: default_gateway_compression_max_tool_result_chars(),
            keep_recent_messages: default_gateway_compression_keep_recent(),
        }
    }
}

/// Where a context injection should be placed in the session message list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InjectionPosition {
    /// Prepended to the system prompt area.
    #[default]
    System,
    /// Inserted right before the latest user message.
    BeforeUser,
    /// Placed immediately after the reset prompt (if any).
    AfterReset,
}

/// A single context injection entry.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ContextInjection {
    /// A short label for logging / debugging.
    pub name: String,
    /// The content to inject.
    pub content: String,
    /// Where in the message list this content should appear.
    #[serde(default)]
    pub position: InjectionPosition,
    /// Optional condition expression (e.g. `"agent.tags contains 'chat'"`).
    /// If `None`, the injection always applies.
    #[serde(default)]
    pub condition: Option<String>,
}

/// Message queue configuration.
///
/// Controls queue depth limits and task TTL for the agent command queue.
///
/// Configure in config.toml:
/// ```toml
/// [queue]
/// max_depth_per_agent = 100
/// max_depth_global = 1000
/// task_ttl_secs = 3600
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct QueueConfig {
    /// Max queue depth per agent (0 = unlimited).
    pub max_depth_per_agent: u32,
    /// Max queue depth globally (0 = unlimited).
    pub max_depth_global: u32,
    /// Task TTL in seconds (unprocessed tasks expire, 0 = unlimited).
    pub task_ttl_secs: u64,
    /// Per-lane concurrency limits.
    #[serde(default)]
    pub concurrency: QueueConcurrencyConfig,
    /// How many days to keep `completed` / `failed` / `cancelled` rows in
    /// `task_queue` before the periodic retention sweep hard-deletes them.
    /// Default: 7. Set to 0 to disable pruning (queue grows forever — #3466).
    #[serde(default = "default_task_queue_retention_days")]
    pub task_queue_retention_days: u64,
}

fn default_task_queue_retention_days() -> u64 {
    7
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            max_depth_per_agent: 0,
            max_depth_global: 0,
            task_ttl_secs: 3600,
            concurrency: QueueConcurrencyConfig::default(),
            task_queue_retention_days: default_task_queue_retention_days(),
        }
    }
}

/// Usage/metering retention (#7891).
///
/// The daemon runs a daily sweep that hard-deletes `usage_events` rows older
/// than `retention_days`. Before #7891 that horizon was a literal `90` in
/// `background_lifecycle.rs`, so an operator who needed a longer window for
/// quarterly or annual cost reporting had no way to ask for one, and one who
/// wanted a shorter window for data-minimisation reasons had no way to shorten
/// it either.
///
/// This is the retention of the underlying event table, so it bounds every
/// `/api/usage*` endpoint at once — not just the daily breakdown. Raising it
/// grows the table roughly linearly with call volume; the rows are small
/// (a dozen scalar columns) but they are the highest-cardinality table in the
/// substrate, so treat a multi-year horizon as a storage decision rather than a
/// free one.
///
/// Configure in config.toml:
///
/// ```toml
/// [usage]
/// retention_days = 365
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct UsageConfig {
    /// How many days of `usage_events` the daily retention sweep keeps.
    ///
    /// Default: 90, which is the horizon the sweep has always enforced.
    /// Set to 0 to disable pruning entirely — the table then grows without
    /// bound, which is the right call only when an external archival job
    /// (for example a scheduled `GET /api/usage/export`) owns the lifecycle.
    #[serde(default = "default_usage_retention_days")]
    pub retention_days: u32,
}

fn default_usage_retention_days() -> u32 {
    90
}

impl Default for UsageConfig {
    fn default() -> Self {
        Self {
            retention_days: default_usage_retention_days(),
        }
    }
}

/// Per-lane concurrency limits for the command queue.
///
/// Configure in config.toml:
/// ```toml
/// [queue.concurrency]
/// main_lane = 3
/// cron_lane = 2
/// subagent_lane = 3
/// trigger_lane = 8
/// default_per_agent = 1
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct QueueConcurrencyConfig {
    /// Main lane concurrent limit (user messages).
    pub main_lane: usize,
    /// Cron lane concurrent limit (scheduled jobs).
    pub cron_lane: usize,
    /// Subagent lane concurrent limit (child agents).
    pub subagent_lane: usize,
    /// Trigger lane concurrent limit — global cap on event-trigger
    /// (`TaskPosted`, `MessageReceived`, …) dispatches in flight at the
    /// same time, across all agents. Acquired BEFORE the per-agent
    /// semaphore so a single hot agent cannot starve the kernel.
    /// Default `8`. `0` is rewritten to `1` by validation.
    pub trigger_lane: usize,
    /// Default per-agent invocation cap when an agent's manifest does
    /// not set `max_concurrent_invocations`. `1` reproduces the
    /// legacy per-agent-mutex serialization that pre-existed this
    /// knob — change deliberately. `0` is rewritten to `1` by
    /// validation. Typed `usize` to match the sibling lane fields and
    /// to feed `Semaphore::new` without a cast.
    pub default_per_agent: usize,
    /// Per-fire timeout (seconds) for trigger dispatches. Bounds the
    /// duration a single fire holds its `Lane::Trigger` and per-agent
    /// permits, preventing one stuck LLM call from starving every
    /// other agent's triggers kernel-wide (issue #3446). `0` is
    /// rewritten to the default by validation.
    pub trigger_fire_timeout_secs: u64,
}

impl Default for QueueConcurrencyConfig {
    fn default() -> Self {
        Self {
            main_lane: 3,
            cron_lane: 2,
            subagent_lane: 3,
            trigger_lane: 8,
            default_per_agent: 1,
            trigger_fire_timeout_secs: 300,
        }
    }
}

/// Task-board (shared-task-queue) safety knobs.
///
/// When a worker agent calls `task_claim` the task transitions to
/// `in_progress` and `claimed_at` is stamped. If the worker's LLM stalls
/// (empty response, crash, timeout) it will never call `task_complete`
/// and the task would otherwise stay `in_progress` forever — no retry,
/// no external signal, no way for the delegator to know something broke
/// (issues #2923, #2926).
///
/// The sweeper runs in the kernel and flips stuck tasks back to `pending`
/// so they can be reclaimed, clearing `assigned_to` in the process.
///
/// Configure in config.toml:
/// ```toml
/// [task_board]
/// claim_ttl_secs = 600         # 10 minutes — auto-reset after this
/// sweep_interval_secs = 30     # how often the sweeper runs
/// assignee_wake = true         # wake the assignee even with no trigger declared
/// ```
///
/// Setting `claim_ttl_secs = 0` disables the *global* clock, not a clock a
/// task explicitly carries: a task that declared its own `timeout_secs`
/// still expires, because that is a more specific statement than the
/// global default. Useful for long-running human-in-the-loop tasks where
/// a 10 minute reset would be wrong — as long as those tasks do not
/// carry a per-task timeout.
///
/// Every field is re-read live by its consumer — the sweeper re-reads its
/// three knobs on each tick, and `assignee_wake` is read at the synthesis
/// site on each `TaskPosted` — so the whole struct is hot-reloadable
/// (`config_reload::build_reload_plan`).
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct TaskBoardConfig {
    /// How long an `in_progress` task may stay claimed before the sweeper
    /// resets it to `pending`. Default: 600 s (10 minutes). 0 disables the
    /// global clock only — a task that declared its own `timeout_secs`
    /// still expires.
    pub claim_ttl_secs: u64,
    /// How often the sweeper scans for stuck tasks. Default: 30 s.
    pub sweep_interval_secs: u64,
    /// Maximum number of auto-resets before a stuck task is marked `failed`.
    /// Default: 0 = no limit (retry indefinitely).
    pub max_retries: u32,
    /// Wake the assignee of a `TaskPosted` event even when no stored trigger covers them (issue #6728).
    /// Default: `true`.
    ///
    /// A task addressed to an agent used to reach that agent only if an operator had separately registered a matching `TaskPosted` trigger; with none, the task sat `pending` indefinitely and nothing said so.
    /// When this is enabled the kernel synthesizes the wake itself, so delivery no longer depends on out-of-band operator setup.
    ///
    /// The synthesized wake defers to a stored trigger whenever one can currently fire for that assignee, so an operator who declared their own wake keeps full control of its prompt, session mode and routing.
    /// Set to `false` (globally here, or per agent via the manifest's `assignee_wake`) to opt out entirely — that flag is the only suppression; a disabled or fire-exhausted trigger is not one.
    pub assignee_wake: bool,
    /// How long a task may sit `pending` before the sweeper's reconcile
    /// wakes its assignee, in seconds. Default: 60.
    ///
    /// The event-driven wake is the fast path; this is the floor under it,
    /// so the grace window is what keeps the two from racing. A task younger
    /// than this is assumed to be in the hands of the wake its own
    /// `TaskPosted` event produced.
    ///
    /// Lower means work lost by a dropped event is recovered sooner; higher
    /// means fewer redundant activations while an agent is mid-turn.
    /// `0` disables the reconcile, leaving delivery purely event-driven —
    /// which is the behaviour this floor exists to correct, so prefer the
    /// per-agent `assignee_wake` opt-out for one noisy agent.
    pub pending_grace_secs: u64,
    /// Upper bound, in seconds, on the exponential backoff applied when
    /// reconcile wakes do not move an agent's pending tasks. Default: 900.
    ///
    /// Each wake that leaves the agent's pending set unchanged doubles the
    /// delay from `pending_grace_secs` up to this cap; any task leaving
    /// `pending` resets it. Without the cap, an agent that cannot act on its
    /// tasks — a failing provider, a missing `task_claim` capability —
    /// would be woken on every tick forever.
    pub wake_backoff_max_secs: u64,
}

impl Default for TaskBoardConfig {
    fn default() -> Self {
        Self {
            claim_ttl_secs: 600,
            sweep_interval_secs: 30,
            max_retries: 0,
            assignee_wake: true,
            pending_grace_secs: 60,
            wake_backoff_max_secs: 900,
        }
    }
}

/// HTTP proxy configuration.
///
/// Configure in config.toml:
/// ```toml
/// [proxy]
/// http_proxy = "http://proxy.corp.example:8080"
/// https_proxy = "http://proxy.corp.example:8080"
/// no_proxy = "localhost,127.0.0.1,.internal.corp"
/// ```
///
/// Environment variables `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY` are also
/// respected as fallbacks when the config fields are empty.
#[derive(Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ProxyConfig {
    /// HTTP proxy URL (e.g. `http://proxy:8080`).
    /// Falls back to `HTTP_PROXY` / `http_proxy` env var.
    #[serde(default)]
    pub http_proxy: Option<String>,
    /// HTTPS proxy URL (e.g. `http://proxy:8080`).
    /// Falls back to `HTTPS_PROXY` / `https_proxy` env var.
    #[serde(default)]
    pub https_proxy: Option<String>,
    /// Comma-separated list of hosts/domains that should bypass the proxy.
    /// Falls back to `NO_PROXY` / `no_proxy` env var.
    #[serde(default)]
    pub no_proxy: Option<String>,
}

impl std::fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyConfig")
            .field(
                "http_proxy",
                &self.http_proxy.as_deref().map(redact_proxy_url),
            )
            .field(
                "https_proxy",
                &self.https_proxy.as_deref().map(redact_proxy_url),
            )
            .field("no_proxy", &self.no_proxy)
            .finish()
    }
}

/// Redact credentials from a proxy URL for safe logging.
///
/// Turns `http://user:pass@host:port/path` into `http://***@host:port/path`.
/// Returns the URL unchanged if it contains no `@` (no credentials).
pub fn redact_proxy_url(url: &str) -> String {
    // Find the scheme separator "://"
    if let Some(scheme_end) = url.find("://") {
        let after_scheme = &url[scheme_end + 3..];
        // If there is an `@`, credentials are present before it
        if let Some(at_pos) = after_scheme.find('@') {
            let host_and_rest = &after_scheme[at_pos..]; // includes '@'
            return format!("{}://***{}", &url[..scheme_end], host_and_rest);
        }
    }
    url.to_string()
}

// ── Trigger system defaults ────────────────────────────────────────────

fn default_trigger_cooldown_secs() -> u64 {
    5
}
fn default_max_triggers_per_event() -> usize {
    10
}
fn default_max_trigger_depth() -> usize {
    5
}
fn default_max_workflow_secs() -> u64 {
    3600
}

/// Event-driven trigger system configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TriggersConfig {
    /// Default cooldown between trigger firings in seconds (default: 5).
    #[serde(default = "default_trigger_cooldown_secs")]
    pub cooldown_secs: u64,
    /// Maximum triggers that can fire per single event (default: 10).
    #[serde(default = "default_max_triggers_per_event")]
    pub max_per_event: usize,
    /// Maximum trigger recursion depth (default: 5).
    #[serde(default = "default_max_trigger_depth")]
    pub max_depth: usize,
    /// Maximum workflow execution time in seconds (default: 3600).
    #[serde(default = "default_max_workflow_secs")]
    pub max_workflow_secs: u64,
}

impl Default for TriggersConfig {
    fn default() -> Self {
        Self {
            cooldown_secs: default_trigger_cooldown_secs(),
            max_per_event: default_max_triggers_per_event(),
            max_depth: default_max_trigger_depth(),
            max_workflow_secs: default_max_workflow_secs(),
        }
    }
}

/// Selects where runtime `/api/mcp/servers` writes are persisted.
/// See [`KernelConfig::mcp_runtime_store`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum McpRuntimeStore {
    /// Persist writes to `config.toml` (pre-#6113 behaviour). Default.
    #[default]
    File,
    /// Persist writes to the SQLite `mcp_server_configs` table, leaving
    /// `config.toml` untouched — for read-only `config.toml` deployments.
    Db,
}

/// Org-wide LLM provider governance (issue #6459).
///
/// Configure in `config.toml` as:
/// ```toml
/// [providers]
/// allowed = ["anthropic", "openai"]
/// ```
///
/// The list names provider *identifiers* — the same strings used in
/// `[default_model] provider`, `[[fallback_providers]] provider`, and
/// `[llm.auxiliary]` `provider:model` specs (e.g. `anthropic`, `openai`,
/// `groq`, `ollama`, `claude_code`). Matching is normalized
/// (case-insensitive; `-` and `_` are treated as equivalent) so
/// `"Claude-Code"` in the list matches a resolved provider of
/// `claude_code`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProvidersConfig {
    /// Allowlist of provider identifiers agents may use.
    ///
    /// An **empty** list (the default) means "no restriction — every
    /// provider is allowed", preserving pre-#6459 behaviour. When the list
    /// is **non-empty**, driver resolution is fail-closed: any provider not
    /// present here is rejected with a clear error to the agent and a `WARN`
    /// for the operator.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed: Vec<String>,
}

impl ProvidersConfig {
    /// Normalize a provider identifier for allowlist comparison: trim,
    /// lowercase, and unify `-`/`_` separators so `"Claude-Code"` and
    /// `"claude_code"` compare equal.
    fn normalize(provider: &str) -> String {
        provider.trim().to_ascii_lowercase().replace('-', "_")
    }

    /// Whether `provider` is permitted under this allowlist.
    ///
    /// An empty allowlist allows everything (backward compatible); a
    /// non-empty allowlist is fail-closed — only listed providers pass.
    pub fn is_provider_allowed(&self, provider: &str) -> bool {
        if self.allowed.is_empty() {
            return true;
        }
        let want = Self::normalize(provider);
        self.allowed.iter().any(|p| Self::normalize(p) == want)
    }

    /// Human-readable rejection reason for a disallowed provider. Lists the
    /// configured allowlist so the operator / agent sees what IS permitted.
    pub fn rejection_reason(&self, provider: &str) -> String {
        format!(
            "LLM provider '{provider}' is not in the org-wide allowlist [{}] \
             (config.toml [providers] allowed); blocked by governance policy",
            self.allowed.join(", ")
        )
    }
}

/// Top-level kernel configuration.
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct KernelConfig {
    /// Configuration schema version for automatic migration.
    /// Old configs without this field default to 1 (via `default_config_version`).
    #[serde(default = "super::version::default_config_version")]
    pub config_version: u32,
    /// LibreFang home directory (default: ~/.librefang).
    pub home_dir: PathBuf,
    /// Data directory for databases (default: ~/.librefang/data).
    pub data_dir: PathBuf,
    /// Log level (trace, debug, info, warn, error).
    pub log_level: String,
    /// API listen address (e.g., "0.0.0.0:4545").
    #[serde(alias = "listen_addr")]
    pub api_listen: String,
    /// Allowed CORS origins. When non-empty, these origins are added to the
    /// CORS allow list (in addition to localhost). Accepts exact origin strings
    /// like `"https://dash.example.com"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cors_origin: Vec<String>,
    /// Hostnames allowed to drive the OAuth `redirect_uri` when starting an
    /// MCP auth flow. The MCP auth-start handler derives the callback URL
    /// from the incoming request's `Origin` / `X-Forwarded-Host` / `Host`
    /// headers; without an allowlist a spoofed Host header could redirect
    /// the authorization code to an attacker-controlled origin. Loopback
    /// addresses (`localhost`, `127.0.0.1`, `::1`) are always accepted so
    /// local development keeps working with an empty list. Entries are
    /// hostnames without port, e.g. `"dash.example.com"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_hosts: Vec<String>,
    /// CIDR ranges (or single IPs) of reverse proxies that are trusted to
    /// set forwarding headers (`X-Forwarded-For`, `X-Real-IP`,
    /// `CF-Connecting-IP`, `Forwarded`). Used together with
    /// `trust_forwarded_for`: header trust is **only** applied when the
    /// TCP peer matches one of these entries.
    ///
    /// Without this allowlist, trusting forwarding headers lets any
    /// internet client forge a per-request source IP and bypass per-IP
    /// rate limits and connection caps. The allowlist closes that hole
    /// by gating header trust on a verified upstream proxy.
    ///
    /// Entries are CIDRs (`"172.19.0.0/16"`, `"10.0.0.0/8"`,
    /// `"2001:db8::/32"`) or bare IPs (`"127.0.0.1"`, `"::1"`). An empty
    /// list (default) disables header trust regardless of
    /// `trust_forwarded_for`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_proxies: Vec<String>,
    /// Master switch for forwarding-header trust. Defaults to `false`.
    /// When `true` AND the TCP peer matches `trusted_proxies`, the
    /// daemon resolves the real client IP from forwarding headers
    /// (preference: `CF-Connecting-IP` → `X-Real-IP` → `Forwarded`
    /// (RFC 7239) → rightmost-untrusted hop in `X-Forwarded-For`).
    /// Without both flags set, header trust stays off and the TCP peer
    /// is used everywhere — the safe default for any non-proxied
    /// deployment.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trust_forwarded_for: bool,
    /// Host directories under which `agent.toml: [workspaces].<name>.mount`
    /// declarations may resolve. Each declared mount is canonicalized at
    /// boot and must be a path prefix of one of these (also canonicalized)
    /// roots; otherwise it is rejected with a warning. Empty (default)
    /// denies all external mounts — the safe default. See issue #3230.
    ///
    /// Example:
    /// ```toml
    /// allowed_mount_roots = [
    ///   "/Users/alice/Documents",
    ///   "/data/shared",
    /// ]
    /// ```
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_mount_roots: Vec<PathBuf>,
    /// Whether to enable the OFP network layer.
    pub network_enabled: bool,
    /// Operator override for the agent-loop iteration cap. When set, any
    /// agent without its own `[autonomous] max_iterations` uses this value
    /// instead of the compiled-in default
    /// (`AutonomousConfig::DEFAULT_MAX_ITERATIONS`). Lower it when running
    /// cheap models to bound cost per turn; raise it for long-horizon
    /// autonomous agents. `None` means "use the compiled-in default".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_max_iterations: Option<u32>,
    /// Operator override for the agent message-history trim cap. When set,
    /// any agent without its own `max_history_messages` uses this value
    /// instead of the compiled-in default
    /// (`agent_loop::history::DEFAULT_MAX_HISTORY_MESSAGES`). Lower it to
    /// bound per-turn token cost; raise it for long-context models. `None`
    /// means "use the compiled-in default". Runtime clamps values below 4 up
    /// to the safe-trim floor and values above 500 down to the hard ceiling,
    /// emitting a `warn!` log with `agent`, `requested`, and `applied`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_history_messages: Option<usize>,
    /// Share of the prompt memory section's character budget reserved for extracted facts, as a percentage; the remainder goes to raw dialogue.
    ///
    /// The two classes differ by roughly nine to one in row size, so a single ranked list spends the section on dialogue by size alone and leaves a large fraction of turns with no extracted fact in the prompt at all (#7920).
    /// Neither share is wasted: whatever one class does not use spills to the other, so a turn with only one class still fills the whole budget.
    ///
    /// `None` means "use the compiled-in default" (`prompt_builder::MEMORY_FACT_BUDGET_PERCENT`, 70 — the best arm of the measurement, which could not separate 30/50/70 from run-to-run noise).
    /// Values above 100 are clamped down.
    /// Lower it when raw dialogue carries narrative continuity your agents depend on; raise it when the store is dominated by per-turn dialogue rows.
    /// The section's total character budget is unaffected either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_fact_budget_percent: Option<u8>,
    /// Kernel-wide Smart Model Router defaults applied to any agent whose
    /// `agent.toml` does not set its own `[routing]` block. The `init` wizard
    /// writes user-selected tier models here under `[default_routing]` so the
    /// chosen routing actually reaches the kernel — see issue #4466. Per-agent
    /// `routing` always wins when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_routing: Option<crate::agent::ModelRoutingConfig>,
    /// Profile router settings. Complements `default_routing` above: the tier
    /// router maps a scored request onto three fixed model slots, while the
    /// profile router matches the task against named profiles that also carry
    /// a cost tier and a complexity ceiling. Off by default; an agent opts in
    /// with `mode = "flexible"` in its manifest `[model]` block.
    #[serde(default)]
    pub model_router: crate::model_profile::ModelRouterConfig,
    /// Default LLM provider configuration.
    pub default_model: DefaultModelConfig,
    /// Memory substrate configuration.
    pub memory: MemoryConfig,
    /// Memory wiki: durable markdown knowledge vault with provenance and
    /// optional Obsidian-friendly export. Off by default; see
    /// `librefang-memory-wiki` and issue #3329 for the runbook.
    #[serde(default)]
    pub memory_wiki: MemoryWikiConfig,
    /// Network configuration.
    pub network: NetworkConfig,
    /// Channel bridge configuration (Discord, Slack, etc.).
    pub channels: ChannelsConfig,
    /// API authentication key. When set, all API endpoints (except /api/health)
    /// require a `Authorization: Bearer <key>` header.
    /// If empty (and no `api_key_hash` is set), the API is unauthenticated (local development only).
    ///
    /// The value is resolved by the API layer in three steps, the same order the dashboard credentials use:
    /// 1. The `LIBREFANG_API_KEY` environment variable, when set to a non-empty value, wins over whatever this field holds.
    /// 2. A `vault:KEY_NAME` prefix reads `KEY_NAME` out of the encrypted vault (`$LIBREFANG_HOME/vault.enc`).
    ///    Example: `api_key = "vault:master_api_key"`, then run `librefang vault set master_api_key`.
    /// 3. Anything else is the literal bearer token.
    ///
    /// Steps 1 and 2 keep the working secret out of `config.toml` entirely, which matters because the daemon rewrites that file and cannot read it from a read-only Kubernetes Secret mount.
    /// Resolution happens per auth snapshot rather than once at boot, so an env-sourced or vault-sourced key survives `POST /api/config/reload` — a reload re-reads `config.toml` from disk and would otherwise clobber the boot-time override.
    ///
    /// Prefer [`KernelConfig::api_key_hash`] when the daemon only needs to *verify* the key rather than transmit it — run `librefang hash-api-key` to produce the value.
    /// The two can be combined, and a plaintext value here is verified with a constant-time comparison.
    pub api_key: String,
    /// Hash of the API authentication key, so the master credential does not have to sit in cleartext on disk.
    ///
    /// When set, a presented bearer token is verified against this hash after the constant-time comparison against `api_key` misses.
    ///
    /// **Generate it with `librefang hash-api-key`** — `--generate` mints a fresh 256-bit key and prints it beside its hash, or omit the flag to hash a key you already have.
    /// Put the hash here, give the key to your clients, and leave `api_key` unset.
    ///
    /// The recommended form is `$sha256$…` (what `hash-api-key` produces).
    /// `$argon2id$…` is also accepted, dispatched by prefix exactly as the per-user `users[].api_key_hash` column is, so a hand-written value keeps working.
    ///
    /// The default is SHA-256 rather than Argon2id on purpose, and it is the reverse of the advice for [`KernelConfig::dashboard_pass_hash`].
    /// A dashboard password is human-chosen and low-entropy, so a memory-hard KDF is what makes an offline dictionary attack uneconomic.
    /// A master API key is a machine-generated bearer token: there is no dictionary to enumerate, so the KDF buys nothing against an offline attacker and charges its cost to every request instead.
    /// That cost is ~50–100 ms of CPU per verify by construction, and with `api_key` unset *every* presented token reaches it — including every wrong one, from an unauthenticated caller, on paths with no login-attempt limiter.
    /// So an `$argon2id$` value here is verified on a blocking thread rather than inline, which keeps the async runtime responsive but does not make the CPU cost go away.
    /// If you want a short human-memorable master key, `$argon2id$` is the right trade; otherwise use a generated key and the cheap verifier.
    ///
    /// Existing plaintext deployments keep working and are upgraded transparently: the first request that authenticates against a plaintext-only `api_key` writes a `$sha256$` hash of it to `$LIBREFANG_HOME/api-key-hash.upgrade-hint` (mode 0600) and logs a pointer to the file.
    /// Copy the value into `api_key_hash`, remove `api_key`, delete the hint file.
    /// Clients keep sending the same key — only the daemon's stored copy changes.
    /// The hash itself is never logged — it is the verifier, so anyone reading the log stream could paste it into their own config and authenticate.
    ///
    /// **A hash alone is not enough if you run a CLI-based driver** (`claude-code`, and any other driver that reaches the daemon's own `/mcp` endpoint).
    /// Those drivers are clients of this daemon, so they need the key itself, and a hash cannot yield it: the daemon would have to reverse its own verifier.
    /// With `api_key` unset and no `LIBREFANG_API_KEY`, the MCP bridge goes out with no `Authorization` header and the daemon's own middleware answers 401 — precisely because the hash *is* honoured as configured auth.
    /// Keep a transmittable copy for that case: `api_key = "vault:master_api_key"` or `LIBREFANG_API_KEY`, either of which keeps the secret out of `config.toml` while leaving the bridge able to authenticate.
    /// The kernel logs a `WARN` naming this at every driver rebuild when the bridge ends up keyless while a hash is set, so it fails loudly rather than as an unexplained 401 on every tool call.
    #[serde(default)]
    pub api_key_hash: String,
    /// Controls whether the dashboard read-endpoint allowlist (agents,
    /// config, budget, sessions, approvals, hands, skills, workflows, …)
    /// requires a bearer token.
    ///
    /// * `None` (default, unset in config.toml) — **derive from
    ///   configured auth**: the reads allowlist is collapsed *automatically*
    ///   whenever any authentication is configured (non-empty `api_key`,
    ///   per-user keys, or dashboard credentials). This is the safe
    ///   default: operators who already set an `api_key` shouldn't also
    ///   have to remember a separate flag before their read endpoints
    ///   stop leaking agent IDs to the LAN.
    /// * `Some(true)` — state the intent explicitly. The daemon logs a
    ///   boot-time warning if no authentication is actually configured
    ///   (so an accidental `api_key = ""` redeploy is visible in the
    ///   logs), but the middleware itself only enforces the closed
    ///   allowlist when some form of auth is also configured: with no
    ///   `api_key`, user keys, or dashboard credentials there is nothing
    ///   to authenticate against and reads fall through to the
    ///   unauthenticated local-development bypass. Configure an
    ///   `api_key` (or per-user keys / dashboard credentials) alongside
    ///   this flag to actually close the allowlist.
    /// * `Some(false)` — force the allowlist open even when `api_key`
    ///   is set. Provided as an explicit escape hatch for deployments
    ///   that front the daemon with an external auth proxy and want the
    ///   in-tree dashboard to keep rendering before the reverse proxy
    ///   has attached its own credentials.
    ///
    /// Unauthenticated static assets, OAuth flow endpoints, and
    /// `/api/health*` stay reachable in every mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_auth_for_reads: Option<bool>,
    /// Acknowledges that the daemon is fronted by an external auth proxy
    /// (e.g. nginx `auth_request`, Cloudflare Access, a corporate IAM
    /// SSO sidecar) so the dashboard-reads allowlist can legitimately
    /// be left open.
    ///
    /// This flag exists because the `require_auth_for_reads =
    /// Some(false)` escape hatch is otherwise indistinguishable from a
    /// config typo: an operator who flipped it without an external
    /// proxy in front exposed `/api/agents`, `/api/sessions`,
    /// `/api/providers` to any unauthenticated reader on non-loopback
    /// binds. Per audit `require-auth-for-reads-false-leak`, the
    /// resolver now refuses to honour `Some(false)` UNLESS this flag
    /// is also set — defence in depth against a single-line config
    /// mistake.
    ///
    /// Boot also emits a warning when `bind` is non-loopback and this
    /// flag is `false`, regardless of `require_auth_for_reads`, so an
    /// operator running open-on-LAN sees the posture mismatch even if
    /// they meant to. Defaults to `false` (no external proxy
    /// assumed); set to `true` only when the proxy in front is
    /// known-good.
    #[serde(default)]
    pub external_auth_proxy: bool,
    /// Hex-encoded Ed25519 public keys (32 bytes → 64 hex chars) allowed to
    /// sign agent manifests. `verify_signed_manifest` requires the envelope's
    /// `signer_public_key` to be on this list before accepting a signature —
    /// without a trust anchor, a self-signed envelope from any attacker
    /// passes internal-consistency checks and would be indistinguishable
    /// from a legitimate one. When empty, `SignedManifest` JSON payloads are
    /// rejected outright (fail-closed). Raw unsigned TOML manifests are
    /// unaffected; this list only gates the signed-envelope path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_manifest_signers: Vec<String>,
    /// Dashboard login username. When both dashboard_user and dashboard_pass
    /// are set, the dashboard requires username/password login.
    /// Can also be set via `LIBREFANG_DASHBOARD_USER` env var.
    #[serde(default)]
    pub dashboard_user: String,
    /// Dashboard login password. Can also be set via `LIBREFANG_DASHBOARD_PASS`
    /// env var. **Recommended**: use `vault:KEY` syntax for secure storage.
    /// Example: `dashboard_pass = "vault:dashboard_password"`
    /// then run `librefang vault set dashboard_password`.
    #[serde(default)]
    pub dashboard_pass: String,
    /// Argon2id hash of the dashboard password (PHC-format string).
    /// When set, the password is verified against this hash instead of
    /// the plaintext `dashboard_pass` value. Populated automatically on
    /// first successful login (transparent upgrade from plaintext).
    #[serde(default)]
    pub dashboard_pass_hash: String,
    /// Opt-in flag for passkey (WebAuthn/FIDO2) dashboard login (#5981).
    /// Default OFF: when false the `/api/auth/passkey/*` endpoints return
    /// `503 Service Unavailable` and the dashboard hides the passkey UI.
    /// Passkey login is additive — username/password login keeps working
    /// regardless of this flag.
    #[serde(default)]
    pub passkey_enabled: bool,
    /// WebAuthn Relying Party ID — the registrable domain the dashboard is
    /// served from (e.g. `librefang.example.com` or `localhost`). It must be
    /// the effective domain of `passkey_rp_origin` (no scheme, no port). When
    /// empty, the RP-ID is derived from `passkey_rp_origin`'s host. Passkeys
    /// are bound to this value and stop working if it changes, so set it
    /// explicitly in production.
    #[serde(default)]
    pub passkey_rp_id: String,
    /// WebAuthn Relying Party origin — the full scheme+host+port the browser
    /// loads the dashboard from (e.g. `https://librefang.example.com`). Used
    /// verbatim for origin validation during ceremonies. When empty it
    /// defaults to `http://<passkey_rp_id>` for local development. Production
    /// deployments behind TLS must set the `https://` origin explicitly.
    #[serde(default)]
    pub passkey_rp_origin: String,
    /// Kernel operating mode (stable, default, dev).
    #[serde(default)]
    pub mode: KernelMode,
    /// Language/locale for CLI and messages (default: "en").
    #[serde(default = "default_language")]
    pub language: String,
    /// User configurations for RBAC multi-user support.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<UserConfig>,
    /// Named user groups (#7745). See [`GroupConfig`] for why membership is
    /// flat and how `roles` lines up with the role strings the channel layer
    /// already carries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<GroupConfig>,
    /// Fleet-wide fallback owner for artifacts created by a turn that has neither an authenticated caller nor an `owner` on the agent's manifest (#7744).
    ///
    /// An operator spec string — `user:alice`, `group:platform`, or a bare `alice` meaning `user:alice` — parsed by [`crate::principal::Principal::from_spec`].
    ///
    /// `None` (the default) means unowned artifacts stay unowned rather than being attributed to a synthetic principal nobody chose.
    /// The first artifact created with no principal resolvable logs one `WARN` per daemon naming this key ([`crate::principal::warn_once_unowned`]), so the gap is visible without being fatal or noisy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_owner: Option<String>,
    /// Maps platform-native channel roles (Telegram admin, Discord guild
    /// roles, Slack workspace roles) to LibreFang `UserRole`. Used by
    /// `AuthManager::resolve_role_for_sender` after explicit `UserConfig.role`
    /// is consulted (explicit beats channel-derived; both beat default-deny).
    #[serde(default, skip_serializing_if = "ChannelRoleMapping::is_empty")]
    pub channel_role_mapping: ChannelRoleMapping,
    /// MCP server configurations for external tool integration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServerConfigEntry>,
    /// Where the `POST/PUT/DELETE /api/mcp/servers` handlers persist a
    /// runtime change. `file` (the default) rewrites `config.toml`, preserving
    /// the pre-#6113 behaviour. `db` writes the SQLite `mcp_server_configs`
    /// table instead and leaves `config.toml` untouched, so MCP servers can be
    /// managed at runtime when `config.toml` is read-only (e.g. a Kubernetes
    /// ConfigMap — the #6021 motivation). The boot merge already lets DB rows
    /// override the file-backed list by name; this knob only selects the write
    /// target. Changing it takes effect on the next write — no restart needed.
    #[serde(default)]
    pub mcp_runtime_store: McpRuntimeStore,
    /// Reusable named taint rule sets referenced by
    /// [`McpTaintToolPolicy::rule_sets`]. Each entry defines a group of
    /// taint rules with a severity action (block / warn / log) that the
    /// MCP scanner applies to every tool that opts in.
    ///
    /// **Hot-reload caveat:** the kernel snapshots this list onto each
    /// connected MCP server at install / reload time. Edits to
    /// `[[taint_rules]]` followed by a config reload do NOT propagate to
    /// already-connected MCP servers until the server itself is reloaded
    /// (e.g. via `reload_mcp_server_config` or a daemon restart). The
    /// snapshot keeps the scanner's view stable for the lifetime of a
    /// single tool call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taint_rules: Vec<NamedTaintRuleSet>,
    /// Per-tool taint actions for **runtime** (non-MCP) egress sinks — `[taint_policy.tools.<tool>] default = "scan" | "ask" | "skip"`.
    ///
    /// Kept separate from `taint_rules` on purpose: rule sets only exist for the MCP scanner, which walks a JSON argument tree; runtime sinks have named egress fields and consult this table directly.
    /// An absent entry means `scan`, so an empty table preserves the historical hard block.
    #[serde(default, skip_serializing_if = "RuntimeTaintPolicy::is_empty")]
    pub taint_policy: RuntimeTaintPolicy,
    /// A2A (Agent-to-Agent) protocol configuration.
    #[serde(default)]
    pub a2a: Option<A2aConfig>,
    /// Usage footer mode (what to show after each response).
    #[serde(default)]
    pub usage_footer: UsageFooterMode,
    /// Cost optimization mode for stable prompt prefixes.
    ///
    /// When enabled, LibreFang avoids volatile system-prompt additions that
    /// change every turn (for example recalled memory append and canonical
    /// context injection), improving provider-side prompt cache hit rates.
    #[serde(default)]
    pub stable_prefix_mode: bool,
    /// Web tools configuration (search + fetch).
    #[serde(default)]
    pub web: WebConfig,
    /// Fallback providers tried in order if the primary fails.
    /// Configure in config.toml as `[[fallback_providers]]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_providers: Vec<FallbackProviderConfig>,
    /// Credential pools — multi-key rotation per provider.
    /// Configure in config.toml as `[[credential_pools]]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_pools: Vec<CredentialPoolConfig>,
    /// Org-wide LLM provider allowlist (governance, issue #6459).
    /// Configure in config.toml as `[providers]`. Empty (default) means
    /// "no restriction — all providers allowed"; a non-empty `allowed` list
    /// is enforced fail-closed at driver resolution time. See
    /// [`ProvidersConfig`].
    #[serde(default)]
    pub providers: ProvidersConfig,
    /// `[llm]` section — currently carries the auxiliary side-task chain
    /// configuration. See [`LlmConfig`] / [`AuxiliaryConfig`].
    #[serde(default)]
    pub llm: LlmConfig,
    /// Browser automation configuration.
    #[serde(default)]
    pub browser: BrowserConfig,
    /// Extensions & integrations configuration.
    #[serde(default)]
    pub extensions: ExtensionsConfig,
    /// Skills configuration (bundled + user-installed skills).
    #[serde(default)]
    pub skills: SkillsConfig,
    /// Credential vault configuration.
    #[serde(default)]
    pub vault: VaultConfig,
    /// Root directory for agent workspaces. Default: `~/.librefang/workspaces`
    #[serde(default)]
    pub workspaces_dir: Option<PathBuf>,
    /// Custom log directory. When set, log files are written here instead of
    /// the default `~/.librefang/` directory.
    #[serde(default)]
    pub log_dir: Option<PathBuf>,
    /// Media understanding configuration.
    #[serde(default)]
    pub media: crate::media::MediaConfig,
    /// Kernel-global media capability routing — which provider and model
    /// services each modality the agent's own model cannot handle.
    ///
    /// ```toml
    /// [capabilities]
    /// image_understanding = "openai/gpt-4o"
    /// speech_to_text = { provider = "groq", model = "whisper-large-v3" }
    /// ```
    ///
    /// Every agent inherits this block; `agent.toml`'s own `[capabilities]`
    /// overrides it key by key. Resolution is agent > global > the historical
    /// `[media] image_provider` / `audio_provider` selectors > env-var
    /// auto-detection.
    #[serde(default)]
    pub capabilities: crate::media::CapabilityRouting,
    /// Link understanding configuration.
    #[serde(default)]
    pub links: crate::media::LinkConfig,
    /// Config hot-reload settings.
    #[serde(default)]
    pub reload: ReloadConfig,
    /// Webhook trigger configuration (external event injection).
    #[serde(default)]
    pub webhook_triggers: Option<WebhookTriggerConfig>,
    /// Event-driven trigger system configuration (cooldowns, depth limits, etc.).
    #[serde(default)]
    pub triggers: TriggersConfig,
    /// Execution approval policy.
    #[serde(default, alias = "approval_policy")]
    pub approval: crate::approval::ApprovalPolicy,
    /// Notification engine configuration for approval alerts and task state notifications.
    #[serde(default)]
    pub notification: crate::approval::NotificationConfig,
    /// Cron scheduler max total jobs across all agents. Default: 500.
    #[serde(default = "default_max_cron_jobs")]
    pub max_cron_jobs: usize,
    /// Maximum estimated token count for the cron session before automatic
    /// pruning. Oldest messages are removed from the front of the session
    /// until the estimated count falls below this threshold.
    ///
    /// `None` (default) disables pruning and preserves existing behaviour.
    /// Set to e.g. `100000` for a rolling 100k-token window.
    #[serde(default)]
    pub cron_session_max_tokens: Option<u64>,
    /// Maximum number of messages retained in a cron session. When the
    /// session exceeds this count the oldest messages are pruned before
    /// each cron fire. Applied in addition to `cron_session_max_tokens`.
    ///
    /// `None` (default) disables message-count pruning.
    ///
    /// NOTE (#5138): the memory substrate independently enforces a hard
    /// persistence ceiling of [`MAX_PERSISTED_SESSION_MESSAGES`] messages
    /// per session, applied at `save_session` regardless of this value. A
    /// `cron_session_max_messages` set *above* that ceiling cannot keep
    /// more than [`MAX_PERSISTED_SESSION_MESSAGES`] across daemon restarts —
    /// the tail beyond the ceiling is silently truncated on save. Config
    /// validation emits a warning when this value exceeds the ceiling so
    /// the discrepancy is not invisible.
    #[serde(default)]
    pub cron_session_max_messages: Option<usize>,
    /// Fraction of the effective token budget (post-prune) at which the
    /// kernel emits a `tracing::warn!` for a Persistent cron session
    /// approaching the provider context window. Closes the operator-
    /// visibility gap from #3693: pruning prevents the hard 400 from
    /// the provider, but without this warn the trend is invisible until
    /// a fire actually fails.
    ///
    /// Applied against the effective limit:
    ///   1. `cron_session_max_tokens` if set, else
    ///   2. [`Self::cron_session_warn_total_tokens`] as a fallback ceiling.
    ///
    /// Skipped entirely when both are `None`, or when this value is
    /// `None` / `<= 0.0` / `> 1.0`.
    ///
    /// Default: `Some(0.8)` — warn at 80% of the budget.
    #[serde(default = "default_cron_session_warn_fraction")]
    pub cron_session_warn_fraction: Option<f64>,
    /// Fallback context-window ceiling used by
    /// [`Self::cron_session_warn_fraction`] when
    /// `cron_session_max_tokens` is unset. Lets operators get growth
    /// warnings even on agents that have not opted into pruning.
    ///
    /// Default: `Some(200_000)` — matches the typical Claude / GPT-4
    /// long-context window. Set to `None` to disable the fallback
    /// (warn only fires when `cron_session_max_tokens` is explicitly
    /// configured).
    #[serde(default = "default_cron_session_warn_total_tokens")]
    pub cron_session_warn_total_tokens: Option<u64>,
    /// Compaction strategy applied when the cron session exceeds
    /// `cron_session_max_tokens` or `cron_session_max_messages` (#3693).
    ///
    /// - `"prune"` (default) — drop oldest messages from the front until the
    ///   budget is satisfied. Identical to the pre-#3693 behaviour.
    /// - `"summarize_trim"` — summarize the messages that would be dropped with
    ///   a lightweight LLM call, replace them with a single synthetic summary
    ///   message, then keep the most recent
    ///   `cron_session_compaction_keep_recent` messages verbatim. Falls back to
    ///   `prune` (with a `tracing::warn!`) when the LLM call fails.
    ///
    /// Only takes effect when at least one size cap (`cron_session_max_tokens`
    /// or `cron_session_max_messages`) is configured. The field is ignored and
    /// session-mode-`new` jobs always skip this path entirely.
    #[serde(default)]
    pub cron_session_compaction_mode: CronCompactionMode,
    /// Number of recent messages to preserve verbatim after summarization when
    /// `cron_session_compaction_mode = "summarize_trim"` is active.
    ///
    /// The LLM summary replaces everything older than the kept tail.
    ///
    /// **Reasonable range**: `1` – `64`. Values below `1` are clamped to `1` at
    /// runtime. Values larger than the current session length are silently
    /// clamped to the session length (nothing gets summarized in that case and
    /// the code falls back to plain prune). Setting this to a very large number
    /// defeats the purpose of summarization. Default: `8`.
    #[serde(default = "default_cron_session_compaction_keep_recent")]
    pub cron_session_compaction_keep_recent: usize,
    /// Config include files — loaded and deep-merged before the root config.
    /// Paths are relative to the root config file's directory.
    /// Security: absolute paths and `..` components are rejected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    /// Shell/exec security policy.
    #[serde(default)]
    pub exec_policy: ExecPolicy,
    /// Agent bindings for multi-account routing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<AgentBinding>,
    /// Broadcast routing configuration.
    #[serde(default)]
    pub broadcast: BroadcastConfig,
    /// Auto-reply background engine configuration.
    #[serde(default)]
    pub auto_reply: AutoReplyConfig,
    /// Canvas (A2UI) configuration.
    #[serde(default)]
    pub canvas: CanvasConfig,
    /// Text-to-speech configuration.
    #[serde(default)]
    pub tts: TtsConfig,
    /// Docker container sandbox configuration.
    #[serde(default)]
    pub docker: DockerSandboxConfig,
    /// Pluggable tool-execution backend selection (#3332).
    /// Default: `local` — keeps the long-standing subprocess-on-daemon
    /// behavior. Set to `ssh` / `daytona` (with the matching subtable)
    /// to route tool exec to a remote / managed host. Per-agent
    /// override available via `agent.toml: tool_exec_backend`.
    #[serde(default)]
    pub tool_exec: crate::tool_exec::ToolExecConfig,
    /// Device pairing configuration.
    #[serde(default)]
    pub pairing: PairingConfig,
    /// Auth profiles for key rotation (provider name → profiles).
    /// Uses `BTreeMap` for deterministic serialisation order (avoids prompt-cache
    /// invalidation when the same providers are configured across restarts; see #3757).
    #[serde(default)]
    pub auth_profiles: BTreeMap<String, Vec<AuthProfile>>,
    /// Extended thinking configuration.
    #[serde(default)]
    pub thinking: Option<ThinkingConfig>,
    /// Global spending budget configuration.
    #[serde(default)]
    pub budget: BudgetConfig,
    /// Provider base URL overrides (provider ID → custom base URL).
    /// e.g. `ollama = "http://192.168.1.100:11434/v1"`
    /// Uses `BTreeMap` for deterministic serialisation order (see #3757).
    #[serde(default)]
    pub provider_urls: BTreeMap<String, String>,
    /// Per-provider proxy URL overrides (provider ID → proxy URL).
    /// Allows routing specific providers through a proxy while others connect directly.
    /// e.g. `openai = "http://proxy.corp:8080"`, `ollama = ""` (direct)
    /// Uses `BTreeMap` for deterministic serialisation order (see #3757).
    #[serde(default)]
    pub provider_proxy_urls: BTreeMap<String, String>,
    /// Per-provider HTTP request timeout overrides in seconds (provider ID → seconds).
    ///
    /// Overrides the HTTP client's default read timeout for LLM API requests to the
    /// specified provider. Useful for slower providers or long-context workloads.
    /// e.g. `ollama = 300`, `anthropic = 120`
    ///
    /// Only applies to HTTP API drivers (OpenAI-compatible, Anthropic, Gemini, etc.).
    /// CLI-based providers (claude-code, qwen-code, etc.) use `message_timeout_secs`.
    /// Uses `BTreeMap` for deterministic serialisation order (see #3757).
    #[serde(default)]
    pub provider_request_timeout_secs: BTreeMap<String, u64>,
    /// Per-provider in-driver retry-count overrides (provider ID → retries).
    ///
    /// Caps the number of re-attempts the HTTP-API driver makes for a single
    /// LLM call on retryable failures — server throttling (429 / 529 / 503),
    /// transient overloads, and transport-layer errors (connection refused /
    /// TLS / read timeout, #10). The request is issued at most `retries + 1`
    /// times. Absent providers use the compiled default of 3 (four total
    /// attempts); set `0` to disable in-driver retries for a provider and rely
    /// solely on the `FallbackChain`. e.g. `openai = 5`, `ollama = 0`.
    ///
    /// Only applies to HTTP API drivers (OpenAI-compatible, Anthropic, Gemini,
    /// Vertex AI, Bedrock). CLI-based providers do not run the retry loop and
    /// ignore this. Uses `BTreeMap` for deterministic serialisation (see #3757).
    #[serde(default)]
    pub provider_max_retries: BTreeMap<String, u32>,
    /// Provider region selection (provider ID → region name).
    /// Selects a regional endpoint from the provider's `[provider.regions]` map.
    /// e.g. `qwen = "us"` to use the US endpoint instead of China mainland.
    /// Uses `BTreeMap` for deterministic serialisation order (see #3757).
    #[serde(default)]
    pub provider_regions: BTreeMap<String, String>,
    /// Provider API key env var overrides (provider ID → env var name).
    /// For custom/unknown providers, maps the provider name to the environment
    /// variable holding the API key. e.g. `nvidia = "NVIDIA_API_KEY"`.
    /// If not set, the convention `{PROVIDER_UPPER}_API_KEY` is used automatically.
    /// Uses `BTreeMap` for deterministic serialisation order (see #3757).
    #[serde(default)]
    pub provider_api_keys: BTreeMap<String, String>,
    /// Interval in seconds between reachability probes of local providers
    /// (Ollama, vLLM, LM Studio, lemonade).
    ///
    /// Lower values make the dashboard react faster to `brew services
    /// start/stop ollama` at the cost of extra HTTP calls to `/api/tags`.
    /// 60 s is the default — it keeps the UI responsive without noticeably
    /// loading a local Ollama daemon. Dev machines flipping Ollama on/off
    /// frequently can drop to 10; long-lived production boxes can raise to
    /// 300+ since the state rarely changes.
    ///
    /// Zero or values below the probe timeout (2 s) are treated as 60.
    #[serde(default = "default_local_probe_interval_secs")]
    pub local_probe_interval_secs: u64,
    /// Vertex AI provider configuration.
    #[serde(default)]
    pub vertex_ai: VertexAiConfig,
    /// Azure OpenAI provider configuration.
    #[serde(default)]
    pub azure_openai: AzureOpenAiConfig,
    /// OAuth client ID overrides for PKCE flows.
    #[serde(default)]
    pub oauth: OAuthConfig,
    /// Sidecar channel adapters (external process-based).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sidecar_channels: Vec<SidecarChannelConfig>,
    /// HTTP proxy configuration for all outbound connections.
    #[serde(default)]
    pub proxy: ProxyConfig,
    /// Enable LLM provider prompt caching (default: true).
    ///
    /// When enabled, the runtime adds provider-specific cache hints to system
    /// prompts and tool definitions so that repeated prefixes are cached:
    /// - **Anthropic**: `cache_control: {"type": "ephemeral"}` on system blocks.
    /// - **OpenAI**: automatic prefix caching (response cache stats are parsed).
    #[serde(default = "default_prompt_caching")]
    pub prompt_caching: bool,
    /// Prompt cache breakpoint strategy (#4970).
    ///
    /// Anthropic and compatible providers reuse a request's prefix when
    /// explicit `cache_control` breakpoints anchor stable text. The
    /// strategy selects which stability anchors are emitted:
    ///
    /// - `disabled` — no breakpoints emitted; the prefix is still cached
    ///   automatically by providers that support it (OpenAI / DeepSeek)
    ///   above their own length thresholds, but Anthropic gets no hint.
    /// - `system_only` — one breakpoint at the end of the system block.
    ///   Caches `(system)` only; tool schemas and history are re-billed
    ///   every turn.
    /// - `system_and_N` (default `system_and_3`) — adds the last-tool
    ///   marker and an N-deep rolling window over the most recent
    ///   messages. Anthropic enforces a hard cap of 4 `cache_control`
    ///   breakpoints per request; effective N is clipped accordingly.
    ///
    /// The master switch is still [`Self::prompt_caching`]: when that
    /// is `false`, the strategy is ignored and no markers are written.
    #[serde(default)]
    pub prompt_cache: PromptCacheConfig,
    /// Session retention policy (automatic cleanup of old/excess sessions).
    #[serde(default)]
    pub session: SessionConfig,
    /// Session artifact store (content-addressed blobs plus versioned rows).
    #[serde(default)]
    pub artifacts: ArtifactConfig,
    /// Session compaction configuration (LLM-based history summarization).
    #[serde(default)]
    pub compaction: CompactionTomlConfig,
    /// Gateway-level safety-net compression (#4972). Cheap pre-loop pass
    /// that prunes oversized tool results and oldest non-pinned messages
    /// when a session has grown past the model's context window *between*
    /// turns, before the first LLM call. Runs at a higher threshold (0.85)
    /// than the agent-level compactor (0.70) — they are complementary, not
    /// alternatives. See [`GatewayCompressionConfig`].
    #[serde(default)]
    pub gateway_compression: GatewayCompressionConfig,
    /// Message queue configuration (depth limits, TTL, concurrency).
    #[serde(default)]
    pub queue: QueueConfig,
    /// Usage/metering retention for the `usage_events` table (#7891).
    #[serde(default)]
    pub usage: UsageConfig,
    /// Task-board (shared task queue) safety knobs — see [`TaskBoardConfig`].
    #[serde(default)]
    pub task_board: TaskBoardConfig,
    /// External authentication provider configuration (OAuth2/OIDC).
    #[serde(default)]
    pub external_auth: ExternalAuthConfig,
    /// Tool policy configuration (global deny/allow rules, groups, depth limits).
    #[serde(default)]
    pub tool_policy: crate::tool_policy::ToolPolicy,
    /// Proactive memory (mem0-style) configuration.
    #[serde(default)]
    pub proactive_memory: crate::memory::ProactiveMemoryConfig,
    /// Auto-dream (background memory consolidation) configuration.
    #[serde(default)]
    pub auto_dream: AutoDreamConfig,
    /// RL rollout trajectory export configuration (#3330 / #3331).
    #[serde(default)]
    pub rl_export: RlExportConfig,
    /// Pluggable context engine configuration.
    #[serde(default)]
    pub context_engine: ContextEngineTomlConfig,
    /// Audit log configuration.
    #[serde(default)]
    pub audit: AuditConfig,
    /// Health check configuration.
    #[serde(default)]
    pub health_check: HealthCheckConfig,
    /// Heartbeat monitor configuration (global defaults for autonomous agents).
    #[serde(default)]
    pub heartbeat: HeartbeatTomlConfig,
    /// Plugin registry configuration.
    #[serde(default)]
    pub plugins: PluginsConfig,
    /// Registry sync configuration (cache TTL, etc.).
    #[serde(default)]
    pub registry: RegistryConfig,
    /// Hands marketplace configuration (SSRF allowlist for a caller-supplied
    /// `registry_url` on the install endpoint).
    #[serde(default)]
    pub hands: HandsConfig,
    /// PII privacy controls for LLM context filtering.
    #[serde(default)]
    pub privacy: PrivacyConfig,
    /// Strict config mode: when `true`, the daemon refuses to start if the
    /// config file contains unknown or unrecognised fields. When `false`
    /// (the default), unknown fields are logged as warnings but the daemon
    /// boots normally. This is the "tolerant mode" toggle.
    #[serde(default)]
    pub strict_config: bool,
    /// Override path to the Qwen Code CLI binary.
    ///
    /// When LibreFang runs as a daemon/service the subprocess may not inherit
    /// the user's full PATH, so the `qwen` binary is not found even though it
    /// is installed.  Set this to the absolute path of the CLI
    /// (e.g. `"/home/user/.local/bin/qwen"`).
    ///
    /// Alternatively you can set `provider_urls.qwen-code` to the same value.
    #[serde(default)]
    pub qwen_code_path: Option<String>,
    /// Input sanitization / prompt-injection detection for channel messages.
    #[serde(default)]
    pub sanitize: SanitizeConfig,
    /// File-based input inbox configuration.
    /// Drop text files into a directory and they are dispatched to agents.
    #[serde(default)]
    pub inbox: InboxConfig,
    /// Telemetry / observability configuration (OpenTelemetry + Prometheus).
    #[serde(default)]
    pub telemetry: TelemetryConfig,
    /// Prompt intelligence configuration (versioning + A/B testing).
    #[serde(default)]
    pub prompt_intelligence: PromptIntelligenceConfig,
    /// CLI update channel (stable, beta, rc).
    /// Controls which releases `librefang update` considers.
    #[serde(default)]
    pub update_channel: UpdateChannel,
    /// API and WebSocket rate limiting configuration.
    #[serde(default)]
    pub rate_limit: RateLimitConfig,
    /// Timeout for individual tool executions in seconds.
    /// Increase for browser automation or long-running builds.
    #[serde(default = "default_tool_timeout_secs")]
    pub tool_timeout_secs: u64,
    /// Per-tool timeout overrides. Exact key matches take priority over glob
    /// patterns; among globs, the longest matching pattern wins (most specific
    /// first). Falls back to `tool_timeout_secs` when no entry matches.
    ///
    /// Example:
    /// ```toml
    /// [tool_timeouts]
    /// agent_send    = 600
    /// agent_spawn   = 600
    /// "mcp_browser_*" = 900
    /// shell_exec    = 300
    /// ```
    #[serde(default)]
    pub tool_timeouts: std::collections::BTreeMap<String, u64>,
    /// Maximum upload size in bytes (default: 10 MB).
    /// Enterprise deployments may need larger file uploads.
    #[serde(default = "default_max_upload_size_bytes")]
    pub max_upload_size_bytes: usize,
    /// Maximum number of `POST /api/agents/{id}/upload` requests allowed to be
    /// mid-flight at once (default: 8).
    /// `upload_file` extracts `axum::body::Bytes`, buffering the whole body in
    /// RAM before the handler runs, so uncapped concurrency at `max_upload_size_bytes`
    /// costs `concurrent_requests * max_upload_size_bytes` in RSS. This bounds
    /// worst-case peak RAM from the upload path to `max_concurrent_uploads * max_upload_size_bytes`.
    #[serde(default = "default_max_concurrent_uploads")]
    pub max_concurrent_uploads: usize,
    /// Maximum number of concurrent background LLM calls across all agents.
    /// Increase on high-core servers that can handle more parallel inference.
    #[serde(default = "default_max_concurrent_bg_llm")]
    pub max_concurrent_bg_llm: usize,
    /// Maximum inter-agent call depth to prevent infinite recursion (A->B->C->...).
    /// Complex workflows may need deeper agent chains.
    #[serde(default = "default_max_agent_call_depth")]
    pub max_agent_call_depth: u32,
    /// Maximum request body size in bytes (global safety net).
    /// Individual endpoints may enforce tighter limits.
    #[serde(default = "default_max_request_body_bytes")]
    pub max_request_body_bytes: usize,
    /// Terminal / CLI access control configuration.
    #[serde(default)]
    pub terminal: TerminalConfig,
    /// Direct tool-invocation endpoint allowlist. Fail-closed: the
    /// `POST /api/tools/{name}/invoke` route rejects every request unless
    /// `tool_invoke.enabled` is `true` and the tool name matches a pattern
    /// in `tool_invoke.allowlist`.
    #[serde(default)]
    pub tool_invoke: ToolInvokeConfig,
    /// Parallel-tool dispatcher configuration. PR-3 schema only — runtime
    /// integration lands in PR-4. See [`ParallelToolsConfig`].
    #[serde(default)]
    pub parallel_tools: ParallelToolsConfig,
    /// Tool-result context budget and artifact spill configuration.
    /// See [`ToolResultsConfig`] for knob descriptions.  The primary active
    /// mechanism is artifact spill (responses > `spill_threshold_bytes` are
    /// written to disk and replaced with a stub + `read_artifact` handle).
    /// The cumulative budget and history fold knobs are wired but deferred
    /// — see #3347 2/N and 3/N.
    #[serde(default)]
    pub tool_results: ToolResultsConfig,
    /// How long (in minutes) a workflow run may remain in the `Running` or
    /// `Pending` state before it is considered stale after a daemon restart.
    ///
    /// On boot the engine scans all persisted runs and marks any that are
    /// older than this threshold as `Failed` with the error
    /// `"Interrupted by daemon restart"`.  Set to `0` to disable recovery.
    /// Default: `60` minutes.
    #[serde(default = "default_workflow_stale_timeout_minutes")]
    pub workflow_stale_timeout_minutes: u64,
    /// Default wall-clock timeout (seconds) for an entire workflow run.
    ///
    /// Individual workflows can override this via `Workflow::total_timeout_secs`.
    /// When both are `None` the workflow runs unbounded (no total timeout).
    /// Default: `None` (unbounded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_default_total_timeout_secs: Option<u64>,
    /// Background autonomous-loop executor knobs (issue #5168).
    /// Currently governs the rate-limit circuit breaker that stops a
    /// continuous / periodic loop from re-firing forever when the LLM
    /// provider is rate-limited or quota-exhausted.
    #[serde(default)]
    pub background: BackgroundConfig,
}

/// Input sanitization mode for channel messages.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum SanitizeMode {
    /// No checking — all messages pass through. Set `mode = "off"` in
    /// `[sanitize]` to opt out of prompt-injection detection.
    Off,
    /// Log a warning but allow the message through.
    Warn,
    /// Reject the message and send an error to the user (default).
    #[default]
    Block,
}

/// Configuration for channel input sanitization / prompt-injection detection.
///
/// The sanitizer is **enabled by default** (mode = "block"). To opt out set
/// `disable_input_sanitizer = true` in `[sanitize]` or change `mode`:
///
/// ```toml
/// [sanitize]
/// mode = "block"          # off | warn | block  (default: block)
/// max_message_length = 32768
/// custom_block_patterns = ["(?i)secret\\s+code"]
/// # disable_input_sanitizer = true  # emergency opt-out
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct SanitizeConfig {
    /// Sanitization mode.
    pub mode: SanitizeMode,
    /// Maximum allowed message length in bytes (default: 32 768).
    pub max_message_length: usize,
    /// Additional regex patterns that should trigger a block/warn.
    pub custom_block_patterns: Vec<String>,
    /// Emergency opt-out: set to `true` to disable all input sanitization.
    /// Not recommended for production — prefer `mode = "warn"` for monitoring
    /// without blocking, or `mode = "off"` for a softer disable.
    #[serde(default)]
    pub disable_input_sanitizer: bool,
}

impl Default for SanitizeConfig {
    fn default() -> Self {
        Self {
            mode: SanitizeMode::Block,
            max_message_length: 32768,
            custom_block_patterns: Vec::new(),
            disable_input_sanitizer: false,
        }
    }
}

/// Azure OpenAI provider configuration.
///
/// Azure OpenAI uses a different URL format and authentication header
/// than standard OpenAI. Configure in config.toml:
/// ```toml
/// [azure_openai]
/// endpoint = "https://my-resource.openai.azure.com"
/// deployment = "gpt-4o"
/// api_version = "2024-02-01"
/// ```
///
/// Environment variable fallbacks:
/// - `AZURE_OPENAI_ENDPOINT` for the resource URL
/// - `AZURE_OPENAI_API_VERSION` for the API version (default: "2024-02-01")
/// - `AZURE_OPENAI_DEPLOYMENT` for the deployment name
/// - `AZURE_OPENAI_API_KEY` for the API key
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct AzureOpenAiConfig {
    /// Azure resource endpoint URL (e.g., "https://my-resource.openai.azure.com").
    /// Falls back to `AZURE_OPENAI_ENDPOINT` env var.
    pub endpoint: Option<String>,
    /// Azure OpenAI API version (default: "2024-02-01").
    /// Falls back to `AZURE_OPENAI_API_VERSION` env var.
    pub api_version: Option<String>,
    /// Azure deployment name (e.g., "gpt-4o").
    /// Falls back to `AZURE_OPENAI_DEPLOYMENT` env var.
    /// If not set, the model name from `default_model.model` is used.
    pub deployment: Option<String>,
}

/// Vertex AI provider configuration.
///
/// Configure in config.toml:
/// ```toml
/// [vertex_ai]
/// project_id = "my-gcp-project"
/// region = "us-central1"
/// credentials_path = "/path/to/service-account.json"
/// ```
///
/// Credentials resolution order:
/// 1. `credentials_path` in config (JSON string or file path)
/// 2. `VERTEX_AI_SERVICE_ACCOUNT_JSON` env var
/// 3. `GOOGLE_APPLICATION_CREDENTIALS` env var (file path)
/// 4. `gcloud auth print-access-token` CLI fallback
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct VertexAiConfig {
    /// GCP project ID. Falls back to `VERTEX_AI_PROJECT_ID`,
    /// `GOOGLE_CLOUD_PROJECT`, or the `project_id` field in the service account JSON.
    pub project_id: Option<String>,
    /// GCP region for the Vertex AI endpoint (default: "us-central1").
    /// Falls back to `VERTEX_AI_REGION` or `GOOGLE_CLOUD_REGION` env var.
    pub region: Option<String>,
    /// Path to a GCP service account JSON key file, or the raw JSON string.
    /// Falls back to `VERTEX_AI_SERVICE_ACCOUNT_JSON` or
    /// `GOOGLE_APPLICATION_CREDENTIALS` env var.
    pub credentials_path: Option<String>,
}

/// External authentication provider configuration (OAuth2/OIDC).
///
/// Allows delegating user authentication to an external identity provider
/// (Okta, Auth0, Keycloak, Google, GitHub, Microsoft, etc.).
///
/// Single provider (backward-compatible):
/// ```toml
/// [external_auth]
/// enabled = true
/// issuer_url = "https://accounts.google.com"
/// client_id = "your-client-id.apps.googleusercontent.com"
/// client_secret_env = "LIBREFANG_OAUTH_CLIENT_SECRET"
/// redirect_url = "http://127.0.0.1:4545/api/auth/callback"
/// scopes = ["openid", "profile", "email"]
/// ```
///
/// Multiple providers:
/// ```toml
/// [external_auth]
/// enabled = true
///
/// [[external_auth.providers]]
/// id = "google"
/// display_name = "Google"
/// issuer_url = "https://accounts.google.com"
/// client_id = "your-google-client-id"
/// client_secret_env = "GOOGLE_OAUTH_CLIENT_SECRET"
///
/// [[external_auth.providers]]
/// id = "github"
/// display_name = "GitHub"
/// issuer_url = "https://token.actions.githubusercontent.com"
/// auth_url = "https://github.com/login/oauth/authorize"
/// token_url = "https://github.com/login/oauth/access_token"
/// userinfo_url = "https://api.github.com/user"
/// client_id = "your-github-client-id"
/// Pluggable context engine configuration.
///
/// Configure in config.toml:
/// ```toml
/// [context_engine]
/// engine = "default"     # built-in engine: "default"
///
/// [context_engine.hooks]
/// ingest = "~/.librefang/plugins/my_recall.py"
/// after_turn = "~/.librefang/plugins/my_indexer.py"
/// ```
///
/// Heavy hooks (`assemble`, `compact`) always run in Rust for performance.
/// Light hooks (`ingest`, `after_turn`) can be overridden with Python scripts
/// using the same JSON stdin/stdout protocol as Python agents.
///
/// # Usage
///
/// **Simple (plugin-based):**
/// ```toml
/// [context_engine]
/// plugin = "qdrant-recall"   # resolves to ~/.librefang/plugins/qdrant-recall/
/// ```
///
/// **Manual (direct hook paths):**
/// ```toml
/// [context_engine.hooks]
/// ingest = "~/.librefang/scripts/my_recall.py"
/// after_turn = "~/.librefang/scripts/my_indexer.py"
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ContextEngineTomlConfig {
    /// Built-in engine name. Supported values:
    /// - `"default"`: plain [`DefaultContextEngine`] with no additional wrapping
    /// - `"summary"`: [`SummaryContextEngine`] — threshold-gated LLM summarisation
    ///   that fires when prompt tokens cross ~80 % of the context window
    /// - `"no_compact"`: [`NoCompactContextEngine`] — disables automatic compaction
    ///   while wiring all other lifecycle hooks
    ///
    /// Default: `"default"`.
    pub engine: String,
    /// Plugin name. Resolves to `~/.librefang/plugins/<name>/plugin.toml`.
    /// Takes precedence over manual `hooks` if set.
    pub plugin: Option<String>,
    /// Stack multiple plugins on a single context engine.
    ///
    /// When 2 or more plugin names are listed the runtime builds a
    /// [`StackedContextEngine`] that chains them in declaration order.
    /// Ignored when fewer than 2 entries are present; use `plugin` for the
    /// single-plugin case instead.
    ///
    /// Example:
    /// ```toml
    /// [context_engine]
    /// plugin_stack = ["qdrant-recall", "my-indexer"]
    /// ```
    #[serde(default)]
    pub plugin_stack: Option<Vec<String>>,
    /// Priority weight for each layer in `plugin_stack` (default 1.0).
    ///
    /// Higher weights cause that layer's recalled memories to appear first in
    /// the merged ingest result.  Values are matched by position — the first
    /// weight applies to the first entry in `plugin_stack`, and so on.
    /// Missing trailing weights default to `1.0`.
    ///
    /// Example:
    /// ```toml
    /// [context_engine]
    /// plugin_stack = ["qdrant-recall", "my-indexer"]
    /// plugin_stack_weights = [2.0, 1.0]   # qdrant-recall has higher priority
    /// ```
    #[serde(default)]
    pub plugin_stack_weights: Vec<f32>,
    /// Optional Python script hooks that override specific lifecycle methods.
    pub hooks: ContextEngineHooks,
    /// Plugin registries (GitHub repos) to browse for installable plugins.
    /// Defaults to the official `librefang/librefang-registry`.
    #[serde(default = "default_plugin_registries")]
    pub plugin_registries: Vec<PluginRegistrySource>,
    /// When `true` (default), repeated `file_read` calls on the same path in a
    /// session are collapsed: if the on-disk content's hash matches a prior
    /// read in the same session, the tool returns a short
    /// `[File already read — content unchanged since turn N. See above for
    /// full content.]` stub instead of the full body. If the hash differs,
    /// the result is prefixed with
    /// `[File updated since last read at turn N]`. Set to `false` to send the
    /// full file content every time (legacy behaviour). The tracker is reset
    /// whenever automatic context compression fires, because the prior full
    /// content is no longer present in the history (#4971).
    #[serde(default = "default_deduplicate_file_reads")]
    pub deduplicate_file_reads: bool,
    /// Out-of-process context engine, selected with `engine = "sidecar"`.
    ///
    /// The daemon spawns the configured command and delegates the async
    /// lifecycle hooks (`ingest`, `assemble`, `after_turn`, `bootstrap`) to it
    /// over a newline-delimited JSON request/reply protocol; LLM-bearing
    /// compaction and the cheap synchronous hooks stay in Rust. Any sidecar
    /// failure falls back to the built-in engine, so a flaky context process
    /// never breaks a turn. See `docs/architecture/sidecar-context-engine.md`.
    #[serde(default)]
    pub sidecar: Option<ContextEngineSidecarConfig>,
}

/// Default for [`ContextEngineTomlConfig::deduplicate_file_reads`]: enabled.
fn default_deduplicate_file_reads() -> bool {
    true
}

/// Configuration for an out-of-process context engine (`engine = "sidecar"`).
///
/// ```toml
/// [context_engine]
/// engine = "sidecar"
///
/// [context_engine.sidecar]
/// command = "python3"
/// args = ["/home/me/.librefang/context_engines/recall.py"]
/// request_timeout_secs = 30
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ContextEngineSidecarConfig {
    /// Executable to launch (resolved via `PATH`).
    pub command: String,
    /// Arguments passed to the command.
    pub args: Vec<String>,
    /// Per-request wall-clock timeout. A request that exceeds it falls back to
    /// the built-in engine for that call. `0` means the compiled default (30s).
    pub request_timeout_secs: u64,
}

impl Default for ContextEngineSidecarConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            args: Vec::new(),
            request_timeout_secs: 30,
        }
    }
}

impl Default for ContextEngineTomlConfig {
    fn default() -> Self {
        Self {
            engine: "default".to_string(),
            plugin: None,
            plugin_stack: None,
            plugin_stack_weights: Vec::new(),
            hooks: ContextEngineHooks::default(),
            plugin_registries: default_plugin_registries(),
            deduplicate_file_reads: default_deduplicate_file_reads(),
            sidecar: None,
        }
    }
}

/// A plugin registry source — a GitHub `owner/repo` with a `plugins/` directory.
///
/// ```toml
/// [[context_engine.plugin_registries]]
/// name = "Official"
/// github_repo = "librefang/librefang-registry"
///
/// [[context_engine.plugin_registries]]
/// name = "My Company"
/// github_repo = "acme-corp/librefang-plugins"
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PluginRegistrySource {
    /// Human-readable label shown in the dashboard.
    pub name: String,
    /// GitHub `owner/repo` (e.g. `"librefang/librefang-registry"`).
    pub github_repo: String,
}

/// Default: official registry only.
fn default_plugin_registries() -> Vec<PluginRegistrySource> {
    vec![PluginRegistrySource {
        name: "Official".to_string(),
        github_repo: "librefang/librefang-registry".to_string(),
    }]
}

/// Script overrides for individual context engine lifecycle hooks.
///
/// Hook scripts speak a language-agnostic JSON-over-stdin/stdout protocol —
/// they read one JSON object from stdin and emit one JSON line on stdout.
/// The `runtime` field picks which interpreter / launcher to use; it defaults
/// to `"python"` so existing Python plugins keep working without edits.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ContextEngineHooks {
    /// Script for the `ingest` hook (called on new user message).
    /// Receives: `{"type": "ingest", "agent_id": "...", "message": "..."}`
    /// Returns: `{"type": "ingest_result", "memories": [{"content": "..."}]}`
    pub ingest: Option<String>,
    /// Script for the `after_turn` hook (called after each turn).
    /// Receives: `{"type": "after_turn", "agent_id": "...", "messages": [...]}`
    /// Returns: `{"type": "ok"}` (acknowledgement)
    pub after_turn: Option<String>,
    /// Script for the `bootstrap` hook (called once on engine init).
    /// Receives: `{"type": "bootstrap", "context_window_tokens": N, "stable_prefix_mode": bool, "max_recall_results": N}`
    /// Returns: `{"type": "ok"}`
    pub bootstrap: Option<String>,
    /// Script for the `assemble` hook (called before each LLM call).
    /// Receives: `{"type": "assemble", "agent_id": "...", "messages": [...], "system_prompt": "...", "context_window_tokens": N}`
    /// Returns: `{"type": "assemble_result", "messages": [...]}` — script controls what the model sees.
    /// Falls back to default engine if script fails or returns no messages.
    pub assemble: Option<String>,
    /// Script for the `compact` hook (called under context pressure).
    /// Receives: `{"type": "compact", "agent_id": "...", "messages": [...], "model": "...", "context_window_tokens": N}`
    /// Returns: `{"type": "compact_result", "messages": [...]}` — compacted message list.
    /// Falls back to default LLM-based compaction if script fails.
    pub compact: Option<String>,
    /// Script for rewriting a tool result before it is written into session history.
    /// Receives: `{"type": "transform_tool_result", "agent_id": "...", "tool_name": "...", "tool_use_id": "...", "input": {...}, "content": "...", "is_error": bool, "status": "..."}`
    /// Returns: `{"content": "rewritten tool output"}` to replace only the
    /// model-visible content. Missing `content` leaves the original result unchanged.
    pub transform_tool_result: Option<String>,
    /// Script for the `prepare_subagent` hook (called before sub-agent spawn).
    /// Receives: `{"type": "prepare_subagent", "parent_id": "...", "child_id": "..."}`
    /// Returns: `{"type": "ok"}`
    pub prepare_subagent: Option<String>,
    /// Script for the `merge_subagent` hook (called after sub-agent completes).
    /// Receives: `{"type": "merge_subagent", "parent_id": "...", "child_id": "..."}`
    /// Returns: `{"type": "ok"}`
    pub merge_subagent: Option<String>,
    /// Which runtime launches the hook scripts.
    ///
    /// Supported: `"python"` (default, runs `.py` via `python3`), `"native"`
    /// (exec a pre-compiled binary directly), `"v"` (`v run *.v`), `"node"`,
    /// `"deno"`, `"go"` (`go run *.go`). Unknown values fall back to
    /// `"python"` with a warning.
    pub runtime: Option<String>,
    /// Per-invocation timeout for hook scripts, in seconds.
    ///
    /// Defaults to `30`. The `bootstrap` hook gets **double** this value because
    /// it runs only once and may need time to connect to external services (e.g.
    /// a vector database). Set higher if your hooks do heavy I/O at startup.
    #[serde(default)]
    pub hook_timeout_secs: Option<u64>,
    /// What to do when a hook script fails (crash, timeout, bad JSON).
    ///
    /// - `"warn"` (default) — log a warning, continue with fallback behaviour.
    /// - `"abort"` — propagate the error to the caller; the agent turn fails.
    /// - `"skip"` — silently ignore the failure, no log, use fallback.
    #[serde(default)]
    pub on_hook_failure: HookFailurePolicy,
    /// How many times to retry a failing hook before applying `on_hook_failure`.
    ///
    /// Defaults to `0` (no retries). Each retry respects the same timeout.
    /// Useful for hooks that call flaky external services.
    #[serde(default)]
    pub max_retries: u32,
    /// Milliseconds to wait between hook retries.
    ///
    /// Defaults to `500`. Ignored when `max_retries = 0`.
    #[serde(default = "default_hook_retry_delay_ms")]
    pub retry_delay_ms: u64,
    /// Optional substring filter for the `ingest` hook.
    ///
    /// When set, the ingest hook is only invoked if the incoming user message
    /// contains this string (case-sensitive). If the message does not match,
    /// the default recall path runs without starting a subprocess.
    ///
    /// Example: `ingest_filter = "remember"` — only index messages that
    /// explicitly ask the agent to remember something.
    #[serde(default)]
    pub ingest_filter: Option<String>,
    /// Hook protocol version this plugin was written for.
    ///
    /// LibreFang's current hook protocol is version **1**. If a plugin declares
    /// a higher version the runtime logs a compatibility warning and may refuse
    /// to load. Omit or set to `1` for full compatibility.
    #[serde(default)]
    pub hook_protocol_version: Option<u32>,
    /// Memory limit (MiB) for each hook subprocess.
    ///
    /// Enforced via `RLIMIT_AS` on Linux. On other platforms a warning is
    /// logged and the limit is not applied. Omit to use the OS default.
    #[serde(default)]
    pub max_memory_mb: Option<u64>,
    /// Whether hook subprocesses are allowed to make network connections.
    ///
    /// When `false` the runtime attempts soft network isolation: on Linux it
    /// wraps the hook with `unshare --net` (if available); on other platforms
    /// it injects `no_proxy=*` / `NO_PROXY=*` into the subprocess environment.
    /// Defaults to `false` (secure-by-default — a plugin that needs outbound
    /// network must declare `allow_network = true` in its `plugin.toml`).
    #[serde(default)]
    pub allow_network: bool,
    /// Restrict the `ingest`/`after_turn`/`assemble` hooks to specific agent IDs.
    ///
    /// Each entry is matched as a substring of the agent's UUID string. Leave
    /// empty (default) to run hooks for every agent.
    ///
    /// ```toml
    /// only_for_agent_ids = ["3f2a", "9c01"]  # prefix match is fine
    /// ```
    #[serde(default)]
    pub only_for_agent_ids: Vec<String>,
    /// Per-hook JSON Schema definitions for input/output validation.
    ///
    /// Map keys are hook names (`"ingest"`, `"assemble"`, …). Each value is
    /// an object with optional `"input"` and `"output"` JSON Schema objects.
    /// When declared, the runtime validates hook payloads and responses against
    /// the schema and logs a warning on mismatch (never blocks execution).
    ///
    /// ```toml
    /// [hooks.hook_schemas.ingest.output]
    /// type = "object"
    /// required = ["memories"]
    /// ```
    #[serde(default)]
    pub hook_schemas: std::collections::HashMap<String, HookSchema>,
    /// Optional TTL (seconds) for caching `ingest` hook results.
    ///
    /// When set, the runtime caches the hook output keyed on the exact input
    /// JSON. Subsequent calls with identical input within the TTL window skip
    /// the subprocess entirely and return the cached result. Useful for
    /// embedding-based recall hooks that are deterministic and expensive.
    ///
    /// Set to `0` or omit to disable caching (default).
    ///
    /// ```toml
    /// hook_cache_ttl_secs = 60   # cache ingest results for 1 minute
    /// ```
    #[serde(default)]
    pub hook_cache_ttl_secs: Option<u64>,
    /// Keep hook subprocesses alive between calls (persistent process pool).
    ///
    /// When `true`, the runtime keeps one subprocess per hook script alive
    /// between invocations, communicating via JSON-lines on stdin/stdout.
    /// Eliminates interpreter startup overhead (significant for Python/Node).
    /// Defaults to `false`.
    ///
    /// ```toml
    /// persistent_subprocess = true
    /// ```
    #[serde(default)]
    pub persistent_subprocess: bool,
    /// Cache TTL (seconds) for `assemble` hook results.
    ///
    /// When set, identical assemble inputs (same messages + system_prompt) return
    /// the cached output without invoking the subprocess. Useful for expensive
    /// context-shaping hooks that produce deterministic output.
    #[serde(default)]
    pub assemble_cache_ttl_secs: Option<u64>,
    /// Cache TTL (seconds) for `compact` hook results.
    #[serde(default)]
    pub compact_cache_ttl_secs: Option<u64>,
    /// Execution priority in a stacked engine (higher = runs first).
    ///
    /// Plugins with higher priority run first for `ingest` and `assemble`
    /// hooks. Plugins with equal priority keep declaration order.
    /// Defaults to `0`.
    ///
    /// ```toml
    /// priority = 10   # run before plugins with default priority 0
    /// ```
    #[serde(default)]
    pub priority: i32,
    /// Regex filter for the `ingest` hook (applied before `ingest_filter`).
    ///
    /// The hook is only invoked when the user message matches this regex.
    /// ```toml
    /// ingest_regex = "(?i)remember|note|save"
    /// ```
    #[serde(default)]
    pub ingest_regex: Option<String>,
    /// Declared environment variable schema for this plugin.
    ///
    /// Maps env var name → description. Keys prefixed with `!` are required;
    /// the runtime warns at load time if a required var is not set.
    ///
    /// ```toml
    /// [hooks.env_schema]
    /// "!QDRANT_URL" = "Required: Qdrant HTTP endpoint"
    /// "COLLECTION"  = "Optional: collection name (default: memories)"
    /// ```
    #[serde(default)]
    pub env_schema: std::collections::HashMap<String, String>,
    /// Enable shared state KV store for this plugin's hooks.
    ///
    /// When enabled, the runtime injects `LIBREFANG_STATE_FILE=/path/to/state.json`
    /// into every hook subprocess. Hooks can read/write this JSON file to persist
    /// state across calls. The file is scoped per-plugin.
    ///
    /// ```toml
    /// enable_shared_state = true
    /// ```
    #[serde(default)]
    pub enable_shared_state: bool,
    /// Circuit-breaker configuration for hook failures.
    ///
    /// After `max_failures` consecutive failures the hook is suspended for
    /// `reset_secs` seconds before being retried in half-open state.
    ///
    /// ```toml
    /// [hooks.circuit_breaker]
    /// max_failures = 5
    /// reset_secs   = 60
    /// ```
    #[serde(default)]
    pub circuit_breaker: Option<CircuitBreakerConfig>,
    /// Maximum concurrent `after_turn` background tasks (default 16).
    #[serde(default = "default_after_turn_queue_depth")]
    pub after_turn_queue_depth: u32,
    /// Pre-warm persistent subprocesses at engine init (requires `persistent_subprocess = true`).
    #[serde(default)]
    pub prewarm_subprocesses: bool,
    /// Restrict hook filesystem access: sets `HOME=/dev/null`, per-call `TMPDIR`,
    /// and `LIBREFANG_READONLY_FS=1`. Defaults to `false` (secure-by-default —
    /// a plugin that needs filesystem write access must declare
    /// `allow_filesystem = true` in its `plugin.toml`).
    #[serde(default)]
    pub allow_filesystem: bool,
    /// OTel OTLP gRPC endpoint for hook span export (overrides global setting).
    #[serde(default)]
    pub otel_endpoint: Option<String>,
    /// Script path for the `on_event` hook.
    /// Called when another plugin emits an event via the event bus.
    #[serde(default)]
    pub on_event: Option<String>,
    /// Vault secret names that this plugin's hooks are allowed to access.
    ///
    /// Each entry is a key name in the LibreFang credential vault. The runtime
    /// resolves the secret value at engine init time and injects it into every
    /// hook subprocess as `LIBREFANG_SECRET_<NAME>` (uppercased). If a named
    /// secret does not exist in the vault a warning is logged and the variable
    /// is not injected.
    ///
    /// ```toml
    /// [hooks]
    /// allowed_secrets = ["GITHUB_TOKEN", "OPENAI_KEY"]
    /// ```
    #[serde(default)]
    pub allowed_secrets: Vec<String>,
}

/// Circuit-breaker settings for a hook.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CircuitBreakerConfig {
    /// Consecutive failures before the circuit opens.
    #[serde(default = "default_cb_max_failures")]
    pub max_failures: u32,
    /// Cooldown in seconds before half-open retry.
    #[serde(default = "default_cb_reset_secs")]
    pub reset_secs: u64,
}

fn default_cb_max_failures() -> u32 {
    5
}
fn default_cb_reset_secs() -> u64 {
    60
}
fn default_after_turn_queue_depth() -> u32 {
    16
}

/// Per-hook input/output JSON Schema definition.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct HookSchema {
    /// JSON Schema for the value sent to the hook script on stdin.
    #[serde(default)]
    pub input: Option<serde_json::Value>,
    /// JSON Schema for the value the hook script must return on stdout.
    #[serde(default)]
    pub output: Option<serde_json::Value>,
}

fn default_hook_retry_delay_ms() -> u64 {
    500
}

/// What to do when a hook script invocation fails.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookFailurePolicy {
    /// Log a warning and continue with the engine's built-in fallback (default).
    #[default]
    Warn,
    /// Propagate the error to the caller — the current agent operation fails.
    Abort,
    /// Silently ignore the failure and proceed with fallback, no log emitted.
    Skip,
}

/// Plugin manifest — parsed from `~/.librefang/plugins/<name>/plugin.toml`.
///
/// Type of a plugin config field.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PluginConfigFieldType {
    #[default]
    String,
    Number,
    Boolean,
}

/// A single user-configurable field declared in `[config]` of plugin.toml.
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
pub struct PluginConfigField {
    /// Field value type.
    #[serde(rename = "type", default)]
    pub field_type: PluginConfigFieldType,
    /// Default value (always a JSON-compatible value).
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    /// Human-readable description of what this field controls.
    #[serde(default)]
    pub description: Option<String>,
}

/// # Example `plugin.toml`
///
/// ```toml
/// name = "qdrant-recall"
/// version = "0.1.0"
/// description = "Vector recall via Qdrant"
/// author = "librefang"
///
/// [hooks]
/// ingest = "hooks/ingest.py"      # relative to plugin dir
/// after_turn = "hooks/after_turn.py"
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PluginManifest {
    /// Plugin name (must match directory name).
    pub name: String,
    /// Semver version string.
    pub version: String,
    /// Human-readable description.
    #[serde(default)]
    pub description: Option<String>,
    /// Plugin author.
    #[serde(default)]
    pub author: Option<String>,
    /// Hook script paths, relative to the plugin directory.
    #[serde(default)]
    pub hooks: ContextEngineHooks,
    /// Dependencies file (relative to plugin dir). For Python: `requirements.txt`.
    /// Other runtimes ignore this field (use `go.mod`, `package.json`, etc. directly).
    #[serde(default)]
    pub requirements: Option<String>,
    /// Environment variables injected into every hook subprocess spawned by this plugin.
    ///
    /// Values starting with `${VAR_NAME}` are expanded from the daemon's own environment
    /// at invocation time. Unknown references expand to an empty string.
    ///
    /// ```toml
    /// [env]
    /// QDRANT_URL     = "http://localhost:6333"
    /// COLLECTION     = "agent-memories"
    /// QDRANT_API_KEY = "${QDRANT_API_KEY}"   # expanded from daemon env
    /// ```
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>,
    /// Minimum LibreFang version required by this plugin.
    ///
    /// The runtime refuses to load the plugin when the running daemon's version
    /// is lower than this string (compared lexicographically on the semver
    /// portion before any `-` pre-release suffix). Omit to allow all versions.
    ///
    /// ```toml
    /// librefang_min_version = "2026.4.0"
    /// ```
    #[serde(default)]
    pub librefang_min_version: Option<String>,
    /// SHA-256 integrity hashes for hook script files.
    ///
    /// Maps a file path (relative to the plugin directory) to its expected
    /// lowercase hex SHA-256 digest. Verified at load time; mismatches abort
    /// loading with an error so tampered scripts are never executed.
    ///
    /// Generate with: `sha256sum hooks/ingest.py`
    ///
    /// ```toml
    /// [integrity]
    /// "hooks/ingest.py"    = "e3b0c44298fc1c149afb..."
    /// "hooks/after_turn.py" = "a87ff679a2f3e71d9181..."
    /// ```
    #[serde(default)]
    pub integrity: std::collections::HashMap<String, String>,
    /// Other plugins this plugin depends on.
    ///
    /// Listed names must be installed (present in `~/.librefang/plugins/`)
    /// before this plugin is allowed to load. The runtime returns an error
    /// listing any missing dependencies.
    ///
    /// ```toml
    /// plugin_depends = ["base-recall", "embedding-indexer"]
    /// ```
    #[serde(default)]
    pub plugin_depends: Vec<String>,
    /// User-configurable plugin settings declared in `[config]`.
    ///
    /// ```toml
    /// [config]
    /// model = { type = "string", default = "small", description = "Whisper model size" }
    /// max_file_size_mb = { type = "number", default = 10 }
    /// ```
    ///
    /// The resolved config (defaults merged with user overrides) is written as JSON to
    /// the path in `LIBREFANG_PLUGIN_CONFIG` before each hook subprocess runs.
    #[serde(default)]
    pub config: std::collections::HashMap<String, PluginConfigField>,
    /// System binaries required by this plugin.
    ///
    /// The runtime checks each binary against `PATH` at install and lint time
    /// and warns when one is missing. Hooks still execute — this is advisory only.
    ///
    /// ```toml
    /// [[requires]]
    /// binary = "ffmpeg"
    /// install_hint = "brew install ffmpeg"
    /// ```
    #[serde(default)]
    pub requires: Vec<PluginSystemRequirement>,
    /// Per-language translation overrides for `name` and `description`.
    ///
    /// Keyed by BCP-47 language tag (`zh`, `zh-TW`, `ja`, `ko`, `de`, `es`,
    /// `fr`, …). API routes resolve `Accept-Language` against this table and
    /// fall back to the top-level English fields when no entry matches.
    ///
    /// ```toml
    /// [i18n.zh]
    /// name = "自动摘要"
    /// description = "持续维护会话摘要，帮助 Agent 在长对话中不丢失上下文。"
    /// ```
    #[serde(default)]
    pub i18n: std::collections::HashMap<String, PluginI18n>,
}

/// A per-language override for a plugin's user-facing strings.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PluginI18n {
    /// Localized plugin name. Falls back to the top-level `name`.
    #[serde(default)]
    pub name: Option<String>,
    /// Localized description. Falls back to the top-level `description`.
    #[serde(default)]
    pub description: Option<String>,
}

/// A single system-binary requirement declared in `plugin.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
pub struct PluginSystemRequirement {
    /// Name of the binary that must exist on `PATH`.
    pub binary: String,
    /// Human-readable install hint shown when the binary is missing.
    #[serde(default)]
    pub install_hint: Option<String>,
}

/// client_secret_env = "GITHUB_OAUTH_CLIENT_SECRET"
/// scopes = ["read:user", "user:email"]
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ExternalAuthConfig {
    /// Whether external auth is enabled.
    pub enabled: bool,
    /// OIDC issuer URL (e.g., `https://accounts.google.com`).
    /// Used to discover the OIDC configuration at `{issuer_url}/.well-known/openid-configuration`.
    pub issuer_url: String,
    /// OAuth2 client ID registered with the identity provider.
    pub client_id: String,
    /// Environment variable holding the OAuth2 client secret.
    /// The secret itself is never stored in config.
    #[serde(default = "default_oauth_client_secret_env")]
    pub client_secret_env: String,
    /// Redirect URL for the OAuth2 authorization code flow callback.
    /// Defaults to `http://127.0.0.1:4545/api/auth/callback`.
    #[serde(default = "default_redirect_url")]
    pub redirect_url: String,
    /// OAuth2 scopes to request.
    #[serde(default = "default_oauth_scopes")]
    pub scopes: Vec<String>,
    /// Allowed email domains for authorization (empty = allow all).
    /// e.g., `["example.com", "corp.example.com"]`
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    /// JWT audience claim to validate (defaults to `client_id` if empty).
    #[serde(default)]
    pub audience: String,
    /// Session token lifetime in seconds. Default: 86400 (24 hours).
    #[serde(default = "default_session_ttl")]
    pub session_ttl_secs: u64,
    /// Multiple OIDC/OAuth2 providers.
    /// When configured, these take precedence over the top-level single-provider fields.
    #[serde(default)]
    pub providers: Vec<OidcProvider>,
    /// Require `email_verified = true` in the OIDC ID token before allowing login.
    /// Defaults to `true`. Set to `false` only if your identity provider does not
    /// set this claim. When `true`, logins where the claim is absent or false are
    /// rejected — prevents `allowed_domains` impersonation via unverified addresses (#3703).
    #[serde(default = "default_true")]
    pub require_email_verified: bool,
    /// IdP role/group claim value → LibreFang role string (`owner` / `admin` / `user` / `viewer` / `guest`).
    ///
    /// Empty by default, and an empty map means an OIDC bearer authorizes nothing — exactly the behaviour before #7744, where the validated `roles` claim was injected into request extensions and never read.
    /// Declaring an entry is what turns a signed ID token into an API credential, so the grant is always something the operator wrote down rather than something the identity provider decided unilaterally.
    ///
    /// A caller holding several mapped roles gets the **highest-privilege** match, mirroring `[channel_role_mapping.discord] role_map` — claim ordering is the IdP's business, and letting it pick the effective LibreFang role would put privilege outside operator control.
    /// A claim value that is absent from this map, or present but mapped to an unrecognised LibreFang role string, grants nothing: the caller falls through to the same 401 they get today rather than being demoted to `User`.
    ///
    /// ```toml
    /// [external_auth.role_map]
    /// "librefang-owners" = "owner"
    /// "librefang-operators" = "admin"
    /// "engineering" = "user"
    /// ```
    ///
    /// `BTreeMap` rather than `HashMap` so `GET /api/config` renders the entries in a stable order and a diff of two config snapshots reflects real edits.
    ///
    /// The claim values matched against this map are the ones [`ExternalAuthConfig::claim_paths`] resolves, which is `roles` and `groups` by default rather than `roles` alone.
    /// The key's documented meaning has always been "role/group claim value"; before #7746 only the `roles` array was actually read, so an operator who wrote a group name here got silence.
    #[serde(default)]
    pub role_map: BTreeMap<String, String>,

    /// IdP group (or role, or scope) claim value → the name of a `[[groups]]` entry the caller is treated as a member of for the lifetime of the request (#7746).
    ///
    /// # Why a map and not "the claim value *is* the group name"
    ///
    /// Matching by name would let the identity provider mint a LibreFang grant by inventing a claim value.
    /// Anyone who can create a group in the IdP — in most tenants a far larger set of people than "LibreFang operators", and in a self-service Entra or Google Workspace tenant frequently *every employee* — could create one named `oncall` and acquire whatever `oncall` owns and confers here.
    /// The same argument [`ExternalAuthConfig::role_map`] makes for roles applies unchanged to groups, and for the same reason the answer is the same: a grant is something an operator wrote down in `config.toml`, and the IdP only gets to say which of the operator's written-down grants a given caller matches.
    ///
    /// The map is also what makes the two namespaces independent.
    /// An IdP group is named for the organisation (`platform-oncall-emea`, or a bare GUID in Entra's case, where the `groups` claim carries object ids rather than display names); a LibreFang group is named for what it owns. A GUID cannot be a name-match against anything.
    ///
    /// # An unmapped claim value grants nothing
    ///
    /// Not "grants a lower group", not "grants viewer" — nothing.
    /// A claim value absent from this map, or present but naming a `[[groups]]` entry that does not exist, contributes no membership, no group-conferred role string and no [`crate::principal::Principal`], and the caller falls through to exactly the outcome they would have had with no claim at all.
    /// A typo'd target is skipped rather than creating a phantom group, mirroring how a typo'd target in `role_map` is skipped rather than resolving to `User`: an unrecognised value must never be an escalation, and a group that exists only in this map would be a principal that owns things and that no operator can see in `[[groups]]`.
    ///
    /// # Membership is ephemeral
    ///
    /// A match here does **not** write the caller's name into `[[groups]] members`.
    /// The membership is recomputed from the presented token on every request and discarded with the request.
    /// Persisting it would turn operator-owned `config.toml` into an unmanaged cache of IdP state with no invalidation path — the entry is written when someone logs in, and the one event that should remove it (their removal from the group in the IdP) is precisely the event after which they never log in again, so a revoked membership would persist forever in the file that is supposed to be the operator's own record. It would also make every login a config write, with the reload, the backup rotation and the `git diff` churn that implies.
    /// Recomputing per request is strictly stronger than what #7746 asked for ("re-evaluate on every login"): a revocation in the IdP takes effect here when the caller's token expires, with no local action at all.
    ///
    /// # Precedence against a declared `[[groups]]` member
    ///
    /// The two are **unioned**, and no arbitration is needed because there is nothing to arbitrate: group membership is a set, not a ladder, so "both say yes" and "one says yes" have the same answer.
    /// This is deliberately unlike `role_map`, which picks the highest-privilege match — an ordinal ladder has a defined `max`, a set does not.
    /// The consequence worth stating: removing someone from the IdP group does not remove them from a `[[groups]] members` list that names them explicitly.
    /// That is correct rather than a leak. A name in `members` is an independent grant an operator typed, and letting an IdP retract it would make the IdP authoritative over config the operator owns — the mirror image of the drift this feature exists to fix.
    ///
    /// # Relationship to `role_map`
    ///
    /// The two maps compose over the same claim-value vocabulary and confer different things, so one claim can feed both and neither implies the other.
    /// `role_map` confers RBAC privilege (`viewer < user < admin < owner`) and decides *what the caller may do*; `group_map` confers membership and decides *which teams the caller is on*, which is what group-conferred role strings ([`KernelConfig::effective_roles_for`]) and group-shaped ownership ([`crate::principal::Principal::group_named`]) key off.
    /// A group is still not a route of privilege escalation: membership confers no `UserRole` whatsoever, so an operator who wants an IdP group to also carry admin privilege writes that claim value into *both* maps, and writes it deliberately.
    ///
    /// ```toml
    /// [external_auth.group_map]
    /// "platform-oncall" = "oncall"
    /// "3f2a9c81-0e4d-4c9a-9a2e-77e2a1b4c5d6" = "compliance"
    /// ```
    ///
    /// `BTreeMap` for the same `GET /api/config` stability reason as `role_map` (#3298).
    #[serde(default)]
    pub group_map: BTreeMap<String, String>,

    /// Where in the token to look for the identity attributes [`ExternalAuthConfig::role_map`] and [`ExternalAuthConfig::group_map`] are matched against (#7746).
    ///
    /// Every entry is a **dotted path** into the validated ID token (or the userinfo document, when the provider issued no ID token).
    /// Keycloak — named as a conformance target on #7746 and the common self-hosted case — puts realm roles at `realm_access.roles` and per-client roles at `resource_access.<client>.roles`, neither of which a flat claim *name* can address, so the path form is the minimum that reaches the deployment this feature is for.
    /// The literal token `<client>` is substituted with the provider's configured `client_id`, so one entry works across providers without restating the id.
    ///
    /// Resolution is permissive about shape and strict about nothing else: a path resolving to an array of strings contributes each element, and a path resolving to a single string contributes its whitespace-separated words.
    /// The second rule is what makes `scope` work — RFC 6749 defines it as a space-delimited list in one string — and it also handles a provider that emits a single-valued `role` claim.
    /// Its cost is that a claim value containing a space is split; that is documented rather than solved, because the IdPs this targets do not produce them (Entra sends GUIDs, Keycloak forbids spaces in role names) and a quoting convention would be a worse trade than the limitation.
    /// A path that resolves to nothing, or to a value of any other shape, contributes nothing and is not an error — providers differ in which claims they emit, and a missing claim is the normal case rather than a misconfiguration.
    ///
    /// # Why `scope` is not in the default
    ///
    /// The default is `["roles", "groups"]`. `scope` is deliberately absent, and adding it is a one-line opt-in.
    ///
    /// `roles` and `groups` are assertions the identity provider makes *about the user*. `scope` is an assertion about *what a client application asked for and was granted*, which is a different trust question with a different attacker: a token minted for some other OAuth client in the same tenant carries that client's scopes, and the only thing standing between such a token and this daemon is audience binding.
    /// Audience binding is enforced — a provider with neither `audience` nor `client_id` set grants nothing at all — so opting in is safe where an operator has bound the audience, and defaulting it off means nobody inherits the weaker assertion by accident.
    ///
    /// ```toml
    /// [external_auth]
    /// claim_paths = ["realm_access.roles", "resource_access.<client>.roles", "groups"]
    /// ```
    #[serde(default = "default_idp_claim_paths")]
    pub claim_paths: Vec<String>,
}

/// Default identity-attribute claim paths: the two standard-shaped claims, and
/// not `scope`. See [`ExternalAuthConfig::claim_paths`] for why `scope` is an
/// explicit opt-in.
fn default_idp_claim_paths() -> Vec<String> {
    vec!["roles".to_string(), "groups".to_string()]
}

/// Configuration for a single OIDC/OAuth2 provider.
///
/// Supports standard OIDC providers (Google, Azure AD, Keycloak) that use
/// `.well-known/openid-configuration` discovery, as well as non-OIDC OAuth2
/// providers (GitHub) where explicit `auth_url`, `token_url`, and `userinfo_url`
/// are specified.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct OidcProvider {
    /// Unique identifier for this provider (e.g., "google", "github", "keycloak").
    pub id: String,
    /// Human-readable display name (e.g., "Google", "GitHub", "Corporate SSO").
    #[serde(default)]
    pub display_name: String,
    /// OIDC issuer URL for discovery. Leave empty for non-OIDC providers (e.g., GitHub).
    #[serde(default)]
    pub issuer_url: String,
    /// Explicit authorization endpoint (overrides OIDC discovery).
    #[serde(default)]
    pub auth_url: String,
    /// Explicit token endpoint (overrides OIDC discovery).
    #[serde(default)]
    pub token_url: String,
    /// Explicit userinfo endpoint (overrides OIDC discovery).
    #[serde(default)]
    pub userinfo_url: String,
    /// Explicit JWKS URI (overrides OIDC discovery).
    #[serde(default)]
    pub jwks_uri: String,
    /// OAuth2 client ID.
    pub client_id: String,
    /// Environment variable name holding the client secret.
    #[serde(default = "default_oauth_client_secret_env")]
    pub client_secret_env: String,
    /// OAuth2 redirect URI. Defaults to `http://127.0.0.1:4545/api/auth/callback`.
    #[serde(default = "default_redirect_url")]
    pub redirect_url: String,
    /// OAuth2 scopes to request.
    #[serde(default = "default_oauth_scopes")]
    pub scopes: Vec<String>,
    /// Allowed email domains (empty = allow all).
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    /// JWT audience claim to validate.
    #[serde(default)]
    pub audience: String,
    /// Override the global `require_email_verified` setting for this provider.
    /// `None` means inherit from `ExternalAuthConfig::require_email_verified`.
    /// Set to `false` only if this specific provider does not issue `email_verified`
    /// claims (e.g. GitHub's user API does not include the field for OAuth2 flows).
    #[serde(default)]
    pub require_email_verified: Option<bool>,
}

fn default_oauth_client_secret_env() -> String {
    "LIBREFANG_OAUTH_CLIENT_SECRET".to_string()
}

fn default_redirect_url() -> String {
    "http://127.0.0.1:4545/api/auth/callback".to_string()
}

fn default_oauth_scopes() -> Vec<String> {
    vec![
        "openid".to_string(),
        "profile".to_string(),
        "email".to_string(),
    ]
}

fn default_session_ttl() -> u64 {
    86400
}

impl Default for ExternalAuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            issuer_url: String::new(),
            client_id: String::new(),
            client_secret_env: default_oauth_client_secret_env(),
            redirect_url: default_redirect_url(),
            scopes: default_oauth_scopes(),
            allowed_domains: Vec::new(),
            audience: String::new(),
            session_ttl_secs: default_session_ttl(),
            providers: Vec::new(),
            require_email_verified: true,
            role_map: BTreeMap::new(),
            group_map: BTreeMap::new(),
            claim_paths: default_idp_claim_paths(),
        }
    }
}

/// OAuth client ID overrides for PKCE flows.
///
/// Configure in config.toml:
/// ```toml
/// [oauth]
/// google_client_id = "your-google-client-id"
/// github_client_id = "your-github-client-id"
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct OAuthConfig {
    /// Google OAuth2 client ID for PKCE flow.
    pub google_client_id: Option<String>,
    /// GitHub OAuth client ID for PKCE flow.
    pub github_client_id: Option<String>,
    /// Microsoft (Entra ID) OAuth client ID.
    pub microsoft_client_id: Option<String>,
    /// Slack OAuth client ID.
    pub slack_client_id: Option<String>,
}

/// Per-provider spending limits.
///
/// Lets you cap spend on paid providers (e.g. Moonshot, OpenAI) without
/// throttling free local providers (e.g. litellm, ollama). All limits
/// default to 0 which means "unlimited" — only non-zero limits are enforced.
/// Keyed by the provider id in `BudgetConfig.providers`, which must match
/// the `model.provider` field of the agent's `ModelConfig`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
#[serde(default)]
pub struct ProviderBudget {
    /// Maximum cost in USD per hour for this provider (0.0 = unlimited).
    pub max_cost_per_hour_usd: f64,
    /// Maximum cost in USD per day for this provider (0.0 = unlimited).
    pub max_cost_per_day_usd: f64,
    /// Maximum cost in USD per month for this provider (0.0 = unlimited).
    pub max_cost_per_month_usd: f64,
    /// Maximum total tokens per hour for this provider (0 = unlimited).
    pub max_tokens_per_hour: u64,
}

/// Global spending budget configuration.
///
/// Set limits to 0.0 for unlimited. All limits apply across all agents.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct BudgetConfig {
    /// Maximum total cost in USD per hour (0.0 = unlimited).
    pub max_hourly_usd: f64,
    /// Maximum total cost in USD per day (0.0 = unlimited).
    pub max_daily_usd: f64,
    /// Maximum total cost in USD per month (0.0 = unlimited).
    pub max_monthly_usd: f64,
    /// Alert threshold as a fraction (0.0 - 1.0). Trigger warnings at this % of any limit.
    pub alert_threshold: f64,
    /// Default per-agent hourly token limit override. When set (> 0), all agents
    /// will be overridden to this value. Set to 0 to keep each agent's own limit.
    /// Use this to globally raise or lower the token budget for all agents.
    pub default_max_llm_tokens_per_hour: u64,
    /// Per-provider spending caps, keyed by provider id (e.g. `"moonshot"`,
    /// `"openai"`, `"litellm"`). Missing providers are unlimited.
    ///
    /// `BTreeMap` so the serialised form is deterministic — `[budget].providers`
    /// round-trips byte-identically across reloads, so `field_changed` in
    /// `config_reload::build_reload_plan` (which compares JSON forms) does not
    /// emit a spurious `HotAction::UpdateBudget` from HashMap iteration-order
    /// drift when the operator hasn't actually touched the caps.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub providers: std::collections::BTreeMap<String, ProviderBudget>,
    /// Global default burst ratio for all agents (`0.0` = unset, use
    /// compiled default `0.2`). Overridden per-agent via
    /// `ResourceQuota.burst_ratio`.
    ///
    /// Validated at parse time: NaN, infinity, and values outside
    /// `[0.0, 1.0]` are rejected with a serde error rather than
    /// silently sanitised at the rate-limiter use site. The
    /// compiled-default fallback for an out-of-range agent override
    /// still lives in `ResourceQuota::effective_burst_ratio` (defence
    /// in depth), but operator-provided config that's nonsensical
    /// should fail loud at boot, not paper over a typo.
    #[serde(default, deserialize_with = "deserialize_default_burst_ratio")]
    pub default_burst_ratio: f32,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            max_hourly_usd: 0.0,
            max_daily_usd: 0.0,
            max_monthly_usd: 0.0,
            alert_threshold: 0.8,
            default_max_llm_tokens_per_hour: 0,
            providers: std::collections::BTreeMap::new(),
            default_burst_ratio: 0.0,
        }
    }
}

fn default_max_cron_jobs() -> usize {
    500
}

/// Validate `BudgetConfig::default_burst_ratio` at parse time.
///
/// Rejects NaN, ±infinity, and values outside `[0.0, 1.0]`. `0.0` is
/// the explicit "unset, use compiled default" sentinel and is allowed.
fn deserialize_default_burst_ratio<'de, D>(deserializer: D) -> Result<f32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    let v = f32::deserialize(deserializer)?;
    if !v.is_finite() {
        return Err(D::Error::custom(format!(
            "default_burst_ratio must be finite (got {v}); use 0.0 to leave unset"
        )));
    }
    if !(0.0..=1.0).contains(&v) {
        return Err(D::Error::custom(format!(
            "default_burst_ratio must be in [0.0, 1.0] (got {v}); 0.0 = unset, 1.0 = full hourly budget per minute"
        )));
    }
    Ok(v)
}

/// Compaction strategy for Persistent cron sessions (#3693).
///
/// Controls what happens when the session exceeds `cron_session_max_tokens`
/// or `cron_session_max_messages` before a cron fire.
///
/// Configure in config.toml:
/// ```toml
/// cron_session_compaction_mode = "summarize_trim"
/// cron_session_compaction_keep_recent = 8
/// ```
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CronCompactionMode {
    /// Drop oldest messages from the front of the session until the budget is
    /// satisfied. Fast and deterministic, but lossy — dropped context is gone.
    /// This is the historical behaviour and remains the default.
    #[default]
    Prune,
    /// Summarize messages that would be dropped using an LLM call, then keep
    /// the summary as a synthetic assistant message followed by the most recent
    /// `cron_session_compaction_keep_recent` messages. Preserves semantic
    /// continuity at the cost of a lightweight LLM round-trip per fire when the
    /// session exceeds the budget. Falls back to `Prune` on LLM failure with a
    /// `tracing::warn!`.
    SummarizeTrim,
}

/// Default number of recent messages kept verbatim when
/// `cron_session_compaction_mode = "summarize_trim"` runs (#3693).
fn default_cron_session_compaction_keep_recent() -> usize {
    8
}

/// Default warn fraction for cron session size (#3693): 80% of the
/// effective token budget.
fn default_cron_session_warn_fraction() -> Option<f64> {
    Some(0.8)
}

/// Default fallback ceiling for cron session warn (#3693): 200k tokens
/// — matches typical long-context provider windows so operators get a
/// signal even without an explicit `cron_session_max_tokens` cap.
fn default_cron_session_warn_total_tokens() -> Option<u64> {
    Some(200_000)
}

/// Default stale workflow run timeout in minutes (60 minutes = 1 hour).
fn default_workflow_stale_timeout_minutes() -> u64 {
    60
}

/// Default tool execution timeout in seconds (120s).
fn default_tool_timeout_secs() -> u64 {
    120
}

/// Default maximum upload size in bytes (10 MB).
fn default_max_upload_size_bytes() -> usize {
    10 * 1024 * 1024
}

/// Default maximum number of concurrent in-flight uploads (8).
fn default_max_concurrent_uploads() -> usize {
    8
}

/// Default maximum concurrent background LLM calls.
fn default_max_concurrent_bg_llm() -> usize {
    5
}

/// Default maximum inter-agent call depth.
fn default_max_agent_call_depth() -> u32 {
    5
}

/// Default maximum request body size in bytes (8 MiB).
///
/// Raised from 1 MiB so that dashboard uploads of ~1 MiB files (which incur
/// multipart-form overhead) no longer get rejected with 413. Per-route caps
/// (A2A 1 MiB, webhook 1 MiB) still bound external attack surface (#3493).
fn default_max_request_body_bytes() -> usize {
    8 * 1_024 * 1_024
}

/// Audit log configuration.
///
/// Configure in config.toml:
/// ```toml
/// [audit]
/// retention_days = 90
/// # Optional override for the external tip-anchor path. Relative
/// # paths resolve against `data_dir`. Leave unset for the default
/// # `data_dir/audit.anchor`.
/// anchor_path = "/var/log/librefang/audit.anchor"
///
/// [audit.retention]
/// trim_interval_secs = 3600
/// max_in_memory_entries = 50000
///
/// [audit.retention.retention_days_by_action]
/// ToolInvoke = 14
/// LlmCompletion = 14
/// RoleChange = 365
/// PermissionDenied = 365
/// BudgetExceeded = 365
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct AuditConfig {
    /// How many days to retain audit log entries. Default: 90. Set to 0 for unlimited.
    ///
    /// **Coarse global retention.** This drives the legacy day-based prune
    /// over the SQLite table. For per-category in-memory retention with
    /// chain-anchor-preserving trim, see `retention` below.
    pub retention_days: u32,
    /// Optional override for the external Merkle-tip anchor file that
    /// `AuditLog::with_db_anchored` uses to detect full rewrites of
    /// `audit_entries`. When unset the daemon writes to
    /// `data_dir/audit.anchor`, which catches most casual tampering but
    /// sits in the same filesystem namespace as the SQLite file it is
    /// meant to verify. Operators who want a stronger boundary can
    /// point this at a path the daemon can write to but unprivileged
    /// code cannot — a chmod-0400 file owned by a dedicated user, a
    /// `systemd ReadOnlyPaths=` mount, an NFS share, or a pipe to
    /// `logger`. Relative paths are resolved against `data_dir`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_path: Option<PathBuf>,
    /// Per-`AuditAction` retention policy used by the periodic trim job
    /// over the in-memory audit window. Defaults preserve every entry.
    #[serde(default)]
    pub retention: AuditRetentionConfig,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            retention_days: 90,
            anchor_path: None,
            retention: AuditRetentionConfig::default(),
        }
    }
}

/// Per-`AuditAction` retention policy for the in-memory audit window.
///
/// The audit log is a Merkle-style hash chain — every entry's hash mixes
/// the previous entry's hash. Naively dropping a prefix would break
/// chain verification of the surviving entries because their `prev_hash`
/// would point at a hash no longer present. The trim implementation
/// solves this by remembering the last-dropped entry's hash as a
/// **chain anchor** so verification of the surviving prefix can validate
/// continuity against the anchor instead of a missing row.
///
/// Critical actions (`RoleChange`, `PermissionDenied`, `BudgetExceeded`)
/// should keep long retention windows; noisy actions (`ToolInvoke`) can
/// be pruned far more aggressively. Actions absent from the map are
/// kept forever so operators that don't opt in never silently lose
/// audit history.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct AuditRetentionConfig {
    /// How often the trim job runs. `None` (or 0) disables periodic trimming.
    /// Reasonable default for production: 3600 (one hour).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_interval_secs: Option<u64>,
    /// Per-`AuditAction` retention windows in days. Key is the
    /// `AuditAction` `Display` string (e.g. `"ToolInvoke"`). Missing
    /// entries mean "keep forever".
    #[serde(default)]
    pub retention_days_by_action: HashMap<String, u32>,
    /// Hard cap on the in-memory audit window — protects against runaway
    /// growth even when no per-action policy is configured. `None` or 0
    /// means unlimited. When the cap is exceeded the trim job drops the
    /// oldest entries down to the cap regardless of their action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_in_memory_entries: Option<usize>,
}

/// PII privacy mode for LLM context filtering.
///
/// Controls how personally identifiable information is handled before
/// messages are sent to LLM providers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyMode {
    /// No PII filtering — messages are sent as-is.
    #[default]
    Off,
    /// Replace detected PII with `[REDACTED]`.
    Redact,
    /// Replace detected PII with stable pseudonyms (User-A, User-B, etc.).
    /// Pseudonym mappings are stable within a session.
    Pseudonymize,
}

/// PII privacy controls for LLM context.
///
/// When enabled, the runtime filters personally identifiable information
/// (emails, phone numbers, credit card numbers, SSNs) from user messages
/// and sender context before they are sent to LLM providers.
///
/// Configure in config.toml:
/// ```toml
/// [privacy]
/// mode = "pseudonymize"  # off | redact | pseudonymize
/// redact_patterns = ["\\b(CUSTOM_ID_\\d+)\\b"]
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct PrivacyConfig {
    /// Privacy mode: off, redact, or pseudonymize.
    #[serde(default)]
    pub mode: PrivacyMode,
    /// Additional regex patterns to match and redact/pseudonymize.
    /// These are applied in addition to the built-in PII patterns.
    #[serde(default)]
    pub redact_patterns: Vec<String>,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self {
            mode: PrivacyMode::Off,
            redact_patterns: Vec::new(),
        }
    }
}

/// Health check configuration.
///
/// Configure in config.toml:
/// ```toml
/// [health_check]
/// health_check_interval_secs = 60
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct HealthCheckConfig {
    /// Interval in seconds between periodic health checks of LLM providers. Default: 60.
    pub health_check_interval_secs: u64,
}

impl Default for HealthCheckConfig {
    fn default() -> Self {
        Self {
            health_check_interval_secs: 60,
        }
    }
}

/// Heartbeat monitor configuration (global defaults).
///
/// Configure in config.toml:
/// ```toml
/// [heartbeat]
/// check_interval_secs = 30
/// default_timeout_secs = 60
/// keep_recent = 10
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct HeartbeatTomlConfig {
    /// How often to run the heartbeat check (seconds). Default: 30.
    pub check_interval_secs: u64,
    /// Default threshold for unresponsiveness (seconds). Default: 60.
    pub default_timeout_secs: u64,
    /// How many recent heartbeat turns to keep when pruning session context. Default: 10.
    pub keep_recent: usize,
}

impl Default for HeartbeatTomlConfig {
    fn default() -> Self {
        Self {
            check_interval_secs: 30,
            default_timeout_secs: 60,
            keep_recent: 10,
        }
    }
}

/// Auto-dream (background memory consolidation) configuration.
///
/// Global toggle and scheduling knobs for the per-agent auto-dream system.
/// Individual agents still opt in via `auto_dream_enabled = true` on their
/// manifest — this config only governs *when* the scheduler looks and what
/// thresholds apply. A dream fires for an agent when all of these hold:
///
///   * `[auto_dream] enabled = true` (this struct)
///   * agent manifest has `auto_dream_enabled = true`
///   * at least `min_hours` have passed since that agent's last dream
///   * at least `min_sessions` sessions were touched since then
///
/// Configure in config.toml:
/// ```toml
/// [auto_dream]
/// enabled = false
/// min_hours = 24
/// min_sessions = 5
/// check_interval_secs = 86400
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct AutoDreamConfig {
    /// Master toggle. Default: disabled — when false, no dream fires regardless
    /// of per-agent opt-in.
    pub enabled: bool,
    /// Minimum hours since that agent's last consolidation before the next
    /// one fires. Default: 24.
    #[serde(default = "default_auto_dream_min_hours")]
    pub min_hours: f64,
    /// Minimum number of sessions touched since that agent's last
    /// consolidation before the next one fires. Default: 5. Set to 0 to
    /// disable the session-count gate entirely.
    #[serde(default = "default_auto_dream_min_sessions")]
    pub min_sessions: u32,
    /// How often the *backstop* scheduler loop wakes up to check gates, in
    /// seconds. Default: 86400 (1 day). The primary trigger is the
    /// `AgentLoopEnd` hook that fires the moment a turn completes — the
    /// scheduler only catches opted-in agents that may go a long time
    /// without any turn (e.g., a channel bot waiting for inbound traffic).
    /// Lowering this just increases the rate of stat/SQL probes that mostly
    /// find nothing to do; raising it delays dreams only for the idle
    /// never-turned case.
    #[serde(default = "default_auto_dream_check_interval_secs")]
    pub check_interval_secs: u64,
    /// Optional override for the lock directory. When empty, defaults to
    /// `<data_dir>/auto_dream/`. Per-agent locks are stored as
    /// `<dir>/<agent_id>.lock`.
    #[serde(default)]
    pub lock_dir: String,
    /// Timeout for a single dream invocation in seconds. Default: 600.
    #[serde(default = "default_auto_dream_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_auto_dream_min_hours() -> f64 {
    24.0
}

fn default_auto_dream_min_sessions() -> u32 {
    5
}

fn default_auto_dream_check_interval_secs() -> u64 {
    // 1 day. Dreams are primarily triggered by the AgentLoopEnd hook the
    // moment a turn ends, not by this scheduler. The scheduler exists to
    // catch the "agent is opted-in but has no activity" edge case (e.g.
    // channel bots) where no turn ever fires. 1 day is frequent enough for
    // that fallback without wasting 144× more stat calls per day.
    86_400
}

fn default_auto_dream_timeout_secs() -> u64 {
    600
}

fn default_local_probe_interval_secs() -> u64 {
    // 60 s. Cadence of the dashboard's local-model (Ollama) availability
    // probe. Responsive enough to notice `brew services start/stop ollama`
    // without hammering `/api/tags`. Zero or sub-probe-timeout values are
    // clamped back to this default by the consumer.
    60
}

impl Default for AutoDreamConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            min_hours: default_auto_dream_min_hours(),
            min_sessions: default_auto_dream_min_sessions(),
            check_interval_secs: default_auto_dream_check_interval_secs(),
            lock_dir: String::new(),
            timeout_secs: default_auto_dream_timeout_secs(),
        }
    }
}

/// RL rollout trajectory export configuration (issues #3330 / #3331).
///
/// When `enabled`, a finished agent turn's session trajectory is serialized
/// and uploaded to the configured upstream RL-tracking service via
/// `librefang_rl_export::export`. Default disabled — opt-in. A per-agent
/// override lives on the agent manifest (`agent.toml: [rl_export] enabled =
/// …`), which supersedes this global toggle for that one agent.
///
/// The `target` shape mirrors `librefang_rl_export::ExportTarget`; the
/// config carries env-var **names** for any secret (`api_key_env`), never
/// the secret material, matching the rest of the workspace's `*_env`
/// indirection convention. The kernel converts this config-side enum into
/// the exporter's `ExportTarget` at upload time.
///
/// Configure in `config.toml`:
/// ```toml
/// [rl_export]
/// enabled = true
/// target = { type = "wandb", project = "my-rollouts", entity = "my-team", api_key_env = "WANDB_API_KEY" }
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct RlExportConfig {
    /// Master toggle. Default: disabled — when false, no trajectory is
    /// exported regardless of per-agent opt-in.
    pub enabled: bool,
    /// Upstream export destination. `None` means no destination is
    /// configured; even with `enabled = true` the producer no-ops (and
    /// logs a warning at boot) until a target is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<RlExportTarget>,
}

/// Config-side mirror of `librefang_rl_export::ExportTarget`.
///
/// Kept separate from the exporter's own enum because that one is
/// `#[non_exhaustive]` and intentionally does not derive
/// `Serialize`/`Deserialize` (it is an in-process call surface, not a
/// config shape). This enum is the TOML-deserializable representation; the
/// kernel maps it onto the exporter's `ExportTarget` at upload time. Secret
/// material is never inlined — `api_key_env` holds the **name** of the
/// environment variable holding the key, resolved by the exporter at upload
/// time.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RlExportTarget {
    /// Weights & Biases. See `librefang_rl_export::ExportTarget::WandB`.
    Wandb {
        /// W&B project name. The project must already exist.
        project: String,
        /// W&B entity (team or username). Required.
        entity: String,
        /// Optional client-supplied run id hint. When `None`, the
        /// producer's run id is forwarded as the hint.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        /// Name of the environment variable holding the W&B API key.
        api_key_env: String,
    },
    /// Tinker. See `librefang_rl_export::ExportTarget::Tinker`.
    Tinker {
        /// Name of the environment variable holding the Tinker API key.
        api_key_env: String,
        /// Project identifier sent on the create-session call. Required.
        project: String,
        /// Optional override for the Tinker REST base URL. `None` uses the
        /// crate's documented prod default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_url: Option<String>,
    },
    /// Atropos. See `librefang_rl_export::ExportTarget::Atropos`.
    Atropos {
        /// Producer name registered with Atropos. Required.
        project: String,
        /// Atropos `run-api` base URL. Required and SSRF-validated against
        /// the loopback / RFC-1918 allowlist by the exporter.
        base_url: String,
        /// Maximum token length to report on `RegisterEnv`. `None` uses the
        /// exporter's conservative default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_token_length: Option<u32>,
        /// Group size to report on `RegisterEnv`. `None` uses the
        /// exporter's default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group_size: Option<u32>,
        /// Weight to report on `RegisterEnv`. `None` uses the exporter's
        /// default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        weight: Option<f32>,
    },
}

/// Background autonomous-loop executor configuration (issue #5168).
///
/// Tunes the circuit breaker that stops a continuous / periodic background
/// loop from re-firing forever when the LLM provider is rate-limited or
/// quota-exhausted. See the `MAX_CONSECUTIVE_RATE_LIMITS` doc comment in
/// `librefang_kernel::background` for the rationale.
///
/// Configure in `config.toml`:
/// ```toml
/// [background]
/// max_consecutive_rate_limits = 5
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct BackgroundConfig {
    /// Maximum number of *consecutive* background ticks whose agent turn
    /// failed because the LLM provider was rate-limited / quota-exhausted
    /// before the continuous / periodic loop stops re-firing the agent.
    ///
    /// A single non-rate-limited tick resets the counter, so transient
    /// blips do not permanently park a healthy agent. Set to `0` to
    /// disable the breaker entirely (the loop re-fires forever — only
    /// appropriate when running against a provider with no quota).
    /// Default: `5`.
    #[serde(default = "default_max_consecutive_rate_limits")]
    pub max_consecutive_rate_limits: u32,
}

fn default_max_consecutive_rate_limits() -> u32 {
    5
}

impl Default for BackgroundConfig {
    fn default() -> Self {
        Self {
            max_consecutive_rate_limits: default_max_consecutive_rate_limits(),
        }
    }
}

/// Registry sync configuration.
///
/// Configure in config.toml:
/// ```toml
/// [registry]
/// cache_ttl_secs = 86400
/// # Optional: proxy/mirror prefix for users behind the GFW.
/// # All GitHub URLs are prefixed with this value, e.g.
/// #   registry_mirror = "https://ghproxy.cn"
/// # turns "https://github.com/..." into "https://ghproxy.cn/https://github.com/..."
/// registry_mirror = ""
/// # Optional: full base URL of the forge that hosts the registry repo.
/// # Default unset = GitHub. Set to consume a Codeberg-hosted registry, e.g.
/// #   registry_host = "https://codeberg.org"
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct RegistryConfig {
    /// Cache TTL for registry sync in seconds (default: 86400 = 24 hours).
    /// The registry is re-downloaded when the local cache is older than this.
    #[serde(default = "default_registry_cache_ttl_secs")]
    pub cache_ttl_secs: u64,
    /// Mirror/proxy prefix for GitHub URLs. When non-empty, all outbound
    /// GitHub requests (tarball downloads, git clones, raw content fetches)
    /// are prefixed with this URL. Useful for users in China Mainland where
    /// direct GitHub access is slow or blocked.
    ///
    /// Example: `"https://ghproxy.cn"` rewrites
    /// `https://github.com/...` → `https://ghproxy.cn/https://github.com/...`
    #[serde(default)]
    pub registry_mirror: String,
    /// Full base URL of the forge hosting the registry repository (`librefang/librefang-registry`).
    /// When `None` (the default), the registry is fetched from GitHub, producing byte-identical URLs to previous releases.
    /// Set to a full base URL such as `"https://codeberg.org"` to consume a Codeberg-hosted registry; the tarball, git-clone, and tarball-prefix values are all derived from it.
    #[serde(default)]
    pub registry_host: Option<String>,
    /// Whether the daemon refreshes `~/.librefang/registry/` from upstream on its own (default: `true`).
    ///
    /// That checkout is a git clone the sync fast-forwards with `git reset --hard origin/main`, so every local modification under it is destroyed — including the ones `PUT /api/hands/{id}/manifest` writes, which land in `registry/hands/<id>/HAND.toml` for a hand that shipped with the registry.
    /// Set to `false` to freeze the checkout: boot skips its `sync_registry` pass and the periodic catalog task skips the network refresh while still rebuilding the model catalog from what is already on disk.
    ///
    /// Only *automatic* refreshes are gated. `librefang init` and `POST /api/catalog/update` are explicit operator actions and still fetch, so freezing the registry does not strand an operator who wants an update.
    /// `POST /api/hands/reload` never fetched from upstream in the first place — it only reloads hand definitions already on disk into memory — so it is unaffected either way.
    ///
    /// Equivalent to setting `LIBREFANG_REGISTRY_OFFLINE=1`, except it is scoped to the automatic paths rather than every fetch in the process tree, and it survives in `config.toml` rather than in whatever launched the daemon.
    #[serde(default = "default_true")]
    pub auto_sync: bool,
}

fn default_registry_cache_ttl_secs() -> u64 {
    86400
}

impl Default for RegistryConfig {
    fn default() -> Self {
        Self {
            cache_ttl_secs: default_registry_cache_ttl_secs(),
            registry_mirror: String::new(),
            registry_host: None,
            auto_sync: true,
        }
    }
}

/// Hands marketplace configuration.
///
/// Configure in config.toml:
/// ```toml
/// [hands]
/// # Hosts/CIDRs/glob patterns that a caller-supplied `registry_url` is
/// # allowed to resolve to even when it points at a private/internal
/// # network — e.g. a self-hosted HandsHub mirror inside a VPC/K8s cluster.
/// # Default empty: only public registries are reachable. Cloud-metadata
/// # endpoints (169.254.x.x, etc.) stay blocked regardless of this list.
/// registry_allowed_hosts = ["hub.internal.example.com", "10.0.0.0/8"]
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct HandsConfig {
    /// SSRF allowlist for a caller-supplied `registry_url` on
    /// `POST /api/hands/marketplace/install`. Entries are CIDRs, glob hostname
    /// patterns, or literal IPs/hostnames that are exempt from the private-IP
    /// SSRF block. Cloud-metadata ranges remain unconditionally blocked.
    /// Default empty means only public registries are reachable.
    pub registry_allowed_hosts: Vec<String>,
}

/// Plugin registry configuration.
///
/// Configure in config.toml:
/// ```toml
/// [plugins]
/// plugin_registries = ["librefang/plugin-registry"]
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct PluginsConfig {
    /// Additional GitHub `owner/repo` plugin registries to search.
    /// Merged with `context_engine.plugin_registries`.
    pub plugin_registries: Vec<String>,
}

fn default_prompt_caching() -> bool {
    true
}

// default_local_probe_interval_secs is defined upstream at line ~4832
// (re-added in #4ab144c4); duplicated here by an earlier draft of
// this PR — deleted on rebase so only the upstream copy survives.

/// Prompt cache breakpoint strategy (#4970).
///
/// Selects which stability anchors get an explicit `cache_control`
/// breakpoint on Anthropic and compatible providers. The strategy is a
/// parsed form of the `[prompt_cache] strategy = "…"` config value; see
/// [`PromptCacheStrategy::from_str`] for the wire format.
///
/// Anthropic enforces a hard cap of **4** `cache_control` breakpoints
/// per request, counted across system + tools + messages. Drivers that
/// honour the strategy are responsible for clipping in
/// most-stable-first order (system → tools → newest message backward).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptCacheStrategy {
    /// No breakpoints emitted. The provider may still cache automatically
    /// (OpenAI, DeepSeek) but Anthropic gets no `cache_control` hints.
    Disabled,
    /// One breakpoint at the end of the system block. Tool schemas and
    /// message history are re-billed every turn.
    SystemOnly,
    /// System + tools-last + the trailing `N` messages. N is a hint;
    /// drivers will clip the effective count to the provider's
    /// breakpoint cap (4 for Anthropic).
    SystemAndN(u8),
}

impl PromptCacheStrategy {
    /// Anthropic's hard cap on `cache_control` breakpoints per request.
    /// Drivers must not emit more than this across system + tools +
    /// messages combined.
    pub const ANTHROPIC_BREAKPOINT_CAP: usize = 4;

    /// Default strategy: `system_and_3`. Empirically saturates the
    /// 4-slot Anthropic budget (system + tools-last + 2 trailing
    /// messages) without overflow and yields the ~75 % input-token
    /// savings reported in the issue.
    pub const fn default_strategy() -> Self {
        Self::SystemAndN(3)
    }

    /// Whether this strategy emits any breakpoints at all. Used by
    /// drivers to short-circuit before allocating marker structures.
    pub const fn is_disabled(self) -> bool {
        matches!(self, Self::Disabled)
    }

    /// How many trailing-message breakpoints this strategy would like
    /// to place, **before** the provider-side cap is applied. Used by
    /// drivers when computing the rolling window.
    pub const fn message_window(self) -> usize {
        match self {
            Self::Disabled | Self::SystemOnly => 0,
            Self::SystemAndN(n) => n as usize,
        }
    }

    /// Whether the system-block breakpoint should be emitted.
    pub const fn marks_system(self) -> bool {
        !matches!(self, Self::Disabled)
    }
}

impl Default for PromptCacheStrategy {
    fn default() -> Self {
        Self::default_strategy()
    }
}

impl std::fmt::Display for PromptCacheStrategy {
    /// Round-trip with [`Self::from_str`] — the wire / TOML form.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => f.write_str("disabled"),
            Self::SystemOnly => f.write_str("system_only"),
            Self::SystemAndN(n) => write!(f, "system_and_{n}"),
        }
    }
}

/// Error returned when [`PromptCacheStrategy::from_str`] cannot parse
/// a config value. The `Display` impl produces a user-facing message
/// that points at the bad input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptCacheStrategyParseError {
    pub input: String,
}

impl std::fmt::Display for PromptCacheStrategyParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "invalid prompt_cache.strategy value {:?}: expected \"disabled\", \"system_only\", or \"system_and_N\" where N is a non-negative integer (e.g. \"system_and_3\")",
            self.input
        )
    }
}

impl std::error::Error for PromptCacheStrategyParseError {}

impl std::str::FromStr for PromptCacheStrategy {
    type Err = PromptCacheStrategyParseError;

    /// Parse one of:
    ///   - `"disabled"`
    ///   - `"system_only"`
    ///   - `"system_and_<N>"` where N is a `u8` (`0..=255`)
    ///
    /// Matching is case-insensitive on the keyword; the numeric tail
    /// is parsed exactly. Anything else returns
    /// [`PromptCacheStrategyParseError`].
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "disabled" {
            return Ok(Self::Disabled);
        }
        if lower == "system_only" {
            return Ok(Self::SystemOnly);
        }
        if let Some(rest) = lower.strip_prefix("system_and_") {
            if let Ok(n) = rest.parse::<u8>() {
                return Ok(Self::SystemAndN(n));
            }
        }
        Err(PromptCacheStrategyParseError {
            input: trimmed.to_string(),
        })
    }
}

impl Serialize for PromptCacheStrategy {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PromptCacheStrategy {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(de)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

/// schemars: emit the union of literal strings the parser accepts plus
/// the `system_and_<N>` pattern. The string form is the only on-wire
/// representation, so the schema declares `type: string` with an
/// informative description.
impl schemars::JsonSchema for PromptCacheStrategy {
    fn schema_name() -> String {
        "PromptCacheStrategy".to_string()
    }

    fn json_schema(_gen: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        let mut obj = schemars::schema::SchemaObject {
            instance_type: Some(schemars::schema::InstanceType::String.into()),
            ..Default::default()
        };
        obj.metadata().description = Some(
            "Prompt cache strategy. One of: \"disabled\", \"system_only\", or \"system_and_N\" where N is a non-negative integer (e.g. \"system_and_3\")."
                .to_string(),
        );
        schemars::schema::Schema::Object(obj)
    }
}

/// Prompt cache configuration section (`[prompt_cache]`).
///
/// Lives under [`KernelConfig::prompt_cache`]. The master switch
/// remains [`KernelConfig::prompt_caching`] — when that is `false`,
/// drivers ignore this section entirely.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PromptCacheConfig {
    /// Breakpoint placement strategy. See [`PromptCacheStrategy`] for
    /// the wire format and the per-provider semantics.
    #[serde(default)]
    pub strategy: PromptCacheStrategy,
    /// TTL hint (seconds) for the cached prefix. Anthropic exposes two
    /// discrete windows — 5 min (default) and 1 h (beta). The runtime
    /// maps this hint to the closer of those: ≥ 1800 s selects the 1 h
    /// beta cache; otherwise the default 5 min ephemeral cache. Other
    /// providers ignore this hint.
    #[serde(default = "default_cache_ttl_hint_secs")]
    pub cache_ttl_hint_secs: u32,
}

fn default_cache_ttl_hint_secs() -> u32 {
    300
}

impl Default for PromptCacheConfig {
    fn default() -> Self {
        Self {
            strategy: PromptCacheStrategy::default(),
            cache_ttl_hint_secs: default_cache_ttl_hint_secs(),
        }
    }
}

#[cfg(test)]
mod prompt_cache_tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn strategy_parses_disabled() {
        assert_eq!(
            PromptCacheStrategy::from_str("disabled").unwrap(),
            PromptCacheStrategy::Disabled,
        );
        // case-insensitive
        assert_eq!(
            PromptCacheStrategy::from_str("DISABLED").unwrap(),
            PromptCacheStrategy::Disabled,
        );
    }

    #[test]
    fn strategy_parses_system_only() {
        assert_eq!(
            PromptCacheStrategy::from_str("system_only").unwrap(),
            PromptCacheStrategy::SystemOnly,
        );
    }

    #[test]
    fn strategy_parses_system_and_n() {
        assert_eq!(
            PromptCacheStrategy::from_str("system_and_3").unwrap(),
            PromptCacheStrategy::SystemAndN(3),
        );
        assert_eq!(
            PromptCacheStrategy::from_str("system_and_0").unwrap(),
            PromptCacheStrategy::SystemAndN(0),
        );
        assert_eq!(
            PromptCacheStrategy::from_str("system_and_255").unwrap(),
            PromptCacheStrategy::SystemAndN(255),
        );
    }

    #[test]
    fn strategy_rejects_bad_input() {
        // Negative / non-numeric tail
        assert!(PromptCacheStrategy::from_str("system_and_-1").is_err());
        assert!(PromptCacheStrategy::from_str("system_and_abc").is_err());
        // Overflow u8
        assert!(PromptCacheStrategy::from_str("system_and_256").is_err());
        // Typo
        assert!(PromptCacheStrategy::from_str("system-only").is_err());
        // Empty
        assert!(PromptCacheStrategy::from_str("").is_err());
        // The error message must mention the bad value for operator
        // ergonomics — the issue spec requires this.
        let err = PromptCacheStrategy::from_str("nonsense").unwrap_err();
        assert!(err.to_string().contains("nonsense"));
    }

    #[test]
    fn strategy_display_round_trips() {
        for s in [
            PromptCacheStrategy::Disabled,
            PromptCacheStrategy::SystemOnly,
            PromptCacheStrategy::SystemAndN(3),
            PromptCacheStrategy::SystemAndN(0),
            PromptCacheStrategy::SystemAndN(42),
        ] {
            assert_eq!(s.to_string().parse::<PromptCacheStrategy>().unwrap(), s);
        }
    }

    #[test]
    fn strategy_default_is_system_and_3() {
        assert_eq!(
            PromptCacheStrategy::default(),
            PromptCacheStrategy::SystemAndN(3),
        );
    }

    #[test]
    fn strategy_serde_via_string() {
        // serde uses the same string form as Display/FromStr.
        let s = PromptCacheStrategy::SystemAndN(3);
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(json, "\"system_and_3\"");
        let back: PromptCacheStrategy = serde_json::from_str("\"system_only\"").unwrap();
        assert_eq!(back, PromptCacheStrategy::SystemOnly);
    }

    #[test]
    fn strategy_serde_rejects_bad_value_with_clear_error() {
        // Bad config values should bubble up at deserialize time
        // (config-load), not silently fall through to the default.
        let err = serde_json::from_str::<PromptCacheStrategy>("\"bananas\"").unwrap_err();
        assert!(err.to_string().contains("bananas"));
    }

    #[test]
    fn config_default_section_matches_spec() {
        let c = PromptCacheConfig::default();
        assert_eq!(c.strategy, PromptCacheStrategy::SystemAndN(3));
        assert_eq!(c.cache_ttl_hint_secs, 300);
    }

    #[test]
    fn config_toml_round_trip() {
        let toml = r#"
strategy = "system_and_5"
cache_ttl_hint_secs = 3600
"#;
        let parsed: PromptCacheConfig = toml::from_str(toml).unwrap();
        assert_eq!(parsed.strategy, PromptCacheStrategy::SystemAndN(5));
        assert_eq!(parsed.cache_ttl_hint_secs, 3600);
    }

    #[test]
    fn config_rejects_unknown_field() {
        // `deny_unknown_fields` catches typos at config load.
        let toml = r#"
strategy = "system_only"
nope = 1
"#;
        assert!(toml::from_str::<PromptCacheConfig>(toml).is_err());
    }

    #[test]
    fn strategy_helpers() {
        assert!(PromptCacheStrategy::Disabled.is_disabled());
        assert!(!PromptCacheStrategy::SystemOnly.is_disabled());
        assert!(!PromptCacheStrategy::Disabled.marks_system());
        assert!(PromptCacheStrategy::SystemOnly.marks_system());
        assert_eq!(PromptCacheStrategy::Disabled.message_window(), 0);
        assert_eq!(PromptCacheStrategy::SystemOnly.message_window(), 0);
        assert_eq!(PromptCacheStrategy::SystemAndN(3).message_window(), 3);
    }
}

/// Taint skip rules for a single argument path within a tool.
///
/// The policy key is a minimal JSONPath expression matched by the runtime
/// scanner. Supported wildcard syntax:
///
/// - `$.foo`      — exact property at any depth specified literally.
/// - `$.foo.*`    — any direct child of `$.foo` (single segment, non-array).
/// - `$.foo[*]`   — any array element of `$.foo` (e.g. `$.foo[0]`, `$.foo[42]`).
/// - `$.*`        — any top-level property.
///
/// Wildcards do NOT span multiple segments: `$.foo.*` matches `$.foo.bar`
/// but not `$.foo.bar.baz`. Use exact paths plus rule_sets for deep
/// exemptions across many paths.
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
pub struct McpTaintPathPolicy {
    /// Rule IDs to skip when scanning this path.  An empty list means
    /// all rules apply (no exemption).
    #[serde(default)]
    pub skip_rules: Vec<crate::taint::TaintRuleId>,
}

/// What the scanner does for a tool's argument paths NOT matched by any
/// entry in [`McpTaintToolPolicy::paths`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum McpTaintToolAction {
    /// Apply the full taint rule set to every argument leaf (current behaviour).
    #[default]
    Scan,
    /// On a rule hit, enqueue a one-shot human approval instead of blocking.
    /// The approval is bound to the SHA-256 of the exact serialized arguments
    /// and is consumed by the single resumed call, so it authorizes that one
    /// call and nothing else. See [`crate::taint::TaintEgressRequest`].
    ///
    /// A `[[taint_rules]]` entry with `action = "block"` that names the fired
    /// rule still wins: an explicit hard block set by the operator is never
    /// downgraded to a prompt. `ask` applies to rules that would otherwise be
    /// blocked by the default (`scan`) disposition only.
    Ask,
    /// Bypass scanning entirely for this tool. Even sensitive object keys are
    /// allowed through. Use as a tool-level kill switch when a tool's arguments
    /// are by-design opaque (browser tab handles, DB session IDs, etc.).
    Skip,
}

/// Per-tool taint policy for an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
pub struct McpTaintToolPolicy {
    /// What to do for argument paths not matched by `paths`.
    /// Defaults to [`McpTaintToolAction::Scan`] (current behaviour).
    ///
    /// - [`McpTaintToolAction::Ask`] — prompt a human once per call instead of
    ///   hard-blocking; the approval is bound to the exact arguments.
    /// - [`McpTaintToolAction::Skip`] — bypass scanning for the whole tool
    ///   with one line, instead of enumerating every argument path.
    #[serde(default)]
    pub default: McpTaintToolAction,
    /// Per-path exemptions.  The key is a minimal JSONPath expression
    /// (e.g. `$.tabId`, `$.headers.*`, `$.items[*]`).  Paths not
    /// listed here have all rules applied (subject to `default`).
    #[serde(default)]
    pub paths: HashMap<String, McpTaintPathPolicy>,
    /// Names of top-level `[[taint_rules]]` rule sets to apply to every
    /// argument leaf of this tool. Each referenced set's `action` controls
    /// whether the listed rules block, warn, or log when they fire.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_sets: Vec<String>,
}

/// Per-server taint policy that lets operators disable specific taint
/// rules for known-safe fields rather than turning off all scanning.
///
/// Example config.toml:
/// ```toml
/// [mcp_servers.my_firefox.taint_policy.tools.navigate]
/// default = "skip"   # bypass scanning entirely for `navigate`
///
/// [mcp_servers.my_firefox.taint_policy.tools.read_file.paths]
/// "$.content"   = { skip_rules = ["opaque_token"] }
/// "$.metadata.*" = { skip_rules = ["sensitive_key_name"] }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
pub struct McpTaintPolicy {
    /// Per-tool exemptions.  The key is the tool name as it appears in
    /// the MCP server's tool list (without the `mcp_<server>_` prefix).
    #[serde(default)]
    pub tools: HashMap<String, McpTaintToolPolicy>,
}

/// Severity action for a [`NamedTaintRuleSet`] when one of its rules fires
/// during MCP argument scanning.
///
/// **Overlap resolution: most permissive wins.** When a tool's `rule_sets`
/// list references multiple sets that all cover the same `TaintRuleId`,
/// the scanner applies the *most permissive* action — `Log` > `Warn` >
/// `Block`. This is intentional (it lets a narrow `audit_only` set carve
/// out exceptions to a broad `Block` set without rewriting the broad set),
/// but it means **adding an audit-only set with `action = log` will
/// silently neutralise any `block` set that overlaps on the same rule**.
/// The dashboard surfaces a hint next to the `rule_sets` field; operators
/// authoring config by hand should keep this in mind.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum McpTaintRuleSetAction {
    /// Abort the MCP tool call and surface a violation error to the LLM
    /// (current scanner default).
    #[default]
    Block,
    /// Allow the call through, but emit a structured WARN-level tracing
    /// event so operators can see exemptions firing.
    Warn,
    /// Allow the call through and emit at INFO level. Useful for building
    /// an exemption baseline before flipping a rule set to `block`.
    Log,
}

/// A reusable, named group of taint rules with an associated severity action.
///
/// Defined as `[[taint_rules]]` in `config.toml` and referenced by
/// [`McpTaintToolPolicy::rule_sets`]:
///
/// ```toml
/// [[taint_rules]]
/// name = "browser_handles"
/// action = "warn"
/// rules = ["opaque_token"]
///
/// [mcp_servers.camofox.taint_policy.tools.navigate]
/// rule_sets = ["browser_handles"]
/// ```
///
/// `PartialEq + Eq` are derived so the kernel's reload-plan diff can
/// detect `[[taint_rules]]` changes and emit
/// `HotAction::ReloadTaintRules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct NamedTaintRuleSet {
    /// Identifier referenced by [`McpTaintToolPolicy::rule_sets`]. Must be
    /// unique within a [`KernelConfig`]; duplicate names are resolved by
    /// last-wins ordering.
    pub name: String,
    /// What happens when one of `rules` fires during scanning.
    #[serde(default)]
    pub action: McpTaintRuleSetAction,
    /// `TaintRuleId` variants this set covers.
    #[serde(default)]
    pub rules: Vec<crate::taint::TaintRuleId>,
}

/// Action for a single tool under a taint policy.
///
/// Reuses the MCP enum so `scan` / `ask` / `skip` mean exactly the same thing on both surfaces: `scan` is the historical hard block, `ask` routes a would-be-blocked call to the human approval queue with a one-shot, argument-hash-bound grant, `skip` bypasses the check.
pub type TaintToolAction = McpTaintToolAction;

/// Per-tool policy for a **runtime** egress sink.
///
/// Unlike [`McpTaintToolPolicy`] there are no argument paths or rule sets to configure: a runtime tool's egress fields are named in code (`$.body`, `$.message`, `$.headers.<name>`), not discovered by walking a JSON tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeTaintToolPolicy {
    /// What to do when a taint rule fires for this tool.
    /// Defaults to `scan` (hard block), so an empty policy changes nothing.
    #[serde(default)]
    pub default: TaintToolAction,
}

impl Default for RuntimeTaintToolPolicy {
    fn default() -> Self {
        Self {
            default: TaintToolAction::Scan,
        }
    }
}

/// Runtime egress taint policy — the `[taint_policy]` table.
///
/// Runtime built-in tools (`web_fetch`, `channel_send`, `agent_send`, …) have no MCP server to hang a `taint_policy` on, so they get their own top-level table:
///
/// ```toml
/// [taint_policy.tools.web_fetch]
/// default = "ask"
/// ```
///
/// Tool names match exactly first, then by the longest matching glob (the same precedence `[tool_timeouts]` uses).
/// No entry means `scan`.
///
/// `[[taint_rules]]` (rule sets with `warn` / `log` downgrades) apply to the MCP scanner only: runtime sinks have no rule-set registry, and this table deliberately exposes just `scan` / `ask` / `skip`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeTaintPolicy {
    /// Per-tool actions, keyed by exact tool name or glob.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub tools: HashMap<String, RuntimeTaintToolPolicy>,
}

impl RuntimeTaintPolicy {
    /// True when no tool is configured — used by `skip_serializing_if`.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Resolve the action for `tool`: exact match first, then the longest matching glob, then `scan`.
    pub fn action_for(&self, tool: &str) -> TaintToolAction {
        if let Some(policy) = self.tools.get(tool) {
            return policy.default;
        }
        // Longest pattern wins (most specific).
        // Equal lengths are broken by the pattern string — lexicographically smallest wins — so two matching globs of the same width cannot resolve differently between runs (`HashMap` iteration order is not stable).
        self.tools
            .iter()
            .filter(|(pattern, _)| crate::capability::glob_matches(pattern, tool))
            .max_by(|(a, _), (b, _)| a.len().cmp(&b.len()).then_with(|| b.cmp(a)))
            .map(|(_, policy)| policy.default)
            .unwrap_or(TaintToolAction::Scan)
    }
}

/// Configuration entry for an MCP server.
///
/// This is the config.toml representation. The runtime `McpServerConfig`
/// struct is constructed from this during kernel boot.
//
// `deny_unknown_fields` catches typos inside `[[mcp_servers]]` elements at
// deserialize time. The detect_unknown_nested_fields walker can't see into
// repeated-table elements (#5130), so the only way to surface a typo in,
// say, `[[mcp_servers]] timout_secs = 30` is for serde itself to reject it.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfigEntry {
    /// Display name for this server.
    pub name: String,
    /// Catalog template this server was installed from, if any.
    ///
    /// Set when the user installs a server via `POST /api/mcp/servers` with
    /// `{template_id, credentials}` or the CLI `librefang mcp add <id>` flow.
    /// Stays `None` for manually-authored entries. Used by the dashboard to
    /// render the catalog badge and by the migrator.
    // `skip_serializing_if = "Option::is_none"` mirrors the `oauth` field —
    // `upsert_mcp_server_config` round-trips through serde_json → TOML and
    // null values would serialize as `template_id = ""`, which fails to
    // deserialize back into `Option<String>` on reload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    /// Transport configuration. Optional — entries without transport are skipped at boot.
    pub transport: Option<McpTransportEntry>,
    /// Request timeout in seconds.
    #[serde(default = "default_mcp_timeout")]
    pub timeout_secs: u64,
    /// Environment variables to pass through (e.g., ["GITHUB_PERSONAL_ACCESS_TOKEN"]).
    #[serde(default)]
    pub env: Vec<String>,
    /// Extra HTTP headers for SSE / Streamable-HTTP transports.
    /// Each entry is `"Header-Name: value"` (e.g., `"Authorization: Bearer <token>"`).
    #[serde(default)]
    pub headers: Vec<String>,
    /// Optional OAuth configuration for this MCP server.
    // `skip_serializing_if` is load-bearing: `upsert_mcp_server_config` goes
    // serde_json → TOML, and the null round-trip writes `oauth = ""` which
    // fails to deserialize back into `Option<McpOAuthConfig>` on reload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<McpOAuthConfig>,
    /// Enable outbound taint scanning for this MCP server (default: true).
    ///
    /// Set to `false` to disable the credential/PII content heuristic for
    /// trusted local servers (e.g. browser automation, database adapters)
    /// whose tool results contain opaque session handles that would otherwise
    /// trip the scanner. Key-name blocking remains active regardless — though
    /// under a tool policy `default` of [`McpTaintToolAction::Ask`] that check
    /// returns an approval request instead of a hard block; it is still not
    /// bypassed.
    #[serde(default = "default_taint_scanning")]
    pub taint_scanning: bool,
    /// Fine-grained taint exemptions per tool and per argument path.
    ///
    /// When `taint_scanning = true` (the default), specific rules can be
    /// disabled for known-safe fields here rather than disabling all scanning.
    ///
    /// Still consulted when `taint_scanning = false`: per-path `skip_rules`,
    /// a tool `default` of [`McpTaintToolAction::Skip`], and a `default` of
    /// [`McpTaintToolAction::Ask`] (which turns the always-on sensitive-key
    /// check into an approval request) all apply — only the value-content
    /// heuristic is disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taint_policy: Option<McpTaintPolicy>,
}

fn default_taint_scanning() -> bool {
    true
}

fn default_mcp_timeout() -> u64 {
    30
}

fn default_http_compat_input_schema() -> serde_json::Value {
    serde_json::json!({"type": "object"})
}

/// HTTP request method for the built-in HTTP compatibility transport.
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HttpCompatMethod {
    Get,
    #[default]
    Post,
    Put,
    Patch,
    Delete,
}

/// How tool arguments are mapped onto an outbound HTTP request.
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HttpCompatRequestMode {
    #[default]
    JsonBody,
    Query,
    None,
}

/// How the built-in HTTP compatibility transport formats responses.
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HttpCompatResponseMode {
    #[default]
    Json,
    Text,
}

/// Header injection config for the built-in HTTP compatibility transport.
//
// `deny_unknown_fields` for the same reason as [`McpServerConfigEntry`] and [`McpTransportEntry`]: this struct is only ever reached through `[[mcp_servers.transport.headers]]`, which the `detect_unknown_nested_fields` walker cannot descend into because every hop is an array of tables.
// Without the attribute a typo such as `value_from_env` deserialises into a header with neither `value` nor `value_env` set, and the transport sends the header unset instead of reporting the mistake (#6612).
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpCompatHeaderConfig {
    pub name: String,
    // `skip_serializing_if` is load-bearing here for the same reason it is on [`McpServerConfigEntry::template_id`] and `oauth`, and the consequence is worse than theirs (#6612).
    // `upsert_mcp_server_config` writes the `File` store by going serde_json → `json_to_toml_value` → TOML, and TOML has no null: that converter maps `Value::Null` to an *empty string* rather than dropping the key, so an absent `Option` is written as `value = ""` and reloads as `Some("")` instead of `None`.
    // `apply_http_compat_headers` tests `value` *before* `value_env`, so an env-sourced header that survived a config write would send an empty header and never resolve its variable — a silent credential failure with no error anywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_env: Option<String>,
}

/// Declarative tool mapping for the built-in HTTP compatibility transport.
//
// `deny_unknown_fields` for the same reason as [`HttpCompatHeaderConfig`] — `[[mcp_servers.transport.tools]]` is an array of tables nested inside another array of tables, so serde is the only layer that can see a typo here.
// Every field except `name` and `path` has a `#[serde(default)]`, which means a misspelled `responce_mode` would otherwise leave the tool silently wired to the default JSON response mode (#6612).
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpCompatToolConfig {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub path: String,
    #[serde(default)]
    pub method: HttpCompatMethod,
    #[serde(default)]
    pub request_mode: HttpCompatRequestMode,
    #[serde(default)]
    pub response_mode: HttpCompatResponseMode,
    #[serde(default = "default_http_compat_input_schema")]
    pub input_schema: serde_json::Value,
}

/// Transport configuration for an MCP server.
//
// `deny_unknown_fields` mirrors the guard on the parent [`McpServerConfigEntry`] (#6612).
// Without it a misspelled or unsupported key inside `[mcp_servers.transport]` was accepted and dropped: an operator who wrote a `[mcp_servers.transport.env]` table — plausible, but not the mechanism, which is the parent's `env: Vec<String>` name list — got a server that looked configured and ran on its own hardcoded fallbacks, with the failure deferred to the next credential rotation.
// The `detect_unknown_nested_fields` walker cannot reach here (it bails on array-of-table paths such as `mcp_servers`, the same limitation that motivated the parent's guard in #5130), so serde is the only layer that sees the key at all.
//
// The attribute applies per variant on an internally-tagged enum: serde buffers the content and each variant rejects fields outside its own set, so the discriminating `type` key itself is still accepted.
// That behaviour is not obvious from the attribute alone — `deny_unknown_fields` is documented as unsupported on *adjacently*- and *untagged*-enum containers — so it is pinned by `mcp_transport_rejects_unknown_key_in_transport_table_6612` rather than left to the reader to assume.
//
// Guarding the enum makes `GET /api/mcp/servers/{name}` → `PUT` load-bearing rather than merely conventional: any key the read route synthesises into the `transport` object that is not a real field now fails the write.
// `serialize_mcp_transport` in `librefang-api` is therefore a faithful representation of the stored variant, not a display summary — see the comment on that function.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpTransportEntry {
    /// Subprocess with JSON-RPC over stdin/stdout.
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
    },
    /// HTTP Server-Sent Events.
    Sse { url: String },
    /// Streamable HTTP transport (MCP 2025-03-26+).
    Http { url: String },
    /// Built-in compatibility adapter for plain HTTP/JSON tool backends.
    HttpCompat {
        base_url: String,
        #[serde(default)]
        headers: Vec<HttpCompatHeaderConfig>,
        #[serde(default)]
        tools: Vec<HttpCompatToolConfig>,
    },
}

/// Optional OAuth configuration for an MCP server.
///
/// Used as fallback when the server doesn't support `.well-known` discovery,
/// or to override specific values from discovery. All fields are optional —
/// discovery results fill gaps, config values take precedence.
///
/// # Example (config.toml)
///
/// ```toml
/// [[mcp_servers]]
/// name = "custom-server"
/// transport = { type = "http", url = "https://my-server.com/mcp" }
///
/// [mcp_servers.oauth]
/// auth_url = "https://my-server.com/oauth/authorize"
/// token_url = "https://my-server.com/oauth/token"
/// client_id = "my-client-id"
/// client_secret_env = "MY_SERVER_CLIENT_SECRET"
/// scopes = ["read", "write"]
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct McpOAuthConfig {
    #[serde(default)]
    pub auth_url: Option<String>,
    #[serde(default)]
    pub token_url: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    /// Name of the environment variable holding the OAuth client secret.
    /// The secret itself is never stored in `config.toml`. Required when the
    /// upstream provider treats the client as confidential (e.g. Google
    /// Workspace MCP servers reject the refresh request without
    /// `client_secret`, even for Desktop/Installed OAuth client types).
    /// Leave unset for purely public PKCE clients (Notion, ChatGPT, etc.)
    /// — the OAuth flow is unchanged.
    ///
    /// Resolved once at `auth_start`; the resolved value is persisted in the
    /// credential vault under the `client_secret` field alongside
    /// `refresh_token`, so it survives daemon restarts and is reused on
    /// every refresh.
    #[serde(default)]
    pub client_secret_env: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Slack-style user scopes, appended to the authorization URL as
    /// `&user_scope=...`. Most OAuth servers don't use this.
    #[serde(default)]
    pub user_scopes: Vec<String>,
}

/// A2A (Agent-to-Agent) protocol configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct A2aConfig {
    /// Whether A2A is enabled.
    pub enabled: bool,
    /// Service-level display name for the well-known agent card.
    #[serde(default = "default_a2a_name")]
    pub name: String,
    /// Service-level description for the well-known agent card.
    #[serde(default)]
    pub description: String,
    /// Path to serve A2A endpoints (default: "/a2a").
    #[serde(default = "default_a2a_path")]
    pub listen_path: String,
    /// External A2A agents to connect to.
    #[serde(default)]
    pub external_agents: Vec<ExternalAgent>,
}

fn default_a2a_name() -> String {
    "LibreFang Agent OS".to_string()
}

fn default_a2a_path() -> String {
    "/a2a".to_string()
}

/// An external A2A agent to discover and interact with.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ExternalAgent {
    /// Display name.
    pub name: String,
    /// Agent endpoint URL.
    pub url: String,
}

fn default_language() -> String {
    "en".to_string()
}

fn default_true() -> bool {
    true
}

// ── Shared channel timeout defaults ────────────────────────────────

// The shared channel-timeout helpers
// (`default_channel_initial_backoff_secs`,
// `default_channel_max_backoff_secs`,
// `default_channel_initial_backoff_2s`,
// `default_signal_poll_interval_secs`) are all gone. Their last
// in-process consumers — Signal, Matrix, WeCom, Feishu, WeChat,
// Teams, WhatsApp, Webhook, Google Chat — migrated to sidecars;
// sidecars own their own backoff / poll constants
// (`INITIAL_BACKOFF_SECS` in `librefang.sidecar.adapters.wecom`,
// etc.). Re-add when a future in-process channel needs the same
// shape — until then, `warnings = "deny"` workspace-wide would
// turn main red on an orphaned helper.

impl Default for KernelConfig {
    fn default() -> Self {
        let home_dir = librefang_home_dir();
        Self {
            config_version: super::version::CONFIG_VERSION,
            data_dir: home_dir.join("data"),
            home_dir,
            log_level: "info".to_string(),
            api_listen: DEFAULT_API_LISTEN.to_string(),
            network_enabled: false,
            agent_max_iterations: None,
            memory_fact_budget_percent: None,
            max_history_messages: None,
            default_routing: None,
            model_router: crate::model_profile::ModelRouterConfig::default(),
            default_model: DefaultModelConfig::default(),
            memory: MemoryConfig::default(),
            memory_wiki: MemoryWikiConfig::default(),
            network: NetworkConfig::default(),
            channels: ChannelsConfig::default(),
            api_key: String::new(),
            api_key_hash: String::new(),
            require_auth_for_reads: None,
            external_auth_proxy: false,
            trusted_manifest_signers: Vec::new(),
            dashboard_user: String::new(),
            dashboard_pass: String::new(),
            dashboard_pass_hash: String::new(),
            passkey_enabled: false,
            passkey_rp_id: String::new(),
            passkey_rp_origin: String::new(),
            mode: KernelMode::default(),
            language: "en".to_string(),
            users: Vec::new(),
            groups: Vec::new(),
            default_owner: None,
            channel_role_mapping: ChannelRoleMapping::default(),
            mcp_servers: Vec::new(),
            mcp_runtime_store: McpRuntimeStore::default(),
            taint_rules: Vec::new(),
            taint_policy: RuntimeTaintPolicy::default(),
            a2a: None,
            usage_footer: UsageFooterMode::default(),
            stable_prefix_mode: false,
            web: WebConfig::default(),
            fallback_providers: Vec::new(),
            credential_pools: Vec::new(),
            providers: ProvidersConfig::default(),
            llm: LlmConfig::default(),
            browser: BrowserConfig::default(),
            extensions: ExtensionsConfig::default(),
            skills: SkillsConfig::default(),
            vault: VaultConfig::default(),
            workspaces_dir: None,
            log_dir: None,
            media: crate::media::MediaConfig::default(),
            capabilities: crate::media::CapabilityRouting::default(),
            links: crate::media::LinkConfig::default(),
            reload: ReloadConfig::default(),
            webhook_triggers: None,
            triggers: TriggersConfig::default(),
            approval: crate::approval::ApprovalPolicy::default(),
            notification: crate::approval::NotificationConfig::default(),
            max_cron_jobs: default_max_cron_jobs(),
            cron_session_max_tokens: None,
            cron_session_max_messages: None,
            cron_session_warn_fraction: default_cron_session_warn_fraction(),
            cron_session_warn_total_tokens: default_cron_session_warn_total_tokens(),
            cron_session_compaction_mode: CronCompactionMode::default(),
            cron_session_compaction_keep_recent: default_cron_session_compaction_keep_recent(),
            include: Vec::new(),
            exec_policy: ExecPolicy::default(),
            bindings: Vec::new(),
            broadcast: BroadcastConfig::default(),
            auto_reply: AutoReplyConfig::default(),
            canvas: CanvasConfig::default(),
            tts: TtsConfig::default(),
            docker: DockerSandboxConfig::default(),
            tool_exec: crate::tool_exec::ToolExecConfig::default(),
            pairing: PairingConfig::default(),
            auth_profiles: BTreeMap::new(),
            thinking: None,
            budget: BudgetConfig::default(),
            provider_urls: BTreeMap::new(),
            provider_proxy_urls: BTreeMap::new(),
            provider_request_timeout_secs: BTreeMap::new(),
            provider_max_retries: BTreeMap::new(),
            provider_regions: BTreeMap::new(),
            provider_api_keys: BTreeMap::new(),
            local_probe_interval_secs: default_local_probe_interval_secs(),
            vertex_ai: VertexAiConfig::default(),
            azure_openai: AzureOpenAiConfig::default(),
            oauth: OAuthConfig::default(),
            sidecar_channels: Vec::new(),
            proxy: ProxyConfig::default(),
            prompt_caching: default_prompt_caching(),
            prompt_cache: PromptCacheConfig::default(),
            session: SessionConfig::default(),
            artifacts: ArtifactConfig::default(),
            compaction: CompactionTomlConfig::default(),
            gateway_compression: GatewayCompressionConfig::default(),
            queue: QueueConfig::default(),
            usage: UsageConfig::default(),
            task_board: TaskBoardConfig::default(),
            external_auth: ExternalAuthConfig::default(),
            tool_policy: crate::tool_policy::ToolPolicy::default(),
            proactive_memory: crate::memory::ProactiveMemoryConfig::default(),
            auto_dream: AutoDreamConfig::default(),
            rl_export: RlExportConfig::default(),
            context_engine: ContextEngineTomlConfig::default(),
            audit: AuditConfig::default(),
            health_check: HealthCheckConfig::default(),
            heartbeat: HeartbeatTomlConfig::default(),
            plugins: PluginsConfig::default(),
            registry: RegistryConfig::default(),
            hands: HandsConfig::default(),
            cors_origin: Vec::new(),
            trusted_hosts: Vec::new(),
            trusted_proxies: Vec::new(),
            trust_forwarded_for: false,
            allowed_mount_roots: Vec::new(),
            privacy: PrivacyConfig::default(),
            strict_config: false,
            qwen_code_path: None,
            sanitize: SanitizeConfig::default(),
            inbox: InboxConfig::default(),
            telemetry: TelemetryConfig::default(),
            prompt_intelligence: PromptIntelligenceConfig::default(),
            update_channel: UpdateChannel::default(),
            rate_limit: RateLimitConfig::default(),
            tool_timeout_secs: default_tool_timeout_secs(),
            tool_timeouts: std::collections::BTreeMap::new(),
            max_upload_size_bytes: default_max_upload_size_bytes(),
            max_concurrent_uploads: default_max_concurrent_uploads(),
            max_concurrent_bg_llm: default_max_concurrent_bg_llm(),
            max_agent_call_depth: default_max_agent_call_depth(),
            max_request_body_bytes: default_max_request_body_bytes(),
            terminal: TerminalConfig::default(),
            tool_invoke: ToolInvokeConfig::default(),
            parallel_tools: ParallelToolsConfig::default(),
            tool_results: ToolResultsConfig::default(),
            workflow_stale_timeout_minutes: default_workflow_stale_timeout_minutes(),
            workflow_default_total_timeout_secs: None,
            background: BackgroundConfig::default(),
        }
    }
}

impl KernelConfig {
    /// Every group `user` belongs to, ordered by group name.
    ///
    /// Ordering is by name rather than by declaration order in `config.toml` so that
    /// two deployments with the same groups declared in a different order produce the
    /// same list — the same determinism rule the prompt boundary is held to (#3298),
    /// applied here because a group list is one edit away from being stringified into
    /// an agent's context by #7744's ownership surface.
    pub fn groups_for_user(&self, user: &str) -> Vec<&GroupConfig> {
        let mut out: Vec<&GroupConfig> =
            self.groups.iter().filter(|g| g.has_member(user)).collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// The role strings `user` holds by virtue of group membership.
    ///
    /// Each group contributes its own **name** plus every entry in its `roles` list.
    /// Including the name means an operator who creates the `oncall` group can write a
    /// binding `match_rule.roles = ["oncall"]` immediately, without also restating
    /// `roles = ["oncall"]` inside the group — the two would otherwise have to be kept
    /// in sync by hand for no gain.
    ///
    /// This does NOT include `UserConfig.role`. That field is the RBAC privilege level
    /// (`owner` / `admin` / `user` / `viewer`) resolved by `AuthManager`, a different
    /// question from "which teams is this person on"; conflating them here would let a
    /// group named `owner` silently confer owner privilege. #7746 is where the two
    /// ladders are deliberately connected, under an operator-defined mapping.
    ///
    /// `BTreeSet` rather than `Vec` because the result is a set by nature (two groups
    /// may confer the same role) and because the ordering must not depend on which
    /// group happened to be declared first.
    pub fn roles_for_user(&self, user: &str) -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        for group in self.groups.iter().filter(|g| g.has_member(user)) {
            out.insert(group.name.clone());
            out.extend(group.roles.iter().cloned());
        }
        out
    }

    /// Look up a group by exact name.
    pub fn group(&self, name: &str) -> Option<&GroupConfig> {
        self.groups.iter().find(|g| g.name == name)
    }

    /// Every group `user` effectively belongs to: the `[[groups]]` entries that
    /// name them in `members`, unioned with `idp_groups` — the local group names
    /// an identity provider's claims resolved to for *this request* under
    /// `[external_auth.group_map]` (#7746).
    ///
    /// Union rather than a precedence rule, because membership is a set and not
    /// an ordinal ladder: "declared *and* claimed" and "declared only" denote the
    /// same membership, so there is no conflict for a precedence rule to settle.
    /// See [`ExternalAuthConfig::group_map`] for why that means an IdP cannot
    /// retract a `members` entry an operator typed.
    ///
    /// `idp_groups` is passed in rather than read from anywhere, because it does
    /// not live anywhere: it is derived from the token the caller presented and
    /// discarded with the request. Passing an empty set makes this exactly
    /// [`KernelConfig::groups_for_user`] by name, which is the shape every
    /// non-OIDC credential path calls it with.
    ///
    /// Names that resolve to no `[[groups]]` entry are dropped. A declared member
    /// list cannot produce one, and `translate_oidc_groups` already refuses to
    /// emit one, so this is a belt-and-braces filter that keeps the return type's
    /// contract — "names of groups that exist" — true by construction.
    pub fn effective_groups_for(
        &self,
        user: &str,
        idp_groups: &std::collections::BTreeSet<String>,
    ) -> std::collections::BTreeSet<String> {
        let mut out: std::collections::BTreeSet<String> = self
            .groups
            .iter()
            .filter(|g| g.has_member(user))
            .map(|g| g.name.clone())
            .collect();
        out.extend(
            idp_groups
                .iter()
                .filter(|n| self.group(n).is_some())
                .cloned(),
        );
        out
    }

    /// The role strings `user` holds by virtue of effective group membership —
    /// [`KernelConfig::roles_for_user`] widened to include IdP-derived
    /// membership (#7746).
    ///
    /// Each effective group contributes its own name plus every entry in its
    /// `roles` list, identically to `roles_for_user`; with an empty `idp_groups`
    /// the two return the same set, which
    /// `effective_roles_for_matches_roles_for_user_when_no_claims_are_present`
    /// pins.
    ///
    /// This still does **not** include [`UserConfig::role`]. Connecting the group
    /// vocabulary to the RBAC privilege ladder is what #7746 was expected to do,
    /// and it does — via `[external_auth.role_map]`, a *separate* operator-written
    /// map over the same claim values, so that an operator says "this claim means
    /// admin" explicitly rather than a group name acquiring privilege by
    /// resembling one. Folding the ladder in here would mean an IdP group called
    /// `owner` silently confers owner, which is the exact forgeability the two-map
    /// design exists to prevent.
    pub fn effective_roles_for(
        &self,
        user: &str,
        idp_groups: &std::collections::BTreeSet<String>,
    ) -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        for name in self.effective_groups_for(user, idp_groups) {
            if let Some(group) = self.group(&name) {
                out.insert(group.name.clone());
                out.extend(group.roles.iter().cloned());
            }
        }
        out
    }

    /// The display name of a recorded [`Principal`], or `None` when nothing declared here matches it.
    ///
    /// A principal id is a UUIDv5 of a name, so the forward direction is a pure function and needs no index; this is the reverse, and it is a linear scan of `[[users]]` / `[[groups]]` rather than a stored mapping.
    /// That is deliberate: both lists are operator-authored and small, whereas a persisted id → name table would be a second source of truth that could disagree with `config.toml` after an edit.
    ///
    /// `None` is a real answer, not an error — it is what a principal whose user or group has since been deleted or renamed looks like, and the caller should render the canonical `kind:uuid` string rather than inventing a placeholder.
    pub fn principal_name(&self, principal: &crate::principal::Principal) -> Option<&str> {
        use crate::principal::{Principal, PrincipalKind};
        match principal.kind {
            PrincipalKind::User => self
                .users
                .iter()
                .find(|u| Principal::user_named(&u.name) == *principal)
                .map(|u| u.name.as_str()),
            PrincipalKind::Group => self
                .groups
                .iter()
                .find(|g| Principal::group_named(&g.name) == *principal)
                .map(|g| g.name.as_str()),
        }
    }

    /// The fleet-wide fallback owner, parsed from [`KernelConfig::default_owner`].
    ///
    /// A malformed spec logs a `WARN` and resolves to `None`: a typo in this key must leave artifacts unowned, which is recoverable, rather than refusing to start the daemon or attributing them to something arbitrary.
    pub fn default_owner_principal(&self) -> Option<crate::principal::Principal> {
        let spec = self.default_owner.as_deref()?;
        match crate::principal::Principal::from_spec(spec) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::warn!(
                    default_owner = spec,
                    error = %e,
                    "`default_owner` in config.toml is not a valid principal spec (expected `user:<name>` or `group:<name>`); artifacts created without an authenticated caller will stay unowned"
                );
                None
            }
        }
    }

    /// Resolved workspaces root directory.
    pub fn effective_workspaces_dir(&self) -> PathBuf {
        self.workspaces_dir
            .clone()
            .unwrap_or_else(|| self.home_dir.join("workspaces"))
    }

    /// Resolved directory for standalone agent workspaces.
    pub fn effective_agent_workspaces_dir(&self) -> PathBuf {
        self.effective_workspaces_dir().join("agents")
    }

    /// Resolved directory for hand workspaces.
    pub fn effective_hands_workspaces_dir(&self) -> PathBuf {
        self.effective_workspaces_dir().join("hands")
    }

    /// Resolved directory holding per-agent avatar images (#8339).
    ///
    /// Deliberately **not** under [`Self::effective_workspaces_dir`] and **not** under `home_dir/dashboard`, and each exclusion is a security requirement rather than a preference.
    ///
    /// An agent can list its own workspace with `file_list`, so an image stored there puts its filename in front of the model on any turn that looks at the directory.
    /// Everything under `home_dir/dashboard` is reachable at `/dashboard/…`, and `/dashboard/assets/**` is an unauthenticated GET, so writing uploaded bytes there would turn the directory into a way to serve chosen content from the dashboard's own origin.
    ///
    /// It is also not the shared upload directory: that one defaults to a subdirectory of the system temp dir and is swept by a 24-hour TTL reaper, which would delete an agent's avatar the day after it was set.
    ///
    /// Anchored to `home_dir` rather than to `workspaces_dir` because the latter is operator-overridable and may point anywhere, including into a tree an agent has been granted.
    pub fn effective_avatars_dir(&self) -> PathBuf {
        self.home_dir.join("avatars")
    }

    /// Resolved directory holding per-user avatar images (#8339).
    ///
    /// A subdirectory of [`Self::effective_avatars_dir`] rather than a sibling of it, so the two populations cannot be confused for one another: both name their files `{uuid}.{ext}`, and an agent id and a user id are UUIDs drawn from different namespaces that happen to render identically.
    /// A shared directory would make "which of these is a person" answerable only by running the UUID backwards, and would let a future sweep that assumes agent avatars be confidently wrong about a user's picture.
    ///
    /// It inherits every property that makes the parent directory safe — outside the agent workspaces, outside the unauthenticated `/dashboard/**` tree, and outside the TTL-swept upload directory — because it is strictly below it.
    pub fn effective_user_avatars_dir(&self) -> PathBuf {
        self.effective_avatars_dir()
            .join(crate::media::USER_AVATARS_SUBDIR)
    }

    /// Parse the TCP port number from `api_listen`.
    ///
    /// Returns `None` when the address string is malformed. Callers that rely
    /// on the port for security-relevant decisions (e.g. Origin validation)
    /// MUST fail closed in the `None` case rather than assume a default.
    pub fn listen_port(&self) -> Option<u16> {
        self.api_listen
            .rsplit(':')
            .next()
            .and_then(|s| s.parse::<u16>().ok())
    }

    /// Resolve the API key env var name for a provider.
    ///
    /// Checks: 1) explicit `provider_api_keys` mapping, 2) `auth_profiles` first entry,
    /// 3) convention `{PROVIDER_UPPER}_API_KEY`.
    pub fn resolve_api_key_env(&self, provider: &str) -> String {
        // 1. Explicit mapping in [provider_api_keys]
        if let Some(env_var) = self.provider_api_keys.get(provider) {
            return env_var.clone();
        }
        // 2. Auth profiles (first profile by priority)
        if let Some(profiles) = self.auth_profiles.get(provider) {
            let mut sorted: Vec<_> = profiles.iter().collect();
            sorted.sort_by_key(|p| p.priority);
            if let Some(best) = sorted.first() {
                return best.api_key_env.clone();
            }
        }
        // 3. Convention: NVIDIA → NVIDIA_API_KEY
        format!("{}_API_KEY", provider.to_uppercase().replace('-', "_"))
    }
}

/// SECURITY: Custom Debug impl redacts sensitive fields (api_key).
impl std::fmt::Debug for KernelConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KernelConfig")
            .field("home_dir", &self.home_dir)
            .field("data_dir", &self.data_dir)
            .field("log_level", &self.log_level)
            .field("api_listen", &self.api_listen)
            .field("network_enabled", &self.network_enabled)
            .field("default_model", &self.default_model)
            .field("memory", &self.memory)
            .field("network", &self.network)
            .field("channels", &self.channels)
            .field(
                "api_key",
                &if self.api_key.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            // The PHC string is the verifier: anyone who reads it can paste it into
            // their own config.toml and authenticate. Redact it like the plaintext.
            .field(
                "api_key_hash",
                &if self.api_key_hash.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            .field("mode", &self.mode)
            .field("language", &self.language)
            .field("users", &format!("{} user(s)", self.users.len()))
            .field(
                "mcp_servers",
                &format!("{} server(s)", self.mcp_servers.len()),
            )
            .field("a2a", &self.a2a.as_ref().map(|a| a.enabled))
            .field("usage_footer", &self.usage_footer)
            .field("stable_prefix_mode", &self.stable_prefix_mode)
            .field("web", &self.web)
            .field(
                "fallback_providers",
                &format!("{} provider(s)", self.fallback_providers.len()),
            )
            .field(
                "credential_pools",
                &format!("{} pool(s)", self.credential_pools.len()),
            )
            .field("browser", &self.browser)
            .field("extensions", &self.extensions)
            .field("vault", &format!("enabled={}", self.vault.enabled))
            .field("workspaces_dir", &self.workspaces_dir)
            .field("log_dir", &self.log_dir)
            .field(
                "media",
                &format!(
                    "image={} audio={} video={}",
                    self.media.image_description,
                    self.media.audio_transcription,
                    self.media.video_description
                ),
            )
            .field("links", &format!("enabled={}", self.links.enabled))
            .field("reload", &self.reload.mode)
            .field(
                "webhook_triggers",
                &self.webhook_triggers.as_ref().map(|w| w.enabled),
            )
            .field(
                "approval",
                &format!("{} tool(s)", self.approval.require_approval.len()),
            )
            .field("max_cron_jobs", &self.max_cron_jobs)
            .field("include", &format!("{} file(s)", self.include.len()))
            .field("exec_policy", &self.exec_policy.mode)
            .field("bindings", &format!("{} binding(s)", self.bindings.len()))
            .field(
                "broadcast",
                &format!("{} route(s)", self.broadcast.routes.len()),
            )
            .field(
                "auto_reply",
                &format!("enabled={}", self.auto_reply.enabled),
            )
            .field("canvas", &format!("enabled={}", self.canvas.enabled))
            .field("tts", &format!("enabled={}", self.tts.enabled))
            .field("docker", &format!("enabled={}", self.docker.enabled))
            .field("pairing", &format!("enabled={}", self.pairing.enabled))
            .field(
                "auth_profiles",
                &format!("{} provider(s)", self.auth_profiles.len()),
            )
            .field("thinking", &self.thinking.is_some())
            .field(
                "provider_api_keys",
                &format!("{} mapping(s)", self.provider_api_keys.len()),
            )
            .field("session", &self.session)
            .field("queue", &self.queue)
            .field(
                "external_auth",
                &format!("enabled={}", self.external_auth.enabled),
            )
            .field("privacy", &format!("{:?}", self.privacy.mode))
            .field("strict_config", &self.strict_config)
            .field("qwen_code_path", &self.qwen_code_path)
            .finish()
    }
}

/// Resolve the LibreFang home directory.
///
/// Priority: `LIBREFANG_HOME` env var > `~/.librefang`.
fn librefang_home_dir() -> PathBuf {
    if let Ok(home) = std::env::var("LIBREFANG_HOME") {
        return PathBuf::from(home);
    }
    dirs::home_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(".librefang")
}

/// Sentinel [`DefaultModelConfig::provider`] value meaning "this kernel has no LLM driver, and boot must not go looking for one".
///
/// It is the exact opposite of `"auto"`, which instructs boot to probe the machine it happens to be running on — provider API-key env vars, a reachable local Ollama, a logged-in coding-agent CLI on `PATH` — and adopt whatever it finds.
/// It is also distinct from an unrecognised provider name: an unrecognised name is a *misconfiguration*, so boot treats the failed driver construction as something to recover from and falls back to that same host probe.
/// That recovery path is why a test which pinned a deliberately nonexistent provider still ended up spawning the real Anthropic `claude` CLI on a contributor's laptop (#7743).
///
/// Boot honours the sentinel by installing the non-functional stub driver directly: no `create_driver` call, no provider env-var read, no credential-helper subprocess, no fallback slot, and no auto-detection.
/// Per-turn driver resolution short-circuits to the same stub, so every agent turn fails with a deterministic "no LLM provider configured" error no matter what the host machine has installed.
///
/// Its intended use is a test kernel whose subject is anything other than an LLM call.
/// Reach for it through [`DefaultModelConfig::driverless`] rather than writing the literal.
pub const NO_LLM_PROVIDER: &str = "none";

/// Default LLM model configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct DefaultModelConfig {
    // `provider` intentionally carries no rustdoc beyond the line below: this struct
    // derives `schemars::JsonSchema`, field docs become `description` entries in the
    // generated `KernelConfig` schema, and that schema is pinned byte-for-byte by
    // `librefang-api/tests/config_schema_golden.rs`. The `"auto"` / `NO_LLM_PROVIDER`
    // contract is documented on `NO_LLM_PROVIDER` and `DefaultModelConfig::driverless`.
    /// Provider name (e.g., "anthropic", "openai").
    pub provider: String,
    /// Model identifier.
    pub model: String,
    /// Environment variable name for the API key.
    /// Defaults to `"{PROVIDER}_API_KEY"` pattern when omitted.
    #[serde(default)]
    pub api_key_env: String,
    /// Optional base URL override.
    pub base_url: Option<String>,
    /// Message timeout in seconds for CLI-based providers (e.g. Claude Code).
    /// The timeout is inactivity-based: the process is killed only after this
    /// many seconds of silence on stdout, not wall-clock time.
    #[serde(default = "default_message_timeout_secs")]
    pub message_timeout_secs: u64,
    /// Provider-specific extension parameters that are flattened directly
    /// into the API request body. `BTreeMap` keeps the flattened key order
    /// deterministic for prompt-cache stability (#3298).
    #[serde(default, flatten)]
    pub extra_params: BTreeMap<String, serde_json::Value>,
    /// Claude Code CLI profile directories for token rotation.
    /// Each entry is a path to a `.claude/` config dir (e.g. `~/.claude-profiles/account-2`).
    /// When multiple profiles are configured, a TokenRotationDriver wraps them
    /// for automatic failover on rate limits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cli_profile_dirs: Vec<String>,
}

fn default_message_timeout_secs() -> u64 {
    300
}

impl DefaultModelConfig {
    /// An explicitly driverless default model: no LLM driver is resolved, and boot performs no host probing to find one.
    ///
    /// Prefer this over [`Default`] in any test that does not exercise an LLM call.
    /// `Default` sets `provider = "auto"`, which makes boot interrogate the machine the test runs on, so a test built on `KernelConfig::default()` is only *accidentally* driverless — green on a CI runner with no credentials, and wired to a live billable provider on the laptop of anyone who develops with a coding-agent CLI installed (#7743).
    pub fn driverless() -> Self {
        Self {
            provider: NO_LLM_PROVIDER.to_string(),
            ..Self::default()
        }
    }

    /// Whether this configuration explicitly declares that no LLM driver is to be resolved.
    ///
    /// See [`NO_LLM_PROVIDER`] for what boot and per-turn driver resolution owe this answer.
    pub fn is_driverless(&self) -> bool {
        self.provider == NO_LLM_PROVIDER
    }
}

impl Default for DefaultModelConfig {
    fn default() -> Self {
        Self {
            provider: "auto".to_string(),
            model: String::new(),
            api_key_env: String::new(),
            base_url: None,
            message_timeout_secs: default_message_timeout_secs(),
            extra_params: BTreeMap::new(),
            cli_profile_dirs: Vec::new(),
        }
    }
}

/// Memory substrate configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct MemoryConfig {
    /// Path to SQLite database file.
    pub sqlite_path: Option<PathBuf>,
    /// Embedding model for semantic search.
    pub embedding_model: String,
    /// Maximum memories before consolidation is triggered.
    pub consolidation_threshold: u64,
    /// Memory decay rate (0.0 = no decay, 1.0 = aggressive decay).
    pub decay_rate: f64,
    /// Embedding provider. Valid values: `"openai"`, `"groq"`, `"mistral"`,
    /// `"together"`, `"fireworks"`, `"cohere"`, `"ollama"`, `"bedrock"`,
    /// `"vllm"`, `"lmstudio"`, or `"auto"`.
    /// `None` or `"auto"` = probe API-key env vars across all cloud providers,
    /// then fall back to local Ollama.
    #[serde(default)]
    pub embedding_provider: Option<String>,
    /// Environment variable name for the embedding API key.
    #[serde(default)]
    pub embedding_api_key_env: Option<String>,
    /// Override embedding dimensions instead of auto-inferring from model name.
    #[serde(default)]
    pub embedding_dimensions: Option<usize>,
    /// How often to run memory consolidation (hours). 0 = disabled.
    #[serde(default = "default_consolidation_interval")]
    pub consolidation_interval_hours: u64,
    /// When true, use SQLite FTS5 full-text search instead of embedding-based
    /// vector similarity. Eliminates the need for an external embedding provider.
    #[serde(default)]
    pub fts_only: Option<bool>,
    /// Time-based memory decay configuration.
    #[serde(default)]
    pub decay: MemoryDecayConfig,
    /// Chunking configuration for long documents.
    #[serde(default)]
    pub chunking: ChunkConfig,
    /// Vector store backend: `"sqlite"` (default) or `"http"`.
    #[serde(default)]
    pub vector_backend: Option<String>,
    /// Base URL for the HTTP vector store (used when `vector_backend = "http"`).
    #[serde(default)]
    pub vector_store_url: Option<String>,
    /// How many days to keep soft-deleted memories (`deleted = 1`) before
    /// the periodic retention sweep hard-deletes them and reclaims their
    /// embedding BLOB. Default: 30. Set to 0 to disable hard-delete (rows
    /// stay forever, leaking embedding storage — see #3467).
    #[serde(default = "default_soft_delete_retention_days")]
    pub soft_delete_retention_days: u64,
    /// Maximum number of pooled SQLite connections served by the memory
    /// substrate (#3378 follow-up). The pre-pool design serialised every
    /// SQLite call through a single `Mutex<Connection>`; the r2d2 pool
    /// removes that bottleneck but introduces a new ceiling — too low and
    /// the trigger lane / channel bridges / cron / audit / idempotency
    /// callers contend on `pool.get()`, too high and per-connection page
    /// caches add up (each connection holds at most ~2 MiB via
    /// `PRAGMA cache_size=-2000`). The default of 8 matches
    /// `queue.concurrency.trigger_lane` so the lane semaphore, not the
    /// pool, is the limiting factor under typical workloads. Bump in
    /// lockstep with `trigger_lane` if you raise that, or lower for
    /// memory-constrained deployments. Pool exhaustion is surfaced via
    /// the `librefang_memory_pool_get_failed_total{store=...}` counter.
    #[serde(default = "default_memory_pool_size")]
    pub pool_size: u32,
    /// Upper bound, in characters, on the text of a single episodic memory row written by the agent loop's per-turn writer (#7911).
    /// Zero disables the cap.
    ///
    /// The per-turn writer composes `[Past exchange]\nThem: …\nYou: …` from the raw turn, so an inbound attachment that the channel adapter rendered into the user message — a transcribed PDF, a pasted log — was previously stored verbatim and embedded verbatim.
    /// The cap is applied before the embedding call, so it bounds embedding cost as well as row size, and it is split across the two halves of the exchange so a large user message can never truncate the agent's reply away entirely.
    #[serde(default = "default_max_episodic_chars")]
    pub max_episodic_chars: usize,
}

fn default_soft_delete_retention_days() -> u64 {
    30
}

fn default_max_episodic_chars() -> usize {
    8_000
}

fn default_memory_pool_size() -> u32 {
    8
}

/// Configuration for splitting long documents into overlapping chunks.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ChunkConfig {
    /// Whether chunking is enabled. When false, text is stored as a single blob.
    pub enabled: bool,
    /// Maximum chunk size in characters.
    pub max_chunk_size: usize,
    /// Overlap between consecutive chunks in characters.
    pub overlap: usize,
}

impl Default for ChunkConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_chunk_size: 1500,
            overlap: 200,
        }
    }
}

fn default_consolidation_interval() -> u64 {
    24
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            sqlite_path: None,
            embedding_model: "text-embedding-3-small".to_string(),
            consolidation_threshold: 10_000,
            decay_rate: 0.1,
            embedding_provider: None,
            embedding_api_key_env: None,
            embedding_dimensions: None,
            consolidation_interval_hours: default_consolidation_interval(),
            fts_only: None,
            decay: MemoryDecayConfig::default(),
            chunking: ChunkConfig::default(),
            vector_backend: None,
            vector_store_url: None,
            soft_delete_retention_days: default_soft_delete_retention_days(),
            pool_size: default_memory_pool_size(),
            max_episodic_chars: default_max_episodic_chars(),
        }
    }
}

/// Operating mode for the memory wiki (issue #3329).
///
/// * `Isolated` (default) — own vault under `vault_path`, populated only by
///   explicit `wiki_write` calls. No coupling to the memory substrate.
/// * `Bridge` — read shared artifacts from the memory substrate through the
///   public seams. Reserved for follow-up; v1 returns
///   `WikiError::ModeNotImplemented`.
/// * `UnsafeLocal` — same-machine escape hatch that points at an existing
///   filesystem path (e.g. an Obsidian vault). Reserved for follow-up.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MemoryWikiMode {
    #[default]
    Isolated,
    Bridge,
    UnsafeLocal,
}

/// Markdown render flavor for vault pages (issue #3329).
///
/// * `Native` — plain Markdown links: `[topic](topic.md)`.
/// * `Obsidian` — Obsidian / Logseq wiki-link syntax: `[[topic]]`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum MemoryWikiRenderMode {
    #[default]
    Native,
    Obsidian,
}

/// Which `wiki_write` calls actually land on disk.
///
/// * `Tagged` (default) — only writes that pass an explicit `topic` tag are
///   accepted, matching v1 acceptance criteria. Other writes are rejected
///   with `WikiError::InvalidTopic`.
/// * `All` — accept every write the kernel forwards. Useful in testing or
///   in `unsafe_local` mode where the agent already speaks vault semantics.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MemoryWikiIngestFilter {
    #[default]
    Tagged,
    All,
}

/// Memory wiki configuration (issue #3329). **Off by default** — set
/// `enabled = true` to opt in.
///
/// ```toml
/// [memory_wiki]
/// enabled = false
/// mode = "isolated"                    # isolated | bridge | unsafe_local
/// vault_path = "~/.librefang/wiki/main"
/// render_mode = "native"               # native | obsidian
/// ingest_filter = "tagged"             # tagged | all
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct MemoryWikiConfig {
    /// Master switch. When `false` (default), the wiki is not constructed
    /// and the `wiki_*` builtin tools all return a `Disabled` error.
    pub enabled: bool,
    /// Operating mode (see `MemoryWikiMode`). v1 wires `Isolated`; the
    /// other variants return `ModeNotImplemented` until follow-up PRs.
    pub mode: MemoryWikiMode,
    /// Filesystem location of the vault root. Defaults to
    /// `<librefang_home>/wiki/main`. The `~` prefix is honoured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_path: Option<PathBuf>,
    /// Markdown render flavor for cross-references (`[[topic]]` placeholders).
    pub render_mode: MemoryWikiRenderMode,
    /// Whether the vault accepts every `wiki_write` or only ones with an
    /// explicit topic tag.
    pub ingest_filter: MemoryWikiIngestFilter,
}

impl MemoryWikiConfig {
    /// Resolve the effective vault root against the kernel's home
    /// directory. Honours the leading `~` and `~/...` forms (current
    /// user's home directory) on `vault_path`; falls back to
    /// `<librefang_home>/wiki/main` when `vault_path` is unset, where
    /// `<librefang_home>` is the **caller-supplied** `home_dir` rather
    /// than the env-derived `LIBREFANG_HOME`. That matters for embedded
    /// or test profiles whose `KernelConfig.home_dir` deliberately
    /// points somewhere other than `~/.librefang` — the wiki must not
    /// leak data across profiles.
    ///
    /// `~user/...` (POSIX user-name expansion) is **not** honoured —
    /// only the bare `~` and `~/...` forms are. Set the path explicitly
    /// with no `~` prefix when targeting another user's home.
    pub fn resolved_vault_path(&self, home_dir: &std::path::Path) -> PathBuf {
        if let Some(path) = &self.vault_path {
            return expand_tilde(path);
        }
        home_dir.join("wiki").join("main")
    }
}

/// Expand a leading `~` or `~/...` to the current user's home directory.
/// Other forms (including `~user/...`) are returned unchanged — see
/// [`MemoryWikiConfig::resolved_vault_path`] for the rationale.
fn expand_tilde(path: &std::path::Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix("~/") {
        return dirs::home_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join(rest);
    }
    if raw.as_ref() == "~" {
        return dirs::home_dir().unwrap_or_else(std::env::temp_dir);
    }
    path.to_path_buf()
}

/// Time-based memory decay configuration.
///
/// When enabled, memories that have not been accessed within their scope's TTL
/// are automatically deleted during periodic decay runs.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct MemoryDecayConfig {
    /// Whether time-based decay is enabled.
    pub enabled: bool,
    /// SESSION-scope memories expire after this many days of no access. Zero disables expiry.
    pub session_ttl_days: u32,
    /// AGENT-scope memories expire after this many days of no access. Zero disables expiry.
    pub agent_ttl_days: u32,
    /// EPISODIC-scope memories expire after this many days of no access. Zero disables expiry.
    ///
    /// `episodic` is the default scope of the `memories` table and the scope the agent loop writes one row into on every non-fork, non-incognito turn, so before #7911 it was the only scope with no exit at all: never decayed, never distilled, never deleted.
    /// The TTL is deliberately longer than the AGENT default because an episodic row is the only record that a conversation happened, and `accessed_at` is refreshed by recall — a row that keeps being retrieved keeps living.
    pub episodic_ttl_days: u32,
    /// How often to run the decay sweep (hours).
    pub decay_interval_hours: u32,
}

impl Default for MemoryDecayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            session_ttl_days: 7,
            agent_ttl_days: 30,
            episodic_ttl_days: 90,
            decay_interval_hours: 1,
        }
    }
}

/// Network layer configuration.
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct NetworkConfig {
    /// libp2p listen addresses.
    pub listen_addresses: Vec<String>,
    /// Bootstrap peers for DHT.
    pub bootstrap_peers: Vec<String>,
    /// Enable mDNS for local discovery.
    pub mdns_enabled: bool,
    /// Maximum number of connected peers.
    pub max_peers: u32,
    /// Pre-shared secret for OFP HMAC authentication (required when network is enabled).
    pub shared_secret: String,
    /// SECURITY (#3876): Maximum number of  requests a single OFP
    /// peer may send per minute before being rate-limited.
    ///
    /// Each peer connection is tracked independently. Excess messages are
    /// rejected with a 429 error response; a  is emitted with the
    /// peer ID and current rate so operators can investigate abuse.
    ///
    /// Set to  to disable per-peer message rate limiting (not recommended
    /// for production federations). Default: 60.
    pub max_messages_per_peer_per_minute: u32,
    /// SECURITY (#3876): Optional cumulative LLM token budget per OFP peer per hour.
    ///
    /// When set, the node tracks how many tokens each peer's
    /// requests have consumed in the current hour window. If a peer exceeds
    /// this budget the request is rejected with a 429 error.
    ///
    ///  means no per-peer token cap (default). Set to a value like
    ///  to bound the LLM spend a single federated peer can force.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_llm_tokens_per_peer_per_hour: Option<u64>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            listen_addresses: vec!["/ip4/0.0.0.0/tcp/0".to_string()],
            bootstrap_peers: vec![],
            mdns_enabled: true,
            max_peers: 50,
            shared_secret: String::new(),
            max_messages_per_peer_per_minute: 60,
            max_llm_tokens_per_peer_per_hour: None,
        }
    }
}

/// SECURITY: Custom Debug impl redacts sensitive fields (shared_secret).
impl std::fmt::Debug for NetworkConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkConfig")
            .field("listen_addresses", &self.listen_addresses)
            .field("bootstrap_peers", &self.bootstrap_peers)
            .field("mdns_enabled", &self.mdns_enabled)
            .field("max_peers", &self.max_peers)
            .field(
                "shared_secret",
                &if self.shared_secret.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            .field(
                "max_messages_per_peer_per_minute",
                &self.max_messages_per_peer_per_minute,
            )
            .field(
                "max_llm_tokens_per_peer_per_hour",
                &self.max_llm_tokens_per_peer_per_hour,
            )
            .finish()
    }
}

/// Channel bridge configuration.
///
/// Every channel runs as a sidecar (`[[sidecar_channels]]` — see
/// [`SidecarChannelConfig`]); the per-vendor in-process fields that
/// used to live here (`telegram`, `slack`, `whatsapp`, …, each typed
/// `OneOrMany<*Config>`) are gone. What remains are the shared
/// file-transfer caps + download dir that every channel honours.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ChannelsConfig {
    // --- Global file-download settings ---
    /// Maximum file size in bytes for channel file downloads (default: 50 MB).
    #[serde(default = "default_file_download_max_bytes")]
    pub file_download_max_bytes: u64,

    /// Directory to store downloaded files.
    /// When `None`, defaults to `std::env::temp_dir()/librefang_uploads`.
    #[serde(default)]
    pub file_download_dir: Option<String>,

    // --- Global file-upload settings ---
    /// Maximum file size in bytes for channel file uploads (bot → server),
    /// default 50 MB.
    ///
    /// NOTE: this knob is currently NOT enforced.
    /// It configured the in-process Matrix / Telegram adapters' `with_max_upload_bytes` builders, but those adapters were replaced by out-of-process sidecars in the #5317–#5459 migration (`start_channel_bridge_with_config` no longer consults its config).
    /// Outbound uploads are instead bounded by the sidecar's own hardcoded cap.
    /// The kernel logs a WARN at boot when this is set below that effective cap so an operator is not misled into thinking a tighter value took effect; honouring a custom value requires threading it into the sidecar send path (a sidecar-crate change).
    /// Distinct from `file_download_max_bytes` (inbound: server → agent → disk), which IS enforced.
    #[serde(default = "default_file_upload_max_bytes")]
    pub file_upload_max_bytes: u64,
}

/// Default max file download size: 50 MB.
fn default_file_download_max_bytes() -> u64 {
    50 * 1024 * 1024
}

/// Default max file upload size: 50 MB.
///
/// Same numeric value as the download default but a separate function so
/// the two can drift if the protocol ceilings ever diverge (Matrix's
/// theoretical event-size limit is much higher than Telegram's bot API
/// 50 MiB, but the conservative shared default protects operators from
/// surprises on the smaller-cap side).
fn default_file_upload_max_bytes() -> u64 {
    50 * 1024 * 1024
}

impl Default for ChannelsConfig {
    // Manual impl so `file_download_max_bytes` matches the
    // `#[serde(default = "default_file_download_max_bytes")]` value (50 MiB)
    // instead of `u64::default() == 0`. Without this, code paths that build
    // a `ChannelsConfig` programmatically (e.g. `KernelConfig::default()`,
    // tests, configs without a `[channels]` section) would silently set
    // `file_download_max_bytes = 0`, causing the bridge to reject every
    // channel attachment as oversized. See issue #4436.
    fn default() -> Self {
        Self {
            file_download_max_bytes: default_file_download_max_bytes(),
            file_download_dir: None,
            file_upload_max_bytes: default_file_upload_max_bytes(),
        }
    }
}

impl ChannelsConfig {
    /// Resolve the effective directory for storing downloaded channel
    /// attachments (and any other code path that historically wrote into
    /// `<temp>/librefang_uploads`). Returns the operator-configured
    /// `[channels].file_download_dir` when set, otherwise the legacy
    /// `std::env::temp_dir()/librefang_uploads` default.
    ///
    /// This helper is the single source of truth — no other site in the
    /// codebase should hardcode the literal `"librefang_uploads"` so the
    /// kernel can hand the same path to the file-read sandbox and agents
    /// can actually open the files the bridge tells them about. See
    /// issues #4434 and #4435.
    pub fn effective_file_download_dir(&self) -> std::path::PathBuf {
        self.file_download_dir
            .as_ref()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("librefang_uploads"))
    }
}

// whatsapp migrated to a sidecar (librefang.sidecar.adapters.whatsapp);
// the in-process `WhatsAppConfig` + `[channels.whatsapp]` block were
// removed in this migration. See SIDECAR_CATALOG in
// librefang-api/src/routes/channels.rs.

// signal migrated to a sidecar (librefang.sidecar.adapters.signal);
// the in-process `SignalConfig` + `[channels.signal]` block were
// removed in this migration. See SIDECAR_CATALOG in
// librefang-api/src/routes/channels.rs.

// matrix migrated to a sidecar (librefang.sidecar.adapters.matrix);
// the in-process `MatrixConfig` + `[channels.matrix]` block were
// removed in this migration. See SIDECAR_CATALOG in
// librefang-api/src/routes/channels.rs.

// email migrated to a sidecar (librefang.sidecar.adapters.email);
// the in-process `EmailConfig` + `[channels.email]` block were
// removed in this migration. See SIDECAR_CATALOG in
// librefang-api/src/routes/channels.rs.

// teams migrated to a sidecar (librefang.sidecar.adapters.teams);
// the in-process `TeamsConfig` + `[channels.teams]` block were removed
// in this migration. See SIDECAR_CATALOG in
// librefang-api/src/routes/channels.rs.

// mattermost migrated to a sidecar (librefang.sidecar.adapters.mattermost);
// the in-process `MattermostConfig` + `[channels.mattermost]` block were
// removed in this migration. See SIDECAR_CATALOG in
// librefang-api/src/routes/channels.rs.

// GoogleChatConfig removed — google_chat migrated to a sidecar
// (librefang.sidecar.adapters.google_chat). Service-account JSON now
// lives in `[sidecar_channels.env] GOOGLE_CHAT_SERVICE_ACCOUNT_JSON`
// (the full JSON blob, secret-routed via secrets.env); space IDs in
// `GOOGLE_CHAT_SPACE_IDS` (CSV); webhook port in
// `GOOGLE_CHAT_WEBHOOK_PORT`; multi-bot id in
// `GOOGLE_CHAT_ACCOUNT_ID`. See SIDECAR_CATALOG in
// librefang-api/src/routes/channels.rs.

// zulip migrated to an out-of-process sidecar adapter
// (librefang.sidecar.adapters.zulip); the in-process `ZulipConfig`
// + `[channels.zulip]` block were removed in this migration.

// ── Wave 3 channel configs ─────────────────────────────────────────
// line migrated to a sidecar (librefang.sidecar.adapters.line); see
// SIDECAR_CATALOG in librefang-api/src/routes/channels.rs.
// feishu migrated to a sidecar (librefang.sidecar.adapters.feishu);
// the in-process `FeishuConfig` + `[channels.feishu]` block were
// removed in this migration.

// WeCom (`WeComConfig` / `WeComMode`) migrated to a sidecar
// (librefang.sidecar.adapters.wecom); see SIDECAR_CATALOG in
// librefang-api/src/routes/channels.rs. The legacy callback mode
// (HTTP webhook + AES-CBC-256 inbound payload decryption) is NOT
// ported — Python stdlib has no AES, and the sidecar SDK is
// stdlib-only by policy. Operators on callback mode must switch
// the bot to WebSocket mode in the WeCom admin console.

// wechat migrated to a sidecar (librefang.sidecar.adapters.wechat); the
// in-process `WeChatConfig` + `[channels.wechat]` block were removed in
// this migration. See SIDECAR_CATALOG in librefang-api/src/routes/channels.rs.

// ── Wave 4 channel configs ─────────────────────────────────────────
// webex migrated to a sidecar (librefang.sidecar.adapters.webex); see
// SIDECAR_CATALOG in librefang-api/src/routes/channels.rs.

// ── Wave 5 channel configs ─────────────────────────────────────────
// dingtalk migrated to a sidecar (librefang.sidecar.adapters.dingtalk); the
// in-process `DingTalkConfig` + `DingTalkReceiveMode` + `[channels.dingtalk]`
// block were removed in this migration. See SIDECAR_CATALOG in
// librefang-api/src/routes/channels.rs.

// qq migrated to a sidecar (librefang.sidecar.adapters.qq); the
// in-process `QqConfig` + `[channels.qq]` block were removed in this
// migration. See SIDECAR_CATALOG in librefang-api/src/routes/channels.rs.

// webhook migrated to a sidecar (librefang.sidecar.adapters.webhook); the
// in-process `WebhookConfig` + `[channels.webhook]` block were removed in
// this migration. See SIDECAR_CATALOG in librefang-api/src/routes/channels.rs.

/// Terminal / CLI access control configuration.
///
/// Controls which clients may connect to the interactive terminal (WebSocket)
/// and how locality is determined.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct TerminalConfig {
    /// Master switch — set to false to disable the terminal entirely.
    #[serde(default = "default_terminal_enabled")]
    pub enabled: bool,

    /// Additional allowed WebSocket origins beyond auto-detected localhost.
    /// Use when the dashboard is served from a custom domain (e.g. "https://my.domain.com").
    #[serde(default)]
    pub allowed_origins: Vec<String>,

    /// Allow terminal access from remote/proxied connections when no auth is configured.
    /// Default: false (local-only when unauthenticated).
    #[serde(default)]
    pub allow_remote: bool,

    /// When true, bare-loopback connections (127.0.0.1 / ::1 with no proxy
    /// headers) are rejected at auth time — only connections that arrived via
    /// a reverse proxy (carrying X-Forwarded-For / X-Real-IP) are considered
    /// "local". Enable only when running behind a reverse proxy that strips
    /// direct loopback access. Default: false.
    ///
    /// (Historically named `trust_proxy_headers`; the old name is still
    /// accepted for backward compatibility via `serde(alias)`.)
    #[serde(default, alias = "trust_proxy_headers")]
    pub require_proxy_headers: bool,

    /// Hard-override for the "remote + no authentication" combination.
    /// When `allow_remote` is true and no auth is configured, the terminal
    /// will still refuse every connection unless this flag is explicitly
    /// set to `true`. Intended as a foot-gun guard: enabling `allow_remote`
    /// alone is not enough to expose an unauthenticated shell to the network.
    /// Default: false.
    #[serde(default)]
    pub allow_unauthenticated_remote: bool,

    /// Enable tmux-backed multi-window terminal. Only effective when `tmux` binary is available.
    #[serde(default = "default_tmux_enabled")]
    pub tmux_enabled: bool,

    /// Maximum number of tmux windows that may exist simultaneously. Guards against DoS.
    #[serde(default = "default_max_windows")]
    pub max_windows: u32,

    /// Optional explicit path to the `tmux` binary. If None, resolve via PATH.
    #[serde(default)]
    pub tmux_binary_path: Option<String>,
}

fn default_terminal_enabled() -> bool {
    true
}

fn default_tmux_enabled() -> bool {
    true
}

fn default_max_windows() -> u32 {
    16
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allowed_origins: Vec::new(),
            allow_remote: false,
            require_proxy_headers: false,
            allow_unauthenticated_remote: false,
            tmux_enabled: true,
            max_windows: 16,
            tmux_binary_path: None,
        }
    }
}

/// Configuration for `POST /api/tools/{name}/invoke`.
///
/// The direct-invoke endpoint bypasses the agent loop, so the usual
/// capability gate (agent manifest `tools` list) does not apply. To avoid
/// a situation where any holder of an API key can call any tool, this
/// endpoint is fail-closed: disabled by default, and — when enabled — only
/// the tools whose names match one of the glob patterns in `allowlist` may
/// be executed.
///
/// ```toml
/// [tool_invoke]
/// enabled = true
/// allowlist = ["web_search", "web_fetch", "file_read"]
/// ```
///
/// Pitfall: `allowlist = ["*"]` matches every tool and effectively turns
/// the endpoint into "give API-key holders the same power as the kernel".
/// Prefer narrow globs (`"file_*"`, `"web_*"`) — reserve `"*"` for
/// trusted single-tenant dev environments.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct ToolInvokeConfig {
    /// Master switch. When `false` (default) the endpoint rejects every
    /// request with 403 regardless of the allowlist.
    #[serde(default)]
    pub enabled: bool,

    /// Glob patterns of tool names that may be invoked via the REST
    /// endpoint (e.g. `"web_*"`, `"file_read"`). Empty list denies all
    /// invocations even when `enabled = true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowlist: Vec<String>,
}

impl ToolInvokeConfig {
    /// Whether the endpoint is configured to accept `tool_name`.
    ///
    /// Returns `true` only when `enabled = true` AND at least one allowlist
    /// pattern matches. Patterns use the same glob semantics as agent
    /// capability grants (`*` wildcards).
    pub fn permits(&self, tool_name: &str) -> bool {
        self.enabled
            && self
                .allowlist
                .iter()
                .any(|pattern| crate::capability::glob_matches(pattern, tool_name))
    }
}

/// Configuration for the agent loop's parallel tool dispatcher.
///
/// PR-3 ships the schema only; the agent loop still runs tool calls
/// strictly sequentially. PR-4 wires the dispatcher into the runtime
/// and PR-5 flips `enabled` on by default.
///
/// ```toml
/// [parallel_tools]
/// enabled = false
/// max_concurrent = 4
/// mcp_default_safety = "write_shared"   # or "read_only"
/// mcp_readonly_allowlist = ["mcp__github__list_issues"]
/// ```
///
/// Falls back to fully sequential execution when `enabled = false`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(default)]
pub struct ParallelToolsConfig {
    /// Master switch. Default `false` so PR-3 ships with no behaviour
    /// change. PR-5 will flip the default to `true` after the streaming
    /// dispatcher integration lands.
    pub enabled: bool,

    /// Cap on concurrent tool calls within a single bucket. `0` =
    /// uncapped (use the bucket size). The dispatcher honours this with a
    /// `FuturesUnordered` prime/backfill loop (`join_all` cannot bound
    /// concurrency, so it is not used).
    pub max_concurrent: u32,

    /// Default `ParallelSafety` class assigned to MCP tools whose
    /// servers don't carry `readOnlyHint` annotations. Conservative
    /// default `"write_shared"` keeps unannotated MCP tools serialised
    /// (one per bucket) instead of optimistically parallelising.
    /// Accepted values: `"read_only"` | `"write_shared"`. PR-4 will
    /// promote this to a typed enum once the dispatcher consumes it.
    pub mcp_default_safety: String,

    /// Explicit allowlist of MCP tool names that should be treated as
    /// `ReadOnly` regardless of `mcp_default_safety`. Names match the
    /// fully-namespaced form (`mcp__server__name`).
    pub mcp_readonly_allowlist: Vec<String>,
}

impl Default for ParallelToolsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_concurrent: 4,
            mcp_default_safety: "write_shared".to_string(),
            mcp_readonly_allowlist: Vec::new(),
        }
    }
}

/// Tool-result context budget and artifact spill configuration.
///
/// Controls what happens when a tool returns a very large payload.  The primary
/// mechanism shipped in #3347 1/N is **artifact spill**: responses larger than
/// `spill_threshold_bytes` are written to `~/.librefang/data/artifacts/` and
/// the agent receives a compact stub with a handle it can pass to
/// `read_artifact` to retrieve the content in chunks.
///
/// `max_bytes_per_turn` enforces a per-turn cumulative byte cap (#3347 2/N).
/// `history_fold_after_turns` triggers tool-result history summarisation via
/// the aux-LLM channel (#3347 3/N) — falls back to byte truncation when no
/// aux-LLM is configured.
/// `artifact_max_age_days` evicts stale spill artifacts at daemon startup
/// (#3347 4/N).  Set to `0` to disable eviction entirely.
///
/// ```toml
/// [tool_results]
/// spill_threshold_bytes    = 16384        # 16 KB — spill to artifact store above this
/// max_artifact_bytes       = 67108864     # 64 MiB — per-artifact write cap
/// max_bytes_per_turn       = 50000        # cumulative byte cap across all tool results in one turn
/// history_fold_after_turns = 8            # fold stale tool results after this many turns
/// artifact_max_age_days    = 30           # evict spill artifacts older than this on startup; 0 disables
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(default)]
pub struct ToolResultsConfig {
    /// Spill threshold in bytes.  Tool results larger than this are written to
    /// the artifact store; the agent receives a stub with a `read_artifact`
    /// handle instead of the raw payload.  Default: 16 384 bytes (16 KB).
    #[serde(default = "default_spill_threshold_bytes")]
    pub spill_threshold_bytes: u64,
    /// Maximum bytes for a single artifact write.  Spill is skipped (falling
    /// back to truncation) when a tool result exceeds this cap, preventing a
    /// single oversized response from filling the artifact store.
    /// Default: 67 108 864 bytes (64 MiB).
    #[serde(default = "default_max_artifact_bytes")]
    pub max_artifact_bytes: u64,
    /// Cumulative byte cap across all tool results in a single LLM turn
    /// (#3347 2/N).  When the running total would exceed this, the next
    /// result is escalated to artifact spill (or tail truncation if spill
    /// fails).  Resets between assistant turns.  Default: 50 000 bytes.
    #[serde(default = "default_max_bytes_per_turn")]
    pub max_bytes_per_turn: u64,
    /// Fold (summarise via aux-LLM) stale tool results after this many turns
    /// (#3347 3/N).  Tool-result messages older than this threshold have
    /// each `ContentBlock::ToolResult.content` rewritten in place to a
    /// compact `[history-fold] <summary>` stub before the next LLM call.
    /// `tool_use_id` / `tool_name` / `is_error` / `status` are preserved so
    /// every assistant `tool_use` block keeps its matching `tool_result`
    /// (provider APIs reject mismatched ids with 400). Falls back to a
    /// static `[summarisation unavailable]` stub when no aux-LLM is
    /// configured or the aux call fails, so stale payload is always
    /// removed from context.  Default: 8 turns.
    #[serde(default = "default_history_fold_after_turns")]
    pub history_fold_after_turns: u32,
    /// Minimum number of newly-stale tool-result messages required to
    /// trigger a fold pass.  Without a batch threshold a long-running
    /// session would drag exactly one new message across the staleness
    /// boundary every turn and pay an aux-LLM round-trip per turn just to
    /// fold a single message.  Skipping until at least N have accumulated
    /// amortises that cost.  Set to `1` to fold every turn (no batching);
    /// `0` is treated as `1`.  Default: 4.
    #[serde(default = "default_fold_min_batch_size")]
    pub fold_min_batch_size: u32,
    /// Evict spill artifacts older than this many days at daemon startup
    /// (#3347 4/N).  The artifact store grows unbounded otherwise — every
    /// large tool result writes a content-addressed file under
    /// `~/.librefang/data/artifacts/` and the original
    /// `read_artifact` handle in the message history is the only thing
    /// pinning it.  After history compaction or a long agent lifetime
    /// those handles are no longer reachable, but the bytes remain on
    /// disk.  GC runs once per daemon boot, fire-and-forget.
    /// Set to `0` to disable eviction entirely.  Default: 30 days.
    #[serde(default = "default_artifact_max_age_days")]
    pub artifact_max_age_days: u32,
}

/// Default artifact-spill threshold in bytes (16 KB).
///
/// A tool result larger than this is written to the artifact store and replaced with a small recoverable stub.
/// Exposed as a constant so the tool-result sanitizer's fallback size cap can be tied to it rather than drifting apart as an independent literal (issue #6545).
pub const DEFAULT_SPILL_THRESHOLD_BYTES: u64 = 16_384;

fn default_spill_threshold_bytes() -> u64 {
    DEFAULT_SPILL_THRESHOLD_BYTES
}

fn default_max_artifact_bytes() -> u64 {
    64 * 1024 * 1024
}

fn default_max_bytes_per_turn() -> u64 {
    50_000
}

fn default_history_fold_after_turns() -> u32 {
    8
}

fn default_fold_min_batch_size() -> u32 {
    4
}

fn default_artifact_max_age_days() -> u32 {
    30
}

impl Default for ToolResultsConfig {
    fn default() -> Self {
        Self {
            spill_threshold_bytes: default_spill_threshold_bytes(),
            max_artifact_bytes: default_max_artifact_bytes(),
            max_bytes_per_turn: default_max_bytes_per_turn(),
            history_fold_after_turns: default_history_fold_after_turns(),
            fold_min_batch_size: default_fold_min_batch_size(),
            artifact_max_age_days: default_artifact_max_age_days(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `[artifacts] blob_dir` resolves like the wiki vault path: an explicit
    /// path wins (with `~` expansion), otherwise `<home>/artifacts`.
    #[test]
    fn artifact_blob_dir_resolves_against_home() {
        let home = std::path::Path::new("/srv/librefang");
        assert_eq!(
            ArtifactConfig::default().resolved_blob_dir(home),
            home.join("artifacts")
        );

        let configured = ArtifactConfig {
            blob_dir: Some("/mnt/artifacts".to_string()),
            ..Default::default()
        };
        assert_eq!(
            configured.resolved_blob_dir(home),
            std::path::PathBuf::from("/mnt/artifacts")
        );
    }

    /// #8059 review: `AuxTask::ALL` is the single Rust-side enumeration the
    /// config-schema endpoint serves as `x-aux-tasks`, so a variant added to
    /// the enum but not to `ALL` would silently vanish from both UI editors.
    /// `schemars::schema_for!` enumerates the variants from the derive
    /// itself, so this test fails until `ALL` picks the new variant up.
    #[test]
    fn all_slugs_covered_by_all_const() {
        let schema = serde_json::to_value(schemars::schema_for!(AuxTask))
            .expect("AuxTask schema serialises");
        // schemars 0.8 renders a unit-only enum whose variants carry
        // doc-comments as `oneOf` of `{enum: [slug], type: "string"}` — one
        // object per variant — rather than a single flat `enum` array.
        let mut expected: Vec<String> = schema
            .get("oneOf")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.get("enum"))
                    .filter_map(|e| e.as_array())
                    .filter_map(|e| e.first())
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| {
                schema
                    .get("enum")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default()
            });
        assert!(!expected.is_empty(), "schema enumerated no variants");
        expected.sort();

        let mut have: Vec<String> = AuxTask::ALL
            .iter()
            .map(|t| t.as_str().to_string())
            .collect();
        have.sort();
        assert_eq!(have, expected, "AuxTask::ALL must cover every variant");
    }

    /// #6459 — an empty `[providers] allowed` list means "no restriction":
    /// every provider is permitted, preserving pre-allowlist behaviour.
    #[test]
    fn provider_allowlist_empty_allows_everything() {
        let cfg = ProvidersConfig::default();
        assert!(cfg.allowed.is_empty(), "default allowlist must be empty");
        for p in [
            "anthropic",
            "openai",
            "groq",
            "ollama",
            "some-custom-provider",
        ] {
            assert!(
                cfg.is_provider_allowed(p),
                "empty allowlist must allow '{p}'"
            );
        }
    }

    /// #6459 — a non-empty allowlist is fail-closed: only listed providers
    /// pass; everything else is rejected.
    #[test]
    fn provider_allowlist_non_empty_is_fail_closed() {
        let cfg = ProvidersConfig {
            allowed: vec!["anthropic".to_string(), "openai".to_string()],
        };
        assert!(cfg.is_provider_allowed("anthropic"));
        assert!(cfg.is_provider_allowed("openai"));
        assert!(
            !cfg.is_provider_allowed("groq"),
            "unlisted provider must be rejected"
        );
        assert!(
            !cfg.is_provider_allowed("ollama"),
            "unlisted provider must be rejected"
        );
    }

    /// #6459 — matching is normalized: case-insensitive and `-`/`_`
    /// equivalent, so operators can list `"Claude-Code"` and a resolved
    /// `claude_code` still matches.
    #[test]
    fn provider_allowlist_matching_is_normalized() {
        let cfg = ProvidersConfig {
            allowed: vec!["Claude-Code".to_string(), " OpenAI ".to_string()],
        };
        assert!(cfg.is_provider_allowed("claude_code"));
        assert!(cfg.is_provider_allowed("CLAUDE-CODE"));
        assert!(cfg.is_provider_allowed("openai"));
        assert!(!cfg.is_provider_allowed("anthropic"));
    }

    /// #6459 — an absent `[providers]` section deserializes to the empty
    /// (allow-all) allowlist, so existing configs keep working unchanged.
    #[test]
    fn provider_allowlist_absent_section_is_backward_compatible() {
        let cfg: KernelConfig = toml::from_str("").expect("empty config parses");
        assert!(cfg.providers.allowed.is_empty());
        assert!(cfg.providers.is_provider_allowed("anthropic"));

        let cfg2: KernelConfig = toml::from_str(
            r#"
            [providers]
            allowed = ["groq"]
            "#,
        )
        .expect("providers section parses");
        assert_eq!(cfg2.providers.allowed, vec!["groq".to_string()]);
        assert!(cfg2.providers.is_provider_allowed("groq"));
        assert!(!cfg2.providers.is_provider_allowed("anthropic"));
    }

    /// #6459 — the rejection reason names the offending provider and points
    /// the operator at the allowlist so the block is actionable.
    #[test]
    fn provider_allowlist_rejection_reason_is_actionable() {
        let cfg = ProvidersConfig {
            allowed: vec!["openai".to_string()],
        };
        let reason = cfg.rejection_reason("anthropic");
        assert!(
            reason.contains("anthropic"),
            "reason must name the provider"
        );
        assert!(
            reason.contains("allowlist"),
            "reason must mention the allowlist"
        );
        assert!(
            reason.contains("openai"),
            "reason must list what IS allowed"
        );
    }

    #[test]
    fn sidecar_command_policy_and_coalesce_defaults_are_backward_compatible() {
        // A minimal sidecar block (no command-policy / coalescing keys)
        // must deserialize to the permissive defaults so existing configs
        // keep honouring every command and run with coalescing off.
        let toml_str = r#"
            name = "telegram"
            command = "python3"
        "#;
        let cfg: SidecarChannelConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.command_policy, SidecarCommandPolicy::Allow);
        assert!(cfg.allowed_commands.is_empty());
        assert!(cfg.blocked_commands.is_empty());
        assert_eq!(cfg.message_coalesce_window_ms, 0);
    }

    /// #5671 — the `default_agent` field was renamed to `agent`, kept as a
    /// serde alias. Both spellings must deserialize into `agent`, and the new
    /// `available_agents` whitelist must default to empty.
    #[test]
    fn sidecar_agent_field_accepts_legacy_and_new_keys() {
        // Legacy `default_agent` key still loads into `agent` via the alias.
        let legacy = r#"
            name = "telegram"
            command = "python3"
            default_agent = "x"
        "#;
        let cfg: SidecarChannelConfig = toml::from_str(legacy).unwrap();
        assert_eq!(cfg.agent.as_deref(), Some("x"));
        assert!(cfg.available_agents.is_empty());

        // New `agent` key loads directly.
        let new = r#"
            name = "telegram"
            command = "python3"
            agent = "x"
        "#;
        let cfg: SidecarChannelConfig = toml::from_str(new).unwrap();
        assert_eq!(cfg.agent.as_deref(), Some("x"));
        assert!(cfg.available_agents.is_empty());

        // Absent → None, and the whitelist defaults to empty.
        let minimal = r#"
            name = "telegram"
            command = "python3"
        "#;
        let cfg: SidecarChannelConfig = toml::from_str(minimal).unwrap();
        assert!(cfg.agent.is_none());
        assert!(cfg.available_agents.is_empty());

        // The whitelist round-trips when present.
        let with_list = r#"
            name = "telegram"
            command = "python3"
            agent = "coder"
            available_agents = ["coder", "triage"]
        "#;
        let cfg: SidecarChannelConfig = toml::from_str(with_list).unwrap();
        assert_eq!(cfg.agent.as_deref(), Some("coder"));
        assert_eq!(cfg.available_agents, vec!["coder", "triage"]);
    }

    #[test]
    fn sidecar_command_policy_disable_parses() {
        let toml_str = r#"
            name = "afina-sales-bot"
            command = "python3"
            command_policy = "disable"
            message_coalesce_window_ms = 3000
        "#;
        let cfg: SidecarChannelConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.command_policy, SidecarCommandPolicy::Disable);
        assert_eq!(cfg.message_coalesce_window_ms, 3000);
    }

    #[test]
    fn sidecar_command_policy_allowlist_and_blocklist_parse() {
        let allow = r#"
            name = "bot"
            command = "python3"
            command_policy = "allowlist"
            allowed_commands = ["start", "/help"]
        "#;
        let cfg: SidecarChannelConfig = toml::from_str(allow).unwrap();
        assert_eq!(cfg.command_policy, SidecarCommandPolicy::Allowlist);
        assert_eq!(cfg.allowed_commands, vec!["start", "/help"]);

        let block = r#"
            name = "bot"
            command = "python3"
            command_policy = "blocklist"
            blocked_commands = ["new", "reboot", "agent"]
        "#;
        let cfg: SidecarChannelConfig = toml::from_str(block).unwrap();
        assert_eq!(cfg.command_policy, SidecarCommandPolicy::Blocklist);
        assert_eq!(cfg.blocked_commands, vec!["new", "reboot", "agent"]);
    }

    #[test]
    fn test_session_config_defaults_backward_compatible() {
        let sc = SessionConfig::default();
        assert!(sc.reset_prompt.is_none());
        assert!(sc.context_injection.is_empty());
        assert!(sc.on_session_start_script.is_none());
    }

    #[test]
    fn test_session_config_with_context_injection() {
        let toml_str = r#"
            reset_prompt = "Hello"

            [[context_injection]]
            name = "rules"
            content = "Follow the rules."
            position = "system"

            [[context_injection]]
            name = "prefs"
            content = "Be concise."
            position = "after_reset"
            condition = "agent.tags contains 'chat'"
        "#;
        let sc: SessionConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(sc.reset_prompt.as_deref(), Some("Hello"));
        assert_eq!(sc.context_injection.len(), 2);

        assert_eq!(sc.context_injection[0].name, "rules");
        assert_eq!(sc.context_injection[0].position, InjectionPosition::System);
        assert!(sc.context_injection[0].condition.is_none());

        assert_eq!(sc.context_injection[1].name, "prefs");
        assert_eq!(
            sc.context_injection[1].position,
            InjectionPosition::AfterReset
        );
        assert_eq!(
            sc.context_injection[1].condition.as_deref(),
            Some("agent.tags contains 'chat'")
        );
    }

    #[test]
    fn test_session_config_empty_injection_list() {
        let toml_str = r#"
            retention_days = 7
        "#;
        let sc: SessionConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(sc.retention_days, 7);
        assert!(sc.context_injection.is_empty());
        assert!(sc.on_session_start_script.is_none());
    }

    #[test]
    fn test_injection_position_default() {
        assert_eq!(InjectionPosition::default(), InjectionPosition::System);
    }

    #[test]
    fn test_injection_position_deserialization() {
        #[derive(Deserialize)]
        struct Wrapper {
            pos: InjectionPosition,
        }
        let w: Wrapper = toml::from_str(r#"pos = "system""#).unwrap();
        assert_eq!(w.pos, InjectionPosition::System);

        let w: Wrapper = toml::from_str(r#"pos = "before_user""#).unwrap();
        assert_eq!(w.pos, InjectionPosition::BeforeUser);

        let w: Wrapper = toml::from_str(r#"pos = "after_reset""#).unwrap();
        assert_eq!(w.pos, InjectionPosition::AfterReset);
    }

    #[test]
    fn test_session_config_with_start_script() {
        let toml_str = r#"
            on_session_start_script = "/usr/local/bin/on_start.sh"
        "#;
        let sc: SessionConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(
            sc.on_session_start_script.as_deref(),
            Some("/usr/local/bin/on_start.sh")
        );
    }

    // ---- ResponseFormat tests ----

    #[test]
    fn test_response_format_default_is_text() {
        assert_eq!(ResponseFormat::default(), ResponseFormat::Text);
    }

    #[test]
    fn test_response_format_text_roundtrip() {
        let rf = ResponseFormat::Text;
        let json = serde_json::to_string(&rf).unwrap();
        let back: ResponseFormat = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ResponseFormat::Text);
    }

    #[test]
    fn test_response_format_json_roundtrip() {
        let rf = ResponseFormat::Json;
        let json = serde_json::to_string(&rf).unwrap();
        assert!(json.contains(r#""type":"json""#));
        let back: ResponseFormat = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ResponseFormat::Json);
    }

    #[test]
    fn test_response_format_json_schema_roundtrip() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"}
            },
            "required": ["name"]
        });
        let rf = ResponseFormat::JsonSchema {
            name: "person".to_string(),
            schema: schema.clone(),
            strict: Some(true),
        };
        let json = serde_json::to_string(&rf).unwrap();
        assert!(json.contains(r#""type":"json_schema""#));
        assert!(json.contains(r#""name":"person""#));
        let back: ResponseFormat = serde_json::from_str(&json).unwrap();
        assert_eq!(back, rf);
    }

    #[test]
    fn test_response_format_json_schema_strict_none() {
        let rf = ResponseFormat::JsonSchema {
            name: "test".to_string(),
            schema: serde_json::json!({}),
            strict: None,
        };
        let json = serde_json::to_string(&rf).unwrap();
        let back: ResponseFormat = serde_json::from_str(&json).unwrap();
        match back {
            ResponseFormat::JsonSchema { strict, .. } => assert_eq!(strict, None),
            _ => panic!("Expected JsonSchema variant"),
        }
    }

    #[test]
    fn test_response_format_toml_roundtrip() {
        // Simulate a TOML config fragment for json_schema
        let toml_str = r#"
type = "json_schema"
name = "weather"
strict = true

[schema]
type = "object"

[schema.properties.temp]
type = "number"
"#;
        let rf: ResponseFormat = toml::from_str(toml_str).unwrap();
        match &rf {
            ResponseFormat::JsonSchema { name, strict, .. } => {
                assert_eq!(name, "weather");
                assert_eq!(*strict, Some(true));
            }
            _ => panic!("Expected JsonSchema variant"),
        }
    }

    /// Compile-time guard: KernelConfig::default() must survive a TOML
    /// serialize → deserialize → serialize roundtrip.  If a field is added
    /// to the struct but omitted from the `Default` impl (or vice-versa),
    /// this test will fail.
    #[test]
    fn test_kernel_config_default_roundtrip() {
        let original = KernelConfig::default();

        // Serialize to TOML.
        let toml_str =
            toml::to_string(&original).expect("KernelConfig::default() must serialize to TOML");

        // Deserialize back.
        let restored: KernelConfig =
            toml::from_str(&toml_str).expect("KernelConfig TOML roundtrip deserialization failed");

        // Serialize again and compare — both TOML strings must be identical.
        let toml_str2 = toml::to_string(&restored).expect("KernelConfig re-serialization failed");

        assert_eq!(
            toml_str, toml_str2,
            "KernelConfig default roundtrip mismatch — a field may be missing from Default impl"
        );
    }

    /// Per-provider budget TOML roundtrip (issue #2316).
    #[test]
    fn test_budget_config_per_provider_roundtrip() {
        let toml_str = r#"
max_hourly_usd = 0.0
max_daily_usd = 10.0
max_monthly_usd = 0.0
alert_threshold = 0.8
default_max_llm_tokens_per_hour = 0

[providers.moonshot]
max_cost_per_day_usd = 2.0
max_tokens_per_hour = 500000

[providers.litellm]
# all zeros -> unlimited
"#;
        let cfg: BudgetConfig = toml::from_str(toml_str).expect("parse budget TOML");
        assert_eq!(cfg.providers.len(), 2);

        let moonshot = cfg.providers.get("moonshot").expect("moonshot entry");
        assert!((moonshot.max_cost_per_day_usd - 2.0).abs() < f64::EPSILON);
        assert_eq!(moonshot.max_tokens_per_hour, 500_000);
        // Unset fields default to 0 (unlimited).
        assert_eq!(moonshot.max_cost_per_hour_usd, 0.0);
        assert_eq!(moonshot.max_cost_per_month_usd, 0.0);

        let litellm = cfg.providers.get("litellm").expect("litellm entry");
        assert_eq!(*litellm, ProviderBudget::default());

        // Round-trip: serialize then re-parse, structs should match.
        let reserialized = toml::to_string(&cfg).expect("serialize budget");
        let cfg2: BudgetConfig = toml::from_str(&reserialized).expect("reparse budget");
        assert_eq!(cfg2.providers, cfg.providers);
    }

    #[test]
    fn test_budget_config_default_has_empty_providers() {
        let b = BudgetConfig::default();
        assert!(b.providers.is_empty());
        // An empty providers map must not appear in serialized output so that
        // users who never configured per-provider caps see a clean config.
        let s = toml::to_string(&b).expect("serialize");
        assert!(
            !s.contains("providers"),
            "empty providers map should be skipped: {s}"
        );
    }

    // ---- TerminalConfig tmux fields tests ----

    #[test]
    fn test_terminal_config_tmux_defaults() {
        let tc = TerminalConfig::default();
        assert!(tc.tmux_enabled, "tmux_enabled should default to true");
        assert_eq!(tc.max_windows, 16, "max_windows should default to 16");
        assert!(
            tc.tmux_binary_path.is_none(),
            "tmux_binary_path should default to None"
        );
    }

    #[test]
    fn test_terminal_config_empty_toml_uses_defaults() {
        let tc: TerminalConfig = toml::from_str("").unwrap();
        assert!(tc.tmux_enabled);
        assert_eq!(tc.max_windows, 16);
        assert!(tc.tmux_binary_path.is_none());
    }

    #[test]
    fn test_terminal_config_toml_roundtrip() {
        let toml_str = r#"
            tmux_enabled = false
            max_windows = 4
            tmux_binary_path = "/usr/bin/tmux"
        "#;
        let tc: TerminalConfig = toml::from_str(toml_str).unwrap();
        assert!(!tc.tmux_enabled);
        assert_eq!(tc.max_windows, 4);
        assert_eq!(tc.tmux_binary_path.as_deref(), Some("/usr/bin/tmux"));
    }

    // ---- ToolInvokeConfig tests ----

    #[test]
    fn test_tool_invoke_config_default_is_fail_closed() {
        let c = ToolInvokeConfig::default();
        assert!(!c.enabled, "tool_invoke must be disabled by default");
        assert!(c.allowlist.is_empty());
        assert!(
            !c.permits("web_search"),
            "default config must deny every tool"
        );
    }

    #[test]
    fn test_tool_invoke_config_enabled_without_allowlist_denies_all() {
        let c = ToolInvokeConfig {
            enabled: true,
            allowlist: Vec::new(),
        };
        assert!(
            !c.permits("web_search"),
            "empty allowlist denies all even when enabled"
        );
    }

    #[test]
    fn test_tool_invoke_config_allowlist_without_enabled_denies_all() {
        let c = ToolInvokeConfig {
            enabled: false,
            allowlist: vec!["web_search".to_string()],
        };
        assert!(
            !c.permits("web_search"),
            "disabled endpoint denies all regardless of allowlist"
        );
    }

    #[test]
    fn test_tool_invoke_config_exact_match_and_glob() {
        let c = ToolInvokeConfig {
            enabled: true,
            allowlist: vec!["web_search".to_string(), "file_*".to_string()],
        };
        assert!(c.permits("web_search"));
        assert!(c.permits("file_read"));
        assert!(c.permits("file_write"));
        assert!(!c.permits("shell_exec"));
        assert!(!c.permits("web_fetch"));
    }

    #[test]
    fn test_kernel_config_includes_tool_invoke_default() {
        let cfg = KernelConfig::default();
        assert!(!cfg.tool_invoke.enabled);
        assert!(cfg.tool_invoke.allowlist.is_empty());
    }

    #[test]
    fn test_tool_invoke_config_empty_toml_uses_defaults() {
        let c: ToolInvokeConfig = toml::from_str("").unwrap();
        assert!(!c.enabled);
        assert!(c.allowlist.is_empty());
    }

    #[test]
    fn test_tool_invoke_config_toml_roundtrip() {
        let toml_str = r#"
            enabled = true
            allowlist = ["web_search", "file_*"]
        "#;
        let c: ToolInvokeConfig = toml::from_str(toml_str).unwrap();
        assert!(c.enabled);
        assert_eq!(c.allowlist, vec!["web_search", "file_*"]);

        let back = toml::to_string(&c).unwrap();
        let again: ToolInvokeConfig = toml::from_str(&back).unwrap();
        assert_eq!(c, again);
    }

    // -------- ParallelToolsConfig (PR-3 schema only) --------

    #[test]
    fn parallel_tools_default_is_disabled() {
        let c = ParallelToolsConfig::default();
        assert!(!c.enabled, "PR-3 must ship with the dispatcher off");
        assert_eq!(c.max_concurrent, 4);
        assert_eq!(c.mcp_default_safety, "write_shared");
        assert!(c.mcp_readonly_allowlist.is_empty());

        // KernelConfig::default() must wire the field through.
        let cfg = KernelConfig::default();
        assert_eq!(cfg.parallel_tools, ParallelToolsConfig::default());
    }

    #[test]
    fn parallel_tools_serde_round_trip() {
        let original = ParallelToolsConfig {
            enabled: true,
            max_concurrent: 8,
            mcp_default_safety: "read_only".to_string(),
            mcp_readonly_allowlist: vec![
                "mcp__github__list_issues".to_string(),
                "mcp__fs__read_file".to_string(),
            ],
        };

        // TOML round-trip.
        let toml_str = toml::to_string(&original).unwrap();
        let from_toml: ParallelToolsConfig = toml::from_str(&toml_str).unwrap();
        assert_eq!(from_toml, original);

        // JSON round-trip.
        let json_str = serde_json::to_string(&original).unwrap();
        let from_json: ParallelToolsConfig = serde_json::from_str(&json_str).unwrap();
        assert_eq!(from_json, original);
    }

    #[test]
    fn parallel_tools_missing_in_kernel_config_uses_default() {
        // Old config.toml predating PR-3 has no [parallel_tools] section.
        // KernelConfig deserialisation must hydrate the field with Default.
        let toml_str = r#"
            log_level = "info"
            api_listen = "0.0.0.0:4545"
        "#;
        let cfg: KernelConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.parallel_tools, ParallelToolsConfig::default());
        assert!(!cfg.parallel_tools.enabled);
    }

    #[test]
    fn parallel_tools_partial_section_fills_remaining_with_default() {
        // User supplies only `enabled = true`; remaining fields fall back
        // to Default — verifies #[serde(default)] on the struct itself.
        let toml_str = r#"
            enabled = true
        "#;
        let c: ParallelToolsConfig = toml::from_str(toml_str).unwrap();
        assert!(c.enabled);
        assert_eq!(c.max_concurrent, 4);
        assert_eq!(c.mcp_default_safety, "write_shared");
        assert!(c.mcp_readonly_allowlist.is_empty());
    }

    // ── Issue #3050: granular MCP taint policy ─────────────────────────────

    #[test]
    fn mcp_taint_tool_policy_default_is_scan_and_omits_optional_fields() {
        // Backward compat: a bare `[tool_policy.tools.foo]` table must
        // deserialise into `default = Scan`, no paths, no rule_sets.
        let toml_str = "default = \"scan\"\n";
        let policy: McpTaintToolPolicy = toml::from_str(toml_str).unwrap();
        assert_eq!(policy.default, McpTaintToolAction::Scan);
        assert!(policy.paths.is_empty());
        assert!(policy.rule_sets.is_empty());

        let empty: McpTaintToolPolicy = toml::from_str("").unwrap();
        assert_eq!(empty.default, McpTaintToolAction::Scan);
    }

    #[test]
    fn mcp_taint_tool_action_skip_round_trips() {
        let mut tools = HashMap::new();
        tools.insert(
            "navigate".to_string(),
            McpTaintToolPolicy {
                default: McpTaintToolAction::Skip,
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };

        let json = serde_json::to_string(&policy).unwrap();
        let back: McpTaintPolicy = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back.tools.get("navigate").unwrap().default,
            McpTaintToolAction::Skip
        );

        // TOML round-trip — primary surface for operators.
        let toml_str = toml::to_string(&policy).unwrap();
        let back_toml: McpTaintPolicy = toml::from_str(&toml_str).unwrap();
        assert_eq!(
            back_toml.tools.get("navigate").unwrap().default,
            McpTaintToolAction::Skip
        );
    }

    #[test]
    fn mcp_taint_path_policy_round_trips_with_wildcards() {
        let mut paths = HashMap::new();
        paths.insert(
            "$.metadata.*".to_string(),
            McpTaintPathPolicy {
                skip_rules: vec![crate::taint::TaintRuleId::SensitiveKeyName],
            },
        );
        paths.insert(
            "$.items[*]".to_string(),
            McpTaintPathPolicy {
                skip_rules: vec![crate::taint::TaintRuleId::OpaqueToken],
            },
        );
        let mut tools = HashMap::new();
        tools.insert(
            "read_file".to_string(),
            McpTaintToolPolicy {
                paths,
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };

        let toml_str = toml::to_string(&policy).unwrap();
        let back: McpTaintPolicy = toml::from_str(&toml_str).unwrap();
        let read_paths = &back.tools.get("read_file").unwrap().paths;
        assert!(read_paths.contains_key("$.metadata.*"));
        assert!(read_paths.contains_key("$.items[*]"));
    }

    #[test]
    fn mcp_taint_rule_set_actions_round_trip() {
        // Inline TOML covers all three severity tiers.
        let toml_str = r#"
[[taint_rules]]
name = "browser_handles"
action = "warn"
rules = ["opaque_token"]

[[taint_rules]]
name = "pii_baseline"
action = "log"
rules = ["pii_email", "pii_phone"]

[[taint_rules]]
name = "strict_default"
rules = ["authorization_literal"]
"#;
        let cfg: KernelConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.taint_rules.len(), 3);
        assert_eq!(cfg.taint_rules[0].name, "browser_handles");
        assert_eq!(cfg.taint_rules[0].action, McpTaintRuleSetAction::Warn);
        assert_eq!(cfg.taint_rules[1].action, McpTaintRuleSetAction::Log);
        // Default action when omitted: Block.
        assert_eq!(cfg.taint_rules[2].action, McpTaintRuleSetAction::Block);
    }

    #[test]
    fn tool_policy_rule_sets_reference_round_trips() {
        // `McpTaintPolicy` has a single field `tools` — the test deserialises
        // the policy directly, not the surrounding `[mcp_servers.<name>.taint_policy]`
        // table. Using the un-prefixed `[tools.<name>]` shape keeps the test
        // focused on the policy struct.
        let toml_str = r#"
[tools.navigate]
default = "skip"
rule_sets = ["browser_handles"]

[tools.read_file]
rule_sets = ["browser_handles", "pii_baseline"]

[tools.read_file.paths]
"$.content" = { skip_rules = ["opaque_token"] }
"#;
        let policy: McpTaintPolicy = toml::from_str(toml_str).unwrap();
        let nav = policy.tools.get("navigate").unwrap();
        assert_eq!(nav.default, McpTaintToolAction::Skip);
        assert_eq!(nav.rule_sets, vec!["browser_handles"]);

        let rf = policy.tools.get("read_file").unwrap();
        assert_eq!(rf.default, McpTaintToolAction::Scan);
        assert_eq!(rf.rule_sets.len(), 2);
        assert!(rf.paths.contains_key("$.content"));
    }

    #[test]
    fn legacy_taint_policy_without_new_fields_still_loads() {
        // Pre-issue #3050 config.toml shape — must continue to deserialise
        // identically with `default = Scan`, empty `rule_sets`.
        let toml_str = r#"
[tools.navigate.paths]
"$.tabId" = { skip_rules = ["opaque_token"] }
"#;
        let policy: McpTaintPolicy = toml::from_str(toml_str).unwrap();
        let nav = policy.tools.get("navigate").unwrap();
        assert_eq!(nav.default, McpTaintToolAction::Scan);
        assert!(nav.rule_sets.is_empty());
        assert_eq!(nav.paths.len(), 1);
    }

    // Issue #3136 follow-up: PR #3170 made the bundled observability stack
    // opt-in but left `otlp_endpoint` defaulting to localhost:4317, so default
    // installs spammed `ConnectionRefused`. `otlp_export_disabled()` is the
    // gate that suppresses the exporter when no collector is reachable. The
    // gate takes the runtime fact `stack_running` rather than just the config
    // intent — `auto_start_observability_stack = true` only matters when the
    // stack actually came up, otherwise we'd still spam.
    #[test]
    fn otlp_export_disabled_for_default_localhost_without_managed_stack() {
        let cfg = TelemetryConfig::default();
        assert!(cfg.enabled, "default still enables tracing wiring");
        assert!(
            cfg.otlp_export_disabled(false),
            "default localhost endpoint with no running stack must skip exporter"
        );
    }

    #[test]
    fn otlp_export_enabled_when_managed_stack_runs() {
        let cfg = TelemetryConfig {
            auto_start_observability_stack: true,
            ..TelemetryConfig::default()
        };
        assert!(
            !cfg.otlp_export_disabled(true),
            "running stack on default endpoint; export must run"
        );
    }

    // Regression: operator opts in to auto_start but Docker is missing /
    // compose fails / port conflicts — without this gate, exporter would
    // still init and spam ConnectionRefused on every export interval.
    #[test]
    fn otlp_export_disabled_when_managed_stack_failed_to_start() {
        let cfg = TelemetryConfig {
            auto_start_observability_stack: true,
            ..TelemetryConfig::default()
        };
        assert!(
            cfg.otlp_export_disabled(false),
            "auto_start=true but stack startup failed; default endpoint is dead"
        );
    }

    #[test]
    fn otlp_export_enabled_for_custom_endpoint() {
        let cfg = TelemetryConfig {
            otlp_endpoint: "http://otel.internal:4317".to_string(),
            ..TelemetryConfig::default()
        };
        assert!(
            !cfg.otlp_export_disabled(false),
            "explicit non-default endpoint signals operator intent regardless of stack"
        );
    }

    #[test]
    fn otlp_export_disabled_for_empty_endpoint() {
        let cfg = TelemetryConfig {
            otlp_endpoint: String::new(),
            ..TelemetryConfig::default()
        };
        assert!(
            cfg.otlp_export_disabled(true),
            "empty endpoint is the explicit opt-out path even when stack is up"
        );
    }

    // ----- BudgetConfig::default_burst_ratio parse-time validation -----

    #[test]
    fn default_burst_ratio_accepts_zero_and_unit_range() {
        for v in [0.0_f32, 0.01, 0.2, 0.5, 1.0] {
            let toml_str = format!("default_burst_ratio = {v}");
            let cfg: BudgetConfig = toml::from_str(&toml_str)
                .unwrap_or_else(|e| panic!("expected accept for {v}: {e}"));
            assert!((cfg.default_burst_ratio - v).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn default_burst_ratio_rejects_negative_at_parse_time() {
        let err = toml::from_str::<BudgetConfig>("default_burst_ratio = -0.5")
            .expect_err("negative ratio must be rejected at parse time");
        let msg = err.to_string();
        assert!(
            msg.contains("default_burst_ratio") && msg.contains("[0.0, 1.0]"),
            "error must explain the constraint, got: {msg}"
        );
    }

    #[test]
    fn default_burst_ratio_rejects_above_one_at_parse_time() {
        let err = toml::from_str::<BudgetConfig>("default_burst_ratio = 2.5")
            .expect_err("ratio > 1.0 must be rejected at parse time");
        assert!(err.to_string().contains("default_burst_ratio"));
    }

    #[test]
    fn default_burst_ratio_rejects_nan_at_parse_time() {
        let err = toml::from_str::<BudgetConfig>("default_burst_ratio = nan")
            .expect_err("NaN must be rejected at parse time");
        let msg = err.to_string();
        assert!(
            msg.contains("default_burst_ratio") && msg.contains("finite"),
            "error must explain the constraint, got: {msg}"
        );
    }

    #[test]
    fn default_burst_ratio_rejects_infinity_at_parse_time() {
        let err = toml::from_str::<BudgetConfig>("default_burst_ratio = inf")
            .expect_err("infinity must be rejected at parse time");
        assert!(err.to_string().contains("finite"));
    }

    #[test]
    fn default_burst_ratio_defaults_to_zero_when_missing() {
        let cfg: BudgetConfig = toml::from_str("").unwrap();
        assert_eq!(cfg.default_burst_ratio, 0.0);
    }

    // -------- Plugin sandbox secure-by-default (#2) --------

    /// A `plugin.toml` `[hooks]` table that omits `allow_network` /
    /// `allow_filesystem` must deserialize to the deny-by-default values.
    /// This is the serde path; it must agree with the derived `Default`.
    #[test]
    fn context_engine_hooks_omitted_sandbox_flags_default_to_deny() {
        let hooks: ContextEngineHooks = toml::from_str(
            r#"
            ingest = "hooks/ingest.py"
        "#,
        )
        .unwrap();
        assert!(
            !hooks.allow_network,
            "allow_network must default to false (secure-by-default)"
        );
        assert!(
            !hooks.allow_filesystem,
            "allow_filesystem must default to false (secure-by-default)"
        );

        // Derived `Default` must match the serde-omitted default.
        let d = ContextEngineHooks::default();
        assert_eq!(d.allow_network, hooks.allow_network);
        assert_eq!(d.allow_filesystem, hooks.allow_filesystem);
    }

    /// Explicit opt-in still works — a plugin that needs network / filesystem
    /// declares it in `plugin.toml`.
    #[test]
    fn context_engine_hooks_explicit_opt_in_is_honoured() {
        let hooks: ContextEngineHooks = toml::from_str(
            r#"
            allow_network = true
            allow_filesystem = true
        "#,
        )
        .unwrap();
        assert!(hooks.allow_network);
        assert!(hooks.allow_filesystem);
    }

    // ─── BindingMatchRule::matches — shared inbound/outbound matcher ─────────

    /// A channel-only rule is a wildcard over everything except the channel.
    #[test]
    fn binding_matches_channel_only_is_wildcard() {
        let rule = BindingMatchRule {
            channel: Some("matrix".into()),
            ..Default::default()
        };
        assert!(rule.matches("matrix", None, "!room:server", None, &[]));
        assert!(rule.matches("matrix", Some("acct"), "anyone", Some("g1"), &[]));
        assert!(!rule.matches("telegram", None, "!room:server", None, &[]));
    }

    /// An all-unset rule matches any context (the empty match_rule wildcard).
    #[test]
    fn binding_matches_all_unset_matches_anything() {
        let rule = BindingMatchRule::default();
        assert!(rule.matches("matrix", None, "x", None, &[]));
        assert!(rule.matches("discord", Some("a"), "y", Some("g"), &["admin".into()]));
    }

    /// `peer_id` must match exactly when specified.
    #[test]
    fn binding_matches_peer_id_match_and_mismatch() {
        let rule = BindingMatchRule {
            channel: Some("matrix".into()),
            peer_id: Some("!room:server".into()),
            ..Default::default()
        };
        assert!(rule.matches("matrix", None, "!room:server", None, &[]));
        assert!(!rule.matches("matrix", None, "!other:server", None, &[]));
    }

    /// A specified `account_id` requires the context to carry a matching value;
    /// a `None` context account_id fails the constraint.
    #[test]
    fn binding_matches_account_id_constraint() {
        let rule = BindingMatchRule {
            channel: Some("telegram".into()),
            account_id: Some("bot-a".into()),
            ..Default::default()
        };
        assert!(rule.matches("telegram", Some("bot-a"), "user1", None, &[]));
        assert!(!rule.matches("telegram", Some("bot-b"), "user1", None, &[]));
        assert!(!rule.matches("telegram", None, "user1", None, &[]));
    }

    /// A specified `guild_id` requires a matching context guild; absent guild fails.
    #[test]
    fn binding_matches_guild_id_constraint() {
        let rule = BindingMatchRule {
            channel: Some("discord".into()),
            guild_id: Some("g1".into()),
            ..Default::default()
        };
        assert!(rule.matches("discord", None, "u", Some("g1"), &[]));
        assert!(!rule.matches("discord", None, "u", Some("g2"), &[]));
        assert!(!rule.matches("discord", None, "u", None, &[]));
    }

    /// `roles` matches when the rule's role list intersects the context roles;
    /// no intersection fails, and an empty context role set fails a non-empty rule.
    #[test]
    fn binding_matches_roles_intersection() {
        let rule = BindingMatchRule {
            channel: Some("discord".into()),
            roles: vec!["admin".into(), "mod".into()],
            ..Default::default()
        };
        assert!(rule.matches("discord", None, "u", None, &["mod".into()]));
        assert!(rule.matches(
            "discord",
            None,
            "u",
            None,
            &["member".into(), "admin".into()]
        ));
        assert!(!rule.matches("discord", None, "u", None, &["member".into()]));
        assert!(!rule.matches("discord", None, "u", None, &[]));
    }

    /// All specified fields are ANDed together — one mismatch fails the whole rule.
    #[test]
    fn binding_matches_all_specified_fields_must_match() {
        let rule = BindingMatchRule {
            channel: Some("matrix".into()),
            account_id: Some("acct".into()),
            peer_id: Some("!room:server".into()),
            ..Default::default()
        };
        assert!(rule.matches("matrix", Some("acct"), "!room:server", None, &[]));
        // peer_id mismatch alone fails.
        assert!(!rule.matches("matrix", Some("acct"), "!other:server", None, &[]));
        // account_id mismatch alone fails.
        assert!(!rule.matches("matrix", Some("other"), "!room:server", None, &[]));
    }

    /// Pins the set of `[docker] mode` values that actually change where a tool call runs (#8220).
    ///
    /// The boot warning in `librefang-kernel`'s `boot.rs` fires on exactly the complement of this set, so an entry silently flipping to `true` would take the warning away from a mode that still does nothing.
    /// Whoever wires the mode into dispatch updates this test in the same change — and the row in `docs/src/app/configuration/features/page.mdx`, which currently says the field is not implemented.
    #[test]
    fn no_docker_sandbox_mode_is_wired_into_dispatch_8220() {
        assert!(
            DockerSandboxMode::Off.is_wired_into_dispatch(),
            "`off` asks for nothing, so it is trivially honoured"
        );
        for mode in [DockerSandboxMode::NonMain, DockerSandboxMode::All] {
            assert!(
                !mode.is_wired_into_dispatch(),
                "`{}` is selectable but reaches no execution path; if that changed, drop it from this list and from the warning in boot.rs",
                mode.as_str()
            );
        }
    }

    /// `as_str` must render the wire name serde accepts, because the boot warning quotes it back at the operator who typed it.
    #[test]
    fn docker_sandbox_mode_as_str_round_trips_through_serde() {
        for mode in [
            DockerSandboxMode::Off,
            DockerSandboxMode::NonMain,
            DockerSandboxMode::All,
        ] {
            let parsed: DockerSandboxMode =
                serde_json::from_str(&format!("\"{}\"", mode.as_str())).expect("wire name");
            assert_eq!(parsed, mode);
        }
    }
}
