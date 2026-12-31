import { boundedText, enc, request } from './client';
import type { Term } from './query-results';

/** One `sh:ValidationResult` in the compact JSON report of `/{ds}/shacl`. */
export type ShaclResult = {
  focusNode: Term;
  resultPath: Term | { type: 'path'; value: string } | null;
  value: Term | null;
  sourceShape: Term;
  sourceConstraintComponent: Term;
  sourceConstraint?: Term;
  severity: Term;
  messages: string[];
};

export type ShaclReport = { conforms: boolean; results: ShaclResult[] };

export type ShaclOptions = {
  maxResponseBytes?: number;
  /** Local response expectation for a draft read from this exact source/revision. */
  source?: { id: string; commit: number };
  /** `default`, `union` or a graph IRI. */
  graph?: string;
  /** Include materialized inferences (server default: yes, when present). */
  reasoning?: boolean;
  /** The syntax of the shapes: Turtle (the default) or SHACLC. */
  syntax?: 'turtle' | 'shaclc';
  /** Validate only these sample focus nodes against the inline shapes. */
  targets?: Term[];
  /** Inline RDF draft constants refer to this target's stored blank labels at `at`. */
  storedBlankNodes?: boolean;
  at?: string;
  timeout?: number;
  signal?: AbortSignal;
};

async function shaclRequest(
  ds: string,
  shapes: string,
  accept: string,
  opts: ShaclOptions,
): Promise<Response> {
  const p = new URLSearchParams();
  if (opts.graph) p.set('graph', opts.graph);
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  if (opts.at) p.set('at', opts.at);
  if (opts.timeout != null) p.set('timeout', String(opts.timeout));
  if (opts.storedBlankNodes != null) p.set('storedBlankNodes', String(opts.storedBlankNodes));
  for (const t of opts.targets ?? []) {
    if (t.type !== 'uri' && t.type !== 'bnode')
      throw new Error('A sample focus must be an IRI or blank node.');
    p.append('target', t.type === 'uri' ? `<${t.value}>` : `_:${t.value}`);
  }
  const qs = p.toString();
  const res = await request(
    `/${enc(ds)}/shacl${qs ? `?${qs}` : ''}`,
    {
      method: 'POST',
      headers: {
        'Content-Type': opts.syntax === 'shaclc' ? 'text/shaclc' : 'text/turtle',
        Accept: accept,
      },
      body: shapes,
      signal: opts.signal,
    },
    opts.maxResponseBytes,
  );
  if (opts.source) {
    const actual = res.headers.get('Sparkles-Branch-Id') ?? res.headers.get('Sparkles-Dataset-Id');
    if (
      actual !== opts.source.id ||
      res.headers.get('Sparkles-Commit') !== String(opts.source.commit)
    ) {
      await res.body?.cancel().catch(() => {});
      throw new Error(
        'The sample report does not confirm the captured source UUID and commit. Refresh the source before checking this draft.',
      );
    }
  }
  return res;
}

/** Validate a data graph against a shapes graph (Turtle or SHACLC); compact JSON report. */
export async function shacl(
  ds: string,
  shapes: string,
  opts: ShaclOptions = {},
): Promise<ShaclReport> {
  const res = await shaclRequest(ds, shapes, 'application/json', opts);
  return (
    opts.maxResponseBytes == null
      ? await res.json()
      : JSON.parse(await boundedText(res, opts.maxResponseBytes))
  ) as ShaclReport;
}

/** The largest report of a past state the client reads. */
const GUARD_REPORT_BYTES = 8 * 1024 * 1024;

/**
 * `POST /{ds}/shacl?shapes=guard&at=commit:N`: the state after commit `seq` against the
 * shapes of the write-time guard as they are now. The answer must name that commit, so a
 * server or proxy that ignores `at` cannot pass the head off as a past state.
 */
export async function guardReportAt(
  ds: string,
  seq: number,
  signal?: AbortSignal,
): Promise<ShaclReport> {
  const p = new URLSearchParams({ shapes: 'guard', at: `commit:${seq}` });
  const res = await request(
    `/${enc(ds)}/shacl?${p}`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded', Accept: 'application/json' },
      body: '',
      signal,
      cache: 'no-store',
    },
    GUARD_REPORT_BYTES,
  );
  if (res.headers.get('Sparkles-Commit') !== String(seq)) {
    await res.body?.cancel().catch(() => {});
    throw new Error(`The server did not confirm that it validated commit ${seq}.`);
  }
  return JSON.parse(await boundedText(res, GUARD_REPORT_BYTES)) as ShaclReport;
}

/** Same validation, report in an RDF syntax (e.g. `text/turtle`) for download. */
export async function shaclRaw(
  ds: string,
  shapes: string,
  accept: string,
  opts: ShaclOptions = {},
): Promise<Blob> {
  const res = await shaclRequest(ds, shapes, accept, opts);
  return res.blob();
}
