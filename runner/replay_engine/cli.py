"""CLI entrypoint for seeding traces, serving the replay runner, and running live proxy demos."""

from __future__ import annotations

import argparse
import json
import os
import urllib.error
import urllib.request
import uuid

from replay_engine.fixtures import seed_release_triage_fixture
from replay_engine.replayer import ReplayEngine
from replay_engine.server import serve
from replay_engine.storage import TraceStorage


def _cmd_seed(args: argparse.Namespace) -> None:
    storage = TraceStorage(db_path=args.db_path, artifacts_dir=args.artifacts_dir)
    run = seed_release_triage_fixture(storage, force=args.force)
    print(json.dumps({"seeded_run": run}, indent=2))


def _cmd_serve(args: argparse.Namespace) -> None:
    storage = TraceStorage(db_path=args.db_path, artifacts_dir=args.artifacts_dir)
    if args.seed_if_empty and not storage.get_run("run_release_triage_001"):
        seed_release_triage_fixture(storage)
    serve(host=args.host, port=args.port, storage=storage)


def _cmd_fork(args: argparse.Namespace) -> None:
    storage = TraceStorage(db_path=args.db_path, artifacts_dir=args.artifacts_dir)
    engine = ReplayEngine(storage)
    spec = json.loads(open(args.spec_file, "r", encoding="utf-8").read())
    result = engine.execute_fork(spec)
    print(json.dumps(result, indent=2))


def _cmd_demo_capture(args: argparse.Namespace) -> None:
    """Runs a live 3-step streaming agent run through the Rust proxy to demonstrate live capture."""
    proxy = args.proxy_url.rstrip("/")
    run_id = f"run_live_demo_{uuid.uuid4().hex[:8]}"
    print(f"Capturing live streaming agent run '{run_id}' via {proxy}...")

    steps = [
        (
            "POST",
            f"{proxy}/proxy/v1/chat/completions",
            {
                "Content-Type": "application/json",
                "Authorization": "Bearer sk-demo-secret-should-be-redacted",
                "X-TT-Run-Id": run_id,
                "X-TT-Step-Kind": "llm_call",
                "X-TT-Step-Name": "plan_release_triage",
            },
            {
                "model": "gpt-4o-mini",
                "stream": True,
                "messages": [{"role": "user", "content": "Plan triage for v2.14.0"}],
            },
        ),
        (
            "POST",
            f"{proxy}/proxy/tools/jira/release-blockers",
            {
                "Content-Type": "application/json",
                "X-API-Key": "jira-secret-token-redacted",
                "X-TT-Run-Id": run_id,
                "X-TT-Step-Kind": "tool_call",
                "X-TT-Step-Name": "jira_fetch_release_blockers",
            },
            {"project": "REL", "fix_version": "v2.14.0", "simulate_503": True},
        ),
        (
            "POST",
            f"{proxy}/proxy/tools/slack/post-message",
            {
                "Content-Type": "application/json",
                "Authorization": "Bearer xoxb-secret-slack-token",
                "X-TT-Run-Id": run_id,
                "X-TT-Step-Kind": "tool_call",
                "X-TT-Step-Name": "slack_post_release_announcement",
                "X-TT-Side-Effect": "true",
                "X-TT-Finish-Run": "failed",
            },
            {"channel": "#releases", "text": "Draft release notes (incomplete)"},
        ),
    ]

    for method, url, headers, body in steps:
        req = urllib.request.Request(
            url=url,
            data=json.dumps(body).encode("utf-8"),
            headers=headers,
            method=method,
        )
        try:
            with urllib.request.urlopen(req, timeout=15) as resp:
                raw = resp.read()
                print(
                    f"  [{resp.status}] {headers['X-TT-Step-Name']} "
                    f"(step_index={resp.headers.get('X-TT-Step-Index')}, bytes={len(raw)})"
                )
        except urllib.error.HTTPError as exc:
            raw = exc.read()
            print(
                f"  [{exc.code}] {headers['X-TT-Step-Name']} "
                f"(step_index={exc.headers.get('X-TT-Step-Index')}, bytes={len(raw)})"
            )

    print(f"\nInspect run at: {proxy}/api/v1/runs/{run_id}")


def main() -> None:
    parser = argparse.ArgumentParser(prog="tt-replay", description="Time-Travel Proxy Replay Engine CLI")
    parser.add_argument("--db-path", default=os.environ.get("TT_DB_PATH"))
    parser.add_argument("--artifacts-dir", default=os.environ.get("TT_ARTIFACTS_DIR"))

    sub = parser.add_subparsers(dest="cmd", required=True)

    p_seed = sub.add_parser("seed", help="Seed the Release-Notes Triage Agent 503 failure trace")
    p_seed.add_argument("--force", action="store_true", help="Overwrite existing seeded run")
    p_seed.set_defaults(func=_cmd_seed)

    p_serve = sub.add_parser("serve", help="Run the HTTP Replay Runner & mock upstream server")
    p_serve.add_argument("--host", default=os.environ.get("TT_RUNNER_HOST", "127.0.0.1"))
    p_serve.add_argument("--port", type=int, default=int(os.environ.get("TT_RUNNER_PORT", "8081")))
    p_serve.add_argument("--seed-if-empty", action="store_true", help="Seed sample trace if missing")
    p_serve.set_defaults(func=_cmd_serve)

    p_fork = sub.add_parser("fork", help="Execute a fork replay directly from a JSON spec file")
    p_fork.add_argument("spec_file", help="Path to JSON fork spec")
    p_fork.set_defaults(func=_cmd_fork)

    p_demo = sub.add_parser("demo-capture", help="Send a live streaming multi-step run through the proxy")
    p_demo.add_argument("--proxy-url", default=os.environ.get("TT_PROXY_URL", "http://127.0.0.1:8080"))
    p_demo.set_defaults(func=_cmd_demo_capture)

    args = parser.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
