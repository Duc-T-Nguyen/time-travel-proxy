# Time-Travel Debugging & Replay Proxy for LLM Agents

A local-first **HTTP/SSE reverse proxy**, **SQLite WAL + content-addressed artifact store**, **checkpoint fork & replay engine**, and **trace diff/inspector web UI** for debugging non-deterministic LLM agent and tool-calling runs.

Engineers can capture full multi-step runs with zero streaming stalls, fork execution at any step `N`, reuse cached prefix artifacts (`0..N-1`) without re-calling upstream APIs, mutate requests with RFC 6902 JSON Patches or mock tool responses, block unsafe external side effects by default, evaluate regression assertions, and inspect aligned step-by-step diffs.

---

## System Architecture

```text
  LLM Agent / Client
         │  HTTP / SSE (X-TT-Run-Id, X-TT-Step-Kind, X-TT-Side-Effect)
         ▼
┌──────────────────────────────────────────────────────────┐
│  Rust Proxy & Control API  (axum + tokio)  :8080         │
│  ├─ Zero-stall CapturingStream (TTFT + partial SSE Drop) │
│  ├─ Auth header redaction + Canonical SHA-256 hashing    │
│  ├─ Bounded mpsc async persistence worker                │
│  └─ /api/v1/{runs,artifacts,fork,diff,events}            │
└──────────────┬─────────────────────────┬─────────────────┘
               │                         │ POST /internal/replay
               ▼                         ▼
┌──────────────────────────────┐  ┌─────────────────────────────────┐
│ Shared Local Storage         │  │ Python Replay Engine  :8081     │
│ ├─ ./data/traces.db (WAL)    │◄─┤ ├─ Prefix reuse (cached_artifact│
│ └─ ./data/artifacts/<sha>.gz │  │ ├─ RFC 6902 JSON Patch engine   │
└──────────────▲───────────────┘  │ ├─ Context propagation to LLM   │
               │                  │ ├─ Side-effect guard (HTTP 423) │
               │ REST / SSE       │ └─ 6-type Assertion evaluator   │
┌──────────────┴───────────────┐  └─────────────────────────────────┘
│ React + TypeScript Inspector │
│ & Side-by-Side Diff UI :5173 │
└──────────────────────────────┘
```

---

## Quickstart

### Option 1: Single-Command Local Startup (`Makefile`)

Prerequisites: Rust (`cargo`), Python 3.11+, Node 20+ (`npm`).

```bash
# Install UI dependencies once
make install-ui

# Seed sample failure trace + start Runner (:8081), Rust Proxy (:8080), and UI (:5173)
make dev
```

Open **http://127.0.0.1:5173** in your browser. You will immediately see the seeded **`run_release_triage_001`** failure trace (a 5-step Release-Notes Triage Agent hitting a `503 Service Unavailable` Jira error at Step 2 and holding a side-effecting Slack post at Step 4):

1. Click **Fork @ #2** on Step 2 (`jira_fetch_release_blockers`).
2. Click **"Fix Jira 503 + Patch Step 3 JSON + Guard Slack"** to load the preset (or customize your own RFC 6902 patches, mock responses, and assertions).
3. Click **Fork & Replay (202 Accepted)**.
4. Observe Steps `0..1` reused (`CACHED`), Step `2` mocked (`MOCKED` `200 OK`), Step `3` replayed live via SSE with propagated Jira blocker context, Step `4` safely blocked (`423 BLOCKED` because `is_side_effect = 1` and `block_side_effects = true`), and all regression assertions evaluated.
5. Click **Compare with Parent** to open the side-by-side diff view with token/latency/cost deltas and structural JSON payload diffs.

### Option 2: Docker Compose

```bash
docker compose up --build
```

### Live Streaming Capture Demo

With `make dev` running, send a live 3-step SSE + tool-calling run through the Rust proxy:

```bash
make demo
```

---

## Proxy Tracing Headers

Send requests to `http://127.0.0.1:8080/proxy/<path>` (or `/v1/<path>`):

| Header | Purpose | Default |
|---|---|---|
| `X-TT-Upstream` | Upstream base URL (e.g. `https://api.openai.com`) | `TT_DEFAULT_UPSTREAM` |
| `X-TT-Run-Id` | Groups steps into a single agent run | Auto-generated UUID |
| `X-TT-Step-Kind` | `llm_call`, `tool_call`, `retriever`, `guardrail`, `custom` | Inferred from path |
| `X-TT-Step-Name` | Human-readable step name (e.g. `jira_fetch_release_blockers`) | `<METHOD> <path>` |
| `X-TT-Side-Effect` | `true` / `1` marks external writes blocked during replay | `0` |
| `X-TT-Session-Key` | Optional session identifier | `null` |
| `X-TT-Finish-Run` | `completed`, `failed`, or `cancelled` to finalize run | none |

`Authorization`, `x-api-key`, `api-key`, `cookie`, and `proxy-authorization` are forwarded upstream but **always redacted to `[REDACTED]` before artifact persistence**.

---

## Control API Reference (`/api/v1`)

- `GET /api/v1/runs?limit=50&cursor=<run_id>&status=<status>` — Keyset-paginated run list.
- `GET /api/v1/runs/{run_id}` — Run metadata, ordered `steps`, and `assertions`.
- `GET /api/v1/artifacts/{artifact_hash}` — Raw JSON or reconstructed SSE payload (`404` if missing/pruned).
- `POST /api/v1/runs/{run_id}/fork` — Creates forked run, dispatches replay asynchronously, returns `202 Accepted` with `forked_run_id`, `status_url`, and `events_url`.
- `GET /api/v1/runs/{run_id}/diff?against={other_run_id}` — Resiliently aligned per-step comparison of hashes, status codes, token/latency/cost deltas, and structural JSON diffs.

---

## Running Tests

```bash
make test
```

Runs both the Rust proxy test suite (`cargo test`: WAL mode, atomic concurrent `step_index` allocation, auth redaction, canonical hashing, partial SSE stream disconnect capture, divergent post-fork diff alignment) and the Python replay engine test suite (`unittest`: RFC 6902 all 6 ops, end-to-end fork replay, context propagation, side-effect `423` blocking, and all 6 assertion types).

---

## Architecture Decision Record (ADR)

### ADR-001: Rust (`axum` + `tokio`) Streaming Proxy with Bounded Async Persistence
- **Context:** LLM agents rely on low-latency Server-Sent Events (SSE) token streams. Synchronous disk writes or SQLite lock contention on the proxy hot path directly degrades Time-To-First-Token (`ttft_ms`) and causes jitter.
- **Decision:** Implement the proxy in Rust using `axum` + `reqwest::Response::bytes_stream()` wrapped in a zero-stall `CapturingStream` that forwards chunks immediately to the client while tapping bytes into a bounded in-memory buffer. All filesystem writes and SQLite WAL commits happen on a dedicated background worker fed by a bounded `tokio::sync::mpsc::channel` (`try_send`). A Rust `Drop` guard guarantees that mid-stream client disconnects or upstream resets still persist partial reassembled SSE payloads and error metadata.
- **Trade-off:** Under extreme sustained disk saturation where the bounded queue fills, trace telemetry drops gracefully rather than stalling live agent traffic (availability over trace completeness).

### ADR-002: SQLite WAL Mode + Content-Addressed Artifact Store
- **Context:** Multi-step agent traces contain large JSON/SSE payloads (tens of KiB to MiB per call) that bloat SQLite B-tree pages and slow down index scans on `runs` and `steps`.
- **Decision:** Keep SQLite (`PRAGMA journal_mode = WAL; synchronous = NORMAL; foreign_keys = ON;`) strictly for relational metadata, lineage, metrics, and assertions. Store payloads externally in `./data/artifacts/<sha256>.json` (with transparent gzip compression above 8 KiB) written atomically via temp-file + rename.
- **Trade-off:** Artifact deduplication across forked prefix replays is automatic and O(1), and the Rust proxy and Python replay engine share the local WAL database concurrently with zero external infrastructure.

### ADR-003: Arrival-Time Atomic `step_index` Allocation & Canonical Semantic Hashing
- **Context:** Agents frequently fan out parallel tool calls that complete out of order. Relying on completion timestamps produces non-deterministic step ordering and `UNIQUE (run_id, step_index)` collisions. Similarly, volatile HTTP metadata (`request_id`, `timestamp`, `system_fingerprint`) breaks hash equality across equivalent replays.
- **Decision:** Allocate `step_index` atomically at request *arrival* via a per-`run_id` `AtomicI64` initialized from `MAX(step_index) + 1` in SQLite. Compute `request_hash` and `response_hash` by recursively sorting JSON object keys and stripping known volatile and sensitive auth fields before SHA-256 hashing.

### ADR-004: Default-Deny Side-Effect Isolation During Replay
- **Context:** Replaying a production agent trace that includes external mutations (Slack announcements, Jira transitions, database writes, payment charges) risks severe real-world side effects.
- **Decision:** Every step carries an explicit `is_side_effect` flag (`0` or `1`). Fork requests default to `block_side_effects: true`. During replay, any unmocked step with `is_side_effect = 1` is intercepted before touching the network, recorded with HTTP `423 Locked` and a synthetic blocked artifact, unless the caller supplies an explicit `override_response` mock or opts in via `allow_side_effect_steps`.

### ADR-005: Resilient Post-Fork Step Alignment for Divergent Diffs
- **Context:** Mutating a prompt or mocking a tool failure often causes downstream agent execution to diverge in step count (e.g., skipping retry loops or inserting a guardrail step). Naive index-by-index diffing produces noisy cascading mismatches for every subsequent step.
- **Decision:** The diff engine locks matching prefix steps by `(step_index, kind, name)` and aligns post-fork suffixes via Longest Common Subsequence (LCS) over `(kind, name)`, surfacing inserted, removed, shifted, and modified steps cleanly alongside recursive structural JSON diffs.
