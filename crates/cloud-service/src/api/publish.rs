//! HTTP adapter for the desktop's build upload and digest rollback.

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use host_core::publish::{PublishError, PublishResult, PublishUpload, RollbackRequest};

use crate::state::AppState;
use crate::tenant_mw::AuthenticatedTenant;

fn status_for(error: &PublishError) -> StatusCode {
    match error {
        PublishError::InvalidBundle(_) => StatusCode::BAD_REQUEST,
        PublishError::NotValidated | PublishError::SecretsDetected(_) => StatusCode::FORBIDDEN,
        PublishError::UnknownDigest(_) => StatusCode::NOT_FOUND,
        PublishError::Remote(_) => StatusCode::BAD_GATEWAY,
    }
}

pub async fn publish(
    State(state): State<AppState>,
    tenant: AuthenticatedTenant,
    Json(request): Json<PublishUpload>,
) -> Result<Json<PublishResult>, StatusCode> {
    run(state, tenant, move |service| service.publish(request)).await
}

pub async fn rollback(
    State(state): State<AppState>,
    tenant: AuthenticatedTenant,
    Json(request): Json<RollbackRequest>,
) -> Result<Json<PublishResult>, StatusCode> {
    run(state, tenant, move |service| service.rollback(&request)).await
}

async fn run(
    state: AppState,
    tenant: AuthenticatedTenant,
    promote: impl FnOnce(
            crate::publish_service::CloudStaticPublishService,
        ) -> Result<PublishResult, PublishError>
        + Send
        + 'static,
) -> Result<Json<PublishResult>, StatusCode> {
    if state.publish_tenant_id != Some(tenant.tenant_id) {
        return Err(StatusCode::FORBIDDEN);
    }
    let service = (state.publish_factory)(tenant.tenant_id, tenant.user_id);
    tokio::task::spawn_blocking(move || {
        // All operations on the configured production pointer use the same order as the ledger.
        let _guard = state
            .publish_lock
            .lock()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        promote(service).map(Json).map_err(|error| {
            tracing::warn!(%error, "cloud deployment request failed");
            status_for(&error)
        })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

pub async fn deployments(
    State(state): State<AppState>,
    tenant: AuthenticatedTenant,
) -> Result<Json<host_core::publish::CloudProject>, StatusCode> {
    use host_core::publish::{CloudProject, Deployment};
    if state.publish_tenant_id != Some(tenant.tenant_id) {
        return Err(StatusCode::FORBIDDEN);
    }
    let rows: Vec<(String, bool, i64)> = sqlx::query_as(
        "SELECT digest_blake3, status = 'active' AS active,
                (extract(epoch from created_at) * 1000)::bigint
         FROM publish_deployments WHERE tenant_id = $1
         ORDER BY active DESC, created_at DESC LIMIT 50",
    )
    .bind(tenant.tenant_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(CloudProject {
        project: state.pages_project,
        tenant: tenant.tenant_id.to_string(),
        deployments: rows
            .into_iter()
            .map(|(digest, active, created_ms)| Deployment {
                digest,
                active,
                created_ms,
            })
            .collect(),
    }))
}
