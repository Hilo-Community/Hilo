//! Content-addressed R2 storage and Cloudflare Pages Direct Upload.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::Client as S3Client;
use base64::{engine::general_purpose::STANDARD, Engine};
use host_core::publish::PublishError;
use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};
use tokio::runtime::Handle;

use crate::egress::EgressAllowlist;
use crate::publish_service::{ArtifactStore, PagesPublisher};

pub struct R2ArtifactStore {
    client: S3Client,
    bucket: String,
    handle: Handle,
}

impl R2ArtifactStore {
    #[must_use]
    pub fn new(client: S3Client, bucket: String, handle: Handle) -> Self {
        Self {
            client,
            bucket,
            handle,
        }
    }
}

impl R2ArtifactStore {
    async fn get_bundle(&self, key: &str) -> Result<BTreeMap<String, Vec<u8>>, PublishError> {
        let response = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
            .map_err(remote)?;
        if !response
            .content_length()
            .is_some_and(|size| (1..=48 * 1024 * 1024).contains(&size))
        {
            return Err(remote("invalid archived build size"));
        }
        let bytes = response.body.collect().await.map_err(remote)?.into_bytes();
        let mut archive = tar::Archive::new(bytes.as_ref());
        let mut files = BTreeMap::new();
        for entry in archive.entries().map_err(remote)? {
            let mut entry = entry.map_err(remote)?;
            if !entry.header().entry_type().is_file() {
                return Err(remote("invalid archived build entry"));
            }
            let path = entry
                .path()
                .map_err(remote)?
                .to_str()
                .ok_or_else(|| remote("invalid archived build path"))?
                .to_owned();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).map_err(remote)?;
            files.insert(path, bytes);
        }
        Ok(files)
    }
}

/// `put_bundle` is sync (the `ArtifactStore` trait boundary, shared with `publish_service.rs`'s
/// sync tests); bridges to the async S3 SDK via `block_in_place`, same convention as
/// `fargate_runs.rs`.
impl ArtifactStore for R2ArtifactStore {
    fn put_bundle(
        &self,
        digest: &str,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> Result<String, PublishError> {
        let tar = tar_bytes(files).map_err(|error| PublishError::Remote(error.to_string()))?;
        let key = format!("bundles/{digest}.tar");
        let client = self.client.clone();
        let bucket = self.bucket.clone();
        let key_clone = key.clone();
        tokio::task::block_in_place(move || {
            self.handle.block_on(async move {
                client
                    .put_object()
                    .bucket(bucket)
                    .key(key_clone)
                    .body(ByteStream::from(tar))
                    .send()
                    .await
                    .map_err(|error| PublishError::Remote(error.to_string()))
            })
        })?;
        Ok(key)
    }
}

fn tar_bytes(files: &BTreeMap<String, Vec<u8>>) -> std::io::Result<Vec<u8>> {
    let mut builder = tar::Builder::new(Vec::new());
    for (path, bytes) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, path, bytes.as_slice())?;
    }
    builder.into_inner()
}

/// Publishes the exact files stored in R2. Rollback re-promotes the archived digest the same way.
pub struct CloudflarePagesPublisher {
    api_token: String,
    account_id: String,
    project_name: String,
    allowlist: EgressAllowlist,
    artifacts: Arc<R2ArtifactStore>,
    handle: Handle,
}

const CLOUDFLARE_API_HOST: &str = "api.cloudflare.com";

impl CloudflarePagesPublisher {
    pub fn new(
        api_token: String,
        account_id: String,
        project_name: String,
        artifacts: Arc<R2ArtifactStore>,
        handle: Handle,
    ) -> Result<Self, PublishError> {
        let valid_segment = |value: &str| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        };
        if !valid_segment(&account_id) || !valid_segment(&project_name) {
            return Err(remote(
                "invalid Cloudflare account or Pages project identifier",
            ));
        }
        let allowlist =
            EgressAllowlist::new(vec![CLOUDFLARE_API_HOST.to_string()]).map_err(remote)?;
        Ok(Self {
            api_token,
            account_id,
            project_name,
            allowlist,
            artifacts,
            handle,
        })
    }

    async fn publish_bundle(&self, key: &str) -> Result<String, PublishError> {
        let addresses = self
            .allowlist
            .verify(CLOUDFLARE_API_HOST)
            .await
            .map_err(remote)?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(CLOUDFLARE_API_HOST, &addresses)
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(remote)?;
        let api = format!("https://{CLOUDFLARE_API_HOST}/client/v4");
        let project = format!(
            "{api}/accounts/{}/pages/projects/{}",
            self.account_id, self.project_name
        );
        let info = cloudflare(http.get(&project).bearer_auth(&self.api_token)).await?;
        let branch = info["production_branch"]
            .as_str()
            .filter(|branch| !branch.is_empty())
            .ok_or_else(|| remote("Pages project has no production branch"))?;
        let token = cloudflare(
            http.get(format!("{project}/upload-token"))
                .bearer_auth(&self.api_token),
        )
        .await?;
        let jwt = token["jwt"]
            .as_str()
            .ok_or_else(|| remote("missing Pages upload token"))?;

        let files = self.artifacts.get_bundle(key).await?;
        let mut manifest = BTreeMap::new();
        let mut assets = BTreeMap::new();
        let mut form = Form::new().text("branch", branch.to_owned());
        for (path, bytes) in files {
            if path == "_worker.js" || path.starts_with("_worker.js/") || path == "_worker.bundle" {
                return Err(remote("Pages Worker code is outside static publishing"));
            }
            if matches!(path.as_str(), "_headers" | "_redirects") {
                form = form.part(path.clone(), Part::bytes(bytes).file_name(path));
                continue;
            }
            if bytes.len() > 25 * 1024 * 1024 {
                return Err(remote("a Pages asset exceeds 25 MiB"));
            }
            let encoded = STANDARD.encode(bytes);
            // Pages uses the same content key as Wrangler, with the extension included for MIME.
            let extension = Path::new(&path)
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default();
            let mut hash = blake3::Hasher::new();
            hash.update(encoded.as_bytes());
            hash.update(extension.as_bytes());
            let hash = hash.finalize().to_hex()[..32].to_owned();
            manifest.insert(format!("/{path}"), hash.clone());
            assets.entry(hash.clone()).or_insert_with(|| {
                json!({
                    "key": hash, "value": encoded, "base64": true,
                    "metadata": { "contentType": mime_guess::from_ext(extension).first_or_octet_stream().essence_str() }
                })
            });
        }
        if manifest.is_empty() {
            return Err(remote("no static Pages assets to publish"));
        }
        let hashes: Vec<&str> = assets.keys().map(String::as_str).collect();
        let missing: Vec<String> = serde_json::from_value(
            cloudflare(
                http.post(format!("{api}/pages/assets/check-missing"))
                    .bearer_auth(jwt)
                    .json(&json!({ "hashes": hashes })),
            )
            .await?,
        )
        .map_err(remote)?;
        let missing = missing
            .iter()
            .map(|hash| {
                assets
                    .get(hash)
                    .ok_or_else(|| remote("Pages returned an unknown asset hash"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if !missing.is_empty() {
            cloudflare(
                http.post(format!("{api}/pages/assets/upload"))
                    .bearer_auth(jwt)
                    .json(&missing),
            )
            .await?;
        }
        cloudflare(
            http.post(format!("{api}/pages/assets/upsert-hashes"))
                .bearer_auth(jwt)
                .json(&json!({ "hashes": hashes })),
        )
        .await?;

        let deployment = cloudflare(
            http.post(format!("{project}/deployments"))
                .bearer_auth(&self.api_token)
                .multipart(form.text(
                    "manifest",
                    serde_json::to_string(&manifest).map_err(remote)?,
                )),
        )
        .await?;
        let id = deployment["id"]
            .as_str()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok())
            .ok_or_else(|| remote("missing Pages deployment ID"))?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
        let mut current = deployment.clone();
        loop {
            let stage = &current["latest_stage"];
            match stage["status"].as_str() {
                Some("success") if stage["name"] == "deploy" => {
                    let subdomain = info["subdomain"]
                        .as_str()
                        .ok_or_else(|| remote("missing Pages subdomain"))?;
                    return Ok(format!("https://{subdomain}/"));
                }
                Some("failure" | "canceled") => {
                    return Err(remote("Pages rejected the deployment"))
                }
                _ if tokio::time::Instant::now() >= deadline => {
                    return Err(remote("Pages deployment has not completed"))
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            current = cloudflare(
                http.get(format!("{project}/deployments/{id}"))
                    .bearer_auth(&self.api_token),
            )
            .await?;
        }
    }
}

impl PagesPublisher for CloudflarePagesPublisher {
    fn set_active(&self, object_key: &str) -> Result<String, PublishError> {
        self.handle.block_on(self.publish_bundle(object_key))
    }
}

async fn cloudflare(request: reqwest::RequestBuilder) -> Result<Value, PublishError> {
    let response = request.send().await.map_err(remote)?;
    let status = response.status();
    let mut body: Value = response.json().await.map_err(remote)?;
    if !status.is_success() || body["success"] != true {
        return Err(remote(format!(
            "Cloudflare Pages request failed: {status} {}",
            body["errors"]
        )));
    }
    Ok(body["result"].take())
}

fn remote(error: impl std::fmt::Display) -> PublishError {
    PublishError::Remote(error.to_string())
}
