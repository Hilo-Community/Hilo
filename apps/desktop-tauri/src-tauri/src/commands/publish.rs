//! Publishing a `🟢 Validated` build to the managed Cloud Service (`LOT-017`).
//!
//! Deliberately thin: this never talks to R2, Cloudflare or AWS. It only calls
//! `host_core::publish::PublishClient`, which calls the Cloud Service's own HTTP endpoints —
//! R2/Cloudflare/KMS credentials stay server-side.
//!
//! In compliance with `AGENTS.md` Rule 1 ("The Model Proposes; The System Authorizes and
//! Executes"), every cloud deployment and rollback must pass `judge_orchestrator::policy::PolicyEngine`
//! before any network request leaves the desktop host:
//! 1. Unapproved evaluation confirms `PolicyEngine` authenticates the signed task contract,
//!    validates schema/preconditions, and demands `ApprovalActionKind::DeployInfrastructure`.
//! 2. Only after workspace trust, `Evidence::satisfies_validated_green`, canonical path checks,
//!    `AclAndSecretScanner`, and explicit user confirmation succeed is a short-lived
//!    `SignedApproval` bound to the exact task/action/digest scope minted and verified through
//!    `PolicyEngine`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use host_core::contracts::Evidence;
use host_core::publish::{
    CloudProject, PublishClient, PublishRequest, PublishResult, PublishUpload, RollbackRequest,
    StaticPublishService,
};
use host_core::{
    Approval, ApprovalActionKind, AutonomyLevel, BudgetLimits, ExecutionPolicy, TargetEnvironment,
    TaskSpec, TaskState, ToolArgValue, ToolCall, ToolCapability, ToolPrecondition,
    CONTRACT_SCHEMA_VERSION,
};
use judge_orchestrator::policy::{
    Decision, HostAuthority, PolicyEngine, SignedApproval, SignedTaskSpec,
};
use serde::{Deserialize, Serialize};
use tauri::Manager;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

use crate::state::DesktopAppState;

/// Maximum lifetime (in seconds) of a one-shot human deployment approval minted after confirmation.
const DEPLOY_APPROVAL_TTL_SECS: u64 = 300;

fn client(state: &DesktopAppState) -> Result<Arc<PublishClient>, String> {
    let mut guard = state
        .publish_client
        .lock()
        .map_err(|_| "publish client lock poisoned".to_string())?;
    if guard.is_none() {
        if state.cloud_signed_out.load(Ordering::SeqCst) {
            return Err("Sign in under Settings → Cloud.".into());
        }
        let base_url = std::env::var("HILO_CLOUD_SERVICE_URL").map_err(|_| {
            "publishing is not configured (HILO_CLOUD_SERVICE_URL is unset)".to_string()
        })?;
        let token = std::env::var("HILO_CLOUD_BEARER_TOKEN")
            .ok()
            .filter(|token| !token.trim().is_empty())
            .ok_or("publishing requires a cloud session (HILO_CLOUD_BEARER_TOKEN)")?;
        let built = PublishClient::new(base_url)
            .map_err(|error| error.to_string())?
            .with_bearer_token(token);
        *guard = Some(Arc::new(built));
    }
    Ok(Arc::clone(guard.as_ref().unwrap()))
}

#[derive(Serialize)]
pub struct CloudSession {
    server: String,
    workspace: Option<PathBuf>,
    account: Option<CloudProject>,
    error: Option<String>,
}

#[tauri::command]
pub async fn cloud_session_command(
    app: tauri::AppHandle,
    action: String,
    server: Option<String>,
    token: Option<String>,
) -> Result<CloudSession, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopAppState>();
        let mut status = CloudSession {
            workspace: state.workspace_root(),
            server: std::env::var("HILO_CLOUD_SERVICE_URL").unwrap_or_default(),
            account: None,
            error: None,
        };
        match action.as_str() {
            "disconnect" => {
                let mut guard = state
                    .publish_client
                    .lock()
                    .map_err(|_| "Cloud session unavailable")?;
                state.cloud_signed_out.store(true, Ordering::SeqCst);
                if let Some(previous) = guard.take() {
                    status.server = previous.destination().into();
                }
            }
            "connect" | "login" => {
                let built = PublishClient::new(server.ok_or("Enter a server URL.")?)
                    .map_err(|e| e.to_string())?;
                status.server = built.destination().into();
                if action == "login" {
                    super::agent::agent_open_link_command(
                        app.clone(),
                        format!("{}/v1/auth/login", status.server.trim_end_matches('/')),
                    )?;
                    return Ok(status);
                }
                let token = token
                    .filter(|t| !t.trim().is_empty())
                    .ok_or("Enter a session token.")?;
                let built = built.with_bearer_token(token);
                status.account = Some(built.project().map_err(|e| e.to_string())?);
                *state
                    .publish_client
                    .lock()
                    .map_err(|_| "Cloud session unavailable")? = Some(Arc::new(built));
            }
            "status" => {
                if let Ok(client) = client(&state) {
                    status.server = client.destination().into();
                    match client.project() {
                        Ok(account) => status.account = Some(account),
                        Err(error) => status.error = Some(error.to_string()),
                    }
                }
            }
            _ => return Err("Unknown cloud action.".into()),
        }
        Ok(status)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Target {
    workspace: PathBuf,
    server: String,
    tenant: String,
    project: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DeploymentAction {
    Publish {
        task_id: String,
        checkpoint_ref: String,
        tested_snapshot_hash: String,
        artifact_digest: String,
        file_count: usize,
    },
    Rollback {
        target_digest: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeploymentScope {
    workspace_root: PathBuf,
    workspace_trusted: bool,
    target_env: TargetEnvironment,
    server: String,
    tenant: String,
    project: String,
    action: DeploymentAction,
}

#[derive(Serialize)]
struct CanonicalDeployRequest<'a> {
    operation: &'a str,
    workspace: String,
    server: &'a str,
    tenant: &'a str,
    project: &'a str,
    task_id: &'a str,
    checkpoint_ref: Option<&'a str>,
    tested_snapshot_hash: Option<&'a str>,
    artifact_digest: &'a str,
    file_count: Option<usize>,
}

impl DeploymentScope {
    fn for_publish(
        workspace_root: PathBuf,
        workspace_trusted: bool,
        server: String,
        target: &Target,
        evidence: &Evidence,
        upload: &PublishUpload,
    ) -> Self {
        Self {
            workspace_root,
            workspace_trusted,
            target_env: TargetEnvironment::Production,
            server,
            tenant: target.tenant.clone(),
            project: target.project.clone(),
            action: DeploymentAction::Publish {
                task_id: evidence.task_id.clone(),
                checkpoint_ref: evidence.checkpoint_ref.clone(),
                tested_snapshot_hash: evidence.tested_snapshot_hash.clone(),
                artifact_digest: upload.artifact_digest.clone(),
                file_count: upload.files.len(),
            },
        }
    }

    fn for_rollback(
        workspace_root: PathBuf,
        workspace_trusted: bool,
        server: String,
        target: &Target,
        target_digest: &str,
    ) -> Self {
        Self {
            workspace_root,
            workspace_trusted,
            target_env: TargetEnvironment::Production,
            server,
            tenant: target.tenant.clone(),
            project: target.project.clone(),
            action: DeploymentAction::Rollback {
                target_digest: target_digest.to_string(),
            },
        }
    }
}

fn validate_non_empty_no_nul(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.contains('\0') {
        return Err(format!("Invalid deployment {field}."));
    }
    Ok(())
}

fn validate_rollback_digest(target_digest: &str) -> Result<(), String> {
    if target_digest.len() != 64 || !target_digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Invalid rollback digest.".into());
    }
    Ok(())
}

/// Validates and canonicalizes a relative `dist_root` strictly inside `workspace_root` without
/// symbolic links.
fn resolve_dist_root(workspace_root: &Path, dist_root: &Path) -> Result<PathBuf, String> {
    if dist_root.as_os_str().is_empty()
        || dist_root
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err("Use a relative output folder.".into());
    }
    let selected = workspace_root.join(dist_root);
    let canonical = selected.canonicalize().map_err(|_| {
        format!(
            "Build folder {} is missing or inaccessible. Build the site or change the output folder in Settings → Cloud.",
            dist_root.display()
        )
    })?;
    if canonical != selected {
        return Err("Choose a real output folder without symbolic links.".into());
    }
    if canonical == workspace_root || !canonical.starts_with(workspace_root) {
        return Err("Select a build directory inside the trusted workspace.".into());
    }
    Ok(canonical)
}

/// Validates `Evidence::satisfies_validated_green`, canonicalizes `dist_root`, builds and verifies
/// the `PublishUpload` bundle, and enforces `AclAndSecretScanner` before any network upload.
fn prepare_verified_upload(
    workspace_root: &Path,
    dist_root: &Path,
    evidence: &Evidence,
) -> Result<(PathBuf, PublishUpload), String> {
    if !evidence.satisfies_validated_green(&evidence.tested_snapshot_hash) {
        return Err("The build is not 🟢 Validated for its exact content.".into());
    }
    let canonical_dist = resolve_dist_root(workspace_root, dist_root)?;
    let upload = PublishUpload::from_directory(
        &PublishRequest {
            task_id: evidence.task_id.clone(),
            checkpoint_ref: evidence.checkpoint_ref.clone(),
            dist_root: canonical_dist.clone(),
            tested_snapshot_hash: evidence.tested_snapshot_hash.clone(),
        },
        evidence,
    )
    .map_err(|error| error.to_string())?;
    let scanner = context_engine::AclAndSecretScanner::new();
    for (path, bytes) in upload.verify().map_err(|error| error.to_string())? {
        if scanner.check_path_acl(&path).is_err()
            || std::str::from_utf8(&bytes)
                .is_ok_and(|text| !scanner.is_clean_of_secrets(&path, text))
        {
            return Err(format!(
                "The build contains a restricted file or secret: {path}"
            ));
        }
    }
    Ok((canonical_dist, upload))
}

/// Builds a Host-signed `TaskSpec` and matching `ToolCall` (`deploy_production` or
/// `deploy_preview`) binding the exact workspace, target project, snapshot/bundle digest, and
/// action scope for `PolicyEngine` evaluation.
fn build_deployment_plan(
    authority: &HostAuthority,
    scope: &DeploymentScope,
) -> Result<(SignedTaskSpec, ToolCall), String> {
    validate_non_empty_no_nul("server", &scope.server)?;
    validate_non_empty_no_nul("tenant", &scope.tenant)?;
    validate_non_empty_no_nul("project", &scope.project)?;
    let workspace_str = scope
        .workspace_root
        .to_str()
        .ok_or("Workspace path must be valid UTF-8.")?;
    validate_non_empty_no_nul("workspace", workspace_str)?;

    let (tool_name, capability, target_env_arg) = match scope.target_env {
        TargetEnvironment::Production => (
            "deploy_production",
            ToolCapability::DeployProduction,
            "production",
        ),
        TargetEnvironment::Staging => ("deploy_preview", ToolCapability::DeployPreview, "staging"),
        _ => return Err("Unsupported deployment target environment.".into()),
    };

    let (task_id, base_snapshot_id, objective, call_id, idempotency_key, request_json) =
        match &scope.action {
            DeploymentAction::Publish {
                task_id,
                checkpoint_ref,
                tested_snapshot_hash,
                artifact_digest,
                file_count,
            } => {
                validate_non_empty_no_nul("task_id", task_id)?;
                validate_non_empty_no_nul("checkpoint_ref", checkpoint_ref)?;
                validate_non_empty_no_nul("tested_snapshot_hash", tested_snapshot_hash)?;
                validate_non_empty_no_nul("artifact_digest", artifact_digest)?;
                if *file_count == 0 {
                    return Err("Cannot publish an empty bundle.".into());
                }
                let canonical = CanonicalDeployRequest {
                    operation: "publish",
                    workspace: workspace_str.to_string(),
                    server: &scope.server,
                    tenant: &scope.tenant,
                    project: &scope.project,
                    task_id,
                    checkpoint_ref: Some(checkpoint_ref),
                    tested_snapshot_hash: Some(tested_snapshot_hash),
                    artifact_digest,
                    file_count: Some(*file_count),
                };
                let payload = serde_json::to_string(&canonical).map_err(|e| e.to_string())?;
                (
                    task_id.clone(),
                    tested_snapshot_hash.clone(),
                    format!("Publish static bundle to {}.pages.dev", scope.project),
                    format!("publish:{task_id}:{artifact_digest}"),
                    format!(
                        "publish:{}:{}:{}:{artifact_digest}",
                        scope.server, scope.tenant, scope.project
                    ),
                    payload,
                )
            }
            DeploymentAction::Rollback { target_digest } => {
                validate_rollback_digest(target_digest)?;
                let task_id = format!("rollback-{target_digest}");
                let canonical = CanonicalDeployRequest {
                    operation: "rollback",
                    workspace: workspace_str.to_string(),
                    server: &scope.server,
                    tenant: &scope.tenant,
                    project: &scope.project,
                    task_id: &task_id,
                    checkpoint_ref: None,
                    tested_snapshot_hash: None,
                    artifact_digest: target_digest,
                    file_count: None,
                };
                let payload = serde_json::to_string(&canonical).map_err(|e| e.to_string())?;
                (
                    task_id.clone(),
                    target_digest.clone(),
                    format!("Rollback deployment on {}.pages.dev", scope.project),
                    format!("rollback:{target_digest}"),
                    format!(
                        "rollback:{}:{}:{}:{target_digest}",
                        scope.server, scope.tenant, scope.project
                    ),
                    payload,
                )
            }
        };

    let spec = TaskSpec {
        schema_version: CONTRACT_SCHEMA_VERSION,
        task_id: task_id.clone(),
        objective,
        workspace_id: workspace_str.to_string(),
        base_snapshot_id: base_snapshot_id.clone(),
        target_env: scope.target_env.clone(),
        policy: ExecutionPolicy {
            autonomy_level: AutonomyLevel::SupervisedSandbox,
            network_allowed: true,
            allowed_paths: vec![".".into()],
            forbidden_paths: Vec::new(),
            max_auto_retries: 0,
            workspace_trusted: scope.workspace_trusted,
        },
        budget_limits: BudgetLimits {
            max_cost_usd_micros: 0,
            max_tokens: 0,
            max_cpu_ms: 0,
            max_tool_calls: 1,
        },
        acceptance_criteria: Vec::new(),
        state: TaskState::Verifying,
    };
    let signed_task = authority.sign_task(spec).map_err(|e| e.to_string())?;
    let call = ToolCall {
        schema_version: CONTRACT_SCHEMA_VERSION,
        call_id,
        task_id,
        tool_name: tool_name.into(),
        validated_args: BTreeMap::from([
            (
                "target_env".into(),
                ToolArgValue::Text(target_env_arg.into()),
            ),
            ("request".into(), ToolArgValue::Text(request_json)),
        ]),
        required_capabilities: vec![capability],
        preconditions: vec![ToolPrecondition {
            description: "Exact validated snapshot or rollback digest".into(),
            required_snapshot_hash: Some(base_snapshot_id),
            requires_human_approval: false,
        }],
        idempotency_key,
    };
    Ok((signed_task, call))
}

/// Phase A (`PolicyEngine` pre-gate): evaluates `PolicyEngine` with zero approvals before asking
/// the user, failing closed if the workspace is untrusted, if `PolicyEngine` denies the contract,
/// or if it does not require `ApprovalActionKind::DeployInfrastructure`.
fn require_deployment_approval(
    policy: &PolicyEngine,
    signed_task: &SignedTaskSpec,
    call: &ToolCall,
    now: u64,
) -> Result<String, String> {
    if !signed_task.spec.policy.workspace_trusted {
        return Err("Deployment requires a trusted workspace.".into());
    }
    match policy.evaluate(signed_task, call, &[], TaskState::Verifying, now) {
        Decision::RequiresApproval(ApprovalActionKind::DeployInfrastructure, digest) => Ok(digest),
        Decision::RequiresApproval(other, _) => Err(format!(
            "PolicyEngine required unexpected approval kind: {other:?}"
        )),
        Decision::Deny(reason) => Err(format!("PolicyEngine denied deployment: {reason}")),
        Decision::Allow => {
            Err("PolicyEngine unexpectedly allowed an unapproved deployment.".into())
        }
    }
}

/// Mints a short-lived `SignedApproval` signed by the desktop session's `HostAuthority` only after
/// the user explicitly confirms the native confirmation dialog.
fn mint_deployment_approval(
    authority: &HostAuthority,
    target_env: TargetEnvironment,
    approved_digest: String,
    now: u64,
) -> Result<SignedApproval, String> {
    if approved_digest.trim().is_empty() {
        return Err("Cannot mint deployment approval for an empty action digest.".into());
    }
    let prefix_len = approved_digest.len().min(16);
    let approval = Approval {
        schema_version: CONTRACT_SCHEMA_VERSION,
        approval_id: format!("deploy-approval-{now}-{}", &approved_digest[..prefix_len]),
        actor_identity: "desktop-user".into(),
        target_env,
        action_kind: ApprovalActionKind::DeployInfrastructure,
        approved_digest,
        expires_at: now.saturating_add(DEPLOY_APPROVAL_TTL_SECS),
    };
    authority.sign_approval(approval).map_err(|e| e.to_string())
}

/// Phase B (`PolicyEngine` execution gate): verifies the minted `SignedApproval` against the
/// post-confirmation `SignedTaskSpec` and `ToolCall` before any network upload or rollback runs.
fn verify_deployment_approval(
    policy: &PolicyEngine,
    signed_task: &SignedTaskSpec,
    call: &ToolCall,
    approvals: &[SignedApproval],
    now: u64,
) -> Result<(), String> {
    if !signed_task.spec.policy.workspace_trusted {
        return Err("Deployment requires a trusted workspace.".into());
    }
    match policy.evaluate(signed_task, call, approvals, TaskState::Verifying, now) {
        Decision::Allow => Ok(()),
        Decision::RequiresApproval(kind, _) => Err(format!(
            "PolicyEngine rejected deployment: missing valid {kind:?} approval."
        )),
        Decision::Deny(reason) => Err(format!("PolicyEngine denied deployment: {reason}")),
    }
}

fn checked_client(state: &DesktopAppState, target: &Target) -> Result<Arc<PublishClient>, String> {
    let client = client(state)?;
    if state.workspace_root().as_ref() != Some(&target.workspace)
        || !state.trust_gate().is_some_and(|g| g.is_trusted())
        || client.destination() != target.server
    {
        return Err("Open the trusted workspace and check your cloud connection.".into());
    }
    let account = client.project().map_err(|e| e.to_string())?;
    if account.tenant != target.tenant || account.project.as_ref() != Some(&target.project) {
        return Err("Cloud project changed. Reopen Publish.".into());
    }
    Ok(client)
}

#[tauri::command]
pub async fn publish_build_command(
    app: tauri::AppHandle,
    target: Target,
    dist_root: PathBuf,
) -> Result<PublishResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopAppState>();
        let gate = state
            .trust_gate()
            .filter(|gate| gate.is_trusted())
            .ok_or("Publishing requires a trusted workspace.")?;
        let root = gate.workspace_root();
        if root != target.workspace {
            return Err("Workspace changed. Reopen Publish.".into());
        }
        let client = checked_client(&state, &target)?;
        let evidence = super::judge::publish_evidence(&state, root)?;
        let (canonical_dist_root, upload) = prepare_verified_upload(root, &dist_root, &evidence)?;

        let authority = state.judge.authority();
        let policy = PolicyEngine::new(Arc::clone(&authority));
        let pre_scope = DeploymentScope::for_publish(
            root.to_path_buf(),
            gate.is_trusted(),
            client.destination().to_string(),
            &target,
            &evidence,
            &upload,
        );
        let (pre_signed_task, pre_call) = build_deployment_plan(&authority, &pre_scope)?;
        let pre_now = crate::commands::agent::session_start_now();
        let required_digest =
            require_deployment_approval(&policy, &pre_signed_task, &pre_call, pre_now)?;

        if !confirm(
            &app,
            format!(
                "Publish these files to {}.pages.dev?\n\n{}\n{}\n{} files\nBLAKE3 {}",
                target.project,
                client.destination(),
                canonical_dist_root.display(),
                upload.files.len(),
                upload.artifact_digest,
            ),
        ) || !gate.is_trusted()
        {
            return Err("Publication cancelled.".into());
        }

        let post_client = checked_client(&state, &target)?;
        let post_evidence = super::judge::publish_evidence(&state, root)?;
        if !Arc::ptr_eq(&client, &post_client)
            || post_evidence != evidence
            || !post_evidence.satisfies_validated_green(&post_evidence.tested_snapshot_hash)
        {
            return Err("Validation or connection changed. Try again.".into());
        }

        let post_scope = DeploymentScope::for_publish(
            root.to_path_buf(),
            gate.is_trusted(),
            post_client.destination().to_string(),
            &target,
            &post_evidence,
            &upload,
        );
        let (post_signed_task, post_call) = build_deployment_plan(&authority, &post_scope)?;
        let approval_now = crate::commands::agent::session_start_now();
        let signed_approval = mint_deployment_approval(
            &authority,
            pre_scope.target_env,
            required_digest,
            approval_now,
        )?;
        verify_deployment_approval(
            &policy,
            &post_signed_task,
            &post_call,
            std::slice::from_ref(&signed_approval),
            approval_now,
        )?;

        client.upload(&upload).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn rollback_build_command(
    app: tauri::AppHandle,
    target: Target,
    target_digest: String,
) -> Result<PublishResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopAppState>();
        let gate = state
            .trust_gate()
            .filter(|gate| gate.is_trusted())
            .ok_or("Rollback requires a trusted workspace.")?;
        let root = gate.workspace_root();
        if root != target.workspace {
            return Err("Workspace changed. Reopen Publish.".into());
        }
        let client = checked_client(&state, &target)?;
        validate_rollback_digest(&target_digest)?;

        let authority = state.judge.authority();
        let policy = PolicyEngine::new(Arc::clone(&authority));
        let pre_scope = DeploymentScope::for_rollback(
            root.to_path_buf(),
            gate.is_trusted(),
            client.destination().to_string(),
            &target,
            &target_digest,
        );
        let (pre_signed_task, pre_call) = build_deployment_plan(&authority, &pre_scope)?;
        let pre_now = crate::commands::agent::session_start_now();
        let required_digest =
            require_deployment_approval(&policy, &pre_signed_task, &pre_call, pre_now)?;

        if !confirm(
            &app,
            format!(
                "Restore this deployment on {}.pages.dev?\n\n{}\nBLAKE3 {target_digest}",
                target.project,
                client.destination()
            ),
        ) || !gate.is_trusted()
        {
            return Err("Rollback cancelled.".into());
        }

        let post_client = checked_client(&state, &target)?;
        if !Arc::ptr_eq(&client, &post_client) {
            return Err("Connection changed.".into());
        }

        let post_scope = DeploymentScope::for_rollback(
            root.to_path_buf(),
            gate.is_trusted(),
            post_client.destination().to_string(),
            &target,
            &target_digest,
        );
        let (post_signed_task, post_call) = build_deployment_plan(&authority, &post_scope)?;
        let approval_now = crate::commands::agent::session_start_now();
        let signed_approval = mint_deployment_approval(
            &authority,
            pre_scope.target_env,
            required_digest,
            approval_now,
        )?;
        verify_deployment_approval(
            &policy,
            &post_signed_task,
            &post_call,
            std::slice::from_ref(&signed_approval),
            approval_now,
        )?;

        client
            .rollback(&RollbackRequest { target_digest })
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

fn confirm(app: &tauri::AppHandle, message: String) -> bool {
    app.dialog()
        .message(message)
        .title("Hilo cloud")
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Confirm".into(),
            "Cancel".into(),
        ))
        .blocking_show()
}

#[cfg(test)]
mod tests {
    use super::*;
    use host_core::{
        EvidenceArtifact, ExecutedCommandRecord, HiloValidationState, PreviewRuntimeReport,
        QualityDiagnosticsSummary, TESTED_FILE_ARTIFACT_KIND,
    };

    const SERVER_URL: &str = "https://cloud.hilo.test";
    const VALID_DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const VALID_DIGEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn sample_target(workspace: &Path) -> Target {
        Target {
            workspace: workspace.to_path_buf(),
            server: SERVER_URL.into(),
            tenant: "tenant-acme".into(),
            project: "marketing-site".into(),
        }
    }

    fn green_evidence(snapshot_hash: &str) -> Evidence {
        Evidence {
            schema_version: CONTRACT_SCHEMA_VERSION,
            evidence_id: "ev-publish-1".into(),
            task_id: "task-publish-1".into(),
            checkpoint_ref: "cp-publish-1".into(),
            tested_snapshot_hash: snapshot_hash.into(),
            verdict: HiloValidationState::ValidatedGreen,
            commands: vec![ExecutedCommandRecord {
                command: "pnpm".into(),
                args: vec!["test".into()],
                exit_code: 0,
                duration_ms: 42,
                impacted_tests_only: true,
            }],
            diagnostics: QualityDiagnosticsSummary::default(),
            preview_report: PreviewRuntimeReport {
                inspected_url: "http://127.0.0.1:4173".into(),
                console_error_count: 0,
                uncaught_exception_count: 0,
                failed_network_request_count: 0,
                crashed: false,
                dom_snapshot_hash: Some(VALID_DIGEST_A.into()),
            },
            artifacts: vec![EvidenceArtifact {
                name: "src/index.ts".into(),
                kind: TESTED_FILE_ARTIFACT_KIND.into(),
                digest_blake3: snapshot_hash.into(),
                byte_size: 16,
            }],
        }
    }

    fn sample_publish_scope(workspace: &Path, trusted: bool) -> DeploymentScope {
        DeploymentScope {
            workspace_root: workspace.to_path_buf(),
            workspace_trusted: trusted,
            target_env: TargetEnvironment::Production,
            server: SERVER_URL.into(),
            tenant: "tenant-acme".into(),
            project: "marketing-site".into(),
            action: DeploymentAction::Publish {
                task_id: "task-publish-1".into(),
                checkpoint_ref: "cp-publish-1".into(),
                tested_snapshot_hash: VALID_DIGEST_A.into(),
                artifact_digest: VALID_DIGEST_B.into(),
                file_count: 2,
            },
        }
    }

    #[test]
    fn unapproved_deploy_and_rollback_are_rejected_by_policy_engine() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let state = crate::state::test_state(data.path());
        let authority = state.judge.authority();
        let policy = PolicyEngine::new(Arc::clone(&authority));
        let target = sample_target(&root);

        for mut scope in [
            sample_publish_scope(&root, true),
            DeploymentScope::for_rollback(
                root.clone(),
                true,
                SERVER_URL.into(),
                &target,
                VALID_DIGEST_A,
            ),
        ] {
            for env in [TargetEnvironment::Production, TargetEnvironment::Staging] {
                scope.target_env = env;
                let (signed_task, call) = build_deployment_plan(&authority, &scope).unwrap();
                let raw = policy.evaluate(&signed_task, &call, &[], TaskState::Verifying, 1_000);
                assert!(
                    matches!(
                        raw,
                        Decision::RequiresApproval(ApprovalActionKind::DeployInfrastructure, _)
                    ),
                    "expected RequiresApproval(DeployInfrastructure), got {raw:?}"
                );
                let digest =
                    require_deployment_approval(&policy, &signed_task, &call, 1_000).unwrap();
                assert!(!digest.is_empty());
                assert!(
                    verify_deployment_approval(&policy, &signed_task, &call, &[], 1_000).is_err(),
                    "unapproved deployment/rollback must never pass verify_deployment_approval"
                );
            }
        }
    }

    #[test]
    fn approved_deploy_and_rollback_with_valid_signed_contracts_pass_policy_engine() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let state = crate::state::test_state(data.path());
        let authority = state.judge.authority();
        let policy = PolicyEngine::new(Arc::clone(&authority));
        let target = sample_target(&root);

        let dist = root.join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("index.html"), "<!doctype html><title>ok</title>").unwrap();
        let evidence = green_evidence(VALID_DIGEST_A);
        let (_, upload) = prepare_verified_upload(&root, Path::new("dist"), &evidence).unwrap();

        for scope in [
            DeploymentScope::for_publish(
                root.clone(),
                true,
                SERVER_URL.into(),
                &target,
                &evidence,
                &upload,
            ),
            DeploymentScope::for_rollback(
                root.clone(),
                true,
                SERVER_URL.into(),
                &target,
                VALID_DIGEST_B,
            ),
        ] {
            let (signed_task, call) = build_deployment_plan(&authority, &scope).unwrap();
            let now = 10_000;
            let required_digest =
                require_deployment_approval(&policy, &signed_task, &call, now).unwrap();
            let signed_approval = mint_deployment_approval(
                &authority,
                scope.target_env.clone(),
                required_digest,
                now,
            )
            .unwrap();
            verify_deployment_approval(
                &policy,
                &signed_task,
                &call,
                std::slice::from_ref(&signed_approval),
                now,
            )
            .expect("exact signed approval must pass PolicyEngine");
        }
    }

    #[test]
    fn mismatched_approval_scope_forged_key_or_expired_approval_fails_closed() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let authority = Arc::new(HostAuthority::new().unwrap());
        let policy = PolicyEngine::new(Arc::clone(&authority));
        let target = sample_target(&root);

        let base_scope = sample_publish_scope(&root, true);
        let (signed_task, call) = build_deployment_plan(&authority, &base_scope).unwrap();
        let now = 5_000;
        let digest = require_deployment_approval(&policy, &signed_task, &call, now).unwrap();
        let approval = mint_deployment_approval(
            &authority,
            TargetEnvironment::Production,
            digest.clone(),
            now,
        )
        .unwrap();

        // 1. Different bundle digest (1-bit scope drift after confirmation)
        let mut altered_digest = base_scope.clone();
        altered_digest.action = DeploymentAction::Publish {
            task_id: "task-publish-1".into(),
            checkpoint_ref: "cp-publish-1".into(),
            tested_snapshot_hash: VALID_DIGEST_A.into(),
            artifact_digest: VALID_DIGEST_A.into(),
            file_count: 2,
        };
        let (other_task, other_call) = build_deployment_plan(&authority, &altered_digest).unwrap();
        assert!(verify_deployment_approval(
            &policy,
            &other_task,
            &other_call,
            std::slice::from_ref(&approval),
            now,
        )
        .is_err());

        // 2. Different cloud project, tenant, or server URL
        for mut drifted in [base_scope.clone(), base_scope.clone(), base_scope.clone()]
            .into_iter()
            .enumerate()
            .map(|(idx, mut s)| {
                match idx {
                    0 => s.project = "other-project".into(),
                    1 => s.tenant = "other-tenant".into(),
                    _ => s.server = "https://evil.example".into(),
                }
                s
            })
        {
            let (drifted_task, drifted_call) = build_deployment_plan(&authority, &drifted).unwrap();
            assert!(verify_deployment_approval(
                &policy,
                &drifted_task,
                &drifted_call,
                std::slice::from_ref(&approval),
                now,
            )
            .is_err());
            drifted.target_env = TargetEnvironment::Staging;
            let (staging_task, staging_call) = build_deployment_plan(&authority, &drifted).unwrap();
            assert!(verify_deployment_approval(
                &policy,
                &staging_task,
                &staging_call,
                std::slice::from_ref(&approval),
                now,
            )
            .is_err());
        }

        // 3. Publish approval replayed on a rollback call
        let rollback_scope = DeploymentScope::for_rollback(
            root.clone(),
            true,
            SERVER_URL.into(),
            &target,
            VALID_DIGEST_B,
        );
        let (rb_task, rb_call) = build_deployment_plan(&authority, &rollback_scope).unwrap();
        assert!(verify_deployment_approval(
            &policy,
            &rb_task,
            &rb_call,
            std::slice::from_ref(&approval),
            now,
        )
        .is_err());

        // 4. Expired approval (`now >= expires_at`)
        assert!(verify_deployment_approval(
            &policy,
            &signed_task,
            &call,
            std::slice::from_ref(&approval),
            now + DEPLOY_APPROVAL_TTL_SECS,
        )
        .is_err());

        // 5. Wrong ApprovalActionKind (`PublishRelease` instead of `DeployInfrastructure`)
        let wrong_kind = authority
            .sign_approval(Approval {
                action_kind: ApprovalActionKind::PublishRelease,
                ..approval.approval.clone()
            })
            .unwrap();
        assert!(
            verify_deployment_approval(&policy, &signed_task, &call, &[wrong_kind], now).is_err()
        );

        // 6. Forged signature from a different HostAuthority keypair
        let foreign_authority = HostAuthority::new().unwrap();
        let forged = mint_deployment_approval(
            &foreign_authority,
            TargetEnvironment::Production,
            digest,
            now,
        )
        .unwrap();
        assert!(verify_deployment_approval(&policy, &signed_task, &call, &[forged], now).is_err());
    }

    #[test]
    fn untrusted_workspace_and_unvalidated_or_secret_bundles_fail_closed() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let authority = Arc::new(HostAuthority::new().unwrap());
        let policy = PolicyEngine::new(Arc::clone(&authority));
        let target = sample_target(&root);

        // Untrusted workspaces are rejected fail-closed before and after approval, for both
        // publish and rollback.
        for untrusted_scope in [
            sample_publish_scope(&root, false),
            DeploymentScope::for_rollback(
                root.clone(),
                false,
                SERVER_URL.into(),
                &target,
                VALID_DIGEST_A,
            ),
        ] {
            let (untrusted_task, untrusted_call) =
                build_deployment_plan(&authority, &untrusted_scope).unwrap();
            assert!(
                require_deployment_approval(&policy, &untrusted_task, &untrusted_call, 1_000)
                    .is_err()
            );
            let (_, digest) =
                judge_orchestrator::policy::approval_inputs(&untrusted_task, &untrusted_call)
                    .map(|(call_hash, plan_hash)| {
                        (
                            (),
                            Approval::compute_action_digest(
                                &call_hash,
                                &plan_hash,
                                &TargetEnvironment::Production,
                                &ApprovalActionKind::DeployInfrastructure,
                            ),
                        )
                    })
                    .unwrap();
            let signed_for_untrusted =
                mint_deployment_approval(&authority, TargetEnvironment::Production, digest, 1_000)
                    .unwrap();
            assert!(verify_deployment_approval(
                &policy,
                &untrusted_task,
                &untrusted_call,
                &[signed_for_untrusted],
                1_000,
            )
            .is_err());
        }

        // Bundle validation rejects parent traversal, non-green Evidence, and secrets.
        let dist = root.join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("index.html"), "<h1>hello</h1>").unwrap();
        let green = green_evidence(VALID_DIGEST_A);
        assert!(prepare_verified_upload(&root, Path::new("../dist"), &green).is_err());

        let mut red = green.clone();
        red.diagnostics.vtsls_error_count = 1;
        assert!(prepare_verified_upload(&root, Path::new("dist"), &red).is_err());

        std::fs::write(dist.join(".env"), "AWS_SECRET_ACCESS_KEY=secret").unwrap();
        assert!(prepare_verified_upload(&root, Path::new("dist"), &green).is_err());
    }
}
