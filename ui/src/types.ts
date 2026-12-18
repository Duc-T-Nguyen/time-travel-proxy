export type RunStatus = 'running' | 'completed' | 'failed' | 'cancelled';
export type StepKind = 'llm_call' | 'tool_call' | 'retriever' | 'guardrail' | 'custom';
export type ReplayMode = 'live' | 'cached_artifact' | 'mock_override';
export type AssertionType =
  | 'json_schema'
  | 'regex_match'
  | 'max_cost_usd'
  | 'max_latency_ms'
  | 'tool_name_eq'
  | 'custom_expr';

export interface RunRecord {
  run_id: string;
  parent_run_id: string | null;
  forked_from_step: number | null;
  session_key: string | null;
  status: RunStatus;
  started_at_ms: number;
  ended_at_ms: number | null;
  total_steps: number;
  total_input_tokens: number;
  total_output_tokens: number;
  total_cost_usd: number;
  tags_json: string;
  error_message: string | null;
}

export interface StepRecord {
  step_id: string;
  run_id: string;
  step_index: number;
  parent_step_id: string | null;
  kind: StepKind;
  name: string;
  target_url: string;
  method: string;
  request_hash: string;
  response_hash: string | null;
  replay_mode: ReplayMode;
  status_code: number | null;
  started_at_ms: number;
  ttft_ms: number | null;
  duration_ms: number | null;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  is_side_effect: number;
  error_message: string | null;
}

export interface ReplayAssertionRecord {
  assertion_id: string;
  run_id: string;
  step_index: number | null;
  assertion_type: AssertionType;
  spec_json: string;
  passed: number;
  actual_summary: string | null;
  evaluated_at_ms: number;
}

export interface RunListResponse {
  runs: RunRecord[];
  next_cursor: string | null;
  total: number;
}

export interface RunDetailResponse {
  run: RunRecord;
  steps: StepRecord[];
  assertions: ReplayAssertionRecord[];
}

export interface StepMutationInput {
  step_index: number;
  patch_request_json?: Array<Record<string, unknown>>;
  override_response?: {
    status_code: number;
    body: unknown;
    headers?: Record<string, string>;
  };
}

export interface AssertionSpecInput {
  step_index: number | null;
  assertion_type: AssertionType;
  spec: Record<string, unknown>;
}

export interface ForkRequestPayload {
  fork_at_step: number;
  prefix_policy: 'reuse_recorded';
  mutations: StepMutationInput[];
  block_side_effects: boolean;
  allow_side_effect_steps?: number[];
  assertions: AssertionSpecInput[];
  tags?: Record<string, unknown>;
}

export interface ForkAcceptedResponse {
  forked_run_id: string;
  parent_run_id: string;
  forked_from_step: number;
  status: string;
  status_url: string;
  events_url: string;
}

export interface PayloadFieldDiff {
  path: string;
  op: 'added' | 'removed' | 'changed';
  base_value: unknown;
  target_value: unknown;
}

export interface StepDiffItem {
  alignment_status: 'unchanged' | 'changed' | 'added' | 'removed';
  base_step: StepRecord | null;
  target_step: StepRecord | null;
  request_hash_changed: boolean;
  response_hash_changed: boolean;
  status_code_delta: [number | null, number | null] | null;
  input_tokens_delta: number;
  output_tokens_delta: number;
  ttft_ms_delta: number | null;
  duration_ms_delta: number | null;
  cost_usd_delta: number;
  request_diff: PayloadFieldDiff[];
  response_diff: PayloadFieldDiff[];
}

export interface RunDiffResponse {
  base_run: RunRecord;
  target_run: RunRecord;
  summary: {
    total_steps_base: number;
    total_steps_target: number;
    unchanged_steps: number;
    changed_steps: number;
    added_steps: number;
    removed_steps: number;
    input_tokens_delta: number;
    output_tokens_delta: number;
    total_cost_usd_delta: number;
    total_duration_ms_delta: number;
  };
  steps: StepDiffItem[];
}
