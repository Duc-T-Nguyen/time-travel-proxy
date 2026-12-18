mod api;
mod artifacts;
mod config;
mod db;
mod diff;
mod models;
mod proxy;

use std::sync::Arc;
use std::time::Duration;

use axum::routing::{any, get, post};
use axum::Router;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;
use tracing::{error, info};

use crate::artifacts::{now_ms, ArtifactStore};
use crate::config::ProxyConfig;
use crate::db::TraceDb;
use crate::models::PersistEvent;

pub struct AppState {
    pub config: ProxyConfig,
    pub db: TraceDb,
    pub artifacts: ArtifactStore,
    pub http_client: reqwest::Client,
    pub persist_tx: mpsc::Sender<PersistEvent>,
}

/// Bounded background persistence worker: executes all disk artifact writes and SQLite WAL
/// commits asynchronously so client SSE/HTTP streaming chunks are never blocked on I/O.
fn spawn_persistence_worker(
    mut rx: mpsc::Receiver<PersistEvent>,
    db: TraceDb,
    artifacts: ArtifactStore,
) {
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            let db_c = db.clone();
            let art_c = artifacts.clone();
            let res = tokio::task::spawn_blocking(move || match event {
                PersistEvent::EnsureRun {
                    run_id,
                    session_key,
                    started_at_ms,
                    tags_json,
                } => db_c
                    .ensure_run(&run_id, session_key.as_deref(), started_at_ms, &tags_json)
                    .map_err(|e| e.to_string()),
                PersistEvent::RecordStep {
                    step,
                    request_payload,
                    request_media_type,
                    response_payload,
                    response_media_type,
                    mark_run_status,
                } => {
                    let req_rec = art_c
                        .write_artifact(
                            &request_payload,
                            &request_media_type,
                            Some(&step.request_hash),
                        )
                        .map_err(|e| format!("write req artifact: {e}"))?;
                    db_c.upsert_artifact(&req_rec)
                        .map_err(|e| format!("upsert req artifact: {e}"))?;

                    if let (Some(resp_bytes), Some(ref resp_hash)) =
                        (response_payload, &step.response_hash)
                    {
                        let resp_rec = art_c
                            .write_artifact(&resp_bytes, &response_media_type, Some(resp_hash))
                            .map_err(|e| format!("write resp artifact: {e}"))?;
                        db_c.upsert_artifact(&resp_rec)
                            .map_err(|e| format!("upsert resp artifact: {e}"))?;
                    }

                    let status_ref = mark_run_status
                        .as_ref()
                        .map(|(st, err)| (st.as_str(), err.as_deref(), now_ms()));
                    db_c.insert_step_and_update_run(&step, status_ref)
                        .map_err(|e| format!("insert step: {e}"))
                }
            })
            .await;

            match res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => error!("Async persistence error: {e}"),
                Err(e) => error!("Persistence blocking task panicked: {e}"),
            }
        }
    });
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "time_travel_proxy=info,tower_http=info".into()),
        )
        .init();

    let config = ProxyConfig::from_env();
    let db = TraceDb::new(config.db_path.clone()).expect("failed to initialize SQLite WAL store");
    let artifacts = ArtifactStore::new(config.artifacts_dir.clone(), config.compress_threshold_bytes)
        .expect("failed to initialize artifact directory");

    let (persist_tx, persist_rx) = mpsc::channel::<PersistEvent>(config.write_queue_capacity);
    spawn_persistence_worker(persist_rx, db.clone(), artifacts.clone());

    let http_client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(32)
        .build()
        .expect("failed to build HTTP client");

    let state = Arc::new(AppState {
        config: config.clone(),
        db,
        artifacts,
        http_client,
        persist_tx,
    });

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let app = Router::new()
        // Control API
        .route("/api/v1/health", get(api::health_handler))
        .route("/api/v1/runs", get(api::list_runs_handler))
        .route("/api/v1/runs/:run_id", get(api::get_run_handler))
        .route("/api/v1/runs/:run_id/events", get(api::run_events_handler))
        .route("/api/v1/runs/:run_id/fork", post(api::fork_run_handler))
        .route("/api/v1/runs/:run_id/diff", get(api::diff_runs_handler))
        .route("/api/v1/artifacts/:artifact_hash", get(api::get_artifact_handler))
        // Streaming Passthrough & Capture Proxy routes
        .route("/proxy/*path", any(proxy::proxy_handler))
        .route("/v1/*path", any(proxy::proxy_handler))
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let listener = TcpListener::bind(&config.listen_addr)
        .await
        .expect("failed to bind listen address");

    info!(
        "Time-Travel Proxy listening on http://{} (db={}, artifacts={})",
        config.listen_addr,
        config.db_path.display(),
        config.artifacts_dir.display()
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            info!("Shutting down Time-Travel Proxy...");
        })
        .await
        .expect("server exited with error");
}
