// What the profile strip under a plan shows: whether the plan's numbers were measured, cut
// short or only estimated, and one operator's estimates beside its measurements. A number
// the server did not send is said to be missing, never shown as zero.

import { planFormatProblem, type CursorPlan, type PlanNode } from './api';
import { fmtBytes, fmtInt, fmtMs } from './format';
import { ratioText, type Op } from './plan-pattern';

/**
 * - `measured`: the plan ran to its end.
 * - `partial`: a failure or a stop cut some numbers short, or no row counts were sent.
 * - `estimate`: the plan did not run.
 * - `unavailable`: there is no plan this client can read, or it ran and reported nothing.
 */
export type ProfileState = 'measured' | 'partial' | 'estimate' | 'unavailable';

export type ProfileStatus = {
  state: ProfileState;
  /** the editor's text is no longer the text the plan is of */
  stale: boolean;
  label: string;
  detail: string;
};

/** Counts that a failure cut short. PlanView marks the same nodes. */
export const partialNode = (n: PlanNode, executed: boolean): boolean =>
  executed && n.complete === false && n.actualRows >= 0 && !n.skipped;

const STATES: Record<ProfileState, [string, string]> = {
  measured: ['Measured', 'The rows and times are from the run.'],
  partial: ['Partial', 'The query stopped early, so some numbers are incomplete.'],
  estimate: ['Estimate only', 'The query did not run, so nothing was measured.'],
  unavailable: ['Unavailable', 'The server sent no measurements for this plan.'],
};

const RUNNING = ['Running', 'The query is running, so its numbers still change.'] as const;
const NO_ROWS = 'The server sent times or memory for this plan, but no row counts.';

const count = (v: unknown): number | null =>
  typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : null;

/** What a run reported for one operator: null where it sent nothing. */
export type Reported = {
  rows: number | null;
  timeMs: number | null;
  peakBytes: number | null;
  spilledBytes: number | null;
};

/**
 * The measurements of one operator, which the state of the profile, the strip and the tree
 * all read. A time of zero without a row count is the plan's default and no measurement.
 */
export function reportedOf(n: PlanNode, executed: boolean): Reported {
  if (!executed || n.skipped)
    return { rows: null, timeMs: null, peakBytes: null, spilledBytes: null };
  const rows = count(n.actualRows);
  const time = count(n.timeMs);
  return {
    rows,
    timeMs: rows == null && !time ? null : time,
    // operators report memory only through their counters, and few of them do
    peakBytes: count(n.counters?.peakBytes),
    spilledBytes: count(n.counters?.spilledBytes) || null,
  };
}

const anything = (r: Reported) => Object.values(r).some((v) => v != null);

/** The state of a plan's numbers. `ops` is the plan flattened, empty when it is unreadable. */
export function profileStatus(
  plan: PlanNode | CursorPlan | null | undefined,
  ops: Op[],
  o: { executed: boolean; stale?: boolean; running?: boolean },
): ProfileStatus {
  const problem = plan ? planFormatProblem(plan) : 'The server did not return a plan.';
  const reported = ops.map((x) => ({ node: x.node, r: reportedOf(x.node, o.executed) }));
  if (o.running && !problem && ops.length)
    return { state: 'partial', stale: !!o.stale, label: RUNNING[0], detail: RUNNING[1] };
  let state: ProfileState;
  let why = problem;
  if (problem || !ops.length) state = 'unavailable';
  else if (!o.executed) state = 'estimate';
  else if (!reported.some((x) => anything(x.r))) state = 'unavailable';
  else if (!reported.some((x) => x.r.rows != null)) {
    state = 'partial';
    why = NO_ROWS;
  } else
    state = reported.some((x) => x.node.complete === false && anything(x.r))
      ? 'partial'
      : 'measured';
  const [label, detail] = STATES[state];
  return { state, stale: !!o.stale, label, detail: why ?? detail };
}

/** One measure of an operator. A null side was not sent, and a reason shows in its place. */
export type Measure = {
  name: string;
  estimated: string | null;
  measured: string | null;
  /** why there is no estimate */
  unestimated: string;
  /** why there is no measurement */
  missing: string;
  /** a misestimate, such as `×30` */
  ratio?: string | null;
  /** the count was cut short */
  partial?: boolean;
};

/** An operator's estimates and measurements side by side. */
export function measuresOf(op: Op, executed: boolean): Measure[] {
  const n = op.node;
  const { rows, timeMs, peakBytes, spilledBytes } = reportedOf(n, executed);
  const missing = !executed ? 'did not run' : n.skipped ? 'skipped' : 'not reported';
  const est = count(n.estimatedRows);
  const memory = [
    peakBytes != null ? fmtBytes(peakBytes) : null,
    spilledBytes != null ? `${fmtBytes(spilledBytes)} spilled` : null,
  ].filter((x) => x != null);
  const partial = partialNode(n, executed);
  // the planner estimates rows alone
  const only = { estimated: null, unestimated: 'not estimated', missing };
  return [
    {
      name: 'Rows',
      estimated: est == null ? null : `${n.estimateGuessed ? '~' : ''}${fmtInt(est)}`,
      measured: rows == null ? null : fmtInt(rows),
      unestimated: 'hidden',
      missing,
      ratio: ratioText(n, executed),
      partial: partial && rows != null,
    },
    { ...only, name: 'Own time', measured: timeMs == null ? null : fmtMs(op.self) },
    { ...only, name: 'Total time', measured: timeMs == null ? null : fmtMs(timeMs) },
    { ...only, name: 'Memory', measured: memory.length ? memory.join(', ') : null },
  ];
}

/** The measures with no operator chosen, which keep the strip's size. */
export const NO_MEASURES: Measure[] = ['Rows', 'Own time', 'Total time', 'Memory'].map((name) => ({
  name,
  estimated: null,
  unestimated: '—',
  measured: null,
  missing: '—',
}));

/** An operator and its numbers in one sentence, for a screen reader. */
export function spokenProfile(op: Op, executed: boolean, marked: number | null): string {
  const n = op.node;
  const parts = [`${n.operator} ${op.id}`];
  for (const m of measuresOf(op, executed)) {
    const name = m.name.toLowerCase();
    if (m.estimated != null) parts.push(`estimated ${m.estimated} ${name}`);
    if (m.measured != null)
      parts.push(
        `measured ${m.measured}${m.name === 'Rows' ? ' rows' : ` ${name}`}${m.partial ? ', partial' : ''}`,
      );
  }
  if (executed && !n.skipped && n.actualRows < 0) parts.push('rows not reported');
  if (n.skipped) parts.push('skipped');
  if (marked != null)
    parts.push(
      marked === 0
        ? 'no pattern of the query matches it'
        : `${marked} ${marked === 1 ? 'part' : 'parts'} of the query highlighted`,
    );
  return parts.join(', ');
}

/** The rows of a tree the keyboard can move through. */
export type TreeRow = { id: string; depth: number; hasKids: boolean };

export type TreeMove = { focus: string } | { toggle: string } | null;

/**
 * What a key does in the plan tree, from the visible rows: Up, Down, Home and End move,
 * Right opens a closed node or enters it, and Left closes an open node or goes to its
 * parent. Null leaves the key to the page.
 */
export function treeMove(
  key: string,
  rows: TreeRow[],
  at: string | null,
  collapsed: Set<string>,
): TreeMove {
  const i = rows.findIndex((r) => r.id === at);
  if (i < 0) return null;
  const row = rows[i];
  const to = (j: number): TreeMove => (rows[j] ? { focus: rows[j].id } : null);
  switch (key) {
    case 'ArrowDown':
      return to(Math.min(i + 1, rows.length - 1));
    case 'ArrowUp':
      return to(Math.max(i - 1, 0));
    case 'Home':
      return to(0);
    case 'End':
      return to(rows.length - 1);
    case 'ArrowRight':
      if (!row.hasKids) return null;
      return collapsed.has(row.id) ? { toggle: row.id } : to(i + 1);
    case 'ArrowLeft':
      if (row.hasKids && !collapsed.has(row.id)) return { toggle: row.id };
      return to(rows.findLastIndex((r, j) => j < i && r.depth < row.depth));
    default:
      return null;
  }
}
