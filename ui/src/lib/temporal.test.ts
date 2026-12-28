import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import ValidTime from './components/ValidTime.svelte';
import {
  clearTemporalInputs,
  projectValidity,
  temporalInputs,
  temporalBody,
  temporalLink,
  temporalSelection,
  type Selection,
} from './temporal';

const url = new URL('https://example.org/ui/explore?iri=urn%3Ac&from=commit%3A3');
const selection: Selection = {
  datasetId: 'ds-id',
  branchId: 'branch-id',
  candidate: { name: 'claims', version: 4, digest: 'digest' },
  parameters: { limit: 4 },
  start: '2026-01-01T00:00:00+01:00',
  end: '2026-02-01T00:00:00Z',
  policy: 'outsideOnly',
};
const link = new URL(temporalLink(url, 'ds@work', selection, 7, 'profile-digest'), url);
const header = {
  commit: 7,
  datasetId: selection.datasetId,
  branchId: selection.branchId,
  candidate: selection.candidate,
  candidateDigest: 'digest',
  profile: 1,
  profileDigest: 'profile-digest',
};

describe('valid time', () => {
  afterEach(() => vi.unstubAllGlobals());
  it('pins head to the served commit and preserves the branch, candidate, parameters and interval', () => {
    expect(link.searchParams.get('at')).toBe('commit:7');
    expect(link.searchParams.get('branch')).toBe('work');
    expect(link.searchParams.has('from')).toBe(false);
    expect(link.searchParams.get('iri')).toBe('urn:c');
    const s = temporalSelection(link.searchParams)!;
    expect(s).toEqual({ ...selection, profileDigest: 'profile-digest' });
    const request = temporalBody(s, 'commit:7');
    expect(request).toMatchObject({
      at: 'commit:7',
      validBetween: [s.start, s.end],
      verdictPolicy: { outsideOnly: { include_unknown: false } },
    });
    expect(request).not.toHaveProperty('validAt');
  });
  it('scopes the linked inputs to their dataset and branch independently of the slider', () => {
    const params = new URLSearchParams(link.searchParams);
    const inputs = temporalInputs(params, 'ds@work');
    expect(inputs).toContain('validBetween=');
    expect(temporalInputs(params, 'ds')).toBe('');
    expect(temporalInputs(params, 'elsewhere@work')).toBe('');
    params.set('at', 'commit:8');
    expect(temporalInputs(params, 'ds@work')).toBe(inputs);
    clearTemporalInputs(params);
    expect(Object.fromEntries(params)).toEqual({
      ds: 'ds',
      branch: 'work',
      at: 'commit:8',
      iri: 'urn:c',
    });
    expect(temporalSelection(params)).toBeUndefined();
  });
  it('keeps instant and recorded selectors independent and refuses malformed links', () => {
    const instant = { ...selection, end: undefined, policy: 'all' as const };
    const params = new URL(temporalLink(url, 'ds', instant, 7, 'digest'), url).searchParams;
    const input = temporalSelection(params)!;
    expect(temporalBody(input, 'time:2026-03-01T00:00:00Z')).toMatchObject({
      validAt: instant.start,
      at: 'time:2026-03-01T00:00:00Z',
    });
    expect(temporalBody(input, '')).not.toHaveProperty('validBetween');
    params.set('validBetween', 'invalid');
    expect(() => temporalSelection(params)).toThrow();
    expect(() => temporalBody({ ...selection, end: selection.start }, '')).toThrow();
    expect(() => temporalBody({ ...instant, start: '2026-01-01' }, '')).toThrow();
  });
  it('labels the controls, interval edges and occurrence semantics', () => {
    const html = render(ValidTime, {
      props: { target: 'ds@work', at: 'commit:7', url: link },
    }).body;
    for (const label of [
      'Recorded state',
      'Valid time',
      'Verdict policy',
      'Start (inclusive)',
      'End (exclusive)',
      'occurrence window',
    ])
      expect(html).toContain(label);
  });
  it('preserves possible and unknown verdicts and passes cancellation to the branch request', async () => {
    const frames = [
      header,
      ...['possible', 'unknown'].map((temporalVerdict) => ({
        temporalVerdict,
        bindings: { claim: '<urn:c>' },
      })),
    ];
    const fetch = vi.fn(
      async () => new Response(frames.map((f) => JSON.stringify(f) + '\n').join('')),
    );
    vi.stubGlobal('fetch', fetch);
    const ctl = new AbortController();
    const result = await projectValidity('ds@work', 'commit:7', selection, ctl.signal);
    expect(fetch).toHaveBeenCalledWith(
      '/api/v1/datasets/ds/temporal/select?branch=work',
      expect.objectContaining({ signal: ctl.signal }),
    );
    expect(result.rows.map((r) => r.temporalVerdict)).toEqual(['possible', 'unknown']);
    ctl.abort();
    await expect(projectValidity('ds@work', 'commit:7', selection, ctl.signal)).rejects.toThrow();
  });
  it('discards the projection on a stale identity or a terminal stream error', async () => {
    for (const frames of [
      [{ ...header, branchId: 'different' }],
      [header, { error: { message: 'timeout' } }],
    ]) {
      vi.stubGlobal(
        'fetch',
        async () => new Response(frames.map((f) => JSON.stringify(f) + '\n').join('')),
      );
      await expect(
        projectValidity('ds@work', 'commit:7', selection, new AbortController().signal),
      ).rejects.toThrow();
    }
  });
});
