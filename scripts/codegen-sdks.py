#!/usr/bin/env python3
"""
codegen-sdks: generates Python, JS (including TypeScript declarations), Go, and Rust SDKs from openapi.json.

Usage:
    python3 scripts/codegen-sdks.py           # regenerate all SDKs
    python3 scripts/codegen-sdks.py --dry-run # print diffs, don't write
"""
import json
import sys
import re
import shutil
import subprocess
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).parent.parent
OPENAPI = ROOT / "openapi.json"

# Tags to skip entirely (OpenAI compat endpoints — not part of our public SDK)
SKIP_TAGS = {"openai"}

# Paths that don't start with /api/ are skipped (well-known, a2a server-side, etc.)
API_PREFIX = "/api/"


# ── helpers ──────────────────────────────────────────────────────────────────

def _path_params(path: str) -> list:
    return re.findall(r"\{(\w+)\}", path)

def _tag_attr(tag: str) -> str:
    """'proactive-memory' → 'proactive_memory'"""
    return tag.replace("-", "_")

def _tag_pascal(tag: str) -> str:
    """'proactive-memory' or 'auto_dream' → 'ProactiveMemory' / 'AutoDream'"""
    return "".join(p.title() for p in re.split(r"[-_]", tag))

def _op_camel(op_id: str) -> str:
    """'list_agent_sessions' → 'listAgentSessions'"""
    parts = op_id.split("_")
    return parts[0] + "".join(p.title() for p in parts[1:])

def _op_pascal(op_id: str) -> str:
    """'list_agent_sessions' → 'ListAgentSessions'"""
    return "".join(p.title() for p in op_id.split("_"))

def _is_stream(op: dict) -> bool:
    for _, resp in op.get("responses", {}).items():
        for ct in resp.get("content", {}):
            if "event-stream" in ct:
                return True
    # Fallback: operationId or path ending in /stream
    op_id = op.get("operationId", "")
    return op_id.endswith("_stream") or op_id.endswith("stream")

_BODY_METHODS = ("post", "put", "patch", "delete")

def _has_body(op: dict, method: str) -> bool:
    return method in _BODY_METHODS and bool(op.get("requestBody")) and not _raw_body_ct(op, method)

def _raw_body_ct(op: dict, method: str) -> str:
    """The declared content type when the request body is *not* JSON.

    Every SDK's default request path serialises with `json.dumps` and sends
    `Content-Type: application/json`, so a handler that reads the body as raw
    bytes and rejects a non-matching content type — `POST /api/media/transcribe`
    demands `audio/*`, `POST /api/agents/{id}/upload` requires a file MIME type —
    would otherwise get a shipped SDK method that returns 400 unconditionally.
    Returns "" for a JSON (or bodiless) operation.
    """
    if method not in _BODY_METHODS:
        return ""
    content = (op.get("requestBody") or {}).get("content", {})
    if not content or "application/json" in content:
        return ""
    return sorted(content)[0]

# Every path parameter is percent-encoded as one path segment, the contract the Rust SDK (`path_segments_mut`) and the dashboard (`encodeURIComponent`) already follow.
# A raw value containing `/`, `?`, `#`, `%` or a space — memory KV keys, model ids like `openrouter/deepseek/deepseek-chat`, backup filenames — would otherwise address a different route or leak into the query string.

def _py_path(path: str) -> str:
    """'/api/agents/{id}' → f-string body '/api/agents/{quote(str(id), safe="")}'"""
    return re.sub(r"\{(\w+)\}", r"{quote(str(\1), safe='')}", path)

def _go_path(path: str) -> str:
    """'/api/agents/{id}/sessions/{session_id}' → '/api/agents/%s/sessions/%s' (arguments are wrapped in `url.PathEscape` by the caller)"""
    return re.sub(r"\{[^}]+\}", "%s", path)

def _js_path(path: str) -> str:
    """'/api/agents/{id}' → template literal body '/api/agents/${encodeURIComponent(String(id))}'"""
    return re.sub(r"\{(\w+)\}", r"${encodeURIComponent(String(\1))}", path)

# Reserved identifiers by language — append trailing underscore to avoid collisions.
_PY_RESERVED = {"class", "from", "import", "return", "lambda", "global", "None", "True", "False",
                "and", "or", "not", "if", "else", "for", "while", "pass", "yield", "def"}
_RUST_RESERVED = {"type", "match", "move", "mod", "ref", "trait", "impl", "use", "let",
                  "self", "Self", "super", "crate", "fn", "if", "else", "for", "while",
                  "loop", "return", "struct", "enum", "const", "static", "unsafe", "async",
                  "await", "dyn", "where", "true", "false", "as", "in", "box", "pub"}

def _py_safe(name: str) -> str:
    return name + "_" if name in _PY_RESERVED else name

def _rust_safe(name: str) -> str:
    return name + "_" if name in _RUST_RESERVED else name


# ── load operations ───────────────────────────────────────────────────────────

def _query_params(op: dict) -> list:
    """Extract ?name=... query parameter names from an operation."""
    return [p["name"] for p in op.get("parameters", []) if p.get("in") == "query"]


# Preserve the positional signatures shipped before these queries were
# documented. Go clients with an existing query map already accept new keys.
_PREVIOUS_QUERY_COUNTS = {
    "list_agents": 6,
    "clawhub_search": 1,
    "memory_query_relations": 3,
    "auth_callback": 0,
    "list_all_models": 0,
    "list_cron_jobs": 0,
    "audit_recent": 0,
    "list_skills": 0,
    "list_plugins": 0,
    "get_agent_deliveries": 0,
    "run_workflow": 0,
    "logs_stream": 0,
}


def load_ops(data=None) -> dict:
    if data is None:
        data = json.loads(OPENAPI.read_text(encoding="utf-8"))
    tag_ops: dict = defaultdict(list)
    seen: set = set()

    for path, methods in sorted(data["paths"].items()):
        if not path.startswith(API_PREFIX):
            continue
        for method, op in methods.items():
            if method not in ("get", "post", "put", "patch", "delete"):
                continue
            op_id = op.get("operationId", "")
            if not op_id:
                continue
            if op_id in seen:
                print(f"warning: duplicate operationId '{op_id}' at {method.upper()} {path} — skipped", file=sys.stderr)
                continue
            seen.add(op_id)

            for tag in op.get("tags", ["system"]):
                if tag in SKIP_TAGS:
                    continue
                tag_ops[tag].append({
                    "http": method.upper(),
                    "path": path,
                    "op_id": op_id,
                    "params": _path_params(path),
                    "query_params": _query_params(op),
                    "has_body": _has_body(op, method),
                    "raw_body_ct": _raw_body_ct(op, method),
                    # For attachments the spec describes the raw encoding, but
                    # the handler rejects application/octet-stream as a MIME type.
                    "requires_content_type": op_id == "upload_file",
                    "is_stream": _is_stream(op),
                })
    return dict(tag_ops)


# Download operations preserve the original bytes, including uploads that
# happen to be JSON. The declared MIME type alone cannot identify serve_upload.
_DOWNLOAD_OPS = {"export_plugin", "serve_agent_avatar", "serve_my_avatar", "serve_user_avatar", "serve_upload"}


# ── Python generator ──────────────────────────────────────────────────────────

_PY_STATIC = '''\
"""
LibreFang Python Client — AUTO-GENERATED from openapi.json.
Do not edit manually. Run: python3 scripts/codegen-sdks.py

Usage:
    from librefang import Client

    client = Client("http://localhost:4545")
    agents = client.agents.list_agents()

    for event in client.agents.send_message_stream(agent_id, message="Hello"):
        if event.get("content"):
            print(event["content"], end="", flush=True)
"""

import json
import socket
import sys
from http.client import HTTPException
from typing import Any, Dict, Generator, Optional
from urllib.request import urlopen, Request
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlencode

DEFAULT_TIMEOUT = 30.0


class LibreFangError(Exception):
    def __init__(self, message: str, status: int = 0, body: str = ""):
        super().__init__(message)
        self.status = status
        self.body = body


def _raise_http_error(error: HTTPError):
    try:
        body = error.read() if error.fp else b""
    except (HTTPException, OSError) as cause:
        partial = getattr(cause, "partial", b"").decode("utf-8", errors="replace")
        raise LibreFangError(f"HTTP {error.code}: {partial} (body read failed: {cause})", error.code, partial) from cause
    finally:
        error.close()
    text = body.decode("utf-8", errors="replace")
    raise LibreFangError(f"HTTP {error.code}: {text}", error.code, text) from error


class _Resource:
    def __init__(self, client: "LibreFang"):
        self._c = client


class LibreFang:
    """LibreFang REST API client. Zero dependencies — uses only stdlib urllib."""

    def __init__(self, base_url: str, headers: Optional[Dict[str, str]] = None, timeout: float = DEFAULT_TIMEOUT):
        self.base_url = base_url.rstrip("/")
        self.timeout = timeout
        self._headers = {"Content-Type": "application/json"}
        if headers:
            self._headers.update(headers)
{resource_init}
    def _request(self, method: str, path: str, body: Any = None, query: Optional[Dict[str, Any]] = None, content_type: Optional[str] = None, *, binary: bool = False) -> Any:
        """Send a request. `content_type` sends `body` as raw bytes instead of JSON."""
        url = self.base_url + path
        if query:
            # serde on the server accepts only `true` / `false`; `urlencode` would send Python's `True` / `False`.
            filtered = {k: (("true" if v else "false") if isinstance(v, bool) else v) for k, v in query.items() if v is not None}
            if filtered:
                url += ("&" if "?" in url else "?") + urlencode(filtered, doseq=True)
        headers = self._headers
        if content_type is not None:
            data = bytes(body) if body is not None else None
            headers = dict(headers)
            headers["Content-Type"] = content_type
        else:
            data = json.dumps(body).encode() if body is not None else None
        req = Request(url, data=data, headers=headers, method=method)
        try:
            with urlopen(req, timeout=self.timeout) as resp:
                if binary:
                    return resp.read()
                if getattr(resp, "status", None) == 204:
                    return None
                ct = resp.headers.get("content-type", "")
                text = resp.read().decode()
                if "application/json" in ct:
                    return json.loads(text)
                return text
        except HTTPError as e:
            _raise_http_error(e)
        except socket.timeout as e:
            raise LibreFangError(f"Request timed out after {self.timeout}s") from e
        except URLError as e:
            raise LibreFangError(f"Connection error: {e.reason}") from e

    def _stream(self, method: str, path: str, body: Any = None, query: Optional[Dict[str, Any]] = None) -> Generator[Dict, None, None]:
        """SSE streaming — yields parsed JSON events."""
        url = self.base_url + path
        if query:
            # serde on the server accepts only `true` / `false`; `urlencode` would send Python's `True` / `False`.
            filtered = {k: (("true" if v else "false") if isinstance(v, bool) else v) for k, v in query.items() if v is not None}
            if filtered:
                url += ("&" if "?" in url else "?") + urlencode(filtered, doseq=True)
        data = json.dumps(body).encode() if body is not None else None
        headers = dict(self._headers)
        headers["Accept"] = "text/event-stream"
        req = Request(url, data=data, headers=headers, method=method)
        try:
            resp = urlopen(req, timeout=self.timeout)
        except HTTPError as e:
            _raise_http_error(e)
        except socket.timeout as e:
            raise LibreFangError(f"Request timed out after {self.timeout}s") from e
        except URLError as e:
            raise LibreFangError(f"Connection error: {e.reason}") from e

        try:
            # HTTPResponse.read(n) can wait for further HTTP chunks to fill n
            # bytes. Deliver each available SSE chunk without waiting for EOF.
            read_chunk = getattr(resp, "read1", resp.read)
            buffer = b""
            data_lines = []
            first_line = True
            after_cr = False
            while True:
                chunk = read_chunk(4096)
                if not chunk:
                    # HTTPResponse.read1() may silently return a short EOF.
                    if getattr(resp, "length", None):
                        raise LibreFangError("Stream ended before Content-Length bytes arrived")
                    break
                if after_cr and chunk.startswith(b"\\n"):
                    chunk = chunk[1:]
                after_cr = chunk.endswith(b"\\r")
                buffer += chunk.replace(b"\\r\\n", b"\\n").replace(b"\\r", b"\\n")
                lines = buffer.split(b"\\n")
                buffer = lines.pop()
                for raw_line in lines:
                    line = raw_line.decode("utf-8-sig" if first_line else "utf-8")
                    first_line = False
                    if not line:
                        if not data_lines:
                            continue
                        data_str = "\\n".join(data_lines)
                        data_lines.clear()
                        if data_str == "[DONE]":
                            return
                        try:
                            yield json.loads(data_str)
                        except json.JSONDecodeError:
                            yield {"raw": data_str}
                    elif line.startswith("data:"):
                        value = line[5:]
                        if value.startswith(" "):
                            value = value[1:]
                        data_lines.append(value)
            # A clean EOF can arrive without a trailing newline, leaving the last event in the buffer.
            # Parse it here rather than dropping it; the loop above only fires on a newline.
            if buffer:
                line = buffer.decode("utf-8-sig" if first_line else "utf-8")
                if line.startswith("data:"):
                    value = line[5:]
                    if value.startswith(" "):
                        value = value[1:]
                    data_lines.append(value)
            if data_lines:
                data_str = "\\n".join(data_lines)
                if data_str != "[DONE]":
                    try:
                        yield json.loads(data_str)
                    except json.JSONDecodeError:
                        yield {"raw": data_str}
        except socket.timeout as e:
            raise LibreFangError(f"Request timed out after {self.timeout}s") from e
        except HTTPException as e:
            raise LibreFangError(f"Stream read failed: {e}") from e
        finally:
            active_error = sys.exc_info()[0] is not None
            try:
                resp.close()
            except Exception:
                if not active_error:
                    raise

'''


def gen_python(tag_ops: dict) -> str:
    tags = sorted(tag_ops)
    init_lines = []
    for tag in tags:
        attr = _tag_attr(tag)
        cls = f"_{_tag_pascal(tag)}Resource"
        init_lines.append(f"        self.{attr} = {cls}(self)")
    resource_init = "\n".join(init_lines) + "\n\n"

    out = _PY_STATIC.replace("{resource_init}", resource_init)

    for tag in tags:
        ops = tag_ops[tag]
        cls = f"_{_tag_pascal(tag)}Resource"
        dashes = "─" * max(1, 50 - len(tag))
        out += f"\n# ── {_tag_pascal(tag)} Resource {dashes}\n\n"
        out += f"class {cls}(_Resource):\n"

        for op in ops:
            op_id = op["op_id"]
            params = op["params"]
            query_params = op["query_params"]
            has_body = op["has_body"]
            is_stream = op["is_stream"]
            http = op["http"]
            path = op["path"]

            raw_ct = op["raw_body_ct"]

            # The PUT path identifies the existing record. The required JSON
            # field "name" can independently specify its new name.
            rename = op_id in ("update_user", "update_group")
            if rename:
                path = path.replace("{name}", "{current_name}")
                sig_parts = ["self", "current_name: Optional[str] = None"]
            else:
                sig_parts = ["self"] + [f"{p}: str" for p in params]
            if raw_ct:
                sig_parts.append("body: bytes")
                sig_parts.append("content_type: str" if op["requires_content_type"] else f'content_type: str = "{raw_ct}"')
            if op_id == "clawhub_browse":
                # Older clients took a positional q which the handler ignored.
                # Do not reinterpret that argument as a sort order.
                sig_parts.extend(["q: Any = None", "*"])
            for qp in query_params:
                sig_parts.append(f"{_py_safe(qp)}: Any = None")
            if has_body:
                sig_parts.append("**data")

            sig = ", ".join(sig_parts)
            path_expr = f'f"{_py_path(path)}"' if params else f'"{path}"'

            ret_type = " -> Generator[Dict, None, None]" if is_stream else ""

            if op_id in _DOWNLOAD_OPS:
                out += f"\n    def {op_id}({sig}) -> bytes:\n"
                out += f'        return self._c._request("{http}", {path_expr}, binary=True)\n'
                continue

            if raw_ct:
                out += f"\n    def {op_id}({sig}):\n"
                if op["requires_content_type"]:
                    out += '        mime = content_type.partition(";")[0].strip().lower() if isinstance(content_type, str) else ""\n'
                    out += '        if not mime or mime == "application/octet-stream":\n'
                    out += '            raise ValueError("Set content_type to the file MIME type, e.g. image/png")\n'
                out += f'        return self._c._request("{http}", {path_expr}, body, content_type=content_type)\n'
                continue

            body_arg = "data" if has_body else "None"
            if query_params:
                q_items = ", ".join(f'"{qp}": {_py_safe(qp)}' for qp in query_params)
                query_arg = f", query={{{q_items}}}"
            else:
                query_arg = ""

            out += f"\n    def {op_id}({sig}){ret_type}:\n"
            if rename:
                out += '        if current_name is None:\n'
                out += '            current_name = data.get("name")\n'
                out += '        if current_name is None:\n'
                out += '            raise TypeError("current_name or name is required")\n'
                out += '        data.setdefault("name", current_name)\n'
            call = "_stream" if is_stream else "_request"
            if has_body or query_params:
                out += f'        return self._c.{call}("{http}", {path_expr}, {body_arg}{query_arg})\n'
            else:
                out += f'        return self._c.{call}("{http}", {path_expr})\n'

        out += "\n"

    return out


# ── JavaScript generator ──────────────────────────────────────────────────────

_JS_STATIC = """\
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
    if (endedWithCR && text.startsWith("\\n")) text = text.slice(1);
    endedWithCR = text.endsWith("\\r");
    const lines = text.split(/\\r\\n|\\r|\\n/);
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
    this.baseUrl = baseUrl.replace(/\\/+$/, "");
    this._headers = Object.assign({ "Content-Type": "application/json" }, (opts && opts.headers) || {});
{resource_init}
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
        const data = fields.join("\\n");
        fields.length = 0;
        if (data === "[DONE]") return;
        let event;
        try { event = JSON.parse(data); } catch { event = { raw: data }; }
        yield event;
      }
    }
  }
}

"""


def _js_params(op: dict) -> list:
    """One positional argument order for the client and its declarations."""
    params = list(op["params"])
    if op["raw_body_ct"]:
        params.extend(("body", "contentType"))
    if op["has_body"]:
        params.append("data")
    if op["query_params"]:
        params.append("query")
    return params


def gen_js(tag_ops: dict) -> str:
    tags = sorted(tag_ops)
    init_lines = []
    for tag in tags:
        attr = _tag_attr(tag)
        cls = f"{_tag_pascal(tag)}Resource"
        init_lines.append(f"    this.{attr} = new {cls}(this);")
    resource_init = "\n".join(init_lines)

    out = _JS_STATIC.replace("{resource_init}", resource_init)

    for tag in tags:
        ops = tag_ops[tag]
        cls = f"{_tag_pascal(tag)}Resource"
        out += f"// ── {_tag_pascal(tag)} Resource\n\n"
        out += f"class {cls} {{\n"
        out += f"  constructor(client) {{ this._c = client; }}\n"

        for op in ops:
            op_id = op["op_id"]
            params = op["params"]
            query_params = op["query_params"]
            has_body = op["has_body"]
            is_stream = op["is_stream"]
            http = op["http"]
            path = op["path"]

            raw_ct = op["raw_body_ct"]

            js_method = _op_camel(op_id)
            sig = ", ".join(_js_params(op))

            path_expr = f"`{_js_path(path)}`" if params else f'"{path}"'

            if op_id in _DOWNLOAD_OPS:
                out += f"\n  async {js_method}({sig}) {{\n"
                out += f"    return this._c._download({path_expr});\n"
                out += "  }\n"
                continue

            if raw_ct:
                out += f"\n  async {js_method}({sig}) {{\n"
                if op["requires_content_type"]:
                    out += '    const mime = typeof contentType === "string" ? contentType.split(";", 1)[0].trim().toLowerCase() : "";\n'
                    out += '    if (!mime || mime === "application/octet-stream") {\n'
                    out += '      throw new TypeError("Set contentType to the file MIME type, e.g. image/png");\n'
                    out += '    }\n'
                ct = "contentType" if op["requires_content_type"] else f'contentType || "{raw_ct}"'
                out += f'    return this._c._request("{http}", {path_expr}, body, undefined, {ct});\n'
                out += "  }\n"
                continue
            body_arg = "data" if has_body else "undefined"
            query_arg = "query" if query_params else "undefined"
            call = "_stream" if is_stream else "_request"
            keyword = "async *" if is_stream else "async "
            invoke = "yield* " if is_stream else "return "

            if has_body or query_params:
                out += f'\n  {keyword}{js_method}({sig}) {{\n'
                out += f'    {invoke}this._c.{call}("{http}", {path_expr}, {body_arg}, {query_arg});\n'
                out += "  }\n"
            else:
                out += f'\n  {keyword}{js_method}({sig}) {{\n'
                out += f'    {invoke}this._c.{call}("{http}", {path_expr});\n'
                out += "  }\n"

        out += "}\n\n"

    out += "module.exports = { LibreFang, LibreFangError };\n"
    return out


# ── TypeScript declarations for the JavaScript client ─────────────────────────

_TS_HEADER = """\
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

"""


def _ts_type(schema: dict) -> str:
    """Render the schema forms used by the SDK. Leave unspecified data unknown."""
    if "$ref" in schema:
        return schema["$ref"].rsplit("/", 1)[-1]
    if "oneOf" in schema:
        return " | ".join(_ts_type(s) for s in schema["oneOf"])
    kind = schema.get("type")
    if isinstance(kind, list):
        return " | ".join(_ts_type({**schema, "type": t}) for t in kind)
    if kind == "array":
        return f'Array<{_ts_type(schema.get("items", {}))}>'
    if kind == "object":
        values = schema.get("additionalProperties")
        value = _ts_type(values) if isinstance(values, dict) else "unknown"
        return f"Record<string, {value}>"
    if kind == "integer":
        return "number"
    return kind if kind in ("number", "boolean", "string", "null") else "unknown"


def _ts_field(name: str, schema: dict, required: bool) -> str:
    key = name if name.isidentifier() else json.dumps(name)
    return f'{key}{"" if required else "?"}: {_ts_type(schema)}'


# These routes currently document only the inner Vec in OpenAPI. The handlers
# return objects. Apply this correction only while the schema is a bare array.
_TS_LIST_ENVELOPES = {
    "list_all_models": "{ models: JsonObject[]; total: number; available: number }",
    "list_providers": "{ providers: JsonObject[]; total: number }",
    "pairing_devices": "{ devices: JsonObject[] }",
    "list_tools": "{ tools: JsonObject[]; total: number }",
    "audit_recent": "{ items: JsonObject[]; total: number; offset: number; limit: number; tip_hash: string }",
    "list_backups": "{ backups: JsonObject[]; total: number }",
    "list_bindings": "{ bindings: JsonObject[] }",
    "list_commands": "{ commands: JsonObject[] }",
    "list_agent_templates": "{ templates: JsonObject[]; total: number }",
    "list_cron_jobs": "{ jobs: JsonObject[]; total: number }",
    "list_workflow_templates": "{ templates: JsonObject[] }",
    "list_workflows": "{ items: JsonObject[]; total: number; offset: number; limit: number | null }",
}


def _ts_success_type(op_id: str, responses: dict) -> str:
    # The memory handlers return 204 on success despite documenting a 200 object.
    if op_id in ("memory_delete", "memory_reset_agent", "memory_clear_level"):
        return "void"
    payloads = []
    for status, response in responses.items():
        if not status.startswith("2") or status == "204":
            continue
        content = response.get("content", {})
        if "application/json" in content:
            schema = content["application/json"].get("schema", {})
            payload = _ts_type(schema)
            if schema.get("type") == "array":
                payload = _TS_LIST_ENVELOPES.get(op_id, payload)
        elif op_id == "list_agents":
            payload = "AgentPage"
        else:
            # _request reads non-JSON responses as text. Some routes omit content.
            payload = "string" if content else "unknown"
        if payload not in payloads:
            payloads.append(payload)
    if "unknown" in payloads:
        return "unknown"
    if "204" in responses:
        payloads.append("undefined" if payloads else "void")
    return " | ".join(payloads) or "unknown"


def _ts_method(op: dict, definition: dict) -> str:
    params = definition.get("parameters", [])
    args = {
        p["name"]: _ts_field(p["name"], p["schema"], True)
        for p in params if p["in"] == "path"
    }
    if op["raw_body_ct"]:
        args.update(body="body: RawBody", contentType="contentType: string" if op["requires_content_type"] else "contentType?: string")
    if op["has_body"]:
        body = definition["requestBody"]
        schema = body["content"]["application/json"].get("schema", {})
        args["data"] = _ts_field("data", schema, body.get("required", False))
    if op["query_params"]:
        query = [p for p in params if p["in"] == "query"]
        # MemorySearchQuery uses serde's default_limit when the client omits limit.
        if op["op_id"] in ("memory_search", "memory_search_agent"):
            query = [{**p, "required": False} if p["name"] == "limit" else p for p in query]
        fields = [_ts_field(p["name"], p["schema"], p.get("required", False)) for p in query]
        optional = "" if any(p.get("required") for p in query) else "?"
        args["query"] = f'query{optional}: {{ {"; ".join(fields)} }}'
    signature = ", ".join(args[name] for name in _js_params(op))
    if op["is_stream"]:
        result = "AsyncGenerator<StreamEvent>"
    elif op["op_id"] in _DOWNLOAD_OPS:
        result = "Promise<Uint8Array>"
    else:
        payload = _ts_success_type(op["op_id"], definition["responses"])
        result = f"Promise<{payload}>"
    return f'  {_op_camel(op["op_id"])}({signature}): {result};'


def gen_ts(tag_ops: dict, spec: dict) -> str:
    lines = [_TS_HEADER.rstrip(), ""]
    for name, schema in sorted(spec["components"]["schemas"].items()):
        if schema.get("properties"):
            lines.append(f"export interface {name} {{")
            for key, field in schema["properties"].items():
                required = key in schema.get("required", [])
                lines.append(f"  {_ts_field(key, field, required)};")
            # Intentional silence is serialized separately in agents/messaging.rs.
            if name == "MessageResponse" and "silent" not in schema["properties"]:
                lines.append("  silent?: boolean;")
            lines.append("}")
        else:
            lines.append(f"export type {name} = {_ts_type(schema)};")
        lines.append("")

    lines.extend([
        "export class LibreFang {",
        "  baseUrl: string;",
        "  constructor(baseUrl: string, opts?: { headers?: Record<string, string> });",
    ])
    for tag in sorted(tag_ops):
        lines.append(f"  {_tag_attr(tag)}: {_tag_pascal(tag)}Resource;")
    lines.append("}")
    for tag in sorted(tag_ops):
        # Resource instances are properties, not exported JS constructors.
        lines.extend(["", f"export interface {_tag_pascal(tag)}Resource {{"])
        for op in tag_ops[tag]:
            definition = spec["paths"][op["path"]][op["http"].lower()]
            lines.append(_ts_method(op, definition))
        lines.append("}")
    return "\n".join(lines) + "\n"


# ── Go generator ──────────────────────────────────────────────────────────────

_GO_STATIC = '''\
/*
LibreFang Go SDK — AUTO-GENERATED from openapi.json.
Do not edit manually. Run: python3 scripts/codegen-sdks.py
*/
package librefang

import (
\t"bufio"
\t"bytes"
\t"encoding/json"
\t"fmt"
\t"io"
\t"net/http"
\t"net/url"
\t"strings"
)

// LibreFangError represents an API error.
type LibreFangError struct {
\tMessage string
\tStatus  int
\tBody    string
\tCause   error
}

func (e *LibreFangError) Unwrap() error { return e.Cause }

func (e *LibreFangError) Error() string {
\treturn fmt.Sprintf("HTTP %d: %s", e.Status, e.Message)
}

// Client is the LibreFang REST API client.
type Client struct {
\tBaseURL string
\tHeaders map[string]string
\tHTTP    *http.Client

{resource_fields}
}

// New creates a new LibreFang client.
func New(baseURL string) *Client {
\tbaseURL = strings.TrimSuffix(baseURL, "/")
\tc := &Client{
\t\tBaseURL: baseURL,
\t\tHeaders: map[string]string{"Content-Type": "application/json"},
\t\tHTTP:    &http.Client{},
\t}
{resource_init}
\treturn c
}

func (c *Client) withQuery(path string, query map[string]string) string {
\tif len(query) == 0 {
\t\treturn path
\t}
\tvals := url.Values{}
\tfor k, v := range query {
\t\tif v == "" {
\t\t\tcontinue
\t\t}
\t\tvals.Set(k, v)
\t}
\tq := vals.Encode()
\tif q == "" {
\t\treturn path
\t}
\tif strings.Contains(path, "?") {
\t\treturn path + "&" + q
\t}
\treturn path + "?" + q
}

func (c *Client) request(method, path string, body interface{}, query map[string]string) (interface{}, error) {
\tvar bodyBytes []byte
\tif body != nil {
\t\tb, err := json.Marshal(body)
\t\tif err != nil {
\t\t\treturn nil, fmt.Errorf("marshal: %w", err)
\t\t}
\t\tbodyBytes = b
\t}
\treturn c.do(method, c.withQuery(path, query), bodyBytes, "", false)
}

// requestRaw sends body verbatim under contentType, for endpoints that read
// the request body as bytes and reject application/json.
func (c *Client) requestRaw(method, path string, body []byte, contentType string) (interface{}, error) {
\treturn c.do(method, path, body, contentType, false)
}

func (c *Client) do(method, path string, bodyBytes []byte, contentType string, download bool) (interface{}, error) {
\turlStr := c.BaseURL + path
\treq, err := http.NewRequest(method, urlStr, bytes.NewReader(bodyBytes))
\tif err != nil {
\t\treturn nil, err
\t}
\tfor k, v := range c.Headers {
\t\treq.Header.Set(k, v)
\t}
\tif contentType != "" {
\t\treq.Header.Set("Content-Type", contentType)
\t}
\tresp, err := c.HTTP.Do(req)
\tif err != nil {
\t\treturn nil, err
\t}
\tdefer resp.Body.Close()
\trespBody, readErr := io.ReadAll(resp.Body)
\tif resp.StatusCode >= 400 {
\t\treturn nil, responseError(resp.StatusCode, respBody, readErr)
\t}
\tif readErr != nil {
\t\treturn nil, fmt.Errorf("read response: %w", readErr)
\t}
\tif download {
\t\treturn respBody, nil
\t}
\tvar arr []json.RawMessage
\tif err := json.Unmarshal(respBody, &arr); err == nil {
\t\treturn arr, nil
\t}
\tvar result map[string]interface{}
\tif err := json.Unmarshal(respBody, &result); err != nil {
\t\treturn string(respBody), nil
\t}
\treturn result, nil
}

func responseError(status int, data []byte, cause error) *LibreFangError {
\tmessage := string(data)
\tif cause != nil {
\t\tmessage += fmt.Sprintf(" (body read failed: %v)", cause)
\t}
\treturn &LibreFangError{Message: message, Status: status, Body: string(data), Cause: cause}
}

func (c *Client) stream(method, path string, body interface{}, query map[string]string) <-chan map[string]interface{} {
\tch := make(chan map[string]interface{})
\tgo func() {
\t\tdefer close(ch)
\t\turlStr := c.BaseURL + c.withQuery(path, query)
\t\tvar bodyBytes []byte
\t\tif body != nil {
\t\t\tb, err := json.Marshal(body)
\t\t\tif err != nil {
\t\t\t\tch <- map[string]interface{}{"error": fmt.Sprintf("marshal: %v", err), "status": 0}
\t\t\t\treturn
\t\t\t}
\t\t\tbodyBytes = b
\t\t}
\t\treq, err := http.NewRequest(method, urlStr, bytes.NewReader(bodyBytes))
\t\tif err != nil {
\t\t\tch <- map[string]interface{}{"error": fmt.Sprintf("new request: %v", err), "status": 0}
\t\t\treturn
\t\t}
\t\tfor k, v := range c.Headers {
\t\t\treq.Header.Set(k, v)
\t\t}
\t\treq.Header.Set("Accept", "text/event-stream")
\t\tresp, err := c.HTTP.Do(req)
\t\tif err != nil {
\t\t\tch <- map[string]interface{}{"error": err.Error(), "status": 0}
\t\t\treturn
\t\t}
\t\tdefer resp.Body.Close()
\t\tif resp.StatusCode >= 400 {
\t\t\tbody, readErr := io.ReadAll(resp.Body)
\t\t\tch <- map[string]interface{}{
\t\t\t\t"error":  responseError(resp.StatusCode, body, readErr).Error(),
\t\t\t\t"status": resp.StatusCode,
\t\t\t}
\t\t\treturn
\t\t}
\t\t// A blank line dispatches an SSE event. Never flush pending data
\t\t// on a transport failure, even if the partial JSON looks valid.
\t\tconst maxSSELine = 8 * 1024 * 1024
\t\treader := bufio.NewReaderSize(resp.Body, 64*1024)
\t\tvar line []byte
\t\tvar fields []string
\t\tsize := 0
\t\tdispatch := func() bool {
\t\t\tif len(fields) == 0 {
\t\t\t\treturn true
\t\t\t}
\t\t\tdata := strings.Join(fields, "\\n")
\t\t\tfields, size = nil, 0
\t\t\tif data == "[DONE]" {
\t\t\t\treturn false
\t\t\t}
\t\t\tvar event map[string]interface{}
\t\t\tif json.Unmarshal([]byte(data), &event) != nil {
\t\t\t\tevent = map[string]interface{}{"raw": data}
\t\t\t}
\t\t\tch <- event
\t\t\treturn true
\t\t}
\t\tfirst, afterCR := true, false
\t\tfor {
\t\t\tb, err := reader.ReadByte()
\t\t\tif err != nil && err != io.EOF {
\t\t\t\tch <- map[string]interface{}{"error": fmt.Sprintf("stream error: %v", err), "status": 0}
\t\t\t\treturn
\t\t\t}
\t\t\tif err == nil {
\t\t\t\tif afterCR && b == '\\n' {
\t\t\t\t\tafterCR = false
\t\t\t\t\tcontinue
\t\t\t\t}
\t\t\t\tafterCR = b == '\\r'
\t\t\t\tif !afterCR && b != '\\n' {
\t\t\t\t\tif len(line)+size >= maxSSELine {
\t\t\t\t\t\tch <- map[string]interface{}{"error": "SSE event too large", "status": 0}
\t\t\t\t\t\treturn
\t\t\t\t\t}
\t\t\t\t\tline = append(line, b)
\t\t\t\t\tcontinue
\t\t\t\t}
\t\t\t}
\t\t\ttext := string(line)
\t\t\tline = line[:0]
\t\t\tif first {
\t\t\t\ttext = strings.TrimPrefix(text, "\\uFEFF")
\t\t\t\tfirst = false
\t\t\t}
\t\t\tif text == "" {
\t\t\t\tif !dispatch() {
\t\t\t\t\treturn
\t\t\t\t}
\t\t\t} else if text == "data" || strings.HasPrefix(text, "data:") {
\t\t\t\t_, value, _ := strings.Cut(text, ":")
\t\t\t\tfields = append(fields, strings.TrimPrefix(value, " "))
\t\t\t\tsize += len(text) + 1
\t\t\t\t// Legacy streams delimit complete JSON objects with one newline.
\t\t\t\tif len(fields) == 1 && (fields[0] == "[DONE]" ||
\t\t\t\t\t(strings.HasPrefix(strings.TrimSpace(value), "{") && json.Valid([]byte(value)))) {
\t\t\t\t\tif !dispatch() {
\t\t\t\t\t\treturn
\t\t\t\t\t}
\t\t\t\t}
\t\t\t}
\t\t\tif err == io.EOF {
\t\t\t\tdispatch()
\t\t\t\treturn
\t\t\t}
\t\t}
\t}()
\treturn ch
}

// ToMap converts an interface{} to map[string]interface{}.
func ToMap(v interface{}) map[string]interface{} {
\tif m, ok := v.(map[string]interface{}); ok {
\t\treturn m
\t}
\treturn map[string]interface{}{}
}

// ToSlice converts an interface{} to []map[string]interface{}.
func ToSlice(v interface{}) []map[string]interface{} {
\tswitch t := v.(type) {
\tcase []json.RawMessage:
\t\tout := make([]map[string]interface{}, len(t))
\t\tfor i, raw := range t {
\t\t\tjson.Unmarshal(raw, &out[i])
\t\t}
\t\treturn out
\tcase []interface{}:
\t\tout := make([]map[string]interface{}, len(t))
\t\tfor i, a := range t {
\t\t\tif m, ok := a.(map[string]interface{}); ok {
\t\t\t\tout[i] = m
\t\t\t}
\t\t}
\t\treturn out
\t}
\treturn nil
}

'''


def gen_go(tag_ops: dict) -> str:
    tags = sorted(tag_ops)

    field_lines = []
    init_lines = []
    for tag in tags:
        attr = _tag_pascal(tag)
        cls = f"{_tag_pascal(tag)}Resource"
        field_lines.append(f"\t{attr} *{cls}")
        init_lines.append(f"\tc.{attr} = &{cls}{{client: c}}")

    resource_fields = "\n".join(field_lines)
    resource_init = "\n".join(f"\t{l}" for l in init_lines)

    out = _GO_STATIC.replace("{resource_fields}", resource_fields).replace("{resource_init}", resource_init)

    for tag in tags:
        ops = tag_ops[tag]
        cls = f"{_tag_pascal(tag)}Resource"
        out += f"// ── {_tag_pascal(tag)} Resource\n\n"
        out += f"type {cls} struct{{ client *Client }}\n\n"

        for op in ops:
            op_id = op["op_id"]
            params = op["params"]
            query_params = op["query_params"]
            has_body = op["has_body"]
            is_stream = op["is_stream"]
            http = op["http"]
            path = op["path"]

            raw_ct = op["raw_body_ct"]

            go_method = _op_pascal(op_id)
            go_params = [f"{p} string" for p in params]
            if raw_ct:
                go_params.append("body []byte")
                go_params.append("contentType string")
            if has_body:
                go_params.append("data map[string]interface{}")
            if query_params:
                go_params.append("query map[string]string")
            sig_args = ", ".join(go_params)

            go_path_fmt_str = _go_path(path)
            fmt_args = "".join(f", url.PathEscape({p})" for p in params)
            path_expr = f'fmt.Sprintf("{go_path_fmt_str}"{fmt_args})' if params else f'"{path}"'
            body_arg = "data" if has_body else "nil"
            query_arg = "query" if query_params else "nil"

            if op_id in _DOWNLOAD_OPS:
                out += f"func (r *{cls}) {go_method}({sig_args}) (interface{{}}, error) {{\n"
                out += f'\treturn r.client.do("{http}", {path_expr}, nil, "", true)\n'
                out += "}\n\n"
                continue

            if query_params and _PREVIOUS_QUERY_COUNTS.get(op_id) == 0:
                # Existing callers can keep omitting query options.
                legacy = ", ".join(go_params[:-1])
                args = ", ".join([p.split()[0] for p in go_params[:-1]] + ["nil"])
                result = "<-chan map[string]interface{}" if is_stream else "(interface{}, error)"
                out += f"func (r *{cls}) {go_method}({legacy}) {result} {{\n"
                out += f"\treturn r.{go_method}WithQuery({args})\n}}\n\n"
                go_method += "WithQuery"

            if raw_ct:
                if op["requires_content_type"]:
                    out += f"// {go_method} requires the file MIME type, e.g. image/png.\n"
                else:
                    out += f"// {go_method} sends a raw {raw_ct} body. An empty contentType defaults to it.\n"
                out += f"func (r *{cls}) {go_method}({sig_args}) (interface{{}}, error) {{\n"
                if op["requires_content_type"]:
                    out += '\tmime, _, _ := strings.Cut(contentType, ";")\n'
                    out += '\tmime = strings.TrimSpace(mime)\n'
                    out += '\tif mime == "" || strings.EqualFold(mime, "application/octet-stream") {\n'
                    out += '\t\treturn nil, fmt.Errorf("set contentType to the file MIME type, e.g. image/png")\n'
                else:
                    out += '\tif contentType == "" {\n'
                    out += f'\t\tcontentType = "{raw_ct}"\n'
                out += "\t}\n"
                out += f'\treturn r.client.requestRaw("{http}", {path_expr}, body, contentType)\n'
                out += "}\n\n"
                continue

            if is_stream:
                out += f"func (r *{cls}) {go_method}({sig_args}) <-chan map[string]interface{{}} {{\n"
                out += f'\treturn r.client.stream("{http}", {path_expr}, {body_arg}, {query_arg})\n'
                out += "}\n\n"
            else:
                out += f"func (r *{cls}) {go_method}({sig_args}) (interface{{}}, error) {{\n"
                out += f'\treturn r.client.request("{http}", {path_expr}, {body_arg}, {query_arg})\n'
                out += "}\n\n"

    return out


# ── Rust generator ────────────────────────────────────────────────────────────

_RUST_LIB_HEADER = """\
//! LibreFang Rust SDK — AUTO-GENERATED from openapi.json.
//! Do not edit manually. Run: python3 scripts/codegen-sdks.py
//!
//! # Usage
//!
//! ```rust,no_run
//! use librefang::LibreFang;
//!
//! #[tokio::main(flavor = "current_thread")]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let client = LibreFang::new("http://localhost:4545");
//!     let health = client.system.health().await?;
//!     println!("{:?}", health);
//!     Ok(())
//! }
//! ```

use futures::StreamExt;
use reqwest::Client;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum Error {
    #[error("HTTP {status}: {body}")]
    Api { status: u16, body: String },
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

fn build_url<'a>(
    client: &Client,
    base_url: &str,
    path_segments: impl IntoIterator<Item = &'a str>,
) -> Result<reqwest::Url> {
    let path_segments: Vec<&str> = path_segments.into_iter().collect();
    if let Some(segment) = path_segments
        .iter()
        .copied()
        .find(|segment| matches!(*segment, "." | ".."))
    {
        return Err(Error::Api {
            status: 0,
            body: format!("invalid path segment: {}", segment),
        });
    }
    let mut url = client.get(base_url).build()?.url().clone();
    url.set_query(None);
    url.set_fragment(None);
    let mut segments = url
        .path_segments_mut()
        .map_err(|_| Error::Api {
            status: 0,
            body: "base URL cannot contain path segments".to_string(),
        })?;
    segments.pop_if_empty();
    segments.extend(path_segments);
    drop(segments);
    Ok(url)
}

async fn do_req(
    client: &Client,
    base_url: &str,
    method: reqwest::Method,
    path_segments: &[&str],
    body: Option<Value>,
    query: &[(&str, Option<&str>)],
) -> Result<Value> {
    let url = build_url(client, base_url, path_segments.iter().copied())?;
    let req = client
        .request(method, url)
        .timeout(DEFAULT_REQUEST_TIMEOUT);
    let filtered: Vec<(&str, &str)> = query
        .iter()
        .filter_map(|(k, v)| v.map(|vv| (*k, vv)))
        .collect();
    let req = if filtered.is_empty() { req } else { req.query(&filtered) };
    let req = if let Some(b) = body { req.json(&b) } else { req };
    send_and_parse(req).await
}

/// Sends `body` verbatim under `content_type`, for endpoints that read the
/// request body as bytes and reject `application/json`.
async fn do_req_raw(
    client: &Client,
    base_url: &str,
    method: reqwest::Method,
    path_segments: &[&str],
    body: Vec<u8>,
    content_type: &str,
) -> Result<Value> {
    let url = build_url(client, base_url, path_segments.iter().copied())?;
    send_and_parse(
        client
            .request(method, url)
            .timeout(DEFAULT_REQUEST_TIMEOUT)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body),
    )
    .await
}

async fn error_body(mut response: reqwest::Response) -> String {
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
            Ok(None) => return String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) => return format!("{} (body read failed: {})", String::from_utf8_lossy(&bytes), error),
        }
    }
}

async fn checked_response(req: reqwest::RequestBuilder) -> Result<reqwest::Response> {
    let response = req.send().await?;
    let status = response.status();
    if !status.is_success() {
        return Err(Error::Api { status: status.as_u16(), body: error_body(response).await });
    }
    Ok(response)
}

async fn send_and_parse(req: reqwest::RequestBuilder) -> Result<Value> {
    let text = checked_response(req).await?.text().await?;
    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

async fn download(client: &Client, base_url: &str, path: &[&str]) -> Result<Vec<u8>> {
    let url = build_url(client, base_url, path.iter().copied())?;
    let response = checked_response(client.get(url).timeout(DEFAULT_REQUEST_TIMEOUT)).await?;
    Ok(response.bytes().await?.to_vec())
}

const MAX_SSE_LINE: usize = 8 * 1024 * 1024;

#[derive(Default)]
struct SseDecoder {
    line: Vec<u8>,
    data: String,
    after_cr: bool,
    started: bool,
}

impl SseDecoder {
    async fn push(&mut self, bytes: &[u8], tx: &tokio::sync::mpsc::Sender<Value>) -> bool {
        for &byte in bytes {
            if self.after_cr && byte == b'\\n' {
                self.after_cr = false;
                continue;
            }
            self.after_cr = byte == b'\\r';
            if self.after_cr || byte == b'\\n' {
                if !self.finish_line(tx).await { return false; }
            } else if self.line.len() + self.data.len() >= MAX_SSE_LINE {
                let _ = tx.send(serde_json::json!({"error": "SSE event too large", "status": 0})).await;
                return false;
            } else {
                self.line.push(byte);
            }
        }
        true
    }

    async fn finish_line(&mut self, tx: &tokio::sync::mpsc::Sender<Value>) -> bool {
        let line = match std::str::from_utf8(&self.line) {
            Ok(line) => line,
            Err(e) => {
                let _ = tx.send(serde_json::json!({
                    "error": format!("invalid utf-8 in SSE line at byte {}", e.valid_up_to()),
                    "status": 0,
                })).await;
                return false;
            }
        };
        let line = if self.started { line } else { line.strip_prefix('\\u{feff}').unwrap_or(line) };
        self.started = true;
        if line.is_empty() {
            self.line.clear();
            return self.dispatch(tx).await;
        }
        if let Some(value) = line.strip_prefix("data:").or_else(|| (line == "data").then_some("")) {
            let value = value.strip_prefix(' ').unwrap_or(value);
            // Older endpoints frame each complete JSON object with a single
            // newline. Partial objects and plain text still need SSE joining.
            if self.data.is_empty() {
                if value == "[DONE]" { return false; }
                if let Ok(event @ Value::Object(_)) = serde_json::from_str::<Value>(value) {
                    self.line.clear();
                    return tx.send(event).await.is_ok();
                }
            }
            self.data.push_str(value);
            self.data.push('\\n');
        }
        self.line.clear();
        true
    }

    async fn dispatch(&mut self, tx: &tokio::sync::mpsc::Sender<Value>) -> bool {
        if self.data.is_empty() { return true; }
        self.data.pop();
        let data = std::mem::take(&mut self.data);
        if data == "[DONE]" { return false; }
        let event = serde_json::from_str::<Value>(&data)
            .unwrap_or_else(|_| serde_json::json!({"raw": data}));
        tx.send(event).await.is_ok()
    }
}

fn do_stream(
    client: Client,
    base_url: String,
    path_segments: Vec<String>,
    method: reqwest::Method,
    body: Option<Value>,
    query: Vec<(String, Option<String>)>,
) -> tokio::sync::mpsc::Receiver<Value> {
    const STREAM_CHANNEL_CAPACITY: usize = 256;
    let (tx, rx) = tokio::sync::mpsc::channel(STREAM_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        let url = match build_url(&client, &base_url, path_segments.iter().map(String::as_str)) {
            Ok(url) => url,
            Err(e) => {
                let error = match e {
                    Error::Api { status: 0, body } => body,
                    other => other.to_string(),
                };
                let _ = tx.send(serde_json::json!({
                    "error": error,
                    "status": 0,
                })).await;
                return;
            }
        };
        let req = client.request(method, url).header("Accept", "text/event-stream");
        let filtered: Vec<(String, String)> = query
            .into_iter()
            .filter_map(|(k, v)| v.map(|vv| (k, vv)))
            .collect();
        let req = if filtered.is_empty() { req } else { req.query(&filtered) };
        let req = if let Some(b) = body { req.json(&b) } else { req };
        let res = tokio::select! {
            _ = tx.closed() => return,
            result = req.send() => match result {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(serde_json::json!({
                        "error": e.to_string(),
                        "status": 0,
                    })).await;
                    return;
                }
            }
        };
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let body = tokio::select! {
                _ = tx.closed() => return,
                body = error_body(res) => body,
            };
            let _ = tx.send(serde_json::json!({
                "error": format!("HTTP {}: {}", status, body),
                "status": status,
            })).await;
            return;
        }
        let mut stream = res.bytes_stream();
        let mut decoder = SseDecoder::default();
        loop {
            let chunk = tokio::select! {
                _ = tx.closed() => return,
                next = stream.next() => match next {
                    Some(Ok(chunk)) => chunk,
                    Some(Err(e)) => {
                        let _ = tx.send(serde_json::json!({
                            "error": format!("stream error: {}", e),
                            "status": 0,
                        })).await;
                        return;
                    }
                    None => break,
                },
            };
            if !decoder.push(&chunk, &tx).await { return; }
        }
        // Flush an unterminated event only on clean EOF.
        if decoder.line.is_empty() || decoder.finish_line(&tx).await {
            decoder.dispatch(&tx).await;
        }
    });
    rx
}

"""

_RUST_OLD_MODS = ["agents", "models", "providers", "skills", "tools"]


def _rust_path_segments(path: str, *, owned: bool) -> str:
    """Render an endpoint path as safely appended URL segments."""
    rendered = []
    for segment in path.strip("/").split("/"):
        param = re.fullmatch(r"\{([^}]+)\}", segment)
        if param:
            value = _rust_safe(param.group(1))
            rendered.append(f"{value}.to_string()" if owned else value)
        else:
            literal = json.dumps(segment)
            rendered.append(f"{literal}.to_string()" if owned else literal)
    collection = f"[{', '.join(rendered)}]"
    return f"vec!{collection}" if owned else f"&{collection}"


def gen_rust(tag_ops: dict) -> str:
    tags = sorted(tag_ops)
    out = _RUST_LIB_HEADER

    # ── LibreFang struct ──
    out += "#[derive(Debug, Clone)]\npub struct LibreFang {\n"
    for tag in tags:
        attr = _tag_attr(tag)
        cls = f"{_tag_pascal(tag)}Resource"
        out += f"    pub {attr}: Arc<{cls}>,\n"
    out += "    _base_url: String,\n"
    out += "    _client: Client,\n"
    out += "}\n\n"

    out += "impl LibreFang {\n"
    out += "    pub fn new(base_url: impl Into<String>) -> Self {\n"
    out += "        let client = Client::builder()\n"
    out += "            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)\n"
    out += "            .build()\n"
    out += '            .expect("failed to build HTTP client");\n'
    out += "        Self::with_client(base_url, client)\n"
    out += "    }\n\n"
    out += "    /// Creates an SDK client using a caller-configured HTTP client.\n"
    out += "    ///\n"
    out += "    /// Use this to configure authentication headers, cookies, proxies,\n"
    out += "    /// TLS, or other [`reqwest::Client`] behavior shared by all resources.\n"
    out += "    pub fn with_client(base_url: impl Into<String>, client: Client) -> Self {\n"
    out += "        let base_url = base_url.into().trim_end_matches('/').to_string();\n"
    out += "        Self {\n"
    for tag in tags:
        attr = _tag_attr(tag)
        cls = f"{_tag_pascal(tag)}Resource"
        out += f"            {attr}: Arc::new({cls}::new(base_url.clone(), client.clone())),\n"
    out += "            _base_url: base_url,\n"
    out += "            _client: client,\n"
    out += "        }\n"
    out += "    }\n"
    out += "}\n\n"

    # ── resource impls ──
    for tag in tags:
        ops = tag_ops[tag]
        cls = f"{_tag_pascal(tag)}Resource"
        out += f"// ── {_tag_pascal(tag)} ──\n\n"
        out += f"#[derive(Debug, Clone)]\npub struct {cls} {{\n"
        out += "    base_url: String,\n"
        out += "    client: Client,\n"
        out += "}\n\n"
        out += f"impl {cls} {{\n"
        out += "    fn new(base_url: String, client: Client) -> Self {\n"
        out += "        Self { base_url, client }\n"
        out += "    }\n"

        for op in ops:
            op_id = op["op_id"]
            params = op["params"]
            query_params = op["query_params"]
            has_body = op["has_body"]
            is_stream = op["is_stream"]
            http = op["http"]
            path = op["path"]

            raw_ct = op["raw_body_ct"]

            rust_params = [f"{_rust_safe(p)}: &str" for p in params]
            if raw_ct:
                rust_params.append("body: Vec<u8>")
                rust_params.append("content_type: Option<&str>")
            if has_body:
                rust_params.append("data: Value")
            for qp in query_params:
                rust_params.append(f"{_rust_safe(qp)}: Option<&str>")
            sig = ", ".join(["&self"] + rust_params)

            if op_id in _DOWNLOAD_OPS:
                path_arg = _rust_path_segments(path, owned=False)
                out += f"\n    pub async fn {op_id}({sig}) -> Result<Vec<u8>> {{\n"
                out += f"        download(&self.client, &self.base_url, {path_arg}).await\n    }}\n"
                continue

            if op_id == "clawhub_browse":
                # Retain the old signature without silently treating q as sort.
                out += "\n    /// The legacy search argument was ignored by the browse endpoint.\n"
                out += "    pub async fn clawhub_browse(&self, _q: Option<&str>) -> Result<Value> {\n"
                out += "        self.clawhub_browse_with_query(None, None, None).await\n    }\n"
                op_id += "_with_query"
            previous = _PREVIOUS_QUERY_COUNTS.get(op_id)
            if previous is not None and len(query_params) > previous:
                extra = len(query_params) - previous
                original = rust_params[:-extra]
                legacy = ", ".join(["&self"] + original)
                args = ", ".join([p.split(":")[0] for p in original] + ["None"] * extra)
                if is_stream:
                    out += f"\n    pub fn {op_id}({legacy}) -> tokio::sync::mpsc::Receiver<Value> {{\n"
                    out += f"        self.{op_id}_with_query({args})\n    }}\n"
                else:
                    out += f"\n    pub async fn {op_id}({legacy}) -> Result<Value> {{\n"
                    out += f"        self.{op_id}_with_query({args}).await\n    }}\n"
                op_id += "_with_query"

            method_const = f"reqwest::Method::{http}"
            body_arg = "Some(data)" if has_body else "None"

            if raw_ct:
                path_arg = _rust_path_segments(path, owned=False)
                if op["requires_content_type"]:
                    out += '\n    /// Provide the file MIME type, e.g. `Some("image/png")`.\n'
                else:
                    out += f"\n    /// Sends a raw `{raw_ct}` body; `content_type` overrides that default.\n"
                out += f"    pub async fn {op_id}({sig}) -> Result<Value> {{\n"
                if op["requires_content_type"]:
                    out += '        let content_type = content_type.unwrap_or_default();\n'
                    out += '        let mime = content_type.split(\';\').next().unwrap_or_default().trim();\n'
                    out += '        if mime.is_empty() || mime.eq_ignore_ascii_case("application/octet-stream") {\n'
                    out += '            return Err(Error::Api { status: 0, body: "Set content_type to the file MIME type, e.g. image/png".into() });\n'
                    out += '        }\n'
                ct = "content_type" if op["requires_content_type"] else f'content_type.unwrap_or("{raw_ct}")'
                out += f'        do_req_raw(&self.client, &self.base_url, {method_const}, {path_arg}, body, {ct}).await\n'
                out += "    }\n"
                continue

            if is_stream:
                path_arg = _rust_path_segments(path, owned=True)
                if query_params:
                    q_items = ", ".join(
                        f'("{qp}".to_string(), {_rust_safe(qp)}.map(|s| s.to_string()))'
                        for qp in query_params
                    )
                    query_arg = f"vec![{q_items}]"
                else:
                    query_arg = "Vec::new()"
                out += f"\n    pub fn {op_id}({sig}) -> tokio::sync::mpsc::Receiver<Value> {{\n"
                out += f"        do_stream(self.client.clone(), self.base_url.clone(), {path_arg}, {method_const}, {body_arg}, {query_arg})\n"
                out += "    }\n"
            else:
                path_arg = _rust_path_segments(path, owned=False)
                if query_params:
                    q_items = ", ".join(
                        f'("{qp}", {_rust_safe(qp)})' for qp in query_params
                    )
                    query_arg = f"&[{q_items}]"
                else:
                    query_arg = "&[]"
                out += f"\n    pub async fn {op_id}({sig}) -> Result<Value> {{\n"
                out += f"        do_req(&self.client, &self.base_url, {method_const}, {path_arg}, {body_arg}, {query_arg}).await\n"
                out += "    }\n"

        out += "}\n\n"

    return out


# ── main ──────────────────────────────────────────────────────────────────────

def main():
    dry_run = "--dry-run" in sys.argv

    if not OPENAPI.exists():
        print(f"ERROR: {OPENAPI} not found", file=sys.stderr)
        sys.exit(1)

    spec = json.loads(OPENAPI.read_text(encoding="utf-8"))
    tag_ops = load_ops(spec)
    total_ops = sum(len(v) for v in tag_ops.values())
    print(f"Loaded {total_ops} operations across {len(tag_ops)} tags")

    outputs = {
        ROOT / "sdk/python/librefang/librefang_client.py": gen_python(tag_ops),
        ROOT / "sdk/javascript/index.js": gen_js(tag_ops),
        ROOT / "sdk/javascript/index.d.ts": gen_ts(tag_ops, spec),
        ROOT / "sdk/go/librefang.go": gen_go(tag_ops),
        ROOT / "sdk/rust/src/lib.rs": gen_rust(tag_ops),
    }

    for path, content in outputs.items():
        if dry_run:
            print(f"\n{'='*60}\n{path}\n{'='*60}")
            print(content[:2000], "..." if len(content) > 2000 else "")
        else:
            path.write_text(content, encoding="utf-8")
            print(f"  wrote {path.relative_to(ROOT)}  ({len(content.splitlines())} lines)")

    if not dry_run:
        # Remove old hand-written per-module files superseded by generated lib.rs
        rust_src = ROOT / "sdk/rust/src"
        for mod_name in _RUST_OLD_MODS:
            old = rust_src / f"{mod_name}.rs"
            if old.exists():
                old.unlink()
                print(f"  removed {old.relative_to(ROOT)}")

        # rustfmt the generated Rust SDK so its output is byte-identical to
        # what `cargo fmt` / `rustfmt --check` expects. Without this the
        # codegen output trips the pre-commit hook on every regen.
        # Soft-fail on either missing-rustfmt or rustfmt-rejection so a
        # syntactically-broken emitter regression surfaces as a WARN with
        # the half-emitted file on disk for inspection, rather than a
        # Python traceback. The pre-commit `cargo fmt --check` hook is
        # the hard gate either way.
        rust_out = ROOT / "sdk/rust/src/lib.rs"
        if shutil.which("rustfmt"):
            result = subprocess.run(
                ["rustfmt", "--edition", "2021", str(rust_out)],
            )
            if result.returncode == 0:
                print(f"  rustfmt {rust_out.relative_to(ROOT)}")
            else:
                print(
                    f"  WARN: rustfmt exited {result.returncode}; "
                    "sdk/rust/src/lib.rs left as emitted",
                    file=sys.stderr,
                )
        else:
            print(
                "  WARN: rustfmt not on PATH; sdk/rust/src/lib.rs left unformatted",
                file=sys.stderr,
            )


if __name__ == "__main__":
    main()
