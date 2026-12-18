use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::artifacts::ArtifactStore;
use crate::db::TraceDb;
use crate::models::{RunRecord, StepRecord};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PayloadFieldDiff {
    pub path: String,
    pub op: String, // "added" | "removed" | "changed"
    pub base_value: Option<Value>,
    pub target_value: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepDiffItem {
    pub alignment_status: String, // "unchanged" | "changed" | "added" | "removed"
    pub base_step: Option<StepRecord>,
    pub target_step: Option<StepRecord>,
    pub request_hash_changed: bool,
    pub response_hash_changed: bool,
    pub status_code_delta: Option<(Option<i64>, Option<i64>)>,
    pub input_tokens_delta: i64,
    pub output_tokens_delta: i64,
    pub ttft_ms_delta: Option<i64>,
    pub duration_ms_delta: Option<i64>,
    pub cost_usd_delta: f64,
    pub request_diff: Vec<PayloadFieldDiff>,
    pub response_diff: Vec<PayloadFieldDiff>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunDiffSummary {
    pub total_steps_base: usize,
    pub total_steps_target: usize,
    pub unchanged_steps: usize,
    pub changed_steps: usize,
    pub added_steps: usize,
    pub removed_steps: usize,
    pub input_tokens_delta: i64,
    pub output_tokens_delta: i64,
    pub total_cost_usd_delta: f64,
    pub total_duration_ms_delta: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunDiffResponse {
    pub base_run: RunRecord,
    pub target_run: RunRecord,
    pub summary: RunDiffSummary,
    pub steps: Vec<StepDiffItem>,
}

/// Computes structural JSON diffs between two values (capped to avoid pathological payloads).
pub fn structural_json_diff(
    base: Option<&Value>,
    target: Option<&Value>,
    prefix: &str,
    out: &mut Vec<PayloadFieldDiff>,
    max_diffs: usize,
) {
    if out.len() >= max_diffs {
        return;
    }
    match (base, target) {
        (None, None) => {}
        (None, Some(t)) => {
            out.push(PayloadFieldDiff {
                path: if prefix.is_empty() { "/".into() } else { prefix.into() },
                op: "added".into(),
                base_value: None,
                target_value: Some(t.clone()),
            });
        }
        (Some(b), None) => {
            out.push(PayloadFieldDiff {
                path: if prefix.is_empty() { "/".into() } else { prefix.into() },
                op: "removed".into(),
                base_value: Some(b.clone()),
                target_value: None,
            });
        }
        (Some(b), Some(t)) if b == t => {}
        (Some(Value::Object(bm)), Some(Value::Object(tm))) => {
            let mut keys: Vec<&String> = bm.keys().chain(tm.keys()).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                if out.len() >= max_diffs {
                    break;
                }
                let child_path = format!("{prefix}/{k}");
                structural_json_diff(bm.get(k), tm.get(k), &child_path, out, max_diffs);
            }
        }
        (Some(Value::Array(ba)), Some(Value::Array(ta))) => {
            let max_len = ba.len().max(ta.len());
            for i in 0..max_len {
                if out.len() >= max_diffs {
                    break;
                }
                let child_path = format!("{prefix}/{i}");
                structural_json_diff(ba.get(i), ta.get(i), &child_path, out, max_diffs);
            }
        }
        (Some(b), Some(t)) => {
            out.push(PayloadFieldDiff {
                path: if prefix.is_empty() { "/".into() } else { prefix.into() },
                op: "changed".into(),
                base_value: Some(b.clone()),
                target_value: Some(t.clone()),
            });
        }
    }
}

/// Aligns two step sequences resiliently even when post-fork step counts diverge.
/// Strategy:
/// 1. Lock identical prefix steps sharing `step_index` and `(kind, name)`.
/// 2. Align remaining suffix using LCS weighted by `(kind, name)` match, so inserted,
///    removed, or shifted steps are cleanly paired without cascading false diffs.
pub fn align_steps<'a>(
    base: &'a [StepRecord],
    target: &'a [StepRecord],
) -> Vec<(Option<&'a StepRecord>, Option<&'a StepRecord>)> {
    let mut pairs = Vec::new();

    // 1. Greedy prefix alignment where step_index, kind, and name match
    let mut p = 0;
    while p < base.len() && p < target.len() {
        let b = &base[p];
        let t = &target[p];
        if b.step_index == t.step_index && b.kind == t.kind && b.name == t.name {
            pairs.push((Some(b), Some(t)));
            p += 1;
        } else {
            break;
        }
    }

    let b_rem = &base[p..];
    let t_rem = &target[p..];
    if b_rem.is_empty() && t_rem.is_empty() {
        return pairs;
    }

    // 2. DP LCS over (kind, name) for resilient post-fork alignment
    let m = b_rem.len();
    let n = t_rem.len();
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            let same_identity =
                b_rem[i].kind == t_rem[j].kind && b_rem[i].name == t_rem[j].name;
            if same_identity {
                dp[i][j] = 1 + dp[i + 1][j + 1];
            } else {
                dp[i][j] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    let mut i = 0;
    let mut j = 0;
    while i < m && j < n {
        let same_identity = b_rem[i].kind == t_rem[j].kind && b_rem[i].name == t_rem[j].name;
        if same_identity {
            pairs.push((Some(&b_rem[i]), Some(&t_rem[j])));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            pairs.push((Some(&b_rem[i]), None));
            i += 1;
        } else {
            pairs.push((None, Some(&t_rem[j])));
            j += 1;
        }
    }
    while i < m {
        pairs.push((Some(&b_rem[i]), None));
        i += 1;
    }
    while j < n {
        pairs.push((None, Some(&t_rem[j])));
        j += 1;
    }

    pairs
}

fn load_artifact_json(db: &TraceDb, store: &ArtifactStore, hash: Option<&str>) -> Option<Value> {
    let h = hash?;
    let rec = db.get_artifact(h).ok().flatten()?;
    let bytes = store.read_artifact(&rec).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn compute_run_diff(
    db: &TraceDb,
    store: &ArtifactStore,
    base_run: RunRecord,
    target_run: RunRecord,
) -> rusqlite::Result<RunDiffResponse> {
    let base_steps = db.get_steps(&base_run.run_id)?;
    let target_steps = db.get_steps(&target_run.run_id)?;
    let aligned = align_steps(&base_steps, &target_steps);

    let mut items = Vec::with_capacity(aligned.len());
    let mut unchanged_steps = 0usize;
    let mut changed_steps = 0usize;
    let mut added_steps = 0usize;
    let mut removed_steps = 0usize;

    for (b_opt, t_opt) in aligned {
        match (b_opt, t_opt) {
            (Some(b), Some(t)) => {
                let req_changed = b.request_hash != t.request_hash;
                let resp_changed = b.response_hash != t.response_hash;
                let status_changed = b.status_code != t.status_code;
                let err_changed = b.error_message != t.error_message;
                let is_changed = req_changed || resp_changed || status_changed || err_changed;

                let mut request_diff = Vec::new();
                if req_changed {
                    let bj = load_artifact_json(db, store, Some(&b.request_hash));
                    let tj = load_artifact_json(db, store, Some(&t.request_hash));
                    structural_json_diff(bj.as_ref(), tj.as_ref(), "", &mut request_diff, 64);
                }

                let mut response_diff = Vec::new();
                if resp_changed {
                    let bj = load_artifact_json(db, store, b.response_hash.as_deref());
                    let tj = load_artifact_json(db, store, t.response_hash.as_deref());
                    structural_json_diff(bj.as_ref(), tj.as_ref(), "", &mut response_diff, 64);
                }

                if is_changed {
                    changed_steps += 1;
                } else {
                    unchanged_steps += 1;
                }

                items.push(StepDiffItem {
                    alignment_status: if is_changed {
                        "changed".into()
                    } else {
                        "unchanged".into()
                    },
                    base_step: Some(b.clone()),
                    target_step: Some(t.clone()),
                    request_hash_changed: req_changed,
                    response_hash_changed: resp_changed,
                    status_code_delta: if status_changed {
                        Some((b.status_code, t.status_code))
                    } else {
                        None
                    },
                    input_tokens_delta: t.input_tokens - b.input_tokens,
                    output_tokens_delta: t.output_tokens - b.output_tokens,
                    ttft_ms_delta: match (b.ttft_ms, t.ttft_ms) {
                        (Some(bv), Some(tv)) => Some(tv - bv),
                        _ => None,
                    },
                    duration_ms_delta: match (b.duration_ms, t.duration_ms) {
                        (Some(bv), Some(tv)) => Some(tv - bv),
                        _ => None,
                    },
                    cost_usd_delta: ((t.cost_usd - b.cost_usd) * 1_000_000.0).round() / 1_000_000.0,
                    request_diff,
                    response_diff,
                });
            }
            (None, Some(t)) => {
                added_steps += 1;
                items.push(StepDiffItem {
                    alignment_status: "added".into(),
                    base_step: None,
                    target_step: Some(t.clone()),
                    request_hash_changed: true,
                    response_hash_changed: true,
                    status_code_delta: Some((None, t.status_code)),
                    input_tokens_delta: t.input_tokens,
                    output_tokens_delta: t.output_tokens,
                    ttft_ms_delta: t.ttft_ms,
                    duration_ms_delta: t.duration_ms,
                    cost_usd_delta: t.cost_usd,
                    request_diff: Vec::new(),
                    response_diff: Vec::new(),
                });
            }
            (Some(b), None) => {
                removed_steps += 1;
                items.push(StepDiffItem {
                    alignment_status: "removed".into(),
                    base_step: Some(b.clone()),
                    target_step: None,
                    request_hash_changed: true,
                    response_hash_changed: true,
                    status_code_delta: Some((b.status_code, None)),
                    input_tokens_delta: -b.input_tokens,
                    output_tokens_delta: -b.output_tokens,
                    ttft_ms_delta: b.ttft_ms.map(|v| -v),
                    duration_ms_delta: b.duration_ms.map(|v| -v),
                    cost_usd_delta: -b.cost_usd,
                    request_diff: Vec::new(),
                    response_diff: Vec::new(),
                });
            }
            (None, None) => {}
        }
    }

    let base_dur: i64 = base_steps.iter().filter_map(|s| s.duration_ms).sum();
    let target_dur: i64 = target_steps.iter().filter_map(|s| s.duration_ms).sum();

    let summary = RunDiffSummary {
        total_steps_base: base_steps.len(),
        total_steps_target: target_steps.len(),
        unchanged_steps,
        changed_steps,
        added_steps,
        removed_steps,
        input_tokens_delta: target_run.total_input_tokens - base_run.total_input_tokens,
        output_tokens_delta: target_run.total_output_tokens - base_run.total_output_tokens,
        total_cost_usd_delta: ((target_run.total_cost_usd - base_run.total_cost_usd) * 1_000_000.0)
            .round()
            / 1_000_000.0,
        total_duration_ms_delta: target_dur - base_dur,
    };

    Ok(RunDiffResponse {
        base_run,
        target_run,
        summary,
        steps: items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_step(idx: i64, kind: &str, name: &str) -> StepRecord {
        StepRecord {
            step_id: format!("s_{idx}_{name}"),
            run_id: "r".into(),
            step_index: idx,
            parent_step_id: None,
            kind: kind.into(),
            name: name.into(),
            target_url: "http://example".into(),
            method: "POST".into(),
            request_hash: format!("req_{name}"),
            response_hash: Some(format!("res_{name}")),
            replay_mode: "live".into(),
            status_code: Some(200),
            started_at_ms: 1000 + idx,
            ttft_ms: Some(20),
            duration_ms: Some(100),
            input_tokens: 10,
            output_tokens: 20,
            cost_usd: 0.001,
            is_side_effect: 0,
            error_message: None,
        }
    }

    #[test]
    fn test_divergent_step_alignment() {
        let base = vec![
            mk_step(0, "llm_call", "plan"),
            mk_step(1, "tool_call", "fetch_jira"),
            mk_step(2, "llm_call", "summarize"),
        ];
        // Fork inserted an extra retry/guardrail step before summarize and added a final step
        let target = vec![
            mk_step(0, "llm_call", "plan"),
            mk_step(1, "tool_call", "fetch_jira"),
            mk_step(2, "guardrail", "pii_check"),
            mk_step(3, "llm_call", "summarize"),
            mk_step(4, "tool_call", "notify"),
        ];
        let aligned = align_steps(&base, &target);
        assert_eq!(aligned.len(), 5);
        assert!(aligned[0].0.is_some() && aligned[0].1.is_some());
        assert!(aligned[1].0.is_some() && aligned[1].1.is_some());
        // guardrail is added
        assert!(aligned[2].0.is_none() && aligned[2].1.unwrap().name == "pii_check");
        // summarize matched cleanly despite index shift!
        assert_eq!(aligned[3].0.unwrap().name, "summarize");
        assert_eq!(aligned[3].1.unwrap().name, "summarize");
        // notify is added
        assert!(aligned[4].0.is_none() && aligned[4].1.unwrap().name == "notify");
    }
}
