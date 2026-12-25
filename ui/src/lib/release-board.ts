// The release board (docs/specs/C31-checks-and-protected-merges/SPEC.md): what merging a
// source branch into a target would do to the dataset's stored answers, grouped by the gate
// suite that pins each answer. This module holds the rules, without requests or state, and
// `release-board.svelte.ts` reads the data and runs the comparisons.
//
// The server judges a gate on the merged candidate, but it runs a stored query only at a
// commit. For a fast-forward the candidate holds the source's data except the graph of gate
// run records, which a merge leaves on its own branch. When that graph differs between the
// heads, or cannot be compared, the board calls its result a difference of the branch heads.
// Without a fast-forward it does not state whether an answer changed.

import {
  ApiError,
  type Branch,
  type DiffQuad,
  type MergeOutcome,
  type SparklesResult,
  type StoredQuery,
  type Term,
} from './api';
import { remainingConflicts } from './branches';
import type { GateCheckResult, GateSuiteVerdict } from './merge-gate';
import { completeResult, graphRows } from './query-result';
import { sparqlIri, toSparql } from './rdf';
import { diffRows, ROW_DIFF_LIMIT, rowKey, type Mark, type Row } from './rowdiff';
import { sha256 } from './sha256';
import { isRequired } from './stored-queries';

// --- states -----------------------------------------------------------------------------

/** What the board says of an answer. The last two are of a comparison that has not ended. */
export type CellStatus =
  | 'unchanged'
  | 'changed'
  | 'blocked'
  | 'unavailable'
  | 'unsupported'
  | 'pending'
  | 'comparing';

export const STATUS_LABEL: Record<CellStatus, string> = {
  unchanged: 'Unchanged',
  changed: 'Changed',
  blocked: 'Blocked',
  unavailable: 'Unavailable',
  unsupported: 'Unsupported',
  pending: 'Not compared',
  comparing: 'Comparing…',
};

/** The settled states, in the order the board counts them. */
export const SETTLED = ['blocked', 'changed', 'unchanged', 'unavailable', 'unsupported'] as const;

/** Why a read gave nothing. */
export type Failure = 'unauthorized' | 'unsupported' | 'unavailable';

/** A read the board makes on its own, so that one refusal leaves the others in view. */
export type Loaded<T> =
  | { state: 'loading' }
  | { state: 'ready'; value: T }
  | { state: Failure; message: string };

/**
 * Sort a failed read. `known` says that the dataset and its branches exist, so a `404` then
 * means that the server has no such route.
 */
export function failureOf(e: unknown, known = false): { state: Failure; message: string } {
  const message = e instanceof Error ? e.message : String(e);
  if (!(e instanceof ApiError)) return { state: 'unavailable', message };
  if (e.status === 401 || e.status === 403) return { state: 'unauthorized', message };
  if (e.status === 405 || e.status === 501 || (e.status === 404 && known && !e.code))
    return { state: 'unsupported', message };
  return { state: 'unavailable', message };
}

// --- the gate's checks ------------------------------------------------------------------

/** A required suite of `GET /$/gate/{ds}/{branch}`. */
export type RequiredSuite = {
  suite: string;
  revision: string;
  state: 'current' | 'changed' | 'missing' | 'invalid';
  currentRevision?: string | null;
};

/** A check as its suite graph describes it. */
export type SuiteCheck = {
  suite: string;
  check: string;
  type: string;
  label?: string;
  /** The stored query a check pins: its name, its version and the digest of its text. */
  query?: { name: string; version: number; digest?: string };
};

const CHK = 'urn:x-sparkles:checks#';

/** The most checks the board reads from the suite graphs. */
export const CHECK_LIMIT = 2000;

/** The checks of `suites`, each with the stored query it pins. */
export function checksQuery(suites: string[]): string {
  return `PREFIX chk: <${CHK}>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?suite ?check ?type ?label ?name ?version ?digest WHERE {
  VALUES ?suite { ${suites.map(sparqlIri).join(' ')} }
  GRAPH ?suite {
    ?suite chk:check ?check . ?check a ?type .
    FILTER(STRSTARTS(STR(?type), "${CHK}"))
    OPTIONAL { ?check rdfs:label ?label }
    OPTIONAL {
      ?check chk:storedQuery ?name ; chk:storedQueryVersion ?version
      OPTIONAL { ?check chk:storedQueryDigest ?digest }
    }
  }
} ORDER BY ?suite ?check LIMIT ${CHECK_LIMIT + 1}`;
}

/**
 * The rows of `checksQuery`, one check each: the first label of several is kept. As in the
 * gate, only a type of the checks vocabulary says what a check is. A node may have others.
 */
export function parseChecks(rows: Record<string, Term | undefined>[]): SuiteCheck[] {
  const out = new Map<string, SuiteCheck>();
  const text = (t: Term | undefined) => (t && t.type !== 'triple' ? t.value : undefined);
  for (const r of rows) {
    const suite = text(r.suite);
    const check = text(r.check);
    const type = text(r.type);
    if (!suite || !check || !type?.startsWith(CHK)) continue;
    const key = `${suite}\u0000${check}`;
    if (out.has(key)) continue;
    const name = text(r.name);
    const version = Number(text(r.version));
    out.set(key, {
      suite,
      check,
      type: type.slice(CHK.length),
      label: text(r.label),
      query:
        name && Number.isSafeInteger(version)
          ? { name, version, digest: text(r.digest) }
          : undefined,
    });
  }
  return [...out.values()];
}

/**
 * Whether every check of every required suite was read, so that an answer none of them pins
 * is known to have no gate. `checks` is null when the read failed or was cut short. A suite
 * graph that the caller may not read lists no checks, or fewer than the verdict names.
 */
export function gatesComplete(
  required: RequiredSuite[] | null,
  checks: SuiteCheck[] | null,
  verdicts: GateSuiteVerdict[],
): boolean {
  if (!required || !checks) return false;
  const listed = new Set(checks.map((c) => `${c.suite}\u0000${c.check}`));
  const suites = new Set(checks.map((c) => c.suite));
  return (
    [...required, ...verdicts].every((s) => suites.has(s.suite)) &&
    verdicts.every((v) =>
      [...(v.blocked ?? []), ...(v.report?.results ?? []).map((r) => r.check)].every((c) =>
        listed.has(`${v.suite}\u0000${c}`),
      ),
    )
  );
}

// --- the grid ---------------------------------------------------------------------------

/** What to run for an answer's comparison. */
export type AnswerRead = {
  name: string;
  version: number;
  /** The catalog's digest of the definition, which binds both reads to it. */
  digest?: string;
  /** The owner of a private query, whose name another owner may use too. */
  owner?: string;
  /**
   * A gate's pin, with the digest of the text it names. The definition is looked up and
   * checked against it before the answer is read.
   */
  pin?: { textDigest?: string };
};

export type RowChanges = {
  vars: string[];
  /** Only the rows that one side has. */
  rows: Row[];
  marks: Mark[];
  added: number;
  removed: number;
  unchanged: number;
};

/** The outcome of a comparison. */
export type Comparison =
  | { status: 'unchanged'; reason: string; changes?: undefined }
  | { status: 'changed'; reason: string; changes?: RowChanges }
  | {
      status: 'unavailable' | 'unsupported';
      reason: string;
      changes?: undefined;
    };

export type Cell = {
  /** Unique on the board and the same after a refresh. */
  key: string;
  title: string;
  description?: string;
  /** Who can read the answer. */
  audience: string;
  status: CellStatus;
  reason: string;
  read?: AnswerRead;
  /** The catalog's version, when the gate pins another. */
  currentVersion?: number;
  /** The check that pins the answer, or that blocks without pinning one. */
  check?: string;
  result?: GateCheckResult;
  /** A comparison of this answer is running, which no other may join or replace. */
  running?: boolean;
  /** The gate settled the state, so no comparison changes it. */
  judged?: boolean;
  /** The comparison, also of an answer whose gate blocks. */
  comparison?: Comparison;
};

export type Group = {
  /** The suite's IRI, or null for the answers no suite pins. */
  suite: string | null;
  required?: RequiredSuite;
  verdict?: GateSuiteVerdict;
  /** Checks of the suite that pin no answer and do not block. */
  otherChecks: number;
  /** Checks that only the verdict names and that do not block. What they pin is unknown. */
  unlistedChecks: number;
  cells: Cell[];
};

/** Who reads a stored query. The server has no other record of an answer's audience. */
export function audienceOf(q: Pick<StoredQuery, 'visibility' | 'owner'> | undefined): string {
  if (!q) return 'Unknown';
  if (q.visibility !== 'private') return 'Dataset readers';
  return q.owner ? `Private to ${q.owner}` : 'Private';
}

/** Why no comparison can say what the merge does to an answer, or null when one can. */
export function candidateProblem(p: MergeOutcome): string | null {
  if (remainingConflicts(p) > 0)
    return 'The merge has open conflicts, so there is no candidate to read answers from.';
  if (!p.upToDate && !p.fastForward)
    return `${p.target.branch} has commits that ${p.source.branch} lacks, and the server does not run stored queries on a merged candidate. Merge ${p.target.branch} into ${p.source.branch} to compare the answers.`;
  return null;
}

/** Why a definition cannot be compared, whatever the data, or null. */
export function definitionProblem(q: Pick<StoredQuery, 'kind' | 'parameters'>): string | null {
  if (q.kind === 'UPDATE') return 'A stored update has no answer to compare.';
  const missing = Object.entries(q.parameters ?? {})
    .filter(([, p]) => isRequired(p))
    .map(([n]) => n);
  return missing.length
    ? `The query needs a value for ${missing.join(', ')}, and the board runs only queries that have defaults.`
    : null;
}

/**
 * Why the answer a gate pins cannot be read with the definition `d` that the catalog holds
 * under the pinned name and version, or null. The rules are those of the gate: a version
 * number alone does not name a definition, since a query that is deleted and stored again
 * starts from version 1.
 */
export function pinProblem(read: AnswerRead, d: StoredQuery): Comparison | null {
  const what = `version ${read.version} of the stored query ${read.name}`;
  const digest = read.pin?.textDigest;
  if (!digest)
    return {
      status: 'unavailable',
      reason: `The suite does not pin the text of ${what}, so the text could change under the same version.`,
    };
  if (d.version.version !== read.version || typeof d.query !== 'string')
    return { status: 'unavailable', reason: `The server did not return ${what}.` };
  if (`sha256:${sha256(d.query)}` !== digest)
    return {
      status: 'unavailable',
      reason: `In the catalog, ${what} is not the query the suite pinned.`,
    };
  if (d.kind === 'UPDATE' || Object.keys(d.parameters ?? {}).length)
    return {
      status: 'unsupported',
      reason:
        d.kind === 'UPDATE'
          ? 'A stored update has no answer to compare.'
          : 'The query takes parameters, which a gate check cannot give.',
    };
  return null;
}

export type BoardInput = {
  preview: MergeOutcome;
  required: RequiredSuite[];
  checks: SuiteCheck[];
  /** The visible stored queries, or null when the catalog could not be read. */
  queries: StoredQuery[] | null;
};

/** How a check stands in the verdict, before its answer is compared. */
function judged(
  verdict: GateSuiteVerdict | undefined,
  check: string,
  needed: boolean,
): {
  status: 'blocked' | 'unavailable';
  reason: string;
  result?: GateCheckResult;
} | null {
  const result = verdict?.report?.results?.find((r) => r.check === check);
  if (result?.status === 'error' && result.blocks)
    return {
      status: 'unavailable',
      reason: `The gate could not judge the check${result.code ? ` (${result.code})` : ''}, which refuses the merge.`,
      result,
    };
  if (result?.blocks || verdict?.blocked?.includes(check))
    return {
      status: 'blocked',
      reason: result?.messages?.[0] ?? 'The check blocks the merge.',
      result,
    };
  if (result) return null;
  if (verdict?.error)
    return {
      status: 'unavailable',
      reason: `The gate did not judge the suite (${verdict.error}), which refuses the merge.`,
    };
  return needed && !verdict
    ? {
        status: 'unavailable',
        reason: 'The server returned no gate verdict for this candidate.',
      }
    : null;
}

export const upToDateReason = (p: MergeOutcome) => `${p.target.branch} already has every change.`;

/**
 * The board's groups: one for each required suite in the gate's order, then the answers that
 * no suite pins. A check that blocks without pinning an answer gets a row of its own, so that
 * the grid never shows a refused merge as clear.
 */
export function buildGroups({ preview, required, checks, queries }: BoardInput): Group[] {
  const problem = candidateProblem(preview);
  const conflicted = remainingConflicts(preview) > 0;
  const needsVerdict = !preview.upToDate && !conflicted;
  // a suite pins the dataset's definition, never a private one of the same name
  const shared = (queries ?? []).filter((q) => q.visibility !== 'private');
  const catalog = new Map(shared.map((q) => [q.name, q]));
  const verdicts = new Map((preview.gate?.suites ?? []).map((s) => [s.suite, s]));
  const pinned = new Set<string>();

  const settle = (cell: Cell, q: StoredQuery | undefined): Cell => {
    if (cell.status !== 'pending') {
      // the gate's word stands; the comparison still runs for the evidence
      if (problem || preview.upToDate || !q) cell.read = undefined;
      return cell;
    }
    const refuse = (status: CellStatus, reason: string) =>
      Object.assign(cell, { status, reason, read: undefined });
    if (!queries) return refuse('unavailable', 'The stored query catalog could not be read.');
    if (!q) return refuse('unavailable', 'The stored query is not in the catalog you can read.');
    // the catalog lists the latest version, which says nothing of the one a gate pins
    const unsupported = cell.read?.pin ? null : definitionProblem(q);
    if (unsupported) return refuse('unsupported', unsupported);
    if (problem) return refuse('unavailable', problem);
    // a pinned definition is still looked up, since it may be gone
    if (preview.upToDate && !cell.read?.pin) return refuse('unchanged', upToDateReason(preview));
    return cell;
  };

  const suites = [...new Set([...required.map((r) => r.suite), ...verdicts.keys()])];
  const groups = suites.map((suite): Group => {
    const verdict = verdicts.get(suite);
    const own = checks.filter((c) => c.suite === suite);
    const cells: Cell[] = [];
    let otherChecks = 0;
    let unlistedChecks = 0;
    const seen = new Set<string>();
    for (const c of own) {
      seen.add(c.check);
      const j = judged(verdict, c.check, needsVerdict);
      const result = verdict?.report?.results?.find((r) => r.check === c.check);
      const answer = c.type === 'QueryCheck' ? c.query : undefined;
      if (!answer) {
        if (j?.status === 'blocked' || result?.status === 'error')
          cells.push({
            key: `${suite}\u0000${c.check}`,
            title: c.label ?? c.check,
            description: `${c.type}, which pins no stored answer`,
            audience: 'Gate check',
            status: j?.status ?? 'unavailable',
            reason: j?.reason ?? `The advisory check could not run (${result?.code ?? 'error'}).`,
            check: c.check,
            result,
          });
        else otherChecks++;
        continue;
      }
      pinned.add(answer.name);
      const q = catalog.get(answer.name);
      cells.push(
        settle(
          {
            key: `${suite}\u0000${c.check}`,
            title: answer.name,
            description: c.label ?? q?.description,
            audience: audienceOf(q),
            status: j?.status ?? 'pending',
            reason: j?.reason ?? '',
            judged: !!j,
            read: {
              name: answer.name,
              version: answer.version,
              pin: { textDigest: answer.digest },
            },
            currentVersion:
              q && q.version.version !== answer.version ? q.version.version : undefined,
            check: c.check,
            result,
          },
          q,
        ),
      );
    }
    // a verdict names checks whose suite graph the caller could not read
    for (const check of new Set([
      ...(verdict?.blocked ?? []),
      ...(verdict?.report?.results ?? []).map((r) => r.check),
    ])) {
      if (seen.has(check)) continue;
      const j = judged(verdict, check, needsVerdict);
      if (!j) {
        unlistedChecks++;
        continue;
      }
      cells.push({
        key: `${suite}\u0000${check}`,
        title: check,
        audience: 'Gate check',
        status: j.status,
        reason: j.reason,
        check,
        result: j.result,
      });
    }
    return {
      suite,
      required: required.find((r) => r.suite === suite),
      verdict,
      otherChecks,
      unlistedChecks,
      cells,
    };
  });

  const free = (queries ?? [])
    .filter((q) => q.visibility === 'private' || !pinned.has(q.name))
    .map((q) =>
      settle(
        {
          key: `\u0000${q.owner ?? ''}\u0000${q.name}`,
          title: q.name,
          description: q.description,
          audience: audienceOf(q),
          status: 'pending',
          reason: '',
          read: {
            name: q.name,
            version: q.version.version,
            digest: q.version.digest,
            owner: q.visibility === 'private' ? q.owner : undefined,
          },
        },
        q,
      ),
    );
  if (free.length) groups.push({ suite: null, otherChecks: 0, unlistedChecks: 0, cells: free });
  return groups;
}

/** A statement about the branch heads, for when they do not stand for the candidate. */
export function ofHeads(c: Comparison): Comparison {
  return c.status === 'changed' || c.status === 'unchanged'
    ? { ...c, reason: `${c.reason} This compares the branch heads, not the merge candidate.` }
    : c;
}

/** Put a comparison's outcome in its cell. A gate's own word on the answer stands. */
export function applyComparison(cell: Cell, c: Comparison) {
  cell.comparison = c;
  if (cell.judged) return;
  cell.status = c.status;
  cell.reason = c.reason;
}

export type Counts = Record<(typeof SETTLED)[number] | 'open', number>;

/** How many answers have each state, those not compared under `open`. */
export function countCells(groups: Pick<Group, 'cells'>[]): Counts {
  const n: Counts = {
    blocked: 0,
    changed: 0,
    unchanged: 0,
    unavailable: 0,
    unsupported: 0,
    open: 0,
  };
  for (const g of groups)
    for (const c of g.cells)
      n[c.status === 'pending' || c.status === 'comparing' ? 'open' : c.status]++;
  return n;
}

// --- comparing two answers ----------------------------------------------------------------

type Answer = Pick<
  SparklesResult,
  'queryType' | 'boolean' | 'vars' | 'rows' | 'triples' | 'quads' | 'meta'
>;

const hasBlank = (t: Term | null): boolean =>
  t?.type === 'bnode' ||
  (t?.type === 'triple' &&
    [t.value.subject, t.value.predicate, t.value.object].some((x) => hasBlank(x)));

/** A term with every blank node label replaced, since labels name nothing across branches. */
function masked(t: Term | null): Term | null {
  if (!t || !hasBlank(t)) return t;
  if (t.type !== 'triple') return { type: 'bnode', value: 'b' };
  const { subject, predicate, object } = t.value;
  return {
    type: 'triple',
    value: {
      subject: masked(subject)!,
      predicate: masked(predicate)!,
      object: masked(object)!,
    },
  };
}

const sameBag = (a: Row[], b: Row[]) => {
  const keys = (rows: Row[]) => rows.map((r) => rowKey(r.map(masked))).sort();
  const [x, y] = [keys(a), keys(b)];
  return x.length === y.length && x.every((k, i) => k === y[i]);
};

const rowsText = (n: number) => `${n.toLocaleString('en-US')} row${n === 1 ? '' : 's'}`;

/** Compare an answer on the target with the answer on the source, as bags of rows. */
export function compareAnswers(before: Answer, after: Answer): Comparison {
  if (typeof before.boolean === 'boolean' && typeof after.boolean === 'boolean')
    return before.boolean === after.boolean
      ? { status: 'unchanged', reason: `Both answers are ${after.boolean}.` }
      : {
          status: 'changed',
          reason: `The answer goes from ${before.boolean} to ${after.boolean}.`,
        };
  const table = !!before.rows && !!after.rows;
  const graph = !!(before.triples || before.quads) && !!(after.triples || after.quads);
  if (!table && !graph)
    return {
      status: 'unsupported',
      reason: 'The two answers have different forms.',
    };
  if (table && (before.vars ?? []).join('\u0000') !== (after.vars ?? []).join('\u0000'))
    return { status: 'changed', reason: 'The answer has different columns.' };
  const [l, r] = table ? [before.rows!, after.rows!] : [graphRows(before), graphRows(after)];
  if (!completeResult(before) || !completeResult(after)) {
    // the total of a cut DESCRIBE or a stopped query counts only what was listed
    const partial = (x: Answer) => x.meta.describeTruncated || x.meta.status === 'stopped';
    if (partial(before) || partial(after))
      return {
        status: 'unavailable',
        reason: 'The server listed only part of the answer, so the difference is unknown.',
      };
    const [a, b] = [before.meta.totalRows, after.meta.totalRows];
    if (a != null && b != null && a !== b)
      return {
        status: 'changed',
        reason: `The answer goes from ${rowsText(a)} to ${rowsText(b)}, too many to list the difference.`,
      };
    return {
      status: 'unavailable',
      reason: `The answer has more than ${rowsText(ROW_DIFF_LIMIT)}, which is the most the board compares.`,
    };
  }
  const d = diffRows(l, r);
  if (!d.added && !d.removed)
    return {
      status: 'unchanged',
      reason: `The same ${rowsText(d.unchanged)}.`,
    };
  const rows = d.rows.filter((_, i) => d.marks[i] !== 'kept');
  const marks = d.marks.filter((m) => m !== 'kept');
  if (rows.some((row) => row.some(hasBlank)) && sameBag(l, r))
    return {
      status: 'unsupported',
      reason:
        'The rows differ only in blank node labels, which do not identify a node across the two states.',
    };
  return {
    status: 'changed',
    reason: `${rowsText(d.added)} added, ${d.removed.toLocaleString('en-US')} removed, ${d.unchanged.toLocaleString('en-US')} unchanged.`,
    changes: {
      vars: table ? (after.vars ?? []) : ['subject', 'predicate', 'object', 'graph'],
      rows,
      marks,
      added: d.added,
      removed: d.removed,
      unchanged: d.unchanged,
    },
  };
}

// --- evidence of a row ----------------------------------------------------------------------

/** The most terms one evidence read names. */
const TERM_LIMIT = 20;

/**
 * The terms whose changed statements bear on a row: its IRIs, or its literals when it has no
 * IRI. A blank node or a triple term cannot be asked for.
 */
export function evidenceTerms(row: Row): string[] {
  const of = (type: 'uri' | 'literal') => [
    ...new Set(row.flatMap((t) => (t?.type === type ? [toSparql(t)] : []))),
  ];
  const iris = of('uri');
  return (iris.length ? iris : of('literal')).slice(0, TERM_LIMIT);
}

export type RowEvidence = { quads: DiffQuad[]; total: number };

// --- freshness --------------------------------------------------------------------------------

/** What the board was read from, to tell later whether it still holds. */
export type Basis = {
  source: { branch: string; seq: number; id?: string };
  target: { branch: string; seq: number; id?: string };
  suites: string | null;
  queries: string | null;
};

const suitesKey = (s: RequiredSuite[]) =>
  JSON.stringify(s.map((x) => [x.suite, x.revision, x.state]).sort());
const queriesKey = (qs: StoredQuery[]) =>
  JSON.stringify(qs.map((q) => [q.owner ?? '', q.name, q.version.digest]).sort());

export function basisOf(
  p: Pick<MergeOutcome, 'source' | 'target'>,
  branches: Pick<Branch, 'name' | 'id'>[] | null,
  suites: RequiredSuite[] | null,
  queries: StoredQuery[] | null,
): Basis {
  const id = (name: string) => branches?.find((b) => b.name === name)?.id;
  return {
    source: {
      branch: p.source.branch,
      seq: p.source.seq,
      id: id(p.source.branch),
    },
    target: {
      branch: p.target.branch,
      seq: p.target.seq,
      id: id(p.target.branch),
    },
    suites: suites && suitesKey(suites),
    queries: queries && queriesKey(queries),
  };
}

/** What changed since the board was read, as sentences. Empty while it still holds. */
export function staleReasons(
  basis: Basis,
  now: {
    branches: Pick<Branch, 'name' | 'id' | 'head'>[];
    suites: RequiredSuite[] | null;
    queries: StoredQuery[] | null;
  },
): string[] {
  const out: string[] = [];
  for (const side of [basis.source, basis.target]) {
    const b = now.branches.find((x) => x.name === side.branch);
    if (!b) out.push(`The branch ${side.branch} is gone.`);
    else if (side.id && b.id !== side.id) out.push(`${side.branch} is now another branch.`);
    else if (b.head !== side.seq)
      out.push(`${side.branch} moved from commit ${side.seq} to ${b.head}.`);
  }
  if (basis.suites != null && now.suites && suitesKey(now.suites) !== basis.suites)
    out.push('The required gate suites changed.');
  if (basis.queries != null && now.queries && queriesKey(now.queries) !== basis.queries)
    out.push('The stored queries changed.');
  return out;
}

// --- vocabulary lock proposals -------------------------------------------------------------------

type Pin = { resource: string; version: string };
type Locked = { pin: Pin; sha256: string };
export type ImportLock = { root: Locked; imports: Locked[] };

/** A lock change that `POST /$/resources/{id}/versions/{version}/lock/propose/{ds}` recorded. */
export type LockProposal = {
  id: string;
  base: ImportLock;
  proposed: ImportLock;
  gates: {
    lockVerified: boolean;
    termsAccepted: boolean;
    redistribution: string;
  };
};

export type LockProposals = {
  proposals: LockProposal[];
  /** Records this client cannot read, such as those of a newer format. */
  unreadable: number;
  /** Proposals the target has too, so they are not part of this release. */
  onTarget: number;
  /** The source records more than were read, so what is listed is not all there is. */
  truncated: boolean;
};

export const PROPOSAL_LIMIT = 50;

export const PROPOSALS_QUERY = `SELECT ?id ?doc WHERE {
  GRAPH ?g { ?id <urn:sparkles:vocabularyLockProposal> ?doc }
  FILTER(STRSTARTS(STR(?g), "urn:sparkles-vocabulary-locks:"))
} ORDER BY ?id LIMIT ${PROPOSAL_LIMIT + 1}`;

/** Which of the proposals `ids` a branch has. */
export function membershipQuery(ids: string[]): string {
  return `SELECT DISTINCT ?id WHERE {
  VALUES ?id { ${ids.map(sparqlIri).join(' ')} }
  GRAPH ?g { ?id <urn:sparkles:vocabularyLockProposal> ?doc }
  FILTER(STRSTARTS(STR(?g), "urn:sparkles-vocabulary-locks:"))
}`;
}

/** The proposals a read of the source lists, to ask the target for. */
export const proposalIds = (source: Rows): string[] => [
  ...new Set(
    source.slice(0, PROPOSAL_LIMIT).flatMap((r) => (r.id?.type === 'uri' ? [r.id.value] : [])),
  ),
];

const isObject = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

function lockedOf(v: unknown): Locked | null {
  if (!isObject(v) || !isObject(v.pin)) return null;
  const { resource, version } = v.pin;
  return typeof resource === 'string' &&
    typeof version === 'string' &&
    typeof v.sha256 === 'string' &&
    /^[0-9a-f]{64}$/.test(v.sha256)
    ? { pin: { resource, version }, sha256: v.sha256 }
    : null;
}

function lockOf(v: unknown): ImportLock | null {
  if (!isObject(v) || v.kind !== 'import-lock' || v.format !== 1 || !Array.isArray(v.imports))
    return null;
  const root = lockedOf(v.root);
  const imports = v.imports.map(lockedOf);
  return root && imports.every((x) => x !== null) ? { root, imports } : null;
}

/** A recorded proposal, or null when it is not one this client can read. */
export function parseProposal(id: string, doc: string): LockProposal | null {
  let v: unknown;
  try {
    v = JSON.parse(doc);
  } catch {
    return null;
  }
  if (!isObject(v) || v.kind !== 'vocabulary-lock-proposal' || v.format !== 1) return null;
  const base = lockOf(v.base);
  const proposed = lockOf(v.proposed);
  const g = v.gates;
  if (
    !base ||
    !proposed ||
    !isObject(g) ||
    typeof g.lockVerified !== 'boolean' ||
    typeof g.termsAccepted !== 'boolean' ||
    typeof g.redistribution !== 'string'
  )
    return null;
  return {
    id,
    base,
    proposed,
    gates: {
      lockVerified: g.lockVerified,
      termsAccepted: g.termsAccepted,
      redistribution: g.redistribution,
    },
  };
}

type Rows = Record<string, Term | undefined>[];

/** The proposals on the source that the target lacks. `target` answers `membershipQuery`. */
export function readProposals(source: Rows, target: Rows): LockProposals {
  const known = new Set(target.flatMap((r) => (r.id?.type === 'uri' ? [r.id.value] : [])));
  const out: LockProposals = {
    proposals: [],
    unreadable: 0,
    onTarget: 0,
    truncated: source.length > PROPOSAL_LIMIT,
  };
  for (const r of source.slice(0, PROPOSAL_LIMIT)) {
    if (r.id?.type !== 'uri' || r.doc?.type !== 'literal') {
      out.unreadable++;
      continue;
    }
    if (known.has(r.id.value)) {
      out.onTarget++;
      continue;
    }
    const p = parseProposal(r.id.value, r.doc.value);
    if (p) out.proposals.push(p);
    else out.unreadable++;
  }
  return out;
}

export type PinChange = {
  resource: string;
  root: boolean;
  before?: { version: string; sha256: string };
  after?: { version: string; sha256: string };
  change: 'added' | 'removed' | 'version' | 'content' | 'same';
};

/** The two locks side by side, the vocabulary itself first and then its imports by name. */
export function comparePins(base: ImportLock, proposed: ImportLock): PinChange[] {
  const side = (l: ImportLock) =>
    new Map(
      [l.root, ...l.imports].map((x) => [
        x.pin.resource,
        { version: x.pin.version, sha256: x.sha256 },
      ]),
    );
  const [a, b] = [side(base), side(proposed)];
  const roots = new Set([base.root.pin.resource, proposed.root.pin.resource]);
  return [...new Set([...a.keys(), ...b.keys()])]
    .map((resource): PinChange => {
      const before = a.get(resource);
      const after = b.get(resource);
      return {
        resource,
        root: roots.has(resource),
        before,
        after,
        change: !before
          ? 'added'
          : !after
            ? 'removed'
            : before.version !== after.version
              ? 'version'
              : before.sha256 !== after.sha256
                ? 'content'
                : 'same',
      };
    })
    .sort((x, y) => Number(y.root) - Number(x.root) || x.resource.localeCompare(y.resource));
}

/** The address of the board for `source` into `target`, under the dataset's page. */
export function releasesHref(datasetPath: string, source: string, target: string): string {
  return `${datasetPath}/releases?${new URLSearchParams({ source, target })}`;
}
