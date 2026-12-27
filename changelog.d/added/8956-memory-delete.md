Add the `memory_delete` tool, which removes one key from an agent's key/value store.
  Agents could store a key but not remove it again, so even a small test left data behind.
  With per-user memory access configured it needs `delete_allowed`, like every other delete.
  `memory_delete` was an alias of `memory_semantic_forget` until now, and a call in that shape gets an error that names the semantic tool (#8956) (@houko)
