import React from 'react';
import type { StepRecord } from '../types';

interface StepWaterfallProps {
  steps: StepRecord[];
  selectedStepId: string | null;
  forkedFromStep: number | null;
  onSelectStep: (step: StepRecord) => void;
  onForkFromStep: (stepIndex: number) => void;
}

const KIND_LABELS: Record<string, string> = {
  llm_call: 'LLM',
  tool_call: 'TOOL',
  retriever: 'RETRIEVER',
  guardrail: 'GUARDRAIL',
  custom: 'CUSTOM',
};

export const StepWaterfall: React.FC<StepWaterfallProps> = ({
  steps,
  selectedStepId,
  forkedFromStep,
  onSelectStep,
  onForkFromStep,
}) => {
  if (steps.length === 0) {
    return <div className="empty-state">No steps recorded for this run yet.</div>;
  }

  const maxDuration = Math.max(
    100,
    ...steps.map((s) => Math.max(s.duration_ms ?? 0, s.ttft_ms ?? 0))
  );

  return (
    <div className="waterfall-container">
      <div className="waterfall-header">
        <h3>Execution Waterfall</h3>
        <div className="waterfall-legend">
          <span className="legend-item">
            <span className="swatch swatch-ttft" /> TTFT
          </span>
          <span className="legend-item">
            <span className="swatch swatch-dur" /> Stream / Body Duration
          </span>
          <span className="legend-item">
            <span className="swatch swatch-side" /> Side Effect
          </span>
        </div>
      </div>

      <div className="waterfall-table">
        {steps.map((step) => {
          const isSelected = step.step_id === selectedStepId;
          const dur = Math.max(0, step.duration_ms ?? 0);
          const ttft = Math.min(dur, Math.max(0, step.ttft_ms ?? 0));
          const ttftPct = Math.max(ttft > 0 ? 2 : 0, (ttft / maxDuration) * 100);
          const totalPct = Math.max(dur > 0 ? 4 : 1, (dur / maxDuration) * 100);
          const remPct = Math.max(0, totalPct - ttftPct);

          const isBlocked = step.status_code === 423;
          const isError =
            Boolean(step.error_message) ||
            (step.status_code !== null && step.status_code >= 400);
          const isForkBoundary =
            forkedFromStep !== null && step.step_index === forkedFromStep;

          return (
            <div
              key={step.step_id}
              className={`waterfall-row ${isSelected ? 'selected' : ''} ${
                isBlocked ? 'row-blocked' : isError ? 'row-error' : ''
              } ${isForkBoundary ? 'row-fork-boundary' : ''}`}
              onClick={() => onSelectStep(step)}
              role="button"
              tabIndex={0}
              onKeyDown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') onSelectStep(step);
              }}
            >
              <div className="wf-col-step">
                <span className="step-idx">#{step.step_index}</span>
                <span className={`kind-badge kind-${step.kind}`}>
                  {KIND_LABELS[step.kind] || step.kind}
                </span>
                <div className="step-title-wrap">
                  <div className="step-name-line">
                    <span className="step-name">{step.name}</span>
                    {step.is_side_effect === 1 && (
                      <span
                        className="badge badge-side-effect"
                        title="Marked is_side_effect=1: blocked by default during replay"
                      >
                        SIDE EFFECT
                      </span>
                    )}
                    <span className={`badge badge-mode-${step.replay_mode}`}>
                      {step.replay_mode === 'cached_artifact'
                        ? 'CACHED'
                        : step.replay_mode === 'mock_override'
                        ? 'MOCKED'
                        : 'LIVE'}
                    </span>
                    {isForkBoundary && (
                      <span className="badge badge-fork-pt">FORK POINT</span>
                    )}
                  </div>
                  {step.error_message && (
                    <div className="step-error-snippet">{step.error_message}</div>
                  )}
                </div>
              </div>

              <div className="wf-col-status">
                <span
                  className={`http-pill ${
                    isBlocked
                      ? 'http-423'
                      : step.status_code && step.status_code >= 500
                      ? 'http-5xx'
                      : step.status_code && step.status_code >= 400
                      ? 'http-4xx'
                      : 'http-2xx'
                  }`}
                >
                  {isBlocked ? '423 BLOCKED' : step.status_code ?? '—'}
                </span>
              </div>

              <div className="wf-col-bar">
                <div className="bar-track" title={`TTFT: ${ttft}ms | Total: ${dur}ms`}>
                  {ttftPct > 0 && (
                    <div className="bar-ttft" style={{ width: `${ttftPct}%` }} />
                  )}
                  <div
                    className={`bar-dur ${isBlocked ? 'bar-dur-blocked' : isError ? 'bar-dur-err' : ''}`}
                    style={{ width: `${remPct || totalPct}%` }}
                  />
                </div>
                <div className="bar-labels">
                  <span>TTFT {step.ttft_ms !== null ? `${step.ttft_ms}ms` : '—'}</span>
                  <span>{step.duration_ms !== null ? `${step.duration_ms}ms` : '—'}</span>
                </div>
              </div>

              <div className="wf-col-metrics">
                <div>
                  {step.input_tokens > 0 || step.output_tokens > 0
                    ? `${step.input_tokens}→${step.output_tokens} tok`
                    : '—'}
                </div>
                <div className="muted-caption">
                  {step.cost_usd > 0 ? `$${step.cost_usd.toFixed(5)}` : ''}
                </div>
              </div>

              <div className="wf-col-actions">
                <button
                  type="button"
                  className="btn btn-xs btn-outline"
                  onClick={(e) => {
                    e.stopPropagation();
                    onForkFromStep(step.step_index);
                  }}
                >
                  Fork @ #{step.step_index}
                </button>
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
};
