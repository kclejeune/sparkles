import test from 'node:test';
import assert from 'node:assert/strict';
import { InvalidInputError, RdfSyntaxError } from '../dist/index.js';
import { readUpdatePreview } from '../dist/preview.js';

const candidate = {
  seq: 8,
  parent: 7,
  kind: 'update',
  ref: 'commit:8',
  generation: 'gen-0000',
  bulk: false,
};
const quad = { op: '+', graph: null, subject: '<urn:s>', predicate: '<urn:p>', object: '"o"' };
const changes = { total: 1, limit: 2, truncated: false, quads: [quad] };
const statuses = {
  commit: 200,
  'no-change': 200,
  'precondition-failed': 412,
  rejected: 422,
  'storage-refused': 507,
};
function response(body = {}, outcome = 'commit') {
  return Response.json(
    {
      dataset: 'wiki',
      datasetId: 'id',
      dryRun: true,
      committed: false,
      wouldCommit: true,
      outcome,
      head: 7,
      commit: candidate,
      graphs: [{ graph: null, inserted: 1, deleted: 0 }],
      storage: { status: 'fits' },
      ...(statuses[outcome] === 200 ? {} : { error: 'write refused' }),
      ...body,
    },
    {
      status: statuses[outcome],
      headers: { 'Sparkles-Dry-Run': 'true', 'Sparkles-Dry-Run-Outcome': outcome },
    },
  );
}

test('preview decoder keeps named candidate fields and permits omitted graph-restricted fields', async () => {
  const result = await readUpdatePreview(response({ changes }));
  assert.equal(result.commit.kind, 'update');
  assert.equal(result.commit.ref, 'commit:8');
  assert.equal(result.commit.generation, 'gen-0000');
  assert.equal(result.commit.bulk, false);
  assert.equal(result.commit.exact, undefined);
  assert.equal(result.commit.quads, undefined);
  assert.equal(result.head, 7n);
  assert.equal(result.commit.seq, 8n);
  assert.equal(result.commit.parent, 7n);
  assert.deepEqual(result.changes, { ...changes, total: 1n });
});

test('preview decoder rejects malformed values rather than exposing typed report fields', async () => {
  for (const body of [
    { graphs: undefined },
    { graphs: [{ graph: null, inserted: '1', deleted: 0 }] },
    { graphs: [{ graph: 0, inserted: 1, deleted: 0 }] },
    { graphs: [{ graph: 'urn:g', inserted: 1 }] },
    { commit: { seq: 8, parent: 7, kind: 'update' } },
    { commit: { ...candidate, bulk: 'no' } },
    { commit: { ...candidate, exact: 1 } },
    { changes: { ...changes, limit: -1 } },
    { changes: { ...changes, limit: 10_001 } },
    { changes: { ...changes, quads: [null] } },
    { changes: { ...changes, quads: [{ ...quad, op: '?', graph: 3 }] } },
    { changes: { ...changes, total: 2 } },
    { changes: { ...changes, limit: 0 } },
    { storage: { status: 'fits', used: -1 } },
    { storage: { status: 'fits', limit: 1.5 } },
    { storage: { status: 'fits', projected: 2 ** 65 } },
    { limit: '10' },
    { precondition: { status: 'unknown' } },
    { validation: { status: 'rejected' } },
    { entailments: [] },
    { error: [] },
  ])
    await assert.rejects(readUpdatePreview(response(body)), RdfSyntaxError);
  await assert.rejects(
    readUpdatePreview(response({ head: Number.MAX_SAFE_INTEGER + 1 })),
    InvalidInputError,
  );
});

test('preview decoder preserves each marked refusal and the no-change outcome', async () => {
  for (const [outcome, data] of [
    [
      'no-change',
      {
        wouldCommit: false,
        graphs: [],
        commit: { ...candidate, seq: 7, parent: 6, ref: 'commit:7' },
      },
    ],
    ['precondition-failed', { precondition: { status: 'failed', error: 'head moved' } }],
    ['rejected', { error: 'blocked' }],
    ['storage-refused', { storage: { status: 'refused', limit: 3, used: 3, projected: 4 } }],
  ]) {
    const result = await readUpdatePreview(response(data, outcome));
    assert.equal(result.outcome, outcome);
    assert.equal(result.committed, false);
    assert.equal(result.wouldCommit, outcome !== 'no-change');
  }
});

const rejectedValidation = {
  language: 'shacl',
  status: 'rejected',
  mode: 'reject',
  strategy: 'full',
  threshold: 'violation',
  conforms: false,
  blocking: 1,
  total: 1,
  bySeverity: { violation: 1, warning: 0, info: 0 },
  limit: 0,
  truncated: true,
  millis: 1,
  results: [],
};

test('preview decoder rejects contradictory C15 outcomes', async () => {
  const refused = { status: 'refused' };
  const failed = { status: 'failed' };
  for (const [outcome, fields] of [
    ['storage-refused', {}],
    ['precondition-failed', {}],
    ['precondition-failed', { precondition: { status: 'passed' } }],
    ['commit', { storage: refused }],
    ['commit', { precondition: failed }],
    ['commit', { validation: rejectedValidation }],
    ['no-change', { wouldCommit: false, storage: refused }],
    ['no-change', { wouldCommit: false, precondition: failed }],
    [
      'no-change',
      {
        wouldCommit: false,
        commit: { ...candidate, seq: 7, parent: 6, ref: 'commit:7' },
        graphs: [],
        validation: rejectedValidation,
      },
    ],
    ['rejected', { precondition: failed }],
    ['rejected', { validation: { ...rejectedValidation, status: 'warned' } }],
    ['rejected', { commit: { ...candidate, bulk: true }, storage: refused }],
    ['rejected', { wouldCommit: false }],
  ])
    await assert.rejects(readUpdatePreview(response(fields, outcome)), RdfSyntaxError, outcome);
});

test('marked preview refusals require a top-level error string', async () => {
  for (const [outcome, fields] of [
    ['precondition-failed', { precondition: { status: 'failed' } }],
    ['rejected', { validation: rejectedValidation }],
    ['storage-refused', { storage: { status: 'refused' } }],
  ]) {
    const report = await readUpdatePreview(response(fields, outcome));
    assert.equal(report.error, 'write refused');
    for (const error of [undefined, null, 42]) {
      await assert.rejects(
        readUpdatePreview(response({ ...fields, error }, outcome)),
        RdfSyntaxError,
      );
    }
  }
});

test('preview decoder preserves secondary failures and candidate receipts in C15 order', async () => {
  const refused = { status: 'refused' };
  const failed = { status: 'failed' };
  const noCandidate = {
    wouldCommit: false,
    commit: { ...candidate, seq: 7, parent: 6, ref: 'commit:7' },
  };
  for (const [outcome, fields] of [
    ['precondition-failed', { precondition: failed, storage: refused }],
    ['precondition-failed', { ...noCandidate, precondition: failed }],
    ['rejected', { validation: rejectedValidation, storage: refused }],
    [
      'storage-refused',
      { commit: { ...candidate, bulk: true }, validation: rejectedValidation, storage: refused },
    ],
    ['storage-refused', { ...noCandidate, precondition: failed, storage: refused }],
    ['storage-refused', { ...noCandidate, storage: refused }],
  ]) {
    const report = await readUpdatePreview(response(fields, outcome));
    assert.equal(report.outcome, outcome);
    assert.equal(report.wouldCommit, fields.wouldCommit ?? true);
    assert.equal(report.commit.seq, BigInt(fields.commit?.seq ?? candidate.seq));
    assert.equal(report.precondition?.status, fields.precondition?.status);
    assert.equal(report.validation?.status, fields.validation?.status);
    assert.equal(report.storage.status, fields.storage?.status ?? 'fits');
  }
});

test('preview decoder accepts large quota bytes in successful and refused reports', async () => {
  for (const [outcome, quota] of [
    ['commit', '9007199254740992'],
    ['commit', '9007199254740993'],
    ['storage-refused', '18446744073709551615'],
  ]) {
    const refused = outcome === 'storage-refused';
    const reply = response(
      {
        storage: {
          status: refused ? 'refused' : 'fits',
          limit: 'QUOTA',
          used: 'QUOTA',
          projected: 'QUOTA',
        },
        ...(refused ? { limit: 'QUOTA', requested: 'QUOTA' } : {}),
      },
      outcome,
    );
    const body = (await reply.text()).replaceAll('"QUOTA"', quota);
    const result = await readUpdatePreview(
      new Response(body, { status: reply.status, headers: reply.headers }),
    );
    assert.equal(result.outcome, outcome);
    assert.equal(result.head, 7n);
    assert.equal(result.commit.seq, 8n);
    assert.deepEqual(result.quotaBytes.storage, {
      limit: BigInt(quota),
      used: BigInt(quota),
      projected: BigInt(quota),
    });
    if (refused) {
      assert.equal(result.quotaBytes.limit, BigInt(quota));
      assert.equal(result.quotaBytes.requested, BigInt(quota));
    }
    // Existing number fields keep their types.
    assert.equal(result.storage.limit, Number(quota));
    assert.equal(result.storage.used, Number(quota));
    assert.equal(result.storage.projected, Number(quota));
    if (refused) {
      assert.equal(result.limit, Number(quota));
      assert.equal(result.requested, Number(quota));
    }
  }
});

test('preview bytes reject a value just above u64 even if Number rounds it down', async () => {
  const reply = response({ storage: { status: 'fits', limit: 'QUOTA' } });
  const body = (await reply.text()).replace('"QUOTA"', '18446744073709551616');
  await assert.rejects(
    readUpdatePreview(new Response(body, { headers: reply.headers })),
    RdfSyntaxError,
  );
});
