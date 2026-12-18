import React, { useEffect, useState } from 'react';
import { getArtifact } from '../api/client';
import type { StepRecord } from '../types';

interface ArtifactViewerProps {
  step: StepRecord | null;
}

export const ArtifactViewer: React.FC<ArtifactViewerProps> = ({ step }) => {
  const [tab, setTab] = useState<'response' | 'request'>('response');
  const [payload, setPayload] = useState<unknown>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const activeHash =
    tab === 'request' ? step?.request_hash ?? null : step?.response_hash ?? null;

  useEffect(() => {
    if (!activeHash) {
      setPayload(null);
      setError(null);
      return;
    }
    let cancelled = false;
    setLoading(true);
    setError(null);
    getArtifact(activeHash)
      .then((data) => {
        if (!cancelled) setPayload(data);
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
  }, [activeHash]);

  if (!step) {
    return (
      <div className="artifact-panel empty-state">
        Select a step in the waterfall to inspect its redacted request/response &amp; SSE artifacts.
      </div>
    );
  }

  const formatted = payload !== null ? JSON.stringify(payload, null, 2) : '';
  const isSseObject =
    typeof payload === 'object' &&
    payload !== null &&
    (payload as Record<string, unknown>).stream === true;
  const reconstructedText = isSseObject
    ? String((payload as Record<string, unknown>).reconstructed_text ?? '')
    : null;
  const isPartial =
    isSseObject && Boolean((payload as Record<string, unknown>).partial);

  const handleCopy = () => {
    if (!formatted) return;
    navigator.clipboard.writeText(formatted).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    });
  };

  return (
    <section className="artifact-panel">
      <div className="artifact-header">
        <div className="artifact-title">
          <h3>
            Step #{step.step_index}: {step.name}
          </h3>
          <span className="muted-caption">
            {step.method} {step.target_url}
          </span>
        </div>
        <div className="artifact-tabs">
          <button
            type="button"
            className={`tab-btn ${tab === 'response' ? 'active' : ''}`}
            onClick={() => setTab('response')}
          >
            Response Artifact
          </button>
          <button
            type="button"
            className={`tab-btn ${tab === 'request' ? 'active' : ''}`}
            onClick={() => setTab('request')}
          >
            Request Artifact
          </button>
          <button
            type="button"
            className="btn btn-xs btn-secondary"
            onClick={handleCopy}
            disabled={!formatted}
          >
            {copied ? 'Copied!' : 'Copy JSON'}
          </button>
        </div>
      </div>

      <div className="artifact-meta-bar">
        <span>
          SHA-256: <code>{activeHash ?? 'none'}</code>
        </span>
        <span className="muted-caption">
          Auth headers (Authorization, x-api-key) are automatically redacted before persistence.
        </span>
      </div>

      {isPartial && (
        <div className="alert-banner alert-warn">
          Partial SSE stream captured: connection closed or errored mid-stream. Reassembled chunks shown below.
        </div>
      )}

      {reconstructedText && tab === 'response' && (
        <div className="sse-preview">
          <div className="sse-preview-label">Reconstructed SSE Stream Output</div>
          <pre className="sse-text">{reconstructedText}</pre>
        </div>
      )}

      {loading && <div className="muted-caption">Loading content-addressed artifact...</div>}
      {error && <div className="alert-banner alert-err">{error}</div>}
      {!loading && !error && !activeHash && (
        <div className="empty-state">No {tab} artifact recorded for this step.</div>
      )}
      {!loading && !error && formatted && (
        <pre className="json-code">{formatted}</pre>
      )}
    </section>
  );
};
