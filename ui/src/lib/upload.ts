// The upload form's CSV and TSV options. `POST /{ds}/upload` maps a file named `.csv`,
// `.tsv` or `.tab` (before a compression extension) to triples: with the default mapping,
// which needs a `base` IRI and may take a `key` column, or with a CSVW metadata part named
// `mapping` or a CONSTRUCT template part named `template` (API.md, "CSV and TSV uploads").

import type { BranchList, Commit, Receipt, UploadProgress } from './api';
import { MAIN, splitTarget, validBranchName } from './branches';
import type { Whoami } from './auth';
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

export type UploadStage =
  | { kind: 'indeterminate' | 'waiting' }
  | { kind: 'sending'; percent: number };

export function uploadStage({ loaded, total }: UploadProgress): UploadStage {
  if (total <= 0) return { kind: 'indeterminate' };
  if (loaded >= total) return { kind: 'waiting' };
  return { kind: 'sending', percent: Math.floor((100 * loaded) / total) };
}

/** A fork can skip sequence numbers. Link only to the parent named by the server. */
export function uploadParent(commit: Pick<Commit, 'seq' | 'parent'>): number | null {
  const { parent, seq } = commit;
  return typeof parent === 'number' && Number.isSafeInteger(parent) && parent >= 0 && parent < seq
    ? parent
    : null;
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
  '.zst',
  '.br',
  '.lz4',
].join(',');

const COMPRESSED = /\.(gz|zst|br|lz4)$/i;

/** Whether a file name is a table the server maps to triples, and which kind. */
export function tableKind(name: string): 'csv' | 'tsv' | null {
  const plain = name.replace(COMPRESSED, '');
  if (/\.csv$/i.test(plain)) return 'csv';
  if (/\.(tsv|tab)$/i.test(plain)) return 'tsv';
  return null;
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
export function tableProblem(files: { name: string }[], o: TableOptions): string | null {
  if (!files.some((f) => tableKind(f.name))) return null;
  const base = o.base?.trim();
  if (base && !/^[a-z][a-z0-9+.-]*:\S*$/i.test(base))
    return 'The base must be an absolute IRI, such as http://example.org/people/.';
  if (o.key?.trim() && o.mapping)
    return 'A key column works only with the default mapping, not with a custom mapping or template.';
  if (!o.mapping && !base) return 'The default mapping for CSV and TSV files needs a base IRI.';
  return null;
}
