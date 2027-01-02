# LibreFang Audit — Issue Index

## Status (2026-05-24 cleanup)

Of the 119 tracking items below, **65 are resolved via GitHub issues** and have had their per-finding docs deleted from this directory. The lists below retain the original audit slugs and link only to files still present. To find a resolved finding, search `gh issue list --state closed` by slug or use `git log -- docs/issues/<slug>.md`.

**Active findings (8)** — these `.md` files remain in `docs/issues/`:

| Slug | GitHub Issue |
|---|---|
| `audit-log-cap-only-on-trim-interval` | #5665 |
| `data-layer-rule-clean` | #5666 |
| `i18n-escapeValue-false` | #5561 |
| `phf-generator-old-rand` | #5667 |
| `rustfmt-loses-spaced-paths` | #5664 |
| `two-migrate-crates` | #5668 |
| `wechat-bot-token-prefix-debug-log` | #5543 |
| `workspace-setup-write-all-swallow` | #5585 |

---

**119 tracking items after two rounds of thematic consolidation.** Two independent audits against `/Volumes/Lexar/Workspace/oss/librefang/librefang` @ `087a0481`, each running 10 parallel review agents on 2026-05-18.

Pipeline:
- **Pass 1**: 136 findings produced by per-domain agents.
- **Pass 2**: 86 additional findings from a second sweep.
- **Dedups**: 9 exact duplicates removed across both passes.
- **Round 1 consolidation**: 10 clusters folded 34 sub-findings into 10 representative issues (function-level and cross-file thematic merges).
- **Round 2 consolidation**: 23 clusters folded 65 sub-findings into 23 representative issues (same-domain hygiene roundups).

Filename convention: `{slug}.md`. Severity is captured in each file's `**Severity:**` line.

## Rollup

| Severity | Active |
|---|---|
| Critical | 7 |
| High | 37 |
| Medium | 54 |
| Low | 22 |
| **Total** | **120** |

## Critical

- `ssrf-attachment-urls` — SSRF via attachment URLs in `POST /api/agents/{id}/message`
- `skill-install-path-traversal` — Path traversal in `POST /api/skills/install`
- `state-secret-default-random` — `LIBREFANG_STATE_SECRET` defaults to per-process random key
- `api-error-generic-missing-fluent-key` — 41 endpoints return `"api-error-generic"` literal
- `list-sessions-decode-on-poll` — Dashboard 5s `list_sessions()` decodes full rmp blobs
- `audit-export-401` — Audit export silently 401 since #3620
- `agents-mutation-routes-untested` — ~30 `/api/agents/*` mutation routes have no semantic test

## High

### Auth & secrets
- `auth-callback-no-rate-limit` — `/api/auth/callback` not in auth rate-limit allowlist
- `dashboard-login-logs-phc-hash` — `dashboard_login` logs Argon2id PHC on legacy upgrade
- `github-copilot-oauth-unauthenticated` — `/api/providers/github-copilot/oauth/*` unauthenticated
- `write-secret-env-toctou` — `write_secret_env` TOCTOU before chmod 0600

### API attack surface
- `migrate-arbitrary-paths` — `POST /api/migrate` accepts arbitrary paths
- `install-deps-rce-admin` — `POST /api/hands/{id}/install-deps` RCE-for-Admin
- `webhook-create-no-ssrf-check` — Webhook create/update lacks SSRF blocklist
- `require-auth-for-reads-false-leak` — `require_auth_for_reads = Some(false)` leaks on non-loopback

### Error handling
- `agent-not-found-returns-500` — Session/model handlers return 500 on `AgentNotFound`
- `rusqlite-errors-leak` — Raw `rusqlite` errors propagate to clients
- `audit-export-malformed-json` — `audit_export` can produce malformed JSON

### Performance
- `memory-recall-n+1-update` — N+1 UPDATE in memory recall
- `dashboard-snapshot-no-cache` — `dashboard_snapshot_inner` re-enriches every 5s
- `tool-calls-deque-unbounded` — `record_tool_calls` deque grows unbounded when limit disabled
- `blocking-fs-on-executor` — Blocking `std::fs` on axum executor
- `budget-ranking-deep-clone` — `agent_budget_ranking` deep-clones every `AgentEntry`

### Architecture
- `kernel-depends-on-extensions` — Kernel depends on extensions (contradicts CLAUDE.md)
- `openapi-paths-incomplete` — OpenAPI `paths(...)` missing 76+ handlers
- `config-reload-coverage` — `build_reload_plan` covers 40/100 fields

### Test coverage
- `integration-tests-mock-router` — 32/42 integration tests use mock router
- `trigger-concurrency-no-e2e` — Trigger concurrency caps lack end-to-end test
- `prompt-determinism-test-gap` — Only OpenAI has prompt-determinism test

### CI / hooks
- [rustfmt-loses-spaced-paths](rustfmt-loses-spaced-paths.md) — `pre-commit` rustfmt loses files with spaces

### Dashboard
- `rel-noopener-mixed` — Mixed `rel` on `target="_blank"`
- `session-sse-withcredentials` — SSE uses `withCredentials` with Bearer auth

### LLM driver & MCP
- `driver-blocking-fs-read` — Blocking `std::fs::read` in driver image paths
- `pooled-driver-no-invalidate` — `PooledDriver` doesn't invalidate rate-limited key

### Secrets (Pass 2)
- `oauth-refresh-error-body-token-leak` — OAuth refresh endpoint logs full token-endpoint response body
- `oauth-tokens-derive-debug-serialize` — `OAuthTokens` derives `Debug`+`Serialize` over raw `String` tokens

### Sandbox & concurrency isolation (Pass 2)
- `shell-meta-double-quote-bypass` — Shell-metacharacter denylist bypassed by `"$(...)"` / backticks in double quotes
- `channel-bridge-bypasses-lane-semaphore` — Channel bridge dispatch bypasses `Lane::Trigger`, spawn rate unbounded

### Data integrity (Pass 2)
- `sqlite-file-permissions` — SQLite DB files created world-readable (no `chmod 0600`)
- `agent-cascade-delete-missing-tables` — Agent delete cascade misses 8 `agent_id`-keyed tables (paired_devices replay)

### DoS (Pass 2)
- `upload-route-bypasses-body-limit` — Upload route mounted before `RequestBodyLimitLayer`, buffers full body to RAM
- `trigger-engine-no-per-agent-cap` — `TriggerEngine::register` lacks per-agent cap

### Input validation (Pass 2)
- `comms-send-impersonation` — `/api/comms/send` trusts caller-supplied `from_agent_id` (impersonation)

## Medium

### Auth & secrets
- `set-provider-key-arbitrary-names` — `set_provider_key` accepts arbitrary names
- `mcp-callback-empty-code` — MCP callback doesn't reject empty `code`
- `sessions-json-plaintext` — `sessions.json` plaintext at rest
- `logout-no-secure-cookie` — `dashboard_logout` no `Secure` over plain HTTP
- `caller-fingerprint-anon-constant` — `caller_fingerprint(&None)` is constant

### API attack surface
- `react-asset-spa-fallback-phish` — `react_asset` SPA fallback amplifies phishing

### Concurrency
- `cost-reservation-not-atomic` — `CostReservationLedger` not atomic
- `trigger-dispatch-two-snapshots` — Trigger dispatch reads manifest twice
- `session-mode-override-clamped` — Per-trigger `New` clamped by manifest

### Error handling
- `spawn-connect-mcp-swallows-panic` — `tokio::spawn(connect_mcp_servers)` swallows panics

### Performance
- `file-read-tracker-leak` — `file_read_tracker` never reclaims dead sessions

### Architecture
- `hot-reload-docs-scattered` — Hot-reload semantics scattered across docs
- `install-integration-extension-result` — `install_integration` leaks `ExtensionResult`

### Test coverage
- `trigger-test-fixed-sleep` — Trigger test uses 150ms fixed sleep

### LLM driver & MCP
- `roundrobin-index-desync` — RoundRobin index desync after hot-reload
- `drivercache-defaulthasher` — `DriverCache::cache_key` collision risk
- `parse-tool-args-brace-counter` — `parse_tool_args` mishandles JSON escapes

### Dashboard
- `notification-menu-no-keyboard` — NotificationCenter no keyboard nav
- [i18n-escapeValue-false](i18n-escapeValue-false.md) — i18n `escapeValue: false` + `dangerouslySetInnerHTML`

### CI / hooks
- `guard-bash-safety-missing-lib` — `guard-bash-safety.sh` silent on missing lib

### Auth & secrets (Pass 2)
- `x-forwarded-proto-trusted-proxies` — `X-Forwarded-Proto` honored without trusted-proxy check → `Secure` cookie downgrade
- `login-prefix-match` — `/api/auth/login` allowlist prefix without trailing slash
- `driverconfig-api-key-serialize` — `DriverConfig::api_key` Serialize-derives plaintext
- [wechat-bot-token-prefix-debug-log](wechat-bot-token-prefix-debug-log.md) — WeChat bot-token prefix (10 chars) logged at `debug!`

### Sandbox (Pass 2)
- `docker-network-cap-add-allowlist` — Docker `--network` / `--cap-add` not allowlisted
- `plugin-archive-sha-per-hook` — Plugin install: integrity SHA per-hook, not per-archive

### Concurrency (Pass 2)
- `cron-prune-lock-across-llm-await` — Cron prune guard held across LLM `try_summarize_trim().await`
- `trace-store-blocking-mutex-on-tokio` — `TraceStore::insert` holds std mutex across SQLite I/O on tokio worker
- `workflow-path-drops-lane-permit` — Workflow path drops `Lane::Trigger` permit before spawn

### Panic / error handling (Pass 2)
- `metering-token-overflow` — Metering token-count overflow on adversarial LLM response (`cache_read + cache_creation`)
- [workspace-setup-write-all-swallow](workspace-setup-write-all-swallow.md) — Agent identity bootstrap silently swallows `write_all` failures

### Data integrity (Pass 2)
- `cleanup-orphan-sessions-format-sql` — `cleanup_orphan_sessions` uses `format!` instead of parameter binding
- `prompt-store-second-pool-no-fk` — `PromptStore::new_with_path` opens second pool without `foreign_keys=ON`
- `migration-ladder-partial-upgrade-hazard` — Migration ladder commits per step → partial upgrade hazard
- `sessions-missing-index` — `sessions.agent_id` lacks independent index; hot paths scan
- `json-text-silent-parse-fallback` — JSON-in-TEXT columns silently swallow parse failures

### DoS (Pass 2)
- `regex-cache-unbounded` — Router regex compile cache unbounded
- `pii-filter-regex-no-size-cap` — `PiiFilter::new` compiles operator regex without `size_limit`
- `channel-rate-limiter-buckets-unbounded` — Channel rate-limiter `buckets` DashMap entries never evicted
- `active-sessions-unbounded` — `active_sessions` HashMap pruned only on WS upgrade

### Supply chain (Pass 2)
- `serde-yaml-unmaintained` — `serde_yaml 0.9.34+deprecated` (RUSTSEC-2024-0320, archived)
- `imap-2-old-nom-base64` — `imap 2.x` drags in `nom 5.1.3` + `base64 0.13.1`
- `whatsapp-gateway-set-var-bypass-lock` — `whatsapp_gateway.rs` writes env var bypassing `secrets_env::ENV_WRITE_LOCK`

### Input validation (Pass 2)
- `message-byte-vs-char-cap` — `MAX_MESSAGE_SIZE` is byte length → CJK users rejected at ~1/3 char budget
- `wire-message-other-variant-silent` — `WireMessage*` `#[serde(other)]` drops unknown variants silently
- `session-mode-deserialize-fallback` — `SessionMode` deserialization fallback hides typo
- `agent-list-limit-none-unbounded` — `AgentListQuery` `limit=None` returns full unpaginated list
- `prompt-version-system-prompt-no-cap` — `PromptVersion` accepts unbounded `system_prompt`, client-supplied `is_active`
- `check-json-depth-unused` — `check_json_depth` defined but never called from any route

### Kernel orchestration (Pass 2)
- `warn-missed-fires-only-one-catchup` — `warn_missed_fires` logs N but fires only 1 catch-up
- `trigger-new-session-non-deterministic` — Trigger `New`-mode SessionId is random UUID, no log correlation
- `safe-trim-messages-session-copy-no-repair` — `safe_trim_messages` skips repair on `session_messages`
- `cron-channel-name-not-reserved` — `cron`/`autonomous`/`webui` reserved names not validated at channel ingress
- `workflow-skip-per-agent-semaphore` — Workflow path skips per-agent semaphore unconditionally

## Low

### Auth & secrets
- `oidc-callback-email-info-log` — OIDC callback logs email at INFO

### API attack surface
- `registry-content-abs-path-leak` — Registry content response leaks home dir

### Concurrency
- `agent-concurrency-get-then-insert` — `agent_concurrency_for` get-then-insert
- `mqtt-task-not-tracked` — process-manager readers detached + `held_locks` `RefCell` (MQTT half resolved by removing the adapter)

### Performance
- `jwks-cache-no-reload-evict` — JWKS cache no eviction on config reload
- `extract-text-content-allocs` — `extract_text_content` allocates per save

### Architecture
- [two-migrate-crates](two-migrate-crates.md) — Two unrelated `*-migrate` crates

### Test coverage
- `dashboard-e2e-thin` — Dashboard E2E 56-line single file

### LLM driver & MCP
- `mcp-args-no-schema-check` — MCP tool args not validated against schema

### Dashboard
- [data-layer-rule-clean](data-layer-rule-clean.md) — Data layer rule upheld (baseline)

### CI / hooks
- `commit-msg-attribution-regex` — `commit-msg` regex misses zero-space variant

### Auth & secrets (Pass 2)
- `react-asset-path-traversal` — `webchat::react_asset` path-traversal check is substring-only
- `vault-key-env-overrides-keyring` — `LIBREFANG_VAULT_KEY` env silently overrides OS keyring
- `provider-api-keys-no-boot-validation` — `provider_api_keys` env vars not validated at boot

### Sandbox (Pass 2)
- `docker-container-name-collisions` — Docker container-name sanitization collides agent IDs

### Concurrency (Pass 2)
- `publish-event-depth-and-held-locks` — Trigger spawn lacks `held_agent_locks` re-entrance contract test

### Panic / error handling (Pass 2)
- `openai-compat-token-add-overflow` — `openai_compat` `total_tokens` addition not `saturating`

### DoS (Pass 2)
- `bulk-with-capacity-no-validate` — Bulk handlers `Vec::with_capacity(req.ids.len())` without `validate_bulk_size`
- [audit-log-cap-only-on-trim-interval](audit-log-cap-only-on-trim-interval.md) — `AuditLog::record` caps only on `trim_interval` (default 1h)

### Supply chain (Pass 2)
- [phf-generator-old-rand](phf-generator-old-rand.md) — `phf_generator 0.8` pins `rand 0.7.3` (ecosystem fragmentation)

### Input validation (Pass 2)
- `comms-send-no-audit-log` — `comms_send` cross-agent send not in hash-chained audit log

### Kernel orchestration (Pass 2)
- `silent-marker-substring-match` — `[SILENT]` marker uses substring match; user paste can trigger drop

---

## Triage order

### Pass 1 priority (unchanged)
1. **api-error-generic-missing-fluent-key** (one-liner per locale, restores diagnostics for 41 endpoints)
2. **ssrf-attachment-urls** + **skill-install-path-traversal** (concrete exploit paths)
3. **state-secret-default-random** (silently breaks multi-replica)
4. **list-sessions-decode-on-poll** + **audit-export-401** (single-line fixes, immediate user impact)
5. **write-secret-env-toctou** + **dashboard-login-logs-phc-hash** (secret hygiene)
6. **openapi-paths-incomplete** + **config-reload-coverage** (reflection tests block whole classes of regressions)

### Pass 2 additions — priority

7. **oauth-refresh-error-body-token-leak** + **oauth-tokens-derive-debug-serialize** — OAuth token plaintext in logs / `Debug`+`Serialize` (broad credential leak)
8. **sqlite-file-permissions** — SQLite DB file permissions (one-line fix, large blast radius on shared hosts)
9. **agent-cascade-delete-missing-tables** — agent cascade-delete misses `paired_devices` (bearer-token replay against deleted agents)
10. **comms-send-impersonation** — `/api/comms/send` agent impersonation (privilege boundary)
11. **shell-meta-double-quote-bypass** — shell-metacharacter double-quote bypass (allowlist mode regression)
12. **channel-bridge-bypasses-lane-semaphore** — channel bridge bypass of `Lane::Trigger` (DoS amplifier)
13. **upload-route-bypasses-body-limit** — upload route body-limit bypass (trivial RAM exhaustion for any authed user)
14. **trigger-engine-no-per-agent-cap** — trigger registration cap missing (DoS at manifest layer)

