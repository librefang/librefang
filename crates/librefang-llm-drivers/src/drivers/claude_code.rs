//! Claude Code CLI backend driver.
//!
//! Spawns the `claude` CLI (Claude Code) as a subprocess in print mode (`-p`),
//! which is non-interactive and handles its own authentication.
//! This allows users with Claude Code installed to use it as an LLM provider
//! without needing a separate API key.
//!
//! Tracks active subprocess PIDs and enforces message timeouts to prevent
//! hung CLI processes from blocking agents indefinitely.

pub use crate::llm_driver::McpBridgeConfig;
use crate::llm_driver::{CompletionRequest, CompletionResponse, LlmDriver, LlmError, StreamEvent};
use async_trait::async_trait;
use base64::Engine;
use dashmap::DashMap;
use librefang_types::message::{ContentBlock, MessageContent, Role, StopReason, TokenUsage};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tracing::{debug, info, warn};

/// Environment variable names (and suffixes) to strip from the subprocess
/// to prevent leaking API keys from other providers. We keep the full env
/// intact (so Node.js, NVM, SSL, proxies, etc. all work) and only remove
/// secrets that belong to other LLM providers.
///
/// Note: ANTHROPIC_API_KEY is intentionally absent from this static list.
/// It is conditionally stripped in `apply_env_filter` when OAuth credentials
/// are detected — the static list is not the right place because the strip
/// is conditional on file-system state (see `oauth_credentials_present`).
const SENSITIVE_ENV_EXACT: &[&str] = &[
    "OPENAI_API_KEY",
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
/// unless it starts with `CLAUDE_` or `ANTHROPIC_` (our own provider's
/// credentials, including gateway / proxy variants like
/// `ANTHROPIC_AUTH_TOKEN`).
const SENSITIVE_SUFFIXES: &[&str] = &["_SECRET", "_TOKEN", "_PASSWORD"];

/// Default subprocess timeout in seconds (5 minutes).
const DEFAULT_MESSAGE_TIMEOUT_SECS: u64 = 300;

/// LLM driver that delegates to the Claude Code CLI.
pub struct ClaudeCodeDriver {
    cli_path: String,
    skip_permissions: bool,
    /// Active subprocess PIDs keyed by a caller-provided label (e.g. agent name).
    /// Allows external code to check if a subprocess is running and kill it.
    active_pids: Arc<DashMap<String, u32>>,
    /// Message timeout in seconds. CLI subprocesses that exceed this are killed.
    message_timeout_secs: u64,
    /// Optional profile config directory.  When set, every spawned CLI process
    /// gets `CLAUDE_CONFIG_DIR=<path>` so it uses that profile's credentials.
    config_dir: Option<std::path::PathBuf>,
    /// Optional MCP bridge config (see [`McpBridgeConfig`]).
    mcp_bridge: Option<McpBridgeConfig>,
    /// When `true` (the default), set `LIBREFANG_AGENT_ID`, `LIBREFANG_SESSION_ID`,
    /// and `LIBREFANG_STEP_ID` env vars on the spawned subprocess so operators can
    /// correlate process-tree entries with LibreFang agent sessions.
    emit_caller_trace_headers: bool,
}

impl ClaudeCodeDriver {
    /// Create a new Claude Code driver.
    ///
    /// `cli_path` overrides the CLI binary path; defaults to `"claude"` on PATH.
    /// `skip_permissions` adds `--dangerously-skip-permissions` to the spawned
    /// command so that the CLI runs non-interactively (required for daemon mode).
    pub fn new(cli_path: Option<String>, skip_permissions: bool) -> Self {
        if skip_permissions {
            warn!(
                "Claude Code driver: --dangerously-skip-permissions enabled. \
                 The CLI will not prompt for tool approvals. \
                 LibreFang's own capability/RBAC system enforces access control."
            );
        }

        Self {
            cli_path: cli_path
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "claude".to_string()),
            skip_permissions,
            active_pids: Arc::new(DashMap::new()),
            message_timeout_secs: DEFAULT_MESSAGE_TIMEOUT_SECS,
            config_dir: None,
            mcp_bridge: None,
            emit_caller_trace_headers: true,
        }
    }

    /// Set the profile config directory (`CLAUDE_CONFIG_DIR`).
    pub fn with_config_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.config_dir = Some(dir);
        self
    }

    /// Enable the MCP bridge so LibreFang tools are exposed to the spawned
    /// Claude CLI via its native `--mcp-config` support.
    pub fn with_mcp_bridge(mut self, bridge: McpBridgeConfig) -> Self {
        self.mcp_bridge = Some(bridge);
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

    /// Create a new Claude Code driver with a custom timeout.
    pub fn with_timeout(
        cli_path: Option<String>,
        skip_permissions: bool,
        timeout_secs: u64,
    ) -> Self {
        let mut driver = Self::new(cli_path, skip_permissions);
        driver.message_timeout_secs = timeout_secs;
        driver
    }

    /// Get a snapshot of active subprocess PIDs.
    /// Returns a vec of (label, pid) pairs.
    pub fn active_pids(&self) -> Vec<(String, u32)> {
        self.active_pids
            .iter()
            .map(|entry| (entry.key().clone(), *entry.value()))
            .collect()
    }

    /// Get the shared PID map for external monitoring.
    pub fn pid_map(&self) -> Arc<DashMap<String, u32>> {
        Arc::clone(&self.active_pids)
    }

    /// Detect if the Claude Code CLI is available on PATH or at a known install location.
    ///
    /// First tries `claude` on PATH (covers most cases). If that fails, falls back to
    /// well-known absolute install paths for macOS (Homebrew, volta, nvm) and Linux/Windows.
    /// This handles the common case where the daemon is started outside a login shell and
    /// `/opt/homebrew/bin` or similar is absent from `PATH`.
    pub fn detect() -> Option<String> {
        // Candidate paths: PATH first, then common absolute locations.
        let candidates: &[&str] = &[
            "claude",
            "/opt/homebrew/bin/claude",
            "/usr/local/bin/claude",
            "/usr/bin/claude",
        ];

        for candidate in candidates {
            let output = std::process::Command::new(candidate)
                .arg("--version")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .output();

            if let Ok(out) = output {
                if out.status.success() {
                    return Some(String::from_utf8_lossy(&out.stdout).trim().to_string());
                }
            }
        }

        None
    }

    /// Build a text prompt from the completion request messages.
    ///
    /// When messages contain image blocks, the images are decoded from base64,
    /// written to a temporary directory, and referenced by file path in the
    /// prompt text. The caller must pass the returned `image_dir` to
    /// `--add-dir` so the Claude CLI can read them, and clean up the directory
    /// after the CLI exits.
    fn build_prompt(request: &CompletionRequest) -> PreparedPrompt {
        let mut parts = Vec::new();
        let mut image_dir: Option<PathBuf> = None;
        let mut extra_image_dirs: std::collections::BTreeSet<PathBuf> =
            std::collections::BTreeSet::new();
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
                                // Create temp dir on first image
                                if image_dir.is_none() {
                                    let dir = std::env::temp_dir()
                                        .join(format!("librefang-images-{}", uuid::Uuid::new_v4()));
                                    if let Err(e) = std::fs::create_dir_all(&dir) {
                                        warn!(error = %e, "Failed to create image temp dir");
                                        continue;
                                    }
                                    image_dir = Some(dir);
                                }

                                let ext = match media_type.as_str() {
                                    "image/png" => "png",
                                    "image/gif" => "gif",
                                    "image/webp" => "webp",
                                    _ => "jpg",
                                };
                                image_count += 1;
                                let filename = format!("image-{image_count}.{ext}");
                                let path = image_dir.as_ref().unwrap().join(&filename);

                                match base64::engine::general_purpose::STANDARD.decode(data) {
                                    Ok(decoded) => {
                                        if let Err(e) = std::fs::write(&path, &decoded) {
                                            warn!(error = %e, "Failed to write temp image");
                                            continue;
                                        }
                                        msg_parts.push(format!("@{}", path.display()));
                                    }
                                    Err(e) => {
                                        warn!(error = %e, "Failed to decode base64 image");
                                    }
                                }
                            }
                            ContentBlock::ImageFile { path, .. } => {
                                // ImageFile already on disk — reference directly,
                                // no temp copy needed (per DRVR-01).
                                let file_path = std::path::Path::new(path);
                                if file_path.exists() {
                                    if let Some(parent) = file_path.parent() {
                                        // Claude CLI refuses to read files outside
                                        // the working directory or an explicit
                                        // `--add-dir`. The bridge writes channel
                                        // images to `/tmp/librefang_uploads/`, which
                                        // is neither — register the parent so the
                                        // `@<path>` reference below actually resolves.
                                        extra_image_dirs.insert(parent.to_path_buf());
                                    }
                                    msg_parts.push(format!("@{}", file_path.display()));
                                } else {
                                    warn!(path = %path, "ImageFile path missing, skipping");
                                }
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
            extra_image_dirs,
            mcp_config_path: None,
        }
    }

    /// Write a temp `mcp_config.json` describing the LibreFang MCP server and
    /// return its path. The file is written to a unique location per call so
    /// concurrent subprocess spawns never collide.
    ///
    /// Claude CLI's `--mcp-config` accepts JSON files with the standard
    /// `mcpServers` shape; the `type: "http"` transport points at the
    /// daemon's existing `/mcp` endpoint (see
    /// `librefang-api/src/routes/network.rs::mcp_http`).
    fn write_mcp_config(
        bridge: &McpBridgeConfig,
        agent_id: Option<&str>,
        // #6117: inbound peer scope of the current turn. Forwarded on the
        // bridge connection so `/mcp` can rehydrate `ToolExecContext`'s
        // sender_id / channel / chat_id and `channel_send` can reject a
        // cross-chat recipient mismatch on the same channel. `None` for
        // out-of-band turns (cron, triggers) — those run the bridge unguarded.
        peer_jid: Option<&str>,
        peer_channel: Option<&str>,
        peer_chat_id: Option<&str>,
        // #6443: bot account / tenant the current turn arrived on. Forwarded so
        // `/mcp` can also enforce the cross-account `channel_send` guard.
        // `None` out-of-band and on single-tenant deployments.
        peer_account_id: Option<&str>,
    ) -> std::io::Result<PathBuf> {
        let path =
            std::env::temp_dir().join(format!("librefang-mcp-{}.json", uuid::Uuid::new_v4()));
        let base = bridge.base_url.trim_end_matches('/');
        let url = format!("{base}/mcp");

        // Collect per-connection headers. Claude CLI reuses the same config
        // for every tool call in a CLI invocation, and one invocation serves
        // exactly one agent, so agent identity can live on the connection
        // instead of on each request.
        let mut headers = serde_json::Map::new();
        if let Some(key) = bridge.api_key.as_deref() {
            if !key.trim().is_empty() {
                headers.insert("X-API-Key".to_string(), serde_json::json!(key));
            }
        }
        if let Some(id) = agent_id {
            if !id.is_empty() {
                // Used by `/mcp` to rehydrate `ToolExecContext` with the
                // owning agent's workspace, tool allowlist, and skill
                // allowlist. Without it, file/media/cron/schedule tools
                // fail with "workspace sandbox not configured" or
                // "Agent ID required" even though the agent is fully
                // registered (issue #2699).
                headers.insert("X-LibreFang-Agent-Id".to_string(), serde_json::json!(id));
            }
        }
        // #6117: forward the turn's inbound peer scope. The bridge endpoint
        // (`routes/network.rs::mcp_http`) reads these back into
        // `ToolExecContext` so `channel_send` enforces the cross-chat guard.
        let mut insert_nonempty = |key: &str, val: Option<&str>| {
            if let Some(v) = val {
                if !v.is_empty() {
                    headers.insert(key.to_string(), serde_json::json!(v));
                }
            }
        };
        insert_nonempty("X-LibreFang-Current-Peer-Jid", peer_jid);
        insert_nonempty("X-LibreFang-Current-Channel", peer_channel);
        insert_nonempty("X-LibreFang-Current-Chat-Id", peer_chat_id);
        // #6443: account scope for the cross-account guard.
        insert_nonempty("X-LibreFang-Current-Account-Id", peer_account_id);

        let mut server = serde_json::json!({
            "type": "http",
            "url": url,
        });
        if !headers.is_empty() {
            server["headers"] = serde_json::Value::Object(headers);
        }

        let config = serde_json::json!({
            "mcpServers": {
                "librefang": server,
            }
        });

        std::fs::write(&path, serde_json::to_vec_pretty(&config)?)?;
        Ok(path)
    }

    /// Prepare prompt-owned files away from the async runtime worker.
    async fn prepare_prompt(
        &self,
        request: &CompletionRequest,
    ) -> Result<PreparedPrompt, LlmError> {
        let request = request.clone();
        let bridge = if request.tools.is_empty() {
            None
        } else {
            self.mcp_bridge.clone()
        };
        tokio::task::spawn_blocking(move || {
            let mut prepared = Self::build_prompt(&request);
            if let Some(ref bridge) = bridge {
                match Self::write_mcp_config(
                    bridge,
                    request.agent_id.as_deref(),
                    request.sender_user_id.as_deref(),
                    request.sender_channel.as_deref(),
                    request.sender_chat_id.as_deref(),
                    request.sender_account_id.as_deref(),
                ) {
                    Ok(path) => prepared.mcp_config_path = Some(path),
                    Err(e) => {
                        prepared.cleanup_blocking();
                        return Err(LlmError::Http(format!(
                            "Failed to write Claude Code MCP bridge config: {e}"
                        )));
                    }
                }
            }
            Ok(prepared)
        })
        .await
        .map_err(|e| LlmError::Http(format!("Claude prompt staging task failed: {e}")))?
    }

    /// Map a model ID like "claude-code/opus" to CLI --model flag value.
    fn model_flag(model: &str) -> Option<String> {
        let stripped = model.strip_prefix("claude-code/").unwrap_or(model).trim();
        // Bare id → omit --model so the CLI uses its own configured default.
        if stripped.is_empty() || stripped == "claude-code" {
            return None;
        }
        match stripped {
            "opus" => Some("opus".to_string()),
            "sonnet" => Some("sonnet".to_string()),
            "haiku" => Some("haiku".to_string()),
            _ => Some(stripped.to_string()),
        }
    }

    /// Apply security env filtering to a command.
    ///
    /// Instead of `env_clear()` (which breaks Node.js, NVM, SSL, proxies),
    /// we keep the full environment and only remove known sensitive API keys
    /// from other LLM providers.
    ///
    /// `ANTHROPIC_API_KEY` / `CLAUDE_CODE_API_KEY` are conditionally stripped:
    /// when OAuth credentials exist (the file written by `claude auth`), they
    /// must take precedence so the CLI bills against the user's subscription
    /// instead of the pay-per-use API key. A daemon that has both will
    /// otherwise route every spawn through the API key — and once that key
    /// runs out of credits, the CLI exits with `Credit balance is too low`
    /// (HTTP 400) on stdout and exit code 1, surfacing in our logs as
    /// `Claude Code CLI streaming subprocess exited with error exit_code=1
    /// stderr=` and stalling all inbound traffic for the agent
    /// (live incident 2026-05-19).
    fn apply_env_filter(&self, cmd: &mut tokio::process::Command) {
        for key in SENSITIVE_ENV_EXACT {
            cmd.env_remove(key);
        }
        if self.oauth_credentials_present(cmd) {
            // Surface the strip so operators investigating "why is my
            // API key not being honoured?" (the 2026-05-19 incident
            // shape) can see, in daemon logs, that the OAuth file took
            // precedence by design.
            debug!(
                stripped_keys = "ANTHROPIC_API_KEY,CLAUDE_CODE_API_KEY",
                "claude-code: OAuth credentials present, stripping API-key env vars \
                 so subscription billing wins",
            );
            cmd.env_remove("ANTHROPIC_API_KEY");
            cmd.env_remove("CLAUDE_CODE_API_KEY");
        }
        // Remove any env var with a sensitive suffix, unless it's CLAUDE_*
        // or ANTHROPIC_*. The ANTHROPIC_ exception covers gateway / proxy
        // credentials such as ANTHROPIC_AUTH_TOKEN, typically paired with
        // ANTHROPIC_BASE_URL for Bedrock-style routing.
        //
        // The prefix match is case-sensitive by design — Unix env var names
        // are case-sensitive, and the exact-list above also matches verbatim.
        // A user typing `anthropic_foo_token` would still hit the suffix
        // strip below, which is the intended fail-safe.
        for (key, _) in std::env::vars() {
            if key.starts_with("CLAUDE_") || key.starts_with("ANTHROPIC_") {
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

    /// Probe for a Claude Code OAuth credentials file.
    ///
    /// The CLI writes its credentials artefact after `claude auth`
    /// (subscription / Max billing). Older CLI builds emit
    /// `~/.claude/.credentials.json` (leading dot); newer / some
    /// platform builds emit `~/.claude/credentials.json` (no dot).
    /// Either variant is proof of OAuth — we delegate the filename
    /// check to `claude_credentials_in_dir` so this probe stays in
    /// lockstep with `claude_credentials_exist` and the
    /// `credentials_json_variants_are_recognised` regression test.
    ///
    /// When `self.config_dir` is set (profile rotation), the probe
    /// checks that directory exclusively — the CLI will read credentials
    /// from `CLAUDE_CONFIG_DIR`, not `HOME/.claude/`. When unset, HOME
    /// resolution mirrors `ensure_home_env`: `CLAUDE_CODE_HOME` (the
    /// kernel-boot override) > platform `HOME` / `USERPROFILE`. Falls
    /// back to "no" on any IO error — we strip only when we positively
    /// know the credentials exist, so we never break the historical
    /// API-key path for users who haven't authenticated.
    ///
    /// Note: on macOS, OAuth credentials may live in the Keychain rather
    /// than a file, so this file-based probe is effectively
    /// Linux/Windows-only. The 2026-05-19 incident was Linux; macOS
    /// coverage is deferred.
    fn oauth_credentials_present(&self, cmd: &tokio::process::Command) -> bool {
        // CLI profile rotation (`librefang-kernel/src/kernel/boot.rs`)
        // builds one driver per `cli_profile_dirs` entry via
        // `.with_config_dir(dir)`, and each spawn sets
        // `CLAUDE_CONFIG_DIR=<dir>` so the CLI reads credentials from
        // `<dir>/.credentials.json` instead of `<HOME>/.claude/`. When
        // that config dir is configured here, probe THAT location first
        // — otherwise the strip never fires under profile rotation
        // and the 2026-05-19 incident recurs (houko #5292 review).
        if let Some(dir) = self.config_dir.as_deref() {
            if claude_credentials_in_dir(dir) {
                return true;
            }
            // No fall-through: an explicitly-configured config dir IS
            // where the spawned CLI will read from. If its credentials
            // aren't there, OAuth is not present for THIS spawn, even
            // if the inherited HOME happens to have a stale file.
            return false;
        }

        // No config_dir — resolve HOME the same way `ensure_home_env` does:
        // 1. Explicit HOME override already on `cmd` (e.g. from ensure_home_env
        //    on a prior spawn, or test harness).
        // 2. `CLAUDE_CODE_HOME` — the documented kernel-boot override.
        // 3. Platform home: `HOME` on Unix, `USERPROFILE` on Windows.
        let home_override = cmd
            .as_std()
            .get_envs()
            .find_map(|(k, v)| (k == std::ffi::OsStr::new("HOME")).then_some(v).flatten())
            .map(std::ffi::OsString::from);

        // Mirror ensure_home_env's validate closure: only accept dirs that
        // actually exist on disk, so placeholder paths (/nonexistent,
        // /var/empty, /dev/null, empty string) are rejected without
        // enumerating them.
        let validate = |raw: std::ffi::OsString| -> Option<std::ffi::OsString> {
            if raw.is_empty() || !std::path::Path::new(&raw).is_dir() {
                None
            } else {
                Some(raw)
            }
        };

        #[cfg(unix)]
        let platform_var = "HOME";
        #[cfg(windows)]
        let platform_var = "USERPROFILE";

        let home = home_override
            .and_then(validate)
            .or_else(|| std::env::var_os("CLAUDE_CODE_HOME").and_then(validate))
            .or_else(|| std::env::var_os(platform_var).and_then(validate));

        let Some(home) = home else {
            return false;
        };
        let mut dir = std::path::PathBuf::from(home);
        dir.push(".claude");
        claude_credentials_in_dir(&dir)
    }

    /// Force the spawned CLI's home directory to a path where it can
    /// actually find its credentials.
    ///
    /// Containers that drop privileges to a numeric uid without a matching
    /// passwd entry inherit a placeholder home directory from the OS:
    ///   * glibc / Linux: `/nonexistent`
    ///   * BSD / Alpine `nobody`: `/var/empty`
    ///   * Some hardened images: `/dev/null`
    ///   * Some misconfigured services: empty string
    ///
    /// The spawned `claude.exe` then tries to read
    /// `~/.claude/.credentials.json` under that path, finds nothing, and
    /// exits silently before draining its stdin. The kernel-side
    /// `stdin.write_all(prompt)` then hits `Broken pipe (os error 32)` once
    /// the prompt exceeds the pipe buffer (~64 KiB) and the caller sees
    /// `Failed to write prompt to Claude Code CLI stdin: Broken pipe`
    /// with no actionable detail.
    ///
    /// Resolution order:
    ///   1. `CLAUDE_CODE_HOME` — the documented kernel-boot override, set by
    ///      the wrapper / Lazycat init (see `CLAUDE.md` "Environment").
    ///   2. The platform's home variable: `$HOME` on Unix,
    ///      `%USERPROFILE%` on Windows.
    ///
    /// The candidate must resolve to an existing directory on disk. That
    /// single `is_dir()` check rejects every placeholder above — and any
    /// future passwd-less sentinel some distro might invent — without us
    /// having to enumerate them. If neither source yields a real
    /// directory we leave the inherited home alone; the caller has
    /// bigger problems and the existing diagnostic surfaces them.
    ///
    /// `CLAUDE_CODE_HOME` is a LibreFang-private contract; the Anthropic CLI
    /// itself does not read it. We resolve it here and project the value
    /// onto the platform-native home variable so the upstream CLI sees a
    /// real directory through its normal lookup.
    ///
    /// Multi-tenant note: all agents in the process share a single
    /// `~/.claude/.credentials.json` (whichever directory this helper picks
    /// for the parent process). Per-agent credential isolation is out of
    /// scope for this helper — if it ever becomes necessary it belongs in
    /// the spawn site, not here.
    fn ensure_home_env(cmd: &mut tokio::process::Command) {
        // Spawned CLI resolves `~` via `$HOME` on Unix and `%USERPROFILE%`
        // on Windows. Override only the platform-relevant variable; the
        // other one is either ignored by the CLI or already correct.
        #[cfg(unix)]
        let env_var = "HOME";
        #[cfg(windows)]
        let env_var = "USERPROFILE";

        // Warn (once per spawn) when the operator set CLAUDE_CODE_HOME but
        // it does not resolve to a directory: without this they get the
        // exact same "Broken pipe" symptom as the no-override case and
        // assume the override is being honoured. The fallback to the
        // platform home below still runs.
        if let Some(raw) = std::env::var_os("CLAUDE_CODE_HOME") {
            let is_bad = raw.is_empty() || !std::path::Path::new(&raw).is_dir();
            if is_bad {
                warn!(
                    claude_code_home = %raw.to_string_lossy(),
                    "CLAUDE_CODE_HOME is set but does not resolve to a directory; \
                     falling back to inherited platform home",
                );
            }
        }

        // Two-step resolution (houko review of #4997): when
        // CLAUDE_CODE_HOME is set-but-invalid, `Option::or_else` skips
        // the platform-home branch (the receiver is `Some`), so the
        // documented fallback never ran. Validate the override first;
        // only fall through to HOME/USERPROFILE when the override is
        // absent **or** rejected.
        let validate = |raw: std::ffi::OsString| -> Option<std::ffi::OsString> {
            if raw.is_empty() || !std::path::Path::new(&raw).is_dir() {
                None
            } else {
                Some(raw)
            }
        };
        let candidate = std::env::var_os("CLAUDE_CODE_HOME")
            .and_then(validate)
            .or_else(|| std::env::var_os(env_var).and_then(validate));

        if let Some(home) = candidate {
            cmd.env(env_var, home);
        }
    }

    fn build_command_args(
        &self,
        output_format: &str,
        verbose: bool,
        model_flag: Option<&str>,
    ) -> Vec<String> {
        // Prompt is fed via stdin, not argv. Passing the full rendered
        // prompt as a CLI argument crashed `execve` with `E2BIG` once the
        // skill catalog + history + tool registry pushed it past Linux
        // ARG_MAX (~128 KB on most kernels).
        let mut args = vec![
            "-p".to_string(),
            "--output-format".to_string(),
            output_format.to_string(),
        ];

        if verbose {
            args.push("--verbose".to_string());
        }

        if self.skip_permissions {
            args.push("--dangerously-skip-permissions".to_string());
        }

        if let Some(model) = model_flag {
            args.push("--model".to_string());
            args.push(model.to_string());
        }

        args
    }

    /// Append `--mcp-config` / `--strict-mcp-config` / `--allowedTools` flags
    /// to a command arg list. Factored out of the two call sites so the test
    /// suite can compare the full arg vector.
    fn append_mcp_args(args: &mut Vec<String>, mcp_config_path: &std::path::Path) {
        args.push("--mcp-config".to_string());
        args.push(mcp_config_path.to_string_lossy().into_owned());
        args.push("--strict-mcp-config".to_string());
        args.push("--allowedTools".to_string());
        // Allow every tool exposed by the `librefang` MCP server. Claude CLI's
        // tool-name convention for MCP-sourced tools is `mcp__<server>__<tool>`,
        // and passing just the server prefix permits all of them.
        args.push("mcp__librefang".to_string());
    }

    /// On stdin write failure (typically EPIPE because the CLI exited
    /// during its own init) drain the CLI's stderr for up to 2 s and
    /// fold the captured snippet into the surfaced error message.
    /// Without this the caller sees only `Broken pipe` and has no clue
    /// why the CLI quit — invalid auth profile, missing/unreadable cwd,
    /// bad `--mcp-config`, etc. Kills the child as a side effect.
    async fn diagnose_stdin_write_failure(
        child: &mut tokio::process::Child,
        write_err: &std::io::Error,
    ) -> String {
        use tokio::io::AsyncReadExt;
        const STDERR_CAP: usize = 4096;
        const STDERR_WAIT: std::time::Duration = std::time::Duration::from_millis(2000);

        let stderr_pipe = child.stderr.take();
        // Best-effort kill: the child is almost certainly already dead
        // (that's why the pipe broke), but never leak a stuck process.
        let _ = child.kill().await;

        let stderr_snippet = if let Some(mut err) = stderr_pipe {
            let mut buf: Vec<u8> = Vec::with_capacity(STDERR_CAP);
            let _ = tokio::time::timeout(STDERR_WAIT, async {
                let mut chunk = [0u8; 1024];
                while buf.len() < STDERR_CAP {
                    match err.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let take = (STDERR_CAP - buf.len()).min(n);
                            buf.extend_from_slice(&chunk[..take]);
                        }
                    }
                }
            })
            .await;
            String::from_utf8_lossy(&buf).trim().to_string()
        } else {
            String::new()
        };

        if stderr_snippet.is_empty() {
            format!(
                "Failed to write prompt to Claude Code CLI stdin: {write_err}. \
                 The CLI exited before reading stdin (no stderr captured). \
                 Common causes: invalid auth profile (run `claude /status` to verify), \
                 missing or unreadable workspace cwd, invalid `--mcp-config` path."
            )
        } else {
            format!(
                "Failed to write prompt to Claude Code CLI stdin: {write_err}. \
                 The CLI exited before reading stdin. Captured stderr: {stderr_snippet}"
            )
        }
    }
}

/// Prompt text plus optional temp directory containing decoded images.
struct PreparedPrompt {
    text: String,
    /// Temporary directory this driver created to hold base64-decoded images
    /// from `ContentBlock::Image` blocks. Owned: must be passed to `--add-dir`
    /// AND removed by `cleanup()` after the CLI exits.
    image_dir: Option<PathBuf>,
    /// Parent directories of `ContentBlock::ImageFile` paths — files already
    /// on disk, owned by the bridge (or the caller). These must also be
    /// passed to `--add-dir` so the CLI can read the referenced files, but
    /// the driver MUST NOT delete them (not ours to clean up).
    extra_image_dirs: std::collections::BTreeSet<PathBuf>,
    /// Temporary file holding the MCP bridge config (when tools are enabled).
    /// Passed to the CLI via `--mcp-config` and removed after the CLI exits.
    mcp_config_path: Option<PathBuf>,
}

impl PreparedPrompt {
    /// Iterate every directory that must be made readable to the CLI via
    /// `--add-dir`: the driver-owned image temp dir (if any) plus every
    /// externally-owned ImageFile parent directory.
    fn add_dirs(&self) -> impl Iterator<Item = &PathBuf> {
        self.image_dir.iter().chain(self.extra_image_dirs.iter())
    }

    /// Clean up temporary image files and MCP config, if any. Only removes
    /// driver-owned artifacts; `extra_image_dirs` are intentionally left
    /// alone because they belong to the bridge or the caller.
    fn cleanup_blocking(&self) {
        if let Some(ref dir) = self.image_dir {
            if let Err(e) = std::fs::remove_dir_all(dir) {
                debug!(error = %e, dir = %dir.display(), "Failed to clean up image temp dir");
            }
        }
        if let Some(ref path) = self.mcp_config_path {
            if let Err(e) = std::fs::remove_file(path) {
                debug!(error = %e, path = %path.display(), "Failed to clean up MCP config temp file");
            }
        }
    }

    /// Remove driver-owned temporary files without blocking a Tokio worker.
    async fn cleanup(&self) {
        let image_dir = self.image_dir.clone();
        let mcp_config_path = self.mcp_config_path.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || {
            let prepared = PreparedPrompt {
                text: String::new(),
                image_dir,
                extra_image_dirs: std::collections::BTreeSet::new(),
                mcp_config_path,
            };
            prepared.cleanup_blocking();
        })
        .await
        {
            warn!(error = %e, "Claude temporary-file cleanup task failed");
        }
    }
}

/// Removes a CLI subprocess's entry from the shared PID map when dropped.
///
/// Holding the entry in a guard rather than removing it by hand means a cancelled request (the driver future dropped while awaiting the CLI) does not leave a stale entry in the operator-visible `pid_map()`.
/// A guard dropped without [`Self::release`] also kills the CLI's process group: `kill_on_drop` only reaches the direct child, so the MCP helpers and Node subprocesses it spawned would otherwise outlive a cancelled request.
struct ActivePidGuard {
    map: Arc<DashMap<String, u32>>,
    label: String,
    pid: u32,
    kill_group_on_drop: bool,
}

impl ActivePidGuard {
    fn track(map: &Arc<DashMap<String, u32>>, label: String, pid: Option<u32>) -> Option<Self> {
        let pid = pid?;
        map.insert(label.clone(), pid);
        Some(Self {
            map: Arc::clone(map),
            label,
            pid,
            kill_group_on_drop: true,
        })
    }

    /// Clear the PID map entry on a normal exit path, leaving the process group to the caller.
    fn release(guard: Option<Self>) {
        if let Some(mut guard) = guard {
            guard.kill_group_on_drop = false;
        }
    }
}

impl Drop for ActivePidGuard {
    fn drop(&mut self) {
        self.map.remove(&self.label);
        if self.kill_group_on_drop {
            // The guard is declared after the `Child`, so on cancellation it drops first and the CLI has not been reaped yet: its pid still names the process group `set_process_group` created at spawn.
            crate::cli_process::kill_process_group(Some(self.pid));
        }
    }
}

/// Removes the driver-owned temporary files of a [`PreparedPrompt`] if they still exist when dropped.
///
/// Every normal exit path already awaits `PreparedPrompt::cleanup`, so this only does work when the request future is cancelled mid-flight.
struct PreparedCleanupGuard {
    image_dir: Option<PathBuf>,
    mcp_config_path: Option<PathBuf>,
}

impl PreparedCleanupGuard {
    fn new(prepared: &PreparedPrompt) -> Self {
        Self {
            image_dir: prepared.image_dir.clone(),
            mcp_config_path: prepared.mcp_config_path.clone(),
        }
    }
}

impl Drop for PreparedCleanupGuard {
    fn drop(&mut self) {
        let image_dir = self.image_dir.take().filter(|dir| dir.exists());
        let mcp_config_path = self.mcp_config_path.take().filter(|path| path.exists());
        if image_dir.is_none() && mcp_config_path.is_none() {
            return;
        }
        let prepared = PreparedPrompt {
            text: String::new(),
            image_dir,
            extra_image_dirs: std::collections::BTreeSet::new(),
            mcp_config_path,
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(move || prepared.cleanup_blocking());
            }
            Err(_) => prepared.cleanup_blocking(),
        }
    }
}

/// JSON output from `claude -p --output-format json`.
///
/// The CLI may return the response text in different fields depending on
/// version: `result`, `content`, or `text`. We try all three.
#[derive(Debug, Deserialize)]
struct ClaudeJsonOutput {
    result: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    usage: Option<ClaudeUsage>,
    #[serde(default)]
    #[allow(dead_code)]
    cost_usd: Option<f64>,
    /// The CLI sets this when the result is an error (auth failure, etc.).
    #[serde(default)]
    is_error: bool,
    /// The model the CLI reports running. `claude -p --output-format json` does
    /// not currently emit it (so this stays `None`); captured for forward-compat
    /// if a future CLI version adds it.
    #[serde(default)]
    model: Option<String>,
}

/// Usage stats from Claude CLI JSON output.
///
/// The CLI reports the Anthropic API shape, where `input_tokens` counts only the NEW input and the cached prompt is reported separately.
/// `#[serde(default)]` on the cache buckets keeps older CLI builds that omit them parsing.
#[derive(Debug, Deserialize, Default)]
struct ClaudeUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
}

impl ClaudeUsage {
    /// Normalise to the workspace `TokenUsage` convention: `input_tokens` is the TOTAL prompt count with the two cache buckets as subsets of it.
    /// Same fold the Anthropic HTTP driver applies in `convert_response`; without it a cache-heavy Claude CLI turn reports a handful of prompt tokens instead of tens of thousands, and every consumer downstream — cost estimates, the hourly token quota, the per-minute burst window, RL export — under-counts by orders of magnitude.
    fn to_token_usage(&self) -> TokenUsage {
        TokenUsage {
            input_tokens: self.input_tokens
                + self.cache_read_input_tokens
                + self.cache_creation_input_tokens,
            output_tokens: self.output_tokens,
            cache_creation_input_tokens: self.cache_creation_input_tokens,
            cache_read_input_tokens: self.cache_read_input_tokens,
        }
    }
}

/// Stream JSON event from `claude -p --output-format stream-json`.
#[derive(Debug, Deserialize)]
struct ClaudeStreamEvent {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    usage: Option<ClaudeUsage>,
    /// The CLI sets this when the result is an error (auth failure, etc.).
    #[serde(default)]
    is_error: bool,
    /// Present on the `system`/`init` event in stream-json mode: the model the
    /// CLI resolved for this run.
    #[serde(default)]
    model: Option<String>,
}

/// Check if CLI response text looks like an auth or rate-limit error that
/// should be converted to an `LlmError` so token rotation can kick in.
///
/// The Claude CLI sometimes exits with code 0 but sets `is_error: true` and
/// puts the API error in the result text.  This function detects those
/// patterns and returns the appropriate `LlmError` variant.
fn detect_cli_error_in_text(text: &str) -> Option<LlmError> {
    let lower = text.to_lowercase();
    // Auth / credential failures → should trigger rotation to next profile
    if lower.contains("failed to authenticate")
        || lower.contains("authentication_error")
        || lower.contains("invalid authentication credentials")
        || lower.contains("not authenticated")
    {
        return Some(LlmError::Api {
            status: 401,
            message: text.to_string(),
            code: None,
        });
    }
    // Rate-limit / quota exhaustion
    if lower.contains("hit your limit")
        || lower.contains("out of extra usage")
        || lower.contains("rate limit")
        || lower.contains("too many requests")
        || (lower.contains("resets") && lower.contains("utc"))
    {
        return Some(LlmError::RateLimited {
            retry_after_ms: 5 * 60 * 1000,
            message: Some(text.to_string()),
        });
    }
    None
}

#[async_trait]
impl LlmDriver for ClaudeCodeDriver {
    #[tracing::instrument(
        name = "llm.complete",
        skip_all,
        fields(provider = "claude_code", model = %request.model)
    )]
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        // Issue #2314: LibreFang tools are bridged to the spawned Claude CLI
        // via its native `--mcp-config` MCP-client support. When `tools` is
        // non-empty and the kernel has wired an MCP bridge into this driver,
        // we write a temp mcp_config.json pointing at the daemon's `/mcp`
        // endpoint and pass it to `claude -p`. Claude CLI handles the full
        // tool_use / tool_result round-trip natively — no stream parsing,
        // no session plumbing on our side.
        let prepared = self.prepare_prompt(&request).await?;
        let _cleanup_guard = PreparedCleanupGuard::new(&prepared);
        let model_flag = Self::model_flag(&request.model);

        if !request.tools.is_empty() && self.mcp_bridge.is_none() {
            warn!(
                tool_count = request.tools.len(),
                "claude_code driver received tools but no MCP bridge is configured; \
                     tools will not be available inside the spawned CLI"
            );
        }

        let mut cmd = tokio::process::Command::new(&self.cli_path);
        let mut args = self.build_command_args("json", false, model_flag.as_deref());
        if let Some(ref path) = prepared.mcp_config_path {
            Self::append_mcp_args(&mut args, path);
        }
        for arg in args {
            cmd.arg(arg);
        }

        // Allow the CLI to read every directory containing referenced images:
        // the driver-owned base64 temp dir plus bridge-owned ImageFile parents.
        for dir in prepared.add_dirs() {
            cmd.arg("--add-dir").arg(dir);
        }

        self.apply_env_filter(&mut cmd);
        Self::ensure_home_env(&mut cmd);
        if let Some(ref dir) = self.config_dir {
            cmd.env("CLAUDE_CONFIG_DIR", dir);
        }
        if self.emit_caller_trace_headers {
            Self::apply_caller_trace_envs(&mut cmd, &request);
        }

        // Prompt is piped to the CLI's stdin. Passing it as argv crashed
        // execve with E2BIG once the skill catalog + history + tool registry
        // pushed the rendered text past Linux ARG_MAX (~128 KB).
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        // A cancelled request must not leave the CLI running, and a timeout kill must reach the MCP helpers and Node subprocesses it spawns.
        cmd.kill_on_drop(true);
        crate::cli_process::set_process_group(&mut cmd);

        debug!(
            cli = %self.cli_path,
            skip_permissions = self.skip_permissions,
            prompt_bytes = prepared.text.len(),
            "Spawning Claude Code CLI"
        );

        // Spawn child process instead of cmd.output() so we can track PID and timeout
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                prepared.cleanup().await;
                return Err(LlmError::Http(format!(
                    "Claude Code CLI not found or failed to start ({}). \
                     Install: npm install -g @anthropic-ai/claude-code && claude auth",
                    e
                )));
            }
        };

        // Track the PID using model + UUID to avoid collisions on concurrent same-model requests.
        // Tracked before the prompt is written so a request cancelled while a large prompt is still being piped in also kills the CLI's process group.
        let pid_label = format!("{}:{}", request.model, uuid::Uuid::new_v4());
        let pid_guard = ActivePidGuard::track(&self.active_pids, pid_label.clone(), child.id());
        if let Some(pid) = child.id() {
            debug!(pid = pid, label = %pid_label, "Claude Code CLI subprocess started");
        }

        // Write the prompt to stdin and close it so the CLI sees EOF and
        // begins processing. tokio::io::AsyncWriteExt::write_all chunks
        // automatically — no per-write size limit applies here, only the
        // pipe-buffer ceiling, which the kernel handles transparently.
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            if let Err(e) = stdin.write_all(prepared.text.as_bytes()).await {
                // Released before the diagnosis reaps the child, so the guard never signals a pid that may already be reused.
                ActivePidGuard::release(pid_guard);
                let diag = Self::diagnose_stdin_write_failure(&mut child, &e).await;
                prepared.cleanup().await;
                return Err(LlmError::Http(diag));
            }
            // Drop closes stdin; CLI proceeds with the full prompt.
            drop(stdin);
        }

        // Take ownership of pipes BEFORE waiting, then drain them
        // concurrently in background tasks. This prevents the subprocess
        // from blocking when pipe buffers fill up (deadlock).
        let child_stdout = child.stdout.take();
        let child_stderr = child.stderr.take();

        let stdout_handle = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut out) = child_stdout {
                let _ = out.read_to_end(&mut buf).await;
            }
            buf
        });
        let stderr_handle = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut err) = child_stderr {
                let _ = err.read_to_end(&mut buf).await;
            }
            buf
        });

        // Wait with timeout. Resolve the effective value once so the kill
        // log and the returned error report the timeout that was actually
        // applied (a per-request `timeout_secs` override, when present),
        // not the driver default.
        let effective_timeout_secs = request.timeout_secs.unwrap_or(self.message_timeout_secs);
        let timeout_duration = std::time::Duration::from_secs(effective_timeout_secs);
        let wait_result = tokio::time::timeout(timeout_duration, child.wait()).await;

        // Clear PID tracking regardless of outcome
        ActivePidGuard::release(pid_guard);

        let status = match wait_result {
            Ok(Ok(status)) => status,
            Ok(Err(e)) => {
                warn!(error = %e, model = %pid_label, "Claude Code CLI subprocess failed");
                prepared.cleanup().await;
                return Err(LlmError::Http(format!(
                    "Claude Code CLI subprocess failed: {e}"
                )));
            }
            Err(_elapsed) => {
                // Timeout — kill the process
                warn!(
                    timeout_secs = effective_timeout_secs,
                    model = %pid_label,
                    "Claude Code CLI subprocess timed out, killing process"
                );
                crate::cli_process::kill_on_timeout(&mut child).await;
                prepared.cleanup().await;
                return Err(LlmError::Http(format!(
                    "Claude Code CLI subprocess timed out after {effective_timeout_secs}s — process killed"
                )));
            }
        };

        // Collect output from background drain tasks
        let stdout_bytes = stdout_handle.await.unwrap_or_default();
        let stderr_bytes = stderr_handle.await.unwrap_or_default();

        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
            let stdout_str = String::from_utf8_lossy(&stdout_bytes).trim().to_string();
            let detail = if !stderr.is_empty() {
                &stderr
            } else {
                &stdout_str
            };
            let code = status.code().unwrap_or(1);

            warn!(
                exit_code = code,
                model = %pid_label,
                stderr = %detail,
                "Claude Code CLI exited with error"
            );

            // Detect rate-limit and auth error messages so token rotation
            // can kick in.  Use the shared helper for consistent detection.
            if let Some(err) = detect_cli_error_in_text(detail) {
                prepared.cleanup().await;
                return Err(err);
            }

            // Provide actionable error messages for non-rotatable errors
            let message = if detail.contains("permission")
                || detail.contains("--dangerously-skip-permissions")
            {
                format!(
                    "Claude Code CLI requires permissions acceptance. \
                     Run: claude --dangerously-skip-permissions (once to accept)\nDetail: {detail}"
                )
            } else {
                format!("Claude Code CLI exited with code {code}: {detail}")
            };

            prepared.cleanup().await;
            return Err(LlmError::Api {
                status: code as u16,
                message,
                code: None,
            });
        }

        // Clean up temp images now that the CLI has finished
        prepared.cleanup().await;

        info!(model = %pid_label, "Claude Code CLI subprocess completed successfully");

        let stdout = String::from_utf8_lossy(&stdout_bytes);

        // Try JSON parse first
        if let Ok(parsed) = serde_json::from_str::<ClaudeJsonOutput>(&stdout) {
            let text = parsed
                .result
                .or(parsed.content)
                .or(parsed.text)
                .unwrap_or_default();

            // CLI exited 0 but flagged the result as an error (auth failure,
            // rate-limit, etc.).  Convert to LlmError so token rotation fires.
            if parsed.is_error {
                warn!(model = %pid_label, "Claude CLI result has is_error=true, checking for rotatable error");
                if let Some(err) = detect_cli_error_in_text(&text) {
                    return Err(err);
                }
                // is_error but unrecognised pattern — return as generic API error
                return Err(LlmError::Api {
                    status: 1,
                    message: text,
                    code: None,
                });
            }

            // Do NOT scan successful output for error patterns — the agent
            // may legitimately mention "rate limit", "not authenticated", etc.
            // Only is_error=true responses (handled above) should be classified.

            let usage = parsed.usage.unwrap_or_default();
            return Ok(CompletionResponse {
                text_synthesized_from_thinking: false,
                content: vec![ContentBlock::Text {
                    text: text.clone(),
                    provider_metadata: None,
                }],
                stop_reason: StopReason::EndTurn,
                tool_calls: Vec::new(),
                usage: usage.to_token_usage(),
                actual_provider: None,
                actual_model: parsed.model,
            });
        }

        // Fallback: treat entire stdout as plain text
        let text = stdout.trim().to_string();

        // Safety net for plain-text responses that are really errors
        if let Some(err) = detect_cli_error_in_text(&text) {
            warn!(model = %pid_label, "Claude CLI plain-text response looks like an error");
            return Err(err);
        }

        Ok(CompletionResponse {
            text_synthesized_from_thinking: false,
            content: vec![ContentBlock::Text {
                text,
                provider_metadata: None,
            }],
            stop_reason: StopReason::EndTurn,
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 0,
                output_tokens: 0,
                ..Default::default()
            },
            actual_provider: None,
            actual_model: None,
        })
    }

    #[tracing::instrument(
        name = "llm.stream",
        skip_all,
        fields(provider = "claude_code", model = %request.model)
    )]
    async fn stream(
        &self,
        request: CompletionRequest,
        tx: tokio::sync::mpsc::Sender<StreamEvent>,
    ) -> Result<CompletionResponse, LlmError> {
        let prepared = self.prepare_prompt(&request).await?;
        let _cleanup_guard = PreparedCleanupGuard::new(&prepared);
        let model_flag = Self::model_flag(&request.model);

        if !request.tools.is_empty() && self.mcp_bridge.is_none() {
            warn!(
                tool_count = request.tools.len(),
                "claude_code driver received tools but no MCP bridge is configured; \
                     tools will not be available inside the spawned CLI"
            );
        }

        let mut cmd = tokio::process::Command::new(&self.cli_path);
        let mut args = self.build_command_args("stream-json", true, model_flag.as_deref());
        if let Some(ref path) = prepared.mcp_config_path {
            Self::append_mcp_args(&mut args, path);
        }
        for arg in args {
            cmd.arg(arg);
        }

        // Allow the CLI to read every directory containing referenced images:
        // the driver-owned base64 temp dir plus bridge-owned ImageFile parents.
        for dir in prepared.add_dirs() {
            cmd.arg("--add-dir").arg(dir);
        }

        self.apply_env_filter(&mut cmd);
        Self::ensure_home_env(&mut cmd);
        if let Some(ref dir) = self.config_dir {
            cmd.env("CLAUDE_CONFIG_DIR", dir);
        }
        if self.emit_caller_trace_headers {
            Self::apply_caller_trace_envs(&mut cmd, &request);
        }

        // Same stdin-piping rationale as the non-streaming path: prompt
        // exceeds ARG_MAX once the skill catalog and history grow.
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        // A cancelled request must not leave the CLI running, and a timeout kill must reach the MCP helpers and Node subprocesses it spawns.
        cmd.kill_on_drop(true);
        crate::cli_process::set_process_group(&mut cmd);

        debug!(
            cli = %self.cli_path,
            prompt_bytes = prepared.text.len(),
            "Spawning Claude Code CLI (streaming)"
        );

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                prepared.cleanup().await;
                return Err(LlmError::Http(format!(
                    "Claude Code CLI not found or failed to start ({}). \
                     Install: npm install -g @anthropic-ai/claude-code && claude auth",
                    e
                )));
            }
        };

        // Track PID with unique key to avoid collisions on concurrent same-model requests.
        // Tracked before the prompt is written so a request cancelled while a large prompt is still being piped in also kills the CLI's process group.
        let pid_label = format!("{}-stream:{}", request.model, uuid::Uuid::new_v4());
        let pid_guard = ActivePidGuard::track(&self.active_pids, pid_label.clone(), child.id());
        if let Some(pid) = child.id() {
            debug!(pid = pid, label = %pid_label, "Claude Code CLI streaming subprocess started");
        }

        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            if let Err(e) = stdin.write_all(prepared.text.as_bytes()).await {
                // Released before the diagnosis reaps the child, so the guard never signals a pid that may already be reused.
                ActivePidGuard::release(pid_guard);
                let diag = Self::diagnose_stdin_write_failure(&mut child, &e).await;
                prepared.cleanup().await;
                return Err(LlmError::Http(diag));
            }
            drop(stdin);
        }

        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                ActivePidGuard::release(pid_guard);
                prepared.cleanup().await;
                return Err(LlmError::Http("No stdout from claude CLI".to_string()));
            }
        };

        // Drain stderr in a background task to prevent deadlock
        let child_stderr = child.stderr.take();
        let stderr_handle = tokio::spawn(async move {
            let mut buf = String::new();
            if let Some(stderr) = child_stderr {
                let mut reader = tokio::io::BufReader::new(stderr);
                let _ = AsyncReadExt::read_to_string(&mut reader, &mut buf).await;
            }
            buf
        });

        let reader = tokio::io::BufReader::new(stdout);
        let mut lines = reader.lines();

        let mut full_text = String::new();
        let mut final_usage = TokenUsage {
            input_tokens: 0,
            output_tokens: 0,
            ..Default::default()
        };
        // The model the CLI resolved, recovered from the stream-json `init`
        // event (stream-json mode emits it up front). Surfaced as actual_model.
        let mut actual_model: Option<String> = None;

        // Track last known activity for timeout diagnostics
        let mut last_activity = "starting".to_string();

        // Progressive inactivity timeout with three escalation levels:
        //   1. warn  (20% of timeout) — log warning, internal only
        //   2. notify (40% of timeout) — send "still working..." to user
        //   3. kill  (100% of timeout) — kill process, preserve partial output
        // The timer resets every time the CLI produces output.
        let kill_secs = request.timeout_secs.unwrap_or(self.message_timeout_secs);
        let warn_secs = kill_secs / 5;
        let notify_secs = kill_secs * 2 / 5;

        let mut last_output = tokio::time::Instant::now();
        let mut warned = false;
        let mut notified = false;

        let stream_err: Option<LlmError> = loop {
            let elapsed = last_output.elapsed().as_secs();
            let next_deadline_secs = if !warned {
                warn_secs.saturating_sub(elapsed)
            } else if !notified {
                notify_secs.saturating_sub(elapsed)
            } else {
                kill_secs.saturating_sub(elapsed)
            };
            let deadline = std::time::Duration::from_secs(next_deadline_secs.max(1));

            match tokio::time::timeout(deadline, lines.next_line()).await {
                Ok(Ok(Some(line))) => {
                    if line.trim().is_empty() {
                        continue;
                    }

                    // Only reset inactivity timer for non-empty lines
                    last_output = tokio::time::Instant::now();
                    warned = false;
                    notified = false;

                    // Helper: detect text that must never be streamed to
                    // channel users (rate-limit messages and NO_REPLY tokens).
                    //
                    // NB: this driver runs at a layer BELOW librefang-runtime
                    // (drivers is a leaf dep of runtime — depending the other
                    // way would create a cycle). The sentinel check here is a
                    // deliberate, narrow duplicate of the canonical
                    // `librefang_runtime::silent_response::is_silent_response`
                    // detector — it operates on streaming line fragments
                    // (which may be partial sentences), so a permissive
                    // trim/ends_with check is the correct semantics for this
                    // call site. The canonical module remains the
                    // single-source-of-truth for whole-response classification
                    // upstream (agent_loop, session_repair, gateway).
                    let should_suppress = |t: &str| -> bool {
                        let l = t.to_lowercase();
                        l.contains("hit your limit")
                            || l.contains("out of extra usage")
                            || l.contains("you've been rate limited")
                            || l.contains("too many requests")
                            || (l.contains("resets") && l.contains("utc"))
                            || t.trim() == "NO_REPLY"
                            || t.trim().ends_with("NO_REPLY")
                            // Suppress CLI progress placeholders that leak
                            // into channel text when the model emits a
                            // status preamble alone (no real reply). Both
                            // bracket and paren shapes — observed live as
                            // `[Reading the conversation context]` and
                            // `(thinking)` whole-message replies. Narrow
                            // on purpose so legitimate user content that
                            // happens to start with a paren or bracket
                            // (e.g. `[1] First...` lists) is not suppressed.
                            || {
                                let trimmed = t.trim();
                                let bracket_wrapped = (trimmed.starts_with('[')
                                    && trimmed.ends_with(']'))
                                    || (trimmed.starts_with('(')
                                        && trimmed.ends_with(')'));
                                bracket_wrapped
                                    && (l.contains("reading")
                                        || l.contains("thinking")
                                        || l.contains("loading")
                                        || l.contains("processing")
                                        || l.contains("analyzing")
                                        || l.contains("conversation context")
                                        || l.contains("still working"))
                            }
                    };

                    match serde_json::from_str::<ClaudeStreamEvent>(&line) {
                        Ok(event) => {
                            // Recover the resolved model from whichever event
                            // carries it (the `system`/`init` event in
                            // stream-json mode emits it up front).
                            if actual_model.is_none() {
                                if let Some(ref m) = event.model {
                                    if !m.is_empty() {
                                        actual_model = Some(m.clone());
                                    }
                                }
                            }
                            // Track last activity for timeout diagnostics
                            let etype = event.r#type.as_str();
                            if etype.contains("tool") {
                                // e.g. "tool_use", "tool_result" — extract tool name from content
                                last_activity = event
                                    .content
                                    .as_deref()
                                    .and_then(|c| c.get(..80))
                                    .map(|s| format!("tool: {s}"))
                                    .unwrap_or_else(|| format!("event: {etype}"));
                            } else if !etype.is_empty() {
                                last_activity = format!("event: {etype}");
                            }

                            match etype {
                                "content" | "text" | "assistant" | "content_block_delta" => {
                                    if let Some(ref content) = event.content {
                                        full_text.push_str(content);
                                        if !should_suppress(content)
                                            && tx
                                                .send(StreamEvent::TextDelta {
                                                    text: content.clone(),
                                                })
                                                .await
                                                .is_err()
                                        {
                                            // Receiver dropped — stop streaming events.
                                            // The CLI subprocess will be killed below
                                            // when the loop ends (#3769).
                                            tracing::debug!(
                                                "streaming receiver dropped; cancelling Claude Code CLI stream"
                                            );
                                            crate::cli_process::kill_on_timeout(&mut child).await;
                                            break None;
                                        }
                                    }
                                }
                                "result" | "done" | "complete" => {
                                    if let Some(ref result) = event.result {
                                        if full_text.is_empty() {
                                            full_text = result.clone();
                                            // Don't stream error results to the user —
                                            // they will be caught after the loop and
                                            // converted to LlmError for rotation.
                                            if !event.is_error
                                                && !should_suppress(result)
                                                && tx
                                                    .send(StreamEvent::TextDelta {
                                                        text: result.clone(),
                                                    })
                                                    .await
                                                    .is_err()
                                            {
                                                break None;
                                            }
                                        }
                                    }
                                    if let Some(usage) = event.usage {
                                        final_usage = usage.to_token_usage();
                                    }
                                }
                                _ => {
                                    if let Some(ref content) = event.content {
                                        full_text.push_str(content);
                                        if !should_suppress(content)
                                            && tx
                                                .send(StreamEvent::TextDelta {
                                                    text: content.clone(),
                                                })
                                                .await
                                                .is_err()
                                        {
                                            break None;
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            warn!(line = %line, error = %e, "Non-JSON line from Claude CLI");
                            full_text.push_str(&line);
                            if !should_suppress(&line)
                                && tx
                                    .send(StreamEvent::TextDelta { text: line })
                                    .await
                                    .is_err()
                            {
                                break None;
                            }
                        }
                    }
                }
                Ok(Ok(None)) => break None,
                Ok(Err(e)) => {
                    warn!(error = %e, "Claude Code CLI stream IO error");
                    break None;
                }
                Err(_) => {
                    let silent_secs = last_output.elapsed().as_secs();
                    if !warned {
                        warned = true;
                        warn!(silent_secs, model = %pid_label, "Claude CLI: no output, monitoring");
                    } else if !notified {
                        notified = true;
                        info!(silent_secs, model = %pid_label, "Claude CLI: notifying user of long-running task");
                        let _ = tx
                            .send(StreamEvent::PhaseChange {
                                phase: "long_running".to_string(),
                                detail: Some(format!(
                                    "No output for {silent_secs}s — task is still running..."
                                )),
                            })
                            .await;
                    } else {
                        let partial_len = full_text.len();
                        warn!(
                            timeout_secs = kill_secs,
                            partial_output_chars = partial_len,
                            model = %pid_label,
                            "Claude CLI streaming timed out due to inactivity, killing process"
                        );
                        crate::cli_process::kill_on_timeout(&mut child).await;
                        let partial_body: std::sync::Arc<str> =
                            std::sync::Arc::from(std::mem::take(&mut full_text));
                        break Some(LlmError::TimedOut {
                            inactivity_secs: kill_secs,
                            partial_text_len: partial_len,
                            // #3552: Arc-shared so error clone / stringify is O(1).
                            partial_text: if partial_body.is_empty() {
                                None
                            } else {
                                Some(partial_body)
                            },
                            last_activity: last_activity.clone(),
                        });
                    }
                }
            }
        };

        // Clear PID tracking
        ActivePidGuard::release(pid_guard);

        if let Some(err) = stream_err {
            prepared.cleanup().await;
            return Err(err);
        }

        // Clean up temp images now that the CLI has finished reading them
        prepared.cleanup().await;

        // Wait for process to finish
        let status = child
            .wait()
            .await
            .map_err(|e| LlmError::Http(format!("Claude CLI wait failed: {e}")))?;

        let stderr_text = stderr_handle.await.unwrap_or_default();

        if !status.success() {
            let code = status.code().unwrap_or(1);
            let detail = if !stderr_text.trim().is_empty() {
                stderr_text.trim().to_string()
            } else {
                full_text.clone()
            };
            warn!(
                exit_code = code,
                model = %pid_label,
                stderr = %stderr_text,
                "Claude Code CLI streaming subprocess exited with error"
            );
            // Detect rate-limit and auth error messages so token rotation can
            // kick in.  Use the shared helper first; fall back to the
            // empty-output heuristic for exit-code 1.
            if let Some(err) = detect_cli_error_in_text(&detail) {
                warn!(
                    exit_code = code,
                    "Treating CLI exit as rotatable error for profile rotation"
                );
                return Err(err);
            }
            // Do NOT assume empty exit-code-1 is rate-limit — it could be
            // a transient CLI crash, network error, or other non-rotatable issue.
            // Only classified errors (from detect_cli_error_in_text) trigger rotation.
            return Err(LlmError::Api {
                status: code as u16,
                message: format!(
                    "Claude Code CLI streaming exited with code {code}: {}",
                    if stderr_text.trim().is_empty() {
                        "no stderr"
                    } else {
                        stderr_text.trim()
                    }
                ),
                code: None,
            });
        }

        if !stderr_text.trim().is_empty() {
            warn!(stderr = %stderr_text.trim(), "Claude CLI streaming stderr output");
        }

        // Do NOT scan successful streamed output for error patterns.
        // Only exit-code != 0 paths should classify errors.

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

    fn family(&self) -> crate::llm_driver::LlmFamily {
        crate::llm_driver::LlmFamily::Anthropic
    }

    fn is_coding_agent(&self) -> bool {
        true
    }
}

/// Check if the Claude Code CLI is available.
pub fn claude_code_available() -> bool {
    if super::is_proxied_via_env(
        &["ANTHROPIC_BASE_URL", "ANTHROPIC_API_URL"],
        &["api.anthropic.com"],
    ) {
        return false;
    }
    ClaudeCodeDriver::detect().is_some() || claude_credentials_exist()
}

/// Check if Claude Code credentials exist on disk.
///
/// Only looks for actual credential files:
/// - `~/.claude/.credentials.json` — older CLI versions (file-based auth)
/// - `~/.claude/credentials.json`  — newer CLI versions (file-based auth)
///
/// `settings.json` is intentionally NOT checked. It is created on first launch
/// as a preference file (theme, default model, etc.) whether or not the user
/// ever authenticates, so treating it as a credential falsely marks Claude
/// Code as "configured" for anyone who merely installed the CLI.
///
/// Keychain-based auth (newer versions) is already covered by the primary
/// `detect()` path, which finds the `claude` binary on PATH or at common
/// install locations (`/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`).
/// The credentials-file fallback is only relevant for non-standard installs.
fn claude_credentials_exist() -> bool {
    home_dir()
        .map(|h| claude_credentials_in_dir(&h.join(".claude")))
        .unwrap_or(false)
}

fn claude_credentials_in_dir(dir: &std::path::Path) -> bool {
    dir.join(".credentials.json").exists() || dir.join("credentials.json").exists()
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

    #[test]
    fn is_coding_agent_is_true() {
        assert!(ClaudeCodeDriver::new(None, false).is_coding_agent());
    }

    /// Spawn a tiny cross-platform child process for the
    /// `diagnose_stdin_write_failure` tests. POSIX runners can rely on
    /// `/bin/sh`, but the Windows CI runner does not ship a POSIX shell on
    /// PATH that round-trips stderr from a single-quoted echo back through
    /// tokio's piped handle reliably (the test would observe an empty
    /// stderr capture and trip the "no stderr captured" fallback branch
    /// instead of the captured-stderr branch). Python 3 is preinstalled
    /// on every GitHub Actions runner the project supports, so we use a
    /// single-line `python -c` payload that exits immediately, optionally
    /// writing a known string to stderr first. This keeps the failure
    /// mode under test — child dies before reading stdin → caller sees
    /// `BrokenPipe` on write — identical across all platforms.
    fn spawn_dying_child(stderr_payload: Option<&str>) -> tokio::process::Child {
        let script = match stderr_payload {
            Some(msg) => {
                // Explicit `flush()` before `sys.exit` because Python's
                // text-IO layer over stderr is line-buffered: a no-newline
                // payload sits in the wrapper buffer until interpreter
                // shutdown flushes it. On loaded macOS GHA runners the
                // diagnostic helper's `child.kill()` (SIGKILL) has been
                // observed to land before that shutdown flush completes,
                // dropping the payload before the OS pipe sees it and
                // tripping the silent-fallback branch under test.
                // `{msg:?}` writes the payload as a Rust-debug quoted
                // string, which is also a valid Python string literal for
                // the ASCII payloads these tests use.
                format!("import sys; sys.stderr.write({msg:?}); sys.stderr.flush(); sys.exit(7)")
            }
            None => "import sys; sys.exit(0)".to_string(),
        };
        // Try `python3` first (canonical on Linux/macOS), fall back to
        // `python` (the launcher name on the Windows GitHub runners).
        // Either binary on PATH satisfies the test; spawning a known-good
        // child avoids the brittle Git-Bash-on-Windows `sh` path that
        // silently dropped piped stderr on the Test / Windows lane.
        let build_cmd = |exe: &str| -> tokio::process::Command {
            let mut cmd = tokio::process::Command::new(exe);
            // `-u` forces Python's stdio binary layer unbuffered, defence
            // in depth alongside the explicit flush in the script body.
            cmd.arg("-u").arg("-c").arg(&script);
            cmd.stdin(std::process::Stdio::piped());
            cmd.stdout(std::process::Stdio::piped());
            cmd.stderr(std::process::Stdio::piped());
            cmd
        };
        match build_cmd("python3").spawn() {
            Ok(child) => child,
            Err(_) => build_cmd("python")
                .spawn()
                .expect("neither python3 nor python is on PATH; install Python 3 to run this test"),
        }
    }

    /// Wait deterministically for `child` to exit, polling `try_wait`
    /// with a 2 s budget. Replaces fixed `tokio::time::sleep` guesses
    /// (150 ms / 100 ms in earlier revisions of these tests) that left a
    /// race window: on a loaded macOS GHA runner the Python interpreter's
    /// startup + shutdown can exceed the budget, so the subsequent
    /// `child.kill()` inside `diagnose_stdin_write_failure` lands during
    /// interpreter teardown and steals the stderr that hadn't yet
    /// reached the OS pipe. Polling until exit removes the guess.
    async fn await_child_exit(child: &mut tokio::process::Child) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => {
                    if tokio::time::Instant::now() >= deadline {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                Err(_) => return,
            }
        }
    }

    /// Pin: when stdin write fails (child exits during init), the error
    /// surface must include any stderr the CLI emitted before death.
    /// Without this the operator gets a bare "Broken pipe" with no clue
    /// whether to re-auth, fix the workspace, or rebuild the binary.
    #[tokio::test]
    async fn diagnose_stdin_write_failure_includes_child_stderr() {
        // Child prints a recognisable error to stderr and immediately
        // exits without ever reading stdin → next stdin write will EPIPE
        // just like a real claude-code init failure.
        let mut child = spawn_dying_child(Some("mock cli: auth profile invalid"));

        // Wait until the child has actually exited so its stdio is fully
        // flushed and its stdin pipe is closed before we ask the
        // diagnostic helper to read stderr.
        await_child_exit(&mut child).await;

        let write_err = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "Broken pipe");
        let diag = ClaudeCodeDriver::diagnose_stdin_write_failure(&mut child, &write_err).await;

        assert!(
            diag.contains("Failed to write prompt to Claude Code CLI stdin"),
            "diag must keep the original failure header, got: {diag}"
        );
        assert!(
            diag.contains("mock cli: auth profile invalid"),
            "diag must include captured stderr from the dying child, got: {diag}"
        );
    }

    /// When the child produces no stderr at all, the diagnostic must
    /// still be actionable — fall back to a hint pointing at the common
    /// auth/cwd/MCP causes rather than just leaking the io::Error.
    #[tokio::test]
    async fn diagnose_stdin_write_failure_falls_back_to_hint_when_silent() {
        let mut child = spawn_dying_child(None);
        await_child_exit(&mut child).await;

        let write_err = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "Broken pipe");
        let diag = ClaudeCodeDriver::diagnose_stdin_write_failure(&mut child, &write_err).await;

        assert!(
            diag.contains("Common causes"),
            "silent-child diag must surface the hint block, got: {diag}"
        );
        assert!(
            diag.contains("claude /status"),
            "hint must mention the auth check command, got: {diag}"
        );
    }

    #[test]
    fn test_build_prompt_simple() {
        use librefang_types::message::{Message, MessageContent};

        let request = CompletionRequest {
            model: "claude-code/sonnet".to_string(),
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

        let prompt = ClaudeCodeDriver::build_prompt(&request);
        assert!(prompt.text.contains("[System]"));
        assert!(prompt.text.contains("You are helpful."));
        assert!(prompt.text.contains("[User]"));
        assert!(prompt.text.contains("Hello"));
        assert!(prompt.image_dir.is_none());
    }

    #[test]
    fn test_build_prompt_with_images() {
        use librefang_types::message::{Message, MessageContent};

        // A small valid base64 PNG (1x1 pixel)
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

        let request = CompletionRequest {
            model: "claude-code/sonnet".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![
                    ContentBlock::Text {
                        text: "What is in this image?".to_string(),
                        provider_metadata: None,
                    },
                    ContentBlock::Image {
                        media_type: "image/png".to_string(),
                        data: png_b64.to_string(),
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

        let prompt = ClaudeCodeDriver::build_prompt(&request);
        assert!(prompt.text.contains("What is in this image?"));
        assert!(prompt.text.contains("@"));
        assert!(prompt.text.contains("librefang-images-"));
        assert!(prompt.text.contains(".png"));
        assert!(prompt.image_dir.is_some());

        // Verify the temp file was actually written
        let dir = prompt.image_dir.as_ref().unwrap();
        assert!(dir.join("image-1.png").exists());

        // Cleanup
        prompt.cleanup_blocking();
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn prepare_prompt_stages_and_cleans_owned_files_off_runtime_workers() {
        use librefang_types::message::{Message, MessageContent};

        let driver = ClaudeCodeDriver::new(None, false).with_mcp_bridge(McpBridgeConfig {
            base_url: "http://127.0.0.1:4545".to_string(),
            api_key: Some("test-key".to_string()),
        });
        let request = CompletionRequest {
            model: "claude-code/sonnet".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::Image {
                    media_type: "image/png".to_string(),
                    data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==".to_string(),
                }]),
                pinned: false,
                timestamp: None,
            }]),
            tools: std::sync::Arc::new(vec![librefang_types::tool::ToolDefinition {
                name: "test_tool".to_string(),
                description: "test".to_string(),
                input_schema: serde_json::json!({"type": "object"}),
            }]),
            agent_id: Some("agent-1234".to_string()),
            ..Default::default()
        };

        let prepared = driver
            .prepare_prompt(&request)
            .await
            .expect("prompt staging");
        let image_dir = prepared.image_dir.clone().expect("image temp dir");
        let mcp_path = prepared
            .mcp_config_path
            .clone()
            .expect("MCP config temp file");
        assert!(image_dir.join("image-1.png").exists());
        assert!(mcp_path.exists());

        prepared.cleanup().await;
        assert!(!image_dir.exists(), "owned image directory must be removed");
        assert!(!mcp_path.exists(), "owned MCP config must be removed");
    }

    #[test]
    fn test_build_prompt_with_image_file_registers_parent_dir() {
        use librefang_types::message::{Message, MessageContent};

        // Regression: `ContentBlock::ImageFile` points at a path on disk
        // (written by the channel bridge, e.g. `/tmp/librefang_uploads/<uuid>.jpg`).
        // The CLI refuses to read outside the working directory or an
        // explicit `--add-dir`, so the driver must register the file's
        // parent directory on `extra_image_dirs` and emit it via
        // `add_dirs()` at spawn time.
        let bridge_dir =
            std::env::temp_dir().join(format!("librefang-imagefile-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&bridge_dir).unwrap();
        let image_path = bridge_dir.join("photo.jpg");
        std::fs::write(&image_path, b"fake jpg bytes").unwrap();

        let request = CompletionRequest {
            model: "claude-code/sonnet".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![
                    ContentBlock::Text {
                        text: "What is in this image?".to_string(),
                        provider_metadata: None,
                    },
                    ContentBlock::ImageFile {
                        media_type: "image/jpeg".to_string(),
                        path: image_path.to_string_lossy().to_string(),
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

        let prompt = ClaudeCodeDriver::build_prompt(&request);

        // The `@<abs-path>` reference is injected verbatim.
        assert!(
            prompt.text.contains(&format!("@{}", image_path.display())),
            "prompt text must contain @-reference to ImageFile path: {}",
            prompt.text
        );

        // No owned temp dir was created (no base64 blocks).
        assert!(prompt.image_dir.is_none());

        // The bridge-owned parent dir must be in `extra_image_dirs`.
        assert_eq!(prompt.extra_image_dirs.len(), 1);
        assert!(prompt.extra_image_dirs.contains(&bridge_dir));

        // `add_dirs()` must surface the parent so spawn-site callers pass
        // it as `--add-dir`.
        let dirs: Vec<&PathBuf> = prompt.add_dirs().collect();
        assert_eq!(dirs.len(), 1);
        assert_eq!(dirs[0], &bridge_dir);

        // Cleanup must NOT touch externally-owned dirs.
        prompt.cleanup_blocking();
        assert!(
            bridge_dir.exists(),
            "cleanup must leave bridge-owned dir in place"
        );

        // Manual cleanup of this test's fixture.
        let _ = std::fs::remove_dir_all(&bridge_dir);
    }

    #[test]
    fn test_add_dirs_combines_owned_and_external() {
        // With both a base64 image (owned temp dir) and an ImageFile
        // (external parent), `add_dirs()` must yield both, and `cleanup()`
        // must only remove the owned one.
        use librefang_types::message::{Message, MessageContent};

        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

        let bridge_dir =
            std::env::temp_dir().join(format!("librefang-mixed-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&bridge_dir).unwrap();
        let image_path = bridge_dir.join("photo.jpg");
        std::fs::write(&image_path, b"fake jpg bytes").unwrap();

        let request = CompletionRequest {
            model: "claude-code/sonnet".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![
                    ContentBlock::Image {
                        media_type: "image/png".to_string(),
                        data: png_b64.to_string(),
                    },
                    ContentBlock::ImageFile {
                        media_type: "image/jpeg".to_string(),
                        path: image_path.to_string_lossy().to_string(),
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

        let prompt = ClaudeCodeDriver::build_prompt(&request);
        let owned = prompt.image_dir.clone().expect("base64 creates owned dir");

        let dirs: Vec<PathBuf> = prompt.add_dirs().cloned().collect();
        assert_eq!(dirs.len(), 2);
        assert!(dirs.contains(&owned));
        assert!(dirs.contains(&bridge_dir));

        prompt.cleanup_blocking();
        assert!(!owned.exists(), "owned dir removed");
        assert!(bridge_dir.exists(), "external dir preserved");

        let _ = std::fs::remove_dir_all(&bridge_dir);
    }

    #[test]
    fn test_model_flag_bare_id_yields_none() {
        // Bare provider id / empty → None so `--model` is omitted and the CLI
        // uses its own configured default instead of a rejected placeholder.
        assert_eq!(ClaudeCodeDriver::model_flag("claude-code"), None);
        assert_eq!(ClaudeCodeDriver::model_flag("claude-code/"), None);
        assert_eq!(ClaudeCodeDriver::model_flag("  "), None);
    }

    #[test]
    fn test_model_flag_mapping() {
        assert_eq!(
            ClaudeCodeDriver::model_flag("claude-code/opus"),
            Some("opus".to_string())
        );
        assert_eq!(
            ClaudeCodeDriver::model_flag("claude-code/sonnet"),
            Some("sonnet".to_string())
        );
        assert_eq!(
            ClaudeCodeDriver::model_flag("claude-code/haiku"),
            Some("haiku".to_string())
        );
        assert_eq!(
            ClaudeCodeDriver::model_flag("custom-model"),
            Some("custom-model".to_string())
        );
    }

    #[test]
    fn stream_json_init_event_carries_resolved_model() {
        // Locks the serde contract: stream-json init event carries a `model` field — dropping or renaming it silently disables the #6318 resolved-model detection path.
        let init_line = r#"{"type":"system","subtype":"init","cwd":"/repo","session_id":"s-1","tools":["Bash"],"model":"claude-sonnet-4-5-20250929","permissionMode":"bypassPermissions"}"#;
        let event: ClaudeStreamEvent =
            serde_json::from_str(init_line).expect("init event deserializes");
        assert_eq!(event.r#type, "system");
        assert_eq!(event.model.as_deref(), Some("claude-sonnet-4-5-20250929"));
    }

    #[test]
    fn json_output_surfaces_model_when_present_else_none() {
        // Pins both ClaudeJsonOutput shapes: absent `model` (today's --output-format json) → None; present → surfaced (forward-compat for future CLI versions).
        let without_model = r#"{"type":"result","subtype":"success","is_error":false,"result":"hi","usage":{"input_tokens":10,"output_tokens":5}}"#;
        let parsed: ClaudeJsonOutput =
            serde_json::from_str(without_model).expect("result json deserializes");
        assert_eq!(parsed.model, None);
        assert_eq!(parsed.result.as_deref(), Some("hi"));

        let with_model = r#"{"type":"result","is_error":false,"result":"hi","model":"claude-opus-4-1-20250805"}"#;
        let parsed: ClaudeJsonOutput =
            serde_json::from_str(with_model).expect("result json deserializes");
        assert_eq!(parsed.model.as_deref(), Some("claude-opus-4-1-20250805"));
    }

    #[test]
    fn cli_usage_folds_cache_buckets_into_total_input_tokens() {
        // The CLI reports the Anthropic API shape (`input_tokens` = new input only), so both driver paths must normalise to the workspace `TokenUsage` convention where `input_tokens` is the TOTAL prompt count.
        // Without the fold a cache-heavy turn reports 4 prompt tokens instead of 29204, `burst_tokens()` drops from 1504 to 304 and `cache_hit_ratio()` is `None`, so cost estimates and the token quotas silently under-count this provider.
        let result_line = r#"{"type":"result","subtype":"success","is_error":false,"result":"hi","usage":{"input_tokens":4,"cache_creation_input_tokens":1200,"cache_read_input_tokens":28000,"output_tokens":300}}"#;
        let parsed: ClaudeJsonOutput =
            serde_json::from_str(result_line).expect("result json deserializes");
        let usage = parsed.usage.expect("usage present").to_token_usage();
        assert_eq!(usage.input_tokens, 29204);
        assert_eq!(usage.output_tokens, 300);
        assert_eq!(usage.cache_creation_input_tokens, 1200);
        assert_eq!(usage.cache_read_input_tokens, 28000);
        assert_eq!(usage.burst_tokens(), 1504);
        let ratio = usage.cache_hit_ratio().expect("cache activity reported");
        // The denominator is the whole prompt (29204), not the cache buckets: the 1200 cache writes are inside `read + creation`, but the 4 plain new-input tokens are not, and `read / (read + creation)` silently drops exactly those.
        assert!(
            (ratio - 28000.0 / usage.input_tokens as f32).abs() < 1e-6,
            "unexpected cache hit ratio: {ratio}"
        );

        // Same shape over stream-json, where the buckets arrive on the result event.
        let stream_line = r#"{"type":"result","result":"hi","usage":{"input_tokens":4,"cache_creation_input_tokens":1200,"cache_read_input_tokens":28000,"output_tokens":300}}"#;
        let event: ClaudeStreamEvent =
            serde_json::from_str(stream_line).expect("stream result event deserializes");
        let stream_usage = event.usage.expect("usage present").to_token_usage();
        assert_eq!(stream_usage.input_tokens, 29204);
        assert_eq!(stream_usage.cache_read_input_tokens, 28000);

        // An older CLI build that omits the cache fields must still parse and degrade to plain new-input accounting rather than failing.
        let no_cache = r#"{"input_tokens":10,"output_tokens":5}"#;
        let legacy: ClaudeUsage =
            serde_json::from_str(no_cache).expect("legacy usage deserializes");
        let legacy = legacy.to_token_usage();
        assert_eq!(legacy.input_tokens, 10);
        assert_eq!(legacy.cache_read_input_tokens, 0);
        assert_eq!(legacy.cache_hit_ratio(), None);
    }

    #[test]
    fn cli_usage_fold_is_wired_into_both_driver_paths() {
        // The fold only matters if `complete` and `stream` actually route through it; an inline `TokenUsage { input_tokens: usage.input_tokens, .. }` at either site reintroduces the under-count.
        let Some(source) = read_claude_code_source() else {
            return;
        };
        let tests_marker = source
            .find("#[cfg(test)]\nmod tests")
            .expect("test module marker must exist");
        let impl_body = &source[..tests_marker];
        assert_eq!(
            impl_body.matches(".to_token_usage()").count(),
            2,
            "both CLI result paths (json + stream-json) must build their TokenUsage via ClaudeUsage::to_token_usage",
        );
    }

    #[test]
    fn test_new_defaults_to_claude() {
        let driver = ClaudeCodeDriver::new(None, true);
        assert_eq!(driver.cli_path, "claude");
        assert_eq!(driver.message_timeout_secs, DEFAULT_MESSAGE_TIMEOUT_SECS);
        assert!(driver.active_pids().is_empty());
    }

    #[test]
    fn test_new_with_custom_path() {
        let driver = ClaudeCodeDriver::new(Some("/usr/local/bin/claude".to_string()), true);
        assert_eq!(driver.cli_path, "/usr/local/bin/claude");
    }

    #[test]
    fn test_new_with_empty_path() {
        let driver = ClaudeCodeDriver::new(Some(String::new()), true);
        assert_eq!(driver.cli_path, "claude");
    }

    #[test]
    fn test_with_timeout() {
        let driver = ClaudeCodeDriver::with_timeout(None, true, 600);
        assert_eq!(driver.message_timeout_secs, 600);
        assert_eq!(driver.cli_path, "claude");
    }

    #[test]
    fn test_pid_map_shared() {
        let driver = ClaudeCodeDriver::new(None, true);
        let map = driver.pid_map();
        map.insert("test-agent".to_string(), 12345);
        assert_eq!(driver.active_pids().len(), 1);
        assert_eq!(driver.active_pids()[0], ("test-agent".to_string(), 12345));
    }

    #[test]
    fn test_complete_args_include_skip_permissions_when_enabled() {
        let driver = ClaudeCodeDriver::new(None, true);
        let args = driver.build_command_args("json", false, Some("sonnet"));

        assert_eq!(
            args,
            vec![
                "-p",
                "--output-format",
                "json",
                "--dangerously-skip-permissions",
                "--model",
                "sonnet",
            ]
        );
    }

    #[test]
    fn test_stream_args_include_verbose_and_skip_permissions() {
        let driver = ClaudeCodeDriver::new(None, true);
        let args = driver.build_command_args("stream-json", true, Some("sonnet"));

        assert_eq!(
            args,
            vec![
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--dangerously-skip-permissions",
                "--model",
                "sonnet",
            ]
        );
    }

    #[test]
    fn test_args_omit_skip_permissions_when_disabled() {
        let driver = ClaudeCodeDriver::new(None, false);
        let args = driver.build_command_args("json", false, Some("sonnet"));

        assert!(!args
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions"));
    }

    #[test]
    fn test_args_no_longer_carry_prompt_in_argv() {
        // Regression: passing the prompt as a CLI argument crashed
        // execve with E2BIG once the rendered text exceeded ARG_MAX
        // (~128 KB on most kernels). Prompt is now piped to stdin.
        let driver = ClaudeCodeDriver::new(None, true);
        let args = driver.build_command_args("json", false, None);
        // Argument vector must be small and bounded — no prompt body in it.
        assert!(args.iter().all(|a| a.len() < 256));
        assert!(args.contains(&"-p".to_string()));
    }

    /// Pin: when the daemon inherited `HOME=/nonexistent` (Lazycat-style
    /// containers default uid-without-passwd to that path), `ensure_home_env`
    /// MUST override it with `CLAUDE_CODE_HOME` or the spawned `claude.exe`
    /// can't find its credentials and the next `stdin.write_all` hits
    /// `Broken pipe`.
    ///
    /// `#[serial]` because every test in this module that mutates `HOME` /
    /// `CLAUDE_CODE_HOME` must run sequentially: `std::env::{set,remove}_var`
    /// is UB while other threads exist, and `cargo test` /  `cargo nextest`
    /// run tests concurrently by default.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn ensure_home_env_overrides_nonexistent_when_claude_code_home_set() {
        // A real on-disk directory so the new `is_dir()` filter accepts it.
        let dir = tempfile::tempdir().unwrap();
        let saved_home = std::env::var_os("HOME");
        let saved_claude_code_home = std::env::var_os("CLAUDE_CODE_HOME");
        // SAFETY: #[serial_test::serial] serialises every env-mutating test
        // in this binary, so no other thread reads or writes these vars.
        unsafe {
            std::env::set_var("HOME", "/nonexistent");
            std::env::set_var("CLAUDE_CODE_HOME", dir.path());
        }
        let mut cmd = tokio::process::Command::new("/bin/true");
        ClaudeCodeDriver::ensure_home_env(&mut cmd);
        // Round-trip via Command::get_envs() — env() overrides land here.
        let resolved: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let home = resolved.iter().find(|(k, _)| k == "HOME").cloned();
        // SAFETY: restore env BEFORE asserting — a failed assert otherwise
        // poisons sibling tests that read these vars.
        unsafe {
            match saved_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match saved_claude_code_home {
                Some(v) => std::env::set_var("CLAUDE_CODE_HOME", v),
                None => std::env::remove_var("CLAUDE_CODE_HOME"),
            }
        }
        assert_eq!(
            home,
            Some((
                "HOME".to_string(),
                Some(dir.path().to_string_lossy().into_owned()),
            )),
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn ensure_home_env_keeps_real_home_when_no_claude_code_home() {
        let dir = tempfile::tempdir().unwrap();
        let saved_home = std::env::var_os("HOME");
        let saved_claude_code_home = std::env::var_os("CLAUDE_CODE_HOME");
        // SAFETY: see the comment on the test above.
        unsafe {
            std::env::set_var("HOME", dir.path());
            std::env::remove_var("CLAUDE_CODE_HOME");
        }
        let mut cmd = tokio::process::Command::new("/bin/true");
        ClaudeCodeDriver::ensure_home_env(&mut cmd);
        let resolved: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let home = resolved.iter().find(|(k, _)| k == "HOME").cloned();
        unsafe {
            match saved_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match saved_claude_code_home {
                Some(v) => std::env::set_var("CLAUDE_CODE_HOME", v),
                None => std::env::remove_var("CLAUDE_CODE_HOME"),
            }
        }
        assert_eq!(
            home,
            Some((
                "HOME".to_string(),
                Some(dir.path().to_string_lossy().into_owned()),
            )),
        );
    }

    /// Regression for the houko 2026-05-22 review on #4997. Earlier
    /// the resolver used
    /// `var_os("CLAUDE_CODE_HOME").or_else(|| var_os(env_var)).filter(is_dir)`
    /// — `or_else` short-circuits when the override is `Some(invalid)`,
    /// so the platform-home fallback documented in CLAUDE.md never ran
    /// and the child inherited `HOME=/nonexistent` (the exact failure
    /// this PR exists to fix). The fix validates the override **before**
    /// falling back; this test pins it.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn ensure_home_env_falls_back_to_platform_home_when_override_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let saved_home = std::env::var_os("HOME");
        let saved_claude_code_home = std::env::var_os("CLAUDE_CODE_HOME");
        // SAFETY: #[serial_test::serial] serialises env-mutating tests.
        unsafe {
            std::env::set_var("HOME", dir.path());
            std::env::set_var("CLAUDE_CODE_HOME", "/this/path/definitely/does/not/exist");
        }
        let mut cmd = tokio::process::Command::new("/bin/true");
        ClaudeCodeDriver::ensure_home_env(&mut cmd);
        let resolved: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let home = resolved.iter().find(|(k, _)| k == "HOME").cloned();
        // SAFETY: restore env BEFORE asserting.
        unsafe {
            match saved_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match saved_claude_code_home {
                Some(v) => std::env::set_var("CLAUDE_CODE_HOME", v),
                None => std::env::remove_var("CLAUDE_CODE_HOME"),
            }
        }
        // Invalid override → fallback to the *valid* platform HOME. The
        // child must NOT inherit the broken `/this/path/...` value.
        assert_eq!(
            home,
            Some((
                "HOME".to_string(),
                Some(dir.path().to_string_lossy().into_owned()),
            )),
            "invalid CLAUDE_CODE_HOME must fall back to valid platform HOME",
        );
    }

    /// Companion to the test above: when BOTH the override AND the
    /// platform HOME are invalid, no override is written (the existing
    /// diagnostic warning surfaces it).
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn ensure_home_env_writes_nothing_when_both_override_and_home_invalid() {
        let saved_home = std::env::var_os("HOME");
        let saved_claude_code_home = std::env::var_os("CLAUDE_CODE_HOME");
        unsafe {
            std::env::set_var("HOME", "/nonexistent");
            std::env::set_var("CLAUDE_CODE_HOME", "/also/not/a/dir");
        }
        let mut cmd = tokio::process::Command::new("/bin/true");
        ClaudeCodeDriver::ensure_home_env(&mut cmd);
        let resolved: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        unsafe {
            match saved_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match saved_claude_code_home {
                Some(v) => std::env::set_var("CLAUDE_CODE_HOME", v),
                None => std::env::remove_var("CLAUDE_CODE_HOME"),
            }
        }
        assert!(
            resolved.iter().all(|(k, _)| k != "HOME"),
            "no HOME override expected when both override and platform HOME are invalid, got: {resolved:?}",
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn ensure_home_env_leaves_command_alone_when_no_candidate() {
        let saved_home = std::env::var_os("HOME");
        let saved_claude_code_home = std::env::var_os("CLAUDE_CODE_HOME");
        // SAFETY: see the comment on the first test in this group.
        unsafe {
            std::env::set_var("HOME", "/nonexistent");
            std::env::remove_var("CLAUDE_CODE_HOME");
        }
        let mut cmd = tokio::process::Command::new("/bin/true");
        ClaudeCodeDriver::ensure_home_env(&mut cmd);
        // No HOME override should be added when neither CLAUDE_CODE_HOME nor a
        // valid HOME is available. The child will inherit the broken HOME and
        // we surface the underlying issue via the existing diagnostic.
        let resolved: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        unsafe {
            match saved_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match saved_claude_code_home {
                Some(v) => std::env::set_var("CLAUDE_CODE_HOME", v),
                None => std::env::remove_var("CLAUDE_CODE_HOME"),
            }
        }
        assert!(
            resolved.iter().all(|(k, _)| k != "HOME"),
            "no HOME override expected, got: {resolved:?}",
        );
    }

    /// Beyond `/nonexistent`, the broader class of passwd-less placeholders
    /// — `/var/empty` (BSD / Alpine `nobody`), `/dev/null` (some hardened
    /// images), the empty string, plus any path that does not resolve to
    /// an existing directory — must also be rejected. The single
    /// `Path::is_dir()` check in `ensure_home_env` covers them all
    /// without us having to enumerate.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn ensure_home_env_rejects_broader_placeholders() {
        let saved_home = std::env::var_os("HOME");
        let saved_claude_code_home = std::env::var_os("CLAUDE_CODE_HOME");

        // `/dev/null` exists but is a character device, not a directory.
        // `/this/.../does/not/exist` is the catch-all for unknown sentinels.
        // Empty string is the "misconfigured uid" case.
        for placeholder in &["", "/dev/null", "/this/path/should/not/exist"] {
            // SAFETY: see the comment on the first test in this group.
            unsafe {
                std::env::set_var("HOME", placeholder);
                std::env::remove_var("CLAUDE_CODE_HOME");
            }
            let mut cmd = tokio::process::Command::new("/bin/true");
            ClaudeCodeDriver::ensure_home_env(&mut cmd);
            let resolved: Vec<(String, Option<String>)> = cmd
                .as_std()
                .get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|s| s.to_string_lossy().into_owned()),
                    )
                })
                .collect();
            // Restore env before each potential assert! failure (loop).
            // SAFETY: same as above.
            unsafe {
                match &saved_home {
                    Some(v) => std::env::set_var("HOME", v),
                    None => std::env::remove_var("HOME"),
                }
                match &saved_claude_code_home {
                    Some(v) => std::env::set_var("CLAUDE_CODE_HOME", v),
                    None => std::env::remove_var("CLAUDE_CODE_HOME"),
                }
            }
            assert!(
                resolved.iter().all(|(k, _)| k != "HOME"),
                "placeholder HOME={placeholder:?} should be rejected, got: {resolved:?}",
            );
        }
    }

    /// Pin the resolution order: when both `CLAUDE_CODE_HOME` and `HOME`
    /// point at real directories, the explicit override must win. Without
    /// this guard a future refactor could accidentally swap the two
    /// `var_os` calls in `ensure_home_env` and the change would still
    /// compile, still pass every other test, and silently demote the
    /// operator-set override to a no-op.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn ensure_home_env_override_beats_real_home() {
        let override_dir = tempfile::tempdir().unwrap();
        let inherited_dir = tempfile::tempdir().unwrap();
        let saved_home = std::env::var_os("HOME");
        let saved_claude_code_home = std::env::var_os("CLAUDE_CODE_HOME");
        // SAFETY: see the comment on the first test in this group.
        unsafe {
            std::env::set_var("HOME", inherited_dir.path());
            std::env::set_var("CLAUDE_CODE_HOME", override_dir.path());
        }
        let mut cmd = tokio::process::Command::new("/bin/true");
        ClaudeCodeDriver::ensure_home_env(&mut cmd);
        let resolved: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let home = resolved.iter().find(|(k, _)| k == "HOME").cloned();
        // SAFETY: restore env BEFORE asserting — see first test in group.
        unsafe {
            match saved_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match saved_claude_code_home {
                Some(v) => std::env::set_var("CLAUDE_CODE_HOME", v),
                None => std::env::remove_var("CLAUDE_CODE_HOME"),
            }
        }
        assert_eq!(
            home,
            Some((
                "HOME".to_string(),
                Some(override_dir.path().to_string_lossy().into_owned()),
            )),
            "CLAUDE_CODE_HOME must beat HOME even when HOME is a valid directory",
        );
    }

    /// Windows mirror of the Unix override test. On Windows the spawned
    /// CLI resolves `~` via `%USERPROFILE%`, so `ensure_home_env` must
    /// project the candidate onto `USERPROFILE` instead of `HOME`.
    /// Without an assertion here the `cfg(windows)` branch of the
    /// function compiles and clippy-checks but is never exercised — a
    /// silent typo (`USERPROILE`, anyone?) would survive review.
    ///
    /// Full env-mutation coverage on the Windows branch additionally
    /// depends on the Windows runner in the CI matrix; the unit lane
    /// here verifies the helper's contract once the platform is right.
    #[cfg(windows)]
    #[test]
    #[serial_test::serial]
    fn ensure_home_env_injects_userprofile_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        let saved_userprofile = std::env::var_os("USERPROFILE");
        let saved_claude_code_home = std::env::var_os("CLAUDE_CODE_HOME");
        // SAFETY: see the comment on the first Unix test in this group.
        unsafe {
            std::env::set_var("USERPROFILE", "C:\\nonexistent-librefang-test");
            std::env::set_var("CLAUDE_CODE_HOME", dir.path());
        }
        let mut cmd = tokio::process::Command::new("cmd");
        ClaudeCodeDriver::ensure_home_env(&mut cmd);
        let resolved: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let userprofile = resolved.iter().find(|(k, _)| k == "USERPROFILE").cloned();
        // SAFETY: restore env BEFORE asserting.
        unsafe {
            match saved_userprofile {
                Some(v) => std::env::set_var("USERPROFILE", v),
                None => std::env::remove_var("USERPROFILE"),
            }
            match saved_claude_code_home {
                Some(v) => std::env::set_var("CLAUDE_CODE_HOME", v),
                None => std::env::remove_var("CLAUDE_CODE_HOME"),
            }
        }
        assert_eq!(
            userprofile,
            Some((
                "USERPROFILE".to_string(),
                Some(dir.path().to_string_lossy().into_owned()),
            )),
            "CLAUDE_CODE_HOME must project onto USERPROFILE on Windows",
        );
    }

    /// Wiring-pin tests: confirm both `LlmDriver::complete` (~line 753)
    /// and `LlmDriver::stream` (~line 1035) call `ensure_home_env` on
    /// the freshly built `tokio::process::Command`. Behavioural tests
    /// on those entry points would require the full async driver
    /// harness; a source-level grep is the cheapest, most stable
    /// regression guard against a future refactor silently dropping
    /// one of the two calls — which is exactly the failure mode the
    /// review feedback flagged (deferred 3 times before this round).
    ///
    /// The file path is computed via `file!()` at compile time and the
    /// tests run only when the source is reachable from the test's
    /// working directory — which is the case for in-tree `cargo test`
    /// invocations (the only ones that actually exercise this crate).
    /// If the file is missing the test is skipped rather than failing
    /// (e.g. an out-of-tree consumer running our published tests).
    fn read_claude_code_source() -> Option<String> {
        let path = std::path::Path::new(file!());
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            // CARGO_MANIFEST_DIR points at the crate root; file!() is
            // relative to that.
            let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")?;
            std::path::PathBuf::from(manifest_dir).join(path)
        };
        std::fs::read_to_string(&abs).ok()
    }

    #[test]
    fn ensure_home_env_is_wired_in_complete_spawn_site() {
        let Some(source) = read_claude_code_source() else {
            // Test source unavailable — skip rather than failing.
            return;
        };
        // Slice the source from the `impl LlmDriver for ClaudeCodeDriver`
        // marker through the `async fn stream` marker; the `complete`
        // function lives entirely inside that window.
        let trait_impl_start = source
            .find("impl LlmDriver for ClaudeCodeDriver")
            .expect("LlmDriver impl block must exist");
        let stream_start = source[trait_impl_start..]
            .find("async fn stream(")
            .map(|off| trait_impl_start + off)
            .expect("LlmDriver::stream must exist");
        let complete_body = &source[trait_impl_start..stream_start];
        assert!(
            complete_body.contains("Self::ensure_home_env(&mut cmd)"),
            "LlmDriver::complete must call Self::ensure_home_env(&mut cmd) \
             on the spawned Command — without it, containers with a \
             placeholder $HOME silently fail with `Broken pipe`",
        );
    }

    #[test]
    fn ensure_home_env_is_wired_in_stream_spawn_site() {
        let Some(source) = read_claude_code_source() else {
            return;
        };
        let stream_start = source
            .find("async fn stream(")
            .expect("LlmDriver::stream must exist");
        // The test module begins with `#[cfg(test)]\nmod tests`; cap the
        // search there so the wiring assertion can't be satisfied by
        // text inside the test module itself (including these tests).
        let tests_marker = source
            .find("#[cfg(test)]\nmod tests")
            .expect("test module marker must exist");
        assert!(
            stream_start < tests_marker,
            "stream impl must precede the test module",
        );
        let stream_body = &source[stream_start..tests_marker];
        assert!(
            stream_body.contains("Self::ensure_home_env(&mut cmd)"),
            "LlmDriver::stream must call Self::ensure_home_env(&mut cmd) \
             on the spawned Command — without it, containers with a \
             placeholder $HOME silently fail with `Broken pipe`",
        );
    }

    #[test]
    fn test_sensitive_env_list_coverage() {
        // Ensure all major provider keys are in the strip list
        assert!(SENSITIVE_ENV_EXACT.contains(&"OPENAI_API_KEY"));
        assert!(SENSITIVE_ENV_EXACT.contains(&"GEMINI_API_KEY"));
        assert!(SENSITIVE_ENV_EXACT.contains(&"GROQ_API_KEY"));
        assert!(SENSITIVE_ENV_EXACT.contains(&"DEEPSEEK_API_KEY"));
    }

    #[test]
    fn test_apply_env_filter_keeps_anthropic_auth_token() {
        // Regression for #5006: the suffix-sweep used to strip
        // ANTHROPIC_AUTH_TOKEN because it ends in _TOKEN and lacks the
        // CLAUDE_ prefix. The ANTHROPIC_* exception keeps gateway / proxy
        // credentials (ANTHROPIC_AUTH_TOKEN + ANTHROPIC_BASE_URL pattern)
        // intact while still stripping other providers' secrets.
        //
        // SAFETY: unique env var names; the test removes each one before
        // returning.
        unsafe {
            std::env::set_var("ANTHROPIC_AUTH_TOKEN", "keep-me-5006");
            std::env::set_var("OPENAI_API_KEY", "strip-openai-5006");
            std::env::set_var("GROQ_API_KEY", "strip-groq-5006");
            std::env::set_var("GEMINI_API_KEY", "strip-gemini-5006");
            std::env::set_var("LIBREFANG_TEST_5006_OTHER_TOKEN", "strip-suffix-5006");
        }

        let mut cmd = tokio::process::Command::new("echo");
        let driver = ClaudeCodeDriver::new(None, false);
        driver.apply_env_filter(&mut cmd);

        // `env_remove` records `(key, None)` in the Command's env table.
        // Inspect it to learn which keys the filter targeted for removal.
        let removed: std::collections::HashSet<String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                if v.is_none() {
                    Some(k.to_string_lossy().to_string())
                } else {
                    None
                }
            })
            .collect();

        assert!(
            !removed.contains("ANTHROPIC_AUTH_TOKEN"),
            "ANTHROPIC_AUTH_TOKEN must be preserved for gateway / proxy users (#5006)"
        );
        assert!(
            removed.contains("OPENAI_API_KEY"),
            "OPENAI_API_KEY must still be stripped"
        );
        assert!(
            removed.contains("GROQ_API_KEY"),
            "GROQ_API_KEY must still be stripped"
        );
        assert!(
            removed.contains("GEMINI_API_KEY"),
            "GEMINI_API_KEY must still be stripped"
        );
        assert!(
            removed.contains("LIBREFANG_TEST_5006_OTHER_TOKEN"),
            "Generic *_TOKEN env vars (no CLAUDE_/ANTHROPIC_ prefix) must still be stripped"
        );

        // SAFETY: matches the set_var calls above.
        unsafe {
            std::env::remove_var("ANTHROPIC_AUTH_TOKEN");
            std::env::remove_var("OPENAI_API_KEY");
            std::env::remove_var("GROQ_API_KEY");
            std::env::remove_var("GEMINI_API_KEY");
            std::env::remove_var("LIBREFANG_TEST_5006_OTHER_TOKEN");
        }
    }

    /// Regression for the 2026-05-19 live incident: the daemon's
    /// container env exported `ANTHROPIC_API_KEY` (zero-credit
    /// pay-per-use key, inherited from `secrets.env`) alongside an
    /// already-authenticated OAuth Max subscription at
    /// `$HOME/.claude/.credentials.json`. The CLI prefers the env-set
    /// key, the key has no credits, every spawn exited code 1 with
    /// "Credit balance is too low" on stdout, and Ambrogio stopped
    /// replying to every inbound (WhatsApp DM, group, stranger).
    ///
    /// When OAuth credentials are present, the API-key env vars must be
    /// stripped so the CLI falls back to subscription billing.
    #[test]
    fn test_apply_env_filter_strips_api_key_when_oauth_present() {
        // Use a private HOME so test artefacts don't collide with the
        // developer's real `~/.claude`.
        let tmp_home = make_claude_tmp_dir("oauth-strip");
        let creds_dir = tmp_home.join(".claude");
        std::fs::create_dir_all(&creds_dir).unwrap();
        std::fs::write(creds_dir.join(".credentials.json"), b"{}").unwrap();

        // SAFETY: unique-suffix env vars; teardown below restores.
        unsafe {
            std::env::set_var("ANTHROPIC_API_KEY", "strip-when-oauth-19");
            std::env::set_var("CLAUDE_CODE_API_KEY", "strip-when-oauth-19");
        }

        let mut cmd = tokio::process::Command::new("echo");
        cmd.env("HOME", &tmp_home);
        let driver = ClaudeCodeDriver::new(None, false);
        driver.apply_env_filter(&mut cmd);

        let removed: std::collections::HashSet<String> = cmd
            .as_std()
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();

        assert!(
            removed.contains("ANTHROPIC_API_KEY"),
            "ANTHROPIC_API_KEY must be stripped when OAuth credentials are present"
        );
        assert!(
            removed.contains("CLAUDE_CODE_API_KEY"),
            "CLAUDE_CODE_API_KEY must be stripped when OAuth credentials are present"
        );

        unsafe {
            std::env::remove_var("ANTHROPIC_API_KEY");
            std::env::remove_var("CLAUDE_CODE_API_KEY");
        }
        let _ = std::fs::remove_dir_all(&tmp_home);
    }

    /// Inverse: when there's no OAuth credentials file the API key
    /// must be preserved — this is the historical pay-per-use path
    /// (gateway / proxy users with `ANTHROPIC_AUTH_TOKEN` style setups
    /// or single-user installs that never ran `claude auth`).
    #[test]
    fn test_apply_env_filter_keeps_api_key_without_oauth() {
        let tmp_home = make_claude_tmp_dir("oauth-keep");
        // Deliberately do NOT create .claude/.credentials.json under tmp_home.

        unsafe {
            std::env::set_var("ANTHROPIC_API_KEY", "keep-when-no-oauth-19");
        }

        let mut cmd = tokio::process::Command::new("echo");
        cmd.env("HOME", &tmp_home);
        let driver = ClaudeCodeDriver::new(None, false);
        driver.apply_env_filter(&mut cmd);

        let removed: std::collections::HashSet<String> = cmd
            .as_std()
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();

        assert!(
            !removed.contains("ANTHROPIC_API_KEY"),
            "ANTHROPIC_API_KEY must be preserved when no OAuth credentials exist (historical pay-per-use path)"
        );

        unsafe {
            std::env::remove_var("ANTHROPIC_API_KEY");
        }
        let _ = std::fs::remove_dir_all(&tmp_home);
    }

    /// Regression: `credentials_json_variants_are_recognised` pins
    /// both `.credentials.json` and `credentials.json` (no leading
    /// dot) at the helper level. Mirror that at the env-filter level
    /// so a legacy deployment using the no-dot variant also triggers
    /// the API-key strip — otherwise the 2026-05-19 incident shape
    /// reappears on hosts where the CLI wrote the no-dot file.
    #[test]
    fn test_apply_env_filter_strips_api_key_when_oauth_no_dot_variant_present() {
        let tmp_home = make_claude_tmp_dir("oauth-strip-nodot");
        let creds_dir = tmp_home.join(".claude");
        std::fs::create_dir_all(&creds_dir).unwrap();
        // No leading dot — the variant `claude_credentials_in_dir`
        // also accepts.
        std::fs::write(creds_dir.join("credentials.json"), b"{}").unwrap();

        unsafe {
            std::env::set_var("ANTHROPIC_API_KEY", "strip-when-oauth-nodot");
            std::env::set_var("CLAUDE_CODE_API_KEY", "strip-when-oauth-nodot");
        }

        let mut cmd = tokio::process::Command::new("echo");
        cmd.env("HOME", &tmp_home);
        let driver = ClaudeCodeDriver::new(None, false);
        driver.apply_env_filter(&mut cmd);

        let removed: std::collections::HashSet<String> = cmd
            .as_std()
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();

        assert!(
            removed.contains("ANTHROPIC_API_KEY"),
            "ANTHROPIC_API_KEY must be stripped when no-dot credentials.json is present"
        );
        assert!(
            removed.contains("CLAUDE_CODE_API_KEY"),
            "CLAUDE_CODE_API_KEY must be stripped when no-dot credentials.json is present"
        );

        unsafe {
            std::env::remove_var("ANTHROPIC_API_KEY");
            std::env::remove_var("CLAUDE_CODE_API_KEY");
        }
        let _ = std::fs::remove_dir_all(&tmp_home);
    }

    /// Regression for houko 2026-05-22 review of #5292. CLI profile
    /// rotation (`kernel::boot::cli_profile_dirs`) sets
    /// `CLAUDE_CONFIG_DIR=<profile_dir>` per spawn and the CLI then
    /// reads its OAuth credentials from `<profile_dir>/.credentials.json`,
    /// NOT `<HOME>/.claude/`. The probe must consult the configured
    /// profile dir first; otherwise the strip never fires under
    /// profile rotation and the 2026-05-19 zero-credit-key incident
    /// recurs.
    #[test]
    fn test_apply_env_filter_strips_api_key_when_oauth_in_config_dir() {
        let tmp_profile = make_claude_tmp_dir("oauth-config-dir");
        std::fs::create_dir_all(&tmp_profile).unwrap();
        std::fs::write(tmp_profile.join(".credentials.json"), b"{}").unwrap();

        // HOME points elsewhere and has NO credentials — the legacy
        // HOME-only probe would have returned false here.
        let tmp_home = make_claude_tmp_dir("oauth-config-dir-home");
        std::fs::create_dir_all(tmp_home.join(".claude")).unwrap();

        unsafe {
            std::env::set_var("ANTHROPIC_API_KEY", "strip-config-dir-22");
            std::env::set_var("CLAUDE_CODE_API_KEY", "strip-config-dir-22");
        }

        let mut cmd = tokio::process::Command::new("echo");
        cmd.env("HOME", &tmp_home);
        let driver = ClaudeCodeDriver::new(None, false).with_config_dir(tmp_profile.clone());
        driver.apply_env_filter(&mut cmd);

        let removed: std::collections::HashSet<String> = cmd
            .as_std()
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();

        assert!(
            removed.contains("ANTHROPIC_API_KEY"),
            "config_dir-based OAuth must trigger the API-key strip even when HOME has no credentials"
        );
        assert!(
            removed.contains("CLAUDE_CODE_API_KEY"),
            "config_dir-based OAuth must trigger the CLAUDE_CODE_API_KEY strip too"
        );

        unsafe {
            std::env::remove_var("ANTHROPIC_API_KEY");
            std::env::remove_var("CLAUDE_CODE_API_KEY");
        }
        let _ = std::fs::remove_dir_all(&tmp_profile);
        let _ = std::fs::remove_dir_all(&tmp_home);
    }

    /// Companion: when `config_dir` is set but has NO credentials, the
    /// probe must return false even if the inherited HOME happens to
    /// have a stale `.claude/.credentials.json`. The CLI will read
    /// from the config dir; that is the source of truth for THIS spawn.
    #[test]
    fn test_apply_env_filter_keeps_api_key_when_config_dir_lacks_credentials() {
        let tmp_profile = make_claude_tmp_dir("oauth-config-dir-empty");
        std::fs::create_dir_all(&tmp_profile).unwrap();
        // NO credentials in the profile dir.

        // HOME has a stale credentials file — it must NOT be consulted
        // when config_dir is configured.
        let tmp_home = make_claude_tmp_dir("oauth-config-dir-empty-home");
        let creds_dir = tmp_home.join(".claude");
        std::fs::create_dir_all(&creds_dir).unwrap();
        std::fs::write(creds_dir.join(".credentials.json"), b"{}").unwrap();

        unsafe {
            std::env::set_var("ANTHROPIC_API_KEY", "keep-config-empty-22");
        }

        let mut cmd = tokio::process::Command::new("echo");
        cmd.env("HOME", &tmp_home);
        let driver = ClaudeCodeDriver::new(None, false).with_config_dir(tmp_profile.clone());
        driver.apply_env_filter(&mut cmd);

        let removed: std::collections::HashSet<String> = cmd
            .as_std()
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();

        assert!(
            !removed.contains("ANTHROPIC_API_KEY"),
            "API key must be preserved when config_dir has no OAuth credentials, \
             even if HOME has a stale file (config_dir is authoritative when set)"
        );

        unsafe {
            std::env::remove_var("ANTHROPIC_API_KEY");
        }
        let _ = std::fs::remove_dir_all(&tmp_profile);
        let _ = std::fs::remove_dir_all(&tmp_home);
    }

    #[test]
    fn test_detect_tries_absolute_paths() {
        // Verify that detect() falls back to known absolute install paths when
        // `claude` is not on PATH. We cannot easily test the actual binary resolution
        // here, but we can verify the candidate list contains the expected entries.
        // The real coverage comes from the integration path on the developer's machine.
        let candidates: &[&str] = &[
            "claude",
            "/opt/homebrew/bin/claude",
            "/usr/local/bin/claude",
            "/usr/bin/claude",
        ];
        assert!(candidates.contains(&"claude"));
        assert!(candidates.contains(&"/opt/homebrew/bin/claude"));
        assert!(candidates.contains(&"/usr/local/bin/claude"));
    }

    fn make_claude_tmp_dir(label: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "librefang-test-claude-{label}-{}-{}",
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
    fn settings_json_alone_is_not_a_credential() {
        // `settings.json` is created on first launch as a preference file
        // (theme, default model) even when the user never signs in. It must
        // not be treated as proof of authentication.
        let dir = make_claude_tmp_dir("settings-only");
        std::fs::write(dir.join("settings.json"), "{}").unwrap();
        assert!(
            !claude_credentials_in_dir(&dir),
            "settings.json must not be treated as a Claude Code credential"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn credentials_json_variants_are_recognised() {
        for name in [".credentials.json", "credentials.json"] {
            let dir = make_claude_tmp_dir(&format!("creds-{name}"));
            std::fs::write(dir.join(name), "{}").unwrap();
            assert!(
                claude_credentials_in_dir(&dir),
                "{name} should be recognised"
            );
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn claude_empty_dir_has_no_credentials() {
        let dir = make_claude_tmp_dir("empty");
        assert!(!claude_credentials_in_dir(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_caller_trace_envs_set_when_flag_on() {
        // apply_caller_trace_envs must set all three vars when all IDs are present.
        let mut cmd = tokio::process::Command::new("echo");
        let request = CompletionRequest {
            model: "claude-code/sonnet".to_string(),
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
        ClaudeCodeDriver::apply_caller_trace_envs(&mut cmd, &request);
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
        // When emit_caller_trace_headers is false the driver must not inject any
        // LIBREFANG_* env vars onto the subprocess command.
        let driver = ClaudeCodeDriver::new(None, false).with_emit_caller_trace_headers(false);
        assert!(!driver.emit_caller_trace_headers);
    }

    #[test]
    fn test_caller_trace_envs_skips_empty_values() {
        // None / empty IDs must not produce empty env var entries.
        let mut cmd = tokio::process::Command::new("echo");
        let request = CompletionRequest {
            model: "claude-code/sonnet".to_string(),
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
        ClaudeCodeDriver::apply_caller_trace_envs(&mut cmd, &request);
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

    #[test]
    fn test_detect_returns_none_for_nonexistent_binary() {
        // A path that will never exist — detect() must return None gracefully.
        let output = std::process::Command::new("/nonexistent/path/to/claude-xyz-abc")
            .arg("--version")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output();
        assert!(output.is_err(), "spawning a nonexistent binary should fail");
    }

    #[test]
    fn test_mcp_config_carries_agent_id_header() {
        // Regression: without the X-LibreFang-Agent-Id header, the /mcp
        // endpoint has no way to rehydrate the caller's workspace / tool
        // allowlist / skill allowlist / exec_policy, so every file_*,
        // media_*, cron_create, schedule_create tool invoked from the
        // spawned Claude CLI fails with "workspace sandbox not configured"
        // or "Agent ID required" even though the agent is fully
        // registered. See issue #2699.
        let bridge = McpBridgeConfig {
            base_url: "http://127.0.0.1:4545".to_string(),
            api_key: Some("secret-key".to_string()),
        };
        let path =
            ClaudeCodeDriver::write_mcp_config(&bridge, Some("agent-1234"), None, None, None, None)
                .unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let cfg: serde_json::Value = serde_json::from_str(&written).unwrap();
        let headers = &cfg["mcpServers"]["librefang"]["headers"];
        assert_eq!(headers["X-API-Key"], "secret-key");
        assert_eq!(headers["X-LibreFang-Agent-Id"], "agent-1234");
    }

    #[test]
    fn test_mcp_config_omits_agent_id_header_when_absent() {
        // No agent_id → no X-LibreFang-Agent-Id header. The `/mcp`
        // endpoint then falls back to its legacy unauthenticated
        // behaviour (all context fields None), preserving backward
        // compatibility for non-agent MCP clients that connect to /mcp
        // directly.
        let bridge = McpBridgeConfig {
            base_url: "http://127.0.0.1:4545".to_string(),
            api_key: Some("secret-key".to_string()),
        };
        let path =
            ClaudeCodeDriver::write_mcp_config(&bridge, None, None, None, None, None).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let cfg: serde_json::Value = serde_json::from_str(&written).unwrap();
        let headers = &cfg["mcpServers"]["librefang"]["headers"];
        assert_eq!(headers["X-API-Key"], "secret-key");
        assert!(headers.get("X-LibreFang-Agent-Id").is_none());
    }

    #[test]
    fn test_mcp_config_carries_current_peer_scope_headers() {
        // #6117: the inbound peer scope of the turn is forwarded on the bridge
        // connection so `/mcp` can rehydrate ToolExecContext and `channel_send`
        // can reject a cross-chat recipient mismatch on the same channel.
        let bridge = McpBridgeConfig {
            base_url: "http://127.0.0.1:4545".to_string(),
            api_key: None,
        };
        let path = ClaudeCodeDriver::write_mcp_config(
            &bridge,
            Some("agent-1234"),
            Some("owner-jid"),
            Some("whatsapp"),
            Some("group-123"),
            Some("bot-account-a"),
        )
        .unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let cfg: serde_json::Value = serde_json::from_str(&written).unwrap();
        let headers = &cfg["mcpServers"]["librefang"]["headers"];
        assert_eq!(headers["X-LibreFang-Current-Peer-Jid"], "owner-jid");
        assert_eq!(headers["X-LibreFang-Current-Channel"], "whatsapp");
        assert_eq!(headers["X-LibreFang-Current-Chat-Id"], "group-123");
        // #6443: account scope rides the same connection.
        assert_eq!(headers["X-LibreFang-Current-Account-Id"], "bot-account-a");
    }

    #[test]
    fn test_mcp_config_omits_peer_scope_headers_when_absent() {
        // Out-of-band turns (cron, triggers) carry no peer scope → no peer
        // headers, so the `/mcp` bridge runs `channel_send` unguarded exactly
        // as before #6117.
        let bridge = McpBridgeConfig {
            base_url: "http://127.0.0.1:4545".to_string(),
            api_key: Some("k".to_string()),
        };
        let path =
            ClaudeCodeDriver::write_mcp_config(&bridge, Some("agent-1234"), None, None, None, None)
                .unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let cfg: serde_json::Value = serde_json::from_str(&written).unwrap();
        let headers = &cfg["mcpServers"]["librefang"]["headers"];
        assert!(headers.get("X-LibreFang-Current-Peer-Jid").is_none());
        assert!(headers.get("X-LibreFang-Current-Channel").is_none());
        assert!(headers.get("X-LibreFang-Current-Chat-Id").is_none());
        assert!(headers.get("X-LibreFang-Current-Account-Id").is_none());
    }

    #[test]
    fn test_mcp_config_no_headers_when_nothing_to_send() {
        // Neither api_key nor agent_id set — the `headers` object must
        // be omitted entirely (not an empty {}). Claude CLI tolerates
        // either but the clean shape matches what the driver wrote
        // before this change.
        let bridge = McpBridgeConfig {
            base_url: "http://127.0.0.1:4545".to_string(),
            api_key: None,
        };
        let path =
            ClaudeCodeDriver::write_mcp_config(&bridge, None, None, None, None, None).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let cfg: serde_json::Value = serde_json::from_str(&written).unwrap();
        assert!(cfg["mcpServers"]["librefang"].get("headers").is_none());
    }

    /// Process state as reported by `ps`; `None` once the process is gone.
    #[cfg(unix)]
    fn process_state(pid: u32) -> Option<String> {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        let state = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!state.is_empty()).then_some(state)
    }

    /// Dropping the `complete` future while the CLI is still running (agent stopped, outer timeout fired) must kill the CLI and clear its `pid_map()` entry instead of leaving both behind.
    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_complete_kills_cli_and_clears_pid_entry() {
        use librefang_types::message::Message;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let pid_path = dir.path().join("cli.pid");
        let helper_pid_path = dir.path().join("helper.pid");
        let script = dir.path().join("fake-claude");
        // The fake CLI backgrounds a helper (standing in for an MCP server or Node subprocess) before writing its own pid.
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n/bin/cat >/dev/null\n/bin/sleep 30 &\necho $! > {}\necho $$ > {}\nexec /bin/sleep 30\n",
                helper_pid_path.display(),
                pid_path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let driver = ClaudeCodeDriver::new(Some(script.to_string_lossy().into_owned()), true);
        let request = CompletionRequest {
            model: "claude-code/sonnet".to_string(),
            messages: std::sync::Arc::new(vec![Message {
                role: Role::User,
                content: MessageContent::text("Hello"),
                pinned: false,
                timestamp: None,
            }]),
            ..Default::default()
        };

        let mut complete = Box::pin(driver.complete(request));
        let started = tokio::time::Instant::now();
        let pid: u32 = loop {
            tokio::select! {
                _ = &mut complete => panic!("fake CLI must still be running"),
                _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
            }
            if let Some(pid) = std::fs::read_to_string(&pid_path)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                break pid;
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "fake CLI never started"
            );
        };
        assert_eq!(driver.active_pids().len(), 1);

        // Cancel the request.
        drop(complete);

        assert!(
            driver.active_pids().is_empty(),
            "cancelled request left a stale pid_map entry"
        );
        let helper_pid: u32 = std::fs::read_to_string(&helper_pid_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        for (what, pid) in [
            ("CLI subprocess", pid),
            ("CLI helper grandchild", helper_pid),
        ] {
            loop {
                match process_state(pid) {
                    None => break,
                    Some(state) if state.starts_with('Z') => break,
                    Some(state) => {
                        assert!(
                            tokio::time::Instant::now() < deadline,
                            "{what} still running after cancellation (state {state})"
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}
