import { afterEach, describe, expect, it, vi } from 'vitest';
import { cloneDataset, type Task } from './api';
import {
  INFERRED_GRAPH,
  cloneBody,
  cloneDetail,
  cloneMethodText,
  cloneResultText,
  clonedJobsText,
  formOptions,
  jobsScope,
  keptConsent,
  offersJobs,
  originSummary,
  parseGraphs,
  selectedGraphs,
  type CloneForm,
} from './clone';

afterEach(() => vi.unstubAllGlobals());

describe('clone requests', () => {
  it('leaves the defaults out', () => {
    expect(cloneBody('copy')).toEqual({ name: 'copy', inferences: 'copy' });
    expect(cloneBody('copy', { type: 'persistent', mode: 'auto', graphs: [] })).toEqual({
      name: 'copy',
      inferences: 'copy',
    });
  });

  it('sends the type, the mode of a persistent clone and the graphs', () => {
    expect(
      cloneBody('copy', { inferences: 'drop', mode: 'link', graphs: ['default', 'http://g/*'] }),
    ).toEqual({
      name: 'copy',
      inferences: 'drop',
      mode: 'link',
      graphs: ['default', 'http://g/*'],
    });
    // an in-memory clone never shares index files: no mode
    expect(cloneBody('copy', { type: 'mem', mode: 'rebuild' })).toEqual({
      name: 'copy',
      inferences: 'copy',
      type: 'mem',
    });
  });

  it('posts the body as JSON', async () => {
    const calls: { url: string; init: RequestInit }[] = [];
    vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
      calls.push({ url, init });
      return new Response(JSON.stringify({ id: '3', kind: 'clone' }), {
        status: 202,
        headers: { 'Content-Type': 'application/json' },
      });
    });
    await cloneDataset('my wiki', 'sandbox', { type: 'mem', graphs: ['default'] });
    expect(calls[0].url).toBe('/api/v1/datasets/my%20wiki/clone');
    expect(calls[0].init.method).toBe('POST');
    expect(JSON.parse(String(calls[0].init.body))).toEqual({
      name: 'sandbox',
      inferences: 'copy',
      type: 'mem',
      graphs: ['default'],
    });
  });
});

describe('job records', () => {
  const form: CloneForm = {
    type: 'persistent',
    mode: 'auto',
    hasInferences: true,
    inferences: true,
    partial: false,
    chosen: [],
    typed: '',
    jobsOffered: true,
    jobs: true,
  };

  it('are offered to an administrator of the source, on main', () => {
    expect(offersJobs(true)).toBe(true);
    expect(offersJobs(true, 'main')).toBe(true);
    expect(offersJobs(true, 'topic')).toBe(false);
    expect(offersJobs(false)).toBe(false);
  });

  it('drop the choice when its scope ends, and do not bring it back', () => {
    const chosen = { caller: 'alice', offered: true, everything: true, source: 'wiki' };
    const scope = jobsScope(chosen);
    expect(keptConsent(scope, scope)).toBe(scope);
    for (const change of [
      { caller: 'bob' },
      { caller: null },
      { offered: false },
      { everything: false },
      { source: 'other' },
    ]) {
      const dropped = keptConsent(scope, jobsScope({ ...chosen, ...change }));
      expect(dropped).toBeNull();
      expect(keptConsent(dropped, scope)).toBeNull();
    }
  });

  it('are asked for only when chosen, offered and matched by every graph', async () => {
    expect(formOptions(form).jobs).toBe(true);
    for (const change of [
      { jobs: false },
      { jobsOffered: false },
      { inferences: false },
      { partial: true, chosen: ['default'] },
    ])
      expect(formOptions({ ...form, ...change }).jobs).toBe(false);
    // the inferences choice is hidden, and off, for a source without any
    expect(formOptions({ ...form, hasInferences: false, inferences: false }).jobs).toBe(true);

    const bodies: unknown[] = [];
    vi.stubGlobal('fetch', async (_url: string, init: RequestInit = {}) => {
      bodies.push(JSON.parse(String(init.body)));
      return Response.json({ id: '3', kind: 'clone' }, { status: 202 });
    });
    await cloneDataset('wiki', 'copy', formOptions(form));
    await cloneDataset('wiki', 'plain', formOptions({ ...form, jobs: false }));
    expect(bodies).toEqual([
      { name: 'copy', inferences: 'copy', jobs: 'copy' },
      { name: 'plain', inferences: 'copy' },
    ]);
  });

  it('are counted in the result', () => {
    const jobs = { runs: 3, paused: 2, deliveries: 1, schedules: 0, skipped: 0 };
    expect(clonedJobsText(jobs)).toBe(
      'copied 3 job runs (2 paused), 1 delivery and 0 recurring jobs',
    );
    expect(clonedJobsText({ runs: 1, paused: 0, deliveries: 0, schedules: 1, skipped: 2 })).toBe(
      'copied 1 job run, 0 deliveries and 1 recurring job, and left out 2 analysis runs',
    );
    expect(cloneResultText({ method: 'link', rebuildReason: null, jobs })).toBe(
      'hard-linked the source’s index files; copied 3 job runs (2 paused), 1 delivery and 0 recurring jobs',
    );
    expect(cloneResultText({ method: 'link', rebuildReason: null })).toBe(
      'hard-linked the source’s index files',
    );
  });
});

describe('graph selection', () => {
  it('splits typed names and drops repeats', () => {
    expect(parseGraphs('  http://a\nhttp://b http://a\n\n')).toEqual(['http://a', 'http://b']);
    expect(parseGraphs('')).toEqual([]);
  });

  it('names the inferred graph when inferences are copied', () => {
    expect(selectedGraphs(['default'], 'http://g/*', true)).toEqual([
      'default',
      'http://g/*',
      INFERRED_GRAPH,
    ]);
    expect(selectedGraphs(['default'], '', false)).toEqual(['default']);
    // nothing chosen: nothing to add the inferred graph to
    expect(selectedGraphs([], ' ', true)).toEqual([]);
  });
});

describe('clone results', () => {
  const task = (detail: unknown, kind: Task['kind'] = 'clone') => ({ kind, detail });

  it('reads a clone task’s detail', () => {
    const d = {
      method: 'reflink',
      rebuildReason: null,
      type: 'persistent',
      quads: 10,
      graphs: 2,
      bytes: 4096,
      millis: 12,
    };
    expect(cloneDetail(task(d))).toEqual(d);
    expect(cloneDetail(task(d, 'compact'))).toBeNull();
    expect(cloneDetail(task(undefined))).toBeNull();
    expect(cloneDetail(task({ quads: 1 }))).toBeNull();
  });

  it('says how the copy was made', () => {
    expect(cloneMethodText({ method: 'link', rebuildReason: null })).toBe(
      'hard-linked the source’s index files',
    );
    expect(cloneMethodText({ method: 'reflink', rebuildReason: null })).toBe(
      'shared the source’s index files by reflink',
    );
    expect(cloneMethodText({ method: 'copy', rebuildReason: null })).toBe(
      'copied the source’s index files',
    );
    expect(cloneMethodText({ method: 'rebuild', rebuildReason: 'some graphs are left out' })).toBe(
      'rebuilt the index: some graphs are left out',
    );
    expect(cloneMethodText({ method: 'rebuild', rebuildReason: null })).toBe('rebuilt the index');
  });

  it('sums up the origin', () => {
    expect(originSummary({ inferences: 'copy' })).toBe('');
    expect(
      originSummary({ inferences: 'drop', graphs: ['default', 'http://g'], method: 'rebuild' }),
    ).toBe(', without inferences, only default, http://g, index rebuilt');
    expect(originSummary({ inferences: 'copy', method: 'link' })).toBe(', index by link');
  });
});
