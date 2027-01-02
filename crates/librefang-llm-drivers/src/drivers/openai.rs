//! OpenAI-compatible API driver.
//!
//! Works with OpenAI, Ollama, vLLM, and any other OpenAI-compatible endpoint.

use crate::backoff::{standard_retry_delay, tool_use_retry_delay};
use crate::llm_driver::{CompletionRequest, CompletionResponse, LlmDriver, LlmError, StreamEvent};
use crate::rate_limit_tracker::RateLimitSnapshot;
use crate::think_filter::{FilterAction, StreamingThinkFilter};
use async_trait::async_trait;
use futures::StreamExt;
use librefang_types::config::{ReasoningMode, ResponseFormat};
use librefang_types::message::{ContentBlock, MessageContent, Role, StopReason, TokenUsage};
use librefang_types::tool::ToolCall;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use tracing::{debug, warn};
use zeroize::Zeroizing;

/// Upper bound on the number of streamed tool-call slots a single response may allocate.
/// The accumulator is grown densely up to the `index` reported in each SSE delta, and this driver talks to arbitrary user-configured base URLs (Ollama, LiteLLM, custom gateways), so a hostile or buggy endpoint could send an enormous `index` and OOM the daemon.
/// No real response carries anywhere near this many parallel tool calls.
const MAX_STREAMED_TOOL_CALLS: usize = 256;

#[derive(Default)]
struct StreamedToolCall {
    id: String,
    name: String,
    arguments: String,
    start_emitted: bool,
    arguments_emitted: usize,
}

type MoonshotUploadLock = tokio::sync::Mutex<()>;
type MoonshotUploadLocks =
    std::sync::Arc<tokio::sync::Mutex<HashMap<[u8; 32], std::sync::Weak<MoonshotUploadLock>>>>;

/// OpenAI-compatible API driver.
pub struct OpenAIDriver {
    api_key: Zeroizing<String>,
    base_url: String,
    client: reqwest::Client,
    extra_headers: Vec<(String, String)>,
    /// If true, use `api-key` header instead of `Authorization: Bearer`.
    /// Used by Azure OpenAI.
    use_api_key_header: bool,
    /// Optional query string appended to the request URL (e.g., "api-version=2024-02-01").
    /// Used by Azure OpenAI.
    url_query: Option<String>,
    /// Cache of uploaded file IDs for Moonshot/Kimi (hash of bytes → file_id).
    /// Avoids re-uploading the same file across agent loop iterations.
    moonshot_file_cache: std::sync::Arc<tokio::sync::Mutex<HashMap<[u8; 32], String>>>,
    /// Models that answered `reasoning_effort` with a hard 400 from this
    /// endpoint, mapped to when they did (#7769). `build_request` omits the
    /// field for a muted model up front so the same combination never
    /// round-trips a second guaranteed rejection.
    ///
    /// Whether a model can reason and whether the gateway in front of it will
    /// forward the field are different questions, and only the second decides
    /// the outcome — litellm strips the parameter and 400s before the model
    /// ever sees it, and the error names the adapter rather than the model. No
    /// static table answers that, so the driver discovers it: the first
    /// rejection strips the field and retries (see the strip-and-retry branch
    /// in `complete`/`stream`), and the model is recorded here.
    ///
    /// Keyed by model alone because one driver instance is one `base_url`, so
    /// the provider half of the pair is already fixed. Deliberately
    /// per-instance and in-memory — a persisted negative cache would keep
    /// suppressing the field long after a gateway was reconfigured.
    ///
    /// The mute is temporary, not a conviction: entries expire after
    /// [`REASONING_EFFORT_MUTE_TTL`]. A gateway's parameter support is
    /// configuration that operators change — a model was seen to reject the
    /// field under one litellm setup and accept it under the next, and a
    /// permanent mute would keep withholding it forever, with no way to revoke
    /// it short of restarting the daemon. Expiry costs one relearned 400 at
    /// worst, and needs no plumbing from the config surface to the driver.
    reasoning_effort_unsupported: std::sync::Arc<dashmap::DashMap<String, std::time::Instant>>,

    /// How long a model stays muted after rejecting `reasoning_effort`.
    /// See the field above for why a TTL beats a permanent set.
    reasoning_effort_mute_ttl: std::time::Duration,
    /// Per-content single-flight locks for Moonshot uploads.
    /// Weak values avoid retaining one lock forever for every file ever seen.
    moonshot_upload_locks: MoonshotUploadLocks,
    /// Per-provider HTTP request timeout in seconds.
    /// Overrides the HTTP client's default read timeout when set.
    request_timeout_secs: Option<u64>,
    /// Whether to emit the three `x-librefang-{agent,session,step}-id` trace
    /// headers on outbound requests. Mirrors
    /// `KernelConfig.telemetry.emit_caller_trace_headers`; when `false`, no
    /// trace headers are emitted regardless of whether `CompletionRequest`'s
    /// caller-id fields are populated.
    emit_caller_trace_headers: bool,
    /// Max in-driver retries for a single API call (#10). Counts re-attempts
    /// after the first try, so the request is issued at most `max_retries + 1`
    /// times. Sourced from `DriverConfig.max_retries` (default 3).
    max_retries: u32,
    /// Which of the non-OpenAI samplers (`top_k`, `min_p`, `repeat_penalty`) this endpoint reads, and under which names (#8290).
    /// Set from the provider name at construction; the default sends none of them.
    sampler_dialect: LocalSamplerDialect,
}

impl OpenAIDriver {
    /// Create a new OpenAI-compatible driver.
    pub fn new(api_key: String, base_url: String) -> Self {
        Self::with_proxy(api_key, base_url, None)
    }

    /// Create a new OpenAI-compatible driver with an optional per-provider proxy.
    pub fn with_proxy(api_key: String, base_url: String, proxy_url: Option<&str>) -> Self {
        Self::with_proxy_and_timeout(api_key, base_url, proxy_url, None)
    }

    /// Create a new OpenAI-compatible driver with optional proxy and request timeout.
    pub fn with_proxy_and_timeout(
        api_key: String,
        base_url: String,
        proxy_url: Option<&str>,
        request_timeout_secs: Option<u64>,
    ) -> Self {
        let client = match proxy_url {
            Some(url) => librefang_http::proxied_client_with_override(url).unwrap_or_else(|e| {
                tracing::warn!(url, error = %e, "Invalid per-provider proxy URL, using global proxy");
                librefang_http::proxied_client()
            }),
            None => librefang_http::proxied_client(),
        };
        // #3477: self-hosted OpenAI-compat endpoints (Ollama, etc.) often
        // include a trailing slash; concatenating "/chat/completions" then
        // produces "//chat/completions" which most servers 504 on.
        let base_url = base_url.trim_end_matches('/').to_string();
        Self {
            api_key: Zeroizing::new(api_key),
            base_url,
            client,
            extra_headers: Vec::new(),
            use_api_key_header: false,
            url_query: None,
            moonshot_file_cache: Default::default(),
            reasoning_effort_unsupported: Default::default(),
            reasoning_effort_mute_ttl: REASONING_EFFORT_MUTE_TTL,
            moonshot_upload_locks: Default::default(),
            request_timeout_secs,
            emit_caller_trace_headers: true,
            max_retries: 3,
            sampler_dialect: LocalSamplerDialect::default(),
        }
    }

    /// Create a new Azure OpenAI driver.
    ///
    /// Azure OpenAI uses a different URL format and `api-key` header instead of Bearer auth.
    /// URL: `{endpoint}/openai/deployments/{deployment}/chat/completions?api-version={version}`
    pub fn new_azure(
        api_key: String,
        endpoint: String,
        deployment: String,
        api_version: String,
    ) -> Self {
        Self::new_azure_with_proxy(api_key, endpoint, deployment, api_version, None)
    }

    pub fn new_azure_with_proxy(
        api_key: String,
        endpoint: String,
        deployment: String,
        api_version: String,
        proxy_url: Option<&str>,
    ) -> Self {
        let base_url = format!(
            "{}/openai/deployments/{}",
            endpoint.trim_end_matches('/'),
            deployment
        );
        let client = match proxy_url {
            Some(url) => librefang_http::proxied_client_with_override(url).unwrap_or_else(|e| {
                tracing::warn!(url, error = %e, "Invalid per-provider proxy URL, using global proxy");
                librefang_http::proxied_client()
            }),
            None => librefang_http::proxied_client(),
        };
        Self {
            api_key: Zeroizing::new(api_key),
            base_url,
            client,
            extra_headers: Vec::new(),
            use_api_key_header: true,
            url_query: Some(format!("api-version={}", api_version)),
            moonshot_file_cache: Default::default(),
            reasoning_effort_unsupported: Default::default(),
            reasoning_effort_mute_ttl: REASONING_EFFORT_MUTE_TTL,
            moonshot_upload_locks: Default::default(),
            request_timeout_secs: None,
            emit_caller_trace_headers: true,
            max_retries: 3,
            sampler_dialect: LocalSamplerDialect::default(),
        }
    }

    /// Whether `reasoning_effort` is currently withheld for `model` because
    /// this endpoint already rejected it.
    ///
    /// Reads only the one entry (a single `DashMap` shard, no sweep): an entry
    /// older than the mute TTL reads as "not muted" and is refreshed by the
    /// next recorded rejection, so the mute self-heals without a daemon
    /// restart once the operator has reconfigured the gateway — see the field
    /// doc on `reasoning_effort_unsupported`. An expired entry for a model
    /// that is never asked about again just sits there; the map is bounded by
    /// the number of distinct models this endpoint serves.
    fn reasoning_effort_rejected(&self, model: &str) -> bool {
        self.reasoning_effort_unsupported
            .get(model)
            .is_some_and(|at| at.elapsed() < self.reasoning_effort_mute_ttl)
    }

    /// Record that this endpoint rejected `reasoning_effort` for `model`.
    ///
    /// Re-recording an already-muted model restarts its TTL, which is the
    /// intended reading: the rejection was observed again just now.
    fn record_reasoning_effort_rejected(&self, model: &str) {
        self.reasoning_effort_unsupported
            .insert(model.to_string(), std::time::Instant::now());
    }

    /// True if this provider is Moonshot/Kimi and requires reasoning_content on assistant messages with tool_calls.
    fn kimi_needs_reasoning_content(&self, model: &str) -> bool {
        self.is_moonshot() || model.to_lowercase().contains("kimi")
    }

    /// True if the base URL points to Moonshot/Kimi.
    fn is_moonshot(&self) -> bool {
        self.base_url.contains("moonshot")
    }

    /// Which reasoning dialect this endpoint speaks (#7946).
    ///
    /// Decided from `base_url` rather than the model id, because the routing —
    /// not the model — is what determines whether the nested
    /// `reasoning: {"effort": …}` form or top-level `reasoning_effort` is
    /// accepted. `openrouter/deepseek/deepseek-v4-pro` and a direct
    /// `deepseek-v4-pro` are the same model behind two different dialects.
    fn reasoning_wire_family(&self) -> ReasoningWireFamily {
        if self.base_url.to_ascii_lowercase().contains("openrouter") {
            ReasoningWireFamily::OpenRouter
        } else {
            ReasoningWireFamily::Direct
        }
    }

    /// Stable provider tag used by [`crate::shared_rate_guard`].
    ///
    /// Derived from the host of `base_url` so that `api.openai.com`,
    /// `api.groq.com`, `nous-portal.example` each get their own lockout
    /// file. Falls back to `"openai-compat"` when the URL cannot be parsed.
    fn shared_guard_provider(&self) -> &'static str {
        // We map known hosts to short stable strings. Unknown hosts fall
        // back to "openai-compat" — they still get isolated by key-id-hash
        // even when the provider tag collides.
        let url = self.base_url.to_ascii_lowercase();
        if url.contains("openai.com") {
            "openai"
        } else if url.contains("groq.com") {
            "groq"
        } else if url.contains("openrouter") {
            "openrouter"
        } else if url.contains("nous") {
            "nous"
        } else if url.contains("moonshot") {
            "moonshot"
        } else if url.contains("deepseek") {
            "deepseek"
        } else if url.contains("dashscope") {
            "dashscope"
        } else if url.contains("byteplus") {
            "byteplus"
        } else if url.contains("azure") {
            "azure-openai"
        } else {
            "openai-compat"
        }
    }

    /// 16-hex key identifier for [`crate::shared_rate_guard`].
    ///
    /// Keyless drivers (vllm, lmstudio, lemonade and other local servers) all hash the same empty key, so they are identified by their base URL instead.
    /// Otherwise a 429 from one local server would persist a lockout that blocks every other keyless OpenAI-compatible endpoint, in this and every sibling process.
    fn shared_guard_key_id(&self) -> String {
        if self.api_key.is_empty() {
            crate::shared_rate_guard::key_id_hash(&format!("keyless\n{}", self.base_url))
        } else {
            crate::shared_rate_guard::key_id_hash(self.api_key.as_str())
        }
    }

    /// Upload a file to Moonshot's `/v1/files` endpoint and return the file ID.
    async fn upload_file_to_moonshot(
        &self,
        data: &[u8],
        filename: &str,
        mime: &str,
    ) -> Result<String, LlmError> {
        let url = format!("{}/files", self.base_url);
        let part = reqwest::multipart::Part::bytes(data.to_vec())
            .file_name(filename.to_string())
            .mime_str(mime)
            .map_err(|e| LlmError::Http(format!("Invalid MIME type: {e}")))?;
        let form = reqwest::multipart::Form::new()
            .text("purpose", "file-extract")
            .part("file", part);

        let resp = self
            .client
            .post(&url)
            .bearer_auth(self.api_key.as_str())
            .multipart(form)
            .send()
            .await
            .map_err(|e| LlmError::Http(format!("Moonshot file upload failed: {e}")))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| LlmError::Http(format!("Moonshot file upload read error: {e}")))?;

        if !status.is_success() {
            return Err(LlmError::Http(format!(
                "Moonshot file upload returned {status}: {text}"
            )));
        }

        let body: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| LlmError::Http(format!("Moonshot file upload parse error: {e}")))?;

        body["id"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| LlmError::Http(format!("Moonshot file upload: missing 'id' in {body}")))
    }

    /// Return the cached Moonshot file ID or upload it exactly once per content
    /// hash while concurrent callers wait on the same per-hash lock.
    async fn upload_file_to_moonshot_cached(
        &self,
        hash: [u8; 32],
        data: &[u8],
        filename: &str,
        mime: &str,
    ) -> Result<String, LlmError> {
        if let Some(id) = self.moonshot_file_cache.lock().await.get(&hash).cloned() {
            return Ok(id);
        }

        let upload_lock = {
            let mut locks = self.moonshot_upload_locks.lock().await;
            locks.retain(|_, lock| lock.strong_count() > 0);
            if let Some(lock) = locks.get(&hash).and_then(std::sync::Weak::upgrade) {
                lock
            } else {
                let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
                locks.insert(hash, std::sync::Arc::downgrade(&lock));
                lock
            }
        };

        let _upload_guard = upload_lock.lock().await;
        if let Some(id) = self.moonshot_file_cache.lock().await.get(&hash).cloned() {
            return Ok(id);
        }

        let id = self.upload_file_to_moonshot(data, filename, mime).await?;
        debug!(file_id = %id, filename = %filename, "Uploaded file to Moonshot");

        let mut cache = self.moonshot_file_cache.lock().await;
        // The cache is only a deduplication optimization. A full eviction is
        // acceptable: a later miss merely uploads the content again.
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(hash, id.clone());
        Ok(id)
    }

    /// Resolve local `ImageFile` blocks asynchronously before the synchronous
    /// request-shape builder runs. Missing files retain the historical
    /// warn-and-skip behavior.
    async fn preprocess_image_files(&self, request: &mut CompletionRequest) {
        use base64::Engine;

        let messages = std::sync::Arc::make_mut(&mut request.messages);
        for message in messages {
            let MessageContent::Blocks(blocks) = &mut message.content else {
                continue;
            };
            let mut index = 0;
            while index < blocks.len() {
                let ContentBlock::ImageFile { media_type, path } = &blocks[index] else {
                    index += 1;
                    continue;
                };
                let media_type = media_type.clone();
                let path = path.clone();
                match tokio::fs::read(&path).await {
                    Ok(bytes) => {
                        blocks[index] = ContentBlock::Image {
                            media_type,
                            data: base64::engine::general_purpose::STANDARD.encode(bytes),
                        };
                        index += 1;
                    }
                    Err(error) => {
                        warn!(path = %path, %error, "ImageFile missing, skipping");
                        blocks.remove(index);
                    }
                }
            }
        }
    }

    /// Pre-process a CompletionRequest for Moonshot: upload non-image files and
    /// replace eligible ContentBlock::Image/ImageFile with a text marker that
    /// `build_request()` converts to `OaiContentPart::File`.
    ///
    /// Blocks whose `media_type` starts with `"image/"` are skipped entirely —
    /// `build_request` serialises them as `OaiContentPart::ImageUrl` (data: URL
    /// base64) and Moonshot's vision-capable chat-completions endpoint handles
    /// the visual content directly. Non-image MIME types (PDF, DOCX, text/*)
    /// still go through the file-upload OCR path.
    async fn preprocess_moonshot_files(
        &self,
        request: &mut CompletionRequest,
    ) -> Result<(), LlmError> {
        use base64::Engine;
        use sha2::{Digest, Sha256};

        // `request.messages` is `Arc<Vec<Message>>` (#3766). Get an exclusive
        // `&mut Vec<Message>` via `Arc::make_mut` — when the refcount is 1
        // (the common case: fresh `CompletionRequest` for this call) this is
        // O(1); on a shared Arc it clones once, which is unavoidable since
        // we must mutate. Without this, `for msg in &mut request.messages`
        // doesn't compile because `Arc<Vec<_>>` only derefs to `&Vec<_>`.
        let messages = std::sync::Arc::make_mut(&mut request.messages);
        for msg in messages.iter_mut() {
            let blocks = match &mut msg.content {
                MessageContent::Blocks(b) => b,
                _ => continue,
            };

            let mut i = 0;
            while i < blocks.len() {
                let (bytes, mime, filename) = match &blocks[i] {
                    // Image / ImageFile blocks whose mime starts with
                    // "image/" are visual content (photos, screenshots).
                    // Moonshot's file-upload API does OCR / text extraction
                    // and rejects raw photos with
                    // `text extract error: 没有解析出内容`. Skip the upload
                    // path entirely; `build_request` serialises these as
                    // `OaiContentPart::ImageUrl` (data: URL base64) and
                    // Moonshot's vision-capable chat-completions endpoint
                    // handles them directly. Non-image MIMEs (PDF, text/*)
                    // that landed in an Image block via a misclassified
                    // upload still fall through to the file API.
                    ContentBlock::Image { media_type, data }
                        if media_type.starts_with("image/") =>
                    {
                        let _ = data;
                        i += 1;
                        continue;
                    }
                    ContentBlock::ImageFile { media_type, path }
                        if media_type.starts_with("image/") =>
                    {
                        let _ = path;
                        i += 1;
                        continue;
                    }
                    ContentBlock::Image { media_type, data } => {
                        let decoded = base64::engine::general_purpose::STANDARD
                            .decode(data)
                            .map_err(|e| LlmError::Http(format!("base64 decode: {e}")))?;
                        let ext = ext_from_media_type(media_type);
                        (decoded, media_type.clone(), format!("file.{ext}"))
                    }
                    ContentBlock::ImageFile { media_type, path } => {
                        let bytes = tokio::fs::read(path)
                            .await
                            .map_err(|e| LlmError::Http(format!("Read {path}: {e}")))?;
                        let fname = std::path::Path::new(path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("file")
                            .to_string();
                        (bytes, media_type.clone(), fname)
                    }
                    _ => {
                        i += 1;
                        continue;
                    }
                };

                // Hash full file content with SHA-256 for cache key
                let hash: [u8; 32] = Sha256::digest(&bytes).into();

                let file_id = self
                    .upload_file_to_moonshot_cached(hash, &bytes, &filename, &mime)
                    .await?;

                // Replace the block with a text marker
                blocks[i] = ContentBlock::Text {
                    text: format!("<<moonshot_file:{file_id}>>"),
                    provider_metadata: None,
                };
                i += 1;
            }
        }
        Ok(())
    }

    /// True if this model is DeepSeek-reasoner (R1).
    ///
    /// DeepSeek-reasoner returns `reasoning_content` in assistant responses, but
    /// for multi-turn conversations the API **rejects** requests that include
    /// `reasoning_content` on previous assistant messages.  We must strip it from
    /// all historical assistant messages when building the request payload.
    fn is_deepseek_reasoner(&self, model: &str) -> bool {
        let m = model.to_lowercase();
        m.contains("deepseek-reasoner") || m.contains("deepseek-r1")
    }

    /// Resolve the [`ReasoningEchoPolicy`] for a request. Catalog metadata
    /// on the request takes precedence; if it is the default
    /// ([`ReasoningEchoPolicy::None`]) the driver falls back to substring
    /// detection on the model name. The fallback exists so unknown / user-
    /// defined / pre-policy-registry models keep working — see
    /// librefang/librefang#4842 for the migration plan.
    ///
    /// **Limitation during the bridge stage**: an explicit `None` from the
    /// catalog is indistinguishable from "field absent" and still triggers
    /// the substring fallback. A registry author cannot currently say
    /// "this kimi-named model genuinely has no special handling" — they
    /// will get [`ReasoningEchoPolicy::EmptyString`] from the fallback.
    /// This goes away once every `CompletionRequest` construction site
    /// reads from the catalog and the fallback path is removed.
    fn effective_reasoning_echo_policy(
        &self,
        request: &CompletionRequest,
    ) -> librefang_types::model_catalog::ReasoningEchoPolicy {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        match request.reasoning_echo_policy {
            ReasoningEchoPolicy::None => self.fallback_reasoning_echo_policy(&request.model),
            policy => policy,
        }
    }

    /// Substring-based fallback for [`Self::effective_reasoning_echo_policy`].
    /// Used when the request didn't carry an explicit policy (catalog miss
    /// or pre-policy-registry build). Will be removed once every
    /// `CompletionRequest` construction site reads from the catalog.
    fn fallback_reasoning_echo_policy(
        &self,
        model: &str,
    ) -> librefang_types::model_catalog::ReasoningEchoPolicy {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        if self.is_deepseek_reasoner(model) {
            ReasoningEchoPolicy::Strip
        } else if self.is_deepseek_v4_thinking_with_tools(model) {
            ReasoningEchoPolicy::Echo
        } else if self.kimi_needs_reasoning_content(model) {
            ReasoningEchoPolicy::EmptyString
        } else {
            ReasoningEchoPolicy::None
        }
    }

    /// True if this DeepSeek model has thinking mode on by default and the
    /// API **requires** `reasoning_content` to be echoed back on historical
    /// assistant messages. Matches DeepSeek V4 Flash and V4 Pro.
    ///
    /// V4 Pro was originally excluded here (#4842 assumed it "works
    /// out-of-the-box"), but production multi-turn tool-call conversations
    /// on `deepseek-v4-pro` return `400 "The reasoning_content in the
    /// thinking mode must be passed back to the API."` — i.e. it has the
    /// same echo requirement as Flash. The original assumption was wrong
    /// (or DeepSeek changed the contract), so V4 Pro is now matched too.
    ///
    /// Per the DeepSeek thinking-mode docs:
    /// > For requests carrying the `tools` parameter, the `reasoning_content`
    /// > must be fully passed back to the API in all subsequent requests —
    /// > even for turns where the model did not perform a tool call. If your
    /// > code does not correctly pass back `reasoning_content`, the API will
    /// > return a 400 error.
    ///
    /// The echo therefore covers *every* historical assistant turn that has a
    /// Thinking block, not only the `tool_calls` turns — a text-only final
    /// answer turn from the previous user turn is enough to reject the whole
    /// request once the agent loop sends its `tools` list.
    ///
    /// This is the **opposite** of [`Self::is_deepseek_reasoner`] (R1), which
    /// must strip `reasoning_content` from historical messages, and distinct
    /// from Kimi which sends an empty string. V4 Flash needs the original
    /// thinking text round-tripped intact (#4842).
    fn is_deepseek_v4_thinking_with_tools(&self, model: &str) -> bool {
        let m = model.to_lowercase();
        m.contains("deepseek-v4-flash") || m.contains("deepseek-v4-pro")
    }

    /// Create a driver with additional HTTP headers (e.g. for Copilot IDE auth).
    pub fn with_extra_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.extra_headers = headers;
        self
    }

    /// Override the trace-header emission flag (mirrors
    /// `KernelConfig.telemetry.emit_caller_trace_headers`). Default is `true`,
    /// which preserves the OpenAI driver's behaviour from PR #4548 onward;
    /// operators with strict zero-egress policies can flip the toml-side flag
    /// to `false` and the kernel passes that through here at driver-creation
    /// time. When `false`, the three `x-librefang-{agent,session,step}-id`
    /// headers are skipped wire-side regardless of whether the per-request
    /// caller-id fields on `CompletionRequest` are populated. Other
    /// (non-trace) `extra_headers` are unaffected by this flag.
    pub fn with_emit_caller_trace_headers(mut self, emit: bool) -> Self {
        self.emit_caller_trace_headers = emit;
        self
    }

    /// Override the max in-driver retry count (#10). Default is 3 (four total
    /// attempts). Pass 0 to disable in-driver retries and rely on the outer
    /// `FallbackChain`. Sourced from `DriverConfig.max_retries`.
    pub fn with_max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// Declare which runtime or gateway this endpoint is, so the samplers the OpenAI API lacks reach it (#8290).
    /// See [`LocalSamplerDialect::for_provider`].
    pub fn with_sampler_dialect(mut self, dialect: LocalSamplerDialect) -> Self {
        self.sampler_dialect = dialect;
        self
    }
}

/// The OpenAI-compatible endpoints that read samplers the OpenAI API does not have (#8290).
///
/// `top_k`, `min_p` and `repeat_penalty` are not Chat Completions parameters: `api.openai.com` answers an unknown body field with a 400, and hosted gateways differ in whether they reject, ignore or forward one.
/// So the OpenAI-format driver sends them only to an endpoint known to read them, under the name that endpoint reads, and drops them (logged at `debug`) everywhere else.
/// There is no `extra_params` route around that drop: `ModelConfig` parses a `top_k` / `min_p` / `repeat_penalty` key onto its typed field, and `ResolvedInferenceParams::apply_to` removes any copy left in the map.
/// So an endpoint that is not listed here does not receive them at all, which is why OpenRouter is listed: before these were typed, a `top_k` in an OpenRouter agent's `[model]` table reached it through `extra_params`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LocalSamplerDialect {
    /// Not a known local runtime or listed gateway — `api.openai.com` and every other hosted gateway. None of the three is sent.
    #[default]
    Standard,
    /// llama.cpp `llama-server`: its `/v1/chat/completions` accepts the native `/completion` samplers `top_k`, `min_p` and `repeat_penalty`.
    LlamaCpp,
    /// LM Studio: its OpenAI-compatible endpoint documents `top_k` and `repeat_penalty`, and not `min_p`.
    LmStudio,
    /// vLLM: `top_k`, `min_p`, and the repetition penalty under its own name, `repetition_penalty`.
    Vllm,
    /// OpenRouter: documents `top_k`, `min_p` and `repetition_penalty`, and ignores a parameter the routed model does not support rather than rejecting the request.
    OpenRouter,
}

impl LocalSamplerDialect {
    /// The dialect for a configured provider name.
    ///
    /// `vllm`, `lmstudio` and `openrouter` are registry providers.
    /// llama.cpp has no registry entry, so a custom provider whose name says it is llama.cpp (`llamacpp`, `llama.cpp`, `llama-cpp`, `llama_cpp`, `llama-server`) opts in; any other name is [`Self::Standard`].
    pub fn for_provider(provider: &str) -> Self {
        match provider.to_ascii_lowercase().as_str() {
            "vllm" => Self::Vllm,
            "openrouter" => Self::OpenRouter,
            "lmstudio" => Self::LmStudio,
            "llamacpp" | "llama.cpp" | "llama-cpp" | "llama_cpp" | "llama-server" => Self::LlamaCpp,
            _ => Self::Standard,
        }
    }

    fn accepts_top_k(self) -> bool {
        !matches!(self, Self::Standard)
    }

    fn accepts_min_p(self) -> bool {
        matches!(self, Self::LlamaCpp | Self::Vllm | Self::OpenRouter)
    }

    /// The wire name of the repetition penalty, when this runtime has one.
    fn repeat_penalty_key(self) -> Option<RepeatPenaltyKey> {
        match self {
            Self::Standard => None,
            Self::LlamaCpp | Self::LmStudio => Some(RepeatPenaltyKey::RepeatPenalty),
            Self::Vllm | Self::OpenRouter => Some(RepeatPenaltyKey::RepetitionPenalty),
        }
    }
}

/// The two spellings of the same multiplicative repetition penalty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepeatPenaltyKey {
    /// llama.cpp and the runtimes built on it.
    RepeatPenalty,
    /// vLLM (and Hugging Face `transformers`), and OpenRouter.
    RepetitionPenalty,
}

/// Build the merged custom-header map for an outbound OpenAI-driver request.
///
/// Thin wrapper around [`super::trace_headers::build_trace_header_map`] kept
/// here so the call sites below read naturally in context. See the shared
/// module for the full doc-comment covering naming conventions, proxy
/// behaviour notes, precedence rules, and validation rationale.
fn build_custom_header_map(
    extra_headers: &[(String, String)],
    request: &CompletionRequest,
    emit_caller_trace_headers: bool,
) -> reqwest::header::HeaderMap {
    super::trace_headers::build_trace_header_map(extra_headers, request, emit_caller_trace_headers)
}

fn is_perplexity_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| u.host_str() == Some("api.perplexity.ai"))
}

/// Name LibreFang as the calling integration on requests to Perplexity's own API.
///
/// Other hosts never see the header, and a value the operator set through `extra_headers` wins.
fn add_perplexity_integration_header(headers: &mut reqwest::header::HeaderMap, url: &str) {
    if is_perplexity_url(url) {
        headers
            .entry("x-pplx-integration")
            .or_insert(reqwest::header::HeaderValue::from_static("librefang"));
    }
}

fn is_trustedrouter_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| u.host_str() == Some("api.trustedrouter.com"))
}

/// Name LibreFang as the calling app on requests to TrustedRouter's own API.
///
/// Other hosts never see the header, and a value the operator set through `extra_headers` wins.
fn add_trustedrouter_title_header(headers: &mut reqwest::header::HeaderMap, url: &str) {
    if is_trustedrouter_url(url) {
        headers
            .entry("x-title")
            .or_insert(reqwest::header::HeaderValue::from_static("LibreFang"));
    }
}

fn is_martllm_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| u.host_str() == Some("api.martllm.com"))
}

/// Name LibreFang as the calling app on requests to MartLLM's own API.
///
/// Other hosts never see the header, and a value the operator set through `extra_headers` wins.
fn add_martllm_title_header(headers: &mut reqwest::header::HeaderMap, url: &str) {
    if is_martllm_url(url) {
        headers
            .entry("x-title")
            .or_insert(reqwest::header::HeaderValue::from_static("LibreFang"));
    }
}

/// Map a MIME type to a file extension for Moonshot file uploads.
fn ext_from_media_type(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "application/pdf" => "pdf",
        "audio/ogg" => "ogg",
        "audio/mpeg" => "mp3",
        "video/mp4" => "mp4",
        _ => "bin",
    }
}

#[derive(Debug, Serialize)]
struct OaiRequest {
    model: String,
    messages: Vec<OaiMessage>,
    /// Classic token limit field (used by most models).
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    /// New token limit field required by GPT-5 and o-series reasoning models.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    /// Typed sampling preferences (#8290), omitted for the models whose sampling is fixed — see [`sampling_is_fixed`].
    /// An `extra_body` entry of the same name still overrides them, as it does every other standard field.
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frequency_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    presence_penalty: Option<f32>,
    /// Non-OpenAI samplers, set only for a [`LocalSamplerDialect`] that reads them.
    /// At most one of `repeat_penalty` / `repetition_penalty` is ever set: they are one parameter under two runtimes' names.
    #[serde(skip_serializing_if = "Option::is_none")]
    top_k: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repeat_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repetition_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<OaiTool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stream: bool,
    /// Request usage stats in streaming responses (OpenAI extension, supported by Groq et al).
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<serde_json::Value>,
    /// Moonshot Kimi K2.5: disable thinking so multi-turn with tool_calls works without preserving reasoning_content.
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<serde_json::Value>,
    /// OpenAI-style extended-thinking opt-in, derived from `CompletionRequest.thinking` (#6398).
    /// Many OpenAI-compatible gateways gate reasoning behind this parameter and map it to a thinking budget server-side; without it they never produce the `reasoning_content` deltas the stream path already parses.
    /// The value is the resolved reasoning token verbatim (#8591), with the pre-#8591 `max` → `high` compatibility clamp kept for models that declare no vocabulary — see [`generic_reasoning_effort`].
    /// An explicit `extra_body.reasoning_effort` overrides this value in `merge_extra_body`.
    ///
    /// Mutually exclusive with [`Self::reasoning`] — see [`reasoning_wire_fields`].
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
    /// OpenRouter's nested reasoning control, `{"effort": "..."}` (#7946).
    ///
    /// OpenRouter answers HTTP 400 to a body that carries both this and the
    /// top-level `reasoning_effort`, so exactly one of the two is ever
    /// populated. [`reasoning_wire_fields`] is the single place that decides
    /// which, and `no_payload_ever_carries_both_reasoning_controls` pins it.
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<serde_json::Value>,
    /// Structured output: `response_format` field (json_object or json_schema).
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<serde_json::Value>,
    /// Provider-specific extension parameters.  Skipped during normal serde
    /// serialization — merged into the top-level JSON request body manually in
    /// `complete()` and `stream()` so that extra_body values **override** any
    /// standard field with the same name.
    #[serde(skip_serializing)]
    extra_body: Option<BTreeMap<String, serde_json::Value>>,
}

/// Merge `extra_body` provider-extension params into a serialized request
/// body so they override any standard field with the same name.
///
/// Prompt-cache determinism (#3298, #5143): the body is sent on every LLM
/// request, so its byte layout is part of the Anthropic/OpenAI prompt-cache
/// key. `extra_body` is now a `BTreeMap`, so its iteration order is already
/// sorted and stable across processes — the explicit `keys.sort()` below is
/// therefore redundant for the current type. It is kept as a cheap,
/// self-documenting belt-and-suspenders guard: it costs nothing on a handful
/// of provider-extension keys, and it keeps the merge order deterministic
/// even if a future caller passes a different (e.g. `HashMap`-sourced)
/// iteration order in. See
/// `tests::extra_body_merge_is_byte_identical_across_insertion_orders`.
fn merge_extra_body(
    extra: &Option<BTreeMap<String, serde_json::Value>>,
    body: &mut serde_json::Value,
) {
    if let (Some(extra), Some(obj)) = (extra, body.as_object_mut()) {
        let mut keys: Vec<&String> = extra.keys().collect();
        keys.sort();
        for k in keys {
            obj.insert(k.clone(), extra[k].clone());
        }
        // #7946: `reasoning_effort` and `reasoning` are mutually exclusive on
        // the wire — OpenRouter answers HTTP 400 to a payload carrying both.
        // `reasoning_wire_fields` already guarantees that invariant for its
        // own output, but an extra_body override of one spelling must also
        // clear whichever spelling it resolved to, or the two can still
        // coexist on an OpenRouter-routed request.
        // Each guard also requires the *other* spelling to be absent from
        // `extra`: an operator who deliberately supplied both has overridden
        // both, and removing each because the other is present would leave the
        // body with neither — silently dropping the reasoning control instead
        // of honouring what was asked for.
        let extra_effort = extra.contains_key("reasoning_effort");
        let extra_nested = extra.contains_key("reasoning");
        if extra_effort && !extra_nested {
            obj.remove("reasoning");
        }
        if extra_nested && !extra_effort {
            obj.remove("reasoning_effort");
        }
    }
}

/// How long a model stays muted after rejecting `reasoning_effort`.
///
/// Short enough that an operator who reconfigures the gateway sees the field again without a daemon restart, long enough that a genuinely rejecting gateway is not retried on every single turn of every agent.
/// Because a re-recorded rejection restarts the clock, the floor that "not retried on every turn" holds at is one relearned 400 per still-rejecting model per TTL window, which is the intended trade.
const REASONING_EFFORT_MUTE_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// Map a requested thinking budget to the OpenAI-style `reasoning_effort` bucket.
///
/// There is no cross-vendor convention for requesting extended thinking over the OpenAI-compatible wire; `reasoning_effort` (`low` / `medium` / `high`) is the most widely supported opt-in, with gateways translating it back into a token budget server-side.
/// Budgets below 1024 tokens are treated as thinking-off — the same minimum-budget gate the anthropic driver applies.
fn reasoning_effort_for_budget(budget_tokens: u32) -> Option<&'static str> {
    match budget_tokens {
        0..=1023 => None,
        1024..=4096 => Some("low"),
        4097..=16384 => Some("medium"),
        _ => Some("high"),
    }
}

/// Which reasoning dialect the endpoint in front of the model speaks (#7946).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReasoningWireFamily {
    /// The provider's own OpenAI-compatible endpoint.
    Direct,
    /// An OpenRouter gateway.
    OpenRouter,
}

/// The reasoning-related fields of one outbound OpenAI-compatible body.
///
/// Returned as a group rather than resolved field-by-field at the struct
/// literal because the interesting property is a relationship *between* the
/// fields — `reasoning_effort` and `reasoning` must never both be populated —
/// and a relationship can only be enforced where both values are in hand.
#[derive(Debug, Default, PartialEq)]
struct ReasoningWireFields {
    /// DeepSeek / Moonshot gate: `{"type": "enabled" | "disabled"}`.
    thinking: Option<serde_json::Value>,
    /// Top-level OpenAI-style grade. Owned because the token is an open string
    /// since #8591 rather than one of four `&'static` rungs.
    reasoning_effort: Option<String>,
    /// OpenRouter's nested grade, `{"effort": "..."}`.
    reasoning: Option<serde_json::Value>,
}

/// The token to put on OpenRouter's nested `reasoning.effort` field.
///
/// Declared models travel verbatim (#8591). For an **undeclared** model one
/// dialect translation survives, because it predates the open vocabulary:
/// `max` is not an OpenRouter effort — its name for the top rung is `xhigh` —
/// so the legacy token keeps mapping there.
fn openrouter_reasoning_effort(mode: &ReasoningMode, declared: bool) -> String {
    match mode.as_str() {
        "max" if !declared => "xhigh".to_string(),
        token => token.to_string(),
    }
}

/// The token to put on a generic endpoint's top-level `reasoning_effort`.
///
/// Declared models travel verbatim (#8591). For an **undeclared** model `max`
/// maps to `high`, because the OpenAI schema historically tops out at `high`
/// and every pre-#8591 config that pinned `max` was written against that
/// clamp. If a declared token still draws a 400, the #7769 strip-and-retry
/// handles it rather than a driver-side heuristic second-guessing the
/// declaration.
fn generic_reasoning_effort(mode: &ReasoningMode, declared: bool) -> String {
    match mode.as_str() {
        "max" if !declared => "high".to_string(),
        token => token.to_string(),
    }
}

/// Translate the resolved reasoning mode (or, absent one, a thinking budget)
/// into the reasoning fields this endpoint accepts (#7946, #8591).
///
/// The level itself is an open string token. Each family decides only *how*
/// the token is carried, not *which* rung it means: the fold tables the
/// pre-#8591 driver applied (`max` → `high` / `xhigh`, `medium` / `xhigh` →
/// `high` on DeepSeek V4) are gone for every model with a declared policy, and
/// the remaining two spellings survive solely as backward-compatible aliases
/// for the legacy `max` on undeclared families.
///
/// The policy decides two things (comparative-study pattern, #8591):
///
/// * **Coercion, not a drop.** A token outside `supported_efforts` is mapped
///   to the nearest supported rung with a warning (the kernel already logged
///   it at manifest-resolution time; this is the wire-side backstop for
///   callers that build a `CompletionRequest` directly). `none` on a model
///   with `off_allowed = false` / `mandatory = true` becomes the lowest graded
///   rung. An undeclared policy constrains the token to the four legacy rungs
///   with the same rule, because those are the spellings every endpoint
///   already accepted before #8591.
/// * **Enum and budget are never parallel.** Once a model declares an enum,
///   the `budget_tokens` bucket is *not* consulted: the control is the declared
///   effort, and an unset effort stays absent (provider default). The bucket
///   survives only for undeclared models, where it has always been the
///   fallback.
///
/// * **Kimi / Moonshot** ([`ReasoningEchoPolicy::EmptyString`]) — thinking is
///   disabled wire-side so multi-turn `tool_calls` work without round-tripping
///   `reasoning_content`. That is a correctness requirement, not a preference,
///   so an explicit mode does not override it.
/// * **OpenRouter** — the nested `reasoning: {"effort": …}` form only.
///   A body carrying both that and top-level `reasoning_effort` is rejected
///   with HTTP 400, so this branch never sets the latter.
/// * **DeepSeek V4** ([`ReasoningEchoPolicy::Echo`]) — `thinking` gates,
///   `reasoning_effort` grades, verbatim. With no explicit mode nothing is
///   sent: V4 reasons by default and its docs say `budget_tokens` is ignored,
///   so deriving an effort from the budget would change the wire shape of
///   every existing V4 request without changing what the model does.
/// * **Everything else** ([`ReasoningEchoPolicy::None`]) — top-level
///   `reasoning_effort`, with the pre-#7946 `budget_tokens` bucket as the
///   fallback when no mode is set.
///
/// DeepSeek R1 ([`ReasoningEchoPolicy::Strip`]) reasons unconditionally and
/// exposes no wire toggle, so it gets nothing in either dialect — including
/// when routed through OpenRouter, which is why it short-circuits ahead of the
/// family branch.
///
/// `effort_rejected` is the #7769 negative cache: an endpoint that has already
/// answered 400 to a reasoning control for this model is not asked again.
fn reasoning_wire_fields(
    family: ReasoningWireFamily,
    echo_policy: librefang_types::model_catalog::ReasoningEchoPolicy,
    mode: Option<&ReasoningMode>,
    budget_tokens: Option<u32>,
    effort_rejected: bool,
    policy: &librefang_types::config::ReasoningEffortPolicy,
) -> ReasoningWireFields {
    use librefang_types::model_catalog::ReasoningEchoPolicy;

    let mut out = ReasoningWireFields::default();

    if echo_policy == ReasoningEchoPolicy::EmptyString {
        out.thinking = Some(serde_json::json!({"type": "disabled"}));
        return out;
    }

    // DeepSeek R1 reasons unconditionally and exposes no wire toggle, in either
    // dialect. This returns before the family branch below so an R1 route
    // through OpenRouter is not handed a budget-derived `reasoning.effort` it
    // never received before #7946 — the model has nothing to do with it.
    if echo_policy == ReasoningEchoPolicy::Strip {
        return out;
    }

    if effort_rejected {
        return out;
    }

    let declared = policy.is_declared();
    // Coerce the requested token into the model's declared set; undeclared
    // models are constrained to the legacy rungs. The kernel logs the
    // coercion; here it only shapes the wire.
    let mode: Option<ReasoningMode> = mode.map(|m| policy.coerce(m).effective);

    if family == ReasoningWireFamily::OpenRouter {
        let effort = match mode.as_ref() {
            Some(m) => Some(openrouter_reasoning_effort(m, declared)),
            // Enum declared → the effort is the only control; no budget bucket.
            None if declared => None,
            None => budget_tokens
                .and_then(reasoning_effort_for_budget)
                .map(String::from),
        };
        out.reasoning = effort.map(|e| serde_json::json!({"effort": e}));
        return out;
    }

    match echo_policy {
        // No mode → nothing sent, preserving the pre-#7946 V4 wire shape.
        ReasoningEchoPolicy::Echo => {
            if let Some(m) = mode.as_ref() {
                if m.is_none() {
                    out.thinking = Some(serde_json::json!({"type": "disabled"}));
                } else {
                    out.thinking = Some(serde_json::json!({"type": "enabled"}));
                    out.reasoning_effort = Some(m.as_str().to_string());
                }
            }
        }
        ReasoningEchoPolicy::None => {
            out.reasoning_effort = match mode.as_ref() {
                Some(m) if m.is_none() => None,
                Some(m) => Some(generic_reasoning_effort(m, declared)),
                // Enum declared → no budget-derived effort token.
                None if declared => None,
                None => budget_tokens
                    .and_then(reasoning_effort_for_budget)
                    .map(String::from),
            };
        }
        // `Strip` and `EmptyString` both returned above.
        _ => {}
    }

    out
}

/// Convert a [`ResponseFormat`] into the OpenAI `response_format` JSON value.
fn oai_response_format(rf: &ResponseFormat) -> Option<serde_json::Value> {
    match rf {
        ResponseFormat::Text => None, // text is the default — omit the field
        ResponseFormat::Json => Some(serde_json::json!({"type": "json_object"})),
        ResponseFormat::JsonSchema {
            name,
            schema,
            strict,
        } => {
            let mut js = serde_json::json!({
                "name": name,
                "schema": schema,
            });
            if let Some(s) = strict {
                js["strict"] = serde_json::json!(s);
            }
            Some(serde_json::json!({
                "type": "json_schema",
                "json_schema": js,
            }))
        }
    }
}

/// Returns true if a model uses `max_completion_tokens` instead of `max_tokens`.
fn uses_completion_tokens(model: &str) -> bool {
    let m = model.to_lowercase();
    m.starts_with("gpt-5")
        || m.starts_with("gpt5")
        || m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
}

/// Returns true if a model rejects the `temperature` parameter.
///
/// OpenAI's o-series reasoning models and GPT-5-mini variants only accept
/// `temperature=1` (the default). Sending any other value causes a 400 error.
/// We proactively omit `temperature` for these models to avoid wasting a retry.
fn rejects_temperature(model: &str) -> bool {
    let m = model.to_lowercase();
    // o-series reasoning models: o1, o1-mini, o1-preview, o3, o3-mini, o3-pro, o4-mini, etc.
    m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        // GPT-5-mini is a reasoning model that rejects temperature
        || m.starts_with("gpt-5-mini")
        || m.starts_with("gpt5-mini")
        // Catch any model explicitly tagged as "reasoning"
        || m.contains("-reasoning")
}

/// Returns true if a model only accepts temperature = 1 (e.g. Moonshot Kimi K2/K2.5).
fn temperature_must_be_one(model: &str) -> bool {
    let m = model.to_lowercase();
    m.starts_with("kimi-k2") || m == "kimi-k2.5" || m == "kimi-k2.5-0711"
}

/// Whether `top_p` / `frequency_penalty` / `presence_penalty` must be left off for this model (#8290).
///
/// The reasoning models that reject `temperature` reject the rest of the sampling set with the same `unsupported_parameter` 400, and the Kimi K2 line pins every sampler to a fixed value and errors on any other.
/// Both are the same fact — this model's sampling is not tunable — so both predicates feed one gate rather than each parameter growing its own model list.
fn sampling_is_fixed(model: &str) -> bool {
    rejects_temperature(model) || temperature_must_be_one(model)
}

#[derive(Debug, Serialize)]
struct OaiMessage {
    role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<OaiMessageContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<OaiToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
    /// Moonshot Kimi: sent as empty string on assistant messages with tool_calls when using Kimi (thinking is disabled for multi-turn compatibility).
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<String>,
}

/// Content can be a plain string or an array of content parts (for images).
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum OaiMessageContent {
    Text(String),
    Parts(Vec<OaiContentPart>),
}

/// A content part for multi-modal messages.
#[derive(Debug, Serialize)]
#[serde(tag = "type")]
enum OaiContentPart {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image_url")]
    ImageUrl { image_url: OaiImageUrl },
    /// Moonshot/Kimi file reference (uploaded via /v1/files).
    #[serde(rename = "file")]
    File { file_url: OaiFileUrl },
}

#[derive(Debug, Serialize)]
struct OaiImageUrl {
    url: String,
}

/// Moonshot/Kimi file URL reference.
#[derive(Debug, Serialize)]
struct OaiFileUrl {
    url: String, // "fileid://file-abc123"
}

#[derive(Debug, Serialize, Deserialize)]
struct OaiToolCall {
    id: String,
    #[serde(rename = "type")]
    call_type: String,
    function: OaiFunction,
}

#[derive(Debug, Serialize, Deserialize)]
struct OaiFunction {
    name: String,
    arguments: String,
}

#[derive(Debug, Serialize)]
struct OaiTool {
    #[serde(rename = "type")]
    tool_type: String,
    function: OaiToolDef,
}

#[derive(Debug, Serialize)]
struct OaiToolDef {
    name: String,
    description: String,
    parameters: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct OaiResponse {
    choices: Vec<OaiChoice>,
    usage: Option<OaiUsage>,
}

#[derive(Debug, Deserialize)]
struct OaiChoice {
    message: OaiResponseMessage,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OaiResponseMessage {
    content: Option<String>,
    tool_calls: Option<Vec<OaiToolCall>>,
    /// Reasoning/thinking content returned by some models (DeepSeek-R1, Qwen3, etc.)
    /// via DeepSeek's official API, LM Studio, Ollama, and other OpenAI-compatible servers.
    reasoning_content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OaiUsage {
    prompt_tokens: u64,
    completion_tokens: u64,
    /// Detailed prompt token breakdown (includes cached token info).
    #[serde(default)]
    prompt_tokens_details: Option<OaiPromptTokensDetails>,
    /// DeepSeek-specific: prompt tokens served from the on-disk prompt
    /// cache. Billed at 1/10 of the input rate. Reported as a sibling to
    /// `prompt_tokens` rather than nested under `prompt_tokens_details`
    /// (#3449). The companion `prompt_cache_miss_tokens` field is
    /// derivable as `prompt_tokens - prompt_cache_hit_tokens`, so we
    /// don't bother deserializing it.
    #[serde(default)]
    prompt_cache_hit_tokens: u64,
}

/// OpenAI prompt token details (includes cached token count).
#[derive(Debug, Deserialize, Default)]
struct OaiPromptTokensDetails {
    /// Number of prompt tokens served from cache.
    #[serde(default)]
    cached_tokens: u64,
}

/// Pick the cache-read token count from whichever of OpenAI's nested
/// `prompt_tokens_details.cached_tokens` or DeepSeek's top-level
/// `prompt_cache_hit_tokens` is non-zero.
///
/// Used by both the non-stream and stream code paths so they cannot
/// silently diverge — see #3449. Real providers only ever populate
/// one shape (OpenAI/Azure/Groq use the nested form, DeepSeek uses the
/// top-level form), but accepting both keeps the driver future-proof
/// against providers that mirror both for compatibility.
fn pick_cache_read_tokens(nested_cached: u64, deepseek_cached: u64) -> u64 {
    if nested_cached > 0 {
        nested_cached
    } else {
        deepseek_cached
    }
}

/// Map an OpenAI-compatible error frame's `type` / `code` to a typed [`ProviderErrorCode`] so failover classification (e.g. rate-limit → retry same provider, credit-exhausted → skip provider) works for a mid-stream error delivered over an HTTP-200 SSE body.
/// Accepts the symbolic strings (`"rate_limit_exceeded"`) OpenAI uses AND the numeric HTTP-status strings (`"429"`) that some proxies (OpenRouter) put in `code`.
/// Returns `None` for unrecognized values, so the caller falls back to status-code-only classification.
/// Mirrors `anthropic_error_code`.
fn openai_stream_error_code(
    err_type: Option<&str>,
    err_code: Option<&str>,
) -> Option<crate::llm_driver::llm_errors::ProviderErrorCode> {
    use crate::llm_driver::llm_errors::ProviderErrorCode;
    // `code` is more specific than `type`; consult both.
    for s in [err_code, err_type].into_iter().flatten() {
        return Some(match s {
            "rate_limit_exceeded" | "rate_limit_error" | "429" => ProviderErrorCode::RateLimit,
            "insufficient_quota" | "billing_error" | "credit_exhausted" | "402" => {
                ProviderErrorCode::CreditExhausted
            }
            "context_length_exceeded" | "413" => ProviderErrorCode::ContextLengthExceeded,
            "model_not_found" | "model_not_available" | "404" => ProviderErrorCode::ModelNotFound,
            "overloaded" | "overloaded_error" | "service_unavailable" | "503" | "529" => {
                ProviderErrorCode::ServerUnavailable
            }
            "server_error" | "internal_server_error" | "500" | "502" => {
                ProviderErrorCode::ServerError
            }
            "invalid_api_key" | "authentication_error" | "permission_error" | "401" | "403" => {
                ProviderErrorCode::AuthError
            }
            // Unknown discriminator on this string; try the next one.
            _ => continue,
        });
    }
    None
}

/// HTTP-ish status to stamp on a mid-stream error frame's `LlmError::Api` so any consumer that reads `.status` (log lines, metrics) sees the semantic class rather than a blanket 502.
/// Derived from the typed code; falls back to 502 (opaque upstream error over an HTTP-200 body) when unclassified.
fn status_for_stream_error_code(
    code: Option<crate::llm_driver::llm_errors::ProviderErrorCode>,
) -> u16 {
    use crate::llm_driver::llm_errors::ProviderErrorCode;
    match code {
        Some(ProviderErrorCode::RateLimit) => 429,
        Some(ProviderErrorCode::CreditExhausted) => 402,
        Some(ProviderErrorCode::ContextLengthExceeded) => 413,
        Some(ProviderErrorCode::ModelNotFound) => 404,
        Some(ProviderErrorCode::AuthError) => 401,
        Some(ProviderErrorCode::ServerUnavailable) => 503,
        Some(ProviderErrorCode::ServerError) => 500,
        Some(ProviderErrorCode::BadRequest) => 400,
        // `ProviderErrorCode` is `#[non_exhaustive]`; treat any future variant and the unclassified case as an opaque upstream error over the HTTP-200 body.
        Some(_) | None => 502,
    }
}

/// Convert an OpenAI-compatible `finish_reason` into a `StopReason`,
/// honoring the safety/policy refusal path (#3450).
///
/// Lives outside the `complete()` body so unit tests can exercise the
/// real mapping rather than replicating a copy. Used by both the
/// non-stream and streaming paths.
fn map_oai_finish_reason(reason: Option<&str>, has_tool_calls: bool) -> StopReason {
    match reason {
        // Some OpenAI-compatible servers (LM Studio, llama.cpp, vLLM builds, Gemini's OpenAI-compat endpoint) report "stop" on a turn that carries tool_calls; honour the calls, as `ollama::map_done_reason` does.
        Some("stop") if has_tool_calls => StopReason::ToolUse,
        Some("stop") => StopReason::EndTurn,
        Some("tool_calls") => StopReason::ToolUse,
        Some("length") => StopReason::MaxTokens,
        // OpenAI / Azure / DeepSeek refusals — never silently fold into
        // EndTurn, otherwise the agent loop treats an empty refusal as a
        // successful turn.
        Some("content_filter") => StopReason::ContentFiltered,
        _ => {
            if has_tool_calls {
                StopReason::ToolUse
            } else {
                StopReason::EndTurn
            }
        }
    }
}

/// What to do after an error response to a request that still carries tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolFallback {
    /// Drop `tools` / `tool_choice` and retry.
    StripTools,
    /// Retry the identical request (tools kept) after a normal backoff.
    RetryWithTools,
    /// Not a tool-support signal; let the caller surface the error.
    None,
}

/// Decide whether an error response means the model cannot take tools.
///
/// A 400 that names tools as unsupported is an explicit signal and strips them at once.
/// A 500 or "internal error" body is ambiguous: some backends (GLM-5 on DashScope) answer that way when sent tools, but it is far more often a transient server fault.
/// The first such error therefore retries with the tools unchanged, and only a repeat while tools are still present strips them, so one transient 500 never silently downgrades a turn to a tool-less completion.
fn tool_unsupported_fallback(status: u16, body: &str, server_error_seen: bool) -> ToolFallback {
    let body_lower = body.to_lowercase();
    let explicit_unsupported = status == 400
        && (body_lower.contains("does not support tools")
            || body_lower.contains("tool") && body_lower.contains("not supported"));
    if explicit_unsupported {
        return ToolFallback::StripTools;
    }
    if status == 500 || body_lower.contains("internal error") {
        return if server_error_seen {
            ToolFallback::StripTools
        } else {
            ToolFallback::RetryWithTools
        };
    }
    ToolFallback::None
}

/// Strip trailing assistant messages that would trigger "prefill not supported"
/// errors on the Copilot proxy for Claude models.
/// Only strips assistant messages that have no tool_calls (tool call messages
/// are part of the protocol and must stay). Checks the model name to only
/// apply for Claude models which enforce this restriction.
fn strip_trailing_empty_assistant(messages: &mut Vec<OaiMessage>, model: &str) {
    let is_claude = model.contains("claude");

    while messages.last().is_some_and(|m| {
        m.role == "assistant"
            && m.tool_calls.is_none()
            && if is_claude {
                // Claude via Copilot: strip any trailing assistant without tool_calls
                true
            } else {
                // Other models: only strip truly empty messages
                match &m.content {
                    None => true,
                    Some(OaiMessageContent::Text(t)) => t.trim().is_empty(),
                    _ => false,
                }
            }
    }) {
        messages.pop();
    }
}

impl OpenAIDriver {
    /// Build the `OaiRequest` from a `CompletionRequest`.
    ///
    /// Shared between `complete()` and `stream()`.  The caller sets
    /// `stream` / `stream_options` on the returned struct before sending.
    fn build_request(&self, request: &CompletionRequest) -> Result<OaiRequest, LlmError> {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let echo_policy = self.effective_reasoning_echo_policy(request);
        let mut oai_messages: Vec<OaiMessage> = Vec::new();

        // Add system message if present
        if let Some(ref system) = request.system {
            oai_messages.push(OaiMessage {
                role: "system".to_string(),
                content: Some(OaiMessageContent::Text(system.clone())),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            });
        }

        // Convert messages
        for msg in request.messages.iter() {
            match (&msg.role, &msg.content) {
                (Role::System, MessageContent::Text(text)) if request.system.is_none() => {
                    oai_messages.push(OaiMessage {
                        role: "system".to_string(),
                        content: Some(OaiMessageContent::Text(text.clone())),
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: None,
                    });
                }
                (Role::System, MessageContent::Text(_)) => {}
                (Role::User, MessageContent::Text(text)) => {
                    oai_messages.push(OaiMessage {
                        role: "user".to_string(),
                        content: Some(OaiMessageContent::Text(text.clone())),
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: None,
                    });
                }
                (Role::Assistant, MessageContent::Text(text)) => {
                    oai_messages.push(OaiMessage {
                        role: "assistant".to_string(),
                        content: Some(OaiMessageContent::Text(text.clone())),
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: None,
                    });
                }
                (Role::User, MessageContent::Blocks(blocks)) => {
                    // Handle tool results and images in user messages
                    let block_summary: Vec<&str> = blocks
                        .iter()
                        .map(|b| match b {
                            ContentBlock::Text { .. } => "Text",
                            ContentBlock::Image { .. } => "Image(base64)",
                            ContentBlock::ImageFile { .. } => "ImageFile",
                            ContentBlock::ToolResult { .. } => "ToolResult",
                            ContentBlock::ToolUse { .. } => "ToolUse",
                            ContentBlock::Thinking { .. } => "Thinking",
                            _ => "Other",
                        })
                        .collect();
                    tracing::debug!(blocks = ?block_summary, "build_request: user Blocks content");
                    let mut parts: Vec<OaiContentPart> = Vec::new();
                    let mut has_tool_results = false;
                    for block in blocks {
                        match block {
                            ContentBlock::ToolResult {
                                tool_use_id,
                                content,
                                ..
                            } => {
                                has_tool_results = true;
                                oai_messages.push(OaiMessage {
                                    role: "tool".to_string(),
                                    content: Some(OaiMessageContent::Text(if content.is_empty() {
                                        "(empty)".to_string()
                                    } else {
                                        content.clone()
                                    })),
                                    tool_calls: None,
                                    tool_call_id: Some(tool_use_id.clone()),
                                    reasoning_content: None,
                                });
                            }
                            ContentBlock::Text { text, .. } => {
                                // Detect Moonshot file markers injected by
                                // preprocess_moonshot_files()
                                if let Some(file_id) = text
                                    .strip_prefix("<<moonshot_file:")
                                    .and_then(|s| s.strip_suffix(">>"))
                                {
                                    parts.push(OaiContentPart::File {
                                        file_url: OaiFileUrl {
                                            url: format!("fileid://{file_id}"),
                                        },
                                    });
                                } else {
                                    parts.push(OaiContentPart::Text { text: text.clone() });
                                }
                            }
                            ContentBlock::Image { media_type, data } => {
                                parts.push(OaiContentPart::ImageUrl {
                                    image_url: OaiImageUrl {
                                        url: format!("data:{media_type};base64,{data}"),
                                    },
                                });
                            }
                            ContentBlock::ImageFile { path, .. } => {
                                return Err(LlmError::Http(format!(
                                    "ImageFile was not asynchronously preprocessed: {path}"
                                )));
                            }
                            ContentBlock::Thinking { .. } => {}
                            _ => {}
                        }
                    }
                    if !parts.is_empty() && !has_tool_results {
                        // session_repair already coalesced adjacent Text
                        // blocks at the message-content layer, so `parts`
                        // contains at most one Text run plus any Image /
                        // File parts. If the whole thing collapses to a
                        // single Text part we send it as a plain string —
                        // maximally compatible with the long tail of
                        // OpenAI-compatible backends whose multi-part
                        // handling is shaky even at size 1.
                        let content = if parts.len() == 1 {
                            if let OaiContentPart::Text { text } = &parts[0] {
                                OaiMessageContent::Text(text.clone())
                            } else {
                                OaiMessageContent::Parts(parts)
                            }
                        } else {
                            OaiMessageContent::Parts(parts)
                        };
                        oai_messages.push(OaiMessage {
                            role: "user".to_string(),
                            content: Some(content),
                            tool_calls: None,
                            tool_call_id: None,
                            reasoning_content: None,
                        });
                    }
                }
                (Role::Assistant, MessageContent::Blocks(blocks)) => {
                    let mut text_parts = Vec::new();
                    let mut tool_calls = Vec::new();
                    let mut thinking_parts: Vec<String> = Vec::new();
                    for block in blocks {
                        match block {
                            ContentBlock::Text { text, .. } => text_parts.push(text.clone()),
                            ContentBlock::ToolUse {
                                id, name, input, ..
                            } => {
                                tool_calls.push(OaiToolCall {
                                    id: id.clone(),
                                    call_type: "function".to_string(),
                                    function: OaiFunction {
                                        name: name.clone(),
                                        arguments: serde_json::to_string(input).unwrap_or_default(),
                                    },
                                });
                            }
                            ContentBlock::Thinking { thinking, .. } => {
                                thinking_parts.push(thinking.clone());
                            }
                            _ => {}
                        }
                    }
                    let has_tool_calls = !tool_calls.is_empty();
                    let force_nonnull_content = echo_policy == ReasoningEchoPolicy::Strip;
                    oai_messages.push(OaiMessage {
                        role: "assistant".to_string(),
                        // ZHIPU (GLM) rejects assistant messages where content is
                        // null or omitted when tool_calls are present (error 1214).
                        // DeepSeek-reasoner (Strip policy) also requires a
                        // non-null content field on all assistant messages in
                        // multi-turn conversations. Send an empty string for
                        // these so every OpenAI-compat endpoint gets a valid
                        // payload.
                        content: if text_parts.is_empty() {
                            if has_tool_calls || force_nonnull_content {
                                Some(OaiMessageContent::Text(String::new()))
                            } else {
                                None
                            }
                        } else {
                            Some(OaiMessageContent::Text(text_parts.join("")))
                        },
                        tool_calls: if tool_calls.is_empty() {
                            None
                        } else {
                            Some(tool_calls)
                        },
                        tool_call_id: None,
                        // Provider-specific reasoning_content rules on
                        // historical assistant turns are dispatched by the
                        // [`ReasoningEchoPolicy`] resolved at request build
                        // time (catalog metadata, with substring fallback):
                        //   * Strip       — omit (DeepSeek R1 rejects it).
                        //   * Echo        — echo the original thinking text on
                        //                   every historical assistant turn
                        //                   that has one (DeepSeek V4 Flash /
                        //                   Pro; #4842). The current DeepSeek
                        //                   contract requires the full echo on
                        //                   *all* previous turns once the
                        //                   request carries `tools` — including
                        //                   turns without tool_calls.
                        //   * EmptyString — empty string on tool_calls turns
                        //                   (Moonshot / Kimi K2; thinking is
                        //                   also disabled wire-side below).
                        //   * None        — omit (most providers).
                        reasoning_content: match echo_policy {
                            ReasoningEchoPolicy::Strip | ReasoningEchoPolicy::None => None,
                            ReasoningEchoPolicy::Echo => {
                                if !thinking_parts.is_empty() {
                                    // Any turn the model reasoned on must
                                    // round-trip its reasoning verbatim,
                                    // tool_calls or not.
                                    Some(thinking_parts.join(""))
                                } else if has_tool_calls {
                                    // No Thinking block at all: a tool_calls
                                    // turn still needs reasoning_content
                                    // present — V4 rejects the field being
                                    // missing there and accepts an empty
                                    // string (#4842).
                                    Some(String::new())
                                } else {
                                    None
                                }
                            }
                            ReasoningEchoPolicy::EmptyString if has_tool_calls => {
                                Some(String::new())
                            }
                            _ => None,
                        },
                    });
                }
                _ => {}
            }
        }

        let oai_tools: Vec<OaiTool> = request
            .tools
            .iter()
            .map(|t| OaiTool {
                tool_type: "function".to_string(),
                function: OaiToolDef {
                    name: t.name.clone(),
                    description: t.description.clone(),
                    parameters: librefang_types::tool::normalize_schema_for_provider(
                        &t.input_schema,
                        "openai",
                    ),
                },
            })
            .collect();

        strip_trailing_empty_assistant(&mut oai_messages, &request.model);

        // Guard: an empty message list would produce an unparseable API response
        // (typically "EOF while parsing a value at line 1 column 0").
        if oai_messages.is_empty() {
            return Err(LlmError::Api {
                status: 0,
                message: "Cannot send request with no messages — \
                          this usually means aggressive history trimming emptied \
                          the conversation"
                    .to_string(),
                code: None,
            });
        }

        let tool_choice = if oai_tools.is_empty() {
            None
        } else {
            Some(serde_json::json!("auto"))
        };

        let (mt, mct) = if uses_completion_tokens(&request.model) {
            (None, Some(request.max_tokens))
        } else {
            (Some(request.max_tokens), None)
        };

        let extra_body = request.extra_body.clone();

        let sampling_fixed = sampling_is_fixed(&request.model);
        let sampling = |value: Option<f32>| value.filter(|_| !sampling_fixed);
        let dialect = self.sampler_dialect;
        let top_k = request
            .top_k
            .filter(|_| !sampling_fixed && dialect.accepts_top_k());
        let min_p = sampling(request.min_p).filter(|_| dialect.accepts_min_p());
        let repeat = sampling(request.repeat_penalty);
        let (repeat_penalty, repetition_penalty) = match dialect.repeat_penalty_key() {
            Some(RepeatPenaltyKey::RepeatPenalty) => (repeat, None),
            Some(RepeatPenaltyKey::RepetitionPenalty) => (None, repeat),
            None => (None, None),
        };
        {
            use super::sampling::wide;
            // Everything the caller set that is not going out, for the "I set it and nothing changed" question.
            let dropped = |set: Option<f64>, sent: bool| set.filter(|_| !sent);
            super::sampling::log_dropped(
                "openai",
                &request.model,
                &[
                    ("top_p", dropped(wide(request.top_p), !sampling_fixed)),
                    (
                        "frequency_penalty",
                        dropped(wide(request.frequency_penalty), !sampling_fixed),
                    ),
                    (
                        "presence_penalty",
                        dropped(wide(request.presence_penalty), !sampling_fixed),
                    ),
                    ("top_k", dropped(wide(request.top_k), top_k.is_some())),
                    ("min_p", dropped(wide(request.min_p), min_p.is_some())),
                    (
                        "repeat_penalty",
                        dropped(
                            wide(request.repeat_penalty),
                            repeat_penalty.or(repetition_penalty).is_some(),
                        ),
                    ),
                ],
            );
        }

        // Per-provider reasoning translation (#7946, #8591). The mode reaching
        // here is already resolved (per-call > session > per-agent > global >
        // compiled default) — the kernel folds all layers into
        // `manifest.thinking` before building the `CompletionRequest`.
        let reasoning = reasoning_wire_fields(
            self.reasoning_wire_family(),
            echo_policy,
            request
                .thinking
                .as_ref()
                .and_then(|tc| tc.reasoning_effort.as_ref()),
            request.thinking.as_ref().map(|tc| tc.budget_tokens),
            self.reasoning_effort_rejected(&request.model),
            &request.reasoning_policy,
        );

        Ok(OaiRequest {
            model: request.model.clone(),
            messages: oai_messages,
            max_tokens: mt,
            max_completion_tokens: mct,
            temperature: if echo_policy == ReasoningEchoPolicy::EmptyString {
                // Kimi (EmptyString policy) with thinking disabled uses fixed
                // 0.6 for multi-turn compatibility.
                Some(0.6)
            } else if temperature_must_be_one(&request.model) {
                Some(1.0)
            } else if rejects_temperature(&request.model) {
                None
            } else {
                Some(request.temperature)
            },
            top_p: sampling(request.top_p),
            frequency_penalty: sampling(request.frequency_penalty),
            presence_penalty: sampling(request.presence_penalty),
            top_k,
            min_p,
            repeat_penalty,
            repetition_penalty,
            tools: oai_tools,
            tool_choice,
            stream: false,
            stream_options: None,
            // All three reasoning fields come from one resolver (#7946) so the
            // OpenRouter mutual-exclusion invariant is enforced in a single
            // place rather than implied by three independent conditionals.
            thinking: reasoning.thinking,
            reasoning_effort: reasoning.reasoning_effort,
            reasoning: reasoning.reasoning,
            response_format: request
                .response_format
                .as_ref()
                .and_then(oai_response_format),
            extra_body,
        })
    }
}

#[async_trait]
impl LlmDriver for OpenAIDriver {
    #[tracing::instrument(
        name = "llm.complete",
        skip_all,
        fields(provider = "openai", model = %request.model)
    )]
    async fn complete(
        &self,
        mut request: CompletionRequest,
    ) -> Result<CompletionResponse, LlmError> {
        // Moonshot/Kimi: upload images/files via /v1/files before building request
        if self.is_moonshot() {
            self.preprocess_moonshot_files(&mut request).await?;
        }
        self.preprocess_image_files(&mut request).await;
        let mut oai_request = self.build_request(&request)?;

        // Cross-process / cross-restart rate-limit guard. A previously
        // recorded 429 short-circuits before any HTTP work.
        let guard_provider = self.shared_guard_provider();
        let guard_key_id = self.shared_guard_key_id();
        crate::shared_rate_guard::pre_request_check(guard_provider, &guard_key_id, "OpenAI")?;

        // Set once a request carrying tools got a 500 / "internal error"; see `tool_unsupported_fallback`.
        let mut tool_server_error_seen = false;
        // Configurable in-driver retry cap (#10); default 3.
        let max_retries = self.max_retries;
        for attempt in 0..=max_retries {
            let url = match &self.url_query {
                Some(q) => format!("{}/chat/completions?{}", self.base_url, q),
                None => format!("{}/chat/completions", self.base_url),
            };
            debug!(url = %url, attempt, "Sending OpenAI API request");

            // Serialize to Value, then merge extra_body so extra params
            // override any standard field with the same name.
            let mut body =
                serde_json::to_value(&oai_request).map_err(|e| LlmError::Http(e.to_string()))?;
            merge_extra_body(&oai_request.extra_body, &mut body);

            let mut req_builder = self
                .client
                .post(&url)
                .header("content-type", "application/json")
                .json(&body);

            if !self.api_key.as_str().is_empty() {
                if self.use_api_key_header {
                    req_builder = req_builder.header("api-key", self.api_key.as_str());
                } else {
                    req_builder = req_builder
                        .header("authorization", format!("Bearer {}", self.api_key.as_str()));
                }
            }
            // Merge driver-level extra_headers with per-request caller-identity
            // (`x-librefang-*`) trace headers into a single HeaderMap. The
            // helper enforces validation (\r/\n/NUL → warn+skip) and gives
            // trace headers `insert` precedence so they replace any
            // same-named entries from `extra_headers` instead of duplicating
            // on the wire. See `build_custom_header_map` doc-comment.
            let mut custom_headers = build_custom_header_map(
                &self.extra_headers,
                &request,
                self.emit_caller_trace_headers,
            );
            add_perplexity_integration_header(&mut custom_headers, &url);
            add_trustedrouter_title_header(&mut custom_headers, &url);
            add_martllm_title_header(&mut custom_headers, &url);
            req_builder = req_builder.headers(custom_headers);
            // Per-request timeout takes priority; fall back to driver-level config,
            // then a 300 s default so the daemon never waits indefinitely.
            let timeout_secs = request
                .timeout_secs
                .or(self.request_timeout_secs)
                .unwrap_or(300);
            req_builder = req_builder.timeout(std::time::Duration::from_secs(timeout_secs));

            // #10: route transport-layer errors (connection refused, TLS,
            // read timeout) through the same attempt/backoff decision as 429
            // instead of returning immediately via `?`, so a single network
            // hiccup on the only configured provider no longer fails the turn.
            let resp = match req_builder.send().await {
                Ok(resp) => resp,
                Err(e) => {
                    if attempt < max_retries && crate::backoff::transport_error_is_retryable(&e) {
                        let delay = standard_retry_delay(attempt + 1, std::time::Duration::ZERO);
                        warn!(
                            error = %e,
                            delay_ms = delay.as_millis(),
                            "Transport error, retrying"
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    return Err(LlmError::Http(e.to_string()));
                }
            };

            let status = resp.status().as_u16();
            if status == 429 {
                if attempt < max_retries {
                    // Count the 429 and reuse its retry-after for the in-process backoff, but do not persist a lockout: nothing clears one except expiry, so a 429 we ride out here would still block this and every sibling process against a provider we are about to prove healthy.
                    let retry_after = crate::shared_rate_guard::note_429_from_headers(
                        guard_provider,
                        resp.headers(),
                    );
                    let delay = standard_retry_delay(attempt + 1, retry_after);
                    warn!(
                        status,
                        delay_ms = delay.as_millis(),
                        "Rate limited, retrying"
                    );
                    tokio::time::sleep(delay).await;
                    continue;
                }
                // Retries exhausted: persist the lockout (honors RPH > RPM > retry-after > 5min default precedence) so a restart and sibling processes observe it too.
                let retry_after = crate::shared_rate_guard::record_429_from_headers(
                    guard_provider,
                    &guard_key_id,
                    resp.headers(),
                    &format!("HTTP 429 from {}", self.base_url),
                );
                return Err(LlmError::RateLimited {
                    retry_after_ms: retry_after.as_millis().min(u64::MAX as u128) as u64,
                    message: None,
                });
            }

            if !resp.status().is_success() {
                let body = resp.text().await.unwrap_or_default();

                // Groq "tool_use_failed": model generated tool call in XML format.
                // Parse the failed_generation and convert to a proper tool call response.
                if status == 400 && body.contains("tool_use_failed") {
                    if let Some(response) = parse_groq_failed_tool_call(&body) {
                        warn!("Recovered tool call from Groq failed_generation");
                        return Ok(response);
                    }
                    // If parsing fails, retry on next attempt
                    if attempt < max_retries {
                        let delay = tool_use_retry_delay(attempt + 1);
                        warn!(
                            status,
                            attempt,
                            delay_ms = delay.as_millis(),
                            "tool_use_failed, retrying"
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                }

                // o-series / reasoning models: strip temperature if rejected
                if status == 400
                    && body.contains("temperature")
                    && body.contains("unsupported_parameter")
                    && oai_request.temperature.is_some()
                    && attempt < max_retries
                {
                    warn!(model = %oai_request.model, "Stripping temperature for this model");
                    oai_request.temperature = None;
                    // Small backoff before retrying so we don't tight-loop on a
                    // misconfigured request (100 ms × attempt, max ~300 ms).
                    tokio::time::sleep(std::time::Duration::from_millis(
                        100 * (attempt as u64 + 1),
                    ))
                    .await;
                    continue;
                }

                // A gateway that will not forward the reasoning control rejects the request before the model sees it (#7769).
                // Strip the field, remember the model so `build_request` omits it from here on, and retry — the same shape as the `temperature` strip above.
                // Both spellings are stripped (#7946): OpenRouter-routed bodies carry the nested `reasoning` object instead of top-level `reasoning_effort`, and a gateway in front of OpenRouter can reject that just as readily.
                if status == 400
                    && (oai_request.reasoning_effort.is_some() || oai_request.reasoning.is_some())
                    && crate::llm_driver::llm_errors::is_unsupported_reasoning_effort_error(&body)
                    && attempt < max_retries
                {
                    warn!(model = %oai_request.model, "Gateway rejected reasoning control, retrying without it");
                    oai_request.reasoning_effort = None;
                    oai_request.reasoning = None;
                    self.record_reasoning_effort_rejected(&oai_request.model);
                    // Same small backoff as the sibling parameter strips, so a
                    // misconfigured request cannot tight-loop.
                    tokio::time::sleep(std::time::Duration::from_millis(
                        100 * (attempt as u64 + 1),
                    ))
                    .await;
                    continue;
                }

                // GPT-5 / o-series: switch from max_tokens to max_completion_tokens.
                // Add a small backoff to avoid a tight retry loop (#3758).
                if status == 400
                    && body.contains("max_tokens")
                    && (body.contains("unsupported_parameter")
                        || body.contains("max_completion_tokens"))
                    && oai_request.max_tokens.is_some()
                    && attempt < max_retries
                {
                    let val = oai_request.max_tokens.unwrap();
                    warn!(model = %oai_request.model, "Switching to max_completion_tokens for this model");
                    oai_request.max_tokens = None;
                    oai_request.max_completion_tokens = Some(val);
                    // Backoff before retry: 100 ms × attempt number (capped by max_retries=3
                    // so the total extra wait is at most ~300 ms per switch attempt).
                    tokio::time::sleep(std::time::Duration::from_millis(
                        100 * (attempt as u64 + 1),
                    ))
                    .await;
                    continue;
                }

                // Auto-cap max_tokens when model rejects our value (e.g. Groq Maverick limit 8192)
                if status == 400 && body.contains("max_tokens") && attempt < max_retries {
                    let current = oai_request
                        .max_tokens
                        .or(oai_request.max_completion_tokens)
                        .unwrap_or(4096);
                    let cap = extract_max_tokens_limit(&body).unwrap_or(current / 2);
                    warn!(
                        old = current,
                        new = cap,
                        "Auto-capping max_tokens to model limit"
                    );
                    if oai_request.max_completion_tokens.is_some() {
                        oai_request.max_completion_tokens = Some(cap);
                    } else {
                        oai_request.max_tokens = Some(cap);
                    }
                    // Small backoff to prevent a tight retry loop.
                    tokio::time::sleep(std::time::Duration::from_millis(
                        100 * (attempt as u64 + 1),
                    ))
                    .await;
                    continue;
                }

                // Model doesn't support function calling — retry without tools
                // (e.g. GLM-5 on DashScope returns 500 "internal error" when tools are sent)
                if !oai_request.tools.is_empty() && attempt < max_retries {
                    match tool_unsupported_fallback(status, &body, tool_server_error_seen) {
                        ToolFallback::StripTools => {
                            warn!(
                                model = %oai_request.model,
                                status,
                                "Model may not support tools, retrying without tools"
                            );
                            oai_request.tools.clear();
                            oai_request.tool_choice = None;
                            // Small backoff to prevent a tight retry loop.
                            tokio::time::sleep(std::time::Duration::from_millis(
                                100 * (attempt as u64 + 1),
                            ))
                            .await;
                            continue;
                        }
                        ToolFallback::RetryWithTools => {
                            tool_server_error_seen = true;
                            let delay =
                                standard_retry_delay(attempt + 1, std::time::Duration::ZERO);
                            warn!(
                                model = %oai_request.model,
                                status,
                                delay_ms = delay.as_millis(),
                                "Server error with tools present, retrying with tools unchanged"
                            );
                            tokio::time::sleep(delay).await;
                            continue;
                        }
                        ToolFallback::None => {}
                    }
                }

                return Err(LlmError::Api {
                    status,
                    message: body,
                    code: None,
                });
            }

            // Extract and log rate limit headers before consuming the response body.
            if let Some(snap) = RateLimitSnapshot::from_headers(resp.headers()) {
                if snap.has_warning() {
                    warn!(
                        target: "librefang::rate_limit",
                        "OpenAI-compatible rate limit warning:\n{}",
                        snap.display()
                    );
                } else {
                    debug!(
                        target: "librefang::rate_limit",
                        "OpenAI-compatible rate limits OK:\n{}",
                        snap.display()
                    );
                }
            }

            let body = resp
                .text()
                .await
                .map_err(|e| LlmError::Http(e.to_string()))?;
            let raw_json: serde_json::Value =
                serde_json::from_str(&body).map_err(|e| LlmError::Parse(e.to_string()))?;
            let cached_prompt_tokens = raw_json
                .get("usage")
                .and_then(|u| u.get("prompt_tokens_details"))
                .and_then(|d| d.get("cached_tokens"))
                .and_then(|v| v.as_u64());
            let oai_response: OaiResponse =
                serde_json::from_value(raw_json).map_err(|e| LlmError::Parse(e.to_string()))?;

            let choice = oai_response
                .choices
                .into_iter()
                .next()
                .ok_or_else(|| LlmError::Parse("No choices in response".to_string()))?;

            let mut content = Vec::new();
            let mut tool_calls = Vec::new();

            // Capture reasoning_content from models that use a separate field
            // (DeepSeek-R1, Qwen3, etc. via LM Studio/Ollama)
            if let Some(ref reasoning) = choice.message.reasoning_content {
                if !reasoning.is_empty() {
                    debug!(
                        len = reasoning.len(),
                        "Captured reasoning_content from response"
                    );
                    content.push(ContentBlock::Thinking {
                        thinking: reasoning.clone(),
                        provider_metadata: None,
                    });
                }
            }

            if let Some(text) = choice.message.content {
                if !text.is_empty() {
                    // Extract <think>...</think> blocks that some local models
                    // embed directly in the content field.
                    let (cleaned, thinking) = extract_think_tags(&text);
                    if let Some(think_text) = thinking {
                        // Only add if we didn't already get reasoning_content
                        if choice.message.reasoning_content.is_none() {
                            content.push(ContentBlock::Thinking {
                                thinking: think_text,
                                provider_metadata: None,
                            });
                        }
                    }
                    if !cleaned.is_empty() {
                        content.push(ContentBlock::Text {
                            text: cleaned,
                            provider_metadata: None,
                        });
                    }
                }
            }

            // If we have reasoning but no text content and no tool calls,
            // synthesize a brief text block so the agent loop doesn't treat
            // this as an empty response. #8556: report the synthesis so the
            // loop delivers it as terminal instead of re-promoting it.
            let text_synthesized_from_thinking =
                synthesize_thinking_only_text(&mut content, choice.message.tool_calls.is_some());

            if let Some(calls) = choice.message.tool_calls {
                for call in calls {
                    let input: serde_json::Value = match parse_tool_args(&call.function.arguments) {
                        Ok(v) => ensure_object(v),
                        Err(e) => {
                            tracing::warn!(
                                tool = %call.function.name,
                                raw_args_len = call.function.arguments.len(),
                                error = %e,
                                "Malformed tool call arguments from LLM"
                            );
                            malformed_tool_input(&e, call.function.arguments.len())
                        }
                    };
                    content.push(ContentBlock::ToolUse {
                        id: call.id.clone(),
                        name: call.function.name.clone(),
                        input: input.clone(),
                        provider_metadata: None,
                    });
                    tool_calls.push(ToolCall {
                        id: call.id,
                        name: call.function.name,
                        input,
                    });
                }
            }

            let stop_reason =
                map_oai_finish_reason(choice.finish_reason.as_deref(), !tool_calls.is_empty());

            let usage = oai_response
                .usage
                .map(|u| {
                    // Single source of truth shared with the streaming path
                    // (see #3449). The metering layer already discounts
                    // `cache_read_input_tokens` to 10% of the input rate,
                    // which matches DeepSeek's published 1/10 cache pricing.
                    let nested = u
                        .prompt_tokens_details
                        .as_ref()
                        .map(|d| d.cached_tokens)
                        .unwrap_or(0);
                    TokenUsage {
                        input_tokens: u.prompt_tokens,
                        output_tokens: u.completion_tokens,
                        cache_creation_input_tokens: 0,
                        cache_read_input_tokens: pick_cache_read_tokens(
                            nested,
                            u.prompt_cache_hit_tokens,
                        ),
                    }
                })
                .unwrap_or_default();

            // Note: if the model returned content but usage is missing/zero
            // (common with local LLMs like LM Studio, Ollama), we leave
            // output_tokens as 0 to accurately reflect unknown usage rather
            // than reporting a fake count that would corrupt cost tracking.

            debug!(
                prompt_tokens = usage.input_tokens,
                completion_tokens = usage.output_tokens,
                cached_prompt_tokens = cached_prompt_tokens.unwrap_or(0),
                "OpenAI-compatible usage"
            );

            return Ok(CompletionResponse {
                text_synthesized_from_thinking,
                content,
                stop_reason,
                tool_calls,
                usage,
                actual_provider: None,
                actual_model: None,
            });
        }

        Err(LlmError::Api {
            status: 0,
            message: "Max retries exceeded".to_string(),
            code: None,
        })
    }

    #[tracing::instrument(
        name = "llm.stream",
        skip_all,
        fields(provider = "openai", model = %request.model)
    )]
    async fn stream(
        &self,
        mut request: CompletionRequest,
        tx: tokio::sync::mpsc::Sender<StreamEvent>,
    ) -> Result<CompletionResponse, LlmError> {
        // Moonshot/Kimi: upload images/files via /v1/files before building request
        if self.is_moonshot() {
            self.preprocess_moonshot_files(&mut request).await?;
        }
        self.preprocess_image_files(&mut request).await;
        let mut oai_request = self.build_request(&request)?;
        oai_request.stream = true;
        oai_request.stream_options = Some(serde_json::json!({"include_usage": true}));

        // Cross-process / cross-restart rate-limit guard (streaming path).
        let guard_provider = self.shared_guard_provider();
        let guard_key_id = self.shared_guard_key_id();
        crate::shared_rate_guard::pre_request_check(
            guard_provider,
            &guard_key_id,
            "OpenAI streaming",
        )?;

        // Set once a request carrying tools got a 500 / "internal error"; see `tool_unsupported_fallback`.
        let mut tool_server_error_seen = false;
        // Retry loop for the initial HTTP request
        // Configurable in-driver retry cap (#10); default 3.
        let max_retries = self.max_retries;
        for attempt in 0..=max_retries {
            let url = match &self.url_query {
                Some(q) => format!("{}/chat/completions?{}", self.base_url, q),
                None => format!("{}/chat/completions", self.base_url),
            };
            debug!(url = %url, attempt, "Sending OpenAI streaming request");

            // Serialize to Value, then merge extra_body so extra params
            // override any standard field with the same name.
            let mut body =
                serde_json::to_value(&oai_request).map_err(|e| LlmError::Http(e.to_string()))?;
            merge_extra_body(&oai_request.extra_body, &mut body);

            let mut req_builder = self
                .client
                .post(&url)
                .header("content-type", "application/json")
                .json(&body);

            if !self.api_key.as_str().is_empty() {
                if self.use_api_key_header {
                    req_builder = req_builder.header("api-key", self.api_key.as_str());
                } else {
                    req_builder = req_builder
                        .header("authorization", format!("Bearer {}", self.api_key.as_str()));
                }
            }
            // Merge driver-level extra_headers with per-request caller-identity
            // (`x-librefang-*`) trace headers into a single HeaderMap. Mirror
            // of the non-streaming path; see `build_custom_header_map` for
            // validation and precedence semantics.
            let mut custom_headers = build_custom_header_map(
                &self.extra_headers,
                &request,
                self.emit_caller_trace_headers,
            );
            add_perplexity_integration_header(&mut custom_headers, &url);
            add_trustedrouter_title_header(&mut custom_headers, &url);
            add_martllm_title_header(&mut custom_headers, &url);
            req_builder = req_builder.headers(custom_headers);
            // Per-request timeout takes priority; fall back to driver-level config,
            // then a 300 s default so the daemon never waits indefinitely.
            let timeout_secs = request
                .timeout_secs
                .or(self.request_timeout_secs)
                .unwrap_or(300);
            req_builder = req_builder.timeout(std::time::Duration::from_secs(timeout_secs));

            // #10: route transport-layer errors (connection refused, TLS,
            // read timeout) through the same attempt/backoff decision as 429
            // instead of returning immediately via `?`, so a single network
            // hiccup on the only configured provider no longer fails the turn.
            let resp = match req_builder.send().await {
                Ok(resp) => resp,
                Err(e) => {
                    if attempt < max_retries && crate::backoff::transport_error_is_retryable(&e) {
                        let delay = standard_retry_delay(attempt + 1, std::time::Duration::ZERO);
                        warn!(
                            error = %e,
                            delay_ms = delay.as_millis(),
                            "Transport error, retrying"
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    return Err(LlmError::Http(e.to_string()));
                }
            };

            let status = resp.status().as_u16();
            if status == 429 {
                if attempt < max_retries {
                    // Retry path: count the 429 without persisting a lockout that only expiry could clear.
                    let retry_after = crate::shared_rate_guard::note_429_from_headers(
                        guard_provider,
                        resp.headers(),
                    );
                    let delay = standard_retry_delay(attempt + 1, retry_after);
                    warn!(
                        status,
                        delay_ms = delay.as_millis(),
                        "Rate limited (stream), retrying"
                    );
                    tokio::time::sleep(delay).await;
                    continue;
                }
                let retry_after = crate::shared_rate_guard::record_429_from_headers(
                    guard_provider,
                    &guard_key_id,
                    resp.headers(),
                    &format!("HTTP 429 (stream) from {}", self.base_url),
                );
                return Err(LlmError::RateLimited {
                    retry_after_ms: retry_after.as_millis().min(u64::MAX as u128) as u64,
                    message: None,
                });
            }

            if !resp.status().is_success() {
                let body = resp.text().await.unwrap_or_default();

                // Groq "tool_use_failed": parse and recover (streaming path)
                if status == 400 && body.contains("tool_use_failed") {
                    if let Some(response) = parse_groq_failed_tool_call(&body) {
                        warn!("Recovered tool call from Groq failed_generation (stream)");
                        return Ok(response);
                    }
                    if attempt < max_retries {
                        let delay = tool_use_retry_delay(attempt + 1);
                        warn!(
                            status,
                            attempt,
                            delay_ms = delay.as_millis(),
                            "tool_use_failed (stream), retrying"
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                }

                // o-series / reasoning models: strip temperature if rejected
                if status == 400
                    && body.contains("temperature")
                    && body.contains("unsupported_parameter")
                    && oai_request.temperature.is_some()
                    && attempt < max_retries
                {
                    warn!(model = %oai_request.model, "Stripping temperature for this model (stream)");
                    oai_request.temperature = None;
                    tokio::time::sleep(std::time::Duration::from_millis(
                        100 * (attempt + 1) as u64,
                    ))
                    .await;
                    continue;
                }

                // A gateway that will not forward the reasoning control rejects the request before the model sees it (#7769).
                // Strip the field, remember the model so `build_request` omits it from here on, and retry — the same shape as the `temperature` strip above.
                // Both spellings are stripped (#7946): OpenRouter-routed bodies carry the nested `reasoning` object instead of top-level `reasoning_effort`, and a gateway in front of OpenRouter can reject that just as readily.
                if status == 400
                    && (oai_request.reasoning_effort.is_some() || oai_request.reasoning.is_some())
                    && crate::llm_driver::llm_errors::is_unsupported_reasoning_effort_error(&body)
                    && attempt < max_retries
                {
                    warn!(model = %oai_request.model, "Gateway rejected reasoning control, retrying without it (stream)");
                    oai_request.reasoning_effort = None;
                    oai_request.reasoning = None;
                    self.record_reasoning_effort_rejected(&oai_request.model);
                    // Same small backoff as the sibling parameter strips, so a
                    // misconfigured request cannot tight-loop.
                    tokio::time::sleep(std::time::Duration::from_millis(
                        100 * (attempt as u64 + 1),
                    ))
                    .await;
                    continue;
                }

                // GPT-5 / o-series: switch from max_tokens to max_completion_tokens.
                // Add a small backoff to avoid a tight retry loop (#3758).
                if status == 400
                    && body.contains("max_tokens")
                    && (body.contains("unsupported_parameter")
                        || body.contains("max_completion_tokens"))
                    && oai_request.max_tokens.is_some()
                    && attempt < max_retries
                {
                    let val = oai_request.max_tokens.unwrap();
                    warn!(model = %oai_request.model, "Switching to max_completion_tokens for this model (stream)");
                    oai_request.max_tokens = None;
                    oai_request.max_completion_tokens = Some(val);
                    tokio::time::sleep(std::time::Duration::from_millis(
                        100 * (attempt as u64 + 1),
                    ))
                    .await;
                    continue;
                }

                // Auto-cap max_tokens when model rejects our value (#3758: add backoff).
                if status == 400 && body.contains("max_tokens") && attempt < max_retries {
                    let current = oai_request
                        .max_tokens
                        .or(oai_request.max_completion_tokens)
                        .unwrap_or(4096);
                    let cap = extract_max_tokens_limit(&body).unwrap_or(current / 2);
                    warn!(old = current, new = cap, "Auto-capping max_tokens (stream)");
                    if oai_request.max_completion_tokens.is_some() {
                        oai_request.max_completion_tokens = Some(cap);
                    } else {
                        oai_request.max_tokens = Some(cap);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(
                        100 * (attempt as u64 + 1),
                    ))
                    .await;
                    continue;
                }

                // Provider doesn't support stream_options — retry without it
                if status == 400
                    && oai_request.stream_options.is_some()
                    && attempt < max_retries
                    && (body.contains("stream_options")
                        || body.contains("stream_option")
                        || body.contains("Unrecognized request argument"))
                {
                    warn!(model = %oai_request.model, "Stripping stream_options (unsupported by provider)");
                    oai_request.stream_options = None;
                    tokio::time::sleep(std::time::Duration::from_millis(
                        100 * (attempt + 1) as u64,
                    ))
                    .await;
                    continue;
                }

                // Model doesn't support function calling — retry without tools
                if !oai_request.tools.is_empty() && attempt < max_retries {
                    match tool_unsupported_fallback(status, &body, tool_server_error_seen) {
                        ToolFallback::StripTools => {
                            warn!(
                                model = %oai_request.model,
                                status,
                                "Model may not support tools (stream), retrying without tools"
                            );
                            oai_request.tools.clear();
                            oai_request.tool_choice = None;
                            tokio::time::sleep(std::time::Duration::from_millis(
                                100 * (attempt + 1) as u64,
                            ))
                            .await;
                            continue;
                        }
                        ToolFallback::RetryWithTools => {
                            tool_server_error_seen = true;
                            let delay =
                                standard_retry_delay(attempt + 1, std::time::Duration::ZERO);
                            warn!(
                                model = %oai_request.model,
                                status,
                                delay_ms = delay.as_millis(),
                                "Server error with tools present (stream), retrying with tools unchanged"
                            );
                            tokio::time::sleep(delay).await;
                            continue;
                        }
                        ToolFallback::None => {}
                    }
                }

                return Err(LlmError::Api {
                    status,
                    message: body,
                    code: None,
                });
            }

            // Extract and log rate limit headers before consuming the stream.
            if let Some(snap) = RateLimitSnapshot::from_headers(resp.headers()) {
                if snap.has_warning() {
                    warn!(
                        target: "librefang::rate_limit",
                        "OpenAI-compatible rate limit warning (stream):\n{}",
                        snap.display()
                    );
                } else {
                    debug!(
                        target: "librefang::rate_limit",
                        "OpenAI-compatible rate limits OK (stream):\n{}",
                        snap.display()
                    );
                }
            }

            // Parse the SSE stream
            let mut buffer = String::new();
            let mut text_content = String::new();
            let mut reasoning_content = String::new();
            // Filter <think>...</think> tags from streaming text deltas so they
            // don't leak through to the client as visible text.
            let mut think_filter = StreamingThinkFilter::new();
            // Track provider-indexed tool calls. Some compatible providers
            // deliver function metadata before the call ID, so emission is
            // deferred until both required fields are available.
            let mut tool_accum: Vec<StreamedToolCall> = Vec::new();
            let mut finish_reason: Option<String> = None;
            let mut usage = TokenUsage::default();
            let mut cached_prompt_tokens: u64 = 0;
            let mut chunk_count: u32 = 0;
            let mut sse_line_count: u32 = 0;
            let mut receiver_dropped = false;
            // Buffers partial UTF-8 codepoints across chunk boundaries (#3448).
            let mut utf8 = crate::utf8_stream::Utf8StreamDecoder::new();

            let mut byte_stream = resp.bytes_stream();
            while let Some(chunk_result) = byte_stream.next().await {
                if receiver_dropped {
                    tracing::debug!(
                        "streaming receiver dropped; cancelling OpenAI-compatible LLM stream"
                    );
                    break;
                }
                let chunk = chunk_result.map_err(|e| LlmError::Http(e.to_string()))?;
                chunk_count += 1;
                buffer.push_str(&utf8.decode(&chunk));

                // Process complete lines
                while let Some(pos) = buffer.find('\n') {
                    let line = buffer[..pos].trim_end().to_string();
                    buffer = buffer[pos + 1..].to_string();

                    if line.is_empty() || line.starts_with(':') {
                        continue;
                    }

                    sse_line_count += 1;
                    let data = match line.strip_prefix("data:") {
                        Some(d) => d.trim_start(),
                        None => continue,
                    };

                    if data == "[DONE]" {
                        continue;
                    }

                    let json: serde_json::Value = match serde_json::from_str(data) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };

                    // Extract usage if present (some providers send it in the last chunk)
                    if let Some(u) = json.get("usage") {
                        if let Some(pt) = u["prompt_tokens"].as_u64() {
                            usage.input_tokens = pt;
                        }
                        // Cache-read accounting goes through the same helper
                        // as the non-stream path so the two cannot diverge
                        // when a new provider adds a third shape (#3449).
                        let nested = u
                            .get("prompt_tokens_details")
                            .and_then(|d| d.get("cached_tokens"))
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        let deepseek = u
                            .get("prompt_cache_hit_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        let cached = pick_cache_read_tokens(nested, deepseek);
                        if cached > 0 {
                            usage.cache_read_input_tokens = cached;
                            cached_prompt_tokens = cached;
                        }
                        if let Some(ct) = u["completion_tokens"].as_u64() {
                            usage.output_tokens = ct;
                        }
                    }

                    // Terminal error frame delivered over an already-HTTP-200 SSE body.
                    // OpenAI-compatible providers (notably OpenRouter and Groq) send `data: {"error": {...}}` mid-stream instead of a non-2xx status.
                    // Such a frame carries no `choices`, so without this it hits `None => continue` below, the stream ends "successfully" with empty content, and no retry or failover engages — a recoverable provider error becomes a silent empty turn.
                    // Surface it as an Err instead (a bare `"error": null` on an otherwise-normal chunk is ignored).
                    if let Some(err) = json.get("error") {
                        // Extract whatever error signal the provider used — the shape varies across OpenAI-compatible providers (object, bare string, or rarely a bare number/array).
                        // Treat the frame as a *terminal* error only when it actually carries a signal: some providers include an `"error": null` (or an all-null object) on ordinary content chunks, and aborting on those would discard valid streamed content.
                        // Every `as_str()` extraction below is also filtered for emptiness, not just null, because a nested `error.message` / `error.code` / `error.type` of `""` is exactly as benign as the bare `"error": ""` case already excluded above and treating it as a signal would abort a valid stream that some providers pad with all-empty (rather than all-null) placeholder fields.
                        let message = err
                            .get("message")
                            .and_then(|m| m.as_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .or_else(|| {
                                // Bare string shape: only a non-empty string is a real signal, mirroring the null/all-null object exclusions above — some providers send `"error": ""` as a benign placeholder on an otherwise normal chunk.
                                err.as_str().filter(|s| !s.is_empty()).map(str::to_string)
                            });
                        let err_type = err
                            .get("type")
                            .and_then(|t| t.as_str())
                            .filter(|s| !s.is_empty());
                        // `code` may be a string ("rate_limit_exceeded"), a number (OpenRouter sends `429`), or — for a bare `"error": 429` — the error value itself.
                        let err_code: Option<String> = err
                            .get("code")
                            .and_then(|c| {
                                c.as_str()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .or_else(|| c.as_u64().map(|n| n.to_string()))
                            })
                            .or_else(|| err.as_u64().map(|n| n.to_string()));
                        // A bare non-empty number/array error value is a signal even though it exposes no message/code field.
                        let bare_scalar = matches!(err, serde_json::Value::Number(_))
                            || matches!(err, serde_json::Value::Array(a) if !a.is_empty());
                        if message.is_some()
                            || err_type.is_some()
                            || err_code.is_some()
                            || bare_scalar
                        {
                            let message =
                                message.unwrap_or_else(|| "provider error in stream".to_string());
                            let code = openai_stream_error_code(err_type, err_code.as_deref());
                            let status = status_for_stream_error_code(code);
                            warn!(
                                status,
                                error = %message,
                                "OpenAI-compatible provider sent a mid-stream error frame; surfacing as error"
                            );
                            return Err(LlmError::Api {
                                status,
                                message,
                                code,
                            });
                        }
                    }

                    let choices = match json["choices"].as_array() {
                        Some(c) => c,
                        None => continue,
                    };

                    for choice in choices {
                        let delta = &choice["delta"];

                        // Text content delta — route through think filter to
                        // strip <think>...</think> tags before they reach the client.
                        // Skip content when tool_calls are present in the same delta —
                        // some providers (e.g. kimi-k2 via nvidia-nim) echo tool call
                        // text in the content field, which would leak raw tool syntax
                        // to the user.
                        let has_tool_calls = delta["tool_calls"].is_array();
                        if let Some(text) = delta["content"].as_str() {
                            if !text.is_empty() && !has_tool_calls {
                                text_content.push_str(text);
                                for action in think_filter.process(text) {
                                    match action {
                                        FilterAction::EmitText(t) => {
                                            if tx
                                                .send(StreamEvent::TextDelta { text: t })
                                                .await
                                                .is_err()
                                            {
                                                receiver_dropped = true;
                                            }
                                        }
                                        FilterAction::EmitThinking(t) => {
                                            // Route think content the same way as
                                            // reasoning_content deltas.
                                            if tx
                                                .send(StreamEvent::ThinkingDelta { text: t })
                                                .await
                                                .is_err()
                                            {
                                                receiver_dropped = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Reasoning/thinking content delta (DeepSeek-R1 via official API or local servers, Qwen3, etc.)
                        if let Some(reasoning) = delta["reasoning_content"].as_str() {
                            if !reasoning.is_empty() {
                                reasoning_content.push_str(reasoning);
                                if tx
                                    .send(StreamEvent::ThinkingDelta {
                                        text: reasoning.to_string(),
                                    })
                                    .await
                                    .is_err()
                                {
                                    receiver_dropped = true;
                                }
                            }
                        } else if let Some(reasoning) = delta["reasoning"].as_str() {
                            // Fallback: Ollama and some local servers expose the reasoning
                            // field instead of reasoning_content.
                            if !reasoning.is_empty() {
                                reasoning_content.push_str(reasoning);
                                if tx
                                    .send(StreamEvent::ThinkingDelta {
                                        text: reasoning.to_string(),
                                    })
                                    .await
                                    .is_err()
                                {
                                    receiver_dropped = true;
                                }
                            }
                        }

                        // Tool call deltas
                        if let Some(calls) = delta["tool_calls"].as_array() {
                            for call in calls {
                                let idx = call["index"].as_u64().unwrap_or(0) as usize;
                                if idx >= MAX_STREAMED_TOOL_CALLS {
                                    warn!(
                                        index = idx,
                                        "Ignoring tool_call delta with out-of-range index"
                                    );
                                    continue;
                                }

                                // Grow to a sparse provider-supplied index in
                                // one allocation rather than one push per slot.
                                // Growth has to stay one-directional: `resize_with` also shrinks, so a delta for a lower index — a late `id`, a trailing `arguments` fragment, or two entries in one frame in descending order — would truncate the slots already accumulated above it and silently drop a parallel tool call the model asked for.
                                if tool_accum.len() < idx + 1 {
                                    tool_accum.resize_with(idx + 1, StreamedToolCall::default);
                                }

                                // ID (sent in first chunk for this tool)
                                if let Some(id) = call["id"].as_str() {
                                    tool_accum[idx].id = id.to_string();
                                }

                                if let Some(func) = call.get("function") {
                                    // Name (sent in first chunk)
                                    if let Some(name) = func["name"].as_str() {
                                        tool_accum[idx].name = name.to_string();
                                    }

                                    // Arguments delta
                                    if let Some(args) = func["arguments"].as_str() {
                                        tool_accum[idx].arguments.push_str(args);
                                    }
                                }

                                let accumulated = &mut tool_accum[idx];
                                if !accumulated.start_emitted
                                    && !accumulated.id.is_empty()
                                    && !accumulated.name.is_empty()
                                {
                                    if tx
                                        .send(StreamEvent::ToolUseStart {
                                            id: accumulated.id.clone(),
                                            name: accumulated.name.clone(),
                                        })
                                        .await
                                        .is_err()
                                    {
                                        receiver_dropped = true;
                                    } else {
                                        accumulated.start_emitted = true;
                                    }
                                }

                                if accumulated.start_emitted
                                    && accumulated.arguments_emitted < accumulated.arguments.len()
                                {
                                    let arguments = accumulated.arguments
                                        [accumulated.arguments_emitted..]
                                        .to_string();
                                    if tx
                                        .send(StreamEvent::ToolInputDelta { text: arguments })
                                        .await
                                        .is_err()
                                    {
                                        receiver_dropped = true;
                                    } else {
                                        accumulated.arguments_emitted = accumulated.arguments.len();
                                    }
                                }
                            }
                        }

                        // Finish reason
                        if let Some(fr) = choice["finish_reason"].as_str() {
                            finish_reason = Some(fr.to_string());
                        }
                    }
                }
            }

            // Drain any partial codepoint left in the decoder. In a clean
            // stream this is a no-op; only matters when the connection
            // was truncated mid-codepoint, in which case the trailing
            // bytes surface as U+FFFD instead of vanishing (#3448).
            buffer.push_str(&utf8.finish());

            if receiver_dropped {
                return Err(LlmError::Http("stream receiver dropped".to_string()));
            }

            // Flush any remaining buffered content from the think filter
            // (e.g. partial tag at stream end, or unclosed think block).
            for action in think_filter.flush() {
                match action {
                    FilterAction::EmitText(t) => {
                        if tx.send(StreamEvent::TextDelta { text: t }).await.is_err() {
                            return Err(LlmError::Http("stream receiver dropped".to_string()));
                        }
                    }
                    FilterAction::EmitThinking(t) => {
                        if tx
                            .send(StreamEvent::ThinkingDelta { text: t })
                            .await
                            .is_err()
                        {
                            return Err(LlmError::Http("stream receiver dropped".to_string()));
                        }
                    }
                }
            }

            // Log stream summary for diagnostics
            let has_complete_tool_call = tool_accum
                .iter()
                .any(|call| !call.id.is_empty() && !call.name.is_empty());
            let is_empty_stream = text_content.is_empty()
                && reasoning_content.is_empty()
                && !has_complete_tool_call
                && usage.input_tokens == 0
                && usage.output_tokens == 0;
            if is_empty_stream {
                warn!(
                    chunks = chunk_count,
                    sse_lines = sse_line_count,
                    finish = ?finish_reason,
                    buffer_remaining = buffer.len(),
                    "SSE stream returned empty: 0 content, 0 tokens — likely a silently failed request"
                );
                let error = LlmError::Http(
                    "OpenAI-compatible SSE stream ended without content, tool calls, or usage"
                        .to_string(),
                );
                if attempt < max_retries {
                    let delay = standard_retry_delay(attempt + 1, std::time::Duration::ZERO);
                    warn!(
                        attempt,
                        delay_ms = delay.as_millis(),
                        "Empty SSE stream, retrying"
                    );
                    tokio::time::sleep(delay).await;
                    continue;
                }
                return Err(error);
            } else {
                debug!(
                    chunks = chunk_count,
                    sse_lines = sse_line_count,
                    text_len = text_content.len(),
                    reasoning_len = reasoning_content.len(),
                    tool_count = tool_accum.len(),
                    finish = ?finish_reason,
                    input_tokens = usage.input_tokens,
                    output_tokens = usage.output_tokens,
                    buffer_remaining = buffer.len(),
                    "SSE stream completed"
                );
            }

            // Build the final response
            let mut content = Vec::new();
            let mut tool_calls = Vec::new();

            // Add reasoning/thinking content if present
            if !reasoning_content.is_empty() {
                content.push(ContentBlock::Thinking {
                    thinking: reasoning_content.clone(),
                    provider_metadata: None,
                });
            }

            if !text_content.is_empty() {
                // Extract <think>...</think> blocks from streamed text content
                let (cleaned, thinking) = extract_think_tags(&text_content);
                if let Some(think_text) = thinking {
                    // Only add if we didn't already get reasoning_content
                    if reasoning_content.is_empty() {
                        content.push(ContentBlock::Thinking {
                            thinking: think_text,
                            provider_metadata: None,
                        });
                    }
                }
                if !cleaned.is_empty() {
                    content.push(ContentBlock::Text {
                        text: cleaned,
                        provider_metadata: None,
                    });
                }
            }

            // If we have reasoning but no text content and no tool calls,
            // synthesize a brief text block so the agent loop doesn't treat
            // this as an empty response. #8556: report the synthesis so the
            // loop delivers it as terminal instead of re-promoting it.
            let text_synthesized_from_thinking =
                synthesize_thinking_only_text(&mut content, has_complete_tool_call);

            for call in &tool_accum {
                // Skip malformed tool calls (empty ID or name can happen if
                // streaming chunks arrive out of order or are dropped by proxy,
                // e.g. the GitHub Copilot proxy occasionally drops the function
                // name chunk). Replaying these to the API yields
                // "tool call must have a tool call ID and function name" errors.
                if call.id.is_empty() || call.name.is_empty() {
                    warn!(
                        tool_id = %call.id,
                        tool_name = %call.name,
                        "Skipping tool call with empty ID or name from streaming response"
                    );
                    continue;
                }
                let input: serde_json::Value = match parse_tool_args(&call.arguments) {
                    Ok(v) => ensure_object(v),
                    Err(e) => {
                        tracing::warn!(
                            tool = %call.name,
                            raw_args_len = call.arguments.len(),
                            error = %e,
                            "Malformed tool call arguments from LLM stream"
                        );
                        malformed_tool_input(&e, call.arguments.len())
                    }
                };
                content.push(ContentBlock::ToolUse {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    input: input.clone(),
                    provider_metadata: None,
                });
                tool_calls.push(ToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    input: input.clone(),
                });

                // Receiver-drop here is non-recoverable but we still build the
                // final response below so the caller (if present) gets it.
                let _ = tx
                    .send(StreamEvent::ToolUseEnd {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        input,
                    })
                    .await;
            }

            // If the upstream said "tool_calls" but we filtered them all
            // out (e.g. Copilot proxy dropped function-name chunks),
            // downgrade to EndTurn so the agent loop doesn't stage an
            // empty tool-use turn that nothing can execute. This is
            // streaming-specific — the non-stream path already filters
            // earlier — so it stays out of `map_oai_finish_reason`.
            let raw_finish = finish_reason.as_deref();
            let stop_reason = if matches!(raw_finish, Some("tool_calls")) && tool_calls.is_empty() {
                StopReason::EndTurn
            } else {
                map_oai_finish_reason(raw_finish, !tool_calls.is_empty())
            };

            debug!(
                prompt_tokens = usage.input_tokens,
                completion_tokens = usage.output_tokens,
                cached_prompt_tokens,
                "OpenAI-compatible usage (stream)"
            );

            // Best-effort: send ContentComplete even if the receiver dropped
            // mid-stream — the caller still needs the usage data to update
            // cost tracking.
            let _ = tx
                .send(StreamEvent::ContentComplete { stop_reason, usage })
                .await;

            return Ok(CompletionResponse {
                text_synthesized_from_thinking,
                content,
                stop_reason,
                tool_calls,
                usage,
                actual_provider: None,
                actual_model: None,
            });
        }

        Err(LlmError::Api {
            status: 0,
            message: "Max retries exceeded".to_string(),
            code: None,
        })
    }

    fn family(&self) -> crate::llm_driver::LlmFamily {
        crate::llm_driver::LlmFamily::OpenAi
    }
}

/// Extract `<think>...</think>` blocks from content text.
///
/// Some local LLMs (Qwen3, DeepSeek-R1) embed their reasoning directly in the
/// content field wrapped in `<think>` tags. This function separates the thinking
/// from the actual response text.
///
/// Returns `(cleaned_text, Option<thinking_text>)`.
fn extract_think_tags(text: &str) -> (String, Option<String>) {
    let mut thinking_parts = Vec::new();
    let mut cleaned = text.to_string();

    // Extract all <think>...</think> blocks (greedy within each block)
    while let Some(start) = cleaned.find("<think>") {
        if let Some(end) = cleaned.find("</think>") {
            let think_start = start + "<think>".len();
            if think_start <= end {
                let thought = cleaned[think_start..end].trim().to_string();
                if !thought.is_empty() {
                    thinking_parts.push(thought);
                }
                // Remove the entire <think>...</think> block
                cleaned = format!(
                    "{}{}",
                    &cleaned[..start],
                    &cleaned[end + "</think>".len()..]
                );
            } else {
                break;
            }
        } else {
            // Unclosed <think> tag — treat everything after as thinking
            let thought = cleaned[start + "<think>".len()..].trim().to_string();
            if !thought.is_empty() {
                thinking_parts.push(thought);
            }
            cleaned = cleaned[..start].to_string();
            break;
        }
    }

    let cleaned = cleaned.trim().to_string();
    if thinking_parts.is_empty() {
        (cleaned, None)
    } else {
        (cleaned, Some(thinking_parts.join("\n\n")))
    }
}

/// Push a synthesized summary text block when a response carries thinking but
/// no native text and no tool calls, returning `true` when it did.
///
/// The return value becomes `CompletionResponse::text_synthesized_from_thinking`
/// (#8556): the agent loop treats a synthesized answer as terminal rather than
/// re-promoting it into a tool call. `has_tool_calls` is passed separately
/// because both call sites build the tool-call blocks *after* this step (the
/// streaming path tracks them in `tool_accum`).
fn synthesize_thinking_only_text(content: &mut Vec<ContentBlock>, has_tool_calls: bool) -> bool {
    let has_text = content
        .iter()
        .any(|b| matches!(b, ContentBlock::Text { .. }));
    let has_thinking = content
        .iter()
        .any(|b| matches!(b, ContentBlock::Thinking { .. }));
    if !(has_thinking && !has_text && !has_tool_calls) {
        return false;
    }

    let thinking_text = content
        .iter()
        .find_map(|b| match b {
            ContentBlock::Thinking { thinking, .. } => Some(thinking.as_str()),
            _ => None,
        })
        .unwrap_or("");
    let summary = extract_thinking_summary(thinking_text);
    debug!(
        summary_len = summary.len(),
        "Synthesizing text from thinking-only response"
    );
    content.push(ContentBlock::Text {
        text: summary,
        provider_metadata: None,
    });
    true
}

/// Extract a usable summary from thinking-only output.
///
/// When a local model returns only thinking/reasoning with no actual response text,
/// we extract the last meaningful paragraph as a synthesized response rather than
/// showing "empty response" to the user.
fn extract_thinking_summary(thinking: &str) -> String {
    let trimmed = thinking.trim();
    if trimmed.is_empty() {
        return "[The model produced reasoning but no final answer. Try rephrasing your question.]"
            .to_string();
    }

    // Take the last non-empty paragraph (models usually conclude with their answer)
    let paragraphs: Vec<&str> = trimmed
        .split("\n\n")
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect();

    if let Some(last) = paragraphs.last() {
        // If the last paragraph is reasonably short, use it directly
        if last.len() <= 2000 {
            last.to_string()
        } else {
            // Take the last ~2000 bytes, snapped to a char boundary. A raw
            // byte index can land inside a multi-byte UTF-8 char (common for
            // non-ASCII reasoning) and panic; advance to the next boundary.
            let mut start = last.len() - 2000;
            while start < last.len() && !last.is_char_boundary(start) {
                start += 1;
            }
            last[start..].to_string()
        }
    } else {
        "[The model produced reasoning but no final answer. Try rephrasing your question.]"
            .to_string()
    }
}

/// Extract the max_tokens limit from an API error message.
/// Looks for patterns like: `must be less than or equal to \`8192\``
fn extract_max_tokens_limit(body: &str) -> Option<u32> {
    // Pattern: "must be <= `N`" or "must be less than or equal to `N`"
    let patterns = [
        "less than or equal to `",
        "must be <= `",
        "maximum value for `max_tokens` is `",
    ];
    for pat in &patterns {
        if let Some(idx) = body.find(pat) {
            let after = &body[idx + pat.len()..];
            let end = after
                .find('`')
                .or_else(|| after.find('"'))
                .unwrap_or(after.len());
            if let Ok(n) = after[..end].trim().parse::<u32>() {
                return Some(n);
            }
        }
    }
    None
}

/// Parse Groq's `tool_use_failed` error and extract tool calls from
/// `failed_generation`.
///
/// Some models (e.g. Llama 3.3) generate tool calls as XML: `<function=NAME ARGS></function>`
/// instead of the proper JSON format. Groq rejects these with `tool_use_failed` but includes
/// the raw generation. We parse it and construct a proper CompletionResponse.
fn parse_groq_failed_tool_call(body: &str) -> Option<CompletionResponse> {
    let json_body: serde_json::Value = serde_json::from_str(body).ok()?;
    let failed = json_body
        .pointer("/error/failed_generation")
        .and_then(|v| v.as_str())?;

    // Parse all tool calls from the failed generation.
    // Format: <function=tool_name{"arg":"val"}></function> or <function=tool_name {"arg":"val"}></function>
    let mut tool_calls = Vec::new();
    let mut remaining = failed;
    let mut truncated_function = false;

    while let Some(start) = remaining.find("<function=") {
        remaining = &remaining[start + 10..]; // skip "<function="
                                              // Find the end tag
        let Some(end) = remaining.find("</function>") else {
            truncated_function = true;
            break;
        };
        let mut call_content = &remaining[..end];
        remaining = &remaining[end + 11..]; // skip "</function>"

        // Strip trailing ">" from the XML opening tag close
        call_content = call_content.strip_suffix('>').unwrap_or(call_content);

        // Split into name and args: "tool_name{"arg":"val"}" or "tool_name {"arg":"val"}"
        let (name, args) = if let Some(brace_pos) = call_content.find('{') {
            let name = call_content[..brace_pos].trim();
            let args = &call_content[brace_pos..];
            (name, args)
        } else {
            // No args — just a tool name
            (call_content.trim(), "{}")
        };

        // Parse args as JSON Value
        let args_value: serde_json::Value = match parse_tool_args(args) {
            Ok(v) => ensure_object(v),
            Err(e) => {
                tracing::warn!(
                    tool = %name,
                    raw_args_len = args.len(),
                    error = %e,
                    "Malformed tool call arguments from Groq recovery"
                );
                malformed_tool_input(&e, args.len())
            }
        };

        tool_calls.push(ToolCall {
            id: format!("groq_recovered_{}", tool_calls.len()),
            name: name.to_string(),
            input: args_value,
        });
    }

    if tool_calls.is_empty() {
        if truncated_function {
            return None;
        }
        // No tool calls found — the model generated plain text but Groq rejected it.
        // Return it as a normal text response instead of failing.
        if !failed.trim().is_empty() {
            warn!("Recovering plain text from Groq failed_generation (no tool calls)");
            return Some(CompletionResponse {
                text_synthesized_from_thinking: false,
                content: vec![ContentBlock::Text {
                    text: failed.to_string(),
                    provider_metadata: None,
                }],
                tool_calls: vec![],
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 0,
                    output_tokens: 0,
                    ..Default::default()
                },
                actual_provider: None,
                actual_model: None,
            });
        }
        return None;
    }

    Some(CompletionResponse {
        text_synthesized_from_thinking: false,
        content: vec![],
        tool_calls,
        stop_reason: StopReason::ToolUse,
        usage: TokenUsage {
            input_tokens: 0,
            output_tokens: 0,
            ..Default::default()
        },
        actual_provider: None,
        actual_model: None,
    })
}

/// Ensure a `serde_json::Value` is an object.  OpenAI-compatible APIs expect
/// tool-call arguments to be a JSON object (`{}`), never `null`.
///
/// Handles several malformed-input scenarios that occur when models hallucinate
/// or return non-standard tool calls:
///
/// - `null` → `{}`
/// - A JSON string that parses as an object → use the parsed object
/// - Any other type (string, number, array, bool) → `{"raw_input": <value>}`
///   so the original value is preserved for debugging rather than silently lost.
pub(crate) fn ensure_object(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(_) => v,
        serde_json::Value::Null => serde_json::json!({}),
        serde_json::Value::String(ref s) => {
            // The model may return a JSON-encoded string instead of a proper
            // object — attempt to parse it.
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s) {
                if parsed.is_object() {
                    warn!("Tool input was a JSON string instead of an object, parsed successfully");
                    return parsed;
                }
            }
            warn!(value = %s, "Tool input was a non-parseable string, wrapping in raw_input");
            serde_json::json!({"raw_input": v})
        }
        other => {
            warn!(value = ?other, "Tool input was not an object, wrapping in raw_input");
            serde_json::json!({"raw_input": other})
        }
    }
}

/// Parse tool call arguments that may have trailing non-JSON content.
///
/// Thinking models (DeepSeek-R1, Qwen 3.5, etc.) sometimes append reasoning
/// tokens after the JSON object in the arguments buffer, producing strings like
/// `{"query": "x"}\n\nI'll now search...`. `serde_json::from_str` rejects this
/// with "trailing characters". This function finds the end of the first complete
/// `{...}` JSON object via brace-depth tracking and parses only that slice.
pub(crate) fn parse_tool_args(raw: &str) -> Result<serde_json::Value, serde_json::Error> {
    // No-argument tool calls: OpenAI streams `arguments: ""` (or omits the
    // field) for parameterless tools, and Anthropic can emit a `tool_use`
    // block with no `input_json_delta`. An empty string is a valid empty
    // object, not truncation — treat it as `{}` so the caller doesn't
    // mis-flag it via `malformed_tool_input`.
    if raw.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    // Fast path: the whole string is valid JSON.
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
        return Ok(v);
    }
    // Slow path: find the end of the first complete `{...}` block.
    let trimmed = raw.trim_start();
    if trimmed.starts_with('{') {
        let mut depth: i32 = 0;
        let mut in_string = false;
        let mut prev_backslash = false;
        for (i, ch) in trimmed.char_indices() {
            if prev_backslash {
                prev_backslash = false;
                continue;
            }
            match ch {
                '\\' if in_string => prev_backslash = true,
                '"' => in_string = !in_string,
                '{' if !in_string => depth += 1,
                '}' if !in_string => {
                    depth -= 1;
                    if depth == 0 {
                        let slice = &trimmed[..=i];
                        return serde_json::from_str::<serde_json::Value>(slice);
                    }
                }
                _ => {}
            }
        }
    }
    // Fall back to a full parse so the caller gets the original error.
    serde_json::from_str::<serde_json::Value>(raw)
}

/// Marker key embedded in tool input when the LLM's streamed JSON was truncated.
pub const TRUNCATED_ARGS_KEY: &str = "__args_truncated";

/// Build a tool input object for truncated/malformed JSON from the LLM.
///
/// Returns an object containing a truncation marker and the original parse
/// error so the tool can reject or handle incomplete arguments explicitly.
pub(crate) fn malformed_tool_input(
    error: &serde_json::Error,
    args_len: usize,
) -> serde_json::Value {
    serde_json::json!({
        TRUNCATED_ARGS_KEY: true,
        "__error": format!(
            "Tool call arguments were truncated ({} chars, parse error: {}). \
             The content was too large for a single response. \
             Try writing smaller content or splitting into multiple tool calls.",
            args_len, error
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perplexity_integration_header_is_sent_only_to_perplexity() {
        for (url, expected) in [
            ("https://api.perplexity.ai/chat/completions", true),
            ("https://API.Perplexity.AI/chat/completions", true),
            ("https://api.openai.com/v1/chat/completions", false),
            (
                "https://api.perplexity.ai.example.com/chat/completions",
                false,
            ),
            (
                "https://proxy.example.com/api.perplexity.ai/chat/completions",
                false,
            ),
            ("not a url", false),
        ] {
            let mut headers = reqwest::header::HeaderMap::new();
            add_perplexity_integration_header(&mut headers, url);
            assert_eq!(
                headers.get("X-Pplx-Integration").map(|v| v.as_bytes()),
                expected.then_some(&b"librefang"[..]),
                "{url}"
            );
        }
    }

    #[test]
    fn perplexity_integration_header_keeps_the_operators_value() {
        let extra = vec![("X-PPLX-Integration".to_string(), "my-app".to_string())];
        let mut headers = build_custom_header_map(&extra, &CompletionRequest::default(), false);
        add_perplexity_integration_header(
            &mut headers,
            "https://api.perplexity.ai/chat/completions",
        );
        let values: Vec<_> = headers.get_all("x-pplx-integration").iter().collect();
        assert_eq!(values, ["my-app"]);
    }

    #[test]
    fn trustedrouter_title_header_is_sent_only_to_trustedrouter() {
        for (url, expected) in [
            ("https://api.trustedrouter.com/v1/chat/completions", true),
            ("https://API.TrustedRouter.com/v1/chat/completions", true),
            ("https://openrouter.ai/api/v1/chat/completions", false),
            (
                "https://api.trustedrouter.com.example.com/v1/chat/completions",
                false,
            ),
            (
                "https://proxy.example.com/api.trustedrouter.com/chat/completions",
                false,
            ),
            ("not a url", false),
        ] {
            let mut headers = reqwest::header::HeaderMap::new();
            add_trustedrouter_title_header(&mut headers, url);
            assert_eq!(
                headers.get("X-Title").map(|v| v.as_bytes()),
                expected.then_some(&b"LibreFang"[..]),
                "{url}"
            );
        }
    }

    #[test]
    fn trustedrouter_title_header_keeps_the_operators_value() {
        let extra = vec![("X-Title".to_string(), "my-app".to_string())];
        let mut headers = build_custom_header_map(&extra, &CompletionRequest::default(), false);
        add_trustedrouter_title_header(
            &mut headers,
            "https://api.trustedrouter.com/v1/chat/completions",
        );
        let values: Vec<_> = headers.get_all("x-title").iter().collect();
        assert_eq!(values, ["my-app"]);
    }

    #[test]
    fn martllm_title_header_is_sent_only_to_martllm() {
        for (url, expected) in [
            ("https://api.martllm.com/v1/chat/completions", true),
            ("https://API.MartLLM.com/v1/chat/completions", true),
            ("https://api.trustedrouter.com/v1/chat/completions", false),
            (
                "https://api.martllm.com.example.com/v1/chat/completions",
                false,
            ),
            (
                "https://proxy.example.com/api.martllm.com/chat/completions",
                false,
            ),
            ("not a url", false),
        ] {
            let mut headers = reqwest::header::HeaderMap::new();
            add_martllm_title_header(&mut headers, url);
            assert_eq!(
                headers.get("X-Title").map(|v| v.as_bytes()),
                expected.then_some(&b"LibreFang"[..]),
                "{url}"
            );
        }
    }

    #[test]
    fn martllm_title_header_keeps_the_operators_value() {
        let extra = vec![("X-Title".to_string(), "my-app".to_string())];
        let mut headers = build_custom_header_map(&extra, &CompletionRequest::default(), false);
        add_martllm_title_header(&mut headers, "https://api.martllm.com/v1/chat/completions");
        let values: Vec<_> = headers.get_all("x-title").iter().collect();
        assert_eq!(values, ["my-app"]);
    }

    #[test]
    fn test_parse_tool_args_clean_json() {
        let v = parse_tool_args(r#"{"query":"hello","limit":5}"#).unwrap();
        assert_eq!(v["query"], "hello");
        assert_eq!(v["limit"], 5);
    }

    #[test]
    fn test_parse_tool_args_trailing_reasoning() {
        let raw = "{\"query\": \"TO-DO\", \"limit\": 10}\n\nI'll now search for the items.";
        let v = parse_tool_args(raw).unwrap();
        assert_eq!(v["query"], "TO-DO");
        assert_eq!(v["limit"], 10);
    }

    #[test]
    fn test_parse_tool_args_empty_object_with_trailing() {
        let raw = "{}\n\nsome reasoning text here";
        let v = parse_tool_args(raw).unwrap();
        assert!(v.as_object().unwrap().is_empty());
    }

    #[test]
    fn test_parse_tool_args_nested_object_with_trailing() {
        let raw = r#"{"a":{"b":1},"c":"d"} trailing text"#;
        let v = parse_tool_args(raw).unwrap();
        assert_eq!(v["c"], "d");
    }

    #[test]
    fn test_parse_tool_args_empty_string_is_empty_object() {
        // No-argument tool calls stream `arguments: ""` — must parse to `{}`,
        // not be mis-flagged as truncated/malformed.
        for raw in ["", "   ", "\n", "\t "] {
            let v = parse_tool_args(raw)
                .unwrap_or_else(|e| panic!("empty args {raw:?} should parse, got {e}"));
            assert!(
                v.as_object().map(|o| o.is_empty()).unwrap_or(false),
                "expected empty object for {raw:?}, got {v}"
            );
        }
    }

    #[test]
    fn test_openai_driver_creation() {
        let driver = OpenAIDriver::new("test-key".to_string(), "http://localhost".to_string());
        assert_eq!(driver.api_key.as_str(), "test-key");
    }

    // #3477: trailing slash on base_url must not produce "//chat/completions".
    #[test]
    fn test_openai_base_url_strips_trailing_slash() {
        let driver = OpenAIDriver::new("k".to_string(), "http://localhost:11434/v1/".to_string());
        assert_eq!(driver.base_url, "http://localhost:11434/v1");
        let multi = OpenAIDriver::new("k".to_string(), "http://localhost:11434/v1///".to_string());
        assert_eq!(multi.base_url, "http://localhost:11434/v1");
    }

    #[test]
    fn test_parse_groq_failed_tool_call() {
        let body = r#"{"error":{"message":"Failed to call a function.","type":"invalid_request_error","code":"tool_use_failed","failed_generation":"<function=web_fetch{\"url\": \"https://example.com\"}></function>\n"}}"#;
        let result = parse_groq_failed_tool_call(body);
        assert!(result.is_some());
        let resp = result.unwrap();
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].name, "web_fetch");
        assert!(resp.tool_calls[0]
            .input
            .to_string()
            .contains("https://example.com"));
    }

    #[test]
    fn test_parse_groq_failed_tool_call_with_space() {
        let body = r#"{"error":{"message":"Failed","type":"invalid_request_error","code":"tool_use_failed","failed_generation":"<function=shell_exec {\"command\": \"ls -la\"}></function>"}}"#;
        let result = parse_groq_failed_tool_call(body);
        assert!(result.is_some());
        let resp = result.unwrap();
        assert_eq!(resp.tool_calls[0].name, "shell_exec");
    }

    #[test]
    fn groq_recovery_keeps_complete_calls_before_a_truncated_call() {
        let body = r#"{"error":{"code":"tool_use_failed","failed_generation":"<function=web_fetch{\"url\":\"https://example.com\"}></function><function=shell_exec{\"command\":\"ls\"}"}}"#;
        let response = parse_groq_failed_tool_call(body).expect("first complete call must survive");

        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].name, "web_fetch");
    }

    #[test]
    fn test_ensure_object_null_becomes_empty_object() {
        assert_eq!(
            ensure_object(serde_json::Value::Null),
            serde_json::json!({})
        );
    }

    #[test]
    fn test_ensure_object_preserves_existing_object() {
        let obj = serde_json::json!({"key": "value"});
        assert_eq!(ensure_object(obj.clone()), obj);
    }

    // ----- rejects_temperature tests -----

    #[test]
    fn test_rejects_temperature_o1_models() {
        assert!(rejects_temperature("o1"));
        assert!(rejects_temperature("o1-mini"));
        assert!(rejects_temperature("o1-mini-2024-09-12"));
        assert!(rejects_temperature("o1-preview"));
        assert!(rejects_temperature("o1-preview-2024-09-12"));
    }

    #[test]
    fn test_rejects_temperature_o3_models() {
        assert!(rejects_temperature("o3"));
        assert!(rejects_temperature("o3-mini"));
        assert!(rejects_temperature("o3-mini-2025-01-31"));
        assert!(rejects_temperature("o3-pro"));
    }

    #[test]
    fn test_rejects_temperature_o4_models() {
        assert!(rejects_temperature("o4-mini"));
        assert!(rejects_temperature("o4-mini-2025-04-16"));
    }

    #[test]
    fn test_rejects_temperature_gpt5_mini() {
        assert!(rejects_temperature("gpt-5-mini"));
        assert!(rejects_temperature("gpt-5-mini-2025-08-07"));
        assert!(rejects_temperature("gpt5-mini"));
        assert!(rejects_temperature("GPT-5-MINI-2025-08-07"));
    }

    #[test]
    fn test_rejects_temperature_reasoning_suffix() {
        assert!(rejects_temperature("some-model-reasoning"));
        assert!(rejects_temperature("deepseek-r1-reasoning"));
    }

    #[test]
    fn test_does_not_reject_temperature_normal_models() {
        assert!(!rejects_temperature("gpt-4o"));
        assert!(!rejects_temperature("gpt-4o-mini"));
        assert!(!rejects_temperature("gpt-5"));
        assert!(!rejects_temperature("gpt-5-2025-06-01"));
        assert!(!rejects_temperature("plain-model-placeholder"));
        assert!(!rejects_temperature("llama-3.3-70b-versatile"));
        assert!(!rejects_temperature("deepseek-chat"));
    }

    // ----- uses_completion_tokens tests -----

    #[test]
    fn test_uses_completion_tokens_gpt5() {
        assert!(uses_completion_tokens("gpt-5"));
        assert!(uses_completion_tokens("gpt-5-mini"));
        assert!(uses_completion_tokens("gpt-5-mini-2025-08-07"));
        assert!(uses_completion_tokens("gpt5-mini"));
    }

    #[test]
    fn test_uses_completion_tokens_o_series() {
        assert!(uses_completion_tokens("o1"));
        assert!(uses_completion_tokens("o1-mini"));
        assert!(uses_completion_tokens("o3"));
        assert!(uses_completion_tokens("o3-mini"));
        assert!(uses_completion_tokens("o3-pro"));
        assert!(uses_completion_tokens("o4-mini"));
    }

    #[test]
    fn test_does_not_use_completion_tokens_normal_models() {
        assert!(!uses_completion_tokens("gpt-4o"));
        assert!(!uses_completion_tokens("gpt-4o-mini"));
        assert!(!uses_completion_tokens("llama-3.3-70b"));
    }

    // ----- extract_max_tokens_limit tests -----

    #[test]
    fn test_extract_max_tokens_limit() {
        let body = r#"max_tokens must be less than or equal to `8192`"#;
        assert_eq!(extract_max_tokens_limit(body), Some(8192));
    }

    #[test]
    fn test_extract_max_tokens_limit_no_match() {
        assert_eq!(extract_max_tokens_limit("some random error"), None);
    }

    // ----- extract_think_tags tests -----

    #[test]
    fn test_extract_think_tags_no_tags() {
        let (cleaned, thinking) = extract_think_tags("Hello world");
        assert_eq!(cleaned, "Hello world");
        assert!(thinking.is_none());
    }

    #[test]
    fn test_extract_think_tags_with_thinking() {
        let input = "<think>Let me reason about this...</think>The answer is 42.";
        let (cleaned, thinking) = extract_think_tags(input);
        assert_eq!(cleaned, "The answer is 42.");
        assert_eq!(thinking.unwrap(), "Let me reason about this...");
    }

    #[test]
    fn test_extract_think_tags_only_thinking() {
        let input = "<think>I need to think about this carefully.\n\nThe user wants to know about Rust.</think>";
        let (cleaned, thinking) = extract_think_tags(input);
        assert_eq!(cleaned, "");
        assert!(thinking.is_some());
        assert!(thinking.unwrap().contains("think about this carefully"));
    }

    #[test]
    fn test_extract_think_tags_multiple_blocks() {
        let input =
            "<think>First thought</think>Middle text<think>Second thought</think>Final text";
        let (cleaned, thinking) = extract_think_tags(input);
        assert_eq!(cleaned, "Middle textFinal text");
        let t = thinking.unwrap();
        assert!(t.contains("First thought"));
        assert!(t.contains("Second thought"));
    }

    #[test]
    fn test_extract_think_tags_unclosed() {
        let input = "Some text<think>unclosed thinking content";
        let (cleaned, thinking) = extract_think_tags(input);
        assert_eq!(cleaned, "Some text");
        assert_eq!(thinking.unwrap(), "unclosed thinking content");
    }

    // ----- extract_thinking_summary tests -----

    #[test]
    fn test_extract_thinking_summary_empty() {
        let summary = extract_thinking_summary("");
        assert!(summary.contains("no final answer"));
    }

    #[test]
    fn test_extract_thinking_summary_single_paragraph() {
        let summary = extract_thinking_summary("The answer is 42.");
        assert_eq!(summary, "The answer is 42.");
    }

    #[test]
    fn test_extract_thinking_summary_multiple_paragraphs() {
        let input = "First I need to consider X.\n\nThen I should check Y.\n\nThe answer is 42.";
        let summary = extract_thinking_summary(input);
        assert_eq!(summary, "The answer is 42.");
    }

    #[test]
    fn test_extract_thinking_summary_long_multibyte_no_panic() {
        // A long final paragraph of multi-byte chars must not panic when the
        // 2000-byte cut lands inside a UTF-8 char. "好" is 3 bytes; 1500 of
        // them is 4500 bytes (> 2000), and 4500 - 2000 = 2500 is not a char
        // boundary.
        let long = "好".repeat(1500);
        let summary = extract_thinking_summary(&long);
        // Returned slice must still be valid UTF-8 (no panic, no torn char)
        // and bounded near the 2000-byte window.
        assert!(summary.len() <= 2000 + 3);
        assert!(summary.chars().all(|c| c == '好'));
    }

    // ----- reasoning_content deserialization test -----

    #[test]
    fn test_oai_response_message_with_reasoning_content() {
        let json =
            r#"{"content": null, "reasoning_content": "Let me think...", "tool_calls": null}"#;
        let msg: OaiResponseMessage = serde_json::from_str(json).unwrap();
        assert!(msg.content.is_none());
        assert_eq!(msg.reasoning_content.as_deref(), Some("Let me think..."));
    }

    #[test]
    fn test_oai_response_message_without_reasoning_content() {
        let json = r#"{"content": "Hello", "tool_calls": null}"#;
        let msg: OaiResponseMessage = serde_json::from_str(json).unwrap();
        assert_eq!(msg.content.as_deref(), Some("Hello"));
        assert!(msg.reasoning_content.is_none());
    }

    #[test]
    fn test_oai_response_message_null_content_null_reasoning() {
        let json = r#"{"content": null, "tool_calls": null}"#;
        let msg: OaiResponseMessage = serde_json::from_str(json).unwrap();
        assert!(msg.content.is_none());
        assert!(msg.reasoning_content.is_none());
    }

    // ----- is_deepseek_reasoner tests -----

    #[test]
    fn test_is_deepseek_reasoner() {
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        assert!(driver.is_deepseek_reasoner("deepseek-reasoner"));
        assert!(driver.is_deepseek_reasoner("deepseek-r1"));
        assert!(driver.is_deepseek_reasoner("DeepSeek-Reasoner"));
        assert!(driver.is_deepseek_reasoner("deepseek-r1-0528"));
        assert!(!driver.is_deepseek_reasoner("deepseek-chat"));
        assert!(!driver.is_deepseek_reasoner("deepseek-coder"));
        assert!(!driver.is_deepseek_reasoner("gpt-4o"));
    }

    /// Verify that reasoning_content is omitted (None) when building
    /// assistant messages for deepseek-reasoner, even if the blocks
    /// contain Thinking content.
    #[test]
    fn test_deepseek_reasoner_strips_reasoning_content_from_assistant_msg() {
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let model = "deepseek-reasoner";

        // Simulate building an assistant OaiMessage with tool_calls —
        // for deepseek-reasoner, reasoning_content must always be None.
        let has_tool_calls = true;
        let is_deepseek_r = driver.is_deepseek_reasoner(model);
        let reasoning_content = if is_deepseek_r {
            None
        } else if has_tool_calls && driver.kimi_needs_reasoning_content(model) {
            Some(String::new())
        } else {
            None
        };
        assert!(
            reasoning_content.is_none(),
            "deepseek-reasoner must never send reasoning_content on assistant messages"
        );
    }

    // ----- is_deepseek_v4_thinking_with_tools tests (#4842) -----

    #[test]
    fn test_is_deepseek_v4_thinking_with_tools_matches_v4_flash() {
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        assert!(driver.is_deepseek_v4_thinking_with_tools("deepseek-v4-flash"));
        assert!(driver.is_deepseek_v4_thinking_with_tools("DeepSeek-V4-Flash"));
        // Hypothetical pinned variants — substring match keeps us forward-
        // compatible with date-stamped releases like deepseek-v4-flash-0501.
        assert!(driver.is_deepseek_v4_thinking_with_tools("deepseek-v4-flash-0501"));
        // V4 Pro ALSO requires the echo: production returned deepseek
        // 400 "reasoning_content in the thinking mode must be passed back"
        // on multi-turn tool-call conversations. The #4842 "works
        // out-of-the-box" assumption was wrong.
        assert!(driver.is_deepseek_v4_thinking_with_tools("deepseek-v4-pro"));
        assert!(driver.is_deepseek_v4_thinking_with_tools("DeepSeek-V4-Pro"));
        assert!(driver.is_deepseek_v4_thinking_with_tools("deepseek-v4-pro-0501"));
    }

    #[test]
    fn test_is_deepseek_v4_thinking_with_tools_does_not_match_others() {
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        assert!(!driver.is_deepseek_v4_thinking_with_tools("deepseek-chat"));
        assert!(!driver.is_deepseek_v4_thinking_with_tools("deepseek-reasoner"));
        assert!(!driver.is_deepseek_v4_thinking_with_tools("deepseek-r1"));
        assert!(!driver.is_deepseek_v4_thinking_with_tools("gpt-4o"));
        assert!(!driver.is_deepseek_v4_thinking_with_tools("kimi-k2"));
    }

    /// #4842: V4 Flash assistant turns that contain `tool_calls` MUST round-trip
    /// the original `reasoning_content` (the thinking text) on subsequent
    /// requests, otherwise the DeepSeek API returns 400.
    #[test]
    fn test_deepseek_v4_flash_round_trips_reasoning_content_on_tool_calls() {
        use librefang_llm_driver::CompletionRequest;
        use librefang_types::message::{ContentBlock, Message, MessageContent, Role};

        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![
                ContentBlock::Thinking {
                    thinking: "Let me check the user's memory store first.".to_string(),
                    provider_metadata: None,
                },
                ContentBlock::ToolUse {
                    id: "call_abc".to_string(),
                    name: "memory_search".to_string(),
                    input: serde_json::json!({"query": "preferences"}),
                    provider_metadata: None,
                },
            ]),
            pinned: false,
            timestamp: None,
        };
        let req = CompletionRequest {
            model: "deepseek-v4-flash".to_string(),
            messages: std::sync::Arc::new(vec![assistant]),
            tools: std::sync::Arc::new(Vec::new()),
            max_tokens: 128,
            temperature: 0.7,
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
        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert_eq!(
            assistant_msg.reasoning_content.as_deref(),
            Some("Let me check the user's memory store first."),
            "V4 Flash MUST echo back reasoning_content on tool_calls turns"
        );
    }

    /// #4842: V4 Flash with a tool_calls turn that has no Thinking block must
    /// still emit `reasoning_content` (empty string). The API rejects requests
    /// where the field is missing on a tool_calls turn even when the model
    /// produced no thinking that turn.
    #[test]
    fn test_deepseek_v4_flash_emits_empty_reasoning_when_no_thinking_block() {
        use librefang_llm_driver::CompletionRequest;
        use librefang_types::message::{ContentBlock, Message, MessageContent, Role};

        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![ContentBlock::ToolUse {
                id: "call_xyz".to_string(),
                name: "shell_exec".to_string(),
                input: serde_json::json!({"command": "ls"}),
                provider_metadata: None,
            }]),
            pinned: false,
            timestamp: None,
        };
        let req = CompletionRequest {
            model: "deepseek-v4-flash".to_string(),
            messages: std::sync::Arc::new(vec![assistant]),
            tools: std::sync::Arc::new(Vec::new()),
            max_tokens: 128,
            temperature: 0.7,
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
        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert_eq!(
            assistant_msg.reasoning_content.as_deref(),
            Some(""),
            "V4 Flash tool_calls turn without thinking still needs the field present"
        );
    }

    /// V4 Flash assistant turns *without* tool_calls must ALSO carry their
    /// reasoning_content back once the request carries `tools` — the current
    /// DeepSeek contract requires the echo for every previous turn, "even for
    /// turns where the model did not perform a tool call", and the agent loop
    /// always sends its toolset. Dropping it here was invisible on the first
    /// tool loop and 400'd on the next user turn, once a text-only assistant
    /// turn sat in the history.
    #[test]
    fn test_deepseek_v4_flash_echoes_reasoning_on_text_only_turn() {
        use librefang_llm_driver::CompletionRequest;
        use librefang_types::message::{ContentBlock, Message, MessageContent, Role};

        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![
                ContentBlock::Thinking {
                    thinking: "thinking out loud".to_string(),
                    provider_metadata: None,
                },
                ContentBlock::Text {
                    text: "Hello!".to_string(),
                    provider_metadata: None,
                },
            ]),
            pinned: false,
            timestamp: None,
        };
        let req = CompletionRequest {
            model: "deepseek-v4-flash".to_string(),
            messages: std::sync::Arc::new(vec![assistant]),
            tools: std::sync::Arc::new(Vec::new()),
            max_tokens: 128,
            temperature: 0.7,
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
        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert_eq!(
            assistant_msg.reasoning_content.as_deref(),
            Some("thinking out loud"),
            "a text-only V4 Flash turn with a Thinking block must echo its \
             reasoning_content — the tools-carrying request rejects the omission"
        );
    }

    /// Production repro: the second user turn of a session whose first turn
    /// completed a tool cycle. The history holds a tool_calls assistant turn
    /// AND a text-only final-answer assistant turn; both carried Thinking
    /// blocks, and both must reach the wire with `reasoning_content` or
    /// DeepSeek answers 400 "The reasoning_content in the thinking mode must
    /// be passed back to the API."
    #[test]
    fn test_deepseek_v4_flash_echoes_reasoning_on_every_historical_turn() {
        use librefang_llm_driver::CompletionRequest;
        use librefang_types::message::{ContentBlock, Message, MessageContent, Role};
        use librefang_types::tool::ToolExecutionStatus;

        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());

        let assistant_with_tool = Message {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![
                ContentBlock::Thinking {
                    thinking: "I should read the file first.".to_string(),
                    provider_metadata: None,
                },
                ContentBlock::ToolUse {
                    id: "call_1".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({"path": "notes.md"}),
                    provider_metadata: None,
                },
            ]),
            pinned: false,
            timestamp: None,
        };
        let tool_result = Message {
            role: Role::User,
            content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".to_string(),
                tool_name: "read_file".to_string(),
                content: "3 notes".to_string(),
                is_error: false,
                status: ToolExecutionStatus::Completed,
                approval_request_id: None,
            }]),
            pinned: false,
            timestamp: None,
        };
        let assistant_final = Message {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![
                ContentBlock::Thinking {
                    thinking: "Now I can summarise the notes.".to_string(),
                    provider_metadata: None,
                },
                ContentBlock::Text {
                    text: "You have 3 notes.".to_string(),
                    provider_metadata: None,
                },
            ]),
            pinned: false,
            timestamp: None,
        };

        let req = CompletionRequest {
            model: "deepseek-v4-flash".to_string(),
            messages: std::sync::Arc::new(vec![
                Message::user("Please read my notes"),
                assistant_with_tool,
                tool_result,
                assistant_final,
                Message::user("Summarise them"),
            ]),
            tools: std::sync::Arc::new(Vec::new()),
            max_tokens: 128,
            temperature: 0.7,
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
        let oai = driver.build_request(&req).expect("build_request");
        let assistants: Vec<_> = oai
            .messages
            .iter()
            .filter(|m| m.role == "assistant")
            .collect();
        assert_eq!(
            assistants.len(),
            2,
            "fixture must keep both assistant turns"
        );
        assert_eq!(
            assistants[0].reasoning_content.as_deref(),
            Some("I should read the file first."),
            "the tool_calls turn must keep echoing its reasoning"
        );
        assert_eq!(
            assistants[1].reasoning_content.as_deref(),
            Some("Now I can summarise the notes."),
            "the text-only turn must echo its reasoning too — DeepSeek rejects \
             the request when any previous turn's reasoning_content is missing"
        );
    }

    /// Guard against fabricating reasoning: a historical assistant turn with
    /// no Thinking block and no tool_calls has nothing to pass back, so the
    /// field stays absent. Only #4842's tool_calls fallback sends the empty
    /// string.
    #[test]
    fn test_deepseek_v4_flash_omits_reasoning_when_there_is_none() {
        use librefang_llm_driver::CompletionRequest;
        use librefang_types::message::{Message, Role};

        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let assistant = Message {
            role: Role::Assistant,
            content: librefang_types::message::MessageContent::Text("Plain reply".to_string()),
            pinned: false,
            timestamp: None,
        };
        let req = CompletionRequest {
            model: "deepseek-v4-flash".to_string(),
            messages: std::sync::Arc::new(vec![assistant]),
            tools: std::sync::Arc::new(Vec::new()),
            max_tokens: 128,
            temperature: 0.7,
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
        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert!(
            assistant_msg.reasoning_content.is_none(),
            "a turn with no Thinking block and no tool_calls has nothing to echo"
        );
    }

    /// Models other than V4 Flash / Kimi must NOT emit reasoning_content on
    /// historical turns — most providers reject the unknown field, and
    /// deepseek-reasoner explicitly rejects it.
    #[test]
    fn test_other_models_omit_reasoning_content_even_with_thinking_blocks() {
        use librefang_llm_driver::CompletionRequest;
        use librefang_types::message::{ContentBlock, Message, MessageContent, Role};

        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![
                ContentBlock::Thinking {
                    thinking: "private reasoning".to_string(),
                    provider_metadata: None,
                },
                ContentBlock::ToolUse {
                    id: "call_1".to_string(),
                    name: "noop".to_string(),
                    input: serde_json::json!({}),
                    provider_metadata: None,
                },
            ]),
            pinned: false,
            timestamp: None,
        };
        for model in ["deepseek-chat", "deepseek-reasoner", "gpt-4o"] {
            let req = CompletionRequest {
                model: model.to_string(),
                messages: std::sync::Arc::new(vec![assistant.clone()]),
                tools: std::sync::Arc::new(Vec::new()),
                max_tokens: 128,
                temperature: 0.7,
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
                reasoning_echo_policy: librefang_types::model_catalog::ReasoningEchoPolicy::default(
                ),

                ..Default::default()
            };
            let oai = driver.build_request(&req).expect("build_request");
            let assistant_msg = oai
                .messages
                .iter()
                .find(|m| m.role == "assistant")
                .expect("assistant message");
            assert!(
                assistant_msg.reasoning_content.is_none(),
                "{model}: must not echo reasoning_content on historical assistant turns"
            );
        }
    }

    // ----- Catalog ReasoningEchoPolicy override tests (#4842) -----
    //
    // These verify that an explicit policy on the request (sourced from the
    // catalog metadata) overrides the model-name substring fallback. Each
    // test uses a model name that the substring fallback would NOT match
    // (`mystery-*`), so the only way the driver can produce the expected
    // behaviour is by reading `request.reasoning_echo_policy`.

    fn build_catalog_policy_test_request(
        model: &str,
        policy: librefang_types::model_catalog::ReasoningEchoPolicy,
    ) -> librefang_llm_driver::CompletionRequest {
        use librefang_llm_driver::CompletionRequest;
        use librefang_types::message::{ContentBlock, Message, MessageContent, Role};
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![
                ContentBlock::Thinking {
                    thinking: "deliberation".to_string(),
                    provider_metadata: None,
                },
                ContentBlock::ToolUse {
                    id: "call_1".to_string(),
                    name: "noop".to_string(),
                    input: serde_json::json!({}),
                    provider_metadata: None,
                },
            ]),
            pinned: false,
            timestamp: None,
        };
        CompletionRequest {
            model: model.to_string(),
            messages: std::sync::Arc::new(vec![assistant]),
            tools: std::sync::Arc::new(Vec::new()),
            max_tokens: 128,
            temperature: 0.7,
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
            reasoning_echo_policy: policy,

            ..Default::default()
        }
    }

    // ── CompletionRequest.thinking → reasoning_effort (#6398) ──────────────

    /// A configured thinking budget must be requested on the wire.
    /// The stream path already parses `reasoning_content` deltas; without this opt-in, gateways that gate thinking behind `reasoning_effort` never produce them.
    #[test]
    fn thinking_budget_maps_to_reasoning_effort_on_the_wire() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());
        let mut req =
            build_catalog_policy_test_request("some-thinking-model", ReasoningEchoPolicy::None);
        req.thinking = Some(ThinkingConfig::default()); // budget_tokens: 10_000
        let oai = driver.build_request(&req).expect("build_request");
        assert_eq!(oai.reasoning_effort.as_deref(), Some("medium"));
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert_eq!(wire["reasoning_effort"], "medium");
    }

    /// No thinking config → the field must be absent from the wire, so backends that reject unknown/unsupported params are untouched.
    #[test]
    fn no_thinking_config_omits_reasoning_effort() {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());
        let req = build_catalog_policy_test_request("plain-model", ReasoningEchoPolicy::None);
        let oai = driver.build_request(&req).expect("build_request");
        assert_eq!(oai.reasoning_effort, None);
        let wire = serde_json::to_string(&oai).expect("serialize");
        assert!(!wire.contains("reasoning_effort"));
    }

    /// Budget buckets: below the anthropic-parity 1024 minimum is off; the boundaries between low / medium / high are stable.
    #[test]
    fn reasoning_effort_buckets_scale_with_budget() {
        assert_eq!(reasoning_effort_for_budget(0), None);
        assert_eq!(reasoning_effort_for_budget(1023), None);
        assert_eq!(reasoning_effort_for_budget(1024), Some("low"));
        assert_eq!(reasoning_effort_for_budget(4096), Some("low"));
        assert_eq!(reasoning_effort_for_budget(4097), Some("medium"));
        assert_eq!(reasoning_effort_for_budget(16384), Some("medium"));
        assert_eq!(reasoning_effort_for_budget(16385), Some("high"));
        assert_eq!(reasoning_effort_for_budget(u32::MAX), Some("high"));
    }

    /// Strip / Echo models (DeepSeek R1 / V4 families) reason by default, so a configured budget alone must not emit `reasoning_effort` to them — DeepSeek ignores `budget_tokens`, and the derived bucket would change the wire shape without changing the behaviour.
    /// An *explicit* `reasoning_effort` does reach V4 (#7946); see `deepseek_v4_direct_graded_modes_enable_thinking_with_effort`.
    #[test]
    fn strip_and_echo_policies_do_not_emit_reasoning_effort() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());
        for policy in [ReasoningEchoPolicy::Strip, ReasoningEchoPolicy::Echo] {
            let mut req = build_catalog_policy_test_request("deepseek-reasoner", policy);
            req.thinking = Some(ThinkingConfig::default());
            let oai = driver.build_request(&req).expect("build_request");
            assert_eq!(
                oai.reasoning_effort, None,
                "policy {policy:?} must not emit reasoning_effort"
            );
        }
    }

    /// Kimi's EmptyString policy disables thinking wire-side; the disable must win over a configured thinking budget.
    #[test]
    fn empty_string_policy_disable_wins_over_thinking_opt_in() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());
        let mut req =
            build_catalog_policy_test_request("kimi-k2.5", ReasoningEchoPolicy::EmptyString);
        req.thinking = Some(ThinkingConfig::default());
        let oai = driver.build_request(&req).expect("build_request");
        assert_eq!(oai.thinking, Some(serde_json::json!({"type": "disabled"})));
        assert_eq!(oai.reasoning_effort, None);
    }

    /// An explicit `extra_body.reasoning_effort` (ModelOverrides → extra_params) must override the budget-derived value on the merged body — user intent wins over the heuristic.
    #[test]
    fn extra_body_reasoning_effort_overrides_derived_value() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());
        let mut req =
            build_catalog_policy_test_request("some-thinking-model", ReasoningEchoPolicy::None);
        req.thinking = Some(ThinkingConfig::default()); // derives "medium"
        req.extra_body = Some(std::collections::BTreeMap::from([(
            "reasoning_effort".to_string(),
            serde_json::json!("high"),
        )]));
        let oai = driver.build_request(&req).expect("build_request");
        let mut wire = serde_json::to_value(&oai).expect("serialize");
        merge_extra_body(&oai.extra_body, &mut wire);
        assert_eq!(wire["reasoning_effort"], "high");
    }

    /// An `extra_body.reasoning_effort` override on an OpenRouter-routed
    /// request must clear the nested `reasoning` object `reasoning_wire_fields`
    /// already resolved, or the merged body carries both spellings —
    /// exactly the combination OpenRouter answers HTTP 400 to.
    #[test]
    fn extra_body_reasoning_effort_override_clears_the_nested_openrouter_spelling() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://openrouter.ai/api/v1".to_string());
        let mut req =
            build_catalog_policy_test_request("some-thinking-model", ReasoningEchoPolicy::None);
        req.thinking = Some(ThinkingConfig {
            reasoning_effort: Some(ReasoningMode::high()),
            ..Default::default()
        });
        req.extra_body = Some(std::collections::BTreeMap::from([(
            "reasoning_effort".to_string(),
            serde_json::json!("low"),
        )]));
        let oai = driver.build_request(&req).expect("build_request");
        assert_eq!(oai.reasoning, Some(serde_json::json!({"effort": "high"})));
        let mut wire = serde_json::to_value(&oai).expect("serialize");
        merge_extra_body(&oai.extra_body, &mut wire);
        assert_eq!(wire["reasoning_effort"], "low");
        assert!(
            wire.as_object().unwrap().get("reasoning").is_none(),
            "wire must not carry both reasoning controls: {wire:?}"
        );
    }

    /// An `extra_body` that supplies BOTH spellings has overridden both, so the
    /// merge must honour them rather than cancel them out.
    ///
    /// Removing each spelling because the other is present left the body with
    /// neither: the operator's explicit reasoning control vanished and the model
    /// silently ran at its provider default with nothing in the payload to
    /// explain why.
    #[test]
    fn extra_body_supplying_both_reasoning_spellings_keeps_both() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://openrouter.ai/api/v1".to_string());
        let mut req =
            build_catalog_policy_test_request("some-thinking-model", ReasoningEchoPolicy::None);
        req.thinking = Some(ThinkingConfig {
            reasoning_effort: Some(ReasoningMode::high()),
            ..Default::default()
        });
        req.extra_body = Some(std::collections::BTreeMap::from([
            ("reasoning_effort".to_string(), serde_json::json!("low")),
            (
                "reasoning".to_string(),
                serde_json::json!({"effort": "xhigh"}),
            ),
        ]));
        let oai = driver.build_request(&req).expect("build_request");
        let mut wire = serde_json::to_value(&oai).expect("serialize");
        merge_extra_body(&oai.extra_body, &mut wire);
        assert_eq!(wire["reasoning_effort"], "low");
        assert_eq!(wire["reasoning"], serde_json::json!({"effort": "xhigh"}));
    }

    // ── Per-agent / per-task reasoning mode → wire shape (#7946) ───────────
    //
    // These assert the serialized body, not just the struct, and every one of
    // them asserts what is ABSENT as well as what is present. The absences are
    // the load-bearing half: OpenRouter answers HTTP 400 to a payload carrying
    // both `reasoning_effort` and `reasoning.effort`, and OpenAI answers 400 to
    // `reasoning_effort: "none"`.

    /// A DeepSeek V4 request with `reasoning_effort = "none"` must carry the
    /// provider's explicit non-think toggle. Omitting the opt-in is not
    /// equivalent: V4 reasons by default, so "we did not ask" reads as "yes".
    #[test]
    fn deepseek_v4_direct_none_mode_disables_thinking_on_the_wire() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let mut req =
            build_catalog_policy_test_request("deepseek-v4-pro", ReasoningEchoPolicy::Echo);
        req.thinking = Some(ThinkingConfig {
            reasoning_effort: Some(ReasoningMode::none()),
            ..Default::default()
        });
        let oai = driver.build_request(&req).expect("build_request");
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert_eq!(wire["thinking"], serde_json::json!({"type": "disabled"}));
        assert!(
            wire.get("reasoning_effort").is_none(),
            "a disabled request must not also grade the effort: {wire}"
        );
        assert!(wire.get("reasoning").is_none(), "{wire}");
    }

    /// The three graded modes send `thinking: enabled` plus DeepSeek's own
    /// effort vocabulary — including `max`, which the pre-#7946 budget bucket
    /// could never reach.
    #[test]
    fn deepseek_v4_direct_graded_modes_enable_thinking_with_effort() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        for (mode, expected) in [
            (ReasoningMode::low(), "low"),
            (ReasoningMode::high(), "high"),
            (ReasoningMode::max(), "max"),
        ] {
            let mut req =
                build_catalog_policy_test_request("deepseek-v4-flash", ReasoningEchoPolicy::Echo);
            req.thinking = Some(ThinkingConfig {
                reasoning_effort: Some(mode.clone()),
                ..Default::default()
            });
            let oai = driver.build_request(&req).expect("build_request");
            let wire = serde_json::to_value(&oai).expect("serialize");
            assert_eq!(
                wire["thinking"],
                serde_json::json!({"type": "enabled"}),
                "mode {mode}"
            );
            assert_eq!(wire["reasoning_effort"], expected, "mode {mode}");
            assert!(
                wire.get("reasoning").is_none(),
                "direct DeepSeek must not use OpenRouter's nested form: {wire}"
            );
        }
    }

    /// Without an explicit mode a DeepSeek V4 body is byte-for-byte what it was
    /// before #7946 — no `thinking`, no `reasoning_effort` — even though a
    /// default `budget_tokens` is present. DeepSeek ignores `budget_tokens`, so
    /// deriving an effort from it would change the wire shape of every existing
    /// V4 request without changing what the model does.
    #[test]
    fn deepseek_v4_without_a_mode_keeps_the_pre_7946_wire_shape() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let mut req =
            build_catalog_policy_test_request("deepseek-v4-pro", ReasoningEchoPolicy::Echo);
        req.thinking = Some(ThinkingConfig::default()); // budget 10_000, no mode
        let oai = driver.build_request(&req).expect("build_request");
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert!(wire.get("thinking").is_none(), "{wire}");
        assert!(wire.get("reasoning_effort").is_none(), "{wire}");
        assert!(wire.get("reasoning").is_none(), "{wire}");
    }

    /// The same DeepSeek model behind OpenRouter takes the nested form, and
    /// `max` becomes OpenRouter's name for that rung, `xhigh`.
    #[test]
    fn openrouter_routed_deepseek_uses_the_nested_reasoning_object() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://openrouter.ai/api/v1".to_string());
        for (mode, expected) in [
            (ReasoningMode::none(), "none"),
            (ReasoningMode::low(), "low"),
            (ReasoningMode::high(), "high"),
            (ReasoningMode::max(), "xhigh"),
        ] {
            let mut req = build_catalog_policy_test_request(
                "openrouter/deepseek/deepseek-v4-pro",
                ReasoningEchoPolicy::Echo,
            );
            req.thinking = Some(ThinkingConfig {
                reasoning_effort: Some(mode.clone()),
                ..Default::default()
            });
            let oai = driver.build_request(&req).expect("build_request");
            let wire = serde_json::to_value(&oai).expect("serialize");
            assert_eq!(
                wire["reasoning"],
                serde_json::json!({"effort": expected}),
                "mode {mode}"
            );
            assert!(
                wire.get("reasoning_effort").is_none(),
                "OpenRouter 400s on a body carrying both spellings: {wire}"
            );
            assert!(
                wire.get("thinking").is_none(),
                "OpenRouter carries the gate inside `reasoning`, not a sibling `thinking`: {wire}"
            );
        }
    }

    /// With no explicit mode an OpenRouter body still gets the pre-#7946
    /// `budget_tokens` bucket — translated into the nested form, because that is
    /// the shape this endpoint accepts.
    #[test]
    fn openrouter_falls_back_to_the_budget_bucket_without_a_mode() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://openrouter.ai/api/v1".to_string());
        let mut req =
            build_catalog_policy_test_request("openrouter/qwen/qwen3", ReasoningEchoPolicy::None);
        req.thinking = Some(ThinkingConfig::default()); // budget 10_000 → "medium"
        let oai = driver.build_request(&req).expect("build_request");
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert_eq!(wire["reasoning"], serde_json::json!({"effort": "medium"}));
        assert!(wire.get("reasoning_effort").is_none(), "{wire}");
    }

    /// A plain OpenAI-compatible endpoint gets the top-level field. `max` is
    /// clamped to `high` because the OpenAI schema has no rung above it, and
    /// `none` is expressed by omission because OpenAI 400s on the literal.
    #[test]
    fn generic_openai_compatible_model_maps_modes_to_top_level_effort() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.openai.com/v1".to_string());
        for (mode, expected) in [
            (ReasoningMode::none(), None),
            (ReasoningMode::low(), Some("low")),
            (ReasoningMode::high(), Some("high")),
            (ReasoningMode::max(), Some("high")),
        ] {
            let mut req =
                build_catalog_policy_test_request("gpt-mystery", ReasoningEchoPolicy::None);
            req.thinking = Some(ThinkingConfig {
                reasoning_effort: Some(mode.clone()),
                ..Default::default()
            });
            let oai = driver.build_request(&req).expect("build_request");
            let wire = serde_json::to_value(&oai).expect("serialize");
            match expected {
                Some(e) => assert_eq!(wire["reasoning_effort"], e, "mode {mode}"),
                None => assert!(
                    wire.get("reasoning_effort").is_none(),
                    "mode {mode} must omit the field rather than send a literal \"none\": {wire}"
                ),
            }
            assert!(
                wire.get("reasoning").is_none(),
                "the nested form is OpenRouter-only: {wire}"
            );
        }
    }

    /// #8591: a token the model's catalog entry *declares* travels verbatim —
    /// the pre-#8591 folds do not apply to it. `max` is the load-bearing case:
    /// it is clamped to `high` only while the model declares nothing, because
    /// every pre-#8591 config pinning `max` was written against that clamp.
    /// The open-vocabulary rungs (`medium`, `minimal`, `xhigh`) are emitted
    /// as-is on every endpoint, because no legacy mapping ever existed for
    /// them — this is the level a gateway like Qwen sees now.
    #[test]
    fn generic_declared_tokens_travel_verbatim() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.openai.com/v1".to_string());
        let declared = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
        for token in ["minimal", "medium", "xhigh", "max"] {
            let mut req =
                build_catalog_policy_test_request("gpt-mystery", ReasoningEchoPolicy::None);
            req.reasoning_policy.supported_efforts =
                declared.iter().map(|s| (*s).to_string()).collect();
            req.thinking = Some(ThinkingConfig {
                reasoning_effort: Some(ReasoningMode::new(token).expect("token")),
                ..Default::default()
            });
            let oai = driver.build_request(&req).expect("build_request");
            let wire = serde_json::to_value(&oai).expect("serialize");
            assert_eq!(wire["reasoning_effort"], token, "declared token {token}");
            assert!(wire.get("reasoning").is_none(), "{wire}");
        }
    }

    /// #8591: the same open-vocabulary passthrough through OpenRouter's nested
    /// form, including `xhigh` — OpenRouter's own name for the top rung, now
    /// reachable by name rather than only as a fold of `max`.
    #[test]
    fn openrouter_declared_tokens_travel_verbatim() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://openrouter.ai/api/v1".to_string());
        let declared = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
        for token in ["minimal", "medium", "xhigh", "max"] {
            let mut req = build_catalog_policy_test_request(
                "openrouter/qwen/qwen3",
                ReasoningEchoPolicy::None,
            );
            req.reasoning_policy.supported_efforts =
                declared.iter().map(|s| (*s).to_string()).collect();
            req.thinking = Some(ThinkingConfig {
                reasoning_effort: Some(ReasoningMode::new(token).expect("token")),
                ..Default::default()
            });
            let oai = driver.build_request(&req).expect("build_request");
            let wire = serde_json::to_value(&oai).expect("serialize");
            assert_eq!(wire["reasoning"], serde_json::json!({"effort": token}));
            assert!(wire.get("reasoning_effort").is_none(), "{wire}");
        }
    }

    /// #8591: DeepSeek V4's direct dialect carries the gate plus the token
    /// verbatim **when the model declares it**. The open-vocabulary rungs
    /// (`medium`, `xhigh`, `minimal`) are emitted as asked on a declaring
    /// model, and constrained to the nearest legacy rung on an undeclared one
    /// (#8616 review) — V4 no longer receives a rung it never published just
    /// because a caller named it.
    #[test]
    fn deepseek_v4_direct_tokens_follow_the_declared_policy() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let declared = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
        for token in ["medium", "xhigh", "minimal"] {
            let mut req =
                build_catalog_policy_test_request("deepseek-v4-pro", ReasoningEchoPolicy::Echo);
            req.reasoning_policy.supported_efforts =
                declared.iter().map(|s| (*s).to_string()).collect();
            req.thinking = Some(ThinkingConfig {
                reasoning_effort: Some(ReasoningMode::new(token).expect("token")),
                ..Default::default()
            });
            let oai = driver.build_request(&req).expect("build_request");
            let wire = serde_json::to_value(&oai).expect("serialize");
            assert_eq!(
                wire["thinking"],
                serde_json::json!({"type": "enabled"}),
                "{token}"
            );
            assert_eq!(wire["reasoning_effort"], token);
            assert!(wire.get("reasoning").is_none(), "{wire}");
        }

        // Undeclared model: the newer rungs are coerced to the nearest legacy
        // rung, never forwarded.
        for (token, expected) in [("medium", "low"), ("xhigh", "high"), ("minimal", "low")] {
            let mut req =
                build_catalog_policy_test_request("deepseek-v4-pro", ReasoningEchoPolicy::Echo);
            req.thinking = Some(ThinkingConfig {
                reasoning_effort: Some(ReasoningMode::new(token).expect("token")),
                ..Default::default()
            });
            let oai = driver.build_request(&req).expect("build_request");
            let wire = serde_json::to_value(&oai).expect("serialize");
            assert_eq!(
                wire["reasoning_effort"], expected,
                "undeclared V4: {token} must be coerced, not sent verbatim"
            );
        }
    }

    /// #8591 coercion: with a declared set, a token outside it is mapped to
    /// the nearest supported rung (ties resolve downward, `xhigh` → `high`),
    /// and once the model declares an enum the `budget_tokens` bucket is never
    /// consulted — the two controls are never parallel. An undeclared model
    /// keeps the legacy clamp (`max` → `high`).
    #[test]
    fn declared_vocabulary_coerces_and_keeps_budget_out_of_the_request() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.openai.com/v1".to_string());
        let declared: Vec<String> = ["low", "high"].iter().map(|s| (*s).to_string()).collect();

        // xhigh is outside the declared set → coerced to the nearer of the two
        // (high), not dropped and not forwarded.
        let mut req = build_catalog_policy_test_request("gpt-mystery", ReasoningEchoPolicy::None);
        req.reasoning_policy.supported_efforts = declared.clone();
        req.thinking = Some(ThinkingConfig {
            budget_tokens: 0,
            reasoning_effort: Some(ReasoningMode::new("xhigh").unwrap()),
            stream_thinking: false,
        });
        let oai = driver.build_request(&req).expect("build_request");
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert_eq!(
            wire["reasoning_effort"], "high",
            "xhigh must be coerced to the nearest supported rung: {wire}"
        );

        // A budget-derived bucket is not consulted at all once the enum is
        // declared: with no explicit effort the field stays absent even though
        // the default 10_000-token budget would derive "medium".
        req.thinking = Some(ThinkingConfig::default());
        let oai = driver.build_request(&req).expect("build_request");
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert!(
            wire.get("reasoning_effort").is_none(),
            "an enum-declared model must not also get a budget-derived rung: {wire}"
        );

        // A declared token travels verbatim.
        req.thinking = Some(ThinkingConfig {
            budget_tokens: 0,
            reasoning_effort: Some(ReasoningMode::high()),
            stream_thinking: false,
        });
        let oai = driver.build_request(&req).expect("build_request");
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert_eq!(wire["reasoning_effort"], "high");

        // `none` on a model that forbids off → coerced to the lowest rung.
        req.reasoning_policy.off_allowed = false;
        req.thinking = Some(ThinkingConfig {
            budget_tokens: 0,
            reasoning_effort: Some(ReasoningMode::none()),
            stream_thinking: false,
        });
        let oai = driver.build_request(&req).expect("build_request");
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert_eq!(
            wire["reasoning_effort"], "low",
            "none must fall to the floor when the model cannot be switched off: {wire}"
        );

        // Empty declaration = undeclared model: the legacy clamp survives
        // (`max` → `high`), which is what pre-#8591 configs were written
        // against.
        req.reasoning_policy = Default::default();
        req.thinking = Some(ThinkingConfig {
            reasoning_effort: Some(ReasoningMode::max()),
            ..Default::default()
        });
        let oai = driver.build_request(&req).expect("build_request");
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert_eq!(wire["reasoning_effort"], "high");
    }

    /// #8591 coercion, V4 dialect: the thinking toggle stays (it is the
    /// model's on/off control, not a rung), and a token outside the declared
    /// set is coerced to the nearest rung instead of being attached verbatim.
    #[test]
    fn deepseek_v4_declared_vocabulary_coerces_the_effort_token() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let mut req =
            build_catalog_policy_test_request("deepseek-v4-pro", ReasoningEchoPolicy::Echo);
        req.reasoning_policy.supported_efforts = vec!["low".to_string(), "high".to_string()];
        req.thinking = Some(ThinkingConfig {
            reasoning_effort: Some(ReasoningMode::new("xhigh").unwrap()),
            ..Default::default()
        });
        let oai = driver.build_request(&req).expect("build_request");
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert_eq!(
            wire["reasoning_effort"], "high",
            "xhigh must be coerced, never forwarded: {wire}"
        );
        assert_eq!(wire["thinking"], serde_json::json!({"type": "enabled"}));

        req.thinking = Some(ThinkingConfig {
            reasoning_effort: Some(ReasoningMode::high()),
            ..Default::default()
        });
        let oai = driver.build_request(&req).expect("build_request");
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert_eq!(wire["reasoning_effort"], "high");
        assert_eq!(wire["thinking"], serde_json::json!({"type": "enabled"}));
    }

    /// #8616 + #8639: the catalog-declared policy path and the
    /// every-historical-turn echo must compose. The replayed text-only
    /// assistant turn keeps its Thinking block on the wire, and the requested
    /// `xhigh` is coerced into the declared set before it is attached to the
    /// V4 request.
    #[test]
    fn deepseek_v4_policy_coercion_and_full_history_echo_compose() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::message::{ContentBlock, Message, MessageContent, Role};
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let mut req =
            build_catalog_policy_test_request("deepseek-v4-pro", ReasoningEchoPolicy::Echo);
        // Text-only historical turn (no tool_calls) followed by the user turn
        // that triggers the replay, as in the #8639 production repro.
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![
                ContentBlock::Thinking {
                    thinking: "prior reasoning".to_string(),
                    provider_metadata: None,
                },
                ContentBlock::Text {
                    text: "done".to_string(),
                    provider_metadata: None,
                },
            ]),
            pinned: false,
            timestamp: None,
        };
        req.messages = std::sync::Arc::new(vec![assistant, Message::user("next")]);
        req.reasoning_policy.supported_efforts = vec!["low".to_string(), "high".to_string()];
        req.thinking = Some(ThinkingConfig {
            reasoning_effort: Some(ReasoningMode::new("xhigh").unwrap()),
            ..Default::default()
        });

        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert_eq!(
            assistant_msg.reasoning_content.as_deref(),
            Some("prior reasoning"),
            "Echo policy must still replay every historical turn's reasoning"
        );
        let wire = serde_json::to_value(&oai).expect("serialize");
        assert_eq!(
            wire["reasoning_effort"], "high",
            "xhigh must be coerced into the declared set: {wire}"
        );
        assert_eq!(wire["thinking"], serde_json::json!({"type": "enabled"}));
    }

    /// An explicit mode wins over the `budget_tokens` bucket. `budget_tokens:
    /// 10_000` alone derives `medium`; asking for `low` must send `low`.
    #[test]
    fn explicit_mode_wins_over_the_budget_bucket() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());
        let mut req = build_catalog_policy_test_request("mystery", ReasoningEchoPolicy::None);
        req.thinking = Some(ThinkingConfig {
            budget_tokens: 10_000,
            stream_thinking: false,
            reasoning_effort: Some(ReasoningMode::low()),
        });
        let oai = driver.build_request(&req).expect("build_request");
        assert_eq!(oai.reasoning_effort.as_deref(), Some("low"));
    }

    /// Kimi disables thinking wire-side so multi-turn `tool_calls` work without
    /// round-tripping `reasoning_content`. That is a correctness requirement,
    /// not a preference, so an explicit mode must not re-enable it.
    #[test]
    fn kimi_disable_wins_over_an_explicit_reasoning_effort() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());
        let mut req =
            build_catalog_policy_test_request("kimi-k2.5", ReasoningEchoPolicy::EmptyString);
        req.thinking = Some(ThinkingConfig {
            reasoning_effort: Some(ReasoningMode::max()),
            ..Default::default()
        });
        let oai = driver.build_request(&req).expect("build_request");
        assert_eq!(oai.thinking, Some(serde_json::json!({"type": "disabled"})));
        assert_eq!(oai.reasoning_effort, None);
        assert_eq!(oai.reasoning, None);
    }

    /// The #7769 negative cache suppresses BOTH spellings. An endpoint that has
    /// already answered 400 to a reasoning control for this model is not asked
    /// again in either dialect.
    #[test]
    fn a_rejected_reasoning_control_suppresses_both_spellings() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        for base_url in ["https://openrouter.ai/api/v1", "https://api.openai.com/v1"] {
            let driver = OpenAIDriver::new(String::new(), base_url.to_string());
            driver.record_reasoning_effort_rejected("picky-model");
            let mut req =
                build_catalog_policy_test_request("picky-model", ReasoningEchoPolicy::None);
            req.thinking = Some(ThinkingConfig {
                reasoning_effort: Some(ReasoningMode::high()),
                ..Default::default()
            });
            let oai = driver.build_request(&req).expect("build_request");
            assert_eq!(oai.reasoning_effort, None, "{base_url}");
            assert_eq!(oai.reasoning, None, "{base_url}");
        }
    }

    /// DeepSeek R1 has no wire toggle, so it must receive nothing in either
    /// dialect — including through OpenRouter, where the budget bucket would
    /// otherwise have started emitting a `reasoning.effort` it never got before
    /// #7946. R1 always reasons; the field would change the payload without
    /// changing the model.
    #[test]
    fn deepseek_r1_gets_no_reasoning_control_in_either_dialect() {
        use librefang_types::config::ThinkingConfig;
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        for base_url in [
            "https://openrouter.ai/api/v1",
            "https://api.deepseek.com/v1",
        ] {
            let driver = OpenAIDriver::new(String::new(), base_url.to_string());
            for mode in [
                None,
                Some(ReasoningMode::none()),
                Some(ReasoningMode::max()),
            ] {
                let mut req =
                    build_catalog_policy_test_request("deepseek-r1", ReasoningEchoPolicy::Strip);
                req.thinking = Some(ThinkingConfig {
                    reasoning_effort: mode.clone(),
                    ..Default::default()
                });
                let oai = driver.build_request(&req).expect("build_request");
                let wire = serde_json::to_value(&oai).expect("serialize");
                assert!(
                    wire.get("thinking").is_none(),
                    "{base_url} {mode:?}: {wire}"
                );
                assert!(
                    wire.get("reasoning_effort").is_none(),
                    "{base_url} {mode:?}: {wire}"
                );
                assert!(
                    wire.get("reasoning").is_none(),
                    "{base_url} {mode:?}: {wire}"
                );
            }
        }
    }

    /// The invariant, checked exhaustively rather than per-case: no payload the
    /// resolver can produce carries both `reasoning_effort` and
    /// `reasoning.effort`. OpenRouter answers HTTP 400 to one that does, and a
    /// future branch that sets the wrong pair would otherwise only surface as a
    /// production 400 on one provider.
    #[test]
    fn no_payload_ever_carries_both_reasoning_controls() {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let modes = [
            None,
            Some(ReasoningMode::none()),
            Some(ReasoningMode::low()),
            Some(ReasoningMode::high()),
            Some(ReasoningMode::max()),
        ];
        let policies = [
            ReasoningEchoPolicy::None,
            ReasoningEchoPolicy::Strip,
            ReasoningEchoPolicy::Echo,
            ReasoningEchoPolicy::EmptyString,
        ];
        let families = [ReasoningWireFamily::Direct, ReasoningWireFamily::OpenRouter];
        // Both states of the policy: undeclared (legacy compat path) and a
        // declared set with the full vocabulary, where coercion applies.
        let effort_policies = [
            librefang_types::config::ReasoningEffortPolicy::default(),
            librefang_types::config::ReasoningEffortPolicy {
                supported_efforts: ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                ..Default::default()
            },
        ];
        for family in families {
            for policy in policies {
                for mode in &modes {
                    for budget in [None, Some(0), Some(2_000), Some(10_000), Some(100_000)] {
                        for rejected in [false, true] {
                            for effort_policy in &effort_policies {
                                let f = reasoning_wire_fields(
                                    family,
                                    policy,
                                    mode.as_ref(),
                                    budget,
                                    rejected,
                                    effort_policy,
                                );
                                assert!(
                                    !(f.reasoning_effort.is_some() && f.reasoning.is_some()),
                                    "both reasoning controls set for {family:?}/{policy:?}/{mode:?}/{budget:?}/rejected={rejected}: {f:?}"
                                );
                                if family == ReasoningWireFamily::OpenRouter {
                                    assert!(
                                        f.reasoning_effort.is_none(),
                                        "OpenRouter must never use the top-level spelling: {f:?}"
                                    );
                                } else {
                                    assert!(
                                        f.reasoning.is_none(),
                                        "only OpenRouter uses the nested spelling: {f:?}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Catalog `Echo` policy on a model the substring fallback would NOT
    /// recognize must still produce the V4 Flash wire shape (echo thinking
    /// text on tool_calls turns).
    #[test]
    fn test_catalog_echo_policy_overrides_unmatched_substring() {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());
        let req =
            build_catalog_policy_test_request("mystery-thinking-model", ReasoningEchoPolicy::Echo);
        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert_eq!(
            assistant_msg.reasoning_content.as_deref(),
            Some("deliberation"),
            "catalog Echo policy must echo thinking text on tool_calls turn \
             even when model name doesn't match any substring rule"
        );
    }

    /// Catalog `Strip` policy on a model the substring fallback would NOT
    /// recognize must produce the R1 wire shape (omit reasoning_content,
    /// force non-null content).
    #[test]
    fn test_catalog_strip_policy_overrides_unmatched_substring() {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());
        let req = build_catalog_policy_test_request("mystery-reasoner", ReasoningEchoPolicy::Strip);
        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert!(
            assistant_msg.reasoning_content.is_none(),
            "catalog Strip policy must omit reasoning_content"
        );
    }

    /// Strip policy's *second* contract: force non-null `content` on
    /// historical assistant turns even when the turn carries no tool_calls
    /// and no text — DeepSeek-R1 rejects multi-turn requests where any
    /// historical assistant message has a null `content`. The shared
    /// [`build_catalog_policy_test_request`] helper produces a turn with
    /// tool_calls, which would route through the `has_tool_calls` branch
    /// and mask the Strip-specific forcing. This test uses a thinking-only
    /// assistant message followed by a user message (so the assistant
    /// turn isn't trailing and survives `strip_trailing_empty_assistant`),
    /// so the only path that can produce `content: Some("")` on the
    /// historical assistant is `force_nonnull_content`.
    #[test]
    fn test_catalog_strip_policy_forces_nonnull_content_without_tool_calls() {
        use librefang_llm_driver::CompletionRequest;
        use librefang_types::message::{ContentBlock, Message, MessageContent, Role};
        use librefang_types::model_catalog::ReasoningEchoPolicy;

        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![ContentBlock::Thinking {
                thinking: "deliberation".to_string(),
                provider_metadata: None,
            }]),
            pinned: false,
            timestamp: None,
        };
        let user_followup = Message {
            role: Role::User,
            content: MessageContent::Blocks(vec![ContentBlock::Text {
                text: "follow-up".to_string(),
                provider_metadata: None,
            }]),
            pinned: false,
            timestamp: None,
        };
        let make_req = |policy: ReasoningEchoPolicy| CompletionRequest {
            model: "mystery-reasoner".to_string(),
            messages: std::sync::Arc::new(vec![assistant.clone(), user_followup.clone()]),
            tools: std::sync::Arc::new(Vec::new()),
            max_tokens: 128,
            temperature: 0.7,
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
            reasoning_echo_policy: policy,

            ..Default::default()
        };
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());

        // Baseline: default `None` policy on the same fixture must leave
        // `content` null on the historical assistant. Without this
        // assertion the Strip branch below could pass coincidentally if
        // some unrelated branch were forcing non-null content for everyone.
        let baseline = driver
            .build_request(&make_req(ReasoningEchoPolicy::None))
            .expect("build_request");
        let baseline_assistant = baseline
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert!(
            baseline_assistant.content.is_none(),
            "default policy on a thinking-only historical assistant turn must \
             produce null content; got {:?}",
            baseline_assistant.content
        );
        assert!(
            baseline_assistant
                .tool_calls
                .as_ref()
                .is_none_or(|t| t.is_empty()),
            "fixture must not carry tool_calls — otherwise the has_tool_calls branch \
             would mask the Strip-specific content forcing"
        );

        // Strip policy on the same fixture must force `content: Some("")`
        // on the historical assistant turn.
        let strip = driver
            .build_request(&make_req(ReasoningEchoPolicy::Strip))
            .expect("build_request");
        let strip_assistant = strip
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert!(
            matches!(
                strip_assistant.content,
                Some(OaiMessageContent::Text(ref s)) if s.is_empty()
            ),
            "Strip policy must force non-null empty content on a historical \
             assistant turn even when text_parts is empty and there are no \
             tool_calls; got {:?}",
            strip_assistant.content
        );
    }

    /// Catalog `EmptyString` policy on a model the substring fallback would
    /// NOT recognize must produce the Kimi wire shape: empty-string
    /// reasoning_content on tool_calls turns + thinking disabled wire-side
    /// + temperature pinned to 0.6.
    ///
    /// The model name and base URL are deliberately picked to miss every
    /// substring rule (no `kimi`, no `moonshot`, no `deepseek-r1` /
    /// `-reasoner` / `-v4`), so the only path that can produce the Kimi
    /// wire shape is `request.reasoning_echo_policy` — proving the catalog
    /// override actually wins over the fallback rather than coincidentally
    /// agreeing with it.
    #[test]
    fn test_catalog_empty_string_policy_overrides_unmatched_substring() {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());
        let req = build_catalog_policy_test_request(
            "mystery-multi-turn-clone",
            ReasoningEchoPolicy::EmptyString,
        );
        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert_eq!(
            assistant_msg.reasoning_content.as_deref(),
            Some(""),
            "catalog EmptyString policy must send empty reasoning_content"
        );
        assert_eq!(
            oai.temperature,
            Some(0.6),
            "EmptyString policy must pin temperature to 0.6 for multi-turn compatibility"
        );
        assert_eq!(
            oai.thinking,
            Some(serde_json::json!({"type": "disabled"})),
            "EmptyString policy must disable thinking wire-side"
        );
    }

    /// Catalog `None` (the default) on a deepseek-v4-flash model name must
    /// fall back to substring detection and still produce the Echo wire
    /// shape — proves the fallback path is wired correctly.
    #[test]
    fn test_catalog_none_falls_back_to_substring_for_v4_flash() {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let req = build_catalog_policy_test_request("deepseek-v4-flash", ReasoningEchoPolicy::None);
        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert_eq!(
            assistant_msg.reasoning_content.as_deref(),
            Some("deliberation"),
            "default policy must fall back to substring; v4-flash → Echo"
        );
    }

    /// Catalog `None` on a `deepseek-reasoner` model name must fall back to
    /// substring detection and produce the R1 wire shape: omitted
    /// `reasoning_content`. Companion to the v4-flash fallback test;
    /// covers the Strip path of the substring fallback.
    #[test]
    fn test_catalog_none_falls_back_to_substring_for_deepseek_reasoner() {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let req = build_catalog_policy_test_request("deepseek-reasoner", ReasoningEchoPolicy::None);
        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert!(
            assistant_msg.reasoning_content.is_none(),
            "default policy must fall back to substring; deepseek-reasoner → Strip (omit)"
        );
    }

    /// Catalog `None` on a `kimi`-named model must fall back to substring
    /// detection and produce the Kimi wire shape: empty-string
    /// `reasoning_content` on tool_calls turns + temperature 0.6 +
    /// thinking disabled. Covers the EmptyString path of the substring
    /// fallback via the model-name branch (`model.contains("kimi")`).
    #[test]
    fn test_catalog_none_falls_back_to_substring_for_kimi_name() {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://example.com/v1".to_string());
        let req = build_catalog_policy_test_request("kimi-k2-instruct", ReasoningEchoPolicy::None);
        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert_eq!(
            assistant_msg.reasoning_content.as_deref(),
            Some(""),
            "default policy must fall back to substring; kimi-name → EmptyString"
        );
        assert_eq!(oai.temperature, Some(0.6));
        assert_eq!(oai.thinking, Some(serde_json::json!({"type": "disabled"})));
    }

    /// Catalog `None` on a non-kimi model name routed through a Moonshot
    /// base URL must fall back to substring detection via the host-based
    /// branch (`is_moonshot()`) and produce the Kimi wire shape — proves
    /// the fallback's host-aware branch still triggers post-refactor.
    #[test]
    fn test_catalog_none_falls_back_to_substring_for_moonshot_host() {
        use librefang_types::model_catalog::ReasoningEchoPolicy;
        let driver = OpenAIDriver::new(String::new(), "https://api.moonshot.cn/v1".to_string());
        let req = build_catalog_policy_test_request("mystery-model", ReasoningEchoPolicy::None);
        let oai = driver.build_request(&req).expect("build_request");
        let assistant_msg = oai
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant message");
        assert_eq!(
            assistant_msg.reasoning_content.as_deref(),
            Some(""),
            "default policy must fall back to substring via is_moonshot() host check"
        );
        assert_eq!(oai.temperature, Some(0.6));
        assert_eq!(oai.thinking, Some(serde_json::json!({"type": "disabled"})));
    }

    /// Verify that deepseek-reasoner assistant messages always get a non-null
    /// content field, even when text_parts is empty (thinking-only response).
    #[test]
    fn test_deepseek_reasoner_content_never_null() {
        let driver = OpenAIDriver::new(String::new(), "https://api.deepseek.com/v1".to_string());
        let model = "deepseek-reasoner";
        let is_deepseek_r = driver.is_deepseek_reasoner(model);
        let text_parts: Vec<String> = Vec::new(); // empty — thinking-only response
        let has_tool_calls = false;

        // Simulate the content field logic from complete()/stream()
        let content: Option<OaiMessageContent> = if text_parts.is_empty() {
            if has_tool_calls || is_deepseek_r {
                Some(OaiMessageContent::Text(String::new()))
            } else {
                None
            }
        } else {
            Some(OaiMessageContent::Text(text_parts.join("")))
        };

        assert!(
            content.is_some(),
            "deepseek-reasoner assistant messages must always have non-null content for multi-turn"
        );
    }

    /// #8556: the thinking-only synthesis helper reports that it synthesized
    /// text — the value the driver surfaces as
    /// `CompletionResponse::text_synthesized_from_thinking` — and does not
    /// when native text or tool calls are present.
    #[test]
    fn test_synthesize_thinking_only_text_reports_synthesis() {
        let thinking = ContentBlock::Thinking {
            thinking: "I should answer plainly.".to_string(),
            provider_metadata: None,
        };

        let mut content = vec![thinking.clone()];
        assert!(
            synthesize_thinking_only_text(&mut content, false),
            "thinking-only content must report synthesis"
        );
        assert!(
            content
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { .. })),
            "synthesis must push a Text block"
        );

        let mut with_text = vec![
            thinking.clone(),
            ContentBlock::Text {
                text: "native answer".to_string(),
                provider_metadata: None,
            },
        ];
        assert!(
            !synthesize_thinking_only_text(&mut with_text, false),
            "native text present → no synthesis"
        );

        let mut with_tools = vec![thinking];
        assert!(
            !synthesize_thinking_only_text(&mut with_tools, true),
            "tool calls present → no synthesis"
        );
    }

    #[test]
    fn test_ensure_object_null_becomes_empty() {
        assert_eq!(
            ensure_object(serde_json::Value::Null),
            serde_json::json!({})
        );
    }

    #[test]
    fn test_ensure_object_preserves_object() {
        let input = serde_json::json!({"query": "test"});
        assert_eq!(ensure_object(input.clone()), input);
    }

    #[test]
    fn test_ensure_object_parses_json_string() {
        let input = serde_json::json!(r#"{"query": "rust lang"}"#);
        assert_eq!(
            ensure_object(input),
            serde_json::json!({"query": "rust lang"})
        );
    }

    #[test]
    fn test_ensure_object_wraps_plain_string() {
        assert_eq!(
            ensure_object(serde_json::json!("plain text")),
            serde_json::json!({"raw_input": "plain text"})
        );
    }

    #[test]
    fn test_ensure_object_wraps_number() {
        assert_eq!(
            ensure_object(serde_json::json!(42)),
            serde_json::json!({"raw_input": 42})
        );
    }

    #[test]
    fn test_ensure_object_wraps_array() {
        assert_eq!(
            ensure_object(serde_json::json!([1, 2])),
            serde_json::json!({"raw_input": [1, 2]})
        );
    }

    #[test]
    fn test_ensure_object_string_with_json_array_wraps() {
        let input = serde_json::json!(r#"[1, 2, 3]"#);
        assert_eq!(
            ensure_object(input),
            serde_json::json!({"raw_input": "[1, 2, 3]"})
        );
    }

    #[test]
    fn test_oai_request_extra_body_merged_overrides_standard_field() {
        // extra_body is #[serde(skip_serializing)] — it does NOT appear in
        // the raw serde output.  In complete() / stream() we serialize to
        // Value first, then merge extra_body on top so it overrides any
        // standard field with the same name.  This test verifies the merge
        // logic directly.
        let mut extra = BTreeMap::new();
        extra.insert("temperature".to_string(), serde_json::json!(1.0));
        extra.insert("enable_memory".to_string(), serde_json::json!(true));

        let req = OaiRequest {
            model: "qwen3.6".to_string(),
            messages: vec![OaiMessage {
                role: "user".to_string(),
                content: Some(OaiMessageContent::Text("hello".to_string())),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            max_tokens: Some(4096),
            max_completion_tokens: None,
            temperature: Some(0.7),
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            top_k: None,
            min_p: None,
            repeat_penalty: None,
            repetition_penalty: None,
            tools: vec![],
            tool_choice: None,
            stream: false,
            stream_options: None,
            thinking: None,
            reasoning_effort: None,
            reasoning: None,
            response_format: None,
            extra_body: Some(extra),
        };

        // Use the exact merge logic used in complete() / stream().
        let mut body = serde_json::to_value(&req).unwrap();
        merge_extra_body(&req.extra_body, &mut body);

        // extra_body values should override standard fields
        assert_eq!(body.get("temperature").unwrap(), &serde_json::json!(1.0));
        assert_eq!(body.get("enable_memory").unwrap(), &serde_json::json!(true));
        // No duplicate keys — only ONE temperature
        let raw = body.to_string();
        assert_eq!(
            raw.matches("temperature").count(),
            1,
            "There should be exactly ONE temperature key after merge. Raw: {raw}"
        );
    }

    // Issue #5143 / #3298 — `extra_body` is merged into the wire request
    // body, which is part of the provider prompt-cache key. The merge MUST
    // produce a byte-identical body regardless of the order keys were
    // inserted. `extra_body` is now a `BTreeMap`, so the sorted iteration
    // order is a type-level guarantee; this test still pins byte equality
    // across two different insertion orders so the property cannot silently
    // regress, mirroring `mcp_summary_is_byte_identical_across_input_orders`.
    #[test]
    fn extra_body_merge_is_byte_identical_across_insertion_orders() {
        fn build(order: &[(&str, serde_json::Value)]) -> String {
            let mut extra = BTreeMap::new();
            for (k, v) in order {
                extra.insert((*k).to_string(), v.clone());
            }
            let req = OaiRequest {
                model: "qwen3.6".to_string(),
                messages: vec![OaiMessage {
                    role: "user".to_string(),
                    content: Some(OaiMessageContent::Text("hello".to_string())),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                }],
                max_tokens: Some(4096),
                max_completion_tokens: None,
                temperature: Some(0.7),
                top_p: None,
                frequency_penalty: None,
                presence_penalty: None,
                top_k: None,
                min_p: None,
                repeat_penalty: None,
                repetition_penalty: None,
                tools: vec![],
                tool_choice: None,
                stream: false,
                stream_options: None,
                thinking: None,
                reasoning_effort: None,
                reasoning: None,
                response_format: None,
                extra_body: Some(extra),
            };
            let mut body = serde_json::to_value(&req).unwrap();
            merge_extra_body(&req.extra_body, &mut body);
            serde_json::to_string(&body).unwrap()
        }

        // Same three keys, two different HashMap insertion orders.
        let a = build(&[
            ("aaa_param", serde_json::json!(1)),
            ("mmm_param", serde_json::json!("two")),
            ("zzz_param", serde_json::json!([3, 4])),
        ]);
        let b = build(&[
            ("zzz_param", serde_json::json!([3, 4])),
            ("aaa_param", serde_json::json!(1)),
            ("mmm_param", serde_json::json!("two")),
        ]);
        assert_eq!(
            a, b,
            "extra_body merge must yield a byte-identical request body across insertion orders (#5143)"
        );
        // And the merged keys must appear in sorted order in the body.
        let ai = a.find("aaa_param").unwrap();
        let mi = a.find("mmm_param").unwrap();
        let zi = a.find("zzz_param").unwrap();
        assert!(
            ai < mi && mi < zi,
            "merged extra_body keys must be in sorted order: {a}"
        );
    }

    /// A `CompletionRequest` with every typed sampling parameter set, for the #8290 wire tests.
    fn sampling_request(model: &str) -> librefang_llm_driver::CompletionRequest {
        librefang_llm_driver::CompletionRequest {
            model: model.to_string(),
            messages: std::sync::Arc::new(vec![librefang_types::message::Message::user("hi")]),
            max_tokens: 128,
            temperature: 0.7,
            top_p: Some(0.9),
            frequency_penalty: Some(0.5),
            presence_penalty: Some(-0.25),
            ..Default::default()
        }
    }

    /// The wire body exactly as `complete()` / `stream()` send it: serialized, then `extra_body` merged on top.
    fn sent_body(req: &librefang_llm_driver::CompletionRequest) -> serde_json::Value {
        let driver = OpenAIDriver::new(String::new(), "https://api.openai.com/v1".to_string());
        let oai = driver.build_request(req).expect("build_request");
        let mut body = serde_json::to_value(&oai).unwrap();
        merge_extra_body(&oai.extra_body, &mut body);
        body
    }

    /// #8290: the typed sampling parameters are top-level Chat Completions fields.
    #[test]
    fn sampling_params_are_top_level_fields() {
        let body = sent_body(&sampling_request("gpt-4o"));
        assert_eq!(body["top_p"], serde_json::json!(0.9_f32));
        assert_eq!(body["frequency_penalty"], serde_json::json!(0.5_f32));
        assert_eq!(body["presence_penalty"], serde_json::json!(-0.25_f32));
        assert_eq!(body["temperature"], serde_json::json!(0.7_f32));

        // Unset stays off the wire rather than serializing as null.
        let body = sent_body(&librefang_llm_driver::CompletionRequest {
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            ..sampling_request("gpt-4o")
        });
        for key in ["top_p", "frequency_penalty", "presence_penalty"] {
            assert!(body.get(key).is_none(), "{key}: {body}");
        }
    }

    /// Reasoning models reject the whole sampling set with a 400, and the Kimi K2 line errors on any non-default sampler.
    /// While these parameters travelled in `extra_body` they were forwarded to both unfiltered.
    #[test]
    fn sampling_params_are_dropped_for_models_with_fixed_sampling() {
        for model in ["o3-mini", "o1", "o4-mini", "gpt-5-mini", "kimi-k2.5"] {
            let body = sent_body(&sampling_request(model));
            for key in ["top_p", "frequency_penalty", "presence_penalty"] {
                assert!(body.get(key).is_none(), "{model} got {key}: {body}");
            }
        }
    }

    /// The wire body for `req` from a driver declared as `dialect`.
    fn sent_body_as(
        dialect: LocalSamplerDialect,
        req: &librefang_llm_driver::CompletionRequest,
    ) -> serde_json::Value {
        let driver = OpenAIDriver::new(String::new(), "http://127.0.0.1:8000/v1".to_string())
            .with_sampler_dialect(dialect);
        let oai = driver.build_request(req).expect("build_request");
        let mut body = serde_json::to_value(&oai).unwrap();
        merge_extra_body(&oai.extra_body, &mut body);
        body
    }

    /// A request with the three local-runtime samplers set (#8290 part 2).
    fn local_sampler_request(model: &str) -> librefang_llm_driver::CompletionRequest {
        librefang_llm_driver::CompletionRequest {
            top_k: Some(40),
            min_p: Some(0.05),
            repeat_penalty: Some(1.1),
            ..sampling_request(model)
        }
    }

    const LOCAL_SAMPLER_KEYS: [&str; 4] =
        ["top_k", "min_p", "repeat_penalty", "repetition_penalty"];

    /// #8290 part 2: `top_k` / `min_p` / `repeat_penalty` are not Chat Completions parameters, and `api.openai.com` answers an unknown body field with a 400.
    /// The default dialect — every provider that is not a known local runtime — sends none of them, while the standard samplers still go out.
    #[test]
    fn local_samplers_are_not_sent_to_a_standard_endpoint() {
        let body = sent_body(&local_sampler_request("gpt-4o"));
        for key in LOCAL_SAMPLER_KEYS {
            assert!(body.get(key).is_none(), "{key}: {body}");
        }
        assert_eq!(body["top_p"], serde_json::json!(0.9_f32));
    }

    /// llama.cpp's `llama-server` reads its native samplers on `/v1/chat/completions`, under llama.cpp's own names.
    #[test]
    fn llama_cpp_gets_top_k_min_p_and_repeat_penalty() {
        let body = sent_body_as(
            LocalSamplerDialect::LlamaCpp,
            &local_sampler_request("qwen3-8b"),
        );
        assert_eq!(body["top_k"], serde_json::json!(40));
        assert_eq!(body["min_p"], serde_json::json!(0.05_f32));
        assert_eq!(body["repeat_penalty"], serde_json::json!(1.1_f32));
        assert!(body.get("repetition_penalty").is_none(), "{body}");
    }

    /// LM Studio documents `top_k` and `repeat_penalty` on its OpenAI-compatible endpoint, and not `min_p`, so `min_p` is dropped rather than guessed at.
    #[test]
    fn lm_studio_gets_top_k_and_repeat_penalty_but_no_min_p() {
        let body = sent_body_as(
            LocalSamplerDialect::LmStudio,
            &local_sampler_request("qwen3-8b"),
        );
        assert_eq!(body["top_k"], serde_json::json!(40));
        assert_eq!(body["repeat_penalty"], serde_json::json!(1.1_f32));
        assert!(body.get("min_p").is_none(), "{body}");
        assert!(body.get("repetition_penalty").is_none(), "{body}");
    }

    /// vLLM spells the same penalty `repetition_penalty`; a `repeat_penalty` key would be ignored there, so the driver renames it and never sends both.
    #[test]
    fn vllm_gets_the_penalty_under_its_own_name() {
        let body = sent_body_as(
            LocalSamplerDialect::Vllm,
            &local_sampler_request("qwen3-8b"),
        );
        assert_eq!(body["top_k"], serde_json::json!(40));
        assert_eq!(body["min_p"], serde_json::json!(0.05_f32));
        assert_eq!(body["repetition_penalty"], serde_json::json!(1.1_f32));
        assert!(body.get("repeat_penalty").is_none(), "{body}");
    }

    /// OpenRouter documents all three, with the penalty under the `repetition_penalty` name, and ignores one the routed model lacks.
    /// Before the samplers were typed, a `top_k` in an OpenRouter agent's `[model]` table reached it through `extra_params`; the typed path has to keep sending it, because no other path is left.
    #[test]
    fn openrouter_gets_all_three_with_the_penalty_as_repetition_penalty() {
        let body = sent_body_as(
            LocalSamplerDialect::OpenRouter,
            &local_sampler_request("meta-llama/llama-3.3-70b-instruct"),
        );
        assert_eq!(body["top_k"], serde_json::json!(40));
        assert_eq!(body["min_p"], serde_json::json!(0.05_f32));
        assert_eq!(body["repetition_penalty"], serde_json::json!(1.1_f32));
        assert!(body.get("repeat_penalty").is_none(), "{body}");
    }

    /// The fixed-sampling gate from part 1 covers the new samplers too, whatever the dialect, and unset values stay off the wire.
    #[test]
    fn local_samplers_respect_fixed_sampling_and_unset() {
        for dialect in [
            LocalSamplerDialect::LlamaCpp,
            LocalSamplerDialect::LmStudio,
            LocalSamplerDialect::Vllm,
            LocalSamplerDialect::OpenRouter,
        ] {
            let body = sent_body_as(dialect, &local_sampler_request("o3-mini"));
            for key in LOCAL_SAMPLER_KEYS {
                assert!(
                    body.get(key).is_none(),
                    "{dialect:?} o3-mini got {key}: {body}"
                );
            }
            let body = sent_body_as(dialect, &sampling_request("qwen3-8b"));
            for key in LOCAL_SAMPLER_KEYS {
                assert!(
                    body.get(key).is_none(),
                    "{dialect:?} sent unset {key}: {body}"
                );
            }
        }
    }

    #[test]
    fn sampler_dialect_follows_the_provider_name() {
        assert_eq!(
            LocalSamplerDialect::for_provider("vllm"),
            LocalSamplerDialect::Vllm
        );
        assert_eq!(
            LocalSamplerDialect::for_provider("lmstudio"),
            LocalSamplerDialect::LmStudio
        );
        assert_eq!(
            LocalSamplerDialect::for_provider("openrouter"),
            LocalSamplerDialect::OpenRouter
        );
        for name in [
            "llamacpp",
            "llama.cpp",
            "llama-cpp",
            "llama_cpp",
            "llama-server",
            "LlamaCpp",
        ] {
            assert_eq!(
                LocalSamplerDialect::for_provider(name),
                LocalSamplerDialect::LlamaCpp,
                "{name}"
            );
        }
        for name in ["openai", "groq", "together", "azure-openai", "nvidia"] {
            assert_eq!(
                LocalSamplerDialect::for_provider(name),
                LocalSamplerDialect::Standard,
                "{name}"
            );
        }
    }

    /// `extra_params` stays the escape hatch: an explicit entry still wins over the typed value, as it does for every other standard field.
    #[test]
    fn extra_body_still_overrides_typed_sampling_params() {
        let mut extra = BTreeMap::new();
        extra.insert("top_p".to_string(), serde_json::json!(0.3));
        extra.insert("enable_memory".to_string(), serde_json::json!(true));
        let body = sent_body(&librefang_llm_driver::CompletionRequest {
            extra_body: Some(extra),
            ..sampling_request("qwen3.6")
        });
        assert_eq!(body["top_p"], serde_json::json!(0.3));
        assert_eq!(body["enable_memory"], serde_json::json!(true));
        assert_eq!(body.to_string().matches("\"top_p\"").count(), 1, "{body}");
    }

    #[test]
    fn test_oai_request_extra_body_none_skipped() {
        let req = OaiRequest {
            model: "test-model".to_string(),
            messages: vec![OaiMessage {
                role: "user".to_string(),
                content: Some(OaiMessageContent::Text("hi".to_string())),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            max_tokens: Some(100),
            max_completion_tokens: None,
            temperature: Some(0.5),
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            top_k: None,
            min_p: None,
            repeat_penalty: None,
            repetition_penalty: None,
            tools: vec![],
            tool_choice: None,
            stream: false,
            stream_options: None,
            thinking: None,
            reasoning_effort: None,
            reasoning: None,
            response_format: None,
            extra_body: None,
        };

        let json = serde_json::to_string(&req).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(parsed.get("extra_body").is_none());
    }

    fn make_msg(role: &str, content: Option<&str>, has_tool_calls: bool) -> OaiMessage {
        OaiMessage {
            role: role.to_string(),
            content: content.map(|c| OaiMessageContent::Text(c.to_string())),
            tool_calls: if has_tool_calls {
                Some(vec![OaiToolCall {
                    id: "call_1".to_string(),
                    call_type: "function".to_string(),
                    function: OaiFunction {
                        name: "test".to_string(),
                        arguments: "{}".to_string(),
                    },
                }])
            } else {
                None
            },
            tool_call_id: None,
            reasoning_content: None,
        }
    }

    #[test]
    fn test_strip_trailing_empty_assistant_non_claude_keeps_non_empty() {
        // For non-Claude models, a trailing assistant with non-empty text must be kept
        // (otherwise the agent loop would never terminate).
        let mut msgs = vec![
            make_msg("user", Some("hi"), false),
            make_msg("assistant", Some("hello there"), false),
        ];
        strip_trailing_empty_assistant(&mut msgs, "gpt-4o");
        assert_eq!(
            msgs.len(),
            2,
            "non-empty assistant should survive for non-Claude"
        );
    }

    #[test]
    fn test_strip_trailing_empty_assistant_non_claude_strips_empty() {
        let mut msgs = vec![
            make_msg("user", Some("hi"), false),
            make_msg("assistant", Some("   "), false),
            make_msg("assistant", None, false),
        ];
        strip_trailing_empty_assistant(&mut msgs, "gpt-4o");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].role, "user");
    }

    #[test]
    fn test_strip_trailing_empty_assistant_claude_strips_non_empty() {
        // Claude via Copilot: strip any trailing assistant without tool_calls,
        // even if it has non-empty text — Anthropic rejects assistant prefill.
        let mut msgs = vec![
            make_msg("user", Some("hi"), false),
            make_msg("assistant", Some("partial response"), false),
        ];
        strip_trailing_empty_assistant(&mut msgs, "claude-3-5-sonnet");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].role, "user");
    }

    #[test]
    fn test_strip_trailing_empty_assistant_keeps_tool_calls() {
        // Assistant messages with tool_calls are protocol-essential and must stay
        // for both Claude and non-Claude models.
        let mut claude_msgs = vec![
            make_msg("user", Some("hi"), false),
            make_msg("assistant", None, true),
        ];
        strip_trailing_empty_assistant(&mut claude_msgs, "claude-3-5-sonnet");
        assert_eq!(claude_msgs.len(), 2);

        let mut gpt_msgs = vec![
            make_msg("user", Some("hi"), false),
            make_msg("assistant", None, true),
        ];
        strip_trailing_empty_assistant(&mut gpt_msgs, "gpt-4o");
        assert_eq!(gpt_msgs.len(), 2);
    }

    #[test]
    fn test_strip_trailing_empty_assistant_claude_keeps_user_last() {
        let mut msgs = vec![
            make_msg("assistant", Some("earlier"), false),
            make_msg("user", Some("now"), false),
        ];
        strip_trailing_empty_assistant(&mut msgs, "claude-3-opus");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs.last().unwrap().role, "user");
    }

    /// DeepSeek reports cache hits as `usage.prompt_cache_hit_tokens` (a
    /// sibling of `prompt_tokens`), not under `prompt_tokens_details`.
    /// Without the explicit fallback the cache discount is silently dropped (#3449).
    #[test]
    fn test_oai_usage_parses_deepseek_prompt_cache_hit_tokens() {
        let raw = r#"{
            "prompt_tokens": 1000,
            "completion_tokens": 50,
            "prompt_cache_hit_tokens": 800,
            "prompt_cache_miss_tokens": 200
        }"#;
        let usage: OaiUsage = serde_json::from_str(raw).expect("parse usage");
        assert_eq!(usage.prompt_tokens, 1000);
        assert_eq!(usage.prompt_cache_hit_tokens, 800);
        // The driver routes `prompt_cache_hit_tokens` into
        // `TokenUsage.cache_read_input_tokens`, which the metering layer
        // already discounts to 10% of the input rate — matching DeepSeek's
        // published 1/10 cache pricing.
    }

    /// OpenAI / Azure use the nested `prompt_tokens_details.cached_tokens`
    /// path. Both forms must be parsed without one shadowing the other.
    #[test]
    fn test_oai_usage_parses_openai_nested_cached_tokens() {
        let raw = r#"{
            "prompt_tokens": 500,
            "completion_tokens": 40,
            "prompt_tokens_details": { "cached_tokens": 320 }
        }"#;
        let usage: OaiUsage = serde_json::from_str(raw).expect("parse usage");
        assert_eq!(
            usage.prompt_tokens_details.as_ref().unwrap().cached_tokens,
            320
        );
        assert_eq!(usage.prompt_cache_hit_tokens, 0);
    }

    /// Refusal mapping: `map_oai_finish_reason` is the production
    /// converter; both `complete()` and the streaming path delegate to
    /// it. Driving it directly here ensures a refactor that loses the
    /// `Some("content_filter")` arm cannot pass tests (#3450).
    #[test]
    fn map_oai_finish_reason_routes_content_filter_to_filtered() {
        assert_eq!(
            map_oai_finish_reason(Some("content_filter"), false),
            StopReason::ContentFiltered
        );
        // Even when tool calls were emitted, a content_filter finish
        // must outrank the tool_calls catch-all.
        assert_eq!(
            map_oai_finish_reason(Some("content_filter"), true),
            StopReason::ContentFiltered
        );
    }

    /// Sanity coverage for the rest of the mapping so a regression in
    /// any branch is observable from this one place.
    #[test]
    fn map_oai_finish_reason_handles_known_finish_reasons() {
        assert_eq!(
            map_oai_finish_reason(Some("stop"), false),
            StopReason::EndTurn
        );
        assert_eq!(
            map_oai_finish_reason(Some("tool_calls"), true),
            StopReason::ToolUse
        );
        assert_eq!(
            map_oai_finish_reason(Some("length"), false),
            StopReason::MaxTokens
        );
        // Unknown finish reasons fall back to tool-use vs end-turn
        // based on whether tool calls were actually emitted.
        assert_eq!(map_oai_finish_reason(None, false), StopReason::EndTurn);
        assert_eq!(map_oai_finish_reason(None, true), StopReason::ToolUse);
    }

    /// Keyless OpenAI-compatible servers must not share one persistent rate-limit lockout identity: a 429 from vLLM must not block an idle LM Studio fallback.
    #[test]
    fn shared_guard_key_id_separates_keyless_servers_by_base_url() {
        let vllm = OpenAIDriver::new(String::new(), "http://127.0.0.1:8000/v1".to_string());
        let lmstudio = OpenAIDriver::new(String::new(), "http://127.0.0.1:1234/v1".to_string());
        assert_eq!(
            vllm.shared_guard_provider(),
            lmstudio.shared_guard_provider()
        );
        assert_ne!(vllm.shared_guard_key_id(), lmstudio.shared_guard_key_id());
        assert_eq!(
            vllm.shared_guard_key_id(),
            OpenAIDriver::new(String::new(), "http://127.0.0.1:8000/v1".to_string())
                .shared_guard_key_id()
        );
        // Keyed drivers keep the plain key hash, so a lockout stays shared across every URL that bills the same key.
        let keyed = OpenAIDriver::new("sk-abc".to_string(), "http://127.0.0.1:8000/v1".to_string());
        assert_eq!(
            keyed.shared_guard_key_id(),
            crate::shared_rate_guard::key_id_hash("sk-abc")
        );
    }

    /// A 500 / "internal error" with tools present is retried with the tools unchanged first; only a repeat strips them, while an explicit 400 "does not support tools" strips at once.
    #[test]
    fn tool_unsupported_fallback_requires_explicit_or_repeated_signal() {
        let body500 = r#"{"error":{"message":"Internal server error"}}"#;
        assert_eq!(
            tool_unsupported_fallback(500, body500, false),
            ToolFallback::RetryWithTools
        );
        assert_eq!(
            tool_unsupported_fallback(500, body500, true),
            ToolFallback::StripTools
        );
        assert_eq!(
            tool_unsupported_fallback(503, r#"{"error":{"message":"Internal error"}}"#, false),
            ToolFallback::RetryWithTools
        );
        assert_eq!(
            tool_unsupported_fallback(400, "This model does not support tools", false),
            ToolFallback::StripTools
        );
        assert_eq!(
            tool_unsupported_fallback(400, "bad request", false),
            ToolFallback::None
        );
        assert_eq!(
            tool_unsupported_fallback(502, "bad gateway", true),
            ToolFallback::None
        );
    }

    /// A "stop" finish on a turn that carries tool_calls (LM Studio / llama.cpp / vLLM) must still run the tools.
    #[test]
    fn map_oai_finish_reason_stop_with_tool_calls_is_tool_use() {
        assert_eq!(
            map_oai_finish_reason(Some("stop"), true),
            StopReason::ToolUse
        );
    }

    /// Driving a real `OaiResponse` through `serde` and into the helper
    /// gives end-to-end coverage from the wire format to the
    /// `StopReason` the runtime reads — catches both serde drift
    /// (renamed field, wrong type) and mapping regressions.
    #[test]
    fn deserialized_oai_response_with_content_filter_yields_filtered_stop() {
        let raw = r#"{
            "id": "chatcmpl-x",
            "object": "chat.completion",
            "created": 0,
            "model": "gpt-test",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "" },
                "finish_reason": "content_filter"
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 0 }
        }"#;
        let response: OaiResponse =
            serde_json::from_str(raw).expect("parse content_filter response");
        let choice = response.choices.into_iter().next().expect("one choice");
        assert_eq!(
            map_oai_finish_reason(choice.finish_reason.as_deref(), false),
            StopReason::ContentFiltered
        );
    }

    /// Regression (#6251): the developer-loop aggregation notice that the
    /// compactor folds into the *first `ToolResult`'s `content`* must survive
    /// translation into the OpenAI wire format and reach the provider.
    ///
    /// This is the exact failure mode the original #6254 fix introduced: the
    /// notice was appended as a separate `ContentBlock::Text` *after* the
    /// `ToolResult` in the same user message. The OpenAI driver gates emission
    /// of accumulated text `parts` on `!has_tool_results`, so any `Text` block
    /// sharing a message with a `ToolResult` is silently dropped — the notice
    /// never reached OpenAI / Groq / Moonshot. Folding it into the `ToolResult`
    /// `content` string (the shape this test pins) survives instead.
    #[test]
    fn build_request_folds_dev_loop_notice_into_tool_result_content() {
        use librefang_types::message::Message;

        const NOTICE: &str =
            "[DEVELOPER LOOP AGGREGATED] 3 intermediate developer-tool step(s) elided during compaction (tools: file_write). The first and last steps are retained for context.";

        let driver = OpenAIDriver::new("k".to_string(), "https://api.openai.com/v1".to_string());
        let request = CompletionRequest {
            model: "gpt-4o-mini".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                    tool_use_id: "t0".to_string(),
                    tool_name: "file_write".to_string(),
                    content: format!("ok\n\n{NOTICE}"),
                    is_error: false,
                    status: Default::default(),
                    approval_request_id: None,
                }]),
                pinned: false,
                timestamp: None,
            }]),
            max_tokens: 256,
            ..Default::default()
        };

        let wire = driver.build_request(&request).expect("build");
        // The ToolResult becomes a role="tool" message; its content must carry
        // the notice verbatim.
        let tool_msg = wire
            .messages
            .iter()
            .find(|m| m.role == "tool")
            .expect("tool message present");
        let content = match tool_msg.content.as_ref().expect("content present") {
            OaiMessageContent::Text(t) => t.clone(),
            OaiMessageContent::Parts(_) => panic!("tool content should be a plain string"),
        };
        assert!(
            content.contains(NOTICE),
            "aggregation notice must reach the OpenAI wire payload, got: {content}"
        );
        // And it must survive full JSON serialization of the request body.
        let body = serde_json::to_string(&wire).expect("serialize request");
        assert!(
            body.contains("DEVELOPER LOOP AGGREGATED"),
            "notice must be present in the serialized OpenAI request body"
        );
    }

    /// Local images are read asynchronously before request construction.
    /// Running this on a current-thread runtime guards against reintroducing
    /// `block_in_place`, which panics on that runtime flavor.
    #[tokio::test(flavor = "current_thread")]
    async fn imagefile_preprocessing_works_on_current_thread_runtime() {
        use base64::Engine;
        use librefang_types::message::Message;
        use std::io::Write;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("img.png");
        let bytes: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 11, 22, 33];
        std::fs::File::create(&path)
            .and_then(|mut f| f.write_all(&bytes))
            .expect("write png");

        let driver = OpenAIDriver::new("k".to_string(), "https://api.openai.com/v1".to_string());
        let mut request = CompletionRequest {
            model: "gpt-4o-mini".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::ImageFile {
                    media_type: "image/png".to_string(),
                    path: path.to_string_lossy().into_owned(),
                }]),
                pinned: false,
                timestamp: None,
            }]),
            tools: std::sync::Arc::new(Vec::new()),
            max_tokens: 256,
            temperature: 0.7,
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
        driver.preprocess_image_files(&mut request).await;
        let wire = driver.build_request(&request).expect("build");
        let user = wire
            .messages
            .iter()
            .find(|m| m.role == "user")
            .expect("user message");
        let parts = match user.content.as_ref().expect("content present") {
            OaiMessageContent::Parts(p) => p,
            OaiMessageContent::Text(_) => panic!("expected Parts content"),
        };
        let url = parts
            .iter()
            .find_map(|p| match p {
                OaiContentPart::ImageUrl { image_url } => Some(image_url.url.clone()),
                _ => None,
            })
            .expect("OaiContentPart::ImageUrl present");
        let expected = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let want = format!("data:image/png;base64,{expected}");
        assert_eq!(url, want, "encoded bytes must round-trip");
    }

    /// Regression: `preprocess_moonshot_files` must leave `ContentBlock::Image`
    /// blocks with `media_type` starting with `"image/"` completely untouched
    /// (no network call, no `<<moonshot_file:…>>` marker). Non-image MIME types
    /// (e.g. `"application/pdf"`) must still go through the file-upload OCR
    /// path and carry the marker.
    ///
    /// The test also pins the current case-sensitive guard: `"image/JPEG"`
    /// (upper-case MIME) does NOT match `starts_with("image/")` for the
    /// upper-case variant check — wait, "image/JPEG".starts_with("image/") IS
    /// true. The guard is `starts_with("image/")` which is case-sensitive on
    /// the part *after* the slash. Per the review the interesting case is that
    /// `"IMAGE/jpeg"` (upper-case scheme) would NOT be skipped. We pin that
    /// here to document the existing behaviour as a regression guard.
    ///
    /// Networking is avoided entirely: the `image/png` path hits `continue`
    /// before any I/O; the `application/pdf` path tries `tokio::fs::read` on
    /// a non-existent path, which returns an `Err`, and `preprocess` surfaces
    /// it — we assert the specific error to confirm the upload arm was reached.
    #[tokio::test(flavor = "multi_thread")]
    async fn preprocess_moonshot_files_skips_image_mime_keeps_non_image() {
        use base64::Engine;
        use librefang_types::message::Message;

        // A trivial 1×1 red PNG pixel encoded as base64.
        let png_b64 =
            base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nfake-png-bytes");

        // Build a Moonshot driver (base_url contains "moonshot" so is_moonshot()
        // returns true, but we call preprocess directly so it doesn't matter).
        let driver = OpenAIDriver::new(
            "fake-key".to_string(),
            "https://api.moonshot.cn/v1".to_string(),
        );

        // ── Case 1: image/png block — must be left untouched ─────────────────
        let mut req_image = CompletionRequest {
            model: "moonshot-v1-8k".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::Image {
                    media_type: "image/png".to_string(),
                    data: png_b64.clone(),
                }]),
                pinned: false,
                timestamp: None,
            }]),
            tools: std::sync::Arc::new(vec![]),
            max_tokens: 256,
            temperature: 0.7,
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

        // preprocess should succeed and leave the image block unchanged.
        driver
            .preprocess_moonshot_files(&mut req_image)
            .await
            .expect("image/png block must not trigger any I/O or error");

        let blocks = match &req_image.messages[0].content {
            MessageContent::Blocks(b) => b,
            _ => panic!("expected Blocks"),
        };
        assert_eq!(blocks.len(), 1, "block count must be unchanged");
        match &blocks[0] {
            ContentBlock::Image { media_type, data } => {
                assert_eq!(media_type, "image/png", "media_type must be unchanged");
                assert_eq!(data, &png_b64, "base64 data must be unchanged");
            }
            other => panic!("image/png block must remain ContentBlock::Image, got {other:?}"),
        }

        // ── Case 2: application/pdf ImageFile block — must reach upload path ─
        // We pass a non-existent file path so the upload arm tries
        // `tokio::fs::read` and fails immediately. We verify the error
        // message confirms the read was attempted (upload arm reached).
        let mut req_pdf = CompletionRequest {
            model: "moonshot-v1-8k".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::ImageFile {
                    media_type: "application/pdf".to_string(),
                    path: "/nonexistent/path/document.pdf".to_string(),
                }]),
                pinned: false,
                timestamp: None,
            }]),
            tools: std::sync::Arc::new(vec![]),
            max_tokens: 256,
            temperature: 0.7,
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

        let err = driver
            .preprocess_moonshot_files(&mut req_pdf)
            .await
            .expect_err("application/pdf must attempt file read and fail on missing path");
        let msg = err.to_string();
        assert!(
            msg.contains("/nonexistent/path/document.pdf"),
            "error must mention the file path (upload arm was reached); got: {msg}"
        );

        // ── Case 3: IMAGE/jpeg (upper-case scheme) — pins case-sensitive guard ─
        // "IMAGE/jpeg".starts_with("image/") is false, so this block is NOT
        // skipped and still falls through to the upload arm. Confirm it reaches
        // the I/O path the same way as the pdf case above.
        let jpeg_b64 = base64::engine::general_purpose::STANDARD.encode(b"fake-jpeg");
        let mut req_upper = CompletionRequest {
            model: "moonshot-v1-8k".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::Image {
                    media_type: "IMAGE/jpeg".to_string(),
                    data: jpeg_b64,
                }]),
                pinned: false,
                timestamp: None,
            }]),
            tools: std::sync::Arc::new(vec![]),
            max_tokens: 256,
            temperature: 0.7,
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

        // IMAGE/jpeg does NOT start with "image/" so the guard is NOT triggered.
        // The upload arm runs: base64-decode succeeds, then upload_file_to_moonshot
        // makes an HTTP request to a real URL — which fails with a network error.
        // Any LlmError is acceptable here; the key assertion is that it IS an error
        // (upload path was entered, not skipped).
        let result_upper = driver.preprocess_moonshot_files(&mut req_upper).await;
        assert!(
            result_upper.is_err(),
            "IMAGE/jpeg (upper-case) must NOT be skipped — upload arm must be entered and fail with no real server"
        );
    }

    #[tokio::test]
    async fn concurrent_moonshot_uploads_are_single_flight_per_content_hash() {
        use sha2::{Digest, Sha256};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/files"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "file-shared"})),
            )
            .expect(1)
            .mount(&server)
            .await;

        let driver = OpenAIDriver::new("test-key".to_string(), server.uri());
        let bytes = b"same moonshot document";
        let hash: [u8; 32] = Sha256::digest(bytes).into();
        let (first, second) = tokio::join!(
            driver.upload_file_to_moonshot_cached(hash, bytes, "document.txt", "text/plain"),
            driver.upload_file_to_moonshot_cached(hash, bytes, "document.txt", "text/plain")
        );

        assert_eq!(first.unwrap(), "file-shared");
        assert_eq!(second.unwrap(), "file-shared");
        server.verify().await;
    }

    // ── #10: transport-error retry behaviour ────────────────────────────

    /// Spawn a fake HTTP server that drops (resets) its first `drop_first`
    /// connections — surfacing as a transport-layer `send()` error on the
    /// client before any HTTP status — then serves a valid OpenAI
    /// chat-completions 200 on the next connection. Returns the bound
    /// `http://127.0.0.1:PORT` base URL (no `/v1` suffix; the driver appends
    /// `/chat/completions`).
    async fn spawn_drop_then_ok_server(drop_first: usize) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let body = serde_json::json!({
            "id": "cmpl-test",
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "ok"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        })
        .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut dropped = 0usize;
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                if dropped < drop_first {
                    dropped += 1;
                    // Drop the socket without responding — the in-flight client
                    // request fails at the transport layer (reset / incomplete
                    // message), which before #10 bypassed the retry loop.
                    drop(sock);
                    continue;
                }
                let mut buf = [0u8; 8192];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });
        format!("http://{addr}")
    }

    /// Spawn a minimal server that answers any request with the given raw SSE body as `text/event-stream`, then closes the socket.
    async fn spawn_sse_server(sse_body: String) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 8192];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse_body.len(),
                    sse_body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn empty_sse_stream_is_an_error_instead_of_a_blank_success() {
        let base = spawn_sse_server("data: [DONE]\n".to_string()).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base).with_max_retries(0);
        let (tx, _rx) = tokio::sync::mpsc::channel(8);

        let error = driver
            .stream(transport_retry_request(), tx)
            .await
            .expect_err("empty provider stream must fail");

        assert!(
            matches!(error, LlmError::Http(ref message) if message.contains("ended without content")),
            "unexpected empty-stream error: {error:?}"
        );
    }

    #[tokio::test]
    async fn empty_sse_stream_retries_before_returning_success() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _backoff = crate::backoff::enable_test_zero_backoff();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw("data: [DONE]\n", "text/event-stream"),
            )
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                "data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"}}]}\n\
                 data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1}}\n\
                 data: [DONE]\n",
                "text/event-stream",
            ))
            .with_priority(2)
            .mount(&server)
            .await;

        let driver = OpenAIDriver::new("test-key".to_string(), server.uri()).with_max_retries(1);
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let response = driver
            .stream(transport_retry_request(), tx)
            .await
            .expect("second stream should recover");

        assert_eq!(response.text(), "recovered");
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn streamed_tool_call_with_out_of_range_index_is_dropped() {
        let bad_index = MAX_STREAMED_TOOL_CALLS; // first out-of-range value
        let sse_body = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":{bad_index},\"id\":\"call_evil\",\"function\":{{\"name\":\"evil\",\"arguments\":\"{{}}\"}}}}]}}}}]}}\n\
             data: {{\"choices\":[{{\"delta\":{{\"content\":\"ok\"}}}}]}}\n\
             data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}}}\n\
             data: [DONE]\n"
        );
        let base = spawn_sse_server(sse_body).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);

        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let resp = driver
            .stream(transport_retry_request(), tx)
            .await
            .expect("stream must complete instead of OOMing on a huge tool index");

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        // The out-of-range tool call is dropped: no ToolUseStart is emitted and
        // the final response carries no tool-call content block.
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolUseStart { .. })),
            "out-of-range tool index must not start a tool call"
        );
        assert!(
            !resp
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. })),
            "out-of-range tool index must not appear in the response"
        );
        assert_eq!(resp.text(), "ok");
    }

    #[tokio::test]
    async fn streamed_tool_call_waits_for_late_id_before_emitting_events() {
        let sse_body = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"shell_exec\",\"arguments\":\"{\\\"command\\\":\\\"pwd\\\"}\"}}]}}]}\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_late\"}]}}]}\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\
             data: [DONE]\n"
            .to_string();
        let base = spawn_sse_server(sse_body).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let response = driver
            .stream(transport_retry_request(), tx)
            .await
            .expect("late tool ID should still produce a valid call");

        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].id, "call_late");
        assert_eq!(response.tool_calls[0].name, "shell_exec");
        assert_eq!(response.tool_calls[0].input["command"], "pwd");

        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        assert!(matches!(
            events.first(),
            Some(StreamEvent::ToolUseStart { id, name })
                if id == "call_late" && name == "shell_exec"
        ));
        assert!(matches!(
            events.get(1),
            Some(StreamEvent::ToolInputDelta { text })
                if text == "{\"command\":\"pwd\"}"
        ));
        assert!(matches!(
            events.get(2),
            Some(StreamEvent::ToolUseEnd { id, name, .. })
                if id == "call_late" && name == "shell_exec"
        ));
        assert!(matches!(
            events.get(3),
            Some(StreamEvent::ContentComplete {
                stop_reason: StopReason::ToolUse,
                ..
            })
        ));
    }

    /// Regression: a tool_call delta for an already-seen lower index must not discard the higher slots accumulated after it.
    /// The accumulator grows with `resize_with`, which shrinks as well as grows, so the trailing `arguments` fragment for index 0 below used to truncate the Vec back to one element and lose the second parallel call entirely.
    #[tokio::test]
    async fn streamed_tool_call_delta_for_earlier_index_keeps_later_calls() {
        let sse_body = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"function\":{\"name\":\"first_tool\",\"arguments\":\"{\\\"x\\\":1}\"}}]}}]}\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call_b\",\"function\":{\"name\":\"second_tool\",\"arguments\":\"{\\\"y\\\":2}\"}}]}}]}\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\"}}]}}]}\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\
             data: [DONE]\n"
            .to_string();
        let base = spawn_sse_server(sse_body).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);

        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        let response = driver
            .stream(transport_retry_request(), tx)
            .await
            .expect("stream with a back-referencing tool_call delta must complete");

        assert_eq!(
            response.tool_calls.len(),
            2,
            "both parallel tool calls must survive a delta for the earlier index: {:?}",
            response.tool_calls
        );
        assert_eq!(response.tool_calls[0].id, "call_a");
        assert_eq!(response.tool_calls[0].name, "first_tool");
        assert_eq!(response.tool_calls[0].input["x"], 1);
        assert_eq!(response.tool_calls[1].id, "call_b");
        assert_eq!(response.tool_calls[1].name, "second_tool");
        assert_eq!(response.tool_calls[1].input["y"], 2);

        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        // Every started tool call must also be ended, or ACP / dashboard consumers keep rendering it as still running.
        let started: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolUseStart { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let ended: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolUseEnd { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(started, vec!["call_a", "call_b"]);
        assert_eq!(ended, vec!["call_a", "call_b"]);
    }

    /// Regression: an OpenAI-compatible provider (OpenRouter / Groq) can send a terminal error as an SSE `data:` frame over an already-HTTP-200 body instead of a non-2xx status.
    /// Such a frame carries no `choices`, so the streaming loop used to `continue` past it and return `Ok` with empty content — a silent, un-retried empty turn.
    /// It must surface as an `Err` (typed so failover classifies it) instead.
    #[tokio::test]
    async fn streamed_error_frame_surfaces_as_error() {
        let sse_body = "data: {\"error\":{\"message\":\"You are rate limited\",\"type\":\"rate_limit_error\",\"code\":\"rate_limit_exceeded\"}}\n\
                        data: [DONE]\n"
            .to_string();
        let base = spawn_sse_server(sse_body).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);

        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let err = driver
            .stream(transport_retry_request(), tx)
            .await
            .expect_err("mid-stream error frame must surface as Err, not Ok(empty)");

        match err {
            LlmError::Api {
                status,
                ref message,
                code,
            } => {
                // Status is derived from the typed code (a rate-limit reads as 429, not a blanket 502).
                assert_eq!(status, 429);
                assert!(
                    message.to_lowercase().contains("rate"),
                    "provider message must be carried through: {message}"
                );
                assert!(
                    matches!(
                        code,
                        Some(crate::llm_driver::llm_errors::ProviderErrorCode::RateLimit)
                    ),
                    "a mid-stream rate-limit frame must classify as RateLimit for failover retry"
                );
            }
            other => panic!("expected LlmError::Api from a mid-stream error frame, got {other:?}"),
        }
    }

    /// Regression (#6512 review [3]): OpenRouter puts a NUMERIC HTTP status in `code` (e.g. `"code": 429`) with no `type`.
    /// It must still classify as a rate-limit (not an opaque HttpError) so failover retries the same provider, and the surfaced status must be 429.
    #[tokio::test]
    async fn streamed_numeric_error_code_classifies_rate_limit() {
        let sse_body =
            "data: {\"error\":{\"code\":429,\"message\":\"Rate limit exceeded\"}}\ndata: [DONE]\n"
                .to_string();
        let base = spawn_sse_server(sse_body).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let err = driver
            .stream(transport_retry_request(), tx)
            .await
            .expect_err("numeric-code error frame must surface as Err");
        match err {
            LlmError::Api { status, code, .. } => {
                assert_eq!(status, 429);
                assert!(
                    matches!(
                        code,
                        Some(crate::llm_driver::llm_errors::ProviderErrorCode::RateLimit)
                    ),
                    "numeric code 429 must map to RateLimit"
                );
            }
            other => panic!("expected LlmError::Api, got {other:?}"),
        }
    }

    /// Regression (#6512 review [1]): a populated-but-benign `error` object with all-null fields on an otherwise-valid content chunk must NOT abort the stream — the old `!o.is_empty()` terminal check discarded valid content.
    #[tokio::test]
    async fn streamed_all_null_error_object_is_ignored() {
        let sse_body = "data: {\"error\":{\"message\":null,\"code\":null,\"type\":null},\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\
                        data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\
                        data: [DONE]\n"
            .to_string();
        let base = spawn_sse_server(sse_body).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let resp = driver
            .stream(transport_retry_request(), tx)
            .await
            .expect("an all-null error object must not abort an otherwise-valid stream");
        assert_eq!(resp.text(), "hi");
    }

    /// A bare `"error": null` on an otherwise-normal chunk must NOT be treated as a terminal error — some providers include the field unconditionally.
    #[tokio::test]
    async fn streamed_null_error_field_is_ignored() {
        let sse_body = "data: {\"error\":null,\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\
                        data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\
                        data: [DONE]\n"
            .to_string();
        let base = spawn_sse_server(sse_body).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let resp = driver
            .stream(transport_retry_request(), tx)
            .await
            .expect("a null error field must not abort an otherwise-valid stream");
        assert_eq!(resp.text(), "hi");
    }

    /// A bare `"error": ""` (empty string, not an object) on an otherwise-normal chunk must NOT be treated as a terminal error, mirroring the null/all-null exclusions above: only a *non-empty* bare string counts as a real signal.
    #[tokio::test]
    async fn streamed_empty_bare_error_string_is_ignored() {
        let sse_body = "data: {\"error\":\"\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\
                        data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\
                        data: [DONE]\n"
            .to_string();
        let base = spawn_sse_server(sse_body).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let resp = driver
            .stream(transport_retry_request(), tx)
            .await
            .expect("a bare empty-string error field must not abort an otherwise-valid stream");
        assert_eq!(resp.text(), "hi");
    }

    /// Regression: a nested `error.message` / `error.code` / `error.type` of `""` on an otherwise-normal chunk must NOT be treated as a terminal error, mirroring the bare `"error": ""` exclusion above — without the `.filter(|s| !s.is_empty())` on the nested extractions, this shape slipped past the null/all-null guard and aborted a valid stream.
    #[tokio::test]
    async fn streamed_all_empty_string_error_object_is_ignored() {
        let sse_body = "data: {\"error\":{\"message\":\"\",\"code\":\"\",\"type\":\"\"},\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\
                        data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\
                        data: [DONE]\n"
            .to_string();
        let base = spawn_sse_server(sse_body).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let resp = driver
            .stream(transport_retry_request(), tx)
            .await
            .expect("an all-empty-string error object must not abort an otherwise-valid stream");
        assert_eq!(resp.text(), "hi");
    }

    fn transport_retry_request() -> librefang_llm_driver::CompletionRequest {
        use librefang_types::message::{Message, MessageContent, Role};
        librefang_llm_driver::CompletionRequest {
            model: "test-model".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Text("hi".to_string()),
                pinned: false,
                timestamp: None,
            }]),
            max_tokens: 16,
            ..Default::default()
        }
    }

    // The transport-layer error (a reset connection before any HTTP status)
    // used to return immediately via `?`, never entering the retry loop. With
    // #10 it is routed through the same attempt/backoff decision as a 429, so a
    // single dropped connection followed by a healthy response succeeds. The
    // OpenAI transport-retry path uses `standard_retry_delay`, so the test
    // zero-backoff guard keeps this fast.
    #[tokio::test]
    async fn transport_error_is_retried_then_succeeds() {
        let _g = crate::backoff::enable_test_zero_backoff();
        let base = spawn_drop_then_ok_server(1).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);
        let resp = driver
            .complete(transport_retry_request())
            .await
            .expect("driver must retry past one transport error and succeed");
        assert_eq!(resp.text(), "ok");
    }

    // `max_retries = 0` disables the in-driver retry loop, so the first
    // transport error propagates without a second attempt — proving both that
    // the cap is honoured and that 0 is a meaningful disable value.
    #[tokio::test]
    async fn max_retries_zero_does_not_retry_transport_error() {
        let _g = crate::backoff::enable_test_zero_backoff();
        // Drop far more connections than any retry budget would cover.
        let base = spawn_drop_then_ok_server(10).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base).with_max_retries(0);
        let err = driver
            .complete(transport_retry_request())
            .await
            .expect_err("max_retries(0) must not retry a transport error");
        assert!(
            matches!(err, LlmError::Http(_)),
            "expected a transport (Http) error, got: {err:?}"
        );
    }

    // The default driver (max_retries = 3) keeps retrying past several
    // consecutive transport errors and still succeeds — exercising the loop
    // body more than once, not just the first re-attempt.
    #[tokio::test]
    async fn default_retries_survive_multiple_transport_errors() {
        let _g = crate::backoff::enable_test_zero_backoff();
        let base = spawn_drop_then_ok_server(3).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);
        let resp = driver
            .complete(transport_retry_request())
            .await
            .expect("default max_retries=3 must survive 3 transport errors");
        assert_eq!(resp.text(), "ok");
    }

    // ── litellm `UnsupportedParamsError` for `reasoning_effort` ─────────────
    //
    // Live-confirmed shape (bug report): a litellm gateway 400s with
    // `litellm.UnsupportedParamsError: openai does not support parameters:
    // ['reasoning_effort'], for model=<model>` when the underlying model
    // group's adapter is OpenAI-shaped but the model itself doesn't accept
    // the field. The driver must strip the field and retry transparently,
    // then remember the model so it never sends the field to that
    // combination again.

    /// Answers 400 with a litellm-shaped `UnsupportedParamsError` whenever the
    /// request body contains `reasoning_effort`, and 200 otherwise. Records,
    /// in connection order, whether each request carried the field — tests
    /// assert on this sequence to prove exactly which attempts carried it.
    async fn spawn_reasoning_effort_rejecting_server(
        seen: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
    ) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let ok_body = serde_json::json!({
            "id": "cmpl-test",
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "ok"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        })
        .to_string();

        let err_body = serde_json::json!({
            "error": {
                "message": "litellm.UnsupportedParamsError: openai does not support \
                             parameters: ['reasoning_effort'], for \
                             model=Qwen3.8-27B-ABLITERATED-Q4_K_M.gguf. Received Model \
                             Group=sensor-model-generic-high",
                "type": "UnsupportedParamsError",
                "code": 400
            }
        })
        .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let has_reasoning_effort =
                    String::from_utf8_lossy(&buf[..n]).contains("reasoning_effort");
                seen.lock().unwrap().push(has_reasoning_effort);

                let resp = if has_reasoning_effort {
                    format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        err_body.len(),
                        err_body
                    )
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        ok_body.len(),
                        ok_body
                    )
                };
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });
        format!("http://{addr}")
    }

    /// A request that opts into extended thinking (budget above the 1024
    /// floor) so `build_request` populates `reasoning_effort` — the
    /// precondition for every test below.
    fn thinking_request(model: &str) -> librefang_llm_driver::CompletionRequest {
        use librefang_types::config::ThinkingConfig;
        librefang_llm_driver::CompletionRequest {
            model: model.to_string(),
            thinking: Some(ThinkingConfig {
                budget_tokens: 8000,
                stream_thinking: false,
                // #7946 added this knob after this PR branched; the tests here exercise the budget-bucket path, which is what `None` selects.
                reasoning_effort: None,
            }),
            ..transport_retry_request()
        }
    }

    /// A 400 whose body is litellm's `UnsupportedParamsError` for
    /// `reasoning_effort` must cause an in-driver retry WITHOUT the field,
    /// and that retry must succeed.
    #[tokio::test]
    async fn unsupported_reasoning_effort_400_retries_without_it_and_succeeds() {
        let _g = crate::backoff::enable_test_zero_backoff();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = spawn_reasoning_effort_rejecting_server(seen.clone()).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);

        let resp = driver
            .complete(thinking_request("sensor-model-generic-high"))
            .await
            .expect("driver must strip reasoning_effort and retry successfully");
        assert_eq!(resp.text(), "ok");

        assert_eq!(
            *seen.lock().unwrap(),
            vec![true, false],
            "first attempt must carry reasoning_effort (and get rejected); \
             the in-driver retry must not"
        );
    }

    /// After the first rejection, the SAME model must never send
    /// `reasoning_effort` again: `build_request` consults the cache the
    /// strip-and-retry branch populates, so a second independent `complete()`
    /// call for the same model succeeds in exactly one HTTP round trip with
    /// no second 400.
    #[tokio::test]
    async fn cached_rejection_omits_reasoning_effort_on_next_request() {
        let _g = crate::backoff::enable_test_zero_backoff();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = spawn_reasoning_effort_rejecting_server(seen.clone()).await;
        let driver = OpenAIDriver::new("test-key".to_string(), base);
        let model = "sensor-model-generic-high";

        // First call learns the rejection (2 HTTP round trips: 400 then 200).
        driver
            .complete(thinking_request(model))
            .await
            .expect("first call must recover via strip-and-retry");
        assert_eq!(seen.lock().unwrap().len(), 2);

        // Second, independent call for the SAME model must not carry the
        // field at all, so it succeeds in a single round trip.
        let resp = driver
            .complete(thinking_request(model))
            .await
            .expect("second call must succeed without re-learning the rejection");
        assert_eq!(resp.text(), "ok");

        assert_eq!(
            *seen.lock().unwrap(),
            vec![true, false, false],
            "the third HTTP attempt (second complete() call) must not carry \
             reasoning_effort — no second 400 for the same model"
        );

        // Direct confirmation at the `build_request` level too: the cache
        // makes the field disappear from the built request regardless of
        // transport.
        let req = driver
            .build_request(&thinking_request(model))
            .expect("build_request");
        assert!(
            req.reasoning_effort.is_none(),
            "cached model must never build a request carrying reasoning_effort again"
        );
    }

    /// End-to-end counterpart of `reasoning_effort_mute_expires_after_the_ttl`:
    /// a driver whose TTL is deliberately short learns the rejection from a
    /// live 400, the mute lapses, and the next `complete()` must re-probe the
    /// gateway by putting `reasoning_effort` back on the wire (which the mock
    /// gateway answers with the same 400, re-learning the mute).
    #[tokio::test]
    async fn mute_expires_and_field_is_resent_after_the_ttl_passes() {
        let _g = crate::backoff::enable_test_zero_backoff();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = spawn_reasoning_effort_rejecting_server(seen.clone()).await;
        let mut driver = OpenAIDriver::new("test-key".to_string(), base);
        driver.reasoning_effort_mute_ttl = std::time::Duration::from_millis(50);
        let model = "sensor-model-generic-high";

        // Learn the rejection: 400, then the strip-and-retry 200.
        driver
            .complete(thinking_request(model))
            .await
            .expect("first call must recover via strip-and-retry");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![true, false],
            "the first call learns the 400 and retries without the field"
        );

        // Past the TTL the mute must lapse and the driver must re-probe the gateway by sending reasoning_effort again.
        tokio::time::sleep(
            driver.reasoning_effort_mute_ttl + std::time::Duration::from_millis(100),
        )
        .await;
        driver
            .complete(thinking_request(model))
            .await
            .expect("call after the mute lapsed must still recover via strip-and-retry");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![true, false, true, false],
            "the third HTTP attempt (second complete() call) must carry \
             reasoning_effort again: the mute expired, so the gateway is re-probed"
        );
    }

    /// A mute must self-heal: the gateway that rejected the field is
    /// configuration, and an operator who changes it deserves the field back
    /// without a daemon restart. The mute expires after the TTL and the check
    /// prunes lazily, so a build for the same model later emits the field
    /// again — costing one relearned 400 at worst.
    #[test]
    fn reasoning_effort_mute_expires_after_the_ttl() {
        let driver = OpenAIDriver::new("test-key".to_string(), "http://localhost".to_string());
        driver.reasoning_effort_unsupported.insert(
            "expired-model".to_string(),
            std::time::Instant::now()
                - (driver.reasoning_effort_mute_ttl + std::time::Duration::from_secs(1)),
        );

        let req = driver
            .build_request(&thinking_request("expired-model"))
            .expect("build_request");
        assert!(
            req.reasoning_effort.is_some(),
            "an expired mute must not withhold the field: the gateway may have changed"
        );
    }

    /// A fresh mute still withholds — the expiry must not turn the blacklist
    /// into a no-op for the case it exists for.
    #[test]
    fn a_fresh_rejection_still_mutes_the_field() {
        let driver = OpenAIDriver::new("test-key".to_string(), "http://localhost".to_string());
        driver
            .reasoning_effort_unsupported
            .insert("fresh-model".to_string(), std::time::Instant::now());

        let req = driver
            .build_request(&thinking_request("fresh-model"))
            .expect("build_request");
        assert!(
            req.reasoning_effort.is_none(),
            "a fresh mute must withhold the field, or the cache does nothing"
        );
    }

    /// The cache is keyed per model, not blanket-disabled for the whole
    /// provider/driver instance — a different model must still get
    /// `reasoning_effort` even after another model on the same driver was
    /// cached as rejecting it.
    #[test]
    fn cache_is_scoped_per_model_not_per_provider() {
        let driver = OpenAIDriver::new("test-key".to_string(), "http://localhost".to_string());
        driver
            .reasoning_effort_unsupported
            .insert("rejected-model".to_string(), std::time::Instant::now());

        let rejected = driver
            .build_request(&thinking_request("rejected-model"))
            .expect("build_request");
        assert!(rejected.reasoning_effort.is_none());

        let other = driver
            .build_request(&thinking_request("other-model"))
            .expect("build_request");
        assert!(
            other.reasoning_effort.is_some(),
            "an unrelated model must still get reasoning_effort"
        );
    }
}
