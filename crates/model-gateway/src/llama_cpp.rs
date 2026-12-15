//! Opt-in single-model llama-server. The user starts the server and selects it explicitly.
use crate::local_http::{client, read_bounded_bytes, MAX_RESPONSE_BYTES};
use crate::{
    BackendOutput, BoxFuture, ChatRequest, CompletionRequest, ModelBackend, ModelEntry,
    ModelRegistry,
};
use host_core::{AuthorizedDestination, ModelCapabilities, ModelProviderKind};
use serde_json::{json, Value};
use std::time::Duration;

pub const SERVER_ID: &str = "llama.cpp/server";
const ENDPOINT: &str = "http://127.0.0.1:8080";

/// Register only for inline completion and native chat. ACP requires tool calling.
pub fn completion_registry() -> ModelRegistry {
    with_server(ModelRegistry::builtin())
}

pub fn chat_registry() -> ModelRegistry {
    with_server(ModelRegistry::local_chat())
}

fn with_server(registry: ModelRegistry) -> ModelRegistry {
    let mut entries = registry.entries().to_vec();
    entries.push(ModelEntry {
        id: SERVER_ID.into(),
        display_name: "llama.cpp (127.0.0.1:8080)".into(),
        model_name: "llama-server".into(),
        kind: ModelProviderKind::LocalLlamaCpp,
        destination: AuthorizedDestination::LocalOnly,
        endpoint: ENDPOINT.into(),
        min_free_memory_bytes: 0,
        capabilities: ModelCapabilities {
            supports_streaming: false,
            supports_prompt_caching: false,
            supports_structured_tool_calls: false,
            max_context_tokens: 4096,
            max_output_tokens: 1024,
        },
    });
    ModelRegistry::new(entries).expect("unique built-in llama-server entry")
}

pub struct LlamaCppBackend(reqwest::Client);

impl LlamaCppBackend {
    pub fn new(timeout: Duration) -> Self {
        Self(client(timeout))
    }

    async fn request(
        &self,
        entry: &ModelEntry,
        route: Route,
        body: Value,
    ) -> Result<BackendOutput, String> {
        if entry.kind != ModelProviderKind::LocalLlamaCpp
            || entry.destination != AuthorizedDestination::LocalOnly
            || entry.endpoint != ENDPOINT
        {
            return Err("Expected the configured local llama-server".into());
        }
        let path = match route {
            Route::Infill => "/infill",
            Route::Chat => "/v1/chat/completions",
        };
        let response = self
            .0
            .post(format!("{ENDPOINT}{path}"))
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|_| "Cannot reach local llama-server")?;
        if !response.status().is_success() {
            return Err(format!("llama-server returned {}", response.status()));
        }
        let bytes = read_bounded_bytes(response, MAX_RESPONSE_BYTES).await?;
        decode(
            route,
            &serde_json::from_slice(&bytes).map_err(|_| "Invalid llama-server JSON")?,
        )
    }
}

#[derive(Clone, Copy)]
enum Route {
    Infill,
    Chat,
}

fn decode(route: Route, value: &Value) -> Result<BackendOutput, String> {
    let (text, input, output) = match route {
        Route::Infill => ("/content", "/tokens_evaluated", "/tokens_predicted"),
        Route::Chat => (
            "/choices/0/message/content",
            "/usage/prompt_tokens",
            "/usage/completion_tokens",
        ),
    };
    let count = |key| {
        value
            .pointer(key)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("Missing or invalid llama-server usage")
    };
    Ok(BackendOutput {
        text: value
            .pointer(text)
            .and_then(Value::as_str)
            .ok_or("Missing llama-server content")?
            .to_owned(),
        input_tokens: count(input)?,
        output_tokens: count(output)?,
    })
}

impl ModelBackend for LlamaCppBackend {
    fn complete<'a>(
        &'a self,
        entry: &'a ModelEntry,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<BackendOutput, String>> {
        Box::pin(self.request(entry, Route::Infill, json!({
            "input_prefix":req.prefix, "input_suffix":req.suffix, "prompt":"",
            "stop":req.stop, "stream":false, "n_predict":req.max_output_tokens, "temperature":0.2
        })))
    }

    fn chat<'a>(
        &'a self,
        entry: &'a ModelEntry,
        req: &'a ChatRequest,
    ) -> BoxFuture<'a, Result<BackendOutput, String>> {
        Box::pin(self.request(
            entry,
            Route::Chat,
            json!({
                "messages":req.messages, "stream":false, "max_tokens":req.max_output_tokens
            }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_routes_require_usable_content_and_exact_usage() {
        let expected = BackendOutput {
            text: "λ".into(),
            input_tokens: 17,
            output_tokens: 2,
        };
        assert_eq!(decode(Route::Chat,&json!({"choices":[{"message":{"content":"λ"}}],"usage":{"prompt_tokens":17,"completion_tokens":2}})).unwrap(), expected);
        assert_eq!(
            decode(
                Route::Infill,
                &json!({"content":"λ","tokens_evaluated":17,"tokens_predicted":2})
            )
            .unwrap(),
            expected
        );
        assert!(decode(Route::Infill, &json!({"content":"x"})).is_err());
        assert!(decode(Route::Chat, &json!({"choices":[]})).is_err());
    }

    #[test]
    fn server_is_never_an_automatic_choice() {
        let original = ModelRegistry::builtin();
        let extended = with_server(original.clone());
        for memory in [0, u64::MAX] {
            assert_eq!(
                crate::memory::recommend(&original, memory),
                crate::memory::recommend(&extended, memory)
            );
        }
    }
}
