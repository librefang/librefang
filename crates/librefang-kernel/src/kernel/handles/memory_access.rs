//! [`kernel_handle::MemoryAccess`] — agent/peer-scoped key/value access on top of
//! the SQLite memory substrate, plus the per-user RBAC ACL resolver. Writes
//! publish a `MemoryUpdate` event so triggers can fan out without polling.

use librefang_types::agent::AgentId;
use std::collections::BTreeMap;

use async_trait::async_trait;
use librefang_memory::namespace_acl::MemoryNamespaceGuard;
use librefang_types::user_policy::UserMemoryAccess;

use librefang_runtime::kernel_handle;
use librefang_types::event::*;

use super::super::PUBLISH_EVENT_DEPTH;
use super::super::{
    escape_peer_id, peer_scoped_key, shared_memory_agent_id, spawn_logged, LibreFangKernel,
};

fn resolve_agent_id(agent_id: Option<&str>) -> Result<AgentId, kernel_handle::KernelOpError> {
    match agent_id {
        None => Ok(shared_memory_agent_id()),
        Some("") => Err(kernel_handle::KernelOpError::InvalidInput(
            "agent_id must be a valid UUID string, got empty string".into(),
        )),
        Some(s) => uuid::Uuid::parse_str(s).map(AgentId).map_err(|e| {
            kernel_handle::KernelOpError::InvalidInput(format!("invalid agent_id '{s}': {e}"))
        }),
    }
}

/// Reject a `peer_id` that is empty at the kernel-handle boundary (#5119).
/// Colons in `pid` are percent-encoded by [`escape_peer_id`] during storage
/// (#6100), so they no longer collapse the `peer:{pid}:{key}` framing and need
/// not be rejected. An empty `pid` still collides with the `None`-scope global
/// namespace (`peer::{key}`) and must be rejected.
fn reject_bad_peer_id(peer_id: Option<&str>) -> Result<(), kernel_handle::KernelOpError> {
    use kernel_handle::KernelOpError;
    if let Some(pid) = peer_id {
        if pid.is_empty() {
            return Err(KernelOpError::InvalidInput(
                "peer_id must not be empty (ambiguous with global scope)".to_string(),
            ));
        }
    }
    Ok(())
}

/// Reject an LLM-supplied key that starts with `peer:` at the kernel-handle
/// boundary (#5120). The `peer:` prefix is reserved for the kernel's internal
/// per-peer namespace; letting the tool layer write at `peer:victim:user_name`
/// would let an agent with no peer context plant rows that surface to
/// `memory_list(Some("victim"))` as if `victim` wrote them.
fn reject_peer_prefix_in_key(key: &str) -> Result<(), kernel_handle::KernelOpError> {
    use kernel_handle::KernelOpError;
    if key.starts_with("peer:") {
        return Err(KernelOpError::InvalidInput(format!(
            "memory key '{key}' must not start with reserved 'peer:' prefix"
        )));
    }
    Ok(())
}

/// Reject an LLM-supplied key that starts with the reserved compaction-mirror
/// prefix (#8645).
///
/// `compaction_summary_<id>` entries are the platform's per-conversation
/// summaries. They are conversation-scoped state, and the prompt path already
/// gates them by owning session (#6493); leaving the key/value tools open to
/// that prefix re-opens the same leak through another door. An unattributed
/// turn (cron, trigger, `agent_send`, REST, dashboard — `peer_id = None`) reads
/// the unscoped namespace, so `memory_recall` would surface another
/// conversation's summary into its prompt, and `memory_store` could plant one
/// that a later compaction read path trusts.
///
/// The prefix is the platform's own and was introduced together with the
/// mirror, so reserving it breaks no existing key. `session_` is **not**
/// reserved: that namespace predates the mirror, agents keep keys of that shape,
/// and #4869 writes the reset summaries there on purpose (#8645 review).
///
/// Only the unscoped namespace is reserved: a key on an attributed turn is
/// stored under `peer:{peer_id}:{key}`, which cannot collide with the
/// platform's `compaction_summary_{uuid}` entries, and refusing it there would
/// break legitimate peer-scoped keys of the same shape.
fn reject_compaction_prefix_in_key(
    key: &str,
    peer_id: Option<&str>,
) -> Result<(), kernel_handle::KernelOpError> {
    use kernel_handle::KernelOpError;
    if peer_id.is_none() && key.starts_with(librefang_memory::COMPACTION_SUMMARY_KEY_PREFIX) {
        return Err(KernelOpError::InvalidInput(format!(
            "memory key '{key}' must not start with reserved '{}' prefix",
            librefang_memory::COMPACTION_SUMMARY_KEY_PREFIX
        )));
    }
    Ok(())
}

/// Reject an empty memory key at the kernel-handle boundary (#5138).
///
/// `memory_store(key="", ...)` would otherwise land a row at
/// `(shared_agent, "")` and `memory_list(None)` would then surface a
/// nameless `""` entry. Mirrors the empty-`peer_id` rejection shape from
/// #5119 / #5071 so the substrate boundary uniformly refuses ambiguous
/// addressing.
fn reject_empty_key(key: &str) -> Result<(), kernel_handle::KernelOpError> {
    use kernel_handle::KernelOpError;
    if key.is_empty() {
        return Err(KernelOpError::InvalidInput(
            "memory key must not be empty".to_string(),
        ));
    }
    Ok(())
}

/// The memory-ACL namespace every semantic-memory call is gated on. Matches the
/// string the REST layer and the proactive-recall path already use, so one
/// `[[users]] memory_access` block governs the agent tools and the dashboard
/// identically.
const PROACTIVE_NAMESPACE: &str = "proactive";

/// Reject an empty / non-UUID caller agent id before it reaches the store.
///
/// Unlike the KV methods, semantic memory has no shared fallback namespace:
/// `ProactiveMemoryStore` parses `user_id` as an `AgentId`, so an unattributed
/// call has no meaningful scope and must fail rather than silently read or
/// write somebody else's memories.
fn require_agent_uuid(agent_id: &str) -> Result<AgentId, kernel_handle::KernelOpError> {
    use kernel_handle::KernelOpError;
    if agent_id.is_empty() {
        return Err(KernelOpError::InvalidInput(
            "agent_id must be a valid UUID string, got empty string".into(),
        ));
    }
    uuid::Uuid::parse_str(agent_id)
        .map(AgentId)
        .map_err(|e| KernelOpError::InvalidInput(format!("invalid agent_id '{agent_id}': {e}")))
}

/// Grant-everything ACL used when RBAC resolves to no policy.
///
/// `memory_acl_for_sender` returns `None` when `[[users]]` is unconfigured or
/// the sender could not be attributed. The KV tools treat that as "no per-user
/// restriction" (`enforce_memory_acl` returns `Ok(())`), and the semantic tools
/// must agree, or turning RBAC off would *tighten* memory access instead of
/// loosening it.
fn unrestricted_acl() -> UserMemoryAccess {
    UserMemoryAccess {
        readable_namespaces: vec!["*".into()],
        writable_namespaces: vec!["*".into()],
        pii_access: true,
        export_allowed: true,
        delete_allowed: true,
    }
}

/// The framing `peer_scoped_key` writes for a peer-scoped row: `peer:{escaped_pid}:{key}`.
///
/// Rows carrying it belong to that peer's namespace, never to the no-peer scope, so every read path that enumerates keys has to treat the range it covers as reserved.
const PEER_KEY_PREFIX: &str = "peer:";

/// Prefixes that are never addressable — and therefore never enumerable — from an unscoped call.
///
/// `peer:` covers every peer's namespace. `compaction_summary_` covers the platform's
/// per-conversation compaction mirrors (#8645): they live in the same unscoped namespace as
/// ordinary keys, but they belong to one conversation, so a tool call without peer attribution
/// must not see them. `session_` is *not* hidden — those keys are agent-visible, and #4869
/// writes the reset summaries there for the agent to recall (#8645 review).
///
/// Both the visibility predicate and the query-level exclusion are built from this list, so a
/// hidden range added here reaches the enumerating paths without a second edit to keep in step.
const UNSCOPED_HIDDEN_PREFIXES: [&str; 2] = [
    PEER_KEY_PREFIX,
    librefang_memory::COMPACTION_SUMMARY_KEY_PREFIX,
];

/// Map a stored key to the key the caller is allowed to see under `peer_id`, or `None` when the row belongs to a namespace the caller is not addressing.
///
/// Every key-enumerating read path (`memory_list`, `memory_keys_with_prefix`) resolves visibility through here, so the round-trip predicate itself exists once.
///
/// `memory_keys_with_prefix` also pushes the *drop set* of this function into its query, because its `limit` is applied by the store and a dropped row would otherwise take a slot.
/// That copy has to stay in step with this one, and the two directions are not symmetric: an exclusion narrower than this predicate only under-counts a hint (the `filter_map` below still drops the row), while one wider than it silently loses a key the caller can see, because nothing downstream can bring back a row the query never returned.
/// `test_memory_keys_with_prefix_agrees_with_memory_list_on_visibility` pins the agreement between the two.
///
/// SECURITY (#5120 read-side residual): the write path rejects `peer:`-prefixed keys, but rows planted *before* the fix can still sit at `peer:{x}:...` in the shared substrate.
/// A peer's row is recognised by stripping the `peer:{escaped_pid}:` framing (#6100 covers the escaping) and then requiring the recovered inner key to round-trip back through the *now-strict* `peer_scoped_key(inner, Some(pid))` to the exact stored key.
/// That drops any recovered inner key which is itself `peer:`-prefixed (nested / double-scoped plants like `peer:victim:peer:other:k`) or otherwise malformed, so no read path can enumerate a structurally impossible row.
/// With no peer scope, rows carrying the reserved framing are excluded outright.
///
/// RESIDUAL (documented in CHANGELOG, maintainer sign-off): a pre-fix plant written by a `None`-scope agent at the *exact* bytes `peer:{colon-free-pid}:{non-peer-key}` is byte-identical to a row `pid` legitimately wrote post-fix — no in-code predicate can separate the two without a writer-attribution column.
/// Distinguishing those requires a one-shot DB scrub of `key LIKE 'peer:%'` on the shared-memory agent id; it is out of scope for an in-code substrate-boundary fix.
fn peer_visible_key(stored: &str, peer_id: Option<&str>) -> Option<String> {
    match peer_id {
        Some(pid) => {
            let prefix = format!("{PEER_KEY_PREFIX}{}:", escape_peer_id(pid));
            let inner = stored.strip_prefix(&prefix)?;
            match peer_scoped_key(inner, Some(pid)) {
                Ok(canonical) if canonical == stored => Some(inner.to_string()),
                _ => None,
            }
        }
        // With no peer scope, every hidden prefix is excluded outright: the `peer:` framing of
        // other namespaces and the platform's `compaction_summary_<uuid>` mirrors (#8645), which
        // live in this very namespace but belong to one conversation.
        None => (!UNSCOPED_HIDDEN_PREFIXES
            .iter()
            .any(|prefix| stored.starts_with(prefix)))
        .then(|| stored.to_string()),
    }
}

impl LibreFangKernel {
    /// Publish a `MemoryUpdate` event so triggers can react to a committed key/value change.
    fn publish_memory_update(&self, agent_id: AgentId, key: String, operation: MemoryOperation) {
        let event = Event::new(
            agent_id,
            EventTarget::Broadcast,
            EventPayload::MemoryUpdate(MemoryDelta {
                operation,
                key,
                agent_id,
            }),
        );
        let Some(kernel) = self.self_handle.get().and_then(|weak| weak.upgrade()) else {
            return;
        };
        // Propagate trigger-chain depth across the spawn boundary (#3735).
        // Without this, a memory change made from inside a triggered agent would publish into a fresh top-level depth=0 scope, defeating the depth cap on chains that travel through memory updates.
        let parent_depth = PUBLISH_EVENT_DEPTH.try_with(|c| c.get()).unwrap_or(0);
        spawn_logged(
            "memory_event_publish",
            PUBLISH_EVENT_DEPTH.scope(std::cell::Cell::new(parent_depth), async move {
                kernel.publish_event(event).await;
            }),
        );
    }
}

#[async_trait]
impl kernel_handle::MemoryAccess for LibreFangKernel {
    fn memory_store(
        &self,
        key: &str,
        value: serde_json::Value,
        agent_id: Option<&str>,
        peer_id: Option<&str>,
    ) -> Result<(), kernel_handle::KernelOpError> {
        use kernel_handle::KernelOpError;
        reject_empty_key(key)?;
        reject_peer_prefix_in_key(key)?;
        reject_compaction_prefix_in_key(key, peer_id)?;
        reject_bad_peer_id(peer_id)?;
        let agent_id = resolve_agent_id(agent_id)?;
        let scoped = peer_scoped_key(key, peer_id)?;
        // Derive Created vs Updated from the same transaction that performs
        // the write (#5138). The old `structured_get` pre-read then
        // `structured_set` raced: two concurrent first-time writes both saw
        // `had_old=false` and both published `Created`, and a write that
        // lost the SQLite race still announced its own value as `Created`
        // with no payload while triggers read the *other* writer's value.
        // `set_returning_existed` checks existence and writes atomically,
        // so the published operation reflects the committed transition. It
        // also enforces `MAX_KV_VALUE_BYTES`, surfacing an over-limit blob
        // as `InvalidInput` (#5138) before it can wedge the substrate.
        let had_old = self
            .memory
            .substrate
            .structured_set_returning_existed(agent_id, &scoped, value)
            .map_err(|e| match e {
                KernelOpError::InvalidInput(_) => e,
                other => KernelOpError::Internal(format!("Memory store failed: {other}")),
            })?;

        tracing::debug!(
            key = %scoped,
            agent_id = %agent_id,
            peer_id = ?peer_id,
            "memory_store: wrote key to KV namespace"
        );

        self.publish_memory_update(
            agent_id,
            scoped,
            if had_old {
                MemoryOperation::Updated
            } else {
                MemoryOperation::Created
            },
        );
        Ok(())
    }

    fn memory_recall(
        &self,
        key: &str,
        agent_id: Option<&str>,
        peer_id: Option<&str>,
    ) -> Result<Option<serde_json::Value>, kernel_handle::KernelOpError> {
        use kernel_handle::KernelOpError;
        reject_empty_key(key)?;
        reject_peer_prefix_in_key(key)?;
        reject_compaction_prefix_in_key(key, peer_id)?;
        reject_bad_peer_id(peer_id)?;
        let agent_id = resolve_agent_id(agent_id)?;
        let scoped = peer_scoped_key(key, peer_id)?;
        let value = self
            .memory
            .substrate
            .structured_get(agent_id, &scoped)
            .map_err(|e| KernelOpError::Internal(format!("Memory recall failed: {e}")))?;
        // Upgrade-compat fallback: if agent-scoped lookup misses, try the
        // pre-#5070 shared namespace. This preserves access to rows written
        // before per-agent isolation shipped. Remove after a release cycle.
        if value.is_none() && agent_id != shared_memory_agent_id() {
            let shared_id = shared_memory_agent_id();
            if let Ok(Some(legacy_val)) = self.memory.substrate.structured_get(shared_id, &scoped) {
                tracing::warn!(
                    key = %scoped,
                    ?agent_id,
                    "memory_recall: found value in deprecated shared namespace; \
                     run a re-key migration to move data into the per-agent namespace"
                );
                return Ok(Some(legacy_val));
            }
        }
        Ok(value)
    }

    fn memory_list(
        &self,
        agent_id: Option<&str>,
        peer_id: Option<&str>,
    ) -> Result<Vec<String>, kernel_handle::KernelOpError> {
        use kernel_handle::KernelOpError;
        // (#5119 / #6100) A colon-bearing query is now allowed but stays isolated: `peer_visible_key` builds the recovery prefix from the *escaped* peer_id, so a Slack-style `T1:U2` lists under `peer:T1%3AU2:` and can never strip `peer:T1:` off peer `T1`'s rows (and vice-versa).
        // An empty `peer_id` is still rejected before the filter runs.
        reject_bad_peer_id(peer_id)?;
        let agent_id = resolve_agent_id(agent_id)?;
        let all_keys = self
            .memory
            .substrate
            .list_keys(agent_id)
            .map_err(|e| KernelOpError::Internal(format!("Memory list failed: {e}")))?;
        Ok(all_keys
            .into_iter()
            .filter_map(|k| peer_visible_key(&k, peer_id))
            .collect())
    }

    fn memory_delete(
        &self,
        key: &str,
        agent_id: Option<&str>,
        peer_id: Option<&str>,
    ) -> Result<bool, kernel_handle::KernelOpError> {
        use kernel_handle::KernelOpError;
        reject_empty_key(key)?;
        reject_peer_prefix_in_key(key)?;
        reject_compaction_prefix_in_key(key, peer_id)?;
        reject_bad_peer_id(peer_id)?;
        let agent_id = resolve_agent_id(agent_id)?;
        let scoped = peer_scoped_key(key, peer_id)?;
        let existed = self
            .memory
            .substrate
            .structured_delete_returning_existed(agent_id, &scoped)
            .map_err(|e| KernelOpError::Internal(format!("Memory delete failed: {e}")))?;
        if existed {
            tracing::debug!(
                key = %scoped,
                agent_id = %agent_id,
                peer_id = ?peer_id,
                "memory_delete: removed key from KV namespace"
            );
            self.publish_memory_update(agent_id, scoped, MemoryOperation::Deleted);
        }
        Ok(existed)
    }

    fn memory_keys_with_prefix(
        &self,
        prefix: &str,
        agent_id: Option<&str>,
        peer_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>, kernel_handle::KernelOpError> {
        use kernel_handle::KernelOpError;
        reject_bad_peer_id(peer_id)?;
        let agent_id = resolve_agent_id(agent_id)?;
        // Frame the probe exactly the way `memory_recall` addresses a key: a peer's rows live under `peer:{escaped_pid}:`, so probing the bare prefix would match every peer's keys and hand one peer another's key names.
        let scoped_prefix = match peer_id {
            Some(pid) => format!("{PEER_KEY_PREFIX}{}:{prefix}", escape_peer_id(pid)),
            None => prefix.to_string(),
        };
        // Every row `peer_visible_key` drops has to be excluded *inside* the query rather than after it: `limit` is applied by the store, so a dropped row would otherwise take a slot and hide a key this caller can address (#8625 review).
        // The no-peer scope hides exactly `UNSCOPED_HIDDEN_PREFIXES` — the `peer:` framing and the platform's `compaction_summary_` mirrors — and both ranges go into the same statement.
        // With a peer scope every framed row is the caller's own, except the pre-fix nested plants (#5120) whose inner key is itself `peer:`-prefixed — exactly the rows covered by the second framing.
        // `test_memory_keys_with_prefix_agrees_with_memory_list_on_visibility` checks the agreement in both scopes.
        let invisible: Vec<String> = match peer_id {
            Some(pid) => vec![format!(
                "{PEER_KEY_PREFIX}{}:{PEER_KEY_PREFIX}",
                escape_peer_id(pid)
            )],
            None => UNSCOPED_HIDDEN_PREFIXES
                .iter()
                .map(|prefix| (*prefix).to_string())
                .collect(),
        };
        let invisible: Vec<&str> = invisible.iter().map(String::as_str).collect();
        let stored = self
            .memory
            .substrate
            .list_keys_with_prefix_excluding(agent_id, &scoped_prefix, &invisible, limit)
            .map_err(|e| KernelOpError::Internal(format!("Memory key lookup failed: {e}")))?;
        Ok(stored
            .into_iter()
            .filter_map(|k| peer_visible_key(&k, peer_id))
            .collect())
    }

    // ------------------------------------------------------------------
    // Semantic (vector) memory (#7808)
    // ------------------------------------------------------------------

    async fn memory_semantic_search(
        &self,
        query: &str,
        agent_id: &str,
        limit: usize,
        min_confidence: Option<f32>,
        min_similarity: Option<f32>,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> Result<Vec<librefang_types::memory::MemoryItem>, kernel_handle::KernelOpError> {
        let agent = require_agent_uuid(agent_id)?;
        let store = self.require_proactive_store()?;
        let guard = self.semantic_memory_guard(sender_id, channel);
        // Per-call argument wins; otherwise the agent's own manifest floor,
        // otherwise the deployment default resolved inside the store (#7808).
        let floor = min_similarity.or_else(|| self.resolved_min_similarity(agent));
        let items = store
            .search_with_guard(query, &agent.to_string(), limit, floor, &guard)
            .await?;
        Ok(match min_confidence {
            // A fragment with no stored confidence predates confidence
            // tracking; keep it rather than silently deleting history from the
            // caller's view when a floor is requested.
            Some(floor) => items
                .into_iter()
                .filter(|i| i.confidence.is_none_or(|c| c >= floor))
                .collect(),
            None => items,
        })
    }

    async fn memory_semantic_add(
        &self,
        content: &str,
        agent_id: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> Result<Vec<librefang_types::memory::MemoryItem>, kernel_handle::KernelOpError> {
        let agent = require_agent_uuid(agent_id)?;
        let store = self.require_proactive_store()?;
        let guard = self.semantic_memory_guard(sender_id, channel);
        // Shaped as one user-role message so the extractor sees the same input
        // shape `POST /api/memory` feeds it.
        let messages = vec![serde_json::json!({ "role": "user", "content": content })];
        store
            .add_with_guard(&messages, &agent.to_string(), &guard)
            .await
    }

    async fn memory_semantic_forget(
        &self,
        memory_id: &str,
        agent_id: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> Result<bool, kernel_handle::KernelOpError> {
        let agent = require_agent_uuid(agent_id)?;
        let store = self.require_proactive_store()?;
        let guard = self.semantic_memory_guard(sender_id, channel);
        store
            .delete_with_guard(memory_id, &agent.to_string(), &guard)
            .await
    }

    async fn memory_semantic_stats(
        &self,
        agent_id: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> Result<serde_json::Value, kernel_handle::KernelOpError> {
        use kernel_handle::KernelOpError;
        let agent = require_agent_uuid(agent_id)?;
        let store = self.require_proactive_store()?;
        let guard = self.semantic_memory_guard(sender_id, channel);
        // `stats` has no `_with_guard` wrapper in `librefang-memory` because no
        // caller needed one before; counts are still a read of the `proactive`
        // namespace, so gate it here rather than leaving the one unguarded
        // semantic read on the trait.
        if let librefang_memory::namespace_acl::NamespaceGate::Deny(reason) =
            guard.check_read(PROACTIVE_NAMESPACE)
        {
            return Err(KernelOpError::AuthDenied(reason));
        }
        let stats = store.stats(&agent.to_string()).await?;
        // #3298: `MemoryStats::categories` is a `HashMap`, so its iteration
        // order varies per process. Re-key through a `BTreeMap` so the rendered
        // tool result is byte-identical run to run — this result lands in the
        // message history and a reordered one invalidates the provider prompt
        // cache for every later turn in the conversation.
        let categories: BTreeMap<&String, &usize> = stats.categories.iter().collect();
        Ok(serde_json::json!({
            "total": stats.total,
            "user_count": stats.user_count,
            "session_count": stats.session_count,
            "agent_count": stats.agent_count,
            "categories": categories,
            "enabled": stats.enabled,
            "auto_memorize_enabled": stats.auto_memorize_enabled,
            "auto_retrieve_enabled": stats.auto_retrieve_enabled,
            "llm_extraction": stats.llm_extraction,
        }))
    }

    async fn memory_semantic_duplicates(
        &self,
        agent_id: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> Result<Vec<Vec<librefang_types::memory::MemoryItem>>, kernel_handle::KernelOpError> {
        let agent = require_agent_uuid(agent_id)?;
        let store = self.require_proactive_store()?;
        let guard = self.semantic_memory_guard(sender_id, channel);
        Ok(store
            .find_duplicates_with_guard(&agent.to_string(), None, &guard)
            .await?)
    }

    async fn memory_semantic_consolidate(
        &self,
        agent_id: &str,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> Result<u64, kernel_handle::KernelOpError> {
        use kernel_handle::KernelOpError;
        let agent = require_agent_uuid(agent_id)?;
        let store = self.require_proactive_store()?;

        // The opt-in is checked here, in front of the store call, and NOT only
        // by omitting the tool from `available_tools` (#7808). Advertising is
        // a prompt-shaping decision; this is the enforcement. A tool name can
        // still arrive from a replayed transcript, a `tool_load` on a cached
        // name, a hand or skill that hardcodes it, or a manifest edited between
        // the two — and every one of those paths reaches dispatch without ever
        // consulting the advertised list.
        if !self.allows_self_consolidation(agent) {
            return Err(KernelOpError::AuthDenied(format!(
                "agent {agent} may not consolidate its own semantic memory: set \
                 `[proactive_memory] allow_self_consolidation = true` in that agent's agent.toml \
                 (not config.toml) to allow it. Consolidation merges near-duplicate groups across \
                 the whole store and soft-deletes every member but the newest. \
                 `memory_semantic_duplicates` reports the same groups without changing anything."
            )));
        }

        let guard = self.semantic_memory_guard(sender_id, channel);
        Ok(store
            .consolidate_with_guard(&agent.to_string(), &guard)
            .await?)
    }

    fn memory_acl_for_sender(
        &self,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> Option<librefang_types::user_policy::UserMemoryAccess> {
        if !self.security.auth.is_enabled() {
            return None;
        }
        let user_id = self.security.auth.resolve_user(sender_id, channel)?;
        self.security.auth.memory_acl_for(user_id)
    }
}

impl LibreFangKernel {
    /// Borrow the proactive-memory store, or report it as unavailable.
    ///
    /// The store is a `OnceLock` filled during boot only when
    /// `[proactive_memory] enabled = true`, so "semantic memory is switched
    /// off" has to surface as `Unavailable` (503-shaped) rather than as an
    /// empty result set — an agent told "no memories found" would conclude the
    /// store is empty and stop asking.
    fn require_proactive_store(
        &self,
    ) -> Result<&std::sync::Arc<librefang_memory::ProactiveMemoryStore>, kernel_handle::KernelOpError>
    {
        use crate::MemorySubsystemApi;
        self.proactive_store().ok_or_else(|| {
            kernel_handle::KernelOpError::unavailable(
                "semantic memory (enable [proactive_memory] in config.toml)",
            )
        })
    }

    /// Whether `agent` has opted in to consolidating its own semantic memory
    /// unattended (#7808).
    ///
    /// An agent with no registry entry answers `false`: a caller the kernel
    /// cannot resolve to a manifest is exactly the caller whose opt-in cannot
    /// be confirmed, and this gate must fail closed.
    pub(crate) fn allows_self_consolidation(&self, agent: AgentId) -> bool {
        self.agents.registry.get(agent).is_some_and(|entry| {
            entry
                .manifest
                .proactive_memory
                .resolve_allow_self_consolidation()
        })
    }

    /// Resolve `agent`'s effective similarity floor: manifest override, else
    /// the kernel-global `[proactive_memory] min_similarity` (#7808).
    fn resolved_min_similarity(&self, agent: AgentId) -> Option<f32> {
        let cfg = self.config.load();
        match self.agents.registry.get(agent) {
            Some(entry) => entry
                .manifest
                .proactive_memory
                .resolve_min_similarity(&cfg.proactive_memory),
            None => cfg.proactive_memory.min_similarity,
        }
    }

    /// Resolve the per-user memory ACL for a sender into a namespace guard.
    ///
    /// Falls back to [`unrestricted_acl`] when RBAC is off or the sender is
    /// unattributed, matching the KV tools' `enforce_memory_acl` contract.
    fn semantic_memory_guard(
        &self,
        sender_id: Option<&str>,
        channel: Option<&str>,
    ) -> MemoryNamespaceGuard {
        use kernel_handle::MemoryAccess;
        MemoryNamespaceGuard::new(
            self.memory_acl_for_sender(sender_id, channel)
                .unwrap_or_else(unrestricted_acl),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #8645: the compaction-mirror namespace is platform-owned, so the
    /// key/value tools must not read or write it — an unattributed turn would
    /// otherwise surface another conversation's summary (the leak #6493 closed
    /// on the prompt path) or plant one.
    #[test]
    fn the_reserved_compaction_prefix_is_refused() {
        assert!(reject_compaction_prefix_in_key("compaction_summary_abc", None).is_err());
        assert!(reject_compaction_prefix_in_key(
            &format!(
                "{}{}",
                librefang_memory::COMPACTION_SUMMARY_KEY_PREFIX,
                "0192-uuid"
            ),
            None
        )
        .is_err());
        // Ordinary keys stay allowed, including ones that merely contain the
        // reserved word and the agent-visible `session_` namespace (#4869).
        assert!(reject_compaction_prefix_in_key("user_name", None).is_ok());
        assert!(reject_compaction_prefix_in_key("my_session_note", None).is_ok());
        assert!(reject_compaction_prefix_in_key("session_notes", None).is_ok());
        assert!(reject_compaction_prefix_in_key("session_count", None).is_ok());
        // An attributed turn writes under `peer:...:` and cannot collide with
        // the platform's unscoped mirrors, so its keys are none of our
        // business — refusing them here broke legitimate peer-scoped keys.
        assert!(
            reject_compaction_prefix_in_key("compaction_summary_notes", Some("@alice")).is_ok()
        );
    }
}
