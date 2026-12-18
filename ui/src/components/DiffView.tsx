import React, { useEffect, useState } from 'react';
import { diffRuns } from '../api/client';
import type { PayloadFieldDiff, RunDiffResponse, RunRecord, StepDiffItem } from '../types';

interface DiffViewProps {
  runs: RunRecord[];
  initialBaseId: string;
  initialTargetId: string;
  onClose: () => void;
}

function formatSigned(n: number, suffix = ''): string {
  if (n > 0) return `+${n}${suffix}`;
  return `${n}${suffix}`;
}

function formatCostDelta(d: number): string {
  const sign = d > 0 ? '+' : '';
  return `${sign}$${d.toFixed(6)}`;
}

const FieldDiffTable: React.FC<{ title: string; diffs: PayloadFieldDiff[] }> = ({
  title,
  diffs,
}) => {
  if (diffs.length === 0) return null;
  return (
    <div className="field-diff-block">
      <div className="field-diff-title">{title}</div>
      <table className="diff-table">
        <thead>
          <tr>
            <th>Op</th>
            <th>Path</th>
            <th>Baseline</th>
            <th>Forked / Target</th>
          </tr>
        </thead>
        <tbody>
          {diffs.map((d, i) => (
            <tr key={`${d.path}-${i}`} className={`diff-op-${d.op}`}>
              <td>
                <span className={`pill pill-diff-${d.op}`}>{d.op}</span>
              </td>
              <td>
                <code>{d.path}</code>
              </td>
              <td>
                <pre className="diff-val">
                  {d.base_value !== undefined && d.base_value !== null
                    ? JSON.stringify(d.base_value, null, 2)
                    : '—'}
                </pre>
              </td>
              <td>
                <pre className="diff-val">
                  {d.target_value !== undefined && d.target_value !== null
                    ? JSON.stringify(d.target_value, null, 2)
                    : '—'}
                </pre>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
};

export const DiffView: React.FC<DiffViewProps> = ({
  runs,
  initialBaseId,
  initialTargetId,
  onClose,
}) => {
  const [baseId, setBaseId] = useState(initialBaseId);
  const [targetId, setTargetId] = useState(initialTargetId);
  const [diff, setDiff] = useState<RunDiffResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [expandedIdx, setExpandedIdx] = useState<Record<number, boolean>>({});

  useEffect(() => {
    if (!baseId || !targetId) return;
    let cancelled = false;
    setLoading(true);
    setError(null);
    diffRuns(baseId, targetId)
      .then((res) => {
        if (!cancelled) {
          setDiff(res);
          // Auto-expand changed steps
          const auto: Record<number, boolean> = {};
          res.steps.forEach((s, i) => {
            if (s.alignment_status === 'changed') auto[i] = true;
          });
          setExpandedIdx(auto);
        }
      })
      .catch((err: Error) => {
        if (!cancelled) setError(err.message);
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [baseId, targetId]);

  const toggleExpand = (idx: number) => {
    setExpandedIdx((prev) => ({ ...prev, [idx]: !prev[idx] }));
  };

  return (
    <section className="diff-view">
      <div className="diff-toolbar">
        <div className="diff-selectors">
          <label>
            <span>Baseline Run</span>
            <select value={baseId} onChange={(e) => setBaseId(e.target.value)}>
              {runs.map((r) => (
                <option key={r.run_id} value={r.run_id}>
                  {r.run_id} ({r.status}, {r.total_steps} steps)
                </option>
              ))}
            </select>
          </label>
          <span className="diff-vs">vs</span>
          <label>
            <span>Target / Forked Run</span>
            <select value={targetId} onChange={(e) => setTargetId(e.target.value)}>
              {runs.map((r) => (
                <option key={r.run_id} value={r.run_id}>
                  {r.run_id} ({r.status}, {r.total_steps} steps)
                </option>
              ))}
            </select>
          </label>
        </div>
        <button type="button" className="btn btn-secondary" onClick={onClose}>
          Back to Inspector
        </button>
      </div>

      {loading && <div className="empty-state">Computing aligned step diff...</div>}
      {error && <div className="alert-banner alert-err">{error}</div>}

      {diff && !loading && (
        <>
          <div className="kpi-strip">
            <div className="kpi-card">
              <div className="kpi-label">Steps (Base → Target)</div>
              <div className="kpi-value">
                {diff.summary.total_steps_base} → {diff.summary.total_steps_target}
              </div>
              <div className="muted-caption">
                {diff.summary.unchanged_steps} same · {diff.summary.changed_steps} changed ·{' '}
                +{diff.summary.added_steps} / -{diff.summary.removed_steps}
              </div>
            </div>
            <div className="kpi-card">
              <div className="kpi-label">Token Delta</div>
              <div className="kpi-value">
                {formatSigned(diff.summary.input_tokens_delta)} in /{' '}
                {formatSigned(diff.summary.output_tokens_delta)} out
              </div>
            </div>
            <div className="kpi-card">
              <div className="kpi-label">Latency Delta</div>
              <div className="kpi-value">
                {formatSigned(diff.summary.total_duration_ms_delta, 'ms')}
              </div>
            </div>
            <div className="kpi-card">
              <div className="kpi-label">Cost Delta</div>
              <div className="kpi-value">
                {formatCostDelta(diff.summary.total_cost_usd_delta)}
              </div>
            </div>
          </div>

          <div className="diff-steps-list">
            {diff.steps.map((item: StepDiffItem, idx: number) => {
              const title = item.target_step?.name ?? item.base_step?.name ?? 'step';
              const kind = item.target_step?.kind ?? item.base_step?.kind ?? 'custom';
              const hasPayloadDiffs =
                item.request_diff.length > 0 || item.response_diff.length > 0;
              const isOpen = Boolean(expandedIdx[idx]);

              return (
                <div
                  key={`${idx}-${title}`}
                  className={`diff-step-card diff-align-${item.alignment_status}`}
                >
                  <div
                    className="diff-step-header"
                    onClick={() => hasPayloadDiffs && toggleExpand(idx)}
                    role="button"
                    tabIndex={0}
                  >
                    <div className="diff-step-left">
                      <span className={`pill pill-diff-${item.alignment_status}`}>
                        {item.alignment_status.toUpperCase()}
                      </span>
                      <span className={`kind-badge kind-${kind}`}>{kind}</span>
                      <strong>{title}</strong>
                      <span className="muted-caption">
                        {item.base_step ? `base #${item.base_step.step_index}` : '—'} →{' '}
                        {item.target_step ? `target #${item.target_step.step_index}` : '—'}
                      </span>
                    </div>

                    <div className="diff-step-deltas">
                      {item.status_code_delta && (
                        <span className="delta-chip">
                          HTTP {item.status_code_delta[0] ?? '—'} →{' '}
                          {item.status_code_delta[1] ?? '—'}
                        </span>
                      )}
                      {item.duration_ms_delta !== null && (
                        <span className="delta-chip">
                          {formatSigned(item.duration_ms_delta, 'ms')}
                        </span>
                      )}
                      {(item.input_tokens_delta !== 0 ||
                        item.output_tokens_delta !== 0) && (
                        <span className="delta-chip">
                          {formatSigned(
                            item.input_tokens_delta + item.output_tokens_delta,
                            ' tok'
                          )}
                        </span>
                      )}
                      {hasPayloadDiffs && (
                        <span className="muted-caption">
                          {isOpen ? '▾ Hide JSON diff' : '▸ Inspect JSON diff'}
                        </span>
                      )}
                    </div>
                  </div>

                  <div className="diff-step-columns">
                    <div className="diff-col">
                      <div className="diff-col-label">Baseline</div>
                      {item.base_step ? (
                        <div className="diff-col-meta">
                          <span>Mode: {item.base_step.replay_mode}</span>
                          <span>HTTP: {item.base_step.status_code ?? '—'}</span>
                          <span>Dur: {item.base_step.duration_ms ?? '—'}ms</span>
                          <code>req:{item.base_step.request_hash.slice(0, 10)}</code>
                          <code>
                            res:{item.base_step.response_hash?.slice(0, 10) ?? 'none'}
                          </code>
                        </div>
                      ) : (
                        <div className="muted-caption">Not present in baseline run</div>
                      )}
                    </div>
                    <div className="diff-col">
                      <div className="diff-col-label">Target / Forked</div>
                      {item.target_step ? (
                        <div className="diff-col-meta">
                          <span>Mode: {item.target_step.replay_mode}</span>
                          <span>HTTP: {item.target_step.status_code ?? '—'}</span>
                          <span>Dur: {item.target_step.duration_ms ?? '—'}ms</span>
                          <code>req:{item.target_step.request_hash.slice(0, 10)}</code>
                          <code>
                            res:{item.target_step.response_hash?.slice(0, 10) ?? 'none'}
                          </code>
                        </div>
                      ) : (
                        <div className="muted-caption">Removed in target run</div>
                      )}
                    </div>
                  </div>

                  {isOpen && hasPayloadDiffs && (
                    <div className="diff-payload-wrap">
                      <FieldDiffTable title="Request Payload Diff" diffs={item.request_diff} />
                      <FieldDiffTable title="Response Payload Diff" diffs={item.response_diff} />
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </>
      )}
    </section>
  );
};
