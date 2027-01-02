# LibreFang Go SDK

Official Go client for the LibreFang Agent OS REST API.

## Installation

```bash
go get github.com/librefang/librefang/sdk/go
```

## Usage

```go
package main

import (
	"fmt"
	"log"
	"os"

	"github.com/librefang/librefang/sdk/go"
)

func count(response interface{}, key string) int {
	items, ok := librefang.ToMap(response)[key].([]interface{})
	if !ok {
		log.Fatalf("expected array %q in response", key)
	}
	return len(items)
}

func main() {
	url := os.Getenv("LIBREFANG_URL")
	if url == "" {
		url = "http://localhost:4545"
	}
	client := librefang.New(url)
	skills, err := client.Skills.ListSkills()
	if err != nil {
		log.Fatal(err)
	}
	fmt.Printf("Skills: %d\n", count(skills, "items"))
	models, err := client.Models.ListAllModels()
	if err != nil {
		log.Fatal(err)
	}
	fmt.Printf("Models: %d\n", count(models, "models"))
	providers, err := client.Models.ListProviders()
	if err != nil {
		log.Fatal(err)
	}
	fmt.Printf("Providers: %d\n", count(providers, "providers"))
}
```

These are page counts. Use the "total" field for the full skills count.
See [basic.go](examples/basic.go) for agent creation, streaming and cleanup.

## API Reference

- `client.Agents.ListAgents(query)` and `client.Agents.GetAgent(id)` inspect agents.
- `client.Agents.SpawnAgent(data)` creates an agent.
- `client.Agents.SendMessage(id, data)` and `client.Agents.SendMessageStream(id, data)` send a message.
- `client.Agents.KillAgent(id, map[string]string{"confirm": "true"})` deletes an agent.
- `client.Workflows.RunWorkflowWithQuery(id, data, map[string]string{"wait": "true"})` waits for a result.
- Avatar and attachment downloads return raw `[]byte` values. Check the error before asserting the result type.
- Stream events with an `error` field report HTTP or transport failures.

## License

MIT
