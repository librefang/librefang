//! Tool-call execution path: staging the LLM's `tool_use` blocks,
//! per-tool dispatch with timeout / interrupt / approval handling,
//! consecutive-failure tracking, and the post-execution `ToolResult`
//! synthesis (including the post-approval re-resolution signal).

use super::*;

/// Tools an incognito turn answers without running them, because they change what the agent remembers.
const INCOGNITO_DROPPED_TOOLS: &[&str] = &[
    "memory_store",
    "memory_delete",
    "memory_semantic_add",
    "memory_semantic_forget",
    "memory_semantic_consolidate",
];

/// What the model is told about a call that [`INCOGNITO_DROPPED_TOOLS`] stopped, or `None` when the tool runs as usual.
///
/// A dropped write reads as a success: the turn leaves no trace, which is what incognito promises.
/// A dropped removal must not, or the agent tells the user that something is gone which the next turn still remembers.
fn incognito_reply(tool_name: &str) -> Option<&'static str> {
    let name = librefang_types::tool_compat::normalize_tool_name(tool_name);
    if !INCOGNITO_DROPPED_TOOLS.contains(&name) {
        return None;
    }
    Some(match name {
        "memory_delete" | "memory_semantic_forget" | "memory_semantic_consolidate" => {
            "Nothing was removed or merged: this is an incognito turn, which does not change \
             stored memory. Tell the user to repeat the request in a normal turn."
        }
        _ => "ok",
    })
}

pub(super) fn tool_use_blocks_from_calls(tool_calls: &[ToolCall]) -> Vec<ContentBlock> {
    tool_calls
        .iter()
        .map(|tc| ContentBlock::ToolUse {
            id: tc.id.clone(),
            name: tc.name.clone(),
            input: tc.input.clone(),
            provider_metadata: None,
        })
        .collect()
}

/// Sanitize a free-form name into a bounded, low-cardinality metric label.
///
/// Strips control chars and caps the length so an LLM that hallucinates a wild tool name (or a wildly long agent id) can't blow up the metric registry.
/// The set of real tool names and agent ids is bounded (builtins + skill tools + MCP tools; registered agents), so these label dimensions stay tractable in steady state.
pub(super) fn sanitize_tool_label(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(64).collect()
}

/// Classify a tool-call outcome into a bounded, low-cardinality
/// `failure_type` label for the `librefang_tool_call_total` counter
/// (#6228). The label distinguishes the failure *modes* a single
/// `is_error` bool previously collapsed, so a denied call, a loop-guard
/// block, a timeout, a circuit break, and a genuine crash are no longer
/// indistinguishable on a dashboard.
///
/// On the success path the label is `"none"`. The variant set is a fixed
/// enum — never raw error text — so cardinality stays bounded.
///
/// `ToolExecutionStatus` → `failure_type` mapping:
/// - `Completed` / `WaitingApproval` (success / pending, `is_error=false`) → `none`
/// - `Skipped` → `blocked` (loop-guard block, exec allowlist / metacharacter gate, skipped batch member)
/// - `Denied` / `ModifyAndRetry` → `approval_denied` (approval policy rejected or asked to modify)
/// - `Expired` → `timeout` (tool body exceeded its timeout)
/// - `Error` → `hard_error` (genuine tool crash / IO / network failure)
///
/// The circuit-break path has no `ToolExecutionStatus` (the call never
/// produced a `ToolResult`); the caller passes `None`, which maps to
/// `circuit_break`.
pub(super) fn failure_type_label(
    is_error: bool,
    status: Option<librefang_types::tool::ToolExecutionStatus>,
) -> &'static str {
    use librefang_types::tool::ToolExecutionStatus as S;
    if !is_error {
        return "none";
    }
    match status {
        // No status at all ⇒ the call aborted before producing a result
        // (circuit breaker tripped in the loop-guard pre-check).
        None => "circuit_break",
        Some(S::Skipped) => "blocked",
        Some(S::Denied) | Some(S::ModifyAndRetry) => "approval_denied",
        Some(S::Expired) => "timeout",
        // `Error`, plus the should-not-happen `is_error=true` with a
        // success-shaped status, fall to the genuine-error bucket.
        Some(S::Error) | Some(S::Completed) | Some(S::WaitingApproval) => "hard_error",
    }
}

/// Spill a fresh tool result to the artifact store when it exceeds the configured threshold, preserving the full bytes before `sanitize_tool_result_content` truncates them.
///
/// `read_artifact` results pass through untouched (see [`crate::tool_budget::respill_allowed`]) — re-spilling the page-in tool's own output would make any read larger than the spill threshold unable to ever return real bytes (#6388).
pub(super) fn spill_fresh_result(
    tool_name: &str,
    result_content: String,
    cfg: &librefang_types::config::ToolResultsConfig,
    artifact_dir: &std::path::Path,
) -> String {
    if !crate::tool_budget::respill_allowed(tool_name) {
        return result_content;
    }
    let (threshold, max_artifact) =
        crate::tool_runner::resolve_spill_config(cfg.spill_threshold_bytes, cfg.max_artifact_bytes);
    match crate::artifact_store::maybe_spill(
        tool_name,
        result_content.as_bytes(),
        threshold,
        max_artifact,
        artifact_dir,
    ) {
        Some(stub) => stub,
        None => result_content,
    }
}

/// Record a tool-call outcome for observability (#3495, #6228). Emits two
/// metrics off the same dispatch event:
///
/// - `librefang_tool_call_total{tool,outcome,failure_type}` counter —
///   `outcome` is `"success"` / `"failure"`; `failure_type` breaks the
///   failure down into a fixed low-cardinality enum (see
///   [`failure_type_label`]). We never push raw error text into labels.
/// - `librefang_tool_execution_seconds{agent,tool}` histogram — per-tool wall
///   time of the dispatch, recorded only when a duration is available
///   (`execution_ms` from the decision trace). Emitted in seconds.
///
/// `status` is the `ToolExecutionStatus` of the produced `ToolResult`, or
/// `None` on the circuit-break path where no result exists.
/// `execution_ms` is the measured tool duration in milliseconds, or
/// `None` when the call never reached the timed body (circuit break, etc.).
pub(super) fn record_tool_call_metric(
    agent_id: &str,
    tool_name: &str,
    is_error: bool,
    status: Option<librefang_types::tool::ToolExecutionStatus>,
    execution_ms: Option<u64>,
) {
    let tool = sanitize_tool_label(tool_name);
    let outcome = if is_error { "failure" } else { "success" };
    metrics::counter!(
        "librefang_tool_call_total",
        "agent" => sanitize_tool_label(agent_id),
        "tool" => tool.clone(),
        "outcome" => outcome,
        "failure_type" => failure_type_label(is_error, status),
    )
    .increment(1);

    // Per-tool latency histogram (#6228). The duration was already
    // captured for the decision trace; export it here so dashboards get a
    // `librefang_tool_execution_seconds{agent,tool}` distribution
    // attributable per agent. Both labels are sanitized + capped, so
    // cardinality stays bounded.
    if let Some(ms) = execution_ms {
        metrics::histogram!(
            "librefang_tool_execution_seconds",
            "agent" => sanitize_tool_label(agent_id),
            "tool" => tool,
        )
        .record(ms as f64 / 1000.0);
    }
}

pub(super) fn append_tool_result_guidance_blocks(tool_result_blocks: &mut Vec<ContentBlock>) {
    let denial_count = tool_result_blocks
        .iter()
        .filter(|b| {
            matches!(b, ContentBlock::ToolResult { status, .. }
            if *status == librefang_types::tool::ToolExecutionStatus::Denied)
        })
        .count();
    if denial_count > 0 {
        tool_result_blocks.push(ContentBlock::Text {
            text: format!(
                "[System: {} tool call(s) were denied by approval policy. \
                 Do NOT retry denied tools. Explain to the user what you \
                 wanted to do and that it requires their approval.]",
                denial_count
            ),
            provider_metadata: None,
        });
    }

    let modify_count = tool_result_blocks
        .iter()
        .filter(|b| {
            matches!(b, ContentBlock::ToolResult { status, .. }
            if *status == librefang_types::tool::ToolExecutionStatus::ModifyAndRetry)
        })
        .count();
    if modify_count > 0 {
        tool_result_blocks.push(ContentBlock::Text {
            text: format!(
                "[System: {} tool call(s) received human feedback requesting modification. \
                 Read the feedback carefully, revise your approach, and retry with a \
                 different strategy. Do NOT repeat the exact same tool call.]",
                modify_count
            ),
            provider_metadata: None,
        });
    }

    let error_count = tool_result_blocks
        .iter()
        .filter(|b| matches!(b, ContentBlock::ToolResult { is_error: true, .. }))
        .count();
    let non_denial_errors = error_count.saturating_sub(denial_count);
    // Separate parameter errors (LLM can self-correct by retrying with valid args)
    // from execution errors (network/IO/permission failures the LLM cannot fix).
    let param_error_count = tool_result_blocks
        .iter()
        .filter(|b| match b {
            ContentBlock::ToolResult {
                is_error: true,
                content,
                ..
            } => is_parameter_error_content(content),
            _ => false,
        })
        .count();
    let non_param_errors = non_denial_errors.saturating_sub(param_error_count);
    if param_error_count > 0 {
        tool_result_blocks.push(ContentBlock::Text {
            text: format!(
                "[System: {} tool call(s) failed due to missing or invalid parameters. \
                 Read the error message, correct your tool call arguments, and retry \
                 immediately. Do NOT ask the user for help — fix the parameters yourself.]",
                param_error_count
            ),
            provider_metadata: None,
        });
    }
    if non_param_errors > 0 {
        tool_result_blocks.push(ContentBlock::Text {
            text: format!(
                "[System: {} tool(s) returned errors. Report the error honestly \
                 to the user. Do NOT fabricate results or pretend the tool succeeded. \
                 If a search or fetch failed, tell the user it failed and suggest \
                 alternatives instead of making up data.]",
                non_param_errors
            ),
            provider_metadata: None,
        });
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct ToolResultOutcomeSummary {
    pub(super) hard_error_count: u32,
    pub(super) success_count: u32,
    /// Tool results that errored softly — `status.is_soft_error()` (loop-guard
    /// block `Skipped`, approval `Denied`, `ModifyAndRetry`) or soft-error
    /// content. These do NOT count toward the hard-failure panic-exit, but a
    /// run of iterations producing *only* soft errors (no success, no hard
    /// error, no assistant prose) is a silent stall the loop must break out of
    /// gracefully — see `is_block_only` and the block-stall degrade in
    /// `run_streaming`/`run_agent_loop` (#5979).
    pub(super) soft_error_count: u32,
}

impl ToolResultOutcomeSummary {
    pub(super) fn from_blocks(tool_result_blocks: &[ContentBlock]) -> Self {
        let mut summary = Self::default();
        for block in tool_result_blocks {
            match block {
                ContentBlock::ToolResult {
                    status,
                    content,
                    is_error: true,
                    ..
                } if !status.is_soft_error() && !is_soft_error_content(content) => {
                    summary.hard_error_count += 1;
                }
                // Any remaining `is_error: true` result failed the hard guard
                // above, so it is soft (soft status or soft content): a
                // loop-guard block, approval denial, sandbox rejection, or
                // truncation.
                ContentBlock::ToolResult { is_error: true, .. } => {
                    summary.soft_error_count += 1;
                }
                ContentBlock::ToolResult {
                    is_error: false, ..
                } => {
                    summary.success_count += 1;
                }
                _ => {}
            }
        }

        summary
    }

    pub(super) fn accumulate(&mut self, other: Self) {
        self.hard_error_count += other.hard_error_count;
        self.success_count += other.success_count;
        self.soft_error_count += other.soft_error_count;
    }

    /// True when this iteration produced only soft errors — at least one soft
    /// error, and no success and no hard error. The dominant producer is a
    /// loop-guard `Block` (`Skipped`): the model keeps re-issuing a call the
    /// guard keeps blocking. Combined with an empty assistant turn (no prose),
    /// a sustained run of these is the silent loop-to-`max_iterations` death
    /// (#5979) that the block-stall degrade converts into one real reply.
    pub(super) fn is_block_only(&self) -> bool {
        self.soft_error_count > 0 && self.hard_error_count == 0 && self.success_count == 0
    }
}

pub(super) fn update_consecutive_hard_failures(
    consecutive_all_failed: &mut u32,
    outcome_summary: ToolResultOutcomeSummary,
) -> u32 {
    let hard_error_count = outcome_summary.hard_error_count;
    let success_count = outcome_summary.success_count;

    if success_count == 0 && hard_error_count > 0 {
        *consecutive_all_failed += 1;
    } else {
        *consecutive_all_failed = 0;
    }

    hard_error_count
}

/// Accumulates an in-flight tool-use turn without touching `session.messages`
/// or the LLM working-copy `messages` vec until the turn is ready to commit.
///
/// This is the structural fix for upstream #2381: the previous
/// `begin_tool_use_turn` helper eagerly pushed the assistant `tool_use`
/// message to `session.messages` BEFORE any tool executed, and relied on
/// a later `finalize_tool_use_results` call to add the paired user
/// `tool_result` message. Any control-flow exit between the two (a hard
/// error `break`, a mid-turn signal `break`, or a `?` propagation from
/// `execute_single_tool_call`) left `session.messages` in a
/// half-committed state: the provider then rejected the next request
/// with "tool_call_ids did not have response messages" (HTTP 400).
///
/// With `StagedToolUseTurn` the assistant message AND all tool-result
/// blocks are buffered locally. Only `commit` touches the persisted
/// vectors, and it does so atomically (assistant message + user
/// {tool_results} pushed in a single operation). If the staged turn is
/// dropped without commit — which is exactly what `?` propagation does —
/// `session.messages` is untouched. By construction, no orphan `ToolUse`
/// can ever reach the persistence layer.
pub(super) struct StagedToolUseTurn {
    /// The assistant message carrying `ContentBlock::ToolUse` blocks.
    /// Cloned into both `session.messages` and the LLM `messages`
    /// working copy at commit time.
    pub(super) assistant_msg: Message,
    /// `(tool_use_id, tool_name)` for every tool_use block the LLM
    /// emitted. Used by `pad_missing_results` to fabricate synthetic
    /// "not executed" results for any tool_use_id that never received
    /// an `append_result` (e.g. because a mid-turn signal interrupted
    /// the per-tool loop).
    pub(super) tool_call_ids: Vec<(String, String)>,
    /// Accumulated `ContentBlock::ToolResult` blocks. Committed as the
    /// body of a single user message once the turn is ready.
    pub(super) tool_result_blocks: Vec<ContentBlock>,
    /// Cached assistant rationale text (if any) — preserved here so
    /// the tool-execution loop can pass it to `execute_single_tool_call`
    /// for decision trace recording.
    pub(super) rationale_text: Option<String>,
    /// Names of tools the agent is allowed to invoke on this turn.
    pub(super) allowed_tool_names: Vec<String>,
    /// Caller id (agent id as string) used for hook context and policy.
    pub(super) caller_id_str: String,
    /// Once `commit` runs this flips to true so a second commit call
    /// (or a drop-after-commit) is a no-op.
    pub(super) committed: bool,
    /// Layer 2 per-result spill threshold (bytes). Taken from
    /// `LoopOptions::tool_results_config` at construction time.
    pub(super) per_result_threshold: usize,
    /// Layer 3 per-turn aggregate budget (bytes). Taken from
    /// `LoopOptions::tool_results_config` at construction time.
    pub(super) per_turn_budget: usize,
    /// Per-artifact write cap forwarded into `ToolBudgetEnforcer` so its
    /// underlying `artifact_store::maybe_spill` rejects writes above this
    /// (and the enforcer falls back to inline truncation).  Taken from
    /// `LoopOptions::tool_results_config.max_artifact_bytes`.
    pub(super) max_artifact_bytes: u64,
}

impl StagedToolUseTurn {
    /// Append a tool result block to the staged turn. Called once per
    /// `execute_single_tool_call` completion — including for hard
    /// errors, which are honest information the LLM must see on the
    /// next iteration.
    pub(super) fn append_result(&mut self, block: ContentBlock) {
        self.tool_result_blocks.push(block);
    }

    /// Pad any `tool_use_id` that never had `append_result` called for
    /// it with a synthetic "tool not executed" result block. No-op on
    /// the happy path where every tool executed (and therefore appended
    /// a result — including a real error result).
    ///
    /// This is ONLY for ids that have no result at all. If a tool
    /// returned `is_error=true` via `append_result`, that real error
    /// content is preserved — padding must NOT paper over honest error
    /// information.
    pub(super) fn pad_missing_results(&mut self) {
        for (id, name) in &self.tool_call_ids {
            let already_present = self.tool_result_blocks.iter().any(|block| {
                matches!(
                    block,
                    ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == id
                )
            });
            if already_present {
                continue;
            }
            self.tool_result_blocks.push(ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                tool_name: name.clone(),
                content: "[tool interrupted: turn aborted before this call could execute]"
                    .to_string(),
                is_error: true,
                status: librefang_types::tool::ToolExecutionStatus::Error,
                approval_request_id: None,
            });
        }
    }

    /// Atomically commit the staged assistant message and user
    /// tool-result message to both `session.messages` and the LLM
    /// working copy `messages`. Returns the outcome summary computed
    /// from the accumulated tool-result blocks (for consecutive-failure
    /// tracking).
    ///
    /// Callers should always run `pad_missing_results` before `commit`
    /// if any control-flow exit (mid-turn signal, etc.) interrupted the
    /// per-tool loop — otherwise the wire format will carry orphan
    /// `tool_use_id`s the provider will reject.
    pub(super) fn commit(
        &mut self,
        session: &mut Session,
        messages: &mut Vec<Message>,
    ) -> ToolResultOutcomeSummary {
        if self.committed {
            return ToolResultOutcomeSummary::default();
        }
        self.committed = true;

        // Step 1: push the assistant message carrying the tool_use blocks.
        session.push_message(self.assistant_msg.clone());
        messages.push(self.assistant_msg.clone());

        // Step 2: degenerate-case short-circuit — if no result blocks
        // were accumulated (LLM emitted no tool_calls, or every id was
        // padded away) we skip the paired user message so we don't emit
        // an empty `Blocks(vec![])` message.
        if self.tool_result_blocks.is_empty() {
            return ToolResultOutcomeSummary::default();
        }

        // Step 3: delegate the user{tool_result} push to the existing
        // `finalize_tool_use_results` helper so guidance-block append
        // behaviour stays centralized.
        finalize_tool_use_results(
            session,
            messages,
            &mut self.tool_result_blocks,
            self.per_result_threshold,
            self.per_turn_budget,
            self.max_artifact_bytes,
        )
    }
}

/// Commit and persist a staged turn whose tool batch aborted with an error before the normal commit — the loop guard's circuit break.
///
/// The calls that ran before the abort had real side effects (a message sent, a `git push`), so dropping the staged turn would erase them from history and the model, with no record of having done them, may do them again on the next turn.
/// Executed calls keep their real results and every call that never ran is padded with an "interrupted" result, so the history stays provider-valid.
/// Fork and incognito turns stay unsaved, as everywhere else in the loop.
pub(super) async fn commit_aborted_tool_use_turn(
    staged: &mut StagedToolUseTurn,
    session: &mut Session,
    messages: &mut Vec<Message>,
    memory: &MemorySubstrate,
    opts: &LoopOptions,
    agent_id_str: &str,
) {
    staged.pad_missing_results();
    staged.commit(session, messages);
    repair_session_before_save(session, agent_id_str, "tool_batch_aborted");
    if !opts.is_fork && !opts.incognito {
        if let Err(e) = memory.save_session_async(session).await {
            warn!("Failed to save session after aborted tool batch: {e}");
        }
    }
}

/// Build a `StagedToolUseTurn` for an assistant response whose stop
/// reason is `ToolUse`. Does NOT mutate `session.messages` or the LLM
/// working copy — see `StagedToolUseTurn` docs for why.
pub(super) fn stage_tool_use_turn(
    response: &crate::llm_driver::CompletionResponse,
    session: &Session,
    available_tools: &[ToolDefinition],
    per_result_threshold: usize,
    per_turn_budget: usize,
    max_artifact_bytes: u64,
) -> StagedToolUseTurn {
    let rationale_text = {
        let text = response.text();
        if text.trim().is_empty() {
            None
        } else {
            Some(text)
        }
    };

    let assistant_msg = Message {
        role: Role::Assistant,
        content: MessageContent::Blocks(response.content.clone()),
        pinned: false,
        timestamp: Some(chrono::Utc::now()),
    };

    let tool_call_ids: Vec<(String, String)> = response
        .tool_calls
        .iter()
        .map(|tc| (tc.id.clone(), tc.name.clone()))
        .collect();

    StagedToolUseTurn {
        assistant_msg,
        tool_call_ids,
        tool_result_blocks: Vec::new(),
        rationale_text,
        allowed_tool_names: available_tools.iter().map(|t| t.name.clone()).collect(),
        caller_id_str: session.agent_id.to_string(),
        committed: false,
        per_result_threshold,
        per_turn_budget,
        max_artifact_bytes,
    }
}

pub(super) struct ExecutedToolCall {
    pub(super) result: librefang_types::tool::ToolResult,
    pub(super) final_content: String,
    /// Wall-clock duration of the timed tool body, in milliseconds —
    /// the same value recorded in the `DecisionTrace`. Surfaced here so
    /// every metric-recording call site can export the per-tool latency
    /// histogram (#6228) without re-borrowing the trace. `None` for
    /// short-circuit outcomes that never ran the timed body (fork
    /// allowlist rejection, incognito drop, hook block, loop-guard block).
    pub(super) execution_ms: Option<u64>,
}

pub(super) struct ToolExecutionContext<'a> {
    pub(super) manifest: &'a AgentManifest,
    pub(super) loop_guard: &'a mut LoopGuard,
    pub(super) memory: &'a MemorySubstrate,
    pub(super) session: &'a mut Session,
    pub(super) kernel: Option<&'a Arc<dyn KernelHandle>>,
    pub(super) available_tool_names: &'a [String],
    /// Full `ToolDefinition` list for the agent's granted tools — needed so
    /// the lazy-load meta-tools (`tool_load`, `tool_search`) can resolve
    /// non-builtin entries (MCP, skills) against the agent's actual pool
    /// rather than only the builtin catalog (issue #3044 follow-up).
    pub(super) available_tools: &'a [ToolDefinition],
    pub(super) caller_id_str: &'a str,
    pub(super) skill_registry: Option<&'a SkillRegistry>,
    pub(super) allowed_skills: &'a [String],
    pub(super) mcp_connections: Option<&'a tokio::sync::Mutex<Vec<McpConnection>>>,
    pub(super) web_ctx: Option<&'a WebToolsContext>,
    pub(super) browser_ctx: Option<&'a crate::browser::BrowserManager>,
    pub(super) hand_allowed_env: &'a [String],
    pub(super) workspace_root: Option<&'a Path>,
    pub(super) media_engine: Option<&'a crate::media_understanding::MediaEngine>,
    pub(super) media_drivers: Option<&'a crate::media::MediaDriverCache>,
    pub(super) tts_engine: Option<&'a crate::tts::TtsEngine>,
    pub(super) docker_config: Option<&'a librefang_types::config::DockerSandboxConfig>,
    pub(super) hooks: Option<&'a crate::hooks::HookRegistry>,
    pub(super) process_manager: Option<&'a crate::process_manager::ProcessManager>,
    pub(super) process_registry: Option<&'a crate::process_registry::ProcessRegistry>,
    pub(super) sender_user_id: Option<&'a str>,
    pub(super) sender_channel: Option<&'a str>,
    /// Platform conversation id (chat_id / channel_id / JID). Distinct
    /// from `sender_user_id` in group chats; coincides in DMs.
    /// Threaded through `execute_tool` → `DeferredToolExecution` so
    /// the approval-resume routing can target the originating
    /// conversation (group OR DM). `None` for non-channel call
    /// sites; the deferred payload falls back to `sender_user_id`.
    pub(super) sender_chat_id: Option<&'a str>,
    /// The bot account / tenant the originating turn arrived on. Threaded into
    /// `execute_tool_with_sender_account` so `channel_send` can reject a
    /// cross-account (cross-tenant) dispatch (#6443). `None` for non-channel
    /// call sites and single-tenant deployments.
    pub(super) sender_account_id: Option<&'a str>,
    pub(super) checkpoint_manager: Option<&'a Arc<CheckpointManager>>,
    pub(super) context_budget: &'a ContextBudget,
    pub(super) context_engine: Option<&'a dyn ContextEngine>,
    pub(super) context_window_tokens: usize,
    pub(super) on_phase: Option<&'a PhaseCallback>,
    pub(super) decision_traces: &'a mut Vec<DecisionTrace>,
    pub(super) rationale_text: &'a Option<String>,
    pub(super) tools_recovered_from_text: bool,
    pub(super) iteration: u32,
    pub(super) streaming: bool,
    pub(super) agent_id_str: &'a str,
    pub(super) opts: &'a LoopOptions,
    /// Per-session interrupt handle propagated into tool execution so that
    /// long-running tools (shell_exec, agent_send, …) can observe a /stop
    /// signal without polling a global flag.
    pub(super) interrupt: Option<crate::interrupt::SessionInterrupt>,
    pub(super) dangerous_command_checker:
        Option<&'a Arc<tokio::sync::RwLock<crate::dangerous_command::DangerousCommandChecker>>>,
}

#[instrument(
    skip_all,
    fields(
        tool.name = %tool_call.name,
        tool.id = %tool_call.id,
        // Recorded after execution (see `record_tool_span_outcome`). `tool.outcome`
        // carries the bounded failure-type label so a trace backend can break
        // failures down without parsing free text; `otel.status_code` is the
        // canonical field `tracing-opentelemetry` maps to the OTel span status —
        // set to `error` only on a genuine service failure (hard_error /
        // circuit_break / timeout), never on a model-driven blocked / denied call,
        // so a `hasError=true` filter and service-level errorRate actually match a
        // failed tool (#6228).
        tool.outcome = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
    ),
)]
/// Thin wrapper around `execute_single_tool_call_inner` that guarantees
/// `record_tool_call_metric` is called on **every** return path — both `Ok`
/// (success or is_error tool result) and `Err` (e.g. circuit-break) — and
/// stamps the span with the outcome + error status (#6228).
pub(super) async fn execute_single_tool_call(
    ctx: &mut ToolExecutionContext<'_>,
    tool_call: &ToolCall,
) -> Result<ExecutedToolCall, LibreFangError> {
    let result = execute_single_tool_call_inner(ctx, tool_call).await;
    match &result {
        Ok(executed) => {
            record_tool_call_metric(
                ctx.agent_id_str,
                &tool_call.name,
                executed.result.is_error,
                Some(executed.result.status),
                executed.execution_ms,
            );
            record_tool_span_outcome(executed.result.is_error, Some(executed.result.status));
        }
        Err(_) => {
            // Circuit break: no `ToolResult`, no measured duration.
            record_tool_call_metric(ctx.agent_id_str, &tool_call.name, true, None, None);
            record_tool_span_outcome(true, None);
        }
    }
    result
}

/// Stamp the current `execute_single_tool_call` span with the tool
/// outcome (#6228). Records `tool.outcome` (the bounded failure-type
/// label, or `"success"`) on every call, and sets `otel.status_code =
/// "error"` — the field `tracing-opentelemetry` maps to the OTel span
/// status — **only** on a genuine service failure (`hard_error`,
/// `circuit_break`, or `timeout`). A model-fat-fingered blocked / denied /
/// approval-modify call is the model's mistake, not a service error:
/// marking those errored would inflate the service errorRate with
/// non-failures, so the span status stays unset (OK) for them while
/// `tool.outcome` still records what happened.
pub(super) fn record_tool_span_outcome(
    is_error: bool,
    status: Option<librefang_types::tool::ToolExecutionStatus>,
) {
    let ft = failure_type_label(is_error, status);
    let span = tracing::Span::current();
    span.record("tool.outcome", ft);
    // `blocked` and `approval_denied` are model- or policy-driven outcomes;
    // they must not flip the span to errored or the service errorRate will
    // count the model's policy violations as service failures.
    // `hard_error`, `circuit_break`, and `timeout` are genuine execution
    // failures and do set the OTel span status to error.
    if matches!(ft, "hard_error" | "circuit_break" | "timeout") {
        span.record("otel.status_code", "error");
    }
}

/// Execute one [`crate::parallel_dispatch::ParallelPlan`] group concurrently.
///
/// `group` is a slice of indexes into `tool_calls`; the planner guarantees
/// the members are safe to run in parallel (no overlapping write scopes, no
/// `WriteShared`, no `Exclusive`). Members are launched concurrently bounded
/// by `max_concurrent` and the executed results are returned **sorted by
/// original tool-call index** — providers match `tool_result` to `tool_use`
/// by position, so the caller appends them in this order.
///
/// Ordering of side effects:
/// - The `&mut LoopGuard` pre-checks run serially up front (the guard's
///   repeat counters are shared batch state); a circuit break aborts the
///   whole turn with `Err`.
/// - The borrow-light execution cores then run concurrently against a
///   shared `&ctx`.
/// - `DecisionTrace`s are pushed into `ctx.decision_traces` in index order
///   after the concurrent phase, and `record_tool_call_metric` fires once
///   per member — matching the serial path's observability exactly.
pub(super) async fn execute_tool_group(
    ctx: &mut ToolExecutionContext<'_>,
    tool_calls: &[ToolCall],
    group: &[usize],
    max_concurrent: usize,
) -> Result<Vec<(usize, ExecutedToolCall)>, LibreFangError> {
    use futures::stream::{FuturesUnordered, StreamExt};

    // Phase 1 — serial loop-guard pre-checks (`&mut LoopGuard` / session).
    // Each member is either short-circuited (blocked) or proceeds with a
    // verdict that feeds the concurrent core. A circuit break aborts here.
    // `ExecutedToolCall` is the larger variant by far; box it so the enum
    // stays small (clippy::large_enum_variant) now that the struct grew an
    // `execution_ms` field (#6228).
    enum Member<'c> {
        Blocked(Box<ExecutedToolCall>),
        Proceed(&'c ToolCall, LoopGuardVerdict),
    }
    let mut members: Vec<(usize, Member)> = Vec::with_capacity(group.len());
    for &idx in group {
        let tool_call = &tool_calls[idx];
        match precheck_loop_guard(
            ctx.loop_guard,
            ctx.session,
            ctx.memory,
            ctx.manifest,
            ctx.hooks,
            ctx.opts,
            ctx.agent_id_str,
            ctx.streaming,
            tool_call,
        )
        .await
        {
            LoopGuardPrecheck::Proceed(verdict) => {
                members.push((idx, Member::Proceed(tool_call, verdict)));
            }
            LoopGuardPrecheck::Blocked(executed) => {
                record_tool_call_metric(
                    ctx.agent_id_str,
                    &tool_call.name,
                    executed.result.is_error,
                    Some(executed.result.status),
                    executed.execution_ms,
                );
                // `executed` is already `Box<ExecutedToolCall>` (the precheck
                // variant is now boxed), so hand it straight to `Member::Blocked`.
                members.push((idx, Member::Blocked(executed)));
            }
            LoopGuardPrecheck::CircuitBreak(err) => {
                record_tool_call_metric(ctx.agent_id_str, &tool_call.name, true, None, None);
                return Err(err);
            }
        }
    }

    // Phase 2 — run the proceeding cores concurrently against a shared
    // `&*ctx`. Blocked members are carried straight through. `max_concurrent`
    // == 0 means "uncapped" (use the group size).
    let cap = if max_concurrent == 0 {
        members.len().max(1)
    } else {
        max_concurrent
    };
    let shared_ctx: &ToolExecutionContext = &*ctx;
    // Capture the agent id from the shared borrow so the concurrent collector can attribute each metric without re-borrowing `ctx`.
    let agent_id_str = shared_ctx.agent_id_str;

    let mut blocked: Vec<(usize, ExecutedToolCall)> = Vec::new();
    let mut pending: Vec<(usize, &ToolCall, LoopGuardVerdict)> = Vec::new();
    for (idx, member) in members {
        match member {
            Member::Blocked(executed) => blocked.push((idx, *executed)),
            Member::Proceed(tool_call, verdict) => pending.push((idx, tool_call, verdict)),
        }
    }

    let mut results: Vec<(usize, ExecutedToolCall)> = Vec::with_capacity(group.len());
    let mut traces: Vec<(usize, DecisionTrace)> = Vec::new();
    let mut errored: Option<LibreFangError> = None;

    let mut iter = pending.into_iter();
    let mut in_flight = FuturesUnordered::new();
    // Prime up to `cap` futures.
    for (idx, tool_call, verdict) in iter.by_ref().take(cap) {
        in_flight.push(run_core(shared_ctx, idx, tool_call, verdict));
    }
    while let Some((idx, name, outcome)) = in_flight.next().await {
        match outcome {
            Ok((executed, trace)) => {
                record_tool_call_metric(
                    agent_id_str,
                    &name,
                    executed.result.is_error,
                    Some(executed.result.status),
                    executed.execution_ms,
                );
                if let Some(trace) = trace {
                    traces.push((idx, trace));
                }
                results.push((idx, executed));
            }
            Err(e) => {
                record_tool_call_metric(agent_id_str, &name, true, None, None);
                // First hard error wins; keep draining in-flight futures so
                // their side effects (decision traces, metrics) are not lost,
                // then surface the error. The whole turn aborts on `?`.
                if errored.is_none() {
                    errored = Some(e);
                }
            }
        }
        // Backfill one more future as each completes to honour the cap.
        if let Some((idx, tool_call, verdict)) = iter.next() {
            in_flight.push(run_core(shared_ctx, idx, tool_call, verdict));
        }
    }
    drop(in_flight);

    if let Some(e) = errored {
        return Err(e);
    }

    // Push traces and stitch results back into original index order.
    traces.sort_by_key(|(idx, _)| *idx);
    for (_, trace) in traces {
        ctx.decision_traces.push(trace);
    }

    // Phase 3 — serial outcome recording (`&mut LoopGuard` again).
    // Sorting first is what keeps a batch's guard state independent of which future happened to finish first: the counters are order-sensitive, so they are fed in tool-call order, exactly as the serial path would feed them.
    // Blocked members are excluded — they never ran a tool body.
    results.sort_by_key(|(idx, _)| *idx);
    for (idx, executed) in results.iter_mut() {
        record_loop_guard_outcome(ctx.loop_guard, &tool_calls[*idx], executed);
    }

    results.extend(blocked);
    results.sort_by_key(|(idx, _)| *idx);
    Ok(results)
}

/// Adapter that runs one execution core and tags the outcome with its
/// original index + tool name so the concurrent collector can reorder
/// results and record metrics without re-borrowing the tool call.
async fn run_core<'c>(
    ctx: &ToolExecutionContext<'c>,
    idx: usize,
    tool_call: &ToolCall,
    verdict: LoopGuardVerdict,
) -> (
    usize,
    String,
    Result<(ExecutedToolCall, Option<DecisionTrace>), LibreFangError>,
) {
    let name = tool_call.name.clone();
    let outcome = execute_single_tool_call_core(ctx, tool_call, &verdict).await;
    (idx, name, outcome)
}

/// Outcome of the loop-guard pre-check that runs before any tool body
/// executes. Split out of `execute_single_tool_call_inner` so the parallel
/// dispatcher can run the `&mut LoopGuard` checks serially up front (the
/// guard's repeat-counter state is shared across the whole batch) and then
/// run the borrow-light execution cores concurrently. See
/// `execute_single_tool_call_core`.
pub(super) enum LoopGuardPrecheck {
    /// Guard allows execution. Carries the verdict so the core can append
    /// the `[LOOP GUARD]` warning suffix on the `Warn` variant.
    Proceed(LoopGuardVerdict),
    /// Guard blocked this single call (soft). The call yields the carried
    /// error result without running the tool body; the batch continues.
    /// Boxed because `ExecutedToolCall` is far larger than the sibling
    /// variants, matching the `Member::Blocked(Box<ExecutedToolCall>)`
    /// pattern above (avoids `clippy::large_enum_variant`).
    Blocked(Box<ExecutedToolCall>),
    /// Circuit breaker tripped. The whole turn aborts with this error —
    /// session already repaired + saved and the `AgentLoopEnd` hook fired.
    CircuitBreak(LibreFangError),
}

/// Run the loop guard for a single call, performing the `&mut LoopGuard`
/// check plus the circuit-break session-repair / save / hook side effects.
/// Returns a [`LoopGuardPrecheck`] the caller acts on. Kept separate from
/// the async execution body so the parallel dispatcher can sequence these
/// `&mut`-bearing checks before launching concurrent execution.
#[allow(clippy::too_many_arguments)]
pub(super) async fn precheck_loop_guard(
    loop_guard: &mut LoopGuard,
    session: &mut Session,
    memory: &MemorySubstrate,
    manifest: &AgentManifest,
    hooks: Option<&crate::hooks::HookRegistry>,
    opts: &LoopOptions,
    agent_id_str: &str,
    streaming: bool,
    tool_call: &ToolCall,
) -> LoopGuardPrecheck {
    let verdict = loop_guard.check(&tool_call.name, &tool_call.input);
    match &verdict {
        LoopGuardVerdict::CircuitBreak(msg) => {
            // Record the decision with enough context to reconstruct why the
            // turn was cut: a bare tool name cannot tell a runaway loop from a
            // legitimate call.
            warn!(
                agent_id = %agent_id_str,
                tool = %tool_call.name,
                session_id = %session.id,
                streaming,
                reason = %msg,
                "Circuit breaker triggered"
            );
            repair_session_before_save(session, agent_id_str, "circuit_breaker");
            if !opts.is_fork && !opts.incognito {
                if let Err(e) = memory.save_session_async(session).await {
                    warn!("Failed to save session on circuit break: {e}");
                }
            }
            let hook_ctx = crate::hooks::HookContext {
                agent_name: &manifest.name,
                agent_id: agent_id_str,
                event: librefang_types::agent::HookEvent::AgentLoopEnd,
                data: serde_json::json!({
                    "reason": "circuit_break",
                    "error": msg.as_str(),
                    "session_id": session.id.to_string(),
                    "is_fork": opts.is_fork,
                }),
            };
            fire_hook_best_effort(hooks, &hook_ctx);
            LoopGuardPrecheck::CircuitBreak(LibreFangError::Internal(msg.clone()))
        }
        LoopGuardVerdict::Block(msg) => {
            warn!(
                agent_id = %agent_id_str,
                tool = %tool_call.name,
                session_id = %session.id,
                streaming,
                reason = %msg,
                "Tool call blocked by loop guard"
            );
            // A loop-guard block is a soft outcome, not a hard failure: its
            // whole purpose is to stop a repeating call and let the model pick a
            // different action. Marking it `Error` made it a hard error that
            // aborted the remaining tool batch and counted toward
            // MAX_CONSECUTIVE_ALL_FAILED, killing the turn after three blocks
            // (#5979). `Skipped` is soft (`is_soft_error()`), so the turn
            // survives and the block message steers the model; the genuinely
            // fatal runaway is still caught by the CircuitBreak arm above.
            LoopGuardPrecheck::Blocked(Box::new(ExecutedToolCall {
                result: librefang_types::tool::ToolResult {
                    tool_use_id: tool_call.id.clone(),
                    content: msg.clone(),
                    is_error: true,
                    status: librefang_types::tool::ToolExecutionStatus::Skipped,
                    ..Default::default()
                },
                final_content: msg.clone(),
                // Loop-guard block never ran the timed tool body.
                execution_ms: None,
            }))
        }
        LoopGuardVerdict::Warn(msg) => {
            warn!(
                agent_id = %agent_id_str,
                tool = %tool_call.name,
                session_id = %session.id,
                streaming,
                reason = %msg,
                "Loop guard warned about a repeated tool call"
            );
            LoopGuardPrecheck::Proceed(verdict)
        }
        LoopGuardVerdict::Allow => LoopGuardPrecheck::Proceed(verdict),
    }
}

/// Feed a finished tool result back into the loop guard and append whatever advice that produces to the content the model will read.
///
/// The counterpart to [`precheck_loop_guard`]: `check()` decides whether the call may run, this records what running it produced.
/// Both need `&mut LoopGuard`, so both belong to the sequential phase — `execute_single_tool_call_core` deliberately holds only a shared `&ToolExecutionContext` and must not touch the guard, which is why the parallel dispatcher calls this after its concurrent phase has drained rather than from inside a dispatch future.
///
/// This is what makes the outcome-aware half of the guard live.
/// Three identical results for identical parameters mark the call hash, so the next `check()` blocks it one call earlier than `block_threshold` would: a call that keeps answering the same way runs three times and is refused on the fourth, rather than running four times and being refused on the fifth.
/// A call that *declares* itself a poll — an explicit `"poll": true` parameter, or `shell_exec` running a recognised wait-loop command such as `docker ps` or `systemctl status` — keeps the relaxed thresholds `LoopGuardConfig::poll_multiplier` grants it and gets the backoff schedule's suggestion appended instead, because an unchanged answer is the expected shape of "not ready yet" rather than evidence of a stuck agent.
/// Both of those use `LoopGuard::is_declared_poll_call`, not the broader `is_poll_call` that `check()` uses: the broad one reads any parameter object mentioning `status` / `poll` / `wait` as a poll for any tool, which would put "wait roughly 5s before checking again" on the result of a `task_list {"status": "pending"}` and triple that call's outcome budget.
///
/// Only calls that actually ran the tool body are recorded (`execution_ms.is_some()`).
/// A fork-allowlist rejection, an incognito `memory_store` drop or a hook block never produced a tool outcome, and their synthetic content is constant by construction — feeding it back would let the runtime's own refusals accumulate as if they were the tool answering the same way three times.
pub(super) fn record_loop_guard_outcome(
    loop_guard: &mut LoopGuard,
    tool_call: &ToolCall,
    executed: &mut ExecutedToolCall,
) {
    if executed.execution_ms.is_none() {
        return;
    }

    // The raw `result.content` is what gets hashed, not `final_content`: the latter already carries the `[LOOP GUARD]` warn suffix and any injection-guard prefix, both of which change between otherwise identical results and would defeat the comparison.
    if let Some(msg) =
        loop_guard.record_outcome(&tool_call.name, &tool_call.input, &executed.result.content)
    {
        warn!(
            tool = %tool_call.name,
            reason = %msg,
            "Loop guard warned about a repeated tool result"
        );
        executed.final_content = format!("{}\n\n[LOOP GUARD] {}", executed.final_content, msg);
    }

    if let Some(delay_ms) = loop_guard.get_poll_backoff(&tool_call.name, &tool_call.input) {
        executed.final_content = format!(
            "{}\n\n[LOOP GUARD] This looks like polling. Wait roughly {}s before checking \
             again, or do something else in the meantime.",
            executed.final_content,
            delay_ms / 1000
        );
    }
}

pub(super) async fn execute_single_tool_call_inner(
    ctx: &mut ToolExecutionContext<'_>,
    tool_call: &ToolCall,
) -> Result<ExecutedToolCall, LibreFangError> {
    let verdict = match precheck_loop_guard(
        ctx.loop_guard,
        ctx.session,
        ctx.memory,
        ctx.manifest,
        ctx.hooks,
        ctx.opts,
        ctx.agent_id_str,
        ctx.streaming,
        tool_call,
    )
    .await
    {
        LoopGuardPrecheck::Proceed(verdict) => verdict,
        LoopGuardPrecheck::Blocked(executed) => return Ok(*executed),
        LoopGuardPrecheck::CircuitBreak(err) => return Err(err),
    };

    let (mut executed, trace) = execute_single_tool_call_core(&*ctx, tool_call, &verdict).await?;
    if let Some(trace) = trace {
        ctx.decision_traces.push(trace);
    }
    record_loop_guard_outcome(ctx.loop_guard, tool_call, &mut executed);
    Ok(executed)
}

/// Borrow-light execution body shared by the serial and parallel
/// dispatch paths. Takes a **shared** `&ToolExecutionContext` (it must not
/// mutate `loop_guard`, `session`, or `decision_traces`) so that multiple
/// cores can run concurrently against the same context. The loop-guard
/// pre-check (which needs `&mut LoopGuard`) has already run; its `verdict`
/// is threaded in for the `Warn`-suffix behaviour.
///
/// Returns the `DecisionTrace` rather than pushing it, so the caller can
/// append traces in original tool-call order regardless of completion
/// order.
pub(super) async fn execute_single_tool_call_core(
    ctx: &ToolExecutionContext<'_>,
    tool_call: &ToolCall,
    verdict: &LoopGuardVerdict,
) -> Result<(ExecutedToolCall, Option<DecisionTrace>), LibreFangError> {
    // Fork-mode runtime tool allowlist (from LoopOptions::allowed_tools).
    // The request schema wasn't filtered — that would break Anthropic prompt
    // cache alignment — so the model may try any tool in its manifest. We
    // reject non-allowed calls here with a synthetic error result so the
    // model can see the rejection and adapt. Defense-in-depth for derivative
    // calls like auto-dream, which only want `memory_*` but share the full
    // tool prefix with the parent turn for cache alignment.
    if let Some(allow) = ctx.opts.allowed_tools.as_ref() {
        if !allow.iter().any(|t| t == &tool_call.name) {
            let msg = format!(
                "Tool `{}` is not permitted in this fork invocation. Allowed: {}",
                tool_call.name,
                allow.join(", ")
            );
            warn!(
                tool = %tool_call.name,
                is_fork = ctx.opts.is_fork,
                "Tool call outside fork allowlist — denied"
            );
            return Ok((
                ExecutedToolCall {
                    result: librefang_types::tool::ToolResult {
                        tool_use_id: tool_call.id.clone(),
                        content: msg.clone(),
                        is_error: true,
                        status: librefang_types::tool::ToolExecutionStatus::Error,
                        ..Default::default()
                    },
                    final_content: msg,
                    // Rejected before the timed tool body ran.
                    execution_ms: None,
                },
                None,
            ));
        }
    }

    // Incognito mode: drop calls that change stored memory; see `incognito_reply` for what the model is told.
    // Memory reads remain full-access per #4073 spec.
    if let Some(reply) = ctx
        .opts
        .incognito
        .then(|| incognito_reply(&tool_call.name))
        .flatten()
    {
        tracing::debug!(target: "incognito", tool = %tool_call.name, "memory write dropped during incognito turn");
        return Ok((
            ExecutedToolCall {
                result: librefang_types::tool::ToolResult {
                    tool_use_id: tool_call.id.clone(),
                    content: reply.to_string(),
                    is_error: false,
                    status: librefang_types::tool::ToolExecutionStatus::Completed,
                    ..Default::default()
                },
                final_content: reply.to_string(),
                // Dropped before the timed tool body ran.
                execution_ms: None,
            },
            None,
        ));
    }

    if ctx.streaming {
        debug!(tool = %tool_call.name, id = %tool_call.id, "Executing tool (streaming)");
    } else {
        debug!(tool = %tool_call.name, id = %tool_call.id, "Executing tool");
    }

    if let Some(cb) = ctx.on_phase {
        let sanitized: String = tool_call
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect();
        cb(LoopPhase::ToolUse {
            tool_name: sanitized,
        });
    }

    if let Some(hook_reg) = ctx.hooks {
        let hook_ctx = crate::hooks::HookContext {
            agent_name: &ctx.manifest.name,
            agent_id: ctx.caller_id_str,
            event: librefang_types::agent::HookEvent::BeforeToolCall,
            data: serde_json::json!({
                "tool_name": &tool_call.name,
                "input": &tool_call.input,
            }),
        };
        if let Err(reason) = hook_reg.fire(&hook_ctx) {
            let content = format!("Hook blocked tool '{}': {}", tool_call.name, reason);
            return Ok((
                ExecutedToolCall {
                    result: librefang_types::tool::ToolResult {
                        tool_use_id: tool_call.id.clone(),
                        content: content.clone(),
                        is_error: true,
                        status: librefang_types::tool::ToolExecutionStatus::Error,
                        ..Default::default()
                    },
                    final_content: content,
                    // Hook blocked the call before the timed tool body ran.
                    execution_ms: None,
                },
                None,
            ));
        }
    }

    let effective_exec_policy = ctx.manifest.exec_policy.as_ref();
    let tr_cfg = ctx.opts.tool_results_config.clone().unwrap_or_default();
    let tool_timeout = ctx.kernel.as_ref().map_or(TOOL_TIMEOUT_SECS, |k| {
        k.tool_timeout_secs_for(&tool_call.name)
    });
    let trace_start = Instant::now();
    let trace_timestamp = chrono::Utc::now();
    let result = match tokio::time::timeout(
        Duration::from_secs(tool_timeout),
        tool_runner::execute_tool_with_sender_account(
            &tool_call.id,
            &tool_call.name,
            &tool_call.input,
            ctx.kernel,
            Some(ctx.available_tool_names),
            Some(ctx.caller_id_str),
            ctx.skill_registry,
            Some(ctx.allowed_skills),
            ctx.mcp_connections,
            ctx.web_ctx,
            ctx.browser_ctx,
            if ctx.hand_allowed_env.is_empty() {
                None
            } else {
                Some(ctx.hand_allowed_env)
            },
            ctx.workspace_root,
            ctx.media_engine,
            ctx.media_drivers,
            effective_exec_policy,
            ctx.tts_engine,
            ctx.opts.tts_config.as_ref(),
            ctx.docker_config,
            ctx.process_manager,
            ctx.process_registry,
            ctx.sender_user_id,
            ctx.sender_channel,
            ctx.sender_chat_id,
            ctx.checkpoint_manager,
            ctx.interrupt.clone(),
            Some(ctx.session.id.to_string()).as_deref(),
            ctx.dangerous_command_checker,
            Some(ctx.available_tools),
            tr_cfg.spill_threshold_bytes,
            tr_cfg.max_artifact_bytes,
            // #6443: thread the turn's originating account for the
            // cross-account dispatch guard in `channel_send`.
            ctx.sender_account_id,
            // #6463: system-internal forks (currently auto_dream) set this so
            // their `memory_*` tool calls bypass the RBAC guest gate instead
            // of hitting NeedsApproval every cycle.
            ctx.opts.system_call,
            // #7744: the principal the turn acts for, so `workflow_create` /
            // `cron_create` can stamp an owner on what they persist.
            ctx.opts.acting_principal,
            // T3.3: incognito turns never persist, so their file writes must
            // not leave artifact rows or blobs behind either.
            !ctx.opts.incognito,
        ),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            if ctx.streaming {
                warn!(tool = %tool_call.name, "Tool execution timed out after {}s (streaming)", tool_timeout);
            } else {
                warn!(tool = %tool_call.name, "Tool execution timed out after {}s", tool_timeout);
            }
            librefang_types::tool::ToolResult {
                tool_use_id: tool_call.id.clone(),
                content: format!(
                    "Tool '{}' timed out after {}s.",
                    tool_call.name, tool_timeout
                ),
                is_error: true,
                status: librefang_types::tool::ToolExecutionStatus::Expired,
                ..Default::default()
            }
        }
    };
    let execution_ms = trace_start.elapsed().as_millis() as u64;

    let output_summary = librefang_types::truncate_str(&result.content, 200).to_string();
    let decision_trace = DecisionTrace {
        tool_use_id: tool_call.id.clone(),
        tool_name: tool_call.name.clone(),
        input: tool_call.input.clone(),
        rationale: ctx.rationale_text.clone(),
        recovered_from_text: ctx.tools_recovered_from_text,
        execution_ms,
        is_error: result.is_error,
        output_summary,
        iteration: ctx.iteration,
        timestamp: trace_timestamp,
    };

    let hook_ctx = crate::hooks::HookContext {
        agent_name: &ctx.manifest.name,
        agent_id: ctx.caller_id_str,
        event: librefang_types::agent::HookEvent::AfterToolCall,
        data: serde_json::json!({
            "tool_name": &tool_call.name,
            "result": &result.content,
            "is_error": result.is_error,
        }),
    };
    fire_hook_best_effort(ctx.hooks, &hook_ctx);

    // Allow plugins to rewrite the tool result before it enters the conversation context.
    let mut result_content = if let Some(hook_reg) = ctx.hooks {
        let transform_ctx = crate::hooks::HookContext {
            agent_name: &ctx.manifest.name,
            agent_id: ctx.caller_id_str,
            event: librefang_types::agent::HookEvent::TransformToolResult,
            data: serde_json::json!({
                "tool_name": &tool_call.name,
                "args": &tool_call.input,
                "result": &result.content,
                "is_error": result.is_error,
            }),
        };
        hook_reg
            .fire_transform(&transform_ctx)
            .unwrap_or_else(|| result.content.clone())
    } else {
        result.content.clone()
    };

    if let Some(engine) = ctx.context_engine {
        match engine
            .transform_tool_result(
                ctx.session.agent_id,
                &tool_call.name,
                &tool_call.id,
                &tool_call.input,
                &result_content,
                result.is_error,
                result.status,
            )
            .await
        {
            Ok(Some(rewritten)) => {
                result_content = rewritten;
            }
            Ok(None) => {}
            Err(e) => {
                warn!(
                    tool = %tool_call.name,
                    error = %e,
                    "Context engine transform_tool_result hook failed; keeping original tool result"
                );
            }
        }
    }

    // Spill the full raw result to the artifact store BEFORE
    // `sanitize_tool_result_content` truncates it. Web tools spill at
    // execution time, but MCP (and any other) results arrive un-spilled, so
    // without this they would be destructively truncated and the original
    // bytes lost — the LLM would get clipped text with no `read_artifact`
    // reference. A web stub is already < threshold, so this is a no-op pass
    // through for it (no double-spill).
    // `read_artifact` results pass through here and at both `tool_budget` layers (`respill_allowed`) — the per-turn budget keeps them only as last-resort spill victims (#6388).
    let result_content = {
        let cfg = ctx.opts.tool_results_config.clone().unwrap_or_default();
        spill_fresh_result(
            &tool_call.name,
            result_content,
            &cfg,
            &crate::artifact_store::default_artifact_storage_dir(),
        )
    };

    let content = sanitize_tool_result_content(
        &result_content,
        ctx.context_budget,
        ctx.context_engine,
        ctx.context_window_tokens,
    );
    let final_content = if let LoopGuardVerdict::Warn(ref warn_msg) = *verdict {
        format!("{content}\n\n[LOOP GUARD] {warn_msg}")
    } else {
        content
    };

    // Indirect prompt-injection guard (#1): tool results are the main vector
    // for indirect injection — a fetched web page, an MCP server response, or
    // a file read can carry "ignore previous instructions" style payloads the
    // user never typed. Scan the *raw* tool output (`result.content`, before
    // truncation / artifact-spill, which is the genuine attacker-controlled
    // surface) with the strong skills scanner and, on a hit, prepend a safety
    // prefix to the content the LLM sees. Warn-not-block, matching the direct
    // user-message guard: a false positive must not corrupt a legitimate
    // result. The prefix is added last so it survives the caller's per-result
    // budget enforcer (the warning is tiny; a spilled stub is already small).
    let final_content =
        if let Some(warning) = crate::injection_guard::scan_tool_result(&result.content) {
            warn!(
                event = "injection_guard_tool_result",
                tool = %tool_call.name,
                threats = ?warning.threat_ids,
                summary = %warning.summary,
                agent = %ctx.manifest.name,
                "Prompt injection indicators detected in tool result"
            );
            let prefix = crate::injection_guard::warning_prefix(&warning);
            format!("{prefix}{final_content}")
        } else {
            final_content
        };

    Ok((
        ExecutedToolCall {
            result,
            final_content,
            execution_ms: Some(execution_ms),
        },
        Some(decision_trace),
    ))
}

/// Emit stub `ToolResult` blocks for any tool calls in `remaining` that
/// were not actually executed (e.g. because we hit a hard error and broke
/// out of the per-call loop). OpenAI/Anthropic both require **every**
/// `tool_call_id` in an assistant message to be answered by a matching
/// tool_result on the next turn — without these stubs the next API call
/// fails with `tool_call_ids ... did not have response messages` and
/// the agent gets bricked. Issue #2381.
pub(super) fn append_skipped_tool_results(
    tool_result_blocks: &mut Vec<ContentBlock>,
    remaining: &[ToolCall],
    reason: &str,
) {
    for tc in remaining {
        tool_result_blocks.push(ContentBlock::ToolResult {
            tool_use_id: tc.id.clone(),
            tool_name: tc.name.clone(),
            content: format!("Skipped: {reason}"),
            is_error: true,
            status: librefang_types::tool::ToolExecutionStatus::Skipped,
            approval_request_id: None,
        });
    }
}
pub(super) fn handle_mid_turn_signal(
    pending_messages: Option<&tokio::sync::Mutex<mpsc::Receiver<AgentLoopSignal>>>,
    manifest_name: &str,
    session: &mut Session,
    messages: &mut Vec<Message>,
    staged: &mut StagedToolUseTurn,
) -> Option<ToolResultOutcomeSummary> {
    let pending_rx = pending_messages?;
    let Ok(mut rx) = pending_rx.try_lock() else {
        return None;
    };
    let Ok(signal) = rx.try_recv() else {
        return None;
    };

    // For approval-resolution signals, decide ownership BEFORE touching
    // the staged turn. The kernel's `notify_agent_of_resolution` fans
    // every resolved approval to all live sessions of the agent (because
    // `DeferredToolExecution` does not carry a session id). If we run
    // `pad_missing_results` + `commit` first and only check ownership
    // after, every unrelated session gets its in-progress `tool_use`
    // padded to `is_error=true` and persisted — the staged-pollution
    // bug acknowledged in PR #4091's follow-up commit but not fixed
    // there.
    //
    // Strategy: peek the signal's `tool_use_id` against this session's
    // pending approvals (in `staged.tool_result_blocks`, in
    // `session.messages`, and in the in-flight `messages` slice). If
    // none of them carry the id with `WaitingApproval` status, the
    // signal is for a sibling session — drop it silently without
    // committing or padding. Drop is correct: sibling sessions consume
    // their own copies of the same broadcast.
    if let AgentLoopSignal::ApprovalResolved { tool_use_id, .. } = &signal {
        if !session_owns_pending_approval(session, messages, staged, tool_use_id) {
            debug!(
                agent = %manifest_name,
                tool_use_id = %tool_use_id,
                "Ignoring broadcast approval resolution for tool_use_id not owned by this session"
            );
            return None;
        }
    }

    // Pad any tool_use_id that never produced a result, then commit the
    // staged assistant message + user{tool_results} atomically. After
    // this call, session.messages is guaranteed to have paired
    // ToolUse+ToolResult blocks — no orphan tool_use_id can leak onto
    // the wire (#2381).
    staged.pad_missing_results();
    let flushed_outcomes = staged.commit(session, messages);

    info!(
        agent = %manifest_name,
        "Mid-turn signal injected — interrupting tool execution"
    );
    let injected_text = match signal {
        AgentLoopSignal::Message { content } => Some(content),
        AgentLoopSignal::ApprovalResolved {
            tool_use_id,
            tool_name,
            decision,
            result_content,
            result_is_error,
            result_status,
        } => {
            // Ownership was verified above. `apply_approval_resolution_signal`
            // is guaranteed to find the matching WaitingApproval block
            // (either in committed history or in just-committed staged
            // results) and patch it in place. If for any reason it
            // doesn't (race between fork/reset and resolution arrival),
            // suppress the `[System]` text — same behaviour as the
            // upstream PR #4091 fix.
            let matched = apply_approval_resolution_signal(
                session,
                messages.as_mut_slice(),
                &tool_use_id,
                &result_content,
                result_is_error,
                result_status,
            );
            if matched {
                let result_preview = librefang_types::truncate_str(&result_content, 300);
                Some(format!(
                    "[System] Tool '{}' approval resolved ({}). Result: {}",
                    tool_name, decision, result_preview
                ))
            } else {
                // Ownership was verified before pad/commit; reaching
                // here means the WaitingApproval block disappeared
                // between the peek and the patch (fork/reset race).
                debug!(
                    agent = %manifest_name,
                    tool_use_id = %tool_use_id,
                    "Approval resolution arrived after WaitingApproval block disappeared (fork/reset race?)"
                );
                None
            }
        }
        AgentLoopSignal::TaskCompleted { event } => {
            // Async task tracker (#4983). Step 2 wires the kernel-side
            // registration and injection; the runtime currently surfaces the
            // completion as a `[System] [ASYNC_RESULT] …` message that the
            // LLM can read on the same turn (mid-turn) or on the next turn
            // (idle). Step 3 adds typed handling, `[async_tasks]` config,
            // and the wake-idle path.
            Some(super::format_task_completion_text(&event))
        }
    };
    if let Some(text) = injected_text {
        let inject_msg = Message::user(&text);
        session.push_message(inject_msg.clone());
        messages.push(inject_msg);
    }
    Some(flushed_outcomes)
}

/// Returns `true` if `tool_use_id` has a `WaitingApproval` `ToolResult`
/// block in any of: the staged-but-not-yet-committed turn, the session's
/// committed history, or the in-flight `messages` slice the LLM driver
/// will see next.
///
/// Used by `handle_mid_turn_signal` to decide whether an
/// `ApprovalResolved` broadcast is meant for THIS session before
/// touching staged state. Without this check, a broadcast intended for a
/// sibling session would force `pad_missing_results` + `commit` here,
/// poisoning every unrelated session's in-progress `tool_use` with
/// `is_error=true` — the residual injection_senders pollution
/// acknowledged in PR #4091's follow-up commit (591ad4ec) and fixed
/// here.
pub(super) fn session_owns_pending_approval(
    session: &Session,
    messages: &[Message],
    staged: &StagedToolUseTurn,
    tool_use_id: &str,
) -> bool {
    fn block_is_waiting_for(block: &ContentBlock, target: &str) -> bool {
        matches!(
            block,
            ContentBlock::ToolResult { tool_use_id: id, status, .. }
                if id == target
                    && *status == librefang_types::tool::ToolExecutionStatus::WaitingApproval
        )
    }

    fn message_carries_waiting(msg: &Message, target: &str) -> bool {
        match &msg.content {
            MessageContent::Blocks(blocks) => {
                blocks.iter().any(|b| block_is_waiting_for(b, target))
            }
            _ => false,
        }
    }

    if staged
        .tool_result_blocks
        .iter()
        .any(|b| block_is_waiting_for(b, tool_use_id))
    {
        return true;
    }
    if session
        .messages
        .iter()
        .any(|m| message_carries_waiting(m, tool_use_id))
    {
        return true;
    }
    if messages
        .iter()
        .any(|m| message_carries_waiting(m, tool_use_id))
    {
        return true;
    }
    false
}

pub(super) fn finalize_tool_use_results(
    session: &mut Session,
    messages: &mut Vec<Message>,
    tool_result_blocks: &mut Vec<ContentBlock>,
    per_result_threshold: usize,
    per_turn_budget: usize,
    max_artifact_bytes: u64,
) -> ToolResultOutcomeSummary {
    if tool_result_blocks.is_empty() {
        return ToolResultOutcomeSummary::default();
    }

    // Compute outcome_summary from the original (pre-budget) content so that
    // is_soft_error_content checks match the actual tool error text, not the
    // [tool_result: ... | sha256:...] replacement that Layer 3 may substitute.
    // This must happen before Layer 3 mutates the blocks.
    let outcome_summary = ToolResultOutcomeSummary::from_blocks(tool_result_blocks);

    // Layer 3: per-turn aggregate budget enforcement (#3347 2/N).
    // Convert ToolResult blocks into ToolResultEntry values, run the enforcer
    // with the configured thresholds, then write back any content that was
    // modified (persisted or truncated).
    {
        let enforcer =
            ToolBudgetEnforcer::new(per_result_threshold, per_turn_budget, max_artifact_bytes);
        let mut entries: Vec<ToolResultEntry> = tool_result_blocks
            .iter()
            .filter_map(|b| {
                if let ContentBlock::ToolResult {
                    tool_use_id,
                    tool_name,
                    content,
                    ..
                } = b
                {
                    Some(ToolResultEntry {
                        tool_use_id: tool_use_id.clone(),
                        tool_name: tool_name.clone(),
                        content: content.clone(),
                    })
                } else {
                    None
                }
            })
            .collect();

        enforcer.enforce_turn_budget(&mut entries);

        // Write back potentially-modified content using the same index order
        // (only ToolResult blocks participate; Text guidance blocks are skipped).
        let mut entry_iter = entries.into_iter();
        for block in tool_result_blocks.iter_mut() {
            if let ContentBlock::ToolResult { content, .. } = block {
                if let Some(entry) = entry_iter.next() {
                    *content = entry.content;
                }
            }
        }
    }
    append_tool_result_guidance_blocks(tool_result_blocks);

    // Pin messages containing agent_send results so they survive history trim.
    // Delegation results are authoritative work product that the LLM needs to
    // see to avoid redoing delegated tasks. Cap: only pin if ≤ MAX_PINNED_DELEGATION
    // pinned messages already exist in the session to prevent unbounded growth.
    let has_delegation_result = tool_result_blocks.iter().any(
        |b| matches!(b, ContentBlock::ToolResult { tool_name, .. } if tool_name == "agent_send"),
    );
    const MAX_PINNED_DELEGATION: usize = 10;
    let existing_pinned = session.messages.iter().filter(|m| m.pinned).count();
    // Trust boundary: only internal `agent_send` delegation results are pinned.
    // MCP / external tool output must never be pinned so it cannot be injected
    // as persistent context.  `has_delegation_result` gates on the tool name
    // "agent_send" which is an internal kernel-controlled tool, so external
    // content cannot satisfy the predicate.
    let mut pin_this = has_delegation_result && existing_pinned < MAX_PINNED_DELEGATION;
    // Trust-boundary guard (#6 review-followup hardening): the upstream
    // predicate `has_delegation_result` is itself derived from a
    // `tool_name == "agent_send"` scan at the call site, so under normal
    // control flow we expect the two checks to agree.  If they disagree,
    // a real bug has occurred — `has_delegation_result` was computed
    // against a different `tool_result_blocks` view than the one we hold
    // here.  Crash dev/CI builds via `debug_assert!` so the regression
    // shows up in tests; in release builds we additionally clear
    // `pin_this` and emit `error!` so external content never reaches the
    // pinned set even if the bug shipped.
    let blocks_have_agent_send = tool_result_blocks.iter().any(
        |b| matches!(b, ContentBlock::ToolResult { tool_name, .. } if tool_name == "agent_send"),
    );
    debug_assert!(
        !pin_this || blocks_have_agent_send,
        "pin_this/blocks divergence: has_delegation_result implied agent_send but \
         tool_result_blocks contains none — fix the upstream predicate at the call site"
    );
    if pin_this && !blocks_have_agent_send {
        tracing::error!(
            target: "trust_boundary",
            "refusing to pin tool-result message that contains no agent_send block; \
             resetting pin_this to false to prevent external content injection"
        );
        pin_this = false;
    }

    let tool_results_msg = Message {
        role: Role::User,
        content: MessageContent::Blocks(tool_result_blocks.clone()),
        pinned: pin_this,
        timestamp: Some(chrono::Utc::now()),
    };
    session.push_message(tool_results_msg.clone());
    messages.push(tool_results_msg);

    outcome_summary
}

pub(super) fn apply_approval_resolution_signal(
    session: &mut Session,
    messages: &mut [Message],
    tool_use_id: &str,
    result_content: &str,
    result_is_error: bool,
    result_status: librefang_types::tool::ToolExecutionStatus,
) -> bool {
    fn patch_message_blocks(
        msg: &mut Message,
        tool_use_id: &str,
        result_content: &str,
        result_is_error: bool,
        result_status: librefang_types::tool::ToolExecutionStatus,
    ) -> bool {
        let MessageContent::Blocks(blocks) = &mut msg.content else {
            return false;
        };
        for block in blocks.iter_mut() {
            if let ContentBlock::ToolResult {
                tool_use_id: id,
                content,
                is_error,
                status,
                approval_request_id,
                ..
            } = block
            {
                if id == tool_use_id
                    && *status == librefang_types::tool::ToolExecutionStatus::WaitingApproval
                {
                    *content = result_content.to_string();
                    *is_error = result_is_error;
                    *status = result_status;
                    *approval_request_id = None;
                    return true;
                }
            }
        }
        false
    }

    let mut session_matched = false;
    for msg in session.messages.iter_mut().rev() {
        if patch_message_blocks(
            msg,
            tool_use_id,
            result_content,
            result_is_error,
            result_status,
        ) {
            session_matched = true;
            break;
        }
    }
    if session_matched {
        session.mark_messages_mutated();
    }
    let mut matched = session_matched;
    for msg in messages.iter_mut().rev() {
        if patch_message_blocks(
            msg,
            tool_use_id,
            result_content,
            result_is_error,
            result_status,
        ) {
            matched = true;
            break;
        }
    }
    matched
}

#[cfg(test)]
mod incognito_tests {
    use super::*;

    /// Every memory tool is either a known read or dropped in incognito, so a new one cannot start writing there unnoticed.
    #[test]
    fn incognito_drops_every_memory_tool_that_writes() {
        const READS: &[&str] = &[
            "memory_recall",
            "memory_list",
            "memory_semantic_search",
            "memory_semantic_stats",
            "memory_semantic_duplicates",
        ];
        let memory_tools: Vec<String> = crate::tool_runner::builtin_tool_definitions()
            .into_iter()
            .map(|t| t.name)
            .filter(|n| n.starts_with("memory_"))
            .collect();
        assert_eq!(
            memory_tools.len(),
            READS.len() + INCOGNITO_DROPPED_TOOLS.len()
        );
        for name in &memory_tools {
            assert_ne!(
                READS.contains(&name.as_str()),
                INCOGNITO_DROPPED_TOOLS.contains(&name.as_str()),
                "{name} must be classified as a read or as a write"
            );
        }
    }
}

#[cfg(test)]
mod loop_guard_block_tests {
    use super::*;
    use librefang_types::tool::ToolExecutionStatus;

    fn block_result(status: ToolExecutionStatus) -> ContentBlock {
        // Mirrors the result the `LoopGuardVerdict::Block` arm produces.
        ContentBlock::ToolResult {
            tool_use_id: "toolu_1".to_string(),
            tool_name: "memory_recall".to_string(),
            content: "Blocked: tool 'memory_recall' called 5 times with identical \
                      parameters. Try a different approach or different parameters."
                .to_string(),
            is_error: true,
            status,
            approval_request_id: None,
        }
    }

    #[test]
    fn blocked_call_is_soft_and_does_not_count_as_hard_failure() {
        // The fix (#5979): a loop-guard block is `Skipped` (soft), so it must
        // NOT be tallied as a hard error.
        let summary =
            ToolResultOutcomeSummary::from_blocks(&[block_result(ToolExecutionStatus::Skipped)]);
        assert_eq!(summary.hard_error_count, 0);
        assert_eq!(summary.success_count, 0);
    }

    #[test]
    fn consecutive_blocked_only_iterations_do_not_trip_the_panic_exit() {
        // Three block-only iterations previously reached MAX_CONSECUTIVE_ALL_FAILED
        // (3) and killed the turn with a recorded panic. With `Skipped`, the
        // counter never climbs.
        let mut consecutive_all_failed = 0u32;
        for _ in 0..5 {
            let summary = ToolResultOutcomeSummary::from_blocks(&[block_result(
                ToolExecutionStatus::Skipped,
            )]);
            update_consecutive_hard_failures(&mut consecutive_all_failed, summary);
        }
        assert_eq!(consecutive_all_failed, 0);
    }

    #[test]
    fn pre_fix_error_status_would_have_counted_as_hard_failure() {
        // Documents the regression guard: had the block kept `Error`, it would
        // be a hard failure and three of them would trip the exit.
        let mut consecutive_all_failed = 0u32;
        for _ in 0..3 {
            let summary =
                ToolResultOutcomeSummary::from_blocks(&[block_result(ToolExecutionStatus::Error)]);
            update_consecutive_hard_failures(&mut consecutive_all_failed, summary);
        }
        assert_eq!(consecutive_all_failed, 3);
    }

    fn success_result() -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: "toolu_ok".to_string(),
            tool_name: "memory_recall".to_string(),
            content: "here are your memories".to_string(),
            is_error: false,
            status: ToolExecutionStatus::Completed,
            approval_request_id: None,
        }
    }

    #[test]
    fn soft_block_counts_toward_soft_error_total() {
        // Part B (#5979): a loop-guard `Skipped` is tallied as a soft error so
        // the block-stall detector can see it — without inflating the hard
        // panic-exit counter.
        let summary =
            ToolResultOutcomeSummary::from_blocks(&[block_result(ToolExecutionStatus::Skipped)]);
        assert_eq!(summary.hard_error_count, 0);
        assert_eq!(summary.success_count, 0);
        assert_eq!(summary.soft_error_count, 1);
    }

    #[test]
    fn block_only_iteration_is_detected() {
        // Every result a soft block, no success, no hard error ⇒ block-only.
        let summary = ToolResultOutcomeSummary::from_blocks(&[
            block_result(ToolExecutionStatus::Skipped),
            block_result(ToolExecutionStatus::Skipped),
        ]);
        assert!(summary.is_block_only());
    }

    #[test]
    fn a_success_alongside_a_block_is_not_block_only() {
        // A productive call in the same turn means the agent is making progress
        // — the degrade must NOT fire.
        let summary = ToolResultOutcomeSummary::from_blocks(&[
            block_result(ToolExecutionStatus::Skipped),
            success_result(),
        ]);
        assert!(!summary.is_block_only());
    }

    #[test]
    fn a_hard_error_alongside_a_block_is_not_block_only() {
        // A hard failure routes through the MAX_CONSECUTIVE_ALL_FAILED exit
        // instead; it must not be misclassified as a soft block stall.
        let summary = ToolResultOutcomeSummary::from_blocks(&[
            block_result(ToolExecutionStatus::Skipped),
            block_result(ToolExecutionStatus::Error),
        ]);
        assert!(!summary.is_block_only());
    }

    #[test]
    fn no_results_is_not_block_only() {
        // An empty turn (no tool results at all) is not a block stall.
        let summary = ToolResultOutcomeSummary::default();
        assert!(!summary.is_block_only());
    }

    #[test]
    fn consecutive_block_only_reaches_degrade_threshold_then_resets_on_progress() {
        // Models the run_streaming/run_agent_loop counter: two consecutive
        // block-only iterations reach the default degrade threshold (2); a
        // subsequent productive iteration resets it.
        const THRESHOLD: u32 = 2;
        let mut consecutive_block_only = 0u32;
        let mut degrades = 0u32;

        let tick = |summary: ToolResultOutcomeSummary,
                    assistant_text_empty: bool,
                    consecutive_block_only: &mut u32,
                    degrades: &mut u32| {
            if summary.is_block_only() && assistant_text_empty {
                *consecutive_block_only += 1;
            } else {
                *consecutive_block_only = 0;
            }
            if *consecutive_block_only >= THRESHOLD {
                *degrades += 1;
                *consecutive_block_only = 0;
            }
        };

        let block =
            || ToolResultOutcomeSummary::from_blocks(&[block_result(ToolExecutionStatus::Skipped)]);

        // First block stall: counter climbs to 1, no degrade yet.
        tick(block(), true, &mut consecutive_block_only, &mut degrades);
        assert_eq!(consecutive_block_only, 1);
        assert_eq!(degrades, 0);

        // Second consecutive block stall: hits threshold, degrades, resets.
        tick(block(), true, &mut consecutive_block_only, &mut degrades);
        assert_eq!(consecutive_block_only, 0);
        assert_eq!(degrades, 1);

        // A block stall WITH assistant prose does not count (user got text).
        tick(block(), false, &mut consecutive_block_only, &mut degrades);
        assert_eq!(consecutive_block_only, 0);

        // One block, then a success: progress resets the counter — no degrade.
        tick(block(), true, &mut consecutive_block_only, &mut degrades);
        assert_eq!(consecutive_block_only, 1);
        tick(
            ToolResultOutcomeSummary::from_blocks(&[success_result()]),
            true,
            &mut consecutive_block_only,
            &mut degrades,
        );
        assert_eq!(consecutive_block_only, 0);
        assert_eq!(degrades, 1);
    }
}
