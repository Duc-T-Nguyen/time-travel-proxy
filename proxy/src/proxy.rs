use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri};
use bytes::Bytes;
use futures_util::Stream;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tracing::{error, warn};
use uuid::Uuid;

use crate::artifacts::{compute_canonical_hash, now_ms, redact_headers};
use crate::config::estimate_cost_usd;
use crate::models::{PersistEvent, StepRecord};
use crate::AppState;

/// Header names used to control Time-Travel Proxy tracing metadata.
pub const HDR_RUN_ID: &str = "x-tt-run-id";
pub const HDR_SESSION_KEY: &str = "x-tt-session-key";
pub const HDR_STEP_KIND: &str = "x-tt-step-kind";
pub const HDR_STEP_NAME: &str = "x-tt-step-name";
pub const HDR_PARENT_STEP_ID: &str = "x-tt-parent-step-id";
pub const HDR_SIDE_EFFECT: &str = "x-tt-side-effect";
pub const HDR_UPSTREAM: &str = "x-tt-upstream";
pub const HDR_FINISH_RUN: &str = "x-tt-finish-run";

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn headers_to_map(headers: &HeaderMap) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (k, v) in headers.iter() {
        if let Ok(val) = v.to_str() {
            map.insert(k.as_str().to_ascii_lowercase(), val.to_string());
        }
    }
    map
}

fn normalize_step_kind(raw: Option<String>, path: &str) -> String {
    if let Some(k) = raw {
        let lower = k.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "llm_call" | "tool_call" | "retriever" | "guardrail" | "custom"
        ) {
            return lower;
        }
    }
    if path.contains("chat/completions") || path.contains("messages") || path.contains("responses") {
        "llm_call".to_string()
    } else if path.contains("retriev") || path.contains("search") {
        "retriever".to_string()
    } else if path.contains("guardrail") || path.contains("moderate") {
        "guardrail".to_string()
    } else {
        "tool_call".to_string()
    }
}

fn parse_side_effect(raw: Option<String>) -> i64 {
    match raw.as_deref().map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("1") | Some("true") | Some("yes") => 1,
        _ => 0,
    }
}

fn resolve_target_url(default_upstream: &str, headers: &HeaderMap, uri: &Uri) -> String {
    let base = header_str(headers, HDR_UPSTREAM).unwrap_or_else(|| default_upstream.to_string());
    let base_trimmed = base.trim_end_matches('/');

    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");

    // Strip leading "/proxy" prefix when forwarding via /proxy/*
    let forwarded_pq = if let Some(stripped) = path_and_query.strip_prefix("/proxy") {
        if stripped.is_empty() {
            "/"
        } else {
            stripped
        }
    } else {
        path_and_query
    };

    format!("{base_trimmed}{forwarded_pq}")
}

/// Extracts model, input_tokens, and output_tokens from JSON or SSE response payloads.
pub fn extract_usage_and_model(
    req_json: Option<&Value>,
    resp_json: Option<&Value>,
) -> (Option<String>, i64, i64) {
    let model = resp_json
        .and_then(|v| v.get("model").and_then(|m| m.as_str()))
        .or_else(|| req_json.and_then(|v| v.get("model").and_then(|m| m.as_str())))
        .map(ToOwned::to_owned);

    let usage = resp_json.and_then(|v| v.get("usage"));
    let input_tokens = usage
        .and_then(|u| {
            u.get("prompt_tokens")
                .or_else(|| u.get("input_tokens"))
                .and_then(|x| x.as_i64())
        })
        .unwrap_or(0);

    let output_tokens = usage
        .and_then(|u| {
            u.get("completion_tokens")
                .or_else(|| u.get("output_tokens"))
                .and_then(|x| x.as_i64())
        })
        .unwrap_or(0);

    (model, input_tokens, output_tokens)
}

/// Reassembles raw SSE wire bytes into a structured JSON artifact (supporting partial streams).
pub fn reassemble_sse_payload(
    raw_bytes: &[u8],
    status_code: i64,
    redacted_resp_headers: &BTreeMap<String, String>,
    partial: bool,
    stream_error: Option<&str>,
) -> Value {
    let text = String::from_utf8_lossy(raw_bytes);
    let mut events: Vec<Value> = Vec::new();
    let mut reconstructed_text = String::new();
    let mut tool_calls_by_index: BTreeMap<usize, Value> = BTreeMap::new();
    let mut last_model: Option<String> = None;
    let mut final_usage: Option<Value> = None;
    let mut finish_reason: Option<String> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if !line.starts_with("data:") {
            continue;
        }
        let data = line.trim_start_matches("data:").trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        match serde_json::from_str::<Value>(data) {
            Ok(ev) => {
                if let Some(m) = ev.get("model").and_then(|v| v.as_str()) {
                    last_model = Some(m.to_string());
                }
                if let Some(u) = ev.get("usage").filter(|v| !v.is_null()) {
                    final_usage = Some(u.clone());
                }
                // OpenAI streaming delta format
                if let Some(choices) = ev.get("choices").and_then(|v| v.as_array()) {
                    if let Some(c0) = choices.first() {
                        if let Some(fr) = c0.get("finish_reason").and_then(|v| v.as_str()) {
                            finish_reason = Some(fr.to_string());
                        }
                        if let Some(delta) = c0.get("delta") {
                            if let Some(content) = delta.get("content").and_then(|v| v.as_str()) {
                                reconstructed_text.push_str(content);
                            }
                            if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                                for tc in tcs {
                                    let idx = tc
                                        .get("index")
                                        .and_then(|v| v.as_u64())
                                        .unwrap_or(0) as usize;
                                    let entry = tool_calls_by_index.entry(idx).or_insert_with(|| {
                                        json!({
                                            "id": tc.get("id").cloned().unwrap_or(Value::Null),
                                            "type": "function",
                                            "function": { "name": "", "arguments": "" }
                                        })
                                    });
                                    if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                                        entry["id"] = json!(id);
                                    }
                                    if let Some(func) = tc.get("function") {
                                        if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                                            if let Some(cur) = entry["function"]["name"].as_str() {
                                                let mut next = cur.to_string();
                                                next.push_str(name);
                                                entry["function"]["name"] = json!(next);
                                            }
                                        }
                                        if let Some(args) =
                                            func.get("arguments").and_then(|v| v.as_str())
                                        {
                                            if let Some(cur) = entry["function"]["arguments"].as_str() {
                                                let mut next = cur.to_string();
                                                next.push_str(args);
                                                entry["function"]["arguments"] = json!(next);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                // Anthropic streaming delta format
                if let Some(delta_text) = ev
                    .get("delta")
                    .and_then(|d| d.get("text"))
                    .and_then(|t| t.as_str())
                {
                    reconstructed_text.push_str(delta_text);
                }
                events.push(ev);
            }
            Err(_) => {
                events.push(json!({ "raw": data }));
            }
        }
    }

    let tool_calls: Vec<Value> = tool_calls_by_index.into_values().collect();
    let mut obj = json!({
        "status_code": status_code,
        "headers": redacted_resp_headers,
        "stream": true,
        "partial": partial,
        "model": last_model,
        "finish_reason": finish_reason,
        "reconstructed_text": reconstructed_text,
        "reconstructed_tool_calls": tool_calls,
        "usage": final_usage,
        "event_count": events.len(),
        "events": events,
    });
    if let Some(err) = stream_error {
        obj["stream_error"] = json!(err);
    }
    obj
}

struct CaptureMeta {
    tx: mpsc::Sender<PersistEvent>,
    step_id: String,
    run_id: String,
    step_index: i64,
    parent_step_id: Option<String>,
    kind: String,
    name: String,
    target_url: String,
    method: String,
    request_hash: String,
    request_payload: Vec<u8>,
    request_json: Option<Value>,
    status_code: i64,
    is_sse: bool,
    redacted_resp_headers: BTreeMap<String, String>,
    started_at_ms: i64,
    started_instant: Instant,
    is_side_effect: i64,
    finish_run_status: Option<String>,
}

/// Zero-stall streaming body wrapper that taps bytes in-memory while yielding chunks
/// directly to the client, and emits one bounded async PersistEvent on completion or Drop.
struct CapturingStream<S> {
    inner: S,
    meta: Option<CaptureMeta>,
    buffer: Vec<u8>,
    ttft_ms: Option<i64>,
    stream_error: Option<String>,
    completed_cleanly: bool,
}

impl<S> CapturingStream<S> {
    fn new(inner: S, meta: CaptureMeta) -> Self {
        Self {
            inner,
            meta: Some(meta),
            buffer: Vec::with_capacity(4096),
            ttft_ms: None,
            stream_error: None,
            completed_cleanly: false,
        }
    }

    fn emit_persist_event(&mut self) {
        let Some(meta) = self.meta.take() else {
            return;
        };

        let duration_ms = meta.started_instant.elapsed().as_millis() as i64;
        let partial = !self.completed_cleanly;
        let effective_err = if let Some(ref e) = self.stream_error {
            Some(e.clone())
        } else if partial {
            Some("Client disconnected before upstream stream completed".to_string())
        } else if meta.status_code >= 400 {
            Some(format!("Upstream returned HTTP {}", meta.status_code))
        } else {
            None
        };

        let (resp_value, resp_media_type) = if meta.is_sse {
            let reassembled = reassemble_sse_payload(
                &self.buffer,
                meta.status_code,
                &meta.redacted_resp_headers,
                partial,
                effective_err.as_deref(),
            );
            (reassembled, "text/event-stream".to_string())
        } else {
            let body_val = serde_json::from_slice::<Value>(&self.buffer).unwrap_or_else(|_| {
                Value::String(String::from_utf8_lossy(&self.buffer).into_owned())
            });
            let envelope = json!({
                "status_code": meta.status_code,
                "headers": meta.redacted_resp_headers,
                "stream": false,
                "partial": partial,
                "body": body_val,
            });
            (envelope, "application/json".to_string())
        };

        let resp_bytes = serde_json::to_vec(&resp_value).unwrap_or_else(|_| self.buffer.clone());
        let response_hash = compute_canonical_hash(&resp_bytes);

        let usage_target = if meta.is_sse {
            Some(&resp_value)
        } else {
            resp_value.get("body")
        };
        let (model, input_tokens, output_tokens) =
            extract_usage_and_model(meta.request_json.as_ref(), usage_target);
        let cost_usd = estimate_cost_usd(model.as_deref(), input_tokens, output_tokens);

        let step = StepRecord {
            step_id: meta.step_id,
            run_id: meta.run_id,
            step_index: meta.step_index,
            parent_step_id: meta.parent_step_id,
            kind: meta.kind,
            name: meta.name,
            target_url: meta.target_url,
            method: meta.method,
            request_hash: meta.request_hash,
            response_hash: Some(response_hash),
            replay_mode: "live".to_string(),
            status_code: Some(meta.status_code),
            started_at_ms: meta.started_at_ms,
            ttft_ms: self.ttft_ms,
            duration_ms: Some(duration_ms),
            input_tokens,
            output_tokens,
            cost_usd,
            is_side_effect: meta.is_side_effect,
            error_message: effective_err.clone(),
        };

        let mark_run_status = meta.finish_run_status.map(|st| (st, effective_err));

        let ev = PersistEvent::RecordStep {
            step,
            request_payload: meta.request_payload,
            request_media_type: "application/json".to_string(),
            response_payload: Some(resp_bytes),
            response_media_type: resp_media_type,
            mark_run_status,
        };

        // Never block streaming teardown on disk/SQLite writes
        if let Err(err) = meta.tx.try_send(ev) {
            warn!("Persist queue full or closed; dropping step trace event: {err}");
        }
    }
}

impl<S> Drop for CapturingStream<S> {
    fn drop(&mut self) {
        self.emit_persist_event();
    }
}

impl<S> Stream for CapturingStream<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(chunk))) => {
                if this.ttft_ms.is_none() && !chunk.is_empty() {
                    if let Some(ref meta) = this.meta {
                        this.ttft_ms = Some(meta.started_instant.elapsed().as_millis() as i64);
                    }
                }
                // Cap in-memory capture at 16 MiB to protect proxy memory under runaway streams
                if this.buffer.len() < 16 * 1024 * 1024 {
                    this.buffer.extend_from_slice(&chunk);
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(err))) => {
                this.stream_error = Some(format!("Upstream stream error: {err}"));
                this.completed_cleanly = false;
                this.emit_persist_event();
                Poll::Ready(Some(Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    err.to_string(),
                ))))
            }
            Poll::Ready(None) => {
                this.completed_cleanly = true;
                this.emit_persist_event();
                Poll::Ready(None)
            }
        }
    }
}

/// Core reverse proxy handler supporting both JSON and SSE streaming passthrough.
pub async fn proxy_handler(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Response<Body>, (StatusCode, String)> {
    let started_instant = Instant::now();
    let started_at_ms = now_ms();

    let method = req.method().clone();
    let uri = req.uri().clone();
    let req_headers = req.headers().clone();

    let run_id =
        header_str(&req_headers, HDR_RUN_ID).unwrap_or_else(|| format!("run_{}", Uuid::new_v4().simple()));
    let session_key = header_str(&req_headers, HDR_SESSION_KEY);
    let step_kind = normalize_step_kind(header_str(&req_headers, HDR_STEP_KIND), uri.path());
    let step_name = header_str(&req_headers, HDR_STEP_NAME)
        .unwrap_or_else(|| format!("{} {}", method.as_str(), uri.path()));
    let parent_step_id = header_str(&req_headers, HDR_PARENT_STEP_ID);
    let is_side_effect = parse_side_effect(header_str(&req_headers, HDR_SIDE_EFFECT));
    let finish_run_status = header_str(&req_headers, HDR_FINISH_RUN).and_then(|v| {
        let lower = v.to_ascii_lowercase();
        if matches!(lower.as_str(), "completed" | "failed" | "cancelled") {
            Some(lower)
        } else {
            None
        }
    });

    // Atomically allocate step_index at request arrival time (independent of completion time)
    let step_index = state
        .db
        .allocate_step_index(&run_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("step index alloc error: {e}")))?;

    let step_id = format!("step_{}", Uuid::new_v4().simple());
    let target_url = resolve_target_url(&state.config.default_upstream_url, &req_headers, &uri);

    // Ensure run row exists asynchronously
    let _ = state.persist_tx.try_send(PersistEvent::EnsureRun {
        run_id: run_id.clone(),
        session_key,
        started_at_ms,
        tags_json: "{}".to_string(),
    });

    // Read request body (capped at 16 MiB)
    let body_bytes = axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("failed reading request body: {e}")))?;

    // Build redacted request envelope for canonical hashing and artifact persistence
    let redacted_req_headers = redact_headers(&headers_to_map(&req_headers));
    let req_body_json = serde_json::from_slice::<Value>(&body_bytes).ok();
    let request_envelope = json!({
        "method": method.as_str(),
        "url": target_url,
        "headers": redacted_req_headers,
        "body": req_body_json.clone().unwrap_or_else(|| {
            if body_bytes.is_empty() {
                Value::Null
            } else {
                Value::String(String::from_utf8_lossy(&body_bytes).into_owned())
            }
        }),
    });
    let request_payload = serde_json::to_vec(&request_envelope).unwrap_or_default();
    let request_hash = compute_canonical_hash(&request_payload);

    // Build upstream request forwarding headers (excluding hop-by-hop and internal X-TT-* headers)
    let reqwest_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::POST);
    let mut upstream_builder = state.http_client.request(reqwest_method, &target_url);

    for (k, v) in req_headers.iter() {
        let name = k.as_str().to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "host" | "connection" | "content-length" | "transfer-encoding"
        ) || name.starts_with("x-tt-")
        {
            continue;
        }
        upstream_builder = upstream_builder.header(k.as_str(), v.as_bytes());
    }

    if !body_bytes.is_empty() || matches!(method, Method::POST | Method::PUT | Method::PATCH) {
        upstream_builder = upstream_builder.body(body_bytes);
    }

    let upstream_resp = match upstream_builder.send().await {
        Ok(resp) => resp,
        Err(err) => {
            error!("Upstream request failed ({target_url}): {err}");
            let duration_ms = started_instant.elapsed().as_millis() as i64;
            let err_msg = format!("Upstream connection error: {err}");
            let step = StepRecord {
                step_id: step_id.clone(),
                run_id: run_id.clone(),
                step_index,
                parent_step_id,
                kind: step_kind,
                name: step_name,
                target_url,
                method: method.as_str().to_string(),
                request_hash,
                response_hash: None,
                replay_mode: "live".to_string(),
                status_code: Some(502),
                started_at_ms,
                ttft_ms: None,
                duration_ms: Some(duration_ms),
                input_tokens: 0,
                output_tokens: 0,
                cost_usd: 0.0,
                is_side_effect,
                error_message: Some(err_msg.clone()),
            };
            let _ = state.persist_tx.try_send(PersistEvent::RecordStep {
                step,
                request_payload,
                request_media_type: "application/json".to_string(),
                response_payload: None,
                response_media_type: "application/json".to_string(),
                mark_run_status: finish_run_status.map(|st| (st, Some(err_msg.clone()))),
            });
            return Err((StatusCode::BAD_GATEWAY, err_msg));
        }
    };

    let status = StatusCode::from_u16(upstream_resp.status().as_u16())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);

    let mut client_headers = HeaderMap::new();
    let mut raw_resp_headers = BTreeMap::new();
    for (k, v) in upstream_resp.headers().iter() {
        let lower = k.as_str().to_ascii_lowercase();
        if let Ok(s) = v.to_str() {
            raw_resp_headers.insert(lower.clone(), s.to_string());
        }
        if matches!(
            lower.as_str(),
            "connection" | "transfer-encoding" | "keep-alive" | "content-length"
        ) {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(k.as_str().as_bytes()),
            HeaderValue::from_bytes(v.as_bytes()),
        ) {
            client_headers.append(hn, hv);
        }
    }

    let is_sse = raw_resp_headers
        .get("content-type")
        .map(|ct| ct.to_ascii_lowercase().contains("text/event-stream"))
        .unwrap_or(false);

    if let Ok(v) = HeaderValue::from_str(&run_id) {
        client_headers.insert(HeaderName::from_static("x-tt-run-id"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&step_id) {
        client_headers.insert(HeaderName::from_static("x-tt-step-id"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&step_index.to_string()) {
        client_headers.insert(HeaderName::from_static("x-tt-step-index"), v);
    }

    let meta = CaptureMeta {
        tx: state.persist_tx.clone(),
        step_id,
        run_id,
        step_index,
        parent_step_id,
        kind: step_kind,
        name: step_name,
        target_url,
        method: method.as_str().to_string(),
        request_hash,
        request_payload,
        request_json: req_body_json,
        status_code: status.as_u16() as i64,
        is_sse,
        redacted_resp_headers: redact_headers(&raw_resp_headers),
        started_at_ms,
        started_instant,
        is_side_effect,
        finish_run_status,
    };

    let capture_stream = CapturingStream::new(upstream_resp.bytes_stream(), meta);
    let mut resp_builder = Response::builder().status(status);
    if let Some(headers_mut) = resp_builder.headers_mut() {
        *headers_mut = client_headers;
    }

    resp_builder
        .body(Body::from_stream(capture_stream))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("response build error: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reassemble_partial_sse_stream() {
        let raw = concat!(
            "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o-mini\",\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
            "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o-mini\",\"choices\":[{\"delta\":{\"content\":\"world\"}}]}\n\n"
        );
        let headers = BTreeMap::new();
        let out = reassemble_sse_payload(
            raw.as_bytes(),
            200,
            &headers,
            true,
            Some("Upstream stream error: connection reset"),
        );
        assert_eq!(out["reconstructed_text"], "Hello world");
        assert_eq!(out["partial"], true);
        assert_eq!(out["event_count"], 2);
        assert_eq!(out["stream_error"], "Upstream stream error: connection reset");
    }
}
