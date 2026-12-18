"""HTTP Replay Runner & Local Mock Upstream Service (:8081).

Routes:
  GET  /health                              -> Runner health check
  POST /internal/replay                     -> Executes checkpoint fork & replay
  POST /mock-upstream/v1/chat/completions   -> Deterministic OpenAI-compatible JSON/SSE mock LLM
  POST /mock-upstream/tools/...             -> Deterministic GitHub/Jira/Slack tool endpoints
"""

from __future__ import annotations

import json
import logging
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

from replay_engine.mock_upstream import build_chat_completion_response, handle_mock_tool, iter_sse_chunks
from replay_engine.replayer import ReplayEngine
from replay_engine.storage import TraceStorage

log = logging.getLogger("replay_engine.server")


def make_handler(engine: ReplayEngine) -> type[BaseHTTPRequestHandler]:
    class ReplayHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt: str, *args: Any) -> None:
            log.info("%s - %s", self.address_string(), fmt % args)

        def _send_json(self, status: int, payload: Any) -> None:
            raw = json.dumps(payload, ensure_ascii=False).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def _read_json_body(self) -> dict[str, Any]:
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length > 0 else b"{}"
            if not raw:
                return {}
            return json.loads(raw.decode("utf-8"))

        def do_GET(self) -> None:
            if self.path == "/health":
                self._send_json(200, {"status": "ok", "service": "time-travel-replay-runner"})
                return
            self._send_json(404, {"error": f"Not found: {self.path}"})

        def do_POST(self) -> None:
            try:
                body = self._read_json_body()
            except Exception as exc:
                self._send_json(400, {"error": f"Invalid JSON body: {exc}"})
                return

            if self.path == "/internal/replay":
                try:
                    result = engine.execute_fork(body)
                    self._send_json(200, result)
                except ValueError as exc:
                    self._send_json(400, {"error": str(exc)})
                except Exception as exc:
                    log.exception("Replay execution failed")
                    self._send_json(500, {"error": str(exc)})
                return

            if self.path.startswith("/mock-upstream/v1/chat/completions") or self.path == "/v1/chat/completions":
                completion = build_chat_completion_response(body)
                if body.get("stream"):
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.send_header("Cache-Control", "no-cache")
                    self.send_header("Connection", "close")
                    self.end_headers()
                    for chunk in iter_sse_chunks(completion):
                        self.wfile.write(chunk)
                        self.wfile.flush()
                    self.close_connection = True
                    return
                self._send_json(200, completion)
                return

            if self.path.startswith("/mock-upstream/tools/"):
                status, payload = handle_mock_tool(self.path, body)
                self._send_json(status, payload)
                return

            self._send_json(404, {"error": f"Unknown endpoint: {self.path}"})

    return ReplayHandler


def serve(host: str = "127.0.0.1", port: int = 8081, storage: TraceStorage | None = None) -> None:
    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
    )
    st = storage or TraceStorage()
    engine = ReplayEngine(st)
    server = ThreadingHTTPServer((host, port), make_handler(engine))
    log.info(
        "Time-Travel Replay Runner listening on http://%s:%d (db=%s)",
        host,
        port,
        st.db_path,
    )
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        log.info("Shutting down Replay Runner...")
    finally:
        server.server_close()
