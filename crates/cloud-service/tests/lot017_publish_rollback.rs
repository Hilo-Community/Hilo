//! Exercise the real desktop HTTP client and Axum routes without external storage.
//! With --include-ignored and DATABASE_URL, also verify tenant sessions and the Postgres deployment ledger.

mod common;

use std::path::Path;
use std::sync::Arc;

use axum::{Extension, Router};
use cloud_service::publish_service::fakes::{FakeArtifactStore, FakePagesPublisher};
use cloud_service::state::{AppState, LedgerFactory};
use cloud_service::tenant_mw::AuthenticatedTenant;
use host_core::contracts::{
    Evidence, ExecutedCommandRecord, HiloValidationState, PreviewRuntimeReport,
    QualityDiagnosticsSummary,
};
use host_core::publish::{
    PublishClient, PublishError, PublishRequest, RollbackRequest, StaticPublishService,
};
use uuid::Uuid;

fn evidence(request: &PublishRequest) -> Evidence {
    Evidence {
        schema_version: 1,
        evidence_id: "ev-http".into(),
        task_id: request.task_id.clone(),
        tested_snapshot_hash: request.tested_snapshot_hash.clone(),
        checkpoint_ref: request.checkpoint_ref.clone(),
        commands: vec![ExecutedCommandRecord {
            command: "pnpm".into(),
            args: vec!["build".into()],
            exit_code: 0,
            duration_ms: 1,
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
        verdict: HiloValidationState::ValidatedGreen,
    }
}

fn request(dir: &Path) -> PublishRequest {
    PublishRequest {
        task_id: "judge-local-desktop-task".into(),
        checkpoint_ref: "refs/hilo/checkpoints/judge-local/1".into(),
        dist_root: dir.to_path_buf(),
        tested_snapshot_hash: blake3::hash(b"source snapshot").to_hex().to_string(),
    }
}

async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, server)
}

#[tokio::test]
async fn desktop_client_uploads_bytes_and_rejects_bad_bundles_over_http() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused@localhost/unused")
        .unwrap();
    let tenant_id = Uuid::new_v4();
    let state = common::fake_app_state(pool).with_publish_tenant(Some(tenant_id));
    // Session extraction is exercised by the Postgres test below; inject the result here.
    let app = Router::new()
        .route(
            "/v1/publish",
            axum::routing::post(cloud_service::api::publish::publish),
        )
        .route(
            "/v1/rollback",
            axum::routing::post(cloud_service::api::publish::rollback),
        )
        .layer(Extension(AuthenticatedTenant {
            tenant_id,
            user_id: Uuid::new_v4(),
        }))
        .with_state(state);
    let (url, server) = serve(app).await;
    tokio::task::spawn_blocking(move || {
        let client = PublishClient::new(url).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let asset = [0, 0xff, 0x80, 5];
        std::fs::create_dir(dir.path().join("assets")).unwrap();
        std::fs::write(dir.path().join("assets/blob.bin"), asset).unwrap();
        let req = request(dir.path());
        let evidence = evidence(&req);
        let first = client.publish(&req, &evidence).unwrap();
        let uploaded = host_core::publish::PublishUpload::from_directory(&req, &evidence).unwrap();
        assert_eq!(first.digest_blake3, uploaded.artifact_digest);
        assert_eq!(uploaded.verify().unwrap()["assets/blob.bin"], asset);

        std::fs::write(dir.path().join("index.html"), "<h1>v2</h1>").unwrap();
        let second = client.publish(&req, &evidence).unwrap();
        assert_ne!(first.digest_blake3, second.digest_blake3);

        let mut tampered = host_core::publish::PublishUpload::from_directory(&req, &evidence).unwrap();
        tampered.files.insert("index.html".into(), "dGFtcGVyZWQ=".into());
        assert!(matches!(client.upload(&tampered), Err(PublishError::Remote(error)) if error.starts_with("400")));

        std::fs::write(dir.path().join(".env"), "UNSAFE=example").unwrap();
        assert!(matches!(client.publish(&req, &evidence), Err(PublishError::Remote(error)) if error.starts_with("403")));

        let rollback = client.rollback(&RollbackRequest { target_digest: first.digest_blake3.clone() }).unwrap();
        assert_eq!(rollback.digest_blake3, first.digest_blake3);
    }).await.unwrap();
    server.abort();
}

#[tokio::test]
#[ignore = "requires PostgreSQL (pnpm test:lot017)"]
async fn desktop_task_id_is_persisted_under_a_cloud_task_and_can_roll_back() {
    let pool = common::connect().await;
    let (tenant_id, user_id, token) = common::seed_session(&pool).await;
    let ledger_pool = pool.clone();
    let handle = tokio::runtime::Handle::current();
    let factory: Arc<LedgerFactory> = Arc::new(move |tenant, user| {
        Box::new(cloud_service::db::PostgresDeploymentLedger::new(
            ledger_pool.clone(),
            handle.clone(),
            tenant,
            user,
        ))
    });
    let state = AppState::new(
        pool.clone(),
        Arc::new(FakeArtifactStore::default()),
        Arc::new(FakePagesPublisher::default()),
        factory,
    );
    let (url, server) = serve(cloud_service::api::protected_router(
        state.with_publish_tenant(Some(tenant_id)),
    ))
    .await;
    let first = tokio::task::spawn_blocking(move || {
        let client = PublishClient::new(url).unwrap().with_bearer_token(token);
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.html");
        let req = request(dir.path());
        let evidence = evidence(&req);
        std::fs::write(&index, "<h1>v1</h1>").unwrap();
        let first = client.publish(&req, &evidence).unwrap();
        std::fs::write(&index, "<h1>v2</h1>").unwrap();
        client.publish(&req, &evidence).unwrap();
        client
            .rollback(&RollbackRequest {
                target_digest: first.digest_blake3.clone(),
            })
            .unwrap();
        let project = client.project().unwrap();
        assert_eq!(project.tenant, tenant_id.to_string());
        assert_eq!(project.deployments.len(), 2);
        assert!(project.deployments[0].active);
        assert_eq!(project.deployments[0].digest, first.digest_blake3);
        assert!(!project.deployments[1].active);
        first
    })
    .await
    .unwrap();
    let recorded: (String, Uuid) = sqlx::query_as(
        "SELECT d.digest_blake3, t.created_by FROM publish_deployments d
         JOIN tasks t ON t.id = d.task_id AND t.tenant_id = d.tenant_id
         WHERE d.tenant_id = $1 AND d.status = 'active'",
    )
    .bind(tenant_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(recorded, (first.digest_blake3, user_id));
    server.abort();
}
