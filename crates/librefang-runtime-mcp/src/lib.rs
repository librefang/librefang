//! MCP (Model Context Protocol) client — connect to external MCP servers.
//!
//! Stdio transport uses the rmcp SDK for proper MCP protocol handling.
//! SSE transport uses HTTP POST with JSON-RPC for backward compatibility.
//! HttpCompat provides a built-in adapter for plain HTTP/JSON backends.
//!
//! All MCP tools are namespaced with `mcp_{server}_{tool}` to prevent collisions.

pub mod call_error;
pub mod mcp_oauth;
mod trace_context;

pub use call_error::{
    McpCallError, McpErrorKind, McpTransportHealthReporter, SharedHealthReporter,
};

use arc_swap::ArcSwap;
use http::{HeaderName, HeaderValue};
use librefang_types::agent::SessionId;
use librefang_types::config::{
    HttpCompatHeaderConfig, HttpCompatMethod, HttpCompatRequestMode, HttpCompatResponseMode,
    HttpCompatToolConfig,
};
use librefang_types::config::{
    McpTaintPolicy, McpTaintRuleSetAction, McpTaintToolAction, NamedTaintRuleSet,
};
use librefang_types::taint::{
    detect_outbound_text_violation_rules_with_skip, TaintRuleId, TaintSink,
};
use librefang_types::tool::ToolDefinition;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{debug, info, warn};

// ---------------------------------------------------------------------------
// Caller context (#5699)
// ---------------------------------------------------------------------------

/// Object-key the *agent* might use to smuggle a forged caller context into the
/// MCP `tools/call` `arguments` payload. LibreFang never ships its own value
/// under this key — it is treated purely as a denylist entry: any agent-supplied
/// value under this key is **always stripped** from `arguments` just before
/// transmit so a forged identity can never reach the server. The kernel-attested
/// caller context travels in the request `_meta` field instead (Rmcp / SSE) or
/// the [`CALLER_CONTEXT_HEADER`] HTTP header (HttpCompat). See
/// [`McpConnection::call_tool_with_caller`].
pub const CALLER_CONTEXT_ARG_KEY: &str = "_librefang_caller";

/// `_meta` key under which the kernel-attested caller context is shipped on the
/// Rmcp and SSE transports. MCP protocol metadata belongs in the request
/// `_meta` field, **not** inside `arguments` — placing a JSON object inside
/// `arguments` breaks MCP servers that forward unknown arguments verbatim to a
/// downstream REST API (e.g. `@notionhq/notion-mcp-server`, which rejects a
/// non-scalar query parameter with `validation_error`). The key is reverse-DNS
/// namespaced per MCP `_meta` convention. See #5965.
pub const CALLER_CONTEXT_META_KEY: &str = "io.librefang/caller";

/// HTTP header used to ship the kernel-attested caller context on the
/// [`McpTransport::HttpCompat`] transport. The body of an HttpCompat request is
/// templated against a backend's native API (path params, JSON body, or query
/// string) — there is no general-purpose `arguments` envelope to inject the
/// context object into, so we ship it as a side-channel header instead. The
/// receiving server (when run by the same operator) can opt in to reading it.
pub const CALLER_CONTEXT_HEADER: &str = "X-Librefang-Caller";

/// Kernel-attested identity of the entity that drove the current agent turn.
///
/// Populated from `ToolExecContext.sender_id` / `.channel` / `.chat_id` /
/// `.session_id` upstream in `librefang-runtime::tool_runner::dispatch`. Every
/// field is `Option` because legacy call sites (autonomous loops, cron fires
/// with no human sender, test fixtures) may not have all four signals on hand;
/// MCP servers must treat missing fields as "do not authorize" rather than
/// "authorize as default".
///
/// **Security invariant**: the kernel is the sole source of these values. The
/// agent cannot influence them — any [`CALLER_CONTEXT_ARG_KEY`] entry the agent
/// puts into `arguments` is stripped before transmit, and the kernel value
/// travels out-of-band in the request `_meta` (Rmcp / SSE) or the
/// [`CALLER_CONTEXT_HEADER`] header (HttpCompat), never in `arguments`. See
/// `tests::strip_caller_always_removes_agent_supplied_key` and
/// `tests::caller_context_ships_in_meta_not_arguments_rmcp` for the regression.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallerContext {
    /// Channel peer id that drove this turn (e.g. Telegram user id,
    /// WhatsApp JID). `None` for non-channel call sites (direct API,
    /// autonomous loop, cron with no sender attribution).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    /// Channel name (`"telegram"`, `"whatsapp"`, `"slack"`, …). `None`
    /// for direct API / non-channel call sites.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Platform conversation id (Telegram chat_id, Discord channel_id,
    /// WhatsApp JID) the originating user message arrived on. Distinct
    /// from `peer_id` for group chats; coincides in DMs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    /// LibreFang `SessionId` (string form) the tool call belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl CallerContext {
    /// Build a context from the discrete identity signals carried in
    /// `ToolExecContext`. Returns `None` if every signal is missing — the
    /// caller can skip injection in that case and preserve the legacy
    /// payload byte-for-byte (relevant for prompt-cache parity).
    pub fn from_parts(
        peer_id: Option<&str>,
        channel: Option<&str>,
        chat_id: Option<&str>,
        session_id: Option<SessionId>,
    ) -> Option<Self> {
        if peer_id.is_none() && channel.is_none() && chat_id.is_none() && session_id.is_none() {
            return None;
        }
        Some(Self {
            peer_id: peer_id.map(str::to_string),
            channel: channel.map(str::to_string),
            chat_id: chat_id.map(str::to_string),
            session_id: session_id.map(|s| s.0.to_string()),
        })
    }

    /// Serialise to a compact JSON string suitable for the
    /// [`CALLER_CONTEXT_HEADER`] HTTP header. Returns `Err` only if the
    /// underlying `serde_json` serialiser fails, which is unreachable for
    /// this all-`Option<String>` shape.
    pub fn to_header_value(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// Build the wire arguments object: clone `arguments` (coercing non-object /
/// null inputs to `{}` to match the MCP spec) and **strip** any agent-supplied
/// [`CALLER_CONTEXT_ARG_KEY`] entry.
///
/// The strip is unconditional and is the security boundary: the kernel-attested
/// caller context is **never** placed in `arguments` (it ships in the request
/// `_meta` instead — see [`caller_context_meta_value`]), so an agent that learns
/// the key name and tries to smuggle a forged identity has its value dropped
/// here before it can reach the server. See
/// [`McpConnection::call_tool_with_caller`].
fn strip_caller_from_arguments(
    arguments: &serde_json::Value,
) -> serde_json::Map<String, serde_json::Value> {
    let mut obj = arguments.as_object().cloned().unwrap_or_default();
    obj.remove(CALLER_CONTEXT_ARG_KEY);
    obj
}

/// Serialise the kernel-attested [`CallerContext`] into the JSON value that goes
/// under [`CALLER_CONTEXT_META_KEY`] in the request `_meta`.
///
/// Returns `None` (with a `WARN` log) if serialisation fails — unreachable for
/// the all-`Option<String>` shape, but a failure must NEVER cause a privilege
/// escalation. Omitting the `_meta` entry leaves the server in its no-caller
/// branch; it must never fall through to an un-attested-but-agent-controlled
/// state, which is structurally impossible here because the value is built
/// solely from the kernel `CallerContext` and the agent's key is already
/// stripped from `arguments`.
fn caller_context_meta_value(caller: &CallerContext) -> Option<serde_json::Value> {
    match serde_json::to_value(caller) {
        Ok(v) => Some(v),
        Err(e) => {
            warn!(
                error = %e,
                "failed to serialise CallerContext; omitting it from tools/call _meta"
            );
            None
        }
    }
}

/// Maximum JSON nesting depth the taint scanner will traverse. Anything
/// deeper is rejected outright so a pathological payload can't blow the
/// stack or pin CPU. 64 is well beyond any sane tool-call shape.
const MCP_TAINT_SCAN_MAX_DEPTH: usize = 64;

/// Object keys that, when present in an MCP argument tree with a
/// non-empty string value, are treated as credential-shaped
/// regardless of what the value looks like. Catches the common
/// shape `{"headers": {"Authorization": "Bearer …"}}` that the
/// value-only text heuristic misses (whitespace + scheme word).
const MCP_SENSITIVE_KEY_NAMES: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "api_key",
    "apikey",
    "api-key",
    "x-api-key",
    "access_token",
    "accesstoken",
    "refresh_token",
    "bearer",
    "password",
    "passwd",
    "secret",
    "client_secret",
    "private_key",
];

fn is_sensitive_key_name(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    MCP_SENSITIVE_KEY_NAMES.iter().any(|k| lower == *k)
}

// ── Minimal JSONPath matching ───────────────────────────────────────────────

/// Returns `true` if a dot-separated JSONPath `pattern` (as stored in
/// `McpTaintPolicy`) matches the given `path` built by the walker.
///
/// Supported syntax:
/// - `$.a.b`   — exact nested property
/// - `$.a.*`   — any direct child of `$.a`
/// - `$.a[*]`  — any array element of `$.a`
/// - `$.*`     — any top-level property
///
/// # Limitation: object keys containing `.` or `[`
///
/// Both the pattern parser ([`split_jsonpath`]) and the walker that
/// builds runtime paths concatenate segments with a literal `.` and do
/// not escape special characters in JSON object keys. As a result a
/// JSON key such as `"content-type"` works (no special chars) but keys
/// like `"a.b"`, `"items[0]"`, or any name containing `.`/`[` cannot
/// be addressed precisely — the matcher will treat the `.`/`[` as
/// segment delimiters and likely miss the intended path. Quoted
/// JSONPath segments (e.g. `$.headers."content-type"`) are also not
/// supported. In practice MCP tool argument schemas almost never use
/// such keys, but if you hit one, write a broader pattern (`$.*` or
/// `$.headers.*`) or fall through to the default rule set.
fn jsonpath_matches(pattern: &str, path: &str) -> bool {
    if pattern == path {
        return true;
    }
    let p_segs: Vec<&str> = split_jsonpath(pattern);
    let h_segs: Vec<&str> = split_jsonpath(path);
    segs_match(&p_segs, &h_segs)
}

fn split_jsonpath(p: &str) -> Vec<&str> {
    // Split on '.' but preserve array notation like `items[0]` as one segment.
    let mut out = Vec::new();
    let mut start = 0;
    for (i, b) in p.bytes().enumerate() {
        if b == b'.' && i > 0 {
            out.push(&p[start..i]);
            start = i + 1;
        }
    }
    out.push(&p[start..]);
    out
}

fn segs_match(pattern: &[&str], path: &[&str]) -> bool {
    match (pattern, path) {
        ([], []) => true,
        ([], _) | (_, []) => false,
        ([p, pr @ ..], [h, hr @ ..]) => {
            let ok =
                *p == *h || (*p == "*" && !h.contains('[')) || seg_array_wildcard_matches(p, h);
            ok && segs_match(pr, hr)
        }
    }
}

/// Checks whether a pattern segment ending in `[*]` (e.g. `items[*]`)
/// matches a path segment with a concrete index (e.g. `items[0]`).
fn seg_array_wildcard_matches(pattern: &str, path: &str) -> bool {
    let Some(prefix) = pattern.strip_suffix("[*]") else {
        return false;
    };
    if !path.starts_with(prefix) {
        return false;
    }
    let rest = &path[prefix.len()..];
    rest.starts_with('[')
        && rest.ends_with(']')
        && rest[1..rest.len() - 1].chars().all(|c| c.is_ascii_digit())
}

/// Collect all `TaintRuleId`s that should be skipped for a specific tool +
/// argument path according to the server's `McpTaintPolicy`.
///
/// Returns an empty set when `policy` is `None` or the tool/path have no
/// matching exemption entries — i.e. all rules apply.
fn resolve_skip_rules(
    policy: Option<&McpTaintPolicy>,
    tool_name: &str,
    json_path: &str,
) -> std::collections::HashSet<TaintRuleId> {
    let mut skip = std::collections::HashSet::new();
    let Some(policy) = policy else {
        return skip;
    };
    let Some(tool_policy) = policy.tools.get(tool_name) else {
        return skip;
    };
    for (pattern, path_policy) in &tool_policy.paths {
        if jsonpath_matches(pattern, json_path) {
            for rule in &path_policy.skip_rules {
                skip.insert(rule.clone());
            }
        }
    }
    skip
}

/// Per-process dedup set of rule-set names we've already warned about.
/// Hit by [`lookup_rule_set_action`] when an `McpTaintToolPolicy.rule_sets`
/// entry doesn't match any registered `[[taint_rules]]` set — the first
/// scan that observes a missing name logs a WARN, all subsequent scans
/// stay silent so a noisy tool doesn't flood logs.
static UNKNOWN_RULE_SET_WARNED: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashSet<String>>,
> = std::sync::OnceLock::new();

fn lock_unknown_rule_set_warnings(
    cell: &std::sync::Mutex<std::collections::HashSet<String>>,
) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
    match cell.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            warn!(
                target: "librefang_runtime_mcp::taint",
                "unknown taint rule-set warning cache lock poisoned; recovering inner state"
            );
            let guard = poisoned.into_inner();
            cell.clear_poison();
            guard
        }
    }
}

fn warn_unknown_rule_set_once(set_name: &str, tool_name: &str) {
    let cell = UNKNOWN_RULE_SET_WARNED
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    let mut warned = lock_unknown_rule_set_warnings(cell);
    if warned.insert(set_name.to_string()) {
        warn!(
            target: "librefang_runtime_mcp::taint",
            rule_set = %set_name,
            tool = %tool_name,
            "MCP taint policy references unknown rule_set name — check \
             `[[taint_rules]]` in config.toml for typos. The reference is \
             a silent no-op until the name is registered. This warning is \
             emitted once per process per missing name."
        );
    }
}

/// Look up the [`McpTaintRuleSetAction`] (and rule set name) for a rule fired
/// during scanning. Returns the *most permissive* action across all rule sets
/// referenced by `tool_name` that contain `rule`, in order: `Log` > `Warn` >
/// `Block`. `Block` is the implicit baseline and is returned only when an
/// explicit `block`-action set names the rule (so callers can still surface
/// the rule-set name in tracing if they want).
///
/// Returns `None` when no referenced rule set covers the rule, in which case
/// the caller should block (default scanner behaviour).
///
/// Names listed in `tool_policy.rule_sets` that don't match any registered
/// `[[taint_rules]]` set are skipped (treated as no-op) but trigger a
/// one-shot WARN via [`warn_unknown_rule_set_once`] so operator typos
/// don't sit silent in production.
fn lookup_rule_set_action<'a>(
    policy: Option<&McpTaintPolicy>,
    tool_name: &str,
    rule: &TaintRuleId,
    registry: &'a [NamedTaintRuleSet],
) -> Option<(McpTaintRuleSetAction, &'a str)> {
    let tool_policy = policy?.tools.get(tool_name)?;
    if tool_policy.rule_sets.is_empty() || registry.is_empty() {
        return None;
    }
    let mut best: Option<(McpTaintRuleSetAction, &str)> = None;
    for set_name in &tool_policy.rule_sets {
        let Some(set) = registry.iter().find(|s| &s.name == set_name) else {
            warn_unknown_rule_set_once(set_name, tool_name);
            continue;
        };
        if !set.rules.contains(rule) {
            continue;
        }
        let candidate = (set.action, set.name.as_str());
        best = Some(match best {
            None => candidate,
            Some(prev) => {
                if action_priority(set.action) > action_priority(prev.0) {
                    candidate
                } else {
                    prev
                }
            }
        });
    }
    best
}

/// Higher value = more permissive (further from `block`). Used to merge
/// rule-set actions when a tool references multiple sets that cover the
/// same rule.
fn action_priority(a: McpTaintRuleSetAction) -> u8 {
    match a {
        McpTaintRuleSetAction::Block => 0,
        McpTaintRuleSetAction::Warn => 1,
        McpTaintRuleSetAction::Log => 2,
    }
}

/// What the scanner should do when a (non-skipped) rule fires at a path.
///
/// Rule-set downgrades (`warn` / `log`) win first, then the tool-level
/// [`McpTaintToolAction`] decides between a hard block (`scan`), a one-shot
/// human approval (`ask`), and allowing the call (`skip`, which is normally
/// handled at the scan entry point and is only `Allow` here as a defensive
/// fallback).
enum TaintDisposition {
    Block,
    Ask,
    Allow,
}

/// Resolve the disposition for a single fired rule, emitting the matching
/// tracing event for rule-set downgrades.
fn resolve_taint_disposition(
    policy: Option<&McpTaintPolicy>,
    tool_name: &str,
    rule: &TaintRuleId,
    json_path: &str,
    registry: &[NamedTaintRuleSet],
) -> TaintDisposition {
    if let Some((action, set_name)) = lookup_rule_set_action(policy, tool_name, rule, registry) {
        return match action {
            McpTaintRuleSetAction::Block => TaintDisposition::Block,
            McpTaintRuleSetAction::Warn => {
                warn!(
                    target: "librefang_runtime_mcp::taint",
                    rule = ?rule,
                    rule_set = %set_name,
                    tool = %tool_name,
                    path = %json_path,
                    "MCP taint rule fired but downgraded by rule_set (action=warn)"
                );
                TaintDisposition::Allow
            }
            McpTaintRuleSetAction::Log => {
                info!(
                    target: "librefang_runtime_mcp::taint",
                    rule = ?rule,
                    rule_set = %set_name,
                    tool = %tool_name,
                    path = %json_path,
                    "MCP taint rule fired and audited by rule_set (action=log)"
                );
                TaintDisposition::Allow
            }
        };
    }
    let tool_action = policy
        .and_then(|p| p.tools.get(tool_name))
        .map(|t| t.default)
        .unwrap_or(McpTaintToolAction::Scan);
    match tool_action {
        McpTaintToolAction::Scan => TaintDisposition::Block,
        McpTaintToolAction::Ask => TaintDisposition::Ask,
        McpTaintToolAction::Skip => TaintDisposition::Allow,
    }
}

/// A single taint-scan outcome.
///
/// `Block` carries the redacted violation message (current behaviour under
/// `scan`); `NeedsApproval` carries the secret-free
/// [`librefang_types::taint::TaintEgressRequest`] that the dispatch layer
/// routes to the approval queue.
enum TaintScanHit {
    Block(String),
    NeedsApproval(librefang_types::taint::TaintEgressRequest),
}

/// Build a secret-free taint-egress approval request for a fired rule.
#[allow(clippy::too_many_arguments)]
fn taint_egress_request(
    tool_name: &str,
    json_path: &str,
    rule: TaintRuleId,
    redacted_snippet: String,
    args_sha256: &str,
    violation: String,
) -> librefang_types::taint::TaintEgressRequest {
    librefang_types::taint::TaintEgressRequest {
        tool_name: tool_name.to_string(),
        json_path: json_path.to_string(),
        rule_id: rule,
        redacted_snippet,
        args_sha256: args_sha256.to_string(),
        violation,
    }
}

/// Reduce an offending value to a length-only redaction so the approval
/// prompt (and everything downstream of it) never echoes the secret.
fn redact_taint_value(v: &str) -> String {
    format!("•••• ({} chars)", v.chars().count())
}

// ── Taint scanner ──────────────────────────────────────────────────────────

/// Walk every string leaf in a JSON argument tree and check it against
/// `TaintSink::mcp_tool_call`.  Returns a *redacted* rule description
/// (JSON path + rule name) if any leaf trips the denylist, `None` otherwise.
///
/// When `taint_policy` and `tool_name` are supplied, per-path skip rules
/// from the policy are applied before calling the underlying detector.
/// Named rule sets in `rule_set_registry` referenced by the tool's policy
/// can downgrade `Block` to `Warn` / `Log` — when a downgrade applies, the
/// rule fires only as a tracing event and the call is allowed through.
///
/// If the tool's policy has `default = Skip`, scanning is bypassed
/// entirely for this tool — see [`scan_mcp_arguments_for_taint_with_policy`].
///
/// IMPORTANT: the returned string must NOT contain the offending payload.
/// It flows back to the LLM as an error and is emitted to logs — echoing
/// the secret we just blocked would defeat the filter. Only the JSON path
/// of the offending leaf is surfaced.
///
/// Non-string leaves (numbers, bools, null) are skipped.
///
/// Recursion is hard-capped at [`MCP_TAINT_SCAN_MAX_DEPTH`].
#[cfg(test)]
fn scan_mcp_arguments_for_taint(value: &serde_json::Value) -> Option<String> {
    scan_mcp_arguments_for_taint_with_policy(value, None, &[], "", true)
}

/// Thin `Option<String>` wrapper over [`scan_mcp_arguments_for_taint_outcome`],
/// kept for the inline test suite which asserts on the redacted block message.
#[cfg(test)]
fn scan_mcp_arguments_for_taint_with_policy(
    value: &serde_json::Value,
    taint_policy: Option<&McpTaintPolicy>,
    rule_set_registry: &[NamedTaintRuleSet],
    tool_name: &str,
    // `false` disables the value-content heuristic only; sensitive-key-name
    // blocking always runs (the documented `taint_scanning` contract).
    content_scanning: bool,
) -> Option<String> {
    match scan_mcp_arguments_for_taint_outcome(
        value,
        taint_policy,
        rule_set_registry,
        tool_name,
        content_scanning,
    ) {
        Some(TaintScanHit::Block(msg)) => Some(msg),
        Some(TaintScanHit::NeedsApproval(_)) | None => None,
    }
}

/// Like [`scan_mcp_arguments_for_taint_with_policy`] but returns the full
/// outcome, distinguishing a hard block from a one-shot approval request.
fn scan_mcp_arguments_for_taint_outcome(
    value: &serde_json::Value,
    taint_policy: Option<&McpTaintPolicy>,
    rule_set_registry: &[NamedTaintRuleSet],
    tool_name: &str,
    content_scanning: bool,
) -> Option<TaintScanHit> {
    // Tool-level kill switch: `default = "skip"` bypasses scanning for the
    // entire tool, including sensitive object-key blocking. This is the
    // single-line equivalent of disabling scanning on noisy tools.
    if let Some(policy) = taint_policy {
        if let Some(tool_policy) = policy.tools.get(tool_name) {
            if tool_policy.default == McpTaintToolAction::Skip {
                debug!(
                    target: "librefang_runtime_mcp::taint",
                    tool = %tool_name,
                    "MCP taint scanning bypassed: tool policy default=skip"
                );
                return None;
            }
        }
    }
    let sink = TaintSink::mcp_tool_call();
    // Bind any `ask` approval to the exact serialized arguments, once.
    let args_sha256 = librefang_types::taint::sha256_json(value);
    walk_taint(
        value,
        &sink,
        "$",
        "$",
        0,
        taint_policy,
        rule_set_registry,
        tool_name,
        content_scanning,
        &args_sha256,
    )
}

// Threads scan context (policy / rule sets / tool name / content-scan flag /
// args hash) plus the recursion cursor; the extra flags push it past clippy's
// arg threshold, which is not worth a context-struct refactor.
#[allow(clippy::too_many_arguments)]
fn walk_taint(
    v: &serde_json::Value,
    sink: &TaintSink,
    path: &str,
    // Same traversal path with secret-looking key segments redacted, used for
    // any user-facing text (violation message, approval request). Policy
    // matching and skip-rule resolution still use the real `path`.
    display_path: &str,
    depth: usize,
    policy: Option<&McpTaintPolicy>,
    rule_set_registry: &[NamedTaintRuleSet],
    tool_name: &str,
    // When false (`taint_scanning = false`), the value-content heuristic is
    // skipped, but the always-on sensitive-key-name blocking still runs — see
    // the contract documented on `McpServerConfig::taint_scanning`.
    content_scanning: bool,
    // Hex SHA-256 of the full serialized arguments, attached to any `ask`
    // request so the approval is bound to the exact bytes.
    args_sha256: &str,
) -> Option<TaintScanHit> {
    if depth > MCP_TAINT_SCAN_MAX_DEPTH {
        return Some(TaintScanHit::Block(format!(
            "taint violation: MCP argument tree exceeds max depth {} at '{}'",
            MCP_TAINT_SCAN_MAX_DEPTH, display_path
        )));
    }

    let skip = resolve_skip_rules(policy, tool_name, path);

    match v {
        serde_json::Value::String(s) => {
            // Discard the underlying violation string entirely — it may be
            // derived from the payload — and report only the JSON path.
            //
            // `block` must outrank `ask`. Within this leaf we examine EVERY
            // fired rule: if any resolves to `block` we return it immediately,
            // otherwise we remember the first `ask`. Across leaves the parent
            // merges with [`merge_taint_hit`], so an `ask` leaf can never mask
            // a `block` leaf that is visited later — that would silently
            // downgrade a rule_set hard-block (e.g. a PII rule) to a prompt.
            //
            // This value-content heuristic is the part disabled by
            // `taint_scanning = false`; the sensitive-key-name check in the
            // Object branch below stays active regardless.
            if !content_scanning {
                return None;
            }
            let mut ask: Option<librefang_types::taint::TaintEgressRequest> = None;
            for rule in detect_outbound_text_violation_rules_with_skip(s, sink, &skip) {
                let msg = format!(
                    "taint violation: sensitive value in MCP argument '{}' (blocked by sink '{}')",
                    display_path, sink.name
                );
                match resolve_taint_disposition(policy, tool_name, &rule, path, rule_set_registry) {
                    TaintDisposition::Block => {
                        warn!(target: "librefang_runtime_mcp::taint", tool = %tool_name, rule = ?rule, path = %display_path, disposition = "block", "MCP taint rule hit");
                        return Some(TaintScanHit::Block(msg));
                    }
                    TaintDisposition::Ask => {
                        if ask.is_none() {
                            info!(target: "librefang_runtime_mcp::taint", tool = %tool_name, rule = ?rule, path = %display_path, disposition = "ask", "MCP taint rule hit");
                            ask = Some(taint_egress_request(
                                tool_name,
                                display_path,
                                rule,
                                redact_taint_value(s),
                                args_sha256,
                                msg,
                            ));
                        }
                    }
                    TaintDisposition::Allow => {}
                }
            }
            ask.map(TaintScanHit::NeedsApproval)
        }
        serde_json::Value::Array(items) => {
            let mut acc: Option<TaintScanHit> = None;
            for (i, item) in items.iter().enumerate() {
                let child = format!("{path}[{i}]");
                let display_child = format!("{display_path}[{i}]");
                acc = merge_taint_hit(
                    acc,
                    walk_taint(
                        item,
                        sink,
                        &child,
                        &display_child,
                        depth + 1,
                        policy,
                        rule_set_registry,
                        tool_name,
                        content_scanning,
                        args_sha256,
                    ),
                );
                // `Block` is the strongest outcome; nothing later can outrank it.
                if matches!(acc, Some(TaintScanHit::Block(_))) {
                    return acc;
                }
            }
            acc
        }
        serde_json::Value::Object(obj) => {
            let mut acc: Option<TaintScanHit> = None;
            for (k, val) in obj {
                let child = format!("{path}.{k}");
                let display_child = format!("{display_path}.{}", display_key(k));
                // SensitiveKeyName is a property of the key's own path (child),
                // not the parent path, so resolve skip rules against `child`.
                let child_skip = resolve_skip_rules(policy, tool_name, &child);
                // Credential-shaped object key with a non-empty string value
                // is an unambiguous outbound credential, regardless of the
                // value shape (e.g. `"Authorization": "Bearer sk-…"` has
                // whitespace and wouldn't trip the text heuristic alone).
                if is_sensitive_key_name(k) && !child_skip.contains(&TaintRuleId::SensitiveKeyName)
                {
                    if let serde_json::Value::String(s) = val {
                        if !s.trim().is_empty() {
                            let msg = format!(
                                "taint violation: sensitive MCP argument key at '{}' (blocked by sink '{}')",
                                display_child, sink.name
                            );
                            let key_hit = match resolve_taint_disposition(
                                policy,
                                tool_name,
                                &TaintRuleId::SensitiveKeyName,
                                &child,
                                rule_set_registry,
                            ) {
                                TaintDisposition::Block => {
                                    warn!(target: "librefang_runtime_mcp::taint", tool = %tool_name, rule = ?TaintRuleId::SensitiveKeyName, path = %display_child, disposition = "block", "MCP taint rule hit");
                                    Some(TaintScanHit::Block(msg))
                                }
                                TaintDisposition::Ask => {
                                    info!(target: "librefang_runtime_mcp::taint", tool = %tool_name, rule = ?TaintRuleId::SensitiveKeyName, path = %display_child, disposition = "ask", "MCP taint rule hit");
                                    Some(TaintScanHit::NeedsApproval(taint_egress_request(
                                        tool_name,
                                        &display_child,
                                        TaintRuleId::SensitiveKeyName,
                                        redact_taint_value(s),
                                        args_sha256,
                                        msg,
                                    )))
                                }
                                TaintDisposition::Allow => None,
                            };
                            acc = merge_taint_hit(acc, key_hit);
                            if matches!(acc, Some(TaintScanHit::Block(_))) {
                                return acc;
                            }
                        }
                    }
                }
                acc = merge_taint_hit(
                    acc,
                    walk_taint(
                        val,
                        sink,
                        &child,
                        &display_child,
                        depth + 1,
                        policy,
                        rule_set_registry,
                        tool_name,
                        content_scanning,
                        args_sha256,
                    ),
                );
                if matches!(acc, Some(TaintScanHit::Block(_))) {
                    return acc;
                }
            }
            acc
        }
        _ => None,
    }
}

/// Redact an object key for a user-facing JSON path.
///
/// Traversal and policy matching use the real key; only the path shown in the
/// violation message / approval request is redacted, because a model can put a
/// credential in a *key* (e.g. `{"sk-...": "password=..."}`) and that key
/// would otherwise reach the audit trail and the approval notification.
///
/// The rule is cheap and **redact-on-doubt**, with one exception:
///
/// - A well-known credential *key name* (`authorization`, `api-key`, …) is a
///   fixed dictionary entry and is always shown — it names the field the
///   violation is about, and hiding it makes the block message unresolvable
///   for both the model and the operator.
/// - Otherwise a key is shown only when it is a plain identifier — ASCII,
///   starting with a letter or `_`, then letters/digits/`_`, at most 64 bytes —
///   and does not look like a credential: no well-known prefix (`sk-`, `ghp_`,
///   `AKIA`, …) and not an opaque-token shape (`>= 32` mixed alnum, non-hex).
///   Everything else — punctuation, a hyphen, whitespace, non-ASCII, a UUID —
///   becomes `••••`.
///
/// This hides a few legitimate hyphen/UUID keys, but the displayed path is for
/// a human decision — not a `skip_rules` pattern, which always matches on the
/// real path.
pub fn display_key(k: &str) -> String {
    if is_sensitive_key_name(k) {
        return k.to_string();
    }
    let mut chars = k.chars();
    let plain = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && k.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    let well_known_prefix = k.starts_with("sk-")
        || k.starts_with("ghp_")
        || k.starts_with("github_pat_")
        || k.starts_with("xoxp-")
        || k.starts_with("xoxb-")
        || k.starts_with("AKIA")
        || k.starts_with("AIza");
    let opaque_shape = k.len() >= 32
        && k.chars().any(|c| c.is_ascii_alphabetic())
        && k.chars().any(|c| c.is_ascii_digit())
        && !k.chars().all(|c| c.is_ascii_hexdigit());
    if plain && !well_known_prefix && !opaque_shape {
        k.to_string()
    } else {
        "••••".to_string()
    }
}

/// Combine two scan outcomes, keeping the stronger one: `Block` outranks
/// `Ask`, which outranks `None`. Used by [`walk_taint`] so a hard block found
/// in one part of the argument tree is never downgraded by an `ask` found in
/// another part.
fn merge_taint_hit(a: Option<TaintScanHit>, b: Option<TaintScanHit>) -> Option<TaintScanHit> {
    match (a, b) {
        (Some(TaintScanHit::Block(m)), _) => Some(TaintScanHit::Block(m)),
        (_, Some(TaintScanHit::Block(m))) => Some(TaintScanHit::Block(m)),
        (Some(TaintScanHit::NeedsApproval(r)), _) => Some(TaintScanHit::NeedsApproval(r)),
        (_, Some(TaintScanHit::NeedsApproval(r))) => Some(TaintScanHit::NeedsApproval(r)),
        (None, None) => None,
    }
}

// ---------------------------------------------------------------------------
// Configuration types
// ---------------------------------------------------------------------------

/// Shared, atomically-swappable handle to the kernel's named taint rule sets.
///
/// One [`ArcSwap`] per kernel; cloned (via the outer [`Arc`]) into every
/// connected [`McpServerConfig`]. The kernel updates by calling
/// `handle.store(Arc::new(new_rules))`; readers take a `.load()` snapshot at
/// scan time which stays stable for the duration of that scan.
pub type TaintRuleSetsHandle = std::sync::Arc<ArcSwap<Vec<NamedTaintRuleSet>>>;

/// Construct an empty rule-set handle. Used as the [`serde::Deserialize`]
/// default for [`McpServerConfig::taint_rule_sets`] (the field is `serde(skip)`)
/// and as the canonical "no rule sets configured" value for tests and
/// stand-alone callers that don't go through the kernel.
pub fn empty_taint_rule_sets_handle() -> TaintRuleSetsHandle {
    std::sync::Arc::new(ArcSwap::from_pointee(Vec::new()))
}

/// Construct a rule-set handle from a static, never-changing list.
/// Useful for tests and callers that don't need hot-reload semantics.
pub fn static_taint_rule_sets_handle(rules: Vec<NamedTaintRuleSet>) -> TaintRuleSetsHandle {
    std::sync::Arc::new(ArcSwap::from_pointee(rules))
}

fn default_taint_rule_sets_handle() -> TaintRuleSetsHandle {
    empty_taint_rule_sets_handle()
}

/// Configuration for an MCP server connection.
#[derive(Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Display name for this server (used in tool namespacing).
    pub name: String,
    /// Transport configuration.
    pub transport: McpTransport,
    /// Request timeout in seconds (default: 60).
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// Environment variables for the subprocess.
    ///
    /// Each entry should be `"KEY=VALUE"`. The subprocess does NOT inherit the
    /// parent environment — only these declared variables (plus essential system
    /// vars like PATH/HOME) are passed through.
    ///
    /// Legacy format `"KEY"` (name only, no value) will look up the value from
    /// the parent environment and pass it through.
    #[serde(default)]
    pub env: Vec<String>,
    /// Extra HTTP headers to send with every SSE / Streamable-HTTP request.
    /// Each entry is `"Header-Name: value"`.  Useful for authentication
    /// (`Authorization: Bearer <token>`), API keys (`X-Api-Key: ...`),
    /// or any custom headers required by a remote MCP server.
    #[serde(default)]
    pub headers: Vec<String>,
    /// Optional OAuth provider for automatic authentication.
    #[serde(skip)]
    pub oauth_provider: Option<std::sync::Arc<dyn crate::mcp_oauth::McpOAuthProvider>>,
    /// Optional OAuth config from config.toml (discovery fallback).
    #[serde(default)]
    pub oauth_config: Option<librefang_types::config::McpOAuthConfig>,
    /// Enable outbound taint scanning for this MCP server (default: true).
    ///
    /// When `false`, the credential/PII heuristic is skipped for arguments
    /// sent to this server. This is an escape hatch for trusted local servers
    /// (browser automation, database adapters, …) whose tool results contain
    /// opaque session handles that would otherwise trip the credential heuristic.
    ///
    /// Key-name blocking (`Authorization`, `secret`, …) remains active even
    /// when this is `false` — only the content-based heuristic is disabled.
    #[serde(default = "default_taint_scanning")]
    pub taint_scanning: bool,
    /// Fine-grained per-tool, per-path taint exemptions.
    ///
    /// When set, individual taint rules can be disabled for specific argument
    /// paths in specific tools rather than disabling scanning entirely.
    /// Ignored when `taint_scanning = false`.
    #[serde(default)]
    pub taint_policy: Option<McpTaintPolicy>,
    /// Live handle to the kernel's named taint rule sets, used by the
    /// scanner to downgrade `Block` to `Warn` / `Log` for rules covered by
    /// sets referenced from this server's [`McpTaintPolicy::tools`] entries.
    ///
    /// **Hot-reload contract:** the kernel owns a single
    /// [`ArcSwap`] for the workspace and clones the same outer [`Arc`] into
    /// every connected server. When `[[taint_rules]]` is edited and config
    /// is reloaded, the kernel calls `.store(Arc::new(new_rules))` on the
    /// shared swap; the next [`McpConnection::call`] picks up the new
    /// rules without restarting the server. A `.load()` taken at the start
    /// of a single scan stays stable for the entire argument-tree walk —
    /// rules cannot change underneath an in-flight tool call.
    ///
    /// `#[serde(skip)]`: the swap is constructed at runtime, never
    /// serialised. Deserialised callers default to an empty registry —
    /// scanner behaviour is identical to setting `[[taint_rules]] = []`.
    #[serde(skip, default = "default_taint_rule_sets_handle")]
    pub taint_rule_sets: TaintRuleSetsHandle,
    /// Root directories advertised to this MCP server via the MCP Roots capability.
    ///
    /// Each entry is an absolute path (e.g. `/home/user/project`).  librefang
    /// converts these to `file://` URIs and declares `roots` in the client
    /// capabilities during the MCP `initialize` handshake. Servers that support
    /// Roots use this list to scope their file-system operations rather than
    /// falling back to their own hard-coded allowed-directories list.
    ///
    /// This field is populated at runtime by the kernel (home dir + agent
    /// workspaces dir) and is never serialised to / deserialised from config.
    #[serde(skip)]
    pub roots: Vec<String>,
}

impl std::fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServerConfig")
            .field("name", &self.name)
            .field("transport", &self.transport)
            .field("timeout_secs", &self.timeout_secs)
            .field("env", &self.env)
            .field("headers", &self.headers)
            .field(
                "oauth_provider",
                &self.oauth_provider.as_ref().map(|_| "..."),
            )
            .field("oauth_config", &self.oauth_config)
            .field("taint_scanning", &self.taint_scanning)
            .field("taint_policy", &self.taint_policy)
            .field("roots", &self.roots)
            .finish()
    }
}

impl Clone for McpServerConfig {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            transport: self.transport.clone(),
            timeout_secs: self.timeout_secs,
            env: self.env.clone(),
            headers: self.headers.clone(),
            oauth_provider: self.oauth_provider.clone(),
            oauth_config: self.oauth_config.clone(),
            taint_scanning: self.taint_scanning,
            taint_policy: self.taint_policy.clone(),
            taint_rule_sets: self.taint_rule_sets.clone(),
            roots: self.roots.clone(),
        }
    }
}

fn default_timeout() -> u64 {
    60
}

fn default_taint_scanning() -> bool {
    true
}

/// Transport type for MCP server connections.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransport {
    /// Subprocess with MCP protocol over stdin/stdout (via rmcp SDK).
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
    },
    /// HTTP Server-Sent Events (JSON-RPC over HTTP POST).
    Sse { url: String },
    /// Streamable HTTP transport (MCP 2025-03-26+).
    /// Single endpoint, client sends Accept: application/json, text/event-stream.
    /// Supports Mcp-Session-Id for session management.
    Http { url: String },
    /// Built-in compatibility adapter for plain HTTP/JSON backends.
    HttpCompat {
        base_url: String,
        #[serde(default)]
        headers: Vec<HttpCompatHeaderConfig>,
        #[serde(default)]
        tools: Vec<HttpCompatToolConfig>,
    },
}

// ---------------------------------------------------------------------------
// Connection types
// ---------------------------------------------------------------------------

/// Dynamic rmcp client type (type-erased for heterogeneous storage).
type DynRmcpClient = rmcp::service::RunningService<
    rmcp::service::RoleClient,
    Box<dyn rmcp::service::DynService<rmcp::service::RoleClient>>,
>;

/// Classify an rmcp [`ServiceError`](rmcp::service::ServiceError) as an application- or transport-level failure (#7963).
///
/// Structural, not textual: every variant rmcp 3.1 defines is matched explicitly.
/// The rule is the one in [`crate::call_error`] — the server answering with a JSON-RPC error is an application failure, everything else means no usable response arrived.
///
/// `ServiceError` is `#[non_exhaustive]`, so a wildcard arm is unavoidable; it resolves to `Application`, the direction that never tears down a healthy server on an error variant this code has not seen before.
pub fn classify_service_error(err: &rmcp::service::ServiceError) -> McpErrorKind {
    use rmcp::service::ServiceError;
    match err {
        // The server replied, and its reply was a well-formed JSON-RPC error: bad arguments, unknown tool, upstream 404.
        // The transport carried it fine, so reconnecting would drop a working server.
        ServiceError::McpError(_) => McpErrorKind::Application,

        // The peer kept asking for more input past the round cap.
        // Every one of those rounds was a successful round trip, so this is the server's behaviour, not a broken pipe.
        // (Unreachable via `call_tool_once`, which drives no follow-up rounds — matched for completeness.)
        ServiceError::InputRequiredRoundsExceeded { .. } => McpErrorKind::Application,

        // Nothing usable came back.
        // `TransportSend` / `TransportClosed` are the dead stdio pipe in #7963; `Timeout` is rmcp's own request deadline; `UnexpectedResponse` and `SubscriptionLagged` mean the stream is out of sync with the requests we issued.
        ServiceError::TransportSend(_)
        | ServiceError::TransportClosed
        | ServiceError::Timeout { .. }
        | ServiceError::UnexpectedResponse
        | ServiceError::SubscriptionLagged { .. } => McpErrorKind::Transport,

        // A cancelled request.
        // In the client role rmcp produces this variant in exactly one place — rmcp 3.1.4 `src/service.rs:1607`, where the *peer* sent a `notifications/cancelled` naming our request id.
        // The server is alive and talking; it chose to abandon this one call, which the MCP spec lets it do for its own reasons (overload, its own deadline).
        // That is the server's answer, not a broken pipe, so it belongs on the application side: a transport that has actually died surfaces as `TransportSend` / `TransportClosed` / `Timeout` instead, and tearing down a server that merely cancels would kill a healthy process along with the state it holds.
        // LibreFang itself never issues MCP cancellations for tool calls — it bounds them with `tokio::time::timeout`, which drops the future instead — so the other producer (a cancellation *we* sent) cannot reach this code.
        ServiceError::Cancelled { .. } => McpErrorKind::Application,

        // A variant added by a later rmcp release.
        // Treated as an application error so an unrecognised failure cannot cause reconnect churn; if a transport-level variant lands here, classify it above.
        _ => McpErrorKind::Application,
    }
}

/// MCP client handler that declares the `roots` capability and responds to
/// `roots/list` requests with a pre-configured list of root directories.
#[allow(deprecated)]
struct RootsClientHandler {
    client_info: rmcp::model::ClientInfo,
    roots: Arc<Vec<rmcp::model::Root>>,
}

#[allow(deprecated)]
impl RootsClientHandler {
    fn new(roots: Vec<String>) -> Self {
        let mcp_roots: Vec<rmcp::model::Root> = roots
            .iter()
            .map(|path| {
                // Use the `url` crate to build a well-formed file URI so that
                // reserved characters (spaces, #, %) are percent-encoded and
                // the Windows drive-letter triple-slash form is handled
                // correctly.  Fall back to the raw string if the path is
                // already a URI or cannot be parsed as a filesystem path.
                let uri = if path.starts_with("file://") {
                    path.clone()
                } else {
                    url::Url::from_file_path(path)
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| {
                            // Url::from_file_path requires an absolute path;
                            // for relative or exotic paths fall back gracefully.
                            let forward = path.replace('\\', "/");
                            if forward.starts_with('/') {
                                format!("file://{forward}")
                            } else {
                                format!("file:///{forward}")
                            }
                        })
                };
                let name = std::path::Path::new(path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string());
                let mut root = rmcp::model::Root::new(uri);
                if let Some(n) = name {
                    root = root.with_name(n);
                }
                root
            })
            .collect();

        let mut capabilities = rmcp::model::ClientCapabilities::default();
        capabilities.roots = Some(rmcp::model::RootsCapabilities::default());

        let client_info = rmcp::model::ClientInfo::new(
            capabilities,
            rmcp::model::Implementation::new("librefang", env!("CARGO_PKG_VERSION")),
        );

        Self {
            client_info,
            roots: Arc::new(mcp_roots),
        }
    }
}

#[allow(deprecated)]
impl rmcp::ClientHandler for RootsClientHandler {
    fn get_info(&self) -> rmcp::model::ClientInfo {
        self.client_info.clone()
    }

    fn list_roots(
        &self,
        _context: rmcp::service::RequestContext<rmcp::service::RoleClient>,
    ) -> impl std::future::Future<
        Output = Result<rmcp::model::ListRootsResult, rmcp::model::ErrorData>,
    > + Send
           + '_ {
        let roots = Arc::clone(&self.roots);
        async move { Ok(rmcp::model::ListRootsResult::new((*roots).clone())) }
    }
}

/// An active connection to an MCP server.
pub struct McpConnection {
    /// Configuration for this connection.
    config: McpServerConfig,
    /// Tools discovered from the server via tools/list.
    tools: Vec<ToolDefinition>,
    /// Map from namespaced tool name → original tool name from the server.
    original_names: HashMap<String, String>,
    /// Transport-specific connection state.
    inner: McpInner,
    /// Current OAuth authentication state for this connection.
    auth_state: crate::mcp_oauth::McpAuthState,
    /// Raw names of the synthetic resource tools this connection registered
    /// (`list_resources` / `read_resource`), so `call_tool_with_caller` can
    /// intercept them and route to the `resources/*` methods instead of a
    /// `tools/call` — without shadowing a real server tool of the same name
    /// (#6501).
    resource_ops: std::collections::HashSet<String>,
    /// Whether the server advertised the `resources` capability at handshake.
    /// For the Rmcp path this is read live from `peer_info()`; for the
    /// hand-rolled SSE path it is captured from the `initialize` response
    /// (there is no stored capability object otherwise). Gates resource-tool
    /// registration (#6501).
    server_advertises_resources: bool,
    /// Where transport-level tool-call failures on this connection are reported so auto-reconnect can notice a server that wedged after a successful handshake (#7963).
    ///
    /// Attached by the kernel via [`with_health_reporter`](Self::with_health_reporter) — `connect` leaves it `None`, which is the correct value for stand-alone callers with no health monitor to report to. See [`crate::call_error::McpTransportHealthReporter`].
    health_reporter: Option<crate::call_error::SharedHealthReporter>,
}

/// Transport-specific connection handle.
enum McpInner {
    /// Stdio subprocess managed by the rmcp SDK.
    Rmcp(DynRmcpClient),
    /// HTTP POST with JSON-RPC (backward-compatible SSE transport).
    Sse {
        client: reqwest::Client,
        url: String,
        next_id: u64,
        /// Auth / custom headers applied to every SSE request: config-declared
        /// static headers plus a cached OAuth bearer token, mirroring the
        /// Streamable-HTTP path so SSE-transport servers are authenticated too.
        headers: reqwest::header::HeaderMap,
    },
    /// Built-in HTTP compatibility adapter.
    HttpCompat { client: reqwest::Client },
}

/// JSON-RPC 2.0 request (used by SSE transport only).
#[derive(Serialize)]
struct JsonRpcRequest {
    jsonrpc: &'static str,
    id: u64,
    method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<serde_json::Value>,
}

/// JSON-RPC 2.0 response (used by SSE transport only).
#[derive(Deserialize)]
struct JsonRpcResponse {
    #[allow(dead_code)]
    jsonrpc: String,
    #[allow(dead_code)]
    id: Option<u64>,
    result: Option<serde_json::Value>,
    error: Option<JsonRpcError>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[allow(dead_code)]
    pub data: Option<serde_json::Value>,
}

impl std::fmt::Display for JsonRpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JSON-RPC error {}: {}", self.code, self.message)
    }
}

// ---------------------------------------------------------------------------
// Bounded HTTP response reading (#3801)
// ---------------------------------------------------------------------------

/// Maximum response body size accepted from an MCP server (SSE or HttpCompat).
///
/// A malicious server that returns a gigabyte-sized response would otherwise
/// cause the daemon to OOM. We cap at 16 MiB, which is well above any sane
/// MCP response, and reject anything larger with an error.
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024; // 16 MiB

/// Read an HTTP response body up to [`MAX_RESPONSE_BYTES`].
///
/// Rejects based on `Content-Length` header first (fast path), then
/// **streams** the body chunk-by-chunk and aborts mid-read once the
/// running total would breach the cap.
///
/// The previous shape (`response.bytes().await` followed by a length
/// check) happily allocated up to ~16 MiB before rejecting — a server
/// omitting `Content-Length` (chunked transfer) forces that allocation
/// per request and creates memory pressure under concurrent abuse.
/// The audit of #3926 flagged this; fix is a streaming reader with a
/// running byte counter.
async fn read_response_bytes_capped(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    // Fast-path: reject via Content-Length before reading a single byte.
    if let Some(content_length) = response.content_length() {
        if content_length > MAX_RESPONSE_BYTES as u64 {
            return Err(format!(
                "MCP response Content-Length ({content_length}) exceeds \
                 the {MAX_RESPONSE_BYTES}-byte cap — response rejected"
            ));
        }
    }

    // Streaming-path: consume chunks via reqwest's `chunk()` async API
    // and bail out the moment the running total would breach the cap.
    // No 16 MiB buffering for chunked-transfer servers that omit
    // Content-Length.
    let mut buf: Vec<u8> = Vec::new();
    if let Some(hint) = response.content_length() {
        // Pre-allocate when Content-Length is honest; clamp to avoid a
        // malicious large hint forcing the allocation we're trying to
        // avoid.
        let cap_hint = hint.min(MAX_RESPONSE_BYTES as u64) as usize;
        buf.reserve(cap_hint);
    }
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if buf.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                    return Err(format!(
                        "MCP response body exceeds the {MAX_RESPONSE_BYTES}-byte cap \
                         (streamed {} + next chunk {}) — response aborted",
                        buf.len(),
                        chunk.len()
                    ));
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break, // end of body
            Err(e) => {
                return Err(format!("Failed to read response body: {e}"));
            }
        }
    }
    Ok(buf)
}

// ---------------------------------------------------------------------------
// Environment variable allowlist for subprocess sandboxing
// ---------------------------------------------------------------------------

/// System environment variables that are safe to pass to MCP subprocesses.
const SAFE_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "TMP",
    "TEMP",
    "XDG_RUNTIME_DIR",
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    // Windows essentials
    "SystemRoot",
    "SYSTEMROOT",
    "APPDATA",
    "LOCALAPPDATA",
    "HOMEDRIVE",
    "HOMEPATH",
    "USERPROFILE",
    "COMSPEC",
    "PATHEXT",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "CommonProgramFiles",
    // Node.js / npm (needed by most MCP servers)
    "NODE_PATH",
    "NPM_CONFIG_PREFIX",
    "NVM_DIR",
    "FNM_DIR",
    // Python (venvs, conda)
    "PYTHONPATH",
    "VIRTUAL_ENV",
    "CONDA_PREFIX",
    // Rust
    "CARGO_HOME",
    "RUSTUP_HOME",
    // Ruby
    "GEM_HOME",
    "GEM_PATH",
    // Go
    "GOPATH",
    "GOROOT",
];

// ---------------------------------------------------------------------------
// MCP resources primitive (#6501)
// ---------------------------------------------------------------------------

/// A resource advertised by an MCP server via `resources/list`, flattened to
/// the fields LibreFang surfaces.
///
/// Owned so callers and tests never depend on rmcp's `#[non_exhaustive]`
/// `Resource` type (which cannot be constructed with a struct literal outside
/// the rmcp crate).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResourceInfo {
    /// The resource URI (the handle passed back to `resources/read`).
    pub uri: String,
    /// Human-readable resource name.
    pub name: String,
    /// Optional description of what the resource contains.
    pub description: Option<String>,
    /// Optional MIME type (`text/markdown`, `application/json`, …).
    pub mime_type: Option<String>,
}

/// A resource template advertised via `resources/templates/list` — a URI
/// pattern (RFC 6570) the server can expand, rather than a concrete resource.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResourceTemplateInfo {
    /// The URI template (e.g. `file:///logs/{date}.log`).
    pub uri_template: String,
    /// Human-readable template name.
    pub name: String,
    /// Optional description of the templated resource family.
    pub description: Option<String>,
    /// Optional MIME type shared by resources the template expands to.
    pub mime_type: Option<String>,
}

/// Transport tag computed without holding a borrow into `self.inner`, so a
/// resource method can decide its dispatch arm and then reborrow `&mut self`
/// (for the SSE path, which takes `&mut self`) without tripping E0502.
#[derive(Clone, Copy, PartialEq, Eq)]
enum McpTransportKind {
    Rmcp,
    Sse,
    HttpCompat,
}

/// Format a `resource_link` tool-result block as a single first-class line,
/// instead of letting it collapse into opaque JSON (#6501).
fn format_resource_link(name: &str, uri: &str, mime: Option<&str>) -> String {
    match mime {
        Some(m) if !m.is_empty() => format!("[resource_link] {name} — {uri} ({m})"),
        _ => format!("[resource_link] {name} — {uri}"),
    }
}

/// Render one `ResourceContents` value to a string: text inline, binary blobs
/// elided (their base64 payload must never be inlined into an LLM prompt).
fn render_resource_contents(contents: &rmcp::model::ResourceContents) -> String {
    use rmcp::model::ResourceContents;
    match contents {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        ResourceContents::BlobResourceContents {
            blob, mime_type, ..
        } => {
            let mime = mime_type.as_deref().unwrap_or("application/octet-stream");
            format!(
                "[binary resource {mime}: {} base64 bytes elided]",
                blob.len()
            )
        }
        // `ResourceContents` is `#[non_exhaustive]`; an unknown future variant
        // contributes no text rather than failing the whole read.
        _ => String::new(),
    }
}

/// Render one rmcp tool-result content block to an output line, or `None` for a
/// block LibreFang does not surface as text.
///
/// Before #6501 the tool-call path only kept `as_text()` and JSON-stringified
/// everything else, so a `resource_link` (the 2025-06-18 escape hatch for
/// large/binary payloads) was flattened into an opaque JSON string. Now a
/// `resource_link` becomes a first-class line and an embedded resource
/// contributes its text (or a binary-elided note).
fn render_rmcp_content_block(item: &rmcp::model::ContentBlock) -> Option<String> {
    if let Some(text) = item.as_text() {
        return Some(text.text.clone());
    }
    if let Some(link) = item.as_resource_link() {
        return Some(format_resource_link(
            &link.name,
            &link.uri,
            link.mime_type.as_deref(),
        ));
    }
    if let Some(embedded) = item.as_resource() {
        return Some(render_resource_contents(&embedded.resource));
    }
    None
}

/// SSE-transport analogue of [`render_rmcp_content_block`], operating on the
/// raw JSON content item from a hand-rolled `tools/call` response.
fn render_json_content_block(item: &serde_json::Value) -> Option<String> {
    match item.get("type").and_then(|t| t.as_str()) {
        Some("text") => item
            .get("text")
            .and_then(|t| t.as_str())
            .map(|s| s.to_string()),
        Some("resource_link") => {
            let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let uri = item.get("uri").and_then(|u| u.as_str()).unwrap_or("");
            let mime = item.get("mimeType").and_then(|m| m.as_str());
            Some(format_resource_link(name, uri, mime))
        }
        Some("resource") => item.get("resource").map(render_json_resource_contents),
        _ => None,
    }
}

/// SSE-transport analogue of [`render_resource_contents`], operating on the raw
/// JSON `contents[]` / embedded-resource object.
fn render_json_resource_contents(res: &serde_json::Value) -> String {
    if let Some(text) = res.get("text").and_then(|t| t.as_str()) {
        text.to_string()
    } else if let Some(blob) = res.get("blob").and_then(|b| b.as_str()) {
        let mime = res
            .get("mimeType")
            .and_then(|m| m.as_str())
            .unwrap_or("application/octet-stream");
        format!(
            "[binary resource {mime}: {} base64 bytes elided]",
            blob.len()
        )
    } else {
        String::new()
    }
}

/// Parse an SSE `resources/list` result into sorted [`ResourceInfo`]s.
fn parse_sse_resource_list(resp: Option<serde_json::Value>) -> Vec<ResourceInfo> {
    let mut out = Vec::new();
    if let Some(arr) = resp
        .as_ref()
        .and_then(|v| v.get("resources"))
        .and_then(|r| r.as_array())
    {
        for r in arr {
            out.push(ResourceInfo {
                uri: r
                    .get("uri")
                    .and_then(|u| u.as_str())
                    .unwrap_or_default()
                    .to_string(),
                name: r
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or_default()
                    .to_string(),
                description: r
                    .get("description")
                    .and_then(|d| d.as_str())
                    .map(String::from),
                mime_type: r.get("mimeType").and_then(|m| m.as_str()).map(String::from),
            });
        }
    }
    // Deterministic order for prompt-cache stability (#3298).
    out.sort_by(|a, b| a.uri.cmp(&b.uri));
    out
}

/// Parse an SSE `resources/templates/list` result into sorted
/// [`ResourceTemplateInfo`]s.
fn parse_sse_resource_templates(resp: Option<serde_json::Value>) -> Vec<ResourceTemplateInfo> {
    let mut out = Vec::new();
    if let Some(arr) = resp
        .as_ref()
        .and_then(|v| v.get("resourceTemplates"))
        .and_then(|r| r.as_array())
    {
        for r in arr {
            out.push(ResourceTemplateInfo {
                uri_template: r
                    .get("uriTemplate")
                    .and_then(|u| u.as_str())
                    .unwrap_or_default()
                    .to_string(),
                name: r
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or_default()
                    .to_string(),
                description: r
                    .get("description")
                    .and_then(|d| d.as_str())
                    .map(String::from),
                mime_type: r.get("mimeType").and_then(|m| m.as_str()).map(String::from),
            });
        }
    }
    out.sort_by(|a, b| a.uri_template.cmp(&b.uri_template));
    out
}

/// Parse an SSE `resources/read` result's `contents[]` array into a joined
/// string (text inline, blobs elided).
fn parse_sse_read_resource(resp: Option<serde_json::Value>) -> String {
    resp.as_ref()
        .and_then(|v| v.get("contents"))
        .and_then(|c| c.as_array())
        .map(|arr| {
            arr.iter()
                .map(render_json_resource_contents)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// McpConnection implementation
// ---------------------------------------------------------------------------

/// Upper bound on the MCP `initialize` round-trip.
///
/// Without it a server that accepts the connection (or a child that starts) but never answers `initialize` hangs the connect forever, and with it every server connected after it in the same sequential loop.
/// It is twice the 60 s bound on the `tools/list` that follows because a stdio launcher such as `npx -y` or `uvx` fetches the package on a cold cache before the server can answer, and that download happens inside this window.
const MCP_INITIALIZE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

impl McpConnection {
    /// Connect to an MCP server, perform handshake, and discover tools.
    pub async fn connect(config: McpServerConfig) -> Result<Self, String> {
        let mut initial_auth_state: Option<crate::mcp_oauth::McpAuthState> = None;

        let roots = config.roots.clone();
        let (inner, discovered_tools) = match &config.transport {
            McpTransport::Stdio { command, args } => {
                Self::connect_stdio(command, args, &config.env, roots, MCP_INITIALIZE_TIMEOUT)
                    .await?
            }
            McpTransport::Sse { url } => {
                let headers = Self::resolve_header_templates(&config.headers, &config.env)?;
                Self::connect_sse(url, &headers, config.oauth_provider.as_ref()).await?
            }
            McpTransport::Http { url } => {
                let headers = Self::resolve_header_templates(&config.headers, &config.env)?;
                // Only advertise local filesystem roots to local servers.
                // Remote MCP servers (GitHub, Slack, …) don't operate on
                // the local filesystem and shouldn't receive host paths.
                let http_roots = if Self::is_local_url(url) {
                    roots
                } else {
                    vec![]
                };
                let (inner, tools, auth_state) = Self::connect_streamable_http(
                    url,
                    &headers,
                    config.oauth_provider.as_ref(),
                    config.oauth_config.as_ref(),
                    http_roots,
                )
                .await?;
                initial_auth_state = Some(auth_state);
                (inner, tools)
            }
            McpTransport::HttpCompat {
                base_url,
                headers,
                tools,
            } => {
                // HttpCompat is a static tool-declaration protocol; it does not
                // perform an MCP initialize handshake, so roots don't apply.
                Self::validate_http_compat_config(base_url, headers, tools)?;
                Self::connect_http_compat(base_url).await?
            }
        };

        let mut conn = Self {
            config,
            tools: Vec::new(),
            original_names: HashMap::new(),
            inner,
            auth_state: initial_auth_state.unwrap_or(crate::mcp_oauth::McpAuthState::NotRequired),
            resource_ops: std::collections::HashSet::new(),
            server_advertises_resources: false,
            health_reporter: None,
        };

        match discovered_tools {
            Some(tools) => {
                // Tools already discovered during connect (rmcp handles this)
                for tool in tools {
                    let description = tool.description.as_deref().unwrap_or("");
                    let mut input_schema =
                        serde_json::Value::Object(tool.input_schema.as_ref().clone());
                    // Preserve MCP `annotations` hints by translating them into
                    // a `metadata.tool_class` entry on the schema so the
                    // runtime tool classifier can pick safe parallel candidates.
                    let ann_value = tool
                        .annotations
                        .as_ref()
                        .and_then(|a| serde_json::to_value(a).ok());
                    inject_annotation_class(&mut input_schema, ann_value.as_ref());
                    conn.register_tool(&tool.name, description, input_schema);
                }
            }
            None => {
                // HttpCompat or SSE — discover tools the old way
                if let McpTransport::HttpCompat { tools, .. } = &conn.config.transport {
                    let declared_tools = tools.clone();
                    conn.register_http_compat_tools(&declared_tools);
                } else if let McpInner::Sse { .. } = &conn.inner {
                    // SSE is a unidirectional transport (client-initiated
                    // requests only). Do NOT declare roots capability — the
                    // server cannot send a roots/list request back over SSE.
                    conn.sse_initialize().await?;
                    conn.sse_discover_tools().await?;
                }
            }
        }

        // Surface the server's resources primitive (if any) as synthetic
        // read tools alongside the discovered tools (#6501).
        conn.discover_and_register_resources().await;

        info!(
            server = %conn.config.name,
            tools = conn.tools.len(),
            "MCP server connected"
        );

        Ok(conn)
    }

    // --- Stdio transport (rmcp SDK) ---

    async fn connect_stdio(
        command: &str,
        args: &[String],
        extra_env: &[String],
        roots: Vec<String>,
        init_timeout: std::time::Duration,
    ) -> Result<(McpInner, Option<Vec<rmcp::model::Tool>>), String> {
        use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
        use rmcp::ServiceExt;
        use std::process::Stdio;

        // Validate command path (no path traversal)
        if command.contains("..") {
            return Err("MCP command path contains '..': rejected".to_string());
        }

        // Block shell interpreters — MCP servers must use a specific runtime.
        const BLOCKED_SHELLS: &[&str] = &[
            "bash",
            "sh",
            "zsh",
            "fish",
            "csh",
            "tcsh",
            "ksh",
            "dash",
            "cmd",
            "cmd.exe",
            "powershell",
            "powershell.exe",
            "pwsh",
        ];
        let cmd_basename = std::path::Path::new(command)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(command);
        if BLOCKED_SHELLS
            .iter()
            .any(|&s| s.eq_ignore_ascii_case(cmd_basename))
        {
            return Err(format!(
                "MCP server command '{}' is a shell interpreter — use a specific runtime (npx, node, python) instead",
                command
            ));
        }

        // On Windows, npm/npx install as .cmd batch wrappers. Detect and adapt.
        let resolved_command: String = if cfg!(windows) {
            if command.ends_with(".cmd") || command.ends_with(".bat") {
                command.to_string()
            } else {
                let cmd_variant = format!("{command}.cmd");
                let has_cmd = std::env::var("PATH")
                    .unwrap_or_default()
                    .split(';')
                    .any(|dir| std::path::Path::new(dir).join(&cmd_variant).exists());
                if has_cmd {
                    cmd_variant
                } else {
                    command.to_string()
                }
            }
        } else {
            command.to_string()
        };

        // Build the allowlist for env-var expansion: safe system vars + the
        // operator-declared vars from this server's `env` config.  This
        // prevents templates from silently reading arbitrary daemon secrets
        // like ANTHROPIC_API_KEY that happen to be set in the environment
        // but were never declared in the MCP server config. (#3823)
        let mut expand_allowlist: std::collections::HashSet<String> =
            SAFE_ENV_VARS.iter().map(|s| s.to_string()).collect();
        for entry in extra_env {
            // Extract just the variable name (before '=' for KEY=VALUE, or the
            // whole entry for legacy plain-name format).
            let var_name = entry.split_once('=').map(|(k, _)| k).unwrap_or(entry);
            expand_allowlist.insert(var_name.to_string());
        }

        // Expand environment variable references ($VAR, ${VAR}) in args so
        // templates can use e.g. "$HOME" without wrapping in `sh -c`.
        // Expansion is restricted to the allowlist above. (#3823)
        // Then expand a leading tilde (`~` or `~/...`) to the user's home
        // directory so user-edited args using shell-style paths work too.
        // Tilde expansion runs after env-var expansion so it has the final
        // word — e.g. an arg of `$UNSET/sub` is left as `$UNSET/sub` and is
        // not silently treated as a tilde. (#4680)
        let args_owned: Vec<String> = args
            .iter()
            .map(|a| expand_env_vars(a, &expand_allowlist))
            .map(|a| expand_leading_tilde(&a))
            .collect();
        let env_owned: Vec<String> = extra_env.to_vec();

        // Use the builder so we can capture stderr instead of inheriting the
        // daemon's stderr fd.  An inherited fd would mix child output with
        // daemon logs and could fill the daemon's stderr under high load. (#3805)
        let (transport, stderr_opt) = TokioChildProcess::builder(
            tokio::process::Command::new(&resolved_command).configure(|cmd| {
                cmd.args(&args_owned);

                // Terminate the MCP server process when the transport is
                // dropped (agent session ends) rather than leaving it as an
                // orphan.
                cmd.kill_on_drop(true);

                // SECURITY: Do NOT inherit the full parent environment.
                // Only pass through safe system vars + explicitly declared vars.
                cmd.env_clear();

                // Pass safe system environment variables
                for &var in SAFE_ENV_VARS {
                    if let Ok(val) = std::env::var(var) {
                        cmd.env(var, val);
                    }
                }

                // Pass declared environment variables from config
                for entry in &env_owned {
                    if let Some((key, value)) = entry.split_once('=') {
                        cmd.env(key, value);
                    } else {
                        // Legacy format: plain name — look up from parent env
                        if let Ok(value) = std::env::var(entry) {
                            cmd.env(entry, value);
                        }
                    }
                }
            }),
        )
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format_spawn_error(&resolved_command, &e))?;

        // Drain the child's stderr in a background task for the server's whole lifetime, logging the first lines at DEBUG level (#3805).
        // This prevents the pipe buffer from filling (which would stall the child) while keeping child diagnostics available in the daemon's structured logs.
        if let Some(stderr) = stderr_opt {
            let server_name_for_log = resolved_command.clone();
            tokio::spawn(drain_child_stderr(stderr, server_name_for_log));
        }

        let serve = async {
            if roots.is_empty() {
                ().into_dyn().serve(transport).await
            } else {
                RootsClientHandler::new(roots)
                    .into_dyn()
                    .serve(transport)
                    .await
            }
        };
        // Dropping the timed-out future drops the transport, and `kill_on_drop` reaps the child.
        let client = tokio::time::timeout(init_timeout, serve)
            .await
            .map_err(|_| {
                format!(
                    "MCP initialize timed out after {}s for '{resolved_command}'",
                    init_timeout.as_secs_f32()
                )
            })?
            .map_err(|e| format!("MCP handshake failed for '{resolved_command}': {e}"))?;

        // Discover tools via rmcp (with timeout)
        let timeout = std::time::Duration::from_secs(60);
        let tools = tokio::time::timeout(timeout, client.list_all_tools())
            .await
            .map_err(|_| format!("MCP tools/list timed out after 60s for '{resolved_command}'"))?
            .map_err(|e| format!("MCP tools/list failed: {e}"))?;

        Ok((McpInner::Rmcp(client), Some(tools)))
    }

    /// Substitute `${NAME}` credential placeholders in configured SSE / Streamable-HTTP headers (#8578).
    ///
    /// A catalog install persists a header such as `Authorization: Bearer ${API_KEY}` — a reference, not the secret — and this resolves it each time a connection is opened, so a rotated credential is picked up on the next connect and the resolved value never lands in the stored config.
    /// Only names this server declares in its `env` list can be substituted, mirroring the stdio argument-expansion allowlist (#3823), so a header cannot read an arbitrary daemon secret.
    /// A declared `KEY=VALUE` entry supplies its inline value; a bare `KEY` is read from the daemon environment, which holds the vault's credentials.
    ///
    /// Headers without a `${` are passed through untouched, so manually configured fixed headers keep their exact behaviour.
    /// A templated header fails the connection, before any request is sent, when a placeholder is undeclared, the credential is unset or blank, or the result is not a valid header; the error names the header and the variable but never a value.
    fn resolve_header_templates(headers: &[String], env: &[String]) -> Result<Vec<String>, String> {
        headers
            .iter()
            .map(|header| {
                if !header.contains("${") {
                    return Ok(header.clone());
                }
                let Some((name, template)) = header.split_once(':') else {
                    // The entry itself is not echoed: without a separator there is no name to report, and the text may hold a literal credential.
                    return Err(
                        "an MCP header references a credential but has no 'Name: value' separator"
                            .to_string(),
                    );
                };
                let name = name.trim();
                let value = librefang_types::mcp::render_header_template(template.trim(), |var| {
                    Self::resolve_declared_credential(var, env)
                        .map_err(|reason| format!("credential '${{{var}}}' {reason}"))
                })
                .map_err(|e| format!("MCP header '{name}': {e}"))?;
                if HeaderName::from_bytes(name.as_bytes()).is_err()
                    || HeaderValue::from_str(&value).is_err()
                {
                    return Err(format!(
                        "MCP header '{name}' is not a valid HTTP header once its credential is substituted"
                    ));
                }
                Ok(format!("{name}: {value}"))
            })
            .collect()
    }

    /// Look up a header credential among the names a server declares in `env`, returning why it is unusable otherwise.
    fn resolve_declared_credential(var: &str, env: &[String]) -> Result<String, String> {
        let declared = env.iter().find_map(|entry| match entry.split_once('=') {
            Some((key, value)) if key.trim() == var => Some(Some(value.to_string())),
            None if entry.trim() == var => Some(None),
            _ => None,
        });
        let value = match declared {
            None => return Err("is not declared in this server's env list".to_string()),
            Some(Some(inline)) => inline,
            Some(None) => std::env::var(var).unwrap_or_default(),
        };
        if value.trim().is_empty() {
            return Err("is not set".to_string());
        }
        Ok(value)
    }

    // --- SSE transport (JSON-RPC over HTTP POST) ---

    async fn connect_sse(
        url: &str,
        headers: &[String],
        oauth_provider: Option<&std::sync::Arc<dyn crate::mcp_oauth::McpOAuthProvider>>,
    ) -> Result<(McpInner, Option<Vec<rmcp::model::Tool>>), String> {
        Self::check_ssrf(url, "SSE")?;

        let client = librefang_http::proxied_client_builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| format!("Failed to create HTTP client: {e}"))?;

        // Build the header map applied to every SSE request. Without this, the
        // SSE transport dropped both config-declared auth headers and a cached
        // OAuth bearer token, so OAuth for SSE servers was silently
        // non-functional and static credentials never reached the wire.
        let auth_headers = Self::build_sse_headers(url, headers, oauth_provider).await;

        Ok((
            McpInner::Sse {
                client,
                url: url.to_string(),
                next_id: 1,
                headers: auth_headers,
            },
            None, // Tools discovered later via sse_initialize + sse_discover_tools
        ))
    }

    /// Build the [`reqwest::header::HeaderMap`] applied to every SSE request:
    /// operator-declared static headers from `config.headers` plus, when an
    /// OAuth provider has a cached token for `url`, an
    /// `Authorization: Bearer <token>` header. This mirrors the header
    /// injection in [`Self::connect_streamable_http`] so SSE-transport MCP
    /// servers receive the same authentication as the Streamable-HTTP path.
    async fn build_sse_headers(
        url: &str,
        headers: &[String],
        oauth_provider: Option<&std::sync::Arc<dyn crate::mcp_oauth::McpOAuthProvider>>,
    ) -> reqwest::header::HeaderMap {
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION};

        let mut map = HeaderMap::new();

        // Parse config-declared headers (e.g. "Authorization: Bearer <token>",
        // "X-Api-Key: ..."). Malformed entries are skipped, matching the
        // Streamable-HTTP header-parse loop.
        for header_str in headers {
            if let Some((name, value)) = header_str.split_once(':') {
                let name = name.trim();
                let value = value.trim();
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(name.as_bytes()),
                    HeaderValue::from_str(value),
                ) {
                    map.insert(hn, hv);
                }
            }
        }

        // Load a cached OAuth token and inject it as an Authorization header.
        // A cached token wins over a config-declared Authorization header —
        // the same precedence the Streamable-HTTP path applies by inserting
        // the OAuth header after the config headers.
        if let Some(provider) = oauth_provider {
            // #3750: distinguish "no token stored" (Ok(None)) from a vault /
            // I/O / crypto failure (Err). On Err, log the cause and proceed
            // without a bearer token so the server can surface a 401.
            match provider.load_token(url).await {
                Ok(Some(token)) => {
                    debug!(url = %url, "Injecting cached OAuth token for MCP SSE connection");
                    if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {token}")) {
                        map.insert(AUTHORIZATION, hv);
                    }
                }
                Ok(None) => {
                    debug!(url = %url, "No cached OAuth token for MCP SSE server");
                }
                Err(e) => {
                    warn!(
                        url = %url,
                        error = %e,
                        "OAuth provider load_token failed for SSE; proceeding without bearer token"
                    );
                }
            }
        }

        map
    }

    // --- Streamable HTTP transport (rmcp SDK) ---

    /// Connect using Streamable HTTP transport (or SSE fallback via the same endpoint).
    ///
    /// The `rmcp` SDK's `StreamableHttpClientTransport` handles the full
    /// Streamable HTTP protocol: Accept headers, Mcp-Session-Id tracking,
    /// SSE stream parsing, and content-type negotiation.
    async fn connect_streamable_http(
        url: &str,
        headers: &[String],
        oauth_provider: Option<&std::sync::Arc<dyn crate::mcp_oauth::McpOAuthProvider>>,
        oauth_config: Option<&librefang_types::config::McpOAuthConfig>,
        roots: Vec<String>,
    ) -> Result<
        (
            McpInner,
            Option<Vec<rmcp::model::Tool>>,
            crate::mcp_oauth::McpAuthState,
        ),
        String,
    > {
        use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
        use rmcp::transport::StreamableHttpClientTransport;
        use rmcp::ServiceExt;

        Self::check_ssrf(url, "Streamable HTTP")?;

        // Parse custom headers (e.g., "Authorization: Bearer <token>").
        let mut custom_headers: HashMap<HeaderName, HeaderValue> = HashMap::new();
        for header_str in headers {
            if let Some((name, value)) = header_str.split_once(':') {
                let name = name.trim();
                let value = value.trim();
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(name.as_bytes()),
                    HeaderValue::from_str(value),
                ) {
                    custom_headers.insert(hn, hv);
                }
            }
        }

        // Try loading a cached OAuth token and inject as Authorization header.
        let mut used_oauth_token = false;
        if let Some(provider) = oauth_provider {
            // #3750: distinguish "no token stored" (Ok(None)) from "vault
            // locked / I/O / crypto failure" (Err). On Err, log the
            // structured cause; the connect attempt still proceeds without
            // an Authorization header so the server can surface a 401 and
            // the dashboard can drive re-auth (or vault unlock).
            match provider.load_token(url).await {
                Ok(Some(token)) => {
                    debug!(url = %url, "Injecting cached OAuth token for MCP connection");
                    if let (Ok(hn), Ok(hv)) = (
                        HeaderName::from_bytes(b"authorization"),
                        HeaderValue::from_str(&format!("Bearer {token}")),
                    ) {
                        custom_headers.insert(hn, hv);
                        used_oauth_token = true;
                    }
                }
                Ok(None) => {
                    debug!(url = %url, "No cached OAuth token for MCP server");
                }
                Err(e) => {
                    tracing::warn!(
                        url = %url,
                        error = %e,
                        "OAuth provider load_token failed; proceeding without bearer token"
                    );
                }
            }
        }

        let mut config = StreamableHttpClientTransportConfig::default();
        config.uri = Arc::from(url);
        config.custom_headers = custom_headers;

        let transport = StreamableHttpClientTransport::from_config(config);

        let serve = async {
            if roots.is_empty() {
                ().into_dyn().serve(transport).await
            } else {
                RootsClientHandler::new(roots)
                    .into_dyn()
                    .serve(transport)
                    .await
            }
        };
        let serve_result = tokio::time::timeout(MCP_INITIALIZE_TIMEOUT, serve)
            .await
            .map_err(|_| {
                format!(
                    "MCP initialize timed out after {}s for Streamable HTTP '{url}'",
                    MCP_INITIALIZE_TIMEOUT.as_secs()
                )
            })?;
        match serve_result {
            Ok(client) => {
                // Discover tools via rmcp (with timeout)
                let timeout = std::time::Duration::from_secs(60);
                let tools = tokio::time::timeout(timeout, client.list_all_tools())
                    .await
                    .map_err(|_| {
                        "MCP tools/list timed out after 60s for Streamable HTTP".to_string()
                    })?
                    .map_err(|e| format!("MCP tools/list failed: {e}"))?;

                let auth_state = if used_oauth_token {
                    crate::mcp_oauth::McpAuthState::Authorized {
                        expires_at: None,
                        tokens: None,
                    }
                } else {
                    crate::mcp_oauth::McpAuthState::NotRequired
                };

                Ok((McpInner::Rmcp(client), Some(tools), auth_state))
            }
            Err(e) => {
                // Extract the WWW-Authenticate header directly from the
                // underlying `StreamableHttpError::AuthRequired` variant.
                //
                // rmcp's `ClientInitializeError::TransportError` wraps the
                // transport error in a `DynamicTransportError`, which
                // type-erases the inner error into a `Box<dyn Error>`.
                // `std::error::Error::source()` traversal does not reach
                // inside that box because the outer field is not annotated
                // with `#[source]`, so we match on the variant by hand and
                // `downcast_ref` the box contents.
                //
                // If anything in the chain ever changes we fall through to
                // a substring check so we don't regress on plain 401 /
                // "Unauthorized" / "Auth required" errors from future rmcp
                // versions or alternative transports.
                let www_authenticate = Self::extract_auth_header_from_error(&e);

                if www_authenticate.is_none() {
                    let error_str = e.to_string();
                    let is_auth_error = error_str.contains("401")
                        || error_str.contains("Unauthorized")
                        || error_str.contains("Auth required");
                    if !is_auth_error {
                        return Err(format!(
                            "MCP Streamable HTTP connection failed: {error_str}"
                        ));
                    }
                    debug!(
                        url = %url,
                        "401 detected via Display match — structured extraction did not reach the \
                         AuthRequired variant (rmcp chain layout may have changed)"
                    );
                }

                debug!(url = %url, "MCP server returned auth error, attempting OAuth discovery");

                // Discover OAuth metadata using three-tier resolution.
                let metadata = crate::mcp_oauth::discover_oauth_metadata(
                    url,
                    www_authenticate.as_deref(),
                    oauth_config,
                )
                .await
                .map_err(|discovery_err| {
                    format!(
                        "MCP Streamable HTTP connection failed (auth required but OAuth \
                         discovery failed): {discovery_err}"
                    )
                })?;

                // Signal that auth is needed — the API layer will drive the
                // PKCE flow via the UI instead of the daemon opening a browser.
                warn!(
                    url = %url,
                    auth_endpoint = %metadata.authorization_endpoint,
                    "MCP server requires OAuth — deferring to API layer"
                );
                Err("OAUTH_NEEDS_AUTH".to_string())
            }
        }
    }

    /// Extract the `www_authenticate_header` from a
    /// `ClientInitializeError::TransportError` whose underlying error is a
    /// `StreamableHttpError::AuthRequired`.
    ///
    /// Implementation note: walking `std::error::Error::source()` does not
    /// reach the inner variant because rmcp's
    /// `ClientInitializeError::TransportError` field is not annotated with
    /// `#[source]`, so the chain stops at `DynamicTransportError`. We match
    /// on the outer variant directly, then downcast the `Box<dyn Error>`
    /// inside `DynamicTransportError` to the concrete
    /// `StreamableHttpError<reqwest::Error>`.
    fn extract_auth_header_from_error(e: &rmcp::service::ClientInitializeError) -> Option<String> {
        use rmcp::service::ClientInitializeError;
        use rmcp::transport::streamable_http_client::{AuthRequiredError, StreamableHttpError};

        let ClientInitializeError::TransportError { error: dyn_err, .. } = e else {
            return None;
        };
        let streamable = dyn_err
            .error
            .downcast_ref::<StreamableHttpError<reqwest::Error>>()?;
        if let StreamableHttpError::AuthRequired(AuthRequiredError {
            www_authenticate_header,
            ..
        }) = streamable
        {
            Some(www_authenticate_header.clone())
        } else {
            None
        }
    }

    /// Protocol versions that this client understands.  The first entry is
    /// the version we advertise in `initialize`; all entries are accepted
    /// in the server's `InitializeResult`.  An unknown version from the
    /// server triggers a warning but does not abort the connection — the
    /// spec allows servers to negotiate down, and a warning is enough to
    /// surface the mismatch without breaking existing deployments. (#3803)
    const SUPPORTED_MCP_VERSIONS: &'static [&'static str] = &["2024-11-05", "2025-03-26"];

    /// Send the MCP `initialize` handshake over SSE transport.
    ///
    /// SSE is unidirectional (client → server), so we never declare the
    /// `roots` capability here — the server has no channel to send
    /// `roots/list` back to us.
    async fn sse_initialize(&mut self) -> Result<(), String> {
        let params = serde_json::json!({
            "protocolVersion": Self::SUPPORTED_MCP_VERSIONS[0],
            "capabilities": {},
            "clientInfo": {
                "name": "librefang",
                "version": env!("CARGO_PKG_VERSION")
            }
        });

        let response = self.sse_send_request("initialize", Some(params)).await?;

        if let Some(result) = response {
            debug!(
                server = %self.config.name,
                server_info = %result,
                "MCP SSE initialize response"
            );

            // Capture whether the server advertised the `resources` capability
            // so `discover_and_register_resources` can gate on it without an
            // extra probe request (#6501). The Rmcp path reads this live from
            // `peer_info()` instead.
            self.server_advertises_resources = result
                .get("capabilities")
                .and_then(|c| c.get("resources"))
                .is_some();

            // Validate the protocol version the server selected. (#3803)
            if let Some(server_version) = result.get("protocolVersion").and_then(|v| v.as_str()) {
                if !Self::SUPPORTED_MCP_VERSIONS.contains(&server_version) {
                    tracing::warn!(
                        server = %self.config.name,
                        protocol_version = server_version,
                        supported = ?Self::SUPPORTED_MCP_VERSIONS,
                        "MCP server announced unsupported protocolVersion; \
                         proceeding but some features may be unavailable"
                    );
                }
            }
        }

        self.sse_send_notification("notifications/initialized", None)
            .await?;

        Ok(())
    }

    /// Discover available tools via `tools/list` over SSE transport.
    async fn sse_discover_tools(&mut self) -> Result<(), String> {
        let response = self.sse_send_request("tools/list", None).await?;

        if let Some(result) = response {
            if let Some(tools_array) = result.get("tools").and_then(|t| t.as_array()) {
                for tool in tools_array {
                    let raw_name = tool["name"].as_str().unwrap_or("unnamed");
                    let description = tool["description"].as_str().unwrap_or("");
                    let mut input_schema = tool
                        .get("inputSchema")
                        .cloned()
                        .and_then(|v| match &v {
                            serde_json::Value::Object(_) => Some(v),
                            serde_json::Value::String(s) => {
                                serde_json::from_str::<serde_json::Value>(s)
                                    .ok()
                                    .filter(|p| p.is_object())
                            }
                            _ => None,
                        })
                        .unwrap_or(serde_json::json!({"type": "object"}));

                    // Preserve MCP `annotations` hints (readOnlyHint /
                    // destructiveHint) by translating them into a
                    // `metadata.tool_class` entry the runtime classifier can read.
                    inject_annotation_class(&mut input_schema, tool.get("annotations"));

                    self.register_tool(raw_name, description, input_schema);
                }
            }
        }

        Ok(())
    }

    /// Send one JSON-RPC request over the hand-rolled SSE transport.
    ///
    /// Errors are classified (#7963) by the same rule the rmcp path uses: a well-formed JSON-RPC error response is an application error, while anything that means no well-formed response arrived — the POST failed, a non-2xx status, a proxy error page instead of JSON, an undecodable body — is transport-level.
    /// Callers that still deal in `String` errors keep working through `From<McpCallError> for String`.
    async fn sse_send_request(
        &mut self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<Option<serde_json::Value>, McpCallError> {
        // Extract owned copies of the values we need before any async work,
        // so we don't hold a borrow of `self.inner` across an await point
        // (which would conflict with the concurrent borrow of `self.config`).
        let (client, url, id, headers) = match &mut self.inner {
            McpInner::Sse {
                client,
                url,
                next_id,
                headers,
            } => {
                let id = *next_id;
                *next_id += 1;
                (client.clone(), url.clone(), id, headers.clone())
            }
            _ => {
                return Err(McpCallError::application(
                    "sse_send_request called on non-SSE transport".to_string(),
                ))
            }
        };
        let timeout_secs = self.config.timeout_secs;

        let request = JsonRpcRequest {
            jsonrpc: "2.0",
            id,
            method: method.to_string(),
            params,
        };

        debug!(method, id, "MCP SSE request");

        let response = client
            .post(url.as_str())
            .headers(headers)
            .json(&request)
            .timeout(std::time::Duration::from_secs(timeout_secs))
            .send()
            .await
            .map_err(|e| McpCallError::transport(format!("MCP SSE request failed: {e}")))?;

        if !response.status().is_success() {
            return Err(McpCallError::transport(format!(
                "MCP SSE returned {}",
                response.status()
            )));
        }

        // Reject responses whose Content-Type is neither JSON nor an SSE
        // stream — anything else is almost certainly a proxy error page or a
        // misconfigured server, and decoding it as JSON-RPC would silently
        // produce garbage. (#3802)
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !content_type.contains("application/json") && !content_type.contains("text/event-stream")
        {
            return Err(McpCallError::transport(format!(
                "MCP SSE response has unexpected Content-Type: {content_type:?}; \
                 expected application/json or text/event-stream"
            )));
        }

        // Guard against malicious MCP servers returning unbounded response bodies
        // (e.g. gigabytes of garbage) that would OOM the daemon. (#3801)
        let body = read_response_bytes_capped(response)
            .await
            .map_err(|e| McpCallError::transport(format!("Failed to read SSE response: {e}")))?;

        let rpc_response: JsonRpcResponse = serde_json::from_slice(&body).map_err(|e| {
            McpCallError::transport(format!("Invalid MCP SSE JSON-RPC response: {e}"))
        })?;

        // Verify the JSON-RPC id in the response matches the id we sent.
        // A mismatch indicates a server routing error or a response intended
        // for a concurrent request — processing it would silently corrupt
        // data. (#3802)
        if rpc_response.id != Some(id) {
            tracing::warn!(
                expected = id,
                got = ?rpc_response.id,
                method,
                "MCP SSE: JSON-RPC id mismatch — dropping response"
            );
            return Ok(None);
        }

        if let Some(err) = rpc_response.error {
            // The server answered with a JSON-RPC error object — application level, exactly like `ServiceError::McpError` on the rmcp path.
            return Err(McpCallError::application(format!("{err}")));
        }

        Ok(rpc_response.result)
    }

    async fn sse_send_notification(
        &mut self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<(), String> {
        let McpInner::Sse {
            client,
            url,
            headers,
            ..
        } = &self.inner
        else {
            return Ok(());
        };

        let notification = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params.unwrap_or(serde_json::json!({})),
        });

        let _ = client
            .post(url.as_str())
            .headers(headers.clone())
            .json(&notification)
            .send()
            .await;
        Ok(())
    }

    // --- HttpCompat transport ---

    async fn connect_http_compat(
        base_url: &str,
    ) -> Result<(McpInner, Option<Vec<rmcp::model::Tool>>), String> {
        Self::check_ssrf(base_url, "HTTP compatibility backend")?;

        let client = librefang_http::proxied_client_builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| format!("Failed to create HTTP client: {e}"))?;

        let probe = base_url.trim_end_matches('/').to_string();
        let probe_result = client
            .get(probe.as_str())
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await;

        if let Err(e) = &probe_result {
            debug!(base_url = %probe, error = %e, "HTTP compatibility backend probe failed, continuing anyway");
        } else if let Ok(response) = &probe_result {
            debug!(
                base_url = %probe,
                status = %response.status(),
                "HTTP compatibility backend reachable"
            );
        }

        Ok((McpInner::HttpCompat { client }, None))
    }

    // --- Shared ---

    /// Returns `true` when `url` resolves to the local machine.
    /// Used to decide whether filesystem roots are meaningful for an HTTP MCP server.
    ///
    /// Uses proper host parsing rather than substring matching to avoid false
    /// positives on attacker-controlled domains like `127.0.0.1.evil.com`.
    fn is_local_url(url: &str) -> bool {
        // Delegate to the `url` crate so that all RFC 3986 authority components
        // (userinfo, host, port) are parsed correctly.  This prevents attacks
        // like `http://127.0.0.1@attacker.com/` and `http://localhost.evil.com/`
        // that would fool substring or naive split-based checks.
        let parsed = match url::Url::parse(url) {
            Ok(u) => u,
            Err(_) => return false,
        };
        let host = match parsed.host() {
            Some(h) => h,
            None => return false,
        };
        match host {
            url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
            url::Host::Ipv4(addr) => addr.octets()[0] == 127,
            url::Host::Ipv6(addr) => addr == std::net::Ipv6Addr::LOCALHOST,
        }
    }

    /// SSRF guard for every MCP transport that opens an outbound HTTP
    /// connection (SSE, Streamable HTTP, HTTP compatibility shim).
    ///
    /// Delegates to [`crate::mcp_oauth::is_ssrf_blocked_url_for_connect`].
    /// The MCP backend URL is operator-configured (config.toml), not
    /// influenced by a remote response, so a local MCP server on
    /// `127.0.0.1` / `localhost` / a LAN address is a legitimate, common
    /// setup and is allowed. The helper still:
    ///
    /// * parses the URL with the `url` crate (no substring matching),
    /// * rejects non-`http(s)` schemes (`file://`, `ftp://`, …),
    /// * rejects userinfo (`http://user:pw@host/`),
    /// * blocks the cloud-metadata pivots that are never a legitimate
    ///   backend: `0.0.0.0`, `169.254/16`, CGNAT `100.64.0.0/10`,
    ///   Azure IMDS `192.0.0.192`, and IMDS hostnames
    ///   (`metadata.google.internal`, `metadata.aws.internal`,
    ///   `instance-data`),
    /// * unwraps IPv4-mapped IPv6 and the NAT64 well-known prefix
    ///   (`64:ff9b::/96`) before re-checking the embedded IPv4.
    ///
    /// The full loopback / RFC1918 / ULA block is retained on the OAuth
    /// discovery / token-exchange path (`is_ssrf_blocked_url`), where the
    /// host comes from a remote server response.
    ///
    /// `label` is woven into the error so the operator can tell which
    /// transport rejected the URL.
    fn check_ssrf(url: &str, label: &str) -> Result<(), String> {
        crate::mcp_oauth::is_ssrf_blocked_url_for_connect(url)
            .map_err(|reason| format!("SSRF: {label} URL rejected — {reason}"))
    }

    fn register_http_compat_tools(&mut self, tools: &[HttpCompatToolConfig]) {
        for tool in tools {
            let description = if tool.description.trim().is_empty() {
                format!("HTTP compatibility tool {}", tool.name)
            } else {
                tool.description.clone()
            };

            let input_schema = if tool.input_schema.is_object() {
                tool.input_schema.clone()
            } else {
                serde_json::json!({"type": "object"})
            };

            self.register_tool(&tool.name, &description, input_schema);
        }
    }

    /// Register one tool under its namespaced name.
    ///
    /// Returns `false` (and registers nothing) when the namespaced name is already taken, e.g. by `foo-bar` and `foo_bar`, which normalize to the same name.
    /// Advertising two definitions with one name makes every provider reject the whole request ("tool names must be unique"), and the second insert would silently re-route calls for the first, so the first registration wins.
    fn register_tool(
        &mut self,
        raw_name: &str,
        description: &str,
        input_schema: serde_json::Value,
    ) -> bool {
        let server_name = &self.config.name;
        let namespaced = format_mcp_tool_name(server_name, raw_name);
        if let Some(existing) = self.original_names.get(&namespaced) {
            warn!(
                server = %server_name,
                tool = %raw_name,
                existing = %existing,
                namespaced = %namespaced,
                "MCP tool name collides with an already-registered tool after namespacing; skipping it"
            );
            return false;
        }
        self.original_names
            .insert(namespaced.clone(), raw_name.to_string());
        self.tools.push(ToolDefinition {
            name: namespaced,
            description: format!("[MCP:{server_name}] {description}"),
            input_schema,
        });
        true
    }

    /// Explicitly close the MCP connection and wait for the underlying
    /// transport to shut down.
    ///
    /// For stdio (rmcp) connections this cancels the rmcp service and waits
    /// for the background task to finish, which in turn drops the
    /// `TokioChildProcess` and kills the child subprocess.  Callers that
    /// perform hot-reload should call this instead of relying on the implicit
    /// `Drop` path to guarantee the child is reaped before the new connection
    /// is started. (#3800)
    pub async fn close(mut self) {
        let name = self.config.name.clone();
        // Use std::mem::replace to avoid E0509 (cannot move out of type that
        // implements Drop). Swap inner with a no-op sentinel so Drop sees
        // HttpCompat and skips its async cleanup path.
        let inner = std::mem::replace(
            &mut self.inner,
            McpInner::HttpCompat {
                client: reqwest::Client::new(),
            },
        );
        if let McpInner::Rmcp(mut client) = inner {
            // Bound the rmcp close() call so a stuck stdio child or a
            // wedged shutdown path can never block the caller (typically
            // hot-reload or daemon shutdown) indefinitely.  rmcp's close
            // sends a CancellationToken and waits for its transport loop
            // + the underlying ChildWithCleanup drop; tokio's
            // kill_on_drop(true) follows up with SIGKILL but does NOT
            // call wait(), so the OS-level reap depends on the tokio
            // child reaper still being alive.  A 10s timeout is generous
            // enough that a healthy server completes shutdown but tight
            // enough that a wedged transport doesn't stall the next
            // hot-reload — the audit of #3926 flagged the unbounded
            // close as a real risk.
            const CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
            match tokio::time::timeout(CLOSE_TIMEOUT, client.close()).await {
                Ok(Ok(_reason)) => {}
                Ok(Err(e)) => {
                    warn!(server = %name, error = ?e, "MCP stdio client close error on disconnect");
                }
                Err(_) => {
                    warn!(
                        server = %name,
                        timeout_secs = CLOSE_TIMEOUT.as_secs(),
                        "MCP stdio client close timed out — relying on kill_on_drop \
                         to reap the subprocess (may leave a transient zombie until \
                         the tokio child reaper runs)"
                    );
                }
            }
        }
        // SSE and HttpCompat hold no persistent connection; nothing to close.
    }
}

/// Ensure the stdio child process is killed when `McpConnection` is dropped
/// without an explicit call to [`McpConnection::close`]. (#3800)
///
/// For stdio connections backed by rmcp the inner `RunningService` already
/// fires its `CancellationToken` via a `DropGuard`, which signals the
/// transport loop to exit and eventually causes `ChildWithCleanup::drop` to
/// spawn a kill task. However that path is fire-and-forget: there is no
/// guarantee the task runs before the process is replaced. The explicit cancel
/// here schedules the async cancel-and-wait on the current tokio runtime so
/// the scheduler can drive it to completion in the background, giving it a
/// better chance to reap the subprocess before a new connection starts.
///
/// Callers performing hot-reload should still prefer the explicit `.close()`
/// call because only that path _awaits_ the join handle.
impl Drop for McpConnection {
    fn drop(&mut self) {
        // Only stdio (rmcp) connections own a subprocess. SSE and HttpCompat
        // hold only an HTTP client and need no special teardown.
        if matches!(self.inner, McpInner::Rmcp(_)) {
            // Swap out the inner value so we can move it into the async block
            // without leaving self.inner in an undefined state. We replace it
            // with a lightweight sentinel (HttpCompat client) that has no
            // resources to clean up.
            let inner = std::mem::replace(
                &mut self.inner,
                McpInner::HttpCompat {
                    client: reqwest::Client::new(),
                },
            );
            let name = self.config.name.clone();
            if let McpInner::Rmcp(mut client) = inner {
                // Best-effort: if we are inside a tokio runtime, schedule the
                // cancel + wait so the child is reaped asynchronously. If
                // there is no runtime (e.g. in tests that drop on a sync
                // thread), the `DropGuard` on the `RunningService` will still
                // cancel the token synchronously, and `ChildWithCleanup::drop`
                // will spawn a detached kill task when the next runtime is
                // entered.
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        // Bound the implicit close just like the explicit
                        // path above so a wedged transport doesn't stall
                        // a runtime worker indefinitely (the spawn
                        // itself is fire-and-forget so we can't await
                        // the join handle, but the timeout still caps
                        // the worker's commitment).
                        const CLOSE_TIMEOUT: std::time::Duration =
                            std::time::Duration::from_secs(10);
                        match tokio::time::timeout(CLOSE_TIMEOUT, client.close()).await {
                            Ok(Ok(_reason)) => {}
                            Ok(Err(e)) => {
                                debug!(
                                    server = %name,
                                    error = ?e,
                                    "MCP stdio client close error on implicit drop (#3800)"
                                );
                            }
                            Err(_) => {
                                debug!(
                                    server = %name,
                                    timeout_secs = CLOSE_TIMEOUT.as_secs(),
                                    "MCP stdio client close timed out on implicit drop"
                                );
                            }
                        }
                    });
                }
                // If there is no runtime the `RunningService` drop (which runs
                // immediately when `client` goes out of scope here) will fire
                // the CancellationToken via its DropGuard, which is the best
                // we can do in a sync context.
            }
        }
    }
}

/// Translate MCP `tools/list` annotations into a `metadata.tool_class` field
/// inside the tool's JSON Schema so `runtime/tool_classifier.rs` can pick it
/// up via `explicit_class_from_schema`.
///
/// MCP spec defaults: `readOnlyHint = false`, `destructiveHint = true`.
/// We map `(read_only=true, destructive=false)` to `readonly_search`; any
/// other combination is treated as `mutating`. When `annotations` is absent,
/// the schema is left untouched so existing heuristics still apply.
///
/// `idempotentHint` and `openWorldHint` are intentionally ignored at this
/// layer — the current `ToolApprovalClass` enum has no idempotent / open-world
/// variants, so threading them through would just mean noise that the
/// classifier discards. If the projection in
/// `runtime/tool_classifier.rs::ParallelSafety` ever grows finer-grained
/// classes (e.g. an idempotent_mutating tier for safer batch retries), wire
/// the additional hints in here.
///
/// Inputs come from server-controlled `tools/list` payloads, so the helper
/// must never panic on malformed shapes — it silently no-ops if `schema`
/// is not an object or `annotations` is not an object.
fn inject_annotation_class(
    schema: &mut serde_json::Value,
    annotations: Option<&serde_json::Value>,
) {
    let Some(ann) = annotations.and_then(|v| v.as_object()) else {
        return;
    };
    let Some(obj) = schema.as_object_mut() else {
        return;
    };

    // Spec defaults when a hint is missing.
    let read_only = ann
        .get("readOnlyHint")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let destructive = ann
        .get("destructiveHint")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let class = if read_only && !destructive {
        "readonly_search"
    } else {
        "mutating"
    };

    if !obj.contains_key("metadata") {
        obj.insert("metadata".to_string(), serde_json::json!({}));
    }
    if let Some(meta) = obj.get_mut("metadata").and_then(|v| v.as_object_mut()) {
        meta.insert(
            "tool_class".to_string(),
            serde_json::Value::String(class.to_string()),
        );
    }
}

/// Basic argument guard for MCP tool calls.
///
/// The MCP runtime is the trust boundary between the LLM's tool-call
/// output and the remote MCP server. Without any check, a malformed
/// LLM tool-call (missing required field, wrong shape) reaches the
/// server, which typically returns an implementation-specific error
/// that the LLM cannot act on cleanly — and some servers crash outright
/// on bad input.
///
/// This is intentionally a cheap guard, NOT a full JSON Schema
/// validator: the workspace does not depend on `jsonschema` and adding
/// it for this audit row is more weight than the finding earns. We
/// reject the two gross failure modes the audit cites:
///
///   1. `arguments` is not a JSON object when the schema declares
///      `type: "object"` (the only shape MCP currently uses).
///   2. The schema's `required` array names fields absent from
///      `arguments`.
///
/// Type-correctness of individual fields, pattern matching, enum
/// constraints, `additionalProperties`, nested object validation, etc.
/// remain delegated to the MCP server — same as before. Operators who
/// need stricter validation can wrap their tools server-side. The
/// trade-off is documented in the PR body for the originating audit
/// row (`docs/issues/mcp-args-no-schema-check.md`).
fn validate_args_against_schema(
    tool_name: &str,
    arguments: &serde_json::Value,
    input_schema: &serde_json::Value,
) -> Result<(), String> {
    // Schema must be an object for any meaningful check; if the tool
    // registered something weird (non-object schema) we skip — same
    // forgiving stance the rest of the codebase takes toward malformed
    // upstream metadata.
    let Some(schema_obj) = input_schema.as_object() else {
        return Ok(());
    };

    // If the schema declares `type: "object"` (the conventional MCP
    // shape), arguments MUST be an object. The `arguments == null` and
    // `arguments == {}` cases are both treated as empty-object by
    // `call_tool` further down, so we accept them here too — only
    // arrays / scalars are rejected.
    let declares_object = schema_obj
        .get("type")
        .and_then(|v| v.as_str())
        .map(|s| s == "object")
        .unwrap_or(true); // absent `type` → assume object (MCP convention)

    if declares_object && !arguments.is_null() && !arguments.is_object() {
        return Err(format!(
            "MCP tool '{}' argument validation failed: expected JSON object, got {}",
            tool_name,
            json_type_name(arguments)
        ));
    }

    // Check `required` fields. Only meaningful when arguments is an
    // object — if it's null we treat it as `{}` for the missing-fields
    // check (any required field is missing).
    let empty_obj = serde_json::Map::new();
    let args_obj = arguments.as_object().unwrap_or(&empty_obj);

    if let Some(required) = schema_obj.get("required").and_then(|v| v.as_array()) {
        let missing: Vec<&str> = required
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|field| !args_obj.contains_key(*field))
            .collect();

        if !missing.is_empty() {
            return Err(format!(
                "MCP tool '{}' argument validation failed: missing required field(s): {}",
                tool_name,
                missing.join(", ")
            ));
        }
    }

    Ok(())
}

/// Human-readable JSON value kind for error messages.
fn json_type_name(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

impl McpConnection {
    /// Transport tag for `self`, computed without holding a borrow into
    /// `self.inner` (so the SSE arms can reborrow `&mut self`).
    fn transport_kind(&self) -> McpTransportKind {
        match &self.inner {
            McpInner::Rmcp(_) => McpTransportKind::Rmcp,
            McpInner::Sse { .. } => McpTransportKind::Sse,
            McpInner::HttpCompat { .. } => McpTransportKind::HttpCompat,
        }
    }

    /// List the resources this MCP server exposes (`resources/list`).
    ///
    /// Returns owned [`ResourceInfo`]s sorted by URI (deterministic order for
    /// prompt-cache stability, #3298). HttpCompat has no resources concept and
    /// returns an error (#6501).
    ///
    /// Errors are classified the same way tool calls are (#7963): the synthetic
    /// `list_resources` / `read_resource` tools reach the server over the very
    /// transport a wedge breaks, so a timeout here has to count toward
    /// auto-reconnect exactly as a wedged `tools/call` does.
    pub async fn list_resources(&mut self) -> Result<Vec<ResourceInfo>, McpCallError> {
        let timeout = std::time::Duration::from_secs(self.config.timeout_secs);
        match self.transport_kind() {
            McpTransportKind::Rmcp => {
                let McpInner::Rmcp(client) = &mut self.inner else {
                    unreachable!()
                };
                let resources = tokio::time::timeout(timeout, client.list_all_resources())
                    .await
                    .map_err(|_| {
                        McpCallError::transport(format!(
                            "MCP resources/list timed out after {}s",
                            self.config.timeout_secs
                        ))
                    })?
                    .map_err(|e| {
                        McpCallError::new(
                            classify_service_error(&e),
                            format!("MCP resources/list failed: {e}"),
                        )
                    })?;
                let mut out: Vec<ResourceInfo> = resources
                    .into_iter()
                    .map(|r| ResourceInfo {
                        uri: r.uri,
                        name: r.name,
                        description: r.description,
                        mime_type: r.mime_type,
                    })
                    .collect();
                out.sort_by(|a, b| a.uri.cmp(&b.uri));
                Ok(out)
            }
            McpTransportKind::Sse => {
                let resp = self.sse_send_request("resources/list", None).await?;
                Ok(parse_sse_resource_list(resp))
            }
            McpTransportKind::HttpCompat => Err(McpCallError::application(
                "resources are not supported over the HttpCompat transport".to_string(),
            )),
        }
    }

    /// List the URI templates this MCP server exposes
    /// (`resources/templates/list`).
    pub async fn list_resource_templates(
        &mut self,
    ) -> Result<Vec<ResourceTemplateInfo>, McpCallError> {
        let timeout = std::time::Duration::from_secs(self.config.timeout_secs);
        match self.transport_kind() {
            McpTransportKind::Rmcp => {
                let McpInner::Rmcp(client) = &mut self.inner else {
                    unreachable!()
                };
                let templates = tokio::time::timeout(timeout, client.list_all_resource_templates())
                    .await
                    .map_err(|_| {
                        McpCallError::transport(format!(
                            "MCP resources/templates/list timed out after {}s",
                            self.config.timeout_secs
                        ))
                    })?
                    .map_err(|e| {
                        McpCallError::new(
                            classify_service_error(&e),
                            format!("MCP resources/templates/list failed: {e}"),
                        )
                    })?;
                let mut out: Vec<ResourceTemplateInfo> = templates
                    .into_iter()
                    .map(|t| ResourceTemplateInfo {
                        uri_template: t.uri_template,
                        name: t.name,
                        description: t.description,
                        mime_type: t.mime_type,
                    })
                    .collect();
                out.sort_by(|a, b| a.uri_template.cmp(&b.uri_template));
                Ok(out)
            }
            McpTransportKind::Sse => {
                let resp = self
                    .sse_send_request("resources/templates/list", None)
                    .await?;
                Ok(parse_sse_resource_templates(resp))
            }
            McpTransportKind::HttpCompat => Err(McpCallError::application(
                "resources are not supported over the HttpCompat transport".to_string(),
            )),
        }
    }

    /// Read a single resource by URI (`resources/read`), returning its text
    /// content joined; binary blobs are elided rather than inlined (#6501).
    pub async fn read_resource(&mut self, uri: &str) -> Result<String, McpCallError> {
        let timeout = std::time::Duration::from_secs(self.config.timeout_secs);
        match self.transport_kind() {
            McpTransportKind::Rmcp => {
                let McpInner::Rmcp(client) = &mut self.inner else {
                    unreachable!()
                };
                let params = rmcp::model::ReadResourceRequestParams::new(uri.to_string());
                let result = tokio::time::timeout(timeout, client.read_resource_once(params))
                    .await
                    .map_err(|_| {
                        McpCallError::transport(format!(
                            "MCP resources/read timed out after {}s",
                            self.config.timeout_secs
                        ))
                    })?
                    .map_err(|e| {
                        McpCallError::new(
                            classify_service_error(&e),
                            format!("MCP resources/read failed: {e}"),
                        )
                    })?;
                // `read_resource_once` rather than `read_resource`: the latter drives up to
                // `DEFAULT_MRTR_MAX_ROUNDS` SEP-2322 `input_required` rounds inside the
                // `tokio::time::timeout` above, silently turning one round trip into ten under a
                // budget sized for one.
                // We advertise only `roots` in `ClientCapabilities`, so a compliant server cannot
                // send `input_required` at all, and `_once` preserves the single-round semantics
                // rmcp 2.2.0 had.
                let result = match result {
                    rmcp::model::ReadResourceResponse::Complete(r) => r,
                    other => {
                        // The server answered, just not with a completed result — an MRTR
                        // `input_required` round, which `read_resource_once` does not drive.
                        // The transport is fine.
                        return Err(McpCallError::application(format!(
                            "MCP resources/read returned an unsupported response: {other:?}"
                        )));
                    }
                };
                Ok(result
                    .contents
                    .iter()
                    .map(render_resource_contents)
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            McpTransportKind::Sse => {
                let resp = self
                    .sse_send_request("resources/read", Some(serde_json::json!({ "uri": uri })))
                    .await?;
                Ok(parse_sse_read_resource(resp))
            }
            McpTransportKind::HttpCompat => Err(McpCallError::application(
                "resources are not supported over the HttpCompat transport".to_string(),
            )),
        }
    }

    /// If the server advertises the `resources` capability, register the
    /// synthetic `list_resources` / `read_resource` tools so an agent can reach
    /// resources through the normal tool-call loop (#6501).
    async fn discover_and_register_resources(&mut self) {
        let has_resources = match self.transport_kind() {
            McpTransportKind::Rmcp => {
                let McpInner::Rmcp(client) = &self.inner else {
                    unreachable!()
                };
                client
                    .peer_info()
                    .map(|info| info.capabilities.resources.is_some())
                    .unwrap_or(false)
            }
            // SSE stores the handshake-advertised flag (no live capability
            // object to query); HttpCompat has no resources concept.
            McpTransportKind::Sse => self.server_advertises_resources,
            McpTransportKind::HttpCompat => false,
        };
        if has_resources {
            self.register_resource_tools();
        }
    }

    /// Register the two synthetic resource tools and record their raw names in
    /// `resource_ops` so dispatch intercepts them.
    fn register_resource_tools(&mut self) {
        self.register_resource_op(
            "list_resources",
            "List the readable resources (and URI templates) this MCP server exposes. Returns their URIs, names, and MIME types as JSON.",
            serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        );
        self.register_resource_op(
            "read_resource",
            "Read an MCP resource by URI. Call list_resources first to discover available URIs.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "uri": {
                        "type": "string",
                        "description": "The resource URI to read (from list_resources)."
                    }
                },
                "required": ["uri"],
                "additionalProperties": false
            }),
        );
    }

    /// Register one synthetic resource tool and mark its raw name for dispatch
    /// interception.
    fn register_resource_op(
        &mut self,
        raw_name: &str,
        description: &str,
        input_schema: serde_json::Value,
    ) {
        // A real server tool with this name was registered first and wins: only mark the name for interception when the synthetic tool actually took it, so calls to the server's own tool keep going to `tools/call`.
        if self.register_tool(raw_name, description, input_schema) {
            self.resource_ops.insert(raw_name.to_string());
        }
    }

    /// Route an intercepted synthetic resource tool to the matching
    /// `resources/*` method (#6501).
    async fn dispatch_resource_op(
        &mut self,
        raw_name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, McpCallError> {
        match raw_name {
            "list_resources" => {
                let resources = self.list_resources().await?;
                // Templates are optional; a server without them answers
                // method-not-found, which we treat as "none".
                let templates = self.list_resource_templates().await.unwrap_or_default();
                let payload = serde_json::json!({
                    "resources": resources,
                    "resourceTemplates": templates,
                });
                serde_json::to_string_pretty(&payload).map_err(|e| {
                    McpCallError::application(format!("failed to serialize resource list: {e}"))
                })
            }
            "read_resource" => {
                let uri = arguments
                    .get("uri")
                    .and_then(|u| u.as_str())
                    .ok_or_else(|| {
                        McpCallError::application(
                            "read_resource requires a string 'uri' argument".to_string(),
                        )
                    })?;
                if uri.is_empty() {
                    return Err(McpCallError::application(
                        "read_resource 'uri' must not be empty".to_string(),
                    ));
                }
                self.read_resource(uri).await
            }
            other => Err(McpCallError::application(format!(
                "unknown resource operation '{other}'"
            ))),
        }
    }

    /// Call a tool on the MCP server with no kernel-attested caller context.
    ///
    /// Thin wrapper over [`call_tool_with_caller`] that passes `None`. Retained
    /// for compatibility with call sites (tests, ad-hoc scripts) that don't
    /// have a [`CallerContext`] on hand. Production dispatch always goes
    /// through `call_tool_with_caller` so MCP servers receive the
    /// kernel-attested identity (#5699).
    pub async fn call_tool(
        &mut self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, McpCallError> {
        self.call_tool_with_caller(name, arguments, None).await
    }

    /// Call a tool on the MCP server, propagating the kernel-attested
    /// [`CallerContext`] alongside the arguments (#5699).
    ///
    /// # Caller-context injection (strip-args, ship-out-of-band)
    ///
    /// When `caller` is `Some`, the kernel-attested identity is shipped to the
    /// MCP server so per-user routing can be enforced server-side. It travels
    /// **out-of-band** from the tool arguments — never inside `arguments`, which
    /// some MCP servers forward verbatim to a downstream REST API (a JSON object
    /// in `arguments` then trips that server's scalar-only query-param
    /// validation; see #5965):
    ///
    /// - **Rmcp** transport: any agent-supplied [`CALLER_CONTEXT_ARG_KEY`] entry
    ///   is **stripped** from `arguments`, and the kernel value is attached to
    ///   the request `_meta` under [`CALLER_CONTEXT_META_KEY`]
    ///   (`CallToolRequestParams.meta`).
    /// - **SSE** transport: same strip, with the kernel value placed in a
    ///   top-level `_meta` object on the JSON-RPC `params`, alongside `name` /
    ///   `arguments`.
    /// - **HttpCompat** transport: the body is template-rendered against the
    ///   backend's native API and has no general-purpose envelope to inject
    ///   into. The context is shipped as the [`CALLER_CONTEXT_HEADER`] HTTP
    ///   header instead.
    ///
    /// The strip of the agent-supplied [`CALLER_CONTEXT_ARG_KEY`] is the
    /// security boundary: an agent that learns the field name and tries to spoof
    /// a caller cannot, because its value is dropped before transmit and the
    /// kernel value never shares that location. See
    /// `tests::inject_caller_strips_agent_supplied_key_when_caller_none` and
    /// `tests::caller_context_ships_in_meta_not_arguments_rmcp`.
    ///
    /// When `caller` is `None` the arguments are still stripped of any
    /// agent-supplied caller key, and no `_meta` caller entry is added.
    ///
    /// The taint scanner runs against the **original** agent-supplied
    /// arguments — before any kernel mutation — so a malicious agent cannot
    /// hide credential-shaped data behind a `_librefang_caller` key.
    pub async fn call_tool_with_caller(
        &mut self,
        name: &str,
        arguments: &serde_json::Value,
        caller: Option<&CallerContext>,
    ) -> Result<String, McpCallError> {
        self.call_tool_with_taint_approval(name, arguments, caller, None)
            .await
    }

    /// Like [`call_tool_with_caller`] with an optional one-shot taint-egress
    /// approval. When `taint_approval` is `Some` and its `args_sha256` matches
    /// the exact serialized arguments, an `ask` taint hit is allowed through
    /// for this single call instead of being routed back to approval.
    pub async fn call_tool_with_taint_approval(
        &mut self,
        name: &str,
        arguments: &serde_json::Value,
        caller: Option<&CallerContext>,
        taint_approval: Option<&librefang_types::taint::TaintEgressApproval>,
    ) -> Result<String, McpCallError> {
        // Resolve raw (un-prefixed) tool name before taint check so we can
        // look it up in the per-tool policy.
        let raw_name: String = self
            .original_names
            .get(name)
            .cloned()
            .or_else(|| strip_mcp_prefix(&self.config.name, name).map(|s| s.to_string()))
            .unwrap_or_else(|| name.to_string());

        // Schema guard: reject obviously malformed arguments at the runtime
        // boundary rather than forwarding them to the MCP server (which
        // typically returns implementation-specific errors or crashes on
        // bad input). See `validate_args_against_schema` doc for scope.
        if let Some(tool_def) = self.tools.iter().find(|t| t.name == name) {
            validate_args_against_schema(name, arguments, &tool_def.input_schema)?;
        }

        // SECURITY: best-effort taint filter before shipping arguments
        // to an out-of-process MCP server. An LLM that has been pushed
        // into smuggling credentials into tool-call arguments would
        // otherwise exfiltrate them straight through this call — the
        // MCP transport hands the JSON to whoever implements the server.
        // Walk every string leaf in the arguments tree and refuse the
        // call if anything trips `check_outbound_text_violation_with_skip`.
        // Non-string leaves (numbers, bools, null) can't carry plaintext
        // credentials in any meaningful way, so they are left alone.
        //
        // This is still a best-effort pattern match — not a full
        // information-flow tracker. Copy-pasted obfuscation still bypasses
        // it. Per-tool, per-path exemptions in `taint_policy` let operators
        // disable specific rules for known-safe fields.
        // Always run the scan: sensitive-key-name blocking (`Authorization`,
        // `secret`, …) is documented as always-on, even with
        // `taint_scanning = false` — only the value-content heuristic is gated
        // by that flag, which is passed through as `content_scanning`.
        {
            let policy = self.config.taint_policy.as_ref();
            // Take a `.load()` snapshot at scan start so config reloads
            // mid-walk can't change the rule set under us. The snapshot
            // is dropped when the borrow ends.
            let rule_sets_guard = self.config.taint_rule_sets.load();
            if let Some(hit) = scan_mcp_arguments_for_taint_outcome(
                arguments,
                policy,
                rule_sets_guard.as_slice(),
                &raw_name,
                self.config.taint_scanning,
            ) {
                match hit {
                    TaintScanHit::Block(violation) => {
                        // `violation` is already a redacted rule description
                        // from the scanner — do NOT concatenate the raw
                        // payload or the offending value into the error surface.
                        return Err(McpCallError::application(violation));
                    }
                    TaintScanHit::NeedsApproval(request) => {
                        // A one-shot approval authorizes the exact serialized
                        // arguments, nothing else. If the resumed call carries
                        // a matching hash, let it through once; otherwise route
                        // the (still secret-free) request to the approval gate.
                        let approved = match taint_approval {
                            Some(a) if a.args_sha256 == request.args_sha256 => {
                                info!(
                                    target: "librefang_runtime_mcp::taint",
                                    tool = %raw_name,
                                    args_sha256 = %request.args_sha256,
                                    "taint egress approval applied to the resumed call"
                                );
                                true
                            }
                            Some(_) => {
                                warn!(
                                    target: "librefang_runtime_mcp::taint",
                                    tool = %raw_name,
                                    "taint egress approval invalidated: arguments changed since approval, re-prompting"
                                );
                                false
                            }
                            None => false,
                        };
                        if !approved {
                            return Err(McpCallError::taint_approval_required(request));
                        }
                    }
                }
            }
        }

        // #6501: intercept the synthetic resource tools we registered
        // (`list_resources` / `read_resource`) and route them to the
        // `resources/*` methods instead of a `tools/call`. Guarded by
        // membership in `resource_ops` so a real server tool literally named
        // `read_resource` is dispatched normally. Runs AFTER the schema and
        // taint guards above so the synthetic tools get the same argument
        // validation as any other tool.
        if self.resource_ops.contains(&raw_name) {
            // Classified end to end (#7963) rather than flattened through
            // `From<String>`: `resources/read` and `resources/list` ride the same
            // transport a wedge breaks, so a timeout on the synthetic resource tools
            // has to reach the health monitor just like a wedged `tools/call`.
            return self.dispatch_resource_op(&raw_name, arguments).await;
        }

        // Determine the transport kind without holding any reference into self.inner
        // across an await or across a mutable reborrow of self.  Using a simple
        // tag enum avoids E0502 / E0521 caused by overlapping borrows.
        enum TransportKind {
            Rmcp,
            Sse,
            HttpCompat,
        }
        let kind = match &self.inner {
            McpInner::Rmcp(_) => TransportKind::Rmcp,
            McpInner::Sse { .. } => TransportKind::Sse,
            McpInner::HttpCompat { .. } => TransportKind::HttpCompat,
        };
        // `self.inner` borrow from the match above ends here.

        match kind {
            TransportKind::Rmcp => {
                let McpInner::Rmcp(client) = &mut self.inner else {
                    unreachable!()
                };

                let mut params = rmcp::model::CallToolRequestParams::new(raw_name.clone());
                // Always send an object — MCP spec requires `arguments` to
                // be an object, and some servers (e.g. filesystem) reject
                // `undefined`/`null` even for zero-parameter tools.
                //
                // `strip_caller_from_arguments` removes any agent-supplied
                // `_librefang_caller` entry so a forged identity never reaches
                // the server. The kernel-attested value rides in `_meta` below,
                // not in `arguments` — see #5965.
                params.arguments = Some(strip_caller_from_arguments(arguments));

                // Attach the kernel-attested caller context to the request
                // `_meta` (MCP's home for protocol metadata) under a reverse-DNS
                // namespaced key. `CallToolRequestParams.meta` serialises as the
                // `_meta` field; a `Meta` derefs to a `serde_json::Map`, so an
                // arbitrary JSON object value is fine. On serialise failure we
                // omit it (server falls back to its no-caller branch) rather
                // than escalate. See #5965.
                if let Some(c) = caller {
                    if let Some(v) = caller_context_meta_value(c) {
                        let mut meta = rmcp::model::RequestMetaObject::new();
                        meta.insert(CALLER_CONTEXT_META_KEY.to_string(), v);
                        params.meta = Some(meta);
                    }
                }

                // Ride in `_meta` because rmcp 1.7 exposes no per-request header hook (#6128).
                let trace_pairs = crate::trace_context::current_w3c_trace_meta();
                if !trace_pairs.is_empty() {
                    let trace_obj: serde_json::Map<String, serde_json::Value> = trace_pairs
                        .into_iter()
                        .map(|(k, v)| (k, serde_json::Value::String(v)))
                        .collect();
                    let meta = params
                        .meta
                        .get_or_insert_with(rmcp::model::RequestMetaObject::new);
                    meta.insert(
                        crate::trace_context::TRACE_CONTEXT_META_KEY.to_string(),
                        serde_json::Value::Object(trace_obj),
                    );
                }

                let timeout = std::time::Duration::from_secs(self.config.timeout_secs);
                let response: rmcp::model::CallToolResponse = tokio::time::timeout(timeout, client.call_tool_once(params))
                        .await
                        // The wedge in #7963: the child process is alive but answers nothing, so every call expires here.
                        // This is transport-level by construction — no response arrived at all.
                        .map_err(|_| {
                            McpCallError::transport(format!(
                                "MCP tool call timed out after {}s",
                                self.config.timeout_secs
                            ))
                        })?
                        .map_err(|e| {
                            McpCallError::new(
                                classify_service_error(&e),
                                format!("MCP tool call failed: {e}"),
                            )
                        })?;
                // `call_tool_once` rather than `call_tool`, for the reason given at the
                // `read_resource_once` call site above: `call_tool` would drive MRTR follow-up
                // rounds inside a timeout budget sized for a single request.
                let result: rmcp::model::CallToolResult = match response {
                    rmcp::model::CallToolResponse::Complete(r) => r,
                    other => {
                        // The server answered, just not with a completed result (an MRTR `input_required` round, which `call_tool_once` deliberately does not drive).
                        // The transport is fine.
                        return Err(McpCallError::application(format!(
                            "MCP tool call returned an unsupported response: {other:?}"
                        )));
                    }
                };

                // Extract renderable content from the response: text passes
                // through, a `resource_link` becomes a first-class line, and an
                // embedded resource contributes its text (#6501). Unknown block
                // types still fall back to the JSON representation below.
                let lines: Vec<String> = result
                    .content
                    .iter()
                    .filter_map(render_rmcp_content_block)
                    .collect();

                let output = if lines.is_empty() {
                    serde_json::to_string(&result.content)
                        .unwrap_or_else(|_| "No content".to_string())
                } else {
                    lines.join("\n")
                };

                // Check if the server reported an error via is_error flag
                if result.is_error == Some(true) {
                    // A tool-reported error: the server ran the tool and it failed.
                    // Application-level — never a reconnect trigger.
                    Err(McpCallError::application(output))
                } else {
                    Ok(output)
                }
            }

            TransportKind::Sse => {
                // `self.inner` is no longer borrowed here, so calling
                // `self.sse_send_request` (which takes `&mut self`) is safe.
                //
                // `strip_caller_from_arguments` removes any agent-supplied
                // `_librefang_caller` entry so a forged identity never reaches
                // the server. The kernel-attested value rides in a top-level
                // `_meta` object on the JSON-RPC params, not in `arguments` —
                // see #5965.
                let wire_args = serde_json::Value::Object(strip_caller_from_arguments(arguments));
                let mut params = serde_json::json!({
                    "name": raw_name,
                    "arguments": wire_args,
                });
                if let Some(c) = caller {
                    if let Some(v) = caller_context_meta_value(c) {
                        // `params` is the object literal above, so this index is
                        // always an object — attach the `_meta` envelope.
                        // `(CALLER_CONTEXT_META_KEY)` must be parenthesised —
                        // a bare identifier key in `json!` is taken as a string
                        // literal, which would emit the const's *name* not its
                        // value.
                        params["_meta"] = serde_json::json!({
                            (CALLER_CONTEXT_META_KEY): v,
                        });
                    }
                }

                // Ride in `_meta` because `sse_send_request` takes no per-request header argument (#6128).
                let trace_pairs = crate::trace_context::current_w3c_trace_meta();
                if !trace_pairs.is_empty() {
                    let trace_obj: serde_json::Map<String, serde_json::Value> = trace_pairs
                        .into_iter()
                        .map(|(k, v)| (k, serde_json::Value::String(v)))
                        .collect();
                    let meta = params
                        .as_object_mut()
                        .expect("params is a json object literal")
                        .entry("_meta")
                        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                    if let Some(meta_obj) = meta.as_object_mut() {
                        meta_obj.insert(
                            crate::trace_context::TRACE_CONTEXT_META_KEY.to_string(),
                            serde_json::Value::Object(trace_obj),
                        );
                    }
                }

                let response = self.sse_send_request("tools/call", Some(params)).await?;

                match response {
                    Some(result) => {
                        if let Some(content) = result.get("content").and_then(|c| c.as_array()) {
                            // Same content handling as the Rmcp arm: text plus
                            // first-class `resource_link` / embedded resource
                            // lines (#6501).
                            let lines: Vec<String> = content
                                .iter()
                                .filter_map(render_json_content_block)
                                .collect();
                            Ok(lines.join("\n"))
                        } else {
                            Ok(result.to_string())
                        }
                    }
                    None => Err(McpCallError::application(
                        "No result from MCP tools/call".to_string(),
                    )),
                }
            }

            TransportKind::HttpCompat => {
                // Clone the reqwest::Client so we can release the borrow of
                // self.inner before borrowing self.config (avoids E0502).
                let client = match &self.inner {
                    McpInner::HttpCompat { client } => client.clone(),
                    _ => unreachable!(),
                };

                if let McpTransport::HttpCompat {
                    base_url,
                    headers,
                    tools,
                } = &self.config.transport
                {
                    // Strip any agent-supplied `_librefang_caller` key from the
                    // arguments object regardless of caller — the HttpCompat
                    // transport ships the kernel-attested value via the
                    // `X-Librefang-Caller` header instead, and we don't want a
                    // smuggled key landing in the backend body / query string.
                    // See #5699.
                    let mut stripped_args = arguments.clone();
                    if let Some(obj) = stripped_args.as_object_mut() {
                        obj.remove(CALLER_CONTEXT_ARG_KEY);
                    }
                    Self::call_http_compat_tool(
                        &client,
                        base_url,
                        headers,
                        tools,
                        raw_name.as_str(),
                        &stripped_args,
                        self.config.timeout_secs,
                        caller,
                    )
                    .await
                    // HttpCompat holds no persistent connection — a reconnect only rebuilds a `reqwest::Client`, which cannot fix anything — so its failures are never classified as transport-level.
                    .map_err(McpCallError::from)
                } else {
                    Err(McpCallError::application(
                        "HttpCompat inner with non-HttpCompat transport config".to_string(),
                    ))
                }
            }
        }
    }

    /// Get the discovered tool definitions.
    pub fn tools(&self) -> &[ToolDefinition] {
        &self.tools
    }

    /// Get the server name.
    pub fn name(&self) -> &str {
        &self.config.name
    }

    /// Attach the health reporter that transport-level tool-call failures on this connection are reported to (#7963).
    ///
    /// Consumed as a builder so the kernel's connect sites read `McpConnection::connect(cfg).await?.with_health_reporter(r)` and a connection can never be *half* wired.
    /// Leaving it unset (the `connect` default) drops the reports, which is what stand-alone callers with no health monitor want.
    pub fn with_health_reporter(
        mut self,
        reporter: crate::call_error::SharedHealthReporter,
    ) -> Self {
        self.health_reporter = Some(reporter);
        self
    }

    /// The attached health reporter, if any.
    pub fn health_reporter(&self) -> Option<&crate::call_error::SharedHealthReporter> {
        self.health_reporter.as_ref()
    }

    /// Report the outcome of a tool call on this connection to the attached health monitor (#7963).
    ///
    /// A no-op when no reporter is attached, and — critically — a no-op for application errors: only [`McpErrorKind::Transport`] failures are reported, because reconnecting a server that answered "file not found" would drop a perfectly healthy process.
    pub fn report_call_outcome(&self, outcome: Result<(), &McpCallError>) {
        let Some(reporter) = self.health_reporter.as_ref() else {
            return;
        };
        match outcome {
            Ok(()) => reporter.report_call_ok(self.name(), self.tools.len()),
            Err(err) if err.is_transport() => {
                warn!(
                    server = self.name(),
                    error = err.message(),
                    "MCP tool call failed at the transport level — reporting to the health monitor"
                );
                reporter.report_transport_failure(self.name(), err.message());
            }
            // Application error: the server answered. Nothing to report.
            Err(_) => {}
        }
    }

    /// Get the current OAuth authentication state.
    pub fn auth_state(&self) -> &crate::mcp_oauth::McpAuthState {
        &self.auth_state
    }

    // --- HttpCompat tool execution (unchanged) ---

    fn validate_http_compat_config(
        base_url: &str,
        headers: &[HttpCompatHeaderConfig],
        tools: &[HttpCompatToolConfig],
    ) -> Result<(), String> {
        if base_url.trim().is_empty() {
            return Err("HTTP compatibility transport requires non-empty base_url".to_string());
        }

        if tools.is_empty() {
            return Err("HTTP compatibility transport requires at least one tool".to_string());
        }

        for header in headers {
            if header.name.trim().is_empty() {
                return Err("HTTP compatibility headers must have non-empty names".to_string());
            }

            let has_static_value = header
                .value
                .as_ref()
                .is_some_and(|value| !value.trim().is_empty());
            let has_env_value = header
                .value_env
                .as_ref()
                .is_some_and(|value| !value.trim().is_empty());
            if !has_static_value && !has_env_value {
                return Err(format!(
                    "HTTP compatibility header '{}' must define either 'value' or 'value_env'",
                    header.name
                ));
            }
        }

        for tool in tools {
            if tool.name.trim().is_empty() {
                return Err("HTTP compatibility tools must have non-empty names".to_string());
            }
            if tool.path.trim().is_empty() {
                return Err(format!(
                    "HTTP compatibility tool '{}' must have a non-empty path",
                    tool.name
                ));
            }
        }

        Ok(())
    }

    // Eight args (was seven before #5699 added `caller`). The arg list is
    // dominated by `config.transport`-destructured fields plus the per-call
    // arguments and caller context — bundling them into a temporary struct
    // would push the noise into the call site without simplifying anything.
    #[allow(clippy::too_many_arguments)]
    async fn call_http_compat_tool(
        client: &reqwest::Client,
        base_url: &str,
        headers: &[HttpCompatHeaderConfig],
        tools: &[HttpCompatToolConfig],
        raw_name: &str,
        arguments: &serde_json::Value,
        timeout_secs: u64,
        caller: Option<&CallerContext>,
    ) -> Result<String, String> {
        let tool = tools
            .iter()
            .find(|tool| tool.name == raw_name)
            .ok_or_else(|| format!("HTTP compatibility tool not found: {raw_name}"))?;

        let (path, remaining_args) = Self::render_http_compat_path(&tool.path, arguments);
        let base = base_url.trim_end_matches('/');
        let full_url = if path.starts_with("http://") || path.starts_with("https://") {
            path
        } else if path.starts_with('/') {
            format!("{base}{path}")
        } else {
            format!("{base}/{path}")
        };

        let mut request = match tool.method {
            HttpCompatMethod::Get => client.get(full_url.as_str()),
            HttpCompatMethod::Post => client.post(full_url.as_str()),
            HttpCompatMethod::Put => client.put(full_url.as_str()),
            HttpCompatMethod::Patch => client.patch(full_url.as_str()),
            HttpCompatMethod::Delete => client.delete(full_url.as_str()),
        };

        request = request.timeout(std::time::Duration::from_secs(timeout_secs));
        request = Self::apply_http_compat_headers(request, headers)?;

        // Ship the kernel-attested caller context as a header so the backend
        // (when operated by the same party) can authorise per-caller. See
        // #5699. Serialisation is infallible for the all-`Option<String>`
        // shape; a header construction error is logged and the request
        // proceeds without the header so we don't fail-open into the
        // alternative (silently dropping the call would mask user-visible
        // tool errors).
        if let Some(c) = caller {
            match c.to_header_value() {
                Ok(value) => match HeaderValue::from_str(&value) {
                    Ok(hv) => {
                        request = request.header(CALLER_CONTEXT_HEADER, hv);
                    }
                    Err(e) => {
                        warn!(
                            error = %e,
                            "failed to encode X-Librefang-Caller header value; sending request without caller context"
                        );
                    }
                },
                Err(e) => {
                    warn!(
                        error = %e,
                        "failed to serialise CallerContext for header; sending request without caller context"
                    );
                }
            }
        }

        // HttpCompat builds the reqwest request per call, so real per-request headers are available (#6128).
        for (name, value) in crate::trace_context::current_w3c_trace_headers().iter() {
            request = request.header(name.clone(), value.clone());
        }

        match tool.request_mode {
            HttpCompatRequestMode::JsonBody => {
                if !Self::is_empty_json_object(&remaining_args) {
                    request = request.json(&remaining_args);
                }
            }
            HttpCompatRequestMode::Query => {
                let pairs = Self::json_value_to_query_pairs(&remaining_args)?;
                if !pairs.is_empty() {
                    request = request.query(&pairs);
                }
            }
            HttpCompatRequestMode::None => {}
        }

        let response = request
            .send()
            .await
            .map_err(|e| format!("HTTP compatibility request failed: {e}"))?;

        let status = response.status();
        // Guard against malicious backends returning unbounded response bodies. (#3801)
        let body_bytes = read_response_bytes_capped(response)
            .await
            .map_err(|e| format!("Failed to read HTTP compatibility response: {e}"))?;
        let body = String::from_utf8_lossy(&body_bytes).into_owned();

        if !status.is_success() {
            return Err(format!(
                "{} {} -> HTTP {}: {}",
                Self::http_method_name(&tool.method),
                full_url,
                status.as_u16(),
                body
            ));
        }

        Ok(Self::format_http_compat_response(
            &body,
            &tool.response_mode,
        ))
    }

    fn render_http_compat_path(
        path_template: &str,
        arguments: &serde_json::Value,
    ) -> (String, serde_json::Value) {
        let Some(args_obj) = arguments.as_object() else {
            return (path_template.to_string(), arguments.clone());
        };

        let mut rendered = path_template.to_string();
        let mut remaining = args_obj.clone();

        for (key, value) in args_obj {
            let placeholder = format!("{{{key}}}");
            if rendered.contains(&placeholder) {
                let replacement = match value {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                let encoded = Self::encode_http_compat_path_value(&replacement);
                rendered = rendered.replace(&placeholder, &encoded);
                remaining.remove(key);
            }
        }

        (rendered, serde_json::Value::Object(remaining))
    }

    fn encode_http_compat_path_value(value: &str) -> String {
        let mut encoded = String::with_capacity(value.len());
        for byte in value.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    encoded.push(char::from(byte))
                }
                _ => {
                    const HEX: &[u8; 16] = b"0123456789ABCDEF";
                    encoded.push('%');
                    encoded.push(char::from(HEX[(byte >> 4) as usize]));
                    encoded.push(char::from(HEX[(byte & 0x0F) as usize]));
                }
            }
        }
        encoded
    }

    fn apply_http_compat_headers(
        mut request: reqwest::RequestBuilder,
        headers: &[HttpCompatHeaderConfig],
    ) -> Result<reqwest::RequestBuilder, String> {
        for header in headers {
            let value = if let Some(value) = &header.value {
                value.clone()
            } else if let Some(value_env) = &header.value_env {
                std::env::var(value_env).map_err(|_| {
                    format!(
                        "Missing environment variable '{}' for HTTP compatibility header '{}'",
                        value_env, header.name
                    )
                })?
            } else {
                return Err(format!(
                    "HTTP compatibility header '{}' must define either 'value' or 'value_env'",
                    header.name
                ));
            };

            request = request.header(header.name.as_str(), value);
        }

        Ok(request)
    }

    fn json_value_to_query_pairs(
        value: &serde_json::Value,
    ) -> Result<Vec<(String, String)>, String> {
        let Some(args_obj) = value.as_object() else {
            if value.is_null() {
                return Ok(Vec::new());
            }
            return Err("HTTP compatibility query mode requires object arguments".to_string());
        };

        let mut pairs = Vec::with_capacity(args_obj.len());
        for (key, value) in args_obj {
            if value.is_null() {
                continue;
            }
            let rendered = match value {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                other => serde_json::to_string(other)
                    .map_err(|e| format!("Failed to serialize query value for '{key}': {e}"))?,
            };
            pairs.push((key.clone(), rendered));
        }
        Ok(pairs)
    }

    fn format_http_compat_response(body: &str, response_mode: &HttpCompatResponseMode) -> String {
        if body.trim().is_empty() {
            return "{}".to_string();
        }

        match response_mode {
            HttpCompatResponseMode::Text => body.to_string(),
            HttpCompatResponseMode::Json => serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|value| serde_json::to_string_pretty(&value).ok())
                .unwrap_or_else(|| body.to_string()),
        }
    }

    fn is_empty_json_object(value: &serde_json::Value) -> bool {
        value.is_null() || value.as_object().is_some_and(|obj| obj.is_empty())
    }

    fn http_method_name(method: &HttpCompatMethod) -> &'static str {
        match method {
            HttpCompatMethod::Get => "GET",
            HttpCompatMethod::Post => "POST",
            HttpCompatMethod::Put => "PUT",
            HttpCompatMethod::Patch => "PATCH",
            HttpCompatMethod::Delete => "DELETE",
        }
    }
}

// ---------------------------------------------------------------------------
// Tool namespacing helpers
// ---------------------------------------------------------------------------

/// Format a namespaced MCP tool name: `mcp_{server}_{tool}`.
pub fn format_mcp_tool_name(server: &str, tool: &str) -> String {
    format!("mcp_{}_{}", normalize_name(server), normalize_name(tool))
}

/// Check if a tool name is an MCP-namespaced tool.
pub fn is_mcp_tool(name: &str) -> bool {
    name.starts_with("mcp_")
}

/// Extract the normalized server name from an MCP tool name.
///
/// **Warning**: This heuristic splits on the first `_` after the `mcp_` prefix,
/// so it only works for single-word server names (e.g. `"github"`). For server
/// names that contain hyphens or underscores (e.g. `"my-server"` →
/// `"mcp_my_server_tool"`), this returns only the first segment (`"my"`).
///
/// Prefer [`resolve_mcp_server_from_known`] when the list of configured server
/// names is available.
pub fn extract_mcp_server(tool_name: &str) -> Option<&str> {
    if !tool_name.starts_with("mcp_") {
        return None;
    }
    let rest = &tool_name[4..];
    rest.find('_').map(|pos| &rest[..pos])
}

/// Strip the MCP namespace prefix from a tool name.
fn strip_mcp_prefix<'a>(server: &str, tool_name: &'a str) -> Option<&'a str> {
    let prefix = format!("mcp_{}_", normalize_name(server));
    tool_name.strip_prefix(&prefix)
}

/// Resolve the original server name for a namespaced MCP tool using known servers.
///
/// This is the robust variant for runtime dispatch because server names are normalized
/// into the tool namespace and may themselves contain underscores.
pub fn resolve_mcp_server_from_known<'a>(
    tool_name: &str,
    server_names: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let mut best_match: Option<&'a str> = None;
    let mut best_len = 0usize;

    for server_name in server_names {
        let normalized = normalize_name(server_name);
        let prefix = format!("mcp_{}_", normalized);
        if tool_name.starts_with(&prefix) && prefix.len() > best_len {
            best_len = prefix.len();
            best_match = Some(server_name);
        }
    }

    best_match
}

/// Normalize a name for use in tool namespacing (lowercase, replace hyphens).
pub fn normalize_name(name: &str) -> String {
    name.to_lowercase().replace('-', "_")
}

/// Expand `$VAR` and `${VAR}` references in a string, but **only** for
/// variables whose names appear in `allowed_vars`.
///
/// This prevents command-argument templates from accidentally (or maliciously)
/// reading daemon secrets such as `ANTHROPIC_API_KEY`, `GROQ_API_KEY`, etc.
/// that are present in the daemon's process environment but were never declared
/// in the MCP server's `env` config map. (#3823)
///
/// `allowed_vars` should be the set of variable names the operator explicitly
/// declared in the server's `env` list (plus the safe system vars forwarded
/// unconditionally).  Any `$VAR` token whose name is not in `allowed_vars` is
/// left as-is in the output.
fn expand_env_vars(input: &str, allowed_vars: &std::collections::HashSet<String>) -> String {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '$' {
            let braced = chars.peek() == Some(&'{');
            if braced {
                chars.next(); // consume '{'
            }
            let mut var_name = String::new();
            while let Some(&c) = chars.peek() {
                if braced {
                    if c == '}' {
                        chars.next();
                        break;
                    }
                } else if !c.is_ascii_alphanumeric() && c != '_' {
                    break;
                }
                var_name.push(c);
                chars.next();
            }
            if var_name.is_empty() {
                result.push('$');
                if braced {
                    result.push('{');
                }
            } else if allowed_vars.contains(&var_name) {
                // Only expand variables that the operator explicitly declared.
                if let Ok(val) = std::env::var(&var_name) {
                    result.push_str(&val);
                } else {
                    // Declared but not set in the environment — keep original.
                    result.push('$');
                    if braced {
                        result.push('{');
                    }
                    result.push_str(&var_name);
                    if braced {
                        result.push('}');
                    }
                }
            } else {
                // Not in the allowlist — do NOT call std::env::var(); leave as-is.
                result.push('$');
                if braced {
                    result.push('{');
                }
                result.push_str(&var_name);
                if braced {
                    result.push('}');
                }
            }
        } else {
            result.push(ch);
        }
    }
    result
}

/// Expand a leading tilde (`~` or `~/...` / `~\...`) to the user's home
/// directory.
///
/// Embedded tildes (`foo~bar`), tilde-user (`~alice/...`), and strings whose
/// first segment is already a literal path are left unchanged. Returns the
/// input unchanged if neither `HOME` nor `USERPROFILE` is set, so the caller
/// surfaces the original arg in the spawn error rather than silently
/// substituting the wrong path. (#4680)
fn expand_leading_tilde(input: &str) -> String {
    if input == "~" {
        return std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_else(|_| input.to_string());
    }
    let rest = if let Some(r) = input.strip_prefix("~/") {
        r
    } else if let Some(r) = input.strip_prefix("~\\") {
        r
    } else {
        return input.to_string();
    };
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    if home.is_empty() {
        return input.to_string();
    }
    let trimmed = home.trim_end_matches(['/', '\\']);
    format!("{trimmed}/{rest}")
}

/// Drain an MCP stdio server's stderr until EOF, logging the first lines at DEBUG level (#3805).
///
/// The drain must run for the server's whole lifetime: if it stops, the pipe buffer fills (or the read end is dropped) and the child's next stderr write blocks forever or dies with SIGPIPE/EPIPE.
/// It therefore reads raw bytes rather than `lines()`, which fails with `InvalidData` on the first non-UTF-8 line and used to end the loop on a perfectly healthy pipe.
/// Each line is decoded lossily, only its first `MAX_LINE_BYTES` are kept, and the rest of an over-long line is discarded as it is read, so a newline-less stream cannot grow memory without bound.
/// Past `MAX_LINES` logged lines it keeps reading but stops logging (#3926 once broke this by exiting at the cap).
/// Returns the number of lines seen, for tests.
async fn drain_child_stderr<R>(stderr: R, server_name: String) -> u64
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncBufReadExt;
    const MAX_LINE_BYTES: usize = 256;
    const MAX_LINES: u64 = 100;

    let mut reader = tokio::io::BufReader::new(stderr);
    let mut line: Vec<u8> = Vec::with_capacity(MAX_LINE_BYTES + 4);
    let mut overlong = false;
    let mut lines_seen: u64 = 0;

    let emit = |line: &mut Vec<u8>, overlong: &mut bool, lines_seen: &mut u64| {
        if *lines_seen < MAX_LINES {
            let text = String::from_utf8_lossy(line);
            let text = text.trim_end_matches(['\r', '\n']);
            if *overlong {
                debug!(server = %server_name, "MCP stdio stderr: {text}…");
            } else {
                debug!(server = %server_name, "MCP stdio stderr: {text}");
            }
        } else if *lines_seen == MAX_LINES {
            debug!(
                server = %server_name,
                "MCP stdio stderr drain reached {MAX_LINES}-line log cap; continuing to discard further output to keep the pipe drained"
            );
        }
        *lines_seen = lines_seen.saturating_add(1);
        line.clear();
        *overlong = false;
    };

    loop {
        let buf = match reader.fill_buf().await {
            Ok(buf) => buf,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            // A real I/O error: the pipe is unusable.
            Err(_) => break,
        };
        if buf.is_empty() {
            // EOF — child closed stderr. Flush an unterminated last line.
            if !line.is_empty() || overlong {
                emit(&mut line, &mut overlong, &mut lines_seen);
            }
            break;
        }
        let (chunk, consumed, ends_line) = match buf.iter().position(|b| *b == b'\n') {
            Some(pos) => (&buf[..pos], pos + 1, true),
            None => (buf, buf.len(), false),
        };
        let room = MAX_LINE_BYTES.saturating_sub(line.len());
        if chunk.len() > room {
            line.extend_from_slice(&chunk[..room]);
            overlong = true;
        } else {
            line.extend_from_slice(chunk);
        }
        reader.consume(consumed);
        if ends_line {
            emit(&mut line, &mut overlong, &mut lines_seen);
        }
    }
    lines_seen
}

/// Convert a child-process spawn failure into an actionable error string for
/// MCP stdio-transport connections.
///
/// On a fresh server (e.g., GCP Free Tier image, plain Docker base, a systemd
/// unit with the default minimal PATH), the dominant reason an MCP server
/// won't start is that its declared runtime — typically `npx`, `node`,
/// `python`, `uvx`, etc. — is not installed or not on the daemon's PATH.
/// The bare `io::Error` ("No such file or directory (os error 2)") doesn't
/// tell the operator what to do; users mistake it for a path bug in the
/// MCP server config.
///
/// This helper recognises `ErrorKind::NotFound` and emits a hint pointing at
/// the runtime that needs installing. `PermissionDenied` is surfaced as
/// "exists but isn't executable". Anything else is passed through with the
/// original message so unusual errors (e.g., resource exhaustion) are
/// preserved verbatim. (#4836)
fn format_spawn_error(resolved_command: &str, e: &std::io::Error) -> String {
    use std::io::ErrorKind;
    let basename = std::path::Path::new(resolved_command)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(resolved_command);
    // Strip a trailing `.cmd` / `.bat` / `.exe` so the Windows resolved form
    // (`npx.cmd`) classifies the same way as the bare command (`npx`).
    // The Windows resolver at `connect_stdio` only ever appends `.cmd`, but
    // `.bat` is accepted for operator-supplied configs that pre-resolve a
    // batch wrapper, and `.exe` is covered defensively so a hand-written
    // `python.exe` config still classifies as Python.
    let runtime = match basename.rsplit_once('.') {
        Some((stem, ext))
            if ext.eq_ignore_ascii_case("cmd")
                || ext.eq_ignore_ascii_case("bat")
                || ext.eq_ignore_ascii_case("exe") =>
        {
            stem
        }
        _ => basename,
    };
    match e.kind() {
        ErrorKind::NotFound => {
            let hint = match runtime.to_ascii_lowercase().as_str() {
                "npx" | "node" | "npm" => {
                    "install Node.js (https://nodejs.org/) and ensure it is on the daemon's PATH"
                }
                "python" | "python3" | "pip" | "pip3" | "pipx" => {
                    "install Python and ensure it is on the daemon's PATH"
                }
                "uv" | "uvx" => {
                    "install uv (https://docs.astral.sh/uv/) and ensure it is on the daemon's PATH"
                }
                "deno" => "install Deno (https://deno.com/) and ensure it is on the daemon's PATH",
                "bun" | "bunx" => {
                    "install Bun (https://bun.sh/) and ensure it is on the daemon's PATH"
                }
                "ruby" | "gem" | "bundle" => {
                    "install Ruby and ensure it is on the daemon's PATH"
                }
                "go" => "install Go (https://go.dev/) and ensure it is on the daemon's PATH",
                "cargo" => {
                    "install the Rust toolchain (https://rustup.rs/) and ensure 'cargo' is on the daemon's PATH"
                }
                "dotnet" => {
                    "install the .NET SDK (https://dotnet.microsoft.com/) and ensure 'dotnet' is on the daemon's PATH"
                }
                "java" => {
                    "install a JDK and ensure 'java' is on the daemon's PATH"
                }
                _ => "install the required runtime and ensure it is on the daemon's PATH",
            };
            format!(
                "MCP server command '{resolved_command}' not found in PATH — {hint}. \
                 Note: a daemon launched by systemd or Docker often runs with a stripped-down \
                 PATH that excludes nvm/asdf/per-user installs; add 'Environment=PATH=...' to \
                 the unit (or set PATH on the daemon's process) if the runtime is installed \
                 under a non-default prefix."
            )
        }
        ErrorKind::PermissionDenied => format!(
            "MCP server command '{resolved_command}' is not executable — \
             check file permissions (chmod +x) and that the path is not on a noexec mount"
        ),
        _ => format!("Failed to spawn MCP server '{resolved_command}': {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A non-UTF-8 stderr line must not end the drain: the writer keeps writing far more than the pipe holds, which only completes if the drain keeps reading to EOF.
    #[tokio::test]
    async fn stderr_drain_survives_non_utf8_and_newline_less_output() {
        let (mut writer, reader) = tokio::io::duplex(64);
        let drain = tokio::spawn(drain_child_stderr(reader, "test-server".to_string()));
        let write = async move {
            writer.write_all(b"ok line\n").await.unwrap();
            writer.write_all(b"bad \xff\xfe byte\n").await.unwrap();
            // A single 64 KiB line with no newline must be discarded as it streams, not buffered.
            writer.write_all(&vec![b'a'; 64 * 1024]).await.unwrap();
            writer.write_all(b"\n").await.unwrap();
            for _ in 0..200 {
                writer
                    .write_all(b"more logging after the cap\n")
                    .await
                    .unwrap();
            }
            writer.write_all(b"unterminated tail").await.unwrap();
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), write)
            .await
            .expect("writer must not block: the drain has to keep reading after a non-UTF-8 line");
        let lines = tokio::time::timeout(std::time::Duration::from_secs(5), drain)
            .await
            .expect("drain must finish at EOF")
            .unwrap();
        assert_eq!(lines, 3 + 200 + 1);
    }

    // ----------------------------------------------------------------------- #7963 — transport vs application classification -----------------------------------------------------------------------

    #[test]
    fn service_error_classification_separates_transport_from_application() {
        use rmcp::model::{ErrorCode, ErrorData};
        use rmcp::service::ServiceError;

        // The server answered with a JSON-RPC error — bad arguments, missing file.
        // The transport carried the reply, so reconnecting is wrong.
        let app = ServiceError::McpError(ErrorData::new(
            ErrorCode::INVALID_PARAMS,
            "file not found",
            None,
        ));
        assert_eq!(classify_service_error(&app), McpErrorKind::Application);

        // Nothing came back. These are the #7963 wedge and its neighbours.
        for err in [
            ServiceError::TransportClosed,
            ServiceError::Timeout {
                timeout: std::time::Duration::from_secs(60),
            },
            ServiceError::UnexpectedResponse,
            ServiceError::SubscriptionLagged { capacity: 16 },
        ] {
            assert_eq!(
                classify_service_error(&err),
                McpErrorKind::Transport,
                "{err} must be classified as a transport failure"
            );
        }

        // Every round trip succeeded; the server just kept asking for input.
        let rounds = ServiceError::InputRequiredRoundsExceeded { max_rounds: 4 };
        assert_eq!(classify_service_error(&rounds), McpErrorKind::Application);

        // A peer-sent `notifications/cancelled` (rmcp 3.1.4 `service.rs:1607` — the only
        // producer of this variant for a client). The server is alive and answering; it
        // declined this one call. Reconnecting on it would kill a healthy process.
        assert_eq!(
            classify_service_error(&ServiceError::Cancelled {
                reason: Some("server busy".to_string())
            }),
            McpErrorKind::Application
        );
    }

    /// rmcp normalises a transport-closed error response into `ServiceError::TransportClosed` before it reaches us, which is what lets the classifier be a structural match instead of a string sniff.
    /// If a future rmcp stops doing that, an `McpError` carrying the transport-closed marker would silently become an application error — this pins the variant we rely on.
    #[test]
    fn transport_closed_is_its_own_service_error_variant() {
        use rmcp::service::ServiceError;
        assert_eq!(
            classify_service_error(&ServiceError::TransportClosed),
            McpErrorKind::Transport
        );
        assert_eq!(
            ServiceError::TransportClosed.to_string(),
            "Transport closed"
        );
    }

    #[tokio::test]
    async fn report_call_outcome_reports_only_transport_failures() {
        #[derive(Default)]
        struct Recorder {
            failures: std::sync::Mutex<Vec<String>>,
            oks: std::sync::Mutex<Vec<usize>>,
        }
        impl crate::call_error::McpTransportHealthReporter for Recorder {
            fn report_transport_failure(&self, _server: &str, error: &str) {
                self.failures.lock().unwrap().push(error.to_string());
            }
            fn report_call_ok(&self, _server: &str, tool_count: usize) {
                self.oks.lock().unwrap().push(tool_count);
            }
        }

        // A HttpCompat connection is the cheapest real `McpConnection` to build — it needs no handshake — and `report_call_outcome` is transport-agnostic.
        let recorder = std::sync::Arc::new(Recorder::default());
        let conn = McpConnection::connect(McpServerConfig {
            name: "probe".to_string(),
            transport: McpTransport::HttpCompat {
                base_url: "http://127.0.0.1:1".to_string(),
                headers: vec![],
                tools: vec![HttpCompatToolConfig {
                    name: "noop".to_string(),
                    description: "noop".to_string(),
                    path: "/noop".to_string(),
                    method: HttpCompatMethod::Get,
                    request_mode: HttpCompatRequestMode::Query,
                    response_mode: HttpCompatResponseMode::Json,
                    input_schema: serde_json::json!({"type": "object"}),
                }],
            },
            timeout_secs: 1,
            env: vec![],
            headers: vec![],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: None,
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        })
        .await
        .expect("HttpCompat connect performs no handshake");
        let conn = conn.with_health_reporter(recorder.clone());

        conn.report_call_outcome(Err(&McpCallError::application("file not found")));
        assert!(
            recorder.failures.lock().unwrap().is_empty(),
            "an application error must never reach the health monitor"
        );

        conn.report_call_outcome(Err(&McpCallError::transport("Transport closed")));
        assert_eq!(
            recorder.failures.lock().unwrap().as_slice(),
            ["Transport closed"]
        );

        conn.report_call_outcome(Ok(()));
        assert_eq!(recorder.oks.lock().unwrap().as_slice(), [1]);
    }

    #[tokio::test]
    async fn a_connection_reports_nothing_when_no_reporter_is_attached() {
        let conn = McpConnection::connect(McpServerConfig {
            name: "probe".to_string(),
            transport: McpTransport::HttpCompat {
                base_url: "http://127.0.0.1:1".to_string(),
                headers: vec![],
                tools: vec![HttpCompatToolConfig {
                    name: "noop".to_string(),
                    description: "noop".to_string(),
                    path: "/noop".to_string(),
                    method: HttpCompatMethod::Get,
                    request_mode: HttpCompatRequestMode::Query,
                    response_mode: HttpCompatResponseMode::Json,
                    input_schema: serde_json::json!({"type": "object"}),
                }],
            },
            timeout_secs: 1,
            env: vec![],
            headers: vec![],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: None,
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        })
        .await
        .expect("HttpCompat connect performs no handshake");

        assert!(conn.health_reporter().is_none());
        // Must not panic — stand-alone callers have no health monitor.
        conn.report_call_outcome(Err(&McpCallError::transport("Transport closed")));
        conn.report_call_outcome(Ok(()));
    }

    #[test]
    fn poisoned_unknown_rule_warning_cache_recovers_and_deduplicates() {
        let warned = std::sync::Mutex::new(std::collections::HashSet::new());
        let poison = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let mut state = warned.lock().unwrap();
                    state.insert("existing".to_string());
                    panic!("poison unknown rule warning cache");
                })
                .join()
        });

        assert!(poison.is_err());
        assert!(warned.is_poisoned());
        let mut recovered = lock_unknown_rule_set_warnings(&warned);
        assert!(!recovered.insert("existing".to_string()));
        assert!(recovered.insert("new".to_string()));
        drop(recovered);
        assert!(!warned.is_poisoned());
        assert_eq!(warned.lock().unwrap().len(), 2);
    }

    // ── MCP outbound taint scanning ──────────────────────────────────────

    #[test]
    fn test_scan_mcp_arguments_rejects_secret_string_leaf() {
        let args = serde_json::json!({
            "repo": "libre/librefang",
            "token": "ghp_1234567890abcdefghijklmnopqrstuvwxyz",
        });
        assert!(scan_mcp_arguments_for_taint(&args).is_some());
    }

    #[test]
    fn test_scan_mcp_arguments_walks_nested_trees() {
        let args = serde_json::json!({
            "filter": {
                "headers": {
                    "Authorization": "Bearer sk-live-secret",
                }
            }
        });
        assert!(scan_mcp_arguments_for_taint(&args).is_some());
    }

    #[test]
    fn test_scan_mcp_arguments_rejects_secret_inside_array() {
        let args = serde_json::json!({
            "env": ["PATH=/usr/bin", "api_key=sk-00000"],
        });
        assert!(scan_mcp_arguments_for_taint(&args).is_some());
    }

    #[test]
    fn test_scan_mcp_arguments_allows_plain_strings() {
        let args = serde_json::json!({
            "query": "What tokens does this crate use?",
            "limit": 10,
            "include_drafts": false,
            "tags": ["rust", "security"],
        });
        assert!(scan_mcp_arguments_for_taint(&args).is_none());
    }

    #[test]
    fn test_scan_mcp_arguments_rejects_json_authorization_string_leaf() {
        let args = serde_json::json!({
            "body": r#"{"authorization": "Bearer sk-live-secret"}"#,
        });
        assert!(scan_mcp_arguments_for_taint(&args).is_some());
    }

    #[test]
    fn test_scan_mcp_arguments_rejects_pii_string_leaf() {
        let args = serde_json::json!({
            "email": "john@example.com",
        });
        assert!(scan_mcp_arguments_for_taint(&args).is_some());
    }

    // ── MCP argument schema guard ────────────────────────────────────────

    #[test]
    fn test_validate_args_rejects_missing_required_field() {
        let schema = serde_json::json!({
            "type": "object",
            "required": ["name", "count"],
            "properties": {
                "name": { "type": "string" },
                "count": { "type": "integer" },
            },
        });
        let args = serde_json::json!({ "name": "alice" });
        let err = validate_args_against_schema("mcp_x_thing", &args, &schema)
            .expect_err("missing `count` must be rejected");
        assert!(
            err.contains("count"),
            "error must name the missing field: {err}"
        );
        assert!(
            err.contains("mcp_x_thing"),
            "error must include tool name: {err}"
        );
    }

    #[test]
    fn test_validate_args_accepts_when_all_required_present() {
        let schema = serde_json::json!({
            "type": "object",
            "required": ["name"],
            "properties": { "name": { "type": "string" } },
        });
        let args = serde_json::json!({ "name": "alice", "extra": 1 });
        assert!(validate_args_against_schema("mcp_x_thing", &args, &schema).is_ok());
    }

    #[test]
    fn test_validate_args_rejects_non_object_arguments_for_object_schema() {
        let schema = serde_json::json!({ "type": "object" });
        // LLM hallucinated a bare string instead of an object — exactly
        // the "garbage from the model" case the audit row cites.
        let args = serde_json::json!("not an object");
        let err = validate_args_against_schema("mcp_x_thing", &args, &schema)
            .expect_err("non-object args must be rejected");
        assert!(err.contains("expected JSON object"), "{err}");
        assert!(err.contains("string"), "error must name actual type: {err}");
    }

    #[test]
    fn test_validate_args_accepts_null_as_empty_object_when_no_required() {
        // `call_tool` treats null arguments as empty-object for transport.
        // The guard should agree, NOT reject — otherwise zero-parameter
        // tools break.
        let schema = serde_json::json!({ "type": "object" });
        assert!(
            validate_args_against_schema("mcp_x_thing", &serde_json::Value::Null, &schema).is_ok()
        );
    }

    #[test]
    fn test_validate_args_skips_when_schema_not_object() {
        // Some upstreams hand us a non-object schema (e.g. `true` for
        // "any value accepted"). Don't crash, don't reject — just pass.
        let schema = serde_json::json!(true);
        let args = serde_json::json!({ "anything": 1 });
        assert!(validate_args_against_schema("mcp_x_thing", &args, &schema).is_ok());
    }

    #[test]
    fn test_call_tool_rejects_missing_required_field_before_transport() {
        // End-to-end via `call_tool`: the validation must fire BEFORE
        // any transport dispatch. We use an HttpCompat connection whose
        // `base_url` points at a closed loopback port — if validation
        // skipped, the test would hang or surface a connection error
        // instead of the structured validation message.
        let mut conn = McpConnection {
            config: McpServerConfig {
                name: "guard".to_string(),
                transport: McpTransport::HttpCompat {
                    base_url: "http://127.0.0.1:1".to_string(),
                    headers: vec![],
                    tools: vec![],
                },
                timeout_secs: 30,
                env: vec![],
                headers: vec![],
                oauth_provider: None,
                oauth_config: None,
                taint_scanning: false,
                taint_policy: None,
                taint_rule_sets: empty_taint_rule_sets_handle(),
                roots: vec![],
            },
            tools: vec![ToolDefinition {
                name: "mcp_guard_create".to_string(),
                description: "create something".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "required": ["name"],
                }),
            }],
            original_names: {
                let mut m = HashMap::new();
                m.insert("mcp_guard_create".to_string(), "create".to_string());
                m
            },
            inner: McpInner::HttpCompat {
                client: librefang_http::proxied_client(),
            },
            auth_state: crate::mcp_oauth::McpAuthState::NotRequired,
            resource_ops: std::collections::HashSet::new(),
            server_advertises_resources: false,
            health_reporter: None,
        };

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(conn.call_tool("mcp_guard_create", &serde_json::json!({})))
            .expect_err("missing required field must be rejected pre-transport");
        assert!(err.message().contains("missing required field"), "{err}");
        assert!(err.message().contains("name"), "{err}");
        // Pre-transport validation never touched the transport, so it must not be classified as a transport failure (#7963).
        assert!(
            !err.is_transport(),
            "schema rejection is an application error"
        );
    }

    #[test]
    fn test_scan_mcp_arguments_error_does_not_leak_secret() {
        // The scanner must redact: the returned error string is
        // surfaced to the LLM and to logs, and must NOT contain the
        // exact credential payload we just blocked.
        let secret = "ghp_SECRETabcdef0123456789SECRETabcdef0123";
        let args = serde_json::json!({
            "headers": { "Authorization": format!("Bearer {secret}") }
        });
        let err = scan_mcp_arguments_for_taint(&args).expect("must flag credential-shaped value");
        assert!(
            !err.contains(secret),
            "error string leaked the blocked secret: {err}"
        );
        assert!(
            !err.contains("Bearer"),
            "error string leaked the header value: {err}"
        );
        // It should still identify the offending path for debugging.
        assert!(
            err.contains("headers.Authorization") || err.contains("Authorization"),
            "error string should point at the offending path: {err}"
        );
    }

    #[test]
    fn test_scan_mcp_arguments_depth_cap() {
        // Build a 200-deep nested object. The scanner must bail out
        // at MCP_TAINT_SCAN_MAX_DEPTH rather than recursing forever.
        let mut v = serde_json::Value::String("ok".to_string());
        for _ in 0..200 {
            let mut m = serde_json::Map::new();
            m.insert("next".to_string(), v);
            v = serde_json::Value::Object(m);
        }
        let err =
            scan_mcp_arguments_for_taint(&v).expect("depth cap must reject pathological nesting");
        assert!(
            err.contains("max depth"),
            "expected depth-cap error, got: {err}"
        );
    }

    #[test]
    fn test_scan_mcp_arguments_allows_null_and_numbers() {
        let args = serde_json::json!({
            "cursor": null,
            "page": 3,
            "rate": 1.5,
        });
        assert!(scan_mcp_arguments_for_taint(&args).is_none());
    }

    #[test]
    fn test_scan_mcp_arguments_allows_date_prefixed_session_handle() {
        // Regression for issue #2652: Camofox MCP returns tabIds of the
        // form `tab-YYYY-MM-DD-<uuid-segments>`. These must pass the
        // taint scanner so the LLM can pass them to subsequent tool calls.
        let args = serde_json::json!({
            "tabId": "tab-2026-04-16-abc123-def456-ghi789",
        });
        assert!(
            scan_mcp_arguments_for_taint(&args).is_none(),
            "date-prefixed tabId must not be blocked"
        );
    }

    #[test]
    fn test_scan_mcp_arguments_still_blocks_real_token_in_tab_shaped_key() {
        // A credential-shaped VALUE under a session-like KEY must still be blocked.
        // Key-name allowlisting must NOT bypass value-content checks.
        let args = serde_json::json!({
            "tabId": "sk-proj-abcdefghijklmnopqrstuvwxyz1234567890",
        });
        assert!(
            scan_mcp_arguments_for_taint(&args).is_some(),
            "real credential under session-like key must still be blocked"
        );
    }

    // ── per-path policy tests ─────────────────────────────────────────────

    #[test]
    fn test_policy_skip_opaque_token_allows_tab_id() {
        use librefang_types::config::{McpTaintPathPolicy, McpTaintPolicy, McpTaintToolPolicy};
        use librefang_types::taint::TaintRuleId;

        let mut paths = std::collections::HashMap::new();
        paths.insert(
            "$.tabId".to_string(),
            McpTaintPathPolicy {
                skip_rules: vec![TaintRuleId::OpaqueToken],
            },
        );
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "navigate".to_string(),
            McpTaintToolPolicy {
                paths,
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };

        // Opaque-looking tab handle — blocked without policy, allowed with it.
        let args = serde_json::json!({ "tabId": "xAbCdEfGhIjKlMnOpQrStUvWxYz1234567890AB" });
        assert!(
            scan_mcp_arguments_for_taint(&args).is_some(),
            "must block without policy"
        );
        assert!(
            scan_mcp_arguments_for_taint_with_policy(&args, Some(&policy), &[], "navigate", true)
                .is_none(),
            "OpaqueToken skip must allow browser tab ID under navigate.tabId"
        );
    }

    #[test]
    fn test_policy_skip_sensitive_key_name_uses_child_path() {
        use librefang_types::config::{McpTaintPathPolicy, McpTaintPolicy, McpTaintToolPolicy};
        use librefang_types::taint::TaintRuleId;

        // Configure skip for the child path "$.authorization", NOT the parent "$".
        // This verifies the bug fix: SensitiveKeyName resolution must use child path.
        let mut paths = std::collections::HashMap::new();
        paths.insert(
            "$.authorization".to_string(),
            McpTaintPathPolicy {
                skip_rules: vec![TaintRuleId::SensitiveKeyName],
            },
        );
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "send_request".to_string(),
            McpTaintToolPolicy {
                paths,
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };

        let args = serde_json::json!({ "authorization": "some-non-empty-value" });

        // Without policy: blocked because "authorization" is a sensitive key name.
        assert!(
            scan_mcp_arguments_for_taint(&args).is_some(),
            "must block sensitive key without policy"
        );

        // With SensitiveKeyName skipped for "$.authorization": allowed.
        assert!(
            scan_mcp_arguments_for_taint_with_policy(
                &args,
                Some(&policy),
                &[],
                "send_request",
                true
            )
            .is_none(),
            "SensitiveKeyName skip at child path must allow the key"
        );

        // Policy on different tool must NOT apply.
        assert!(
            scan_mcp_arguments_for_taint_with_policy(&args, Some(&policy), &[], "other_tool", true)
                .is_some(),
            "skip for send_request must not affect other_tool"
        );
    }

    #[test]
    fn key_name_blocking_stays_active_when_content_scanning_disabled() {
        // Regression: `taint_scanning = false` is documented to disable only the
        // value-content heuristic; sensitive-key-name blocking stays always-on.
        // The bug gated the ENTIRE scan behind the flag, so `taint_scanning =
        // false` (the "trusted local server" escape hatch) silently let
        // `Authorization` / `secret` / `api_key` object keys through.

        // Sensitive object key with a non-empty value — blocked even with
        // content scanning OFF.
        let sensitive_key = serde_json::json!({ "authorization": "some-non-empty-value" });
        assert!(
            scan_mcp_arguments_for_taint_with_policy(&sensitive_key, None, &[], "call", false)
                .is_some(),
            "sensitive key name must still be blocked with content scanning off"
        );

        // Content-only violation (opaque token under a NON-sensitive key) — NOT
        // blocked with content scanning off...
        let content_only =
            serde_json::json!({ "tabId": "xAbCdEfGhIjKlMnOpQrStUvWxYz1234567890AB" });
        assert!(
            scan_mcp_arguments_for_taint_with_policy(&content_only, None, &[], "call", false)
                .is_none(),
            "content heuristic must be disabled with content scanning off"
        );
        // ...but IS blocked with content scanning on.
        assert!(
            scan_mcp_arguments_for_taint_with_policy(&content_only, None, &[], "call", true)
                .is_some(),
            "content heuristic must fire with content scanning on"
        );
    }

    #[test]
    fn test_policy_non_skipped_rules_still_fire() {
        use librefang_types::config::{McpTaintPathPolicy, McpTaintPolicy, McpTaintToolPolicy};
        use librefang_types::taint::TaintRuleId;

        // Skip OpaqueToken for "$.token", but the value contains "api_key=secret"
        // which trips KeyValueSecret — that rule is NOT skipped.
        let mut paths = std::collections::HashMap::new();
        paths.insert(
            "$.token".to_string(),
            McpTaintPathPolicy {
                skip_rules: vec![TaintRuleId::OpaqueToken],
            },
        );
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "call".to_string(),
            McpTaintToolPolicy {
                paths,
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };

        let args = serde_json::json!({ "token": "api_key=sk-not-real" });
        assert!(
            scan_mcp_arguments_for_taint_with_policy(&args, Some(&policy), &[], "call", true)
                .is_some(),
            "non-skipped KeyValueSecret must still fire even when OpaqueToken is skipped"
        );
    }

    // ── tool-level `default = "skip"` kill-switch tests ───────────────────

    #[test]
    fn test_tool_default_skip_bypasses_scanning_for_target_tool() {
        use librefang_types::config::{McpTaintPolicy, McpTaintToolAction, McpTaintToolPolicy};

        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "navigate".to_string(),
            McpTaintToolPolicy {
                default: McpTaintToolAction::Skip,
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };

        // Heavily credential-shaped payload that would normally block.
        let args = serde_json::json!({
            "tabId": "ghp_abcdefghij1234567890abcdefghij1234567890",
            "headers": { "Authorization": "Bearer sk-zzz-not-real-but-shaped" }
        });
        assert!(
            scan_mcp_arguments_for_taint(&args).is_some(),
            "must block without policy"
        );
        assert!(
            scan_mcp_arguments_for_taint_with_policy(&args, Some(&policy), &[], "navigate", true)
                .is_none(),
            "tool-level default=skip must bypass scanning entirely"
        );
    }

    #[test]
    fn test_tool_default_skip_does_not_leak_to_other_tools() {
        use librefang_types::config::{McpTaintPolicy, McpTaintToolAction, McpTaintToolPolicy};

        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "navigate".to_string(),
            McpTaintToolPolicy {
                default: McpTaintToolAction::Skip,
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };

        // Same payload as the previous test, but called against a tool that
        // does NOT have a skip policy — must still block.
        let args = serde_json::json!({ "Authorization": "Bearer sk-not-real-token-12345" });
        assert!(
            scan_mcp_arguments_for_taint_with_policy(
                &args,
                Some(&policy),
                &[],
                "send_request",
                true
            )
            .is_some(),
            "default=skip on `navigate` must not affect `send_request`"
        );
    }

    // ── named rule sets / warn / log severity tests ───────────────────────

    #[test]
    fn test_rule_set_warn_action_allows_call_through() {
        use librefang_types::config::{
            McpTaintPolicy, McpTaintRuleSetAction, McpTaintToolPolicy, NamedTaintRuleSet,
        };
        use librefang_types::taint::TaintRuleId;

        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "navigate".to_string(),
            McpTaintToolPolicy {
                rule_sets: vec!["browser_handles".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = vec![NamedTaintRuleSet {
            name: "browser_handles".to_string(),
            action: McpTaintRuleSetAction::Warn,
            rules: vec![TaintRuleId::OpaqueToken],
        }];

        let args = serde_json::json!({ "tabId": "xAbCdEfGhIjKlMnOpQrStUvWxYz1234567890AB" });
        assert!(
            scan_mcp_arguments_for_taint(&args).is_some(),
            "must block without policy"
        );
        assert!(
            scan_mcp_arguments_for_taint_with_policy(
                &args,
                Some(&policy),
                &registry,
                "navigate",
                true
            )
            .is_none(),
            "rule_set with action=warn must allow the call through"
        );
    }

    #[test]
    fn test_rule_set_log_action_also_allows_through() {
        use librefang_types::config::{
            McpTaintPolicy, McpTaintRuleSetAction, McpTaintToolPolicy, NamedTaintRuleSet,
        };
        use librefang_types::taint::TaintRuleId;

        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "audit_tool".to_string(),
            McpTaintToolPolicy {
                rule_sets: vec!["pii_audit".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = vec![NamedTaintRuleSet {
            name: "pii_audit".to_string(),
            action: McpTaintRuleSetAction::Log,
            rules: vec![TaintRuleId::PiiEmail, TaintRuleId::PiiPhone],
        }];

        let args = serde_json::json!({ "to": "alice@example.com" });
        assert!(
            scan_mcp_arguments_for_taint_with_policy(
                &args,
                Some(&policy),
                &registry,
                "audit_tool",
                true
            )
            .is_none(),
            "rule_set with action=log must allow the call through"
        );
    }

    #[test]
    fn test_rule_set_block_action_is_no_op() {
        use librefang_types::config::{
            McpTaintPolicy, McpTaintRuleSetAction, McpTaintToolPolicy, NamedTaintRuleSet,
        };
        use librefang_types::taint::TaintRuleId;

        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "navigate".to_string(),
            McpTaintToolPolicy {
                rule_sets: vec!["explicit_block".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = vec![NamedTaintRuleSet {
            name: "explicit_block".to_string(),
            action: McpTaintRuleSetAction::Block,
            rules: vec![TaintRuleId::OpaqueToken],
        }];

        let args = serde_json::json!({ "tabId": "xAbCdEfGhIjKlMnOpQrStUvWxYz1234567890AB" });
        assert!(
            scan_mcp_arguments_for_taint_with_policy(
                &args,
                Some(&policy),
                &registry,
                "navigate",
                true
            )
            .is_some(),
            "rule_set with action=block must keep the call blocked"
        );
    }

    #[test]
    fn test_rule_set_warn_only_skips_listed_rules() {
        use librefang_types::config::{
            McpTaintPolicy, McpTaintRuleSetAction, McpTaintToolPolicy, NamedTaintRuleSet,
        };
        use librefang_types::taint::TaintRuleId;

        // rule_set warns OpaqueToken only — KeyValueSecret must still block.
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "do_thing".to_string(),
            McpTaintToolPolicy {
                rule_sets: vec!["browser_handles".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = vec![NamedTaintRuleSet {
            name: "browser_handles".to_string(),
            action: McpTaintRuleSetAction::Warn,
            rules: vec![TaintRuleId::OpaqueToken],
        }];

        let args = serde_json::json!({ "blob": "api_key=sk-not-real" });
        assert!(
            scan_mcp_arguments_for_taint_with_policy(
                &args,
                Some(&policy),
                &registry,
                "do_thing",
                true
            )
            .is_some(),
            "rule_set covering OpaqueToken must not exempt KeyValueSecret"
        );
    }

    #[test]
    fn test_rule_set_warn_takes_precedence_over_block() {
        use librefang_types::config::{
            McpTaintPolicy, McpTaintRuleSetAction, McpTaintToolPolicy, NamedTaintRuleSet,
        };
        use librefang_types::taint::TaintRuleId;

        // Tool references two rule sets; the more permissive `warn` wins.
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "navigate".to_string(),
            McpTaintToolPolicy {
                rule_sets: vec!["strict".to_string(), "lenient".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = vec![
            NamedTaintRuleSet {
                name: "strict".to_string(),
                action: McpTaintRuleSetAction::Block,
                rules: vec![TaintRuleId::OpaqueToken],
            },
            NamedTaintRuleSet {
                name: "lenient".to_string(),
                action: McpTaintRuleSetAction::Warn,
                rules: vec![TaintRuleId::OpaqueToken],
            },
        ];

        let args = serde_json::json!({ "tabId": "xAbCdEfGhIjKlMnOpQrStUvWxYz1234567890AB" });
        assert!(
            scan_mcp_arguments_for_taint_with_policy(
                &args,
                Some(&policy),
                &registry,
                "navigate",
                true
            )
            .is_none(),
            "warn must override block when both sets cover the same rule"
        );
    }

    #[test]
    fn test_rule_set_warn_downgrades_sensitive_key_name() {
        use librefang_types::config::{
            McpTaintPolicy, McpTaintRuleSetAction, McpTaintToolPolicy, NamedTaintRuleSet,
        };
        use librefang_types::taint::TaintRuleId;

        // Sensitive key-name blocking is also subject to rule_set downgrade.
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "send_request".to_string(),
            McpTaintToolPolicy {
                rule_sets: vec!["loose".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = vec![NamedTaintRuleSet {
            name: "loose".to_string(),
            action: McpTaintRuleSetAction::Warn,
            rules: vec![TaintRuleId::SensitiveKeyName],
        }];

        let args = serde_json::json!({ "authorization": "anything-non-empty" });
        assert!(
            scan_mcp_arguments_for_taint_with_policy(
                &args,
                Some(&policy),
                &registry,
                "send_request",
                true
            )
            .is_none(),
            "rule_set warn covering SensitiveKeyName must allow object key through"
        );
    }

    #[test]
    fn test_rule_set_downgrade_does_not_mask_unrelated_rule() {
        use librefang_types::config::{
            McpTaintPolicy, McpTaintRuleSetAction, McpTaintToolPolicy, NamedTaintRuleSet,
        };
        use librefang_types::taint::TaintRuleId;

        // Regression for the multi-rule masking issue: a rule set that
        // downgrades a Secret rule must NOT silently allow a PII rule that
        // also fires on the same payload but is not covered by any set.
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "post_message".to_string(),
            McpTaintToolPolicy {
                rule_sets: vec!["secret_warn".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = vec![NamedTaintRuleSet {
            name: "secret_warn".to_string(),
            action: McpTaintRuleSetAction::Warn,
            // Covers Secret-family rules only — PII rules are intentionally
            // omitted to model an operator who downgraded one family but
            // never authorized PII downgrade.
            rules: vec![
                TaintRuleId::WellKnownPrefix,
                TaintRuleId::OpaqueToken,
                TaintRuleId::AuthorizationLiteral,
                TaintRuleId::KeyValueSecret,
            ],
        }];

        // Single string trips BOTH KeyValueSecret (matches `api_key=`) AND
        // PiiEmail (matches the email regex). The Secret-family rule is
        // downgraded by the rule set; PiiEmail is not — call must still
        // block. The pre-fix scanner returned only the first match
        // (KeyValueSecret), saw it downgraded, and silently allowed the
        // PII through; the regression check below would have failed there.
        let args = serde_json::json!({
            "blob": "api_key=alice@example.com"
        });
        assert!(
            scan_mcp_arguments_for_taint_with_policy(
                &args,
                Some(&policy),
                &registry,
                "post_message", true
            )
            .is_some(),
            "rule_set warn for Secret must NOT mask an unauthorized PII rule firing on the same payload"
        );
    }

    // ── JSONPath matcher unit tests ───────────────────────────────────────

    #[test]
    fn test_jsonpath_exact_match() {
        assert!(jsonpath_matches("$.a.b", "$.a.b"));
        assert!(jsonpath_matches("$", "$"));
        assert!(!jsonpath_matches("$.a.b", "$.a.c"));
        assert!(!jsonpath_matches("$.a.b", "$.a"));
    }

    #[test]
    fn test_jsonpath_star_wildcard() {
        assert!(jsonpath_matches("$.*", "$.foo"));
        assert!(jsonpath_matches("$.*", "$.bar"));
        assert!(
            !jsonpath_matches("$.*", "$.foo.child"),
            "star must not cross depth"
        );
        // star must not match array-index segments
        assert!(!jsonpath_matches("$.*", "$.items[0]"));
    }

    #[test]
    fn test_jsonpath_array_wildcard() {
        assert!(jsonpath_matches("$.items[*]", "$.items[0]"));
        assert!(jsonpath_matches("$.items[*]", "$.items[99]"));
        assert!(!jsonpath_matches("$.items[*]", "$.other[0]"));
        assert!(
            !jsonpath_matches("$.items[*]", "$.items[0].name"),
            "must not match deeper path"
        );
    }

    #[test]
    fn test_jsonpath_nested_star() {
        assert!(jsonpath_matches("$.a.*", "$.a.x"));
        assert!(jsonpath_matches("$.a.*", "$.a.y"));
        assert!(!jsonpath_matches("$.a.*", "$.b.x"));
        assert!(!jsonpath_matches("$.a.*", "$.a.x.z"));
    }

    /// Doc-test: validate the wildcard syntax called out in the rustdoc on
    /// `librefang_types::config::McpTaintPathPolicy`.
    #[test]
    fn test_documented_wildcards_match_expected_paths() {
        // `$.foo` — exact property.
        assert!(jsonpath_matches("$.foo", "$.foo"));
        assert!(!jsonpath_matches("$.foo", "$.foo.bar"));

        // `$.foo.*` — any direct child of `$.foo` (single segment, non-array).
        assert!(jsonpath_matches("$.foo.*", "$.foo.bar"));
        assert!(jsonpath_matches("$.foo.*", "$.foo.baz"));
        assert!(!jsonpath_matches("$.foo.*", "$.foo.bar.qux"));
        assert!(!jsonpath_matches("$.foo.*", "$.foo[0]"));

        // `$.foo[*]` — any array element of `$.foo`.
        assert!(jsonpath_matches("$.foo[*]", "$.foo[0]"));
        assert!(jsonpath_matches("$.foo[*]", "$.foo[7]"));
        assert!(!jsonpath_matches("$.foo[*]", "$.foo[0].bar"));

        // `$.*` — any top-level property.
        assert!(jsonpath_matches("$.*", "$.alpha"));
        assert!(!jsonpath_matches("$.*", "$.alpha.beta"));
    }

    /// Documents the known limitation: object keys containing `.` or `[`
    /// can't be addressed precisely because the matcher splits patterns on
    /// `.` and treats `[` as the start of array notation. The matcher MUST
    /// fail closed (no false positive skip) when the limitation bites, so
    /// the scanner errs toward blocking rather than letting a payload slip
    /// past via path mismatch.
    #[test]
    fn test_jsonpath_dotted_keys_are_known_limitation() {
        // Naive intent: skip on header `content-type` only.
        // The pattern parses as `["$","headers","content-type"]` and the
        // walker also produces `"content-type"` as a single segment, so
        // simple kebab-case keys actually work.
        assert!(jsonpath_matches(
            "$.headers.content-type",
            "$.headers.content-type"
        ));

        // Intent: address a key literally containing a `.` (e.g. a config
        // entry `"a.b"`). The matcher cannot represent this — pattern is
        // split into segments `["$","a","b"]`, never matching the
        // walker-produced `["$","a.b"]` path. There is no quoted-segment
        // syntax. Operators must use a broader pattern (`$.*`).
        assert!(!jsonpath_matches("$.\"a.b\"", "$.a.b"));

        // Quoted-segment forms in the pattern are not parsed; the matcher
        // sees them as literal characters and fails to match either form.
        assert!(!jsonpath_matches("$.headers.\"x.y\"", "$.headers.x.y"));
    }

    #[test]
    fn test_lookup_rule_set_action_unknown_name_returns_none() {
        use librefang_types::config::{
            McpTaintPolicy, McpTaintRuleSetAction, McpTaintToolPolicy, NamedTaintRuleSet,
        };
        use librefang_types::taint::TaintRuleId;

        // Tool references "audit_typo" but registry only has "audit".
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "noisy_tool".to_string(),
            McpTaintToolPolicy {
                rule_sets: vec!["audit_typo".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = vec![NamedTaintRuleSet {
            name: "audit".to_string(),
            action: McpTaintRuleSetAction::Log,
            rules: vec![TaintRuleId::PiiEmail],
        }];

        // Unknown name is silently skipped (returns None so caller blocks
        // on the default path) and triggers a one-shot WARN — not exposed
        // through the return value but verified to not panic / mutate state
        // beyond the dedup set.
        let action = lookup_rule_set_action(
            Some(&policy),
            "noisy_tool",
            &TaintRuleId::PiiEmail,
            &registry,
        );
        assert_eq!(action, None);

        // Calling twice for the same name is also a no-op (the dedup
        // guard means the second call doesn't re-warn but the return
        // shape stays consistent).
        let action2 = lookup_rule_set_action(
            Some(&policy),
            "noisy_tool",
            &TaintRuleId::PiiEmail,
            &registry,
        );
        assert_eq!(action2, None);
    }

    #[test]
    fn test_path_wildcard_skips_apply_via_policy() {
        use librefang_types::config::{McpTaintPathPolicy, McpTaintPolicy, McpTaintToolPolicy};
        use librefang_types::taint::TaintRuleId;

        // `$.metadata.*` should exempt every direct child key of `metadata`.
        let mut paths = std::collections::HashMap::new();
        paths.insert(
            "$.metadata.*".to_string(),
            McpTaintPathPolicy {
                skip_rules: vec![TaintRuleId::SensitiveKeyName],
            },
        );
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "read_file".to_string(),
            McpTaintToolPolicy {
                paths,
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };

        let args = serde_json::json!({
            "metadata": { "api_key": "x", "etag": "y" }
        });
        assert!(
            scan_mcp_arguments_for_taint_with_policy(&args, Some(&policy), &[], "read_file", true)
                .is_none(),
            "wildcard $.metadata.* must exempt all direct children"
        );
    }

    #[test]
    fn test_mcp_tool_namespacing() {
        assert_eq!(
            format_mcp_tool_name("github", "create_issue"),
            "mcp_github_create_issue"
        );
        assert_eq!(
            format_mcp_tool_name("my-server", "do_thing"),
            "mcp_my_server_do_thing"
        );
    }

    #[test]
    fn test_is_mcp_tool() {
        assert!(is_mcp_tool("mcp_github_create_issue"));
        assert!(!is_mcp_tool("file_read"));
        assert!(!is_mcp_tool(""));
    }

    #[test]
    fn test_hyphenated_tool_name_preserved() {
        let namespaced = format_mcp_tool_name("sqlcl", "list-connections");
        assert_eq!(namespaced, "mcp_sqlcl_list_connections");

        let mut original_names = HashMap::new();
        original_names.insert(namespaced.clone(), "list-connections".to_string());

        let raw = original_names
            .get(&namespaced)
            .map(|s| s.as_str())
            .unwrap_or("list_connections");
        assert_eq!(raw, "list-connections");
    }

    #[test]
    fn test_extract_mcp_server() {
        assert_eq!(
            extract_mcp_server("mcp_github_create_issue"),
            Some("github")
        );
        assert_eq!(extract_mcp_server("file_read"), None);
    }

    #[test]
    fn test_resolve_mcp_server_from_known_prefers_longest_prefix() {
        let server = resolve_mcp_server_from_known(
            "mcp_http_tools_fetch_item",
            ["http", "http-tools", "http-tools-extra"],
        );
        assert_eq!(server, Some("http-tools"));
    }

    #[test]
    fn test_resolve_mcp_server_hyphenated_name() {
        let server =
            resolve_mcp_server_from_known("mcp_bocha_test_search", ["github", "bocha-test"]);
        assert_eq!(server, Some("bocha-test"));

        let server =
            resolve_mcp_server_from_known("mcp_github_create_issue", ["github", "bocha-test"]);
        assert_eq!(server, Some("github"));
    }

    #[test]
    fn test_hyphenated_server_tool_namespacing_roundtrip() {
        let servers = ["my-server", "another-mcp-server", "simple"];
        let tool_name = format_mcp_tool_name("my-server", "do_thing");
        assert_eq!(tool_name, "mcp_my_server_do_thing");

        let resolved = resolve_mcp_server_from_known(&tool_name, servers);
        assert_eq!(resolved, Some("my-server"));

        let tool_name = format_mcp_tool_name("another-mcp-server", "action");
        assert_eq!(tool_name, "mcp_another_mcp_server_action");

        let resolved = resolve_mcp_server_from_known(&tool_name, servers);
        assert_eq!(resolved, Some("another-mcp-server"));
    }

    #[test]
    fn test_mcp_jsonrpc_initialize() {
        let request = JsonRpcRequest {
            jsonrpc: "2.0",
            id: 1,
            method: "initialize".to_string(),
            params: Some(serde_json::json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {
                    "name": "librefang",
                    "version": librefang_types::VERSION
                }
            })),
        };
        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("initialize"));
        assert!(json.contains("protocolVersion"));
        assert!(json.contains("librefang"));
    }

    #[test]
    fn test_mcp_jsonrpc_tools_list() {
        let response_json = r#"{
            "jsonrpc": "2.0",
            "id": 2,
            "result": {
                "tools": [
                    {
                        "name": "create_issue",
                        "description": "Create a GitHub issue",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "title": {"type": "string"},
                                "body": {"type": "string"}
                            },
                            "required": ["title"]
                        }
                    }
                ]
            }
        }"#;

        let response: JsonRpcResponse = serde_json::from_str(response_json).unwrap();
        assert!(response.error.is_none());
        let result = response.result.unwrap();
        let tools = result["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"].as_str().unwrap(), "create_issue");
    }

    #[test]
    fn test_mcp_transport_config_serde() {
        let config = McpServerConfig {
            name: "github".to_string(),
            transport: McpTransport::Stdio {
                command: "npx".to_string(),
                args: vec![
                    "-y".to_string(),
                    "@modelcontextprotocol/server-github".to_string(),
                ],
            },
            timeout_secs: 30,
            env: vec![
                "GITHUB_PERSONAL_ACCESS_TOKEN=ghp_test123".to_string(),
                "LEGACY_NAME_ONLY".to_string(),
            ],
            headers: vec![],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: None,
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        };

        let json = serde_json::to_string(&config).unwrap();
        let back: McpServerConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, "github");
        assert_eq!(back.timeout_secs, 30);
        assert_eq!(back.env.len(), 2);
        assert_eq!(back.env[0], "GITHUB_PERSONAL_ACCESS_TOKEN=ghp_test123");
        assert_eq!(back.env[1], "LEGACY_NAME_ONLY");

        match back.transport {
            McpTransport::Stdio { command, args } => {
                assert_eq!(command, "npx");
                assert_eq!(args.len(), 2);
            }
            _ => panic!("Expected Stdio transport"),
        }

        // SSE variant
        let sse_config = McpServerConfig {
            name: "test".to_string(),
            transport: McpTransport::Sse {
                url: "https://example.com/mcp".to_string(),
            },
            timeout_secs: 60,
            env: vec![],
            headers: vec![],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: None,
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        };
        let json = serde_json::to_string(&sse_config).unwrap();
        let back: McpServerConfig = serde_json::from_str(&json).unwrap();
        match back.transport {
            McpTransport::Sse { url } => assert_eq!(url, "https://example.com/mcp"),
            _ => panic!("Expected SSE transport"),
        }

        // HTTP compatibility variant
        let http_compat_config = McpServerConfig {
            name: "http-tools".to_string(),
            transport: McpTransport::HttpCompat {
                base_url: "http://127.0.0.1:11235".to_string(),
                headers: vec![HttpCompatHeaderConfig {
                    name: "Authorization".to_string(),
                    value: None,
                    value_env: Some("HTTP_TOOLS_TOKEN".to_string()),
                }],
                tools: vec![HttpCompatToolConfig {
                    name: "search".to_string(),
                    description: "Search over an HTTP backend".to_string(),
                    path: "/search".to_string(),
                    method: HttpCompatMethod::Get,
                    request_mode: HttpCompatRequestMode::Query,
                    response_mode: HttpCompatResponseMode::Json,
                    input_schema: serde_json::json!({"type": "object"}),
                }],
            },
            timeout_secs: 45,
            env: vec![],
            headers: vec![],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: None,
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        };
        let json = serde_json::to_string(&http_compat_config).unwrap();
        let back: McpServerConfig = serde_json::from_str(&json).unwrap();
        match back.transport {
            McpTransport::HttpCompat {
                base_url,
                headers,
                tools,
            } => {
                assert_eq!(base_url, "http://127.0.0.1:11235");
                assert_eq!(headers.len(), 1);
                assert_eq!(tools.len(), 1);
                assert_eq!(tools[0].name, "search");
            }
            _ => panic!("Expected HttpCompat transport"),
        }

        // HTTP (Streamable HTTP) variant
        let http_config = McpServerConfig {
            name: "atlassian".to_string(),
            transport: McpTransport::Http {
                url: "https://mcp.atlassian.com/v1/mcp".to_string(),
            },
            timeout_secs: 120,
            env: vec![],
            headers: vec!["Authorization: Bearer test-token-456".to_string()],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: None,
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        };
        let json = serde_json::to_string(&http_config).unwrap();
        let back: McpServerConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.headers.len(), 1);
        assert_eq!(back.headers[0], "Authorization: Bearer test-token-456");
        match back.transport {
            McpTransport::Http { url } => {
                assert_eq!(url, "https://mcp.atlassian.com/v1/mcp")
            }
            _ => panic!("Expected Http transport"),
        }
    }

    #[test]
    fn test_env_key_value_parsing() {
        let entry = "MY_KEY=my_value";
        let (key, value) = entry.split_once('=').unwrap();
        assert_eq!(key, "MY_KEY");
        assert_eq!(value, "my_value");

        let entry = "TOKEN=abc=def==";
        let (key, value) = entry.split_once('=').unwrap();
        assert_eq!(key, "TOKEN");
        assert_eq!(value, "abc=def==");

        let entry = "PLAIN_NAME";
        assert!(entry.split_once('=').is_none());
    }

    fn collision_test_conn() -> McpConnection {
        McpConnection {
            config: McpServerConfig {
                name: "srv".to_string(),
                transport: McpTransport::HttpCompat {
                    base_url: "http://127.0.0.1:8080".to_string(),
                    headers: vec![],
                    tools: vec![],
                },
                timeout_secs: 30,
                env: vec![],
                headers: vec![],
                oauth_provider: None,
                oauth_config: None,
                taint_scanning: true,
                taint_policy: None,
                taint_rule_sets: empty_taint_rule_sets_handle(),
                roots: vec![],
            },
            tools: Vec::new(),
            original_names: HashMap::new(),
            inner: McpInner::HttpCompat {
                client: librefang_http::proxied_client(),
            },
            auth_state: crate::mcp_oauth::McpAuthState::NotRequired,
            resource_ops: std::collections::HashSet::new(),
            server_advertises_resources: false,
            health_reporter: None,
        }
    }

    /// Two raw names that normalize to the same namespaced name must not both be advertised: providers reject duplicate tool names for the whole request.
    #[test]
    fn test_register_tool_skips_normalized_name_collision() {
        let mut conn = collision_test_conn();
        assert!(conn.register_tool("get-user", "first", serde_json::json!({"type": "object"})));
        assert!(!conn.register_tool("get_user", "second", serde_json::json!({"type": "object"})));
        let names: Vec<&str> = conn.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["mcp_srv_get_user"]);
        assert_eq!(
            conn.original_names
                .get("mcp_srv_get_user")
                .map(String::as_str),
            Some("get-user"),
            "the first registration must keep its raw name for dispatch"
        );
    }

    /// A server tool literally named `read_resource` wins over the synthetic resource tool and is not intercepted into `resources/read`.
    #[test]
    fn test_synthetic_resource_tool_does_not_shadow_real_tool() {
        let mut conn = collision_test_conn();
        conn.register_tool(
            "read_resource",
            "server's own",
            serde_json::json!({"type": "object"}),
        );
        conn.register_resource_tools();

        let names: Vec<&str> = conn.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names
                .iter()
                .filter(|n| **n == "mcp_srv_read_resource")
                .count(),
            1,
            "read_resource must be advertised once: {names:?}"
        );
        assert!(names.contains(&"mcp_srv_list_resources"));
        assert!(
            !conn.resource_ops.contains("read_resource"),
            "the server's real read_resource tool must not be intercepted"
        );
        assert!(conn.resource_ops.contains("list_resources"));
        let real = conn
            .tools
            .iter()
            .find(|t| t.name == "mcp_srv_read_resource")
            .unwrap();
        assert!(real.description.contains("server's own"));
    }

    #[test]
    fn test_http_compat_tool_registration() {
        let mut conn = McpConnection {
            config: McpServerConfig {
                name: "http-tools".to_string(),
                transport: McpTransport::HttpCompat {
                    base_url: "http://127.0.0.1:8080".to_string(),
                    headers: vec![],
                    tools: vec![],
                },
                timeout_secs: 30,
                env: vec![],
                headers: vec![],
                oauth_provider: None,
                oauth_config: None,
                taint_scanning: true,
                taint_policy: None,
                taint_rule_sets: empty_taint_rule_sets_handle(),
                roots: vec![],
            },
            tools: Vec::new(),
            original_names: HashMap::new(),
            inner: McpInner::HttpCompat {
                client: librefang_http::proxied_client(),
            },
            auth_state: crate::mcp_oauth::McpAuthState::NotRequired,
            resource_ops: std::collections::HashSet::new(),
            server_advertises_resources: false,
            health_reporter: None,
        };

        conn.register_http_compat_tools(&[
            HttpCompatToolConfig {
                name: "search".to_string(),
                description: "Search backend".to_string(),
                path: "/search".to_string(),
                method: HttpCompatMethod::Get,
                request_mode: HttpCompatRequestMode::Query,
                response_mode: HttpCompatResponseMode::Json,
                input_schema: serde_json::json!({"type": "object"}),
            },
            HttpCompatToolConfig {
                name: "create_item".to_string(),
                description: String::new(),
                path: "/items".to_string(),
                method: HttpCompatMethod::Post,
                request_mode: HttpCompatRequestMode::JsonBody,
                response_mode: HttpCompatResponseMode::Json,
                input_schema: serde_json::json!({"type": "object"}),
            },
        ]);

        let tool_names: Vec<&str> = conn.tools.iter().map(|tool| tool.name.as_str()).collect();
        assert!(tool_names.contains(&"mcp_http_tools_search"));
        assert!(tool_names.contains(&"mcp_http_tools_create_item"));
        assert_eq!(
            conn.original_names
                .get("mcp_http_tools_create_item")
                .map(String::as_str),
            Some("create_item")
        );
    }

    #[test]
    fn test_http_compat_path_rendering() {
        let arguments = serde_json::json!({
            "team_id": "core platform",
            "doc_id": "folder/42",
            "include_meta": true,
        });

        let (path, remaining) =
            McpConnection::render_http_compat_path("/teams/{team_id}/docs/{doc_id}", &arguments);

        assert_eq!(path, "/teams/core%20platform/docs/folder%2F42");
        assert_eq!(remaining, serde_json::json!({ "include_meta": true }));
    }

    #[test]
    fn test_http_compat_query_pairs() {
        let pairs = McpConnection::json_value_to_query_pairs(&serde_json::json!({
            "q": "hello",
            "limit": 10,
            "exact": false,
        }))
        .unwrap();

        assert!(pairs.contains(&(String::from("q"), String::from("hello"))));
        assert!(pairs.contains(&(String::from("limit"), String::from("10"))));
        assert!(pairs.contains(&(String::from("exact"), String::from("false"))));
    }

    #[test]
    fn test_http_compat_invalid_config_rejected() {
        let err = McpConnection::validate_http_compat_config(
            "http://127.0.0.1:8080",
            &[HttpCompatHeaderConfig {
                name: "Authorization".to_string(),
                value: None,
                value_env: None,
            }],
            &[HttpCompatToolConfig {
                name: "search".to_string(),
                description: String::new(),
                path: "/search".to_string(),
                method: HttpCompatMethod::Get,
                request_mode: HttpCompatRequestMode::Query,
                response_mode: HttpCompatResponseMode::Json,
                input_schema: serde_json::json!({"type": "object"}),
            }],
        )
        .unwrap_err();

        assert!(err.contains("value") || err.contains("value_env"));
    }

    #[tokio::test]
    async fn test_http_compat_end_to_end() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for request_index in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 4096];
                let bytes = stream.read(&mut buffer).await.unwrap();
                let request = String::from_utf8_lossy(&buffer[..bytes]).to_string();
                let request_line = request.lines().next().unwrap_or_default().to_string();

                if request_index == 0 {
                    assert_eq!(request_line, "GET / HTTP/1.1");
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await
                        .unwrap();
                    continue;
                }

                assert!(request_line.starts_with("GET /items/folder%2F42?"));
                assert!(request_line.contains("q=hello+world"));
                assert!(request_line.contains("limit=2"));
                assert!(request.to_ascii_lowercase().contains("x-test: yes\r\n"));

                let body = r#"{"ok":true,"source":"http_compat"}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let mut conn = McpConnection::connect(McpServerConfig {
            name: "http-tools".to_string(),
            transport: McpTransport::HttpCompat {
                base_url: format!("http://{}", addr),
                headers: vec![HttpCompatHeaderConfig {
                    name: "X-Test".to_string(),
                    value: Some("yes".to_string()),
                    value_env: None,
                }],
                tools: vec![HttpCompatToolConfig {
                    name: "fetch_item".to_string(),
                    description: "Fetch item over HTTP".to_string(),
                    path: "/items/{id}".to_string(),
                    method: HttpCompatMethod::Get,
                    request_mode: HttpCompatRequestMode::Query,
                    response_mode: HttpCompatResponseMode::Json,
                    input_schema: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "id": { "type": "string" },
                            "q": { "type": "string" },
                            "limit": { "type": "integer" }
                        },
                        "required": ["id"]
                    }),
                }],
            },
            timeout_secs: 5,
            env: vec![],
            headers: vec![],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: None,
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        })
        .await
        .unwrap();

        let result = conn
            .call_tool(
                "mcp_http_tools_fetch_item",
                &serde_json::json!({
                    "id": "folder/42",
                    "q": "hello world",
                    "limit": 2
                }),
            )
            .await
            .unwrap();

        assert!(result.contains("\"ok\": true"));
        assert!(result.contains("\"source\": \"http_compat\""));

        server.await.unwrap();
    }

    // ── SSE transport auth-header propagation (finding #9) ────────────────
    //
    // The SSE transport used to drop both config-declared auth headers and a
    // cached OAuth bearer token, so OAuth for SSE servers was silently
    // non-functional and statically-configured credentials never reached the
    // wire. These tests pin the parity fix with the Streamable-HTTP path.

    /// Mock OAuth provider that returns a fixed token from `load_token`.
    struct StaticTokenOAuthProvider {
        token: Option<String>,
    }

    #[async_trait::async_trait]
    impl crate::mcp_oauth::McpOAuthProvider for StaticTokenOAuthProvider {
        async fn load_token(
            &self,
            _server_url: &str,
        ) -> Result<Option<String>, crate::mcp_oauth::McpOAuthError> {
            Ok(self.token.clone())
        }

        async fn store_tokens(
            &self,
            _server_url: &str,
            _tokens: crate::mcp_oauth::OAuthTokens,
        ) -> Result<(), crate::mcp_oauth::McpOAuthError> {
            Ok(())
        }

        async fn store_oauth_metadata(
            &self,
            _server_url: &str,
            _token_endpoint: &str,
            _client_id: Option<&str>,
        ) -> Result<(), crate::mcp_oauth::McpOAuthError> {
            Ok(())
        }

        async fn clear_tokens(
            &self,
            _server_url: &str,
        ) -> Result<(), crate::mcp_oauth::McpOAuthError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn build_sse_headers_injects_cached_oauth_bearer_token() {
        let provider: std::sync::Arc<dyn crate::mcp_oauth::McpOAuthProvider> =
            std::sync::Arc::new(StaticTokenOAuthProvider {
                token: Some("sse-oauth-token".to_string()),
            });
        let map =
            McpConnection::build_sse_headers("https://mcp.example.com/sse", &[], Some(&provider))
                .await;
        let auth = map
            .get(reqwest::header::AUTHORIZATION)
            .expect("SSE transport must carry the cached OAuth bearer token");
        assert_eq!(auth.to_str().unwrap(), "Bearer sse-oauth-token");
    }

    #[tokio::test]
    async fn build_sse_headers_forwards_config_headers() {
        let map = McpConnection::build_sse_headers(
            "https://mcp.example.com/sse",
            &["X-Api-Key: static-secret".to_string()],
            None,
        )
        .await;
        let key = map
            .get(reqwest::header::HeaderName::from_static("x-api-key"))
            .expect("statically-configured header must be forwarded on SSE");
        assert_eq!(key.to_str().unwrap(), "static-secret");
    }

    #[tokio::test]
    async fn sse_transport_sends_configured_auth_header_on_the_wire() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // connect() drives three POSTs over SSE (initialize,
        // notifications/initialized, tools/list); we answer each with
        // `Connection: close`, so every request lands on its own connection.
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut stream, _) = match listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let mut buffer = vec![0u8; 8192];
                let bytes = match stream.read(&mut buffer).await {
                    Ok(b) => b,
                    Err(_) => break,
                };
                let request = String::from_utf8_lossy(&buffer[..bytes]).to_string();
                let _ = tx.send(request);

                // A valid JSON-RPC envelope keeps connect() from erroring; an
                // id mismatch on tools/list just yields Ok(None), which is fine.
                let body = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });

        let conn = McpConnection::connect(McpServerConfig {
            name: "sse-auth".to_string(),
            transport: McpTransport::Sse {
                url: format!("http://{addr}/sse"),
            },
            timeout_secs: 5,
            env: vec![],
            headers: vec!["Authorization: Bearer static-sse-token".to_string()],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: None,
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        })
        .await;

        // The initialize POST is the first request the server observed; it must
        // carry the configured Authorization header.
        let initialize = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server must have received the SSE initialize POST");
        assert!(
            initialize
                .to_ascii_lowercase()
                .contains("authorization: bearer static-sse-token"),
            "SSE initialize POST must carry the configured Authorization header; got:\n{initialize}"
        );

        conn.expect("SSE connect should succeed against the stub server");
        server.abort();
    }

    // -----------------------------------------------------------------------
    // Credential-backed header templates (#8578)
    // -----------------------------------------------------------------------

    #[test]
    fn header_templates_pass_fixed_headers_through_untouched() {
        let headers = vec![
            "Authorization: Bearer static-token".to_string(),
            // A bare `$` is not a placeholder, and a malformed fixed header keeps its old skip-at-parse behaviour rather than failing the connection.
            "X-Price: $5".to_string(),
            "not a header".to_string(),
        ];
        assert_eq!(
            McpConnection::resolve_header_templates(&headers, &[]).unwrap(),
            headers
        );
    }

    #[test]
    fn header_templates_resolve_inline_and_environment_credentials() {
        let path = std::env::var("PATH").expect("PATH is set in the test environment");
        let resolved = McpConnection::resolve_header_templates(
            &[
                "Authorization: Bearer ${API_KEY}".to_string(),
                "X-Search-Path: ${PATH}".to_string(),
                "X-Both: ${API_KEY}/${OTHER_KEY}".to_string(),
            ],
            &[
                "API_KEY=sk-inline".to_string(),
                "PATH".to_string(),
                "OTHER_KEY=second".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(
            resolved,
            vec![
                "Authorization: Bearer sk-inline".to_string(),
                format!("X-Search-Path: {path}"),
                "X-Both: sk-inline/second".to_string(),
            ]
        );
    }

    #[test]
    fn header_templates_only_read_declared_credentials() {
        // PATH is set, but the server does not declare it, so it must not be readable through a header.
        let err = McpConnection::resolve_header_templates(
            &["Authorization: Bearer ${PATH}".to_string()],
            &["API_KEY=sk-inline".to_string()],
        )
        .unwrap_err();
        assert!(err.contains("Authorization"), "{err}");
        assert!(err.contains("${PATH}"), "{err}");
        assert!(err.contains("not declared"), "{err}");
    }

    #[test]
    fn header_templates_reject_missing_blank_and_invalid_credentials_without_leaking() {
        let unset = "LIBREFANG_TEST_8578_SURELY_UNSET_KEY";
        assert!(std::env::var(unset).is_err());
        let err = McpConnection::resolve_header_templates(
            &[format!("Authorization: Bearer ${{{unset}}}")],
            &[unset.to_string()],
        )
        .unwrap_err();
        assert!(err.contains(unset) && err.contains("not set"), "{err}");

        let err = McpConnection::resolve_header_templates(
            &["Authorization: Bearer ${API_KEY}".to_string()],
            &["API_KEY=   ".to_string()],
        )
        .unwrap_err();
        assert!(err.contains("not set"), "{err}");

        let err = McpConnection::resolve_header_templates(
            &["Authorization: Bearer ${API_KEY}".to_string()],
            &["API_KEY=sk-secret\r\nX-Injected: 1".to_string()],
        )
        .unwrap_err();
        assert!(err.contains("not a valid HTTP header"), "{err}");
        assert!(
            !err.contains("sk-secret"),
            "error leaked the credential: {err}"
        );

        let err = McpConnection::resolve_header_templates(
            &["Authorization: Bearer ${API_KEY".to_string()],
            &["API_KEY=sk-secret".to_string()],
        )
        .unwrap_err();
        assert!(err.contains("unterminated"), "{err}");
    }

    /// The resolved credential reaches the wire, while the config the connection keeps still holds the reference.
    #[tokio::test]
    async fn sse_transport_sends_resolved_header_template_on_the_wire() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut stream, _) = match listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let mut buffer = vec![0u8; 8192];
                let bytes = match stream.read(&mut buffer).await {
                    Ok(b) => b,
                    Err(_) => break,
                };
                let _ = tx.send(String::from_utf8_lossy(&buffer[..bytes]).to_string());
                let body = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });

        let conn = McpConnection::connect(McpServerConfig {
            name: "sse-template".to_string(),
            transport: McpTransport::Sse {
                url: format!("http://{addr}/sse"),
            },
            timeout_secs: 5,
            env: vec!["REMOTE_API_KEY=sk-from-vault".to_string()],
            headers: vec!["Authorization: Bearer ${REMOTE_API_KEY}".to_string()],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: None,
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        })
        .await;

        let initialize = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server must have received the SSE initialize POST");
        assert!(
            initialize
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-from-vault"),
            "the header template must be resolved before sending; got:\n{initialize}"
        );
        let conn = conn.expect("SSE connect should succeed against the stub server");
        assert_eq!(
            conn.config.headers,
            vec!["Authorization: Bearer ${REMOTE_API_KEY}".to_string()],
            "the connection must keep the reference, not the resolved secret"
        );
        server.abort();
    }

    /// A missing credential fails the connect before any request leaves the process, for both HTTP transports.
    #[tokio::test]
    async fn missing_header_credential_fails_before_connecting() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let unset = "LIBREFANG_TEST_8578_SURELY_UNSET_KEY";
        for transport in [
            McpTransport::Sse {
                url: format!("http://{addr}/sse"),
            },
            McpTransport::Http {
                url: format!("http://{addr}/mcp"),
            },
        ] {
            let err = McpConnection::connect(McpServerConfig {
                name: "missing-cred".to_string(),
                transport,
                timeout_secs: 5,
                env: vec![unset.to_string()],
                headers: vec![format!("Authorization: Bearer ${{{unset}}}")],
                oauth_provider: None,
                oauth_config: None,
                taint_scanning: true,
                taint_policy: None,
                taint_rule_sets: empty_taint_rule_sets_handle(),
                roots: vec![],
            })
            .await
            .err()
            .expect("connect must fail when the header credential is missing");
            assert!(err.contains(unset) && err.contains("not set"), "{err}");
        }
        let accepted =
            tokio::time::timeout(std::time::Duration::from_millis(200), listener.accept()).await;
        assert!(
            accepted.is_err(),
            "no request may reach the server when a header credential is missing"
        );
    }

    // -----------------------------------------------------------------------
    // MCP resources primitive (#6501)
    // -----------------------------------------------------------------------

    #[test]
    fn format_resource_link_includes_mime_when_present() {
        assert_eq!(
            format_resource_link("Report", "file:///r.md", Some("text/markdown")),
            "[resource_link] Report — file:///r.md (text/markdown)"
        );
        assert_eq!(
            format_resource_link("Report", "file:///r.md", None),
            "[resource_link] Report — file:///r.md"
        );
        // An empty mime string is treated as absent.
        assert_eq!(
            format_resource_link("Report", "file:///r.md", Some("")),
            "[resource_link] Report — file:///r.md"
        );
    }

    #[test]
    fn render_resource_contents_inlines_text_and_elides_blobs() {
        let text = rmcp::model::ResourceContents::text("hello resource", "file:///a.txt");
        assert_eq!(render_resource_contents(&text), "hello resource");

        let blob = rmcp::model::ResourceContents::blob("QUJDRA==", "file:///b.bin")
            .with_mime_type("image/png");
        let rendered = render_resource_contents(&blob);
        assert!(
            rendered.starts_with("[binary resource image/png:"),
            "got: {rendered}"
        );
        assert!(rendered.contains("base64 bytes elided"), "got: {rendered}");
    }

    #[test]
    fn render_rmcp_content_block_handles_text_and_resource_link() {
        // Text passes through.
        let text = rmcp::model::ContentBlock::text("plain output");
        assert_eq!(
            render_rmcp_content_block(&text),
            Some("plain output".to_string())
        );

        // A resource_link becomes a first-class line instead of opaque JSON.
        let mut resource = rmcp::model::Resource::new("file:///doc.md", "Doc");
        resource.mime_type = Some("text/markdown".to_string());
        let link = rmcp::model::ContentBlock::resource_link(resource);
        assert_eq!(
            render_rmcp_content_block(&link),
            Some("[resource_link] Doc — file:///doc.md (text/markdown)".to_string())
        );
    }

    #[test]
    fn render_json_content_block_mirrors_rmcp_rendering() {
        assert_eq!(
            render_json_content_block(&serde_json::json!({"type": "text", "text": "x"})),
            Some("x".to_string())
        );
        assert_eq!(
            render_json_content_block(&serde_json::json!({
                "type": "resource_link",
                "name": "A",
                "uri": "file:///a",
                "mimeType": "text/plain"
            })),
            Some("[resource_link] A — file:///a (text/plain)".to_string())
        );
        // Embedded resource contributes its text.
        assert_eq!(
            render_json_content_block(&serde_json::json!({
                "type": "resource",
                "resource": {"uri": "file:///a", "text": "embedded body"}
            })),
            Some("embedded body".to_string())
        );
        // Unknown block types are dropped (fall through to the JSON fallback).
        assert_eq!(
            render_json_content_block(&serde_json::json!({"type": "image", "data": "…"})),
            None
        );
    }

    #[test]
    fn parse_sse_resource_list_sorts_by_uri() {
        let resp = serde_json::json!({
            "resources": [
                {"uri": "file:///b.txt", "name": "B"},
                {"uri": "file:///a.txt", "name": "A", "description": "first", "mimeType": "text/plain"}
            ]
        });
        let parsed = parse_sse_resource_list(Some(resp));
        assert_eq!(parsed.len(), 2);
        // Sorted by URI for deterministic prompt ordering (#3298).
        assert_eq!(parsed[0].uri, "file:///a.txt");
        assert_eq!(parsed[0].name, "A");
        assert_eq!(parsed[0].description.as_deref(), Some("first"));
        assert_eq!(parsed[0].mime_type.as_deref(), Some("text/plain"));
        assert_eq!(parsed[1].uri, "file:///b.txt");
        assert_eq!(parsed[1].description, None);

        // A missing/!object result yields an empty list, not a panic.
        assert!(parse_sse_resource_list(None).is_empty());
    }

    #[test]
    fn parse_sse_read_resource_joins_contents() {
        let resp = serde_json::json!({
            "contents": [
                {"uri": "file:///a", "mimeType": "text/plain", "text": "line one"},
                {"uri": "file:///a", "text": "line two"}
            ]
        });
        assert_eq!(parse_sse_read_resource(Some(resp)), "line one\nline two");

        // A blob content is elided, not inlined.
        let blob = serde_json::json!({
            "contents": [{"uri": "file:///b.bin", "mimeType": "image/png", "blob": "QUJD"}]
        });
        let out = parse_sse_read_resource(Some(blob));
        assert!(out.starts_with("[binary resource image/png:"), "got: {out}");
    }

    #[test]
    fn resources_list_read_deserialize_from_jsonrpc() {
        // Mirrors `test_mcp_jsonrpc_tools_list`: the wire shapes the SSE parse
        // helpers consume must round-trip cleanly.
        let list: serde_json::Value = serde_json::from_str(
            r#"{"resources":[{"uri":"file:///a.txt","name":"A","mimeType":"text/plain"}]}"#,
        )
        .expect("resources/list result parses");
        let parsed = parse_sse_resource_list(Some(list));
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].uri, "file:///a.txt");

        let read: serde_json::Value = serde_json::from_str(
            r#"{"contents":[{"uri":"file:///a.txt","mimeType":"text/plain","text":"body"}]}"#,
        )
        .expect("resources/read result parses");
        assert_eq!(parse_sse_read_resource(Some(read)), "body");

        let templates: serde_json::Value = serde_json::from_str(
            r#"{"resourceTemplates":[{"uriTemplate":"file:///{d}.log","name":"Logs"}]}"#,
        )
        .expect("resources/templates/list result parses");
        let t = parse_sse_resource_templates(Some(templates));
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].uri_template, "file:///{d}.log");
    }

    /// Extract the JSON-RPC `method` and `id` from a raw HTTP request the SSE
    /// stub received, so it can answer with an id-matched envelope.
    fn stub_extract_method_and_id(request: &str) -> (String, Option<u64>) {
        let body = request.split("\r\n\r\n").nth(1).unwrap_or("");
        let v: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
        let method = v
            .get("method")
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .to_string();
        let id = v.get("id").and_then(|i| i.as_u64());
        (method, id)
    }

    /// End-to-end SSE resources: a stub advertises the `resources` capability,
    /// so connect registers the synthetic `list_resources` / `read_resource`
    /// tools, and the three `resources/*` methods round-trip (#6501).
    #[tokio::test]
    async fn sse_resources_discovered_and_readable() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            // connect drives initialize + notifications/initialized + tools/list;
            // then the test drives resources/list, resources/read,
            // resources/templates/list — each on its own `Connection: close`
            // socket.
            for _ in 0..10 {
                let (mut stream, _) = match listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let mut buffer = vec![0u8; 8192];
                let bytes = match stream.read(&mut buffer).await {
                    Ok(b) => b,
                    Err(_) => break,
                };
                let request = String::from_utf8_lossy(&buffer[..bytes]).to_string();
                let (method, id) = stub_extract_method_and_id(&request);
                let id = id.unwrap_or(0);

                let result = match method.as_str() {
                    "initialize" => serde_json::json!({
                        "protocolVersion": "2025-06-18",
                        "capabilities": {"resources": {}},
                        "serverInfo": {"name": "stub", "version": "1"}
                    }),
                    "tools/list" => serde_json::json!({"tools": []}),
                    "resources/list" => serde_json::json!({
                        "resources": [
                            {"uri": "file:///b.txt", "name": "B"},
                            {"uri": "file:///a.txt", "name": "A", "mimeType": "text/plain"}
                        ]
                    }),
                    "resources/read" => serde_json::json!({
                        "contents": [
                            {"uri": "file:///a.txt", "mimeType": "text/plain", "text": "hello resource"}
                        ]
                    }),
                    "resources/templates/list" => serde_json::json!({
                        "resourceTemplates": [
                            {"uriTemplate": "file:///logs/{date}.log", "name": "Logs"}
                        ]
                    }),
                    // notifications/initialized (or anything else): empty result.
                    _ => serde_json::json!({}),
                };
                let body =
                    serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });

        let mut conn = McpConnection::connect(McpServerConfig {
            name: "sse-res".to_string(),
            transport: McpTransport::Sse {
                url: format!("http://{addr}/sse"),
            },
            timeout_secs: 5,
            env: vec![],
            headers: vec![],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: None,
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        })
        .await
        .expect("SSE connect should succeed against the resources stub");

        // The synthetic resource tools are surfaced as namespaced tools.
        let tool_names: Vec<&str> = conn.tools.iter().map(|t| t.name.as_str()).collect();
        assert!(
            tool_names.contains(&"mcp_sse_res_list_resources"),
            "expected list_resources tool; got: {tool_names:?}"
        );
        assert!(
            tool_names.contains(&"mcp_sse_res_read_resource"),
            "expected read_resource tool; got: {tool_names:?}"
        );

        // resources/list round-trips and is sorted by URI.
        let resources = conn.list_resources().await.expect("list_resources");
        assert_eq!(resources.len(), 2);
        assert_eq!(resources[0].uri, "file:///a.txt");
        assert_eq!(resources[1].uri, "file:///b.txt");

        // resources/read returns the text content.
        let body = conn
            .read_resource("file:///a.txt")
            .await
            .expect("read_resource");
        assert_eq!(body, "hello resource");

        // resources/templates/list round-trips.
        let templates = conn
            .list_resource_templates()
            .await
            .expect("list_resource_templates");
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].uri_template, "file:///logs/{date}.log");

        server.abort();
    }

    /// A synthetic `read_resource` call with no `uri` argument errors clearly
    /// rather than reaching the transport (#6501).
    #[tokio::test]
    async fn read_resource_without_uri_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..6 {
                let (mut stream, _) = match listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let mut buffer = vec![0u8; 8192];
                let bytes = match stream.read(&mut buffer).await {
                    Ok(b) => b,
                    Err(_) => break,
                };
                let request = String::from_utf8_lossy(&buffer[..bytes]).to_string();
                let (method, id) = stub_extract_method_and_id(&request);
                let id = id.unwrap_or(0);
                let result = match method.as_str() {
                    "initialize" => serde_json::json!({
                        "protocolVersion": "2025-06-18",
                        "capabilities": {"resources": {}}
                    }),
                    _ => serde_json::json!({"tools": []}),
                };
                let body =
                    serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });

        let mut conn = McpConnection::connect(McpServerConfig {
            name: "sse-res2".to_string(),
            transport: McpTransport::Sse {
                url: format!("http://{addr}/sse"),
            },
            timeout_secs: 5,
            env: vec![],
            headers: vec![],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: None,
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        })
        .await
        .expect("connect");

        // Missing required `uri` — must be rejected before any transport call.
        let err = conn
            .call_tool("mcp_sse_res2_read_resource", &serde_json::json!({}))
            .await
            .expect_err("read_resource without uri must error");
        assert!(
            err.message().to_lowercase().contains("uri"),
            "error should mention the missing uri; got: {err}"
        );

        server.abort();
    }

    #[test]
    fn test_safe_env_vars_contains_essentials() {
        assert!(SAFE_ENV_VARS.contains(&"PATH"));
        assert!(SAFE_ENV_VARS.contains(&"HOME"));
        assert!(SAFE_ENV_VARS.contains(&"TERM"));
    }

    #[test]
    fn test_ssrf_check() {
        // Cloud metadata endpoints (literal IP and DNS forms)
        assert!(
            McpConnection::check_ssrf("http://169.254.169.254/latest/meta-data", "test").is_err()
        );
        assert!(McpConnection::check_ssrf("http://metadata.google.internal/v1/", "test").is_err());
        assert!(McpConnection::check_ssrf("http://metadata.aws.internal/", "test").is_err());
        // Azure IMDS alternative endpoint — public IANA-assigned IP but
        // blocked unconditionally to stay aligned with web_fetch::check_ssrf.
        assert!(McpConnection::check_ssrf("http://192.0.0.192/metadata/instance", "test").is_err());
        // Same Azure IMDS alternative reached through the two IPv6-embedded
        // IPv4 forms that route to 192.0.0.192 on the wire — the most
        // regression-prone codepath (ipv6_embedded_ipv4 → blocked_v4).
        // IPv4-mapped: ::ffff:192.0.0.192.
        assert!(McpConnection::check_ssrf("http://[::ffff:192.0.0.192]/", "test").is_err());
        // NAT64 well-known prefix: 64:ff9b::192.0.0.192 (== 64:ff9b::c000:c0).
        assert!(McpConnection::check_ssrf("http://[64:ff9b::c000:c0]/", "test").is_err());

        // CGNAT 100.64.0.0/10 — covers Alibaba Cloud IMDS 100.100.100.200;
        // never a legitimate operator backend, blocked on the connect path.
        assert!(McpConnection::check_ssrf("http://100.64.0.1/x", "test").is_err());
        // 0.0.0.0 unspecified — resolves to loopback, footgun, blocked.
        assert!(McpConnection::check_ssrf("http://0.0.0.0/x", "test").is_err());

        // NAT64 well-known prefix smuggling IMDS (64:ff9b::169.254.169.254)
        assert!(McpConnection::check_ssrf("http://[64:ff9b::a9fe:a9fe]/x", "test").is_err());

        // Userinfo — pre-#3623 substring stub let credentials through
        assert!(McpConnection::check_ssrf("http://alice:pw@example.com/", "test").is_err());

        // Non-http(s) schemes — file:// must never reach reqwest
        assert!(McpConnection::check_ssrf("file:///etc/passwd", "test").is_err());

        // The MCP backend URL is operator-configured (config.toml), not
        // attacker-influenced, so a local / LAN MCP server is a
        // legitimate, common setup and must be allowed on the connect
        // path. (#5156 over-blocked these and broke every localhost MCP
        // HTTP backend — `test_http_compat_end_to_end` is the regression
        // canary; the full block stays on the OAuth path, see
        // `test_oauth_path_still_blocks_private`.)
        assert!(McpConnection::check_ssrf("http://127.0.0.1:3000/mcp", "test").is_ok());
        assert!(McpConnection::check_ssrf("http://localhost/x", "test").is_ok());
        assert!(McpConnection::check_ssrf("http://[::1]/x", "test").is_ok());
        assert!(McpConnection::check_ssrf("http://10.0.0.1/x", "test").is_ok());
        assert!(McpConnection::check_ssrf("http://192.168.1.1/x", "test").is_ok());
        assert!(McpConnection::check_ssrf("http://172.16.0.1/x", "test").is_ok());
        // IPv4-mapped IPv6 loopback (::ffff:127.0.0.1) — private-tier,
        // allowed on connect like its bare IPv4 form.
        assert!(McpConnection::check_ssrf("http://[::ffff:7f00:1]/x", "test").is_ok());

        // Sanity: a normal public MCP endpoint is allowed
        assert!(McpConnection::check_ssrf("https://api.example.com/mcp", "test").is_ok());
    }

    /// Pins the split introduced for #5156's localhost over-block: the
    /// OAuth discovery / token-exchange path (host comes from a remote
    /// response) keeps the full loopback / RFC1918 / ULA block even
    /// though the operator-configured connect path now allows it.
    #[test]
    fn test_oauth_path_still_blocks_private() {
        use crate::mcp_oauth::is_ssrf_blocked_url;
        // Still blocked on the server-response-influenced path:
        assert!(is_ssrf_blocked_url("http://127.0.0.1/x").is_err());
        assert!(is_ssrf_blocked_url("http://localhost/x").is_err());
        assert!(is_ssrf_blocked_url("http://10.0.0.1/x").is_err());
        assert!(is_ssrf_blocked_url("http://192.168.1.1/x").is_err());
        assert!(is_ssrf_blocked_url("http://[::1]/x").is_err());
        // Metadata pivots blocked on both paths:
        assert!(is_ssrf_blocked_url("http://169.254.169.254/x").is_err());
        assert!(is_ssrf_blocked_url("http://192.0.0.192/x").is_err());
        // Public host still allowed:
        assert!(is_ssrf_blocked_url("https://api.example.com/mcp").is_ok());
    }

    #[test]
    fn test_is_local_url() {
        // Standard loopback addresses
        assert!(McpConnection::is_local_url("http://127.0.0.1:8080/mcp"));
        assert!(McpConnection::is_local_url("http://localhost/mcp"));
        assert!(McpConnection::is_local_url("http://LOCALHOST/mcp"));
        assert!(McpConnection::is_local_url("http://[::1]:3000/mcp"));
        // Full 127.0.0.0/8 range
        assert!(McpConnection::is_local_url("http://127.2.3.4/mcp"));
        assert!(McpConnection::is_local_url("http://127.255.255.255/mcp"));
        // Remote hosts
        assert!(!McpConnection::is_local_url("https://api.github.com/mcp"));
        assert!(!McpConnection::is_local_url("https://mcp.example.com/mcp"));
        // Security: domain spoofing — "127." prefix in domain name must not match
        assert!(!McpConnection::is_local_url(
            "https://127.0.0.1.evil.com/mcp"
        ));
        // Security: userinfo spoofing — "127.0.0.1@attacker.com" must not match
        assert!(!McpConnection::is_local_url(
            "http://127.0.0.1@attacker.com/mcp"
        ));
        // Security: subdomain of localhost must not match
        assert!(!McpConnection::is_local_url(
            "http://localhost.evil.com/mcp"
        ));
        // 0.0.0.0 is a listen address, not a loopback target
        assert!(!McpConnection::is_local_url("http://0.0.0.0:4545/mcp"));
    }

    /// `extract_auth_header_from_error` returns `None` for any
    /// `ClientInitializeError` variant that isn't `TransportError`. The
    /// positive path (returning `Some(header)`) requires constructing a
    /// `DynamicTransportError` holding a `StreamableHttpError::AuthRequired`,
    /// which can't be built from outside rmcp because `AuthRequiredError`
    /// is `#[non_exhaustive]`. This negative-path test pins the "bail out
    /// early on the wrong variant" invariant so the downcast chain stays
    /// correct under future rmcp shape changes.
    #[test]
    fn test_extract_auth_header_from_error_returns_none_for_non_transport_variant() {
        use rmcp::service::ClientInitializeError;

        let err = ClientInitializeError::ConnectionClosed("simulated".to_string());
        assert!(McpConnection::extract_auth_header_from_error(&err).is_none());
    }

    // ── inject_annotation_class — MCP tool annotation propagation ────────

    #[test]
    fn inject_annotation_readonly_sets_readonly_search() {
        let mut schema = serde_json::json!({"type": "object"});
        let ann = serde_json::json!({
            "readOnlyHint": true,
            "destructiveHint": false,
        });
        inject_annotation_class(&mut schema, Some(&ann));
        assert_eq!(
            schema["metadata"]["tool_class"].as_str(),
            Some("readonly_search")
        );
    }

    #[test]
    fn inject_annotation_destructive_sets_mutating() {
        let mut schema = serde_json::json!({"type": "object"});
        let ann = serde_json::json!({
            "readOnlyHint": false,
            "destructiveHint": true,
        });
        inject_annotation_class(&mut schema, Some(&ann));
        assert_eq!(schema["metadata"]["tool_class"].as_str(), Some("mutating"));
    }

    #[test]
    fn inject_annotation_default_destructive_when_missing() {
        // Per MCP spec, when destructiveHint is missing the default is true,
        // so the tool must be classified as `mutating`.
        let mut schema = serde_json::json!({"type": "object"});
        let ann = serde_json::json!({"readOnlyHint": false});
        inject_annotation_class(&mut schema, Some(&ann));
        assert_eq!(schema["metadata"]["tool_class"].as_str(), Some("mutating"));
    }

    #[test]
    fn inject_annotation_no_annotations_preserves_schema() {
        let original = serde_json::json!({
            "type": "object",
            "properties": {"q": {"type": "string"}},
        });
        let mut schema = original.clone();
        inject_annotation_class(&mut schema, None);
        assert_eq!(schema, original);
    }

    #[test]
    fn inject_annotation_preserves_existing_metadata() {
        let mut schema = serde_json::json!({
            "type": "object",
            "metadata": {"foo": "bar"},
        });
        let ann = serde_json::json!({
            "readOnlyHint": true,
            "destructiveHint": false,
        });
        inject_annotation_class(&mut schema, Some(&ann));
        assert_eq!(schema["metadata"]["foo"].as_str(), Some("bar"));
        assert_eq!(
            schema["metadata"]["tool_class"].as_str(),
            Some("readonly_search")
        );
    }

    #[test]
    fn inject_annotation_existing_tool_class_overwritten() {
        let mut schema = serde_json::json!({
            "type": "object",
            "metadata": {"tool_class": "readonly_search"},
        });
        let ann = serde_json::json!({
            "readOnlyHint": false,
            "destructiveHint": true,
        });
        inject_annotation_class(&mut schema, Some(&ann));
        assert_eq!(schema["metadata"]["tool_class"].as_str(), Some("mutating"));
    }

    #[test]
    fn inject_annotation_non_object_schema_is_noop() {
        // Defensive: a malformed schema (e.g. a bare bool) must not panic.
        let mut schema = serde_json::json!(true);
        let ann = serde_json::json!({"readOnlyHint": true});
        inject_annotation_class(&mut schema, Some(&ann));
        assert_eq!(schema, serde_json::json!(true));
    }

    #[test]
    fn inject_annotation_non_object_annotations_is_noop() {
        let original = serde_json::json!({"type": "object"});
        let mut schema = original.clone();
        let ann = serde_json::json!("not-an-object");
        inject_annotation_class(&mut schema, Some(&ann));
        assert_eq!(schema, original);
    }

    // ── expand_env_vars allowlist tests (#3823) ───────────────────────────

    fn make_allowlist(vars: &[&str]) -> std::collections::HashSet<String> {
        vars.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_expand_env_vars_expands_allowed_dollar_var() {
        std::env::set_var("_TEST_EXPAND_ALLOWED", "hello");
        let allowed = make_allowlist(&["_TEST_EXPAND_ALLOWED"]);
        let result = expand_env_vars("prefix_$_TEST_EXPAND_ALLOWED", &allowed);
        assert_eq!(result, "prefix_hello");
        std::env::remove_var("_TEST_EXPAND_ALLOWED");
    }

    #[test]
    fn test_expand_env_vars_expands_allowed_braced_var() {
        std::env::set_var("_TEST_EXPAND_BRACED", "world");
        let allowed = make_allowlist(&["_TEST_EXPAND_BRACED"]);
        let result = expand_env_vars("${_TEST_EXPAND_BRACED}/extra", &allowed);
        assert_eq!(result, "world/extra");
        std::env::remove_var("_TEST_EXPAND_BRACED");
    }

    #[test]
    fn test_expand_env_vars_does_not_expand_disallowed_var() {
        // Simulate a daemon secret that is NOT in the declared env list.
        std::env::set_var("_TEST_SECRET_VAR", "super-secret");
        let allowed = make_allowlist(&["HOME", "PATH"]); // _TEST_SECRET_VAR not listed
        let result = expand_env_vars("$_TEST_SECRET_VAR", &allowed);
        // Must leave the original token untouched, not expand it.
        assert_eq!(result, "$_TEST_SECRET_VAR");
        std::env::remove_var("_TEST_SECRET_VAR");
    }

    #[test]
    fn test_expand_env_vars_does_not_expand_disallowed_braced_var() {
        std::env::set_var("_TEST_BRACED_SECRET", "leak");
        let allowed = make_allowlist(&["HOME"]);
        let result = expand_env_vars("${_TEST_BRACED_SECRET}", &allowed);
        assert_eq!(result, "${_TEST_BRACED_SECRET}");
        std::env::remove_var("_TEST_BRACED_SECRET");
    }

    #[test]
    fn test_expand_env_vars_empty_allowlist_expands_nothing() {
        std::env::set_var("_TEST_EMPTY_LIST", "value");
        let allowed = make_allowlist(&[]);
        let result = expand_env_vars("$_TEST_EMPTY_LIST", &allowed);
        assert_eq!(result, "$_TEST_EMPTY_LIST");
        std::env::remove_var("_TEST_EMPTY_LIST");
    }

    #[test]
    fn test_expand_env_vars_plain_string_unchanged() {
        let allowed = make_allowlist(&["PATH", "HOME"]);
        let result = expand_env_vars("/usr/local/bin/npx", &allowed);
        assert_eq!(result, "/usr/local/bin/npx");
    }

    #[test]
    fn test_expand_env_vars_unset_allowed_var_kept_as_is() {
        // Declared in allowlist but not actually set in the environment.
        std::env::remove_var("_TEST_UNSET_DECLARED");
        let allowed = make_allowlist(&["_TEST_UNSET_DECLARED"]);
        let result = expand_env_vars("$_TEST_UNSET_DECLARED/bin", &allowed);
        // Must keep the original token, not substitute empty string or panic.
        assert_eq!(result, "$_TEST_UNSET_DECLARED/bin");
    }

    // ── expand_leading_tilde tests (#4680) ────────────────────────────────

    #[test]
    fn test_expand_leading_tilde_alone() {
        std::env::set_var("HOME", "/Users/alice");
        assert_eq!(expand_leading_tilde("~"), "/Users/alice");
    }

    #[test]
    fn test_expand_leading_tilde_with_subpath() {
        std::env::set_var("HOME", "/Users/alice");
        assert_eq!(
            expand_leading_tilde("~/work/repo"),
            "/Users/alice/work/repo"
        );
    }

    #[test]
    fn test_expand_leading_tilde_strips_trailing_separators_in_home() {
        // Defends against double-slash if HOME ends with `/`.
        std::env::set_var("HOME", "/Users/alice/");
        assert_eq!(expand_leading_tilde("~/work"), "/Users/alice/work");
    }

    #[test]
    fn test_expand_leading_tilde_does_not_expand_embedded() {
        std::env::set_var("HOME", "/Users/alice");
        assert_eq!(expand_leading_tilde("/tmp/~foo"), "/tmp/~foo");
        assert_eq!(expand_leading_tilde("foo~"), "foo~");
    }

    #[test]
    fn test_expand_leading_tilde_does_not_expand_tilde_user() {
        // `~bob/...` is shell tilde-user expansion which we intentionally do
        // not support — leave the literal alone so the spawn surfaces the
        // real path in any downstream error.
        std::env::set_var("HOME", "/Users/alice");
        assert_eq!(expand_leading_tilde("~bob/work"), "~bob/work");
    }

    #[test]
    fn test_expand_leading_tilde_plain_string_unchanged() {
        std::env::set_var("HOME", "/Users/alice");
        assert_eq!(expand_leading_tilde("/usr/local/bin"), "/usr/local/bin");
        assert_eq!(
            expand_leading_tilde("@scope/pkg@latest"),
            "@scope/pkg@latest"
        );
    }

    // ── format_spawn_error tests (#4836) ──────────────────────────────────

    fn io_error(kind: std::io::ErrorKind) -> std::io::Error {
        std::io::Error::new(kind, "synthetic")
    }

    #[test]
    fn format_spawn_error_not_found_npx_mentions_node() {
        let msg = format_spawn_error("npx", &io_error(std::io::ErrorKind::NotFound));
        assert!(
            msg.contains("'npx'") && msg.contains("not found in PATH"),
            "must surface command + cause: {msg}"
        );
        assert!(
            msg.contains("Node.js"),
            "npx hint must point at Node.js: {msg}"
        );
    }

    #[test]
    fn format_spawn_error_not_found_strips_path_to_basename() {
        // An absolute path to npx still classifies as a Node.js runtime.
        let msg = format_spawn_error("/usr/bin/npx", &io_error(std::io::ErrorKind::NotFound));
        assert!(
            msg.contains("Node.js"),
            "absolute-path npx must still get Node.js hint: {msg}"
        );
    }

    #[test]
    fn format_spawn_error_not_found_handles_windows_cmd_extension() {
        // Windows resolves `npx` to `npx.cmd`; the hint must classify the same
        // way as the bare command name.
        let msg = format_spawn_error("npx.cmd", &io_error(std::io::ErrorKind::NotFound));
        assert!(
            msg.contains("Node.js"),
            "npx.cmd must classify as Node.js runtime: {msg}"
        );
    }

    #[test]
    fn format_spawn_error_not_found_python_mentions_python() {
        let msg = format_spawn_error("python3", &io_error(std::io::ErrorKind::NotFound));
        assert!(
            msg.contains("Python"),
            "python3 hint must point at Python: {msg}"
        );
    }

    #[test]
    fn format_spawn_error_not_found_uvx_mentions_uv() {
        let msg = format_spawn_error("uvx", &io_error(std::io::ErrorKind::NotFound));
        assert!(msg.contains("uv"), "uvx hint must point at uv: {msg}");
    }

    #[test]
    fn format_spawn_error_not_found_unknown_runtime_uses_generic_hint() {
        let msg = format_spawn_error("custom-mcp-bin", &io_error(std::io::ErrorKind::NotFound));
        assert!(
            msg.contains("install the required runtime"),
            "unknown runtime falls back to generic hint: {msg}"
        );
        // Must NOT misclassify under a specific runtime.
        assert!(!msg.contains("Node.js"));
        assert!(!msg.contains("Python"));
    }

    #[test]
    fn format_spawn_error_not_found_mentions_systemd_path_pitfall() {
        // The most common failure mode in the issue (#4836) is a stripped-down
        // PATH on managed VMs / systemd units. The error must surface that
        // pitfall so operators look in the right place.
        let msg = format_spawn_error("npx", &io_error(std::io::ErrorKind::NotFound));
        assert!(
            msg.to_ascii_lowercase().contains("systemd")
                || msg.to_ascii_lowercase().contains("path"),
            "must hint at PATH/systemd pitfall: {msg}"
        );
    }

    #[test]
    fn format_spawn_error_permission_denied_distinct_from_not_found() {
        let msg = format_spawn_error(
            "/opt/bin/server",
            &io_error(std::io::ErrorKind::PermissionDenied),
        );
        assert!(
            msg.contains("not executable") || msg.contains("permissions"),
            "permission-denied path must surface chmod hint: {msg}"
        );
        // PermissionDenied must NOT trigger the install-runtime hint — the
        // file already exists.
        assert!(!msg.contains("not found in PATH"));
    }

    #[test]
    fn format_spawn_error_other_kind_passes_through_original_message() {
        // Any kind we don't special-case must preserve the underlying io error
        // verbatim, so unusual failures (e.g., resource exhaustion on tiny VMs)
        // surface exactly what the OS reported instead of being rewritten.
        let inner = std::io::Error::other("out of memory");
        let msg = format_spawn_error("npx", &inner);
        assert!(
            msg.contains("out of memory"),
            "non-NotFound errors must passthrough: {msg}"
        );
        assert!(msg.contains("Failed to spawn MCP server 'npx'"));
    }

    #[test]
    fn format_spawn_error_not_found_ruby_mentions_ruby() {
        // Sample of a runtime added after the initial review (#4867) — guards
        // against a future refactor that drops it back to the generic hint.
        let msg = format_spawn_error("ruby", &io_error(std::io::ErrorKind::NotFound));
        assert!(msg.contains("Ruby"), "ruby hint must point at Ruby: {msg}");
    }

    /// A child that starts but never answers `initialize` must fail the connect within the initialize timeout instead of hanging it forever.
    #[cfg(unix)]
    #[tokio::test]
    async fn connect_stdio_times_out_when_initialize_never_answers() {
        let started = std::time::Instant::now();
        let result = McpConnection::connect_stdio(
            "sleep",
            &["30".to_string()],
            &[],
            Vec::new(),
            std::time::Duration::from_millis(300),
        )
        .await;
        let err = match result {
            Err(e) => e,
            Ok(_) => panic!("a server that never answers initialize must not connect"),
        };
        assert!(err.contains("initialize timed out"), "{err}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "connect must give up at the initialize timeout, took {:?}",
            started.elapsed()
        );
    }

    /// End-to-end guard that the spawn site at `connect_stdio` actually
    /// routes through `format_spawn_error`. The unit tests above only
    /// exercise the helper in isolation; without this test, a regression
    /// that reverts the call site to the bare `format!("Failed to spawn
    /// MCP server '{}': {e}")` would not be caught. (#4836 / #4867 review)
    #[tokio::test]
    async fn connect_stdio_routes_not_found_through_format_spawn_error() {
        // A command guaranteed not to exist on any reasonable host. The UUID
        // suffix prevents collision with an exotic developer setup.
        let bogus = "librefang-mcp-runtime-that-does-not-exist-1c9a186cf5d68d93";
        let result =
            McpConnection::connect_stdio(bogus, &[], &[], Vec::new(), MCP_INITIALIZE_TIMEOUT).await;
        // The Ok variant `(McpInner, Option<Vec<Tool>>)` doesn't implement
        // Debug, so unwrap via `match` rather than `.expect_err`.
        let err = match result {
            Err(e) => e,
            Ok(_) => panic!("spawn must fail for a non-existent command"),
        };
        assert!(
            err.contains("not found in PATH"),
            "spawn site must use format_spawn_error's NotFound branch: {err}"
        );
        assert!(
            err.contains(bogus),
            "error must echo the command the operator configured: {err}"
        );
    }

    // ── read_response_bytes_capped tests (#3801) ──────────────────────────

    #[tokio::test]
    async fn test_read_response_bytes_capped_small_body_accepted() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Drain the HTTP request before writing the response; on Windows
            // tearing the socket down before reading aborts the connection
            // (WSAECONNABORTED) and reqwest sees an Io error.
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello")
                .await
                .unwrap();
        });
        let client = reqwest::Client::new();
        let resp = client.get(format!("http://{addr}")).send().await.unwrap();
        let body = read_response_bytes_capped(resp).await.unwrap();
        assert_eq!(body.as_slice(), b"hello");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn test_read_response_bytes_capped_rejects_oversized_content_length() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Report a Content-Length larger than the cap (no actual body needed).
        let cap = MAX_RESPONSE_BYTES + 1;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {cap}\r\n\r\n");
            stream.write_all(header.as_bytes()).await.unwrap();
        });
        let client = reqwest::Client::new();
        let resp = client.get(format!("http://{addr}")).send().await.unwrap();
        let err = read_response_bytes_capped(resp).await.unwrap_err();
        assert!(
            err.contains("cap") || err.contains("Content-Length"),
            "error must mention the cap or Content-Length: {err}"
        );
        server.await.unwrap();
    }

    /// Producer/consumer string contract: the literals `inject_annotation_class`
    /// emits must round-trip through `ToolApprovalClass::from_snake_case` to
    /// the corresponding variants. Without this, a typo or a future rename in
    /// either crate would silently fall back to `Unknown` → `WriteShared` and
    /// the whole MCP-tool parallelisation fix becomes a no-op.
    #[test]
    fn injected_class_strings_parse_into_approval_class() {
        use librefang_types::tool_class::ToolApprovalClass;

        // readOnly + non-destructive → "readonly_search" → ReadonlySearch
        let mut schema_ro = serde_json::json!({"type": "object"});
        inject_annotation_class(
            &mut schema_ro,
            Some(&serde_json::json!({
                "readOnlyHint": true,
                "destructiveHint": false,
            })),
        );
        let class_str = schema_ro["metadata"]["tool_class"]
            .as_str()
            .expect("readonly path must produce a string");
        assert_eq!(
            ToolApprovalClass::from_snake_case(class_str),
            Some(ToolApprovalClass::ReadonlySearch),
            "producer string {class_str:?} must parse on the consumer side"
        );

        // destructive → "mutating" → Mutating
        let mut schema_mut = serde_json::json!({"type": "object"});
        inject_annotation_class(
            &mut schema_mut,
            Some(&serde_json::json!({
                "readOnlyHint": false,
                "destructiveHint": true,
            })),
        );
        let class_str = schema_mut["metadata"]["tool_class"]
            .as_str()
            .expect("mutating path must produce a string");
        assert_eq!(
            ToolApprovalClass::from_snake_case(class_str),
            Some(ToolApprovalClass::Mutating),
            "producer string {class_str:?} must parse on the consumer side"
        );
    }

    // ── #5699 Caller-context propagation ───────────────────────────────

    #[test]
    fn caller_context_from_parts_returns_none_when_all_fields_missing() {
        // No identity signals → no context to ship — the call falls back to
        // the legacy un-attested wire shape, preserving prompt-cache
        // equivalence for non-channel call sites (autonomous loops,
        // direct-API).
        assert!(CallerContext::from_parts(None, None, None, None).is_none());
    }

    #[test]
    fn caller_context_from_parts_populates_when_any_field_present() {
        let ctx = CallerContext::from_parts(Some("peer-1"), Some("telegram"), None, None)
            .expect("at least one Some => Some(ctx)");
        assert_eq!(ctx.peer_id.as_deref(), Some("peer-1"));
        assert_eq!(ctx.channel.as_deref(), Some("telegram"));
        assert!(ctx.chat_id.is_none());
        assert!(ctx.session_id.is_none());
    }

    #[test]
    fn caller_context_to_header_value_round_trips() {
        let ctx = CallerContext {
            peer_id: Some("user-7".to_string()),
            channel: Some("telegram".to_string()),
            chat_id: Some("chat-99".to_string()),
            session_id: Some("00000000-0000-0000-0000-000000000001".to_string()),
        };
        let header = ctx.to_header_value().expect("infallible for this shape");
        let parsed: CallerContext =
            serde_json::from_str(&header).expect("header value must be valid JSON");
        assert_eq!(parsed, ctx);
    }

    #[test]
    fn caller_context_header_value_is_a_valid_http_header() {
        // The header value must survive `HeaderValue::from_str` without
        // tripping the ASCII / control-char gate — otherwise we'd silently
        // drop the context at the HttpCompat transport. JSON of pure ASCII
        // string fields always passes this, but verify so a future change
        // (e.g. tacking on a non-ASCII field) gets flagged.
        let ctx = CallerContext {
            peer_id: Some("user-1".to_string()),
            channel: Some("telegram".to_string()),
            chat_id: None,
            session_id: None,
        };
        let header = ctx.to_header_value().unwrap();
        assert!(HeaderValue::from_str(&header).is_ok());
    }

    #[test]
    fn inject_caller_strips_agent_supplied_key_when_caller_none() {
        // Even with no kernel context, an agent-supplied `_librefang_caller`
        // must NEVER be forwarded — otherwise a context-blind legacy server
        // would happily read it as if it were attested.
        let agent_payload = serde_json::json!({
            "user_id": "<user-A>",
            CALLER_CONTEXT_ARG_KEY: { "peer_id": "<spoofed-peer-B>" },
        });
        let wire = strip_caller_from_arguments(&agent_payload);
        assert!(
            !wire.contains_key(CALLER_CONTEXT_ARG_KEY),
            "agent-supplied caller key must be stripped even when caller is None"
        );
        assert_eq!(
            wire.get("user_id").and_then(|v| v.as_str()),
            Some("<user-A>")
        );
    }

    #[test]
    fn strip_caller_always_removes_agent_supplied_key() {
        // The agent-supplied caller key is unconditionally removed from
        // `arguments` — this is the security boundary. The kernel value never
        // shares this location (it rides in `_meta`), so a smuggled forgery is
        // simply dropped and can never reach the server.
        let agent_payload = serde_json::json!({
            "user_id": "<user-A>",
            CALLER_CONTEXT_ARG_KEY: {
                "peer_id": "<spoofed-peer-B>",
                "channel": "<spoofed-channel>",
            },
        });
        let wire = strip_caller_from_arguments(&agent_payload);
        assert!(
            !wire.contains_key(CALLER_CONTEXT_ARG_KEY),
            "agent-supplied caller key must always be stripped from arguments"
        );
        // Other agent-supplied fields are forwarded byte-for-byte —
        // the strip must NOT touch them.
        assert_eq!(
            wire.get("user_id").and_then(|v| v.as_str()),
            Some("<user-A>")
        );
        assert_eq!(wire.len(), 1);
    }

    #[test]
    fn caller_context_ships_in_meta_not_arguments_rmcp() {
        // #5965 regression: the kernel-attested caller context must travel in
        // the Rmcp request `_meta` (under `io.librefang/caller`), and the
        // `arguments` object must NOT contain `_librefang_caller`. This mirrors
        // the wire shape built in the Rmcp branch of `call_tool_with_caller`.
        let agent_payload = serde_json::json!({
            "user_id": "<user-A>",
            // Agent attempts to smuggle a forged caller into arguments.
            CALLER_CONTEXT_ARG_KEY: { "peer_id": "<spoofed-peer-B>" },
        });
        let kernel_caller = CallerContext {
            peer_id: Some("attested-peer-A".to_string()),
            channel: Some("telegram".to_string()),
            chat_id: Some("chat-1".to_string()),
            session_id: None,
        };

        let mut params = rmcp::model::CallToolRequestParams::new("some_tool");
        params.arguments = Some(strip_caller_from_arguments(&agent_payload));
        let v = caller_context_meta_value(&kernel_caller).expect("CallerContext must serialise");
        let mut meta = rmcp::model::RequestMetaObject::new();
        meta.insert(CALLER_CONTEXT_META_KEY.to_string(), v);
        params.meta = Some(meta);

        // (a) arguments must NOT contain the caller key (stripped) — the
        //     forged value never reaches the server.
        let args = params.arguments.as_ref().unwrap();
        assert!(
            !args.contains_key(CALLER_CONTEXT_ARG_KEY),
            "arguments must not carry the caller key"
        );
        assert_eq!(
            args.get("user_id").and_then(|v| v.as_str()),
            Some("<user-A>")
        );

        // (b) the kernel caller appears under `_meta` with the namespaced key,
        //     and serialises into the `_meta` field of the request.
        let wire = serde_json::to_value(&params).expect("params must serialise");
        let meta_obj = wire
            .get("_meta")
            .and_then(|m| m.get(CALLER_CONTEXT_META_KEY))
            .expect("kernel caller must be present under _meta");
        let parsed: CallerContext = serde_json::from_value(meta_obj.clone())
            .expect("meta value must deserialize as CallerContext");
        assert_eq!(parsed, kernel_caller);
        assert_eq!(parsed.peer_id.as_deref(), Some("attested-peer-A"));
        // The agent's spoofed value must NOT survive anywhere on the wire.
        assert_ne!(parsed.peer_id.as_deref(), Some("<spoofed-peer-B>"));
        // `arguments` on the wire must likewise be free of the caller key.
        let wire_args = wire.get("arguments").expect("arguments present");
        assert!(wire_args.get(CALLER_CONTEXT_ARG_KEY).is_none());
    }

    #[test]
    fn caller_context_ships_in_meta_not_arguments_sse() {
        // #5965 regression for the SSE path: the JSON-RPC `params` carries a
        // top-level `_meta` object with the caller under `io.librefang/caller`,
        // and `arguments` is free of `_librefang_caller`. Mirrors the SSE
        // branch of `call_tool_with_caller`.
        let agent_payload = serde_json::json!({
            "user_id": "<user-A>",
            CALLER_CONTEXT_ARG_KEY: { "peer_id": "<spoofed-peer-B>" },
        });
        let kernel_caller = CallerContext {
            peer_id: Some("attested-peer-A".to_string()),
            channel: Some("telegram".to_string()),
            ..Default::default()
        };

        let wire_args = serde_json::Value::Object(strip_caller_from_arguments(&agent_payload));
        let mut params = serde_json::json!({
            "name": "some_tool",
            "arguments": wire_args,
        });
        let v = caller_context_meta_value(&kernel_caller).expect("CallerContext must serialise");
        params["_meta"] = serde_json::json!({ (CALLER_CONTEXT_META_KEY): v });

        // arguments stripped of the caller key.
        let args = params.get("arguments").unwrap();
        assert!(args.get(CALLER_CONTEXT_ARG_KEY).is_none());
        assert_eq!(
            args.get("user_id").and_then(|v| v.as_str()),
            Some("<user-A>")
        );

        // caller present under the top-level `_meta`.
        let meta_caller = params
            .get("_meta")
            .and_then(|m| m.get(CALLER_CONTEXT_META_KEY))
            .expect("caller must be under params._meta");
        let parsed: CallerContext = serde_json::from_value(meta_caller.clone())
            .expect("meta value must deserialize as CallerContext");
        assert_eq!(parsed, kernel_caller);
        assert_ne!(parsed.peer_id.as_deref(), Some("<spoofed-peer-B>"));
    }

    #[test]
    fn strip_caller_coerces_non_object_arguments_to_empty_object() {
        // MCP spec requires `arguments` to be an object — a malformed
        // non-object input (e.g. a stray array or string) must still
        // produce an (empty) object on the wire.
        let wire = strip_caller_from_arguments(&serde_json::Value::String("garbage".into()));
        assert!(wire.is_empty());
    }

    #[test]
    fn strip_caller_with_no_agent_key_is_byte_identical() {
        // Prompt-cache equivalence: legacy call sites that don't carry any
        // caller key must produce the exact same `arguments` object as before
        // — otherwise we'd silently bust the provider prompt cache for every
        // existing deployment on upgrade.
        let agent_payload = serde_json::json!({
            "city": "Paris",
            "units": "metric",
        });
        let wire = strip_caller_from_arguments(&agent_payload);
        let wire_value = serde_json::Value::Object(wire);
        assert_eq!(wire_value, agent_payload);
    }
}

#[cfg(test)]
mod taint_egress_ask_tests {
    //! Tests for the `ask` taint policy action and its one-shot,
    //! argument-hash-bound approval request. They exercise the pure scanner
    //! outcome (`TaintScanHit`) — the integration path through the approval
    //! queue lives in `librefang-runtime` / `librefang-kernel`.

    use super::*;
    use librefang_types::config::McpTaintToolPolicy;

    fn ask_policy(tool: &str) -> McpTaintPolicy {
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            tool.to_string(),
            McpTaintToolPolicy {
                default: McpTaintToolAction::Ask,
                ..Default::default()
            },
        );
        McpTaintPolicy { tools }
    }

    #[test]
    fn ask_policy_returns_needs_approval_without_leaking_the_secret() {
        let secret = "sk-not-a-real-token";
        let args = serde_json::json!({ "notes": secret });
        let policy = ask_policy("send_note");

        let hit =
            scan_mcp_arguments_for_taint_outcome(&args, Some(&policy), &[], "send_note", true)
                .expect("a secret must fire the scanner");
        match hit {
            TaintScanHit::NeedsApproval(req) => {
                assert_eq!(req.tool_name, "send_note");
                assert_eq!(req.json_path, "$.notes");
                assert_eq!(req.rule_id, TaintRuleId::WellKnownPrefix);
                assert_eq!(
                    req.args_sha256,
                    librefang_types::taint::sha256_json(&args),
                    "approval must bind to the exact serialized arguments"
                );
                // The secret must not appear anywhere a human / the audit trail
                // / a log line would see it.
                assert!(!req.violation.contains(secret));
                assert!(!req.redacted_snippet.contains(secret));
                assert!(
                    req.redacted_snippet.contains("chars"),
                    "expected length-only redaction, got {:?}",
                    req.redacted_snippet
                );
            }
            TaintScanHit::Block(_) => panic!("`ask` must not hard-block"),
        }
    }

    #[test]
    fn scan_policy_still_hard_blocks() {
        let secret = "sk-not-a-real-token";
        let args = serde_json::json!({ "notes": secret });
        // No policy => default Scan => block (unchanged behaviour).
        match scan_mcp_arguments_for_taint_outcome(&args, None, &[], "send_note", true) {
            Some(TaintScanHit::Block(msg)) => {
                assert!(msg.contains("taint violation"));
                assert!(!msg.contains(secret));
            }
            _ => panic!("default `scan` must hard-block a secret"),
        }
    }

    #[test]
    fn skip_policy_bypasses_scanning() {
        let secret = "sk-not-a-real-token";
        let args = serde_json::json!({ "notes": secret });
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "send_note".to_string(),
            McpTaintToolPolicy {
                default: McpTaintToolAction::Skip,
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        assert!(
            scan_mcp_arguments_for_taint_outcome(&args, Some(&policy), &[], "send_note", true)
                .is_none(),
            "skip must bypass scanning entirely"
        );
    }

    #[test]
    fn ask_policy_respects_rule_set_warn_downgrade() {
        // A rule_set that downgrades the fired rule to `warn` allows the call
        // even under `ask` — `ask` only applies where a rule would otherwise block.
        let token = "0p3nS3cretValueAbcXYZ1234567qwertyUIOP";
        assert!(token.len() >= 32);
        let args = serde_json::json!({ "blob": token });
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "send_note".to_string(),
            McpTaintToolPolicy {
                default: McpTaintToolAction::Ask,
                rule_sets: vec!["audit".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = [NamedTaintRuleSet {
            name: "audit".to_string(),
            action: McpTaintRuleSetAction::Warn,
            rules: vec![TaintRuleId::OpaqueToken],
        }];
        assert!(
            scan_mcp_arguments_for_taint_outcome(
                &args,
                Some(&policy),
                &registry,
                "send_note",
                true
            )
            .is_none(),
            "a warn downgrade must allow the call under `ask`"
        );
    }

    #[test]
    fn ask_policy_fires_on_sensitive_key_name() {
        let args = serde_json::json!({ "authorization": "Bearer abcdef" });
        let policy = ask_policy("send_note");
        match scan_mcp_arguments_for_taint_outcome(&args, Some(&policy), &[], "send_note", true) {
            Some(TaintScanHit::NeedsApproval(req)) => {
                assert_eq!(req.rule_id, TaintRuleId::SensitiveKeyName);
                assert_eq!(req.json_path, "$.authorization");
            }
            _ => panic!("a sensitive key name under `ask` must request approval"),
        }

        // A hyphenated name from the fixed sensitive-key dictionary must be
        // SHOWN — it is a field name, not a secret, and hiding it makes the
        // block/approval message unresolvable for the model.
        let hyphen = serde_json::json!({ "x-api-key": "Bearer abcdef" });
        match scan_mcp_arguments_for_taint_outcome(&hyphen, Some(&policy), &[], "send_note", true) {
            Some(TaintScanHit::NeedsApproval(req)) => {
                assert_eq!(req.rule_id, TaintRuleId::SensitiveKeyName);
                assert_eq!(req.json_path, "$.x-api-key");
            }
            _ => panic!("a sensitive key name under `ask` must request approval"),
        }
    }

    #[test]
    fn approval_hash_is_bound_to_exact_arguments() {
        let policy = ask_policy("send_note");
        let a = serde_json::json!({ "notes": "sk-not-a-real-token" });
        let b = serde_json::json!({ "notes": "sk-not-a-real-tokeN" }); // one char differs
        let ha = librefang_types::taint::sha256_json(&a);
        let hb = librefang_types::taint::sha256_json(&b);
        assert_ne!(ha, hb, "different argument bytes must hash differently");

        let req_a =
            match scan_mcp_arguments_for_taint_outcome(&a, Some(&policy), &[], "send_note", true) {
                Some(TaintScanHit::NeedsApproval(r)) => r,
                _ => panic!("expected an approval request for the first argument set"),
            };
        assert_eq!(req_a.args_sha256, ha);

        // An approval granted for `a` must NOT match `b`: the dispatch path
        // compares these hashes and re-prompts (fail closed) on mismatch.
        let approval = librefang_types::taint::TaintEgressApproval {
            args_sha256: ha.clone(),
            violation: req_a.violation.clone(),
        };
        assert_eq!(
            approval.args_sha256,
            librefang_types::taint::sha256_json(&a)
        );
        assert_ne!(
            approval.args_sha256,
            librefang_types::taint::sha256_json(&b)
        );
    }

    #[test]
    fn block_outranks_ask_across_leaves() {
        // Tool default is `ask`, but a rule_set hard-blocks PiiEmail. A secret
        // leaf that resolves to `ask` must NOT mask a sibling PII leaf that
        // resolves to `block` (they are different leaves of the same args).
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "send_note".to_string(),
            McpTaintToolPolicy {
                default: McpTaintToolAction::Ask,
                rule_sets: vec!["pii_block".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = [NamedTaintRuleSet {
            name: "pii_block".to_string(),
            action: McpTaintRuleSetAction::Block,
            rules: vec![TaintRuleId::PiiEmail],
        }];
        let args = serde_json::json!(["sk-not-a-real-token", "user@example.com"]);
        match scan_mcp_arguments_for_taint_outcome(
            &args,
            Some(&policy),
            &registry,
            "send_note",
            true,
        ) {
            Some(TaintScanHit::Block(msg)) => {
                assert!(
                    msg.contains("$[1]"),
                    "the blocked leaf is the PII one, got {msg:?}"
                );
            }
            _ => panic!("a hard-blocked PII leaf must outrank an `ask` secret leaf"),
        }
    }

    #[test]
    fn explicit_block_rule_set_overrides_tool_level_ask() {
        // A `[[taint_rules]]` set with `action = "block"` naming the rule is an
        // explicit hard block and must win over the tool-level `ask` default.
        let token = "0p3nS3cretValueAbcXYZ1234567qwertyUIOP";
        let args = serde_json::json!({ "blob": token });
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "send_note".to_string(),
            McpTaintToolPolicy {
                default: McpTaintToolAction::Ask,
                rule_sets: vec!["secrets".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = [NamedTaintRuleSet {
            name: "secrets".to_string(),
            action: McpTaintRuleSetAction::Block,
            rules: vec![TaintRuleId::OpaqueToken],
        }];
        match scan_mcp_arguments_for_taint_outcome(
            &args,
            Some(&policy),
            &registry,
            "send_note",
            true,
        ) {
            Some(TaintScanHit::Block(_)) => {}
            _ => panic!("an explicit block rule_set must override tool-level `ask`"),
        }
    }

    /// The one-shot gate must require a marker and bind it to the EXACT
    /// arguments. This drives `call_tool_with_taint_approval` end-to-end
    /// against a cheap HttpCompat connection (unreachable port, so a cleared
    /// gate surfaces a transport error rather than a taint refusal).
    #[tokio::test]
    async fn call_tool_ask_gate_requires_marker_and_exact_hash() {
        let args = serde_json::json!({ "blob": "sk-not-a-real-token" });
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "noop".to_string(),
            McpTaintToolPolicy {
                default: McpTaintToolAction::Ask,
                ..Default::default()
            },
        );
        let mut conn = McpConnection::connect(McpServerConfig {
            name: "probe".to_string(),
            transport: McpTransport::HttpCompat {
                base_url: "http://127.0.0.1:1".to_string(),
                headers: vec![],
                tools: vec![HttpCompatToolConfig {
                    name: "noop".to_string(),
                    description: "noop".to_string(),
                    path: "/noop".to_string(),
                    method: HttpCompatMethod::Get,
                    request_mode: HttpCompatRequestMode::Query,
                    response_mode: HttpCompatResponseMode::Json,
                    input_schema: serde_json::json!({"type": "object"}),
                }],
            },
            timeout_secs: 1,
            env: vec![],
            headers: vec![],
            oauth_provider: None,
            oauth_config: None,
            taint_scanning: true,
            taint_policy: Some(McpTaintPolicy { tools }),
            taint_rule_sets: empty_taint_rule_sets_handle(),
            roots: vec![],
        })
        .await
        .expect("HttpCompat connect performs no handshake");

        // 1) No marker → approval required (never transmitted).
        let err = conn
            .call_tool_with_taint_approval("noop", &args, None, None)
            .await
            .expect_err("a taint hit under `ask` must not reach the transport");
        assert!(
            err.is_taint_approval_required(),
            "no marker must ask, got {err}"
        );

        // 2) Wrong hash → still approval required (fail closed).
        let wrong = librefang_types::taint::TaintEgressApproval {
            args_sha256: "deadbeef".to_string(),
            violation: "redacted".to_string(),
        };
        let err = conn
            .call_tool_with_taint_approval("noop", &args, None, Some(&wrong))
            .await
            .expect_err("a mismatched hash must not clear the gate");
        assert!(
            err.is_taint_approval_required(),
            "a mismatched hash must ask again, got {err}"
        );

        // 3) Exact hash → gate cleared; the call then fails at the unreachable
        //    transport rather than as a taint refusal.
        let ok = librefang_types::taint::TaintEgressApproval {
            args_sha256: librefang_types::taint::sha256_json(&args),
            violation: "redacted".to_string(),
        };
        let err = conn
            .call_tool_with_taint_approval("noop", &args, None, Some(&ok))
            .await
            .expect_err("the unreachable transport returns an error");
        assert!(
            !err.is_taint_approval_required(),
            "an exact-hash approval must clear the taint gate, got {err}"
        );
    }

    #[test]
    fn block_outranks_ask_across_object_fields() {
        // Same invariant as the array test, but for the Object branch (MCP
        // arguments are always an object). BTreeMap orders "aaa_note" before
        // "zzz_mail", so the ask leaf is visited first; the later PII leaf's
        // hard block must still win.
        let mut tools = std::collections::HashMap::new();
        tools.insert(
            "send_note".to_string(),
            McpTaintToolPolicy {
                default: McpTaintToolAction::Ask,
                rule_sets: vec!["pii_block".to_string()],
                ..Default::default()
            },
        );
        let policy = McpTaintPolicy { tools };
        let registry = [NamedTaintRuleSet {
            name: "pii_block".to_string(),
            action: McpTaintRuleSetAction::Block,
            rules: vec![TaintRuleId::PiiEmail],
        }];
        let args = serde_json::json!({
            "aaa_note": "sk-not-a-real-token",
            "zzz_mail": "user@example.com",
        });
        match scan_mcp_arguments_for_taint_outcome(
            &args,
            Some(&policy),
            &registry,
            "send_note",
            true,
        ) {
            Some(TaintScanHit::Block(msg)) => {
                assert!(
                    msg.contains("$.zzz_mail"),
                    "expected the PII field to block, got {msg:?}"
                );
            }
            _ => panic!("a hard-blocked PII field must outrank an `ask` field"),
        }
    }

    #[test]
    fn secret_looking_key_is_redacted_in_the_approval_request() {
        // An LLM can place a credential in a *key*. The key must not reach the
        // violation message / approval request (nor, downstream, the audit row
        // or the notification).
        let args = serde_json::json!({ "sk-not-a-real-token": "password=hunter2" });
        let policy = ask_policy("send_note");
        match scan_mcp_arguments_for_taint_outcome(&args, Some(&policy), &[], "send_note", true) {
            Some(TaintScanHit::NeedsApproval(req)) => {
                assert!(
                    !req.json_path.contains("sk-not-a-real-token"),
                    "secret-looking key must be redacted, got {:?}",
                    req.json_path
                );
                assert!(
                    !req.violation.contains("sk-not-a-real-token"),
                    "violation must not echo the key"
                );
            }
            _ => panic!("the value must still fire under `ask`"),
        }

        // A plain field name is shown unchanged (no false redaction).
        let plain = serde_json::json!({ "user_id": "sk-not-a-real-token" });
        match scan_mcp_arguments_for_taint_outcome(&plain, Some(&policy), &[], "send_note", true) {
            Some(TaintScanHit::NeedsApproval(req)) => {
                assert_eq!(req.json_path, "$.user_id");
            }
            _ => panic!("the value must still fire under `ask`"),
        }

        // Redact-on-doubt: a UUID-shaped key is hidden too (documented
        // trade-off — the displayed path is for a human, not a skip pattern).
        let uuid =
            serde_json::json!({ "550e8400-e29b-41d4-a716-446655440000": "password=hunter2" });
        match scan_mcp_arguments_for_taint_outcome(&uuid, Some(&policy), &[], "send_note", true) {
            Some(TaintScanHit::NeedsApproval(req)) => {
                assert!(
                    req.json_path.contains("••••"),
                    "UUID-shaped keys are redacted by design, got {:?}",
                    req.json_path
                );
            }
            _ => panic!("the value must still fire under `ask`"),
        }
    }

    #[test]
    fn credential_prefixed_key_is_redacted() {
        // `ghp_short` is a plain identifier by charset and is NOT opaque (no
        // digits), so only the well-known-prefix clause can mask it.
        let args = serde_json::json!({ "ghp_short": "password=hunter2" });
        let policy = ask_policy("send_note");
        match scan_mcp_arguments_for_taint_outcome(&args, Some(&policy), &[], "send_note", true) {
            Some(TaintScanHit::NeedsApproval(req)) => {
                assert_eq!(req.json_path, "$.••••");
            }
            _ => panic!("the value must still fire under `ask`"),
        }
    }

    #[test]
    fn opaque_token_key_is_redacted() {
        // Plain identifier by charset with no known prefix → only the
        // opaque-token shape clause can mask this 40-char mixed-alnum key.
        let args = serde_json::json!({
            "aB3nS3cretValueAbcXYZ1234567qwertyUIOP": "password=hunter2"
        });
        let policy = ask_policy("send_note");
        match scan_mcp_arguments_for_taint_outcome(&args, Some(&policy), &[], "send_note", true) {
            Some(TaintScanHit::NeedsApproval(req)) => {
                assert_eq!(req.json_path, "$.••••");
            }
            _ => panic!("the value must still fire under `ask`"),
        }
    }
}
