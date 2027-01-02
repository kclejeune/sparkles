// The upload form's CSV and TSV options. `POST /{ds}/upload` maps a file named `.csv`,
// `.tsv` or `.tab` (before a compression extension) to triples: with the default mapping,
// which needs a `base` IRI and may take a `key` column, or with a CSVW metadata part named
// `mapping` or a CONSTRUCT template part named `template` (API.md, "CSV and TSV uploads").

import type { BranchList, Receipt, Task, UploadProgress } from './api';
import { MAIN, splitTarget, validBranchName } from './branches';
import type { Whoami } from './auth';
import { fmtBytes, fmtCompact, fmtRemaining } from './format';
import { hasReceiptFields } from './reviewed-revision';

export type UploadRevision = Readonly<{
  datasetId: string;
  branchId: string;
  head: number;
  supported: boolean;
}>;

// Only a successful name-only dataset lookup on a legacy main can produce this sentinel.
export type UploadDestination = UploadRevision | 'unreviewed';

function uuid(value: unknown) {
  return (
    typeof value === 'string' &&
    /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(value)
  );
}

export function uploadRevision(target: string, list: BranchList): UploadRevision | null {
  const { name, branch } = splitTarget(target);
  if (list?.dataset !== name || !uuid(list.datasetId) || !Array.isArray(list.branches)) return null;
  const rows = list.branches.filter((row) => row?.name === branch);
  const row = rows[0];
  if (
    rows.length !== 1 ||
    !validBranchName(branch) ||
    !uuid(row.id) ||
    (row.broken !== undefined && row.broken !== false) ||
    (branch === MAIN) !== (row.id === list.datasetId) ||
    !Number.isSafeInteger(row.head) ||
    row.head < 0 ||
    list.branches.some(
      (b) => b !== row && (b?.id === row.id || (b?.name === MAIN && b.id !== list.datasetId)),
    )
  )
    return null;
  return {
    datasetId: list.datasetId,
    branchId: row.id,
    head: row.head,
    supported: list.uploadBranchIfMatch === true,
  };
}

// A partial write is neither a clean refusal nor confirmation of the whole batch.
export function partialUpload(body: object): boolean {
  return (
    ('partial' in body && body.partial !== false) ||
    ('outcome' in body && body.outcome === 'partial')
  );
}

/** Check the raw receipt before the generic receipt decoder can coerce its fields. */
export function confirmedUpload(
  target: string,
  revision: UploadDestination,
  status: number,
  body: unknown,
  header: (key: string) => string | null,
): boolean {
  const { name, branch } = splitTarget(target);
  if (
    status !== 200 ||
    !body ||
    typeof body !== 'object' ||
    partialUpload(body) ||
    'error' in body ||
    'receipt' in body ||
    'dryRun' in body ||
    'wouldCommit' in body ||
    'outcome' in body ||
    header('Sparkles-Dry-Run') !== null ||
    header('Sparkles-Dry-Run-Outcome') !== null
  )
    return false;
  if (revision === 'unreviewed') {
    // Older replies can omit identity. Any supplied evidence must agree with
    // the requested main, where the owner and branch share one UUID.
    const owner =
      header('Sparkles-Dataset-Id') ?? ('datasetId' in body ? body.datasetId : undefined);
    if (
      branch !== MAIN ||
      hasReceiptFields(body) ||
      ('dataset' in body && body.dataset !== name) ||
      ('branch' in body && body.branch !== MAIN) ||
      header('Sparkles-Branch') !== null ||
      header('Sparkles-Branch-Id') !== null ||
      (owner !== undefined && !uuid(owner)) ||
      ('datasetId' in body && body.datasetId !== owner) ||
      ('branchId' in body && body.branchId !== owner)
    )
      return false;
    const counts = ['quadCount', 'tripleCount', 'count']
      .filter((key) => key in body)
      .map((key) => (body as Record<string, unknown>)[key]);
    return (
      counts.length > 0 &&
      counts.every(
        (n) => typeof n === 'number' && Number.isSafeInteger(n) && n >= 0 && n === counts[0],
      )
    );
  }
  const { datasetId, branchId, head } = revision;
  const r = body as Partial<Receipt>;
  const c = r.commit;
  if (
    !c ||
    ('branch' in body && body.branch !== branch) ||
    ('branchId' in body && body.branchId !== branchId) ||
    r.dataset !== name ||
    r.datasetId !== datasetId ||
    header('Sparkles-Dataset-Id') !== datasetId ||
    header('Sparkles-Branch') !== (branch === MAIN ? null : branch) ||
    header('Sparkles-Branch-Id') !== (branch === MAIN ? null : branchId) ||
    !Number.isSafeInteger(c.seq) ||
    header('Sparkles-Commit') !== String(c.seq)
  )
    return false;
  // An unchanged fork can still be serving a commit inherited from main.
  if (r.committed === false) return c.seq === head;
  return (
    r.committed === true &&
    c.seq > head &&
    c.parent === head &&
    (c.branch === undefined || c.branch === branch) &&
    (c.branchId === undefined || c.branchId === branchId)
  );
}

export { callerSessionKey as uploadSessionKey } from './auth';

/** The CSV default survives sign-in changes for the same principal and dataset. */
export function uploadBasePreferenceKey(
  who: Whoami | null,
  dataset: string,
  datasetId?: string,
): string | null {
  if (!who) return null;
  const { principal, tokenId } = who;
  if (who.authEnabled && !principal.name) return null;
  const owner = who.authEnabled
    ? [principal.kind, principal.name, principal.owner, tokenId]
    : ['local'];
  const resource = datasetId ? ['id', datasetId] : ['name', dataset];
  return `sparkles.upload.base.v2.${JSON.stringify([owner, resource])}`;
}

export type UploadEntry = {
  id: number;
  file: File;
  decision?: 'review' | 'keep' | 'skip';
};

/** Equal names and sizes suggest a duplicate but never establish file identity. */
export function queueFiles(
  queue: readonly UploadEntry[],
  files: Iterable<File>,
  firstId: number,
): UploadEntry[] {
  const signature = (file: File) => JSON.stringify([file.name, file.size]);
  const seen = new Set(
    queue.filter((entry) => entry.decision !== 'skip').map(({ file }) => signature(file)),
  );
  const added = Array.from(files, (file, offset): UploadEntry => {
    const key = signature(file);
    const decision = seen.has(key) ? 'review' : undefined;
    seen.add(key);
    return { id: firstId + offset, file, decision };
  });
  return [...queue, ...added];
}

export function selectedForUpload(entry: UploadEntry): boolean {
  return entry.decision == null || entry.decision === 'keep';
}

type UploadTableOptions = Omit<TableOptions, 'mapping'> & { mapping: File | null };

export function snapshotUpload(
  target: string,
  queue: readonly UploadEntry[],
  graph: string,
  tables: UploadTableOptions,
  destination: UploadDestination,
) {
  const frozen: UploadDestination = destination === 'unreviewed' ? destination : { ...destination };
  const selected = queue.filter(selectedForUpload);
  const files = selected.map(({ file }) => file);
  return {
    target,
    destination: frozen,
    ids: new Set(selected.map(({ id }) => id)),
    files,
    graph: graph.trim() || undefined,
    tables: files.some((file) => tableKind(file.name)) ? { ...tables } : undefined,
  };
}

const selections = new WeakMap<File, number>();
let nextSelection = 0;

/** A number for one chosen file. A name, size and time can be those of another file. */
function selectionId(file: File): number {
  let id = selections.get(file);
  if (id === undefined) selections.set(file, (id = nextSelection++));
  return id;
}

/** What a preview of the queue depends on, as a key that changes with any of it. */
export function uploadInput(
  queue: readonly UploadEntry[],
  graph: string,
  { base, key, mapping }: UploadTableOptions,
): string {
  const files = queue.filter(selectedForUpload);
  const tables = files.some(({ file }) => tableKind(file.name))
    ? [base?.trim(), key?.trim(), mapping && selectionId(mapping)]
    : null;
  return JSON.stringify([files.map(({ id }) => id), graph.trim(), tables]);
}

export type UploadStage =
  | { kind: 'indeterminate' | 'waiting' }
  | { kind: 'sending'; percent: number }
  | { kind: 'loading'; percent: number; detail: string; files?: LoadFiles };

export type LoadFile = {
  name: string;
  state: 'pending' | 'parsing' | 'done' | 'failed';
  /** How much of the file is parsed, or null when its size is not known. */
  percent: number | null;
  detail: string;
};

/** The files of a load of several files. */
export type LoadFiles = {
  /** The files that the server lists, which can be fewer than there are. */
  shown: LoadFile[];
  count: number;
  done: number;
};

export function uploadStage({ loaded, total }: UploadProgress): UploadStage {
  if (total <= 0) return { kind: 'indeterminate' };
  if (loaded >= total) return { kind: 'waiting' };
  return { kind: 'sending', percent: Math.floor((100 * loaded) / total) };
}

/** The stage of an upload whose load the server lists as the running task `t`. */
export function loadStage(
  t: Pick<Task, 'progress' | 'message' | 'phase' | 'estimatedRemainingMs' | 'detail'>,
): UploadStage {
  const files = loadFiles(t.detail);
  return {
    kind: 'loading',
    percent: Math.floor(100 * Math.min(1, Math.max(0, t.progress ?? 0))),
    detail: [t.message ?? t.phase, fmtRemaining(t.estimatedRemainingMs)]
      .filter(Boolean)
      .join(' · '),
    ...(files && { files }),
  };
}

const amount = (n: unknown) => (typeof n === 'number' && n >= 0 ? n : null);

function loadFile(value: unknown): LoadFile | null {
  if (typeof value !== 'object' || value === null) return null;
  const { name, state, bytes, totalBytes, quads, estimatedRemainingMs } = value as Record<
    string,
    unknown
  >;
  if (typeof name !== 'string') return null;
  if (state === 'pending') return { name, state, percent: 0, detail: 'Waiting' };
  if (state === 'failed') return { name, state, percent: null, detail: 'Failed' };
  const read = amount(quads) ? `${fmtCompact(amount(quads)!)} quads` : '';
  if (state === 'done')
    return { name, state, percent: 100, detail: ['Done', read].filter(Boolean).join(' · ') };
  if (state !== 'parsing') return null;
  const total = amount(totalBytes);
  const taken = amount(bytes) ?? 0;
  const percent = total ? Math.floor((100 * Math.min(taken, total)) / total) : null;
  return {
    name,
    state,
    percent,
    detail: [
      percent === null ? fmtBytes(taken) : `${percent}%`,
      read,
      fmtRemaining(amount(estimatedRemainingMs)),
    ]
      .filter(Boolean)
      .join(' · '),
  };
}

/**
 * The files in a load task's `detail`, or undefined for a single file, whose progress is
 * that of the load, and for a server that does not list them.
 */
export function loadFiles(detail: unknown): LoadFiles | undefined {
  const { files, fileCount, filesDone } = (detail ?? {}) as Record<string, unknown>;
  if (!Array.isArray(files)) return;
  const shown = files.map(loadFile).filter((file) => file !== null);
  const count = Math.max(amount(fileCount) ?? 0, shown.length);
  if (count < 2) return;
  const done = amount(filesDone) ?? shown.filter((file) => file.state === 'done').length;
  return { shown, count, done };
}

/** An id for the `X-Request-Id` header. `randomUUID` is missing on a plain http origin. */
export function newRequestId(): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) =>
    b.toString(16).padStart(2, '0'),
  ).join('');
}

/** File extensions the upload's file picker offers. */
export const UPLOAD_ACCEPT = [
  '.ttl',
  '.nt',
  '.nq',
  '.trig',
  '.rdf',
  '.owl',
  '.xml',
  '.jsonld',
  '.ofn',
  '.n3',
  '.trix',
  '.rt',
  '.trdf',
  '.rpb',
  '.pbrdf',
  '.rj',
  '.csv',
  '.tsv',
  '.tab',
  '.gz',
  '.xz',
  '.bz2',
  '.zst',
  '.br',
  '.lz4',
  '.rdfp',
  '.trp',
].join(',');

const COMPRESSED = /\.(gz|xz|bz2|zst|br|lz4)$/i;

/** Whether a file name is a table the server maps to triples, and which kind. */
export function tableKind(name: string): 'csv' | 'tsv' | null {
  const plain = name.replace(COMPRESSED, '');
  if (/\.csv$/i.test(plain)) return 'csv';
  if (/\.(tsv|tab)$/i.test(plain)) return 'tsv';
  return null;
}

/** The media type of an RDF Patch, by the extensions Jena gives its text and Thrift forms. */
export function patchType(name: string): string | null {
  if (/\.rdfp$/i.test(name)) return 'application/rdf-patch';
  if (/\.trp$/i.test(name)) return 'application/rdf-patch+thrift';
  return null;
}

/** Why a queue with an RDF Patch cannot be sent, or null when it can. */
export function patchProblem(
  files: readonly { name: string }[],
  graph: string,
  destination: UploadDestination,
): string | null {
  if (!files.some((f) => patchType(f.name))) return null;
  if (files.length > 1)
    return 'An RDF Patch is applied in a commit of its own. Remove or skip the other files.';
  if (graph.trim()) return 'An RDF Patch names its own graphs. Clear the target graph.';
  if (destination === 'unreviewed')
    return 'An RDF Patch needs a server that confirms conditional uploads.';
  return null;
}

/** Why the batch cannot be previewed or sent as it is, or null when it can. */
export function batchProblem(
  { files, graph, tables }: { files: readonly File[]; graph?: string; tables?: TableOptions },
  destination: UploadDestination,
): string | null {
  if (!files.length) return 'There are no files to upload.';
  return tableProblem(files, tables ?? {}) ?? patchProblem(files, graph ?? '', destination);
}

/** The part a mapping file goes in: a SPARQL file is a template, anything else CSVW. */
export function mappingPart(name: string): 'template' | 'mapping' {
  return /\.(rq|sparql)$/i.test(name) ? 'template' : 'mapping';
}

export type TableOptions = {
  /** The default mapping's namespace, and the URL of a mapped table without one. */
  base?: string;
  /** The column that names each row (default mapping only). */
  key?: string;
  /** A CSVW metadata document or a CONSTRUCT template. */
  mapping?: { name: string } | null;
};

/** The query parameters of the table options (`base` and `key`), without a leading `&`. */
export function tableParams(o: TableOptions): string {
  const q = new URLSearchParams();
  const base = o.base?.trim();
  const key = o.key?.trim();
  if (base) q.set('base', base);
  if (key) q.set('key', key);
  return q.toString();
}

/** Why the table options cannot be sent with these files, or null when they can. */
export function tableProblem(files: readonly { name: string }[], o: TableOptions): string | null {
  if (!files.some((f) => tableKind(f.name))) return null;
  const base = o.base?.trim();
  if (base && !/^[a-z][a-z0-9+.-]*:\S*$/i.test(base))
    return 'The base must be an absolute IRI, such as http://example.org/people/.';
  if (o.key?.trim() && o.mapping)
    return 'A key column works only with the default mapping, not with a custom mapping or template.';
  if (!o.mapping && !base) return 'The default mapping for CSV and TSV files needs a base IRI.';
  return null;
}

/** Preview one complete data record of a bounded UTF-8 sample. Never guess a truncated key. */
export function mappedSample(
  text: string,
  separator: string,
  base: string,
  key: string,
  complete = true,
) {
  const records: string[][] = [];
  let row: string[] = [],
    cell = '',
    quoted = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '"' && separator === ',') {
      if (quoted && text[i + 1] === '"') {
        cell += '"';
        i++;
      } else quoted = !quoted;
    } else if (!quoted && c === separator) {
      row.push(cell);
      cell = '';
    } else if (!quoted && (c === '\n' || c === '\r')) {
      records.push([...row, cell]);
      if (records.length === 2) break;
      row = [];
      cell = '';
      if (c === '\r' && text[i + 1] === '\n') i++;
    } else cell += c;
  }
  if (records.length === 1 && complete && !quoted) records.push([...row, cell]);
  const [header, values] = records;
  if (!values || values.length !== header.length || !base.trim()) return null;
  const encode = (s: string) =>
    encodeURIComponent(s).replace(
      /[!'()*]/g,
      (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase(),
    );
  const value = key.trim() ? values[header.indexOf(key.trim())] : null;
  if (key.trim() && !value) return null;
  const column =
    header.find((h, i) => h && values[i] && h !== key.trim()) ??
    header.find((h, i) => h && values[i]);
  if (!column) return null;
  return {
    subject: base.trim() + (value ? encode(value) : 'row=2'),
    predicate: base.trim() + encode(column),
  };
}
