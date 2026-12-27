use super::*;
use async_trait::async_trait;

// ============================================================================
// 2. MemoryAccess — per-agent key/value memory + per-user RBAC ACL resolution
//
// DESIGN NOTE: Internal kernel subsystems (messaging, agent_execution,
// prompt_context, goal_control) write to the shared namespace via
// `shared_memory_agent_id()`. LLM-facing tools use per-agent scoping
// (`agent_id: Some(caller_uuid)`). The `None` fallback exists for backward
// compatibility and internal kernel callers, not for agent tools.
// ============================================================================

#[async_trait]
pub trait MemoryAccess: Send + Sync {
    /// Store a value in the agent's memory.
    /// When `agent_id` is `Some`, the key is scoped to that agent so each agent
    /// gets its own isolated memory namespace.
    /// When `None`, uses the shared memory namespace (backward compatible;
    /// internal kernel subsystems use this, LLM-facing tools do not).
    /// When `peer_id` is `Some`, the key is further scoped to that peer.
    fn memory_store(
        &self,
        key: &str,
        value: serde_json::Value,
        agent_id: Option<&str>,
        peer_id: Option<&str>,
    ) -> Result<(), KernelOpError>;

    /// Recall a value from the agent's memory.
    /// When `agent_id` is `Some`, only returns values stored under that agent's namespace.
    /// When `None`, uses the shared memory namespace (backward compatible;
    /// internal kernel subsystems use this, LLM-facing tools do not).
    /// When `peer_id` is `Some`, only returns values stored under that peer's namespace.
    fn memory_recall(
        &self,
        key: &str,
        agent_id: Option<&str>,
        peer_id: Option<&str>,
    ) -> Result<Option<serde_json::Value>, KernelOpError>;

    /// List all keys in the agent's memory.
    /// When `agent_id` is `Some`, only returns keys within that agent's namespace.
    /// When `None`, uses the shared memory namespace (backward compatible;
    /// internal kernel subsystems use this, LLM-facing tools do not).
    /// When `peer_id` is `Some`, only returns keys within that peer's namespace.
    fn memory_list(
        &self,
        agent_id: Option<&str>,
        peer_id: Option<&str>,
    ) -> Result<Vec<String>, KernelOpError>;

    /// Delete a value from the agent's memory, and report whether there was one.
    ///
    /// The scope is the one [`Self::memory_store`] writes to under the same `agent_id` and `peer_id`.
    /// It does not follow `memory_recall`'s fallback to the shared pre-#5070 namespace, because a row there can belong to another agent.
    ///
    /// The default impl reports `Unavailable` so every existing stub and embedder keeps compiling.
    fn memory_delete(
        &self,
        key: &str,
        agent_id: Option<&str>,
        peer_id: Option<&str>,
    ) -> Result<bool, KernelOpError> {
        let _ = (key, agent_id, peer_id);
        Err(KernelOpError::unavailable("memory_delete"))
    }

    /// Keys that [`Self::memory_recall`] could have returned for a key starting with `prefix`, in byte order, at most `limit` of them.
    ///
    /// Exists so a miss can say what *is* stored near the key the caller asked for instead of only that the key is absent (#8625).
    /// The store is the only party that knows the key space, and an agent told nothing but "no" answers by inventing key variants until it exhausts its iteration budget.
    ///
    /// The scope matches `memory_recall`'s primary lookup — the same agent namespace, addressed under the same peer prefix — because a hint that enumerated a key another peer owns would be exactly the cross-peer leak the `peer:{pid}:` framing exists to prevent.
    /// It deliberately does not follow that method's deprecated shared-namespace fallback (the pre-#5070 rows whose removal is pending), so on a legacy install a key recall can still reach may be missing from a hint.
    /// A hint is a strict subset of what recall reads, never a superset.
    ///
    /// The default impl reports `Unavailable` so every existing stub and embedder keeps compiling.
    /// Callers must treat a failure as "no hints" rather than as an error on the surrounding lookup, and must not fail a miss because a hint could not be produced.
    fn memory_keys_with_prefix(
        &self,
        prefix: &str,
        agent_id: Option<&str>,
        peer_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>, KernelOpError> {
        let _ = (prefix, agent_id, peer_id, limit);
        Err(KernelOpError::unavailable("memory_keys_with_prefix"))
    }

    /// Resolve the per-user memory ACL for the given sender + channel
    /// pair (RBAC M3, #3054 Phase 2). Returns the resolved
    /// `UserMemoryAccess` so the runtime can build a
    /// `MemoryNamespaceGuard` and gate proactive-memory reads.
    ///
    /// `None` means RBAC is disabled (no registered users) or the sender
    /// could not be attributed to any registered user — callers should
    /// treat this as "no per-user restriction" so the existing single-user
    /// behaviour is preserved.
    ///
    /// Default impl returns `None` so embedders / stubs that haven't
    /// wired RBAC keep the pre-M3 behaviour.
    fn memory_acl_for_sender(
        &self,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> Option<librefang_types::user_policy::UserMemoryAccess> {
        let _ = (sender_id, channel);
        None
    }

    // ------------------------------------------------------------------
    // Semantic (vector) memory — the `memories` table, NOT `kv_store` (#7808)
    // ------------------------------------------------------------------
    //
    // The three methods above are exact-key KV against `kv_store`; nothing on
    // this trait used to reach the embedding-backed `memories` table, so no
    // agent tool could reach semantic memory even in principle.
    // The methods below close that seam.
    //
    // Each takes `sender_id` / `channel` rather than a resolved ACL because the
    // kernel — not the runtime — owns the `UserMemoryAccess` resolver, and the
    // `ProactiveMemoryStore::*_with_guard` wrappers it forwards to also apply
    // PII redaction and the `delete_allowed` flag.
    // Resolving the guard in the runtime instead (the shape `enforce_memory_acl`
    // uses for the KV tools) would give namespace gating but silently skip
    // redaction, handing PII-tagged fragments to an LLM for a user whose policy
    // forbids it.
    //
    // Default impls return `Unavailable` so every existing test stub and
    // embedder keeps compiling; the kernel overrides them only when the
    // proactive store is constructed.

    /// Semantic search over the agent's own memories, ranked by embedding
    /// cosine similarity when an embedding driver is configured and degrading
    /// to a `content LIKE` scan when it is not.
    ///
    /// `agent_id` must be the caller's own UUID — this is deliberately
    /// per-agent, never cross-agent.
    /// `min_confidence` drops fragments whose stored confidence has decayed
    /// below the floor; `None` keeps everything the ranker returned.
    ///
    /// `min_similarity` is the other floor, and the two answer different
    /// questions: confidence is decay-derived trust in a memory's content,
    /// similarity is how well that memory answers *this* query. A fragment can
    /// be perfectly trustworthy and completely irrelevant. `None` falls back to
    /// the agent's resolved `[proactive_memory] min_similarity`, so a
    /// deployment-wide floor still applies to a call that names none.
    // Eight parameters, one over clippy's default: query + agent + the two
    // floors + limit are the call, and `sender_id` / `channel` are the ACL
    // context every method on this trait carries. Bundling them into a struct
    // would put a type between the runtime and the kernel purely to satisfy an
    // arity count, and every implementor and stub would have to construct it.
    #[allow(clippy::too_many_arguments)]
    async fn memory_semantic_search(
        &self,
        query: &str,
        agent_id: &str,
        limit: usize,
        min_confidence: Option<f32>,
        min_similarity: Option<f32>,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> KernelResult<Vec<librefang_types::memory::MemoryItem>> {
        let _ = (
            query,
            agent_id,
            limit,
            min_confidence,
            min_similarity,
            sender_id,
            channel,
        );
        Err(KernelOpError::unavailable("memory_semantic_search"))
    }

    /// Deliberately record `content` in the agent's semantic memory.
    ///
    /// Routes through the same extraction pipeline as `POST /api/memory`, so
    /// the extractor may distil `content` into one or more facts, merge it into
    /// an existing memory, or decline to store it at all.
    /// The returned vector is exactly what was persisted — an empty vector is a
    /// truthful "nothing was stored", not a silent success.
    async fn memory_semantic_add(
        &self,
        content: &str,
        agent_id: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> KernelResult<Vec<librefang_types::memory::MemoryItem>> {
        let _ = (content, agent_id, sender_id, channel);
        Err(KernelOpError::unavailable("memory_semantic_add"))
    }

    /// Retract one semantic memory by id. `Ok(false)` means no such memory
    /// belonged to `agent_id`.
    ///
    /// Gated on the user policy's `delete_allowed` flag in addition to write
    /// access on the `proactive` namespace.
    async fn memory_semantic_forget(
        &self,
        memory_id: &str,
        agent_id: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> KernelResult<bool> {
        let _ = (memory_id, agent_id, sender_id, channel);
        Err(KernelOpError::unavailable("memory_semantic_forget"))
    }

    /// Counts and subsystem flags for the agent's own semantic memory.
    ///
    /// Returns a JSON object; `categories` is a key-sorted object so the
    /// rendered tool result is byte-identical across processes (#3298) — a
    /// `HashMap` here would reorder the tool result between turns and
    /// invalidate the provider prompt cache for the rest of the conversation.
    async fn memory_semantic_stats(
        &self,
        agent_id: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> KernelResult<serde_json::Value> {
        let _ = (agent_id, sender_id, channel);
        Err(KernelOpError::unavailable("memory_semantic_stats"))
    }

    /// Group the agent's own near-duplicate memories, without changing
    /// anything.
    ///
    /// Read-only by construction, and ungated beyond ordinary read access: an
    /// agent being misled by a pile of memories reinforcing one stale belief
    /// cannot even describe the problem without this, and describing it is not
    /// destructive.
    /// Each returned group holds two or more memories the configured
    /// `duplicate_threshold` considers the same fact.
    async fn memory_semantic_duplicates(
        &self,
        agent_id: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> KernelResult<Vec<Vec<librefang_types::memory::MemoryItem>>> {
        let _ = (agent_id, sender_id, channel);
        Err(KernelOpError::unavailable("memory_semantic_duplicates"))
    }

    /// Merge the agent's own near-duplicate memories, keeping the newest of
    /// each group and soft-deleting the rest. Returns how many were removed.
    ///
    /// This is the one method on this trait whose blast radius is the agent's
    /// entire store rather than a single row, and the only one that deletes
    /// rows the caller never named. The kernel therefore refuses it unless the
    /// agent's manifest carries
    /// `[proactive_memory] allow_self_consolidation = true`, on top of the
    /// namespace delete capability every destructive memory op needs — see
    /// `ProactiveMemoryOverrides::allow_self_consolidation` for why that opt-in
    /// lives in `agent.toml` and has no global counterpart.
    async fn memory_semantic_consolidate(
        &self,
        agent_id: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> KernelResult<u64> {
        let _ = (agent_id, sender_id, channel);
        Err(KernelOpError::unavailable("memory_semantic_consolidate"))
    }
}
