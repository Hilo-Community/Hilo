//! HTTP transport shared by local runtimes. Never proxy or follow a redirect.
use std::time::Duration;

pub(super) const MAX_RESPONSE_BYTES: usize = 256 * 1024;

pub(super) fn client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(500))
        .timeout(timeout)
        .build()
        .expect("HTTP client without TLS always builds")
}

pub(super) async fn read_bounded_bytes(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Local runtime closed the connection".to_string())?
    {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err("Local runtime answer is too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
