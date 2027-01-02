import { describe, expect, it } from 'vitest';
import { upload, type BranchList } from './api';
import type { Whoami } from './auth';
import {
  confirmedUpload,
  uploadRevision,
  mappingPart,
  mappedSample,
  patchProblem,
  patchType,
  queueFiles,
  selectedForUpload,
  snapshotUpload,
  tableKind,
  tableParams,
  tableProblem,
  uploadBasePreferenceKey,
  uploadInput,
  uploadSessionKey,
  uploadStage,
  loadFiles,
  loadStage,
  newRequestId,
  UPLOAD_ACCEPT,
} from './upload';

const datasetId = '00000000-0000-4000-8000-000000000001';
const branchId = '00000000-0000-4000-8000-000000000002';
const revision = { datasetId, branchId, head: 0, supported: true };

describe('conditional uploads', () => {
  const main = { name: 'main', id: datasetId, head: 0 };
  const draft = { name: 'draft', id: branchId, head: 0 };
  const list = { dataset: 'data', datasetId, branches: [main, draft], uploadBranchIfMatch: true };
  const select = (value: unknown, target = 'data@draft') =>
    uploadRevision(target, value as BranchList);

  it('uses only the selected serving row and a literal capability, including at head zero', () => {
    expect(select(list)).toEqual(revision);
    expect(select(list, 'data')).toEqual({ ...revision, branchId: datasetId });
    expect(select({ ...list, branches: [draft] })).toEqual(revision);
    for (const flag of [undefined, false, 'true', 1])
      expect(select({ ...list, uploadBranchIfMatch: flag })?.supported).toBe(false);
  });

  it('refuses missing, ambiguous, broken and malformed destinations', () => {
    for (const changes of [
      { dataset: 'other' },
      { datasetId: undefined },
      { datasetId: 'x' },
      { branches: null },
      { branches: [main] },
      { branches: [draft, draft] },
      { branches: [draft, { ...draft, name: 'copy' }] },
      { branches: [draft, { ...main, id: branchId }] },
    ])
      expect(select({ ...list, ...changes })).toBeNull();
    for (const changes of [
      { broken: true },
      { id: datasetId },
      { id: null },
      { id: 'bad' },
      { head: -1 },
      { head: '0' },
      { head: 1.5 },
      { head: 2 ** 53 },
      { head: undefined },
    ])
      expect(select({ ...list, branches: [{ ...draft, ...changes }] })).toBeNull();
    expect(select({ ...list, branches: [{ ...main, id: branchId }] }, 'data')).toBeNull();
  });

  const commit = { seq: 42, parent: 0 };
  const body = { dataset: 'data', datasetId, committed: true, commit };
  const headers = {
    'Sparkles-Dataset-Id': datasetId,
    'Sparkles-Commit': '42',
    'Sparkles-Branch-Id': branchId,
    'Sparkles-Branch': 'draft',
  };
  const confirmed = (receipt: unknown, fields: Record<string, string> = headers, status = 200) =>
    confirmedUpload('data@draft', revision, status, receipt, (key) => fields[key] ?? null);

  it('checks serving headers independently of a commit origin, including inherited no-ops', () => {
    expect(confirmed(body)).toBe(true);
    const inherited = {
      ...body,
      committed: false,
      commit: { seq: 0, branch: 'main', branchId: datasetId },
    };
    expect(confirmed(inherited, { ...headers, 'Sparkles-Commit': '0' })).toBe(true);
    const onMain = (fields: Record<string, string>) =>
      confirmedUpload(
        'data',
        { ...revision, branchId: datasetId },
        200,
        body,
        (key) => fields[key] ?? null,
      );
    const mainHeaders = { 'Sparkles-Dataset-Id': datasetId, 'Sparkles-Commit': '42' };
    expect(onMain(mainHeaders)).toBe(true);
    expect(onMain({ ...mainHeaders, 'Sparkles-Branch': 'main' })).toBe(false);
    expect(onMain({ ...mainHeaders, 'Sparkles-Branch-Id': datasetId })).toBe(false);
  });

  it('accepts only consistent legacy counts on unreviewed main', () => {
    const legacy = (value: unknown, target = 'data') =>
      confirmedUpload(target, 'unreviewed', 200, value, () => null);
    expect(legacy({ count: 0 })).toBe(true);
    expect(legacy({ count: 2, partial: true })).toBe(false);
    expect(legacy({ quadCount: 1, tripleCount: 1 })).toBe(true);
    expect(legacy({ count: 1 }, 'data@draft')).toBe(false);
    expect(legacy({ quadCount: 1, count: 2 })).toBe(false);
    for (const count of [null, -1, 0.5, 2 ** 53, '1']) expect(legacy({ count })).toBe(false);
  });

  it('checks optional destination evidence on legacy main', () => {
    const legacy = (fields: object, headers: Record<string, string> = {}) =>
      confirmedUpload(
        'data',
        'unreviewed',
        200,
        { count: 1, ...fields },
        (key) => headers[key] ?? null,
      );
    expect(legacy({ dataset: 'data' })).toBe(true);
    expect(
      legacy(
        { dataset: 'data', branch: 'main', datasetId, branchId: datasetId },
        { 'Sparkles-Dataset-Id': datasetId },
      ),
    ).toBe(true);
    for (const fields of [
      { dataset: 'other' },
      { dataset: ['data'] },
      { dataset: null },
      { branch: 'draft' },
      { branchId },
      { datasetId, branchId },
      { datasetId: 'invalid' },
    ])
      expect(legacy(fields), JSON.stringify(fields)).toBe(false);
    expect(legacy({ datasetId }, { 'Sparkles-Dataset-Id': branchId })).toBe(false);
    expect(legacy({}, { 'Sparkles-Branch': 'draft' })).toBe(false);
    expect(legacy({}, { 'Sparkles-Branch-Id': branchId })).toBe(false);
    expect(legacy({}, { 'Sparkles-Branch': 'main' })).toBe(false);
  });

  it('refuses unconfirmed or contradictory successes', () => {
    for (const key of Object.keys(headers)) {
      const fields: Record<string, string> = { ...headers };
      delete fields[key];
      expect(confirmed(body, fields)).toBe(false);
      expect(confirmed(body, { ...fields, [key]: 'other' })).toBe(false);
    }
    expect(confirmed(body, headers, 202)).toBe(false);
    for (const marker of ['Sparkles-Dry-Run', 'Sparkles-Dry-Run-Outcome'])
      expect(confirmed(body, { ...headers, [marker]: 'true' })).toBe(false);
    expect(confirmed(null)).toBe(false);
    for (const changes of [
      { error: 'failed' },
      { partial: true },
      { branch: 'main' },
      { branchId: datasetId },
      { receipt: {} },
      { dryRun: true },
      { outcome: 'commit' },
      { wouldCommit: true },
      { dataset: ['data'] },
      { datasetId: [datasetId] },
      { datasetId: branchId },
      { committed: 1 },
      { committed: false },
      { commit: null },
      { commit: { seq: 42 } },
      { commit: { ...commit, parent: 1 } },
      { commit: { ...commit, branchId: datasetId } },
    ])
      expect(confirmed({ ...body, ...changes })).toBe(false);
    for (const seq of [0, -1, '42', 2 ** 53, 42.5])
      expect(
        confirmed(
          { ...body, commit: { ...commit, seq } },
          { ...headers, 'Sparkles-Commit': String(seq) },
        ),
      ).toBe(false);
  });
});

describe('upload batches', () => {
  it('honors cancellation before the transport is created', async () => {
    const controller = new AbortController();
    controller.abort();
    await expect(upload('data', [], { signal: controller.signal })).rejects.toMatchObject({
      name: 'AbortError',
    });
  });

  it('assigns independent IDs within and across drops, without concatenation collisions', () => {
    const a = new File(['a'], 'same.ttl');
    const b = new File(['b'], 'same.ttl');
    const first = queueFiles([], [a, b, new File(['ab'], 'x1')], 0);
    const next = queueFiles(first, [a, new File(['abcdefghijkl'], 'x')], 3);

    expect(next.map(({ id, decision }) => [id, decision])).toEqual([
      [0, undefined],
      [1, 'review'],
      [2, undefined],
      [3, 'review'],
      [4, undefined],
    ]);
    expect(next[1].file).toBe(b);
  });

  it('snapshots selected files, their destination and the table mapping', () => {
    const csv = new File(['id\na\n'], 'people.csv');
    const ttl = new File(['<urn:s> <urn:p> "a" .'], 'extra.ttl');
    const queue = queueFiles([], [csv, csv, csv, csv, ttl], 1);
    queue[1].decision = 'keep';
    queue[2].decision = 'skip';
    const tables = { base: 'urn:row:', key: '', mapping: new File(['{}'], 'mapping.json') };
    const destination = { ...revision };
    const batch = snapshotUpload('data@draft', queue, ' urn:g ', tables, destination);
    destination.head = 1;
    const mapping = tables.mapping;
    tables.base = 'urn:other:';
    tables.mapping = new File(['{}'], 'other.json');
    queue.push(...queueFiles([], [ttl], 6));

    expect(batch).toEqual({
      target: 'data@draft',
      destination: revision,
      ids: new Set([1, 2, 5]),
      files: [csv, csv, ttl],
      graph: 'urn:g',
      tables: { base: 'urn:row:', key: '', mapping },
    });
    expect(queue.filter((entry) => !batch.ids.has(entry.id)).map(({ id }) => id)).toEqual([
      3, 4, 6,
    ]);
    expect(queue.slice(2, 4).filter(selectedForUpload)).toEqual([]);
    expect(snapshotUpload('data', [queue[4]], '', tables, 'unreviewed').tables).toBeUndefined();
  });

  it('reports byte progress only for known lengths and waits when the bytes are sent', () => {
    expect(uploadStage({ loaded: 5, total: 0 })).toEqual({ kind: 'indeterminate' });
    expect(uploadStage({ loaded: 20, total: 100 })).toEqual({ kind: 'sending', percent: 20 });
    expect(uploadStage({ loaded: 199, total: 200 })).toEqual({ kind: 'sending', percent: 99 });
    expect(uploadStage({ loaded: 100, total: 100 })).toEqual({ kind: 'waiting' });
  });

  it('describes a running load and leaves out an estimate that the server did not send', () => {
    const task = { progress: 0.429, phase: 'indexing', message: 'indexing · 1.2M quads' };
    expect(loadStage({ ...task, estimatedRemainingMs: 14_000 })).toEqual({
      kind: 'loading',
      percent: 42,
      detail: 'indexing · 1.2M quads · ~14s remaining',
    });
    expect(loadStage(task)).toMatchObject({ detail: 'indexing · 1.2M quads' });
    expect(loadStage({ phase: 'parsing' })).toEqual({
      kind: 'loading',
      percent: 0,
      detail: 'parsing',
    });
  });

  it('describes each file of a load of several files', () => {
    const files = [
      { name: 'a.ttl', state: 'done', bytes: 100, totalBytes: 100, quads: 1_200_000 },
      {
        name: 'b.nt.gz',
        state: 'parsing',
        bytes: 429,
        totalBytes: 1000,
        quads: 0,
        estimatedRemainingMs: 9000,
      },
      { name: 'c.nt', state: 'parsing', bytes: 2048, quads: 10 },
      { name: 'd.nt', state: 'pending', bytes: 0, totalBytes: 10, quads: 0 },
      { name: 'e.nt', state: 'failed', bytes: 5, totalBytes: 10, quads: 0 },
    ];
    const detail = { requestId: 'r1', files, fileCount: 120, filesDone: 90 };
    const stage = loadStage({ progress: 0.2, phase: 'parsing', detail });
    expect(stage).toEqual({
      kind: 'loading',
      percent: 20,
      detail: 'parsing',
      files: {
        count: 120,
        done: 90,
        shown: [
          { name: 'a.ttl', state: 'done', percent: 100, detail: 'Done · 1.2M quads' },
          { name: 'b.nt.gz', state: 'parsing', percent: 42, detail: '42% · ~9s remaining' },
          { name: 'c.nt', state: 'parsing', percent: null, detail: '2.0 KiB · 10 quads' },
          { name: 'd.nt', state: 'pending', percent: 0, detail: 'Waiting' },
          { name: 'e.nt', state: 'failed', percent: null, detail: 'Failed' },
        ],
      },
    });
  });

  it('lists no files for a single file or a server that does not report them', () => {
    const file = { name: 'a.ttl', state: 'parsing', bytes: 1, totalBytes: 2, quads: 0 };
    expect(loadFiles({ files: [file], fileCount: 1, filesDone: 0 })).toBeUndefined();
    for (const detail of [undefined, null, {}, { requestId: 'r1' }, { files: 'a.ttl' }])
      expect(loadFiles(detail)).toBeUndefined();
    expect(loadStage({ phase: 'parsing', detail: { files: [file] } })).not.toHaveProperty('files');
    // An entry that this console cannot read is left out but still counted.
    expect(
      loadFiles({ files: [file, null, { ...file, state: 'later' }], fileCount: 3 }),
    ).toMatchObject({ count: 3, done: 0, shown: [{ name: 'a.ttl', percent: 50 }] });
  });

  it('names each request with a header-safe id', () => {
    const id = newRequestId();
    expect(id).toMatch(/^[0-9a-f]{32}$/);
    expect(newRequestId()).not.toBe(id);
  });
});

describe('upload session identity', () => {
  const signedIn: Whoami = {
    authEnabled: true,
    principal: { kind: 'user', name: 'sam' },
    method: 'session',
    csrfToken: 'first-session',
    datasets: { data: 'write' },
    server: [],
    canMintTokens: false,
    logout: true,
  };

  it('preserves drafts across permission refreshes and separates sessions and principals', () => {
    const current = uploadSessionKey(signedIn);
    expect(uploadSessionKey({ ...signedIn, datasets: { data: 'admin' } })).toBe(current);
    expect(uploadSessionKey({ ...signedIn, csrfToken: 'second-session' })).not.toBe(current);
    expect(uploadSessionKey({ ...signedIn, principal: { kind: 'user', name: 'pat' } })).not.toBe(
      current,
    );
    expect(uploadSessionKey(null)).toBeNull();
  });

  it('keeps the CSV default scoped to its principal and dataset across browser sessions', () => {
    const current = uploadBasePreferenceKey(signedIn, 'data', 'dataset-id');
    expect(current).toBeTruthy();
    expect(
      uploadBasePreferenceKey({ ...signedIn, csrfToken: 'second-session' }, 'data', 'dataset-id'),
    ).toBe(current);
    expect(uploadBasePreferenceKey(signedIn, 'data', 'replacement-id')).not.toBe(current);
    expect(
      uploadBasePreferenceKey(
        { ...signedIn, principal: { kind: 'user', name: 'pat' } },
        'data',
        'dataset-id',
      ),
    ).not.toBe(current);
    expect(
      uploadBasePreferenceKey(
        { ...signedIn, principal: { kind: 'anonymous' } },
        'data',
        'dataset-id',
      ),
    ).toBeNull();
    expect(uploadBasePreferenceKey(null, 'data')).toBeNull();
  });
});

describe('upload table options', () => {
  it('recognizes tables by extension, past a compression extension', () => {
    expect(tableKind('people.csv')).toBe('csv');
    expect(tableKind('People.CSV.gz')).toBe('csv');
    expect(tableKind('a.tsv')).toBe('tsv');
    expect(tableKind('a.tab.zst')).toBe('tsv');
    expect(tableKind('a.csv.xz')).toBe('csv');
    expect(tableKind('a.tsv.BZ2')).toBe('tsv');
    expect(tableKind('a.ttl')).toBeNull();
    expect(tableKind('csv.ttl')).toBeNull();
    expect(UPLOAD_ACCEPT).toContain('.csv');
    for (const ext of ['.trix', '.ofn', '.xz', '.bz2'])
      expect(UPLOAD_ACCEPT.split(',')).toContain(ext);
  });

  it('sends a SPARQL file as a template and anything else as a CSVW mapping', () => {
    expect(mappingPart('people.rq')).toBe('template');
    expect(mappingPart('people.SPARQL')).toBe('template');
    expect(mappingPart('people.csv-metadata.json')).toBe('mapping');
  });

  it('puts base and key in the query string', () => {
    expect(tableParams({})).toBe('');
    expect(tableParams({ base: ' http://ex.org/p/ ', key: 'id' })).toBe(
      'base=http%3A%2F%2Fex.org%2Fp%2F&key=id',
    );
    expect(tableParams({ base: '', key: '  ' })).toBe('');
  });

  it('explains what the server would refuse', () => {
    const csv = [{ name: 'people.csv' }];
    const rdf = [{ name: 'people.ttl' }];
    // no tables: nothing to check
    expect(tableProblem(rdf, {})).toBeNull();
    // the default mapping needs a base
    expect(tableProblem(csv, {})).toMatch(/needs a base IRI/);
    expect(tableProblem(csv, { base: 'http://ex.org/p/' })).toBeNull();
    expect(tableProblem(csv, { base: 'people/' })).toMatch(/absolute IRI/);
    // a mapping or template makes the base optional, and rules out a key
    const mapping = { name: 'people.csv-metadata.json' };
    expect(tableProblem(csv, { mapping })).toBeNull();
    expect(tableProblem(csv, { mapping, key: 'id' })).toMatch(/only with the default mapping/);
  });
});

it('previews keyed CSV and numbered TSV without inventing truncated values', () => {
  expect(mappedSample('id,full name\r\n"a,b",Bob\r\n', ',', 'urn:x:', 'id')).toEqual({
    subject: 'urn:x:a%2Cb',
    predicate: 'urn:x:full%20name',
  });
  expect(mappedSample('id\tname\n1\tAnn', '\t', 'urn:x:', '')?.subject).toBe('urn:x:row=2');
  expect(mappedSample('id\n123', ',', 'urn:x:', 'id', false)).toBeNull();
  expect(mappedSample('id\n123', ',', 'urn:x:', 'missing')).toBeNull();
});

describe('RDF Patch uploads', () => {
  const files = (...names: string[]) => names.map((name) => ({ name }));

  it('names the text and Thrift forms by extension', () => {
    expect(patchType('Change.RDFP')).toBe('application/rdf-patch');
    expect(patchType('change.trp')).toBe('application/rdf-patch+thrift');
    expect(patchType('change.rdfp.gz')).toBeNull();
    expect(patchType('data.ttl')).toBeNull();
    for (const ext of ['.rdfp', '.trp']) expect(UPLOAD_ACCEPT.split(',')).toContain(ext);
  });

  it('takes one patch alone, without a graph, on a reviewed branch', () => {
    expect(patchProblem(files('a.rdfp'), ' ', revision)).toBeNull();
    expect(patchProblem(files('a.ttl', 'b.ttl'), 'urn:g', 'unreviewed')).toBeNull();
    expect(patchProblem(files('a.rdfp', 'b.ttl'), '', revision)).toMatch(/commit of its own/);
    expect(patchProblem(files('a.rdfp', 'b.trp'), '', revision)).toMatch(/commit of its own/);
    expect(patchProblem(files('a.rdfp'), 'urn:g', revision)).toMatch(/own graphs/);
    expect(patchProblem(files('a.rdfp'), '', 'unreviewed')).toMatch(/conditional uploads/);
  });
});

it('keys a preview by everything the upload would send', () => {
  const tables = { base: 'http://ex/', key: '', mapping: null };
  const queue = queueFiles([], [new File(['a'], 'a.ttl'), new File(['b'], 'b.ttl')], 0);
  const key = uploadInput(queue, '', tables);
  expect(uploadInput(queue, ' ', { ...tables, base: 'http://other/' })).toBe(key);
  expect(uploadInput(queue, 'urn:g', tables)).not.toBe(key);
  expect(uploadInput(queue.slice(1), '', tables)).not.toBe(key);
  // the same name and size queued again is another file
  expect(uploadInput(queueFiles([], [new File(['a'], 'a.ttl')], 9), '', tables)).not.toBe(
    uploadInput(queue.slice(0, 1), '', tables),
  );
  const csv = queueFiles([], [new File(['a'], 'a.csv')], 0);
  const mapped = uploadInput(csv, '', tables);
  expect(uploadInput(csv, '', { ...tables, base: 'http://other/' })).not.toBe(mapped);
  expect(uploadInput(csv, '', { ...tables, key: 'id' })).not.toBe(mapped);
  expect(uploadInput(csv, '', { ...tables, mapping: new File(['q'], 'm.rq') })).not.toBe(mapped);
  // a replaced mapping can have the name, size and time of the one that was reviewed
  const at = { lastModified: 1 };
  const reviewed = new File(['one'], 'm.rq', at);
  const replaced = new File(['two'], 'm.rq', at);
  expect([replaced.name, replaced.size, replaced.lastModified]).toEqual([
    reviewed.name,
    reviewed.size,
    reviewed.lastModified,
  ]);
  const chosen = uploadInput(csv, '', { ...tables, mapping: reviewed });
  expect(uploadInput(csv, '', { ...tables, mapping: reviewed })).toBe(chosen);
  expect(uploadInput(csv, '', { ...tables, mapping: replaced })).not.toBe(chosen);
});
