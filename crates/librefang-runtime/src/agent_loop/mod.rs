//! Core agent execution loop.
//!
//! The agent loop handles receiving a user message, recalling relevant memories,
//! calling the LLM, executing tool calls, and saving the conversation.

use crate::checkpoint_manager::CheckpointManager;
use crate::context_budget::{apply_context_guard, ContextBudget};
use crate::context_engine::ContextEngine;
use crate::context_overflow::{recover_from_overflow, RecoveryStage};
use crate::embedding::EmbeddingDriver;
use crate::kernel_handle::prelude::*;
use crate::llm_driver::{CompletionRequest, LlmDriver, StreamEvent, PHASE_RESPONSE_COMPLETE};
use crate::loop_guard::{LoopGuard, LoopGuardConfig, LoopGuardVerdict};
use crate::mcp::McpConnection;
use crate::tool_budget::{ToolBudgetEnforcer, ToolResultEntry};
use crate::tool_runner;
use crate::web_search::WebToolsContext;
use librefang_memory::session::Session;
use librefang_memory::{MemorySubstrate, ProactiveMemoryHooks};
use librefang_skills::registry::SkillRegistry;
use librefang_types::agent::AgentManifest;
use librefang_types::error::{LibreFangError, LibreFangResult};
use librefang_types::memory::{Memory, MemoryFilter, MemorySource};
use librefang_types::memory::{MemoryFragment, MemoryId};
use librefang_types::message::{
    ContentBlock, Message, MessageContent, Role, StopReason, TokenUsage,
};
use librefang_types::model_catalog::VisionSupport;
use librefang_types::tool::{AgentLoopSignal, DecisionTrace, ToolCall, ToolDefinition};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{debug, info, instrument, warn};

mod end_turn;
mod history;
// The orchestration half of this module is deliberately feature-agnostic so its
// unit tests run in every configuration, but with `media` off nothing in the
// crate calls it — the entry point compiles to a pass-through. Silence the
// resulting dead-code wall there rather than splitting the file along a feature
// seam that has no behavioural meaning.
#[cfg_attr(not(feature = "media"), allow(dead_code))]
mod media_routing;
mod message;
pub mod model;
mod prompt;
mod retry;
mod run_streaming;
mod text_recovery;
mod tool_call;
mod tool_resolution;
pub use self::tool_resolution::{baseline_request_tools, manifest_lazy_tools};
mod types;
mod web_augment;

pub use self::history::{DEFAULT_MAX_HISTORY_MESSAGES, MAX_HISTORY_MESSAGES};
pub use self::model::{apply_session_model_override_to_manifest, strip_provider_prefix};
pub use self::run_streaming::run_agent_loop_streaming;
pub use self::types::{
    AgentLoopResult, ExperimentContext, LoopOptions, LoopPhase, PhaseCallback, ToolChannelOff,
};

use self::end_turn::{
    build_silent_agent_loop_result, classify_end_turn_retry, finalize_end_turn_text,
    finalize_iteration_cap_text, finalize_successful_end_turn, gated_proactive_memory_for_memorize,
    gated_proactive_memory_for_retrieve, iteration_cap_wrap_up_request, iteration_cap_wrap_up_text,
    maybe_fold_stale_tool_results, prior_tool_ids, remember_turn_exchange, running_turn_start,
    session_recall_scope, wants_iteration_cap_wrap_up, EndTurnRetry, EndTurnRetryContext,
    FinalizeEndTurnContext, FinalizeEndTurnResultData,
};
use self::history::resolve_max_history;
use self::message::{
    accumulate_token_usage, is_cascade_leak, is_no_reply, is_parameter_error_content,
    is_progress_text_leak, is_soft_error_content, push_accumulated_text, safe_trim_messages,
    sanitize_sender_label, sanitize_tool_result_content, strip_prior_image_data,
    strip_processed_image_data,
};
use self::model::{stable_prefix_mode_enabled, UNKNOWN_MODEL_CONTEXT_WINDOW};
use self::prompt::{
    build_prompt_setup, log_repair_stats, prepare_llm_messages, push_filtered_user_message,
    reply_directives_from_parsed, select_running_experiment, setup_recalled_memories,
    PreparedMessages, PromptExperimentSelection, PromptSetup, PromptSetupContext, RecallSetup,
    RecallSetupContext, TurnInjections,
};
use self::retry::call_with_retry;
use self::text_recovery::{recover_text_tool_calls, replace_unrecoverable_tool_call_reply};
use self::tool_call::{
    append_skipped_tool_results, commit_aborted_tool_use_turn, execute_single_tool_call,
    execute_tool_group, handle_mid_turn_signal, stage_tool_use_turn, tool_use_blocks_from_calls,
    update_consecutive_hard_failures, ExecutedToolCall, StagedToolUseTurn, ToolExecutionContext,
    ToolResultOutcomeSummary,
};
use self::tool_resolution::ResolvedToolsCache;
use self::web_augment::web_search_augment;

/// Maximum iterations in the agent loop before giving up.
///
/// Single source of truth is `AutonomousConfig::DEFAULT_MAX_ITERATIONS` in
/// `librefang-types` — kept as a local alias here so the hot-path branches
/// in this file read as a plain constant instead of a fully-qualified
/// path. Changing the policy value in one place propagates to both the
/// runtime fallback and the manifest default.
const MAX_ITERATIONS: u32 = librefang_types::agent::AutonomousConfig::DEFAULT_MAX_ITERATIONS;

/// Timeout for individual tool executions (seconds).
/// Raised from 120s to 600s for agent_send/agent_spawn and long-running builds.
const TOOL_TIMEOUT_SECS: u64 = 600;

/// Maximum consecutive MaxTokens continuations before returning partial response.
/// Raised from 3 to 5 to allow longer-form generation.
const MAX_CONTINUATIONS: u32 = 5;

/// Run session repair on `session.messages` before persisting on failure paths.
///
/// When the agent loop exits via circuit breaker, max iterations, or timeout,
/// the session history may contain orphaned `ToolUse` blocks with no matching
/// `ToolResult`.  Providers that enforce strict pairing (Moonshot, OpenAI)
/// then return 400 on next load, making the session permanently broken.
///
/// This helper replaces `session.messages` with the repaired copy so the
/// persisted history is always well-formed.
fn repair_session_before_save(session: &mut Session, agent_id: &str, reason: &str) {
    let (repaired, stats) =
        crate::session_repair::validate_and_repair_with_stats(&session.messages);
    if stats != crate::session_repair::RepairStats::default() {
        tracing::warn!(
            agent_id,
            reason,
            orphaned_results_removed = stats.orphaned_results_removed,
            empty_messages_removed = stats.empty_messages_removed,
            messages_merged = stats.messages_merged,
            results_reordered = stats.results_reordered,
            synthetic_results_inserted = stats.synthetic_results_inserted,
            duplicates_removed = stats.duplicates_removed,
            misplaced_results_rescued = stats.misplaced_results_rescued,
            positional_synthetic_inserted = stats.positional_synthetic_inserted,
            "Session repair applied before save"
        );
    }
    session.set_messages(repaired);
    session.last_repaired_generation = Some(session.messages_generation);
}

/// [`repair_session_before_save`] for an exit that still reports `new_messages_start` afterwards (the `max_iterations` exits of both loops).
///
/// Repair changes the session's length — it drops orphaned tool results and empty messages, and merges the neighbours they leave adjacent — so the pre-repair index would make end-of-turn consumers (auto_memorize, the kernel's canonical-session append) slice from the wrong place; the index is moved to where the turn sits in the repaired history.
fn repair_running_turn_before_save(
    session: &mut Session,
    agent_id: &str,
    reason: &str,
    new_messages_start: &mut usize,
) {
    let current_turn = current_turn_snapshot(session, *new_messages_start);
    repair_session_before_save(session, agent_id, reason);
    *new_messages_start = current_turn_start_after_rewrite(
        current_turn.as_deref(),
        &session.messages,
        *new_messages_start,
    );
}

/// The note left in session history when a non-timeout provider failure kills a turn.
///
/// Deliberately opaque, for the same reason `IMAGE_DESCRIPTION_UNAVAILABLE` is on the media path: the driver error's `Display` carries endpoint URLs, model ids and upstream response bodies, and `build_user_facing_llm_error` appends that raw string verbatim for the `Format` category — which is also where an unrecognised provider error lands by default.
/// The raw error goes to the `warn!` in `persist_provider_failure_note` and nowhere else.
const PROVIDER_FAILURE_NOTE: &str = "[System: the model provider failed and the task could not be completed. No response was produced; the provider error is recorded in the daemon log.]";

/// Record a terminal provider failure in the session before the turn returns the error.
///
/// The inbound user message was persisted before the first LLM call, so without a note the saved session ends on an unanswered user turn.
/// The next turn's repair then merges the two user messages into one, and the model acts on the stale request as if it were part of the new one, with nothing in the history saying the first request never completed.
/// Shared by both loops so the streaming and non-streaming paths cannot drift.
async fn persist_provider_failure_note(
    session: &mut Session,
    memory: &MemorySubstrate,
    opts: &LoopOptions,
    agent_name: &str,
    agent_id_str: &str,
    error: &str,
    reason: &str,
) {
    // `Role::Assistant`, with the `[System: …]` text prefix carrying the "this is the daemon speaking" framing.
    // A `Role::System` message in the middle of history reaches no hosted model: `anthropic.rs` filters it out of the request, `gemini.rs` and `bedrock.rs` skip it, and `openai.rs` / `ollama.rs` only emit one when the request carries no system prompt — which the agent loop always sets.
    // Worse, it survives long enough to break alternation: `session_repair` merges *adjacent* same-role messages, so a system note interposed between two user turns blocks that merge and the driver then strips it, handing the provider the `user, user` pair the merge exists to prevent.
    warn!(
        event = "provider_failure_note",
        agent = %agent_name,
        error = %error,
        reason,
        "Provider failed — the session gets an opaque note, and this line is the only place the raw provider error appears"
    );
    session.push_message(Message::assistant(PROVIDER_FAILURE_NOTE));
    repair_session_before_save(session, agent_id_str, reason);
    if !opts.is_fork && !opts.incognito {
        if let Err(save_err) = memory.save_session_async(session).await {
            warn!(
                "Failed to persist provider-error note to session: {save_err}. \
                 The error will not appear on next session load."
            );
        }
    }
}

/// The canonical history handed to `ContextEngine::compact`.
///
/// Compaction must summarise what is persisted, not the LLM working copy: the working copy also carries per-turn injections (`TurnInjections`), retry nudges and assemble-stage rewrites, and whatever the engine keeps is written back into `session.messages`.
/// System messages are filtered exactly as `prepare_llm_messages` does.
fn compaction_history(session: &Session) -> Vec<Message> {
    session
        .messages
        .iter()
        .filter(|m| m.role != Role::System)
        .cloned()
        .collect()
}

/// Tool-use ids referenced by `message`, from both `ToolUse` and `ToolResult` blocks.
fn tool_ids_of(message: &Message) -> impl Iterator<Item = &str> {
    let blocks: &[ContentBlock] = match &message.content {
        MessageContent::Blocks(blocks) => blocks,
        MessageContent::Text(_) => &[],
    };
    blocks.iter().filter_map(|block| match block {
        ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
        ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
        _ => None,
    })
}

/// Messages at the end of the working copy that were never mirrored into the session (the empty-response and action nudges pushed right before a `continue`).
///
/// Located by finding the session's last message in the working copy; the injected time message is excluded because the rebuild re-inserts it on its own.
/// When the session's last message cannot be found (an assemble-stage rewrite changed it) there is no reliable boundary, and an empty tail is returned rather than guessing.
fn working_only_tail(
    messages: &[Message],
    session_last: Option<&Message>,
    time_msg: Option<&Message>,
) -> Vec<Message> {
    let Some(last) = session_last.and_then(|m| serde_json::to_value(m).ok()) else {
        return Vec::new();
    };
    let time_json = time_msg.and_then(|m| serde_json::to_value(m).ok());
    let Some(pos) = messages
        .iter()
        .rposition(|m| serde_json::to_value(m).ok().as_ref() == Some(&last))
    else {
        return Vec::new();
    };
    messages[pos + 1..]
        .iter()
        .filter(|m| time_json.is_none() || serde_json::to_value(m).ok() != time_json)
        .cloned()
        .collect()
}

/// The working copy minus the per-turn injections, for the inline compressor path that persists its compressed working copy into `session.messages`.
///
/// Without this the time message and the head injections (web search, recalled memory, canonical context) would be written into the session and re-sent on every later turn.
/// An injection that is still its own message is matched by value; one the compressor folded into its summary is simply absent and nothing else is dropped.
/// By the time the working copy is persisted it has been through session repair, which merges adjacent user messages: the time message into the prompt before it, the head injections into each other and into the first history message.
/// Those are found as the text repair left behind (see [`strip_merged_injection_text`]) and cut out of the merged message, which is dropped if nothing else remains.
/// A message whose only change was absorbing injections is then put back exactly as it sits in `session_before` (the session about to be overwritten), so its `Text` / `Blocks` shape, timestamp and pin flag are the original's rather than those of the merge.
/// Everything else the compressor, repair and hard trim produced is kept as is.
fn without_turn_injections(
    messages: &[Message],
    injections: &TurnInjections,
    session_before: &[Message],
) -> Vec<Message> {
    let injected: Vec<&Message> = injections
        .head
        .iter()
        .chain(injections.time_msg.iter())
        .collect();
    if injected.is_empty() {
        return messages.to_vec();
    }
    let injected_json: Vec<serde_json::Value> = injected
        .iter()
        .filter_map(|m| serde_json::to_value(m).ok())
        .collect();
    let injected_texts: Vec<String> = injected
        .iter()
        .filter(|m| m.role == Role::User)
        .map(|m| m.content.text_content())
        .filter(|text| !text.is_empty())
        .collect();
    messages
        .iter()
        .filter_map(|message| {
            if serde_json::to_value(message)
                .map(|v| injected_json.contains(&v))
                .unwrap_or(false)
            {
                return None;
            }
            // `merge_content` always produces `Blocks`, so a `Text` message or a non-user message is never a merge product.
            let MessageContent::Blocks(blocks) = &message.content else {
                return Some(message.clone());
            };
            if message.role != Role::User {
                return Some(message.clone());
            }
            let mut changed = false;
            let mut stripped = Vec::with_capacity(blocks.len());
            for block in blocks {
                match block {
                    ContentBlock::Text {
                        text,
                        provider_metadata,
                    } => match strip_merged_injection_text(text, &injected_texts) {
                        Some(rest) => {
                            changed = true;
                            if !rest.is_empty() {
                                stripped.push(ContentBlock::Text {
                                    text: rest,
                                    provider_metadata: provider_metadata.clone(),
                                });
                            }
                        }
                        None => stripped.push(block.clone()),
                    },
                    other => stripped.push(other.clone()),
                }
            }
            if !changed {
                return Some(message.clone());
            }
            if stripped.is_empty() {
                return None;
            }
            let content = MessageContent::Blocks(stripped);
            let key = coalesced_content_key(&content);
            if let Some(original) = session_before.iter().rev().find(|original| {
                original.role == message.role && coalesced_content_key(&original.content) == key
            }) {
                return Some(original.clone());
            }
            Some(Message {
                content,
                ..message.clone()
            })
        })
        .collect()
}

/// `text` with every injection in `injected` removed, or `None` when it holds none.
///
/// Session repair merges a user message into the one before it by appending its blocks and joining adjacent text blocks with a blank line, so a merged injection is the whole text, its start followed by `\n\n`, its end preceded by `\n\n`, or a run between two `\n\n` separators.
/// Only those positions are cut, so text that merely mentions an injection's content is left alone.
fn strip_merged_injection_text(text: &str, injected: &[String]) -> Option<String> {
    let mut current = text.to_string();
    let mut changed = false;
    loop {
        let mut cut = None;
        for injection in injected {
            if current == *injection {
                cut = Some(String::new());
            } else if let Some(rest) = current.strip_prefix(&format!("{injection}\n\n")) {
                cut = Some(rest.to_string());
            } else if let Some(rest) = current.strip_suffix(&format!("\n\n{injection}")) {
                cut = Some(rest.to_string());
            } else {
                let inner = format!("\n\n{injection}\n\n");
                if let Some(at) = current.find(&inner) {
                    cut = Some(format!(
                        "{}\n\n{}",
                        &current[..at],
                        &current[at + inner.len()..]
                    ));
                }
            }
            if cut.is_some() {
                break;
            }
        }
        match cut {
            Some(rest) => {
                current = rest;
                changed = true;
            }
            None => break,
        }
    }
    changed.then_some(current)
}

/// `content` as the block sequence session repair would leave it: text runs joined with a blank line, other blocks serialized as they are.
///
/// Lets a message restored from a merge be recognised in the pre-merge session whether it was stored as `Text` or as `Blocks`.
fn coalesced_content_key(content: &MessageContent) -> Vec<serde_json::Value> {
    let blocks: &[ContentBlock] = match content {
        MessageContent::Text(text) => return vec![serde_json::Value::String(text.clone())],
        MessageContent::Blocks(blocks) => blocks,
    };
    let mut key: Vec<serde_json::Value> = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            ContentBlock::Text { text, .. } => match key.last_mut() {
                Some(serde_json::Value::String(run)) => {
                    run.push_str("\n\n");
                    run.push_str(text);
                }
                _ => key.push(serde_json::Value::String(text.clone())),
            },
            other => key.push(serde_json::to_value(other).unwrap_or(serde_json::Value::Null)),
        }
    }
    key
}

/// The current turn (`session.messages[new_messages_start..]`) in serialized form, so it can be found again after the history is rewritten.
///
/// `None` when a message fails to serialize; callers then fall back to treating the turn as unknown.
fn current_turn_snapshot(
    session: &Session,
    new_messages_start: usize,
) -> Option<Vec<serde_json::Value>> {
    let start = new_messages_start.min(session.messages.len());
    session.messages[start..]
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            warn!(%error, "Failed to identify current-turn boundary before rewriting history");
        })
        .ok()
}

/// Start index of the last occurrence of `turn` as a contiguous window of `history`.
///
/// An empty turn starts at the end of the history.
fn locate_current_turn(turn: &[serde_json::Value], history: &[Message]) -> Option<usize> {
    if turn.is_empty() {
        return Some(history.len());
    }
    let history_json = history
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            warn!(%error, "Failed to identify rewritten current-turn boundary");
        })
        .ok()?;
    history_json
        .windows(turn.len())
        .rposition(|window| window == turn)
}

/// Where the current turn starts in `history` after `session.messages` was rewritten mid-turn: by the inline context compressor, or by the repair that runs before a `max_iterations` exit saves the session.
///
/// Both rewrites keep the end of the session verbatim, so the whole turn is normally found as a window.
/// A turn longer than the compressor's tail is partly summarised away; only its surviving suffix is then new, because the summarised head now lives in the summary message and must not be re-appended to the canonical session or re-memorized.
/// Without this the pre-rewrite index survives into `AgentLoopResult.new_messages_start`, where it either points past the end (nothing is appended to the canonical session) or into older history (earlier turns are appended again).
fn current_turn_start_after_rewrite(
    turn: Option<&[serde_json::Value]>,
    history: &[Message],
    previous_start: usize,
) -> usize {
    let Some(turn) = turn else {
        return previous_start.min(history.len());
    };
    if let Some(start) = locate_current_turn(turn, history) {
        return start;
    }
    let history_json: Vec<Option<serde_json::Value>> = history
        .iter()
        .map(|msg| serde_json::to_value(msg).ok())
        .collect();
    let at = |index: usize| history_json.get(index).and_then(Option::as_ref);
    // The working copy can differ from `session.messages` inside the turn: the context guard truncates oversized tool results in the working copy only, so a long turn may no longer match as a whole window.
    // Its first message is the inbound user message, which the guard never touches, and the assistant reply right after it is not a tool result either; when that pair survived, everything from it to the end is the turn.
    // Requiring the pair rather than the prompt alone keeps an earlier turn that happened to send the same prompt from being taken for this one.
    if let [head, second, ..] = turn {
        if let Some(start) = (0..history_json.len())
            .rev()
            .find(|&i| at(i) == Some(head) && at(i + 1) == Some(second))
        {
            return start;
        }
    }
    // Otherwise match the turn from the back, stopping at the first message that is gone: whatever came before it was summarised or dropped along with it.
    // Later messages need not be contiguous, because working-copy nudges the rewrite persisted sit between or after them and belong to the same turn.
    let mut cursor = history.len();
    let mut first_survivor = turn.len();
    for (index, wanted) in turn.iter().enumerate().rev() {
        match history_json[..cursor]
            .iter()
            .rposition(|msg| msg.as_ref() == Some(wanted))
        {
            Some(found) => {
                cursor = found;
                first_survivor = index;
            }
            None => break,
        }
    }
    if first_survivor == 0 {
        return cursor;
    }
    // The one turn message a rewrite reshapes rather than drops is the prompt: repair merges adjacent user messages, so the prompt can be folded together with the time message after it or into a user message before it.
    // It then lives on as a contiguous run of the content blocks of the user message right before the survivors, and that message is where the turn starts.
    if first_survivor == 1
        && cursor
            .checked_sub(1)
            .is_some_and(|i| user_message_absorbed(&history[i], &turn[0]))
    {
        return cursor - 1;
    }
    if first_survivor < turn.len() {
        return cursor;
    }
    warn!(
        turn_len = turn.len(),
        "Current turn not found in rewritten history; treating it as fully summarised"
    );
    history.len()
}

/// Whether `merged` is a user message that session repair produced by merging `prompt` (a serialized user message) with an adjacent user message.
///
/// Repair appends the second message's blocks to the first and then coalesces adjacent text blocks with a blank line between them, so the prompt's text survives at the start of the merged text (merged with what followed it), at its end (merged into what preceded it), or between two blank-line separators, and its non-text blocks (images) survive as a contiguous run.
/// Matching on the separators, rather than on a substring, keeps a summary that merely quotes the prompt from being taken for it.
fn user_message_absorbed(merged: &Message, prompt: &serde_json::Value) -> bool {
    let Ok(prompt) = serde_json::from_value::<Message>(prompt.clone()) else {
        return false;
    };
    if merged.role != Role::User || prompt.role != Role::User {
        return false;
    }
    let non_text_blocks = |content: &MessageContent| -> Vec<Option<serde_json::Value>> {
        match content {
            MessageContent::Text(_) => Vec::new(),
            MessageContent::Blocks(blocks) => blocks
                .iter()
                .filter(|block| !matches!(block, ContentBlock::Text { .. }))
                .map(|block| serde_json::to_value(block).ok())
                .collect(),
        }
    };
    let prompt_text = prompt.content.text_content();
    let prompt_blocks = non_text_blocks(&prompt.content);
    if prompt_text.is_empty() && prompt_blocks.is_empty() {
        return false;
    }
    let merged_text = merged.content.text_content();
    let text_absorbed = prompt_text.is_empty()
        || merged_text == prompt_text
        || merged_text.starts_with(&format!("{prompt_text}\n\n"))
        || merged_text.ends_with(&format!("\n\n{prompt_text}"))
        || merged_text.contains(&format!("\n\n{prompt_text}\n\n"));
    let blocks_absorbed = prompt_blocks.is_empty()
        || (prompt_blocks.iter().all(Option::is_some)
            && non_text_blocks(&merged.content)
                .windows(prompt_blocks.len())
                .any(|window| window == prompt_blocks.as_slice()));
    text_absorbed && blocks_absorbed
}

/// Apply an engine compaction result to the session and rebuild the LLM working copy from it.
///
/// `kept_messages` must come from `compaction_history(session)`, never from the working copy, so nothing injected per turn is persisted.
/// The working copy is rebuilt as `injections.head`, then the compacted history with `injections.time_msg` placed right after the first message of the current turn, then any working-only tail.
fn apply_context_compaction(
    session: &mut Session,
    messages: &mut Vec<Message>,
    new_messages_start: &mut usize,
    summary: String,
    kept_messages: Vec<Message>,
    injections: &TurnInjections,
) {
    let tail = working_only_tail(
        messages,
        session.messages.last(),
        injections.time_msg.as_ref(),
    );
    let previous_new_messages_start = (*new_messages_start).min(session.messages.len());
    let current_turn = &session.messages[previous_new_messages_start..];
    let current_turn_json = current_turn_snapshot(session, *new_messages_start);

    let mut compacted = Vec::with_capacity(kept_messages.len() + usize::from(!summary.is_empty()));
    if !summary.is_empty() {
        compacted.push(Message {
            role: Role::User,
            content: MessageContent::Text(format!(
                "[Context compaction summary] Earlier conversation turns were summarised to \
                 preserve context space. Summary of removed messages: {summary}"
            )),
            pinned: false,
            timestamp: None,
        });
    }
    compacted.extend(kept_messages);

    let compacted_new_messages_start = current_turn_json
        .as_deref()
        .and_then(|turn| locate_current_turn(turn, &compacted))
        .unwrap_or_else(|| {
            // A custom context engine may omit or rewrite the current turn.
            // Keep it in persistent history and in the next LLM request rather
            // than letting a stale pre-compaction boundary hide or lose it.
            // Any rewritten copy of a current-turn tool call left in `compacted` is dropped first: appending the turn next to it would send the same tool_use id twice, which strict providers reject.
            let turn_ids: std::collections::BTreeSet<&str> =
                current_turn.iter().flat_map(tool_ids_of).collect();
            if !turn_ids.is_empty() {
                compacted.retain(|m| !tool_ids_of(m).any(|id| turn_ids.contains(id)));
            }
            let start = compacted.len();
            compacted.extend_from_slice(current_turn);
            start
        });

    // The kernel's compaction path audits its kept window before saving it; this in-turn path installs the engine's window directly, and nothing between here and the request builder repairs it unless an overflow recovery also fires (#8545).
    // A window cut inside a tool cycle opens with ToolResults whose calls were summarised away, which strict providers reject with a non-retryable 400.
    // Only the history before the current turn is repaired, so the turn boundary located above stays exact, and only when it is actually broken, so a clean window keeps its message shape.
    let (history, current_turn_messages) = compacted.split_at(compacted_new_messages_start);
    let (compacted, compacted_new_messages_start) =
        if crate::session_repair::has_orphaned_tool_results(history) {
            let (repaired, stats) = crate::session_repair::validate_and_repair_with_stats(history);
            warn!(
                orphaned_results_removed = stats.orphaned_results_removed,
                results_reordered = stats.results_reordered,
                synthetic_results_inserted = stats.synthetic_results_inserted,
                messages_merged = stats.messages_merged,
                "Context compaction left a split tool cycle in the kept window; repaired it before the next request"
            );
            let start = repaired.len();
            let mut joined = repaired;
            joined.extend_from_slice(current_turn_messages);
            (joined, start)
        } else {
            (compacted, compacted_new_messages_start)
        };

    let mut rebuilt = Vec::with_capacity(injections.head.len() + compacted.len() + 1 + tail.len());
    rebuilt.extend(injections.head.iter().cloned());
    let history_offset = rebuilt.len();
    rebuilt.extend(compacted.iter().cloned());
    if let Some(time_msg) = &injections.time_msg {
        let at = history_offset + (compacted_new_messages_start + 1).min(compacted.len());
        rebuilt.insert(at, time_msg.clone());
    }
    rebuilt.extend(tail);

    session.set_messages(compacted);
    *messages = rebuilt;
    *new_messages_start = compacted_new_messages_start;
    // #4971: drop file_read dedup state — the bodies its stubs referenced have been summarised away.
    crate::context_compressor::reset_post_compression_side_state(session.id);
}

/// Maximum consecutive iterations where every executed tool failed before
/// the loop exits with `RepeatedToolFailures`. Catches expensive wheel-spinning
/// when the LLM cannot fix a tool call (bad auth, permanent 404, etc.).
const MAX_CONSECUTIVE_ALL_FAILED: u32 = 3;

/// Marker included in timeout error messages when partial output was delivered.
/// Used by channel_bridge to detect this case without fragile string matching.
pub const TIMEOUT_PARTIAL_OUTPUT_MARKER: &str = "[partial_output_delivered]";

/// Strips control chars and caps length to bound metric cardinality.
fn sanitize_agent_label(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(64).collect()
}

/// Maps the loop result to a stable metric `reason` label; no `empty_response` branch (empty replies retry in-loop and land on `completed`).
fn classify_exit_reason(result: &LibreFangResult<AgentLoopResult>) -> &'static str {
    match result {
        Ok(r) => classify_ok_outcome(r),
        Err(e) => classify_error_reason(e),
    }
}

/// Stable label for a turn that ended with a result, shared by the exit counter and the cache metric so the two cannot drift.
///
/// `#8556`: the loop returns `Ok` when it exhausts its iteration budget and delivers the best-so-far text, so without the cap arm the `max_iterations` reason would never be counted again; the flag is the only thing that distinguishes a capped turn from an ordinary completed one.
/// `silent` covers the exits whose reply is thrown away (no-reply, cascade-leak, progress-leak) and the session interrupt.
pub(super) fn classify_ok_outcome(result: &AgentLoopResult) -> &'static str {
    if result.silent {
        "silent"
    } else if result.hit_iteration_cap {
        "max_iterations"
    } else if result.truncated_by_continuation {
        "max_continuation"
    } else {
        "completed"
    }
}

/// Stable label for a failed turn, shared by the exit counter and the cache metric so the two cannot drift.
fn classify_error_reason(e: &LibreFangError) -> &'static str {
    match e {
        LibreFangError::MaxIterationsExceeded(_) => "max_iterations",
        LibreFangError::RepeatedToolFailures { .. } => "repeated_tool_failures",
        LibreFangError::ContentFiltered { .. } => "content_filtered",
        LibreFangError::Internal(msg)
            if msg.starts_with(crate::loop_guard::CIRCUIT_BREAKER_MSG_PREFIX) =>
        {
            "circuit_break"
        }
        _ => "error",
    }
}

/// Increments the exit counter exactly once — called only by the instrumented wrappers, never from within the loop.
fn record_agent_loop_exit(agent: &str, result: &LibreFangResult<AgentLoopResult>) {
    metrics::counter!(
        "librefang_agent_loop_exits_total",
        "agent" => sanitize_agent_label(agent),
        "reason" => classify_exit_reason(result),
    )
    .increment(1);
}

/// Notify the stream consumer that the LLM has finished producing text for
/// this turn so the UI can unblock input before the agent loop's remaining
/// post-processing (session persistence, proactive memory extraction) lands
/// the final `response` event. Fire-and-forget: send failures are ignored
/// because a disconnected consumer is not fatal to the turn.
async fn signal_response_complete(tx: &mpsc::Sender<StreamEvent>) {
    let _ = tx
        .send(StreamEvent::PhaseChange {
            phase: PHASE_RESPONSE_COMPLETE.to_string(),
            detail: None,
        })
        .await;
}

fn max_tokens_response_text(response: &crate::llm_driver::CompletionResponse) -> String {
    let text = response.text();
    if text.trim().is_empty() {
        "[Partial response — token limit reached with no text output.]".to_string()
    } else {
        text
    }
}

/// Render a `TaskCompletionEvent` as the human-readable system text the
/// agent loop injects into the session when the kernel reports an async
/// task is done. Refs #4983 (step 2).
pub(super) fn format_task_completion_text(
    event: &librefang_types::task::TaskCompletionEvent,
) -> String {
    use librefang_types::task::{TaskKind, TaskStatus};
    let kind_str = match &event.handle.kind {
        TaskKind::Workflow { run_id } => format!("workflow (run {run_id})"),
        TaskKind::Delegation { agent_id, .. } => format!("delegation to agent {agent_id}"),
        TaskKind::Process { pid } => format!("process (pid {pid})"),
    };
    let status_str = match &event.status {
        TaskStatus::Completed(value) => {
            let rendered = value.to_string();
            // When the delegation spawn spilled the result to the artifact
            // store, surface the real handle so the caller can read the
            // full content instead of receiving a truncated preview that
            // provokes a hallucinated hash.
            if let Some(handle) = value.get("artifact_handle").and_then(|v| v.as_str()) {
                let preview = librefang_types::truncate_str(&rendered, 300);
                format!(
                    "completed (full result spilled). Preview: {preview}\nUse read_artifact(\"{handle}\") to read the complete response.",
                )
            } else {
                format!("completed. Output: {rendered}")
            }
        }
        TaskStatus::Failed(msg) => {
            let preview = librefang_types::truncate_str(msg, 300);
            format!("failed: {preview}")
        }
        TaskStatus::Cancelled => "cancelled".to_string(),
        // The kernel only emits Completed / Failed / Cancelled in
        // `TaskCompletionEvent`s; Pending / Running stay on the registry
        // side and are observable via separate query APIs. Surface them
        // here as a defensive fallback rather than panicking — a future
        // additive variant in the executor should not blow up the loop.
        TaskStatus::Pending => "pending (unexpected in completion event)".to_string(),
        TaskStatus::Running => "running (unexpected in completion event)".to_string(),
    };
    format!(
        "[System] [ASYNC_RESULT] task {id} ({kind}) {status}",
        id = event.handle.id,
        kind = kind_str,
        status = status_str,
    )
}

fn fire_hook_best_effort(
    hook_reg: Option<&crate::hooks::HookRegistry>,
    ctx: &crate::hooks::HookContext<'_>,
) {
    if let Some(hook_reg) = hook_reg {
        if let Err(err) = hook_reg.fire(ctx) {
            warn!(
                event = ?ctx.event,
                agent = ctx.agent_name,
                error = %err,
                "Hook failed in best-effort path"
            );
        }
    }
}

fn recall_or_default<T, E>(result: Result<T, E>, warning: &str) -> T
where
    T: Default,
    E: std::fmt::Display,
{
    match result {
        Ok(value) => value,
        Err(err) => {
            warn!(error = %err, "{}", warning);
            T::default()
        }
    }
}

/// Distinguishes system-fired turns from real human ones in the user
/// message itself. The kernel synthesises a `SenderContext` with
/// `channel = "cron"` or `"autonomous"` for scheduled / loop fires, but
/// the user message that reaches the LLM is otherwise indistinguishable
/// from a real human turn. The model has been observed answering a
/// scheduled trigger as if a person had asked, then conflating that
/// response with the next real human request that arrives.
///
/// Returns a typed marker prepended to the user message so the LLM can
/// distinguish "this came from a cron job" from "this came from a person".
/// The string is stable so few-shot examples and persona rules can
/// reference it explicitly. Returns `None` for human-driven channels so
/// 1:1 chats and API calls keep their existing un-prefixed message shape.
///
/// **Prompt cache safety**: the marker is byte-stable per channel (no
/// clock or PID interpolation) and only mutates the *current* user
/// message tail — historical session bytes are not rewritten. This is the
/// distinction the `build_sender_prefix` carve-out below cares about:
/// dynamic per-turn names like a Web-UI display would invalidate the
/// cache; a fixed channel-keyed marker does not.
fn build_automation_marker_prefix(sender_channel: Option<&str>) -> Option<&'static str> {
    match sender_channel {
        Some("cron") => Some("[Scheduled trigger]\n"),
        Some("autonomous") => Some("[Autonomous trigger]\n"),
        _ => None,
    }
}

/// Build the `[sender]: message` prefix for a user turn.
///
/// Emits a sanitized prefix when a real human sender identity is available
/// (group chat, channel DM with display_name / user_id). Returns `None` when:
/// - No identity available (no `sender_display_name`, no `sender_user_id`), OR
/// - Channel is a kernel-internal / dashboard surface where the synthesized
///   `display_name` is a placeholder, not a real user identity (`webui`,
///   `cron`, `autonomous`). Adding `[Web UI]: ` / `[cron]: ` to every
///   message there would be noise and would invalidate the provider prompt
///   cache by mutating the user-message body each turn.
///
/// The prefix is applied AFTER PII filtering to prevent display names that look like emails
/// or phone numbers from being redacted into the message content.
fn build_sender_prefix(manifest: &AgentManifest, sender_user_id: Option<&str>) -> Option<String> {
    let channel = manifest
        .metadata
        .get("sender_channel")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if crate::channel_registry::is_system_channel(channel) {
        return None;
    }
    let raw = manifest
        .metadata
        .get("sender_display_name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or(sender_user_id)?;
    Some(format!("[{}]: ", sanitize_sender_label(raw)))
}

/// Replace every `Image` / `ImageFile` content block in `messages` with a
/// short text placeholder, leaving all other blocks and messages untouched
/// (#6010).
///
/// Called only when the target model has no vision support. Text-only
/// OpenAI-compatible models reject image content parts with HTTP 400
/// (`unknown variant image_url, expected text`), which previously broke any
/// channel/sidecar bot whose default agent ran a text-only model the moment a
/// user sent a photo. Redacting upstream of the driver covers *every* entry
/// path (WebUI, channels, sidecars, triggers), not just the OpenAI driver.
///
/// For `ImageFile` blocks (which reference the image by on-disk path) the placeholder keeps that path, so a text-only agent can still read or attach the raw file even though it can't see the pixels.
/// The inline base64 `Image` variant has no path to keep.
///
/// Pure function apart from the `WARN`: the caller passes a clone, so the live session history is
/// never mutated and the vision path stays byte-identical to before.
///
/// # Observability
///
/// Removing a user's image from a request is a lossy, invisible-to-the-user edit, so it emits a
/// `WARN` naming the model and the number of blocks replaced whenever it actually replaces one
/// (refs #7957). The original complaint in that issue was not only that the wrong models were
/// stripped — it was that nothing anywhere said an image had been dropped, so an operator watching
/// a vision-capable model answer from a filename had nothing to grep for. A model that genuinely
/// has no vision support still gets its images redacted; it now says so once per turn.
/// The no-image case stays silent, because the redaction never happened.
pub(super) fn redact_images_for_text_only(mut messages: Vec<Message>, model: &str) -> Vec<Message> {
    let mut redacted = 0usize;
    for msg in &mut messages {
        if let MessageContent::Blocks(blocks) = &mut msg.content {
            for block in blocks.iter_mut() {
                let replacement = match block {
                    ContentBlock::ImageFile { path, .. } => Some(format!(
                        "[image omitted: model `{model}` has no vision support. \
                         The image file is on disk at {path} — read or attach it directly if you need its contents.]"
                    )),
                    ContentBlock::Image { .. } => {
                        Some(format!("[image omitted: model `{model}` has no vision support]"))
                    }
                    _ => None,
                };
                if let Some(text) = replacement {
                    *block = ContentBlock::Text {
                        text,
                        provider_metadata: None,
                    };
                    redacted += 1;
                }
            }
        }
    }
    if redacted > 0 {
        tracing::warn!(
            model = %model,
            images_redacted = redacted,
            "stripped image content from the request: `{model}` is declared text-only (by its registry \
             entry, an operator override, or the provider's own model listing), so the model receives a \
             placeholder instead of the picture. \
             If it can in fact see images, declare that — `PUT /api/models/overrides/{{provider}}:{model}` \
             with `supports_vision: true`, or the vision toggle in the dashboard's model drawer."
        );
    }
    messages
}

/// Run the agent execution loop for a single user message.
///
/// This is the core of LibreFang: it loads session context, recalls memories,
/// runs the LLM in a tool-use loop, and saves the updated session.
#[allow(clippy::too_many_arguments)]
// `level = "warn"` (not the default `info`) so the daemon's baseline filter
// (`librefang_runtime=warn` in `init_tracing_stderr`) keeps this span alive.
// At INFO the span gets filtered out before it's ever created, and every
// WARN/ERROR event inside the loop loses its parent context — including the
// `agent.id` / `session.id` fields, which is the whole point of instrumenting.
// The span itself does not emit a log line; the level only gates creation.
#[instrument(level = "warn", skip_all, fields(agent.name = %manifest.name, agent.id = %session.agent_id, session.id = %session.id))]
pub async fn run_agent_loop(
    manifest: &AgentManifest,
    user_message: &str,
    session: &mut Session,
    memory: &MemorySubstrate,
    driver: Arc<dyn LlmDriver>,
    available_tools: &[ToolDefinition],
    kernel: Option<Arc<dyn KernelHandle>>,
    skill_registry: Option<&SkillRegistry>,
    mcp_connections: Option<&tokio::sync::Mutex<Vec<McpConnection>>>,
    web_ctx: Option<&WebToolsContext>,
    browser_ctx: Option<&crate::browser::BrowserManager>,
    embedding_driver: Option<&(dyn EmbeddingDriver + Send + Sync)>,
    workspace_root: Option<&Path>,
    on_phase: Option<&PhaseCallback>,
    media_engine: Option<&crate::media_understanding::MediaEngine>,
    media_drivers: Option<&crate::media::MediaDriverCache>,
    tts_engine: Option<&crate::tts::TtsEngine>,
    docker_config: Option<&librefang_types::config::DockerSandboxConfig>,
    hooks: Option<&crate::hooks::HookRegistry>,
    context_window_tokens: Option<usize>,
    process_manager: Option<&crate::process_manager::ProcessManager>,
    checkpoint_manager: Option<Arc<CheckpointManager>>,
    process_registry: Option<&crate::process_registry::ProcessRegistry>,
    user_content_blocks: Option<Vec<ContentBlock>>,
    proactive_memory: Option<Arc<librefang_memory::ProactiveMemoryStore>>,
    context_engine: Option<&dyn ContextEngine>,
    pending_messages: Option<&tokio::sync::Mutex<mpsc::Receiver<AgentLoopSignal>>>,
    opts: &LoopOptions,
) -> LibreFangResult<AgentLoopResult> {
    let agent_label = manifest.name.clone();
    // T3.3: the capture kernel and the turn's wall-clock start have to outlive
    // the inner loop, which consumes the handle.
    let capture_kernel = kernel.clone();
    let turn_started = std::time::SystemTime::now();
    // Scope the canvas task-locals from the resolved config so `canvas_present`
    // honours `[canvas] max_html_bytes` / `allowed_tags` instead of always
    // falling back to its hardcoded defaults (#6441 follow-up). `None` →
    // `CanvasConfig::default()` (512 KiB, empty allowlist → built-in tags).
    let canvas_cfg = opts.canvas_config.clone().unwrap_or_default();
    let canvas_tags = std::sync::Arc::new(canvas_cfg.allowed_tags);
    let inner = run_agent_loop_inner(
        manifest,
        user_message,
        session,
        memory,
        driver,
        available_tools,
        kernel,
        skill_registry,
        mcp_connections,
        web_ctx,
        browser_ctx,
        embedding_driver,
        workspace_root,
        on_phase,
        media_engine,
        media_drivers,
        tts_engine,
        docker_config,
        hooks,
        context_window_tokens,
        process_manager,
        checkpoint_manager,
        process_registry,
        user_content_blocks,
        proactive_memory,
        context_engine,
        pending_messages,
        opts,
    );
    let result = crate::tool_runner::CANVAS_MAX_BYTES
        .scope(
            canvas_cfg.max_html_bytes,
            crate::tool_runner::CANVAS_ALLOWED_TAGS.scope(canvas_tags, inner),
        )
        .await;
    record_agent_loop_exit(&agent_label, &result);
    // The cache line keeps the agent id the event has always carried; the counter uses the readable name.
    end_turn::log_cache_metrics_on_exit(&session.agent_id.0.to_string(), &result);
    // T3.3: an incognito turn is documented as never persisted, so it neither
    // contributes a sweep nor consumes a flag a concurrent turn set.
    if !opts.incognito {
        let shell_ran = crate::artifact_capture::take_shell_ran(session.id);
        if let (Some(capture_kernel), Some(root)) = (capture_kernel.as_ref(), workspace_root) {
            crate::artifact_capture::sweep_turn_artifacts(
                capture_kernel,
                session.id,
                root,
                turn_started,
                shell_ran,
            )
            .await;
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_agent_loop_inner(
    manifest: &AgentManifest,
    user_message: &str,
    session: &mut Session,
    memory: &MemorySubstrate,
    driver: Arc<dyn LlmDriver>,
    available_tools: &[ToolDefinition],
    kernel: Option<Arc<dyn KernelHandle>>,
    skill_registry: Option<&SkillRegistry>,
    mcp_connections: Option<&tokio::sync::Mutex<Vec<McpConnection>>>,
    web_ctx: Option<&WebToolsContext>,
    browser_ctx: Option<&crate::browser::BrowserManager>,
    embedding_driver: Option<&(dyn EmbeddingDriver + Send + Sync)>,
    workspace_root: Option<&Path>,
    on_phase: Option<&PhaseCallback>,
    media_engine: Option<&crate::media_understanding::MediaEngine>,
    media_drivers: Option<&crate::media::MediaDriverCache>,
    tts_engine: Option<&crate::tts::TtsEngine>,
    docker_config: Option<&librefang_types::config::DockerSandboxConfig>,
    hooks: Option<&crate::hooks::HookRegistry>,
    context_window_tokens: Option<usize>,
    process_manager: Option<&crate::process_manager::ProcessManager>,
    checkpoint_manager: Option<Arc<CheckpointManager>>,
    process_registry: Option<&crate::process_registry::ProcessRegistry>,
    user_content_blocks: Option<Vec<ContentBlock>>,
    proactive_memory: Option<Arc<librefang_memory::ProactiveMemoryStore>>,
    context_engine: Option<&dyn ContextEngine>,
    pending_messages: Option<&tokio::sync::Mutex<mpsc::Receiver<AgentLoopSignal>>>,
    opts: &LoopOptions,
) -> LibreFangResult<AgentLoopResult> {
    info!(agent = %manifest.name, "Starting agent loop");

    // Wall-clock start of the turn, used by the iteration-cap exit to report a
    // real `latency_ms` (#8556 review P7). Ordinary exits leave `latency_ms`
    // at 0 because the kernel overwrites it after the loop; the cap exit
    // reports its own so a direct runtime caller sees a real figure.
    let turn_start = Instant::now();

    // Start index of new messages added during this turn. Initialized to
    // current session length so early returns (before the user message is
    // pushed) expose an empty slice to callers. Updated after
    // safe_trim_messages to point at the post-trim position of the just-
    // pushed user message (len-1) so slicing stays in-bounds even when the
    // trim drains deeper than (len - DEFAULT_MAX_HISTORY_MESSAGES). Fixes #2067.
    let mut new_messages_start = session.messages.len();

    // Early return if driver is not configured
    if !driver.is_configured() {
        return Ok(AgentLoopResult {
            queued: None,
            hit_iteration_cap: false,
            truncated_by_continuation: false,
            silent: true,
            provider_not_configured: true,
            new_messages_start,
            ..Default::default()
        });
    }

    // Gateway-level safety-net compression (#4972). Runs before any prompt
    // build / first LLM call: catches sessions that grew between turns
    // (overnight channel backlog, cron output piling up) and have already
    // exceeded the context window before the agent-level compactor would
    // ever get a chance to fire. No-op when the session is under threshold,
    // when ctx_window is unknown, or when the kernel did not enable it.
    if let (Some(cfg), Some(ctx_window)) = (
        opts.gateway_compression.as_ref(),
        context_window_tokens.filter(|w| *w > 0),
    ) {
        let ctx_window_u32: u32 = ctx_window.try_into().unwrap_or(u32::MAX);
        let report =
            crate::gateway_compression::apply_if_needed(&mut session.messages, ctx_window_u32, cfg);
        if report.mutated() {
            // `new_messages_start` is recomputed unconditionally in
            // `prepare_messages` (set to `session.messages.len() - 1`
            // after `safe_trim_messages` runs), so no fixup is needed
            // here — the gateway prune only narrows the prior history
            // and the just-pushed user message hasn't been added yet.
            session.mark_messages_mutated();
            info!(
                agent = %manifest.name,
                session_id = %session.id,
                tokens_before = report.tokens_before,
                tokens_after = report.tokens_after,
                tool_results_stubbed = report.tool_results_stubbed,
                tool_result_bytes_elided = report.tool_result_bytes_elided,
                messages_dropped = report.messages_dropped,
                "Gateway compression pruned session before agent loop (#4972)"
            );
        } else if report.fired {
            // Fired but nothing pruned (e.g. entirely pinned history). The
            // LLM compactor's summarisation is the only remedy.
            tracing::warn!(
                agent = %manifest.name,
                session_id = %session.id,
                tokens_before = report.tokens_before,
                "Gateway compression fired but could not prune (entirely pinned?)"
            );
        }
    }

    let PromptExperimentSelection {
        experiment_context,
        running_experiment,
    } = select_running_experiment(manifest, session, kernel.as_ref(), false);

    // Extract hand-allowed env vars from manifest metadata (set by kernel for hand settings)
    let hand_allowed_env: Vec<String> = manifest
        .metadata
        .get("hand_allowed_env")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    // Lazy tool loading (issue #3044). Default ON — the LLM gets a trimmed
    // "always native" toolset plus `tool_load` / `tool_search`, and pays a
    // per-turn round-trip to pull in any other schema it wants. Set
    // `lazy_tools = false` in manifest.metadata to restore eager mode.
    let lazy_tools = manifest_lazy_tools(manifest);
    let mut session_loaded_tools: Vec<ToolDefinition> = Vec::new();

    // Extract sender context from manifest metadata (set by kernel for per-sender
    // trust and channel-specific tool authorization).
    let sender_user_id: Option<String> = manifest
        .metadata
        .get("sender_user_id")
        .and_then(|v| v.as_str())
        .map(String::from);
    let sender_channel: Option<String> = manifest
        .metadata
        .get("sender_channel")
        .and_then(|v| v.as_str())
        .map(String::from);
    // Platform conversation id (chat_id / group id) stamped by the
    // kernel alongside sender_user_id + sender_channel for the
    // approval-flow group-chat support (see
    // `librefang-kernel/src/kernel/messaging.rs` stamp site). Falls
    // back to None for pre-PR producers; the approval-resume path
    // (DeferredToolExecution.chat_id) treats None the same as the
    // DM-coincides case and routes via sender_id, so the missing
    // chat_id is non-regressive.
    let sender_chat_id: Option<String> = manifest
        .metadata
        .get("sender_chat_id")
        .and_then(|v| v.as_str())
        .map(String::from);
    // #6443: the bot account / tenant this turn arrived on, stamped by the
    // kernel from the inbound `SenderContext.account_id`. Threaded into
    // `channel_send` so it can reject a cross-account (cross-tenant) dispatch.
    let sender_account_id: Option<String> = manifest
        .metadata
        .get(librefang_types::agent::SENDER_ACCOUNT_ID_METADATA_KEY)
        .and_then(|v| v.as_str())
        .map(String::from);
    // #5227: chat-qualified scope stamped by the kernel alongside
    // `sender_channel`. Production callers go through `messaging.rs`
    // (`compose_sender_scope` / `for_sender_scope`) which stamps both
    // fields atomically; agents driven from channel adapters
    // therefore always carry the disambiguated scope.
    //
    // Fall back to `sender_channel` for backward compatibility with
    // any caller still synthesizing manifests without going through
    // those kernel inject sites (tests, fuzzers, hot-path bypasses).
    // The fallback keeps the bare-channel behaviour the original
    // #5227 fix shipped: the post-filter still applies on those
    // paths, but on split-channel adapters (telegram / slack / discord
    // — where `sender_channel` is just the platform name and the chat
    // id lives in a separate metadata field) the scope string is
    // ambiguous between a group and a DM with the same peer. New
    // call sites should always set `sender_chat_scope` explicitly;
    // grep for `compose_sender_scope` for the canonical pattern.
    let sender_chat_scope: Option<String> = manifest
        .metadata
        .get("sender_chat_scope")
        .and_then(|v| v.as_str())
        .map(String::from)
        .or_else(|| sender_channel.clone());

    let stable_prefix_mode = stable_prefix_mode_enabled(manifest);

    // #7605: the session this turn belongs to, when session-scoped memory recall is in effect for this agent.
    // Resolved once here so the recall (before the turn) and the memorize (after it) agree on the scope even if the manifest were hot-reloaded in between.
    let session_scope: Option<String> =
        session_recall_scope(manifest, session, proactive_memory.as_ref());

    let RecallSetup {
        memories,
        memories_used,
    } = setup_recalled_memories(RecallSetupContext {
        session,
        user_message,
        agent_name: &manifest.name,
        memory_read_allowed: manifest.capabilities.allows_own_memory_read(),
        memory,
        embedding_driver,
        proactive_memory: gated_proactive_memory_for_retrieve(manifest, proactive_memory.as_ref()),
        context_engine,
        sender_user_id: sender_user_id.as_deref(),
        sender_channel: sender_channel.as_deref(),
        sender_chat_scope: sender_chat_scope.as_deref(),
        session_scope: session_scope.as_deref(),
        kernel: kernel.as_ref(),
        stable_prefix_mode,
        streaming: false,
        opts,
    })
    .await;

    // Fire BeforePromptBuild hook
    let agent_id_str = session.agent_id.0.to_string();
    let ctx = crate::hooks::HookContext {
        agent_name: &manifest.name,
        agent_id: agent_id_str.as_str(),
        event: librefang_types::agent::HookEvent::BeforePromptBuild,
        data: serde_json::json!({
            "system_prompt": &manifest.model.system_prompt,
            "user_message": user_message,
        }),
    };
    fire_hook_best_effort(hooks, &ctx);

    let PromptSetup {
        system_prompt,
        memory_context_msg,
    } = build_prompt_setup(PromptSetupContext {
        manifest,
        session,
        kernel: kernel.as_ref(),
        experiment_context: experiment_context.as_ref(),
        running_experiment: running_experiment.as_ref(),
        memories: &memories,
        memory_fact_budget_percent: opts.memory_fact_budget_percent,
        stable_prefix_mode,
        streaming: false,
    });

    // Mutable collector for memories saved during this turn (populated by auto_memorize).
    let memories_saved: Vec<String> = Vec::new();
    // Mutable collector for memory conflicts detected during this turn.
    let memory_conflicts: Vec<librefang_types::memory::MemoryConflict> = Vec::new();

    // PII privacy filtering: extract config from manifest metadata.
    let privacy_config: librefang_types::config::PrivacyConfig = manifest
        .metadata
        .get("privacy")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let pii_filter = crate::pii_filter::PiiFilter::new(&privacy_config.redact_patterns);

    // Compute a sanitized `[sender]: ` prefix so the LLM can distinguish who said
    // what across multiple turns. Emitted for groups (#2262) and for channel DMs
    // with a real sender identity (#4666); skipped for dashboard / cron /
    // autonomous fires where `display_name` is a placeholder. The prefix is
    // applied AFTER PII filtering (see push_filtered_user_message) so display
    // names that look like emails/phones do not get redacted into the stored
    // content.
    let sender_prefix = build_sender_prefix(manifest, sender_user_id.as_deref());
    // Automation marker for cron / autonomous-loop fires so the model can
    // tell a scheduled trigger from a real human turn. Orthogonal to
    // `sender_prefix`: cron / autonomous channels are in the carve-out
    // above, so `sender_prefix` is None there and the combined form is
    // just the marker. The marker is byte-stable per channel and so does
    // not invalidate the provider prompt cache.
    let automation_marker = build_automation_marker_prefix(sender_channel.as_deref());
    let combined_prefix: Option<String> = match (automation_marker, sender_prefix.as_deref()) {
        (Some(m), Some(p)) => Some(format!("{m}{p}")),
        (Some(m), None) => Some(m.to_string()),
        (None, Some(p)) => Some(p.to_string()),
        (None, None) => None,
    };
    let effective_user_message = match &combined_prefix {
        Some(p) => format!("{p}{user_message}"),
        None => user_message.to_string(),
    };

    // Prompt injection guard: scan user message for injection attempts before
    // it reaches the LLM. Threats are logged and a warning prefix is prepended
    // to the message — the message itself is never silently dropped so users
    // are not confused by missing replies.
    let injection_prefix_storage;
    let (guarded_user_message, guarded_user_content_blocks) =
        if let Some(warning) = crate::injection_guard::scan_message(user_message) {
            warn!(
                event = "injection_guard",
                threats = ?warning.threat_ids,
                summary = %warning.summary,
                agent = %manifest.name,
                "Prompt injection indicators detected in user message"
            );
            let prefix = crate::injection_guard::warning_prefix(&warning);
            injection_prefix_storage = format!("{prefix}{user_message}");
            // For multimodal messages prepend the warning as an extra text block.
            let prefixed_blocks = user_content_blocks.map(|blocks| {
                let mut out = blocks;
                out.insert(
                    0,
                    ContentBlock::Text {
                        text: prefix,
                        provider_metadata: None,
                    },
                );
                out
            });
            (injection_prefix_storage.as_str(), prefixed_blocks)
        } else {
            // No injection detected — pass the original message through; the
            // storage binding is left unused on this branch.
            (user_message, user_content_blocks)
        };

    // Capability routing: an image bound for a model with no vision support is
    // described by the provider the resolved `[capabilities]` block nominates,
    // and the description is inserted next to the image. Done here — once, on
    // the inbound turn, before it enters history — rather than at the redaction
    // gate inside the loop, which would re-describe on every iteration.
    // No-op for vision-capable models and for turns without images.
    let guarded_user_content_blocks = media_routing::describe_images_for_text_only_model(
        guarded_user_content_blocks,
        manifest,
        kernel.as_ref(),
        media_engine,
    )
    .await;

    // Add the user message to session history.
    // When content blocks are provided (e.g. text + image from a channel),
    // use multimodal message format so the LLM receives the image for vision.
    push_filtered_user_message(
        session,
        guarded_user_message,
        guarded_user_content_blocks,
        &pii_filter,
        &privacy_config,
        combined_prefix.as_deref(),
    );

    // Persist the inbound message before the first LLM call. The turn can
    // die long before the first interim save (daemon restart, a provider
    // that hangs, a circuit breaker that opens) and a session that loses the
    // operator's message is the worst failure mode of all: the conversation
    // forgets what was asked, silently. Same guards as the interim save —
    // fork and incognito turns stay ephemeral even on mid-turn crashes.
    if !opts.is_fork && !opts.incognito {
        if let Err(e) = memory.save_session_async(session).await {
            warn!("Failed to save inbound message: {e}");
        }
    }

    let max_history = resolve_max_history(manifest, opts);
    let PreparedMessages {
        mut messages,
        new_messages_start: prepared_new_messages_start,
        repair_stats,
        mut injections,
    } = prepare_llm_messages(
        manifest,
        session,
        &effective_user_message,
        memory_context_msg,
        max_history,
    );
    log_repair_stats(manifest, session, &repair_stats);

    // Web search augmentation: generate search queries via LLM, search the web,
    // and inject results into context for models without tool/function calling.
    let web_search_echo_policy = kernel
        .as_ref()
        .map(|k| k.reasoning_echo_policy_for(&manifest.model.model))
        .unwrap_or_default();
    // Declared before the augment call so its query-generation LLM call is metered with the rest of the turn.
    let mut total_usage = TokenUsage::default();
    let (search_results, augment_usage) = web_search_augment(
        manifest,
        user_message,
        web_ctx,
        driver.as_ref(),
        &session.messages,
        web_search_echo_policy,
    )
    .await;
    accumulate_token_usage(&mut total_usage, &augment_usage);
    if let Some(search_results) = search_results {
        let search_msg = Message::user(format!(
            "[Web search results — use these to inform your response]\n{search_results}"
        ));
        messages.insert(0, search_msg.clone());
        injections.head.insert(0, search_msg);
    }

    let final_response;
    // Track the slot that actually served the most recent LLM call —
    // populated by `FallbackDriver` / `FallbackChain` on chain failover
    // (#4807 review nit 10). The kernel reads this off `AgentLoopResult`
    // and stamps the matching `UsageRecord.provider` so billing rolls
    // up against the slot that did the work.
    let mut last_actual_provider: Option<String> = None;
    // Model the last LLM call actually ran (#6134) — threaded into
    // `AgentLoopResult.actual_model` so the kernel records the real model.
    let mut last_actual_model: Option<String> = None;
    // Accumulate text content from intermediate tool_use iterations. A turn
    // that yields a tool_use response may also carry user-facing text (e.g.
    // "Looking that up for you..." before a memory_store call). Without this
    // buffer that text is lost when the final EndTurn iteration returns an
    // empty body and the empty-response guard takes over. See #fix-3074.
    let mut accumulated_text = String::new();

    new_messages_start = prepared_new_messages_start;
    // The fold's turn boundary lives in working-copy coordinates, which `new_messages_start` (a `session.messages` index) does not share — see `prior_tool_ids`.
    let pre_turn_tool_ids = prior_tool_ids(&messages);

    // Resolution order: per-agent manifest > operator LoopOptions > library default.
    let max_iterations = manifest
        .autonomous
        .as_ref()
        .map(|a| a.max_iterations)
        .or(opts.max_iterations)
        .unwrap_or(MAX_ITERATIONS);

    // Block-stall degrade threshold (#5979). See the streaming twin in
    // `run_streaming` for the full rationale. `.map` preserves the inner Option
    // so an explicit `None` stays disabled; a non-autonomous agent gets the
    // default-on behaviour.
    let block_stall_degrade_after: Option<u32> = manifest
        .autonomous
        .as_ref()
        .map(|a| a.block_stall_degrade_after)
        .unwrap_or(Some(
            librefang_types::agent::AutonomousConfig::DEFAULT_BLOCK_STALL_DEGRADE_AFTER,
        ));

    // Initialize loop guard — scale circuit breaker for autonomous agents
    let loop_guard_config = {
        let mut cfg = LoopGuardConfig::default();
        if max_iterations > cfg.global_circuit_breaker {
            cfg.global_circuit_breaker = max_iterations * 3;
        }
        cfg
    };
    let mut loop_guard = LoopGuard::new(loop_guard_config);
    let mut consecutive_max_tokens: u32 = 0;

    // Per-session dangerous command checker — shared across all tool executions
    // in this loop so that session allowlist entries are honored throughout.
    let session_checker = Arc::new(tokio::sync::RwLock::new(
        crate::dangerous_command::DangerousCommandChecker::default(),
    ));

    // Build context budget from model's actual context window. If the model
    // wasn't in the catalog (`None`), pick a conservative 8K fallback — a
    // 200K assumption silently bills the user for prompts the provider then
    // rejects with HTTP 400 (#3349).
    let ctx_window = context_window_tokens.unwrap_or_else(|| {
        tracing::warn!(
            model = %manifest.model.model,
            fallback = UNKNOWN_MODEL_CONTEXT_WINDOW,
            "Model not in catalog — falling back to conservative context window. \
             Set `model.context_window` in agent.toml to silence this warning."
        );
        UNKNOWN_MODEL_CONTEXT_WINDOW
    });
    let context_budget = ContextBudget::new(ctx_window);
    // Resolve tool-results budget config from opts (falls back to compiled defaults).
    let tool_results_cfg = opts.tool_results_config.clone().unwrap_or_default();
    let tr_per_result = tool_results_cfg.spill_threshold_bytes as usize;
    let tr_per_turn = tool_results_cfg.max_bytes_per_turn as usize;
    let tr_max_artifact_bytes = tool_results_cfg.max_artifact_bytes;
    let tr_fold_after_turns = tool_results_cfg.history_fold_after_turns;
    let tr_fold_min_batch_size = tool_results_cfg.fold_min_batch_size;
    // Context compressor — triggers LLM-based summarisation when token usage
    // exceeds 80% of the context window, before falling back to brute-force trim.
    // #4976: when LoopOptions carries a pre-merged compaction snapshot
    // (per-agent overrides resolved against global config in the kernel),
    // honour its keep_recent / max_summary_tokens / token_threshold_ratio.
    let context_compressor = match opts.compaction_config.as_ref() {
        Some(toml) => crate::context_compressor::ContextCompressor::new(
            crate::context_compressor::CompressionConfig::from_compaction_toml(toml),
        ),
        None => crate::context_compressor::ContextCompressor::with_defaults(),
    };
    let mut any_tools_executed = false;
    let mut decision_traces: Vec<DecisionTrace> = Vec::new();
    // §A — accumulated owner_notice payloads from notify_owner tool calls.
    // Multiple invocations in the same turn are joined with "\n\n".
    let mut pending_owner_notice: Option<String> = None;
    let mut hallucination_retried = false;
    let mut action_nudge_retried = false;
    let mut consecutive_all_failed: u32 = 0;
    // Consecutive block-only iterations (#5979): see `block_stall_degrade_after`.
    let mut consecutive_block_only: u32 = 0;
    // When set, the NEXT completion is issued with an empty tools vec so the
    // model is forced to emit prose. Reset right after the request is built.
    let mut force_tools_stripped = false;
    // The last request the loop sent, with its vision decision, kept so a tool-only capped turn can ask for one wrap-up from the same configuration (#8703).
    let mut last_request: Option<(CompletionRequest, bool)> = None;
    // Seed with a pre-loop estimate so that should_compress fires on the very
    // first iteration even for single-turn conversations.  Without this, the
    // check is always `0 < threshold`, which is always false.
    let mut last_prompt_tokens: usize = crate::compactor::estimate_token_count(
        &messages,
        Some(&system_prompt),
        Some(available_tools),
    );

    // Inform the context engine of the active model and context window before
    // the loop starts so threshold calculations use the correct parameters.
    if let Some(engine) = context_engine {
        let initial_model = strip_provider_prefix(&manifest.model.model, &manifest.model.provider);
        engine.update_model(&initial_model, ctx_window);
    }

    // The system prompt is constant across all iterations but `CompletionRequest`
    // takes it by value, so we clone it per-iteration.  Keep a single pre-cloned
    // copy so each per-iteration clone is always from the same allocation rather
    // than potentially going through Arc/mutex indirection on the original source.
    // This is a minor but measurable improvement for long autonomous runs.
    let system_prompt_snapshot = system_prompt.clone();

    // Resolve tool list once before the loop and reuse via Arc on every
    // iteration.  See `ResolvedToolsCache` for rationale (#3586).
    let mut tools_cache =
        ResolvedToolsCache::new(available_tools, &session_loaded_tools, lazy_tools);

    for iteration in 0..max_iterations {
        debug!(iteration, "Agent loop iteration");

        // Check for session-scoped interrupt at each iteration boundary.
        // This allows a /stop signal to abort the loop between LLM calls
        // without affecting other concurrent sessions.
        if opts.interrupt.as_ref().is_some_and(|i| i.is_cancelled()) {
            debug!(iteration, "Agent loop interrupted by session cancel signal");
            // Carry everything the turn already accumulated: the kernel settles the quota reservation and records cost from `total_usage`, so a zeroed result would credit back every LLM call that ran before the interrupt.
            return Ok(AgentLoopResult {
                queued: None,
                hit_iteration_cap: false,
                truncated_by_continuation: false,
                silent: true,
                total_usage,
                iterations: iteration,
                decision_traces,
                memories_used,
                experiment_context,
                new_messages_start,
                owner_notice: pending_owner_notice,
                actual_provider: last_actual_provider,
                actual_model: last_actual_model,
                ..Default::default()
            });
        }

        // Fire agent:step external hook (fire-and-forget).
        if let Some(ref k) = kernel {
            k.fire_agent_step(&agent_id_str, iteration);
        }

        // Resolved once per iteration and shared by engine compaction and the history fold, so neither strips reasoning an Echo provider requires (#4842).
        let fold_echo_policy = kernel
            .as_ref()
            .map(|k| k.reasoning_echo_policy_for(&manifest.model.model))
            .unwrap_or_default();

        // Pluggable context engine: threshold-gated compaction. When the
        // engine signals that the current token count has crossed its
        // compression threshold, run a compaction pass *before* assemble so
        // the assembled context is already trimmed.
        //
        // `last_prompt_tokens` carries the prompt-token count from the
        // previous LLM call — never a running sum.  This correctly gates
        // `should_compress` on each turn's own input cost.  On the first
        // iteration `last_prompt_tokens` is 0, so compaction can only fire
        // when the model's context window itself (via `ctx_window`) is
        // below threshold.  `total_usage` (accumulated across iterations) is
        // never read here, so it remains a clean snapshot for the kernel
        // budget tracker and is never mutated by the compaction path.
        if let Some(engine) = context_engine {
            if engine.should_compress(last_prompt_tokens, ctx_window) {
                debug!(
                    iteration,
                    last_prompt_tokens, ctx_window, "Context engine requested compaction"
                );
                // Normalize the model ID before passing to the engine — raw
                // manifest values may carry a provider prefix (e.g.
                // "openrouter/google/gemini-2.5-flash") that drivers don't
                // understand when used as a summarisation model.
                let compact_model =
                    strip_provider_prefix(&manifest.model.model, &manifest.model.provider);
                // Compact the canonical history, not the working copy — see `compaction_history`.
                let history = compaction_history(session);
                // The kernel pre-merges the agent's `[compaction]` overrides into `opts.compaction_config`; hand them to the engine so it does not fall back to the global settings it was built with at boot.
                let engine_compaction = opts
                    .compaction_config
                    .as_ref()
                    .map(crate::compactor::CompactionConfig::from_toml);
                match engine
                    .compact_with_config(
                        session.agent_id,
                        &history,
                        driver.clone(),
                        &compact_model,
                        ctx_window,
                        fold_echo_policy,
                        engine_compaction.as_ref(),
                    )
                    .await
                {
                    Ok(result) => {
                        debug!(
                            kept = result.kept_messages.len(),
                            "Context engine compaction complete"
                        );
                        apply_context_compaction(
                            session,
                            &mut messages,
                            &mut new_messages_start,
                            result.summary,
                            result.kept_messages,
                            &injections,
                        );
                        // `last_prompt_tokens` is intentionally NOT reset here.
                        // A second compaction should only fire after the next
                        // LLM call raises it above threshold again.  Resetting
                        // to 0 would cause premature re-trigger.
                    }
                    Err(e) => {
                        warn!("Context engine compaction failed (continuing): {e}");
                    }
                }
            }
        }

        // History fold (#3347 3/N): rewrite stale tool-result blocks in place
        // before context assembly so the LLM never sees raw bulk payloads
        // from old turns.  Runs fold first, then the compressor, mirroring
        // the ordering rationale in `history_fold`'s module-level doc.
        let current_turn_start = running_turn_start(&messages, &pre_turn_tool_ids);
        messages = maybe_fold_stale_tool_results(
            messages,
            session,
            crate::history_fold::FoldConfig {
                fold_after_turns: tr_fold_after_turns,
                min_batch_size: tr_fold_min_batch_size,
            },
            &manifest.model.model,
            opts.aux_client.as_deref(),
            driver.clone(),
            false,
            fold_echo_policy,
            current_turn_start,
        )
        .await;

        // Context assembly — use context engine if available, else inline logic
        if let Some(engine) = context_engine {
            let result = engine
                .assemble(
                    session.agent_id,
                    &mut messages,
                    &system_prompt,
                    available_tools,
                    ctx_window,
                )
                .await?;
            if result.recovery == RecoveryStage::FinalError {
                warn!("Context overflow unrecoverable — suggest /reset or /compact");
            }
        } else {
            // Inline fallback: LLM-based context compression (soft), then
            // overflow recovery (hard trim), then context guard.
            //
            // When the kernel wired an [`AuxClient`] through `opts.aux_client`,
            // summarisation routes to the cheap-tier auxiliary chain
            // (issue #3314); otherwise the primary `driver` is used —
            // preserving baseline behaviour.
            let (compressed, compression_events) = context_compressor
                .compress_if_needed_with_aux(
                    messages.clone(),
                    &system_prompt,
                    available_tools,
                    ctx_window,
                    &manifest.model.model,
                    driver.clone(),
                    opts.aux_client.as_deref(),
                )
                .await;

            let had_soft_compression = !compression_events.is_empty();
            let mut hard_trimmed = false;

            if had_soft_compression {
                messages = compressed;
                messages = crate::session_repair::validate_and_repair(&messages);
                messages = crate::session_repair::ensure_starts_with_user(messages);
                // #4971: drop file_read dedup state — the bodies its stubs
                // referenced have been summarised away.
                crate::context_compressor::reset_post_compression_side_state(session.id);
            }

            // Hard-trim only if still above threshold after soft compression
            // and repair. Keep the pre-existing ordering so token estimation
            // and recovery boundaries are computed on provider-valid history.
            let remaining_tokens = crate::compactor::estimate_token_count(
                &messages,
                Some(&system_prompt),
                Some(available_tools),
            );
            let hard_trim_threshold = (ctx_window as f64 * 0.70) as usize;
            if remaining_tokens > hard_trim_threshold {
                let recovery = recover_from_overflow(
                    &mut messages,
                    &system_prompt,
                    available_tools,
                    ctx_window,
                );
                if recovery == RecoveryStage::FinalError {
                    warn!("Context overflow unrecoverable — suggest /reset or /compact");
                }
                hard_trimmed = recovery != RecoveryStage::None;
            }

            // Repair again only if hard trim ran; trimming can cut across a
            // tool-call boundary even when the pre-trim history was valid.
            if hard_trimmed {
                messages = crate::session_repair::validate_and_repair(&messages);
                messages = crate::session_repair::ensure_starts_with_user(messages);
            }
            if had_soft_compression {
                // Persist the compressed history without the per-turn injections, which belong to this request only.
                let current_turn = current_turn_snapshot(session, new_messages_start);
                session.set_messages(without_turn_injections(
                    &messages,
                    &injections,
                    &session.messages,
                ));
                new_messages_start = current_turn_start_after_rewrite(
                    current_turn.as_deref(),
                    &session.messages,
                    new_messages_start,
                );
            }
            apply_context_guard(&mut messages, &context_budget, available_tools);
        }

        // Strip provider prefix: "openrouter/google/gemini-2.5-flash" → "google/gemini-2.5-flash"
        let api_model = strip_provider_prefix(&manifest.model.model, &manifest.model.provider);

        let prompt_caching = manifest
            .metadata
            .get("prompt_caching")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        // Resolve the prompt-cache strategy (#4970). Kernel forwards
        // it as a string ("disabled" / "system_only" / "system_and_N");
        // a parse failure falls back to the driver's built-in default
        // (Anthropic: `system_and_3`) with a warning. We do NOT crash
        // the request on a bad value — the worst case is a turn that
        // is cached less aggressively than the operator intended.
        let prompt_cache_strategy = manifest
            .metadata
            .get("prompt_cache_strategy")
            .and_then(|v| v.as_str())
            .and_then(|s| match s.parse::<librefang_types::config::PromptCacheStrategy>() {
                Ok(strategy) => Some(strategy),
                Err(e) => {
                    tracing::warn!(error = %e, "ignoring invalid prompt_cache_strategy metadata");
                    None
                }
            });
        // Map `prompt_cache.cache_ttl_hint_secs` to Anthropic's two
        // discrete cache windows: ≥ 1800 s selects the 1h beta cache,
        // everything else stays on the default 5m ephemeral cache. The
        // CompletionRequest API only accepts `&'static str` here.
        let cache_ttl = manifest
            .metadata
            .get("prompt_cache_ttl_hint_secs")
            .and_then(|v| v.as_u64())
            .and_then(|secs| if secs >= 1800 { Some("1h") } else { None });

        let timeout_override = manifest
            .metadata
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .or_else(|| {
                if available_tools
                    .iter()
                    .any(|t| t.name.starts_with("browser_") || t.name.starts_with("playwright_"))
                {
                    Some(600)
                } else {
                    None
                }
            });

        // Catalog-driven reasoning_echo_policy lookup (#4842). Falls back
        // to `None` when no kernel handle is wired or the model isn't in
        // the catalog; the OpenAI driver then resolves the policy via its
        // own substring fallback for backwards compatibility.
        let reasoning_echo_policy = kernel
            .as_ref()
            .map(|k| k.reasoning_echo_policy_for(&api_model))
            .unwrap_or_default();
        // Catalog-driven reasoning policy (#8591). Resolved for the manifest's
        // provider so a same-id model under another provider cannot borrow a
        // declaration it never published (#8616 review). Undeclared constrains
        // to the legacy rungs; a declared set drives verbatim passthrough and
        // nearest-rung coercion, and is what the drivers gate on.
        let reasoning_policy = kernel
            .as_ref()
            .map(|k| k.reasoning_policy_for(&manifest.model.provider, &api_model))
            .unwrap_or_default();

        // Catalog-driven vision-capability gate (#6010, refs #7957). Only a model the catalog
        // *declares* text-only gets its image content blocks redacted to a text placeholder before
        // the request is built — such models otherwise reject `image_url` content parts with
        // HTTP 400.
        //
        // Every other answer fails open, and they are now the same answer: no kernel handle wired,
        // a catalog miss, and a catalog hit whose `supports_vision` was only inferred from the
        // model's name all resolve to `VisionSupport::Unknown` and keep sending the images.
        // Before #7957 the last of those three was a bare `false`, so a gateway model named
        // `team-default` by its operator was silently treated as blind — the hit path was more
        // confident than the miss path while knowing no more.
        let vision = kernel
            .as_ref()
            .map(|k| k.vision_support_for(&api_model))
            .unwrap_or(VisionSupport::Unknown);
        let request_messages = if vision.allows_images() {
            messages.clone()
        } else {
            redact_images_for_text_only(messages.clone(), &api_model)
        };

        // Wrap messages once per turn — call_with_retry's `request.clone()`
        // becomes a refcount bump instead of a deep clone of the history (#3766).
        let request = CompletionRequest {
            model: api_model,
            messages: std::sync::Arc::new(request_messages),
            // Block-stall degrade (#5979): strip tools for this single
            // completion so `tool_choice` resolves to None and the model must
            // answer in prose. Reset below so only one turn is affected.
            tools: if force_tools_stripped {
                std::sync::Arc::new(Vec::new())
            } else {
                tools_cache.get(available_tools, &session_loaded_tools)
            },
            // Already resolved by the kernel (agent manifest > per-model
            // override > system default). The `effective_*` fallback covers
            // the callers that build a loop without going through
            // `execute_llm_agent` at all.
            max_tokens: manifest.model.effective_max_tokens(),
            temperature: manifest.model.effective_temperature(),
            // Typed, not smuggled through `extra_body` (#8290): each driver places these where its wire expects them, or drops them for a model that rejects them.
            top_p: manifest.model.top_p,
            frequency_penalty: manifest.model.frequency_penalty,
            presence_penalty: manifest.model.presence_penalty,
            top_k: manifest.model.top_k,
            min_p: manifest.model.min_p,
            repeat_penalty: manifest.model.repeat_penalty,
            // Clone from the pre-built snapshot rather than the original to
            // avoid redundant Arc-deref / string traversal on every iteration.
            system: Some(system_prompt_snapshot.clone()),
            thinking: manifest.thinking.clone(),
            prompt_caching,
            cache_ttl,
            prompt_cache_strategy,
            response_format: manifest.response_format.clone(),
            timeout_secs: timeout_override,
            extra_body: if manifest.model.extra_params.is_empty() {
                None
            } else {
                Some(manifest.model.extra_params.clone())
            },
            agent_id: Some(agent_id_str.clone()),
            session_id: Some(session.id.to_string()),
            step_id: Some(iteration.to_string()),
            // #6117: forward the turn's inbound peer scope so subprocess
            // drivers (claude-code) can re-expose it to the /mcp bridge and
            // `channel_send` can reject cross-chat dispatch.
            sender_user_id: sender_user_id.clone(),
            sender_channel: sender_channel.clone(),
            sender_chat_id: sender_chat_id.clone(),
            // #6443: same forwarding for the turn's bot account so the bridge
            // path enforces the cross-account guard too.
            sender_account_id: sender_account_id.clone(),
            reasoning_echo_policy,
            reasoning_policy,
        };
        last_request = Some((request.clone(), vision.allows_images()));
        // The stripped-tools request has been built; restore tools for any
        // subsequent iteration (the degrade is a single forced prose turn).
        // Capture this turn's value before resetting — recovery below must
        // not re-arm the #5979 block-stall loop by promoting text-based
        // markup back into a tool call on the very turn that was forced
        // tools-stripped so the model would answer in prose (#8236).
        let forced_tools_stripped_this_turn = force_tools_stripped;
        force_tools_stripped = false;

        // Notify phase: Thinking
        if let Some(cb) = on_phase {
            cb(LoopPhase::Thinking);
        }

        // Stamp last_active before LLM call to prevent heartbeat false-positives
        // during long-running completions.
        if let Some(ref k) = kernel {
            k.touch_heartbeat(&agent_id_str);
        }

        // Call LLM with retry, error classification, and circuit breaker
        let provider_name = manifest.model.provider.as_str();
        let mut response = match call_with_retry(
            &*driver,
            request,
            Some(provider_name),
            Some(&*retry::PROVIDER_COOLDOWN),
        )
        .await
        {
            Ok(response) => response,
            Err(e) => {
                persist_provider_failure_note(
                    session,
                    memory,
                    opts,
                    &manifest.name,
                    agent_id_str.as_str(),
                    &e.to_string(),
                    "provider_error",
                )
                .await;
                end_turn::log_cache_metrics(
                    agent_id_str.as_str(),
                    &total_usage,
                    classify_error_reason(&e),
                );
                return Err(e);
            }
        };

        accumulate_token_usage(&mut total_usage, &response.usage);
        // Track the actual-serving slot for billing attribution (#4807
        // review nit 10). FallbackDriver / FallbackChain stamp this on
        // chain failover; otherwise it stays None and billing falls
        // back to the manifest-nominated provider.
        if let Some(ref p) = response.actual_provider {
            last_actual_provider = Some(p.clone());
        }
        // Track the model the call actually ran (#6134) — e.g. a CLI driver
        // that resolves its own model. Stays None for drivers that honour the
        // requested model, so billing falls back to the nominated model.
        if let Some(ref m) = response.actual_model {
            last_actual_model = Some(m.clone());
        }

        // Snapshot prompt tokens for the next iteration's should_compress check.
        // This is the per-turn input cost, NOT a running sum — we deliberately
        // do NOT accumulate into last_prompt_tokens.
        //
        // Some drivers (gemini_cli, codex_cli) return input_tokens = 0.  Fall
        // back to a local estimate so should_compress is not permanently
        // suppressed for those providers.
        last_prompt_tokens = if response.usage.input_tokens > 0 {
            response.usage.input_tokens as usize
        } else {
            crate::compactor::estimate_token_count(
                &messages,
                Some(&system_prompt),
                Some(available_tools),
            )
        };

        // Strip image base64 from earlier messages (LLM already processed them)
        let _ = strip_processed_image_data(&mut messages);
        if strip_processed_image_data(&mut session.messages) {
            session.mark_messages_mutated();
        }

        // Recover tool calls output as text by models that don't use the tool_calls API field
        // (e.g. Groq/Llama, DeepSeek emit `<function=name>{json}</function>` in text)
        let mut tools_recovered_from_text = false;
        if text_recovery::should_attempt_text_recovery(
            forced_tools_stripped_this_turn,
            response.stop_reason,
            response.tool_calls.is_empty(),
            response.text_synthesized_from_thinking,
        ) {
            let recovered = recover_text_tool_calls(&response.text(), available_tools);
            if !recovered.is_empty() {
                info!(
                    count = recovered.len(),
                    "Recovered text-based tool calls → promoting to ToolUse"
                );
                response.tool_calls = recovered;
                response.stop_reason = StopReason::ToolUse;
                tools_recovered_from_text = true;
                response.content = tool_use_blocks_from_calls(&response.tool_calls);
            }
        }

        match response.stop_reason {
            StopReason::EndTurn | StopReason::StopSequence => {
                // LLM is done — extract text and save
                let text = response.text();

                // Parse reply directives from the response text
                let (cleaned_text, parsed_directives) =
                    crate::reply_directives::parse_directives(&text);
                let text = cleaned_text;

                // NO_REPLY: agent intentionally chose not to reply
                if is_no_reply(&text) || parsed_directives.silent {
                    let reason = if parsed_directives.silent {
                        crate::silent_response::SilentReason::PolicyBlock
                    } else {
                        crate::silent_response::SilentReason::NoReply
                    };
                    info!(
                        event = "silent_response_detected",
                        agent = %manifest.name,
                        reason = ?reason,
                        source = "agent_loop.non_streaming",
                        "Agent chose silent completion"
                    );
                    debug!(agent = %manifest.name, "Agent chose NO_REPLY/silent — silent completion");
                    session
                        .messages
                        .push(Message::assistant("[no reply needed]".to_string()));
                    if !opts.is_fork && !opts.incognito {
                        memory
                            .save_session_async(session)
                            .await
                            .map_err(LibreFangError::memory)?;
                    }
                    return Ok(build_silent_agent_loop_result(
                        total_usage,
                        iteration + 1,
                        parsed_directives,
                        decision_traces,
                        memories_used.clone(),
                        experiment_context.clone(),
                        new_messages_start,
                    ));
                }

                // Cascade scaffolding-leak guard: model dumped two or more
                // structural markers (memory frames, prompt section headers,
                // gateway envelopes) into the reply text. This is almost
                // always recall-regurgitation rather than user-facing content
                // (see is_cascade_leak doc-comment). Drop as silent.
                if response.tool_calls.is_empty() && is_cascade_leak(&text) {
                    warn!(
                        agent = %manifest.name,
                        text_excerpt = %text.chars().take(120).collect::<String>(),
                        "Cascade scaffolding leak detected (2+ structural markers in text-only EndTurn) — dropping as silent"
                    );
                    session
                        .messages
                        .push(Message::assistant("[no reply needed]".to_string()));
                    if !opts.is_fork && !opts.incognito {
                        memory
                            .save_session_async(session)
                            .await
                            .map_err(LibreFangError::memory)?;
                    }
                    return Ok(build_silent_agent_loop_result(
                        total_usage,
                        iteration + 1,
                        parsed_directives,
                        decision_traces,
                        memories_used.clone(),
                        experiment_context.clone(),
                        new_messages_start,
                    ));
                }

                // Progress-text-leak guard: model emitted a short ellipsis-
                // terminated acknowledgment ("Waiting for the script to
                // complete...") but the turn ended without producing the
                // tool call that preamble was introducing. Surfacing this
                // to the channel reads as nonsense; drop as silent and let
                // the operator retrigger.
                if response.tool_calls.is_empty() && is_progress_text_leak(&text) {
                    warn!(
                        agent = %manifest.name,
                        text_excerpt = %text.chars().take(80).collect::<String>(),
                        "Progress-text leak detected (ellipsis-terminated short reply without tool_use) — dropping as silent"
                    );
                    session
                        .messages
                        .push(Message::assistant("[no reply needed]".to_string()));
                    if !opts.is_fork && !opts.incognito {
                        memory
                            .save_session_async(session)
                            .await
                            .map_err(LibreFangError::memory)?;
                    }
                    return Ok(build_silent_agent_loop_result(
                        total_usage,
                        iteration + 1,
                        parsed_directives,
                        decision_traces,
                        memories_used.clone(),
                        experiment_context.clone(),
                        new_messages_start,
                    ));
                }

                match classify_end_turn_retry(EndTurnRetryContext {
                    text: &text,
                    response: &response,
                    iteration,
                    available_tools,
                    any_tools_executed,
                    hallucination_retried,
                    action_nudge_retried,
                    user_message,
                }) {
                    Some(EndTurnRetry::EmptyResponse { is_silent_failure }) => {
                        warn!(
                            agent = %manifest.name,
                            iteration,
                            input_tokens = response.usage.input_tokens,
                            output_tokens = response.usage.output_tokens,
                            silent_failure = is_silent_failure,
                            "Empty response, retrying once"
                        );
                        if is_silent_failure {
                            messages = crate::session_repair::validate_and_repair(&messages);
                        }
                        messages.push(Message::assistant("[no response]".to_string()));
                        messages.push(Message::user("Please provide your response.".to_string()));
                        continue;
                    }
                    Some(EndTurnRetry::HallucinatedAction) => {
                        hallucination_retried = true;
                        // One-shot corrective retry — expected in mixed-capability
                        // model fleets and not an error condition. Keep as info
                        // so operators can still see how often it fires.
                        info!(
                            agent = %manifest.name,
                            iteration,
                            "Detected hallucinated action — agent claimed action without tool calls, retrying"
                        );
                        messages.push(Message::assistant(&text));
                        messages.push(Message::user(
                            "[System: You described performing an action but did not actually call any tools. \
                             Please use the provided tools to carry out the action rather than just describing it.]"
                        ));
                        continue;
                    }
                    Some(EndTurnRetry::ActionIntent) => {
                        action_nudge_retried = true;
                        info!(
                            agent = %manifest.name,
                            iteration,
                            "User requested action but LLM responded without tool calls — nudging retry"
                        );
                        messages.push(Message::assistant(&text));
                        messages.push(Message::user(
                            "[System: You described actions but didn't execute them. \
                             Please use the available tools to complete the requested actions.]",
                        ));
                        continue;
                    }
                    None => {}
                }

                // #8235: a reply that is nothing but tool-call markup the
                // recovery could not parse must not reach the channel as raw
                // syntax — say something honest instead. Applied here,
                // immediately before delivery, and not earlier: the retry
                // classification above must see the model's real text (a
                // `HallucinatedAction`/`ActionIntent` retry pushes `text`
                // into history to nudge the *next* turn — pushing the
                // apology sentence instead would fabricate a turn the model
                // never produced). `tools_recovered_from_text` is always
                // false on this arm — promoting a call switches
                // `response.stop_reason` to `ToolUse`, which this match arm
                // never sees — so the guard always runs.
                let text = match replace_unrecoverable_tool_call_reply(
                    &text,
                    !available_tools.is_empty(),
                    opts.tool_channel_off,
                ) {
                    std::borrow::Cow::Borrowed(_) => text,
                    std::borrow::Cow::Owned(replacement) => replacement,
                };

                let text = finalize_end_turn_text(
                    text,
                    any_tools_executed,
                    &manifest.name,
                    iteration,
                    &total_usage,
                    messages.len(),
                    "Empty response from LLM — guard activated",
                    &accumulated_text,
                );
                final_response = text.clone();

                return finalize_successful_end_turn(
                    FinalizeEndTurnContext {
                        manifest,
                        session,
                        memory,
                        embedding_driver,
                        context_engine,
                        on_phase,
                        proactive_memory: gated_proactive_memory_for_memorize(
                            manifest,
                            proactive_memory.as_ref(),
                        ),
                        hooks,
                        agent_id_str: agent_id_str.as_str(),
                        user_message,
                        messages: &messages,
                        sender_user_id: sender_user_id.as_deref(),
                        sender_chat_scope: sender_chat_scope.as_deref(),
                        session_scope: session_scope.as_deref(),
                        streaming: false,
                        opts,
                    },
                    FinalizeEndTurnResultData {
                        final_response,
                        iteration,
                        total_usage,
                        decision_traces,
                        memories_saved,
                        memories_used,
                        memory_conflicts,
                        experiment_context: experiment_context.clone(),
                        directives: reply_directives_from_parsed(parsed_directives),
                        new_messages_start,
                        owner_notice: pending_owner_notice.take(),
                        actual_provider: last_actual_provider.clone(),
                        actual_model: last_actual_model.clone(),
                    },
                )
                .await;
            }
            StopReason::ToolUse => {
                // Reset MaxTokens continuation counter on tool use
                consecutive_max_tokens = 0;
                any_tools_executed = true;

                // Capture any text content from this tool_use turn — the LLM
                // may emit text alongside tool calls (e.g. a chat reply
                // before a memory_store invocation). Without this the text
                // is lost if the next iteration returns EndTurn with empty
                // text.
                //
                // Buffer is capped at ACCUMULATED_TEXT_MAX_BYTES — see
                // push_accumulated_text.
                let intermediate_text = response.text();
                // Whether this tool-use turn carried any assistant prose; a
                // block stall is only *silent* when the model produced none.
                let assistant_text_empty = intermediate_text.trim().is_empty();
                if !intermediate_text.trim().is_empty() {
                    push_accumulated_text(&mut accumulated_text, intermediate_text.trim());
                }

                // Stage the turn locally — session.messages is NOT
                // mutated until `staged.commit(...)` runs below (or the
                // mid-turn signal handler commits on our behalf). If
                // execute_single_tool_call propagates `?` before commit,
                // the staged turn drops silently and session.messages is
                // unchanged — by construction, no orphan ToolUse can
                // reach the persistence layer. See #2381.
                let mut staged = stage_tool_use_turn(
                    &response,
                    session,
                    available_tools,
                    tr_per_result,
                    tr_per_turn,
                    tr_max_artifact_bytes,
                );

                // Execute each tool call with loop guard, timeout, and truncation.
                let mut iteration_outcomes = ToolResultOutcomeSummary::default();
                let mut committed_by_signal = false;
                let total_tool_calls = response.tool_calls.len();

                // Execution-context constructor. Rebuilt at each dispatch step
                // (per serial call, or per parallel group) so its `&mut`
                // borrows of `session` / `decision_traces` / `staged` fields
                // release before the between-step mid-turn-signal check, which
                // needs those same locals mutably. Both paths feed the same
                // `ToolExecutionContext` shape, so a macro keeps the literal in
                // one place without an unwieldy ~35-argument builder fn.
                macro_rules! build_tool_exec_ctx {
                    () => {
                        ToolExecutionContext {
                            manifest,
                            loop_guard: &mut loop_guard,
                            memory,
                            session,
                            kernel: kernel.as_ref(),
                            available_tool_names: &staged.allowed_tool_names,
                            available_tools,
                            caller_id_str: &staged.caller_id_str,
                            skill_registry,
                            allowed_skills: &manifest.skills,
                            mcp_connections,
                            web_ctx,
                            browser_ctx,
                            hand_allowed_env: &hand_allowed_env,
                            workspace_root,
                            media_engine,
                            media_drivers,
                            tts_engine,
                            docker_config,
                            hooks,
                            process_manager,
                            process_registry,
                            sender_user_id: sender_user_id.as_deref(),
                            sender_channel: sender_channel.as_deref(),
                            sender_chat_id: sender_chat_id.as_deref(),
                            sender_account_id: sender_account_id.as_deref(),
                            checkpoint_manager: checkpoint_manager.as_ref(),
                            context_budget: &context_budget,
                            context_engine,
                            context_window_tokens: ctx_window,
                            on_phase,
                            decision_traces: &mut decision_traces,
                            rationale_text: &staged.rationale_text,
                            tools_recovered_from_text,
                            iteration,
                            streaming: false,
                            agent_id_str: agent_id_str.as_str(),
                            opts,
                            interrupt: opts.interrupt.clone(),
                            dangerous_command_checker: Some(&session_checker),
                        }
                    };
                }

                // Side-channel + staging bookkeeping for one executed call,
                // shared by both dispatch paths. Returns `true` when the call
                // was a hard error (the caller stops launching further work).
                let process_executed = |executed: &ExecutedToolCall,
                                        tool_name: &str,
                                        staged: &mut StagedToolUseTurn,
                                        pending_owner_notice: &mut Option<String>,
                                        session_loaded_tools: &mut Vec<ToolDefinition>|
                 -> bool {
                    // §A — capture owner_notice side-channel from notify_owner.
                    if let Some(ref notice) = executed.result.owner_notice {
                        *pending_owner_notice = Some(match pending_owner_notice.take() {
                            Some(prev) => format!("{prev}\n\n{notice}"),
                            None => notice.clone(),
                        });
                    }

                    // Capture lazy-load side-channel from the tool_load
                    // meta-tool (issue #3044). Tools registered this way become
                    // callable on subsequent iterations of this loop.
                    if let Some(def) = executed.result.loaded_tool.clone() {
                        if !session_loaded_tools.iter().any(|t| t.name == def.name) {
                            session_loaded_tools.push(def);
                        }
                    }

                    // Layer 2: per-result budget — spill oversized outputs to
                    // the artifact store (#3347 2/N + #2 review-followup).
                    let budgeted_content =
                        ToolBudgetEnforcer::new(tr_per_result, tr_per_turn, tr_max_artifact_bytes)
                            .maybe_persist_result(
                                &executed.final_content,
                                &executed.result.tool_use_id,
                                tool_name,
                            );
                    staged.append_result(ContentBlock::ToolResult {
                        tool_use_id: executed.result.tool_use_id.clone(),
                        tool_name: tool_name.to_string(),
                        content: budgeted_content,
                        is_error: executed.result.is_error,
                        status: executed.result.status,
                        approval_request_id: executed.result.approval_request_id.clone(),
                    });

                    // Stop executing remaining tool calls on failure (#948)
                    // but not for approval denials or sandbox security
                    // rejections — those should let the LLM recover and retry
                    // with a valid path (#1861).
                    let is_soft_error = executed.result.status.is_soft_error()
                        || is_soft_error_content(&executed.result.content);
                    executed.result.is_error && !is_soft_error
                };

                // Parallel dispatch (#3129 PR-4): when enabled, plan the batch
                // into ordered groups and run each group's members
                // concurrently. Falls back to the serial path below when
                // disabled — zero behaviour change.
                let parallel_enabled = opts
                    .parallel_tools_config
                    .as_ref()
                    .map(|c| c.enabled)
                    .unwrap_or(false);

                if parallel_enabled && total_tool_calls > 1 {
                    let cfg = opts.parallel_tools_config.as_ref().unwrap();
                    let max_concurrent = cfg.max_concurrent as usize;
                    let plan = crate::parallel_dispatch::plan_batch_with_mcp(
                        &response.tool_calls,
                        available_tools,
                        Some(cfg),
                    );
                    let mut hard_error_hit = false;
                    'groups: for group in &plan.groups {
                        let mut tool_exec_ctx = build_tool_exec_ctx!();
                        let group_results = execute_tool_group(
                            &mut tool_exec_ctx,
                            &response.tool_calls,
                            group,
                            max_concurrent,
                        )
                        .await;
                        drop(tool_exec_ctx);
                        let group_results = match group_results {
                            Ok(results) => results,
                            Err(e) => {
                                commit_aborted_tool_use_turn(
                                    &mut staged,
                                    session,
                                    &mut messages,
                                    memory,
                                    opts,
                                    agent_id_str.as_str(),
                                )
                                .await;
                                end_turn::log_cache_metrics(
                                    agent_id_str.as_str(),
                                    &total_usage,
                                    classify_error_reason(&e),
                                );
                                return Err(e);
                            }
                        };
                        // Append results in original index order (the helper
                        // already sorts), running shared bookkeeping per call.
                        for (idx, executed) in &group_results {
                            let tool_name = &response.tool_calls[*idx].name;
                            let is_hard_error = process_executed(
                                executed,
                                tool_name,
                                &mut staged,
                                &mut pending_owner_notice,
                                &mut session_loaded_tools,
                            );
                            if is_hard_error && !hard_error_hit {
                                warn!(
                                    tool = %tool_name,
                                    "Tool execution failed — skipping remaining tool calls"
                                );
                                hard_error_hit = true;
                            }
                        }
                        // Stop launching further groups on a hard error; stub
                        // every not-yet-executed id so the wire format stays
                        // complete (#2381).
                        if hard_error_hit {
                            let executed_ids: std::collections::HashSet<&str> = staged
                                .tool_result_blocks
                                .iter()
                                .filter_map(|b| match b {
                                    ContentBlock::ToolResult { tool_use_id, .. } => {
                                        Some(tool_use_id.as_str())
                                    }
                                    _ => None,
                                })
                                .collect();
                            let remaining: Vec<ToolCall> = response
                                .tool_calls
                                .iter()
                                .filter(|tc| !executed_ids.contains(tc.id.as_str()))
                                .cloned()
                                .collect();
                            append_skipped_tool_results(
                                &mut staged.tool_result_blocks,
                                &remaining,
                                "previous tool call in the same batch failed with a hard error",
                            );
                            break 'groups;
                        }

                        // Mid-turn message injection (#956): check between
                        // groups, mirroring the serial path's between-call
                        // check. The handler pads + commits the staged turn
                        // before injecting, so no orphan tool_use_ids leak.
                        if let Some(flushed_outcomes) = handle_mid_turn_signal(
                            pending_messages,
                            &manifest.name,
                            session,
                            &mut messages,
                            &mut staged,
                        ) {
                            let executed_ids: std::collections::HashSet<&str> = staged
                                .tool_result_blocks
                                .iter()
                                .filter_map(|b| match b {
                                    ContentBlock::ToolResult { tool_use_id, .. } => {
                                        Some(tool_use_id.as_str())
                                    }
                                    _ => None,
                                })
                                .collect();
                            let remaining: Vec<ToolCall> = response
                                .tool_calls
                                .iter()
                                .filter(|tc| !executed_ids.contains(tc.id.as_str()))
                                .cloned()
                                .collect();
                            append_skipped_tool_results(
                                &mut staged.tool_result_blocks,
                                &remaining,
                                "tool batch interrupted by a mid-turn user message",
                            );
                            iteration_outcomes.accumulate(flushed_outcomes);
                            committed_by_signal = true;
                            break 'groups;
                        }
                    }
                } else {
                    for (call_idx, tool_call) in response.tool_calls.iter().enumerate() {
                        let mut tool_exec_ctx = build_tool_exec_ctx!();
                        let executed =
                            execute_single_tool_call(&mut tool_exec_ctx, tool_call).await;
                        drop(tool_exec_ctx);
                        let executed = match executed {
                            Ok(executed) => executed,
                            Err(e) => {
                                commit_aborted_tool_use_turn(
                                    &mut staged,
                                    session,
                                    &mut messages,
                                    memory,
                                    opts,
                                    agent_id_str.as_str(),
                                )
                                .await;
                                end_turn::log_cache_metrics(
                                    agent_id_str.as_str(),
                                    &total_usage,
                                    classify_error_reason(&e),
                                );
                                return Err(e);
                            }
                        };

                        let is_hard_error = process_executed(
                            &executed,
                            &tool_call.name,
                            &mut staged,
                            &mut pending_owner_notice,
                            &mut session_loaded_tools,
                        );
                        // Issue #2381: emit stub tool_results for the remaining
                        // unexecuted calls so OpenAI / Anthropic see a response
                        // for every tool_call_id. Without this the next API
                        // request returns 400 with "tool_call_ids ... did not
                        // have response messages" and the agent gets bricked.
                        if is_hard_error {
                            append_skipped_tool_results(
                                &mut staged.tool_result_blocks,
                                &response.tool_calls[call_idx + 1..],
                                "previous tool call in the same batch failed with a hard error",
                            );
                            break;
                        }

                        // Mid-turn message injection (#956): check for
                        // pending user messages between tool calls. The
                        // handler pads missing results and commits the
                        // staged turn BEFORE injecting the user message, so
                        // the session never has orphan tool_use_ids.
                        if let Some(flushed_outcomes) = handle_mid_turn_signal(
                            pending_messages,
                            &manifest.name,
                            session,
                            &mut messages,
                            &mut staged,
                        ) {
                            // Same #2381 invariant: even when the batch is
                            // interrupted by a mid-turn signal, every tool_call
                            // must end up with a tool_result.
                            // handle_mid_turn_signal already called
                            // pad_missing_results before committing, so
                            // remaining ids are covered. This stub call is a
                            // belt-and-suspenders guard for any ids not yet in
                            // staged.
                            if call_idx + 1 < total_tool_calls {
                                append_skipped_tool_results(
                                    &mut staged.tool_result_blocks,
                                    &response.tool_calls[call_idx + 1..],
                                    "tool batch interrupted by a mid-turn user message",
                                );
                            }
                            iteration_outcomes.accumulate(flushed_outcomes);
                            committed_by_signal = true;
                            break;
                        }
                    }
                }

                if !committed_by_signal {
                    staged.pad_missing_results();
                    iteration_outcomes.accumulate(staged.commit(session, &mut messages));
                }

                // Interim save after tool execution to prevent data loss on crash.
                // Skipped for fork and incognito turns — both are ephemeral and
                // must not pollute the canonical session even on mid-turn crashes.
                if !opts.is_fork && !opts.incognito {
                    if let Err(e) = memory.save_session_async(session).await {
                        warn!("Failed to interim-save session: {e}");
                    }
                }
                // Track consecutive all-failed iterations to cap wasted retries.
                // (soft errors — approval denials, sandbox rejections, truncation —
                //  do NOT count; the LLM is expected to recover from those cheaply.)
                // NOTE: keep in sync with run_agent_loop_streaming.
                let hard_error_count = update_consecutive_hard_failures(
                    &mut consecutive_all_failed,
                    iteration_outcomes,
                );
                if consecutive_all_failed > 0
                    && hard_error_count > 0
                    && consecutive_all_failed >= MAX_CONSECUTIVE_ALL_FAILED
                {
                    warn!(
                        agent = %manifest.name,
                        consecutive_all_failed,
                        hard_error_count,
                        "Tool failures in {MAX_CONSECUTIVE_ALL_FAILED} consecutive iterations — exiting loop"
                    );
                    let ctx = crate::hooks::HookContext {
                        agent_name: &manifest.name,
                        agent_id: agent_id_str.as_str(),
                        event: librefang_types::agent::HookEvent::AgentLoopEnd,
                        data: serde_json::json!({
                            "iterations": iteration + 1,
                            "reason": "tool_failure",
                            "error_count": hard_error_count,
                            "consecutive_all_failed": consecutive_all_failed,
                            "session_id": session.id.to_string(),
                            "is_fork": opts.is_fork,
                        }),
                    };
                    fire_hook_best_effort(hooks, &ctx);
                    let err = LibreFangError::RepeatedToolFailures {
                        iterations: consecutive_all_failed,
                        error_count: hard_error_count,
                    };
                    end_turn::log_cache_metrics(
                        agent_id_str.as_str(),
                        &total_usage,
                        classify_error_reason(&err),
                    );
                    return Err(err);
                }

                // Block-stall graceful degrade (#5979) — streaming twin in
                // `run_streaming`. A block-only iteration is one whose every
                // tool result is a soft loop-guard block (no success, no hard
                // error) with no assistant prose. After
                // `block_stall_degrade_after` of them, force one tools-stripped
                // completion so the model emits a real reply instead of looping
                // to `max_iterations` and dying silently.
                if iteration_outcomes.is_block_only() && assistant_text_empty {
                    consecutive_block_only += 1;
                } else {
                    consecutive_block_only = 0;
                }
                if let Some(threshold) = block_stall_degrade_after {
                    if threshold > 0 && consecutive_block_only >= threshold && !force_tools_stripped
                    {
                        warn!(
                            agent = %manifest.name,
                            consecutive_block_only,
                            threshold,
                            "Persistent loop-guard block stall — forcing one tools-stripped completion so the user gets a reply (#5979)"
                        );
                        force_tools_stripped = true;
                        consecutive_block_only = 0;
                    }
                }
            }
            StopReason::MaxTokens => {
                consecutive_max_tokens += 1;
                // If the LLM hit the token cap without emitting any tool
                // calls, this is a pure-text overflow — continuing would
                // only make the response longer without ever completing
                // an action, and downstream channels (Telegram: 4096 char
                // cap) will keep rejecting it. Return the partial text
                // immediately instead of burning more tokens (#2286).
                let pure_text_overflow = response.tool_calls.is_empty();
                if pure_text_overflow || consecutive_max_tokens >= MAX_CONTINUATIONS {
                    // Return partial response instead of continuing forever
                    let text = max_tokens_response_text(&response);
                    let (cleaned_text, parsed_directives) =
                        crate::reply_directives::parse_directives(&text);
                    let text = cleaned_text;
                    // #8236: the token cap can cut a tool-call markup span
                    // off mid-call, leaving it permanently unterminated —
                    // exactly the case this guard exists for. Without this,
                    // the raw `<function=...>` syntax reaches the channel
                    // verbatim on every pure-text overflow that happened to
                    // start with one.
                    let text = match replace_unrecoverable_tool_call_reply(
                        &text,
                        !available_tools.is_empty(),
                        opts.tool_channel_off,
                    ) {
                        std::borrow::Cow::Borrowed(_) => text,
                        std::borrow::Cow::Owned(replacement) => replacement,
                    };
                    session.push_message(Message::assistant(&text));
                    if !opts.is_fork && !opts.incognito {
                        if let Err(e) = memory.save_session_async(session).await {
                            warn!("Failed to save session on max continuations: {e}");
                        }
                    }
                    if pure_text_overflow {
                        warn!(
                            iteration,
                            consecutive_max_tokens,
                            text_len = text.len(),
                            "Max tokens hit on pure-text response — returning partial (no tool calls to continue)"
                        );
                    } else {
                        warn!(
                            iteration,
                            consecutive_max_tokens,
                            "Max continuations reached, returning partial response"
                        );
                    }
                    // Fire AgentLoopEnd hook
                    let ctx = crate::hooks::HookContext {
                        agent_name: &manifest.name,
                        agent_id: agent_id_str.as_str(),
                        event: librefang_types::agent::HookEvent::AgentLoopEnd,
                        data: serde_json::json!({
                            "iterations": iteration + 1,
                            "reason": "max_continuations",
                            "session_id": session.id.to_string(),
                            "is_fork": opts.is_fork,
                        }),
                    };
                    fire_hook_best_effort(hooks, &ctx);
                    return Ok(AgentLoopResult {
                        queued: None,
                        hit_iteration_cap: false,
                        truncated_by_continuation: true,
                        response: text,
                        total_usage,
                        iterations: iteration + 1,
                        cost_usd: None,
                        silent: false,
                        directives: reply_directives_from_parsed(parsed_directives),
                        skill_evolution_suggested: decision_traces.len() >= 5,
                        decision_traces,
                        memories_saved,
                        memories_used,
                        memory_conflicts,
                        provider_not_configured: false,
                        experiment_context: experiment_context.clone(),
                        latency_ms: 0,
                        new_messages_start,
                        owner_notice: std::mem::take(&mut pending_owner_notice),
                        actual_provider: last_actual_provider.clone(),
                        actual_model: last_actual_model.clone(),
                    });
                }
                // Model hit token limit — add partial response and continue
                let text = response.text();
                session.push_message(Message::assistant(&text));
                messages.push(Message::assistant(&text));
                session.push_message(Message::user("Please continue."));
                messages.push(Message::user("Please continue."));
                warn!(iteration, "Max tokens hit, continuing");
                if !opts.is_fork && !opts.incognito {
                    if let Err(e) = memory.save_session_async(session).await {
                        warn!("Failed to save session on max tokens continuation: {e}");
                    }
                }
            }
            StopReason::ContentFiltered => {
                // Provider refused / safety-filtered the response (#3450).
                // Persist any partial text and surface as a structured error
                // — never fall through into the EndTurn success path.
                let text = response.text();
                let partial = if text.trim().is_empty() {
                    "[content filtered by provider]".to_string()
                } else {
                    text
                };
                warn!(
                    agent = %manifest.name,
                    iteration,
                    "LLM response blocked by provider safety / content filter"
                );
                session.push_message(Message::assistant(&partial));
                if !opts.is_fork && !opts.incognito {
                    if let Err(e) = memory.save_session_async(session).await {
                        warn!("Failed to save session on content filter: {e}");
                    }
                }
                let err = LibreFangError::ContentFiltered { message: partial };
                end_turn::log_cache_metrics(
                    agent_id_str.as_str(),
                    &total_usage,
                    classify_error_reason(&err),
                );
                return Err(err);
            }
        }
    }

    // The iteration budget is exhausted.
    // Rather than failing with `MaxIterationsExceeded` — which reaches the kernel's Err arm, alerts operators only, and leaves the user with silence — deliver the prose accumulated from intermediate tool_use iterations, marked as cut off.
    // The `hit_iteration_cap` flag lets the kernel surface an operator notification while the user still receives the partial answer (#8556).
    // #8703: a turn that only ran tools has no prose to deliver, so the notice alone would reach the user.
    // The cap exit happens outside the model's turn, so a system-prompt rule like "always reply at the end" has no point at which to run; give the model exactly one tools-disabled completion to say what it did, what is left and what failed.
    let cap_wrap_up = match last_request.take() {
        Some((last, allows_images))
            if wants_iteration_cap_wrap_up(
                &accumulated_text,
                opts.is_fork,
                opts.interrupt.as_ref().is_some_and(|i| i.is_cancelled()),
            ) =>
        {
            let request = iteration_cap_wrap_up_request(&last, &messages, allows_images);
            match call_with_retry(
                &*driver,
                request,
                Some(manifest.model.provider.as_str()),
                Some(&*retry::PROVIDER_COOLDOWN),
            )
            .await
            {
                Ok(response) => {
                    accumulate_token_usage(&mut total_usage, &response.usage);
                    iteration_cap_wrap_up_text(&response.text())
                }
                Err(e) => {
                    warn!(agent = %manifest.name, error = %e, "Iteration-cap wrap-up completion failed; delivering the cut-off notice alone");
                    None
                }
            }
        }
        _ => None,
    };
    let (text, cap_notice) = finalize_iteration_cap_text(
        cap_wrap_up.as_deref().unwrap_or(&accumulated_text),
        max_iterations,
    );
    warn!(
        agent = %manifest.name,
        iterations = max_iterations,
        response_len = text.len(),
        wrap_up = cap_wrap_up.is_some(),
        "Max iterations reached — delivering best-so-far response"
    );

    // #8556 review P6: the accumulated prose was already committed to the session by each tool-use turn's `StagedToolUseTurn::commit`, so re-pushing it here would duplicate it on reload.
    // Only the cut-off notice is new — plus, for a tool-only turn, the wrap-up the model just wrote (#8703); persist that as the turn's closing assistant message so a reload, and the model on the next turn, both see that this turn did not finish.
    session.push_message(Message::assistant(if cap_wrap_up.is_some() {
        &text
    } else {
        &cap_notice
    }));

    // Persist. Fork and incognito turns skip — both are ephemeral and must
    // not pollute canonical session history.
    repair_running_turn_before_save(
        session,
        agent_id_str.as_str(),
        "max_iterations",
        &mut new_messages_start,
    );
    if !opts.is_fork && !opts.incognito {
        if let Err(e) = memory.save_session_async(session).await {
            warn!("Failed to save session on max iterations: {e}");
        }
        // A capped turn is still a turn that happened (#8625).
        // It records the delivered text, cut-off notice included, so a later recall can tell this attempt from a finished answer instead of finding no trace of it at all.
        remember_turn_exchange(
            manifest,
            session.agent_id,
            memory,
            embedding_driver,
            user_message,
            &text,
            false,
            sender_user_id.as_deref(),
            sender_chat_scope.as_deref(),
            session_scope.as_deref(),
            Some(max_iterations),
        )
        .await;
        // Deliberately not `auto_memorize` / `context_engine.after_turn` here: a cut-off answer is the least trustworthy text in the store to distil facts from, and whether a partial turn may advance context state is a separate lifecycle question rather than part of recording that the attempt happened.
    }

    // Fire AgentLoopEnd hook on max iterations reached — with delivery.
    let ctx = crate::hooks::HookContext {
        agent_name: &manifest.name,
        agent_id: agent_id_str.as_str(),
        event: librefang_types::agent::HookEvent::AgentLoopEnd,
        data: serde_json::json!({
            // Kept as the pre-#8556 value so hook scripts filtering on it still match; `delivered` says the partial response now reaches the user.
            "reason": "max_iterations_exceeded",
            "delivered": true,
            "iterations": max_iterations,
            "session_id": session.id.to_string(),
            "is_fork": opts.is_fork,
            "response_length": text.len(),
        }),
    };
    fire_hook_best_effort(hooks, &ctx);

    // #8556 review P4: mirror `finalize_successful_end_turn`, which fires
    // `LoopPhase::Done` at the end of a normal turn. Consumers keyed on
    // "done" must see a capped turn complete too.
    if let Some(cb) = on_phase {
        cb(LoopPhase::Done);
    }

    Ok(AgentLoopResult {
        queued: None,
        response: text,
        total_usage,
        iterations: max_iterations,
        cost_usd: None,
        silent: false,
        directives: Default::default(),
        // A capped turn never finished, so it must not seed a background skill review from its trajectory (#8556).
        skill_evolution_suggested: false,
        decision_traces,
        memories_saved,
        memories_used,
        memory_conflicts,
        provider_not_configured: false,
        experiment_context: experiment_context.clone(),
        latency_ms: turn_start.elapsed().as_millis() as u64,
        new_messages_start,
        owner_notice: std::mem::take(&mut pending_owner_notice),
        actual_provider: last_actual_provider.clone(),
        actual_model: last_actual_model.clone(),
        hit_iteration_cap: true,
        truncated_by_continuation: false,
    })
}

#[cfg(test)]
mod tests;
