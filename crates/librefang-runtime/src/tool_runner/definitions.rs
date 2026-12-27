//! Built-in tool definitions and the "always-native" subset.
//!
//! `builtin_tool_definitions()` returns the full schema list every agent
//! starts with; `select_native_tools()` projects it down to the
//! `ALWAYS_NATIVE_TOOLS` shortlist used in lazy-load mode (#3044).

#[cfg(feature = "media")]
use super::media::{SUPPORTED_AUDIO_EXTS_DOC, SUPPORTED_VIDEO_EXTS_DOC};
#[cfg(not(feature = "media"))]
#[allow(dead_code)]
const SUPPORTED_AUDIO_EXTS_DOC: &str = "(media feature disabled)";
#[cfg(not(feature = "media"))]
#[allow(dead_code)]
const SUPPORTED_VIDEO_EXTS_DOC: &str = "(media feature disabled)";
use librefang_types::tool::ToolDefinition;
use std::sync::OnceLock;

#[allow(dead_code)]
pub(crate) mod tool_name {
    pub const FILE_READ: &str = "file_read";
    pub const FILE_WRITE: &str = "file_write";
    pub const FILE_LIST: &str = "file_list";
    pub const APPLY_PATCH: &str = "apply_patch";
    pub const CODE_SEARCH: &str = "code_search";
    pub const WEB_FETCH: &str = "web_fetch";
    pub const WEB_FETCH_TO_FILE: &str = "web_fetch_to_file";
    pub const WEB_SEARCH: &str = "web_search";
    pub const SHELL_EXEC: &str = "shell_exec";
    pub const NOTIFY_OWNER: &str = "notify_owner";
    pub const AGENT_SEND: &str = "agent_send";
    pub const AGENT_SPAWN: &str = "agent_spawn";
    pub const AGENT_LIST: &str = "agent_list";
    pub const AGENT_KILL: &str = "agent_kill";
    pub const MEMORY_STORE: &str = "memory_store";
    pub const MEMORY_RECALL: &str = "memory_recall";
    pub const MEMORY_LIST: &str = "memory_list";
    pub const MEMORY_DELETE: &str = "memory_delete";
    pub const MEMORY_SEMANTIC_SEARCH: &str = "memory_semantic_search";
    pub const MEMORY_SEMANTIC_ADD: &str = "memory_semantic_add";
    pub const MEMORY_SEMANTIC_FORGET: &str = "memory_semantic_forget";
    pub const MEMORY_SEMANTIC_STATS: &str = "memory_semantic_stats";
    pub const MEMORY_SEMANTIC_DUPLICATES: &str = "memory_semantic_duplicates";
    pub const MEMORY_SEMANTIC_CONSOLIDATE: &str = "memory_semantic_consolidate";
    pub const WIKI_GET: &str = "wiki_get";
    pub const WIKI_SEARCH: &str = "wiki_search";
    pub const WIKI_WRITE: &str = "wiki_write";
    pub const AGENT_FIND: &str = "agent_find";
    pub const TASK_POST: &str = "task_post";
    pub const TASK_CLAIM: &str = "task_claim";
    pub const TASK_COMPLETE: &str = "task_complete";
    pub const TASK_LIST: &str = "task_list";
    pub const TASK_STATUS: &str = "task_status";
    pub const EVENT_PUBLISH: &str = "event_publish";
    pub const SKILL_READ_FILE: &str = "skill_read_file";
    pub const SCHEDULE_CREATE: &str = "schedule_create";
    pub const SCHEDULE_LIST: &str = "schedule_list";
    pub const SCHEDULE_DELETE: &str = "schedule_delete";
    pub const SCHEDULE_RESUME: &str = "schedule_resume";
    pub const KNOWLEDGE_ADD_ENTITY: &str = "knowledge_add_entity";
    pub const KNOWLEDGE_ADD_RELATION: &str = "knowledge_add_relation";
    pub const KNOWLEDGE_QUERY: &str = "knowledge_query";
    pub const IMAGE_ANALYZE: &str = "image_analyze";
    pub const LOCATION_GET: &str = "location_get";
    pub const BROWSER_NAVIGATE: &str = "browser_navigate";
    pub const BROWSER_CLICK: &str = "browser_click";
    pub const BROWSER_TYPE: &str = "browser_type";
    pub const BROWSER_SCREENSHOT: &str = "browser_screenshot";
    pub const BROWSER_READ_PAGE: &str = "browser_read_page";
    pub const BROWSER_CLOSE: &str = "browser_close";
    pub const BROWSER_SCROLL: &str = "browser_scroll";
    pub const BROWSER_WAIT: &str = "browser_wait";
    pub const BROWSER_RUN_JS: &str = "browser_run_js";
    pub const BROWSER_BACK: &str = "browser_back";
    pub const MEDIA_DESCRIBE: &str = "media_describe";
    pub const MEDIA_TRANSCRIBE: &str = "media_transcribe";
    pub const IMAGE_GENERATE: &str = "image_generate";
    pub const VIDEO_GENERATE: &str = "video_generate";
    pub const VIDEO_STATUS: &str = "video_status";
    pub const MUSIC_GENERATE: &str = "music_generate";
    pub const CRON_CREATE: &str = "cron_create";
    pub const CRON_LIST: &str = "cron_list";
    pub const CRON_CANCEL: &str = "cron_cancel";
    pub const CRON_ENABLE: &str = "cron_enable";
    pub const CHANNEL_SEND: &str = "channel_send";
    pub const CHANNEL_DM: &str = "channel_dm";
    pub const CHANNEL_MEMBERS: &str = "channel_members";
    pub const HAND_LIST: &str = "hand_list";
    pub const HAND_ACTIVATE: &str = "hand_activate";
    pub const HAND_STATUS: &str = "hand_status";
    pub const HAND_DEACTIVATE: &str = "hand_deactivate";
    pub const A2A_DISCOVER: &str = "a2a_discover";
    pub const A2A_SEND: &str = "a2a_send";
    pub const TEXT_TO_SPEECH: &str = "text_to_speech";
    pub const SPEECH_TO_TEXT: &str = "speech_to_text";
    pub const DOCKER_EXEC: &str = "docker_exec";
    pub const PROCESS_START: &str = "process_start";
    pub const PROCESS_POLL: &str = "process_poll";
    pub const PROCESS_WRITE: &str = "process_write";
    pub const PROCESS_KILL: &str = "process_kill";
    pub const PROCESS_LIST: &str = "process_list";
    pub const GOAL_UPDATE: &str = "goal_update";
    pub const WORKFLOW_RUN: &str = "workflow_run";
    pub const WORKFLOW_LIST: &str = "workflow_list";
    pub const WORKFLOW_DESCRIBE: &str = "workflow_describe";
    pub const WORKFLOW_STATUS: &str = "workflow_status";
    pub const WORKFLOW_START: &str = "workflow_start";
    pub const WORKFLOW_CANCEL: &str = "workflow_cancel";
    pub const WORKFLOW_CREATE: &str = "workflow_create";
    pub const AGENT_TYPE_CREATE: &str = "agent_type_create";
    pub const SYSTEM_TIME: &str = "system_time";
    pub const CANVAS_PRESENT: &str = "canvas_present";
    pub const READ_ARTIFACT: &str = "read_artifact";
    pub const SKILL_EVOLVE_CREATE: &str = "skill_evolve_create";
    pub const SKILL_EVOLVE_UPDATE: &str = "skill_evolve_update";
    pub const SKILL_EVOLVE_PATCH: &str = "skill_evolve_patch";
    pub const SKILL_EVOLVE_DELETE: &str = "skill_evolve_delete";
    pub const SKILL_EVOLVE_ROLLBACK: &str = "skill_evolve_rollback";
    pub const SKILL_EVOLVE_WRITE_FILE: &str = "skill_evolve_write_file";
    pub const SKILL_EVOLVE_REMOVE_FILE: &str = "skill_evolve_remove_file";
    pub const TOOL_LOAD: &str = "tool_load";
    pub const TOOL_SEARCH: &str = "tool_search";
}

/// Tools that are always shipped as full JSON schemas in every LLM request,
/// regardless of lazy-loading settings.
///
/// Rationale (issue #3044): shipping all ~75 builtin tool schemas on every
/// turn burns ~6k tokens of request payload. Most conversations only use a
/// handful of tools — and the ones below are the ones agents reach for most
/// often, so it's worth paying their declaration cost upfront to avoid a
/// `tool_load` round-trip on the common path.
///
/// Everything else in [`builtin_tool_definitions`] is available via the
/// `tool_load(name)` meta-tool (declared as part of this list so the LLM can
/// always discover new tools) and `tool_search(query)`.
///
/// Order matters only for readability in logs — the final list is a Vec, so
/// the order is preserved into the request body.
pub const ALWAYS_NATIVE_TOOLS: &[&str] = &[
    tool_name::TOOL_LOAD,
    tool_name::TOOL_SEARCH,
    tool_name::MEMORY_STORE,
    tool_name::MEMORY_RECALL,
    tool_name::MEMORY_LIST,
    // #8910: an agent that sees `memory_store` but not this one tells the user that a key cannot be removed.
    tool_name::MEMORY_DELETE,
    // #7808: the semantic store is the one an agent is most likely to need and
    // least likely to find. `memory_recall` sits in this list looking
    // authoritative while only ever doing an exact-key KV lookup, so a model in
    // lazy-load mode reaches for it and concludes the memory is gone. Paying
    // this one schema keeps the honest alternative visible on the same turn.
    // `memory_semantic_add` / `_forget` / `_stats` stay lazy behind
    // `tool_search` / `tool_load` — a model that found `_search` can find them.
    tool_name::MEMORY_SEMANTIC_SEARCH,
    tool_name::WEB_SEARCH,
    tool_name::WEB_FETCH,
    tool_name::FILE_READ,
    tool_name::FILE_WRITE,
    tool_name::FILE_LIST,
    tool_name::CODE_SEARCH,
    tool_name::AGENT_SEND,
    tool_name::AGENT_LIST,
    tool_name::CHANNEL_SEND,
    tool_name::NOTIFY_OWNER,
    tool_name::READ_ARTIFACT,
    tool_name::SKILL_READ_FILE,
    tool_name::SKILL_EVOLVE_CREATE,
    tool_name::SKILL_EVOLVE_UPDATE,
    tool_name::SKILL_EVOLVE_PATCH,
    tool_name::SKILL_EVOLVE_DELETE,
    tool_name::SKILL_EVOLVE_ROLLBACK,
    tool_name::SKILL_EVOLVE_WRITE_FILE,
    tool_name::SKILL_EVOLVE_REMOVE_FILE,
];

/// Select the subset of `all` whose names appear in [`ALWAYS_NATIVE_TOOLS`].
/// Used by the agent loop to build the lazy-mode tools list.
pub fn select_native_tools(all: &[ToolDefinition]) -> Vec<ToolDefinition> {
    static WANT: OnceLock<std::collections::HashSet<&'static str>> = OnceLock::new();
    let want = WANT.get_or_init(|| ALWAYS_NATIVE_TOOLS.iter().copied().collect());
    let found: Vec<_> = all
        .iter()
        .filter(|t| want.contains(t.name.as_str()))
        .cloned()
        .collect();
    let found_names: std::collections::HashSet<&str> =
        found.iter().map(|t| t.name.as_str()).collect();
    for &name in ALWAYS_NATIVE_TOOLS.iter() {
        if found_names.contains(name) {
            continue;
        }
        // `all` is the set granted to one agent, not the global registry, so a
        // name can be absent here for two very different reasons. Saying
        // "missing from definitions" for both sent a production investigation
        // after the tool registry when the real answer was an agent type that
        // simply does not declare the tool (#8225).
        if builtin_tool_names().contains(name) {
            tracing::debug!(
                "native tool {name:?} is not in this agent's granted set, so lazy mode will not ship it"
            );
        } else {
            tracing::warn!("native tool {name:?} has no entry in builtin_tool_definitions()");
        }
    }
    found
}

/// Names of every built-in tool, memoized.
///
/// Only the names are kept: `builtin_tool_definitions()` hands back a clone of
/// the whole catalog, schemas included, which is far too much to rebuild just
/// to answer whether one name exists.
fn builtin_tool_names() -> &'static std::collections::HashSet<String> {
    static NAMES: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        builtin_tool_definitions()
            .into_iter()
            .map(|t| t.name)
            .collect()
    })
}

/// Get definitions for all built-in tools.
pub fn builtin_tool_definitions() -> Vec<ToolDefinition> {
    static DEFNS: OnceLock<Vec<ToolDefinition>> = OnceLock::new();
    DEFNS.get_or_init(|| {
        let mut tools = Vec::new();

        tools.extend(vec![
            ToolDefinition {
                name: tool_name::FILE_READ.to_string(),
                description: "Read the contents of a file. Paths are relative to the agent workspace.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "The file path to read" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: tool_name::FILE_WRITE.to_string(),
                description: "Write content to a file. Paths are relative to the agent workspace.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "The file path to write to" },
                        "content": { "type": "string", "description": "The content to write" }
                    },
                    "required": ["path", "content"]
                }),
            },
            ToolDefinition {
                name: tool_name::FILE_LIST.to_string(),
                description: "List files in a directory. Paths are relative to the agent workspace. Long listings are paged: when entries are left over, the output ends with a trailer giving the `offset` to pass for the next page.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "The directory path to list" },
                        "limit": { "type": "integer", "description": "Maximum entries to return (default: 1000)" },
                        "offset": { "type": "integer", "description": "Number of sorted entries to skip, for paging (default: 0)" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: tool_name::CODE_SEARCH.to_string(),
                description: "Regex-search the text of every file under a workspace path and return matching `relpath:line: content` rows. Prefer this over repeated file_list + file_read to locate a symbol, string, or pattern across the workspace in one call. Skips .git/target/node_modules, hidden, binary, and oversized files.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Regular expression to search for (Rust regex syntax)" },
                        "path": { "type": "string", "description": "Workspace-relative directory to search under (default: the workspace root)" },
                        "case_sensitive": { "type": "boolean", "description": "Match case-sensitively (default: false)" },
                        "max_results": { "type": "integer", "description": "Maximum matching lines to return (default: 100, max: 1000)" }
                    },
                    "required": ["query"]
                }),
            },
            ToolDefinition {
                name: tool_name::APPLY_PATCH.to_string(),
                description: "Apply a multi-hunk diff patch to add, update, move, or delete files. Use this for targeted edits instead of full file overwrites.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "patch": {
                            "type": "string",
                            "description": "The patch in *** Begin Patch / *** End Patch format. Use *** Add File:, *** Update File:, *** Delete File: markers. Hunks use @@ headers with space (context), - (remove), + (add) prefixed lines."
                        }
                    },
                    "required": ["patch"]
                }),
            },
            ToolDefinition {
                name: tool_name::WEB_FETCH.to_string(),
                description: "Fetch a URL with SSRF protection. Supports GET/POST/PUT/PATCH/DELETE. For GET, HTML is converted to Markdown. For other methods, returns raw response body.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "The URL to fetch (http/https only)" },
                        "method": { "type": "string", "enum": ["GET","POST","PUT","PATCH","DELETE"], "description": "HTTP method (default: GET)" },
                        "headers": { "type": "object", "description": "Custom HTTP headers as key-value pairs" },
                        "body": { "type": "string", "description": "Request body for POST/PUT/PATCH" }
                    },
                    "required": ["url"]
                }),
            },
            ToolDefinition {
                name: tool_name::WEB_FETCH_TO_FILE.to_string(),
                description: "Fetch a URL and stream the response body straight into a workspace file. \
Same SSRF protection, DNS pinning, and redirect re-validation as web_fetch, but the body \
never enters the agent context — only a short summary (path, byte count, sha256, content-type, \
status) is returned. Use this when downloading documents, papers, or other artifacts for later \
use instead of web_fetch + file_write (which round-trips the entire body through the model)."
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "The URL to fetch (http/https only)" },
                    "dest_path": { "type": "string", "description": "Workspace-relative or absolute path to write to. Absolute paths must stay inside the agent workspace or a read-write named workspace." },
                    "method": { "type": "string", "enum": ["GET","POST","PUT","PATCH","DELETE"], "description": "HTTP method (default: GET)" },
                    "headers": { "type": "object", "description": "Custom HTTP headers as key-value pairs" },
                    "body": { "type": "string", "description": "Request body for POST/PUT/PATCH" },
                    "max_bytes": { "type": "integer", "description": "Optional per-call cap; clamped down to the configured max_file_bytes" }
                },
                "required": ["url", "dest_path"]
            }),
        },
            ToolDefinition {
                name: tool_name::WEB_SEARCH.to_string(),
                description: "Search the web using multiple providers (Tavily, Brave, Keenable, Perplexity, DuckDuckGo) with automatic fallback. Returns structured results with titles, URLs, and snippets.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "The search query" },
                        "max_results": { "type": "integer", "description": "Maximum number of results to return (default: 5, max: 20)" }
                    },
                    "required": ["query"]
                }),
            },
            ToolDefinition {
                name: tool_name::SHELL_EXEC.to_string(),
                description: "Execute a shell command and return its output.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "The command to execute" },
                        "timeout_seconds": { "type": "integer", "description": "Timeout in seconds (default: 30)" }
                    },
                    "required": ["command"]
                }),
            },
            ToolDefinition {
                name: tool_name::NOTIFY_OWNER.to_string(),
                description: "Send a private notice to the agent's owner (operator DM) WITHOUT posting it to the source chat. Use this in groups when you have something to tell the owner that should not be visible to other participants. Returns an opaque ack — do NOT repeat the summary in your public reply.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "reason": {
                            "type": "string",
                            "description": "Short machine-readable category, e.g. 'confirmation_needed', 'stranger_request', 'escalation'."
                        },
                        "summary": {
                            "type": "string",
                            "description": "Human-readable message body addressed to the owner."
                        }
                    },
                    "required": ["reason", "summary"]
                }),
            },
            ToolDefinition {
                name: tool_name::AGENT_SEND.to_string(),
                description: "Send a message to another agent. By default this is NON-BLOCKING: you get back a task_id immediately and the target's reply is delivered to your session when it finishes, so a long delegation cannot burn your turn on the tool timeout. Set \"async\": false for a quick sub-question whose answer you need within this same turn — that blocks until the agent replies and returns their response directly. Accepts UUID or agent name. Use agent_find first to discover agents.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "agent_id": { "type": "string", "description": "The target agent's UUID or name" },
                        "message": { "type": "string", "description": "The message to send to the agent" },
                        "conversation_key": {
                            "type": "string",
                            "description": "Optional key to control which conversation thread is used. Provide the same key across calls to preserve history and keep a multi-turn context with the callee. Omit to use the callee's default session mode. A fresh or unique key starts a new isolated thread."
                        },
                        "async": {
                            "type": "boolean",
                            "description": "Controls blocking. Omit it to get the default non-blocking delegation: you receive a task_id and the target agent's response is delivered to your session automatically when it finishes, so you can continue or end your turn. Set it to false to block until the target replies and get their response directly — appropriate only for a quick sub-question you need answered inside this turn. Async tracking needs a live caller session: on surfaces that have none (the MCP HTTP bridge, the REST tool endpoint) the delegation runs inline and you get the target's reply itself rather than a task_id — read what you receive rather than assuming a task is pending."
                        }
                    },
                    "required": ["agent_id", "message"]
                }),
            },
            ToolDefinition {
                name: tool_name::AGENT_SPAWN.to_string(),
                description: "Create an agent. Two shapes: the default creates a PERMANENT agent (workspace, database record, its own lifetime) and returns its ID and name — use it when the agent should still exist tomorrow. Set ephemeral to true instead to run a WORKER: it performs one task with the tools you give it, hands back the answer in this same tool result, and then vanishes leaving no agent, no workspace and no record. Prefer the worker for anything task-shaped — research a question, process a file, draft something — and reach for a permanent agent only when you need a durable collaborator.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "description": "Permanent: unique name for the new agent — ensure it does not conflict with existing agents. Ephemeral: a short label for the mission (e.g. \"research\"); it does not have to be unique and a uid suffix is appended for you."
                        },
                        "system_prompt": {
                            "type": "string",
                            "description": "The system prompt. Required for a permanent agent. Optional for a worker: omit it to inherit your own persona, or to take the prompt from agent_type."
                        },
                        "ephemeral": {
                            "type": "boolean",
                            "description": "Run a throwaway worker instead of creating a permanent agent. Requires message. Returns the worker's answer directly, not an agent ID."
                        },
                        "message": {
                            "type": "string",
                            "description": "Ephemeral only, and required for it: the task the worker should perform."
                        },
                        "agent_type": {
                            "type": "string",
                            "description": "Ephemeral only: name of an existing agent type whose template supplies the worker's prompt, model and tools."
                        },
                        "max_iterations": {
                            "type": "integer",
                            "description": "Ephemeral only: cap the worker's reasoning turns. Values above the operator's configured ceiling are clamped down to it."
                        },
                        "tools": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Select from all available tools, including MCP tools. Use the full tool names only. A worker can only be given tools you can call yourself, and naming one you cannot is an error rather than a silent omission."
                        },
                        "network": {
                            "type": "boolean",
                            "description": "Permanent only: whether to enable network access for the new agent (required to be true when web_fetch is in tools)"
                        },
                        "shell": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Permanent only: preset necessary shell commands based on the agent's task (e.g., [\"uv *\", \"pnpm *\"]). "
                        },
                        "profile": {
                            "type": "string",
                            "description": "Model profile the new agent should run on, by name (e.g. 'quick', 'coder', 'architect', 'researcher'). Works for both shapes: a permanent agent is pinned to the profile's provider and model, and a worker (ephemeral) runs its task on the profile's model. Use a cheap profile for narrow work — a sub-agent that only checks whether something is done does not need the most capable model. Omit to inherit the default model. Naming a profile that does not exist fails with the list of available ones. When the spawning agent is capped by its own [model.router_override], only profiles it permits are accepted, and an explicit `model` override is refused."
                        }
                    },
                    "required": ["name"]
                }),
            },
            ToolDefinition {
                name: tool_name::AGENT_LIST.to_string(),
                description: "List all currently running agents with their IDs, names, states, and models.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
            ToolDefinition {
                name: tool_name::AGENT_KILL.to_string(),
                description: "Kill (terminate) another agent. Accepts UUID or agent name.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "agent_id": { "type": "string", "description": "The target agent's UUID or name" }
                    },
                    "required": ["agent_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::MEMORY_STORE.to_string(),
                description: "Store a value under an exact key in the agent's key/value store. Each agent has its own isolated namespace. This is a keyed store, not semantic memory: the value is retrievable only by passing the same key back to memory_recall. To record a fact you want found later by meaning, use memory_semantic_add.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "key": { "type": "string", "description": "The storage key" },
                        "value": { "type": "string", "description": "The value to store (JSON-encode objects/arrays, or pass a plain string)" }
                    },
                    "required": ["key", "value"]
                }),
            },
            ToolDefinition {
                // #7808: the old description was "Recall a value from the
                // agent's memory by key." — technically true and read by
                // models as "this is how you look things up in memory". It is
                // an exact-key hashmap lookup: it never touches the semantic
                // store, never reads an embedding, and returns "not found" for
                // anything that was not stored under precisely that key. The
                // description now says what it does NOT do, and points at the
                // tool that does.
                name: tool_name::MEMORY_RECALL.to_string(),
                description: "Look up one value by its EXACT key in the agent's key/value store. This is not a search: it does no fuzzy, semantic, or substring matching, and returns 'not found' unless the key matches character for character. To search remembered facts by meaning, use memory_semantic_search instead.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "key": { "type": "string", "description": "The exact storage key to look up (as previously passed to memory_store)" }
                    },
                    "required": ["key"]
                }),
            },
            ToolDefinition {
                name: tool_name::MEMORY_LIST.to_string(),
                description: "List the keys in the agent's key/value store, with pagination. Returns key names only, not values, and does not cover semantic memory — use memory_semantic_stats for that store.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "description": "Max keys to return (default 100)" },
                        "offset": { "type": "integer", "description": "Number of keys to skip" }
                    },
                }),
            },
            ToolDefinition {
                name: tool_name::MEMORY_DELETE.to_string(),
                description: "Delete one key and its value from the agent's key/value store. The key must match exactly, and the value cannot be recovered afterwards. Reports when the key does not exist. A user's access policy can allow storing but refuse deleting, so having this tool does not guarantee that a stored key can be removed: say so before storing something that must be removed again. Does not touch semantic memory — use memory_semantic_forget for that store.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "key": { "type": "string", "description": "The exact storage key to delete (as previously passed to memory_store)" }
                    },
                    "required": ["key"]
                }),
            },
            ToolDefinition {
                name: tool_name::MEMORY_SEMANTIC_SEARCH.to_string(),
                description: "Search this agent's semantic memory by meaning and return the matching fragments with their ids. This is the store the system recalls from automatically before each turn — use this tool to ask it a question yourself: \"what do I know about X?\". Ranked by embedding similarity when embeddings are configured. Each result carries an id you can pass to memory_semantic_forget to retract a memory that is now wrong.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "What to look for, in natural language" },
                        "limit": { "type": "integer", "description": "Max fragments to return (default 5, max 50)" },
                        "min_confidence": { "type": "number", "description": "Drop fragments whose confidence has decayed below this floor, 0.0-1.0. Use it to ask for nothing rather than stale noise." },
                        "min_similarity": { "type": "number", "description": "Drop fragments whose similarity to the query falls below this floor, -1.0-1.0. Different from min_confidence: confidence is how much the memory is still trusted, similarity is how well it answers THIS query. Set it when an empty answer is better than an unrelated one; around 0.3 is a reasonable starting point. Ignored when no embedding provider is configured, because then nothing is scored." }
                    },
                    "required": ["query"]
                }),
            },
            ToolDefinition {
                name: tool_name::MEMORY_SEMANTIC_ADD.to_string(),
                description: "Deliberately record a durable fact in this agent's semantic memory, so it can be recalled later by meaning rather than by key. The content is passed through the memory extractor, which may distil it, merge it into an existing memory, or decline it as redundant — the result says exactly what was stored, and reports storing nothing when nothing was stored. For an exact key/value entry you control, use memory_store.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "content": { "type": "string", "description": "The fact to remember, phrased so it stands on its own without the surrounding conversation" }
                    },
                    "required": ["content"]
                }),
            },
            ToolDefinition {
                name: tool_name::MEMORY_SEMANTIC_FORGET.to_string(),
                description: "Retract one semantic memory by id, so it stops being recalled into future turns. Use this when a memory has gone stale and keeps contradicting what you can observe directly. Get ids from memory_semantic_search. Only memories belonging to this agent can be forgotten.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "memory_id": { "type": "string", "description": "The id of the memory to forget, as returned by memory_semantic_search" }
                    },
                    "required": ["memory_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::MEMORY_SEMANTIC_STATS.to_string(),
                description: "Report how much this agent remembers semantically: total fragments, counts per level, counts per category, and whether automatic memorize/recall and LLM extraction are switched on. Use it to check whether semantic memory is actually enabled before concluding that a search found nothing because nothing was stored.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                }),
            },
            ToolDefinition {
                name: tool_name::MEMORY_SEMANTIC_DUPLICATES.to_string(),
                description: "Group this agent's near-duplicate semantic memories and report the groups, changing nothing. Use it when the same claim keeps resurfacing in recall and you suspect several copies are reinforcing each other — the groups tell you which ids say the same thing. Each group lists two or more memories the store considers the same fact; you can retract the ones you disagree with individually via memory_semantic_forget, or merge a whole group with memory_semantic_consolidate where that tool is available.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                }),
            },
            ToolDefinition {
                name: tool_name::MEMORY_SEMANTIC_CONSOLIDATE.to_string(),
                description: "Merge every near-duplicate group in this agent's semantic memory, keeping the newest memory of each group and permanently retracting the rest. This deletes memories you did not name, across the whole store, in one call, and cannot be undone from here — run memory_semantic_duplicates first and read what it reports. Returns how many memories were retracted. Only available when this agent's manifest sets `[proactive_memory] allow_self_consolidation = true`; if it is not, use memory_semantic_duplicates and report what you found instead.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                }),
            },
            ToolDefinition {
                name: tool_name::WIKI_GET.to_string(),
                description:
                    "Read a wiki page by topic from the durable knowledge vault. \
                     Returns the page as JSON: {topic, frontmatter, body}. The \
                     frontmatter carries provenance (which agents/sessions \
                     contributed and when)."
                        .to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "topic": { "type": "string", "description": "Page topic — must match [a-zA-Z0-9_-]+ and not be `index` or `_*`" }
                    },
                    "required": ["topic"]
                }),
            },
            ToolDefinition {
                name: tool_name::WIKI_SEARCH.to_string(),
                description:
                    "Search wiki page bodies (case-insensitive substring). Topic \
                     hits outrank body hits. Returns an array of \
                     {topic, snippet, score} sorted by score descending."
                        .to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Search query" },
                        "limit": { "type": "integer", "description": "Max hits (default 10)" }
                    },
                    "required": ["query"]
                }),
            },
            ToolDefinition {
                name: tool_name::WIKI_WRITE.to_string(),
                description:
                    "Write or update a wiki page. Body may use [[topic]] \
                     placeholders for cross-references; the vault rewrites them \
                     per its render mode. Provenance is auto-filled from the \
                     calling agent. If the page was edited externally since the \
                     last write, the call fails unless `force = true`, in which \
                     case the external body is preserved and only provenance is \
                     appended."
                        .to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "topic": { "type": "string", "description": "Page topic — must match [a-zA-Z0-9_-]+" },
                        "body":  { "type": "string", "description": "Markdown body. Use [[other-topic]] placeholders for cross-references." },
                        "force": { "type": "boolean", "description": "Overwrite even if the page was edited externally (default false)" }
                    },
                    "required": ["topic", "body"]
                }),
            },
            ToolDefinition {
                name: tool_name::AGENT_FIND.to_string(),
                description: "Discover agents by name, tag, tool, or description. Use to find specialists before delegating work.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Search query (matches agent name, tags, tools, description)" }
                    },
                    "required": ["query"]
                }),
            },
            ToolDefinition {
                name: tool_name::TASK_POST.to_string(),
                description: "Post a task to the shared task queue for another agent to pick up.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "description": "Short task title" },
                        "description": { "type": "string", "description": "Detailed task description" },
                        "assigned_to": { "type": "string", "description": "Agent name or ID to assign the task to (optional)" }
                    },
                    "required": ["title", "description"]
                }),
            },
            ToolDefinition {
                name: tool_name::TASK_CLAIM.to_string(),
                description: "Claim the next available task from the task queue assigned to you or unassigned.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
            ToolDefinition {
                name: tool_name::TASK_COMPLETE.to_string(),
                description: "Mark a previously claimed task as completed with a result.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string", "description": "The task ID to complete" },
                        "result": { "type": "string", "description": "The result or outcome of the task" }
                    },
                    "required": ["task_id", "result"]
                }),
            },
            ToolDefinition {
                name: tool_name::TASK_LIST.to_string(),
                description: "List tasks in the shared queue, optionally filtered by status (pending, in_progress, completed).".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "status": { "type": "string", "description": "Filter by status: pending, in_progress, completed (optional)" }
                    }
                }),
            },
            ToolDefinition {
                name: tool_name::TASK_STATUS.to_string(),
                description: "Look up a single task on the shared queue by ID and return its status, result, title, assignee, created_at, and completed_at. Native counterpart of the comms_task_status MCP bridge tool — no MCP load required when polling for a delegated task's outcome. Any agent that knows the task_id can read it — task visibility is shared across all agents in the workspace, mirroring task_list / comms_task_status semantics.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string", "description": "The task ID returned by task_post" }
                    },
                    "required": ["task_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::EVENT_PUBLISH.to_string(),
                description: "Publish a custom event that can trigger proactive agents. Use to broadcast signals to the agent fleet.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "event_type": { "type": "string", "description": "Type identifier for the event (e.g., 'code_review_requested')" },
                        "payload": { "type": "object", "description": "JSON payload data for the event" }
                    },
                    "required": ["event_type"]
                }),
            },
            ToolDefinition {
                name: tool_name::SKILL_READ_FILE.to_string(),
                description: "Read a companion file from an installed skill. Use when a skill's prompt context references additional files by relative path (e.g. 'see references/syntax.md').".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "skill": { "type": "string", "description": "The skill name as listed in Available Skills" },
                        "path": { "type": "string", "description": "Path relative to the skill directory, e.g. 'references/query-syntax.md'" }
                    },
                    "required": ["skill", "path"]
                }),
            },
            ToolDefinition {
                name: tool_name::SCHEDULE_CREATE.to_string(),
                description: "Schedule a recurring task using natural language or cron syntax. Examples: 'every 5 minutes', 'daily at 9am', 'weekdays at 6pm', '0 */5 * * *'.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "description": { "type": "string", "description": "What this schedule does (e.g., 'Check for new emails')" },
                        "schedule": { "type": "string", "description": "Natural language or cron expression (e.g., 'every 5 minutes', 'daily at 9am', '0 */5 * * *')" },
                        "tz": { "type": "string", "description": "IANA timezone for time-of-day schedules (e.g., 'Asia/Shanghai', 'US/Eastern'). Omit for UTC. Always set this for schedules like 'daily at 9am' so they run in the user's local time." },
                        "agent": { "type": "string", "description": "Agent name or ID to run this task (optional, defaults to self)" }
                    },
                    "required": ["description", "schedule"]
                }),
            },
            ToolDefinition {
                name: tool_name::SCHEDULE_LIST.to_string(),
                description: "List all scheduled tasks with their IDs, descriptions, schedules, and next run times.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
            ToolDefinition {
                name: tool_name::SCHEDULE_DELETE.to_string(),
                description: "Pause (disable) a scheduled task by its ID. The task stops running but its configuration is preserved, so it can be resumed later with schedule_resume. This does NOT permanently delete the task — only a human operator can hard-delete a schedule via the dashboard.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "The schedule ID to pause" }
                    },
                    "required": ["id"]
                }),
            },
            ToolDefinition {
                name: tool_name::SCHEDULE_RESUME.to_string(),
                description: "Resume (re-enable) a scheduled task that was previously paused with schedule_delete. The task starts running on its original schedule again.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "The schedule ID to resume" }
                    },
                    "required": ["id"]
                }),
            },
            ToolDefinition {
                name: tool_name::KNOWLEDGE_ADD_ENTITY.to_string(),
                description: "Add an entity to the knowledge graph. Entities represent people, organizations, projects, concepts, locations, tools, etc.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Display name of the entity" },
                        "entity_type": { "type": "string", "description": "Type: person, organization, project, concept, event, location, document, tool, or a custom type" },
                        "properties": { "type": "object", "description": "Arbitrary key-value properties (optional)" }
                    },
                    "required": ["name", "entity_type"]
                }),
            },
            ToolDefinition {
                name: tool_name::KNOWLEDGE_ADD_RELATION.to_string(),
                description: "Add a relation between two entities in the knowledge graph.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "source": { "type": "string", "description": "Source entity ID or name" },
                        "relation": { "type": "string", "description": "Relation type: works_at, knows_about, related_to, depends_on, owned_by, created_by, located_in, part_of, uses, produces, or a custom type" },
                        "target": { "type": "string", "description": "Target entity ID or name" },
                        "confidence": { "type": "number", "description": "Confidence score 0.0-1.0 (default: 1.0)" },
                        "properties": { "type": "object", "description": "Arbitrary key-value properties (optional)" }
                    },
                    "required": ["source", "relation", "target"]
                }),
            },
            ToolDefinition {
                name: tool_name::KNOWLEDGE_QUERY.to_string(),
                description: "Query the knowledge graph. Filter by source entity, relation type, and/or target entity. Returns matching entity-relation-entity triples.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "source": { "type": "string", "description": "Filter by source entity name or ID (optional)" },
                        "relation": { "type": "string", "description": "Filter by relation type (optional)" },
                        "target": { "type": "string", "description": "Filter by target entity name or ID (optional)" },
                        "max_depth": { "type": "integer", "description": "Maximum traversal depth (default: 1)" }
                    }
                }),
            },
            ToolDefinition {
                name: tool_name::IMAGE_ANALYZE.to_string(),
                description: "Analyze an image file — returns format, dimensions, file size, and a base64 preview. For vision-model analysis, include a prompt.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path to the image file" },
                        "prompt": { "type": "string", "description": "Optional prompt for vision analysis (e.g., 'Describe what you see')" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: tool_name::LOCATION_GET.to_string(),
                description: "Get approximate geographic location based on IP address. Returns city, country, coordinates, and timezone.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
            ToolDefinition {
                name: tool_name::BROWSER_NAVIGATE.to_string(),
                description: "Navigate a browser to a URL. Returns the page title and readable content as markdown. Opens a persistent browser session.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "The URL to navigate to (http/https only)" }
                    },
                    "required": ["url"]
                }),
            },
            ToolDefinition {
                name: tool_name::BROWSER_CLICK.to_string(),
                description: "Click an element on the current browser page by link marker, CSS selector, or visible text. Returns the resulting page state. Prefer the ⟨n⟩ marker from the page's link table: it identifies one exact link, where matching on visible text picks the first element merely containing it. A marker describes the page as it was last read, so re-read the page before clicking one if the page may have changed since.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "selector": { "type": "string", "description": "A link marker from the page's link table (e.g., '⟨12⟩'), a CSS selector (e.g., '#submit-btn', '.add-to-cart'), or visible text to click" }
                    },
                    "required": ["selector"]
                }),
            },
            ToolDefinition {
                name: tool_name::BROWSER_TYPE.to_string(),
                description: "Type text into an input field on the current browser page.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "selector": { "type": "string", "description": "CSS selector for the input field (e.g., 'input[name=\"email\"]', '#search-box')" },
                        "text": { "type": "string", "description": "The text to type into the field" }
                    },
                    "required": ["selector", "text"]
                }),
            },
            ToolDefinition {
                name: tool_name::BROWSER_SCREENSHOT.to_string(),
                description: "Take a screenshot of the current browser page. Returns a base64-encoded PNG image.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
            ToolDefinition {
                name: tool_name::BROWSER_READ_PAGE.to_string(),
                description: "Read the current browser page content as structured markdown. Use after clicking or navigating to see the updated page.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
            ToolDefinition {
                name: tool_name::BROWSER_CLOSE.to_string(),
                description: "Close the browser session. The browser will also auto-close when the agent loop ends.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
            ToolDefinition {
                name: tool_name::BROWSER_SCROLL.to_string(),
                description: "Scroll the browser page. Use this to see content below the fold or navigate long pages.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "direction": { "type": "string", "description": "Scroll direction: 'up', 'down', 'left', 'right' (default: 'down')" },
                        "amount": { "type": "integer", "description": "Pixels to scroll (default: 600)" }
                    }
                }),
            },
            ToolDefinition {
                name: tool_name::BROWSER_WAIT.to_string(),
                description: "Wait for a CSS selector to appear on the page. Useful for dynamic content that loads asynchronously.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "selector": { "type": "string", "description": "CSS selector to wait for" },
                        "timeout_ms": { "type": "integer", "description": "Max wait time in milliseconds (default: 5000, max: 30000)" }
                    },
                    "required": ["selector"]
                }),
            },
            ToolDefinition {
                name: tool_name::BROWSER_RUN_JS.to_string(),
                description: "Run JavaScript on the current browser page and return the result. For advanced interactions that other browser tools cannot handle.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "expression": { "type": "string", "description": "JavaScript expression to run in the page context" }
                    },
                    "required": ["expression"]
                }),
            },
            ToolDefinition {
                name: tool_name::BROWSER_BACK.to_string(),
                description: "Go back to the previous page in browser history.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
        ]);

        #[cfg(feature = "media")]
        tools.extend(vec![
            ToolDefinition {
                name: tool_name::MEDIA_DESCRIBE.to_string(),
                description: "Describe an image using a vision-capable LLM. Auto-selects the best available provider (Anthropic, OpenAI, or Gemini). Returns a text description of the image content.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path to the image file (relative to workspace)" },
                        "prompt": { "type": "string", "description": "Optional prompt to guide the description (e.g., 'Extract all text from this image')" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: tool_name::MEDIA_TRANSCRIBE.to_string(),
                description: "Transcribe audio to text using speech-to-text. Auto-selects the best available provider (Groq Whisper or OpenAI Whisper). Also accepts video containers — the audio track is extracted server-side and the video is discarded. Returns the transcript.\n\nFor a recording longer than a few minutes, transcribe it in windows and write to a file: pass `max_secs` (and `out_path`), then repeat with `start_sec` = the `next_start_sec` from the response while `has_more` is true. A whole long recording returned in one result is too large to reach you intact.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": format!("Path to the audio or video file (relative to workspace). Audio: {SUPPORTED_AUDIO_EXTS_DOC}. Video (audio track extracted, video discarded): {SUPPORTED_VIDEO_EXTS_DOC}.") },
                        "language": { "type": "string", "description": "Optional ISO-639-1 language code (e.g., 'en', 'es', 'ja'). Improves accuracy when known; the provider auto-detects when omitted." },
                        "prompt": { "type": "string", "description": "Optional context to guide transcription — domain vocabulary, proper nouns, or acronyms likely to appear. Also improves punctuation and casing on long recordings." },
                        "start_sec": { "type": "number", "description": "Start of the window to transcribe, in seconds from the beginning of the recording. Defaults to 0. Continue a walk by passing the previous response's `next_start_sec` — do NOT guess an offset. A `start_sec` more than ~10 seconds past the end of the recording does not come back empty: it returns the BEGINNING of the recording instead, which you would then be reading as though it were the part you asked for." },
                        "max_secs": { "type": "number", "description": "Length of the window to transcribe, in seconds of media. Defaults to 600 (10 minutes) when either window field is given. Setting only this transcribes the first window. Lower it if transcription times out — the request is bounded by wall-clock, and how much media fits depends on provider speed." },
                        "out_path": { "type": "string", "description": "Workspace-relative path to write the transcript to as UTF-8. The transcript then does NOT appear in the result — instead you get `written_to`, `file_bytes` and `file_sha256` (the whole file as it now stands, across every window so far) plus `window_chars` and `window_preview` (this call only). Windows append to the same file separated by a newline; a window starting at 0 begins a new one, so repeated calls assemble one transcript. Use this for anything long: an inline transcript above ~16 KB does not reach you intact." }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: tool_name::IMAGE_GENERATE.to_string(),
                description: "Generate images from a text prompt. Supports multiple providers: OpenAI (dall-e-3, gpt-image-1), Gemini (imagen-3.0), MiniMax (image-01). Auto-detects configured provider if not specified.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "prompt": { "type": "string", "description": "Text description of the image to generate (max 4000 chars)" },
                        "model": { "type": "string", "description": "Model to use (e.g. 'dall-e-3', 'imagen-3.0-generate-002', 'image-01'). Uses provider default if not specified." },
                        "aspect_ratio": { "type": "string", "description": "Aspect ratio: '1:1' (default), '16:9', '9:16'" },
                        "width": { "type": "integer", "description": "Image width in pixels (provider-specific)" },
                        "height": { "type": "integer", "description": "Image height in pixels (provider-specific)" },
                        "quality": { "type": "string", "description": "Quality: 'hd', 'standard', etc." },
                        "count": { "type": "integer", "description": "Number of images (1-4, default: 1)" },
                        "provider": { "type": "string", "description": "Provider (openai, gemini, minimax). Auto-detects if not specified." }
                    },
                    "required": ["prompt"]
                }),
            },
            ToolDefinition {
                name: tool_name::VIDEO_GENERATE.to_string(),
                description: "Generate a video from a text prompt or reference image. Returns a task_id for polling. Use video_status to check progress.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "prompt": { "type": "string", "description": "Text description of the video to generate (required unless image_url is provided)" },
                        "image_url": { "type": "string", "description": "Reference image URL for image-to-video generation" },
                        "model": { "type": "string", "description": "Model ID (default: auto-detect)" },
                        "duration": { "type": "integer", "description": "Duration in seconds (default: 6)" },
                        "resolution": { "type": "string", "description": "Resolution (720P, 768P, 1080P)" },
                        "provider": { "type": "string", "description": "Provider (openai, gemini, minimax). Auto-detects if not specified." }
                    },
                    "required": ["prompt"]
                }),
            },
            ToolDefinition {
                name: tool_name::VIDEO_STATUS.to_string(),
                description: "Check the status of a video generation task. Returns status and download URL when complete.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string", "description": "Task ID from video_generate" },
                        "provider": { "type": "string", "description": "Provider that created the task" }
                    },
                    "required": ["task_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::MUSIC_GENERATE.to_string(),
                description: "Generate music from a prompt and/or lyrics. Saves audio to workspace output/ directory.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "prompt": { "type": "string", "description": "Style/mood description (e.g. 'upbeat pop song')" },
                        "lyrics": { "type": "string", "description": "Song lyrics with optional [Verse], [Chorus] tags" },
                        "model": { "type": "string", "description": "Model ID (default: music-2.5)" },
                        "instrumental": { "type": "boolean", "description": "Generate instrumental only, no vocals" },
                        "provider": { "type": "string", "description": "Provider (default: auto-detect)" }
                    },
                    "required": ["prompt"]
                }),
            },
        ]);

        tools.extend(vec![
            ToolDefinition {
                name: tool_name::CRON_CREATE.to_string(),
                description: "Create a scheduled/cron job. Supports one-shot (at), recurring (every N seconds), and cron expressions. Max 50 jobs per agent.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Job name (max 128 chars, alphanumeric + spaces/hyphens/underscores)" },
                        "schedule": {
                            "type": "object",
                            "description": "Schedule: {\"kind\":\"at\",\"at\":\"2025-01-01T00:00:00Z\"} or {\"kind\":\"every\",\"every_secs\":300} or {\"kind\":\"cron\",\"expr\":\"0 */6 * * *\",\"tz\":\"America/New_York\"}. For cron schedules, always include \"tz\" (IANA timezone, e.g. \"Asia/Shanghai\", \"Europe/London\") so the schedule runs in the user's local time. Omitting tz defaults to UTC."
                        },
                        "action": {
                            "type": "object",
                            "description": "Action: {\"kind\":\"system_event\",\"text\":\"...\"} or {\"kind\":\"agent_turn\",\"message\":\"...\",\"timeout_secs\":300}"
                        },
                        "delivery": {
                            "type": "object",
                            "description": "Delivery target: {\"kind\":\"none\"} or {\"kind\":\"channel\",\"channel\":\"telegram\"} or {\"kind\":\"last_channel\"}"
                        },
                        "one_shot": { "type": "boolean", "description": "If true, auto-delete after execution. Default: false" },
                        "session_mode": { "type": "string", "enum": ["persistent", "new"], "description": "Session behaviour for AgentTurn actions. 'persistent' (default): all fires share one dedicated cron session, preserving history across runs. 'new': each fire gets a fresh isolated session with no memory of previous runs." }
                    },
                    "required": ["name", "schedule", "action"]
                }),
            },
            ToolDefinition {
                name: tool_name::CRON_LIST.to_string(),
                description: "List all scheduled/cron jobs for the current agent.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
            ToolDefinition {
                name: tool_name::CRON_CANCEL.to_string(),
                description: "Pause (disable) a scheduled/cron job by its ID. The job stops firing but its configuration is preserved, so it can be re-enabled later with cron_enable. This does NOT permanently delete the job — only a human operator can hard-delete a cron job via the dashboard.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "job_id": { "type": "string", "description": "The UUID of the cron job to pause" }
                    },
                    "required": ["job_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::CRON_ENABLE.to_string(),
                description: "Re-enable (resume) a scheduled/cron job that was previously paused with cron_cancel. The job starts firing on its original schedule again.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "job_id": { "type": "string", "description": "The UUID of the cron job to re-enable" }
                    },
                    "required": ["job_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::CHANNEL_SEND.to_string(),
                description: "Send a message or media to a user on a configured channel (email, telegram, slack, etc). For email: recipient is the email address; optionally set subject. For media: set image_url, file_url, or file_path to send an image or file instead of (or alongside) text. Use thread_id to reply in a specific thread/topic. When recipient is omitted during message handling, the tool automatically replies to the original sender.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "channel": { "type": "string", "description": "Channel adapter name (e.g., 'email', 'telegram', 'slack', 'discord')" },
                        "recipient": { "type": "string", "description": "Platform-specific recipient identifier (email address, user ID, etc.). Omit only when replying from an inbound message context where the original sender is available." },
                        "subject": { "type": "string", "description": "Optional subject line (used for email; ignored for other channels)" },
                        "message": { "type": "string", "description": "The message body to send (required for text, optional caption for media)" },
                        "image_url": { "type": "string", "description": "URL of an image to send (supported on Telegram, Discord, Slack)" },
                        "file_url": { "type": "string", "description": "URL of a file to send as attachment" },
                        "file_path": { "type": "string", "description": "Local file path to send as attachment (reads from disk; use instead of file_url for local files)" },
                        "filename": { "type": "string", "description": "Filename for file attachments (defaults to the basename of file_path, or 'file')" },
                        "thread_id": { "type": "string", "description": "Thread/topic ID to reply in (e.g., Telegram message_thread_id, Slack thread_ts)" },
                        "account_id": { "type": "string", "description": "Optional account_id of the specific configured bot to send through (e.g., 'admin-bot'). During an inbound conversation, sends to that same channel default to the bot account the conversation runs on; out of band, name the account when the channel has several configured instances." },
                        "poll_question": { "type": "string", "description": "Question for a poll (starts a poll, mutually exclusive with image_url/file_url/file_path)" },
                        "poll_options": { "type": "array", "items": { "type": "string" }, "description": "Answer options for the poll (2-10 items, required with poll_question)" },
                        "poll_is_quiz": { "type": "boolean", "description": "Set to true for a quiz mode (one correct answer)" },
                        "poll_correct_option": { "type": "integer", "description": "Index of the correct answer (0-based, for quiz mode)" },
                        "poll_explanation": { "type": "string", "description": "Explanation shown after answering (quiz mode)" }
                    },
                    "required": ["channel", "message"]
                }),
            },
            ToolDefinition {
                name: tool_name::CHANNEL_DM.to_string(),
                description: "Deliver a message privately to ONE member of the group conversation you are currently in, instead of posting where everyone can read it. Use it to tell a single person their task is done, or to return a result only they asked for. The recipient must be someone the daemon has seen speak in this conversation — call channel_members and pick a member whose source is \"observed\"; a member listed as \"enumerated\" is known to the platform but has never addressed you, and this tool will refuse them. Only available while handling an inbound channel message; the channel, the conversation and the bot account all come from that message and cannot be overridden. Platform limits: Slack opens a DM with any workspace member, but Telegram and Discord bots cannot message a user who has never started a chat with them, and that send fails rather than falling back to the group.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "message": { "type": "string", "description": "The text to deliver privately to that one member." },
                        "user_id": { "type": "string", "description": "Platform user id of the member to reach (Slack 'U…', Telegram numeric id, WhatsApp participant JID), as returned by channel_members. Not the conversation id." }
                    },
                    "required": ["message", "user_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::CHANNEL_MEMBERS.to_string(),
                description: "List the known members of a group conversation on a channel: the platform user_id, display_name, username, and source of each. Use it to answer \"who is in this channel?\", to attribute a request to the person who made it when handing work to an external system, and to obtain the platform user id needed to address one member individually. Each member's source is either \"observed\" (they have spoken here, so channel_dm can reach them) or \"enumerated\" (the platform lists them as a member but they have never addressed you, so channel_dm will refuse them); the reply also carries observed_count and enumerated_count. Both arguments default to the conversation the current message arrived on, so during message handling this can be called with no arguments; a direct message has no roster. Read-only.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "channel": { "type": "string", "description": "Channel type to read the roster of (e.g. 'slack', 'telegram', 'discord', 'whatsapp'). Omit while handling an inbound message to use the channel it arrived on." },
                        "chat_id": { "type": "string", "description": "Platform conversation id (Slack channel id, Telegram chat_id, WhatsApp group JID). Omit while handling an inbound message to use the current conversation — naming a different conversation on that same channel is refused." }
                    }
                }),
            },
            ToolDefinition {
                name: tool_name::HAND_LIST.to_string(),
                description: "List available Hands (curated autonomous packages) and their activation status.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
            ToolDefinition {
                name: tool_name::HAND_ACTIVATE.to_string(),
                description: "Activate a Hand — spawns a specialized autonomous agent with curated tools and skills.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "hand_id": { "type": "string", "description": "The ID of the hand to activate (e.g. 'researcher', 'clip', 'browser')" },
                        "config": { "type": "object", "description": "Optional configuration overrides for the hand's settings" }
                    },
                    "required": ["hand_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::HAND_STATUS.to_string(),
                description: "Check the status and metrics of an active Hand.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "hand_id": { "type": "string", "description": "The ID of the hand to check status for" }
                    },
                    "required": ["hand_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::HAND_DEACTIVATE.to_string(),
                description: "Deactivate a running Hand and stop its agent.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "instance_id": { "type": "string", "description": "The UUID of the hand instance to deactivate" }
                    },
                    "required": ["instance_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::A2A_DISCOVER.to_string(),
                description: "Discover an external A2A agent by fetching its agent card from a URL. Returns the agent's name, description, skills, and supported protocols.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "Base URL of the remote LibreFang/A2A-compatible agent (e.g., 'https://agent.example.com')" }
                    },
                    "required": ["url"]
                }),
            },
            ToolDefinition {
                name: tool_name::A2A_SEND.to_string(),
                description: "Send a task/message to an external A2A agent and get the response. Use agent_name to send to a previously discovered agent, or agent_url for direct addressing.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "message": { "type": "string", "description": "The task/message to send to the remote agent" },
                        "agent_url": { "type": "string", "description": "Direct URL of the remote agent's A2A endpoint" },
                        "agent_name": { "type": "string", "description": "Name of a previously discovered A2A agent (looked up from kernel)" },
                        "session_id": { "type": "string", "description": "Optional session ID for multi-turn conversations" }
                    },
                    "required": ["message"],
                    "anyOf": [
                        { "required": ["agent_url"] },
                        { "required": ["agent_name"] }
                    ]
                }),
            },
        ]);

        #[cfg(feature = "media")]
        tools.extend(vec![
            ToolDefinition {
                name: tool_name::TEXT_TO_SPEECH.to_string(),
                description: "Convert text to speech audio. Supports multiple providers (OpenAI, Gemini, MiniMax, ElevenLabs). Saves audio to workspace output/ directory.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "text": { "type": "string", "description": "The text to convert to speech (max 4096 chars)" },
                        "voice": { "type": "string", "description": "Voice (provider-specific). OpenAI: 'alloy', 'echo', 'fable', 'onyx', 'nova', 'shimmer' (default 'alloy'). ElevenLabs: the 20-character voice_id from https://elevenlabs.io/app/voice-library (e.g. '21m00Tcm4TlvDq8ikWAM' for Rachel); names like 'Rachel' are NOT accepted." },
                        "format": { "type": "string", "description": "Output format: 'mp3', 'opus', 'aac', 'flac', 'wav' (default: 'mp3')" },
                        "output_format": { "type": "string", "enum": librefang_types::config::TTS_OUTPUT_FORMATS, "description": "Final output format. 'ogg_opus' converts to OGG Opus via ffmpeg (required for voice notes on WhatsApp and other messaging channels); falls back to provider format if ffmpeg is unavailable or conversion fails. 'mp3' means no conversion — the provider's own format is kept, whatever it is, so a provider returning Opus still yields Opus. Omit to use the operator's `[tts] output_format` setting, which itself defaults to 'mp3'." },
                        "provider": { "type": "string", "description": "Provider: 'openai', 'gemini', 'minimax', 'elevenlabs'. Auto-detected if omitted." },
                        "model": { "type": "string", "description": "Model ID (provider-specific). OpenAI: 'tts-1', 'tts-1-hd'. ElevenLabs: 'eleven_multilingual_v2' (default), 'eleven_turbo_v2_5'. Default varies by provider." },
                        "speed": { "type": "number", "description": "Playback speed (0.25-4.0). OpenAI only. Default: 1.0" }
                    },
                    "required": ["text"]
                }),
            },
            ToolDefinition {
                name: tool_name::SPEECH_TO_TEXT.to_string(),
                description: format!("Transcribe audio to text using speech-to-text. Auto-selects Groq Whisper or OpenAI Whisper. Supported audio formats: {SUPPORTED_AUDIO_EXTS_DOC}. Also accepts video containers ({SUPPORTED_VIDEO_EXTS_DOC}) — the audio track is extracted server-side and the video is discarded."),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path to the audio or video file (relative to workspace)" },
                        "language": { "type": "string", "description": "Optional ISO-639-1 language code (e.g., 'en', 'es', 'ja'). Improves accuracy when known; the provider auto-detects when omitted." },
                        "prompt": { "type": "string", "description": "Optional context to guide transcription — domain vocabulary, proper nouns, or acronyms likely to appear. Also improves punctuation and casing on long recordings." }
                    },
                    "required": ["path"]
                }),
            },
        ]);

        tools.extend(vec![
            ToolDefinition {
                name: tool_name::DOCKER_EXEC.to_string(),
                description: "Execute a command inside a Docker container sandbox. Provides OS-level isolation with resource limits, network isolation, and capability dropping. Requires Docker to be installed and docker.enabled=true.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "The command to execute inside the container" }
                    },
                    "required": ["command"]
                }),
            },
            ToolDefinition {
                name: tool_name::PROCESS_START.to_string(),
                description: "Start a long-running process (REPL, server, watcher). Returns a process_id for subsequent poll/write/kill operations. Max 5 processes per agent. Set notify_on_completion to be told when the process exits without polling.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "The executable to run (e.g. 'python', 'node', 'npm')" },
                        "args": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Command-line arguments (e.g. ['-i'] for interactive Python)"
                        },
                        "notify_on_completion": {
                            "type": "boolean",
                            "description": "When true, a completion notification (exit code + tail of output) is delivered back into this session when the process exits or is killed — no polling required. Default false."
                        }
                    },
                    "required": ["command"]
                }),
            },
            ToolDefinition {
                name: tool_name::PROCESS_POLL.to_string(),
                description: "Read accumulated stdout/stderr from a running process. Non-blocking: returns whatever output has buffered since the last poll.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "process_id": { "type": "string", "description": "The process ID returned by process_start" }
                    },
                    "required": ["process_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::PROCESS_WRITE.to_string(),
                description: "Write data to a running process's stdin. A newline is appended automatically if not present.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "process_id": { "type": "string", "description": "The process ID returned by process_start" },
                        "data": { "type": "string", "description": "The data to write to stdin" }
                    },
                    "required": ["process_id", "data"]
                }),
            },
            ToolDefinition {
                name: tool_name::PROCESS_KILL.to_string(),
                description: "Terminate a running process and clean up its resources.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "process_id": { "type": "string", "description": "The process ID returned by process_start" }
                    },
                    "required": ["process_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::PROCESS_LIST.to_string(),
                description: "List all running processes for the current agent, including their IDs, commands, uptime, and alive status.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
            ToolDefinition {
                name: tool_name::GOAL_UPDATE.to_string(),
                description: "Update a goal's status and/or progress. Use this to autonomously track your progress toward assigned goals.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "goal_id": { "type": "string", "description": "The goal's UUID to update" },
                        "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "cancelled"], "description": "New status for the goal (optional)" },
                        "progress": { "type": "integer", "description": "Progress percentage 0-100 (optional)" }
                    },
                    "required": ["goal_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::WORKFLOW_RUN.to_string(),
                description: "Run a registered workflow pipeline end-to-end. Workflows are multi-step agent pipelines (e.g., bug-triage, code-review, test-generation). Accepts a workflow UUID or name. Returns {run_id, output, output_json?, step_outputs:[{step_name,output},...]}; output_json is present only when the final step emitted parseable JSON. Input values may reference artifact-store content with {\"_artifact\":\"sha256:<64-hex>\"}; the runtime resolves the reference to the handle string before the workflow engine substitutes it into step prompts.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "workflow_id": { "type": "string", "description": "The workflow UUID or registered name (e.g., 'bug-triage', 'code-review')" },
                        "input": { "type": "object", "description": "Optional input parameters to pass to the workflow's first step (JSON object). Values may be {\"_artifact\":\"sha256:<hash>\"} to pass file/image refs; call workflow_describe first to see typed parameters." }
                    },
                    "required": ["workflow_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::WORKFLOW_LIST.to_string(),
                description: "List all registered workflow definitions. Returns an array of {id, name, description, step_count, has_input_schema} objects sorted by name. Use this to discover available workflows; call workflow_describe(id) on any entry with has_input_schema=true to learn its parameter shape before invoking it.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "required": []
                }),
            },
            ToolDefinition {
                name: tool_name::WORKFLOW_DESCRIBE.to_string(),
                description: "Describe a workflow's input parameters and step names so the agent knows how to call it. Returns {id, name, description, step_names, input_schema:[{name, param_type, required, description?}]}. param_type is one of 'string'|'number'|'boolean'|'file'|'image'|'agent_id'; 'file'/'image' accept {\"_artifact\":\"sha256:<hash>\"} references at call time. When no [[input_schema]] is declared on the workflow, parameters are auto-detected from {{var}} placeholders in step prompts (every detected var defaults to required=true, param_type=string).".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "workflow_id": { "type": "string", "description": "The workflow UUID or registered name to describe" }
                    },
                    "required": ["workflow_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::WORKFLOW_STATUS.to_string(),
                description: "Get the current status of a workflow run. Returns {run_id, workflow_id, workflow_name, state, started_at, completed_at?, output?, output_json?, error?, step_count, last_step_name?, step_outputs:[{step_name, output},...]}; output_json is present only when the final step emitted parseable JSON. Use the run_id returned by workflow_run or workflow_start.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "run_id": { "type": "string", "description": "The workflow run UUID returned by workflow_run" }
                    },
                    "required": ["run_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::WORKFLOW_START.to_string(),
                description: "Start a workflow asynchronously (fire-and-forget). Returns the run_id immediately without waiting for completion. When called from an agent loop the kernel auto-tracks the run and injects a [System] [ASYNC_RESULT] line into the originating session on completion (#4983); the agent can also poll via workflow_status. Input may reference artifact-store content with {\"_artifact\":\"sha256:<hash>\"}.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "workflow_id": { "type": "string", "description": "The workflow UUID or registered name (e.g., 'bug-triage', 'code-review')" },
                        "input": { "type": "object", "description": "Optional input parameters to pass to the workflow's first step (JSON object). Values may be {\"_artifact\":\"sha256:<hash>\"} to pass file/image refs; call workflow_describe first to see typed parameters." }
                    },
                    "required": ["workflow_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::WORKFLOW_CANCEL.to_string(),
                description: "Cancel a running or paused workflow. Returns the run_id and final state on success. Returns an error if the run is not found or is already in a terminal state (completed, failed, cancelled).".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "run_id": { "type": "string", "description": "The workflow run UUID to cancel" }
                    },
                    "required": ["run_id"]
                }),
            },
            ToolDefinition {
                name: tool_name::WORKFLOW_CREATE.to_string(),
                description: "Define and register a new multi-step workflow so it can be run later with workflow_run / workflow_start. Use this when the same multi-agent sequence is worth repeating; for a one-off, send the agents messages directly instead. The workflow becomes available immediately and outlives the conversation. Names are unique across the daemon: a name already in use is rejected rather than overwritten, so call workflow_list first if you are unsure. Returns {id, name, description, step_count, has_input_schema}.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Unique name, 1-64 characters of letters, digits, '_' and '-'. This is how the workflow is addressed afterwards (e.g. 'nightly-report')." },
                        "description": { "type": "string", "description": "What the workflow does, for whoever reads workflow_list later" },
                        "steps": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 50,
                            "description": "The steps, in execution order. Sequential by default; declare depends_on to run them as a DAG instead.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "name": { "type": "string", "description": "Step name, unique within the workflow. Other steps reference it in depends_on." },
                                    "agent": { "description": "Which agent runs this step. A bare string is the agent's name (agent_list shows what exists). The object forms carry exactly one routing key: {\"name\": \"researcher\"} by name, {\"id\": \"<uuid>\"} by instance UUID, or {\"type\": \"researcher\"} by agent type — find-or-spawn, which reuses a registered agent of that name and otherwise spawns the template of that name, so the workflow stands on its own on an instance where nothing is pre-registered." },
                                    "prompt_template": { "type": "string", "description": "Prompt for this step. {{input}} interpolates the previous step's output; {{var}} interpolates a workflow input parameter or an earlier step's output_var." },
                                    "depends_on": { "type": "array", "items": { "type": "string" }, "description": "Names of steps that must finish first. Any step may be named, including one declared later. Omit for straight-line execution." },
                                    "output_var": { "type": "string", "description": "Store this step's output under this name so later steps can reference it as {{name}}" },
                                    "mode": { "description": "Sequencing for this step: the string \"sequential\" (default), \"fan_out\" to run in parallel with the following fan_out steps, or \"collect\" to gather them. Richer nodes take a tagged object, e.g. {\"conditional\": {\"condition\": \"APPROVED\"}}." },
                                    "error_mode": { "description": "What to do when this step fails: \"fail\" (default, abort the run), \"skip\" (continue without it), or {\"retry\": {\"max_retries\": 3}}." },
                                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 3600, "description": "Wall-clock limit for this step (default 120, ceiling 3600)" },
                                    "required_skills": { "type": "array", "items": { "type": "string" }, "description": "Skills the resolved agent must actually be able to use. Checked right after agent resolution and before the prompt is built, so an unmet requirement fails the run with an error naming the skill and the fix, and bills no LLM call. Omit unless the step cannot work without them." },
                                    "session_mode": { "type": "string", "enum": ["persistent", "new"], "description": "Session this step's invocation uses: \"persistent\" reuses the target agent's long-running session, \"new\" mints a fresh one. Omit to defer to the agent's own setting." },
                                    "inherit_context": { "type": "boolean", "description": "Set false to suppress parent-workflow context injection for this step regardless of the agent's setting. Omit to defer to the agent." }
                                },
                                "required": ["name", "agent", "prompt_template"]
                            }
                        },
                        "input_schema": {
                            "type": "array",
                            "description": "Parameters callers pass to workflow_run. Each becomes a {{name}} placeholder available to every step's prompt_template.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "name": { "type": "string", "description": "Parameter name, as referenced by {{name}} in a prompt_template" },
                                    "param_type": { "type": "string", "enum": ["string", "number", "boolean", "file", "image", "agent_id"], "description": "Value type (default 'string'). Note the key is param_type, not type — this is the same spelling workflow_describe reports back." },
                                    "required": { "type": "boolean", "description": "Whether callers must supply it (default true)" },
                                    "description": { "type": "string", "description": "What the parameter means, shown by workflow_describe" }
                                },
                                "required": ["name"]
                            }
                        },
                        "total_timeout_secs": { "type": "integer", "minimum": 1, "maximum": 86400, "description": "Wall-clock limit for the whole run (ceiling 86400 = 24h). Omit to use the daemon default." }
                    },
                    "required": ["name", "steps"]
                }),
            },
            ToolDefinition {
                name: tool_name::AGENT_TYPE_CREATE.to_string(),
                description: "Author a new agent type — a reusable agent manifest stored on the daemon that agent_spawn, the dashboard and the TUI can all spawn agents from afterwards. Use this when a role is worth repeating (\"release-notes writer\", \"triage bot\"); for a one-off helper, spawn from an existing type instead. The type outlives the conversation. Names are unique across the agent-type catalog and across live agent names: a name already in use is rejected rather than overwritten, so pick another name and call again. Only the seven fields below are settable here — everything else in a manifest (triggers, MCP servers, schedules, exec policy) starts at its default and is edited afterwards through the dashboard. Returns {name, description, provider, model, tools, skills} as stored.".to_string(),
                // The property keys are written in alphabetical order so this schema serializes identically whether serde_json's map is insertion-ordered or sorted (#3298).
                // A tool definition reaches the LLM prompt on every request that ships it, and a key order that varies between processes invalidates the provider's prompt cache while the content is unchanged.
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "description": { "type": "string", "description": "One line on what this agent type is for, shown in the catalog an operator picks from" },
                        "model": { "type": "string", "description": "Model id to run this type on, e.g. 'claude-sonnet-4-5'. Omit to inherit the daemon's configured default model." },
                        "name": { "type": "string", "description": "Unique agent type name, 1-64 characters of letters, digits, '_' and '-' (e.g. 'release-notes-writer'). This is how the type is addressed afterwards, and it is also the file name on disk." },
                        "provider": { "type": "string", "description": "LLM provider for this type, e.g. 'anthropic' or 'openai'. Omit to inherit the daemon's configured default provider." },
                        "skills": { "type": "array", "items": { "type": "string" }, "description": "Skills installed on agents spawned from this type" },
                        "system_prompt": { "type": "string", "description": "The system prompt agents of this type run with. An empty string is stored as an empty prompt, not replaced with canned text." },
                        "tools": { "type": "array", "items": { "type": "string" }, "description": "Tool names granted to agents spawned from this type (agent_list shows what an existing agent has). Omit for the manifest default." }
                    },
                    "required": ["name"]
                }),
            },
            ToolDefinition {
                name: tool_name::SYSTEM_TIME.to_string(),
                description: "Get the current date, time, and timezone. Returns ISO 8601 timestamp, Unix epoch seconds, and timezone info.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "required": []
                }),
            },
            ToolDefinition {
                name: tool_name::CANVAS_PRESENT.to_string(),
                description: "Present an interactive HTML canvas to the user. The HTML is sanitized (no scripts, no event handlers) and saved to the workspace. The dashboard will render it in a panel. Use for rich data visualizations, formatted reports, or interactive UI.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "html": { "type": "string", "description": "The HTML content to present. Must not contain <script> tags, event handlers, or javascript: URLs." },
                        "title": { "type": "string", "description": "Optional title for the canvas panel" }
                    },
                    "required": ["html"]
                }),
            },
            ToolDefinition {
                name: tool_name::READ_ARTIFACT.to_string(),
                description: "Retrieve content from the artifact store. Use this when a previous tool result was truncated with a message like '[tool_result: … | sha256:… | … bytes | preview:]'. Pass the handle exactly as shown (e.g. \"sha256:abc…\"), an optional byte offset (default 0), and an optional length (default 4096, max 65536).".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "handle": {
                            "type": "string",
                            "description": "Artifact handle from the spill stub, e.g. \"sha256:abc123…\" (64 hex chars after the prefix)."
                        },
                        "offset": {
                            "type": "integer",
                            "description": "Byte offset to start reading from (default 0)."
                        },
                        "length": {
                            "type": "integer",
                            "description": "Number of bytes to read (default 4096, max 65536)."
                        }
                    },
                    "required": ["handle"]
                }),
            },
            ToolDefinition {
                name: tool_name::SKILL_EVOLVE_CREATE.to_string(),
                description: "Create a new prompt-only skill from a successful task approach. Use after completing a complex task (5+ tool calls) that involved trial-and-error or a non-trivial workflow worth reusing. The skill becomes available to all agents.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Skill name: lowercase alphanumeric with hyphens (e.g., 'csv-analysis', 'api-debugging')" },
                        "description": { "type": "string", "description": "One-line description of what this skill teaches (max 1024 chars)" },
                        "prompt_context": { "type": "string", "description": "Markdown instructions that will be injected into the system prompt when this skill is active. Should capture the methodology, pitfalls, and best practices discovered." },
                        "tags": { "type": "array", "items": { "type": "string" }, "description": "Tags for discovery (e.g., ['data', 'csv', 'analysis'])" }
                    },
                    "required": ["name", "description", "prompt_context"]
                }),
            },
            ToolDefinition {
                name: tool_name::SKILL_EVOLVE_UPDATE.to_string(),
                description: "Rewrite a skill's prompt_context entirely. Use when the skill needs a major overhaul based on new learnings. Creates a rollback snapshot automatically.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Name of the existing skill to update" },
                        "prompt_context": { "type": "string", "description": "New Markdown instructions (full replacement)" },
                        "changelog": { "type": "string", "description": "Brief description of what changed and why" }
                    },
                    "required": ["name", "prompt_context", "changelog"]
                }),
            },
            ToolDefinition {
                name: tool_name::SKILL_EVOLVE_PATCH.to_string(),
                description: "Make a targeted find-and-replace edit to a skill's prompt_context. Use when only a section needs fixing. Supports fuzzy matching (tolerates whitespace/indent differences).".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Name of the existing skill to patch" },
                        "old_string": { "type": "string", "description": "Text to find in the current prompt_context (fuzzy-matched)" },
                        "new_string": { "type": "string", "description": "Replacement text" },
                        "changelog": { "type": "string", "description": "Brief description of what changed and why" },
                        "replace_all": { "type": "boolean", "description": "Replace all occurrences (default: false)" }
                    },
                    "required": ["name", "old_string", "new_string", "changelog"]
                }),
            },
            ToolDefinition {
                name: tool_name::SKILL_EVOLVE_DELETE.to_string(),
                description: "Delete an agent-evolved skill. Only works on locally-created skills (not marketplace installs).".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Name of the skill to delete" }
                    },
                    "required": ["name"]
                }),
            },
            ToolDefinition {
                name: tool_name::SKILL_EVOLVE_ROLLBACK.to_string(),
                description: "Roll back a skill to its previous version. Use when a recent update degraded the skill's effectiveness.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Name of the skill to roll back" }
                    },
                    "required": ["name"]
                }),
            },
            ToolDefinition {
                name: tool_name::SKILL_EVOLVE_WRITE_FILE.to_string(),
                description: "Add a supporting file to a skill (references, templates, scripts, or assets). Use to enrich a skill with additional context like API docs, code templates, or example configurations.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Name of the skill to add the file to" },
                        "path": { "type": "string", "description": "Relative path under the skill directory (e.g., 'references/api.md', 'templates/config.yaml'). Must be under references/, templates/, scripts/, or assets/" },
                        "content": { "type": "string", "description": "File content to write" }
                    },
                    "required": ["name", "path", "content"]
                }),
            },
            ToolDefinition {
                name: tool_name::SKILL_EVOLVE_REMOVE_FILE.to_string(),
                description: "Remove a supporting file from a skill.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Name of the skill" },
                        "path": { "type": "string", "description": "Relative path of file to remove (e.g., 'references/old-api.md')" }
                    },
                    "required": ["name", "path"]
                }),
            },
            ToolDefinition {
                name: tool_name::TOOL_LOAD.to_string(),
                description: "Load the full JSON schema for a tool by name. Call this before using a tool that is listed in the catalog but not yet declared with a full schema. The loaded tool becomes callable on the next turn.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Tool name to load (e.g., 'file_write', 'browser_navigate')" }
                    },
                    "required": ["name"]
                }),
            },
            ToolDefinition {
                name: tool_name::TOOL_SEARCH.to_string(),
                description: "Find tools by keyword. Returns matching tool names and one-line hints from the full catalog.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Keyword(s) to match against tool names and descriptions (e.g., 'read file', 'screenshot')" },
                        "limit": { "type": "integer", "description": "Max results (default 10)", "minimum": 1, "maximum": 50 }
                    },
                    "required": ["query"]
                }),
            },
        ]);

        tools
    }).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_duplicate_tool_names() {
        let defs = builtin_tool_definitions();
        let mut seen = std::collections::HashSet::new();
        for def in &defs {
            assert!(seen.insert(&def.name), "duplicate tool: {}", def.name);
        }
    }
}
