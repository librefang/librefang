use super::*;
use librefang_types::agent_type_store;

/// Optimistic-concurrency token for the manifest editor (#8424): the SHA-256 of a canonical JSON rendering of the manifest, so a `PATCH` carrying `expected_version` fails with `409` when another writer changed the manifest after the editor was seeded.
///
/// The rendering is canonical because `AgentManifest` carries `HashMap` fields (`tools`, `metadata`, `workspaces`) whose iteration order differs between processes and between two maps built from the same content (#3298).
/// Hashing the TOML text the client sees would hand out a different token for unchanged content after a reload or a re-insert, and the editor would answer a save nobody raced with a spurious `409`.
/// Every object's keys are sorted explicitly rather than relying on `serde_json::Map` being a `BTreeMap`, because the workspace enables serde_json's `preserve_order` feature transitively.
fn manifest_version(manifest: &librefang_types::agent::AgentManifest) -> String {
    use sha2::{Digest, Sha256};

    fn canonicalize(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.sort_keys();
                map.values_mut().for_each(canonicalize);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(canonicalize),
            _ => {}
        }
    }

    let mut value = match serde_json::to_value(manifest) {
        Ok(value) => value,
        Err(e) => {
            // An empty token would match every other failed serialization and silently disable the check, so hash the error text instead: still deterministic, never equal to a real manifest's token.
            tracing::error!(error = %e, "failed to serialize agent manifest for its version token");
            serde_json::Value::String(format!("unserializable manifest: {e}"))
        }
    };
    canonicalize(&mut value);
    let mut hasher = Sha256::new();
    hasher.update(value.to_string().as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Check the `expected_version` an agent-manifest writer carried against the
/// live manifest (#8424).
///
/// Returns the `409 Conflict` response (translated into the request's language)
/// when a non-empty token no longer matches, so the caller can return it
/// directly. A missing token, an empty token, or an agent that no longer
/// exists all skip the check — the write path owns those outcomes.
///
/// Every endpoint that mutates the manifest but is *not* the full-editor
/// `PATCH` (`PUT /tools`, `/skills`, `/mcp_servers`, `/channels`) shares this:
/// each one moves the same ETag the editor echoes, so without the check a
/// panel save built on a superseded read can silently overwrite whatever the
/// concurrent writer added.
pub(crate) fn check_expected_manifest_version(
    state: &Arc<AppState>,
    agent_id: AgentId,
    expected: Option<&str>,
    t: &ErrorTranslator,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    let expected = expected?;
    if expected.is_empty() {
        return None;
    }
    // Registry entry gone: no live manifest to compare against. The write
    // path reports the not-found/invalid-agent outcome instead of a 409 that
    // would misdescribe it.
    let current = state
        .kernel
        .agent_registry()
        .get(agent_id)
        .map(|entry| manifest_version(&entry.manifest))?;
    if current != expected {
        return Some((
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": t.t("api-error-agent-manifest-conflict")})),
        ));
    }
    None
}

// ---------------------------------------------------------------------------
// Shared manifest resolution helper
// ---------------------------------------------------------------------------
/// Maximum manifest size (1MB) to prevent parser memory exhaustion.
///
/// `pub(crate)` because every surface that accepts a whole agent manifest — the
/// agent spawn path here and `PUT /api/templates/{name}/toml` in
/// `agent_templates` — must enforce the same cap, not just this one.
pub(crate) const MAX_MANIFEST_SIZE: usize = 1024 * 1024;

/// Resolved manifest ready for spawning.
struct ResolvedManifest {
    manifest: AgentManifest,
    name: String,
}

/// Error from manifest resolution — carries a user-facing message.
struct ManifestError {
    message: String,
    /// Machine-readable code, decided where the error is raised.
    /// It is what `spawn_agent` maps to an HTTP status, so a new failure mode must set it — `None` falls back to `400 invalid_manifest`.
    /// This exists because the status used to be recovered by matching substrings of `message`, which is already translated into nine locales: every such arm was true in English and false everywhere else, so the same failure answered 403 to one caller and 400 to another purely by `Accept-Language`.
    code: Option<&'static str>,
}

/// Resolve a `SpawnRequest` into a parsed `AgentManifest`.
///
/// Handles template lookup, path sanitization, size guard, signed manifest
/// verification, and TOML parsing — shared by both single and bulk spawn.
async fn resolve_manifest(
    state: &AppState,
    req: &SpawnRequest,
    lang: &'static str,
) -> Result<ResolvedManifest, ManifestError> {
    // Resolve template name → manifest text, or take a client-supplied one.
    let mut used_template: Option<String> = None;
    let manifest_toml: String = if req.manifest_toml.trim().is_empty() {
        // A signature covers exactly the bytes the client signed, so `signed_manifest` + `template` is rejected: a template supplies the manifest server-side, and no client-supplied bytes are left to verify against.
        // A signature-pinned spawn therefore pins only content the client supplied, never whatever the template store holds at verification time.
        if req.signed_manifest.is_some() {
            let t = ErrorTranslator::new(lang);
            return Err(ManifestError {
                message: t.t("api-error-manifest-signed-template-conflict"),
                code: Some("invalid_manifest"),
            });
        }
        if let Some(ref tmpl_name) = req.template {
            let safe_name: String = tmpl_name
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if safe_name.is_empty() || safe_name != *tmpl_name {
                let t = ErrorTranslator::new(lang);
                return Err(ManifestError {
                    message: t.t("api-error-template-invalid-name"),
                    code: Some("invalid_template_name"),
                });
            }
            let home = state.kernel.config_ref().home_dir.clone();
            // The candidate order is owned by the kernel, so this door, the ephemeral spawn engine and the step-agent resolvers all answer "does this template exist?" the same way: the writable agent-type store, then the live instance, then the read-only registry checkout (see `agent_template_candidates`).
            //
            // The **agent type** comes first because it is what a deployment copies from — a spec, which the API never writes a `workspace` into (`AgentTypeSpec` has no such field) — whereas the instance is a live agent's own manifest, with spawn's resolved absolute workspace already written into it.
            // A hand-written file in either store can still carry a `workspace`, which is why the decision about honouring one is made in the kernel, where every caller passes. See `kernel/spawn.rs`.
            let candidates =
                librefang_kernel::agent_template::agent_template_candidates(&home, &safe_name);
            let mut found: Option<String> = None;
            for candidate in &candidates {
                // Use tokio::fs to avoid blocking in an async context
                match tokio::fs::read_to_string(candidate).await {
                    Ok(content) => {
                        found = Some(content);
                        break;
                    }
                    // Only an absent file continues the search, exactly as `load_agent_template` does: an existing file that cannot be read is a real failure, not a reason to serve a different manifest than the one on the operator's disk.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => {
                        tracing::warn!(
                            template = %safe_name,
                            path = %candidate.display(),
                            error = %e,
                            "Failed to read agent template"
                        );
                        let t = ErrorTranslator::new(lang);
                        return Err(ManifestError {
                            message: t.t("api-error-template-read-failed"),
                            code: Some("template_read_failed"),
                        });
                    }
                }
            }
            match found {
                Some(content) => {
                    used_template = Some(safe_name.clone());
                    content
                }
                None => {
                    let t = ErrorTranslator::new(lang);
                    return Err(ManifestError {
                        message: t.t_args("api-error-template-not-found", &[("name", &safe_name)]),
                        code: Some("template_not_found"),
                    });
                }
            }
        } else {
            let t = ErrorTranslator::new(lang);
            return Err(ManifestError {
                message: t.t("api-error-template-required"),
                code: Some("template_required"),
            });
        }
    } else {
        req.manifest_toml.clone()
    };

    // Size guard — bounds the inline `manifest_toml` and the content of a resolved template file alike: a template is read into memory here, so the same cap applies before either is parsed or verified.
    if manifest_toml.len() > MAX_MANIFEST_SIZE {
        let t = ErrorTranslator::new(lang);
        return Err(ManifestError {
            message: t.t("api-error-manifest-too-large"),
            code: Some("manifest_too_large"),
        });
    }

    // SECURITY: Verify Ed25519 signature when provided. `signed_manifest` +
    // `template` is rejected above, so only the inline manifest reaches this
    // comparison, against the exact content the client supplied.
    if let Some(ref signed_json) = req.signed_manifest {
        match state.kernel.verify_signed_manifest(signed_json) {
            Ok(verified_toml) => {
                if verified_toml.trim() != manifest_toml.trim() {
                    tracing::warn!("Signed manifest content does not match manifest_toml");
                    let t = ErrorTranslator::new(lang);
                    return Err(ManifestError {
                        message: t.t("api-error-manifest-signature-mismatch"),
                        code: Some("signature_invalid"),
                    });
                }
            }
            Err(e) => {
                tracing::warn!("Manifest signature verification failed: {e}");
                state.kernel.audit().record(
                    "system",
                    librefang_kernel::audit::AuditAction::AuthAttempt,
                    "manifest signature verification failed",
                    format!("error: {e}"),
                );
                let t = ErrorTranslator::new(lang);
                return Err(ManifestError {
                    message: t.t("api-error-manifest-signature-failed"),
                    code: Some("signature_invalid"),
                });
            }
        }
    }

    // Parse TOML
    let mut manifest: AgentManifest = match toml::from_str(&manifest_toml) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("Failed to parse agent manifest TOML: {e}");
            let t = ErrorTranslator::new(lang);
            return Err(ManifestError {
                message: t.t("api-error-manifest-invalid-format"),
                code: Some("invalid_manifest"),
            });
        }
    };

    // Allow callers to override the manifest name, enabling multiple agents
    // from the same template with distinct names.
    if let Some(ref custom_name) = req.name {
        if !custom_name.trim().is_empty() {
            manifest.name = custom_name.trim().to_string();
        }
    }
    if let Some(template_name) = used_template {
        // A workspace the template carried is *not* dropped here.
        // Whether it may be honoured is a question about where the path points, and only the kernel can answer it — it is the one place every door passes through, and a caller that supplies `manifest_toml` directly (the CLI expands a template before posting it) never reaches this function at all.
        // See the guard in `kernel/spawn.rs`.
        manifest.source_template = Some(template_name);
    }

    let name = manifest.name.clone();
    Ok(ResolvedManifest { manifest, name })
}

/// POST /api/agents — Spawn a new agent.
///
/// Honours `Idempotency-Key` (#3637): when set, a duplicate request
/// with the same key + same body replays the cached response instead
/// of spawning a second agent. A different body under the same key is
/// rejected with 409 Conflict.
#[utoipa::path(
    post,
    path = "/api/agents",
    tag = "agents",
    request_body = crate::types::SpawnRequest,
    responses(
        (status = 200, description = "Agent spawned", body = crate::types::SpawnResponse),
        (status = 400, description = "Invalid manifest"),
        (status = 409, description = "Idempotency-Key was reused with a different request body")
    )
)]
pub async fn spawn_agent(
    State(state): State<Arc<AppState>>,
    lang: Option<axum::Extension<RequestLanguage>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let l = super::resolve_lang(lang.as_ref());
    let key = crate::idempotency::extract_key(&headers);
    let body_bytes: Vec<u8> = body.to_vec();
    let store = Arc::clone(&state.idempotency_store);
    let inner_body = body_bytes.clone();

    crate::idempotency::run_idempotent(
        store.as_ref(),
        key.as_deref(),
        &body_bytes,
        move || async move { spawn_agent_inner(state, l, &inner_body).await },
    )
    .await
}

/// Inner handler — produces a `(StatusCode, Vec<u8>)` snapshot suitable
/// for caching by the Idempotency-Key middleware. JSON-encodes once
/// here so the cached and replay paths share the exact same bytes.
async fn spawn_agent_inner(
    state: Arc<AppState>,
    l: &'static str,
    body_bytes: &[u8],
) -> (StatusCode, Vec<u8>) {
    let req: SpawnRequest = match serde_json::from_slice(body_bytes) {
        Ok(r) => r,
        Err(e) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                format!("Invalid JSON body: {e}"),
            );
        }
    };

    let resolved = match resolve_manifest(&state, &req, l).await {
        Ok(r) => r,
        Err(e) => {
            // Every status comes from the code the raise site set. This used to
            // match substrings of `e.message`, which is already translated — so
            // `contains("signature verification failed")` was true in English and
            // false in the other eight locales, and a rejected signature came back
            // as 400 "malformed request" to anyone not reading English.
            let (status, code) = match e.code {
                // The template exists as far as we know; we could not read it.
                // That is a server-side fault, not a malformed request.
                Some(c @ "template_read_failed") => (StatusCode::INTERNAL_SERVER_ERROR, c),
                Some(c @ "manifest_too_large") => (StatusCode::PAYLOAD_TOO_LARGE, c),
                Some(c @ "template_not_found") => (StatusCode::NOT_FOUND, c),
                Some(c @ "signature_invalid") => (StatusCode::FORBIDDEN, c),
                Some(c) => (StatusCode::BAD_REQUEST, c),
                None => (StatusCode::BAD_REQUEST, "invalid_manifest"),
            };
            return json_error(status, code, e.message);
        }
    };

    match state.kernel.spawn_agent_typed(resolved.manifest) {
        Ok(id) => {
            let body = serde_json::to_vec(&SpawnResponse {
                agent_id: id.to_string(),
                name: resolved.name,
            })
            .unwrap_or_else(|_| b"{}".to_vec());
            (StatusCode::CREATED, body)
        }
        Err(e) => {
            tracing::warn!("Spawn failed: {e}");
            let t = ErrorTranslator::new(l);
            let (status, code) = match &e {
                crate::error::KernelError::LibreFang(
                    librefang_types::error::LibreFangError::AgentAlreadyExists(_),
                ) => (StatusCode::CONFLICT, "agent_already_exists"),
                // A caller mistake the kernel types (reserved name prefix, unsatisfiable `tool_exec_backend`, …) follows the canonical table instead of collapsing into a scrubbed 500.
                crate::error::KernelError::LibreFang(inner)
                    if crate::error::kernel_op_status(inner)
                        != StatusCode::INTERNAL_SERVER_ERROR =>
                {
                    (
                        crate::error::kernel_op_status(inner),
                        crate::error::kernel_op_code(inner),
                    )
                }
                _ => (StatusCode::INTERNAL_SERVER_ERROR, "spawn_failed"),
            };
            // 409 (duplicate name) echoes the kernel message — useful
            // to the caller and free of internal detail. The 500
            // catch-all scrubs (audit: rusqlite-errors-leak): a spawn
            // failure rooted in the memory substrate would otherwise
            // leak SQL detail. Full error already logged above.
            let body = if status == StatusCode::INTERNAL_SERVER_ERROR {
                t.t("api-error-internal")
            } else {
                t.t_args("api-error-agent-error", &[("error", &e.to_string())])
            };
            json_error(status, code, body)
        }
    }
}

// `validate_bulk_size` lives at `routes/mod.rs` so non-agent bulk handlers
// (approvals, users, workflows) can reuse the same guard before they reach
// any `Vec::with_capacity(len)`. See
// `docs/issues/bulk-with-capacity-no-validate.md`.
/// POST /api/agents/bulk — Create multiple agents at once.
#[utoipa::path(
    post,
    path = "/api/agents/bulk",
    tag = "agents",
    request_body(content = BulkCreateRequest, description = "Array of agent spawn requests"),
    responses(
        (status = 200, description = "Create multiple agents at once", body = crate::types::JsonObject)
    )
)]
pub async fn bulk_create_agents(
    State(state): State<Arc<AppState>>,
    lang: Option<axum::Extension<RequestLanguage>>,
    Json(req): Json<BulkCreateRequest>,
) -> impl IntoResponse {
    let l = super::resolve_lang(lang.as_ref());
    if let Err(resp) = crate::validation::validate_bulk_size(req.agents.len(), BULK_LIMIT) {
        return resp;
    }

    let mut results: Vec<BulkCreateResult> = Vec::with_capacity(req.agents.len());

    for (index, spawn_req) in req.agents.iter().enumerate() {
        match resolve_manifest(&state, spawn_req, l).await {
            Err(e) => {
                results.push(BulkCreateResult {
                    index,
                    success: false,
                    agent_id: None,
                    name: None,
                    error: Some(e.message),
                    code: e.code,
                });
            }
            Ok(resolved) => {
                let name = resolved.name.clone();
                match state.kernel.spawn_agent_typed(resolved.manifest) {
                    Ok(id) => {
                        results.push(BulkCreateResult {
                            index,
                            success: true,
                            agent_id: Some(id.to_string()),
                            name: Some(name),
                            error: None,
                            code: None,
                        });
                    }
                    Err(e) => {
                        let t = ErrorTranslator::new(l);
                        // Same code/error split as the single-spawn path
                        // (`spawn_agent_inner`) so a bulk caller can branch on
                        // `code` identically to a single `POST /api/agents`.
                        let (error, code) = match &e {
                            crate::error::KernelError::LibreFang(
                                librefang_types::error::LibreFangError::AgentAlreadyExists(_),
                            ) => (
                                t.t_args(
                                    "api-error-agent-clone-spawn-failed",
                                    &[("error", &e.to_string())],
                                ),
                                "agent_already_exists",
                            ),
                            // 500s are scrubbed like the single path
                            // (audit: rusqlite-errors-leak): a spawn failure
                            // rooted in the memory substrate would otherwise
                            // leak SQL detail. Full error already logged by the
                            // kernel.
                            _ => (t.t("api-error-internal"), "spawn_failed"),
                        };
                        results.push(BulkCreateResult {
                            index,
                            success: false,
                            agent_id: None,
                            name: None,
                            error: Some(error),
                            code: Some(code),
                        });
                    }
                }
            }
        }
    }

    let total = results.len();
    let succeeded = results.iter().filter(|r| r.success).count();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "total": total,
            "succeeded": succeeded,
            "failed": total - succeeded,
            "results": results,
        })),
    )
}

/// DELETE /api/agents/bulk — Delete multiple agents at once.
#[utoipa::path(
    delete,
    path = "/api/agents/bulk",
    tag = "agents",
    request_body(content = BulkAgentIdsRequest, description = "Array of agent IDs to delete"),
    responses(
        (status = 200, description = "Delete multiple agents at once", body = crate::types::JsonObject)
    )
)]
pub async fn bulk_delete_agents(
    State(state): State<Arc<AppState>>,
    lang: Option<axum::Extension<RequestLanguage>>,
    Json(req): Json<BulkAgentIdsRequest>,
) -> impl IntoResponse {
    let l = super::resolve_lang(lang.as_ref());
    let t = ErrorTranslator::new(l);
    if let Err(resp) = crate::validation::validate_bulk_size(req.agent_ids.len(), BULK_LIMIT) {
        return resp;
    }

    let mut results: Vec<BulkActionResult> = Vec::with_capacity(req.agent_ids.len());

    for id_str in &req.agent_ids {
        let agent_id: AgentId = match id_str.parse() {
            Ok(id) => id,
            Err(_) => {
                results.push(BulkActionResult {
                    agent_id: id_str.clone(),
                    success: false,
                    message: None,
                    error: Some(t.t("api-error-agent-invalid-id")),
                });
                continue;
            }
        };
        // #6695: a provisioned agent is refused per item rather than failing the batch —
        // one deployment-owned agent in a list must not take the operator's other deletes
        // down with it.
        if super::guard_provisioned_agent(&state, agent_id).is_some() {
            results.push(BulkActionResult {
                agent_id: id_str.clone(),
                success: false,
                message: None,
                error: Some(
                    "This agent is provisioned by the deployment; remove its declaration from the provisioning tree instead."
                        .to_string(),
                ),
            });
            continue;
        }
        // Same guard as the single-agent kill path: hand-spawned agents
        // must be removed by deactivating their owning hand, not directly.
        if let Some(entry) = state.kernel.agent_registry().get(agent_id) {
            if entry.is_hand {
                results.push(BulkActionResult {
                    agent_id: id_str.clone(),
                    success: false,
                    message: None,
                    error: Some(
                        "Cannot delete a hand-spawned agent directly; deactivate or uninstall the owning hand instead.".to_string(),
                    ),
                });
                continue;
            }
        }
        match state.kernel.kill_agent_typed(agent_id) {
            Ok(()) => {
                results.push(BulkActionResult {
                    agent_id: id_str.clone(),
                    success: true,
                    message: Some("Deleted".into()),
                    error: None,
                });
            }
            Err(e) => {
                results.push(BulkActionResult {
                    agent_id: id_str.clone(),
                    success: false,
                    message: None,
                    error: Some(scrub_500(&e, &t)),
                });
            }
        }
    }

    let total = results.len();
    let succeeded = results.iter().filter(|r| r.success).count();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "total": total,
            "succeeded": succeeded,
            "failed": total - succeeded,
            "results": results,
        })),
    )
}

/// POST /api/agents/bulk/start — Set multiple agents to Full mode.
#[utoipa::path(
    post,
    path = "/api/agents/bulk/start",
    tag = "agents",
    request_body(content = BulkAgentIdsRequest, description = "Array of agent IDs to start"),
    responses(
        (status = 200, description = "Start multiple agents (set to Full mode)", body = crate::types::JsonObject)
    )
)]
pub async fn bulk_start_agents(
    State(state): State<Arc<AppState>>,
    lang: Option<axum::Extension<RequestLanguage>>,
    Json(req): Json<BulkAgentIdsRequest>,
) -> impl IntoResponse {
    use librefang_types::agent::AgentMode;

    let l = super::resolve_lang(lang.as_ref());
    let t = ErrorTranslator::new(l);
    if let Err(resp) = crate::validation::validate_bulk_size(req.agent_ids.len(), BULK_LIMIT) {
        return resp;
    }

    let mut results: Vec<BulkActionResult> = Vec::with_capacity(req.agent_ids.len());

    for id_str in &req.agent_ids {
        let agent_id: AgentId = match id_str.parse() {
            Ok(id) => id,
            Err(_) => {
                results.push(BulkActionResult {
                    agent_id: id_str.clone(),
                    success: false,
                    message: None,
                    error: Some(t.t("api-error-agent-invalid-id")),
                });
                continue;
            }
        };
        match state
            .kernel
            .agent_registry()
            .set_mode(agent_id, AgentMode::Full)
        {
            Ok(()) => {
                results.push(BulkActionResult {
                    agent_id: id_str.clone(),
                    success: true,
                    message: Some("Agent set to Full mode".into()),
                    error: None,
                });
            }
            Err(_) => {
                results.push(BulkActionResult {
                    agent_id: id_str.clone(),
                    success: false,
                    message: None,
                    error: Some(t.t("api-error-agent-not-found")),
                });
            }
        }
    }

    let total = results.len();
    let succeeded = results.iter().filter(|r| r.success).count();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "total": total,
            "succeeded": succeeded,
            "failed": total - succeeded,
            "results": results,
        })),
    )
}

/// POST /api/agents/bulk/stop — Stop multiple agents' current runs.
#[utoipa::path(
    post,
    path = "/api/agents/bulk/stop",
    tag = "agents",
    request_body(content = BulkAgentIdsRequest, description = "Array of agent IDs to stop"),
    responses(
        (status = 200, description = "Stop multiple agents' current runs", body = crate::types::JsonObject)
    )
)]
pub async fn bulk_stop_agents(
    State(state): State<Arc<AppState>>,
    lang: Option<axum::Extension<RequestLanguage>>,
    Json(req): Json<BulkAgentIdsRequest>,
) -> impl IntoResponse {
    let l = super::resolve_lang(lang.as_ref());
    let t = ErrorTranslator::new(l);
    if let Err(resp) = crate::validation::validate_bulk_size(req.agent_ids.len(), BULK_LIMIT) {
        return resp;
    }

    let mut results: Vec<BulkActionResult> = Vec::with_capacity(req.agent_ids.len());

    for id_str in &req.agent_ids {
        let agent_id: AgentId = match id_str.parse() {
            Ok(id) => id,
            Err(_) => {
                results.push(BulkActionResult {
                    agent_id: id_str.clone(),
                    success: false,
                    message: None,
                    error: Some(t.t("api-error-agent-invalid-id")),
                });
                continue;
            }
        };
        match state.kernel.stop_agent_run(agent_id) {
            Ok(cancelled) => {
                let msg = if cancelled {
                    "Run cancelled"
                } else {
                    "No active run"
                };
                results.push(BulkActionResult {
                    agent_id: id_str.clone(),
                    success: true,
                    message: Some(msg.into()),
                    error: None,
                });
            }
            Err(e) => {
                results.push(BulkActionResult {
                    agent_id: id_str.clone(),
                    success: false,
                    message: None,
                    error: Some(scrub_500(&e, &t)),
                });
            }
        }
    }

    let total = results.len();
    let succeeded = results.iter().filter(|r| r.success).count();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "total": total,
            "succeeded": succeeded,
            "failed": total - succeeded,
            "results": results,
        })),
    )
}

/// GET /api/agents — List agents with optional filtering, pagination, and sorting.
///
/// Query parameters (all optional — omitting them returns all agents):
///   - `q`: free-text search across name and description (case-insensitive)
///   - `status`: filter by lifecycle state (e.g. "running", "suspended")
///   - `limit` / `offset`: pagination
///   - `sort`: field to sort by — "name", "created_at", "last_active", "state"
///   - `order`: "asc" (default) or "desc"
#[utoipa::path(
    get,
    path = "/api/agents",
    tag = "agents",
    params(
        ("q" = Option<String>, Query, description = "Free-text search on name/description"),
        ("status" = Option<String>, Query, description = "Filter by agent state"),
        ("limit" = Option<usize>, Query, description = "Max items to return"),
        ("offset" = Option<usize>, Query, description = "Items to skip"),
        ("sort" = Option<String>, Query, description = "Sort field: name, created_at, last_active, state"),
        ("order" = Option<String>, Query, description = "Sort order: asc or desc"),
        ("include_hands" = Option<bool>, Query, description = "Include Hand agents"),
        ("owner" = Option<String>, Query, description = "Filter by owner"),
    ),
    responses(
        (status = 200, description = "Paginated list of agents")
    )
)]
pub async fn list_agents(
    State(state): State<Arc<AppState>>,
    lang: Option<axum::Extension<RequestLanguage>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Query(mut params): Query<AgentListQuery>,
) -> impl IntoResponse {
    // Scope agents by authenticated user: non-admin/owner callers can only list agents they authored.
    // The override is unconditional for non-admins — an explicit `?owner=<someone-else>` from a plain User-role caller must not be trusted, or it defeats the scoping this same #6753 change enforces on every other agent-scoped route (`can_access_agent`).
    // Admin/Owner callers, and requests admitted only via the trusted no-auth compatibility mode (`api_user` is `None`), keep whatever `owner` filter they supplied, if any.
    if let Some(ref user) = api_user {
        use crate::middleware::UserRole;
        if user.0.role < UserRole::Admin {
            params.owner = Some(user.0.name.clone());
        }
    }
    // Bulk-fetch 24h sessions/cost so each row carries its own KPI without forcing the dashboard to re-aggregate from /api/sessions (which is pagination-clipped).
    // The query is synchronous SQLite work over the 24h window, so it runs on the blocking pool rather than stalling a runtime worker on every dashboard poll.
    // It is fetched before the catalog guard is taken so no guard is held across the `.await`.
    let substrate = std::sync::Arc::clone(state.kernel.memory_substrate());
    let bulk_stats =
        match tokio::task::spawn_blocking(move || substrate.agents_stats_24h_bulk()).await {
            Ok(Ok(stats)) => Some(stats),
            Ok(Err(error)) => {
                tracing::warn!(%error, "agent list: 24h stats query failed; rows omit KPI");
                None
            }
            Err(error) => {
                tracing::warn!(%error, "agent list: 24h stats task failed; rows omit KPI");
                None
            }
        };
    let catalog_guard = state.kernel.model_catalog_ref().load();
    let catalog: Option<&librefang_kernel::model_catalog::ModelCatalog> = Some(&catalog_guard);
    let dm = {
        let dm_override = state
            .kernel
            .default_model_override_ref()
            .read()
            .unwrap_or_else(|e| e.into_inner());
        effective_default_model(
            &state.kernel.config_ref().default_model,
            dm_override.as_ref(),
        )
    };

    // #3569: dashboard hot path. Switch to `list_arcs()` so we share Arc
    // pointers with the registry instead of deep-cloning every manifest
    // (12+ Vecs/HashMaps) on each refresh — at 50 agents and a 20-30s
    // dashboard poll that was the dominant allocator on this handler.
    let mut agents: Vec<std::sync::Arc<librefang_types::agent::AgentEntry>> =
        state.kernel.agent_registry().list_arcs();

    // -- Filtering --
    // Exclude hand agents by default; pass ?include_hands=true to include them.
    if !params.include_hands.unwrap_or(false) {
        agents.retain(|e| !e.is_hand);
    }

    if let Some(ref q) = params.q {
        let q_lower = q.to_lowercase();
        agents.retain(|e| {
            e.name.to_lowercase().contains(&q_lower)
                || e.manifest.description.to_lowercase().contains(&q_lower)
        });
    }

    if let Some(ref status) = params.status {
        let status_lower = status.to_lowercase();
        agents.retain(|e| format!("{:?}", e.state).to_lowercase() == status_lower);
    }

    // Filter by owner (matches manifest.author). For non-admin callers this
    // is injected automatically above so they only see their own agents.
    if let Some(ref owner) = params.owner {
        let owner_lower = owner.to_lowercase();
        agents.retain(|e| e.manifest.author.to_lowercase() == owner_lower);
    }

    let total = agents.len();

    // -- Sorting --
    const VALID_SORT_FIELDS: &[&str] = &["name", "created_at", "last_active", "state"];
    let sort_field = params.sort.as_deref().unwrap_or("name");
    if !VALID_SORT_FIELDS.contains(&sort_field) {
        let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
        let msg = t.t_args(
            "api-error-agent-invalid-sort",
            &[
                ("field", sort_field),
                ("valid", &format!("{:?}", VALID_SORT_FIELDS)),
            ],
        );
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": msg
            })),
        )
            .into_response();
    }
    let descending = params
        .order
        .as_deref()
        .map(|o| o.eq_ignore_ascii_case("desc"))
        .unwrap_or(false);

    agents.sort_by(|a, b| {
        let cmp = match sort_field {
            "created_at" => a.created_at.cmp(&b.created_at),
            "last_active" => a.last_active.cmp(&b.last_active),
            "state" => format!("{:?}", a.state).cmp(&format!("{:?}", b.state)),
            _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        };
        if descending {
            cmp.reverse()
        } else {
            cmp
        }
    });

    // -- Pagination --
    //
    // Audit: agent-list-limit-none-unbounded. Before, `limit = None`
    // meant "return every agent without truncation", and a
    // multi-thousand-agent deployment turned this endpoint into a
    // memory + JSON-serialization DoS sink. Now `None` defaults to
    // `DEFAULT_AGENT_LIST_LIMIT` and an explicit `Some(n)` still
    // clamps at `MAX_AGENT_LIST_LIMIT` (the historical ceiling). The
    // `total` field on the paginated response already lets callers
    // detect overflow and page.
    let offset = params.offset.unwrap_or(0);
    let limit = params
        .limit
        .unwrap_or(DEFAULT_AGENT_LIST_LIMIT)
        .min(MAX_AGENT_LIST_LIMIT);
    let agents: Vec<std::sync::Arc<librefang_types::agent::AgentEntry>> =
        agents.into_iter().skip(offset).take(limit).collect();

    // `e` is &Arc<AgentEntry>; `as_ref()` on Arc yields the &AgentEntry the
    // helper expects without forcing a manifest deep-clone (#3569).
    // Resolved per row rather than once for the page: the provisioning state is an `ArcSwap`
    // load behind a map lookup, and it is empty on every installation that has not opted in, so
    // the alternative — a second pre-pass building a name index — would cost more than it saves.
    let items: Vec<serde_json::Value> = agents
        .iter()
        .map(|e| {
            let provisioned = state
                .kernel
                .provisioned_resource(librefang_kernel::provisioning::ResourceKind::Agent, &e.name);
            enrich_agent_json(
                e.as_ref(),
                &dm,
                catalog,
                bulk_stats.as_ref(),
                provisioned.as_ref(),
            )
        })
        .collect();

    Json(PaginatedResponse {
        items,
        total,
        offset,
        // The server-applied cap is now always finite (see the
        // pagination block above) so the response envelope reports
        // it as `Some` instead of the historical `None`.
        limit: Some(limit),
    })
    .into_response()
}

/// Query parameters for `DELETE /api/agents/{id}` (refs #4614).
///
/// `confirm = true` is required by the canonical-UUID registry design — a
/// bare DELETE is rejected with `409 Conflict` so a typo, replayed
/// request, or dashboard click-bug can't silently destroy history. When
/// `confirm=true` the agent is killed AND its `name → canonical_uuid`
/// binding is purged from `agent_identities.toml` (i.e. the next spawn
/// under the same name lands on a fresh UUID; prior sessions / memories
/// are orphaned).
#[derive(Debug, Default, serde::Deserialize)]
pub struct DeleteAgentQuery {
    #[serde(default)]
    pub confirm: bool,
}

/// Warning text shown when a DELETE arrives without confirmation. Mirrors
/// the prompt copy in the issue body so CLI / API / dashboard surface the
/// same wording.
const DELETE_AGENT_WARNING: &str = "Deleting this agent will permanently remove its canonical UUID and all associated memories and sessions. This action cannot be undone. Re-issue with confirm=true to proceed.";

/// DELETE /api/agents/:id — Kill an agent (refs #4614).
///
/// Idempotent (RFC 9110 §9.2.2 / §9.3.5): deleting an agent that is already
/// gone returns `200 OK` with `{"status": "already-deleted"}` instead of
/// `404`. `404` is reserved for the malformed-UUID case alone, so retried
/// or replayed DELETEs by clients (network blips, dashboard double-clicks)
/// no longer surface a phantom error. Refs #3509.
///
/// Refs #4614 — canonical agent UUID registry. Explicit deletes via this
/// endpoint require `confirm=true` (as a query param or JSON body field).
/// Without it the request is rejected with `409 Conflict` and the
/// data-loss warning text. With confirmation, the kernel kills the agent
/// AND purges its canonical UUID binding so the next spawn under the
/// same name lands on a fresh UUID. Internal lifecycle resets (hot
/// reload, panic restart) call `kill_agent` directly and preserve the
/// binding — the destructive purge only happens when an operator
/// explicitly asks for it.
#[utoipa::path(
    delete,
    path = "/api/agents/{id}",
    tag = "agents",
    params(
        ("id" = String, Path, description = "Agent ID"),
        ("confirm" = Option<bool>, Query, description = "Required: confirms canonical UUID purge. Refs #4614.")
    ),
    responses(
        (status = 200, description = "Agent killed and canonical UUID purged"),
        (status = 400, description = "Malformed agent ID"),
        (status = 409, description = "Confirmation required, or agent is hand-owned"),
        (status = 423, description = "This agent is provisioned by the deployment; its manifest cannot be changed through the API", body = crate::types::JsonObject)
    )
)]
pub async fn kill_agent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<DeleteAgentQuery>,
    lang: Option<axum::Extension<RequestLanguage>>,
) -> impl IntoResponse {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return ApiErrorResponse::bad_request(t.t("api-error-agent-invalid-id"))
                .with_code("invalid_agent_id")
                .into_response();
        }
    };

    // #6695: a provisioned agent's lifecycle belongs to the deployment. Placed before the
    // idempotent-absent short-circuit below so the refusal is about ownership, not existence.
    if let Some(refusal) = super::guard_provisioned_agent(&state, agent_id) {
        return refusal.into_response();
    }

    // Idempotent-no-op short-circuit: a DELETE for an already-absent agent is
    // a no-op per RFC 9110 §9.2.2, so we don't gate it on `?confirm=true` —
    // there's nothing to confirm destroying. Hand-owned and confirmation
    // checks only apply when the agent actually exists.
    match state.kernel.agent_registry().get(agent_id) {
        Some(entry) if entry.is_hand => {
            return ApiErrorResponse::conflict(
                "Cannot delete a hand-spawned agent directly; deactivate or uninstall the owning hand instead.",
            )
            .with_code("hand_agent_delete_denied")
            .into_response();
        }
        Some(_) => {
            // Refs #4614: destructive delete of an existing agent requires
            // explicit confirmation via `?confirm=true`. Without it the
            // request is rejected with 409 Conflict + the data-loss warning
            // text so a typo / replay / click-bug can't silently destroy
            // history.
            if !q.confirm {
                return ApiErrorResponse::conflict(DELETE_AGENT_WARNING)
                    .with_code("delete_confirmation_required")
                    .into_response();
            }
        }
        None => {
            // Idempotent DELETE: the agent is already gone (replayed request,
            // double-click, race with another deleter). Treat as success per
            // RFC 9110 §9.2.2 — DELETE is idempotent.
            return crate::extensions::with_agent_id(
                agent_id,
                (
                    StatusCode::OK,
                    Json(serde_json::json!({"status": "already-deleted", "agent_id": id})),
                ),
            );
        }
    }

    // Confirmed delete: kill + purge canonical UUID binding (refs #4614).
    let body = match state.kernel.kill_agent_with_purge(agent_id, true) {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "killed",
                "agent_id": id,
                "identity_purged": true,
            })),
        )
            .into_response(),
        Err(e) => {
            // The agent existed when we checked above but vanished mid-flight
            // (concurrent delete). Still treat as idempotent success — the
            // caller's intent ("agent {id} should be gone") is satisfied.
            if matches!(
                e,
                crate::error::KernelError::LibreFang(
                    librefang_types::error::LibreFangError::AgentNotFound(_)
                )
            ) {
                tracing::debug!(
                    "kill_agent: agent {id} vanished mid-flight; treating as already-deleted"
                );
                return crate::extensions::with_agent_id(
                    agent_id,
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({"status": "already-deleted", "agent_id": id})),
                    ),
                );
            }
            tracing::warn!("kill_agent failed for {id}: {e}");
            ApiErrorResponse::internal_scrub(e)
                .with_code("agent_kill_failed")
                .into_response()
        }
    };
    // #3511: tag response so request_logging middleware can emit
    // `agent_id` as a structured field on the access-log line.
    crate::extensions::with_agent_id(agent_id, body)
}

/// PUT /api/agents/:id/suspend — Suspend an agent (stops cron, keeps in registry).
#[utoipa::path(put, path = "/api/agents/{id}/suspend", tag = "agents", params(("id" = String, Path, description = "Agent ID")), responses((status = 200, description = "Agent suspended")))]
pub async fn suspend_agent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return ApiErrorResponse::bad_request("Invalid agent ID")
                .with_code("invalid_agent_id")
                .into_response();
        }
    };
    let body = match state.kernel.suspend_agent(agent_id) {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "suspended", "agent_id": id})),
        )
            .into_response(),
        Err(e) => ApiErrorResponse::not_found(e.to_string())
            .with_code("agent_not_found")
            .into_response(),
    };
    crate::extensions::with_agent_id(agent_id, body)
}

/// PUT /api/agents/:id/resume — Resume a suspended agent.
#[utoipa::path(put, path = "/api/agents/{id}/resume", tag = "agents", params(("id" = String, Path, description = "Agent ID")), responses((status = 200, description = "Agent resumed")))]
pub async fn resume_agent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return ApiErrorResponse::bad_request("Invalid agent ID")
                .with_code("invalid_agent_id")
                .into_response();
        }
    };
    let body = match state.kernel.resume_agent(agent_id) {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "running", "agent_id": id})),
        )
            .into_response(),
        Err(e) => ApiErrorResponse::not_found(e.to_string())
            .with_code("agent_not_found")
            .into_response(),
    };
    crate::extensions::with_agent_id(agent_id, body)
}

/// PUT /api/agents/:id/mode — Change an agent's operational mode.
#[utoipa::path(
    put,
    path = "/api/agents/{id}/mode",
    tag = "agents",
    params(("id" = String, Path, description = "Agent ID")),
    request_body(content = SetModeRequest, description = "New agent mode"),
    responses(
        (status = 200, description = "Change an agent's operational mode", body = crate::types::JsonObject)
    )
)]
pub async fn set_agent_mode(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
    Json(body): Json<SetModeRequest>,
) -> impl IntoResponse {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return ApiErrorResponse::bad_request(t.t("api-error-agent-invalid-id"))
                .with_code("invalid_agent_id")
                .into_response();
        }
    };

    let body = match state.kernel.agent_registry().set_mode(agent_id, body.mode) {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "updated",
                "agent_id": id,
                "mode": body.mode,
            })),
        )
            .into_response(),
        Err(_) => ApiErrorResponse::not_found(t.t("api-error-agent-not-found"))
            .with_code("agent_not_found")
            .into_response(),
    };
    crate::extensions::with_agent_id(agent_id, body)
}

// ---------------------------------------------------------------------------
// Single agent detail + SSE streaming
// ---------------------------------------------------------------------------
/// GET /api/agents/:id — Get a single agent's detailed info.
#[utoipa::path(
    get,
    path = "/api/agents/{id}",
    tag = "agents",
    params(("id" = String, Path, description = "Agent ID")),
    responses(
        (status = 200, description = "Agent details", body = crate::types::JsonObject),
        (status = 404, description = "Agent not found")
    )
)]
pub async fn get_agent(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
) -> impl IntoResponse {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return ApiErrorResponse::bad_request(t.t("api-error-agent-invalid-id"))
                .with_code("invalid_agent_id")
                .into_response();
        }
    };

    let entry = match state.kernel.agent_registry().get(agent_id) {
        Some(e) => e,
        None => {
            return ApiErrorResponse::not_found(t.t("api-error-agent-not-found"))
                .with_code("agent_not_found")
                .into_response();
        }
    };
    if !super::super::can_access_agent(&state, agent_id, api_user.as_ref()) {
        return ApiErrorResponse::not_found(t.t("api-error-agent-not-found"))
            .with_code("agent_not_found")
            .into_response();
    }

    // `ErrorTranslator` holds a `!Send` FluentBundle, so it must not be alive across the await below (#7713 added the first await to this handler).
    drop(t);
    let pending = state
        .kernel
        .pending_skill_and_mcp_declarations(agent_id)
        .await;

    let dm = {
        let dm_override = state
            .kernel
            .default_model_override_ref()
            .read()
            .unwrap_or_else(|e| e.into_inner());
        effective_default_model(
            &state.kernel.config_ref().default_model,
            dm_override.as_ref(),
        )
    };
    let resolved_provider =
        if entry.manifest.model.provider.is_empty() || entry.manifest.model.provider == "default" {
            dm.provider.as_str()
        } else {
            entry.manifest.model.provider.as_str()
        };
    let resolved_model =
        if entry.manifest.model.model.is_empty() || entry.manifest.model.model == "default" {
            dm.model.as_str()
        } else {
            entry.manifest.model.model.as_str()
        };

    // Static footprint every request to this agent carries before the first user message: system prompt plus the tool definitions that actually travel in the request.
    // With lazy tool loading on (the default) and more than `LAZY_TOOLS_THRESHOLD` granted tools, that is the always-native subset the loop resolves, not the full granted catalog (#8801); counting the catalog overstated the per-request cost several-fold.
    // The eager figure is still reported as `injected_footprint_tokens_eager`, since it is what the request would carry with `lazy_tools = false`.
    // Same heuristic the compactor uses to decide when to fold history, so neither number can drift from that one.
    let tools = state.kernel.available_tools(agent_id);
    let lazy_tools = librefang_kernel::agent_loop::manifest_lazy_tools(&entry.manifest);
    let request_tools =
        librefang_kernel::agent_loop::baseline_request_tools(tools.as_slice(), lazy_tools);
    let injected_footprint_tokens = librefang_kernel::compactor::estimate_token_count(
        &[],
        Some(&entry.manifest.model.system_prompt),
        Some(request_tools.as_slice()),
    );
    let injected_footprint_tokens_eager = librefang_kernel::compactor::estimate_token_count(
        &[],
        Some(&entry.manifest.model.system_prompt),
        Some(tools.as_slice()),
    );

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "id": entry.id.to_string(),
            "name": entry.name,
            "is_hand": entry.is_hand,
            "state": format!("{:?}", entry.state),
            "mode": entry.mode,
            "profile": entry.manifest.profile,
            "created_at": entry.created_at.to_rfc3339(),
            "last_active": entry.last_active.to_rfc3339(),
            "session_id": entry.session_id.0.to_string(),
            "model": {
                "provider": resolved_provider,
                "model": resolved_model,
                // `null` means "inherit" — the agent has no opinion and the
                // per-model override (or the system default) supplies the
                // value. Surfaces render that as the inherit state rather than
                // as a number the agent chose.
                "max_tokens": entry.manifest.model.max_tokens,
                "temperature": entry.manifest.model.temperature,
                "top_p": entry.manifest.model.top_p,
                "frequency_penalty": entry.manifest.model.frequency_penalty,
                "presence_penalty": entry.manifest.model.presence_penalty,
                "top_k": entry.manifest.model.top_k,
                "min_p": entry.manifest.model.min_p,
                "repeat_penalty": entry.manifest.model.repeat_penalty,
                "context_window": entry.manifest.model.context_window,
                "max_output_tokens": entry.manifest.model.max_output_tokens,
            },
            "capabilities": {
                "tools": entry.manifest.capabilities.tools,
                "network": entry.manifest.capabilities.network,
            },
            "system_prompt": entry.manifest.model.system_prompt,
            "description": entry.manifest.description,
            "source_template": entry.manifest.source_template,
            "tags": entry.manifest.tags,
            // Whether the deployment declares this agent, and where. `null` when it is the operator's own.
            //
            // This payload is hand-built rather than going through `enrich_agent_json`, so the field has to be spelled here as well — and the detail drawer is where it matters most, since that is the surface offering the identity and avatar controls the guard refuses (#8354).
            "provisioned": state
                .kernel
                .provisioned_resource(
                    librefang_kernel::provisioning::ResourceKind::Agent,
                    &entry.name,
                )
                .map(|p| serde_json::json!({ "source": p.source })),
            "identity": {
                "emoji": entry.identity.emoji,
                "avatar_url": entry.identity.avatar_url,
                "color": entry.identity.color,
            },
            "skills": entry.manifest.skills,
            "skills_mode": skill_assignment_mode(&entry.manifest),
            // Declared-but-unusable halves of the two allowlists (#7713). Always present, `[]` when everything resolves.
            // A skill is pending until it is installed and the registry reloaded; an MCP server until a connection is live, so a configured-and-unreachable server stays listed here.
            "pending_skills": pending.skills,
            "pending_mcp_servers": pending.mcp_servers,
            "schedule": format_schedule_mode(&entry.manifest.schedule),
            "skills_disabled": entry.manifest.skills_disabled,
            "tools_disabled": entry.manifest.tools_disabled,
            "mcp_servers": entry.manifest.mcp_servers,
            "mcp_servers_mode": mcp_servers_mode(&entry.manifest.mcp_servers),
            // The kernel gates MCP on `!mcp_disabled && !mcp_servers.is_empty()` (`available_tools`, Step 3), so a consumer deciding whether a server is reachable needs both halves.
            // Without this the dashboard showed `mcp_servers = ["*"]` on an `mcp_disabled` agent as a live grant (#6565).
            "mcp_disabled": entry.manifest.mcp_disabled,
            "fallback_models": entry.manifest.fallback_models,
            // `"stable_mode"` when the kernel mode stops both routers (profile and tier) from choosing this agent's model, so the manifest's `pinned_model` (else `model` above) is what runs; `null` when routing is live (#8446).
            "routing_inert_reason": super::model_routing_inert_reason(&state),
            "auto_evolve": entry.manifest.auto_evolve,
            "web_search_augmentation": entry.manifest.web_search_augmentation,
            "injected_footprint_tokens": injected_footprint_tokens,
            "injected_footprint_tokens_eager": injected_footprint_tokens_eager,
            "lazy_tools": lazy_tools,
            "tools_granted": tools.len(),
            "tools_in_request": request_tools.len(),
        })),
    )
        .into_response()
}

/// POST /api/agents/{id}/stop — Cancel an agent's current LLM run.
#[utoipa::path(
    post,
    path = "/api/agents/{id}/stop",
    tag = "agents",
    params(("id" = String, Path, description = "Agent ID")),
    responses(
        (status = 200, description = "Cancel an agent's current LLM run", body = crate::types::JsonObject)
    )
)]
pub async fn stop_agent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
) -> impl IntoResponse {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": t.t("api-error-agent-invalid-id")})),
            )
        }
    };
    match state.kernel.stop_agent_run(agent_id) {
        Ok(true) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "ok", "message": "Run cancelled"})),
        ),
        Ok(false) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "ok", "message": "No active run"})),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": scrub_500(&e, &t)})),
        ),
    }
}

/// GET /api/agents/{id}/runtime — Snapshot of in-flight loops for the agent.
///
/// Returns one entry per `(agent, session)` pair that's currently executing.
/// Empty array when the agent is idle.
#[utoipa::path(
    get,
    path = "/api/agents/{id}/runtime",
    tag = "agents",
    params(("id" = String, Path, description = "Agent ID")),
    responses(
        (status = 200, description = "List of in-flight sessions for the agent", body = crate::types::JsonArray)
    )
)]
pub async fn list_agent_runtime(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
) -> impl IntoResponse {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": t.t("api-error-agent-invalid-id")})),
            )
        }
    };
    if !super::super::can_access_agent(&state, agent_id, api_user.as_ref()) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": t.t("api-error-agent-not-found")})),
        );
    }
    let snapshots = state.kernel.list_running_sessions(agent_id);
    (StatusCode::OK, Json(serde_json::json!(snapshots)))
}

// ---------------------------------------------------------------------------
// Agent update endpoint
// ---------------------------------------------------------------------------
//
// The legacy `PUT /api/agents/{id}/update` endpoint was removed in #3748 —
// callers should send `{"manifest_toml": "..."}` to `PATCH /api/agents/{id}`
// instead, which now also handles full-manifest replacement.
//
// That replacement is whole-file and carries no version or ETag
// precondition: a caller doing read-modify-write over `GET
// /api/agents/{id}/manifest` + this PATCH (the TUI shared-folders editor,
// #7835) can overwrite a manifest written between its read and write with a
// stale base. Surfaces adopting the pattern inherit that limitation until
// the endpoint grows a manifest generation counter (also the natural hook
// for #8047's manifest history work).
#[utoipa::path(
    patch,
    path = "/api/agents/{id}",
    tag = "agents",
    params(("id" = String, Path, description = "Agent ID")),
    request_body(content = crate::types::JsonObject, description = "Partial agent fields to update. `expected_version` (optional) is the `ETag` from `GET /api/agents/{id}/manifest`; a mismatch answers 409 (#8424)."),
    responses(
        (status = 200, description = "Partially update an agent (name, description, model, system prompt)", body = crate::types::JsonObject),
        (status = 409, description = "The manifest changed after this editor read it; reload before saving (#8424)", body = crate::types::JsonObject),
        (status = 423, description = "This agent is provisioned by the deployment; its manifest cannot be changed through the API", body = crate::types::JsonObject)
    )
)]
pub async fn patch_agent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": t.t("api-error-agent-invalid-id")})),
            );
        }
    };

    // #6695: refuse to change the manifest of an agent the deployment provisioned.
    if let Some(refusal) = super::guard_provisioned_agent(&state, agent_id) {
        return refusal;
    }

    if state.kernel.agent_registry().get(agent_id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": t.t("api-error-agent-not-found")})),
        );
    }

    // #8424: the manifest editor echoes the ETag its seed read carried in
    // `expected_version`; a mismatch means another writer saved after that
    // read, and applying this PATCH would silently undo their change.
    //
    // Known limit: this is a read-then-write pair, not a compare-and-swap — a
    // writer that slips in between the registry read here and the kernel's
    // lock acquisition below still wins. Every writer is an in-process
    // handler and the window is a few instructions wide, so the practical
    // exposure is tiny; closing it fully would mean moving the version compare
    // into the kernel next to the manifest replacement. Recorded here instead
    // of passing the check off as atomic.
    if let Some(conflict) = check_expected_manifest_version(
        &state,
        agent_id,
        body.get("expected_version").and_then(|v| v.as_str()),
        &t,
    ) {
        return conflict;
    }

    let mcp_only_patch = patch_agent_only_updates_mcp_servers(&body);

    // Full-manifest replacement path (folded in from the now-removed
    // PUT /agents/{id}/update endpoint, #3748). When the caller supplies
    // `manifest_toml`, parse it and run the kernel's `update_manifest`
    // routine that preserves workspace/name/tags, re-grants capabilities,
    // refreshes scheduler quotas, persists to SQLite, and writes
    // agent.toml. Per-agent concurrency caps and session_mode caches
    // still require kill+respawn.
    if let Some(manifest_toml) = body.get("manifest_toml").and_then(|v| v.as_str()) {
        let manifest: AgentManifest = match toml::from_str(manifest_toml) {
            Ok(m) => m,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(
                        serde_json::json!({"error": t.t_args("api-error-agent-invalid-manifest", &[("error", &e.to_string())])}),
                    ),
                );
            }
        };
        // Localize the scrubbed internal-error message before dropping the
        // translator (`ErrorTranslator` is `!Send`, so it must not survive
        // across the `update_manifest` call site). The detailed cause still
        // reaches tracing::error! below; only the generic, localized text
        // is surfaced to the client.
        let internal_error_msg = t.t("api-error-internal");
        drop(t);
        return match state.kernel.update_manifest(agent_id, manifest, "api") {
            Ok(()) => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "ok",
                    "agent_id": id,
                    "note": "Manifest persisted; capabilities and scheduler quotas refreshed in place. Per-agent concurrency caps and session-mode changes take effect after the agent is killed and respawned.",
                })),
            ),
            // Memory/kernel error scrubbed before response (audit:
            // rusqlite-errors-leak). The full chain (column names,
            // constraint identifiers, lock state) still reaches
            // tracing::error! for ops; the response body is the
            // generic, localized "Internal server error" so the client
            // sees no schema details. Surrounding match arm shape is
            // `(StatusCode, Json<Value>)` so we hand-construct the
            // scrubbed pair here rather than detour through
            // `ApiErrorResponse::into_response()`.
            Err(e) => {
                tracing::error!(error = %e, "agent manifest update failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": internal_error_msg})),
                )
            }
        };
    }

    // Parse the fields that can refuse the request on shape alone (`mcp_servers`, `schedule`) before the first mutation.
    // Parsed after the name / description / model / prompt writes, a 400 here left those already applied in memory, answered as an error and reverted at the next restart.
    let mcp_servers_patch = match patch_agent_mcp_servers(&body) {
        Ok(servers) => servers,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": error})),
            );
        }
    };
    let schedule_patch = match body.get("schedule") {
        Some(schedule_val) => {
            match serde_json::from_value::<librefang_types::agent::ScheduleMode>(
                schedule_val.clone(),
            ) {
                Ok(schedule) => Some(schedule),
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(
                            serde_json::json!({"error": t.t_args("api-error-generic", &[("error", &e.to_string())])}),
                        ),
                    );
                }
            }
        }
        None => None,
    };

    // Apply partial updates using dedicated registry methods
    if let Some(name) = body.get("name").and_then(|v| v.as_str()) {
        // `rename_agent`, not the bare registry rename, so IDENTITY.md's front matter follows the new name (#8469).
        if let Err(e) = state.kernel.rename_agent(agent_id, name.to_string()) {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    serde_json::json!({"error": t.t_args("api-error-generic", &[("error", &e.to_string())])}),
                ),
            );
        }
    }
    if let Some(desc) = body.get("description").and_then(|v| v.as_str()) {
        if let Err(e) = state
            .kernel
            .agent_registry()
            .update_description(agent_id, desc.to_string())
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    serde_json::json!({"error": t.t_args("api-error-generic", &[("error", &e.to_string())])}),
                ),
            );
        }
    }
    if let Some(model) = body.get("model").and_then(|v| v.as_str()) {
        let explicit_provider = body.get("provider").and_then(|v| v.as_str());
        if let Err(e) = state
            .kernel
            .set_agent_model(agent_id, model, explicit_provider)
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    serde_json::json!({"error": t.t_args("api-error-generic", &[("error", &e.to_string())])}),
                ),
            );
        }
    }
    if let Some(system_prompt) = body.get("system_prompt").and_then(|v| v.as_str()) {
        if let Err(e) = state
            .kernel
            .agent_registry()
            .update_system_prompt(agent_id, system_prompt.to_string())
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    serde_json::json!({"error": t.t_args("api-error-generic", &[("error", &e.to_string())])}),
                ),
            );
        }
    }
    if let Some(mcp_servers) = mcp_servers_patch {
        if let Err(e) = state.kernel.set_agent_mcp_servers(agent_id, mcp_servers) {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    serde_json::json!({"error": t.t_args("api-error-generic", &[("error", &e.to_string())])}),
                ),
            );
        }
    }

    // Track whether `set_agent_schedule` already persisted (SQLite + disk).
    // Branches above only mutate the in-memory registry, so the generic
    // persist block at the end of this handler is required for them. The
    // schedule branch, however, routes through `set_agent_schedule` which
    // saves to SQLite and writes `agent.toml` internally — picking up any
    // earlier partial updates already applied to the registry entry. Calling
    // `save_agent` + `persist_manifest_to_disk` again here would be a
    // redundant double-write on every schedule PATCH.
    let mut schedule_persisted = false;
    if let Some(schedule) = schedule_patch {
        // Go through `set_agent_schedule` (not `agent_registry().update_schedule`) so the background loop is stopped / restarted to match — otherwise a Reactive→Continuous (or Continuous→Reactive) toggle from the dashboard would return 200 but the runtime would keep running the previous schedule until the daemon restarts (#4984).
        if let Err(e) = state.kernel.clone().set_agent_schedule(agent_id, schedule) {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    serde_json::json!({"error": t.t_args("api-error-generic", &[("error", &e.to_string())])}),
                ),
            );
        }
        schedule_persisted = true;
    }

    if let Some(auto_evolve) = body.get("auto_evolve").and_then(|v| v.as_bool()) {
        let _ = state
            .kernel
            .agent_registry()
            .update_auto_evolve(agent_id, auto_evolve);
    }

    // Persist updated entry to SQLite (skipped when the schedule branch
    // already handled it — see `schedule_persisted` above).
    if let Some(entry) = state.kernel.agent_registry().get(agent_id) {
        if !schedule_persisted {
            if let Err(e) = state.kernel.memory_substrate().save_agent(&entry) {
                tracing::warn!("Failed to persist agent state: {e}");
            }

            // Write updated manifest to agent.toml on disk so disk doesn't override
            // dashboard changes on next boot (#996, #1018).
            if !mcp_only_patch {
                state.kernel.persist_manifest_to_disk(agent_id, "api");
            }
        }

        (
            StatusCode::OK,
            Json(
                serde_json::json!({"status": "ok", "agent_id": entry.id.to_string(), "name": entry.name}),
            ),
        )
    } else {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": t.t("api-error-agent-vanished")})),
        )
    }
}

/// POST /api/agents/{id}/reload — Re-read the agent's agent.toml from disk.
///
/// Picks up manual edits to fields like `skills`, `mcp_servers`, `tools`,
/// or `system_prompt` without restarting the daemon. Runtime-only fields
/// (workspace path, tags) are preserved.
#[utoipa::path(
    post,
    path = "/api/agents/{id}/reload",
    tag = "agents",
    params(("id" = String, Path, description = "Agent ID")),
    responses(
        (status = 200, description = "Agent manifest reloaded from agent.toml", body = crate::types::JsonObject)
    )
)]
pub async fn reload_agent_manifest(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
) -> impl IntoResponse {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": t.t("api-error-agent-invalid-id")})),
            );
        }
    };
    match state.kernel.reload_agent_from_disk(agent_id) {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "reloaded", "agent_id": id})),
        ),
        // Mirror clone/push error mapping for consistency: AgentNotFound → 404
        // (an unknown id is a missing resource, not a malformed request), and
        // on-disk config faults (missing/unreadable/invalid agent.toml) → 500
        // (the request is well-formed; the server-side state is the problem).
        Err(e) => {
            let status = kernel_err_to_status(&e);
            (
                status,
                Json(serde_json::json!({"error": kernel_err_body(status, &e, &t)})),
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Save agent as agent type
// ---------------------------------------------------------------------------

/// Request body for saving a live agent as an agent type.
#[derive(serde::Deserialize, utoipa::ToSchema)]
pub struct SaveAsAgentTypeRequest {
    /// Name for the saved agent type, `[A-Za-z0-9_-]{1,64}`.
    pub template_name: String,
}

/// POST /api/agents/{id}/save-as-agent-type — snapshot a live agent's manifest
/// into a reusable agent-type template file.
///
/// Not gated by [`super::guard_provisioned_agent`]: that guard refuses writes
/// that would change the *definition* of a provisioned agent, and this
/// handler never touches the source agent's own manifest — it only reads it
/// and writes a new, separate `agent-types/<name>.toml`. The closest sibling,
/// [`super::clone_agent`], follows the same "read source, write something
/// new" shape and carries no such guard either.
///
/// Not exposed to the `User` role: `save-as-agent-type` is absent from the
/// `User`-tier POST allowlist in `middleware::user_role_allows_request`, so
/// only Admin+ callers reach this handler at all — unlike `/clone`, which
/// deliberately carves out `User` access and therefore needs its own
/// `can_access_agent` ownership check to stop a non-owner from cloning an
/// arbitrary agent by id. An Admin+ caller already has access to every
/// agent's manifest through other routes, so no equivalent check is needed
/// here; widening this endpoint to `User` later would need that check added
/// alongside it.
#[utoipa::path(
    post,
    path = "/api/agents/{id}/save-as-agent-type",
    tag = "agents",
    params(("id" = String, Path, description = "Agent ID")),
    request_body(content = SaveAsAgentTypeRequest, description = "Name to save the agent type under"),
    responses(
        (status = 201, description = "Agent type created from live agent"),
        (status = 400, description = "Malformed agent id, or a template_name outside [A-Za-z0-9_-]{1,64}"),
        (status = 404, description = "Agent not found"),
        (status = 409, description = "The source agent is a hand-spawned agent, the template name is already taken, or it belongs to a different live agent"),
        (status = 422, description = "JSON body present but missing the required 'template_name' field"),
        (status = 500, description = "The agent type could not be rendered or written")
    )
)]
pub async fn save_agent_as_agent_type(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
    Json(req): Json<SaveAsAgentTypeRequest>,
) -> impl IntoResponse {
    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return ApiErrorResponse::bad_request(t.t("api-error-agent-invalid-id"))
                .with_code("invalid_agent_id")
                .into_response();
        }
    };

    let entry = match state.kernel.agent_registry().get(agent_id) {
        Some(e) => e,
        None => {
            return ApiErrorResponse::not_found(t.t("api-error-agent-not-found"))
                .with_code("agent_not_found")
                .into_response();
        }
    };

    // A hand-spawned agent is refused for the same reason the delete paths
    // refuse one (`hand_agent_delete_denied`, `DELETE /api/agents/{id}` and
    // the bulk delete): the hand lifecycle owns the agent's definition, so
    // the operator makes the hand's copy reusable, not the live instance's.
    // It also keeps state that must not be frozen into a reusable type: the
    // live manifest carries `is_hand = true` (hand activation,
    // `kernel/hands_lifecycle.rs`), which is persisted into
    // `agent-types/<name>.toml` and reloaded as `entry.is_hand` on restart —
    // boot then skips the row and the orphaned-hand GC deletes agents spawned
    // from the type along with their sessions. The hand's injected
    // capabilities/skills merge would travel with it too.
    if entry.is_hand {
        return ApiErrorResponse::conflict(
            "Cannot save a hand-spawned agent as an agent type; deactivate or uninstall the owning hand instead.",
        )
        .with_code("hand_agent_save_denied")
        .into_response();
    }

    let template_name = req.template_name.trim().to_string();

    let mut manifest = entry.manifest.clone();
    manifest.name = template_name.clone();
    // Cleared for the same reason `clone_agent` clears it on the destination
    // side: a template spawned from later must get a fresh workspace, not
    // point new agents at the SOURCE agent's own workspace directory.
    manifest.workspace = None;
    // `enabled` is instance-local state like `workspace` above: it gates
    // whether an agent is spawned on startup, not how one is configured. A
    // paused source must not save a paused type — every agent spawned from it
    // would be skipped at boot with nothing in the TOML to explain why.
    // `manifest_privacy.rs` classifies `enabled` as `LocalState` for the same
    // reason it classifies `is_hand` that way.
    manifest.enabled = true;
    // `is_hand` needs the same reset, and the guard above cannot deliver it:
    // that guard reads `entry.is_hand`, but the flag can ride in on the
    // manifest itself — a directly supplied `manifest_toml`, or an
    // `agent.toml` edited by hand and reloaded at startup, where the flag is
    // not recomputed from the tags. The saved type would then inherit
    // `is_hand = true` and its agents would be skipped at boot and reclaimed
    // by the orphaned-hand GC, the same failure mode the guard's comment
    // describes. `manifest_privacy::sanitize_for_publication` resets this
    // field (and `enabled`) for the same reason.
    manifest.is_hand = false;
    // Kernel-owned tags must not travel into the saved type. `spawn` recomputes
    // `is_hand` from `manifest.tags`, and the approval gate auto-approves every
    // tool call for a hand — so a copied `hand:*` tag would silently turn every
    // agent spawned from this type into a hand with no approval gate, and hide
    // it from `GET /api/agents` as well. They are not the operator's to manage
    // anyway (`merge_agent_tags` keeps them out of operator reach).
    manifest
        .tags
        .retain(|tag| !librefang_types::agent::is_system_tag(tag));
    // Kernel-owned metadata must not travel either. `hand_allowed_env` is the
    // env-passthrough allowlist the hand lifecycle writes on its live agent
    // (`manifest_helpers::set_hand_allowed_env`, `AgentRegistry::update_hand_rendered_prompt`).
    // The runtime reads it for EVERY agent (`agent_loop/mod.rs`,
    // `agent_loop/run_streaming.rs`), and only the hand lifecycle ever clears
    // it — nothing does for an agent spawned from a type. Leaving it in the
    // snapshot would hand a plain agent's shell and subprocess tools the
    // source hand's frozen passthrough allowlist.
    manifest.metadata.remove("hand_allowed_env");
    // Provenance for `agent_purge`: a snapshot deliberately shares its source's
    // name, so the purge reads this to leave the operator's reusable copy alone
    // instead of deleting `agent-types/<name>.toml` as if it were a trace of the
    // agent.
    manifest.metadata.insert(
        agent_type_store::SAVED_FROM_AGENT_METADATA_KEY.to_string(),
        serde_json::Value::String(entry.manifest.name.clone()),
    );

    let home = &state.kernel.config_ref().home_dir;
    // The source agent's own name is the one this save is allowed to collide
    // with; every other live agent's name would shadow it in the catalog.
    // Through the same versioned funnel every other agent-type write in this
    // crate uses (#8574 follow-up): `snapshot_of` carries the source agent's
    // name, and the helper records the `"create"` history baseline this call
    // used to record by hand — so the stamp cannot drift from the write.
    match crate::routes::agent_templates::create_agent_type_from_manifest_versioned(
        &state,
        home,
        &template_name,
        &manifest,
        Some(&entry.manifest.name),
        crate::routes::agent_templates::AgentTypeWrite::Create,
    ) {
        Ok(_rendered) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "name": template_name,
                "description": manifest.description,
            })),
        )
            .into_response(),
        // Same mapping (and same codes) as the sibling
        // `post_agent_template_toml` in `routes/agent_templates.rs`, so a
        // client can tell the two 409s apart instead of seeing one bare
        // `{"error": ...}` shape for every failure.
        Err(librefang_types::agent_type_store::CreateAgentTypeError::InvalidName) => {
            ApiErrorResponse::bad_request(t.t("api-error-template-invalid-name"))
                .with_code("template_invalid_name")
                .into_response()
        }
        Err(librefang_types::agent_type_store::CreateAgentTypeError::NameTaken) => {
            ApiErrorResponse::conflict(
                t.t_args("api-error-agent-type-exists", &[("name", &template_name)]),
            )
            .with_code("template_exists")
            .into_response()
        }
        Err(librefang_types::agent_type_store::CreateAgentTypeError::ShadowsLiveAgent) => {
            ApiErrorResponse::conflict(t.t_args(
                "api-error-agent-type-name-taken",
                &[("name", &template_name)],
            ))
            .with_code("template_name_taken")
            .into_response()
        }
        Err(librefang_types::agent_type_store::CreateAgentTypeError::Io(e)) => {
            tracing::error!("failed to save agent as agent type: {e}");
            ApiErrorResponse::internal_scrub(e).into_response()
        }
    }
}

/// GET /api/agents/{id}/manifest — Get the agent's full manifest as raw TOML.
///
/// Powers the dashboard's full manifest editor (#7742): the Configure
/// drawer's quick-edit widgets only cover a handful of fields, so this
/// endpoint hands back every field `AgentManifest` carries for
/// `AgentManifestForm` to parse and pre-fill, with `PATCH /api/agents/{id}`
/// (`manifest_toml`) as the matching write path. Renders the live
/// in-memory manifest the same way `persist_manifest_to_disk` writes
/// `agent.toml`, rather than re-reading the on-disk file, so the response
/// always reflects the latest state even if a prior partial PATCH hasn't
/// flushed to disk yet.
#[utoipa::path(
    get,
    path = "/api/agents/{id}/manifest",
    tag = "agents",
    params(("id" = String, Path, description = "Agent ID")),
    responses(
        (status = 200, description = "Agent manifest as raw TOML", content_type = "application/toml"),
        (status = 400, description = "Invalid agent ID"),
        (status = 404, description = "Agent not found")
    )
)]
pub async fn get_agent_manifest_toml(
    State(state): State<Arc<AppState>>,
    api_user: Option<axum::Extension<crate::middleware::AuthenticatedApiUser>>,
    Path(id): Path<String>,
    lang: Option<axum::Extension<RequestLanguage>>,
) -> impl IntoResponse {
    use axum::body::Body;

    let t = ErrorTranslator::new(super::resolve_lang(lang.as_ref()));
    let agent_id: AgentId = match id.parse() {
        Ok(id) => id,
        Err(_) => {
            return ApiErrorResponse::bad_request(t.t("api-error-agent-invalid-id"))
                .with_code("invalid_agent_id")
                .into_response();
        }
    };
    let entry = match state.kernel.agent_registry().get(agent_id) {
        Some(e) => e,
        None => {
            return ApiErrorResponse::not_found(t.t("api-error-agent-not-found"))
                .with_code("agent_not_found")
                .into_response();
        }
    };
    if !super::super::can_access_agent(&state, agent_id, api_user.as_ref()) {
        return ApiErrorResponse::not_found(t.t("api-error-agent-not-found"))
            .with_code("agent_not_found")
            .into_response();
    }
    // Localize before dropping the translator (`ErrorTranslator` is
    // `!Send`) — the toml::to_string_pretty call below doesn't await, but
    // matching the established pattern (see `patch_agent`) keeps this file
    // consistent and future-proof against a refactor that adds one.
    let internal_error_msg = t.t("api-error-internal");
    drop(t);
    match toml::to_string_pretty(&entry.manifest) {
        Ok(text) => {
            // #8424: the ETag is the optimistic-concurrency token the editor
            // echoes back as `expected_version` when it saves, so a save built
            // on a stale read is refused instead of silently overwriting the
            // intervening write. Quoted per RFC 9110.
            let version = manifest_version(&entry.manifest);
            let etag = format!("\"{version}\"");
            (
                StatusCode::OK,
                [
                    (axum::http::header::CONTENT_TYPE, "application/toml"),
                    (axum::http::header::ETAG, etag.as_str()),
                ],
                Body::from(text),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to serialize agent manifest to TOML");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": internal_error_msg})),
            )
                .into_response()
        }
    }
}
