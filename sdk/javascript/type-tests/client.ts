// tsc --noEmit --strict --target es2020 --lib es2020 --module node16 type-tests/client.ts
import { LibreFang, LibreFangError } from "@librefang/sdk";
import * as sdk from "@librefang/sdk";
import type { AgentCreateOpts, MessageOpts, StreamEvent } from "@librefang/sdk";

const client = new LibreFang("http://localhost:4545", { headers: { Accept: "application/json" } });

async function exerciseClient(opts: AgentCreateOpts, messageOpts: MessageOpts) {
  await client.system.health();
  await client.agents.listAgents();
  const page = await client.agents.listAgents({ limit: 5, offset: 0, include_hands: true });
  page.items.map(agent => agent.name.toUpperCase());
  const { agent_id } = await client.agents.spawnAgent(opts);
  const request = { ...messageOpts, message: "hello" };
  const reply = await client.agents.sendMessage(agent_id, request);
  const silent: boolean | undefined = reply.silent;
  if (!silent) reply.response.toUpperCase();
  const events: AsyncGenerator<StreamEvent> = client.agents.sendMessageStream(agent_id, request);
  for await (const event of events) event.content?.toUpperCase();
  await client.agents.restoreAgentManifestVersion(agent_id, 2);
  // @ts-expect-error File attachments need a concrete MIME type.
  await client.agents.uploadFile(agent_id, new Uint8Array(4));
  const avatar: Uint8Array = await client.users.serveMyAvatar();
  await client.agents.uploadFile(agent_id, avatar, "image/png");
  await client.agents.uploadAgentAvatar(agent_id, avatar);
  (await client.agents.serveUpload("file")).subarray(0, 4);
  (await client.users.serveUserAvatar("user")).subarray(0, 4);
  (await client.agents.serveAgentAvatar(agent_id)).subarray(0, 4);
  await client.media.transcribeAudio(new Uint8Array(4), "audio/wav");
  await client.system.putAgentTemplateToml("agent", 'name = "sample"');
  await client.sessions.searchSessions({ q: "hello" });
  await client.models.setDefaultProvider("example");
  await client.tools.invokeTool("lookup", {}, { agent_id });
  await client.memory.getAgentKvKey(agent_id, "a/b");
  await client.agents.killAgent(agent_id, { confirm: true });
  await client.agents.bulkDeleteAgents({ agent_ids: [agent_id] });
  // @ts-expect-error Bulk deletion requires the IDs in a JSON body.
  client.agents.bulkDeleteAgents();
  // @ts-expect-error IDs are strings.
  client.agents.bulkDeleteAgents({ agent_ids: [1] });
  const providers = await client.models.listProviders();
  providers.providers.map(String);
  providers.total.toFixed();
  // @ts-expect-error The response is an envelope, not an array.
  providers.map(String);
  (await client.models.listAllModels()).models.map(String);
  await client.models.listAllModels({ provider: "demo", tier: "pro", available: false });
  await client.system.auditRecent({ n: 1 });
  await client.workflows.listCronJobs({ agent_id });
  // @ts-expect-error The available filter is a boolean.
  client.models.listAllModels({ available: "false" });
  (await client.pairing.pairingDevices()).devices.map(String);
  (await client.skills.listTools()).tools.map(String);
  (await client.system.auditRecent()).items.map(String);
  (await client.system.listBackups()).backups.map(String);
  (await client.system.listBindings()).bindings.map(String);
  (await client.system.listCommands()).commands.map(String);
  (await client.system.listAgentTemplates()).templates.map(String);
  (await client.workflows.listCronJobs()).jobs.map(String);
  (await client.workflows.listWorkflowTemplates()).templates.map(String);
  (await client.workflows.listWorkflows()).items.map(String);
  (await client.users.listUsers()).map(user => user.name);
  await client.proactive_memory.memorySearch({ q: "hello" });
  await client.proactive_memory.memorySearchAgent(agent_id, { q: "hello" });
  const qr = await client.channels.getChannelQr("demo");
  if (qr) Object.keys(qr);
  // @ts-expect-error The QR code may still be pending.
  Object.keys(qr);
  // @ts-expect-error No metrics are available on a 204.
  Object.keys(await client.plugins.contextEngineMetrics());
  // @ts-expect-error No traces are available on a 204.
  Object.keys(await client.plugins.contextEngineTraces());
  const deleted: void = await client.proactive_memory.memoryDelete("m");
  const reset: void = await client.proactive_memory.memoryResetAgent(agent_id);
  const cleared: void = await client.proactive_memory.memoryClearLevel(agent_id, "user");
  void [deleted, reset, cleared];
  // @ts-expect-error Only limit has a server default. The search term is required.
  client.proactive_memory.memorySearch({ limit: 5 });
  await client.workflows.listTriggers();
  await client.workflows.listSchedules();

  // @ts-expect-error The client exposes health checks via the system resource.
  client.health();
  // @ts-expect-error The generated method is spawnAgent.
  client.agents.create({ template: "assistant" });
  // @ts-expect-error A message body requires the message field.
  client.agents.sendMessage("agent-id", {});
  // @ts-expect-error Session search requires a query string.
  client.sessions.searchSessions({ limit: 5 });
  // @ts-expect-error Streaming methods are not promises.
  client.agents.sendMessageStream("agent-id", { message: "test" }).then(() => {});
  // @ts-expect-error Uploads require raw content.
  client.agents.uploadFile("agent-id", { file: "demo" }, "image/png");
  // @ts-expect-error Resource instances are not exported runtime constructors.
  new sdk.AgentResource();
}

void exerciseClient;
void new LibreFangError("not found", 404, "missing").status;
