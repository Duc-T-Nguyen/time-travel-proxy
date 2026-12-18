import React from 'react';
import type { RunRecord } from '../types';

interface RunListProps {
  runs: RunRecord[];
  total: number;
  selectedRunId: string | null;
  statusFilter: string;
  hasMore: boolean;
  loading: boolean;
  onSelectRun: (runId: string) => void;
  onStatusFilterChange: (status: string) => void;
  onLoadMore: () => void;
}

function formatTime(ms: number): string {
  return new Date(ms).toLocaleTimeString([], {
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  });
}

export const RunList: React.FC<RunListProps> = ({
  runs,
  total,
  selectedRunId,
  statusFilter,
  hasMore,
  loading,
  onSelectRun,
  onStatusFilterChange,
  onLoadMore,
}) => {
  return (
    <aside className="sidebar">
      <div className="sidebar-header">
        <div>
          <h2>Captured Runs</h2>
          <span className="muted-caption">{total} total</span>
        </div>
        <select
          className="status-select"
          value={statusFilter}
          onChange={(e) => onStatusFilterChange(e.target.value)}
          aria-label="Filter runs by status"
        >
          <option value="">All statuses</option>
          <option value="failed">Failed</option>
          <option value="completed">Completed</option>
          <option value="running">Running</option>
          <option value="cancelled">Cancelled</option>
        </select>
      </div>

      <div className="run-items">
        {runs.length === 0 && !loading && (
          <div className="empty-state">
            No runs captured yet. Run <code>make seed</code> or send requests via{' '}
            <code>:8080/proxy/...</code>.
          </div>
        )}
        {runs.map((run) => {
          const isSelected = run.run_id === selectedRunId;
          const isFork = Boolean(run.parent_run_id);
          return (
            <button
              key={run.run_id}
              type="button"
              className={`run-card ${isSelected ? 'selected' : ''}`}
              onClick={() => onSelectRun(run.run_id)}
            >
              <div className="run-card-top">
                <span className={`status-dot status-${run.status}`} />
                <span className="run-id-text" title={run.run_id}>
                  {run.run_id}
                </span>
                <span className={`pill pill-${run.status}`}>{run.status}</span>
              </div>

              {isFork && (
                <div className="fork-lineage">
                  ↳ forked from <code>{run.parent_run_id}</code> @ step {run.forked_from_step}
                </div>
              )}

              <div className="run-card-meta">
                <span>{run.total_steps} steps</span>
                <span>
                  {run.total_input_tokens + run.total_output_tokens} tok
                </span>
                <span>${run.total_cost_usd.toFixed(5)}</span>
                <span>{formatTime(run.started_at_ms)}</span>
              </div>
            </button>
          );
        })}

        {hasMore && (
          <button
            type="button"
            className="btn btn-secondary load-more-btn"
            disabled={loading}
            onClick={onLoadMore}
          >
            {loading ? 'Loading...' : 'Load older runs'}
          </button>
        )}
      </div>
    </aside>
  );
};
