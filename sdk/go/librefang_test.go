package librefang

import (
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strings"
	"testing"
)

type roundTripFunc func(*http.Request) (*http.Response, error)

func (f roundTripFunc) RoundTrip(req *http.Request) (*http.Response, error) {
	return f(req)
}

func TestAttachmentContentType(t *testing.T) {
	client := New("http://daemon.invalid")
	calls := 0
	client.HTTP.Transport = roundTripFunc(func(req *http.Request) (*http.Response, error) {
		calls++
		body, err := io.ReadAll(req.Body)
		if err != nil || string(body) != "hello" || req.Header.Get("Content-Type") != "text/plain; charset=utf-8" {
			t.Fatalf("invalid attachment: %v, %q, %v", req.Header, body, err)
		}
		return &http.Response{StatusCode: 200, Body: io.NopCloser(strings.NewReader("{}"))}, nil
	})
	for _, mime := range []string{"", " ", "APPLICATION/OCTET-STREAM; foo=bar"} {
		if _, err := client.Agents.UploadFile("a", []byte("hello"), mime); err == nil {
			t.Fatalf("accepted contentType %q", mime)
		}
	}
	if _, err := client.Agents.UploadFile("a", []byte("hello"), "text/plain; charset=utf-8"); err != nil || calls != 1 {
		t.Fatalf("upload calls = %d, err = %v", calls, err)
	}
}

func TestBulkDeleteSendsIDs(t *testing.T) {
	client := New("http://daemon.invalid")
	for _, ids := range [][]string{{"one"}, {"one", "two"}} {
		called := false
		client.HTTP.Transport = roundTripFunc(func(req *http.Request) (*http.Response, error) {
			called = true
			if req.Method != "DELETE" || req.URL.Path != "/api/agents/bulk" || req.Header.Get("Content-Type") != "application/json" {
				t.Fatalf("unexpected request: %v", req)
			}
			var data map[string][]string
			if err := json.NewDecoder(req.Body).Decode(&data); err != nil {
				t.Fatal(err)
			}
			if strings.Join(data["agent_ids"], ",") != strings.Join(ids, ",") {
				t.Fatalf("unexpected body: %v", data)
			}
			return &http.Response{StatusCode: 200, Body: io.NopCloser(strings.NewReader("{}"))}, nil
		})
		if _, err := client.Agents.BulkDeleteAgents(map[string]interface{}{"agent_ids": ids}); err != nil || !called {
			t.Fatalf("bulk deletion called = %v, err = %v", called, err)
		}
	}
}

func TestStreamReportsBodyMarshalErrorBeforeNetwork(t *testing.T) {
	networkCalled := false
	client := New("http://daemon.invalid")
	client.HTTP.Transport = roundTripFunc(func(*http.Request) (*http.Response, error) {
		networkCalled = true
		return nil, errors.New("network must not be reached")
	})

	events := client.stream("POST", "/events", map[string]interface{}{
		"unsupported": func() {},
	}, nil)
	event, ok := <-events
	if !ok {
		t.Fatal("stream closed without reporting the marshal error")
	}
	if got, want := event["status"], 0; got != want {
		t.Fatalf("status = %#v, want %#v", got, want)
	}
	errorText, ok := event["error"].(string)
	if !ok || !strings.Contains(errorText, "marshal: json: unsupported type: func()") {
		t.Fatalf("error = %#v, want body marshal failure", event["error"])
	}
	if _, ok := <-events; ok {
		t.Fatal("stream emitted more than one marshal error")
	}
	if networkCalled {
		t.Fatal("HTTP transport was called after body marshaling failed")
	}
}

func TestStreamReportsRequestConstructionError(t *testing.T) {
	client := New("http://daemon.invalid")
	events := client.stream("GET\nInjected: yes", "/events", nil, nil)

	event, ok := <-events
	if !ok {
		t.Fatal("stream closed without reporting the request construction error")
	}
	if got, want := event["status"], 0; got != want {
		t.Fatalf("status = %#v, want %#v", got, want)
	}
	errorText, ok := event["error"].(string)
	if !ok || !strings.Contains(errorText, "new request: net/http: invalid method") {
		t.Fatalf("error = %#v, want invalid-method construction failure", event["error"])
	}
	if _, ok := <-events; ok {
		t.Fatal("stream emitted more than one request construction error")
	}
}

func TestPathParametersArePercentEncodedAsOneSegment(t *testing.T) {
	var gotPath string
	client := New("http://daemon.invalid")
	client.HTTP.Transport = roundTripFunc(func(req *http.Request) (*http.Response, error) {
		gotPath = req.URL.EscapedPath()
		if req.URL.RawQuery != "" {
			t.Fatalf("a path parameter leaked into the query string: %q", req.URL.RawQuery)
		}
		return &http.Response{
			StatusCode: 200,
			Body:       io.NopCloser(strings.NewReader("{}")),
			Header:     make(http.Header),
		}, nil
	})

	if _, err := client.Memory.GetAgentKvKey("agent 1", "prefs?v=2/../x"); err != nil {
		t.Fatalf("request failed: %v", err)
	}
	if want := "/api/memory/agents/agent%201/kv/prefs%3Fv=2%2F..%2Fx"; gotPath != want {
		t.Fatalf("path = %q, want %q", gotPath, want)
	}
}

type brokenBody struct{}

func (brokenBody) Read([]byte) (int, error) { return 0, io.ErrUnexpectedEOF }

func responseClient(status int, content string, broken bool) *Client {
	c := New("http://example.test")
	c.HTTP.Transport = roundTripFunc(func(*http.Request) (*http.Response, error) {
		var body io.Reader = strings.NewReader(content)
		if broken {
			body = io.MultiReader(body, brokenBody{})
		}
		return &http.Response{StatusCode: status, Body: io.NopCloser(body)}, nil
	})
	return c
}

func TestDownloadAndIncompleteReads(t *testing.T) {
	for _, raw := range []string{"\x89PNG\xff\x00", "{ \"a\": 1 }\n"} {
		value, err := responseClient(200, raw, false).Agents.ServeUpload("file")
		if err != nil || string(value.([]byte)) != raw {
			t.Fatalf("changed download %v, %v", value, err)
		}
	}
	for _, status := range []int{200, 502} {
		c := responseClient(status, "{}", true)
		_, err := c.System.Health()
		if !errors.Is(err, io.ErrUnexpectedEOF) {
			t.Fatalf("expected short read: %v", err)
		}
		var api *LibreFangError
		if status == 502 && (!errors.As(err, &api) || api.Status != 502 || api.Body != "{}") {
			t.Fatalf("lost HTTP error: %v", err)
		}
		if _, err := c.Agents.ServeUpload("file"); !errors.Is(err, io.ErrUnexpectedEOF) {
			t.Fatalf("expected short download: %v", err)
		}
	}
}

func TestEventFramingAndShortRead(t *testing.T) {
	for _, sep := range []string{"\r", "\r\n", "\n"} {
		raw := "\uFEFFdata:{\"text\":" + sep + "data: \"ok\"}" + sep + sep + "data: {"
		ch := responseClient(200, raw, true).System.LogsStream()
		if (<-ch)["text"] != "ok" || (<-ch)["error"] == nil {
			t.Fatal("expected a complete event followed by a transport error")
		}
		if _, ok := <-ch; ok {
			t.Fatal("partial event leaked")
		}
	}
}
