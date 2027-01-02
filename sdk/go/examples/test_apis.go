//go:build ignore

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
