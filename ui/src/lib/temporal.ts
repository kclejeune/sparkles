import type { ReadonlyURL, ReadonlyURLSearchParams } from '$app/state';
import * as api from './api';
import { branchParam, onBranch, splitTarget, MAIN } from './branches';

export const policies = {
  all: 'All verdicts',
  definiteOnly: 'Definite only',
  definiteOrPossible: 'Definite or possible',
  includeUnknown: 'Definite, possible or unknown',
  outsideOnly: 'Outside only',
  outsideUnknown: 'Outside or unknown',
};
export type Policy = keyof typeof policies;
export type Candidate = { name: string; version: number; digest: string };
export type Selection = {
  datasetId: string;
  branchId: string;
  candidate: Candidate;
  parameters: Record<string, unknown>;
  start: string;
  end?: string;
  policy: Policy;
  profileDigest?: string;
};
export type Row = {
  bindings: Record<string, string | null>;
  temporalVerdict: 'definite' | 'possible' | 'unknown' | 'outside';
  sourceRevision: string | null;
  interval: string | null;
  reason: string | null;
};

export function temporalBody(s: Selection, at: string) {
  const instant = (value: string) => {
    if (
      !/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)$/.test(value) ||
      !Number.isFinite(Date.parse(value))
    )
      throw new Error('Enter a timestamp with seconds and a UTC offset.');
    return Date.parse(value);
  };
  const start = instant(s.start);
  if (s.end !== undefined && instant(s.end) <= start)
    throw new Error('The end must follow the start.');
  if (!s.parameters || Array.isArray(s.parameters) || typeof s.parameters !== 'object')
    throw new Error('Parameters must be a JSON object.');
  if (!Object.hasOwn(policies, s.policy)) throw new Error('Unknown verdict policy.');
  return {
    datasetId: s.datasetId,
    branchId: s.branchId,
    at: at.trim() || 'head',
    candidate: s.candidate,
    profile: 1,
    parameters: s.parameters,
    ...(s.end === undefined ? { validAt: s.start } : { validBetween: [s.start, s.end] }),
    verdictPolicy:
      s.policy === 'all'
        ? undefined
        : s.policy === 'outsideOnly' || s.policy === 'outsideUnknown'
          ? { outsideOnly: { include_unknown: s.policy === 'outsideUnknown' } }
          : s.policy,
  };
}

// Always share the exact response commit, including for head and moving snapshot names.
export function temporalLink(
  url: ReadonlyURL,
  target: string,
  s: Selection,
  commit: number,
  digest: string,
) {
  const { name, branch } = splitTarget(target);
  const p = new URLSearchParams({
    ds: name,
    at: 'commit:' + commit,
    datasetId: s.datasetId,
    branchId: s.branchId,
    profile: '1',
    profileDigest: digest,
    candidate: s.candidate.name,
    candidateVersion: String(s.candidate.version),
    candidateDigest: s.candidate.digest,
    parameters: JSON.stringify(s.parameters),
    verdictPolicy: s.policy,
  });
  if (branch !== MAIN) p.set('branch', branch);
  if (s.end === undefined) p.set('validAt', s.start);
  else p.set('validBetween', [s.start, s.end].join(','));
  for (const key of ['iri', 'tab', 'graph']) {
    const value = url.searchParams.get(key);
    if (value) p.set(key, value);
  }
  return url.pathname + '?' + p;
}

const temporalKeys = [
  'datasetId',
  'branchId',
  'profile',
  'profileDigest',
  'candidate',
  'candidateVersion',
  'candidateDigest',
  'parameters',
  'verdictPolicy',
  'validAt',
  'validBetween',
];

// Use the URL's original scope before a shallow navigation rewrites ds and branch.
// A slider move changes the recorded coordinate independently of these inputs.
export function temporalInputs(p: ReadonlyURLSearchParams, target: string | null): string {
  if (
    !target ||
    (!p.has('validAt') && !p.has('validBetween')) ||
    onBranch(p.get('ds') ?? '', branchParam(p.get('branch'))) !== target
  )
    return '';
  const inputs = new URLSearchParams();
  for (const key of temporalKeys) {
    for (const value of p.getAll(key)) inputs.append(key, value);
  }
  return inputs.toString();
}

export function clearTemporalInputs(p: URLSearchParams) {
  if (p.has('validAt') || p.has('validBetween')) {
    for (const key of temporalKeys) p.delete(key);
  }
}

export function temporalSelection(p: ReadonlyURLSearchParams): Selection | undefined {
  if (!p.has('validAt') && !p.has('validBetween')) return;
  const required = (key: string) => {
    const value = p.get(key);
    if (!value || p.getAll(key).length !== 1) throw new Error('Invalid valid-time link.');
    return value;
  };
  const version = Number(required('candidateVersion'));
  const range = p.has('validBetween') ? required('validBetween').split(',') : [required('validAt')];
  if (
    required('profile') !== '1' ||
    !Number.isSafeInteger(version) ||
    version < 1 ||
    !/^commit:\d+$/.test(required('at')) ||
    (p.has('validBetween') && (range.length !== 2 || p.has('validAt')))
  )
    throw new Error('Invalid valid-time link or unsupported profile.');
  const selection: Selection = {
    datasetId: required('datasetId'),
    branchId: required('branchId'),
    candidate: { name: required('candidate'), version, digest: required('candidateDigest') },
    parameters: JSON.parse(required('parameters')),
    policy: required('verdictPolicy') as Policy,
    profileDigest: required('profileDigest'),
    start: range[0],
    end: range[1],
  };
  temporalBody(selection, required('at'));
  return selection;
}

export async function projectValidity(
  target: string,
  at: string,
  s: Selection,
  signal: AbortSignal,
) {
  const response = await api.request(
    `/api/v1/datasets/${encodeURIComponent(target)}/temporal/select`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Accept: 'application/x-ndjson' },
      body: JSON.stringify(temporalBody(s, at)),
      signal,
    },
  );
  if (!response.body) throw new Error('Missing validity projection.');
  const reader = response.body.getReader();
  const decoder = new TextDecoder('utf-8', { fatal: true });
  let pending = '',
    bytes = 0;
  let header: { commit: number; profileDigest: string } | undefined;
  const rows: Row[] = [];
  try {
    for (;;) {
      const { value, done } = await reader.read();
      signal.throwIfAborted();
      bytes += value?.byteLength ?? 0;
      if (bytes > 4 * 1024 * 1024)
        throw new Error('Projection exceeds 4 MiB. Narrow the candidate query.');
      pending += decoder.decode(value, { stream: !done });
      const lines = pending.split('\n');
      pending = lines.pop()!;
      for (const line of lines) {
        const frame = JSON.parse(line);
        if (frame.error) throw new Error(frame.error.message ?? 'Validity projection failed.');
        if (!header) {
          if (
            frame.datasetId !== s.datasetId ||
            frame.branchId !== s.branchId ||
            !Number.isSafeInteger(frame.commit) ||
            frame.commit < 0 ||
            (/^(commit:)?\d+$/.test(at) && frame.commit !== Number(at.replace(/^commit:/, ''))) ||
            frame.profile !== 1 ||
            !frame.profileDigest ||
            (s.profileDigest && frame.profileDigest !== s.profileDigest) ||
            frame.candidateDigest !== s.candidate.digest ||
            frame.candidate?.version !== s.candidate.version ||
            frame.candidate?.name !== s.candidate.name
          )
            throw new Error('The recorded state or projection version changed.');
          header = frame;
        } else {
          if (
            !['definite', 'possible', 'unknown', 'outside'].includes(frame.temporalVerdict) ||
            !frame.bindings
          )
            throw new Error('Invalid validity row.');
          if (rows.length === 1000)
            throw new Error('More than 1,000 rows. Narrow the candidate query.');
          rows.push(frame);
        }
      }
      if (done) break;
    }
    if (!header || pending) throw new Error('Incomplete validity projection.');
    return { ...header, rows };
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}
