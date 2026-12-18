import React, { useCallback, useEffect, useState } from 'react';
import { checkHealth, getRunDetail, listRuns } from './api/client';
import { ArtifactViewer } from './components/ArtifactViewer';
import { AssertionsPanel } from './components/AssertionsPanel';
import { DiffView } from './components/DiffView';
import { ForkModal } from './components/ForkModal';
import { RunList } from './components/RunList';
import { StepWaterfall } from './components/StepWaterfall';
import type {
  ForkAcceptedResponse,
  RunDetailResponse,
  RunRecord,
  StepRecord,
} from './types';

export const App: React.FC = () => {
  const [proxyOnline, setProxyOnline] = useState<boolean | null>(null);
  const [runs, setRuns] = useState<RunRecord[]>([]);
  const [totalRuns, setTotalRuns] = useState(0);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [statusFilter, setStatusFilter] = useState('');
  const [loadingRuns, setLoadingRuns] = useState(false);

  const [selectedRunId, setSelectedRunId] = useState<string | null>(null);
  const [detail, setDetail] = useState<RunDetailResponse | null>(null);
  const [selectedStep, setSelectedStep] = useState<StepRecord | null>(null);

  const [viewMode, setViewMode] = useState<'inspect' | 'diff'>('inspect');
  const [diffPair, setDiffPair] = useState<{ base: string; target: string } | null>(null);
  const [forkModalStep, setForkModalStep] = useState<number | null>(null);
  const [banner, setBanner] = useState<string | null>(null);

  const loadRuns = useCallback(
    async (cursor?: string | null, append = false) => {
      setLoadingRuns(true);
      try {
        const res = await listRuns({
          limit: 50,
          cursor: cursor ?? null,
          status: statusFilter || null,
        });
        setRuns((prev) => (append ? [...prev, ...res.runs] : res.runs));
        setNextCursor(res.next_cursor);
        setTotalRuns(res.total);
        if (!append && !selectedRunId && res.runs.length > 0) {
          setSelectedRunId(res.runs[0].run_id);
        }
      } catch (err) {
        setBanner(`Failed loading runs: ${(err as Error).message}`);
      } finally {
        setLoadingRuns(false);
      }
    },
    [statusFilter, selectedRunId]
  );

  const loadRunDetail = useCallback(async (runId: string) => {
    try {
      const res = await getRunDetail(runId);
      setDetail(res);
      setSelectedStep((prev) => {
        if (prev && res.steps.some((s) => s.step_id === prev.step_id)) {
          return res.steps.find((s) => s.step_id === prev.step_id) ?? null;
        }
        return res.steps[0] ?? null;
      });
    } catch (err) {
      setBanner(`Failed loading run detail: ${(err as Error).message}`);
    }
  }, []);

  useEffect(() => {
    checkHealth()
      .then(() => setProxyOnline(true))
      .catch(() => setProxyOnline(false));
  }, []);

  useEffect(() => {
    loadRuns(null, false);
  }, [statusFilter]);

  useEffect(() => {
    if (selectedRunId) {
      loadRunDetail(selectedRunId);
    }
  }, [selectedRunId, loadRunDetail]);

  const handleForkCreated = (accepted: ForkAcceptedResponse) => {
    setForkModalStep(null);
    setBanner(
      `Replay accepted (202): ${accepted.forked_run_id} forked from ${accepted.parent_run_id} @ step #${accepted.forked_from_step}. Tracking replay...`
    );

    // Poll until replay completes (typically < 1s)
    let attempts = 0;
    const timer = window.setInterval(async () => {
      attempts += 1;
      try {
        const res = await getRunDetail(accepted.forked_run_id);
        if (res.run.status !== 'running' || attempts >= 25) {
          window.clearInterval(timer);
          await loadRuns(null, false);
          setSelectedRunId(accepted.forked_run_id);
          setDetail(res);
          setSelectedStep(res.steps[accepted.forked_from_step] ?? res.steps[0] ?? null);
          setBanner(
            `Forked replay ${accepted.forked_run_id} finished (${res.run.status}). Click "Compare with Parent" to inspect step-by-step diffs.`
          );
        }
      } catch {
        if (attempts >= 25) window.clearInterval(timer);
      }
    }, 300);
  };

  const openDiff = () => {
    if (runs.length < 2) {
      setBanner('Capture or fork at least two runs to open side-by-side diff.');
      return;
    }
    const current = detail?.run ?? runs[0];
    const base = current.parent_run_id ?? runs.find((r) => r.run_id !== current.run_id)?.run_id ?? current.run_id;
    const target = current.run_id === base ? runs.find((r) => r.run_id !== base)?.run_id ?? base : current.run_id;
    setDiffPair({ base, target });
    setViewMode('diff');
  };

  const run = detail?.run ?? null;

  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="brand">
          <span className="brand-dot" />
          <h1>Time-Travel Proxy</h1>
          <span className="brand-sub">LLM Agent Trace Inspector &amp; Checkpoint Replay</span>
        </div>

        <div className="topbar-actions">
          <span className={`health-pill ${proxyOnline ? 'online' : 'offline'}`}>
            {proxyOnline === null ? 'Checking proxy...' : proxyOnline ? 'Proxy Online :8080' : 'Proxy Offline'}
          </span>
          <button
            type="button"
            className="btn btn-secondary"
            onClick={() => {
              loadRuns(null, false);
              if (selectedRunId) loadRunDetail(selectedRunId);
            }}
          >
            Refresh
          </button>
          <button type="button" className="btn btn-secondary" onClick={openDiff}>
            Diff Runs
          </button>
          {run && (
            <button
              type="button"
              className="btn btn-primary"
              onClick={() => setForkModalStep(Math.min(2, Math.max(0, (detail?.steps.length ?? 1) - 1)))}
            >
              Fork &amp; Replay
            </button>
          )}
        </div>
      </header>

      {banner && (
        <div className="top-banner">
          <span>{banner}</span>
          <button type="button" className="btn btn-xs btn-secondary" onClick={() => setBanner(null)}>
            Dismiss
          </button>
        </div>
      )}

      <div className="workspace">
        <RunList
          runs={runs}
          total={totalRuns}
          selectedRunId={selectedRunId}
          statusFilter={statusFilter}
          hasMore={Boolean(nextCursor)}
          loading={loadingRuns}
          onSelectRun={(rid) => {
            setSelectedRunId(rid);
            setViewMode('inspect');
          }}
          onStatusFilterChange={(st) => setStatusFilter(st)}
          onLoadMore={() => loadRuns(nextCursor, true)}
        />

        <main className="main-pane">
          {viewMode === 'diff' && diffPair ? (
            <DiffView
              runs={runs}
              initialBaseId={diffPair.base}
              initialTargetId={diffPair.target}
              onClose={() => setViewMode('inspect')}
            />
          ) : run && detail ? (
            <>
              <section className="run-summary-bar">
                <div className="run-summary-title">
                  <div>
                    <div className="run-title-row">
                      <h2>{run.run_id}</h2>
                      <span className={`pill pill-${run.status}`}>{run.status}</span>
                      {run.parent_run_id && (
                        <button
                          type="button"
                          className="btn btn-xs btn-outline"
                          onClick={() => {
                            setDiffPair({ base: run.parent_run_id!, target: run.run_id });
                            setViewMode('diff');
                          }}
                        >
                          Compare with Parent ({run.parent_run_id})
                        </button>
                      )}
                    </div>
                    <div className="muted-caption">
                      Session: <code>{run.session_key ?? 'none'}</code> · Tags:{' '}
                      <code>{run.tags_json}</code>
                    </div>
                  </div>
                </div>

                <div className="kpi-strip compact">
                  <div className="kpi-card">
                    <div className="kpi-label">Steps</div>
                    <div className="kpi-value">{run.total_steps}</div>
                  </div>
                  <div className="kpi-card">
                    <div className="kpi-label">Tokens (In / Out)</div>
                    <div className="kpi-value">
                      {run.total_input_tokens} / {run.total_output_tokens}
                    </div>
                  </div>
                  <div className="kpi-card">
                    <div className="kpi-label">Total Cost</div>
                    <div className="kpi-value">${run.total_cost_usd.toFixed(6)}</div>
                  </div>
                  <div className="kpi-card">
                    <div className="kpi-label">Lineage</div>
                    <div className="kpi-value">
                      {run.parent_run_id ? `Fork @ #${run.forked_from_step}` : 'Root Run'}
                    </div>
                  </div>
                </div>

                {run.error_message && (
                  <div className="alert-banner alert-err">{run.error_message}</div>
                )}
              </section>

              <StepWaterfall
                steps={detail.steps}
                selectedStepId={selectedStep?.step_id ?? null}
                forkedFromStep={run.forked_from_step}
                onSelectStep={setSelectedStep}
                onForkFromStep={(idx) => setForkModalStep(idx)}
              />

              <AssertionsPanel assertions={detail.assertions} />

              <ArtifactViewer step={selectedStep} />
            </>
          ) : (
            <div className="empty-state">
              Select a captured run from the sidebar to inspect its steps, artifacts, and replay options.
            </div>
          )}
        </main>
      </div>

      {forkModalStep !== null && run && detail && (
        <ForkModal
          runId={run.run_id}
          steps={detail.steps}
          initialForkStep={forkModalStep}
          onClose={() => setForkModalStep(null)}
          onForkCreated={handleForkCreated}
        />
      )}
    </div>
  );
};

export default App;
