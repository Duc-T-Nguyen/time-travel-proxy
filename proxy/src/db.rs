use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension};

use crate::models::{ArtifactRecord, ReplayAssertionRecord, RunRecord, StepRecord};

const SCHEMA_SQL: &str = r#"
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
"#;

#[derive(Clone)]
pub struct TraceDb {
    db_path: PathBuf,
    step_counters: Arc<Mutex<HashMap<String, Arc<AtomicI64>>>>,
}

impl TraceDb {
    pub fn new(db_path: PathBuf) -> rusqlite::Result<Self> {
        if let Some(parent) = db_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let db = Self {
            db_path,
            step_counters: Arc::new(Mutex::new(HashMap::new())),
        };
        let conn = db.open_conn()?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(db)
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn open_conn(&self) -> rusqlite::Result<Connection> {
        let conn = Connection::open(&self.db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;",
        )?;
        Ok(conn)
    }

    /// Atomically allocates the next `step_index` for `run_id` at request arrival time.
    /// Guarantees monotonic ordering even under concurrent/out-of-order step completions.
    pub fn allocate_step_index(&self, run_id: &str) -> rusqlite::Result<i64> {
        let counter = {
            let mut map = self.step_counters.lock().expect("step_counters poisoned");
            if let Some(existing) = map.get(run_id) {
                existing.clone()
            } else {
                let conn = self.open_conn()?;
                let next_idx: i64 = conn.query_row(
                    "SELECT COALESCE(MAX(step_index), -1) + 1 FROM steps WHERE run_id = ?1",
                    params![run_id],
                    |row| row.get(0),
                )?;
                let atomic = Arc::new(AtomicI64::new(next_idx));
                map.insert(run_id.to_string(), atomic.clone());
                atomic
            }
        };
        Ok(counter.fetch_add(1, Ordering::SeqCst))
    }

    pub fn ensure_run(
        &self,
        run_id: &str,
        session_key: Option<&str>,
        started_at_ms: i64,
        tags_json: &str,
    ) -> rusqlite::Result<()> {
        let conn = self.open_conn()?;
        conn.execute(
            r#"
            INSERT INTO runs (run_id, session_key, status, started_at_ms, tags_json)
            VALUES (?1, ?2, 'running', ?3, ?4)
            ON CONFLICT(run_id) DO NOTHING
            "#,
            params![run_id, session_key, started_at_ms, tags_json],
        )?;
        Ok(())
    }

    pub fn create_forked_run(
        &self,
        forked_run_id: &str,
        parent_run_id: &str,
        forked_from_step: i64,
        session_key: Option<&str>,
        started_at_ms: i64,
        tags_json: &str,
    ) -> rusqlite::Result<()> {
        let conn = self.open_conn()?;
        conn.execute(
            r#"
            INSERT INTO runs (
                run_id, parent_run_id, forked_from_step, session_key,
                status, started_at_ms, tags_json
            ) VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6)
            "#,
            params![
                forked_run_id,
                parent_run_id,
                forked_from_step,
                session_key,
                started_at_ms,
                tags_json
            ],
        )?;
        Ok(())
    }

    pub fn upsert_artifact(&self, artifact: &ArtifactRecord) -> rusqlite::Result<()> {
        let conn = self.open_conn()?;
        conn.execute(
            r#"
            INSERT INTO artifacts (
                artifact_hash, storage_rel_path, byte_size, media_type, is_compressed, created_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(artifact_hash) DO NOTHING
            "#,
            params![
                artifact.artifact_hash,
                artifact.storage_rel_path,
                artifact.byte_size,
                artifact.media_type,
                artifact.is_compressed,
                artifact.created_at_ms
            ],
        )?;
        Ok(())
    }

    pub fn insert_step_and_update_run(
        &self,
        step: &StepRecord,
        mark_run_status: Option<(&str, Option<&str>, i64)>,
    ) -> rusqlite::Result<()> {
        let mut conn = self.open_conn()?;
        let tx = conn.transaction()?;

        tx.execute(
            r#"
            INSERT INTO runs (run_id, status, started_at_ms, tags_json)
            VALUES (?1, 'running', ?2, '{}')
            ON CONFLICT(run_id) DO NOTHING
            "#,
            params![step.run_id, step.started_at_ms],
        )?;

        tx.execute(
            r#"
            INSERT INTO steps (
                step_id, run_id, step_index, parent_step_id, kind, name,
                target_url, method, request_hash, response_hash, replay_mode,
                status_code, started_at_ms, ttft_ms, duration_ms,
                input_tokens, output_tokens, cost_usd, is_side_effect, error_message
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, ?11,
                ?12, ?13, ?14, ?15,
                ?16, ?17, ?18, ?19, ?20
            )
            "#,
            params![
                step.step_id,
                step.run_id,
                step.step_index,
                step.parent_step_id,
                step.kind,
                step.name,
                step.target_url,
                step.method,
                step.request_hash,
                step.response_hash,
                step.replay_mode,
                step.status_code,
                step.started_at_ms,
                step.ttft_ms,
                step.duration_ms,
                step.input_tokens,
                step.output_tokens,
                step.cost_usd,
                step.is_side_effect,
                step.error_message,
            ],
        )?;

        // Recompute aggregate counters from steps so out-of-order inserts stay exact
        tx.execute(
            r#"
            UPDATE runs SET
                total_steps = (SELECT COUNT(*) FROM steps WHERE run_id = ?1),
                total_input_tokens = (SELECT COALESCE(SUM(input_tokens), 0) FROM steps WHERE run_id = ?1),
                total_output_tokens = (SELECT COALESCE(SUM(output_tokens), 0) FROM steps WHERE run_id = ?1),
                total_cost_usd = (SELECT COALESCE(SUM(cost_usd), 0.0) FROM steps WHERE run_id = ?1)
            WHERE run_id = ?1
            "#,
            params![step.run_id],
        )?;

        if let Some((status, err_msg, ended_at)) = mark_run_status {
            tx.execute(
                r#"
                UPDATE runs SET status = ?2, error_message = COALESCE(?3, error_message), ended_at_ms = ?4
                WHERE run_id = ?1
                "#,
                params![step.run_id, status, err_msg, ended_at],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    pub fn update_run_status(
        &self,
        run_id: &str,
        status: &str,
        error_message: Option<&str>,
        ended_at_ms: Option<i64>,
    ) -> rusqlite::Result<()> {
        let conn = self.open_conn()?;
        conn.execute(
            "UPDATE runs SET status = ?2, error_message = ?3, ended_at_ms = COALESCE(?4, ended_at_ms) WHERE run_id = ?1",
            params![run_id, status, error_message, ended_at_ms],
        )?;
        Ok(())
    }

    pub fn list_runs(
        &self,
        limit: i64,
        cursor: Option<&str>,
        status: Option<&str>,
    ) -> rusqlite::Result<(Vec<RunRecord>, Option<String>, i64)> {
        let conn = self.open_conn()?;
        let clamped_limit = limit.clamp(1, 200);

        let total: i64 = if let Some(st) = status {
            conn.query_row(
                "SELECT COUNT(*) FROM runs WHERE status = ?1",
                params![st],
                |r| r.get(0),
            )?
        } else {
            conn.query_row("SELECT COUNT(*) FROM runs", [], |r| r.get(0))?
        };

        // Cursor resolves to (started_at_ms, run_id) for stable descending keyset pagination
        let cursor_anchor: Option<(i64, String)> = if let Some(cid) = cursor {
            conn.query_row(
                "SELECT started_at_ms, run_id FROM runs WHERE run_id = ?1",
                params![cid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
        } else {
            None
        };

        let fetch_limit = clamped_limit + 1;
        let mut runs = Vec::new();

        match (status, cursor_anchor) {
            (Some(st), Some((c_ts, c_id))) => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT run_id, parent_run_id, forked_from_step, session_key, status,
                           started_at_ms, ended_at_ms, total_steps, total_input_tokens,
                           total_output_tokens, total_cost_usd, tags_json, error_message
                    FROM runs
                    WHERE status = ?1
                      AND (started_at_ms < ?2 OR (started_at_ms = ?2 AND run_id < ?3))
                    ORDER BY started_at_ms DESC, run_id DESC
                    LIMIT ?4
                    "#,
                )?;
                let rows = stmt.query_map(params![st, c_ts, c_id, fetch_limit], row_to_run)?;
                for r in rows {
                    runs.push(r?);
                }
            }
            (Some(st), None) => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT run_id, parent_run_id, forked_from_step, session_key, status,
                           started_at_ms, ended_at_ms, total_steps, total_input_tokens,
                           total_output_tokens, total_cost_usd, tags_json, error_message
                    FROM runs
                    WHERE status = ?1
                    ORDER BY started_at_ms DESC, run_id DESC
                    LIMIT ?2
                    "#,
                )?;
                let rows = stmt.query_map(params![st, fetch_limit], row_to_run)?;
                for r in rows {
                    runs.push(r?);
                }
            }
            (None, Some((c_ts, c_id))) => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT run_id, parent_run_id, forked_from_step, session_key, status,
                           started_at_ms, ended_at_ms, total_steps, total_input_tokens,
                           total_output_tokens, total_cost_usd, tags_json, error_message
                    FROM runs
                    WHERE (started_at_ms < ?1 OR (started_at_ms = ?1 AND run_id < ?2))
                    ORDER BY started_at_ms DESC, run_id DESC
                    LIMIT ?3
                    "#,
                )?;
                let rows = stmt.query_map(params![c_ts, c_id, fetch_limit], row_to_run)?;
                for r in rows {
                    runs.push(r?);
                }
            }
            (None, None) => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT run_id, parent_run_id, forked_from_step, session_key, status,
                           started_at_ms, ended_at_ms, total_steps, total_input_tokens,
                           total_output_tokens, total_cost_usd, tags_json, error_message
                    FROM runs
                    ORDER BY started_at_ms DESC, run_id DESC
                    LIMIT ?1
                    "#,
                )?;
                let rows = stmt.query_map(params![fetch_limit], row_to_run)?;
                for r in rows {
                    runs.push(r?);
                }
            }
        }

        let next_cursor = if runs.len() as i64 > clamped_limit {
            runs.pop();
            runs.last().map(|r| r.run_id.clone())
        } else {
            None
        };

        Ok((runs, next_cursor, total))
    }

    pub fn get_run(&self, run_id: &str) -> rusqlite::Result<Option<RunRecord>> {
        let conn = self.open_conn()?;
        conn.query_row(
            r#"
            SELECT run_id, parent_run_id, forked_from_step, session_key, status,
                   started_at_ms, ended_at_ms, total_steps, total_input_tokens,
                   total_output_tokens, total_cost_usd, tags_json, error_message
            FROM runs
            WHERE run_id = ?1
            "#,
            params![run_id],
            row_to_run,
        )
        .optional()
    }

    pub fn get_steps(&self, run_id: &str) -> rusqlite::Result<Vec<StepRecord>> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT step_id, run_id, step_index, parent_step_id, kind, name,
                   target_url, method, request_hash, response_hash, replay_mode,
                   status_code, started_at_ms, ttft_ms, duration_ms,
                   input_tokens, output_tokens, cost_usd, is_side_effect, error_message
            FROM steps
            WHERE run_id = ?1
            ORDER BY step_index ASC
            "#,
        )?;
        let rows = stmt.query_map(params![run_id], |row| {
            Ok(StepRecord {
                step_id: row.get(0)?,
                run_id: row.get(1)?,
                step_index: row.get(2)?,
                parent_step_id: row.get(3)?,
                kind: row.get(4)?,
                name: row.get(5)?,
                target_url: row.get(6)?,
                method: row.get(7)?,
                request_hash: row.get(8)?,
                response_hash: row.get(9)?,
                replay_mode: row.get(10)?,
                status_code: row.get(11)?,
                started_at_ms: row.get(12)?,
                ttft_ms: row.get(13)?,
                duration_ms: row.get(14)?,
                input_tokens: row.get(15)?,
                output_tokens: row.get(16)?,
                cost_usd: row.get(17)?,
                is_side_effect: row.get(18)?,
                error_message: row.get(19)?,
            })
        })?;
        let mut steps = Vec::new();
        for s in rows {
            steps.push(s?);
        }
        Ok(steps)
    }

    pub fn get_assertions(&self, run_id: &str) -> rusqlite::Result<Vec<ReplayAssertionRecord>> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT assertion_id, run_id, step_index, assertion_type, spec_json,
                   passed, actual_summary, evaluated_at_ms
            FROM replay_assertions
            WHERE run_id = ?1
            ORDER BY COALESCE(step_index, -1) ASC, evaluated_at_ms ASC
            "#,
        )?;
        let rows = stmt.query_map(params![run_id], |row| {
            Ok(ReplayAssertionRecord {
                assertion_id: row.get(0)?,
                run_id: row.get(1)?,
                step_index: row.get(2)?,
                assertion_type: row.get(3)?,
                spec_json: row.get(4)?,
                passed: row.get(5)?,
                actual_summary: row.get(6)?,
                evaluated_at_ms: row.get(7)?,
            })
        })?;
        let mut list = Vec::new();
        for a in rows {
            list.push(a?);
        }
        Ok(list)
    }

    pub fn get_artifact(&self, artifact_hash: &str) -> rusqlite::Result<Option<ArtifactRecord>> {
        let conn = self.open_conn()?;
        conn.query_row(
            r#"
            SELECT artifact_hash, storage_rel_path, byte_size, media_type, is_compressed, created_at_ms
            FROM artifacts
            WHERE artifact_hash = ?1
            "#,
            params![artifact_hash],
            |row| {
                Ok(ArtifactRecord {
                    artifact_hash: row.get(0)?,
                    storage_rel_path: row.get(1)?,
                    byte_size: row.get(2)?,
                    media_type: row.get(3)?,
                    is_compressed: row.get(4)?,
                    created_at_ms: row.get(5)?,
                })
            },
        )
        .optional()
    }
}

fn row_to_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunRecord> {
    Ok(RunRecord {
        run_id: row.get(0)?,
        parent_run_id: row.get(1)?,
        forked_from_step: row.get(2)?,
        session_key: row.get(3)?,
        status: row.get(4)?,
        started_at_ms: row.get(5)?,
        ended_at_ms: row.get(6)?,
        total_steps: row.get(7)?,
        total_input_tokens: row.get(8)?,
        total_output_tokens: row.get(9)?,
        total_cost_usd: row.get(10)?,
        tags_json: row.get(11)?,
        error_message: row.get(12)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn test_wal_and_concurrent_step_index_allocation() {
        let tmp = std::env::temp_dir().join(format!("tt_test_{}.db", uuid::Uuid::new_v4()));
        let db = TraceDb::new(tmp.clone()).unwrap();

        let conn = db.open_conn().unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");

        let mut handles = Vec::new();
        for _ in 0..8 {
            let db_clone = db.clone();
            handles.push(thread::spawn(move || {
                db_clone.allocate_step_index("run_concurrent").unwrap()
            }));
        }
        let mut indices: Vec<i64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        indices.sort();
        assert_eq!(indices, vec![0, 1, 2, 3, 4, 5, 6, 7]);

        let _ = fs::remove_file(&tmp);
    }
}
