import React, { useState } from 'react';
import { forkRun } from '../api/client';
import type {
  AssertionSpecInput,
  ForkAcceptedResponse,
  StepMutationInput,
  StepRecord,
} from '../types';

interface ForkModalProps {
  runId: string;
  steps: StepRecord[];
  initialForkStep: number;
  onClose: () => void;
  onForkCreated: (accepted: ForkAcceptedResponse) => void;
}

const DEFAULT_MOCK_PRESET_MUTATIONS: StepMutationInput[] = [
  {
    step_index: 2,
    override_response: {
      status_code: 200,
      body: {
        fix_version: 'v2.14.0',
        blockers: [
          {
            key: 'REL-402',
            severity: 'P0',
            status: 'Open',
            summary: 'Migration script 042 locks user_sessions table for >90s on prod replicas',
          },
          {
            key: 'SEC-118',
            severity: 'P1',
            status: 'In Review',
            summary: 'Verify PKCE downgrade protection before external rollout',
          },
        ],
      },
    },
  },
  {
    step_index: 3,
    patch_request_json: [
      { op: 'replace', path: '/temperature', value: 0.0 },
      { op: 'add', path: '/response_format', value: { type: 'json_object' } },
    ],
  },
];

const DEFAULT_PRESET_ASSERTIONS: AssertionSpecInput[] = [
  {
    step_index: 3,
    assertion_type: 'json_schema',
    spec: {
      type: 'object',
      required: ['release_version', 'go_no_go', 'open_blockers'],
      properties: {
        go_no_go: { type: 'string', enum: ['GO', 'NO_GO'] },
        open_blockers: { type: 'array', minItems: 1 },
      },
    },
  },
  {
    step_index: 3,
    assertion_type: 'regex_match',
    spec: { pattern: 'REL-402' },
  },
  {
    step_index: null,
    assertion_type: 'max_cost_usd',
    spec: { max_cost_usd: 0.05 },
  },
  {
    step_index: 4,
    assertion_type: 'custom_expr',
    spec: { expr: "status_code == 423 and response['blocked'] == True" },
  },
];

export const ForkModal: React.FC<ForkModalProps> = ({
  runId,
  steps,
  initialForkStep,
  onClose,
  onForkCreated,
}) => {
  const [forkAtStep, setForkAtStep] = useState<number>(initialForkStep);
  const [blockSideEffects, setBlockSideEffects] = useState<boolean>(true);
  const [mutationsJson, setMutationsJson] = useState<string>(
    JSON.stringify(
      initialForkStep === 2 && runId === 'run_release_triage_001'
        ? DEFAULT_MOCK_PRESET_MUTATIONS
        : [],
      null,
      2
    )
  );
  const [assertionsJson, setAssertionsJson] = useState<string>(
    JSON.stringify(
      initialForkStep === 2 && runId === 'run_release_triage_001'
        ? DEFAULT_PRESET_ASSERTIONS
        : [
            {
              step_index: null,
              assertion_type: 'max_cost_usd',
              spec: { max_cost_usd: 0.05 },
            },
          ],
      null,
      2
    )
  );
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const applyTriagePreset = () => {
    setForkAtStep(2);
    setBlockSideEffects(true);
    setMutationsJson(JSON.stringify(DEFAULT_MOCK_PRESET_MUTATIONS, null, 2));
    setAssertionsJson(JSON.stringify(DEFAULT_PRESET_ASSERTIONS, null, 2));
    setError(null);
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);

    let mutations: StepMutationInput[];
    let assertions: AssertionSpecInput[];
    try {
      mutations = JSON.parse(mutationsJson);
      if (!Array.isArray(mutations)) throw new Error('mutations must be a JSON array');
    } catch (err) {
      setError(`Invalid mutations JSON: ${(err as Error).message}`);
      return;
    }

    try {
      assertions = JSON.parse(assertionsJson);
      if (!Array.isArray(assertions)) throw new Error('assertions must be a JSON array');
    } catch (err) {
      setError(`Invalid assertions JSON: ${(err as Error).message}`);
      return;
    }

    setSubmitting(true);
    try {
      const accepted = await forkRun(runId, {
        fork_at_step: forkAtStep,
        prefix_policy: 'reuse_recorded',
        mutations,
        block_side_effects: blockSideEffects,
        assertions,
        tags: { forked_from_ui: true, fork_at_step: forkAtStep },
      });
      onForkCreated(accepted);
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setSubmitting(false);
    }
  };

  const sideEffectStepsAfterFork = steps.filter(
    (s) => s.step_index >= forkAtStep && s.is_side_effect === 1
  );

  return (
    <div className="modal-backdrop" role="dialog" aria-modal="true">
      <div className="modal-card">
        <div className="modal-header">
          <div>
            <h2>Checkpoint Fork &amp; Replay</h2>
            <span className="muted-caption">
              Parent run: <code>{runId}</code> — steps <code>0..{Math.max(0, forkAtStep - 1)}</code> reused from cached artifacts
            </span>
          </div>
          <button type="button" className="btn btn-xs btn-secondary" onClick={onClose}>
            ✕
          </button>
        </div>

        <form onSubmit={handleSubmit} className="modal-body">
          <div className="preset-bar">
            <span>Quick demo preset:</span>
            <button
              type="button"
              className="btn btn-xs btn-outline"
              onClick={applyTriagePreset}
            >
              Fix Jira 503 + Patch Step 3 JSON + Guard Slack
            </button>
          </div>

          <div className="form-row">
            <label className="form-field">
              <span>Fork At Step</span>
              <select
                value={forkAtStep}
                onChange={(e) => setForkAtStep(Number(e.target.value))}
              >
                {steps.map((s) => (
                  <option key={s.step_id} value={s.step_index}>
                    #{s.step_index} — {s.name} ({s.kind}, HTTP {s.status_code ?? '—'})
                  </option>
                ))}
              </select>
            </label>

            <label className="checkbox-field">
              <input
                type="checkbox"
                checked={blockSideEffects}
                onChange={(e) => setBlockSideEffects(e.target.checked)}
              />
              <div>
                <strong>Block side-effect steps (recommended)</strong>
                <div className="muted-caption">
                  Prevents live external writes on steps flagged <code>is_side_effect = 1</code>
                </div>
              </div>
            </label>
          </div>

          {sideEffectStepsAfterFork.length > 0 && (
            <div className={`alert-banner ${blockSideEffects ? 'alert-info' : 'alert-warn'}`}>
              {blockSideEffects
                ? `Safety guard active: ${sideEffectStepsAfterFork
                    .map((s) => `#${s.step_index} (${s.name})`)
                    .join(', ')} will be blocked (HTTP 423) unless mocked.`
                : `Warning: block_side_effects is OFF. ${sideEffectStepsAfterFork
                    .map((s) => `#${s.step_index} (${s.name})`)
                    .join(', ')} will hit live upstream endpoints!`}
            </div>
          )}

          <label className="form-field">
            <span>Step Mutations JSON (RFC 6902 patch_request_json / override_response)</span>
            <textarea
              className="code-textarea"
              rows={10}
              value={mutationsJson}
              onChange={(e) => setMutationsJson(e.target.value)}
              spellCheck={false}
            />
          </label>

          <label className="form-field">
            <span>Regression Assertions JSON (json_schema, regex_match, max_cost_usd, max_latency_ms, tool_name_eq, custom_expr)</span>
            <textarea
              className="code-textarea"
              rows={8}
              value={assertionsJson}
              onChange={(e) => setAssertionsJson(e.target.value)}
              spellCheck={false}
            />
          </label>

          {error && <div className="alert-banner alert-err">{error}</div>}

          <div className="modal-footer">
            <button type="button" className="btn btn-secondary" onClick={onClose}>
              Cancel
            </button>
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting ? 'Launching Replay...' : 'Fork & Replay (202 Accepted)'}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
};
