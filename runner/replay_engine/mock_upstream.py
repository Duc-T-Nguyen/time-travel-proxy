"""Deterministic local mock upstream (OpenAI-style SSE LLM + tool endpoints).

Allows full end-to-end streaming capture and downstream replay locally without paid API keys,
while supporting real upstream URLs seamlessly when configured.
"""

from __future__ import annotations

import json
import time
from typing import Any, Iterator


def build_chat_completion_response(req_body: dict[str, Any]) -> dict[str, Any]:
    """Generates a realistic LLM response sensitive to tool results and prompt mutations."""
    model = req_body.get("model", "gpt-4o-mini")
    messages = req_body.get("messages", [])
    full_context = json.dumps(messages).lower()
    temperature = req_body.get("temperature", 0.2)

    # Check if this is the release-notes synthesis step
    is_release_draft = any(
        kw in full_context
        for kw in ("draft_release_notes", "release notes", "jira_fetch_release_blockers", "merged_prs")
    )

    if is_release_draft:
        has_jira_503 = "503" in full_context or "service unavailable" in full_context
        has_jira_resolved = "rel-402" in full_context or "sec-118" in full_context or "blockers" in full_context
        strict_json = "strict json" in full_context or req_body.get("response_format", {}).get("type") == "json_object"

        if has_jira_503 and not has_jira_resolved:
            text = (
                "## Release v2.14.0 Draft (INCOMPLETE - JIRA UNAVAILABLE)\n\n"
                "### Highlights\n"
                "- PR #841: OAuth2 PKCE token refresh hardening (breaking header change)\n"
                "- PR #845: Streaming SSE backpressure fix\n"
                "- PR #849: Postgres WAL checkpoint tuning\n\n"
                "### Known Blockers\n"
                "- WARNING: Unable to verify Jira release blockers due to 503 Service Unavailable. "
                "Proceeding with unverified release summary."
            )
            prompt_tokens = 612
            completion_tokens = 118
        else:
            if strict_json:
                text = json.dumps(
                    {
                        "release_version": "v2.14.0",
                        "go_no_go": "NO_GO",
                        "breaking_changes": [
                            "PR #841: X-Legacy-Token header removed in favor of OAuth2 PKCE Bearer token"
                        ],
                        "open_blockers": [
                            {
                                "key": "REL-402",
                                "severity": "P0",
                                "summary": "Migration script 042 locks user_sessions table for >90s on prod replicas",
                            },
                            {
                                "key": "SEC-118",
                                "severity": "P1",
                                "summary": "Verify PKCE downgrade protection before external rollout",
                            },
                        ],
                        "recommended_action": "Hold production cutover until REL-402 zero-downtime migration patch merges.",
                        "temperature_used": temperature,
                    },
                    indent=2,
                )
            else:
                text = (
                    "## Release v2.14.0 Triage Report — Status: HOLD (NO-GO)\n\n"
                    "### Merged PRs Verified\n"
                    "- **PR #841 (Breaking):** OAuth2 PKCE token refresh hardening; `X-Legacy-Token` deprecated.\n"
                    "- **PR #845:** Streaming SSE backpressure fix.\n"
                    "- **PR #849:** Postgres WAL checkpoint tuning.\n\n"
                    "### Active Jira Release Blockers\n"
                    "- **REL-402 (P0 Blocker):** Migration 042 acquires an AccessExclusiveLock on `user_sessions` (>90s).\n"
                    "- **SEC-118 (P1):** PKCE downgrade test verification pending.\n\n"
                    "### Recommendation\n"
                    "Do **not** announce release yet. Resolve `REL-402` and re-run verification."
                )
            prompt_tokens = 748
            completion_tokens = 164

        return {
            "id": f"chatcmpl-tt-{int(time.time())}",
            "object": "chat.completion",
            "model": model,
            "choices": [
                {
                    "index": 0,
                    "message": {"role": "assistant", "content": text},
                    "finish_reason": "stop",
                }
            ],
            "usage": {
                "prompt_tokens": prompt_tokens,
                "completion_tokens": completion_tokens,
                "total_tokens": prompt_tokens + completion_tokens,
            },
        }

    # Planning step with tool calls
    return {
        "id": f"chatcmpl-plan-{int(time.time())}",
        "object": "chat.completion",
        "model": model,
        "choices": [
            {
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "I will gather merged PRs from GitHub and open release blockers from Jira before drafting release notes.",
                    "tool_calls": [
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
                },
                "finish_reason": "tool_calls",
            }
        ],
        "usage": {
            "prompt_tokens": 310,
            "completion_tokens": 88,
            "total_tokens": 398,
        },
    }


def iter_sse_chunks(completion: dict[str, Any], chunk_delay_s: float = 0.015) -> Iterator[bytes]:
    """Yields OpenAI-compatible SSE frames for a chat completion."""
    model = completion["model"]
    cid = completion["id"]
    msg = completion["choices"][0]["message"]
    content = msg.get("content") or ""
    tool_calls = msg.get("tool_calls") or []
    finish_reason = completion["choices"][0].get("finish_reason", "stop")

    # Emit content in realistic token-sized slices
    step = 24
    for i in range(0, len(content), step):
        piece = content[i : i + step]
        frame = {
            "id": cid,
            "object": "chat.completion.chunk",
            "model": model,
            "choices": [{"index": 0, "delta": {"content": piece}, "finish_reason": None}],
        }
        yield f"data: {json.dumps(frame)}\n\n".encode("utf-8")
        if chunk_delay_s > 0:
            time.sleep(chunk_delay_s)

    for idx, tc in enumerate(tool_calls):
        frame = {
            "id": cid,
            "object": "chat.completion.chunk",
            "model": model,
            "choices": [
                {
                    "index": 0,
                    "delta": {
                        "tool_calls": [
                            {
                                "index": idx,
                                "id": tc["id"],
                                "type": "function",
                                "function": tc["function"],
                            }
                        ]
                    },
                    "finish_reason": None,
                }
            ],
        }
        yield f"data: {json.dumps(frame)}\n\n".encode("utf-8")

    final_frame = {
        "id": cid,
        "object": "chat.completion.chunk",
        "model": model,
        "choices": [{"index": 0, "delta": {}, "finish_reason": finish_reason}],
        "usage": completion.get("usage"),
    }
    yield f"data: {json.dumps(final_frame)}\n\n".encode("utf-8")
    yield b"data: [DONE]\n\n"


def handle_mock_tool(path: str, req_body: dict[str, Any]) -> tuple[int, dict[str, Any]]:
    """Deterministic tool endpoints for GitHub, Jira, and Slack side-effect testing."""
    if path.endswith("/tools/github/merged-prs"):
        return 200, {
            "repo": req_body.get("repo", "acme/core-api"),
            "milestone": req_body.get("milestone", "v2.14.0"),
            "prs": [
                {"number": 841, "title": "OAuth2 PKCE token refresh hardening", "breaking": True},
                {"number": 845, "title": "Streaming SSE backpressure fix", "breaking": False},
                {"number": 849, "title": "Postgres WAL checkpoint tuning", "breaking": False},
            ],
        }

    if path.endswith("/tools/jira/release-blockers"):
        if req_body.get("simulate_503", False):
            return 503, {
                "error": "Service Unavailable",
                "code": "JIRA_GATEWAY_TIMEOUT",
                "retry_after_seconds": 30,
                "message": "Jira upstream rate limiter tripped after 3 retries.",
            }
        return 200, {
            "fix_version": req_body.get("fix_version", "v2.14.0"),
            "blockers": [
                {
                    "key": "REL-402",
                    "severity": "P0",
                    "status": "Open",
                    "summary": "Migration script 042 locks user_sessions table for >90s on prod replicas",
                },
                {
                    "key": "SEC-118",
                    "severity": "P1",
                    "status": "In Review",
                    "summary": "Verify PKCE downgrade protection before external rollout",
                },
            ],
        }

    if path.endswith("/tools/slack/post-message"):
        return 200, {
            "ok": True,
            "channel": req_body.get("channel", "#releases"),
            "ts": f"{time.time():.6f}",
            "warning": "LIVE_EXTERNAL_SIDE_EFFECT_EXECUTED",
        }

    return 404, {"error": f"Unknown mock upstream endpoint: {path}"}
