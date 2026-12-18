---
title: "LibreFang 2026.12.18 Released"
published: true
description: "LibreFang v2026.12.18 release notes — open-source Agent OS built in Rust"
tags: rust, ai, opensource, release
canonical_url: https://github.com/librefang/librefang/releases/tag/v2026.12.18
cover_image: https://raw.githubusercontent.com/librefang/librefang/main/public/assets/logo.png
---

# LibreFang 2026.12.18 Released

We're excited to announce **LibreFang v2026.12.18**! Here's what's new:

_95 PRs from 4 contributors since v2026.11.11._

### Added

- The Skills drawer now renders the skill version store's real history: every recorded write to a skill — create, evolve, patch, rollback, install/uninstall, delete, supporting-file changes and restores themselves — as a newest-first list with the stored timestamp, author and labelled `change_source`, each row expandable to the snapshot's `skill.toml` and prompt context.
  Restore writes a snapshot's files back over the skill's current ones after a destructive confirmation that names the version about to be applied; the restore itself is recorded as a new history entry, so the list keeps the evidence of what replaced what.
  The change-source labels come from a new closed `skills.change_source` map (verbatim fallback for tokens the dashboard does not know), and the store-backed list is shown first and the file-based `.evolution.json` list remains as a fallback when a legacy skill has no stored rows; only store rows can be restored. (#8831, #8622, #8021) (@DaBlitzStein)
- Skills now keep a version history, so an operator can see how a skill's `skill.toml` and `prompt_context.md` changed over time and put a prior state back.
  Every mutation surface records: the dashboard's evolve endpoints (create / update / patch / rollback / delete / supporting-file writes), the agent-facing `skill_evolve_*` tools, the skill-workshop approve and background-reviewer paths, and install/uninstall.
  Each row names the operation (`change_source`) and the surface that made it (`author`, e.g. a user name, `agent:<id>` or `reviewer:agent:<id>`), so the history distinguishes an interactive edit from an automated one.
  `GET /api/skills/{name}/history` lists snapshots newest-first (default 30, max 200) and `POST /api/skills/{name}/history/{version_id}/restore` writes a snapshot's `skill.toml` + `prompt_context.md` back under the same per-skill lock as every other mutation and records the restore as its own snapshot.
  Retention is 50 content rows per skill plus a separate cap of 50 event rows (restores, file writes and removals), trimmed on insert in the same transaction; identical `(manifest, prompt, source)` re-writes dedupe, while `restore`, `file-write` and `file-remove` always record — their row is the event.
  v1 keys history by skill name alone and covers the global `~/.librefang/skills/` root: hand-scoped and workspace skills are not recorded yet, and neither are CLI/TUI writes that bypass the daemon.
  Snapshot storage is `skill_versions`, created by `migrate_v66` — main owns v65 for the per-session reasoning override, so this step lands after it and the ladder stays contiguous. (#8831, #8622, #8021) (@DaBlitzStein)
- Keenable is available as a `web_search` provider (`provider = "keenable"`), and works without an API key through its key-free endpoint.
  In `auto` mode it is only tried when `KEENABLE_API_KEY` is set, so existing setups keep their current provider order. (#8697) (@KGKallasmaa)
- A turn that spends its whole iteration budget on tool calls now ends with a short status report from the model (what it did, what is left, what failed) followed by the cut-off notice, instead of the notice alone.
  The cap exit runs after the model's last call, so no prompt rule could produce that reply; the loop now makes exactly one tools-disabled completion for it. (#8861) (@houko)
- `[proactive_memory] recall_unowned_memories = true` in an agent's `agent.toml` lets a channel turn recall that agent's memories that have no owner, such as ones written from the dashboard, a REST call, the MCP bridge or an import, or before #5647 started recording the sender.
  Without it a single-user agent behaved as if it had forgotten things on Telegram that it still knew in the dashboard, because recall on a turn with a sender matched the owner exactly and a row without one never matched.
  Memories that belong to another sender stay hidden either way, and the default is unchanged, because on an agent shared by several people an unowned memory may have been written on anyone's behalf. (#8711) (@houko)
- The dashboard ships a complete Spanish (Spain) catalog and both language pickers expose it; key parity, plural forms and interpolation placeholders are covered by the existing i18n checks. (#8738) (@DaBlitzStein)
- The terminal UI ships a complete Spanish (Spain) catalog, selected by `language = "es"` or the system locale, with the same message set and placeables as English. (#8739) (@DaBlitzStein)
- A content-addressed artifact store records every version of a session file, keeps bytes once across sessions and prunes by retention without deleting blobs still referenced. (#8743) (@DaBlitzStein)
- The dashboard gains a read-only Context Engine page covering health, engine chain, hook metrics, traces, configuration and sandbox policy. (#8746) (@DaBlitzStein)
- Record the conversation-surface reference analysis for block 4, with a verified LibreFang baseline and the operator decisions that must be settled before implementation. (#8797) (@DaBlitzStein)
- Add an `ask` MCP taint policy action that routes a would-be blocked outbound call to the human approval queue instead of refusing it.
  The approval is bound to the SHA-256 of the exact arguments and consumed by the single resumed call, so it authorizes that one call only and re-prompts if the arguments change.
  The request, audit row and notification carry a tool name, rule id, a length-only value redaction and the arguments hash; the displayed JSON path keeps plain field names (including known credential key names such as `api-key`) and masks any credential-looking or non-identifier key segment as `••••`.
  Deny and timeout keep the taint violation text and add `TAINT_APPROVAL_DENIED` / `TAINT_APPROVAL_TIMEOUT` (#8816) (@nevgenov)
- Extend the `ask` taint action to the runtime egress sinks that already blocked outbound data — `web_fetch` / `web_fetch_to_file` (URL, body, headers), `channel_send` / `channel_dm` (message, subject, poll question, options, explanation), `agent_send`, `agent_spawn` and A2A send — through one egress boundary instead of a per-call-site constant.
  (An A2A URL resolved from `agent_name` is checked but never asked about: it is derived, not an argument the operator approves.)
  Configure it with `[taint_policy.tools.<tool>] default = "scan" | "ask" | "skip"`: `scan` keeps the historical hard block, so an empty table changes nothing, `ask` queues a one-shot human approval bound to the SHA-256 of the exact arguments, and `skip` bypasses the check.
  The approval request, audit row and notification carry the tool name, JSON path, rule id, a length-only redaction and the args hash — never the value; a credential-shaped header name is masked in the displayed path.
  `shell_exec` stays a hard block on purpose: its sink guards against prompt injection, where a human "approve" is the attacker's success condition (#8817, #8885) (@nevgenov)
- Add the durable per-conversation turn queue: a message sent while the agent is already working on that conversation now waits in SQLite instead of parking on the kernel's per-session lock, and the answer says so immediately with an admission id (#8849, #8887) (@DaBlitzStein).

  - Migration 68 adds `turn_queue` and `turn_queue_pauses`; `TurnQueueStore` owns enqueue, FIFO lane reads, claim-next under an `Immediate` transaction, discard, per-lane pause, and boot recovery that rewrites interrupted in-flight turns to `lost` for an explicit discard. Both tables join the agent-delete cascade.
  - The gate sits in both dispatch funnels before the serialization lock is taken; a runner drains the lane once the conversation is free, under a task-local bypass so its own turn cannot re-queue itself. Re-entrant dispatches proceed as before.
  - Operator surface: `GET/POST/DELETE /api/agents/{id}/queue…` (list, discard, pause, resume) and a strip above the composer that lists waiting turns, exposes discard, holds the lane, and reports a turn interrupted by a restart.
- A `[schedule.periodic]` or `[schedule.continuous]` loop in `agent.toml` can now name the person its turns run as with `peer_id`, the way a cron job created from a chat runs as its creator.
  Without it the loop's turns run as the agent itself, so everything an autonomous loop memorized was filed under the agent's own id and never came back when its owner talked to it through a channel.
  Leaving `peer_id` out keeps the old behaviour. (#8872) (@houko)

### Fixed

- The Chat session tab strip now carries the tab semantics its `role="tablist"` promised: every tab links to the message panel via `aria-controls` and a `role="tabpanel"` with `aria-labelledby`, the arrow keys and Home/End move the selection with a roving tabindex, the new-session button sits outside the tablist, and the close button keeps a 24 px hit target while staying out of the tab order.
  (#8606, #8597) (@DaBlitzStein)
- A fallback model now resolves its own reasoning policy from the catalog instead of inheriting the primary model's, so a failover cannot send a level the fallback does not support.
  The policy lookup is scoped to the provider: a provider the catalog never heard of is undeclared rather than borrowing a same-id entry from another vendor, and provider aliases such as `codex` resolve to their canonical entry.
  `thinking: false` in a request frame now beats a session effort pin, matching the documented precedence.
  Undeclared models coerce to the four classic levels (`medium`/`minimal` to `low`, `xhigh` to `high`); this is a change from the released behaviour, which passed the token through verbatim.
  Effort declarations are validated at API and runtime ingress, request tokens are trimmed and ASCII-lowercased, and a declaration whose tokens are all invalid is treated as inherit while an explicit empty set still means budget-controlled.
  The dashboard keeps an operator's effort overrides when saving a model and stops sending `thinking` until the toggle is touched (#8616) (@DaBlitzStein).
- Dashboard and API uploads of a text file or PDF now put the `[File: …] saved to …` marker before the inlined body, as channel attachments already do.
  Behind a body of up to 200K characters the on-disk path sat where a model stops reading, so agents worked from the truncated inline copy instead of the file. (#8858) (@houko)
- The boot-time default LLM driver resolved `base_url` only from `[default_model]` and `[provider_urls]`, so a provider declared in `~/.librefang/providers/<id>.toml` — the file the dashboard writes — failed at boot with "has API key but no base_url configured" and silently fell back to auto-detect.
  Boot now resolves the endpoint and the credential environment variable from the same provider catalog the per-turn path uses, with explicit `[default_model]` and `[provider_urls]` entries still winning; operator-explicit `[provider_api_keys]` and `[auth_profiles]` entries keep their precedence. (#8663) (@DaBlitzStein)
- The MCP server form now has manual OAuth fields (authorization URL, token URL, client ID, client-secret env var name and scopes) for servers whose OAuth metadata cannot be discovered, so such a server no longer needs a hand-edited `[mcp_servers.oauth]` block in `config.toml`.
  The MCP list and detail routes now return the `oauth` block, and `PUT /api/mcp/servers/{name}` treats an absent `oauth` key as unchanged, so editing any other field no longer silently deletes a configured block.
  An explicit `"oauth": null` clears it. (#8670, #8708, #8897) (@GQAdonis)
- A tool approval resolved after a turn with no channel (the REST `POST /api/agents/{id}/message` path, and also cron, trigger, `agent_send` and ACP turns) now wakes the agent in the originating session and persists the continuation, instead of leaving the result as a stalled `waiting_approval` with no follow-up.
  The wake is skipped when that session no longer exists or belongs to another agent, so a deleted session is not recreated just to hold the continuation (#8709, #8829) (@DaBlitzStein)
- Cron jobs created with the `/schedule add` chat command now record the creating sender as the job's `peer_id`, and `/schedule run` and the dashboard's "Run now" both replay a job as a real fire — same owner, same session rule — so the episodic rows a scheduled or manually triggered run writes no longer land as `NULL` and stay invisible to peer-scoped recall.
  The scheduled tick has threaded the owner since #5773 — `cron_create` / `schedule_create` take it from the creating turn's `sender_id` and `cron_tick` puts it in the fire's `SenderContext` — but the slash command dropped a sender it already had, nothing covered the chain, and the two manual paths replayed turns with neither a sender nor a session override, so one job could write rows under its owner on schedule and under nobody by hand.
  Because a replay now attributes its rows to the job's owner, a job that declares a `peer_id` may only be replayed from a channel by that same sender — a message whose adapter resolved no identity is refused rather than treated as an operator, which is why the kernel takes an explicit caller kind instead of an optional id; `/schedule del` and `/schedule list` stay unrestricted, since deleting a job writes no memory in anyone's name.
  The owner reaches agent turns only: a workflow schedule still records `peer_id` without passing it to its steps, which is tracked in #8875 (#8871) (@nevgenov)
- `apply_patch` now understands the `@name` form of a named workspace that `TOOLS.md` advertises to every agent.
  Its paths live in the patch body (`*** Add File:`, `*** Update File:`, `*** Delete File:`, `*** Update File: old -> new`) rather than in a path argument, so the `ALIAS_PATH_KEYS` rewrite #8074 added at the dispatch boundary could not reach it: an agent that patched `@vault/note.md` was told `1 added` while the file landed in `<agent-workspace>/@vault/note.md`, and the vault copy never changed.
  The parsed `PatchOp`s are expanded in the dispatch arm, before the read-only pre-check and before `apply_patch_ext`, so the denial of a read-only target stays a denial of the whole patch — expanding inside the tool left that pre-check reading raw header text, and the per-operation check downstream turned it into a partial apply with the writable half already written.
  Rewriting the raw patch text was not an option: a `+*** Add File: x` line inside a hunk is a `new_line`, not an operation, and a `+@vault/y` line is meant to stay literal.
  An unknown alias names the aliases the agent declared and points at the absolute-path form for a file whose own name starts with `@`; an alias target that names a directory — by spelling (`@name`, `@name/`, `@name/.`, `@name/sub/`) or because the path it resolves to already exists as one — is rejected with that diagnostic instead of surfacing `File exists` from the filesystem.
  An `@name` rename now needs an absolute or `@name/...` destination: a relative one resolves against the agent workspace, so the file left the share and reappeared in the agent's own directory with a success response.
  The same table also gains the two workspace-path arguments it was missing, `media_transcribe.out_path` and `speech_to_text.path`, and now supports a tool with more than one path: expanding only the input of a transcription while its destination stayed relative wrote the transcript into the agent workspace and reported success.
  The transcript destination carries the same read-only prefix check as `file_write`, since the assistant may read its input from a read-only mount and the destination is opened with `truncate`.
  An agent with no named workspaces keeps the old behavior — a leading `@` is a filename character (#8745) (@nevgenov)
- The per-turn prompt-cache metric no longer flatters itself: `TokenUsage::cache_hit_ratio` divides `cache_read_input_tokens` by the whole prompt instead of by the cache buckets (`cache_read + cache_creation`), so the uncached remainder counts.
  The old denominator made the ratio collapse to `1.0` on every provider that reports cache reads but never cache writes — OpenAI-compatible drivers hardcode `cache_creation_input_tokens: 0`, which turned a 30 % hit rate into "100 % cached" in the `prompt cache metrics for turn` log line.
  On the normalized Anthropic shape the same bug overstated the ratio (`0.875` instead of `0.70`).
  `None` still means "no ratio to report": caching wasn't active at all, the prompt size is unknown, or the provider's cache buckets sum past the prompt it was given — the last case is not clamped to `1.0`, because that would dress a broken invariant up as a perfect hit.
  The dashboard's auto-dream cache row now derives the same ratio from `input_tokens`, and refuses the same malformed payloads instead of rendering a percentage above 100.
  (#8753, #8752) (@nevgenov)
- The per-turn `prompt cache metrics` line is now emitted for every turn that finishes through the loop's exit paths, in both the streaming and the non-streaming loop, not only when the turn reached the normal end-turn path.
  Capped turns, continuation-truncated turns, interrupted turns, silent turns (no-reply, cascade-leak, progress-leak) and turns that fail on a provider, tool or content-filter error previously wrote no line at all, so a per-agent hit-rate trend silently omitted exactly the turns an operator opens the log to diagnose; the streaming half mattered most, because channel bots stream.
  The event moved into `log_cache_metrics`, and its `outcome` field says how the turn ended (`completed`, `max_iterations`, `max_continuation`, `silent`, `repeated_tool_failures`, `content_filtered`, `circuit_break`, `error`), so the new rows can be filtered out of a trend that used to cover completed turns only; the label comes from the same `classify_ok_outcome` / `classify_error_reason` pair that feeds `librefang_agent_loop_exits_total`.
  Telling a continuation-truncated turn apart from a completed one needed a flag on `AgentLoopResult` (`truncated_by_continuation`), because the reply is otherwise an ordinary `Ok` — the same shape `hit_iteration_cap` already had for the tool-loop budget.
  ⚠️ `librefang_agent_loop_exits_total` shares that classifier, so its `reason` labels move as well: interrupted and silent turns are now counted as `reason="silent"` and continuation-truncated turns as `reason="max_continuation"`, where all of them used to be folded into `reason="completed"`.
  Dashboards, alerts and quotas keyed on `reason="completed"` will show a level shift of that size from the first turn after the upgrade, and queries that want the old bucket need to widen to `completed|silent|max_continuation`.
  It stays silent when a turn reported no tokens at all — a failure before the first model call, or a driver that does not report usage.
  One exit stays unaccounted for and is documented rather than claimed away: an `Err` that escapes through `?` (context assembly mid-turn, and the session saves on the silent paths) carries usage but writes no line.
  (#8754) (@nevgenov)
- The Nextcloud Talk sidecar now identifies senders by their Talk `actorId` instead of the room token and classifies 1-to-1 rooms as DMs from the Talk room type, so `channel_dm` can resolve a member's 1-to-1 room and group messages carry the room roster for `channel_members`.
  Per-room `lastKnownMessageId` watermarks are persisted under `$LIBREFANG_HOME/sidecar-state/`, so a supervisor respawn no longer replays each room's recent history as fresh inbound.
  Files and voice messages shared into a room are forwarded as media content, outbound file sends are uploaded to the bot's DAV folder and shared into the room, and idle long-poll timeouts are treated as empty polls instead of transport errors (#8834, #8770) (@j5bart)
- Async delegation results now reach the operator on a daemon that runs more than one adapter of the same channel type.
  The forward that delivers them issued `send_channel_message("<type>", …)` with no account, so on such a daemon it was rejected as ambiguous ("N registered adapters share that channel type").
  Both call sites log that error and move on, leaving the result inside the delegating agent's session — indistinguishable from a lost task.
  The agent's home sidecar instance is now passed as the send's `account_id`, which is what `resolve_channel_adapter` matches against `adapter.name()`.
  The turn's own `SenderContext.account_id` is deliberately left empty, so the cross-account guard keeps no-opping for turns that arrived from nowhere.
  (#8772) (@nevgenov)
- A completed delegation now forwards its result through the adapter the conversation arrived on, not the agent's home adapter, and the wake-idle path has the coverage the mid-turn one already had.
  The async-task entry carried only `chat_id`, so a task created in one bot's conversation was delivered by whichever adapter the agent counted as home — a different sender in the same group, or `chat not found` when that bot was not a member.
  The entry now carries the inbound `sender_account_id`, threaded from `agent_send` through `KernelHandle::send_to_agent_async_tracked` and `register_async_task`; the forward prefers it and falls back to the home instance for workflows, background processes and callerless sends, which have no inbound account.
  Reaching the wake-idle branch needs an idle agent, so it had no test at all: the forward there could be reverted to the channel-typed send — the regression this series started from — with the whole suite green.
  A mocked-backend test now drives that branch end to end, and a completed task from a sibling bot's conversation is asserted to arrive on that bot.
  A delegation issued *from* a wake-idle turn is the exception: that turn keeps the home channel's context (stamping an account there would switch the cross-account guard on for a turn that arrived from nowhere), so it records no account and forwards through the home adapter.
  (#8791, #8774) (@nevgenov)
- Turns that run with no tool channel — the ephemeral `/btw` path and every caller posting `"ephemeral": true` — used to answer a work request by writing the tool call as text. The leak guard's replacement sentence then told the user to send the request again or to `/reset` the session, though re-sending lands on the identical tool-less path and an ephemeral turn has no session to reset. Such a turn now gets its own sentence, and carries a short note that the tool channel is off, so the model answers in text or points the user at the main chat instead of writing a call it cannot make. (#8781) (@nevgenov)
- Read the pnpm audit JSON report from both streams, so a clean report that arrives on stderr is not counted as a dependency issue (#8789, #8828) (@DaBlitzStein)
- Record every loop-guard decision (warn, block, circuit break) with the agent, session, tool and reason, so a warned, skipped or cut turn can be reconstructed. (#8800) (@DaBlitzStein)
- `GET /api/agents/{id}` now reports `injected_footprint_tokens` from the tools a request actually carries: with lazy tool loading on, that is the always-native subset, not the full granted catalog, which overstated the per-request overhead several-fold.
  The catalog figure is still available as `injected_footprint_tokens_eager`, next to `lazy_tools`, `tools_granted` and `tools_in_request`. (#8860) (@houko)
- `file_read` now says what can read a file instead of dead-ending on it.
  For non-UTF-8 content the error names the format and size, states that this tool reads text only, and points at a reader that handles the format — but only one the turn actually has, since `mcp_office_tools_pdf_read` exists only where the operator installed that MCP server, and naming it to everyone else is the same dead end one step later.
  When no such tool is present the message describes the format generically instead of naming one: "a PDF is not text — use a PDF or office-document reader if this deployment has one".
  The old message was `Invalid parameter 'path': File '…' contains non-UTF-8 content: …`, which reads as "this path is unreadable": an agent retried the same call or told the user it had no access, while an MCP document reader was opening the same file.
  Nothing is decoded lossily, because a PDF or a DOCX is a container and replacement characters in front of the model are worse than a refusal.
  An unknown extension is reported as binary, with no tool named. (#8805) (@nevgenov)
- A `channel_send` addressed by sidecar instance name now mirrors into the session the chat is actually stored in.
  On a daemon running several instances of one channel type the instance name is the only address that resolves — a type-only lookup is refused as ambiguous (#8526) — while session scope is derived from the channel *type* on every other path, so hashing the raw argument produced `<instance>:<chat>` and the mirrored message landed in a session no inbound turn ever reads.
  The mirror's owner lookup also matched `channel_type` only, so a name-addressed send found no owner at all and was skipped at `debug` level: the message reached the human and the agent never learned it had sent anything.
  The owner-skip now logs at `warn!`, a named instance resolves to its own `default_agent` rather than a sibling's, and its bindings are matched against the channel type the way inbound dispatch matches them. (#8863) (@nevgenov)
- MCP bootstrap no longer walks the configured servers one at a time under a subsystem-wide mutex: a server whose handshake never completes used to hold that lock for the whole boot, so every server behind it in config order was never dialled at all, and an operator's `POST /api/mcp/servers/{id}/reconnect` parked on the same lock instead of answering.
  Connect, retry and reconnect now take a per-server lock and re-check "already connected" under it, the boot and hot-reload walks dial with bounded concurrency, and a config hot reload keeps the exclusion it needs against a whole-list swap through the write side of a barrier rather than by serialising every server against every other one.
  A server waiting on an OAuth sign-in is reported as `Setup` instead of an error, and a server whose connection was torn down stops reading `Ready`, so the health loop no longer retries what only a human can unblock and `/api/mcp/health` no longer reports a discarded connection as up (#8874, #8864) (@nevgenov)
- A `channel_send` delivery with no text of its own now records a descriptor — `[image]`, `[file: <name>]`, `[poll] <question>` — instead of the raw URL.
  The mirror body is what the model reads back later as "what I sent to this chat", so an uncaptioned image was putting a bare link into the transcript: noise for the reader, and a chat platform's own file URL can embed the bot token (#8705).
  The caption still wins when there is one, because that is what the human actually read. (#8867) (@nevgenov)
- Record a cron job's declared delivery in the target conversation's session, so the next turn in that chat knows what the job published.
  `delivery = { kind = "channel", … }` and every `channel` entry in `delivery_targets` sent the text and left the transcript untouched, so an agent reading the chat saw a conversation that stopped at the last human message and could not tell whether — or what — the scheduler had said in it.
  The record now carries the same `{"mirror_from": …}` envelope the `channel_send` tool already writes for an outbound message, is written only after the send succeeded (a failed target, an `email` / `webhook` / `local_file` target and a `[SILENT]` run record nothing), is deduplicated against an identical mirror in the recent tail (up to 20 messages) since the last turn, and can never turn a delivered message into a failed delivery.
  It takes the agent-then-session lock order without waiting, so a turn running with a `session_id_override` cannot overwrite the record with its final `save_session`, and a chat whose owning agent has a turn in flight is skipped rather than parking the fire (#8870) (@nevgenov)
- Publish an async delegation's result only where it is recorded, and stop losing the ones the turn never read (#8862).
  Wake-idle forwards a turn's answer only when the target chat's session is the session the turn ran on, and re-reads that session first, anchored on the turn's own message range.
  Mid-turn no longer republishes the `[System] [ASYNC_RESULT]` marker into the chat the delegation came from: its own record lands after the send, and the turn's answer reaches the chat anyway.
  A completion that arrived from no conversation still goes to the home channel's configured `default_conversation` (#6266), recorded through the same recorder the cron delivery uses (#8870), and a conversation no agent owns is refused before the send rather than published without a record.
  The marker reaches the human when the agent never read the signal: a completion that lands while the final answer is being written is settled when the turn exits, instead of dying with the injection channel.
  The record is written when the publishing turn releases `agent_msg_locks[owner]` — for a mid-turn publication that is at turn exit, not at send; until then the human has the marker and the session does not, a daemon shutdown before the record runs loses it, and the timeout path says so in a warning.
  Known limitations, all out of scope here: the published body is the marker text rather than the result, its recorded form depends on whether the agent read the signal (a publication record carries the `{"mirror_from": …}` envelope the cron delivery and the `channel_send` mirror already write), and a `[[bindings]]` route that gives `default_conversation` to another agent records the publication in *that* agent's session (#8873) (@nevgenov)
- `POST /api/schedules` now refuses `peer_id` on a workflow schedule with a 400 instead of storing it, and `cron_create` no longer stamps the chat sender onto a workflow job.
  Only an agent-turn fire runs as the job's `peer_id`; a workflow fire runs its steps with no sender, so the field looked like it decided who owned the memory those steps wrote while every row still landed unowned.
  Existing workflow schedules that already carry the field keep loading and firing, with a warning at boot. (#8875) (@houko)

### Changed

- The agent editor screens share one checkbox-list widget instead of seven copies, so cursor keys clamp at both ends and a stale cursor toggles nothing instead of indexing past the list. (#8735) (@DaBlitzStein)
- A checked inventory (`scripts/dashboard-api-parity.mjs` plus `docs/architecture/dashboard-api-parity.md`) records which API routes the dashboard references and which surfaces are still missing. (#8740) (@DaBlitzStein)
- The schema-driven dashboard form edits nested objects and lists as validated JSON, keeps required nested fields enforced, and no longer grows a recursive field editor. (#8741) (@DaBlitzStein)
- The dashboard's remaining string-list fields use the shared chip editor instead of comma text: schema arrays, a workflow step's required skills, and the user policy allow/deny lists. (#8796) (@DaBlitzStein)
- Fold a finished turn's tool activity into one inline line — `Worked for 1m 3s · 7 steps` — that expands in place, instead of hiding it behind a button that opened a modal.
  While the turn runs the log stays open and shows the live steps, which were previously unreadable exactly while they were useful. (#8850) (@DaBlitzStein)
- Stop sending a `(cron heartbeat: empty output)` marker to conversational targets when a job produced no output.
  A run with nothing to say now publishes nothing to any chat and records nothing there, and its `local_file` targets are skipped too, because an empty body would truncate the last report.
  A `webhook` entry of `delivery_targets` still fires with an empty `output`, since its question is "did the job run" — that is the liveness signal the marker used to carry; the legacy `[delivery]` wing keeps returning early, webhook included.
  An empty fire that suppresses something is logged once for both wings, and that log line is the only trace of it — the fire still counts as a success, so the run history looks like a run that delivered (#8870) (@nevgenov)

### Security

- Clear the remaining November advisories on top of the bumps main already carries: `zstd` 0.13.4 with `zstd-safe` 7.4.0 and `zstd-sys` 2.1.2 closes the fourteen zstd advisories reached only through `wasmtime`'s optional cache, and `event-listener` 5.4.2 closes RUSTSEC-2026-0221. (#8663) (@DaBlitzStein)
- Media placeholders no longer carry the credential a channel puts in an attachment URL: `content_to_text`, the `dispatch_message` attachment fallback and the download-failure log render `bot<id>:<redacted>` in place of Telegram's `…/file/bot<id>:<secret>/…` path, and `<redacted>` in place of Discord's `hm` signature.
  The Bot API puts the credential in the file path, so the URL itself cannot be stripped without breaking the download — but the raw string was reaching the model prompt, the memory writer and `message_journal.jsonl`, and a single voice note was enough to persist it (#8704, #8705, #8888) (@nevgenov)
- Close the outbound-taint gaps that let a secret leave the host with no block, ask or audit record: `browser_navigate` (URL), `browser_type`, `browser_run_js`, `process_start` (command and argv, joined), `process_write`, `web_search`, `image_generate`, `video_generate`, `music_generate`, `text_to_speech`, `notify_owner` and every skill tool (each string in its input) now pass the same egress boundary as `web_fetch` and `channel_send`, governed by the same `[taint_policy.tools.<tool>]` setting.
  `shell_exec` gains the secret check it never had, so `nc`, `python -c` or `ssh` carrying a credential are caught; the injection check stays a separate hard block that no policy can turn into an `ask`.
  The secret check on `shell_exec`, `process_start` and `process_write` follows the existing injection waiver and is skipped under `exec_policy.mode = "full"`, so hand agents that pass `Authorization: Bearer $TOKEN` to `curl` keep working; the default `allowlist` mode is covered.
  `cron_create`, `schedule_create` and `workflow_create` check the stored prompt (and a cron webhook URL) at create time, because the eventual reply is delivered without passing a tool boundary; the turn's own tool calls are still checked when it runs. (#8818) (@houko)
- Patched the December RustSec advisories against cookie, curve25519-dalek, quinn-proto, quinn-udp, serde_json, url and the wasmtime 48.x line, and the npm advisories against dompurify (dashboard) and next (docs).
  russh moves to 0.65 for RUSTSEC-2026-0492 / RUSTSEC-2026-0495; a server that presents an OpenSSH host certificate is now matched against pins and known-hosts entries by the key it certifies. (#8822) (@houko)
- Bump `p521` to 0.14.1 and `ecdsa` to 0.17.1, which close RUSTSEC-2026-0662 (private-key leakage through the digest and prehash signing APIs) and replace the yanked releases that turned the `Security` and `cargo-deny` jobs red on every PR.
  The crates arrive transitively, so only `Cargo.lock` changes. (#8855) (@houko)

### Added

- Add a read-only context engine page (#8830) (@houko)
- Reasoning effort levels, per-model capability, and session overrides (#8832) (@houko)
- Add a versioned content-addressed artifact store (#8833) (@houko)
- Add Keenable search provider (works key-free) (#8836) (@houko)
- Fold a finished turn's tool activity into an inline work log (#8856) (@houko)
- Opt-in recall of unowned memories on peer-scoped turns (#8886) (@houko)
- Let a manifest loop schedule name the sender it runs as (#8889) (@houko)

### Fixed

- Emit cache metrics on every turn-ending exit (#8755) (@nevgenov)
- A tool-less turn is told it has no tools, and its guard sentence stops advising a retry (#8782) (@nevgenov)
- Record loop-guard decisions with their reason (#8826) (@houko)
- Address the home channel by adapter instance (#8837) (@houko)
- Mirror a channel_send addressed by sidecar instance name (#8865) (@houko)
- Refuse peer_id on workflow schedules instead of storing it inert (#8890) (@houko)
- Put browser, process, media, search, notify and skill tools on the egress boundary (#8894) (@houko)

### Changed

- Replace the last typed list boxes with the shared editor (#8827) (@houko)

<details>
<summary>Documentation, maintenance, and other internal changes</summary>

### Documentation

- Clarify CDP tab ownership (#8896) (@houko)

### Maintenance

- Make the off-worker mirror write test deterministic (#8751) (@houko)
- Update model snapshot (#8756) (@houko)
- Bump jsdom from 30.1.3 to 31.0.0 in /web (#8758) (@app/dependabot)
- Bump the dashboard-minor-patch group in /crates/librefang-api/dashboard with 12 updates (#8759) (@app/dependabot)
- Bump react-i18next from 17.1.11 to 17.1.13 in /crates/librefang-api/dashboard (#8761) (@app/dependabot)
- Bump marked from 18.1.3 to 18.2.0 in /docs (#8765) (@app/dependabot)
- Bump @sindresorhus/slugify from 3.0.1 to 4.0.1 in /docs (#8766) (@app/dependabot)
- Bump parking_lot from 0.12.5 to 0.13.0 (#8776) (@app/dependabot)
- Bump jsonwebtoken from 11.1.0 to 12.0.0 (#8777) (@app/dependabot)
- Bump agent-client-protocol from 3.3.0 to 5.2.0 (#8778) (@app/dependabot)
- Bump sysinfo from 0.38.4 to 0.40.3 (#8779) (@app/dependabot)
- Bump Swatinem/rust-cache from c8037a86dde8214a8310e9f54a8fc61ab362aa31 to eedcf2fb1c22f010a0eb66b92f378c110977f266 (#8784) (@app/dependabot)
- Bump jsdom from 30.1.3 to 31.0.1 in /crates/librefang-api/dashboard (#8786) (@app/dependabot)
- Bump i18next from 26.7.1 to 27.1.2 in /crates/librefang-api/dashboard (#8787) (@app/dependabot)
- Bump the sidecar-cargo-minor-patch group across 1 directory with 2 updates (#8793) (@app/dependabot)
- Bump the web-minor-patch group across 1 directory with 16 updates (#8811) (@app/dependabot)
- Bump the dashboard-minor-patch group across 1 directory with 14 updates (#8812) (@app/dependabot)
- Bump the cargo-minor-patch group across 1 directory with 25 updates (#8820) (@app/dependabot)
- Bump the actions-minor-patch group across 1 directory with 7 updates (#8821) (@app/dependabot)
- Bump cross-spawn from 7.0.6 to 7.1.2 in /crates/librefang-api/dashboard (#8823) (@app/dependabot)
- Bump ws from 8.21.0 to 8.23.1 in /packages/whatsapp-gateway (#8824) (@app/dependabot)
- Bump the docs-minor-patch group across 1 directory with 14 updates (#8825) (@app/dependabot)
- Bump the dashboard-minor-patch group in /crates/librefang-api/dashboard with 10 updates (#8840) (@app/dependabot)
- Bump @xyflow/react from 12.12.1 to 13.0.3 in /crates/librefang-api/dashboard (#8841) (@app/dependabot)
- Bump motion from 14.14.0 to 15.0.1 in /crates/librefang-api/dashboard (#8842) (@app/dependabot)
- Bump @testing-library/jest-dom from 7.0.1 to 8.0.0 in /crates/librefang-api/dashboard (#8843) (@app/dependabot)
- Bump react-i18next from 17.1.13 to 18.0.3 in /crates/librefang-api/dashboard (#8844) (@app/dependabot)
- Bump the web-minor-patch group across 1 directory with 6 updates (#8845) (@app/dependabot)
- Bump framer-motion from 14.14.0 to 15.0.1 in /web (#8846) (@app/dependabot)
- Update model snapshot (#8848) (@houko)
- Bump motion from 14.9.0 to 15.0.1 in /docs (#8852) (@app/dependabot)
- Update model snapshot (#8853) (@houko)
- Gate the read-only-mount symlink tests to unix (#8854) (@houko)
- Bump the docs-minor-patch group across 1 directory with 5 updates (#8857) (@app/dependabot)
- Update model snapshot (#8869) (@houko)
- Update model snapshot (#8876) (@houko)
- Update model snapshot (#8879) (@houko)
- Bump the sidecar-cargo-minor-patch group across 2 directories with 3 updates (#8880) (@app/dependabot)
- Bump the cargo-minor-patch group with 11 updates (#8881) (@app/dependabot)
- Bump metrics from 0.24.6 to 0.25.1 (#8882) (@app/dependabot)
- Bump walkdir from 2.5.1 to 3.1.0 (#8884) (@app/dependabot)
- Update model snapshot (#8891) (@houko)
- Gate the stalled stdio MCP fixture to unix like its caller (#8895) (@houko)
- Bump github/codeql-action/upload-sarif from 4.39.5 to 4.39.6 in the actions-minor-patch group (#8899) (@app/dependabot)
- Bump cachix/install-nix-action from 31.11.3 to 32.1.0 (#8900) (@app/dependabot)
- Update model snapshot (#8901) (@houko)
- Bump semver from 7.8.5 to 7.8.6 in /packages/whatsapp-gateway (#8902) (@app/dependabot)
- Update model snapshot (#8903) (@houko)
- Update model snapshot (#8907) (@houko)

</details>

## Install / Upgrade

```bash
# Binary
curl -fsSL https://get.librefang.ai | sh

# Rust SDK
cargo add librefang

# JavaScript SDK
npm install @librefang/sdk

# Python SDK
pip install librefang-sdk
```

## Links

- [Full Changelog](https://github.com/librefang/librefang/blob/main/CHANGELOG.md)
- [GitHub Release](https://github.com/librefang/librefang/releases/tag/v2026.12.18)
- [GitHub](https://github.com/librefang/librefang)
- [Discord](https://discord.gg/DzTYqAZZmc)
- [Contributing Guide](https://github.com/librefang/librefang/blob/main/docs/CONTRIBUTING.md)
