//! End-of-turn finalization: serialize the new history slice for memory
//! persistence, classify "should we retry this turn?" against the retry
//! triggers, route the success path through proactive-memory writes, and
//! periodically fold stale tool results to keep the context window viable.

use super::message::{budget_interaction_halves, sanitize_for_memory};
use super::prompt::{remember_interaction_best_effort, reply_directives_from_parsed};
use super::text_recovery::{looks_like_hallucinated_action, user_message_has_action_intent};
use super::*;

pub(super) struct FinalizeEndTurnContext<'a> {
    pub(super) manifest: &'a AgentManifest,
    pub(super) session: &'a mut Session,
    pub(super) memory: &'a MemorySubstrate,
    pub(super) embedding_driver: Option<&'a (dyn EmbeddingDriver + Send + Sync)>,
    pub(super) context_engine: Option<&'a dyn ContextEngine>,
    pub(super) on_phase: Option<&'a PhaseCallback>,
    pub(super) proactive_memory: Option<&'a Arc<librefang_memory::ProactiveMemoryStore>>,
    pub(super) hooks: Option<&'a crate::hooks::HookRegistry>,
    pub(super) agent_id_str: &'a str,
    pub(super) user_message: &'a str,
    pub(super) messages: &'a [Message],
    pub(super) sender_user_id: Option<&'a str>,
    /// Chat-qualified `(channel, chat)` scope of the inbound that
    /// triggered this turn (e.g. `"telegram:<chatId>"`,
    /// `"whatsapp:<jid>"`). Threaded down so `auto_memorize` can stamp
    /// extracted memories with their originating chat — preventing them
    /// from being recalled into a DIFFERENT chat with the same
    /// (agent, peer) on a later turn (#5227). `None` when the turn was
    /// kicked off without channel context (direct API, dashboard); in
    /// that case memories remain chat-agnostic, matching legacy
    /// behaviour. Composed at the kernel inject site via
    /// `librefang_types::agent::compose_sender_scope` so the formula
    /// matches `SessionId::for_sender_scope`'s scope-string composition.
    pub(super) sender_chat_scope: Option<&'a str>,
    /// Identity of the session this turn belongs to, when session-scoped recall is in effect for the agent (#7605).
    /// Stamped onto every memory `auto_memorize` extracts, so a later turn in a different session will not recall it.
    /// `None` stores session-agnostic memories, which is the pre-#7605 behaviour and what an operator gets back by setting `session_scoped_recall = false`.
    /// Produced by [`session_recall_scope`].
    pub(super) session_scope: Option<&'a str>,
    pub(super) streaming: bool,
    pub(super) opts: &'a LoopOptions,
}

pub(super) struct FinalizeEndTurnResultData {
    pub(super) final_response: String,
    pub(super) iteration: u32,
    pub(super) total_usage: TokenUsage,
    pub(super) decision_traces: Vec<DecisionTrace>,
    pub(super) memories_saved: Vec<String>,
    pub(super) memories_used: Vec<String>,
    pub(super) memory_conflicts: Vec<librefang_types::memory::MemoryConflict>,
    pub(super) experiment_context: Option<ExperimentContext>,
    pub(super) directives: librefang_types::message::ReplyDirectives,
    pub(super) new_messages_start: usize,
    /// Accumulated owner notices captured during this turn via the
    /// `notify_owner` tool. Multiple invocations join with "\n\n".
    pub(super) owner_notice: Option<String>,
    /// Provider slot that actually served the LLM request (#4807 nit
    /// 10). Carried through to [`AgentLoopResult::actual_provider`].
    pub(super) actual_provider: Option<String>,
    /// Model the last LLM call actually ran (#6134). Carried through to
    /// [`AgentLoopResult::actual_model`].
    pub(super) actual_model: Option<String>,
}

pub(super) struct EndTurnRetryContext<'a> {
    pub(super) text: &'a str,
    pub(super) response: &'a crate::llm_driver::CompletionResponse,
    pub(super) iteration: u32,
    pub(super) available_tools: &'a [ToolDefinition],
    pub(super) any_tools_executed: bool,
    pub(super) hallucination_retried: bool,
    pub(super) action_nudge_retried: bool,
    pub(super) user_message: &'a str,
}

/// Serialize session messages into a JSON array for auto_memorize.
fn serialize_session_messages(
    messages: &[librefang_types::message::Message],
) -> Vec<serde_json::Value> {
    messages
        .iter()
        .map(|m| {
            let content_str = m.content.text_content();
            let role = match m.role {
                librefang_types::message::Role::System => "system",
                librefang_types::message::Role::User => "user",
                librefang_types::message::Role::Assistant => "assistant",
            };
            serde_json::json!({
                "role": role,
                "content": content_str
            })
        })
        .collect()
}

pub(super) fn build_silent_agent_loop_result(
    total_usage: TokenUsage,
    iterations: u32,
    parsed_directives: crate::reply_directives::DirectiveSet,
    decision_traces: Vec<DecisionTrace>,
    memories_used: Vec<String>,
    experiment_context: Option<ExperimentContext>,
    new_messages_start: usize,
) -> AgentLoopResult {
    AgentLoopResult {
        queued: None,
        hit_iteration_cap: false,
        truncated_by_continuation: false,
        response: String::new(),
        total_usage,
        iterations,
        cost_usd: None,
        silent: true,
        directives: reply_directives_from_parsed(parsed_directives),
        decision_traces,
        memories_saved: Vec::new(),
        memories_used,
        memory_conflicts: Vec::new(),
        provider_not_configured: false,
        experiment_context,
        latency_ms: 0,
        new_messages_start,
        skill_evolution_suggested: false,
        owner_notice: None,
        actual_provider: None,
        actual_model: None,
    }
}

pub(super) enum EndTurnRetry {
    EmptyResponse { is_silent_failure: bool },
    HallucinatedAction,
    ActionIntent,
}

pub(super) fn classify_end_turn_retry(ctx: EndTurnRetryContext<'_>) -> Option<EndTurnRetry> {
    // #8556: text synthesized from a thinking-only response is a terminal
    // best-effort answer — never nudge it into a retry (empty-response,
    // hallucinated-action, or action-intent). Re-issuing the turn here is
    // what kept it alive after the driver had already answered.
    if ctx.response.text_synthesized_from_thinking {
        return None;
    }

    if ctx.text.trim().is_empty() && ctx.response.tool_calls.is_empty() {
        let is_silent_failure =
            ctx.response.usage.input_tokens == 0 && ctx.response.usage.output_tokens == 0;
        if ctx.iteration == 0 || is_silent_failure {
            return Some(EndTurnRetry::EmptyResponse { is_silent_failure });
        }
    }

    let preconditions_met = !ctx.text.trim().is_empty()
        && ctx.response.tool_calls.is_empty()
        && !ctx.available_tools.is_empty()
        && !ctx.any_tools_executed;

    if preconditions_met && !ctx.hallucination_retried && looks_like_hallucinated_action(ctx.text) {
        return Some(EndTurnRetry::HallucinatedAction);
    }

    if preconditions_met
        && !ctx.action_nudge_retried
        && !ctx.hallucination_retried
        && user_message_has_action_intent(ctx.user_message)
    {
        return Some(EndTurnRetry::ActionIntent);
    }

    None
}

/// The instruction for the one tools-disabled completion a tool-only capped turn gets (#8703).
///
/// It is sent with the request only and never persisted: the session records the reply it produces, not the nudge.
pub(super) const ITERATION_CAP_WRAP_UP_PROMPT: &str = "[System: this turn has reached its iteration limit and no more tools can run. Reply to the user now, in prose: what you did, what is still left, and anything that failed or is uncertain. Do not call tools.]";

/// Whether a turn that hit its iteration cap should get one tools-disabled wrap-up completion (#8703).
///
/// Only a turn that produced no prose at all qualifies: a turn with prose already delivers it ahead of the cut-off notice.
/// Forks are internal and never shown to a user, and an interrupted turn was stopped on purpose, so neither gets the extra call.
pub(super) fn wants_iteration_cap_wrap_up(
    accumulated_text: &str,
    is_fork: bool,
    interrupted: bool,
) -> bool {
    accumulated_text.trim().is_empty() && !is_fork && !interrupted
}

/// Build the wrap-up request for a tool-only capped turn (#8703) from the last request the loop sent.
///
/// Everything that shaped that request (model, system prompt, sampling, caching, sender scope) is kept; the tool list is emptied so `tool_choice` resolves to none and the model has to answer in prose, and [`ITERATION_CAP_WRAP_UP_PROMPT`] is appended to the history the loop ended with.
/// `allows_images` carries the last iteration's vision decision, so a text-only model never receives image blocks here either.
pub(super) fn iteration_cap_wrap_up_request(
    last: &CompletionRequest,
    messages: &[Message],
    allows_images: bool,
) -> CompletionRequest {
    let mut history = messages.to_vec();
    history.push(Message::user(ITERATION_CAP_WRAP_UP_PROMPT));
    let history = if allows_images {
        history
    } else {
        redact_images_for_text_only(history, &last.model)
    };
    let mut request = last.clone();
    request.messages = std::sync::Arc::new(history);
    request.tools = std::sync::Arc::new(Vec::new());
    request.step_id = Some("iteration-cap-wrap-up".to_string());
    request
}

/// The prose a wrap-up completion produced, or `None` when it produced nothing usable.
pub(super) fn iteration_cap_wrap_up_text(response_text: &str) -> Option<String> {
    let text = response_text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// What a turn that exhausted its iteration budget delivers (#8556).
///
/// Returns `(response, notice)`.
/// `notice` says the turn was cut off, and `response` is the prose the turn produced before the cap with that notice appended, or the notice alone when the turn only ran tools.
/// The canned end-turn guard (`[Task completed — …]`) is deliberately not reused: a capped turn did not complete, and every consumer of the response (the user, cron delivery, channel bridges) must be able to tell.
pub(super) fn finalize_iteration_cap_text(
    accumulated_text: &str,
    max_iterations: u32,
) -> (String, String) {
    let partial = accumulated_text.trim_end();
    if partial.trim().is_empty() {
        let notice = format!(
            "[Stopped after reaching the iteration limit ({max_iterations}) before finishing — the agent ran tools but did not produce an answer.]"
        );
        (notice.clone(), notice)
    } else {
        let notice = format!(
            "[Stopped after reaching the iteration limit ({max_iterations}) before finishing — the response above may be incomplete.]"
        );
        (format!("{partial}\n\n{notice}"), notice)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finalize_end_turn_text(
    text: String,
    any_tools_executed: bool,
    manifest_name: &str,
    iteration: u32,
    total_usage: &TokenUsage,
    messages_count: usize,
    empty_response_log_message: &str,
    accumulated_text: &str,
) -> String {
    if text.trim().is_empty() {
        // Fallback to text accumulated from intermediate tool_use iterations.
        // Agents commonly emit a chat reply alongside tool_use blocks (e.g. a
        // user-facing message followed by memory_store calls); without this
        // fallback the final EndTurn iteration's empty text would mask that
        // earlier output and the empty-response guard would replace it with
        // a generic completion notice.
        if !accumulated_text.trim().is_empty() {
            debug!(
                agent = %manifest_name,
                accumulated_len = accumulated_text.len(),
                "Using accumulated text from intermediate tool_use iterations"
            );
            return accumulated_text.to_string();
        }
        warn!(
            agent = %manifest_name,
            iteration,
            input_tokens = total_usage.input_tokens,
            output_tokens = total_usage.output_tokens,
            messages_count,
            "{}",
            empty_response_log_message
        );
        if any_tools_executed {
            "[Task completed — the agent executed tools but did not produce a text summary.]"
                .to_string()
        } else {
            "[The model returned an empty response. This usually means the model is overloaded, the context is too large, or the API key lacks credits. Try again or check /status.]".to_string()
        }
    } else {
        text
    }
}

/// Persist this turn's `[Past exchange]` row, or skip it for a reason worth a log line.
///
/// Both arms that end a turn by delivering an answer go through here — the `EndTurn` arm and the iteration-cap exit — so the gates below exist once (#8625).
/// The cap exit was the arm that did not call it at all: a turn that ran out of iterations delivered its partial answer and saved the session, but left no episodic row, so recall later had no record that the exchange happened and the agent treated "we tried this and it ran out of budget" as "we never tried".
///
/// The two remaining exits are out on purpose rather than for want of a call site.
/// `MaxTokens` returns a truncated answer with no notice of its own, so recording it faithfully would first need a decision on how to mark it — which is also a question about telling the user, not about memory.
/// `ContentFiltered` returns an error whose partial text is exactly what the provider's safety layer refused to deliver.
///
/// `response` is what the turn actually produced *and delivered*, so on a capped turn it carries the cut-off notice the user saw.
/// That notice is not enough to mark the row: it sits at the end of the response half, and `budget_interaction_halves` cuts the *tail* of an over-long half, so the marker would be the first thing lost exactly when the answer is long enough that "was this finished?" is the open question.
/// `cut_off_at` therefore drives a marker of the row's own, placed in the header above the halves, where no budget applies — and that placement has to hold on the recall side too, because `prompt_builder::truncate_memory_bullet` cuts a rendered bullet to `MEMORY_BULLET_MAX_CHARS` from the same end.
/// A marker after the halves would survive the write and be eaten on the way into the prompt.
#[allow(clippy::too_many_arguments)]
pub(super) async fn remember_turn_exchange(
    manifest: &AgentManifest,
    agent_id: librefang_types::agent::AgentId,
    memory: &MemorySubstrate,
    embedding_driver: Option<&(dyn EmbeddingDriver + Send + Sync)>,
    user_message: &str,
    response: &str,
    streaming: bool,
    sender_user_id: Option<&str>,
    sender_chat_scope: Option<&str>,
    session_scope: Option<&str>,
    cut_off_at: Option<u32>,
) {
    // `capabilities.memory_write` gates this row the way it gates `auto_memorize` (#7605): it is an automatic write into the agent's own store, and an operator who declared a list covering nothing is asking for the store to stop growing.
    // Gating only the extraction half left the larger half — one verbatim exchange per turn — writing regardless.
    if !manifest.capabilities.allows_own_memory_write() {
        debug!(
            agent = %manifest.name,
            "capabilities.memory_write grants no scope over this agent's own memory; skipping the per-turn episodic write"
        );
        return;
    }

    // #8913: the row is the exchange verbatim, so writing it would save exactly what the user asked to leave out.
    if librefang_types::memory::declines_memory_writes(user_message) {
        debug!(
            agent = %manifest.name,
            "The user asked to leave saved memory unchanged; skipping the per-turn episodic write"
        );
        return;
    }

    // Past-exchange shape (not `User asked:/I responded:`) and stripped of channel envelopes so recall does not feed prompt-scaffolding-looking bullets back into the LLM context (see sanitize_for_memory / is_cascade_leak doc-comments).
    // Skip persistence entirely when either side is empty after sanitise — a half-empty memory row would itself trip the leak guard on recall.
    let (Some(user_clean), Some(resp_clean)) = (
        sanitize_for_memory(user_message),
        sanitize_for_memory(response),
    ) else {
        return;
    };

    // Bound the row before it is composed, so the cap applies to what gets embedded as well as to what gets stored (#7911).
    // A channel adapter that renders an attachment into the user message used to land here verbatim — the issue reports a single 201 765-character row that had been retrieved 63 times.
    let (user_clean, resp_clean) =
        budget_interaction_halves(&user_clean, &resp_clean, memory.max_episodic_chars());
    // The header carries the unfinished marker when there is one, because the halves are the part a budget can cut and this line is not.
    let header = match cut_off_at {
        Some(max) => format!(
            "[Past exchange]\n[Unfinished — this turn reached the iteration limit ({max}) before finishing.]"
        ),
        None => "[Past exchange]".to_string(),
    };
    let interaction_text = format!("{header}\nThem: {user_clean}\nYou: {resp_clean}");

    // `sender_user_id` (SenderContext.user_id) is the platform user identity — e.g. a Telegram user ID.
    // This differs from `sessions.peer_id` in the session-store layer (PR #5286), which uses `chat_id` for session-scope isolation.
    // The divergence is intentional: memory recall filters on `(agent_id, peer_id)` with `peer_id = sender_user_id` so that each user's episodic memories are isolated within a shared agent (per-user recall).
    // Session isolation (chat-scoped) is a separate concern and uses chat_id.
    // If both were collapsed to the same value a group-chat user's memory recall would be scoped to the chat rather than to the individual.
    //
    // The same two scopes `auto_memorize` is handed (#5227, #7605).
    // They are what stops this row — the whole exchange, verbatim — from surfacing in another chat or another visitor's session, and both recall filters read an unstamped row as visible from everywhere.
    remember_interaction_best_effort(
        memory,
        embedding_driver,
        agent_id,
        &interaction_text,
        streaming,
        sender_user_id,
        sender_chat_scope,
        session_scope,
    )
    .await;
}

/// Emit the per-turn prompt-cache metric.
///
/// One helper rather than a copy per exit path, so the field set cannot drift between a turn that ended normally and one that did not.
/// The loops call it directly before returning `Err` (an `Err` carries no usage, so the wrapper cannot log it), and `log_cache_metrics_on_exit` covers every `Ok` path: a capped, truncated, interrupted, silent or failed turn still paid for its prompt, and it is exactly the turn someone opens the log to diagnose (#8754).
///
/// `None` is folded to 0.0 for the log field, so "nothing was cached" and a genuine 0 % hit share that value; the `input` / `creation` / `read` totals printed alongside are what tells them apart.
/// `outcome` says how the turn ended, because this line now covers capped, interrupted, silent and failed turns as well as completed ones, and a trend that mixes them without a label cannot be filtered back.
pub(super) fn log_cache_metrics(agent: &str, usage: &TokenUsage, outcome: &str) {
    // A turn that never reached the model has nothing to report: logging zeros would add a row per config or validation error and dilute the trend this exists for.
    if usage.input_tokens == 0
        && usage.output_tokens == 0
        && usage.cache_read_input_tokens == 0
        && usage.cache_creation_input_tokens == 0
    {
        return;
    }
    tracing::info!(
        target: "librefang::cache",
        agent,
        hit_ratio = usage.cache_hit_ratio().unwrap_or(0.0),
        outcome,
        input = usage.input_tokens,
        creation = usage.cache_creation_input_tokens,
        read = usage.cache_read_input_tokens,
        "prompt cache metrics for turn"
    );
}

/// Emit the cache metric for a finished turn, from the same place that counts the exit.
///
/// Every `Ok` path funnels through the instrumented wrapper, so this one call covers the ordinary end-turn, the iteration cap, the interrupt and the silent exits (no-reply, cascade-leak, progress-leak) alike.
/// The label comes from the same `classify_exit_reason` the exit counter uses, so the two series cannot drift apart.
///
/// One known gap, documented rather than silently claimed away: an `Err` that escapes through `?` before the loop reaches one of its logging returns carries usage but writes no line.
/// A turn truncated by the max-token continuation limit is not one of them — `AgentLoopResult::truncated_by_continuation` carries it into `max_continuation`.
pub(super) fn log_cache_metrics_on_exit(agent: &str, result: &LibreFangResult<AgentLoopResult>) {
    let Ok(result) = result else {
        return;
    };
    log_cache_metrics(
        agent,
        &result.total_usage,
        super::classify_ok_outcome(result),
    );
}

pub(super) async fn finalize_successful_end_turn(
    ctx: FinalizeEndTurnContext<'_>,
    mut end_turn: FinalizeEndTurnResultData,
) -> LibreFangResult<AgentLoopResult> {
    ctx.session
        .push_message(Message::assistant(end_turn.final_response.clone()));

    let keep_recent = ctx
        .manifest
        .autonomous
        .as_ref()
        .and_then(|a| a.heartbeat_keep_recent)
        .unwrap_or(10);
    let before_prune_len = ctx.session.messages.len();
    let pruned_before_new_messages = crate::session_repair::prune_heartbeat_turns_tracking_boundary(
        &mut ctx.session.messages,
        keep_recent,
        end_turn.new_messages_start,
    );
    if ctx.session.messages.len() != before_prune_len {
        ctx.session.mark_messages_mutated();
    }
    end_turn.new_messages_start = end_turn
        .new_messages_start
        .saturating_sub(pruned_before_new_messages)
        .min(ctx.session.messages.len());

    // Fork and incognito turns are ephemeral — skip the persist so the
    // parent agent's canonical session history isn't polluted by
    // derivative calls like auto-dream consolidation or incognito chats.
    // The LLM already ran and we have its response in memory; we just
    // don't write messages back to disk.
    if !ctx.opts.is_fork && !ctx.opts.incognito {
        ctx.memory
            .save_session_async(ctx.session)
            .await
            .map_err(LibreFangError::memory)?;
    }

    // Post-turn memory writes and context-engine updates are skipped for
    // fork and incognito turns. Three reasons for fork (unchanged): (1)
    // ephemeral conversation must not leak into long-term memory; (2)
    // context_engine state shouldn't advance; (3) auto_memorize recursion
    // guard. For incognito: memory reads remain full-access (the agent
    // already recalled memories before this point), but writes are
    // silently dropped so the private conversation leaves no trace.
    if !ctx.opts.is_fork && !ctx.opts.incognito {
        if let Some(engine) = ctx.context_engine {
            if let Err(e) = engine.after_turn(ctx.session.agent_id, ctx.messages).await {
                warn!("Context engine after_turn failed: {e}");
            }
        }
    }

    if let Some(cb) = ctx.on_phase {
        cb(LoopPhase::Done);
    }

    info!(
        agent = %ctx.manifest.name,
        iterations = end_turn.iteration + 1,
        tokens = end_turn.total_usage.total(),
        is_fork = ctx.opts.is_fork,
        "{}",
        if ctx.streaming {
            "Streaming agent loop completed"
        } else {
            "Agent loop completed"
        }
    );

    if !ctx.opts.is_fork && !ctx.opts.incognito {
        let mut memory_declined = false;
        if let Some(pm_store) = ctx.proactive_memory {
            let user_id = ctx.session.agent_id.0.to_string();
            let new_messages = &ctx.session.messages[end_turn.new_messages_start..];
            let messages_json = serialize_session_messages(new_messages);
            match pm_store
                .auto_memorize(
                    &user_id,
                    &messages_json,
                    ctx.sender_user_id,
                    ctx.sender_chat_scope,
                    ctx.session_scope,
                )
                .await
            {
                Ok(result) if result.memory_declined => {
                    debug!("The user asked to leave saved memory unchanged; nothing was extracted");
                    memory_declined = true;
                }
                Ok(result) if result.has_content => {
                    debug!(
                        memories = result.memories.len(),
                        relations = result.relations.len(),
                        "Proactive memory{}: stored {} memories, {} relations",
                        if ctx.streaming { " (streaming)" } else { "" },
                        result.memories.len(),
                        result.relations.len(),
                    );
                    end_turn
                        .memories_saved
                        .extend(result.memories.iter().map(|m| m.content.clone()));
                    end_turn.memory_conflicts.extend(result.conflicts);
                }
                Ok(_) => {}
                Err(e) => {
                    if ctx.streaming {
                        warn!("Proactive memory auto_memorize failed (streaming): {e}");
                    } else {
                        warn!("Proactive memory auto_memorize failed: {e}");
                    }
                }
            }
        }
        // After the extraction, because the extractor can recognise a "don't save" that `declines_memory_writes` has no pattern for (#8913).
        if !memory_declined {
            remember_turn_exchange(
                ctx.manifest,
                ctx.session.agent_id,
                ctx.memory,
                ctx.embedding_driver,
                ctx.user_message,
                &end_turn.final_response,
                ctx.streaming,
                ctx.sender_user_id,
                ctx.sender_chat_scope,
                ctx.session_scope,
                None,
            )
            .await;
        }
    }

    let hook_ctx = crate::hooks::HookContext {
        agent_name: &ctx.manifest.name,
        agent_id: ctx.agent_id_str,
        event: librefang_types::agent::HookEvent::AgentLoopEnd,
        data: serde_json::json!({
            "iterations": end_turn.iteration + 1,
            "response_length": end_turn.final_response.len(),
            "session_id": ctx.session.id.to_string(),
            "is_fork": ctx.opts.is_fork,
        }),
    };
    fire_hook_best_effort(ctx.hooks, &hook_ctx);

    let tool_call_count = end_turn.decision_traces.len();
    Ok(AgentLoopResult {
        queued: None,
        hit_iteration_cap: false,
        truncated_by_continuation: false,
        response: end_turn.final_response,
        total_usage: end_turn.total_usage,
        iterations: end_turn.iteration + 1,
        cost_usd: None,
        silent: false,
        directives: end_turn.directives,
        decision_traces: end_turn.decision_traces,
        memories_saved: end_turn.memories_saved,
        memories_used: end_turn.memories_used,
        memory_conflicts: end_turn.memory_conflicts,
        provider_not_configured: false,
        experiment_context: end_turn.experiment_context,
        latency_ms: 0,
        new_messages_start: end_turn.new_messages_start,
        skill_evolution_suggested: tool_call_count >= 5,
        owner_notice: end_turn.owner_notice.clone(),
        actual_provider: end_turn.actual_provider,
        actual_model: end_turn.actual_model,
    })
}

/// Tool-call ids already present in the LLM working copy before the running turn has made a call of its own.
///
/// Captured once, right after the working copy is prepared, and handed to [`running_turn_start`] on every iteration.
/// The fold must never touch the running turn (#8653), and an index into `session.messages` cannot bound it: the working copy drops `Role::System` messages, gains head injections, and is rewritten by session repair, engine compaction and inline compression, none of which keep the two lists aligned.
/// Tool ids survive every one of those, so they locate the turn in whatever the working copy has become.
pub(super) fn prior_tool_ids(messages: &[Message]) -> std::collections::BTreeSet<String> {
    messages
        .iter()
        .flat_map(super::tool_ids_of)
        .map(str::to_owned)
        .collect()
}

/// Index in the working copy `messages` of the running turn's first tool call, or `messages.len()` while the turn has made none.
///
/// Everything at or after it belongs to the running turn: a turn's tool results always follow the assistant message that issued them, and only the turn's own prompt and per-turn injections, which hold no foldable results, precede that message.
/// A provider that reuses a tool id from an earlier turn on the turn's first call would hide the turn from this scan; every driver in this repo mints unique ids, and the durable replay in [`crate::history_fold::apply_fold_rewrites`] already relies on that uniqueness.
pub(super) fn running_turn_start(
    messages: &[Message],
    prior_tool_ids: &std::collections::BTreeSet<String>,
) -> usize {
    messages
        .iter()
        .position(|m| super::tool_ids_of(m).any(|id| !prior_tool_ids.contains(id)))
        .unwrap_or(messages.len())
}

/// Shared fold pass for the streaming and non-streaming agent loops
/// (#3347 3/N + #4 review-followup DRY).  Both loops previously inlined
/// the same fast-path / call / debug-log block; collapsing them into one
/// helper prevents the two paths from drifting (e.g. one branch picking
/// up a new `min_batch_size` knob and the other lagging).
///
/// Returns the (possibly modified) working-copy message list — same
/// semantics as [`crate::history_fold::fold_stale_tool_results`] but with
/// the fast-path, call-site logging, and durable-session replay baked in.
/// The durable replay (issue #4866 axis 2) walks `session.messages` and
/// rewrites every matching `ToolResult.content` by `tool_use_id`, then
/// calls `session.mark_messages_mutated()`.  Without that step the fold
/// runs from scratch every turn — see `history_fold.rs` module doc.
/// `streaming` flips the log target so operators can grep `"streaming"`
/// vs `"non-streaming"` in production.
/// `current_turn_start` is an index into the working copy `messages`, never into `session.messages`; the loops compute it with [`running_turn_start`].
///
/// **Ordering note** — when soft-compression later in this same loop iteration persists its working copy, it writes the (already-folded) working copy back over `session.messages`, so the explicit replay above is redundant on that path.
/// The replay is load-bearing only on the no-compression path; keeping it on both paths keeps session-mutation semantics uniform and removes a foot-gun for future refactors that move the fold call out from under the compression step.
// Eight args because every parameter is genuinely distinct (working
// messages, durable session, knobs, model, aux+primary driver chain,
// streaming flag, reasoning policy) and bundling them into a context
// struct would just be a positional alias.  FoldConfig already pulls the
// two knobs out; further bundling would obscure the call sites.
#[allow(clippy::too_many_arguments)]
pub(super) async fn maybe_fold_stale_tool_results(
    messages: Vec<Message>,
    session: &mut Session,
    fold_cfg: crate::history_fold::FoldConfig,
    model: &str,
    aux_client: Option<&crate::aux_client::AuxClient>,
    driver: Arc<dyn LlmDriver>,
    streaming: bool,
    reasoning_echo_policy: librefang_types::model_catalog::ReasoningEchoPolicy,
    current_turn_start: usize,
) -> Vec<Message> {
    // Fast-path: a fold pass needs at least `fold_after_turns` *recent*
    // assistant turns plus one stale turn — i.e. more than
    // `fold_after_turns * 2` messages — before any tool-result can be
    // classified stale.  Skipping the call avoids even the index walk
    // inside `collect_stale_indices` on every short-session iteration.
    if fold_cfg.fold_after_turns == 0
        || messages.len() <= (fold_cfg.fold_after_turns as usize).saturating_mul(2)
    {
        return messages;
    }
    let preserve_from = current_turn_start.min(messages.len());
    let (folded, fold_result) = crate::history_fold::fold_stale_tool_results_preserving_turn(
        messages,
        fold_cfg,
        model,
        aux_client,
        driver,
        reasoning_echo_policy,
        preserve_from,
    )
    .await;
    // Replay the fold onto `session.messages` so the rewrite is persisted
    // on the next `save_session_async` and subsequent turns short-circuit
    // via `is_already_folded` instead of re-summarising from scratch.
    // Matching by `tool_use_id` lets the working copy and durable list
    // drift in length/ordering without breaking the projection.
    if !fold_result.rewrites.is_empty() {
        let durable_changed =
            crate::history_fold::apply_fold_rewrites(&mut session.messages, &fold_result.rewrites);
        if durable_changed {
            session.mark_messages_mutated();
        }
    }
    if fold_result.groups_folded > 0 {
        // #4971: a folded `file_read` body is gone from the prompt, so a dedup stub pointing at it would leave the model unable to see the file again.
        // Keyed on `groups_folded` rather than `rewrites`: the working copy is folded even when no durable rewrite applies.
        crate::context_compressor::reset_post_compression_side_state(session.id);
        let label = if streaming {
            "streaming"
        } else {
            "non-streaming"
        };
        debug!(
            groups = fold_result.groups_folded,
            replaced = fold_result.messages_replaced,
            groups_used_fallback = fold_result.groups_used_fallback,
            durable_rewrites = fold_result.rewrites.len(),
            "history_fold: fold pass complete ({label})"
        );
    }
    folded
}

/// Gate the proactive-memory store for the *retrieve* side (#4870, #7605).
///
/// Two independent reasons to skip retrieval, checked in this order:
///
/// 1. `capabilities.memory_read` is declared and grants no scope covering the agent's own memory (#7605).
///    An operator who writes `memory_read = []` into `agent.toml` is asking for exactly that, and until this gate existed they still got a populated `memories_used` on every turn.
///    An absent `memory_read` key stays permissive, matching how every other capability list reads when it is not there.
/// 2. The per-agent `[proactive_memory]` override disables `auto_retrieve` (#4870).
///
/// Returns `Some(store)` when both the kernel-global config and the
/// per-agent override allow `auto_retrieve`, else `None`. The store's
/// internal gate also reads the global config, so the only case the
/// outer gate covers that the inner doesn't is **per-agent opt-out**
/// (the issue's primary use case: cron sub-agents that should skip
/// retrieval entirely).
pub(super) fn gated_proactive_memory_for_retrieve<'a>(
    manifest: &AgentManifest,
    pm: Option<&'a Arc<librefang_memory::ProactiveMemoryStore>>,
) -> Option<&'a Arc<librefang_memory::ProactiveMemoryStore>> {
    let store = pm?;
    if !manifest.capabilities.allows_own_memory_read() {
        tracing::debug!(
            agent = %manifest.name,
            "capabilities.memory_read grants no scope over this agent's own memory; skipping proactive memory retrieval"
        );
        return None;
    }
    if manifest.proactive_memory.is_empty() {
        return Some(store);
    }
    let global = store.config();
    if manifest.proactive_memory.resolve_auto_retrieve(&global) {
        Some(store)
    } else {
        tracing::debug!(
            agent = %manifest.name,
            "Per-agent override disables auto_retrieve; skipping proactive memory retrieval"
        );
        None
    }
}

/// Gate the proactive-memory store for the *memorize* side (#4870, #7605).
/// `capabilities.memory_write` gates it the way `memory_read` gates the retrieve half; see [`gated_proactive_memory_for_retrieve`] for the rationale and for why a declared-empty list is not the same as an absent one.
pub(super) fn gated_proactive_memory_for_memorize<'a>(
    manifest: &AgentManifest,
    pm: Option<&'a Arc<librefang_memory::ProactiveMemoryStore>>,
) -> Option<&'a Arc<librefang_memory::ProactiveMemoryStore>> {
    let store = pm?;
    if !manifest.capabilities.allows_own_memory_write() {
        tracing::debug!(
            agent = %manifest.name,
            "capabilities.memory_write grants no scope over this agent's own memory; skipping proactive memory extraction"
        );
        return None;
    }
    if manifest.proactive_memory.is_empty() {
        return Some(store);
    }
    let global = store.config();
    if manifest.proactive_memory.resolve_auto_memorize(&global) {
        Some(store)
    } else {
        tracing::debug!(
            agent = %manifest.name,
            "Per-agent override disables auto_memorize; skipping proactive memory extraction"
        );
        None
    }
}

/// Resolve the session identity that memory reads and writes are scoped to for this turn (#7605).
///
/// Returns `Some(session_id_string)` when session-scoped recall is in effect, which is the default, and `None` when the operator has turned it off — globally via `[proactive_memory] session_scoped_recall = false` in `config.toml`, or for one agent via the same key in the `[proactive_memory]` block of `agent.toml`.
///
/// The identity is the session the loop is already reading and writing, not a new one derived here: whatever the resolution ladder in `docs/architecture/session-mode-resolution.md` settled on for this invocation — the canonical session for a bare `librefang message`, the caller's `session_id` for a REST turn or `librefang message --session-id`, `SessionId::for_channel` for a channel message, the parent's session for a fork.
///
/// A consequence worth naming: an agent with `session_mode = "new"` gets a fresh session per invocation, so with this on it no longer auto-recalls what a previous invocation memorized.
/// That is the intended reading of "new" — an isolated turn — but an agent that relied on the old agent-wide pool for continuity wants `session_scoped_recall = false` in its `agent.toml`.
pub(super) fn session_recall_scope(
    manifest: &AgentManifest,
    session: &librefang_memory::session::Session,
    pm: Option<&Arc<librefang_memory::ProactiveMemoryStore>>,
) -> Option<String> {
    let global = pm?.config();
    if !manifest
        .proactive_memory
        .resolve_session_scoped_recall(&global)
    {
        return None;
    }
    Some(session.id.0.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use librefang_memory::{MemorySubstrate, ProactiveMemoryStore};
    use librefang_types::agent::{AgentId, SessionId};
    use librefang_types::memory::ProactiveMemoryConfig;

    fn store(cfg: ProactiveMemoryConfig) -> Arc<ProactiveMemoryStore> {
        let substrate = Arc::new(MemorySubstrate::open_in_memory(0.1).unwrap());
        Arc::new(ProactiveMemoryStore::new(substrate, cfg))
    }

    fn manifest_from(capabilities_toml: &str) -> AgentManifest {
        let toml_str = format!(
            r#"
name = "gate-test"
version = "0.1.0"
description = "d"
author = "t"
module = "builtin:chat"

[model]
provider = "ollama"
model = "test-model"
system_prompt = "s"

{capabilities_toml}
"#
        );
        toml::from_str(&toml_str).expect("manifest parses")
    }

    fn session_for(agent_id: AgentId) -> librefang_memory::session::Session {
        librefang_memory::session::Session {
            id: SessionId::new(),
            agent_id,
            parent_session_id: None,
            messages: Vec::new(),
            context_window_tokens: 0,
            label: None,
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            peer_id: None,
        }
    }

    /// Run one successful end-turn against a fresh in-memory substrate and hand back the store it wrote into.
    ///
    /// Everything optional is left off — no LLM ran, no proactive store, no context engine — so the only thing that can touch the substrate is the per-turn episodic writer this exercises.
    async fn finalize_turn(
        manifest: &AgentManifest,
        chat_scope: Option<&str>,
        session_scope: Option<&str>,
    ) -> (Arc<MemorySubstrate>, AgentId) {
        let memory = Arc::new(MemorySubstrate::open_in_memory(0.1).unwrap());
        let agent_id = AgentId::new();
        let mut session = session_for(agent_id);
        let agent_id_str = agent_id.0.to_string();
        let opts = LoopOptions::default();
        let messages: Vec<Message> = Vec::new();

        finalize_successful_end_turn(
            FinalizeEndTurnContext {
                manifest,
                session: &mut session,
                memory: memory.as_ref(),
                embedding_driver: None,
                context_engine: None,
                on_phase: None,
                proactive_memory: None,
                hooks: None,
                agent_id_str: &agent_id_str,
                user_message: "my customer code is PINE-77",
                messages: &messages,
                sender_user_id: None,
                sender_chat_scope: chat_scope,
                session_scope,
                streaming: false,
                opts: &opts,
            },
            FinalizeEndTurnResultData {
                final_response: "Noted your customer code.".to_string(),
                iteration: 0,
                total_usage: TokenUsage::default(),
                decision_traces: Vec::new(),
                memories_saved: Vec::new(),
                memories_used: Vec::new(),
                memory_conflicts: Vec::new(),
                experiment_context: None,
                directives: librefang_types::message::ReplyDirectives::default(),
                new_messages_start: 0,
                owner_notice: None,
                actual_provider: None,
                actual_model: None,
            },
        )
        .await
        .expect("end turn finalizes");

        (memory, agent_id)
    }

    async fn episodic_rows(memory: &MemorySubstrate, agent_id: AgentId) -> Vec<MemoryFragment> {
        memory
            .recall(
                "customer code",
                10,
                Some(MemoryFilter {
                    agent_id: Some(agent_id),
                    ..Default::default()
                }),
            )
            .await
            .expect("recall succeeds")
    }

    /// #5227 / #7605 — the per-turn episodic row is written from this call site, and it must obey the same two things `auto_memorize` obeys: the write capability, and the chat / session stamps.
    ///
    /// Exercised through `finalize_successful_end_turn` rather than through the writer directly, because the defect was in the wiring: a writer that accepts the scopes is no use while the call site holding them declines to forward them.
    #[tokio::test]
    async fn end_turn_episodic_write_is_capability_gated_and_scope_stamped_7605() {
        use librefang_types::memory::{CHAT_SCOPE_METADATA_KEY, SESSION_SCOPE_METADATA_KEY};

        let chat_scope = "telegram:group--42";
        let session_scope = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

        let (memory, agent_id) =
            finalize_turn(&manifest_from(""), Some(chat_scope), Some(session_scope)).await;
        let stored = episodic_rows(memory.as_ref(), agent_id).await;
        assert_eq!(
            stored.len(),
            1,
            "an agent that declared no capabilities must still get its per-turn episodic row"
        );
        assert_eq!(
            stored[0].metadata.get(CHAT_SCOPE_METADATA_KEY),
            Some(&serde_json::Value::String(chat_scope.to_string())),
            "without the chat stamp the exchange resurfaces in a DM with the same peer (#5227)"
        );
        assert_eq!(
            stored[0].metadata.get(SESSION_SCOPE_METADATA_KEY),
            Some(&serde_json::Value::String(session_scope.to_string())),
            "without the session stamp the exchange resurfaces in another visitor's turn (#7605)"
        );

        // A caller with no channel context and session scoping turned off writes an agnostic row, as it did before — the stamps follow the scopes, they are never invented.
        let (agnostic_store, agnostic_agent) = finalize_turn(&manifest_from(""), None, None).await;
        let agnostic = episodic_rows(agnostic_store.as_ref(), agnostic_agent).await;
        assert_eq!(agnostic.len(), 1);
        assert!(
            !agnostic[0].metadata.contains_key(CHAT_SCOPE_METADATA_KEY)
                && !agnostic[0]
                    .metadata
                    .contains_key(SESSION_SCOPE_METADATA_KEY),
            "an unscoped turn must leave both keys absent rather than stamping a placeholder: {:?}",
            agnostic[0].metadata
        );

        // `memory_write = []` denies here exactly as it denies `auto_memorize`.
        let (denied_store, denied_agent) = finalize_turn(
            &manifest_from("[capabilities]\nmemory_write = []"),
            Some(chat_scope),
            Some(session_scope),
        )
        .await;
        let denied = episodic_rows(denied_store.as_ref(), denied_agent).await;
        assert!(
            denied.is_empty(),
            "memory_write = [] must stop the store growing one verbatim exchange per turn: {:?}",
            denied.iter().map(|f| &f.content).collect::<Vec<_>>()
        );
    }

    /// #7605 — the reporter set `memory_read = []` / `memory_write = []`,
    /// reloaded the agent, and still got a populated `memories_used` on every
    /// turn plus a growing store. Both gates must fail closed on a declared
    /// empty list.
    #[test]
    fn declared_empty_memory_scopes_close_both_automatic_memory_gates() {
        let pm = store(ProactiveMemoryConfig::default());
        let manifest =
            manifest_from("[capabilities]\ntools = []\nmemory_read = []\nmemory_write = []");

        assert!(
            gated_proactive_memory_for_retrieve(&manifest, Some(&pm)).is_none(),
            "memory_read = [] must stop memories being injected into the prompt"
        );
        assert!(
            gated_proactive_memory_for_memorize(&manifest, Some(&pm)).is_none(),
            "memory_write = [] must stop the turn being auto-memorized"
        );
    }

    /// The two halves are independent: an agent may read what it was given
    /// without recording anything new, or the reverse.
    #[test]
    fn memory_read_and_write_scopes_gate_their_own_half_only() {
        let pm = store(ProactiveMemoryConfig::default());

        let read_only = manifest_from("[capabilities]\nmemory_read = [\"*\"]\nmemory_write = []");
        assert!(gated_proactive_memory_for_retrieve(&read_only, Some(&pm)).is_some());
        assert!(gated_proactive_memory_for_memorize(&read_only, Some(&pm)).is_none());

        let write_only =
            manifest_from("[capabilities]\nmemory_read = []\nmemory_write = [\"self.*\"]");
        assert!(gated_proactive_memory_for_retrieve(&write_only, Some(&pm)).is_none());
        assert!(gated_proactive_memory_for_memorize(&write_only, Some(&pm)).is_some());
    }

    /// An agent that never declared memory scopes keeps the behaviour it had
    /// before #7605 — most manifests in the wild have no `[capabilities]`
    /// block at all, and failing closed on them would silently switch memory
    /// off across an upgrade.
    #[test]
    fn undeclared_memory_scopes_leave_both_gates_open() {
        let pm = store(ProactiveMemoryConfig::default());
        let manifest = manifest_from("");
        assert!(gated_proactive_memory_for_retrieve(&manifest, Some(&pm)).is_some());
        assert!(gated_proactive_memory_for_memorize(&manifest, Some(&pm)).is_some());
    }

    /// The #4870 per-agent override still gates each half on its own, and is
    /// checked independently of the capability gate added by #7605.
    #[test]
    fn per_agent_proactive_memory_override_still_gates_each_half() {
        let pm = store(ProactiveMemoryConfig::default());

        let no_memorize = manifest_from("[proactive_memory]\nauto_memorize = false");
        assert!(gated_proactive_memory_for_retrieve(&no_memorize, Some(&pm)).is_some());
        assert!(gated_proactive_memory_for_memorize(&no_memorize, Some(&pm)).is_none());

        let no_retrieve = manifest_from("[proactive_memory]\nauto_retrieve = false");
        assert!(gated_proactive_memory_for_retrieve(&no_retrieve, Some(&pm)).is_none());
        assert!(gated_proactive_memory_for_memorize(&no_retrieve, Some(&pm)).is_some());

        let off = manifest_from("[proactive_memory]\nenabled = false");
        assert!(gated_proactive_memory_for_retrieve(&off, Some(&pm)).is_none());
        assert!(gated_proactive_memory_for_memorize(&off, Some(&pm)).is_none());
    }

    /// #7605 — the scope handed to the store is the session the turn belongs
    /// to, and it is on by default.
    #[test]
    fn session_recall_scope_defaults_to_the_turns_own_session() {
        let pm = store(ProactiveMemoryConfig::default());
        let manifest = manifest_from("");
        let session = session_for(AgentId::new());

        assert_eq!(
            session_recall_scope(&manifest, &session, Some(&pm)),
            Some(session.id.0.to_string()),
            "with nothing configured, memories are scoped to the session that produced them"
        );

        // Two turns of the same session agree; a different session does not.
        let other = session_for(session.agent_id);
        assert_ne!(
            session_recall_scope(&manifest, &other, Some(&pm)),
            session_recall_scope(&manifest, &session, Some(&pm))
        );
    }

    #[test]
    fn session_recall_scope_can_be_turned_off_per_agent_and_globally() {
        let pm = store(ProactiveMemoryConfig::default());
        let session = session_for(AgentId::new());

        let opted_out = manifest_from("[proactive_memory]\nsession_scoped_recall = false");
        assert_eq!(
            session_recall_scope(&opted_out, &session, Some(&pm)),
            None,
            "a single-user agent must be able to keep one memory pool across its sessions"
        );

        let global_off = store(ProactiveMemoryConfig {
            session_scoped_recall: false,
            ..Default::default()
        });
        assert_eq!(
            session_recall_scope(&manifest_from(""), &session, Some(&global_off)),
            None
        );
        let opted_in = manifest_from("[proactive_memory]\nsession_scoped_recall = true");
        assert_eq!(
            session_recall_scope(&opted_in, &session, Some(&global_off)),
            Some(session.id.0.to_string()),
            "one agent must be able to isolate itself when the deployment default is off"
        );
    }

    /// No store, no scope — and no panic on the `?` in `session_recall_scope`.
    #[test]
    fn session_recall_scope_is_none_without_a_proactive_store() {
        let session = session_for(AgentId::new());
        assert_eq!(
            session_recall_scope(&manifest_from(""), &session, None),
            None
        );
    }
}
