import test from 'node:test';
import assert from 'node:assert/strict';
import {
  BudgetExceededError,
  ConflictError,
  SparklesClient,
  WriteRejectedError,
} from '../dist/index.js';

const update = 'INSERT DATA { <urn:s> <urn:p> 1 }';

function dataset(response) {
  return new SparklesClient('http://example.test', {
    fetch: async (input, init) => {
      const request = new Request(input, init);
      if (request.method === 'GET')
        return Response.json({
          paths: {
            '/{ds}/update': {
              post: {
                requestBody: {
                  content: {
                    'application/vnd.sparkles.update-preview+json': {},
                  },
                },
              },
            },
          },
        });
      assert.equal(request.method, 'POST');
      assert.equal(request.url, 'http://example.test/wiki/update');
      assert.deepEqual(await request.json(), { previewUpdate: update });
      return response;
    },
  }).dataset('wiki');
}

test('HTTP refusal statuses require preview markers before returning a candidate', async () => {
  const cases = [
    {
      status: 412,
      outcome: 'precondition-failed',
      errorType: ConflictError,
      ordinary: { code: 'precondition-failed', error: 'head moved' },
      preview: {
        code: 'precondition-failed',
        precondition: { status: 'failed', error: 'head moved' },
        storage: { status: 'fits' },
      },
    },
    {
      status: 422,
      outcome: 'rejected',
      errorType: WriteRejectedError,
      ordinary: { error: 'guard refused' },
      preview: { storage: { status: 'fits' } },
    },
    {
      status: 507,
      outcome: 'storage-refused',
      errorType: BudgetExceededError,
      ordinary: { budget: 'result-bytes', error: 'patch exceeds the limit' },
      preview: {
        code: 'storage-full',
        storage: { status: 'refused', code: 'storage-full', error: 'storage full' },
      },
    },
  ];
  for (const { status, outcome, errorType, ordinary, preview } of cases) {
    const unmarked = dataset(Response.json(ordinary, { status }));
    await assert.rejects(unmarked.previewUpdate(update), (error) => {
      assert(error instanceof errorType);
      assert.equal(error.details.status, status);
      assert.equal(error.details.budget, ordinary.budget);
      return true;
    });

    const body = {
      dataset: 'wiki',
      datasetId: 'id',
      dryRun: true,
      committed: false,
      wouldCommit: true,
      outcome,
      error: 'write refused',
      head: 7,
      commit: {
        seq: 8,
        parent: 7,
        kind: 'update',
        ref: 'commit:8',
        generation: 'gen-0000',
        bulk: false,
      },
      graphs: [{ graph: 'urn:visible', inserted: 1, deleted: 0 }],
      ...preview,
    };
    const marked = dataset(
      Response.json(body, {
        status,
        headers: { 'Sparkles-Dry-Run': 'true', 'Sparkles-Dry-Run-Outcome': outcome },
      }),
    );
    const result = await marked.previewUpdate(update);
    assert.equal(result.outcome, outcome);
    assert.equal(result.commit.seq, 8n);
    assert.equal(result.error, body.error);
    assert.equal(result.validation, undefined);
    assert.equal(result.budget, undefined);
  }
});
