"""Successful downloads preserve bytes, regardless of the uploaded MIME type."""

from io import BytesIO
from urllib.error import HTTPError

import pytest

from librefang import Client, librefang_client


def test_avatar_and_file_downloads_keep_bytes(monkeypatch):
    image = b"\x89PNG\r\n\x1a\n\x00\xff"
    content = b'{"value": 1}\n'

    def respond(request, **kwargs):
        upload = "/uploads/" in request.full_url
        response = BytesIO(content if upload else image)
        response.headers = {"content-type": "application/json" if upload else "image/png"}
        return response

    monkeypatch.setattr(librefang_client, "urlopen", respond)
    client = Client("http://daemon.invalid")
    assert client.agents.serve_agent_avatar("abc") == image
    assert client.users.serve_my_avatar() == image
    assert client.users.serve_user_avatar("user") == image
    assert client.agents.serve_upload("file") == content


def test_download_errors_preserve_status_and_message(monkeypatch):
    def missing(request, **kwargs):
        raise HTTPError(request.full_url, 404, "missing", {}, BytesIO(b'{"error":"missing"}'))

    monkeypatch.setattr(librefang_client, "urlopen", missing)
    with pytest.raises(librefang_client.LibreFangError) as error:
        Client("http://daemon.invalid").agents.serve_upload("missing")
    assert error.value.status == 404
    assert error.value.body == '{"error":"missing"}'
