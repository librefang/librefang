//! Memory substrate for the LibreFang Agent Operating System.
//!
//! Provides a unified memory API over three storage backends:
//! - **Structured store** (SQLite): Key-value pairs, sessions, agent state
//! - **Semantic store**: Text-based search (Phase 1: LIKE matching, Phase 2: Qdrant vectors)
//! - **Knowledge graph** (SQLite): Entities and relations
//!
//! Agents interact with a single `Memory` trait that abstracts over all three stores.
//!
//! ## Proactive Memory (mem0-style API)
//!
//! This module also provides proactive memory capabilities:
//! - `ProactiveMemory`: Unified API (search, add, get, list)
//! - `ProactiveMemoryHooks`: Auto-memorize and auto-retrieve hooks
//! - `ProactiveMemoryStore`: Implementation on top of MemorySubstrate

pub mod agent_tables;
pub mod artifact_store;
pub mod channel_binding_store;
pub mod chunker;
pub mod consolidation;
pub mod decay;
pub mod ephemeral_run_store;
pub mod goal_run_store;
pub mod http_vector_store;
pub mod idempotency;
pub mod knowledge;
pub mod manifest_version_store;
pub mod mcp_config_store;
pub mod migration;
pub mod namespace_acl;
pub mod passkey_store;
pub mod proactive;
pub mod prompt;
pub mod roster_store;
pub mod semantic;
pub mod session;
pub mod skill_version_store;
pub mod structured;
pub mod template_version_store;
pub mod turn_queue;
pub mod usage;
pub mod workflow_store;

mod session_store;
mod substrate;
#[cfg(test)]
mod test_support;
pub use artifact_store::{ArtifactRecord, ArtifactStore, PruneReport};
pub use channel_binding_store::ChannelBindingStore;
pub use ephemeral_run_store::{EphemeralRunRollup, EphemeralRunRow, EphemeralRunStore};
pub use goal_run_store::{GoalRunRow, GoalRunStore};
pub use manifest_version_store::{ManifestVersionRow, ManifestVersionStore};
pub use mcp_config_store::McpConfigStore;
pub use passkey_store::{PasskeyRecord, PasskeyStore, PasskeyStoreError, SqlitePasskeyStore};
pub use session_store::SessionStore;
pub use skill_version_store::{SkillVersionRow, SkillVersionStore};
pub use substrate::{
    compaction_summary_key, session_summary_key, MemorySubstrate, TaskQueueCaps,
    COMPACTION_SUMMARY_KEY_PREFIX, SESSION_SUMMARY_KEY_PREFIX,
};
pub use template_version_store::{TemplateVersionRow, TemplateVersionStore};
pub use turn_queue::{QueueState, TurnQueueEntry, TurnQueueStore};
pub use workflow_store::{WorkflowRunRow, WorkflowStore};

// Re-export types for convenience
pub use librefang_types::memory::{
    ExtractionResult, MemoryAction, MemoryAddResult, MemoryFilter, MemoryFragment, MemoryId,
    MemoryItem, MemoryLevel, MemorySource, ProactiveMemory, ProactiveMemoryConfig,
    ProactiveMemoryHooks, RelationTriple, VectorSearchResult, VectorStore,
};

// Re-export proactive memory store
pub use namespace_acl::{MemoryNamespaceGuard, NamespaceGate};
pub use proactive::{MemoryExportItem, MemoryStats, ProactiveMemoryStore};
pub use prompt::PromptStore;

// Re-export vector store implementations
pub use http_vector_store::HttpVectorStore;
pub use semantic::SqliteVectorStore;
