//! Publishing a `🟢 Validated` build to the managed Cloud Service (`LOT-017`).
//!
//! Deliberately thin: this never talks to R2, Cloudflare or AWS. It only calls
//! `host_core::publish::PublishClient`, which calls the Cloud Service's own HTTP endpoints —
//! R2/Cloudflare/KMS credentials stay server-side.
//!
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use host_core::publish::CloudProject;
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

#[derive(serde::Serialize)]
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

#[derive(Deserialize)]
pub struct Target {
    workspace: PathBuf,
    server: String,
    tenant: String,
    project: String,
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
        if root != target.workspace {return Err("Workspace changed. Reopen Publish.".into());}
        let client = checked_client(&state, &target)?;
        let evidence = super::judge::publish_evidence(&state, root)?;
        if dist_root
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err("Use a relative output folder.".into());
        }
        let selected = root.join(&dist_root);
        let dist_root = selected.canonicalize().map_err(|_| format!("Build folder {} is missing or inaccessible. Build the site or change the output folder in Settings → Cloud.",dist_root.display()))?;
        if dist_root != selected {
            return Err("Choose a real output folder without symbolic links.".into());
        }
        if dist_root == root || !dist_root.starts_with(root) {
            return Err("Select a build directory inside the trusted workspace.".into());
        }
        let upload = PublishUpload::from_directory(
            &PublishRequest {
                task_id: evidence.task_id.clone(),
                checkpoint_ref: evidence.checkpoint_ref.clone(),
                dist_root: dist_root.clone(),
                tested_snapshot_hash: evidence.tested_snapshot_hash.clone(),
            },
            &evidence,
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
                "Publish these files to {}.pages.dev?\n\n{}\n{}\n{} files\nBLAKE3 {}",
                target.project,
                client.destination(),
                dist_root.display(),
                upload.files.len(),
                upload.artifact_digest,
            ),
        ) || !gate.is_trusted()
        {
            return Err("Publication cancelled.".into());
        }
        if !Arc::ptr_eq(&client, &checked_client(&state, &target)?)
            || super::judge::publish_evidence(&state, root)? != evidence
        {
            return Err("Validation or connection changed. Try again.".into());
        }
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
        let client = checked_client(&state, &target)?;
        if target_digest.len() != 64 || !target_digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("Invalid rollback digest.".into());
        }
        if !confirm(
            &app,
            format!(
                "Restore this deployment on {}.pages.dev?\n\n{}\nBLAKE3 {target_digest}",
                target.project,
                client.destination()
            ),
        ) {
            return Err("Rollback cancelled.".into());
        }
        if !Arc::ptr_eq(&client, &checked_client(&state, &target)?) {
            return Err("Connection changed.".into());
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
