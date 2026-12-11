//! `StaticPublishService` contract (`LOT-017`): promoting a `🟢 Validated` build to the managed
//! Cloud Service's Cloudflare R2/Pages publishing pipeline, with 1-click rollback by digest.
//!
//! Only the **contract** and a thin HTTP client live here. The concrete implementation — the
//! `AclAndSecretScanner` pass over `dist/`, the R2 upload, the Cloudflare Pages pointer flip, and
//! the KMS-backed credentials that make those calls — lives server-side in `crates/cloud-service`,
//! which can depend on both `host-core` and `context-engine` (this crate cannot depend on
//! `context-engine`: it already depends on `host-core`, and a cycle is not an option). The
//! desktop app only ever holds a [`PublishClient`], so R2/Cloudflare/KMS credentials never reach
//! the desktop binary or a sandboxed build task, matching the LOT's "zero LLM secrets or cloud
//! deployment roles accessible inside ECS Fargate build tasks" acceptance criterion.
//!
//! The Judge's source snapshot hash and the uploaded build's digest describe different bytes.
//! The source evidence gates publication; the bundle digest identifies exactly what was uploaded.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::contracts::Evidence;

/// Desktop input. `dist_root` is read locally and never sent to the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishRequest {
    pub task_id: String,
    pub checkpoint_ref: String,
    pub dist_root: PathBuf,
    pub tested_snapshot_hash: String,
}

pub const MAX_PUBLISH_HTTP_BYTES: usize = 48 * 1024 * 1024;
const MAX_BUNDLE_BYTES: usize = 32 * 1024 * 1024;
const MAX_BUNDLE_FILES: usize = 4096;

/// Shared HTTP request. Base64 preserves binary assets without a shared filesystem.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishUpload {
    pub task_id: String,
    pub checkpoint_ref: String,
    pub tested_snapshot_hash: String,
    pub evidence: Evidence,
    pub artifact_digest: String,
    pub files: BTreeMap<String, String>,
}

impl PublishUpload {
    pub fn from_directory(
        request: &PublishRequest,
        evidence: &Evidence,
    ) -> Result<Self, PublishError> {
        require_validated_green(request, evidence)?;
        let files = read_bundle(&request.dist_root)?;
        Ok(Self {
            task_id: request.task_id.clone(),
            checkpoint_ref: request.checkpoint_ref.clone(),
            tested_snapshot_hash: request.tested_snapshot_hash.clone(),
            evidence: evidence.clone(),
            artifact_digest: bundle_digest(&files),
            files: files
                .into_iter()
                .map(|(path, bytes)| (path, STANDARD.encode(bytes)))
                .collect(),
        })
    }

    pub fn verify(&self) -> Result<BTreeMap<String, Vec<u8>>, PublishError> {
        check_evidence(
            &self.task_id,
            &self.checkpoint_ref,
            &self.tested_snapshot_hash,
            &self.evidence,
        )?;
        if self.files.is_empty() || self.files.len() > MAX_BUNDLE_FILES {
            return Err(PublishError::InvalidBundle("invalid file count".into()));
        }
        let mut size = 0;
        let mut files = BTreeMap::new();
        for (path, encoded) in &self.files {
            validate_bundle_path(path)?;
            let bytes = STANDARD
                .decode(encoded)
                .map_err(|_| PublishError::InvalidBundle(format!("invalid base64 for {path}")))?;
            size += bytes.len();
            if size > MAX_BUNDLE_BYTES {
                return Err(PublishError::InvalidBundle("bundle exceeds 32 MiB".into()));
            }
            files.insert(path.clone(), bytes);
        }
        if bundle_digest(&files) != self.artifact_digest {
            return Err(PublishError::InvalidBundle(
                "artifact digest mismatch".into(),
            ));
        }
        Ok(files)
    }
}

/// Length prefixes distinguish boundaries even when binary file contents contain NULs.
fn bundle_digest(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"hilo.publish.bundle.v1\0");
    for (path, bytes) in files {
        hasher.update(&(path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    hasher.finalize().to_hex().to_string()
}

fn validate_bundle_path(path: &str) -> Result<(), PublishError> {
    if path.len() > 1024
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(PublishError::InvalidBundle("invalid bundle path".into()));
    }
    Ok(())
}

fn read_bundle(root: &Path) -> Result<BTreeMap<String, Vec<u8>>, PublishError> {
    let io_error = |error: std::io::Error| PublishError::InvalidBundle(error.to_string());
    if !root.symlink_metadata().map_err(io_error)?.is_dir() {
        return Err(PublishError::InvalidBundle(
            "select a real build directory".into(),
        ));
    }
    let mut files = BTreeMap::new();
    let mut directories = vec![(root.to_path_buf(), String::new())];
    let mut remaining = MAX_BUNDLE_BYTES;
    let mut entries = 0;
    while let Some((directory, prefix)) = directories.pop() {
        for entry in fs::read_dir(directory).map_err(io_error)? {
            entries += 1;
            if entries > MAX_BUNDLE_FILES {
                return Err(PublishError::InvalidBundle(
                    "too many bundle entries".into(),
                ));
            }
            let entry = entry.map_err(io_error)?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| PublishError::InvalidBundle("non-UTF-8 file name".into()))?;
            let path = format!("{prefix}{name}");
            validate_bundle_path(&path)?;
            let kind = entry.file_type().map_err(io_error)?;
            if kind.is_dir() {
                directories.push((entry.path(), format!("{path}/")));
            } else if kind.is_file() {
                let mut bytes = Vec::new();
                File::open(entry.path())
                    .map_err(io_error)?
                    .take(remaining as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(io_error)?;
                remaining = remaining
                    .checked_sub(bytes.len())
                    .ok_or_else(|| PublishError::InvalidBundle("bundle exceeds 32 MiB".into()))?;
                files.insert(path, bytes);
            } else {
                return Err(PublishError::InvalidBundle(format!(
                    "unsupported entry: {path}"
                )));
            }
        }
    }
    if files.is_empty() {
        return Err(PublishError::InvalidBundle("empty build directory".into()));
    }
    Ok(files)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishResult {
    pub digest_blake3: String,
    /// Milliseconds since the Unix epoch.
    pub deployed_at_unix_ms: u64,
    pub pointer_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackRequest {
    pub target_digest: String,
}

#[derive(Debug, Error)]
pub enum PublishError {
    #[error("invalid publish bundle: {0}")]
    InvalidBundle(String),
    /// `Evidence` does not satisfy `ValidatedGreen` for the exact bundle being published.
    #[error("the bundle is not 🟢 Validated for its exact content")]
    NotValidated,
    /// `AclAndSecretScanner` found a secret in the bundle: nothing was uploaded.
    #[error("secret(s) detected in the bundle; nothing was uploaded: {0:?}")]
    SecretsDetected(Vec<String>),
    /// No deployment exists for the requested rollback digest.
    #[error("no deployment exists for digest {0}")]
    UnknownDigest(String),
    /// The remote Cloud Service, R2 or Cloudflare Pages call failed.
    #[error("publish service error: {0}")]
    Remote(String),
}

/// Promotes a validated build, or rolls back to a previously promoted one. Implemented
/// server-side by `cloud-service::CloudStaticPublishService`, and client-side by
/// [`PublishClient`] (what the desktop actually holds).
pub trait StaticPublishService: Send + Sync {
    fn publish(
        &self,
        request: &PublishRequest,
        evidence: &Evidence,
    ) -> Result<PublishResult, PublishError>;
    fn rollback(&self, request: &RollbackRequest) -> Result<PublishResult, PublishError>;
}

/// Check the exact source revision and checkpoint before packaging its build.
pub fn require_validated_green(
    request: &PublishRequest,
    evidence: &Evidence,
) -> Result<(), PublishError> {
    check_evidence(
        &request.task_id,
        &request.checkpoint_ref,
        &request.tested_snapshot_hash,
        evidence,
    )
}

fn check_evidence(
    task_id: &str,
    checkpoint_ref: &str,
    source_hash: &str,
    evidence: &Evidence,
) -> Result<(), PublishError> {
    if evidence.task_id != task_id
        || evidence.checkpoint_ref != checkpoint_ref
        || !evidence.satisfies_validated_green(source_hash)
    {
        return Err(PublishError::NotValidated);
    }
    Ok(())
}

/// What the desktop app uses: a plain HTTP client for the Cloud Service's publish endpoints.
/// Holds no R2/Cloudflare/KMS credential — those stay server-side (`AGENTS.md` rule 1: the model
/// proposes, the system authorizes and executes; here, the Cloud Service is the only thing that
/// executes a real deployment).
pub struct PublishClient {
    base_url: String,
    http: reqwest::blocking::Client,
    bearer_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Deployment {
    pub digest: String,
    pub active: bool,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudProject {
    pub project: Option<String>,
    pub tenant: String,
    pub deployments: Vec<Deployment>,
}

impl PublishClient {
    pub fn project(&self) -> Result<CloudProject, PublishError> {
        let url = format!("{}/v1/deployments", self.base_url.trim_end_matches('/'));
        let response = self
            .request(self.http.get(url))
            .timeout(std::time::Duration::from_secs(12))
            .send()
            .map_err(|_| PublishError::Remote("Could not reach the cloud server.".into()))?;
        if !response.status().is_success() {
            return Err(PublishError::Remote(match response.status().as_u16() {
                401 => "Session expired or invalid. Sign in again.".into(),
                403 => "This account cannot publish to this project.".into(),
                status => format!("Cloud request failed (HTTP {status})."),
            }));
        }
        response
            .json()
            .map_err(|_| PublishError::Remote("Invalid cloud project response.".into()))
    }

    pub fn new(base_url: impl Into<String>) -> Result<Self, PublishError> {
        let url = reqwest::Url::parse(&base_url.into())
            .map_err(|error| PublishError::Remote(error.to_string()))?;
        let secure = url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost")));
        if !secure
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(PublishError::Remote(
                "the cloud URL must use HTTPS or a local test endpoint".into(),
            ));
        }
        let http = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(180))
            .build()
            .map_err(|error| PublishError::Remote(error.to_string()))?;
        Ok(Self {
            base_url: url.to_string(),
            http,
            bearer_token: None,
        })
    }

    #[must_use]
    pub fn destination(&self) -> &str {
        &self.base_url
    }

    #[must_use]
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }

    fn request(
        &self,
        builder: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        match &self.bearer_token {
            Some(token) => builder.bearer_auth(token),
            None => builder,
        }
    }
}

impl PublishClient {
    /// Upload the same in-memory bytes the desktop selected and approved.
    pub fn upload(&self, upload: &PublishUpload) -> Result<PublishResult, PublishError> {
        let url = format!("{}/v1/publish", self.base_url.trim_end_matches('/'));
        let response = self
            .request(self.http.post(url))
            .json(upload)
            .send()
            .map_err(|error| PublishError::Remote(error.to_string()))?;
        let result = parse_publish_response(response)?;
        if result.digest_blake3 != upload.artifact_digest {
            return Err(PublishError::Remote(
                "the cloud returned a different artifact digest".into(),
            ));
        }
        Ok(result)
    }
}

impl StaticPublishService for PublishClient {
    fn publish(
        &self,
        request: &PublishRequest,
        evidence: &Evidence,
    ) -> Result<PublishResult, PublishError> {
        self.upload(&PublishUpload::from_directory(request, evidence)?)
    }

    fn rollback(&self, request: &RollbackRequest) -> Result<PublishResult, PublishError> {
        let url = format!("{}/v1/rollback", self.base_url.trim_end_matches('/'));
        let response = self
            .request(self.http.post(&url))
            .json(request)
            .send()
            .map_err(|error| PublishError::Remote(error.to_string()))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(PublishError::UnknownDigest(request.target_digest.clone()));
        }
        parse_publish_response(response)
    }
}

fn parse_publish_response(
    response: reqwest::blocking::Response,
) -> Result<PublishResult, PublishError> {
    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().unwrap_or_default();
        return Err(PublishError::Remote(format!("{status}: {text}")));
    }
    response
        .json()
        .map_err(|error| PublishError::Remote(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{
        ExecutedCommandRecord, HiloValidationState, PreviewRuntimeReport, QualityDiagnosticsSummary,
    };

    fn evidence_for(task_id: &str, hash: &str, passed: bool) -> Evidence {
        Evidence {
            schema_version: 1,
            evidence_id: "ev-1".into(),
            task_id: task_id.into(),
            tested_snapshot_hash: hash.into(),
            checkpoint_ref: "chk-1".into(),
            commands: vec![ExecutedCommandRecord {
                command: "pnpm".into(),
                args: vec!["build".into()],
                exit_code: if passed { 0 } else { 1 },
                duration_ms: 10,
                impacted_tests_only: false,
            }],
            diagnostics: QualityDiagnosticsSummary::default(),
            preview_report: PreviewRuntimeReport {
                inspected_url: "about:blank".into(),
                console_error_count: 0,
                uncaught_exception_count: 0,
                failed_network_request_count: 0,
                crashed: false,
                dom_snapshot_hash: None,
            },
            artifacts: Vec::new(),
            verdict: if passed {
                HiloValidationState::ValidatedGreen
            } else {
                HiloValidationState::FailedRed
            },
        }
    }

    #[test]
    fn publish_is_refused_when_evidence_does_not_satisfy_validated_green() {
        let request = PublishRequest {
            task_id: "task-1".into(),
            checkpoint_ref: "chk-1".into(),
            dist_root: PathBuf::from("/tmp/dist"),
            tested_snapshot_hash: "abc123".into(),
        };
        let evidence = evidence_for("task-1", "abc123", false);
        assert!(matches!(
            require_validated_green(&request, &evidence),
            Err(PublishError::NotValidated)
        ));
    }

    #[test]
    fn publish_is_refused_when_the_hash_does_not_match_exactly() {
        let request = PublishRequest {
            task_id: "task-1".into(),
            checkpoint_ref: "chk-1".into(),
            dist_root: PathBuf::from("/tmp/dist"),
            tested_snapshot_hash: "abc123".into(),
        };
        let evidence = evidence_for("task-1", "different-hash", true);
        assert!(matches!(
            require_validated_green(&request, &evidence),
            Err(PublishError::NotValidated)
        ));
    }

    #[test]
    fn publish_is_allowed_when_evidence_matches_exactly() {
        let request = PublishRequest {
            task_id: "task-1".into(),
            checkpoint_ref: "chk-1".into(),
            dist_root: PathBuf::from("/tmp/dist"),
            tested_snapshot_hash: "abc123".into(),
        };
        let evidence = evidence_for("task-1", "abc123", true);
        assert!(require_validated_green(&request, &evidence).is_ok());
    }
}
