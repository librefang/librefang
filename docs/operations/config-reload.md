# Config reload: which fields hot-reload, which need a restart

This is the single canonical, ops-facing answer to: *"I edited
`~/.librefang/config.toml` (or `PUT /api/config`) and called
`POST /api/config/reload` — will my change take effect, or do I need to
restart the daemon?"*

Every `KernelConfig` field is listed below with its reload
classification and a one-line meaning. The table is **transcribed from
`build_reload_plan` / `build_reload_plan_with_caps` in
`crates/librefang-kernel/src/config_reload.rs`** — that function is the
source of truth, and a drift-guard test
(`doc_reload_table_matches_classified_reload_fields` in the same file)
fails the build if a field is added to the planner but not to this doc
(or vice-versa). **When you change a field's classification in
`build_reload_plan`, update this table in the same PR.**

If the file is owned by your deployment rather than by LibreFang, see [managed-config.md](./managed-config.md) — the reload semantics below are unchanged, but writes through the API are refused.

## How `POST /api/config/reload` works

1. The new config is parsed and validated (`validate_config_for_reload`).
2. `build_reload_plan(old, new)` diffs the running config against the new
   one and sorts every changed field into one of three buckets:
   - **RequiresRestart** — the value is captured once at boot (into a
     kernel field, the axum router, a background task, or a cached LLM
     driver) and no hot action rebuilds that consumer. A bare config
     swap would silently no-op, so the planner sets `restart_required`
     and the operator must restart the daemon for the change to land.
   - **HotReload** — the change emits a `HotAction` that re-initialises
     the affected subsystem in place (reconnect channels, resize
     semaphores, flush a cache, RCU a snapshot, …). No restart needed.
   - **Ignore / noop** — the value is read live from `config_ref()` /
     `self.config.load()` on every message or request. The ArcSwap
     config swap makes the edit effective on the next use with no extra
     action; the planner records it as informational only.
3. The configured `[reload] mode` (`off` / `restart` / `hot` / `hybrid`) decides whether any of that is applied — see `should_store_config`, which is the gate `reload_config` actually uses.
   Under `hot` / `hybrid` a plan carrying a hot action or a noop change swaps the new config in and runs its hot actions; under `off` / `restart` nothing is applied and the plan is only a preview of what a restart would do.
   A plan whose only change is **R** is not swapped either: the live config keeps the value boot wired, `GET /api/config` keeps reporting the live value, and the response reports `restart_required` with the "Nothing was applied" warning. Restart the daemon to pick it up.
   The response distinguishes applied from previewed: `config_applied` is `false` and `hot_actions_applied` is empty whenever the swap was withheld, with the reason in `warnings` and `status` reported as `partial`.

A top-level key the document does not state keeps the running value, so removing a key by hand (`api_key`, `cors_origin`, `trusted_proxies`, an `Option` section, or the last `[[users]]` block) is not a revocation on reload.
To revoke the last user, state `users = []` explicitly.
An entry *inside* a section the document states is the opposite case: the stated section replaces the live one wholesale, so dropping the entry is how it is revoked.

When `restart_required` is set, the dashboard / API response says so
explicitly. A field that is `Ignore`/`noop` is **not** a failure — it
just means "already effective on the next message, nothing to reapply".

### Gotcha: per-agent concurrency caps need a respawn, not a reload

`agent.toml: max_concurrent_invocations` is **not** a `KernelConfig`
field and is **not** covered by this table. Its live semaphore is
created lazily per agent and is **not** invalidated on manifest
hot-reload. To pick up a new cap you must kill the agent and let it
respawn (or restart the daemon) — an in-place activate/status flip
silently keeps the old cap. See
[`../architecture/trigger-dispatch-concurrency.md`](../architecture/trigger-dispatch-concurrency.md).

### Gotcha: rotating a `vault:` credential needs a reload, because the vault file is not watched

`api_key`, `dashboard_user`, and `dashboard_pass` accept a `vault:NAME` value, resolved out of `vault.enc`.
The config-file watcher polls `config.toml`'s mtime, and `librefang vault set NAME` writes `vault.enc` — so rotating the secret behind a `vault:` reference changes nothing the watcher can see.
Call `POST /api/config/reload` after the rotation; that is where the env / `vault:` indirection is re-run and the result pushed into the live auth handles (`server.rs::refresh_master_credential`).
A daemon restart is not required.

This is also true of `LIBREFANG_API_KEY` and the `LIBREFANG_DASHBOARD_*` variables, for the stronger reason that a process cannot observe an edit to its own environment at all: those need a restart of the daemon (or of the container / unit that sets them).

### Conditional: `log_level`

`log_level` is **HotReload** only when the embedding binary installed a
`LogLevelReloader` (the CLI daemon does; embedded callers such as the
desktop server do not). Without the reloader, the planner demotes a
`log_level` change to **RequiresRestart** so the dashboard reports an
honest "needs restart" instead of a false "applied". See
`ReloadCapabilities` in `config_reload.rs`.

## Field classification table

Legend: **R** = RequiresRestart · **H** = HotReload · **N** =
Ignore/noop (effective on next message/request via ArcSwap swap). A field
may carry more than one class (e.g. **R/H**) when its sub-fields are
classified differently — the row note spells out which is which.

A sub-field the planner classifies on its own also gets its own `section.sub_key` row (`tts.enabled`, `registry.auto_sync`); the section's row then describes the section minus those keys.
Dotted rows take part in the drift guard exactly as top-level rows do, so a carve-out that changes class fails the build here as well as in the code.

### Server / network / bind

| Field | Class | Meaning |
|---|---|---|
| `api_listen` | R | API listen address (the bound socket is fixed at boot). |
| `network_enabled` | R | Master switch for the OFP network layer. |
| `network` | R | Network config (shared secret, listen addresses, …). |
| `cors_origin` | R | Allowed CORS origins (baked into the router at boot). |
| `trusted_hosts` | R | Hostnames allowed to drive the MCP OAuth redirect URI. |
| `trusted_proxies` | R | CIDRs of reverse proxies trusted to set forwarding headers. |
| `trust_forwarded_for` | R | Master switch for forwarding-header trust. |
| `trusted_manifest_signers` | R | Ed25519 public keys allowed to sign agent manifests. |
| `allowed_mount_roots` | R | Host directories under which workspace mounts may resolve. |
| `max_request_body_bytes` | R | Global request-body size cap (router safety net). |
| `max_upload_size_bytes` | R | Maximum upload size in bytes. |
| `max_concurrent_uploads` | R | Max in-flight `/upload` requests (sizes a `Semaphore` built once at router construction). |
| `rate_limit` | R | API and WebSocket rate-limiting config. |

### Auth / RBAC / dashboard

| Field | Class | Meaning |
|---|---|---|
| `api_key` | N | API bearer key, resolved from `LIBREFANG_API_KEY` / `vault:KEY` / the literal value (effective immediately via config swap). |
| `api_key_hash` | N | Hash of the API bearer key, `$sha256$…` (recommended, from `librefang hash-api-key`) or `$argon2id$…` (effective immediately via config swap). |
| `dashboard_user` | H | Dashboard login username (config swap suffices, and the auth middleware re-derives "dashboard credentials are configured" from the new value). **Exception:** on a passkey-enabled daemon the WebAuthn engine's principal is bound at boot, so after a rename registration answers `409 principal_mismatch` for the new name and an existing credential still mints a session under the old one until the daemon restarts — see `docs/architecture/passkey-webauthn.md`. |
| `dashboard_pass` | H | Dashboard login password. |
| `dashboard_pass_hash` | H | Argon2id hash of the dashboard password. |
| `passkey_enabled` | R | Opt-in flag for passkey (WebAuthn/FIDO2) login — the route gating is fixed at boot. |
| `passkey_rp_id` | R | WebAuthn Relying Party ID — the `Webauthn` instance is built once at boot. |
| `passkey_rp_origin` | R | WebAuthn Relying Party origin — baked into the `Webauthn` instance at boot. |
| `users` | H | RBAC user list — rebuilds the `AuthManager` and republishes the HTTP per-user bearer table, so a stated `[[users]]` list revokes the keys it no longer includes on the REST surface too, not only on the WS / terminal upgrades. Removing the *last* `[[users]]` block leaves `users` unstated, and an absent top-level key keeps the running value, so revoking the last user requires stating `users = []`. |
| `groups` | N | User groups (#7745) — membership and conferred roles are resolved from the live config on every lookup, so the config swap is the whole of the reload. |
| `default_owner` | N | Fleet-wide fallback owner for artifacts created by a turn with no authenticated caller (#7744) — parsed from the live config at each creation. Changing it does not rewrite owners already recorded. |
| `require_auth_for_reads` | R | Whether the dashboard-reads allowlist requires auth. Changing the flag itself needs a restart, but only the flag: the middleware re-evaluates "is any credential configured" on every request from the live credential handles, so adding the first `api_key` / `api_key_hash` or the first dashboard username/password closes the allowlist as soon as the reload refreshes them — no restart. The one credential kind that does not participate is `[[users]]`: the middleware's per-user key table is replaced by the `/api/users*` and device-pairing writes, not by a reload, so a hand-edited `[[users]]` block reaches the `AuthManager` (see the `users` row) but not the read gate until the daemon restarts. |
| `external_auth_proxy` | R | Acknowledges an external auth proxy is in front. |
| `channel_role_mapping` | R | Maps platform-native channel roles to LibreFang roles. |
| `external_auth` | H/N | OAuth2/OIDC provider config. **IdP-identity** changes (`enabled`, `issuer_url`, per-provider `id`/`issuer_url`/`jwks_uri` — see `external_auth_idp_changed`) are **H**: they emit `ReloadExternalAuth` to flush the OIDC discovery + JWKS caches, no restart. **Non-IdP** sub-fields (`session_ttl_secs`, `allowed_domains`, `redirect_url`, scopes, audience, `require_email_verified`, `role_map`, `group_map`, `claim_paths`) are **N**: the OAuth layer reads them live from the ArcSwap config on every request (`oauth.rs`: `config_ref()` / `config_snapshot()`), so a bare config swap makes them effective on the next request — no restart, no cache eviction. |
| `oauth` | R | OAuth client-ID overrides for PKCE flows. |
| `auth_profiles` | R | Per-provider auth profiles for key rotation. |
| `pairing` | N | Device pairing config (read live per request). |

### Model providers / LLM

| Field | Class | Meaning |
|---|---|---|
| `default_model` | H | Default LLM provider/model (new agents pick it up). |
| `fallback_providers` | H | Fallback provider chain tried in order. |
| `credential_pools` | H | Multi-key rotation pools per provider — rebuilt. |
| `providers` | N | Org-wide provider allowlist (governance, #6459); read live by `resolve_driver` each turn, aux client rebuilt on reload. |
| `provider_urls` | H | Provider base-URL overrides (flushes driver cache). |
| `provider_regions` | H | Provider region selection (same hot action as `provider_urls`). |
| `provider_api_keys` | H | Provider API-key env-var overrides (flushes driver cache). |
| `provider_proxy_urls` | R | Per-provider proxy URL overrides (captured by cached drivers). |
| `provider_request_timeout_secs` | R | Per-provider HTTP request timeout overrides. |
| `provider_max_retries` | R | Per-provider in-driver retry-count overrides (captured by cached drivers at creation). |
| `vertex_ai` | R | Vertex AI provider config. |
| `azure_openai` | R | Azure OpenAI provider config. |
| `llm` | N | `[llm]` section (auxiliary side-task chain config). AuxClient rebuilt on config swap. |
| `qwen_code_path` | N | Override path to the Qwen Code CLI binary. |
| `local_probe_interval_secs` | R | Interval between local-provider reachability probes. |
| `thinking` | N | Extended-thinking config (read live per message). |
| `default_routing` | N | Kernel-wide Smart Model Router defaults. |
| `model_router` | N | Profile router settings, read live from `config_snapshot()` on every routed turn. The profile catalog itself lives in `model_profiles.toml` and is re-read whenever that file's mtime moves, so editing profiles needs no reload at all. |

### Prompt / caching / context

| Field | Class | Meaning |
|---|---|---|
| `stable_prefix_mode` | R | Avoid volatile prompt-prefix additions. Restart-required: `DefaultContextEngine` copies the flag into its boot-time `ContextEngineConfig` and gates per-turn memory recall on that copy, so a reload could not change what the engine injects. |
| `prompt_caching` | N | Master switch for provider prompt caching. |
| `prompt_cache` | N | Prompt-cache breakpoint strategy. |
| `compaction` | N | LLM-based history summarization config. |
| `gateway_compression` | N | Gateway-level safety-net compression. |
| `context_engine` | R | Pluggable context-engine config. |
| `tool_results` | N | Tool-result context budget + artifact spill config. |
| `max_history_messages` | N | Global message-history trim cap (see arch doc). |
| `memory_fact_budget_percent` | N | Share of the prompt memory section budget reserved for extracted facts (#7920). |
| `agent_max_iterations` | N | Operator override for the agent-loop iteration cap. |
| `max_agent_call_depth` | N | Maximum inter-agent call depth. |

### Tools / execution / approval

| Field | Class | Meaning |
|---|---|---|
| `tool_policy` | H | Global tool deny/allow rules, groups, depth limits. |
| `approval` | H | Execution approval policy. `audit_retention_days` is read by the daily retention sweep from the live config on every tick, so the swap is enough for it. |
| `tool_timeout_secs` | N | Default per-tool execution timeout. |
| `tool_timeouts` | N | Per-tool timeout overrides. |
| `tool_invoke` | N | `POST /api/tools/{name}/invoke` allowlist. |
| `exec_policy` | R | Shell/exec security policy. |
| `tool_exec` | R | Pluggable tool-execution backend selection, plus `default_timeout_secs` — the local backend's per-command timeout, which falls back to `tool_timeout_secs` when unset. `POST /api/config/reload` reports restart-required for any change in this section: the comparison is whole-section, and the backend object is built once per agent. Restart the daemon. |
| `parallel_tools` | R | Parallel-tool dispatcher config. |
| `docker` | R | Docker container sandbox config. |
| `terminal` | R | Terminal / CLI access control (tmux wiring is boot-captured). |

### Channels / triggers / cron / queue

| Field | Class | Meaning |
|---|---|---|
| `channels` | H | In-process channel bridge config — reloads bridges. |
| `sidecar_channels` | H | Sidecar (external-process) channel adapters (same hot action). |
| `webhook_triggers` | H | Webhook trigger (external event injection) config. |
| `max_cron_jobs` | H | Cron scheduler max total jobs across agents. |
| `queue` | H/N | Message-queue config. `concurrency` is **H**: the reload resizes the live lane semaphores. `max_depth_per_agent` / `max_depth_global` / `task_ttl_secs` are **N**: the first two are read from the live config on every enqueue and the third on every tick of the TTL sweep, so the swap is the whole of applying them (#8219 — before it, all three were read by nothing at all and the row described a knob that did nothing). The TTL sweep is spawned at boot whether or not the TTL is set, and re-derives its own cadence from the live value, so turning the TTL on or off is as hot as changing it. `task_queue_retention_days` is **N**: the daily retention sweep re-reads it from the live config on every tick, and is spawned at boot whether or not any retention is set. Splitting the section this way is what makes a queue edit land at all — while only `concurrency` was classified, an edit to any other field matched no branch, so the plan carried no change at all, `should_store_config` discarded the reloaded config and the reload answered "no changes detected". (A plan that matches no bucket is still dropped; a plan whose only match is restart-required is not stored either — the live config keeps the value boot wired, and the reload reports `restart_required` with the "Nothing was applied" warning.) |
| `triggers` | H/N | Event-trigger system config. `cooldown_secs` / `max_per_event` are **H**: `TriggerEngine` copies them into its own fields when it is built at boot, so the reload pushes the new pair into the running engine (`HotAction::UpdateTriggersConfig`). `max_depth` / `max_workflow_secs` are **N**: they are read from the live config on every event and every workflow run. While the whole section was classified **N**, a cooldown or per-event-budget edit was reported as already effective and triggers went on firing at the boot-time values until the daemon restarted. |
| `auto_reply` | R | Auto-reply background engine config. |
| `broadcast` | R | Broadcast routing config. |
| `cron_session_max_tokens` | N | Cron session token-prune threshold. |
| `cron_session_max_messages` | N | Cron session message-count prune threshold. |
| `cron_session_warn_fraction` | N | Budget fraction at which a cron-session growth warning fires. |
| `cron_session_warn_total_tokens` | N | Fallback context-window ceiling for the warn. |
| `cron_session_compaction_mode` | N | Cron-session compaction strategy (prune / summarize_trim). |
| `cron_session_compaction_keep_recent` | N | Recent messages preserved verbatim after summarization. |

### Extensions / MCP / A2A / skills

| Field | Class | Meaning |
|---|---|---|
| `extensions` | H | Extensions & integrations config — reloads extensions. |
| `mcp_servers` | H | MCP server list — reconnects MCP clients. |
| `mcp_runtime_store` | N | Selects where `/api/mcp/servers` writes land (`file` → config.toml, `db` → SQLite `mcp_server_configs`). Read live by the handler; effective on the next write. |
| `taint_rules` | H | Named taint rule sets pushed into the shared swap (see field note: already-connected servers pick them up on next scan, not via reconnect). |
| `taint_policy` | N | Per-tool taint action for **runtime** egress sinks (`web_fetch`, `channel_send`, `agent_send`, A2A): `scan` / `ask` / `skip`. Read live on every tool call, so the config swap is the whole reload. |
| `a2a` | H | Agent-to-Agent protocol config. The reload reconciles the trusted external-agent list: entries removed from `[[a2a.external_agents]]` stop being trusted, declared agents are re-discovered in the background, agents approved through `/api/a2a/discover` are kept, and disabling `[a2a]` clears the list. `listen_path` is the exception: the HTTP router mounts the A2A endpoints at boot, so changing it is reported as restart-required. |
| `skills` | H | Skills config (bundled + user-installed) — reloads registry. The `registry_repo` and `[skills.promotion]` sub-section are effectively **N** within that: both promotion handlers read them from `config_snapshot()` per request, so a change is live on the next promotion regardless of the registry reload the section triggers. They are left inside the section's single hot action deliberately — the reload is cheap and one classification per section is easier to keep honest than a carve-out that has to be re-argued every time a field is added. |
| `plugins` | R | Plugin registry config. |
| `artifacts` | R | Reserved for the session artifact store (`retention_days`, `blob_dir`). The store is attached at boot by the artifact-capture change stacked on this one; until that lands the section is parsed but inert, so it is not exposed in the dashboard. |
| `registry` | R/N | Registry sync config. `cache_ttl_secs` / `registry_mirror` / `registry_host` are **R**: they are read when the checkout is set up. `auto_sync` is **N**: the 24 h catalog task calls `config_snapshot()` at the top of each tick and passes the value into `sync_catalog_to`, so flipping it off freezes `~/.librefang/registry/` from the next tick on, with no restart. Splitting the section this way is what makes that true — with the whole section classified R a registry-only reload is restart-required only, and a restart-required-only plan is not swapped, so the task would keep reading its boot-time value until the daemon restarted (the carve-out lets the catalog task pick the new `auto_sync` up from the live config on its next tick). Boot's own sync pass has of course already run by reload time, so `auto_sync = false` written *before* a start is still what prevents the boot-time fast-forward. |
| `registry.auto_sync` | N | The **N** half of the row above, carried as its own row because that is the name `build_reload_plan` gives the change and the granularity the drift guard compares at. |
| `hands` | N | Hands marketplace SSRF allowlist (`registry_allowed_hosts`) — read live by the install handler per request. |
| `bindings` | R | Agent bindings for multi-account routing. |

### Memory / sessions

| Field | Class | Meaning |
|---|---|---|
| `memory` | R | Memory substrate config (restarts SQLite connections). |
| `memory_wiki` | R | Memory wiki vault (constructed once at boot). |
| `proactive_memory` | H | mem0-style proactive memory config — updated in place. Also pushes `duplicate_threshold` into the background `ConsolidationEngine` so the kernel-wide sweep and the per-agent on-demand consolidate stay in lockstep (audit findings #5839 H5). |
| `auto_dream` | R | Background memory-consolidation config. |
| `rl_export` | R | RL rollout trajectory export config (upstream target + enable toggle). Classified restart so a target / credential redirect takes effect through the documented restart path, not mid-session. |
| `session` | R | Session retention policy. |

### Budget / metering / privacy

| Field | Class | Meaning |
|---|---|---|
| `budget` | H | Global spending budget — RCUs the metering snapshot. |
| `privacy` | N | PII privacy controls for LLM context filtering. |
| `sanitize` | H | Channel-input sanitization / prompt-injection detection. Emits `ReloadChannels`, because the channel bridge builds its `InputSanitizer` by value and only a bridge rebuild picks up the new settings. |

### Web / browser / media / canvas / TTS

| Field | Class | Meaning |
|---|---|---|
| `web` | R | Web tools config (search + fetch). Restart-required: `WebToolsContext` is built once at boot and the search / fetch engines keep their own copies of the provider, SSRF allowlist, size cap, timeout and cache TTL, with no rebuild path. |
| `browser` | R | Browser automation config — the `BrowserManager` captures it by value at boot with no rebuild path, so a change needs a restart. |
| `media` | R | Media-understanding config — `MediaEngine` captures it by value at boot with no rebuild path, so a change needs a restart. |
| `capabilities` | R | Capability routing config — folded into `MediaEngine` and `MediaDriverCache` at boot; same restart contract as `media`. |
| `links` | N | Link-understanding config. |
| `canvas` | R | Canvas (A2UI) config. |
| `tts` | R | Text-to-speech config — captured in `TtsEngine`, which `boot.rs` builds once from `config.tts.clone()` with no rebuild path, the same shape as `media` and `browser` above. Covers `provider`, `max_text_length`, `timeout_secs` and the `[tts.openai]` / `[tts.elevenlabs]` / `[tts.google]` / `[tts.custom]` blocks. |
| `tts.enabled` | N | Re-read per turn by the agent loop, at the call sites that decide whether to lend the `TtsEngine`. |
| `tts.output_format` | N | Re-read per turn by `tool_text_to_speech`, through `LoopOptions.tts_config`. Carved out of the restart-required half deliberately: the tool reads it from the live `[tts]` per call, so **N** is the honest classification — classified R it would report a restart for an edit that is already effective on the next call, and the restart-only plan would not be swapped, leaving the value resolving to its boot-time value (#8272). |
| `tts.provider` | N | Read per call by `tool_text_to_speech` off the turn's live `[tts]`, which is also what makes it apply at all on a deployment running the shipped `enabled = false` default (#8296). A pinned provider that turns out not to be configured for text-to-speech degrades to capability detection rather than failing the call. |
| `tts.google` | N | `voice` / `language_code` / `speaking_rate` / `pitch`, read per call on the media-driver path whenever the driver that will serve the request is Google. Same move as `tts.provider`: off the engine handle, onto the live section. |
| `tts.elevenlabs.output_format` | N | The #6116 provider query parameter, read per call when the tool omits `format`. The rest of `[tts.elevenlabs]` — `voice_id`, `model_id`, `stability`, `similarity_boost` — still only reaches a provider through `TtsEngine` and stays part of the section's **R** half. |

### Notifications / inbox / observability

| Field | Class | Meaning |
|---|---|---|
| `notification` | N | Notification-engine config for alerts and task state. |
| `usage_footer` | H | Usage footer mode (what to show after each response). |
| `usage` | N | Retention horizon for the `usage_events` table; the daily metering sweep reads it live, so a change is in force on the next sweep. |
| `inbox` | R | File-based input inbox config. |
| `audit` | R | Audit log config. |
| `telemetry` | R | OpenTelemetry + Prometheus config. |
| `health_check` | R | Health-check config. |
| `heartbeat` | R | Heartbeat-monitor global defaults. |
| `prompt_intelligence` | R | Prompt-intelligence (versioning + A/B) config. |
| `task_board` | N | Shared task-board knobs. The sweeper re-reads `claim_ttl_secs` / `sweep_interval_secs` / `max_retries` on every tick, and the same tick re-reads `pending_grace_secs` / `wake_backoff_max_secs` for the delivery reconcile; `assignee_wake` is read per task post. All six take effect without a restart. |
| `background` | R | Background autonomous-loop executor knobs. |

### Proxy / runtime / paths / misc

| Field | Class | Meaning |
|---|---|---|
| `proxy` | H | HTTP proxy for outbound connections — re-exports env + flushes driver cache. |
| `log_level` | H* | Tracing filter (`*` = HotReload only when a log reloader is installed; otherwise R — see "Conditional" above). |
| `language` | N | CLI/message locale (effective on next message). |
| `mode` | R | Kernel operating mode (stable / default / dev). Restart-required: Stable mode freezes the skill registry at boot and there is no unfreeze, so a reload could only half-apply a switch. |
| `home_dir` | R | LibreFang home directory. |
| `data_dir` | R | Database data directory. |
| `log_dir` | R | Custom log directory. |
| `workspaces_dir` | R | Root directory for agent workspaces. |
| `vault` | R | Credential vault config (key derivation). |
| `config_version` | R | Config schema version for migration. |
| `include` | R | Config include files (deep-merged at load). |
| `reload` | R | The `[reload]` config-hot-reload settings block itself. |
| `strict_config` | R | Refuse to start on unknown config fields (tolerant-mode toggle). |
| `update_channel` | R | CLI update channel (stable / beta / rc). |
| `max_concurrent_bg_llm` | R | Max concurrent background LLM calls across agents. |
| `workflow_stale_timeout_minutes` | R | Stale-workflow recovery threshold on boot. |
| `workflow_default_total_timeout_secs` | R | Default wall-clock timeout for a workflow run. |

## See also

- Source of truth: `crates/librefang-kernel/src/config_reload.rs`
  (`build_reload_plan`, `HotAction`, `classified_reload_fields`).
- Message-history trim cap details:
  [`../architecture/message-history-trimming.md`](../architecture/message-history-trimming.md).
- Per-agent concurrency caps (respawn gotcha):
  [`../architecture/trigger-dispatch-concurrency.md`](../architecture/trigger-dispatch-concurrency.md).
