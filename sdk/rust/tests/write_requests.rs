use librefang::{Error, LibreFang};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

async fn capture(listener: TcpListener) -> (String, String, Vec<u8>) {
    let (socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(socket);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert!(reader.read_line(&mut headers).await.unwrap() > 0);
    }
    let header = |name: &str| {
        headers
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            })
            .unwrap()
    };
    let mut body = vec![0; header("content-length").parse().unwrap()];
    reader.read_exact(&mut body).await.unwrap();
    reader.get_mut().write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    ).await.unwrap();
    (
        headers.lines().next().unwrap().to_owned(),
        header("content-type").to_owned(),
        body,
    )
}

#[tokio::test]
async fn file_upload_requires_explicit_content_type() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = LibreFang::new(format!("http://{}", listener.local_addr().unwrap()));
    let server = tokio::spawn(capture(listener));
    for mime in [None, Some(" "), Some("APPLICATION/OCTET-STREAM; foo=bar")] {
        let error = client
            .agents
            .upload_file("a", vec![1], mime)
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Api { status: 0, .. }));
    }
    let image = vec![0x89, 0x50, 0, 0xff];
    client
        .agents
        .upload_file("a", image.clone(), Some("image/png"))
        .await
        .unwrap();
    let (target, mime, body) = server.await.unwrap();
    assert_eq!(target, "POST /api/agents/a/upload HTTP/1.1");
    assert_eq!(mime, "image/png");
    assert_eq!(body, image);
}

#[tokio::test]
async fn bulk_delete_sends_agent_ids() {
    for ids in [vec!["one"], vec!["one", "two"]] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = LibreFang::new(format!("http://{}", listener.local_addr().unwrap()));
        let server = tokio::spawn(capture(listener));
        let data = json!({"agent_ids": ids});
        client
            .agents
            .bulk_delete_agents(data.clone())
            .await
            .unwrap();
        let (target, mime, body) = server.await.unwrap();
        assert_eq!(target, "DELETE /api/agents/bulk HTTP/1.1");
        assert_eq!(mime, "application/json");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            data
        );
    }
}

async fn fixture(status: u16, body: &[u8], extra: usize) -> LibreFang {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = LibreFang::new(format!("http://{}", listener.local_addr().unwrap()));
    let body = body.to_vec();
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut headers).await.unwrap() > 0);
        }
        let header = format!(
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len() + extra
        );
        reader.get_mut().write_all(header.as_bytes()).await.unwrap();
        reader.get_mut().write_all(&body).await.unwrap();
    });
    client
}

#[tokio::test]
async fn downloads_preserve_bytes_and_short_errors_keep_status() {
    for body in [b"\x89PNG\xff\x00".as_slice(), b"{ \"a\": 1 }\n"] {
        let client = fixture(200, body, 0).await;
        assert_eq!(client.agents.serve_upload("x").await.unwrap(), body);
    }
    let archive = b"\x1f\x8b\x08\x00\xff";
    let client = fixture(200, archive, 0).await;
    assert_eq!(
        client.plugins.export_plugin("sample").await.unwrap(),
        archive
    );
    let failure = fixture(502, b"partial", 8)
        .await
        .system
        .health()
        .await
        .unwrap_err();
    assert!(
        matches!(failure, Error::Api { status: 502, body } if body.contains("body read failed"))
    );
}

#[tokio::test]
async fn complete_event_precedes_truncation_error() {
    for sep in ["\r", "\r\n", "\n"] {
        let body = format!("\u{feff}data:{{\"text\":{sep}data: \"ok\"}}{sep}{sep}data: {{");
        let mut events = fixture(200, body.as_bytes(), 5).await.system.logs_stream();
        assert_eq!(events.recv().await.unwrap()["text"], "ok");
        assert!(events.recv().await.unwrap()["error"].is_string());
        assert_eq!(events.recv().await, None);
    }
}
