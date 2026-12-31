// Only the unix-gated deadline test uses it; an unconditional import is an unused-import error on Windows.
#[cfg(unix)]
use super::install::output_with_deadline;
use super::install::{
    parse_plugin_i18n_blocks, pip_in_venv, resolve_python_install, scrub_secret_env,
};
use super::registry::{
    fetch_verified_index_with_cache_path, is_valid_registry_pubkey_b64, registry_cache_sig_path,
    registry_index_urls, registry_pubkey_cache_path, EMBEDDED_REGISTRY_PUBKEYS,
};
use super::*;

use base64::Engine as _;
use ed25519_dalek::Signer as _;

// Crate-wide env lock — module-local statics don't exclude env-touching tests in other modules; see test_env.rs.
use crate::test_env::ENV_LOCK;

#[test]
fn sha256_hex_matches_standard_vectors_across_padding_boundaries() {
    let vectors: &[(&[u8], &str)] = &[
        (
            b"",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            b"abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            &[b'a'; 55],
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
        ),
        (
            &[b'a'; 56],
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a",
        ),
        (
            &[b'a'; 64],
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
        ),
    ];

    for (input, expected) in vectors {
        assert_eq!(sha256_hex(input), *expected);
    }
}

#[test]
fn test_plugins_dir() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    std::env::remove_var("LIBREFANG_HOME");
    let dir = plugins_dir();
    assert!(dir.ends_with("plugins"));
    assert!(dir.to_string_lossy().contains(".librefang"));
}

#[test]
fn test_plugins_dir_with_env() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    std::env::set_var("LIBREFANG_HOME", ".test");
    let dir = plugins_dir();

    std::env::remove_var("LIBREFANG_HOME");
    assert!(dir.ends_with("plugins"));
    assert!(dir.to_string_lossy().contains(".test"));
}

#[test]
fn test_list_plugins_no_panic() {
    // Should not panic even if plugins dir doesn't exist
    let _ = list_plugins();
}

#[test]
fn test_get_plugin_not_installed() {
    let result = get_plugin_info("nonexistent-test-plugin-xyz");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not installed"));
}

#[test]
fn test_remove_not_installed() {
    let result = remove_plugin("nonexistent-test-plugin-xyz");
    assert!(result.is_err());
}

#[test]
fn test_scaffold_and_remove() {
    let tmp = tempfile::tempdir().unwrap();
    // Override HOME to use temp dir
    let plugin_dir = tmp.path().join("test-scaffold-plugin");
    std::fs::create_dir_all(&plugin_dir).unwrap();

    // Test manifest parsing from scaffold content
    let manifest_content = r#"name = "test-scaffold"
version = "0.1.0"
description = "Test scaffold"
author = ""

[hooks]
ingest = "hooks/ingest.py"
after_turn = "hooks/after_turn.py"
"#;
    let manifest: PluginManifest = toml::from_str(manifest_content).unwrap();
    assert_eq!(manifest.name, "test-scaffold");
    assert_eq!(manifest.version, "0.1.0");
    assert_eq!(manifest.hooks.ingest.as_deref(), Some("hooks/ingest.py"));
    assert_eq!(
        manifest.hooks.after_turn.as_deref(),
        Some("hooks/after_turn.py")
    );
}

#[test]
fn test_copy_dir_recursive() {
    let tmp_src = tempfile::tempdir().unwrap();
    let tmp_dst = tempfile::tempdir().unwrap();

    // Create source structure
    std::fs::create_dir_all(tmp_src.path().join("hooks")).unwrap();
    std::fs::write(tmp_src.path().join("plugin.toml"), "name = \"test\"").unwrap();
    std::fs::write(tmp_src.path().join("hooks/ingest.py"), "# hook").unwrap();

    let dst = tmp_dst.path().join("copied");
    copy_dir_recursive(tmp_src.path(), &dst).unwrap();

    assert!(dst.join("plugin.toml").exists());
    assert!(dst.join("hooks/ingest.py").exists());
}

#[test]
fn test_dir_size() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "hello").unwrap();
    std::fs::write(tmp.path().join("b.txt"), "world!").unwrap();
    let size = dir_size(tmp.path());
    assert_eq!(size, 11); // 5 + 6
}

#[test]
fn test_check_hooks_exist() {
    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().to_path_buf();
    std::fs::create_dir_all(plugin_dir.join("hooks")).unwrap();
    std::fs::write(plugin_dir.join("hooks/ingest.py"), "").unwrap();
    std::fs::write(plugin_dir.join("hooks/transform_tool_result.py"), "").unwrap();

    let manifest = PluginManifest {
        name: "test".to_string(),
        version: "0.1.0".to_string(),
        hooks: librefang_types::config::ContextEngineHooks {
            ingest: Some("hooks/ingest.py".to_string()),
            transform_tool_result: Some("hooks/transform_tool_result.py".to_string()),
            after_turn: Some("hooks/after_turn.py".to_string()), // missing
            ..Default::default()
        },
        ..Default::default()
    };

    assert!(!check_hooks_exist(&plugin_dir, &manifest));

    // Now create the missing file
    std::fs::write(plugin_dir.join("hooks/after_turn.py"), "").unwrap();
    assert!(check_hooks_exist(&plugin_dir, &manifest));

    // Path traversal: hook pointing outside plugin dir should fail
    let manifest_escape = PluginManifest {
        name: "test".to_string(),
        version: "0.1.0".to_string(),
        hooks: librefang_types::config::ContextEngineHooks {
            ingest: Some("../../etc/passwd".to_string()),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(!check_hooks_exist(&plugin_dir, &manifest_escape));
}

#[test]
fn test_check_hooks_exist_requires_transform_tool_result_file() {
    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().to_path_buf();
    std::fs::create_dir_all(plugin_dir.join("hooks")).unwrap();

    let manifest = PluginManifest {
        name: "test".to_string(),
        version: "0.1.0".to_string(),
        hooks: librefang_types::config::ContextEngineHooks {
            transform_tool_result: Some("hooks/transform_tool_result.py".to_string()),
            ..Default::default()
        },
        ..Default::default()
    };

    assert!(!check_hooks_exist(&plugin_dir, &manifest));
    std::fs::write(plugin_dir.join("hooks/transform_tool_result.py"), "").unwrap();
    assert!(check_hooks_exist(&plugin_dir, &manifest));
}

/// Live listing smoke test — ensures the enriched listing populates
/// `description`/`version`/`hooks` from at least one plugin's `plugin.toml`.
/// Ignored by default — requires network access to GitHub.
#[tokio::test]
#[ignore]
async fn test_list_registry_plugins_enriched() {
    // Skip disk cache so a cached name-only listing from a previous run
    // cannot mask a regression.
    // SAFETY: this test is marked #[ignore] and only runs explicitly (not
    // in parallel); no other test thread races on this env var.
    unsafe { std::env::set_var("LIBREFANG_REGISTRY_NO_CACHE", "1") };
    let entries = list_registry_plugins("librefang/librefang-registry")
        .await
        .expect("registry listing should succeed");
    assert!(!entries.is_empty(), "expected at least one plugin");
    assert!(
        entries.iter().any(|e| e.description.is_some()),
        "expected at least one plugin with a description"
    );
    assert!(
        entries.iter().any(|e| e.version.is_some()),
        "expected at least one plugin with a version"
    );
    assert!(
        entries.iter().any(|e| !e.hooks.is_empty()),
        "expected at least one plugin declaring hooks"
    );
}

/// Integration test: install from GitHub registry, run hook, then remove.
/// Ignored by default — requires network access.
#[test]
#[ignore = "requires the public plugin registry and python3"]
fn test_registry_install_run_remove() {
    // Never install over (or remove) an operator's plugin of the same name.
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    let mut guard = RegistryEnvGuard::default();
    guard.set("LIBREFANG_HOME", Some(home.path().to_str().unwrap()));
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(registry_install_run_remove());
}

async fn registry_install_run_remove() {
    const NAME: &str = "keyword-memory";
    // 1. Install keyword-memory from registry
    let source = PluginSource::Registry {
        name: NAME.to_string(),
        github_repo: None,
    };
    let info = install_plugin(&source)
        .await
        .expect("registry install failed");
    assert_eq!(info.manifest.name, NAME);
    assert!(!info.manifest.version.is_empty());
    assert!(info.hooks_valid);

    // 2. List should include it
    let plugins = list_plugins();
    assert!(plugins.iter().any(|p| p.manifest.name == "keyword-memory"));

    // 3. Run ingest hook
    let ingest_path = info.path.join("hooks/ingest.py");
    assert!(ingest_path.exists());

    let mut child = tokio::process::Command::new("python3")
        .arg(&ingest_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("python3 should be available");

    {
        use tokio::io::AsyncWriteExt;
        let stdin = child.stdin.as_mut().unwrap();
        stdin
            .write_all(
                br#"{"type":"ingest","agent_id":"test-001","message":"Testing librefangkeyword"}"#,
            )
            .await
            .unwrap();
    }
    child.stdin.take(); // close stdin
    let out = child.wait_with_output().await.unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["type"], "ingest_result");
    assert!(
        result["memories"][0]["content"]
            .as_str()
            .is_some_and(|text| text.contains("librefangkeyword")),
        "got: {result}"
    );

    // 4. Remove
    remove_plugin(NAME).expect("remove failed");
    assert!(get_plugin_info(NAME).is_err());
}

/// Sanity: a manifest with no `[i18n.*]` tables yields an empty map,
/// not a serialization error or panic.
#[test]
fn parse_plugin_i18n_no_block() {
    let toml_str = r#"
name = "test-plugin"
version = "0.1.0"
description = "English description"
"#;
    let value: toml::Value = toml::from_str(toml_str).unwrap();
    let i18n = parse_plugin_i18n_blocks(&value);
    assert!(i18n.is_empty());
}

/// Multiple `[i18n.<lang>]` blocks with both fields populate cleanly.
#[test]
fn parse_plugin_i18n_multi_lang() {
    let toml_str = r#"
name = "auto-summarizer"
version = "0.1.0"
description = "English description"

[i18n.zh]
name = "自动摘要"
description = "持续维护会话摘要。"

[i18n.zh-TW]
name = "自動摘要"
description = "持續維護會話摘要。"

[i18n.fr]
name = "Auto-résumé"
description = "Maintient un résumé continu."
"#;
    let value: toml::Value = toml::from_str(toml_str).unwrap();
    let i18n = parse_plugin_i18n_blocks(&value);
    assert_eq!(i18n.len(), 3);
    assert_eq!(i18n["zh"].name.as_deref(), Some("自动摘要"));
    assert_eq!(i18n["zh-TW"].name.as_deref(), Some("自動摘要"));
    assert_eq!(
        i18n["fr"].description.as_deref(),
        Some("Maintient un résumé continu.")
    );
}

/// A block that only sets `name` (no description) survives, with
/// description left as `None` so callers know to fall back.
#[test]
fn parse_plugin_i18n_partial_entry() {
    let toml_str = r#"
[i18n.de]
name = "Beispiel"
"#;
    let value: toml::Value = toml::from_str(toml_str).unwrap();
    let i18n = parse_plugin_i18n_blocks(&value);
    assert_eq!(i18n.len(), 1);
    assert_eq!(i18n["de"].name.as_deref(), Some("Beispiel"));
    assert!(i18n["de"].description.is_none());
}

/// A `[i18n.<lang>]` block that sets neither field is dropped — keeping
/// it would just take memory for no observable effect at the API
/// boundary.
#[test]
fn parse_plugin_i18n_empty_entry_dropped() {
    let toml_str = r#"
[i18n.ja]
"#;
    let value: toml::Value = toml::from_str(toml_str).unwrap();
    let i18n = parse_plugin_i18n_blocks(&value);
    assert!(i18n.is_empty(), "empty i18n.ja entry should not be kept");
}

/// Non-string `name` / `description` values (e.g. someone wrote a
/// number by mistake) are silently ignored rather than panicking.
#[test]
fn parse_plugin_i18n_non_string_values_ignored() {
    let toml_str = r#"
[i18n.es]
name = 42
description = "Spanish description"
"#;
    let value: toml::Value = toml::from_str(toml_str).unwrap();
    let i18n = parse_plugin_i18n_blocks(&value);
    assert_eq!(i18n.len(), 1);
    assert!(i18n["es"].name.is_none(), "non-string name dropped");
    assert_eq!(
        i18n["es"].description.as_deref(),
        Some("Spanish description")
    );
}

// ── Shared python interpreter/args resolver (install.rs) ──

/// `python3` exists and is preferred over `python`.
#[tokio::test]
async fn resolve_python_install_prefers_python3() {
    let (interpreter, args) =
        resolve_python_install(|name| std::future::ready(name == "python3"), false)
            .await
            .expect("python3 probe should hit");
    assert_eq!(interpreter, "python3");
    assert_eq!(args[..3], ["-m", "pip", "install"]);
    assert!(args.contains(&"--user"));
    assert!(args.contains(&"--break-system-packages"));
}

/// Only `python` exists — the resolver falls back to it.
#[tokio::test]
async fn resolve_python_install_falls_back_to_python() {
    let (interpreter, args) =
        resolve_python_install(|name| std::future::ready(name == "python"), false)
            .await
            .expect("python probe should hit");
    assert_eq!(interpreter, "python");
    assert_eq!(args[..3], ["-m", "pip", "install"]);
    assert!(args.contains(&"--user"));
    assert!(args.contains(&"--break-system-packages"));
}

/// Neither interpreter exists — clean error naming both candidates.
#[tokio::test]
async fn resolve_python_install_no_interpreter_is_clean_error() {
    let err = resolve_python_install(|_| std::future::ready(false), false)
        .await
        .expect_err("no interpreter available — resolver must error");
    assert!(err.contains("python3"), "error should name python3: {err}");
    assert!(err.contains("python"), "error should name python: {err}");
}

/// Inside a virtualenv/Conda env, `--user` / `--break-system-packages`
/// must be omitted (pip rejects `--user` there).
#[tokio::test]
async fn resolve_python_install_omits_user_flags_in_venv() {
    let (interpreter, args) =
        resolve_python_install(|name| std::future::ready(name == "python3"), true)
            .await
            .expect("python3 probe should hit");
    assert_eq!(interpreter, "python3");
    assert_eq!(args[..3], ["-m", "pip", "install"]);
    assert!(!args.contains(&"--user"));
    assert!(!args.contains(&"--break-system-packages"));
}

/// Outside a virtualenv, both flags must be present (PEP 668).
#[tokio::test]
async fn resolve_python_install_adds_user_flags_outside_venv() {
    let (interpreter, args) =
        resolve_python_install(|name| std::future::ready(name == "python3"), false)
            .await
            .expect("python3 probe should hit");
    assert_eq!(interpreter, "python3");
    assert!(args.contains(&"--user"));
    assert!(args.contains(&"--break-system-packages"));
}

/// The venv detection mirrors the env vars pip itself honors.
#[test]
fn pip_in_venv_detects_virtualenv_and_conda() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let venv = std::env::var_os("VIRTUAL_ENV");
    let conda = std::env::var_os("CONDA_PREFIX");
    std::env::remove_var("VIRTUAL_ENV");
    std::env::remove_var("CONDA_PREFIX");
    assert!(!pip_in_venv(), "neither var set — not a venv");

    std::env::set_var("VIRTUAL_ENV", "/tmp/fake-venv");
    assert!(pip_in_venv(), "VIRTUAL_ENV set — venv");

    std::env::remove_var("VIRTUAL_ENV");
    std::env::set_var("CONDA_PREFIX", "/opt/fake-conda");
    assert!(pip_in_venv(), "CONDA_PREFIX set — conda env");

    // Restore the prior environment.
    match venv {
        Some(v) => std::env::set_var("VIRTUAL_ENV", v),
        None => std::env::remove_var("VIRTUAL_ENV"),
    }
    match conda {
        Some(c) => std::env::set_var("CONDA_PREFIX", c),
        None => std::env::remove_var("CONDA_PREFIX"),
    }
}

// ── #3805 — registry pubkey resolver (env > TOFU cache > worker fetch) ──

/// Round-trip: a 32-byte non-zero key encodes/decodes through the
/// validator. This is the shape the resolver, the worker keygen script,
/// and ed25519_dalek all agree on.
#[test]
fn valid_registry_pubkey_b64_accepts_real_key() {
    use base64::Engine as _;
    let real_key = [0xABu8; 32];
    let b64 = base64::engine::general_purpose::STANDARD.encode(real_key);
    assert!(
        is_valid_registry_pubkey_b64(&b64),
        "non-zero 32-byte key must validate"
    );
}

/// The validator must reject the historical all-zero placeholder, garbage
/// base64, and wrong-length keys — the three failure modes that fall back
/// to the next link of the resolver chain.
#[test]
fn valid_registry_pubkey_b64_rejects_invalid_inputs() {
    use base64::Engine as _;

    // All-zero 32-byte key (legacy placeholder) — rejected.
    let zero = base64::engine::general_purpose::STANDARD.encode([0u8; 32]);
    assert!(
        !is_valid_registry_pubkey_b64(&zero),
        "all-zero placeholder must be rejected"
    );

    // Wrong length (16 bytes) — rejected.
    let short = base64::engine::general_purpose::STANDARD.encode([0xAAu8; 16]);
    assert!(
        !is_valid_registry_pubkey_b64(&short),
        "16-byte key must be rejected"
    );

    // Wrong length (64 bytes) — rejected.
    let long = base64::engine::general_purpose::STANDARD.encode([0xAAu8; 64]);
    assert!(
        !is_valid_registry_pubkey_b64(&long),
        "64-byte key must be rejected"
    );

    // Non-base64 garbage — rejected.
    assert!(
        !is_valid_registry_pubkey_b64("not-base64!!!"),
        "garbage input must be rejected"
    );

    // Empty input — rejected.
    assert!(!is_valid_registry_pubkey_b64(""), "empty must be rejected");

    // Whitespace tolerated around a valid key.
    let real_key = [0xABu8; 32];
    let b64_padded = format!(
        "  {}  ",
        base64::engine::general_purpose::STANDARD.encode(real_key),
    );
    assert!(
        is_valid_registry_pubkey_b64(&b64_padded),
        "validator must trim whitespace"
    );
}

/// The TOFU cache path is derived from $HOME — verify the directory layout
/// matches the conventional `~/.librefang/` location used elsewhere in the
/// runtime (config, plugins, agents).
#[test]
fn registry_pubkey_cache_path_lives_under_dotlibrefang() {
    // Save and restore HOME to avoid leaking into other tests.
    let original = std::env::var("HOME").ok();
    // SAFETY: tests in this module are single-threaded for env mutation.
    unsafe {
        std::env::set_var("HOME", "/tmp/librefang-test-home-pubkey");
    }
    let path = registry_pubkey_cache_path().expect("path resolution");
    // SAFETY: restoring the prior value of HOME.
    unsafe {
        match original {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
    }
    assert_eq!(
        path,
        std::path::PathBuf::from("/tmp/librefang-test-home-pubkey/.librefang/registry.pub"),
    );
}

/// Slot 0 of the embedded keys MUST be the active key — no expiry.
/// A maintainer who absent-mindedly sets `expires_at: Some(...)` on
/// slot 0 during a rotation edit would silently break installs the
/// moment that timestamp passed (PR re-review LOW round 4). Compile-
/// time + test-time guard so the regression is caught before ship.
#[test]
fn embedded_pubkeys_slot0_has_no_expiry() {
    let slot0 = EMBEDDED_REGISTRY_PUBKEYS
        .first()
        .expect("EMBEDDED_REGISTRY_PUBKEYS must have at least one entry");
    assert!(
        slot0.expires_at.is_none(),
        "EMBEDDED_REGISTRY_PUBKEYS[0] must have expires_at: None — slot 0 \
         is the active key and must not be marked for rotation"
    );
    assert!(
        is_valid_registry_pubkey_b64(slot0.pubkey_b64),
        "EMBEDDED_REGISTRY_PUBKEYS[0].pubkey_b64 is not a valid 32-byte Ed25519 key"
    );
}

#[test]
fn registry_index_urls_official_use_signed_plugin_index() {
    let (idx, sig) = registry_index_urls("librefang/librefang-registry", None, None);
    assert_eq!(
        idx,
        "https://raw.githubusercontent.com/librefang/librefang-registry/main/plugins-index.json"
    );
    assert_eq!(sig, format!("{idx}.sig"));
}

/// Self-hosted forks fall back to GitHub raw — keeps the existing path
/// for forks that don't yet run a signed mirror, while still allowing
/// them to opt in via the env vars.
#[test]
fn registry_index_urls_fork_falls_back_to_github_raw() {
    let (idx, sig) = registry_index_urls("acme/private-registry", None, None);
    assert_eq!(
        idx,
        "https://raw.githubusercontent.com/acme/private-registry/main/index.json"
    );
    assert_eq!(
        sig,
        "https://raw.githubusercontent.com/acme/private-registry/main/index.json.sig"
    );
}

/// Env overrides win regardless of which registry is in use — operators
/// of air-gapped / on-prem deployments must be able to redirect both
/// the official and the fork path at their own infrastructure.
#[test]
fn registry_index_urls_env_overrides_win_for_both_paths() {
    let (idx, sig) = registry_index_urls(
        "librefang/librefang-registry",
        Some("https://internal.example/index.json".into()),
        Some("https://internal.example/index.json.sig".into()),
    );
    assert_eq!(idx, "https://internal.example/index.json");
    assert_eq!(sig, "https://internal.example/index.json.sig");

    let (idx, sig) = registry_index_urls(
        "acme/private-registry",
        Some("https://internal.example/index.json".into()),
        Some("https://internal.example/index.json.sig".into()),
    );
    assert_eq!(idx, "https://internal.example/index.json");
    assert_eq!(sig, "https://internal.example/index.json.sig");
}

// ── Bug #3804 — hook script integrity check logic ────────────────────────

/// Helper: build a minimal PluginManifest with the given hook paths and
/// integrity entries so we can exercise the detection logic without
/// spinning up an HTTP server.
fn make_manifest_with_hooks(
    hooks: &[(&str, &str)],     // (field_name, script_path)
    integrity: &[(&str, &str)], // (script_path, sha256hex)
) -> PluginManifest {
    let mut m = PluginManifest {
        name: "test-plugin".to_string(),
        version: "0.1.0".to_string(),
        ..Default::default()
    };
    for &(field, path) in hooks {
        match field {
            "ingest" => m.hooks.ingest = Some(path.to_string()),
            "after_turn" => m.hooks.after_turn = Some(path.to_string()),
            "bootstrap" => m.hooks.bootstrap = Some(path.to_string()),
            "assemble" => m.hooks.assemble = Some(path.to_string()),
            "compact" => m.hooks.compact = Some(path.to_string()),
            "transform_tool_result" => m.hooks.transform_tool_result = Some(path.to_string()),
            "prepare_subagent" => m.hooks.prepare_subagent = Some(path.to_string()),
            "merge_subagent" => m.hooks.merge_subagent = Some(path.to_string()),
            _ => {}
        }
    }
    for &(path, hash) in integrity {
        m.integrity.insert(path.to_string(), hash.to_string());
    }
    m
}

/// Extracts the list of hook script paths that are declared in a manifest
/// but missing from its integrity map.  Delegates to the production
/// `manifest_missing_integrity_hooks` so the install-time check, the
/// `lint_plugin` warning, and these regression tests can never drift.
fn missing_integrity_hooks(manifest: &PluginManifest) -> Vec<String> {
    super::manifest_missing_integrity_hooks(manifest)
}

/// A plugin with no hooks declared requires no integrity entries.
#[test]
fn hook_integrity_no_hooks_no_requirement() {
    let m = make_manifest_with_hooks(&[], &[]);
    assert!(
        missing_integrity_hooks(&m).is_empty(),
        "no hooks → no integrity entries required"
    );
}

/// Every declared hook must appear in [integrity]; any missing entry is flagged.
#[test]
fn hook_integrity_missing_entries_detected() {
    let m = make_manifest_with_hooks(
        &[
            ("ingest", "hooks/ingest.py"),
            ("after_turn", "hooks/after_turn.py"),
        ],
        &[
            // after_turn is covered, but ingest is not
            ("hooks/after_turn.py", "abc123"),
        ],
    );
    let missing = missing_integrity_hooks(&m);
    assert_eq!(missing, vec!["hooks/ingest.py"]);
}

/// When all declared hooks have integrity entries, no missing entries are reported.
#[test]
fn hook_integrity_all_covered_passes() {
    let m = make_manifest_with_hooks(
        &[
            ("ingest", "hooks/ingest.py"),
            ("after_turn", "hooks/after_turn.py"),
        ],
        &[
            ("hooks/ingest.py", "deadbeef"),
            ("hooks/after_turn.py", "cafebabe"),
        ],
    );
    assert!(
        missing_integrity_hooks(&m).is_empty(),
        "all hooks covered → no missing integrity entries"
    );
}

/// All eight hook fields are checked, not just ingest/after_turn.
#[test]
fn hook_integrity_all_hook_fields_checked() {
    let all_hooks = [
        ("ingest", "hooks/ingest.py"),
        ("after_turn", "hooks/after_turn.py"),
        ("bootstrap", "hooks/bootstrap.py"),
        ("assemble", "hooks/assemble.py"),
        ("compact", "hooks/compact.py"),
        ("transform_tool_result", "hooks/transform_tool_result.py"),
        ("prepare_subagent", "hooks/prepare_subagent.py"),
        ("merge_subagent", "hooks/merge_subagent.py"),
    ];
    // Provide integrity for all but compact, transform_tool_result, and merge_subagent.
    let integrity_provided = [
        ("hooks/ingest.py", "h1"),
        ("hooks/after_turn.py", "h2"),
        ("hooks/bootstrap.py", "h3"),
        ("hooks/assemble.py", "h4"),
        ("hooks/prepare_subagent.py", "h6"),
    ];
    let m = make_manifest_with_hooks(&all_hooks, &integrity_provided);
    let mut missing = missing_integrity_hooks(&m);
    missing.sort();
    assert_eq!(
        missing,
        vec![
            "hooks/compact.py",
            "hooks/merge_subagent.py",
            "hooks/transform_tool_result.py"
        ],
        "compact, transform_tool_result, and merge_subagent must be flagged"
    );
}

// ── Bug #4036 — registry publish pipeline must auto-inject integrity ──

/// Helper: write a minimal plugin layout into `dir` with the requested
/// hook scripts and the requested raw `plugin.toml` body.  Returns the
/// directory path so the caller can keep ownership of the tempdir.
fn write_fake_plugin(
    dir: &Path,
    manifest_toml: &str,
    scripts: &[(&str, &[u8])],
) -> std::path::PathBuf {
    std::fs::write(dir.join("plugin.toml"), manifest_toml).unwrap();
    for (rel, body) in scripts {
        let abs = dir.join(rel);
        if let Some(parent) = abs.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&abs, body).unwrap();
    }
    dir.to_path_buf()
}

/// pack_plugin_for_publish must write [integrity] entries with the
/// correct SHA-256 of every declared hook.  Mirrors the real
/// `context-decay` regression: declares two hooks, no [integrity].
#[test]
fn pack_plugin_for_publish_auto_injects_hashes_for_context_decay_shape() {
    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().join("context-decay");
    std::fs::create_dir_all(&plugin_dir).unwrap();

    let manifest = r#"name = "context-decay"
version = "0.1.0"
description = "Decay older context entries"
author = "Test"

[hooks]
ingest = "hooks/ingest.py"
after_turn = "hooks/after_turn.py"
"#;
    let ingest_body = b"# ingest hook\nprint('ingest')\n";
    let after_turn_body = b"# after_turn hook\nprint('after')\n";
    let plugin_dir = write_fake_plugin(
        &plugin_dir,
        manifest,
        &[
            ("hooks/ingest.py", ingest_body),
            ("hooks/after_turn.py", after_turn_body),
        ],
    );

    // Sanity: the unsigned manifest must fail validation up-front,
    // matching the user-visible error in the bug report.
    let pre = validate_publish_ready(&plugin_dir).expect_err("unsigned must fail");
    assert!(
        pre.contains("hooks/ingest.py") && pre.contains("hooks/after_turn.py"),
        "validate_publish_ready must list every missing hook, got: {pre}"
    );

    // Run the publish packer.
    let written = pack_plugin_for_publish(&plugin_dir).expect("pack must succeed");
    assert_eq!(written.len(), 2, "both hooks must be hashed");
    assert_eq!(written["hooks/ingest.py"], sha256_hex(ingest_body));
    assert_eq!(written["hooks/after_turn.py"], sha256_hex(after_turn_body));

    // Re-read the manifest and confirm the [integrity] block is present
    // and matches the expected hashes.
    let rewritten = std::fs::read_to_string(plugin_dir.join("plugin.toml")).unwrap();
    let parsed: PluginManifest = toml::from_str(&rewritten).expect("rewritten manifest valid");
    assert_eq!(
        parsed.integrity.get("hooks/ingest.py").map(String::as_str),
        Some(sha256_hex(ingest_body).as_str())
    );
    assert_eq!(
        parsed
            .integrity
            .get("hooks/after_turn.py")
            .map(String::as_str),
        Some(sha256_hex(after_turn_body).as_str())
    );

    // The packed plugin must now satisfy the publish-readiness check.
    validate_publish_ready(&plugin_dir).expect("packed plugin must validate");

    // And the install-time loader must accept it without complaint.
    let loaded = load_plugin_manifest(&plugin_dir).expect("install-time load must accept");
    assert_eq!(loaded.name, "context-decay");
    assert_eq!(loaded.integrity.len(), 2);
}

/// pack_plugin_for_publish must replace a stale [integrity] block — not
/// duplicate it — when authors re-pack after editing a hook script.
#[test]
fn pack_plugin_for_publish_replaces_stale_integrity_block() {
    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().join("stale-test");
    std::fs::create_dir_all(&plugin_dir).unwrap();

    let manifest = r#"name = "stale-test"
version = "0.1.0"
description = "Replace stale integrity"
author = "Test"

[hooks]
ingest = "hooks/ingest.py"

[integrity]
"hooks/ingest.py" = "deadbeef_stale_hash_must_be_replaced"
"hooks/removed.py" = "0000_orphan_hash_must_be_dropped"
"#;
    let ingest_body = b"# fresh content\n";
    write_fake_plugin(&plugin_dir, manifest, &[("hooks/ingest.py", ingest_body)]);

    let written = pack_plugin_for_publish(&plugin_dir).expect("pack must succeed");
    assert_eq!(written.len(), 1);

    let rewritten = std::fs::read_to_string(plugin_dir.join("plugin.toml")).unwrap();
    // Only one [integrity] header — no duplicates from the stale block.
    assert_eq!(
        rewritten.matches("[integrity]").count(),
        1,
        "stale [integrity] block must be replaced, not appended:\n{rewritten}"
    );
    // Stale entry for a hook that no longer exists must be gone.
    assert!(
        !rewritten.contains("hooks/removed.py"),
        "orphan integrity entry must be dropped:\n{rewritten}"
    );

    let parsed: PluginManifest = toml::from_str(&rewritten).unwrap();
    assert_eq!(
        parsed.integrity.get("hooks/ingest.py").map(String::as_str),
        Some(sha256_hex(ingest_body).as_str())
    );
    assert!(!parsed.integrity.contains_key("hooks/removed.py"));
}

/// pack_plugin_for_publish must fail loudly when a manifest references
/// a hook script that isn't on disk — that's a packaging bug and
/// emitting the SHA-256 of empty bytes would silently mask it.
#[test]
fn pack_plugin_for_publish_rejects_missing_hook_file() {
    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().join("missing-hook");
    std::fs::create_dir_all(&plugin_dir).unwrap();

    let manifest = r#"name = "missing-hook"
version = "0.1.0"
description = "Hook file is not shipped"
author = "Test"

[hooks]
ingest = "hooks/ingest.py"
"#;
    // Note: deliberately do NOT write hooks/ingest.py.
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();

    let err = pack_plugin_for_publish(&plugin_dir).expect_err("missing hook must fail");
    assert!(
        err.contains("hooks/ingest.py"),
        "error must name the missing hook, got: {err}"
    );
}

/// A plugin that declares no hooks at all is publish-ready by definition
/// — pack returns an empty map, validate accepts.
#[test]
fn pack_plugin_for_publish_accepts_no_hooks_plugin() {
    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().join("metadata-only");
    std::fs::create_dir_all(&plugin_dir).unwrap();

    let manifest = r#"name = "metadata-only"
version = "0.1.0"
description = "No hooks, just metadata"
author = "Test"
"#;
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();

    validate_publish_ready(&plugin_dir).expect("no-hooks plugin is publish-ready");
    let written = pack_plugin_for_publish(&plugin_dir).expect("pack must succeed");
    assert!(written.is_empty(), "no hooks → no hashes written");
}

/// validate_publish_ready must accept a partially-signed manifest only
/// when EVERY declared hook is covered.  A plugin that ships
/// `[integrity]` for some but not all hooks is still rejected — this is
/// the defense-in-depth backstop for issue #4036.
#[test]
fn validate_publish_ready_rejects_partial_integrity() {
    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().join("partial");
    std::fs::create_dir_all(&plugin_dir).unwrap();

    let manifest = r#"name = "partial"
version = "0.1.0"
description = "Half-signed"
author = "Test"

[hooks]
ingest = "hooks/ingest.py"
after_turn = "hooks/after_turn.py"

[integrity]
"hooks/ingest.py" = "abc"
"#;
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();

    let err = validate_publish_ready(&plugin_dir).expect_err("partial must fail");
    assert!(
        err.contains("hooks/after_turn.py"),
        "after_turn must be flagged as missing, got: {err}"
    );
    assert!(
        !err.contains("hooks/ingest.py"),
        "ingest is signed and must NOT be flagged, got: {err}"
    );
}

/// pack_plugin_for_publish must produce byte-identical output across
/// repeated invocations on identical inputs — a property the registry
/// archive checksum and any reproducible-build verifier depend on.
#[test]
fn pack_plugin_for_publish_is_deterministic() {
    fn pack_once(seed: &[u8]) -> String {
        let tmp = tempfile::tempdir().unwrap();
        let plugin_dir = tmp.path().join("det");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let manifest = r#"name = "det"
version = "0.1.0"
description = "Determinism test"
author = "Test"

[hooks]
ingest = "hooks/ingest.py"
after_turn = "hooks/after_turn.py"
bootstrap = "hooks/bootstrap.py"
"#;
        write_fake_plugin(
            &plugin_dir,
            manifest,
            &[
                ("hooks/ingest.py", seed),
                ("hooks/after_turn.py", seed),
                ("hooks/bootstrap.py", seed),
            ],
        );
        pack_plugin_for_publish(&plugin_dir).unwrap();
        std::fs::read_to_string(plugin_dir.join("plugin.toml")).unwrap()
    }

    let a = pack_once(b"identical seed");
    let b = pack_once(b"identical seed");
    assert_eq!(
        a, b,
        "pack output must be byte-identical for identical inputs"
    );
}

// ---- fetch_verified_index serve-stale fallback (#8121) ----
//
// The serve-stale path may serve the disk cache past its TTL when the remote
// signed index is unreachable, but ONLY after re-verifying the cached bytes
// against the cached `.sig` sidecar with the same Ed25519 trust root as the
// remote path. The bad-signature and missing-signature cases are the ones
// that must never silently regress (PR #8121 review, round 2).

/// Env guard that restores the *previous* value of every variable it touched
/// on drop, instead of erasing it (#8058 — an erasing helper disarmed
/// `LIBREFANG_REGISTRY_OFFLINE` for a whole CI job).
#[derive(Default)]
struct RegistryEnvGuard {
    saved: Vec<(&'static str, Option<String>)>,
}

impl RegistryEnvGuard {
    fn set(&mut self, key: &'static str, value: Option<&str>) {
        self.saved.push((key, std::env::var(key).ok()));
        match value {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }
}

impl Drop for RegistryEnvGuard {
    fn drop(&mut self) {
        // SAFETY: runs under the crate-wide ENV_LOCK held by the test.
        unsafe {
            while let Some((k, v)) = self.saved.pop() {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }
}

/// Deterministic Ed25519 signature over `bytes` from a fixed test seed,
/// returning `(pubkey_b64, sig_b64)`.
fn sign_with_test_key(bytes: &[u8]) -> (String, String) {
    let seed: [u8; 32] = core::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(3));
    let sk = ed25519_dalek::SigningKey::from_bytes(&seed);
    let sig = sk.sign(bytes);
    (
        base64::engine::general_purpose::STANDARD.encode(sk.verifying_key().as_bytes()),
        base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
    )
}

/// Backdate a cache file's mtime so the fresh-cache gate treats it as stale.
fn backdate(path: &std::path::Path, secs_ago: u64) {
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open cache file for backdating");
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(secs_ago);
    f.set_times(std::fs::FileTimes::new().set_modified(past))
        .expect("backdate cache mtime");
}

fn serve_stale_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime")
}

#[test]
fn registry_index_serve_stale_refuses_when_remote_fails_and_no_cache() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut guard = RegistryEnvGuard::default();
    let (pub_b64, _) = sign_with_test_key(b"");
    guard.set(
        "LIBREFANG_REGISTRY_INDEX_URL",
        Some("http://127.0.0.1:1/index.json"),
    );
    guard.set(
        "LIBREFANG_REGISTRY_INDEX_SIG_URL",
        Some("http://127.0.0.1:1/index.json.sig"),
    );
    guard.set("LIBREFANG_REGISTRY_PUBKEY", Some(&pub_b64));
    guard.set("LIBREFANG_REGISTRY_VERIFY", None);
    guard.set("LIBREFANG_REGISTRY_NO_CACHE", None);

    let tmp = tempfile::tempdir().unwrap();
    let cache_path = tmp.path().join("index-cache.json");
    let registry = "test/registry-serve-stale-no-cache";

    let client = reqwest::Client::new();
    let result = serve_stale_runtime().block_on(fetch_verified_index_with_cache_path(
        &client,
        registry,
        &cache_path,
    ));

    let err = result.expect_err("remote fail + no cache must be an error");
    assert!(
        err.contains("no cached index"),
        "unexpected error text: {err}"
    );
    assert!(!cache_path.exists(), "failing path must not create a cache");
}

#[test]
fn registry_index_serve_stale_serves_verified_cache_when_remote_fails() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut guard = RegistryEnvGuard::default();
    let tmp = tempfile::tempdir().unwrap();
    let cache_path = tmp.path().join("index-cache.json");

    let index_body = br#"[
        {"name": "echo-memory"},
        {"name": "other-plugin"}
    ]"#;
    std::fs::write(&cache_path, index_body).unwrap();
    backdate(&cache_path, 2 * 3600);
    let (pub_b64, sig_b64) = sign_with_test_key(index_body);
    std::fs::write(registry_cache_sig_path(&cache_path), sig_b64).unwrap();

    guard.set(
        "LIBREFANG_REGISTRY_INDEX_URL",
        Some("http://127.0.0.1:1/index.json"),
    );
    guard.set(
        "LIBREFANG_REGISTRY_INDEX_SIG_URL",
        Some("http://127.0.0.1:1/index.json.sig"),
    );
    guard.set("LIBREFANG_REGISTRY_PUBKEY", Some(&pub_b64));
    guard.set("LIBREFANG_REGISTRY_VERIFY", None);
    guard.set("LIBREFANG_REGISTRY_NO_CACHE", None);

    let client = reqwest::Client::new();
    let result = serve_stale_runtime().block_on(fetch_verified_index_with_cache_path(
        &client,
        "test/registry-serve-stale-hit",
        &cache_path,
    ));

    let entries =
        result.expect("stale verified cache should be served when the remote fetch fails");
    assert!(
        entries
            .iter()
            .any(|e| e.get("name").and_then(|v| v.as_str()) == Some("echo-memory")),
        "expected the cached entry to be served, got: {entries:?}"
    );
}

#[test]
fn registry_index_serve_stale_refuses_cache_with_bad_signature() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut guard = RegistryEnvGuard::default();
    let (pub_b64, _sig_of_real_bytes) = sign_with_test_key(b"the real index bytes");
    let index_body = br#"[{"name": "echo-memory"}]"#;
    let tmp = tempfile::tempdir().unwrap();
    let cache_path = tmp.path().join("index-cache.json");
    std::fs::write(&cache_path, index_body).unwrap();
    backdate(&cache_path, 2 * 3600);
    // Signature over DIFFERENT bytes than what the cache holds — i.e. the
    // cache file was tampered with after being written.
    let (_pub_b64, bad_sig) = sign_with_test_key(b"not the index bytes");
    std::fs::write(registry_cache_sig_path(&cache_path), bad_sig).unwrap();

    guard.set(
        "LIBREFANG_REGISTRY_INDEX_URL",
        Some("http://127.0.0.1:3/index.json"),
    );
    guard.set(
        "LIBREFANG_REGISTRY_INDEX_SIG_URL",
        Some("http://127.0.0.1:3/index.json.sig"),
    );
    guard.set("LIBREFANG_REGISTRY_PUBKEY", Some(&pub_b64));
    guard.set("LIBREFANG_REGISTRY_VERIFY", None);
    guard.set("LIBREFANG_REGISTRY_NO_CACHE", None);

    let client = reqwest::Client::new();
    let result = serve_stale_runtime().block_on(fetch_verified_index_with_cache_path(
        &client,
        "test/registry-serve-stale-bad-sig",
        &cache_path,
    ));

    let err = result.expect_err("tampered cached index must not be served");
    assert!(
        err.contains("cached index signature verification failed"),
        "unexpected error text: {err}"
    );
}

#[test]
fn registry_index_serve_stale_refuses_cache_without_signature_sidecar() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut guard = RegistryEnvGuard::default();
    let (pub_b64, _) = sign_with_test_key(b"");
    let index_body = br#"[{"name": "echo-memory"}]"#;
    let tmp = tempfile::tempdir().unwrap();
    let cache_path = tmp.path().join("index-cache.json");
    std::fs::write(&cache_path, index_body).unwrap();
    backdate(&cache_path, 2 * 3600);
    // Deliberately NO `.sig` sidecar next to the cache: a cache written by a
    // daemon whose verify step was disabled (or a pre-sidecar daemon) must
    // not be servable stale once verification is back on — the bytes on disk
    // were never proven to be signature-verified.
    assert!(!registry_cache_sig_path(&cache_path).exists());

    guard.set(
        "LIBREFANG_REGISTRY_INDEX_URL",
        Some("http://127.0.0.1:1/index.json"),
    );
    guard.set(
        "LIBREFANG_REGISTRY_INDEX_SIG_URL",
        Some("http://127.0.0.1:1/index.json.sig"),
    );
    guard.set("LIBREFANG_REGISTRY_PUBKEY", Some(&pub_b64));
    guard.set("LIBREFANG_REGISTRY_VERIFY", None);
    guard.set("LIBREFANG_REGISTRY_NO_CACHE", None);

    let client = reqwest::Client::new();
    let result = serve_stale_runtime().block_on(fetch_verified_index_with_cache_path(
        &client,
        "test/registry-serve-stale-no-sig",
        &cache_path,
    ));

    let err = result.expect_err("cache without a verified signature must not be served stale");
    assert!(
        err.contains("cached signature"),
        "unexpected error text: {err}"
    );
    assert!(
        err.contains("missing or unreadable"),
        "unexpected error text: {err}"
    );
}

// ── /api/plugins/doctor runtime probes (#8142) ─────────────────────────────

/// The reported table covers every runtime `PluginRuntime::all()` declares, in that exact order.
///
/// Load-bearing because the probes now run concurrently: joining the handles out of order, or collecting from a `HashMap`, would make the endpoint's output vary between calls for an unchanged host — the #3298 problem, and also the thing that would make the `runtime` → availability index in `run_doctor` line up with the wrong entry.
#[test]
fn doctor_runtime_table_is_complete_and_in_declaration_order() {
    use crate::plugin_runtime::PluginRuntime;

    let report = run_doctor();
    let expected: Vec<String> = PluginRuntime::all()
        .iter()
        .map(|r| r.label().to_string())
        .collect();
    let actual: Vec<String> = report.runtimes.iter().map(|s| s.runtime.clone()).collect();
    assert_eq!(
        actual, expected,
        "the probe table must list every declared runtime in declaration order"
    );
}

/// Two calls in a row must agree, and the second must be served from the cache rather than re-probing.
///
/// The timing assertion is deliberately loose — it only has to separate "did not spawn ~12 subprocesses" from "did".
/// A cold call spawns one process per runtime (three for Python); the cached call does no I/O at all, so the gap is orders of magnitude rather than a few percent.
#[test]
fn doctor_runtime_probes_are_cached_between_calls() {
    // Warm the cache and measure the cached read, not the cold one: another
    // test in this binary may already have populated it, so timing the first
    // call here would be measuring someone else's state.
    let first = run_doctor();
    let began = std::time::Instant::now();
    let second = run_doctor();
    let cached_elapsed = began.elapsed();

    let names_first: Vec<_> = first.runtimes.iter().map(|s| &s.runtime).collect();
    let names_second: Vec<_> = second.runtimes.iter().map(|s| &s.runtime).collect();
    assert_eq!(
        names_first, names_second,
        "a cached read must return the same table"
    );
    assert!(
        cached_elapsed < std::time::Duration::from_millis(500),
        "a cached probe read must not spawn subprocesses; took {cached_elapsed:?}"
    );
}

/// The plugin list is *not* cached alongside the probe table, so a plugin installed between two calls shows up immediately.
///
/// This is the half of the caching decision that could silently regress: it would be tempting to cache the whole `DoctorReport`, and nothing else in the suite would notice.
#[test]
fn doctor_reflects_a_newly_written_plugin_without_waiting_for_the_probe_ttl() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let prev_home = std::env::var_os("LIBREFANG_HOME");
    std::env::set_var("LIBREFANG_HOME", tmp.path());

    // Prime the probe cache while the plugins dir is empty.
    let before = run_doctor();
    let had = before
        .plugins
        .iter()
        .any(|p| p.name == "doctor-cache-probe");
    assert!(!had, "fixture name must not pre-exist");

    let plugin_dir = plugins_dir().join("doctor-cache-probe");
    std::fs::create_dir_all(plugin_dir.join("hooks")).unwrap();
    std::fs::write(
        plugin_dir.join("plugin.toml"),
        "name = \"doctor-cache-probe\"\nversion = \"0.1.0\"\ndescription = \"fixture\"\n",
    )
    .unwrap();

    let after = run_doctor();
    let now_listed = after.plugins.iter().any(|p| p.name == "doctor-cache-probe");

    match prev_home {
        Some(v) => std::env::set_var("LIBREFANG_HOME", v),
        None => std::env::remove_var("LIBREFANG_HOME"),
    }

    assert!(
        now_listed,
        "the plugin list must be re-read on every call, not cached with the probe table"
    );
}

// Package managers run the plugin author's lifecycle scripts, so the install command must not inherit the vault key, provider keys or channel tokens.
#[test]
fn dependency_install_env_drops_inherited_secrets_and_keeps_the_rest() {
    let mut cmd = tokio::process::Command::new("true");
    let inherited = [
        "PATH",
        "HOME",
        "HTTPS_PROXY",
        "LIBREFANG_VAULT_KEY",
        "ANTHROPIC_API_KEY",
        "SLACK_BOT_TOKEN",
    ]
    .map(std::ffi::OsString::from);
    scrub_secret_env(&mut cmd, inherited);
    let removed: Vec<String> = cmd
        .as_std()
        .get_envs()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        removed,
        [
            "ANTHROPIC_API_KEY",
            "LIBREFANG_VAULT_KEY",
            "SLACK_BOT_TOKEN"
        ]
    );
}

// A stalled clone or install used to hold the request open forever; the deadline must kill it and report why.
#[cfg(unix)]
#[tokio::test]
async fn output_with_deadline_kills_a_command_that_overruns() {
    let mut cmd = tokio::process::Command::new("sleep");
    cmd.arg("30");
    let started = std::time::Instant::now();
    let err = output_with_deadline(&mut cmd, std::time::Duration::from_millis(200), "sleep")
        .await
        .unwrap_err();
    assert!(err.contains("did not finish within"), "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}
