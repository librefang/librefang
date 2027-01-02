# @librefang/sdk

Official JavaScript/TypeScript client for the LibreFang Agent OS REST API.

## Installation

```bash
npm install @librefang/sdk
```

## Usage

Run this example as a Node.js ES module (`.mjs`) with a running LibreFang server and a configured model. It creates a temporary agent and deletes it after the conversation.

```javascript
import { LibreFang } from "@librefang/sdk";

const client = new LibreFang("http://localhost:4545");
const { agent_id } = await client.agents.spawnAgent({
  template: "assistant",
  name: `sdk-example-${Date.now()}`,
});

try {
  const reply = await client.agents.sendMessage(agent_id, { message: "Hello!" });
  console.log(reply.response);

  const stream = client.agents.sendMessageStream(agent_id, { message: "Tell me a story" });
  for await (const event of stream) {
    if (event.error) throw new Error(event.error);
    if (event.content) process.stdout.write(event.content);
  }
} finally {
  await client.agents.killAgent(agent_id, { confirm: true });
}
```

### More Examples

See the `examples/` directory for more examples:
- `basic.js` - Basic usage
- `streaming.js` - Streaming responses

## API Reference

### Constructor

```javascript
new LibreFang(baseUrl, options)
```

- `baseUrl` - LibreFang server URL (e.g., "http://localhost:4545")
- `options` - Optional configuration
  - `headers` - Extra headers for every request

### Resources

- `client.agents` - Agent management
- `client.sessions` - Session management
- `client.workflows` - Workflows, schedules, and triggers
- `client.skills` - Skill management
- `client.channels` - Channel management
- `client.tools` - Tool listing
- `client.models` - Models and providers
- `client.memory` - Memory/KV storage

### Attachments and downloads

Supply the file's MIME type when uploading an attachment, for example `await client.agents.uploadFile(agentId, pngBytes, "image/png")`. A missing, blank or generic `application/octet-stream` type fails before the request is sent.

`client.agents.serveUpload(fileId)`, `client.agents.serveAgentAvatar(agentId)`, `client.users.serveUserAvatar(name)`, and `client.users.serveMyAvatar()` return a `Uint8Array`. This preserves the original file even for JSON or text uploads. Use `new TextDecoder().decode(bytes)` if you know the file contains UTF-8 text.

### Server Methods

An HTTP 204 response resolves to `undefined`. For example, `await client.channels.getChannelQr(name)` can return `undefined` while the QR code is pending. A message reply with `silent: true` means the agent intentionally skipped a reply.

- `client.system.health()` - Basic health check
- `client.system.healthDetail()` - Detailed health
- `client.system.status()` - Server status
- `client.system.apiVersions()` - Supported API versions
- `client.budget.usageStats()` - Usage statistics
- `client.system.getConfig()` - Server configuration

## TypeScript

The package includes declarations generated alongside the JavaScript client. For example, `listAgents` returns a page with an `items` array and a total count.

```typescript
import { LibreFang, type AgentPage } from "@librefang/sdk";

async function listNames(client: LibreFang): Promise<string[]> {
  const page: AgentPage = await client.agents.listAgents({ limit: 10 });
  return page.items.map(agent => agent.name);
}
```

## License

MIT
