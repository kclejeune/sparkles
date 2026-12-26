import { afterEach, describe, expect, it, vi } from 'vitest';
import { uploadPatch } from './api';
import { previewUpload } from './write-preview';

const datasetId = '00000000-0000-4000-8000-000000000001';
const branchId = '00000000-0000-4000-8000-000000000002';
const revision = { datasetId, branchId, head: 3, supported: true };
const identity = {
  'Sparkles-Dataset-Id': datasetId,
  'Sparkles-Branch': 'draft',
  'Sparkles-Branch-Id': branchId,
  'Sparkles-Commit': '3',
};
const headers = {
  ...identity,
  'Sparkles-Dry-Run': 'true',
  'Sparkles-Dry-Run-Outcome': 'commit',
};
const quad = { op: '+', subject: '<urn:s>', predicate: '<urn:p>', object: '"a"', graph: null };
const report = {
  dryRun: true,
  dataset: 'ds',
  datasetId,
  committed: false,
  wouldCommit: true,
  outcome: 'commit',
  head: 3,
  // a bulk commit counts the quads of the file, one of which was there before
  commit: { seq: 4, parent: 3, inserted: 2, deleted: 0 },
  changes: { total: 1, limit: 200, truncated: false, quads: [quad] },
};

const answer = (body: unknown, init: ResponseInit = { headers }) => {
  const send = vi.fn(async (_path: string, _init: RequestInit) => Response.json(body, init));
  vi.stubGlobal('fetch', send);
  return send;
};
const turtle = new File(['<urn:s> <urn:p> "a" .'], 'a.ttl');
const patch = new File(['TX .\nTC .\n'], 'a.rdfp');
const EXPECT = `expect=${encodeURIComponent(`urn:uuid:${branchId}#commit:3`)}`;

afterEach(() => vi.unstubAllGlobals());

describe('previewUpload', () => {
  it('sends the form as a dry run at the reviewed head', async () => {
    const send = answer(report);
    const mapping = new File(['{}'], 'm.json');
    await expect(
      previewUpload(
        'ds@draft',
        { files: [turtle], graph: 'urn:g', tables: { base: 'http://ex/', mapping } },
        revision,
      ),
    ).resolves.toEqual(report);
    const [path, init] = send.mock.calls[0];
    expect(path).toBe('/ds@draft/upload?dryRun=true&changes=200&base=http%3A%2F%2Fex%2F');
    expect(init).toMatchObject({ method: 'POST', redirect: 'error' });
    const sent = new Headers(init.headers);
    expect(sent.get('If-Match')).toBe(`W/"${branchId}:3:ttl"`);
    expect(sent.get('Sparkles-Dry-Run')).toBe('true');
    const form = init.body as FormData;
    expect(form.get('graph')).toBe('urn:g');
    expect((form.get('file') as File).name).toBe('a.ttl');
    expect((form.get('mapping') as File).name).toBe('m.json');
  });

  it('sends a patch by itself under its media type', async () => {
    const send = answer(report);
    await previewUpload('ds@draft', { files: [patch] }, revision, {
      changes: 200,
      entailments: true,
      profile: 'rdfs',
    });
    const [path, init] = send.mock.calls[0];
    expect(path).toBe(
      `/ds@draft/patch?dryRun=true&changes=200&entailments=true&profile=rdfs&${EXPECT}`,
    );
    expect((init.body as File).type).toBe('application/rdf-patch');
    expect(await (init.body as File).text()).toBe('TX .\nTC .\n');
  });

  it('sends nothing to a server without conditional uploads', async () => {
    const send = answer(report);
    await expect(
      previewUpload('ds@draft', { files: [turtle] }, { ...revision, supported: false }),
    ).rejects.toThrow(/does not support/);
    expect(send).not.toHaveBeenCalled();
  });

  it('sends no batch that the commit would refuse', async () => {
    const send = answer(report);
    const table = new File(['id\n1\n'], 'a.csv');
    for (const [batch, message] of [
      [{ files: [] }, /no files/],
      [{ files: [patch, turtle] }, /commit of its own/],
      [{ files: [turtle, patch] }, /commit of its own/],
      [{ files: [patch], graph: 'urn:g' }, /names its own graphs/],
      [{ files: [table], tables: { base: ' ' } }, /needs a base IRI/],
    ] as const)
      await expect(
        previewUpload('ds@draft', { ...batch, files: [...batch.files] }, revision),
      ).rejects.toThrow(message);
    expect(send).not.toHaveBeenCalled();
  });

  it('accepts the report of a writer restricted to some graphs', async () => {
    const restricted = { ...report, commit: { seq: 4, parent: 3 } };
    answer(restricted);
    const read = () => previewUpload('ds@draft', { files: [turtle] }, revision);
    await expect(read()).resolves.toEqual(restricted);
    answer({ ...restricted, changes: { ...report.changes, total: 2 } });
    await expect(read()).rejects.toThrow(/consistent/);
  });

  it('reads a marked refusal and passes on an unmarked one', async () => {
    const rejected = { ...report, outcome: 'rejected', error: 'refused' };
    answer(rejected, {
      status: 422,
      headers: { ...headers, 'Sparkles-Dry-Run-Outcome': 'rejected' },
    });
    await expect(previewUpload('ds@draft', { files: [turtle] }, revision)).resolves.toEqual(
      rejected,
    );
    answer({ error: 'bad file' }, { status: 400, headers: identity });
    await expect(previewUpload('ds@draft', { files: [turtle] }, revision)).rejects.toThrow(
      'bad file',
    );
  });

  it('takes neither a write nor another head for a preview', async () => {
    const read = () => previewUpload('ds@draft', { files: [turtle] }, revision);
    const receipt = {
      dataset: 'ds',
      datasetId,
      committed: true,
      commit: { seq: 4, parent: 3, inserted: 1, deleted: 0 },
    };
    answer(receipt, { headers: { ...identity, 'Sparkles-Commit': '4' } });
    await expect(read()).rejects.toThrow();
    answer({ ...report, head: 4 }, { headers: { ...headers, 'Sparkles-Commit': '4' } });
    await expect(read()).rejects.toThrow(/changed/);
  });

  it('takes an aborted patch for a preview without a change', async () => {
    const none = {
      ...report,
      wouldCommit: false,
      outcome: 'no-change',
      commit: { seq: 3, parent: 2, inserted: 0, deleted: 0 },
      changes: { total: 0, limit: 200, truncated: false, quads: [] },
    };
    answer(none, { headers: { ...headers, 'Sparkles-Dry-Run-Outcome': 'no-change' } });
    await expect(previewUpload('ds@draft', { files: [patch] }, revision)).resolves.toEqual(none);
  });

  it('says that a patch aborts itself when an older server sends its receipt', async () => {
    answer({ aborted: true, committed: false }, { headers: identity });
    await expect(previewUpload('ds@draft', { files: [patch] }, revision)).rejects.toThrow(
      /ends with TA/,
    );
  });
});

describe('uploadPatch', () => {
  it('holds the write to the reviewed branch and head, and checks its receipt', async () => {
    const body = {
      dataset: 'ds',
      datasetId,
      committed: true,
      commit: { seq: 4, parent: 3, inserted: 1, deleted: 0 },
    };
    const send = answer(body, { headers: { ...identity, 'Sparkles-Commit': '4' } });
    const thrift = new File(['x'], 'a.trp');
    await expect(uploadPatch('ds@draft', thrift, revision)).resolves.toMatchObject({
      receipt: { committed: true },
    });
    const [path, init] = send.mock.calls[0];
    expect(path).toBe(`/ds@draft/patch?receipt=true&${EXPECT}`);
    expect(new Headers(init.headers).get('If-Match')).toBe(`W/"${branchId}:3:ttl"`);
    expect((init.body as File).type).toBe('application/rdf-patch+thrift');
    answer({ ...body, commit: { ...body.commit, parent: 2 } });
    await expect(uploadPatch('ds@draft', thrift, revision)).rejects.toThrow(/receipt/);
  });
});
