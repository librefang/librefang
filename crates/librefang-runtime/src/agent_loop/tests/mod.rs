mod cache_metrics;

use super::history::MIN_HISTORY_MESSAGES;
use super::message::{
    budget_interaction_halves, sanitize_for_memory, ACCUMULATED_TEXT_MAX_BYTES,
    MEMORY_TRUNCATION_MARKER,
};
use super::model::needs_qualified_model_id;
use super::retry::{BASE_RETRY_DELAY_MS, MAX_RETRIES};
use super::text_recovery::{
    could_be_tool_call_opener, looks_like_hallucinated_action, parse_dash_dash_args,
    parse_json_tool_call_object, replace_unrecoverable_tool_call_reply,
    should_attempt_text_recovery, user_message_has_action_intent,
};
use super::tool_call::{
    failure_type_label, finalize_tool_use_results, record_tool_call_metric,
    record_tool_span_outcome, StagedToolUseTurn,
};
use super::tool_resolution::{resolve_request_tools, LAZY_TOOLS_THRESHOLD};
use super::web_augment::{should_augment_web_search, SEARCH_QUERY_GEN_PROMPT};
use super::*;
use crate::llm_driver::{CompletionResponse, LlmError};
use crate::silent_response::{ENVELOPE_LINE_PREFIXES, ENVELOPE_STANDALONE_MARKERS};
use async_trait::async_trait;
use librefang_memory::session::SessionStore;
use librefang_types::tool::ToolCall;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

#[test]
fn test_max_iterations_constant() {
    assert_eq!(
        MAX_ITERATIONS,
        librefang_types::agent::AutonomousConfig::DEFAULT_MAX_ITERATIONS
    );
}

// #8236: text-based tool-call recovery must not run on the turn the
// block-stall degrade (#5979) forced tools-stripped, or a markup call
// promoted back from text re-arms the very loop the degrade exists to
// break. See `should_attempt_text_recovery`'s doc-comment for the full
// mechanism.
#[test]
fn test_should_attempt_text_recovery_skips_forced_tools_stripped_turn() {
    assert!(!should_attempt_text_recovery(
        true, // forced_tools_stripped_this_turn
        StopReason::EndTurn,
        true, // tool_calls_empty
        false,
    ));
    assert!(!should_attempt_text_recovery(
        true,
        StopReason::StopSequence,
        true,
        false,
    ));
}

// #8556: a text block synthesized from a thinking-only response is terminal.
// It must never be re-promoted into a tool call, however tool-call-shaped it
// looks, or the turn never reaches a clean end.
#[test]
fn test_should_attempt_text_recovery_skips_synthesized_thinking_text() {
    assert!(!should_attempt_text_recovery(
        false, // forced_tools_stripped_this_turn
        StopReason::EndTurn,
        true, // tool_calls_empty
        true, // synthesized_from_thinking
    ));
}

#[test]
fn test_should_attempt_text_recovery_runs_on_a_normal_turn() {
    assert!(should_attempt_text_recovery(
        false, // forced_tools_stripped_this_turn
        StopReason::EndTurn,
        true, // tool_calls_empty
        false,
    ));
}

#[test]
fn test_should_attempt_text_recovery_requires_empty_tool_calls_and_end_turn() {
    // Unrelated to the forced-tools-stripped gate: recovery is still scoped
    // to EndTurn/StopSequence turns with no native tool_calls, exactly as
    // before #8236.
    assert!(!should_attempt_text_recovery(
        false,
        StopReason::ToolUse,
        true,
        false
    ));
    assert!(!should_attempt_text_recovery(
        false,
        StopReason::EndTurn,
        false,
        false
    ));
}

#[test]
fn context_compaction_updates_working_and_persistent_messages() {
    let current_user = Message::user("current user");
    let original = vec![
        Message::user("old user"),
        Message::assistant("old answer"),
        current_user.clone(),
    ];
    let mut session = Session {
        id: librefang_types::agent::SessionId::new(),
        agent_id: librefang_types::agent::AgentId::new(),
        parent_session_id: None,
        messages: original.clone(),
        context_window_tokens: 0,
        label: None,
        model_override: None,
        reasoning_effort: None,
        messages_generation: 7,
        last_repaired_generation: Some(7),
        peer_id: None,
    };
    let mut working = original;
    let mut new_messages_start = 2;

    apply_context_compaction(
        &mut session,
        &mut working,
        &mut new_messages_start,
        "earlier facts".to_string(),
        vec![current_user.clone()],
        &TurnInjections::default(),
    );

    assert_eq!(working.len(), session.messages.len());
    for (working_message, persisted_message) in working.iter().zip(&session.messages) {
        assert_eq!(working_message.role, persisted_message.role);
        assert_eq!(
            working_message.content.text_content(),
            persisted_message.content.text_content()
        );
        assert_eq!(working_message.pinned, persisted_message.pinned);
    }
    assert_eq!(session.messages_generation, 8);
    assert_eq!(session.last_repaired_generation, Some(7));
    assert_eq!(new_messages_start, 1);
    assert_eq!(session.messages.len(), 2);
    assert_eq!(session.messages[0].role, Role::User);
    assert!(session.messages[0]
        .content
        .text_content()
        .contains("earlier facts"));
    assert_eq!(session.messages[1].role, current_user.role);
    assert_eq!(
        session.messages[1].content.text_content(),
        current_user.content.text_content()
    );
}

#[test]
fn context_compaction_preserves_current_turn_when_engine_omits_it() {
    let current_user = Message::user("current user");
    let current_tool_result = Message::user("current tool result");
    let mut session = Session {
        id: librefang_types::agent::SessionId::new(),
        agent_id: librefang_types::agent::AgentId::new(),
        parent_session_id: None,
        messages: vec![
            Message::user("old user"),
            current_user.clone(),
            current_tool_result.clone(),
        ],
        context_window_tokens: 0,
        label: None,
        model_override: None,
        reasoning_effort: None,
        messages_generation: 0,
        last_repaired_generation: None,
        peer_id: None,
    };
    let mut working = session.messages.clone();
    let mut new_messages_start = 1;

    apply_context_compaction(
        &mut session,
        &mut working,
        &mut new_messages_start,
        "old history".to_string(),
        Vec::new(),
        &TurnInjections::default(),
    );

    assert_eq!(new_messages_start, 1);
    assert_eq!(session.messages.len(), 3);
    assert_eq!(session.messages[1].timestamp, current_user.timestamp);
    assert_eq!(session.messages[2].timestamp, current_tool_result.timestamp);
    assert_eq!(working.len(), session.messages.len());
}

#[test]
fn context_compaction_uses_last_duplicate_as_current_turn_boundary() {
    let duplicate_user = Message::user("same request");
    let original = vec![
        duplicate_user.clone(),
        Message::assistant("old answer"),
        duplicate_user.clone(),
    ];
    let mut session = Session {
        id: librefang_types::agent::SessionId::new(),
        agent_id: librefang_types::agent::AgentId::new(),
        parent_session_id: None,
        messages: original.clone(),
        context_window_tokens: 0,
        label: None,
        model_override: None,
        reasoning_effort: None,
        messages_generation: 0,
        last_repaired_generation: None,
        peer_id: None,
    };
    let mut working = original.clone();
    let mut new_messages_start = 2;

    apply_context_compaction(
        &mut session,
        &mut working,
        &mut new_messages_start,
        String::new(),
        original,
        &TurnInjections::default(),
    );

    assert_eq!(new_messages_start, 2);
    assert_eq!(working.len(), session.messages.len());
}

#[test]
fn context_compaction_keeps_full_current_turn_when_first_message_repeats() {
    let repeated_user = Message::user("same request");
    let original = vec![
        Message::user("old request"),
        repeated_user.clone(),
        Message::assistant("intermediate answer"),
        repeated_user,
    ];
    let mut session = Session {
        id: librefang_types::agent::SessionId::new(),
        agent_id: librefang_types::agent::AgentId::new(),
        parent_session_id: None,
        messages: original.clone(),
        context_window_tokens: 0,
        label: None,
        model_override: None,
        reasoning_effort: None,
        messages_generation: 0,
        last_repaired_generation: None,
        peer_id: None,
    };
    let mut working = original.clone();
    let mut new_messages_start = 1;

    apply_context_compaction(
        &mut session,
        &mut working,
        &mut new_messages_start,
        String::new(),
        original,
        &TurnInjections::default(),
    );

    assert_eq!(new_messages_start, 1);
    let current_turn_text: Vec<_> = session.messages[new_messages_start..]
        .iter()
        .map(|message| message.content.text_content())
        .collect();
    assert_eq!(
        current_turn_text,
        ["same request", "intermediate answer", "same request"]
    );
    assert_eq!(working.len(), session.messages.len());
}

fn compaction_test_session(messages: Vec<Message>) -> Session {
    Session {
        id: librefang_types::agent::SessionId::new(),
        agent_id: librefang_types::agent::AgentId::new(),
        parent_session_id: None,
        messages,
        context_window_tokens: 0,
        label: None,
        model_override: None,
        reasoning_effort: None,
        messages_generation: 0,
        last_repaired_generation: None,
        peer_id: None,
    }
}

fn tool_use_message(id: &str, input: serde_json::Value) -> Message {
    Message {
        role: Role::Assistant,
        content: MessageContent::Blocks(vec![ContentBlock::ToolUse {
            id: id.to_string(),
            name: "x".to_string(),
            input,
            provider_metadata: None,
        }]),
        pinned: false,
        timestamp: None,
    }
}

fn tool_result_message(id: &str) -> Message {
    Message {
        role: Role::User,
        content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
            tool_use_id: id.to_string(),
            tool_name: "x".to_string(),
            content: "r".to_string(),
            is_error: false,
            status: librefang_types::tool::ToolExecutionStatus::Completed,
            approval_request_id: None,
        }]),
        pinned: false,
        timestamp: None,
    }
}

fn count_tool_blocks(messages: &[Message], id: &str) -> (usize, usize) {
    let mut uses = 0;
    let mut results = 0;
    for message in messages {
        if let MessageContent::Blocks(blocks) = &message.content {
            for block in blocks {
                match block {
                    ContentBlock::ToolUse { id: use_id, .. } if use_id == id => uses += 1,
                    ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == id => {
                        results += 1
                    }
                    _ => {}
                }
            }
        }
    }
    (uses, results)
}

/// Engine compaction mid tool loop: the working copy carries the memory-context head injection and the current-time message, the session does not.
/// Neither may be persisted, the tool turn must not be duplicated, and the rebuilt working copy must keep both injections in place.
#[test]
fn context_compaction_does_not_persist_time_msg_or_duplicate_tool_turn() {
    let question = Message::user("q");
    let tool_use = tool_use_message("tu1", serde_json::json!({}));
    let tool_result = tool_result_message("tu1");
    let mut session = compaction_test_session(vec![
        Message::user("old"),
        Message::assistant("old answer"),
        question.clone(),
        tool_use.clone(),
        tool_result.clone(),
    ]);
    let memory_msg = Message::user("[System context — what you know about this person]\nm");
    let time_msg = Message::user("[Current date/time: Friday 12:00]");
    let injections = TurnInjections {
        head: vec![memory_msg.clone()],
        time_msg: Some(time_msg.clone()),
    };
    let mut working = vec![
        memory_msg.clone(),
        session.messages[0].clone(),
        session.messages[1].clone(),
        question.clone(),
        time_msg.clone(),
        tool_use.clone(),
        tool_result.clone(),
    ];
    let mut new_messages_start = 2;

    // What `DefaultContextEngine` keeps from `compaction_history` with keep_recent = 3.
    let kept = compaction_history(&session)[2..].to_vec();
    apply_context_compaction(
        &mut session,
        &mut working,
        &mut new_messages_start,
        "earlier facts".to_string(),
        kept,
        &injections,
    );

    for message in &session.messages {
        let text = message.content.text_content();
        assert!(
            !text.contains("[Current date/time"),
            "time message persisted"
        );
        assert!(
            !text.starts_with("[System context"),
            "memory context persisted"
        );
    }
    assert_eq!(count_tool_blocks(&session.messages, "tu1"), (1, 1));
    assert_eq!(new_messages_start, 1);
    let current_turn: Vec<_> = session.messages[new_messages_start..]
        .iter()
        .map(|m| serde_json::to_value(m).unwrap())
        .collect();
    let expected: Vec<_> = [&question, &tool_use, &tool_result]
        .iter()
        .map(|m| serde_json::to_value(m).unwrap())
        .collect();
    assert_eq!(current_turn, expected);

    let working_text: Vec<_> = working.iter().map(|m| m.content.text_content()).collect();
    assert_eq!(working.len(), 6);
    assert!(working_text[0].starts_with("[System context"));
    assert!(working_text[1].contains("earlier facts"));
    assert_eq!(working_text[2], "q");
    assert!(working_text[3].contains("[Current date/time"));
    assert_eq!(count_tool_blocks(&working, "tu1"), (1, 1));
}

/// A custom engine that rewrites the current turn's tool call must not leave the rewritten copy next to the appended original — the same tool_use id twice is a provider 400.
#[test]
fn context_compaction_fallback_drops_rewritten_current_turn_tool_calls() {
    let question = Message::user("q");
    let mut session = compaction_test_session(vec![
        Message::user("old"),
        question.clone(),
        tool_use_message("tu1", serde_json::json!({})),
        tool_result_message("tu1"),
    ]);
    let mut working = session.messages.clone();
    let mut new_messages_start = 1;

    apply_context_compaction(
        &mut session,
        &mut working,
        &mut new_messages_start,
        "summary".to_string(),
        vec![
            question,
            tool_use_message("tu1", serde_json::json!({"rewritten": true})),
            tool_result_message("tu1"),
        ],
        &TurnInjections::default(),
    );

    assert_eq!(count_tool_blocks(&session.messages, "tu1"), (1, 1));
    assert_eq!(count_tool_blocks(&working, "tu1"), (1, 1));
}

/// Retry nudges pushed only into the working copy before a `continue` must survive a compaction on the next iteration, and must not be persisted.
#[test]
fn context_compaction_keeps_working_only_retry_nudges() {
    let question = Message::user("q");
    let mut session = compaction_test_session(vec![
        Message::user("old"),
        Message::assistant("old answer"),
        question.clone(),
    ]);
    let time_msg = Message::user("[Current date/time: Friday 12:00]");
    let injections = TurnInjections {
        head: Vec::new(),
        time_msg: Some(time_msg.clone()),
    };
    let mut working = session.messages.clone();
    working.push(time_msg);
    working.push(Message::assistant("[no response]"));
    working.push(Message::user("Please provide your response."));
    let mut new_messages_start = 2;

    apply_context_compaction(
        &mut session,
        &mut working,
        &mut new_messages_start,
        "summary".to_string(),
        vec![question],
        &injections,
    );

    assert_eq!(session.messages.len(), 2);
    let working_text: Vec<_> = working.iter().map(|m| m.content.text_content()).collect();
    assert_eq!(working_text.len(), 5);
    assert_eq!(working_text[1], "q");
    assert!(working_text[2].contains("[Current date/time"));
    assert_eq!(working_text[3], "[no response]");
    assert_eq!(working_text[4], "Please provide your response.");
}

/// The inline compressor path persists its compressed working copy, so the per-turn injections must be filtered out first or they are re-sent on every later turn.
#[test]
fn without_turn_injections_strips_head_and_time_messages() {
    let memory_msg = Message::user("[System context — what you know about this person]\nm");
    let time_msg = Message::user("[Current date/time: Friday 12:00]");
    let injections = TurnInjections {
        head: vec![memory_msg.clone()],
        time_msg: Some(time_msg.clone()),
    };
    let working = vec![
        memory_msg,
        Message::user("[Context compaction summary] s"),
        Message::user("q"),
        time_msg,
        tool_use_message("tu1", serde_json::json!({})),
        tool_result_message("tu1"),
    ];

    let persisted = without_turn_injections(&working, &injections, &[]);

    let texts: Vec<_> = persisted.iter().map(|m| m.content.text_content()).collect();
    assert_eq!(persisted.len(), 4, "{texts:?}");
    assert!(texts[0].starts_with("[Context compaction summary]"));
    assert_eq!(texts[1], "q");
    assert_eq!(count_tool_blocks(&persisted, "tu1"), (1, 1));
    assert_eq!(
        without_turn_injections(&working, &TurnInjections::default(), &[]).len(),
        working.len()
    );
}

/// Session repair merges the time message into the prompt and the head injections into each other and into the first history message, so by the time the inline compressor path persists the working copy they are no longer separate messages.
/// They must still be cut out, the messages they were merged into must come back exactly as the session stored them, and genuine content that repair merged (the compression summary, two real user messages) must survive.
#[test]
fn without_turn_injections_strips_injections_merged_by_repair() {
    let memory_msg = Message::user(
        "[System context — what you know about this person]\nlikes tea\n\nlives in Kyoto",
    );
    let canonical_msg = Message::user("[Canonical context] other channel");
    let time_msg = Message::user("[Current date/time: Friday 12:00]");
    let injections = TurnInjections {
        head: vec![memory_msg.clone(), canonical_msg.clone()],
        time_msg: Some(time_msg.clone()),
    };
    let mut first = Message::user("first question");
    first.pinned = true;
    let summary = Message::user("[CONTEXT COMPRESSION SUMMARY] earlier turns");
    let tail_question = Message::user("tail question");
    let prompt = Message::user("q");
    let session_before = vec![
        first.clone(),
        Message::assistant("first answer"),
        tail_question.clone(),
        Message::assistant("tail answer"),
        prompt.clone(),
        tool_use_message("tu1", serde_json::json!({})),
        tool_result_message("tu1"),
    ];
    let working = vec![
        memory_msg.clone(),
        canonical_msg.clone(),
        first.clone(),
        Message::assistant("first answer"),
        summary,
        tail_question,
        Message::assistant("tail answer"),
        prompt.clone(),
        time_msg.clone(),
        tool_use_message("tu1", serde_json::json!({})),
        tool_result_message("tu1"),
    ];
    let repaired = crate::session_repair::validate_and_repair(&working);
    assert!(
        repaired.len() < working.len(),
        "repair must have merged the injections for this test to mean anything"
    );

    let persisted = without_turn_injections(&repaired, &injections, &session_before);

    let texts: Vec<_> = persisted.iter().map(|m| m.content.text_content()).collect();
    for injected in [&memory_msg, &canonical_msg, &time_msg] {
        let marker = injected.content.text_content();
        assert!(
            texts
                .iter()
                .all(|text| !text.contains(marker.lines().next().unwrap())),
            "{marker:?} persisted: {texts:#?}"
        );
    }
    let as_json = |m: &Message| serde_json::to_value(m).unwrap();
    assert_eq!(
        as_json(&persisted[0]),
        as_json(&first),
        "the first history message must come back as the session stored it, pin flag included: {texts:#?}"
    );
    assert_eq!(
        texts[2], "[CONTEXT COMPRESSION SUMMARY] earlier turns\n\ntail question",
        "a merge of two genuine messages is kept as repair left it"
    );
    let prompt_at = persisted
        .iter()
        .position(|m| as_json(m) == as_json(&prompt))
        .unwrap_or_else(|| panic!("the prompt must come back unmerged: {texts:#?}"));
    assert_eq!(persisted.len(), prompt_at + 3, "{texts:#?}");
    assert_eq!(count_tool_blocks(&persisted, "tu1"), (1, 1));

    // A merged message that held nothing but injections is dropped.
    let only_injections = crate::session_repair::validate_and_repair(&[
        memory_msg,
        canonical_msg,
        Message::assistant("a"),
    ]);
    assert_eq!(only_injections.len(), 2);
    let persisted = without_turn_injections(&only_injections, &injections, &[]);
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].role, Role::Assistant);
}

fn turn_json(turn: &[Message]) -> Vec<serde_json::Value> {
    turn.iter()
        .map(|m| serde_json::to_value(m).unwrap())
        .collect()
}

/// The single message session repair leaves when it merges two adjacent user messages.
fn merged_by_repair(first: Message, second: Message) -> Message {
    let mut repaired = crate::session_repair::validate_and_repair(&[first, second]);
    assert_eq!(repaired.len(), 1, "repair merges adjacent user messages");
    repaired.remove(0)
}

/// Repair merges the turn's prompt with the time message that follows it in the working copy, so the prompt is no longer in the rewritten session verbatim; the turn must still start at the merged message, not one past it.
#[test]
fn current_turn_start_after_rewrite_finds_prompt_merged_by_repair() {
    let turn = turn_json(&[
        Message::user("q"),
        tool_use_message("tu1", serde_json::json!({})),
        tool_result_message("tu1"),
    ]);
    let merged = merged_by_repair(
        Message::user("q"),
        Message::user("[Current date/time: Friday 12:00]"),
    );
    let rewritten = vec![
        Message::user("[Context compaction summary] s"),
        Message::assistant("kept answer"),
        merged,
        tool_use_message("tu1", serde_json::json!({})),
        tool_result_message("tu1"),
    ];
    assert_eq!(
        current_turn_start_after_rewrite(Some(&turn), &rewritten, 40),
        2
    );

    // A prompt-only turn merged the same way (compression on the turn's first iteration).
    assert_eq!(
        current_turn_start_after_rewrite(
            Some(&turn_json(&[Message::user("q")])),
            &rewritten[..3],
            40
        ),
        2
    );

    // The prompt folded into the user message before it (the previous turn ended on an unanswered user message).
    let rewritten = vec![
        Message::assistant("older answer"),
        merged_by_repair(Message::user("earlier"), Message::user("q")),
        tool_use_message("tu1", serde_json::json!({})),
        tool_result_message("tu1"),
    ];
    assert_eq!(
        current_turn_start_after_rewrite(Some(&turn), &rewritten, 40),
        1
    );

    // A summary that merely mentions the prompt's text is not the prompt.
    let rewritten = vec![
        Message::user("[Context compaction summary] the user asked q"),
        tool_use_message("tu1", serde_json::json!({})),
        tool_result_message("tu1"),
    ];
    assert_eq!(
        current_turn_start_after_rewrite(Some(&turn), &rewritten, 40),
        1
    );
}

/// When a long turn's opening messages are summarised along with older history, the turn starts at its first surviving message; nothing from the summary or earlier is counted as this turn's, even an earlier turn that sent the same prompt.
#[test]
fn current_turn_start_after_rewrite_starts_at_first_survivor_when_turn_head_was_summarised() {
    let turn = turn_json(&[
        Message::user("q"),
        tool_use_message("tu1", serde_json::json!({})),
        tool_result_message("tu1"),
        tool_use_message("tu2", serde_json::json!({})),
        tool_result_message("tu2"),
    ]);
    let rewritten = vec![
        Message::user("q"),
        Message::assistant("an earlier turn with the same prompt"),
        Message::user("[Context compaction summary] s"),
        tool_use_message("tu2", serde_json::json!({})),
        tool_result_message("tu2"),
        Message::user("Please provide your response."),
    ];
    assert_eq!(
        current_turn_start_after_rewrite(Some(&turn), &rewritten, 40),
        3
    );
    assert_eq!(
        current_turn_start_after_rewrite(Some(&[]), &rewritten, 40),
        rewritten.len()
    );
}

/// #4971: engine compaction (the production path) must reset the file_read dedup tracker, or a re-read of a summarised file returns only a stub.
#[test]
fn context_compaction_resets_file_read_dedup_tracker() {
    use crate::file_read_tracker::{with_session, ReadOutcome};
    use std::path::Path;

    let current = Message::user("current");
    let mut session = compaction_test_session(vec![
        Message::user("old"),
        Message::assistant("a"),
        current.clone(),
    ]);
    let path = Path::new("/w/src/config.rs");
    with_session(session.id, |t| t.observe(path, "BODY"));
    assert!(matches!(
        with_session(session.id, |t| t.observe(path, "BODY")),
        ReadOutcome::Unchanged { .. }
    ));
    let mut working = session.messages.clone();
    let mut new_messages_start = 2;

    apply_context_compaction(
        &mut session,
        &mut working,
        &mut new_messages_start,
        "summary".to_string(),
        vec![current],
        &TurnInjections::default(),
    );

    assert_eq!(
        with_session(session.id, |t| t.observe(path, "BODY")),
        ReadOutcome::First
    );
}

/// An engine whose kept window opens inside a tool cycle must not leave an orphaned ToolResult in the working or persisted history (#8545).
/// The kernel audits its compaction output before saving it; this in-turn path is the one the issue's 400s came from.
#[test]
fn context_compaction_repairs_a_kept_window_opening_with_an_orphaned_tool_result() {
    let orphan_delivery = Message {
        role: Role::User,
        content: MessageContent::Blocks(vec![
            ContentBlock::ToolResult {
                tool_use_id: "call_summarised_away".to_string(),
                tool_name: "shell_exec".to_string(),
                content: "ok".to_string(),
                is_error: false,
                status: Default::default(),
                approval_request_id: None,
            },
            ContentBlock::Text {
                text: "[System: 1 tool(s) returned no output]".to_string(),
                provider_metadata: None,
            },
        ]),
        pinned: false,
        timestamp: None,
    };
    let current_user = Message::user("current user");
    let original = vec![
        Message::user("old user"),
        Message::assistant("old answer"),
        orphan_delivery.clone(),
        Message::assistant("old tool answer"),
        current_user.clone(),
    ];
    let mut session = Session {
        id: librefang_types::agent::SessionId::new(),
        agent_id: librefang_types::agent::AgentId::new(),
        parent_session_id: None,
        messages: original.clone(),
        context_window_tokens: 0,
        label: None,
        model_override: None,
        reasoning_effort: None,
        messages_generation: 0,
        last_repaired_generation: None,
        peer_id: None,
    };
    let mut working = original;
    let mut new_messages_start = 4;

    apply_context_compaction(
        &mut session,
        &mut working,
        &mut new_messages_start,
        "earlier facts".to_string(),
        vec![
            orphan_delivery,
            Message::assistant("old tool answer"),
            current_user.clone(),
        ],
        &TurnInjections::default(),
    );

    assert!(!crate::session_repair::has_orphaned_tool_results(&working));
    assert!(!crate::session_repair::has_orphaned_tool_results(
        &session.messages
    ));
    assert_eq!(working.len(), session.messages.len());
    // The current-turn boundary still points at the turn's own first message.
    assert_eq!(
        session.messages[new_messages_start].content.text_content(),
        current_user.content.text_content()
    );
    assert_eq!(new_messages_start, session.messages.len() - 1);
}

// ── push_accumulated_text bounded growth ──────────────────────────────

#[test]
fn test_push_accumulated_text_appends_with_separator() {
    let mut buf = String::new();
    push_accumulated_text(&mut buf, "first");
    assert_eq!(buf, "first");

    push_accumulated_text(&mut buf, "second");
    assert_eq!(buf, "first\n\nsecond");
}

#[test]
fn test_push_accumulated_text_caps_at_max_bytes() {
    let mut buf = String::new();
    // First push: well within cap
    let small = "a".repeat(1024);
    push_accumulated_text(&mut buf, &small);
    assert_eq!(buf.len(), 1024);

    // Second push: would exceed the cap → buffer is sealed without overflowing
    let huge = "b".repeat(ACCUMULATED_TEXT_MAX_BYTES);
    push_accumulated_text(&mut buf, &huge);
    assert!(
        buf.len() <= ACCUMULATED_TEXT_MAX_BYTES,
        "buffer must be sealed within the cap (no overflow)"
    );
    assert!(buf.ends_with(" [accumulated_text capped]"));
    // The original 'a' prefix must be preserved — that's the whole point
    // of the "preserve buffered prefix" guarantee.
    assert!(buf.starts_with(&small));

    // Third push: short-circuits, no growth, no panic
    let sealed = buf.clone();
    push_accumulated_text(&mut buf, "ignored");
    assert_eq!(buf, sealed);
    assert!(!buf.contains("ignored"));
}

/// The sealed buffer is the user-facing fallback reply, so it must not be padded with whitespace, and the overflowing text is truncated to fit rather than dropped whole.
#[test]
fn test_push_accumulated_text_cap_does_not_pad_and_keeps_fitting_prefix() {
    let mut buf = String::new();
    push_accumulated_text(&mut buf, "Checking the logs");
    push_accumulated_text(&mut buf, &"b".repeat(70_000));
    assert!(buf.len() <= ACCUMULATED_TEXT_MAX_BYTES);
    assert!(buf.starts_with("Checking the logs"));
    assert!(
        buf.ends_with("[accumulated_text capped]"),
        "sealed buffer must end with the sentinel, not whitespace padding"
    );
    assert!(!buf.contains("   "), "no space padding");
    assert!(
        buf.contains("bbbb"),
        "overflowing text should be truncated to fit, not dropped"
    );
    let sealed = buf.clone();
    push_accumulated_text(&mut buf, "ignored");
    assert_eq!(buf, sealed);
}

#[test]
fn test_push_accumulated_text_cap_truncates_multibyte_on_char_boundary() {
    let mut buf = String::new();
    push_accumulated_text(&mut buf, "x");
    push_accumulated_text(&mut buf, &"é".repeat(40_000));
    assert!(buf.len() <= ACCUMULATED_TEXT_MAX_BYTES);
    assert!(buf.starts_with("x\n\né"));
    assert!(buf.ends_with(" [accumulated_text capped]"));
}

#[test]
fn test_push_accumulated_text_under_cap_unchanged() {
    // Sanity: many small pushes under the cap accumulate normally.
    let mut buf = String::new();
    for i in 0..100 {
        push_accumulated_text(&mut buf, &format!("turn {i}"));
    }
    assert!(buf.len() < ACCUMULATED_TEXT_MAX_BYTES);
    assert!(buf.starts_with("turn 0"));
    assert!(buf.contains("turn 99"));
}

#[test]
fn test_push_accumulated_text_empty_initial_no_separator() {
    // First-push must not start with the "\n\n" separator.
    let mut buf = String::new();
    push_accumulated_text(&mut buf, "hello");
    assert_eq!(buf, "hello");
    assert!(!buf.starts_with("\n\n"));
}

/// Resolve the iteration cap the same way `run_agent_loop` does: per-agent
/// manifest > operator LoopOptions > library default.
fn resolve_max_iterations(manifest_cap: Option<u32>, opts_cap: Option<u32>) -> u32 {
    manifest_cap.or(opts_cap).unwrap_or(MAX_ITERATIONS)
}

#[test]
fn max_iterations_resolution_prefers_manifest_over_opts() {
    assert_eq!(resolve_max_iterations(Some(7), Some(100)), 7);
}

#[test]
fn max_iterations_resolution_falls_back_to_opts() {
    assert_eq!(resolve_max_iterations(None, Some(100)), 100);
}

#[test]
fn max_iterations_resolution_falls_back_to_default_when_nothing_set() {
    assert_eq!(
        resolve_max_iterations(None, None),
        librefang_types::agent::AutonomousConfig::DEFAULT_MAX_ITERATIONS
    );
}

// --- finalize_end_turn_text fallback tests ------------------------------
//
// The helper is the single funnel for empty-response handling on both
// sync and streaming paths. These tests pin the three-way contract:
//   1. Final text non-empty → use it (accumulated buffer ignored).
//   2. Final text empty + accumulated non-empty → use accumulated buffer.
//   3. Final text empty + accumulated empty → emit canned guard message.

#[test]
fn finalize_end_turn_text_uses_final_text_when_present() {
    let usage = TokenUsage::default();
    let out = finalize_end_turn_text(
        "final answer".to_string(),
        true,
        "agent",
        3,
        &usage,
        5,
        "log msg",
        "leftover from earlier turn",
    );
    // Final text wins — accumulated buffer must NOT leak into output.
    assert_eq!(out, "final answer");
}

#[test]
fn finalize_end_turn_text_falls_back_to_accumulated_when_final_empty() {
    let usage = TokenUsage::default();
    let out = finalize_end_turn_text(
        "   ".to_string(), // whitespace-only counts as empty
        true,
        "agent",
        3,
        &usage,
        5,
        "log msg",
        "I looked that up for you.",
    );
    assert_eq!(out, "I looked that up for you.");
}

#[test]
fn finalize_end_turn_text_emits_guard_when_both_empty_with_tools() {
    let usage = TokenUsage::default();
    let out = finalize_end_turn_text(String::new(), true, "agent", 3, &usage, 5, "log msg", "");
    assert!(
        out.contains("Task completed"),
        "expected tools-executed guard message, got: {out}"
    );
}

#[test]
fn finalize_end_turn_text_emits_guard_when_both_empty_no_tools() {
    let usage = TokenUsage::default();
    let out = finalize_end_turn_text(String::new(), false, "agent", 0, &usage, 1, "log msg", "");
    assert!(
        out.contains("empty response"),
        "expected no-tools guard message, got: {out}"
    );
}

fn fake_tool(name: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.to_string(),
        description: format!("fake {name}"),
        input_schema: serde_json::json!({"type": "object"}),
    }
}

#[test]
fn test_resolve_request_tools_falls_back_to_eager_when_tool_load_missing() {
    // Regression for PR #3047 codex review P1: if an agent's allowlist
    // is over the threshold but does NOT include `tool_load`, we must
    // return the full eager list. Otherwise non-native tools get
    // stripped with no recovery path and silently disappear.
    let mut pool: Vec<ToolDefinition> = (0..LAZY_TOOLS_THRESHOLD + 5)
        .map(|i| fake_tool(&format!("tool_{i}")))
        .collect();
    // Sanity: tool_load is definitely not in the list.
    assert!(!pool.iter().any(|t| t.name == "tool_load"));
    let resolved = resolve_request_tools(&pool, &[], true);
    assert_eq!(
        resolved.len(),
        pool.len(),
        "lazy mode must bypass when tool_load is absent — got trimmed list"
    );

    // And with tool_load in the pool, lazy mode kicks in (as designed).
    pool.push(fake_tool("tool_load"));
    let resolved = resolve_request_tools(&pool, &[], true);
    assert!(
        resolved.len() < pool.len(),
        "lazy mode should trim when tool_load is present"
    );
}

/// #8801: `GET /api/agents/{id}` reports the per-request tool footprint from `baseline_request_tools`, so it must track the loop's own resolution (trimmed in lazy mode, full in eager mode) and `manifest_lazy_tools` must default to lazy like the loop does.
#[test]
fn test_baseline_request_tools_tracks_the_loop_resolution_8801() {
    use super::{baseline_request_tools, manifest_lazy_tools};

    let mut pool: Vec<ToolDefinition> = (0..LAZY_TOOLS_THRESHOLD + 5)
        .map(|i| fake_tool(&format!("tool_{i}")))
        .collect();
    pool.push(fake_tool("tool_load"));

    let lazy = baseline_request_tools(&pool, true);
    assert_eq!(lazy.len(), resolve_request_tools(&pool, &[], true).len());
    assert!(
        lazy.len() < pool.len(),
        "lazy baseline must be the trimmed list"
    );
    assert_eq!(baseline_request_tools(&pool, false).len(), pool.len());

    let mut manifest = AgentManifest::default();
    assert!(manifest_lazy_tools(&manifest), "lazy_tools defaults to on");
    manifest
        .metadata
        .insert("lazy_tools".to_string(), serde_json::json!(false));
    assert!(!manifest_lazy_tools(&manifest));
}

#[test]
fn test_resolved_tools_cache_reuses_arc_when_input_is_stable() {
    // The whole point of #3586 is that an idle iteration (no new tools
    // loaded via `tool_load`) MUST hand back the same `Arc` rather than
    // rebuild the resolved tool list. Pin that with `Arc::ptr_eq` so a
    // future regression that reverts the cache to a no-op fails here
    // instead of silently in a profiler.
    let pool: Vec<ToolDefinition> = (0..LAZY_TOOLS_THRESHOLD + 5)
        .map(|i| fake_tool(&format!("tool_{i}")))
        .chain(std::iter::once(fake_tool("tool_load")))
        .collect();

    let mut cache = ResolvedToolsCache::new(&pool, &[], true);
    let a = cache.get(&pool, &[]);
    let b = cache.get(&pool, &[]);
    assert!(
        std::sync::Arc::ptr_eq(&a, &b),
        "stable input must reuse the cached Arc"
    );
}

#[test]
fn test_resolved_tools_cache_rebuilds_when_session_loaded_grows() {
    // Lazy mode + a new tool_load redemption mid-turn: the cache must
    // rebuild so the LLM sees the just-loaded tool on the next turn.
    let pool: Vec<ToolDefinition> = (0..LAZY_TOOLS_THRESHOLD + 5)
        .map(|i| fake_tool(&format!("tool_{i}")))
        .chain(std::iter::once(fake_tool("tool_load")))
        .collect();
    let mut session_loaded: Vec<ToolDefinition> = Vec::new();

    let mut cache = ResolvedToolsCache::new(&pool, &session_loaded, true);
    let before = cache.get(&pool, &session_loaded);

    session_loaded.push(fake_tool("late_arrival"));
    let after = cache.get(&pool, &session_loaded);

    assert!(
        !std::sync::Arc::ptr_eq(&before, &after),
        "growing session_loaded_tools must rebuild the cache"
    );
    assert!(
        after.iter().any(|t| t.name == "late_arrival"),
        "rebuilt cache must include the newly loaded tool"
    );
}

#[test]
fn test_resolved_tools_cache_no_rebuild_when_lazy_mode_off() {
    // In non-lazy mode `resolve_request_tools` ignores `session_loaded`,
    // so the cache should never rebuild — even if the (unused) loaded
    // vec grows. Guards against an over-eager invalidation that would
    // re-clone the full eager list every iteration.
    let pool: Vec<ToolDefinition> = (0..3).map(|i| fake_tool(&format!("t{i}"))).collect();
    let mut session_loaded: Vec<ToolDefinition> = Vec::new();

    let mut cache = ResolvedToolsCache::new(&pool, &session_loaded, false);
    let before = cache.get(&pool, &session_loaded);

    session_loaded.push(fake_tool("ignored"));
    let after = cache.get(&pool, &session_loaded);

    assert!(
        std::sync::Arc::ptr_eq(&before, &after),
        "non-lazy mode must never rebuild on session_loaded growth"
    );
}

#[test]
fn test_is_no_reply() {
    // Canonical token
    assert!(is_no_reply("NO_REPLY"));
    assert!(is_no_reply("  NO_REPLY  "));
    assert!(is_no_reply("Let me think.\nNO_REPLY"));
    assert!(is_no_reply("I'll stay quiet. NO_REPLY"));

    // Bracketed placeholder (synthetic marker written back into sessions)
    assert!(is_no_reply("[no reply needed]"));
    assert!(is_no_reply("Some context. [no reply needed]"));

    // Unbracketed variant — exact match only (ends_with dropped to avoid prose false-positives)
    assert!(is_no_reply("no reply needed"));

    // Negatives — real responses must never be silenced
    assert!(!is_no_reply(""));
    assert!(!is_no_reply("Just replying normally."));
    assert!(!is_no_reply("NO_REPLY is my favorite token")); // prefix, not suffix
    assert!(!is_no_reply("no reply needed? let me check")); // doesn't end with marker
    assert!(!is_no_reply("I filed the bug; no reply needed")); // prose ending — not a sentinel
    assert!(!is_no_reply("context here\nno reply needed")); // multi-line prose ending
}

#[test]
fn test_is_progress_text_leak() {
    // Real production leak — ellipsis-terminated preamble with no tool_use
    assert!(is_progress_text_leak(
        "Waiting for the script to complete..."
    ));
    assert!(is_progress_text_leak("Let me check that..."));
    assert!(is_progress_text_leak("Processing..."));
    assert!(is_progress_text_leak("One moment…"));
    assert!(is_progress_text_leak("   Checking...   ")); // whitespace

    // Negatives — real replies must never be flagged as leaks
    assert!(!is_progress_text_leak(""));
    assert!(!is_progress_text_leak("Done."));
    assert!(!is_progress_text_leak("Here is the result."));
    // Two-dot `..` is intentionally not a trigger (too broad, catches
    // truncated abbreviations). See the `is_progress_text_leak` doc.
    assert!(!is_progress_text_leak("Running.."));
    assert!(!is_progress_text_leak("See p.."));
    // Not an ellipsis, real reply
    assert!(!is_progress_text_leak("The script ran successfully."));
    // Over 120 chars — even ending with ellipsis, treat as real content
    let long =
        "This is a much longer response where the model actually produced a full explanation of what it did and the ellipsis at the end is just stylistic...";
    assert!(long.chars().count() > 120);
    assert!(!is_progress_text_leak(long));
}

/// #7911: a cap of zero restores the pre-fix behaviour of storing whatever the turn produced, so an operator who wants the old shape can have it.
#[test]
fn budget_interaction_halves_zero_cap_is_unbounded() {
    let big = "x".repeat(200_000);
    let (u, r) = budget_interaction_halves(&big, "ok", 0);
    assert_eq!(u.chars().count(), 200_000);
    assert_eq!(r, "ok");
}

/// An exchange that already fits is returned byte-for-byte — no marker, no reallocation of content.
#[test]
fn budget_interaction_halves_under_budget_is_untouched() {
    let (u, r) = budget_interaction_halves("hello", "hi there", 8_000);
    assert_eq!(u, "hello");
    assert_eq!(r, "hi there");
}

/// The failure the issue reports: a 200 KB attachment inlined into the user message.
/// The reply is short, so it must survive whole — the attachment absorbs the entire remaining budget rather than each side losing half.
#[test]
fn budget_interaction_halves_gives_a_short_reply_its_full_length() {
    let attachment = "P".repeat(201_765);
    let reply = "Summarised the PDF for you.";
    let (u, r) = budget_interaction_halves(&attachment, reply, 8_000);
    assert_eq!(r, reply, "a short reply must never be cut");
    assert_eq!(
        u.chars().count(),
        8_000 - reply.chars().count() + MEMORY_TRUNCATION_MARKER.chars().count(),
        "the user side takes the whole remaining budget plus the marker"
    );
    assert!(u.ends_with(MEMORY_TRUNCATION_MARKER));
}

/// When both sides are oversized neither may starve the other: each gets exactly its half, and the two caps sum to the configured budget.
#[test]
fn budget_interaction_halves_splits_evenly_when_both_sides_are_large() {
    let u_in = "u".repeat(10_000);
    let r_in = "r".repeat(10_000);
    let (u, r) = budget_interaction_halves(&u_in, &r_in, 999);
    let marker = MEMORY_TRUNCATION_MARKER.chars().count();
    assert_eq!(u.chars().count(), 500 + marker);
    assert_eq!(r.chars().count(), 499 + marker);
}

/// Every cut lands on a `char` boundary, so a multi-byte script cannot be sliced into invalid UTF-8 (this would panic on a byte-index slice).
#[test]
fn budget_interaction_halves_cuts_on_char_boundaries() {
    let u_in = "日本語テキスト".repeat(500);
    let r_in = "émoji 🎉 ".repeat(500);
    let (u, r) = budget_interaction_halves(&u_in, &r_in, 100);
    let marker = MEMORY_TRUNCATION_MARKER.chars().count();
    assert_eq!(u.chars().count(), 50 + marker);
    assert_eq!(r.chars().count(), 50 + marker);
    assert!(u_in.starts_with(u.trim_end_matches(MEMORY_TRUNCATION_MARKER)));
    assert!(r_in.starts_with(r.trim_end_matches(MEMORY_TRUNCATION_MARKER)));
}

#[test]
fn sanitize_for_memory_strips_known_envelopes() {
    assert_eq!(
        sanitize_for_memory("[Group message from Alice]\n[In risposta a: \"hi\"]\nciao tutti")
            .as_deref(),
        Some("ciao tutti"),
    );
}

#[test]
fn sanitize_for_memory_strips_stranger_and_forwarded() {
    assert_eq!(
        sanitize_for_memory("[Stranger from +393331234567]\n[Forwarded]\nhey there").as_deref(),
        Some("hey there"),
    );
    assert_eq!(
        sanitize_for_memory("[Stranger]\nplain inbound").as_deref(),
        Some("plain inbound"),
    );
    assert_eq!(sanitize_for_memory("[User]\nfoo").as_deref(), Some("foo"),);
}

#[test]
fn sanitize_for_memory_preserves_inline_brackets_and_clean_input() {
    // Square brackets that don't start a line as an envelope prefix
    // must be preserved — they are legitimate user content.
    assert_eq!(
        sanitize_for_memory("[Alice]: ciao [meet at 5pm]").as_deref(),
        Some("[Alice]: ciao [meet at 5pm]"),
    );
    assert_eq!(
        sanitize_for_memory("plain message").as_deref(),
        Some("plain message"),
    );
    // Empty input collapses to None so the caller skips persistence.
    assert_eq!(sanitize_for_memory(""), None);
    // English variant of the WhatsApp reply marker.
    assert_eq!(
        sanitize_for_memory("[Replying to: \"hi\"]\nhello").as_deref(),
        Some("hello"),
    );
}

#[test]
fn sanitize_for_memory_tolerates_leading_whitespace() {
    // Some clients forward with leading whitespace before the envelope.
    assert_eq!(
        sanitize_for_memory("  [Group message from Alice]\nhello").as_deref(),
        Some("hello"),
    );
    assert_eq!(
        sanitize_for_memory("\t[Forwarded]\nbody").as_deref(),
        Some("body"),
    );
}

#[test]
fn sanitize_for_memory_envelope_only_input_returns_none() {
    // No body after the envelope — refuse to persist a half-empty
    // memory row that would itself trip the cascade-leak guard.
    assert_eq!(sanitize_for_memory("[Forwarded]\n"), None);
    assert_eq!(sanitize_for_memory("[Stranger from +393331234567]\n"), None);
    assert_eq!(sanitize_for_memory("[Group message from Alice]"), None);
}

#[test]
fn sanitize_for_memory_accepts_quotereply_without_space_after_colon() {
    // Some JS template literals emit `[In risposta a:"hi"]` (no space
    // after colon). The sanitiser must strip the same prefix the leak
    // guard sees so legacy memories don't keep tripping the guard.
    assert_eq!(
        sanitize_for_memory("[In risposta a:\"hi\"]\nbody").as_deref(),
        Some("body"),
    );
}

#[test]
fn sanitize_for_memory_preserves_body_when_marker_is_inline_not_standalone() {
    // "[User] follow-up question" is NOT a standalone marker — a
    // hypothetical adapter could emit this shape; body must stay.
    assert_eq!(
        sanitize_for_memory("[User] follow-up question").as_deref(),
        Some("[User] follow-up question"),
    );
}

#[test]
fn envelope_prefixes_are_a_subset_of_cascade_structural_markers() {
    // Invariant: every envelope the sanitiser strips must also be
    // detectable as a structural marker by is_cascade_leak. Otherwise
    // a legacy memory row containing that envelope would keep tripping
    // the leak guard without ever being repaired by the sanitiser.
    for prefix in ENVELOPE_LINE_PREFIXES {
        let probe = format!("{prefix}X]\nUser asked: foo");
        assert!(
            is_cascade_leak(&probe),
            "prefix {prefix:?} not detected by is_cascade_leak",
        );
    }
    for marker in ENVELOPE_STANDALONE_MARKERS {
        // Standalone marker + a thematic header alone is not enough
        // (thematic-only doesn't trip); pair with a turn frame so the
        // 2-structural threshold trips deterministically.
        let probe = format!("{marker}\nUser asked: foo");
        assert!(
            is_cascade_leak(&probe),
            "standalone marker {marker:?} not detected by is_cascade_leak",
        );
    }
}

#[test]
fn is_cascade_leak_trips_on_two_or_more_markers() {
    // Two structural envelopes co-occurring.
    assert!(is_cascade_leak(
        "[Group message from X]\n[In risposta a: \"y\"]\ntext"
    ));
    // Two turn frames.
    assert!(is_cascade_leak("User asked: foo\nI responded: bar"));
    // 1 structural + 1 thematic.
    assert!(is_cascade_leak("## Calendar\n[Group message from X]\nbar"));
    // Real-world incident shape — envelope + turn frame.
    let real_incident = "[User]\n[Group message from ALESSANDRO Liva]\nGrande Ambrogio\nUser asked: foo\nI responded: bar";
    assert!(is_cascade_leak(real_incident));
}

#[test]
fn thematic_headers_alone_are_legitimate() {
    // Two-or-more THEMATIC headers without any structural marker is
    // a legitimate help reply (e.g. "what does my day look like"
    // → calendar + tasks summary). This was a houko-flagged false
    // positive in the original any-2-marker design.
    assert!(!is_cascade_leak(
        "## Calendar\n- meeting at 5pm\n\n## Tasks\n- send follow-up",
    ));
    assert!(!is_cascade_leak(
        "## Today\nWednesday\n## Calendar\nno events\n## Tasks\npending",
    ));
}

#[test]
fn is_cascade_leak_does_not_trip_on_single_marker_or_clean_text() {
    // One legitimate self-reference is not a cascade.
    assert!(!is_cascade_leak(
        "The phrase 'User asked:' is from training data."
    ));
    assert!(!is_cascade_leak("normal reply with no markers"));
    assert!(!is_cascade_leak(""));
    // Single quote-reply envelope mentioned in a reply (rare but valid).
    assert!(!is_cascade_leak(
        "I noticed you wrote `[In risposta a: ...]` in your message."
    ));
    // Single thematic header is fine.
    assert!(!is_cascade_leak("## Calendar\n- meeting at 5pm"));
}

#[test]
fn hallucinated_action_detects_english_dev_claims() {
    // Regression: original EN dev/file claims must keep firing.
    assert!(looks_like_hallucinated_action(
        "I've created the file in src/utils.rs"
    ));
    assert!(looks_like_hallucinated_action(
        "I have updated the configuration."
    ));
    assert!(looks_like_hallucinated_action(
        "The file has been written successfully."
    ));
    assert!(looks_like_hallucinated_action(
        "Successfully modified the schema."
    ));
}

#[test]
fn hallucinated_action_detects_english_transactional_claims() {
    // Domain-action claims that previously slipped through (channel send,
    // YNAB record, calendar booking, etc.).
    assert!(looks_like_hallucinated_action(
        "I've sent the message to your contact."
    ));
    assert!(looks_like_hallucinated_action(
        "I've scheduled the appointment for tomorrow."
    ));
    assert!(looks_like_hallucinated_action("I've booked the flight."));
    assert!(looks_like_hallucinated_action(
        "I've registered the transaction in YNAB."
    ));
    assert!(looks_like_hallucinated_action(
        "I've transferred €100 to your savings account."
    ));
    assert!(looks_like_hallucinated_action("Order has been placed."));
    assert!(looks_like_hallucinated_action(
        "Message has been sent successfully."
    ));
}

#[test]
fn hallucinated_action_detects_italian_present_perfect_claims() {
    // Italian "ho + past participle" — the form Ambrogio falls into when
    // it lies about completing a domain operation.
    assert!(looks_like_hallucinated_action(
        "Ho registrato la spesa di 12 euro al supermercato."
    ));
    assert!(looks_like_hallucinated_action(
        "Ho inviato il messaggio a Jessica come richiesto."
    ));
    assert!(looks_like_hallucinated_action(
        "Ho allegato il PDF alla mail."
    ));
    assert!(looks_like_hallucinated_action(
        "Ho prenotato il ristorante per le 20:00."
    ));
    assert!(looks_like_hallucinated_action(
        "Ho schedulato il bonifico per domani."
    ));
    assert!(looks_like_hallucinated_action(
        "Ho bonificato 500 euro sul conto risparmio."
    ));
    assert!(looks_like_hallucinated_action(
        "Ho aggiornato la nota sul calendario."
    ));
}

#[test]
fn hallucinated_action_detects_italian_impersonal_claims() {
    assert!(looks_like_hallucinated_action(
        "Il messaggio è stato inviato al destinatario."
    ));
    assert!(looks_like_hallucinated_action(
        "La transazione è stata registrata correttamente."
    ));
    assert!(looks_like_hallucinated_action(
        "L'appuntamento è stato programmato."
    ));
    assert!(looks_like_hallucinated_action("Messaggio inviato."));
    assert!(looks_like_hallucinated_action("Operazione completata."));
    assert!(looks_like_hallucinated_action(
        "Bonifico effettuato con successo."
    ));
}

#[test]
fn hallucinated_action_does_not_fire_on_neutral_text() {
    // Plain replies must never trigger a corrective retry — a false
    // positive burns one in-loop iteration.
    assert!(!looks_like_hallucinated_action(""));
    assert!(!looks_like_hallucinated_action("Hello, how can I help?"));
    assert!(!looks_like_hallucinated_action(
        "Vuoi che registri questa spesa? Confermami pure."
    ));
    assert!(!looks_like_hallucinated_action(
        "Posso inviare il messaggio se mi confermi il numero."
    ));
    // Bare "fatto" intentionally NOT in the trigger list — too noisy
    // ("non ho fatto in tempo a chiamarti" should not retry).
    assert!(!looks_like_hallucinated_action(
        "Non ho fatto in tempo a chiamarti."
    ));
}

#[test]
fn test_retry_constants() {
    assert_eq!(MAX_RETRIES, 3);
    assert_eq!(BASE_RETRY_DELAY_MS, 1000);
}

/// Invariant: when the silent flag is set on an AgentLoopResult, the
/// response field MUST be empty. No sentinel string ever escapes the
/// runtime as visible text. The shared constructor enforces this.
#[test]
fn silent_result_has_empty_response() {
    let result = build_silent_agent_loop_result(
        TokenUsage::default(),
        1,
        crate::reply_directives::DirectiveSet::default(),
        Vec::new(),
        Vec::new(),
        None,
        0,
    );
    assert!(result.silent);
    assert_eq!(
        result.response, "",
        "silent=true must imply response==\"\" (no sentinel leaks as text)"
    );
}

/// Grep-guard: enforce that `silent_response.rs` is the SOLE owner of
/// the literal `NO_REPLY` token in `crates/`. Any new occurrence outside
/// the allow-list must be either delegated to the canonical detector or
/// (if it is documentation / a prompt-injection sentinel comment) added
/// to the allow-list with rationale.
///
/// Allow-list rationale:
/// - silent_response.rs — canonical detector + tests
/// - agent_loop.rs — kept for the heartbeat back-write
///   ("[no reply needed]") and tests
/// - session_repair.rs — heartbeat-prune predicate (delegates)
/// - reply_directives.rs — back-compat parse-through test
/// - prompt_builder.rs — explanatory prompt text (post-rewrite
///   references the token internally)
/// - drivers/claude_code.rs — driver-side suppression (delegates)
#[test]
fn silent_response_single_source_of_truth() {
    use std::process::Command;
    let crates_dir = std::env::current_dir()
        .ok()
        .and_then(|p| p.parent().map(|q| q.to_path_buf()));
    let Some(crates_dir) = crates_dir else {
        eprintln!("skipping grep-guard: cannot locate crates/");
        return;
    };
    let output = Command::new("grep")
        .args(["-rln", "--include=*.rs", "NO_REPLY"])
        .arg(&crates_dir)
        .output();
    let Ok(output) = output else {
        eprintln!("skipping grep-guard: grep unavailable");
        return;
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let allow = [
        "silent_response.rs",      // canonical detector + tests
        "agent_loop.rs",           // heartbeat back-write [no reply needed]
        "session_repair.rs",       // delegates to canonical detector
        "reply_directives.rs",     // back-compat parse-through test
        "prompt_builder.rs",       // post-rewrite prompt mentions internal token
        "claude_code.rs",          // driver-side stream suppression (cycle barrier)
        "agent.rs",                // librefang-types: doc comment only
        "channel_bridge.rs",       // librefang-api: doc comment, consumes silent flag
        "agents/messaging.rs",     // librefang-api routes: doc comment only (post-split)
        "ws.rs",                   // librefang-api ws: doc comment only
        "purge_sentinels.rs", // CLI binary that *removes* the literal — delegates to canonical detector
        "purge_sentinels_test.rs", // fixtures for the CLI
        "lib.rs",             // librefang-types: legacy is_no_reply_sentinel compat shim
        "mod.rs",             // librefang-kernel: inline comment only
        "cron_tick.rs", // librefang-kernel #4713 phase 3: split out of kernel/mod.rs, comment only
        // #3710 god-file split: the literal moved out of `agent_loop.rs`
        // and `session_repair.rs` into new submodule siblings. Each
        // entry is a path suffix (matched via `ends_with`) so no
        // unrelated `types.rs` / `message.rs` is silently exempted by
        // a bare-filename match. (`agent_loop/mod.rs` and the new
        // `agent_loop/tests/mod.rs` are already covered by the `mod.rs`
        // entry above.)
        "agent_loop/types.rs", // post-split: AgentLoopResult shape + small helpers
        "agent_loop/message.rs", // post-split: assistant-message construction helpers
        "agent_loop/run_streaming.rs", // post-split: streaming agent-loop body, comments only
        "session_repair/tests.rs", // session_repair tests moved into module subdir
    ];
    let offenders: Vec<&str> = stdout
        .lines()
        .filter(|line| !allow.iter().any(|a| line.ends_with(a)))
        .collect();
    assert!(
        offenders.is_empty(),
        "NO_REPLY literal found outside allow-list — delegate to silent_response::is_silent_response: {offenders:?}"
    );
}

mod artifact_capture;
mod hook_payload;
mod integration;
mod loop_accounting;
mod recovery;
mod sampling_params;
mod sender;
mod utilities;
mod vision_gate;
