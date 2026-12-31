"""Check the HTTP requests produced by the generated SDK without a daemon."""

import io
import json
from urllib.parse import parse_qs, urlsplit

import pytest

import librefang.librefang_client as generated_client


@pytest.fixture
def requests(monkeypatch):
    seen = []

    def capture(request, **_kwargs):
        seen.append(request)
        response = io.BytesIO(b"{}")
        response.headers = {"content-type": "application/json"}
        return response

    monkeypatch.setattr(generated_client, "urlopen", capture)
    return seen


def test_upload_requires_specific_content_type(requests):
    agents = generated_client.LibreFang("http://daemon.invalid").agents
    image = b"\x89P\x00\xff"
    with pytest.raises(TypeError):
        agents.upload_file("a", image)
    for mime in ("", " ", "APPLICATION/OCTET-STREAM; foo=bar"):
        with pytest.raises(ValueError, match="content_type"):
            agents.upload_file("a", image, mime)
    assert not requests
    agents.upload_file("a", image, content_type="image/png")
    upload = requests.pop()
    assert upload.get_header("Content-type") == "image/png"
    assert upload.data == image
    agents.upload_agent_avatar("a", image)
    assert requests.pop().get_header("Content-type") == "application/octet-stream"


def test_bulk_delete_sends_agent_ids(requests):
    agents = generated_client.LibreFang("http://daemon.invalid").agents
    for ids in (["one"], ["one", "two"]):
        agents.bulk_delete_agents(agent_ids=ids)
        request = requests.pop()
        assert request.full_url == "http://daemon.invalid/api/agents/bulk"
        assert request.get_method() == "DELETE"
        assert request.get_header("Content-type") == "application/json"
        assert json.loads(request.data) == {"agent_ids": ids}
    agents.kill_agent("one", confirm=True)
    assert requests.pop().data is None


@pytest.mark.parametrize("resource,method", [("users", "update_user"), ("groups", "update_group")])
def test_update_separates_current_and_desired_name(requests, resource, method):
    client = generated_client.LibreFang("http://daemon.invalid")
    update = getattr(getattr(client, resource), method)
    update("old / name", name="new")
    rename = requests.pop()
    assert rename.get_method() == "PUT"
    assert rename.full_url == f"http://daemon.invalid/api/{resource}/old%20%2F%20name"
    assert json.loads(rename.data) == {"name": "new"}
    update("same")
    update(name="same")
    assert len(requests) == 2
    for request in requests:
        assert request.full_url == f"http://daemon.invalid/api/{resource}/same"
        assert json.loads(request.data) == {"name": "same"}
    with pytest.raises(TypeError):
        update()


def test_clawhub_filters_and_relation_peer_reach_the_server(requests):
    client = generated_client.LibreFang("http://daemon.invalid")

    def check(path, expected):
        parts = urlsplit(requests.pop().full_url)
        assert parts.path == path
        assert parse_qs(parts.query) == {key: [value] for key, value in expected.items()}

    client.skills.clawhub_search(q="test + query", limit=3)
    check("/api/clawhub/search", {"q": "test + query", "limit": "3"})
    client.skills.clawhub_browse(sort="stars", limit=7, cursor="page + 2")
    check("/api/clawhub/browse", {"sort": "stars", "limit": "7", "cursor": "page + 2"})
    client.skills.clawhub_browse(q="old argument")
    check("/api/clawhub/browse", {})
    client.proactive_memory.memory_query_relations("demo", source="one", peer_id="a&b")
    check("/api/memory/agents/demo/relations", {"source": "one", "peer_id": "a&b"})
