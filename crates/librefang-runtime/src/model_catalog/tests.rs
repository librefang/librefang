use super::*;
use crate::provider_health::DiscoveredModelInfo;

fn test_catalog() -> ModelCatalog {
    let home = crate::registry_sync::resolve_home_dir_for_tests();
    ModelCatalog::new(&home)
}

/// Wrap raw catalog TOML as a [`CatalogSource`] for `from_sources`.
fn source(content: &str, is_custom: bool) -> CatalogSource {
    CatalogSource {
        content: content.to_string(),
        is_custom,
        origin: "<test>".to_string(),
    }
}

/// Convert plain name strings to minimal `DiscoveredModelInfo` for tests
/// that don't need to exercise capability inference.
fn names_to_info(names: &[&str]) -> Vec<DiscoveredModelInfo> {
    names
        .iter()
        .copied()
        .map(DiscoveredModelInfo::bare)
        .collect()
}

#[test]
fn test_catalog_has_models() {
    let catalog = test_catalog();
    assert!(catalog.list_models().len() >= 30);
}

/// Mirrors the pre-refactor `catalog_sync::test_alias_catalog_parse` —
/// keeps direct coverage of `AliasesCatalogFile` deserialization, which
/// is now only consumed here in `model_catalog`.
#[test]
fn test_aliases_catalog_parse() {
    // Pure parser test — alias names and target ids are placeholders so
    // the assertions don't have to track whatever the registry's
    // canonical Sonnet / GPT ids happen to be this week.
    let toml_str = r#"
[aliases]
my-alias = "canonical-target-one"
other-alias = "canonical-target-two"
"#;
    let file: librefang_types::model_catalog::AliasesCatalogFile =
        toml::from_str(toml_str).unwrap();
    assert_eq!(file.aliases.len(), 2);
    assert_eq!(file.aliases["my-alias"], "canonical-target-one");
    assert_eq!(file.aliases["other-alias"], "canonical-target-two");
}

/// P2 regression: when registry classification is unavailable
/// (registry dir unreadable or missing), every provider must fall back
/// to is_custom=false so the dashboard does not re-enable the misleading
/// delete button on built-ins.
#[test]
fn test_is_custom_safe_fallback_on_missing_registry() {
    let tmp = tempfile::tempdir().unwrap();
    let providers_dir = tmp.path().join("providers");
    std::fs::create_dir_all(&providers_dir).unwrap();
    std::fs::write(
        providers_dir.join("acme.toml"),
        r#"[provider]
id = "acme"
display_name = "Acme"
api_key_env = "ACME_API_KEY"
base_url = "https://acme.test"
"#,
    )
    .unwrap();

    // Case 1: registry dir argument is None → classification skipped.
    let catalog = ModelCatalog::new_from_dir_with_registry(&providers_dir, None);
    assert!(
        !catalog.list_providers().iter().any(|p| p.is_custom),
        "is_custom must be false when no registry dir is supplied"
    );

    // Case 2: registry dir points to a nonexistent path → read_dir
    // fails, classification must degrade to false (not true).
    let missing_registry = tmp.path().join("nonexistent-registry");
    let catalog = ModelCatalog::new_from_dir_with_registry(&providers_dir, Some(&missing_registry));
    assert!(
        !catalog.list_providers().iter().any(|p| p.is_custom),
        "is_custom must be false when registry read_dir fails"
    );

    // Case 3: registry dir exists and does NOT contain acme.toml →
    // acme is correctly flagged custom.
    let registry_dir = tmp.path().join("registry");
    std::fs::create_dir_all(&registry_dir).unwrap();
    let catalog = ModelCatalog::new_from_dir_with_registry(&providers_dir, Some(&registry_dir));
    assert!(
        catalog
            .list_providers()
            .iter()
            .any(|p| p.id == "acme" && p.is_custom),
        "acme must be flagged custom when registry dir exists but does not list it"
    );

    // Case 4: registry dir lists acme.toml → acme is a built-in.
    std::fs::write(
        registry_dir.join("acme.toml"),
        r#"[provider]
id = "acme"
"#,
    )
    .unwrap();
    let catalog = ModelCatalog::new_from_dir_with_registry(&providers_dir, Some(&registry_dir));
    assert!(
        catalog
            .list_providers()
            .iter()
            .any(|p| p.id == "acme" && !p.is_custom),
        "acme must NOT be flagged custom when registry dir lists it"
    );
}

#[test]
fn test_catalog_has_providers() {
    let catalog = test_catalog();
    assert!(catalog.list_providers().len() >= 40);
}

#[test]
fn test_find_model_by_id() {
    let catalog = test_catalog();
    let entry = catalog.find_model("claude-sonnet-4-6").unwrap();
    assert_eq!(entry.display_name, "Claude Sonnet 4.6");
    assert_eq!(entry.provider, "anthropic");
    assert_eq!(entry.tier, ModelTier::Smart);
}

#[test]
fn test_find_model_by_alias() {
    let catalog = test_catalog();
    let entry = catalog.find_model("sonnet").unwrap();
    assert_eq!(entry.id, "claude-sonnet-4-6");
}

#[test]
fn test_find_model_case_insensitive() {
    let catalog = test_catalog();
    assert!(catalog.find_model("Claude-Sonnet-4-6").is_some());
    assert!(catalog.find_model("SONNET").is_some());
}

#[test]
fn test_find_model_not_found() {
    let catalog = test_catalog();
    assert!(catalog.find_model("nonexistent-model").is_none());
}

/// `find_model_for_provider` must filter by provider so the same model
/// id under different providers (which can differ in `context_window`)
/// resolves to the right entry. The test catalog has
/// `claude-sonnet-4-6` only under `anthropic`, so a copilot
/// lookup of the same id must miss.
#[test]
fn test_find_model_for_provider_filters_by_provider() {
    let catalog = test_catalog();
    assert!(
        catalog
            .find_model_for_provider("anthropic", "claude-sonnet-4-6")
            .is_some(),
        "anthropic catalog hit expected"
    );
    assert!(
        catalog
            .find_model_for_provider("copilot", "claude-sonnet-4-6")
            .is_none(),
        "no copilot entry for the anthropic id should exist",
    );
}

/// Empty `provider` arg disables filtering and behaves like
/// `find_model`. Useful when the agent's manifest has no provider
/// configured (e.g. fresh install before any provider key is set).
#[test]
fn test_find_model_for_provider_empty_provider_falls_back() {
    let catalog = test_catalog();
    let via_filtered = catalog
        .find_model_for_provider("", "claude-sonnet-4-6")
        .expect("empty provider should match anyway");
    let via_unfiltered = catalog
        .find_model("claude-sonnet-4-6")
        .expect("unfiltered match");
    assert_eq!(via_filtered.id, via_unfiltered.id);
}

/// Provider matching is case-insensitive — registries sometimes
/// store providers as `Anthropic` while manifests use `anthropic`.
#[test]
fn test_find_model_for_provider_case_insensitive_provider() {
    let catalog = test_catalog();
    assert!(catalog
        .find_model_for_provider("ANTHROPIC", "claude-sonnet-4-6")
        .is_some(),);
}

/// Alias resolution is also provider-scoped: `"sonnet"` must resolve
/// to the anthropic entry under `provider="anthropic"`, but a query
/// against an unrelated provider with the same alias must miss.
#[test]
fn test_find_model_for_provider_alias_is_scoped() {
    let catalog = test_catalog();
    let r = catalog
        .find_model_for_provider("anthropic", "sonnet")
        .expect("alias under anthropic");
    assert_eq!(r.id, "claude-sonnet-4-6");
    assert!(
        catalog
            .find_model_for_provider("openai", "sonnet")
            .is_none(),
        "alias must not leak across providers",
    );
}

/// #8616 review (R1): a failover must not borrow a same-id entry from another
/// provider. The catalog has only `openai:m`; `find_model_for_manifest`'s
/// provider-blind tail returns it for `customgw:m`, which is why the failover
/// resolver uses the strict lookup instead.
#[test]
fn test_find_model_for_failover_is_strictly_provider_scoped() {
    let catalog = ModelCatalog::from_entries(
        vec![ModelCatalogEntry {
            id: "m".to_string(),
            display_name: "M".to_string(),
            provider: "openai".to_string(),
            tier: ModelTier::Smart,
            context_window: 128_000,
            max_output_tokens: 8_192,
            supported_efforts: vec!["low".to_string(), "xhigh".to_string()],
            ..Default::default()
        }],
        vec![],
    );

    // Documents the leak the strict lookup exists to prevent.
    assert_eq!(
        catalog
            .find_model_for_manifest("customgw", "m")
            .map(|e| e.provider.as_str()),
        Some("openai"),
        "the manifest lookup is provider-blind by design; do not use it for failover"
    );

    // Strict: exact provider+model resolves, a provider miss is undeclared.
    assert_eq!(
        catalog
            .find_model_for_failover("openai", "m")
            .map(|e| e.id.as_str()),
        Some("m")
    );
    assert!(
        catalog.find_model_for_failover("customgw", "m").is_none(),
        "a provider miss must not borrow another provider's entry"
    );
    // An empty provider cannot be scoped and keeps the legacy match.
    assert!(catalog.find_model_for_failover("", "m").is_some());
}

/// #8616 review: the failover resolver canonicalises a provider alias before
/// the lookup, so an agent configured as `codex` sees the policy declared on
/// the `openai` entry instead of silently coercing as undeclared.
#[test]
fn test_failover_resolver_matches_an_alias_to_the_canonical_provider() {
    let mut catalog = ModelCatalog::from_entries(
        vec![ModelCatalogEntry {
            id: "m".to_string(),
            display_name: "M".to_string(),
            provider: "openai".to_string(),
            tier: ModelTier::Smart,
            context_window: 128_000,
            max_output_tokens: 8_192,
            ..Default::default()
        }],
        vec![],
    );
    catalog.set_overrides(
        "openai:m".to_string(),
        ModelOverrides {
            supported_efforts: Some(vec!["max".to_string()]),
            ..Default::default()
        },
    );
    let resolver = ModelCatalog::failover_reasoning_resolver(std::sync::Arc::new(catalog));
    let (policy, _) = resolver("codex", "m");
    assert_eq!(policy.supported_efforts, vec!["max"]);
    let (mixed_case, _) = resolver("Codex", "m");
    assert_eq!(
        mixed_case.supported_efforts,
        vec!["max"],
        "provider aliases are case-insensitive like the lookup itself"
    );

    let (unknown, _) = resolver("customgw", "m");
    assert!(
        unknown.supported_efforts.is_empty(),
        "a provider miss is still undeclared"
    );
}

/// The `{provider}/{model}` id form is still reconciled, so catalogs that key
/// prefixed ids (OpenRouter) resolve under the strict lookup too.
#[test]
fn test_find_model_for_failover_reconciles_a_prefixed_catalog_id() {
    let catalog = ModelCatalog::from_entries(
        vec![ModelCatalogEntry {
            id: "openrouter/tencent/hy3:free".to_string(),
            display_name: "Tencent HY3 (free)".to_string(),
            provider: "openrouter".to_string(),
            tier: ModelTier::Smart,
            context_window: 262_144,
            ..Default::default()
        }],
        vec![],
    );

    assert_eq!(
        catalog
            .find_model_for_failover("openrouter", "tencent/hy3:free")
            .map(|e| e.context_window),
        Some(262_144)
    );
    assert!(catalog
        .find_model_for_failover("openrouter", "openrouter/tencent/hy3:free")
        .is_some());
    assert!(catalog
        .find_model_for_failover("othergw", "tencent/hy3:free")
        .is_none());
}

/// #6423: OpenRouter live catalog entries are keyed `openrouter/{raw_id}`, but
/// the dashboard model-picker (`set_agent_model`) strips the `{provider}/`
/// prefix before persisting the manifest model. `find_model_for_manifest` must
/// reconcile the two so a bare manifest model still resolves the prefixed
/// catalog entry — otherwise the caller falls back to the 8192
/// unknown-model window (the wrong context denominator this report describes).
#[test]
fn test_find_model_for_manifest_reconciles_openrouter_prefix() {
    let catalog = ModelCatalog::from_entries(
        vec![
            ModelCatalogEntry {
                id: "openrouter/tencent/hy3:free".to_string(),
                display_name: "Tencent HY3 (free)".to_string(),
                provider: "openrouter".to_string(),
                tier: ModelTier::Smart,
                context_window: 262_144,
                ..Default::default()
            },
            ModelCatalogEntry {
                id: "claude-sonnet-4-6".to_string(),
                display_name: "Claude Sonnet 4.6".to_string(),
                provider: "anthropic".to_string(),
                tier: ModelTier::Smart,
                context_window: 200_000,
                ..Default::default()
            },
        ],
        vec![],
    );

    // Documents the bug: the old provider-blind lookup misses the prefixed id.
    assert!(
        catalog.find_model("tencent/hy3:free").is_none(),
        "provider-blind find_model must miss the openrouter/-prefixed id",
    );

    // The fix — bare manifest model + provider resolves the prefixed entry.
    let bare = catalog
        .find_model_for_manifest("openrouter", "tencent/hy3:free")
        .expect("bare OpenRouter manifest model must resolve");
    assert_eq!(bare.context_window, 262_144);

    // Already-prefixed manifest model (boot auto-detect) resolves too.
    let prefixed = catalog
        .find_model_for_manifest("openrouter", "openrouter/tencent/hy3:free")
        .expect("prefixed OpenRouter manifest model must resolve");
    assert_eq!(prefixed.context_window, 262_144);

    // A provider whose catalog ids are NOT prefixed still resolves (pass 1).
    let anthropic = catalog
        .find_model_for_manifest("anthropic", "claude-sonnet-4-6")
        .expect("non-prefixed provider must resolve exactly");
    assert_eq!(anthropic.context_window, 200_000);

    // Empty provider falls back to the provider-blind path.
    assert!(catalog
        .find_model_for_manifest("", "claude-sonnet-4-6")
        .is_some());

    // A genuinely-unknown model still misses, so callers keep their
    // conservative fallback instead of binding to a wrong entry.
    assert!(catalog
        .find_model_for_manifest("openrouter", "does/not-exist")
        .is_none());

    // Cross-provider guard: the openrouter entry must not resolve under a
    // different provider even via the re-qualified prefix path.
    assert!(catalog
        .find_model_for_manifest("anthropic", "tencent/hy3:free")
        .is_none());
}

#[test]
fn test_resolve_alias() {
    let catalog = test_catalog();
    assert_eq!(catalog.resolve_alias("sonnet"), Some("claude-sonnet-4-6"));
    assert_eq!(
        catalog.resolve_alias("haiku"),
        Some("claude-haiku-4-5-20251001")
    );
    assert!(catalog.resolve_alias("nonexistent").is_none());
}

#[test]
fn test_models_by_provider() {
    let catalog = test_catalog();
    let anthropic = catalog.models_by_provider("anthropic");
    assert!(!anthropic.is_empty());
    assert!(anthropic.iter().all(|m| m.provider == "anthropic"));
}

#[test]
fn test_models_by_tier() {
    let catalog = test_catalog();
    let frontier = catalog.models_by_tier(ModelTier::Frontier);
    assert!(frontier.len() >= 3); // At least opus, gpt-4.1, gemini-2.5-pro
    assert!(frontier.iter().all(|m| m.tier == ModelTier::Frontier));
}

#[test]
fn test_pricing_lookup() {
    let catalog = test_catalog();
    let (input, output) = catalog.pricing("claude-sonnet-4-6").unwrap();
    assert!((input - 3.0).abs() < 0.001);
    assert!((output - 15.0).abs() < 0.001);
}

#[test]
fn test_pricing_via_alias() {
    let catalog = test_catalog();
    let (input, output) = catalog.pricing("sonnet").unwrap();
    assert!((input - 3.0).abs() < 0.001);
    assert!((output - 15.0).abs() < 0.001);
}

#[test]
fn test_pricing_not_found() {
    let catalog = test_catalog();
    assert!(catalog.pricing("nonexistent").is_none());
}

#[test]
fn test_detect_auth_local_providers() {
    let mut catalog = test_catalog();
    catalog.detect_auth();
    // Local providers should be NotRequired
    let ollama = catalog.get_provider("ollama").unwrap();
    assert_eq!(ollama.auth_status, AuthStatus::NotRequired);
    let vllm = catalog.get_provider("vllm").unwrap();
    assert_eq!(vllm.auth_status, AuthStatus::NotRequired);
}

// Env-touching tests share the crate-wide lock: module-scope statics were the earlier bug at test scope (two disjoint mutexes = no mutual exclusion), and the same failure recurred one level up, across modules — see test_env.rs.
use crate::test_env::ENV_LOCK;

/// Regression: a CLI login must NOT auto-configure the corresponding API
/// provider. `anthropic` / `openai` / `gemini` / `qwen` only light up
/// when the user sets their own API key. CLI logins surface via their
/// dedicated provider entries (`claude-code`, `codex-cli`, etc.).
///
/// This test runs with no provider API-key env vars set, so every
/// API provider should report `Missing`. We only assert on the four
/// providers that previously borrowed CLI credentials — the others
/// are naturally Missing.
#[test]
fn detect_auth_does_not_promote_api_providers_from_cli_login() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let preserved: Vec<(&str, Option<String>)> = [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "QWEN_API_KEY",
        "DASHSCOPE_API_KEY",
    ]
    .iter()
    .map(|k| (*k, std::env::var(k).ok()))
    .collect();
    for (k, _) in &preserved {
        // SAFETY: single-threaded section guarded by ENV_LOCK.
        unsafe { std::env::remove_var(k) };
    }

    let mut catalog = test_catalog();
    catalog.detect_auth();

    for id in ["anthropic", "openai", "gemini", "qwen"] {
        let p = catalog.get_provider(id).unwrap();
        assert_eq!(
            p.auth_status,
            AuthStatus::Missing,
            "{id} must be Missing when no API key is set, regardless of CLI login"
        );
    }

    for (k, v) in preserved {
        // SAFETY: single-threaded section guarded by ENV_LOCK.
        unsafe {
            if let Some(val) = v {
                std::env::set_var(k, val);
            } else {
                std::env::remove_var(k);
            }
        }
    }
}

/// `GOOGLE_API_KEY` remains a recognised alias for `GEMINI_API_KEY`
/// (officially documented by Google AI Studio as equivalent). Setting
/// it should promote Gemini to AutoDetected — this is a real API key
/// the user typed, not a CLI-credential borrow.
#[test]
fn google_api_key_alias_still_recognised_for_gemini() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let prev_gemini = std::env::var("GEMINI_API_KEY").ok();
    let prev_google = std::env::var("GOOGLE_API_KEY").ok();
    // SAFETY: single-threaded section guarded by ENV_LOCK.
    unsafe {
        std::env::remove_var("GEMINI_API_KEY");
        std::env::set_var("GOOGLE_API_KEY", "test-alias-key");
    }

    let mut catalog = test_catalog();
    catalog.detect_auth();
    let gemini = catalog.get_provider("gemini").unwrap();
    assert_eq!(gemini.auth_status, AuthStatus::AutoDetected);

    // SAFETY: single-threaded section guarded by ENV_LOCK.
    unsafe {
        if let Some(v) = prev_gemini {
            std::env::set_var("GEMINI_API_KEY", v);
        } else {
            std::env::remove_var("GEMINI_API_KEY");
        }
        if let Some(v) = prev_google {
            std::env::set_var("GOOGLE_API_KEY", v);
        } else {
            std::env::remove_var("GOOGLE_API_KEY");
        }
    }
}

/// A key the daemon inherited from its environment must not undo a removal.
///
/// `delete_provider_key` unsets the variable in the daemon's own process, but
/// it cannot unset one exported by a shell profile, a systemd unit or a Docker
/// `-e`: the next boot inherits it again. Before this guard, `detect_auth`
/// promoted the provider straight back to `Configured`, which is the
/// "it came back on its own" report — and after the Providers page learned to
/// hide suppressed entries, it came back invisibly, still feeding
/// `GET /api/models` and the agent model picker.
#[test]
fn detect_auth_does_not_promote_a_suppressed_provider_from_an_inherited_key() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Ask the catalog which provider and which variable rather than assuming
    // a name — the registry owns that mapping and it is not this test's
    // subject. `gemini` is excluded because its alias path is already covered
    // separately and would confuse a failure here.
    let mut catalog = test_catalog();
    let (id, key_env) = catalog
        .list_providers()
        .iter()
        .find(|p| {
            p.key_required
                && !p.api_key_env.is_empty()
                && p.api_key_env != "GITHUB_TOKEN"
                && p.id != "gemini"
        })
        .map(|p| (p.id.clone(), p.api_key_env.clone()))
        .expect("the registry must ship at least one key_required provider");

    let prev = std::env::var(&key_env).ok();
    // SAFETY: single-threaded section guarded by ENV_LOCK.
    unsafe { std::env::set_var(&key_env, "inherited-from-the-environment") };

    catalog.detect_auth();
    assert_eq!(
        catalog.get_provider(&id).unwrap().auth_status,
        AuthStatus::Configured,
        "sanity: {key_env} alone configures {id}",
    );

    catalog.suppress_provider(&id);
    catalog.detect_auth();
    assert_eq!(
        catalog.get_provider(&id).unwrap().auth_status,
        AuthStatus::Missing,
        "a suppressed provider stays removed even with its key still in the environment",
    );

    // SAFETY: single-threaded section guarded by ENV_LOCK.
    unsafe {
        if let Some(v) = prev {
            std::env::set_var(&key_env, v);
        } else {
            std::env::remove_var(&key_env);
        }
    }
}

/// The validation task has two branches that write auth status, and the
/// OpenRouter one runs on every normal pass because `probe_api_key` fetches
/// that model list unauthenticated. Excluding suppressed providers from the
/// work list is what covers both branches at once.
#[test]
fn providers_needing_validation_skips_suppressed_providers() {
    let mut catalog = test_catalog();
    catalog.set_provider_auth_status("openai", AuthStatus::Configured);
    catalog.set_provider_auth_status("openrouter", AuthStatus::Configured);

    let before: Vec<String> = catalog
        .providers_needing_validation()
        .into_iter()
        .map(|(id, _, _)| id)
        .collect();
    assert!(before.contains(&"openrouter".to_string()));

    catalog.suppress_provider("openrouter");

    let after: Vec<String> = catalog
        .providers_needing_validation()
        .into_iter()
        .map(|(id, _, _)| id)
        .collect();
    assert!(
        !after.contains(&"openrouter".to_string()),
        "a suppressed provider must not be handed to background key validation",
    );
    assert!(
        after.contains(&"openai".to_string()),
        "and the rest of the work list is untouched",
    );
}

/// Regression for #4803: pressing "remove key" on a CLI provider
/// (claude-code, codex-cli, gemini-cli, qwen-code) calls
/// `suppress_provider` + `detect_auth`. Pre-fix `detect_auth` ignored
/// suppression for CLI providers and re-detected them as Configured
/// whenever the CLI binary was on PATH, so the provider never left
/// the configured grid. The fix routes suppression through the CLI
/// branch.
#[test]
fn detect_auth_respects_suppression_for_cli_providers() {
    let mut catalog = test_catalog();
    // Whatever the host machine reports for these CLIs is fine — the
    // assertion is that suppression dominates the auto-detection.
    catalog.suppress_provider("claude-code");
    catalog.suppress_provider("codex-cli");
    catalog.detect_auth();

    let claude = catalog.get_provider("claude-code").unwrap();
    assert_eq!(
        claude.auth_status,
        AuthStatus::Missing,
        "suppressed CLI provider must be Missing regardless of binary presence"
    );
    let codex = catalog.get_provider("codex-cli").unwrap();
    assert_eq!(codex.auth_status, AuthStatus::Missing);

    // A non-suppressed CLI provider is unaffected — proves we did not
    // break the auto-detect path for the unsuppressed case.
    let gemini_cli = catalog.get_provider("gemini-cli").unwrap();
    assert!(matches!(
        gemini_cli.auth_status,
        AuthStatus::Configured | AuthStatus::CliNotInstalled
    ));
}

/// Regression for #4803: pressing "remove key" on a local HTTP provider
/// (ollama, vllm, lmstudio, lemonade) similarly suppressed it but
/// `detect_auth` set it back to NotRequired on the next call, so the
/// provider never left the configured grid.
#[test]
fn detect_auth_respects_suppression_for_local_providers() {
    let mut catalog = test_catalog();
    catalog.suppress_provider("ollama");
    catalog.detect_auth();

    let ollama = catalog.get_provider("ollama").unwrap();
    assert_eq!(
        ollama.auth_status,
        AuthStatus::Missing,
        "suppressed local provider must be Missing instead of NotRequired"
    );

    // Un-suppressing restores the local default. This mirrors the
    // `set_provider_url` re-enable path in the API layer.
    catalog.unsuppress_provider("ollama");
    catalog.detect_auth();
    let ollama = catalog.get_provider("ollama").unwrap();
    assert_eq!(ollama.auth_status, AuthStatus::NotRequired);
}

/// `is_suppressed` reflects `suppress_provider` / `unsuppress_provider`
/// without going through `detect_auth`. This is the accessor the
/// `probe_and_update_local_provider` gate (#4803 follow-up) reads to
/// decide whether a probe write should be skipped, so a regression in
/// the lookup primitive would silently re-introduce the bug where
/// user-triggered Test on a suppressed provider re-flipped the catalog.
#[test]
fn is_suppressed_reflects_set_membership() {
    let mut catalog = test_catalog();
    assert!(!catalog.is_suppressed("ollama"));
    catalog.suppress_provider("ollama");
    assert!(catalog.is_suppressed("ollama"));
    catalog.unsuppress_provider("ollama");
    assert!(!catalog.is_suppressed("ollama"));
    // Unknown id is just not-in-set, not a panic.
    assert!(!catalog.is_suppressed("__no_such_provider__"));
}

/// Regression for the #4803 follow-up — the periodic probe loop must
/// not re-promote a suppressed local provider. Pre-fix the filter in
/// `probe_all_local_providers_once` only checked `is_local_provider`
/// plus non-empty `base_url`, so an ollama row that the user had
/// hidden via "remove key" would still be polled every ~60 s and
/// have its `auth_status` overwritten with `NotRequired` /
/// `LocalOffline` via `set_provider_auth_status` (which bypasses
/// `detect_auth`). The fix routes the filter through
/// `local_provider_probe_targets`, which excludes suppressed
/// providers up front.
#[test]
fn local_provider_probe_targets_excludes_suppressed_providers() {
    let mut catalog = test_catalog();
    let baseline = catalog.local_provider_probe_targets();
    assert!(
        baseline.iter().any(|(id, _)| id == "ollama"),
        "ollama must be a probe target by default — sanity-check the seed catalog: {baseline:?}"
    );

    catalog.suppress_provider("ollama");
    let filtered = catalog.local_provider_probe_targets();
    assert!(
        !filtered.iter().any(|(id, _)| id == "ollama"),
        "suppressed local provider must be excluded from probe targets: {filtered:?}"
    );

    // Other local providers (e.g. vllm, lmstudio) stay in the list —
    // suppression is per-provider, not a global kill switch.
    for (id, _) in &baseline {
        if id != "ollama" {
            assert!(
                filtered.iter().any(|(fid, _)| fid == id),
                "non-suppressed local provider {id} must survive the filter"
            );
        }
    }

    catalog.unsuppress_provider("ollama");
    let restored = catalog.local_provider_probe_targets();
    assert!(
        restored.iter().any(|(id, _)| id == "ollama"),
        "un-suppressing must restore ollama as a probe target"
    );
}

/// #6702: a custom OpenAI-compatible provider joins the periodic probe loop
/// once it opts in, and drops back out when the operator turns it off. Before
/// the flag existed, `local_provider_probe_targets` filtered on the hard-coded
/// `ollama | vllm | lmstudio | lemonade` id list, so a self-hosted endpoint
/// registered under any other id was never polled and its model list stayed
/// empty forever.
#[test]
fn local_provider_probe_targets_includes_opted_in_custom_providers() {
    let mut catalog = test_catalog();
    // A custom entry created the ordinary way — via a base-URL override.
    catalog.set_provider_url("acme-vllm", "http://gpu-box:4000/v1");
    assert!(
        !catalog
            .local_provider_probe_targets()
            .iter()
            .any(|(id, _)| id == "acme-vllm"),
        "a custom provider stays out of the probe loop until it opts in"
    );

    assert!(catalog.set_provider_discover_preference("acme-vllm", true));
    let targets = catalog.local_provider_probe_targets();
    assert!(
        targets
            .iter()
            .any(|(id, url)| id == "acme-vllm" && url == "http://gpu-box:4000/v1"),
        "an opted-in custom provider must be probed with its own base URL: {targets:?}"
    );
    assert!(
        targets.iter().any(|(id, _)| id == "ollama"),
        "the built-in local ids keep their place in the list: {targets:?}"
    );

    // Suppression still wins over the opt-in — the #4803 invariant must hold
    // for the new entry class too, or "remove key" would be undone by the
    // next probe tick.
    catalog.suppress_provider("acme-vllm");
    assert!(
        !catalog
            .local_provider_probe_targets()
            .iter()
            .any(|(id, _)| id == "acme-vllm"),
        "a suppressed provider is never probed, opted in or not"
    );
    catalog.unsuppress_provider("acme-vllm");

    assert!(catalog.set_provider_discover_preference("acme-vllm", false));
    assert!(
        !catalog
            .local_provider_probe_targets()
            .iter()
            .any(|(id, _)| id == "acme-vllm"),
        "opting back out removes the provider from the probe loop"
    );

    assert!(
        !catalog.set_provider_discover_preference("__no_such_provider__", true),
        "an unknown id reports failure so the API can answer 404"
    );
}

#[test]
fn test_available_models_includes_local() {
    let mut catalog = test_catalog();
    catalog.detect_auth();
    let available = catalog.available_models();
    // Local providers (ollama, vllm, lmstudio) should always be available
    assert!(available.iter().any(|m| m.provider == "ollama"));
}

fn openrouter_test_catalog() -> ModelCatalog {
    let provider = ProviderInfo {
        id: "openrouter".to_string(),
        display_name: "OpenRouter".to_string(),
        api_key_env: "OPENROUTER_API_KEY".to_string(),
        base_url: "https://openrouter.ai/api/v1".to_string(),
        auth_status: AuthStatus::ValidatedKey,
        ..ProviderInfo::default()
    };
    let model = |id: &str, tier| ModelCatalogEntry {
        id: id.to_string(),
        display_name: id.to_string(),
        provider: "openrouter".to_string(),
        tier,
        context_window: 32_768,
        max_output_tokens: 4_096,
        supports_streaming: true,
        ..ModelCatalogEntry::default()
    };
    ModelCatalog::from_entries(
        vec![
            model("openrouter/qwen/deprecated:free", ModelTier::Balanced),
            model("openrouter/acme/paid", ModelTier::Smart),
            model("openrouter/user/pinned", ModelTier::Custom),
        ],
        vec![provider],
    )
}

#[test]
fn openrouter_live_parser_maps_metadata() {
    let body = serde_json::json!({
        "data": [{
            "id": "acme/current:free",
            "name": "Current Free",
            "context_length": 200000,
            "pricing": {
                "prompt": "0.00000025",
                "completion": "0.000001"
            },
            "architecture": {
                "input_modalities": ["text", "image"]
            },
            "supported_parameters": ["tools", "reasoning"],
            "top_provider": {
                "max_completion_tokens": 12000
            }
        }]
    });

    let entries = parse_openrouter_model_entries(&body);
    assert_eq!(entries.len(), 1);
    let model = &entries[0];
    assert_eq!(model.id, "openrouter/acme/current:free");
    assert_eq!(model.display_name, "Current Free");
    assert_eq!(model.context_window, 200_000);
    assert_eq!(model.max_output_tokens, 12_000);
    assert!((model.input_cost_per_m - 0.25).abs() < f64::EPSILON);
    assert!((model.output_cost_per_m - 1.0).abs() < f64::EPSILON);
    assert!(model.supports_tools);
    assert!(model.supports_vision);
    assert!(model.supports_thinking);
    assert!(model.supports_streaming);
    assert!(model.pricing_known);
}

#[test]
fn openrouter_live_parser_preserves_unknown_pricing() {
    let entries = parse_openrouter_model_entries(&serde_json::json!({
        "data": [{
            "id": "acme/no-price",
            "name": "No Price",
            "context_length": 32768
        }]
    }));

    let model = entries.first().expect("model without pricing");
    assert!(!model.pricing_known);
    assert_eq!(model.input_cost_per_m, 0.0);
    assert_eq!(model.output_cost_per_m, 0.0);
}

#[test]
fn reconcile_openrouter_models_replaces_static_snapshot_and_keeps_custom() {
    let mut catalog = openrouter_test_catalog();
    assert!(!catalog.has_live_provider_models("openrouter"));
    let live = parse_openrouter_model_entries(&serde_json::json!({
        "data": [
            {
                "id": "acme/paid",
                "name": "Paid",
                "context_length": 100000,
                "pricing": {"prompt": "0.000001", "completion": "0.000002"}
            },
            {
                "id": "acme/current:free",
                "name": "Current Free",
                "context_length": 100000,
                "pricing": {"prompt": "0", "completion": "0"}
            }
        ]
    }));

    catalog.reconcile_live_provider_models(
        "openrouter",
        vec!["acme/paid".to_string(), "acme/current:free".to_string()],
        live,
    );
    assert!(catalog.has_live_provider_models("openrouter"));
    assert!(!catalog.live_provider_models_are_stale("openrouter", OPENROUTER_MODEL_CATALOG_TTL));
    assert!(catalog.live_provider_models_are_stale("openrouter", std::time::Duration::ZERO));

    let ids: Vec<&str> = catalog
        .models_by_provider("openrouter")
        .into_iter()
        .map(|model| model.id.as_str())
        .collect();
    assert!(!ids.contains(&"openrouter/qwen/deprecated:free"));
    assert!(ids.contains(&"openrouter/acme/paid"));
    assert!(ids.contains(&"openrouter/acme/current:free"));
    assert!(ids.contains(&"openrouter/user/pinned"));
    assert_eq!(
        catalog
            .find_model_for_provider("openrouter", "openrouter/acme/paid")
            .expect("live paid model")
            .tier,
        ModelTier::Smart,
        "curated classification should survive live metadata refresh"
    );
    assert_eq!(
        catalog.is_model_available("openrouter", "openrouter/acme/current:free"),
        Some(true)
    );
    assert_eq!(
        catalog.is_model_available("openrouter", "acme/missing"),
        Some(false)
    );
    assert_eq!(
        catalog.is_model_available("openrouter", "openrouter/user/pinned"),
        Some(true),
        "explicit custom entries remain selectable"
    );
    assert_eq!(
        catalog.automatic_default_model_for_provider("openrouter"),
        Some("openrouter/acme/current:free".to_string())
    );
}

#[test]
fn openrouter_availability_accepts_raw_auto_router_ids() {
    let mut catalog = openrouter_test_catalog();
    catalog.reconcile_live_provider_models(
        "openrouter",
        vec!["openrouter/free".to_string()],
        parse_openrouter_model_entries(&serde_json::json!({
            "data": [{
                "id": "openrouter/free",
                "name": "OpenRouter Free",
                "context_length": 4096,
                "pricing": {"prompt": "0", "completion": "0"}
            }]
        })),
    );

    assert_eq!(
        catalog.is_model_available("openrouter", "openrouter/openrouter/free"),
        Some(true),
        "catalog-form auto-router ids must match raw upstream OpenRouter ids"
    );
}

#[tokio::test]
async fn openrouter_catalog_fetch_does_not_require_authorization() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{
                "id": "acme/current:free",
                "name": "Current Free",
                "context_length": 65536,
                "pricing": {"prompt": "0", "completion": "0"}
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let snapshot = fetch_openrouter_model_snapshot(&server.uri())
        .await
        .expect("public OpenRouter catalog fetch");
    assert_eq!(snapshot.available_models, vec!["acme/current:free"]);
    assert_eq!(snapshot.live_models[0].id, "openrouter/acme/current:free");
}

#[tokio::test]
async fn openrouter_probe_validates_key_separately_from_catalog_fetch() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/key"))
        .and(header("authorization", "Bearer test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {"label": "test"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{
                "id": "acme/current:free",
                "name": "Current Free",
                "context_length": 65536,
                "pricing": {"prompt": "0", "completion": "0"}
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let result = probe_api_key("openrouter", &server.uri(), "test-key").await;
    assert_eq!(result.key_valid, Some(true));
    assert!(result.model_list_fetched);
    assert_eq!(result.available_models, vec!["acme/current:free"]);
}

#[test]
fn openrouter_automatic_default_never_selects_paid_model() {
    let mut catalog = openrouter_test_catalog();
    assert_eq!(
        catalog.automatic_default_model_for_provider("openrouter"),
        Some("openrouter/qwen/deprecated:free".to_string()),
        "a failed live fetch should retain a free build-snapshot fallback"
    );

    let live = parse_openrouter_model_entries(&serde_json::json!({
        "data": [{
            "id": "acme/paid",
            "name": "Paid",
            "context_length": 100000,
            "pricing": {"prompt": "0.000001", "completion": "0.000002"}
        }]
    }));
    catalog.reconcile_live_provider_models("openrouter", vec!["acme/paid".to_string()], live);
    assert_eq!(
        catalog.automatic_default_model_for_provider("openrouter"),
        None
    );
}

#[test]
fn trustedrouter_default_model_works_without_a_provider_file() {
    let provider = r#"
[provider]
id = "trustedrouter"
display_name = "TrustedRouter"
base_url = "https://api.trustedrouter.com/v1"
api_key_env = "TRUSTEDROUTER_API_KEY"
key_required = true

[[models]]
id = "deepseek/deepseek-v4-flash"
display_name = "DeepSeek V4 Flash"
tier = "smart"
context_window = 1048576
max_output_tokens = 65536
input_cost_per_m = 0.0
output_cost_per_m = 0.0
"#;
    for (sources, expected) in [
        (vec![], "trustedrouter/auto"),
        (vec![source(provider, true)], "deepseek/deepseek-v4-flash"),
    ] {
        let catalog = ModelCatalog::from_sources(&sources, None);
        assert_eq!(
            catalog
                .automatic_default_model_for_provider("trustedrouter")
                .as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn martllm_default_model_works_without_a_provider_file() {
    let provider = r#"
[provider]
id = "martllm"
display_name = "MartLLM"
base_url = "https://api.martllm.com/v1"
api_key_env = "MARTLLM_API_KEY"
key_required = true

[[models]]
id = "deepseek/deepseek-v4-pro"
display_name = "DeepSeek V4 Pro"
tier = "smart"
context_window = 1000000
max_output_tokens = 128000
input_cost_per_m = 0.0
output_cost_per_m = 0.0
"#;
    for (sources, expected) in [
        (vec![], "deepseek/deepseek-v4-flash"),
        (vec![source(provider, true)], "deepseek/deepseek-v4-pro"),
    ] {
        let catalog = ModelCatalog::from_sources(&sources, None);
        assert_eq!(
            catalog
                .automatic_default_model_for_provider("martllm")
                .as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn test_embedded_openrouter_snapshot_is_valid() {
    let body: serde_json::Value = serde_json::from_str(OPENROUTER_BUILD_SNAPSHOT)
        .expect("Embedded OpenRouter models snapshot must be valid JSON");
    let snapshot = parse_openrouter_model_entries(&body);
    assert!(
        !snapshot.is_empty(),
        "Embedded OpenRouter snapshot must contain at least one model"
    );

    for model in &snapshot {
        assert!(
            model.id.starts_with("openrouter/"),
            "Model ID must start with prefix: {}",
            model.id
        );
        assert!(
            !model.display_name.is_empty(),
            "Model display name must not be empty"
        );
        assert!(
            model.context_window > 0,
            "Model context window must be positive"
        );
    }
}

#[test]
fn openrouter_free_predicate_includes_auto_router() {
    assert!(is_free_openrouter_model("openrouter/openrouter/free"));
    assert!(is_free_openrouter_model("openrouter/qwen/qwen3-8b:free"));
    assert!(!is_free_openrouter_model("openrouter/qwen/qwen3-8b"));
}

#[test]
fn openrouter_parameter_scale_parses_dense_and_moe_models() {
    assert_eq!(
        extract_parameter_scale("qwen/qwen3-14b:free"),
        (Some(14.0), None)
    );
    assert_eq!(
        extract_parameter_scale("qwen/qwen3-235b-a22b:free"),
        (Some(235.0), Some(22.0))
    );
}

#[test]
fn openrouter_replacement_prefers_same_family_and_nearest_parameter_scale() {
    let mut catalog = openrouter_test_catalog();
    let live = parse_openrouter_model_entries(&serde_json::json!({
        "data": [
            {
                "id": "qwen/qwen3-72b:free",
                "name": "Qwen3 72B",
                "context_length": 131072,
                "pricing": {"prompt": "0", "completion": "0"}
            },
            {
                "id": "qwen/qwen3-14b:free",
                "name": "Qwen3 14B",
                "context_length": 131072,
                "pricing": {"prompt": "0", "completion": "0"}
            },
            {
                "id": "qwen/qwen3-235b:free",
                "name": "Qwen3 235B",
                "context_length": 131072,
                "pricing": {"prompt": "0", "completion": "0"}
            },
            {
                "id": "qwen/qwen3-250b-a22b:free",
                "name": "Qwen3 250B A22B",
                "context_length": 131072,
                "pricing": {"prompt": "0", "completion": "0"}
            },
            {
                "id": "other/model-8b:free",
                "name": "Other 8B",
                "context_length": 131072,
                "pricing": {"prompt": "0", "completion": "0"}
            }
        ]
    }));
    let available = live
        .iter()
        .map(|model| strip_catalog_provider_prefix("openrouter", &model.id).to_string())
        .collect();
    catalog.reconcile_live_provider_models("openrouter", available, live);

    assert_eq!(
        catalog.closest_free_openrouter_model("openrouter/qwen/qwen3-8b:free"),
        Some("openrouter/qwen/qwen3-14b:free".to_string())
    );
    assert_eq!(
        catalog.closest_free_openrouter_model("openrouter/qwen/qwen3-235b-a22b:free"),
        Some("openrouter/qwen/qwen3-250b-a22b:free".to_string())
    );
}

#[test]
fn test_provider_model_counts() {
    let catalog = test_catalog();
    let anthropic = catalog.get_provider("anthropic").unwrap();
    assert!(anthropic.model_count > 0);
    let groq = catalog.get_provider("groq").unwrap();
    assert!(groq.model_count > 0);
}

#[test]
fn test_list_aliases() {
    let catalog = test_catalog();
    let aliases = catalog.list_aliases();
    assert!(aliases.len() >= 20);
    assert_eq!(aliases.get("sonnet").unwrap(), "claude-sonnet-4-6");
    // New aliases
    assert_eq!(aliases.get("grok").unwrap(), "grok-4-0709");
}

#[test]
fn test_find_grok_by_alias() {
    let catalog = test_catalog();
    let entry = catalog.find_model("grok").unwrap();
    assert_eq!(entry.id, "grok-4-0709");
    assert_eq!(entry.provider, "xai");
}

#[test]
fn test_add_alias() {
    let mut catalog = test_catalog();
    assert!(catalog.add_alias("my-sonnet", "claude-sonnet-4-6"));
    assert_eq!(
        catalog.resolve_alias("my-sonnet").unwrap(),
        "claude-sonnet-4-6"
    );
    // Duplicate should return false
    assert!(!catalog.add_alias("my-sonnet", "gpt-4o"));
    // Alias is case-insensitive
    assert!(!catalog.add_alias("MY-SONNET", "gpt-4o"));
}

#[test]
fn test_remove_alias() {
    let mut catalog = test_catalog();
    catalog.add_alias("temp-alias", "gpt-4o");
    assert!(catalog.remove_alias("temp-alias"));
    assert!(catalog.resolve_alias("temp-alias").is_none());
    // Removing non-existent alias returns false
    assert!(!catalog.remove_alias("no-such-alias"));
    // Case-insensitive removal
    catalog.add_alias("upper-alias", "gpt-4o");
    assert!(catalog.remove_alias("UPPER-ALIAS"));
}

/// A user-added alias created via `add_alias` must survive a daemon restart:
/// `save_aliases` writes `aliases.toml` in the format the boot loader reads,
/// and reloading the on-disk catalog restores the alias. Before the persist
/// path existed, `create_alias` mutated only the in-memory catalog and the
/// alias vanished on the next `ModelCatalog::new_from_dir` load.
#[test]
fn add_alias_then_save_and_reload_restores_alias() {
    let tmp = tempfile::tempdir().unwrap();
    let providers_dir = tmp.path().join("providers");
    std::fs::create_dir_all(&providers_dir).unwrap();
    std::fs::write(
        providers_dir.join("prov.toml"),
        r#"[provider]
id = "openai"
display_name = "OpenAI"
api_key_env = "OPENAI_API_KEY"
base_url = "https://api.openai.com"
"#,
    )
    .unwrap();

    // `new_from_dir` reads aliases.toml from the parent of `providers_dir`.
    let aliases_path = tmp.path().join("aliases.toml");

    let mut catalog = ModelCatalog::new_from_dir(&providers_dir);
    assert!(catalog.add_alias("my-alias", "gpt-4o"));
    catalog.save_aliases(&aliases_path).unwrap();

    // Reload from disk — simulating a daemon restart.
    let reloaded = ModelCatalog::new_from_dir(&providers_dir);
    assert_eq!(
        reloaded.resolve_alias("my-alias"),
        Some("gpt-4o"),
        "alias must persist across reload once save_aliases has run"
    );
}

#[test]
fn test_new_providers_in_catalog() {
    let catalog = test_catalog();
    assert!(catalog.get_provider("perplexity").is_some());
    assert!(catalog.get_provider("cohere").is_some());
    assert!(catalog.get_provider("cerebras").is_some());
    assert!(catalog.get_provider("sambanova").is_some());
    assert!(catalog.get_provider("huggingface").is_some());
    assert!(catalog.get_provider("xai").is_some());
    assert!(catalog.get_provider("replicate").is_some());
}

#[test]
fn test_xai_models() {
    let catalog = test_catalog();
    let xai = catalog.models_by_provider("xai");
    assert!(!xai.is_empty());
    assert!(xai.iter().any(|m| m.id == "grok-4-0709"));
    assert!(xai.iter().any(|m| m.id == "grok-4-fast-reasoning"));
    assert!(xai.iter().any(|m| m.id == "grok-4-fast-non-reasoning"));
    assert!(xai.iter().any(|m| m.id == "grok-4-1-fast-reasoning"));
    assert!(xai.iter().any(|m| m.id == "grok-4-1-fast-non-reasoning"));
}

#[test]
fn test_perplexity_models() {
    let catalog = test_catalog();
    let pp = catalog.models_by_provider("perplexity");
    assert!(!pp.is_empty());
}

#[test]
fn test_cohere_models() {
    let catalog = test_catalog();
    let co = catalog.models_by_provider("cohere");
    assert!(!co.is_empty());
}

#[test]
fn test_default_creates_valid_catalog() {
    let catalog = test_catalog();
    assert!(!catalog.list_models().is_empty());
    assert!(!catalog.list_providers().is_empty());
}

#[test]
fn test_merge_adds_new_models() {
    let mut catalog = test_catalog();
    let before = catalog.models_by_provider("ollama").len();
    catalog.merge_discovered_models("ollama", &names_to_info(&["codestral:latest", "qwen2:7b"]));
    let after = catalog.models_by_provider("ollama").len();
    assert_eq!(after, before + 2);
    // Verify the new models are Local tier with zero cost
    let qwen = catalog.find_model("qwen2:7b").unwrap();
    assert_eq!(qwen.tier, ModelTier::Local);
    assert!((qwen.input_cost_per_m).abs() < f64::EPSILON);
}

#[test]
fn test_merge_skips_existing() {
    let mut catalog = test_catalog();
    // Pick an existing builtin Ollama model ID dynamically so this test
    // stays green regardless of which models the registry ships.
    let existing_id = catalog
        .models_by_provider("ollama")
        .into_iter()
        .next()
        .expect("ollama must have at least one builtin model")
        .id
        .clone();
    let before = catalog.list_models().len();
    catalog.merge_discovered_models("ollama", &names_to_info(&[existing_id.as_str()]));
    let after = catalog.list_models().len();
    assert_eq!(after, before); // no new model added
}

#[test]
fn test_merge_updates_model_count() {
    let mut catalog = test_catalog();
    let before_count = catalog.get_provider("ollama").unwrap().model_count;
    catalog.merge_discovered_models("ollama", &names_to_info(&["new-model:latest"]));
    let after_count = catalog.get_provider("ollama").unwrap().model_count;
    assert_eq!(after_count, before_count + 1);
}

#[test]
fn test_merge_infers_capabilities_from_ollama_metadata() {
    let mut catalog = test_catalog();

    let models = vec![
        // Vision model: families includes "clip"
        DiscoveredModelInfo {
            families: Some(vec!["llama".to_string(), "clip".to_string()]),
            family: Some("llama".to_string()),
            parameter_size: None,
            quantization_level: None,
            size: None,
            capabilities: vec![],
            context_window: None,
            max_output_tokens: None,
            ..DiscoveredModelInfo::bare("llava:latest".to_string())
        },
        // Embedding model: name contains "embed"
        DiscoveredModelInfo {
            families: None,
            family: None,
            parameter_size: None,
            quantization_level: None,
            size: None,
            capabilities: vec![],
            context_window: None,
            max_output_tokens: None,
            ..DiscoveredModelInfo::bare("nomic-embed-text:latest".to_string())
        },
        // Thinking model: name contains "deepseek-r1"
        DiscoveredModelInfo {
            families: None,
            family: None,
            parameter_size: None,
            quantization_level: None,
            size: None,
            capabilities: vec![],
            context_window: None,
            max_output_tokens: None,
            ..DiscoveredModelInfo::bare("deepseek-r1:8b".to_string())
        },
        // Plain chat model
        DiscoveredModelInfo {
            families: Some(vec!["llama".to_string()]),
            family: Some("llama".to_string()),
            parameter_size: None,
            quantization_level: None,
            size: None,
            capabilities: vec![],
            context_window: None,
            max_output_tokens: None,
            ..DiscoveredModelInfo::bare("llama3.2:latest".to_string())
        },
    ];
    catalog.merge_discovered_models("ollama", &models);

    let llava = catalog.find_model("llava:latest").unwrap();
    assert!(
        llava.supports_vision,
        "llava should have vision via clip family"
    );
    assert!(llava.supports_tools);

    let embed = catalog.find_model("nomic-embed-text:latest").unwrap();
    assert!(!embed.supports_vision);
    assert!(
        !embed.supports_tools,
        "embedding model should not have tools"
    );
    assert!(!embed.supports_thinking);

    let r1 = catalog.find_model("deepseek-r1:8b").unwrap();
    assert!(r1.supports_thinking, "deepseek-r1 should have thinking");
    assert!(!r1.supports_vision);

    let llama = catalog.find_model("llama3.2:latest").unwrap();
    assert!(!llama.supports_vision);
    assert!(llama.supports_tools);
    assert!(!llama.supports_thinking);
}

/// Regression #7780: a gateway that reports capacity must have it recorded, not overwritten by the literal this method used to hardcode.
#[test]
fn test_merge_records_capacity_reported_by_the_gateway() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            context_window: Some(8_192),
            max_output_tokens: Some(2_048),
            ..DiscoveredModelInfo::bare("llamacpp-behind-litellm")
        }],
    );

    let entry = catalog
        .find_model("llamacpp-behind-litellm")
        .expect("discovered model must be added");
    assert_eq!(
        entry.context_window, 8_192,
        "the gateway said 8192; pre-fix this was the hardcoded 131072"
    );
    assert_eq!(entry.max_output_tokens, 2_048);
    assert!(
        entry.limits_known,
        "an endpoint-reported limit has a source and may be used as a ceiling"
    );
}

/// Regression #7780, the case the issue was actually filed about: LiteLLM answering with the bare OpenAI shape, so no capacity is reported at all.
///
/// The old code produced `context_window: 131_072` here — a number no source had produced, which `manifest_helpers::resolve_context_window` then accepted because its only test is `> 0`, and which the agent loop turned into a 131K `ContextBudget`.
/// Zero plus `limits_known: false` is the honest encoding: the existing `> 0` guards fall through to `UNKNOWN_MODEL_CONTEXT_WINDOW` and log a warning naming the `agent.toml` field that fixes it.
#[test]
fn test_merge_does_not_invent_capacity_when_the_gateway_reports_none() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models("litellm", &names_to_info(&["sensor-model-generic"]));

    let entry = catalog
        .find_model("sensor-model-generic")
        .expect("discovered model must still be added");
    assert_ne!(
        entry.context_window, 131_072,
        "131072 was the fabricated literal — it must not reappear by any route"
    );
    assert_eq!(
        entry.context_window, 0,
        "0 is the catalog's documented `unknown` encoding, which every budget \
         guard already filters"
    );
    assert_eq!(entry.max_output_tokens, 0);
    assert!(
        !entry.limits_known,
        "nothing sourced these numbers, so no surface may present them as fact"
    );
}

/// A gateway that reports only half the pair still counts as a source for the half it reported; the other half stays at the `unknown` encoding.
#[test]
fn test_merge_accepts_a_partially_reported_capacity() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            context_window: Some(200_000),
            ..DiscoveredModelInfo::bare("context-only")
        }],
    );
    let entry = catalog.find_model("context-only").unwrap();
    assert_eq!(entry.context_window, 200_000);
    assert_eq!(entry.max_output_tokens, 0);
    assert!(entry.limits_known);
}

/// A gateway that declares what its models cost must have that reach the catalog entry; a discovered model used to be recorded as free (`0.0` with `pricing_known`) no matter what the gateway said.
#[test]
fn test_merge_records_a_price_the_gateway_declared() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            input_cost_per_m: Some(3.0),
            output_cost_per_m: Some(15.0),
            ..DiscoveredModelInfo::bare("priced")
        }],
    );
    let entry = catalog.find_model("priced").unwrap();
    assert!(entry.pricing_known);
    assert_eq!(entry.input_cost_per_m, 3.0);
    assert_eq!(entry.output_cost_per_m, 15.0);
}

/// The gateway is the authority on its own price, so a later declaration replaces an earlier one rather than only ever filling a blank.
#[test]
fn test_merge_lets_a_declared_price_replace_an_earlier_one() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            input_cost_per_m: Some(3.0),
            output_cost_per_m: Some(15.0),
            ..DiscoveredModelInfo::bare("repriced")
        }],
    );
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            input_cost_per_m: Some(1.0),
            output_cost_per_m: Some(2.0),
            ..DiscoveredModelInfo::bare("repriced")
        }],
    );
    let entry = catalog.find_model("repriced").unwrap();
    assert_eq!(entry.input_cost_per_m, 1.0);
    assert_eq!(entry.output_cost_per_m, 2.0);
}

/// A probe that stops declaring a price — the operator turned LiteLLM's `/model/info` extension off — must not erase what an earlier probe learned, the same never-downgrade rule the capacity fields follow.
#[test]
fn test_merge_never_erases_a_price_an_earlier_probe_learned() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            input_cost_per_m: Some(3.0),
            output_cost_per_m: Some(15.0),
            ..DiscoveredModelInfo::bare("still-priced")
        }],
    );
    catalog.merge_discovered_models("litellm", &names_to_info(&["still-priced"]));
    let entry = catalog.find_model("still-priced").unwrap();
    assert_eq!(entry.input_cost_per_m, 3.0);
    assert_eq!(entry.output_cost_per_m, 15.0);
}

/// Half a price is not a price: recording the declared half against an invented `0.0` counterpart would assert free output for a model nobody priced.
#[test]
fn test_merge_ignores_half_a_declared_price() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            input_cost_per_m: Some(3.0),
            ..DiscoveredModelInfo::bare("half-priced")
        }],
    );
    let entry = catalog.find_model("half-priced").unwrap();
    assert!(!entry.pricing_known);
    assert_eq!(entry.input_cost_per_m, 0.0);
    assert_eq!(entry.output_cost_per_m, 0.0);
}

/// A bare discovery from a built-in local provider is free, not an unknown price (#8369).
///
/// Every local-provider probe reaches this method through
/// `DiscoveredModelInfo::bare` or Ollama metadata, neither of which carries a
/// price field at all. Recording that silence as `pricing_known: false` made
/// metering charge the $1/$3 conservative default rate on the operator's own
/// hardware — pulling an untracked Ollama tag could burn a spend cap during
/// free local inference — and the dashboard showed "pricing unavailable"
/// instead of free.
#[test]
fn test_merge_keeps_a_bare_local_provider_model_free() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "ollama",
        &[DiscoveredModelInfo::bare("locally-pulled:latest")],
    );

    let entry = catalog
        .find_model("locally-pulled:latest")
        .expect("discovered model must be added");
    assert!(
        entry.pricing_known,
        "a local provider serves its own weights; its silence about price means free, not unknown"
    );
    assert_eq!(entry.input_cost_per_m, 0.0);
    assert_eq!(entry.output_cost_per_m, 0.0);
    assert_eq!(
        catalog.pricing("locally-pulled:latest"),
        Some((0.0, 0.0)),
        "metering must read the local model as free rather than fall back to the default rate"
    );
}

/// The other half of the rule: an operator-defined gateway can proxy a paid
/// provider, so its silence about price stays unknown and metering falls back
/// to the conservative default rate instead of recording the model as free.
#[test]
fn test_merge_keeps_a_bare_operator_gateway_model_price_unknown() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models("litellm", &[DiscoveredModelInfo::bare("gateway-model")]);

    let entry = catalog.find_model("gateway-model").unwrap();
    assert!(
        !entry.pricing_known,
        "only a declared pair may turn an operator gateway's model into a priced or free one"
    );
    assert_eq!(entry.input_cost_per_m, 0.0);
    assert_eq!(entry.output_cost_per_m, 0.0);
}

/// Capacity upgrades follow the same never-downgrade rule as the capability flags: a later probe may fill in an unknown limit, and a probe that stops reporting one must not erase what an earlier probe learned.
#[test]
fn test_merge_upgrades_unknown_capacity_but_never_erases_a_known_one() {
    let mut catalog = test_catalog();

    // First probe: bare OpenAI shape, nothing reported.
    catalog.merge_discovered_models("litellm", &names_to_info(&["late-reporter"]));
    assert_eq!(
        catalog.find_model("late-reporter").unwrap().context_window,
        0
    );

    // Second probe: the operator switched the gateway to a build that reports `/model/info`, so the real window arrives.
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            context_window: Some(16_384),
            ..DiscoveredModelInfo::bare("late-reporter")
        }],
    );
    let upgraded = catalog.find_model("late-reporter").unwrap();
    assert_eq!(upgraded.context_window, 16_384);
    assert!(upgraded.limits_known);

    // Third probe: an older proxy in front of the same gateway drops the keys again.
    // The known value must survive.
    catalog.merge_discovered_models("litellm", &names_to_info(&["late-reporter"]));
    let survived = catalog.find_model("late-reporter").unwrap();
    assert_eq!(
        survived.context_window, 16_384,
        "a silent re-probe must not reset a measured window to unknown"
    );
    assert!(survived.limits_known);
}

/// Regression #4034: explicit `thinking`/`vision` capabilities from Ollama ≥0.7 must propagate for HF-imported models with opaque names.
#[test]
fn test_merge_honours_explicit_thinking_and_vision_capabilities() {
    let mut catalog = test_catalog();
    let models = vec![DiscoveredModelInfo {
        families: Some(vec!["gemma".to_string()]),
        family: Some("gemma".to_string()),
        parameter_size: None,
        quantization_level: None,
        size: None,
        capabilities: vec![
            "completion".to_string(),
            "vision".to_string(),
            "thinking".to_string(),
            "tools".to_string(),
        ],
        context_window: None,
        max_output_tokens: None,
        ..DiscoveredModelInfo::bare("Gemma-4-26B-A4B-it-GGUF:latest".to_string())
    }];
    catalog.merge_discovered_models("ollama", &models);

    let entry = catalog
        .find_model("Gemma-4-26B-A4B-it-GGUF:latest")
        .expect("HF-imported model must be added");
    assert!(
        entry.supports_vision,
        "explicit `vision` capability must propagate"
    );
    assert!(
        entry.supports_thinking,
        "explicit `thinking` capability must propagate (pre-fix this was dropped)"
    );
    assert!(entry.supports_tools);
}

/// Regression #4034 part 2: a re-probe with explicit capabilities must upgrade an existing Local-tier entry in place (handles Ollama <0.7 → ≥0.7 upgrades).
#[test]
fn test_merge_upgrades_existing_local_entry_capabilities() {
    let mut catalog = test_catalog();

    // First probe: no explicit capabilities, plain chat model.
    catalog.merge_discovered_models(
        "ollama",
        &[DiscoveredModelInfo {
            families: None,
            family: None,
            parameter_size: None,
            quantization_level: None,
            size: None,
            capabilities: vec![],
            context_window: None,
            max_output_tokens: None,
            ..DiscoveredModelInfo::bare("Gemma-4-26B-A4B-it-GGUF:latest".to_string())
        }],
    );
    let pre = catalog
        .find_model("Gemma-4-26B-A4B-it-GGUF:latest")
        .unwrap();
    assert!(!pre.supports_vision);
    assert!(!pre.supports_thinking);

    // Second probe: now carries explicit capabilities.
    catalog.merge_discovered_models(
        "ollama",
        &[DiscoveredModelInfo {
            families: None,
            family: None,
            parameter_size: None,
            quantization_level: None,
            size: None,
            capabilities: vec![
                "vision".to_string(),
                "thinking".to_string(),
                "tools".to_string(),
            ],
            context_window: None,
            max_output_tokens: None,
            ..DiscoveredModelInfo::bare("Gemma-4-26B-A4B-it-GGUF:latest".to_string())
        }],
    );
    let post = catalog
        .find_model("Gemma-4-26B-A4B-it-GGUF:latest")
        .unwrap();
    assert!(
        post.supports_vision,
        "second probe must upgrade vision flag"
    );
    assert!(
        post.supports_thinking,
        "second probe must upgrade thinking flag"
    );
    assert!(post.supports_tools);
}

/// Capability upgrades are monotonic — a transient probe with empty capabilities must not downgrade previously-detected vision/thinking flags.
#[test]
fn test_merge_never_downgrades_capabilities() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "ollama",
        &[DiscoveredModelInfo {
            families: None,
            family: None,
            parameter_size: None,
            quantization_level: None,
            size: None,
            capabilities: vec!["vision".to_string(), "thinking".to_string()],
            context_window: None,
            max_output_tokens: None,
            ..DiscoveredModelInfo::bare("vlm-model:latest".to_string())
        }],
    );
    // Re-probe with empty capabilities — must NOT clear the previously
    // detected `vision`/`thinking` flags.
    catalog.merge_discovered_models(
        "ollama",
        &[DiscoveredModelInfo {
            families: None,
            family: None,
            parameter_size: None,
            quantization_level: None,
            size: None,
            capabilities: vec![],
            context_window: None,
            max_output_tokens: None,
            ..DiscoveredModelInfo::bare("vlm-model:latest".to_string())
        }],
    );
    let entry = catalog.find_model("vlm-model:latest").unwrap();
    assert!(entry.supports_vision, "must not downgrade vision");
    assert!(entry.supports_thinking, "must not downgrade thinking");
}

#[test]
fn test_custom_model_keeps_assigned_provider() {
    let mut catalog = test_catalog();
    let added = catalog.add_custom_model(ModelCatalogEntry {
        id: "custom-qwen-model".to_string(),
        display_name: "Custom Qwen Model".to_string(),
        provider: "qwen".to_string(),
        tier: ModelTier::Custom,
        context_window: 128_000,
        max_output_tokens: 8_192,
        input_cost_per_m: 0.0,
        output_cost_per_m: 0.0,
        supports_tools: true,
        supports_vision: false,
        supports_streaming: true,
        supports_thinking: false,
        aliases: vec!["custom-qwen".to_string()],
        ..Default::default()
    });

    assert!(added);
    let model = catalog.find_model("custom-qwen-model").unwrap();
    assert_eq!(model.provider, "qwen");

    let aliased = catalog.find_model("custom-qwen").unwrap();
    assert_eq!(aliased.provider, "qwen");
}

#[test]
fn test_custom_models_with_same_id_keep_distinct_providers() {
    let mut catalog = test_catalog();

    assert!(catalog.add_custom_model(ModelCatalogEntry {
        id: "shared-custom-id".to_string(),
        display_name: "Shared Custom ID".to_string(),
        provider: "qwen".to_string(),
        tier: ModelTier::Custom,
        context_window: 64_000,
        max_output_tokens: 4_096,
        input_cost_per_m: 0.0,
        output_cost_per_m: 0.0,
        supports_tools: true,
        supports_vision: false,
        supports_streaming: true,
        supports_thinking: false,
        aliases: Vec::new(),
        ..Default::default()
    }));

    assert!(catalog.add_custom_model(ModelCatalogEntry {
        id: "shared-custom-id".to_string(),
        display_name: "Shared Custom ID".to_string(),
        provider: "minimax".to_string(),
        tier: ModelTier::Custom,
        context_window: 64_000,
        max_output_tokens: 4_096,
        input_cost_per_m: 0.0,
        output_cost_per_m: 0.0,
        supports_tools: true,
        supports_vision: false,
        supports_streaming: true,
        supports_thinking: false,
        aliases: Vec::new(),
        ..Default::default()
    }));

    let qwen_count = catalog
        .models_by_provider("qwen")
        .iter()
        .filter(|m| m.id == "shared-custom-id")
        .count();
    let minimax_count = catalog
        .models_by_provider("minimax")
        .iter()
        .filter(|m| m.id == "shared-custom-id")
        .count();

    assert_eq!(qwen_count, 1);
    assert_eq!(minimax_count, 1);
}

#[test]
fn test_find_model_prefers_custom_over_builtin() {
    // Regression test for #983: when a custom model shares the same ID as a
    // builtin model but specifies a different provider, find_model must
    // return the custom entry so the correct provider is used for routing.
    let mut catalog = test_catalog();

    // Pick a known builtin xai model and verify it exists
    let builtin = catalog.find_model("grok-4-fast-reasoning").unwrap();
    assert_eq!(builtin.provider, "xai");

    // Add a custom model with the same ID but a different provider
    assert!(catalog.add_custom_model(ModelCatalogEntry {
        id: "grok-4-fast-reasoning".to_string(),
        display_name: "Grok 4 Fast via OpenRouter".to_string(),
        provider: "openrouter".to_string(),
        tier: ModelTier::Custom,
        context_window: 131_072,
        max_output_tokens: 8_192,
        input_cost_per_m: 0.0,
        output_cost_per_m: 0.0,
        supports_tools: true,
        supports_vision: false,
        supports_streaming: true,
        supports_thinking: false,
        aliases: Vec::new(),
        ..Default::default()
    }));

    // find_model should now return the custom entry, not the builtin
    let found = catalog.find_model("grok-4-fast-reasoning").unwrap();
    assert_eq!(found.provider, "openrouter");
    assert_eq!(found.tier, ModelTier::Custom);
}

#[test]
fn test_chinese_providers_in_catalog() {
    let catalog = test_catalog();
    assert!(catalog.get_provider("qwen").is_some());
    assert!(catalog.get_provider("minimax").is_some());
    assert!(catalog.get_provider("zhipu").is_some());
    assert!(catalog.get_provider("zhipu_coding").is_some());
    assert!(catalog.get_provider("moonshot").is_some());
    assert!(catalog.get_provider("qianfan").is_some());
    assert!(catalog.get_provider("bedrock").is_some());
    assert!(catalog.get_provider("zai").is_some());
    assert!(catalog.get_provider("zai_coding").is_some());
    assert!(catalog.get_provider("kimi_coding").is_some());
    assert!(catalog.get_provider("alibaba-coding-plan").is_some());
}

#[test]
fn test_zai_models() {
    let catalog = test_catalog();
    // Z.AI chat models
    let glm5 = catalog.find_model("zai/glm-5-20250605").unwrap();
    assert_eq!(glm5.provider, "zai");
    assert_eq!(glm5.tier, ModelTier::Frontier);
    let glm47 = catalog.find_model("zai/glm-4.7").unwrap();
    assert_eq!(glm47.provider, "zai");
    assert_eq!(glm47.tier, ModelTier::Smart);
    // Z.AI coding models
    let coding5 = catalog.find_model("glm-5-coding").unwrap();
    assert_eq!(coding5.provider, "zai_coding");
    assert_eq!(coding5.tier, ModelTier::Frontier);
    let coding47 = catalog.find_model("glm-4.7-coding").unwrap();
    assert_eq!(coding47.provider, "zai_coding");
    // Aliases
    assert!(catalog.find_model("zai-glm-5").is_some());
    assert!(catalog.find_model("glm-5-code").is_some());
    assert!(catalog.find_model("glm-coding").is_some());
}

#[test]
fn test_kimi2_models() {
    let catalog = test_catalog();
    // Kimi K2 and K2.5 models — use provider-scoped lookup because
    // byteplus_coding also exposes kimi-k2.5 and the unscoped find_model
    // does not guarantee a particular provider when IDs collide.
    let k2 = catalog
        .find_model_for_provider("moonshot", "kimi-k2")
        .unwrap();
    assert_eq!(k2.provider, "moonshot");
    assert_eq!(k2.tier, ModelTier::Frontier);
    let k25 = catalog
        .find_model_for_provider("moonshot", "kimi-k2.5")
        .unwrap();
    assert_eq!(k25.provider, "moonshot");
    assert_eq!(k25.tier, ModelTier::Frontier);
    // Alias resolution
    assert!(catalog.find_model("kimi-k2.5-0711").is_some());
}

#[test]
fn test_chinese_model_aliases() {
    let catalog = test_catalog();
    assert!(catalog.find_model("kimi").is_some());
    assert!(catalog.find_model("glm").is_some());
    assert!(catalog.find_model("codegeex").is_some());
    assert!(catalog.find_model("ernie").is_some());
    assert!(catalog.find_model("minimax").is_some());
    // MiniMax M2.7 — by exact ID, alias, and case-insensitive
    let m27 = catalog.find_model("MiniMax-M2.7").unwrap();
    assert!(
        m27.provider == "minimax" || m27.provider == "minimax-cn",
        "unexpected provider: {}",
        m27.provider
    );
    assert_eq!(m27.tier, ModelTier::Frontier);
    assert!(catalog.find_model("minimax-m2.7").is_some());
    // Default "minimax" alias resolves to a minimax-family model
    let default = catalog.find_model("minimax").unwrap();
    assert!(
        default.provider == "minimax" || default.provider == "minimax-cn",
        "unexpected provider: {}",
        default.provider
    );
    // MiniMax M2.7 Highspeed — by exact ID and aliases
    let hs = catalog.find_model("MiniMax-M2.7-highspeed").unwrap();
    assert!(
        hs.provider == "minimax" || hs.provider == "minimax-cn",
        "unexpected provider: {}",
        hs.provider
    );
    assert!(catalog.find_model("minimax-m2.7-highspeed").is_some());
}

#[test]
fn test_bedrock_models() {
    let catalog = test_catalog();
    let bedrock = catalog.models_by_provider("bedrock");
    assert!(!bedrock.is_empty());
}

#[test]
fn test_set_provider_url() {
    let mut catalog = test_catalog();
    let old_url = catalog.get_provider("ollama").unwrap().base_url.clone();
    assert_eq!(old_url, "http://127.0.0.1:11434/v1");

    let updated = catalog.set_provider_url("ollama", "http://192.168.1.100:11434/v1");
    assert!(updated);
    assert_eq!(
        catalog.get_provider("ollama").unwrap().base_url,
        "http://192.168.1.100:11434/v1"
    );
}

#[test]
fn test_set_provider_url_unknown() {
    let mut catalog = test_catalog();
    let initial_count = catalog.list_providers().len();
    let updated = catalog.set_provider_url("my-custom-llm", "http://localhost:9999");
    // Unknown providers are now auto-registered as custom entries
    assert!(updated);
    assert_eq!(catalog.list_providers().len(), initial_count + 1);
    assert_eq!(
        catalog.get_provider("my-custom-llm").unwrap().base_url,
        "http://localhost:9999"
    );
}

#[test]
fn test_apply_url_overrides() {
    let mut catalog = test_catalog();
    let mut overrides = BTreeMap::new();
    overrides.insert("ollama".to_string(), "http://10.0.0.5:11434/v1".to_string());
    overrides.insert("vllm".to_string(), "http://10.0.0.6:8000/v1".to_string());
    overrides.insert("nonexistent".to_string(), "http://nowhere".to_string());

    catalog.apply_url_overrides(&overrides);

    assert_eq!(
        catalog.get_provider("ollama").unwrap().base_url,
        "http://10.0.0.5:11434/v1"
    );
    assert_eq!(
        catalog.get_provider("vllm").unwrap().base_url,
        "http://10.0.0.6:8000/v1"
    );
    // lmstudio should be unchanged
    assert_eq!(
        catalog.get_provider("lmstudio").unwrap().base_url,
        "http://127.0.0.1:1234/v1"
    );
}

/// Build a synthetic catalog with regions defined inline for deterministic testing.
fn region_test_catalog() -> ModelCatalog {
    let provider_a = r#"
[provider]
id = "test-provider"
display_name = "Test Provider"
base_url = "https://api.test.com/v1"
api_key_env = "TEST_API_KEY"

[provider.regions.us]
base_url = "https://us.api.test.com/v1"

[provider.regions.cn]
base_url = "https://cn.api.test.com/v1"
api_key_env = "TEST_CN_API_KEY"

[[models]]
id = "test-model"
display_name = "Test Model"
tier = "smart"
context_window = 32768
max_output_tokens = 4096
input_cost_per_m = 1.0
output_cost_per_m = 3.0
supports_tools = true
supports_vision = false
supports_streaming = true
"#;
    let provider_b = r#"
[provider]
id = "test-provider-nokey"
display_name = "Test Provider No Key"
base_url = "https://api.nokey.com/v1"
api_key_env = "NOKEY_API_KEY"

[provider.regions.eu]
base_url = "https://eu.api.nokey.com/v1"

[[models]]
id = "nokey-model"
display_name = "NoKey Model"
tier = "fast"
context_window = 8192
max_output_tokens = 2048
input_cost_per_m = 0.5
output_cost_per_m = 1.5
supports_tools = false
supports_vision = false
supports_streaming = false
"#;
    let sources = vec![source(provider_a, false), source(provider_b, false)];
    ModelCatalog::from_sources(&sources, None)
}

#[test]
fn test_resolve_region_urls() {
    let catalog = region_test_catalog();

    // Known provider + known region -> URL resolved
    let mut sel = BTreeMap::new();
    sel.insert("test-provider".to_string(), "us".to_string());
    let urls = catalog.resolve_region_urls(&sel);
    assert_eq!(
        urls.get("test-provider").unwrap(),
        "https://us.api.test.com/v1"
    );

    // Known provider + another known region
    sel.clear();
    sel.insert("test-provider".to_string(), "cn".to_string());
    let urls = catalog.resolve_region_urls(&sel);
    assert_eq!(
        urls.get("test-provider").unwrap(),
        "https://cn.api.test.com/v1"
    );

    // Known provider + unknown region -> empty
    sel.clear();
    sel.insert("test-provider".to_string(), "jp".to_string());
    let urls = catalog.resolve_region_urls(&sel);
    assert!(urls.is_empty());
}

#[test]
fn test_resolve_region_api_keys() {
    let catalog = region_test_catalog();

    // Region with api_key_env -> returned
    let mut sel = BTreeMap::new();
    sel.insert("test-provider".to_string(), "cn".to_string());
    let keys = catalog.resolve_region_api_keys(&sel);
    assert_eq!(
        keys.get("test-provider").map(|s| s.as_str()),
        Some("TEST_CN_API_KEY")
    );

    // Region without api_key_env -> excluded
    sel.clear();
    sel.insert("test-provider".to_string(), "us".to_string());
    let keys = catalog.resolve_region_api_keys(&sel);
    assert!(!keys.contains_key("test-provider"));

    // Provider whose region has no api_key_env -> excluded
    sel.clear();
    sel.insert("test-provider-nokey".to_string(), "eu".to_string());
    let keys = catalog.resolve_region_api_keys(&sel);
    assert!(!keys.contains_key("test-provider-nokey"));
}

#[test]
fn test_resolve_region_unknown_provider() {
    let catalog = region_test_catalog();
    let mut sel = BTreeMap::new();
    sel.insert("nonexistent".to_string(), "us".to_string());
    let urls = catalog.resolve_region_urls(&sel);
    assert!(urls.is_empty());
    let keys = catalog.resolve_region_api_keys(&sel);
    assert!(keys.is_empty());
}

#[test]
fn test_codex_models_under_openai() {
    // Codex models are now merged under the "openai" provider
    let catalog = test_catalog();
    let models = catalog.models_by_provider("openai");
    assert!(models.iter().any(|m| m.id == "codex/gpt-4.1"));
    assert!(models.iter().any(|m| m.id == "codex/o4-mini"));
}

#[test]
fn test_codex_aliases() {
    let catalog = test_catalog();
    let entry = catalog.find_model("codex").unwrap();
    assert_eq!(entry.id, "codex/gpt-4.1");
}

#[test]
fn test_claude_code_provider() {
    let catalog = test_catalog();
    let cc = catalog.get_provider("claude-code").unwrap();
    assert_eq!(cc.display_name, "Claude Code");
    assert!(!cc.key_required);
}

#[test]
fn test_claude_code_models() {
    let catalog = test_catalog();
    let models = catalog.models_by_provider("claude-code");
    assert_eq!(models.len(), 3);
    assert!(models.iter().any(|m| m.id == "claude-code/opus"));
    assert!(models.iter().any(|m| m.id == "claude-code/sonnet"));
    assert!(models.iter().any(|m| m.id == "claude-code/haiku"));
}

#[test]
fn test_claude_code_aliases() {
    let catalog = test_catalog();
    let entry = catalog.find_model("claude-code").unwrap();
    assert_eq!(entry.id, "claude-code/sonnet");
}

#[test]
fn test_load_catalog_file_with_provider() {
    let toml_content = r#"
[provider]
id = "test-provider"
display_name = "Test Provider"
api_key_env = "TEST_API_KEY"
base_url = "https://api.test.example.com"
key_required = true

[[models]]
id = "test-model-1"
display_name = "Test Model 1"
provider = "test-provider"
tier = "smart"
context_window = 128000
max_output_tokens = 8192
input_cost_per_m = 1.0
output_cost_per_m = 3.0
supports_tools = true
supports_vision = false
supports_streaming = true
aliases = ["tm1"]
"#;
    let file: ModelCatalogFile = toml::from_str(toml_content).unwrap();
    let mut catalog = test_catalog();
    let initial_models = catalog.list_models().len();
    let initial_providers = catalog.list_providers().len();

    let added = catalog.merge_catalog_file(file);
    assert_eq!(added, 1);
    assert_eq!(catalog.list_models().len(), initial_models + 1);
    assert_eq!(catalog.list_providers().len(), initial_providers + 1);

    // Verify the model was added
    let model = catalog.find_model("test-model-1").unwrap();
    assert_eq!(model.provider, "test-provider");
    assert_eq!(model.tier, ModelTier::Smart);

    // Verify the provider was added
    let provider = catalog.get_provider("test-provider").unwrap();
    assert_eq!(provider.display_name, "Test Provider");
    assert_eq!(provider.base_url, "https://api.test.example.com");
    assert_eq!(provider.model_count, 1);

    // Verify alias was registered
    let aliased = catalog.find_model("tm1").unwrap();
    assert_eq!(aliased.id, "test-model-1");
}

#[test]
fn test_merge_catalog_keeps_existing_api_key_env_when_incoming_empty() {
    let mut catalog = test_catalog();
    let original_env = catalog
        .get_provider("deepseek")
        .expect("deepseek provider should exist in test catalog")
        .api_key_env
        .clone();
    assert!(!original_env.is_empty());

    let toml_content = r#"
[provider]
id = "deepseek"
display_name = "DeepSeek"
api_key_env = ""
base_url = "https://api.deepseek.com/v1"
key_required = true
"#;
    let file: ModelCatalogFile = toml::from_str(toml_content).unwrap();
    let added = catalog.merge_catalog_file(file);
    assert_eq!(added, 0);

    let merged = catalog
        .get_provider("deepseek")
        .expect("deepseek provider should still exist");
    assert_eq!(merged.api_key_env, original_env);
}

#[test]
fn test_load_catalog_file_without_provider() {
    let toml_content = r#"
[[models]]
id = "test-standalone-model"
display_name = "Standalone Model"
provider = "anthropic"
tier = "fast"
context_window = 32000
max_output_tokens = 4096
input_cost_per_m = 0.5
output_cost_per_m = 1.0
supports_tools = true
supports_vision = false
supports_streaming = true
aliases = []
"#;
    let file: ModelCatalogFile = toml::from_str(toml_content).unwrap();
    assert!(file.provider.is_none());

    let mut catalog = test_catalog();
    let added = catalog.merge_catalog_file(file);
    assert_eq!(added, 1);

    let model = catalog.find_model("test-standalone-model").unwrap();
    assert_eq!(model.provider, "anthropic");
}

#[test]
fn test_merge_catalog_skips_duplicate_models() {
    let toml_content = r#"
[[models]]
id = "claude-sonnet-4-6"
display_name = "Claude Sonnet 4.6"
provider = "anthropic"
tier = "smart"
context_window = 200000
max_output_tokens = 64000
input_cost_per_m = 3.0
output_cost_per_m = 15.0
supports_tools = true
supports_vision = true
supports_streaming = true
aliases = []
"#;
    let file: ModelCatalogFile = toml::from_str(toml_content).unwrap();
    let mut catalog = test_catalog();
    let initial_models = catalog.list_models().len();

    let added = catalog.merge_catalog_file(file);
    assert_eq!(added, 0); // Already exists
    assert_eq!(catalog.list_models().len(), initial_models);
}

#[test]
fn test_load_cached_catalog_from_dir() {
    let dir = tempfile::tempdir().unwrap();
    let toml_content = r#"
[provider]
id = "cached-provider"
display_name = "Cached Provider"
api_key_env = "CACHED_API_KEY"
base_url = "https://api.cached.example.com"
key_required = true

[[models]]
id = "cached-model-1"
display_name = "Cached Model 1"
provider = "cached-provider"
tier = "balanced"
context_window = 64000
max_output_tokens = 4096
input_cost_per_m = 0.5
output_cost_per_m = 1.5
supports_tools = true
supports_vision = false
supports_streaming = true
aliases = []
"#;
    std::fs::write(dir.path().join("cached.toml"), toml_content).unwrap();

    let mut catalog = test_catalog();
    let added = catalog.load_cached_catalog(dir.path()).unwrap();
    assert_eq!(added, 1);

    let model = catalog.find_model("cached-model-1").unwrap();
    assert_eq!(model.provider, "cached-provider");

    let provider = catalog.get_provider("cached-provider").unwrap();
    assert_eq!(provider.base_url, "https://api.cached.example.com");
}

#[test]
fn test_builtin_toml_files_parse() {
    // Verify all TOML catalog files in catalog/providers/ are valid
    let catalog_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("catalog")
        .join("providers");
    if catalog_dir.is_dir() {
        let mut total_models = 0;
        let mut total_providers = 0;
        for entry in std::fs::read_dir(&catalog_dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("toml") {
                let data = std::fs::read_to_string(&path).unwrap();
                let file: ModelCatalogFile = toml::from_str(&data).unwrap_or_else(|e| {
                    panic!("Failed to parse {}: {e}", path.display());
                });
                if file.provider.is_some() {
                    total_providers += 1;
                }
                total_models += file.models.len();
            }
        }
        // We expect at least 25 providers and 100 models
        assert!(
            total_providers >= 25,
            "Expected at least 25 providers, got {total_providers}"
        );
        assert!(
            total_models >= 100,
            "Expected at least 100 models, got {total_models}"
        );
    }
}

#[test]
fn test_parse_remote_catalog_without_provider_on_models() {
    // Remote model-catalog repo omits `provider` on each [[models]] entry
    // because it's already in the [provider] section.
    let toml_content = r#"
[provider]
id = "test-remote"
display_name = "Test Remote"
api_key_env = "TEST_REMOTE_KEY"
base_url = "https://api.test-remote.example.com"
key_required = true

[[models]]
id = "test-remote-model-1"
display_name = "Test Remote Model 1"
tier = "frontier"
context_window = 200000
max_output_tokens = 128000
input_cost_per_m = 5.0
output_cost_per_m = 25.0
supports_tools = true
supports_vision = true
supports_streaming = true
aliases = ["trm1"]
"#;
    let file: ModelCatalogFile =
        toml::from_str(toml_content).expect("should parse without provider on models");
    assert_eq!(file.models.len(), 1);
    assert!(file.models[0].provider.is_empty());

    let mut catalog = test_catalog();
    let added = catalog.merge_catalog_file(file);
    assert_eq!(added, 1);

    let model = catalog.find_model("test-remote-model-1").unwrap();
    assert_eq!(model.provider, "test-remote");
}

#[test]
fn test_media_capabilities_parsed_from_toml() {
    let toml_content = r#"
[provider]
id = "testprov"
display_name = "Test Provider"
api_key_env = "TEST_KEY"
base_url = "https://api.test.com/v1"
key_required = true
media_capabilities = ["image_generation", "text_to_speech"]

[[models]]
id = "test-model"
display_name = "Test Model"
tier = "smart"
context_window = 128000
max_output_tokens = 4096
input_cost_per_m = 1.0
output_cost_per_m = 2.0
supports_tools = true
supports_vision = false
supports_streaming = true
"#;
    let catalog = ModelCatalog::from_sources(&[source(toml_content, false)], None);
    let providers = catalog.list_providers();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].id, "testprov");
    assert_eq!(providers[0].media_capabilities.len(), 2);
    assert!(providers[0]
        .media_capabilities
        .contains(&"image_generation".to_string()));
    assert!(providers[0]
        .media_capabilities
        .contains(&"text_to_speech".to_string()));
}

#[test]
fn test_media_capabilities_defaults_to_empty() {
    let toml_content = r#"
[provider]
id = "noprov"
display_name = "No Media"
api_key_env = "NM_KEY"
base_url = "https://api.nomedia.com"
key_required = true

[[models]]
id = "nm-1"
display_name = "NM 1"
tier = "fast"
context_window = 8000
max_output_tokens = 2000
input_cost_per_m = 0.5
output_cost_per_m = 1.0
supports_tools = false
supports_vision = false
supports_streaming = true
"#;
    let catalog = ModelCatalog::from_sources(&[source(toml_content, false)], None);
    let providers = catalog.list_providers();
    assert_eq!(providers.len(), 1);
    assert!(providers[0].media_capabilities.is_empty());
}

#[test]
fn test_alibaba_coding_plan_provider() {
    let catalog = test_catalog();
    let provider = catalog
        .get_provider("alibaba-coding-plan")
        .expect("alibaba-coding-plan provider should be registered");
    assert_eq!(provider.display_name, "Alibaba Coding Plan (Intl)");
    assert_eq!(provider.api_key_env, "ALIBABA_CODING_PLAN_API_KEY");
    assert_eq!(
        provider.base_url,
        "https://coding-intl.dashscope.aliyuncs.com/v1"
    );
    assert!(provider.key_required);
}

#[test]
fn test_alibaba_coding_plan_has_models() {
    // Smoke check only — the exact model set is owned by the upstream
    // librefang-registry repo and changes over time. Specific model
    // coverage is asserted by name in the sibling tests below.
    let catalog = test_catalog();
    let models = catalog.models_by_provider("alibaba-coding-plan");
    assert!(
        !models.is_empty(),
        "alibaba-coding-plan should expose at least one model"
    );
}

#[test]
fn test_alibaba_coding_plan_zero_cost() {
    let catalog = test_catalog();
    let qwen36plus = catalog
        .find_model("alibaba-coding-plan/qwen3.6-plus")
        .expect("qwen3.6-plus model should be registered");
    assert_eq!(qwen36plus.input_cost_per_m, 0.0);
    assert_eq!(qwen36plus.output_cost_per_m, 0.0);
}

#[test]
fn test_alibaba_coding_plan_vision_models() {
    let catalog = test_catalog();
    let qwen36plus = catalog
        .find_model("alibaba-coding-plan/qwen3.6-plus")
        .expect("qwen3.6-plus model should be registered");
    assert!(qwen36plus.supports_vision);
    assert_eq!(qwen36plus.tier, ModelTier::Smart);
    assert_eq!(qwen36plus.context_window, 1_000_000);
}

#[test]
fn test_alibaba_coding_plan_coder_models() {
    let catalog = test_catalog();
    let coder_plus = catalog
        .find_model("alibaba-coding-plan/qwen3-coder-plus")
        .expect("qwen3-coder-plus model should be registered");
    assert_eq!(coder_plus.tier, ModelTier::Smart);
    assert_eq!(coder_plus.context_window, 1_000_000);

    let coder_next = catalog
        .find_model("alibaba-coding-plan/qwen3-coder-next")
        .expect("qwen3-coder-next model should be registered");
    assert_eq!(coder_next.tier, ModelTier::Frontier);
    assert_eq!(coder_next.context_window, 262_144);
}

#[test]
fn test_alibaba_coding_plan_all_models_support_tools() {
    let catalog = test_catalog();
    let models = catalog.models_by_provider("alibaba-coding-plan");
    for model in models {
        assert!(
            model.supports_tools,
            "Model {} should support tools",
            model.id
        );
        assert!(
            model.supports_streaming,
            "Model {} should support streaming",
            model.id
        );
    }
}

/// Refs #8591. The operator's `model_overrides.json` policy wins field by
/// field over the entry's declaration — including an explicit empty set, which
/// declares "no effort enum" — and absent fields defer to the entry.
#[test]
fn effective_reasoning_policy_override_wins_field_by_field() {
    let mut catalog = test_catalog();
    let mut entry = catalog.find_model("claude-sonnet-4-6").unwrap().clone();
    entry.supported_efforts = vec!["low".to_string(), "high".to_string()];
    entry.default_effort = Some("low".to_string());
    let key = format!("{}:{}", entry.provider, entry.id);

    // No override: the entry's own declaration, untouched.
    let policy = catalog.effective_reasoning_policy(&entry);
    assert_eq!(policy.supported_efforts, vec!["low", "high"]);
    assert_eq!(policy.default_effort.as_deref(), Some("low"));
    assert!(policy.off_allowed && !policy.mandatory);

    // An override replaces the set wholesale (widening a gateway model's
    // rungs) and can flip the off flags without touching the set.
    catalog.set_overrides(
        key.clone(),
        ModelOverrides {
            supported_efforts: Some(vec!["minimal".to_string(), "xhigh".to_string()]),
            off_allowed: Some(false),
            mandatory: Some(true),
            ..Default::default()
        },
    );
    let policy = catalog.effective_reasoning_policy(&entry);
    assert_eq!(policy.supported_efforts, vec!["minimal", "xhigh"]);
    assert_eq!(
        policy.default_effort.as_deref(),
        Some("low"),
        "an untouched field still defers to the entry",
    );
    assert!(!policy.off_allowed);
    assert!(policy.mandatory);

    // `Some(vec![])` declares "budget-controlled", not "inherit".
    catalog.set_overrides(
        key,
        ModelOverrides {
            supported_efforts: Some(Vec::new()),
            ..Default::default()
        },
    );
    let policy = catalog.effective_reasoning_policy(&entry);
    assert!(
        policy.supported_efforts.is_empty(),
        "an explicit empty declaration must win over the entry",
    );
    assert!(
        !policy.is_declared(),
        "the empty override is itself the declaration that this model has no enum",
    );
}

/// Refs #4745. With no override, effective capabilities equal the catalog
/// entry's declared values byte-for-byte.
#[test]
fn effective_capabilities_no_override_returns_catalog_values() {
    let catalog = test_catalog();
    let entry = catalog.find_model("claude-sonnet-4-6").unwrap().clone();
    let eff = catalog.effective_capabilities(&entry);
    assert_eq!(eff.supports_tools, entry.supports_tools);
    assert_eq!(eff.supports_vision, entry.supports_vision);
    assert_eq!(eff.supports_streaming, entry.supports_streaming);
    assert_eq!(eff.supports_thinking, entry.supports_thinking);
}

/// Refs #4745. A user override of `supports_tools = Some(false)` flips the
/// effective value off even when the catalog declares the model as
/// tool-capable. Other capabilities stay at the catalog default since
/// their override fields are `None`.
#[test]
fn effective_capabilities_override_can_force_off() {
    let mut catalog = test_catalog();
    let entry = catalog.find_model("claude-sonnet-4-6").unwrap().clone();
    // sanity — the test is meaningful only when the catalog says tools=true.
    assert!(entry.supports_tools);
    let key = format!("{}:{}", entry.provider, entry.id);
    catalog.set_overrides(
        key,
        ModelOverrides {
            supports_tools: Some(false),
            ..Default::default()
        },
    );
    let eff = catalog.effective_capabilities(&entry);
    assert!(!eff.supports_tools, "override should force tools off");
    assert_eq!(eff.supports_vision, entry.supports_vision);
    assert_eq!(eff.supports_streaming, entry.supports_streaming);
    assert_eq!(eff.supports_thinking, entry.supports_thinking);
}

/// Refs #4745. A user override can also force a capability ON when the
/// catalog declares it as unsupported — this is the headline use case
/// (the issue: provider's `capabilities` field is wrong/missing).
#[test]
fn effective_capabilities_override_can_force_on() {
    let mut catalog = test_catalog();
    // Pick any model where supports_thinking is false in the catalog so
    // the override flip is observable. Using a custom-added entry keeps
    // the test resilient to upstream catalog churn.
    catalog.add_custom_model(ModelCatalogEntry {
        id: "test-no-thinking".to_string(),
        display_name: "Test Model".to_string(),
        provider: "test-provider".to_string(),
        tier: ModelTier::Custom,
        context_window: 8_192,
        max_output_tokens: 2_048,
        input_cost_per_m: 0.0,
        output_cost_per_m: 0.0,
        supports_tools: false,
        supports_vision: false,
        supports_streaming: false,
        supports_thinking: false,
        ..Default::default()
    });
    let entry = catalog.find_model("test-no-thinking").unwrap().clone();
    let key = format!("{}:{}", entry.provider, entry.id);
    catalog.set_overrides(
        key,
        ModelOverrides {
            supports_thinking: Some(true),
            supports_vision: Some(true),
            ..Default::default()
        },
    );
    let eff = catalog.effective_capabilities(&entry);
    assert!(eff.supports_thinking);
    assert!(eff.supports_vision);
    assert!(!eff.supports_tools);
    assert!(!eff.supports_streaming);
}

/// Refs #4745. `effective_capabilities_for` resolves by id-or-alias and
/// applies overrides keyed by `provider:id`.
#[test]
fn effective_capabilities_for_resolves_by_alias() {
    let mut catalog = test_catalog();
    let entry = catalog.find_model("sonnet").unwrap().clone();
    let key = format!("{}:{}", entry.provider, entry.id);
    catalog.set_overrides(
        key,
        ModelOverrides {
            supports_vision: Some(false),
            ..Default::default()
        },
    );
    let eff = catalog
        .effective_capabilities_for("sonnet")
        .expect("alias should resolve");
    assert!(!eff.supports_vision);
}

// ---------------------------------------------------------------------------
// #7774: the operator's capacity-limit overrides — context window and max
// output tokens — must beat whatever the catalog carries for the model, and
// must apply even when the catalog carries nothing at all.
// ---------------------------------------------------------------------------

/// A locally discovered model, standing in for what `merge_discovered_models`
/// produces: an entry whose window is whatever the discovery pass assumed
/// rather than anything the model reported.
fn discovered_entry(id: &str, context_window: u64, max_output_tokens: u64) -> ModelCatalogEntry {
    ModelCatalogEntry {
        id: id.to_string(),
        display_name: format!("{id} (litellm)"),
        provider: "litellm".to_string(),
        tier: ModelTier::Local,
        context_window,
        max_output_tokens,
        ..Default::default()
    }
}

/// Refs #7774. With no override, effective limits equal the catalog entry's
/// declared values — the backward-compatibility guarantee for every install
/// that never touches the new fields.
#[test]
fn effective_limits_without_an_override_are_the_catalog_values() {
    let catalog = test_catalog();
    let entry = catalog.find_model("claude-sonnet-4-6").unwrap().clone();
    assert!(entry.context_window > 0, "fixture sanity");
    let lim = catalog.effective_limits(&entry);
    assert_eq!(lim.context_window, Some(entry.context_window));
    assert_eq!(lim.max_output_tokens, Some(entry.max_output_tokens));
}

/// Refs #7774 (and the precedence contract against #7780). The operator's
/// override wins over the value discovery put on the entry — that is the whole
/// point of the layer: a probe reporting a plausible-but-wrong window is
/// exactly what the operator is correcting.
#[test]
fn an_operator_override_beats_the_discovered_context_window() {
    let mut catalog = test_catalog();
    catalog.add_custom_model(discovered_entry(
        "sensor-model-generic-high",
        131_072,
        16_384,
    ));
    let entry = catalog
        .find_model("sensor-model-generic-high")
        .unwrap()
        .clone();
    catalog.set_overrides(
        "litellm:sensor-model-generic-high".to_string(),
        ModelOverrides {
            context_window: Some(16_384),
            max_output_tokens: Some(4_096),
            ..Default::default()
        },
    );
    let lim = catalog.effective_limits(&entry);
    assert_eq!(lim.context_window, Some(16_384), "override must win");
    assert_eq!(lim.max_output_tokens, Some(4_096), "override must win");
}

/// Refs #7774. Each limit is independent: overriding the window leaves the
/// output cap on its catalog value rather than blanking it.
#[test]
fn overriding_one_limit_leaves_the_other_on_the_catalog_value() {
    let mut catalog = test_catalog();
    catalog.add_custom_model(discovered_entry("half-known", 131_072, 16_384));
    let entry = catalog.find_model("half-known").unwrap().clone();
    catalog.set_overrides(
        "litellm:half-known".to_string(),
        ModelOverrides {
            context_window: Some(32_768),
            ..Default::default()
        },
    );
    let lim = catalog.effective_limits(&entry);
    assert_eq!(lim.context_window, Some(32_768));
    assert_eq!(lim.max_output_tokens, Some(16_384));
}

/// Refs #7774. A zero on either side is "unknown", never a limit. An override
/// cleared to `0` must not pin a model's window to zero tokens and poison the
/// budget math the way `ModelCatalogEntry::context_window` warns about.
#[test]
fn a_zero_override_is_ignored_and_a_zero_catalog_value_reports_unknown() {
    let mut catalog = test_catalog();
    catalog.add_custom_model(discovered_entry("zeroed", 65_536, 0));
    let entry = catalog.find_model("zeroed").unwrap().clone();
    catalog.set_overrides(
        "litellm:zeroed".to_string(),
        ModelOverrides {
            context_window: Some(0),
            ..Default::default()
        },
    );
    let lim = catalog.effective_limits(&entry);
    assert_eq!(lim.context_window, Some(65_536), "zero override ignored");
    assert_eq!(lim.max_output_tokens, None, "zero catalog value is unknown");
}

/// Refs #7774. The reported case: a gateway-served model that no catalog knows.
/// `find_model_for_manifest` misses, so an override reachable only through a
/// catalog entry would be unreachable — the key-based lookup is what makes the
/// field usable here at all.
#[test]
fn an_override_applies_to_a_model_the_catalog_does_not_know() {
    let mut catalog = test_catalog();
    assert!(
        catalog
            .find_model_for_manifest("litellm", "sensor-model-generic-high")
            .is_none(),
        "fixture sanity: the model must be absent from the catalog"
    );
    catalog.set_overrides(
        "litellm:sensor-model-generic-high".to_string(),
        ModelOverrides {
            context_window: Some(16_384),
            ..Default::default()
        },
    );
    let lim = catalog.effective_limits_for_manifest("litellm", "sensor-model-generic-high");
    assert_eq!(lim.context_window, Some(16_384));
    assert_eq!(lim.max_output_tokens, None);
}

/// Refs #7774. No override and no catalog entry resolves to nothing, leaving
/// the caller's own fallback (and its warning) in place. Pins the pre-change
/// behaviour for the unknown-model path.
#[test]
fn an_unknown_model_with_no_override_resolves_to_nothing() {
    let catalog = test_catalog();
    let lim = catalog.effective_limits_for_manifest("litellm", "sensor-model-generic-high");
    assert_eq!(lim.context_window, None);
    assert_eq!(lim.max_output_tokens, None);
}

/// The catalog rung of the `max_tokens` chain, driven through the same method `agent_execution.rs` calls: when neither the agent nor the per-model preference names a budget, the *effective* ceiling decides it, so an operator's `max_output_tokens` correction of a registry figure is what the turn asks for — not the figure it corrects.
/// Reading the raw entry instead would ignore the override that exists to correct it, and assembling the rung by hand would keep passing even if the execution path stopped asking the catalog at all.
#[test]
fn an_operator_override_beats_the_catalog_ceiling_for_an_unset_budget() {
    use librefang_types::agent::ModelConfig;

    let mut catalog = test_catalog();
    catalog.add_custom_model(ModelCatalogEntry {
        id: "capped".to_string(),
        provider: "litellm".to_string(),
        context_window: 200_000,
        max_output_tokens: 16_384,
        limits_known: true,
        ..Default::default()
    });
    catalog.set_overrides(
        "litellm:capped".to_string(),
        ModelOverrides {
            max_output_tokens: Some(8_192),
            ..Default::default()
        },
    );

    let limits = catalog.effective_limits_for_manifest("litellm", "capped");
    assert_eq!(
        limits.max_output_tokens,
        Some(8_192),
        "the override is the effective ceiling"
    );

    let agent = ModelConfig {
        provider: "litellm".to_string(),
        model: "capped".to_string(),
        ..Default::default()
    };
    let resolved = catalog.resolve_turn_inference_params(&agent);
    assert_eq!(
        resolved.max_tokens, 8_192,
        "an unset budget takes the correction, not the registry's 16_384"
    );
}

/// A model with no override anywhere still answers an unset budget from its own catalog ceiling — 4096 is only the fallback for a model nothing knows.
#[test]
fn a_catalog_ceiling_answers_an_unset_budget_through_the_execution_method() {
    use librefang_types::agent::ModelConfig;

    let mut catalog = test_catalog();
    catalog.add_custom_model(ModelCatalogEntry {
        id: "capped".to_string(),
        provider: "litellm".to_string(),
        context_window: 200_000,
        max_output_tokens: 65_536,
        limits_known: true,
        ..Default::default()
    });

    let agent = ModelConfig {
        provider: "litellm".to_string(),
        model: "capped".to_string(),
        ..Default::default()
    };
    let resolved = catalog.resolve_turn_inference_params(&agent);
    assert_eq!(
        resolved.max_tokens, 65_536,
        "the turn must ask the endpoint for its registered ceiling"
    );
}

/// Refs #7774 / #6423. When the catalog reconciles a bare manifest model to a
/// prefixed entry id, the key the operator typed — the manifest's own
/// `provider:model` — is honoured, and the entry's key still works as the
/// second candidate.
#[test]
fn both_the_manifest_key_and_the_reconciled_entry_key_are_honoured() {
    let mut catalog = test_catalog();
    catalog.add_custom_model(ModelCatalogEntry {
        id: "openrouter/acme/mini".to_string(),
        display_name: "Acme Mini".to_string(),
        provider: "openrouter".to_string(),
        tier: ModelTier::Custom,
        context_window: 131_072,
        max_output_tokens: 16_384,
        ..Default::default()
    });
    // Reconciled entry key only.
    catalog.set_overrides(
        "openrouter:openrouter/acme/mini".to_string(),
        ModelOverrides {
            context_window: Some(64_000),
            ..Default::default()
        },
    );
    assert_eq!(
        catalog
            .effective_limits_for_manifest("openrouter", "acme/mini")
            .context_window,
        Some(64_000),
        "the reconciled entry key must be consulted"
    );
    // Manifest key present as well — it wins, because it is the id the
    // operator sees and typed against.
    catalog.set_overrides(
        "openrouter:acme/mini".to_string(),
        ModelOverrides {
            context_window: Some(48_000),
            ..Default::default()
        },
    );
    assert_eq!(
        catalog
            .effective_limits_for_manifest("openrouter", "acme/mini")
            .context_window,
        Some(48_000),
        "the manifest key must win over the reconciled entry key"
    );
}

/// Refs #7774. The override lives in `model_overrides.json`, not on the catalog
/// entry, so a registry sync that rewrites the entry cannot erase it — the
/// specific failure the dashboard used to document as "overwritten on registry
/// sync".
#[test]
fn a_limit_override_survives_a_catalog_reload() {
    let mut catalog = test_catalog();
    catalog.add_custom_model(discovered_entry("resync-me", 131_072, 16_384));
    catalog.set_overrides(
        "litellm:resync-me".to_string(),
        ModelOverrides {
            context_window: Some(24_000),
            ..Default::default()
        },
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("model_overrides.json");
    catalog.save_overrides(&path).expect("save");

    // A fresh catalog stands in for the post-sync state: the entry is
    // re-created from the registry with its declared window, and the override
    // file is loaded back on top.
    let mut resynced = test_catalog();
    resynced.add_custom_model(discovered_entry("resync-me", 131_072, 16_384));
    resynced.load_overrides(&path);
    let entry = resynced.find_model("resync-me").unwrap().clone();
    assert_eq!(
        entry.context_window, 131_072,
        "the entry itself is untouched"
    );
    assert_eq!(
        resynced.effective_limits(&entry).context_window,
        Some(24_000),
        "the override survives the sync"
    );
}

// ---------------------------------------------------------------------------
// #5137: malformed user config files must be skipped per-file (and logged),
// not silently revert the whole catalog / clobber existing state.
// ---------------------------------------------------------------------------

/// A syntactically broken provider TOML must not take down the sibling
/// valid providers in the same directory. Before #5137 the parse used
/// `if let Ok(...)` and a broken file just vanished with no log; the valid
/// providers still loaded, but a single malformed registry file could
/// previously mask which file was at fault. This pins the per-file skip
/// behaviour so a future refactor can't regress to all-or-nothing.
#[test]
fn malformed_provider_toml_is_skipped_valid_ones_still_load() {
    let tmp = tempfile::tempdir().unwrap();
    let providers_dir = tmp.path().join("providers");
    std::fs::create_dir_all(&providers_dir).unwrap();

    std::fs::write(
        providers_dir.join("good.toml"),
        r#"[provider]
id = "goodprov"
display_name = "Good Provider"
api_key_env = "GOOD_API_KEY"
base_url = "https://good.test"
"#,
    )
    .unwrap();
    // Deliberately broken TOML (unterminated string / bad table).
    std::fs::write(providers_dir.join("broken.toml"), "[provider\nid = \"oops").unwrap();

    let catalog = ModelCatalog::new_from_dir_with_registry(&providers_dir, None);
    assert!(
        catalog.get_provider("goodprov").is_some(),
        "valid provider must still load even though a sibling file is malformed"
    );
}

/// `load_suppressed` on a malformed JSON file must NOT wipe the in-memory
/// suppressed set. Before #5137 the nested `if let Ok(...)` meant a parse
/// error left the set untouched only by accident; a refactor that moved the
/// assignment out would have silently un-suppressed every provider. This
/// pins the contract explicitly.
#[test]
fn load_suppressed_keeps_existing_set_on_parse_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("suppressed.json");
    std::fs::write(&path, "{ this is not json }").unwrap();

    let mut catalog = test_catalog();
    catalog.suppress_provider("openai");
    assert!(catalog.is_suppressed("openai"));

    catalog.load_suppressed(&path);

    assert!(
        catalog.is_suppressed("openai"),
        "a malformed suppressed.json must not silently un-suppress providers (#5137)"
    );
}

/// Same contract for `load_overrides`: a malformed overrides.json must not
/// silently drop the operator's per-model tuning.
#[test]
fn load_overrides_keeps_existing_on_parse_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("overrides.json");
    std::fs::write(&path, "not-valid-json").unwrap();

    let mut catalog = test_catalog();
    let entry = catalog.find_model("sonnet").unwrap().clone();
    let key = format!("{}:{}", entry.provider, entry.id);
    catalog.set_overrides(
        key.clone(),
        ModelOverrides {
            supports_vision: Some(false),
            ..Default::default()
        },
    );
    assert!(catalog.get_overrides(&key).is_some());

    catalog.load_overrides(&path);

    assert!(
        catalog.get_overrides(&key).is_some(),
        "a malformed overrides.json must not silently drop existing overrides (#5137)"
    );
}

/// #8616 review: the reasoning tokens in a hand-edited `model_overrides.json`
/// go to the provider wire verbatim, so an unspellable one is dropped with a
/// warning instead of panicking or failing the whole file. The operator's
/// unrelated tuning in the same entry survives.
#[test]
fn load_overrides_drops_invalid_reasoning_tokens_without_panicking() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("overrides.json");
    std::fs::write(
        &path,
        serde_json::json!({
            "openai:gpt-4o-mini": {
                "temperature": 0.3,
                "supported_efforts": ["low", "extra high", "high low"],
                "default_effort": "high low"
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut catalog = test_catalog();
    catalog.load_overrides(&path);

    let overrides = catalog
        .get_overrides("openai:gpt-4o-mini")
        .expect("the entry, and the fields around the bad token, survive");
    assert_eq!(overrides.temperature, Some(0.3));
    assert_eq!(
        overrides.supported_efforts,
        Some(vec!["low".to_string()]),
        "only the structurally invalid tokens are dropped"
    );
    assert_eq!(
        overrides.default_effort, None,
        "an invalid default defers to the catalog entry"
    );
}

/// A catalog entry carries the same declaration, so it is rejected at load
/// time rather than skipped silently: the error names the offending token.
#[test]
fn a_catalog_entry_with_an_invalid_reasoning_token_is_rejected() {
    let base = ModelCatalogEntry {
        id: "gateway-model".to_string(),
        display_name: "Gateway model".to_string(),
        provider: "openai".to_string(),
        context_window: 64_000,
        max_output_tokens: 8_192,
        ..Default::default()
    };
    assert!(base.clone().validate().is_ok());

    let wide = ModelCatalogEntry {
        supported_efforts: vec!["low".to_string(), "high".to_string()],
        default_effort: Some("low".to_string()),
        ..base.clone()
    };
    assert!(wide.validate().is_ok());

    let bad_set = ModelCatalogEntry {
        supported_efforts: vec!["extra high".to_string()],
        ..base.clone()
    };
    let err = bad_set.validate().expect_err("must be rejected");
    assert!(err.contains("extra high"), "{err}");

    let bad_default = ModelCatalogEntry {
        default_effort: Some("high low".to_string()),
        ..base
    };
    let err = bad_default.validate().expect_err("must be rejected");
    assert!(err.contains("high low"), "{err}");
}

#[test]
fn model_overrides_context_window_and_max_output_tokens_survive_a_registry_resync() {
    let mut catalog = ModelCatalog::from_entries(
        vec![ModelCatalogEntry {
            id: "test/model-a".to_string(),
            display_name: "Test Model A".to_string(),
            provider: "openrouter".to_string(),
            tier: ModelTier::Smart,
            context_window: 100_000,
            max_output_tokens: 4_096,
            ..Default::default()
        }],
        vec![],
    );
    let key = "openrouter:test/model-a".to_string();
    catalog.set_overrides(
        key.clone(),
        ModelOverrides {
            context_window: Some(32_768),
            max_output_tokens: Some(2_048),
            ..Default::default()
        },
    );

    catalog.reconcile_live_provider_models(
        "openrouter",
        vec!["test/model-a".to_string()],
        vec![ModelCatalogEntry {
            id: "test/model-a".to_string(),
            display_name: "Test Model A".to_string(),
            provider: "openrouter".to_string(),
            tier: ModelTier::Smart,
            context_window: 500_000,
            max_output_tokens: 65_536,
            ..Default::default()
        }],
    );

    let entry = catalog
        .find_model("test/model-a")
        .expect("entry survives resync");
    assert_eq!(
        entry.context_window, 500_000,
        "the raw catalog value IS replaced by the resync — proves a direct field edit would not survive"
    );
    let limits = catalog.effective_limits(entry);
    assert_eq!(
        limits.context_window,
        Some(32_768),
        "the override must still win after the resync replaced the catalog entry"
    );
    assert_eq!(
        limits.max_output_tokens,
        Some(2_048),
        "same guarantee for max_output_tokens"
    );
    assert!(
        catalog.get_overrides(&key).is_some(),
        "the override entry itself must not be dropped by the resync"
    );
}

#[test]
fn managed_everyapi_registration_is_auto_detected_and_builtin() {
    let mut catalog = ModelCatalog::default();
    assert!(catalog.ensure_managed_everyapi("https://api-cn.everyapi.ai/v1"));
    let provider = catalog.get_provider("everyapi").unwrap();
    assert_eq!(provider.base_url, "https://api-cn.everyapi.ai/v1");
    assert_eq!(provider.auth_status, AuthStatus::AutoDetected);
    assert!(!provider.is_custom);
    assert!(provider.cli_managed);
}

#[test]
fn managed_everyapi_registration_honors_suppression() {
    let mut catalog = ModelCatalog::default();
    catalog.suppress_provider("everyapi");
    assert!(!catalog.ensure_managed_everyapi("https://api.everyapi.ai/v1"));
    assert!(catalog.get_provider("everyapi").is_none());
}

#[test]
fn explicit_url_converts_managed_everyapi_to_custom() {
    let mut catalog = ModelCatalog::default();
    assert!(catalog.ensure_managed_everyapi("https://api.everyapi.ai/v1"));
    assert!(catalog.set_provider_url("everyapi", "https://relay.example/v1"));
    let provider = catalog.get_provider("everyapi").unwrap();
    assert_eq!(provider.base_url, "https://relay.example/v1");
    assert_eq!(provider.auth_status, AuthStatus::Configured);
    assert!(provider.is_custom);
    assert!(
        !provider.cli_managed,
        "a user-set URL takes the entry out of CLI management"
    );
}

#[test]
fn explicit_everyapi_registration_survives_without_a_registry_entry() {
    let mut catalog = ModelCatalog::default();
    assert!(catalog.ensure_explicit_everyapi("https://relay.example/v1/", "MY_EVERYAPI_KEY", true));
    let provider = catalog.get_provider("everyapi").unwrap();
    assert_eq!(provider.base_url, "https://relay.example/v1");
    assert_eq!(provider.api_key_env, "MY_EVERYAPI_KEY");
    assert_eq!(provider.auth_status, AuthStatus::Configured);
    assert!(provider.is_custom);
    assert!(!provider.cli_managed);
}

/// Provenance must survive a CLI login that predates the explicit config, and the explicit side must win.
/// Reading `!is_custom` as "CLI-managed" instead let the credential process keep rewriting `base_url` afterwards.
#[test]
fn explicit_registration_takes_the_entry_back_from_cli_management() {
    let mut catalog = ModelCatalog::default();
    assert!(catalog.ensure_managed_everyapi("https://api.everyapi.ai/v1"));
    assert!(catalog.get_provider("everyapi").unwrap().cli_managed);

    assert!(catalog.ensure_explicit_everyapi("https://relay.example/v1", "MY_EVERYAPI_KEY", true));
    let provider = catalog.get_provider("everyapi").unwrap();
    assert!(!provider.cli_managed);
    assert_eq!(provider.base_url, "https://relay.example/v1");

    // And the credential process can no longer reclaim it.
    assert!(!catalog.ensure_managed_everyapi("https://api-cn.everyapi.ai/v1"));
    assert_eq!(
        catalog.get_provider("everyapi").unwrap().base_url,
        "https://relay.example/v1"
    );
}

/// Installing a provider file at runtime — the registry install route behind the dashboard's "Connect EveryAPI gateway" action — is an explicit configuration, so it takes the entry back without waiting for the next boot to reclassify it.
#[test]
fn a_provider_file_merge_clears_cli_management() {
    let mut catalog = ModelCatalog::default();
    assert!(catalog.ensure_managed_everyapi("https://api.everyapi.ai/v1"));

    catalog.merge_catalog_file(librefang_types::model_catalog::ModelCatalogFile {
        provider: Some(librefang_types::model_catalog::ProviderCatalogToml {
            id: "everyapi".to_string(),
            display_name: "EveryAPI".to_string(),
            api_key_env: "MY_EVERYAPI_KEY".to_string(),
            base_url: "https://relay.self-hosted.example/v1".to_string(),
            key_required: true,
            signup_url: None,
            regions: std::collections::HashMap::new(),
            media_capabilities: Vec::new(),
            discover_models: false,
        }),
        models: Vec::new(),
    });

    let provider = catalog.get_provider("everyapi").unwrap();
    assert!(!provider.cli_managed);
    assert_eq!(provider.api_key_env, "MY_EVERYAPI_KEY");
    assert_eq!(provider.base_url, "https://relay.self-hosted.example/v1");
}

/// A payload that leaves `api_key_env` empty keeps the previous env var, but it still overwrites `base_url` — so it must take the entry back too.
/// Tying the hand-off to the `api_key_env` branch instead would leave the endpoint the file just set exposed to the next credential refresh.
#[test]
fn a_provider_file_merge_without_a_key_env_still_clears_cli_management() {
    let mut catalog = ModelCatalog::default();
    assert!(catalog.ensure_managed_everyapi("https://api.everyapi.ai/v1"));

    catalog.merge_catalog_file(librefang_types::model_catalog::ModelCatalogFile {
        provider: Some(librefang_types::model_catalog::ProviderCatalogToml {
            id: "everyapi".to_string(),
            display_name: "EveryAPI".to_string(),
            api_key_env: String::new(),
            base_url: "https://relay.self-hosted.example/v1".to_string(),
            key_required: true,
            signup_url: None,
            regions: std::collections::HashMap::new(),
            media_capabilities: Vec::new(),
            discover_models: false,
        }),
        models: Vec::new(),
    });

    let provider = catalog.get_provider("everyapi").unwrap();
    assert!(!provider.cli_managed);
    assert_eq!(
        provider.api_key_env, "EVERYAPI_API_KEY",
        "an empty payload field must not erase the previous env var"
    );
    assert_eq!(provider.base_url, "https://relay.self-hosted.example/v1");
}

/// `detect_auth` must leave a CLI-managed entry alone: no env var describes its credentials, so probing `api_key_env` could only promote it on the strength of an unrelated key and route its refresh down the explicit-key branch.
///
/// `EVERYAPI_API_KEY` is set here precisely because that is the env var `ensure_managed_everyapi` records — a stray value in the daemon's environment must not be mistaken for the CLI login's credentials.
/// Nothing else in this crate reads the variable, so setting it cannot skew a concurrent test.
#[test]
fn detect_auth_does_not_promote_a_cli_managed_entry_from_a_stray_env_key() {
    let previous = std::env::var("EVERYAPI_API_KEY").ok();
    unsafe { std::env::set_var("EVERYAPI_API_KEY", "stray-key-not-the-cli-login") };

    let mut catalog = ModelCatalog::default();
    assert!(catalog.ensure_managed_everyapi("https://api.everyapi.ai/v1"));
    // The API refresh path demotes the entry when the credential process becomes unreachable; an unrelated re-detection pass must not undo that.
    catalog.set_provider_auth_status("everyapi", AuthStatus::Missing);
    catalog.detect_auth();
    let provider = catalog.get_provider("everyapi").unwrap();

    unsafe {
        match previous {
            Some(value) => std::env::set_var("EVERYAPI_API_KEY", value),
            None => std::env::remove_var("EVERYAPI_API_KEY"),
        }
    }

    assert_eq!(
        provider.auth_status,
        AuthStatus::Missing,
        "the credential process owns this entry's status, not the environment"
    );
    assert!(provider.cli_managed);
}

// ── Partial provider overlays (#7776) ──────────────────────────────────
//
// The discovery toggle writes into `providers/<id>.toml`. When that file did
// not exist it used to be created with `id` + `discover_models` and nothing
// else, which failed `ProviderCatalogToml`'s required fields — so the loader
// discarded the whole file and the setting reverted on every boot. The writer
// now emits a complete record, but files written by older builds (and files an
// operator hand-edits) still have the partial shape and must load.

/// The exact file shape the old writer produced.
const LEGACY_PARTIAL_OVERLAY: &str = "[provider]\nid = \"litellm\"\ndiscover_models = true\n";

#[test]
fn legacy_partial_overlay_still_yields_the_provider_and_its_flag() {
    let catalog = ModelCatalog::from_sources(&[source(LEGACY_PARTIAL_OVERLAY, true)], None);
    let provider = catalog
        .get_provider("litellm")
        .expect("a partial overlay must not take the whole file down with it");
    assert!(
        provider.discover_models,
        "the flag the file exists to carry has to survive the round trip"
    );
    assert_eq!(provider.display_name, "litellm");
    assert_eq!(provider.api_key_env, "LITELLM_API_KEY");
    assert!(provider.is_custom, "the source's classification is kept");
}

#[test]
fn a_partial_overlay_never_clobbers_a_full_record_for_the_same_id() {
    let full = concat!(
        "[provider]\n",
        "id = \"litellm\"\n",
        "display_name = \"LiteLLM Gateway\"\n",
        "api_key_env = \"LITELLM_TOKEN\"\n",
        "base_url = \"https://gateway.internal/v1\"\n",
    );

    // Both orders must give the same answer — `read_dir` order is arbitrary,
    // so an order-dependent merge would be a heisenbug in production.
    for sources in [
        vec![source(full, false), source(LEGACY_PARTIAL_OVERLAY, true)],
        vec![source(LEGACY_PARTIAL_OVERLAY, true), source(full, false)],
    ] {
        let catalog = ModelCatalog::from_sources(&sources, None);
        assert_eq!(
            catalog
                .list_providers()
                .iter()
                .filter(|p| p.id == "litellm")
                .count(),
            1,
            "duplicate ids collapse into a single entry"
        );
        let provider = catalog.get_provider("litellm").expect("merged entry");
        assert_eq!(
            provider.base_url, "https://gateway.internal/v1",
            "an absent base_url must never overwrite a present one"
        );
        assert_eq!(provider.api_key_env, "LITELLM_TOKEN");
        assert_eq!(provider.display_name, "LiteLLM Gateway");
        assert!(
            provider.discover_models,
            "opting in from any contributing file is enough"
        );
        assert!(
            !provider.is_custom,
            "a registry-shipped contributor makes the entry non-deletable"
        );
    }
}

#[test]
fn a_syntactically_invalid_catalog_file_is_skipped_without_taking_the_rest_down() {
    let broken = "[provider\nid = \"oops\"\n";
    let good = concat!(
        "[provider]\n",
        "id = \"acme\"\n",
        "display_name = \"ACME\"\n",
        "api_key_env = \"ACME_API_KEY\"\n",
        "base_url = \"https://api.acme.test/v1\"\n",
    );
    let catalog = ModelCatalog::from_sources(&[source(broken, true), source(good, true)], None);
    assert!(
        catalog.get_provider("oops").is_none(),
        "genuinely corrupt TOML is still dropped"
    );
    assert!(
        catalog.get_provider("acme").is_some(),
        "one corrupt file must not cost the operator the other providers"
    );
}

/// End-to-end through the filesystem: what the API writes into
/// `~/.librefang/providers/` is what the loader reads back on the next boot.
#[test]
fn provider_overlay_round_trips_through_the_directory_loader() {
    let dir = tempfile::tempdir().expect("tempdir");
    let providers = dir.path().join("providers");
    std::fs::create_dir_all(&providers).expect("providers dir");
    std::fs::write(providers.join("litellm.toml"), LEGACY_PARTIAL_OVERLAY).expect("write overlay");

    let catalog = ModelCatalog::new_from_dir(&providers);
    let provider = catalog
        .get_provider("litellm")
        .expect("the overlay on disk must produce a provider");
    assert!(provider.discover_models);
}

// ---------------------------------------------------------------------------
// #7957 — a gateway model's vision support must come from the gateway, and an
// unknown capability must never be recorded as a known "no"
// ---------------------------------------------------------------------------

/// A helper for the #7957 tests: the alias an operator actually gives a LiteLLM deployment.
/// It matches no vision heuristic (`llava`, `vision`, `-vl-`, a `clip` family, …), which is the
/// premise of the whole issue.
const OPERATOR_ALIAS: &str = "team-default";

#[test]
fn a_gateway_declared_vision_flag_survives_a_name_that_matches_no_heuristic() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            supports_vision: Some(true),
            ..DiscoveredModelInfo::bare(OPERATOR_ALIAS)
        }],
    );

    let entry = catalog
        .find_model(OPERATOR_ALIAS)
        .expect("the discovered model must enter the catalog");
    assert!(
        entry.supports_vision,
        "the gateway declared vision support; the model's name must not overrule it"
    );
    assert!(
        entry.vision_known,
        "a declared flag is knowledge, so the entry must be able to say so"
    );
    assert_eq!(
        catalog.vision_support_for(OPERATOR_ALIAS),
        VisionSupport::Supported
    );
    assert!(catalog.vision_support_for(OPERATOR_ALIAS).allows_images());
}

#[test]
fn a_gateway_model_with_no_declared_capability_fails_open_instead_of_stripping() {
    let mut catalog = test_catalog();
    // The reproduction case: the bare OpenAI `/v1/models` shape, so `supports_vision` is `None`.
    catalog.merge_discovered_models("litellm", &[DiscoveredModelInfo::bare(OPERATOR_ALIAS)]);

    let entry = catalog
        .find_model(OPERATOR_ALIAS)
        .expect("the discovered model must enter the catalog");
    assert!(
        !entry.vision_known,
        "nothing declared this model's vision support, and the entry must not pretend otherwise"
    );
    assert_eq!(
        catalog.vision_support_for(OPERATOR_ALIAS),
        VisionSupport::Unknown,
        "a catalog hit built on a name heuristic must be no more confident than a catalog miss"
    );
    assert!(
        catalog.vision_support_for(OPERATOR_ALIAS).allows_images(),
        "this is the bug: an unproven capability used to strip the user's images silently"
    );
}

#[test]
fn a_catalog_miss_and_an_inferred_entry_give_the_same_answer() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models("litellm", &[DiscoveredModelInfo::bare(OPERATOR_ALIAS)]);

    // The asymmetry #7957 reported: the miss path was already right, the hit path was not.
    assert_eq!(
        catalog.vision_support_for("a-model-nobody-has-ever-heard-of"),
        VisionSupport::Unknown
    );
    assert_eq!(
        catalog.vision_support_for(OPERATOR_ALIAS),
        VisionSupport::Unknown
    );
}

#[test]
fn a_gateway_declared_denial_is_believed_and_reads_as_unsupported() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            supports_vision: Some(false),
            ..DiscoveredModelInfo::bare("looks-like-a-vision-model")
        }],
    );

    let entry = catalog.find_model("looks-like-a-vision-model").unwrap();
    assert!(!entry.supports_vision);
    assert!(entry.vision_known);
    assert_eq!(
        catalog.vision_support_for("looks-like-a-vision-model"),
        VisionSupport::Unsupported,
        "a declared text-only model is the one case that may have its images redacted"
    );
    assert!(!catalog
        .vision_support_for("looks-like-a-vision-model")
        .allows_images());
}

#[test]
fn a_gateway_declaration_corrects_a_previously_inferred_flag() {
    let mut catalog = test_catalog();
    // First probe: the bare shape, so the name heuristic guesses (and guesses wrong).
    catalog.merge_discovered_models("litellm", &[DiscoveredModelInfo::bare(OPERATOR_ALIAS)]);
    assert!(!catalog.find_model(OPERATOR_ALIAS).unwrap().vision_known);

    // Second probe, after the operator turns on LiteLLM's model-info block.
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            supports_vision: Some(true),
            ..DiscoveredModelInfo::bare(OPERATOR_ALIAS)
        }],
    );

    let entry = catalog.find_model(OPERATOR_ALIAS).unwrap();
    assert!(entry.supports_vision);
    assert!(entry.vision_known);
}

#[test]
fn an_inferred_probe_never_downgrades_a_declared_vision_model() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            supports_vision: Some(true),
            ..DiscoveredModelInfo::bare(OPERATOR_ALIAS)
        }],
    );
    // A later probe through a proxy that strips the model-info block declares nothing.
    // It must not turn a known-vision model back into a blind one — the never-downgrade rule that
    // `merge_discovered_models` has always had, now expressed in terms of provenance.
    catalog.merge_discovered_models("litellm", &[DiscoveredModelInfo::bare(OPERATOR_ALIAS)]);

    assert_eq!(
        catalog.vision_support_for(OPERATOR_ALIAS),
        VisionSupport::Supported
    );
}

#[test]
fn an_operator_override_outranks_the_catalog_in_both_directions() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            supports_vision: Some(false),
            ..DiscoveredModelInfo::bare(OPERATOR_ALIAS)
        }],
    );
    assert_eq!(
        catalog.vision_support_for(OPERATOR_ALIAS),
        VisionSupport::Unsupported
    );

    // The escape hatch the redaction WARN points the operator at (#4745).
    catalog.set_overrides(
        format!("litellm:{OPERATOR_ALIAS}"),
        ModelOverrides {
            supports_vision: Some(true),
            ..Default::default()
        },
    );
    assert_eq!(
        catalog.vision_support_for(OPERATOR_ALIAS),
        VisionSupport::Supported,
        "a human saying so is knowledge, and it must beat what the gateway reported"
    );
}

#[test]
fn a_gateway_declared_function_calling_denial_reaches_the_entry() {
    let mut catalog = test_catalog();
    catalog.merge_discovered_models(
        "litellm",
        &[DiscoveredModelInfo {
            supports_function_calling: Some(false),
            ..DiscoveredModelInfo::bare("no-tools-here")
        }],
    );

    let entry = catalog.find_model("no-tools-here").unwrap();
    assert!(
        !entry.supports_tools,
        "the gateway declared no function calling; the blanket non-embedding assumption must yield"
    );
    assert!(
        entry.supports_streaming,
        "streaming tracks `is a chat model`, which the tools flag never spoke to"
    );
}

/// The registry side of the same field: a curated entry that omits `supports_vision` is a
/// declaration of text-only, not a guess, so it keeps working exactly as before.
#[test]
fn a_registry_entry_that_omits_the_flag_is_still_a_declaration() {
    let toml = concat!(
        "[provider]\n",
        "id = \"acme\"\n",
        "display_name = \"ACME\"\n",
        "api_key_env = \"ACME_API_KEY\"\n",
        "base_url = \"https://api.acme.test/v1\"\n\n",
        "[[models]]\n",
        "id = \"acme-text\"\n",
        "display_name = \"ACME Text\"\n",
        "tier = \"balanced\"\n",
        "context_window = 32768\n",
        "max_output_tokens = 4096\n",
        "input_cost_per_m = 1.0\n",
        "output_cost_per_m = 2.0\n",
    );
    let catalog = ModelCatalog::from_sources(&[source(toml, true)], None);
    let entry = catalog.find_model("acme-text").expect("entry must load");
    assert!(!entry.supports_vision);
    assert!(
        entry.vision_known,
        "a curated registry entry predates the field and is a declaration; `serde(default)` must be true"
    );
    assert_eq!(
        catalog.vision_support_for("acme-text"),
        VisionSupport::Unsupported
    );
}

// ---------------------------------------------------------------------------
// #8407 — the discovery preference lives in `data/`, not in the file the
// registry sync rewrites.
// ---------------------------------------------------------------------------

/// What the registry ships for every provider: a `[provider]` table and no `discover_models` key.
const REGISTRY_SHAPED_PROVIDER: &str =
    "[provider]\nid = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\n";

/// The reporter's symptom as an assertion: set the preference, let the boot-time registry sync rewrite the provider file, reboot, and discovery is still on.
///
/// The sync is represented by its effect — the bytes it writes — rather than by calling it, so the test stays hermetic while pinning the same contract: the preference is not in that file, so nothing the sync does to it can clear the preference.
#[test]
fn a_discovery_preference_survives_a_registry_sync_that_rewrites_the_provider_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let providers = dir.path().join("providers");
    let prefs = dir.path().join("data").join("provider_discovery.json");
    std::fs::create_dir_all(&providers).unwrap();
    std::fs::create_dir_all(prefs.parent().unwrap()).unwrap();
    std::fs::write(providers.join("deepseek.toml"), REGISTRY_SHAPED_PROVIDER).unwrap();

    // Boot 1: the operator turns discovery on.
    let mut catalog = ModelCatalog::new_from_dir(&providers);
    assert!(catalog.set_provider_discover_preference("deepseek", true));
    catalog
        .save_discover_prefs(&prefs)
        .expect("the preference must reach disk");
    assert!(catalog.get_provider("deepseek").unwrap().discover_models);

    // The boot-time registry sync rewrites the file from the registry's copy,
    // which carries no key for the setting to survive in.
    std::fs::write(providers.join("deepseek.toml"), REGISTRY_SHAPED_PROVIDER).unwrap();

    // Boot 2: same file as boot 1 — the preference has to come back from `data/`.
    let mut rebooted = ModelCatalog::new_from_dir(&providers);
    assert!(
        !rebooted.get_provider("deepseek").unwrap().discover_models,
        "the provider file alone no longer carries the setting, which is why it is stored elsewhere"
    );
    rebooted.load_discover_prefs(&prefs);
    assert!(
        rebooted.get_provider("deepseek").unwrap().discover_models,
        "the preference must survive the sync rewriting the provider file"
    );
}

/// End to end, with the real fan-out running in between: the registry sync installs `providers/` from the fixture, the operator turns discovery on, the next boot's fan-out runs again over the same home, and the setting is still there.
///
/// This is the reporter's restart driven through the code that performs it.
/// The preference survives because it is not in the file the fan-out owns — the digest manifest, which keeps an operator-edited file from being rewritten at all, is covered by the `registry_sync` tests.
#[test]
fn a_discovery_preference_survives_a_real_registry_fanout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().to_path_buf();
    let prefs = home.join("data").join("provider_discovery.json");

    // First boot: the fan-out installs `providers/*.toml` from the registry
    // fixture, exactly like `sync_registry` does.
    crate::registry_sync::seed_registry_fixture_for_tests(&home);
    let mut catalog = ModelCatalog::new(&home);
    assert!(
        !catalog.get_provider("deepseek").unwrap().discover_models,
        "the registry ships no `discover_models` key at all"
    );

    // The operator turns it on.
    assert!(catalog.set_provider_discover_preference("deepseek", true));
    catalog
        .save_discover_prefs(&prefs)
        .expect("the preference must reach disk");

    // Restart: same fan-out, same cache, then the catalog is rebuilt the way boot does.
    crate::registry_sync::seed_registry_fixture_for_tests(&home);
    let mut rebooted = ModelCatalog::new(&home);
    rebooted.load_discover_prefs(&prefs);

    assert!(
        rebooted.get_provider("deepseek").unwrap().discover_models,
        "the preference has to survive a restart with the registry fan-out in between"
    );
}

/// The preference store outranks the provider file for discovery, in both directions (#8407).
///
/// The registry sync keeps an operator-edited file and says so in a WARN, which reads as "your edit is in force" — and for everything else in that file it is.
/// Discovery is the exception: it is operator state that lives in the store, and the store is applied after the catalog is loaded from those files, so a hand edit to the flag loses for any provider the store has an entry for.
/// Pinned here so it is a decision rather than an accident; the WARN says the same thing to whoever reads it.
#[test]
fn the_preference_store_outranks_the_provider_file_for_discovery() {
    let dir = tempfile::tempdir().expect("tempdir");
    let providers = dir.path().join("providers");
    let prefs = dir.path().join("data").join("provider_discovery.json");
    std::fs::create_dir_all(&providers).unwrap();
    std::fs::create_dir_all(prefs.parent().unwrap()).unwrap();

    std::fs::write(
        providers.join("off-in-file.toml"),
        "[provider]\nid = \"off-in-file\"\nbase_url = \"http://127.0.0.1:4200/v1\"\ndiscover_models = false\n",
    )
    .unwrap();
    std::fs::write(
        providers.join("on-in-file.toml"),
        "[provider]\nid = \"on-in-file\"\nbase_url = \"http://127.0.0.1:4300/v1\"\ndiscover_models = true\n",
    )
    .unwrap();
    std::fs::write(&prefs, r#"{"off-in-file": true, "on-in-file": false}"#).unwrap();

    let mut catalog = ModelCatalog::new_from_dir(&providers);
    catalog.load_discover_prefs(&prefs);

    assert!(
        catalog.get_provider("off-in-file").unwrap().discover_models,
        "the store's `true` outranks the file's `false`: the store is applied after the files are loaded"
    );
    assert!(
        !catalog.get_provider("on-in-file").unwrap().discover_models,
        "and the store's `false` outranks the file's `true` — the direction a WARN that only says \"kept local\" would have hidden"
    );
}

/// A provider created *after* the preference store is applied still receives its preference (#8407).
///
/// This is the population the removed TOML writer used to serve: an endpoint registered through `[provider_urls]` or `PUT /api/providers/{name}/url` does not exist on disk, so boot creates it *after* it has applied the store, and `set_provider_url` builds the record with `discover_models: false`.
/// Applying the store only to the providers loaded from disk stores the setting and applies it to nobody — the same silent revert, for exactly the providers the discovery toggle was added to serve.
///
/// The control is in the middle: a provider that is on disk when the store is applied must keep receiving it, so a fix cannot trade one population for the other.
#[test]
fn a_provider_created_after_the_preference_load_still_receives_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let providers = dir.path().join("providers");
    let prefs = dir.path().join("data").join("provider_discovery.json");
    std::fs::create_dir_all(&providers).unwrap();
    std::fs::write(
        providers.join("deepseek.toml"),
        "[provider]\nid = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\n",
    )
    .unwrap();

    // Boot 1: the operator turns discovery on for a provider that is on disk, and
    // registers a bare endpoint through `[provider_urls]` and turns it on too.
    let mut first = ModelCatalog::new_from_dir(&providers);
    assert!(first.set_provider_url("acme-gateway", "http://127.0.0.1:4100/v1"));
    assert!(first.set_provider_discover_preference("deepseek", true));
    assert!(first.set_provider_discover_preference("acme-gateway", true));
    first
        .save_discover_prefs(&prefs)
        .expect("the preference must reach disk");

    // Boot 2, in boot's order: the store is applied while only the on-disk
    // providers exist, and the `[provider_urls]` overlay creates the other one
    // afterwards.
    let mut rebooted = ModelCatalog::new_from_dir(&providers);
    rebooted.load_discover_prefs(&prefs);
    assert!(
        rebooted.get_provider("acme-gateway").is_none(),
        "a bare endpoint lives in config.toml, not in providers/, so it cannot be there yet"
    );
    rebooted.apply_url_overrides(&BTreeMap::from([(
        "acme-gateway".to_string(),
        "http://127.0.0.1:4100/v1".to_string(),
    )]));

    // Control: the provider that existed when the store was applied.
    assert!(
        rebooted.get_provider("deepseek").unwrap().discover_models,
        "control: a provider present at load time must keep receiving its preference"
    );
    // The hole: the provider creation created after the store was applied.
    assert!(
        rebooted
            .get_provider("acme-gateway")
            .unwrap()
            .discover_models,
        "a provider created after the store was applied must still receive the preference"
    );
}

/// The other half of the migration question: a provider whose file says `false` explicitly is honoured, and is **not** adopted into the store.
///
/// An absent key and an explicit `false` are indistinguishable once parsed, so adopting every `false` would record an "off" for every provider nobody has expressed an opinion about — and since the store has the last word, that would override a `true` the registry may ship for one of them later.
/// The asymmetry is the failure's own: losing a `true` turns discovery off, while losing a `false` lands back on the value an absent key already means.
#[test]
fn an_explicit_false_in_the_provider_file_is_honoured_but_not_adopted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let providers = dir.path().join("providers");
    let prefs = dir.path().join("data").join("provider_discovery.json");
    std::fs::create_dir_all(&providers).unwrap();
    std::fs::write(
        providers.join("litellm.toml"),
        "[provider]\nid = \"litellm\"\nbase_url = \"https://gateway.internal/v1\"\ndiscover_models = false\n",
    )
    .unwrap();

    let mut catalog = ModelCatalog::new_from_dir(&providers);
    assert!(
        !catalog.get_provider("litellm").unwrap().discover_models,
        "the file's explicit false is honoured"
    );
    assert_eq!(
        catalog.adopt_legacy_discover_flags(&prefs),
        0,
        "an explicit false is not a legacy opt-in"
    );
    assert!(
        !prefs.exists(),
        "nothing is recorded, because adopting would write an \"off\" for every provider that merely omits the key"
    );

    // And the file's own value still reaches the catalog on the next boot.
    let rebooted = ModelCatalog::new_from_dir(&providers);
    assert!(!rebooted.get_provider("litellm").unwrap().discover_models);
}

/// An install that enabled discovery before the preference store existed carries the flag only in its provider file (#8407).
///
/// The first boot adopts it into the store, and every later boot leaves what it finds there alone — otherwise a stale `true` in a file would overrule an operator who has since turned the setting off.
#[test]
fn a_legacy_discover_flag_is_adopted_once_and_never_re_adopted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let providers = dir.path().join("providers");
    let prefs = dir.path().join("data").join("provider_discovery.json");
    std::fs::create_dir_all(&providers).unwrap();
    std::fs::create_dir_all(prefs.parent().unwrap()).unwrap();
    std::fs::write(
        providers.join("deepseek.toml"),
        "[provider]\nid = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\ndiscover_models = true\n",
    )
    .unwrap();

    // Boot 1: nothing recorded yet, so the file's flag is adopted.
    let mut first = ModelCatalog::new_from_dir(&providers);
    assert_eq!(first.adopt_legacy_discover_flags(&prefs), 1);
    assert!(first.get_provider("deepseek").unwrap().discover_models);

    // The operator turns it off through the preference store.
    let mut second = ModelCatalog::new_from_dir(&providers);
    second.load_discover_prefs(&prefs);
    assert!(second.set_provider_discover_preference("deepseek", false));
    second
        .save_discover_prefs(&prefs)
        .expect("the preference must reach disk");

    // Boot 2: the file still says `true`, and the store has the last word.
    let mut third = ModelCatalog::new_from_dir(&providers);
    third.load_discover_prefs(&prefs);
    assert_eq!(
        third.adopt_legacy_discover_flags(&prefs),
        0,
        "an explicit preference is never re-adopted from the file"
    );
    assert!(
        !third.get_provider("deepseek").unwrap().discover_models,
        "turning it off has to stick even while the file still says true"
    );
}

/// The boot adoption reads the flag off the provider files, but the boot's
/// registry sync runs first and its pre-digest adoption overwrites the file —
/// the declaration was gone before that read could see it (#8411).
///
/// The sync captures it from the bytes it is about to replace, and the capture
/// has to obey the adoption's own rules: record a declared `true` once, and
/// never re-adopt over a preference the operator has since recorded.
#[test]
fn a_flag_captured_before_an_overwrite_is_recorded_once_and_left_alone_after() {
    let dir = tempfile::tempdir().expect("tempdir");
    let prefs = dir.path().join("data").join("provider_discovery.json");
    let declaring = "[provider]\nid = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\ndiscover_models = true\n";

    assert!(
        ModelCatalog::capture_legacy_discover_flag(&prefs, declaring),
        "a declared true has to be captured — the file will not exist for the boot adoption"
    );
    let stored: std::collections::BTreeMap<String, bool> =
        serde_json::from_str(&std::fs::read_to_string(&prefs).unwrap()).unwrap();
    assert_eq!(stored.get("deepseek"), Some(&true));

    // Same idempotence as the boot adoption: once recorded, the file's stale
    // `true` never overrides what the store says.
    assert!(!ModelCatalog::capture_legacy_discover_flag(
        &prefs, declaring
    ));
    std::fs::write(&prefs, r#"{"deepseek": false}"#).unwrap();
    assert!(
        !ModelCatalog::capture_legacy_discover_flag(&prefs, declaring),
        "a recorded false must keep the last word over the file"
    );
    let stored: std::collections::BTreeMap<String, bool> =
        serde_json::from_str(&std::fs::read_to_string(&prefs).unwrap()).unwrap();
    assert_eq!(stored.get("deepseek"), Some(&false));
}

/// The capture only fires for a genuine legacy opt-in: an absent key and an
/// explicit `false` are both "no preference", and recording either would write
/// an "off" for providers nobody has expressed an opinion about — the failure
/// the adoption itself refuses to make.
#[test]
fn capture_ignores_files_without_a_true_declaration() {
    let dir = tempfile::tempdir().expect("tempdir");
    let prefs = dir.path().join("data").join("provider_discovery.json");

    for (case, body) in [
        (
            "absent key",
            "[provider]\nid = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\n",
        ),
        (
            "explicit false",
            "[provider]\nid = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\ndiscover_models = false\n",
        ),
        // Not a provider file at all: nothing to key the preference by.
        ("no [provider] table", "id = \"deepseek\"\n"),
    ] {
        assert!(
            !ModelCatalog::capture_legacy_discover_flag(&prefs, body),
            "{case} must not be captured"
        );
    }
    assert!(
        !prefs.exists(),
        "nothing to record means no store file, exactly like the boot adoption"
    );
}

/// Buffered `tracing` writer for the divergence-warning tests below.
///
/// Local to this pair of tests rather than promoted to a shared helper:
/// `kernel/tests.rs`, `config.rs` and `cron.rs` each carry their own copy, and
/// factoring them together is a change to files this PR has no other reason to
/// touch.
#[derive(Clone)]
struct CapturedLogs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl CapturedLogs {
    fn new() -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(Vec::new())))
    }

    /// Install this buffer as the calling thread's subscriber for the duration of the returned guard.
    fn install(&self) -> tracing::subscriber::DefaultGuard {
        use tracing_subscriber::layer::SubscriberExt;
        let layer = tracing_subscriber::fmt::layer()
            .with_writer(self.clone())
            .with_ansi(false)
            .with_target(false);
        tracing::subscriber::set_default(tracing_subscriber::registry().with(layer))
    }

    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).expect("utf8")
    }
}

/// The silent half the review caught (#8411): once the store has an entry, a hand
/// edit of `discover_models` in the provider file stops mattering — including the
/// edit that looks like it turns discovery *off*.
///
/// The store still wins, because that is the design; what changes is that the
/// boot says so. The WARN names the provider, both values, and the supported way
/// to change the setting, so the file no longer reads as if it were in force.
#[test]
fn a_provider_file_that_disagrees_with_the_stored_preference_warns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let providers = dir.path().join("providers");
    let prefs = dir.path().join("data").join("provider_discovery.json");
    std::fs::create_dir_all(&providers).unwrap();
    std::fs::create_dir_all(prefs.parent().unwrap()).unwrap();
    std::fs::write(
        providers.join("gateway.toml"),
        "[provider]\nid = \"gateway\"\nbase_url = \"https://gateway.internal/v1\"\ndiscover_models = false\n",
    )
    .unwrap();
    std::fs::write(&prefs, r#"{"gateway": true}"#).unwrap();

    let logs = CapturedLogs::new();
    let _guard = logs.install();
    let mut catalog = ModelCatalog::new_from_dir(&providers);
    catalog.load_discover_prefs(&prefs);

    assert!(
        catalog.get_provider("gateway").unwrap().discover_models,
        "the store wins, which is exactly why the disagreement has to be logged"
    );
    let text = logs.text();
    assert!(
        text.contains("declares discover_models = false") && text.contains("records true"),
        "the WARN must show both values so the inert edit is visible; got: {text}"
    );
    assert!(
        text.contains("stored preference wins"),
        "the WARN must say which side wins; got: {text}"
    );
    assert!(
        text.contains("/api/providers/gateway/discovery"),
        "the WARN must say how to change it; got: {text}"
    );
}

/// The other direction, and the one the review's scenario walks through: a
/// `true` still declared in a hand-maintained file is adopted into the store, so
/// from that boot on the file is inert — an operator turning it off there watches
/// discovery stay on.
///
/// The adoption is a one-time legacy migration, but it is a transfer of control
/// and now says so: WARN names the provider, the file as the source, the store as
/// the new decider, and how to turn discovery off.
#[test]
fn adopting_a_legacy_discover_flag_warns_that_the_store_now_decides() {
    let dir = tempfile::tempdir().expect("tempdir");
    let providers = dir.path().join("providers");
    let prefs = dir.path().join("data").join("provider_discovery.json");
    std::fs::create_dir_all(&providers).unwrap();
    std::fs::write(
        providers.join("deepseek.toml"),
        "[provider]\nid = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\ndiscover_models = true\n",
    )
    .unwrap();

    let logs = CapturedLogs::new();
    let _guard = logs.install();
    let mut catalog = ModelCatalog::new_from_dir(&providers);
    assert_eq!(catalog.adopt_legacy_discover_flags(&prefs), 1);

    let text = logs.text();
    assert!(
        text.contains("adopting the legacy discover_models = true"),
        "the adoption must say what it read and from where; got: {text}"
    );
    assert!(
        text.contains("stored preference decides"),
        "the adoption must say who decides afterwards; got: {text}"
    );
    assert!(
        text.contains("/api/providers/deepseek/discovery"),
        "and how to turn discovery off once the store owns it; got: {text}"
    );
}

fn custom_entry(id: &str, provider: &str, aliases: &[&str]) -> ModelCatalogEntry {
    ModelCatalogEntry {
        id: id.to_string(),
        display_name: id.to_string(),
        provider: provider.to_string(),
        tier: ModelTier::Custom,
        context_window: 64_000,
        max_output_tokens: 4_096,
        input_cost_per_m: 0.0,
        output_cost_per_m: 0.0,
        supports_tools: true,
        supports_vision: false,
        supports_streaming: true,
        supports_thinking: false,
        aliases: aliases.iter().map(|a| a.to_string()).collect(),
        ..Default::default()
    }
}

fn provider_model_count(catalog: &ModelCatalog, provider: &str) -> usize {
    catalog
        .list_providers()
        .iter()
        .find(|p| p.id == provider)
        .map(|p| p.model_count)
        .expect("provider present in test catalog")
}

/// A malformed custom_models.json must not be silently dropped and then clobbered: it is moved aside, so the next save cannot overwrite the operator's only copy.
#[test]
fn load_custom_models_moves_unparseable_file_aside() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("custom_models.json");
    let original = r#"[{"id": "a", "display_name": "A",}]"#;
    std::fs::write(&path, original).unwrap();

    let mut catalog = test_catalog();
    catalog.load_custom_models(&path);
    assert!(!path.exists(), "unparseable file must be moved aside");
    let aside: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("custom_models.json.corrupt-")
        })
        .collect();
    assert_eq!(aside.len(), 1, "expected one aside copy, found {aside:?}");
    assert_eq!(std::fs::read_to_string(&aside[0]).unwrap(), original);

    // The next add persists only in-memory models; the aside copy must survive untouched.
    assert!(catalog.add_custom_model(custom_entry("new-one", "qwen", &[])));
    catalog.save_custom_models(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&aside[0]).unwrap(), original);
}

#[test]
fn load_custom_models_missing_file_is_noop() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("custom_models.json");
    let mut catalog = test_catalog();
    let before = catalog.list_models().len();
    catalog.load_custom_models(&path);
    assert_eq!(catalog.list_models().len(), before);
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
}

#[test]
fn save_then_load_custom_models_round_trips() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("custom_models.json");
    let mut catalog = test_catalog();
    assert!(catalog.add_custom_model(custom_entry("rt-model", "qwen", &[])));
    catalog.save_custom_models(&path).unwrap();
    assert_eq!(
        std::fs::read_dir(tmp.path()).unwrap().count(),
        1,
        "only the final file may remain; no temp file left behind"
    );

    let mut fresh = test_catalog();
    fresh.load_custom_models(&path);
    assert!(fresh
        .list_models()
        .iter()
        .any(|m| m.id == "rt-model" && m.provider == "qwen" && m.tier == ModelTier::Custom));
}

/// The add-handler rollback must remove only the entry it added, not a same-id custom model under another provider.
#[test]
fn remove_custom_model_scoped_to_provider_keeps_sibling() {
    let mut catalog = test_catalog();
    assert!(catalog.add_custom_model(custom_entry("llama3", "qwen", &[])));
    assert!(catalog.add_custom_model(custom_entry("llama3", "minimax", &[])));

    let removed = catalog.remove_custom_model("LLAMA3", Some("MiniMax"));
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].provider, "minimax");
    assert!(catalog
        .list_models()
        .iter()
        .any(|m| m.id == "llama3" && m.provider == "qwen"));
    assert!(!catalog
        .list_models()
        .iter()
        .any(|m| m.id == "llama3" && m.provider == "minimax"));
}

#[test]
fn remove_custom_model_updates_model_count_and_prunes_aliases() {
    let mut catalog = test_catalog();
    assert!(catalog.add_custom_model(custom_entry("gone-soon", "qwen", &["gone-alias"])));
    let with_custom = provider_model_count(&catalog, "qwen");
    assert_eq!(
        catalog.resolve_alias("gone-alias").map(String::from),
        Some("gone-soon".to_string())
    );

    let removed = catalog.remove_custom_model("gone-soon", None);
    assert_eq!(removed.len(), 1);
    assert_eq!(provider_model_count(&catalog, "qwen"), with_custom - 1);
    assert_eq!(catalog.resolve_alias("gone-alias"), None);
}

#[test]
fn remove_custom_model_keeps_alias_while_target_id_survives() {
    let mut catalog = test_catalog();
    assert!(catalog.add_custom_model(custom_entry("dup", "qwen", &["dup-alias"])));
    assert!(catalog.add_custom_model(custom_entry("dup", "minimax", &[])));

    catalog.remove_custom_model("dup", Some("qwen"));
    assert_eq!(
        catalog.resolve_alias("dup-alias").map(String::from),
        Some("dup".to_string())
    );
}

#[test]
fn remove_custom_model_never_touches_builtin() {
    let mut catalog = test_catalog();
    assert!(catalog.find_model("grok-4-fast-reasoning").is_some());
    assert!(catalog
        .remove_custom_model("grok-4-fast-reasoning", None)
        .is_empty());
    assert!(catalog.find_model("grok-4-fast-reasoning").is_some());
}

/// An alias created through the alias API is persisted separately and must survive the model's removal, so deleting and re-adding a custom model to edit it does not lose the operator's alias.
#[test]
fn remove_custom_model_keeps_user_created_alias() {
    let mut catalog = test_catalog();
    assert!(catalog.add_custom_model(custom_entry("edited", "qwen", &[])));
    assert!(catalog.add_alias("my-edited", "edited"));

    catalog.remove_custom_model("edited", None);
    assert_eq!(
        catalog.resolve_alias("my-edited").map(String::from),
        Some("edited".to_string())
    );
}
