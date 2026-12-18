use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub run_id: String,
    pub parent_run_id: Option<String>,
    pub forked_from_step: Option<i64>,
    pub session_key: Option<String>,
    pub status: String,
    pub started_at_ms: i64,
    pub ended_at_ms: Option<i64>,
    pub total_steps: i64,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_cost_usd: f64,
    pub tags_json: String,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepRecord {
    pub step_id: String,
    pub run_id: String,
    pub step_index: i64,
    pub parent_step_id: Option<String>,
    pub kind: String,
    pub name: String,
    pub target_url: String,
    pub method: String,
    pub request_hash: String,
    pub response_hash: Option<String>,
    pub replay_mode: String,
    pub status_code: Option<i64>,
    pub started_at_ms: i64,
    pub ttft_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost_usd: f64,
    pub is_side_effect: i64,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub artifact_hash: String,
    pub storage_rel_path: String,
    pub byte_size: i64,
    pub media_type: String,
    pub is_compressed: i64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayAssertionRecord {
    pub assertion_id: String,
    pub run_id: String,
    pub step_index: Option<i64>,
    pub assertion_type: String,
    pub spec_json: String,
    pub passed: i64,
    pub actual_summary: Option<String>,
    pub evaluated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunListResponse {
    pub runs: Vec<RunRecord>,
    pub next_cursor: Option<String>,
    pub total: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunDetailResponse {
    pub run: RunRecord,
    pub steps: Vec<StepRecord>,
    pub assertions: Vec<ReplayAssertionRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepMutation {
    pub step_index: i64,
    #[serde(default)]
    pub patch_request_json: Option<Vec<Value>>,
    #[serde(default)]
    pub override_response: Option<OverrideResponse>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverrideResponse {
    #[serde(default = "default_ok_status")]
    pub status_code: i64,
    #[serde(default)]
    pub headers: Option<serde_json::Map<String, Value>>,
    pub body: Value,
    #[serde(default)]
    pub media_type: Option<String>,
}

fn default_ok_status() -> i64 {
    200
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssertionSpecInput {
    #[serde(default)]
    pub step_index: Option<i64>,
    pub assertion_type: String,
    pub spec: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForkRequest {
    pub fork_at_step: i64,
    #[serde(default = "default_prefix_policy")]
    pub prefix_policy: String,
    #[serde(default)]
    pub mutations: Vec<StepMutation>,
    #[serde(default = "default_block_side_effects")]
    pub block_side_effects: bool,
    #[serde(default)]
    pub allow_side_effect_steps: Vec<i64>,
    #[serde(default)]
    pub assertions: Vec<AssertionSpecInput>,
    #[serde(default)]
    pub tags: Option<Value>,
}

fn default_prefix_policy() -> String {
    "reuse_recorded".to_string()
}

fn default_block_side_effects() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForkAcceptedResponse {
    pub forked_run_id: String,
    pub parent_run_id: String,
    pub forked_from_step: i64,
    pub status: String,
    pub status_url: String,
    pub events_url: String,
}

/// Async persistence messages processed off the streaming hot path.
#[derive(Debug)]
pub enum PersistEvent {
    EnsureRun {
        run_id: String,
        session_key: Option<String>,
        started_at_ms: i64,
        tags_json: String,
    },
    RecordStep {
        step: StepRecord,
        request_payload: Vec<u8>,
        request_media_type: String,
        response_payload: Option<Vec<u8>>,
        response_media_type: String,
        mark_run_status: Option<(String, Option<String>)>,
    },
}
