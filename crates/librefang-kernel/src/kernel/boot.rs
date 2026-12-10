//! Cluster pulled out of mod.rs in #4713 phase 3d.
//!
//! Hosts the kernel boot path: `session_stream_hub` getter, `boot`
//! convenience wrapper, and the giant `boot_with_config` constructor
//! that wires every subsystem (memory, drivers, registries, scheduler,
//! background tasks) into a `LibreFangKernel`.
//!
//! Sibling submodule of `kernel::mod`, so it retains access to
//! `LibreFangKernel`'s private fields and inherent methods without any
//! visibility surgery — descendants of the declaring module see private
//! items, which means `boot_with_config` can construct the struct
//! literal directly.

use super::*;
use crate::kernel::subsystems::memory::{MemoryExtractionResolution, MemoryExtractionTarget};
use crate::MeteringSubsystemApi;
use librefang_types::error::LibreFangError;

fn select_everyapi_default_model(
    catalog: &librefang_runtime::model_catalog::ModelCatalog,
    available_ids: &[String],
) -> Option<String> {
    use librefang_types::model_catalog::{Modality, ModelTier};
    use std::collections::HashSet;

    let available: HashSet<String> = available_ids
        .iter()
        .map(|id| id.trim().to_ascii_lowercase())
        .filter(|id| !id.is_empty())
        .collect();
    [
        ModelTier::Smart,
        ModelTier::Balanced,
        ModelTier::Frontier,
        ModelTier::Fast,
    ]
    .into_iter()
    .flat_map(|tier| catalog.models_by_tier(tier))
    .find(|model| {
        model.modality == Modality::Text && available.contains(&model.id.to_ascii_lowercase())
    })
    .map(|model| model.id.clone())
    .or_else(|| {
        available_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .min_by_key(|id| id.to_ascii_lowercase())
            .map(str::to_string)
    })
}

/// Endpoint settings resolved for the provider the primary driver is built for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DefaultProviderEndpoint {
    base_url: Option<String>,
    api_key_env: String,
}

/// Look up a provider's `base_url` in the model catalog, ignoring empty values.
///
/// `ModelCatalog::new` loads `~/.librefang/providers/*.toml`, the same source the per-turn path (`llm_drivers::lookup_provider_url`) consults.
/// Boot has to read it too, or a provider that works after a dashboard edit fails on the next restart (#8663).
fn provider_base_url_from_catalog(
    catalog: &librefang_runtime::model_catalog::ModelCatalog,
    provider: &str,
) -> Option<String> {
    catalog
        .get_provider(provider)
        .map(|entry| entry.base_url.clone())
        .filter(|url| !url.is_empty())
}

/// Resolve `base_url` and `api_key_env` for `config.default_model.provider`.
///
/// Precedence intentionally mirrors the per-turn driver path:
/// - base URL: explicit `[default_model].base_url` → `[provider_urls]` → provider catalog file.
/// - env var: explicit `[default_model].api_key_env` → operator-explicit `[provider_api_keys]` / `[auth_profiles]` → provider catalog file → convention via [`KernelConfig::resolve_api_key_env`].
///
/// The env-var half is `llm_drivers::resolve_default_provider_api_key_env`, shared with the per-turn path so the two cannot drift.
/// Operator-explicit config wins over the provider file's `api_key_env` (#5807), the same rule as `llm_drivers::resolve_non_default_api_key_env`.
///
/// Pure so the precedence can be pinned in unit tests without booting a kernel.
fn resolve_default_provider_endpoint(
    config: &librefang_types::config::KernelConfig,
    catalog: &librefang_runtime::model_catalog::ModelCatalog,
) -> DefaultProviderEndpoint {
    let provider = config.default_model.provider.as_str();

    let base_url = config
        .default_model
        .base_url
        .clone()
        .or_else(|| config.provider_urls.get(provider).cloned())
        .or_else(|| provider_base_url_from_catalog(catalog, provider));

    let api_key_env = super::llm_drivers::resolve_default_provider_api_key_env(
        config,
        &config.default_model,
        catalog,
    );

    DefaultProviderEndpoint {
        base_url,
        api_key_env,
    }
}

impl LibreFangKernel {
    /// Per-session stream-event hub (multi-client SSE attach).
    ///
    /// API handlers use this to subscribe attaching clients to a session's
    /// in-flight `StreamEvent` flow. Returns the shared `Arc` so subscribers
    /// outlive any individual turn.
    pub fn session_stream_hub(&self) -> Arc<crate::session_stream_hub::SessionStreamHub> {
        Arc::clone(&self.events.session_stream_hub)
    }

    /// Boot the kernel with configuration from the given path.
    ///
    /// Returns a bare `LibreFangKernel`. **Wrapping it in an `Arc` and calling
    /// [`Self::set_self_handle`] on that `Arc` is the caller's job** — booting
    /// does not populate the `self_handle` slot, and [`Self::kernel_handle`] is
    /// an `.expect` that aborts the process when the slot is empty. Every path
    /// that dispatches an agent turn resolves that handle, so a surface which
    /// skips the call works for read-only operations and dies the moment it
    /// sends a message. Both CLI in-process backends did exactly that until
    /// #6651; the call is idempotent, so make it unconditionally right after
    /// the `Arc` wrap.
    pub fn boot(config_path: Option<&Path>) -> KernelResult<Self> {
        // Resolve the path *before* loading, and hand the same value to the kernel.
        // `load_config(None)` would resolve it internally and throw it away, leaving every later reader to guess at it from `home_dir` — which is wrong under `LIBREFANG_CONFIG_PATH`, wrong under `--config`, and wrong for a file whose own `home_dir` key points elsewhere (#6695).
        let config_path = config_path
            .map(Path::to_path_buf)
            .unwrap_or_else(crate::config::default_config_path);
        let config = load_config(Some(&config_path))
            .map_err(|e| crate::error::KernelError::LibreFang(LibreFangError::Config(e)))?;
        Self::boot_with_config_at(Some(config_path), config)
    }

    /// Boot the kernel with an explicit configuration.
    ///
    /// Callers must have loaded `.env` / `secrets.env` / vault into the
    /// process env before calling this — use
    /// [`librefang_extensions::dotenv::load_dotenv`] from a synchronous
    /// `main()`. Mutating env from here would be UB: this function is
    /// reached from inside a tokio runtime, and `std::env::set_var` is
    /// unsound once other threads exist (Rust 1.80+).
    ///
    /// Carries the same post-boot obligation as [`Self::boot`]: wrap the
    /// returned kernel in an `Arc` and call [`Self::set_self_handle`] on it
    /// before anything can dispatch an agent turn.
    pub fn boot_with_config(config: KernelConfig) -> KernelResult<Self> {
        Self::boot_with_config_at(None, config)
    }

    /// Boot the kernel with an explicit configuration *and* the file it came from.
    ///
    /// `config_path` is the path the kernel will re-read on hot-reload, watch for changes, and persist API config writes into.
    /// `None` means "the caller built this config in memory": the path is then derived with [`crate::config::config_path_for`], which honours `LIBREFANG_CONFIG_PATH` and otherwise falls back to the config's own `home_dir`.
    ///
    /// Same post-boot obligation as [`Self::boot`].
    pub fn boot_with_config_at(
        config_path: Option<PathBuf>,
        mut config: KernelConfig,
    ) -> KernelResult<Self> {
        use librefang_types::config::KernelMode;

        // One resolution, recorded on the kernel, used by every later reader and writer.
        let config_path_boot =
            config_path.unwrap_or_else(|| crate::config::config_path_for(&config));

        // Env var overrides — useful for Docker where config.toml is baked in.
        if let Ok(listen) = std::env::var("LIBREFANG_LISTEN") {
            config.api_listen = listen;
        }
        // `LIBREFANG_API_KEY` is the only way a Kubernetes Secret can supply
        // the API bearer token (#6635). `config.toml` lives inside the
        // daemon's own writable data dir (`$LIBREFANG_HOME/config.toml`), so
        // it cannot be mounted from a Secret — the daemon rewrites it. Every
        // other credential the deployment needs already has an env path
        // (`LIBREFANG_VAULT_KEY`, `LIBREFANG_DASHBOARD_USER` /
        // `LIBREFANG_DASHBOARD_PASS`, provider `*_API_KEY` vars); without
        // this one, a manifest satisfying `api_key` had to bake the literal
        // into the image or shell it into config.toml at boot.
        //
        // An empty or whitespace-only value is ignored rather than treated as
        // "clear the key": a Secret key that exists but is unset would
        // otherwise silently disarm bearer authentication, and on a
        // non-loopback bind that turns into an open daemon. Refusing the
        // override leaves whatever `config.toml` says, so the #3572 bind
        // guard still gets the truth.
        match resolve_api_key_override(std::env::var(super::API_KEY_ENV).ok().as_deref()) {
            ApiKeyOverride::Use(key) => config.api_key = key,
            ApiKeyOverride::IgnoredEmpty => warn!(
                "LIBREFANG_API_KEY is set but empty — ignoring it and keeping the \
                 api_key from config.toml. An empty value cannot be distinguished \
                 from a misconfigured Secret, and silently clearing the key would \
                 open the API on a non-loopback bind."
            ),
            ApiKeyOverride::Absent => {}
        }

        // Clamp configuration bounds to prevent zero-value or unbounded misconfigs
        config.clamp_bounds();

        // Resolve `vault.use_os_keyring` into the process-global vault state
        // before any vault operation runs. Must happen before the TOTP
        // check below (which unlocks the vault) and before any agent boot
        // path that touches MCP OAuth tokens. Idempotent: first call wins.
        librefang_extensions::vault::CredentialVault::init_with_config(config.vault.use_os_keyring);

        // Vault startup-sentinel verification (#3651).
        //
        // If a vault file already exists, refuse to boot when it cannot be
        // unlocked with the resolved master key OR when the sentinel
        // plaintext does not match. Pre-fix, the daemon would silently
        // boot with the wrong key and every subsequent vault read would
        // fail with a generic "Decryption failed" log line — operators
        // never learned the root cause. The sentinel turns that into a
        // single, actionable error at boot time.
        //
        // If the vault does not yet exist we say nothing — first-run / CLI
        // bootstrap creates it later via `init()`, which writes the
        // sentinel automatically.
        let vault_path = config.home_dir.join("vault.enc");
        if vault_path.exists() {
            let mut vault = librefang_extensions::vault::CredentialVault::new(vault_path.clone());
            match vault.unlock() {
                Ok(()) => {
                    if let Err(e) = vault.verify_or_install_sentinel() {
                        match e {
                            librefang_extensions::ExtensionError::VaultKeyMismatch { hint } => {
                                return Err(LibreFangError::BootFailed(format!(
                                    "Vault key mismatch — refusing to boot. {hint} \
                                     Recovery: restore the original LIBREFANG_VAULT_KEY env var, \
                                     restore the vault file from backup, or run \
                                     `librefang vault rotate-key` if you intended to rotate."
                                ))
                                .into());
                            }
                            other => {
                                // Sentinel backfill failed for some other
                                // reason (disk full, permissions). Surface
                                // it but don't pretend it's a key mismatch.
                                return Err(LibreFangError::BootFailed(format!(
                                    "Vault sentinel write failed: {other}"
                                ))
                                .into());
                            }
                        }
                    }
                }
                Err(librefang_extensions::ExtensionError::VaultLocked) => {
                    // No master key available at all — don't refuse boot
                    // (some deployments run without a vault and rely on env
                    // vars), but warn loudly so the operator notices the
                    // mismatch between "vault file exists" and "no key".
                    warn!(
                        "Vault file exists at {:?} but no master key is \
                         resolvable (LIBREFANG_VAULT_KEY unset and OS keyring \
                         empty). Encrypted credentials will be unreadable until \
                         the key is restored.",
                        vault_path
                    );
                }
                Err(e) => {
                    // Non-locked unlock failure is almost always wrong-key
                    // (AES-GCM decrypt fails). Refuse to boot — same
                    // rationale as the sentinel-mismatch branch above.
                    return Err(LibreFangError::BootFailed(format!(
                        "Vault unlock failed at boot ({e}). This usually means \
                         LIBREFANG_VAULT_KEY does not match the key the vault \
                         was encrypted with. Recovery: restore the original \
                         env var, restore the vault file from backup, or run \
                         `librefang vault rotate-key` if you intended to rotate."
                    ))
                    .into());
                }
            }
        }

        // OAuth state-token HMAC key sanity check (audit:
        // state-secret-default-random).
        //
        // The `state_signing_key` LazyLock in `librefang-api/src/oauth.rs`
        // falls back to `Uuid::new_v4()` when `LIBREFANG_STATE_SECRET`
        // is unset — that is fine for unit tests (no IdP round-trip)
        // but actively wrong for any deployment that handles real OIDC:
        //
        // 1. The key is per-process random, so every daemon restart
        //    invalidates all in-flight `state` cookies — users mid-login
        //    see "Invalid or expired state parameter" with no operator
        //    signal as to why.
        // 2. Multi-replica posture (the documented Cloudflare Tunnel /
        //    reverse-proxy setup with `trusted_proxies`) is silently
        //    broken: each replica signs with its own UUID, so a callback
        //    routed to a different node from the auth-start node rejects
        //    every legitimate user.
        //
        // Refuse to boot when `external_auth.enabled = true` and the env
        // var is missing or malformed. Contract mirrors LIBREFANG_VAULT_KEY:
        // base64-decoded value must be exactly 32 bytes (HMAC-SHA256
        // security baseline). Generate one with `openssl rand -base64 32`.
        if config.external_auth.enabled {
            if let Err(e) = validate_state_secret_env() {
                return Err(LibreFangError::BootFailed(format!(
                    "[external_auth] is enabled but LIBREFANG_STATE_SECRET is {e}. \
                     Set it to a base64-encoded 32-byte key shared across all \
                     replicas — `openssl rand -base64 32` produces a value of \
                     the right shape. Without this, OAuth `state` HMAC \
                     verification fails across restarts and between replicas, \
                     locking out legitimate users mid-login."
                ))
                .into());
            }
        }

        match config.mode {
            KernelMode::Stable => {
                info!("Booting LibreFang kernel in STABLE mode — conservative defaults enforced");
            }
            KernelMode::Dev => {
                warn!("Booting LibreFang kernel in DEV mode — experimental features enabled");
            }
            KernelMode::Default => {
                info!("Booting LibreFang kernel...");
            }
        }

        // Validate configuration and log warnings
        let warnings = config.validate();
        for w in &warnings {
            warn!("Config: {}", w);
        }

        // Provider env-var observability (audit:
        // provider-api-keys-no-boot-validation). `config.provider_api_keys`
        // and `config.credential_pools[].keys[].api_key_env` declare env
        // vars that hold provider API keys. The runtime resolves them on
        // demand; an unset or empty value silently falls back to
        // `auth_profiles` / default keys, so a typo
        // (`OPENAI_API_KEY1` vs `OPENAI_API_KEY_1`) downgrades the
        // operator's intended posture without any boot-time signal.
        // Detection-only: walk both sources and emit one `warn!` per
        // declared-but-unset/empty env var. Mirrors the existing
        // `LIBREFANG_VAULT_KEY` / `LIBREFANG_STATE_SECRET` observability
        // discipline. No boot failure.
        for (provider, env_var, source) in collect_provider_env_var_declarations(&config) {
            match std::env::var(&env_var) {
                Ok(v) if !v.is_empty() => {}
                _ => {
                    warn!(
                        provider = %provider,
                        env_var = %env_var,
                        source = source,
                        "configured provider env var is unset or empty; \
                         provider will fall back to other auth sources \
                         (auth_profiles / default key). Check for typos in \
                         the env-var name."
                    );
                }
            }
        }

        // Tool-exec subtable check: missing `[tool_exec.ssh]` /
        // `[tool_exec.daytona]` is fatal-on-boot rather than a warning,
        // so an operator typo doesn't silently let the daemon come up
        // with an unusable backend that fails on first tool call.
        // Lost during the kernel/mod split; restored here.
        if let Err(e) = config.tool_exec.validate() {
            return Err(
                LibreFangError::BootFailed(format!("Invalid [tool_exec] config: {e}")).into(),
            );
        }

        // A configured non-local backend does not route tool calls yet, and the operator has no other way to find that out (#8221).
        //
        // `docs/architecture/tool-exec-backends.md` states that the kernel warns here, and that warning was the one thing making the deferral visible — it was never implemented.
        // So an operator who pointed `kind` at an SSH host to keep shell commands off this machine got the exact opposite of what they configured, silently.
        // `validate()` above only rejects a malformed sub-table, so a well-formed `[tool_exec.ssh]` boots clean and every `shell_exec` still runs locally.
        //
        // Deliberately a `warn!` and not a boot failure: refusing to start would break deployments carrying the setting in anticipation, and this is a missing feature rather than a broken config.
        if !config.tool_exec.kind.is_wired_into_dispatch() {
            warn!(
                configured_backend = config.tool_exec.kind.as_str(),
                "[tool_exec] kind is set to a non-local backend, but tool calls still execute on the daemon host — \
                 backend routing is not wired into tool dispatch yet (#8221). Shell and process tools ignore this \
                 setting; it is not a sandbox."
            );
        }

        // `[docker] mode` is the same defect one section over (#8220): declared, documented with a table of values, exposed in the JSON schema, and matched on by nothing.
        // An operator who set `mode = "all"` believing they had moved every agent into a container moved nothing, and `shell_exec` / `process_start` kept running on the daemon host.
        //
        // The rest of `[docker]` is live and governs the `docker_exec` tool's containers, which is exactly what makes this one dangerous to leave quiet: the section visibly works, so the one field in it that does nothing looks like it works too.
        //
        // A `warn!` rather than a boot failure, for the same reason as the `[tool_exec]` warning above: this is a missing feature, not a broken config, and refusing to start would break deployments carrying the setting in anticipation.
        if !config.docker.mode.is_wired_into_dispatch() {
            warn!(
                configured_mode = config.docker.mode.as_str(),
                "[docker] mode is set, but agent tool calls still execute on the daemon host — \
                 the mode is not wired into tool dispatch yet (#8220). shell_exec and process_start \
                 ignore this setting; it is not a sandbox. The `docker_exec` tool, which the model \
                 chooses for itself, is the only path into a container today."
            );
        }

        // Check TOTP configuration consistency.
        // `requires_any_totp`, not a comparison against one variant: `login`
        // demands a code on the dashboard login (verified in `server.rs` under
        // `requires_login_totp()`) and `both` demands one there and on tool
        // approvals, and both used to boot silently while the surface they
        // configure served requests with no code at all.
        if config.approval.second_factor.requires_any_totp() {
            let vault_path = config.home_dir.join("vault.enc");
            let mut vault = librefang_extensions::vault::CredentialVault::new(vault_path);
            let totp_ready = vault.unlock().is_ok()
                && vault
                    .get("totp_confirmed")
                    .map(|v| v.as_str() == "true")
                    .unwrap_or(false);
            if !totp_ready {
                // Spell out what each surface this variant covers actually does
                // without a secret, because the two differ and the line must be
                // exact about both: the dashboard login skips the check
                // (`server.rs`), while tool approvals fail closed — the handler
                // answers 400 "TOTP not configured" to a supplied code and
                // `resolve` rejects a code-less approval with "TOTP code
                // required for approval", so an approval that demands one
                // cannot succeed until enrollment.
                let mut effects = Vec::new();
                if config.approval.second_factor.requires_login_totp() {
                    effects.push(
                        "Dashboard login skips the TOTP check, so the login half of the second \
                         factor is not enforced there.",
                    );
                }
                if config.approval.second_factor.requires_approval_totp() {
                    effects.push(
                        "Tool approvals fail closed: a supplied code answers 400 \"TOTP not \
                         configured\" and a code-less approval is rejected with \"TOTP code \
                         required for approval\", so those tools cannot be approved until \
                         enrollment.",
                    );
                }
                warn!(
                    "Config: second_factor = \"{}\" but TOTP is not enrolled/confirmed in vault. \
                     {} Run POST /api/approvals/totp/setup to enroll.",
                    config.approval.second_factor.as_str(),
                    effects.join(" ")
                );
            }
        }

        // Initialise global HTTP proxy settings so all outbound reqwest
        // clients pick up proxy configuration from config.toml / env vars.
        librefang_runtime::http_client::init_proxy(config.proxy.clone());

        // Ensure data directory exists, then tighten to owner-only
        // (0o700). Audit: sqlite-file-permissions — the directory
        // permission complements the per-file 0o600 that
        // `librefang_memory::substrate::restrict_db_file_permissions`
        // applies to `librefang.db` (+ -wal / -shm): even if a
        // future db-file create races the chmod, the directory
        // hides everything inside from other UIDs / users on the
        // same host. Non-Unix is a no-op (chmod-style permissions
        // don't carry the same meaning on Windows).
        std::fs::create_dir_all(&config.data_dir)
            .map_err(|e| LibreFangError::BootFailed(format!("Failed to create data dir: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) =
                std::fs::set_permissions(&config.data_dir, std::fs::Permissions::from_mode(0o700))
            {
                tracing::warn!(
                    path = %config.data_dir.display(),
                    error = %e,
                    "failed to tighten data dir permissions to 0o700 — \
                     directory may be world-readable"
                );
            }
        }

        // Migrate old directory layout (hands/, workspaces/<agent>/) to unified layout
        ensure_workspaces_layout(&config.home_dir)?;
        migrate_legacy_agent_dirs(&config.home_dir, &config.effective_agent_workspaces_dir());
        migrate_root_backups(&config.home_dir);
        migrate_root_state_files(&config.home_dir);
        cleanup_legacy_root_logs(&config.home_dir);
        // #7723: a transient mission workspace is removed by its in-process guard when the run ends, so anything still sitting under `<home>/transient` is the residue of a run the daemon did not survive. Boot is the one moment at which no mission of ours can be live, which makes it the only safe place to collect it.
        mission_workspace::sweep_orphan_missions(&config.home_dir);

        // Initialize memory substrate
        let db_path = config
            .memory
            .sqlite_path
            .clone()
            .unwrap_or_else(|| config.data_dir.join("librefang.db"));
        // Honour `[memory] pool_size` (#4685). The kernel/mod split
        // briefly regressed this to `open_with_chunking`, which forces
        // the r2d2 default pool size of 8 regardless of operator
        // configuration; the prompt-store init below already used the
        // configured value, so the two SQLite pools were sized
        // inconsistently.
        let mut substrate = MemorySubstrate::open_with_pool_size(
            &db_path,
            config.memory.decay_rate as f32,
            config.memory.chunking.clone(),
            config.memory.pool_size,
        )
        .map_err(|e| LibreFangError::BootFailed(format!("Memory init failed: {e}")))?;

        // H5: sync the global consolidation engine's merge threshold with
        // the configured proactive-memory threshold so the periodic kernel
        // sweep and the per-agent on-demand consolidate (in
        // `ProactiveMemoryStore::consolidate`) agree on what counts as a
        // near-duplicate. Without this the global sweep stays at its
        // hardcoded default while operators tune the on-demand path.
        substrate
            .set_consolidation_duplicate_threshold(config.proactive_memory.duplicate_threshold);

        // #7911: bound the per-turn episodic memory row.
        // The runtime's per-turn writer reads this off the substrate it already holds, so the value does not have to be threaded through `LoopOptions` at every construction site.
        // `[memory]` is restart-required in `build_reload_plan`, so a value read once here cannot go stale relative to the config on disk.
        substrate.set_max_episodic_chars(config.memory.max_episodic_chars);

        // Optionally attach an external vector store backend.
        if let Some(ref backend) = config.memory.vector_backend {
            match backend.as_str() {
                "http" => {
                    let url = config.memory.vector_store_url.as_deref().ok_or_else(|| {
                        LibreFangError::BootFailed(
                            "vector_backend = \"http\" requires vector_store_url".into(),
                        )
                    })?;
                    let store = std::sync::Arc::new(librefang_memory::HttpVectorStore::new(url));
                    substrate.set_vector_store(store);
                    tracing::info!("Vector store backend: http ({})", url);
                }
                "sqlite" | "" => { /* default — no external backend */ }
                other => {
                    return Err(LibreFangError::BootFailed(format!(
                        "Unknown vector_backend: {other:?}"
                    ))
                    .into());
                }
            }
        }

        let memory = Arc::new(substrate);

        // Seed channel-instance defaults from `[[sidecar_channels]] agent`
        // (#5671 Model A). Each instance that declares an agent gets a row in
        // `channel_instance_defaults`, the first level of the deterministic
        // two-level inbound dispatch lookup. Config is the source of truth for
        // the default, so this re-seeds (upsert) on every boot;
        // per-conversation `/agent` overrides live in a separate table and are
        // untouched. An instance with no `agent` is skipped — its traffic
        // keeps falling through to the legacy resolver chain until the
        // operator sets one.
        {
            let bindings = memory.channel_bindings();
            let mut seeded = 0usize;
            for sc in &config.sidecar_channels {
                if let Some(agent) = sc.agent.as_deref().filter(|a| !a.is_empty()) {
                    if let Err(e) = bindings.seed_instance_default(&sc.name, agent) {
                        warn!(
                            instance = %sc.name,
                            agent,
                            error = %e,
                            "Failed to seed channel instance default"
                        );
                    } else {
                        seeded += 1;
                    }
                }
            }
            if seeded > 0 {
                info!("Channel dispatch: seeded {seeded} instance default(s) from config");
            }
        }

        // Check if Ollama is reachable on localhost:11434 (TCP probe, 500ms timeout).
        fn is_ollama_reachable() -> bool {
            std::net::TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], 11434)),
                std::time::Duration::from_millis(500),
            )
            .is_ok()
        }

        // #7743: `default_model.provider = "none"` is an explicit declaration that this kernel has no LLM driver.
        // Every host-probing step below — the EveryAPI credential helper subprocess, the provider env-var scan, the Ollama TCP probe, the coding-agent-CLI-on-`PATH` scan — is gated on this flag being false, and so is every driver construction.
        // The kernel ends up holding `StubDriver`, deterministically, on any machine.
        // Without it the only way to ask for "no driver" was to name a provider that does not exist, which boot classifies as a misconfiguration to recover from: it falls through to auto-detection and wires up whatever the developer happens to have logged in.
        let driverless = config.default_model.is_driverless();
        if driverless {
            info!(
                "default_model.provider = \"{}\" — LLM driver resolution and host provider detection are disabled",
                librefang_types::config::NO_LLM_PROVIDER
            );
        }

        let (everyapi_suppressed, early_everyapi_provider) = {
            let mut catalog = librefang_runtime::model_catalog::ModelCatalog::new(&config.home_dir);
            catalog.load_suppressed(
                &config
                    .home_dir
                    .join("data")
                    .join("suppressed_providers.json"),
            );
            (
                catalog.is_suppressed("everyapi"),
                catalog.get_provider("everyapi").cloned(),
            )
        };
        let everyapi_explicit = config.provider_urls.contains_key("everyapi")
            || config.provider_api_keys.contains_key("everyapi")
            || config.auth_profiles.contains_key("everyapi")
            || (config.default_model.provider == "everyapi"
                && (config.default_model.base_url.is_some()
                    || !config.default_model.api_key_env.trim().is_empty()))
            || std::env::var("EVERYAPI_API_KEY").is_ok_and(|key| !key.trim().is_empty())
            || config
                .home_dir
                .join("providers")
                .join("everyapi.toml")
                .exists();
        // `everyapi_credentials::resolve` shells out to the EveryAPI CLI, so an
        // ungated call here spawns a subprocess on every boot — including every
        // test kernel boot (#7743).
        let everyapi_credential = if driverless || everyapi_suppressed || everyapi_explicit {
            None
        } else {
            crate::everyapi_credentials::resolve(false).ok()
        };
        let everyapi_explicit_key_available = if config.default_model.provider == "everyapi"
            && !config.default_model.api_key_env.trim().is_empty()
        {
            std::env::var(&config.default_model.api_key_env).is_ok_and(|key| !key.trim().is_empty())
        } else if let Some(env_var) = config.provider_api_keys.get("everyapi") {
            std::env::var(env_var).is_ok_and(|key| !key.trim().is_empty())
        } else if let Some(profile) = config
            .auth_profiles
            .get("everyapi")
            .and_then(|profiles| profiles.iter().min_by_key(|profile| profile.priority))
        {
            std::env::var(&profile.api_key_env).is_ok_and(|key| !key.trim().is_empty())
        } else if let Some(provider) = early_everyapi_provider.as_ref() {
            std::env::var(&provider.api_key_env).is_ok_and(|key| !key.trim().is_empty())
        } else {
            std::env::var("EVERYAPI_API_KEY").is_ok_and(|key| !key.trim().is_empty())
        };
        if config.default_model.provider == "everyapi"
            && everyapi_explicit_key_available
            && config.default_model.base_url.is_none()
            && !config.provider_urls.contains_key("everyapi")
        {
            config.default_model.base_url = Some(
                early_everyapi_provider
                    .as_ref()
                    .map(|provider| provider.base_url.clone())
                    .filter(|url| !url.trim().is_empty())
                    .unwrap_or_else(|| "https://api.everyapi.ai/v1".to_string()),
            );
        }

        // Resolve "auto" provider: scan environment for the first available API key.
        if config.default_model.provider == "auto" || config.default_model.provider.is_empty() {
            if let Some((provider, model_hint, env_var)) = drivers::detect_available_provider() {
                // model_hint may be empty if detected from the registry fallback;
                // resolve a sensible default from the model catalog.
                let model = if model_hint.is_empty() {
                    librefang_runtime::model_catalog::ModelCatalog::default()
                        .automatic_default_model_for_provider(provider)
                        .unwrap_or_else(|| "default".to_string())
                } else {
                    model_hint.to_string()
                };
                let auth_source = if env_var.is_empty() {
                    "CLI login"
                } else {
                    env_var
                };
                info!(
                    provider = %provider,
                    model = %model,
                    auth_source = %auth_source,
                    "Auto-detected default provider"
                );
                config.default_model.provider = provider.to_string();
                config.default_model.model = model;
                config.default_model.api_key_env = env_var.to_string();
            } else if !everyapi_suppressed
                && (everyapi_explicit_key_available || everyapi_credential.is_some())
            {
                let catalog = librefang_runtime::model_catalog::ModelCatalog::new(&config.home_dir);
                let model = everyapi_credential
                    .as_ref()
                    .and_then(|_| crate::everyapi_credentials::resolve_available_models().ok())
                    .and_then(|available| select_everyapi_default_model(&catalog, &available))
                    .unwrap_or_else(|| {
                        warn!(
                            "EveryAPI account model catalog unavailable or has no curated text model; \
                             falling back to the built-in default"
                        );
                        "claude-sonnet-5".to_string()
                    });
                let auth_source = if everyapi_explicit_key_available {
                    "EveryAPI API key"
                } else {
                    "EveryAPI CLI login"
                };
                info!(
                    provider = "everyapi",
                    model = %model,
                    auth_source,
                    "Auto-detected default provider"
                );
                config.default_model.provider = "everyapi".to_string();
                config.default_model.model = model;
                config.default_model.api_key_env = String::new();
                if everyapi_explicit_key_available
                    && config.default_model.base_url.is_none()
                    && !config.provider_urls.contains_key("everyapi")
                {
                    config.default_model.base_url = Some(
                        early_everyapi_provider
                            .as_ref()
                            .map(|provider| provider.base_url.clone())
                            .filter(|url| !url.trim().is_empty())
                            .unwrap_or_else(|| "https://api.everyapi.ai/v1".to_string()),
                    );
                }
            } else if is_ollama_reachable() {
                // Ollama is running locally — use the catalog's default model, not a hardcoded one.
                let model = librefang_runtime::model_catalog::ModelCatalog::default()
                    .default_model_for_provider("ollama")
                    .unwrap_or_else(|| {
                        warn!("Model catalog has no default for ollama — falling back to gemma4");
                        "gemma4".to_string()
                    });
                info!(
                    model = %model,
                    "No API keys detected — Ollama is running locally, using as default"
                );
                config.default_model.provider = "ollama".to_string();
                config.default_model.model = model;
                config.default_model.api_key_env = String::new();
                if !config.provider_urls.contains_key("ollama") {
                    // Use 127.0.0.1: on macOS `localhost` resolves to ::1 first
                    // and Ollama only binds IPv4, so the IPv6 attempt fails
                    // without reliable fallback. See PROVIDER_REGISTRY in
                    // librefang-llm-drivers for the same reasoning.
                    config.provider_urls.insert(
                        "ollama".to_string(),
                        "http://127.0.0.1:11434/v1".to_string(),
                    );
                }
            } else {
                warn!(
                    "No API keys detected and Ollama is not running. \
                     Set an API key or start Ollama to enable LLM features."
                );
            }
        }

        // Create LLM driver.
        // Load the provider catalog once: `~/.librefang/providers/<id>.toml` is an endpoint source for boot just like it is for the per-turn path, so a provider that only exists as a file (no [provider_urls] entry) still resolves its base_url.
        let boot_provider_catalog =
            librefang_runtime::model_catalog::ModelCatalog::new(&config.home_dir);
        // For the API key, try, in order: 1) explicit api_key_env from config, 2) provider_api_keys mapping, 3) auth profiles, 4) the provider file's api_key_env, 5) convention {PROVIDER}_API_KEY.
        // This ensures custom providers (e.g. nvidia, azure) work without hardcoded env var names.
        let default_endpoint = resolve_default_provider_endpoint(&config, &boot_provider_catalog);
        let default_api_key = if driverless {
            // #7743: no driver means no credential — and no reason to read one out of the environment.
            None
        } else if default_endpoint.api_key_env.is_empty() {
            None
        } else {
            std::env::var(&default_endpoint.api_key_env).ok()
        };
        let default_base_url = default_endpoint.base_url.clone();
        let mcp_bridge_cfg = build_mcp_bridge_cfg(&config);
        let default_proxy_url = config
            .provider_proxy_urls
            .get(&config.default_model.provider)
            .cloned();
        let default_request_timeout_secs = config
            .provider_request_timeout_secs
            .get(&config.default_model.provider)
            .copied();
        // #10: per-provider in-driver retry cap; fall back to the compiled
        // default (3) when the operator hasn't set one for this provider.
        let default_max_retries = config
            .provider_max_retries
            .get(&config.default_model.provider)
            .copied()
            .unwrap_or_else(|| DriverConfig::default().max_retries);
        let driver_config = DriverConfig {
            provider: config.default_model.provider.clone(),
            api_key: default_api_key.clone(),
            base_url: default_base_url.clone(),
            vertex_ai: config.vertex_ai.clone(),
            azure_openai: config.azure_openai.clone(),
            skip_permissions: true,
            message_timeout_secs: config.default_model.message_timeout_secs,
            mcp_bridge: Some(mcp_bridge_cfg.clone()),
            proxy_url: default_proxy_url.clone(),
            request_timeout_secs: default_request_timeout_secs,
            emit_caller_trace_headers: config.telemetry.emit_caller_trace_headers,
            max_retries: default_max_retries,
        };
        // Primary driver failure is non-fatal: the dashboard should remain accessible
        // even if the LLM provider is misconfigured. Users can fix config via dashboard.
        let managed_everyapi_default = config.default_model.provider == "everyapi"
            && default_api_key.is_none()
            && !everyapi_suppressed
            && !everyapi_explicit
            && everyapi_credential.is_some();
        let primary_result = if driverless {
            // #7743: the stub IS the primary driver here, deliberately. Returning
            // it as `Ok` rather than an error keeps boot off the "primary init
            // failed — try auto-detect" recovery path below, which is precisely
            // the path that resolves a live provider from the host.
            Ok(Arc::new(StubDriver) as Arc<dyn LlmDriver>)
        } else if everyapi_suppressed && config.default_model.provider == "everyapi" {
            Err(LlmError::MissingApiKey(
                "EveryAPI provider is suppressed".to_string(),
            ))
        } else if managed_everyapi_default {
            Ok(
                Arc::new(crate::everyapi_driver::ManagedEveryApiDriver::new_gated(
                    driver_config.clone(),
                    Arc::new(drivers::DriverCache::new()),
                    config.home_dir.clone(),
                )) as Arc<dyn LlmDriver>,
            )
        } else {
            drivers::create_driver(&driver_config)
        };
        let mut driver_chain: Vec<Arc<dyn LlmDriver>> = Vec::new();

        let rotation_specs = collect_rotation_key_specs(
            config
                .auth_profiles
                .get(&config.default_model.provider)
                .map(Vec::as_slice),
            default_api_key.as_deref(),
        );

        if !driverless
            && (rotation_specs.len() > 1 || (primary_result.is_err() && !rotation_specs.is_empty()))
        {
            let mut rotation_drivers: Vec<(Arc<dyn LlmDriver>, String)> = Vec::new();

            for spec in rotation_specs {
                if spec.use_primary_driver {
                    if let Ok(driver) = &primary_result {
                        rotation_drivers.push((driver.clone(), spec.name));
                        continue;
                    }
                }

                let profile_name = spec.name;
                let profile_config = DriverConfig {
                    provider: config.default_model.provider.clone(),
                    api_key: Some(spec.api_key),
                    base_url: default_base_url.clone(),
                    vertex_ai: config.vertex_ai.clone(),
                    azure_openai: config.azure_openai.clone(),
                    skip_permissions: true,
                    message_timeout_secs: config.default_model.message_timeout_secs,
                    mcp_bridge: Some(mcp_bridge_cfg.clone()),
                    proxy_url: default_proxy_url.clone(),
                    request_timeout_secs: default_request_timeout_secs,
                    emit_caller_trace_headers: config.telemetry.emit_caller_trace_headers,
                    max_retries: default_max_retries,
                };
                match drivers::create_driver(&profile_config) {
                    Ok(profile_driver) => {
                        rotation_drivers.push((profile_driver, profile_name));
                    }
                    Err(e) => {
                        warn!(
                            profile = %profile_name,
                            error = %e,
                            "Auth profile driver creation failed — skipped"
                        );
                    }
                }
            }

            if rotation_drivers.len() > 1 {
                info!(
                    provider = %config.default_model.provider,
                    pool_size = rotation_drivers.len(),
                    "Token rotation enabled for default provider"
                );
                let rotation = drivers::token_rotation::TokenRotationDriver::new(
                    rotation_drivers,
                    config.default_model.provider.clone(),
                );
                driver_chain.push(Arc::new(rotation));
            } else if let Some((driver, _)) = rotation_drivers.pop() {
                driver_chain.push(driver);
            }
        }

        // CLI profile rotation (Claude Code): create one driver per profile
        // directory, wrapped in TokenRotationDriver for automatic failover.
        if !driverless
            && driver_chain.is_empty()
            && !config.default_model.cli_profile_dirs.is_empty()
            && matches!(
                config.default_model.provider.as_str(),
                "claude_code" | "claude-code"
            )
        {
            let profiles = &config.default_model.cli_profile_dirs;
            let mut profile_drivers: Vec<(Arc<dyn LlmDriver>, String)> = Vec::new();
            for (i, profile_path) in profiles.iter().enumerate() {
                let dir = if let Some(rest) = profile_path.strip_prefix("~/") {
                    dirs::home_dir()
                        .map(|h| h.join(rest))
                        .unwrap_or_else(|| std::path::PathBuf::from(profile_path))
                } else {
                    std::path::PathBuf::from(profile_path)
                };
                let d = drivers::claude_code::ClaudeCodeDriver::with_timeout(
                    config.default_model.base_url.clone(),
                    true, // skip_permissions — daemon mode
                    config.default_model.message_timeout_secs,
                )
                .with_config_dir(dir)
                .with_mcp_bridge(mcp_bridge_cfg.clone());
                let name = format!("profile-{}", i + 1);
                profile_drivers.push((Arc::new(d), name));
            }
            if profile_drivers.len() > 1 {
                info!(
                    pool_size = profile_drivers.len(),
                    "Claude Code CLI profile rotation enabled"
                );
                let rotation = drivers::token_rotation::TokenRotationDriver::new(
                    profile_drivers,
                    config.default_model.provider.clone(),
                );
                driver_chain.push(Arc::new(rotation));
            } else if let Some((d, _)) = profile_drivers.pop() {
                driver_chain.push(d);
            }
        }

        if driver_chain.is_empty() {
            match &primary_result {
                Ok(d) => driver_chain.push(d.clone()),
                Err(e) => {
                    warn!(
                        provider = %config.default_model.provider,
                        error = %e,
                        "Primary LLM driver init failed — trying auto-detect"
                    );
                    // Auto-detect: scan env for any configured provider key
                    if let Some((provider, model_hint, env_var)) =
                        drivers::detect_available_provider()
                    {
                        let model = if model_hint.is_empty() {
                            librefang_runtime::model_catalog::ModelCatalog::default()
                                .automatic_default_model_for_provider(provider)
                                .unwrap_or_else(|| "default".to_string())
                        } else {
                            model_hint.to_string()
                        };
                        let auto_config = DriverConfig {
                            provider: provider.to_string(),
                            api_key: std::env::var(env_var).ok(),
                            base_url: config.provider_urls.get(provider).cloned().or_else(|| {
                                provider_base_url_from_catalog(&boot_provider_catalog, provider)
                            }),
                            vertex_ai: config.vertex_ai.clone(),
                            azure_openai: config.azure_openai.clone(),
                            skip_permissions: true,
                            message_timeout_secs: config.default_model.message_timeout_secs,
                            mcp_bridge: Some(mcp_bridge_cfg.clone()),
                            proxy_url: config.provider_proxy_urls.get(provider).cloned(),
                            request_timeout_secs: config
                                .provider_request_timeout_secs
                                .get(provider)
                                .copied(),
                            emit_caller_trace_headers: config.telemetry.emit_caller_trace_headers,
                            max_retries: config
                                .provider_max_retries
                                .get(provider)
                                .copied()
                                .unwrap_or_else(|| DriverConfig::default().max_retries),
                        };
                        match drivers::create_driver(&auto_config) {
                            Ok(d) => {
                                let auth_source = if env_var.is_empty() {
                                    "CLI login"
                                } else {
                                    env_var
                                };
                                info!(
                                    provider = %provider,
                                    model = %model,
                                    auth_source = %auth_source,
                                    "Auto-detected provider — using as default"
                                );
                                driver_chain.push(d);
                                // Update the running config so agents get the right model
                                config.default_model.provider = provider.to_string();
                                config.default_model.model = model;
                                config.default_model.api_key_env = env_var.to_string();
                            }
                            Err(e2) => {
                                warn!(provider = %provider, error = %e2, "Auto-detected provider also failed");
                            }
                        }
                    }
                }
            }
        }

        // Add fallback providers to the chain (with model names for cross-provider fallback).
        // We also track provider names per slot so the FallbackDriver can
        // participate in the shared ProviderExhaustionStore (#4807).
        let mut model_chain: Vec<(Arc<dyn LlmDriver>, String)> = Vec::new();
        let mut provider_chain: Vec<String> = Vec::new();
        // Primary driver uses empty model name (uses the request's model field as-is)
        for d in &driver_chain {
            model_chain.push((d.clone(), String::new()));
            provider_chain.push(config.default_model.provider.clone());
        }
        // Governance allowlist (#6459 / #6484 review): primary agent turns are
        // enforced per turn in resolve_driver, but this boot default_driver also
        // seeds AuxClient.primary, which side tasks fall through to. If the
        // operator excluded their OWN default provider from a non-empty
        // allowlist, warn loudly — that misconfiguration leaves aux/side-task
        // fallthrough as a known residual. (The primary slot is not skipped
        // here: dropping it would break boot for every agent.)
        if !config
            .providers
            .is_provider_allowed(&config.default_model.provider)
        {
            warn!(
                provider = %config.default_model.provider,
                allowed = ?config.providers.allowed,
                "Default LLM provider is not in the org-wide allowlist; align \
                 default_model.provider with [providers].allowed — aux/side-task \
                 fallthrough to this provider is a known residual"
            );
        }
        // #7743: a driverless kernel gets no fallback slots either. A single live
        // slot here would make `driver_chain` longer than one, wrap the stub primary
        // in a `FallbackDriver`, and let a failover reach a real provider — which is
        // the same host leak one layer out.
        if !driverless {
            for fb in &config.fallback_providers {
                let (fb_provider, fb_model) = resolve_fallback_target(
                    &fb.provider,
                    &fb.model,
                    &config.default_model.provider,
                    &config.default_model.model,
                );
                if everyapi_suppressed && fb_provider == "everyapi" {
                    warn!("EveryAPI fallback provider is suppressed; skipping slot");
                    continue;
                }
                // Governance allowlist (issue #6459): never add a disallowed provider
                // to the boot default_driver fallback chain. This driver seeds
                // aux.primary and the CLI-profile / init-failure primary shortcuts, so
                // an ungated slot here lets a failover reach a disallowed vendor.
                // Fail-closed skip + WARN, mirroring the per-slot gate in resolve_driver.
                if !config.providers.is_provider_allowed(&fb_provider) {
                    warn!(
                        provider = %fb_provider,
                        allowed = ?config.providers.allowed,
                        "Fallback LLM provider blocked by org-wide allowlist; skipping slot"
                    );
                    continue;
                }
                let fb_api_key = if !fb.api_key_env.is_empty() {
                    std::env::var(&fb.api_key_env).ok()
                } else {
                    // Resolve using provider_api_keys / convention for custom providers
                    let env_var = config.resolve_api_key_env(&fb_provider);
                    std::env::var(&env_var).ok()
                };
                let fb_config = DriverConfig {
                    provider: fb_provider.clone(),
                    api_key: fb_api_key,
                    base_url: fb
                        .base_url
                        .clone()
                        .or_else(|| config.provider_urls.get(&fb_provider).cloned()),
                    vertex_ai: config.vertex_ai.clone(),
                    azure_openai: config.azure_openai.clone(),
                    skip_permissions: true,
                    message_timeout_secs: config.default_model.message_timeout_secs,
                    mcp_bridge: Some(mcp_bridge_cfg.clone()),
                    proxy_url: config.provider_proxy_urls.get(&fb_provider).cloned(),
                    request_timeout_secs: config
                        .provider_request_timeout_secs
                        .get(&fb_provider)
                        .copied(),
                    emit_caller_trace_headers: config.telemetry.emit_caller_trace_headers,
                    max_retries: config
                        .provider_max_retries
                        .get(&fb_provider)
                        .copied()
                        .unwrap_or_else(|| DriverConfig::default().max_retries),
                };
                match drivers::create_driver(&fb_config) {
                    Ok(d) => {
                        info!(
                            provider = %fb_provider,
                            model = %fb_model,
                            "Fallback provider configured"
                        );
                        driver_chain.push(d.clone());
                        model_chain.push((d, fb_model));
                        provider_chain.push(fb_provider);
                    }
                    Err(e) => {
                        warn!(
                            provider = %fb_provider,
                            error = %e,
                            "Fallback provider init failed — skipped"
                        );
                    }
                }
            }
        }

        // Shared provider-exhaustion store (#4807). Built before the
        // primary driver so we can attach it to `FallbackDriver`; the
        // same handle is later forwarded into `MeteringEngine` and
        // `AuxClient` so all three layers observe a coherent skip view.
        // Cheap-clone (internal Arc).
        let exhaustion_store = ProviderExhaustionStore::new();

        // Initialize metering engine (shares the same SQLite connection as the memory substrate).
        // The metering engine carries the same exhaustion store so a
        // per-provider budget gate trip records a skip the LLM
        // fallback chain honours on the next dispatch (#4807).
        let metering = Arc::new(
            MeteringEngine::new(Arc::new(librefang_memory::usage::UsageStore::new(
                memory.pool(),
            )))
            .with_exhaustion_store(exhaustion_store.clone()),
        );

        // Initialize prompt versioning and A/B experiment store with its own connection
        // to avoid conflicts with UsageStore concurrent writes
        let prompt_store =
            librefang_memory::PromptStore::new_with_path(&db_path, config.memory.pool_size)
                .map_err(|e| {
                    LibreFangError::BootFailed(format!("Prompt store init failed: {e}"))
                })?;

        let supervisor = Supervisor::new();
        let background = BackgroundExecutor::with_config(
            supervisor.subscribe(),
            config.max_concurrent_bg_llm,
            config.background.max_consecutive_rate_limits,
        );
        // Autonomous long-horizon goal runner (#5744) — shares the kernel
        // shutdown signal so active runs end cleanly on shutdown, and a
        // SQLite-backed store (mirroring WorkflowStore) so active runs survive
        // a daemon restart and are recovered at the next boot.
        let goal_runner = crate::goal_runner::GoalRunner::new_with_store(
            supervisor.subscribe(),
            librefang_memory::GoalRunStore::new(memory.pool()),
            memory.clone(),
        );

        // Initialize WASM sandbox engine (shared across all WASM agents)
        let wasm_sandbox = WasmSandbox::new()
            .map_err(|e| LibreFangError::BootFailed(format!("WASM sandbox init failed: {e}")))?;

        // Initialize RBAC authentication manager. Tool groups are passed
        // through so per-user `tool_categories` (RBAC M3) can resolve
        // group names to their tool patterns.
        let auth = AuthManager::with_tool_groups(&config.users, &config.tool_policy.groups);
        if auth.is_enabled() {
            info!("RBAC enabled with {} users", auth.user_count());
        }
        // Validate channel-role-mapping role strings at boot so operator
        // typos (e.g. `admin_role = "admn"`) surface as a WARN line at
        // startup rather than as silent default-deny on every message.
        // The runtime path is already strict (RBAC M4); this is purely
        // a visibility fix.
        let typo_count = crate::auth::validate_channel_role_mapping(&config.channel_role_mapping);
        if typo_count > 0 {
            warn!(
                "channel_role_mapping: {typo_count} entr(ies) reference an unrecognized \
                 LibreFang role and will default-deny — see WARN lines above"
            );
        }
        // Same visibility fix for `[external_auth.role_map]` (#7744): a typo'd target role grants nothing, and without a boot WARN the only symptom is SSO callers getting 401 with no explanation.
        let oidc_typo_count = crate::auth::validate_oidc_role_map(&config.external_auth.role_map);
        if oidc_typo_count > 0 {
            warn!(
                "external_auth.role_map: {oidc_typo_count} entr(ies) reference an unrecognized \
                 LibreFang role and grant nothing — see WARN lines above"
            );
        }
        // And for `[external_auth.group_map]` (#7746): a target that names no `[[groups]]` entry — a rename that missed the map, or a typo — confers no membership, with the same silent symptom.
        let oidc_group_dangling =
            crate::auth::validate_oidc_group_map(&config.external_auth.group_map, &config.groups);
        if oidc_group_dangling > 0 {
            warn!(
                "external_auth.group_map: {oidc_group_dangling} entr(ies) point at a group that \
                 does not exist in [[groups]] and confer no membership — see WARN lines above"
            );
        }

        // Initialize git repo for config version control (first boot)
        init_git_if_missing(&config.home_dir);

        // Sync registry content on boot: downloads when the cache is stale, then pre-installs providers/, channels/, the MCP catalog, agent types and workflow templates.
        // Those are two separate steps — a fresh cache skips the download only, and the fan-out runs on every boot regardless, rewriting a file while its bytes are still the ones the sync wrote and keeping one the operator has edited (#8407).
        // `[registry] auto_sync = false` freezes `~/.librefang/registry/`: the sync fast-forwards that checkout with `git reset --hard origin/main`, which destroys every local modification under it — including the ones `PUT /api/hands/{id}/manifest` writes for a registry-shipped hand.
        // Explicit operator actions (`librefang init`, `POST /api/catalog/update`) still fetch; `POST /api/hands/reload` only reloads whatever is already on disk and never fetched from upstream, so it is unaffected either way.
        if config.registry.auto_sync {
            librefang_runtime::registry_sync::sync_registry(
                &config.home_dir,
                config.registry.cache_ttl_secs,
                &config.registry.registry_mirror,
                config.registry.registry_host.as_deref(),
            );
        } else {
            info!(
                "[registry] auto_sync = false — skipping the boot registry sync; \
                 run POST /api/catalog/update to refresh on demand"
            );
        }

        // One-shot: reclaim the duplicate registry checkout that older
        // librefang versions maintained under `~/.librefang/cache/registry/`.
        // Catalog sync now reads directly from `~/.librefang/registry/` (the
        // directory registry_sync already maintains), so the duplicate is
        // pure waste.
        librefang_runtime::catalog_sync::remove_legacy_cache_dirs(&config.home_dir);

        // Initialize model catalog, detect provider auth, and apply URL overrides
        let mut model_catalog =
            librefang_runtime::model_catalog::ModelCatalog::new(&config.home_dir);
        model_catalog.load_suppressed(
            &config
                .home_dir
                .join("data")
                .join("suppressed_providers.json"),
        );
        model_catalog.load_overrides(&config.home_dir.join("data").join("model_overrides.json"));
        // Operator-owned discovery preference (#8407), applied over the catalog the registry sync maintains — the setting used to live in the provider TOML the sync rewrites, which is how a reboot turned discovery off.
        let discover_prefs_path = config.home_dir.join("data").join("provider_discovery.json");
        model_catalog.load_discover_prefs(&discover_prefs_path);
        // Adopt the flag out of `providers/*.toml` for installs that set it before this store existed, once; a provider already recorded here is left alone.
        let adopted = model_catalog.adopt_legacy_discover_flags(&discover_prefs_path);
        if adopted > 0 {
            info!(
                "adopted {adopted} provider discovery preference(s) out of providers/*.toml into {}",
                discover_prefs_path.display()
            );
        }
        model_catalog.detect_auth();
        // Apply region selections first (lower priority than explicit provider_urls)
        if !config.provider_regions.is_empty() {
            let region_urls = model_catalog.resolve_region_urls(&config.provider_regions);
            if !region_urls.is_empty() {
                model_catalog.apply_url_overrides(&region_urls);
                info!("applied {} provider region override(s)", region_urls.len());
            }
            // Also apply region-specific api_key_env overrides (e.g. minimax china
            // uses MINIMAX_CN_API_KEY instead of MINIMAX_API_KEY). Only inserts if
            // the user hasn't already set an explicit provider_api_keys entry.
            let region_api_keys = model_catalog.resolve_region_api_keys(&config.provider_regions);
            for (provider, env_var) in region_api_keys {
                config.provider_api_keys.entry(provider).or_insert(env_var);
            }
        }
        // Load cached catalog from remote sync (overrides builtins)
        model_catalog.load_cached_catalog_for(&config.home_dir);
        // Apply provider URL overrides from config.toml AFTER loading cached catalog
        // so that user-provided URLs always take precedence over catalog defaults.
        if !config.provider_urls.is_empty() {
            model_catalog.apply_url_overrides(&config.provider_urls);
            info!(
                "applied {} provider URL override(s)",
                config.provider_urls.len()
            );
        }
        let everyapi_explicit = everyapi_explicit
            || config.provider_urls.contains_key("everyapi")
            || config.provider_api_keys.contains_key("everyapi")
            || config.auth_profiles.contains_key("everyapi")
            || std::env::var("EVERYAPI_API_KEY").is_ok_and(|key| !key.trim().is_empty());
        if !everyapi_suppressed && everyapi_explicit {
            let base_url = config
                .default_model
                .base_url
                .clone()
                .filter(|_| config.default_model.provider == "everyapi")
                .or_else(|| config.provider_urls.get("everyapi").cloned())
                .or_else(|| {
                    model_catalog
                        .get_provider("everyapi")
                        .filter(|provider| provider.is_custom)
                        .map(|provider| provider.base_url.clone())
                })
                .unwrap_or_else(|| "https://api.everyapi.ai/v1".to_string());
            let api_key_env = if config.default_model.provider == "everyapi"
                && !config.default_model.api_key_env.trim().is_empty()
            {
                config.default_model.api_key_env.clone()
            } else if let Some(env_var) = config.provider_api_keys.get("everyapi") {
                env_var.clone()
            } else if let Some(profile) = config
                .auth_profiles
                .get("everyapi")
                .and_then(|profiles| profiles.iter().min_by_key(|profile| profile.priority))
            {
                profile.api_key_env.clone()
            } else if let Some(provider) = model_catalog
                .get_provider("everyapi")
                .filter(|provider| provider.is_custom)
            {
                provider.api_key_env.clone()
            } else {
                "EVERYAPI_API_KEY".to_string()
            };
            let credential_present =
                std::env::var(&api_key_env).is_ok_and(|key| !key.trim().is_empty());
            model_catalog.ensure_explicit_everyapi(&base_url, &api_key_env, credential_present);
        } else if !everyapi_suppressed {
            match everyapi_credential
                .clone()
                .map(Ok)
                .unwrap_or_else(|| crate::everyapi_credentials::resolve(false))
            {
                Ok(credential) => {
                    if model_catalog.ensure_managed_everyapi(&credential.base_url) {
                        info!(
                            base_url = %credential.base_url,
                            "Auto-detected EveryAPI managed provider"
                        );
                    }
                }
                Err(
                    crate::everyapi_credentials::CredentialError::NotLoggedIn
                    | crate::everyapi_credentials::CredentialError::NoRelayKey,
                ) => {
                    if model_catalog.ensure_managed_everyapi("https://api.everyapi.ai/v1") {
                        model_catalog.set_provider_auth_status(
                            "everyapi",
                            librefang_types::model_catalog::AuthStatus::Missing,
                        );
                    }
                }
                Err(_) => {}
            }
        }
        if !config.provider_proxy_urls.is_empty() {
            model_catalog.apply_proxy_url_overrides(&config.provider_proxy_urls);
            info!(
                "applied {} provider proxy URL override(s)",
                config.provider_proxy_urls.len()
            );
        }
        // Load user's custom models from ~/.librefang/data/custom_models.json (highest priority)
        let custom_models_path = config.home_dir.join("data").join("custom_models.json");
        model_catalog.load_custom_models(&custom_models_path);
        let available_count = model_catalog.available_models().len();
        let total_count = model_catalog.list_models().len();
        let local_count = model_catalog
            .list_providers()
            .iter()
            .filter(|p| !p.key_required)
            .count();
        info!(
            "Model catalog: {total_count} models, {available_count} available from configured providers ({local_count} local)"
        );

        // Use the chain, or create a stub driver if everything failed.
        //
        // Built after the catalog load so the boot-level fallback chain can
        // re-resolve its reasoning metadata per slot (#8616 review): the
        // catalog is what tells a slot whether it declared `xhigh` or nothing
        // at all. Everything the block consumes is ready before the catalog
        // block and `driver` is not read until `AuxClient::new` below.
        let driver: Arc<dyn LlmDriver> = if driver_chain.len() > 1 {
            // Zip model_chain with provider_chain so each slot's
            // provider name lands in `FallbackDriver`'s exhaustion-store
            // keys. The two vectors are built in lock-step above.
            let triples: Vec<(Arc<dyn LlmDriver>, String, String)> = model_chain
                .into_iter()
                .zip(provider_chain.iter())
                .map(|((d, m), p)| (d, m, p.clone()))
                .collect();
            let fb = super::llm_drivers::boot_fallback_driver(
                triples,
                exhaustion_store.clone(),
                Arc::new(model_catalog.clone()),
            );
            Arc::new(fb)
        } else if let Some(single) = driver_chain.into_iter().next() {
            single
        } else {
            // All drivers failed — use a stub that returns a helpful error.
            // The kernel boots, dashboard is accessible, users can fix their config.
            warn!("No LLM drivers available — agents will return errors until a provider is configured");
            Arc::new(StubDriver) as Arc<dyn LlmDriver>
        };

        // Initialize skill registry. Before `load_all()` we set the
        // operator-supplied disabled list so the loader can skip those
        // names at manifest-read time (avoids scanning, prompt-injection
        // checks, and hot-reload traffic for skills the operator never
        // wants active). After the primary dir we fold in any
        // `extra_dirs` — read-only overlays whose skills do NOT override
        // locally-installed skills of the same name (see
        // `load_external_dirs`). The exact same order is repeated in
        // `reload_skills` so hot-reload doesn't silently forget either
        // field.
        let skills_dir = config.home_dir.join("skills");
        let mut skill_registry = librefang_skills::registry::SkillRegistry::new(skills_dir);
        skill_registry.set_disabled_skills(config.skills.disabled.clone());

        // `[skills] load_user = false` limits the registry to the curated `extra_dirs` overlay; `reload_skills_with` applies the same gate.
        if config.skills.load_user {
            match skill_registry.load_all() {
                Ok(count) => {
                    if count > 0 {
                        info!("Loaded {count} user skill(s) from skill registry");
                    }
                }
                Err(e) => {
                    warn!("Failed to load skill registry: {e}");
                }
            }
        } else {
            info!(
                "[skills] load_user = false — not loading skills from the primary skills directory"
            );
        }
        if !config.skills.extra_dirs.is_empty() {
            match skill_registry.load_external_dirs(&config.skills.extra_dirs) {
                Ok(count) if count > 0 => {
                    info!(
                        "Loaded {count} external skill(s) from {} extra dir(s)",
                        config.skills.extra_dirs.len()
                    );
                }
                Ok(_) => {}
                Err(e) => {
                    warn!("Failed to load external skill dirs: {e}");
                }
            }
        }
        // In Stable mode, freeze the skill registry
        if config.mode == KernelMode::Stable {
            skill_registry.freeze();
        }

        // Initialize hand registry (curated autonomous packages)
        let hand_registry = librefang_hands::registry::HandRegistry::new();
        router::set_hand_route_home_dir(&config.home_dir);
        let (hand_count, _) = hand_registry.reload_from_disk(&config.home_dir);
        if hand_count > 0 {
            info!("Loaded {hand_count} hand(s)");
        }

        // Run the one-time migration from the legacy two-store layout
        // (`integrations.toml` + `integrations/`) into the unified
        // `config.toml` + `mcp/catalog/` layout. This is a no-op after the
        // first successful run.
        //
        // We reload `config.toml` ONLY when the migrator reports it actually
        // wrote something (`Ok(Some(_))`). Reloading unconditionally would
        // silently replace the caller's in-memory config with whatever is on
        // disk, which is wrong when the caller started the kernel with a
        // non-default config path or a programmatically-built config.
        let migrated = match librefang_runtime::mcp_migrate::migrate_if_needed(
            &config.home_dir,
            &config_path_boot,
        ) {
            Ok(Some(summary)) => {
                info!("MCP migration: {summary}");
                true
            }
            Ok(None) => false,
            Err(e) => {
                warn!("MCP migration skipped due to error: {e}");
                false
            }
        };

        // Load the MCP catalog from `~/.librefang/mcp/catalog/`.
        let mut mcp_catalog = librefang_extensions::catalog::McpCatalog::new(&config.home_dir);
        let catalog_count = mcp_catalog.load(&config.home_dir);
        info!("MCP catalog: {catalog_count} template(s) available");

        let config = if migrated {
            let cfg_path = config_path_boot.clone();
            if cfg_path.is_file() {
                match load_config(Some(&cfg_path)) {
                    Ok(reloaded) => {
                        // Defensive: only accept the reloaded view if it didn't drop
                        // any `[[mcp_servers]]` entries the caller already had.
                        if reloaded.mcp_servers.len() >= config.mcp_servers.len() {
                            reloaded
                        } else {
                            config
                        }
                    }
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "Failed to re-read migrated config; using in-memory copy"
                        );
                        config
                    }
                }
            } else {
                config
            }
        } else {
            config
        };
        // DB rows override file entries by name; empty table is a no-op (supports K8s read-only ConfigMaps, #6021).
        // Shared `merge_over` keeps this overlay byte-identical to the hot-reload path (#6113).
        let all_mcp_servers = {
            let mcp_config_store = librefang_memory::McpConfigStore::new(memory.pool());
            match mcp_config_store.merge_over(config.mcp_servers.clone()) {
                Ok((merged, added, overridden)) => {
                    if added > 0 || overridden > 0 {
                        info!(
                            "MCP config (DB): {added} added, {overridden} overridden from \
                             mcp_server_configs"
                        );
                    }
                    merged
                }
                Err(e) => {
                    warn!("Failed to load DB-backed MCP server configs: {e}");
                    config.mcp_servers.clone()
                }
            }
        };

        // Initialize MCP health monitor.
        // [health_check] section overrides [extensions] when explicitly set (non-default).
        let hc_interval = if config.health_check.health_check_interval_secs != 60 {
            config.health_check.health_check_interval_secs
        } else {
            config.extensions.health_check_interval_secs
        };
        let health_config = librefang_extensions::health::HealthMonitorConfig {
            auto_reconnect: config.extensions.auto_reconnect,
            max_reconnect_attempts: config.extensions.reconnect_max_attempts,
            max_backoff_secs: config.extensions.reconnect_max_backoff_secs,
            check_interval_secs: hc_interval,
        };
        let mcp_health = Arc::new(librefang_extensions::health::HealthMonitor::new(
            health_config,
        ));
        // Register every configured MCP server for health monitoring.
        for srv in &all_mcp_servers {
            mcp_health.register(&srv.name);
        }

        // Initialize web tools (multi-provider search + SSRF-protected fetch + caching)
        let cache_ttl = std::time::Duration::from_secs(config.web.cache_ttl_minutes * 60);
        let web_cache = Arc::new(librefang_runtime::web_cache::WebCache::new(cache_ttl));
        let brave_auth_profiles: Vec<(String, u32)> = config
            .auth_profiles
            .get("brave")
            .map(|profiles| {
                profiles
                    .iter()
                    .map(|p| (p.api_key_env.clone(), p.priority))
                    .collect()
            })
            .unwrap_or_default();
        let web_ctx = librefang_runtime::web_search::WebToolsContext {
            search: librefang_runtime::web_search::WebSearchEngine::new(
                config.web.clone(),
                web_cache.clone(),
                brave_auth_profiles,
            ),
            fetch: librefang_runtime::web_fetch::WebFetchEngine::new(
                config.web.fetch.clone(),
                web_cache,
            ),
        };

        // #7912: the identity of the embedding model actually in use, in
        // `provider/model` form. This is deliberately not
        // `config.memory.embedding_model` — the resolution below substitutes a
        // provider default when the configured string is one of the two
        // built-in placeholders, and auto-detection picks the provider from the
        // environment, so the configured string and the model that produced a
        // vector routinely differ. Only the resolved pair identifies the vector
        // space a stored embedding belongs to.
        let mut effective_embedding_identity: Option<String> = None;

        // Auto-detect embedding driver for vector similarity search
        let embedding_driver: Option<
            Arc<dyn librefang_runtime::embedding::EmbeddingDriver + Send + Sync>,
        > = if config.memory.fts_only == Some(true) {
            info!("FTS-only memory mode active — skipping embedding driver, using SQLite FTS5 text search");
            None
        } else {
            use librefang_runtime::embedding::create_embedding_driver;
            let configured_model = &config.memory.embedding_model;
            if let Some(ref provider) = config.memory.embedding_provider {
                // Explicit config takes priority — use the configured embedding model.
                // If the user left embedding_model at the default ("all-MiniLM-L6-v2"),
                // pick a sensible default for the chosen provider so we don't send a
                // local model name to a cloud API.
                let model = if configured_model == "all-MiniLM-L6-v2"
                    || configured_model == "text-embedding-3-small"
                {
                    default_embedding_model_for_provider(provider)
                } else {
                    configured_model.as_str()
                };
                let api_key_env = config.memory.embedding_api_key_env.as_deref().unwrap_or("");
                // Prefer the catalog's provider base_url (which already has
                // `config.provider_urls` overrides applied at this point, see
                // `apply_url_overrides` above). Falls back to `provider_urls`
                // directly if the catalog has no entry for this provider —
                // and ultimately to the hardcoded default baked into
                // `create_embedding_driver` if neither source knows.
                let custom_url = model_catalog
                    .get_provider(provider)
                    .map(|p| p.base_url.as_str())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        config
                            .provider_urls
                            .get(provider.as_str())
                            .map(|s| s.as_str())
                    });
                match create_embedding_driver(
                    provider,
                    model,
                    api_key_env,
                    custom_url,
                    config.memory.embedding_dimensions,
                ) {
                    Ok(d) => {
                        info!(provider = %provider, model = %model, "Embedding driver configured from memory config");
                        effective_embedding_identity = Some(format!("{provider}/{model}"));
                        Some(Arc::from(d))
                    }
                    Err(e) => {
                        warn!(provider = %provider, error = %e, "Embedding driver init failed — falling back to text search");
                        None
                    }
                }
            } else {
                // No explicit provider configured — probe environment to find one.
                use librefang_runtime::embedding::detect_embedding_provider;
                if let Some(detected) = detect_embedding_provider() {
                    let model = if configured_model == "all-MiniLM-L6-v2"
                        || configured_model == "text-embedding-3-small"
                    {
                        default_embedding_model_for_provider(detected)
                    } else {
                        configured_model.as_str()
                    };
                    // Prefer catalog-derived base_url (with user overrides
                    // already applied) over raw `config.provider_urls`, so a
                    // provider entry from the registry with a non-default
                    // base URL (e.g. Cohere's `api.cohere.com/v2`) is actually
                    // honored rather than silently falling back to the
                    // hardcoded default inside `create_embedding_driver`.
                    let provider_url = model_catalog
                        .get_provider(detected)
                        .map(|p| p.base_url.as_str())
                        .filter(|s| !s.is_empty())
                        .or_else(|| config.provider_urls.get(detected).map(|s| s.as_str()));
                    // Determine the API key env var for the detected provider.
                    // `detect_embedding_provider` never returns `"groq"` (Groq
                    // has no embeddings endpoint), so it doesn't appear here.
                    let key_env = match detected {
                        "openai" => "OPENAI_API_KEY",
                        "openrouter" => "OPENROUTER_API_KEY",
                        "mistral" => "MISTRAL_API_KEY",
                        "together" => "TOGETHER_API_KEY",
                        "fireworks" => "FIREWORKS_API_KEY",
                        "cohere" => "COHERE_API_KEY",
                        _ => "",
                    };
                    match create_embedding_driver(
                        detected,
                        model,
                        key_env,
                        provider_url,
                        config.memory.embedding_dimensions,
                    ) {
                        Ok(d) => {
                            info!(provider = %detected, model = %model, "Embedding driver auto-detected");
                            effective_embedding_identity = Some(format!("{detected}/{model}"));
                            Some(Arc::from(d))
                        }
                        Err(e) => {
                            warn!(provider = %detected, error = %e, "Auto-detected embedding driver init failed — falling back to text search");
                            None
                        }
                    }
                } else {
                    warn!(
                        "No embedding provider available. Set one of: OPENAI_API_KEY, \
                         OPENROUTER_API_KEY, MISTRAL_API_KEY, TOGETHER_API_KEY, \
                         FIREWORKS_API_KEY, COHERE_API_KEY, or configure Ollama. \
                         (GROQ_API_KEY is not accepted — Groq has no embeddings endpoint.)"
                    );
                    None
                }
            }
        };

        // #7912: stamp new vectors with the model that produced them, and tell
        // the operator when the store already holds vectors from a different
        // one. Both models in the report on that issue are 1024-dimensional, so
        // the length check inside `cosine_similarity` never fires and the only
        // symptom of a model swap is that retrieval quietly goes random.
        if let Some(ref identity) = effective_embedding_identity {
            memory.set_embedding_model(identity);
            match memory.embedding_model_census() {
                Ok(census) => {
                    // BTreeMap, so the rendered summary is byte-identical across
                    // boots for the same store rather than reshuffling per run.
                    let stale: Vec<String> = census
                        .iter()
                        .filter(|(model, _)| model.as_str() != identity.as_str())
                        .map(|(model, count)| format!("{model}={count}"))
                        .collect();
                    if !stale.is_empty() {
                        warn!(
                            active_model = %identity,
                            stale = %stale.join(", "),
                            "Stored embeddings were produced by a different model than the one now configured. \
                             Cosine similarity across two embedding spaces is meaningless, so those vectors are \
                             skipped during vector recall. Restore the previous embedding_model, or re-embed \
                             the affected rows."
                        );
                    } else {
                        debug!(active_model = %identity, "Embedding model census clean");
                    }
                }
                Err(e) => {
                    warn!(error = %e, "Embedding model census failed; skipping the model-drift check");
                }
            }
        }

        let browser_ctx = librefang_runtime::browser::BrowserManager::new(config.browser.clone());

        // Initialize media understanding engine. The kernel-global
        // `[capabilities]` block is folded in here so understanding requests
        // route to the operator-nominated provider/model instead of the
        // env-var cascade; per-agent `[capabilities]` is layered on top of
        // this at turn time by the agent loop.
        let media_engine = librefang_runtime::media_understanding::MediaEngine::new(
            config
                .media
                .clone()
                .with_capability_routing(&config.capabilities),
        );
        let tts_engine = librefang_runtime::tts::TtsEngine::new(config.tts.clone());
        let media_drivers =
            librefang_runtime::media::MediaDriverCache::new_with_urls(config.provider_urls.clone());
        // Load media provider order from registry
        media_drivers.load_providers_from_registry(model_catalog.list_providers());
        // Generation-side routing: a nominated provider is tried before the
        // registry preference order for that capability.
        media_drivers.set_capability_routing(&config.capabilities);
        let mut pairing = crate::pairing::PairingManager::new(config.pairing.clone());

        // Load paired devices from database and set up persistence callback
        if config.pairing.enabled {
            match memory.load_paired_devices() {
                Ok(rows) => {
                    let devices: Vec<crate::pairing::PairedDevice> = rows
                        .into_iter()
                        .filter_map(|row| {
                            Some(crate::pairing::PairedDevice {
                                device_id: row["device_id"].as_str()?.to_string(),
                                display_name: row["display_name"].as_str()?.to_string(),
                                platform: row["platform"].as_str()?.to_string(),
                                paired_at: chrono::DateTime::parse_from_rfc3339(
                                    row["paired_at"].as_str()?,
                                )
                                .ok()?
                                .with_timezone(&chrono::Utc),
                                last_seen: chrono::DateTime::parse_from_rfc3339(
                                    row["last_seen"].as_str()?,
                                )
                                .ok()?
                                .with_timezone(&chrono::Utc),
                                push_token: row["push_token"].as_str().map(String::from),
                                api_key_hash: row["api_key_hash"]
                                    .as_str()
                                    .unwrap_or("")
                                    .to_string(),
                            })
                        })
                        .collect();
                    pairing.load_devices(devices);
                }
                Err(e) => {
                    warn!("Failed to load paired devices from database: {e}");
                }
            }

            let persist_memory = Arc::clone(&memory);
            pairing.set_persist(Box::new(move |device, op| match op {
                crate::pairing::PersistOp::Save => {
                    if let Err(e) = persist_memory.save_paired_device(
                        &device.device_id,
                        &device.display_name,
                        &device.platform,
                        &device.paired_at.to_rfc3339(),
                        &device.last_seen.to_rfc3339(),
                        device.push_token.as_deref(),
                        &device.api_key_hash,
                    ) {
                        tracing::warn!("Failed to persist paired device: {e}");
                    }
                }
                crate::pairing::PersistOp::Remove => {
                    if let Err(e) = persist_memory.remove_paired_device(&device.device_id) {
                        tracing::warn!("Failed to remove paired device from DB: {e}");
                    }
                }
            }));
        }

        // Initialize cron scheduler
        let cron_scheduler =
            crate::cron::CronScheduler::new(&config.home_dir, config.max_cron_jobs);
        match cron_scheduler.load() {
            Ok(count) => {
                if count > 0 {
                    info!("Loaded {count} cron job(s) from disk");
                    // Bug #3828: warn about any fires that were missed while the
                    // daemon was down.  We use "5 minutes ago" as a conservative
                    // lower bound because we don't persist a shutdown timestamp;
                    // operators can correlate with daemon restart time in logs.
                    // This only logs warnings — it does not catch-up-fire.
                    let warn_since = chrono::Utc::now() - chrono::Duration::minutes(5);
                    cron_scheduler.log_missed_fires_since(warn_since);
                }
            }
            Err(e) => {
                warn!("Failed to load cron jobs: {e}");
            }
        }
        // Warn about any jobs that missed fires while the daemon was offline,
        // and reschedule them to fire immediately on the next tick (#3828).
        cron_scheduler.warn_missed_fires();

        // Initialize trigger engine and reload persisted triggers
        let trigger_engine = TriggerEngine::with_config(&config.triggers, &config.home_dir);
        match trigger_engine.load() {
            Ok(count) => {
                if count > 0 {
                    info!("Loaded {count} trigger job(s) from disk");
                }
            }
            Err(e) => {
                warn!("Failed to load trigger jobs: {e}");
            }
        }

        // Initialize execution approval manager
        let approval_manager =
            crate::approval::ApprovalManager::new_with_db(config.approval.clone(), memory.pool());

        // Validate notification config — warn (not error) on unrecognized values
        {
            let known_events = KNOWN_NOTIFICATION_EVENTS;
            for (i, rule) in config.notification.agent_rules.iter().enumerate() {
                for event in &rule.events {
                    if !known_events.contains(&event.as_str()) {
                        warn!(
                            rule_index = i,
                            agent_pattern = %rule.agent_pattern,
                            event = %event,
                            known = ?known_events,
                            "Notification agent_rule references unknown event type"
                        );
                    }
                }
            }
        }

        // Initialize binding/broadcast/auto-reply from config
        let initial_bindings = config.bindings.clone();
        let initial_broadcast = config.broadcast.clone();
        let auto_reply_engine = crate::auto_reply::AutoReplyEngine::new(config.auto_reply.clone());
        let initial_budget = config.budget.clone();

        // Initialize command queue with configured concurrency limits
        let command_queue = librefang_runtime::command_lane::CommandQueue::with_capacities(
            config.queue.concurrency.main_lane as u32,
            config.queue.concurrency.cron_lane as u32,
            config.queue.concurrency.subagent_lane as u32,
            config.queue.concurrency.trigger_lane as u32,
        );

        // Build the pluggable context engine from config
        let context_engine_config = librefang_runtime::context_engine::ContextEngineConfig {
            context_window_tokens: 200_000, // default, overridden per-agent at call time
            stable_prefix_mode: config.stable_prefix_mode,
            max_recall_results: 5,
            compaction: Some(config.compaction.clone()),
            output_schema_strict: false,
            max_hook_calls_per_minute: 0,
        };
        let context_engine: Option<Box<dyn librefang_runtime::context_engine::ContextEngine>> = {
            let emb_arc: Option<
                Arc<dyn librefang_runtime::embedding::EmbeddingDriver + Send + Sync>,
            > = embedding_driver.as_ref().map(Arc::clone);
            let vault_path = config.home_dir.join("vault.enc");
            let engine = librefang_runtime::context_engine::build_context_engine(
                &config.context_engine,
                context_engine_config.clone(),
                memory.clone(),
                emb_arc,
                &|secret_name| {
                    let mut vault =
                        librefang_extensions::vault::CredentialVault::new(vault_path.clone());
                    if vault.unlock().is_err() {
                        return None;
                    }
                    vault.get(secret_name).map(|v| v.as_str().to_string())
                },
            );
            Some(engine)
        };

        let workflow_home_dir = config.home_dir.clone();
        let oauth_home_dir = config.home_dir.clone();
        let checkpoint_base_dir = config.home_dir.clone();
        let a2a_db_path = config.data_dir.join("a2a_tasks.db");
        // Resolve the audit anchor path from `[audit].anchor_path`. When
        // unset, the default is `data_dir/audit.anchor` — good enough to
        // catch most casual tampering since it sits next to the SQLite
        // file. When the operator points it somewhere the daemon can
        // write to but unprivileged code cannot (chmod-0400 file, systemd
        // `ReadOnlyPaths=` mount, NFS share, pipe to `logger`), the same
        // rewrite check becomes a real supply-chain boundary. Relative
        // paths resolve against `data_dir` so operators can write
        // `anchor_path = "audit/tip.anchor"` without hard-coding an
        // absolute path in config.toml.
        let audit_anchor_path = match config.audit.anchor_path.as_ref() {
            Some(path) if path.is_absolute() => path.clone(),
            Some(path) => config.data_dir.join(path),
            None => config.data_dir.join("audit.anchor"),
        };
        let hooks_dir = config.home_dir.join("hooks");
        // Optional memory-wiki vault (#3329). Off by default; only
        // constructed when the operator has flipped `[memory_wiki]
        // enabled = true`. A construction failure (e.g. unwritable
        // vault path) logs a warning and disables the vault for this
        // boot — it must not abort the kernel because the rest of the
        // daemon is independent of the wiki feature. Lost during the
        // kernel/mod split; restored here alongside the
        // `wiki_vault` field on `LibreFangKernel` and the trait
        // method bodies in `handles/wiki_access.rs`.
        let wiki_vault: Option<Arc<librefang_memory_wiki::WikiVault>> =
            if config.memory_wiki.enabled {
                match librefang_memory_wiki::WikiVault::new(&config.memory_wiki, &config.home_dir) {
                    Ok(v) => Some(Arc::new(v)),
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "[memory_wiki] enabled but vault construction failed; \
                             wiki tools will return KernelOpError::unavailable"
                        );
                        None
                    }
                }
            } else {
                None
            };
        // Snapshot the initial taint rule registry into a shared
        // `Arc<ArcSwap<...>>`. This swap is the single source of truth read
        // by every connected MCP server's scanner — `Self::reload_config`
        // calls `.store(...)` on it so config edits propagate without
        // restarting servers.
        let initial_taint_rules =
            std::sync::Arc::new(arc_swap::ArcSwap::from_pointee(config.taint_rules.clone()));
        // Build the aux client BEFORE moving `config` into the struct so we
        // can clone the snapshot without re-loading from the swap. The
        // primary driver is shared by `Arc::clone` so failover behaviour
        // matches the kernel's main `default_driver`.
        //
        // The aux client carries the SAME `ProviderExhaustionStore` that
        // the primary driver and metering engine were wired with, so an
        // exhaustion on the main path (rate limit, operator budget cap)
        // is honoured by every aux chain — and vice versa (#4807).
        let initial_aux_client = librefang_runtime::aux_client::AuxClient::new(
            std::sync::Arc::new(config.clone()),
            Arc::clone(&driver),
        )
        .with_exhaustion_store(exhaustion_store.clone())
        // Thread the model-catalog snapshot so aux resolution can reach
        // catalog-only custom providers' `api_key_env` / `base_url` (#5755
        // parity for side tasks); without it a custom cheap-tier provider
        // never initialises and side tasks bill the primary.
        .with_model_catalog(std::sync::Arc::new(model_catalog.clone()));
        // Pre-parse `config.toml` once at boot so the per-message hot path
        // never has to re-read it (#3722). Errors here are non-fatal — the
        // skill config injection layer treats a missing/invalid file as an
        // empty table, which is the same semantics as the previous on-miss
        // path.
        let initial_raw_config_toml = load_raw_config_toml(&config_path_boot);

        // Canonical agent UUID registry (refs #4614). Loaded from
        // `<home_dir>/agent_identities.toml`; missing or malformed files
        // start the registry empty (the load helper logs the cause).
        let agent_identities = Arc::new(
            crate::agent_identity_registry::AgentIdentityRegistry::load(&config.home_dir),
        );
        if !agent_identities.is_empty() {
            info!(
                count = agent_identities.len(),
                "Loaded canonical agent UUID registry"
            );
        }

        // Extract before config is moved into ArcSwap.
        let wf_default_total_timeout = config.workflow_default_total_timeout_secs;

        // ── Credential pools ────────────────────────────────────────────────
        // Build per-provider key rotation pools from `[[credential_pools]]` in
        // config.toml. Each pool is a `DashMap<String, ArcCredentialPool>`.
        let credential_pools = {
            use librefang_llm_drivers::PoolStrategy;
            let pools = dashmap::DashMap::new();
            for pool_cfg in &config.credential_pools {
                if pool_cfg.keys.is_empty() {
                    continue;
                }
                // Carry the operator-facing label with each materialized
                // credential so the snapshot endpoint never has to re-align
                // labels positionally against the original config list
                // (Codex #5260: a skipped env var would shift the labels
                // onto the wrong key/cooldown row).
                let mut labeled_keys: Vec<(String, String, u32)> =
                    Vec::with_capacity(pool_cfg.keys.len());
                for key_cfg in &pool_cfg.keys {
                    match std::env::var(&key_cfg.api_key_env) {
                        Ok(key) => {
                            labeled_keys.push((key, key_cfg.label.clone(), key_cfg.priority));
                        }
                        Err(_) => {
                            warn!(
                                env_var = %key_cfg.api_key_env,
                                label = %key_cfg.label,
                                provider = %pool_cfg.provider,
                                "Credential pool key env var not set — skipping"
                            );
                        }
                    }
                }
                if labeled_keys.is_empty() {
                    warn!(
                        provider = %pool_cfg.provider,
                        "Credential pool has no resolvable keys — skipping"
                    );
                    continue;
                }
                let strategy: PoolStrategy = match pool_cfg.strategy {
                    librefang_types::config::CredentialPoolStrategy::FillFirst => {
                        PoolStrategy::FillFirst
                    }
                    librefang_types::config::CredentialPoolStrategy::RoundRobin => {
                        PoolStrategy::RoundRobin
                    }
                    librefang_types::config::CredentialPoolStrategy::Random => PoolStrategy::Random,
                    librefang_types::config::CredentialPoolStrategy::LeastUsed => {
                        PoolStrategy::LeastUsed
                    }
                };
                let pool = librefang_llm_drivers::new_arc_pool_with_labels(labeled_keys, strategy);
                info!(
                    provider = %pool_cfg.provider,
                    strategy = ?pool_cfg.strategy,
                    key_count = pool_cfg.keys.len(),
                    "Initialized credential pool"
                );
                pools.insert(pool_cfg.provider.clone(), pool);
            }
            pools
        };

        // Capture the audit append-path soft-cap (#5665) before
        // `config` is moved into the ArcSwap below — the value is then
        // pushed into the freshly-constructed `AuditLog` via
        // `set_max_in_memory_entries`. `None` / `0` leaves the default
        // `MAX_AUDIT_ENTRIES` fallback in place.
        let audit_soft_cap = config.audit.retention.max_in_memory_entries.unwrap_or(0);

        let kernel = Self {
            home_dir_boot: config.home_dir.clone(),
            config_path_boot,
            data_dir_boot: config.data_dir.clone(),
            provisioning: ArcSwap::new(std::sync::Arc::new(
                crate::provisioning::ProvisioningRuntime::default(),
            )),
            config: ArcSwap::new(std::sync::Arc::new(config)),
            raw_config_toml: ArcSwap::new(std::sync::Arc::new(initial_raw_config_toml)),
            agents: crate::kernel::subsystems::AgentSubsystem::new(agent_identities, supervisor),
            events: crate::kernel::subsystems::EventSubsystem::new(),
            memory: crate::kernel::subsystems::MemorySubsystem::new(
                memory.clone(),
                wiki_vault.clone(),
            ),
            workflows: crate::kernel::subsystems::WorkflowSubsystem::new(
                {
                    let mut wf_engine = WorkflowEngine::new_with_store(
                        librefang_memory::WorkflowStore::new(memory.pool()),
                        &workflow_home_dir,
                    );
                    wf_engine.default_total_timeout_secs = wf_default_total_timeout;
                    wf_engine
                },
                trigger_engine,
                background,
                goal_runner,
                cron_scheduler,
                command_queue,
            ),
            // ArcSwap lets config_reload rebuild on `[llm.auxiliary]` edits
            // without invalidating any long-lived `Arc<Kernel>` handle.
            llm: crate::kernel::subsystems::LlmSubsystem::new(
                driver,
                initial_aux_client,
                embedding_driver,
                model_catalog,
                credential_pools,
            ),
            wasm_sandbox,
            security: crate::kernel::subsystems::SecuritySubsystem::new(auth, pairing),
            skills: crate::kernel::subsystems::SkillsSubsystem::new(
                skill_registry,
                hand_registry,
                Self::MAX_INFLIGHT_SKILL_REVIEWS,
            ),
            mcp: crate::kernel::subsystems::McpSubsystem::new(
                Arc::new(crate::mcp_oauth_provider::KernelOAuthProvider::new(
                    oauth_home_dir,
                )),
                mcp_catalog,
                mcp_health,
                all_mcp_servers,
            ),
            media: crate::kernel::subsystems::MediaSubsystem::new(
                web_ctx,
                browser_ctx,
                media_engine,
                tts_engine,
                media_drivers,
            ),
            mesh: crate::kernel::subsystems::MeshSubsystem::new(
                librefang_runtime::a2a::A2aTaskStore::with_persistence(1000, &a2a_db_path),
                initial_bindings,
                initial_broadcast,
            ),
            governance: crate::kernel::subsystems::GovernanceSubsystem::new(
                approval_manager,
                crate::hooks::ExternalHookSystem::load(hooks_dir),
            ),
            auto_reply_engine,
            processes: crate::kernel::subsystems::ProcessSubsystem::new(
                Arc::new(librefang_runtime::process_manager::ProcessManager::new(5)),
                Arc::new(librefang_runtime::process_registry::ProcessRegistry::new()),
            ),
            booted_at: std::time::Instant::now(),
            tool_policy_override: std::sync::RwLock::new(None),
            context_engine,
            context_engine_config,
            context_engine_overrides: std::sync::Mutex::new(std::collections::HashMap::new()),
            self_handle: OnceLock::new(),
            acp_fs_clients: dashmap::DashMap::new(),
            acp_terminal_clients: dashmap::DashMap::new(),
            provider_unconfigured_logged: std::sync::atomic::AtomicBool::new(false),
            config_reload_lock: tokio::sync::RwLock::new(()),
            prompt_metadata_cache: PromptMetadataCache::new(),
            metering: crate::kernel::subsystems::MeteringSubsystem::new(
                {
                    let audit_log = AuditLog::with_db_anchored(memory.pool(), audit_anchor_path);
                    // Project the operator-configured cap onto the
                    // append-path soft ceiling (#5665) so the in-memory
                    // window stays bounded between scheduled `trim()`
                    // cycles, not just at trim-tick boundaries. `0`
                    // (the `None` case) leaves the default
                    // `MAX_AUDIT_ENTRIES` fallback in effect.
                    audit_log.set_max_in_memory_entries(audit_soft_cap);
                    Arc::new(audit_log)
                },
                metering,
                initial_budget,
            ),
            shutdown_tx: tokio::sync::watch::channel(false).0,
            checkpoint_manager: {
                let cp_dir = checkpoint_base_dir
                    .join(librefang_runtime::checkpoint_manager::CHECKPOINT_BASE);
                Some(Arc::new(
                    librefang_runtime::checkpoint_manager::CheckpointManager::new(cp_dir),
                ))
            },
            taint_rules_swap: initial_taint_rules,
            log_reloader: OnceLock::new(),
            oauth_cache_invalidator: OnceLock::new(),
        };

        // Initialize proactive memory system (mem0-style) from config.
        // Uses extraction_model if set, otherwise falls back to agent's default model.
        // This allows using a cheap model (e.g., llama/haiku) for extraction while
        // keeping an expensive model (e.g., opus/gpt-4o) for agent responses.
        //
        // #4871: extraction_model accepts `provider:model` or `provider/model`
        // when the prefix is a registered provider (matches AuxClient and
        // alias.toml conventions, respectively). Bare model names continue to
        // route through `default_driver` (legacy behaviour).
        let cfg = kernel.config.load();
        if cfg.proactive_memory.enabled {
            let pm_config = cfg.proactive_memory.clone();
            let configured_extraction_model =
                pm_config.extraction_model.clone().filter(|s| !s.is_empty());
            let extraction_spec = configured_extraction_model
                .clone()
                .unwrap_or_else(|| cfg.default_model.model.clone());

            let catalog = kernel.llm.model_catalog.load();
            let (extraction_provider, extraction_model_name) = resolve_extraction_model_target(
                &extraction_spec,
                &cfg.default_model.provider,
                |name| catalog.get_provider(name).is_some(),
            );
            // Strip provider prefix (e.g. "minimax/minimax-M2.5-highspeed" → "minimax-M2.5-highspeed")
            // so the model name is valid for the upstream API. Idempotent on
            // strings that don't carry the prefix.
            let extraction_model_name = librefang_runtime::agent_loop::strip_provider_prefix(
                &extraction_model_name,
                &extraction_provider,
            );

            // Say out loud which model ended up doing the extraction, and
            // whether anyone chose it — *after* resolution, so the line names
            // the provider and the model that will actually be called rather
            // than the spec string that was fed in. An inherited
            // `provider/model` spec logged before resolution answers neither
            // "which provider" nor "what will the upstream API see", which is
            // the whole question.
            //
            // The fallback to `default_model` used to be silent, and silence
            // is what made it expensive: on a live deployment an agent was
            // answering in 2 s on its own fast model while its memory
            // extraction ran on the global default — a reasoning model that
            // needs 30.5 s for the *smallest possible* extraction, against a
            // 30 s ceiling it could therefore never meet. It failed on every
            // single turn, retried four times, and held each finished reply
            // for over two minutes. Nothing in the operator's config file
            // mentioned that model in connection with memory at all, so there
            // was nothing to read and no reason to suspect it.
            //
            // Inheriting the default is the documented behaviour of an unset
            // field, so it is reported at INFO, not WARN: a warning that fires
            // on every default install is a warning operators learn to skip,
            // and the one path here that is genuinely surprising — the driver
            // failing to build and extraction silently losing its LLM — needs
            // that level to still mean something.
            let extraction_target = MemoryExtractionTarget {
                configured_spec: configured_extraction_model.clone(),
                provider: extraction_provider.clone(),
                model: extraction_model_name.clone(),
            };
            if configured_extraction_model.is_some() {
                debug!(
                    extraction_spec = %extraction_spec,
                    extraction_provider = %extraction_provider,
                    extraction_model = %extraction_model_name,
                    "proactive memory: using the configured extraction model"
                );
            } else {
                info!(
                    extraction_spec = %extraction_spec,
                    extraction_provider = %extraction_provider,
                    extraction_model = %extraction_model_name,
                    "proactive memory: no [proactive_memory] extraction_model is set, so \
                     extraction inherits the global default model. This runs on every turn \
                     after the reply is ready, so a slow model here delays every answer. \
                     Set [proactive_memory] extraction_model to a small, fast model to \
                     decouple it from the model your agents converse with."
                );
            }

            // Build the extraction driver: reuse the kernel's default driver
            // when extraction provider == default provider (no extra
            // driver_cache entry); otherwise build a fresh driver for the
            // named provider. On build failure, WARN and fall back to NO
            // LLM extractor (proactive memory then uses substring fallback)
            // — explicit visible degradation beats silently 404'ing the
            // operator's named provider on every turn (the original #4871
            // bug).
            let mut extraction_driver_error: Option<String> = None;
            let llm: Option<(Arc<dyn librefang_runtime::llm_driver::LlmDriver>, String)> =
                if extraction_provider == cfg.default_model.provider {
                    Some((
                        Arc::clone(&kernel.llm.default_driver) as _,
                        extraction_model_name,
                    ))
                } else {
                    match build_extraction_driver(&cfg, &extraction_provider, &mcp_bridge_cfg) {
                        Ok(driver) => Some((driver, extraction_model_name)),
                        Err(e) => {
                            warn!(
                                extraction_spec = %extraction_spec,
                                extraction_provider = %extraction_provider,
                                extraction_model = %extraction_model_name,
                                error = %e,
                                "Failed to build extraction LLM driver for the configured \
                                 [proactive_memory] extraction_model; falling back to substring \
                                 extraction. Check that the named provider has its API key + \
                                 base URL configured."
                            );
                            extraction_driver_error = Some(e.to_string());
                            None
                        }
                    }
                };
            // Use the _with_extractor variant so we get the concrete
            // `LlmMemoryExtractor` back alongside the store. The extractor
            // needs a `Weak<dyn KernelHandle>` installed before its fork-
            // based extraction path can light up, and that weak ref can
            // only be formed after `Arc::new(kernel)` — so we hold the
            // concrete handle here and call `install_kernel_handle` from
            // `set_self_handle` below.
            let embedding = kernel.llm.embedding_driver.as_ref().map(Arc::clone);
            // Thread the global `prompt_caching` toggle through so the
            // extractor's fallback `driver.complete()` path respects the
            // same switch operators use for the main loop. The fork path
            // inherits caching from the agent's manifest metadata which
            // the kernel derives from this same flag.
            let prompt_caching = cfg.prompt_caching;
            // A sidecar extractor takes precedence inside
            // `init_proactive_memory_full_with_extractor` and bypasses the LLM
            // path wholesale, so it is one of the ways a resolved model ends up
            // not being the thing that writes memories. Read it before
            // `pm_config` is moved.
            let sidecar_command = pm_config
                .extractor_sidecar
                .as_ref()
                .map(|s| s.command.trim().to_string())
                .filter(|c| !c.is_empty());
            let result =
                librefang_runtime::proactive_memory::init_proactive_memory_full_with_extractor(
                    Arc::clone(&kernel.memory.substrate),
                    pm_config,
                    llm,
                    embedding,
                    prompt_caching,
                );

            // Record the *outcome*, not the intent. Every reporting surface
            // reads this snapshot instead of re-deriving "which model extracts
            // memories" from `KernelConfig`, because a re-derivation cannot see
            // any of the three ways the configured model stops being the answer
            // — the store never being built, a sidecar taking over, or the
            // driver failing to build and extraction quietly dropping to
            // substring matching with no LLM at all.
            let resolution = match &result {
                // Both `auto_memorize` and `auto_retrieve` are off, so no store
                // was built and nothing extracts.
                None => MemoryExtractionResolution::Inactive,
                Some((_, Some(_))) => MemoryExtractionResolution::Llm {
                    target: extraction_target,
                },
                Some((_, None)) => match sidecar_command {
                    Some(command) => MemoryExtractionResolution::Sidecar { command },
                    None => MemoryExtractionResolution::DegradedToSubstring {
                        reason: format!(
                            "failed to build the {} driver for extraction model {}: {}",
                            extraction_target.provider,
                            extraction_target.model,
                            extraction_driver_error
                                .as_deref()
                                .unwrap_or("no extraction LLM driver was built"),
                        ),
                        target: extraction_target,
                    },
                },
            };
            let _ = kernel.memory.extraction_resolution.set(resolution);

            if let Some((store, extractor)) = result {
                let _ = kernel.memory.proactive_memory.set(store);
                if let Some(ex) = extractor {
                    let _ = kernel.memory.proactive_memory_extractor.set(ex);
                }
            }
        } else {
            // Record the inactive outcome too, so a reporting surface can tell
            // "extraction is switched off" apart from "boot never got here" and
            // never has to fall back to guessing from config.
            let _ = kernel
                .memory
                .extraction_resolution
                .set(MemoryExtractionResolution::Inactive);
        }

        // Initialize prompt store
        let _ = kernel.memory.prompt_store.set(prompt_store);

        // Pre-load persisted hand instance configs so the per-agent drift
        // detection below can re-render the `## User Configuration` settings
        // tail after overwriting the DB manifest with the bare disk TOML.
        // Without this, every restart strips configured settings from the
        // system prompt of any hand-spawned agent until somebody manually
        // re-runs `hand activate` (issue: settings drift on restart).
        //
        // Hand instances themselves aren't restored into `hand_registry` yet
        // — that happens later in `start_background_agents` via
        // `activate_hand_with_id`. Reading `hand_state.json` directly is the
        // cheapest way to recover the user-chosen config at this point in
        // boot.
        let persisted_hand_configs: std::collections::HashMap<
            String,
            std::collections::HashMap<String, serde_json::Value>,
        > = {
            let state_path = cfg.home_dir.join("data").join("hand_state.json");
            librefang_hands::registry::HandRegistry::load_state_detailed(&state_path)
                .entries
                .into_iter()
                .map(|e| (e.hand_id, e.config))
                .collect()
        };

        // Propagate the global default burst ratio to the scheduler so
        // agents without a per-agent override use the config value instead
        // of the compiled fallback (fixes #8115).
        kernel
            .agents
            .scheduler
            .set_default_burst_ratio(kernel.current_budget().default_burst_ratio);

        // Restore persisted agents from SQLite
        match kernel.memory.substrate.load_all_agents() {
            Ok(agents) => {
                let count = agents.len();
                for entry in agents {
                    if entry.is_hand {
                        continue;
                    }
                    let agent_id = entry.id;
                    let name = entry.name.clone();

                    // Check if TOML on disk is newer/different — if so, update from file
                    let mut entry = entry;
                    let fallback_toml_path = {
                        // UUID fallback, mirroring `resolve_workspace_dir` — see
                        // the note in `persist_manifest_to_disk`. The literal
                        // "agent" (#6442) collapsed every all-non-ASCII name to
                        // one shared `<workspaces>/agent/agent.toml`, so boot
                        // re-sync could never find the real per-agent directory
                        // and two such agents overwrote each other.
                        let safe_name = safe_path_component(&name, &agent_id.to_string());
                        cfg.effective_agent_workspaces_dir()
                            .join(safe_name)
                            .join("agent.toml")
                    };
                    // Prefer stored source path when it still exists; otherwise
                    // fall back to the canonical workspaces/agents/<name>/ location.
                    // This self-heals entries whose source_toml_path was recorded
                    // under the legacy `<home>/agents/<name>/` layout and later
                    // relocated by `migrate_legacy_agent_dirs`.
                    let (toml_path, source_path_changed) = match entry.source_toml_path.clone() {
                        Some(p) if p.exists() => (p, false),
                        Some(_) => {
                            // Stored path no longer exists — repoint at the
                            // canonical location if the fallback resolves.
                            let repoint = fallback_toml_path.exists();
                            (fallback_toml_path, repoint)
                        }
                        None => (fallback_toml_path, false),
                    };
                    if source_path_changed {
                        entry.source_toml_path = Some(toml_path.clone());
                        if let Err(e) = kernel.memory.substrate.save_agent(&entry) {
                            warn!(
                                agent = %name,
                                "Failed to persist source_toml_path repoint: {e}"
                            );
                        } else {
                            info!(
                                agent = %name,
                                path = %toml_path.display(),
                                "Repointed stale source_toml_path to workspaces/agents/"
                            );
                        }
                    }
                    if toml_path.exists() {
                        match std::fs::read_to_string(&toml_path) {
                            Ok(toml_str) => {
                                // Try the hand-extraction path FIRST, then fall back
                                // to parsing as a flat AgentManifest.
                                //
                                // Order matters: AgentManifest deserialization is lenient
                                // and will silently accept a hand.toml as a "partial"
                                // AgentManifest, picking up top-level `name`/`description`
                                // and defaulting `model.system_prompt` to the
                                // ModelConfig::default() stub ("You are a helpful AI agent.")
                                // because the real prompt is nested under `[agents.<role>.model]`
                                // and never reached. The hand-extraction path correctly walks
                                // the nested structure; HandDefinition deserialization requires
                                // top-level `id` + `category` so it cleanly returns None for
                                // standalone agent.toml files.
                                let parsed = extract_manifest_from_hand_toml(&toml_str, &name)
                                    .or_else(|| {
                                        toml::from_str::<librefang_types::agent::AgentManifest>(
                                            &toml_str,
                                        )
                                        .ok()
                                    });
                                match parsed {
                                    Some(mut disk_manifest) => {
                                        // Compare manifests on a projection that strips
                                        // every known runtime-rendered prompt tail
                                        // (## User Configuration, ## Reference Knowledge,
                                        // ## Your Team) before serialization. The disk
                                        // TOML never carries any of these (they are
                                        // re-rendered at activation/drift time), so a
                                        // raw diff would always trigger on
                                        // hand-with-rendered-tail agents and clobber the
                                        // DB blob with the bare TOML on every restart.
                                        // Comparing on the projection means drift only
                                        // fires when the *source* TOML genuinely
                                        // diverged from the DB form.
                                        let changed =
                                            serde_json::to_value(manifest_for_diff(&disk_manifest))
                                                .ok()
                                                != serde_json::to_value(manifest_for_diff(
                                                    &entry.manifest,
                                                ))
                                                .ok();
                                        if changed {
                                            info!(
                                                agent = %name,
                                                path = %toml_path.display(),
                                                "Agent TOML on disk differs from DB, updating"
                                            );
                                            // Preserve runtime-only fields that TOML files don't carry
                                            if disk_manifest.workspace.is_none() {
                                                disk_manifest.workspace =
                                                    entry.manifest.workspace.clone();
                                            }
                                            if disk_manifest.tags.is_empty() {
                                                disk_manifest.tags = entry.manifest.tags.clone();
                                            }
                                            // Always preserve the canonical name. For hand-derived
                                            // agents the DB name is "{hand_id}:{manifest.name}"
                                            // (stamped at hand activation — grep for
                                            // `format!("{hand_id}:{}", manifest.name)`) while the
                                            // TOML only carries the bare "{manifest.name}". Letting
                                            // the disk version overwrite the canonical name here
                                            // would break `find_by_name` lookups, channel routing,
                                            // and peer discovery — all of which key on the colon
                                            // form. Mirrors the runtime hot-reload path lower in
                                            // this file.
                                            disk_manifest.name = entry.manifest.name.clone();
                                            entry.manifest = disk_manifest;

                                            // Re-render the `## User Configuration` tail that the
                                            // bare disk TOML never carries. Without this, a hand
                                            // with `[[settings]]` silently loses its configured
                                            // values from the system prompt on every restart, and
                                            // the agent improvises (or fails) until somebody
                                            // re-activates the hand by hand. Mirrors the activation
                                            // path in `activate_hand_with_id`.
                                            // The AgentEntry.tags field is not persisted to SQLite
                                            // (see librefang-memory/src/structured.rs::load_agent
                                            // which always returns tags = vec![]); the actual
                                            // hand membership tag lives on manifest.tags. Read
                                            // there to identify the owning hand. We use the DB
                                            // (entry.manifest before the swap to disk_manifest)
                                            // because the disk TOML manifest typically doesn't
                                            // carry the runtime-stamped `hand:<id>` tag either.
                                            if let Some(hand_id) = entry
                                                .manifest
                                                .tags
                                                .iter()
                                                .find_map(|t| t.strip_prefix("hand:"))
                                                .map(|s| s.to_string())
                                            {
                                                if let Some(def) = kernel
                                                    .skills
                                                    .hand_registry
                                                    .get_definition(&hand_id)
                                                {
                                                    // Re-render the whole prompt through the canonical helper — the same one activation and the settings-save path use, so the three cannot disagree about content or ordering.
                                                    // The bare disk TOML carries none of the rendered tails, so without this the agent silently loses its configured values, skill discoverability and peer awareness on every restart.
                                                    //
                                                    // The env passthrough allowlist is re-derived from the same (definition, config) pair.
                                                    // Discarding it here meant hand-injected env passthrough silently disappeared on every restart until a manual re-activation (#5137); deriving it from the settings alone dropped every `[[requires]]`-declared name, which is the same disappearance one layer down.
                                                    //
                                                    // Recover the agent's role from the `hand_role:<role>` tag stamped at activation.
                                                    // Skip when the tag is missing — the agent isn't hand-derived in a way we recognise, and the activation path will re-stamp the tags on the next `hand activate`.
                                                    let role_opt = entry
                                                        .manifest
                                                        .tags
                                                        .iter()
                                                        .find_map(|t| t.strip_prefix("hand_role:"))
                                                        .map(|s| s.to_string());
                                                    if let Some(role) = role_opt {
                                                        let empty =
                                                            std::collections::HashMap::new();
                                                        let cfg_for_settings =
                                                            persisted_hand_configs
                                                                .get(&hand_id)
                                                                .unwrap_or(&empty);
                                                        let allowed_env =
                                                            rerender_hand_prompt_tails(
                                                                &mut entry.manifest,
                                                                &role,
                                                                &def,
                                                                cfg_for_settings,
                                                            );
                                                        set_hand_allowed_env(
                                                            &mut entry.manifest,
                                                            &allowed_env,
                                                        );
                                                    } else {
                                                        // Hand membership is known (we're inside the `hand:<id>` branch) but the role tag wasn't stamped — this agent will boot without its rendered tails until somebody re-runs `hand activate`.
                                                        // Log so the silent degradation is at least greppable.
                                                        debug!(
                                                            agent = %name,
                                                            hand = %hand_id,
                                                            "hand_role:<role> tag missing on \
                                                             hand-derived agent; skipping prompt \
                                                             tail re-render until next hand activate"
                                                        );
                                                    }
                                                }
                                            }

                                            // Persist the update back to DB
                                            if let Err(e) =
                                                kernel.memory.substrate.save_agent(&entry)
                                            {
                                                warn!(
                                                    agent = %name,
                                                    "Failed to persist TOML update: {e}"
                                                );
                                            }

                                            // Re-materialize named workspaces and rewrite TOOLS.md
                                            // so a HAND.toml gaining `[agents.<role>.workspaces]`
                                            // (or any other manifest change that affects what's
                                            // injected into TOOLS.md) takes effect on `restart`
                                            // without forcing a hand deactivate/reactivate cycle —
                                            // which would destroy triggers, cron jobs, and runtime
                                            // sessions. Both helpers are idempotent: the dir is
                                            // create_dir_all'd, TOOLS.md is force-rewritten with
                                            // truncate, and user-editable identity files use
                                            // create_new so manual edits are preserved.
                                            //
                                            // Skip when workspace is None — a manifest without a
                                            // resolved workspace path has never been spawned, so
                                            // the normal spawn flow at register_agent() will run
                                            // these helpers when activation eventually happens.
                                            if let Some(ref ws_dir) = entry.manifest.workspace {
                                                let resolved_workspaces = ensure_named_workspaces(
                                                    &cfg.effective_workspaces_dir(),
                                                    &entry.manifest.workspaces,
                                                    &cfg.allowed_mount_roots,
                                                );
                                                if entry.manifest.generate_identity_files {
                                                    generate_identity_files(
                                                        ws_dir,
                                                        &entry.manifest,
                                                        &resolved_workspaces,
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    None => {
                                        warn!(
                                            agent = %name,
                                            path = %toml_path.display(),
                                            "Cannot parse TOML on disk as agent manifest, using DB version"
                                        );
                                    }
                                }
                            }
                            Err(e) => {
                                warn!(
                                    agent = %name,
                                    "Failed to read agent TOML: {e}"
                                );
                            }
                        }
                    }

                    // Re-grant capabilities
                    let caps = manifest_to_capabilities(&entry.manifest);
                    kernel.agents.capabilities.grant(agent_id, caps);

                    // Re-register with scheduler
                    kernel
                        .agents
                        .scheduler
                        .register(agent_id, entry.manifest.resources.clone());

                    // Re-register in the in-memory registry
                    let mut restored_entry = entry;
                    restored_entry.last_active = chrono::Utc::now();

                    // Check enabled flag — also do a direct TOML read as fallback
                    let mut is_enabled = restored_entry.manifest.enabled;
                    if is_enabled {
                        // Double-check: read directly from workspaces/{agents,hands}/
                        // TOML in case DB is stale. Use proper TOML parsing instead
                        // of string matching to handle all valid whitespace variants
                        // and avoid false positives from comments.
                        let candidates = [
                            cfg.effective_agent_workspaces_dir()
                                .join(&name)
                                .join("agent.toml"),
                            cfg.effective_hands_workspaces_dir()
                                .join(&name)
                                .join("agent.toml"),
                        ];
                        for check_path in &candidates {
                            if check_path.exists() {
                                if let Ok(content) = std::fs::read_to_string(check_path) {
                                    if toml_enabled_false(&content) {
                                        is_enabled = false;
                                        restored_entry.manifest.enabled = false;
                                    }
                                }
                                break;
                            }
                        }
                    }
                    // Reconciliation (#3665): if the persisted state is
                    // `Running` but no in-memory process actually exists
                    // (the registry was wiped by `shutdown()` or a crash),
                    // a previous shutdown failed to persist `Suspended`.
                    // Emit a warning so unclean shutdowns are visible in
                    // logs rather than silently re-spawning into a state
                    // that looks identical to a clean boot.
                    if matches!(
                        restored_entry.state,
                        AgentState::Running | AgentState::Crashed
                    ) {
                        warn!(
                            agent = %name,
                            id = %agent_id,
                            prev_state = ?restored_entry.state,
                            "Agent restored from non-clean state — last shutdown likely \
                             crashed before persisting Suspended. Reconciling state on boot."
                        );
                    }
                    if is_enabled {
                        restored_entry.state = AgentState::Running;
                    } else {
                        restored_entry.state = AgentState::Suspended;
                        info!(agent = %name, "Agent disabled in config — starting as Suspended");
                    }

                    // Inherit kernel exec_policy for agents that lack one.
                    // Promote to Full when shell_exec is declared in capabilities.
                    if restored_entry.manifest.exec_policy.is_none() {
                        if restored_entry
                            .manifest
                            .capabilities
                            .tools
                            .iter()
                            .any(|t| t == "shell_exec" || t == "*")
                        {
                            restored_entry.manifest.exec_policy =
                                Some(librefang_types::config::ExecPolicy {
                                    mode: librefang_types::config::ExecSecurityMode::Full,
                                    ..cfg.exec_policy.clone()
                                });
                        } else {
                            restored_entry.manifest.exec_policy = Some(cfg.exec_policy.clone());
                        }
                    }

                    // Apply global budget defaults to restored agents
                    apply_budget_defaults(
                        &kernel.current_budget(),
                        &mut restored_entry.manifest.resources,
                    );

                    // Preserve the default sentinel for agents that inherit the global model.
                    // Older versions stored a concrete resolved value in SQLite even when the source TOML declared `default/default`.
                    {
                        let is_default_provider = restored_entry.manifest.model.provider.is_empty()
                            || restored_entry.manifest.model.provider == "default";
                        let is_default_model = restored_entry.manifest.model.model.is_empty()
                            || restored_entry.manifest.model.model == "default";
                        // Older boots resolved the auto-spawned assistant's default OpenRouter free model into a concrete SQLite row.
                        // Treat that row as a default sentinel again when it still uses the catalog's standard OpenRouter credential and no local catalog entry exists for that model.
                        let uses_legacy_openrouter_key =
                            restored_entry.manifest.model.api_key_env.as_deref()
                                == Some("OPENROUTER_API_KEY")
                                || (!cfg.default_model.api_key_env.is_empty()
                                    && restored_entry.manifest.model.api_key_env.as_deref()
                                        == Some(cfg.default_model.api_key_env.as_str()));
                        let openrouter_model_missing = {
                            let catalog = kernel.llm.model_catalog.load();
                            catalog
                                .find_model_for_provider(
                                    "openrouter",
                                    &restored_entry.manifest.model.model,
                                )
                                .is_none()
                        };
                        let is_legacy_auto_spawned_assistant = name == "assistant"
                            && restored_entry.source_toml_path.is_none()
                            && restored_entry.manifest.model.provider == "openrouter"
                            && uses_legacy_openrouter_key
                            && openrouter_model_missing
                            && librefang_runtime::model_catalog::is_free_openrouter_model(
                                &restored_entry.manifest.model.model,
                            );
                        // The source manifest is authoritative for legacy rows whose SQLite copy contains a previously resolved concrete model.
                        let toml_says_default = restored_entry.source_toml_path.is_some()
                            && restored_entry.manifest.model.api_key_env.is_none()
                            && toml_path.exists()
                            && std::fs::read_to_string(&toml_path)
                                .ok()
                                .and_then(|s| {
                                    toml::from_str::<librefang_types::agent::AgentManifest>(&s).ok()
                                })
                                .map(|m| {
                                    (m.model.provider.is_empty() || m.model.provider == "default")
                                        && (m.model.model.is_empty() || m.model.model == "default")
                                })
                                .unwrap_or(false);

                        // True when the row is already on the sentinel, so the two assignments
                        // below restate what is there and no endpoint moves.
                        let already_on_sentinel = is_default_provider && is_default_model;

                        if already_on_sentinel
                            || toml_says_default
                            || is_legacy_auto_spawned_assistant
                        {
                            restored_entry.manifest.model.provider = "default".to_string();
                            restored_entry.manifest.model.model = "default".to_string();
                            // Same repointing as the model picker and the router, so the same
                            // field list: this restated only the credentials, which left the
                            // pinned model's context window and output cap attached to whatever
                            // `default` resolves to (#7781 review).
                            //
                            // Gated on an actual repoint, like both sibling sites
                            // (`agent_execution.rs` on the no-change case, `ephemeral_spawn.rs`
                            // on `provider_changed || model_changed`). An agent already on the
                            // sentinel has not moved endpoints, and this branch runs on every
                            // boot: clearing there would wipe an operator's hand-set
                            // `context_window`, `max_output_tokens` and `[model.extra_params]`
                            // on each daemon restart, then persist the loss at the next
                            // `save_agent`.
                            if !already_on_sentinel {
                                crate::registry::clear_stale_provider_overrides(
                                    &mut restored_entry.manifest.model,
                                );
                            }
                        }
                    }

                    // SECURITY (#3533): skip any restored agent whose
                    // on-disk `module` path escapes the LibreFang home
                    // dir. Logging the rejection is enough — refusing to
                    // boot the whole daemon for one bad manifest would
                    // turn a CVE into a DoS, and the agent stays out of
                    // the registry so no codepath can invoke it.
                    if let Err(e) = validate_manifest_module_path(&restored_entry.manifest, &name) {
                        tracing::error!(
                            agent = %name,
                            error = %e,
                            "Refusing to restore agent with invalid module path; \
                             check agent.toml for absolute paths or '..' traversal"
                        );
                        continue;
                    }

                    // #6732: this boot-time restore path inserts straight into the registry and never goes through `validate_spawnable`, so it is a fourth manifest-accepting path alongside spawn, hand-role activation, hot-reload and `update_manifest`.
                    // Without this call, every daemon restart would silently skip the diagnostic for every already-existing agent — the most common case in practice.
                    // Report-only, same as the other three call sites.
                    warn_invalid_group_trigger_patterns(&restored_entry.manifest, &name);

                    if let Err(e) = kernel.agents.registry.register(restored_entry) {
                        tracing::warn!(agent = %name, "Failed to restore agent: {e}");
                    } else {
                        tracing::debug!(agent = %name, id = %agent_id, "Restored agent");
                    }
                }
                if count > 0 {
                    info!("Restored {count} agent(s) from persistent storage");
                }
            }
            Err(e) => {
                tracing::warn!("Failed to load persisted agents: {e}");
            }
        }

        // Reconcile declarative `[[triggers]]` from each restored agent's
        // manifest against the runtime trigger store loaded earlier from
        // `trigger_jobs.json` (#5014).
        //
        // Runs once after the full registry is populated so that
        // `target_agent` lookups by name see every restored agent. The
        // reconcile is idempotent — restarting a daemon with unchanged
        // manifests is a no-op (no writes to the persist file, no log
        // spam beyond a single "registered/updated" line per drift).
        {
            let snapshot: Vec<(AgentId, librefang_types::agent::AgentManifest)> = kernel
                .agents
                .registry
                .list()
                .into_iter()
                .map(|e| (e.id, e.manifest.clone()))
                .collect();
            let mut any_change = false;
            for (agent_id, manifest) in snapshot {
                if manifest.triggers.is_empty()
                    && matches!(
                        manifest.reconcile_orphans,
                        librefang_types::agent::OrphanPolicy::Keep
                    )
                {
                    continue;
                }
                let report = kernel.workflows.triggers.reconcile_manifest_triggers(
                    agent_id,
                    &manifest.triggers,
                    manifest.reconcile_orphans,
                    |target_name| {
                        kernel
                            .agents
                            .registry
                            .find_by_name(target_name)
                            .map(|e| e.id)
                    },
                );
                if report.mutated() {
                    any_change = true;
                    info!(
                        agent_id = %agent_id,
                        created = report.created,
                        updated = report.updated,
                        deleted = report.deleted,
                        skipped = report.skipped,
                        orphans_kept = report.orphans_kept,
                        "Reconciled manifest triggers on boot"
                    );
                }
            }
            if any_change {
                if let Err(e) = kernel.workflows.triggers.persist() {
                    tracing::warn!("Failed to persist trigger reconcile on boot: {e}");
                }
            }
        }

        // One-time webui → canonical session migration.
        //
        // Before the unify fix, the dashboard WS wrote to
        // `SessionId::for_channel(agent, "webui")` while GET /session and the
        // sessions management endpoints read `entry.session_id`. Any agent
        // with recent dashboard chat therefore has two sessions: the stale
        // canonical and the active webui one. Adopt the webui session as the
        // canonical pointer when it has strictly more messages, so existing
        // conversations show up after the fix.
        //
        // Idempotent: once `entry.session_id` matches the webui session id
        // (or canonical overtakes it), this is a no-op on subsequent boots.
        {
            let registry_snapshot: Vec<(AgentId, SessionId)> = kernel
                .agents
                .registry
                .list()
                .iter()
                .map(|e| (e.id, e.session_id))
                .collect();
            for (agent_id, canonical_session_id) in registry_snapshot {
                let webui_session_id = SessionId::for_channel(agent_id, "webui");
                if webui_session_id == canonical_session_id {
                    continue;
                }
                let webui_msgs = match kernel.memory.substrate.get_session(webui_session_id) {
                    Ok(Some(s)) => s.messages.len(),
                    _ => continue,
                };
                if webui_msgs == 0 {
                    continue;
                }
                // Inspect canonical: if the user has deliberately labeled it
                // (via create_agent_session / switch_agent_session from the
                // sessions UI), treat that as an explicit choice and don't
                // override it — they can still find the orphaned webui session
                // in `list_agent_sessions` and switch manually if desired.
                let canonical_session = kernel
                    .memory
                    .substrate
                    .get_session(canonical_session_id)
                    .ok()
                    .flatten();
                if canonical_session
                    .as_ref()
                    .and_then(|s| s.label.as_ref())
                    .is_some()
                {
                    info!(
                        agent_id = %agent_id,
                        webui_messages = webui_msgs,
                        "Skipping webui adoption — canonical session is labeled (user-managed)"
                    );
                    continue;
                }
                let canonical_msgs = canonical_session.map(|s| s.messages.len()).unwrap_or(0);
                if webui_msgs <= canonical_msgs {
                    continue;
                }
                if let Err(e) = kernel
                    .agents
                    .registry
                    .update_session_id(agent_id, webui_session_id)
                {
                    warn!(agent_id = %agent_id, "Failed to adopt webui session: {e}");
                    continue;
                }
                if let Some(entry) = kernel.agents.registry.get(agent_id) {
                    if let Err(e) = kernel.memory.substrate.save_agent(&entry) {
                        warn!(agent_id = %agent_id, "Failed to persist webui adoption: {e}");
                    }
                }
                info!(
                    agent_id = %agent_id,
                    webui_messages = webui_msgs,
                    canonical_messages = canonical_msgs,
                    "Adopted webui channel session as canonical (one-time migration)"
                );
            }
        }

        // Canonical-pointer recovery: on every boot, for each agent whose
        // canonical pointer is either absent from the sessions table or
        // lags behind a more-recently-updated unlabeled session, advance
        // the pointer to the most-recently-updated unlabeled session.
        //
        // Motivation (#5198): when the daemon restarts after a WS-driven
        // conversation, the canonical pointer (entry.session_id) stays
        // correct for clean shutdowns, but may trail for crash or process-
        // kill scenarios where in-memory writes were not flushed.  The
        // post-message sessions table update (save_session_async) IS
        // durable because it runs inside the spawned loop task, but
        // update_session_id / save_agent are not called on the streaming
        // path when effective_session_id already equals entry.session_id.
        // The query here uses updated_at (the write timestamp in the
        // sessions table) as the tiebreaker so we always advance to the
        // session that received the most-recent write, irrespective of
        // creation order.
        //
        // Safety conditions: we only advance, never retreat; we skip
        // labeled sessions (the user explicitly named / switched to them);
        // we skip the canonical if it's already labeled (same reason as
        // the webui migration block above).
        {
            let registry_snapshot: Vec<(AgentId, SessionId)> = kernel
                .agents
                .registry
                .list()
                .iter()
                .map(|e| (e.id, e.session_id))
                .collect();
            for (agent_id, canonical_session_id) in registry_snapshot {
                // Skip agents whose canonical is already labeled — user
                // explicitly manages those.
                let canonical_session = kernel
                    .memory
                    .substrate
                    .get_session(canonical_session_id)
                    .ok()
                    .flatten();
                if canonical_session
                    .as_ref()
                    .and_then(|s| s.label.as_ref())
                    .is_some()
                {
                    continue;
                }
                let canonical_msgs = canonical_session
                    .as_ref()
                    .map(|s| s.messages.len())
                    .unwrap_or(0);

                // Find the most-recently-updated session for this agent.
                let recent_ids = match kernel
                    .memory
                    .substrate
                    .list_agent_sessions_touched_since(agent_id, 0, 1, None)
                {
                    Ok(ids) => ids,
                    Err(e) => {
                        warn!(agent_id = %agent_id, "canonical recovery: failed to list sessions: {e}");
                        continue;
                    }
                };
                let most_recent_id = match recent_ids.into_iter().next() {
                    Some(id) => id,
                    None => continue,
                };
                let most_recent_sid = match most_recent_id.parse::<uuid::Uuid>() {
                    Ok(u) => SessionId(u),
                    Err(_) => continue,
                };
                if most_recent_sid == canonical_session_id {
                    continue;
                }
                // Only advance to sessions that are unlabeled.
                let candidate_session = match kernel
                    .memory
                    .substrate
                    .get_session(most_recent_sid)
                    .ok()
                    .flatten()
                {
                    Some(s) => s,
                    None => continue,
                };
                if candidate_session.label.is_some() {
                    continue;
                }
                let candidate_msgs = candidate_session.messages.len();
                if candidate_msgs <= canonical_msgs {
                    continue;
                }
                if let Err(e) = kernel
                    .agents
                    .registry
                    .update_session_id(agent_id, most_recent_sid)
                {
                    warn!(agent_id = %agent_id, "canonical recovery: failed to update pointer: {e}");
                    continue;
                }
                if let Some(entry) = kernel.agents.registry.get(agent_id) {
                    if let Err(e) = kernel.memory.substrate.save_agent(&entry) {
                        warn!(agent_id = %agent_id, "canonical recovery: failed to persist: {e}");
                    }
                }
                info!(
                    agent_id = %agent_id,
                    from_session = %canonical_session_id,
                    to_session = %most_recent_sid,
                    candidate_messages = candidate_msgs,
                    canonical_messages = canonical_msgs,
                    "Advanced canonical pointer to most-recently-active session"
                );
            }
        }

        // Reconcile the deployment-owned provisioning tree (#6695).
        //
        // Ordered after the registry restore so the plan can tell "this agent exists" from
        // "this agent must be created", and before the default-assistant fallback below so a
        // deployment that declares its own agents does not also get an `assistant` it never
        // asked for.
        kernel.apply_provisioning();

        // If no agents exist (fresh install), spawn a default assistant.
        if kernel.agents.registry.list().is_empty() {
            info!("No agents found — spawning default assistant");
            let manifest = router::load_template_manifest(&kernel.home_dir_boot, "assistant")
                .or_else(|_| {
                    // Fallback: minimal assistant for zero-network boot (init not yet run)
                    toml::from_str::<librefang_types::agent::AgentManifest>(
                        r#"
name = "assistant"
description = "General-purpose assistant"
module = "builtin:chat"
tags = ["general", "assistant"]
[model]
provider = "default"
model = "default"
max_tokens = 8192
temperature = 0.5
system_prompt = "You are a helpful assistant."
"#,
                    )
                    .map_err(|e| format!("fallback manifest parse error: {e}"))
                })
                .map_err(|e| {
                    LibreFangError::BootFailed(format!("failed to load assistant template: {e}"))
                })?;
            match kernel.spawn_agent(manifest) {
                Ok(id) => info!(id = %id, "Default assistant spawned"),
                Err(e) => warn!("Failed to spawn default assistant: {e}"),
            }
        }

        // Auto-register workflow definitions from ~/.librefang/workflows/
        {
            let workflows_dir = kernel.home_dir_boot.join("workflows");
            let loaded = tokio::task::block_in_place(|| {
                kernel.workflows.engine.load_from_dir_sync(&workflows_dir)
            });
            if loaded > 0 {
                info!(
                    "Auto-registered {loaded} workflow(s) from {}",
                    workflows_dir.display()
                );
            }
        }

        // Migrate legacy JSON workflow runs to SQLite (one-time, idempotent).
        {
            match tokio::task::block_in_place(|| kernel.workflows.engine.migrate_from_json()) {
                Ok(count) if count > 0 => {
                    info!("Migrated {count} workflow run(s) from JSON to SQLite");
                }
                Err(e) => {
                    warn!("Failed to migrate workflow runs from JSON to SQLite: {e}");
                }
                _ => {}
            }
        }

        // Load persisted workflow runs from SQLite into memory.
        {
            match tokio::task::block_in_place(|| kernel.workflows.engine.load_runs()) {
                Ok(count) if count > 0 => {
                    info!("Loaded {count} persisted workflow run(s)");
                }
                Err(e) => {
                    warn!("Failed to load persisted workflow runs: {e}");
                }
                _ => {}
            }

            // Recover any runs left in Running/Pending state by a prior crash.
            // `recover_stale_running_runs` is a synchronous DashMap walk — no
            // need for `block_in_place` (the runs map is no longer behind a
            // tokio RwLock as of #3969).
            let stale_timeout_mins = kernel.config.load().workflow_stale_timeout_minutes;
            if stale_timeout_mins > 0 {
                let stale_timeout = std::time::Duration::from_secs(stale_timeout_mins * 60);
                let recovered_run_ids = kernel
                    .workflows
                    .engine
                    .recover_stale_running_runs(stale_timeout);
                if !recovered_run_ids.is_empty() {
                    info!(
                        "Recovered {} stale workflow run(s) interrupted by daemon restart",
                        recovered_run_ids.len()
                    );
                    // (#5033 review fix.) For each demoted run, drain any
                    // async-task tracker entry that was still pointing at
                    // it and synthesize a `Failed` completion event so
                    // the originating agent does not wait forever for an
                    // event that will never fire. At fresh boot the
                    // registry is empty (it's in-memory, repopulated by
                    // live agents), so this is a no-op on a clean cold
                    // start; the hook exists to (a) cover the
                    // hypothetical future where the registry is
                    // persisted, and (b) cover any caller that re-runs
                    // the recovery sweep mid-runtime with live
                    // registrations present. Synchronous: builds the
                    // `Failed` events and pushes them into the kernel's
                    // injection senders without spawning an LLM turn —
                    // the wake-idle path is deliberately skipped because
                    // `self_handle` is not yet set at this point in boot.
                    kernel.synthesize_task_failures_for_recovered_runs(&recovered_run_ids);
                }
            }
        }

        // Recover goal runs left in Running phase by a prior crash or restart
        // (#5744 follow-up). Reuses `workflow_stale_timeout_minutes`: the
        // staleness semantic is identical (how long before an interrupted
        // in-flight run is demoted), so a second config knob would only add
        // operator surface for no behavioural gain. `recover_stale_runs` is a
        // synchronous SQLite read + write, matching the workflow sweep above.
        {
            let stale_timeout_mins = kernel.config.load().workflow_stale_timeout_minutes;
            if stale_timeout_mins > 0 {
                let stale_timeout = std::time::Duration::from_secs(stale_timeout_mins * 60);
                let recovered_goal_ids =
                    tokio::task::block_in_place(|| kernel.recover_stale_goal_runs(stale_timeout));
                if !recovered_goal_ids.is_empty() {
                    info!(
                        "Recovered {} stale goal run(s) interrupted by daemon restart",
                        recovered_goal_ids.len()
                    );
                }
            }
        }

        // Turn queue (migration 68): a turn that was being served when the
        // process died is demoted to `lost` (it cannot be finished or safely
        // repeated — the operator discards it), and any lane that still has
        // pending turns gets a runner, because the one that would have drained
        // it died with the queue's owner.
        {
            let store = librefang_memory::TurnQueueStore::new(kernel.memory.substrate.pool());
            match store.mark_lost_in_flight() {
                Ok(0) => {}
                Ok(count) => info!("Marked {count} interrupted queued turn(s) as lost"),
                Err(e) => tracing::warn!(error = %e, "could not recover the turn queue"),
            }
            match store.lanes_with_pending() {
                Ok(lanes) => {
                    for (agent, session) in lanes {
                        if let (Ok(agent_id), Ok(session_id)) = (
                            agent.parse::<librefang_types::agent::AgentId>(),
                            session.parse::<librefang_types::agent::SessionId>(),
                        ) {
                            kernel.nudge_turn_queue(agent_id, session_id);
                        }
                    }
                }
                Err(e) => tracing::warn!(error = %e, "could not list pending turn queues"),
            }
        }

        // Load workflow templates
        {
            let user_dir = kernel.home_dir_boot.join("workflows").join("templates");
            let loaded = kernel
                .workflows
                .template_registry
                .load_templates_from_dir(&user_dir);
            if loaded > 0 {
                info!("Loaded {loaded} workflow template(s)");
            }
        }

        // Validate routing configs against model catalog
        for entry in kernel.agents.registry.list() {
            if let Some(ref routing_config) = entry.manifest.routing {
                let router = ModelRouter::new(routing_config.clone());
                for warning in router.validate_models(&kernel.llm.model_catalog.load()) {
                    warn!(agent = %entry.name, "{warning}");
                }
            }
        }

        // Validate kernel-wide default_routing (issue #4466) so the init
        // wizard's Smart Router selection surfaces alias / unknown-model
        // warnings at boot, not silently at first dispatch.
        if let Some(ref routing_config) = kernel.config.load().default_routing {
            let router = ModelRouter::new(routing_config.clone());
            for warning in router.validate_models(&kernel.llm.model_catalog.load()) {
                warn!(target: "librefang_kernel::default_routing", "{warning}");
            }
        }

        info!("LibreFang kernel booted successfully");
        Ok(kernel)
    }
}

/// What the `LIBREFANG_API_KEY` env var asks `boot_with_config` to do.
#[derive(Debug, PartialEq, Eq)]
enum ApiKeyOverride {
    /// Env unset — leave `config.toml`'s `api_key` alone.
    Absent,
    /// Env set to a usable value — replace `config.toml`'s `api_key` with it.
    Use(String),
    /// Env set but empty or whitespace-only. Treated as `Absent` plus a
    /// warning, deliberately NOT as "clear the api_key": a Kubernetes Secret
    /// key that exists but holds nothing is indistinguishable from this, and
    /// clearing the key disarms bearer auth — which on a non-loopback bind
    /// means an open daemon. Keeping `config.toml`'s value also keeps the
    /// #3572 bind guard's inputs honest.
    IgnoredEmpty,
}

/// Pure decision for the `LIBREFANG_API_KEY` override — `None` means env
/// unset.
///
/// Separated from the env read for the same reason as
/// `validate_state_secret_value` below: it makes the accept/reject envelope
/// testable without mutating process-global env, which would force the suite
/// serial and is unsound once other threads exist (Rust 1.80+).
fn resolve_api_key_override(raw: Option<&str>) -> ApiKeyOverride {
    match raw {
        None => ApiKeyOverride::Absent,
        Some(value) if value.trim().is_empty() => ApiKeyOverride::IgnoredEmpty,
        Some(value) => ApiKeyOverride::Use(value.trim().to_string()),
    }
}

/// Pure validator for the `LIBREFANG_STATE_SECRET` shape — `None`
/// means env unset; otherwise the raw env value is checked for base64
/// decodability and a 32-byte payload.
///
/// Mirrors the `LIBREFANG_VAULT_KEY` contract enforced by
/// `librefang_extensions::vault::decode_master_key` — same length, same
/// encoding — so operators can use one `openssl rand -base64 32` for
/// both keys (different values, same shape).
///
/// Separated from the env-var read so it is exercised directly in
/// `state_secret_validation` tests without the global-env-mutation
/// race that would otherwise force the suite serial.
/// (audit: state-secret-default-random)
pub(crate) fn validate_state_secret_value(raw: Option<&str>) -> Result<(), String> {
    use base64::Engine as _;
    let value = raw.ok_or_else(|| "unset".to_string())?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value.trim())
        .map_err(|e| format!("not base64: {e}"))?;
    if bytes.len() != 32 {
        return Err(format!(
            "the wrong length (got {} bytes, expected 32)",
            bytes.len()
        ));
    }
    Ok(())
}

/// Env-reader wrapper used by `Kernel::open`. Always reads
/// `LIBREFANG_STATE_SECRET` at the moment of boot — re-reading per
/// boot (rather than at LazyLock init) lets a single test process
/// boot multiple kernels with different env-var states, which the
/// existing integration suites rely on.
fn validate_state_secret_env() -> Result<(), String> {
    validate_state_secret_value(std::env::var("LIBREFANG_STATE_SECRET").ok().as_deref())
}

/// Walk the config-declared provider env-var surface and return a flat
/// list of `(provider, env_var, source)` triples for boot-time
/// observability (audit: provider-api-keys-no-boot-validation).
///
/// Sources covered:
/// - `provider_api_keys`: explicit `provider → env_var` map.
/// - `credential_pools[].keys[].api_key_env`: multi-key rotation pools.
///
/// Empty `api_key_env` strings are skipped — those are the documented
/// "no env var; resolve through other sources" shape for local
/// providers, not a misconfig. The caller decides whether each
/// triple's env var is actually set in the process environment; this
/// function is intentionally env-free so the unit test below can pin
/// the enumeration shape without global env state.
fn collect_provider_env_var_declarations(
    config: &librefang_types::config::KernelConfig,
) -> Vec<(String, String, &'static str)> {
    let mut out = Vec::new();
    for (provider, env_var) in &config.provider_api_keys {
        if env_var.is_empty() {
            continue;
        }
        out.push((provider.clone(), env_var.clone(), "provider_api_keys"));
    }
    for pool in &config.credential_pools {
        for key in &pool.keys {
            if key.api_key_env.is_empty() {
                continue;
            }
            out.push((
                pool.provider.clone(),
                key.api_key_env.clone(),
                "credential_pools",
            ));
        }
    }
    out
}

#[cfg(test)]
mod provider_env_validation {
    //! Regression guards for the
    //! `provider-api-keys-no-boot-validation` audit item. The boot path
    //! enumerates declared provider env vars and warns when any is
    //! unset or empty. We pin the enumeration shape here; the
    //! env-reading branch is exercised indirectly through
    //! `boot_with_config` and intentionally not re-tested here
    //! (global-env mutation would force the whole suite serial).
    use super::collect_provider_env_var_declarations;
    use librefang_types::config::{
        CredentialPoolConfig, CredentialPoolKeyConfig, CredentialPoolStrategy, KernelConfig,
    };

    fn pool(provider: &str, envs: &[&str]) -> CredentialPoolConfig {
        CredentialPoolConfig {
            provider: provider.to_string(),
            strategy: CredentialPoolStrategy::default(),
            keys: envs
                .iter()
                .map(|e| CredentialPoolKeyConfig {
                    api_key_env: (*e).to_string(),
                    label: "test".to_string(),
                    priority: 0,
                })
                .collect(),
        }
    }

    #[test]
    fn empty_config_yields_no_declarations() {
        let cfg = KernelConfig::default();
        assert!(collect_provider_env_var_declarations(&cfg).is_empty());
    }

    #[test]
    fn provider_api_keys_entries_are_enumerated() {
        let mut cfg = KernelConfig::default();
        cfg.provider_api_keys
            .insert("openai".to_string(), "OPENAI_API_KEY".to_string());
        cfg.provider_api_keys
            .insert("nvidia".to_string(), "NVIDIA_API_KEY".to_string());
        let got = collect_provider_env_var_declarations(&cfg);
        // BTreeMap iteration is sorted by key → deterministic order.
        assert_eq!(
            got,
            vec![
                (
                    "nvidia".to_string(),
                    "NVIDIA_API_KEY".to_string(),
                    "provider_api_keys"
                ),
                (
                    "openai".to_string(),
                    "OPENAI_API_KEY".to_string(),
                    "provider_api_keys"
                ),
            ]
        );
    }

    #[test]
    fn empty_env_var_strings_are_skipped() {
        // `api_key_env = ""` is the documented "no env var; resolve
        // through other sources" shape for local providers (ollama,
        // lm-studio). Not a misconfig — must not warn.
        let mut cfg = KernelConfig::default();
        cfg.provider_api_keys
            .insert("ollama".to_string(), "".to_string());
        cfg.credential_pools
            .push(pool("openai", &["", "OPENAI_K1"]));
        let got = collect_provider_env_var_declarations(&cfg);
        assert_eq!(
            got,
            vec![(
                "openai".to_string(),
                "OPENAI_K1".to_string(),
                "credential_pools"
            )]
        );
    }

    #[test]
    fn credential_pool_keys_are_enumerated_per_key() {
        let mut cfg = KernelConfig::default();
        cfg.credential_pools.push(pool(
            "anthropic",
            &["ANTHROPIC_PRIMARY", "ANTHROPIC_BACKUP"],
        ));
        let got: Vec<_> = collect_provider_env_var_declarations(&cfg)
            .into_iter()
            .collect();
        assert_eq!(
            got,
            vec![
                (
                    "anthropic".to_string(),
                    "ANTHROPIC_PRIMARY".to_string(),
                    "credential_pools"
                ),
                (
                    "anthropic".to_string(),
                    "ANTHROPIC_BACKUP".to_string(),
                    "credential_pools"
                ),
            ]
        );
    }

    #[test]
    fn mixed_sources_are_both_enumerated_with_distinct_source_tags() {
        // Same provider declared in both surfaces — both must surface
        // independently so the operator can locate which line in
        // config.toml needs fixing.
        let mut cfg = KernelConfig::default();
        cfg.provider_api_keys
            .insert("openai".to_string(), "OPENAI_API_KEY".to_string());
        cfg.credential_pools
            .push(pool("openai", &["OPENAI_API_KEY_1"]));
        let got = collect_provider_env_var_declarations(&cfg);
        assert_eq!(
            got,
            vec![
                (
                    "openai".to_string(),
                    "OPENAI_API_KEY".to_string(),
                    "provider_api_keys"
                ),
                (
                    "openai".to_string(),
                    "OPENAI_API_KEY_1".to_string(),
                    "credential_pools"
                ),
            ]
        );
    }
}

/// Parse `[proactive_memory] extraction_model` into `(provider, model)` (#4871).
///
/// Three accepted forms, in priority order:
///
/// 1. `provider:model` — colon convention used by `[llm.auxiliary]` chains.
/// 2. `provider/model` — slash convention used by `aliases.toml` and the
///    `default_model` shape.
/// 3. Bare model name — falls through to the kernel's default driver.
///
/// The provider prefix is honoured **only when the LHS is a registered
/// provider** (per `is_known_provider`). This avoids misparsing OpenRouter-
/// style model ids like `google/gemini-2.5-flash` (which do contain a `/`
/// but where `google` is not a separate registered provider — the model id
/// belongs to the OpenRouter provider verbatim).
///
/// Returns `(default_provider, spec)` for bare model names so the caller
/// can route to the kernel's existing `default_driver` without further
/// branching.
fn resolve_extraction_model_target(
    spec: &str,
    default_provider: &str,
    is_known_provider: impl Fn(&str) -> bool,
) -> (String, String) {
    if let Some((provider, model)) = spec.split_once(':') {
        if !provider.is_empty() && !model.is_empty() && is_known_provider(provider) {
            return (provider.to_string(), model.to_string());
        }
    }
    if let Some((provider, model)) = spec.split_once('/') {
        if !provider.is_empty() && !model.is_empty() && is_known_provider(provider) {
            return (provider.to_string(), model.to_string());
        }
    }
    (default_provider.to_string(), spec.to_string())
}

/// Build a fresh LLM driver for an explicit `[proactive_memory]
/// extraction_model` provider that differs from the kernel's default
/// (#4871). Mirrors the api-key / base-url / proxy / timeout resolution
/// the boot path already performs for the primary driver. Returns the
/// `String` error from `drivers::create_driver` verbatim so the caller's
/// WARN log carries the upstream cause (missing key, unsupported provider).
fn build_extraction_driver(
    cfg: &KernelConfig,
    provider: &str,
    mcp_bridge_cfg: &librefang_llm_driver::McpBridgeConfig,
) -> Result<Arc<dyn librefang_runtime::llm_driver::LlmDriver>, String> {
    let api_key_env = cfg.resolve_api_key_env(provider);
    let api_key = if api_key_env.is_empty() {
        None
    } else {
        std::env::var(&api_key_env).ok().filter(|v| !v.is_empty())
    };
    let driver_config = DriverConfig {
        provider: provider.to_string(),
        api_key,
        base_url: cfg.provider_urls.get(provider).cloned(),
        vertex_ai: cfg.vertex_ai.clone(),
        azure_openai: cfg.azure_openai.clone(),
        skip_permissions: true,
        message_timeout_secs: cfg.default_model.message_timeout_secs,
        mcp_bridge: Some(mcp_bridge_cfg.clone()),
        proxy_url: cfg.provider_proxy_urls.get(provider).cloned(),
        request_timeout_secs: cfg.provider_request_timeout_secs.get(provider).copied(),
        emit_caller_trace_headers: cfg.telemetry.emit_caller_trace_headers,
        max_retries: cfg
            .provider_max_retries
            .get(provider)
            .copied()
            .unwrap_or_else(|| DriverConfig::default().max_retries),
    };
    drivers::create_driver(&driver_config).map_err(|e| e.to_string())
}

#[cfg(test)]
mod extraction_model_tests {
    use super::resolve_extraction_model_target;

    /// Stand-in for the catalog lookup that boot.rs uses in production.
    /// Returns a closure that owns the list of "registered" provider names.
    /// Owned-vec form sidesteps lifetime gymnastics on the impl-trait return.
    fn known_providers(names: &[&'static str]) -> impl Fn(&str) -> bool {
        let owned: Vec<&'static str> = names.to_vec();
        move |q: &str| owned.contains(&q)
    }

    #[test]
    fn bare_model_routes_to_default_provider() {
        let (p, m) = resolve_extraction_model_target(
            "claude-haiku-4-5",
            "ollama",
            known_providers(&["anthropic", "openai", "ollama"]),
        );
        assert_eq!(p, "ollama");
        assert_eq!(m, "claude-haiku-4-5");
    }

    #[test]
    fn colon_form_with_registered_provider_routes_to_named_provider() {
        let (p, m) = resolve_extraction_model_target(
            "anthropic:haiku",
            "ollama",
            known_providers(&["anthropic", "openai", "ollama"]),
        );
        assert_eq!(p, "anthropic");
        assert_eq!(m, "haiku");
    }

    #[test]
    fn slash_form_with_registered_provider_routes_to_named_provider() {
        // The shape called out by the #4871 issue body.
        let (p, m) = resolve_extraction_model_target(
            "anthropic/haiku",
            "ollama",
            known_providers(&["anthropic", "openai", "ollama"]),
        );
        assert_eq!(p, "anthropic");
        assert_eq!(m, "haiku");
    }

    #[test]
    fn slash_form_with_unknown_lhs_treats_whole_string_as_bare() {
        // OpenRouter model ids contain `/` but `google` is not a separate
        // provider — the whole string belongs to whatever the default
        // provider is (e.g. configured as `openrouter`).
        let (p, m) = resolve_extraction_model_target(
            "google/gemini-2.5-flash",
            "openrouter",
            known_providers(&["openrouter", "anthropic"]),
        );
        assert_eq!(p, "openrouter");
        assert_eq!(m, "google/gemini-2.5-flash");
    }

    #[test]
    fn nested_slash_form_keeps_first_segment_as_provider() {
        // openrouter/anthropic/claude-3-5-haiku → openrouter + anthropic/claude-3-5-haiku
        let (p, m) = resolve_extraction_model_target(
            "openrouter/anthropic/claude-3-5-haiku",
            "ollama",
            known_providers(&["openrouter", "anthropic"]),
        );
        assert_eq!(p, "openrouter");
        assert_eq!(m, "anthropic/claude-3-5-haiku");
    }

    #[test]
    fn colon_form_with_unknown_lhs_falls_through_to_bare() {
        // Some quirky model IDs contain `:` literally (e.g. `qwen3:4b` is
        // an ollama-tag suffix). When the LHS isn't a registered provider,
        // do not split — let the default driver handle it verbatim.
        let (p, m) = resolve_extraction_model_target(
            "qwen3:4b",
            "ollama",
            known_providers(&["anthropic", "openai", "ollama"]),
        );
        assert_eq!(p, "ollama");
        assert_eq!(m, "qwen3:4b");
    }

    #[test]
    fn empty_sides_fall_through_to_bare() {
        // ":foo", "foo:", "/foo", "foo/" — never a valid prefix split.
        for spec in [":foo", "foo:", "/foo", "foo/"] {
            let (p, m) = resolve_extraction_model_target(
                spec,
                "default-provider",
                known_providers(&["foo", "anthropic"]),
            );
            assert_eq!(
                p, "default-provider",
                "spec {spec:?} should fall through to default provider"
            );
            assert_eq!(m, spec, "spec {spec:?} should remain verbatim as model");
        }
    }

    #[test]
    fn colon_takes_priority_over_slash_when_both_present_and_lhs_registered() {
        // Edge case: "anthropic:weird/model" — colon wins because it's
        // tried first AND `anthropic` is registered.
        let (p, m) = resolve_extraction_model_target(
            "anthropic:weird/model",
            "ollama",
            known_providers(&["anthropic"]),
        );
        assert_eq!(p, "anthropic");
        assert_eq!(m, "weird/model");
    }
}

#[cfg(test)]
mod api_key_env_override {
    //! `LIBREFANG_API_KEY` is the only path by which a Kubernetes Secret can
    //! supply the API bearer token (#6635), because `config.toml` lives in the
    //! daemon's own writable data dir and is rewritten at boot. The pure
    //! resolver is pinned here so the security-relevant edge — an env var that
    //! exists but is empty — cannot regress into "clear the key".
    use super::{resolve_api_key_override, ApiKeyOverride};

    #[test]
    fn unset_env_leaves_config_alone() {
        assert_eq!(resolve_api_key_override(None), ApiKeyOverride::Absent);
    }

    #[test]
    fn a_real_value_overrides_config() {
        assert_eq!(
            resolve_api_key_override(Some("s3cret-token")),
            ApiKeyOverride::Use("s3cret-token".to_string())
        );
    }

    #[test]
    fn surrounding_whitespace_is_trimmed() {
        // A Secret created with `--from-file` carries the file's trailing
        // newline; a token with a stray \n would never match a bearer header.
        assert_eq!(
            resolve_api_key_override(Some("  s3cret-token\n")),
            ApiKeyOverride::Use("s3cret-token".to_string())
        );
    }

    #[test]
    fn empty_value_is_ignored_not_treated_as_clearing_the_key() {
        // The security-relevant case. An empty Secret value must not disarm
        // bearer authentication — on a non-loopback bind that is an open
        // daemon, and the #3572 boot guard would see a cleared api_key and
        // conclude no auth is configured.
        for empty in ["", " ", "\n", "\t  \n"] {
            assert_eq!(
                resolve_api_key_override(Some(empty)),
                ApiKeyOverride::IgnoredEmpty,
                "empty value {empty:?} must be ignored, never applied"
            );
        }
    }
}

#[cfg(test)]
mod state_secret_validation {
    //! Regression guards for the `state-secret-default-random` audit
    //! item. `Kernel::open` refuses to boot when
    //! `external_auth.enabled = true` but `LIBREFANG_STATE_SECRET` is
    //! missing or doesn't decode to exactly 32 bytes of base64 — same
    //! shape contract as `LIBREFANG_VAULT_KEY`. The pure
    //! `validate_state_secret_value` mirror of that check lets us pin
    //! the accept/reject envelope without touching global env state.
    use super::validate_state_secret_value;
    use base64::Engine as _;

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn unset_env_is_rejected_with_unset() {
        assert_eq!(validate_state_secret_value(None), Err("unset".to_string()));
    }

    #[test]
    fn well_shaped_32_byte_secret_is_accepted() {
        let key = b64(&[7u8; 32]);
        assert!(validate_state_secret_value(Some(&key)).is_ok());
    }

    #[test]
    fn well_shaped_secret_with_surrounding_whitespace_is_accepted() {
        // Trailing newlines / spaces are a common shell-injection
        // ergonomic (e.g. `export X=$(openssl rand ...)` keeping a
        // newline). `.trim()` in the validator handles it.
        let key = format!("\n  {}\n  ", b64(&[9u8; 32]));
        assert!(validate_state_secret_value(Some(&key)).is_ok());
    }

    #[test]
    fn non_base64_is_rejected_with_decode_error() {
        let err = validate_state_secret_value(Some("not!base64!?")).unwrap_err();
        assert!(
            err.starts_with("not base64:"),
            "expected 'not base64: …', got {err:?}",
        );
    }

    #[test]
    fn shorter_than_32_bytes_is_rejected_with_length_message() {
        let key = b64(&[1u8; 16]);
        let err = validate_state_secret_value(Some(&key)).unwrap_err();
        assert_eq!(err, "the wrong length (got 16 bytes, expected 32)");
    }

    #[test]
    fn longer_than_32_bytes_is_rejected_with_length_message() {
        let key = b64(&[1u8; 48]);
        let err = validate_state_secret_value(Some(&key)).unwrap_err();
        assert_eq!(err, "the wrong length (got 48 bytes, expected 32)");
    }

    #[test]
    fn empty_string_is_rejected_with_decode_error() {
        // An explicit empty value is different from "unset" — the env
        // var IS set, but to nothing. base64-decode of "" yields zero
        // bytes which fails the length check; either error class is
        // valid as long as boot is refused.
        let err = validate_state_secret_value(Some("")).unwrap_err();
        assert!(
            err.starts_with("the wrong length") || err.starts_with("not base64"),
            "expected length-or-decode rejection on empty string; got {err:?}",
        );
    }
}

#[cfg(test)]
mod everyapi_default_model_selection {
    use super::select_everyapi_default_model;
    use librefang_runtime::model_catalog::ModelCatalog;
    use librefang_types::model_catalog::{ModelCatalogEntry, ModelTier};

    fn catalog() -> ModelCatalog {
        let model = |id: &str, tier| ModelCatalogEntry {
            id: id.to_string(),
            display_name: id.to_string(),
            provider: "anthropic".to_string(),
            tier,
            context_window: 200_000,
            max_output_tokens: 16_384,
            ..ModelCatalogEntry::default()
        };
        ModelCatalog::from_entries(
            vec![
                model("claude-opus-5", ModelTier::Frontier),
                model("claude-sonnet-5", ModelTier::Smart),
            ],
            Vec::new(),
        )
    }

    #[test]
    fn selects_a_curated_model_the_account_can_reach() {
        let catalog = catalog();
        let available = vec!["claude-opus-5".to_string(), "claude-sonnet-5".to_string()];

        assert_eq!(
            select_everyapi_default_model(&catalog, &available).as_deref(),
            Some("claude-sonnet-5")
        );
    }

    #[test]
    fn selects_an_unknown_model_after_the_cli_proves_it_is_chat_capable() {
        let catalog = catalog();
        let available = vec!["future-chat-model".to_string()];

        assert_eq!(
            select_everyapi_default_model(&catalog, &available).as_deref(),
            Some("future-chat-model")
        );
    }
}

#[cfg(test)]
mod default_provider_file_resolution {
    //! Regression guards for boot-time endpoint resolution from provider files.
    //!
    //! A provider declared only in `$HOME/providers/<id>.toml` (as written by the
    //! dashboard / hand-authored) used to be ignored at boot: `base_url` came
    //! solely from `[default_model]` / `[provider_urls]`, so the driver init
    //! logged "has API key but no base_url configured" and fell back to
    //! auto-detect. The per-turn path already read the catalog; these tests pin
    //! the boot helper to the same precedence.
    use super::{provider_base_url_from_catalog, resolve_default_provider_endpoint};
    use librefang_runtime::model_catalog::ModelCatalog;
    use librefang_types::config::{AuthProfile, KernelConfig};
    use tempfile::TempDir;

    const FILE_BASE_URL: &str = "http://192.168.1.220:8080/v1";
    // Deliberately NOT `STRATA1_API_KEY`: the file's name must win over the `{PROVIDER}_API_KEY` convention, or these tests pass without reading the file.
    const FILE_API_KEY_ENV: &str = "STRATA1_LAN_KEY";

    /// Build a throwaway `$HOME` with `providers/strata1.toml`, mirroring the
    /// real report. `tempfile` honours `TMPDIR`, so the test never touches `/tmp`.
    fn fake_home_with_strata1() -> TempDir {
        let home = tempfile::tempdir().expect("create temp home");
        let providers = home.path().join("providers");
        std::fs::create_dir_all(&providers).expect("create providers dir");
        std::fs::write(
            providers.join("strata1.toml"),
            format!(
                r#"
[provider]
id = "strata1"
display_name = "Strata1"
api_key_env = "{FILE_API_KEY_ENV}"
base_url = "{FILE_BASE_URL}"
key_required = true
"#
            ),
        )
        .expect("write provider file");
        home
    }

    fn strata1_config(home: &std::path::Path) -> KernelConfig {
        let mut config = KernelConfig {
            home_dir: home.to_path_buf(),
            ..KernelConfig::default()
        };
        config.default_model.provider = "strata1".to_string();
        config.default_model.base_url = None;
        config.default_model.api_key_env = String::new();
        config.provider_urls.clear();
        config
    }

    #[test]
    fn resolves_base_url_and_api_key_env_from_provider_file() {
        let home = fake_home_with_strata1();
        let catalog = ModelCatalog::new(home.path());
        let config = strata1_config(home.path());

        let resolved = resolve_default_provider_endpoint(&config, &catalog);

        assert_eq!(resolved.base_url.as_deref(), Some(FILE_BASE_URL));
        assert_eq!(resolved.api_key_env, FILE_API_KEY_ENV);
    }

    #[test]
    fn explicit_default_model_base_url_wins_over_provider_file() {
        let home = fake_home_with_strata1();
        let catalog = ModelCatalog::new(home.path());
        let mut config = strata1_config(home.path());
        config.default_model.base_url = Some("http://explicit.invalid/v1".to_string());

        let resolved = resolve_default_provider_endpoint(&config, &catalog);

        assert_eq!(
            resolved.base_url.as_deref(),
            Some("http://explicit.invalid/v1")
        );
        // The env var still comes from the file — only the URL was overridden.
        assert_eq!(resolved.api_key_env, FILE_API_KEY_ENV);
    }

    #[test]
    fn provider_urls_entry_wins_over_provider_file() {
        let home = fake_home_with_strata1();
        let catalog = ModelCatalog::new(home.path());
        let mut config = strata1_config(home.path());
        config.provider_urls.insert(
            "strata1".to_string(),
            "http://provider-urls.invalid/v1".to_string(),
        );

        let resolved = resolve_default_provider_endpoint(&config, &catalog);

        assert_eq!(
            resolved.base_url.as_deref(),
            Some("http://provider-urls.invalid/v1")
        );
    }

    #[test]
    fn explicit_api_key_env_wins_over_provider_file() {
        let home = fake_home_with_strata1();
        let catalog = ModelCatalog::new(home.path());
        let mut config = strata1_config(home.path());
        config.default_model.api_key_env = "EXPLICIT_KEY".to_string();

        let resolved = resolve_default_provider_endpoint(&config, &catalog);

        assert_eq!(resolved.api_key_env, "EXPLICIT_KEY");
    }

    #[test]
    fn operator_provider_api_keys_mapping_wins_over_provider_file() {
        let home = fake_home_with_strata1();
        let catalog = ModelCatalog::new(home.path());
        let mut config = strata1_config(home.path());
        config
            .provider_api_keys
            .insert("strata1".to_string(), "OPERATOR_KEY_ENV".to_string());

        let resolved = resolve_default_provider_endpoint(&config, &catalog);

        assert_eq!(resolved.api_key_env, "OPERATOR_KEY_ENV");
    }

    #[test]
    fn operator_auth_profile_wins_over_provider_file() {
        let home = fake_home_with_strata1();
        let catalog = ModelCatalog::new(home.path());
        let mut config = strata1_config(home.path());
        config.auth_profiles.insert(
            "strata1".to_string(),
            vec![AuthProfile {
                name: "primary".to_string(),
                api_key_env: "OPERATOR_AUTH_PROFILE_ENV".to_string(),
                priority: 0,
            }],
        );

        let resolved = resolve_default_provider_endpoint(&config, &catalog);

        assert_eq!(resolved.api_key_env, "OPERATOR_AUTH_PROFILE_ENV");
    }

    #[test]
    fn unknown_provider_without_file_resolves_to_none() {
        let home = fake_home_with_strata1();
        let catalog = ModelCatalog::new(home.path());
        let mut config = strata1_config(home.path());
        config.default_model.provider = "not-in-any-file".to_string();

        let resolved = resolve_default_provider_endpoint(&config, &catalog);

        assert_eq!(resolved.base_url, None);
        assert_eq!(resolved.api_key_env, "NOT_IN_ANY_FILE_API_KEY");
        assert_eq!(
            provider_base_url_from_catalog(&catalog, "not-in-any-file"),
            None
        );
    }
}
