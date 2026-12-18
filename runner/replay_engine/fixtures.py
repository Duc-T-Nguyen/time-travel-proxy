"""Seeds a realistic multi-step agent failure trace for immediate inspection & replay.

Scenario: Release-Notes Triage Agent (`run_release_triage_001`)
  Step 0 (llm_call):  plan_release_triage (SSE stream) -> calls GitHub + Jira tools
  Step 1 (tool_call): github_list_merged_prs -> 200 OK (3 PRs, PR #841 breaking)
  Step 2 (tool_call): jira_fetch_release_blockers -> 503 Service Unavailable (rate limited!)
  Step 3 (llm_call):  draft_release_notes (SSE stream) -> degraded draft missing P0 blocker REL-402
  Step 4 (tool_call): slack_post_release_announcement [is_side_effect=1] -> failed/unsafe write!
"""

from __future__ import annotations

import json
import os
from typing import Any

from replay_engine.storage import TraceStorage, estimate_cost_usd, now_ms


def seed_release_triage_fixture(
    storage: TraceStorage,
    *,
    upstream_base: str | None = None,
    force: bool = False,
) -> dict[str, Any]:
    run_id = "run_release_triage_001"
    existing = storage.get_run(run_id)
    if existing and not force:
        return existing

    if existing and force:
        with storage.connect() as conn:
            conn.execute("DELETE FROM runs WHERE run_id = ?", (run_id,))

    upstream = (
        upstream_base
        or os.environ.get("TT_DEFAULT_UPSTREAM")
        or "http://127.0.0.1:8081/mock-upstream"
    ).rstrip("/")

    t0 = now_ms() - 45_000
    storage.ensure_run(
        run_id,
        session_key="release-bot-v2.14.0",
        status="running",
        started_at_ms=t0,
        tags={
            "agent": "release-notes-triage",
            "release": "v2.14.0",
            "env": "staging",
            "incident": "jira-503-outage",
        },
    )

    # Step 0: LLM planning call (SSE)
    s0_req = {
        "method": "POST",
        "url": f"{upstream}/v1/chat/completions",
        "headers": {
            "content-type": "application/json",
            "authorization": "[REDACTED]",
        },
        "body": {
            "model": "gpt-4o-mini",
            "stream": True,
            "temperature": 0.1,
            "messages": [
                {
                    "role": "system",
                    "content": "You are a release-notes triage agent. Gather merged PRs and open Jira blockers before drafting notes.",
                },
                {
                    "role": "user",
                    "content": "Prepare release triage notes for acme/core-api v2.14.0.",
                },
            ],
        },
    }
    s0_resp = {
        "status_code": 200,
        "headers": {"content-type": "text/event-stream"},
        "stream": True,
        "partial": False,
        "model": "gpt-4o-mini",
        "finish_reason": "tool_calls",
        "reconstructed_text": "I will gather merged PRs from GitHub and open release blockers from Jira before drafting release notes.",
        "reconstructed_tool_calls": [
            {
                "id": "call_gh_prs",
                "type": "function",
                "function": {
                    "name": "github_list_merged_prs",
                    "arguments": json.dumps({"repo": "acme/core-api", "milestone": "v2.14.0"}),
                },
            },
            {
                "id": "call_jira_blockers",
                "type": "function",
                "function": {
                    "name": "jira_fetch_release_blockers",
                    "arguments": json.dumps({"project": "REL", "fix_version": "v2.14.0"}),
                },
            },
        ],
        "usage": {"prompt_tokens": 310, "completion_tokens": 88, "total_tokens": 398},
        "event_count": 6,
        "events": [
            {"choices": [{"delta": {"content": "I will gather merged PRs from GitHub "}}]},
            {"choices": [{"delta": {"content": "and open release blockers from Jira before drafting release notes."}}]},
        ],
    }

    # Step 1: GitHub tool call (200 OK)
    s1_req = {
        "method": "POST",
        "url": f"{upstream}/tools/github/merged-prs",
        "headers": {"content-type": "application/json", "x-api-key": "[REDACTED]"},
        "body": {"repo": "acme/core-api", "milestone": "v2.14.0"},
    }
    s1_body = {
        "repo": "acme/core-api",
        "milestone": "v2.14.0",
        "prs": [
            {"number": 841, "title": "OAuth2 PKCE token refresh hardening", "breaking": True},
            {"number": 845, "title": "Streaming SSE backpressure fix", "breaking": False},
            {"number": 849, "title": "Postgres WAL checkpoint tuning", "breaking": False},
        ],
    }
    s1_resp = {
        "status_code": 200,
        "headers": {"content-type": "application/json"},
        "stream": False,
        "partial": False,
        "body": s1_body,
    }

    # Step 2: Jira blockers tool call (503 Service Unavailable!)
    s2_req = {
        "method": "POST",
        "url": f"{upstream}/tools/jira/release-blockers",
        "headers": {"content-type": "application/json", "authorization": "[REDACTED]"},
        "body": {"project": "REL", "fix_version": "v2.14.0", "simulate_503": True},
    }
    s2_body = {
        "error": "Service Unavailable",
        "code": "JIRA_GATEWAY_TIMEOUT",
        "retry_after_seconds": 30,
        "message": "Jira upstream rate limiter tripped after 3 retries.",
    }
    s2_resp = {
        "status_code": 503,
        "headers": {"content-type": "application/json", "retry-after": "30"},
        "stream": False,
        "partial": False,
        "body": s2_body,
    }

    # Step 3: Downstream LLM release-notes synthesis (degraded by 503)
    s3_req = {
        "method": "POST",
        "url": f"{upstream}/v1/chat/completions",
        "headers": {"content-type": "application/json", "authorization": "[REDACTED]"},
        "body": {
            "model": "gpt-4o-mini",
            "stream": True,
            "temperature": 0.4,
            "messages": [
                {
                    "role": "system",
                    "content": "Draft release notes and a go/no-go decision based on merged PRs and Jira blockers.",
                },
                {
                    "role": "user",
                    "content": "Prepare release triage notes for acme/core-api v2.14.0.",
                },
                {
                    "role": "tool",
                    "name": "github_list_merged_prs",
                    "content": json.dumps(s1_body),
                },
                {
                    "role": "tool",
                    "name": "jira_fetch_release_blockers",
                    "content": json.dumps(s2_body),
                },
            ],
        },
    }
    s3_text = (
        "## Release v2.14.0 Draft (INCOMPLETE - JIRA UNAVAILABLE)\n\n"
        "### Highlights\n"
        "- PR #841: OAuth2 PKCE token refresh hardening (breaking header change)\n"
        "- PR #845: Streaming SSE backpressure fix\n"
        "- PR #849: Postgres WAL checkpoint tuning\n\n"
        "### Known Blockers\n"
        "- WARNING: Unable to verify Jira release blockers due to 503 Service Unavailable. "
        "Proceeding with unverified release summary."
    )
    s3_resp = {
        "status_code": 200,
        "headers": {"content-type": "text/event-stream"},
        "stream": True,
        "partial": False,
        "model": "gpt-4o-mini",
        "finish_reason": "stop",
        "reconstructed_text": s3_text,
        "reconstructed_tool_calls": [],
        "usage": {"prompt_tokens": 612, "completion_tokens": 118, "total_tokens": 730},
        "event_count": 4,
        "events": [{"choices": [{"delta": {"content": s3_text}}]}],
    }

    # Step 4: Side-effecting Slack announcement tool call (is_side_effect = 1)
    s4_req = {
        "method": "POST",
        "url": f"{upstream}/tools/slack/post-message",
        "headers": {"content-type": "application/json", "authorization": "[REDACTED]"},
        "body": {
            "channel": "#releases",
            "text": s3_text,
        },
    }
    s4_resp = {
        "status_code": 500,
        "headers": {"content-type": "application/json"},
        "stream": False,
        "partial": False,
        "body": {
            "ok": False,
            "error": "aborted_incomplete_triage",
            "message": "Release gate rejected post because Jira blockers were unverified (503).",
        },
    }

    steps_data = [
        (0, "llm_call", "plan_release_triage", s0_req, s0_resp, "text/event-stream", 200, 145, 780, 310, 88, 0, None),
        (1, "tool_call", "github_list_merged_prs", s1_req, s1_resp, "application/json", 200, 92, 210, 0, 0, 0, None),
        (2, "tool_call", "jira_fetch_release_blockers", s2_req, s2_resp, "application/json", 503, 1850, 2410, 0, 0, 0, "Upstream returned HTTP 503: JIRA_GATEWAY_TIMEOUT"),
        (3, "llm_call", "draft_release_notes", s3_req, s3_resp, "text/event-stream", 200, 190, 940, 612, 118, 0, None),
        (4, "tool_call", "slack_post_release_announcement", s4_req, s4_resp, "application/json", 500, 45, 110, 0, 0, 1, "Release gate rejected post due to upstream Jira 503"),
    ]

    cursor_ts = t0
    for (
        idx,
        kind,
        name,
        req_env,
        resp_env,
        resp_media,
        code,
        ttft,
        dur,
        in_tok,
        out_tok,
        side_effect,
        err_msg,
    ) in steps_data:
        req_hash = storage.write_artifact(req_env, media_type="application/json")
        resp_hash = storage.write_artifact(resp_env, media_type=resp_media)
        model = req_env["body"].get("model") if isinstance(req_env.get("body"), dict) else None
        storage.insert_step(
            {
                "step_id": f"step_triage_{idx:02d}",
                "run_id": run_id,
                "step_index": idx,
                "parent_step_id": None,
                "kind": kind,
                "name": name,
                "target_url": req_env["url"],
                "method": req_env["method"],
                "request_hash": req_hash,
                "response_hash": resp_hash,
                "replay_mode": "live",
                "status_code": code,
                "started_at_ms": cursor_ts,
                "ttft_ms": ttft,
                "duration_ms": dur,
                "input_tokens": in_tok,
                "output_tokens": out_tok,
                "cost_usd": estimate_cost_usd(model, in_tok, out_tok),
                "is_side_effect": side_effect,
                "error_message": err_msg,
            }
        )
        cursor_ts += dur + 40

    return storage.finalize_run(
        run_id,
        status="failed",
        error_message="Step 2 (jira_fetch_release_blockers) failed with HTTP 503; downstream announcement aborted.",
        ended_at_ms=cursor_ts,
    )
