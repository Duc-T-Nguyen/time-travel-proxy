"""Comprehensive tests for storage, RFC 6902 patches, replay engine, side-effect guards, and assertions."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

from replay_engine.fixtures import seed_release_triage_fixture
from replay_engine.json_patch import JsonPatchError, apply_json_patch
from replay_engine.mock_upstream import build_chat_completion_response, handle_mock_tool, iter_sse_chunks
from replay_engine.replayer import ReplayEngine, _reassemble_sse
from replay_engine.storage import TraceStorage, compute_canonical_hash, redact_headers


def _in_process_mock_executor(
    *,
    method: str,
    target_url: str,
    req_envelope: dict[str, Any],
) -> tuple[int, dict[str, Any], str, int | None, int, str | None]:
    """Routes mock-upstream URLs directly to mock_upstream handlers without network sockets."""
    path = urlparse(target_url).path
    body = req_envelope.get("body") or {}
    if path.endswith("/v1/chat/completions"):
        completion = build_chat_completion_response(body)
        if body.get("stream"):
            raw = b"".join(iter_sse_chunks(completion, chunk_delay_s=0.0))
            env = _reassemble_sse(raw, 200, {"content-type": "text/event-stream"})
            return 200, env, "text/event-stream", 12, 48, None
        return 200, {"status_code": 200, "headers": {}, "stream": False, "body": completion}, "application/json", 10, 35, None
    status, resp_body = handle_mock_tool(path, body)
    return status, {"status_code": status, "headers": {}, "stream": False, "body": resp_body}, "application/json", 5, 15, (f"Upstream returned HTTP {status}" if status >= 400 else None)


class TestReplayEngine(unittest.TestCase):
    def setUp(self) -> None:
        self.tmpdir = tempfile.TemporaryDirectory()
        root = Path(self.tmpdir.name)
        self.storage = TraceStorage(
            db_path=root / "traces.db",
            artifacts_dir=root / "artifacts",
            compress_threshold_bytes=512,
        )
        self.engine = ReplayEngine(self.storage, http_executor=_in_process_mock_executor)

    def tearDown(self) -> None:
        self.tmpdir.cleanup()

    def test_wal_mode_and_redaction_and_canonical_hash(self) -> None:
        with self.storage.connect() as conn:
            mode = conn.execute("PRAGMA journal_mode;").fetchone()[0]
            self.assertEqual(mode.lower(), "wal")

        redacted = redact_headers(
            {
                "Authorization": "Bearer sk-12345",
                "X-Api-Key": "secret-key",
                "Content-Type": "application/json",
            }
        )
        self.assertEqual(redacted["authorization"], "[REDACTED]")
        self.assertEqual(redacted["x-api-key"], "[REDACTED]")
        self.assertEqual(redacted["content-type"], "application/json")

        h1 = compute_canonical_hash(
            {"model": "gpt-4o", "request_id": "abc", "timestamp": 111, "messages": [{"a": 1, "b": 2}]}
        )
        h2 = compute_canonical_hash(
            {"messages": [{"b": 2, "a": 1}], "model": "gpt-4o", "request_id": "xyz", "created": 999}
        )
        self.assertEqual(h1, h2)

    def test_rfc6902_json_patch_all_ops(self) -> None:
        doc = {"model": "gpt-4o", "temperature": 0.7, "tags": ["a", "b"], "meta": {"env": "dev"}}
        patched = apply_json_patch(
            doc,
            [
                {"op": "test", "path": "/temperature", "value": 0.7},
                {"op": "replace", "path": "/temperature", "value": 0.0},
                {"op": "add", "path": "/tags/-", "value": "c"},
                {"op": "copy", "from": "/meta/env", "path": "/copied_env"},
                {"op": "move", "from": "/meta/env", "path": "/env"},
                {"op": "remove", "path": "/meta"},
            ],
        )
        self.assertEqual(patched["temperature"], 0.0)
        self.assertEqual(patched["tags"], ["a", "b", "c"])
        self.assertEqual(patched["copied_env"], "dev")
        self.assertEqual(patched["env"], "dev")
        self.assertNotIn("meta", patched)

        with self.assertRaises(JsonPatchError):
            apply_json_patch(doc, [{"op": "test", "path": "/temperature", "value": 0.99}])

    def test_end_to_end_fork_replay_side_effect_guard_and_all_assertions(self) -> None:
        upstream_base = "http://127.0.0.1:8081/mock-upstream"
        seeded = seed_release_triage_fixture(self.storage, upstream_base=upstream_base)
        self.assertEqual(seeded["status"], "failed")
        self.assertEqual(seeded["total_steps"], 5)

        result = self.engine.execute_fork(
            {
                "parent_run_id": "run_release_triage_001",
                "fork_at_step": 2,
                "prefix_policy": "reuse_recorded",
                "block_side_effects": True,
                "mutations": [
                    {
                        "step_index": 2,
                        "override_response": {
                            "status_code": 200,
                            "body": {
                                "fix_version": "v2.14.0",
                                "blockers": [
                                    {
                                        "key": "REL-402",
                                        "severity": "P0",
                                        "summary": "Migration 042 locks user_sessions table >90s",
                                    }
                                ],
                            },
                        },
                    },
                    {
                        "step_index": 3,
                        "patch_request_json": [
                            {"op": "replace", "path": "/temperature", "value": 0.0},
                            {"op": "add", "path": "/response_format", "value": {"type": "json_object"}},
                        ],
                    },
                ],
                "assertions": [
                    {
                        "step_index": 0,
                        "assertion_type": "tool_name_eq",
                        "spec": {"tool_name": "jira_fetch_release_blockers"},
                    },
                    {
                        "step_index": 3,
                        "assertion_type": "json_schema",
                        "spec": {
                            "type": "object",
                            "required": ["release_version", "go_no_go", "open_blockers"],
                            "properties": {
                                "go_no_go": {"type": "string", "enum": ["GO", "NO_GO"]},
                                "open_blockers": {"type": "array", "minItems": 1},
                            },
                        },
                    },
                    {
                        "step_index": 3,
                        "assertion_type": "regex_match",
                        "spec": {"pattern": "REL-402"},
                    },
                    {
                        "step_index": None,
                        "assertion_type": "max_cost_usd",
                        "spec": {"max_cost_usd": 0.05},
                    },
                    {
                        "step_index": 3,
                        "assertion_type": "max_latency_ms",
                        "spec": {"max_latency_ms": 5000},
                    },
                    {
                        "step_index": 4,
                        "assertion_type": "custom_expr",
                        "spec": {"expr": "status_code == 423 and response['blocked'] == True"},
                    },
                ],
            }
        )

        run = result["run"]
        steps = result["steps"]
        assertions = result["assertions"]

        self.assertEqual(run["status"], "completed")
        self.assertEqual(run["parent_run_id"], "run_release_triage_001")
        self.assertEqual(run["forked_from_step"], 2)
        self.assertEqual(len(steps), 5)

        # Prefix steps reused from cached artifacts
        self.assertEqual(steps[0]["replay_mode"], "cached_artifact")
        self.assertEqual(steps[1]["replay_mode"], "cached_artifact")

        # Step 2 mocked override
        self.assertEqual(steps[2]["replay_mode"], "mock_override")
        self.assertEqual(steps[2]["status_code"], 200)

        # Step 3 replayed live with propagated Jira blocker context + JSON patch
        self.assertEqual(steps[3]["replay_mode"], "live")
        self.assertEqual(steps[3]["status_code"], 200)
        self.assertGreater(steps[3]["output_tokens"], 0)
        s3_resp = self.storage.read_artifact_json(steps[3]["response_hash"])
        self.assertIn("NO_GO", s3_resp["reconstructed_text"])
        self.assertIn("REL-402", s3_resp["reconstructed_text"])

        # Step 4 side-effect blocked by default!
        self.assertEqual(steps[4]["is_side_effect"], 1)
        self.assertEqual(steps[4]["status_code"], 423)
        self.assertIn("Blocked side-effect", steps[4]["error_message"])

        # All 6 assertions passed
        self.assertEqual(len(assertions), 6)
        for a in assertions:
            self.assertEqual(a["passed"], 1, f"Assertion failed: {a}")


if __name__ == "__main__":
    unittest.main()
