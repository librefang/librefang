# LibreFang Rust SDK

Official Rust client for the LibreFang Agent OS REST API.

## Installation

```toml
[dependencies]
librefang = "2026.12"
tokio = { version = "1", features = ["full"] }
```

## Usage

```rust
use librefang::LibreFang;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = LibreFang::new("http://localhost:4545");
    let skills = client.skills.list_skills().await?;
    let items = skills["items"].as_array().ok_or("missing skills array")?;
    println!("Skills on this page: {}", items.len());
    println!("Models: {}", client.models.list_all_models().await?);
    println!("Providers: {}", client.models.list_providers().await?);
    Ok(())
}
```

## API

Resources are fields on `LibreFang`. Calls that accept JSON use `serde_json::Value`.
Add `serde_json = "1"` if you construct request bodies with `json!`.

- `client.agents.spawn_agent(data).await` creates an agent.
- `client.agents.send_message(id, data).await` sends a message.
- `client.agents.send_message_stream(id, data)` returns a Tokio receiver. Read events with `recv().await` until it returns `None` and check the `error` field.
- `client.agents.kill_agent(id, Some("true")).await` deletes an agent.
- `client.workflows.run_workflow_with_query(id, data, Some("true"), Some("1200")).await` waits up to 1,200 milliseconds.
- Avatar and attachment downloads return `Result<Vec<u8>>` so callers receive the exact file bytes.

See [basic.rs](examples/basic.rs) for more examples.

## License

MIT
