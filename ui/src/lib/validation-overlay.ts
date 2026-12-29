// The validation overlay of Explore (docs/specs/U07-data-quality-and-schema-diagram.md §11):
// SHACL and ShEx results for the drawn nodes, read through the validation routes' focus
// sets and stored shapes, normalized to one result type, and turned into badges.
import {
  ApiError,
  branches,
  receiptOf,
  request,
  type DiffQuad,
  type EntailmentDiff,
  type GuardReport,
  type ShaclReport,
  type ShaclResult,
  type ShexFailure,
  type ShexReport,
  type ShexResult,
  type Term,
  type ValidationResults,
} from './api';
import { splitTarget } from './branches';
import {
  changed,
  listedRevision,
  revisionTag,
  sameRevision,
  sameTarget,
  servingRevision,
  type Revision,
} from './reviewed-revision';
import { fmtInt } from './format';
import { termKey, WELL_KNOWN, type PrefixMap } from './rdf';
import { shaclTraceAbsence } from './shacl';

export type { Revision } from './reviewed-revision';

const enc = encodeURIComponent;

export type Severity = 'violation' | 'warning' | 'info';

/** One result of either language, in the form the overlay draws and suggests fixes for. */
export type VResult = {
  lang: 'shacl' | 'shex';
  focus: Term;
  /** The source shape: an IRI, a blank node, or `START` as a URI-less label. */
  shape: string;
  /** The constraint: a SHACL component's local name without `ConstraintComponent`, in
   * lower camel case (`minCount`), or a ShEx failure kind (`cardinality`). */
  kind: string;
  /** The full component IRI of a SHACL result. */
  component?: string;
  /** The predicate of a path that is a single predicate (or a ShEx arc), else null. */
  path: string | null;
  /** A ShEx arc followed backwards. */
  inverse?: boolean;
  /** The path as text when it is more than one predicate. */
  pathText: string | null;
  value: Term | null;
  severity: Severity;
  messages: string[];
  /** A ShEx failure's constraint text, such as `xsd:integer` or a value set. */
  constraint?: string;
  /** A ShEx cardinality's bounds and count. */
  min?: number;
  max?: number | null;
  count?: number;
};

const SH = WELL_KNOWN.sh;

function severityOf(t: Term | undefined): Severity {
  const v = t?.type === 'uri' ? t.value : '';
  if (v === SH + 'Warning') return 'warning';
  if (v === SH + 'Info') return 'info';
  return 'violation';
}

/** The short name of a SHACL constraint component: `sh:MinCountConstraintComponent` is `minCount`. */
export function componentKind(iri: string): string {
  const local = iri.startsWith(SH) ? iri.slice(SH.length) : iri.replace(/^.*[#/]/, '');
  const base = local.replace(/ConstraintComponent$/, '');
  return base.charAt(0).toLowerCase() + base.slice(1);
}

const shapeText = (t: Term | { type: 'start' } | undefined): string =>
  !t || t.type === 'start'
    ? 'START'
    : t.type === 'bnode'
      ? `_:${t.value}`
      : typeof t.value === 'string'
        ? t.value
        : '';

/** A SHACL result in the overlay's form. */
export function fromShacl(r: ShaclResult): VResult {
  const p = r.resultPath;
  const component =
    r.sourceConstraintComponent?.type === 'uri' ? r.sourceConstraintComponent.value : '';
  return {
    lang: 'shacl',
    focus: r.focusNode,
    shape: shapeText(r.sourceShape),
    kind: componentKind(component),
    component,
    path: p && p.type === 'uri' ? p.value : null,
    pathText: p && p.type === 'path' ? String(p.value) : null,
    value: r.value ?? null,
    severity: severityOf(r.severity),
    messages: r.messages ?? [],
  };
}

/** The results of a nonconformant ShEx association, one per failure (each a violation). */
export function fromShex(r: ShexResult): VResult[] {
  if (r.status !== 'nonconformant') return [];
  const base = {
    lang: 'shex' as const,
    focus: r.node,
    shape: shapeText(r.shape),
    severity: 'violation' as const,
    path: null,
    pathText: null,
    value: null,
    messages: r.reason ? [r.reason] : [],
  };
  const failures = r.appinfo?.failures ?? [];
  if (!failures.length) return [{ ...base, kind: 'noMatch' }];
  return failures.map((f: ShexFailure): VResult => {
    switch (f.kind) {
      case 'cardinality':
        return {
          ...base,
          kind: f.kind,
          path: f.predicate,
          inverse: f.inverse,
          min: f.min,
          max: f.max,
          count: f.count,
        };
      case 'closed':
      case 'extra':
        return { ...base, kind: f.kind, path: f.predicate, value: f.value };
      case 'nodeKind':
      case 'datatype':
      case 'facet':
      case 'valueSet':
        return { ...base, kind: f.kind, value: f.value, constraint: f.constraint };
      case 'reference':
        return { ...base, kind: f.kind, value: f.value, constraint: f.shape };
      case 'noMatch':
        return { ...base, kind: f.kind, messages: [f.detail] };
      case 'semAct':
        return { ...base, kind: f.kind, messages: [f.message] };
      default:
        return { ...base, kind: f.kind };
    }
  });
}

export type OverlayTraceGuidance = {
  /** Short text shown in the result summary line when `r.value` is absent, or null. */
  summary: string | null;
  /** Value passed to `ValidationTraceStrip` (`r.value`, a parenthesized placeholder, or null). */
  value: Term | string | null;
  /** Whether `ValidationTraceStrip` should render `(missing)`. */
  missingValue: boolean;
};

/**
 * Compute consistent summary and trace-strip guidance for an overlay validation result.
 * SHACL delegates absent-value handling to `shaclTraceAbsence`; ShEx cardinality
 * distinguishes zero-count missing values from positive under-minimum and over-maximum counts.
 */
export function overlayTraceGuidance(r: VResult): OverlayTraceGuidance {
  if (r.value) {
    return { summary: null, value: r.value, missingValue: false };
  }
  if (r.lang === 'shacl') {
    const absence = shaclTraceAbsence(r.component || r.kind);
    return {
      summary: absence.missingValue
        ? r.kind === 'minCount'
          ? 'no value'
          : 'missing value'
        : absence.value,
      value: absence.value,
      missingValue: absence.missingValue,
    };
  }
  if (r.kind === 'cardinality') {
    const count = r.count ?? 0;
    const min = r.min ?? 0;
    if (r.max != null && count > r.max) {
      const label = r.count != null ? `(too many: ${r.count}/${r.max})` : '(too many)';
      return { summary: label, value: label, missingValue: false };
    }
    if (count === 0 && min > 0) {
      return { summary: 'no value', value: null, missingValue: true };
    }
    if (count > 0 && count < min) {
      const label = `(too few: ${count}/${min})`;
      return { summary: label, value: label, missingValue: false };
    }
  }
  return { summary: null, value: null, missingValue: false };
}

// --- where the overlay's shapes come from --------------------------------------------

/** The overlay's source: the write-time guard, a shapes graph of the dataset, or the
 * Validate panel's SHACL shapes. */
export type OverlaySource =
  | { kind: 'guard' }
  | { kind: 'graph'; iri: string }
  | { kind: 'editor'; shapes: string; syntax: 'turtle' | 'shaclc' };

/** What the dataset offers the caller: a guard of a language, no guard, or no overlay. */
export type GuardProbe =
  | { state: 'shacl'; revision: Revision }
  | { state: 'shex' | 'none' }
  | { state: 'restricted' | 'unavailable'; message: string };

/** The reason shown when the caller's grants cover part of the dataset (§11.2). */
export const RESTRICTED_TEXT = 'Validation needs access to every graph';

/** A ShEx or absent guard answers the SHACL probe with an error, which has
 * no serving identity. Resolve the selected branch before reading its configuration. */
export async function branchRevision(target: string, signal: AbortSignal): Promise<Revision> {
  const { name } = splitTarget(target);
  return listedRevision(target, await branches(name, signal).catch(() => null));
}

/** Give early feedback before Apply and recheck before handing text to Query. */
export async function confirmHead(target: string, expected: Revision, signal: AbortSignal) {
  if (!sameRevision(await branchRevision(target, signal), expected)) throw new Error(changed);
}

/** Write receipts describe the commit. The headers identify which branch served it,
 * including a no-op at a head inherited from another branch. */
export async function confirmedReceipt(target: string, expected: Revision, res: Response) {
  const body = await res.json().catch(() => null);
  const receipt = receiptOf(body);
  const served = servingRevision(target, res.headers);
  if (
    res.status !== 200 ||
    res.headers.has('Sparkles-Dry-Run') ||
    res.headers.has('Sparkles-Dry-Run-Outcome') ||
    !receipt ||
    body.dryRun !== undefined ||
    body.outcome !== undefined ||
    body.error !== undefined ||
    !sameTarget(served, expected) ||
    body.dataset !== splitTarget(target).name ||
    body.datasetId !== served.datasetId ||
    receipt.commit.seq !== served.commit ||
    (receipt.committed
      ? receipt.commit.parent !== expected.commit || served.commit <= expected.commit
      : served.commit !== expected.commit)
  )
    throw new Error(changed);
  return receipt;
}

const PROBE_NODE = '<urn:x-sparkles:overlay-probe>';

/**
 * Find the guard's language with one cheap request: a SHACL validation of a node that
 * is not in the data against `shapes=guard`. A ShEx guard answers 400 naming ShEx, no
 * guard 404, a caller limited to some graphs 403.
 */
export async function probeGuard(ds: string, signal?: AbortSignal): Promise<GuardProbe> {
  try {
    const res = await request(`/${enc(ds)}/shacl?shapes=guard`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded', Accept: 'application/json' },
      body: new URLSearchParams({ target: PROBE_NODE }).toString(),
      signal,
    });
    return { state: 'shacl', revision: servingRevision(ds, res.headers) };
  } catch (e) {
    if (!(e instanceof ApiError)) throw e;
    if (e.code === 'no-such-branch') return { state: 'unavailable', message: e.message };
    if (e.status === 404) return { state: 'none' };
    if (e.status === 400 && /validates ShEx/.test(e.message)) return { state: 'shex' };
    if (e.status === 403)
      return {
        state: 'restricted',
        message: /limited to some graphs/.test(e.message) ? RESTRICTED_TEXT : e.message,
      };
    if (e.status === 501) return { state: 'unavailable', message: e.message };
    throw e;
  }
}

/** Requests of the overlay: at most this many nodes each, one in flight (§11.6). */
export const BATCH = 500;
/** With the editor's shapes the nodes go in the query string, so batches are smaller. */
export const EDITOR_BATCH = 100;
/** The most drawn nodes the overlay validates (§11.6). */
export const MAX_DRAWN = 1500;

/** A node as the routes take it: an IRI in angle brackets or a blank node label. */
const nodeArg = (t: Term) => (t.type === 'uri' ? `<${t.value}>` : `_:${t.value}`);

/** The nodes the overlay can validate: IRIs and blank nodes, first `MAX_DRAWN`. */
export function focusable(terms: Iterable<Term>): Term[] {
  const out: Term[] = [];
  const seen = new Set<string>();
  for (const t of terms) {
    if (t.type !== 'uri' && t.type !== 'bnode') continue;
    const k = termKey(t);
    if (seen.has(k)) continue;
    seen.add(k);
    out.push(t);
    if (out.length >= MAX_DRAWN) break;
  }
  return out;
}

function chunks<T>(xs: T[], n: number): T[][] {
  const out: T[][] = [];
  for (let i = 0; i < xs.length; i += n) out.push(xs.slice(i, i + n));
  return out;
}

export type ValidateOpts = {
  /** The state to validate at (`at=`); the head when empty. */
  at?: string;
  signal?: AbortSignal;
  /** Called after each batch with the results so far. */
  onbatch?: (results: VResult[], done: number, total: number) => void;
  /** The target already confirmed by the guard probe or an earlier validation. */
  expected?: Revision;
};

/** Validate one batch of nodes against a source. */
async function batch(
  ds: string,
  source: OverlaySource,
  lang: 'shacl' | 'shex',
  nodes: Term[],
  opts: ValidateOpts,
): Promise<{ results: VResult[]; revision: Revision }> {
  const q = new URLSearchParams();
  if (opts.at) q.set('at', opts.at);
  if (lang === 'shex') {
    q.set('schema', 'guard');
    q.set('results', 'nonconformant');
    const res = await request(`/api/v1/datasets/${enc(ds)}/validation/shex?${q}`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded', Accept: 'application/json' },
      body: new URLSearchParams({
        map: nodes.map((n) => `${nodeArg(n)}@START`).join(','),
      }).toString(),
      signal: opts.signal,
    });
    const revision = servingRevision(ds, res.headers);
    const report = (await res.json()) as ShexReport;
    return { results: report.results.flatMap(fromShex), revision };
  }
  let res: Response;
  if (source.kind === 'editor') {
    for (const n of nodes) q.append('target', nodeArg(n));
    res = await request(`/${enc(ds)}/shacl?${q}`, {
      method: 'POST',
      headers: {
        'Content-Type': source.syntax === 'shaclc' ? 'text/shaclc' : 'text/turtle',
        Accept: 'application/json',
      },
      body: source.shapes,
      signal: opts.signal,
    });
  } else {
    q.set('shapes', source.kind === 'guard' ? 'guard' : source.iri);
    const form = new URLSearchParams();
    for (const n of nodes) form.append('target', nodeArg(n));
    res = await request(`/${enc(ds)}/shacl?${q}`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded', Accept: 'application/json' },
      body: form.toString(),
      signal: opts.signal,
    });
  }
  const revision = servingRevision(ds, res.headers);
  const report = (await res.json()) as ShaclReport;
  return { results: report.results.map(fromShacl), revision };
}

/**
 * The results of one batch of nodes from the guard's quality record, or null when the
 * record does not have the head's results or keeps only one of several alike.
 */
async function recorded(
  ds: string,
  lang: 'shacl' | 'shex',
  nodes: Term[],
  signal?: AbortSignal,
): Promise<{ results: VResult[]; revision: Revision } | null> {
  const form = new URLSearchParams({ language: lang });
  for (const n of nodes) form.append('focus', nodeArg(n));
  let res: Response;
  try {
    res = await request(`/api/v1/datasets/${enc(ds)}/validation/results`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded', Accept: 'application/json' },
      body: form.toString(),
      signal,
    });
  } catch (e) {
    // no record, a head it does not have, or a server without one
    if (e instanceof ApiError && [404, 405, 501].includes(e.status)) return null;
    throw e;
  }
  const revision = servingRevision(ds, res.headers);
  const page = (await res.json()) as ValidationResults;
  if (!page.results || page.results.length !== page.total) return null;
  // the record keeps one of the results that share a key: the others can differ, and it can
  // be one that is resolved
  if (page.results.some((r) => r.count > 1 || r.stale)) return null;
  return {
    results: page.results.flatMap((r) =>
      lang === 'shex' ? fromShex(r.result as ShexResult) : [fromShacl(r.result as ShaclResult)],
    ),
    revision,
  };
}

/**
 * Validate `nodes` against `source`, in batches of `BATCH` (`EDITOR_BATCH` for the
 * editor's shapes), one in flight. A ShEx guard is `lang: 'shex'`. The guard's results at
 * the head come from its quality record when that has them, which validates nothing.
 */
export async function validateNodes(
  ds: string,
  source: OverlaySource,
  lang: 'shacl' | 'shex',
  nodes: Term[],
  opts: ValidateOpts = {},
): Promise<{ results: VResult[]; revision: Revision | undefined }> {
  const size = source.kind === 'editor' ? EDITOR_BATCH : BATCH;
  const all: VResult[] = [];
  const parts = chunks(nodes, size);
  let done = 0;
  let revision: Revision | undefined;
  let record = source.kind === 'guard' && !opts.at;
  for (const part of parts) {
    const known = record ? await recorded(ds, lang, part, opts.signal) : null;
    record = known !== null;
    const page = known ?? (await batch(ds, source, lang, part, opts));
    if (
      (opts.expected && !sameTarget(opts.expected, page.revision)) ||
      (revision && !sameRevision(revision, page.revision))
    )
      throw new Error(changed);
    revision = page.revision;
    all.push(...page.results);
    done += part.length;
    opts.onbatch?.(all, done, nodes.length);
  }
  return { results: all, revision };
}

// --- badges ------------------------------------------------------------------------

export type Badge = {
  count: number;
  worst: Severity;
  /** The mark and the count, such as `✕2`. */
  text: string;
  /** The counts in words, such as `2 violations` or `1 violation, 1 warning`. */
  words: string;
};

export const MARK: Record<Severity, string> = { violation: '✕', warning: '⚠', info: 'ⓘ' };
const RANK: Record<Severity, number> = { violation: 3, warning: 2, info: 1 };

const plural = (n: number, w: string) => `${fmtInt(n)} ${w}${n === 1 ? '' : 's'}`;

/** The counts of some results by severity, in words, worst first. */
export function countsText(rs: { severity: Severity }[]): string {
  const c = { violation: 0, warning: 0, info: 0 };
  for (const r of rs) c[r.severity]++;
  const parts: string[] = [];
  if (c.violation) parts.push(plural(c.violation, 'violation'));
  if (c.warning) parts.push(plural(c.warning, 'warning'));
  if (c.info) parts.push(`${fmtInt(c.info)} info`);
  return parts.join(', ');
}

/** The id Explore draws a literal value node with: one node per subject, predicate and value. */
export const literalNodeId = (focus: Term, predicate: string, value: Term) =>
  `lit:${termKey(focus)}|${predicate}|${termKey(value)}`;

/**
 * The drawn nodes a result belongs to: its focus node, and a literal value drawn as its
 * own node. When the path is not one predicate, a literal node of the focus with the
 * same value counts.
 */
export function nodesOf(r: VResult, drawn: ReadonlySet<string>): string[] {
  const out: string[] = [];
  const focus = termKey(r.focus);
  if (drawn.has(focus)) out.push(focus);
  if (r.value?.type === 'literal') {
    if (r.path && !r.inverse) {
      const id = literalNodeId(r.focus, r.path, r.value);
      if (drawn.has(id)) out.push(id);
    } else {
      const head = `lit:${focus}|`;
      const tail = `|${termKey(r.value)}`;
      for (const id of drawn) if (id.startsWith(head) && id.endsWith(tail)) out.push(id);
    }
  }
  return out;
}

/** The results of each drawn node. */
export function resultsByNode(
  results: VResult[],
  drawn: ReadonlySet<string>,
): Map<string, VResult[]> {
  const m = new Map<string, VResult[]>();
  for (const r of results) {
    for (const id of nodesOf(r, drawn)) {
      const l = m.get(id);
      if (l) l.push(r);
      else m.set(id, [r]);
    }
  }
  return m;
}

/** A badge per drawn node with results: its count and its worst severity. */
export function badges(byNode: Map<string, VResult[]>): Map<string, Badge> {
  const out = new Map<string, Badge>();
  for (const [id, rs] of byNode) {
    let worst: Severity = 'info';
    for (const r of rs) if (RANK[r.severity] > RANK[worst]) worst = r.severity;
    out.set(id, {
      count: rs.length,
      worst,
      text: `${MARK[worst]}${rs.length}`,
      words: countsText(rs),
    });
  }
  return out;
}

/** The text of the list's Validation column: the counts, or nothing for a clean node. */
export const validationCell = (b: Badge | undefined) => (b ? b.words : '');

/** A node's results grouped by shape and constraint, in first-seen order. */
export function groupResults(rs: VResult[]): { shape: string; kind: string; results: VResult[] }[] {
  const groups = new Map<string, { shape: string; kind: string; results: VResult[] }>();
  for (const r of rs) {
    const k = `${r.shape}\u0000${r.kind}`;
    const g = groups.get(k) ?? { shape: r.shape, kind: r.kind, results: [] };
    g.results.push(r);
    groups.set(k, g);
  }
  return [...groups.values()];
}

/** The results panel lists this many results of a node and counts the rest (§11.6). */
export const PANEL_LIMIT = 100;

// --- previews of a suggested fix (C15) ---------------------------------------------

/** The preview document of a dry run of `/{ds}/update` (docs/specs/C15-write-previews.md §2.3). */
export type WritePreview = {
  dryRun: true;
  wouldCommit: boolean;
  outcome: string;
  head: number;
  /** The counts cover every graph, so a caller whose grants cover only some gets none. */
  commit?: { inserted?: number; deleted?: number };
  changes?: { total: number; limit: number; truncated: boolean; quads: DiffQuad[] };
  validation?: GuardReport & { strategy?: string; focused?: ShaclReport & { nodes: Term[] } };
  /** The consequences of the write, when the preview asked for them. */
  entailments?: EntailmentDiff | null;
  entailmentsUnavailable?: string;
  error?: string;
};

const PREVIEW = 'application/vnd.sparkles.update-preview+json';
const APPLY = 'application/vnd.sparkles.update-apply+json';

// Keep form delimiters out of both bodies even if a peer loses the media type.
function envelope(body: Record<string, string | string[] | undefined>) {
  return JSON.stringify(body).replaceAll('&', '\\u0026');
}

/** Only the writer can check this condition atomically. Once sent, a write must
 * finish independently of the panel's abortable reads. `beforeSend` can still refuse it
 * until then. */
export function applyUpdate(
  ds: string,
  sparql: string,
  reviewed: Revision,
  graph?: string,
  signal?: AbortSignal,
  beforeSend?: () => void,
) {
  return request(`/${enc(ds)}/update?receipt=true`, {
    method: 'POST',
    redirect: 'error',
    headers: {
      'Content-Type': APPLY,
      Accept: 'application/json',
      'If-Match': revisionTag(reviewed),
    },
    body: envelope({ applyUpdate: sparql, datasetId: reviewed.datasetId, graph }),
    signal,
    beforeSend,
  });
}

const previewStatus = new Map([
  ['commit', 200],
  ['no-change', 200],
  ['rejected', 422],
  ['precondition-failed', 412],
  ['storage-refused', 507],
]);

const count = (n: number | undefined): n is number => Number.isSafeInteger(n) && n! >= 0;
const term = (s: string) => typeof s === 'string' && s.length > 0;

type UpdateReport = WritePreview & {
  dataset: string;
  datasetId: string;
  branchId?: string;
  branch?: string;
  committed: boolean;
  commit: { seq: number; parent: number | null; inserted?: number; deleted?: number };
  storage?: { status: string };
  precondition?: { status: string };
};

function validSummary(
  { changes, commit, wouldCommit, head }: UpdateReport,
  limit: number,
  exact: boolean,
) {
  if (!commit || !count(commit.seq)) return false;
  const { inserted, deleted } = commit;
  // Both counts are left out together, for a caller whose grants cover only some graphs.
  const redacted = inserted === undefined && deleted === undefined;
  if (!redacted && !(count(inserted) && count(deleted))) return false;
  if (wouldCommit ? commit.parent !== head || commit.seq <= head : commit.seq !== head)
    return false;
  // a preview that asks for no list gets none
  if (!limit) return changes === undefined;
  if (!changes) return false;
  const { quads, total, truncated } = changes;
  const partial = total > limit;
  if (
    !Array.isArray(quads) ||
    !count(total) ||
    changes.limit !== limit ||
    quads.length !== Math.min(total, limit) ||
    truncated !== partial ||
    !quads.every(
      (q) =>
        q &&
        (q.op === '+' || q.op === '-') &&
        term(q.subject) &&
        term(q.predicate) &&
        term(q.object) &&
        (q.graph === null || term(q.graph)),
    )
  )
    return false;
  // On a no-op the commit describes the inherited head, not the proposed changes.
  if (!wouldCommit) return total === 0;
  // A bulk commit may count the quads it was given instead of the net changes.
  if (!exact || !count(inserted) || !count(deleted)) return true;
  const added = quads.filter((q) => q.op === '+').length;
  return inserted + deleted === total && added <= inserted && quads.length - added <= deleted;
}

function validGuard(guard: WritePreview['validation']) {
  if (guard === undefined) return true;
  return (
    !!guard &&
    ['passed', 'warned', 'rejected', 'skipped', 'bypassed'].includes(guard.status ?? '') &&
    (guard.truncated === undefined || typeof guard.truncated === 'boolean') &&
    (guard.total === undefined || count(guard.total)) &&
    (guard.results === undefined ||
      (Array.isArray(guard.results) &&
        guard.results.every((r) => r && typeof r === 'object' && !Array.isArray(r))))
  );
}

type PreviewAnswer = { headers: Headers; status: number; body: unknown };

/** The answer to a dry run. A refusal marked as a dry run is an answer too. */
export async function previewAnswer(send: () => Promise<Response>): Promise<PreviewAnswer> {
  try {
    const res = await send();
    return { headers: res.headers, status: res.status, body: await res.json() };
  } catch (e) {
    if (!(e instanceof ApiError) || !e.headers || e.body?.dryRun !== true) throw e;
    return { headers: e.headers, status: e.status, body: e.body };
  }
}

/**
 * The report of a dry run against `expected`, once its markers, its identity and its counts
 * agree with each other. `exact` holds the commit's counts to the listed changes.
 */
export function acceptPreview(
  ds: string,
  expected: Revision,
  { headers, status, body }: PreviewAnswer,
  limit: number,
  exact = true,
): WritePreview {
  const served = servingRevision(ds, headers);
  const report = body as UpdateReport;
  if (
    !sameRevision(expected, served) ||
    report?.dataset !== splitTarget(ds).name ||
    report.datasetId !== served.datasetId ||
    (report.branchId !== undefined && report.branchId !== served.branchId) ||
    (report.branch !== undefined && report.branch !== splitTarget(ds).branch) ||
    report.head !== served.commit
  )
    throw new Error(changed);
  if (
    headers.get('Content-Type')?.split(';')[0].trim().toLowerCase() !== 'application/json' ||
    headers.get('Sparkles-Dry-Run') !== 'true' ||
    headers.get('Sparkles-Dry-Run-Outcome') !== report.outcome ||
    previewStatus.get(report.outcome) !== status ||
    report.dryRun !== true ||
    report.committed !== false ||
    typeof report.wouldCommit !== 'boolean' ||
    (report.outcome === 'rejected' && !report.wouldCommit) ||
    (status === 200 &&
      (report.wouldCommit !== (report.outcome === 'commit') ||
        report.error !== undefined ||
        report.validation?.status === 'rejected' ||
        (report.storage !== undefined && report.storage?.status !== 'fits') ||
        (report.precondition !== undefined && report.precondition?.status !== 'passed'))) ||
    !validGuard(report.validation) ||
    !validSummary(report, limit, exact)
  )
    throw new Error('The server did not return a consistent update preview. Apply is disabled.');
  return report;
}

/** Apply support comes only from this response's Accept-Post, never from the body or a
 * previous preview. */
export async function previewUpdate(
  ds: string,
  sparql: string,
  expected: Revision,
  changes = 20,
  signal?: AbortSignal,
  graph?: string,
  focus?: Term,
  /** Compare the inferences of the recorded program before and after the write. */
  entailments = false,
  /** The program to compare them under in place of the recorded one. */
  profile?: string,
): Promise<{ report: WritePreview; canApply: boolean }> {
  let answer: PreviewAnswer;
  try {
    const analysis = entailments
      ? `&entailments=true${profile ? `&profile=${enc(profile)}` : ''}`
      : '';
    answer = await previewAnswer(() =>
      request(`/${enc(ds)}/update?changes=${changes}${analysis}`, {
        method: 'POST',
        redirect: 'error',
        headers: { 'Content-Type': PREVIEW, Accept: 'application/json' },
        body: envelope({
          previewUpdate: sparql,
          graph,
          focus: focus ? [nodeArg(focus)] : undefined,
        }),
        signal,
      }),
    );
  } catch (e) {
    if (
      e instanceof ApiError &&
      (e.status === 415 || (e.status === 400 && /missing '?update'? parameter/i.test(e.message)))
    )
      throw new Error('This server does not support safe update previews.');
    throw e;
  }
  const report = acceptPreview(ds, expected, answer, changes);
  if (
    graph !== undefined &&
    report.changes?.quads.some((q) => q.graph !== (graph === 'default' ? null : `<${graph}>`))
  )
    throw new Error('The server did not return a consistent update preview. Apply is disabled.');
  const canApply =
    answer.headers
      .get('Accept-Post')
      ?.split(',')
      .some((type) => type.trim().toLowerCase() === APPLY) ?? false;
  return { report, canApply: report.outcome === 'commit' && canApply };
}

const valueOf = (t: unknown): string => {
  const x = (t ?? {}) as { type?: string; value?: unknown };
  if (x.type === 'start') return 'START';
  if (x.type === 'bnode') return `_:${String(x.value ?? '')}`;
  return typeof x.value === 'string' ? x.value : '';
};

/** The statuses of a guard summary that validated the candidate state. */
const CHECKED = new Set(['passed', 'warned', 'rejected']);

/**
 * Whether a preview's guard summary says the result would be resolved. It `remains` when
 * the summary lists it: the same focus node, shape, component, path and value. Its absence
 * means `resolved` only when the summary is conclusive: the guard validated the state
 * (`passed`, `warned` or `rejected`), the list is not truncated, and it lists every result
 * of the state. A full validation lists them all. An incremental one lists only the shapes
 * and focus nodes it validated again, so its list is complete only when its exact `total`
 * equals the number listed. Everything else is `unknown`.
 */
export function resolution(r: VResult, p: WritePreview): 'resolved' | 'remains' | 'unknown' {
  const v = p.validation;
  if (!v || (v.language && v.language !== r.lang)) return 'unknown';
  if (r.lang === 'shacl' && v.focused && CHECKED.has(v.status ?? '')) {
    const { nodes, results, conforms } = v.focused;
    if (
      !Array.isArray(nodes) ||
      !nodes.some((n) => n && termKey(n) === termKey(r.focus)) ||
      !Array.isArray(results) ||
      conforms !== (results.length === 0) ||
      !results.every((x) => x?.focusNode && x.sourceShape && x.sourceConstraintComponent)
    )
      return 'unknown';
    return resolution(r, {
      ...p,
      validation: { language: 'shacl', status: v.status, strategy: 'full', results },
    });
  }
  const focus = valueOf(r.focus);
  const value = r.value ? termKey(r.value) : null;
  const listed = (v.results ?? []).some((x) => {
    if (r.lang === 'shex') return valueOf(x.node) === focus && valueOf(x.shape) === r.shape;
    if (valueOf(x.focusNode) !== focus || valueOf(x.sourceShape) !== r.shape) return false;
    if (r.component && valueOf(x.sourceConstraintComponent) !== r.component) return false;
    if (value != null && (!x.value || termKey(x.value as Term) !== value)) return false;
    const path = r.path ?? r.pathText;
    return path == null || valueOf(x.resultPath) === path;
  });
  if (listed) return 'remains';
  if (v.truncated || !CHECKED.has(String(v.status ?? ''))) return 'unknown';
  if (v.strategy === 'full') return 'resolved';
  return v.total === (v.results ?? []).length ? 'resolved' : 'unknown';
}

/**
 * The graph a suggested fix writes, from the guard's `dataGraph` (see `FixGraph` in
 * fixes.ts): the default graph for none, `default` or a list of only the default graph,
 * the IRI of a list of one named graph, and `choose` for `union` or several graphs. On a
 * server that serves the union as the default graph (`unionDefault`), the default graph
 * is the union, so it also gives `choose`.
 */
export function fixGraph(
  dataGraph: string | string[] | undefined,
  unionDefault = false,
): string | null | 'choose' {
  const DEFAULT = 'urn:x-arq:DefaultGraph';
  const dflt = unionDefault ? 'choose' : null;
  if (dataGraph == null || dataGraph === 'default') return dflt;
  if (typeof dataGraph === 'string') return dataGraph === 'union' ? 'choose' : dflt;
  const named = dataGraph.filter((g) => g !== DEFAULT && g !== 'default');
  if (named.length === 0) return dflt;
  if (unionDefault && named.length < dataGraph.length) return 'choose';
  if (named.length === 1 && named.length === dataGraph.length) return named[0];
  return 'choose';
}

/**
 * The graph a fix writes for a source of the overlay: the guard's graph for the guard. The
 * shapes-graph and editor sources validate the default graph, which is the union of the
 * graphs on a union-default server, and `unionDefault` is null until it is known.
 */
export function sourceFixGraph(
  kind: 'guard' | 'graph' | 'editor',
  guardGraph: string | null | 'choose',
  unionDefault: boolean | null,
): string | null | 'choose' {
  if (kind === 'guard') return guardGraph;
  return unionDefault === false ? null : 'choose';
}

/** The datatype IRI of a ShEx constraint such as `xsd:integer` or `<http://…>`, or null. */
export function expandIri(text: string, prefixes: PrefixMap): string | null {
  const t = text.trim();
  if (t.startsWith('<') && t.endsWith('>')) return t.slice(1, -1);
  const m = /^([A-Za-z][\w.-]*|):(\S*)$/.exec(t);
  if (!m) return null;
  const ns = prefixes[m[1]] ?? WELL_KNOWN[m[1]];
  return ns ? ns + m[2] : null;
}
