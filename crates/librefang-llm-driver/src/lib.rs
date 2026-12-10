//! LLM driver trait and types.
//!
//! Abstracts over multiple LLM providers (Anthropic, OpenAI, Ollama, etc.).

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use librefang_types::config::{
    AzureOpenAiConfig, PromptCacheStrategy, ResponseFormat, VertexAiConfig,
};
use librefang_types::message::{ContentBlock, Message, StopReason, TokenUsage};
use librefang_types::tool::{ToolCall, ToolDefinition};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Error type for LLM driver operations.
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum LlmError {
    /// HTTP request failed.
    #[error("HTTP error: {0}")]
    Http(String),
    /// API returned an error.
    #[error("API error ({status}): {message}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// Error message from the API.
        message: String,
        /// Typed provider error code parsed from the structured response body
        /// (e.g. `error.code = "rate_limit_exceeded"`). When present,
        /// [`LlmError::failover_reason`] classifies via this typed value
        /// instead of substring-matching the human-readable `message`. Drivers
        /// that have not been migrated to populate this field (or transport
        /// paths that never see a structured body) leave this `None` and fall
        /// back to status-code-only classification. See #3745.
        code: Option<crate::llm_errors::ProviderErrorCode>,
    },
    /// Rate limited — should retry after delay.
    #[error("Rate limited, retry after {retry_after_ms}ms{}", message.as_deref().map(|m| format!(": {m}")).unwrap_or_default())]
    RateLimited {
        /// How long to wait before retrying.
        retry_after_ms: u64,
        /// Optional original message from the provider (e.g. "You've hit your limit · resets 10am (UTC)").
        message: Option<String>,
    },
    /// Response parsing failed.
    #[error("Parse error: {0}")]
    Parse(String),
    /// No API key configured.
    #[error("Missing API key: {0}")]
    MissingApiKey(String),
    /// Model overloaded.
    #[error("Model overloaded, retry after {retry_after_ms}ms")]
    Overloaded {
        /// How long to wait before retrying.
        retry_after_ms: u64,
    },
    /// Authentication failed (invalid/missing API key).
    #[error("Authentication failed: {0}")]
    AuthenticationFailed(String),
    /// Model not found.
    #[error("Model not found: {0}")]
    ModelNotFound(String),
    /// Subprocess timed out due to inactivity, but partial output was captured.
    ///
    /// `partial_text` is wrapped in `Option<Arc<str>>` so cloning the error
    /// (e.g. when stringifying through `LibreFangError::LlmDriver(e.to_string())`,
    /// matching for failover decisions, etc.) is an O(1) refcount bump rather
    /// than copying potentially-megabyte payloads. Most consumers only ever
    /// read `partial_text_len` (which is what `Display` references) and never
    /// touch the body; CLI driver callers that DO want to forward the partial
    /// to the user can still pattern-match the variant and clone cheaply. See
    /// #3552.
    #[error("Timed out after {inactivity_secs}s of inactivity (last: {last_activity}, {partial_text_len} chars partial output)")]
    TimedOut {
        inactivity_secs: u64,
        partial_text: Option<Arc<str>>,
        partial_text_len: usize,
        /// Last known activity before the process stalled.
        last_activity: String,
    },

    /// Every entry in a [`crate::LlmDriver`] fallback chain refused the
    /// request — either pre-checked as exhausted (#4807) or attempted and
    /// failed. `details` enumerates the slots and the reason each is out;
    /// the vec is sorted by `provider_id` ascending so any stringified
    /// surface (logs, error responses, prompt-included error text) is
    /// byte-identical across processes (#3298).
    ///
    /// `cause` carries the last underlying provider error when at least
    /// one slot was attempted before the chain ran dry. It is exposed
    /// through [`std::error::Error::source`] via `thiserror`'s `#[source]`
    /// attribute so callers walking the error chain still see the
    /// upstream failure (`librefang-llm-driver/AGENTS.md` rule, #3745).
    /// `None` when every slot was pre-skipped from the exhaustion
    /// store and the underlying provider was never invoked.
    #[error("All providers exhausted ({}): {}", details.len(), format_chain_details(details))]
    AllProvidersExhausted {
        /// One entry per slot in the chain, sorted by provider id.
        details: Vec<ProviderExhaustionDetail>,
        /// The last underlying provider error from the most recent
        /// attempt before the chain gave up. `Box`ed so the variant
        /// itself stays small and so the recursive `LlmError` type is
        /// well-sized.
        #[source]
        cause: Option<Box<LlmError>>,
    },
}

/// One row of [`LlmError::AllProvidersExhausted::details`] — which
/// provider was tried and why it was out. Kept here next to `LlmError`
/// (rather than imported from [`crate::exhaustion`]) because constructing
/// this row only requires a string and a reason — the in-memory store is
/// not on the path of building the error.
#[derive(Debug, Clone, Serialize)]
pub struct ProviderExhaustionDetail {
    pub provider_id: String,
    pub reason: crate::exhaustion::ExhaustionReason,
}

fn format_chain_details(details: &[ProviderExhaustionDetail]) -> String {
    if details.is_empty() {
        return "<empty chain>".to_string();
    }
    details
        .iter()
        .map(|d| format!("{}={}", d.provider_id, d.reason.as_metric_label()))
        .collect::<Vec<_>>()
        .join(", ")
}

impl LlmError {
    /// Classify this error into a [`crate::llm_errors::FailoverReason`] that
    /// drives provider-switching decisions in `FallbackChain`.
    ///
    /// Classification is purely structural (variant + embedded status/message)
    /// and therefore allocation-free and infallible.
    pub fn failover_reason(&self) -> crate::llm_errors::FailoverReason {
        use crate::llm_errors::{FailoverReason, ProviderErrorCode};
        match self {
            // Rate-limited: retry the same provider after a backoff.
            LlmError::RateLimited { retry_after_ms, .. } => {
                FailoverReason::RateLimit(if *retry_after_ms > 0 {
                    Some(*retry_after_ms)
                } else {
                    None
                })
            }

            // HTTP-level API error.
            //
            // When the driver populated `code`, classify by the typed enum —
            // exhaustive, locale-independent, and immune to provider rewording
            // (#3745). When `code` is `None`, fall back to status-code-only
            // classification (no substring matching of the human-readable
            // message). Drivers that need fine-grained behaviour from
            // ambiguous statuses (403, 404, 400) must populate `code`.
            LlmError::Api {
                status,
                code: Some(code),
                ..
            } => match code {
                ProviderErrorCode::RateLimit => FailoverReason::RateLimit(None),
                ProviderErrorCode::CreditExhausted => FailoverReason::CreditExhausted,
                ProviderErrorCode::ContextLengthExceeded => FailoverReason::ContextTooLong,
                ProviderErrorCode::ModelNotFound | ProviderErrorCode::ServerUnavailable => {
                    FailoverReason::ModelUnavailable
                }
                ProviderErrorCode::AuthError => FailoverReason::AuthError,
                ProviderErrorCode::ServerError | ProviderErrorCode::BadRequest => {
                    // Honour known unambiguous status hints even when the
                    // typed code is generic.
                    match status {
                        413 => FailoverReason::ContextTooLong,
                        _ => FailoverReason::HttpError,
                    }
                }
            },
            LlmError::Api {
                status, code: None, ..
            } => match status {
                429 => FailoverReason::RateLimit(None),
                401 => FailoverReason::AuthError,
                402 => FailoverReason::CreditExhausted,
                413 => FailoverReason::ContextTooLong,
                503 => FailoverReason::ModelUnavailable,
                // 400/403/404/500 without a typed `code` are ambiguous —
                // skip to the next provider rather than guessing from the
                // message text.
                _ => FailoverReason::HttpError,
            },

            // Inactivity / subprocess timeout maps to Timeout.
            LlmError::TimedOut { .. } => FailoverReason::Timeout,

            // Overloaded — transient capacity error, retry same provider with back-off.
            LlmError::Overloaded { retry_after_ms } => {
                FailoverReason::RateLimit(if *retry_after_ms > 0 {
                    Some(*retry_after_ms)
                } else {
                    None
                })
            }

            // ModelNotFound → ModelUnavailable (skip to next provider).
            LlmError::ModelNotFound(_) => FailoverReason::ModelUnavailable,

            // Auth failures and missing keys indicate a misconfigured provider
            // slot.  Classify as AuthError so FallbackChain can skip to the
            // next slot, which may have a valid key.
            LlmError::AuthenticationFailed(_) | LlmError::MissingApiKey(_) => {
                FailoverReason::AuthError
            }

            // Parse errors are opaque and not recoverable by switching providers.
            LlmError::Parse(_) => FailoverReason::Unknown,

            // HTTP transport errors (connection refused, TLS failure, etc.).
            // Distinct from Timeout (inactivity/subprocess) — these are network
            // layer failures before the API even responded.
            LlmError::Http(_) => FailoverReason::HttpError,

            // The chain has nothing left to try. Classify as
            // `ChainExhausted` — a dedicated terminal reason
            // distinct from `Unknown` (the latter is "could not
            // classify"; here we know precisely what happened).
            // Callers propagate instead of looping further. Review
            // nit 7.
            LlmError::AllProvidersExhausted { .. } => FailoverReason::ChainExhausted,
        }
    }
}

/// A request to an LLM for completion.
///
/// `Default` is implemented to make field-by-field construction at the
/// many call sites cheap when only a few fields differ from the zero
/// values, and so that adding a new field in the future does not
/// require touching every construction site again. The default is *not*
/// a usable request — `model` is empty and `messages` is empty — every
/// real caller still has to set those explicitly.
#[derive(Debug, Clone, Default)]
pub struct CompletionRequest {
    /// Model identifier.
    pub model: String,
    /// Conversation messages.
    ///
    /// Wrapped in `Arc` so cloning the request (e.g. retry on rate-limit
    /// inside `call_with_retry`) only bumps a refcount instead of deep-copying
    /// 200-600 KB of message history every turn (#3766). All driver code
    /// reads through `&request.messages` / `request.messages.iter()`, both
    /// of which auto-deref through `Arc<Vec<_>>`.
    pub messages: std::sync::Arc<Vec<Message>>,
    /// Available tools the model can use.
    ///
    /// Wrapped in `Arc` so cloning the request (retry, fallback, etc.) only
    /// bumps a refcount instead of deep-copying the full tool definition list
    /// — and so the agent loop can share a single resolved tool snapshot
    /// across iterations without re-cloning every `ToolDefinition` per turn
    /// (#3586). All driver code reads through `&request.tools` /
    /// `request.tools.iter()`, both of which auto-deref through
    /// `Arc<Vec<_>>`.
    pub tools: std::sync::Arc<Vec<ToolDefinition>>,
    /// Maximum tokens to generate.
    pub max_tokens: u32,
    /// Sampling temperature.
    pub temperature: f32,
    /// Nucleus sampling (`top_p`). `None` = not set, so the provider's default applies.
    ///
    /// Typed rather than carried in [`Self::extra_body`] (#8290) because the drivers that do not merge `extra_body` dropped it silently, and the one that does forwarded it to endpoints that reject it.
    /// Each driver places it where its wire expects it, or drops it with a `debug!` when the target model has no such parameter.
    pub top_p: Option<f32>,
    /// OpenAI-family frequency penalty. `None` = not set.
    ///
    /// Sent only by the drivers whose wire has the field; see [`Self::top_p`].
    pub frequency_penalty: Option<f32>,
    /// OpenAI-family presence penalty. `None` = not set.
    ///
    /// Sent only by the drivers whose wire has the field; see [`Self::top_p`].
    pub presence_penalty: Option<f32>,
    /// Top-k sampling. `None` = not set.
    ///
    /// Anthropic, Gemini / Vertex AI and Ollama have it; the OpenAI-format driver sends it only to the local servers and gateways known to read it (see `LocalSamplerDialect`). See [`Self::top_p`].
    pub top_k: Option<u32>,
    /// Minimum-probability (min-p) sampling. `None` = not set.
    ///
    /// A llama.cpp / Ollama / vLLM parameter; see [`Self::top_k`] for where it is sent.
    pub min_p: Option<f32>,
    /// llama.cpp-style repetition penalty (`1.0` = off). `None` = not set.
    ///
    /// Not the same parameter as [`Self::frequency_penalty`]. A driver whose runtime spells it differently (vLLM's `repetition_penalty`) renames it on the wire.
    pub repeat_penalty: Option<f32>,
    /// System prompt (extracted from messages for APIs that need it separately).
    pub system: Option<String>,
    /// Extended thinking configuration (if supported by the model).
    pub thinking: Option<librefang_types::config::ThinkingConfig>,
    /// Enable prompt caching for providers that support it.
    ///
    /// - **Anthropic**: adds `cache_control: {"type": "ephemeral"}` markers
    ///   on the system block, the last tool, and the trailing 2-3 messages
    ///   (system_and_3 rolling window — uses all 4 cache breakpoints).
    /// - **OpenAI**: automatic prefix caching (no request changes needed, but
    ///   cached token counts are parsed from the response).
    pub prompt_caching: bool,
    /// Cache TTL hint when [`Self::prompt_caching`] is enabled.
    ///
    /// - `None` (default) → 5-minute ephemeral cache (1.25x write multiplier).
    /// - `Some("1h")` → 1-hour cache; only honored by the Anthropic driver,
    ///   which auto-injects the `anthropic-beta: extended-cache-ttl-2025-04-11`
    ///   header. Other values are treated as 5m.
    ///
    /// Ignored by drivers that don't implement `cache_control` markers.
    pub cache_ttl: Option<&'static str>,
    /// Breakpoint strategy when [`Self::prompt_caching`] is enabled
    /// (#4970).
    ///
    /// - `None` → driver picks its built-in default
    ///   (Anthropic: `system_and_3`).
    /// - `Some(PromptCacheStrategy::Disabled)` → no markers emitted
    ///   even if `prompt_caching = true` (lets callers force-off the
    ///   strategy without flipping the master switch).
    /// - `Some(PromptCacheStrategy::SystemOnly)` → only the
    ///   system-block marker is emitted; tools and message tail are
    ///   not stamped.
    /// - `Some(PromptCacheStrategy::SystemAndN(n))` → system +
    ///   tools-last + N trailing-message markers, clipped to the
    ///   provider's breakpoint cap (4 on Anthropic).
    ///
    /// Ignored by drivers that don't implement `cache_control`
    /// breakpoints (OpenAI, DeepSeek, Gemini, Ollama, etc.). When
    /// `prompt_caching` is `false` the strategy is ignored
    /// unconditionally.
    pub prompt_cache_strategy: Option<PromptCacheStrategy>,
    /// Desired response format (structured output).
    ///
    /// When set, instructs the LLM to return output in the specified format.
    /// `None` preserves the default free-form text behaviour.
    pub response_format: Option<ResponseFormat>,
    /// Per-request timeout override (seconds).  When set, the CLI driver uses
    /// this instead of the global `message_timeout_secs`.  Allows the agent
    /// loop to grant longer timeouts for requests that involve browser tools.
    pub timeout_secs: Option<u64>,
    /// Provider-specific extension parameters merged directly into the
    /// top-level API request body.
    ///
    /// When keys conflict with standard parameters (temperature, max_tokens, etc.),
    /// values from `extra_body` take precedence (last-wins in JSON serialization).
    ///
    /// `BTreeMap` (not `HashMap`) so the merged key order is deterministic
    /// across processes — this map is flattened into the LLM wire request, and
    /// unstable key order silently invalidates provider prompt caches (#3298).
    pub extra_body: Option<BTreeMap<String, serde_json::Value>>,
    /// Caller agent identity.
    ///
    /// When a CLI driver re-exposes LibreFang tools to the model through an
    /// MCP bridge (e.g. `claude-code`'s `--mcp-config`), the bridge has no
    /// implicit way to know which agent spawned the CLI. This field carries
    /// the owning agent's ID so the driver can forward it (as an HTTP
    /// header on the bridge connection) and the bridge can resolve the
    /// agent's workspace, tool allowlist, and skill allowlist from the
    /// registry. `None` for out-of-band callers (compaction, routing
    /// probes, tests) that have no agent identity to propagate.
    ///
    /// Drivers that talk to OpenAI-compatible HTTP endpoints additionally
    /// surface this value on the wire as `x-librefang-agent-id`, so any
    /// observability sidecar in front of the upstream provider can attach
    /// the value to its own log records without parsing the request body.
    pub agent_id: Option<String>,
    /// Caller session identity.
    ///
    /// Identifies the conversation/session the request belongs to. Combined
    /// with [`Self::agent_id`] this gives a stable correlation key for
    /// downstream tracing and observability. Drivers that talk to
    /// OpenAI-compatible HTTP endpoints surface this on the wire as
    /// `x-librefang-session-id`. `None` for out-of-band callers that have
    /// no session identity to propagate.
    pub session_id: Option<String>,
    /// Caller step identity.
    ///
    /// Identifies the iteration / turn within a session that produced this
    /// request. Useful when a single session issues multiple sequential
    /// LLM calls (e.g. tool-use loops), since `agent_id` + `session_id`
    /// alone collapse all of them onto a single correlation key. Drivers
    /// that talk to OpenAI-compatible HTTP endpoints surface this on the
    /// wire as `x-librefang-step-id`. `None` for callers that don't
    /// distinguish between steps.
    pub step_id: Option<String>,
    /// Inbound peer identity for the turn that triggered this LLM call.
    ///
    /// Identifies the user / contact whose message the agent is currently responding to (a WhatsApp / Telegram JID, an email address, …).
    /// Drivers that spawn a subprocess and re-expose LibreFang's tool surface through an MCP bridge (notably `claude-code`) forward it as `x-librefang-current-peer-jid` so the bridge endpoint can rehydrate `ToolExecContext::sender_id` — which `channel_send` uses (as the DM fallback) to reject cross-chat recipient mismatches on the same channel (#6117).
    /// `None` for out-of-band callers (cron, automation triggers, compaction, routing probes) with no inbound peer scope.
    pub sender_user_id: Option<String>,
    /// Inbound channel for the turn that triggered this LLM call.
    ///
    /// Paired with [`Self::sender_user_id`]: the channel name (`"whatsapp"`, `"telegram"`, `"email"`, …) the peer reached the agent through.
    /// Forwarded by subprocess drivers as `x-librefang-current-channel` so the `channel_send` guard scopes the cross-chat check to the **same** channel — a different-channel dispatch stays allowed; only intra-channel re-targeting is the cross-chat-leak pattern.
    /// `None` out-of-band.
    pub sender_channel: Option<String>,
    /// Platform conversation id (Telegram chat_id, WhatsApp group jid, …) the inbound turn arrived on.
    ///
    /// Distinct from [`Self::sender_user_id`] for **group chats** — there the chat id is the conversation while `sender_user_id` is the individual speaker; they coincide in DMs.
    /// Forwarded as `x-librefang-current-chat-id` so the bridge can rehydrate `ToolExecContext::chat_id`; the cross-chat guard compares the outbound `recipient` against this value (with `sender_user_id` as DM fallback) so legitimate group replies pass.
    /// `None` out-of-band.
    pub sender_chat_id: Option<String>,
    /// Bot account / tenant the inbound turn arrived on (the adapter config name, e.g. a WhatsApp bot registration id).
    ///
    /// Forwarded by subprocess drivers as `x-librefang-current-account-id` so the bridge can rehydrate the account scope and the `channel_send` cross-account (cross-tenant) guard can reject an explicit `account_id` that differs from the turn's account on the same channel (#6443) — parity with the in-process agent loop, which threads the same value through `execute_tool_with_sender_account`.
    /// `None` out-of-band (cron, triggers, compaction, routing probes) and on single-tenant deployments; the guard no-ops on `None`.
    pub sender_account_id: Option<String>,
    /// How the OpenAI-compat driver should handle `reasoning_content` on
    /// historical assistant turns for this request's model.
    ///
    /// Sourced from the model catalog (`ModelCatalogEntry.reasoning_echo_policy`)
    /// at request-construction time. When the field is left at its default
    /// ([`ReasoningEchoPolicy::None`]) the OpenAI driver falls back to
    /// substring-based detection — see librefang/librefang#4842 for the
    /// migration plan.
    ///
    /// Drivers that don't speak the OpenAI-compatible chat-completions wire
    /// format (Anthropic, Gemini, etc.) ignore this field.
    pub reasoning_echo_policy: librefang_types::model_catalog::ReasoningEchoPolicy,
    /// The reasoning-effort tokens this request's model accepts, verbatim
    /// (#8591), from the catalog entry plus any operator override via
    /// [`crate::kernel_handle::CatalogQuery::reasoning_policy_for`].
    ///
    /// The OpenAI-compatible driver applies the policy's coercion here (a
    /// token outside the set is mapped to the nearest supported rung so a
    /// direct `CompletionRequest` builder cannot send one) and uses
    /// `is_declared()` to decide between the pre-#8591 spelling and the
    /// verbatim/enum path. Other families read the policy too — Anthropic's
    /// adaptive wire refuses an undeclared rung it cannot vouch for.
    pub reasoning_policy: librefang_types::config::ReasoningEffortPolicy,
}

/// A response from an LLM completion.
#[derive(Debug, Clone)]
pub struct CompletionResponse {
    /// The content blocks in the response.
    pub content: Vec<ContentBlock>,
    /// Why the model stopped generating.
    pub stop_reason: StopReason,
    /// Tool calls extracted from the response.
    pub tool_calls: Vec<ToolCall>,
    /// Token usage statistics.
    pub usage: TokenUsage,
    /// The provider slot that actually served the request.
    ///
    /// Populated by fallback wrappers ([`crate::LlmDriver`]
    /// implementations that try multiple providers in sequence —
    /// e.g. `FallbackChain`, `BudgetGatedDriver`) so that the billing
    /// layer can attribute spend to the slot that *did* the work, not
    /// the slot the caller nominated. `None` for direct driver calls
    /// — billing falls back to the original nominator. Always `None`
    /// on inner leaf drivers; populated by the outermost chain
    /// wrapper. See librefang/librefang#4807 review nit 10.
    pub actual_provider: Option<String>,
    /// The model the provider actually used, when it differs from the
    /// requested model id.
    ///
    /// Most drivers honour the requested model verbatim and leave this
    /// `None`, so billing records the nominated model. Some drivers delegate
    /// model selection to an external process that resolves its own model —
    /// e.g. the `codex-cli` driver, where the CLI may run a different model
    /// than the one requested (librefang/librefang#6134). Those drivers set
    /// this to the model the call actually ran, and the kernel's
    /// `UsageRecord` construction honours it so metering reflects reality
    /// rather than the nominated id. `None` means "use the requested model".
    pub actual_model: Option<String>,
    /// True when the driver *synthesized* the response's text from a
    /// thinking/reasoning-only response (no native text, no tool calls) —
    /// see the synthesis sites in the OpenAI-compatible driver (#8556).
    ///
    /// The agent loop treats such text as terminal: it must not be
    /// re-promoted into tool calls by text recovery, and it must not be
    /// nudged into a retry. A synthesized summary is a best-effort answer,
    /// not an action to resume, so forcing it through the tool-call path
    /// only keeps the turn alive. `false` for every driver that did not
    /// synthesize.
    pub text_synthesized_from_thinking: bool,
}

impl CompletionResponse {
    /// Extract text content from the response.
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                ContentBlock::Thinking { .. } => None,
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }
}

/// Phase name emitted via `StreamEvent::PhaseChange` to signal that the final
/// LLM text for the turn has been streamed and the agent loop is about to
/// enter post-processing (session save, proactive memory). Consumers use
/// this to unblock user input before the full response payload is ready.
pub const PHASE_RESPONSE_COMPLETE: &str = "response_complete";

/// Events emitted during streaming LLM completion.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum StreamEvent {
    /// Incremental text content.
    TextDelta { text: String },
    /// A tool use block has started.
    ToolUseStart { id: String, name: String },
    /// Incremental JSON input for an in-progress tool use.
    ToolInputDelta { text: String },
    /// A tool use block is complete with parsed input.
    ToolUseEnd {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    /// Incremental thinking/reasoning text.
    ThinkingDelta { text: String },
    /// The entire response is complete.
    ContentComplete {
        stop_reason: StopReason,
        usage: TokenUsage,
    },
    /// Agent lifecycle phase change (for UX indicators).
    PhaseChange {
        phase: String,
        detail: Option<String>,
    },
    /// Tool execution completed with result (emitted by agent loop, not LLM driver).
    ToolExecutionResult {
        name: String,
        result_preview: String,
        is_error: bool,
    },
    /// The turn was not started because the conversation is busy: it is
    /// waiting in the durable turn queue under this admission id. Emitted by
    /// the kernel (not LLM drivers) instead of running a second concurrent
    /// turn on the same session.
    Queued { admission_id: String },
    /// §A — Owner-side private notice produced by the `notify_owner` tool
    /// during a streaming turn. Emitted by the agent loop (not LLM drivers).
    /// Channel-bridge consumers route this to the owner's DM (e.g. WhatsApp
    /// gateway → OWNER_JID) instead of the source chat.
    OwnerNotice { text: String },
}

/// High-level grouping of LLM providers that share wire format and
/// policy-relevant behaviour (prompt-cache semantics, tool-schema style,
/// thinking-block handling, …).
///
/// This is intentionally coarser than `provider`/`api_format` — it exists so
/// that future cross-cutting policy code can be hung off a single dimension
/// without re-implementing the same logic per concrete driver. No policy
/// logic is attached to the variants in this PR; consumers should treat the
/// enum as opaque metadata until follow-up work introduces family-aware
/// hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LlmFamily {
    /// Anthropic Claude family (direct API, Anthropic-compatible providers,
    /// Claude Code CLI).
    Anthropic,
    /// OpenAI Chat Completions wire format (OpenAI, Azure OpenAI, Groq,
    /// OpenRouter, DeepInfra, Together, Cerebras, …).
    OpenAi,
    /// Google Gemini family (Gemini API, Vertex AI Gemini, Gemini CLI).
    Google,
    /// Locally-hosted runtimes accessed via their own native protocol
    /// (Ollama, LM Studio, vLLM, sglang, llama.cpp). Drivers that proxy
    /// local servers via the OpenAI-compatible shim still report `OpenAi`.
    Local,
    /// Anything that does not fit the above (Cohere v2, Aider, custom
    /// CLIs, etc.). Default for drivers that have not opted into a family.
    Other,
}

impl std::fmt::Display for LlmFamily {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LlmFamily::Anthropic => write!(f, "anthropic"),
            LlmFamily::OpenAi => write!(f, "open_ai"),
            LlmFamily::Google => write!(f, "google"),
            LlmFamily::Local => write!(f, "local"),
            LlmFamily::Other => write!(f, "other"),
        }
    }
}

/// Trait for LLM drivers.
#[async_trait]
pub trait LlmDriver: Send + Sync {
    /// Send a completion request and get a response.
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse, LlmError>;

    /// Stream a completion request, sending incremental events to the channel.
    /// Returns the full response when complete. Default wraps `complete()`.
    ///
    /// #3543: propagate `tx.send` errors. When the receiver is dropped (client
    /// disconnect, abort, etc.) we treat it as cancellation and return an
    /// error so the caller stops driving more work.
    async fn stream(
        &self,
        request: CompletionRequest,
        tx: tokio::sync::mpsc::Sender<StreamEvent>,
    ) -> Result<CompletionResponse, LlmError> {
        let response = self.complete(request).await?;
        let text = response.text();
        if !text.is_empty() {
            tx.send(StreamEvent::TextDelta { text })
                .await
                .map_err(|_| LlmError::Http("stream receiver dropped".to_string()))?;
        }
        tx.send(StreamEvent::ContentComplete {
            stop_reason: response.stop_reason,
            usage: response.usage,
        })
        .await
        .map_err(|_| LlmError::Http("stream receiver dropped".to_string()))?;
        Ok(response)
    }

    /// Whether this driver has a working provider configuration.
    /// Returns false only for StubDriver; all real drivers return true.
    fn is_configured(&self) -> bool {
        true
    }

    /// The high-level family this driver belongs to.
    ///
    /// Defaults to [`LlmFamily::Other`] so that out-of-tree drivers continue
    /// to compile without modification. Concrete in-tree drivers override
    /// this to enable future family-level shared policy (prompt-cache
    /// replay, tool-schema normalisation, …) without per-driver duplication.
    fn family(&self) -> LlmFamily {
        LlmFamily::Other
    }

    /// Whether this driver delegates to an external *coding-agent* CLI that
    /// resolves and runs its own model — Claude Code, Codex, Gemini CLI, Qwen
    /// Code, CodeWhale, … — rather than calling a raw provider API with a
    /// caller-nominated model.
    ///
    /// This axis is orthogonal to [`LlmFamily`] (which groups by wire format):
    /// the `claude-code` CLI and the Anthropic HTTP API are both
    /// [`LlmFamily::Anthropic`], yet only the former is a coding agent.
    /// Likewise `codex-cli` and the OpenAI API are both [`LlmFamily::OpenAi`].
    ///
    /// Coding agents own model selection — the spawned CLI may resolve a model
    /// that differs from the requested id (codex picks from its own config,
    /// CodeWhale's `/model auto` re-picks per turn) — so they are the drivers
    /// that can meaningfully populate [`CompletionResponse::actual_model`]. Raw
    /// providers honour the requested model verbatim and leave it `None`.
    ///
    /// Defaults to `false` so every existing HTTP provider and out-of-tree
    /// driver keeps compiling unchanged; the in-tree CLI drivers override it.
    fn is_coding_agent(&self) -> bool {
        false
    }
}

/// Configuration for creating an LLM driver.
#[derive(Clone, Serialize, Deserialize)]
pub struct DriverConfig {
    /// Provider name.
    pub provider: String,
    /// API key.
    ///
    /// SECURITY: `#[serde(skip_serializing)]` so `serde_json::to_*` /
    /// `toml::to_*` of a `DriverConfig` never emits the key in cleartext
    /// (cache dump, diagnostic snapshot, `mcp_config.json`, cross-process
    /// trace, etc.). `Deserialize` is unaffected — config files still
    /// populate this field on load. Pairs with the hand-written `Debug`
    /// below which redacts the same field for log output.
    #[serde(skip_serializing)]
    pub api_key: Option<String>,
    /// Base URL override.
    pub base_url: Option<String>,
    /// Provider-specific Vertex AI settings from `KernelConfig.vertex_ai`.
    #[serde(default)]
    pub vertex_ai: VertexAiConfig,
    /// Provider-specific Azure OpenAI settings from `KernelConfig.azure_openai`.
    #[serde(default)]
    pub azure_openai: AzureOpenAiConfig,
    /// Skip interactive permission prompts (Claude Code provider only).
    ///
    /// When `true`, adds `--dangerously-skip-permissions` to the spawned
    /// `claude` CLI.  Defaults to `true` because LibreFang runs as a daemon
    /// with no interactive terminal, so permission prompts would block
    /// indefinitely.  LibreFang's own capability / RBAC layer already
    /// restricts what agents can do, making this safe.
    #[serde(default = "default_skip_permissions")]
    pub skip_permissions: bool,
    /// Message timeout in seconds for CLI-based providers (e.g. Claude Code).
    /// Inactivity-based: the process is killed after this many seconds of
    /// silence on stdout, not wall-clock time.
    #[serde(default = "default_message_timeout_secs")]
    pub message_timeout_secs: u64,
    /// Optional MCP bridge configuration (Claude Code provider only).
    ///
    /// When set, the driver writes a temp `mcp_config.json` and passes
    /// `--mcp-config` to the spawned Claude CLI so the subprocess discovers
    /// LibreFang tools via the daemon's `/mcp` endpoint. See issue #2314.
    ///
    /// Not serialized: set only by the kernel when constructing drivers.
    #[serde(skip)]
    pub mcp_bridge: Option<McpBridgeConfig>,
    /// Per-provider proxy URL override.
    /// When set, the driver uses this proxy instead of the global proxy config.
    ///
    /// SECURITY: `#[serde(skip_serializing)]` because authenticated-proxy
    /// URLs commonly carry `user:pass@host` — same leak vector as `api_key`
    /// above. `Deserialize` is preserved so config-file load still works.
    #[serde(default, skip_serializing)]
    pub proxy_url: Option<String>,
    /// Per-provider HTTP request timeout in seconds.
    ///
    /// When set, this overrides the HTTP client's default read timeout for LLM
    /// API requests. Useful for providers known to be slower (e.g. local models,
    /// long-context workloads). CLI-based providers use `message_timeout_secs`
    /// instead; this field only applies to HTTP API drivers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout_secs: Option<u64>,
    /// Emit `x-librefang-{agent,session,step}-id` trace headers on outbound
    /// LLM requests. Mirrors `KernelConfig.telemetry.emit_caller_trace_headers`;
    /// the kernel populates this field per-driver. Default `true`.
    ///
    /// Operators with strict zero-egress policies (regulated tenants, EU
    /// healthcare) can flip the toml-side flag to `false` to suppress all
    /// three headers wire-side regardless of whether `CompletionRequest`'s
    /// caller-id fields are populated. Currently only honoured by the
    /// OpenAI-compatible driver; other drivers do not emit these headers
    /// today and so are unaffected by this flag.
    #[serde(default = "default_emit_caller_trace_headers")]
    pub emit_caller_trace_headers: bool,
    /// Maximum number of in-driver retries for a single LLM API call.
    ///
    /// Each HTTP-API driver runs an internal retry loop that re-issues the
    /// request on retryable failures — server-side throttling (429 / 529 /
    /// 503), transient overloads, and (since #10) transport-layer errors such
    /// as connection-refused / TLS / read-timeout that fail before the
    /// provider ever responds. `max_retries` is the count of *re-attempts*
    /// after the first try, so the request is issued at most
    /// `max_retries + 1` times.
    ///
    /// Default is `3` (four total attempts), preserving the value previously
    /// hard-coded in every driver. Set to `0` to disable in-driver retries
    /// and rely solely on the outer `FallbackChain` for recovery. CLI-based
    /// providers (Claude Code, Gemini CLI, …) do not run this loop and ignore
    /// the field.
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
}

/// Configuration for bridging LibreFang tools into a CLI-based driver via MCP.
///
/// Kept in the base crate so `DriverConfig` can carry it without a circular
/// dependency on `librefang-llm-drivers`. The driver crate re-exports this
/// type under its own `claude_code` module for convenience.
#[derive(Debug, Clone, Default)]
pub struct McpBridgeConfig {
    /// Daemon base URL (e.g. `http://127.0.0.1:4545`). The MCP endpoint lives
    /// at `{base_url}/mcp`.
    pub base_url: String,
    /// Optional API key for the `X-API-Key` header. Empty disables the header
    /// (matches daemon "no auth configured" mode).
    pub api_key: Option<String>,
}

impl Default for DriverConfig {
    fn default() -> Self {
        Self {
            provider: String::new(),
            api_key: None,
            base_url: None,
            vertex_ai: VertexAiConfig::default(),
            azure_openai: AzureOpenAiConfig::default(),
            skip_permissions: default_skip_permissions(),
            message_timeout_secs: default_message_timeout_secs(),
            mcp_bridge: None,
            proxy_url: None,
            request_timeout_secs: None,
            emit_caller_trace_headers: default_emit_caller_trace_headers(),
            max_retries: default_max_retries(),
        }
    }
}

fn default_skip_permissions() -> bool {
    true
}

fn default_max_retries() -> u32 {
    3
}

fn default_message_timeout_secs() -> u64 {
    300
}

fn default_emit_caller_trace_headers() -> bool {
    true
}

/// SECURITY: Custom Debug impl redacts the API key.
impl std::fmt::Debug for DriverConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DriverConfig")
            .field("provider", &self.provider)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("base_url", &self.base_url)
            .field("vertex_ai.project_id", &self.vertex_ai.project_id)
            .field("vertex_ai.region", &self.vertex_ai.region)
            .field(
                "vertex_ai.credentials_path",
                &self
                    .vertex_ai
                    .credentials_path
                    .as_ref()
                    .map(|_| "<redacted>"),
            )
            .field("azure_openai.endpoint", &self.azure_openai.endpoint)
            .field("azure_openai.deployment", &self.azure_openai.deployment)
            .field("azure_openai.api_version", &self.azure_openai.api_version)
            .field("skip_permissions", &self.skip_permissions)
            .field("message_timeout_secs", &self.message_timeout_secs)
            .field("mcp_bridge", &self.mcp_bridge.as_ref().map(|b| &b.base_url))
            .field("proxy_url", &self.proxy_url.as_ref().map(|_| "<redacted>"))
            .field("request_timeout_secs", &self.request_timeout_secs)
            .field("emit_caller_trace_headers", &self.emit_caller_trace_headers)
            .field("max_retries", &self.max_retries)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // #3552: `LlmError::TimedOut.partial_text` is `Option<Arc<str>>` so that
    // cloning the variant (or the whole error) is an O(1) refcount bump.
    // Display still interpolates `partial_text_len` only — the body is opaque
    // to most consumers — and pattern-matching the variant must keep working
    // for the CLI-driver callers that DO want to forward the partial.
    #[test]
    fn test_timed_out_partial_text_is_arc_shared_and_display_unchanged() {
        let body: Arc<str> = Arc::from("hello world partial output");
        let err = LlmError::TimedOut {
            inactivity_secs: 30,
            partial_text: Some(Arc::clone(&body)),
            partial_text_len: body.len(),
            last_activity: "tool_use".to_string(),
        };

        // Display references only `inactivity_secs`, `last_activity`, and
        // `partial_text_len` — the body is intentionally not interpolated.
        assert_eq!(
            err.to_string(),
            format!(
                "Timed out after 30s of inactivity (last: tool_use, {} chars partial output)",
                body.len()
            )
        );

        // Pattern-match still exposes the partial for CLI callers that want it.
        match &err {
            LlmError::TimedOut { partial_text, .. } => {
                assert_eq!(partial_text.as_deref(), Some(body.as_ref()));
            }
            other => panic!("expected TimedOut, got {other:?}"),
        }

        // The `None` shape is also valid for callers that don't have a partial.
        let empty = LlmError::TimedOut {
            inactivity_secs: 5,
            partial_text: None,
            partial_text_len: 0,
            last_activity: "init".to_string(),
        };
        assert_eq!(
            empty.to_string(),
            "Timed out after 5s of inactivity (last: init, 0 chars partial output)"
        );

        // Failover classification is unaffected by the field-shape change.
        assert_eq!(err.failover_reason(), FailoverReason::Timeout);
        assert_eq!(empty.failover_reason(), FailoverReason::Timeout);
    }

    // Review nit 7: `AllProvidersExhausted` must classify as the
    // dedicated terminal reason `ChainExhausted`, not the generic
    // `Unknown` that means "could not classify".
    #[test]
    fn all_providers_exhausted_classifies_as_chain_exhausted() {
        use crate::llm_errors::FailoverReason;

        let err = LlmError::AllProvidersExhausted {
            details: vec![],
            cause: None,
        };
        assert_eq!(err.failover_reason(), FailoverReason::ChainExhausted);
    }

    // #4807 / #3745 — `AllProvidersExhausted` MUST preserve the
    // upstream provider error via `Error::source()`. The trait crate's
    // own `AGENTS.md` rule is that no variant introduced for fallback
    // accounting may drop the source chain — this test pins that
    // contract so future field-shape edits can't silently regress it.
    #[test]
    fn all_providers_exhausted_preserves_source_chain() {
        let inner = LlmError::Api {
            status: 402,
            message: "credit exhausted".to_string(),
            code: None,
        };
        let inner_display = inner.to_string();

        let err = LlmError::AllProvidersExhausted {
            details: vec![crate::ProviderExhaustionDetail {
                provider_id: "p1".to_string(),
                reason: crate::exhaustion::ExhaustionReason::QuotaExceeded,
            }],
            cause: Some(Box::new(inner)),
        };

        // Walking `Error::source` lands on (a non-None) error whose
        // Display matches the wrapped upstream variant.
        let src = std::error::Error::source(&err)
            .expect("AllProvidersExhausted with a cause must expose source()");
        assert_eq!(src.to_string(), inner_display);
        // And the `None`-cause shape (every slot pre-skipped) must NOT
        // fabricate a synthetic source — `source()` returns None.
        let empty = LlmError::AllProvidersExhausted {
            details: vec![],
            cause: None,
        };
        assert!(std::error::Error::source(&empty).is_none());
    }

    #[test]
    fn test_completion_response_text() {
        let response = CompletionResponse {
            text_synthesized_from_thinking: false,
            content: vec![
                ContentBlock::Text {
                    text: "Hello ".to_string(),
                    provider_metadata: None,
                },
                ContentBlock::Text {
                    text: "world!".to_string(),
                    provider_metadata: None,
                },
            ],
            stop_reason: StopReason::EndTurn,
            tool_calls: vec![],
            usage: TokenUsage::default(),
            actual_provider: None,
            actual_model: None,
        };
        assert_eq!(response.text(), "Hello world!");
    }

    #[test]
    fn test_stream_event_clone() {
        let event = StreamEvent::TextDelta {
            text: "hello".to_string(),
        };
        let cloned = event.clone();
        assert!(matches!(cloned, StreamEvent::TextDelta { text } if text == "hello"));
    }

    #[test]
    fn test_stream_event_variants() {
        let events: Vec<StreamEvent> = vec![
            StreamEvent::TextDelta {
                text: "hi".to_string(),
            },
            StreamEvent::ToolUseStart {
                id: "t1".to_string(),
                name: "web_search".to_string(),
            },
            StreamEvent::ToolInputDelta {
                text: "{\"q".to_string(),
            },
            StreamEvent::ToolUseEnd {
                id: "t1".to_string(),
                name: "web_search".to_string(),
                input: serde_json::json!({"query": "rust"}),
            },
            StreamEvent::ContentComplete {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..Default::default()
                },
            },
        ];
        assert_eq!(events.len(), 5);
    }

    #[test]
    fn test_llm_family_serializes_to_snake_case() {
        assert_eq!(
            serde_json::to_string(&LlmFamily::Anthropic).unwrap(),
            "\"anthropic\""
        );
        assert_eq!(
            serde_json::to_string(&LlmFamily::OpenAi).unwrap(),
            "\"open_ai\""
        );
        assert_eq!(
            serde_json::to_string(&LlmFamily::Google).unwrap(),
            "\"google\""
        );
        assert_eq!(
            serde_json::to_string(&LlmFamily::Local).unwrap(),
            "\"local\""
        );
        assert_eq!(
            serde_json::to_string(&LlmFamily::Other).unwrap(),
            "\"other\""
        );
    }

    #[test]
    fn test_llm_family_deserializes_from_snake_case() {
        assert_eq!(
            serde_json::from_str::<LlmFamily>("\"anthropic\"").unwrap(),
            LlmFamily::Anthropic
        );
        assert_eq!(
            serde_json::from_str::<LlmFamily>("\"open_ai\"").unwrap(),
            LlmFamily::OpenAi
        );
        assert_eq!(
            serde_json::from_str::<LlmFamily>("\"google\"").unwrap(),
            LlmFamily::Google
        );
        assert_eq!(
            serde_json::from_str::<LlmFamily>("\"local\"").unwrap(),
            LlmFamily::Local
        );
        assert_eq!(
            serde_json::from_str::<LlmFamily>("\"other\"").unwrap(),
            LlmFamily::Other
        );
    }

    #[test]
    fn test_llm_family_display_matches_serde() {
        assert_eq!(LlmFamily::Anthropic.to_string(), "anthropic");
        assert_eq!(LlmFamily::OpenAi.to_string(), "open_ai");
        assert_eq!(LlmFamily::Google.to_string(), "google");
        assert_eq!(LlmFamily::Local.to_string(), "local");
        assert_eq!(LlmFamily::Other.to_string(), "other");
    }

    #[test]
    fn test_llm_driver_family_default_is_other() {
        struct BareDriver;

        #[async_trait]
        impl LlmDriver for BareDriver {
            async fn complete(
                &self,
                _request: CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                unreachable!("test does not call complete")
            }
        }

        assert_eq!(BareDriver.family(), LlmFamily::Other);
    }

    #[test]
    fn test_llm_driver_is_coding_agent_default_is_false() {
        struct BareDriver;

        #[async_trait]
        impl LlmDriver for BareDriver {
            async fn complete(
                &self,
                _request: CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                unreachable!("test does not call complete")
            }
        }

        // Raw providers / out-of-tree drivers are not coding agents by default.
        assert!(!BareDriver.is_coding_agent());
    }

    #[tokio::test]
    async fn test_default_stream_sends_events() {
        use tokio::sync::mpsc;

        struct FakeDriver;

        #[async_trait]
        impl LlmDriver for FakeDriver {
            async fn complete(
                &self,
                _request: CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                Ok(CompletionResponse {
                    text_synthesized_from_thinking: false,
                    content: vec![ContentBlock::Text {
                        text: "Hello!".to_string(),
                        provider_metadata: None,
                    }],
                    stop_reason: StopReason::EndTurn,
                    tool_calls: vec![],
                    usage: TokenUsage {
                        input_tokens: 5,
                        output_tokens: 3,
                        ..Default::default()
                    },
                    actual_provider: None,
                    actual_model: None,
                })
            }
        }

        let driver = FakeDriver;
        let (tx, mut rx) = mpsc::channel(16);
        let request = CompletionRequest {
            model: "test".to_string(),
            messages: std::sync::Arc::new(vec![]),
            tools: std::sync::Arc::new(vec![]),
            max_tokens: 100,
            temperature: 0.0,
            system: None,
            thinking: None,
            prompt_caching: false,
            cache_ttl: None,
            prompt_cache_strategy: None,
            response_format: None,
            timeout_secs: None,
            extra_body: None,
            agent_id: None,
            session_id: None,
            step_id: None,
            reasoning_echo_policy: librefang_types::model_catalog::ReasoningEchoPolicy::default(),

            ..Default::default()
        };

        let response = driver.stream(request, tx).await.unwrap();
        assert_eq!(response.text(), "Hello!");

        // Should receive TextDelta then ContentComplete
        let ev1 = rx.recv().await.unwrap();
        assert!(matches!(ev1, StreamEvent::TextDelta { text } if text == "Hello!"));

        let ev2 = rx.recv().await.unwrap();
        assert!(matches!(
            ev2,
            StreamEvent::ContentComplete {
                stop_reason: StopReason::EndTurn,
                ..
            }
        ));
    }

    // #3543: dropping the receiver must surface as an error rather than being
    // silently swallowed, otherwise callers keep driving cancelled work.
    #[tokio::test]
    async fn test_default_stream_errors_when_receiver_dropped() {
        use tokio::sync::mpsc;

        struct FakeDriver;

        #[async_trait]
        impl LlmDriver for FakeDriver {
            async fn complete(
                &self,
                _request: CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                Ok(CompletionResponse {
                    text_synthesized_from_thinking: false,
                    content: vec![ContentBlock::Text {
                        text: "hi".to_string(),
                        provider_metadata: None,
                    }],
                    stop_reason: StopReason::EndTurn,
                    tool_calls: vec![],
                    usage: TokenUsage::default(),
                    actual_provider: None,
                    actual_model: None,
                })
            }
        }

        let driver = FakeDriver;
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let request = CompletionRequest {
            model: "test".to_string(),
            messages: std::sync::Arc::new(vec![]),
            tools: std::sync::Arc::new(vec![]),
            max_tokens: 1,
            temperature: 0.0,
            system: None,
            thinking: None,
            prompt_caching: false,
            cache_ttl: None,
            prompt_cache_strategy: None,
            response_format: None,
            timeout_secs: None,
            extra_body: None,
            agent_id: None,
            session_id: None,
            step_id: None,
            reasoning_echo_policy: librefang_types::model_catalog::ReasoningEchoPolicy::default(),

            ..Default::default()
        };
        let err = driver.stream(request, tx).await.unwrap_err();
        assert!(
            matches!(err, LlmError::Http(ref m) if m.contains("receiver dropped")),
            "expected receiver-dropped error, got: {err:?}"
        );
    }

    // Regression: `DriverConfig` has hand-written `Debug` that redacts
    // `api_key` and `proxy_url`, but the derived `Serialize` used to emit
    // both fields verbatim. Any `serde_json::to_*` / `toml::to_*` of a
    // `DriverConfig` (cache dump, diagnostic snapshot, `mcp_config.json`,
    // cross-process trace) would land the secret in cleartext. Pin
    // `#[serde(skip_serializing)]` on both fields so the serializer
    // cannot regress to the leaky shape.
    #[test]
    fn driver_config_serialize_omits_api_key_and_proxy_credentials() {
        let sentinel_api_key = "sk-test-DEADBEEF-do-not-leak-1234567890";
        let sentinel_proxy_user = "proxyuser";
        let sentinel_proxy_pass = "proxysecret";
        let proxy_url =
            format!("http://{sentinel_proxy_user}:{sentinel_proxy_pass}@proxy.internal:8080");

        let cfg = DriverConfig {
            provider: "anthropic".to_string(),
            api_key: Some(sentinel_api_key.to_string()),
            base_url: Some("https://api.anthropic.com".to_string()),
            proxy_url: Some(proxy_url.clone()),
            ..DriverConfig::default()
        };

        let json = serde_json::to_string(&cfg).expect("DriverConfig serialize");
        assert!(
            !json.contains(sentinel_api_key),
            "DriverConfig Serialize must not emit api_key cleartext (got: {json})"
        );
        assert!(
            !json.contains(sentinel_proxy_pass),
            "DriverConfig Serialize must not emit proxy_url credentials (got: {json})"
        );
        // Whole proxy URL (which embeds the credentials) must also be absent.
        assert!(
            !json.contains(&proxy_url),
            "DriverConfig Serialize must not emit proxy_url verbatim (got: {json})"
        );
        // Non-secret fields are still present — skip is scoped, not blanket.
        assert!(
            json.contains("\"provider\":\"anthropic\""),
            "non-secret fields must still serialize (got: {json})"
        );

        // `Deserialize` is unaffected by `skip_serializing`: a config file
        // that includes `api_key` / `proxy_url` still loads them into the
        // struct (the kernel populates DriverConfig from on-disk config
        // every boot via this path).
        let raw = format!(
            r#"{{"provider":"anthropic","api_key":"{sentinel_api_key}","proxy_url":"{}","skip_permissions":true,"message_timeout_secs":300,"emit_caller_trace_headers":true}}"#,
            proxy_url.replace('\\', "\\\\")
        );
        let parsed: DriverConfig = serde_json::from_str(&raw)
            .expect("DriverConfig deserialize must still populate secrets");
        assert_eq!(parsed.api_key.as_deref(), Some(sentinel_api_key));
        assert_eq!(parsed.proxy_url.as_deref(), Some(proxy_url.as_str()));
    }

    // #10: `max_retries` is configurable but defaults to 3 so existing
    // behaviour is unchanged. The compiled default, the `Default` impl, and
    // serde's `#[serde(default)]` (field omitted from the config TOML/JSON)
    // must all agree on 3 — a drift here would either silently change retry
    // behaviour or make a config that omits the field deserialize to 0
    // (retries disabled).
    #[test]
    fn driver_config_max_retries_defaults_to_three() {
        assert_eq!(default_max_retries(), 3);
        assert_eq!(DriverConfig::default().max_retries, 3);

        // Field omitted from the payload → serde default applies (3).
        let omitted: DriverConfig = serde_json::from_str(
            r#"{"provider":"openai","skip_permissions":true,"message_timeout_secs":300,"emit_caller_trace_headers":true}"#,
        )
        .expect("DriverConfig with max_retries omitted must deserialize");
        assert_eq!(omitted.max_retries, 3);

        // Explicit value is honoured (incl. 0 = disable in-driver retries).
        let explicit: DriverConfig = serde_json::from_str(
            r#"{"provider":"openai","max_retries":0,"skip_permissions":true,"message_timeout_secs":300,"emit_caller_trace_headers":true}"#,
        )
        .expect("DriverConfig with explicit max_retries must deserialize");
        assert_eq!(explicit.max_retries, 0);
    }
}

pub mod exhaustion;
pub mod llm_errors;
pub use exhaustion::{
    ExhaustionReason, ExhaustionSnapshotRow, ProviderExhaustion, ProviderExhaustionStore,
    DEFAULT_LONG_BACKOFF,
};
pub use llm_errors::FailoverReason;
