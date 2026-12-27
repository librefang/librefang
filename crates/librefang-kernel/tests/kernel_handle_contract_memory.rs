//! Contract tests for the MemoryAccess trait — per-agent isolation,
//! cross-agent prevention, invalid-input rejection, legacy fallback,
//! and shared-namespace backward compatibility.

use librefang_kernel_handle::KernelHandle;

mod common;

use common::boot_kernel as boot;

const AGENT_A: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaa1";
const AGENT_B: &str = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbb1";

#[test]
fn test_per_agent_isolation_writes_and_recalls() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    // Agent A writes
    kh.memory_store("key1", serde_json::json!("a-val"), Some(AGENT_A), None)
        .unwrap();
    // Agent B writes different value under same key
    kh.memory_store("key1", serde_json::json!("b-val"), Some(AGENT_B), None)
        .unwrap();

    // Each agent sees only its own value
    assert_eq!(
        kh.memory_recall("key1", Some(AGENT_A), None).unwrap(),
        Some(serde_json::json!("a-val"))
    );
    assert_eq!(
        kh.memory_recall("key1", Some(AGENT_B), None).unwrap(),
        Some(serde_json::json!("b-val"))
    );
    // None (shared namespace) is independent
    assert_eq!(kh.memory_recall("key1", None, None).unwrap(), None);
}

#[test]
fn test_per_agent_isolation_prevents_cross_agent_read() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    kh.memory_store("secret", serde_json::json!("a-data"), Some(AGENT_A), None)
        .unwrap();
    assert_eq!(
        kh.memory_recall("secret", Some(AGENT_B), None).unwrap(),
        None,
        "Agent B must not read Agent A's data"
    );
}

#[test]
fn test_per_agent_isolation_prevents_cross_agent_list() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    kh.memory_store("a-key", serde_json::json!(1), Some(AGENT_A), None)
        .unwrap();
    kh.memory_store("b-key", serde_json::json!(2), Some(AGENT_B), None)
        .unwrap();

    let a_keys = kh.memory_list(Some(AGENT_A), None).unwrap();
    let b_keys = kh.memory_list(Some(AGENT_B), None).unwrap();
    assert!(a_keys.contains(&"a-key".to_string()));
    assert!(!a_keys.contains(&"b-key".to_string()));
    assert!(b_keys.contains(&"b-key".to_string()));
    assert!(!b_keys.contains(&"a-key".to_string()));
}

#[test]
fn test_invalid_agent_id_returns_error() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    let err = kh
        .memory_store("k", serde_json::json!(1), Some("not-a-uuid"), None)
        .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("invalid agent_id"),
        "Expected InvalidInput for invalid agent_id, got: {msg}"
    );
}

#[test]
fn test_empty_agent_id_returns_error() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    let err = kh
        .memory_store("k", serde_json::json!(1), Some(""), None)
        .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("empty string"),
        "Expected InvalidInput for empty agent_id, got: {msg}"
    );
}

#[test]
fn test_cross_agent_and_cross_peer_composition() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    // Agent A stores peer-scoped "pref" under peer-1
    kh.memory_store(
        "pref",
        serde_json::json!("a-pref"),
        Some(AGENT_A),
        Some("peer-1"),
    )
    .unwrap();
    // Agent B stores the SAME peer and key
    kh.memory_store(
        "pref",
        serde_json::json!("b-pref"),
        Some(AGENT_B),
        Some("peer-1"),
    )
    .unwrap();

    assert_eq!(
        kh.memory_recall("pref", Some(AGENT_A), Some("peer-1"))
            .unwrap(),
        Some(serde_json::json!("a-pref"))
    );
    assert_eq!(
        kh.memory_recall("pref", Some(AGENT_B), Some("peer-1"))
            .unwrap(),
        Some(serde_json::json!("b-pref"))
    );
    // Agent B must not see Agent A's peer-scoped key
    assert_eq!(
        kh.memory_recall("pref", Some(AGENT_B), Some("peer-1"))
            .unwrap(),
        Some(serde_json::json!("b-pref")),
        "Agent B must not see Agent A's peer-scoped key"
    );
}

#[test]
fn test_shared_namespace_still_works_for_backward_compat() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    // agent_id=None writes to shared namespace
    kh.memory_store("global", serde_json::json!("v"), None, None)
        .unwrap();
    assert_eq!(
        kh.memory_recall("global", None, None).unwrap(),
        Some(serde_json::json!("v"))
    );
}

#[test]
fn test_memory_store_recall_isolates_peer_namespaces() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    kh.memory_store("k", serde_json::json!("a"), None, Some("peer-a"))
        .unwrap();
    kh.memory_store("k", serde_json::json!("b"), None, Some("peer-b"))
        .unwrap();

    // Peer-a sees its own value
    assert_eq!(
        kh.memory_recall("k", None, Some("peer-a")).unwrap(),
        Some(serde_json::json!("a"))
    );
    // Peer-b sees its own value
    assert_eq!(
        kh.memory_recall("k", None, Some("peer-b")).unwrap(),
        Some(serde_json::json!("b"))
    );
    // Unscoped none sees neither (both are peer-scoped)
    assert_eq!(kh.memory_recall("k", None, None).unwrap(), None);
}

#[test]
fn test_memory_list_separates_global_and_peer_keys() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    kh.memory_store("global", serde_json::json!(1), None, None)
        .unwrap();
    kh.memory_store("peer-k", serde_json::json!(2), None, Some("peer-x"))
        .unwrap();

    // Global list (no peer_id) hides peer-scoped keys
    let global_keys = kh.memory_list(None, None).unwrap();
    assert!(global_keys.contains(&"global".to_string()));
    assert!(!global_keys.contains(&"peer-k".to_string()));

    // Peer-scoped list shows the prefixed key stripped
    let peer_keys = kh.memory_list(None, Some("peer-x")).unwrap();
    assert!(peer_keys.contains(&"peer-k".to_string()));
    assert!(!peer_keys.contains(&"global".to_string()));
}

#[test]
fn test_memory_keys_with_prefix_stays_inside_the_caller_scope() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    // Every decoy shares the probe prefix and differs from the intended row in exactly one half of the scope — the agent, the peer, or neither — so a hint lookup that dropped either half would surface one of them (#8625).
    kh.memory_store(
        "file-acme-success-story",
        serde_json::json!(1),
        Some(AGENT_A),
        Some("peer-x"),
    )
    .unwrap();
    kh.memory_store(
        "file-acme-success-story-docx",
        serde_json::json!(2),
        Some(AGENT_B),
        Some("peer-x"),
    )
    .unwrap();
    kh.memory_store(
        "file-acme-success-story-pdf",
        serde_json::json!(3),
        Some(AGENT_A),
        Some("peer-y"),
    )
    .unwrap();
    kh.memory_store(
        "file-acme-global",
        serde_json::json!(4),
        Some(AGENT_A),
        None,
    )
    .unwrap();
    kh.memory_store("file-acme-shared", serde_json::json!(5), None, None)
        .unwrap();

    assert_eq!(
        kh.memory_keys_with_prefix("file-acme", Some(AGENT_A), Some("peer-x"), 5)
            .unwrap(),
        ["file-acme-success-story"],
        "a peer-scoped probe must return only the caller's own agent+peer keys"
    );

    // No peer scope means the caller's global rows only: peer-framed rows are invisible even though their stored form starts with the bare probe.
    assert_eq!(
        kh.memory_keys_with_prefix("file-acme", Some(AGENT_A), None, 5)
            .unwrap(),
        ["file-acme-global"],
        "an unscoped probe must not reach peer namespaces or the shared namespace"
    );

    // The limit is pushed down to the query, so it bounds the returned keys.
    kh.memory_store(
        "file-acme-two",
        serde_json::json!(6),
        Some(AGENT_A),
        Some("peer-x"),
    )
    .unwrap();
    assert_eq!(
        kh.memory_keys_with_prefix("file-acme", Some(AGENT_A), Some("peer-x"), 1)
            .unwrap()
            .len(),
        1
    );
}

/// The no-peer scope must not spend its `limit` on rows it is about to discard (#8625 review).
///
/// The framing `peer:{pid}:` lives inside the owning agent's namespace, so a bare probe over a key like `peer-config` walks straight into it: without the exclusion the two peer rows below fill the two requested slots, the visible `peerA-global` is never looked at, and the hint reports nothing as "close" to a key it has in front of it.
#[test]
fn test_memory_keys_with_prefix_does_not_spend_the_limit_on_invisible_rows() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    // The framing is written by the kernel, not by the caller: a caller key may not start with `peer:` (rejected at the write boundary), so these two rows reach the agent's namespace through peer `p1`.
    kh.memory_store("k1", serde_json::json!(1), Some(AGENT_A), Some("p1"))
        .unwrap();
    kh.memory_store("k2", serde_json::json!(2), Some(AGENT_A), Some("p1"))
        .unwrap();
    kh.memory_store("peerA-global", serde_json::json!(3), Some(AGENT_A), None)
        .unwrap();

    assert_eq!(
        kh.memory_keys_with_prefix("peer", Some(AGENT_A), None, 2)
            .unwrap(),
        ["peerA-global"],
        "the two peer-framed rows must not consume the limit meant for visible keys"
    );

    // The same rows are reachable from inside peer `p1`, stripped back to the names that peer knows, limit included.
    assert_eq!(
        kh.memory_keys_with_prefix("k", Some(AGENT_A), Some("p1"), 2)
            .unwrap(),
        ["k1", "k2"]
    );

    // The peer-scope half of the same class: a pre-fix nested plant (#5120) is dropped by the round-trip guard, and it sorts ahead of the legitimate `peerabc` row, so it would take the single requested slot and hide a key the caller can address.
    let substrate = MemorySubsystemApi::substrate_ref(&kernel);
    kh.memory_store("peerabc", serde_json::json!(4), None, Some("p1"))
        .unwrap();
    substrate
        .structured_set(
            shared_mem_agent_id(),
            "peer:p1:peer:other:secret",
            serde_json::json!("planted-nested"),
        )
        .expect("plant nested pre-fix row");
    assert_eq!(
        kh.memory_keys_with_prefix("peer", None, Some("p1"), 1)
            .unwrap(),
        ["peerabc"],
        "a dropped pre-fix plant must not consume the limit meant for visible keys"
    );
}

#[test]
fn test_memory_recall_nonexistent_key_returns_none() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    assert_eq!(
        kh.memory_recall("nonexistent", None, None)
            .expect("recall nonexistent"),
        None
    );
    assert_eq!(
        kh.memory_recall("nonexistent", None, Some("peer-x"))
            .expect("recall nonexistent peer"),
        None
    );
}

#[test]
fn test_memory_recall_falls_back_to_legacy_shared_namespace() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    // Write directly to the shared namespace via the trait
    kh.memory_store("legacy_k", serde_json::json!("legacy"), None, None)
        .unwrap();
    // Per-agent recall misses the agent's own row but should fall back
    assert_eq!(
        kh.memory_recall("legacy_k", Some(AGENT_A), None).unwrap(),
        Some(serde_json::json!("legacy"))
    );
}

// ---------------------------------------------------------------------------
// SECURITY (#5119 + #5120 + #6100) — empty peer_id + `peer:` key prefix are
// rejected at the kernel-handle boundary so the tool layer can't (a) plant rows
// that surface to `memory_list(Some("victim"))` as if "victim" wrote them, or
// (b) split the global namespace via an empty peer. Colon-bearing peer_ids are
// no longer rejected (they locked out Matrix, #6100); instead they are
// percent-encoded so two distinct peer_ids that share a colon prefix still map
// to disjoint namespaces. Tests assert the SIDE EFFECT (the victim's list stays
// empty / the foreign peer's rows never surface), not just the error variant.
// ---------------------------------------------------------------------------

use librefang_kernel::MemorySubsystemApi;
use librefang_kernel_handle::KernelOpError;
use librefang_types::agent::AgentId;

/// The well-known shared-memory agent id (`00000000-0000-0000-0000-000000000001`).
/// `librefang_kernel::shared_memory_agent_id()` is crate-private, so the
/// integration test reconstructs the documented constant directly.
fn shared_mem_agent_id() -> AgentId {
    AgentId(uuid::Uuid::from_bytes([
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01,
    ]))
}

#[test]
fn test_memory_store_rejects_peer_prefix_key() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    let err = kh
        .memory_store(
            "peer:victim:user_name",
            serde_json::json!("planted"),
            None,
            None,
        )
        .expect_err("LLM-supplied 'peer:' key must be rejected (#5120)");
    assert!(
        matches!(err, KernelOpError::InvalidInput(_)),
        "expected InvalidInput, got {err:?}"
    );

    // SIDE EFFECT: the planted row truly didn't land — `victim`'s namespace
    // must stay empty.
    let victim_keys = kh
        .memory_list(None, Some("victim"))
        .expect("list as victim must succeed when victim never wrote anything");
    assert!(
        victim_keys.is_empty(),
        "planted peer-prefixed row leaked to victim: {victim_keys:?}"
    );
}

#[test]
fn test_memory_recall_rejects_peer_prefix_key() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    let err = kh
        .memory_recall("peer:victim:user_name", None, None)
        .expect_err("LLM-supplied 'peer:' key must be rejected on recall (#5120)");
    assert!(
        matches!(err, KernelOpError::InvalidInput(_)),
        "expected InvalidInput, got {err:?}"
    );
}

#[test]
fn test_memory_colon_peer_id_round_trips_and_stays_isolated() {
    // (#6100) Colon-bearing peer_ids (Matrix `@user:matrix.org`, Slack
    // `T1:U2`) must work end-to-end now: store, recall, and list all succeed,
    // and a peer whose id is a colon-prefix of another must NOT see its rows.
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    // Matrix-style peer round-trips.
    kh.memory_store(
        "car",
        serde_json::json!("blue"),
        None,
        Some("@user:matrix.org"),
    )
    .expect("colon-bearing (Matrix) peer_id must be accepted on store (#6100)");
    assert_eq!(
        kh.memory_recall("car", None, Some("@user:matrix.org"))
            .expect("recall colon peer"),
        Some(serde_json::json!("blue"))
    );
    assert_eq!(
        kh.memory_list(None, Some("@user:matrix.org"))
            .expect("list colon peer"),
        vec!["car".to_string()]
    );

    // Isolation: peer `T1:U2` writes; the colon-prefix peer `T1` must not see
    // it (the escaped `peer:T1%3AU2:` prefix can't be stripped by `peer:T1:`).
    kh.memory_store("secret", serde_json::json!("x"), None, Some("T1:U2"))
        .expect("colon-bearing (Slack) peer_id must be accepted on store (#6100)");
    let t1_keys = kh
        .memory_list(None, Some("T1"))
        .expect("list as T1 must succeed");
    assert!(
        !t1_keys.contains(&"secret".to_string()),
        "peer T1:U2's row leaked to colon-prefix peer T1: {t1_keys:?}"
    );
}

#[test]
fn test_memory_store_rejects_empty_peer_id() {
    // (#5119 / review #3) An empty peer_id passes a naive `contains(':')`
    // check but yields `peer::{key}`, ambiguous with a `None`-scope key
    // literally named `:{key}`. It must be rejected, and nothing must land.
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    let store_err = kh
        .memory_store("user_name", serde_json::json!("alice"), None, Some(""))
        .expect_err("empty peer_id must be rejected on store (#5119)");
    assert!(
        matches!(store_err, KernelOpError::InvalidInput(_)),
        "expected InvalidInput, got {store_err:?}"
    );

    let recall_err = kh
        .memory_recall("user_name", None, Some(""))
        .expect_err("empty peer_id must be rejected on recall (#5119)");
    assert!(matches!(recall_err, KernelOpError::InvalidInput(_)));

    let list_err = kh
        .memory_list(None, Some(""))
        .expect_err("empty peer_id must be rejected on list (#5119)");
    assert!(matches!(list_err, KernelOpError::InvalidInput(_)));

    // SIDE EFFECT: the global namespace was never written through the
    // ambiguous empty-peer path.
    let global_keys = kh.memory_list(None, None).expect("list global");
    assert!(
        global_keys.is_empty(),
        "empty-peer_id store leaked into global scope: {global_keys:?}"
    );
}

#[test]
fn test_memory_store_with_clean_peer_id_still_works() {
    // Sanity: the rejection logic must not affect legitimate (colon-free,
    // non-empty) peer_ids carrying a non-`peer:` key.
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    kh.memory_store("user_name", serde_json::json!("alice"), None, Some("u"))
        .expect("colon-free peer_id with regular key must succeed");
    assert_eq!(
        kh.memory_recall("user_name", None, Some("u"))
            .expect("recall colon-free peer"),
        Some(serde_json::json!("alice"))
    );
    let keys = kh
        .memory_list(None, Some("u"))
        .expect("list colon-free peer");
    assert_eq!(keys, vec!["user_name".to_string()]);
}

#[test]
fn test_prefix_planted_rows_not_enumerable_via_tool_memory_list() {
    // The write path now rejects `peer:`-prefixed keys, but rows planted
    // *before* the fix can still sit at `peer:...` in the shared substrate.
    // Plant them via the raw substrate (simulating an on-disk pre-fix row)
    // and prove the tool-boundary `memory_list` round-trip guard refuses to
    // enumerate the structurally-impossible ones.
    let (kernel, _tmp) = boot();
    let agent_id = shared_mem_agent_id();
    let substrate = MemorySubsystemApi::substrate_ref(&kernel);

    // (1) Nested / double-scoped plant: even if an attacker had landed
    //     `peer:victim:peer:other:secret` pre-fix, listing as "victim" must
    //     not surface `peer:other:secret` — the recovered inner key is itself
    //     `peer:`-prefixed and fails the strict round-trip.
    substrate
        .structured_set(
            agent_id,
            "peer:victim:peer:other:secret",
            serde_json::json!("planted-nested"),
        )
        .expect("plant nested pre-fix row");

    // (2) Colon-collision plant (#5119 / #6100): a pre-fix Slack peer
    //     "victim:sub" writing `car` produced the raw key `peer:victim:sub:car`.
    //     Post-#6100 the same peer would store under the *escaped* prefix
    //     `peer:victim%3Asub:`, so listing as "victim:sub" must NOT strip the
    //     legacy raw row into view.
    substrate
        .structured_set(
            agent_id,
            "peer:victim:sub:car",
            serde_json::json!("planted-collision"),
        )
        .expect("plant colon-collision pre-fix row");

    let kh: &dyn KernelHandle = &kernel;

    // The legitimate `victim` peer lists its namespace. The nested plant's
    // recovered inner key `peer:other:secret` is dropped by the round-trip
    // guard, so it must NOT appear.
    let victim_keys = kh
        .memory_list(None, Some("victim"))
        .expect("list as victim must succeed");
    assert!(
        !victim_keys.iter().any(|k| k.starts_with("peer:")),
        "nested pre-fix plant enumerated to victim via tool path: {victim_keys:?}"
    );
    assert!(
        !victim_keys.contains(&"peer:other:secret".to_string()),
        "double-scoped plant leaked: {victim_keys:?}"
    );

    // The colon-bearing query is now accepted, but it lists under the escaped
    // prefix `peer:victim%3Asub:`, which never matches the raw legacy plant
    // `peer:victim:sub:car`. So the foreign/legacy row is still not stripped
    // into view — isolation is preserved by escaping rather than rejection.
    let collision = kh
        .memory_list(None, Some("victim:sub"))
        .expect("colon-bearing list query is accepted post-#6100");
    assert!(
        collision.is_empty(),
        "legacy raw plant `peer:victim:sub:car` leaked to escaped peer victim:sub: {collision:?}"
    );
}

// ---------------------------------------------------------------------------
// #5138 — substrate-boundary input validation + atomic RMW.
// ---------------------------------------------------------------------------

#[test]
fn test_memory_store_rejects_empty_key_5138() {
    // memory_store(key="") would land a row at (shared_agent, "") and
    // memory_list(None) would then surface a nameless "" entry.
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    let err = kh
        .memory_store("", serde_json::json!("x"), None, None)
        .expect_err("empty key must be rejected");
    assert!(matches!(err, KernelOpError::InvalidInput(_)), "got {err:?}");
    // The rejected write must not have created a "" key.
    let keys = kh.memory_list(None, None).expect("list global");
    assert!(
        !keys.iter().any(|k| k.is_empty()),
        "rejected empty-key write must not have landed a row: {keys:?}"
    );
    // Recall with an empty key is rejected symmetrically.
    let rerr = kh.memory_recall("", None, None);
    assert!(matches!(rerr, Err(KernelOpError::InvalidInput(_))));
}

#[test]
fn test_memory_store_rejects_oversized_value_5138() {
    // An agent (or a peer prompt coercing the agent) must not be able to
    // wedge the substrate with a giant blob. The cap is enforced at the
    // substrate before the INSERT, surfaced as InvalidInput.
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    // Comfortably over the 256 KiB cap.
    let big = serde_json::json!("z".repeat(300 * 1024));
    let err = kh
        .memory_store("huge", big, None, None)
        .expect_err("oversized value must be rejected");
    assert!(matches!(err, KernelOpError::InvalidInput(_)), "got {err:?}");
    // The rejected write must not have created the key.
    assert_eq!(
        kh.memory_recall("huge", None, None).expect("recall"),
        None,
        "oversized write must not have landed a row"
    );

    // A reasonably-sized value still works.
    kh.memory_store("ok", serde_json::json!("small"), None, None)
        .expect("normal value must still store");
    assert_eq!(
        kh.memory_recall("ok", None, None).expect("recall ok"),
        Some(serde_json::json!("small"))
    );
}

#[test]
fn test_concurrent_goal_update_loses_no_writes_5138() {
    use librefang_kernel_handle::GoalControl;

    // Seed two goals under the shared `__librefang_goals` key.
    let (kernel, _tmp) = boot();
    let shared = shared_mem_agent_id();
    let g1 = uuid::Uuid::new_v4().to_string();
    let g2 = uuid::Uuid::new_v4().to_string();
    MemorySubsystemApi::substrate_ref(&kernel)
        .structured_set(
            shared,
            "__librefang_goals",
            serde_json::json!([
                {"id": g1, "title": "one", "status": "pending", "progress": 0},
                {"id": g2, "title": "two", "status": "pending", "progress": 0},
            ]),
        )
        .expect("seed goals");

    // Two concurrent goal_update calls, each touching a *different* goal.
    // With the pre-fix get->mutate->set the second writer's blob clobbered
    // the first writer's edit (lost update). The transactional
    // structured_modify must preserve both.
    std::thread::scope(|s| {
        let k = &kernel;
        let g1 = g1.clone();
        let g2 = g2.clone();
        s.spawn(move || {
            for _ in 0..20 {
                let _ = k.goal_update(&g1, Some("in_progress"), Some(50));
            }
        });
        s.spawn(move || {
            for _ in 0..20 {
                let _ = k.goal_update(&g2, Some("completed"), Some(100));
            }
        });
    });

    let goals = match MemorySubsystemApi::substrate_ref(&kernel)
        .structured_get(shared, "__librefang_goals")
        .unwrap()
    {
        Some(serde_json::Value::Array(a)) => a,
        other => panic!("expected array, got {other:?}"),
    };
    assert_eq!(goals.len(), 2, "no goal may be dropped");
    let find = |id: &str| {
        goals
            .iter()
            .find(|g| g["id"].as_str() == Some(id))
            .cloned()
            .unwrap_or_else(|| panic!("goal {id} lost"))
    };
    let goal1 = find(&g1);
    let goal2 = find(&g2);
    assert_eq!(
        goal1["status"], "in_progress",
        "writer 1's update was clobbered by writer 2: {goal1:?}"
    );
    assert_eq!(
        goal2["status"], "completed",
        "writer 2's update was clobbered by writer 1: {goal2:?}"
    );
}

#[test]
fn test_memory_store_rejects_compaction_summary_prefix_key() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;
    use librefang_memory::COMPACTION_SUMMARY_KEY_PREFIX;

    let err = kh
        .memory_store(
            &format!("{COMPACTION_SUMMARY_KEY_PREFIX}0192-uuid"),
            serde_json::json!("planted"),
            None,
            None,
        )
        .expect_err("the compaction-mirror namespace must be closed to the tools (#8645)");
    assert!(
        matches!(err, KernelOpError::InvalidInput(_)),
        "expected InvalidInput, got {err:?}"
    );
}

#[test]
fn test_memory_recall_rejects_compaction_summary_prefix_key() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;
    use librefang_memory::COMPACTION_SUMMARY_KEY_PREFIX;

    let err = kh
        .memory_recall(
            &format!("{COMPACTION_SUMMARY_KEY_PREFIX}0192-uuid"),
            None,
            None,
        )
        .expect_err("the compaction-mirror namespace must be closed on recall (#8645)");
    assert!(
        matches!(err, KernelOpError::InvalidInput(_)),
        "expected InvalidInput, got {err:?}"
    );
}

#[test]
fn test_memory_store_keeps_the_reserved_prefix_available_on_an_attributed_turn() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    // An attributed key is stored under `peer:<id>:<key>`, which cannot collide
    // with the platform's unscoped `compaction_summary_<uuid>` mirrors — refusing
    // it here would break peer-scoped keys agents legitimately use (#8645).
    kh.memory_store(
        "compaction_summary_notes",
        serde_json::json!("mine"),
        None,
        Some("@alice"),
    )
    .expect("a peer-scoped key must not be refused as a reserved-prefix key");

    // NOTE the argument order: (agent_id, peer_id). Passing "@alice" first made
    // `resolve_agent_id` parse it as a UUID and fail — which is what the first
    // version of a related test did, and why it was dropped on a false diagnosis.
    let keys = kh
        .memory_list(None, Some("@alice"))
        .expect("listing alice's keys must succeed");
    assert!(
        keys.iter().any(|k| k.contains("compaction_summary_notes")),
        "the attributed key must stay readable, got {keys:?}"
    );
    assert!(
        kh.memory_recall("compaction_summary_notes", None, Some("@alice"))
            .is_ok(),
        "the attributed key must stay recallable"
    );
}

/// `session_` keys are agent-visible and predate the compaction mirror (#8645 review).
///
/// #4869 writes reset summaries there for the agent to recall, and agents keep keys of
/// their own under that prefix. Reserving the whole namespace broke both on every
/// unattributed turn — so the boundary must leave it alone.
#[test]
fn test_memory_store_keeps_agent_session_keys_available_unscoped() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;

    kh.memory_store("session_notes", serde_json::json!("mine"), None, None)
        .expect("an agent key that starts with `session_` must stay writable");
    assert_eq!(
        kh.memory_recall("session_notes", None, None).unwrap(),
        Some(serde_json::json!("mine")),
        "the unscoped key must stay recallable"
    );
    let keys = kh
        .memory_list(None, None)
        .expect("listing keys must succeed");
    assert!(
        keys.iter().any(|k| k == "session_notes"),
        "the unscoped key must stay listable, got {keys:?}"
    );
}

/// The two key-enumerating paths have to agree on visibility, in both scopes and on the limit.
///
/// `memory_list` is the authoritative read: it resolves every stored key through `peer_visible_key`.
/// A hint pushes the same drop set into its query instead, so that `limit` counts rows the caller can see — and a copy of a predicate can drift from the original in either direction.
/// Too narrow only under-counts (the downstream filter still drops the row); too wide loses a visible key outright, and no downstream filter can bring back a row the query never returned.
/// This asserts the agreement, over a fixture that carries each shape the predicate distinguishes, rather than the individual cases one at a time.
#[test]
fn test_memory_keys_with_prefix_agrees_with_memory_list_on_visibility() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;
    let substrate = MemorySubsystemApi::substrate_ref(&kernel);

    // Ordinary global rows, including one whose name merely starts with `peer`.
    kh.memory_store("file-a", serde_json::json!(1), Some(AGENT_A), None)
        .unwrap();
    kh.memory_store("peerA-global", serde_json::json!(2), Some(AGENT_A), None)
        .unwrap();
    // Legitimate peer rows for a plain peer and for a colon-bearing one (#6100).
    kh.memory_store("k1", serde_json::json!(3), Some(AGENT_A), Some("p1"))
        .unwrap();
    kh.memory_store("peerabc", serde_json::json!(4), Some(AGENT_A), Some("p1"))
        .unwrap();
    kh.memory_store("k1", serde_json::json!(5), Some(AGENT_A), Some("T1:U2"))
        .unwrap();
    // Pre-fix plants the round-trip guard rejects: a nested plant inside peer `p1`, and a row under the reserved framing with no peer.
    substrate
        .structured_set(
            AGENT_A.parse::<uuid::Uuid>().map(AgentId).unwrap(),
            "peer:p1:peer:other:secret",
            serde_json::json!("planted-nested"),
        )
        .expect("plant nested pre-fix row");
    substrate
        .structured_set(
            AGENT_A.parse::<uuid::Uuid>().map(AgentId).unwrap(),
            "peer:orphan",
            serde_json::json!("planted-orphan"),
        )
        .expect("plant reserved-framing row");
    // A platform compaction mirror (#8645): its own namespace, one conversation, never addressable from an unscoped tool call.
    substrate
        .structured_set(
            AGENT_A.parse::<uuid::Uuid>().map(AgentId).unwrap(),
            "compaction_summary_0000",
            serde_json::json!("someone else's summary"),
        )
        .expect("plant a compaction mirror");
    // A visible key that sorts *after* the mirror, so a one-slot probe can only reach it once the mirror is excluded inside the query.
    kh.memory_store(
        "compactionz-visible",
        serde_json::json!(6),
        Some(AGENT_A),
        None,
    )
    .unwrap();

    // A probe of "" covers the whole scope, so each comparison is over every row the caller may see.
    for peer in [None, Some("p1"), Some("T1:U2")] {
        let mut listed = kh.memory_list(Some(AGENT_A), peer).unwrap();
        listed.sort();
        let hinted = kh
            .memory_keys_with_prefix("", Some(AGENT_A), peer, 100)
            .unwrap();
        assert_eq!(
            hinted, listed,
            "hint and listing must agree on visibility for peer {peer:?}"
        );

        // And the limit counts rows that survive, so the first key of a one-slot probe is the first visible key.
        if let Some(first) = listed.first() {
            assert_eq!(
                kh.memory_keys_with_prefix("", Some(AGENT_A), peer, 1)
                    .unwrap(),
                std::slice::from_ref(first),
                "a one-slot hint must return the first visible key for peer {peer:?}"
            );
        }
    }

    // The probes that walk into a hidden row *first* are the ones an exclusion narrower than the predicate would break, and the ordering in the fixture above does not put one in front.
    // In the no-peer scope the reserved rows sort ahead of `peerA-global` (':' is 0x3A, 'A' is 0x41); inside peer `p1` the nested plant sorts ahead of `peerabc` (':' against 'a').
    assert_eq!(
        kh.memory_keys_with_prefix("peer", Some(AGENT_A), None, 1)
            .unwrap(),
        ["peerA-global"]
    );
    assert_eq!(
        kh.memory_keys_with_prefix("peer", Some(AGENT_A), Some("p1"), 1)
            .unwrap(),
        ["peerabc"]
    );

    // The `compaction_summary_` range is hidden in the no-peer scope too, and it sorts ahead of `compactionz-visible` ('_' is 0x5F, 'z' is 0x7A): without the second exclusion the single slot goes to the mirror and the hint comes back empty.
    assert_eq!(
        kh.memory_keys_with_prefix("compaction", Some(AGENT_A), None, 1)
            .unwrap(),
        ["compactionz-visible"],
        "a hidden compaction mirror must not consume the limit"
    );
}

// ── memory_delete (#8910) ────────────────────────────────────────────────

#[test]
fn test_memory_delete_removes_only_the_addressed_key() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;
    let one = || serde_json::json!(1);
    for (key, agent, peer) in [
        ("k", AGENT_A, None),
        ("other", AGENT_A, None),
        ("k", AGENT_A, Some("alice")),
        ("k", AGENT_B, None),
    ] {
        kh.memory_store(key, one(), Some(agent), peer).unwrap();
    }

    assert!(kh.memory_delete("k", Some(AGENT_A), None).unwrap());

    assert_eq!(kh.memory_recall("k", Some(AGENT_A), None).unwrap(), None);
    assert_eq!(kh.memory_list(Some(AGENT_A), None).unwrap(), ["other"]);
    assert_eq!(
        kh.memory_recall("k", Some(AGENT_A), Some("alice")).unwrap(),
        Some(one()),
        "a peer's key must survive an unscoped delete"
    );
    assert_eq!(
        kh.memory_recall("k", Some(AGENT_B), None).unwrap(),
        Some(one()),
        "another agent's key must survive"
    );
    assert!(
        !kh.memory_delete("k", Some(AGENT_A), None).unwrap(),
        "a second delete must report that nothing was there"
    );
}

/// Recall falls back to the shared pre-#5070 namespace, but a row there can belong to another agent.
#[test]
fn test_memory_delete_leaves_the_shared_legacy_row() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;
    kh.memory_store("legacy", serde_json::json!("old"), None, None)
        .unwrap();

    assert!(!kh.memory_delete("legacy", Some(AGENT_A), None).unwrap());

    assert_eq!(
        kh.memory_recall("legacy", None, None).unwrap(),
        Some(serde_json::json!("old"))
    );
}

#[test]
fn test_memory_delete_rejects_reserved_keys() {
    let (kernel, _tmp) = boot();
    let kh: &dyn KernelHandle = &kernel;
    let mirror = format!("{}x", librefang_memory::COMPACTION_SUMMARY_KEY_PREFIX);
    for key in ["", "peer:victim:k", mirror.as_str()] {
        assert!(
            kh.memory_delete(key, Some(AGENT_A), None).is_err(),
            "{key:?} must be rejected"
        );
    }
}
