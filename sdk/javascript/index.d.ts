// AUTO-GENERATED from openapi.json. Run: python3 scripts/codegen-sdks.py

export class LibreFangError extends Error {
  status: number;
  body: string;
  constructor(message: string, status: number, body: string);
}

// Support native Blobs without requiring the DOM library in Node projects.
type RawBody = string | ArrayBuffer | ArrayBufferView
  | (typeof globalThis extends { Blob: { prototype: infer B } } ? B : never);

export interface StreamEvent {
  content?: string;
  done?: boolean;
  error?: string;
  tool?: string;
  type?: string;
  delta?: string;
  raw?: string;
  [key: string]: unknown;
}

// list_agents documents pagination but omits the response schema.
export interface AgentPage {
  items: Array<{ id: string; name: string; [key: string]: unknown }>;
  total: number;
  offset: number;
  limit: number | null;
}

// Preserve the original public option and resource type names.
export type AgentCreateOpts = SpawnRequest;
export type MessageOpts = Omit<MessageRequest, "message">;
export type AgentResource = AgentsResource;
export type SessionResource = SessionsResource;
export type WorkflowResource = WorkflowsResource;
export type SkillResource = SkillsResource;
export type ChannelResource = ChannelsResource;
export type ToolResource = ToolsResource;
export type ModelResource = ModelsResource;
export type ProviderResource = ModelsResource;
export type TriggerResource = WorkflowsResource;
export type ScheduleResource = WorkflowsResource;

export interface AgentEventRowView {
  cost_usd: number;
  input_tokens: number;
  latency_ms: number;
  model: string;
  output_tokens: number;
  provider: string;
  timestamp: string;
  tool_calls: number;
}

export interface AgentEventsResponse {
  events: Array<AgentEventRowView>;
}

export interface AgentIdentityRow {
  canonical_uuid: string;
  created_at: string;
  name: string;
}

export interface AgentStats24hView {
  active_now: number;
  cost_24h: number;
  p95_latency_ms: number;
  prev: AgentStatsPrevView;
  samples: number;
  sessions_24h: number;
}

export interface AgentStatsPrevView {
  cost_24h: number;
  p95_latency_ms: number;
  sessions_24h: number;
}

export interface ApproveAllForSessionRequest {
  expected_count?: number | null;
  expected_ids?: Array<string> | null;
}

export interface AttachmentRef {
  content_type?: string;
  file_id: string;
  filename?: string;
}

export interface AuthzCheckResponse {
  action: string;
  allowed: boolean;
  channel?: string | null;
  decision: string;
  reason?: string | null;
  scope: string;
  user: string;
}

export interface BaseHolderRequest {
  agent_id: string;
  mode?: string | null;
}

export interface BulkActionResult {
  agent_id: string;
  error?: string | null;
  message?: string | null;
  success: boolean;
}

export interface BulkAgentIdsRequest {
  agent_ids: Array<string>;
}

export interface BulkCreateRequest {
  agents: Array<SpawnRequest>;
}

export interface BulkCreateResult {
  agent_id?: string | null;
  code?: string | null;
  error?: string | null;
  index: number;
  name?: string | null;
  success: boolean;
}

export interface BulkImportRequest {
  dry_run?: boolean;
  rows?: Array<UserUpsert>;
}

export interface BulkImportResult {
  created: number;
  dry_run: boolean;
  failed: number;
  rows: Array<BulkImportRow>;
  updated: number;
}

export interface BulkImportRow {
  error?: string | null;
  index: number;
  name: string;
  status: string;
}

export interface CallbackBody {
  code: string;
  state: string;
}

export interface ChangePasswordRequest {
  current_password: string;
  new_password?: string | null;
  new_username?: string | null;
}

export interface ClawHubInstallRequest {
  hand?: string | null;
  slug: string;
  version?: string | null;
}

export interface CloneAgentRequest {
  include_skills?: boolean;
  include_tools?: boolean;
  new_name: string;
}

export interface ConfigureSidecarBody {
  agent?: string | null;
  instance_name?: string | null;
  values: Record<string, string>;
}

export interface CreateBaseRequest {
  name: string;
}

export interface CreateWindowRequest {
  name?: string | null;
}

export interface EphemeralRunRollupView {
  cost_usd: number;
  failed: number;
  input_tokens: number;
  output_tokens: number;
  runs: number;
}

export interface EphemeralRunView {
  agent_type?: string | null;
  cost_usd: number;
  error?: string | null;
  finished_at: string;
  id: string;
  input_tokens: number;
  iterations: number;
  label: string;
  latency_ms: number;
  model: string;
  output_tokens: number;
  provider: string;
  response: string;
  started_at: string;
  status: string;
  task: string;
  tool_calls: number;
  truncated: boolean;
  worker_name: string;
}

export interface EphemeralRunsResponse {
  rollup: EphemeralRunRollupView;
  runs: Array<EphemeralRunView>;
}

export interface ExtensionInstallRequest {
  name: string;
}

export interface ExtensionUninstallRequest {
  name: string;
}

export interface GroupUpsert {
  description?: string;
  members?: Array<string>;
  name: string;
  roles?: Array<string>;
}

export interface GroupView {
  description: string;
  member_count: number;
  members: Array<string>;
  name: string;
  roles: Array<string>;
  unknown_members: Array<string>;
}

export interface HandsHubInstallRequest {
  hand_id: string;
  registry_url?: string | null;
}

export interface InjectMessageRequest {
  message: string;
  session_id?: string | null;
}

export interface InjectMessageResponse {
  injected: boolean;
}

export type JsonArray = Array<Record<string, unknown>>;

export type JsonObject = Record<string, unknown>;

export interface LaneBody {
  session_id?: string | null;
}

export interface MessageRequest {
  attachments?: Array<AttachmentRef>;
  channel_type?: string | null;
  ephemeral?: boolean;
  group_participants?: Array<ParticipantRefSchema> | null;
  incognito?: boolean;
  is_group?: boolean;
  message: string;
  reasoning_effort?: string | null;
  sender_id?: string | null;
  sender_name?: string | null;
  session_id?: string | null;
  show_thinking?: boolean | null;
  thinking?: boolean | null;
  was_mentioned?: boolean;
}

export interface MessageResponse {
  cost_usd?: number | null;
  decision_traces?: Array<unknown>;
  input_tokens: number;
  iterations: number;
  memories_saved?: Array<string>;
  memories_used?: Array<string>;
  memory_conflicts?: Array<unknown>;
  output_tokens: number;
  owner_notice?: string | null;
  queued_admission_id?: string | null;
  response: string;
  session_id?: string | null;
  thinking?: string | null;
  silent?: boolean;
}

export interface MigrateRequest {
  dry_run?: boolean;
  source: string;
  source_dir: string;
  target_dir: string;
}

export interface MigrateScanRequest {
  path: string;
}

export interface ParticipantRefSchema {
  display_name: string;
  jid: string;
}

export interface PatchAgentConfigRequest {
  api_key_env?: string | null;
  archetype?: string | null;
  avatar_url?: string | null;
  base_url?: string | null;
  color?: string | null;
  context_window?: number | null;
  description?: string | null;
  emoji?: string | null;
  fallback_models?: Array<unknown> | null;
  frequency_penalty?: number | null;
  greeting_style?: string | null;
  max_output_tokens?: number | null;
  max_tokens?: number | null;
  min_p?: number | null;
  model?: string | null;
  name?: string | null;
  presence_penalty?: number | null;
  provider?: string | null;
  repeat_penalty?: number | null;
  system_prompt?: string | null;
  temperature?: number | null;
  top_k?: number | null;
  top_p?: number | null;
  vibe?: string | null;
  web_search_augmentation?: string | null;
}

export interface ProviderKeyMutationResponse {
  provider: string;
  removed?: boolean | null;
  status: string;
}

export interface ProviderKeysResponse {
  providers: Array<string>;
}

export interface PushMessageRequest {
  channel: string;
  message: string;
  recipient: string;
  thread_id?: string | null;
}

export interface RefreshRequest {
  access_token?: string | null;
  provider?: string | null;
  refresh_token?: string | null;
}

export interface RenameWindowRequest {
  name: string;
}

export interface RotateKeyResponse {
  new_api_key: string;
  sessions_invalidated: number;
  status: string;
}

export interface SaveAsAgentTypeRequest {
  template_name: string;
}

export interface SessionContextResponse {
  max_context_tokens: number;
  max_context_tokens_assumed: boolean;
  max_context_tokens_source: string;
  model: string;
  pct: number;
  pressure: string;
  used_tokens: number;
}

export interface SetAgentChannelsRequest {
  channels: Array<string>;
  expected_version?: string | null;
}

export interface SetAgentFileRequest {
  content: string;
}

export interface SetAgentMcpServersRequest {
  expected_version?: string | null;
  mcp_servers: Array<string>;
}

export interface SetAgentToolsRequest {
  capabilities_tools?: Array<string> | null;
  disabled?: boolean | null;
  expected_version?: string | null;
  tool_allowlist?: Array<string> | null;
  tool_blocklist?: Array<string> | null;
}

export interface SetEnabledRequest {
  enabled: boolean;
}

export interface SetHoldersRequest {
  agents: Array<BaseHolderRequest>;
}

export interface SetModeRequest {
  mode: string;
}

export interface SetProviderKeyRequest {
  api_key: string;
}

export interface SidecarSchema {
  description: string;
  display_name: string;
  fields: Array<SidecarSchemaField>;
  name: string;
  sdk_version?: string | null;
}

export interface SidecarSchemaField {
  advanced?: boolean;
  key: string;
  label: string;
  options?: Array<string> | null;
  placeholder?: string;
  required?: boolean;
  type: string;
}

export interface SkillInstallRequest {
  hand?: string | null;
  name: string;
}

export interface SkillUninstallRequest {
  name: string;
}

export interface SpawnEphemeralRequest {
  agent_type?: string | null;
  label?: string | null;
  max_iterations?: number | null;
  message: string;
  model?: string | null;
  parent: string;
  provider?: string | null;
  system_prompt?: string | null;
  tools?: Array<string> | null;
}

export interface SpawnEphemeralResponse {
  cost_usd?: number | null;
  iterations: number;
  name: string;
  response: string;
  tools: Array<string>;
}

export interface SpawnRequest {
  manifest_toml?: string;
  name?: string | null;
  signed_manifest?: string | null;
  template?: string | null;
}

export interface SpawnResponse {
  agent_id: string;
  name: string;
}

export interface TotpConfirmBody {
  code: string;
}

export interface TotpRevokeBody {
  code: string;
}

export interface TotpSetupBody {
  current_code?: string | null;
}

export interface UpdateIdentityRequest {
  archetype?: string | null;
  avatar_url?: string | null;
  color?: string | null;
  emoji?: string | null;
  greeting_style?: string | null;
  vibe?: string | null;
}

export interface UserGroupsView {
  groups: Array<string>;
  name: string;
  roles: Array<string>;
}

export interface UserIdentityUpdate {
  emoji?: string | null;
}

export interface UserUpsert {
  api_key_hash?: string | null;
  channel_bindings?: Record<string, string>;
  name: string;
  role?: string;
}

export interface UserView {
  channel_bindings: Record<string, string>;
  emoji?: string | null;
  has_api_key: boolean;
  has_avatar: boolean;
  has_budget: boolean;
  has_memory_access: boolean;
  has_policy: boolean;
  name: string;
  role: string;
}

export interface VaultSetRequest {
  value: string;
}

export interface WhoamiView {
  emoji?: string | null;
  groups: Array<string>;
  has_avatar: boolean;
  idp_groups: Array<string>;
  name: string;
  principal?: string | null;
  role: string;
  roles: Array<string>;
  user_id: string;
}

export class LibreFang {
  baseUrl: string;
  constructor(baseUrl: string, opts?: { headers?: Record<string, string> });
  a2a: A2AResource;
  agents: AgentsResource;
  approvals: ApprovalsResource;
  auth: AuthResource;
  auto_dream: AutoDreamResource;
  budget: BudgetResource;
  channels: ChannelsResource;
  extensions: ExtensionsResource;
  goals: GoalsResource;
  groups: GroupsResource;
  hands: HandsResource;
  inbox: InboxResource;
  knowledge: KnowledgeResource;
  mcp: McpResource;
  media: MediaResource;
  memory: MemoryResource;
  models: ModelsResource;
  network: NetworkResource;
  pairing: PairingResource;
  plugins: PluginsResource;
  proactive_memory: ProactiveMemoryResource;
  prompts: PromptsResource;
  sessions: SessionsResource;
  skills: SkillsResource;
  system: SystemResource;
  tasks: TasksResource;
  terminal: TerminalResource;
  tools: ToolsResource;
  users: UsersResource;
  vault: VaultResource;
  webhooks: WebhooksResource;
  workflows: WorkflowsResource;
}

export interface A2AResource {
  a2aListExternalAgents(): Promise<JsonObject>;
  a2aGetExternalAgent(id: string): Promise<JsonObject>;
  a2aApproveExternal(id: string): Promise<JsonObject>;
  a2aDiscoverExternal(data: JsonObject): Promise<JsonObject>;
  a2aSendExternal(data: JsonObject): Promise<JsonObject>;
  a2aExternalTaskStatus(id: string, query: { url: string }): Promise<JsonObject>;
}

export interface AgentsResource {
  listAgents(query?: { q?: string; status?: string; limit?: number; offset?: number; sort?: string; order?: string; include_hands?: boolean; owner?: string }): Promise<AgentPage>;
  spawnAgent(data: SpawnRequest): Promise<SpawnResponse>;
  bulkCreateAgents(data: BulkCreateRequest): Promise<JsonObject>;
  bulkDeleteAgents(data: BulkAgentIdsRequest): Promise<JsonObject>;
  bulkStartAgents(data: BulkAgentIdsRequest): Promise<JsonObject>;
  bulkStopAgents(data: BulkAgentIdsRequest): Promise<JsonObject>;
  listAgentIdentities(): Promise<Array<AgentIdentityRow>>;
  resetAgentIdentity(name: string, query?: { confirm?: boolean }): Promise<unknown>;
  spawnEphemeralAgent(data: SpawnEphemeralRequest): Promise<SpawnEphemeralResponse>;
  getAgent(id: string): Promise<JsonObject>;
  killAgent(id: string, query?: { confirm?: boolean }): Promise<unknown>;
  patchAgent(id: string, data: JsonObject): Promise<JsonObject>;
  serveAgentAvatar(id: string): Promise<Uint8Array>;
  uploadAgentAvatar(id: string, body: RawBody, contentType?: string): Promise<JsonObject>;
  deleteAgentAvatar(id: string): Promise<JsonObject>;
  getAgentChannels(id: string): Promise<JsonObject>;
  setAgentChannels(id: string, data: SetAgentChannelsRequest): Promise<JsonObject>;
  cloneAgent(id: string, data: CloneAgentRequest): Promise<JsonObject>;
  patchAgentConfig(id: string, data: PatchAgentConfigRequest): Promise<JsonObject>;
  getAgentDeliveries(id: string, query?: { limit?: number }): Promise<JsonObject>;
  listAgentEphemeralRuns(id: string, query?: { limit?: number }): Promise<EphemeralRunsResponse>;
  listAgentEvents(id: string, query?: { limit?: number }): Promise<AgentEventsResponse>;
  listAgentFiles(id: string): Promise<JsonObject>;
  getAgentFile(id: string, filename: string): Promise<JsonObject>;
  setAgentFile(id: string, filename: string, data: SetAgentFileRequest): Promise<JsonObject>;
  deleteAgentFile(id: string, filename: string): Promise<JsonObject>;
  deleteHandAgentRuntimeConfig(id: string): Promise<void>;
  patchHandAgentRuntimeConfig(id: string, data: PatchAgentConfigRequest): Promise<JsonObject>;
  clearAgentHistory(id: string): Promise<JsonObject>;
  updateAgentIdentity(id: string, data: UpdateIdentityRequest): Promise<JsonObject>;
  injectMessage(id: string, data: InjectMessageRequest): Promise<InjectMessageResponse>;
  agentLogs(id: string, query?: { n?: number; level?: string; offset?: number }): Promise<JsonObject>;
  getAgentManifestToml(id: string): Promise<string>;
  listAgentManifestHistory(id: string, query?: { limit?: number }): Promise<JsonObject>;
  restoreAgentManifestVersion(id: string, version_id: number): Promise<JsonObject>;
  getAgentMcpServers(id: string): Promise<JsonObject>;
  setAgentMcpServers(id: string, data: SetAgentMcpServersRequest): Promise<JsonObject>;
  sendMessage(id: string, data: MessageRequest): Promise<MessageResponse>;
  sendMessageStream(id: string, data: MessageRequest): AsyncGenerator<StreamEvent>;
  agentMetrics(id: string): Promise<JsonObject>;
  setAgentMode(id: string, data: SetModeRequest): Promise<JsonObject>;
  setModel(id: string, data: JsonObject): Promise<JsonObject>;
  getAgentModelRouting(id: string): Promise<JsonObject>;
  setAgentModelRouting(id: string, data: JsonObject): Promise<JsonObject>;
  pushMessage(id: string, data: PushMessageRequest): Promise<JsonObject>;
  getAgentQueue(id: string, query?: { session_id?: string }): Promise<JsonObject>;
  pauseAgentQueue(id: string, data: LaneBody): Promise<JsonObject>;
  resumeAgentQueue(id: string, data: LaneBody): Promise<JsonObject>;
  discardAgentTurn(id: string, admission_id: string): Promise<JsonObject>;
  reloadAgentManifest(id: string): Promise<JsonObject>;
  resumeAgent(id: string): Promise<unknown>;
  listAgentRuntime(id: string): Promise<JsonArray>;
  saveAgentAsAgentType(id: string, data: SaveAsAgentTypeRequest): Promise<unknown>;
  getAgentSession(id: string, query?: { session_id?: string; materialize?: boolean }): Promise<JsonObject>;
  compactSession(id: string): Promise<JsonObject>;
  getAgentSessionContext(id: string, query?: { session_id?: string }): Promise<SessionContextResponse>;
  rebootSession(id: string): Promise<JsonObject>;
  resetSession(id: string): Promise<JsonObject>;
  listAgentSessions(id: string): Promise<JsonObject>;
  createAgentSession(id: string, data: JsonObject): Promise<JsonObject>;
  importSession(id: string, data: JsonObject): Promise<JsonObject>;
  exportSession(id: string, session_id: string): Promise<JsonObject>;
  stopSession(id: string, session_id: string): Promise<JsonObject>;
  attachSessionStream(id: string, session_id: string): AsyncGenerator<StreamEvent>;
  switchAgentSession(id: string, session_id: string): Promise<JsonObject>;
  exportSessionTrajectory(id: string, session_id: string, query?: { format?: string }): Promise<JsonObject>;
  getAgentSkills(id: string): Promise<JsonObject>;
  setAgentSkills(id: string, data: JsonObject): Promise<JsonObject>;
  getAgentStats(id: string): Promise<AgentStats24hView>;
  stopAgent(id: string): Promise<JsonObject>;
  suspendAgent(id: string): Promise<unknown>;
  getAgentTools(id: string): Promise<JsonObject>;
  setAgentTools(id: string, data: SetAgentToolsRequest): Promise<JsonObject>;
  getAgentTraces(id: string): Promise<JsonObject>;
  uploadFile(id: string, body: RawBody, contentType: string): Promise<JsonObject>;
  listWorkspaceFiles(id: string): Promise<JsonObject>;
  readWorkspaceFile(id: string, path: string): Promise<JsonObject>;
  serveUpload(file_id: string): Promise<Uint8Array>;
}

export interface ApprovalsResource {
  listApprovals(query?: { limit?: number; offset?: number }): Promise<JsonObject>;
  createApproval(data: JsonObject): Promise<JsonObject>;
  auditLog(query?: { limit?: number; offset?: number; agent_id?: string; tool_name?: string }): Promise<JsonObject>;
  batchResolve(data: JsonObject): Promise<JsonObject>;
  approvalCount(): Promise<JsonObject>;
  listApprovalsForSession(session_id: string): Promise<JsonObject>;
  approveAllForSession(session_id: string, data: ApproveAllForSessionRequest): Promise<JsonObject>;
  rejectAllForSession(session_id: string): Promise<JsonObject>;
  totpConfirm(data: TotpConfirmBody): Promise<JsonObject>;
  totpRevoke(data: TotpRevokeBody): Promise<JsonObject>;
  totpSetup(data: TotpSetupBody): Promise<JsonObject>;
  totpStatus(): Promise<JsonObject>;
  getApproval(id: string): Promise<JsonObject>;
  approveRequest(id: string, data: JsonObject): Promise<JsonObject>;
  modifyRequest(id: string, data: JsonObject): Promise<JsonObject>;
  rejectRequest(id: string): Promise<JsonObject>;
}

export interface AuthResource {
  authCallback(query?: { code?: string; state?: string; error?: string; error_description?: string }): Promise<JsonObject>;
  authCallbackPost(data: CallbackBody): Promise<JsonObject>;
  changePassword(data: ChangePasswordRequest): Promise<JsonObject>;
  dashboardAuthCheck(): Promise<JsonObject>;
  dashboardLogin(data: JsonObject): Promise<JsonObject>;
  authIntrospect(data: JsonObject): Promise<JsonObject>;
  authLogin(): Promise<unknown>;
  authLoginProvider(provider: string): Promise<unknown>;
  dashboardLogout(): Promise<JsonObject>;
  authenticationOptions(data?: unknown): Promise<JsonObject>;
  authenticationVerify(data: JsonObject): Promise<JsonObject>;
  listCredentials(): Promise<JsonObject>;
  revokeCredential(id: string): Promise<JsonObject>;
  registrationOptions(data?: unknown): Promise<JsonObject>;
  registrationVerify(data: JsonObject): Promise<JsonObject>;
  authProviders(): Promise<JsonObject>;
  authRefresh(data: RefreshRequest): Promise<JsonObject>;
  authUserinfo(): Promise<JsonObject>;
}

export interface AutoDreamResource {
  autoDreamAbort(id: string): Promise<JsonObject>;
  autoDreamSetEnabled(id: string, data: SetEnabledRequest): Promise<JsonObject>;
  autoDreamTrigger(id: string): Promise<JsonObject>;
  autoDreamStatus(): Promise<JsonObject>;
}

export interface BudgetResource {
  budgetStatus(): Promise<JsonObject>;
  updateBudget(data: JsonObject): Promise<JsonObject>;
  agentBudgetRanking(): Promise<JsonObject>;
  agentBudgetStatus(id: string): Promise<JsonObject>;
  updateAgentBudget(id: string, data: JsonObject): Promise<JsonObject>;
  providerBudgetList(): Promise<JsonObject>;
  updateProviderBudget(provider_id: string, data: JsonObject): Promise<JsonObject>;
  userBudgetRanking(query?: { limit?: number }): Promise<JsonObject>;
  userBudgetDetail(user_id: string): Promise<JsonObject>;
  updateUserBudget(user_id: string, data: unknown): Promise<JsonObject>;
  deleteUserBudget(user_id: string): Promise<unknown>;
  usageStats(query?: { start_date?: string | null; end_date?: string | null }): Promise<JsonObject>;
  usageByModel(query?: { start_date?: string | null; end_date?: string | null }): Promise<JsonObject>;
  usageByModelPerformance(query?: { start_date?: string | null; end_date?: string | null }): Promise<JsonObject>;
  usageDaily(query?: { start_date?: string | null; end_date?: string | null; days?: number | null }): Promise<JsonObject>;
  usageExport(query?: { start_date?: string | null; end_date?: string | null; format?: string | null }): Promise<string>;
  usageSummary(query?: { start_date?: string | null; end_date?: string | null }): Promise<JsonObject>;
}

export interface ChannelsResource {
  listChannels(): Promise<JsonObject>;
  listChannelRegistry(): Promise<Array<unknown>>;
  reloadChannels(): Promise<JsonObject>;
  deleteSidecarChannel(name: string): Promise<JsonObject>;
  configureSidecarChannel(name: string, data: ConfigureSidecarBody): Promise<JsonObject>;
  getChannelQr(name: string): Promise<JsonObject | undefined>;
}

export interface ExtensionsResource {
  listExtensions(): Promise<JsonObject>;
  installExtension(data: JsonObject): Promise<JsonObject>;
  uninstallExtension(data: JsonObject): Promise<JsonObject>;
  getExtension(name: string): Promise<JsonObject>;
}

export interface GoalsResource {
  listGoals(): Promise<JsonObject>;
  createGoal(data: JsonObject): Promise<JsonObject>;
  listGoalTemplates(): Promise<JsonObject>;
  getGoal(id: string): Promise<JsonObject>;
  updateGoalById(id: string, data: JsonObject): Promise<JsonObject>;
  deleteGoal(id: string): Promise<void>;
  getGoalChildren(id: string): Promise<JsonObject>;
  pauseGoalRun(id: string): Promise<JsonObject>;
  resumeGoalRun(id: string, data?: JsonObject | null): Promise<JsonObject>;
  getGoalRun(id: string): Promise<JsonObject>;
  startGoalRun(id: string, data?: JsonObject | null): Promise<JsonObject>;
  stopGoalRun(id: string): Promise<JsonObject>;
}

export interface GroupsResource {
  listGroups(): Promise<Array<GroupView>>;
  createGroup(data: GroupUpsert): Promise<GroupView>;
  getGroup(name: string): Promise<GroupView>;
  updateGroup(name: string, data: GroupUpsert): Promise<GroupView>;
  deleteGroup(name: string): Promise<void>;
  addGroupMember(name: string, user: string): Promise<GroupView>;
  removeGroupMember(name: string, user: string): Promise<GroupView>;
  userGroups(name: string): Promise<UserGroupsView>;
}

export interface HandsResource {
  listHands(): Promise<JsonObject>;
  listActiveHands(): Promise<JsonObject>;
  installHand(data: JsonObject): Promise<JsonObject>;
  deactivateHand(id: string): Promise<JsonObject>;
  handInstanceBrowser(id: string): Promise<JsonObject>;
  handSendMessage(id: string, data: MessageRequest): Promise<JsonObject>;
  pauseHand(id: string): Promise<JsonObject>;
  resumeHand(id: string): Promise<JsonObject>;
  handGetSession(id: string): Promise<JsonObject>;
  handStats(id: string): Promise<JsonObject>;
  handInstanceStatus(id: string): Promise<JsonObject>;
  installHandFromMarketplace(data: HandsHubInstallRequest): Promise<JsonObject>;
  reloadHands(): Promise<JsonObject>;
  getHand(hand_id: string): Promise<JsonObject>;
  uninstallHand(hand_id: string): Promise<JsonObject>;
  activateHand(hand_id: string, data: JsonObject): Promise<JsonObject>;
  checkHandDeps(hand_id: string): Promise<JsonObject>;
  installHandDeps(hand_id: string): Promise<JsonObject>;
  getHandManifest(hand_id: string): Promise<string>;
  updateHandManifest(hand_id: string, data: JsonObject): Promise<JsonObject>;
  setHandSecret(hand_id: string, data: JsonObject): Promise<JsonObject>;
  getHandSettings(hand_id: string): Promise<JsonObject>;
  updateHandSettings(hand_id: string, data: JsonObject): Promise<JsonObject>;
}

export interface InboxResource {
  inboxStatus(): Promise<JsonObject>;
}

export interface KnowledgeResource {
  listBases(): Promise<JsonObject>;
  createBase(data: CreateBaseRequest): Promise<JsonObject>;
  deleteBase(name: string): Promise<JsonObject>;
  setHolders(name: string, data: SetHoldersRequest): Promise<JsonObject>;
  listDocuments(name: string): Promise<JsonObject>;
  putDocument(name: string, filename: string, body: RawBody, contentType?: string): Promise<JsonObject>;
  deleteDocument(name: string, filename: string): Promise<JsonObject>;
}

export interface McpResource {
  listMcpCatalog(): Promise<JsonObject>;
  getMcpCatalogEntry(id: string): Promise<JsonObject>;
  mcpHealthHandler(): Promise<JsonObject>;
  reloadMcpHandler(): Promise<JsonObject>;
  listMcpServers(): Promise<JsonObject>;
  addMcpServer(data: JsonObject): Promise<JsonObject>;
  getMcpServer(name: string): Promise<JsonObject>;
  updateMcpServer(name: string, data: JsonObject): Promise<JsonObject>;
  deleteMcpServer(name: string): Promise<JsonObject>;
  authRevoke(name: string): Promise<JsonObject>;
  authStart(name: string): Promise<JsonObject>;
  authStatus(name: string): Promise<JsonObject>;
  reconnectMcpServerHandler(name: string): Promise<JsonObject>;
  patchMcpServerTaint(name: string, data: JsonObject): Promise<JsonObject>;
  listMcpTaintRules(): Promise<JsonArray>;
}

export interface MediaResource {
  generateImage(data: JsonObject): Promise<JsonObject>;
  generateMusic(data: JsonObject): Promise<JsonObject>;
  listMediaProviders(): Promise<JsonObject>;
  synthesizeSpeech(data: JsonObject): Promise<JsonObject>;
  transcribeAudio(body: RawBody, contentType?: string): Promise<JsonObject>;
  submitVideo(data: JsonObject): Promise<JsonObject>;
  pollVideoTask(task_id: string, query: { provider: string }): Promise<JsonObject>;
}

export interface MemoryResource {
  exportAgentMemory(id: string): Promise<JsonObject>;
  importAgentMemory(id: string, data: JsonObject): Promise<JsonObject>;
  getAgentKv(id: string): Promise<JsonObject>;
  getAgentKvKey(id: string, key: string): Promise<JsonObject>;
  setAgentKvKey(id: string, key: string, data: JsonObject): Promise<JsonObject>;
  deleteAgentKvKey(id: string, key: string): Promise<unknown>;
  memoryConfigGet(): Promise<JsonObject>;
  memoryConfigPatch(data: JsonObject): Promise<JsonObject>;
}

export interface ModelsResource {
  catalogStatus(): Promise<JsonObject>;
  catalogUpdate(): Promise<JsonObject>;
  listCredentialPools(): Promise<Array<unknown>>;
  listModelRouterProfiles(): Promise<JsonObject>;
  listAllModels(query?: { provider?: string; tier?: string; available?: boolean }): Promise<{ models: JsonObject[]; total: number; available: number }>;
  listAliases(): Promise<JsonObject>;
  createAlias(data: JsonObject): Promise<JsonObject>;
  deleteAlias(alias: string): Promise<unknown>;
  addCustomModel(data: JsonObject): Promise<JsonObject>;
  removeCustomModel(id: string): Promise<unknown>;
  getModelOverrides(id: string): Promise<JsonObject>;
  setModelOverrides(id: string, data: JsonObject): Promise<JsonObject>;
  deleteModelOverrides(id: string): Promise<void>;
  getModel(id: string): Promise<JsonObject>;
  listProviders(): Promise<{ providers: JsonObject[]; total: number }>;
  copilotOauthPoll(poll_id: string): Promise<JsonObject>;
  copilotOauthStart(): Promise<JsonObject>;
  detectOllama(): Promise<JsonObject>;
  getProvider(name: string): Promise<JsonObject>;
  setDefaultProvider(name: string, data?: JsonObject | null): Promise<JsonObject>;
  setProviderDiscovery(name: string, data: JsonObject): Promise<JsonObject>;
  enableProvider(name: string): Promise<JsonObject>;
  setProviderKey(name: string, data: JsonObject): Promise<JsonObject>;
  deleteProviderKey(name: string): Promise<unknown>;
  testProvider(name: string): Promise<JsonObject>;
  setProviderUrl(name: string, data: JsonObject): Promise<JsonObject>;
}

export interface NetworkResource {
  commsEvents(query?: { limit?: number }): Promise<JsonObject>;
  commsEventsStream(): AsyncGenerator<StreamEvent>;
  commsSend(data: JsonObject): Promise<JsonObject>;
  commsTask(data: JsonObject): Promise<JsonObject>;
  commsTopology(): Promise<JsonObject>;
  networkStatus(): Promise<JsonObject>;
  networkTrustedPeers(): Promise<JsonObject>;
  listPeers(query?: { offset?: number; limit?: number }): Promise<JsonObject>;
  getPeer(id: string): Promise<JsonObject>;
}

export interface PairingResource {
  pairingComplete(data: JsonObject): Promise<JsonObject>;
  pairingDevices(): Promise<{ devices: JsonObject[] }>;
  pairingRemoveDevice(id: string): Promise<unknown>;
  pairingNotify(data: JsonObject): Promise<JsonObject>;
  pairingRequest(): Promise<JsonObject>;
}

export interface PluginsResource {
  contextEngineChain(): Promise<JsonObject>;
  contextEngineConfig(): Promise<JsonObject>;
  contextEngineHealth(): Promise<unknown>;
  contextEngineMetrics(): Promise<JsonObject | undefined>;
  contextEnginePerAgentMetrics(): Promise<JsonObject>;
  contextEngineMetricsPrometheus(): Promise<string | undefined>;
  contextEngineMetricsSummary(): Promise<JsonObject | undefined>;
  contextEngineSandboxPolicy(): Promise<JsonObject | undefined>;
  contextEngineTraces(): Promise<JsonObject | undefined>;
  contextEngineTraceHistory(query?: { plugin?: string; hook?: string; limit?: number; failures_only?: boolean }): Promise<JsonObject>;
  getTraceById(trace_id: string): Promise<JsonObject>;
  listPlugins(query?: { enabled?: boolean; has_errors?: boolean }): Promise<JsonObject>;
  batchPluginOperation(data: JsonObject): Promise<JsonObject>;
  pluginDoctor(): Promise<JsonObject>;
  installPlugin(data: JsonObject): Promise<JsonObject>;
  installPluginWithDepsHandler(data: JsonObject): Promise<JsonObject>;
  prewarmPlugins(data: JsonObject): Promise<JsonObject>;
  listPluginRegistries(): Promise<JsonObject>;
  pluginRegistrySearch(query?: { q?: string; registry?: string }): Promise<JsonObject>;
  scaffoldPlugin(data: JsonObject): Promise<unknown>;
  uninstallPlugin(data: JsonObject): Promise<unknown>;
  getPlugin(name: string): Promise<JsonObject>;
  pluginAdvancedConfig(name: string): Promise<JsonObject>;
  benchmarkPluginHook(name: string, data: JsonObject): Promise<JsonObject>;
  disablePlugin(name: string): Promise<unknown>;
  enablePlugin(name: string): Promise<unknown>;
  pluginEnv(name: string): Promise<JsonObject>;
  exportPlugin(name: string): Promise<Uint8Array>;
  pluginHealth(name: string): Promise<JsonObject>;
  installPluginDeps(name: string): Promise<unknown>;
  lintPlugin(name: string): Promise<JsonObject>;
  prewarmPlugin(name: string): Promise<JsonObject>;
  reloadPlugin(name: string): Promise<JsonObject>;
  signPlugin(name: string): Promise<JsonObject>;
  getPluginState(name: string): Promise<JsonObject>;
  resetPluginState(name: string): Promise<void>;
  pluginStatus(name: string): Promise<JsonObject>;
  testPluginHook(name: string, data: JsonObject): Promise<unknown>;
  pluginUpdateCheck(name: string): Promise<JsonObject>;
  upgradePlugin(name: string, data: JsonObject): Promise<unknown>;
}

export interface ProactiveMemoryResource {
  memoryList(query?: { category?: string; level?: string; offset?: number; limit?: number }): Promise<JsonObject>;
  memoryAdd(data: JsonObject): Promise<JsonObject>;
  memoryListAgent(id: string, query?: { category?: string; level?: string; offset?: number; limit?: number }): Promise<JsonObject>;
  memoryResetAgent(id: string): Promise<void>;
  memoryConsolidate(id: string): Promise<JsonObject>;
  memoryCountAgent(id: string, query?: { level?: string }): Promise<JsonObject>;
  memoryDuplicates(id: string): Promise<JsonObject>;
  memoryExportAgent(id: string): Promise<JsonObject>;
  memoryImportAgent(id: string, data: JsonObject): Promise<JsonObject>;
  memoryClearLevel(id: string, level: string): Promise<void>;
  memoryQueryRelations(id: string, query?: { source?: string; relation?: string; target?: string; peer_id?: string }): Promise<JsonObject>;
  memoryStoreRelations(id: string, data: JsonObject): Promise<JsonObject>;
  memorySearchAgent(id: string, query: { q: string; level?: string; limit?: number }): Promise<JsonObject>;
  memoryStatsAgent(id: string): Promise<JsonObject>;
  memoryBulkDelete(data: JsonObject): Promise<JsonObject>;
  memoryCleanup(): Promise<JsonObject>;
  memoryDecay(): Promise<JsonObject>;
  memoryUpdate(memory_id: string, data: JsonObject): Promise<JsonObject>;
  memoryDelete(memory_id: string): Promise<void>;
  memoryHistory(memory_id: string): Promise<JsonObject>;
  memorySearch(query: { q: string; level?: string; limit?: number }): Promise<JsonObject>;
  memoryStats(): Promise<JsonObject>;
  memoryGetUser(user_id: string): Promise<JsonObject>;
}

export interface PromptsResource {
  listExperiments(agent_id: string): Promise<JsonObject>;
  createExperiment(agent_id: string, data: JsonObject): Promise<JsonObject>;
  listPromptVersions(agent_id: string): Promise<JsonObject>;
  createPromptVersion(agent_id: string, data: JsonObject): Promise<JsonObject>;
  getExperiment(id: string): Promise<JsonObject>;
  completeExperiment(id: string): Promise<JsonObject>;
  getExperimentMetrics(id: string): Promise<JsonObject>;
  pauseExperiment(id: string): Promise<JsonObject>;
  startExperiment(id: string): Promise<JsonObject>;
  listPromptsOverview(): Promise<JsonObject>;
  getPromptVersion(id: string): Promise<JsonObject>;
  deletePromptVersion(id: string): Promise<void>;
  activatePromptVersion(id: string, data: JsonObject): Promise<JsonObject>;
}

export interface SessionsResource {
  findSessionByLabel(id: string, label: string): Promise<JsonObject>;
  listSessions(query?: { limit?: number; offset?: number }): Promise<JsonObject>;
  sessionCleanup(): Promise<JsonObject>;
  searchSessions(query: { q: string; agent_id?: string; limit?: number; offset?: number }): Promise<JsonObject>;
  getSession(id: string): Promise<JsonObject>;
  deleteSession(id: string): Promise<JsonObject>;
  setSessionLabel(id: string, data: JsonObject): Promise<JsonObject>;
  patchSessionModel(id: string, data: JsonObject): Promise<JsonObject>;
  patchSessionReasoning(id: string, data: JsonObject): Promise<JsonObject>;
}

export interface SkillsResource {
  clawhubCnBrowse(query?: { sort?: string; limit?: number; cursor?: string }): Promise<JsonObject>;
  clawhubCnInstall(data: ClawHubInstallRequest): Promise<JsonObject>;
  clawhubCnSearch(query: { q: string; limit?: number }): Promise<JsonObject>;
  clawhubCnSkillDetail(slug: string): Promise<JsonObject>;
  clawhubCnSkillCode(slug: string): Promise<JsonObject>;
  clawhubBrowse(query?: { sort?: string; limit?: number; cursor?: string }): Promise<JsonObject>;
  clawhubInstall(data: JsonObject): Promise<JsonObject>;
  clawhubSearch(query: { q: string; limit?: number }): Promise<JsonObject>;
  clawhubSkillDetail(slug: string): Promise<JsonObject>;
  clawhubSkillCode(slug: string): Promise<JsonObject>;
  marketplaceSearch(query?: { q?: string }): Promise<JsonObject>;
  skillhubBrowse(query?: { sort?: string; limit?: number }): Promise<JsonObject>;
  skillhubInstall(data: ClawHubInstallRequest): Promise<JsonObject>;
  skillhubSearch(query: { q: string; limit?: number }): Promise<JsonObject>;
  skillhubSkillDetail(slug: string): Promise<JsonObject>;
  listSkills(query?: { category?: string; offset?: number; limit?: number }): Promise<JsonObject>;
  createSkill(data: JsonObject): Promise<JsonObject>;
  installSkill(data: JsonObject): Promise<JsonObject>;
  listPendingCandidates(query?: { agent?: string | null }): Promise<JsonObject>;
  showPendingCandidate(id: string): Promise<JsonObject>;
  approvePendingCandidate(id: string): Promise<JsonObject>;
  proposePendingToRegistry(id: string): Promise<JsonObject>;
  rejectPendingCandidate(id: string): Promise<JsonObject>;
  listSkillRegistry(): Promise<JsonObject>;
  reloadSkills(): Promise<JsonObject>;
  uninstallSkill(data: JsonObject): Promise<JsonObject>;
  getSkillDetail(name: string): Promise<JsonObject>;
  evolveDeleteSkill(name: string): Promise<JsonObject>;
  evolveWriteFile(name: string, data: JsonObject): Promise<JsonObject>;
  evolveRemoveFile(name: string, query: { path: string }): Promise<JsonObject>;
  evolvePatchSkill(name: string, data: JsonObject): Promise<JsonObject>;
  evolveRollbackSkill(name: string): Promise<JsonObject>;
  evolveUpdateSkill(name: string, data: JsonObject): Promise<JsonObject>;
  getSupportingFile(name: string, query: { path: string }): Promise<JsonObject>;
  listSkillHistory(name: string, query?: { limit?: number }): Promise<JsonObject>;
  restoreSkillVersion(name: string, version_id: number): Promise<JsonObject>;
  proposeSkillToRegistry(name: string): Promise<JsonObject>;
  listTools(): Promise<{ tools: JsonObject[]; total: number }>;
  getTool(name: string): Promise<JsonObject>;
}

export interface SystemResource {
  auditExport(query?: { format?: string; user?: string; action?: string; agent?: string; channel?: string; from?: string; to?: string; limit?: number }): Promise<string>;
  auditQuery(query?: { user?: string; action?: string; agent?: string; channel?: string; from?: string; to?: string; limit?: number }): Promise<JsonObject>;
  auditRecent(query?: { n?: number }): Promise<{ items: JsonObject[]; total: number; offset: number; limit: number; tip_hash: string }>;
  auditVerify(): Promise<JsonObject>;
  check(query: { user: string; action: string; channel?: string }): Promise<AuthzCheckResponse>;
  effectivePermissions(user_id: string): Promise<JsonObject>;
  whoami(): Promise<WhoamiView>;
  createBackup(): Promise<JsonObject>;
  listBackups(): Promise<{ backups: JsonObject[]; total: number }>;
  deleteBackup(filename: string): Promise<void>;
  listBindings(): Promise<{ bindings: JsonObject[] }>;
  addBinding(data: JsonObject): Promise<JsonObject>;
  removeBinding(index: number): Promise<void>;
  listCommands(): Promise<{ commands: JsonObject[] }>;
  getCommand(name: string): Promise<JsonObject>;
  getConfig(): Promise<JsonObject>;
  exportConfig(): Promise<string>;
  configReload(): Promise<JsonObject>;
  configSchema(): Promise<JsonObject>;
  configSet(data: JsonObject): Promise<JsonObject>;
  configStatus(): Promise<JsonObject>;
  dashboardSnapshot(): Promise<JsonObject>;
  health(): Promise<JsonObject>;
  healthDetail(): Promise<JsonObject>;
  quickInit(): Promise<JsonObject>;
  logsStream(query?: { level?: string; filter?: string }): AsyncGenerator<StreamEvent>;
  prometheusMetrics(): Promise<JsonObject>;
  runMigrate(data: MigrateRequest): Promise<JsonObject>;
  migrateDetect(): Promise<JsonObject>;
  migrateScan(data: MigrateScanRequest): Promise<JsonObject>;
  listProfiles(): Promise<Array<unknown>>;
  getProfile(name: string): Promise<JsonObject>;
  provisioningStatus(): Promise<JsonObject>;
  queueStatus(): Promise<JsonObject>;
  ready(): Promise<JsonObject>;
  updateRegistryContent(content_type: string, data: JsonObject): Promise<JsonObject>;
  createRegistryContent(content_type: string, data: JsonObject, query?: { allow_overwrite?: boolean }): Promise<JsonObject>;
  registrySchema(): Promise<JsonObject>;
  registrySchemaByType(content_type: string): Promise<JsonObject>;
  restoreBackup(data: JsonObject): Promise<JsonObject>;
  securityStatus(): Promise<JsonObject>;
  shutdown(): Promise<JsonObject>;
  status(): Promise<JsonObject>;
  listAgentTemplates(): Promise<{ templates: JsonObject[]; total: number }>;
  createAgentType(data: JsonObject): Promise<JsonObject>;
  getAgentTemplate(name: string): Promise<JsonObject>;
  updateAgentType(name: string, data: JsonObject): Promise<JsonObject>;
  deleteAgentType(name: string): Promise<JsonObject>;
  listTemplateHistory(name: string, query?: { limit?: number }): Promise<JsonObject>;
  restoreTemplateVersion(name: string, version_id: number): Promise<JsonObject>;
  promoteAgentType(name: string): Promise<JsonObject>;
  getAgentTypeRegistryDiff(name: string): Promise<JsonObject>;
  restoreAgentTypeFromRegistry(name: string): Promise<JsonObject>;
  getAgentTemplateToml(name: string): Promise<string>;
  putAgentTemplateToml(name: string, body: RawBody, contentType?: string): Promise<JsonObject>;
  postAgentTemplateToml(name: string, body: RawBody, contentType?: string): Promise<JsonObject>;
  version(): Promise<JsonObject>;
  apiVersions(): Promise<JsonObject>;
}

export interface TasksResource {
  taskQueueListRoot(query?: { status?: string; assigned_to?: string; limit?: number; offset?: number }): Promise<JsonObject>;
  taskQueuePostRoot(data: JsonObject): Promise<JsonObject>;
  taskQueueList(query?: { status?: string; limit?: number; offset?: number }): Promise<JsonObject>;
  taskQueueStatus(): Promise<JsonObject>;
  taskQueueGet(id: string): Promise<JsonObject>;
  taskQueueDelete(id: string): Promise<void>;
  taskQueuePatch(id: string, data: JsonObject): Promise<JsonObject>;
  taskQueueRetry(id: string): Promise<JsonObject>;
}

export interface TerminalResource {
  terminalHealth(): Promise<JsonObject>;
  listTerminalWindows(): Promise<JsonArray>;
  createTerminalWindow(data: CreateWindowRequest): Promise<JsonObject>;
  deleteTerminalWindow(window_id: string): Promise<unknown>;
  renameTerminalWindow(window_id: string, data: RenameWindowRequest): Promise<void>;
}

export interface ToolsResource {
  invokeTool(name: string, data: JsonObject, query?: { agent_id?: string }): Promise<JsonObject>;
}

export interface UsersResource {
  listUsers(): Promise<Array<UserView>>;
  createUser(data: UserUpsert): Promise<UserView>;
  importUsers(data: BulkImportRequest): Promise<BulkImportResult>;
  serveMyAvatar(): Promise<Uint8Array>;
  getUser(name: string): Promise<UserView>;
  updateUser(name: string, data: UserUpsert): Promise<UserView>;
  deleteUser(name: string): Promise<void>;
  serveUserAvatar(name: string): Promise<Uint8Array>;
  uploadUserAvatar(name: string, body: RawBody, contentType?: string): Promise<JsonObject>;
  deleteUserAvatar(name: string): Promise<JsonObject>;
  updateUserIdentity(name: string, data: UserIdentityUpdate): Promise<UserView>;
  getUserPolicy(name: string): Promise<JsonObject>;
  updateUserPolicy(name: string, data: JsonObject): Promise<JsonObject>;
  listUserProviderKeys(name: string): Promise<ProviderKeysResponse>;
  setUserProviderKey(name: string, provider: string, data: SetProviderKeyRequest): Promise<ProviderKeyMutationResponse>;
  deleteUserProviderKey(name: string, provider: string): Promise<ProviderKeyMutationResponse>;
  rotateUserKey(name: string): Promise<RotateKeyResponse>;
}

export interface VaultResource {
  vaultListKeys(): Promise<JsonObject>;
  vaultPutKey(key: string, data: VaultSetRequest): Promise<JsonObject>;
  vaultDeleteKey(key: string): Promise<JsonObject>;
}

export interface WebhooksResource {
  webhookAgent(data: JsonObject): Promise<JsonObject>;
  webhookWake(data: JsonObject): Promise<JsonObject>;
  listWebhooks(): Promise<JsonObject>;
  createWebhook(data: JsonObject): Promise<JsonObject>;
  listEventWebhooks(): Promise<JsonArray>;
  createEventWebhook(data: JsonObject): Promise<JsonObject>;
  updateEventWebhook(id: string, data: JsonObject): Promise<JsonObject>;
  deleteEventWebhook(id: string): Promise<void>;
  getWebhook(id: string): Promise<JsonObject>;
  updateWebhook(id: string, data: JsonObject): Promise<JsonObject>;
  deleteWebhook(id: string): Promise<void>;
  testWebhook(id: string): Promise<JsonObject>;
}

export interface WorkflowsResource {
  listCronJobs(query?: { agent_id?: string }): Promise<{ jobs: JsonObject[]; total: number }>;
  createCronJob(data: JsonObject): Promise<JsonObject>;
  getCronJob(id: string): Promise<JsonObject>;
  updateCronJob(id: string, data: JsonObject): Promise<JsonObject>;
  deleteCronJob(id: string): Promise<unknown>;
  toggleCronJob(id: string, data: JsonObject): Promise<JsonObject>;
  cronJobStatus(id: string): Promise<JsonObject>;
  listSchedules(): Promise<JsonObject>;
  createSchedule(data: JsonObject): Promise<JsonObject>;
  getSchedule(id: string): Promise<JsonObject>;
  updateSchedule(id: string, data: JsonObject): Promise<JsonObject>;
  deleteSchedule(id: string): Promise<unknown>;
  runSchedule(id: string): Promise<JsonObject>;
  listTriggers(query?: { agent_id?: string }): Promise<JsonObject>;
  createTrigger(data: JsonObject): Promise<JsonObject>;
  getTrigger(id: string): Promise<JsonObject>;
  deleteTrigger(id: string): Promise<unknown>;
  updateTrigger(id: string, data: JsonObject): Promise<JsonObject>;
  listWorkflowTemplates(query?: { q?: string; category?: string }): Promise<{ templates: JsonObject[] }>;
  getWorkflowTemplate(id: string): Promise<JsonObject>;
  instantiateTemplate(id: string, data: Record<string, unknown>): Promise<JsonObject>;
  listWorkflows(): Promise<{ items: JsonObject[]; total: number; offset: number; limit: number | null }>;
  createWorkflow(data: JsonObject): Promise<JsonObject>;
  listPendingOperatorWorkflowRuns(): Promise<JsonObject>;
  getWorkflowRun(run_id: string): Promise<JsonObject>;
  cancelWorkflowRun(run_id: string): Promise<JsonObject>;
  inspectWorkflowOperatorPause(run_id: string): Promise<JsonObject>;
  operatorActionWorkflowRun(run_id: string, data: unknown): Promise<JsonObject>;
  pauseWorkflowRun(run_id: string, data: unknown): Promise<JsonObject>;
  rerunWorkflowRun(run_id: string): Promise<JsonObject>;
  resumeWorkflowRun(run_id: string, data: unknown): Promise<JsonObject>;
  getWorkflow(id: string): Promise<JsonObject>;
  updateWorkflow(id: string, data: JsonObject): Promise<JsonObject>;
  deleteWorkflow(id: string): Promise<unknown>;
  dryRunWorkflow(id: string, data: JsonObject): Promise<JsonObject>;
  runWorkflow(id: string, data: JsonObject, query?: { wait?: boolean; timeout_ms?: number }): Promise<unknown>;
  listWorkflowRuns(id: string): Promise<Array<unknown>>;
  saveWorkflowAsTemplate(id: string): Promise<JsonObject>;
}
