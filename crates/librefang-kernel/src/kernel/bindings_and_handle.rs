//! Cluster pulled out of mod.rs in #4713 phase 3e/2.
//!
//! Hosts the kernel's self-handle wiring (`set_log_reloader`,
//! `set_self_handle`, `kernel_handle`) and the agent-binding management
//! surface (`list_bindings`, `add_binding`, `remove_binding`). Both
//! surfaces touch `OnceLock`/`Mutex` slots on `LibreFangKernel` and are
//! consumed by the API layer + boot sequence; grouping them keeps the
//! one-shot wiring helpers together with the per-binding mutators.
//!
//! Sibling submodule of `kernel::mod`, so it retains access to
//! `LibreFangKernel`'s private fields and inherent methods without any
//! visibility surgery.

use super::*;

pub(super) fn lock_bindings(
    bindings: &std::sync::Mutex<Vec<librefang_types::config::AgentBinding>>,
) -> std::sync::MutexGuard<'_, Vec<librefang_types::config::AgentBinding>> {
    bindings.lock().unwrap_or_else(|poisoned| {
        tracing::warn!("agent bindings lock poisoned; recovering inner state");
        bindings.clear_poison();
        poisoned.into_inner()
    })
}

impl LibreFangKernel {
    /// Install a [`crate::log_reload::LogLevelReloader`].
    ///
    /// Idempotent: subsequent calls are silently ignored (the slot is a
    /// `OnceLock`). The injected reloader is invoked when
    /// [`crate::config_reload::HotAction::ReloadLogLevel`] fires during
    /// hot-reload — see `apply_hot_actions_inner`.
    pub fn set_log_reloader(&self, reloader: crate::log_reload::LogLevelReloaderArc) {
        let _ = self.log_reloader.set(reloader);
    }

    /// Install an [`crate::oauth_cache_invalidator::OauthCacheInvalidator`].
    ///
    /// Idempotent: subsequent calls are silently ignored (the slot is a
    /// `OnceLock`). The injected invalidator is invoked when
    /// [`crate::config_reload::HotAction::ReloadExternalAuth`] fires
    /// during hot-reload — see `apply_hot_actions_inner`. Owned by the
    /// API layer because the OIDC discovery + JWKS caches live as
    /// module-level `LazyLock`s in `librefang-api::oauth`.
    pub fn set_oauth_cache_invalidator(
        &self,
        invalidator: crate::oauth_cache_invalidator::OauthCacheInvalidatorArc,
    ) {
        let _ = self.oauth_cache_invalidator.set(invalidator);
    }

    /// Set the weak self-reference for trigger dispatch.
    ///
    /// Must be called once after the kernel is wrapped in `Arc`.
    pub fn set_self_handle(self: &Arc<Self>) {
        // The `self_handle` slot is a `OnceLock` — calling `set()` twice is
        // a silent no-op. Gate hook registration on the same first-call
        // signal so a defensive double-invocation doesn't register the
        // auto-dream hook twice (which would make every `AgentLoopEnd`
        // fire two spawned gate-check tasks that race on the file lock).
        if self.self_handle.set(Arc::downgrade(self)).is_ok() {
            // #8711: let an agent opt its peer-scoped recalls into seeing its own unowned rows.
            // The policy reads the live manifest on every recall, so an `agent.toml` edit takes effect on the next turn, and it holds only a `Weak` so the substrate never keeps the kernel alive.
            let weak = Arc::downgrade(self);
            self.memory
                .substrate
                .set_unowned_recall_policy(Some(Arc::new(move |agent_id| {
                    weak.upgrade()
                        .and_then(|kernel| kernel.agents.registry.get_arc(agent_id))
                        .is_some_and(|entry| {
                            entry
                                .manifest
                                .proactive_memory
                                .resolve_recall_unowned_memories()
                        })
                })));
            // Turn queue (migration 68): the first point that has an `Arc`
            // for a runner to hold. A turn that was being served when the
            // process died is demoted to `lost` (it cannot be finished or
            // safely repeated — the operator discards it), and every lane
            // that still has pending turns gets a runner, because the one
            // that would have drained it died with the queue's owner.
            self.recover_turn_queue_after_boot();
            // First call — wire up the AgentLoopEnd hook now that the Arc
            // exists so the handler can hold a Weak<Self>. Event-driven is
            // the primary trigger; the scheduler loop is a sparse (1-day)
            // backstop for agents that never finish a turn.
            self.governance.hooks.register(
                librefang_types::agent::HookEvent::AgentLoopEnd,
                std::sync::Arc::new(crate::auto_dream::AutoDreamTurnEndHook::new(
                    Arc::downgrade(self),
                )),
            );
            // Skill workshop (#3328) — same wiring shape as auto_dream:
            // registers a Weak<Self>-holding handler on AgentLoopEnd so the
            // captured workflow's pending file write happens off the agent
            // loop's return path. Default is **off** (opt-in per the
            // original #3328 acceptance criteria); operators turn it on
            // with `[skill_workshop] enabled = true` in agent.toml — once
            // enabled the conservative shape is heuristic-only capture
            // into pending/ (no LLM call, no auto-promote). See
            // `crate::skill_workshop`. Post-#3565: hooks live on the
            // governance subsystem (same site as the auto_dream
            // registration above).
            self.governance.hooks.register(
                librefang_types::agent::HookEvent::AgentLoopEnd,
                std::sync::Arc::new(crate::skill_workshop::SkillWorkshopTurnEndHook::new(
                    Arc::downgrade(self),
                )),
            );
            // RL rollout trajectory export (#3330 / #3331) — same wiring
            // shape as auto_dream / skill_workshop. Registers a
            // Weak<Self>-holding handler on AgentLoopEnd that serializes the
            // finished session's trajectory and forwards it to the
            // configured upstream (W&B / Tinker / Atropos) on a detached
            // task. Default off (opt-in via `[rl_export] enabled = true` in
            // config.toml, plus a configured target); see
            // `crate::rl_export`.
            self.governance.hooks.register(
                librefang_types::agent::HookEvent::AgentLoopEnd,
                std::sync::Arc::new(crate::rl_export::RlExportTurnEndHook::new(Arc::downgrade(
                    self,
                ))),
            );
            // Best-effort cleanup of `.toml.tmp` orphans left over from
            // crashes mid-write between previous daemon runs. Pushed to
            // a background task so kernel boot does not block on a
            // `read_dir` walk of `~/.librefang/skills/pending/`.
            // Workshop is opt-in by default so the directory is
            // typically empty, but cleanup is cheap when it isn't.
            //
            // `set_self_handle` has historically been a sync call that
            // does not require a tokio runtime; we only spawn when one
            // happens to be current (production daemon boot via
            // `setup_router` and every `#[tokio::test]` test do have a
            // runtime; pure-sync test harnesses or Drop impls do not).
            // When no runtime is available we fall back to the inline
            // call so behaviour is unchanged for those callers.
            let pending_root = self.home_dir().join("skills");
            let prune = move || match crate::skill_workshop::storage::prune_orphan_temp_files(
                &pending_root,
            ) {
                Ok(0) => {}
                Ok(n) => tracing::info!(
                    pruned = n,
                    "skill_workshop: removed orphan .toml.tmp files left from a previous crash"
                ),
                Err(e) => tracing::warn!(
                    error = %e,
                    "skill_workshop: failed to scan pending dir for orphan tmp files"
                ),
            };
            match tokio::runtime::Handle::try_current() {
                Ok(handle) => {
                    handle.spawn_blocking(prune);
                }
                Err(_) => prune(),
            }
            // Install the kernel-handle weak ref on the proactive-memory
            // extractor so its `extract_memories_with_agent_id` path can
            // route through `run_forked_agent_oneshot` for cache alignment
            // with the parent agent turn. Rule-based extractor (no LLM)
            // doesn't need this; it short-circuits before touching the
            // kernel. Safe to no-op when the extractor wasn't configured
            // (OnceLock::get returns None).
            if let Some(extractor) = self.memory.proactive_memory_extractor.get() {
                let weak: std::sync::Weak<dyn librefang_runtime::kernel_handle::KernelHandle> =
                    Arc::downgrade(self) as _;
                extractor.install_kernel_handle(weak);
            }
            // Install the HITL operator-step bridges (#4977 step 2) onto
            // the workflow engine now that the kernel is `Arc`-wrapped —
            // the notifier (#5135) and timeout-resume driver (#5134) both
            // hold an `Arc<LibreFangKernel>`. Idempotent via the engine's
            // `OnceLock` slots.
            self.install_operator_hooks();
        }
    }

    /// Upgrade the weak `self_handle` into a strong `Arc<dyn KernelHandle>`.
    ///
    /// Production call sites (cron dispatch, channel bridges, inter-agent
    /// tools, …) all need this conversion to plumb kernel access into the
    /// runtime's tool layer. Previously every site repeated a 4-line
    /// `self.self_handle.get().and_then(|w| w.upgrade()).map(|arc| arc as _)`
    /// incantation that produced an `Option`, then silently no-op'd downstream
    /// when the upgrade failed — masking bootstrap-order bugs (issue #3652).
    ///
    /// This helper panics instead. The `self_handle` slot is populated by
    /// [`Self::set_self_handle`] right after the kernel is wrapped in `Arc`,
    /// before any code path that dispatches an agent turn can run. Reaching
    /// this method with an empty slot means the bootstrap sequence was
    /// violated, which is a programmer error — fail loud, not silently.
    ///
    /// Public boundary methods that accept `Option<Arc<dyn KernelHandle>>`
    /// (`send_message_with_handle`, etc.) keep the `Option` for test stubs;
    /// they call this helper to materialize a handle when the caller passes
    /// `None`.
    ///
    /// Visibility: `pub` so external surfaces (the ACP adapter, future
    /// daemon-attached transports) can route `resolve_tool_approval`
    /// through the trait — that's the only path that spawns
    /// `handle_approval_resolution`, which is required for deferred tool
    /// executions to actually run after approval (#3313).
    pub fn kernel_handle(&self) -> Arc<dyn KernelHandle> {
        self.self_handle
            .get()
            .and_then(|w| w.upgrade())
            .map(|arc| arc as Arc<dyn KernelHandle>)
            .expect("kernel self_handle accessed before set_self_handle — bootstrap order bug")
    }

    // ─── Agent Binding management ──────────────────────────────────────

    /// List all agent bindings.
    pub fn list_bindings(&self) -> Vec<librefang_types::config::AgentBinding> {
        lock_bindings(&self.mesh.bindings).clone()
    }

    /// Add a binding at runtime.
    pub fn add_binding(&self, binding: librefang_types::config::AgentBinding) {
        let mut bindings = lock_bindings(&self.mesh.bindings);
        bindings.push(binding);
        // Sort by specificity descending
        bindings.sort_by_key(|b| std::cmp::Reverse(b.match_rule.specificity()));
    }

    /// Remove a binding by index, returns the removed binding if valid.
    pub fn remove_binding(&self, index: usize) -> Option<librefang_types::config::AgentBinding> {
        let mut bindings = lock_bindings(&self.mesh.bindings);
        if index < bindings.len() {
            Some(bindings.remove(index))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(agent: &str, channel: &str) -> librefang_types::config::AgentBinding {
        librefang_types::config::AgentBinding {
            agent: agent.to_string(),
            match_rule: librefang_types::config::BindingMatchRule {
                channel: Some(channel.to_string()),
                ..Default::default()
            },
        }
    }

    #[test]
    fn poisoned_bindings_lock_recovers_and_list_remains_mutable() {
        let bindings = std::sync::Mutex::new(vec![binding("first", "matrix")]);
        let poison = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let mut state = bindings.lock().unwrap();
                    state.push(binding("second", "telegram"));
                    panic!("poison bindings lock");
                })
                .join()
        });

        assert!(poison.is_err());
        assert!(bindings.is_poisoned());
        let mut recovered = lock_bindings(&bindings);
        assert!(!bindings.is_poisoned());
        assert_eq!(recovered.len(), 2);
        assert_eq!(recovered.remove(0).agent, "first");
        recovered.push(binding("third", "discord"));
        drop(recovered);
        assert_eq!(bindings.lock().unwrap().len(), 2);
    }
}
