//! Run `pnpm test:lot017` for a disposable Postgres instance. With an existing test
//! database, set DATABASE_URL and pass --include-ignored to the LOT-017 test binaries.

use std::sync::Arc;

use cloud_service::publish_service::fakes::{
    FakeArtifactStore, FakeDeploymentLedger, FakePagesPublisher,
};
use cloud_service::publish_service::{ArtifactStore, PagesPublisher};
use cloud_service::state::{AppState, LedgerFactory};
use sqlx::PgPool;
use uuid::Uuid;

pub async fn connect() -> PgPool {
    let url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .expect("LOT-017 requires DATABASE_URL pointing to a test database. Run pnpm test:lot017 to start one.");
    cloud_service::db::connect(&url)
        .await
        .expect("connect + migrate")
}

/// Inserts a tenant, user and session directly (bypassing the OIDC flow, which needs a real
/// issuer) and returns `(tenant_id, user_id, bearer_token)`.
pub async fn seed_session(pool: &PgPool) -> (Uuid, Uuid, String) {
    let tenant_id = Uuid::new_v4();
    let user_id = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, name) VALUES ($1, $2)")
        .bind(tenant_id)
        .bind("test-tenant")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO users (id, tenant_id, oidc_subject, oidc_issuer) VALUES ($1, $2, $3, $4)",
    )
    .bind(user_id)
    .bind(tenant_id)
    .bind(user_id.to_string())
    .bind("test-issuer")
    .execute(pool)
    .await
    .unwrap();
    let token = Uuid::new_v4().to_string();
    let token_blake3 = blake3::hash(token.as_bytes()).to_hex().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, user_id, tenant_id, token_blake3, expires_at)
         VALUES ($1, $2, $3, $4, now() + interval '1 hour')",
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(tenant_id)
    .bind(&token_blake3)
    .execute(pool)
    .await
    .unwrap();
    (tenant_id, user_id, token)
}

/// An `AppState` whose publish pipeline is entirely in-memory fakes — enough for the SSE/tenant
/// tests, which don't exercise `publish_service.rs` itself (that has its own thorough unit tests
/// in `src/publish_service.rs`).
pub fn fake_app_state(pool: PgPool) -> AppState {
    let artifacts: Arc<dyn ArtifactStore> = Arc::new(FakeArtifactStore::default());
    let pages: Arc<dyn PagesPublisher> = Arc::new(FakePagesPublisher::default());
    let ledger = Arc::new(FakeDeploymentLedger::default());
    let ledger_factory: Arc<LedgerFactory> = Arc::new(move |_, _| Box::new(Arc::clone(&ledger)));
    AppState::new(pool, artifacts, pages, ledger_factory)
}
