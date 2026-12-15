use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::{AcpError, AcpLaunch};

/// The installed ACP adapter resolves its bundled Codex executable unless
/// CODEX_PATH is set. Use the same installed npm launcher with an explicit
/// startup config so account discovery and subsequent turns use the same host.
const LAUNCHER: &str = r#"#!/bin/sh
exec "$HILO_CODEX_NODE" "$HILO_CODEX_CLI" -c "chatgpt_base_url=$HILO_CODEX_ACCOUNT_BACKEND" "$@"
"#;

pub(super) fn configure(
    launch: &mut AcpLaunch,
    gateway: &agent_gateway::AgentGateway,
) -> Result<tempfile::TempDir, AcpError> {
    let io = |error: std::io::Error| AcpError::Launch(format!("Codex session files: {error}"));
    let cli = launch
        .read_only_paths
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .find_map(|root| {
            let path = root
                .join("node_modules/@openai/codex/bin/codex.js")
                .canonicalize()
                .ok()?;
            (path.is_file() && path.starts_with(root)).then_some(path)
        })
        .ok_or_else(|| {
            AcpError::Launch("Codex account mode requires the bundled Codex CLI".into())
        })?;
    let files = tempfile::Builder::new()
        .prefix("hilo-codex-")
        .tempdir()
        .map_err(io)?;
    let dir = files.path().canonicalize().map_err(io)?;
    let cert = dir.join("ca.pem");
    let script = dir.join("codex");
    let certificate = gateway
        .account_certificate()
        .ok_or_else(|| AcpError::Launch("missing Codex session certificate".into()))?;
    fs::write(&cert, certificate).map_err(io)?;
    fs::write(&script, LAUNCHER).map_err(io)?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o500)).map_err(io)?;

    let base = gateway.endpoint().codex_account_base_url();
    let backend = format!("{base}/backend/backend-api");
    launch.environment.extend([
        ("CODEX_CA_CERTIFICATE".into(), cert.clone().into_os_string()),
        ("NODE_EXTRA_CA_CERTS".into(), cert.into_os_string()),
        ("CODEX_PATH".into(), script.into_os_string()),
        (
            "HILO_CODEX_NODE".into(),
            launch.program.clone().into_os_string(),
        ),
        ("HILO_CODEX_CLI".into(), cli.into_os_string()),
        ("HILO_CODEX_ACCOUNT_BACKEND".into(), backend.into()),
        (
            "CODEX_APP_SERVER_LOGIN_ISSUER".into(),
            format!("{base}/auth").into(),
        ),
        (
            "CODEX_REFRESH_TOKEN_URL_OVERRIDE".into(),
            format!("{base}/auth/oauth/token").into(),
        ),
        ("NO_BROWSER".into(), "1".into()),
    ]);
    launch.read_only_paths.push(dir);
    Ok(files)
}
