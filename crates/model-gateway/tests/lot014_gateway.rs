//! LOT-014 blocking scenarios for the model gateway.
mod common;
use common::{closed_port, FakeServer};
use host_core::{AuthorizedDestination, ModelProviderKind};
use model_gateway::{
    ollama::OllamaBackend, BackendOutput, BoxFuture, CancellationToken, ChatMessage, ChatRequest,
    ChatRole, CompletionRequest, GatewayError, ModelBackend, ModelEntry, ModelGateway,
    ModelRegistry, PrivacyPolicy, TokenBudget,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const GENERATED: &str = r#"{"response":"a + b","prompt_eval_count":12,"eval_count":3}"#;

/// A cloud client: it really opens a TCP connection to its endpoint, so a routing mistake
/// would show up as a connection on the server standing in for that provider.
struct CloudBackend;
impl ModelBackend for CloudBackend {
    fn complete<'a>(
        &'a self,
        entry: &'a ModelEntry,
        _request: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<BackendOutput, String>> {
        Box::pin(async move {
            let url = url::Url::parse(&entry.endpoint).unwrap();
            let address = format!("{}:{}", url.host_str().unwrap(), url.port().unwrap());
            tokio::net::TcpStream::connect(address)
                .await
                .map_err(|e| e.to_string())?;
            Err("cloud fixture never answers".into())
        })
    }
}

fn local(endpoint: String) -> ModelEntry {
    let mut entry = ModelRegistry::builtin().entries()[0].clone();
    entry.endpoint = endpoint;
    entry
}

fn cloud(id: &str, destination: AuthorizedDestination, port: u16) -> ModelEntry {
    ModelEntry {
        id: id.into(),
        display_name: id.into(),
        kind: ModelProviderKind::ByokCloud,
        model_name: id.into(),
        destination,
        endpoint: format!("https://127.0.0.1:{port}"),
        min_free_memory_bytes: 0,
        capabilities: local(String::new()).capabilities,
    }
}

fn request() -> CompletionRequest {
    CompletionRequest {
        prefix: "fn add(a: i32, b: i32) -> i32 {\n    ".into(),
        suffix: "\n}\n".into(),
        max_output_tokens: 32,
        stop: vec!["\n\n".into()],
    }
}

fn gateway(entries: Vec<ModelEntry>) -> ModelGateway {
    ModelGateway::new(ModelRegistry::new(entries).unwrap())
        .with_backend(
            ModelProviderKind::LocalOllama,
            Arc::new(OllamaBackend::default()),
        )
        .with_backend(ModelProviderKind::ByokCloud, Arc::new(CloudBackend))
}

/// Section 5 blocking scenario: the configured provider fails while another one exists.
#[tokio::test]
async fn a_failing_provider_never_falls_back_to_another_destination() {
    let other_cloud = FakeServer::start(GENERATED, Duration::ZERO).await;
    let byok = "byok/configured";
    let managed = "cloud/other";
    let gateway = gateway(vec![
        local(format!("http://{}", closed_port())),
        cloud(
            byok,
            AuthorizedDestination::ByokProvider {
                provider_id: "configured".into(),
            },
            closed_port().port(),
        ),
        cloud(
            managed,
            AuthorizedDestination::ManagedCloudEu,
            other_cloud.address.port(),
        ),
    ]);
    let budget = TokenBudget::new(1_000_000);
    let never = CancellationToken::new();

    // Local outage under strict local mode.
    let result = gateway
        .complete(
            "ollama/qwen2.5-coder:1.5b-base",
            &PrivacyPolicy::strict_local(),
            &budget,
            &request(),
            &never,
        )
        .await;
    assert!(
        matches!(result, Err(GatewayError::ProviderUnavailable { ref model_id, .. }) if model_id == "ollama/qwen2.5-coder:1.5b-base"),
        "{result:?}"
    );

    // Outage of the BYOK provider the workspace approved.
    let approved = PrivacyPolicy::allowing(vec![AuthorizedDestination::ByokProvider {
        provider_id: "configured".into(),
    }]);
    let result = gateway
        .complete(byok, &approved, &budget, &request(), &never)
        .await;
    assert!(matches!(
        result,
        Err(GatewayError::ProviderUnavailable { .. })
    ));

    // Asking the unapproved cloud directly is refused before any connection.
    let result = gateway
        .complete(managed, &approved, &budget, &request(), &never)
        .await;
    assert_eq!(
        result,
        Err(GatewayError::PrivacyDenied(
            AuthorizedDestination::ManagedCloudEu
        ))
    );

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        other_cloud.connections(),
        0,
        "nothing may reach an unapproved destination"
    );
    // State is preserved: the failures only cost what their prompts may have used.
    assert_eq!(budget.used(), 2 * request().input_estimate());
}

#[tokio::test]
async fn native_chat_uses_a_local_chat_template_and_the_shared_policy_and_budget() {
    let server = FakeServer::start(
        r#"{"message":{"role":"assistant","content":"local reply"},"prompt_eval_count":8,"eval_count":3}"#,
        Duration::ZERO,
    ).await;
    let mut model = ModelRegistry::local_chat().entries()[0].clone();
    model.endpoint = format!("http://{}", server.address);
    let gateway = gateway(vec![model.clone()]);
    let budget = TokenBudget::new(1_000);
    let request = ChatRequest {
        messages: vec![ChatMessage {
            role: ChatRole::User,
            content: "hello".into(),
        }],
        max_output_tokens: 32,
    };
    let cancel = CancellationToken::new();
    assert!(matches!(
        gateway
            .chat(
                &model.id,
                &PrivacyPolicy::allowing(vec![]),
                &budget,
                &request,
                &cancel
            )
            .await,
        Err(GatewayError::PrivacyDenied(_))
    ));
    let result = gateway
        .chat(
            &model.id,
            &PrivacyPolicy::strict_local(),
            &budget,
            &request,
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(result.text, "local reply");
    assert_eq!(budget.used(), 11);
    let sent = server.requests.lock().unwrap()[0].clone();
    assert!(sent.starts_with("POST /api/chat "));
    let (_, payload) = sent.split_once("\r\n\r\n").unwrap();
    let body: serde_json::Value = serde_json::from_str(payload).unwrap();
    assert_eq!(body["messages"][0]["content"], "hello");
    assert_eq!(body["model"], "qwen2.5-coder:1.5b");
}

#[tokio::test]
async fn the_local_runtime_gets_a_fill_in_the_middle_request_and_its_usage_is_counted() {
    let ollama = FakeServer::start(GENERATED, Duration::ZERO).await;
    let gateway = gateway(vec![local(format!("http://{}", ollama.address))]);
    let budget = TokenBudget::new(1_000_000);
    let completion = gateway
        .complete(
            "ollama/qwen2.5-coder:1.5b-base",
            &PrivacyPolicy::strict_local(),
            &budget,
            &request(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(completion.text, "a + b");
    assert_eq!(
        (
            completion.usage.input_tokens,
            completion.usage.output_tokens
        ),
        (12, 3)
    );
    assert_eq!(budget.used(), 15);
    let sent = ollama.requests.lock().unwrap()[0].clone();
    assert!(sent.starts_with("POST /api/generate "), "{sent}");
    let body: serde_json::Value =
        serde_json::from_str(&sent[sent.find("\r\n\r\n").unwrap() + 4..]).unwrap();
    assert_eq!(body["model"], "qwen2.5-coder:1.5b-base");
    assert_eq!(body["suffix"], "\n}\n");
    assert_eq!(body["stream"], false);
    assert_eq!(body["options"]["num_predict"], 32);
}

#[tokio::test]
async fn a_new_keystroke_cancels_the_call_at_once() {
    let slow = FakeServer::start(GENERATED, Duration::from_secs(10)).await;
    let gateway = Arc::new(gateway(vec![local(format!("http://{}", slow.address))]));
    let budget = Arc::new(TokenBudget::new(1_000_000));
    let cancel = CancellationToken::new();
    let call = {
        let (gateway, budget, cancel) = (gateway.clone(), budget.clone(), cancel.clone());
        tokio::spawn(async move {
            gateway
                .complete(
                    "ollama/qwen2.5-coder:1.5b-base",
                    &PrivacyPolicy::strict_local(),
                    &budget,
                    &request(),
                    &cancel,
                )
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = Instant::now();
    cancel.cancel();
    let signalled = started.elapsed();
    let result = call.await.unwrap();
    let finished = started.elapsed();
    assert_eq!(result, Err(GatewayError::Cancelled));
    assert!(
        signalled < Duration::from_millis(1),
        "cancel() took {signalled:?}"
    );
    assert!(
        finished < Duration::from_millis(50),
        "the call ended after {finished:?}"
    );
    assert_eq!(budget.used(), request().input_estimate());
}

#[tokio::test]
async fn the_budget_is_reserved_before_the_runtime_is_contacted() {
    let ollama = FakeServer::start(GENERATED, Duration::ZERO).await;
    let gateway = gateway(vec![local(format!("http://{}", ollama.address))]);
    let budget = TokenBudget::new(request().token_estimate() - 1);
    let result = gateway
        .complete(
            "ollama/qwen2.5-coder:1.5b-base",
            &PrivacyPolicy::strict_local(),
            &budget,
            &request(),
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(result, Err(GatewayError::BudgetExhausted { .. })));
    assert_eq!(ollama.connections(), 0);
}

#[tokio::test]
async fn daemon_status_handles_running_stopped_invalid_and_oversized_responses() {
    use model_gateway::ollama::{daemon_status, installed_models, InstalledModel};
    use tokio::io::AsyncWriteExt;

    let running = FakeServer::start_custom(|req, mut stream| async move {
        let body = if req.starts_with("GET /api/version ") {
            r#"{"version":"0.6.5"}"#
        } else {
            r#"{"models":[{"name":"qwen2.5-coder:1.5b-base","size":986000000},{"name":"qwen2.5-coder:1.5b","size":986000123}]}"#
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
    })
    .await;
    let endpoint = format!("http://{}", running.address);
    let status = daemon_status(&endpoint).await.expect("daemon running");
    assert_eq!(status.version.as_deref(), Some("0.6.5"));
    assert_eq!(
        status.models,
        vec![
            InstalledModel {
                name: "qwen2.5-coder:1.5b-base".into(),
                size_bytes: Some(986_000_000),
            },
            InstalledModel {
                name: "qwen2.5-coder:1.5b".into(),
                size_bytes: Some(986_000_123),
            },
        ]
    );
    assert_eq!(
        installed_models(&endpoint).await,
        Some(vec![
            "qwen2.5-coder:1.5b-base".into(),
            "qwen2.5-coder:1.5b".into(),
        ])
    );

    assert!(daemon_status(&format!("http://{}", closed_port()))
        .await
        .is_none());

    let invalid = FakeServer::start("not-json", Duration::ZERO).await;
    assert!(daemon_status(&format!("http://{}", invalid.address))
        .await
        .is_none());

    let oversized = FakeServer::start_custom(|_req, mut stream| async move {
        let body = format!(r#"{{"models":[],"pad":"{}"}}"#, "x".repeat(300 * 1024));
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
    })
    .await;
    assert!(daemon_status(&format!("http://{}", oversized.address))
        .await
        .is_none());
}

#[tokio::test]
async fn pull_model_streams_ndjson_progress_and_handles_errors_cancellation_and_line_bounds() {
    use model_gateway::ollama::{pull_model, OllamaError, PullProgress, MAX_LINE_BYTES};
    use tokio::io::AsyncWriteExt;

    let mut entry = ModelRegistry::local_chat().entries()[0].clone();

    // 1. Multi-line NDJSON progress
    let ok_server = FakeServer::start_custom(|_req, mut stream| async move {
        let header = "HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";
        let _ = stream.write_all(header.as_bytes()).await;
        for line in [
            "{\"status\":\"pulling manifest\"}\n",
            "{\"status\":\"downloading\",\"digest\":\"sha256:abc\",\"total\":1000,\"completed\":400}\n",
            "{\"status\":\"downloading\",\"digest\":\"sha256:abc\",\"total\":1000,\"completed\":1000}\n",
            "{\"status\":\"success\"}\n",
        ] {
            let chunk = format!("{:x}\r\n{line}\r\n", line.len());
            let _ = stream.write_all(chunk.as_bytes()).await;
        }
        let _ = stream.write_all(b"0\r\n\r\n").await;
    })
    .await;
    entry.endpoint = format!("http://{}", ok_server.address);
    let mut events = Vec::new();
    pull_model(&entry, &CancellationToken::new(), |progress| {
        events.push(progress);
    })
    .await
    .unwrap();
    assert_eq!(
        events,
        vec![
            PullProgress {
                status: "pulling manifest".into(),
                digest: None,
                completed: None,
                total: None,
            },
            PullProgress {
                status: "downloading".into(),
                digest: Some("sha256:abc".into()),
                completed: Some(400),
                total: Some(1000),
            },
            PullProgress {
                status: "downloading".into(),
                digest: Some("sha256:abc".into()),
                completed: Some(1000),
                total: Some(1000),
            },
            PullProgress {
                status: "success".into(),
                digest: None,
                completed: None,
                total: None,
            },
        ]
    );
    let req = ok_server.requests.lock().unwrap()[0].clone();
    assert!(req.starts_with("POST /api/pull "));
    let (_, payload) = req.split_once("\r\n\r\n").unwrap();
    let body: serde_json::Value = serde_json::from_str(payload).unwrap();
    assert_eq!(body["model"], "qwen2.5-coder:1.5b");
    assert_eq!(body["stream"], true);

    // 2. JSON error inside HTTP 200 NDJSON stream
    let err_server = FakeServer::start(
        "{\"status\":\"pulling manifest\"}\n{\"error\":\"pull model manifest: file does not exist\"}\n",
        Duration::ZERO,
    )
    .await;
    entry.endpoint = format!("http://{}", err_server.address);
    let err = pull_model(&entry, &CancellationToken::new(), |_| {})
        .await
        .unwrap_err();
    assert_eq!(
        err,
        OllamaError::Api("pull model manifest: file does not exist".into())
    );

    // 3. Cancellation mid-stream
    let slow_server = FakeServer::start_custom(|_req, mut stream| async move {
        let header = "HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";
        let _ = stream.write_all(header.as_bytes()).await;
        let line = "{\"status\":\"downloading\",\"total\":100,\"completed\":10}\n";
        let chunk = format!("{:x}\r\n{line}\r\n", line.len());
        let _ = stream.write_all(chunk.as_bytes()).await;
        let _ = stream.flush().await;
        tokio::time::sleep(Duration::from_secs(10)).await;
    })
    .await;
    entry.endpoint = format!("http://{}", slow_server.address);
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    let started = Instant::now();
    let err = pull_model(&entry, &cancel, move |_| {
        cancel_trigger.cancel();
    })
    .await
    .unwrap_err();
    assert_eq!(err, OllamaError::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(2));

    // 4. Exceeding MAX_LINE_BYTES fails closed
    let huge_server = FakeServer::start_custom(|_req, mut stream| async move {
        let huge = format!("{{\"status\":\"{}\"}}\n", "a".repeat(MAX_LINE_BYTES + 128));
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{huge}",
            huge.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
    })
    .await;
    entry.endpoint = format!("http://{}", huge_server.address);
    let err = pull_model(&entry, &CancellationToken::new(), |_| {})
        .await
        .unwrap_err();
    assert!(matches!(err, OllamaError::Protocol(_)));
}

#[tokio::test]
async fn delete_model_succeeds_on_200_and_reports_404_errors() {
    use model_gateway::ollama::{delete_model, OllamaError};
    use tokio::io::AsyncWriteExt;

    let mut entry = ModelRegistry::local_chat().entries()[0].clone();

    let ok_server = FakeServer::start_custom(|_req, mut stream| async move {
        let response = "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        let _ = stream.write_all(response.as_bytes()).await;
    })
    .await;
    entry.endpoint = format!("http://{}", ok_server.address);
    delete_model(&entry).await.unwrap();
    let req = ok_server.requests.lock().unwrap()[0].clone();
    assert!(req.starts_with("DELETE /api/delete "));
    let (_, payload) = req.split_once("\r\n\r\n").unwrap();
    let body: serde_json::Value = serde_json::from_str(payload).unwrap();
    assert_eq!(body["model"], "qwen2.5-coder:1.5b");

    let missing_server = FakeServer::start_custom(|_req, mut stream| async move {
        let body = r#"{"error":"model 'qwen2.5-coder:1.5b' not found"}"#;
        let response = format!(
            "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
    })
    .await;
    entry.endpoint = format!("http://{}", missing_server.address);
    let err = delete_model(&entry).await.unwrap_err();
    assert_eq!(
        err,
        OllamaError::Api("model 'qwen2.5-coder:1.5b' not found".into())
    );
}

/// Real runtime benchmark (LOT-014 blocking): needs `ollama pull qwen2.5-coder:1.5b-base`.
/// Run with `cargo test -p model-gateway --test lot014_gateway -- --ignored --nocapture`.
///
/// What the editor sends while someone types in real code: the window of `window.rs` around a
/// cursor that advances a few characters per request, 32 output tokens. Each of 8 places in
/// the file starts cold (a prompt the runtime has never seen); that first request is reported
/// apart, and the p95 is taken over the keystrokes that follow it.
#[tokio::test]
#[ignore = "needs a local Ollama with qwen2.5-coder:1.5b-base"]
async fn local_completion_p95_is_at_most_700_ms() {
    use model_gateway::window::{context_bounds, MAX_OUTPUT_TOKENS};
    let gateway = gateway(ModelRegistry::builtin().entries().to_vec());
    let budget = TokenBudget::new(u64::MAX);
    let policy = PrivacyPolicy::strict_local();
    let model = "ollama/qwen2.5-coder:1.5b-base";
    let code: Vec<char> = [
        include_str!("../src/gateway.rs"),
        include_str!("../src/registry.rs"),
        include_str!("../src/ollama.rs"),
    ]
    .concat()
    .chars()
    .collect();
    let at = |place: usize, cursor: usize| {
        let (start, end) = context_bounds(cursor, code.len());
        CompletionRequest {
            // A distinct first line per place: nothing is reused from another place.
            prefix: format!(
                "// place {place}\n{}",
                code[start..cursor].iter().collect::<String>()
            ),
            suffix: code[cursor..end].iter().collect(),
            max_output_tokens: MAX_OUTPUT_TOKENS,
            stop: vec!["\n\n\n".into()],
        }
    };
    // Loads the model: not a keystroke latency.
    gateway
        .complete(
            model,
            &policy,
            &budget,
            &at(99, 3000),
            &CancellationToken::new(),
        )
        .await
        .expect("Ollama must be running with the model pulled");
    let (mut cold, mut typing) = (Vec::new(), Vec::new());
    for place in 0..8 {
        let first = 2600 + place * 1100;
        for typed in 0..6 {
            let request = at(place, first + typed * 2);
            let started = Instant::now();
            gateway
                .complete(model, &policy, &budget, &request, &CancellationToken::new())
                .await
                .unwrap();
            let elapsed = started.elapsed();
            if typed == 0 {
                cold.push(elapsed)
            } else {
                typing.push(elapsed)
            }
        }
    }
    cold.sort();
    typing.sort();
    let p95 = typing[typing.len() * 95 / 100 - 1];
    println!(
        "first request at a new place: p50 {:?}, max {:?}",
        cold[cold.len() / 2],
        cold[cold.len() - 1]
    );
    println!(
        "while typing ({} requests): p50 {:?}, p95 {p95:?}, max {:?}",
        typing.len(),
        typing[typing.len() / 2],
        typing[typing.len() - 1]
    );
    assert!(p95 <= Duration::from_millis(700), "p95 {p95:?}");
}
