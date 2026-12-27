//! Built-in tool execution.
//!
//! Provides filesystem, web, shell, and inter-agent tools. Agent tools
//! (agent_send, agent_spawn, etc.) require a KernelHandle to be passed in.

use crate::kernel_handle::prelude::*;
use std::sync::Arc;

mod a2a;
mod agent;
mod artifact;
mod canvas;
mod channel;
mod cron;
mod definitions;
mod dispatch;
mod error;
mod event;
mod fs;
mod goal;
mod hand;
mod image;
mod io_retry;
mod knowledge;
#[cfg(feature = "media")]
mod media;
mod memory;
mod meta;
mod notify;
mod process;
#[cfg(feature = "docker-sandbox")]
mod sandbox;
mod schedule;
mod search;
mod shell;
mod shell_safety;
mod skill;
mod spill;
mod system;
mod taint;
mod task;
mod wasm_skill;
mod web_legacy;
mod wiki;
mod workflow;

use self::a2a::{tool_a2a_discover, tool_a2a_send};
use self::agent::{
    tool_agent_find, tool_agent_kill, tool_agent_list, tool_agent_send, tool_agent_spawn,
    tool_agent_type_create,
};
use self::artifact::tool_read_artifact;
pub use self::canvas::sanitize_canvas_html;
use self::canvas::tool_canvas_present;
use self::channel::{tool_channel_dm, tool_channel_members, tool_channel_send};
use self::cron::{tool_cron_cancel, tool_cron_create, tool_cron_enable, tool_cron_list};
pub(crate) use self::definitions::tool_name;
pub use self::definitions::{builtin_tool_definitions, select_native_tools, ALWAYS_NATIVE_TOOLS};
pub use self::dispatch::{
    current_agent_depth, execute_tool, execute_tool_raw, execute_tool_raw_with_taint,
    execute_tool_with_sender_account, ToolExecContext,
};
#[allow(unused_imports)] // Re-exported for incremental migration of submodules (#3576).
pub(super) use self::error::{ToolError, ToolResult as TypedToolResult};
use self::event::tool_event_publish;
use self::fs::{
    apply_patch_ops, check_absolute_path_inside_workspace, expand_alias_in_tool_input,
    maybe_dedup_file_read, maybe_snapshot, named_ws_aliases, named_ws_prefixes,
    named_ws_prefixes_readonly, named_ws_prefixes_writable, parse_and_expand_patch,
    resolve_file_path_ext, tool_file_list, tool_file_read, tool_file_write,
};
use self::goal::tool_goal_update;
use self::hand::{tool_hand_activate, tool_hand_deactivate, tool_hand_list, tool_hand_status};
use self::image::tool_image_analyze;
use self::knowledge::{
    tool_knowledge_add_entity, tool_knowledge_add_relation, tool_knowledge_query,
};
#[cfg(feature = "media")]
use self::media::{
    tool_image_generate, tool_media_describe, tool_media_transcribe, tool_music_generate,
    tool_speech_to_text, tool_text_to_speech, tool_video_generate, tool_video_status,
};
use self::memory::{
    tool_memory_delete, tool_memory_list, tool_memory_recall, tool_memory_semantic_add,
    tool_memory_semantic_consolidate, tool_memory_semantic_duplicates, tool_memory_semantic_forget,
    tool_memory_semantic_search, tool_memory_semantic_stats, tool_memory_store,
};
use self::meta::{tool_meta_load, tool_meta_search};
use self::notify::tool_notify_owner;
use self::process::{
    tool_process_kill, tool_process_list, tool_process_poll, tool_process_start, tool_process_write,
};
#[cfg(feature = "docker-sandbox")]
use self::sandbox::tool_docker_exec;
use self::schedule::{
    tool_schedule_create, tool_schedule_delete, tool_schedule_list, tool_schedule_resume,
};
use self::search::tool_code_search;
use self::shell::tool_shell_exec;
use self::shell_safety::{classify_shell_exec_ro_safety, RoSafety};
use self::skill::{
    tool_skill_evolve_create, tool_skill_evolve_delete, tool_skill_evolve_patch,
    tool_skill_evolve_remove_file, tool_skill_evolve_rollback, tool_skill_evolve_update,
    tool_skill_evolve_write_file, tool_skill_read_file,
};
pub(crate) use self::spill::resolve_spill_config;
use self::spill::spill_or_passthrough;
use self::system::{tool_location_get, tool_system_time};
use self::taint::{check_taint_net_fetch, check_taint_shell_exec, egress_fields};
pub(crate) use self::taint::{EgressGate, EgressOutcome};
use self::task::{
    tool_task_claim, tool_task_complete, tool_task_list, tool_task_post, tool_task_status,
};
pub use self::wasm_skill::execute_wasm_skill;
use self::web_legacy::{tool_web_fetch_legacy, tool_web_search_legacy};
use self::wiki::{tool_wiki_get, tool_wiki_search, tool_wiki_write};
#[cfg(test)]
use self::workflow::{
    build_workflow_run_result, prepare_workflow_input, resolve_workflow_input_artifacts,
};
use self::workflow::{
    tool_workflow_cancel, tool_workflow_create, tool_workflow_describe, tool_workflow_list,
    tool_workflow_run, tool_workflow_start, tool_workflow_status,
};

/// Maximum inter-agent call depth to prevent infinite recursion (A->B->C->...).
#[allow(dead_code)]
const MAX_AGENT_CALL_DEPTH: u32 = 5;

tokio::task_local! {
    /// Tracks the current inter-agent call depth within a task.
    pub(super) static AGENT_CALL_DEPTH: std::cell::Cell<u32>;
    /// Canvas max HTML size in bytes (set from kernel config at loop start).
    pub static CANVAS_MAX_BYTES: usize;
    /// Canvas allowed-tag override (set from kernel config at loop start).
    /// Empty → the canvas sanitizer falls back to its hardcoded `ALLOWED_TAGS`.
    pub static CANVAS_ALLOWED_TAGS: std::sync::Arc<Vec<String>>;
}

/// Run `fut` one level deeper in the synchronous inter-agent call chain.
///
/// Every path that nests a *whole agent turn* inside another agent's turn on the same task must go through here, so [`current_agent_depth`] reflects the real number of stacked turns and the operator quota (`config.toml: max_agent_call_depth`) actually bounds it.
///
/// Before this existed, `agent_send` was the only path that accounted for nesting; the workflow-step dispatch in the kernel nested turns with no accounting at all, so an agent whose workflow step targets an agent that re-runs the same workflow recursed with no depth bound whatsoever (refs #6659).
/// Callers outside `tool_runner` — the kernel's workflow drivers — need this because `AGENT_CALL_DEPTH` is module-private.
///
/// The check itself stays with the caller: each entry point already knows how to shape its own refusal (`ToolError::PermissionDenied` for a tool, `LibreFangError::CapabilityDenied` for a kernel op), and both read the same `max_agent_call_depth` knob.
///
/// `fut` is boxed for the same reason [`crate::held_agent_locks::scope`] boxes its argument: the future being wrapped here is an entire agent turn, an enormous state machine.
/// Inlining it would stack another full copy of it per nesting level, adding stack cost at exactly the boundary this helper exists to bound.
/// Boxing makes each level cost a pointer.
pub async fn with_agent_call_depth<F>(fut: F) -> F::Output
where
    F: std::future::Future,
{
    let fut = Box::pin(fut);
    let next = current_agent_depth().saturating_add(1);
    AGENT_CALL_DEPTH
        .scope(std::cell::Cell::new(next), fut)
        .await
}

/// Shared `Option<&Arc<dyn KernelHandle>>` -> `&Arc<dyn KernelHandle>` unwrap
/// used by every kernel-backed tool module. Kept at the parent module so each
/// child can `use super::require_kernel` without redeclaring it.
pub(super) fn require_kernel(
    kernel: Option<&Arc<dyn KernelHandle>>,
) -> Result<&Arc<dyn KernelHandle>, String> {
    kernel.ok_or_else(|| {
        "Kernel handle not available. Inter-agent tools require a running kernel.".to_string()
    })
}

/// `ToolError`-returning twin of [`require_kernel`] used by submodules
/// migrated to `Result<_, ToolError>` (#3576). Carries the same unavailable
/// capability name (`"Kernel handle"`) so the rendered message — `"Kernel
/// handle unavailable"` — is consistent across migrated modules.
///
/// During the migration window this lives alongside the stringly-typed
/// helper; once every submodule has migrated, `require_kernel` is removed
/// and this one is renamed.
pub(super) fn require_kernel_typed(
    kernel: Option<&Arc<dyn KernelHandle>>,
) -> Result<&Arc<dyn KernelHandle>, ToolError> {
    kernel.ok_or(ToolError::Unavailable("Kernel handle"))
}

/// The `ToolError` returned when a tool that needs caller attribution is
/// reached with no caller agent id (#3576). Two legitimate dispatchers feed
/// these tools:
///   * the direct agent-loop dispatcher always attributes a caller — `None`
///     here is a wiring bug, but the LLM cannot recover from it either way;
///   * the MCP HTTP route (`/mcp`) intentionally passes `None` when the
///     `X-LibreFang-Agent-Id` header is missing or names an unknown agent —
///     external clients should get a user-recoverable error.
///
/// `MissingParameter("agent_id")` is the honest mapping for the second case
/// (lifts to `LibreFangError::InvalidInput` → HTTP 400) and no worse than
/// `Internal` for the first. The tool name is preserved on the tracing channel
/// at `debug!` so a real direct-loop regression can still be traced under
/// `RUST_LOG=debug` without spamming `warn!` on every legitimate MCP-without-
/// `X-LibreFang-Agent-Id` call — which would otherwise become the dominant
/// signal on the warn channel for any deployment with MCP traffic.
pub(super) fn caller_agent_id_missing(tool: &'static str) -> ToolError {
    tracing::debug!(
        tool,
        "caller agent_id missing — surfaced as MissingParameter to the LLM"
    );
    ToolError::MissingParameter("agent_id")
}

/// The memory-namespace operation a memory / wiki tool is about to perform.
/// Maps onto [`librefang_memory::namespace_acl::MemoryNamespaceGuard`]'s
/// `check_read` / `check_write`.
#[derive(Clone, Copy, Debug)]
pub(super) enum MemoryAclOp {
    Read,
    Write,
    Delete,
}

/// Enforce the per-user `UserMemoryAccess` ACL at the tool dispatch boundary
/// (#5139).
///
/// The shared-KV (`memory_*`) and wiki (`wiki_*`) tools previously reached the
/// substrate without ever consulting the per-user RBAC ACL — only the
/// proactive-retrieval path in `agent_loop::prompt` did. A user whose
/// `UserMemoryAccess.writable_namespaces` is restricted (or empty, e.g. the
/// `viewer` role default) could still drive `tool_memory_store` /
/// `tool_wiki_write` and reach cross-user shared state.
///
/// This resolves the ACL from the attributed sender + channel via
/// [`librefang_kernel_handle::MemoryAccess::memory_acl_for_sender`] — the SAME
/// resolver the proactive path uses — builds a `MemoryNamespaceGuard`, and
/// returns `Err` (which the dispatcher surfaces to the model as a tool error,
/// so the underlying substrate call never runs) when the requested op is
/// denied for the requested namespace.
///
/// `Ok(())` when the kernel reports `None` (RBAC disabled or sender not
/// attributed to a registered user) — that preserves the existing
/// single-user / RBAC-off behaviour, exactly as the proactive path does.
pub(super) fn enforce_memory_acl(
    kernel: Option<&Arc<dyn KernelHandle>>,
    sender_id: Option<&str>,
    channel: Option<&str>,
    op: MemoryAclOp,
    namespace: &str,
) -> Result<(), String> {
    let kh = match kernel {
        Some(kh) => kh,
        // No kernel handle (legacy / test call sites): nothing to enforce
        // against. The substrate-boundary peer-key guards (#5119/#5120)
        // still apply downstream.
        None => return Ok(()),
    };
    let Some(acl) = kh.memory_acl_for_sender(sender_id, channel) else {
        // RBAC disabled or sender unattributed — no per-user restriction.
        return Ok(());
    };
    let guard = librefang_memory::namespace_acl::MemoryNamespaceGuard::new(acl);
    let gate = match op {
        MemoryAclOp::Read => guard.check_read(namespace),
        MemoryAclOp::Write => guard.check_write(namespace),
        MemoryAclOp::Delete => guard.check_delete(namespace),
    };
    match gate {
        librefang_memory::namespace_acl::NamespaceGate::Allow => Ok(()),
        librefang_memory::namespace_acl::NamespaceGate::Deny(reason) => Err(format!(
            "Access denied: your user policy does not permit this memory operation \
             on namespace '{namespace}' ({reason})."
        )),
    }
}

/// Map a shared-KV peer scope to the ACL namespace string.
///
/// The shared-KV tools store under `peer:{peer_id}:{key}` (see
/// `kernel::peer_scoped_key`). The per-user ACL namespace mirrors that scope as
/// `kv:{peer_id}` so the role-default patterns (`kv:*` for `user`, none for
/// `viewer`) gate it the way the audit (#5139) and the existing
/// `default_memory_acl` intend. An unscoped call (`peer_id = None`) maps to the
/// bare `kv` global bucket — but in practice the ACL is only consulted when the
/// sender was attributed, in which case `peer_id` is always `Some`.
pub(super) fn kv_acl_namespace(peer_id: Option<&str>) -> String {
    match peer_id {
        Some(pid) => format!("kv:{pid}"),
        None => "kv".to_string(),
    }
}

#[cfg(test)]
mod tests;
