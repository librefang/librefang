//! Outbound-direction taint sinks for tool dispatch.
//!
//! These helpers implement the `TaintSink` checks described in
//! `SECURITY.md` for shell command execution, network fetches, and
//! free-form payloads (agent messages, channel webhook bodies).

use librefang_types::taint::{
    detect_outbound_text_violation_rules_with_skip, sha256_json, TaintEgressRequest, TaintLabel,
    TaintRuleId, TaintSink, TaintedValue, SECRET_HEADER_NAMES, SECRET_KEYS,
};
use regex_lite::Regex;
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use tracing::{info, warn};

/// Check if a shell command should be blocked by taint tracking.
///
/// Layer 1: Shell metacharacter injection (backticks, `$(`, `${`, etc.)
/// Layer 2: Heuristic patterns for injected external data (piped curl, base64, eval)
///
/// This implements the TaintSink::shell_exec() policy from SOTA 2.
pub(super) fn check_taint_shell_exec(command: &str) -> Option<String> {
    // Layer 1: Block shell metacharacters that enable command injection.
    // Uses the same validator as subprocess_sandbox and docker_sandbox.
    if let Some(reason) = crate::subprocess_sandbox::contains_shell_metacharacters(command) {
        return Some(format!("Shell metacharacter injection blocked: {reason}"));
    }

    // Layer 2: Heuristic patterns for injected external URLs / base64 payloads
    let suspicious_patterns = ["curl ", "wget ", "| sh", "| bash", "base64 -d", "eval "];
    for pattern in &suspicious_patterns {
        if command.contains(pattern) {
            let mut labels = HashSet::new();
            labels.insert(TaintLabel::ExternalNetwork);
            let tainted = TaintedValue::new(command, labels, "llm_tool_call");
            if let Err(violation) = tainted.check_sink(&TaintSink::shell_exec()) {
                warn!(command = crate::str_utils::safe_truncate_str(command, 80), %violation, "Shell taint check failed");
                return Some(violation.to_string());
            }
        }
    }
    None
}

/// Check if a URL should be blocked by taint tracking before network fetch.
///
/// Blocks URLs that appear to contain API keys, tokens, or other secrets
/// in query parameters (potential data exfiltration). Implements TaintSink::net_fetch().
///
/// Both the raw URL and its percent-decoded query parameter names are
/// checked — an attacker can otherwise bypass the filter with encoding
/// tricks such as `api%5Fkey=secret` (the server decodes `%5F` to `_`
/// and receives the real `api_key=secret`).
pub(super) fn check_taint_net_fetch(url: &str) -> Option<String> {
    let url_lower = url.to_lowercase();
    let mut hit = url_lower.contains("authorization:");
    if !hit {
        hit = SECRET_KEYS
            .iter()
            .any(|k| url_lower.contains(&format!("{k}=")));
    }

    // Scan 2: percent-decoded query parameter names. Parsing via
    // `url::Url` decodes each name so `api%5Fkey` becomes `api_key`.
    if !hit {
        if let Ok(parsed) = url::Url::parse(url) {
            for (name, _value) in parsed.query_pairs() {
                let name_lower = name.to_lowercase();
                if SECRET_KEYS.iter().any(|k| name_lower.contains(k)) {
                    hit = true;
                    break;
                }
            }
        }
    }

    if hit {
        let mut labels = HashSet::new();
        labels.insert(TaintLabel::Secret);
        let tainted = TaintedValue::new(url, labels, "llm_tool_call");
        if let Err(violation) = tainted.check_sink(&TaintSink::net_fetch()) {
            warn!(url = crate::str_utils::safe_truncate_str(url, 80), %violation, "Net fetch taint check failed");
            return Some(violation.to_string());
        }
    }
    None
}

/// Check if an HTTP header (name + value) should be blocked. Headers
/// whose name identifies them as credential carriers are rejected
/// unconditionally; everything else falls through to the text-level
/// scanner used for bodies.
pub(super) fn check_taint_outbound_header(
    name: &str,
    value: &str,
    sink: &TaintSink,
) -> Option<String> {
    let name_lower = name.trim().to_ascii_lowercase();
    if SECRET_HEADER_NAMES.iter().any(|h| *h == name_lower)
        || SECRET_KEYS.iter().any(|k| *k == name_lower)
    {
        let mut labels = HashSet::new();
        labels.insert(TaintLabel::Secret);
        let tainted = TaintedValue::new(value, labels, "llm_tool_call");
        if let Err(violation) = tainted.check_sink(sink) {
            warn!(
                sink = %sink.name,
                header = %name_lower,
                value_len = value.len(),
                %violation,
                "Outbound taint check failed (credential header)"
            );
            return Some(violation.to_string());
        }
    }
    // Fall through to the regular body-level scan so e.g. a custom
    // `X-Forwarded-Debug: api_key=sk-…` still gets caught.
    check_taint_outbound_text(value, sink)
}

/// Decide whether a contiguous string "smells like" a raw secret token.
/// Returns false for pure-hex / pure-decimal / single-case alnum blobs
/// so that git commit SHAs, UUIDs-without-dashes, and sha256 digests —
/// which agents legitimately exchange — don't trip the filter. Genuine
/// API tokens tend to include mixed case and/or punctuation
/// (`sk-…`, `ghp_…`, base64 with `+/=`).
fn looks_like_opaque_token(trimmed: &str) -> bool {
    if trimmed.len() < 32 || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let charset_ok = trimmed.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || c == '-'
            || c == '_'
            || c == '.'
            || c == '/'
            || c == '+'
            || c == '='
    });
    if !charset_ok {
        return false;
    }
    // Require mixed character classes: either (a) at least one
    // uppercase AND one lowercase letter, or (b) at least one of the
    // token-ish punctuation characters. Pure hex (git SHAs, sha256),
    // pure decimal, and pure single-case alphanumeric all fail this.
    let has_upper = trimmed.chars().any(|c| c.is_ascii_uppercase());
    let has_lower = trimmed.chars().any(|c| c.is_ascii_lowercase());
    let has_punct = trimmed
        .chars()
        .any(|c| matches!(c, '-' | '_' | '.' | '/' | '+' | '='));
    (has_upper && has_lower) || has_punct
}

fn normalize_separators(lower: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\s*([=:])\s*").unwrap());
    re.replace_all(lower, "$1").into_owned()
}

fn contains_key_sep(normalized: &str) -> bool {
    for k in SECRET_KEYS {
        let mut start = 0;
        while let Some(idx) = normalized[start..].find(k) {
            let after = start + idx + k.len();
            if after < normalized.len() {
                let rest = &normalized[after..];
                if rest.starts_with('=')
                    || rest.starts_with(':')
                    || rest.starts_with("\":")
                    || rest.starts_with("':")
                {
                    return true;
                }
            }
            start = after;
        }
    }
    false
}

pub(super) fn check_taint_outbound_text(payload: &str, sink: &TaintSink) -> Option<String> {
    let lower = payload.to_lowercase();

    let mut hit = lower.contains("authorization:");

    if !hit {
        let normalized = normalize_separators(&lower);
        hit = contains_key_sep(&normalized);
    }

    // Fast path 3: the payload *is* a long opaque token. Covers the
    // case where the LLM shoves a raw credential into the message
    // without any key/value framing. Matches conservatively — long
    // strings with only base64/hex characters and no whitespace, so
    // natural-language messages don't false-positive. Well-known
    // prefixes (`sk-`, `ghp_`, `xoxp-`) are also flagged regardless
    // of length.
    if !hit {
        let trimmed = payload.trim();
        let well_known_prefix = trimmed.starts_with("sk-")
            || trimmed.starts_with("ghp_")
            || trimmed.starts_with("github_pat_")
            || trimmed.starts_with("xoxp-")
            || trimmed.starts_with("xoxb-")
            || trimmed.starts_with("AKIA")
            || trimmed.starts_with("AIza");
        if looks_like_opaque_token(trimmed) || well_known_prefix {
            hit = true;
        }
    }

    if hit {
        let mut labels = HashSet::new();
        labels.insert(TaintLabel::Secret);
        let tainted = TaintedValue::new(payload, labels, "llm_tool_call");
        if let Err(violation) = tainted.check_sink(sink) {
            // Never log the payload itself: if the heuristic fired, the
            // payload IS the secret we are trying to contain.
            warn!(
                sink = %sink.name,
                payload_len = payload.len(),
                %violation,
                "Outbound taint check failed"
            );
            return Some(violation.to_string());
        }
    }
    None
}

// ── Single egress boundary (#8817) ────────────────────────────────────────
//
// Before this, every runtime egress call site turned `Some(violation)` into an error directly: no policy, no `ask`, no visibility.
// The MCP scanner grew a disposition (`scan` / `ask` / `skip`) in #8816; this is the same decision for the runtime sinks, in one place, so the two surfaces cannot drift.

/// What an egress check decided about a single outbound field.
pub(crate) enum EgressOutcome {
    /// Clean, skipped by policy, or covered by a one-shot grant for these args.
    Allow,
    /// Hard block: the redacted violation message, unchanged from before `ask`.
    Block(String),
    /// A rule fired and the tool's policy says `ask`: hand this to the approval queue.
    /// Boxed because [`librefang_types::taint::TaintEgressRequest`] is much larger than the other variants.
    Ask(Box<TaintEgressRequest>),
}

/// Policy lookup plus the one-shot grant, threaded to every egress check of a single tool call.
///
/// `granted` is computed once by the dispatcher from the resumed approval (`sha256_json(args) == approval.args_sha256`); it authorizes *every* field of this one call, which is what "the operator approved these exact arguments" means.
/// A changed argument invalidates the hash and re-prompts.
pub(crate) struct EgressGate<'a> {
    action: librefang_types::config::TaintToolAction,
    tool: &'a str,
    args: &'a serde_json::Value,
    granted: bool,
}

impl<'a> EgressGate<'a> {
    /// Resolve the tool's `[taint_policy]` action.
    /// No kernel (the MCP HTTP bridge, most tests) means no policy to consult, so the historical hard block stands.
    pub(super) fn new(
        kernel: Option<&'a Arc<dyn librefang_kernel_handle::KernelHandle>>,
        tool: &'a str,
        args: &'a serde_json::Value,
        granted: bool,
    ) -> Self {
        let action = kernel
            .map(|k| k.taint_tool_action(tool))
            .unwrap_or(librefang_types::config::TaintToolAction::Scan);
        Self {
            action,
            tool,
            args,
            granted,
        }
    }

    /// Same gate, one-shot grant removed.
    ///
    /// For a field the operator could not have seen when approving: a grant is bound to the arguments, so it must not silently authorize a value the boundary derived from something else (e.g. an A2A URL resolved from `agent_name`).
    pub(super) fn without_grant(&self) -> Self {
        Self {
            action: self.action,
            tool: self.tool,
            args: self.args,
            granted: false,
        }
    }

    /// Gate with an explicit action — for tests and for callers that already resolved the policy.
    #[cfg(test)]
    pub(super) fn with_action(
        action: librefang_types::config::TaintToolAction,
        tool: &'a str,
        args: &'a serde_json::Value,
        granted: bool,
    ) -> Self {
        Self {
            action,
            tool,
            args,
            granted,
        }
    }

    fn decide(
        &self,
        field: &str,
        payload: &str,
        rule: Option<TaintRuleId>,
        violation: String,
    ) -> EgressOutcome {
        use librefang_types::config::TaintToolAction;
        if self.granted {
            return EgressOutcome::Allow;
        }
        match self.action {
            TaintToolAction::Skip => EgressOutcome::Allow,
            TaintToolAction::Scan => EgressOutcome::Block(violation),
            TaintToolAction::Ask => match rule {
                // A shape only the legacy heuristic recognises has no rule id we could honestly show an operator, so it stays a hard block instead of inventing one.
                None => EgressOutcome::Block(violation),
                Some(rule) => {
                    let request = TaintEgressRequest {
                        tool_name: self.tool.to_string(),
                        json_path: display_egress_field(field),
                        rule_id: rule.clone(),
                        // Length only: the approval prompt, audit row and notification must never echo the value.
                        redacted_snippet: format!("•••• ({} chars)", payload.chars().count()),
                        args_sha256: sha256_json(self.args),
                        violation,
                    };
                    info!(
                        target: "librefang::taint",
                        tool = self.tool,
                        field = %request.json_path,
                        rule = ?rule,
                        args_sha256 = %request.args_sha256,
                        "runtime taint egress approval requested"
                    );
                    EgressOutcome::Ask(Box::new(request))
                }
            },
        }
    }

    /// Free-form text field (channel message, agent prompt, request body).
    ///
    /// The legacy heuristic stays the decision source — it is what every existing test and incident was tuned against — and the rule engine is consulted only to name the rule for the approval prompt.
    pub(super) fn text(&self, field: &str, payload: &str, sink: &TaintSink) -> EgressOutcome {
        if self.granted {
            return EgressOutcome::Allow;
        }
        let Some(violation) = check_taint_outbound_text(payload, sink) else {
            return EgressOutcome::Allow;
        };
        let rule = detect_outbound_text_violation_rules_with_skip(payload, sink, &HashSet::new())
            .into_iter()
            .next();
        self.decide(field, payload, rule, violation)
    }

    /// URL field: query-string / credential-in-URL heuristics.
    pub(super) fn url(&self, field: &str, url: &str) -> EgressOutcome {
        if self.granted {
            return EgressOutcome::Allow;
        }
        let Some(violation) = check_taint_net_fetch(url) else {
            return EgressOutcome::Allow;
        };
        // `check_taint_net_fetch` fires on `authorization:` or a `secret_key=` query parameter, so one of these two rules is what a human is being asked about.
        let rule = if url.to_lowercase().contains("authorization:") {
            TaintRuleId::AuthorizationLiteral
        } else {
            TaintRuleId::KeyValueSecret
        };
        self.decide(field, url, Some(rule), violation)
    }

    /// HTTP header (name + value).
    /// Credential *names* are the unambiguous case; everything else falls through to the text scanner.
    pub(super) fn header(&self, name: &str, value: &str, sink: &TaintSink) -> EgressOutcome {
        if self.granted {
            return EgressOutcome::Allow;
        }
        let Some(violation) = check_taint_outbound_header(name, value, sink) else {
            return EgressOutcome::Allow;
        };
        let name_lower = name.trim().to_ascii_lowercase();
        let rule = if SECRET_HEADER_NAMES.iter().any(|h| *h == name_lower)
            || SECRET_KEYS.iter().any(|k| *k == name_lower)
        {
            Some(TaintRuleId::SensitiveKeyName)
        } else {
            // A non-credential header carrying a credential-shaped value: name the rule the text scanner found, if it found one.
            detect_outbound_text_violation_rules_with_skip(value, sink, &HashSet::new())
                .into_iter()
                .next()
        };
        self.decide(&format!("$.headers.{name_lower}"), value, rule, violation)
    }
}

/// Human-facing label for an egress field.
/// Plain field names are kept; a credential-shaped header name is masked so the prompt does not print it (redact-on-doubt: a few legitimate hyphenated names are hidden too).
fn display_egress_field(field: &str) -> String {
    let Some(name) = field.strip_prefix("$.headers.") else {
        return field.to_string();
    };
    let lower = name.to_ascii_lowercase();
    let credential_shaped = SECRET_HEADER_NAMES.iter().any(|h| *h == lower)
        || SECRET_KEYS.iter().any(|k| *k == lower)
        || lower.starts_with("x-api-key")
        || lower.contains("token")
        || lower.contains("secret");
    if credential_shaped {
        "$.headers.••••".to_string()
    } else {
        field.to_string()
    }
}

/// One outbound field of a tool call, as named by the boundary.
pub(super) enum EgressField {
    /// Free-form text (message body, prompt, poll option).
    Text {
        field: String,
        value: String,
        sink: TaintSink,
    },
    /// URL — query strings and credentials-in-URL.
    Url { field: String, value: String },
    /// HTTP header (name + value).
    Header {
        name: String,
        value: String,
        sink: TaintSink,
    },
}

/// Push a text field when the value is a non-empty string.
fn push_text(out: &mut Vec<EgressField>, field: &str, value: &serde_json::Value, sink: &TaintSink) {
    if let Some(v) = value.as_str().filter(|s| !s.is_empty()) {
        out.push(EgressField::Text {
            field: field.to_string(),
            value: v.to_string(),
            sink: sink.clone(),
        });
    }
}

/// Enumerate the outbound fields of `tool` from its arguments.
///
/// This table is the *policy point* for runtime egress.
/// The per-site checks it replaces were removed on purpose: two places deciding (and drifting) is the bug class #8817 exists to stop.
/// The one field a table cannot see is an A2A URL resolved from `agent_name`, so that check stays in `a2a_send`, where it runs on a grant-stripped gate and blocks instead of asking.
pub(super) fn egress_fields(tool: &str, input: &serde_json::Value) -> Vec<EgressField> {
    let mut out = Vec::new();
    match tool {
        "web_fetch" | "web_fetch_to_file" => {
            let sink = TaintSink::net_fetch();
            if let Some(url) = input["url"].as_str().filter(|s| !s.is_empty()) {
                out.push(EgressField::Url {
                    field: "$.url".to_string(),
                    value: url.to_string(),
                });
            }
            push_text(&mut out, "$.body", &input["body"], &sink);
            if let Some(headers) = input["headers"].as_object() {
                for (name, value) in headers {
                    if let Some(v) = value.as_str() {
                        out.push(EgressField::Header {
                            name: name.clone(),
                            value: v.to_string(),
                            sink: sink.clone(),
                        });
                    }
                }
            }
        }
        "channel_send" => {
            let sink = TaintSink::agent_message();
            // Media branches in `channel.rs` run *above* the poll branch and use `message` as the caption, so a secret in `message` must be scanned whenever media is attached — even if a poll was also requested (the poll is then rejected, but the media send still happens).
            let has_media = ["image_url", "image_path", "file_url", "file_path"]
                .iter()
                .any(|k| {
                    input
                        .get(*k)
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.is_empty())
                });
            let has_poll = input["poll_question"].as_str().is_some();
            if has_poll {
                push_text(&mut out, "$.poll_question", &input["poll_question"], &sink);
                if let Some(options) = input["poll_options"].as_array() {
                    for (i, option) in options.iter().enumerate() {
                        push_text(&mut out, &format!("$.poll_options[{i}]"), option, &sink);
                    }
                }
                push_text(
                    &mut out,
                    "$.poll_explanation",
                    &input["poll_explanation"],
                    &sink,
                );
            }
            // With a poll and no media the tool returns before reading `message`; everywhere else it is the body or the caption (R3 review of #8878).
            if !has_poll || has_media {
                push_text(&mut out, "$.message", &input["message"], &sink);
                // Only email sends a subject, and it trims the channel name before comparing, so `" email"` composes too.
                // Email joins the subject into the body and the scanner normalises whitespace around `=`/`:`, so a key name in the subject with its value in the body only matches once joined (R1/R2 review of #8878).
                if input["channel"].as_str().map(str::trim) == Some("email") {
                    push_text(&mut out, "$.subject", &input["subject"], &sink);
                    if let Some(body) = input["message"].as_str().filter(|s| !s.is_empty()) {
                        let composed = match input["subject"].as_str().filter(|s| !s.is_empty()) {
                            Some(subject) => format!("Subject: {subject}\n\n{body}"),
                            None => body.to_string(),
                        };
                        push_text(
                            &mut out,
                            "$.subject+$.message",
                            &serde_json::Value::String(composed),
                            &sink,
                        );
                    }
                }
            }
        }
        "channel_dm" => {
            let sink = TaintSink::agent_message();
            push_text(&mut out, "$.message", &input["message"], &sink);
        }
        "agent_send" => {
            let sink = TaintSink::agent_message();
            push_text(&mut out, "$.message", &input["message"], &sink);
            push_text(
                &mut out,
                "$.conversation_key",
                &input["conversation_key"],
                &sink,
            );
        }
        "agent_spawn" => {
            let sink = TaintSink::agent_message();
            push_text(&mut out, "$.name", &input["name"], &sink);
            push_text(&mut out, "$.system_prompt", &input["system_prompt"], &sink);
            push_text(&mut out, "$.message", &input["message"], &sink);
            push_text(&mut out, "$.agent_type", &input["agent_type"], &sink);
        }
        "a2a_send" => {
            let sink = TaintSink::agent_message();
            push_text(&mut out, "$.message", &input["message"], &sink);
            push_text(&mut out, "$.session_id", &input["session_id"], &sink);
            if let Some(url) = input["agent_url"].as_str().filter(|s| !s.is_empty()) {
                out.push(EgressField::Url {
                    field: "$.agent_url".to_string(),
                    value: url.to_string(),
                });
            }
        }
        // #8818: the injection half of `shell_exec` stays outside this table, in `check_taint_shell_exec`, because its sink blocks injection labels (`ExternalNetwork` / `UserInput` / `UntrustedAgent`) and a human "approve" there is the attacker's success condition.
        // The secret half is ordinary egress — `nc`, `python -c`, `ssh` or any bare binary can carry a credential off the host — so it is decided here, by the same policy as every other sink, and can be asked about.
        // `exec_secret_scan_waived` exempts these three under `exec_policy.mode = "full"`, the same grant that already waives the injection heuristic.
        "shell_exec" => {
            push_text(
                &mut out,
                "$.command",
                &input["command"],
                &TaintSink::net_fetch(),
            );
        }
        "process_start" => {
            let sink = TaintSink::net_fetch();
            let args: Vec<&str> = input["args"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();
            if args.is_empty() {
                push_text(&mut out, "$.command", &input["command"], &sink);
            } else if let Some(command) = input["command"].as_str() {
                // The joined argv is what the process sees, so a key name in one argument with its value in the next only matches once joined (the same composition `tool_process_start` runs its own policy checks on).
                let joined = format!("{} {}", command, args.join(" "));
                push_text(
                    &mut out,
                    "$.command+$.args",
                    &serde_json::Value::String(joined),
                    &sink,
                );
            }
        }
        "process_write" => {
            push_text(&mut out, "$.data", &input["data"], &TaintSink::net_fetch());
        }
        // `docker_exec` is absent: its container runs with `network = "none"` unless the operator configured otherwise, so a secret in its command has nowhere to go that the sandbox config does not already decide.
        // Browser tools drive a real page, which can send anything it is given to any origin.
        // `browser_click` is absent: a selector carries no payload of the agent's choosing to the page.
        "browser_navigate" => {
            if let Some(url) = input["url"].as_str().filter(|s| !s.is_empty()) {
                out.push(EgressField::Url {
                    field: "$.url".to_string(),
                    value: url.to_string(),
                });
            }
        }
        "browser_type" => {
            push_text(&mut out, "$.text", &input["text"], &TaintSink::net_fetch());
        }
        "browser_run_js" => {
            push_text(
                &mut out,
                "$.expression",
                &input["expression"],
                &TaintSink::net_fetch(),
            );
        }
        // Provider-bound payloads: the prompt or query is sent to a third-party API.
        "web_search" => {
            push_text(
                &mut out,
                "$.query",
                &input["query"],
                &TaintSink::net_fetch(),
            );
        }
        "image_generate" => {
            push_text(
                &mut out,
                "$.prompt",
                &input["prompt"],
                &TaintSink::net_fetch(),
            );
        }
        "video_generate" => {
            push_text(
                &mut out,
                "$.prompt",
                &input["prompt"],
                &TaintSink::net_fetch(),
            );
            if let Some(url) = input["image_url"].as_str().filter(|s| !s.is_empty()) {
                out.push(EgressField::Url {
                    field: "$.image_url".to_string(),
                    value: url.to_string(),
                });
            }
        }
        "music_generate" => {
            let sink = TaintSink::net_fetch();
            push_text(&mut out, "$.prompt", &input["prompt"], &sink);
            push_text(&mut out, "$.lyrics", &input["lyrics"], &sink);
        }
        "text_to_speech" => {
            push_text(&mut out, "$.text", &input["text"], &TaintSink::net_fetch());
        }
        // The owner notice leaves through the owner's channel adapter (Telegram, Slack, e-mail, …), the same transport as `channel_dm`.
        "notify_owner" => {
            let sink = TaintSink::agent_message();
            push_text(&mut out, "$.reason", &input["reason"], &sink);
            push_text(&mut out, "$.summary", &input["summary"], &sink);
        }
        // Deferred creators are checked at create time *and* at execution time.
        // At execution the stored prompt becomes an agent turn whose own tool calls pass this boundary, but the turn's reply is delivered to a channel or webhook without one, and a prompt carrying a secret invites the model to repeat it there; so the stored text is checked here, as an agent message, before it is persisted.
        "cron_create" => {
            let sink = TaintSink::agent_message();
            push_text(
                &mut out,
                "$.action.message",
                &input["action"]["message"],
                &sink,
            );
            push_text(&mut out, "$.action.text", &input["action"]["text"], &sink);
            if let Some(url) = input["delivery"]["url"].as_str().filter(|s| !s.is_empty()) {
                out.push(EgressField::Url {
                    field: "$.delivery.url".to_string(),
                    value: url.to_string(),
                });
            }
        }
        "schedule_create" => {
            push_text(
                &mut out,
                "$.description",
                &input["description"],
                &TaintSink::agent_message(),
            );
        }
        "workflow_create" => {
            let sink = TaintSink::agent_message();
            if let Some(steps) = input["steps"].as_array() {
                for (i, step) in steps.iter().enumerate() {
                    push_text(
                        &mut out,
                        &format!("$.steps[{i}].prompt_template"),
                        &step["prompt_template"],
                        &sink,
                    );
                }
            }
        }
        _ => {}
    }
    out
}

/// Whether `exec_policy.mode = "full"` waives the secret-egress scan for `tool`.
///
/// Full mode is the operator's explicit "trust this agent's commands" grant, and it already waives the injection heuristic for `shell_exec` (hand agents that legitimately run `curl -H "Authorization: Bearer $TOKEN"`).
/// The secret half follows it, so turning the scan on does not break those agents; it covers the default `allowlist` mode, where such a command is not expected.
pub(super) fn exec_secret_scan_waived(
    tool: &str,
    exec_policy: Option<&librefang_types::config::ExecPolicy>,
) -> bool {
    matches!(tool, "shell_exec" | "process_start" | "process_write")
        && exec_policy.is_some_and(|p| p.mode == librefang_types::config::ExecSecurityMode::Full)
}

/// Every string leaf of `input`, as text fields bound for `sink`.
///
/// For tools whose schema the runtime does not own (skills), so no table row can name their outbound fields: whatever the caller passes in is what the skill can send.
pub(super) fn string_leaf_fields(input: &serde_json::Value, sink: &TaintSink) -> Vec<EgressField> {
    fn walk(path: String, value: &serde_json::Value, sink: &TaintSink, out: &mut Vec<EgressField>) {
        match value {
            serde_json::Value::String(_) => push_text(out, &path, value, sink),
            serde_json::Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    walk(format!("{path}[{i}]"), item, sink, out);
                }
            }
            serde_json::Value::Object(map) => {
                for (key, item) in map {
                    // The path is shown to the operator on an `ask`, so a key that itself looks like a credential is masked the way the MCP boundary masks it.
                    let shown = librefang_runtime_mcp::display_key(key);
                    walk(format!("{path}.{shown}"), item, sink, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk("$".to_string(), input, sink, &mut out);
    out
}

/// Run the boundary over every field of the call.
///
/// Every field is scanned, not just the first that fails, because a grant waives the whole call on resume: an approval must cover exactly the fields the operator was shown.
/// A `Block` anywhere wins, so a field that `ask` may never release (a rule-less legacy shape) cannot ride along on an approval earned by an earlier field.
/// Several askable fields fold into one request that names every one of them, so the prompt lists each path and length the grant would waive.
pub(super) fn check_egress(gate: &EgressGate<'_>, fields: &[EgressField]) -> EgressOutcome {
    combine_egress_outcomes(fields.iter().map(|field| match field {
        EgressField::Text { field, value, sink } => gate.text(field, value, sink),
        EgressField::Url { field, value } => gate.url(field, value),
        EgressField::Header { name, value, sink } => gate.header(name, value, sink),
    }))
}

/// Fold per-field outcomes into the outcome of the whole call: the first `Block` wins, otherwise every `Ask` merges into one request.
pub(super) fn combine_egress_outcomes(
    outcomes: impl IntoIterator<Item = EgressOutcome>,
) -> EgressOutcome {
    let mut merged: Option<Box<TaintEgressRequest>> = None;
    for outcome in outcomes {
        match outcome {
            EgressOutcome::Allow => {}
            EgressOutcome::Block(_) => return outcome,
            EgressOutcome::Ask(request) => match merged.as_mut() {
                None => merged = Some(request),
                Some(first) => {
                    first.json_path.push_str(", ");
                    first.json_path.push_str(&request.json_path);
                    first.redacted_snippet.push_str(", ");
                    first.redacted_snippet.push_str(&request.redacted_snippet);
                }
            },
        }
    }
    merged.map_or(EgressOutcome::Allow, EgressOutcome::Ask)
}
