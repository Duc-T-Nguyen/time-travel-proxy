"""Checkpoint Fork & Replay Engine.

- Reuses prefix steps (`step_index < fork_at_step`) from recorded artifacts without calling upstream.
- Applies RFC 6902 request JSON patches and mock response overrides on targeted steps.
- Propagates updated earlier tool responses into downstream LLM message contexts.
- Enforces `block_side_effects: true` by default for unmocked steps with `is_side_effect = 1`.
- Evaluates `replay_assertions` and updates forked run aggregates.
"""

from __future__ import annotations

import copy
import json
import time
import urllib.error
import urllib.request
import uuid
from typing import Any

from replay_engine.assertions import evaluate_assertion
from replay_engine.json_patch import apply_json_patch
from replay_engine.storage import (
    TraceStorage,
    estimate_cost_usd,
    now_ms,
    redact_headers,
)


def _reassemble_sse(
    raw_bytes: bytes,
    status_code: int,
    headers: dict[str, str],
    partial: bool = False,
    stream_error: str | None = None,
) -> dict[str, Any]:
    text = raw_bytes.decode("utf-8", errors="replace")
    events: list[Any] = []
    reconstructed_text_parts: list[str] = []
    tool_calls_by_idx: dict[int, dict[str, Any]] = {}
    last_model: str | None = None
    final_usage: dict[str, Any] | None = None
    finish_reason: str | None = None

    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line.startswith("data:"):
            continue
        data = line[5:].strip()
        if not data or data == "[DONE]":
            continue
        try:
            ev = json.loads(data)
        except Exception:
            events.append({"raw": data})
            continue

        if isinstance(ev, dict):
            if ev.get("model"):
                last_model = ev["model"]
            if ev.get("usage"):
                final_usage = ev["usage"]
            choices = ev.get("choices") or []
            if choices and isinstance(choices[0], dict):
                c0 = choices[0]
                if c0.get("finish_reason"):
                    finish_reason = c0["finish_reason"]
                delta = c0.get("delta") or {}
                if isinstance(delta.get("content"), str):
                    reconstructed_text_parts.append(delta["content"])
                for tc in delta.get("tool_calls") or []:
                    idx = int(tc.get("index", 0))
                    entry = tool_calls_by_idx.setdefault(
                        idx,
                        {
                            "id": tc.get("id"),
                            "type": "function",
                            "function": {"name": "", "arguments": ""},
                        },
                    )
                    if tc.get("id"):
                        entry["id"] = tc["id"]
                    fn = tc.get("function") or {}
                    if fn.get("name"):
                        entry["function"]["name"] += fn["name"]
                    if fn.get("arguments"):
                        entry["function"]["arguments"] += fn["arguments"]
            events.append(ev)

    out: dict[str, Any] = {
        "status_code": status_code,
        "headers": headers,
        "stream": True,
        "partial": partial,
        "model": last_model,
        "finish_reason": finish_reason,
        "reconstructed_text": "".join(reconstructed_text_parts),
        "reconstructed_tool_calls": [tool_calls_by_idx[k] for k in sorted(tool_calls_by_idx)],
        "usage": final_usage,
        "event_count": len(events),
        "events": events,
    }
    if stream_error:
        out["stream_error"] = stream_error
    return out


def _extract_usage(req_body: Any, resp_envelope: dict[str, Any]) -> tuple[str | None, int, int]:
    model = None
    usage = None
    if resp_envelope.get("stream"):
        model = resp_envelope.get("model")
        usage = resp_envelope.get("usage")
    else:
        body = resp_envelope.get("body")
        if isinstance(body, dict):
            model = body.get("model")
            usage = body.get("usage")

    if not model and isinstance(req_body, dict):
        model = req_body.get("model")

    if isinstance(usage, dict):
        in_tok = int(usage.get("prompt_tokens") or usage.get("input_tokens") or 0)
        out_tok = int(usage.get("completion_tokens") or usage.get("output_tokens") or 0)
    else:
        in_tok, out_tok = 0, 0
    return model, in_tok, out_tok


def _apply_step_request_patch(envelope: dict[str, Any], patch_ops: list[dict[str, Any]]) -> dict[str, Any]:
    """Applies RFC 6902 patch either to the request envelope or directly to envelope['body']."""
    envelope_roots = ("/body", "/headers", "/method", "/url")
    targets_envelope = any(
        isinstance(op.get("path"), str)
        and any(op["path"] == root or op["path"].startswith(root + "/") for root in envelope_roots)
        for op in patch_ops
    )
    if targets_envelope:
        return apply_json_patch(envelope, patch_ops)

    updated = copy.deepcopy(envelope)
    body = updated.get("body")
    if not isinstance(body, (dict, list)):
        body = {}
    updated["body"] = apply_json_patch(body, patch_ops)
    return updated


def _propagate_tool_updates(
    req_envelope: dict[str, Any],
    updated_tool_outputs: dict[str, Any],
) -> dict[str, Any]:
    """Updates downstream LLM tool messages when an earlier tool step was mutated/mocked."""
    if not updated_tool_outputs:
        return req_envelope
    body = req_envelope.get("body")
    if not isinstance(body, dict) or not isinstance(body.get("messages"), list):
        return req_envelope

    updated = copy.deepcopy(req_envelope)
    for msg in updated["body"]["messages"]:
        if not isinstance(msg, dict):
            continue
        if msg.get("role") == "tool" and msg.get("name") in updated_tool_outputs:
            new_output = updated_tool_outputs[msg["name"]]
            msg["content"] = (
                new_output if isinstance(new_output, str) else json.dumps(new_output, ensure_ascii=False)
            )
    return updated


def _execute_http_step(
    *,
    method: str,
    target_url: str,
    req_envelope: dict[str, Any],
    timeout_s: float = 30.0,
) -> tuple[int, dict[str, Any], str, int | None, int, str | None]:
    """Executes a live downstream HTTP/SSE step and returns captured envelope + metrics."""
    req_body = req_envelope.get("body")
    headers = {}
    for k, v in (req_envelope.get("headers") or {}).items():
        lk = k.lower()
        if lk in ("host", "content-length", "transfer-encoding", "connection") or v == "[REDACTED]":
            continue
        headers[k] = v

    data_bytes: bytes | None = None
    if req_body is not None:
        if isinstance(req_body, (dict, list)):
            data_bytes = json.dumps(req_body).encode("utf-8")
            headers.setdefault("content-type", "application/json")
        elif isinstance(req_body, str):
            data_bytes = req_body.encode("utf-8")

    request = urllib.request.Request(
        url=target_url,
        data=data_bytes,
        headers=headers,
        method=method.upper(),
    )

    t0 = time.perf_counter()
    ttft_ms: int | None = None
    chunks: list[bytes] = []
    status_code = 502
    resp_headers: dict[str, str] = {}
    err_msg: str | None = None
    partial = False

    try:
        with urllib.request.urlopen(request, timeout=timeout_s) as resp:
            status_code = resp.status
            resp_headers = redact_headers({k: v for k, v in resp.headers.items()})
            while True:
                chunk = resp.read(1024)
                if not chunk:
                    break
                if ttft_ms is None:
                    ttft_ms = int((time.perf_counter() - t0) * 1000)
                chunks.append(chunk)
    except urllib.error.HTTPError as exc:
        status_code = exc.code
        resp_headers = redact_headers({k: v for k, v in exc.headers.items()}) if exc.headers else {}
        body_err = exc.read()
        if body_err:
            chunks.append(body_err)
        err_msg = f"Upstream returned HTTP {status_code}"
    except Exception as exc:
        partial = True
        err_msg = f"Replay upstream error: {exc}"
        duration_ms = int((time.perf_counter() - t0) * 1000)
        envelope = {
            "status_code": 502,
            "headers": resp_headers,
            "stream": False,
            "partial": True,
            "body": {"error": err_msg},
        }
        return 502, envelope, "application/json", ttft_ms, duration_ms, err_msg

    duration_ms = int((time.perf_counter() - t0) * 1000)
    raw = b"".join(chunks)
    is_sse = "text/event-stream" in resp_headers.get("content-type", "").lower()

    if is_sse:
        envelope = _reassemble_sse(raw, status_code, resp_headers, partial=partial, stream_error=err_msg)
        media_type = "text/event-stream"
    else:
        try:
            parsed = json.loads(raw.decode("utf-8")) if raw else None
        except Exception:
            parsed = raw.decode("utf-8", errors="replace")
        envelope = {
            "status_code": status_code,
            "headers": resp_headers,
            "stream": False,
            "partial": partial,
            "body": parsed,
        }
        media_type = "application/json"

    if status_code >= 400 and not err_msg:
        err_msg = f"Upstream returned HTTP {status_code}"

    return status_code, envelope, media_type, ttft_ms, duration_ms, err_msg


class ReplayEngine:
    def __init__(self, storage: TraceStorage, http_executor: Any = None) -> None:
        self.storage = storage
        self.http_executor = http_executor or _execute_http_step

    def execute_fork(self, spec: dict[str, Any]) -> dict[str, Any]:
        parent_run_id = spec["parent_run_id"]
        fork_at_step = int(spec["fork_at_step"])
        prefix_policy = spec.get("prefix_policy", "reuse_recorded")
        block_side_effects = bool(spec.get("block_side_effects", True))
        allow_side_effect_steps = set(int(x) for x in spec.get("allow_side_effect_steps", []))
        mutations_list = spec.get("mutations", [])
        assertions_list = spec.get("assertions", [])
        forked_run_id = spec.get("forked_run_id") or f"fork_{uuid.uuid4().hex}"

        parent_run = self.storage.get_run(parent_run_id)
        if not parent_run:
            raise ValueError(f"Parent run '{parent_run_id}' not found")
        if prefix_policy != "reuse_recorded":
            raise ValueError(f"Unsupported prefix_policy: {prefix_policy!r}")

        parent_steps = self.storage.get_steps(parent_run_id)
        self.storage.ensure_run(
            forked_run_id,
            parent_run_id=parent_run_id,
            forked_from_step=fork_at_step,
            session_key=parent_run.get("session_key"),
            status="running",
            tags=spec.get("tags") or {"forked_from": parent_run_id},
        )

        mutations_by_step: dict[int, dict[str, Any]] = {
            int(m["step_index"]): m for m in mutations_list
        }

        replayed_steps: list[dict[str, Any]] = []
        step_artifacts: dict[int, tuple[Any, Any]] = {}
        updated_tool_outputs: dict[str, Any] = {}
        had_upstream_failure = False
        failure_summary: str | None = None

        for orig in parent_steps:
            idx = int(orig["step_index"])
            orig_req = self.storage.read_artifact_json(orig["request_hash"])
            orig_resp = self.storage.read_artifact_json(orig["response_hash"])

            # 1. Prefix reuse: step_index < fork_at_step (zero upstream calls)
            if idx < fork_at_step:
                step_row = {
                    "step_id": f"step_{uuid.uuid4().hex}",
                    "run_id": forked_run_id,
                    "step_index": idx,
                    "parent_step_id": orig["step_id"],
                    "kind": orig["kind"],
                    "name": orig["name"],
                    "target_url": orig["target_url"],
                    "method": orig["method"],
                    "request_hash": orig["request_hash"],
                    "response_hash": orig["response_hash"],
                    "replay_mode": "cached_artifact",
                    "status_code": orig["status_code"],
                    "started_at_ms": now_ms(),
                    "ttft_ms": orig["ttft_ms"],
                    "duration_ms": orig["duration_ms"],
                    "input_tokens": orig["input_tokens"],
                    "output_tokens": orig["output_tokens"],
                    "cost_usd": orig["cost_usd"],
                    "is_side_effect": orig["is_side_effect"],
                    "error_message": orig["error_message"],
                }
                self.storage.insert_step(step_row)
                replayed_steps.append(step_row)
                step_artifacts[idx] = (orig_req, orig_resp)
                continue

            # 2. Forked & downstream steps: step_index >= fork_at_step
            mutation = mutations_by_step.get(idx, {})
            req_envelope = (
                copy.deepcopy(orig_req)
                if isinstance(orig_req, dict)
                else {
                    "method": orig["method"],
                    "url": orig["target_url"],
                    "headers": {},
                    "body": orig_req,
                }
            )

            # Propagate earlier mutated tool outputs into downstream LLM calls
            if orig["kind"] == "llm_call":
                req_envelope = _propagate_tool_updates(req_envelope, updated_tool_outputs)

            # Apply RFC 6902 request JSON patch if provided
            patch_ops = mutation.get("patch_request_json")
            if patch_ops:
                req_envelope = _apply_step_request_patch(req_envelope, patch_ops)

            new_req_hash = self.storage.write_artifact(req_envelope, media_type="application/json")
            started_ms = now_ms()
            override = mutation.get("override_response")

            if override is not None:
                # 2a. Explicit mock response override
                mock_status = int(override.get("status_code", 200))
                mock_headers = redact_headers(override.get("headers") or {"content-type": "application/json"})
                mock_body = override.get("body")
                media_type = override.get("media_type") or "application/json"

                resp_envelope = {
                    "status_code": mock_status,
                    "headers": mock_headers,
                    "stream": False,
                    "partial": False,
                    "mock_override": True,
                    "body": mock_body,
                }
                new_resp_hash = self.storage.write_artifact(resp_envelope, media_type=media_type)
                err_msg = f"Mocked HTTP {mock_status}" if mock_status >= 400 else None

                step_row = {
                    "step_id": f"step_{uuid.uuid4().hex}",
                    "run_id": forked_run_id,
                    "step_index": idx,
                    "parent_step_id": orig["step_id"],
                    "kind": orig["kind"],
                    "name": orig["name"],
                    "target_url": orig["target_url"],
                    "method": orig["method"],
                    "request_hash": new_req_hash,
                    "response_hash": new_resp_hash,
                    "replay_mode": "mock_override",
                    "status_code": mock_status,
                    "started_at_ms": started_ms,
                    "ttft_ms": 1,
                    "duration_ms": 2,
                    "input_tokens": 0,
                    "output_tokens": 0,
                    "cost_usd": 0.0,
                    "is_side_effect": orig["is_side_effect"],
                    "error_message": err_msg,
                }
                self.storage.insert_step(step_row)
                replayed_steps.append(step_row)
                step_artifacts[idx] = (req_envelope, resp_envelope)

                if orig["kind"] in ("tool_call", "retriever", "guardrail"):
                    updated_tool_outputs[orig["name"]] = mock_body
                continue

            # 2b. Default-deny safety guard for unmocked side-effecting steps
            if int(orig["is_side_effect"]) == 1 and block_side_effects and idx not in allow_side_effect_steps:
                block_msg = (
                    "Blocked side-effect step during replay (block_side_effects=true). "
                    "Provide an override_response mock or explicitly allow this step."
                )
                blocked_envelope = {
                    "status_code": 423,
                    "headers": {"content-type": "application/json"},
                    "stream": False,
                    "partial": False,
                    "blocked_side_effect": True,
                    "body": {
                        "blocked": True,
                        "step_index": idx,
                        "step_name": orig["name"],
                        "target_url": orig["target_url"],
                        "reason": block_msg,
                    },
                }
                new_resp_hash = self.storage.write_artifact(blocked_envelope, media_type="application/json")
                step_row = {
                    "step_id": f"step_{uuid.uuid4().hex}",
                    "run_id": forked_run_id,
                    "step_index": idx,
                    "parent_step_id": orig["step_id"],
                    "kind": orig["kind"],
                    "name": orig["name"],
                    "target_url": orig["target_url"],
                    "method": orig["method"],
                    "request_hash": new_req_hash,
                    "response_hash": new_resp_hash,
                    "replay_mode": "live",
                    "status_code": 423,
                    "started_at_ms": started_ms,
                    "ttft_ms": 0,
                    "duration_ms": 1,
                    "input_tokens": 0,
                    "output_tokens": 0,
                    "cost_usd": 0.0,
                    "is_side_effect": 1,
                    "error_message": block_msg,
                }
                self.storage.insert_step(step_row)
                replayed_steps.append(step_row)
                step_artifacts[idx] = (req_envelope, blocked_envelope)
                continue

            # 2c. Live downstream replay against target_url
            status_code, resp_envelope, media_type, ttft_ms, duration_ms, err_msg = self.http_executor(
                method=orig["method"],
                target_url=orig["target_url"],
                req_envelope=req_envelope,
            )
            new_resp_hash = self.storage.write_artifact(resp_envelope, media_type=media_type)
            model, in_tok, out_tok = _extract_usage(req_envelope.get("body"), resp_envelope)
            cost_usd = estimate_cost_usd(model, in_tok, out_tok)

            if status_code >= 500:
                had_upstream_failure = True
                failure_summary = err_msg or f"Step {idx} ({orig['name']}) failed with HTTP {status_code}"

            step_row = {
                "step_id": f"step_{uuid.uuid4().hex}",
                "run_id": forked_run_id,
                "step_index": idx,
                "parent_step_id": orig["step_id"],
                "kind": orig["kind"],
                "name": orig["name"],
                "target_url": orig["target_url"],
                "method": orig["method"],
                "request_hash": new_req_hash,
                "response_hash": new_resp_hash,
                "replay_mode": "live",
                "status_code": status_code,
                "started_at_ms": started_ms,
                "ttft_ms": ttft_ms,
                "duration_ms": duration_ms,
                "input_tokens": in_tok,
                "output_tokens": out_tok,
                "cost_usd": cost_usd,
                "is_side_effect": orig["is_side_effect"],
                "error_message": err_msg,
            }
            self.storage.insert_step(step_row)
            replayed_steps.append(step_row)
            step_artifacts[idx] = (req_envelope, resp_envelope)

            if orig["kind"] in ("tool_call", "retriever", "guardrail"):
                updated_tool_outputs[orig["name"]] = resp_envelope.get("body")

        final_status = "failed" if had_upstream_failure else "completed"
        run_record = self.storage.finalize_run(
            forked_run_id,
            status=final_status,
            error_message=failure_summary,
        )

        # 3. Evaluate replay assertions
        evaluated_assertions: list[dict[str, Any]] = []
        for a_input in assertions_list:
            row = evaluate_assertion(
                run_id=forked_run_id,
                run_record=run_record,
                steps=replayed_steps,
                step_artifacts=step_artifacts,
                assertion_input=a_input,
            )
            self.storage.insert_assertion(row)
            evaluated_assertions.append(row)

        return {
            "run": run_record,
            "steps": replayed_steps,
            "assertions": evaluated_assertions,
        }
