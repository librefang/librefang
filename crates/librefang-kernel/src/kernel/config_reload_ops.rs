//! Cluster pulled out of mod.rs in #4713 phase 3e/3.
//!
//! Hosts `reload_config` and its private companion `apply_hot_actions_inner`.
//! Together they implement the hot-reload pipeline: parse + validate the
//! on-disk `config.toml`, diff it against the live snapshot, run the
//! resulting `HotAction` list under the config-reload write lock, and
//! atomically swap the new config into place. Bundling the public entry
//! point with its only caller keeps the rolling-window invariants
//! (taint-rules first, then config; cache invalidations under the same
//! guard) reviewable in one file.
//!
//! Sibling submodule of `kernel::mod`, so it retains access to
//! `LibreFangKernel`'s private fields and inherent methods without any
//! visibility surgery.

use super::*;

impl LibreFangKernel {
    /// Reload configuration: read the config file, diff against current, and
    /// apply hot-reloadable actions. Returns the reload plan for API response.
    pub async fn reload_config(&self) -> Result<crate::config_reload::ReloadPlan, String> {
        let old_cfg = self.config.load();
        use crate::config_reload::{should_store_config, validate_config_for_reload};

        // Read and parse the on-disk config via the strict loader (#4664),
        // loading the document over the live config rather than over the
        // compiled defaults (#8459). Unlike `crate::config::load_config`,
        // `try_load_config_over` returns `Err` on every failure mode (TOML
        // syntax error, broken `include = [...]` chain, migration failure,
        // deserialize-shape mismatch) instead of silently falling back to
        // `KernelConfig::default()`. Without this, the diff-and-apply path
        // below would treat the defaults as the operator's intent and wipe
        // out their `default_model`, `provider_api_keys`, channels, etc.
        //
        // Surfacing `Err` here lets the watcher's
        // `Err(e) => tracing::warn!("Config hot-reload failed: {e}")` branch
        // fire and the `POST /api/config/reload` handler return 400, both
        // without touching the live config. (Phase 3e/3 of #4713 originally
        // re-introduced the pre-#4664 tolerant path during the mod.rs split;
        // this restores the strict loader.)
        let config_path = self.config_path_boot.clone();
        // The running config is the base, so a field the document does not state keeps its live
        // value instead of reverting to its compiled default.
        // `KernelConfig` is `#[serde(default)]` at the container level, and strictness stops at
        // parseability, so without this a document that parses and is *partial* — which is what the
        // API's own config writes produce when the file did not exist yet — resets everything it
        // does not mention: home, data directory, API key. See #8459.
        let mut new_config = crate::config::try_load_config_over(&config_path, Some(&old_cfg))
            .map_err(|e| format!("Config reload failed; live config unchanged: {e}"))?;

        // Clamp bounds on the new config before validating or applying.
        // Initial boot calls clamp_bounds() at kernel construction time,
        // so without this call the reload path would apply out-of-range
        // values (e.g. max_cron_jobs=0, timeouts=0) that the initial
        // startup path normally corrects.
        new_config.clamp_bounds();

        // Validate new config. Use the same `live config unchanged` wrapper
        // as the strict-loader path so every reload-rejection error carries
        // the operator-actionable pledge — both for log readability and so
        // the integration helper
        // `assert_reload_rejects_and_preserves_default_model` (api crate) can
        // assert reload-boundary semantics with one substring regardless of
        // which inner branch tripped.
        if let Err(errors) = validate_config_for_reload(&new_config) {
            return Err(format!(
                "Config reload failed; live config unchanged: validation: {}",
                errors.join("; ")
            ));
        }

        // Build the reload plan against the live capability set so changes
        // whose feasibility depends on optional reloaders get correctly
        // routed to `restart_required` when the reloader isn't installed
        // (e.g. embedded desktop boot doesn't wire the log reloader).
        let caps = crate::config_reload::ReloadCapabilities {
            log_reloader_installed: self.log_reloader.get().is_some(),
        };
        let mut plan =
            crate::config_reload::build_reload_plan_with_caps(&old_cfg, &new_config, caps);
        plan.log_summary();

        // Apply hot actions + store new config atomically under the same
        // write lock.  This prevents message handlers from seeing side effects
        // (cleared caches, updated overrides) while config_ref() still returns
        // the old config.
        //
        // Store the new config in Hot / Hybrid modes whenever the plan carries
        // a hot action or a `noop_changes` entry. Those "no-op" fields are read
        // live from `config.load()` on each message/request and rely on this
        // swap to take effect (e.g. `max_history_messages`,
        // `agent_max_iterations`, `compaction`, `prompt_caching`); gating the
        // swap on `hot_actions` alone made such edits silently no-op while the
        // reload response still reported success. `apply_hot_actions_inner`
        // iterates `plan.hot_actions`, so it is a harmless no-op when only
        // `noop_changes` are present.
        //
        // A plan whose ONLY change is restart-required is deliberately not
        // stored: swapping it in would leave every live reader of a
        // restart-required field on a value boot never wired (e.g.
        // `protected_write_paths` reads `data_dir` live) and would stop the
        // next reload from reporting `restart_required` for a change that has
        // not taken effect. In Off / Restart modes the user expects no runtime
        // change until a full restart either way.
        if should_store_config(old_cfg.reload.mode, &plan) {
            // Serialize MCP config replacement with every connection creator before taking the config write lock.
            // An in-flight connection may still publish `NeedsAuth`; waiting here ensures the hot action clears that result only after the old operation has finished, without holding `config_reload_lock` across the potentially long connection wait.
            //
            // The *write* side of the barrier: a list replacement has to wait for every dial in progress and hold new ones off, while the connect paths hold only a read guard so they do not serialise against each other (#8864).
            let _mcp_connection_op = if plan
                .hot_actions
                .contains(&crate::config_reload::HotAction::ReloadMcpServers)
            {
                Some(self.mcp.mcp_connect_barrier.write().await)
            } else {
                None
            };
            let _write_guard = self.config_reload_lock.write().await;
            self.apply_hot_actions_inner(&plan, &new_config).await;
            // Push the new `[[taint_rules]]` registry into the shared swap
            // BEFORE swapping `self.config`. Connected MCP servers read from
            // this swap on every scan; updating it now means the next tool
            // call inherits the new rules without restarting the server.
            // Order: taint_rules first, then config — that way no scanner
            // sees a window where `self.config.load().taint_rules` and the
            // `taint_rules_swap` snapshot disagree.
            //
            // The reload-plan diff (`build_reload_plan`) emits
            // `HotAction::ReloadTaintRules` whenever `[[taint_rules]]`
            // changes, so `should_store_config` reaches this branch on those
            // edits even when no other hot action fires.
            self.taint_rules_swap
                .store(std::sync::Arc::new(new_config.taint_rules.clone()));
            // Refresh the cached raw `config.toml` snapshot (#3722) so
            // skill config injection picks up `[skills.config.*]` edits
            // without needing the per-message hot path to re-read the
            // file. The strongly-typed `KernelConfig` does not preserve
            // this open-ended namespace, so we keep the raw value
            // separately.
            let refreshed_raw = load_raw_config_toml(&config_path);
            self.raw_config_toml
                .store(std::sync::Arc::new(refreshed_raw));
            // Re-validate `[external_auth.role_map]` target roles on every reload that actually changed them (#7744).
            // This edit carries no `HotAction` of its own — the OAuth layer reads `external_auth` live from the config swap — so without an explicit check here an operator who introduces a typo at reload time gets no signal at all, only SSO callers silently falling back to 401.
            if old_cfg.external_auth.role_map != new_config.external_auth.role_map {
                let typos = crate::auth::validate_oidc_role_map(&new_config.external_auth.role_map);
                if typos > 0 {
                    warn!(
                        "Hot-reload: external_auth.role_map has {typos} unrecognized \
                         LibreFang role string(s) — see WARN lines above"
                    );
                }
            }
            // Same for `[external_auth.group_map]` (#7746), and additionally when `[[groups]]` itself moved: deleting or renaming a group is the most likely way a previously valid map target becomes dangling, and that edit does not touch `group_map` at all.
            if old_cfg.external_auth.group_map != new_config.external_auth.group_map
                || old_cfg.groups != new_config.groups
            {
                let dangling = crate::auth::validate_oidc_group_map(
                    &new_config.external_auth.group_map,
                    &new_config.groups,
                );
                if dangling > 0 {
                    warn!(
                        "Hot-reload: external_auth.group_map has {dangling} target(s) that name \
                         no [[groups]] entry — see WARN lines above"
                    );
                }
            }
            let new_config_arc = std::sync::Arc::new(new_config);
            self.config.store(std::sync::Arc::clone(&new_config_arc));
            // Record on the plan that the swap happened, at the one line that performs it.
            // Callers outside the kernel publish state derived from the live config — the HTTP auth tables, the reload response's `hot_actions_applied` — and the alternative was for each of them to re-run `should_store_config` against a `reload.mode` it re-read at its own instant, which is both a second spelling of this decision and wrong under a concurrent reload.
            plan.config_stored = true;
            // Rebuild the auxiliary LLM client so `[llm.auxiliary]` edits
            // take effect on the next side-task call. ArcSwap atomically
            // replaces the live snapshot — concurrent callers that already
            // resolved a chain keep using their `Arc<dyn LlmDriver>` until
            // the call completes.
            //
            // Preserve the boot-time `ProviderExhaustionStore` handle
            // across reloads (#4807): the in-memory state — rate-limit
            // windows, operator-budget gate trips — must survive
            // `[llm.auxiliary]` edits, otherwise an aux config touch
            // would forget every active skip and start re-dispatching
            // calls to providers we know are out. Fetched from the
            // metering engine where boot stored it.
            let mut new_aux = librefang_runtime::aux_client::AuxClient::new(
                new_config_arc,
                Arc::clone(&self.llm.default_driver),
            )
            // Re-thread the current model-catalog snapshot so aux resolution
            // keeps reaching catalog-only custom providers after a reload
            // (matches boot-time wiring; #5755 parity for side tasks).
            .with_model_catalog(self.llm.model_catalog.load_full());
            if let Some(store) = self.metering.engine.exhaustion_store() {
                new_aux = new_aux.with_exhaustion_store(store);
            }
            self.llm.aux_client.store(std::sync::Arc::new(new_aux));
        }

        Ok(plan)
    }

    /// Apply hot-reload actions to the running kernel.
    ///
    /// **Caller must hold `config_reload_lock` write guard** so that the
    /// config swap and side effects are atomic with respect to message handlers.
    pub(super) async fn apply_hot_actions_inner(
        &self,
        plan: &crate::config_reload::ReloadPlan,
        new_config: &librefang_types::config::KernelConfig,
    ) {
        use crate::config_reload::HotAction;

        for action in &plan.hot_actions {
            match action {
                HotAction::UpdateApprovalPolicy => {
                    info!("Hot-reload: updating approval policy");
                    self.governance
                        .approval_manager
                        .update_policy(new_config.approval.clone());
                }
                HotAction::UpdateCronConfig => {
                    info!(
                        "Hot-reload: updating cron config (max_jobs={})",
                        new_config.max_cron_jobs
                    );
                    self.workflows
                        .cron_scheduler
                        .set_max_total_jobs(new_config.max_cron_jobs);
                }
                HotAction::ReloadProviderUrls => {
                    info!("Hot-reload: applying provider URL overrides");
                    // Invalidate cached LLM drivers — URLs/keys may have changed.
                    self.llm.driver_cache.clear();
                    // Pre-compute everything outside the RCU closure: the closure
                    // may re-run on CAS retry, so all logging + region resolution
                    // happens here exactly once. Region resolution reads a
                    // snapshot — under contention the inputs are still consistent
                    // because they only depend on `new_config` + provider list.
                    let regions = new_config.provider_regions.clone();
                    let provider_urls = new_config.provider_urls.clone();
                    let proxy_urls = new_config.provider_proxy_urls.clone();
                    let region_urls: std::collections::BTreeMap<String, String> =
                        if regions.is_empty() {
                            std::collections::BTreeMap::new()
                        } else {
                            let snapshot = self.llm.model_catalog.load();
                            let urls = snapshot.resolve_region_urls(&regions);
                            if !urls.is_empty() {
                                info!(
                                    "Hot-reload: applied {} provider region URL override(s)",
                                    urls.len()
                                );
                            }
                            let region_api_keys = snapshot.resolve_region_api_keys(&regions);
                            if !region_api_keys.is_empty() {
                                info!(
                                    "Hot-reload: {} region api_key override(s) detected \
                                 (takes effect on next driver init)",
                                    region_api_keys.len()
                                );
                            }
                            urls
                        };
                    self.model_catalog_update(|catalog| {
                        if !region_urls.is_empty() {
                            catalog.apply_url_overrides(&region_urls);
                        }
                        // Apply explicit provider_urls (higher priority, overwrites region URLs)
                        if !provider_urls.is_empty() {
                            catalog.apply_url_overrides(&provider_urls);
                        }
                        if !proxy_urls.is_empty() {
                            catalog.apply_proxy_url_overrides(&proxy_urls);
                        }
                    });
                    // Also update media driver cache with new provider URLs
                    self.media.media_drivers.update_provider_urls(provider_urls);
                }
                HotAction::UpdateDefaultModel => {
                    info!(
                        "Hot-reload: updating default model to {}/{}",
                        new_config.default_model.provider, new_config.default_model.model
                    );
                    // Invalidate cached drivers — the default provider may have changed.
                    self.llm.driver_cache.clear();
                    let mut guard = write_config_override(
                        &self.llm.default_model_override,
                        "default_model_override",
                    );
                    *guard = Some(new_config.default_model.clone());
                }
                HotAction::UpdateToolPolicy => {
                    info!(
                        "Hot-reload: updating tool policy ({} global rules, {} agent rules)",
                        new_config.tool_policy.global_rules.len(),
                        new_config.tool_policy.agent_rules.len(),
                    );
                    let mut guard =
                        write_config_override(&self.tool_policy_override, "tool_policy_override");
                    *guard = Some(new_config.tool_policy.clone());
                }
                HotAction::UpdateProactiveMemory => {
                    info!("Hot-reload: updating proactive memory config");
                    if let Some(pm) = self.memory.proactive_memory.get() {
                        pm.update_config(new_config.proactive_memory.clone());
                    }
                    // H5 follow-up: also propagate the new
                    // `duplicate_threshold` to the periodic global
                    // consolidation sweep. Without this the on-demand
                    // per-agent consolidate picks up the new value but
                    // the kernel-wide sweep keeps the old one — exactly
                    // the inconsistency H5 set out to remove.
                    self.memory.substrate.set_consolidation_duplicate_threshold(
                        new_config.proactive_memory.duplicate_threshold,
                    );
                }
                HotAction::ReloadChannels => {
                    // Channel adapters are registered at bridge startup. Clear
                    // existing adapters so they are re-created with the new config
                    // on the next bridge cycle.
                    info!(
                        "Hot-reload: channel config updated — clearing {} adapter(s), \
                         will reinitialize on next bridge cycle",
                        self.mesh.channel_adapters.len()
                    );
                    self.mesh.channel_adapters.clear();
                }
                HotAction::ReloadSkills => {
                    // Hot actions run before `reload_config` swaps the new config in, so the registry has to be rebuilt from the incoming `[skills]` rather than from `self.config`, which still holds the old policy here.
                    self.reload_skills_with(&new_config.skills);
                }
                HotAction::UpdateUsageFooter => {
                    info!(
                        "Hot-reload: usage footer mode updated to {:?} \
                         (takes effect on next response)",
                        new_config.usage_footer
                    );
                }
                HotAction::UpdateWebhookConfig => {
                    let enabled = new_config
                        .webhook_triggers
                        .as_ref()
                        .map(|w| w.enabled)
                        .unwrap_or(false);
                    info!("Hot-reload: webhook trigger config updated (enabled={enabled})");
                }
                HotAction::ReloadExtensions => {
                    info!("Hot-reload: reloading MCP catalog");
                    // Atomic swap — readers in flight keep the old snapshot.
                    let count = self.mcp_catalog_reload(&new_config.home_dir);
                    info!("Hot-reload: reloaded {count} MCP catalog entry/entries");
                    // Effective MCP server list = config.mcp_servers with the DB-backed rows overlaid, the same merge boot applies.
                    let new_mcp = self.merge_db_mcp_servers(&new_config.mcp_servers);
                    let mut effective = self
                        .mcp
                        .effective_mcp_servers
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    *effective = new_mcp;
                    info!(
                        "Hot-reload: effective MCP server list updated ({} total)",
                        effective.len()
                    );
                    // Bump MCP generation so tool list caches are invalidated
                    self.mcp
                        .mcp_generation
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                HotAction::ReloadMcpServers => {
                    info!("Hot-reload: MCP server config updated");
                    // Overlay the DB-backed rows exactly as boot does; diffing the bare file list classified every DB-backed server as removed and disconnected it.
                    let new_mcp = self.merge_db_mcp_servers(&new_config.mcp_servers);

                    // Snapshot the previous effective list so we can diff
                    // which entries actually changed. Existing connections
                    // hold a per-server `McpServerConfig` clone (including
                    // `taint_policy`/`taint_scanning`/`headers`/`env`/
                    // `transport`), so any field that is not behind a shared
                    // `ArcSwap` (only `taint_rule_sets` is) requires a
                    // disconnect+reconnect for the new value to reach
                    // in-flight tool calls. Without this, edits via PUT
                    // `/api/mcp/servers/{name}`, CLI `config.toml` edits,
                    // or any non-PATCH path would silently keep the old
                    // policy alive on already-connected servers.
                    let old_mcp = self
                        .mcp
                        .effective_mcp_servers
                        .read()
                        .map(|s| s.clone())
                        .unwrap_or_default();

                    let new_by_name: std::collections::HashMap<&str, _> =
                        new_mcp.iter().map(|s| (s.name.as_str(), s)).collect();
                    let mut to_reconnect: Vec<String> = Vec::new();
                    let mut auth_state_resets: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    for old_entry in &old_mcp {
                        match new_by_name.get(old_entry.name.as_str()) {
                            None => {
                                // Removed: stale connection still alive in
                                // `mcp_connections` until we evict it.
                                to_reconnect.push(old_entry.name.clone());
                                auth_state_resets.insert(old_entry.name.clone());
                            }
                            Some(new_entry) => {
                                // Modified: serialize-compare is robust
                                // against future field additions and avoids
                                // forcing `PartialEq` onto every nested
                                // config type (`McpTaintPolicy`,
                                // `McpOAuthConfig`, transport variants…).
                                let old_json = serde_json::to_string(old_entry).unwrap_or_default();
                                let new_json =
                                    serde_json::to_string(*new_entry).unwrap_or_default();
                                if old_json != new_json {
                                    to_reconnect.push(old_entry.name.clone());
                                    auth_state_resets.insert(old_entry.name.clone());
                                }
                            }
                        }
                    }

                    let (count, added) = {
                        let mut effective = self
                            .mcp
                            .effective_mcp_servers
                            .write()
                            .unwrap_or_else(|e| e.into_inner());
                        // Diff the health registry against the new server set so removed servers stop being tracked and newly added ones enter the map immediately — otherwise `report_ok` / `report_error` are silent no-ops for those IDs and `/api/mcp/health` under-reports until a full restart.
                        let old_names: std::collections::HashSet<String> =
                            effective.iter().map(|s| s.name.clone()).collect();
                        let new_names: std::collections::HashSet<String> =
                            new_mcp.iter().map(|s| s.name.clone()).collect();
                        for name in old_names.difference(&new_names) {
                            self.mcp.mcp_health.unregister(name);
                        }
                        let mut added: Vec<String> =
                            new_names.difference(&old_names).cloned().collect();
                        added.sort();
                        for name in &added {
                            self.mcp.mcp_health.register(name);
                            auth_state_resets.insert(name.clone());
                        }
                        let count = new_mcp.len();
                        *effective = new_mcp;
                        (count, added)
                    };

                    if !auth_state_resets.is_empty() {
                        let mut auth_states = self.mcp.mcp_auth_states.lock().await;
                        for name in &auth_state_resets {
                            auth_states.remove(name);
                        }
                    }

                    // Bump MCP generation so tool list caches are invalidated
                    self.mcp
                        .mcp_generation
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

                    if to_reconnect.is_empty() && added.is_empty() {
                        info!(
                            "Hot-reload: effective MCP server list rebuilt \
                             ({count} total, no reconnects needed)"
                        );
                    } else {
                        // A newly added server needs a connect too: the health loop only reconnects servers already in `McpStatus::Error`, so without this it stays unconnected until a restart.
                        info!(
                            servers = ?to_reconnect,
                            added = ?added,
                            "Hot-reload: effective MCP server list rebuilt \
                             ({count} total, {} server(s) need reconnection \
                             to apply config changes, {} added)",
                            to_reconnect.len(),
                            added.len()
                        );
                        // Fire-and-forget: `disconnect_mcp_server` drops the
                        // stale slot and `connect_mcp_servers` is idempotent
                        // (re-adds servers missing from `mcp_connections`
                        // using the now-updated effective list).
                        if let Some(weak) = self.self_handle.get() {
                            if let Some(kernel) = weak.upgrade() {
                                spawn_logged("mcp_reconnect", async move {
                                    for name in &to_reconnect {
                                        kernel.disconnect_mcp_server(name).await;
                                    }
                                    kernel.connect_mcp_servers().await;
                                });
                            } else {
                                tracing::warn!(
                                    server_count = to_reconnect.len() + added.len(),
                                    "Hot-reload: kernel self-handle dropped \
                                     — MCP servers will keep stale config \
                                     until next restart"
                                );
                            }
                        }
                    }
                }
                HotAction::ReloadA2aConfig => {
                    // `mesh.a2a_external_agents` is the trust list `/api/a2a/send` and `a2a_send` gate on, filled once from `[[a2a.external_agents]]` by the boot discovery task.
                    // A reload that only logged left a removed entry trusted and a newly declared one invisible until restart, so reconcile the config-declared part of the store here.
                    // `self.config` still holds the previous config at this point; it is what tells a config-seeded entry from one an operator approved through `/api/a2a/discover`.
                    let old_a2a = self.config.load().a2a.clone();
                    let to_discover = {
                        let mut store = self
                            .mesh
                            .a2a_external_agents
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        reconcile_a2a_store(&mut store, old_a2a.as_ref(), new_config.a2a.as_ref())
                    };
                    info!(
                        to_discover = to_discover.len(),
                        "Hot-reload: A2A config updated — trust list reconciled"
                    );
                    if !to_discover.is_empty() {
                        match self.self_handle.get().and_then(|weak| weak.upgrade()) {
                            Some(kernel) => {
                                spawn_logged("a2a_rediscover_external", async move {
                                    let discovered =
                                        librefang_runtime::a2a::discover_external_agents(
                                            &to_discover,
                                        )
                                        .await;
                                    // Discovery outlives the reload, so a later reload may have removed an agent or disabled `[a2a]` meanwhile; only agents the live config still declares may enter the trust list.
                                    // The read guard waits out a reload still holding the write guard, so a discovery that finishes before this reload's own config swap does not check against the previous config.
                                    let _config_guard = kernel.config_reload_lock.read().await;
                                    let still_declared: std::collections::BTreeSet<String> =
                                        match kernel.config.load().a2a.as_ref() {
                                            Some(cfg) if cfg.enabled => cfg
                                                .external_agents
                                                .iter()
                                                .map(|a| {
                                                    librefang_runtime::a2a::canonicalize_a2a_url(
                                                        &a.url,
                                                    )
                                                    .unwrap_or_else(|| a.url.clone())
                                                })
                                                .collect(),
                                            _ => std::collections::BTreeSet::new(),
                                        };
                                    let mut store = kernel
                                        .mesh
                                        .a2a_external_agents
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                                    for (url, card) in discovered {
                                        if !still_declared.contains(&url) {
                                            continue;
                                        }
                                        match store.iter_mut().find(|(u, _)| *u == url) {
                                            Some(slot) => slot.1 = card,
                                            None => store.push((url, card)),
                                        }
                                    }
                                });
                            }
                            None => warn!(
                                "Hot-reload: kernel self-handle unavailable — newly declared A2A agents will be discovered on next restart"
                            ),
                        }
                    }
                }
                HotAction::ReloadFallbackProviders => {
                    let count = new_config.fallback_providers.len();
                    info!("Hot-reload: fallback provider chain updated ({count} provider(s))");
                    // Invalidate cached LLM drivers so the new fallback chain
                    // is used when drivers are next constructed.
                    self.llm.driver_cache.clear();
                }
                HotAction::ReloadCredentialPools => {
                    info!("Hot-reload: credential pool config changed — rebuilding pools");
                    rebuild_credential_pools(&self.llm.credential_pools, new_config);
                    self.llm.driver_cache.clear();
                }
                HotAction::ReloadProviderApiKeys => {
                    info!("Hot-reload: provider API keys changed — flushing driver cache");
                    self.llm.driver_cache.clear();
                }
                HotAction::ReloadProxy => {
                    info!("Hot-reload: proxy config changed — reinitializing HTTP proxy env");
                    librefang_runtime::http_client::init_proxy(new_config.proxy.clone());
                    self.llm.driver_cache.clear();
                }
                HotAction::UpdateDashboardCredentials => {
                    info!("Hot-reload: dashboard credentials updated — config swap is sufficient");
                }
                HotAction::ReloadAuth => {
                    info!(
                        "Hot-reload: rebuilding AuthManager ({} users, {} tool groups)",
                        new_config.users.len(),
                        new_config.tool_policy.groups.len(),
                    );
                    self.security
                        .auth
                        .reload(&new_config.users, &new_config.tool_policy.groups);
                    // Re-validate channel-role-mapping role strings on
                    // every reload so an operator who just edited the
                    // config and introduced a typo sees a WARN instead
                    // of silent default-deny on the next message.
                    let typos = crate::auth::validate_channel_role_mapping(
                        &new_config.channel_role_mapping,
                    );
                    if typos > 0 {
                        warn!(
                            "Hot-reload: channel_role_mapping has {typos} typo'd role \
                             string(s) — see WARN lines above"
                        );
                    }
                }
                HotAction::ReloadTaintRules => {
                    // Actual swap is performed by the caller (`reload_config`)
                    // after this match completes — this arm is informational
                    // only. Logging here keeps the action visible alongside
                    // every other hot reload in the audit trail.
                    info!(
                        "Hot-reload: [[taint_rules]] registry updated — \
                         next MCP scan will see new rule sets without reconnect"
                    );
                }
                HotAction::ReloadLogLevel(level) => match self.log_reloader.get() {
                    Some(reloader) => match reloader.reload(level) {
                        Ok(()) => info!("Hot-reload: log_level updated to {level}"),
                        Err(e) => warn!("Hot-reload: log_level update to {level} failed: {e}"),
                    },
                    None => warn!(
                        "Hot-reload: log_level changed to {level} but no reloader is installed; \
                         restart required for the new filter to take effect"
                    ),
                },
                HotAction::UpdateBudget => {
                    info!(
                        "Hot-reload: updating budget caps (hourly=${}, daily=${}, monthly=${}, alert={}, tokens/hr={})",
                        new_config.budget.max_hourly_usd,
                        new_config.budget.max_daily_usd,
                        new_config.budget.max_monthly_usd,
                        new_config.budget.alert_threshold,
                        new_config.budget.default_max_llm_tokens_per_hour,
                    );
                    let new_budget = new_config.budget.clone();
                    self.metering
                        .update_budget(|current| *current = new_budget.clone());
                    self.agents
                        .scheduler
                        .set_default_burst_ratio(new_config.budget.default_burst_ratio);
                }
                HotAction::ReloadExternalAuth => {
                    // Drop the OIDC discovery + JWKS caches that the
                    // API layer holds in `librefang-api::oauth`. The
                    // invalidator is installed by the API server at
                    // boot (see `set_oauth_cache_invalidator`); embedded
                    // kernels without the HTTP surface leave it unset
                    // and we only log, because there is no live OIDC
                    // validation happening to invalidate against.
                    if let Some(inv) = self.oauth_cache_invalidator.get() {
                        info!(
                            "Hot-reload: external_auth IdP identity changed \
                             — flushing OIDC discovery + JWKS caches"
                        );
                        inv.invalidate();
                    } else {
                        info!(
                            "Hot-reload: external_auth IdP identity changed \
                             but no OAuth cache invalidator installed; \
                             stale OIDC discovery / JWKS entries will \
                             persist until natural TTL"
                        );
                    }
                }
                HotAction::UpdateQueueConcurrency => {
                    use librefang_runtime::command_lane::Lane;
                    let cc = &new_config.queue.concurrency;
                    info!(
                        "Hot-reload: resizing lane semaphores (main={}, cron={}, subagent={}, trigger={})",
                        cc.main_lane, cc.cron_lane, cc.subagent_lane, cc.trigger_lane,
                    );
                    // Per-agent caps (cc.default_per_agent, agent.toml's
                    // max_concurrent_invocations) are NOT rebuilt — those
                    // semaphores are owned by individual agents. Operators
                    // need to respawn the agent for those to apply.
                    self.workflows
                        .command_queue
                        .resize_lane(Lane::Main, cc.main_lane as u32);
                    self.workflows
                        .command_queue
                        .resize_lane(Lane::Cron, cc.cron_lane as u32);
                    self.workflows
                        .command_queue
                        .resize_lane(Lane::Subagent, cc.subagent_lane as u32);
                    self.workflows
                        .command_queue
                        .resize_lane(Lane::Trigger, cc.trigger_lane as u32);
                }
                HotAction::UpdateTriggersConfig => {
                    // The engine keeps its own copy of these two fields, so the config swap alone leaves it firing on the boot-time values.
                    info!(
                        cooldown_secs = new_config.triggers.cooldown_secs,
                        max_per_event = new_config.triggers.max_per_event,
                        "Hot-reload: updating trigger cooldown / per-event budget"
                    );
                    self.workflows.triggers.apply_config(&new_config.triggers);
                }
            }
        }

        // Invalidate prompt metadata cache so next message picks up any
        // config-driven changes (workspace paths, skill config, etc.).
        self.prompt_metadata_cache.invalidate_all();

        // Invalidate the manifest cache so newly installed/removed
        // agents are picked up on the next routing call.
        router::invalidate_manifest_cache();
        router::invalidate_hand_route_cache();
        router::invalidate_template_rule_cache();
    }

    /// Overlay the DB-backed `mcp_server_configs` rows on a file-sourced server list (DB wins by name), the merge boot and `reload_mcp_servers` already apply.
    /// Falls back to the file list when the table cannot be read.
    fn merge_db_mcp_servers(
        &self,
        file_servers: &[librefang_types::config::McpServerConfigEntry],
    ) -> Vec<librefang_types::config::McpServerConfigEntry> {
        let store = librefang_memory::McpConfigStore::new(self.memory.substrate.pool());
        match store.merge_over(file_servers.to_vec()) {
            Ok((merged, _added, _overridden)) => merged,
            Err(e) => {
                warn!("Hot-reload: failed to merge DB-backed MCP configs: {e}");
                file_servers.to_vec()
            }
        }
    }
}

/// Drop config-declared A2A trust entries the new config no longer declares, and return the declarations that need discovery.
///
/// An entry whose URL was declared in the old `[[a2a.external_agents]]` and is absent from the new list is removed; disabling `[a2a]` clears the store entirely, matching a boot with A2A off.
/// Entries the old config never declared were approved through `/api/a2a/discover` and are kept.
/// Every agent the new config declares is returned for (re)discovery, so a changed card at an existing URL is refreshed too.
fn reconcile_a2a_store(
    store: &mut Vec<(String, librefang_runtime::a2a::AgentCard)>,
    old: Option<&librefang_types::config::A2aConfig>,
    new: Option<&librefang_types::config::A2aConfig>,
) -> Vec<librefang_types::config::ExternalAgent> {
    let canonical = |url: &str| {
        librefang_runtime::a2a::canonicalize_a2a_url(url).unwrap_or_else(|| url.to_string())
    };
    let new_agents: Vec<librefang_types::config::ExternalAgent> = match new {
        Some(cfg) if cfg.enabled => cfg.external_agents.clone(),
        _ => {
            store.clear();
            return Vec::new();
        }
    };
    let old_urls: std::collections::BTreeSet<String> = old
        .map(|cfg| {
            cfg.external_agents
                .iter()
                .map(|a| canonical(&a.url))
                .collect()
        })
        .unwrap_or_default();
    let new_urls: std::collections::BTreeSet<String> =
        new_agents.iter().map(|a| canonical(&a.url)).collect();
    store.retain(|(url, _)| !old_urls.contains(url) || new_urls.contains(url));
    new_agents
}

/// Rebuild credential pools from a new config snapshot.
///
/// Called on boot and hot-reload. Replaces the contents of the existing
/// `DashMap` so that in-flight `PooledDriver` references to old pools
/// continue to work (they hold an `ArcCredentialPool` which is not
/// invalidated by the map-level replace). Newly created `PooledDriver`s
/// in `resolve_driver` will look up the new pool entries.
///
/// Hot-reload cooldown semantics: replacing a pool entry drops all
/// in-flight cooldown timers (429-rate-limited / 402-credit-exhausted
/// marks) for that provider. This is by design — a hot-reload is
/// conceptually "operator changed the key set", and assuming any
/// remaining cooldown still applies to a key set the operator just
/// edited is wrong (the offending key may have been removed, or the
/// account may have been topped up). Existing `PooledDriver` clones
/// holding the OLD `ArcCredentialPool` continue to honour their
/// in-progress cooldowns until they next look up the pool from the
/// `DashMap`; new requests see the fresh pool with no cooldown state.
/// If preserving cooldowns across reloads becomes desirable, mutate
/// pools in place via interior mutability instead of replacing the
/// `ArcCredentialPool` (and document the implications for the
/// rotation-state invariants the pool currently relies on).
fn rebuild_credential_pools(
    pools: &dashmap::DashMap<String, librefang_llm_drivers::ArcCredentialPool>,
    config: &librefang_types::config::KernelConfig,
) {
    use librefang_llm_drivers::PoolStrategy;

    // Determine which provider pools are still configured.
    let configured: std::collections::HashSet<String> = config
        .credential_pools
        .iter()
        .map(|p| p.provider.clone())
        .collect();

    // Remove pools for providers no longer configured.
    pools.retain(|provider, _| configured.contains(provider));

    for pool_cfg in &config.credential_pools {
        if pool_cfg.keys.is_empty() {
            // Clearing the key list disables the pool; keeping the old entry would keep rotating through the keys the operator just removed.
            pools.remove(&pool_cfg.provider);
            continue;
        }
        // Same labeled-keys discipline as the boot path: carry the operator
        // label so the snapshot endpoint never reconstructs labels
        // positionally against the original config list (Codex #5260).
        let mut labeled_keys: Vec<(String, String, u32)> = Vec::with_capacity(pool_cfg.keys.len());
        for key_cfg in &pool_cfg.keys {
            match std::env::var(&key_cfg.api_key_env) {
                Ok(key) => {
                    labeled_keys.push((key, key_cfg.label.clone(), key_cfg.priority));
                }
                Err(_) => {
                    tracing::warn!(
                        env_var = %key_cfg.api_key_env,
                        label = %key_cfg.label,
                        provider = %pool_cfg.provider,
                        "Hot-reload: credential pool key env var not set — skipping"
                    );
                }
            }
        }
        if labeled_keys.is_empty() {
            tracing::warn!(
                provider = %pool_cfg.provider,
                "Hot-reload: credential pool has no resolvable keys — skipping"
            );
            pools.remove(&pool_cfg.provider);
            continue;
        }
        let strategy: PoolStrategy = match pool_cfg.strategy {
            librefang_types::config::CredentialPoolStrategy::FillFirst => PoolStrategy::FillFirst,
            librefang_types::config::CredentialPoolStrategy::RoundRobin => PoolStrategy::RoundRobin,
            librefang_types::config::CredentialPoolStrategy::Random => PoolStrategy::Random,
            librefang_types::config::CredentialPoolStrategy::LeastUsed => PoolStrategy::LeastUsed,
        };
        let pool = librefang_llm_drivers::new_arc_pool_with_labels(labeled_keys, strategy);
        tracing::info!(
            provider = %pool_cfg.provider,
            strategy = ?pool_cfg.strategy,
            key_count = pool_cfg.keys.len(),
            "Hot-reload: rebuilt credential pool"
        );
        pools.insert(pool_cfg.provider.clone(), pool);
    }
}

#[cfg(test)]
mod credential_pool_reload_tests {
    use super::rebuild_credential_pools;
    use librefang_types::config::{CredentialPoolConfig, CredentialPoolKeyConfig, KernelConfig};

    fn config_with_keys(keys: Vec<CredentialPoolKeyConfig>) -> KernelConfig {
        KernelConfig {
            credential_pools: vec![CredentialPoolConfig {
                provider: "openai".to_string(),
                strategy: Default::default(),
                keys,
            }],
            ..KernelConfig::default()
        }
    }

    #[test]
    fn emptying_a_pools_keys_removes_the_live_pool() {
        let pools = dashmap::DashMap::new();
        // `PATH` is always set, so the key resolves without mutating the process environment.
        rebuild_credential_pools(
            &pools,
            &config_with_keys(vec![CredentialPoolKeyConfig {
                api_key_env: "PATH".to_string(),
                label: "primary".to_string(),
                priority: 0,
            }]),
        );
        assert!(pools.contains_key("openai"));

        rebuild_credential_pools(&pools, &config_with_keys(Vec::new()));
        assert!(
            !pools.contains_key("openai"),
            "a pool whose keys were cleared must stop serving the old keys"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::reconcile_a2a_store;
    use librefang_runtime::a2a::AgentCard;
    use librefang_types::config::{A2aConfig, ExternalAgent};

    fn card(name: &str) -> AgentCard {
        AgentCard {
            name: name.to_string(),
            description: String::new(),
            url: String::new(),
            version: "1".to_string(),
            capabilities: Default::default(),
            skills: Vec::new(),
            default_input_modes: Vec::new(),
            default_output_modes: Vec::new(),
        }
    }

    fn a2a(enabled: bool, urls: &[&str]) -> A2aConfig {
        A2aConfig {
            enabled,
            external_agents: urls
                .iter()
                .map(|u| ExternalAgent {
                    name: u.to_string(),
                    url: u.to_string(),
                })
                .collect(),
            ..Default::default()
        }
    }

    /// A reload that removes an `[[a2a.external_agents]]` entry must stop trusting it, keep agents approved at runtime, and hand every declared agent to discovery.
    #[test]
    fn reconcile_a2a_store_drops_removed_config_agents_and_keeps_approved_ones() {
        let removed = "https://removed.example.com";
        let kept = "https://kept.example.com";
        let approved = "https://approved.example.com";
        let canonical = |u: &str| librefang_runtime::a2a::canonicalize_a2a_url(u).unwrap();
        let mut store = vec![
            (canonical(removed), card("removed")),
            (canonical(kept), card("kept")),
            (canonical(approved), card("approved")),
        ];
        let old = a2a(true, &[removed, kept]);
        let new = a2a(true, &[kept, "https://added.example.com"]);

        let to_discover = reconcile_a2a_store(&mut store, Some(&old), Some(&new));

        let names: Vec<_> = store.iter().map(|(_, c)| c.name.as_str()).collect();
        assert_eq!(names, vec!["kept", "approved"]);
        let urls: Vec<_> = to_discover.iter().map(|a| a.url.as_str()).collect();
        assert_eq!(urls, vec![kept, "https://added.example.com"]);

        // Disabling `[a2a]` leaves nothing trusted, as a boot with A2A off would.
        let to_discover = reconcile_a2a_store(&mut store, Some(&new), Some(&a2a(false, &[kept])));
        assert!(store.is_empty());
        assert!(to_discover.is_empty());
    }
}
