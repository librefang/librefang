//! Language-agnostic plugin hook runtime.
//!
//! Hook scripts speak a simple JSON-over-stdin/stdout protocol:
//!
//! 1. librefang writes one JSON object + newline to the script's stdin,
//!    then closes stdin.
//! 2. The script emits one or more lines on stdout; the last line that
//!    parses as JSON is taken as the response.
//! 3. Exit code 0 = success, non-zero = error (stderr is surfaced).
//!
//! This module picks *how* to launch the script based on the plugin's
//! declared `runtime`:
//!
//! - `python` — runs `.py` files through the existing `python_runtime`
//!   (keeps every pre-existing plugin working untouched).
//! - `native` — execs a pre-compiled binary directly. Ideal for V / Rust
//!   / Go / Zig / C++ plugins that ship their own binary.
//! - `v`      — `v run script.v` (V language; <https://github.com/vlang/v>)
//! - `node`   — `node script.js`
//! - `deno`   — `deno run --allow-read script.ts`
//! - `go`     — `go run script.go`
//!
//! Unknown runtime strings fall back to `python` with a warning, so a
//! typo in `plugin.toml` never takes a hook completely offline.
//!
//! The protocol itself is language-agnostic — adding another runtime just
//! means adding a variant to [`PluginRuntime`] and a match arm in
//! [`build_command`]. Each runtime ships with a working ingest +
//! after_turn scaffold template (see `plugin_manager::hook_templates`)
//! that demonstrates the stdin/stdout contract.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tracing::{debug, warn};

use crate::stderr_log::trim_for_log;

/// `tracing` target for per-line plugin-hook stderr (issue #3256). Filter
/// in operator logs via `RUST_LOG=plugin_stderr=info`. Stable wire-format
/// — changing this string breaks downstream log filters and journalctl
/// pipelines, and is pinned by the `plugin_stderr_target_is_stable` unit
/// test.
pub const PLUGIN_STDERR_TARGET: &str = "plugin_stderr";

/// Classify a process exit status into a human-readable label.
///
/// Returns a short string like `"OOM-killed (exit 137)"`, `"SIGSEGV (exit 139)"`,
/// `"killed by signal 9"`, or `"exit code 1"` for ordinary failures.
#[cfg(unix)]
fn classify_exit_status(status: &std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    if let Some(signal) = status.signal() {
        return match signal {
            9 => format!("OOM-killed or SIGKILL (signal {signal})"),
            11 => format!("SIGSEGV — segfault (signal {signal})"),
            31 => format!("SIGSYS — disallowed syscall, seccomp triggered (signal {signal})"),
            _ => format!("killed by signal {signal}"),
        };
    }
    // On Unix, exit code 128+N means "killed by signal N" when reported via wait().
    if let Some(code) = status.code() {
        return match code {
            137 => "OOM-killed or SIGKILL (exit 137)".to_string(),
            139 => "SIGSEGV — segfault (exit 139)".to_string(),
            159 => "SIGSYS — disallowed syscall, seccomp triggered (exit 159)".to_string(),
            _ => format!("exit code {code}"),
        };
    }
    "unknown exit status".to_string()
}

#[cfg(not(unix))]
fn classify_exit_status(status: &std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => "unknown exit status".to_string(),
    }
}

/// Read the peak RSS (VmPeak or VmRSS) of a process from `/proc/{pid}/status`.
///
/// Returns the value in kilobytes, or `None` if unavailable (non-Linux, permission
/// denied, or process already reaped).
///
/// We read `VmPeak` (peak virtual memory) as a proxy for maximum RSS since
/// `VmRSS` is the current value and may already be 0 after exit.
/// Falls back to `VmRSS` if `VmPeak` is absent.
#[cfg(target_os = "linux")]
fn read_proc_rss_kb(pid: u32) -> Option<u64> {
    let path = format!("/proc/{pid}/status");
    let content = std::fs::read_to_string(&path).ok()?;
    // Try VmPeak first, then VmRSS.
    for prefix in &["VmPeak:", "VmRSS:"] {
        for line in content.lines() {
            if line.starts_with(prefix) {
                // Format: "VmPeak:   12345 kB"
                let kb = line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|v| v.parse::<u64>().ok());
                if kb.is_some() {
                    return kb;
                }
            }
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn read_proc_rss_kb(_pid: u32) -> Option<u64> {
    None
}

/// Per-path advisory locks for shared state files.
///
/// Provides mutual exclusion within a single process. Cross-process safety
/// (e.g. two daemon instances) is out of scope — only one daemon should own
/// a plugin's state file at a time.
type StateFileLock = std::sync::Arc<tokio::sync::Mutex<()>>;
type StateFileLockMap = std::collections::HashMap<String, StateFileLock>;
type StateFileLocks = std::sync::Mutex<StateFileLockMap>;

static STATE_FILE_LOCKS: once_cell::sync::Lazy<StateFileLocks> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn lock_state_file_registry(locks: &StateFileLocks) -> std::sync::MutexGuard<'_, StateFileLockMap> {
    match locks.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            warn!("plugin state-file lock registry poisoned; preserving entries and recovering");
            locks.clear_poison();
            poisoned.into_inner()
        }
    }
}

/// Acquire the in-process advisory lock for a shared state file path.
///
/// Must be held for the full duration of any hook subprocess call that
/// may read or write the file (i.e. when `config.state_file.is_some()`).
/// This prevents concurrent ingest + after_turn scripts from racing on
/// the same JSON file within a single daemon process.
///
/// # Cross-process safety
/// This lock is in-process only. Running two LibreFang daemons pointing
/// at the same plugin directory will bypass this protection. Ensure only
/// one daemon owns a plugin's state file at a time.
pub async fn lock_state_file(path: &std::path::Path) -> tokio::sync::OwnedMutexGuard<()> {
    let arc = {
        let mut map = lock_state_file_registry(&STATE_FILE_LOCKS);
        map.entry(path.to_string_lossy().into_owned())
            .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    };
    arc.lock_owned().await
}

/// Which launcher runs a hook script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginRuntime {
    /// `python3 script.py` — the original (and default) runtime.
    Python,
    /// Exec the file directly. Requires the executable bit and a valid
    /// binary (or shebang). Ideal for pre-compiled V / Rust / Go binaries.
    Native,
    /// `v run script.v` — compile-and-run a V source file.
    V,
    /// `node script.js` — CommonJS or ESM, Node's choice.
    Node,
    /// `deno run --allow-read script.ts` — TypeScript via Deno.
    Deno,
    /// `go run script.go` — compile-and-run a single Go file.
    Go,
    /// `ruby script.rb`
    Ruby,
    /// `bash script.sh` — portable shell scripts without needing an exec bit.
    Bash,
    /// `bun run script.ts` — modern JS/TS runtime.
    Bun,
    /// `php script.php` — CLI PHP.
    Php,
    /// `lua script.lua`
    Lua,
    /// Execute the hook as a WebAssembly module via wasmtime + WASI.
    /// The `.wasm` file path is used directly — no interpreter needed.
    Wasm,
    /// A full path (or any string containing `/` or `\`) used verbatim as the
    /// launcher binary.  The script path is passed as the sole argument.
    ///
    /// Example: `runtime = "/opt/homebrew/bin/python3"` in `plugin.toml`
    /// produces the command `/opt/homebrew/bin/python3 <script>`.
    Custom(String),
}

impl PluginRuntime {
    /// Parse a runtime tag from `plugin.toml`. Unknown / empty strings
    /// default to `Python` so a typo is never a hard failure.
    pub fn from_tag(tag: Option<&str>) -> Self {
        match tag.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            None | Some("") | Some("python") | Some("python3") | Some("py") => Self::Python,
            Some("native") | Some("binary") | Some("exec") => Self::Native,
            Some("v") | Some("vlang") => Self::V,
            Some("node") | Some("nodejs") | Some("js") => Self::Node,
            Some("deno") | Some("ts") | Some("typescript") => Self::Deno,
            Some("go") | Some("golang") => Self::Go,
            Some("ruby") | Some("rb") => Self::Ruby,
            Some("bash") | Some("sh") | Some("shell") => Self::Bash,
            Some("bun") => Self::Bun,
            Some("php") => Self::Php,
            Some("lua") => Self::Lua,
            Some("wasm") | Some("webassembly") => Self::Wasm,
            Some(other) => {
                // If the tag looks like a file system path (contains '/' or '\'),
                // treat it as a custom launcher binary rather than silently
                // falling back to Python.  This is the common case for users
                // who set `runtime = "/opt/homebrew/bin/python3"` (or any other
                // full path) in their plugin.toml.
                if other.contains('/') || other.contains('\\') {
                    // Use the *original* (un-lowercased) tag so the path survives.
                    let original = tag.map(str::trim).unwrap_or("").to_string();
                    return Self::Custom(original);
                }
                warn!(
                    "Unknown plugin runtime '{other}', falling back to 'python'. \
                     Valid values: python, native, v, node, deno, go, ruby, bash, bun, php, lua, wasm. \
                     To use a custom launcher binary, provide its full path (e.g. /usr/bin/python3)."
                );
                Self::Python
            }
        }
    }

    /// Human-readable label for error messages and config serialisation.
    ///
    /// Returns a `Cow<'static, str>` so that well-known runtimes avoid an
    /// allocation while `Custom` runtimes can return their path as an owned
    /// string.  Callers can use `Deref` coercion to treat the result as
    /// `&str`, or call `.into_owned()` / `.to_string()` when a `String` is
    /// needed.
    pub fn label(&self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Python => "python".into(),
            Self::Native => "native".into(),
            Self::V => "v".into(),
            Self::Node => "node".into(),
            Self::Deno => "deno".into(),
            Self::Go => "go".into(),
            Self::Ruby => "ruby".into(),
            Self::Bash => "bash".into(),
            Self::Bun => "bun".into(),
            Self::Php => "php".into(),
            Self::Lua => "lua".into(),
            Self::Wasm => "wasm".into(),
            Self::Custom(path) => path.clone().into(),
        }
    }

    /// Whether this runtime requires the script file to carry an executable
    /// bit (`Native` always does; `Custom` does not because the script is
    /// passed as an argument to the custom launcher binary).
    pub fn requires_executable_bit(&self) -> bool {
        matches!(self, Self::Native)
    }

    /// Whether this runtime executes inline (no subprocess fork).
    ///
    /// `Wasm` hooks run inside the daemon via wasmtime, so the persistent
    /// process pool and subprocess-based sandboxing do not apply.
    /// `Custom` runtimes always spawn a subprocess.
    pub fn is_inline(&self) -> bool {
        matches!(self, Self::Wasm)
    }

    /// Canonical file extension for hook scripts of this runtime.
    /// Used when generating scaffold comments in `plugin.toml`.
    pub fn script_extension(&self) -> &'static str {
        match self {
            Self::Python => "py",
            Self::Native => "bin",
            Self::V => "v",
            Self::Node => "js",
            Self::Deno => "ts",
            Self::Go => "go",
            Self::Ruby => "rb",
            Self::Bash => "sh",
            Self::Bun => "ts",
            Self::Php => "php",
            Self::Lua => "lua",
            Self::Wasm => "wasm",
            // Custom launchers don't impose a specific extension.
            Self::Custom(_) => "",
        }
    }

    /// Arguments to pass when probing the launcher for its version.
    /// Most runtimes use `--version`; a few have their own conventions
    /// (Go uses `go version`, Lua uses `lua -v`).
    /// `Wasm` and `Custom` have no fixed launcher, so this is never called in
    /// practice for those variants.
    pub fn version_args(&self) -> &'static [&'static str] {
        match self {
            Self::Go => &["version"],
            Self::Lua => &["-v"],
            _ => &["--version"],
        }
    }

    /// Canonical launcher binary to probe on PATH. `Native`, `Wasm`, and
    /// `Custom` return `None` — either the script is the binary, the hook
    /// runs inline, or the caller must probe the custom path directly.
    pub fn launcher_binary(&self) -> Option<&'static str> {
        match self {
            // Python has a fallback chain (python3 → python → py). The doctor
            // probes all three so a host with only `python` still reports OK.
            Self::Python => Some("python3"),
            Self::Native => None,
            Self::V => Some("v"),
            Self::Node => Some("node"),
            Self::Deno => Some("deno"),
            Self::Go => Some("go"),
            Self::Ruby => Some("ruby"),
            Self::Bash => Some("bash"),
            Self::Bun => Some("bun"),
            Self::Php => Some("php"),
            Self::Lua => Some("lua"),
            // Wasm runs inline via wasmtime — no external launcher binary.
            Self::Wasm => None,
            // Custom launcher: the path is user-supplied, not a fixed binary name.
            Self::Custom(_) => None,
        }
    }

    /// Install hint shown when a runtime's launcher is missing.
    pub fn install_hint(&self) -> &'static str {
        match self {
            Self::Python => "Install Python 3 from https://www.python.org/downloads/ or your OS package manager",
            Self::Native => "Native runtimes have no launcher — make sure the script is executable",
            Self::V => "Install V from https://vlang.io/#install (`v` must be on PATH)",
            Self::Node => "Install Node.js from https://nodejs.org/ (or via nvm/fnm/volta)",
            Self::Deno => "Install Deno from https://deno.com/ (`curl -fsSL https://deno.land/install.sh | sh`)",
            Self::Go => "Install Go from https://go.dev/dl/ (`go` must be on PATH)",
            Self::Ruby => "Install Ruby from https://www.ruby-lang.org/en/downloads/ (or via rbenv/rvm/asdf)",
            Self::Bash => "Install bash via your OS package manager (pre-installed on most Unix-like systems)",
            Self::Bun => "Install Bun from https://bun.sh/ (`curl -fsSL https://bun.sh/install | bash`)",
            Self::Php => "Install PHP from https://www.php.net/downloads.php or your OS package manager",
            Self::Lua => "Install Lua from https://www.lua.org/download.html or your OS package manager",
            Self::Wasm => "Wasm hooks run inline via the built-in wasmtime engine — no external launcher needed",
            Self::Custom(_) => "Custom runtime: verify that the binary path is correct and the binary is executable",
        }
    }

    /// All named runtime variants, in a stable order (useful for diagnostics).
    ///
    /// `Custom` is intentionally excluded because it carries a user-supplied
    /// path and has no fixed canonical form.
    pub fn all() -> &'static [Self] {
        &[
            Self::Python,
            Self::Native,
            Self::V,
            Self::Node,
            Self::Deno,
            Self::Go,
            Self::Ruby,
            Self::Bash,
            Self::Bun,
            Self::Php,
            Self::Lua,
            Self::Wasm,
        ]
    }
}

/// Availability + version info for a single runtime on this host.
///
/// Returned by [`check_runtime_status`] and aggregated into the doctor
/// endpoint. `Native` is always reported as available — nothing to probe.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RuntimeStatus {
    /// Canonical runtime tag (`python`, `native`, `v`, ...).
    pub runtime: String,
    /// Launcher binary actually resolved on PATH, if any.
    pub launcher: Option<String>,
    /// `true` if the launcher was found and responded to `--version`.
    pub available: bool,
    /// First non-empty line of the launcher's `--version` output, trimmed.
    pub version: Option<String>,
    /// Human-facing install hint. Populated for every runtime; consumers
    /// should only surface it when `available` is false.
    pub install_hint: String,
}

/// Probe one runtime by shelling out to `{launcher} --version`.
///
/// Blocking — call from `spawn_blocking` if invoking from an async handler.
/// Cheap enough (<100ms per launcher on a warm cache) that the doctor
/// endpoint probes every runtime on every call without caching.
pub fn check_runtime_status(runtime: PluginRuntime) -> RuntimeStatus {
    check_runtime_status_with(runtime, probe_launcher_version)
}

fn check_runtime_status_with(
    runtime: PluginRuntime,
    mut probe: impl FnMut(&str, &[&str]) -> Option<Option<String>>,
) -> RuntimeStatus {
    let tag = runtime.label().to_string();
    let hint = runtime.install_hint().to_string();

    // Native has no launcher — report as available unconditionally.
    let Some(primary) = runtime.launcher_binary() else {
        return RuntimeStatus {
            runtime: tag,
            launcher: None,
            available: true,
            version: None,
            install_hint: hint,
        };
    };

    // Windows may only have the Python Launcher (`py`) on PATH.
    let candidates: &[&str] = match &runtime {
        PluginRuntime::Python => &["python3", "python", "py"],
        _ => std::slice::from_ref(&primary),
    };

    let version_args = runtime.version_args();
    for candidate in candidates {
        if let Some(version) = probe(candidate, version_args) {
            return RuntimeStatus {
                runtime: tag,
                launcher: Some((*candidate).to_string()),
                available: true,
                version,
                install_hint: hint,
            };
        }
    }

    RuntimeStatus {
        runtime: tag,
        launcher: None,
        available: false,
        version: None,
        install_hint: hint,
    }
}

/// Run `{launcher} {version_args...}` with a 5-second wall-clock cap and
/// return the first non-empty line of its output.
///
/// A bounded timeout protects the doctor endpoint from a hanging launcher
/// (broken PATH shim, interactive prompt, stuck network in a wrapper script)
/// locking the spawn_blocking thread indefinitely. stdin is redirected to
/// null so launchers like `lua -v` don't drop into an interactive REPL
/// when they inherit a TTY. Returns `None` if the launcher is missing,
/// exits non-zero, produces no output, or exceeds the deadline.
///
/// Outer `Option` = success/failure. Inner `Option<String>` = the version
/// string (if any output was captured).
fn probe_launcher_version(launcher: &str, version_args: &[&str]) -> Option<Option<String>> {
    const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
    const POLL_INTERVAL: Duration = Duration::from_millis(25);

    let mut command = std::process::Command::new(launcher);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .args(version_args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;

    let deadline = std::time::Instant::now() + PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };

    if !status.success() {
        return None;
    }

    // Read any buffered output. wait_with_output would re-wait (we already
    // waited), so read the pipes directly.
    use std::io::Read;
    let mut stdout = Vec::new();
    if let Some(mut s) = child.stdout.take() {
        let _ = s.read_to_end(&mut stdout);
    }
    let mut stderr = Vec::new();
    if let Some(mut s) = child.stderr.take() {
        let _ = s.read_to_end(&mut stderr);
    }
    // `--version` may write to stdout OR stderr (old Python 2 wrote to stderr).
    let raw = if !stdout.is_empty() { stdout } else { stderr };
    let version = String::from_utf8_lossy(&raw)
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string());
    Some(version)
}

/// Error surfaced from a plugin hook run.
#[derive(Debug, thiserror::Error)]
pub enum PluginRuntimeError {
    #[error("Script not found: {0}")]
    ScriptNotFound(String),
    #[error("Path traversal denied: {0}")]
    PathTraversal(String),
    #[error("Runtime launcher '{launcher}' not found on PATH: {reason}")]
    LauncherNotFound { launcher: String, reason: String },
    #[error("Failed to spawn hook: {0}")]
    SpawnFailed(String),
    #[error("IO error: {0}")]
    Io(String),
    #[error("Hook timed out after {0}s")]
    Timeout(u64),
    #[error("Hook exited with code {code:?}. stderr: {stderr}")]
    ScriptError { code: Option<i32>, stderr: String },
    #[error("Hook produced no output")]
    EmptyOutput,
    #[error("Hook output could not be parsed: {0}")]
    InvalidOutput(String),
}

/// Minimum config shared by every runtime.
#[derive(Debug, Clone)]
pub struct HookConfig {
    /// Max execution time — hook scripts should be snappy.
    pub timeout_secs: u64,
    /// Working directory for the spawned process.
    pub working_dir: Option<PathBuf>,
    /// Extra env var names to pass through from the parent process.
    pub allowed_env_vars: Vec<String>,
    /// Plugin-declared env vars injected directly (key=value).
    ///
    /// Values starting with `${VAR}` are expanded from `std::env` at spawn time.
    /// This is populated from `plugin.toml`'s `[env]` section.
    pub plugin_env: Vec<(String, String)>,
    /// Maximum virtual memory (MiB) for the hook subprocess.
    ///
    /// Applied via `RLIMIT_AS` on Linux. Ignored on other platforms (warning
    /// is logged instead). `None` means no limit beyond the OS default.
    pub max_memory_mb: Option<u64>,
    /// Allow the hook subprocess to open network connections.
    ///
    /// When `false`: on Linux, wraps the launch with `unshare --net` if that
    /// binary is available; on all platforms, injects `no_proxy=*`/`NO_PROXY=*`
    /// into the subprocess env. Defaults to `false` (secure-by-default — a
    /// plugin that needs outbound network must opt in with `allow_network = true`).
    pub allow_network: bool,
    /// Whether hook subprocesses are allowed filesystem write access.
    ///
    /// When `false`:
    /// - `LIBREFANG_READONLY_FS=1` env var is injected (advisory, for well-behaved scripts)
    /// - On Linux 5.13+: Landlock LSM restriction applied in child before exec (enforced)
    /// - On Linux (older): best-effort `unshare --mount` (requires user namespaces)
    ///
    /// Syscall sandboxing (seccomp-sandbox feature):
    /// - Applied unconditionally on Linux when feature is enabled
    /// - Allowlist of ~60 syscalls; any other syscall kills the process with SIGSYS
    /// - Does not require root or user namespaces
    ///
    /// Defaults to `false` (secure-by-default — a plugin that needs filesystem
    /// write access must opt in with `allow_filesystem = true`).
    pub allow_filesystem: bool,
    /// Path to the per-plugin shared state JSON file.
    ///
    /// When `Some`, the path is injected as `LIBREFANG_STATE_FILE` into the
    /// subprocess environment. Hook scripts can read/write this file to persist
    /// state across invocations. The file is created (as `{}`) if it does not
    /// exist. `None` = shared state disabled (default).
    pub state_file: Option<PathBuf>,
    /// Per-hook timeout overrides (seconds).  Hook names listed here override
    /// `timeout_secs`.  Example: `{"bootstrap": 60, "ingest": 5}`.
    pub hook_timeouts: std::collections::HashMap<String, u64>,
    /// Base delay between hook retries in milliseconds.
    ///
    /// This is the delay used for the first retry attempt (attempt 0).
    /// Subsequent attempts are scaled by `retry_backoff_multiplier`, up to
    /// `max_retry_delay_ms`. Defaults to `500` ms.
    pub retry_delay_ms: u64,
    /// Multiplier applied to the delay on each successive retry attempt.
    /// `1.0` means fixed delay (no backoff).  `2.0` means delay doubles each
    /// attempt.  Defaults to `2.0`.
    pub retry_backoff_multiplier: f64,
    /// Maximum delay between retries in milliseconds, regardless of
    /// how many times the multiplier has been applied.  Defaults to 30 000 ms.
    pub max_retry_delay_ms: u64,
}

impl Default for HookConfig {
    fn default() -> Self {
        Self {
            timeout_secs: 30,
            working_dir: None,
            allowed_env_vars: Vec::new(),
            plugin_env: Vec::new(),
            max_memory_mb: None,
            allow_network: false,
            allow_filesystem: false,
            state_file: None,
            hook_timeouts: std::collections::HashMap::new(),
            retry_delay_ms: 500,
            retry_backoff_multiplier: 2.0,
            max_retry_delay_ms: 30_000,
        }
    }
}

impl HookConfig {
    /// Return the effective timeout for a given hook name.
    /// Falls back to `self.timeout_secs` if no specific override is set.
    pub fn timeout_for(&self, hook_name: &str) -> u64 {
        self.hook_timeouts
            .get(hook_name)
            .copied()
            .unwrap_or(self.timeout_secs)
    }

    /// Compute the retry delay for a given attempt number (0-indexed).
    ///
    /// `attempt 0` → `retry_delay_ms` (base)
    /// `attempt 1` → `retry_delay_ms * multiplier`
    /// `attempt n` → capped at `max_retry_delay_ms`
    pub fn delay_for_attempt(&self, attempt: u32) -> u64 {
        if attempt == 0 {
            return self.retry_delay_ms;
        }
        let delay = self.retry_delay_ms as f64 * self.retry_backoff_multiplier.powi(attempt as i32);
        delay.min(self.max_retry_delay_ms as f64) as u64
    }
}

/// Reject `..` components. Every runtime validates this before spawn.
fn validate_path_traversal(path: &str) -> Result<(), PluginRuntimeError> {
    for component in Path::new(path).components() {
        if matches!(component, std::path::Component::ParentDir) {
            return Err(PluginRuntimeError::PathTraversal(path.to_string()));
        }
    }
    Ok(())
}

/// Build the command line for a given runtime + script path.
///
/// Returns `(launcher, args)`. `launcher` is the program we `exec`;
/// `args` are its arguments (the first arg is typically the script path).
fn build_command(
    runtime: PluginRuntime,
    script_path: &str,
) -> Result<(String, Vec<String>), PluginRuntimeError> {
    match runtime {
        PluginRuntime::Python => {
            // Probe for python3 / python / py at spawn time — matches the
            // interpreter discovery the python_runtime module has always done.
            Ok((
                crate::python_runtime::find_python_interpreter(),
                vec![script_path.to_string()],
            ))
        }
        PluginRuntime::Native => {
            // Exec the file directly — no interpreter. We rely on the
            // executable bit + shebang, so absolute paths are fine.
            Ok((script_path.to_string(), Vec::new()))
        }
        PluginRuntime::V => Ok((
            "v".to_string(),
            vec![
                "-no-retry-compilation".to_string(),
                "run".to_string(),
                script_path.to_string(),
            ],
        )),
        PluginRuntime::Node => Ok(("node".to_string(), vec![script_path.to_string()])),
        PluginRuntime::Deno => Ok((
            "deno".to_string(),
            vec![
                "run".to_string(),
                "--allow-read".to_string(),
                "--allow-env".to_string(),
                script_path.to_string(),
            ],
        )),
        PluginRuntime::Go => Ok((
            "go".to_string(),
            vec!["run".to_string(), script_path.to_string()],
        )),
        PluginRuntime::Ruby => Ok(("ruby".to_string(), vec![script_path.to_string()])),
        PluginRuntime::Bash => Ok(("bash".to_string(), vec![script_path.to_string()])),
        PluginRuntime::Bun => Ok((
            "bun".to_string(),
            vec!["run".to_string(), script_path.to_string()],
        )),
        PluginRuntime::Php => Ok(("php".to_string(), vec![script_path.to_string()])),
        PluginRuntime::Lua => Ok(("lua".to_string(), vec![script_path.to_string()])),
        // Wasm is handled inline before build_command is reached.
        PluginRuntime::Wasm => Err(PluginRuntimeError::SpawnFailed(
            "build_command called for Wasm runtime — this is a bug; Wasm hooks must be \
             dispatched via run_wasm_hook before reaching build_command"
                .to_string(),
        )),
        // Custom launcher: use the full path verbatim, pass the script as the
        // sole argument.  This is the fix for hooks whose `runtime` is set to
        // a full binary path such as `/opt/homebrew/bin/python3`.
        PluginRuntime::Custom(launcher) => Ok((launcher.clone(), vec![script_path.to_string()])),
    }
}

/// Env vars a given runtime needs from the parent process to function.
///
/// These land on top of the baseline (PATH, HOME, LIBREFANG_*) that every
/// runtime gets. They're passthrough only — we never synthesize values,
/// just forward whatever the user had.
fn runtime_passthrough_vars(runtime: PluginRuntime) -> &'static [&'static str] {
    match runtime {
        // Python: venv activation + module search path.
        PluginRuntime::Python => &["PYTHONPATH", "VIRTUAL_ENV", "PYTHONIOENCODING"],
        // V: module lookup dir.
        PluginRuntime::V => &["VMODULES"],
        // Node: CommonJS resolver roots.
        PluginRuntime::Node => &["NODE_PATH"],
        // Deno: dep cache.
        PluginRuntime::Deno => &["DENO_DIR"],
        // Go: toolchain + module cache.
        PluginRuntime::Go => &["GOPATH", "GOMODCACHE", "GOCACHE"],
        // Ruby: load path + gem dirs.
        PluginRuntime::Ruby => &["RUBYLIB", "RUBYOPT", "GEM_HOME", "GEM_PATH"],
        // Bash: nothing beyond baseline — scripts read their own env.
        PluginRuntime::Bash => &[],
        // Bun: install + dep cache location.
        PluginRuntime::Bun => &["BUN_INSTALL"],
        // PHP: INI scan dir (user-level php.ini).
        PluginRuntime::Php => &["PHP_INI_SCAN_DIR"],
        // Lua: module search paths.
        PluginRuntime::Lua => &["LUA_PATH", "LUA_CPATH"],
        // Native binaries get nothing runtime-specific — any needed env
        // has to be listed in `config.allowed_env_vars`.
        PluginRuntime::Native => &[],
        // Wasm runs inline — no subprocess, no passthrough vars needed.
        PluginRuntime::Wasm => &[],
        // Custom launchers get nothing runtime-specific by default — users
        // can add any required env vars via `config.allowed_env_vars`.
        PluginRuntime::Custom(_) => &[],
    }
}

/// On Linux, probe whether `unshare` can actually create the given namespace
/// in the current environment.
///
/// The probe runs `unshare --<ns> -- true` and checks for a clean exit.
/// Probing the *operation* (not merely `unshare --help`) matters because
/// `unshare` being installed does not imply the kernel will grant the
/// namespace: unprivileged containers (Docker without `--privileged`),
/// hardened CI runners, and seccomp-restricted hosts routinely have the
/// binary present but reject `CLONE_NEWNET` / `CLONE_NEWNS` with EPERM.
/// If we wrapped on `--help` alone, every locked-down hook would be spawned
/// behind an `unshare` that exits non-zero before exec — killing the child
/// (surfacing as a "Broken pipe" when the parent writes stdin) instead of
/// merely failing open to the env-var soft isolation. With deny-by-default
/// now the default posture (#2), that would break essentially every plugin
/// in those environments, so the probe must reflect reality.
#[cfg(target_os = "linux")]
fn unshare_namespace_works(ns_flag: &str) -> bool {
    std::process::Command::new("unshare")
        .arg(ns_flag)
        .args(["--", "true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// On Linux, attempt to wrap a command with `unshare --net` for true network
/// namespace isolation when `allow_network == false`.
///
/// Returns `(launcher, args)` unchanged if the kernel will not grant a network
/// namespace here (see `unshare_namespace_works`) or if we are not on Linux.
/// In that case the env-var soft isolation applied by the caller is the only
/// network restriction — best-effort, never fatal to the hook.
#[cfg(target_os = "linux")]
fn try_wrap_with_unshare(launcher: &str, args: &[String]) -> (String, Vec<String>) {
    if unshare_namespace_works("--net") {
        let mut new_args = vec!["--net".to_string(), "--".to_string(), launcher.to_string()];
        new_args.extend_from_slice(args);
        return ("unshare".to_string(), new_args);
    }
    (launcher.to_string(), args.to_vec())
}

#[cfg(not(target_os = "linux"))]
fn try_wrap_with_unshare(launcher: &str, args: &[String]) -> (String, Vec<String>) {
    (launcher.to_string(), args.to_vec())
}

/// On Linux, attempt to wrap a command with `unshare --mount` for mount namespace
/// isolation when `allow_filesystem == false`.
///
/// Returns `(launcher, args)` unchanged if the kernel will not grant a mount
/// namespace here (see `unshare_namespace_works`) or if we are not on Linux.
/// Best-effort: falls back to the env-var / Landlock isolation the caller
/// applies; never fatal to the hook.
#[cfg(target_os = "linux")]
fn try_wrap_with_unshare_mount(launcher: &str, args: &[String]) -> (String, Vec<String>) {
    if unshare_namespace_works("--mount") {
        let mut new_args = vec![
            "--mount".to_string(),
            "--".to_string(),
            launcher.to_string(),
        ];
        new_args.extend_from_slice(args);
        return ("unshare".to_string(), new_args);
    }
    (launcher.to_string(), args.to_vec())
}

#[cfg(not(target_os = "linux"))]
fn try_wrap_with_unshare_mount(launcher: &str, args: &[String]) -> (String, Vec<String>) {
    (launcher.to_string(), args.to_vec())
}

/// Attempt to apply a Landlock read-only filesystem restriction to the current process.
///
/// Landlock (Linux 5.13+) allows unprivileged processes to restrict their own
/// filesystem access without requiring root or `unshare`.  We restrict to read-only
/// access for the entire filesystem, then re-allow read-write for a per-call temp dir.
///
/// Returns `true` if Landlock was applied, `false` if unavailable (older kernel, non-Linux,
/// or compiled without the `landlock-sandbox` feature).
#[cfg(all(target_os = "linux", feature = "landlock-sandbox"))]
fn try_apply_landlock_readonly(allow_write_dir: Option<&std::path::Path>) -> bool {
    use landlock::{
        Access, AccessFs, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr,
        RulesetStatus, ABI,
    };
    let abi = ABI::V3;
    let result = Ruleset::default()
        .handle_access(AccessFs::from_read(abi))
        .and_then(|r| r.create())
        .and_then(|mut r| {
            // `add_rule` consumes `self` and returns a fresh ruleset; rebind
            // so successive calls compose, and bubble errors up via `?`.
            if let Ok(fd) = PathFd::new("/") {
                r = r.add_rule(PathBeneath::new(fd, AccessFs::from_read(abi)))?;
            }
            if let Some(dir) = allow_write_dir {
                if let Ok(fd) = PathFd::new(dir) {
                    r = r.add_rule(PathBeneath::new(fd, AccessFs::from_all(abi)))?;
                }
            }
            r.restrict_self()
        });
    match result {
        Ok(outcome) => matches!(
            outcome.ruleset,
            RulesetStatus::FullyEnforced | RulesetStatus::PartiallyEnforced
        ),
        Err(_) => false,
    }
}

#[cfg(not(all(target_os = "linux", feature = "landlock-sandbox")))]
#[allow(dead_code)]
fn try_apply_landlock_readonly(_allow_write_dir: Option<&std::path::Path>) -> bool {
    false
}

/// Apply a seccomp syscall allowlist in the current process (intended for use
/// in `pre_exec` after fork, before exec).
///
/// Allows only the syscalls a well-behaved interpreter (Python/Node/etc.) needs:
/// file I/O, memory management, process control, networking (optional), and IPC.
/// Any other syscall causes the process to be killed with SIGSYS.
///
/// `_allow_network` is reserved for future per-socket-type filtering; sockets
/// are currently always allowed because Unix-domain IPC needs them regardless.
///
/// Returns `true` if the filter was installed successfully, `false` on error.
#[cfg(all(target_os = "linux", feature = "seccomp-sandbox"))]
fn apply_seccomp_allowlist(_allow_network: bool) -> bool {
    use seccompiler::{BpfProgram, SeccompAction, SeccompFilter, SeccompRule};

    // Build the allowlist from libc::SYS_* compile-time constants so the set
    // is guaranteed to exist on the target arch.  Syscalls that were replaced
    // by *at-variants on aarch64 (open→openat, stat→newfstatat, fork→clone,
    // etc.) are gated to x86_64 only; the universal *at equivalents always
    // appear in the base list so coverage is equivalent on both arches.
    #[allow(unused_mut)]
    let mut allowed: Vec<i64> = vec![
        // Memory management
        libc::SYS_mmap,
        libc::SYS_mprotect,
        libc::SYS_munmap,
        libc::SYS_brk,
        libc::SYS_madvise,
        libc::SYS_mremap,
        libc::SYS_mlock,
        libc::SYS_munlock,
        libc::SYS_mlockall,
        libc::SYS_munlockall,
        // File I/O — universal variants
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_readv,
        libc::SYS_writev,
        libc::SYS_pread64,
        libc::SYS_pwrite64,
        libc::SYS_openat,
        libc::SYS_close,
        libc::SYS_close_range,
        libc::SYS_fstat,
        libc::SYS_newfstatat,
        libc::SYS_faccessat,
        // glibc 2.33+ resolves library access through faccessat2 when the
        // dynamic linker locates shared libraries for a freshly exec'd binary.
        libc::SYS_faccessat2,
        libc::SYS_lseek,
        libc::SYS_dup,
        libc::SYS_dup3,
        libc::SYS_pipe2,
        libc::SYS_vmsplice,
        libc::SYS_splice,
        libc::SYS_tee,
        libc::SYS_fcntl,
        libc::SYS_ioctl,
        libc::SYS_fsync,
        libc::SYS_fdatasync,
        libc::SYS_getcwd,
        libc::SYS_chdir,
        libc::SYS_statfs,
        libc::SYS_fstatfs,
        libc::SYS_umask,
        libc::SYS_mkdirat,
        libc::SYS_unlinkat,
        libc::SYS_renameat,
        libc::SYS_symlinkat,
        libc::SYS_readlinkat,
        libc::SYS_getdents64,
        // Process
        libc::SYS_exit,
        libc::SYS_exit_group,
        libc::SYS_getpid,
        libc::SYS_getppid,
        libc::SYS_gettid,
        libc::SYS_set_tid_address,
        // glibc registers the robust-mutex list and (2.35+) the restartable
        // sequence area during process/thread init.
        libc::SYS_set_robust_list,
        libc::SYS_rseq,
        libc::SYS_futex,
        libc::SYS_nanosleep,
        libc::SYS_clock_gettime,
        libc::SYS_clock_nanosleep,
        libc::SYS_prlimit64,
        libc::SYS_uname,
        libc::SYS_sysinfo,
        libc::SYS_times,
        // Signals
        libc::SYS_rt_sigaction,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigreturn,
        libc::SYS_sigaltstack,
        libc::SYS_kill,
        libc::SYS_tgkill,
        // Threads / process creation — universal variants
        libc::SYS_clone,
        libc::SYS_clone3, // Go 1.23+ and newer glibc use clone3 on Linux 5.3+
        libc::SYS_execve,
        libc::SYS_execveat,
        libc::SYS_wait4,
        libc::SYS_waitid,
        // Job control: /bin/sh (dash) puts a spawned external command in its
        // own process group via setpgid when a hook shells out (e.g. `sleep`).
        // A hook that only uses shell builtins never trips this, which is why
        // it slipped past the locked-down round-trip test.
        libc::SYS_setpgid,
        libc::SYS_getpgid,
        libc::SYS_getsid,
        libc::SYS_setsid,
        // I/O multiplexing — universal variants
        libc::SYS_pselect6,
        libc::SYS_ppoll,
        libc::SYS_epoll_create1,
        libc::SYS_epoll_ctl,
        libc::SYS_epoll_pwait,
        // Sockets (also needed for Unix-domain IPC when allow_network is false)
        libc::SYS_socket,
        libc::SYS_connect,
        libc::SYS_bind,
        libc::SYS_listen,
        libc::SYS_accept,
        libc::SYS_accept4,
        libc::SYS_getsockopt,
        libc::SYS_setsockopt,
        libc::SYS_getsockname,
        libc::SYS_getpeername,
        libc::SYS_sendto,
        libc::SYS_recvfrom,
        libc::SYS_sendmsg,
        libc::SYS_recvmsg,
        libc::SYS_shutdown,
        // Timers / event fds
        libc::SYS_eventfd2,
        libc::SYS_timerfd_create,
        libc::SYS_timerfd_settime,
        libc::SYS_timerfd_gettime,
        // Misc
        libc::SYS_prctl,
        libc::SYS_getrandom,
        libc::SYS_getuid,
        libc::SYS_getgid,
        libc::SYS_geteuid,
        libc::SYS_getegid,
        libc::SYS_getresuid,
        libc::SYS_getresgid,
        libc::SYS_getgroups,
        libc::SYS_setgroups,
        // prlimit64 is the universal replacement for getrlimit/setrlimit;
        // the legacy syscalls are x86_64-only (see cfg block below).
        //
        // Runtime / glibc start-up syscalls. Modern glibc (>= 2.35) and the
        // language runtimes we launch (sh, python3, node, go) issue these
        // during thread / process bring-up; omitting them makes the
        // KillProcess filter SIGSYS the child before it ever reads stdin,
        // which surfaces to the parent as a "Broken pipe". These were the
        // missing entries that blocked enabling `seccomp-sandbox` in the
        // default feature set — without them every hook child died on
        // aarch64. Universal variants (present on both x86_64 and aarch64).
        libc::SYS_rseq,            // glibc >= 2.35 restartable sequences (per-thread)
        libc::SYS_set_robust_list, // pthread robust-mutex bookkeeping at thread start
        libc::SYS_get_robust_list,
        libc::SYS_rt_sigtimedwait, // signal waits in runtimes (Go scheduler, Python)
        libc::SYS_restart_syscall, // kernel-injected on EINTR resume
        libc::SYS_clock_getres,
        libc::SYS_sched_getaffinity, // CPU topology probe (Go/Node thread pools)
        libc::SYS_sched_yield,
        libc::SYS_statx,      // glibc stat family routes through statx on new kernels
        libc::SYS_membarrier, // memory-barrier sync used by some runtimes
    ];

    // x86_64-only syscalls: these were replaced by *at / newer variants on
    // aarch64 and do not exist there.  Add them on x86_64 so existing code
    // that still uses the legacy ABI is not blocked.
    #[cfg(target_arch = "x86_64")]
    allowed.extend_from_slice(&[
        libc::SYS_open,
        libc::SYS_stat,
        libc::SYS_lstat,
        libc::SYS_access,
        libc::SYS_dup2,
        libc::SYS_pipe,
        libc::SYS_select,
        libc::SYS_poll,
        libc::SYS_epoll_create,
        libc::SYS_epoll_wait,
        libc::SYS_eventfd,
        libc::SYS_getdents,
        // getpgrp is x86_64-only (aarch64 has no such syscall — glibc routes it
        // through getpgid(0) there). dash reads the process group under job
        // control when spawning external commands.
        libc::SYS_getpgrp,
        libc::SYS_mkdir,
        libc::SYS_rmdir,
        libc::SYS_unlink,
        libc::SYS_rename,
        libc::SYS_symlink,
        libc::SYS_readlink,
        libc::SYS_fork,
        // Debian/Ubuntu `dash` (/bin/sh) is built with USE_VFORK, so it spawns
        // external commands (e.g. a hook running `sleep`) via the x86_64 vfork
        // syscall — absent on aarch64, which is why it was missing here and the
        // spawn was SIGSYS-killed only on x86_64 CI.
        libc::SYS_vfork,
        libc::SYS_arch_prctl,
        // Legacy resource-limit syscalls replaced by prlimit64 on aarch64
        libc::SYS_getrlimit,
        libc::SYS_setrlimit,
    ]);

    let rules: std::collections::BTreeMap<i64, Vec<SeccompRule>> =
        allowed.into_iter().map(|n| (n, vec![])).collect();

    let target_arch = match std::env::consts::ARCH.try_into() {
        Ok(arch) => arch,
        Err(_) => return false, // unknown arch — don't apply a mismatched filter
    };

    let filter = match SeccompFilter::new(
        rules,
        SeccompAction::KillProcess,
        SeccompAction::Allow,
        target_arch,
    ) {
        Ok(f) => f,
        Err(_) => return false,
    };

    let prog: BpfProgram = match filter.try_into() {
        Ok(p) => p,
        Err(_) => return false,
    };

    seccompiler::apply_filter(&prog).is_ok()
}

#[cfg(not(all(target_os = "linux", feature = "seccomp-sandbox")))]
#[allow(dead_code)]
fn apply_seccomp_allowlist(_allow_network: bool) -> bool {
    false
}

/// Wrap the launcher in `unshare` namespaces according to the sandbox flags.
///
/// `allow_network = false` adds `unshare --net` and `allow_filesystem = false` adds `unshare --mount`, each only where the kernel grants the namespace (best-effort, see [`unshare_namespace_works`]).
fn sandboxed_launcher(
    launcher: String,
    args: Vec<String>,
    config: &HookConfig,
) -> (String, Vec<String>) {
    let (mut l, mut a) = (launcher, args);
    if !config.allow_network {
        (l, a) = try_wrap_with_unshare(&l, &a);
    }
    if !config.allow_filesystem {
        (l, a) = try_wrap_with_unshare_mount(&l, &a);
    }
    (l, a)
}

/// Scoped TMPDIR handed to a hook subprocess whose filesystem writes are denied; removed on drop.
struct HookTmpDir(PathBuf);

impl Drop for HookTmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Environment the sandbox layers on top of [`hook_baseline_env`]; identical for one-shot and persistent hook subprocesses.
///
/// - `allow_network = false`: proxy-blocking vars so well-behaved HTTP clients honour the restriction, plus `LIBREFANG_SANDBOX=1`.
/// - `allow_filesystem = false`: `LIBREFANG_READONLY_FS=1`, `HOME=/dev/null` and `TMPDIR` pointing at `tmpdir`.
/// - `max_memory_mb`: advisory `LIBREFANG_MAX_MEMORY_MB`.
/// - `state_file`: `LIBREFANG_STATE_FILE`.
fn hook_sandbox_env(config: &HookConfig, tmpdir: Option<&Path>) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut set = |k: &str, v: &str| env.push((k.to_string(), v.to_string()));
    if !config.allow_network {
        set("no_proxy", "*");
        set("NO_PROXY", "*");
        set("http_proxy", "");
        set("https_proxy", "");
        set("HTTP_PROXY", "");
        set("HTTPS_PROXY", "");
        set("LIBREFANG_SANDBOX", "1");
    }
    if !config.allow_filesystem {
        set("LIBREFANG_READONLY_FS", "1");
        set("HOME", "/dev/null");
        if let Some(tmp) = tmpdir {
            set("TMPDIR", &tmp.display().to_string());
        }
    }
    if let Some(mb) = config.max_memory_mb {
        set("LIBREFANG_MAX_MEMORY_MB", &mb.to_string());
    }
    if let Some(ref state_path) = config.state_file {
        set(
            "LIBREFANG_STATE_FILE",
            state_path.to_string_lossy().as_ref(),
        );
    }
    env
}

/// Apply the hook sandbox to `cmd`: working directory, [`hook_sandbox_env`], the shared state file, the Landlock read-only restriction and the seccomp allowlist.
///
/// Called by both [`run_hook_json`] and [`HookProcessPool`] after the baseline env, so a plugin gets the same confinement whether or not it sets `persistent_subprocess`.
/// Returns the scoped TMPDIR (when filesystem writes are denied), which must outlive the subprocess.
fn apply_hook_sandbox(cmd: &mut Command, config: &HookConfig) -> Option<HookTmpDir> {
    if let Some(ref wd) = config.working_dir {
        cmd.current_dir(wd);
    }

    let tmpdir = if !config.allow_filesystem {
        let tmp = std::env::temp_dir().join(format!("librefang_hook_{}", uuid_v4_hex()));
        let _ = std::fs::create_dir_all(&tmp);
        debug!(
            tmpdir = %tmp.display(),
            "Filesystem isolation: LIBREFANG_READONLY_FS=1, HOME=/dev/null, scoped TMPDIR"
        );
        Some(HookTmpDir(tmp))
    } else {
        None
    };

    // Shared state KV store: ensure the file exists so hook scripts can read/write persistent state across invocations.
    if let Some(ref state_path) = config.state_file {
        if !state_path.exists() {
            if let Some(parent) = state_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(state_path, "{}");
        }
        debug!(state_file = %state_path.display(), "Shared state file injected");
    }
    if let Some(mb) = config.max_memory_mb {
        debug!(
            max_memory_mb = mb,
            "Memory limit set (advisory via env var; hard limit requires libc dep)"
        );
    }

    for (k, v) in hook_sandbox_env(config, tmpdir.as_ref().map(|t| t.0.as_path())) {
        cmd.env(k, v);
    }

    // Apply Landlock filesystem restriction in the child process before exec.
    // This is done via unsafe pre_exec which runs in the forked child after fork()
    // but before exec(), so it restricts only the child's filesystem access.
    #[cfg(all(target_os = "linux", feature = "landlock-sandbox"))]
    if !config.allow_filesystem {
        let write_dir = tmpdir.as_ref().map(|t| t.0.clone());
        // SAFETY: pre_exec runs after fork() in the child.
        // We only call try_apply_landlock_readonly which uses only async-signal-safe-equivalent operations (syscalls via the landlock crate).
        unsafe {
            cmd.pre_exec(move || {
                try_apply_landlock_readonly(write_dir.as_deref());
                Ok(())
            });
        }
    }

    // Apply seccomp syscall allowlist (requires seccomp-sandbox feature).
    // Applied unconditionally when the feature is enabled — seccomp is a defence-in-depth measure independent of filesystem restrictions.
    #[cfg(all(target_os = "linux", feature = "seccomp-sandbox"))]
    {
        let allow_net = config.allow_network;
        unsafe {
            cmd.pre_exec(move || {
                // Non-fatal: log failure but don't abort the spawn.
                if !apply_seccomp_allowlist(allow_net) {
                    // Can't use tracing here (post-fork), use stderr.
                    let _ = std::io::Write::write_all(
                        &mut std::io::stderr(),
                        b"[librefang] seccomp filter failed to apply\n",
                    );
                }
                Ok(())
            });
        }
    }

    tmpdir
}

/// Removes every complete (`\n`-terminated) line from the front of `pending` and returns them decoded lossily, newline included.
/// With `at_eof`, a trailing unterminated line is returned too, matching what `read_line` used to yield for it.
fn take_hook_output_lines(pending: &mut Vec<u8>, at_eof: bool) -> Vec<String> {
    let end = if at_eof {
        pending.len()
    } else {
        match pending.iter().rposition(|b| *b == b'\n') {
            Some(pos) => pos + 1,
            None => return Vec::new(),
        }
    };
    let complete: Vec<u8> = pending.drain(..end).collect();
    complete
        .split_inclusive(|b| *b == b'\n')
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .collect()
}

/// Run a hook script and parse the last JSON line of stdout.
///
/// This is the main entry point — picks the right launcher based on
/// `runtime`, enforces the timeout, scrubs inherited env, and returns
/// the raw JSON value the script emitted.
pub async fn run_hook_json(
    hook_name: &str,
    script_path: &str,
    runtime: PluginRuntime,
    input: &serde_json::Value,
    config: &HookConfig,
) -> Result<serde_json::Value, PluginRuntimeError> {
    validate_path_traversal(script_path)?;
    if !Path::new(script_path).exists() {
        return Err(PluginRuntimeError::ScriptNotFound(script_path.to_string()));
    }

    // Wasm hooks run inline via wasmtime — bypass all subprocess machinery.
    if matches!(runtime, PluginRuntime::Wasm) {
        return run_wasm_hook(script_path, input, config).await;
    }

    // Serialize state-file access across concurrent hook calls for the same plugin.
    let _state_lock = if let Some(ref path) = config.state_file {
        Some(lock_state_file(path).await)
    } else {
        None
    };

    let input_line =
        serde_json::to_string(input).map_err(|e| PluginRuntimeError::Io(e.to_string()))?;
    let (base_launcher, base_args) = build_command(runtime.clone(), script_path)?;

    // On Linux, attempt true network namespace isolation via `unshare --net`.
    // On other platforms, proxy-blocking env vars (set below) are the only mechanism.
    // Additionally, when allow_filesystem=false on Linux, also attempt `unshare --mount`
    // for mount namespace isolation (best-effort; falls back if unshare unavailable).
    let (launcher, args) = sandboxed_launcher(base_launcher, base_args, config);

    let agent_id = input.get("agent_id").and_then(|v| v.as_str()).unwrap_or("");
    let message = input.get("message").and_then(|v| v.as_str()).unwrap_or("");

    debug!(
        "Running {} hook: launcher={} args={:?}",
        runtime.label(),
        launcher,
        args
    );

    let mut cmd = Command::new(&launcher);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // SECURITY: Wipe inherited environment, then re-add only a safe baseline.
    // Matches the hardening in python_runtime so V / Node / Go plugins don't
    // accidentally get host credentials.
    cmd.env_clear();
    cmd.env("LIBREFANG_AGENT_ID", agent_id);
    cmd.env("LIBREFANG_MESSAGE", message);
    cmd.env("LIBREFANG_RUNTIME", runtime.label().as_ref());
    if let Ok(path) = std::env::var("PATH") {
        cmd.env("PATH", path);
    }
    if let Ok(home) = std::env::var("HOME") {
        cmd.env("HOME", home);
    }
    #[cfg(windows)]
    {
        for var in &[
            "USERPROFILE",
            "SYSTEMROOT",
            "APPDATA",
            "LOCALAPPDATA",
            "COMSPEC",
        ] {
            if let Ok(val) = std::env::var(var) {
                cmd.env(var, val);
            }
        }
    }
    // Runtime-specific passthrough (venv vars for Python, module cache
    // paths for Go/V, etc.). Table-driven so adding a new runtime is a
    // one-line append.
    for var in runtime_passthrough_vars(runtime) {
        if let Ok(val) = std::env::var(var) {
            cmd.env(var, val);
        }
    }
    // Caller-allowed passthrough — filtered exactly as the persistent path (`hook_baseline_env`) filters it, so a manifest cannot smuggle a reserved secret in through whichever of the two spawn paths is less guarded.
    for var in &config.allowed_env_vars {
        if crate::subprocess_sandbox::is_blocked_env_var(var) {
            warn!(var = %var, "refusing to pass reserved/secret env var to hook");
            continue;
        }
        if let Ok(val) = std::env::var(var) {
            cmd.env(var, val);
        }
    }
    // Plugin-declared env vars from [env] in plugin.toml.
    // Values of the form `${VAR_NAME}` are expanded from the daemon's env by `expand_env_value`, which both spawn paths share so their filtering cannot drift.
    for (key, val) in &config.plugin_env {
        cmd.env(key, expand_env_value(val));
    }

    // Sandbox env (proxy blocking, read-only FS markers, scoped HOME / TMPDIR, memory hint, shared state path), Landlock and seccomp.
    // Shared with the persistent pool through `apply_hook_sandbox` so the two spawn paths cannot drift.
    let _hook_tmpdir = apply_hook_sandbox(&mut cmd, config);

    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            PluginRuntimeError::LauncherNotFound {
                launcher: launcher.clone(),
                reason: e.to_string(),
            }
        } else {
            PluginRuntimeError::SpawnFailed(e.to_string())
        }
    })?;

    // Write JSON payload + newline, then close stdin.
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input_line.as_bytes())
            .await
            .map_err(|e| PluginRuntimeError::Io(e.to_string()))?;
        stdin
            .write_all(b"\n")
            .await
            .map_err(|e| PluginRuntimeError::Io(e.to_string()))?;
        drop(stdin);
    }

    let effective_timeout = config.timeout_for(hook_name);
    // Capture PID before moving `child` into the async block so we can read
    // peak RSS from /proc/{pid}/status just before wait() reaps the process.
    let child_pid = child.id();
    // #3534: streaming per-stream cap. Without this, a malicious plugin can
    // push GiB of stdout into the daemon's RAM before the post-exit 4 MiB
    // check fires. Mirrors the host_shell_exec pattern from #3529.
    const HOOK_STREAM_BYTE_CAP: usize = 1024 * 1024;
    let result = tokio::time::timeout(Duration::from_secs(effective_timeout), async {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PluginRuntimeError::Io("stdout not captured".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| PluginRuntimeError::Io("stderr not captured".to_string()))?;

        let mut stdout_reader = BufReader::new(stdout);
        let mut stderr_reader = BufReader::new(stderr);

        // Read stdout and stderr concurrently with a single select! loop so
        // that hitting the cap on one stream lets us break out *immediately*
        // and kill the child — otherwise the other stream's reader keeps
        // waiting for EOF that never arrives because the child is still
        // blocked writing to the now-undrained pipe (deadlock until the outer
        // timeout fires). Mirrors the #3529 host_shell_exec pattern.
        let mut stdout_lines: Vec<String> = Vec::new();
        let mut stdout_total: usize = 0;
        let mut stderr_text = String::new();
        let mut stderr_total: usize = 0;
        let mut stdout_done = false;
        let mut stderr_done = false;
        let mut overflowed = false;
        // Raw chunk reads, not `read_line`: `read_line` is not cancel safe, so whenever the other `select!` branch won, the half-read line held inside the dropped future was lost and the stdout JSON came back truncated.
        // It also failed with InvalidData on a non-UTF-8 line, which stopped draining that pipe and stalled the child until the hook timeout.
        // `read` into a caller-owned buffer loses nothing on cancellation, lines are split here and decoded lossily, and the byte cap now counts every byte read, so a stream without newlines cannot grow unbounded either.
        let mut out_chunk = vec![0u8; 8192];
        let mut err_chunk = vec![0u8; 8192];
        let mut out_pending: Vec<u8> = Vec::new();
        let mut err_pending: Vec<u8> = Vec::new();
        while !(stdout_done && stderr_done) {
            let (is_stdout, res) = tokio::select! {
                res = stdout_reader.read(&mut out_chunk), if !stdout_done => (true, res),
                res = stderr_reader.read(&mut err_chunk), if !stderr_done => (false, res),
            };
            let (chunk, pending, total, done) = if is_stdout {
                (
                    &out_chunk,
                    &mut out_pending,
                    &mut stdout_total,
                    &mut stdout_done,
                )
            } else {
                (
                    &err_chunk,
                    &mut err_pending,
                    &mut stderr_total,
                    &mut stderr_done,
                )
            };
            let lines = match res {
                Ok(0) => {
                    *done = true;
                    // An unterminated final line still counts as a line.
                    take_hook_output_lines(pending, true)
                }
                Ok(n) => {
                    *total = total.saturating_add(n);
                    if *total > HOOK_STREAM_BYTE_CAP {
                        overflowed = true;
                        break;
                    }
                    pending.extend_from_slice(&chunk[..n]);
                    take_hook_output_lines(pending, false)
                }
                Err(e) => {
                    warn!(
                        "hook {} read error: {e}",
                        if is_stdout { "stdout" } else { "stderr" }
                    );
                    *done = true;
                    Vec::new()
                }
            };
            for line in lines {
                if is_stdout {
                    stdout_lines.push(line.trim_end().to_string());
                    continue;
                }
                // Stream each non-empty line to tracing as it arrives so
                // operators can monitor long-running hooks live (#3256).
                // The full line stays in `stderr_text` either way — the
                // post-exit `debug!` summary below is independent.
                if let Some(trimmed) = trim_for_log(&line) {
                    tracing::info!(
                        target: PLUGIN_STDERR_TARGET,
                        hook = %hook_name,
                        script = %script_path,
                        "{trimmed}"
                    );
                }
                stderr_text.push_str(&line);
            }
        }

        // A stream blew the cap → kill the child and bail. We must do this
        // before any further reads or wait() so the still-writing child
        // stops immediately rather than after the hook timeout.
        if overflowed {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(PluginRuntimeError::InvalidOutput(format!(
                "Hook output exceeded {} bytes per stream; child killed",
                HOOK_STREAM_BYTE_CAP
            )));
        }

        // Read peak RSS before wait() reaps the process and removes /proc/{pid}.
        if let Some(pid) = child_pid {
            if let Some(rss_kb) = read_proc_rss_kb(pid) {
                debug!(script = script_path, rss_kb, "hook process peak RSS");
            }
        }

        let status = child
            .wait()
            .await
            .map_err(|e| PluginRuntimeError::Io(e.to_string()))?;

        Ok::<(Vec<String>, String, std::process::ExitStatus), PluginRuntimeError>((
            stdout_lines,
            stderr_text,
            status,
        ))
    })
    .await;

    let out = match result {
        Ok(Ok((stdout_lines, stderr_text, status))) => {
            if !status.success() {
                let label = classify_exit_status(&status);
                Err(PluginRuntimeError::ScriptError {
                    code: status.code(),
                    stderr: format!("{label}\nstderr: {}", stderr_text.trim()),
                })
            } else {
                if !stderr_text.trim().is_empty() {
                    debug!("hook stderr: {}", stderr_text.trim());
                }
                // Guard against misbehaving scripts that emit enormous outputs.
                const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024; // 4 MiB
                let total_output_bytes: usize = stdout_lines.iter().map(|l| l.len()).sum();
                if total_output_bytes > MAX_OUTPUT_BYTES {
                    return Err(PluginRuntimeError::InvalidOutput(format!(
                        "Hook output exceeds maximum size ({} bytes > {} bytes limit). \
                         Truncate your hook's JSON response.",
                        total_output_bytes, MAX_OUTPUT_BYTES
                    )));
                }
                parse_output(&stdout_lines)
            }
        }
        Ok(Err(e)) => Err(e),
        Err(_) => {
            let _ = child.kill().await;
            Err(PluginRuntimeError::Timeout(effective_timeout))
        }
    };

    // The per-call tmpdir created for filesystem isolation is removed when `_hook_tmpdir` drops, on every return path.
    out
}

/// Scan stdout lines in reverse, returning the last one that parses as JSON.
/// Falls back to wrapping the whole output in `{"text": "..."}` when nothing
/// looks like JSON — matches the behaviour of the Python hook dispatcher so
/// ad-hoc `println!("hello")` scripts still work.
fn parse_output(lines: &[String]) -> Result<serde_json::Value, PluginRuntimeError> {
    for line in lines.iter().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
            return Ok(v);
        }
    }
    let joined = lines.join("\n");
    if joined.trim().is_empty() {
        return Err(PluginRuntimeError::EmptyOutput);
    }
    Ok(serde_json::json!({ "text": joined }))
}

/// Execute a Wasm hook module inline via the in-process [`WasmSandbox`].
///
/// Pure-compute: the hook runs with `kernel = None` and **no granted
/// capabilities**, so every kernel- or resource-bearing host call
/// (`agent_send`, `agent_spawn`, `fs_*`, `net_fetch`, `shell_exec`, …) is
/// denied at the sandbox boundary rather than executing — a lifecycle hook
/// has no kernel context and no filesystem/network grant. Capability grants
/// for hooks are not wired through any manifest field today; declaring them is
/// a follow-up (the hook manifest type carries no `capabilities` key). Until
/// then a WASM hook can only compute over its JSON input.
///
/// The guest ABI is the sandbox's `host_call` surface (`memory` / `alloc` /
/// `execute`), not WASI: the hook input JSON is handed to the guest directly
/// and its JSON return value becomes the hook result. The protocol stays bare
/// JSON in / bare JSON out, matching the subprocess hooks.
///
/// **Determinism caveat:** the sandbox keeps `time_now` always-allowed (it is
/// a pure-host call with no capability gate — see `host_functions::dispatch`),
/// so a hook that calls `host_call("time_now")` observes the host wall clock.
/// "Pure-compute" here means *no kernel/resource side effects*, not strict
/// bit-for-bit determinism: a hook whose output feeds an LLM prompt and which
/// reads the clock is not guaranteed reproducible across runs. Gating the
/// clock off would require threading a per-execution flag through the shared
/// `SandboxConfig` / `GuestState` / `dispatch` path used by skills too, so it
/// is intentionally left to a follow-up that touches the sandbox surface.
pub async fn run_wasm_hook(
    wasm_path: &str,
    input: &serde_json::Value,
    config: &HookConfig,
) -> Result<serde_json::Value, PluginRuntimeError> {
    use crate::sandbox::{SandboxConfig, WasmSandbox};

    // The module path comes from operator-controlled hook config (the same
    // trust level as a subprocess hook's `command`), so it is read directly —
    // no skill-style relative-entry containment guard applies here.
    let wasm_bytes = tokio::fs::read(wasm_path).await.map_err(|e| {
        PluginRuntimeError::SpawnFailed(format!("WASM hook module not readable ({wasm_path}): {e}"))
    })?;

    // Hook protocol is bare JSON in / bare JSON out — the guest receives the
    // hook input directly, unlike the skill envelope `{tool, input, config}`.
    let payload = input.clone();

    // Pure-compute execution: `kernel = None` and an empty capability set, so
    // the deny-by-default sandbox refuses every kernel/resource host call.
    //
    // `HookConfig::default().timeout_secs` is 30, so the `!= 0` guard below
    // normally forwards that 30s budget; the `None` (→ sandbox default) branch
    // only triggers when a caller has *explicitly* set `timeout_secs = 0`,
    // which we treat as "unset" rather than a 0s instant timeout.
    let sandbox_config = SandboxConfig {
        timeout_secs: (config.timeout_secs != 0).then_some(config.timeout_secs),
        capabilities: Vec::new(),
        ..Default::default()
    };

    let result = WasmSandbox
        .execute(&wasm_bytes, payload, sandbox_config, None, "wasm-hook")
        .await
        .map_err(|e| PluginRuntimeError::SpawnFailed(format!("WASM hook execution failed: {e}")))?;

    Ok(result.output)
}

/// Generate a short random hex string suitable for unique temp directory names.
///
/// Uses the current time (nanoseconds) XOR'd with a monotonic counter as entropy —
/// collision-resistant enough for per-call tmpdir naming without pulling in a UUID crate.
fn uuid_v4_hex() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0) as u64;
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mixed = nanos ^ (seq.wrapping_mul(0x9e3779b97f4a7c15));
    format!("{mixed:016x}")
}

/// Expand a plugin env value: `${VAR_NAME}` → parent env lookup, otherwise literal.
///
/// An unset `${VAR_NAME}` expands to the empty string and logs a `warn`, which is the contract `docs/src/app/agent/plugins/page.mdx` states for the `[env]` table; expanding silently left the operator with a hook that read `""` from a variable they believed they had exported.
///
/// A `${VAR_NAME}` reference naming one of the daemon's own reserved secrets ([`crate::subprocess_sandbox::is_reserved_env_var`] — `LIBREFANG_VAULT_KEY`, `ANTHROPIC_API_KEY`, …) expands to the empty string instead of the secret.
/// Those names may never reach a child process "no matter who asks", and a plugin's `[env]` table is written by whoever shipped the plugin, so `X = "${LIBREFANG_VAULT_KEY}"` would otherwise hand the vault master key — which is deliberately never written to disk — to the plugin's own hook script after `env_clear()` was called to prevent exactly that.
/// The broader `is_blocked_env_var` heuristic is deliberately NOT used here: it rejects any name ending in `KEY` / `TOKEN` / `SECRET` and would break the documented `QDRANT_API_KEY = "${QDRANT_API_KEY}"` form, which is the whole point of the `[env]` table (#6458 draws the same line for operator-declared names).
fn expand_env_value(val: &str) -> String {
    if let Some(inner) = val.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        if crate::subprocess_sandbox::is_reserved_env_var(inner) {
            warn!(
                var = %inner,
                "plugin [env] references a reserved daemon secret — expanding to empty"
            );
            return String::new();
        }
        match std::env::var(inner) {
            Ok(resolved) => resolved,
            Err(_) => {
                warn!(
                    var = %inner,
                    "plugin [env] references an unset daemon variable — expanding to empty"
                );
                String::new()
            }
        }
    } else {
        val.to_string()
    }
}

/// Build the safe baseline environment for a hook subprocess.
///
/// SECURITY: the daemon's environment is NOT inherited wholesale — only the same allowlist the non-persistent path (`run_hook_json`) uses: `PATH` / `HOME` (+ the Windows-safe vars), `LIBREFANG_RUNTIME`, the runtime passthrough vars, the caller's `allowed_env_vars` minus any reserved secret (via [`crate::subprocess_sandbox::is_blocked_env_var`]), and `plugin_env` expanded through [`expand_env_value`], which refuses to resolve a `${VAR}` reference to a reserved daemon secret.
/// Returning the `(key, value)` pairs (rather than mutating a `Command`) keeps it unit-testable without spawning a subprocess.
fn hook_baseline_env(runtime: &PluginRuntime, config: &HookConfig) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    if let Ok(path) = std::env::var("PATH") {
        env.push(("PATH".to_string(), path));
    }
    if let Ok(home) = std::env::var("HOME") {
        env.push(("HOME".to_string(), home));
    }
    env.push((
        "LIBREFANG_RUNTIME".to_string(),
        runtime.label().into_owned(),
    ));
    #[cfg(windows)]
    for var in &[
        "USERPROFILE",
        "SYSTEMROOT",
        "APPDATA",
        "LOCALAPPDATA",
        "COMSPEC",
    ] {
        if let Ok(val) = std::env::var(var) {
            env.push((var.to_string(), val));
        }
    }
    for var in runtime_passthrough_vars(runtime.clone()) {
        if let Ok(val) = std::env::var(var) {
            env.push((var.to_string(), val));
        }
    }
    // Caller-allowed passthrough — filtered so a malicious plugin manifest
    // cannot smuggle a reserved secret (`LIBREFANG_VAULT_KEY`,
    // `ANTHROPIC_API_KEY`, …) back in via its `allowed_env_vars` list.
    for var in &config.allowed_env_vars {
        if crate::subprocess_sandbox::is_blocked_env_var(var) {
            warn!(var = %var, "refusing to pass reserved/secret env var to persistent hook");
            continue;
        }
        if let Ok(val) = std::env::var(var) {
            env.push((var.clone(), val));
        }
    }
    for (k, v) in &config.plugin_env {
        env.push((k.clone(), expand_env_value(v)));
    }
    env
}

/// A single persistent hook subprocess with its I/O handles.
struct PersistentProcess {
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    /// Kept alive so `kill_on_drop` fires when this struct is dropped.
    /// Also used by `health_check` to probe liveness via `try_wait`.
    child: tokio::process::Child,
    /// Scoped TMPDIR of a filesystem-sandboxed process; lives as long as the process.
    _tmpdir: Option<HookTmpDir>,
    /// Sandbox settings the process was spawned with.
    sandbox: SpawnSandbox,
}

/// The spawn-time sandbox settings of a persistent process.
///
/// They are fixed for the life of the process, so a call whose config differs (a pre-warmed process spawned with defaults, or a bootstrap override flipping `allow_network`) needs a fresh process instead of reusing one confined differently.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SpawnSandbox {
    allow_network: bool,
    allow_filesystem: bool,
    working_dir: Option<PathBuf>,
    max_memory_mb: Option<u64>,
}

impl SpawnSandbox {
    fn of(config: &HookConfig) -> Self {
        Self {
            allow_network: config.allow_network,
            allow_filesystem: config.allow_filesystem,
            working_dir: config.working_dir.clone(),
            max_memory_mb: config.max_memory_mb,
        }
    }
}

/// Why a persistent hook call failed, which decides whether replaying the request is safe.
enum PersistentCallError {
    /// The process died instead of answering: the stdin write failed, or stdout hit EOF with no reply.
    /// A failed write means the request never reached a live process, so replaying it cannot duplicate work.
    /// EOF after a successful write is replayed too, deliberately: the process may have read the request and acted on part of it before crashing, but a crash (OOM kill, SIGSYS, panic) is the case a restart exists to recover from, so it is retried once on a fresh process at the cost of possibly repeating a side effect the crashed process had started.
    ProcessGone(PluginRuntimeError),
    /// The process may have received and acted on the request (timeout, invalid or oversized output, read error); replaying could run side effects twice.
    MaybeDelivered(PluginRuntimeError),
}

impl PersistentCallError {
    fn into_inner(self) -> PluginRuntimeError {
        match self {
            Self::ProcessGone(e) | Self::MaybeDelivered(e) => e,
        }
    }
}

/// Pool key for a persistent hook process.
///
/// The shared state path is per agent (`agent_scoped_state_path`) and reaches the script as the spawn-time `LIBREFANG_STATE_FILE` env var, so a process is only reusable for calls with the same state file.
/// The two parts are joined with NUL, which cannot occur in a path.
fn pool_key(script_path: &str, state_file: Option<&Path>) -> String {
    match state_file {
        Some(state) => format!("{script_path}\0{}", state.to_string_lossy()),
        None => script_path.to_string(),
    }
}

/// Script path part of a [`pool_key`].
fn pool_key_script(key: &str) -> &str {
    key.split('\0').next().unwrap_or(key)
}

type HookProcessSlot = std::sync::Arc<tokio::sync::Mutex<Option<PersistentProcess>>>;
type HookProcessMap = std::collections::HashMap<String, HookProcessSlot>;

/// Pool of persistent hook subprocesses, keyed by script path (and shared state file, see [`pool_key`]).
///
/// Each entry is `Arc<tokio::sync::Mutex<Option<PersistentProcess>>>` — `None` means
/// the process crashed and needs restarting. The outer `std::sync::Mutex` lets
/// the pool be shared across async tasks while providing exclusive access
/// during a hook call (hooks are not reentrant by design).
#[derive(Default)]
pub struct HookProcessPool {
    procs: std::sync::Mutex<HookProcessMap>,
}

impl HookProcessPool {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_processes(&self) -> std::sync::MutexGuard<'_, HookProcessMap> {
        match self.procs.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!(
                    "persistent plugin process registry poisoned; preserving slots and recovering"
                );
                self.procs.clear_poison();
                poisoned.into_inner()
            }
        }
    }

    /// Call a hook via a persistent subprocess.
    ///
    /// Starts the process on first call, restarts automatically after crash.
    /// For `Wasm` hooks the persistent pool is bypassed entirely — each call
    /// goes directly to [`run_wasm_hook`] which executes inline via wasmtime.
    pub async fn call(
        &self,
        script_path: &str,
        runtime: PluginRuntime,
        input: &serde_json::Value,
        config: &HookConfig,
    ) -> Result<serde_json::Value, PluginRuntimeError> {
        // Wasm hooks are stateless inline executions — no persistent subprocess.
        if matches!(runtime, PluginRuntime::Wasm) {
            return run_wasm_hook(script_path, input, config).await;
        }

        // Bound each call's write + read. `timeout_secs` defaults to 30; guard
        // an explicit 0 so it doesn't degenerate into an instant timeout.
        let timeout = Duration::from_secs(if config.timeout_secs == 0 {
            30
        } else {
            config.timeout_secs
        });

        let slot = {
            let mut map = self.lock_processes();
            map.entry(pool_key(script_path, config.state_file.as_deref()))
                .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(None)))
                .clone()
        };

        let mut guard = slot.lock().await;

        // Hold the per-file advisory lock for the duration of the subprocess call
        // to prevent concurrent hook scripts from racing on the shared state file.
        let _state_lock = if let Some(ref path) = config.state_file {
            Some(lock_state_file(path).await)
        } else {
            None
        };

        // A process that exited while idle is replaced before the request is sent.
        if let Some(ref mut proc) = *guard {
            if let Ok(Some(status)) = proc.child.try_wait() {
                warn!(
                    script = script_path,
                    "Persistent hook process exited while idle ({}); restarting",
                    classify_exit_status(&status)
                );
                *guard = None;
            }
        }
        if guard
            .as_ref()
            .is_some_and(|proc| proc.sandbox != SpawnSandbox::of(config))
        {
            debug!(
                script = script_path,
                "Persistent hook process was spawned with different sandbox settings; restarting"
            );
            *guard = None;
        }

        // Ensure process is running.
        if guard.is_none() {
            *guard = Some(Self::spawn(script_path, runtime.clone(), config).await?);
        }

        match Self::do_call(guard.as_mut().unwrap(), input, timeout).await {
            Ok(value) => Ok(value),
            Err(PersistentCallError::ProcessGone(e)) => {
                // The process died instead of answering; restart it and replay the request once (see `ProcessGone` for why EOF after a delivered write is replayed too).
                let exit_label = match guard.as_mut().map(|proc| proc.child.try_wait()) {
                    Some(Ok(Some(status))) => format!(
                        "Persistent hook process exited unexpectedly: {}",
                        classify_exit_status(&status)
                    ),
                    _ => "Persistent hook process crashed; restarting".to_string(),
                };
                warn!(script = script_path, error = %e, "{}", exit_label);
                // Evict before spawn so that a subsequent call never sees a dead process even if the spawn below fails (returns Err and drops the guard).
                *guard = None;
                *guard = Some(Self::spawn(script_path, runtime, config).await?);
                let retried = Self::do_call(guard.as_mut().unwrap(), input, timeout).await;
                if retried.is_err() {
                    *guard = None;
                }
                retried.map_err(PersistentCallError::into_inner)
            }
            Err(PersistentCallError::MaybeDelivered(e)) => {
                // The process may already have acted on the request: replaying it could duplicate side effects, and a timed-out or garbled process may be out of step with the request/response framing.
                // Discard it so the next call starts fresh, and surface the error once.
                warn!(
                    script = script_path,
                    error = %e,
                    "Persistent hook call failed; discarding the process without replaying the request"
                );
                *guard = None;
                Err(e)
            }
        }
    }

    async fn spawn(
        script_path: &str,
        runtime: PluginRuntime,
        config: &HookConfig,
    ) -> Result<PersistentProcess, PluginRuntimeError> {
        validate_path_traversal(script_path)?;
        let (base_launcher, base_args) = build_command(runtime.clone(), script_path)?;
        let (launcher, args) = sandboxed_launcher(base_launcher, base_args, config);
        let mut cmd = tokio::process::Command::new(&launcher);
        cmd.args(&args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);

        // SECURITY: wipe the inherited environment, then re-add only the safe baseline (see `hook_baseline_env`).
        // The previous `for (k, v) in std::env::vars()` re-added the daemon's ENTIRE environment — including `LIBREFANG_VAULT_KEY` and provider API keys — to every persistent hook subprocess, so a plugin that merely set `[hooks] persistent_subprocess = true` inherited all host credentials while the default (non-persistent) path allowlists only PATH / HOME / runtime vars.
        // Per-call `LIBREFANG_AGENT_ID` / `LIBREFANG_MESSAGE` travel over the JSON-lines stdin protocol, so they are not needed in the environment here.
        cmd.env_clear();
        for (k, v) in hook_baseline_env(&runtime, config) {
            cmd.env(k, v);
        }
        // Same confinement as the one-shot path (`unshare` wrapping above, then env, Landlock, seccomp, working dir and state file here); before this, `persistent_subprocess = true` silently ran the hook with the real network namespace, real HOME and unrestricted writes.
        let tmpdir = apply_hook_sandbox(&mut cmd, config);

        let mut child = cmd
            .spawn()
            .map_err(|e| PluginRuntimeError::Io(e.to_string()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| PluginRuntimeError::Io("no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PluginRuntimeError::Io("no stdout".into()))?;

        Ok(PersistentProcess {
            stdin,
            stdout: BufReader::new(stdout),
            child,
            _tmpdir: tmpdir,
            sandbox: SpawnSandbox::of(config),
        })
    }

    async fn do_call(
        proc: &mut PersistentProcess,
        input: &serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, PersistentCallError> {
        use PersistentCallError::{MaybeDelivered, ProcessGone};
        // 4 MiB cap, enforced *during* the read (the shared transport caps as it
        // accumulates) rather than after — a hook streaming without a newline
        // can't grow memory without bound.
        const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

        let mut line = serde_json::to_string(input)
            .map_err(|e| MaybeDelivered(PluginRuntimeError::Io(e.to_string())))?;
        line.push('\n');

        // The persistent pool previously enforced no timeout on either the
        // write or the read; a hook that stopped reading its stdin or never
        // replied would wedge the call forever. Both are now bounded by
        // `timeout`.
        //
        // Review-followup C: write and read share a single deadline so the
        // configured `timeout` is the *total* wall-clock budget, not
        // 2× as it would be if we passed `timeout` to each stage
        // independently. A slow write that consumes 25/30s leaves only
        // 5s for the reply — exactly what an operator who configured
        // "30s per call" expects. The split-timeout interpretation
        // (the prior commit's version) made the configured value an
        // odd half-budget instead.
        let deadline = tokio::time::Instant::now() + timeout;

        let write_budget = deadline.saturating_duration_since(tokio::time::Instant::now());
        if write_budget.is_zero() {
            return Err(MaybeDelivered(PluginRuntimeError::Io(format!(
                "persistent hook timed out after {}s (no budget left before write)",
                timeout.as_secs()
            ))));
        }
        // A write that cannot complete means the process is gone or no longer reading its stdin; either way it has not consumed this request.
        librefang_subprocess::write_line_timeout(&mut proc.stdin, line.as_bytes(), write_budget)
            .await
            .map_err(|e| ProcessGone(PluginRuntimeError::Io(format!("write stdin: {e}"))))?;

        let read_budget = deadline.saturating_duration_since(tokio::time::Instant::now());
        if read_budget.is_zero() {
            return Err(MaybeDelivered(PluginRuntimeError::Io(format!(
                "persistent hook timed out after {}s (no budget left before read)",
                timeout.as_secs()
            ))));
        }
        let mut buf = Vec::new();
        let response = match tokio::time::timeout(
            read_budget,
            librefang_subprocess::read_capped_line(&mut proc.stdout, &mut buf, MAX_OUTPUT_BYTES),
        )
        .await
        {
            Ok(Ok(librefang_subprocess::Line::Data(s))) => s,
            Ok(Ok(librefang_subprocess::Line::Eof)) => {
                // EOF with no reply: the process died (crash, OOM kill, SIGSYS) rather than answering.
                return Err(ProcessGone(PluginRuntimeError::Io(
                    "persistent process closed stdout".into(),
                )));
            }
            Ok(Ok(librefang_subprocess::Line::TooLong)) => {
                return Err(MaybeDelivered(PluginRuntimeError::InvalidOutput(format!(
                    "Hook output exceeds maximum size ({MAX_OUTPUT_BYTES} bytes limit). \
                     Truncate your hook's JSON response."
                ))));
            }
            Ok(Err(e)) => {
                return Err(MaybeDelivered(PluginRuntimeError::Io(format!(
                    "read stdout: {e}"
                ))))
            }
            Err(_) => {
                return Err(MaybeDelivered(PluginRuntimeError::Io(format!(
                    "persistent hook timed out after {}s",
                    timeout.as_secs()
                ))));
            }
        };

        // The persistent process is still running, so /proc/{pid}/status is valid.
        if let Some(pid) = proc.child.id() {
            if let Some(rss_kb) = read_proc_rss_kb(pid) {
                debug!(rss_kb, "persistent hook process current RSS");
            }
        }

        serde_json::from_str(response.trim()).map_err(|e| {
            MaybeDelivered(PluginRuntimeError::InvalidOutput(format!(
                "JSON parse: {e}"
            )))
        })
    }

    /// Check which persistent subprocesses are still alive.
    ///
    /// For each slot in the pool:
    /// - If the slot mutex is locked (process is in use), the process is assumed alive.
    /// - If the slot mutex can be acquired and `child.try_wait()` returns `Ok(None)`,
    ///   the process is still running — add to the alive list.
    /// - If `try_wait` returns an exit status or an error, the slot is evicted
    ///   (set to `None`) so the next `call()` will restart it.
    ///
    /// Returns the sorted, de-duplicated script paths that have at least one alive process.
    pub async fn health_check(&self) -> Vec<String> {
        let mut alive = Vec::new();
        let entries: Vec<(
            String,
            std::sync::Arc<tokio::sync::Mutex<Option<PersistentProcess>>>,
        )> = {
            let procs = self.lock_processes();
            procs.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        for (key, slot_arc) in entries {
            match slot_arc.try_lock() {
                Ok(mut guard) => {
                    if let Some(ref mut proc) = *guard {
                        match proc.child.try_wait() {
                            Ok(None) => alive.push(pool_key_script(&key).to_string()), // still running
                            _ => {
                                // Exited or error — evict so next call restarts it.
                                *guard = None;
                            }
                        }
                    }
                    // If guard is None, slot is already evicted — not alive.
                }
                Err(_) => {
                    // Locked means in-use; assume alive.
                    alive.push(pool_key_script(&key).to_string());
                }
            }
        }
        // One script can own several slots (one per shared state file); report it once.
        alive.sort();
        alive.dedup();
        alive
    }

    /// Evict a specific subprocess by script path, forcing a fresh spawn on next call.
    ///
    /// If the slot is currently locked (a call is in progress), this is a no-op —
    /// the process will be restarted naturally when the call finishes and the next
    /// caller re-enters `call()`.
    pub async fn evict(&self, script_path: &str) {
        // Every slot of the script, whatever shared state file it was spawned for.
        let slots: Vec<HookProcessSlot> = {
            let guard = self.lock_processes();
            guard
                .iter()
                .filter(|(key, _)| pool_key_script(key) == script_path)
                .map(|(_, slot)| slot.clone())
                .collect()
        };
        for arc in slots {
            // `try_lock` is intentional: if a call is in progress we don't
            // want to block waiting for it to finish.  The next completed call
            // will see the process is dead and restart it anyway.
            if let Ok(mut guard) = arc.try_lock() {
                *guard = None;
            }
        }
    }

    /// Evict all subprocesses in the pool, forcing fresh spawns on the next calls.
    pub async fn evict_all(&self) {
        let keys: Vec<String> = {
            let guard = self.lock_processes();
            let mut scripts: Vec<String> = guard
                .keys()
                .map(|key| pool_key_script(key).to_string())
                .collect();
            scripts.sort();
            scripts.dedup();
            scripts
        };
        for key in keys {
            self.evict(&key).await;
        }
    }

    /// Pre-warm a new hook process and, once ready, atomically replace the
    /// existing pool entry for `script_path`.
    ///
    /// This enables zero-downtime hot-reload: the old process continues to
    /// handle any in-flight request (it holds the slot lock) while the new
    /// process is being spawned outside the lock.  Once the new process is
    /// confirmed alive, we acquire the slot lock and swap it in, killing the
    /// old process first.
    ///
    /// `hook_name` is used only for log messages.
    /// Returns `1` on success (slot replaced), `0` on failure.
    pub async fn swap_prewarm(
        &self,
        hook_name: &str,
        script_path: &str,
        runtime: PluginRuntime,
        config: &HookConfig,
    ) -> usize {
        // Step 1: spawn the new process outside any lock so in-flight calls
        // on the old process are not blocked.
        let new_proc = match Self::spawn(script_path, runtime, config).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(
                    hook = hook_name,
                    "swap_prewarm: failed to spawn new process: {e}"
                );
                return 0;
            }
        };

        // Step 2: verify the new process is alive — child.id() returns Some
        // only while the process is still running.
        if new_proc.child.id().is_none() {
            tracing::warn!(
                hook = hook_name,
                "swap_prewarm: new process died immediately"
            );
            return 0;
        }

        // Step 3: atomically replace the pool entry.
        // Acquire (or create) the slot arc under the std::sync::Mutex, then
        // lock the inner tokio Mutex to swap the PersistentProcess.
        let slot_arc = {
            let mut procs = self.lock_processes();
            procs
                .entry(pool_key(script_path, config.state_file.as_deref()))
                .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(None)))
                .clone()
        };

        let mut guard = slot_arc.lock().await;
        // Kill the old process best-effort before replacing it.
        if let Some(ref mut old_proc) = *guard {
            let _ = old_proc.child.kill().await;
        }
        *guard = Some(new_proc);
        tracing::info!(
            hook = hook_name,
            script = script_path,
            "swap_prewarm: hot-reload complete, slot replaced"
        );
        1
    }

    /// Pre-warm a specific hook script by spawning its subprocess now.
    ///
    /// The process will be held in the pool and reused on the first `call()`.
    /// If a process for this script is already running, this is a no-op.
    /// Returns `Ok(())` if the process started successfully.
    pub async fn prewarm(
        &self,
        script_path: &str,
        runtime: PluginRuntime,
        plugin_env: &[(String, String)],
    ) -> Result<(), PluginRuntimeError> {
        // Use the same key as `call()` so the pre-warmed slot is found on first use.
        let key = script_path.to_string();
        let slot_arc = {
            let mut procs = self.lock_processes();
            procs
                .entry(key.clone())
                .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(None)))
                .clone()
        };
        let mut guard = slot_arc.lock().await;
        if guard.is_none() {
            let config = HookConfig {
                plugin_env: plugin_env.to_vec(),
                ..Default::default()
            };
            *guard = Some(Self::spawn(script_path, runtime, &config).await?);
            tracing::info!(script = script_path, "Pre-warmed hook subprocess");
        }
        Ok(())
    }
}

// SAFETY: HookProcessPool is Send+Sync because:
// - the outer Mutex<HashMap<...>> is std::sync::Mutex (Send+Sync)
// - the slot values are Arc<tokio::sync::Mutex<Option<PersistentProcess>>>
// - PersistentProcess holds ChildStdin/ChildStdout/Child which are Send
unsafe impl Send for HookProcessPool {}
unsafe impl Sync for HookProcessPool {}

#[cfg(test)]
mod tests;
