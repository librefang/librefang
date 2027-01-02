"""Response decoding for the generated REST and streaming clients."""

import io
from urllib.error import HTTPError

import pytest

import librefang.librefang_client as generated_client


def test_no_content_ignores_json_header(monkeypatch):
    def respond(_request, **_kwargs):
        response = io.BytesIO()
        response.status = 204
        response.headers = {"content-type": "application/json"}
        return response

    monkeypatch.setattr(generated_client, "urlopen", respond)
    client = generated_client.LibreFang("http://daemon.invalid")
    assert client.channels.get_channel_qr("demo") is None
    assert client.proactive_memory.memory_delete("m") is None


@pytest.mark.parametrize("stream", [False, True])
def test_bad_utf8_in_http_error_keeps_status(monkeypatch, stream):
    def fail(request, **_kwargs):
        raise HTTPError(request.full_url, 502, "gateway", {}, io.BytesIO(b"\xffgateway"))

    monkeypatch.setattr(generated_client, "urlopen", fail)
    client = generated_client.LibreFang("http://daemon.invalid")
    with pytest.raises(generated_client.LibreFangError) as captured:
        if stream:
            next(client.agents.send_message_stream("a", message="hello"))
        else:
            client.system.health()
    assert captured.value.status == 502
    assert captured.value.body == "\ufffdgateway"
    assert isinstance(captured.value.__cause__, HTTPError)
