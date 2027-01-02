#!/usr/bin/env python3
"""Smoke test for scripts/codegen-sdks.py.

Runs against the real openapi.json and asserts a few invariants that have
historically regressed:
- SSE detection handles both content-type and operationId suffix.
- Query params on invoke_tool / list_agents flow into every SDK surface.
- Stream code uses buffered parsing (no bare chunk-split) and surfaces errors.

Run: python3 scripts/tests/test_codegen_sdks.py
"""
import importlib.util
import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "codegen-sdks.py"

def load_codegen_module():
    """Load the generator only when the standalone smoke test runs."""
    spec = importlib.util.spec_from_file_location("codegen_sdks", SCRIPT)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load generator module from {SCRIPT}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def assert_in(needle, haystack, label):
    if needle not in haystack:
        raise AssertionError(f"FAIL [{label}]: substring not found:\n  {needle!r}")


def assert_not_in(needle, haystack, label):
    if needle in haystack:
        raise AssertionError(f"FAIL [{label}]: forbidden substring present:\n  {needle!r}")


def assert_matches(pattern, haystack, label):
    if re.search(pattern, haystack) is None:
        raise AssertionError(f"FAIL [{label}]: pattern not found:\n  {pattern!r}")


def expect(condition, label):
    if not condition:
        raise AssertionError(f"FAIL [{label}]")


def check_error_translations():
    """Check actual API call sites even when every locale lacks the same key."""
    source = ROOT / "crates/librefang-api/src"
    pattern = re.compile(r'\.t(?:_args)?\(\s*"(api-error-[\w-]+)"')
    keys = set()
    for path in source.rglob("*.rs"):
        if "tests" in path.parts or path.stem.endswith("tests"):
            continue
        text = re.sub(r"(?m)^\s*//.*$", "", path.read_text(encoding="utf-8"))
        keys.update(pattern.findall(text))
    expect(keys, "no API translation keys found")
    locales = ROOT / "crates/librefang-types/locales"
    files = sorted(locales.glob("*/errors.ftl"))
    expect(locales / "en/errors.ftl" in files, "missing default error catalog")
    for path in files:
        declared = set(re.findall(r"(?m)^(api-error-[\w-]+)\s*=", path.read_text(encoding="utf-8")))
        missing = sorted(keys - declared)
        expect(not missing, f"{path}: missing error messages {missing}")


def main():
    check_error_translations()
    mod = load_codegen_module()
    spec = json.loads(mod.OPENAPI.read_text(encoding="utf-8"))
    tag_ops = mod.load_ops(spec)

    tool_matches = [
        operation
        for operations in tag_ops.values()
        for operation in operations
        if operation["op_id"] == "invoke_tool"
    ]
    expect(len(tool_matches) == 1, f"expected one invoke_tool operation, got {len(tool_matches)}")
    tools = tool_matches[0]
    expect("agent_id" in tools["query_params"], f"expected agent_id query param, got {tools['query_params']}")
    expect(tools["has_body"], "invoke_tool should have body")

    agents_list = next((o for o in tag_ops.get("agents", []) if o["op_id"] == "list_agents"), None)
    expect(agents_list is not None, "list_agents missing from agents operations")
    expect(
        set(agents_list["query_params"]) == {"q", "status", "limit", "offset", "sort", "order", "owner", "include_hands"},
        f"unexpected list_agents query params: {agents_list['query_params']}",
    )

    # Check the operation contract independently of generated method names.
    # Dropping an annotation used to leave every SDK consistently wrong.
    queries = {
        "clawhub_search": {"q", "limit"},
        "clawhub_browse": {"sort", "limit", "cursor"},
        "memory_query_relations": {"source", "relation", "target", "peer_id"},
        "auth_callback": {"code", "state", "error", "error_description"},
        "clawhub_cn_search": {"q", "limit"},
        "clawhub_cn_browse": {"sort", "limit", "cursor"},
        "skillhub_search": {"q", "limit"},
        "skillhub_browse": {"sort", "limit"},
        "task_queue_list_root": {"assigned_to", "status", "limit", "offset"},
        "task_queue_list": {"status", "limit", "offset"},
        "plugin_registry_search": {"q", "registry"},
        "get_agent_queue": {"session_id"},
        "context_engine_trace_history": {"hook", "limit", "failures_only", "plugin"},
        "create_registry_content": {"allow_overwrite"},
        "run_workflow": {"wait", "timeout_ms"},
        "get_agent_deliveries": {"limit"},
        "audit_recent": {"n"},
        "list_cron_jobs": {"agent_id"},
        "logs_stream": {"level", "filter"},
        "list_all_models": {"provider", "tier", "available"},
        "list_plugins": {"enabled", "has_errors"},
        "list_skills": {"category", "offset", "limit"},
    }
    operations = {op["op_id"]: op for ops in tag_ops.values() for op in ops}
    for name, required in queries.items():
        actual = set(operations[name]["query_params"])
        expect(required <= actual, f"{name} is missing query parameters: {required - actual}")

    stream_op = next((o for o in tag_ops.get("agents", []) if o["op_id"] == "send_message_stream"), None)
    expect(bool(stream_op and stream_op["is_stream"]), "send_message_stream not detected as stream")

    py = mod.gen_python(tag_ops)
    js = mod.gen_js(tag_ops)
    go = mod.gen_go(tag_ops)
    rs = mod.gen_rust(tag_ops)

    # The published declarations must follow the same resources and signatures as index.js.
    ts = mod.gen_ts(tag_ops, spec)
    declarations = ROOT / "sdk/javascript/index.d.ts"
    expect(ts == declarations.read_text(encoding="utf-8"), "regenerate sdk/javascript/index.d.ts")
    assert_in("spawnAgent(data: SpawnRequest): Promise<SpawnResponse>;", ts, "ts-spawn")
    assert_in("sendMessageStream(id: string, data: MessageRequest): AsyncGenerator<StreamEvent>;", ts, "ts-stream")
    assert_in("invokeTool(name: string, data: JsonObject, query?: { agent_id?: string })", ts, "ts-body-query")
    assert_in("uploadFile(id: string, body: RawBody, contentType: string)", ts, "ts-upload")
    assert_in("uploadAgentAvatar(id: string, body: RawBody, contentType?: string)", ts, "ts-avatar")
    assert_in("listProviders(): Promise<{ providers: JsonObject[]; total: number }>;", ts, "ts-list-envelope")
    assert_in("listUsers(): Promise<Array<UserView>>;", ts, "ts-bare-list")
    assert_in("getChannelQr(name: string): Promise<JsonObject | undefined>;", ts, "ts-optional-response")
    assert_in("deleteGroup(name: string): Promise<void>;", ts, "ts-empty-response")
    assert_in("memoryDelete(memory_id: string): Promise<void>;", ts, "ts-memory-delete")
    assert_in("silent?: boolean;", ts, "ts-silent-reply")
    assert_in("memorySearch(query: { q: string; level?: string; limit?: number })", ts, "ts-default-limit")
    assert_not_in("export class AgentsResource", ts, "ts-no-resource-constructor")

    assert_in("exportPlugin(name: string): Promise<Uint8Array>;", ts, "ts-plugin-archive")
    assert_in("clawhubBrowse(query?: { sort?: string; limit?: number; cursor?: string })", ts, "browse")
    assert_in("clawhubSearch(query: { q: string; limit?: number })", ts, "search")
    for name in ("clawhub_browse", "clawhub_search", "memory_query_relations", "auth_callback"):
        assert_in(f"pub async fn {name}(", rs, f"rust-legacy-{name}")
        assert_in(f"pub async fn {name}_with_query(", rs, f"rust-options-{name}")

    # DELETE can have a required JSON body. Ordinary DELETE routes stay bodyless.
    deletes = {o["op_id"] for ops in tag_ops.values() for o in ops if o["http"] == "DELETE" and o["has_body"]}
    expect(deletes == {"bulk_delete_agents"}, f"unexpected DELETE bodies: {deletes}")
    assert_in("bulkDeleteAgents(data: BulkAgentIdsRequest)", ts, "ts-bulk-delete")
    assert_in("def bulk_delete_agents(self, **data)", py, "python-bulk-delete")
    assert_in("BulkDeleteAgents(data map[string]interface{})", go, "go-bulk-delete")
    assert_in("pub async fn bulk_delete_agents(&self, data: Value)", rs, "rust-bulk-delete")

    # invoke_tool signatures across SDKs
    assert_matches(r"def\s+invoke_tool\(\s*self,\s*name:\s*str,\s*agent_id:", py, "python-invoke_tool-sig")
    assert_matches(r"async\s+invokeTool\(\s*name,\s*data,\s*query\s*\)", js, "js-invoke_tool-sig")
    assert_matches(r"InvokeTool\(\s*name\s+string,\s*data\s+map\[string\]interface\{\},\s*query\s+map\[string\]string\s*\)", go, "go-invoke_tool-sig")
    assert_matches(r"pub\s+async\s+fn\s+invoke_tool\(\s*&self,\s*name:\s*&str,\s*data:\s*Value,\s*agent_id:\s*Option<&str>\s*\)", rs, "rust-invoke_tool-sig")
    assert_in('#[tokio::main(flavor = "current_thread")]', rs, "rust-doc-current-thread-runtime")
    assert_in("Self::with_client(base_url, client)", rs, "rust-default-client-delegation")
    assert_in(".connect_timeout(DEFAULT_CONNECT_TIMEOUT)", rs, "rust-default-client-connect-timeout")
    assert_in("pub fn with_client(base_url: impl Into<String>, client: Client) -> Self", rs, "rust-custom-client-constructor")

    # Raw-body endpoints. Every SDK's default request path sends
    # `Content-Type: application/json`, so an operation whose requestBody
    # declares only a non-JSON type must not be emitted through it — the
    # handler rejects the content type before it ever reads the body, making
    # the generated method a 400 in every case.
    raw_ops = [
        operation
        for operations in tag_ops.values()
        for operation in operations
        if operation["raw_body_ct"]
    ]
    expect(
        {o["op_id"]: o["raw_body_ct"] for o in raw_ops}
        == {
            "post_agent_template_toml": "text/plain",
            "put_agent_template_toml": "text/plain",
            "put_document": "application/octet-stream",
            "transcribe_audio": "audio/webm",
            "upload_agent_avatar": "application/octet-stream",
            "upload_file": "application/octet-stream",
            "upload_user_avatar": "application/octet-stream",
        },
        f"unexpected raw-body operations: {[(o['op_id'], o['raw_body_ct']) for o in raw_ops]}",
    )
    expect(
        all(not o["has_body"] for o in raw_ops),
        "a raw-body operation must not also take the JSON body path",
    )

    assert_matches(
        r'def\s+transcribe_audio\(\s*self,\s*body:\s*bytes,\s*content_type:\s*str\s*=\s*"audio/webm"\s*\)',
        py,
        "python-transcribe-raw-sig",
    )
    assert_in('self._c._request("POST", "/api/media/transcribe", body, content_type=content_type)', py, "python-transcribe-raw-call")
    assert_matches(r"async\s+transcribeAudio\(\s*body,\s*contentType\s*\)", js, "js-transcribe-raw-sig")
    assert_matches(
        r"TranscribeAudio\(\s*body\s+\[\]byte,\s*contentType\s+string\s*\)",
        go,
        "go-transcribe-raw-sig",
    )
    assert_in("func (c *Client) requestRaw(", go, "go-raw-request-helper")
    assert_matches(
        r"pub\s+async\s+fn\s+transcribe_audio\(\s*&self,\s*body:\s*Vec<u8>,\s*content_type:\s*Option<&str>,?\s*\)",
        rs,
        "rust-transcribe-raw-sig",
    )
    assert_in("async fn do_req_raw(", rs, "rust-raw-request-helper")
    # The upload endpoint has the same shape and had the same defect; it also
    # keeps its path parameter ahead of the body.
    assert_matches(r"async\s+uploadFile\(\s*id,\s*body,\s*contentType\s*\)", js, "js-upload-raw-sig")

    # Stream correctness
    assert_in("bufio.NewReaderSize", go, "go-bufio-reader")
    assert_not_in('strings.Split(string(buf[:n])', go, "go-no-bare-split")
    assert_in("Vec<u8>", rs, "rust-byte-buffer")
    assert_not_in("from_utf8_lossy(&chunk)", rs, "rust-no-lossy-chunk")
    assert_in('"status": status', rs, "rust-error-event-status")
    assert_in(".timeout(DEFAULT_REQUEST_TIMEOUT)", rs, "rust-request-timeout")
    assert_in("mpsc::channel(STREAM_CHANNEL_CAPACITY)", rs, "rust-bounded-stream-channel")
    assert_not_in("mpsc::unbounded_channel()", rs, "rust-no-unbounded-stream-channel")
    expect(rs.count("_ = tx.closed() => return") == 3, "all stream network waits must cancel on receiver drop")
    assert_in("Some(Err(e)) => {", rs, "rust-stream-result-loop")
    assert_in(".path_segments_mut()", rs, "rust-url-segment-builder")
    assert_in('&["api", "agents", id]', rs, "rust-borrowed-path-segments")
    assert_in('id.to_string(),', rs, "rust-owned-stream-path-segment")
    assert_not_in('format!("/api/', rs, "rust-no-raw-path-formatting")
    assert_in('"error": format!("stream error: {}", e)', rs, "rust-stream-transport-error")
    assert_not_in("while let Some(Ok(chunk))", rs, "rust-no-silent-stream-error")
    assert_in('"status": resp.StatusCode', go, "go-error-event-status")
    assert_in("decoder.line.is_empty() || decoder.finish_line(&tx).await", rs, "rust-flush-trailing-sse-line")
    assert_in('line.strip_prefix("data:")', rs, "rust-parse-trailing-sse-line")
    assert_in(
        'invalid utf-8 in SSE line at byte {}", e.valid_up_to())',
        rs,
        "rust-trailing-sse-flush-reports-invalid-utf8",
    )
    assert_in("DEFAULT_TIMEOUT = 30.0", py, "python-default-timeout")
    expect(py.count("urlopen(req, timeout=self.timeout)") == 2, "both Python request paths must use configured timeout")
    # A stalled body read (timeout mid-stream, after urlopen() already succeeded) must be wrapped the same as a timeout during connection setup — not just the initial urlopen() call inside _stream.
    expect(py.count('raise LibreFangError(f"Request timed out after {self.timeout}s") from e') == 3, "all Python timeout paths must wrap consistently")
    assert_in('"error": fmt.Sprintf("new request: %v", err)', go, "go-stream-request-error")
    assert_not_in("req, _ := http.NewRequest", go, "go-no-discarded-stream-request-error")
    assert_in('buffer = b""', py, "python-byte-buffer")
    assert_in('lines = buffer.split(b"\\n")', py, "python-byte-line-split")
    # `.removesuffix("\r")`, not `.strip()`: an SSE `data:` value carries significant leading and
    # trailing whitespace, and #7203 changed the generator to trim only the CR of a CRLF line
    # ending. A `.strip()` here would silently corrupt multiline event payloads.
    assert_in('line = raw_line.decode("utf-8-sig" if first_line else "utf-8")', py, "python-decode-complete-line")
    assert_not_in("line = line.decode().strip()", py, "python-no-whitespace-eating-decode")
    assert_not_in("buffer += chunk.decode()", py, "python-no-per-chunk-decode")
    assert_in('"error": fmt.Sprintf("marshal: %v", err)', go, "go-stream-marshal-error")
    assert_not_in("b, _ := json.Marshal(body)", go, "go-no-discarded-stream-marshal-error")
    assert_in("from urllib.error import HTTPError, URLError", py, "python-urlerror-import")
    expect(py.count("except URLError as e:") == 2, "both Python request paths must wrap connection failures")
    assert_in("active_error = sys.exc_info()[0] is not None", py, "python-stream-close-finally")
    assert_in("if buffer:", py, "python-flush-trailing-sse-line")
    assert_in('line = buffer.decode("utf-8-sig" if first_line else "utf-8")', py, "python-parse-trailing-sse-line")
    expect(
        py.count('line = raw_line.decode("utf-8-sig" if first_line else "utf-8")')
        + py.count('line = buffer.decode("utf-8-sig" if first_line else "utf-8")')
        == 2,
        "trailing SSE flush must decode strictly, matching per-line decode",
    )
    assert_in("pending += decoder.decode();", js, "js-flush-sse-decoder")
    assert_in("if (pending) yield pending;", js, "js-flush-trailing-sse-line")
    assert_in('const data = fields.join("\\n");', js, "js-join-sse-fields")

    # SSE line-size cap
    assert_in("MAX_SSE_LINE", rs, "rust-max-sse")
    assert_in("maxSSELine", go, "go-max-sse")

    # Raw (non-JSON) request bodies (#8028): `put_agent_template_toml` and
    # `upload_file` declare a `text/plain` / `application/octet-stream`
    # requestBody, not `application/json`. Every generated caller must send
    # the string/bytes it was given as-is — JSON-encoding it produces a body
    # the server's extractor can't parse, so every call answered 400 no
    # matter what the caller passed.
    #
    # The names below are the shared raw-body support that landed on main: the
    # op dict keys the content type as `raw_body_ct`, and a caller takes bytes
    # plus an optional content type. This block first spelled its own parallel
    # support `raw_content_type` with `str` bodies; the merge that brought in
    # the shared version replaced the generator half and left these assertions
    # on the old spelling. What they check is unchanged — a raw-body caller
    # must not be routed through the JSON path, which `content_type` selects.
    toml_put = next(
        o for o in tag_ops.get("system", []) if o["op_id"] == "put_agent_template_toml"
    )
    expect(toml_put["raw_body_ct"] == "text/plain", "put_agent_template_toml raw content type")
    upload = next(o for o in tag_ops.get("agents", []) if o["op_id"] == "upload_file")
    expect(
        upload["raw_body_ct"] == "application/octet-stream",
        "upload_file raw content type",
    )
    # A JSON endpoint must not be swept into the raw-body path.
    expect(tools["raw_body_ct"] == "", "invoke_tool must stay JSON-encoded")

    assert_in(
        'def put_agent_template_toml(self, name: str, body: bytes, content_type: str = "text/plain"):',
        py,
        "python-toml-raw-body-sig",
    )
    assert_in(
        'self._c._request("PUT", f"/api/templates/{quote(str(name), safe=\'\')}/toml", body, content_type=content_type)',
        py,
        "python-toml-raw-body-call",
    )
    assert_in(
        'def upload_file(self, id: str, body: bytes, content_type: str):',
        py,
        "python-upload-raw-body-sig",
    )
    assert_not_in("def put_agent_template_toml(self, name: str, **data)", py, "python-toml-no-dict-body")

    assert_in("async putAgentTemplateToml(name, body, contentType) {", js, "js-toml-raw-body-sig")
    assert_in('body, undefined, contentType || "text/plain"', js, "js-toml-raw-body-call")

    assert_in(
        "func (r *SystemResource) PutAgentTemplateToml(name string, body []byte, contentType string)",
        go,
        "go-toml-raw-body-sig",
    )
    assert_in('r.client.requestRaw("PUT"', go, "go-toml-raw-body-call")

    assert_in(
        "pub async fn put_agent_template_toml(&self, name: &str, body: Vec<u8>, content_type: Option<&str>)",
        rs,
        "rust-toml-raw-body-sig",
    )
    assert_in("do_req_raw(", rs, "rust-toml-raw-body-call")

    # Path parameters are percent-encoded as one segment, and Python booleans reach the query string as `true` / `false`.
    assert_in('f"/api/memory/agents/{quote(str(id), safe=\'\')}/kv/{quote(str(key), safe=\'\')}"', py, "python-path-param-encoded")
    assert_in("from urllib.parse import quote, urlencode", py, "python-quote-import")
    assert_in('("true" if v else "false") if isinstance(v, bool) else v', py, "python-bool-query")
    assert_in("/api/memory/agents/${encodeURIComponent(String(id))}/kv/${encodeURIComponent(String(key))}", js, "js-path-param-encoded")
    assert_in('fmt.Sprintf("/api/memory/agents/%s/kv/%s", url.PathEscape(id), url.PathEscape(key))', go, "go-path-param-encoded")

    # Reserved-word escape works
    expect(mod._py_safe("class") == "class_", "Python reserved-word escape")
    expect(mod._rust_safe("type") == "type_", "Rust reserved-word escape")
    expect(
        mod._rust_path_segments("/api/agents/{id}", owned=False)
        == '&["api", "agents", id]',
        "borrowed Rust path segments",
    )
    expect(
        mod._rust_path_segments("/api/agents/{id}", owned=True)
        == 'vec!["api".to_string(), "agents".to_string(), id.to_string()]',
        "owned Rust path segments",
    )

    print(f"OK — {sum(len(v) for v in tag_ops.values())} ops across {len(tag_ops)} tags")


if __name__ == "__main__":
    main()
