from __future__ import annotations

from http.client import HTTPResponse
from io import BytesIO

import pytest

from librefang import librefang_client as client_module
from librefang.librefang_client import LibreFang


def test_short_event_is_delivered_before_next_http_chunk(monkeypatch):
    event = b'data: {"content":"hi"}\n\ndata: [DONE]\n\n'

    class PendingStream(BytesIO):
        def readline(self, *args):
            line = super().readline(*args)
            if not line:
                raise TimeoutError("the server is keeping the HTTP connection open")
            return line

    class Socket:
        def makefile(self, mode):
            return PendingStream(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"
                + b"%x\r\n" % len(event) + event + b"\r\n"
            )

    response = HTTPResponse(Socket())
    response.begin()
    monkeypatch.setattr(client_module, "urlopen", lambda *args, **kwargs: response)
    client = LibreFang("http://example.test")
    assert list(client.agents.send_message_stream("agent", message="hi")) == [{"content": "hi"}]
    assert response.closed


class FakeStreamResponse:
    def __init__(self, chunks, close_error=None):
        self._chunks = iter(chunks)
        self.closed = False
        self.close_error = close_error

    def read(self, _size):
        chunk = next(self._chunks)
        if isinstance(chunk, BaseException):
            raise chunk
        return chunk

    def close(self):
        self.closed = True
        if self.close_error is not None:
            raise self.close_error


def test_stream_closes_response_when_done_marker_returns(monkeypatch):
    response = FakeStreamResponse([
        b'data: {"content":"hello"}\n\ndata: [DONE]\n\n',
    ])
    monkeypatch.setattr(client_module, "urlopen", lambda _request, **_kwargs: response)

    events = list(LibreFang("http://example.test")._stream("GET", "/events"))

    assert events == [{"content": "hello"}]
    assert response.closed


def test_stream_joins_multiline_data_fields_at_event_boundary(monkeypatch):
    response = FakeStreamResponse([
        b'data: {"content":\ndata:"hello"}\n\ndata: {"next":true}\n\n',
        b"",
    ])
    monkeypatch.setattr(client_module, "urlopen", lambda _request, **_kwargs: response)

    events = list(LibreFang("http://example.test")._stream("GET", "/events"))

    assert events == [{"content": "hello"}, {"next": True}]
    assert response.closed


def test_stream_preserves_newlines_in_non_json_multiline_data(monkeypatch):
    response = FakeStreamResponse([b"data: first\ndata: second\n\n", b""])
    monkeypatch.setattr(client_module, "urlopen", lambda _request, **_kwargs: response)

    events = list(LibreFang("http://example.test")._stream("GET", "/events"))

    assert events == [{"raw": "first\nsecond"}]


def test_stream_closes_response_when_consumer_stops_early(monkeypatch):
    response = FakeStreamResponse([
        b'data: {"content":"first"}\n\ndata: {"content":"second"}\n\n',
    ])
    monkeypatch.setattr(client_module, "urlopen", lambda _request, **_kwargs: response)
    stream = LibreFang("http://example.test")._stream("GET", "/events")

    assert next(stream) == {"content": "first"}
    stream.close()

    assert response.closed


def test_stream_closes_response_when_read_raises(monkeypatch):
    response = FakeStreamResponse([
        b'data: {"content":"first"}\n\n',
        OSError("socket failed"),
    ])
    monkeypatch.setattr(client_module, "urlopen", lambda _request, **_kwargs: response)
    stream = LibreFang("http://example.test")._stream("GET", "/events")

    assert next(stream) == {"content": "first"}
    with pytest.raises(OSError, match="socket failed"):
        next(stream)

    assert response.closed


def test_stream_preserves_read_error_when_close_also_fails(monkeypatch):
    response = FakeStreamResponse(
        [OSError("read failed")],
        close_error=RuntimeError("close failed"),
    )
    monkeypatch.setattr(client_module, "urlopen", lambda _request, **_kwargs: response)
    stream = LibreFang("http://example.test")._stream("GET", "/events")

    with pytest.raises(OSError, match="read failed"):
        next(stream)

    assert response.closed


def test_stream_consumer_close_ignores_response_close_error(monkeypatch):
    response = FakeStreamResponse(
        [b'data: {"content":"first"}\n\n'],
        close_error=RuntimeError("close failed"),
    )
    monkeypatch.setattr(client_module, "urlopen", lambda _request, **_kwargs: response)
    stream = LibreFang("http://example.test")._stream("GET", "/events")

    assert next(stream) == {"content": "first"}
    stream.close()

    assert response.closed

@pytest.mark.parametrize("sep", [b"\r", b"\r\n", b"\n"])
def test_split_bom_compact_and_multiline_data(monkeypatch, sep):
    raw = b'\xef\xbb\xbfdata:{"text":' + sep + b'data: "ok"}' + sep + sep
    response = FakeStreamResponse([bytes([b]) for b in raw] + [b""])
    monkeypatch.setattr(client_module, "urlopen", lambda *args, **kwargs: response)
    assert list(LibreFang("http://example.test").system.logs_stream()) == [{"text": "ok"}]


def test_short_stream_preserves_complete_events_only(monkeypatch):
    class Socket:
        def makefile(self, mode):
            return BytesIO(
                b'HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n'
                b'data: {"text":"ok"}\n\ndata: {"text":"bad'
            )

    response = HTTPResponse(Socket())
    response.begin()
    monkeypatch.setattr(client_module, "urlopen", lambda *args, **kwargs: response)
    stream = LibreFang("http://example.test").system.logs_stream()
    assert next(stream) == {"text": "ok"}
    with pytest.raises(client_module.LibreFangError, match="Content-Length"):
        next(stream)


def test_partial_error_body_keeps_status(monkeypatch):
    from http.client import IncompleteRead
    from urllib.error import HTTPError

    class Broken(BytesIO):
        def read(self, *args):
            raise IncompleteRead(b"partial", 8)

    def fail(*args, **kwargs):
        raise HTTPError("http://example.test", 502, "Bad Gateway", {}, Broken())

    monkeypatch.setattr(client_module, "urlopen", fail)
    client = LibreFang("http://example.test")
    for call in (client.system.health, lambda: list(client.system.logs_stream())):
        with pytest.raises(client_module.LibreFangError) as caught:
            call()
        assert caught.value.status == 502
        assert caught.value.body == "partial"
        assert isinstance(caught.value.__cause__, IncompleteRead)
