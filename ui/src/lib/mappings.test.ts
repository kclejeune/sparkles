import { StringStream } from '@codemirror/language';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Commit } from './api';
import {
  canReplace,
  getMapping,
  KIND_NAMES,
  KINDS,
  listMappings,
  previewMapping,
  previewText,
  putMapping,
  requiredFiles,
  RUN_DEFAULTS,
  runHistory,
  runMapping,
  runMessage,
  runOfTask,
  runParts,
  runsOf,
  runText,
  validMappingName,
  type MappingPreview,
  type MappingSummary,
  type StoredMapping,
} from './mappings';
import { yamlToken } from './yaml-lang';

const ID = '11111111-2222-3333-4444-555555555555';
const BRANCH = '66666666-2222-3333-4444-555555555555';

const mapping = (version = 3): StoredMapping => ({
  name: 'people',
  kind: 'rml',
  text: '<#m> a rr:TriplesMap .',
  version: { version, created: '2026-01-01T00:00:00Z', digest: 'd' },
});
const summary = (over: Partial<MappingSummary> = {}): MappingSummary => ({
  kind: 'rml',
  triplesMaps: 1,
  files: [],
  connections: [],
  graphs: [],
  warnings: [],
  ...over,
});
const preview = (over: Partial<MappingPreview> = {}): MappingPreview => ({
  dryRun: true,
  wouldCommit: true,
  outcome: 'commit',
  head: 7,
  commit: { inserted: 1, deleted: 0 },
  ...over,
});
const commit = (seq: number, message?: string) => ({ seq, message }) as Commit;

/** Answers every request with `body` and records the requests. */
function serve(body: unknown, init: ResponseInit = {}) {
  const calls: { url: string; init: RequestInit }[] = [];
  vi.stubGlobal('fetch', async (url: string, i: RequestInit) => {
    calls.push({ url, init: i });
    return new Response(JSON.stringify(body), init);
  });
  return calls;
}
const query = (url: string) => new URL(url, 'http://x').searchParams;

afterEach(() => vi.unstubAllGlobals());

describe('names, files and options', () => {
  it('takes the names the server takes', () => {
    expect(['people', '9-a_B', 'a'.repeat(64)].every(validMappingName)).toBe(true);
    expect(['', '_a', 'a b', 'a/b', 'a'.repeat(65)].some(validMappingName)).toBe(false);
  });

  it('has a starter for every kind', () => {
    for (const k of KIND_NAMES) expect(KINDS[k].starter.trim(), k).not.toBe('');
  });

  it('asks for each file once, under the name the server matches', () => {
    const s = summary({ files: ['data/people.csv', 'people.csv', 'x\\cities.csv'] });
    expect(requiredFiles(s)).toEqual(['people.csv', 'cities.csv']);
    expect(requiredFiles(undefined)).toEqual([]);
  });

  it('sends a chosen file under the name in the mapping, and names the missing ones', () => {
    const file = new File(['id'], 'export (1).csv');
    const extra = new File(['{}'], 'people.csv-metadata.json');
    const r = runParts(['people.csv', 'cities.csv'], { 'people.csv': file }, [extra]);
    expect(r.parts.map((p) => p.name)).toEqual(['people.csv', 'people.csv-metadata.json']);
    expect(r.missing).toEqual(['cities.csv']);
  });

  it('replaces only when the graphs are known before the run', () => {
    expect(canReplace(summary({ graphs: null }), '')).toBe(false);
    expect(canReplace(summary({ graphs: null }), 'http://g')).toBe(true);
    expect(canReplace(summary(), '')).toBe(true);
  });
});

describe('requests', () => {
  it('lists by name and passes on the warning', async () => {
    serve({ mappings: [{ name: 'b' }, { name: 'a' }], warning: 'unreadable' });
    const r = await listMappings('a b');
    expect(r.mappings.map((m) => m.name)).toEqual(['a', 'b']);
    expect(r.warning).toBe('unreadable');
  });

  it('reads one version', async () => {
    const calls = serve(mapping());
    await getMapping('org', 'people', { version: 2 });
    expect(calls[0].url).toBe('/api/v1/datasets/org/mappings/people?version=2');
  });

  it('creates only a new name and replaces only the version it started from', async () => {
    const calls = serve({ ...mapping(), changed: true });
    const d = { name: 'people', kind: 'yarrrml' as const, text: 'a: b', description: ' x ' };
    await putMapping('org', { ...d, message: '' }, null);
    await putMapping('org', { ...d, message: 'étape' }, 3);
    const h = calls.map((c) => new Headers(c.init.headers));
    expect(query(calls[0].url).get('kind')).toBe('yarrrml');
    expect(query(calls[0].url).get('description')).toBe('x');
    expect(h[0].get('Content-Type')).toBe('application/yaml');
    expect(h[0].get('If-None-Match')).toBe('*');
    expect(h[0].has('If-Match')).toBe(false);
    expect(h[1].get('If-Match')).toBe('"v3"');
    expect(h[1].get('Sparkles-Commit-Message')).toBe("utf-8''%C3%A9tape");
  });
});

describe('runs', () => {
  const headers = {
    'Sparkles-Dataset-Id': ID,
    'Sparkles-Branch': 'dev',
    'Sparkles-Branch-Id': BRANCH,
    'Sparkles-Commit': '7',
  };

  it('previews on the branch with the files, and names the head it read', async () => {
    const calls = serve(preview(), { headers });
    const parts = [{ name: 'people.csv', file: new File(['id'], 'x.csv') }];
    const o = { ...RUN_DEFAULTS, mode: 'replace' as const, graph: ' http://g ', lookup: true };
    const r = await previewMapping('org@dev', mapping(), o, parts);
    expect(calls[0].url.split('?')[0]).toBe('/api/v1/datasets/org/mappings/people/run');
    expect(Object.fromEntries(query(calls[0].url))).toEqual({
      mode: 'replace',
      version: '3',
      dryRun: 'true',
      changes: '50',
      graph: 'http://g',
      lookup: 'true',
      branch: 'dev',
    });
    expect(((calls[0].init.body as FormData).get('file') as File).name).toBe('people.csv');
    expect(r.revision).toEqual({ datasetId: ID, branchId: BRANCH, commit: 7 });
  });

  it('takes a refused preview as an answer, and an unconfirmed branch as no revision', async () => {
    serve(preview({ outcome: 'rejected', wouldCommit: false, error: 'refused' }), { status: 422 });
    const r = await previewMapping('org', mapping(), RUN_DEFAULTS, []);
    expect(r.preview.outcome).toBe('rejected');
    expect(r.revision).toBeNull();
  });

  it('gives no revision when the headers name another head than the preview', async () => {
    serve(preview({ head: 8 }), { headers });
    const r = await previewMapping('org@dev', mapping(), RUN_DEFAULTS, []);
    expect(r.preview.head).toBe(8);
    expect(r.revision).toBeNull();
  });

  it('does not take the answer of a real run as a preview', async () => {
    serve({ mapping: 'people', rows: 1, quads: 1 });
    await expect(previewMapping('org', mapping(), RUN_DEFAULTS, [])).rejects.toThrow(
      /may have run/,
    );
  });

  const at = { datasetId: ID, branchId: ID, commit: 7 };

  it('runs on the previewed head and records the version and the note', async () => {
    const calls = serve({ mapping: 'people', rows: 1, quads: 2, warnings: [] });
    const r = await runMapping('org', mapping(), { ...RUN_DEFAULTS, note: 'May' }, [], at);
    const h = new Headers(calls[0].init.headers);
    expect(h.get('If-Match')).toBe(`W/"${ID}:7:ttl"`);
    expect(h.get('Sparkles-Commit-Message')).toBe('mapping people (version 3): May');
    expect(query(calls[0].url).has('dryRun')).toBe(false);
    expect(calls[0].init.body).toBeUndefined();
    expect('run' in r).toBe(true);
  });

  it('answers with the task of a long run', async () => {
    const calls = serve({ id: '4', state: 'running' }, { status: 202 });
    const o = { ...RUN_DEFAULTS, mode: 'replace' as const };
    expect(await runMapping('org', mapping(), o, [], at)).toEqual({
      task: { id: '4', state: 'running' },
    });
    expect(new Headers(calls[0].init.headers).get('If-Match')).toBe(`W/"${ID}:7:ttl"`);
  });
});

describe('texts', () => {
  it('says what a preview would do', () => {
    expect(previewText(preview({ commit: { inserted: 1, deleted: 1200 } }))).toBe(
      'The run would add 1 quad and remove 1,200 quads.',
    );
    expect(previewText(preview({ wouldCommit: false, outcome: 'no-change' }))).toMatch(/nothing/);
    expect(previewText(preview({ wouldCommit: false, outcome: 'rejected' }))).toMatch(/refuse/);
    // a caller restricted to some graphs gets no counts
    expect(previewText(preview({ commit: {} }))).toBe('The run would commit changes.');
  });

  it('says what a run did', () => {
    expect(runText({ rows: 1, quads: 2, count: 1 })).toBe(
      'Read 1 row and made 2 quads, of which 1 was new.',
    );
    expect(runText({ rows: 2, quads: 2 })).toBe('Read 2 rows and made 2 quads.');
  });

  it('reads the counts of a finished task', () => {
    const t = { id: '1', detail: { mapping: 'people', rows: 2, quads: 3 } } as never;
    expect(runOfTask(t)).toMatchObject({ rows: 2, quads: 3, warnings: [] });
    expect(runOfTask({ id: '1' } as never)).toBeNull();
  });
});

describe('the run history of a branch', () => {
  it('reads back the runs of one mapping only', () => {
    const list = [
      commit(9, runMessage('people', 3, 'May: second try')),
      commit(8, 'mapping people-old (version 1)'),
      commit(7, 'mapping people (version 2)'),
      commit(6, 'mapping people (version 2) by hand'),
      commit(5),
    ];
    expect(runsOf('people', list).map((r) => [r.commit.seq, r.version, r.note])).toEqual([
      [9, 3, 'May: second try'],
      [7, 2, ''],
    ]);
  });

  it('pages backwards from the oldest commit it scanned', async () => {
    const calls = serve({ commits: [commit(9), commit(8)], next: '/more' });
    expect(await runHistory('org@dev', 'people', 10)).toEqual({ runs: [], scanned: 2, before: 8 });
    expect(query(calls[0].url).get('before')).toBe('10');
    expect(query(calls[0].url).get('branch')).toBe('dev');
    serve({ commits: [commit(1)], next: null });
    expect((await runHistory('org', 'people')).before).toBeNull();
  });
});

describe('YAML highlighting', () => {
  const styles = (line: string) => {
    const s = new StringStream(line, 2, 2);
    const state = { afterKey: false };
    const out: [string, string][] = [];
    while (!s.eol()) {
      s.start = s.pos;
      const style = yamlToken(s, state);
      expect(s.pos).toBeGreaterThan(s.start);
      if (style) out.push([s.current(), style]);
    }
    return out;
  };

  it('marks keys, references and comments, and leaves IRIs whole', () => {
    expect(styles('ex: http://example.org/#a # note')).toEqual([
      ['ex', 'keyword'],
      [':', 'punctuation'],
      ['# note', 'comment'],
    ]);
    expect(styles('  s: ex:person/$(id)')).toContainEqual(['$(id)', 'variableName']);
  });

  it('marks JSON keys, strings and values', () => {
    expect(styles('{ "url": "people.csv", "n": 3, "ok": true }').map((x) => x[1])).toEqual([
      'bracket',
      'keyword',
      'punctuation',
      'string',
      'punctuation',
      'keyword',
      'punctuation',
      'number',
      'punctuation',
      'keyword',
      'punctuation',
      'bool',
      'bracket',
    ]);
  });
});
