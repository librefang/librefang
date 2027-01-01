use super::*;

#[test]
fn state_file_lock_registry_preserves_entries_and_clears_poison() {
    let locks = StateFileLocks::default();
    let preserved = StateFileLock::default();
    let poison = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let mut map = locks.lock().unwrap();
                map.insert("preserved".to_string(), std::sync::Arc::clone(&preserved));
                panic!("poison plugin state-file lock registry");
            })
            .join()
    });

    assert!(poison.is_err());
    assert!(locks.is_poisoned());
    let mut recovered = lock_state_file_registry(&locks);
    assert!(std::sync::Arc::ptr_eq(&recovered["preserved"], &preserved));
    recovered.insert("new".to_string(), StateFileLock::default());
    drop(recovered);

    assert!(!locks.is_poisoned());
    assert_eq!(lock_state_file_registry(&locks).len(), 2);
}

#[tokio::test]
async fn process_pool_preserves_slots_and_clears_poison() {
    let pool = HookProcessPool::new();
    let preserved = HookProcessSlot::default();
    let poison = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let mut processes = pool.procs.lock().unwrap();
                processes.insert("preserved".to_string(), std::sync::Arc::clone(&preserved));
                panic!("poison persistent plugin process registry");
            })
            .join()
    });

    assert!(poison.is_err());
    assert!(pool.procs.is_poisoned());
    assert!(pool.health_check().await.is_empty());
    assert!(!pool.procs.is_poisoned());
    let processes = pool.lock_processes();
    assert!(std::sync::Arc::ptr_eq(&processes["preserved"], &preserved));
}

#[test]
fn version_args_are_runtime_specific() {
    // Go and Lua have their own conventions.
    assert_eq!(PluginRuntime::Go.version_args(), &["version"]);
    assert_eq!(PluginRuntime::Lua.version_args(), &["-v"]);
    // Everyone else uses --version.
    assert_eq!(PluginRuntime::Python.version_args(), &["--version"]);
    assert_eq!(PluginRuntime::Node.version_args(), &["--version"]);
    assert_eq!(PluginRuntime::Ruby.version_args(), &["--version"]);
}

/// Secure-by-default (#2): a `HookConfig` built without explicit overrides
/// must deny both network and filesystem. A plugin that needs either must
/// opt in. Regression guard against silently reverting to the old
/// allow-by-default sandbox-bypass posture.
#[test]
fn hook_config_default_denies_network_and_filesystem() {
    let c = HookConfig::default();
    assert!(
        !c.allow_network,
        "HookConfig::default() must deny network (secure-by-default)"
    );
    assert!(
        !c.allow_filesystem,
        "HookConfig::default() must deny filesystem (secure-by-default)"
    );
}

#[test]
fn plugin_stderr_target_is_stable() {
    // Operator log filters and journalctl pipelines key off this
    // string. Changing it is a breaking change — bump the docs and
    // CHANGELOG together if you ever do.
    assert_eq!(PLUGIN_STDERR_TARGET, "plugin_stderr");
}

#[test]
fn python_probe_skips_a_launcher_that_exits_unsuccessfully() {
    // An invalid test harness flag gives us a real nonzero exit on every OS.
    let harness = std::env::current_exe().unwrap();
    let status = check_runtime_status_with(PluginRuntime::Python, |name, args| {
        assert_eq!(args, ["--version"]);
        match name {
            "python3" => probe_launcher_version(harness.to_str().unwrap(), &["--invalid-probe"]),
            "python" => Some(Some("Python 3.12".to_string())),
            _ => panic!("unexpected launcher {name}"),
        }
    });
    assert!(status.available);
    assert_eq!(status.launcher.as_deref(), Some("python"));
    assert_eq!(status.version.as_deref(), Some("Python 3.12"));
}

#[test]
fn python_probe_supports_a_py_only_path() {
    let mut tried = Vec::new();
    let status = check_runtime_status_with(PluginRuntime::Python, |name, _| {
        tried.push(name.to_string());
        (name == "py").then(|| Some("Python 3.13".to_string()))
    });
    assert_eq!(tried, ["python3", "python", "py"]);
    assert!(status.available);
    assert_eq!(status.launcher.as_deref(), Some("py"));
    assert_eq!(status.version.as_deref(), Some("Python 3.13"));
}

#[test]
fn doctor_reports_python_as_available() {
    // Python is on every CI runner we target. A green doctor probe
    // verifies the full path: Command::spawn -> try_wait -> read pipes.
    let status = check_runtime_status(PluginRuntime::Python);
    assert_eq!(status.runtime, "python");
    assert!(
        status.available,
        "python probe failed: {status:?} (version_args mismatch?)"
    );
    assert!(status.launcher.is_some());
    assert!(status.version.is_some());
}

#[test]
fn doctor_reports_native_without_probing() {
    let status = check_runtime_status(PluginRuntime::Native);
    assert_eq!(status.runtime, "native");
    assert!(status.available, "native should always be available");
    assert!(status.launcher.is_none());
    assert!(status.version.is_none());
}

#[test]
fn doctor_flags_missing_launcher() {
    let status = check_runtime_status(PluginRuntime::V); // v is rarely installed
                                                         // We can't assert unavailable deterministically (V *might* be
                                                         // installed), so just check the response shape stays consistent.
    assert_eq!(status.runtime, "v");
    if !status.available {
        assert!(status.launcher.is_none());
        assert!(status.version.is_none());
        assert!(!status.install_hint.is_empty());
    }
}

#[test]
fn from_tag_defaults_to_python() {
    assert_eq!(PluginRuntime::from_tag(None), PluginRuntime::Python);
    assert_eq!(PluginRuntime::from_tag(Some("")), PluginRuntime::Python);
    assert_eq!(
        PluginRuntime::from_tag(Some("python")),
        PluginRuntime::Python
    );
    assert_eq!(PluginRuntime::from_tag(Some("py")), PluginRuntime::Python);
}

#[test]
fn from_tag_normalizes_case_and_aliases() {
    assert_eq!(PluginRuntime::from_tag(Some("V")), PluginRuntime::V);
    assert_eq!(PluginRuntime::from_tag(Some("VLang")), PluginRuntime::V);
    assert_eq!(PluginRuntime::from_tag(Some("Node")), PluginRuntime::Node);
    assert_eq!(PluginRuntime::from_tag(Some("JS")), PluginRuntime::Node);
    assert_eq!(PluginRuntime::from_tag(Some("golang")), PluginRuntime::Go);
    assert_eq!(
        PluginRuntime::from_tag(Some("binary")),
        PluginRuntime::Native
    );
}

#[test]
fn from_tag_unknown_falls_back_to_python() {
    assert_eq!(
        PluginRuntime::from_tag(Some("brainfuck")),
        PluginRuntime::Python
    );
}

#[test]
fn from_tag_new_runtimes() {
    assert_eq!(PluginRuntime::from_tag(Some("ruby")), PluginRuntime::Ruby);
    assert_eq!(PluginRuntime::from_tag(Some("rb")), PluginRuntime::Ruby);
    assert_eq!(PluginRuntime::from_tag(Some("bash")), PluginRuntime::Bash);
    assert_eq!(PluginRuntime::from_tag(Some("sh")), PluginRuntime::Bash);
    assert_eq!(PluginRuntime::from_tag(Some("bun")), PluginRuntime::Bun);
    assert_eq!(PluginRuntime::from_tag(Some("php")), PluginRuntime::Php);
    assert_eq!(PluginRuntime::from_tag(Some("lua")), PluginRuntime::Lua);
}

#[test]
fn from_tag_full_path_uses_custom_runtime() {
    assert_eq!(
        PluginRuntime::from_tag(Some("/opt/homebrew/bin/python3")),
        PluginRuntime::Custom("/opt/homebrew/bin/python3".to_string())
    );
    assert_eq!(
        PluginRuntime::from_tag(Some("C:\\Python313\\python.exe")),
        PluginRuntime::Custom("C:\\Python313\\python.exe".to_string())
    );
}

#[test]
fn parse_output_picks_last_json_line() {
    let lines = vec![
        "warming up...".to_string(),
        "{\"type\":\"ingest_result\",\"memories\":[]}".to_string(),
    ];
    let v = parse_output(&lines).unwrap();
    assert_eq!(v["type"], "ingest_result");
}

#[test]
fn parse_output_falls_back_to_text_wrapper() {
    let lines = vec!["just plain text".to_string()];
    let v = parse_output(&lines).unwrap();
    assert_eq!(v["text"], "just plain text");
}

#[test]
fn parse_output_empty_is_error() {
    assert!(matches!(
        parse_output(&[]),
        Err(PluginRuntimeError::EmptyOutput)
    ));
}

#[test]
fn validate_path_traversal_rejects_parent_dir() {
    assert!(validate_path_traversal("../etc/passwd").is_err());
    assert!(validate_path_traversal("hooks/../evil.sh").is_err());
    assert!(validate_path_traversal("hooks/ingest.py").is_ok());
}

#[test]
fn build_command_shapes() {
    let (l, a) = build_command(PluginRuntime::V, "hooks/ingest.v").unwrap();
    assert_eq!(l, "v");
    assert!(a.contains(&"run".to_string()));
    assert!(a.contains(&"hooks/ingest.v".to_string()));

    let (l, a) = build_command(PluginRuntime::Native, "hooks/ingest").unwrap();
    assert_eq!(l, "hooks/ingest");
    assert!(a.is_empty());

    let (l, a) = build_command(PluginRuntime::Go, "hooks/ingest.go").unwrap();
    assert_eq!(l, "go");
    assert_eq!(a, vec!["run".to_string(), "hooks/ingest.go".to_string()]);

    let (l, a) = build_command(PluginRuntime::Deno, "hooks/ingest.ts").unwrap();
    assert_eq!(l, "deno");
    assert!(a.contains(&"--allow-read".to_string()));

    let (l, a) = build_command(
        PluginRuntime::Custom("/opt/homebrew/bin/python3".to_string()),
        "hooks/ingest.py",
    )
    .unwrap();
    assert_eq!(l, "/opt/homebrew/bin/python3");
    assert_eq!(a, vec!["hooks/ingest.py".to_string()]);
}

/// End-to-end: scaffold a sh-based native hook, run it, check JSON round-trip.
/// Uses `sh` so it works without V/Go/Node installed. Skipped on Windows
/// (no /bin/sh by default).
#[cfg(unix)]
#[tokio::test]
async fn native_runtime_round_trip() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let hook = tmp.path().join("echo_hook");
    std::fs::write(
        &hook,
        "#!/bin/sh\nread _input\nprintf '{\"type\":\"ingest_result\",\"memories\":[]}\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    let input = serde_json::json!({
        "type": "ingest",
        "agent_id": "agent-42",
        "message": "hello",
    });
    let out = run_hook_json(
        "ingest",
        hook.to_str().unwrap(),
        PluginRuntime::Native,
        &input,
        // This test pins the spawn / JSON round-trip path with the sandbox
        // explicitly opened. The locked-down (deny-by-default) path is
        // covered separately by `locked_down_default_hook_completes_round_trip`.
        &HookConfig {
            allow_network: true,
            allow_filesystem: true,
            ..Default::default()
        },
    )
    .await
    .expect("native hook ran");
    assert_eq!(out["type"], "ingest_result");
    assert!(out["memories"].is_array());
}

/// Secure-by-default end-to-end (#2): a hook run under the *default* config
/// — deny network, deny filesystem, with `seccomp-sandbox` now in the
/// default feature set — must still complete a normal JSON round-trip.
/// On Linux the child runs behind the unconditional seccomp `KillProcess`
/// allowlist; this is the regression guard for the allowlist being complete
/// enough to launch a plain `/bin/sh` interpreter. A too-narrow allowlist
/// SIGSYS-kills the child before it reads stdin, surfacing as "Broken pipe"
/// (the failure mode that originally blocked enabling seccomp by default).
#[cfg(unix)]
#[tokio::test]
async fn locked_down_default_hook_completes_round_trip() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let hook = tmp.path().join("locked_hook");
    std::fs::write(
        &hook,
        "#!/bin/sh\nread _input\nprintf '{\"type\":\"ingest_result\",\"memories\":[]}\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    let input = serde_json::json!({
        "type": "ingest",
        "agent_id": "agent-7",
        "message": "locked down",
    });
    // `HookConfig::default()` is now deny-network + deny-filesystem. With the
    // default feature set, the seccomp filter is applied unconditionally on
    // Linux — the round trip must still succeed.
    let out = run_hook_json(
        "ingest",
        hook.to_str().unwrap(),
        PluginRuntime::Native,
        &input,
        &HookConfig::default(),
    )
    .await
    .expect("locked-down hook ran under default sandbox");
    assert_eq!(out["type"], "ingest_result");
    assert!(out["memories"].is_array());
}

/// Python runtime goes through the same unified spawn path as V/Go/Node —
/// proves there's no special-case shim anymore.
#[cfg(unix)]
#[tokio::test]
async fn python_runtime_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = tmp.path().join("ingest.py");
    std::fs::write(
        &hook,
        "import json, sys\n\
         req = json.loads(sys.stdin.read())\n\
         print(json.dumps({\"type\": \"ingest_result\", \"echo\": req[\"message\"]}))\n",
    )
    .unwrap();

    // Skip test if no python interpreter is on PATH (CI can vary).
    if !check_runtime_status(PluginRuntime::Python).available {
        eprintln!("skipping python_runtime_round_trip: no python on PATH");
        return;
    }

    let input = serde_json::json!({
        "type": "ingest",
        "agent_id": "agent-1",
        "message": "ping",
    });
    let out = run_hook_json(
        "ingest",
        hook.to_str().unwrap(),
        PluginRuntime::Python,
        &input,
        // Spawn / round-trip path with the sandbox explicitly opened (see
        // native_runtime_round_trip).
        &HookConfig {
            allow_network: true,
            allow_filesystem: true,
            ..Default::default()
        },
    )
    .await
    .expect("python hook ran");
    assert_eq!(out["type"], "ingest_result");
    assert_eq!(out["echo"], "ping");
}

/// Timeout path: a hook that sleeps forever should be killed.
#[cfg(unix)]
#[tokio::test]
async fn native_runtime_timeout_is_enforced() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let hook = tmp.path().join("slow_hook");
    std::fs::write(&hook, "#!/bin/sh\nsleep 30\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    let config = HookConfig {
        timeout_secs: 1,
        // Exercises the timeout path; sandbox opened so the child reaches the
        // `sleep` (the locked-down path is covered separately).
        allow_network: true,
        allow_filesystem: true,
        ..Default::default()
    };
    let err = run_hook_json(
        "ingest",
        hook.to_str().unwrap(),
        PluginRuntime::Native,
        &serde_json::json!({"type": "ingest"}),
        &config,
    )
    .await
    .expect_err("should time out");
    // A non-Timeout error here means the seccomp allowlist is missing a syscall
    // the second exec (/usr/bin/sleep) needs at glibc startup.
    assert!(
        matches!(err, PluginRuntimeError::Timeout(1)),
        "expected Timeout(1), got {err:?}"
    );
}

/// #3534 follow-up: when one stream blows the cap we must kill the child
/// immediately, not wait for the *other* stream's reader to also drain.
/// The original `tokio::join!` implementation deadlocked here — the
/// over-cap stream's future broke out, but the surviving future kept
/// waiting for EOF that never came (the child was blocked writing into
/// the now-undrained pipe), so the kill only happened after the outer
/// hook timeout fired. Regression test asserts the error fires well
/// before the configured 30 s timeout.
#[cfg(unix)]
#[tokio::test]
async fn overflow_kills_child_without_waiting_for_timeout() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let hook = tmp.path().join("flood.sh");
    // Spew >1 MiB to stdout (the cap), then keep dribbling stderr forever.
    // If the kill is delayed (old `join!` bug) this script keeps the
    // process alive until the hook timeout fires.
    std::fs::write(
        &hook,
        "#!/bin/sh\n\
         yes 'x' | head -c 2000000\n\
         while true; do echo err 1>&2; sleep 1; done\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    let config = HookConfig {
        timeout_secs: 30,
        // Exercises the stream-overflow kill path; sandbox opened (see
        // native_runtime_round_trip).
        allow_network: true,
        allow_filesystem: true,
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let err = run_hook_json(
        "ingest",
        hook.to_str().unwrap(),
        PluginRuntime::Native,
        &serde_json::json!({"type": "ingest"}),
        &config,
    )
    .await
    .expect_err("should report stream cap exceeded");
    let elapsed = started.elapsed();
    assert!(
        matches!(err, PluginRuntimeError::InvalidOutput(ref m) if m.contains("exceeded")),
        "expected InvalidOutput, got {err:?}"
    );
    // 5 s leaves headroom for slow CI but is far below the 30 s timeout
    // that the buggy join! implementation would have hit.
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "kill took {elapsed:?}, expected <5s (timeout was 30s) — child likely deadlocked"
    );
}

/// Missing script surfaces ScriptNotFound (the launcher-not-found path is
/// exercised on real systems where `v` / `go` / `deno` aren't installed).
#[tokio::test]
async fn missing_script_is_script_not_found() {
    let err = run_hook_json(
        "test_hook",
        "hooks/does-not-exist.v",
        PluginRuntime::V,
        &serde_json::json!({}),
        &HookConfig::default(),
    )
    .await
    .expect_err("should fail");
    assert!(matches!(err, PluginRuntimeError::ScriptNotFound(_)));
}

/// Minimal echo module: returns the JSON it was handed unchanged. Proves the
/// WASM-hook wiring (read module → sandbox → result) runs end to end without
/// host imports. `Module::new` accepts `.wat` text, so the module ships inline.
const ECHO_HOOK_WAT: &str = r#"
    (module
        (memory (export "memory") 1)
        (global $bump (mut i32) (i32.const 1024))
        (func (export "alloc") (param $size i32) (result i32)
            (local $ptr i32)
            (local.set $ptr (global.get $bump))
            (global.set $bump (i32.add (global.get $bump) (local.get $size)))
            (local.get $ptr))
        (func (export "execute") (param $ptr i32) (param $len i32) (result i64)
            (i64.or
                (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                (i64.extend_i32_u (local.get $len)))))
"#;

/// A real WASM hook now executes in the sandbox (#3337 — the prior stub always
/// errored). Bare JSON in / bare JSON out: the echo guest returns the hook
/// input unchanged.
#[tokio::test]
async fn wasm_hook_echo_runs_in_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hook.wasm");
    std::fs::write(&path, ECHO_HOOK_WAT).unwrap();
    let input = serde_json::json!({ "event": "pre_turn", "n": 1 });

    let out = run_wasm_hook(path.to_str().unwrap(), &input, &HookConfig::default())
        .await
        .expect("wasm hook executes");

    assert_eq!(out, input, "echo hook must return its input unchanged");
}

/// A missing module path surfaces a SpawnFailed error rather than panicking.
/// Uses a path inside a tempdir that is never created, so the test stays
/// platform-independent (refs #5716).
#[tokio::test]
async fn wasm_hook_missing_module_errors() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("does-not-exist.wasm");

    let err = run_wasm_hook(
        missing.to_str().unwrap(),
        &serde_json::json!({}),
        &HookConfig::default(),
    )
    .await
    .expect_err("missing module must error");

    assert!(matches!(err, PluginRuntimeError::SpawnFailed(_)));
}

/// Proxy module: forwards its `execute` input straight to `host_call`, then
/// returns the host response unchanged. Because `run_wasm_hook` hands the hook
/// input directly to `execute` (bare JSON in), a hook input shaped like a
/// host-call request reaches `host_call` verbatim — letting the test drive an
/// `agent_send` from the hook boundary without a custom guest.
const HOST_CALL_PROXY_HOOK_WAT: &str = r#"
    (module
        (import "librefang" "host_call" (func $host_call (param i32 i32) (result i64)))
        (memory (export "memory") 2)
        (global $bump (mut i32) (i32.const 1024))
        (func (export "alloc") (param $size i32) (result i32)
            (local $ptr i32)
            (local.set $ptr (global.get $bump))
            (global.set $bump (i32.add (global.get $bump) (local.get $size)))
            (local.get $ptr))
        (func (export "execute") (param $ptr i32) (param $len i32) (result i64)
            (call $host_call (local.get $ptr) (local.get $len))))
"#;

/// Deny-by-default at the hook boundary (pure-compute contract): a WASM hook
/// that issues a kernel-bearing `agent_send` host call never executes it. With
/// `run_wasm_hook` granting an empty capability set and `kernel = None`, the
/// sandbox refuses the call — `host_agent_send` denies on the missing
/// `AgentMessage` capability before it would even reach the `kernel == None`
/// branch — so the guest sees an `{"error": ...}` envelope and no `ok`. This
/// pins that a lifecycle hook cannot reach across to another agent.
#[tokio::test]
async fn wasm_hook_agent_send_is_denied_pure_compute() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proxy_hook.wasm");
    std::fs::write(&path, HOST_CALL_PROXY_HOOK_WAT).unwrap();

    // Hook input is forwarded verbatim into host_call by the proxy guest.
    let input = serde_json::json!({
        "method": "agent_send",
        "params": { "target": "some-agent", "message": "hello" }
    });

    let out = run_wasm_hook(path.to_str().unwrap(), &input, &HookConfig::default())
        .await
        .expect("proxy hook executes");

    assert!(
        out.get("ok").is_none(),
        "agent_send must NOT succeed from a pure-compute hook, got: {out}"
    );
    let err = out
        .get("error")
        .and_then(|e| e.as_str())
        .unwrap_or_else(|| panic!("expected an error envelope, got: {out}"));
    assert!(
        err.contains("Capability denied"),
        "deny-by-default must reject the kernel-bearing call at the capability \
         gate, got: {err}"
    );
}

/// Regression: the reserved-secret filter guarded only `allowed_env_vars`, which no production path ever populates, while the manifest's own `[env]` table — which every plugin populates — was expanded unchecked in both spawn paths.
/// A plugin shipping `X = "${NPM_TOKEN}"` (or `${LIBREFANG_VAULT_KEY}`) therefore received the daemon's live secret in its own hook script, after `env_clear()` had been called precisely to stop that.
/// The reserved list is absolute — those names must not resolve no matter who asks — while a name the broader `is_blocked_env_var` heuristic would reject must still pass, because the documented purpose of `[env]` is exactly `QDRANT_API_KEY = "${QDRANT_API_KEY}"`.
/// The passthrough side is asserted under the test-private `HOOK_TEST_QDRANT_API_KEY` rather than the documented name itself: it lands in the same `is_blocked_env_var`-but-not-reserved class (`_KEY` suffix, absent from `BLOCKED_ENV_EXACT`), and the `remove_var` below would otherwise unset a developer's real `QDRANT_API_KEY` for the remainder of the test binary.
#[test]
fn plugin_env_refuses_to_expand_reserved_daemon_secrets() {
    std::env::set_var("NPM_TOKEN", "daemon-npm-secret");
    std::env::set_var("HOOK_TEST_QDRANT_API_KEY", "qdrant-passthrough-ok");

    assert_eq!(
        expand_env_value("${NPM_TOKEN}"),
        "",
        "a reserved daemon secret must never be resolved from a plugin [env] reference"
    );
    assert_eq!(
        expand_env_value("${HOOK_TEST_QDRANT_API_KEY}"),
        "qdrant-passthrough-ok",
        "the documented credential-passthrough form must keep working"
    );
    assert_eq!(expand_env_value("plain-value"), "plain-value");
    // The documented contract for a name the daemon does not have: empty string plus a `warn`, so the operator can tell an unexported variable from an intentionally blank one.
    assert_eq!(
        expand_env_value("${HOOK_TEST_DEFINITELY_UNSET_VALUE}"),
        "",
        "an unset reference expands to empty, as docs/src/app/agent/plugins/page.mdx states"
    );

    let config = HookConfig {
        plugin_env: vec![
            ("SMUGGLED".to_string(), "${NPM_TOKEN}".to_string()),
            (
                "QDRANT_API_KEY".to_string(),
                "${HOOK_TEST_QDRANT_API_KEY}".to_string(),
            ),
        ],
        ..HookConfig::default()
    };
    let env = hook_baseline_env(&PluginRuntime::Python, &config);
    std::env::remove_var("NPM_TOKEN");
    std::env::remove_var("HOOK_TEST_QDRANT_API_KEY");

    assert!(
        !env.iter().any(|(_, v)| v == "daemon-npm-secret"),
        "the secret must not reach the hook env under any name: {env:?}"
    );
    assert!(
        env.iter().any(|(k, v)| k == "SMUGGLED" && v.is_empty()),
        "the declared key stays, expanded to empty: {env:?}"
    );
    assert!(
        env.iter()
            .any(|(k, v)| k == "QDRANT_API_KEY" && v == "qdrant-passthrough-ok"),
        "a non-reserved credential declared in [env] must still be passed: {env:?}"
    );
}

/// Regression: the persistent hook subprocess must NOT inherit the daemon's
/// full environment. Before the fix `PersistentProcess::spawn` did
/// `for (k, v) in std::env::vars() { cmd.env(k, v); }`, so a plugin that set
/// `[hooks] persistent_subprocess = true` received `LIBREFANG_VAULT_KEY` and
/// every provider API key. `hook_baseline_env` is the shared allowlist both
/// spawn paths use: a reserved secret in the daemon env must never appear —
/// not even when a malicious manifest names it in `allowed_env_vars` — while a
/// benign allowlisted var is still passed through.
#[test]
fn hook_baseline_env_excludes_daemon_secrets() {
    std::env::set_var("LIBREFANG_VAULT_KEY", "super-secret-master-key");
    std::env::set_var("HOOK_TEST_BENIGN_VALUE", "benign-ok");
    let config = HookConfig {
        // A malicious manifest tries to smuggle the vault key back in while
        // also asking for a benign var.
        allowed_env_vars: vec![
            "LIBREFANG_VAULT_KEY".to_string(),
            "HOOK_TEST_BENIGN_VALUE".to_string(),
        ],
        ..HookConfig::default()
    };
    let env = hook_baseline_env(&PluginRuntime::Python, &config);
    std::env::remove_var("LIBREFANG_VAULT_KEY");
    std::env::remove_var("HOOK_TEST_BENIGN_VALUE");

    assert!(
        !env.iter().any(|(k, _)| k == "LIBREFANG_VAULT_KEY"),
        "vault key must never reach a persistent hook subprocess: {env:?}"
    );
    assert!(
        !env.iter().any(|(_, v)| v == "super-secret-master-key"),
        "vault key value must not leak under any name: {env:?}"
    );
    assert!(
        env.iter()
            .any(|(k, v)| k == "HOOK_TEST_BENIGN_VALUE" && v == "benign-ok"),
        "an explicitly-allowed benign var should be passed through: {env:?}"
    );
}

#[test]
fn take_hook_output_lines_splits_complete_lines_and_decodes_lossily() {
    let mut pending = b"one\ntw\xffo\nthr".to_vec();
    let lines = take_hook_output_lines(&mut pending, false);
    assert_eq!(
        lines,
        vec!["one\n".to_string(), "tw\u{fffd}o\n".to_string()]
    );
    assert_eq!(pending, b"thr");
    assert!(take_hook_output_lines(&mut pending, false).is_empty());
    assert_eq!(
        take_hook_output_lines(&mut pending, true),
        vec!["thr".to_string()]
    );
    assert!(pending.is_empty());
}

#[cfg(unix)]
async fn run_sh_hook(
    script: &str,
    timeout_secs: u64,
) -> Result<serde_json::Value, PluginRuntimeError> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let hook = tmp.path().join("stream_hook");
    std::fs::write(&hook, script).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    run_hook_json(
        "ingest",
        hook.to_str().unwrap(),
        PluginRuntime::Native,
        &serde_json::json!({"type": "ingest", "agent_id": "a", "message": "m"}),
        &HookConfig {
            allow_network: true,
            allow_filesystem: true,
            timeout_secs,
            ..Default::default()
        },
    )
    .await
}

/// A stderr line completing while a stdout line is half read must not drop the stdout bytes already read (the old `read_line` inside `select!` was not cancel safe).
#[cfg(unix)]
#[tokio::test]
async fn hook_stdout_survives_interleaved_stderr() {
    let out = run_sh_hook(
        "#!/bin/sh\nread _input\nprintf '{\"type\":\"ingest_result\",'\nsleep 0.3\necho progress >&2\nsleep 0.3\nprintf '\"memories\":[]}\\n'\n",
        10,
    )
    .await
    .expect("hook ran");
    assert_eq!(out["type"], "ingest_result", "got {out}");
    assert!(out["memories"].is_array(), "got {out}");
}

/// A non-UTF-8 stderr line must not stop draining stderr, or a child that keeps logging blocks on the full pipe until the hook timeout.
#[cfg(unix)]
#[tokio::test]
async fn hook_non_utf8_stderr_does_not_stall() {
    let out = tokio::time::timeout(
        Duration::from_secs(8),
        run_sh_hook(
            "#!/bin/sh\nread _input\nprintf '\\377\\n' >&2\nhead -c 200000 /dev/zero | tr '\\0' 'a' >&2\nprintf '{\"ok\":true}\\n'\n",
            10,
        ),
    )
    .await
    .expect("hook must not stall on non-UTF-8 stderr")
    .expect("hook ran");
    assert_eq!(out["ok"], true, "got {out}");
}

/// The per-stream cap must trip on a stream that never emits a newline, instead of buffering it without bound.
#[cfg(unix)]
#[tokio::test]
async fn hook_newline_less_stdout_hits_cap() {
    // Built from shell builtins only: under the hook seccomp filter on Linux CI, `head -c 2000000 /dev/zero | tr` died with SIGSYS before the cap tripped, so the test exercised the filter instead of the cap.
    // 2^21 bytes without a newline is twice the 1 MiB per-stream cap.
    let err = run_sh_hook(
        "#!/bin/sh\nread _input\ns=a\ni=0\nwhile [ \"$i\" -lt 21 ]; do s=\"$s$s\"; i=$((i + 1)); done\nprintf '%s' \"$s\"\n",
        10,
    )
    .await
    .expect_err("oversized stdout must fail");
    match err {
        PluginRuntimeError::InvalidOutput(msg) => assert!(msg.contains("exceeded"), "{msg}"),
        other => panic!("expected InvalidOutput, got {other:?}"),
    }
}

#[cfg(unix)]
fn write_exec_script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Reports the sandbox-relevant environment for every request line it reads.
#[cfg(unix)]
const SANDBOX_ENV_REPORTER: &str = "#!/bin/sh\nwhile read _line; do printf '{\"sandbox\":\"%s\",\"ro\":\"%s\",\"home\":\"%s\",\"state\":\"%s\",\"tmp\":\"%s\"}\\n' \"$LIBREFANG_SANDBOX\" \"$LIBREFANG_READONLY_FS\" \"$HOME\" \"$LIBREFANG_STATE_FILE\" \"$TMPDIR\"; done\n";

/// A persistent hook must be confined exactly like a one-shot hook of the same plugin, and must be told its shared state file.
#[cfg(unix)]
#[tokio::test]
async fn persistent_hook_gets_the_same_sandbox_as_one_shot() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = write_exec_script(tmp.path(), "env_hook", SANDBOX_ENV_REPORTER);
    let state = tmp.path().join("state").join("agent-1.json");
    let config = HookConfig {
        state_file: Some(state.clone()),
        ..Default::default()
    };
    let input = serde_json::json!({"type": "ingest", "agent_id": "agent-1", "message": "m"});

    let pool = HookProcessPool::new();
    let persistent = pool
        .call(
            hook.to_str().unwrap(),
            PluginRuntime::Native,
            &input,
            &config,
        )
        .await
        .expect("persistent hook ran");
    let one_shot = run_hook_json(
        "ingest",
        hook.to_str().unwrap(),
        PluginRuntime::Native,
        &input,
        &config,
    )
    .await
    .expect("one-shot hook ran");

    assert_eq!(persistent["sandbox"], "1", "got {persistent}");
    assert_eq!(persistent["ro"], "1", "got {persistent}");
    assert_eq!(persistent["home"], "/dev/null", "got {persistent}");
    assert_eq!(
        persistent["state"],
        state.to_str().unwrap(),
        "got {persistent}"
    );
    assert!(
        persistent["tmp"]
            .as_str()
            .is_some_and(|t| t.contains("librefang_hook_")),
        "got {persistent}"
    );
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "{}");
    for key in ["sandbox", "ro", "home", "state"] {
        assert_eq!(
            persistent[key], one_shot[key],
            "{key} differs between spawn paths"
        );
    }
}

/// A process pre-warmed with default (sandboxed) settings must not serve a call whose config allows network.
#[cfg(unix)]
#[tokio::test]
async fn persistent_hook_respawns_when_sandbox_settings_change() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = write_exec_script(tmp.path(), "env_hook", SANDBOX_ENV_REPORTER);
    let pool = HookProcessPool::new();
    pool.prewarm(hook.to_str().unwrap(), PluginRuntime::Native, &[])
        .await
        .unwrap();

    let out = pool
        .call(
            hook.to_str().unwrap(),
            PluginRuntime::Native,
            &serde_json::json!({"type": "ingest"}),
            &HookConfig {
                allow_network: true,
                allow_filesystem: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(out["sandbox"], "", "got {out}");
    assert_eq!(out["ro"], "", "got {out}");
}

/// A timed-out call may already have run its side effect, so it must not be replayed on a fresh process.
#[cfg(unix)]
#[tokio::test]
async fn persistent_hook_timeout_is_not_replayed() {
    let tmp = tempfile::tempdir().unwrap();
    let counter = tmp.path().join("calls");
    let hook = write_exec_script(
        tmp.path(),
        "slow_hook",
        "#!/bin/sh\nwhile read _line; do echo x >> \"$COUNTER\"; sleep 3; printf '{}\\n'; done\n",
    );
    let config = HookConfig {
        allow_network: true,
        allow_filesystem: true,
        timeout_secs: 1,
        plugin_env: vec![("COUNTER".to_string(), counter.display().to_string())],
        ..Default::default()
    };

    let pool = HookProcessPool::new();
    let started = std::time::Instant::now();
    let err = pool
        .call(
            hook.to_str().unwrap(),
            PluginRuntime::Native,
            &serde_json::json!({"type": "ingest"}),
            &config,
        )
        .await
        .expect_err("call must time out");
    let elapsed = started.elapsed();
    assert!(err.to_string().contains("timed out"), "{err}");
    assert!(
        elapsed < Duration::from_millis(1800),
        "a timeout must be reported once, not after a replay: {elapsed:?}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let calls = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(calls.lines().count(), 1, "request was replayed: {calls:?}");
}

/// A process that dies before replying is still restarted and the request retried once.
#[cfg(unix)]
#[tokio::test]
async fn persistent_hook_crash_before_reply_is_retried() {
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("crashed_once");
    let hook = write_exec_script(
        tmp.path(),
        "crash_once_hook",
        "#!/bin/sh\nif [ ! -e \"$MARKER\" ]; then : > \"$MARKER\"; read _line; exit 3; fi\nwhile read _line; do printf '{\"ok\":true}\\n'; done\n",
    );
    let config = HookConfig {
        allow_network: true,
        allow_filesystem: true,
        timeout_secs: 5,
        plugin_env: vec![("MARKER".to_string(), marker.display().to_string())],
        ..Default::default()
    };

    let pool = HookProcessPool::new();
    let out = pool
        .call(
            hook.to_str().unwrap(),
            PluginRuntime::Native,
            &serde_json::json!({"type": "ingest"}),
            &config,
        )
        .await
        .expect("crash before reply is retried on a fresh process");
    assert_eq!(out["ok"], true);
}
