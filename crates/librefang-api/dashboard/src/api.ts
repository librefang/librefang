import { ApiError } from "./lib/http/errors";
import {
  startRegistration,
  startAuthentication,
  type PublicKeyCredentialCreationOptionsJSON,
  type PublicKeyCredentialRequestOptionsJSON,
} from "@simplewebauthn/browser";

export interface HealthCheck {
  name: string;
  status: string;
}

export interface HealthResponse {
  status?: string;
  checks?: HealthCheck[];
}

export interface StatusResponse {
  version?: string;
  agent_count?: number;
  active_agent_count?: number;
  memory_used_mb?: number;
  uptime_seconds?: number;
  default_provider?: string;
  default_model?: string;
  api_listen?: string;
  home_dir?: string;
  log_level?: string;
  /** Machine hostname. Populated on `/api/status` and
   *  `/api/dashboard/snapshot`, which are dashboard-read routes and so
   *  require auth whenever any is configured — `/api/version` is public
   *  unconditionally and deliberately omits it. */
  hostname?: string;
  network_enabled?: boolean;
  terminal_enabled?: boolean;
  session_count?: number;
  config_exists?: boolean;
}

export interface VersionResponse {
  name?: string;
  version?: string;
  build_date?: string;
  git_sha?: string;
  rust_version?: string;
  platform?: string;
  arch?: string;
  hostname?: string;
}

export interface ProviderItem {
  id: string;
  display_name?: string;
  auth_status?: string;
  reachable?: boolean;
  model_count?: number;
  latency_ms?: number;
  api_key_env?: string;
  base_url?: string;
  proxy_url?: string;
  key_required?: boolean;
  health?: string;
  media_capabilities?: string[];
  is_custom?: boolean;
  error_message?: string;
  last_tested?: string;
  /** True when the user explicitly suppressed this provider via
   *  `DELETE /api/providers/{id}/key`. Pairs with the
   *  `POST /api/providers/{id}/enable` endpoint that revives it.
   *  Lets the dashboard distinguish "user-hidden" from "never configured"
   *  for the otherwise indistinguishable `auth_status: "missing"`. */
  suppressed?: boolean;
  /** True when this provider is a coding-agent CLI (claude-code, codex-cli,
   *  gemini-cli, qwen-code, codewhale) rather than a raw provider API.
   *  Sourced from the backend (`is_coding_agent_provider`) so the dashboard
   *  can group coding agents apart from providers. */
  is_coding_agent?: boolean;
  /** Headline max-output-token limit for the provider's representative
   *  (default, else first) model: the user's `max_tokens` override when set,
   *  otherwise the model's catalog `max_output_tokens`. Absent when the
   *  provider has no usable model or declares no output limit (#6209). */
  max_output_tokens?: number;
  /** True when this provider takes part in live model discovery: the built-in
   *  local ids always do, any other provider only once the operator opts in
   *  via `PUT /api/providers/{id}/discovery` (#6702). */
  discover_models?: boolean;
  /** True for the built-in local provider ids (ollama / vllm / lmstudio /
   *  lemonade). A claim about WHERE the provider runs — a probed custom
   *  provider is not local — so it also means "discovery cannot be turned off
   *  for this one". */
  is_local?: boolean;
  /** True when an API key is currently set for this provider's env var.
   *  Distinct from `auth_status`, which reports `not_required` for every
   *  `key_required: false` provider whether or not a key is stored — so this
   *  is the only signal that tells a local-provider dialog to offer "replace"
   *  / "remove" instead of "add" (#6703). Presence only; never the value. */
  key_present?: boolean;
}

export interface MediaProvider {
  name: string;
  configured: boolean;
  capabilities: string[];
}

export interface MediaImageResult {
  images: { data_base64: string; url?: string }[];
  model: string;
  provider: string;
  revised_prompt?: string;
}

export interface MediaTtsResult {
  format: string;
  provider: string;
  model: string;
  duration_ms?: number;
}

export interface MediaVideoSubmitResult {
  task_id: string;
  provider: string;
}

export interface MediaVideoResult {
  file_url: string;
  width?: number;
  height?: number;
  duration_secs?: number;
  provider: string;
  model: string;
}

export interface MediaVideoStatus {
  status: "submitted" | "pending" | "queued" | "processing" | "completed" | "failed";
  task_id?: string;
  result?: MediaVideoResult;
  error?: string;
}

export interface MediaMusicResult {
  url: string;
  format: string;
  provider: string;
  model: string;
  duration_ms?: number;
  sample_rate?: number;
}

export interface ChannelField {
  key: string;
  label?: string;
  type?: string;
  required?: boolean;
  advanced?: boolean;
  has_value?: boolean;
  env_var?: string | null;
  placeholder?: string | null;
  value?: string;
  options?: string[];
  show_when?: string;
  readonly?: boolean;
}

export interface ChannelItem {
  name: string;
  display_name?: string;
  configured?: boolean;
  /** True iff every required secret env var on the sidecar manifest
   *  is present and non-empty. The backend computes this per row. */
  has_token?: boolean;
  category?: string;
  description?: string;
  icon?: string;
  /** Schema-driven configure form for a sidecar adapter (returned by
   *  `python -m <module> --describe` and cached daemon-side). */
  fields?: ChannelField[];
  /** Set on an unconfigured sidecar row when `--describe` failed at daemon boot and there is no static fallback — i.e. `fields` is empty and the configure form would otherwise be a blank drawer.
   *  Carries the actionable reason (typically: the Python sidecar SDK is not installed), surfaced in the configure form so the operator knows why the form is empty and how to fix it. */
  schema_error?: string;
  /** `librefang-sdk` version the sidecar adapter reported on `--describe`, absent when it reported none (an SDK too old to carry the field, or a failed describe).
   *  `--describe` resolves the same interpreter and PYTHONPATH as the eventual spawn, so this is the SDK that will actually serve traffic — the thing #7140 had no way to see short of shelling into the host. */
  sdk_version?: string;
  /** Read-only TOML snippet the operator can copy into config.toml
   *  if they prefer hand-editing over the configure drawer. Emitted
   *  by the backend on every row. */
  config_template?: string;
  /** Channel type this instance speaks (`telegram`, `slack`, …).
   *  Several `[[sidecar_channels]]` instances can share one type. */
  channel_type?: string;
  /** LLM calls in the last 24h for this channel **type**, NOT for this instance.
   *  `usage_events.channel` stores the type (it is derived from `SenderContext.channel`, which also keys session derivation and so cannot be re-pointed at the instance name), so every sidecar of the same type reports the same number.
   *  Label it as a per-type figure — presenting it per-bot is the defect #6606 documents.
   *  Per-instance traffic is `messages_received` / `messages_sent`. */
  msgs_24h_channel_type?: number;
  /** Whether a live adapter is registered for this instance name at all.
   *  False means the sidecar was never started, or its bridge start failed and the registration was rolled back — the API layer cannot tell those apart.
   *  Everything below is meaningless when false, and all of it is absent on an unconfigured catalog row. */
  supervised?: boolean;
  /** Supervisor's live connection flag: true between a successful child spawn and the child going away.
   *  The only real per-bot liveness signal on this payload. */
  connected?: boolean;
  /** RFC 3339 timestamp of the last successful child spawn — reset on every supervised restart, so it is "up since", not "created". */
  started_at?: string | null;
  /** RFC 3339 timestamp of the last inbound message. */
  last_message_at?: string | null;
  /** Inbound message count since the adapter was created.
   *  Survives supervised restarts (the counter lives on the adapter, not the child), so it is NOT a 24h or since-`started_at` figure. */
  messages_received?: number;
  /** Outbound message count, same lifetime as `messages_received`. */
  messages_sent?: number;
  /** Last error the supervisor recorded — a sidecar `error` event, a failed spawn, or a circuit-break.
   *  **Sticky**: never cleared, not even by the successful respawn that follows.
   *  A connected channel carrying one is degraded, not dead. */
  last_error?: string | null;
  /** Per-instance default agent (`[[sidecar_channels]].agent`) — inbound
   *  messages on this instance with no more specific binding route here.
   *  `null` / absent when this instance has no default agent configured.
   *  Only present on configured rows; a discovery (catalog) row never has one. */
  agent?: string | null;
}

export interface SkillItem {
  name: string;
  version?: string;
  description?: string;
  runtime?: string;
  enabled?: boolean;
  author?: string;
  /** Number of tools the skill provides. */
  tools_count?: number;
  /** Built-in tools the skill needs granted (manifest `[requirements]`); empty when it declares none. */
  required_tools?: string[];
  required_tools_count?: number;
  /** Host capabilities the skill needs granted (manifest `[requirements]`); empty when it declares none. */
  required_capabilities?: string[];
  tags?: string[];
  source?: {
    type?: string;
    slug?: string;
    version?: string;
  };
}

export interface SkillsResponse {
  items?: SkillItem[];
  total?: number;
  offset?: number;
  limit?: number | null;
  categories?: string[];
}

// Skill evolution types
export interface SkillVersionEntry {
  version: string;
  timestamp: string;
  changelog: string;
  content_hash: string;
  author?: string | null;
}

export interface SkillEvolutionMeta {
  versions: SkillVersionEntry[];
  use_count: number;
  /** Total version entries written, incl. initial creation. */
  evolution_count: number;
  /** Mutations after creation (update/patch/rollback). 0 on fresh skill. */
  mutation_count: number;
}

export interface SkillToolInfo {
  name: string;
  description: string;
}

export interface SkillDetail {
  name: string;
  version: string;
  description: string;
  author: string;
  license: string;
  tags: string[];
  runtime: string;
  /** Tools this skill *provides*. Its needs are in `required_tools`. */
  tools: SkillToolInfo[];
  /** Built-in tools the skill needs granted (manifest `[requirements]`); empty when it declares none. */
  required_tools: string[];
  /** Host capabilities the skill needs granted (manifest `[requirements]`); empty when it declares none. */
  required_capabilities: string[];
  has_prompt_context: boolean;
  prompt_context_length: number;
  prompt_context?: string | null;
  /** Backend-supplied skill source descriptor. Treated as opaque on the
   *  dashboard — no UI introspects it today, so leave the shape unconstrained
   *  rather than freezing a partial picture into the type. */
  source: unknown;
  enabled: boolean;
  path: string;
  linked_files: Record<string, string[]>;
  evolution: SkillEvolutionMeta;
}

export interface EvolutionResult {
  success: boolean;
  message: string;
  skill_name: string;
  version?: string;
  /** Set only on patch ops: which fuzzy strategy matched. */
  match_strategy?: "Exact" | "WhitespaceStripped" | "LineTrimmed" | "WhitespaceNormalized" | "IndentFlexible" | "BlockAnchor";
  /** Set only on patch ops: replaced occurrence count. */
  match_count?: number;
  /** Post-op version-history size (includes initial creation). */
  evolution_count?: number;
  /** Post-op mutation counter (post-create edits only — 0 on fresh create). */
  mutation_count?: number;
  /** Post-op usage counter. */
  use_count?: number;
}

export interface ProvidersResponse {
  providers?: ProviderItem[];
  total?: number;
}

export interface ChannelsResponse {
  // Canonical PaginatedResponse envelope (#3842).
  items?: ChannelItem[];
  total?: number;
  offset?: number;
  limit?: number | null;
  configured_count?: number;
}

export interface DashboardSnapshot {
  health: HealthResponse;
  status: StatusResponse;
  providers: ProviderItem[];
  channels: ChannelItem[];
  agents: AgentItem[];
  skillCount: number;
  workflowCount: number;
  webSearchAvailable: boolean;
}

export interface AgentIdentity {
  emoji?: string;
  avatar_url?: string;
  color?: string;
}

/** Reason for the most recent automatic session reset.
 *  Mirrors `librefang_types::config::SessionResetReason` — wire form is the
 *  snake_case variant name. */
export type SessionResetReason =
  | "idle"
  | "daily"
  | "suspended"
  | "manual";

/**
 * Where the deployment's provisioning tree declares this agent, or `null` when
 * it is the operator's own.
 *
 * Present on both `GET /api/agents` and `GET /api/agents/{id}`. Eleven
 * manifest-writing routes answer `423 Locked` on an agent that has it, so a
 * surface offering those controls should disable them and say why rather than
 * let the operator find out by pressing (#8354) — `source` is the file to go
 * and change instead.
 *
 * `null`, never absent, including when provisioning is switched off entirely.
 */
export interface AgentProvenance {
  /** Absolute path of the declaring file, as it was at apply time. */
  source: string;
}

export interface AgentItem {
  id: string;
  name: string;
  /** See {@link AgentProvenance}. `null` for an operator-created agent. */
  provisioned?: AgentProvenance | null;
  state?: string;
  mode?: string;
  created_at?: string;
  last_active?: string;
  model_provider?: string;
  model_name?: string;
  model_tier?: string;
  auth_status?: string;
  supports_thinking?: boolean;
  ready?: boolean;
  profile?: string;
  /** Template this agent was spawned from, if any (#8018). */
  source_template?: string;
  /** Human-readable schedule summary: "manual" for reactive agents,
   *  the cron expression for periodic agents, "proactive", or
   *  "continuous · Ns" for continuous agents. */
  schedule?: string;
  /** Sessions whose `created_at` is within the last 24 hours. Computed
   *  in a single grouped SQL pass on the list endpoint so row UIs can
   *  render KPI without a global /api/sessions aggregation. */
  sessions_24h?: number;
  /** Sum of `usage_events.cost_usd` for the agent in the last 24 hours. */
  cost_24h?: number;
  identity?: AgentIdentity;
  is_hand?: boolean;
  web_search_augmentation?: "off" | "auto" | "always";
  /** UUID of the parent agent that spawned this one, if any.
   *  Wire field emitted by `GET /api/agents` is `parent_agent_id`; the raw
   *  `AgentEntry` serde form is `parent`. Both are accepted so the type is
   *  forward-compatible with endpoints that return the struct directly. */
  parent_agent_id?: string | null;
  /** Raw serde field from `AgentEntry::parent` — present on endpoints that
   *  serialize the kernel struct directly. */
  parent?: string | null;
  /** Disambiguates a null `parent_agent_id` (#7930).
   *  `false` means the agent genuinely has no parent; `true` means the row predates the schema that started persisting lineage, so its parent was never recorded and is unrecoverable.
   *  Render the latter as unknown, not as a root agent. */
  parent_unknown?: boolean;
  /** UUIDs of child agents spawned by this agent (fork tree).
   *  Derived server-side from the stored parent links rather than persisted, so it cannot drift out of step with `parent_agent_id`. */
  children?: string[];
  /** Active session UUID. */
  session_id?: string;
  /** Categorisation tags. */
  tags?: string[];
  /** Whether onboarding (bootstrap) has been completed. */
  onboarding_completed?: boolean;
  /** RFC3339 timestamp of when onboarding completed, if any. */
  onboarding_completed_at?: string | null;
  /** When `true`, the next dispatch will hard-reset (wipe) the session
   *  history before processing. Set by operator action or stuck-loop
   *  recovery. */
  force_session_wipe?: boolean;
  /** When `true`, the agent was interrupted by restart/shutdown but
   *  recovery is expected; the existing `session_id` is preserved. */
  resume_pending?: boolean;
  /** Reason for the most recent automatic session reset, if any. */
  reset_reason?: SessionResetReason | null;
  /** Sticky flag: `true` once the agent has processed at least one real
   *  inbound message, channel event, or autonomous tick. */
  has_processed_message?: boolean;
}

export interface PaginatedResponse<T> {
  items?: T[];
  total?: number;
  offset?: number;
  limit?: number | null;
}

export interface AgentTool {
  name?: string;
  input?: unknown;
  result?: string;
  is_error?: boolean;
  running?: boolean;
  expanded?: boolean;
}

export interface AgentSessionImage {
  file_id: string;
  filename?: string;
  /** Optional — backend currently only emits image attachments here, so
   *  the renderer treats a missing value as image. Threading the field
   *  through keeps the chat transcript correct if the server starts
   *  serializing non-image attachments (PDF/text) into history. */
  content_type?: string;
}

/** Reference passed back to the agent's `/message` endpoint or WS frame
 *  after a successful upload. Mirrors `crate::types::AttachmentRef`. */
export interface AttachmentRef {
  file_id: string;
  filename?: string;
  content_type?: string;
}

export interface AgentFileUploadResult {
  file_id: string;
  filename: string;
  content_type: string;
  size: number;
  /** Whisper transcription, populated only for audio uploads. */
  transcription?: string;
}

/** Mirrors `ContentBlock` in `crates/librefang-types/src/message.rs` —
 *  serde-tagged on `type`. Keep variants in sync with the Rust enum;
 *  unknown server-side variants land in `ContentBlockUnknown` so the
 *  client never throws on a forward-compatible payload. */
export interface ContentBlockText {
  type: "text";
  text: string;
  provider_metadata?: unknown;
}

export interface ContentBlockThinking {
  type: "thinking";
  thinking: string;
  provider_metadata?: unknown;
}

export interface ContentBlockToolUse {
  type: "tool_use";
  id: string;
  name: string;
  input: unknown;
  provider_metadata?: unknown;
}

export interface ContentBlockToolResult {
  type: "tool_result";
  tool_use_id: string;
  tool_name?: string;
  content: string;
  is_error: boolean;
  status?: unknown;
  approval_request_id?: string;
}

export interface ContentBlockImage {
  type: "image";
  media_type: string;
  data: string;
}

export interface ContentBlockImageFile {
  type: "image_file";
  media_type: string;
  path: string;
}

/** Forward-compat fallback for variants the Rust enum may add later.
 *  Intentionally NOT part of the `ContentBlock` discriminated union below:
 *  if `type: string` were a member, TypeScript could not narrow
 *  `block.type === "text"` to `ContentBlockText` (the `string` literal
 *  overlap collapses every variant). Walkers that need to tolerate
 *  unknown shapes do so at runtime via `"type" in block`, which keeps
 *  forward-compat without losing narrowing in the typed branches. */
export interface ContentBlockUnknown {
  type: string;
  [key: string]: unknown;
}

export type ContentBlock =
  | ContentBlockText
  | ContentBlockThinking
  | ContentBlockToolUse
  | ContentBlockToolResult
  | ContentBlockImage
  | ContentBlockImageFile;

export interface AgentSessionMessage {
  role?: string;
  /** Either a plain string (legacy `MessageContent::Text`) or an array
   *  of structured blocks (`MessageContent::Blocks`) — the Rust enum is
   *  `#[serde(untagged)]` so both shapes appear on the wire.
   *
   *  The agent-scoped session endpoint (`/api/agents/{id}/session`) flattens
   *  blocks server-side and returns a string here; the raw-blocks endpoint
   *  (`/api/sessions/{id}`) returns the full `ContentBlock[]`. The mapper
   *  handles both shapes via `extractAssistantHistoryParts`. */
  content?: string | ContentBlock[];
  tools?: AgentTool[];
  images?: AgentSessionImage[];
  /** RFC 3339 timestamp from the server; may be absent for messages
   * persisted before the field was introduced. */
  timestamp?: string;
  /** Flat reasoning trace surfaced by the agent-scoped session endpoint
   *  for assistant messages that contained `ContentBlock::Thinking`. The
   *  server joins multiple thinking blocks with a blank line, mirroring
   *  the live-streaming `thinking_delta` accumulation. Absent when the
   *  message had no thinking blocks (preserves response shape for
   *  non-thinking models). */
  thinking?: string;
}

export interface AgentSessionResponse {
  session_id?: string;
  agent_id?: string;
  message_count?: number;
  context_window_tokens?: number;
  label?: string;
  messages?: AgentSessionMessage[];
  /** LLM-generated summary from the last compaction, null when none exists. */
  compacted_summary?: string | null;
}

export interface AgentMessageResponse {
  response?: string;
  /** Set when the conversation was busy and the message went to the turn
   *  queue instead of running (HTTP 202); the id the queue surface uses. */
  queued_admission_id?: string;
  input_tokens?: number;
  output_tokens?: number;
  iterations?: number;
  cost_usd?: number;
  silent?: boolean;
  memories_saved?: string[];
  memories_used?: string[];
  thinking?: string;
  /**
   * Issue #5199 — session id the server actually used for this turn.
   * Populated only when the request omitted `session_id`, so the
   * dashboard's HTTP fallback path can auto-pin `?sessionId=` in the
   * URL exactly like the WS `response` path does. Mirrors the WS
   * handler's `explicit_session.is_none()` branch in `ws.rs`. Absent
   * when the caller pinned an explicit session in the request.
   */
  session_id?: string;
}

export interface SendAgentMessageOptions {
  /** Force deep-thinking on/off for this call. Omitted = manifest default. */
  thinking?: boolean;
  /**
   * Per-message reasoning effort ("none"|"low"|"medium"|"high"|"xhigh"|"max"
   * as the model declares them). Omitted = the session pin or the agent
   * manifest's default applies; never sent as `null`.
   *
   * The HTTP body carries it as `reasoning_mode`: that is the key main's
   * `MessageRequest` accepts (it denies unknown fields), and #8616 accepts it
   * as a deprecated alias of `reasoning_effort`. The WS frame, which main
   * parses as an open JSON object, keeps the canonical name.
   */
  reasoning_effort?: string | null;
  /** Whether to receive the model's reasoning trace. Defaults to true. */
  show_thinking?: boolean;
  /**
   * Optional explicit session id (issue #2959). When provided, this send
   * targets the given session regardless of the agent's canonical session.
   * Used by the chat UI when a specific session is selected in the URL so
   * two browser tabs on the same agent don't race each other.
   */
  session_id?: string | null;
  /** File attachments uploaded via `/api/agents/{id}/upload`. */
  attachments?: AttachmentRef[];
}

export interface ApiActionResponse {
  status?: string;
  message?: string;
  error?: string;
  [key: string]: unknown;
}

export interface WorkflowStep {
  name: string;
  agent_id?: string;
  agent_name?: string;
  prompt_template: string;
  timeout_secs?: number;
  inherit_context?: boolean;
  depends_on?: string[];
  /** Per-step `SessionMode` override. `null` / absent defers to the target
   *  agent's manifest, which is how the API serializes an unset value. */
  session_mode?: "persistent" | "new" | null;
  /** Skill names the step's resolved agent must be able to use (#7721).
   *  Empty when the step requires nothing; the API sorts and de-duplicates the list on persist. */
  required_skills?: string[];
}

export interface WorkflowLastRunSummary {
  /** Run state: "pending" | "running" | "paused" | "completed" | "failed". */
  state: string;
  started_at: string;
  completed_at: string | null;
}

export interface WorkflowInputParam {
  name: string;
  param_type?: string;
  required?: boolean;
  description?: string;
  default?: unknown;
}

export interface WorkflowItem {
  id: string;
  name: string;
  description?: string;
  input_schema?: WorkflowInputParam[];
  steps?: number | WorkflowStep[];
  created_at?: string;
  layout?: unknown;
  /** Most recent run summary, null when the workflow has never been run. */
  last_run?: WorkflowLastRunSummary | null;
  /** Completed / (completed + failed) over terminal runs only.
   * `null` until at least one run reaches a terminal state. */
  success_rate?: number | null;
}

export interface WorkflowRunItem {
  id?: string;
  workflow_name?: string;
  state?: unknown;
  steps_completed?: number;
  /** Parameters the run was launched with (JSON object string or raw text). */
  input?: string;
  /** Run-level failure message, present on failed runs. */
  error?: string;
  started_at?: string;
  completed_at?: string | null;
}

/**
 * Multi-destination cron output fan-out target.
 *
 * Mirrors the Rust enum `librefang_types::scheduler::CronDeliveryTarget`,
 * which is `#[serde(tag = "type", rename_all = "snake_case")]`. Each variant
 * is an object with a `type` discriminator plus variant-specific fields.
 *
 * Empty/optional fields (`auth_header`, `subject_template`) MUST be omitted
 * from the payload rather than sent as empty strings — the Rust side uses
 * `Option<String>` and treating `""` as `Some("")` would leak through.
 */
export type CronDeliveryTarget =
  | {
      type: "channel";
      /** Adapter name, e.g. "telegram", "slack", "discord". */
      channel_type: string;
      /** Platform-specific recipient (chat ID, user ID, channel ID). */
      recipient: string;
      /**
       * Optional thread/topic id (Slack `thread_ts`, Telegram forum-topic
       * id). Omit unless the adapter supports threading. Empty strings are
       * stripped at submit time so the wire shape matches the Rust
       * `Option<String>` exactly.
       */
      thread_id?: string;
      /**
       * Optional adapter-key suffix used to disambiguate multiple
       * configured accounts of the same channel (e.g. two Slack workspaces
       * keyed `slack:workspace-a` vs `slack:workspace-b`). Omit when only
       * one account of `channel_type` is configured.
       */
      account_id?: string;
    }
  | {
      type: "webhook";
      /** Destination URL. Must start with http:// or https://. */
      url: string;
      /** Optional Authorization header value (sent verbatim). */
      auth_header?: string;
    }
  | {
      type: "local_file";
      /** Absolute or relative path on the daemon host. */
      path: string;
      /** If true, append to the file; if false, overwrite. */
      append?: boolean;
    }
  | {
      type: "email";
      /** Recipient email address. */
      to: string;
      /** Optional subject template. `{job}` is replaced with the job name. */
      subject_template?: string;
    };

/** Discriminator string for `CronDeliveryTarget` — useful for switch arms. */
export type CronDeliveryTargetType = CronDeliveryTarget["type"];

export interface ScheduleItem {
  id: string;
  name?: string;
  cron?: string;
  tz?: string | null;
  description?: string;
  message?: string;
  enabled?: boolean;
  created_at?: string;
  last_run?: string | null;
  next_run?: string | null;
  agent_id?: string;
  workflow_id?: string;
  /**
   * Optional fan-out destinations. Empty/missing means single-target
   * delivery via the legacy `delivery` field. Backend sends an array
   * (possibly empty) on round-trip.
   */
  delivery_targets?: CronDeliveryTarget[];
  /**
   * Primary output destination, in addition to any `delivery_targets`.
   * Settable on create and patchable on update.
   */
  delivery?: CronDeliverySpec;
  /**
   * Peer/user id the fire runs under; `null` when unset. Settable on create
   * only — `PUT /api/schedules/{id}` rejects a *change* with a 400 (the
   * scheduler cannot patch it), though echoing the stored value back is a
   * no-op so a read-modify-write round trip still works.
   */
  peer_id?: string | null;
  /**
   * Whether every fire shares one persistent session or gets an isolated
   * one. `null` when unset — the job then follows the agent's own default.
   * Same create-only write contract as `peer_id`.
   */
  session_mode?: "persistent" | "new" | null;
}

export interface TriggerItem {
  id: string;
  agent_id?: string;
  pattern?: unknown;
  prompt_template?: string;
  enabled?: boolean;
  fire_count?: number;
  max_fires?: number;
  created_at?: string;
  target_agent_id?: string | null;
  cooldown_secs?: number | null;
  session_mode?: string | null;
}

export interface TriggerPatch {
  pattern?: unknown;
  prompt_template?: string;
  enabled?: boolean;
  max_fires?: number;
  cooldown_secs?: number | null;
  session_mode?: string | null;
  target_agent_id?: string | null;
}

export interface CreateTriggerPayload {
  agent_id: string;
  pattern: unknown;
  prompt_template: string;
  max_fires?: number;
  target_agent_id?: string;
  cooldown_secs?: number;
  session_mode?: string;
}

export interface CronJobItem {
  id?: string;
  enabled?: boolean;
  name?: string;
  /**
   * Cron schedule descriptor. The backend serializes
   * `librefang_types::scheduler::CronSchedule` as a tagged object
   * (`{ kind: "cron" | "every" | "at", … }`), so consumers must narrow
   * before reading fields. Older code paths sometimes received a
   * pre-rendered string; keep the union for back-compat (see
   * `HandsPage.tsx::resolveCronSchedule` for an example consumer).
   */
  schedule?: string | CronScheduleSpec;
  [key: string]: unknown;
}

export interface QueueLaneStatus {
  lane?: string;
  active?: number;
  capacity?: number;
}

export interface QueueConcurrencyConfig {
  main_lane?: number;
  cron_lane?: number;
  subagent_lane?: number;
  trigger_lane?: number;
  default_per_agent?: number;
}

export interface QueueStatusResponse {
  lanes?: QueueLaneStatus[];
  config?: {
    max_depth_per_agent?: number;
    max_depth_global?: number;
    task_ttl_secs?: number;
    concurrency?: QueueConcurrencyConfig;
  };
}

export interface AuditEntry {
  seq?: number;
  timestamp?: string;
  agent_id?: string;
  action?: string;
  detail?: string;
  outcome?: string;
  hash?: string;
}

export interface AuditRecentResponse {
  items?: AuditEntry[];
  /** @deprecated #3842 — use `items`. Populated by older daemons only. */
  entries?: AuditEntry[];
  total?: number;
  offset?: number;
  limit?: number;
  tip_hash?: string;
}

export interface AuditVerifyResponse {
  valid?: boolean;
  entries?: number;
  tip_hash?: string;
  warning?: string;
  error?: string;
  // External tip-anchor (#3339): "ok" — anchor matches DB tip;
  // "diverged" — anchor disagrees with DB tip (forgery suspected);
  // "none" — no anchor configured (chain is self-consistent only).
  anchor_status?: "ok" | "diverged" | "none";
  anchor_enabled?: boolean;
  anchor_path?: string | null;
}

export interface ApprovalItem {
  id: string;
  agent_id?: string;
  agent_name?: string;
  tool_name?: string;
  description?: string;
  action_summary?: string;
  action?: string;
  risk_level?: string;
  requested_at?: string;
  created_at?: string;
  timeout_secs?: number;
  status?: string;
}

export interface SessionListItem {
  session_id: string;
  agent_id?: string;
  message_count?: number;
  context_window_tokens?: number;
  total_tokens?: number;
  input_tokens?: number;
  output_tokens?: number;
  cost_usd?: number;
  duration_ms?: number;
  created_at?: string;
  label?: string | null;
  active?: boolean;
}

export interface SessionDetailResponse {
  session_id?: string;
  agent_id?: string;
  message_count?: number;
  context_window_tokens?: number;
  label?: string | null;
  messages?: AgentSessionMessage[];
  created_at?: string;
  model_override?: string | null;
  /**
   * Reasoning effort pinned to this session
   * (`PATCH /api/sessions/{id}/reasoning`), or `null`/absent when nothing is
   * pinned and the agent manifest's default applies. Optional so the field can
   * land after the dashboard does.
   */
  reasoning_effort?: string | null;
  active?: boolean;
  /** Aggregated from `usage_events`; `0` for a session with no metered calls. */
  total_tokens?: number;
  /** Aggregated from `usage_events`; `0` for a session with no metered calls. */
  cost_usd?: number;
  /** First-to-last stamped message span; `null` below two stamped messages. */
  duration_ms?: number | null;
}

export interface MemoryItem {
  id: string;
  content?: string;
  level?: string;
  category?: string | null;
  metadata?: Record<string, unknown>;
  created_at?: string;
  source?: string;
  confidence?: number;
  accessed_at?: string;
  access_count?: number;
  agent_id?: string;
}

export interface MemoryListResponse {
  memories?: MemoryItem[];
  total?: number;
  offset?: number;
  limit?: number;
  // Server signals whether proactive memory is enabled in config so the
  // dashboard can render an explanatory note + fall back to per-agent KV.
  proactive_enabled?: boolean;
}

export interface MemoryStatsResponse {
  total?: number;
  by_agent?: Record<string, number>;
  user_count?: number;
  session_count?: number;
  agent_count?: number;
  categories?: Record<string, number>;
  enabled?: boolean;
  auto_memorize_enabled?: boolean;
  auto_retrieve_enabled?: boolean;
  llm_extraction?: boolean;
  // Mirrors MemoryListResponse — see field doc above.
  proactive_enabled?: boolean;
}

// Per-agent KV pair returned by `GET /api/memory/agents/:id/kv`.
//
// `created_at` and `source` are best-effort: the underlying substrate may not
// populate them today, so the dashboard treats them as optional.
export interface AgentKvPair {
  key: string;
  value: unknown;
  source?: string;
  created_at?: string;
}

export interface AgentKvResponse {
  kv_pairs?: AgentKvPair[];
}

export interface UsageSummaryResponse {
  total_input_tokens?: number;
  total_output_tokens?: number;
  total_cost_usd?: number;
  call_count?: number;
  total_tool_calls?: number;
}

export interface UsageByModelItem {
  model?: string;
  total_cost_usd?: number;
  total_input_tokens?: number;
  total_output_tokens?: number;
  call_count?: number;
}

export interface ModelPerformanceItem {
  model?: string;
  total_cost_usd?: number;
  total_input_tokens?: number;
  total_output_tokens?: number;
  call_count?: number;
  avg_latency_ms?: number;
  min_latency_ms?: number;
  max_latency_ms?: number;
  /**
   * Nearest-rank 95th-percentile latency for the window (#8062).
   *
   * The percentile an SLO is written against — `avg_latency_ms` hides the tail and `max_latency_ms` is a single outlier.
   */
  p95_latency_ms?: number;
  cost_per_call?: number;
  avg_latency_per_call?: number;
}

export interface UsageByAgentItem {
  agent_id?: string;
  name?: string;
  total_tokens?: number;
  tool_calls?: number;
  cost?: number;
  /**
   * Prompt / completion split, so a chatty agent is distinguishable from an expensive one.
   * Both are served by `GET /api/usage`.
   */
  input_tokens?: number;
  output_tokens?: number;
  /** Same value as `cost`; the handler emits both names. */
  total_cost_usd?: number;
  call_count?: number;
  /**
   * `true` for a hand rather than a top-level agent. A hand's spend is real money, so the page labels these rows instead of dropping them.
   */
  is_hand?: boolean;
}

export interface UsageDailyItem {
  date?: string;
  cost_usd?: number;
  tokens?: number;
  calls?: number;
}

export interface UsageDailyResponse {
  days?: UsageDailyItem[];
  today_cost_usd?: number;
  /**
   * Timestamp of the oldest stored usage event, or `null` when the table is empty.
   * Deliberately NOT filtered by the selected range — it answers "how far back does the stored data go".
   *
   * Despite the `_date` suffix this is `MIN(timestamp)`, so it carries a full RFC 3339 instant rather than a bare `YYYY-MM-DD`.
   * Render the first 10 characters for a day.
   */
  first_event_date?: string | null;
  /**
   * `usage.retention_days` from `config.toml` (#8062). `0` means the retention sweep is disabled and the table grows without bound.
   *
   * Paired with `first_event_date` this distinguishes "this deployment is young" from "the sweep already pruned the rest", which a cost report needs before anyone reads a total as complete.
   */
  retention_days?: number;
}

/**
 * Inclusive reporting window accepted by every `/api/usage*` endpoint (#7891).
 *
 * Both bounds are `YYYY-MM-DD` **UTC calendar days** — see `lib/usageRange.ts` for why the dashboard resolves its presets in UTC rather than local time.
 * An omitted bound means unbounded on that side; a malformed one is a `400`, so callers normalize before passing values in.
 */
export interface UsageRangeParams {
  start_date?: string;
  end_date?: string;
}

function usageRangeQuery(
  range: UsageRangeParams = {},
  extra: Record<string, string | number | undefined> = {},
): string {
  const params = new URLSearchParams();
  if (range.start_date) params.set("start_date", range.start_date);
  if (range.end_date) params.set("end_date", range.end_date);
  for (const [key, value] of Object.entries(extra)) {
    if (value !== undefined) params.set(key, String(value));
  }
  const qs = params.toString();
  return qs ? `?${qs}` : "";
}

export interface CommsNode {
  id: string;
  name?: string;
  state?: string;
  model?: string;
}

export interface CommsEdge {
  from?: string;
  to?: string;
  kind?: string;
}

export interface CommsTopology {
  nodes?: CommsNode[];
  edges?: CommsEdge[];
}

export interface CommsEventItem {
  id?: string;
  timestamp?: string;
  kind?: string;
  source_id?: string;
  source_name?: string;
  target_id?: string;
  target_name?: string;
  detail?: string;
}

export interface HandRequirementItem {
  key?: string;
  label?: string;
  satisfied?: boolean;
  optional?: boolean;
  type?: string;
  description?: string;
}

export interface HandDefinitionItem {
  id: string;
  name?: string;
  description?: string;
  category?: string;
  icon?: string;
  tools?: string[];
  requirements_met?: boolean;
  active?: boolean;
  degraded?: boolean;
  requirements?: HandRequirementItem[];
  dashboard_metrics?: number;
  has_settings?: boolean;
  settings_count?: number;
  /** True when the hand was installed by the user (lives under
   *  `home/workspaces/{id}`). Built-in hands shipped by librefang-registry
   *  report false and cannot be uninstalled. */
  is_custom?: boolean;
}

export interface HandInstanceItem {
  instance_id: string;
  hand_id?: string;
  hand_name?: string;
  hand_icon?: string;
  status?: string;
  agent_id?: string;
  agent_name?: string;
  agent_ids?: Record<string, string>;
  coordinator_role?: string;
  activated_at?: string;
  updated_at?: string;
}

export interface HandStatsResponse {
  instance_id?: string;
  hand_id?: string;
  status?: string;
  agent_id?: string;
  metrics?: Record<string, { value?: unknown; format?: string }>;
}

export interface GoalItem {
  id: string;
  title?: string;
  description?: string;
  parent_id?: string;
  agent_id?: string;
  status?: string;
  progress?: number;
  /** Opt into the verifier gate, the evaluator and captured lessons. */
  loop_engineering?: boolean;
  /** Agent that judges the worker's output; only used with loop_engineering. */
  verify_agent_id?: string;
  /** Model that judges goal completion; only used with loop_engineering. */
  evaluator_model?: string;
  /**
   * Pause between the autonomous runner's loop iterations, in seconds.
   * Absent means the compiled default (2s). Applies to every run, not only
   * loop-engineered ones.
   */
  tick_interval_secs?: number;
  created_at?: string;
  updated_at?: string;
}

const DEFAULT_TIMEOUT_MS = 30_000;
const DEFAULT_POST_TIMEOUT_MS = 60_000;
const LONG_RUNNING_TIMEOUT_MS = 300_000;

// Global 401 handler — set by App.tsx to trigger login screen
let _onUnauthorized: (() => void) | null = null;
let _unauthorizedFired = false;
export function setOnUnauthorized(fn: (() => void) | null) {
  _onUnauthorized = fn;
  _unauthorizedFired = false;
}

export function getStoredApiKey(): string {
  // #3620: Prefer sessionStorage (tab-scoped, not persisted to disk) over
  // localStorage to reduce the XSS exfil window. Fall back to localStorage so
  // tokens stored by older versions of the dashboard keep working.
  return (
    sessionStorage.getItem("librefang-api-key") ||
    localStorage.getItem("librefang-api-key") ||
    ""
  );
}

export function authHeader(): HeadersInit {
  const lang = localStorage.getItem("i18nextLng") || navigator.language || "en";
  const token = getStoredApiKey();
  const headers: HeadersInit = { "Accept-Language": lang };
  if (token) {
    headers["Authorization"] = `Bearer ${token}`;
  }
  return headers;
}

function buildHeaders(headers?: HeadersInit): Headers {
  const merged = new Headers(headers);
  const auth = new Headers(authHeader());
  auth.forEach((value, key) => {
    merged.set(key, value);
  });
  return merged;
}

/**
 * Build an authenticated WebSocket connection (#3620, #3963).
 *
 * The token is passed via the `Sec-WebSocket-Protocol` header using a
 * `bearer.<token>` sub-protocol instead of a `?token=` query parameter, so the
 * token never appears in URLs, server access logs, browser history, or
 * Referer headers.  The server reads the token from the first sub-protocol
 * entry that starts with `bearer.` and echoes it back in the upgrade
 * response (browsers reject the handshake otherwise).
 *
 * Returns `{ url, protocols }` — pass both to `new WebSocket(url, protocols)`.
 */
export function buildAuthenticatedWebSocket(path: string): {
  url: string;
  protocols: string[];
} {
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  const url = `${proto}//${window.location.host}${path}`;
  const token = getStoredApiKey();
  const protocols = token ? [`bearer.${token}`] : [];
  return { url, protocols };
}

async function parseError(response: Response): Promise<ApiError> {
  if (response.status === 401 && _onUnauthorized && !_unauthorizedFired) {
    _unauthorizedFired = true;
    clearApiKey();
    _onUnauthorized();
  }
  return ApiError.fromResponse(response);
}

async function fetchWithTimeout(
  url: string,
  init: RequestInit,
  timeoutMs = DEFAULT_TIMEOUT_MS,
): Promise<Response> {
  const signal = AbortSignal.timeout(timeoutMs);
  try {
    return await fetch(url, { ...init, signal });
  } catch (error) {
    if (error instanceof DOMException && (error.name === "TimeoutError" || error.name === "AbortError")) {
      throw new Error(
        `Request timeout after ${Math.round(timeoutMs / 1000)}s - operation may still be running`,
        { cause: error },
      );
    }
    throw error;
  }
}

async function get<T>(path: string): Promise<T> {
  const response = await fetchWithTimeout(path, { headers: buildHeaders() });
  if (!response.ok) {
    throw await parseError(response);
  }
  return (await response.json()) as T;
}

// Paths whose bytes are an image behind the bearer token, so an `<img src>`
// cannot reach them and the caller has to fetch a Blob instead.
//
// The agent avatar arm is anchored on the literal `/avatar` suffix rather than
// left open-ended: `[A-Za-z0-9_-]+` already excludes `/` and `.`, so no id can
// walk out of the segment, and requiring the suffix keeps the allowlist from
// silently covering some future `/api/agents/{id}/anything` that is not an
// image at all.
//
// The user avatar arm is a literal, and that is the whole point of it. A user
// name does not fit `[A-Za-z0-9_-]+`: `encodeURIComponent("Juan Pérez")` is
// `Juan%20P%C3%A9rez`, and `%` is not in the class, so a by-name arm would
// simply fail to fetch that user's picture. Widening the class to carry `%XX`
// would readmit `%2F`, which decodes to `/` — the traversal this allowlist
// exists to stop. `/api/users/me/avatar` has no client-controlled segment at
// all: `me` is a literal and the daemon resolves it from the credential, which
// gives this route the same property `media.rs` claims for the agent one.
const AUTHENTICATED_IMAGE_PATH_RE =
  /^\/api\/(?:(?:uploads|media\/artifacts)\/[A-Za-z0-9_-]+|agents\/[A-Za-z0-9_-]+\/avatar|users\/me\/avatar)$/;

export function isAuthenticatedImagePath(path: string): boolean {
  return AUTHENTICATED_IMAGE_PATH_RE.test(path);
}

export async function fetchAuthenticatedImage(path: string, signal?: AbortSignal): Promise<Blob> {
  if (!isAuthenticatedImagePath(path)) {
    throw new Error("Authenticated image path is not allowed");
  }
  const response = await fetch(path, { headers: buildHeaders(), signal });
  if (!response.ok) {
    throw await parseError(response);
  }
  return response.blob();
}

async function post<T>(
  path: string,
  body: unknown,
  timeout = DEFAULT_POST_TIMEOUT_MS,
  externalSignal?: AbortSignal,
): Promise<T> {
  const controller = new AbortController();
  const timeoutId = setTimeout(() => controller.abort(), timeout);

  // Forward external aborts (e.g. component unmount) into our controller so
  // the fetch is actually cancelled, not just the awaited promise.
  const onExternalAbort = () => controller.abort();
  if (externalSignal) {
    if (externalSignal.aborted) controller.abort();
    else externalSignal.addEventListener("abort", onExternalAbort, { once: true });
  }

  try {
    const response = await fetch(path, {
      method: "POST",
      headers: buildHeaders({
        "Content-Type": "application/json",
      }),
      body: JSON.stringify(body),
      signal: controller.signal
    });
    clearTimeout(timeoutId);
    if (!response.ok) {
      throw await parseError(response);
    }
    return (await response.json()) as T;
  } catch (error) {
    clearTimeout(timeoutId);
    if (externalSignal?.aborted) {
      // Re-throw as DOMException so callers can identify caller-initiated aborts.
      throw new DOMException("Aborted", "AbortError");
    }
    if (error instanceof Error && error.name === "AbortError") {
      throw new Error(
        `Request timeout after ${Math.round(timeout / 1000)}s - operation may still be running`,
        { cause: error },
      );
    }
    throw error;
  } finally {
    if (externalSignal) {
      externalSignal.removeEventListener("abort", onExternalAbort);
    }
  }
}

async function put<T>(path: string, body: unknown): Promise<T> {
  const response = await fetchWithTimeout(path, {
    method: "PUT",
    headers: buildHeaders({ "Content-Type": "application/json" }),
    body: JSON.stringify(body),
  });
  if (!response.ok) {
    throw await parseError(response);
  }
  return (await response.json()) as T;
}

async function patch<T>(path: string, body: unknown): Promise<T> {
  const response = await fetchWithTimeout(path, {
    method: "PATCH",
    headers: buildHeaders({ "Content-Type": "application/json" }),
    body: JSON.stringify(body),
  });
  if (!response.ok) {
    throw await parseError(response);
  }
  return (await response.json()) as T;
}

async function del<T>(path: string): Promise<T> {
  const response = await fetchWithTimeout(path, {
    method: "DELETE",
    headers: buildHeaders({ "Content-Type": "application/json" }),
  });
  if (!response.ok) {
    throw await parseError(response);
  }
  if (response.status === 204 || response.headers.get("content-length") === "0") {
    // 204 No Content — no JSON body. Return an empty object so callers
    // that access optional fields (e.g. r.status on ApiActionResponse)
    // get `undefined` per-field instead of NPE on the root value.
    return {} as T;
  }
  return (await response.json()) as T;
}

async function getText(path: string): Promise<string> {
  const response = await fetchWithTimeout(path, { headers: buildHeaders() });
  if (!response.ok) {
    throw await parseError(response);
  }
  return response.text();
}

async function putText<T>(path: string, body: string): Promise<T> {
  const response = await fetchWithTimeout(path, {
    method: "PUT",
    headers: buildHeaders({ "Content-Type": "text/plain; charset=utf-8" }),
    body,
  });
  if (!response.ok) {
    throw await parseError(response);
  }
  return (await response.json()) as T;
}

async function postText<T>(path: string, body: string): Promise<T> {
  const response = await fetchWithTimeout(path, {
    method: "POST",
    headers: buildHeaders({ "Content-Type": "text/plain; charset=utf-8" }),
    body,
  });
  if (!response.ok) {
    throw await parseError(response);
  }
  return (await response.json()) as T;
}

export async function postQuickInit(): Promise<{ status: string; provider?: string; model?: string; message?: string }> {
  return post("/api/init", {});
}

export async function loadDashboardSnapshot(): Promise<DashboardSnapshot> {
  const snap = await get<{
    health: HealthResponse;
    status: StatusResponse;
    agents: AgentItem[];
    providers: ProviderItem[];
    channels: ChannelItem[];
    skillCount: number;
    workflowCount: number;
    webSearchAvailable: boolean;
  }>("/api/dashboard/snapshot");

  return {
    health: snap.health,
    status: snap.status,
    agents: snap.agents ?? [],
    providers: snap.providers ?? [],
    channels: snap.channels ?? [],
    skillCount: snap.skillCount ?? 0,
    workflowCount: snap.workflowCount ?? 0,
    webSearchAvailable: snap.webSearchAvailable ?? false,
  };
}


export interface AgentModelDetail {
  provider?: string;
  model?: string;
  /**
   * Tri-state on the wire. `null` is the inherit state — the agent has no
   * opinion, so the per-model override supplies the value and, failing that,
   * the system default. It is not zero and not "the default happens to be N".
   */
  max_tokens?: number | null;
  temperature?: number | null;
  top_p?: number | null;
  frequency_penalty?: number | null;
  presence_penalty?: number | null;
  top_k?: number | null;
  min_p?: number | null;
  repeat_penalty?: number | null;
  /** Endpoint limits rather than sampling preferences. */
  context_window?: number | null;
  max_output_tokens?: number | null;
}

export interface AgentDetail {
  id: string;
  name: string;
  /** See {@link AgentProvenance}. `null` for an operator-created agent. */
  provisioned?: AgentProvenance | null;
  model?: AgentModelDetail;
  system_prompt?: string;
  capabilities?: { tools?: boolean; network?: boolean };
  skills?: string[];
  /** Skill assignment mode derived by the backend:
   *  - 'all' — manifest doesn't pin an allowlist (the default).
   *  - 'allowlist' — manifest pinned the list in `skills`.
   *  - 'none' — skills_disabled = true. */
  skills_mode?: "all" | "allowlist" | "none";
  /** MCP servers granted to this agent (`agent.toml: mcp_servers`).
   *  Emitted by `GET /api/agents/{id}` — see `lifecycle.rs: get_agent`. */
  mcp_servers?: string[];
  /** MCP grant mode derived by the backend, mirroring the kernel semantics in `available_tools` (#5855):
   *  - 'none' — empty list, no MCP server is granted.
   *  - 'all' — the list contains `"*"`, every connected server is granted.
   *  - 'allowlist' — only the named servers are granted.
   *  Load-bearing for the Tools tab: MCP tools are granted through this field, NOT through `capabilities_tools` (#6565). */
  mcp_servers_mode?: "all" | "allowlist" | "none";
  /** `agent.toml: mcp_disabled` — hard off switch for every MCP server.
   *  The kernel gates MCP on `!mcp_disabled && !mcp_servers.is_empty()`, so this is load-bearing alongside `mcp_servers` when deciding reachability (#6565). */
  mcp_disabled?: boolean;
  /** `agent.toml: tools_disabled` — hard off switch for every tool. */
  tools_disabled?: boolean;
  /** `agent.toml: skills_disabled` — hard off switch for every skill. */
  skills_disabled?: boolean;
  /** Declared skills the daemon's registry does not have (#7713).
   *  The manifest keeps the name; it activates on the next skills reload. */
  pending_skills?: string[];
  /** Declared MCP servers with no live connection (#7713).
   *  Derived from the live connection pool, not the configured server list, so a
   *  server that is configured here and unreachable is listed rather than hidden. */
  pending_mcp_servers?: string[];
  /** Human-readable schedule summary derived from manifest.schedule:
   *  'manual' for reactive, the cron expression, 'proactive', or
   *  'continuous · Ns'. Matches what `enrich_agent_json` puts on the
   *  list endpoint. */
  schedule?: string;
  tags?: string[];
  mode?: string;
  thinking?: { budget_tokens?: number; stream_thinking?: boolean };
  is_hand?: boolean;
  web_search_augmentation?: "off" | "auto" | "always";
  auto_evolve?: boolean;
  /** Template this agent was spawned from, if any (#8018). */
  source_template?: string;
  /** Tokens the daemon injects into every request for this agent — identity, tools, skills (#7976). */
  injected_footprint_tokens?: number;
  /** See {@link ModelRoutingInertReason}. `null` when routing is live. */
  routing_inert_reason?: ModelRoutingInertReason | null;
}

export async function getAgentDetail(agentId: string): Promise<AgentDetail> {
  return get<AgentDetail>(`/api/agents/${encodeURIComponent(agentId)}`);
}

// ── Workspace identity files (`GET|PUT /api/agents/{id}/files/{filename}`) ──
//
// The daemon reads and writes these as opaque bytes: `read_identity_file`
// returns the file verbatim and the prompt builder injects it under
// `## Identity` (capped at 500 chars), so nothing here is parsed as a schema.
// `filename` is checked against the daemon's `KNOWN_IDENTITY_FILES` allowlist,
// not against anything client-side — a name outside it comes back 400.
//
// A missing file is a 404 on the read (the daemon cannot distinguish "absent"
// from an I/O failure for this route), while the write creates it, so callers
// treat a 404 as "not written yet" rather than as an error to report.

/** Response of `GET /api/agents/{id}/files/{filename}` — a whitelisted identity file's bytes. */
export interface AgentIdentityFile {
  name: string;
  content: string;
  size_bytes: number;
}

/** Response of `PUT /api/agents/{id}/files/{filename}`. */
export interface AgentIdentityFileWriteResult {
  status: string;
  name: string;
  size_bytes: number;
}

export async function getAgentFile(
  agentId: string,
  filename: string,
): Promise<AgentIdentityFile> {
  return get<AgentIdentityFile>(
    `/api/agents/${encodeURIComponent(agentId)}/files/${encodeURIComponent(filename)}`,
  );
}

/** Writes `content` as the whole file — the daemon replaces it, it does not merge. */
export async function setAgentFile(
  agentId: string,
  filename: string,
  content: string,
): Promise<AgentIdentityFileWriteResult> {
  return put<AgentIdentityFileWriteResult>(
    `/api/agents/${encodeURIComponent(agentId)}/files/${encodeURIComponent(filename)}`,
    { content },
  );
}

/** Response of `GET /api/agents/{id}/workspace` — files the agent's tools have
 *  written in its workspace. The daemon walks the workspace itself, capped by
 *  depth and entry count, and never follows a symlink out of it. Paths are
 *  relative to the workspace root and use forward slashes. */
export interface WorkspaceFileEntry {
  path: string;
  size_bytes: number;
  modified_at_unix: number;
}

/** Response of `GET /api/agents/{id}/workspace/{path}`. A file bigger than the
 *  daemon's read cap comes back with `truncated: true` and the first part of
 *  its bytes; a binary file comes back with `binary: true` and no `content`.
 *  Neither is an error, so the caller says what it found instead of catching. */
export interface WorkspaceFileContent {
  path: string;
  size_bytes: number;
  binary: boolean;
  truncated: boolean;
  content: string | null;
}

/** `truncated` means the daemon stopped at one of its caps, so `files` is only
 *  a part of what the workspace holds. */
export interface WorkspaceListing {
  files: WorkspaceFileEntry[];
  truncated: boolean;
}

export async function listAgentWorkspace(agentId: string): Promise<WorkspaceListing> {
  return get<WorkspaceListing>(`/api/agents/${encodeURIComponent(agentId)}/workspace`);
}

export async function getAgentWorkspaceFile(
  agentId: string,
  path: string,
): Promise<WorkspaceFileContent> {
  // Each segment encoded on its own: the daemon captures the rest of the URL as
  // one path, so the separators must stay literal.
  const encoded = path.split("/").map(encodeURIComponent).join("/");
  return get<WorkspaceFileContent>(
    `/api/agents/${encodeURIComponent(agentId)}/workspace/${encoded}`,
  );
}

/** 24-hour KPI rollup for one agent — backs the AgentsPage detail-panel
 *  KPI tiles. See `GET /api/agents/{id}/stats`. */
export interface AgentStats24h {
  sessions_24h: number;
  cost_24h: number;
  p95_latency_ms: number;
  active_now: number;
  samples: number;
  /** Same window-scoped fields, aggregated over the prior 24h (24-48h
   *  ago). Optional so older backends that don't ship the field don't
   *  break the type at runtime — the dashboard already gates on
   *  `live?.prev` and falls back to non-delta subtext. */
  prev?: {
    sessions_24h: number;
    cost_24h: number;
    p95_latency_ms: number;
  };
}

export async function getAgentStats(agentId: string): Promise<AgentStats24h> {
  return get<AgentStats24h>(`/api/agents/${encodeURIComponent(agentId)}/stats`);
}

/** Per-agent turn-level events row from `usage_events`, surfaced via
 *  `GET /api/agents/{id}/events`. Powers the agent-detail Logs tab. */
export interface AgentEventRow {
  timestamp: string;
  model: string;
  provider: string;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  tool_calls: number;
  latency_ms: number;
}

export async function listAgentEvents(
  agentId: string,
  limit = 30,
): Promise<AgentEventRow[]> {
  const data = await get<{ events?: AgentEventRow[] }>(
    `/api/agents/${encodeURIComponent(agentId)}/events?limit=${limit}`,
  );
  return data.events ?? [];
}

/**
 * What produced a stored manifest version, as the kernel's `ManifestVersionStore` writes it.
 *
 * Closed inventory of every `manifest_versions.change_source` token a producer can record:
 * `model`, `skills`, `workspaces`, `channels`, `routing`, `schedule`, `tool-filters` and
 * `mcp-servers` are the per-field setters in `crates/librefang-kernel/src/kernel/agent_state.rs`;
 * `api` is the control-plane persist in `crates/librefang-api/src/routes/agents/{config,lifecycle}.rs`;
 * `provisioning` is the deployment reconcile in `crates/librefang-kernel/src/kernel/provisioning_ops.rs`;
 * `restore` is the manifest-history restore route in `crates/librefang-api/src/routes/agents/observability.rs`;
 * `suspend` / `resume` — plus the `*-persist-failed` variants recorded when the `agent.toml` write
 * fails — come from `persist_agent_enabled` in `crates/librefang-kernel/src/kernel/agent_runtime.rs`;
 * `unknown` is the SQLite column default (`crates/librefang-memory/src/migration.rs`), which no
 * producer writes but an older row can carry.
 * Every entry needs an `agents.detail.manifest_change_source.<value>` locale key — render through
 * `manifestChangeSourceLabel` in `lib/changeSource.ts`, never the raw token.
 */
export const MANIFEST_CHANGE_SOURCES = [
  "model",
  "skills",
  "workspaces",
  "channels",
  "routing",
  "schedule",
  "tool-filters",
  "mcp-servers",
  "api",
  "provisioning",
  "restore",
  "suspend",
  "resume",
  "suspend-persist-failed",
  "resume-persist-failed",
  "unknown",
] as const;
export type ManifestChangeSource = (typeof MANIFEST_CHANGE_SOURCES)[number];

/** One snapshot in an agent's manifest version history. */
export interface ManifestVersionEntry {
  id: number;
  agent_id: string;
  agent_name: string;
  timestamp: string;
  manifest_toml: string;
  // The column is free text on the server, so a producer this list does not know yet still type-checks and renders verbatim.
  change_source: ManifestChangeSource | (string & {});
}

export async function getAgentManifestHistory(
  agentId: string,
  limit = 30,
): Promise<ManifestVersionEntry[]> {
  const data = await get<{ versions?: ManifestVersionEntry[] }>(
    `/api/agents/${encodeURIComponent(agentId)}/manifest-history?limit=${limit}`,
  );
  return data.versions ?? [];
}

/** POST /api/agents/{id}/manifest-history/{version_id}/restore. */
export async function restoreAgentManifestVersion(
  agentId: string,
  versionId: number,
): Promise<{ status: string; agent_id: string; restored_version_id: number }> {
  return post(`/api/agents/${encodeURIComponent(agentId)}/manifest-history/${versionId}/restore`, {});
}

/**
 * PATCH /api/agents/{id}/config.
 *
 * The numeric knobs are tri-state: omit a key to leave it unchanged, send
 * `null` to hand the field back to inherit, send a number to pin it for this
 * agent. A pinned value wins over the per-model override.
 *
 * An over-limit value is reported in `warnings` and stored as sent — never
 * clamped. See `librefang_types::inference_params`.
 */
export async function patchAgentConfig(
  agentId: string,
  config: {
    max_tokens?: number | null;
    model?: string;
    provider?: string;
    temperature?: number | null;
    top_p?: number | null;
    frequency_penalty?: number | null;
    presence_penalty?: number | null;
    top_k?: number | null;
    min_p?: number | null;
    repeat_penalty?: number | null;
    context_window?: number | null;
    max_output_tokens?: number | null;
    web_search_augmentation?: "off" | "auto" | "always";
  },
): Promise<ApiActionResponse> {
  return patch<ApiActionResponse>(
    `/api/agents/${encodeURIComponent(agentId)}/config`,
    config,
  );
}

function trimOptionalHandRuntimeString(value: string | undefined): string | undefined {
  if (value === undefined) {
    return undefined;
  }
  return value.trim();
}

/**
 * Hand runtime PATCH is the only agent-config write path with tri-state string
 * semantics: absent leaves the override untouched, empty string clears it.
 * Keep this serializer scoped to `/hand-runtime-config` so other PATCH payloads
 * do not silently inherit those semantics.
 */
function serializeHandAgentRuntimeConfigPatch(config: {
  max_tokens?: number | null;
  model?: string;
  provider?: string;
  temperature?: number | null;
  api_key_env?: string;
  base_url?: string;
  web_search_augmentation?: "off" | "auto" | "always";
}): {
  max_tokens?: number;
  model?: string;
  provider?: string;
  temperature?: number;
  api_key_env?: string;
  base_url?: string;
  web_search_augmentation?: "off" | "auto" | "always";
} {
  return {
    ...config,
    // A hand override has no per-field clear: `DELETE /hand-runtime-config`
    // drops the whole thing. Dropping the key is therefore the honest
    // translation of `null` here — sending it would read as "leave unchanged"
    // on the backend anyway, and omitting it says the same thing without
    // implying the endpoint supports a clear it does not.
    max_tokens: config.max_tokens ?? undefined,
    temperature: config.temperature ?? undefined,
    api_key_env: trimOptionalHandRuntimeString(config.api_key_env),
    base_url: trimOptionalHandRuntimeString(config.base_url),
  };
}

/** PATCH /api/agents/{id}/hand-runtime-config — partial update of per-agent
 * hand runtime overrides. Empty string for `api_key_env` / `base_url` clears
 * that specific field (tri-state: absent = leave as-is, empty = clear,
 * value = set). Distinct from `/agents/{id}/config` which targets the
 * standalone agent config path. */
export async function patchHandAgentRuntimeConfig(
  agentId: string,
  config: {
    max_tokens?: number | null;
    model?: string;
    provider?: string;
    temperature?: number | null;
    api_key_env?: string;
    base_url?: string;
    web_search_augmentation?: "off" | "auto" | "always";
  },
): Promise<ApiActionResponse> {
  return patch<ApiActionResponse>(
    `/api/agents/${encodeURIComponent(agentId)}/hand-runtime-config`,
    serializeHandAgentRuntimeConfigPatch(config),
  );
}

/** DELETE /api/agents/{id}/hand-runtime-config — drop all per-agent runtime
 * overrides for the hand role, restoring the live manifest to the HAND.toml
 * defaults. The server returns 204 No Content on success, so we bypass the
 * shared `del<T>` helper (which assumes a JSON body) and handle the empty
 * response explicitly. */
export async function clearHandAgentRuntimeConfig(agentId: string): Promise<void> {
  const response = await fetchWithTimeout(
    `/api/agents/${encodeURIComponent(agentId)}/hand-runtime-config`,
    {
      method: "DELETE",
      headers: buildHeaders({ "Content-Type": "application/json" }),
    },
  );
  if (!response.ok) {
    throw await parseError(response);
  }
}

/**
 * Schedule-mode payload accepted by `PATCH /api/agents/{id}`.
 *
 * Mirrors the Rust `librefang_types::agent::ScheduleMode` enum which is
 * `#[serde(rename_all = "snake_case")]` (externally tagged). The unit
 * variant (`reactive`) is the bare string `"reactive"`; the
 * fielded variants are wrapped objects (`{ continuous: { … } }`).
 */
export type AgentSchedulePatch =
  | "reactive"
  | { periodic: { cron: string } }
  | { proactive: { conditions: string[] } }
  | { continuous: { check_interval_secs: number } };

/** PATCH /api/agents/{id} — manifest-level partial updates (name, description,
 * system_prompt, mcp_servers, model, schedule). Distinct from `/agents/{id}/config`
 * which only accepts the model-tuning subset.
 *
 * `manifest_toml`, when present, takes a wholly different path server-side
 * (`lifecycle.rs: patch_agent` — the `PUT /agents/{id}/update` full-manifest
 * replacement folded into this endpoint by #3748): the entire body is parsed
 * as an `AgentManifest` and every other field on this request is ignored.
 * Powers the dashboard's full manifest editor (#7742), seeded from
 * `getAgentManifest` and serialized via `serializeManifestForm`. */
export async function patchAgent(agentId: string, body: { name?: string; description?: string; system_prompt?: string; model?: string; provider?: string; mcp_servers?: string[]; schedule?: AgentSchedulePatch; manifest_toml?: string; auto_evolve?: boolean; expected_version?: string }): Promise<ApiActionResponse> {
  return patch<ApiActionResponse>(`/api/agents/${encodeURIComponent(agentId)}`, body);
}

/** A manifest read with its optimistic-concurrency token (#8424).
 *
 * `version` is the `ETag` of the GET; `PATCH /api/agents/{id}` answers 409
 * when the `expected_version` it is sent no longer matches the manifest, so a
 * save built on a stale read cannot silently undo a concurrent write. */
export interface AgentManifestSnapshot {
  manifest_toml: string;
  version: string | null;
}

// --- Agent visual identity: emoji, colour, avatar image (#8339) ------------

/** Largest avatar the daemon stores, mirroring `MAX_AVATAR_BYTES` in
 *  `crates/librefang-api/src/routes/agents/avatar.rs`.
 *
 *  Duplicated here to fail before spending the upload, not to decide: a stale
 *  copy of this number can only be wrong in the direction of sending bytes the
 *  server then rejects with a 413 that names the real cap. */
export const MAX_AGENT_AVATAR_BYTES = 2 * 1024 * 1024;

/** Image types the daemon accepts as an avatar, mirroring
 *  `librefang_types::media::ALLOWED_IMAGE_TYPES`.
 *
 *  SVG is absent on purpose and its absence is load-bearing: an SVG is XML that
 *  can carry script, and the daemon serves avatars back to a browser. Note the
 *  server decides by sniffing the bytes and ignores both the `Content-Type` we
 *  send and the name of the file, so this list is a courtesy to the person
 *  picking the file — never the check that matters. */
export const ALLOWED_AGENT_AVATAR_TYPES = [
  "image/png",
  "image/jpeg",
  "image/gif",
  "image/webp",
] as const;

/** The same two limits for the signed-in user's avatar (#8339).
 *
 *  Aliases rather than copies: the daemon serves both avatars with one cap
 *  and one type list, and a second literal here could drift out of step with
 *  the first. Named for the user surface so neither editor reads a constant
 *  that belongs to the other. */
export const MAX_USER_AVATAR_BYTES = MAX_AGENT_AVATAR_BYTES;
export const ALLOWED_USER_AVATAR_TYPES = ALLOWED_AGENT_AVATAR_TYPES;


/** The one path an agent's avatar can live at, mirroring
 *  `librefang_types::media::agent_avatar_url`.
 *
 *  Derived from the id rather than read out of the stored `avatar_url` on
 *  purpose. #8349 closed that field to exactly this value or nothing, but it is
 *  validated on write and not on read, so a row written before that change — or
 *  restored from an old backup — could still hold an external URL. Building the
 *  path here means such a row renders the initials instead of sending this
 *  origin's bearer token somewhere nobody chose. */
export function agentAvatarPath(agentId: string): string {
  return `/api/agents/${encodeURIComponent(agentId)}/avatar`;
}

export interface AgentAvatarUploadResult {
  status: string;
  /** Always `/api/agents/{id}/avatar` — the one value `avatar_url` may hold. */
  avatar_url: string;
  content_type: string;
  bytes: number;
}

/** POST /api/agents/{id}/avatar — store an image as this agent's avatar.
 *
 *  The body is the raw bytes and nothing else: no multipart, no filename in a
 *  header, no name in the path. That is the route's design, not an omission —
 *  what lands on disk is `{agent_id}.{ext}` where the id is a UUID the daemon
 *  minted and the extension comes from sniffing the bytes.
 *
 *  Rejects with 423 (Locked) for an agent the deployment provisions — every
 *  identity write to one answers that, not 403 — because setting an avatar
 *  writes `avatar_url` into the manifest identity and the next reconcile would
 *  overwrite it (#6695). */
export async function uploadAgentAvatar(agentId: string, file: Blob): Promise<AgentAvatarUploadResult> {
  const response = await fetchWithTimeout(`/api/agents/${encodeURIComponent(agentId)}/avatar`, {
    method: "POST",
    // The route documents `application/octet-stream` and ignores whatever we
    // send, so claim the honest thing rather than the browser's guess at the
    // file's type — the bytes are what get read either way.
    headers: buildHeaders({ "Content-Type": "application/octet-stream" }),
    body: file,
  });
  if (!response.ok) {
    throw await parseError(response);
  }
  return (await response.json()) as AgentAvatarUploadResult;
}

/** DELETE /api/agents/{id}/avatar — drop the image and clear `avatar_url`.
 *
 *  Succeeds whether or not a file was there: a stored `avatar_url` whose file
 *  is gone renders as a broken image, and clearing the reference is how that
 *  state is escaped. */
export async function deleteAgentAvatar(agentId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/agents/${encodeURIComponent(agentId)}/avatar`);
}

/** PATCH /api/agents/{id}/identity — emoji and colour.
 *
 *  Partial by contract since #6608: a field this body omits keeps its stored
 *  value rather than being cleared, so sending `{ emoji }` alone cannot lose a
 *  colour someone set. Clearing a field is therefore sending it empty, not
 *  omitting it.
 *
 *  `avatar_url` is deliberately not in the accepted payload here. It may only
 *  ever hold `/api/agents/{id}/avatar` or nothing, and the upload and delete
 *  routes above are what write it — an editor for it would be a way to point
 *  the dashboard's own origin at a URL the operator never asked for. */
export async function updateAgentIdentity(
  agentId: string,
  identity: { emoji?: string; color?: string },
): Promise<ApiActionResponse> {
  return patch<ApiActionResponse>(`/api/agents/${encodeURIComponent(agentId)}/identity`, identity);
}


// --- User visual identity (#8339) -------------------------------------------

/** The signed-in user's own avatar.
 *
 *  A literal path rather than `/api/users/{name}/avatar`, and that is the point
 *  of it: a name is a client-controlled segment, and a path built from one
 *  could only be admitted by `AUTHENTICATED_IMAGE_PATH_RE` loosening the
 *  character class that stops a segment escaping — see the note on that regex.
 *  `me` is resolved from the bearer credential on the daemon side, so nothing
 *  in this path was chosen by a caller.
 *
 *  There is deliberately no `userAvatarPath(name)`. The dashboard draws the
 *  signed-in user's picture and nobody else's; an admin surface for other
 *  users' avatars would need one, and would need that regex question answered
 *  first rather than answered by widening a security allowlist. */
export function currentUserAvatarPath(): string {
  return "/api/users/me/avatar";
}

/** What the daemon answers a successful upload with.
 *
 *  No `avatar_url`, deliberately, and the agent side's twin carries one — so the
 *  absence is worth a line rather than looking like an omission. An agent stores
 *  the path in its manifest and the daemon reads it back from there; a user has
 *  no such field. Nothing here needs one either: the dashboard draws the
 *  caller's own picture and takes it from the literal `me` path, which is not a
 *  URL this response could improve on. */
export interface UserAvatarUploadResult {
  status: string;
  content_type: string;
  bytes: number;
}

/** POST /api/users/{name}/avatar — store an image as this user's avatar.
 *
 *  Raw bytes with no multipart and no filename, exactly like the agent route,
 *  and for the same reason: the daemon sniffs the bytes rather than trusting
 *  anything the browser said about them.
 *
 *  The name here is an addressing key, not a filename. The daemon keys the
 *  stored file on `UserId::from_name`, a UUID it derives itself, so no part of
 *  this path reaches the filesystem. */
export async function uploadUserAvatar(name: string, file: Blob): Promise<UserAvatarUploadResult> {
  const response = await fetchWithTimeout(`/api/users/${encodeURIComponent(name)}/avatar`, {
    method: "POST",
    headers: buildHeaders({ "Content-Type": "application/octet-stream" }),
    body: file,
  });
  if (!response.ok) {
    throw await parseError(response);
  }
  return (await response.json()) as UserAvatarUploadResult;
}

/** DELETE /api/users/{name}/avatar — drop the image. */
export async function deleteUserAvatar(name: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/users/${encodeURIComponent(name)}/avatar`);
}

/** PATCH /api/users/{name}/identity — the user's emoji.
 *
 *  Partial, and tri-state on `emoji`, like the agent twin: an omitted key keeps
 *  the stored glyph, an explicit `null` or `""` clears it, and a string is
 *  validated and stored. The daemon tells absent from `null` with
 *  `deserialize_present_option`, so omitting the key is how a caller says
 *  "leave it" here too.
 *
 *  `avatar_url` is absent from the accepted payload for the same reason it is
 *  absent on the agent side, and one more: a user has no manifest to write it
 *  into. The image is a file and its existence is read off the disk. */
export async function updateUserIdentity(
  name: string,
  identity: { emoji?: string },
): Promise<ApiActionResponse> {
  return patch<ApiActionResponse>(`/api/users/${encodeURIComponent(name)}/identity`, identity);
}

/** GET /api/agents/{id}/manifest — the agent's full manifest as raw TOML.
 *
 * Seeds the dashboard's full manifest editor (#7742): unlike the curated
 * `AgentDetail` shape returned by `getAgentDetail`, this carries every
 * `AgentManifest` field (resources, autonomous, thinking, response_format,
 * routing, context_injection, …), the same content `PATCH .../manifest_toml`
 * writes back. Reflects the live in-memory manifest, not necessarily the
 * on-disk `agent.toml` (they can differ for a moment after a partial PATCH
 * that hasn't flushed to disk yet). */
export async function getAgentManifest(agentId: string): Promise<AgentManifestSnapshot> {
  const response = await fetchWithTimeout(
    `/api/agents/${encodeURIComponent(agentId)}/manifest`,
    { headers: buildHeaders() },
  );
  if (!response.ok) {
    throw await parseError(response);
  }
  return {
    manifest_toml: await response.text(),
    // The ETag is quoted per RFC 9110; the PATCH body carries the bare token.
    version: response.headers.get("ETag")?.replace(/^"|"$/g, "") ?? null,
  };
}

/** Response shape for `GET /api/agents/{id}/channels`. */
export interface AgentChannelsResponse {
  /** Channel-type allowlist currently pinned on the agent. Empty means "all". */
  assigned: string[];
  /** Every channel type configured on this instance (`[[sidecar_channels]]`),
   *  regardless of whether it's assigned to this agent — the picker's option list. */
  available: string[];
  /** 'all' when `assigned` is empty, 'allowlist' otherwise. */
  mode: "all" | "allowlist";
}

/** PUT /api/agents/{id}/channels — replace the agent's channel allowlist
 *  (`agent.toml: channels`). An empty array clears the allowlist, making
 *  the agent reachable from every configured channel again (#7742). */
export async function setAgentChannels(
  agentId: string,
  channels: string[],
  expectedVersion?: string,
): Promise<{ status: string; channels: string[] }> {
  return put<{ status: string; channels: string[] }>(
    `/api/agents/${encodeURIComponent(agentId)}/channels`,
    { channels, ...(expectedVersion ? { expected_version: expectedVersion } : {}) },
  );
}

export interface AgentToolsResponse {
  capabilities_tools?: string[] | null;
  tool_allowlist?: string[] | null;
  tool_blocklist?: string[] | null;
  disabled?: boolean;
}

export interface ToolDefinition {
  name: string;
  description?: string;
  source?: "builtin" | "mcp" | string;
  mcp_server?: string;
}

export async function getAgentTools(agentId: string): Promise<AgentToolsResponse> {
  return get<AgentToolsResponse>(`/api/agents/${encodeURIComponent(agentId)}/tools`);
}

export async function updateAgentTools(
  agentId: string,
  payload: { capabilities_tools?: string[]; tool_allowlist?: string[]; tool_blocklist?: string[] },
  /** Manifest ETag from the open editor; the server answers 409 on a mismatch (#8424). */
  expectedVersion?: string,
): Promise<AgentToolsResponse> {
  return put<AgentToolsResponse>(`/api/agents/${encodeURIComponent(agentId)}/tools`, {
    ...payload,
    ...(expectedVersion ? { expected_version: expectedVersion } : {}),
  });
}

/**
 * Per-agent skill assignment, returned by `GET /api/agents/{id}/skills`.
 *
 * - `assigned`: the manifest allowlist (empty when `mode === "all"`).
 * - `available`: every skill name in the daemon's registry — the pool the
 *   inline assignment UI lets the operator add from.
 * - `mode`: `"all"` (no allowlist; every registry skill is usable),
 *   `"allowlist"` (manifest pins a specific set), or `"none"`
 *   (`skills_disabled = true`; dispatch is off entirely).
 * - `disabled`: mirrors the `none` mode as a boolean for convenience.
 */
export interface AgentSkillsResponse {
  assigned: string[];
  available: string[];
  mode: "all" | "allowlist" | "none";
  disabled: boolean;
  /** Assigned names the registry does not have — declared but not installed (#7713). */
  pending?: string[];
}

export async function getAgentSkills(agentId: string): Promise<AgentSkillsResponse> {
  return get<AgentSkillsResponse>(`/api/agents/${encodeURIComponent(agentId)}/skills`);
}

/**
 * Per-agent MCP server assignment, returned by `GET /api/agents/{id}/mcp_servers`.
 *
 * - `assigned`: the manifest allowlist (`agent.toml: mcp_servers`).
 * - `available`: server names the daemon currently has connected tools for.
 * - `mode`: `"all"` (`["*"]`), `"allowlist"` (a pinned set), or `"none"` (empty list — no server is granted).
 * - `pending`: assigned names with no live connection (#7713). A server that is
 *   configured but unreachable appears here, which is the whole point: it is
 *   indistinguishable from a healthy one in the configured server list.
 */
export interface AgentMcpServersResponse {
  assigned: string[];
  available: string[];
  mode: "all" | "allowlist" | "none";
  pending?: string[];
}

export async function getAgentMcpServers(
  agentId: string,
): Promise<AgentMcpServersResponse> {
  return get<AgentMcpServersResponse>(
    `/api/agents/${encodeURIComponent(agentId)}/mcp_servers`,
  );
}

/**
 * Per-agent channel assignment, returned by `GET /api/agents/{id}/channels`.
 *
 * Two different mechanisms, deliberately reported together:
 *
 * - `assigned` / `available` / `mode` are the manifest allowlist
 *   (`agent.toml: channels`), matched against a bare channel **type** —
 *   `agent_allows_channel` in `librefang-channels` compares
 *   `channel_type_str(&message.channel)` — so `available` is one entry per
 *   type, not per configured instance.
 * - `instances` is the per-instance binding (`[[sidecar_channels]].agent`,
 *   #6131): which specific bot delivers to which agent. Three Telegram bots
 *   are three instances of one type, and only this tells them apart.
 *
 * Reading both from one place is what lets an agent's own editor answer
 * "which of these bots is mine?", which previously could only be seen from
 * the channel's side.
 */
export interface AgentChannelInstance {
  /** `[[sidecar_channels]].name` — unique per instance. */
  name: string;
  /** The channel type this instance speaks; several instances share one. */
  channel_type: string;
  /** Agent this instance delivers to, or `null` when it has no binding. */
  agent: string | null;
  /** True when `agent` is the agent this response is about. */
  bound_to_this_agent: boolean;
  /**
   * Whether `agent` names an agent that exists.
   *
   * A binding to an agent that was never spawned, has been deleted, or is a
   * typo delivers nowhere — `ChannelRouter` resolves the name and skips the
   * binding on a miss. Without this an operator cannot tell "this bot belongs
   * to someone else" from "this bot's messages are being dropped".
   */
  resolves: boolean;
}

export interface AgentChannelsResponse {
  assigned: string[];
  available: string[];
  instances: AgentChannelInstance[];
  mode: "all" | "allowlist";
}

export async function getAgentChannels(
  agentId: string,
): Promise<AgentChannelsResponse> {
  return get<AgentChannelsResponse>(
    `/api/agents/${encodeURIComponent(agentId)}/channels`,
  );
}

/**
 * PUT /api/agents/{id}/skills — replace the agent's skill allowlist.
 *
 * An empty array clears the allowlist, switching the agent back to "all"
 * mode (every registry skill available). A non-empty list is validated
 * against the registry server-side; unknown names are rejected with a 4xx.
 */
export async function setAgentSkills(
  agentId: string,
  skills: string[],
  expectedVersion?: string,
): Promise<{ status: string; skills: string[] }> {
  return put<{ status: string; skills: string[] }>(
    `/api/agents/${encodeURIComponent(agentId)}/skills`,
    { skills, ...(expectedVersion ? { expected_version: expectedVersion } : {}) },
  );
}

// Every caller of `listAgents` (dashboard nav, assignee pickers) wants "the
// whole registry", not a page of it, and none of them paginate — so this is
// a ceiling, not a page size. An install past this many registered agents
// used to drop the tail with nothing left to say it happened; the result's
// `truncated` flag is that signal now (#8596), and callers that treat a
// missing id as "gone" must honour it.
const AGENT_LIST_LIMIT = 500;

export type AgentListResult = { items: AgentItem[]; truncated: boolean };

/**
 * The registry as one page, plus whether the page holds the whole registry.
 *
 * `total` is the server's count *after* its own filtering — owner scoping
 * for non-admin callers, the hand-agent and text filters — so `truncated`
 * means "more agents exist than this page returned" under whichever view
 * the caller is entitled to, never a comparison against an invisible set.
 * `useAgents` splits the two apart again; anything that prunes state from
 * the ids must look at `truncated` first (#8596).
 */
export async function listAgents(
  opts: { includeHands?: boolean } = {},
): Promise<AgentListResult> {
  const params = new URLSearchParams({
    limit: String(AGENT_LIST_LIMIT),
    sort: "last_active",
    order: "desc",
  });
  if (opts.includeHands) {
    params.set("include_hands", "true");
  }
  const data = await get<PaginatedResponse<AgentItem>>(
    `/api/agents?${params.toString()}`,
  );
  const items = data.items ?? [];
  const total = data.total ?? 0;
  return { items, truncated: total > items.length };
}

/**
 * PUT /api/agents/{id}/mcp_servers — replace the agent's MCP server grant
 * list (`agent.toml: mcp_servers`).
 *
 * Distinct from `updateAgentTools` (`PUT /agents/{id}/tools`), which only
 * carries `capabilities_tools` / `tool_allowlist` / `tool_blocklist` — MCP
 * tools are granted through this allowlist instead, not through
 * `capabilities_tools` (#6565). An empty array clears the grant (mode
 * "none"); `["*"]` grants every connected server (mode "all"); anything
 * else pins a specific set of server names (mode "allowlist").
 */
export async function setAgentMcpServers(
  agentId: string,
  mcpServers: string[],
  expectedVersion?: string,
): Promise<{ status: string; mcp_servers: string[] }> {
  return put<{ status: string; mcp_servers: string[] }>(
    `/api/agents/${encodeURIComponent(agentId)}/mcp_servers`,
    {
      mcp_servers: mcpServers,
      ...(expectedVersion ? { expected_version: expectedVersion } : {}),
    },
  );
}

/**
 * Where a catalog row comes from, and therefore whether this API can write it.
 *
 * `"agent-type"` is an operator-authored document under `agent-types/` that the
 * write verbs own. `"agent"` is a live agent's own `agent.toml`, which is listed
 * here because it is spawnable-from but is edited through `/api/agents` — the
 * server refuses a `PUT`/`DELETE` aimed at one, so the editor must not offer the
 * control in the first place (#7731).
 */
export type AgentTypeSource = "agent-type" | "agent";

export interface AgentTemplate {
  name: string;
  description: string;
  provider: string;
  model: string;
  source: AgentTypeSource;
  editable: boolean;
  /**
   * Whether a registry original exists to restore from. Only ever `true` for an
   * `editable` row — an agent type created through `POST /api/templates` or
   * `agent_type_create` has no registry counterpart, so its restore control has
   * nothing to do (#8042).
   */
  from_registry: boolean;
}

/**
 * The flat agent-type shape, as a **patch** (#7740).
 *
 * Every field is optional and the server treats absent and empty as different
 * instructions: an omitted key keeps whatever is on disk, an empty string or
 * empty array clears it. So a partial object is a legitimate save — send only
 * what the form actually edits and everything else on the manifest survives.
 */
export interface AgentTypeSpec {
  name?: string;
  description?: string;
  system_prompt?: string;
  provider?: string;
  model?: string;
  tools?: string[];
  skills?: string[];
}

/**
 * One privacy risk the promotion preview found in a manifest (mirrors
 * `librefang_types::manifest_privacy::Finding`).
 *
 * `removed_by_sanitizer: true` means the published copy already drops the
 * value; `false` means it sits inside a field worth keeping and the operator
 * has to edit it by hand before publishing.
 */
export interface PromotionFinding {
  field: string;
  category: string;
  preview: string;
  removed_by_sanitizer: boolean;
}

/** Read-only privacy pass over a manifest, ahead of promoting it to a shared registry (#7771). */
export interface PromotionPreview {
  requires_review: boolean;
  findings: PromotionFinding[];
  manifest_toml: string | null;
}

export interface AgentTypeDetail {
  name: string;
  source: AgentTypeSource;
  editable: boolean;
  spec: AgentTypeSpec;
  promotion_preview?: PromotionPreview;
  manifest_toml: string;
  /**
   * Top-level keys the submitted TOML carried that `AgentManifest` does not
   * recognize, and which this save therefore dropped (#8028). Present only
   * when non-empty; a client that ignores it is a client whose operator
   * never learns a key silently vanished from their file.
   */
  unknown_keys?: string[];
}

export async function listAgentTemplates(): Promise<AgentTemplate[]> {
  const data = await get<{ templates: AgentTemplate[] }>("/api/templates");
  return data.templates ?? [];
}

export async function getAgentTemplateToml(name: string): Promise<string> {
  return getText(`/api/templates/${encodeURIComponent(name)}/toml`);
}

export async function putAgentTemplateToml(name: string, toml: string): Promise<AgentTypeDetail> {
  return putText<AgentTypeDetail>(`/api/templates/${encodeURIComponent(name)}/toml`, toml);
}

/**
 * Create a new agent type from a full manifest in one write (#8028).
 *
 * Unlike `createAgentType` (the flat-shape `POST /api/templates`, which only
 * ever produces a name+description stub), this claims `name` and writes the
 * caller's complete manifest atomically — there is no intermediate stub and
 * no follow-up `putAgentTemplateToml` call needed.
 */
export async function createAgentTypeFromToml(name: string, toml: string): Promise<AgentTypeDetail> {
  return postText<AgentTypeDetail>(`/api/templates/${encodeURIComponent(name)}/toml`, toml);
}

export async function getAgentType(name: string): Promise<AgentTypeDetail> {
  return get<AgentTypeDetail>(`/api/templates/${encodeURIComponent(name)}`);
}

export async function createAgentType(spec: AgentTypeSpec): Promise<AgentTypeDetail> {
  return post<AgentTypeDetail>("/api/templates", spec);
}

export async function deleteAgentType(name: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/templates/${encodeURIComponent(name)}`);
}

/** Result of promoting an agent type to the public registry as a PR. */
export interface PromoteAgentTypeResult {
  pr_url: string;
  repo: string;
  branch: string;
}

/**
 * Promote an agent type to the configured registry repo as a GitHub PR.
 * Sanitizes the manifest for publication, pushes it to `agent-types/<name>/agent.toml`,
 * and opens a pull request. Requires `GITHUB_TOKEN` on the daemon side.
 */
export async function promoteAgentType(name: string): Promise<PromoteAgentTypeResult> {
  return post<PromoteAgentTypeResult>(`/api/templates/${encodeURIComponent(name)}/promote`, {});
}

/** A single field-level difference between local and registry manifests. */
export interface FieldDiff {
  field: string;
  local: unknown;
  registry: unknown;
}

/** Result of comparing a local agent type with its registry original. */
export interface RegistryDiffResult {
  name: string;
  identical: boolean;
  unlisted_diffs: number;
  diffs: FieldDiff[];
  local_toml: string;
  registry_toml: string;
}

export async function getAgentTypeRegistryDiff(
  name: string,
): Promise<RegistryDiffResult> {
  return get<RegistryDiffResult>(
    `/api/templates/${encodeURIComponent(name)}/registry-diff`,
  );
}

export async function restoreAgentTypeFromRegistry(
  name: string,
): Promise<AgentTypeDetail> {
  return post<AgentTypeDetail>(
    `/api/templates/${encodeURIComponent(name)}/restore`,
    {},
  );
}

// ---------------------------------------------------------------------------
// Template version history
// ---------------------------------------------------------------------------

/**
 * What produced a stored version, as the server writes it.
 *
 * The producers: `routes/agent_templates.rs` records `create` (the flat and raw-TOML creates),
 * `dashboard` (the editor's save), `toml` (a raw-TOML save), `restore` and `registry-restore`,
 * plus `pre-registry-restore`, the snapshot it takes right before `restore_from_registry`
 * overwrites the current file; the kernel records `agent-tool` when the agent-facing
 * `agent_type_create` tool authors a type (`kernel/handles/agent_control.rs`); `unknown` is the
 * SQLite column default (`crates/librefang-memory/src/migration.rs`), which no producer writes
 * but an older row can carry.
 * Every entry needs an `agentTypes.change_source.<value>` locale key — render through `changeSourceLabel` in `lib/changeSource.ts`, never the raw token.
 */
export const CHANGE_SOURCES = [
  "agent-tool",
  "create",
  "dashboard",
  "pre-registry-restore",
  "registry-restore",
  "restore",
  "toml",
  "unknown",
] as const;
export type ChangeSource = (typeof CHANGE_SOURCES)[number];

export interface TemplateVersionEntry {
  id: number;
  template_name: string;
  timestamp: string;
  manifest_toml: string;
  // The column is free text on the server, so a producer this list does not know yet still type-checks and renders verbatim.
  change_source: ChangeSource | (string & {});
}

export async function getTemplateHistory(
  name: string,
  limit = 30,
): Promise<{ versions: TemplateVersionEntry[] }> {
  return get(`/api/templates/${encodeURIComponent(name)}/history?limit=${limit}`);
}

export async function restoreTemplateVersion(
  name: string,
  versionId: number,
): Promise<AgentTypeDetail> {
  return post<AgentTypeDetail>(
    `/api/templates/${encodeURIComponent(name)}/history/${versionId}/restore`,
    {},
  );
}

/**
 * One ephemeral worker run (#6699).
 *
 * `parent` is not a convenience field: an ephemeral worker has no registry entry,
 * so it has no budget, no `[resources]` quota and no tool allowlist of its own.
 * The parent supplies all three, is billed for the run, and caps the worker's
 * tool set — the server refuses a request without one.
 */
export interface SpawnEphemeralRequest {
  parent: string;
  message: string;
  label?: string;
  agent_type?: string;
  system_prompt?: string;
  tools?: string[];
  provider?: string;
  model?: string;
  max_iterations?: number;
}

/** What one ephemeral worker turn produced. The worker itself is already gone. */
export interface SpawnEphemeralResult {
  name: string;
  response: string;
  iterations: number;
  cost_usd?: number;
  tools: string[];
}

export async function spawnEphemeral(
  body: SpawnEphemeralRequest,
): Promise<SpawnEphemeralResult> {
  return post<SpawnEphemeralResult>("/api/agents/spawn-ephemeral", body);
}

export async function deleteAgent(agentId: string): Promise<ApiActionResponse> {
  // Refs #4614 — DELETE requires explicit confirmation. The dashboard
  // already wraps this call in a confirmation modal, so we send the
  // confirm flag here. Without it the API returns 409 with the
  // canonical-UUID data-loss warning.
  return del<ApiActionResponse>(
    `/api/agents/${encodeURIComponent(agentId)}?confirm=true`,
  );
}

/** Body of `POST /api/agents/{id}/clone`.
 *
 *  `new_name` is required by the backend (`CloneAgentRequest` has no serde default), and the struct is `#[serde(deny_unknown_fields)]` — so this shape must stay exactly these three keys or the request 422s (#6566).
 */
export interface CloneAgentPayload {
  new_name: string;
  include_skills?: boolean;
  include_tools?: boolean;
}

export interface CloneAgentResult {
  agent_id: string;
  name: string;
  partial: boolean;
  warnings: string[];
}

export async function cloneAgent(
  agentId: string,
  payload: CloneAgentPayload
): Promise<CloneAgentResult> {
  return post<CloneAgentResult>(`/api/agents/${encodeURIComponent(agentId)}/clone`, payload);
}

export async function stopAgent(agentId: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/agents/${encodeURIComponent(agentId)}/stop`, {});
}

export async function clearAgentHistory(agentId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/agents/${encodeURIComponent(agentId)}/history`);
}

export async function resetAgentSession(agentId: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/agents/${encodeURIComponent(agentId)}/session/reset`, {});
}

export async function loadAgentSession(
  agentId: string,
  sessionId?: string | null,
): Promise<AgentSessionResponse> {
  const qs = sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : "";
  return get<AgentSessionResponse>(`/api/agents/${encodeURIComponent(agentId)}/session${qs}`);
}

/**
 * Context-window usage snapshot for a session.
 *
 * `pct` is `used_tokens / max_context_tokens` clamped to 0..=100 with one
 * decimal; it is an approximate (chars/4 heuristic) estimate, not the
 * provider's exact tokenizer count. `max_context_tokens` is 0 when the model
 * window could not be resolved.
 */
export interface SessionContextResponse {
  used_tokens: number;
  max_context_tokens: number;
  /**
   * Which layer of the precedence chain produced `max_context_tokens` (refs #7774):
   * `agent_override`, `model_override`, `catalog`, `session_hint` or `fallback`.
   */
  max_context_tokens_source: string;
  /**
   * True when `max_context_tokens` is the runtime's own guess rather than a fact
   * about the model, i.e. the source is `fallback`.
   *
   * Render the warning off this flag rather than comparing the source string —
   * the set of source names can grow, the meaning of "assumed" cannot.
   */
  max_context_tokens_assumed: boolean;
  pct: number;
  model: string;
  pressure: string;
}

export async function getAgentSessionContext(
  agentId: string,
  sessionId?: string | null,
): Promise<SessionContextResponse> {
  const qs = sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : "";
  return get<SessionContextResponse>(
    `/api/agents/${encodeURIComponent(agentId)}/session/context${qs}`,
  );
}

export async function sendAgentMessage(
  agentId: string,
  message: string,
  options?: SendAgentMessageOptions,
): Promise<AgentMessageResponse> {
  const body: Record<string, unknown> = { message };
  if (options?.thinking !== undefined) body.thinking = options.thinking;
  // `reasoning_mode`, not `reasoning_effort`: `MessageRequest` on current main
  // denies unknown fields, so the canonical name would 400 a send there. Main
  // reads this key directly; #8616 keeps it as a deprecated alias of
  // `reasoning_effort`. The dashboard sends the key both accept.
  if (options?.reasoning_effort) body.reasoning_mode = options.reasoning_effort;
  if (options?.show_thinking !== undefined) body.show_thinking = options.show_thinking;
  if (options?.session_id) body.session_id = options.session_id;
  if (options?.attachments && options.attachments.length > 0) body.attachments = options.attachments;
  return post<AgentMessageResponse>(
    `/api/agents/${encodeURIComponent(agentId)}/message`,
    body,
    LONG_RUNNING_TIMEOUT_MS,
  );
}

export async function listProviders(): Promise<ProviderItem[]> {
  const data = await get<ProvidersResponse>("/api/providers");
  return data.providers ?? [];
}

// ── Credential pools (#4965) ────────────────────────────────────────────────

/// Per-credential redacted snapshot returned by `GET /api/credential-pools`.
/// `cooldown_remaining_secs` is either a number (seconds until cooldown
/// expires) or the literal string `"permanent"` for keys marked invalid by
/// a 401/403 response.
export interface CredentialPoolKeySnapshot {
  label: string;
  key_hint: string;
  priority: number;
  request_count: number;
  is_exhausted: boolean;
  cooldown_remaining_secs: number | "permanent" | null;
}

export interface CredentialPoolStatus {
  provider: string;
  strategy: "fill_first" | "round_robin" | "random" | "least_used";
  available_count: number;
  total_count: number;
  credentials: CredentialPoolKeySnapshot[];
}

export async function listCredentialPools(): Promise<CredentialPoolStatus[]> {
  return get<CredentialPoolStatus[]>("/api/credential-pools");
}

export async function testProvider(providerId: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/providers/${encodeURIComponent(providerId)}/test`, {});
}

export interface ModelItem {
  id: string;
  display_name?: string;
  provider: string;
  tier?: string;
  // Effective (catalog ∘ operator override). `0` is the catalog's "unknown"
  // sentinel — never a limit. Refs #7774.
  context_window?: number;
  max_output_tokens?: number;
  /**
   * Whether the two capacities above were actually sourced.
   * `false` marks them as discovery placeholders rather than measurements (#7780) — the daemon has
   * to put *some* number in for compaction and budget math, but nothing may present it as measured.
   * Absent on older daemons, where the field did not exist; treat that as `true`.
   */
  limits_known?: boolean;
  input_cost_per_m?: number;
  output_cost_per_m?: number;
  pricing_known?: boolean;
  // Effective (catalog ∘ override) — use for "what the model actually does". Refs #4745.
  supports_tools?: boolean;
  supports_vision?: boolean;
  supports_streaming?: boolean;
  supports_thinking?: boolean;
  /**
   * The model's exact set of accepted reasoning levels, e.g.
   * `["none","minimal","low","medium","high","xhigh","max"]`. Absent on older
   * daemons (and on providers that declare nothing) — callers fall back to the
   * canonical set rather than rendering an empty menu. A level outside this
   * list is never offered. The session route validates what it accepts and
   * does not coerce an unsupported level to a declared one.
   */
  supported_efforts?: string[];
  /**
   * The backend's prepared offer for this model (`ReasoningEffortPolicy::
   * offered()`): the declared rungs plus `none` when the model allows it,
   * already capability-filtered. Served by #8616 and later; absent on older
   * daemons. When present, the dashboard uses it verbatim.
   */
  offered_efforts?: string[];
  /**
   * The level the provider uses when no explicit value is sent — what the
   * "inherit/default" option resolves to.
   */
  default_effort?: string | null;
  /**
   * `false` = the model cannot be switched off (xAI, Kimi K3, Gemini 3+):
   * `none` is not offered.
   */
  off_allowed?: boolean;
  /** `true` = reasoning is mandatory; same effect as `off_allowed: false`. */
  mandatory?: boolean;
  // Provenance of `supports_vision`, resolved through any operator override. Refs #7957.
  // "supported" / "unsupported" mean a source declared it; "unknown" means the boolean above was
  // inferred from the model's name, and the agent loop then keeps sending images rather than
  // stripping them on a guess. Surface it wherever a text-only model is presented as a fact, so an
  // operator can tell "this model cannot see" from "nobody has told us".
  vision_support?: "supported" | "unsupported" | "unknown";
  // Raw catalog defaults — use for "Auto = revert target" in override editors.
  capabilities_catalog?: {
    supports_tools?: boolean;
    supports_vision?: boolean;
    supports_streaming?: boolean;
    supports_thinking?: boolean;
  };
  // Raw catalog capacity limits — the same "Auto = revert target" role for the
  // limit editors. Refs #7774.
  limits_catalog?: {
    context_window?: number;
    max_output_tokens?: number;
  };
  aliases?: string[];
  available?: boolean;
  // Provenance hint. "cli_config" marks a row synthesized from a CLI tool's own
  // live config (codex/claude-code/gemini/qwen) rather than a catalog entry — it
  // is not a user-added custom model, so it must not show a delete control.
  source?: string;
}

// ---------------------------------------------------------------------------
// Model router (profile-based routing)
// ---------------------------------------------------------------------------

export type CostTier = "cheap" | "medium" | "expensive";

export interface ModelProfile {
  name: string;
  tags: string[];
  provider: string;
  model: string;
  context_window?: number;
  cost_tier: CostTier;
  priority: number;
  max_complexity: number;
  description?: string;
}

export interface ModelRouterProfiles {
  enabled: boolean;
  default_profile?: string | null;
  profiles: ModelProfile[];
}

/// The resolved profile catalog: the builtin asset with
/// `~/.librefang/model_profiles.toml` merged over it.
export async function listModelRouterProfiles(): Promise<ModelRouterProfiles> {
  return get<ModelRouterProfiles>("/api/model-router/profiles");
}

/** Why no router chooses an agent's model (#8446).
 *  `"stable_mode"`: the kernel runs in Stable mode, which freezes model choice to `pinned_model` (else the manifest model) and runs neither the profile router nor the tier router. */
export type ModelRoutingInertReason = "stable_mode";

export async function listModels(params?: { provider?: string; tier?: string; available?: boolean }): Promise<{ models: ModelItem[]; total: number; available: number }> {
  const query = new URLSearchParams();
  if (params?.provider) query.set("provider", params.provider);
  if (params?.tier) query.set("tier", params.tier);
  if (params?.available !== undefined) query.set("available", String(params.available));
  const qs = query.toString();
  return get<{ models: ModelItem[]; total: number; available: number }>(`/api/models${qs ? `?${qs}` : ""}`);
}

export async function addCustomModel(model: {
  id: string;
  provider: string;
  display_name?: string;
  context_window?: number;
  max_output_tokens?: number;
  input_cost_per_m?: number;
  output_cost_per_m?: number;
  pricing_known?: boolean;
  supports_tools?: boolean;
  supports_vision?: boolean;
  supports_streaming?: boolean;
}): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/models/custom", model);
}

export async function removeCustomModel(modelId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/models/custom/${encodeURIComponent(modelId)}`);
}

// ── Per-model overrides ─────────────────────────────────────────

export interface ModelOverrides {
  model_type?: "chat" | "speech" | "embedding";
  temperature?: number;
  top_p?: number;
  max_tokens?: number;
  frequency_penalty?: number;
  presence_penalty?: number;
  top_k?: number;
  min_p?: number;
  repeat_penalty?: number;
  reasoning_effort?: string;
  use_max_completion_tokens?: boolean;
  no_system_role?: boolean;
  force_max_tokens?: boolean;
  // Refs #4745: capability overrides — undefined = use catalog default,
  // true/false = force the capability on/off regardless of catalog metadata.
  supports_tools?: boolean;
  supports_vision?: boolean;
  supports_streaming?: boolean;
  supports_thinking?: boolean;
  // Refs #7774: operator corrections to the model's capacity limits —
  // undefined = use the catalog value, a positive number = force it. These are
  // facts about the model, not per-request parameters: `max_tokens` above is the
  // output cap sent on the wire, `max_output_tokens` here is what the model can
  // produce at most.
  context_window?: number;
  max_output_tokens?: number;
  // Refs #8591/#8616: reasoning-effort policy overrides. `supported_efforts`
  // is the model's declared rung set (`[]` = explicitly no enum, `undefined` =
  // inherit the catalog entry), `default_effort` its own default rung. The PUT
  // body is a whole document — an omitted field is cleared — so every saved
  // override must carry these through.
  supported_efforts?: string[];
  default_effort?: string;
  off_allowed?: boolean;
  mandatory?: boolean;
}

export async function getModelOverrides(modelKey: string): Promise<ModelOverrides> {
  return get<ModelOverrides>(`/api/models/overrides/${encodeURIComponent(modelKey)}`);
}

export async function updateModelOverrides(modelKey: string, overrides: ModelOverrides): Promise<ModelOverrides> {
  return put<ModelOverrides>(`/api/models/overrides/${encodeURIComponent(modelKey)}`, overrides);
}

export async function deleteModelOverrides(modelKey: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/models/overrides/${encodeURIComponent(modelKey)}`);
}

export async function setProviderKey(providerId: string, key: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/providers/${encodeURIComponent(providerId)}/key`, { key });
}

export async function deleteProviderKey(providerId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/providers/${encodeURIComponent(providerId)}/key`);
}

export async function enableProvider(providerId: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/providers/${encodeURIComponent(providerId)}/enable`, {});
}

export async function setProviderUrl(providerId: string, baseUrl: string, proxyUrl?: string): Promise<ApiActionResponse> {
  const body: Record<string, string> = { base_url: baseUrl };
  if (proxyUrl !== undefined) body.proxy_url = proxyUrl;
  return put<ApiActionResponse>(`/api/providers/${encodeURIComponent(providerId)}/url`, body);
}

export async function setProviderDiscovery(providerId: string, discoverModels: boolean): Promise<ApiActionResponse> {
  return put<ApiActionResponse>(`/api/providers/${encodeURIComponent(providerId)}/discovery`, {
    discover_models: discoverModels,
  });
}

export async function setDefaultProvider(providerId: string, model?: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/providers/${encodeURIComponent(providerId)}/default`, model ? { model } : {});
}

// ── Media generation API ──────────────────────────────────────────────

export async function listMediaProviders(): Promise<MediaProvider[]> {
  const data = await get<{ providers: MediaProvider[] }>("/api/media/providers");
  return data.providers ?? [];
}

export async function generateImage(req: { prompt: string; provider?: string; model?: string; count?: number; aspect_ratio?: string }): Promise<MediaImageResult> {
  return post<MediaImageResult>("/api/media/image", req);
}

export interface SpeechResult {
  url: string;
  format: string;
  provider: string;
  model: string;
  duration_ms?: number;
  sample_rate?: number;
}

export async function synthesizeSpeech(req: { text: string; provider?: string; model?: string; voice?: string; format?: string; language?: string; speed?: number }): Promise<SpeechResult> {
  return post<SpeechResult>("/api/media/speech", req);
}

export async function transcribeAudio(audioBlob: Blob): Promise<{ text: string; provider: string; model: string }> {
  const response = await fetchWithTimeout("/api/media/transcribe", {
    method: "POST",
    headers: buildHeaders({ "Content-Type": audioBlob.type || "audio/webm" }),
    body: audioBlob,
  }, LONG_RUNNING_TIMEOUT_MS);
  if (!response.ok) {
    throw await parseError(response);
  }
  return (await response.json()) as { text: string; provider: string; model: string };
}

// HTTP header values must be visible-ASCII (RFC 7230). Browsers reject
// non-ASCII bytes in fetch headers, so we replace anything outside
// 0x20–0x7e (and the header-breaking quote/CR/LF) with `_` before sending
// the original filename. This loses fidelity for unicode names but never
// throws, and keeps the server-side label render-safe — no decode pass
// needed at display time.
function sanitizeFilenameForHeader(name: string): string {
  return name.replace(/[^\x20-\x7e]|["\r\n]/g, "_");
}

// Upload a chat attachment for an agent. Body is the raw file bytes; backend
// expects `Content-Type` to match the file MIME and `X-Filename` for the
// original name. Server-side limits: the operator-configurable
// `max_upload_size_bytes` (10MB default, read via `GET /api/config`) and an
// exact MIME allowlist (image/audio/text/pdf) — callers should still
// pre-validate to fail fast.
export async function uploadAgentFile(agentId: string, file: File): Promise<AgentFileUploadResult> {
  const response = await fetchWithTimeout(
    `/api/agents/${encodeURIComponent(agentId)}/upload`,
    {
      method: "POST",
      headers: buildHeaders({
        "Content-Type": file.type || "application/octet-stream",
        "X-Filename": sanitizeFilenameForHeader(file.name),
      }),
      body: file,
    },
    LONG_RUNNING_TIMEOUT_MS,
  );
  if (!response.ok) {
    throw await parseError(response);
  }
  return (await response.json()) as AgentFileUploadResult;
}

export async function submitVideo(req: { prompt: string; provider?: string; model?: string }): Promise<MediaVideoSubmitResult> {
  return post<MediaVideoSubmitResult>("/api/media/video", req);
}

export async function pollVideo(taskId: string, provider: string): Promise<MediaVideoStatus> {
  return get<MediaVideoStatus>(`/api/media/video/${encodeURIComponent(taskId)}?provider=${encodeURIComponent(provider)}`);
}

export async function generateMusic(req: { prompt?: string; lyrics?: string; provider?: string; model?: string; instrumental?: boolean }): Promise<MediaMusicResult> {
  return post<MediaMusicResult>("/api/media/music", req);
}

export async function listChannels(): Promise<ChannelItem[]> {
  const data = await get<ChannelsResponse>("/api/channels");
  return data.items ?? [];
}

export interface SidecarSaveResult {
  status: "saved";
  restart_required: boolean;
  hot_actions_applied: string[];
  // Secret-typed field keys whose value is already present in the
  // daemon's process environment (e.g. exported by the launching shell).
  // The dotenv loader's priority puts process env above secrets.env, so
  // those shell-exported values will out-rank the freshly-written
  // secrets.env entry until the operator unsets them and restarts the
  // daemon. Always emitted; empty when no shadow detected.
  shadowed_secrets: string[];
}

// Sidecar channel save (Phase 5, sidecar-channel-configure). Splits values
// across `secrets.env` (secret-typed fields) and `config.toml` (everything
// else + the `[[sidecar_channels]]` boilerplate) on the server. Triggers
// hot-reload of the channels registry; whether the sidecar child needs an
// out-of-band restart is reported via `restart_required`.
//
// `channelType` is always the `SIDECAR_CATALOG` key (`telegram`, `ntfy`, …)
// — it picks the adapter's schema/command/args and never changes across a
// rename. `instanceName` is the `[[sidecar_channels]].name` actually
// written; omit it (or pass the same value as `channelType`) to save the
// type's default single instance, exactly as before multi-instance support.
// Pass a distinct `instanceName` to configure a second (third, …) instance
// of the same catalog type — e.g. two Telegram bots.
export async function saveSidecarConfig(
  channelType: string,
  values: Record<string, string>,
  options: { instanceName?: string; agent?: string | null } = {},
): Promise<SidecarSaveResult> {
  return post<SidecarSaveResult>(
    `/api/channels/sidecar/${encodeURIComponent(channelType)}/configure`,
    {
      values,
      instance_name: options.instanceName,
      agent: options.agent,
    },
  );
}

export interface SidecarRemoveResult {
  status: "removed";
  restart_required: boolean;
  hot_actions_applied: string[];
}

// Remove a configured sidecar channel: rewrites config.toml and stops the child.
export async function removeSidecarConfig(
  name: string,
): Promise<SidecarRemoveResult> {
  return del<SidecarRemoveResult>(
    `/api/channels/sidecar/${encodeURIComponent(name)}`,
  );
}

export async function reloadChannels(): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/channels/reload", {});
}

/** One QR-login lifecycle state, mirrors `QrStatusKind` in the
 * `librefang-channels` crate. Wire form is snake_case per the
 * `#[serde(rename_all = "snake_case")]` on the Rust enum. */
export type QrStatusKind =
  | "pending"
  | "scanning"
  | "confirmed"
  | "expired"
  | "failed";

/** Projection of `ChannelStatus.qr` returned by
 * `GET /api/channels/{name}/qr`. Lifecycle:
 * - `pending` — sidecar fetched a QR; render and wait.
 * - `scanning` — user scanned, platform is finalising.
 * - `confirmed` — login succeeded; the sidecar's in-memory session
 *    continues with the captured credential. The operator follows
 *    the `message` ("set WECHAT_BOT_TOKEN in secrets.env to skip QR
 *    next time") to persist; auto-persist was dropped because the
 *    only available endpoint is a full-form upsert that would wipe
 *    other schema-managed env keys on a partial save.
 * - `expired` / `failed` — terminal failure; show `message`.
 *
 * `updated_at` advances on every state transition so consumers can
 * use it as a cheap diff signal between polls. */
export interface QrState {
  status: QrStatusKind;
  qr_code: string;
  qr_url?: string;
  message?: string;
  expires_at?: string;
  updated_at: string;
}

/** Fetch the current QR-login state for a channel.
 *
 * Returns `null` when the sidecar is running but has not published a
 * QR session yet (HTTP 204 — e.g. WeChat sidecar still authenticating
 * from a cached `WECHAT_BOT_TOKEN`). 404 is surfaced as a thrown
 * `ApiError` like every other route — the caller distinguishes
 * "unknown channel" (impossible if the dashboard listed it) from
 * "sidecar not running" via the message.
 *
 * The pre-migration `wechatQrStart` / `wechatQrStatus` /
 * `whatsappQrStart` / `whatsappQrStatus` quadruple was removed when
 * those adapters migrated to sidecars — the sidecar now drives the
 * QR lifecycle itself and emits `qr_ready` / `qr_status` events, the
 * daemon caches `ChannelStatus.qr`, and this single endpoint reads it. */
export async function getChannelQr(channelName: string): Promise<QrState | null> {
  // The route returns 204 No Content when the sidecar is running but
  // has not published a QR session — e.g. WeChat already authenticated
  // from a cached `WECHAT_BOT_TOKEN`, no scan needed. The shared
  // `get<T>` helper doesn't model that branch (it always parses JSON),
  // so this endpoint uses `fetch` directly.
  const response = await fetch(
    `/api/channels/${encodeURIComponent(channelName)}/qr`,
    { headers: buildHeaders() },
  );
  if (response.status === 204) {
    return null;
  }
  if (!response.ok) {
    throw await parseError(response);
  }
  return (await response.json()) as QrState;
}


export async function listSkills(): Promise<SkillItem[]> {
  const data = await get<SkillsResponse>("/api/skills");
  return data.items ?? [];
}

export async function listTools(): Promise<ToolDefinition[]> {
  const data = await get<{ tools?: ToolDefinition[] } | ToolDefinition[]>("/api/tools");
  if (Array.isArray(data)) return data;
  return data.tools ?? [];
}

export async function installSkill(name: string, hand?: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/skills/install", { name, hand }, LONG_RUNNING_TIMEOUT_MS);
}

export async function uninstallSkill(name: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/skills/uninstall", { name });
}

// Skill evolution APIs
export async function getSkillDetail(name: string): Promise<SkillDetail> {
  return get<SkillDetail>(`/api/skills/${encodeURIComponent(name)}`);
}

export async function createSkill(
  params: {
    name: string;
    description: string;
    prompt_context: string;
    tags?: string[];
  },
  signal?: AbortSignal,
): Promise<EvolutionResult> {
  return post<EvolutionResult>("/api/skills/create", params, undefined, signal);
}

export async function reloadSkills(): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/skills/reload", {});
}

// Skill evolution mutation APIs (dashboard Update/Patch/Rollback/Files flow)
export async function evolveUpdateSkill(name: string, params: {
  prompt_context: string;
  changelog: string;
}): Promise<EvolutionResult> {
  return post<EvolutionResult>(`/api/skills/${encodeURIComponent(name)}/evolve/update`, params);
}

export async function evolvePatchSkill(name: string, params: {
  old_string: string;
  new_string: string;
  changelog: string;
  replace_all?: boolean;
}): Promise<EvolutionResult> {
  return post<EvolutionResult>(`/api/skills/${encodeURIComponent(name)}/evolve/patch`, params);
}

export async function evolveRollbackSkill(name: string): Promise<EvolutionResult> {
  return post<EvolutionResult>(`/api/skills/${encodeURIComponent(name)}/evolve/rollback`, {});
}

export async function evolveDeleteSkill(name: string): Promise<EvolutionResult> {
  return post<EvolutionResult>(`/api/skills/${encodeURIComponent(name)}/evolve/delete`, {});
}

export async function evolveWriteFile(name: string, params: {
  path: string;
  content: string;
}): Promise<EvolutionResult> {
  return post<EvolutionResult>(`/api/skills/${encodeURIComponent(name)}/evolve/file`, params);
}

export async function evolveRemoveFile(name: string, path: string): Promise<EvolutionResult> {
  return del<EvolutionResult>(`/api/skills/${encodeURIComponent(name)}/evolve/file?path=${encodeURIComponent(path)}`);
}

// ---------------------------------------------------------------------------
// Skill version history (#8021)
// ---------------------------------------------------------------------------

/**
 * What produced a stored skill version, as the skill version store writes it (#8021).
 *
 * Closed inventory of every `skill_versions.change_source` token a writer can record:
 * `create` / `update` / `evolve` / `patch` / `rollback` / `delete` / `file-write` /
 * `file-remove` are the versioned evolve writes in
 * `crates/librefang-api/src/routes/skills/skill.rs` (their dashboard endpoints and the
 * agent-facing `skill_evolve_*` tools), where `update` marks a rewrite applied without
 * the evolve editor — a workshop-update approval or a reviewer refinement — and
 * `evolve` marks one made through it; `install` / `uninstall` are
 * `POST /api/skills/install` and `POST /api/skills/uninstall`; `restore` is the
 * history restore route below; `unknown` is the SQLite column default
 * (`crates/librefang-memory/src/migration.rs`), which no producer writes but an older
 * row can carry.
 * Every entry needs a `skills.change_source.<value>` locale key — render through
 * `skillChangeSourceLabel` in `lib/changeSource.ts`, never the raw token.
 */
export const SKILL_CHANGE_SOURCES = [
  "create",
  "update",
  "evolve",
  "patch",
  "rollback",
  "install",
  "uninstall",
  "delete",
  "file-write",
  "file-remove",
  "restore",
  "unknown",
] as const;
export type SkillChangeSource = (typeof SKILL_CHANGE_SOURCES)[number];

/** One snapshot in a skill's version history, `skill.toml` + `prompt_context.md` included. */
export interface SkillHistoryEntry {
  id: number;
  skill_name: string;
  /** Naive UTC, SQLite's `YYYY-MM-DD HH:MM:SS` shape. */
  timestamp: string;
  manifest_toml: string;
  prompt_context: string;
  author: string;
  // The column is free text on the server, so a producer this list does not know yet still type-checks and renders verbatim.
  change_source: SkillChangeSource | (string & {});
}

export async function getSkillHistory(
  name: string,
  limit = 30,
): Promise<SkillHistoryEntry[]> {
  const data = await get<{ versions?: SkillHistoryEntry[] }>(
    `/api/skills/${encodeURIComponent(name)}/history?limit=${limit}`,
  );
  return data.versions ?? [];
}

/** POST /api/skills/{name}/history/{version_id}/restore. */
export async function restoreSkillVersion(
  name: string,
  versionId: number,
): Promise<{ status: string; skill_name: string; restored_version_id: number }> {
  return post(
    `/api/skills/${encodeURIComponent(name)}/history/${versionId}/restore`,
    {},
  );
}

/** Result of proposing an evolved skill to the public registry as a PR. */
export interface ProposeSkillResult {
  /** HTML URL of the opened pull request. */
  pr_url: string;
  /** Upstream registry repo the PR targets (`owner/name`). */
  repo: string;
  /** Head branch created on the fork. */
  branch: string;
}

/**
 * Open a PR contributing this skill to the configured registry repo.
 * Requires a GitHub token (env or vault) on the daemon side; a 401 is
 * returned when none is configured.
 */
export async function proposeSkillToRegistry(name: string): Promise<ProposeSkillResult> {
  return post<ProposeSkillResult>(`/api/skills/${encodeURIComponent(name)}/propose`, {});
}

export interface SupportingFileContents {
  name: string;
  path: string;
  content: string;
  truncated: boolean;
}

export async function getSupportingFile(name: string, path: string): Promise<SupportingFileContents> {
  return get<SupportingFileContents>(`/api/skills/${encodeURIComponent(name)}/file?path=${encodeURIComponent(path)}`);
}

// Skill workshop pending review (#3328)

export type PendingCaptureSource =
  | { kind: "explicit_instruction"; trigger: string }
  | { kind: "user_correction"; trigger: string }
  | { kind: "repeated_tool_pattern"; tools: string; repeat_count: number };

export interface PendingProvenance {
  user_message_excerpt: string;
  assistant_response_excerpt?: string | null;
  turn_index: number;
}

/**
 * Whether a pending candidate creates a brand-new skill or proposes an
 * update/patch to an existing one (#5844 / #5819). Defaults to `"create"`
 * for drafts written before this field existed.
 */
export type PendingCandidateKind = "create" | "update";

export interface PendingCandidate {
  id: string;
  agent_id: string;
  session_id?: string | null;
  /** RFC3339 timestamp set by the workshop when the candidate was captured. */
  captured_at: string;
  source: PendingCaptureSource;
  name: string;
  description: string;
  prompt_context: string;
  provenance: PendingProvenance;
  /** Create vs update/patch. Absent on legacy drafts → treat as `"create"`. */
  kind?: PendingCandidateKind;
  /** For an update: the existing skill this draft proposes to replace. */
  target_skill_id?: string | null;
  /** For an update: the current on-disk version of `target_skill_id`. */
  current_version?: string | null;
  /** For an update: the version the reviewer proposes bumping to on approval. */
  proposed_version?: string | null;
}

// Discriminated on `status`:
//   * `approved` — fresh promotion; `version` carries the new skill's
//     initial version string.
//   * `already_promoted` — the active skill already existed (a previous
//     approve promoted it but the pending-file cleanup failed). The
//     server idempotently dropped the phantom pending row and returned
//     200; no `version` field, since this call did not perform a write.
//     UI should treat both as a successful resolution of the candidate.
export type PendingApprovalResult =
  | {
      status: "approved";
      candidate_id: string;
      skill_name: string;
      version?: string;
      message: string;
    }
  | {
      status: "already_promoted";
      candidate_id: string;
      skill_name: string;
      message: string;
    };

export async function listPendingCandidates(agent?: string): Promise<PendingCandidate[]> {
  const query = agent ? `?agent=${encodeURIComponent(agent)}` : "";
  const data = await get<{ candidates?: PendingCandidate[] }>(`/api/skills/pending${query}`);
  return data.candidates ?? [];
}

export async function getPendingCandidate(id: string): Promise<PendingCandidate> {
  const data = await get<{ candidate: PendingCandidate }>(
    `/api/skills/pending/${encodeURIComponent(id)}`,
  );
  return data.candidate;
}

export async function approvePendingCandidate(id: string): Promise<PendingApprovalResult> {
  return post<PendingApprovalResult>(`/api/skills/pending/${encodeURIComponent(id)}/approve`, {});
}

export async function rejectPendingCandidate(id: string): Promise<{ status: "rejected"; candidate_id: string }> {
  return post<{ status: "rejected"; candidate_id: string }>(
    `/api/skills/pending/${encodeURIComponent(id)}/reject`,
    {},
  );
}

/**
 * Open a PR contributing a *pending* candidate to the configured registry
 * repo, without first approving it into the active registry (#5819). Shares
 * the `ProposeSkillResult` shape with {@link proposeSkillToRegistry}. Requires
 * a GitHub token (env or vault) on the daemon side; a 401 is returned when
 * none is configured.
 */
export async function proposePendingToRegistry(id: string): Promise<ProposeSkillResult> {
  return post<ProposeSkillResult>(
    `/api/skills/pending/${encodeURIComponent(id)}/propose-to-registry`,
    {},
  );
}

// ClawHub types
export interface ClawHubBrowseItem {
  slug: string;
  name: string;
  description: string;
  version: string;
  author?: string;
  stars?: number;
  downloads?: number;
  tags?: string[];
  icon_url?: string;
  updated_at?: number;
  score?: number;
}

export interface ClawHubBrowseResponse {
  items: ClawHubBrowseItem[];
  next_cursor?: string;
}

export interface ClawHubSkillDetail {
  slug: string;
  name: string;
  description: string;
  version: string;
  author: string;
  stars: number;
  downloads: number;
  tags: string[];
  readme: string;
  icon_url?: string;
  is_installed?: boolean;
  installed?: boolean;
}

// ClawHub API
export async function clawhubBrowse(sort?: string, limit?: number, cursor?: string): Promise<ClawHubBrowseResponse> {
  const params = new URLSearchParams();
  if (sort) params.set("sort", sort);
  if (limit) params.set("limit", String(limit));
  if (cursor) params.set("cursor", cursor);
  return get<ClawHubBrowseResponse>(`/api/clawhub/browse?${params}`);
}

export async function clawhubSearch(query: string): Promise<ClawHubBrowseResponse> {
  return get<ClawHubBrowseResponse>(`/api/clawhub/search?q=${encodeURIComponent(query)}`);
}

export async function clawhubGetSkill(slug: string): Promise<ClawHubSkillDetail> {
  return get<ClawHubSkillDetail>(`/api/clawhub/skill/${encodeURIComponent(slug)}`);
}

export async function clawhubInstall(slug: string, version?: string, hand?: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(
    "/api/clawhub/install",
    { slug, version: version || "latest", hand },
    LONG_RUNNING_TIMEOUT_MS
  );
}

// ── ClawHub China mirror API (mirror-cn.clawhub.com) ──

export async function clawhubCnBrowse(sort?: string, limit?: number, cursor?: string): Promise<ClawHubBrowseResponse> {
  const params = new URLSearchParams();
  if (sort) params.set("sort", sort);
  if (limit) params.set("limit", String(limit));
  if (cursor) params.set("cursor", cursor);
  return get<ClawHubBrowseResponse>(`/api/clawhub-cn/browse?${params}`);
}

export async function clawhubCnSearch(query: string): Promise<ClawHubBrowseResponse> {
  return get<ClawHubBrowseResponse>(`/api/clawhub-cn/search?q=${encodeURIComponent(query)}`);
}

export async function clawhubCnGetSkill(slug: string): Promise<ClawHubSkillDetail> {
  return get<ClawHubSkillDetail>(`/api/clawhub-cn/skill/${encodeURIComponent(slug)}`);
}

export async function clawhubCnInstall(slug: string, version?: string, hand?: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(
    "/api/clawhub-cn/install",
    { slug, version: version || "latest", hand },
    LONG_RUNNING_TIMEOUT_MS
  );
}

// ── Skillhub API ─────────────────────────────────────

export async function skillhubSearch(query: string): Promise<ClawHubBrowseResponse> {
  return get<ClawHubBrowseResponse>(`/api/skillhub/search?q=${encodeURIComponent(query)}&limit=20`);
}

export async function skillhubBrowse(sort?: string): Promise<ClawHubBrowseResponse> {
  const params = new URLSearchParams();
  if (sort) params.set("sort", sort);
  params.set("limit", "50");
  return get<ClawHubBrowseResponse>(`/api/skillhub/browse?${params}`);
}

export async function skillhubInstall(slug: string, hand?: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/skillhub/install", { slug, hand }, LONG_RUNNING_TIMEOUT_MS);
}

export async function skillhubGetSkill(slug: string): Promise<ClawHubSkillDetail> {
  return get<ClawHubSkillDetail>(`/api/skillhub/skill/${encodeURIComponent(slug)}`);
}

// ── FangHub (official LibreFang registry skills) ──────

export interface FangHubSkill {
  name: string;
  description: string;
  version: string;
  author?: string;
  tags?: string[];
  is_installed: boolean;
}

export interface FangHubListResponse {
  skills: FangHubSkill[];
  total: number;
}

export async function fanghubListSkills(): Promise<FangHubListResponse> {
  return get<FangHubListResponse>("/api/skills/registry");
}

// ── Workflow Templates ────────────────────────────────

export interface TemplateParameter {
  name: string;
  description?: string;
  param_type?: string;
  default?: unknown;
  required?: boolean;
}

export interface TemplateI18n {
  name?: string;
  description?: string;
}

export interface WorkflowTemplate {
  id: string;
  name: string;
  description?: string;
  category?: string;
  tags?: string[];
  parameters?: TemplateParameter[];
  steps?: WorkflowStep[];
  i18n?: Record<string, TemplateI18n>;
}

export async function listWorkflowTemplates(q?: string, category?: string): Promise<WorkflowTemplate[]> {
  const params = new URLSearchParams();
  if (q) params.set("q", q);
  if (category) params.set("category", category);
  const qs = params.toString();
  const data = await get<{ templates?: WorkflowTemplate[] }>(`/api/workflow-templates${qs ? `?${qs}` : ""}`);
  return data.templates ?? [];
}

export async function getWorkflowTemplate(id: string): Promise<WorkflowTemplate> {
  return get<WorkflowTemplate>(`/api/workflow-templates/${encodeURIComponent(id)}`);
}

export async function instantiateTemplate(id: string, params: Record<string, unknown>): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/workflow-templates/${encodeURIComponent(id)}/instantiate`, params);
}

export async function listWorkflows(): Promise<WorkflowItem[]> {
  const data = await get<PaginatedResponse<WorkflowItem>>("/api/workflows");
  return data.items ?? [];
}

export async function createWorkflow(payload: {
  name: string;
  description?: string;
  steps: Array<{
    name: string;
    agent_name?: string;
    agent_id?: string;
    prompt: string;
    timeout_secs?: number;
  }>;
  layout?: unknown;
}): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/workflows", payload).then((r) => ({
    ...r,
    id: r.id ?? (r as { workflow_id?: string }).workflow_id,
  }));
}

export async function getWorkflow(workflowId: string): Promise<WorkflowItem> {
  return get<WorkflowItem>(`/api/workflows/${encodeURIComponent(workflowId)}`);
}

// `input` may be a plain string (free-text `{{input}}`) or an object whose
// keys bind to `{{key}}` placeholders in step prompts — the backend
// serialises an object body so the engine's per-key seeding resolves
// declared parameters (e.g. `{{challenge}}`) at run time.
export type WorkflowRunInput = string | Record<string, unknown>;

export async function runWorkflow(
  workflowId: string,
  input: WorkflowRunInput,
): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/workflows/${encodeURIComponent(workflowId)}/run`, {
    input
  }, LONG_RUNNING_TIMEOUT_MS); // 5 min timeout — workflows run multiple LLM steps
}

export async function deleteWorkflow(workflowId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/workflows/${encodeURIComponent(workflowId)}`);
}

export async function updateWorkflow(workflowId: string, payload: {
  name?: string;
  description?: string;
  steps?: Array<{
    name: string;
    agent_name?: string;
    agent_id?: string;
    prompt: string;
    timeout_secs?: number;
  }>;
  layout?: unknown;
}): Promise<WorkflowItem> {
  return put<WorkflowItem>(`/api/workflows/${encodeURIComponent(workflowId)}`, payload);
}

export async function listWorkflowRuns(workflowId: string): Promise<WorkflowRunItem[]> {
  return get<WorkflowRunItem[]>(`/api/workflows/${encodeURIComponent(workflowId)}/runs`);
}

/**
 * Re-run a previous run with its original parameters.
 *
 * The backend reads the workflow + input off the stored run (not caller-supplied
 * params), so this is a faithful, non-destructive repeat of what executed. The
 * original run is left untouched; a fresh run is queued and `{ run_id }` of the
 * new run is returned.
 */
export async function rerunWorkflowRun(runId: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(
    `/api/workflows/runs/${encodeURIComponent(runId)}/rerun`,
    {},
    LONG_RUNNING_TIMEOUT_MS, // queues a multi-step LLM run
  );
}

/** Per-step execution result returned by run/detail endpoints. */
export interface WorkflowStepResult {
  step_name: string;
  agent_id?: string;
  agent_name: string;
  /** The actual prompt sent to the agent after variable expansion. */
  prompt: string;
  output: string;
  input_tokens: number;
  output_tokens: number;
  duration_ms: number;
  /** Step-level failure message; present on the step that failed. */
  error?: string;
  /**
   * Variable bindings live at this step, as `routes/workflows/workflow.rs`
   * serialises them from `StepResult::variables`.
   *
   * Optional because a run recorded before the field existed carries no
   * snapshot; every current construction site populates it through
   * `snapshot_variables`.
   */
  variables?: Record<string, string>;
}

/** Full detail for a single workflow run. */
export interface WorkflowRunDetail {
  id: string;
  workflow_id: string;
  workflow_name: string;
  input: string;
  state: string;
  output?: string;
  error?: string;
  started_at: string;
  completed_at?: string | null;
  step_results: WorkflowStepResult[];
  total_steps?: number;
}

/** Per-step preview returned by dry-run. */
export interface DryRunStepPreview {
  step_name: string;
  agent_name?: string;
  agent_found: boolean;
  resolved_prompt: string;
  skipped: boolean;
  skip_reason?: string;
  /** Why the resolved agent cannot satisfy the step's `required_skills` (#7721).
   *  Present only for a mismatch, and it is a step-level failure: the run stops here, so the dry run reports `valid: false` even though `agent_found` is true. */
  skill_error?: string | null;
}

/** Response from the dry-run endpoint. */
export interface DryRunResult {
  valid: boolean;
  steps: DryRunStepPreview[];
}

/**
 * Validate a workflow without making any LLM calls.
 * Returns per-step previews with resolved prompts and agent resolution status.
 */
export async function dryRunWorkflow(
  workflowId: string,
  input: WorkflowRunInput,
): Promise<DryRunResult> {
  return post<DryRunResult>(
    `/api/workflows/${encodeURIComponent(workflowId)}/dry-run`,
    { input },
    30000
  );
}

/** Fetch full detail for a single workflow run (includes step-level I/O). */
export async function getWorkflowRun(runId: string): Promise<WorkflowRunDetail> {
  return get<WorkflowRunDetail>(`/api/workflows/runs/${encodeURIComponent(runId)}`);
}

// ---------------------------------------------------------------------------
// HITL operator-step pause inspection + resolution (#4977).
//
// Wire shape mirrors `OperatorAction` on the Rust side. Verbs are
// snake_case (`approve` / `reject` / `edit` / `freeform_input` /
// `provide_input`); `provide_input` carries the additional `field`
// name. `edit` / `freeform_input` / `provide_input` require a non-empty
// `payload`; the rest ignore it.
// ---------------------------------------------------------------------------

/** Discriminator for the action verbs the operator may invoke at a paused
 *  operator step. Matches `OperatorAction` serde shape exactly. */
export type OperatorActionVerb =
  | "approve"
  | "reject"
  | "edit"
  | "freeform_input"
  | "provide_input";

/** One element of the `actions` array returned by the inspect endpoint. */
export type OperatorActionDescriptor =
  | "approve"
  | "reject"
  | "edit"
  | "freeform_input"
  | { provide_input: { field: string } };

/** Snapshot of a single paused operator-step pause — what the dashboard
 *  renders to drive the action-button UI. */
export interface OperatorPause {
  /** Workflow run id (string-encoded `WorkflowRunId`). */
  run_id: string;
  /** Workflow definition id. */
  workflow_id: string;
  /** Workflow name (denormalised for the worklist row). */
  workflow_name: string;
  /** Name of the operator step holding the run paused. */
  step_name: string;
  /** Index of the operator step inside the workflow's step list. */
  operator_step_index: number;
  /** Output of the step that ran immediately before the operator step —
   *  the thing the operator must review. */
  artifact: string;
  /** Actions the workflow author authorised at this step. */
  actions: OperatorActionDescriptor[];
  /** ISO-8601 run start time. */
  started_at: string;
  /** ISO-8601 pause time. Null only in the race window between pause and
   *  state-write — treat as "just now" if missing. */
  paused_at: string | null;
}

/** Fetch the operator pause for a single run. 404 if the run doesn't
 *  exist, 409 (`{error: "not_operator_pause"}`) if the run is not paused
 *  at an operator step — the HTTP layer's `request()` helper surfaces
 *  both as thrown errors the caller can branch on. */
export async function inspectOperatorPause(runId: string): Promise<OperatorPause> {
  return get<OperatorPause>(`/api/workflows/runs/${encodeURIComponent(runId)}/operator`);
}

/** List every run currently paused at an operator step (oldest first). */
export async function listPendingOperatorRuns(): Promise<OperatorPause[]> {
  return get<OperatorPause[]>(`/api/workflows/operator/pending`);
}

/** Resolve a paused operator step with an action + optional payload.
 *  Returns 200 immediately; the workflow continues asynchronously. */
export async function resolveOperatorStep(
  runId: string,
  body: { action: OperatorActionVerb; payload?: string; field?: string },
): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(
    `/api/workflows/runs/${encodeURIComponent(runId)}/operator`,
    body,
  );
}

export async function saveWorkflowAsTemplate(workflowId: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/workflows/${encodeURIComponent(workflowId)}/save-as-template`, {});
}

export async function listSchedules(): Promise<ScheduleItem[]> {
  const data = await get<PaginatedResponse<ScheduleItem>>("/api/schedules");
  return data.items ?? [];
}

export async function createSchedule(payload: {
  name: string;
  cron: string;
  tz?: string;
  agent_id?: string;
  workflow_id?: string;
  message?: string;
  enabled?: boolean;
  /** Fan-out destinations. Empty array clears any existing list on update. */
  delivery_targets?: CronDeliveryTarget[];
}): Promise<ScheduleItem> {
  return post<ScheduleItem>("/api/schedules", payload);
}

export async function updateSchedule(
  scheduleId: string,
  payload: {
    enabled?: boolean;
    name?: string;
    cron?: string;
    tz?: string;
    agent_id?: string;
    message?: string;
    /**
     * Replace fan-out delivery targets. The backend treats this as a full
     * replace (an empty array clears the list). Omit the field to leave it
     * unchanged.
     */
    delivery_targets?: CronDeliveryTarget[];
  }
): Promise<ApiActionResponse> {
  return put<ApiActionResponse>(`/api/schedules/${encodeURIComponent(scheduleId)}`, payload);
}

export async function deleteSchedule(scheduleId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/schedules/${encodeURIComponent(scheduleId)}`);
}

export async function runSchedule(scheduleId: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/schedules/${encodeURIComponent(scheduleId)}/run`, {});
}

export async function listTriggers(agentId?: string): Promise<TriggerItem[]> {
  const url = agentId
    ? `/api/triggers?agent_id=${encodeURIComponent(agentId)}`
    : "/api/triggers";
  const data = await get<{ triggers?: TriggerItem[] }>(url);
  return data.triggers ?? [];
}

export async function getTrigger(triggerId: string): Promise<TriggerItem> {
  return get<TriggerItem>(`/api/triggers/${encodeURIComponent(triggerId)}`);
}

export async function createTrigger(
  payload: CreateTriggerPayload
): Promise<ApiActionResponse & { trigger_id?: string }> {
  return post<ApiActionResponse & { trigger_id?: string }>("/api/triggers", payload);
}

export async function updateTrigger(
  triggerId: string,
  updates: TriggerPatch
): Promise<ApiActionResponse> {
  return patch<ApiActionResponse>(`/api/triggers/${encodeURIComponent(triggerId)}`, updates);
}

export async function deleteTrigger(triggerId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/triggers/${encodeURIComponent(triggerId)}`);
}

export async function listCronJobs(agentId?: string): Promise<CronJobItem[]> {
  const url = agentId ? `/api/cron/jobs?agent_id=${encodeURIComponent(agentId)}` : "/api/cron/jobs";
  const data = await get<{ jobs?: CronJobItem[]; total?: number }>(url);
  return data.jobs ?? [];
}

/**
 * Cron schedule discriminated union — mirrors the Rust
 * `librefang_types::scheduler::CronSchedule` enum which is
 * `#[serde(tag = "kind", rename_all = "snake_case")]`.
 */
export type CronScheduleSpec =
  | { kind: "at"; at: string }
  | { kind: "every"; every_secs: number }
  | { kind: "cron"; expr: string; tz?: string | null };

/**
 * Cron action discriminated union — mirrors the Rust
 * `librefang_types::scheduler::CronAction` enum.
 *
 * The dashboard exposes only `agent_turn` for the agent-detail Schedule
 * tab (the most common case). `system_event` / `workflow` exist on the
 * backend; consumers needing those should extend this type.
 */
export type CronActionSpec =
  | { kind: "agent_turn"; message: string; model_override?: string | null; timeout_secs?: number | null }
  | { kind: "system_event"; text: string }
  | { kind: "workflow"; workflow_id: string; input?: string | null; timeout_secs?: number | null };

/**
 * Cron delivery (single legacy destination) — mirrors the Rust
 * `librefang_types::scheduler::CronDelivery` enum.
 */
export type CronDeliverySpec =
  | { kind: "none" }
  | { kind: "last_channel" }
  | { kind: "channel"; channel: string; to: string }
  | { kind: "webhook"; url: string };

export interface CreateCronJobPayload {
  agent_id: string;
  name: string;
  schedule: CronScheduleSpec;
  action: CronActionSpec;
  delivery?: CronDeliverySpec;
  /** Multi-destination fan-out. Optional; omit for single-target delivery. */
  delivery_targets?: CronDeliveryTarget[];
  /** Per-job session-mode override. `undefined` → use agent default. */
  session_mode?: "persistent" | "new";
  /** Optional peer/user ID used as SenderContext.user_id when the job fires. */
  peer_id?: string;
  /** Auto-delete after first fire; defaults to true for `at` schedules. */
  one_shot?: boolean;
}

export interface UpdateCronJobPayload {
  name?: string;
  enabled?: boolean;
  schedule?: CronScheduleSpec;
  action?: CronActionSpec;
  delivery?: CronDeliverySpec;
  delivery_targets?: CronDeliveryTarget[];
  session_mode?: "persistent" | "new" | null;
  peer_id?: string | null;
}

export async function createCronJob(
  payload: CreateCronJobPayload,
): Promise<{ job_id?: string; status?: string }> {
  return post<{ job_id?: string; status?: string }>("/api/cron/jobs", payload);
}

export async function updateCronJob(
  jobId: string,
  payload: UpdateCronJobPayload,
): Promise<CronJobItem> {
  return put<CronJobItem>(`/api/cron/jobs/${encodeURIComponent(jobId)}`, payload);
}

export async function deleteCronJob(jobId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/cron/jobs/${encodeURIComponent(jobId)}`);
}

export async function toggleCronJob(jobId: string, enabled: boolean): Promise<ApiActionResponse> {
  return put<ApiActionResponse>(
    `/api/cron/jobs/${encodeURIComponent(jobId)}/enable`,
    { enabled },
  );
}

export async function getVersionInfo(): Promise<VersionResponse> {
  return get<VersionResponse>("/api/version");
}

export async function getStatus(): Promise<StatusResponse> {
  return get<StatusResponse>("/api/status");
}

export interface WhoamiResponse {
  name: string;
  /** The calling credential's own role — `owner`, `admin`, `user` or `viewer`.
   *
   *  The credential's, not the effective one: the daemon also reports the roles
   *  a caller holds through groups, in `roles`, and the two are different
   *  answers to different questions. This is the field the daemon's own write
   *  check compares against (`user_role_allows_request`), which is why it is the
   *  one a caller may use to decide whether to offer a write.
   *
   *  This interface is a partial view of `WhoamiView` — it declares what the
   *  dashboard reads, not everything the daemon sends. */
  role: string;
  /** The caller's emoji, absent when they have not set one (#8339).
   *
   *  Carried here rather than fetched from `/api/users/{name}` because every
   *  page that draws the caller's identity would otherwise need a second
   *  request, and that one is admin-only on the daemon side. */
  emoji?: string;
  /** Whether an avatar image for this caller is on disk (#8339).
   *
   *  Not a URL: the daemon answers *whether* there is something to fetch, and
   *  `currentUserAvatarPath` is where the client fetches it. The name is what
   *  the caller would build a path from if it were, which is the thing that
   *  route exists to avoid.
   *
   *  Optional because the two halves can be out of step: the daemon always
   *  sends it, but an SPA served from `~/.librefang/dashboard/` can be newer
   *  than the binary behind it (see the deploy notes). A caller must therefore
   *  read `false` as "there is nothing to fetch" and `undefined` as "not told",
   *  never conflating them — the second one must still fetch. */
  has_avatar?: boolean;
  /** The caller's principal in `kind:uuid` form, or `null` for the synthetic `root` credential — the master API key, a trusted loopback caller, or a no-auth deployment — which names no `[[users]]` row.
   *
   *  Read to tell a person from that stand-in: drawing `root`'s initial on every message would be a confident identity for nobody. Optional for the same version-skew reason as `has_avatar`; `undefined` is "not told", never "no row". */
  principal?: string | null;
}

/** The calling credential's own resolved identity — `GET /api/authz/whoami`.
 *  Authenticated, unlike `/api/auth/dashboard-check`, so `name` is always
 *  the real login rather than the empty string that endpoint deliberately
 *  sends to anonymous callers. */
export async function getWhoami(): Promise<WhoamiResponse> {
  return get<WhoamiResponse>("/api/authz/whoami");
}

export async function getQueueStatus(): Promise<QueueStatusResponse> {
  return get<QueueStatusResponse>("/api/queue/status");
}

export async function shutdownServer(): Promise<{ status: string }> {
  return post<{ status: string }>("/api/shutdown", {});
}

export type ReloadConfigResult = {
  status: string;
  restart_required?: boolean;
  restart_reasons?: string[];
  warnings?: string[];
};

export async function reloadConfig(): Promise<ReloadConfigResult> {
  return post<ReloadConfigResult>("/api/config/reload", {});
}

export interface HealthDetailResponse {
  status?: string;
  version?: string;
  uptime_seconds?: number;
  panic_count?: number;
  restart_count?: number;
  agent_count?: number;
  database?: string;
  memory?: {
    embedding_available?: boolean;
    embedding_provider?: string;
    embedding_model?: string;
    proactive_memory_enabled?: boolean;
    extraction_model?: string;
  };
  config_warnings?: string[];
}

export interface SecurityStatusResponse {
  core_protections?: Record<string, boolean>;
  configurable?: {
    rate_limiter?: { enabled?: boolean; tokens_per_minute?: number; algorithm?: string };
    websocket_limits?: { max_per_ip?: number; idle_timeout_secs?: number; max_message_size?: number; max_messages_per_minute?: number };
    wasm_sandbox?: { fuel_metering?: boolean; epoch_interruption?: boolean; default_timeout_secs?: number; default_fuel_limit?: number };
    auth?: { mode?: string; api_key_set?: boolean };
  };
  monitoring?: {
    audit_trail?: { enabled?: boolean; algorithm?: string; entry_count?: number };
    taint_tracking?: { enabled?: boolean; tracked_labels?: string[] };
    manifest_signing?: { algorithm?: string; available?: boolean };
  };
  secret_zeroization?: boolean;
  total_features?: number;
}

export interface BackupItem {
  filename?: string;
  path?: string;
  size_bytes?: number;
  modified_at?: string;
  components?: string[];
  librefang_version?: string;
  created_at?: string;
}

export interface TaskQueueStatusResponse {
  total?: number;
  pending?: number;
  in_progress?: number;
  completed?: number;
  failed?: number;
}

export interface TaskQueueItem {
  id?: string;
  status?: string;
  created_at?: string;
  updated_at?: string;
  // Extended fields returned by GET /api/tasks and GET /api/tasks/list
  title?: string;
  description?: string;
  assigned_to?: string;
  created_by?: string;
  completed_at?: string;
  result?: string;
  claimed_at?: string;
  priority?: number;
  timeout_secs?: number;
  [key: string]: unknown;
}

export interface CreateTaskPayload {
  title: string;
  description: string;
  assigned_to?: string;
  created_by?: string;
  priority?: number;
  timeout_secs?: number;
}

export interface CreateTaskResult {
  id: string;
  status: string;
}

export async function getHealthDetail(): Promise<HealthDetailResponse> {
  return get<HealthDetailResponse>("/api/health/detail");
}

/**
 * Minimal liveness probe for the `<OfflineBanner />`. `/api/health` is
 * always-public (load-balancer / probe contract) while `/api/health/detail`
 * requires auth because its payload leaks operational telemetry. The
 * banner only needs "is the daemon reachable" — anchor on the minimal
 * probe so it never trips the auth gate pre-login and never receives
 * sensitive data (#4868 review fix; #4893 attempted the inverse and
 * silently broke the auth contract on the detail endpoint).
 */
export async function getHealth(): Promise<{ status?: string }> {
  return get<{ status?: string }>("/api/health");
}

export interface MemoryConfigResponse {
  embedding_provider?: string | null;
  embedding_model?: string;
  embedding_api_key_env?: string | null;
  decay_rate?: number;
  proactive_memory?: {
    enabled?: boolean;
    auto_memorize?: boolean;
    auto_retrieve?: boolean;
    /** The raw setting. Empty or absent means "inherit the kernel default",
     *  which is why it cannot be shown on its own — see the two fields
     *  below. */
    extraction_model?: string;
    /** The model extraction actually runs on, whether or not anyone chose
     *  it — split out of any `provider/model` spec and with the prefix
     *  stripped, as the daemon resolved it at boot.
     *
     *  `null` whenever no model runs at all: extraction switched off, an
     *  `extractor_sidecar` doing the work, or the driver having failed to
     *  build so extraction fell back to substring matching. Check
     *  `extraction_llm_active` before presenting this as what is running. */
    effective_extraction_model?: string | null;
    /** Provider the model above is called on. `null` under the same
     *  conditions. */
    effective_extraction_provider?: string | null;
    /** `"configured"` when `extraction_model` is set, `"inherited_default"`
     *  when it fell through to `[default_model]`. */
    extraction_model_source?: "configured" | "inherited_default" | null;
    /** What actually extracts memories, as resolved at boot. */
    extraction_status?:
      | "llm"
      | "sidecar"
      | "degraded_substring"
      | "inactive"
      | "unknown";
    /** Whether an LLM performs extraction at all. `false` for the substring
     *  fallback after a failed driver build — memory quality is degraded and
     *  no model is involved. */
    extraction_llm_active?: boolean | null;
    /** Why extraction has no LLM, naming the provider and model that failed
     *  to build. */
    extraction_degraded_reason?: string | null;
    /** The out-of-process extractor command, when one is what runs. */
    extraction_sidecar_command?: string | null;
    /** Whether an auto-memorized memory is recallable only from the session that produced it (#7605).
     *  `false` restores the agent-wide pool, where one visitor's turn on a shared agent can be retrieved into another visitor's turn. */
    session_scoped_recall?: boolean;
    max_retrieve?: number;
  };
  /**
   * Set on the response of `PATCH /api/memory/config` to flag that the
   * persisted values won't take effect until the daemon restarts. Absent on
   * GET responses (where the live `KernelConfig` is authoritative).
   * See issue #3832.
   */
  restart_required?: boolean;
}

export async function getMemoryConfig(): Promise<MemoryConfigResponse> {
  return get<MemoryConfigResponse>("/api/memory/config");
}

export async function updateMemoryConfig(payload: {
  embedding_provider?: string | null;
  embedding_model?: string | null;
  embedding_api_key_env?: string | null;
  decay_rate?: number;
  proactive_memory?: {
    enabled?: boolean;
    auto_memorize?: boolean;
    auto_retrieve?: boolean;
    extraction_model?: string;
    session_scoped_recall?: boolean;
    max_retrieve?: number;
  };
}): Promise<MemoryConfigResponse> {
  // Returns the canonical post-mutation entity (issue #3832) so the mutation
  // hook can `setQueryData` instead of forcing a refetch round-trip.
  return patch<MemoryConfigResponse>("/api/memory/config", payload);
}

export async function getSecurityStatus(): Promise<SecurityStatusResponse> {
  return get<SecurityStatusResponse>("/api/security");
}

export async function getFullConfig(): Promise<Record<string, unknown>> {
  return get<Record<string, unknown>>("/api/config");
}

/**
 * Provenance of the effective configuration — where it was loaded from, and
 * whether this daemon will accept a write to it (#6695).
 *
 * `writable` is the field to branch on. It is equivalent to
 * `mode === "mutable"`, exposed separately by the server so a client uses a
 * boolean rather than string-matching a mode name.
 */
export interface ConfigStatus {
  /** `"mutable"` or `"managed"`. Widened to `string` so an unknown future mode does not break parsing — branch on `writable`, not on this. */
  mode: string;
  /** Absolute path the effective configuration was loaded from. */
  source: string;
  /** Whether the API will accept a write. */
  writable: boolean;
  /** `sha256:<hex>` over the file's raw bytes, or `null` when the file does not exist. */
  checksum?: string | null;
  /** RFC 3339 timestamp of the file's last modification, or `null` when unavailable. */
  modified_at?: string | null;
}

export async function getConfigStatus(): Promise<ConfigStatus> {
  return get<ConfigStatus>("/api/config/status");
}

/* ------------------------------------------------------------------ */
/*  Media model endpoints (refs #8038, #8011)                          */
/* ------------------------------------------------------------------ */
/* Custom / self-hosted media endpoints are plain `GET /api/config`    */
/* sub-tables, not entries in the model catalogue:                    */
/* `[media.custom_stt]`, `[media.custom_image]`, `[media.custom_video]`*/
/* and `[tts.custom]`. The types below describe that existing shape so */
/* the Models tab can render them next to LLM models — the config file */
/* layout is deliberately unchanged.                                   */

/** Modality of one row in the unified Models tab. `llm` covers the model catalogue. */
export type ModelEntryKind = "llm" | "tts" | "stt" | "image" | "video";

/** Modality of a custom media endpoint — `ModelEntryKind` minus the catalogue. */
export type MediaModelKind = Exclude<ModelEntryKind, "llm">;

/**
 * One custom media endpoint table as `GET /api/config` returns it.
 *
 * `api_key_env` is the *name* of an environment variable, never a key — the
 * secret itself never enters config.toml and never reaches the dashboard.
 * `model` is `Option<String>` on the Rust side for STT / image / video and a
 * plain `String` for TTS, so it is optional here; `voice` and `format` exist
 * on `CustomTtsConfig` only.
 */
export interface MediaModelEndpointConfig {
  base_url?: string;
  api_key_env?: string;
  key_required?: boolean;
  model?: string | null;
  /** TTS only. */
  voice?: string;
  /** TTS only. */
  format?: string;
}

/** The subset of a media endpoint the dashboard lets an operator edit. */
export interface MediaModelEndpointDraft {
  base_url: string;
  key_required: boolean;
  model: string;
  /** TTS only — ignored for the other kinds. */
  voice?: string;
  /** TTS only — ignored for the other kinds. */
  format?: string;
}

/** A custom media endpoint projected into a Models-tab row. */
export interface MediaModelEndpoint {
  kind: MediaModelKind;
  /** Dotted `POST /api/config/set` path of the endpoint table, e.g. `media.custom_stt`. */
  config_path: string;
  /** Dotted path of the scalar that selects this endpoint, e.g. `media.audio_provider`. */
  provider_path: string;
  /** Provider name currently selected for this modality, or `""` when unset. */
  provider: string;
  config: MediaModelEndpointConfig;
  /** Whether a base URL is set — an endpoint without one is never consulted. */
  configured: boolean;
  /**
   * Whether the modality's master switch is on (`[media] audio_transcription`,
   * `[tts] enabled`, …). A fully filled-in endpoint whose modality is off is
   * never reached at runtime, so the tab has to say so.
   */
  modality_enabled: boolean;
  /** Dotted path of that master switch, for the warning text. */
  modality_enabled_path: string;
  /**
   * Value of the `[media]` scalar that takes precedence over this table's
   * `model` (`audio_model` / `image_model` / `video_model`), or `null` when it
   * is unset or the modality has no such scalar. TTS has none.
   */
  model_override: string | null;
  /** Dotted path of that scalar, or `null` when the modality has none. */
  model_override_path: string | null;
}

/* ------------------------------------------------------------------ */
/*  Config schema (draft-07)                                           */
/* ------------------------------------------------------------------ */
/* The backend now emits a draft-07 JSON Schema generated from the   */
/* `KernelConfig` Rust type via `schemars`, plus two extensions:     */
/*   - `x-sections`: ordered UI section groupings                    */
/*   - `x-ui-options`: per-field UI hints (min/max/step/select opts) */
/* keyed by JSON pointer (e.g. `/memory/decay_rate`).                */

/** A draft-07 JSON Schema node (partial — only the fields the UI reads). */
export interface JsonSchema {
  type?: string | string[];
  title?: string;
  description?: string;
  default?: unknown;
  enum?: unknown[];
  oneOf?: JsonSchema[];
  allOf?: JsonSchema[];
  anyOf?: JsonSchema[];
  properties?: Record<string, JsonSchema>;
  additionalProperties?: boolean | JsonSchema;
  items?: JsonSchema;
  required?: string[];
  minimum?: number;
  maximum?: number;
  multipleOf?: number;
  format?: string;
  $ref?: string;
  definitions?: Record<string, JsonSchema>;
}

/** UI-only option overrides the struct cannot carry. */
export interface UiFieldOptions {
  /** Curated select options — strings or `{value,label}` objects. */
  select?: (string | { value: string; label: string })[];
  /** `{id,name,provider}`-shaped options (the model picker). */
  select_objects?: { id: string; name: string; provider: string }[];
  /** Select whose values are numeric-strings (e.g. `["0","1","6"]`). */
  number_select?: string[];
  /** UI numeric constraints. `min`/`max` may differ from the struct's
      `#[schemars(range)]` bounds when the UI wants tighter suggestion
      limits than runtime validation. */
  min?: number;
  max?: number;
  step?: number;
  placeholder?: string;
}

export interface ConfigSectionDescriptor {
  key: string;
  title?: string;
  /** `true` → fields read from the root of `KernelConfig`. `false`/omitted →
      fields are inside `properties[struct_field]`. */
  root_level?: boolean;
  /** Name of the `KernelConfig` field holding this section's sub-struct. */
  struct_field?: string;
  /** When true, changes to this section are hot-reloaded without restart. */
  hot_reloadable?: boolean;
  /** For `root_level` sections: explicit field ordering. */
  fields?: string[];
}

export interface ConfigSchemaRoot extends JsonSchema {
  "x-sections"?: ConfigSectionDescriptor[];
  "x-ui-options"?: Record<string, UiFieldOptions>;
  /** Auxiliary side-task slugs, served from `AuxTask::ALL` so the UI editors never carry a hand-copied list (#8059). */
  "x-aux-tasks"?: string[];
  /**
   * Dotted paths `POST /api/config/set` rejects with 403.
   *
   * The server sends the resolved verdict, not the allowlists: writability is decided by an exact-path list, section prefixes, a depth-2-only rule and a secret-suffix scrub, and re-deriving that here would make the SPA a third place to keep in sync.
   * A path absent from this array is treated as writable, so an enumeration gap degrades to the previous behaviour.
   */
  "x-non-writable"?: string[];
}

export async function getConfigSchema(): Promise<ConfigSchemaRoot> {
  return get<ConfigSchemaRoot>("/api/config/schema");
}

/** Resolve a `$ref` (e.g. `#/definitions/MemoryConfig`) in the root schema. */
export function resolveRef(
  root: ConfigSchemaRoot,
  ref: string,
): JsonSchema | undefined {
  if (!ref.startsWith("#/")) return undefined;
  const path = ref.slice(2).split("/");
  let node: unknown = root;
  for (const seg of path) {
    if (typeof node !== "object" || node === null) return undefined;
    node = (node as Record<string, unknown>)[seg];
  }
  return (node as JsonSchema) ?? undefined;
}

/** Get a property's schema with `$ref`s resolved one level. */
export function deref(
  root: ConfigSchemaRoot,
  node: JsonSchema | undefined,
): JsonSchema | undefined {
  if (!node) return undefined;
  if (node.$ref) return resolveRef(root, node.$ref);
  return node;
}

export async function setConfigValue(
  path: string,
  value: unknown,
): Promise<{ status: string; restart_required?: boolean; reload_error?: string }> {
  return post<{ status: string; restart_required?: boolean; reload_error?: string }>(
    "/api/config/set",
    { path, value },
  );
}

export async function listBackups(): Promise<{ backups?: BackupItem[]; total?: number }> {
  return get<{ backups?: BackupItem[]; total?: number }>("/api/backups");
}

export async function createBackup(): Promise<{ filename?: string; path?: string; size_bytes?: number; components?: string[]; created_at?: string }> {
  return post<{ filename?: string; path?: string; size_bytes?: number; components?: string[]; created_at?: string }>("/api/backup", {});
}

// An empty component checklist means "restore everything", which the API spells
// as an absent `components` field — it rejects `[]` rather than guess between
// "everything" and "nothing". Dropping the field here is what keeps the
// checklist's default state a full restore instead of a 400.
export async function restoreBackup(
  filename: string,
  options?: { keepConfig?: boolean; components?: string[] },
): Promise<{ restored_files?: number; errors?: string[]; message?: string }> {
  return post<{ restored_files?: number; errors?: string[]; message?: string }>("/api/restore", {
    filename,
    keep_config: options?.keepConfig,
    components: options?.components?.length ? options.components : undefined,
  });
}

export async function deleteBackup(filename: string): Promise<{ deleted?: string }> {
  return del<{ deleted?: string }>(`/api/backups/${encodeURIComponent(filename)}`);
}

export async function getTaskQueueStatus(): Promise<TaskQueueStatusResponse> {
  return get<TaskQueueStatusResponse>("/api/tasks/status");
}

export async function listTaskQueue(status?: string): Promise<{ tasks?: TaskQueueItem[]; total?: number }> {
  const qs = status ? `?status=${encodeURIComponent(status)}` : "";
  return get<{ tasks?: TaskQueueItem[]; total?: number }>(`/api/tasks/list${qs}`);
}

export async function createTask(payload: CreateTaskPayload): Promise<CreateTaskResult> {
  return post<CreateTaskResult>("/api/tasks", payload);
}

export async function updateTaskStatus(id: string, status: "pending" | "cancelled"): Promise<{ status?: string; id?: string }> {
  return patch<{ status?: string; id?: string }>(`/api/tasks/${encodeURIComponent(id)}`, { status });
}

export async function deleteTaskFromQueue(id: string): Promise<{ status?: string; id?: string }> {
  return del<{ status?: string; id?: string }>(`/api/tasks/${encodeURIComponent(id)}`);
}

export async function retryTask(id: string): Promise<{ status?: string; id?: string }> {
  return post<{ status?: string; id?: string }>(`/api/tasks/${encodeURIComponent(id)}/retry`, {});
}

export async function cleanupSessions(): Promise<{ sessions_deleted?: number }> {
  return post<{ sessions_deleted?: number }>("/api/sessions/cleanup", {});
}

export async function listAuditRecent(limit = 200): Promise<AuditRecentResponse> {
  const n = Number.isFinite(limit) ? Math.max(1, Math.min(1000, Math.floor(limit))) : 200;
  return get<AuditRecentResponse>(`/api/audit/recent?n=${encodeURIComponent(String(n))}`);
}

export async function verifyAuditChain(): Promise<AuditVerifyResponse> {
  return get<AuditVerifyResponse>("/api/audit/verify");
}

export async function listApprovals(): Promise<ApprovalItem[]> {
  const data = await get<{ approvals?: ApprovalItem[]; total?: number }>("/api/approvals");
  return data.approvals ?? [];
}

export async function approveApproval(id: string, totpCode?: string): Promise<ApiActionResponse> {
  const body = totpCode ? { totp_code: totpCode } : {};
  return post<ApiActionResponse>(`/api/approvals/${encodeURIComponent(id)}/approve`, body);
}

// ── TOTP second-factor management ──

export interface TotpSetupResponse {
  otpauth_uri: string;
  secret: string;
  qr_code: string | null;
  recovery_codes: string[];
  message: string;
}

export interface TotpStatusResponse {
  enrolled: boolean;
  confirmed: boolean;
  enforced: boolean;
  remaining_recovery_codes: number;
}

export async function totpSetup(currentCode?: string): Promise<TotpSetupResponse> {
  const body = currentCode ? { current_code: currentCode } : {};
  return post<TotpSetupResponse>("/api/approvals/totp/setup", body);
}

export async function totpConfirm(code: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/approvals/totp/confirm", { code });
}

export async function totpStatus(): Promise<TotpStatusResponse> {
  return get<TotpStatusResponse>("/api/approvals/totp/status");
}

export async function totpRevoke(code: string): Promise<ApiActionResponse> {
  const response = await fetchWithTimeout("/api/approvals/totp/revoke", {
    method: "POST",
    headers: buildHeaders({ "Content-Type": "application/json" }),
    body: JSON.stringify({ code }),
  });
  if (!response.ok) throw await parseError(response);
  return response.json();
}

// --- Passkey (WebAuthn/FIDO2) login + credential management (#5981) ---

export interface PasskeyCredentialSummary {
  credential_id: string;
  label: string | null;
  created_at: number;
  last_used_at: number | null;
}

/** True when this browser exposes the WebAuthn platform API. */
export function isPasskeySupported(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.PublicKeyCredential !== "undefined"
  );
}

/** webauthn-rs wraps its options in a top-level `publicKey` object. */
interface CreationChallenge {
  ceremony_id: string;
  options: { publicKey: PublicKeyCredentialCreationOptionsJSON };
}
interface RequestChallenge {
  ceremony_id: string;
  options: { publicKey: PublicKeyCredentialRequestOptionsJSON };
}

export async function listPasskeys(): Promise<PasskeyCredentialSummary[]> {
  const data = await get<{ credentials: PasskeyCredentialSummary[] }>(
    "/api/auth/passkey/credentials",
  );
  return data.credentials;
}

/**
 * Run the registration ceremony: fetch creation options, prompt the
 * platform authenticator via `navigator.credentials.create()`, and persist
 * the resulting credential. Requires an authenticated session.
 */
export async function registerPasskey(
  label?: string,
): Promise<{ ok: boolean; credential_id: string }> {
  const challenge = await post<CreationChallenge>(
    "/api/auth/passkey/registration-options",
    {},
  );
  const credential = await startRegistration({
    optionsJSON: challenge.options.publicKey,
  });
  return post<{ ok: boolean; credential_id: string }>(
    "/api/auth/passkey/registration-verify",
    { ceremony_id: challenge.ceremony_id, credential, label },
  );
}

/**
 * Run the authentication ceremony: fetch request options, prompt the
 * authenticator via `navigator.credentials.get()`, verify the assertion, and
 * store the returned session token. Public — no session required.
 */
export async function loginWithPasskey(): Promise<{
  ok: boolean;
  token?: string;
}> {
  const challenge = await post<RequestChallenge>(
    "/api/auth/passkey/authentication-options",
    {},
  );
  const credential = await startAuthentication({
    optionsJSON: challenge.options.publicKey,
  });
  const result = await post<{ ok: boolean; token?: string }>(
    "/api/auth/passkey/authentication-verify",
    { ceremony_id: challenge.ceremony_id, credential },
  );
  if (result.ok && result.token) {
    setApiKey(result.token);
  }
  return result;
}

export async function revokePasskey(
  credentialId: string,
): Promise<ApiActionResponse> {
  const response = await fetchWithTimeout(
    `/api/auth/passkey/credentials/${encodeURIComponent(credentialId)}`,
    { method: "DELETE", headers: buildHeaders() },
  );
  if (!response.ok) throw await parseError(response);
  return response.json();
}

// --- Credential vault write surface (#8164) ---

/**
 * Where the daemon actually resolves a vault key from.
 *
 * The daemon reads its own process environment before it touches the vault, so
 * `set` alone describes storage rather than behaviour: on a host that exports
 * `GITHUB_TOKEN` a vault-only flag reads `false` while promotion works, and
 * reads `false` again after a delete that revoked nothing.
 */
export type VaultKeySource = "unset" | "vault" | "environment";

/**
 * One allowlisted vault key, whether the vault holds it, and where the daemon
 * would actually take its value from. There is deliberately no `value` field:
 * `/api/vault/keys` reports names, a boolean and a source, and the API has no
 * read-back endpoint at all, so nothing on this side of the wire can ever
 * display a stored secret.
 *
 * Both fields are needed and they answer different questions: `set` is vault
 * presence, `source` is the effective credential. An operator whose environment
 * overrides the key still has to know whether their write landed.
 */
export interface VaultKeyStatus {
  key: string;
  set: boolean;
  source: VaultKeySource;
}

/**
 * The set of keys a surface may manage, straight from the daemon's
 * `WRITABLE_KEYS` allowlist. Never hard-code the list client-side — adding a
 * key server-side must be enough to make it appear here.
 */
export async function listVaultKeys(): Promise<VaultKeyStatus[]> {
  const data = await get<{ keys: VaultKeyStatus[] }>("/api/vault/keys");
  return data.keys ?? [];
}

export async function setVaultKey(
  key: string,
  value: string,
): Promise<VaultKeyStatus> {
  return put<VaultKeyStatus>(`/api/vault/keys/${encodeURIComponent(key)}`, {
    value,
  });
}

export async function deleteVaultKey(key: string): Promise<VaultKeyStatus> {
  return del<VaultKeyStatus>(`/api/vault/keys/${encodeURIComponent(key)}`);
}

export async function rejectApproval(id: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/approvals/${encodeURIComponent(id)}/reject`, {});
}

/**
 * List only pending approval requests, optionally filtered by agent ID.
 */
export async function listPendingApprovals(agentId?: string): Promise<ApprovalItem[]> {
  const all = await listApprovals();
  return all.filter(
    (a) => a.status === "pending" && (!agentId || a.agent_id === agentId),
  );
}

/**
 * Resolve a pending approval request (approve or deny).
 */
export async function resolveApproval(id: string, approved: boolean): Promise<void> {
  if (approved) {
    await approveApproval(id);
  } else {
    await rejectApproval(id);
  }
}

export async function fetchApprovalCount(): Promise<number> {
  const data = await get<{ pending: number }>("/api/approvals/count");
  return data.pending ?? 0;
}

export async function batchResolveApprovals(
  ids: string[],
  decision: "approve" | "reject"
): Promise<{ results: Array<{ id: string; status: string; message?: string }> }> {
  return post("/api/approvals/batch", { ids, decision });
}

export async function modifyAndRetryApproval(
  id: string,
  feedback: string
): Promise<{ id: string; status: string; decided_at: string }> {
  return post(`/api/approvals/${encodeURIComponent(id)}/modify`, { feedback });
}

/**
 * Decision values the daemon is known to put on an `approval_audit` row.
 *
 * Cross-language contract (#6607) — the authoritative writers are:
 * - `"pending"` — written at submission time by `ApprovalManager::request_approval` (`crates/librefang-kernel/src/approval.rs`) so a crash mid-flight still leaves a record of the request.
 *   It is NOT a resolved decision.
 * - `"approved" | "denied" | "timed_out" | "modify_and_retry" | "skipped"` — `ApprovalDecision::as_str()` (`crates/librefang-types/src/approval.rs`), written on resolution by `ApprovalManager::push_recent`.
 *
 * `"rejected"` is the spelling `crates/librefang-api/src/routes/approvals.rs` uses for `Denied` on sibling shapes (the `status` field of `GET /api/approvals`, and the `decision` field of the reject-all response), and `"approve"` / `"reject"` are the request verbs its batch endpoint accepts.
 * No site persists those three onto an audit row today; they are carried here because the History table has always accepted them and dropping the aliases would be a silent behaviour regression if any surface ever does.
 */
export type KnownApprovalDecision =
  | "pending"
  | "approved"
  | "approve"
  | "denied"
  | "rejected"
  | "reject"
  | "timed_out"
  | "modify_and_retry"
  | "skipped";

/**
 * `KnownApprovalDecision` plus an escape hatch for anything else the daemon sends.
 *
 * The union is what the UI is checked against; the `string` arm is the honest admission that a newer daemon can send a variant this build has never heard of.
 * Consumers must keep a runtime fallback for that case — see `decisionPresentation` in `pages/ApprovalsPage.tsx`.
 */
export type ApprovalDecisionValue =
  | KnownApprovalDecision
  | (string & Record<never, never>);

export interface ApprovalAuditEntry {
  id: string;
  request_id: string;
  agent_id: string;
  tool_name: string;
  description: string;
  action_summary: string;
  risk_level: string;
  decision: ApprovalDecisionValue;
  decided_by?: string;
  decided_at: string;
  requested_at: string;
  feedback?: string;
  /**
   * Whether a TOTP second factor was used for this decision.
   *
   * Always present: the Rust field is a plain `bool` (not an `Option`), and `GET /api/approvals/audit` serializes `Vec<ApprovalAuditEntry>` straight through, so serde always emits it.
   */
  second_factor_used: boolean;
}

export async function queryApprovalAudit(params: {
  limit?: number;
  offset?: number;
  agent_id?: string;
  tool_name?: string;
}): Promise<{
  items?: ApprovalAuditEntry[];
  /** @deprecated #3842 — older daemons populated this; prefer `items`. */
  entries?: ApprovalAuditEntry[];
  total: number;
  offset?: number;
  limit?: number;
}> {
  const query = new URLSearchParams();
  if (params.limit != null) query.set("limit", String(params.limit));
  if (params.offset != null) query.set("offset", String(params.offset));
  if (params.agent_id) query.set("agent_id", params.agent_id);
  if (params.tool_name) query.set("tool_name", params.tool_name);
  return get(`/api/approvals/audit?${query.toString()}`);
}

export async function switchAgentSession(
  agentId: string,
  sessionId: string
): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(
    `/api/agents/${encodeURIComponent(agentId)}/sessions/${encodeURIComponent(sessionId)}/switch`,
    {}
  );
}


// ---------------------------------------------------------------------------
// Per-conversation turn queue (migration 68).
//
// A message sent while the conversation is already working waits here instead
// of blocking the request. The composer strip reads this lane, can discard an
// entry, and can hold the whole lane with pause/resume.
// ---------------------------------------------------------------------------

/** One queued turn as the strip renders it. */
export interface TurnQueueEntry {
  admission_id: string;
  body: string;
  sender_id: string;
  channel: string;
  created_at: string;
}

/** A conversation's queue: waiting turns, turns lost to a restart, and the pause flag. */
export interface TurnQueueLane {
  paused: boolean;
  pending: TurnQueueEntry[];
  lost: TurnQueueEntry[];
}

export async function getTurnQueue(
  agentId: string,
  sessionId: string
): Promise<TurnQueueLane> {
  return get<TurnQueueLane>(
    `/api/agents/${encodeURIComponent(agentId)}/queue?session_id=${encodeURIComponent(sessionId)}`
  );
}

export async function discardQueuedTurn(
  agentId: string,
  admissionId: string
): Promise<void> {
  await del(
    `/api/agents/${encodeURIComponent(agentId)}/queue/${encodeURIComponent(admissionId)}`
  );
}

export async function setTurnQueuePaused(
  agentId: string,
  sessionId: string,
  paused: boolean
): Promise<void> {
  await post(`/api/agents/${encodeURIComponent(agentId)}/queue/${paused ? "pause" : "resume"}`, {
    session_id: sessionId,
  });
}

export async function listAgentSessions(agentId: string): Promise<SessionListItem[]> {
  const data = await get<{ sessions?: SessionListItem[] }>(
    `/api/agents/${encodeURIComponent(agentId)}/sessions`
  );
  return data.sessions ?? [];
}

export async function createAgentSession(
  agentId: string,
  label?: string
): Promise<{ session_id: string; agent_id: string; label?: string }> {
  return post(`/api/agents/${encodeURIComponent(agentId)}/sessions`, label ? { label } : {});
}

export type ListSessionsResult = { items: SessionListItem[]; truncated: boolean };

export async function listSessions(): Promise<ListSessionsResult> {
  const data = await get<PaginatedResponse<SessionListItem>>("/api/sessions?limit=500");
  const items = data.items ?? [];
  const total = data.total ?? 0;
  return { items, truncated: total > items.length };
}

export async function getSessionDetails(sessionId: string): Promise<SessionDetailResponse> {
  return get<SessionDetailResponse>(`/api/sessions/${encodeURIComponent(sessionId)}`);
}

export async function deleteSession(sessionId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/sessions/${encodeURIComponent(sessionId)}`);
}

export async function setSessionLabel(
  sessionId: string,
  label: string | null
): Promise<ApiActionResponse> {
  return put<ApiActionResponse>(`/api/sessions/${encodeURIComponent(sessionId)}/label`, {
    label
  });
}

export async function setSessionModelOverride(
  sessionId: string,
  modelOverride: string | null
): Promise<ApiActionResponse> {
  return patch<ApiActionResponse>(`/api/sessions/${encodeURIComponent(sessionId)}/model`, {
    model_override: modelOverride
  });
}

/**
 * Pin a reasoning effort to the session, or clear it with `null`. The mirror of
 * {@link setSessionModelOverride}: session-scoped live config that applies
 * until it is changed back. The body field is the ecosystem's
 * `reasoning_effort`; the route keeps its short `/reasoning` path.
 */
export async function setSessionReasoningOverride(
  sessionId: string,
  reasoningEffort: string | null
): Promise<ApiActionResponse> {
  return patch<ApiActionResponse>(`/api/sessions/${encodeURIComponent(sessionId)}/reasoning`, {
    reasoning_effort: reasoningEffort
  });
}

export async function listMemories(params?: {
  agentId?: string;
  offset?: number;
  limit?: number;
  category?: string;
  level?: string;
}): Promise<MemoryListResponse> {
  const offset = Number.isFinite(params?.offset) ? Math.max(0, Math.floor(params?.offset ?? 0)) : 0;
  const limit = Number.isFinite(params?.limit) ? Math.max(1, Math.floor(params?.limit ?? 20)) : 20;
  const query = new URLSearchParams();
  query.set("offset", String(offset));
  query.set("limit", String(limit));
  if (params?.category) query.set("category", params.category);
  if (params?.level) query.set("level", params.level);

  const path = params?.agentId
    ? `/api/memory/agents/${encodeURIComponent(params.agentId)}?${query.toString()}`
    : `/api/memory?${query.toString()}`;
  return get<MemoryListResponse>(path);
}

export async function searchMemories(params: {
  query: string;
  agentId?: string;
  level?: string;
  limit?: number;
}): Promise<MemoryItem[]> {
  const limit = Number.isFinite(params.limit) ? Math.max(1, Math.floor(params.limit ?? 20)) : 20;
  const query = new URLSearchParams();
  query.set("q", params.query);
  query.set("limit", String(limit));
  if (params.level) query.set("level", params.level);

  const path = params.agentId
    ? `/api/memory/agents/${encodeURIComponent(params.agentId)}/search?${query.toString()}`
    : `/api/memory/search?${query.toString()}`;
  const data = await get<{ memories?: MemoryItem[] }>(path);
  return data.memories ?? [];
}

export async function getMemoryStats(agentId?: string): Promise<MemoryStatsResponse> {
  if (agentId) {
    return get<MemoryStatsResponse>(`/api/memory/agents/${encodeURIComponent(agentId)}/stats`);
  }
  return get<MemoryStatsResponse>("/api/memory/stats");
}

// List the per-agent KV memory store (always available — independent of
// `[proactive_memory] enabled`). Used as the fallback view when proactive
// memory is disabled, and as a complementary view when it is enabled.
export async function getAgentKvMemory(agentId: string): Promise<AgentKvResponse> {
  return get<AgentKvResponse>(`/api/memory/agents/${encodeURIComponent(agentId)}/kv`);
}

export async function addMemoryFromText(
  content: string,
  options: { level?: string; agentId?: string } = {}
): Promise<ApiActionResponse> {
  const { level, agentId } = options;
  return post<ApiActionResponse>("/api/memory", {
    messages: [{ role: "user", content }],
    ...(level ? { level } : {}),
    ...(agentId ? { agent_id: agentId } : {})
  });
}

export async function updateMemory(memoryId: string, content: string): Promise<ApiActionResponse> {
  return put<ApiActionResponse>(`/api/memory/items/${encodeURIComponent(memoryId)}`, {
    content
  });
}

export async function deleteMemory(memoryId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/memory/items/${encodeURIComponent(memoryId)}`);
}

export async function cleanupMemories(): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/memory/cleanup", {});
}

export async function decayMemories(): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/memory/decay", {});
}

export async function listUsageByAgent(
  range: UsageRangeParams = {},
): Promise<UsageByAgentItem[]> {
  const data = await get<PaginatedResponse<UsageByAgentItem>>(
    `/api/usage${usageRangeQuery(range)}`,
  );
  return data.items ?? [];
}

export async function getUsageSummary(
  range: UsageRangeParams = {},
): Promise<UsageSummaryResponse> {
  return get<UsageSummaryResponse>(`/api/usage/summary${usageRangeQuery(range)}`);
}

export async function listUsageByModel(
  range: UsageRangeParams = {},
): Promise<UsageByModelItem[]> {
  const data = await get<{ models?: UsageByModelItem[] }>(
    `/api/usage/by-model${usageRangeQuery(range)}`,
  );
  return data.models ?? [];
}

export async function getUsageByModelPerformance(
  range: UsageRangeParams = {},
): Promise<ModelPerformanceItem[]> {
  const data = await get<{ models?: ModelPerformanceItem[] }>(
    `/api/usage/by-model/performance${usageRangeQuery(range)}`,
  );
  return data.models ?? [];
}

/**
 * Daily breakdown for the window.
 *
 * `days` and an explicit range are mutually exclusive server-side (combining
 * them is a `400`), so a bounded window passes dates only and `days` is used
 * solely for the unbounded case. `dailyDaysFor` in `lib/usageRange.ts` picks
 * between them.
 */
export async function getUsageDaily(
  range: UsageRangeParams = {},
  days?: number,
): Promise<UsageDailyResponse> {
  const bounded = Boolean(range.start_date || range.end_date);
  return get<UsageDailyResponse>(
    `/api/usage/daily${usageRangeQuery(range, bounded ? {} : { days })}`,
  );
}

// Mirrors the kernel-side `BudgetStatus` (crates/librefang-kernel-metering)
// which the API layer returns directly from `GET /api/budget`. The field
// names are deliberately *not* the `BudgetConfig` names — they include the
// current `*_spend` and `*_pct` rollups computed against the live
// `usage_events` table. Issue #4797 (the dashboard read these as
// `max_hourly_usd` etc.) was a typed-shape regression that always
// rendered "-" for the operator's configured caps.
export interface BudgetStatus {
  hourly_spend?: number;
  hourly_limit?: number;
  hourly_pct?: number;
  daily_spend?: number;
  daily_limit?: number;
  daily_pct?: number;
  monthly_spend?: number;
  monthly_limit?: number;
  monthly_pct?: number;
  alert_threshold?: number;
  default_max_llm_tokens_per_hour?: number;
  [key: string]: unknown;
}

export async function getBudgetStatus(): Promise<BudgetStatus> {
  return get<BudgetStatus>("/api/budget");
}

export async function updateBudget(payload: Partial<BudgetStatus>): Promise<ApiActionResponse> {
  return put<ApiActionResponse>("/api/budget", payload);
}

// Per-provider budget snapshot (#5650). Mirrors the JSON envelope returned
// by `GET /api/budget/providers` — see `crates/librefang-api/src/routes/
// budget.rs::provider_budget_list`. Rows arrive pre-sorted ascending by
// `provider`, so the dashboard table can render them as-is.
export interface ProviderBudgetRow {
  provider: string;
  // `true` when the provider is observed in `usage_events` but has NO
  // `[budget.providers.<id>]` entry. The dashboard surfaces a "Set a cap"
  // CTA for these.
  unconfigured: boolean;
  // Configured caps — 0 / 0.0 means "unlimited", matching the on-disk
  // `ProviderBudget` contract. Naming-wise these are deliberately
  // distinct from the spend fields below so the wire is self-describing.
  cap_hourly_usd: number;
  cap_daily_usd: number;
  cap_monthly_usd: number;
  cap_tokens_per_hour: number;
  // Current rollups from `usage_events`, aggregated server-side. UTC
  // window boundaries (matches every other rollup in the budget surface).
  spend_hourly_usd: number;
  spend_daily_usd: number;
  spend_monthly_usd: number;
  tokens_this_hour: number;
  // Live state from `ProviderExhaustionStore`. `is_exhausted=true` means
  // the LLM fallback chain is currently skipping this provider; the
  // reason and remaining auto-clear ms come straight from the store row.
  is_exhausted: boolean;
  exhaustion_reason: string | null;
  exhaustion_remaining_ms: number | null;
}

export interface ProviderBudgetSnapshot {
  providers: ProviderBudgetRow[];
  // Echoed from the global `[budget]` table so the dashboard renders the
  // green/yellow/red coloring against the same threshold the metering
  // gate uses, without a second `/api/budget` roundtrip.
  alert_threshold: number;
}

export async function getProviderBudgets(): Promise<ProviderBudgetSnapshot> {
  return get<ProviderBudgetSnapshot>("/api/budget/providers");
}

/// Body shape for PUT /api/budget/providers/{provider_id}. All fields are
/// optional — the handler does a partial update, so an unset field keeps
/// its prior on-disk value. Set a field to 0 / 0.0 to explicitly clear a
/// cap (the gate treats 0 as unlimited).
export interface ProviderBudgetPayload {
  max_cost_per_hour_usd?: number;
  max_cost_per_day_usd?: number;
  max_cost_per_month_usd?: number;
  max_tokens_per_hour?: number;
}

export async function updateProviderBudget(
  providerId: string,
  payload: ProviderBudgetPayload,
): Promise<ApiActionResponse> {
  return put<ApiActionResponse>(
    `/api/budget/providers/${encodeURIComponent(providerId)}`,
    payload,
  );
}

export async function suspendAgent(agentId: string): Promise<ApiActionResponse> {
  return put<ApiActionResponse>(`/api/agents/${encodeURIComponent(agentId)}/suspend`, {});
}

export async function resumeAgent(agentId: string): Promise<ApiActionResponse> {
  return put<ApiActionResponse>(`/api/agents/${encodeURIComponent(agentId)}/resume`, {});
}

export async function spawnAgent(req: {
  manifest_toml?: string;
  template?: string;
  name?: string;
}): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/agents", req);
}

export async function getCommsTopology(): Promise<CommsTopology> {
  return get<CommsTopology>("/api/comms/topology");
}

export async function listCommsEvents(limit = 200): Promise<CommsEventItem[]> {
  const n = Number.isFinite(limit) ? Math.max(1, Math.min(500, Math.floor(limit))) : 200;
  const data = await get<PaginatedResponse<CommsEventItem>>(
    `/api/comms/events?limit=${encodeURIComponent(String(n))}`,
  );
  return data.items ?? [];
}

export async function sendCommsMessage(payload: {
  from_agent_id: string;
  to_agent_id: string;
  message: string;
}): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/comms/send", payload);
}

export async function postCommsTask(payload: {
  title: string;
  description?: string;
  assigned_to?: string;
}): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/comms/task", payload);
}

export async function listHands(): Promise<HandDefinitionItem[]> {
  const data = await get<PaginatedResponse<HandDefinitionItem>>("/api/hands");
  return data.items ?? [];
}

export async function getHandManifestToml(handId: string): Promise<string> {
  return getText(`/api/hands/${encodeURIComponent(handId)}/manifest`);
}

/** PUT /api/hands/{id}/manifest — overwrite the hand's HAND.toml. The server
 *  validates the content by parsing it into a HandDefinition and rejects
 *  invalid TOML (or a changed `id`) with a 400 whose message is surfaced via
 *  ApiError, leaving the on-disk file untouched. Returns the reloaded
 *  HandDefinition. */
export async function updateHandManifestToml(
  handId: string,
  tomlContent: string
): Promise<HandDefinitionItem> {
  return put<HandDefinitionItem>(`/api/hands/${encodeURIComponent(handId)}/manifest`, {
    toml_content: tomlContent
  });
}

export async function getRawConfigToml(): Promise<string> {
  return getText("/api/config/export");
}

export async function listActiveHands(): Promise<HandInstanceItem[]> {
  const data = await get<PaginatedResponse<HandInstanceItem>>("/api/hands/active");
  return data.items ?? [];
}

export async function activateHand(
  handId: string,
  config?: Record<string, unknown>
): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/hands/${encodeURIComponent(handId)}/activate`, {
    config: config ?? {}
  });
}

/** Result of installing a hand from the remote HandsHub marketplace. */
export interface HandsHubInstallResult {
  hand_id: string;
  version: string;
  checksum_verified: boolean;
  definition: HandDefinitionItem | null;
}

/** Install a hand from the remote HandsHub marketplace. The server downloads
 *  the bundle, verifies its SHA-256 against the registry digest, runs the
 *  shared supply-chain audit, then installs it. `registryUrl` overrides the
 *  default registry (self-hosted forks). */
export async function installHandFromMarketplace(
  handId: string,
  registryUrl?: string
): Promise<HandsHubInstallResult> {
  return post<HandsHubInstallResult>("/api/hands/marketplace/install", {
    hand_id: handId,
    ...(registryUrl ? { registry_url: registryUrl } : {})
  });
}

// #3832: pause/resume return the post-mutation HandInstanceItem so the
// dashboard can setQueryData on the live instance without a follow-up GET.
export async function pauseHand(instanceId: string): Promise<HandInstanceItem> {
  return post<HandInstanceItem>(`/api/hands/instances/${encodeURIComponent(instanceId)}/pause`, {});
}

export async function resumeHand(instanceId: string): Promise<HandInstanceItem> {
  return post<HandInstanceItem>(`/api/hands/instances/${encodeURIComponent(instanceId)}/resume`, {});
}

export async function deactivateHand(instanceId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/hands/instances/${encodeURIComponent(instanceId)}`);
}

/** Uninstall a user-installed hand. Fails with 404 for built-ins and
 *  409 if there is still a live instance. Callers should deactivate
 *  first, then call this. */
export async function uninstallHand(handId: string): Promise<{ status: string; hand_id: string }> {
  return del(`/api/hands/${encodeURIComponent(handId)}`);
}

export async function getHandStats(instanceId: string): Promise<HandStatsResponse> {
  return get<HandStatsResponse>(`/api/hands/instances/${encodeURIComponent(instanceId)}/stats`);
}

export interface HandSettingOptionStatus {
  value?: string;
  label?: string;
  provider_env?: string | null;
  binary?: string | null;
  available?: boolean;
}

export interface HandSettingStatus {
  key?: string;
  label?: string;
  description?: string;
  setting_type?: string;
  default?: string;
  options?: HandSettingOptionStatus[];
}

export interface HandSettingsResponse {
  hand_id?: string;
  settings?: HandSettingStatus[];
  current_values?: Record<string, unknown>;
}

export async function getHandDetail(handId: string): Promise<HandDefinitionItem> {
  return get<HandDefinitionItem>(`/api/hands/${encodeURIComponent(handId)}`);
}

export async function getHandSettings(handId: string): Promise<HandSettingsResponse> {
  return get<HandSettingsResponse>(`/api/hands/${encodeURIComponent(handId)}/settings`);
}

export async function setHandSecret(handId: string, key: string, value: string): Promise<{ ok: boolean }> {
  return post<{ ok: boolean }>(`/api/hands/${encodeURIComponent(handId)}/secret`, { key, value });
}

/** Update mutable settings on an active hand instance. The backend returns
 *  404 if no instance exists for the hand — callers should guard accordingly. */
export async function updateHandSettings(
  handId: string,
  config: Record<string, unknown>,
): Promise<{ status: string; hand_id: string; instance_id: string; config: Record<string, unknown> }> {
  return put(`/api/hands/${encodeURIComponent(handId)}/settings`, config);
}

export interface HandMessageResponse {
  response: string;
  input_tokens?: number;
  output_tokens?: number;
  iterations?: number;
  cost_usd?: number;
}

export type SessionBlock =
  | { type: "text"; text: string }
  | { type: "tool_use"; id: string; name: string; input: unknown }
  | { type: "tool_result"; tool_use_id: string; name: string; content: string; is_error: boolean };

export interface HandSessionMessage {
  role: string;
  content: string;
  timestamp?: string;
  blocks?: SessionBlock[];
}

export async function sendHandMessage(instanceId: string, message: string): Promise<HandMessageResponse> {
  return post<HandMessageResponse>(
    `/api/hands/instances/${encodeURIComponent(instanceId)}/message`,
    { message },
    LONG_RUNNING_TIMEOUT_MS
  );
}

export async function getHandSession(instanceId: string): Promise<{ messages: HandSessionMessage[] }> {
  return get<{ messages: HandSessionMessage[] }>(`/api/hands/instances/${encodeURIComponent(instanceId)}/session`);
}

export interface HandInstanceStatus {
  instance_id: string;
  hand_id: string;
  hand_name?: string;
  hand_icon?: string;
  status: string;
  activated_at: string;
  config: Record<string, unknown>;
  agent?: {
    id: string;
    name: string;
    state: string;
    model: { provider: string; model: string };
    iterations_total?: number;
    session_id: string;
  };
}

export async function getHandInstanceStatus(instanceId: string): Promise<HandInstanceStatus> {
  return get<HandInstanceStatus>(`/api/hands/instances/${encodeURIComponent(instanceId)}/status`);
}

/** One entry of the server-owned chat slash-command catalog.
 *
 *  Mirrors `librefang_channels::commands::CommandDef` projected through
 *  `GET /api/commands`. `exec` is absent for commands the catalog lists but
 *  the chat cannot run — those stay out of the slash menu. */
export interface ChatCommand {
  cmd: string;
  desc: string;
  /** i18n key under `chat.`; falls back to `desc` when the locale lacks it. */
  desc_key?: string;
  args_hint?: string;
  no_args?: boolean;
  exec?: "client" | "backend";
  /** Present only on skill-derived entries. */
  source?: string;
}

export async function listChatCommands(): Promise<ChatCommand[]> {
  const data = await get<{ commands: ChatCommand[] }>("/api/commands");
  return data.commands ?? [];
}

export async function listGoals(): Promise<GoalItem[]> {
  const data = await get<PaginatedResponse<GoalItem>>("/api/goals");
  return data.items ?? [];
}

export interface GoalTemplate {
  id: string;
  name: string;
  icon: string;
  description: string;
  goals: { title: string; description: string; status: string }[];
}

export async function listGoalTemplates(): Promise<GoalTemplate[]> {
  const data = await get<{ templates?: GoalTemplate[] }>("/api/goals/templates");
  return data.templates ?? [];
}

export async function createGoal(payload: {
  title: string;
  description?: string;
  parent_id?: string;
  agent_id?: string;
  status?: string;
  progress?: number;
  loop_engineering?: boolean;
  verify_agent_id?: string;
  evaluator_model?: string;
  tick_interval_secs?: number;
}): Promise<GoalItem> {
  return post<GoalItem>("/api/goals", payload);
}

export async function updateGoal(
  goalId: string,
  payload: {
    title?: string;
    description?: string;
    status?: string;
    progress?: number;
    parent_id?: string | null;
    agent_id?: string | null;
    loop_engineering?: boolean;
    verify_agent_id?: string | null;
    evaluator_model?: string | null;
    /** `null` clears the override and restores the default cadence. */
    tick_interval_secs?: number | null;
  }
): Promise<GoalItem> {
  // Issue #3832: handler now returns the mutated GoalItem instead of an ack
  // envelope, so callers can `setQueryData` directly without a follow-up GET.
  return put<GoalItem>(`/api/goals/${encodeURIComponent(goalId)}`, payload);
}

export async function deleteGoal(goalId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/goals/${encodeURIComponent(goalId)}`);
}

// ── Goal runner — long-horizon autonomous execution (#5744) ──────────

export interface GoalRunState {
  goal_id: string;
  agent_id: string;
  phase: "running" | "paused" | "finished" | "max_iterations_reached" | "rate_limited" | "stopped";
  iteration: number;
  max_iterations: number;
  last_progress: number;
  last_error?: string;
  verify_agent_id?: string;
  verify_max_retries?: number;
  evaluator_model?: string;
  started_at: string;
  updated_at: string;
}

/** Begin an autonomous run that drives the goal's assigned agent. */
export async function startGoalRun(
  goalId: string,
  payload?: { max_iterations?: number; verify_max_retries?: number }
): Promise<{ ok: boolean; run: GoalRunState | null }> {
  return post<{ ok: boolean; run: GoalRunState | null }>(
    `/api/goals/${encodeURIComponent(goalId)}/start`,
    payload ?? {}
  );
}

/** Stop an active autonomous run for a goal. */
export async function stopGoalRun(
  goalId: string
): Promise<{ ok: boolean; stopped: boolean }> {
  return post<{ ok: boolean; stopped: boolean }>(
    `/api/goals/${encodeURIComponent(goalId)}/stop`,
    {}
  );
}

/** Pause a running autonomous goal run so it can be resumed later. */
export async function pauseGoalRun(goalId: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/goals/${encodeURIComponent(goalId)}/pause`, {});
}

/** Resume a paused autonomous goal run from its checkpoint. */
export async function resumeGoalRun(goalId: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/goals/${encodeURIComponent(goalId)}/resume`, {});
}

/** Observe the autonomous run state for a goal. */
export async function getGoalRun(
  goalId: string
): Promise<{ running: boolean; run?: GoalRunState }> {
  return get<{ running: boolean; run?: GoalRunState }>(
    `/api/goals/${encodeURIComponent(goalId)}/run`
  );
}

// ── Network / Peers ──────────────────────────────────

export interface NetworkStatusResponse {
  // `online` is strictly "the OFP PeerNode actually bound a listener"
  // (peer_node_ref().is_some() on the daemon). `enabled` is the looser
  // config-mirror (`network_enabled && !shared_secret.is_empty()`) — so
  // `enabled === true && online === false` is the genuine "configured
  // but listener bind failed" state, surfaced separately from
  // "disabled". Both fields ship for SDK back-compat; the dashboard
  // reads `online`.
  online?: boolean;
  enabled?: boolean;
  node_id?: string;
  protocol_version?: string;
  // Daemon emits both `listen_addr` (dashboard-aligned) and
  // `listen_address` (legacy SDK consumers). They carry the same value;
  // both may be `""` when OFP is disabled.
  listen_addr?: string;
  listen_address?: string;
  // `peer_count` equals `connected_peers`. Both ship for SDK
  // back-compat; the dashboard reads `peer_count` when present.
  peer_count?: number;
  connected_peers?: number;
  total_peers?: number;
  // SECURITY (#3873): null when this node has no Ed25519 identity
  // (HMAC-only legacy mode); operators should treat that as "new defense
  // is dormant" and investigate. Distinct from "OFP disabled" — when
  // `online === false` the identity simply has not been initialized
  // because OFP never started.
  identity_fingerprint?: string | null;
  pinned_peers?: number;
  [key: string]: unknown;
}

export interface TrustedPeerItem {
  node_id: string;
  public_key: string;
  fingerprint: string;
}

export interface PeerItem {
  id: string;
  addr?: string;
  name?: string;
  status?: string;
  connected_at?: string;
  last_seen?: string;
  version?: string;
  [key: string]: unknown;
}

export async function getNetworkStatus(): Promise<NetworkStatusResponse> {
  return get<NetworkStatusResponse>("/api/network/status");
}

export async function listPeers(): Promise<PeerItem[]> {
  const data = await get<PaginatedResponse<PeerItem>>("/api/peers");
  return data.items ?? [];
}

export async function listTrustedPeers(): Promise<TrustedPeerItem[]> {
  const data = await get<PaginatedResponse<TrustedPeerItem>>(
    "/api/network/trusted-peers",
  );
  return data.items ?? [];
}

export async function getPeerDetail(peerId: string): Promise<PeerItem> {
  return get<PeerItem>(`/api/peers/${encodeURIComponent(peerId)}`);
}

// ── A2A (Agent-to-Agent) ─────────────────────────────

export interface A2AAgentItem {
  url?: string;
  name?: string;
  description?: string;
  version?: string;
  skills?: string[];
  status?: string;
  discovered_at?: string;
  [key: string]: unknown;
}

export interface A2ATaskStatus {
  id?: string;
  status?: string;
  result?: string;
  error?: string;
  created_at?: string;
  completed_at?: string;
  [key: string]: unknown;
}

export async function listA2AAgents(): Promise<A2AAgentItem[]> {
  // #3842: backend now returns the canonical PaginatedResponse envelope
  // (`items`/`total`/`offset`/`limit`). The legacy `agents` fallback below
  // exists only so a freshly-shipped dashboard can talk to a daemon still
  // running a pre-#3842 build during rolling upgrade. Remove the fallback
  // (and the `agents?: ...` field in the response type) one daemon release
  // after #3842 ships — by then no in-support daemon emits the old shape.
  const data = await get<{
    items?: A2AAgentItem[];
    agents?: A2AAgentItem[];
  }>("/api/a2a/agents");
  return data.items ?? data.agents ?? [];
}

export async function discoverA2AAgent(url: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/a2a/discover", { url });
}

export async function sendA2ATask(payload: {
  agent_url: string;
  message: string;
}): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/a2a/send", payload);
}

export async function getA2ATaskStatus(taskId: string): Promise<A2ATaskStatus> {
  return get<A2ATaskStatus>(`/api/a2a/tasks/${encodeURIComponent(taskId)}/status`);
}

export function setApiKey(key: string) {
  // #3620: Store in sessionStorage (tab-scoped, reduced XSS exposure) and
  // remove any stale localStorage copy so the two stores don't diverge.
  sessionStorage.setItem("librefang-api-key", key);
  localStorage.removeItem("librefang-api-key");
  // Reset the 401-fired guard so future unauthorized responses
  // (e.g. after token expiry) can re-trigger the login dialog.
  _unauthorizedFired = false;
}

export function clearApiKey() {
  sessionStorage.removeItem("librefang-api-key");
  localStorage.removeItem("librefang-api-key");
}

/** Invalidate the server-side session + cookie, then clear the local token.
 *  Safe to call even when the token is already gone. */
export async function dashboardLogout(): Promise<void> {
  try {
    await fetchWithTimeout("/api/auth/logout", {
      method: "POST",
      credentials: "same-origin",
      headers: authHeader(),
    }, 10_000);
  } catch {
    // Network failure shouldn't block local cleanup — fall through.
  }
  clearApiKey();
}

export function hasApiKey(): boolean {
  const key = getStoredApiKey();
  return !!key && key.length > 0;
}

export type AuthMode = "credentials" | "api_key" | "hybrid" | "none";

export async function checkDashboardAuthMode(): Promise<AuthMode> {
  try {
    const resp = await fetchWithTimeout("/api/auth/dashboard-check", {}, 5_000);
    if (!resp.ok) return "none";
    const data = await resp.json();
    return (data.mode as AuthMode) || "none";
  } catch {
    return "none";
  }
}

export async function getDashboardUsername(): Promise<string> {
  try {
    const resp = await fetchWithTimeout("/api/auth/dashboard-check", {}, 5_000);
    if (!resp.ok) return "";
    const data = await resp.json();
    return (data.username as string) || "";
  } catch {
    return "";
  }
}

export async function dashboardLogin(username: string, password: string, totpCode?: string): Promise<{ ok: boolean; token?: string; error?: string; requires_totp?: boolean }> {
  try {
    const body: Record<string, string> = { username, password };
    if (totpCode) body.totp_code = totpCode;
    const resp = await fetchWithTimeout("/api/auth/dashboard-login", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    const data = await resp.json();
    if (data.ok && data.token) {
      setApiKey(data.token);
    }
    return data;
  } catch (e: unknown) {
    return { ok: false, error: e instanceof Error ? e.message : "Network error" };
  }
}

export async function verifyStoredAuth(): Promise<boolean> {
  if (!hasApiKey()) {
    return false;
  }

  for (let attempt = 0; attempt < 3; attempt++) {
    try {
      const response = await fetchWithTimeout("/api/security", {
        headers: buildHeaders(),
      });
      if (response.status === 401) {
        clearApiKey();
        return false;
      }
      return response.ok;
    } catch {
      await new Promise((r) => setTimeout(r, 1000));
    }
  }

  return false;
}

export async function getMetricsText(): Promise<string> {
  return getText("/api/metrics");
}

// ── Plugins ──────────────────────────────────────────

export interface PluginItem {
  // Canonical identifier — used as the path segment for
  // /plugins/{name}/{enable,disable,reload,install-deps,uninstall}.
  // Must NOT be the localized label.
  name: string;
  // Localized display label resolved from `[i18n.<lang>]` on the
  // plugin manifest. Falls back to `name` when no override is set.
  display_name?: string;
  version: string;
  description?: string;
  author?: string;
  hooks_valid: boolean;
  size_bytes: number;
  path?: string;
  hooks?: { ingest?: boolean; after_turn?: boolean };
}

export interface RegistryPluginListing {
  // Canonical identifier sent back to POST /api/plugins/install — must
  // match the directory name on the GitHub registry. Localized labels
  // go on `display_name`.
  name: string;
  display_name?: string;
  installed: boolean;
  version?: string | null;
  description?: string | null;
  author?: string | null;
  hooks?: string[];
}

export interface RegistryEntry {
  name: string;
  github_repo: string;
  error?: string | null;
  plugins: RegistryPluginListing[];
}

export async function listPlugins(): Promise<PluginItem[]> {
  const data = await get<PaginatedResponse<PluginItem>>("/api/plugins");
  return data.items ?? [];
}

export async function getPlugin(name: string): Promise<PluginItem> {
  return get<PluginItem>(`/api/plugins/${encodeURIComponent(name)}`);
}

export async function installPlugin(source: { source: string; name?: string; path?: string; url?: string; branch?: string; github_repo?: string }): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/plugins/install", source, LONG_RUNNING_TIMEOUT_MS);
}

export async function uninstallPlugin(name: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/plugins/uninstall", { name });
}

export async function scaffoldPlugin(
  name: string,
  description: string,
  runtime?: string,
): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/plugins/scaffold", { name, description, runtime });
}

export async function installPluginDeps(name: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(
    `/api/plugins/${encodeURIComponent(name)}/install-deps`,
    {},
    LONG_RUNNING_TIMEOUT_MS
  );
}

export async function listPluginRegistries(): Promise<{ registries: RegistryEntry[] }> {
  return get<{ registries: RegistryEntry[] }>("/api/plugins/registries");
}

// ── Context engine ───────────────────────────────────

export interface ContextEngineHealthIssue {
  plugin: string;
  errors: string[];
}

export interface ContextEngineHealth {
  healthy: boolean;
  active_plugins: string[];
  issues: ContextEngineHealthIssue[];
}

export type ContextEngineMode = "default" | "single" | "stacked";

export interface ContextEngineHookCoverage {
  ingest: boolean;
  after_turn: boolean;
  assemble: boolean;
  compact: boolean;
  bootstrap: boolean;
  prepare_subagent: boolean;
  merge_subagent: boolean;
  // Runtime launcher tag (`python`, `native`, …); null when the manifest omits it.
  runtime: string | null;
  enabled: boolean;
  hooks_valid: boolean;
  cache_ttl_secs: number | null;
}

export interface ContextEngineChainEntry {
  plugin: string;
  hooks: ContextEngineHookCoverage | { error: string };
}

export interface ContextEngineChain {
  mode: ContextEngineMode;
  chain: ContextEngineChainEntry[];
  chain_length: number;
  fallback: string;
}

export interface ContextEngineHookStats {
  calls: number;
  successes: number;
  failures: number;
  total_ms: number;
}

export type ContextEngineHookName =
  | "ingest"
  | "after_turn"
  | "bootstrap"
  | "assemble"
  | "compact"
  | "transform_tool_result"
  | "prepare_subagent"
  | "merge_subagent";

export type ContextEngineMetrics = Record<ContextEngineHookName, ContextEngineHookStats>;

export interface ContextEngineTrace {
  trace_id: string;
  correlation_id: string;
  hook: string;
  started_at: string;
  elapsed_ms: number;
  success: boolean;
  error?: string | null;
  input_preview: unknown;
  output_preview?: unknown;
  annotations?: unknown;
}

export interface ContextEngineTraces {
  traces: ContextEngineTrace[];
  count: number;
}

export interface ContextEngineCircuitBreaker {
  max_failures: number;
  reset_secs: number;
}

export interface ContextEngineRegistry {
  name: string;
  github_repo: string;
}

export interface ContextEngineConfigSnapshot {
  engine: string;
  plugin: string | null;
  plugin_stack: string[] | null;
  // `Option<u64>` in the config: absent resolves to null, not the runtime default.
  hook_timeout_secs: number | null;
  on_hook_failure: string;
  max_retries: number;
  retry_delay_ms: number;
  hook_cache_ttl_secs: number | null;
  assemble_cache_ttl_secs: number | null;
  compact_cache_ttl_secs: number | null;
  persistent_subprocess: boolean;
  prewarm_subprocesses: boolean;
  allow_network: boolean;
  allow_filesystem: boolean;
  max_memory_mb: number | null;
  after_turn_queue_depth: number;
  circuit_breaker: ContextEngineCircuitBreaker | null;
  otel_endpoint: string | null;
  registries: ContextEngineRegistry[];
}

export interface ContextEngineSandboxPlugin {
  name: string;
  allow_filesystem?: boolean;
  allow_network?: boolean;
  max_memory_mb?: number | null;
  otel_endpoint?: string | null;
  persistent_subprocess?: boolean;
  prewarm_subprocesses?: boolean;
  after_turn_queue_depth?: number;
  circuit_breaker?: ContextEngineCircuitBreaker | null;
  error?: string;
}

export interface ContextEngineSandboxPolicy {
  mode: ContextEngineMode;
  plugins: ContextEngineSandboxPlugin[];
  global_defaults?: {
    allow_filesystem: boolean;
    allow_network: boolean;
    max_memory_mb: number | null;
    otel_endpoint: string | null;
  };
}

// The shared `get<T>` helper always parses JSON, so the 204 branches these
// three routes use for "no plugin engine" are handled explicitly.
async function getAllowNoContent<T>(path: string): Promise<T | null> {
  const response = await fetchWithTimeout(path, { headers: buildHeaders() });
  if (response.status === 204) return null;
  if (!response.ok) {
    throw await parseError(response);
  }
  return (await response.json()) as T;
}

/** 204 when no plugin engine is configured; 503 still carries the report. */
export async function getContextEngineHealth(): Promise<ContextEngineHealth | null> {
  const response = await fetchWithTimeout("/api/context-engine/health", {
    headers: buildHeaders(),
  });
  if (response.status === 204) return null;
  if (!response.ok && response.status !== 503) {
    throw await parseError(response);
  }
  return (await response.json()) as ContextEngineHealth;
}

export async function getContextEngineChain(): Promise<ContextEngineChain> {
  return get<ContextEngineChain>("/api/context-engine/chain");
}

export async function getContextEngineMetrics(): Promise<ContextEngineMetrics | null> {
  return getAllowNoContent<ContextEngineMetrics>("/api/context-engine/metrics");
}

export async function getContextEngineTraces(): Promise<ContextEngineTraces | null> {
  return getAllowNoContent<ContextEngineTraces>("/api/context-engine/traces");
}

export async function getContextEngineConfig(): Promise<ContextEngineConfigSnapshot> {
  return get<ContextEngineConfigSnapshot>("/api/context-engine/config");
}

export async function getContextEngineSandboxPolicy(): Promise<ContextEngineSandboxPolicy | null> {
  return getAllowNoContent<ContextEngineSandboxPolicy>("/api/context-engine/sandbox-policy");
}

export interface PromptVersion {
  id: string;
  agent_id: string;
  version: number;
  content_hash: string;
  system_prompt: string;
  tools: string[];
  variables: string[];
  created_at: string;
  created_by: string;
  is_active: boolean;
  description?: string;
}

export interface PromptExperiment {
  id: string;
  name: string;
  agent_id: string;
  status: "draft" | "running" | "paused" | "completed";
  traffic_split: number[];
  success_criteria: {
    require_user_helpful: boolean;
    require_no_tool_errors: boolean;
    require_non_empty: boolean;
    custom_min_score?: number;
  };
  started_at?: string;
  ended_at?: string;
  created_at: string;
  variants: ExperimentVariant[];
}

export interface ExperimentVariant {
  id?: string;
  name: string;
  prompt_version_id: string;
  description?: string;
}

export interface ExperimentVariantMetrics {
  variant_id: string;
  variant_name: string;
  total_requests: number;
  successful_requests: number;
  failed_requests: number;
  success_rate: number;
  avg_latency_ms: number;
  avg_cost_usd: number;
  total_cost_usd: number;
}

/**
 * One row of the cross-agent prompt repository overview
 * (`GET /api/prompts/overview`). Aggregates each non-hand agent's
 * prompt-version store into a single fleet-wide summary so the prompt
 * repository page can render every agent without N per-agent round trips.
 *
 * `active_version` mirrors the version flagged `is_active` in the store;
 * `live_system_prompt` is the prompt actually used in LLM calls
 * (`manifest.model.system_prompt`). The two diverge until a version is
 * bound back onto the agent manifest.
 */
export interface PromptOverviewItem {
  agent_id: string;
  agent_name: string;
  version_count: number;
  active_version?: number | null;
  active_version_id?: string | null;
  live_system_prompt: string;
  latest_version_at?: string | null;
}

export async function listPromptsOverview(): Promise<PromptOverviewItem[]> {
  const data = await get<PaginatedResponse<PromptOverviewItem>>(
    "/api/prompts/overview",
  );
  return data.items ?? [];
}

export async function listPromptVersions(agentId: string): Promise<PromptVersion[]> {
  const data = await get<PaginatedResponse<PromptVersion>>(
    `/api/agents/${encodeURIComponent(agentId)}/prompts/versions`,
  );
  return data.items ?? [];
}

export async function createPromptVersion(agentId: string, version: Omit<PromptVersion, "id" | "agent_id" | "created_at" | "is_active">): Promise<PromptVersion> {
  return post<PromptVersion>(`/api/agents/${encodeURIComponent(agentId)}/prompts/versions`, version);
}

export async function deletePromptVersion(versionId: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/prompts/versions/${encodeURIComponent(versionId)}`);
}

export async function activatePromptVersion(versionId: string, agentId: string): Promise<PromptVersion> {
  return post<PromptVersion>(`/api/prompts/versions/${encodeURIComponent(versionId)}/activate`, { agent_id: agentId });
}

export async function listExperiments(agentId: string): Promise<PromptExperiment[]> {
  const data = await get<PaginatedResponse<PromptExperiment>>(
    `/api/agents/${encodeURIComponent(agentId)}/prompts/experiments`,
  );
  return data.items ?? [];
}

export async function createExperiment(agentId: string, experiment: Omit<PromptExperiment, "id" | "agent_id" | "created_at">): Promise<PromptExperiment> {
  return post<PromptExperiment>(`/api/agents/${encodeURIComponent(agentId)}/prompts/experiments`, experiment);
}

// Status-transition endpoints now return the post-mutation `PromptExperiment`
// so callers can `setQueryData` directly without a follow-up GET. See #3832.
export async function startExperiment(experimentId: string): Promise<PromptExperiment> {
  return post<PromptExperiment>(`/api/prompts/experiments/${encodeURIComponent(experimentId)}/start`, {});
}

export async function pauseExperiment(experimentId: string): Promise<PromptExperiment> {
  return post<PromptExperiment>(`/api/prompts/experiments/${encodeURIComponent(experimentId)}/pause`, {});
}

export async function completeExperiment(experimentId: string): Promise<PromptExperiment> {
  return post<PromptExperiment>(`/api/prompts/experiments/${encodeURIComponent(experimentId)}/complete`, {});
}

export async function getExperimentMetrics(experimentId: string): Promise<ExperimentVariantMetrics[]> {
  return get<ExperimentVariantMetrics[]>(`/api/prompts/experiments/${encodeURIComponent(experimentId)}/metrics`);
}

// ---------------------------------------------------------------------------
// Registry Schema
// ---------------------------------------------------------------------------

export interface RegistrySchemaField {
  type: string;
  required?: boolean;
  description?: string;
  example?: unknown;
  default?: unknown;
  options?: string[];
  item_type?: string;
}

export interface RegistrySchemaSection {
  description?: string;
  repeatable?: boolean;
  fields?: Record<string, RegistrySchemaField>;
  sections?: Record<string, RegistrySchemaSection>;
}

export interface RegistrySchema {
  description?: string;
  file_pattern?: string;
  fields?: Record<string, RegistrySchemaField>;
  sections?: Record<string, RegistrySchemaSection>;
}

export async function fetchAllRegistrySchemas(): Promise<Record<string, RegistrySchema>> {
  return get<Record<string, RegistrySchema>>("/api/registry/schema");
}

export async function fetchRegistrySchema(contentType: string): Promise<RegistrySchema> {
  return get<RegistrySchema>(`/api/registry/schema/${encodeURIComponent(contentType)}`);
}

export interface CreateRegistryContentResponse {
  ok: boolean;
  content_type: string;
  identifier: string;
  path: string;
}

export async function createRegistryContent(
  contentType: string,
  values: Record<string, unknown>,
): Promise<CreateRegistryContentResponse> {
  return post<CreateRegistryContentResponse>(
    `/api/registry/content/${encodeURIComponent(contentType)}`,
    values,
  );
}

// ---------------------------------------------------------------------------
// Auth — change password
// ---------------------------------------------------------------------------

// ── MCP Servers API ─────────────────────────────────────────────────────
//
// The MCP API is unified under `/api/mcp/*` — both raw-configured servers
// (from `config.toml`) and catalog-installed servers live in the same
// `/api/mcp/servers` collection. `template_id` tracks provenance when a
// server was installed from a catalog entry.

export interface McpTransport {
  type: "stdio" | "sse" | "http";
  command?: string;
  args?: string[];
  url?: string;
}

/** TaintRuleId — must match the snake-cased serde tag of the Rust enum. */
export type TaintRuleId =
  | "authorization_literal"
  | "key_value_secret"
  | "well_known_prefix"
  | "opaque_token"
  | "pii_email"
  | "pii_phone"
  | "pii_credit_card"
  | "pii_ssn"
  | "sensitive_key_name";

/** Tool-level baseline action when no path entry matches. */
export type McpTaintToolAction = "scan" | "skip";

/** Severity action for a named rule set. */
export type McpTaintRuleSetAction = "block" | "warn" | "log";

export interface McpTaintPathPolicy {
  skip_rules: TaintRuleId[];
}

export interface McpTaintToolPolicy {
  default?: McpTaintToolAction;
  paths?: Record<string, McpTaintPathPolicy>;
  rule_sets?: string[];
}

export interface McpTaintPolicy {
  tools?: Record<string, McpTaintToolPolicy>;
}

export interface NamedTaintRuleSet {
  name: string;
  action?: McpTaintRuleSetAction;
  rules?: TaintRuleId[];
}

/** Manual OAuth fallback for servers whose metadata cannot be discovered (issue #8670). */
export interface McpServerOAuth {
  auth_url?: string | null;
  token_url?: string | null;
  client_id?: string | null;
  /** Name of the env var holding the client secret; never the secret itself. */
  client_secret_env?: string | null;
  scopes?: string[];
  user_scopes?: string[];
}

export interface McpServerConfigured {
  /** Stable identifier; falls back to `name` when the backend omits it. */
  id?: string;
  name: string;
  transport: McpTransport;
  timeout_secs?: number;
  env?: string[];
  headers?: string[];
  /**
   * Manual OAuth fallback. On update, an absent key leaves the stored block
   * unchanged and an explicit `null` clears it.
   */
  oauth?: McpServerOAuth | null;
  /** Catalog template this server was installed from, when applicable. */
  template_id?: string;
  auth_state?: { state: string; auth_url?: string; message?: string };
  /** Issue #3050: per-server taint scanning toggle. */
  taint_scanning?: boolean;
  /** Issue #3050: granular per-tool / per-path / per-rule taint policy. */
  taint_policy?: McpTaintPolicy;
}

export interface McpServerConnected {
  name: string;
  tools_count: number;
  tools: { name: string; description?: string }[];
  connected: boolean;
}

export interface McpServersResponse {
  configured: McpServerConfigured[];
  connected: McpServerConnected[];
  total_configured: number;
  total_connected: number;
}

export async function listMcpServers(): Promise<McpServersResponse> {
  return get<McpServersResponse>("/api/mcp/servers");
}

export async function getMcpServer(id: string): Promise<McpServerConfigured> {
  return get<McpServerConfigured>(`/api/mcp/servers/${encodeURIComponent(id)}`);
}

// ── MCP Catalog (read-only browse of registry templates) ────────

export interface McpCatalogRequiredEnv {
  name: string;
  label: string;
  help?: string;
  is_secret?: boolean;
  get_url?: string;
}

export interface McpCatalogEntry {
  id: string;
  name: string;
  description: string;
  icon?: string;
  category?: string;
  installed: boolean;
  tags?: string[];
  transport?: McpTransport;
  required_env?: McpCatalogRequiredEnv[];
  has_oauth?: boolean;
  setup_instructions?: string;
}

export interface McpCatalogResponse {
  entries: McpCatalogEntry[];
  count: number;
}

export async function listMcpCatalog(): Promise<McpCatalogResponse> {
  return get<McpCatalogResponse>("/api/mcp/catalog");
}

export async function getMcpCatalogEntry(id: string): Promise<McpCatalogEntry> {
  return get<McpCatalogEntry>(`/api/mcp/catalog/${encodeURIComponent(id)}`);
}

// ── MCP Server mutations ────────────────────────────────────────────────

/** Install a server from a catalog template with the supplied credentials. */
export type AddMcpServerFromTemplate = {
  template_id: string;
  credentials?: Record<string, string>;
};

/** Create a server from a raw spec (same shape as a configured entry). */
export type AddMcpServerSpec = Omit<McpServerConfigured, "id"> & { name: string };

/**
 * Body is either `{ template_id, credentials }` to install a catalog entry,
 * or a raw `McpServerConfigured` spec. The backend disambiguates by the
 * presence of `template_id`.
 */
export async function addMcpServer(
  body: AddMcpServerFromTemplate | AddMcpServerSpec,
): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/mcp/servers", body);
}

export async function updateMcpServer(
  id: string,
  server: Partial<McpServerConfigured>,
): Promise<ApiActionResponse> {
  return put<ApiActionResponse>(`/api/mcp/servers/${encodeURIComponent(id)}`, server);
}

export interface PatchMcpTaintRequest {
  taint_scanning?: boolean;
  taint_policy?: McpTaintPolicy;
}

export async function patchMcpServerTaint(
  id: string,
  body: PatchMcpTaintRequest,
): Promise<ApiActionResponse> {
  return patch<ApiActionResponse>(
    `/api/mcp/servers/${encodeURIComponent(id)}/taint`,
    body,
  );
}

export async function deleteMcpServer(id: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/mcp/servers/${encodeURIComponent(id)}`);
}

export async function reconnectMcpServer(id: string): Promise<ApiActionResponse> {
  return post<ApiActionResponse>(`/api/mcp/servers/${encodeURIComponent(id)}/reconnect`, {});
}

// ── MCP Health & Reload ────────────────────────────────────────────────

export interface McpHealthEntry {
  id: string;
  status: string;
  tool_count?: number;
  last_ok?: string | null;
  last_error?: string | null;
  consecutive_failures?: number;
  reconnecting?: boolean;
  reconnect_attempts?: number;
  connected_since?: string | null;
}

export interface McpHealthResponse {
  health: McpHealthEntry[];
  count: number;
}

export async function getMcpHealth(): Promise<McpHealthResponse> {
  return get<McpHealthResponse>("/api/mcp/health");
}

export async function reloadMcp(): Promise<ApiActionResponse> {
  return post<ApiActionResponse>("/api/mcp/reload", {});
}

// ── MCP `[[taint_rules]]` Registry ──────────────────────────────────────

/** Summary of one named taint rule set defined by `[[taint_rules]]`. */
export interface McpTaintRuleSummary {
  /** Identifier referenced by `McpTaintToolPolicy.rule_sets`. */
  name: string;
  /** Severity action this set applies when one of its rules fires. */
  action: "block" | "warn" | "log";
  /** Number of `TaintRuleId` variants this set covers (display-only). */
  rule_count: number;
}

/**
 * Read-only list of `[[taint_rules]]` for dashboard validation.
 *
 * Used by `TaintPolicyEditor` to flag rule_set names that don't match any
 * registered set — without this, typos sit silent in production until a
 * scanner WARN line happens to be noticed in logs.
 */
export async function listMcpTaintRules(): Promise<McpTaintRuleSummary[]> {
  return get<McpTaintRuleSummary[]>("/api/mcp/taint-rules");
}

// ── MCP OAuth Auth ──────────────────────────────────────────────────────

export interface McpAuthStatusResponse {
  server: string;
  auth: { state: string; auth_url?: string; message?: string };
}

export interface McpAuthStartResponse {
  auth_url: string;
  server: string;
}

export async function getMcpAuthStatus(id: string): Promise<McpAuthStatusResponse> {
  return get<McpAuthStatusResponse>(`/api/mcp/servers/${encodeURIComponent(id)}/auth/status`);
}

export async function startMcpAuth(id: string): Promise<McpAuthStartResponse> {
  return post<McpAuthStartResponse>(`/api/mcp/servers/${encodeURIComponent(id)}/auth/start`, {});
}

export async function revokeMcpAuth(id: string): Promise<{ server: string; state: string }> {
  return del<{ server: string; state: string }>(`/api/mcp/servers/${encodeURIComponent(id)}/auth/revoke`);
}

// ---------------------------------------------------------------------------

export async function changePassword(
  currentPassword: string,
  newPassword: string | null,
  newUsername: string | null,
): Promise<{ ok: boolean; error?: string; message?: string }> {
  return post<{ ok: boolean; error?: string; message?: string }>(
    "/api/auth/change-password",
    {
      current_password: currentPassword,
      ...(newPassword ? { new_password: newPassword } : {}),
      ...(newUsername ? { new_username: newUsername } : {}),
    },
  );
}

// ---------------------------------------------------------------------------
// Terminal (tmux windows)
// ---------------------------------------------------------------------------

export interface TerminalWindow {
  id: string;
  index: number;
  name: string;
  active: boolean;
}

export interface TerminalHealth {
  ok: boolean;
  tmux: boolean;
  max_windows: number;
  os: string;
}

export async function getTerminalHealth(): Promise<TerminalHealth> {
  return get<TerminalHealth>("/api/terminal/health");
}

export async function listTerminalWindows(): Promise<TerminalWindow[]> {
  const response = await fetchWithTimeout("/api/terminal/windows", { headers: buildHeaders() });
  if (!response.ok) throw await parseError(response);
  const data = (await response.json()) as { windows?: TerminalWindow[] } | TerminalWindow[];
  return Array.isArray(data) ? data : (data.windows ?? []);
}

export async function createTerminalWindow(body: { name?: string } = {}): Promise<void> {
  const response = await fetchWithTimeout("/api/terminal/windows", {
    method: "POST",
    headers: buildHeaders({ "Content-Type": "application/json" }),
    body: JSON.stringify(body),
  });
  if (!response.ok) throw await parseError(response);
}

export async function renameTerminalWindow(windowId: string, name: string): Promise<void> {
  const response = await fetchWithTimeout(
    `/api/terminal/windows/${encodeURIComponent(windowId)}`,
    {
      method: "PATCH",
      headers: buildHeaders({ "Content-Type": "application/json" }),
      body: JSON.stringify({ name }),
    },
  );
  if (!response.ok) throw await parseError(response);
}

export async function deleteTerminalWindow(windowId: string): Promise<void> {
  const response = await fetchWithTimeout(
    `/api/terminal/windows/${encodeURIComponent(windowId)}`,
    { method: "DELETE", headers: buildHeaders() },
  );
  if (!response.ok) throw await parseError(response);
}

// ── Auto-Dream (background memory consolidation) ──────────────────────

export type AutoDreamStatusName =
  | "running"
  | "completed"
  | "failed"
  | "aborted";

export interface AutoDreamTurn {
  text: string;
  tool_use_count: number;
}

/** Token accounting snapshot from a completed dream. Populated only on
 * the `completed` status; absent for running / failed / aborted. The
 * cache_* fields let the dashboard surface cache-hit rate so operators
 * can see the forkedAgent cost savings in real terms. */
export interface AutoDreamUsage {
  input_tokens: number;
  output_tokens: number;
  cache_read_input_tokens: number;
  cache_creation_input_tokens: number;
  iterations: number;
  latency_ms: number;
  cost_usd?: number;
}

export interface AutoDreamProgress {
  task_id: string;
  agent_id: string;
  started_at_ms: number;
  ended_at_ms: number | null;
  status: AutoDreamStatusName;
  phase: string;
  tool_use_count: number;
  memories_touched: string[];
  turns: AutoDreamTurn[];
  error: string | null;
  usage?: AutoDreamUsage;
}

export interface AutoDreamAgentStatus {
  agent_id: string;
  agent_name: string;
  auto_dream_enabled: boolean;
  last_consolidated_at_ms: number;
  /** Unix-ms when the time gate reopens. Omitted when the agent has never been dreamed. */
  next_eligible_at_ms?: number;
  /** Hours since last consolidation. Omitted when the agent has never been dreamed. */
  hours_since_last?: number;
  sessions_since_last: number;
  /** Resolved min_hours (manifest override or global default). */
  effective_min_hours: number;
  /** Resolved min_sessions (manifest override or global default; 0 = gate disabled). */
  effective_min_sessions: number;
  lock_path: string;
  progress: AutoDreamProgress | null;
  can_abort: boolean;
}

export interface AutoDreamStatus {
  enabled: boolean;
  min_hours: number;
  min_sessions: number;
  check_interval_secs: number;
  lock_dir: string;
  agents: AutoDreamAgentStatus[];
}

export interface AutoDreamTriggerOutcome {
  fired: boolean;
  agent_id: string;
  task_id: string | null;
  reason: string;
}

export interface AutoDreamAbortOutcome {
  aborted: boolean;
  agent_id: string;
  reason: string;
}

export async function getAutoDreamStatus(): Promise<AutoDreamStatus> {
  return get<AutoDreamStatus>("/api/auto-dream/status");
}

export async function triggerAutoDream(agentId: string): Promise<AutoDreamTriggerOutcome> {
  return post<AutoDreamTriggerOutcome>(
    `/api/auto-dream/agents/${encodeURIComponent(agentId)}/trigger`,
    {},
  );
}

export async function abortAutoDream(agentId: string): Promise<AutoDreamAbortOutcome> {
  return post<AutoDreamAbortOutcome>(
    `/api/auto-dream/agents/${encodeURIComponent(agentId)}/abort`,
    {},
  );
}

export async function setAutoDreamEnabled(
  agentId: string,
  enabled: boolean,
): Promise<{ agent_id: string; enabled: boolean }> {
  return put<{ agent_id: string; enabled: boolean }>(
    `/api/auto-dream/agents/${encodeURIComponent(agentId)}/enabled`,
    { enabled },
  );
}

// ---------------------------------------------------------------------------
// RBAC users (Phase 4 / M6)
// ---------------------------------------------------------------------------

export type UserRoleName = "owner" | "admin" | "user" | "viewer";

export interface UserItem {
  name: string;
  role: string;
  channel_bindings: Record<string, string>;
  has_api_key: boolean;
  // Summary flags — true when the user overrides the role default for
  // that slot. Bodies stay on the per-user detail endpoints.
  has_policy: boolean;
  has_memory_access: boolean;
  has_budget: boolean;
}

export interface UserUpsertPayload {
  name: string;
  role: string;
  channel_bindings?: Record<string, string>;
  api_key_hash?: string | null;
}

export interface BulkImportRow {
  index: number;
  name: string;
  status: string;
  error: string | null;
}

export interface BulkImportResult {
  created: number;
  updated: number;
  failed: number;
  dry_run: boolean;
  rows: BulkImportRow[];
}

export async function listUsers(): Promise<UserItem[]> {
  return get<UserItem[]>("/api/users");
}

export async function getUser(name: string): Promise<UserItem> {
  return get<UserItem>(`/api/users/${encodeURIComponent(name)}`);
}

export async function createUser(payload: UserUpsertPayload): Promise<UserItem> {
  return post<UserItem>("/api/users", payload);
}

export async function updateUser(
  originalName: string,
  payload: UserUpsertPayload,
): Promise<UserItem> {
  return put<UserItem>(
    `/api/users/${encodeURIComponent(originalName)}`,
    payload,
  );
}

export async function deleteUser(name: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/users/${encodeURIComponent(name)}`);
}

export async function importUsers(
  rows: UserUpsertPayload[],
  options: { dryRun?: boolean } = {},
): Promise<BulkImportResult> {
  return post<BulkImportResult>("/api/users/import", {
    rows,
    dry_run: options.dryRun ?? false,
  });
}

// ---------------------------------------------------------------------------
// User groups (#7745)
//
// Shape mirrors `routes/groups.rs::GroupView` / `GroupUpsert`. Membership is
// FLAT — a group has members and no parent or child; see the doc-comment on
// `GroupConfig` in `librefang-types` for why.
// ---------------------------------------------------------------------------

export interface GroupItem {
  name: string;
  description: string;
  members: string[];
  roles: string[];
  member_count: number;
  // Members with no matching `[[users]]` entry. Not an error: membership can
  // be synced from an external identity provider before the person has ever
  // authenticated here. Surfaced so the UI can badge the row.
  unknown_members: string[];
}

export interface GroupUpsertPayload {
  name: string;
  description?: string;
  members?: string[];
  roles?: string[];
}

export interface UserGroupsResult {
  name: string;
  groups: string[];
  roles: string[];
}

export async function listGroups(): Promise<GroupItem[]> {
  return get<GroupItem[]>("/api/groups");
}

export async function getGroup(name: string): Promise<GroupItem> {
  return get<GroupItem>(`/api/groups/${encodeURIComponent(name)}`);
}

export async function createGroup(payload: GroupUpsertPayload): Promise<GroupItem> {
  return post<GroupItem>("/api/groups", payload);
}

export async function updateGroup(
  originalName: string,
  payload: GroupUpsertPayload,
): Promise<GroupItem> {
  return put<GroupItem>(
    `/api/groups/${encodeURIComponent(originalName)}`,
    payload,
  );
}

export async function deleteGroup(name: string): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(`/api/groups/${encodeURIComponent(name)}`);
}

export async function addGroupMember(
  group: string,
  user: string,
): Promise<GroupItem> {
  return put<GroupItem>(
    `/api/groups/${encodeURIComponent(group)}/members/${encodeURIComponent(user)}`,
    {},
  );
}

export async function removeGroupMember(
  group: string,
  user: string,
): Promise<GroupItem> {
  return del<GroupItem>(
    `/api/groups/${encodeURIComponent(group)}/members/${encodeURIComponent(user)}`,
  );
}

export async function getUserGroups(name: string): Promise<UserGroupsResult> {
  return get<UserGroupsResult>(`/api/users/${encodeURIComponent(name)}/groups`);
}

// ---------------------------------------------------------------------------
// API-key rotation (RBAC follow-up to #3054 / M3 / M6)
//
// Owner-only. Returns the new plaintext key in the response — that is the
// only time the server exposes it; we never log, persist, or re-derive it.
// ---------------------------------------------------------------------------

export interface RotateUserKeyResponse {
  status: string;
  new_api_key: string;
  sessions_invalidated: number;
}

export async function rotateUserKey(name: string): Promise<RotateUserKeyResponse> {
  return post<RotateUserKeyResponse>(
    `/api/users/${encodeURIComponent(name)}/rotate-key`,
    {},
  );
}

// ---------------------------------------------------------------------------
// Audit query (RBAC M5 / #3203). Shape mirrors `routes/audit.rs::audit_query`
// — keep field names in lockstep, the server returns raw `serde_json::Value`
// so a drift here is silently wrong wire-format on the page.
// ---------------------------------------------------------------------------

export interface AuditQueryFilters {
  user?: string; // UUID or configured name
  action?: string; // AuditAction variant name, case-insensitive
  agent?: string;
  channel?: string;
  from?: string; // ISO-8601 lower bound (inclusive)
  to?: string; // ISO-8601 upper bound (inclusive)
  limit?: number; // default 200, hard cap 5000
}

export interface AuditQueryEntry {
  seq: number;
  timestamp: string;
  agent_id: string;
  action: string;
  detail: string;
  outcome: string;
  user_id: string | null;
  channel: string | null;
  hash: string;
}

export interface AuditQueryResponse {
  entries: AuditQueryEntry[];
  count: number;
  limit: number;
}

export async function queryAudit(
  filters: AuditQueryFilters = {},
): Promise<AuditQueryResponse> {
  const params = new URLSearchParams();
  for (const [k, v] of Object.entries(filters)) {
    if (v === undefined || v === null || v === "") continue;
    params.set(k, String(v));
  }
  const qs = params.toString();
  return get<AuditQueryResponse>(
    `/api/audit/query${qs ? `?${qs}` : ""}`,
  );
}

// ---------------------------------------------------------------------------
// Per-user budget (RBAC M5)
// ---------------------------------------------------------------------------

/// Per-window spend + cap pair returned by GET /api/budget/users/{user_id}.
export interface UserBudgetWindow {
  spend: number;
  limit: number;
  pct: number;
}

/// Shape returned by GET /api/budget/users/{user_id} — see
/// `routes/budget.rs::user_budget_detail`.
export interface UserBudgetResponse {
  user_id: string;
  name: string | null;
  role: string | null;
  hourly: UserBudgetWindow;
  daily: UserBudgetWindow;
  monthly: UserBudgetWindow;
  alert_threshold: number;
  alert_breach: boolean;
  /// True once the M5 enforcement arm is wired (commit 4a00a646). Kept
  /// in the payload so the dashboard can surface a "deferred" notice
  /// against older daemons that may still report `false`.
  enforced: boolean;
}

/// Body shape for PUT /api/budget/users/{user_id}. Mirrors
/// `librefang_types::config::UserBudgetConfig`. Any window left at 0
/// means "unlimited on that window"; same semantics as the kernel
/// metering check.
export interface UserBudgetPayload {
  max_hourly_usd: number;
  max_daily_usd: number;
  max_monthly_usd: number;
  alert_threshold: number;
}

export async function getUserBudget(name: string): Promise<UserBudgetResponse> {
  return get<UserBudgetResponse>(
    `/api/budget/users/${encodeURIComponent(name)}`,
  );
}

export async function updateUserBudget(
  name: string,
  payload: UserBudgetPayload,
): Promise<UserBudgetPayload> {
  return put(
    `/api/budget/users/${encodeURIComponent(name)}`,
    payload,
  );
}

export async function deleteUserBudget(
  name: string,
): Promise<ApiActionResponse> {
  return del<ApiActionResponse>(
    `/api/budget/users/${encodeURIComponent(name)}`,
  );
}

// ---------------------------------------------------------------------------
// Per-user permission policy (RBAC M3 / #3205 — wired to the real daemon)
// ---------------------------------------------------------------------------

export interface UserToolPolicy {
  allowed_tools: string[];
  denied_tools: string[];
}

export interface UserToolCategories {
  allowed_groups: string[];
  denied_groups: string[];
}

export interface UserMemoryAccess {
  readable_namespaces: string[];
  writable_namespaces: string[];
  pii_access: boolean;
  export_allowed: boolean;
  delete_allowed: boolean;
}

export interface ChannelToolPolicy {
  allowed_tools: string[];
  denied_tools: string[];
}

// Mirrors the `UserPolicyView` returned by `GET /api/users/{name}/policy`.
// `null` on a top-level slot = "no opinion configured" (kernel falls back
// to role-default). Empty `channel_tool_rules` map = no per-channel rules.
export interface PermissionPolicy {
  tool_policy: UserToolPolicy | null;
  tool_categories: UserToolCategories | null;
  memory_access: UserMemoryAccess | null;
  channel_tool_rules: Record<string, ChannelToolPolicy>;
}

// PUT body shape: every key independently nullable. `undefined` = preserve
// existing, `null` = clear. `channel_tool_rules` collapses absent/null to
// "preserve"; pass `{}` to clear.
export interface PermissionPolicyUpdate {
  tool_policy?: UserToolPolicy | null;
  tool_categories?: UserToolCategories | null;
  memory_access?: UserMemoryAccess | null;
  channel_tool_rules?: Record<string, ChannelToolPolicy>;
}

export async function getUserPolicy(name: string): Promise<PermissionPolicy> {
  return get<PermissionPolicy>(
    `/api/users/${encodeURIComponent(name)}/policy`,
  );
}

export async function updateUserPolicy(
  name: string,
  policy: PermissionPolicyUpdate,
): Promise<PermissionPolicy> {
  return put<PermissionPolicy>(
    `/api/users/${encodeURIComponent(name)}/policy`,
    policy,
  );
}

// ---------------------------------------------------------------------------
// Effective permissions snapshot (RBAC follow-up to M3/M5/M6)
// ---------------------------------------------------------------------------

// Mirrors the shape of `librefang_kernel::auth::EffectivePermissions`.
// Per-slice fields are nullable so the simulator can distinguish "no policy
// declared" (null) from "explicit empty allow-list" (object with empty
// arrays). Server returns 404 for unknown users — callers handle that via
// the query hook's error state, not by getting a synthesised default.

export interface EffectiveToolPolicy {
  allowed_tools: string[];
  denied_tools: string[];
}

export interface EffectiveToolCategories {
  allowed_groups: string[];
  denied_groups: string[];
}

export interface EffectiveMemoryAccess {
  readable_namespaces: string[];
  writable_namespaces: string[];
  pii_access: boolean;
  export_allowed: boolean;
  delete_allowed: boolean;
}

export interface EffectiveBudget {
  max_hourly_usd: number;
  max_daily_usd: number;
  max_monthly_usd: number;
  alert_threshold: number;
}

export interface EffectiveChannelToolPolicy {
  allowed_tools: string[];
  denied_tools: string[];
}

export interface EffectivePermissions {
  user_id: string;
  name: string;
  role: string;
  tool_policy: EffectiveToolPolicy | null;
  tool_categories: EffectiveToolCategories | null;
  memory_access: EffectiveMemoryAccess | null;
  budget: EffectiveBudget | null;
  channel_tool_rules: Record<string, EffectiveChannelToolPolicy>;
  channel_bindings: Record<string, string>;
}

export async function getEffectivePermissions(
  name: string,
): Promise<EffectivePermissions> {
  return get<EffectivePermissions>(
    `/api/authz/effective/${encodeURIComponent(name)}`,
  );
}

// ---------------------------------------------------------------------------
// Device pairing
// ---------------------------------------------------------------------------

export interface PairingRequestResult {
  token: string;
  qr_uri: string;
  expires_at: string;
}

export interface PairedDevice {
  device_id: string;
  display_name: string;
  platform: string;
  paired_at: string;
}

// Pairing completion is initiated by the mobile client against an arbitrary
// daemon URL (cross-origin), so it lives in `lib/mutations/connection.ts`
// rather than this same-origin api module.

export async function createPairingRequest(): Promise<PairingRequestResult> {
  return post<PairingRequestResult>("/api/pairing/request", {});
}

export async function listPairedDevices(): Promise<PairedDevice[]> {
  return get<PairedDevice[]>("/api/pairing/devices");
}

export async function removePairedDevice(deviceId: string): Promise<void> {
  return del<void>(`/api/pairing/devices/${encodeURIComponent(deviceId)}`);
}

// ---------------------------------------------------------------------------
// Knowledge bases (#8327)
// ---------------------------------------------------------------------------
// Documents uploaded once and readable by chosen agents. A base is a named
// workspace under `{workspaces_dir}/knowledge/`, so the sharing decision is
// stored in each agent's manifest rather than in a store of this feature's own.

/** An agent that holds a base, as the base sees it. */
export interface KnowledgeHolder {
  agent_id: string;
  agent_name: string;
  /** Alias the agent reaches it by — the `@name` in its TOOLS.md. */
  alias: string;
  mode: "r" | "rw";
}

export interface KnowledgeBase {
  name: string;
  /** Path as written in `agent.toml`, relative to `workspaces_dir`. */
  path: string;
  document_count: number;
  total_bytes: number;
  agents: KnowledgeHolder[];
}

export interface KnowledgeDocument {
  filename: string;
  bytes: number;
  modified?: string | null;
}

export async function listKnowledgeBases(): Promise<KnowledgeBase[]> {
  const data = await get<{ bases: KnowledgeBase[] }>("/api/knowledge");
  return data.bases ?? [];
}

export async function createKnowledgeBase(name: string): Promise<void> {
  await post<unknown>("/api/knowledge", { name });
}

export async function deleteKnowledgeBase(name: string): Promise<void> {
  return del<void>(`/api/knowledge/${encodeURIComponent(name)}`);
}

export async function listKnowledgeDocuments(name: string): Promise<KnowledgeDocument[]> {
  const data = await get<{ documents: KnowledgeDocument[] }>(
    `/api/knowledge/${encodeURIComponent(name)}/documents`,
  );
  return data.documents ?? [];
}

/**
 * Upload one document. The body is the raw file, following the
 * `POST /api/agents/{id}/upload` convention rather than introducing multipart
 * for a single-file payload.
 *
 * Unlike `uploadAgentFile`, which forwards the browser's `file.type`, the
 * content type is pinned to `application/octet-stream`: the handler takes the
 * body as `Bytes` and stores it under the filename from the path, so a media
 * type would be recorded nowhere and only risks tripping a content-type guard.
 *
 * The filename travels in the path, not a header, because it is also the
 * document's identity for the delete route — one place for the server to
 * validate it.
 */
export async function putKnowledgeDocument(
  name: string,
  filename: string,
  file: Blob,
): Promise<void> {
  const response = await fetchWithTimeout(
    `/api/knowledge/${encodeURIComponent(name)}/documents/${encodeURIComponent(filename)}`,
    {
      method: "PUT",
      headers: buildHeaders({ "Content-Type": "application/octet-stream" }),
      body: file,
    },
    LONG_RUNNING_TIMEOUT_MS,
  );
  if (!response.ok) {
    throw await parseError(response);
  }
}

export async function deleteKnowledgeDocument(name: string, filename: string): Promise<void> {
  return del<void>(
    `/api/knowledge/${encodeURIComponent(name)}/documents/${encodeURIComponent(filename)}`,
  );
}

/**
 * Set exactly which agents hold a base.
 *
 * The complete set is sent every time: agents left out are revoked, which is
 * what makes "share with nobody" an ordinary empty list rather than a separate
 * route.
 */
export async function setKnowledgeHolders(
  name: string,
  agents: { agent_id: string; mode: "r" | "rw" }[],
): Promise<KnowledgeHolder[]> {
  const data = await put<{ agents: KnowledgeHolder[] }>(
    `/api/knowledge/${encodeURIComponent(name)}/agents`,
    { agents },
  );
  return data.agents ?? [];
}
