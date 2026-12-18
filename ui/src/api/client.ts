import type {
  ForkAcceptedResponse,
  ForkRequestPayload,
  RunDetailResponse,
  RunDiffResponse,
  RunListResponse,
} from '../types';

const API_BASE = (import.meta.env.VITE_API_BASE as string | undefined) || '';

async function fetchJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(`${API_BASE}${url}`, {
    ...init,
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers || {}),
    },
  });
  if (!res.ok) {
    const text = await res.text();
    let msg = `HTTP ${res.status}`;
    try {
      const parsed = JSON.parse(text);
      msg = parsed.error || msg;
    } catch {
      if (text) msg = text;
    }
    throw new Error(msg);
  }
  return (await res.json()) as T;
}

export async function listRuns(params: {
  limit?: number;
  cursor?: string | null;
  status?: string | null;
}): Promise<RunListResponse> {
  const qs = new URLSearchParams();
  qs.set('limit', String(params.limit ?? 50));
  if (params.cursor) qs.set('cursor', params.cursor);
  if (params.status) qs.set('status', params.status);
  return fetchJson<RunListResponse>(`/api/v1/runs?${qs.toString()}`);
}

export async function getRunDetail(runId: string): Promise<RunDetailResponse> {
  return fetchJson<RunDetailResponse>(`/api/v1/runs/${encodeURIComponent(runId)}`);
}

export async function getArtifact(hash: string): Promise<unknown> {
  return fetchJson<unknown>(`/api/v1/artifacts/${encodeURIComponent(hash)}`);
}

export async function forkRun(
  runId: string,
  payload: ForkRequestPayload
): Promise<ForkAcceptedResponse> {
  return fetchJson<ForkAcceptedResponse>(
    `/api/v1/runs/${encodeURIComponent(runId)}/fork`,
    {
      method: 'POST',
      body: JSON.stringify(payload),
    }
  );
}

export async function diffRuns(
  baseRunId: string,
  againstRunId: string
): Promise<RunDiffResponse> {
  return fetchJson<RunDiffResponse>(
    `/api/v1/runs/${encodeURIComponent(baseRunId)}/diff?against=${encodeURIComponent(againstRunId)}`
  );
}

export async function checkHealth(): Promise<{ status: string; service: string }> {
  return fetchJson<{ status: string; service: string }>('/api/v1/health');
}
