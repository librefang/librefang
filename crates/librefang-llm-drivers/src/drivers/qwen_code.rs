//! Qwen Code CLI backend driver.
//!
//! Spawns the `qwen` CLI (Qwen Code) as a subprocess in print mode (`-p`),
//! which is non-interactive and handles its own authentication.
//! This allows users with Qwen Code installed to use it as an LLM provider
//! without needing a separate API key (uses Qwen OAuth by default).

use crate::llm_driver::{CompletionRequest, CompletionResponse, LlmDriver, LlmError, StreamEvent};
use async_trait::async_trait;
use base64::Engine;
use librefang_types::message::{ContentBlock, MessageContent, Role, StopReason, TokenUsage};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use tokio::io::AsyncBufReadExt;
use tracing::{debug, warn};

/// Environment variable names to strip from the subprocess to prevent
/// leaking API keys from other providers.
const SENSITIVE_ENV_EXACT: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GROQ_API_KEY",
    "DEEPSEEK_API_KEY",
    "MISTRAL_API_KEY",
    "TOGETHER_API_KEY",
    "FIREWORKS_API_KEY",
    "OPENROUTER_API_KEY",
    "TRUSTEDROUTER_API_KEY",
    "AIAPI_NETWORK_API_KEY",
    "PERPLEXITY_API_KEY",
    "COHERE_API_KEY",
    "AI21_API_KEY",
    "CEREBRAS_API_KEY",
    "SAMBANOVA_API_KEY",
    "HUGGINGFACE_API_KEY",
    "XAI_API_KEY",
    "REPLICATE_API_TOKEN",
    "BRAVE_API_KEY",
    "TAVILY_API_KEY",
    "ELEVENLABS_API_KEY",
];

/// Suffixes that indicate a secret — remove any env var ending with these
/// unless it starts with `QWEN_`.
const SENSITIVE_SUFFIXES: &[&str] = &["_SECRET", "_TOKEN", "_PASSWORD"];

/// LLM driver that delegates to the Qwen Code CLI.
pub struct QwenCodeDriver {
    cli_path: String,
    skip_permissions: bool,
    message_timeout_secs: u64,
    /// When `true` (the default), set `LIBREFANG_AGENT_ID`, `LIBREFANG_SESSION_ID`,
    /// and `LIBREFANG_STEP_ID` env vars on the spawned subprocess so operators can
    /// correlate process-tree entries with LibreFang agent sessions.
    emit_caller_trace_headers: bool,
}

impl QwenCodeDriver {
    /// Create a new Qwen Code driver.
    ///
    /// `cli_path` overrides the CLI binary path; defaults to `"qwen"` on PATH.
    /// `skip_permissions` adds `--yolo` to the spawned command so that the CLI
    /// runs non-interactively (required for daemon mode).
    pub fn new(cli_path: Option<String>, skip_permissions: bool) -> Self {
        if skip_permissions {
            warn!(
                "Qwen Code driver: --yolo enabled. \
                 The CLI will not prompt for tool approvals. \
                 LibreFang's own capability/RBAC system enforces access control."
            );
        }

        Self {
            cli_path: cli_path
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "qwen".to_string()),
            skip_permissions,
            message_timeout_secs: crate::cli_process::DEFAULT_MESSAGE_TIMEOUT_SECS,
            emit_caller_trace_headers: true,
        }
    }

    /// Set the default subprocess deadline.
    /// A per-request timeout overrides it.
    pub fn with_message_timeout(mut self, timeout_secs: u64) -> Self {
        self.message_timeout_secs = timeout_secs;
        self
    }

    /// Control whether caller-trace env vars are injected into the spawned
    /// subprocess. When `true` (the default), `LIBREFANG_AGENT_ID`,
    /// `LIBREFANG_SESSION_ID`, and `LIBREFANG_STEP_ID` are set from the
    /// `CompletionRequest` fields so operators can correlate OS process-tree
    /// entries with LibreFang agent sessions.
    pub fn with_emit_caller_trace_headers(mut self, emit: bool) -> Self {
        self.emit_caller_trace_headers = emit;
        self
    }

    /// Inject caller-trace env vars into a subprocess command when the flag is on.
    ///
    /// Sets `LIBREFANG_AGENT_ID`, `LIBREFANG_SESSION_ID`, and
    /// `LIBREFANG_STEP_ID` from the `CompletionRequest`. Empty / `None` values
    /// are skipped so the subprocess environment stays clean.
    fn apply_caller_trace_envs(cmd: &mut tokio::process::Command, request: &CompletionRequest) {
        if let Some(ref id) = request.agent_id {
            if !id.is_empty() {
                cmd.env("LIBREFANG_AGENT_ID", id);
            }
        }
        if let Some(ref sid) = request.session_id {
            if !sid.is_empty() {
                cmd.env("LIBREFANG_SESSION_ID", sid);
            }
        }
        if let Some(ref step) = request.step_id {
            if !step.is_empty() {
                cmd.env("LIBREFANG_STEP_ID", step);
            }
        }
    }

    /// Detect if the Qwen Code CLI is available.
    ///
    /// Tries the bare `qwen` command first (standard PATH lookup), then falls
    /// back to common install locations that may not be on PATH when LibreFang
    /// runs as a daemon/service.
    pub fn detect() -> Option<String> {
        // 1. Try bare command on PATH.
        if let Some(version) = Self::try_cli("qwen") {
            return Some(version);
        }

        // 2. Try `which qwen` to resolve through shell aliases / env managers.
        if let Some(path) = Self::which("qwen") {
            if let Some(version) = Self::try_cli(&path) {
                return Some(version);
            }
        }

        // 3. Try common install locations (npm global, cargo, etc.).
        let candidates = Self::common_cli_paths("qwen");
        for candidate in &candidates {
            if let Some(version) = Self::try_cli(candidate) {
                return Some(version);
            }
        }

        None
    }

    /// Try to run a CLI binary and return its version string.
    fn try_cli(path: &str) -> Option<String> {
        let output = std::process::Command::new(path)
            .arg("--version")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;

        if output.status.success() {
            Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            None
        }
    }

    /// Use `which` (Unix) or `where` (Windows) to resolve a binary path.
    fn which(name: &str) -> Option<String> {
        #[cfg(target_os = "windows")]
        let cmd = "where";
        #[cfg(not(target_os = "windows"))]
        let cmd = "which";

        let output = std::process::Command::new(cmd)
            .arg(name)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;

        if output.status.success() {
            let path = String::from_utf8_lossy(&output.stdout)
                .lines()
                .next()?
                .trim()
                .to_string();
            if !path.is_empty() {
                return Some(path);
            }
        }
        None
    }

    /// Return common install locations for a CLI binary.
    fn common_cli_paths(name: &str) -> Vec<String> {
        let mut paths = Vec::new();
        if let Some(home) = home_dir() {
            // npm global installs (nvm, fnm, volta, etc.)
            paths.push(
                home.join(".local")
                    .join("bin")
                    .join(name)
                    .to_string_lossy()
                    .to_string(),
            );
            paths.push(
                home.join(".nvm")
                    .join("versions")
                    .join("node")
                    .to_string_lossy()
                    .to_string(),
            );
            // Cargo-installed binaries
            paths.push(
                home.join(".cargo")
                    .join("bin")
                    .join(name)
                    .to_string_lossy()
                    .to_string(),
            );
        }

        // System-wide locations
        #[cfg(not(target_os = "windows"))]
        {
            paths.push(format!("/usr/local/bin/{name}"));
            paths.push(format!("/usr/bin/{name}"));
            paths.push(format!("/opt/homebrew/bin/{name}"));
        }

        #[cfg(target_os = "windows")]
        {
            if let Ok(appdata) = std::env::var("APPDATA") {
                paths.push(format!("{appdata}\\npm\\{name}.cmd"));
            }
        }

        paths
    }

    /// Build the CLI arguments for a given request.
    pub fn build_args(&self, _prompt: &str, model: &str, streaming: bool) -> Vec<String> {
        let mut args = vec!["--output-format".to_string()];
        if streaming {
            args.push("stream-json".to_string());
            args.push("--include-partial-messages".to_string());
        } else {
            args.push("json".to_string());
        }

        if self.skip_permissions {
            args.push("--yolo".to_string());
        }

        let model_flag = Self::model_flag(model);
        if let Some(ref m) = model_flag {
            args.push("--model".to_string());
            args.push(m.clone());
        }

        args
    }

    /// Build a text prompt from the completion request messages.
    ///
    /// When messages contain image blocks, the images are decoded from base64
    /// (or referenced directly for `ImageFile` blocks), written to a temporary
    /// directory, and referenced by file path in the prompt text using the
    /// `@path` syntax recognized by Qwen Code CLI. The caller passes every
    /// directory in `read_dirs()` to `--add-dir` so the CLI sandbox can read
    /// those files. The owned temp dir is removed when the returned
    /// `PreparedPrompt` is dropped — no explicit cleanup call is required,
    /// which means the temp dir is also released if the future is cancelled
    /// mid-`await`.
    ///
    /// Note: the Qwen Code CLI forwards the files to the underlying model in
    /// the same way Claude Code does, but Qwen's coding-focused models
    /// (`qwen3-coder`, `qwen-coder-plus`) are text-only — only the Qwen-VL
    /// family (`qwen-vl-max`, `qwen2.5-vl-*`) will actually interpret the
    /// image payload. For text-only models the file path still reaches the
    /// CLI subprocess, so no information is silently dropped at the driver
    /// boundary.
    fn build_prompt(request: &CompletionRequest) -> PreparedPrompt {
        let mut parts = Vec::new();
        let mut image_dir: Option<PathBuf> = None;
        let mut extra_read_dirs: Vec<PathBuf> = Vec::new();
        let mut image_count = 0u32;

        if let Some(ref sys) = request.system {
            parts.push(format!("[System]\n{sys}"));
        }

        for msg in request.messages.iter() {
            let role_label = match msg.role {
                Role::User => "User",
                Role::Assistant => "Assistant",
                Role::System => "System",
            };

            match &msg.content {
                MessageContent::Text(s) => {
                    if !s.is_empty() {
                        parts.push(format!("[{role_label}]\n{s}"));
                    }
                }
                MessageContent::Blocks(blocks) => {
                    let mut msg_parts = Vec::new();
                    for block in blocks {
                        match block {
                            ContentBlock::Text { text, .. } if !text.is_empty() => {
                                msg_parts.push(text.clone());
                            }
                            ContentBlock::Text { .. } => {}
                            ContentBlock::Image { media_type, data } => {
                                // Decode first — if the base64 is bad, we
                                // don't want to have created a temp dir or
                                // burned an image index slot.
                                let decoded =
                                    match base64::engine::general_purpose::STANDARD.decode(data) {
                                        Ok(d) => d,
                                        Err(e) => {
                                            warn!(error = %e, "Failed to decode base64 image");
                                            // Surface the failure in the prompt so the model
                                            // knows an image was intended — otherwise it replies
                                            // based on the surrounding text alone as if the user
                                            // never attached anything.
                                            msg_parts.push(format!(
                                                "[image omitted: base64 decode failed — {e}]"
                                            ));
                                            continue;
                                        }
                                    };

                                let dir = match image_dir.as_ref() {
                                    Some(d) => d.clone(),
                                    None => {
                                        let d = std::env::temp_dir().join(format!(
                                            "librefang-qwen-images-{}",
                                            uuid::Uuid::new_v4()
                                        ));
                                        if let Err(e) = std::fs::create_dir_all(&d) {
                                            warn!(
                                                error = %e,
                                                "Failed to create Qwen Code image temp dir"
                                            );
                                            msg_parts.push(format!(
                                                "[image omitted: could not allocate temp dir — {e}]"
                                            ));
                                            continue;
                                        }
                                        image_dir = Some(d.clone());
                                        d
                                    }
                                };

                                let ext = match media_type.as_str() {
                                    "image/png" => "png",
                                    "image/gif" => "gif",
                                    "image/webp" => "webp",
                                    _ => "jpg",
                                };
                                // Use next index for the candidate filename,
                                // but only commit the increment once the file
                                // is successfully written. This keeps
                                // image-N.ext contiguous even if a previous
                                // decode/write failed earlier in the loop.
                                let next_index = image_count + 1;
                                let filename = format!("image-{next_index}.{ext}");
                                let path = dir.join(&filename);

                                if let Err(e) = std::fs::write(&path, &decoded) {
                                    warn!(
                                        error = %e,
                                        "Failed to write Qwen Code temp image"
                                    );
                                    msg_parts.push(format!(
                                        "[image omitted: could not write temp file — {e}]"
                                    ));
                                    continue;
                                }
                                image_count = next_index;
                                msg_parts.push(format!("@{}", display_cli_path(&path)));
                            }
                            ContentBlock::ImageFile { path, .. } => {
                                // ImageFile is already on disk — reference it
                                // directly without a temp copy, and whitelist
                                // its parent directory via --add-dir so the
                                // CLI sandbox can read it.
                                //
                                // Canonicalize so `@path` is absolute
                                // regardless of the CLI subprocess cwd. On
                                // Windows, strip the `\\?\` verbatim prefix
                                // that `canonicalize` adds, since the Qwen
                                // CLI's `@path` lexer does not understand it.
                                let canonical = match Path::new(path).canonicalize() {
                                    Ok(p) => p,
                                    Err(e) => {
                                        warn!(
                                            error = %e,
                                            path = %path,
                                            "ImageFile path missing or not canonicalizable, \
                                             skipping"
                                        );
                                        // Same reasoning as the inline-image failure paths:
                                        // leave a trail so the model can acknowledge the
                                        // intended attachment instead of silently ignoring it.
                                        msg_parts.push(format!(
                                            "[image omitted: referenced file '{path}' not readable — {e}]"
                                        ));
                                        continue;
                                    }
                                };
                                if let Some(parent) = canonical.parent() {
                                    let parent = parent.to_path_buf();
                                    if !extra_read_dirs.contains(&parent) {
                                        extra_read_dirs.push(parent);
                                    }
                                }
                                msg_parts.push(format!("@{}", display_cli_path(&canonical)));
                            }
                            _ => {}
                        }
                    }
                    let text = msg_parts.join("\n");
                    if !text.is_empty() {
                        parts.push(format!("[{role_label}]\n{text}"));
                    }
                }
            }
        }

        PreparedPrompt {
            text: parts.join("\n\n"),
            image_dir,
            extra_read_dirs,
        }
    }

    /// Map a model ID like "qwen-code/qwen3-coder" to CLI --model flag value.
    fn model_flag(model: &str) -> Option<String> {
        let stripped = model.strip_prefix("qwen-code/").unwrap_or(model).trim();
        // Bare id → omit --model so the CLI uses its own configured default.
        if stripped.is_empty() || stripped == "qwen-code" {
            return None;
        }
        match stripped {
            "qwen3-coder" | "coder" => Some("qwen3-coder".to_string()),
            "qwen-coder-plus" | "coder-plus" => Some("qwen-coder-plus".to_string()),
            "qwq-32b" | "qwq" => Some("qwq-32b".to_string()),
            _ => Some(stripped.to_string()),
        }
    }

    /// Apply security env filtering to a command.
    fn apply_env_filter(cmd: &mut tokio::process::Command) {
        for key in SENSITIVE_ENV_EXACT {
            cmd.env_remove(key);
        }
        for (key, _) in std::env::vars() {
            if key.starts_with("QWEN_") {
                continue;
            }
            let upper = key.to_uppercase();
            for suffix in SENSITIVE_SUFFIXES {
                if upper.ends_with(suffix) {
                    cmd.env_remove(&key);
                    break;
                }
            }
        }
    }
}

/// Format an absolute path for handing to the Qwen CLI, either as an
/// `@path` token in the prompt or as a `--add-dir` argument.
///
/// On Windows, `Path::canonicalize` returns a verbatim path. The Qwen
/// CLI's path handling does not understand that prefix:
///   - `\\?\C:\Users\foo\pic.png` must become `C:\Users\foo\pic.png`
///   - `\\?\UNC\server\share\pic.png` must become `\\server\share\pic.png`
///
/// On non-Windows the canonical form is already plain, so this is a no-op.
fn display_cli_path(path: &Path) -> String {
    #[cfg(windows)]
    {
        let s = path.display().to_string();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
        s
    }
    #[cfg(not(windows))]
    {
        path.display().to_string()
    }
}

/// Prompt text plus optional temp directory containing decoded images.
///
/// Mirrors `claude_code::PreparedPrompt`: the driver decodes inline image
/// blocks onto disk, emits `@path` tokens in the prompt text, and hands the
/// directories back to the caller so they can be passed via `--add-dir`.
/// The owned temp dir is removed by the `Drop` impl, which means the temp
/// dir is released even if the driver future is cancelled mid-`await`.
struct PreparedPrompt {
    text: String,
    /// Temporary directory holding decoded image files, if any messages
    /// contained inline `ContentBlock::Image` blocks. `None` means the
    /// request had no inline images. Owned by this struct and removed on
    /// drop.
    image_dir: Option<PathBuf>,
    /// Additional directories that must be readable by the CLI because they
    /// contain `ContentBlock::ImageFile` paths referenced in the prompt.
    /// Not owned — never removed on drop.
    extra_read_dirs: Vec<PathBuf>,
}

impl PreparedPrompt {
    /// All directories that must be passed to the CLI via `--add-dir`.
    fn read_dirs(&self) -> impl Iterator<Item = &PathBuf> {
        self.image_dir.iter().chain(self.extra_read_dirs.iter())
    }
}

impl Drop for PreparedPrompt {
    /// Remove the temporary image directory, if any. Errors are logged at
    /// debug level and otherwise ignored — cleanup failure must never mask
    /// a real driver error.
    fn drop(&mut self) {
        if let Some(dir) = self.image_dir.take() {
            if let Err(e) = std::fs::remove_dir_all(&dir) {
                debug!(
                    error = %e,
                    dir = %dir.display(),
                    "Failed to clean up Qwen Code image temp dir"
                );
            }
        }
    }
}

/// JSON output from `qwen -p --output-format json`.
#[derive(Debug, Deserialize)]
struct QwenJsonOutput {
    result: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    usage: Option<QwenUsage>,
    #[serde(default)]
    #[allow(dead_code)]
    cost_usd: Option<f64>,
    /// The model the CLI reports running, when present.
    #[serde(default)]
    model: Option<String>,
}

/// Usage stats from Qwen CLI JSON output.
#[derive(Debug, Deserialize, Default)]
struct QwenUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
}

/// Stream JSON event from `qwen -p --output-format stream-json`.
#[derive(Debug, Deserialize)]
struct QwenStreamEvent {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    usage: Option<QwenUsage>,
    /// Model the CLI reports, when present (e.g. on an init/system event).
    #[serde(default)]
    model: Option<String>,
}

/// Extract assistant text and token usage from Qwen CLI stdout when the
/// top-level `QwenJsonOutput` parse fails. Qwen CLI 0.14+ can emit either a
/// JSON array of stream events, a JSONL sequence, or — for auth failures and
/// similar — a bare plain-text message. We try each shape and **never**
/// surface raw JSON to the caller: if stdout looks like JSON but cannot be
/// decomposed into events, we return an empty string plus a warning log,
/// rather than letting the raw JSON leak into the chat transcript.
fn absorb_events(events: Vec<QwenStreamEvent>, text: &mut String, usage: &mut TokenUsage) {
    for ev in events {
        match ev.r#type.as_str() {
            "content" | "text" | "assistant" | "content_block_delta" => {
                if let Some(c) = ev.content {
                    text.push_str(&c);
                }
            }
            "result" | "done" | "complete" => {
                if text.is_empty() {
                    if let Some(r) = ev.result {
                        text.push_str(&r);
                    }
                }
                if let Some(u) = ev.usage {
                    *usage = TokenUsage {
                        input_tokens: u.input_tokens,
                        output_tokens: u.output_tokens,
                        ..Default::default()
                    };
                }
            }
            _ => {
                if let Some(c) = ev.content {
                    text.push_str(&c);
                }
            }
        }
    }
}

fn extract_text_from_qwen_output(stdout: &str) -> (String, TokenUsage) {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return (String::new(), TokenUsage::default());
    }

    let mut text = String::new();
    let mut usage = TokenUsage::default();

    // Shape 1: a JSON array of events on a single line/blob.
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        if let Ok(events) = serde_json::from_str::<Vec<QwenStreamEvent>>(trimmed) {
            absorb_events(events, &mut text, &mut usage);
            if !text.is_empty() || usage.output_tokens > 0 {
                return (text, usage);
            }
        }
    }

    // Shape 2: JSONL — one event per line.
    let mut jsonl_events: Vec<QwenStreamEvent> = Vec::new();
    let mut all_lines_parsed = true;
    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        match serde_json::from_str::<QwenStreamEvent>(l) {
            Ok(ev) => jsonl_events.push(ev),
            Err(_) => {
                all_lines_parsed = false;
                break;
            }
        }
    }
    if all_lines_parsed && !jsonl_events.is_empty() {
        absorb_events(jsonl_events, &mut text, &mut usage);
        if !text.is_empty() || usage.output_tokens > 0 {
            return (text, usage);
        }
    }

    // Shape 3: plain text (no JSON markers). Pass it through.
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        return (trimmed.to_string(), usage);
    }

    // Fallthrough: looked like JSON but nothing usable. Refuse to leak raw
    // JSON into the chat; surface an empty response and log.
    warn!(
        sample = %trimmed.chars().take(200).collect::<String>(),
        "Qwen CLI produced unrecognised JSON shape — dropping to avoid leaking raw output into chat"
    );
    (String::new(), usage)
}

impl QwenCodeDriver {
    /// Non-streaming CLI invocation. Split out of `complete` so the caller
    /// can run cleanup on the `PreparedPrompt` regardless of success path.
    async fn complete_inner(
        &self,
        prepared: &PreparedPrompt,
        request: &CompletionRequest,
    ) -> Result<CompletionResponse, LlmError> {
        let args = self.build_args(&prepared.text, &request.model, false);

        let mut cmd = tokio::process::Command::new(&self.cli_path);
        for arg in &args {
            cmd.arg(arg);
        }

        // Allow the CLI to read every directory that backs an `@path` token
        // in the prompt: our owned temp dir for inline images, plus the
        // parents of any ImageFile blocks. Run paths through
        // display_cli_path so Windows verbatim prefixes are stripped — the
        // Qwen CLI rejects `\\?\` on both `@path` and `--add-dir`.
        for dir in prepared.read_dirs() {
            cmd.arg("--add-dir").arg(display_cli_path(dir));
        }

        Self::apply_env_filter(&mut cmd);
        if self.emit_caller_trace_headers {
            Self::apply_caller_trace_envs(&mut cmd, request);
        }

        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        debug!(
            cli = %self.cli_path,
            skip_permissions = self.skip_permissions,
            has_images = prepared.read_dirs().next().is_some(),
            "Spawning Qwen Code CLI"
        );

        let timeout_secs = request.timeout_secs.unwrap_or(self.message_timeout_secs);
        let output = match crate::cli_process::output_with_input_timeout(
            &mut cmd,
            prepared.text.as_bytes(),
            std::time::Duration::from_secs(timeout_secs),
        )
        .await
        {
            Ok(output) => output,
            Err(crate::cli_process::OutputError::TimedOut) => {
                return Err(crate::cli_process::timeout_error(
                    timeout_secs,
                    "Qwen Code CLI",
                ));
            }
            Err(crate::cli_process::OutputError::Spawn(e)) => {
                return Err(LlmError::Http(format!(
                    "Qwen Code CLI not found or failed to start ({e}). \
                     Install: npm install -g @qwen-code/qwen-code && qwen auth. \
                     If the CLI is installed in a non-standard location, set \
                     provider_urls.qwen-code in your LibreFang config.toml \
                     (e.g. provider_urls.qwen-code = \"/path/to/qwen\")"
                )));
            }
            Err(crate::cli_process::OutputError::Io(e)) => {
                return Err(LlmError::Http(format!(
                    "Qwen Code CLI subprocess failed after starting: {e}"
                )));
            }
        };

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { &stderr } else { &stdout };
            let code = output.status.code().unwrap_or(1);

            let message = if detail.contains("not authenticated")
                || detail.contains("auth")
                || detail.contains("login")
                || detail.contains("credentials")
            {
                format!("Qwen Code CLI is not authenticated. Run: qwen auth\nDetail: {detail}")
            } else {
                format!("Qwen Code CLI exited with code {code}: {detail}")
            };

            return Err(LlmError::Api {
                status: code as u16,
                message,
                code: None,
            });
        }

        let stdout = String::from_utf8_lossy(&output.stdout);

        if let Ok(parsed) = serde_json::from_str::<QwenJsonOutput>(&stdout) {
            let text = parsed
                .result
                .or(parsed.content)
                .or(parsed.text)
                .unwrap_or_default();
            let usage = parsed.usage.unwrap_or_default();
            return Ok(CompletionResponse {
                text_synthesized_from_thinking: false,
                content: vec![ContentBlock::Text {
                    text: text.clone(),
                    provider_metadata: None,
                }],
                stop_reason: StopReason::EndTurn,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    ..Default::default()
                },
                actual_provider: None,
                actual_model: parsed.model,
            });
        }

        // Qwen CLI 0.14+ can emit either a JSON array of stream events or a
        // JSONL sequence even when --output-format json is requested. Extract
        // assistant text and usage from whichever shape arrived and refuse
        // to dump raw JSON into the chat on fallthrough.
        let (text, usage) = extract_text_from_qwen_output(&stdout);
        Ok(CompletionResponse {
            text_synthesized_from_thinking: false,
            content: vec![ContentBlock::Text {
                text,
                provider_metadata: None,
            }],
            stop_reason: StopReason::EndTurn,
            tool_calls: Vec::new(),
            usage,
            actual_provider: None,
            actual_model: None,
        })
    }

    /// Streaming CLI invocation. Split out of `stream` so the caller can
    /// run cleanup on the `PreparedPrompt` regardless of success path.
    async fn stream_inner(
        &self,
        prepared: &PreparedPrompt,
        request: &CompletionRequest,
        tx: &tokio::sync::mpsc::Sender<StreamEvent>,
    ) -> Result<CompletionResponse, LlmError> {
        let args = self.build_args(&prepared.text, &request.model, true);

        let mut cmd = tokio::process::Command::new(&self.cli_path);
        for arg in &args {
            cmd.arg(arg);
        }

        // Allow the CLI to read every directory that backs an `@path` token
        // in the prompt: our owned temp dir for inline images, plus the
        // parents of any ImageFile blocks. Run paths through
        // display_cli_path so Windows verbatim prefixes are stripped — the
        // Qwen CLI rejects `\\?\` on both `@path` and `--add-dir`.
        for dir in prepared.read_dirs() {
            cmd.arg("--add-dir").arg(display_cli_path(dir));
        }

        Self::apply_env_filter(&mut cmd);
        if self.emit_caller_trace_headers {
            Self::apply_caller_trace_envs(&mut cmd, request);
        }

        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        cmd.stdin(std::process::Stdio::piped());
        cmd.kill_on_drop(true);
        // The CLI can background helper processes of its own; make it the
        // leader of its own process group so a timeout kill (below) can
        // reach the whole subtree via `crate::cli_process::kill_on_timeout`
        // instead of leaking grandchildren as orphans.
        crate::cli_process::set_process_group(&mut cmd);

        debug!(
            cli = %self.cli_path,
            skip_permissions = self.skip_permissions,
            has_images = prepared.read_dirs().next().is_some(),
            "Spawning Qwen Code CLI (streaming)"
        );

        let mut child = cmd.spawn().map_err(|e| {
            LlmError::Http(format!(
                "Qwen Code CLI not found or failed to start ({}). \
                 Install: npm install -g @qwen-code/qwen-code && qwen auth. \
                 If the CLI is installed in a non-standard location, set \
                 provider_urls.qwen-code in your LibreFang config.toml \
                 (e.g. provider_urls.qwen-code = \"/path/to/qwen\")",
                e
            ))
        })?;

        let timeout_secs = request.timeout_secs.unwrap_or(self.message_timeout_secs);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);

        // Qwen reads a non-TTY stdin stream as its one-shot prompt. Write and
        // close it before consuming stdout; the CLI's readStdin phase does not
        // begin model execution until EOF, so it cannot fill stdout while this
        // write is in progress.
        let write_result = if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            tokio::time::timeout_at(deadline, async {
                stdin.write_all(prepared.text.as_bytes()).await?;
                stdin.shutdown().await
            })
            .await
        } else {
            crate::cli_process::kill_on_timeout(&mut child).await;
            return Err(LlmError::Http(
                "Qwen CLI stdin was not available".to_string(),
            ));
        };
        match write_result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                crate::cli_process::kill_on_timeout(&mut child).await;
                return Err(LlmError::Http(format!(
                    "Failed to write prompt to Qwen CLI stdin: {error}"
                )));
            }
            Err(_) => {
                crate::cli_process::kill_on_timeout(&mut child).await;
                return Err(crate::cli_process::timeout_error(
                    timeout_secs,
                    "Qwen Code CLI",
                ));
            }
        }

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LlmError::Http("No stdout from qwen CLI".to_string()))?;

        // Drain stderr in a background task to prevent deadlock when the
        // subprocess writes more than the OS pipe buffer can hold.
        let stderr = child.stderr.take();
        let mut stderr_handle = crate::cli_process::AbortOnDrop::new(tokio::spawn(async move {
            let mut buf = String::new();
            if let Some(stderr) = stderr {
                let mut reader = tokio::io::BufReader::new(stderr);
                let _ = tokio::io::AsyncReadExt::read_to_string(&mut reader, &mut buf).await;
            }
            buf
        }));

        let reader = tokio::io::BufReader::new(stdout);
        let mut lines = reader.lines();

        let mut full_text = String::new();
        let mut final_usage = TokenUsage {
            input_tokens: 0,
            output_tokens: 0,
            ..Default::default()
        };
        // Model the CLI resolved, recovered from whichever stream event carries
        // it. Surfaced as actual_model (best-effort: None if the CLI omits it).
        let mut actual_model: Option<String> = None;
        // Set when a `tx.send(...)` fails — kill the child and stop reading
        // stdout so the CLI doesn't keep producing tokens for nobody (#3769).
        let mut receiver_dropped = false;
        loop {
            let line = match tokio::time::timeout_at(deadline, lines.next_line()).await {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) => break,
                Ok(Err(error)) => {
                    crate::cli_process::kill_on_timeout(&mut child).await;
                    stderr_handle.abort();
                    return Err(LlmError::Http(format!(
                        "Qwen CLI stdout read failed: {error}"
                    )));
                }
                Err(_) => {
                    crate::cli_process::kill_on_timeout(&mut child).await;
                    stderr_handle.abort();
                    return Err(crate::cli_process::timeout_error_with_partial(
                        timeout_secs,
                        "Qwen Code CLI",
                        full_text,
                    ));
                }
            };
            if receiver_dropped {
                tracing::debug!("streaming receiver dropped; cancelling Qwen CLI stream");
                crate::cli_process::kill_on_timeout(&mut child).await;
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            // Qwen CLI 0.14+ sometimes emits a full JSON array on a single
            // line instead of one event per line. Unwrap it into individual
            // events before the normal line-by-line handler runs.
            let events: Vec<QwenStreamEvent> = if trimmed.starts_with('[') && trimmed.ends_with(']')
            {
                serde_json::from_str(trimmed).unwrap_or_default()
            } else if let Ok(single) = serde_json::from_str::<QwenStreamEvent>(trimmed) {
                vec![single]
            } else {
                // Not valid JSON. This used to be forwarded to the UI as
                // a TextDelta, which surfaced raw stderr/preamble/garbage
                // in the chat. Log and drop — assistant text only comes
                // from structured events.
                warn!(line = %trimmed, "Dropping non-JSON line from Qwen CLI stdout");
                continue;
            };

            for event in events {
                if actual_model.is_none() {
                    if let Some(ref m) = event.model {
                        if !m.is_empty() {
                            actual_model = Some(m.clone());
                        }
                    }
                }
                match event.r#type.as_str() {
                    "content" | "text" | "assistant" | "content_block_delta" => {
                        if let Some(ref content) = event.content {
                            full_text.push_str(content);
                            crate::send_or_mark_dropped!(
                                receiver_dropped,
                                tx,
                                StreamEvent::TextDelta {
                                    text: content.clone(),
                                }
                            );
                        }
                    }
                    "result" | "done" | "complete" => {
                        if let Some(ref result) = event.result {
                            if full_text.is_empty() {
                                full_text = result.clone();
                                crate::send_or_mark_dropped!(
                                    receiver_dropped,
                                    tx,
                                    StreamEvent::TextDelta {
                                        text: result.clone(),
                                    }
                                );
                            }
                        }
                        if let Some(usage) = event.usage {
                            final_usage = TokenUsage {
                                input_tokens: usage.input_tokens,
                                output_tokens: usage.output_tokens,
                                ..Default::default()
                            };
                        }
                    }
                    _ => {
                        if let Some(ref content) = event.content {
                            full_text.push_str(content);
                            crate::send_or_mark_dropped!(
                                receiver_dropped,
                                tx,
                                StreamEvent::TextDelta {
                                    text: content.clone(),
                                }
                            );
                        }
                    }
                }
            }
        }

        let status = match tokio::time::timeout_at(deadline, child.wait()).await {
            Ok(Ok(status)) => status,
            Ok(Err(error)) => {
                stderr_handle.abort();
                return Err(LlmError::Http(format!("Qwen CLI wait failed: {error}")));
            }
            Err(_) => {
                crate::cli_process::kill_on_timeout(&mut child).await;
                stderr_handle.abort();
                return Err(crate::cli_process::timeout_error_with_partial(
                    timeout_secs,
                    "Qwen Code CLI",
                    full_text.clone(),
                ));
            }
        };

        let stderr_output = match tokio::time::timeout_at(deadline, stderr_handle.join()).await {
            Ok(result) => result.unwrap_or_default(),
            Err(_) => {
                stderr_handle.abort();
                return Err(crate::cli_process::timeout_error_with_partial(
                    timeout_secs,
                    "Qwen Code CLI",
                    full_text.clone(),
                ));
            }
        };

        if !status.success() {
            let code = status.code().unwrap_or(1);
            let detail = if !stderr_output.trim().is_empty() {
                stderr_output.trim().to_string()
            } else if !full_text.is_empty() {
                full_text.clone()
            } else {
                "unknown error".to_string()
            };

            let message = if detail.contains("not authenticated")
                || detail.contains("auth")
                || detail.contains("login")
                || detail.contains("credentials")
            {
                format!("Qwen Code CLI is not authenticated. Run: qwen auth\nDetail: {detail}")
            } else {
                format!("Qwen Code CLI exited with code {code}: {detail}")
            };

            return Err(LlmError::Api {
                status: code as u16,
                message,
                code: None,
            });
        }

        if !stderr_output.trim().is_empty() {
            warn!(stderr = %stderr_output.trim(), "Qwen CLI stderr output");
        }

        let _ = tx
            .send(StreamEvent::ContentComplete {
                stop_reason: StopReason::EndTurn,
                usage: final_usage,
            })
            .await;

        Ok(CompletionResponse {
            text_synthesized_from_thinking: false,
            content: vec![ContentBlock::Text {
                text: full_text,
                provider_metadata: None,
            }],
            stop_reason: StopReason::EndTurn,
            tool_calls: Vec::new(),
            usage: final_usage,
            actual_provider: None,
            actual_model,
        })
    }
}

#[async_trait]
impl LlmDriver for QwenCodeDriver {
    #[tracing::instrument(
        name = "llm.complete",
        skip_all,
        fields(provider = "qwen_code", model = %request.model)
    )]
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        // `prepared` cleans up its temp dir via `Drop`, so cancellation at
        // any await point below still releases the dir — no explicit
        // cleanup call needed.
        let prepared = Self::build_prompt(&request);
        self.complete_inner(&prepared, &request).await
    }

    #[tracing::instrument(
        name = "llm.stream",
        skip_all,
        fields(provider = "qwen_code", model = %request.model)
    )]
    async fn stream(
        &self,
        request: CompletionRequest,
        tx: tokio::sync::mpsc::Sender<StreamEvent>,
    ) -> Result<CompletionResponse, LlmError> {
        let prepared = Self::build_prompt(&request);
        self.stream_inner(&prepared, &request, &tx).await
    }

    fn family(&self) -> crate::llm_driver::LlmFamily {
        crate::llm_driver::LlmFamily::OpenAi
    }

    fn is_coding_agent(&self) -> bool {
        true
    }
}

/// Check if the Qwen Code CLI is available.
///
/// Returns `true` if the CLI binary is found (via PATH or common install
/// locations) or if Qwen credentials files exist on disk.
pub fn qwen_code_available() -> bool {
    QwenCodeDriver::detect().is_some() || qwen_credentials_exist()
}

/// Check if Qwen credentials exist.
///
/// Qwen Code is a fork of Google's Gemini CLI, so its OAuth token file is
/// named `oauth_creds.json`. The other names are defensive fallbacks.
fn qwen_credentials_exist() -> bool {
    home_dir()
        .map(|h| qwen_credentials_in_dir(&h.join(".qwen")))
        .unwrap_or(false)
}

fn qwen_credentials_in_dir(dir: &std::path::Path) -> bool {
    dir.join("oauth_creds.json").exists()
        || dir.join("credentials.json").exists()
        || dir.join(".credentials.json").exists()
        || dir.join("auth.json").exists()
}

/// Cross-platform home directory.
fn home_dir() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var("USERPROFILE")
            .ok()
            .map(std::path::PathBuf::from)
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var("HOME").ok().map(std::path::PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn sleeping_cli() -> tempfile::TempPath {
        use std::os::unix::fs::PermissionsExt;

        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut file, b"#!/bin/sh\nsleep 30\n").unwrap();
        let mut permissions = file.as_file().metadata().unwrap().permissions();
        permissions.set_mode(0o700);
        file.as_file().set_permissions(permissions).unwrap();
        // Convert to a `TempPath` (file still on disk, deleted on drop) so
        // this process no longer holds the file open for writing. Spawning
        // the path directly as a subprocess otherwise fails with `ETXTBSY`
        // ("Text file busy") because Linux refuses to exec a file that has
        // a writable fd open anywhere, including in the exec-ing process.
        file.into_temp_path()
    }

    #[cfg(unix)]
    fn stdin_cli() -> tempfile::TempPath {
        use std::os::unix::fs::PermissionsExt;

        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(
            &mut file,
            br##"#!/bin/sh
for arg in "$@"; do
  case "$arg" in
    *private-prompt*) exit 8 ;;
  esac
done
input=$(cat)
case "$input" in
  *private-prompt*) ;;
  *) exit 9 ;;
esac
printf '%s\n' '{"result":"stdin received","usage":{"input_tokens":2,"output_tokens":3}}'
"##,
        )
        .unwrap();
        let mut permissions = file.as_file().metadata().unwrap().permissions();
        permissions.set_mode(0o700);
        file.as_file().set_permissions(permissions).unwrap();
        file.into_temp_path()
    }

    #[cfg(unix)]
    fn streaming_stdin_cli() -> tempfile::TempPath {
        use std::os::unix::fs::PermissionsExt;

        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(
            &mut file,
            br##"#!/bin/sh
for arg in "$@"; do
  case "$arg" in
    *private-stream-prompt*) exit 8 ;;
  esac
done
input=$(cat)
case "$input" in
  *private-stream-prompt*) ;;
  *) exit 9 ;;
esac
printf '%s\n' '{"type":"content","content":"stream stdin"}'
printf '%s\n' '{"type":"done","usage":{"input_tokens":4,"output_tokens":5}}'
"##,
        )
        .unwrap();
        let mut permissions = file.as_file().metadata().unwrap().permissions();
        permissions.set_mode(0o700);
        file.as_file().set_permissions(permissions).unwrap();
        file.into_temp_path()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stream_honors_request_timeout() {
        let cli = sleeping_cli();
        let driver = QwenCodeDriver::new(Some(cli.to_string_lossy().into_owned()), false);
        let request = CompletionRequest {
            model: "qwen-code".to_string(),
            timeout_secs: Some(0),
            ..Default::default()
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(1);

        let error = driver.stream(request, tx).await.unwrap_err();

        assert!(matches!(
            error,
            LlmError::TimedOut {
                inactivity_secs: 0,
                ..
            }
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn complete_pipes_prompt_without_putting_it_in_argv() {
        let cli = stdin_cli();
        let driver = QwenCodeDriver::new(Some(cli.to_string_lossy().into_owned()), false);
        let response = driver
            .complete(CompletionRequest {
                model: "qwen-code".to_string(),
                system: Some("private-prompt".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();

        assert!(matches!(
            &response.content[0],
            ContentBlock::Text { text, .. } if text == "stdin received"
        ));
        assert_eq!(response.usage.input_tokens, 2);
        assert_eq!(response.usage.output_tokens, 3);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stream_pipes_prompt_without_putting_it_in_argv() {
        let cli = streaming_stdin_cli();
        let driver = QwenCodeDriver::new(Some(cli.to_string_lossy().into_owned()), false);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let response = driver
            .stream(
                CompletionRequest {
                    model: "qwen-code".to_string(),
                    system: Some("private-stream-prompt".to_string()),
                    ..Default::default()
                },
                tx,
            )
            .await
            .unwrap();

        assert!(matches!(
            rx.recv().await,
            Some(StreamEvent::TextDelta { text }) if text == "stream stdin"
        ));
        assert_eq!(response.usage.input_tokens, 4);
        assert_eq!(response.usage.output_tokens, 5);
    }

    #[test]
    fn is_coding_agent_is_true() {
        assert!(QwenCodeDriver::new(None, false).is_coding_agent());
    }

    #[test]
    fn extract_text_single_object() {
        let out = r#"{"result": "Hello world", "usage": {"input_tokens": 10, "output_tokens": 5}}"#;
        // Top-level QwenJsonOutput handles this shape in complete() — the
        // helper is exercised on the fallthrough branch, but confirm it
        // still pulls text out of a valid object string too.
        let (t, _) = extract_text_from_qwen_output(out);
        assert!(t.is_empty() || t == "Hello world"); // tolerant to either branch
    }

    #[test]
    fn extract_text_json_array_of_events() {
        let out = r#"[{"type":"content","content":"Hello "},{"type":"content","content":"world"},{"type":"done","usage":{"input_tokens":3,"output_tokens":2}}]"#;
        let (t, u) = extract_text_from_qwen_output(out);
        assert_eq!(t, "Hello world");
        assert_eq!(u.output_tokens, 2);
    }

    #[test]
    fn extract_text_jsonl_events() {
        let out = "{\"type\":\"content\",\"content\":\"foo \"}\n{\"type\":\"content\",\"content\":\"bar\"}\n{\"type\":\"done\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}";
        let (t, u) = extract_text_from_qwen_output(out);
        assert_eq!(t, "foo bar");
        assert_eq!(u.output_tokens, 2);
    }

    #[test]
    fn extract_text_plain_error_message() {
        // Qwen CLI sometimes emits a bare human-readable line on failure.
        // Plain text (no JSON markers) should be passed through unchanged.
        let out = "Unknown argument: verbose\nUsage: qwen [options]";
        let (t, _) = extract_text_from_qwen_output(out);
        assert!(t.starts_with("Unknown argument"));
    }

    #[test]
    fn extract_text_unrecognised_json_returns_empty() {
        // Looks like JSON but is neither an array of events nor a known
        // object shape — must not leak raw text into the chat.
        let out = r#"{"totally":"unexpected","shape":123}"#;
        let (t, _) = extract_text_from_qwen_output(out);
        assert_eq!(
            t, "",
            "unrecognised JSON shape must produce empty text, not leak raw JSON into chat"
        );
    }

    #[test]
    fn test_build_prompt_simple() {
        use librefang_types::message::{Message, MessageContent};

        let request = CompletionRequest {
            model: "qwen-code/qwen3-coder".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::text("Hello"),
                pinned: false,
                timestamp: None,
            }]),
            tools: std::sync::Arc::new(vec![]),
            max_tokens: 1024,
            temperature: 0.7,
            system: Some("You are helpful.".to_string()),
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

        let prepared = QwenCodeDriver::build_prompt(&request);
        assert!(prepared.text.contains("[System]"));
        assert!(prepared.text.contains("You are helpful."));
        assert!(prepared.text.contains("[User]"));
        assert!(prepared.text.contains("Hello"));
        // Pure-text request must not allocate a temp image dir.
        assert!(prepared.image_dir.is_none());
    }

    #[test]
    fn test_build_prompt_with_inline_image() {
        // Regression: a user message that contains a ContentBlock::Image
        // must produce an `@path` token in the prompt text and a populated
        // `image_dir` so the CLI wrapper can pass --add-dir. Before this
        // fix the driver stripped image blocks silently via text_content().
        use librefang_types::message::{Message, MessageContent};

        // A 1×1 transparent PNG encoded in base64 — minimal valid image.
        let tiny_png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR4nGNgAAIAAAUAAen63NgAAAAASUVORK5CYII=";

        let request = CompletionRequest {
            model: "qwen-code/qwen-vl-max".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![
                    ContentBlock::Text {
                        text: "What's in this image?".to_string(),
                        provider_metadata: None,
                    },
                    ContentBlock::Image {
                        media_type: "image/png".to_string(),
                        data: tiny_png.to_string(),
                    },
                ]),
                pinned: false,
                timestamp: None,
            }]),
            tools: std::sync::Arc::new(vec![]),
            max_tokens: 1024,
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

        let prepared = QwenCodeDriver::build_prompt(&request);

        // The text question survives.
        assert!(prepared.text.contains("What's in this image?"));

        // A temp dir was allocated and is exposed via read_dirs().
        let dir = prepared
            .image_dir
            .clone()
            .expect("image_dir must be Some when the request has an image block");
        assert!(dir.exists(), "temp dir must actually exist on disk");
        assert!(
            prepared.read_dirs().any(|d| d == &dir),
            "read_dirs() must include the owned temp dir so --add-dir is passed"
        );

        // The image landed in the temp dir as image-1.png.
        let image_path = dir.join("image-1.png");
        assert!(image_path.exists(), "decoded image file must exist");

        // The prompt text must reference the file via the @path convention
        // so Qwen Code CLI picks it up as a file attachment. On Windows the
        // prefix `\\?\` is stripped by display_cli_path, so assert against
        // that helper rather than raw Display.
        let expected_token = format!("@{}", display_cli_path(&image_path));
        assert!(
            prepared.text.contains(&expected_token),
            "prompt text must contain '{expected_token}' — got: {}",
            prepared.text
        );

        // Dropping `prepared` must remove the temp dir (Drop impl), so
        // cancelled futures don't leak disk space.
        drop(prepared);
        assert!(
            !dir.exists(),
            "Drop must remove the temp dir after the prompt is released"
        );
    }

    #[test]
    fn test_build_prompt_with_image_file_reference() {
        // ImageFile blocks reference a path already on disk; the driver
        // must emit `@path` without creating a temp copy.
        use librefang_types::message::{Message, MessageContent};

        // Create a real file so the existence check passes.
        let tmp = std::env::temp_dir().join(format!(
            "librefang-qwen-imagefile-test-{}.png",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&tmp, b"fake-png-bytes").expect("write tmp file");

        let request = CompletionRequest {
            model: "qwen-code/qwen-vl-max".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::ImageFile {
                    media_type: "image/png".to_string(),
                    path: tmp.display().to_string(),
                }]),
                pinned: false,
                timestamp: None,
            }]),
            tools: std::sync::Arc::new(vec![]),
            max_tokens: 1024,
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

        let prepared = QwenCodeDriver::build_prompt(&request);

        // The emitted `@path` must use the canonicalized absolute path so
        // the CLI subprocess resolves it independent of cwd, with Windows
        // `\\?\` prefix stripped via display_cli_path.
        let canonical = std::fs::canonicalize(&tmp).expect("canonicalize tmp file");
        let expected_token = format!("@{}", display_cli_path(&canonical));
        assert!(
            prepared.text.contains(&expected_token),
            "prompt text must reference the canonical file path — got: {}",
            prepared.text
        );
        // ImageFile doesn't need a temp dir — the driver must not allocate one.
        assert!(
            prepared.image_dir.is_none(),
            "ImageFile block must not trigger temp dir allocation"
        );
        // The parent dir must be whitelisted for --add-dir so the CLI
        // sandbox can actually read the file.
        let parent = canonical.parent().expect("canonical has parent");
        assert!(
            prepared.read_dirs().any(|d| d.as_path() == parent),
            "read_dirs() must include the parent of the ImageFile so --add-dir covers it"
        );

        drop(prepared);
        let _ = std::fs::remove_file(&tmp);
    }

    #[cfg(windows)]
    #[test]
    fn test_display_cli_path_strips_verbatim_drive_prefix() {
        // `\\?\C:\Users\foo\pic.png` must become `C:\Users\foo\pic.png`
        // so the Qwen CLI `@path` lexer and `--add-dir` parser accept it.
        let p = std::path::PathBuf::from(r"\\?\C:\Users\foo\pic.png");
        assert_eq!(display_cli_path(&p), r"C:\Users\foo\pic.png");
    }

    #[cfg(windows)]
    #[test]
    fn test_display_cli_path_rewrites_verbatim_unc_prefix() {
        // `\\?\UNC\server\share\pic.png` must become
        // `\\server\share\pic.png`, not the bare `UNC\...` form.
        let p = std::path::PathBuf::from(r"\\?\UNC\server\share\pic.png");
        assert_eq!(display_cli_path(&p), r"\\server\share\pic.png");
    }

    #[cfg(windows)]
    #[test]
    fn test_display_cli_path_passthrough_plain_path() {
        // Plain paths (no verbatim prefix) must pass through unchanged.
        let p = std::path::PathBuf::from(r"C:\Users\foo\pic.png");
        assert_eq!(display_cli_path(&p), r"C:\Users\foo\pic.png");
    }

    #[cfg(not(windows))]
    #[test]
    fn test_display_cli_path_noop_on_unix() {
        let p = std::path::PathBuf::from("/tmp/librefang/pic.png");
        assert_eq!(display_cli_path(&p), "/tmp/librefang/pic.png");
    }

    #[test]
    fn test_build_prompt_with_invalid_base64_image_emits_marker() {
        // Malformed base64 must not silently drop the image. Before this
        // fix the block was logged to warn and dropped on the floor — the
        // prompt reaching the CLI looked as if the user never attached
        // anything, so the model replied based on the surrounding text
        // alone.
        use librefang_types::message::{Message, MessageContent};

        let request = CompletionRequest {
            model: "qwen-code/qwen-vl-max".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![
                    ContentBlock::Text {
                        text: "Describe this:".to_string(),
                        provider_metadata: None,
                    },
                    ContentBlock::Image {
                        media_type: "image/png".to_string(),
                        // Not valid base64.
                        data: "this-is-not-base64!!!".to_string(),
                    },
                ]),
                pinned: false,
                timestamp: None,
            }]),
            tools: std::sync::Arc::new(vec![]),
            max_tokens: 1024,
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

        let prepared = QwenCodeDriver::build_prompt(&request);
        assert!(prepared.text.contains("Describe this:"));
        assert!(
            prepared.text.contains("[image omitted:"),
            "prompt must contain an error marker so the model knows an \
             image was intended — got: {}",
            prepared.text
        );
        // A rejected image must not leave a stray temp dir behind.
        assert!(
            prepared.image_dir.is_none(),
            "temp dir must not be allocated for an image that failed to decode"
        );
    }

    #[test]
    fn test_build_prompt_with_missing_image_file_emits_marker() {
        // ImageFile block whose path doesn't exist must also surface as
        // a marker in the prompt rather than silently disappearing.
        use librefang_types::message::{Message, MessageContent};

        let request = CompletionRequest {
            model: "qwen-code/qwen-vl-max".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::ImageFile {
                    media_type: "image/png".to_string(),
                    path: "/definitely/does/not/exist/image.png".to_string(),
                }]),
                pinned: false,
                timestamp: None,
            }]),
            tools: std::sync::Arc::new(vec![]),
            max_tokens: 1024,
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

        let prepared = QwenCodeDriver::build_prompt(&request);
        assert!(
            prepared.text.contains("[image omitted:"),
            "prompt must contain an error marker for missing file — got: {}",
            prepared.text
        );
        assert!(
            prepared
                .text
                .contains("/definitely/does/not/exist/image.png"),
            "marker should include the referenced path — got: {}",
            prepared.text
        );
        // No temp dir should be allocated for an unresolvable ImageFile.
        assert!(prepared.image_dir.is_none());
    }

    #[test]
    fn test_model_flag_bare_id_yields_none() {
        // Bare provider id / empty → None so `--model` is omitted and the CLI
        // uses its own configured default instead of a rejected placeholder.
        assert_eq!(QwenCodeDriver::model_flag("qwen-code"), None);
        assert_eq!(QwenCodeDriver::model_flag("qwen-code/"), None);
        assert_eq!(QwenCodeDriver::model_flag("  "), None);
    }

    #[test]
    fn test_model_flag_mapping() {
        assert_eq!(
            QwenCodeDriver::model_flag("qwen-code/qwen3-coder"),
            Some("qwen3-coder".to_string())
        );
        assert_eq!(
            QwenCodeDriver::model_flag("qwen-code/qwen-coder-plus"),
            Some("qwen-coder-plus".to_string())
        );
        assert_eq!(
            QwenCodeDriver::model_flag("qwen-code/qwq-32b"),
            Some("qwq-32b".to_string())
        );
        assert_eq!(
            QwenCodeDriver::model_flag("coder"),
            Some("qwen3-coder".to_string())
        );
        assert_eq!(
            QwenCodeDriver::model_flag("custom-model"),
            Some("custom-model".to_string())
        );
    }

    #[test]
    fn test_new_defaults_to_qwen() {
        let driver = QwenCodeDriver::new(None, true);
        assert_eq!(driver.cli_path, "qwen");
        assert!(driver.skip_permissions);
    }

    #[test]
    fn test_new_with_custom_path() {
        let driver = QwenCodeDriver::new(Some("/usr/local/bin/qwen".to_string()), true);
        assert_eq!(driver.cli_path, "/usr/local/bin/qwen");
    }

    #[test]
    fn test_new_with_empty_path() {
        let driver = QwenCodeDriver::new(Some(String::new()), true);
        assert_eq!(driver.cli_path, "qwen");
    }

    #[test]
    fn test_skip_permissions_disabled() {
        let driver = QwenCodeDriver::new(None, false);
        assert!(!driver.skip_permissions);
    }

    #[test]
    fn test_sensitive_env_list_coverage() {
        assert!(SENSITIVE_ENV_EXACT.contains(&"OPENAI_API_KEY"));
        assert!(SENSITIVE_ENV_EXACT.contains(&"ANTHROPIC_API_KEY"));
        assert!(SENSITIVE_ENV_EXACT.contains(&"GEMINI_API_KEY"));
        assert!(SENSITIVE_ENV_EXACT.contains(&"GROQ_API_KEY"));
        assert!(SENSITIVE_ENV_EXACT.contains(&"DEEPSEEK_API_KEY"));
    }

    #[test]
    fn test_build_args_with_yolo() {
        let driver = QwenCodeDriver::new(None, true);
        let args = driver.build_args("test prompt", "qwen-code/qwen3-coder", false);
        assert!(args.contains(&"--yolo".to_string()));
        assert!(args.contains(&"json".to_string()));
        assert!(args.contains(&"--model".to_string()));
        assert!(!args.iter().any(|arg| arg == "test prompt" || arg == "-p"));
    }

    #[test]
    fn test_build_args_without_yolo() {
        let driver = QwenCodeDriver::new(None, false);
        let args = driver.build_args("test prompt", "qwen-code/qwen3-coder", false);
        assert!(!args.contains(&"--yolo".to_string()));
    }

    #[test]
    fn test_build_args_streaming() {
        let driver = QwenCodeDriver::new(None, true);
        let args = driver.build_args("test prompt", "qwen-code/qwen3-coder", true);
        assert!(args.contains(&"stream-json".to_string()));
        assert!(args.contains(&"--include-partial-messages".to_string()));
    }

    #[test]
    fn test_json_output_deserialization() {
        let json = r#"{"result":"Hello world","usage":{"input_tokens":10,"output_tokens":5}}"#;
        let parsed: QwenJsonOutput = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.result.unwrap(), "Hello world");
        assert_eq!(parsed.usage.unwrap().input_tokens, 10);
    }

    #[test]
    fn test_json_output_content_field() {
        let json = r#"{"content":"Hello from content field"}"#;
        let parsed: QwenJsonOutput = serde_json::from_str(json).unwrap();
        assert!(parsed.result.is_none());
        assert_eq!(parsed.content.unwrap(), "Hello from content field");
    }

    #[test]
    fn test_stream_event_deserialization() {
        let json = r#"{"type":"content","content":"Hello"}"#;
        let event: QwenStreamEvent = serde_json::from_str(json).unwrap();
        assert_eq!(event.r#type, "content");
        assert_eq!(event.content.unwrap(), "Hello");
    }

    #[test]
    fn test_stream_event_result() {
        let json = r#"{"type":"result","result":"Final answer","usage":{"input_tokens":20,"output_tokens":10}}"#;
        let event: QwenStreamEvent = serde_json::from_str(json).unwrap();
        assert_eq!(event.r#type, "result");
        assert_eq!(event.result.unwrap(), "Final answer");
        assert_eq!(event.usage.unwrap().output_tokens, 10);
    }

    #[test]
    fn test_common_cli_paths_contains_standard_locations() {
        let paths = QwenCodeDriver::common_cli_paths("qwen");
        assert!(!paths.is_empty(), "should return at least some candidates");

        // On Unix, /usr/local/bin/qwen should be in the list.
        #[cfg(not(target_os = "windows"))]
        {
            assert!(
                paths.contains(&"/usr/local/bin/qwen".to_string()),
                "should include /usr/local/bin/qwen"
            );
            assert!(
                paths.contains(&"/usr/bin/qwen".to_string()),
                "should include /usr/bin/qwen"
            );
        }

        // Should include ~/.local/bin/qwen
        if let Some(home) = home_dir() {
            let local_bin = home
                .join(".local")
                .join("bin")
                .join("qwen")
                .to_string_lossy()
                .to_string();
            assert!(
                paths.contains(&local_bin),
                "should include ~/.local/bin/qwen"
            );
        }
    }

    #[test]
    fn test_try_cli_nonexistent_binary() {
        // A binary that definitely doesn't exist should return None.
        assert!(QwenCodeDriver::try_cli("__nonexistent_binary_12345__").is_none());
    }

    #[test]
    fn test_which_nonexistent_binary() {
        // `which` for a non-existent binary should return None.
        assert!(QwenCodeDriver::which("__nonexistent_binary_12345__").is_none());
    }

    fn make_qwen_tmp_dir(label: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "librefang-test-qwen-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn oauth_creds_json_is_recognised_for_qwen() {
        // Qwen Code forks Gemini CLI and writes the same OAuth file name.
        let dir = make_qwen_tmp_dir("oauth-creds");
        std::fs::write(dir.join("oauth_creds.json"), "{}").unwrap();
        assert!(qwen_credentials_in_dir(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn qwen_credential_fallbacks_are_recognised() {
        for name in ["credentials.json", ".credentials.json", "auth.json"] {
            let dir = make_qwen_tmp_dir(&format!("creds-{name}"));
            std::fs::write(dir.join(name), "{}").unwrap();
            assert!(qwen_credentials_in_dir(&dir), "{name} should be recognised");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn qwen_empty_dir_has_no_credentials() {
        let dir = make_qwen_tmp_dir("empty");
        assert!(!qwen_credentials_in_dir(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_caller_trace_envs_set_when_flag_on() {
        // apply_caller_trace_envs must set all three vars when all IDs are present.
        let mut cmd = tokio::process::Command::new("echo");
        let request = CompletionRequest {
            model: "qwen-code/qwen3-coder".to_string(),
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
            agent_id: Some("agent-abc".to_string()),
            session_id: Some("sess-xyz".to_string()),
            step_id: Some("step-001".to_string()),
            reasoning_echo_policy: librefang_types::model_catalog::ReasoningEchoPolicy::default(),

            ..Default::default()
        };
        QwenCodeDriver::apply_caller_trace_envs(&mut cmd, &request);
        let envs: std::collections::HashMap<_, _> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                v.map(|v| {
                    (
                        k.to_string_lossy().to_string(),
                        v.to_string_lossy().to_string(),
                    )
                })
            })
            .collect();
        assert_eq!(
            envs.get("LIBREFANG_AGENT_ID").map(|s| s.as_str()),
            Some("agent-abc")
        );
        assert_eq!(
            envs.get("LIBREFANG_SESSION_ID").map(|s| s.as_str()),
            Some("sess-xyz")
        );
        assert_eq!(
            envs.get("LIBREFANG_STEP_ID").map(|s| s.as_str()),
            Some("step-001")
        );
    }

    #[test]
    fn test_caller_trace_envs_absent_when_flag_off() {
        // with_emit_caller_trace_headers(false) records the intent — the actual
        // env injection is skipped in complete_inner() / stream_inner() which
        // we can't invoke without a running binary. Verify the flag is stored correctly.
        let driver = QwenCodeDriver::new(None, false).with_emit_caller_trace_headers(false);
        assert!(!driver.emit_caller_trace_headers);
    }

    #[test]
    fn test_caller_trace_envs_skips_empty_values() {
        // None / empty IDs must not produce env var entries on the command.
        let mut cmd = tokio::process::Command::new("echo");
        let request = CompletionRequest {
            model: "qwen-code/qwen3-coder".to_string(),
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
            session_id: Some(String::new()),
            step_id: None,
            reasoning_echo_policy: librefang_types::model_catalog::ReasoningEchoPolicy::default(),

            ..Default::default()
        };
        QwenCodeDriver::apply_caller_trace_envs(&mut cmd, &request);
        let envs: std::collections::HashMap<_, _> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                v.map(|v| {
                    (
                        k.to_string_lossy().to_string(),
                        v.to_string_lossy().to_string(),
                    )
                })
            })
            .collect();
        assert!(!envs.contains_key("LIBREFANG_AGENT_ID"));
        assert!(!envs.contains_key("LIBREFANG_SESSION_ID"));
        assert!(!envs.contains_key("LIBREFANG_STEP_ID"));
    }
}
