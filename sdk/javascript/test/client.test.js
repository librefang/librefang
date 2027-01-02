"use strict";

const assert = require("node:assert/strict");
const { afterEach, test } = require("node:test");

const { LibreFang, LibreFangError } = require("../index.js");

const originalFetch = globalThis.fetch;

afterEach(() => {
  globalThis.fetch = originalFetch;
});

test("resource methods send requests with headers, query parameters, and JSON bodies", async () => {
  const requests = [];
  globalThis.fetch = async (url, options) => {
    requests.push({ url, options });
    return new Response(JSON.stringify({ agent_id: "agent-1" }), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  };

  const client = new LibreFang("http://localhost:4545/", {
    headers: { Authorization: "Bearer test-token" },
  });

  const result = await client.agents.spawnAgent({ name: "test-agent" });

  assert.deepEqual(result, { agent_id: "agent-1" });
  assert.equal(requests.length, 1);
  assert.equal(requests[0].url, "http://localhost:4545/api/agents");
  assert.equal(requests[0].options.method, "POST");
  assert.equal(requests[0].options.headers.Authorization, "Bearer test-token");
  assert.equal(requests[0].options.headers["Content-Type"], "application/json");
  assert.equal(requests[0].options.body, JSON.stringify({ name: "test-agent" }));

  await client.agents.listAgents({ limit: 10, cursor: undefined });
  assert.equal(requests[1].url, "http://localhost:4545/api/agents?limit=10");
  assert.equal(requests[1].options.method, "GET");
  assert.equal(requests[1].options.body, undefined);
});

test("bulk deletion sends the ID list while single deletion stays bodyless", async () => {
  const requests = [];
  globalThis.fetch = async (url, options) => {
    requests.push({ url, ...options });
    return new Response("{}");
  };
  const client = new LibreFang("http://daemon.invalid");
  for (const agent_ids of [["one"], ["one", "two"]]) {
    await client.agents.bulkDeleteAgents({ agent_ids });
    const request = requests.pop();
    assert.equal(request.url, "http://daemon.invalid/api/agents/bulk");
    assert.equal(request.method, "DELETE");
    assert.equal(request.headers["Content-Type"], "application/json");
    assert.deepEqual(JSON.parse(request.body), { agent_ids });
  }
  await client.agents.killAgent("one", { confirm: true });
  assert.equal(requests.pop().body, undefined);
});

test("204 skips JSON parsing and stays distinct from empty 200 responses", async () => {
  const client = new LibreFang("http://daemon.invalid");
  globalThis.fetch = async () => new Response(null, {
    status: 204, headers: { "Content-Type": "application/json" },
  });
  assert.equal(await client.channels.getChannelQr("demo"), undefined);
  assert.equal(await client.plugins.contextEngineMetrics(), undefined);
  assert.equal(await client.plugins.contextEngineTraces(), undefined);
  assert.equal(await client.proactive_memory.memoryDelete("m"), undefined);
  assert.equal(await client.proactive_memory.memoryResetAgent("a"), undefined);
  assert.equal(await client.proactive_memory.memoryClearLevel("a", "user"), undefined);
  globalThis.fetch = async () => new Response("");
  assert.equal(await client.system.health(), "");
  globalThis.fetch = async () => Response.json({ qr: "ready" });
  assert.deepEqual(await client.channels.getChannelQr("demo"), { qr: "ready" });
});

test("list methods forward filters and omit an absent query", async () => {
  const urls = [];
  globalThis.fetch = async url => {
    urls.push(url);
    return new Response("{}");
  };
  const client = new LibreFang("http://localhost:4545");
  await client.models.listAllModels({ provider: "demo", tier: "pro", available: false });
  await client.workflows.listCronJobs({ agent_id: "a/b" });
  await client.system.auditRecent({ n: 0 });
  await client.models.listAllModels();
  assert.deepEqual(urls, [
    "http://localhost:4545/api/models?provider=demo&tier=pro&available=false",
    "http://localhost:4545/api/cron/jobs?agent_id=a%2Fb",
    "http://localhost:4545/api/audit/recent?n=0",
    "http://localhost:4545/api/models",
  ]);
});

test("file attachments require a concrete MIME type and preserve raw bytes", async () => {
  const requests = [];
  globalThis.fetch = async (_, options) => {
    requests.push(options);
    return new Response("{}");
  };
  const { agents } = new LibreFang("http://daemon.invalid");
  const image = Uint8Array.of(0x89, 0x50, 0, 0xff);
  for (const type of [undefined, "", " ", "APPLICATION/OCTET-STREAM; foo=bar"]) {
    await assert.rejects(agents.uploadFile("a", image, type), /contentType/);
  }
  assert.equal(requests.length, 0);
  await agents.uploadFile("a", image, "image/png");
  assert.equal(requests[0].headers["Content-Type"], "image/png");
  assert.deepEqual(requests[0].body, image);
  await agents.uploadAgentAvatar("a", image);
  assert.equal(requests[1].headers["Content-Type"], "application/octet-stream");
});

test("avatar and file downloads keep the original bytes, including JSON files", async () => {
  const image = Uint8Array.of(0x89, 0x50, 0x4e, 0x47, 0x00, 0xff);
  const file = new TextEncoder().encode('{"value": 1}\n');
  globalThis.fetch = async url => url.includes("/uploads/")
    ? new Response(file, { headers: { "Content-Type": "application/json" } })
    : new Response(image, { headers: { "Content-Type": "image/png" } });
  const client = new LibreFang("http://localhost:4545");
  assert.deepEqual(await client.agents.serveAgentAvatar("abc"), image);
  assert.deepEqual(await client.users.serveMyAvatar(), image);
  assert.deepEqual(await client.users.serveUserAvatar("user"), image);
  assert.deepEqual(await client.agents.serveUpload("file"), file);
});

test("plugin exports preserve the compressed archive", async () => {
  const archive = Uint8Array.of(0x1f, 0x8b, 0x08, 0, 0xff);
  globalThis.fetch = async () => new Response(archive, { headers: { "Content-Type": "application/gzip" } });
  const client = new LibreFang("http://localhost:4545");
  assert.deepEqual(await client.plugins.exportPlugin("sample"), archive);
});

test("download errors preserve status and message", async () => {
  const body = '{"error":"missing"}';
  globalThis.fetch = async () => new Response(body, { status: 404 });
  const client = new LibreFang("http://localhost:4545");
  await assert.rejects(client.agents.serveUpload("missing"), { name: "LibreFangError", status: 404, body });
});

test("HTTP failures reject with LibreFangError details", async () => {
  globalThis.fetch = async () => new Response("service unavailable", { status: 503 });
  const client = new LibreFang("http://localhost:4545");

  await assert.rejects(
    client.system.health(),
    (error) => {
      assert.ok(error instanceof LibreFangError);
      assert.equal(error.status, 503);
      assert.equal(error.body, "service unavailable");
      assert.match(error.message, /HTTP 503/);
      return true;
    },
  );
});

test("path parameters are percent-encoded as one path segment", async () => {
  const requests = [];
  globalThis.fetch = async (url, options) => {
    requests.push({ url, options });
    return new Response("{}", {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  };

  const client = new LibreFang("http://localhost:4545");
  await client.memory.getAgentKvKey("agent 1", "prefs?v=2/../x#frag%");

  assert.equal(
    requests[0].url,
    "http://localhost:4545/api/memory/agents/agent%201/kv/prefs%3Fv%3D2%2F..%2Fx%23frag%25",
  );
});

function streamMessages(body) {
  globalThis.fetch = async () => new Response(body, {
    headers: { "Content-Type": "text/event-stream" },
  });
  const client = new LibreFang("http://localhost:4545");
  return client.agents.sendMessageStream("agent-1", { message: "hello" });
}

test("streaming joins data fields, ignores metadata and preserves whitespace", async () => {
  const payload = [
    ": heartbeat", "event: delta", 'data: {"content":', 'data:"hello"}', "",
    "data:  first  ", "id: 8", "data:second ", "", "data:", "",
    "data:[DONE]", "", "data: ignored", "",
  ].join("\n");
  const events = [];
  for await (const event of streamMessages(payload)) events.push(event);
  assert.deepEqual(events, [
    { content: "hello" },
    { raw: " first  \nsecond " },
    { raw: "" },
  ]);
});

test("streaming handles split UTF-8, split CRLF, bare CR and unterminated events", async () => {
  const bytes = new TextEncoder().encode('data:{"content":\r\ndata:"你好"}\r\n\r\ndata: hi\r\rdata:end');
  const body = new ReadableStream({
    start(controller) {
      for (const byte of bytes) controller.enqueue(Uint8Array.of(byte));
      controller.close();
    },
  });
  const events = [];
  for await (const event of streamMessages(body)) events.push(event);
  assert.deepEqual(events, [{ content: "你好" }, { raw: "hi" }, { raw: "end" }]);
});

test("streaming flushes pending data at EOF after a single newline", async () => {
  const events = [];
  for await (const event of streamMessages("data: first\ndata: second\n")) events.push(event);
  assert.deepEqual(events, [{ raw: "first\nsecond" }]);
});

for (const stop of ["break", "[DONE]"]) {
  test(`streaming cancels the open response body on ${stop}`, async () => {
    let cancelled = false;
    const body = new ReadableStream({
      start(controller) {
        // Leave the connection open after the last event.
        controller.enqueue(new TextEncoder().encode('data: {"content":"hi"}\n\ndata: [DONE]\n\n'));
      },
      cancel() { cancelled = true; },
    });
    const events = [];
    for await (const event of streamMessages(body)) {
      events.push(event);
      if (stop === "break") break;
    }
    assert.deepEqual(events, [{ content: "hi" }]);
    assert.equal(cancelled, true);
    assert.equal(body.locked, false);
  });
}

test("streaming releases the reader at EOF and keeps a final event without a newline", async () => {
  const body = new Response('data: {"content":"last"}').body;
  const events = [];
  for await (const event of streamMessages(body)) events.push(event);
  assert.deepEqual(events, [{ content: "last" }]);
  assert.equal(body.locked, false);
});

test("streaming propagates a read error and releases the reader", async () => {
  const failure = new Error("connection lost");
  const body = new ReadableStream({
    pull(controller) { controller.error(failure); },
  });
  await assert.rejects(streamMessages(body).next(), failure);
  assert.equal(body.locked, false);
});

test("body failures retain HTTP status, partial bytes and the transport error", async () => {
  const cause = new TypeError("interrupted");
  globalThis.fetch = async () => ({
    ok: false,
    status: 502,
    body: (async function* () {
      yield new TextEncoder().encode("partial");
      throw cause;
    })(),
  });
  const client = new LibreFang("http://example.test");
  for (const call of [() => client.system.health(), () => client.system.logsStream().next()]) {
    await assert.rejects(call, err => err instanceof LibreFangError &&
      err.status === 502 && err.body === "partial" && err.cause === cause);
  }
});

test("workflow control parameters stay out of the input body", async () => {
  globalThis.fetch = async (url, opts) => {
    assert.equal(url, "http://example.test/api/workflows/id/run?wait=false&timeout_ms=0");
    assert.deepEqual(JSON.parse(opts.body), { input: "test" });
    return new Response("{}");
  };
  await new LibreFang("http://example.test").workflows.runWorkflow("id",
    { input: "test" }, { wait: false, timeout_ms: 0 });
});
