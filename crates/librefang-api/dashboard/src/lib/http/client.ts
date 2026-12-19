// Typed HTTP client surface for the data layer.
//
// This file is the *only* entry point that `src/lib/queries/*` and
// `src/lib/mutations/*` should use to reach `src/api.ts`. Re-exports are
// explicit (no `export *`) so:
//   - the surface consumed by hooks is a documented, reviewable whitelist
//     rather than whatever `api.ts` happens to export today;
//   - removing or renaming a symbol in `api.ts` breaks here first, not in
//     every hook file;
//   - `ApiError` (thrown by `api.ts::parseError`) is re-exported alongside
//     the functions so hooks can narrow on `err instanceof ApiError`
//     without reaching into `../http/errors` directly.

export { ApiError } from "./errors";

// ---------------------------------------------------------------------------
// Query functions (read)
// ---------------------------------------------------------------------------
export type { TurnQueueEntry, TurnQueueLane } from "../../api";
export {
  // agents
  listAgents,
  getAgentDetail,
  // workspace identity file bytes (`GET /api/agents/{id}/files/{filename}`)
  getAgentFile,
  // workspace file browser (`GET /api/agents/{id}/workspace`, `.../workspace/{path}`)
  listAgentWorkspace,
  getAgentWorkspaceFile,
  getAgentManifest,
  getAgentChannels,
  getAgentStats,
  listAgentEvents,
  getAgentManifestHistory,
  listAgentSessions,
  getTurnQueue,
  discardQueuedTurn,
  setTurnQueuePaused,
  listAgentTemplates,
  getAgentType,
  getAgentTypeRegistryDiff,
  listPromptVersions,
  listPromptsOverview,
  listExperiments,
  getExperimentMetrics,
  // analytics / usage / budget
  getUsageSummary,
  listUsageByAgent,
  listUsageByModel,
  getUsageDaily,
  getUsageByModelPerformance,
  getBudgetStatus,
  getProviderBudgets,
  // the agent avatar image — authenticated, so it is fetched as a Blob and
  // turned into an object URL by the caller rather than given to an `<img src>` (#8339)
  fetchAuthenticatedImage,
  agentAvatarPath,
  // the same for the signed-in user's own avatar, on a literal path (#8339)
  currentUserAvatarPath,
  // channels & comms
  listChannels,
  getChannelQr,
  getCommsTopology,
  listCommsEvents,
  // config & registry
  getFullConfig,
  getConfigSchema,
  getConfigStatus,
  fetchRegistrySchema,
  getRawConfigToml,
  // chat command catalog
  listChatCommands,
  // goals
  listGoals,
  listGoalTemplates,
  getGoalRun,
  // hands
  listHands,
  listActiveHands,
  getHandDetail,
  getHandSettings,
  getHandStats,
  getHandSession,
  getHandInstanceStatus,
  getHandManifestToml,
  getMetricsText,
  // mcp
  listMcpServers,
  getMcpServer,
  listMcpCatalog,
  getMcpCatalogEntry,
  getMcpHealth,
  getMcpAuthStatus,
  listMcpTaintRules,
  // memory
  listMemories,
  searchMemories,
  getMemoryStats,
  getMemoryConfig,
  getAgentKvMemory,
  // models
  listModels,
  getModelOverrides,
  // model router (profile-based routing)
  listModelRouterProfiles,
  // providers
  listProviders,
  // credential pools (#4965)
  listCredentialPools,
  // network / peers / a2a
  getNetworkStatus,
  listPeers,
  listTrustedPeers,
  listA2AAgents,
  getA2ATaskStatus,
  // plugins
  listPlugins,
  listPluginRegistries,
  // context engine (all read-only)
  getContextEngineHealth,
  getContextEngineChain,
  getContextEngineMetrics,
  getContextEngineTraces,
  getContextEngineConfig,
  getContextEngineSandboxPolicy,
  // schedules & triggers
  listSchedules,
  listTriggers,
  getTrigger,
  // sessions
  listSessions,
  getSessionDetails,
  loadAgentSession,
  getAgentSessionContext,
  // skills (local + hubs)
  listSkills,
  getSkillDetail,
  getSupportingFile,
  // skill version history (#8021)
  getSkillHistory,
  // skill workshop pending review (#3328)
  listPendingCandidates,
  getPendingCandidate,
  clawhubBrowse,
  clawhubSearch,
  clawhubGetSkill,
  clawhubCnBrowse,
  clawhubCnSearch,
  clawhubCnGetSkill,
  skillhubBrowse,
  skillhubSearch,
  skillhubGetSkill,
  fanghubListSkills,
  listMediaProviders,
  pollVideo,
  // workflows
  listWorkflows,
  getWorkflow,
  listWorkflowRuns,
  getWorkflowRun,
  listWorkflowTemplates,
  // workflows — HITL operator-step (#4977)
  inspectOperatorPause,
  listPendingOperatorRuns,
  // terminal
  getTerminalHealth,
  listTerminalWindows,
  // auto-dream
  getAutoDreamStatus,
  // tools
  listTools,
  getAgentTools,
  // per-agent skill assignment — read (#4917)
  getAgentSkills,
  // per-agent MCP server assignment — read (#7713)
  getAgentMcpServers,
  getAgentTemplateToml,
  getTemplateHistory,
  // overview
  loadDashboardSnapshot,
  getVersionInfo,
  // runtime
  getStatus,
  getQueueStatus,
  getHealth,
  getHealthDetail,
  getSecurityStatus,
  listBackups,
  getTaskQueueStatus,
  listTaskQueue,
  listCronJobs,
  // audit
  listAuditRecent,
  verifyAuditChain,
  queryAudit,
  // users (RBAC M6)
  listUsers,
  getUser,
  // groups (#7745)
  listGroups,
  getGroup,
  getUserGroups,
  // per-user budget (M5) / policy (M3 #3205 — wired)
  getUserBudget,
  getUserPolicy,
  // effective permissions snapshot (RBAC follow-up — backs the simulator)
  getEffectivePermissions,
  // the calling credential's own name, emoji and role (#8339) — the role gates the agent editor's identity controls. `/api/auth/dashboard-check` cannot answer this: it is unauthenticated and never echoes the configured username.
  getWhoami,
  // credential vault — names and a set/not-set boolean only (#8164)
  listVaultKeys,
} from "../../api";

export type {
  // per-provider budget (#5650)
  ProviderBudgetRow,
  ProviderBudgetSnapshot,
  ProviderBudgetPayload,
  UserBudgetResponse,
  UserBudgetWindow,
  UserBudgetPayload,
  ListSessionsResult,
  SidecarSaveResult,
  ReloadConfigResult,
  // workflows
  WorkflowRunDetail,
  // workflows — HITL operator-step (#4977)
  OperatorPause,
  OperatorActionVerb,
  OperatorActionDescriptor,
  // workspace identity file bytes (`GET|PUT /api/agents/{id}/files/{filename}`)
  AgentIdentityFile,
  AgentIdentityFileWriteResult,
  // agent avatar upload (#8339)
  AgentAvatarUploadResult,
} from "../../api";

// ---------------------------------------------------------------------------
// Mutation functions (write)
// ---------------------------------------------------------------------------
export {
  // agents
  createAgentType,
  createAgentTypeFromToml,
  putAgentTemplateToml,
  deleteAgentType,
  promoteAgentType,
  restoreAgentTypeFromRegistry,
  restoreTemplateVersion,
  restoreAgentManifestVersion,
  spawnEphemeral,
  spawnAgent,
  cloneAgent,
  stopAgent,
  suspendAgent,
  resumeAgent,
  deleteAgent,
  clearAgentHistory,
  patchAgent,
  patchAgentConfig,
  patchHandAgentRuntimeConfig,
  clearHandAgentRuntimeConfig,
  resetAgentSession,
  updateAgentTools,
  // workspace identity file bytes (`PUT /api/agents/{id}/files/{filename}`)
  setAgentFile,
  // visual identity: emoji / colour, and the avatar image (#8339)
  updateAgentIdentity,
  uploadAgentAvatar,
  deleteAgentAvatar,
  // the user side of the same (#8339)
  updateUserIdentity,
  uploadUserAvatar,
  deleteUserAvatar,
  // per-agent skill assignment — write (#4917)
  setAgentSkills,
  // per-agent MCP server grant — write (#6565 follow-up)
  setAgentMcpServers,
  // per-agent channel allowlist — write (#7742)
  setAgentChannels,
  createAgentSession,
  switchAgentSession,
  deleteSession,
  setSessionLabel,
  setSessionModelOverride,
  setSessionReasoningOverride,
  deletePromptVersion,
  activatePromptVersion,
  createPromptVersion,
  createExperiment,
  startExperiment,
  pauseExperiment,
  completeExperiment,
  // approvals
  resolveApproval,
  // analytics
  updateBudget,
  updateProviderBudget,
  // channels & comms
  reloadChannels,
  saveSidecarConfig,
  removeSidecarConfig,
  sendCommsMessage,
  postCommsTask,
  // attachments
  uploadAgentFile,
  // chat — imperative (HTTP) send, fallback when WS unavailable
  sendAgentMessage,
  // registry — generic content creation (provider, hand, etc.)
  createRegistryContent,
  // media
  generateImage,
  synthesizeSpeech,
  submitVideo,
  generateMusic,
  // config
  setConfigValue,
  reloadConfig,
  // goals
  createGoal,
  updateGoal,
  deleteGoal,
  startGoalRun,
  stopGoalRun,
  pauseGoalRun,
  resumeGoalRun,
  // hands
  activateHand,
  deactivateHand,
  pauseHand,
  resumeHand,
  uninstallHand,
  installHandFromMarketplace,
  setHandSecret,
  updateHandSettings,
  updateHandManifestToml,
  sendHandMessage,
  // mcp
  addMcpServer,
  updateMcpServer,
  patchMcpServerTaint,
  deleteMcpServer,
  reconnectMcpServer,
  reloadMcp,
  startMcpAuth,
  revokeMcpAuth,
  // memory
  addMemoryFromText,
  updateMemory,
  deleteMemory,
  cleanupMemories,
  updateMemoryConfig,
  // models
  addCustomModel,
  removeCustomModel,
  updateModelOverrides,
  deleteModelOverrides,
  // providers
  testProvider,
  setProviderKey,
  deleteProviderKey,
  enableProvider,
  setProviderUrl,
  setProviderDiscovery,
  setDefaultProvider,
  // network / a2a
  discoverA2AAgent,
  sendA2ATask,
  // plugins
  installPlugin,
  uninstallPlugin,
  scaffoldPlugin,
  installPluginDeps,
  // schedules & triggers
  createSchedule,
  updateSchedule,
  deleteSchedule,
  runSchedule,
  createTrigger,
  updateTrigger,
  deleteTrigger,
  // cron jobs (per-agent scheduler entries)
  createCronJob,
  updateCronJob,
  deleteCronJob,
  toggleCronJob,
  // skills
  createSkill,
  reloadSkills,
  evolveUpdateSkill,
  evolvePatchSkill,
  evolveRollbackSkill,
  evolveDeleteSkill,
  evolveWriteFile,
  evolveRemoveFile,
  // skill version history (#8021)
  restoreSkillVersion,
  proposeSkillToRegistry,
  installSkill,
  uninstallSkill,
  // skill workshop pending review (#3328)
  approvePendingCandidate,
  rejectPendingCandidate,
  proposePendingToRegistry,
  clawhubInstall,
  clawhubCnInstall,
  skillhubInstall,
  // workflows
  runWorkflow,
  rerunWorkflowRun,
  dryRunWorkflow,
  deleteWorkflow,
  createWorkflow,
  updateWorkflow,
  instantiateTemplate,
  saveWorkflowAsTemplate,
  // workflows — HITL operator-step resolution (#4977)
  resolveOperatorStep,
  // terminal
  createTerminalWindow,
  renameTerminalWindow,
  deleteTerminalWindow,
  // auto-dream
  triggerAutoDream,
  abortAutoDream,
  setAutoDreamEnabled,
  // users (RBAC M6)
  createUser,
  updateUser,
  deleteUser,
  // groups (#7745)
  createGroup,
  updateGroup,
  deleteGroup,
  addGroupMember,
  removeGroupMember,
  importUsers,
  rotateUserKey,
  // per-user policy (M3 #3205)
  updateUserPolicy,
  // per-user budget (RBAC M5)
  updateUserBudget,
  deleteUserBudget,
  // credential vault (#8164)
  setVaultKey,
  deleteVaultKey,
} from "../../api";

// ---------------------------------------------------------------------------
// Type re-exports used by hooks and pages
// ---------------------------------------------------------------------------
export type {
  ModelProfile,
  ModelRouterProfiles,
  CostTier,
  A2AAgentItem,
  A2ATaskStatus,
  AutoDreamAbortOutcome,
  AutoDreamAgentStatus,
  AutoDreamProgress,
  AutoDreamStatus,
  AutoDreamStatusName,
  AutoDreamTriggerOutcome,
  AutoDreamTurn,
  ChatCommand,
  CronActionSpec,
  CronDeliverySpec,
  CronDeliveryTarget,
  CronDeliveryTargetType,
  CronJobItem,
  CronScheduleSpec,
  CreateCronJobPayload,
  UpdateCronJobPayload,
  HandDefinitionItem,
  HandInstanceItem,
  HandSessionMessage,
  HandSettingsResponse,
  HandStatsResponse,
  ProposeSkillResult,
  McpAuthStartResponse,
  McpAuthStatusResponse,
  MemoryItem,
  AgentKvPair,
  AgentKvResponse,
  ModelOverrides,
  MediaImageResult,
  MediaMusicResult,
  MediaProvider,
  MediaVideoStatus,
  MediaVideoSubmitResult,
  SpeechResult,
  TerminalHealth,
  TerminalWindow,
  // users / RBAC
  UserItem,
  UserUpsertPayload,
  // groups (#7745)
  GroupItem,
  GroupUpsertPayload,
  UserGroupsResult,
  UserRoleName,
  BulkImportRow,
  BulkImportResult,
  RotateUserKeyResponse,
  // audit / per-user budget / policy
  AuditQueryEntry,
  AuditQueryFilters,
  AuditQueryResponse,
  PermissionPolicy,
  PermissionPolicyUpdate,
  VaultKeyStatus,
  VaultKeySource,
  UserToolPolicy,
  UserToolCategories,
  UserMemoryAccess,
  ChannelToolPolicy,
  // effective permissions snapshot (RBAC follow-up)
  EffectivePermissions,
  EffectiveToolPolicy,
  EffectiveToolCategories,
  EffectiveMemoryAccess,
  EffectiveBudget,
  EffectiveChannelToolPolicy,
} from "../../api";
