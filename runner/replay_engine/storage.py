"""Shared SQLite WAL trace store & content-addressed artifact I/O.

Matches the Rust proxy schema, redaction rules, and canonical SHA-256 hashing.
"""

from __future__ import annotations

import gzip
import hashlib
import json
import os
import sqlite3
import time
import uuid
from pathlib import Path
from typing import Any

SENSITIVE_HEADERS = frozenset(
    {
        "authorization",
        "x-api-key",
        "api-key",
        "x-auth-token",
        "proxy-authorization",
        "cookie",
        "set-cookie",
        "x-goog-api-key",
        "anthropic-api-key",
    }
)

VOLATILE_FIELDS = frozenset(
    {
        "request_id",
        "x-request-id",
        "x-correlation-id",
        "trace_id",
        "traceparent",
        "timestamp",
        "created",
        "created_at",
        "created_at_ms",
        "system_fingerprint",
        "date",
        "cf-ray",
        "x-ratelimit-remaining-requests",
        "x-ratelimit-reset-requests",
        "x-ratelimit-remaining-tokens",
        "x-ratelimit-reset-tokens",
        "x-tt-run-id",
        "x-tt-step-index",
        "x-tt-parent-step-id",
        "user-agent",
        "content-length",
        "host",
    }
)

SCHEMA_SQL = """
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;

CREATE TABLE IF NOT EXISTS runs (
  run_id              TEXT PRIMARY KEY,
  parent_run_id       TEXT REFERENCES runs(run_id) ON DELETE SET NULL,
  forked_from_step    INTEGER,
  session_key         TEXT,
  status              TEXT NOT NULL CHECK (status IN ('running', 'completed', 'failed', 'cancelled')),
  started_at_ms       INTEGER NOT NULL,
  ended_at_ms         INTEGER,
  total_steps         INTEGER NOT NULL DEFAULT 0,
  total_input_tokens  INTEGER NOT NULL DEFAULT 0,
  total_output_tokens INTEGER NOT NULL DEFAULT 0,
  total_cost_usd      REAL NOT NULL DEFAULT 0.0,
  tags_json           TEXT NOT NULL DEFAULT '{}',
  error_message       TEXT
);

CREATE INDEX IF NOT EXISTS idx_runs_parent_fork ON runs(parent_run_id, forked_from_step);
CREATE INDEX IF NOT EXISTS idx_runs_started_at ON runs(started_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_runs_status ON runs(status);

CREATE TABLE IF NOT EXISTS steps (
  step_id             TEXT PRIMARY KEY,
  run_id              TEXT NOT NULL REFERENCES runs(run_id) ON DELETE CASCADE,
  step_index          INTEGER NOT NULL,
  parent_step_id      TEXT REFERENCES steps(step_id) ON DELETE SET NULL,
  kind                TEXT NOT NULL CHECK (kind IN ('llm_call', 'tool_call', 'retriever', 'guardrail', 'custom')),
  name                TEXT NOT NULL,
  target_url          TEXT NOT NULL,
  method              TEXT NOT NULL DEFAULT 'POST',
  request_hash        TEXT NOT NULL,
  response_hash       TEXT,
  replay_mode         TEXT NOT NULL DEFAULT 'live' CHECK (replay_mode IN ('live', 'cached_artifact', 'mock_override')),
  status_code         INTEGER,
  started_at_ms       INTEGER NOT NULL,
  ttft_ms             INTEGER,
  duration_ms         INTEGER,
  input_tokens        INTEGER NOT NULL DEFAULT 0,
  output_tokens       INTEGER NOT NULL DEFAULT 0,
  cost_usd            REAL NOT NULL DEFAULT 0.0,
  is_side_effect      INTEGER NOT NULL DEFAULT 0 CHECK (is_side_effect IN (0, 1)),
  error_message       TEXT,
  UNIQUE (run_id, step_index)
);

CREATE INDEX IF NOT EXISTS idx_steps_run_order ON steps(run_id, step_index);
CREATE INDEX IF NOT EXISTS idx_steps_request_hash ON steps(request_hash);
CREATE INDEX IF NOT EXISTS idx_steps_response_hash ON steps(response_hash);

CREATE TABLE IF NOT EXISTS artifacts (
  artifact_hash       TEXT PRIMARY KEY,
  storage_rel_path    TEXT NOT NULL,
  byte_size           INTEGER NOT NULL,
  media_type          TEXT NOT NULL DEFAULT 'application/json',
  is_compressed       INTEGER NOT NULL DEFAULT 0 CHECK (is_compressed IN (0, 1)),
  created_at_ms       INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS replay_assertions (
  assertion_id        TEXT PRIMARY KEY,
  run_id              TEXT NOT NULL REFERENCES runs(run_id) ON DELETE CASCADE,
  step_index          INTEGER,
  assertion_type      TEXT NOT NULL CHECK (assertion_type IN ('json_schema', 'regex_match', 'max_cost_usd', 'max_latency_ms', 'tool_name_eq', 'custom_expr')),
  spec_json           TEXT NOT NULL,
  passed              INTEGER NOT NULL CHECK (passed IN (0, 1)),
  actual_summary      TEXT,
  evaluated_at_ms     INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_assertions_run ON replay_assertions(run_id, step_index);
"""


def now_ms() -> int:
    return int(time.time() * 1000)


def redact_headers(headers: dict[str, str]) -> dict[str, str]:
    out: dict[str, str] = {}
    for k, v in headers.items():
        lk = k.lower()
        out[lk] = "[REDACTED]" if lk in SENSITIVE_HEADERS else v
    return out


def canonicalize_json(value: Any) -> Any:
    if isinstance(value, dict):
        cleaned = {}
        for k in sorted(value.keys()):
            lk = k.lower()
            if lk in VOLATILE_FIELDS or lk in SENSITIVE_HEADERS:
                continue
            cleaned[k] = canonicalize_json(value[k])
        return cleaned
    if isinstance(value, list):
        return [canonicalize_json(item) for item in value]
    return value


def compute_canonical_hash(payload: bytes | dict[str, Any] | list[Any]) -> str:
    if isinstance(payload, (dict, list)):
        canonical = canonicalize_json(payload)
        raw = json.dumps(canonical, separators=(",", ":"), ensure_ascii=False, sort_keys=True).encode("utf-8")
        return hashlib.sha256(raw).hexdigest()
    try:
        parsed = json.loads(payload.decode("utf-8"))
        canonical = canonicalize_json(parsed)
        raw = json.dumps(canonical, separators=(",", ":"), ensure_ascii=False, sort_keys=True).encode("utf-8")
        return hashlib.sha256(raw).hexdigest()
    except Exception:
        return hashlib.sha256(payload).hexdigest()


def estimate_cost_usd(model: str | None, input_tokens: int, output_tokens: int) -> float:
    m = (model or "").lower()
    if "gpt-4o-mini" in m or "gemini-2.0-flash" in m:
        in_m, out_m = 0.15, 0.60
    elif "gpt-4o" in m:
        in_m, out_m = 2.50, 10.00
    elif "claude-3-5-sonnet" in m or "claude-sonnet" in m:
        in_m, out_m = 3.00, 15.00
    elif "claude-3-5-haiku" in m or "claude-haiku" in m:
        in_m, out_m = 0.80, 4.00
    elif "o1" in m or "o3" in m:
        in_m, out_m = 10.00, 40.00
    elif not m:
        in_m, out_m = 0.0, 0.0
    else:
        in_m, out_m = 1.00, 3.00
    return round((input_tokens / 1_000_000.0) * in_m + (output_tokens / 1_000_000.0) * out_m, 6)


class TraceStorage:
    def __init__(
        self,
        db_path: str | Path | None = None,
        artifacts_dir: str | Path | None = None,
        compress_threshold_bytes: int = 8192,
    ) -> None:
        data_dir = Path(os.environ.get("TT_DATA_DIR", "./data"))
        self.db_path = Path(db_path or os.environ.get("TT_DB_PATH") or (data_dir / "traces.db"))
        self.artifacts_dir = Path(
            artifacts_dir or os.environ.get("TT_ARTIFACTS_DIR") or (data_dir / "artifacts")
        )
        self.compress_threshold_bytes = compress_threshold_bytes
        self.db_path.parent.mkdir(parents=True, exist_ok=True)
        self.artifacts_dir.mkdir(parents=True, exist_ok=True)
        self._init_schema()

    def connect(self) -> sqlite3.Connection:
        conn = sqlite3.connect(str(self.db_path), timeout=10.0)
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA journal_mode = WAL;")
        conn.execute("PRAGMA synchronous = NORMAL;")
        conn.execute("PRAGMA foreign_keys = ON;")
        conn.execute("PRAGMA busy_timeout = 5000;")
        return conn

    def _init_schema(self) -> None:
        with self.connect() as conn:
            conn.executescript(SCHEMA_SQL)

    def write_artifact(self, payload: Any, media_type: str = "application/json") -> str:
        if isinstance(payload, (bytes, bytearray)):
            raw_bytes = bytes(payload)
        else:
            raw_bytes = json.dumps(payload, ensure_ascii=False, indent=2).encode("utf-8")

        artifact_hash = compute_canonical_hash(raw_bytes)
        should_compress = len(raw_bytes) >= self.compress_threshold_bytes
        filename = f"{artifact_hash}.json.gz" if should_compress else f"{artifact_hash}.json"
        rel_path = f"artifacts/{filename}"
        full_path = self.artifacts_dir / filename
        alt_filename = f"{artifact_hash}.json" if should_compress else f"{artifact_hash}.json.gz"
        alt_path = self.artifacts_dir / alt_filename

        is_compressed = 1 if should_compress else 0
        if alt_path.exists() and not full_path.exists():
            rel_path = f"artifacts/{alt_filename}"
            is_compressed = 1 if alt_filename.endswith(".gz") else 0
        elif not full_path.exists():
            tmp_path = self.artifacts_dir / f".tmp-{artifact_hash}-{uuid.uuid4().hex}"
            if should_compress:
                with gzip.open(tmp_path, "wb") as f:
                    f.write(raw_bytes)
            else:
                tmp_path.write_bytes(raw_bytes)
            os.replace(tmp_path, full_path)

        with self.connect() as conn:
            conn.execute(
                """
                INSERT INTO artifacts (
                    artifact_hash, storage_rel_path, byte_size, media_type, is_compressed, created_at_ms
                ) VALUES (?, ?, ?, ?, ?, ?)
                ON CONFLICT(artifact_hash) DO NOTHING
                """,
                (artifact_hash, rel_path, len(raw_bytes), media_type, is_compressed, now_ms()),
            )
        return artifact_hash

    def read_artifact_json(self, artifact_hash: str | None) -> Any:
        if not artifact_hash:
            return None
        with self.connect() as conn:
            row = conn.execute(
                "SELECT storage_rel_path, is_compressed FROM artifacts WHERE artifact_hash = ?",
                (artifact_hash,),
            ).fetchone()
        if not row:
            return None
        filename = Path(row["storage_rel_path"]).name
        full_path = self.artifacts_dir / filename
        if not full_path.exists():
            return None
        raw = full_path.read_bytes()
        if row["is_compressed"] == 1 or filename.endswith(".gz"):
            raw = gzip.decompress(raw)
        try:
            return json.loads(raw.decode("utf-8"))
        except Exception:
            return raw.decode("utf-8", errors="replace")

    def get_run(self, run_id: str) -> dict[str, Any] | None:
        with self.connect() as conn:
            row = conn.execute("SELECT * FROM runs WHERE run_id = ?", (run_id,)).fetchone()
            return dict(row) if row else None

    def get_steps(self, run_id: str) -> list[dict[str, Any]]:
        with self.connect() as conn:
            rows = conn.execute(
                "SELECT * FROM steps WHERE run_id = ? ORDER BY step_index ASC",
                (run_id,),
            ).fetchall()
            return [dict(r) for r in rows]

    def get_assertions(self, run_id: str) -> list[dict[str, Any]]:
        with self.connect() as conn:
            rows = conn.execute(
                "SELECT * FROM replay_assertions WHERE run_id = ? ORDER BY COALESCE(step_index, -1) ASC",
                (run_id,),
            ).fetchall()
            return [dict(r) for r in rows]

    def ensure_run(
        self,
        run_id: str,
        *,
        parent_run_id: str | None = None,
        forked_from_step: int | None = None,
        session_key: str | None = None,
        status: str = "running",
        started_at_ms: int | None = None,
        tags: dict[str, Any] | None = None,
    ) -> None:
        with self.connect() as conn:
            conn.execute(
                """
                INSERT INTO runs (
                    run_id, parent_run_id, forked_from_step, session_key,
                    status, started_at_ms, tags_json
                ) VALUES (?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(run_id) DO NOTHING
                """,
                (
                    run_id,
                    parent_run_id,
                    forked_from_step,
                    session_key,
                    status,
                    started_at_ms or now_ms(),
                    json.dumps(tags or {}),
                ),
            )

    def insert_step(self, step: dict[str, Any]) -> None:
        with self.connect() as conn:
            conn.execute(
                """
                INSERT INTO steps (
                    step_id, run_id, step_index, parent_step_id, kind, name,
                    target_url, method, request_hash, response_hash, replay_mode,
                    status_code, started_at_ms, ttft_ms, duration_ms,
                    input_tokens, output_tokens, cost_usd, is_side_effect, error_message
                ) VALUES (
                    :step_id, :run_id, :step_index, :parent_step_id, :kind, :name,
                    :target_url, :method, :request_hash, :response_hash, :replay_mode,
                    :status_code, :started_at_ms, :ttft_ms, :duration_ms,
                    :input_tokens, :output_tokens, :cost_usd, :is_side_effect, :error_message
                )
                """,
                step,
            )

    def finalize_run(
        self,
        run_id: str,
        *,
        status: str,
        error_message: str | None = None,
        ended_at_ms: int | None = None,
    ) -> dict[str, Any]:
        with self.connect() as conn:
            conn.execute(
                """
                UPDATE runs SET
                    status = ?,
                    error_message = ?,
                    ended_at_ms = ?,
                    total_steps = (SELECT COUNT(*) FROM steps WHERE run_id = ?),
                    total_input_tokens = (SELECT COALESCE(SUM(input_tokens), 0) FROM steps WHERE run_id = ?),
                    total_output_tokens = (SELECT COALESCE(SUM(output_tokens), 0) FROM steps WHERE run_id = ?),
                    total_cost_usd = (SELECT COALESCE(SUM(cost_usd), 0.0) FROM steps WHERE run_id = ?)
                WHERE run_id = ?
                """,
                (
                    status,
                    error_message,
                    ended_at_ms or now_ms(),
                    run_id,
                    run_id,
                    run_id,
                    run_id,
                    run_id,
                ),
            )
            row = conn.execute("SELECT * FROM runs WHERE run_id = ?", (run_id,)).fetchone()
            return dict(row) if row else {}

    def insert_assertion(self, assertion: dict[str, Any]) -> None:
        with self.connect() as conn:
            conn.execute(
                """
                INSERT INTO replay_assertions (
                    assertion_id, run_id, step_index, assertion_type,
                    spec_json, passed, actual_summary, evaluated_at_ms
                ) VALUES (
                    :assertion_id, :run_id, :step_index, :assertion_type,
                    :spec_json, :passed, :actual_summary, :evaluated_at_ms
                )
                """,
                assertion,
            )
