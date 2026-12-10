//! Publishing a `🟢 Validated` build to the managed Cloud Service (`LOT-017`).
//!
//! Deliberately thin: this never talks to R2, Cloudflare or AWS. It only calls
//! `host_core::publish::PublishClient`, which calls the Cloud Service's own HTTP endpoints —
//! R2/Cloudflare/KMS credentials stay server-side.
//!
//! **Known gap, left for a follow-up pass:** the frontend passes `evidence` directly rather than
//! this command looking it up from a `SignedTaskSpec`/`SignedApproval`-gated flow through
//! `judge_orchestrator::policy::PolicyEngine` (`ToolCapability::DeployPreview`/`DeployProduction`
//! → `ApprovalActionKind::DeployInfrastructure`, which already exists and already requires human
//! approval for exactly this). Wiring that through needs the same signed-task plumbing
//! `commands::judge` uses for accept/reject, which was out of scope for this pass; see
//! `docs/en/LOTS/LOT-017.md`.

use std::path::PathBuf;
use std::sync::Arc;

use host_core::contracts::Evidence;
use host_core::publish::{
    PublishClient, PublishRequest, PublishResult, PublishUpload, RollbackRequest,
    StaticPublishService,
};
use serde::Deserialize;
use tauri::Manager;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

use crate::state::DesktopAppState;

fn client(state: &DesktopAppState) -> Result<Arc<PublishClient>, String> {
    let mut guard = state
        .publish_client
        .lock()
        .map_err(|_| "publish client lock poisoned".to_string())?;
    if guard.is_none() {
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishBuildArgs {
    pub task_id: String,
    pub checkpoint_ref: String,
    pub dist_root: PathBuf,
    pub tested_snapshot_hash: String,
    pub evidence: Evidence,
}

#[tauri::command]
pub async fn publish_build_command(
    app: tauri::AppHandle,
    args: PublishBuildArgs,
) -> Result<PublishResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopAppState>();
        let gate = state
            .trust_gate()
            .filter(|gate| gate.is_trusted())
            .ok_or("Publishing requires a trusted workspace.")?;
        let root = gate.workspace_root();
        let selected = if args.dist_root.is_absolute() {
            args.dist_root
        } else {
            root.join(args.dist_root)
        };
        let dist_root = selected.canonicalize().map_err(|error| error.to_string())?;
        if dist_root == root || !dist_root.starts_with(root) {
            return Err("Select a build directory inside the trusted workspace.".into());
        }
        let client = client(&state)?;
        let upload = PublishUpload::from_directory(
            &PublishRequest {
                task_id: args.task_id,
                checkpoint_ref: args.checkpoint_ref,
                dist_root: dist_root.clone(),
                tested_snapshot_hash: args.tested_snapshot_hash,
            },
            &args.evidence,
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
        if !confirm(
            &app,
            format!(
                "Upload this build to Hilo cloud?\n\n{}\n{}\n{} files\nBLAKE3 {}",
                client.destination(),
                dist_root.display(),
                upload.files.len(),
                upload.artifact_digest,
            ),
        ) || !gate.is_trusted()
        {
            return Err("Publication cancelled.".into());
        }
        client.upload(&upload).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn rollback_build_command(
    app: tauri::AppHandle,
    target_digest: String,
) -> Result<PublishResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let client = client(&app.state::<DesktopAppState>())?;
        if target_digest.len() != 64 || !target_digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("Invalid rollback digest.".into());
        }
        if !confirm(
            &app,
            format!(
                "Restore this deployment on Hilo cloud?\n\n{}\nBLAKE3 {target_digest}",
                client.destination()
            ),
        ) {
            return Err("Rollback cancelled.".into());
        }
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
