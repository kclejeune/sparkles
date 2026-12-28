import { expect, it, vi } from 'vitest';
import { boundedDownload, readPreview } from './query-stream';
import { coverage, coverageLabel } from './query-result';
import { compareReasoningRuns, reasoningSnapshotKey } from './reasoning-ux';
import { normalizeResult, type SparklesResult } from './api';

const encoder = new TextEncoder();
function chunks(text: string, size = 1) {
  const bytes = encoder.encode(text);
  const cancel = vi.fn();
  let offset = 0;
  const response = new Response(
    new ReadableStream({
      pull(controller) {
        if (offset >= bytes.length) return controller.close();
        controller.enqueue(bytes.subarray(offset, offset + size));
        offset += size;
      },
      cancel,
    }),
  );
  return { response, cancel };
}
const row = [{ type: 'literal', value: 'a\\"]},[😀' }];
const answer = {
  queryType: 'SELECT',
  vars: ['x'],
  rows: [row, [null]],
  meta: { sentRows: 2, totalRows: 9, plan: { rows: [1, 2] } },
};

it('streams split UTF-8, escapes and nested metadata with progress', async () => {
  const progress = vi.fn();
  const json = JSON.stringify(answer);
  const { response } = chunks(json);
  expect(await readPreview(response, { bytes: 1024, rows: 2, progress })).toEqual(answer);
  expect(progress).toHaveBeenLastCalledWith({ rows: 2, bytes: encoder.encode(json).length });
});

it('flags a missing requested receipt only when the browser cuts the preview', async () => {
  const readReceipt = { version: 1, commit: 41 };
  const meta = { ...answer.meta, readReceipt };
  const trailing = { ...answer, meta };
  const leading = { queryType: 'SELECT', meta, rows: answer.rows };
  const preview = (body: object, rows: number, receiptRequested = true, bytes = 1024) =>
    readPreview(chunks(JSON.stringify(body), 7).response, { rows, bytes, receiptRequested });

  const cut = await preview(trailing, 1);
  expect(cut.rows).toEqual([row]);
  expect(cut.meta).toMatchObject({ truncated: 'rows', missingPreviewReceipt: true });
  expect(cut.meta.readReceipt).toBeUndefined();

  const bytes = encoder.encode(JSON.stringify(trailing)).length - 1;
  const cutTail = await preview(trailing, 2, true, bytes);
  expect(cutTail.meta).toMatchObject({ truncated: 'bytes', missingPreviewReceipt: true });
  expect(cutTail.meta.readReceipt).toBeUndefined();

  const retained = await preview(leading, 1);
  expect(retained.meta).toMatchObject({ truncated: 'rows', readReceipt });
  expect(retained.meta.missingPreviewReceipt).toBeUndefined();
  expect((await preview(trailing, 1, false)).meta.missingPreviewReceipt).toBeUndefined();
  expect(await preview(trailing, 2)).toEqual(trailing);
  expect(await preview(answer, 2)).toEqual(answer);
});

it('cancels a huge literal and keeps only completed rows, including a zero-row prefix', async () => {
  for (const first of [[], [row]]) {
    const { response, cancel } = chunks(
      JSON.stringify({
        ...answer,
        rows: [...first, [{ type: 'literal', value: '😀'.repeat(500000) }]],
      }),
      71,
    );
    const result = await readPreview(response, { bytes: 201, rows: 100 });
    expect(result.rows).toEqual(first);
    expect(result.meta).toMatchObject({
      truncated: 'bytes',
      sentRows: first.length,
      totalRows: null,
    });
    expect(cancel).toHaveBeenCalledOnce();
  }
});

it('charges triples and quads against a single row cap even if the server ignores send', async () => {
  const { response } = chunks(
    JSON.stringify({ queryType: 'CONSTRUCT', triples: [row], quads: [row, row] }),
    7,
  );
  expect(await readPreview(response, { bytes: 500, rows: 2 })).toMatchObject({
    triples: [row],
    quads: [row],
    meta: { sentRows: 2, truncated: 'rows' },
  });
});

it('rejects broken streams and cancels oversized downloads instead of saving a partial file', async () => {
  await expect(
    readPreview(new Response('{"queryType":"SELECT","rows":[['), { bytes: 100, rows: 3 }),
  ).rejects.toThrow();
  const { response, cancel } = chunks('abcdefg');
  await expect(boundedDownload(response, 4)).rejects.toThrow('exceeds');
  expect(cancel).toHaveBeenCalledOnce();
  expect(await (await boundedDownload(new Response('abcd'), 4)).text()).toBe('abcd');
});

it('reports two different totals below the same cap without claiming a row delta', () => {
  function snap(r: object) {
    return {
      ...coverage(normalizeResult(r as SparklesResult)),
      label: 'Run',
      mode: '',
      profile: '',
      elapsedMs: 12,
    };
  }
  const a = snap(answer),
    b = snap({ ...answer, meta: { sentRows: 2, totalRows: 45 } });
  expect(coverageLabel(a)).toBe('2 shown of 9');
  expect(coverageLabel(b)).toBe('2 shown of 45');
  expect(compareReasoningRuns(a, b)).toMatchObject({ rowDelta: null, rowDeltaPct: null });
  expect(
    coverageLabel(snap({ ...answer, meta: { status: 'stopped', totalRows: null } })),
  ).toContain('unknown');
  const ask = (truth: boolean) => snap({ queryType: 'ASK', boolean: truth });
  expect(coverageLabel(ask(false))).toBe('ASK false');
  expect(compareReasoningRuns(ask(true), ask(false)).rowDelta).toBeNull();
  const scope = {
    tabId: 'a',
    dataset: 'd',
    revision: 'commit:1',
    branch: null,
    queryText: 'ASK{}',
    limit: 10,
  };
  expect(reasoningSnapshotKey({ ...scope, execution: 'server' })).not.toBe(
    reasoningSnapshotKey({ ...scope, execution: 'auto' }),
  );
});

it('rejects an Ask event over the requested row limit before publishing it', async () => {
  const { askStream } = await import('./ask-api');
  const on = vi.fn();
  const sse = 'event: result\ndata: ' + JSON.stringify({ results: answer }) + '\n\n';
  vi.stubGlobal('fetch', async () => new Response(sse));
  try {
    await expect(askStream('ds', { question: 'who?', maxRows: 1 }, on)).rejects.toThrow(
      'row limit',
    );
    expect(on).not.toHaveBeenCalled();
  } finally {
    vi.unstubAllGlobals();
  }
});

it('keeps complete rows when the trailing plan exceeds the preview limit', async () => {
  const { response } = chunks(
    JSON.stringify({ ...answer, meta: { plan: { description: 'q'.repeat(1000) } } }),
    7,
  );
  const value = await readPreview(response, { bytes: 201, rows: 3 });
  expect(value.rows).toEqual(answer.rows);
  expect(value.meta).toMatchObject({ truncated: 'bytes', sentRows: 2, totalRows: null });
});
