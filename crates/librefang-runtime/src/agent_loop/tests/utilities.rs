use super::integration::{
    test_manifest, AlwaysFailingToolDriver, FailThenTextDriver, NormalDriver,
};
use super::*;

// --- Tests for strip_provider_prefix and model ID normalization ---

#[test]
fn test_strip_provider_prefix_basic() {
    assert_eq!(
        strip_provider_prefix("openrouter/google/gemini-2.5-flash", "openrouter"),
        "google/gemini-2.5-flash"
    );
    assert_eq!(
        strip_provider_prefix("openrouter:google/gemini-2.5-flash", "openrouter"),
        "google/gemini-2.5-flash"
    );
}

#[test]
fn test_strip_provider_prefix_trustedrouter() {
    for (model, sent) in [
        (
            "trustedrouter/deepseek/deepseek-v4-flash",
            "deepseek/deepseek-v4-flash",
        ),
        ("deepseek/deepseek-v4-flash", "deepseek/deepseek-v4-flash"),
        ("deepseek-v4-flash", "deepseek/deepseek-v4-flash"),
        // The routing models have the provider's name as their org.
        ("trustedrouter/auto", "trustedrouter/auto"),
        ("auto", "trustedrouter/auto"),
        ("trustedrouter/trustedrouter/auto", "trustedrouter/auto"),
    ] {
        assert_eq!(
            strip_provider_prefix(model, "trustedrouter"),
            sent,
            "{model}"
        );
    }
}

#[test]
fn test_strip_provider_prefix_martllm() {
    for (model, sent) in [
        (
            "martllm/deepseek/deepseek-v4-flash",
            "deepseek/deepseek-v4-flash",
        ),
        ("deepseek/deepseek-v4-flash", "deepseek/deepseek-v4-flash"),
        ("deepseek-v4-flash", "deepseek/deepseek-v4-flash"),
    ] {
        assert_eq!(strip_provider_prefix(model, "martllm"), sent, "{model}");
    }
}

#[test]
fn test_strip_provider_prefix_no_prefix() {
    // Already qualified — should pass through unchanged
    assert_eq!(
        strip_provider_prefix("google/gemini-2.5-flash", "openrouter"),
        "google/gemini-2.5-flash"
    );
}

#[test]
fn test_strip_provider_prefix_non_openrouter() {
    // Non-OpenRouter providers: bare names should pass through
    assert_eq!(strip_provider_prefix("gpt-4o", "openai"), "gpt-4o");
    assert_eq!(strip_provider_prefix("sonnet", "anthropic"), "sonnet");
}

#[test]
fn test_normalize_bare_model_openrouter_gemini() {
    // Bare "gemini-2.5-flash" with openrouter → "google/gemini-2.5-flash"
    assert_eq!(
        strip_provider_prefix("gemini-2.5-flash", "openrouter"),
        "google/gemini-2.5-flash"
    );
}

#[test]
fn test_normalize_bare_model_openrouter_claude() {
    assert_eq!(
        strip_provider_prefix("claude-sonnet-4", "openrouter"),
        "anthropic/claude-sonnet-4"
    );
}

#[test]
fn test_normalize_bare_model_openrouter_gpt() {
    assert_eq!(
        strip_provider_prefix("gpt-4o", "openrouter"),
        "openai/gpt-4o"
    );
}

#[test]
fn test_normalize_bare_model_openrouter_llama() {
    assert_eq!(
        strip_provider_prefix("llama-3.3-70b-instruct", "openrouter"),
        "meta-llama/llama-3.3-70b-instruct"
    );
}

#[test]
fn test_normalize_bare_model_openrouter_deepseek() {
    assert_eq!(
        strip_provider_prefix("deepseek-chat", "openrouter"),
        "deepseek/deepseek-chat"
    );
    assert_eq!(
        strip_provider_prefix("deepseek-r1", "openrouter"),
        "deepseek/deepseek-r1"
    );
}

#[test]
fn test_normalize_bare_model_openrouter_mistral() {
    assert_eq!(
        strip_provider_prefix("mistral-large-latest", "openrouter"),
        "mistralai/mistral-large-latest"
    );
}

#[test]
fn test_normalize_bare_model_openrouter_qwen() {
    assert_eq!(
        strip_provider_prefix("qwen-2.5-72b-instruct", "openrouter"),
        "qwen/qwen-2.5-72b-instruct"
    );
}

#[test]
fn test_normalize_bare_model_with_free_suffix() {
    assert_eq!(
        strip_provider_prefix("gemma-2-9b-it:free", "openrouter"),
        "google/gemma-2-9b-it:free"
    );
    assert_eq!(
        strip_provider_prefix("deepseek-r1:free", "openrouter"),
        "deepseek/deepseek-r1:free"
    );
}

#[test]
fn test_normalize_bare_model_together() {
    // Together also uses org/model format
    assert_eq!(
        strip_provider_prefix("llama-3.3-70b-instruct", "together"),
        "meta-llama/llama-3.3-70b-instruct"
    );
}

#[test]
fn test_normalize_unknown_bare_model_passes_through() {
    // Unknown model name should pass through with a warning (not panic)
    assert_eq!(
        strip_provider_prefix("my-custom-model", "openrouter"),
        "my-custom-model"
    );
}

#[test]
fn test_normalize_openai_o_series() {
    assert_eq!(
        strip_provider_prefix("o1-preview", "openrouter"),
        "openai/o1-preview"
    );
    assert_eq!(
        strip_provider_prefix("o3-mini", "openrouter"),
        "openai/o3-mini"
    );
}

#[test]
fn test_normalize_command_r() {
    assert_eq!(
        strip_provider_prefix("command-r-plus", "openrouter"),
        "cohere/command-r-plus"
    );
}

#[test]
fn test_needs_qualified_model_id() {
    assert!(needs_qualified_model_id("openrouter"));
    assert!(needs_qualified_model_id("trustedrouter"));
    assert!(needs_qualified_model_id("martllm"));
    assert!(needs_qualified_model_id("together"));
    assert!(needs_qualified_model_id("fireworks"));
    assert!(needs_qualified_model_id("replicate"));
    assert!(needs_qualified_model_id("huggingface"));
    assert!(!needs_qualified_model_id("openai"));
    assert!(!needs_qualified_model_id("anthropic"));
    assert!(!needs_qualified_model_id("groq"));
}

// --- user_message_has_action_intent tests ---

#[test]
fn test_action_intent_send() {
    assert!(user_message_has_action_intent("send this to Telegram"));
    assert!(user_message_has_action_intent("Send the report via email"));
}

#[test]
fn test_action_intent_execute() {
    assert!(user_message_has_action_intent("execute the script"));
    assert!(user_message_has_action_intent(
        "please execute X and report"
    ));
}

#[test]
fn test_action_intent_create_delete() {
    assert!(user_message_has_action_intent("create a new file"));
    assert!(user_message_has_action_intent("delete the old records"));
}

#[test]
fn test_action_intent_combined() {
    assert!(user_message_has_action_intent(
        "fetch the news about AI and send to Telegram"
    ));
}

#[test]
fn test_action_intent_with_punctuation() {
    assert!(user_message_has_action_intent("send, please"));
    assert!(user_message_has_action_intent("can you deploy!"));
    assert!(user_message_has_action_intent("execute?"));
}

#[test]
fn test_action_intent_negative_plain_question() {
    // Simple questions without action keywords should not trigger
    assert!(!user_message_has_action_intent("what is the weather?"));
    assert!(!user_message_has_action_intent("explain how this works"));
    assert!(!user_message_has_action_intent("tell me about Rust"));
}

#[test]
fn test_action_intent_negative_no_keyword() {
    assert!(!user_message_has_action_intent("hello there"));
    assert!(!user_message_has_action_intent(
        "how do I configure logging?"
    ));
}

#[test]
fn test_action_intent_case_insensitive() {
    assert!(user_message_has_action_intent("SEND this now"));
    assert!(user_message_has_action_intent("Deploy the app"));
    assert!(user_message_has_action_intent("EXECUTE the tests"));
}

#[test]
fn test_action_intent_all_keywords() {
    let keywords = [
        "send", "execute", "create", "delete", "remove", "write", "publish", "deploy", "install",
        "upload", "download", "forward", "submit", "trigger", "launch", "notify", "schedule",
        "rename", "fetch",
    ];
    for kw in &keywords {
        let msg = format!("please {} the thing", kw);
        assert!(
            user_message_has_action_intent(&msg),
            "Expected action intent for keyword '{}'",
            kw
        );
    }
}

#[tokio::test]
async fn test_tool_failure_allows_retry_on_next_iteration() {
    let memory = librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap();
    let agent_id = librefang_types::agent::AgentId::new();
    let mut session = librefang_memory::session::Session {
        id: librefang_types::agent::SessionId::new(),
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
    };
    let manifest = test_manifest();
    let driver: Arc<dyn LlmDriver> = Arc::new(FailThenTextDriver::new());

    let result = run_agent_loop(
        &manifest,
        "Do something",
        &mut session,
        &memory,
        driver,
        &[],
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None, // on_phase
        None, // media_engine
        None, // media_drivers
        None, // tts_engine
        None, // docker_config
        None, // hooks
        None, // context_window_tokens
        None, // process_manager
        None, // checkpoint_manager
        None, // process_registry
        None, // user_content_blocks
        None, // proactive_memory
        None, // context_engine
        None, // pending_messages
        &LoopOptions::default(),
    )
    .await
    .expect("Loop should complete after retry");

    assert_eq!(
        result.iterations, 2,
        "Loop must run 2 iterations (fail + retry), got {}",
        result.iterations
    );
    assert!(
        result.response.contains("Recovered after tool failure"),
        "Expected retry text response, got: {:?}",
        result.response
    );
}

#[tokio::test]
async fn test_repeated_tool_failures_cap_exits_loop() {
    let memory = librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap();
    let agent_id = librefang_types::agent::AgentId::new();
    let mut session = librefang_memory::session::Session {
        id: librefang_types::agent::SessionId::new(),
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
    };
    let manifest = test_manifest();
    let driver: Arc<dyn LlmDriver> = Arc::new(AlwaysFailingToolDriver);

    let err = run_agent_loop(
        &manifest,
        "Do something",
        &mut session,
        &memory,
        driver,
        &[],
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None, // on_phase
        None, // media_engine
        None, // media_drivers
        None, // tts_engine
        None, // docker_config
        None, // hooks
        None, // context_window_tokens
        None, // process_manager
        None, // checkpoint_manager
        None, // process_registry
        None, // user_content_blocks
        None, // proactive_memory
        None, // context_engine
        None, // pending_messages
        &LoopOptions::default(),
    )
    .await
    .expect_err("Loop must exit with RepeatedToolFailures");

    match err {
        LibreFangError::RepeatedToolFailures { iterations, .. } => {
            assert_eq!(
                iterations, MAX_CONSECUTIVE_ALL_FAILED,
                "Cap should trigger after MAX_CONSECUTIVE_ALL_FAILED consecutive all-failed iterations"
            );
        }
        other => panic!("Expected RepeatedToolFailures, got {other:?}"),
    }
}

#[tokio::test]
async fn test_streaming_tool_failure_allows_retry() {
    let memory = librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap();
    let agent_id = librefang_types::agent::AgentId::new();
    let mut session = librefang_memory::session::Session {
        id: librefang_types::agent::SessionId::new(),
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
    };
    let manifest = test_manifest();
    let driver: Arc<dyn LlmDriver> = Arc::new(FailThenTextDriver::new());
    let (tx, _rx) = mpsc::channel(64);

    let result = run_agent_loop_streaming(
        &manifest,
        "Do something",
        &mut session,
        &memory,
        driver,
        &[],
        None,
        tx,
        None,
        None,
        None,
        None,
        None,
        None,
        None, // on_phase
        None, // media_engine
        None, // media_drivers
        None, // tts_engine
        None, // docker_config
        None, // hooks
        None, // context_window_tokens
        None, // process_manager
        None, // checkpoint_manager
        None, // process_registry
        None, // user_content_blocks
        None, // proactive_memory
        None, // context_engine
        None, // pending_messages
        &LoopOptions::default(),
    )
    .await
    .expect("Streaming loop should complete after retry");

    assert_eq!(
        result.iterations, 2,
        "Streaming loop must run 2 iterations (fail + retry), got {}",
        result.iterations
    );
    assert!(
        result.response.contains("Recovered after tool failure"),
        "Expected retry text in streaming, got: {:?}",
        result.response
    );
}

#[tokio::test]
async fn test_streaming_repeated_tool_failures_cap_exits() {
    let memory = librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap();
    let agent_id = librefang_types::agent::AgentId::new();
    let mut session = librefang_memory::session::Session {
        id: librefang_types::agent::SessionId::new(),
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
    };
    let manifest = test_manifest();
    let driver: Arc<dyn LlmDriver> = Arc::new(AlwaysFailingToolDriver);
    let (tx, _rx) = mpsc::channel(64);

    let err = run_agent_loop_streaming(
        &manifest,
        "Do something",
        &mut session,
        &memory,
        driver,
        &[],
        None,
        tx,
        None,
        None,
        None,
        None,
        None,
        None,
        None, // on_phase
        None, // media_engine
        None, // media_drivers
        None, // tts_engine
        None, // docker_config
        None, // hooks
        None, // context_window_tokens
        None, // process_manager
        None, // checkpoint_manager
        None, // process_registry
        None, // user_content_blocks
        None, // proactive_memory
        None, // context_engine
        None, // pending_messages
        &LoopOptions::default(),
    )
    .await
    .expect_err("Streaming loop must exit with RepeatedToolFailures");

    match err {
        LibreFangError::RepeatedToolFailures { iterations, .. } => {
            assert_eq!(
                iterations, MAX_CONSECUTIVE_ALL_FAILED,
                "Cap should trigger after MAX_CONSECUTIVE_ALL_FAILED consecutive all-failed iterations"
            );
        }
        other => panic!("Expected RepeatedToolFailures, got {other:?}"),
    }
}

/// A stream that fails with a provider error whose `Display` carries an
/// endpoint URL and an upstream response body — the shape the note must not
/// reproduce.
struct ProviderErrorStreamDriver;

/// Stands in for the endpoint/model/upstream-body detail a real driver error
/// drags along. A 400 with no "unsupported parameter" wording classifies as
/// `Format`, which is the branch of `build_user_facing_llm_error` that appends
/// the raw error verbatim — and also where an unrecognised provider error
/// lands by default.
const PROVIDER_ERROR_LEAK_MARKER: &str =
    "https://internal-gw.example/v1/messages model=acme-secret-v3 body={\"detail\":\"leaked\"}";

#[async_trait]
impl LlmDriver for ProviderErrorStreamDriver {
    async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        unreachable!("streaming test must use stream")
    }

    async fn stream(
        &self,
        _request: CompletionRequest,
        _tx: mpsc::Sender<StreamEvent>,
    ) -> Result<CompletionResponse, LlmError> {
        Err(LlmError::Api {
            status: 400,
            message: PROVIDER_ERROR_LEAK_MARKER.to_string(),
            code: None,
        })
    }
}

/// Records what the substrate already held at the moment the provider was
/// called, then fails the turn so nothing further can write.
struct SessionSnapshotDriver {
    memory: Arc<librefang_memory::MemorySubstrate>,
    session_id: librefang_types::agent::SessionId,
    persisted_at_call: Arc<std::sync::Mutex<Option<Vec<String>>>>,
}

#[async_trait]
impl LlmDriver for SessionSnapshotDriver {
    async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        unreachable!("streaming test must use stream")
    }

    async fn stream(
        &self,
        _request: CompletionRequest,
        _tx: mpsc::Sender<StreamEvent>,
    ) -> Result<CompletionResponse, LlmError> {
        let persisted = self
            .memory
            .get_session_async(self.session_id)
            .await
            .ok()
            .flatten()
            .map(|s| {
                s.messages
                    .iter()
                    .map(|m| m.content.text_content())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        *self.persisted_at_call.lock().unwrap() = Some(persisted);
        Err(LlmError::Api {
            status: 500,
            message: "stop the turn here".to_string(),
            code: None,
        })
    }
}

/// The inbound message has to be on disk *before* the provider is called.
///
/// This is the path the dashboard takes, and the failure it guards is the one
/// nothing else covers: a daemon restart, or a hang that outlives the
/// surrounding timeout, between pushing the user's message and the first
/// interim save. The provider-failure note added elsewhere in this loop only
/// covers `stream_with_retry` returning `Err` — not a crash, not a restart,
/// not a cancellation — so asserting on the session *after* the loop would
/// pass with the save deleted.
#[tokio::test]
async fn the_streaming_loop_persists_the_inbound_message_before_calling_the_provider() {
    let memory = Arc::new(librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap());
    let mut session = fresh_session();
    let session_id = session.id;
    let mut manifest = test_manifest();
    manifest.model.provider = "test-inbound-save".to_string();

    let persisted_at_call = Arc::new(std::sync::Mutex::new(None));
    let driver: Arc<dyn LlmDriver> = Arc::new(SessionSnapshotDriver {
        memory: Arc::clone(&memory),
        session_id,
        persisted_at_call: Arc::clone(&persisted_at_call),
    });
    let (tx, _rx) = mpsc::channel(64);

    let _ = run_agent_loop_streaming(
        &manifest,
        "the message that must not be lost",
        &mut session,
        &memory,
        driver,
        &[],
        None,
        tx,
        None,
        None,
        None,
        None,
        None,
        None,
        None, // on_phase
        None, // media_engine
        None, // media_drivers
        None, // tts_engine
        None, // docker_config
        None, // hooks
        None, // context_window_tokens
        None, // process_manager
        None, // checkpoint_manager
        None, // process_registry
        None, // user_content_blocks
        None, // proactive_memory
        None, // context_engine
        None, // pending_messages
        &LoopOptions::default(),
    )
    .await;

    let snapshot = persisted_at_call
        .lock()
        .unwrap()
        .clone()
        .expect("the driver must have been reached");
    assert!(
        snapshot
            .iter()
            .any(|t| t.contains("the message that must not be lost")),
        "the inbound message must already be persisted when the provider is called, \
         got: {snapshot:?}"
    );
}

/// A provider failure must leave a visible note so the turn does not die
/// silently. The note carries none of the driver error's `Display`, and it has
/// to be stored in a role that survives both `session_repair` and the driver's
/// message conversion — a `Role::System` note reads correctly in the dashboard
/// and reaches no hosted model at all.
#[tokio::test]
async fn streaming_provider_failure_note_is_opaque_and_reaches_the_model() {
    let memory = librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap();
    let mut session = fresh_session();
    let mut manifest = test_manifest();
    // Own cooldown key: the circuit breaker is a process-wide static, so a
    // shared provider name would let this failure leak into sibling tests.
    manifest.model.provider = "test-provider-failure-note".to_string();
    let driver: Arc<dyn LlmDriver> = Arc::new(ProviderErrorStreamDriver);
    let (tx, _rx) = mpsc::channel(64);

    let err = run_agent_loop_streaming(
        &manifest,
        "Do something",
        &mut session,
        &memory,
        driver,
        &[],
        None,
        tx,
        None,
        None,
        None,
        None,
        None,
        None,
        None, // on_phase
        None, // media_engine
        None, // media_drivers
        None, // tts_engine
        None, // docker_config
        None, // hooks
        None, // context_window_tokens
        None, // process_manager
        None, // checkpoint_manager
        None, // process_registry
        None, // user_content_blocks
        None, // proactive_memory
        None, // context_engine
        None, // pending_messages
        &LoopOptions::default(),
    )
    .await
    .expect_err("Streaming loop must surface the provider error");

    let note = session
        .messages
        .last()
        .expect("Provider failure must leave a note in the session");

    let text = match &note.content {
        MessageContent::Text(t) => t.clone(),
        MessageContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    };

    assert_ne!(
        note.role,
        Role::System,
        "A system-role note in the middle of history reaches no hosted model: anthropic \
         filters it out of the request, gemini and bedrock skip it, and openai / ollama \
         emit one only when the request carries no system prompt — which the agent loop \
         always sets. The `[System: …]` text prefix is what marks this as a daemon fact. \
         Got: {text:?}"
    );
    assert!(
        !text.contains(PROVIDER_ERROR_LEAK_MARKER),
        "The visible note must not reproduce the provider error's endpoint / model / \
         upstream body. Got: {text:?}"
    );
    assert!(
        !text.contains(&err.to_string()),
        "The visible note must not contain the provider error's Display. Got: {text:?}"
    );
    assert!(
        !text.trim().is_empty(),
        "The note must still be there — a turn that dies leaving the chat blank is the \
         failure this branch exists to prevent"
    );

    // …and it must survive the round trip to the provider. `session_repair`
    // merges only *adjacent* same-role messages, so a note interposed between
    // two user turns is not merged; the driver then strips it and hands the
    // provider the `user, user` pair that merge exists to prevent.
    let mut next_turn = session.messages.clone();
    next_turn.push(Message::user("and now?"));
    let repaired = crate::session_repair::validate_and_repair(&next_turn);
    let sent: Vec<&Message> = repaired.iter().filter(|m| m.role != Role::System).collect();
    assert!(
        sent.iter()
            .any(|m| matches!(&m.content, MessageContent::Text(t) if t == &text)),
        "the note must still be present in what the provider receives"
    );
    assert!(
        sent.windows(2).all(|w| w[0].role != w[1].role),
        "the history handed to the provider must alternate: {:?}",
        sent.iter().map(|m| m.role).collect::<Vec<_>>()
    );
}

// -------------------------------------------------------------------
// StagedToolUseTurn invariants (closes #2381 by construction)
//
// These tests lock in the structural guarantees that make orphaned
// `tool_use_id`s impossible:
//   (a) pad_missing_results only fills ids that have no result at
//       all — real error content is never overwritten.
//   (b) commit is idempotent (safe to call twice).
//   (c) commit atomically pushes exactly one assistant message plus
//       one user{tool_results} message in that order.
//   (d) the happy path batch case commits once and grows the
//       session by exactly 2 messages.
//
// Drop safety is enforced by ownership, not a runtime test:
// `StagedToolUseTurn` holds no session reference, and only explicit
// `commit(&mut Session, ...)` can publish staged messages.
// -------------------------------------------------------------------

fn fresh_session() -> librefang_memory::session::Session {
    librefang_memory::session::Session {
        id: librefang_types::agent::SessionId::new(),
        agent_id: librefang_types::agent::AgentId::new(),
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

fn staged_two_tool_use(agent_id_str: String) -> StagedToolUseTurn {
    StagedToolUseTurn {
        assistant_msg: Message {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![
                ContentBlock::ToolUse {
                    id: "tool-a".to_string(),
                    name: "tool_a".to_string(),
                    input: serde_json::json!({}),
                    provider_metadata: None,
                },
                ContentBlock::ToolUse {
                    id: "tool-b".to_string(),
                    name: "tool_b".to_string(),
                    input: serde_json::json!({}),
                    provider_metadata: None,
                },
            ]),
            pinned: false,
            timestamp: None,
        },
        tool_call_ids: vec![
            ("tool-a".to_string(), "tool_a".to_string()),
            ("tool-b".to_string(), "tool_b".to_string()),
        ],
        tool_result_blocks: Vec::new(),
        rationale_text: None,
        allowed_tool_names: Vec::new(),
        caller_id_str: agent_id_str,
        committed: false,
        per_result_threshold: crate::tool_budget::PER_RESULT_THRESHOLD,
        per_turn_budget: crate::tool_budget::PER_TURN_BUDGET,
        max_artifact_bytes: crate::artifact_store::DEFAULT_MAX_ARTIFACT_BYTES,
    }
}

#[test]
fn staged_pad_missing_results_fills_uncalled_ids_only() {
    // Real hard-error content on tool-a must survive pad untouched;
    // tool-b has no result so pad fabricates an "interrupted" one.
    let session = fresh_session();
    let mut staged = staged_two_tool_use(session.agent_id.to_string());
    staged.append_result(ContentBlock::ToolResult {
        tool_use_id: "tool-a".to_string(),
        tool_name: "tool_a".to_string(),
        content: "Permission denied: unknown tool".to_string(),
        is_error: true,
        status: librefang_types::tool::ToolExecutionStatus::Error,
        approval_request_id: None,
    });

    staged.pad_missing_results();

    assert_eq!(staged.tool_result_blocks.len(), 2);
    match &staged.tool_result_blocks[0] {
        ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        } => {
            assert_eq!(tool_use_id, "tool-a");
            assert_eq!(content, "Permission denied: unknown tool");
            assert!(*is_error);
        }
        other => panic!("expected tool-a real error result, got {other:?}"),
    }
    match &staged.tool_result_blocks[1] {
        ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            status,
            ..
        } => {
            assert_eq!(tool_use_id, "tool-b");
            assert!(content.contains("[tool interrupted"));
            assert!(*is_error);
            assert_eq!(*status, librefang_types::tool::ToolExecutionStatus::Error);
        }
        other => panic!("expected tool-b synthetic result, got {other:?}"),
    }
    // Session was never touched — pad is a staging-buffer operation.
    assert!(session.messages.is_empty());
}

#[test]
fn staged_pad_missing_results_noop_when_all_ids_have_results() {
    let mut staged = staged_two_tool_use("agent".to_string());
    staged.append_result(ContentBlock::ToolResult {
        tool_use_id: "tool-a".to_string(),
        tool_name: "tool_a".to_string(),
        content: "ok-a".to_string(),
        is_error: false,
        status: librefang_types::tool::ToolExecutionStatus::Completed,
        approval_request_id: None,
    });
    staged.append_result(ContentBlock::ToolResult {
        tool_use_id: "tool-b".to_string(),
        tool_name: "tool_b".to_string(),
        content: "ok-b".to_string(),
        is_error: false,
        status: librefang_types::tool::ToolExecutionStatus::Completed,
        approval_request_id: None,
    });

    staged.pad_missing_results();

    assert_eq!(staged.tool_result_blocks.len(), 2);
    for block in &staged.tool_result_blocks {
        match block {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => {
                assert!(!content.contains("[tool interrupted"));
                assert!(!*is_error);
            }
            other => panic!("expected tool result, got {other:?}"),
        }
    }
}

#[test]
fn staged_commit_is_idempotent() {
    let mut session = fresh_session();
    let mut messages = Vec::new();
    let mut staged = staged_two_tool_use(session.agent_id.to_string());
    staged.append_result(ContentBlock::ToolResult {
        tool_use_id: "tool-a".to_string(),
        tool_name: "tool_a".to_string(),
        content: "ok-a".to_string(),
        is_error: false,
        status: librefang_types::tool::ToolExecutionStatus::Completed,
        approval_request_id: None,
    });
    staged.append_result(ContentBlock::ToolResult {
        tool_use_id: "tool-b".to_string(),
        tool_name: "tool_b".to_string(),
        content: "ok-b".to_string(),
        is_error: false,
        status: librefang_types::tool::ToolExecutionStatus::Completed,
        approval_request_id: None,
    });

    let first = staged.commit(&mut session, &mut messages);
    let len_after_first = session.messages.len();
    let msgs_after_first = messages.len();
    assert_eq!(first.success_count, 2);
    assert_eq!(first.hard_error_count, 0);
    assert_eq!(len_after_first, 2);
    assert_eq!(msgs_after_first, 2);
    assert!(staged.committed);

    // Second commit is a no-op: summary is default, no new messages.
    let second = staged.commit(&mut session, &mut messages);
    assert_eq!(second, ToolResultOutcomeSummary::default());
    assert_eq!(session.messages.len(), len_after_first);
    assert_eq!(messages.len(), msgs_after_first);
}

#[test]
fn staged_batch_with_no_issues_commits_once() {
    // Happy path: 2 tool calls, both succeed, commit grows the
    // session by exactly 2 messages: [assistant{ToolUse×2},
    // user{ToolResult×2 + guidance text}].
    let mut session = fresh_session();
    let mut messages = Vec::new();
    let mut staged = staged_two_tool_use(session.agent_id.to_string());
    staged.append_result(ContentBlock::ToolResult {
        tool_use_id: "tool-a".to_string(),
        tool_name: "tool_a".to_string(),
        content: "ok-a".to_string(),
        is_error: false,
        status: librefang_types::tool::ToolExecutionStatus::Completed,
        approval_request_id: None,
    });
    staged.append_result(ContentBlock::ToolResult {
        tool_use_id: "tool-b".to_string(),
        tool_name: "tool_b".to_string(),
        content: "ok-b".to_string(),
        is_error: false,
        status: librefang_types::tool::ToolExecutionStatus::Completed,
        approval_request_id: None,
    });
    // pad_missing_results is a no-op on the happy path — guarantee
    // that explicitly, so a future refactor adding padding side
    // effects breaks this test.
    let before = staged.tool_result_blocks.len();
    staged.pad_missing_results();
    assert_eq!(staged.tool_result_blocks.len(), before);

    let summary = staged.commit(&mut session, &mut messages);

    assert_eq!(summary.success_count, 2);
    assert_eq!(summary.hard_error_count, 0);
    assert_eq!(session.messages.len(), 2);
    assert_eq!(messages.len(), 2);
    assert!(matches!(
        &session.messages[0].content,
        MessageContent::Blocks(blocks)
            if matches!(
                blocks.as_slice(),
                [
                    ContentBlock::ToolUse { id: id_a, .. },
                    ContentBlock::ToolUse { id: id_b, .. },
                ] if id_a == "tool-a" && id_b == "tool-b"
            )
    ));
    assert!(matches!(
        &session.messages[1].content,
        MessageContent::Blocks(blocks)
            if blocks.iter().filter(|b| matches!(b, ContentBlock::ToolResult { .. })).count() == 2
    ));
}

#[test]
fn staged_hard_error_mid_batch_preserves_all_real_results() {
    // Three tool calls — tool 0 hard-errors, tools 1+2 succeed.
    // Under the pre-#2381 behaviour the `break;` after tool 0 would
    // have left tool 1 and tool 2 as orphan ids. Under the new
    // staged-commit contract, the caller is required to drive every
    // append_result before committing, so the final session carries
    // all three real results (real hard-error content preserved for
    // tool 0, real successes for tools 1+2) and zero synthetics.
    let mut session = fresh_session();
    let mut messages = Vec::new();
    let mut staged = StagedToolUseTurn {
        assistant_msg: Message {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![
                ContentBlock::ToolUse {
                    id: "t0".to_string(),
                    name: "web_fetch".to_string(),
                    input: serde_json::json!({}),
                    provider_metadata: None,
                },
                ContentBlock::ToolUse {
                    id: "t1".to_string(),
                    name: "web_fetch".to_string(),
                    input: serde_json::json!({}),
                    provider_metadata: None,
                },
                ContentBlock::ToolUse {
                    id: "t2".to_string(),
                    name: "web_fetch".to_string(),
                    input: serde_json::json!({}),
                    provider_metadata: None,
                },
            ]),
            pinned: false,
            timestamp: None,
        },
        tool_call_ids: vec![
            ("t0".to_string(), "web_fetch".to_string()),
            ("t1".to_string(), "web_fetch".to_string()),
            ("t2".to_string(), "web_fetch".to_string()),
        ],
        tool_result_blocks: Vec::new(),
        rationale_text: None,
        allowed_tool_names: Vec::new(),
        caller_id_str: session.agent_id.to_string(),
        committed: false,
        per_result_threshold: crate::tool_budget::PER_RESULT_THRESHOLD,
        per_turn_budget: crate::tool_budget::PER_TURN_BUDGET,
        max_artifact_bytes: crate::artifact_store::DEFAULT_MAX_ARTIFACT_BYTES,
    };

    // Simulate the batch executing end-to-end (no early break).
    staged.append_result(ContentBlock::ToolResult {
        tool_use_id: "t0".to_string(),
        tool_name: "web_fetch".to_string(),
        content: "network error: Wikipedia unreachable".to_string(),
        is_error: true,
        status: librefang_types::tool::ToolExecutionStatus::Error,
        approval_request_id: None,
    });
    staged.append_result(ContentBlock::ToolResult {
        tool_use_id: "t1".to_string(),
        tool_name: "web_fetch".to_string(),
        content: "fetched page 1".to_string(),
        is_error: false,
        status: librefang_types::tool::ToolExecutionStatus::Completed,
        approval_request_id: None,
    });
    staged.append_result(ContentBlock::ToolResult {
        tool_use_id: "t2".to_string(),
        tool_name: "web_fetch".to_string(),
        content: "fetched page 2".to_string(),
        is_error: false,
        status: librefang_types::tool::ToolExecutionStatus::Completed,
        approval_request_id: None,
    });

    // pad is a no-op — every id already has a real result.
    staged.pad_missing_results();
    assert_eq!(staged.tool_result_blocks.len(), 3);

    let summary = staged.commit(&mut session, &mut messages);
    assert_eq!(summary.success_count, 2);
    assert_eq!(summary.hard_error_count, 1);
    assert_eq!(session.messages.len(), 2);

    // Verify every real result content survived — no synthetic
    // "[tool interrupted" placeholders, because no id was skipped.
    match &session.messages[1].content {
        MessageContent::Blocks(blocks) => {
            let results: Vec<_> = blocks
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                        ..
                    } => Some((tool_use_id.clone(), content.clone(), *is_error)),
                    _ => None,
                })
                .collect();
            assert_eq!(results.len(), 3);
            assert_eq!(results[0].0, "t0");
            assert_eq!(results[0].1, "network error: Wikipedia unreachable");
            assert!(results[0].2);
            assert_eq!(results[1].0, "t1");
            assert_eq!(results[1].1, "fetched page 1");
            assert!(!results[1].2);
            assert_eq!(results[2].0, "t2");
            assert_eq!(results[2].1, "fetched page 2");
            assert!(!results[2].2);
            for (_, content, _) in &results {
                assert!(!content.contains("[tool interrupted"));
            }
        }
        other => panic!("expected blocks message, got {other:?}"),
    }
}

// ── Web search augmentation tests ───────────────────────────

#[test]
fn test_should_augment_web_search_off() {
    let manifest = AgentManifest {
        source_template: None,
        web_search_augmentation: librefang_types::agent::WebSearchAugmentationMode::Off,
        ..Default::default()
    };
    assert!(!should_augment_web_search(&manifest));
}

#[test]
fn test_should_augment_web_search_always() {
    let manifest = AgentManifest {
        source_template: None,
        web_search_augmentation: librefang_types::agent::WebSearchAugmentationMode::Always,
        ..Default::default()
    };
    assert!(should_augment_web_search(&manifest));
}

#[test]
fn test_should_augment_web_search_auto_with_tools() {
    let mut manifest = AgentManifest {
        source_template: None,
        web_search_augmentation: librefang_types::agent::WebSearchAugmentationMode::Auto,
        ..Default::default()
    };
    // model_supports_tools = true → don't augment
    manifest.metadata.insert(
        "model_supports_tools".to_string(),
        serde_json::Value::Bool(true),
    );
    assert!(!should_augment_web_search(&manifest));
}

#[test]
fn test_should_augment_web_search_auto_without_tools() {
    let mut manifest = AgentManifest {
        source_template: None,
        web_search_augmentation: librefang_types::agent::WebSearchAugmentationMode::Auto,
        ..Default::default()
    };
    // model_supports_tools = false → augment
    manifest.metadata.insert(
        "model_supports_tools".to_string(),
        serde_json::Value::Bool(false),
    );
    assert!(should_augment_web_search(&manifest));
}

#[test]
fn test_should_augment_web_search_auto_no_metadata() {
    let manifest = AgentManifest {
        source_template: None,
        web_search_augmentation: librefang_types::agent::WebSearchAugmentationMode::Auto,
        ..Default::default()
    };
    // No metadata → assume tools supported → don't augment (conservative)
    assert!(!should_augment_web_search(&manifest));
}

#[test]
fn test_search_query_gen_prompt_not_empty() {
    assert!(!SEARCH_QUERY_GEN_PROMPT.is_empty());
    assert!(SEARCH_QUERY_GEN_PROMPT.contains("queries"));
}

#[test]
fn test_web_search_augmentation_mode_serde_roundtrip() {
    use librefang_types::agent::WebSearchAugmentationMode;

    for mode in [
        WebSearchAugmentationMode::Off,
        WebSearchAugmentationMode::Auto,
        WebSearchAugmentationMode::Always,
    ] {
        let json = serde_json::to_string(&mode).unwrap();
        let back: WebSearchAugmentationMode = serde_json::from_str(&json).unwrap();
        assert_eq!(mode, back);
    }
}

#[test]
fn test_web_search_augmentation_mode_toml_roundtrip() {
    #[derive(serde::Deserialize)]
    struct W {
        mode: librefang_types::agent::WebSearchAugmentationMode,
    }
    for label in ["off", "auto", "always"] {
        let toml_str = format!("mode = \"{label}\"");
        let w: W = toml::from_str(&toml_str).unwrap();
        let json = serde_json::to_string(&w.mode).unwrap();
        assert_eq!(json, format!("\"{label}\""));
    }
}

#[test]
fn test_manifest_default_web_search_augmentation_is_auto() {
    let manifest = AgentManifest::default();
    assert_eq!(
        manifest.web_search_augmentation,
        librefang_types::agent::WebSearchAugmentationMode::Auto,
    );
}

#[test]
fn test_manifest_with_web_search_augmentation_toml() {
    let toml_str = r#"
        name = "search-bot"
        web_search_augmentation = "always"
    "#;
    let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
    assert_eq!(
        manifest.web_search_augmentation,
        librefang_types::agent::WebSearchAugmentationMode::Always,
    );
}

#[test]
fn test_manifest_without_web_search_augmentation_toml() {
    let toml_str = r#"
        name = "plain-bot"
    "#;
    let manifest: AgentManifest = toml::from_str(toml_str).unwrap();
    assert_eq!(
        manifest.web_search_augmentation,
        librefang_types::agent::WebSearchAugmentationMode::Auto,
    );
}

// -----------------------------------------------------------------------
// AgentLoopResult.owner_notice (§A — owner-notify channel)
// -----------------------------------------------------------------------

#[test]
fn agent_loop_result_owner_notice_defaults_none() {
    let r = AgentLoopResult::default();
    assert!(r.owner_notice.is_none());
}

#[test]
fn agent_loop_result_owner_notice_can_be_set() {
    let r = AgentLoopResult {
        hit_iteration_cap: false,
        truncated_by_continuation: false,
        owner_notice: Some("Sir, the appointment is at 3pm.".into()),
        ..AgentLoopResult::default()
    };
    assert_eq!(
        r.owner_notice.as_deref(),
        Some("Sir, the appointment is at 3pm.")
    );
}

// -----------------------------------------------------------------------
// AgentLoopResult.actual_provider (kernel-side metering reads this)
// -----------------------------------------------------------------------

#[test]
fn agent_loop_result_actual_provider_defaults_none() {
    let r = AgentLoopResult::default();
    assert!(r.actual_provider.is_none());
}

#[test]
fn agent_loop_result_actual_provider_can_be_set() {
    // The kernel metering path falls back to the configured provider
    // when this is None, and bills the named provider when set.
    let r = AgentLoopResult {
        hit_iteration_cap: false,
        truncated_by_continuation: false,
        actual_provider: Some("anthropic-backup".into()),
        actual_model: None,
        ..AgentLoopResult::default()
    };
    assert_eq!(r.actual_provider.as_deref(), Some("anthropic-backup"));
}

#[test]
fn resolve_max_history_uses_manifest_when_set() {
    let manifest = AgentManifest {
        name: "agent-a".into(),
        source_template: None,
        max_history_messages: Some(7),
        ..AgentManifest::default()
    };
    let opts = LoopOptions {
        max_history_messages: Some(20),
        ..Default::default()
    };
    assert_eq!(resolve_max_history(&manifest, &opts), 7);
}

#[test]
fn resolve_max_history_falls_back_to_opts_when_manifest_unset() {
    let manifest = AgentManifest {
        name: "agent-b".into(),
        source_template: None,
        ..AgentManifest::default()
    };
    let opts = LoopOptions {
        max_history_messages: Some(20),
        ..Default::default()
    };
    assert_eq!(resolve_max_history(&manifest, &opts), 20);
}

#[test]
fn resolve_max_history_falls_back_to_default_when_both_unset() {
    let manifest = AgentManifest {
        name: "agent-c".into(),
        source_template: None,
        ..AgentManifest::default()
    };
    let opts = LoopOptions::default();
    assert_eq!(
        resolve_max_history(&manifest, &opts),
        DEFAULT_MAX_HISTORY_MESSAGES
    );
}

#[test]
fn resolve_max_history_clamps_below_floor() {
    let manifest = AgentManifest {
        name: "agent-d".into(),
        source_template: None,
        max_history_messages: Some(2),
        ..AgentManifest::default()
    };
    let opts = LoopOptions::default();
    assert_eq!(resolve_max_history(&manifest, &opts), MIN_HISTORY_MESSAGES);
}

#[test]
fn resolve_max_history_clamps_zero() {
    let manifest = AgentManifest {
        name: "agent-e".into(),
        source_template: None,
        max_history_messages: Some(0),
        ..AgentManifest::default()
    };
    let opts = LoopOptions::default();
    assert_eq!(resolve_max_history(&manifest, &opts), MIN_HISTORY_MESSAGES);
}

#[test]
fn resolve_max_history_passes_through_at_floor_and_above() {
    let opts = LoopOptions::default();

    let manifest_at_floor = AgentManifest {
        name: "agent-f".into(),
        source_template: None,
        max_history_messages: Some(MIN_HISTORY_MESSAGES),
        ..AgentManifest::default()
    };
    assert_eq!(
        resolve_max_history(&manifest_at_floor, &opts),
        MIN_HISTORY_MESSAGES
    );

    let manifest_above_floor = AgentManifest {
        name: "agent-f".into(),
        source_template: None,
        max_history_messages: Some(200),
        ..AgentManifest::default()
    };
    assert_eq!(resolve_max_history(&manifest_above_floor, &opts), 200);
}

#[test]
fn resolve_max_history_clamps_manifest_at_upper_limit() {
    let opts = LoopOptions::default();

    let manifest_at_limit = AgentManifest {
        name: "agent-g".into(),
        source_template: None,
        max_history_messages: Some(500),
        ..AgentManifest::default()
    };
    assert_eq!(resolve_max_history(&manifest_at_limit, &opts), 500);

    let manifest_above_limit = AgentManifest {
        name: "agent-g".into(),
        source_template: None,
        max_history_messages: Some(501),
        ..AgentManifest::default()
    };
    assert_eq!(resolve_max_history(&manifest_above_limit, &opts), 500);
}

#[test]
fn resolve_max_history_clamps_opts_at_upper_limit() {
    let manifest = AgentManifest {
        name: "agent-h".into(),
        source_template: None,
        ..AgentManifest::default()
    };

    let opts_at_limit = LoopOptions {
        max_history_messages: Some(500),
        ..LoopOptions::default()
    };
    assert_eq!(resolve_max_history(&manifest, &opts_at_limit), 500);

    let opts_above_limit = LoopOptions {
        max_history_messages: Some(501),
        ..LoopOptions::default()
    };
    assert_eq!(resolve_max_history(&manifest, &opts_above_limit), 500);
}

#[test]
fn safe_trim_messages_respects_custom_cap() {
    // Build 20 alternating user/assistant messages so the history is
    // well above any reasonable small cap. Each pair is one "turn".
    let mut messages: Vec<Message> = (0..20)
        .map(|i| {
            if i % 2 == 0 {
                Message::user(format!("u{i}"))
            } else {
                Message::assistant(format!("a{i}"))
            }
        })
        .collect();
    let mut session_messages = messages.clone();

    safe_trim_messages(
        &mut messages,
        &mut session_messages,
        "test-agent",
        "current",
        10,
    );

    assert!(
        messages.len() <= 10,
        "messages should be trimmed to <= 10, got {}",
        messages.len()
    );
    assert!(
        session_messages.len() <= 10,
        "session_messages should be trimmed to <= 10, got {}",
        session_messages.len()
    );
    assert_eq!(
        messages.first().map(|m| m.role),
        Some(Role::User),
        "history must start with a user turn after trim+repair"
    );
}

/// #8556: the trim must keep the *current turn's* task — the last user message of a turn-shaped working copy — and not merely "some user message".
/// `max_history = 0` is below the production floor (`resolve_max_history` clamps to `MIN_HISTORY_MESSAGES`), so this pins the guard in `ensure_post_trim_minimum` itself: before it, the guard returned early as soon as any user message survived and fell back to the raw `user_message` string otherwise.
/// `safe_trim_messages_keeps_current_turn_task_at_production_floor` covers the reachable configuration.
#[test]
fn safe_trim_messages_preserves_current_turn_task_under_tiny_cap() {
    let mut messages = vec![
        Message::user("old user turn"),
        Message::assistant("old assistant turn"),
        Message::user("CURRENT TASK"),
    ];
    let mut session_messages = messages.clone();

    // A cap so small the front-drain would otherwise empty the history: the
    // exact task message must still survive in both copies.
    safe_trim_messages(
        &mut messages,
        &mut session_messages,
        "test-agent",
        "fallback-for-a-different-turn",
        0,
    );

    for (label, history) in [
        ("working copy", &messages),
        ("persistent session", &session_messages),
    ] {
        assert!(
            history
                .iter()
                .any(|m| { m.role == Role::User && m.content.text_content() == "CURRENT TASK" }),
            "{label} must retain the current-turn task; got {:?}",
            history
                .iter()
                .map(|m| m.content.text_content())
                .collect::<Vec<_>>()
        );
    }
}

/// #8556: the same guarantee at the smallest cap production can reach, on a history whose earlier turns include a full tool cycle.
/// The task carries a sender prefix, so it differs from the raw `user_message` fallback, and it must survive the drain and the repair passes exactly once, as the last message of both copies.
#[test]
fn safe_trim_messages_keeps_current_turn_task_at_production_floor() {
    use librefang_types::message::{ContentBlock, MessageContent};

    let tool_use = Message {
        role: Role::Assistant,
        content: MessageContent::Blocks(vec![ContentBlock::ToolUse {
            id: "t1".into(),
            name: "file_read".into(),
            input: serde_json::json!({}),
            provider_metadata: None,
        }]),
        pinned: false,
        timestamp: None,
    };
    let tool_result = Message {
        role: Role::User,
        content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            tool_name: "file_read".into(),
            content: "result".into(),
            is_error: false,
            status: librefang_types::tool::ToolExecutionStatus::Completed,
            approval_request_id: None,
        }]),
        pinned: false,
        timestamp: None,
    };
    let task = "[from alice] CURRENT TASK";
    let mut messages = vec![
        Message::user("turn 1"),
        Message::assistant("reply 1"),
        Message::user("turn 2"),
        tool_use,
        tool_result,
        Message::assistant("reply 2"),
        Message::user("turn 3"),
        Message::assistant("reply 3"),
        Message::user(task),
    ];
    let mut session_messages = messages.clone();

    safe_trim_messages(
        &mut messages,
        &mut session_messages,
        "test-agent",
        "CURRENT TASK",
        crate::agent_loop::history::MIN_HISTORY_MESSAGES,
    );

    for (label, history) in [
        ("working copy", &messages),
        ("persistent session", &session_messages),
    ] {
        let texts: Vec<String> = history.iter().map(|m| m.content.text_content()).collect();
        assert!(
            history.len() < 9,
            "{label} must actually have been trimmed; got {texts:?}"
        );
        assert_eq!(
            history.first().map(|m| m.role),
            Some(Role::User),
            "{label} must start with a user turn; got {texts:?}"
        );
        assert_eq!(
            texts.last().map(String::as_str),
            Some(task),
            "{label} must end with the current-turn task; got {texts:?}"
        );
        assert_eq!(
            texts.iter().filter(|t| t.contains("CURRENT TASK")).count(),
            1,
            "{label} must hold the task exactly once; got {texts:?}"
        );
    }
}

// ── record_tool_call_metric covers failure paths ───────────────────────

/// Regression for #4560 — `record_tool_call_metric` must fire with
/// `outcome="failure"` even when `execute_single_tool_call` returns
/// `Err(...)` (e.g. circuit-break), not only on the `Ok` path.
///
/// We test `record_tool_call_metric` directly: call it with `is_error =
/// true` inside a `with_local_recorder` scope and assert the counter has
/// a "failure" label — mirroring the `DebuggingRecorder` pattern used in
/// `command_lane.rs::test_submit_records_queue_wait_histogram`.
#[test]
fn test_record_tool_call_metric_failure_outcome() {
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();

    metrics::with_local_recorder(&recorder, || {
        // Simulate what the wrapper does when execute_single_tool_call_inner
        // returns Err (circuit-break or any hard error).
        record_tool_call_metric("agent_a", "my_tool", true, None, None);
    });

    let snap = snapshotter.snapshot().into_vec();
    let failure_counter = snap.iter().find(|(ckey, _, _, val)| {
        ckey.key().name() == "librefang_tool_call_total"
            && ckey
                .key()
                .labels()
                .any(|l| l.key() == "tool" && l.value() == "my_tool")
            && ckey
                .key()
                .labels()
                .any(|l| l.key() == "outcome" && l.value() == "failure")
            && matches!(val, DebugValue::Counter(_))
    });
    assert!(
        failure_counter.is_some(),
        "outcome=failure counter must be recorded for error paths"
    );
    if let Some((_, _, _, DebugValue::Counter(count))) = failure_counter {
        assert_eq!(*count, 1, "counter must be incremented exactly once");
    }
}

/// Success path: `record_tool_call_metric` with `is_error = false` must
/// produce `outcome="success"`.
#[test]
fn test_record_tool_call_metric_success_outcome() {
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();

    metrics::with_local_recorder(&recorder, || {
        record_tool_call_metric(
            "agent_b",
            "other_tool",
            false,
            Some(librefang_types::tool::ToolExecutionStatus::Completed),
            Some(0),
        );
    });

    let snap = snapshotter.snapshot().into_vec();
    let success_counter = snap.iter().find(|(ckey, _, _, val)| {
        ckey.key().name() == "librefang_tool_call_total"
            && ckey
                .key()
                .labels()
                .any(|l| l.key() == "outcome" && l.value() == "success")
            && matches!(val, DebugValue::Counter(_))
    });
    assert!(
        success_counter.is_some(),
        "outcome=success counter must be recorded for successful tool calls"
    );
}

// ── failure_type breakdown + per-tool latency histogram (#6228) ─────────

/// `failure_type_label` maps the real `ToolExecutionStatus` variants — and
/// the no-status circuit-break case — onto the bounded enum the
/// `librefang_tool_call_total{failure_type}` label exposes. This is the
/// load-bearing classification; the counter test below relies on it.
#[test]
fn test_failure_type_label_mapping() {
    use librefang_types::tool::ToolExecutionStatus as S;

    // Success path is always "none", regardless of status shape.
    assert_eq!(failure_type_label(false, Some(S::Completed)), "none");
    assert_eq!(failure_type_label(false, None), "none");

    // Failure mappings.
    assert_eq!(failure_type_label(true, Some(S::Skipped)), "blocked");
    assert_eq!(failure_type_label(true, Some(S::Denied)), "approval_denied");
    assert_eq!(
        failure_type_label(true, Some(S::ModifyAndRetry)),
        "approval_denied"
    );
    assert_eq!(failure_type_label(true, Some(S::Expired)), "timeout");
    assert_eq!(failure_type_label(true, Some(S::Error)), "hard_error");
    // No status on the error path ⇒ circuit break.
    assert_eq!(failure_type_label(true, None), "circuit_break");
    // Defensive: an error flagged with a success-shaped status still lands
    // in the genuine-error bucket rather than being dropped.
    assert_eq!(failure_type_label(true, Some(S::Completed)), "hard_error");
}

/// Every failure status emits the counter with a distinct `failure_type`
/// label, so a dashboard can break failures down instead of seeing one
/// opaque `outcome=failure` bucket (#6228).
#[test]
fn test_record_tool_call_metric_emits_failure_type() {
    use librefang_types::tool::ToolExecutionStatus as S;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    let cases = [
        (Some(S::Skipped), "blocked"),
        (Some(S::Denied), "approval_denied"),
        (Some(S::ModifyAndRetry), "approval_denied"),
        (Some(S::Expired), "timeout"),
        (Some(S::Error), "hard_error"),
        (None, "circuit_break"),
    ];

    for (status, expected_ft) in cases {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        metrics::with_local_recorder(&recorder, || {
            record_tool_call_metric("agent", "ftool", true, status, Some(10));
        });
        let snap = snapshotter.snapshot().into_vec();
        let found = snap.iter().any(|(ckey, _, _, val)| {
            ckey.key().name() == "librefang_tool_call_total"
                && ckey
                    .key()
                    .labels()
                    .any(|l| l.key() == "outcome" && l.value() == "failure")
                && ckey
                    .key()
                    .labels()
                    .any(|l| l.key() == "failure_type" && l.value() == expected_ft)
                && matches!(val, DebugValue::Counter(_))
        });
        assert!(
            found,
            "failure_type={expected_ft} must be emitted for status {status:?}"
        );
    }
}

/// The success path carries `failure_type="none"` so the label is always
/// present (a missing label would fragment the time series).
#[test]
fn test_record_tool_call_metric_success_failure_type_is_none() {
    use librefang_types::tool::ToolExecutionStatus as S;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    metrics::with_local_recorder(&recorder, || {
        record_tool_call_metric("agent", "oktool", false, Some(S::Completed), Some(5));
    });
    let snap = snapshotter.snapshot().into_vec();
    let found = snap.iter().any(|(ckey, _, _, val)| {
        ckey.key().name() == "librefang_tool_call_total"
            && ckey
                .key()
                .labels()
                .any(|l| l.key() == "failure_type" && l.value() == "none")
            && matches!(val, DebugValue::Counter(_))
    });
    assert!(found, "success path must carry failure_type=none");
}

/// The per-tool latency histogram is emitted with the `tool` label and a
/// sample equal to `execution_ms / 1000.0` seconds (#6228).
#[test]
fn test_record_tool_call_metric_emits_latency_histogram() {
    use librefang_types::tool::ToolExecutionStatus as S;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    metrics::with_local_recorder(&recorder, || {
        // 1500 ms ⇒ 1.5 s.
        record_tool_call_metric("agent", "histtool", false, Some(S::Completed), Some(1500));
    });
    let snap = snapshotter.snapshot().into_vec();
    let hist = snap.iter().find(|(ckey, _, _, val)| {
        ckey.key().name() == "librefang_tool_execution_seconds"
            && ckey
                .key()
                .labels()
                .any(|l| l.key() == "tool" && l.value() == "histtool")
            && ckey
                .key()
                .labels()
                .any(|l| l.key() == "agent" && l.value() == "agent")
            && matches!(val, DebugValue::Histogram(_))
    });
    let hist = hist.expect("librefang_tool_execution_seconds{tool=histtool} must be recorded");
    if let DebugValue::Histogram(samples) = &hist.3 {
        assert_eq!(samples.len(), 1, "exactly one latency sample");
        assert!(
            (samples[0].into_inner() - 1.5).abs() < 1e-9,
            "1500ms must record as 1.5s, got {:?}",
            samples[0]
        );
    }
}

/// When no duration is available (circuit-break / short-circuit paths),
/// the histogram is NOT emitted — we never record a bogus 0s sample that
/// would skew the latency distribution downward.
#[test]
fn test_record_tool_call_metric_skips_histogram_without_duration() {
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    metrics::with_local_recorder(&recorder, || {
        // Circuit-break shape: error, no status, no duration.
        record_tool_call_metric("agent", "nodur", true, None, None);
    });
    let snap = snapshotter.snapshot().into_vec();
    let hist_present = snap.iter().any(|(ckey, _, _, val)| {
        ckey.key().name() == "librefang_tool_execution_seconds"
            && matches!(val, DebugValue::Histogram(_))
    });
    assert!(
        !hist_present,
        "histogram must be skipped when no execution duration is available"
    );
}

// ── span outcome / error status on execute_single_tool_call (#6228) ─────

/// Minimal `tracing` layer that records the string values of any span
/// field set via `Span::record` into a shared map keyed by field name.
/// Lets us assert what `record_tool_span_outcome` stamps onto the span
/// without standing up a full OTLP exporter.
#[derive(Clone, Default)]
struct FieldCaptureLayer {
    fields: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>,
}

impl<S> tracing_subscriber::Layer<S> for FieldCaptureLayer
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    fn on_record(
        &self,
        _id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        struct V<'a>(&'a mut std::collections::HashMap<String, String>);
        impl tracing::field::Visit for V<'_> {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_string(), value.to_string());
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0
                    .insert(field.name().to_string(), format!("{value:?}"));
            }
        }
        let mut guard = self.fields.lock().unwrap();
        values.record(&mut V(&mut guard));
    }
}

fn capture_span_fields<F: FnOnce()>(body: F) -> std::collections::HashMap<String, String> {
    use tracing_subscriber::layer::SubscriberExt;

    let layer = FieldCaptureLayer::default();
    let fields = layer.fields.clone();
    let subscriber = tracing_subscriber::registry().with(layer);
    tracing::subscriber::with_default(subscriber, || {
        // Mirror the `execute_single_tool_call` span shape: the two outcome
        // fields are declared Empty up front, then recorded by the helper.
        let span = tracing::info_span!(
            "execute_single_tool_call",
            tool.outcome = tracing::field::Empty,
            otel.status_code = tracing::field::Empty,
        );
        let _g = span.enter();
        body();
    });
    let guard = fields.lock().unwrap();
    guard.clone()
}

/// A hard failure stamps `tool.outcome = hard_error` AND flips the OTel
/// span status (`otel.status_code = error`) so a `hasError=true` trace
/// filter matches.
#[test]
fn test_span_outcome_hard_error_sets_error_status() {
    use librefang_types::tool::ToolExecutionStatus as S;
    let fields = capture_span_fields(|| record_tool_span_outcome(true, Some(S::Error)));
    assert_eq!(
        fields.get("tool.outcome").map(String::as_str),
        Some("hard_error")
    );
    assert_eq!(
        fields.get("otel.status_code").map(String::as_str),
        Some("error"),
        "hard failure must set the OTel span status to error"
    );
}

/// The circuit-break path (no status) is also a genuine service error.
#[test]
fn test_span_outcome_circuit_break_sets_error_status() {
    let fields = capture_span_fields(|| record_tool_span_outcome(true, None));
    assert_eq!(
        fields.get("tool.outcome").map(String::as_str),
        Some("circuit_break")
    );
    assert_eq!(
        fields.get("otel.status_code").map(String::as_str),
        Some("error")
    );
}

/// A model-fat-fingered blocked / denied call records the outcome but must
/// NOT flip the span status — otherwise the service errorRate counts the
/// model's mistakes as service errors.
#[test]
fn test_span_outcome_blocked_does_not_set_error_status() {
    use librefang_types::tool::ToolExecutionStatus as S;
    for (status, ft) in [(S::Skipped, "blocked"), (S::Denied, "approval_denied")] {
        let fields = capture_span_fields(|| record_tool_span_outcome(true, Some(status)));
        assert_eq!(fields.get("tool.outcome").map(String::as_str), Some(ft));
        assert!(
            !fields.contains_key("otel.status_code"),
            "soft outcome {ft} must not set the span status to error"
        );
    }
}

/// A tool timeout (`Expired` → `timeout`) is a genuine execution failure —
/// the body overran its deadline — so it flips the span status to error,
/// matching `hard_error` / `circuit_break`. Guards the load-bearing
/// `timeout` arm in `record_tool_span_outcome`'s error-status set (the
/// inline comment there once claimed timeout was soft).
#[test]
fn test_span_outcome_timeout_sets_error_status() {
    use librefang_types::tool::ToolExecutionStatus as S;
    let fields = capture_span_fields(|| record_tool_span_outcome(true, Some(S::Expired)));
    assert_eq!(
        fields.get("tool.outcome").map(String::as_str),
        Some("timeout")
    );
    assert_eq!(
        fields.get("otel.status_code").map(String::as_str),
        Some("error"),
        "a tool timeout is a genuine execution failure and must set the span status to error"
    );
}

/// The success path records `tool.outcome = success`-equivalent (`none`)
/// and never touches the span status.
#[test]
fn test_span_outcome_success_is_not_errored() {
    use librefang_types::tool::ToolExecutionStatus as S;
    let fields = capture_span_fields(|| record_tool_span_outcome(false, Some(S::Completed)));
    assert_eq!(fields.get("tool.outcome").map(String::as_str), Some("none"));
    assert!(!fields.contains_key("otel.status_code"));
}

/// Regression for #6226 — `librefang_tool_call_total` must carry an `agent` label so tool failures can be attributed per-agent.
/// Asserts the counter is emitted with `agent`, `tool`, and `outcome` labels and that the agent id is sanitized + length-capped like the tool label.
#[test]
fn test_record_tool_call_metric_carries_agent_label() {
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();

    // A control char and an over-long id exercise the sanitize/cap path — a hallucinated or hostile caller id must not blow up cardinality.
    let raw_agent = format!("agent\u{0007}-{}", "x".repeat(200));

    metrics::with_local_recorder(&recorder, || {
        record_tool_call_metric(&raw_agent, "shell_exec", true, None, None);
    });

    let snap = snapshotter.snapshot().into_vec();
    let entry = snap.iter().find(|(ckey, _, _, val)| {
        ckey.key().name() == "librefang_tool_call_total"
            && ckey
                .key()
                .labels()
                .any(|l| l.key() == "tool" && l.value() == "shell_exec")
            && ckey
                .key()
                .labels()
                .any(|l| l.key() == "outcome" && l.value() == "failure")
            && ckey.key().labels().any(|l| l.key() == "agent")
            && matches!(val, DebugValue::Counter(_))
    });
    let (ckey, _, _, val) = entry.expect(
        "librefang_tool_call_total must carry an agent label alongside tool/outcome (#6226)",
    );

    let agent_value = ckey
        .key()
        .labels()
        .find(|l| l.key() == "agent")
        .map(|l| l.value().to_string())
        .expect("agent label must be present");
    // Control char stripped, length capped at 64 (same as sanitize_tool_label).
    assert!(
        !agent_value.contains('\u{0007}'),
        "agent label must strip control chars"
    );
    assert!(
        agent_value.chars().count() <= 64,
        "agent label must be length-capped to keep cardinality bounded, got {} chars",
        agent_value.chars().count()
    );
    if let DebugValue::Counter(count) = val {
        assert_eq!(*count, 1, "counter must be incremented exactly once");
    }
}

// ── Agent-loop exit metric ──────────────────────────────────────────────

/// Pins every `classify_exit_reason` mapping so future variant changes can't silently re-bucket an exit.
#[test]
fn test_classify_exit_reason_covers_every_branch() {
    // completed — any Ok return (finalized reply, silent completion,
    // MaxTokens partial, interrupt cancel, provider-not-configured).
    assert_eq!(
        classify_exit_reason(&Ok(AgentLoopResult::default())),
        "completed"
    );
    // max_iterations — #8556: the loop delivered its best-so-far text and
    // returned Ok with `hit_iteration_cap`. This is the path the cap fix
    // produces; the Err arm below is retained defensively.
    assert_eq!(
        classify_exit_reason(&Ok(AgentLoopResult {
            hit_iteration_cap: true,
            truncated_by_continuation: false,
            ..Default::default()
        })),
        "max_iterations"
    );
    // max_iterations — legacy Err shape.
    assert_eq!(
        classify_exit_reason(&Err(LibreFangError::MaxIterationsExceeded(40))),
        "max_iterations"
    );
    // repeated_tool_failures — consecutive_all_failed cap reached.
    assert_eq!(
        classify_exit_reason(&Err(LibreFangError::RepeatedToolFailures {
            iterations: 3,
            error_count: 3,
        })),
        "repeated_tool_failures"
    );
    // content_filtered — provider safety / content filter blocked the reply.
    assert_eq!(
        classify_exit_reason(&Err(LibreFangError::ContentFiltered {
            message: "blocked".to_string(),
        })),
        "content_filtered"
    );
    // circuit_break — loop-guard global breaker surfaces as Internal(msg)
    // whose text begins with the shared CIRCUIT_BREAKER_MSG_PREFIX const.
    let cb_msg = format!(
        "{} exceeded 30 total tool calls in this loop. The agent appears to be stuck.",
        crate::loop_guard::CIRCUIT_BREAKER_MSG_PREFIX
    );
    assert_eq!(
        classify_exit_reason(&Err(LibreFangError::Internal(cb_msg))),
        "circuit_break"
    );
    // error — any other propagated Err (e.g. an unrelated Internal error).
    assert_eq!(
        classify_exit_reason(&Err(LibreFangError::Internal(
            "some unrelated failure".to_string()
        ))),
        "error"
    );
}

/// Counter increments exactly once per call with the right agent and reason labels.
#[test]
fn test_record_agent_loop_exit_increments_once_with_labels() {
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    // One representative per reason: an Ok (completed), the #8556 cap-
    // delivered Ok (max_iterations), and a structured Err (max_iterations).
    // Each must produce a single increment with the right reason label and
    // the agent label.
    let cases: &[(LibreFangResult<AgentLoopResult>, &str)] = &[
        (Ok(AgentLoopResult::default()), "completed"),
        (
            Ok(AgentLoopResult {
                hit_iteration_cap: true,
                truncated_by_continuation: false,
                ..Default::default()
            }),
            "max_iterations",
        ),
        (
            Err(LibreFangError::MaxIterationsExceeded(40)),
            "max_iterations",
        ),
    ];

    for (result, expected_reason) in cases {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        metrics::with_local_recorder(&recorder, || {
            record_agent_loop_exit("my-agent", result);
        });

        let snap = snapshotter.snapshot().into_vec();
        let exit_counter = snap.iter().find(|(ckey, _, _, val)| {
            ckey.key().name() == "librefang_agent_loop_exits_total"
                && ckey
                    .key()
                    .labels()
                    .any(|l| l.key() == "agent" && l.value() == "my-agent")
                && ckey
                    .key()
                    .labels()
                    .any(|l| l.key() == "reason" && l.value() == *expected_reason)
                && matches!(val, DebugValue::Counter(_))
        });
        assert!(
            exit_counter.is_some(),
            "agent-loop exit counter must be recorded with reason={expected_reason}"
        );
        if let Some((_, _, _, DebugValue::Counter(count))) = exit_counter {
            assert_eq!(
                *count, 1,
                "exit counter for reason={expected_reason} must increment exactly once"
            );
        }
    }
}

/// A pathological agent name cannot blow up metric cardinality.
#[test]
fn test_sanitize_agent_label_strips_control_and_caps_length() {
    assert_eq!(sanitize_agent_label("agent\u{0007}\n-1"), "agent-1");
    let long: String = "a".repeat(200);
    assert_eq!(sanitize_agent_label(&long).chars().count(), 64);
}

// ── Incognito persistence guards (refs #4073) ──────────────────────────
//
// These two tests prove the `LoopOptions::incognito` guard at the
// `finalize_successful_end_turn` save site actually skips the SQLite
// write. Replaces the earlier `test_incognito_message_does_not_persist_session`
// integration test which never reached the save site (it used a
// misconfigured provider so the LLM call failed before any save was
// attempted, making the assertion vacuously true regardless of whether
// the guard was wired in).

/// Control: a normal end-turn with `incognito: false` MUST persist the
/// session via `finalize_successful_end_turn`. If this fails, the
/// incognito test below loses its meaning (it might be passing because
/// the save path is broken, not because the guard worked).
#[tokio::test]
async fn test_normal_turn_persists_session_as_incognito_control() {
    let memory = librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap();
    let agent_id = librefang_types::agent::AgentId::new();
    let session_id = librefang_types::agent::SessionId::new();
    let mut session = librefang_memory::session::Session {
        id: session_id,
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
    };
    let manifest = test_manifest();
    let driver: Arc<dyn LlmDriver> = Arc::new(NormalDriver);

    run_agent_loop(
        &manifest,
        "Say hello",
        &mut session,
        &memory,
        driver,
        &[],
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        &LoopOptions::default(),
    )
    .await
    .expect("loop should complete");

    let persisted = memory
        .get_session(session_id)
        .expect("get_session must not error");
    assert!(
        persisted.is_some(),
        "control: normal (non-incognito) end-turn MUST persist session — \
         if this fails, the incognito test below tests nothing",
    );
    let persisted = persisted.unwrap();
    assert!(
        persisted.messages.len() >= 2,
        "control: normal end-turn must persist user msg + assistant reply, got {} msgs",
        persisted.messages.len(),
    );
}

#[tokio::test]
async fn test_heartbeat_pruning_keeps_new_messages_start_on_current_turn() {
    let memory = librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap();
    let agent_id = librefang_types::agent::AgentId::new();
    let session_id = librefang_types::agent::SessionId::new();
    let mut messages = Vec::new();
    for index in 0..12 {
        messages.push(Message::user(format!("heartbeat {index}")));
        messages.push(Message::assistant("[no reply needed]"));
    }
    let mut session = librefang_memory::session::Session {
        id: session_id,
        agent_id,
        parent_session_id: None,
        messages,
        context_window_tokens: 0,
        label: None,
        model_override: None,
        reasoning_effort: None,
        messages_generation: 0,
        last_repaired_generation: None,
        peer_id: None,
    };
    let mut manifest = test_manifest();
    manifest.autonomous = Some(librefang_types::agent::AutonomousConfig {
        heartbeat_keep_recent: Some(2),
        ..Default::default()
    });
    let driver: Arc<dyn LlmDriver> = Arc::new(NormalDriver);

    let result = run_agent_loop(
        &manifest,
        "current turn",
        &mut session,
        &memory,
        driver,
        &[],
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        &LoopOptions::default(),
    )
    .await
    .expect("loop should complete");

    assert!(
        result.new_messages_start <= session.messages.len(),
        "returned message boundary {} exceeds pruned session length {}",
        result.new_messages_start,
        session.messages.len(),
    );
    let new_messages = &session.messages[result.new_messages_start..];
    assert_eq!(new_messages.len(), 2);
    assert_eq!(new_messages[0].role, Role::User);
    assert_eq!(new_messages[0].content.text_content(), "current turn");
    assert_eq!(new_messages[1].role, Role::Assistant);
    assert_eq!(
        new_messages[1].content.text_content(),
        "Hello from the agent!"
    );
}

/// `LoopOptions::incognito = true` MUST suppress the SQLite write at
/// `finalize_successful_end_turn` even on a clean end-turn.
#[tokio::test]
async fn test_incognito_skips_session_save_on_end_turn() {
    let memory = librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap();
    let agent_id = librefang_types::agent::AgentId::new();
    let session_id = librefang_types::agent::SessionId::new();
    let mut session = librefang_memory::session::Session {
        id: session_id,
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
    };
    let manifest = test_manifest();
    let driver: Arc<dyn LlmDriver> = Arc::new(NormalDriver);
    let opts = LoopOptions {
        incognito: true,
        ..LoopOptions::default()
    };

    let result = run_agent_loop(
        &manifest,
        "Say hello",
        &mut session,
        &memory,
        driver,
        &[],
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        &opts,
    )
    .await
    .expect("loop should complete");

    // The LLM must still have produced a normal response — incognito
    // only suppresses persistence, not the turn itself.
    assert_eq!(result.response, "Hello from the agent!");

    // Session row must NOT exist in SQLite — `save_session_async` is
    // skipped at every site under the `incognito` guard.
    let persisted = memory
        .get_session(session_id)
        .expect("get_session must not error");
    assert!(
        persisted.is_none(),
        "incognito turn MUST NOT persist session to SQLite, got: {persisted:?}",
    );

    // The in-memory `session` object held by the caller still reflects
    // the turn — the LLM saw full context and the assistant reply was
    // appended in-process. Only the disk write was suppressed.
    assert!(
        session.messages.len() >= 2,
        "in-memory session must still contain user msg + assistant reply (only the \
         SQLite write is suppressed) — got {} msgs",
        session.messages.len(),
    );
}

#[tokio::test]
async fn test_incognito_skips_proactive_memory_auto_memorize() {
    let memory = Arc::new(librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap());
    let agent_id = librefang_types::agent::AgentId::new();
    let mut session = librefang_memory::session::Session {
        id: librefang_types::agent::SessionId::new(),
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
    };
    let manifest = test_manifest();
    let driver: Arc<dyn LlmDriver> = Arc::new(NormalDriver);
    let proactive_memory = Arc::new(librefang_memory::ProactiveMemoryStore::with_default_config(
        Arc::clone(&memory),
    ));
    let user_id = agent_id.to_string();
    let opts = LoopOptions {
        incognito: true,
        ..LoopOptions::default()
    };

    assert_eq!(
        proactive_memory
            .count(&user_id, Some(librefang_types::memory::MemoryLevel::User))
            .expect("memory count before turn must not error"),
        0,
    );

    let result = run_agent_loop(
        &manifest,
        "I prefer dark mode for all my editors",
        &mut session,
        memory.as_ref(),
        driver,
        &[],
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Some(proactive_memory.clone()),
        None,
        None,
        &opts,
    )
    .await
    .expect("loop should complete");

    assert_eq!(result.response, "Hello from the agent!");
    assert!(
        result.memories_saved.is_empty(),
        "incognito turn must not report proactive memories saved: {:?}",
        result.memories_saved,
    );
    assert_eq!(
        proactive_memory
            .count(&user_id, Some(librefang_types::memory::MemoryLevel::User))
            .expect("memory count after incognito turn must not error"),
        0,
        "incognito turn must skip proactive auto_memorize storage",
    );
}

#[tokio::test]
async fn test_normal_turn_auto_memorizes_proactive_memory_control() {
    let memory = Arc::new(librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap());
    let agent_id = librefang_types::agent::AgentId::new();
    let mut session = librefang_memory::session::Session {
        id: librefang_types::agent::SessionId::new(),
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
    };
    let manifest = test_manifest();
    let driver: Arc<dyn LlmDriver> = Arc::new(NormalDriver);
    let proactive_memory = Arc::new(librefang_memory::ProactiveMemoryStore::with_default_config(
        Arc::clone(&memory),
    ));
    let user_id = agent_id.to_string();

    let result = run_agent_loop(
        &manifest,
        "I prefer dark mode for all my editors",
        &mut session,
        memory.as_ref(),
        driver,
        &[],
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Some(proactive_memory.clone()),
        None,
        None,
        &LoopOptions::default(),
    )
    .await
    .expect("loop should complete");

    assert_eq!(result.response, "Hello from the agent!");
    assert!(
        !result.memories_saved.is_empty(),
        "normal turn should report proactive memory writes"
    );
    assert!(
        proactive_memory
            .count(&user_id, Some(librefang_types::memory::MemoryLevel::User))
            .expect("memory count after normal turn must not error")
            > 0,
        "normal turn should auto_memorize the preference fixture"
    );
}

/// Calls one tool, then answers.
struct OneToolCallDriver {
    tool: &'static str,
    calls: AtomicU32,
}

#[async_trait]
impl LlmDriver for OneToolCallDriver {
    async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let first = self.calls.fetch_add(1, Ordering::Relaxed) == 0;
        let input = serde_json::json!({"key": "k", "value": "v"});
        Ok(CompletionResponse {
            text_synthesized_from_thinking: false,
            content: vec![if first {
                ContentBlock::ToolUse {
                    id: "tool_1".to_string(),
                    name: self.tool.to_string(),
                    input: input.clone(),
                    provider_metadata: None,
                }
            } else {
                ContentBlock::Text {
                    text: "Done.".to_string(),
                    provider_metadata: None,
                }
            }],
            stop_reason: if first {
                StopReason::ToolUse
            } else {
                StopReason::EndTurn
            },
            tool_calls: if first {
                vec![ToolCall {
                    id: "tool_1".to_string(),
                    name: self.tool.to_string(),
                    input,
                }]
            } else {
                Vec::new()
            },
            usage: TokenUsage::default(),
            actual_provider: None,
            actual_model: None,
        })
    }
}

/// An incognito turn changes no stored memory, and must not claim that it removed something (#8956 review).
#[tokio::test]
async fn test_incognito_does_not_report_a_removal_it_dropped() {
    for (tool, expected) in [
        ("memory_store", "ok"),
        ("memory_delete", "Nothing was removed"),
        ("memory_semantic_forget", "Nothing was removed"),
    ] {
        let memory = librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap();
        let mut session = librefang_memory::session::Session {
            id: librefang_types::agent::SessionId::new(),
            agent_id: librefang_types::agent::AgentId::new(),
            parent_session_id: None,
            messages: Vec::new(),
            context_window_tokens: 0,
            label: None,
            model_override: None,
            reasoning_effort: None,
            messages_generation: 0,
            last_repaired_generation: None,
            peer_id: None,
        };
        let tools: Vec<ToolDefinition> = crate::tool_runner::builtin_tool_definitions()
            .into_iter()
            .filter(|t| t.name == tool)
            .collect();
        let driver: Arc<dyn LlmDriver> = Arc::new(OneToolCallDriver {
            tool,
            calls: AtomicU32::new(0),
        });

        run_agent_loop(
            &test_manifest(),
            "Change my memory",
            &mut session,
            &memory,
            driver,
            &tools,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &LoopOptions {
                incognito: true,
                ..LoopOptions::default()
            },
        )
        .await
        .expect("loop should complete");

        let results: Vec<&str> = session
            .messages
            .iter()
            .filter_map(|m| match &m.content {
                MessageContent::Blocks(blocks) => Some(blocks),
                _ => None,
            })
            .flatten()
            .filter_map(|b| match b {
                ContentBlock::ToolResult { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 1, "{tool}");
        // `memory_store` has no kernel here, so "ok" also proves that the tool itself never ran.
        assert!(results[0].starts_with(expected), "{tool}: {}", results[0]);
    }
}

/// Reports that the user declined, as the LLM extractor does for an English wording the pattern check does not know.
struct DecliningExtractor;

#[async_trait]
impl librefang_types::memory::MemoryExtractor for DecliningExtractor {
    async fn extract_memories(
        &self,
        _messages: &[serde_json::Value],
        _categories: &[String],
    ) -> librefang_types::error::LibreFangResult<librefang_types::memory::ExtractionResult> {
        Ok(librefang_types::memory::ExtractionResult {
            memories: Vec::new(),
            relations: Vec::new(),
            has_content: false,
            trigger: "test".to_string(),
            conflicts: Vec::new(),
            memory_declined: true,
        })
    }

    fn format_context(&self, _memories: &[librefang_types::memory::MemoryItem]) -> String {
        String::new()
    }
}

/// #8913: neither extracted facts nor the verbatim exchange may be saved when the user asks to leave memory unchanged.
#[tokio::test]
async fn test_declined_turn_writes_no_memory_at_all() {
    use librefang_memory::ProactiveMemoryStore;

    let preview =
        "I prefer dark mode. Show me what you would save, but leave saved memory unchanged.";
    for (message, extractor_declines, expect_rows) in [
        (preview, false, false),
        (
            "Could you give me a preview while leaving retention to me?",
            true,
            false,
        ),
        ("I prefer dark mode for all my editors", false, true),
    ] {
        let memory = Arc::new(librefang_memory::MemorySubstrate::open_in_memory(0.01).unwrap());
        let agent_id = librefang_types::agent::AgentId::new();
        let mut session = librefang_memory::session::Session {
            id: librefang_types::agent::SessionId::new(),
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
        };
        let manifest = test_manifest();
        let driver: Arc<dyn LlmDriver> = Arc::new(NormalDriver);
        let proactive_memory = Arc::new(if extractor_declines {
            ProactiveMemoryStore::with_extractor(
                Arc::clone(&memory),
                Default::default(),
                Arc::new(DecliningExtractor),
            )
        } else {
            ProactiveMemoryStore::with_default_config(Arc::clone(&memory))
        });

        let result = run_agent_loop(
            &manifest,
            message,
            &mut session,
            memory.as_ref(),
            driver,
            &[],
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(proactive_memory),
            None,
            None,
            &LoopOptions::default(),
        )
        .await
        .expect("loop should complete");

        assert_eq!(result.response, "Hello from the agent!");
        assert_eq!(!result.memories_saved.is_empty(), expect_rows, "{message}");
        let rows = memory
            .recall("", 50, None)
            .await
            .expect("recall must not error");
        assert_eq!(!rows.is_empty(), expect_rows, "{message}: {rows:?}");
    }
}

// --- #6010: redact_images_for_text_only ---

#[test]
fn redact_images_for_text_only_replaces_image_and_imagefile_blocks() {
    use super::super::redact_images_for_text_only;
    use librefang_types::message::{ContentBlock, Message, MessageContent, Role};

    let messages = vec![
        // Plain text user message — must be left untouched.
        Message {
            role: Role::User,
            content: MessageContent::Text("hello".to_string()),
            pinned: false,
            timestamp: None,
        },
        // Mixed block message: a Text block, an inline Image, and an
        // on-disk ImageFile. Both image variants must be redacted; the
        // Text block and surrounding structure must survive.
        Message {
            role: Role::User,
            content: MessageContent::Blocks(vec![
                ContentBlock::Text {
                    text: "what is in this photo?".to_string(),
                    provider_metadata: None,
                },
                ContentBlock::Image {
                    media_type: "image/png".to_string(),
                    data: "aGVsbG8=".to_string(),
                },
                ContentBlock::ImageFile {
                    media_type: "image/jpeg".to_string(),
                    path: "/tmp/photo.jpg".to_string(),
                },
            ]),
            pinned: false,
            timestamp: None,
        },
    ];

    let out = redact_images_for_text_only(messages, "deepseek-v4");

    // First message untouched.
    assert!(matches!(
        &out[0].content,
        MessageContent::Text(t) if t == "hello"
    ));

    let blocks = match &out[1].content {
        MessageContent::Blocks(b) => b,
        other => panic!("expected Blocks, got {other:?}"),
    };
    assert_eq!(blocks.len(), 3, "block count must be preserved");
    // Original text block survives verbatim.
    assert!(matches!(
        &blocks[0],
        ContentBlock::Text { text, .. } if text == "what is in this photo?"
    ));
    // No image block of either variant may remain.
    assert!(
        !blocks.iter().any(|b| matches!(
            b,
            ContentBlock::Image { .. } | ContentBlock::ImageFile { .. }
        )),
        "all image blocks must be redacted"
    );
    // The two image slots became text placeholders mentioning the model.
    for idx in [1usize, 2usize] {
        match &blocks[idx] {
            ContentBlock::Text { text, .. } => {
                assert!(
                    text.contains("image omitted") && text.contains("deepseek-v4"),
                    "redacted placeholder must mention omission + model, got {text:?}"
                );
            }
            other => panic!("expected redacted Text placeholder, got {other:?}"),
        }
    }
}

#[test]
fn redact_images_for_text_only_preserves_imagefile_path() {
    use super::super::redact_images_for_text_only;
    use librefang_types::message::{ContentBlock, Message, MessageContent, Role};

    let messages = vec![Message {
        role: Role::User,
        content: MessageContent::Blocks(vec![
            // On-disk image: path must survive into the placeholder so a text-only agent can still read/attach the raw file.
            ContentBlock::ImageFile {
                media_type: "image/png".to_string(),
                path: "/tmp/librefang_uploads/0dc8dfe0.png".to_string(),
            },
            // Inline base64 image: no path exists, so none may be fabricated.
            ContentBlock::Image {
                media_type: "image/jpeg".to_string(),
                data: "aGVsbG8=".to_string(),
            },
        ]),
        pinned: false,
        timestamp: None,
    }];

    let out = redact_images_for_text_only(messages, "deepseek-v4");
    let blocks = match &out[0].content {
        MessageContent::Blocks(b) => b,
        other => panic!("expected Blocks, got {other:?}"),
    };

    // ImageFile placeholder keeps the on-disk path.
    match &blocks[0] {
        ContentBlock::Text { text, .. } => {
            assert!(
                text.contains("image omitted") && text.contains("no vision support"),
                "got {text:?}"
            );
            assert!(
                text.contains("/tmp/librefang_uploads/0dc8dfe0.png"),
                "ImageFile placeholder must keep the on-disk path, got {text:?}"
            );
        }
        other => panic!("expected Text, got {other:?}"),
    }
    // Base64 Image placeholder must not claim a path it does not have.
    match &blocks[1] {
        ContentBlock::Text { text, .. } => {
            assert!(text.contains("image omitted"), "got {text:?}");
            assert!(
                !text.contains("on disk at"),
                "base64 Image has no path and must not claim one, got {text:?}"
            );
        }
        other => panic!("expected Text, got {other:?}"),
    }
}

#[test]
fn redact_images_for_text_only_is_noop_without_images() {
    use super::super::redact_images_for_text_only;
    use librefang_types::message::{ContentBlock, Message, MessageContent, Role};

    let messages = vec![Message {
        role: Role::Assistant,
        content: MessageContent::Blocks(vec![
            ContentBlock::Text {
                text: "sure".to_string(),
                provider_metadata: None,
            },
            ContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "search".to_string(),
                input: serde_json::json!({"q": "x"}),
                provider_metadata: None,
            },
        ]),
        pinned: false,
        timestamp: None,
    }];
    let original = messages.clone();
    let out = redact_images_for_text_only(messages, "gpt-4o");
    // Non-image content is structurally unchanged.
    assert_eq!(
        format!("{:?}", out[0].content),
        format!("{:?}", original[0].content),
        "messages without image blocks must pass through unchanged"
    );
}

// --- Loop-guard outcome recording --------------------------------------
//
// `record_loop_guard_outcome` is the post-execution half of the guard: it feeds the result back in, which is what arms `blocked_outcomes` for the next `check()`.
// Before it was wired the outcome counters stayed empty for the whole loop and only the per-call counter could ever block anything.

/// One executed tool call carrying `content` as both the raw result and the content the model would see.
/// `execution_ms` is what distinguishes a call that ran the tool body from a short-circuit (fork-allowlist rejection, incognito drop, hook block), so it is a parameter.
fn executed_tool_call(content: &str, execution_ms: Option<u64>) -> ExecutedToolCall {
    ExecutedToolCall {
        result: librefang_types::tool::ToolResult {
            tool_use_id: "tid_1".to_string(),
            content: content.to_string(),
            is_error: false,
            status: librefang_types::tool::ToolExecutionStatus::Completed,
            ..Default::default()
        },
        final_content: content.to_string(),
        execution_ms,
    }
}

#[test]
fn record_loop_guard_outcome_blocks_the_call_after_three_identical_results() {
    use super::super::tool_call::record_loop_guard_outcome;

    let mut guard = LoopGuard::new(LoopGuardConfig::default());
    let tool_call = ToolCall {
        id: "tid_1".to_string(),
        name: "task_claim".to_string(),
        input: serde_json::json!({}),
    };

    // Three calls that run and return the same thing.
    // The first is silent; the second and third carry the guard's advisory into the tool result.
    for i in 1..=3 {
        let verdict = guard.check(&tool_call.name, &tool_call.input);
        assert!(
            !matches!(verdict, LoopGuardVerdict::Block(_)),
            "call {i} must still run: {verdict:?}"
        );
        let mut executed = executed_tool_call("The queue is empty.", Some(4));
        record_loop_guard_outcome(&mut guard, &tool_call, &mut executed);
        if i == 1 {
            assert_eq!(
                executed.final_content, "The queue is empty.",
                "a first result has nothing to repeat and must not be annotated"
            );
        } else {
            assert!(
                executed.final_content.contains("[LOOP GUARD]")
                    && executed.final_content.contains("identical results"),
                "repeat {i} must carry the outcome advisory, got: {:?}",
                executed.final_content
            );
        }
    }

    // Fourth call: blocked on the outcome rule, one call before `block_threshold` (5) would have stopped it.
    let verdict = guard.check(&tool_call.name, &tool_call.input);
    assert!(
        matches!(&verdict, LoopGuardVerdict::Block(msg) if msg.contains("identical results")),
        "expected an outcome block on the fourth identical call, got: {verdict:?}"
    );
}

#[test]
fn record_loop_guard_outcome_ignores_calls_that_never_ran() {
    use super::super::tool_call::record_loop_guard_outcome;

    let mut guard = LoopGuard::new(LoopGuardConfig::default());
    let tool_call = ToolCall {
        id: "tid_1".to_string(),
        name: "task_claim".to_string(),
        input: serde_json::json!({}),
    };

    // A hook block, a fork-allowlist rejection and an incognito drop all produce constant content without running the tool.
    // Recording them would let the runtime's own refusals look like a tool repeating itself.
    for _ in 0..3 {
        guard.check(&tool_call.name, &tool_call.input);
        let mut executed = executed_tool_call("Hook blocked tool 'task_claim': policy", None);
        record_loop_guard_outcome(&mut guard, &tool_call, &mut executed);
        assert_eq!(
            executed.final_content, "Hook blocked tool 'task_claim': policy",
            "a call that never ran must not be annotated"
        );
    }

    // Nothing was recorded, so the fourth call is judged by the per-call counter alone — a warning, not the outcome block.
    let verdict = guard.check(&tool_call.name, &tool_call.input);
    assert!(
        matches!(verdict, LoopGuardVerdict::Warn(_)),
        "expected the plain repeat warning, got: {verdict:?}"
    );
}

#[test]
fn record_loop_guard_outcome_appends_the_poll_backoff_suggestion() {
    use super::super::tool_call::record_loop_guard_outcome;

    let mut guard = LoopGuard::new(LoopGuardConfig::default());
    let tool_call = ToolCall {
        id: "tid_1".to_string(),
        name: "shell_exec".to_string(),
        input: serde_json::json!({"command": "docker ps"}),
    };

    // The backoff schedule starts on the second call of the same poll.
    let mut first = executed_tool_call("CONTAINER ID   IMAGE   STATUS", Some(7));
    record_loop_guard_outcome(&mut guard, &tool_call, &mut first);
    assert_eq!(
        first.final_content, "CONTAINER ID   IMAGE   STATUS",
        "the first poll has nothing to pace"
    );

    let mut second = executed_tool_call("CONTAINER ID   IMAGE   STATUS", Some(7));
    record_loop_guard_outcome(&mut guard, &tool_call, &mut second);
    assert!(
        second.final_content.contains("Wait roughly 5s"),
        "expected the first backoff step on the second poll, got: {:?}",
        second.final_content
    );

    // An unchanged answer is what a wait loop looks like, so a poll call is paced rather than accused of returning identical results.
    let mut third = executed_tool_call("CONTAINER ID   IMAGE   STATUS", Some(7));
    record_loop_guard_outcome(&mut guard, &tool_call, &mut third);
    assert!(
        !third.final_content.contains("identical results"),
        "a poll call must keep its relaxed outcome thresholds, got: {:?}",
        third.final_content
    );
    assert!(
        !matches!(
            guard.check(&tool_call.name, &tool_call.input),
            LoopGuardVerdict::Block(_)
        ),
        "three identical poll answers must not block the next poll"
    );
}

/// The advisory text and the relaxed outcome budget are both gated on a call that *declares* itself a poll, not on the broad classifier `check` uses.
/// `LoopGuard::is_poll_call` also treats any parameter object mentioning `status` / `poll` / `wait` as polling, for any tool name, which sweeps up ordinary listings — `task_list {"status": "pending"}` and `goal_update {"goal_id": …, "status": "in_progress"}` both match.
/// Telling those to wait five seconds is false advice, and tripling their outcome budget would weaken the guard 3x for exactly the calls it was written to stop.
#[test]
fn record_loop_guard_outcome_does_not_pace_ordinary_calls_that_mention_status() {
    use super::super::tool_call::record_loop_guard_outcome;

    let mut guard = LoopGuard::new(LoopGuardConfig::default());
    let tool_call = ToolCall {
        id: "tid_1".to_string(),
        name: "task_list".to_string(),
        input: serde_json::json!({"status": "pending"}),
    };

    for i in 1..=3 {
        let verdict = guard.check(&tool_call.name, &tool_call.input);
        assert!(
            !matches!(verdict, LoopGuardVerdict::Block(_)),
            "call {i} must still run: {verdict:?}"
        );
        let mut executed = executed_tool_call("No pending tasks.", Some(3));
        record_loop_guard_outcome(&mut guard, &tool_call, &mut executed);
        assert!(
            !executed.final_content.contains("This looks like polling"),
            "repeat {i} of an ordinary listing must not be told to wait, got: {:?}",
            executed.final_content
        );
    }

    let verdict = guard.check(&tool_call.name, &tool_call.input);
    assert!(
        matches!(&verdict, LoopGuardVerdict::Block(msg) if msg.contains("identical results")),
        "the fourth identical listing must hit the strict outcome threshold, got: {verdict:?}"
    );
}
