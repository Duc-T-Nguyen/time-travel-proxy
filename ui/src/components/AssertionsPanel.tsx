import React from 'react';
import type { ReplayAssertionRecord } from '../types';

interface AssertionsPanelProps {
  assertions: ReplayAssertionRecord[];
}

export const AssertionsPanel: React.FC<AssertionsPanelProps> = ({ assertions }) => {
  if (assertions.length === 0) return null;

  const passedCount = assertions.filter((a) => a.passed === 1).length;

  return (
    <section className="assertions-panel">
      <div className="assertions-header">
        <h3>Replay Regression Assertions</h3>
        <span
          className={`pill ${
            passedCount === assertions.length ? 'pill-completed' : 'pill-failed'
          }`}
        >
          {passedCount} / {assertions.length} Passed
        </span>
      </div>

      <div className="assertions-grid">
        {assertions.map((a) => (
          <div
            key={a.assertion_id}
            className={`assertion-card ${a.passed === 1 ? 'assertion-pass' : 'assertion-fail'}`}
          >
            <div className="assertion-top">
              <span className={`pill ${a.passed === 1 ? 'pill-completed' : 'pill-failed'}`}>
                {a.passed === 1 ? 'PASS' : 'FAIL'}
              </span>
              <code>{a.assertion_type}</code>
              <span className="muted-caption">
                {a.step_index !== null ? `Step #${a.step_index}` : 'Run-level'}
              </span>
            </div>
            <div className="assertion-summary">{a.actual_summary}</div>
            <code className="assertion-spec">{a.spec_json}</code>
          </div>
        ))}
      </div>
    </section>
  );
};
