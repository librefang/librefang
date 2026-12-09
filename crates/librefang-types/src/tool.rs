//! Tool definition and result types.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::warn;

/// Definition of a tool that an agent can use.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Unique tool identifier.
    pub name: String,
    /// Human-readable description for the LLM.
    pub description: String,
    /// JSON Schema for the tool's input parameters.
    pub input_schema: serde_json::Value,
}

/// A tool call requested by the LLM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    /// Unique ID for this tool use instance.
    pub id: String,
    /// Which tool to call.
    pub name: String,
    /// The input parameters.
    pub input: serde_json::Value,
}

/// Execution status of a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolExecutionStatus {
    #[default]
    Completed,
    Error,
    WaitingApproval,
    Denied,
    Expired,
    ModifyAndRetry,
    Skipped,
}

impl ToolExecutionStatus {
    pub fn is_error(&self) -> bool {
        matches!(
            self,
            Self::Error | Self::Denied | Self::Expired | Self::ModifyAndRetry
        )
    }

    /// Errors that should NOT abort the remaining tool calls —
    /// the LLM can recover by retrying a valid path.
    pub fn is_soft_error(&self) -> bool {
        matches!(self, Self::Denied | Self::ModifyAndRetry | Self::Skipped)
    }
}

/// Result of a tool execution.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolResult {
    /// The tool_use ID this result corresponds to.
    pub tool_use_id: String,
    /// The output content.
    pub content: String,
    /// Whether the tool execution resulted in an error.
    pub is_error: bool,
    /// Detailed execution status.
    #[serde(default)]
    pub status: ToolExecutionStatus,
    /// Approval request ID, set when status is WaitingApproval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_request_id: Option<String>,
    /// Tool name, set when status is WaitingApproval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Side-channel notice destined for the agent's owner DM.
    /// Populated by the `notify_owner` tool; consumed by the agent loop
    /// which accumulates it into `AgentLoopResult.owner_notice`. The
    /// agent loop strips this from the model-visible `content`, so the
    /// LLM cannot see (or echo) the private text it just sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_notice: Option<String>,
    /// Side-channel carrying a tool schema that should be registered in the
    /// session's lazy-loaded tool cache so it becomes callable on the next
    /// turn. Populated by the `tool_load` meta-tool (issue #3044); consumed
    /// by the agent loop. Independent of `content`, which also carries the
    /// schema JSON for the LLM to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_tool: Option<ToolDefinition>,
}

impl ToolResult {
    pub fn ok(tool_use_id: String, content: String) -> Self {
        Self {
            tool_use_id,
            content,
            is_error: false,
            status: ToolExecutionStatus::Completed,
            ..Default::default()
        }
    }

    pub fn error(tool_use_id: String, content: String) -> Self {
        Self {
            tool_use_id,
            content,
            is_error: true,
            status: ToolExecutionStatus::Error,
            ..Default::default()
        }
    }

    pub fn waiting_approval(tool_use_id: String, request_id: String, tool_name: String) -> Self {
        Self {
            tool_use_id,
            content: format!(
                "Tool '{}' requires human approval. Request submitted (ID: {}). Continue with other tasks — you will be notified when resolved.",
                tool_name, request_id
            ),
            is_error: false,
            status: ToolExecutionStatus::WaitingApproval,
            approval_request_id: Some(request_id),
            tool_name: Some(tool_name),
            owner_notice: None,
            loaded_tool: None,
        }
    }

    pub fn with_status(tool_use_id: String, content: String, status: ToolExecutionStatus) -> Self {
        Self {
            tool_use_id,
            content,
            is_error: status.is_error(),
            status,
            ..Default::default()
        }
    }
}

/// Captures everything needed to execute (or build a terminal result for) a tool
/// after an approval decision. Stored in the approval manager while awaiting human decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeferredToolExecution {
    pub agent_id: String,
    pub tool_use_id: String,
    pub tool_name: String,
    pub input: serde_json::Value,
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_env_vars: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_policy: Option<crate::config::ExecPolicy>,
    pub sender_id: Option<String>,
    pub channel: Option<String>,
    /// Platform conversation id the original message arrived on:
    /// Telegram `chat_id`, Discord `channel_id`, WhatsApp JID, etc.
    /// Distinct from `sender_id` for group conversations — in a DM
    /// they happen to coincide, in a group the human's `sender_id`
    /// is the user's platform_id while `chat_id` names the group.
    /// Populated by `tool_runner::dispatch.rs` from the agent_loop's
    /// `SenderContext.chat_id` when present; `None` otherwise.
    ///
    /// Approval-resume routing (`bridge.rs::start_approval_listener`
    /// fast path, `kernel::wake_agent_after_approval`) prefers
    /// `chat_id` over `sender_id` so a group-chat-originated tool
    /// call gets its `[Approve] [Deny]` keyboard AND its eventual
    /// agent response back in the originating group, not in the
    /// approver's DM with the bot. Falls back to `sender_id` when
    /// `chat_id` is absent (DM path; pre-PR clients that never
    /// emitted the field; in-process non-channel sources).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    /// The bot account / tenant the original message arrived on
    /// (`SenderContext.account_id`, stamped from the inbound adapter
    /// config name). Threaded through so an approved, deferred
    /// `channel_send` still enforces the cross-account (cross-tenant)
    /// dispatch guard (#6443) rather than silently bypassing it on the
    /// approval-resume path. `None` for out-of-band / single-tenant
    /// sources and for pre-existing rows persisted before this field
    /// existed — the guard no-ops in that case, matching the live path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub workspace_root: Option<std::path::PathBuf>,
    /// `true` when the approval was demanded by the per-user RBAC gate
    /// (`UserToolGate::NeedsApproval`) rather than the standard
    /// `require_approval` list. The kernel's `submit_tool_approval` MUST
    /// honour this flag — even hand-tagged "trusted" agents that normally
    /// auto-approve must surface the approval to a human, otherwise a
    /// Viewer/User chatting with a hand-agent gains the agent's full
    /// tool surface (RBAC M3, issue #3054 Phase 2).
    #[serde(default, skip_serializing_if = "is_false")]
    pub force_human: bool,
    /// LibreFang `SessionId` the deferred tool will resume in. Threaded
    /// through so a daemon-restart `Allow once` (v36 deferred-payload
    /// restore path) can rebuild `ToolExecContext.session_id` and route
    /// the resumed tool through the *original* editor's `acp_fs_client`
    /// / `acp_terminal_client` rather than silently falling back to
    /// local fs / local shell (#3313 review).
    ///
    /// `Option<_>` + `#[serde(default)]` so:
    ///
    /// 1. Surfaces that don't track session ids (synchronous
    ///    `request_approval`) just leave it `None`.
    /// 2. Pre-existing v36 rows persisted before this field was added
    ///    deserialise cleanly with `None` — they fall back to local-fs
    ///    routing on resume, which is the historical behaviour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<crate::agent::SessionId>,
    /// One-shot taint-egress approval attached to this deferred call, set
    /// when the call was routed through the `ask` taint policy action. The
    /// resumed call carries the [`crate::taint::TaintEgressApproval`] back
    /// into the MCP scanner, which lets the exact-argument call through once
    /// and re-prompts if the arguments changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taint_egress: Option<crate::taint::TaintEgressApproval>,
}

#[inline]
fn is_false(b: &bool) -> bool {
    !*b
}

/// Outcome of submitting a deferred tool for approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolApprovalSubmission {
    Pending { request_id: uuid::Uuid },
    AutoApproved,
}

/// Mid-turn signal sent into a running agent loop.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentLoopSignal {
    Message {
        content: String,
    },
    ApprovalResolved {
        tool_use_id: String,
        tool_name: String,
        decision: String,
        result_content: String,
        result_is_error: bool,
        result_status: ToolExecutionStatus,
    },
    /// An async task registered earlier by this session has reached a
    /// terminal state. The kernel injects this into the originating
    /// `(agent, session)` so the runtime can surface the result on the
    /// next (or current) turn. Refs #4983.
    TaskCompleted {
        event: crate::task::TaskCompletionEvent,
    },
}

/// A structured trace of a tool selection decision during agent execution.
///
/// Captures why a tool was selected (the LLM's reasoning), what input was provided,
/// how long execution took, and whether it succeeded. Useful for debugging,
/// auditing, and optimizing agent behavior.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionTrace {
    /// Unique ID of the tool call (matches the LLM's tool_use ID).
    pub tool_use_id: String,
    /// Name of the tool that was selected.
    pub tool_name: String,
    /// The input parameters the LLM provided for the tool call.
    pub input: serde_json::Value,
    /// The LLM's reasoning text from the same response that triggered this tool call.
    /// This is the assistant text that accompanied the tool_use blocks, providing
    /// insight into why the tool was selected.
    pub rationale: Option<String>,
    /// Whether this tool was recovered from text output (non-native tool calling).
    pub recovered_from_text: bool,
    /// Wall-clock execution duration in milliseconds.
    pub execution_ms: u64,
    /// Whether the tool execution resulted in an error.
    pub is_error: bool,
    /// Truncated summary of the tool output (first 200 chars).
    pub output_summary: String,
    /// The loop iteration in which this tool was called.
    pub iteration: u32,
    /// Timestamp when the tool execution started.
    pub timestamp: DateTime<Utc>,
}

// Maximum schema-nesting / `$ref`-expansion depth processed by the provider normalizers.
// Tool schemas come from untrusted MCP servers and marketplace skills, so a maliciously deep (or, before the cycle guard, self-referential) schema could otherwise overflow the stack.
// Real tool schemas nest only a handful of levels; this bound is far above any legitimate use.
const MAX_SCHEMA_DEPTH: usize = 128;

// Total `$ref`-expansion budget shared across one schema normalization.
// The path-scoped cycle set and the depth cap bound *chain length*, not *total work*: an acyclic schema of ~40 chained `$defs` where each definition holds two `$ref`s to the next (A1 → {2×A2}, A2 → {2×A3}, …) stays under `MAX_SCHEMA_DEPTH` yet forces ~2^40 definition clones — a kilobyte-sized tool definition from a malicious MCP server could still hang/OOM the daemon.
// Once the budget is spent, further `$ref`s collapse to the same `{"type":"object"}` placeholder used for cycles.
// Real tool schemas expand at most a few dozen refs, so 4096 is comfortably above any legitimate use while keeping worst-case work small (each expansion clones one definition from the input).
const MAX_SCHEMA_EXPANSIONS: usize = 4096;

/// Normalize a JSON Schema for cross-provider compatibility.
///
/// Several providers (Gemini, Groq, OpenAI strict mode, …) ship strict JSON
/// Schema validators that reject keywords Anthropic accepts natively (e.g.
/// `anyOf`, `$ref`, `additionalProperties`, type unions). This function:
/// - Converts `anyOf` arrays of simple types to flat `enum` arrays
/// - Strips `$schema`, `$defs`, `$ref`, `additionalProperties`, `format`, …
/// - Resolves `$ref` against `$defs` before stripping
/// - Recursively walks `properties` and `items`
/// - Injects a fallback `items: {type: "string"}` for `array` schemas missing
///   `items` (otherwise Gemini returns `INVALID_ARGUMENT`)
///
/// Anthropic is short-circuited at the top — its API accepts the schema as-is.
/// Every other provider goes through `normalize_schema_for_strict_validators`.
pub fn normalize_schema_for_provider(
    schema: &serde_json::Value,
    provider: &str,
) -> serde_json::Value {
    // Anthropic handles anyOf natively — no normalization needed
    if provider == "anthropic" {
        return schema.clone();
    }
    let mut expansions = 0usize;
    normalize_schema_for_strict_validators(schema, 0, &mut expansions)
}

/// Recursive worker for `normalize_schema_for_provider`.
///
/// Despite historical naming this routine is **not Gemini-specific** — it runs
/// for every non-Anthropic provider (gemini, openai, groq, deepseek, bedrock,
/// vertex, …) because they all share strict-validator semantics. Any change
/// here affects all of them; verify against each driver before tightening
/// behaviour.
fn normalize_schema_for_strict_validators(
    schema: &serde_json::Value,
    depth: usize,
    expansions: &mut usize,
) -> serde_json::Value {
    // Stack-overflow backstop for maliciously deep schemas from untrusted MCP servers / skills.
    // Return a valid empty object schema so providers accept the (truncated) tool rather than the daemon crashing.
    if depth >= MAX_SCHEMA_DEPTH {
        return serde_json::json!({"type": "object", "properties": {}});
    }
    let obj = match schema.as_object() {
        Some(o) => o,
        None => {
            // If the schema is a JSON string, try to parse it as a JSON object.
            // Some MCP servers / skill definitions serialize schemas as strings.
            if let Some(s) = schema.as_str() {
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s) {
                    if parsed.is_object() {
                        return normalize_schema_for_strict_validators(
                            &parsed,
                            depth + 1,
                            expansions,
                        );
                    }
                }
            }
            // Non-object schema (null, number, bool, unparseable string, array) —
            // return a valid empty object schema so providers don't reject it.
            return serde_json::json!({"type": "object", "properties": {}});
        }
    };

    // Resolve $ref references before processing.
    // If the schema has $defs and $ref, inline the referenced definition.
    let resolved = resolve_refs(obj, depth, expansions);
    let obj = resolved.as_object().unwrap_or(obj);

    let mut result = serde_json::Map::new();

    for (key, value) in obj {
        // Strip fields unsupported by Gemini and most non-Anthropic providers
        if matches!(
            key.as_str(),
            "$schema"
                | "$defs"
                | "$ref"
                | "additionalProperties"
                | "default"
                | "$id"
                | "$comment"
                | "examples"
                | "title"
                | "const"
                | "format"
        ) {
            continue;
        }

        // Convert anyOf/oneOf to flat type + enum when possible
        if key == "anyOf" || key == "oneOf" {
            if let Some(converted) = try_flatten_any_of(value, depth, expansions) {
                for (k, v) in converted {
                    // `type` / `nullable` come from the union itself; any other key was lifted from the non-null variant and must not override a sibling the outer schema declares (e.g. its own `description`).
                    if k == "type" || k == "nullable" {
                        result.insert(k, v);
                    } else {
                        result.entry(k).or_insert(v);
                    }
                }
                continue;
            }
            // Can't flatten — strip entirely rather than leave unsupported keyword
            continue;
        }

        // Flatten type arrays like ["string", "null"] to single type + nullable
        if key == "type" {
            if let Some(arr) = value.as_array() {
                let types: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
                let has_null = types.contains(&"null");
                let non_null: Vec<&&str> = types.iter().filter(|&&t| t != "null").collect();
                if has_null && non_null.len() == 1 {
                    // ["string", "null"] → type: "string", nullable: true
                    result.insert(
                        "type".to_string(),
                        serde_json::Value::String(non_null[0].to_string()),
                    );
                    result.insert("nullable".to_string(), serde_json::Value::Bool(true));
                    continue;
                } else if non_null.len() == 1 {
                    // ["string"] → type: "string"
                    result.insert(
                        "type".to_string(),
                        serde_json::Value::String(non_null[0].to_string()),
                    );
                    continue;
                } else if !non_null.is_empty() {
                    // Multiple non-null types — pick first (best effort)
                    result.insert(
                        "type".to_string(),
                        serde_json::Value::String(non_null[0].to_string()),
                    );
                    if has_null {
                        result.insert("nullable".to_string(), serde_json::Value::Bool(true));
                    }
                    continue;
                }
            }
            // Scalar type string — pass through
            result.insert(key.clone(), value.clone());
            continue;
        }

        // Recurse into properties
        if key == "properties" {
            if let Some(props) = value.as_object() {
                let mut new_props = serde_json::Map::new();
                for (prop_name, prop_schema) in props {
                    new_props.insert(
                        prop_name.clone(),
                        normalize_schema_for_strict_validators(prop_schema, depth + 1, expansions),
                    );
                }
                result.insert(key.clone(), serde_json::Value::Object(new_props));
                continue;
            }
        }

        // Recurse into items
        if key == "items" {
            result.insert(
                key.clone(),
                normalize_schema_for_strict_validators(value, depth + 1, expansions),
            );
            continue;
        }

        result.insert(key.clone(), value.clone());
    }

    // Strict-validator providers (Gemini in particular) require `items` for
    // every array-typed parameter. JSON Schema allows arrays without `items`,
    // but the Gemini API rejects such schemas with INVALID_ARGUMENT.
    //
    // Fallback: inject `{"type": "string"}` so the request is at least accepted.
    // This is **better than dropping the tool**, but not ideal: when the array
    // truly contains numbers/objects the model will be told it is a `string[]`
    // and may produce wrong arguments. Tool authors / MCP servers SHOULD always
    // declare an explicit `items` schema; we emit a `warn!` so the gap is
    // surfaced in logs rather than silently papered over.
    if result.get("type").and_then(|t| t.as_str()) == Some("array") && !result.contains_key("items")
    {
        warn!(
            "JSON Schema array without `items` — injecting fallback `{{\"type\":\"string\"}}` \
             for strict-validator providers (Gemini etc.). The schema author should declare \
             items explicitly; the string fallback may produce wrong tool arguments for non-string arrays."
        );
        result.insert("items".to_string(), serde_json::json!({"type": "string"}));
    }

    serde_json::Value::Object(result)
}

/// Resolve `$ref` references by inlining definitions from `$defs`.
///
/// If the schema has `$defs` and any property uses `$ref: "#/$defs/Foo"`,
/// replace the `$ref` with the actual definition. This is needed because
/// Gemini and most providers don't support `$ref`/`$defs`.
fn resolve_refs(
    obj: &serde_json::Map<String, serde_json::Value>,
    depth: usize,
    expansions: &mut usize,
) -> serde_json::Value {
    let defs = match obj.get("$defs").and_then(|d| d.as_object()) {
        Some(d) => d.clone(),
        None => return serde_json::Value::Object(obj.clone()),
    };

    let mut result = obj.clone();
    result.remove("$defs");

    // Recursively replace $ref in the schema.
    //
    // `active` holds the `$ref` names currently being expanded on this path; if a ref re-enters one that is already active the schema is cyclic (`Node -> Node`, or a mutually-recursive `A -> B -> A`), so we stop and leave a permissive `{"type":"object"}` instead of recursing forever.
    // `depth` is an independent backstop so a maliciously deep (but acyclic) schema cannot overflow the stack either.
    // `expansions` is the shared `MAX_SCHEMA_EXPANSIONS` budget bounding *total* work: cycle set and depth cap alone still admit an acyclic exponential fan-out (see the constant's comment).
    // All three matter because schemas come from untrusted MCP servers / marketplace skills.
    fn inline_refs(
        val: &mut serde_json::Value,
        defs: &serde_json::Map<String, serde_json::Value>,
        active: &mut Vec<String>,
        depth: usize,
        expansions: &mut usize,
    ) {
        if depth >= MAX_SCHEMA_DEPTH {
            return;
        }
        match val {
            serde_json::Value::Object(map) => {
                // If this object is a $ref, replace it with the definition
                if let Some(ref_val) = map.get("$ref").and_then(|r| r.as_str()) {
                    let ref_name = ref_val
                        .strip_prefix("#/$defs/")
                        .or_else(|| ref_val.strip_prefix("#/definitions/"))
                        .map(|s| s.to_string());
                    if let Some(name) = ref_name {
                        // Cycle: this ref is already being expanded above us.
                        if active.iter().any(|n| n == &name) {
                            *val = serde_json::json!({"type": "object"});
                            return;
                        }
                        if let Some(def) = defs.get(&name) {
                            // Total-expansion budget exhausted: collapse to the
                            // same placeholder used for cycles and stop.
                            if *expansions >= MAX_SCHEMA_EXPANSIONS {
                                *val = serde_json::json!({"type": "object"});
                                return;
                            }
                            *expansions += 1;
                            *val = def.clone();
                            active.push(name);
                            // Recurse into the inlined definition
                            inline_refs(val, defs, active, depth + 1, expansions);
                            active.pop();
                            return;
                        }
                    }
                }
                // Recurse into all values
                for v in map.values_mut() {
                    inline_refs(v, defs, active, depth + 1, expansions);
                }
            }
            serde_json::Value::Array(arr) => {
                for item in arr.iter_mut() {
                    inline_refs(item, defs, active, depth + 1, expansions);
                }
            }
            _ => {}
        }
    }

    let mut resolved = serde_json::Value::Object(result);
    let mut active = Vec::new();
    inline_refs(&mut resolved, &defs, &mut active, depth, expansions);
    resolved
}

/// Try to flatten an `anyOf` array into a simple type + enum.
///
/// Works when all variants are simple types (string, number, etc.) or
/// when it's a nullable pattern like `anyOf: [{type: "string"}, {type: "null"}]`.
///
/// In the nullable pattern the non-null variant is normalized recursively and all of its keys are kept, so `Optional[List[str]]` keeps its `items` and `Optional[Model]` keeps its `properties` / `required`.
/// Emitting only `{type, nullable}` there left strict validators with an array lacking `items` (Gemini rejects it) and the model with no field list for an optional object.
fn try_flatten_any_of(
    any_of: &serde_json::Value,
    depth: usize,
    expansions: &mut usize,
) -> Option<Vec<(String, serde_json::Value)>> {
    let items = any_of.as_array()?;
    if items.is_empty() {
        return None;
    }

    // Check if this is a simple type union (all items have just "type")
    let mut types = Vec::new();
    let mut has_null = false;
    let mut non_null_variant = None;

    for item in items {
        let obj = item.as_object()?;
        let type_val = obj.get("type")?.as_str()?;

        if type_val == "null" {
            has_null = true;
        } else {
            types.push(type_val.to_string());
            non_null_variant = Some(item);
        }
    }

    // If it's a nullable pattern (type + null), emit the normalized non-null variant
    if has_null && types.len() == 1 {
        let variant = non_null_variant?;
        let normalized = normalize_schema_for_strict_validators(variant, depth + 1, expansions);
        let mut result: Vec<(String, serde_json::Value)> = match normalized {
            serde_json::Value::Object(map) => map.into_iter().collect(),
            _ => Vec::new(),
        };
        // The depth backstop can replace the variant with a placeholder object; keep the declared type either way.
        result.retain(|(k, _)| k != "type" && k != "nullable");
        result.push((
            "type".to_string(),
            serde_json::Value::String(types[0].clone()),
        ));
        // Mark as nullable (JSON Schema `null` unions aren't accepted by strict validators)
        result.push(("nullable".to_string(), serde_json::Value::Bool(true)));
        return Some(result);
    }

    // If all items are simple types, pick the first non-null type (best effort).
    // Gemini rejects type arrays, so we can't emit ["string", "number"].
    if types.len() == items.len() && types.len() > 1 {
        let mut result = vec![(
            "type".to_string(),
            serde_json::Value::String(types[0].clone()),
        )];
        if has_null {
            result.push(("nullable".to_string(), serde_json::Value::Bool(true)));
        }
        return Some(result);
    }

    // Can't flatten — caller will strip the key entirely
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_referential_ref_does_not_overflow() {
        // Before the cycle guard, `inline_refs` cloned `Node` (which still
        // references `Node`) and recursed into it forever, overflowing the
        // stack. Untrusted MCP servers / skills can supply such a schema.
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "child": { "$ref": "#/$defs/Node" } },
            "$defs": { "Node": {
                "type": "object",
                "properties": { "child": { "$ref": "#/$defs/Node" } }
            } }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        let s = result.to_string();
        assert!(
            !s.contains("$ref"),
            "all $ref must be resolved/stripped: {s}"
        );
        assert!(!s.contains("$defs"), "$defs must be stripped: {s}");
        // One level was inlined; the recursive child collapsed to a placeholder.
        assert!(result["properties"]["child"].is_object());
    }

    #[test]
    fn mutually_recursive_refs_do_not_overflow() {
        // A -> B -> A is the same hazard as a direct self-reference.
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "a": { "$ref": "#/$defs/A" } },
            "$defs": {
                "A": { "type": "object", "properties": { "b": { "$ref": "#/$defs/B" } } },
                "B": { "type": "object", "properties": { "a": { "$ref": "#/$defs/A" } } }
            }
        });
        let result = normalize_schema_for_provider(&schema, "openai");
        let s = result.to_string();
        assert!(
            !s.contains("$ref"),
            "all $ref must be resolved/stripped: {s}"
        );
        assert!(!s.contains("$defs"), "$defs must be stripped: {s}");
    }

    #[test]
    fn deeply_nested_schema_is_truncated_not_overflowed() {
        // A maliciously deep (but acyclic) schema must hit the depth backstop and terminate rather than overflow the stack.
        // Build a schema nested well past the cap, then walk the *result* down to the cap and assert the empty-object placeholder was substituted exactly where the backstop fired — a top-level `type == "object"` check alone would pass even without the cap.
        let mut schema = serde_json::json!({"type": "string"});
        for _ in 0..(MAX_SCHEMA_DEPTH * 2) {
            schema = serde_json::json!({"type": "object", "properties": {"x": schema}});
        }
        let result = normalize_schema_for_provider(&schema, "gemini");

        // Levels 0..MAX_SCHEMA_DEPTH-1 are processed normally and keep their `x` property.
        let mut node = &result;
        for level in 0..MAX_SCHEMA_DEPTH {
            node = node
                .get("properties")
                .and_then(|p| p.get("x"))
                .unwrap_or_else(|| panic!("missing properties.x at level {level}"));
        }
        // The node at the cap is the truncated placeholder: the input continued
        // another MAX_SCHEMA_DEPTH levels here, so non-empty properties would
        // mean the depth backstop never fired.
        assert_eq!(node["type"], "object");
        assert_eq!(
            node["properties"],
            serde_json::json!({}),
            "depth cap must replace the remaining subtree with the empty-object placeholder: {node}"
        );
    }

    #[test]
    fn ref_fanout_bomb_is_budget_limited() {
        // Acyclic fan-out bomb: D0 → {2×D1}, D1 → {2×D2}, … D39 → leaf.
        // No cycle ever forms and the chain length (~40) stays far under
        // MAX_SCHEMA_DEPTH, so the cycle set and depth cap alone admit it —
        // yet full inlining would clone ~2^40 nodes and hang/OOM the daemon.
        // The shared MAX_SCHEMA_EXPANSIONS budget must make this return
        // promptly with placeholder nodes where the budget ran out.
        const LEVELS: usize = 40;
        let mut defs = serde_json::Map::new();
        for i in 0..LEVELS {
            let child = if i + 1 < LEVELS {
                serde_json::json!({"$ref": format!("#/$defs/D{}", i + 1)})
            } else {
                serde_json::json!({"type": "string"})
            };
            defs.insert(
                format!("D{i}"),
                serde_json::json!({
                    "type": "object",
                    "properties": {"a": child.clone(), "b": child}
                }),
            );
        }
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"root": {"$ref": "#/$defs/D0"}},
            "$defs": serde_json::Value::Object(defs)
        });

        let result = normalize_schema_for_provider(&schema, "gemini");

        let s = result.to_string();
        assert!(
            !s.contains("$ref"),
            "all $ref must be resolved/stripped: result is {} bytes",
            s.len()
        );
        // Each budgeted expansion clones one (small) definition, so the output
        // stays far below the ~2^40 nodes full inlining would produce.
        assert!(
            s.len() < 5_000_000,
            "output must be budget-bounded, got {} bytes",
            s.len()
        );

        // Budget exhaustion leaves the bare `{"type":"object"}` placeholder
        // (4096 expansions cannot cover 2^40 refs, so at least one must exist).
        fn contains_placeholder(v: &serde_json::Value) -> bool {
            match v {
                serde_json::Value::Object(m) => {
                    (m.len() == 1 && m.get("type").and_then(|t| t.as_str()) == Some("object"))
                        || m.values().any(contains_placeholder)
                }
                serde_json::Value::Array(a) => a.iter().any(contains_placeholder),
                _ => false,
            }
        }
        assert!(
            contains_placeholder(&result),
            "expansion budget must substitute placeholder nodes where it runs out"
        );
    }

    #[test]
    fn test_decision_trace_serialization_roundtrip() {
        let trace = DecisionTrace {
            tool_use_id: "toolu_abc123".to_string(),
            tool_name: "web_search".to_string(),
            input: serde_json::json!({"query": "rust async"}),
            rationale: Some("I need to search for information about Rust async".to_string()),
            recovered_from_text: false,
            execution_ms: 150,
            is_error: false,
            output_summary: "Found 10 results about Rust async programming".to_string(),
            iteration: 0,
            timestamp: chrono::Utc::now(),
        };
        let json = serde_json::to_string(&trace).unwrap();
        let deserialized: DecisionTrace = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.tool_name, "web_search");
        assert_eq!(deserialized.tool_use_id, "toolu_abc123");
        assert_eq!(deserialized.execution_ms, 150);
        assert!(!deserialized.is_error);
        assert!(!deserialized.recovered_from_text);
        assert!(deserialized.rationale.is_some());
    }

    #[test]
    fn test_decision_trace_without_rationale() {
        let trace = DecisionTrace {
            tool_use_id: "toolu_xyz".to_string(),
            tool_name: "file_read".to_string(),
            input: serde_json::json!({"path": "/tmp/test.txt"}),
            rationale: None,
            recovered_from_text: true,
            execution_ms: 5,
            is_error: true,
            output_summary: "File not found".to_string(),
            iteration: 2,
            timestamp: chrono::Utc::now(),
        };
        let json = serde_json::to_string(&trace).unwrap();
        assert!(json.contains("\"rationale\":null"));
        assert!(json.contains("\"recovered_from_text\":true"));
        assert!(json.contains("\"is_error\":true"));
    }

    #[test]
    fn test_tool_definition_serialization() {
        let tool = ToolDefinition {
            name: "web_search".to_string(),
            description: "Search the web".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query" }
                },
                "required": ["query"]
            }),
        };
        let json = serde_json::to_string(&tool).unwrap();
        assert!(json.contains("web_search"));
    }

    #[test]
    fn test_normalize_schema_strips_dollar_schema() {
        let schema = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        assert!(result.get("$schema").is_none());
        assert_eq!(result["type"], "object");
    }

    #[test]
    fn test_normalize_schema_flattens_anyof_nullable() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "value": {
                    "anyOf": [
                        { "type": "string" },
                        { "type": "null" }
                    ]
                }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        let value_prop = &result["properties"]["value"];
        assert_eq!(value_prop["type"], "string");
        assert_eq!(value_prop["nullable"], true);
        assert!(value_prop.get("anyOf").is_none());
    }

    /// `Optional[List[str]]` must keep its `items`; a bare `{type: array, nullable}` loses the element type and Gemini rejects arrays without `items`.
    #[test]
    fn test_normalize_schema_anyof_nullable_array_keeps_items() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "filters": {
                    "description": "Optional filters",
                    "anyOf": [
                        { "type": "array", "items": { "type": "integer", "format": "int64" } },
                        { "type": "null" }
                    ]
                }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        let prop = &result["properties"]["filters"];
        assert_eq!(prop["type"], "array");
        assert_eq!(prop["nullable"], true);
        assert_eq!(prop["items"], serde_json::json!({ "type": "integer" }));
        assert_eq!(prop["description"], "Optional filters");
        assert!(prop.get("anyOf").is_none());
    }

    /// `Optional[Model]` (after `$ref` inlining) must keep the model's `properties` / `required`, normalized recursively, while the outer `description` wins over the variant's.
    #[test]
    fn test_normalize_schema_anyof_nullable_object_keeps_properties() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "opts": {
                    "description": "outer",
                    "anyOf": [
                        { "$ref": "#/$defs/Opts" },
                        { "type": "null" }
                    ]
                }
            },
            "$defs": {
                "Opts": {
                    "type": "object",
                    "title": "Opts",
                    "description": "inner",
                    "additionalProperties": false,
                    "properties": {
                        "mode": { "type": ["string", "null"] },
                        "limit": { "type": "integer", "default": 5 }
                    },
                    "required": ["limit"]
                }
            }
        });
        let result = normalize_schema_for_provider(&schema, "openai");
        let prop = &result["properties"]["opts"];
        assert_eq!(prop["type"], "object");
        assert_eq!(prop["nullable"], true);
        assert_eq!(prop["description"], "outer");
        assert_eq!(prop["required"], serde_json::json!(["limit"]));
        assert_eq!(prop["properties"]["mode"]["type"], "string");
        assert_eq!(prop["properties"]["mode"]["nullable"], true);
        assert_eq!(
            prop["properties"]["limit"],
            serde_json::json!({ "type": "integer" })
        );
        assert!(prop.get("additionalProperties").is_none());
        assert!(prop.get("title").is_none());
    }

    #[test]
    fn test_normalize_schema_flattens_anyof_multi_type() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "value": {
                    "anyOf": [
                        { "type": "string" },
                        { "type": "number" }
                    ]
                }
            }
        });
        let result = normalize_schema_for_provider(&schema, "groq");
        let value_prop = &result["properties"]["value"];
        // Gemini rejects type arrays — should flatten to first type
        assert_eq!(value_prop["type"], "string");
        assert!(value_prop.get("anyOf").is_none());
    }

    #[test]
    fn test_normalize_schema_anthropic_passthrough() {
        let schema = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "anyOf": [{"type": "string"}]
        });
        let result = normalize_schema_for_provider(&schema, "anthropic");
        // Anthropic should get the original schema unchanged
        assert!(result.get("$schema").is_some());
    }

    #[test]
    fn test_normalize_schema_nested_properties() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "outer": {
                    "type": "object",
                    "properties": {
                        "inner": {
                            "$schema": "strip_me",
                            "type": "string"
                        }
                    }
                }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        assert!(result["properties"]["outer"]["properties"]["inner"]
            .get("$schema")
            .is_none());
    }

    #[test]
    fn test_normalize_schema_string_parsed_to_object() {
        // MCP servers may return inputSchema as a JSON string
        let schema = serde_json::Value::String(
            r#"{"type":"object","properties":{"query":{"type":"string"}}}"#.to_string(),
        );
        let result = normalize_schema_for_provider(&schema, "openai");
        assert!(result.is_object());
        assert_eq!(result["type"], "object");
        assert!(result["properties"]["query"].is_object());
    }

    #[test]
    fn test_normalize_schema_null_becomes_empty_object() {
        let schema = serde_json::Value::Null;
        let result = normalize_schema_for_provider(&schema, "openai");
        assert!(result.is_object());
        assert_eq!(result["type"], "object");
    }

    #[test]
    fn test_normalize_schema_unparseable_string_becomes_empty_object() {
        let schema = serde_json::Value::String("not valid json".to_string());
        let result = normalize_schema_for_provider(&schema, "openai");
        assert!(result.is_object());
        assert_eq!(result["type"], "object");
    }

    #[test]
    fn test_normalize_schema_number_becomes_empty_object() {
        let schema = serde_json::json!(42);
        let result = normalize_schema_for_provider(&schema, "openai");
        assert!(result.is_object());
        assert_eq!(result["type"], "object");
    }

    #[test]
    fn test_normalize_schema_string_with_dollar_schema_stripped() {
        // String schema that contains $schema — should be parsed AND normalized
        let schema = serde_json::Value::String(
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","type":"object","properties":{}}"#.to_string(),
        );
        let result = normalize_schema_for_provider(&schema, "openai");
        assert!(result.is_object());
        assert_eq!(result["type"], "object");
        assert!(result.get("$schema").is_none());
    }

    #[test]
    fn test_normalize_strips_additional_properties() {
        let schema = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "name": { "type": "string", "default": "hello", "title": "Name" }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        assert!(result.get("additionalProperties").is_none());
        assert!(result["properties"]["name"].get("default").is_none());
        assert!(result["properties"]["name"].get("title").is_none());
        assert_eq!(result["properties"]["name"]["type"], "string");
    }

    #[test]
    fn test_normalize_resolves_refs() {
        let schema = serde_json::json!({
            "type": "object",
            "$defs": {
                "Color": {
                    "type": "string",
                    "enum": ["red", "green", "blue"]
                }
            },
            "properties": {
                "color": { "$ref": "#/$defs/Color" }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        assert!(result.get("$defs").is_none());
        assert_eq!(result["properties"]["color"]["type"], "string");
        assert!(result["properties"]["color"]["enum"].is_array());
    }

    #[test]
    fn test_normalize_strips_defs_without_refs() {
        let schema = serde_json::json!({
            "type": "object",
            "$defs": { "Unused": { "type": "number" } },
            "properties": {
                "x": { "type": "string" }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        assert!(result.get("$defs").is_none());
        assert_eq!(result["properties"]["x"]["type"], "string");
    }

    // --- Issue #488 tests ---

    #[test]
    fn test_normalize_strips_const() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "version": { "type": "string", "const": "v1" }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        assert!(result["properties"]["version"].get("const").is_none());
        assert_eq!(result["properties"]["version"]["type"], "string");
    }

    #[test]
    fn test_normalize_strips_format() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "created_at": { "type": "string", "format": "date-time" },
                "email": { "type": "string", "format": "email" }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        assert!(result["properties"]["created_at"].get("format").is_none());
        assert!(result["properties"]["email"].get("format").is_none());
        assert_eq!(result["properties"]["created_at"]["type"], "string");
        assert_eq!(result["properties"]["email"]["type"], "string");
    }

    #[test]
    fn test_normalize_flattens_oneof_nullable() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "value": {
                    "oneOf": [
                        { "type": "string" },
                        { "type": "null" }
                    ]
                }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        let value_prop = &result["properties"]["value"];
        assert_eq!(value_prop["type"], "string");
        assert_eq!(value_prop["nullable"], true);
        assert!(value_prop.get("oneOf").is_none());
    }

    #[test]
    fn test_normalize_strips_oneof_complex() {
        // Complex oneOf that can't be flattened — should be stripped entirely
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "data": {
                    "oneOf": [
                        { "type": "object", "properties": { "a": { "type": "string" } } },
                        { "type": "object", "properties": { "b": { "type": "number" } } }
                    ]
                }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        let data_prop = &result["properties"]["data"];
        assert!(data_prop.get("oneOf").is_none());
    }

    #[test]
    fn test_normalize_flattens_type_array_nullable() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": ["string", "null"] }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        let name_prop = &result["properties"]["name"];
        assert_eq!(name_prop["type"], "string");
        assert_eq!(name_prop["nullable"], true);
    }

    #[test]
    fn test_normalize_flattens_type_array_multi() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "value": { "type": ["string", "number", "null"] }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        let value_prop = &result["properties"]["value"];
        // Should pick first non-null type
        assert_eq!(value_prop["type"], "string");
        assert_eq!(value_prop["nullable"], true);
    }

    #[test]
    fn test_normalize_flattens_type_array_single() {
        // Single-element type array
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "x": { "type": ["integer"] }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        assert_eq!(result["properties"]["x"]["type"], "integer");
        assert!(result["properties"]["x"].get("nullable").is_none());
    }

    #[test]
    fn test_normalize_strips_anyof_complex() {
        // Complex anyOf that can't be flattened — should be stripped entirely
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "payload": {
                    "anyOf": [
                        { "type": "object", "properties": { "url": { "type": "string" } } },
                        { "type": "array", "items": { "type": "string" } }
                    ]
                }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        let payload_prop = &result["properties"]["payload"];
        assert!(payload_prop.get("anyOf").is_none());
    }

    #[test]
    fn test_normalize_injects_items_for_array_without_items() {
        // MCP tools often send array params without `items` — Gemini rejects these.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "fields": { "type": "array", "description": "List of fields" },
                "filters": { "type": "array" }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        // Both array properties must have `items` injected
        assert_eq!(result["properties"]["fields"]["items"]["type"], "string");
        assert_eq!(result["properties"]["filters"]["items"]["type"], "string");
    }

    #[test]
    fn test_normalize_array_without_items_fallback_is_string_for_all_strict_providers() {
        // The string fallback is NOT Gemini-specific — every strict-validator
        // provider goes through the same worker. Lock that contract in: the
        // same input must yield the same fallback for gemini, openai, groq.
        // (anthropic short-circuits and keeps the schema as-is — also covered.)
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "tags": { "type": "array" }
            }
        });

        for provider in ["gemini", "openai", "groq"] {
            let result = normalize_schema_for_provider(&schema, provider);
            assert_eq!(
                result["properties"]["tags"]["items"]["type"], "string",
                "provider={provider} must inject string items fallback"
            );
        }

        // Anthropic short-circuits — schema is preserved verbatim, no items
        // injected (Anthropic does not require items for array params).
        let anthropic_result = normalize_schema_for_provider(&schema, "anthropic");
        assert!(
            anthropic_result["properties"]["tags"]
                .get("items")
                .is_none(),
            "anthropic must NOT inject items — schema is passed through unchanged"
        );
    }

    #[test]
    fn test_normalize_array_fallback_warns_caller_via_log() {
        // The fallback is intentionally lossy when the array's true element
        // type is not `string` — e.g. an array of integers normalized for
        // Gemini will be told to emit string elements. We document this here
        // so future readers cannot mistake the fallback for type inference.
        //
        // The accompanying production code emits a `tracing::warn!` on every
        // fallback so the gap surfaces in logs. We don't capture the log here
        // (would require an extra dev-dep) — this test exists to:
        //   1. Pin the fallback type as `string` (regression).
        //   2. Carry the rationale in code so it's discoverable from a search
        //      for `array_without_items` or `string_default`.
        let int_array_schema = serde_json::json!({
            "type": "object",
            "properties": {
                "ids": { "type": "array", "description": "list of numeric ids" }
            }
        });
        let result = normalize_schema_for_provider(&int_array_schema, "gemini");
        // The fallback is `string`, even though the description hints at numbers.
        // This is the "better than missing items" trade-off — callers should
        // declare `items` explicitly to get correct typing.
        assert_eq!(result["properties"]["ids"]["items"]["type"], "string");
    }

    #[test]
    fn test_normalize_preserves_existing_items() {
        // If `items` already exists, it must not be overwritten
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "ids": {
                    "type": "array",
                    "items": { "type": "integer" }
                }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        assert_eq!(result["properties"]["ids"]["items"]["type"], "integer");
    }

    #[test]
    fn test_normalize_combined_issue_488() {
        // Real-world schema combining multiple #488 issues
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "api_version": { "type": "string", "const": "v2", "format": "semver" },
                "timestamp": { "type": "string", "format": "date-time" },
                "label": {
                    "oneOf": [
                        { "type": "string" },
                        { "type": "null" }
                    ]
                },
                "tags": { "type": ["string", "null"] }
            }
        });
        let result = normalize_schema_for_provider(&schema, "gemini");
        // const and format stripped
        assert!(result["properties"]["api_version"].get("const").is_none());
        assert!(result["properties"]["api_version"].get("format").is_none());
        assert!(result["properties"]["timestamp"].get("format").is_none());
        // oneOf flattened
        assert_eq!(result["properties"]["label"]["type"], "string");
        assert_eq!(result["properties"]["label"]["nullable"], true);
        assert!(result["properties"]["label"].get("oneOf").is_none());
        // type array flattened
        assert_eq!(result["properties"]["tags"]["type"], "string");
        assert_eq!(result["properties"]["tags"]["nullable"], true);
    }

    // -----------------------------------------------------------------------
    // ToolResult tests (Step 1 from plan)
    // -----------------------------------------------------------------------

    #[test]
    fn test_tool_result_ok_constructor() {
        let result = ToolResult::ok("toolu_abc".to_string(), "Success".to_string());
        assert_eq!(result.tool_use_id, "toolu_abc");
        assert_eq!(result.content, "Success");
        assert!(!result.is_error);
        assert_eq!(result.status, ToolExecutionStatus::Completed);
    }

    #[test]
    fn test_tool_result_error_constructor() {
        let result = ToolResult::error("toolu_abc".to_string(), "Failed".to_string());
        assert_eq!(result.tool_use_id, "toolu_abc");
        assert_eq!(result.content, "Failed");
        assert!(result.is_error);
        assert_eq!(result.status, ToolExecutionStatus::Error);
    }

    #[test]
    fn test_tool_result_waiting_approval_constructor() {
        let result = ToolResult::waiting_approval(
            "toolu_abc".to_string(),
            "req-123".to_string(),
            "shell_exec".to_string(),
        );
        assert_eq!(result.tool_use_id, "toolu_abc");
        assert!(!result.is_error);
        assert_eq!(result.status, ToolExecutionStatus::WaitingApproval);
        assert_eq!(result.approval_request_id, Some("req-123".to_string()));
        assert_eq!(result.tool_name, Some("shell_exec".to_string()));
    }

    #[test]
    fn test_tool_result_serde_roundtrip() {
        let original = ToolResult::waiting_approval(
            "toolu_abc".to_string(),
            "req-123".to_string(),
            "shell_exec".to_string(),
        );
        let json = serde_json::to_string(&original).unwrap();
        let deserialized: ToolResult = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.tool_use_id, original.tool_use_id);
        assert_eq!(deserialized.status, original.status);
        assert_eq!(
            deserialized.approval_request_id,
            original.approval_request_id
        );
        assert_eq!(deserialized.tool_name, original.tool_name);
    }

    #[test]
    fn test_tool_result_deserialization_old_format() {
        // Old format without status field
        let json = r#"{
            "tool_use_id": "toolu_old",
            "content": "Old result",
            "is_error": false
        }"#;
        let result: ToolResult = serde_json::from_str(json).unwrap();
        assert_eq!(result.tool_use_id, "toolu_old");
        assert_eq!(result.content, "Old result");
        assert!(!result.is_error);
        assert_eq!(result.status, ToolExecutionStatus::Completed); // Default
    }

    #[test]
    fn test_tool_result_default() {
        let result = ToolResult::default();
        assert_eq!(result.status, ToolExecutionStatus::Completed);
        assert!(!result.is_error);
    }

    #[test]
    fn test_tool_execution_status_is_error() {
        assert!(!ToolExecutionStatus::Completed.is_error());
        assert!(ToolExecutionStatus::Error.is_error());
        assert!(!ToolExecutionStatus::WaitingApproval.is_error());
        assert!(ToolExecutionStatus::Denied.is_error());
        assert!(ToolExecutionStatus::Expired.is_error());
        assert!(ToolExecutionStatus::ModifyAndRetry.is_error());
        assert!(!ToolExecutionStatus::Skipped.is_error());
    }

    #[test]
    fn test_tool_execution_status_is_soft_error() {
        assert!(!ToolExecutionStatus::Completed.is_soft_error());
        assert!(!ToolExecutionStatus::Error.is_soft_error());
        assert!(!ToolExecutionStatus::WaitingApproval.is_soft_error());
        assert!(ToolExecutionStatus::Denied.is_soft_error());
        assert!(!ToolExecutionStatus::Expired.is_soft_error());
        assert!(ToolExecutionStatus::ModifyAndRetry.is_soft_error());
        assert!(ToolExecutionStatus::Skipped.is_soft_error());
    }

    #[test]
    fn test_deferred_tool_execution_serialization() {
        let deferred = DeferredToolExecution {
            agent_id: "agent-1".to_string(),
            tool_use_id: "toolu_abc".to_string(),
            tool_name: "shell_exec".to_string(),
            input: serde_json::json!({"cmd": "ls -la"}),
            allowed_tools: Some(vec!["shell_exec".to_string()]),
            allowed_env_vars: Some(vec!["OPENAI_API_KEY".to_string()]),
            exec_policy: Some(crate::config::ExecPolicy {
                mode: crate::config::ExecSecurityMode::Full,
                ..Default::default()
            }),
            sender_id: Some("user-123".to_string()),
            channel: Some("telegram".to_string()),
            chat_id: Some("group-456".to_string()),
            account_id: None,
            workspace_root: Some(std::path::PathBuf::from("/tmp")),
            force_human: false,
            session_id: None,
            taint_egress: None,
        };
        let json = serde_json::to_string(&deferred).unwrap();
        let deserialized: DeferredToolExecution = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.agent_id, "agent-1");
        assert_eq!(deserialized.tool_use_id, "toolu_abc");
        assert_eq!(deserialized.tool_name, "shell_exec");
        assert_eq!(
            deserialized.allowed_env_vars,
            Some(vec!["OPENAI_API_KEY".to_string()])
        );
        assert_eq!(
            deserialized.exec_policy.as_ref().map(|p| p.mode),
            Some(crate::config::ExecSecurityMode::Full)
        );
        assert_eq!(deserialized.sender_id, Some("user-123".to_string()));
    }
}
