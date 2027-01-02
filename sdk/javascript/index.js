/**
 * @librefang/sdk — AUTO-GENERATED from openapi.json.
 * Do not edit manually. Run: python3 scripts/codegen-sdks.py
 *
 * Usage:
 *   const { LibreFang } = require("@librefang/sdk");
 *   const client = new LibreFang("http://localhost:4545");
 *
 *   const agents = await client.agents.listAgents();
 *
 *   // Streaming:
 *   for await (const event of client.agents.sendMessageStream(agentId, { message: "Hello" })) {
 *     if (event.content) process.stdout.write(event.content);
 *   }
 */

"use strict";

class LibreFangError extends Error {
  constructor(message, status, body) {
    super(message);
    this.name = "LibreFangError";
    this.status = status;
    this.body = body;
  }
}

async function throwHttpError(res) {
  let text = "";
  const decoder = new TextDecoder();
  try {
    if (res.body && res.body[Symbol.asyncIterator]) {
      for await (const chunk of res.body) text += decoder.decode(chunk, { stream: true });
      text += decoder.decode();
    } else {
      text = await res.text();
    }
  } catch (cause) {
    text += decoder.decode();
    const error = new LibreFangError(`HTTP ${res.status}: ${text} (body read failed: ${cause})`, res.status, text);
    error.cause = cause;
    throw error;
  }
  throw new LibreFangError(`HTTP ${res.status}: ${text}`, res.status, text);
}

async function* sseLines(body) {
  const decoder = new TextDecoder();
  let pending = "";
  let endedWithCR = false;
  // Iteration cancels the response if the consumer stops or we see [DONE].
  for await (const chunk of body) {
    let text = decoder.decode(chunk, { stream: true });
    if (!text) continue;
    // A CR at the end of the previous chunk already terminated its line.
    if (endedWithCR && text.startsWith("\n")) text = text.slice(1);
    endedWithCR = text.endsWith("\r");
    const lines = text.split(/\r\n|\r|\n/);
    lines[0] = pending + lines[0];
    pending = lines.pop();
    for (const line of lines) yield line;
  }
  pending += decoder.decode();
  if (pending) yield pending;
  // Keep the SDK's existing behavior for a final event without a blank line.
  yield "";
}

class LibreFang {
  constructor(baseUrl, opts) {
    this.baseUrl = baseUrl.replace(/\/+$/, "");
    this._headers = Object.assign({ "Content-Type": "application/json" }, (opts && opts.headers) || {});
    this.a2a = new A2AResource(this);
    this.agents = new AgentsResource(this);
    this.approvals = new ApprovalsResource(this);
    this.auth = new AuthResource(this);
    this.auto_dream = new AutoDreamResource(this);
    this.budget = new BudgetResource(this);
    this.channels = new ChannelsResource(this);
    this.extensions = new ExtensionsResource(this);
    this.goals = new GoalsResource(this);
    this.groups = new GroupsResource(this);
    this.hands = new HandsResource(this);
    this.inbox = new InboxResource(this);
    this.knowledge = new KnowledgeResource(this);
    this.mcp = new McpResource(this);
    this.media = new MediaResource(this);
    this.memory = new MemoryResource(this);
    this.models = new ModelsResource(this);
    this.network = new NetworkResource(this);
    this.pairing = new PairingResource(this);
    this.plugins = new PluginsResource(this);
    this.proactive_memory = new ProactiveMemoryResource(this);
    this.prompts = new PromptsResource(this);
    this.sessions = new SessionsResource(this);
    this.skills = new SkillsResource(this);
    this.system = new SystemResource(this);
    this.tasks = new TasksResource(this);
    this.terminal = new TerminalResource(this);
    this.tools = new ToolsResource(this);
    this.users = new UsersResource(this);
    this.vault = new VaultResource(this);
    this.webhooks = new WebhooksResource(this);
    this.workflows = new WorkflowsResource(this);
  }

  _withQuery(path, query) {
    if (!query) return path;
    const params = new URLSearchParams();
    for (const [k, v] of Object.entries(query)) {
      if (v === undefined || v === null) continue;
      params.append(k, String(v));
    }
    const q = params.toString();
    if (!q) return path;
    return path + (path.includes("?") ? "&" : "?") + q;
  }

  // `contentType` sends `body` as-is (Buffer / Uint8Array / Blob) instead of JSON.
  async _fetch(method, path, body, query, contentType) {
    const url = this.baseUrl + this._withQuery(path, query);
    const headers = contentType
      ? Object.assign({}, this._headers, { "Content-Type": contentType })
      : this._headers;
    const opts = { method, headers };
    if (body !== undefined && body !== null) opts.body = contentType ? body : JSON.stringify(body);
    const res = await fetch(url, opts);
    if (!res.ok) await throwHttpError(res);
    return res;
  }

  async _download(path) {
    const res = await this._fetch("GET", path);
    return new Uint8Array(await res.arrayBuffer());
  }

  async _request(method, path, body, query, contentType) {
    const res = await this._fetch(method, path, body, query, contentType);
    if (res.status === 204) return undefined;
    const text = await res.text();
    const ct = res.headers.get("content-type") || "";
    return ct.includes("application/json") ? JSON.parse(text) : text;
  }

  async *_stream(method, path, body, query) {
    const url = this.baseUrl + this._withQuery(path, query);
    const headers = Object.assign({}, this._headers, { Accept: "text/event-stream" });
    const opts = { method, headers };
    if (body !== undefined && body !== null) opts.body = JSON.stringify(body);
    const res = await fetch(url, opts);
    if (!res.ok) await throwHttpError(res);
    const fields = [];
    for await (const line of sseLines(res.body)) {
      if (line === "data" || line.startsWith("data:")) {
        // SSE removes at most one space after the colon.
        fields.push(line.slice(line.startsWith("data: ") ? 6 : 5));
      } else if (line === "" && fields.length) {
        const data = fields.join("\n");
        fields.length = 0;
        if (data === "[DONE]") return;
        let event;
        try { event = JSON.parse(data); } catch { event = { raw: data }; }
        yield event;
      }
    }
  }
}

// ── A2A Resource

class A2AResource {
  constructor(client) { this._c = client; }

  async a2aListExternalAgents() {
    return this._c._request("GET", "/api/a2a/agents");
  }

  async a2aGetExternalAgent(id) {
    return this._c._request("GET", `/api/a2a/agents/${encodeURIComponent(String(id))}`);
  }

  async a2aApproveExternal(id) {
    return this._c._request("POST", `/api/a2a/agents/${encodeURIComponent(String(id))}/approve`);
  }

  async a2aDiscoverExternal(data) {
    return this._c._request("POST", "/api/a2a/discover", data, undefined);
  }

  async a2aSendExternal(data) {
    return this._c._request("POST", "/api/a2a/send", data, undefined);
  }

  async a2aExternalTaskStatus(id, query) {
    return this._c._request("GET", `/api/a2a/tasks/${encodeURIComponent(String(id))}/status`, undefined, query);
  }
}

// ── Agents Resource

class AgentsResource {
  constructor(client) { this._c = client; }

  async listAgents(query) {
    return this._c._request("GET", "/api/agents", undefined, query);
  }

  async spawnAgent(data) {
    return this._c._request("POST", "/api/agents", data, undefined);
  }

  async bulkCreateAgents(data) {
    return this._c._request("POST", "/api/agents/bulk", data, undefined);
  }

  async bulkDeleteAgents(data) {
    return this._c._request("DELETE", "/api/agents/bulk", data, undefined);
  }

  async bulkStartAgents(data) {
    return this._c._request("POST", "/api/agents/bulk/start", data, undefined);
  }

  async bulkStopAgents(data) {
    return this._c._request("POST", "/api/agents/bulk/stop", data, undefined);
  }

  async listAgentIdentities() {
    return this._c._request("GET", "/api/agents/identities");
  }

  async resetAgentIdentity(name, query) {
    return this._c._request("POST", `/api/agents/identities/${encodeURIComponent(String(name))}/reset`, undefined, query);
  }

  async spawnEphemeralAgent(data) {
    return this._c._request("POST", "/api/agents/spawn-ephemeral", data, undefined);
  }

  async getAgent(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}`);
  }

  async killAgent(id, query) {
    return this._c._request("DELETE", `/api/agents/${encodeURIComponent(String(id))}`, undefined, query);
  }

  async patchAgent(id, data) {
    return this._c._request("PATCH", `/api/agents/${encodeURIComponent(String(id))}`, data, undefined);
  }

  async serveAgentAvatar(id) {
    return this._c._download(`/api/agents/${encodeURIComponent(String(id))}/avatar`);
  }

  async uploadAgentAvatar(id, body, contentType) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/avatar`, body, undefined, contentType || "application/octet-stream");
  }

  async deleteAgentAvatar(id) {
    return this._c._request("DELETE", `/api/agents/${encodeURIComponent(String(id))}/avatar`);
  }

  async getAgentChannels(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/channels`);
  }

  async setAgentChannels(id, data) {
    return this._c._request("PUT", `/api/agents/${encodeURIComponent(String(id))}/channels`, data, undefined);
  }

  async cloneAgent(id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/clone`, data, undefined);
  }

  async patchAgentConfig(id, data) {
    return this._c._request("PATCH", `/api/agents/${encodeURIComponent(String(id))}/config`, data, undefined);
  }

  async getAgentDeliveries(id, query) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/deliveries`, undefined, query);
  }

  async listAgentEphemeralRuns(id, query) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/ephemeral-runs`, undefined, query);
  }

  async listAgentEvents(id, query) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/events`, undefined, query);
  }

  async listAgentFiles(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/files`);
  }

  async getAgentFile(id, filename) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/files/${encodeURIComponent(String(filename))}`);
  }

  async setAgentFile(id, filename, data) {
    return this._c._request("PUT", `/api/agents/${encodeURIComponent(String(id))}/files/${encodeURIComponent(String(filename))}`, data, undefined);
  }

  async deleteAgentFile(id, filename) {
    return this._c._request("DELETE", `/api/agents/${encodeURIComponent(String(id))}/files/${encodeURIComponent(String(filename))}`);
  }

  async deleteHandAgentRuntimeConfig(id) {
    return this._c._request("DELETE", `/api/agents/${encodeURIComponent(String(id))}/hand-runtime-config`);
  }

  async patchHandAgentRuntimeConfig(id, data) {
    return this._c._request("PATCH", `/api/agents/${encodeURIComponent(String(id))}/hand-runtime-config`, data, undefined);
  }

  async clearAgentHistory(id) {
    return this._c._request("DELETE", `/api/agents/${encodeURIComponent(String(id))}/history`);
  }

  async updateAgentIdentity(id, data) {
    return this._c._request("PATCH", `/api/agents/${encodeURIComponent(String(id))}/identity`, data, undefined);
  }

  async injectMessage(id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/inject`, data, undefined);
  }

  async agentLogs(id, query) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/logs`, undefined, query);
  }

  async getAgentManifestToml(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/manifest`);
  }

  async listAgentManifestHistory(id, query) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/manifest-history`, undefined, query);
  }

  async restoreAgentManifestVersion(id, version_id) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/manifest-history/${encodeURIComponent(String(version_id))}/restore`);
  }

  async getAgentMcpServers(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/mcp_servers`);
  }

  async setAgentMcpServers(id, data) {
    return this._c._request("PUT", `/api/agents/${encodeURIComponent(String(id))}/mcp_servers`, data, undefined);
  }

  async sendMessage(id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/message`, data, undefined);
  }

  async *sendMessageStream(id, data) {
    yield* this._c._stream("POST", `/api/agents/${encodeURIComponent(String(id))}/message/stream`, data, undefined);
  }

  async agentMetrics(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/metrics`);
  }

  async setAgentMode(id, data) {
    return this._c._request("PUT", `/api/agents/${encodeURIComponent(String(id))}/mode`, data, undefined);
  }

  async setModel(id, data) {
    return this._c._request("PUT", `/api/agents/${encodeURIComponent(String(id))}/model`, data, undefined);
  }

  async getAgentModelRouting(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/model_routing`);
  }

  async setAgentModelRouting(id, data) {
    return this._c._request("PUT", `/api/agents/${encodeURIComponent(String(id))}/model_routing`, data, undefined);
  }

  async pushMessage(id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/push`, data, undefined);
  }

  async getAgentQueue(id, query) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/queue`, undefined, query);
  }

  async pauseAgentQueue(id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/queue/pause`, data, undefined);
  }

  async resumeAgentQueue(id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/queue/resume`, data, undefined);
  }

  async discardAgentTurn(id, admission_id) {
    return this._c._request("DELETE", `/api/agents/${encodeURIComponent(String(id))}/queue/${encodeURIComponent(String(admission_id))}`);
  }

  async reloadAgentManifest(id) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/reload`);
  }

  async resumeAgent(id) {
    return this._c._request("PUT", `/api/agents/${encodeURIComponent(String(id))}/resume`);
  }

  async listAgentRuntime(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/runtime`);
  }

  async saveAgentAsAgentType(id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/save-as-agent-type`, data, undefined);
  }

  async getAgentSession(id, query) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/session`, undefined, query);
  }

  async compactSession(id) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/session/compact`);
  }

  async getAgentSessionContext(id, query) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/session/context`, undefined, query);
  }

  async rebootSession(id) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/session/reboot`);
  }

  async resetSession(id) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/session/reset`);
  }

  async listAgentSessions(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/sessions`);
  }

  async createAgentSession(id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/sessions`, data, undefined);
  }

  async importSession(id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/sessions/import`, data, undefined);
  }

  async exportSession(id, session_id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/sessions/${encodeURIComponent(String(session_id))}/export`);
  }

  async stopSession(id, session_id) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/sessions/${encodeURIComponent(String(session_id))}/stop`);
  }

  async *attachSessionStream(id, session_id) {
    yield* this._c._stream("GET", `/api/agents/${encodeURIComponent(String(id))}/sessions/${encodeURIComponent(String(session_id))}/stream`);
  }

  async switchAgentSession(id, session_id) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/sessions/${encodeURIComponent(String(session_id))}/switch`);
  }

  async exportSessionTrajectory(id, session_id, query) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/sessions/${encodeURIComponent(String(session_id))}/trajectory`, undefined, query);
  }

  async getAgentSkills(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/skills`);
  }

  async setAgentSkills(id, data) {
    return this._c._request("PUT", `/api/agents/${encodeURIComponent(String(id))}/skills`, data, undefined);
  }

  async getAgentStats(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/stats`);
  }

  async stopAgent(id) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/stop`);
  }

  async suspendAgent(id) {
    return this._c._request("PUT", `/api/agents/${encodeURIComponent(String(id))}/suspend`);
  }

  async getAgentTools(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/tools`);
  }

  async setAgentTools(id, data) {
    return this._c._request("PUT", `/api/agents/${encodeURIComponent(String(id))}/tools`, data, undefined);
  }

  async getAgentTraces(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/traces`);
  }

  async uploadFile(id, body, contentType) {
    const mime = typeof contentType === "string" ? contentType.split(";", 1)[0].trim().toLowerCase() : "";
    if (!mime || mime === "application/octet-stream") {
      throw new TypeError("Set contentType to the file MIME type, e.g. image/png");
    }
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/upload`, body, undefined, contentType);
  }

  async listWorkspaceFiles(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/workspace`);
  }

  async readWorkspaceFile(id, path) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/workspace/${encodeURIComponent(String(path))}`);
  }

  async serveUpload(file_id) {
    return this._c._download(`/api/uploads/${encodeURIComponent(String(file_id))}`);
  }
}

// ── Approvals Resource

class ApprovalsResource {
  constructor(client) { this._c = client; }

  async listApprovals(query) {
    return this._c._request("GET", "/api/approvals", undefined, query);
  }

  async createApproval(data) {
    return this._c._request("POST", "/api/approvals", data, undefined);
  }

  async auditLog(query) {
    return this._c._request("GET", "/api/approvals/audit", undefined, query);
  }

  async batchResolve(data) {
    return this._c._request("POST", "/api/approvals/batch", data, undefined);
  }

  async approvalCount() {
    return this._c._request("GET", "/api/approvals/count");
  }

  async listApprovalsForSession(session_id) {
    return this._c._request("GET", `/api/approvals/session/${encodeURIComponent(String(session_id))}`);
  }

  async approveAllForSession(session_id, data) {
    return this._c._request("POST", `/api/approvals/session/${encodeURIComponent(String(session_id))}/approve_all`, data, undefined);
  }

  async rejectAllForSession(session_id) {
    return this._c._request("POST", `/api/approvals/session/${encodeURIComponent(String(session_id))}/reject_all`);
  }

  async totpConfirm(data) {
    return this._c._request("POST", "/api/approvals/totp/confirm", data, undefined);
  }

  async totpRevoke(data) {
    return this._c._request("POST", "/api/approvals/totp/revoke", data, undefined);
  }

  async totpSetup(data) {
    return this._c._request("POST", "/api/approvals/totp/setup", data, undefined);
  }

  async totpStatus() {
    return this._c._request("GET", "/api/approvals/totp/status");
  }

  async getApproval(id) {
    return this._c._request("GET", `/api/approvals/${encodeURIComponent(String(id))}`);
  }

  async approveRequest(id, data) {
    return this._c._request("POST", `/api/approvals/${encodeURIComponent(String(id))}/approve`, data, undefined);
  }

  async modifyRequest(id, data) {
    return this._c._request("POST", `/api/approvals/${encodeURIComponent(String(id))}/modify`, data, undefined);
  }

  async rejectRequest(id) {
    return this._c._request("POST", `/api/approvals/${encodeURIComponent(String(id))}/reject`);
  }
}

// ── Auth Resource

class AuthResource {
  constructor(client) { this._c = client; }

  async authCallback(query) {
    return this._c._request("GET", "/api/auth/callback", undefined, query);
  }

  async authCallbackPost(data) {
    return this._c._request("POST", "/api/auth/callback", data, undefined);
  }

  async changePassword(data) {
    return this._c._request("POST", "/api/auth/change-password", data, undefined);
  }

  async dashboardAuthCheck() {
    return this._c._request("GET", "/api/auth/dashboard-check");
  }

  async dashboardLogin(data) {
    return this._c._request("POST", "/api/auth/dashboard-login", data, undefined);
  }

  async authIntrospect(data) {
    return this._c._request("POST", "/api/auth/introspect", data, undefined);
  }

  async authLogin() {
    return this._c._request("GET", "/api/auth/login");
  }

  async authLoginProvider(provider) {
    return this._c._request("GET", `/api/auth/login/${encodeURIComponent(String(provider))}`);
  }

  async dashboardLogout() {
    return this._c._request("POST", "/api/auth/logout");
  }

  async authenticationOptions(data) {
    return this._c._request("POST", "/api/auth/passkey/authentication-options", data, undefined);
  }

  async authenticationVerify(data) {
    return this._c._request("POST", "/api/auth/passkey/authentication-verify", data, undefined);
  }

  async listCredentials() {
    return this._c._request("GET", "/api/auth/passkey/credentials");
  }

  async revokeCredential(id) {
    return this._c._request("DELETE", `/api/auth/passkey/credentials/${encodeURIComponent(String(id))}`);
  }

  async registrationOptions(data) {
    return this._c._request("POST", "/api/auth/passkey/registration-options", data, undefined);
  }

  async registrationVerify(data) {
    return this._c._request("POST", "/api/auth/passkey/registration-verify", data, undefined);
  }

  async authProviders() {
    return this._c._request("GET", "/api/auth/providers");
  }

  async authRefresh(data) {
    return this._c._request("POST", "/api/auth/refresh", data, undefined);
  }

  async authUserinfo() {
    return this._c._request("GET", "/api/auth/userinfo");
  }
}

// ── AutoDream Resource

class AutoDreamResource {
  constructor(client) { this._c = client; }

  async autoDreamAbort(id) {
    return this._c._request("POST", `/api/auto-dream/agents/${encodeURIComponent(String(id))}/abort`);
  }

  async autoDreamSetEnabled(id, data) {
    return this._c._request("PUT", `/api/auto-dream/agents/${encodeURIComponent(String(id))}/enabled`, data, undefined);
  }

  async autoDreamTrigger(id) {
    return this._c._request("POST", `/api/auto-dream/agents/${encodeURIComponent(String(id))}/trigger`);
  }

  async autoDreamStatus() {
    return this._c._request("GET", "/api/auto-dream/status");
  }
}

// ── Budget Resource

class BudgetResource {
  constructor(client) { this._c = client; }

  async budgetStatus() {
    return this._c._request("GET", "/api/budget");
  }

  async updateBudget(data) {
    return this._c._request("PUT", "/api/budget", data, undefined);
  }

  async agentBudgetRanking() {
    return this._c._request("GET", "/api/budget/agents");
  }

  async agentBudgetStatus(id) {
    return this._c._request("GET", `/api/budget/agents/${encodeURIComponent(String(id))}`);
  }

  async updateAgentBudget(id, data) {
    return this._c._request("PUT", `/api/budget/agents/${encodeURIComponent(String(id))}`, data, undefined);
  }

  async providerBudgetList() {
    return this._c._request("GET", "/api/budget/providers");
  }

  async updateProviderBudget(provider_id, data) {
    return this._c._request("PUT", `/api/budget/providers/${encodeURIComponent(String(provider_id))}`, data, undefined);
  }

  async userBudgetRanking(query) {
    return this._c._request("GET", "/api/budget/users", undefined, query);
  }

  async userBudgetDetail(user_id) {
    return this._c._request("GET", `/api/budget/users/${encodeURIComponent(String(user_id))}`);
  }

  async updateUserBudget(user_id, data) {
    return this._c._request("PUT", `/api/budget/users/${encodeURIComponent(String(user_id))}`, data, undefined);
  }

  async deleteUserBudget(user_id) {
    return this._c._request("DELETE", `/api/budget/users/${encodeURIComponent(String(user_id))}`);
  }

  async usageStats(query) {
    return this._c._request("GET", "/api/usage", undefined, query);
  }

  async usageByModel(query) {
    return this._c._request("GET", "/api/usage/by-model", undefined, query);
  }

  async usageByModelPerformance(query) {
    return this._c._request("GET", "/api/usage/by-model/performance", undefined, query);
  }

  async usageDaily(query) {
    return this._c._request("GET", "/api/usage/daily", undefined, query);
  }

  async usageExport(query) {
    return this._c._request("GET", "/api/usage/export", undefined, query);
  }

  async usageSummary(query) {
    return this._c._request("GET", "/api/usage/summary", undefined, query);
  }
}

// ── Channels Resource

class ChannelsResource {
  constructor(client) { this._c = client; }

  async listChannels() {
    return this._c._request("GET", "/api/channels");
  }

  async listChannelRegistry() {
    return this._c._request("GET", "/api/channels/registry");
  }

  async reloadChannels() {
    return this._c._request("POST", "/api/channels/reload");
  }

  async deleteSidecarChannel(name) {
    return this._c._request("DELETE", `/api/channels/sidecar/${encodeURIComponent(String(name))}`);
  }

  async configureSidecarChannel(name, data) {
    return this._c._request("POST", `/api/channels/sidecar/${encodeURIComponent(String(name))}/configure`, data, undefined);
  }

  async getChannelQr(name) {
    return this._c._request("GET", `/api/channels/${encodeURIComponent(String(name))}/qr`);
  }
}

// ── Extensions Resource

class ExtensionsResource {
  constructor(client) { this._c = client; }

  async listExtensions() {
    return this._c._request("GET", "/api/extensions");
  }

  async installExtension(data) {
    return this._c._request("POST", "/api/extensions/install", data, undefined);
  }

  async uninstallExtension(data) {
    return this._c._request("POST", "/api/extensions/uninstall", data, undefined);
  }

  async getExtension(name) {
    return this._c._request("GET", `/api/extensions/${encodeURIComponent(String(name))}`);
  }
}

// ── Goals Resource

class GoalsResource {
  constructor(client) { this._c = client; }

  async listGoals() {
    return this._c._request("GET", "/api/goals");
  }

  async createGoal(data) {
    return this._c._request("POST", "/api/goals", data, undefined);
  }

  async listGoalTemplates() {
    return this._c._request("GET", "/api/goals/templates");
  }

  async getGoal(id) {
    return this._c._request("GET", `/api/goals/${encodeURIComponent(String(id))}`);
  }

  async updateGoalById(id, data) {
    return this._c._request("PUT", `/api/goals/${encodeURIComponent(String(id))}`, data, undefined);
  }

  async deleteGoal(id) {
    return this._c._request("DELETE", `/api/goals/${encodeURIComponent(String(id))}`);
  }

  async getGoalChildren(id) {
    return this._c._request("GET", `/api/goals/${encodeURIComponent(String(id))}/children`);
  }

  async pauseGoalRun(id) {
    return this._c._request("POST", `/api/goals/${encodeURIComponent(String(id))}/pause`);
  }

  async resumeGoalRun(id, data) {
    return this._c._request("POST", `/api/goals/${encodeURIComponent(String(id))}/resume`, data, undefined);
  }

  async getGoalRun(id) {
    return this._c._request("GET", `/api/goals/${encodeURIComponent(String(id))}/run`);
  }

  async startGoalRun(id, data) {
    return this._c._request("POST", `/api/goals/${encodeURIComponent(String(id))}/start`, data, undefined);
  }

  async stopGoalRun(id) {
    return this._c._request("POST", `/api/goals/${encodeURIComponent(String(id))}/stop`);
  }
}

// ── Groups Resource

class GroupsResource {
  constructor(client) { this._c = client; }

  async listGroups() {
    return this._c._request("GET", "/api/groups");
  }

  async createGroup(data) {
    return this._c._request("POST", "/api/groups", data, undefined);
  }

  async getGroup(name) {
    return this._c._request("GET", `/api/groups/${encodeURIComponent(String(name))}`);
  }

  async updateGroup(name, data) {
    return this._c._request("PUT", `/api/groups/${encodeURIComponent(String(name))}`, data, undefined);
  }

  async deleteGroup(name) {
    return this._c._request("DELETE", `/api/groups/${encodeURIComponent(String(name))}`);
  }

  async addGroupMember(name, user) {
    return this._c._request("PUT", `/api/groups/${encodeURIComponent(String(name))}/members/${encodeURIComponent(String(user))}`);
  }

  async removeGroupMember(name, user) {
    return this._c._request("DELETE", `/api/groups/${encodeURIComponent(String(name))}/members/${encodeURIComponent(String(user))}`);
  }

  async userGroups(name) {
    return this._c._request("GET", `/api/users/${encodeURIComponent(String(name))}/groups`);
  }
}

// ── Hands Resource

class HandsResource {
  constructor(client) { this._c = client; }

  async listHands() {
    return this._c._request("GET", "/api/hands");
  }

  async listActiveHands() {
    return this._c._request("GET", "/api/hands/active");
  }

  async installHand(data) {
    return this._c._request("POST", "/api/hands/install", data, undefined);
  }

  async deactivateHand(id) {
    return this._c._request("DELETE", `/api/hands/instances/${encodeURIComponent(String(id))}`);
  }

  async handInstanceBrowser(id) {
    return this._c._request("GET", `/api/hands/instances/${encodeURIComponent(String(id))}/browser`);
  }

  async handSendMessage(id, data) {
    return this._c._request("POST", `/api/hands/instances/${encodeURIComponent(String(id))}/message`, data, undefined);
  }

  async pauseHand(id) {
    return this._c._request("POST", `/api/hands/instances/${encodeURIComponent(String(id))}/pause`);
  }

  async resumeHand(id) {
    return this._c._request("POST", `/api/hands/instances/${encodeURIComponent(String(id))}/resume`);
  }

  async handGetSession(id) {
    return this._c._request("GET", `/api/hands/instances/${encodeURIComponent(String(id))}/session`);
  }

  async handStats(id) {
    return this._c._request("GET", `/api/hands/instances/${encodeURIComponent(String(id))}/stats`);
  }

  async handInstanceStatus(id) {
    return this._c._request("GET", `/api/hands/instances/${encodeURIComponent(String(id))}/status`);
  }

  async installHandFromMarketplace(data) {
    return this._c._request("POST", "/api/hands/marketplace/install", data, undefined);
  }

  async reloadHands() {
    return this._c._request("POST", "/api/hands/reload");
  }

  async getHand(hand_id) {
    return this._c._request("GET", `/api/hands/${encodeURIComponent(String(hand_id))}`);
  }

  async uninstallHand(hand_id) {
    return this._c._request("DELETE", `/api/hands/${encodeURIComponent(String(hand_id))}`);
  }

  async activateHand(hand_id, data) {
    return this._c._request("POST", `/api/hands/${encodeURIComponent(String(hand_id))}/activate`, data, undefined);
  }

  async checkHandDeps(hand_id) {
    return this._c._request("POST", `/api/hands/${encodeURIComponent(String(hand_id))}/check-deps`);
  }

  async installHandDeps(hand_id) {
    return this._c._request("POST", `/api/hands/${encodeURIComponent(String(hand_id))}/install-deps`);
  }

  async getHandManifest(hand_id) {
    return this._c._request("GET", `/api/hands/${encodeURIComponent(String(hand_id))}/manifest`);
  }

  async updateHandManifest(hand_id, data) {
    return this._c._request("PUT", `/api/hands/${encodeURIComponent(String(hand_id))}/manifest`, data, undefined);
  }

  async setHandSecret(hand_id, data) {
    return this._c._request("POST", `/api/hands/${encodeURIComponent(String(hand_id))}/secret`, data, undefined);
  }

  async getHandSettings(hand_id) {
    return this._c._request("GET", `/api/hands/${encodeURIComponent(String(hand_id))}/settings`);
  }

  async updateHandSettings(hand_id, data) {
    return this._c._request("PUT", `/api/hands/${encodeURIComponent(String(hand_id))}/settings`, data, undefined);
  }
}

// ── Inbox Resource

class InboxResource {
  constructor(client) { this._c = client; }

  async inboxStatus() {
    return this._c._request("GET", "/api/inbox/status");
  }
}

// ── Knowledge Resource

class KnowledgeResource {
  constructor(client) { this._c = client; }

  async listBases() {
    return this._c._request("GET", "/api/knowledge");
  }

  async createBase(data) {
    return this._c._request("POST", "/api/knowledge", data, undefined);
  }

  async deleteBase(name) {
    return this._c._request("DELETE", `/api/knowledge/${encodeURIComponent(String(name))}`);
  }

  async setHolders(name, data) {
    return this._c._request("PUT", `/api/knowledge/${encodeURIComponent(String(name))}/agents`, data, undefined);
  }

  async listDocuments(name) {
    return this._c._request("GET", `/api/knowledge/${encodeURIComponent(String(name))}/documents`);
  }

  async putDocument(name, filename, body, contentType) {
    return this._c._request("PUT", `/api/knowledge/${encodeURIComponent(String(name))}/documents/${encodeURIComponent(String(filename))}`, body, undefined, contentType || "application/octet-stream");
  }

  async deleteDocument(name, filename) {
    return this._c._request("DELETE", `/api/knowledge/${encodeURIComponent(String(name))}/documents/${encodeURIComponent(String(filename))}`);
  }
}

// ── Mcp Resource

class McpResource {
  constructor(client) { this._c = client; }

  async listMcpCatalog() {
    return this._c._request("GET", "/api/mcp/catalog");
  }

  async getMcpCatalogEntry(id) {
    return this._c._request("GET", `/api/mcp/catalog/${encodeURIComponent(String(id))}`);
  }

  async mcpHealthHandler() {
    return this._c._request("GET", "/api/mcp/health");
  }

  async reloadMcpHandler() {
    return this._c._request("POST", "/api/mcp/reload");
  }

  async listMcpServers() {
    return this._c._request("GET", "/api/mcp/servers");
  }

  async addMcpServer(data) {
    return this._c._request("POST", "/api/mcp/servers", data, undefined);
  }

  async getMcpServer(name) {
    return this._c._request("GET", `/api/mcp/servers/${encodeURIComponent(String(name))}`);
  }

  async updateMcpServer(name, data) {
    return this._c._request("PUT", `/api/mcp/servers/${encodeURIComponent(String(name))}`, data, undefined);
  }

  async deleteMcpServer(name) {
    return this._c._request("DELETE", `/api/mcp/servers/${encodeURIComponent(String(name))}`);
  }

  async authRevoke(name) {
    return this._c._request("DELETE", `/api/mcp/servers/${encodeURIComponent(String(name))}/auth/revoke`);
  }

  async authStart(name) {
    return this._c._request("POST", `/api/mcp/servers/${encodeURIComponent(String(name))}/auth/start`);
  }

  async authStatus(name) {
    return this._c._request("GET", `/api/mcp/servers/${encodeURIComponent(String(name))}/auth/status`);
  }

  async reconnectMcpServerHandler(name) {
    return this._c._request("POST", `/api/mcp/servers/${encodeURIComponent(String(name))}/reconnect`);
  }

  async patchMcpServerTaint(name, data) {
    return this._c._request("PATCH", `/api/mcp/servers/${encodeURIComponent(String(name))}/taint`, data, undefined);
  }

  async listMcpTaintRules() {
    return this._c._request("GET", "/api/mcp/taint-rules");
  }
}

// ── Media Resource

class MediaResource {
  constructor(client) { this._c = client; }

  async generateImage(data) {
    return this._c._request("POST", "/api/media/image", data, undefined);
  }

  async generateMusic(data) {
    return this._c._request("POST", "/api/media/music", data, undefined);
  }

  async listMediaProviders() {
    return this._c._request("GET", "/api/media/providers");
  }

  async synthesizeSpeech(data) {
    return this._c._request("POST", "/api/media/speech", data, undefined);
  }

  async transcribeAudio(body, contentType) {
    return this._c._request("POST", "/api/media/transcribe", body, undefined, contentType || "audio/webm");
  }

  async submitVideo(data) {
    return this._c._request("POST", "/api/media/video", data, undefined);
  }

  async pollVideoTask(task_id, query) {
    return this._c._request("GET", `/api/media/video/${encodeURIComponent(String(task_id))}`, undefined, query);
  }
}

// ── Memory Resource

class MemoryResource {
  constructor(client) { this._c = client; }

  async exportAgentMemory(id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/memory/export`);
  }

  async importAgentMemory(id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(id))}/memory/import`, data, undefined);
  }

  async getAgentKv(id) {
    return this._c._request("GET", `/api/memory/agents/${encodeURIComponent(String(id))}/kv`);
  }

  async getAgentKvKey(id, key) {
    return this._c._request("GET", `/api/memory/agents/${encodeURIComponent(String(id))}/kv/${encodeURIComponent(String(key))}`);
  }

  async setAgentKvKey(id, key, data) {
    return this._c._request("PUT", `/api/memory/agents/${encodeURIComponent(String(id))}/kv/${encodeURIComponent(String(key))}`, data, undefined);
  }

  async deleteAgentKvKey(id, key) {
    return this._c._request("DELETE", `/api/memory/agents/${encodeURIComponent(String(id))}/kv/${encodeURIComponent(String(key))}`);
  }

  async memoryConfigGet() {
    return this._c._request("GET", "/api/memory/config");
  }

  async memoryConfigPatch(data) {
    return this._c._request("PATCH", "/api/memory/config", data, undefined);
  }
}

// ── Models Resource

class ModelsResource {
  constructor(client) { this._c = client; }

  async catalogStatus() {
    return this._c._request("GET", "/api/catalog/status");
  }

  async catalogUpdate() {
    return this._c._request("POST", "/api/catalog/update");
  }

  async listCredentialPools() {
    return this._c._request("GET", "/api/credential-pools");
  }

  async listModelRouterProfiles() {
    return this._c._request("GET", "/api/model-router/profiles");
  }

  async listAllModels(query) {
    return this._c._request("GET", "/api/models", undefined, query);
  }

  async listAliases() {
    return this._c._request("GET", "/api/models/aliases");
  }

  async createAlias(data) {
    return this._c._request("POST", "/api/models/aliases", data, undefined);
  }

  async deleteAlias(alias) {
    return this._c._request("DELETE", `/api/models/aliases/${encodeURIComponent(String(alias))}`);
  }

  async addCustomModel(data) {
    return this._c._request("POST", "/api/models/custom", data, undefined);
  }

  async removeCustomModel(id) {
    return this._c._request("DELETE", `/api/models/custom/${encodeURIComponent(String(id))}`);
  }

  async getModelOverrides(id) {
    return this._c._request("GET", `/api/models/overrides/${encodeURIComponent(String(id))}`);
  }

  async setModelOverrides(id, data) {
    return this._c._request("PUT", `/api/models/overrides/${encodeURIComponent(String(id))}`, data, undefined);
  }

  async deleteModelOverrides(id) {
    return this._c._request("DELETE", `/api/models/overrides/${encodeURIComponent(String(id))}`);
  }

  async getModel(id) {
    return this._c._request("GET", `/api/models/${encodeURIComponent(String(id))}`);
  }

  async listProviders() {
    return this._c._request("GET", "/api/providers");
  }

  async copilotOauthPoll(poll_id) {
    return this._c._request("GET", `/api/providers/github-copilot/oauth/poll/${encodeURIComponent(String(poll_id))}`);
  }

  async copilotOauthStart() {
    return this._c._request("POST", "/api/providers/github-copilot/oauth/start");
  }

  async detectOllama() {
    return this._c._request("GET", "/api/providers/ollama/detect");
  }

  async getProvider(name) {
    return this._c._request("GET", `/api/providers/${encodeURIComponent(String(name))}`);
  }

  async setDefaultProvider(name, data) {
    return this._c._request("POST", `/api/providers/${encodeURIComponent(String(name))}/default`, data, undefined);
  }

  async setProviderDiscovery(name, data) {
    return this._c._request("PUT", `/api/providers/${encodeURIComponent(String(name))}/discovery`, data, undefined);
  }

  async enableProvider(name) {
    return this._c._request("POST", `/api/providers/${encodeURIComponent(String(name))}/enable`);
  }

  async setProviderKey(name, data) {
    return this._c._request("POST", `/api/providers/${encodeURIComponent(String(name))}/key`, data, undefined);
  }

  async deleteProviderKey(name) {
    return this._c._request("DELETE", `/api/providers/${encodeURIComponent(String(name))}/key`);
  }

  async testProvider(name) {
    return this._c._request("POST", `/api/providers/${encodeURIComponent(String(name))}/test`);
  }

  async setProviderUrl(name, data) {
    return this._c._request("PUT", `/api/providers/${encodeURIComponent(String(name))}/url`, data, undefined);
  }
}

// ── Network Resource

class NetworkResource {
  constructor(client) { this._c = client; }

  async commsEvents(query) {
    return this._c._request("GET", "/api/comms/events", undefined, query);
  }

  async *commsEventsStream() {
    yield* this._c._stream("GET", "/api/comms/events/stream");
  }

  async commsSend(data) {
    return this._c._request("POST", "/api/comms/send", data, undefined);
  }

  async commsTask(data) {
    return this._c._request("POST", "/api/comms/task", data, undefined);
  }

  async commsTopology() {
    return this._c._request("GET", "/api/comms/topology");
  }

  async networkStatus() {
    return this._c._request("GET", "/api/network/status");
  }

  async networkTrustedPeers() {
    return this._c._request("GET", "/api/network/trusted-peers");
  }

  async listPeers(query) {
    return this._c._request("GET", "/api/peers", undefined, query);
  }

  async getPeer(id) {
    return this._c._request("GET", `/api/peers/${encodeURIComponent(String(id))}`);
  }
}

// ── Pairing Resource

class PairingResource {
  constructor(client) { this._c = client; }

  async pairingComplete(data) {
    return this._c._request("POST", "/api/pairing/complete", data, undefined);
  }

  async pairingDevices() {
    return this._c._request("GET", "/api/pairing/devices");
  }

  async pairingRemoveDevice(id) {
    return this._c._request("DELETE", `/api/pairing/devices/${encodeURIComponent(String(id))}`);
  }

  async pairingNotify(data) {
    return this._c._request("POST", "/api/pairing/notify", data, undefined);
  }

  async pairingRequest() {
    return this._c._request("POST", "/api/pairing/request");
  }
}

// ── Plugins Resource

class PluginsResource {
  constructor(client) { this._c = client; }

  async contextEngineChain() {
    return this._c._request("GET", "/api/context-engine/chain");
  }

  async contextEngineConfig() {
    return this._c._request("GET", "/api/context-engine/config");
  }

  async contextEngineHealth() {
    return this._c._request("GET", "/api/context-engine/health");
  }

  async contextEngineMetrics() {
    return this._c._request("GET", "/api/context-engine/metrics");
  }

  async contextEnginePerAgentMetrics() {
    return this._c._request("GET", "/api/context-engine/metrics/per-agent");
  }

  async contextEngineMetricsPrometheus() {
    return this._c._request("GET", "/api/context-engine/metrics/prometheus");
  }

  async contextEngineMetricsSummary() {
    return this._c._request("GET", "/api/context-engine/metrics/summary");
  }

  async contextEngineSandboxPolicy() {
    return this._c._request("GET", "/api/context-engine/sandbox-policy");
  }

  async contextEngineTraces() {
    return this._c._request("GET", "/api/context-engine/traces");
  }

  async contextEngineTraceHistory(query) {
    return this._c._request("GET", "/api/context-engine/traces/history", undefined, query);
  }

  async getTraceById(trace_id) {
    return this._c._request("GET", `/api/context-engine/traces/${encodeURIComponent(String(trace_id))}`);
  }

  async listPlugins(query) {
    return this._c._request("GET", "/api/plugins", undefined, query);
  }

  async batchPluginOperation(data) {
    return this._c._request("POST", "/api/plugins/batch", data, undefined);
  }

  async pluginDoctor() {
    return this._c._request("GET", "/api/plugins/doctor");
  }

  async installPlugin(data) {
    return this._c._request("POST", "/api/plugins/install", data, undefined);
  }

  async installPluginWithDepsHandler(data) {
    return this._c._request("POST", "/api/plugins/install-with-deps", data, undefined);
  }

  async prewarmPlugins(data) {
    return this._c._request("POST", "/api/plugins/prewarm", data, undefined);
  }

  async listPluginRegistries() {
    return this._c._request("GET", "/api/plugins/registries");
  }

  async pluginRegistrySearch(query) {
    return this._c._request("GET", "/api/plugins/registry/search", undefined, query);
  }

  async scaffoldPlugin(data) {
    return this._c._request("POST", "/api/plugins/scaffold", data, undefined);
  }

  async uninstallPlugin(data) {
    return this._c._request("POST", "/api/plugins/uninstall", data, undefined);
  }

  async getPlugin(name) {
    return this._c._request("GET", `/api/plugins/${encodeURIComponent(String(name))}`);
  }

  async pluginAdvancedConfig(name) {
    return this._c._request("GET", `/api/plugins/${encodeURIComponent(String(name))}/advanced-config`);
  }

  async benchmarkPluginHook(name, data) {
    return this._c._request("POST", `/api/plugins/${encodeURIComponent(String(name))}/benchmark`, data, undefined);
  }

  async disablePlugin(name) {
    return this._c._request("POST", `/api/plugins/${encodeURIComponent(String(name))}/disable`);
  }

  async enablePlugin(name) {
    return this._c._request("POST", `/api/plugins/${encodeURIComponent(String(name))}/enable`);
  }

  async pluginEnv(name) {
    return this._c._request("GET", `/api/plugins/${encodeURIComponent(String(name))}/env`);
  }

  async exportPlugin(name) {
    return this._c._download(`/api/plugins/${encodeURIComponent(String(name))}/export`);
  }

  async pluginHealth(name) {
    return this._c._request("GET", `/api/plugins/${encodeURIComponent(String(name))}/health`);
  }

  async installPluginDeps(name) {
    return this._c._request("POST", `/api/plugins/${encodeURIComponent(String(name))}/install-deps`);
  }

  async lintPlugin(name) {
    return this._c._request("GET", `/api/plugins/${encodeURIComponent(String(name))}/lint`);
  }

  async prewarmPlugin(name) {
    return this._c._request("POST", `/api/plugins/${encodeURIComponent(String(name))}/prewarm`);
  }

  async reloadPlugin(name) {
    return this._c._request("POST", `/api/plugins/${encodeURIComponent(String(name))}/reload`);
  }

  async signPlugin(name) {
    return this._c._request("POST", `/api/plugins/${encodeURIComponent(String(name))}/sign`);
  }

  async getPluginState(name) {
    return this._c._request("GET", `/api/plugins/${encodeURIComponent(String(name))}/state`);
  }

  async resetPluginState(name) {
    return this._c._request("DELETE", `/api/plugins/${encodeURIComponent(String(name))}/state`);
  }

  async pluginStatus(name) {
    return this._c._request("GET", `/api/plugins/${encodeURIComponent(String(name))}/status`);
  }

  async testPluginHook(name, data) {
    return this._c._request("POST", `/api/plugins/${encodeURIComponent(String(name))}/test-hook`, data, undefined);
  }

  async pluginUpdateCheck(name) {
    return this._c._request("GET", `/api/plugins/${encodeURIComponent(String(name))}/update-check`);
  }

  async upgradePlugin(name, data) {
    return this._c._request("POST", `/api/plugins/${encodeURIComponent(String(name))}/upgrade`, data, undefined);
  }
}

// ── ProactiveMemory Resource

class ProactiveMemoryResource {
  constructor(client) { this._c = client; }

  async memoryList(query) {
    return this._c._request("GET", "/api/memory", undefined, query);
  }

  async memoryAdd(data) {
    return this._c._request("POST", "/api/memory", data, undefined);
  }

  async memoryListAgent(id, query) {
    return this._c._request("GET", `/api/memory/agents/${encodeURIComponent(String(id))}`, undefined, query);
  }

  async memoryResetAgent(id) {
    return this._c._request("DELETE", `/api/memory/agents/${encodeURIComponent(String(id))}`);
  }

  async memoryConsolidate(id) {
    return this._c._request("POST", `/api/memory/agents/${encodeURIComponent(String(id))}/consolidate`);
  }

  async memoryCountAgent(id, query) {
    return this._c._request("GET", `/api/memory/agents/${encodeURIComponent(String(id))}/count`, undefined, query);
  }

  async memoryDuplicates(id) {
    return this._c._request("GET", `/api/memory/agents/${encodeURIComponent(String(id))}/duplicates`);
  }

  async memoryExportAgent(id) {
    return this._c._request("GET", `/api/memory/agents/${encodeURIComponent(String(id))}/export`);
  }

  async memoryImportAgent(id, data) {
    return this._c._request("POST", `/api/memory/agents/${encodeURIComponent(String(id))}/import`, data, undefined);
  }

  async memoryClearLevel(id, level) {
    return this._c._request("DELETE", `/api/memory/agents/${encodeURIComponent(String(id))}/level/${encodeURIComponent(String(level))}`);
  }

  async memoryQueryRelations(id, query) {
    return this._c._request("GET", `/api/memory/agents/${encodeURIComponent(String(id))}/relations`, undefined, query);
  }

  async memoryStoreRelations(id, data) {
    return this._c._request("POST", `/api/memory/agents/${encodeURIComponent(String(id))}/relations`, data, undefined);
  }

  async memorySearchAgent(id, query) {
    return this._c._request("GET", `/api/memory/agents/${encodeURIComponent(String(id))}/search`, undefined, query);
  }

  async memoryStatsAgent(id) {
    return this._c._request("GET", `/api/memory/agents/${encodeURIComponent(String(id))}/stats`);
  }

  async memoryBulkDelete(data) {
    return this._c._request("POST", "/api/memory/bulk-delete", data, undefined);
  }

  async memoryCleanup() {
    return this._c._request("POST", "/api/memory/cleanup");
  }

  async memoryDecay() {
    return this._c._request("POST", "/api/memory/decay");
  }

  async memoryUpdate(memory_id, data) {
    return this._c._request("PUT", `/api/memory/items/${encodeURIComponent(String(memory_id))}`, data, undefined);
  }

  async memoryDelete(memory_id) {
    return this._c._request("DELETE", `/api/memory/items/${encodeURIComponent(String(memory_id))}`);
  }

  async memoryHistory(memory_id) {
    return this._c._request("GET", `/api/memory/items/${encodeURIComponent(String(memory_id))}/history`);
  }

  async memorySearch(query) {
    return this._c._request("GET", "/api/memory/search", undefined, query);
  }

  async memoryStats() {
    return this._c._request("GET", "/api/memory/stats");
  }

  async memoryGetUser(user_id) {
    return this._c._request("GET", `/api/memory/user/${encodeURIComponent(String(user_id))}`);
  }
}

// ── Prompts Resource

class PromptsResource {
  constructor(client) { this._c = client; }

  async listExperiments(agent_id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(agent_id))}/prompts/experiments`);
  }

  async createExperiment(agent_id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(agent_id))}/prompts/experiments`, data, undefined);
  }

  async listPromptVersions(agent_id) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(agent_id))}/prompts/versions`);
  }

  async createPromptVersion(agent_id, data) {
    return this._c._request("POST", `/api/agents/${encodeURIComponent(String(agent_id))}/prompts/versions`, data, undefined);
  }

  async getExperiment(id) {
    return this._c._request("GET", `/api/prompts/experiments/${encodeURIComponent(String(id))}`);
  }

  async completeExperiment(id) {
    return this._c._request("POST", `/api/prompts/experiments/${encodeURIComponent(String(id))}/complete`);
  }

  async getExperimentMetrics(id) {
    return this._c._request("GET", `/api/prompts/experiments/${encodeURIComponent(String(id))}/metrics`);
  }

  async pauseExperiment(id) {
    return this._c._request("POST", `/api/prompts/experiments/${encodeURIComponent(String(id))}/pause`);
  }

  async startExperiment(id) {
    return this._c._request("POST", `/api/prompts/experiments/${encodeURIComponent(String(id))}/start`);
  }

  async listPromptsOverview() {
    return this._c._request("GET", "/api/prompts/overview");
  }

  async getPromptVersion(id) {
    return this._c._request("GET", `/api/prompts/versions/${encodeURIComponent(String(id))}`);
  }

  async deletePromptVersion(id) {
    return this._c._request("DELETE", `/api/prompts/versions/${encodeURIComponent(String(id))}`);
  }

  async activatePromptVersion(id, data) {
    return this._c._request("POST", `/api/prompts/versions/${encodeURIComponent(String(id))}/activate`, data, undefined);
  }
}

// ── Sessions Resource

class SessionsResource {
  constructor(client) { this._c = client; }

  async findSessionByLabel(id, label) {
    return this._c._request("GET", `/api/agents/${encodeURIComponent(String(id))}/sessions/by-label/${encodeURIComponent(String(label))}`);
  }

  async listSessions(query) {
    return this._c._request("GET", "/api/sessions", undefined, query);
  }

  async sessionCleanup() {
    return this._c._request("POST", "/api/sessions/cleanup");
  }

  async searchSessions(query) {
    return this._c._request("GET", "/api/sessions/search", undefined, query);
  }

  async getSession(id) {
    return this._c._request("GET", `/api/sessions/${encodeURIComponent(String(id))}`);
  }

  async deleteSession(id) {
    return this._c._request("DELETE", `/api/sessions/${encodeURIComponent(String(id))}`);
  }

  async setSessionLabel(id, data) {
    return this._c._request("PUT", `/api/sessions/${encodeURIComponent(String(id))}/label`, data, undefined);
  }

  async patchSessionModel(id, data) {
    return this._c._request("PATCH", `/api/sessions/${encodeURIComponent(String(id))}/model`, data, undefined);
  }

  async patchSessionReasoning(id, data) {
    return this._c._request("PATCH", `/api/sessions/${encodeURIComponent(String(id))}/reasoning`, data, undefined);
  }
}

// ── Skills Resource

class SkillsResource {
  constructor(client) { this._c = client; }

  async clawhubCnBrowse(query) {
    return this._c._request("GET", "/api/clawhub-cn/browse", undefined, query);
  }

  async clawhubCnInstall(data) {
    return this._c._request("POST", "/api/clawhub-cn/install", data, undefined);
  }

  async clawhubCnSearch(query) {
    return this._c._request("GET", "/api/clawhub-cn/search", undefined, query);
  }

  async clawhubCnSkillDetail(slug) {
    return this._c._request("GET", `/api/clawhub-cn/skill/${encodeURIComponent(String(slug))}`);
  }

  async clawhubCnSkillCode(slug) {
    return this._c._request("GET", `/api/clawhub-cn/skill/${encodeURIComponent(String(slug))}/code`);
  }

  async clawhubBrowse(query) {
    return this._c._request("GET", "/api/clawhub/browse", undefined, query);
  }

  async clawhubInstall(data) {
    return this._c._request("POST", "/api/clawhub/install", data, undefined);
  }

  async clawhubSearch(query) {
    return this._c._request("GET", "/api/clawhub/search", undefined, query);
  }

  async clawhubSkillDetail(slug) {
    return this._c._request("GET", `/api/clawhub/skill/${encodeURIComponent(String(slug))}`);
  }

  async clawhubSkillCode(slug) {
    return this._c._request("GET", `/api/clawhub/skill/${encodeURIComponent(String(slug))}/code`);
  }

  async marketplaceSearch(query) {
    return this._c._request("GET", "/api/marketplace/search", undefined, query);
  }

  async skillhubBrowse(query) {
    return this._c._request("GET", "/api/skillhub/browse", undefined, query);
  }

  async skillhubInstall(data) {
    return this._c._request("POST", "/api/skillhub/install", data, undefined);
  }

  async skillhubSearch(query) {
    return this._c._request("GET", "/api/skillhub/search", undefined, query);
  }

  async skillhubSkillDetail(slug) {
    return this._c._request("GET", `/api/skillhub/skill/${encodeURIComponent(String(slug))}`);
  }

  async listSkills(query) {
    return this._c._request("GET", "/api/skills", undefined, query);
  }

  async createSkill(data) {
    return this._c._request("POST", "/api/skills/create", data, undefined);
  }

  async installSkill(data) {
    return this._c._request("POST", "/api/skills/install", data, undefined);
  }

  async listPendingCandidates(query) {
    return this._c._request("GET", "/api/skills/pending", undefined, query);
  }

  async showPendingCandidate(id) {
    return this._c._request("GET", `/api/skills/pending/${encodeURIComponent(String(id))}`);
  }

  async approvePendingCandidate(id) {
    return this._c._request("POST", `/api/skills/pending/${encodeURIComponent(String(id))}/approve`);
  }

  async proposePendingToRegistry(id) {
    return this._c._request("POST", `/api/skills/pending/${encodeURIComponent(String(id))}/propose-to-registry`);
  }

  async rejectPendingCandidate(id) {
    return this._c._request("POST", `/api/skills/pending/${encodeURIComponent(String(id))}/reject`);
  }

  async listSkillRegistry() {
    return this._c._request("GET", "/api/skills/registry");
  }

  async reloadSkills() {
    return this._c._request("POST", "/api/skills/reload");
  }

  async uninstallSkill(data) {
    return this._c._request("POST", "/api/skills/uninstall", data, undefined);
  }

  async getSkillDetail(name) {
    return this._c._request("GET", `/api/skills/${encodeURIComponent(String(name))}`);
  }

  async evolveDeleteSkill(name) {
    return this._c._request("POST", `/api/skills/${encodeURIComponent(String(name))}/evolve/delete`);
  }

  async evolveWriteFile(name, data) {
    return this._c._request("POST", `/api/skills/${encodeURIComponent(String(name))}/evolve/file`, data, undefined);
  }

  async evolveRemoveFile(name, query) {
    return this._c._request("DELETE", `/api/skills/${encodeURIComponent(String(name))}/evolve/file`, undefined, query);
  }

  async evolvePatchSkill(name, data) {
    return this._c._request("POST", `/api/skills/${encodeURIComponent(String(name))}/evolve/patch`, data, undefined);
  }

  async evolveRollbackSkill(name) {
    return this._c._request("POST", `/api/skills/${encodeURIComponent(String(name))}/evolve/rollback`);
  }

  async evolveUpdateSkill(name, data) {
    return this._c._request("POST", `/api/skills/${encodeURIComponent(String(name))}/evolve/update`, data, undefined);
  }

  async getSupportingFile(name, query) {
    return this._c._request("GET", `/api/skills/${encodeURIComponent(String(name))}/file`, undefined, query);
  }

  async listSkillHistory(name, query) {
    return this._c._request("GET", `/api/skills/${encodeURIComponent(String(name))}/history`, undefined, query);
  }

  async restoreSkillVersion(name, version_id) {
    return this._c._request("POST", `/api/skills/${encodeURIComponent(String(name))}/history/${encodeURIComponent(String(version_id))}/restore`);
  }

  async proposeSkillToRegistry(name) {
    return this._c._request("POST", `/api/skills/${encodeURIComponent(String(name))}/propose`);
  }

  async listTools() {
    return this._c._request("GET", "/api/tools");
  }

  async getTool(name) {
    return this._c._request("GET", `/api/tools/${encodeURIComponent(String(name))}`);
  }
}

// ── System Resource

class SystemResource {
  constructor(client) { this._c = client; }

  async auditExport(query) {
    return this._c._request("GET", "/api/audit/export", undefined, query);
  }

  async auditQuery(query) {
    return this._c._request("GET", "/api/audit/query", undefined, query);
  }

  async auditRecent(query) {
    return this._c._request("GET", "/api/audit/recent", undefined, query);
  }

  async auditVerify() {
    return this._c._request("GET", "/api/audit/verify");
  }

  async check(query) {
    return this._c._request("GET", "/api/authz/check", undefined, query);
  }

  async effectivePermissions(user_id) {
    return this._c._request("GET", `/api/authz/effective/${encodeURIComponent(String(user_id))}`);
  }

  async whoami() {
    return this._c._request("GET", "/api/authz/whoami");
  }

  async createBackup() {
    return this._c._request("POST", "/api/backup");
  }

  async listBackups() {
    return this._c._request("GET", "/api/backups");
  }

  async deleteBackup(filename) {
    return this._c._request("DELETE", `/api/backups/${encodeURIComponent(String(filename))}`);
  }

  async listBindings() {
    return this._c._request("GET", "/api/bindings");
  }

  async addBinding(data) {
    return this._c._request("POST", "/api/bindings", data, undefined);
  }

  async removeBinding(index) {
    return this._c._request("DELETE", `/api/bindings/${encodeURIComponent(String(index))}`);
  }

  async listCommands() {
    return this._c._request("GET", "/api/commands");
  }

  async getCommand(name) {
    return this._c._request("GET", `/api/commands/${encodeURIComponent(String(name))}`);
  }

  async getConfig() {
    return this._c._request("GET", "/api/config");
  }

  async exportConfig() {
    return this._c._request("GET", "/api/config/export");
  }

  async configReload() {
    return this._c._request("POST", "/api/config/reload");
  }

  async configSchema() {
    return this._c._request("GET", "/api/config/schema");
  }

  async configSet(data) {
    return this._c._request("POST", "/api/config/set", data, undefined);
  }

  async configStatus() {
    return this._c._request("GET", "/api/config/status");
  }

  async dashboardSnapshot() {
    return this._c._request("GET", "/api/dashboard/snapshot");
  }

  async health() {
    return this._c._request("GET", "/api/health");
  }

  async healthDetail() {
    return this._c._request("GET", "/api/health/detail");
  }

  async quickInit() {
    return this._c._request("POST", "/api/init");
  }

  async *logsStream(query) {
    yield* this._c._stream("GET", "/api/logs/stream", undefined, query);
  }

  async prometheusMetrics() {
    return this._c._request("GET", "/api/metrics");
  }

  async runMigrate(data) {
    return this._c._request("POST", "/api/migrate", data, undefined);
  }

  async migrateDetect() {
    return this._c._request("GET", "/api/migrate/detect");
  }

  async migrateScan(data) {
    return this._c._request("POST", "/api/migrate/scan", data, undefined);
  }

  async listProfiles() {
    return this._c._request("GET", "/api/profiles");
  }

  async getProfile(name) {
    return this._c._request("GET", `/api/profiles/${encodeURIComponent(String(name))}`);
  }

  async provisioningStatus() {
    return this._c._request("GET", "/api/provisioning/status");
  }

  async queueStatus() {
    return this._c._request("GET", "/api/queue/status");
  }

  async ready() {
    return this._c._request("GET", "/api/ready");
  }

  async updateRegistryContent(content_type, data) {
    return this._c._request("PUT", `/api/registry/content/${encodeURIComponent(String(content_type))}`, data, undefined);
  }

  async createRegistryContent(content_type, data, query) {
    return this._c._request("POST", `/api/registry/content/${encodeURIComponent(String(content_type))}`, data, query);
  }

  async registrySchema() {
    return this._c._request("GET", "/api/registry/schema");
  }

  async registrySchemaByType(content_type) {
    return this._c._request("GET", `/api/registry/schema/${encodeURIComponent(String(content_type))}`);
  }

  async restoreBackup(data) {
    return this._c._request("POST", "/api/restore", data, undefined);
  }

  async securityStatus() {
    return this._c._request("GET", "/api/security");
  }

  async shutdown() {
    return this._c._request("POST", "/api/shutdown");
  }

  async status() {
    return this._c._request("GET", "/api/status");
  }

  async listAgentTemplates() {
    return this._c._request("GET", "/api/templates");
  }

  async createAgentType(data) {
    return this._c._request("POST", "/api/templates", data, undefined);
  }

  async getAgentTemplate(name) {
    return this._c._request("GET", `/api/templates/${encodeURIComponent(String(name))}`);
  }

  async updateAgentType(name, data) {
    return this._c._request("PUT", `/api/templates/${encodeURIComponent(String(name))}`, data, undefined);
  }

  async deleteAgentType(name) {
    return this._c._request("DELETE", `/api/templates/${encodeURIComponent(String(name))}`);
  }

  async listTemplateHistory(name, query) {
    return this._c._request("GET", `/api/templates/${encodeURIComponent(String(name))}/history`, undefined, query);
  }

  async restoreTemplateVersion(name, version_id) {
    return this._c._request("POST", `/api/templates/${encodeURIComponent(String(name))}/history/${encodeURIComponent(String(version_id))}/restore`);
  }

  async promoteAgentType(name) {
    return this._c._request("POST", `/api/templates/${encodeURIComponent(String(name))}/promote`);
  }

  async getAgentTypeRegistryDiff(name) {
    return this._c._request("GET", `/api/templates/${encodeURIComponent(String(name))}/registry-diff`);
  }

  async restoreAgentTypeFromRegistry(name) {
    return this._c._request("POST", `/api/templates/${encodeURIComponent(String(name))}/restore`);
  }

  async getAgentTemplateToml(name) {
    return this._c._request("GET", `/api/templates/${encodeURIComponent(String(name))}/toml`);
  }

  async putAgentTemplateToml(name, body, contentType) {
    return this._c._request("PUT", `/api/templates/${encodeURIComponent(String(name))}/toml`, body, undefined, contentType || "text/plain");
  }

  async postAgentTemplateToml(name, body, contentType) {
    return this._c._request("POST", `/api/templates/${encodeURIComponent(String(name))}/toml`, body, undefined, contentType || "text/plain");
  }

  async version() {
    return this._c._request("GET", "/api/version");
  }

  async apiVersions() {
    return this._c._request("GET", "/api/versions");
  }
}

// ── Tasks Resource

class TasksResource {
  constructor(client) { this._c = client; }

  async taskQueueListRoot(query) {
    return this._c._request("GET", "/api/tasks", undefined, query);
  }

  async taskQueuePostRoot(data) {
    return this._c._request("POST", "/api/tasks", data, undefined);
  }

  async taskQueueList(query) {
    return this._c._request("GET", "/api/tasks/list", undefined, query);
  }

  async taskQueueStatus() {
    return this._c._request("GET", "/api/tasks/status");
  }

  async taskQueueGet(id) {
    return this._c._request("GET", `/api/tasks/${encodeURIComponent(String(id))}`);
  }

  async taskQueueDelete(id) {
    return this._c._request("DELETE", `/api/tasks/${encodeURIComponent(String(id))}`);
  }

  async taskQueuePatch(id, data) {
    return this._c._request("PATCH", `/api/tasks/${encodeURIComponent(String(id))}`, data, undefined);
  }

  async taskQueueRetry(id) {
    return this._c._request("POST", `/api/tasks/${encodeURIComponent(String(id))}/retry`);
  }
}

// ── Terminal Resource

class TerminalResource {
  constructor(client) { this._c = client; }

  async terminalHealth() {
    return this._c._request("GET", "/api/terminal/health");
  }

  async listTerminalWindows() {
    return this._c._request("GET", "/api/terminal/windows");
  }

  async createTerminalWindow(data) {
    return this._c._request("POST", "/api/terminal/windows", data, undefined);
  }

  async deleteTerminalWindow(window_id) {
    return this._c._request("DELETE", `/api/terminal/windows/${encodeURIComponent(String(window_id))}`);
  }

  async renameTerminalWindow(window_id, data) {
    return this._c._request("PATCH", `/api/terminal/windows/${encodeURIComponent(String(window_id))}`, data, undefined);
  }
}

// ── Tools Resource

class ToolsResource {
  constructor(client) { this._c = client; }

  async invokeTool(name, data, query) {
    return this._c._request("POST", `/api/tools/${encodeURIComponent(String(name))}/invoke`, data, query);
  }
}

// ── Users Resource

class UsersResource {
  constructor(client) { this._c = client; }

  async listUsers() {
    return this._c._request("GET", "/api/users");
  }

  async createUser(data) {
    return this._c._request("POST", "/api/users", data, undefined);
  }

  async importUsers(data) {
    return this._c._request("POST", "/api/users/import", data, undefined);
  }

  async serveMyAvatar() {
    return this._c._download("/api/users/me/avatar");
  }

  async getUser(name) {
    return this._c._request("GET", `/api/users/${encodeURIComponent(String(name))}`);
  }

  async updateUser(name, data) {
    return this._c._request("PUT", `/api/users/${encodeURIComponent(String(name))}`, data, undefined);
  }

  async deleteUser(name) {
    return this._c._request("DELETE", `/api/users/${encodeURIComponent(String(name))}`);
  }

  async serveUserAvatar(name) {
    return this._c._download(`/api/users/${encodeURIComponent(String(name))}/avatar`);
  }

  async uploadUserAvatar(name, body, contentType) {
    return this._c._request("POST", `/api/users/${encodeURIComponent(String(name))}/avatar`, body, undefined, contentType || "application/octet-stream");
  }

  async deleteUserAvatar(name) {
    return this._c._request("DELETE", `/api/users/${encodeURIComponent(String(name))}/avatar`);
  }

  async updateUserIdentity(name, data) {
    return this._c._request("PATCH", `/api/users/${encodeURIComponent(String(name))}/identity`, data, undefined);
  }

  async getUserPolicy(name) {
    return this._c._request("GET", `/api/users/${encodeURIComponent(String(name))}/policy`);
  }

  async updateUserPolicy(name, data) {
    return this._c._request("PUT", `/api/users/${encodeURIComponent(String(name))}/policy`, data, undefined);
  }

  async listUserProviderKeys(name) {
    return this._c._request("GET", `/api/users/${encodeURIComponent(String(name))}/provider-keys`);
  }

  async setUserProviderKey(name, provider, data) {
    return this._c._request("PUT", `/api/users/${encodeURIComponent(String(name))}/provider-keys/${encodeURIComponent(String(provider))}`, data, undefined);
  }

  async deleteUserProviderKey(name, provider) {
    return this._c._request("DELETE", `/api/users/${encodeURIComponent(String(name))}/provider-keys/${encodeURIComponent(String(provider))}`);
  }

  async rotateUserKey(name) {
    return this._c._request("POST", `/api/users/${encodeURIComponent(String(name))}/rotate-key`);
  }
}

// ── Vault Resource

class VaultResource {
  constructor(client) { this._c = client; }

  async vaultListKeys() {
    return this._c._request("GET", "/api/vault/keys");
  }

  async vaultPutKey(key, data) {
    return this._c._request("PUT", `/api/vault/keys/${encodeURIComponent(String(key))}`, data, undefined);
  }

  async vaultDeleteKey(key) {
    return this._c._request("DELETE", `/api/vault/keys/${encodeURIComponent(String(key))}`);
  }
}

// ── Webhooks Resource

class WebhooksResource {
  constructor(client) { this._c = client; }

  async webhookAgent(data) {
    return this._c._request("POST", "/api/hooks/agent", data, undefined);
  }

  async webhookWake(data) {
    return this._c._request("POST", "/api/hooks/wake", data, undefined);
  }

  async listWebhooks() {
    return this._c._request("GET", "/api/webhooks");
  }

  async createWebhook(data) {
    return this._c._request("POST", "/api/webhooks", data, undefined);
  }

  async listEventWebhooks() {
    return this._c._request("GET", "/api/webhooks/events");
  }

  async createEventWebhook(data) {
    return this._c._request("POST", "/api/webhooks/events", data, undefined);
  }

  async updateEventWebhook(id, data) {
    return this._c._request("PUT", `/api/webhooks/events/${encodeURIComponent(String(id))}`, data, undefined);
  }

  async deleteEventWebhook(id) {
    return this._c._request("DELETE", `/api/webhooks/events/${encodeURIComponent(String(id))}`);
  }

  async getWebhook(id) {
    return this._c._request("GET", `/api/webhooks/${encodeURIComponent(String(id))}`);
  }

  async updateWebhook(id, data) {
    return this._c._request("PUT", `/api/webhooks/${encodeURIComponent(String(id))}`, data, undefined);
  }

  async deleteWebhook(id) {
    return this._c._request("DELETE", `/api/webhooks/${encodeURIComponent(String(id))}`);
  }

  async testWebhook(id) {
    return this._c._request("POST", `/api/webhooks/${encodeURIComponent(String(id))}/test`);
  }
}

// ── Workflows Resource

class WorkflowsResource {
  constructor(client) { this._c = client; }

  async listCronJobs(query) {
    return this._c._request("GET", "/api/cron/jobs", undefined, query);
  }

  async createCronJob(data) {
    return this._c._request("POST", "/api/cron/jobs", data, undefined);
  }

  async getCronJob(id) {
    return this._c._request("GET", `/api/cron/jobs/${encodeURIComponent(String(id))}`);
  }

  async updateCronJob(id, data) {
    return this._c._request("PUT", `/api/cron/jobs/${encodeURIComponent(String(id))}`, data, undefined);
  }

  async deleteCronJob(id) {
    return this._c._request("DELETE", `/api/cron/jobs/${encodeURIComponent(String(id))}`);
  }

  async toggleCronJob(id, data) {
    return this._c._request("PUT", `/api/cron/jobs/${encodeURIComponent(String(id))}/enable`, data, undefined);
  }

  async cronJobStatus(id) {
    return this._c._request("GET", `/api/cron/jobs/${encodeURIComponent(String(id))}/status`);
  }

  async listSchedules() {
    return this._c._request("GET", "/api/schedules");
  }

  async createSchedule(data) {
    return this._c._request("POST", "/api/schedules", data, undefined);
  }

  async getSchedule(id) {
    return this._c._request("GET", `/api/schedules/${encodeURIComponent(String(id))}`);
  }

  async updateSchedule(id, data) {
    return this._c._request("PUT", `/api/schedules/${encodeURIComponent(String(id))}`, data, undefined);
  }

  async deleteSchedule(id) {
    return this._c._request("DELETE", `/api/schedules/${encodeURIComponent(String(id))}`);
  }

  async runSchedule(id) {
    return this._c._request("POST", `/api/schedules/${encodeURIComponent(String(id))}/run`);
  }

  async listTriggers(query) {
    return this._c._request("GET", "/api/triggers", undefined, query);
  }

  async createTrigger(data) {
    return this._c._request("POST", "/api/triggers", data, undefined);
  }

  async getTrigger(id) {
    return this._c._request("GET", `/api/triggers/${encodeURIComponent(String(id))}`);
  }

  async deleteTrigger(id) {
    return this._c._request("DELETE", `/api/triggers/${encodeURIComponent(String(id))}`);
  }

  async updateTrigger(id, data) {
    return this._c._request("PATCH", `/api/triggers/${encodeURIComponent(String(id))}`, data, undefined);
  }

  async listWorkflowTemplates(query) {
    return this._c._request("GET", "/api/workflow-templates", undefined, query);
  }

  async getWorkflowTemplate(id) {
    return this._c._request("GET", `/api/workflow-templates/${encodeURIComponent(String(id))}`);
  }

  async instantiateTemplate(id, data) {
    return this._c._request("POST", `/api/workflow-templates/${encodeURIComponent(String(id))}/instantiate`, data, undefined);
  }

  async listWorkflows() {
    return this._c._request("GET", "/api/workflows");
  }

  async createWorkflow(data) {
    return this._c._request("POST", "/api/workflows", data, undefined);
  }

  async listPendingOperatorWorkflowRuns() {
    return this._c._request("GET", "/api/workflows/operator/pending");
  }

  async getWorkflowRun(run_id) {
    return this._c._request("GET", `/api/workflows/runs/${encodeURIComponent(String(run_id))}`);
  }

  async cancelWorkflowRun(run_id) {
    return this._c._request("POST", `/api/workflows/runs/${encodeURIComponent(String(run_id))}/cancel`);
  }

  async inspectWorkflowOperatorPause(run_id) {
    return this._c._request("GET", `/api/workflows/runs/${encodeURIComponent(String(run_id))}/operator`);
  }

  async operatorActionWorkflowRun(run_id, data) {
    return this._c._request("POST", `/api/workflows/runs/${encodeURIComponent(String(run_id))}/operator`, data, undefined);
  }

  async pauseWorkflowRun(run_id, data) {
    return this._c._request("POST", `/api/workflows/runs/${encodeURIComponent(String(run_id))}/pause`, data, undefined);
  }

  async rerunWorkflowRun(run_id) {
    return this._c._request("POST", `/api/workflows/runs/${encodeURIComponent(String(run_id))}/rerun`);
  }

  async resumeWorkflowRun(run_id, data) {
    return this._c._request("POST", `/api/workflows/runs/${encodeURIComponent(String(run_id))}/resume`, data, undefined);
  }

  async getWorkflow(id) {
    return this._c._request("GET", `/api/workflows/${encodeURIComponent(String(id))}`);
  }

  async updateWorkflow(id, data) {
    return this._c._request("PUT", `/api/workflows/${encodeURIComponent(String(id))}`, data, undefined);
  }

  async deleteWorkflow(id) {
    return this._c._request("DELETE", `/api/workflows/${encodeURIComponent(String(id))}`);
  }

  async dryRunWorkflow(id, data) {
    return this._c._request("POST", `/api/workflows/${encodeURIComponent(String(id))}/dry-run`, data, undefined);
  }

  async runWorkflow(id, data, query) {
    return this._c._request("POST", `/api/workflows/${encodeURIComponent(String(id))}/run`, data, query);
  }

  async listWorkflowRuns(id) {
    return this._c._request("GET", `/api/workflows/${encodeURIComponent(String(id))}/runs`);
  }

  async saveWorkflowAsTemplate(id) {
    return this._c._request("POST", `/api/workflows/${encodeURIComponent(String(id))}/save-as-template`);
  }
}

module.exports = { LibreFang, LibreFangError };
