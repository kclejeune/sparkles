import type { SparklesResult } from './api';

export const RESULT_BYTES = 16 * 1024 * 1024;
export const DOWNLOAD_BYTES = 64 * 1024 * 1024;
export type Progress = { rows: number; bytes: number };
export type Preview = {
  rows: number;
  bytes: number;
  progress?: (p: Progress) => void;
  receiptRequested?: boolean;
};

type Field = 'rows' | 'triples' | 'quads';

/**
 * Split only the top-level native result arrays. Parse each completed row once and leave
 * an empty array in the envelope so JSON.parse handles the remaining fields (including
 * trailing plan metadata). A byte cutoff can fall anywhere, even inside a UTF-8 literal.
 */
export async function readPreview(res: Response, limit: Preview): Promise<SparklesResult> {
  if (![limit.bytes, limit.rows].every((n) => Number.isSafeInteger(n) && n > 0))
    throw new Error('Invalid query preview limit.');
  if (!res.body) throw new Error('Missing query response.');
  const reader = res.body.getReader();
  const decoder = new TextDecoder('utf-8', { fatal: true });
  const data: Partial<Record<Field, unknown[]>> = {};
  let bytes = 0,
    rows = 0,
    depth = 0;
  let quoted = false,
    escaped = false;
  let envelope = '',
    row = '',
    field: Field | undefined;
  let completedEnvelope = '';
  let cut: 'bytes' | 'rows' | undefined;

  function consume(chunk: string) {
    let start = 0;
    for (let i = 0; i < chunk.length; i++) {
      const c = chunk[i];
      if (quoted) {
        if (escaped) escaped = false;
        else if (c === '\\') escaped = true;
        else if (c === '"') quoted = false;
        continue;
      }
      if (c === '"') quoted = true;
      else if (field && depth === 2 && (c === ',' || c === ']')) {
        row += chunk.slice(start, i);
        if (c === ',' || row.trim() || data[field]!.length) {
          const parsed = JSON.parse(row);
          if (!Array.isArray(parsed)) throw new Error('Invalid query result row.');
          data[field]!.push(parsed);
          rows++;
        }
        row = '';
        start = i + 1;
        if (c === ']') {
          envelope += ']';
          completedEnvelope = envelope;
          field = undefined;
          depth--;
        } else if (rows >= limit.rows) {
          cut = 'rows';
          return;
        }
      } else if (c === '[' || c === '{') {
        if (depth === 1 && c === '[') {
          envelope += chunk.slice(start, i + 1);
          start = i + 1;
          const key = /"(rows|triples|quads)"\s*:\s*\[$/.exec(envelope)?.[1] as Field | undefined;
          if (key) {
            field = key;
            data[key] = [];
          }
        } else if (field && depth === 2 && rows >= limit.rows) {
          cut = 'rows';
          return;
        }
        depth++;
      } else if (c === ']' || c === '}') depth--;
    }
    if (field) row += chunk.slice(start);
    else envelope += chunk.slice(start);
  }

  try {
    for (;;) {
      const next = await reader.read();
      if (next.done) {
        consume(decoder.decode());
        break;
      }
      const part = next.value.subarray(0, limit.bytes - bytes);
      bytes += part.length;
      consume(decoder.decode(part, { stream: true }));
      limit.progress?.({ rows, bytes });
      if (!cut && part.length < next.value.length) cut = 'bytes';
      if (cut) break;
    }
    if (cut && !field && !completedEnvelope)
      throw new Error(
        'The query metadata exceeds the preview byte limit. Reduce the query or row limit.',
      );
    // A byte cutoff discards trailing metadata even if the receipt itself was fully read.
    const result: SparklesResult = JSON.parse(
      cut ? (field ? envelope + ']' : completedEnvelope) + '}' : envelope,
    );
    if (!result.queryType)
      throw new Error('Missing query type in the preview. Reduce the query or row limit.');
    Object.assign(result, data);
    if (cut) {
      // Never infer a total from the retained prefix, including an oversized first row.
      result.meta = {
        ...result.meta,
        sentRows: rows,
        totalRows: result.meta?.totalRows ?? null,
        truncated: cut,
        ...(limit.receiptRequested && result.meta?.readReceipt === undefined
          ? { missingPreviewReceipt: true }
          : {}),
      };
    }
    return result;
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

export async function boundedDownload(
  res: Response,
  max = DOWNLOAD_BYTES,
  progress?: (bytes: number) => void,
) {
  if (!res.body) throw new Error('Missing download body.');
  const reader = res.body.getReader();
  const chunks: BlobPart[] = [];
  let bytes = 0;
  try {
    for (;;) {
      const next = await reader.read();
      if (next.done) break;
      bytes += next.value.length;
      if (bytes > max)
        throw new Error(`Download exceeds ${max} bytes. Narrow the query and try again.`);
      chunks.push(next.value);
      progress?.(bytes);
    }
    return new Blob(chunks, { type: res.headers.get('Content-Type') ?? '' });
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}
