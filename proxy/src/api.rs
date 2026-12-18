use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::Stream;
use serde::Deserialize;
use serde_json::json;
use tokio_stream::wrappers::IntervalStream;
use tokio_stream::StreamExt;
use tracing::{error, info};
use uuid::Uuid;

use crate::artifacts::now_ms;
use crate::diff::compute_run_diff;
use crate::models::{
    ForkAcceptedResponse, ForkRequest, RunDetailResponse, RunListResponse,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ListRunsQuery {
    #[serde(default = "default_limit")]
    pub limit: i64,
    pub cursor: Option<String>,
    pub status: Option<String>,
}

fn default_limit() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
pub struct DiffQuery {
    pub against: String,
}

pub async fn health_handler() -> impl IntoResponse {
    Json(json!({
        "status": "ok",
        "service": "time-travel-proxy"
    }))
}

pub async fn list_runs_handler(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ListRunsQuery>,
) -> Result<Json<RunListResponse>, (StatusCode, Json<serde_json::Value>)> {
    if let Some(ref st) = q.status {
        if !matches!(st.as_str(), "running" | "completed" | "failed" | "cancelled") {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid status filter" })),
            ));
        }
    }

    let db = state.db.clone();
    let status_owned = q.status.clone();
    let cursor_owned = q.cursor.clone();
    let limit = q.limit;

    let res = tokio::task::spawn_blocking(move || {
        db.list_runs(limit, cursor_owned.as_deref(), status_owned.as_deref())
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("task join error: {e}") })),
        )
    })?
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("db error: {e}") })),
        )
    })?;

    Ok(Json(RunListResponse {
        runs: res.0,
        next_cursor: res.1,
        total: res.2,
    }))
}

pub async fn get_run_handler(
    State(state): State<Arc<AppState>>,
    Path(run_id): Path<String>,
) -> Result<Json<RunDetailResponse>, (StatusCode, Json<serde_json::Value>)> {
    let db = state.db.clone();
    let rid = run_id.clone();

    let (run_opt, steps, assertions) = tokio::task::spawn_blocking(move || {
        let run = db.get_run(&rid)?;
        let steps = db.get_steps(&rid)?;
        let assertions = db.get_assertions(&rid)?;
        Ok::<_, rusqlite::Error>((run, steps, assertions))
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("task join error: {e}") })),
        )
    })?
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("db error: {e}") })),
        )
    })?;

    let Some(run) = run_opt else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("run '{run_id}' not found") })),
        ));
    };

    Ok(Json(RunDetailResponse {
        run,
        steps,
        assertions,
    }))
}

pub async fn get_artifact_handler(
    State(state): State<Arc<AppState>>,
    Path(artifact_hash): Path<String>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let db = state.db.clone();
    let store = state.artifacts.clone();
    let hash = artifact_hash.clone();

    let loaded = tokio::task::spawn_blocking(move || {
        let rec_opt = db.get_artifact(&hash).map_err(|e| e.to_string())?;
        let Some(rec) = rec_opt else {
            return Ok::<_, String>(None);
        };
        match store.read_artifact(&rec) {
            Ok(bytes) => Ok(Some((rec, bytes))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("artifact read error: {e}")),
        }
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("task join error: {e}") })),
        )
    })?
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e })),
        )
    })?;

    let Some((rec, bytes)) = loaded else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("artifact '{artifact_hash}' not found or pruned") })),
        ));
    };

    // Always serve reconstructed JSON cleanly when artifact body is valid JSON
    let content_type = if serde_json::from_slice::<serde_json::Value>(&bytes).is_ok() {
        "application/json"
    } else {
        rec.media_type.as_str()
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header("x-tt-artifact-media-type", rec.media_type)
        .header("x-tt-artifact-compressed", rec.is_compressed.to_string())
        .body(axum::body::Body::from(bytes))
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("response error: {e}") })),
            )
        })
}

pub async fn fork_run_handler(
    State(state): State<Arc<AppState>>,
    Path(parent_run_id): Path<String>,
    Json(req): Json<ForkRequest>,
) -> Result<(StatusCode, Json<ForkAcceptedResponse>), (StatusCode, Json<serde_json::Value>)> {
    if req.fork_at_step < 0 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "fork_at_step must be >= 0" })),
        ));
    }
    if req.prefix_policy != "reuse_recorded" {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "unsupported prefix_policy; expected 'reuse_recorded'" })),
        ));
    }

    let db = state.db.clone();
    let parent_id_clone = parent_run_id.clone();
    let parent_opt = tokio::task::spawn_blocking(move || db.get_run(&parent_id_clone))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("task join error: {e}") })),
            )
        })?
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("db error: {e}") })),
            )
        })?;

    let Some(parent_run) = parent_opt else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("parent run '{parent_run_id}' not found") })),
        ));
    };

    let forked_run_id = format!("fork_{}", Uuid::new_v4().simple());
    let tags_json = req
        .tags
        .as_ref()
        .and_then(|v| serde_json::to_string(v).ok())
        .unwrap_or_else(|| json!({ "forked_from": parent_run_id }).to_string());

    let db_create = state.db.clone();
    let fid_clone = forked_run_id.clone();
    let pid_clone = parent_run_id.clone();
    let sess_clone = parent_run.session_key.clone();
    let fork_step = req.fork_at_step;
    let started_ms = now_ms();

    tokio::task::spawn_blocking(move || {
        db_create.create_forked_run(
            &fid_clone,
            &pid_clone,
            fork_step,
            sess_clone.as_deref(),
            started_ms,
            &tags_json,
        )
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("task join error: {e}") })),
        )
    })?
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to create forked run: {e}") })),
        )
    })?;

    // Dispatch asynchronously to the Python Checkpoint Fork & Replay Runner
    let runner_url = format!(
        "{}/internal/replay",
        state.config.replay_runner_url.trim_end_matches('/')
    );
    let http_client = state.http_client.clone();
    let db_fallback = state.db.clone();
    let fid_async = forked_run_id.clone();
    let pid_async = parent_run_id.clone();

    let payload = json!({
        "forked_run_id": forked_run_id,
        "parent_run_id": parent_run_id,
        "fork_at_step": req.fork_at_step,
        "prefix_policy": req.prefix_policy,
        "mutations": req.mutations,
        "block_side_effects": req.block_side_effects,
        "allow_side_effect_steps": req.allow_side_effect_steps,
        "assertions": req.assertions,
    });

    tokio::spawn(async move {
        info!(
            "Dispatching fork replay {} (parent={}, step={}) to {}",
            fid_async, pid_async, req.fork_at_step, runner_url
        );
        match http_client.post(&runner_url).json(&payload).send().await {
            Ok(resp) if resp.status().is_success() => {
                info!("Replay runner finished fork {}", fid_async);
            }
            Ok(resp) => {
                let st = resp.status();
                let body = resp.text().await.unwrap_or_default();
                let msg = format!("Replay runner returned {st}: {body}");
                error!("{msg}");
                let _ = db_fallback.update_run_status(
                    &fid_async,
                    "failed",
                    Some(&msg),
                    Some(now_ms()),
                );
            }
            Err(err) => {
                let msg = format!("Failed reaching replay runner at {runner_url}: {err}");
                error!("{msg}");
                let _ = db_fallback.update_run_status(
                    &fid_async,
                    "failed",
                    Some(&msg),
                    Some(now_ms()),
                );
            }
        }
    });

    let resp = ForkAcceptedResponse {
        forked_run_id: forked_run_id.clone(),
        parent_run_id,
        forked_from_step: req.fork_at_step,
        status: "running".to_string(),
        status_url: format!("/api/v1/runs/{forked_run_id}"),
        events_url: format!("/api/v1/runs/{forked_run_id}/events"),
    };

    Ok((StatusCode::ACCEPTED, Json(resp)))
}

/// SSE status stream for live fork/replay updates in the inspector UI.
pub async fn run_events_handler(
    State(state): State<Arc<AppState>>,
    Path(run_id): Path<String>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let interval = IntervalStream::new(tokio::time::interval(Duration::from_millis(350)));
    let stream = interval.then(move |_| {
        let db = state.db.clone();
        let rid = run_id.clone();
        async move {
            let payload = tokio::task::spawn_blocking(move || {
                let run = db.get_run(&rid).ok().flatten();
                let steps = db.get_steps(&rid).unwrap_or_default();
                let assertions = db.get_assertions(&rid).unwrap_or_default();
                json!({
                    "run": run,
                    "step_count": steps.len(),
                    "assertion_count": assertions.len(),
                })
            })
            .await
            .unwrap_or_else(|_| json!({ "error": "poll failed" }));

            let data = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
            Ok::<Event, Infallible>(Event::default().event("run_update").data(data))
        }
    });

    Sse::new(stream).keep_alive(KeepAlive::default())
}

pub async fn diff_runs_handler(
    State(state): State<Arc<AppState>>,
    Path(run_id): Path<String>,
    Query(q): Query<DiffQuery>,
) -> Result<Json<crate::diff::RunDiffResponse>, (StatusCode, Json<serde_json::Value>)> {
    let db = state.db.clone();
    let store = state.artifacts.clone();
    let base_id = run_id.clone();
    let target_id = q.against.clone();

    let result = tokio::task::spawn_blocking(move || {
        let Some(base_run) = db.get_run(&base_id).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))? else {
            return Err((StatusCode::NOT_FOUND, format!("run '{base_id}' not found")));
        };
        let Some(target_run) = db.get_run(&target_id).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))? else {
            return Err((StatusCode::NOT_FOUND, format!("against run '{target_id}' not found")));
        };
        compute_run_diff(&db, &store, base_run, target_run)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("task join error: {e}") })),
        )
    })?;

    match result {
        Ok(diff) => Ok(Json(diff)),
        Err((code, msg)) => Err((code, Json(json!({ "error": msg })))),
    }
}
