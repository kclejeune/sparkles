// The Quality card of the dataset page (docs/specs/U07-data-quality-and-schema-diagram.md
// §2.1): the validation record as step series with gaps, its jumps, and the words that
// describe a commit's results.
import type {
  IntroducedResult,
  Task,
  ValidationGroup,
  ValidationResults,
  ValidationTimeline,
  ValidationTimelineEntry,
} from './api';
import { commitKindLabel } from './commits';
import { fmtInt } from './format';
import { componentKind, type Severity } from './validation-overlay';

export const SEVERITIES: Severity[] = ['violation', 'warning', 'info'];

/** What the axis measures: commit numbers, or the commits' times. */
export type Axis = 'commit' | 'time';

export type QualityPoint = {
  entry: ValidationTimelineEntry;
  commit: number;
  /** Milliseconds since the epoch, when the commit's time is still known. */
  time: number | null;
  /** The results after the commit, or null for a commit that was not validated. */
  counts: Record<Severity, number> | null;
  total: number;
  /** The line does not reach back to the point before. */
  broken: boolean;
  jump: boolean;
};

/** Introduced results that make a commit a jump: more than this many, or 10% of the total. */
const JUMP = 10;

export function isJump(e: ValidationTimelineEntry): boolean {
  // the results of another configuration are not the work of the commit
  if (e.reconfigured) return false;
  const n = e.introducedCount ?? 0;
  const s = e.bySeverity;
  if (!n || !s) return false;
  return n > JUMP || n > (s.violation + s.warning + s.info) / 10;
}

export function qualityPoints(entries: ValidationTimelineEntry[]): QualityPoint[] {
  let broken = false;
  return entries.map((e, i) => {
    const counts = e.gap || !e.bySeverity ? null : e.bySeverity;
    const ms = e.time ? Date.parse(e.time) : NaN;
    const p: QualityPoint = {
      entry: e,
      commit: e.commit,
      time: Number.isNaN(ms) ? null : ms,
      counts,
      total: counts ? counts.violation + counts.warning + counts.info : 0,
      broken: i > 0 && (broken || !!e.missedBefore),
      jump: isJump(e),
    };
    broken = !counts;
    return p;
  });
}

/** The severities to draw. A ShEx guard's failures are one series. */
export function drawnSeverities(ps: QualityPoint[], language: 'shacl' | 'shex'): Severity[] {
  if (language === 'shex') return ['violation'];
  return SEVERITIES.filter((s) => s === 'violation' || ps.some((p) => p.counts && p.counts[s] > 0));
}

/**
 * What a poll compares to find that the record or the head moved. The counts do not tell:
 * two configurations of one commit can find as many results.
 */
export const timelineStamp = (t: Pick<ValidationTimeline, 'head' | 'current' | 'revision'>) =>
  JSON.stringify([t.head, t.current, t.revision]);

/** A time axis needs the time of every commit. */
export const hasTimes = (ps: QualityPoint[]) => ps.every((p) => p.time !== null);

export type Scale = (p: Pick<QualityPoint, 'commit' | 'time'>) => number;

/** Positions from 0 to `width`. `end` extends the axis to the head. */
export function xScale(
  ps: QualityPoint[],
  axis: Axis,
  width: number,
  end?: { commit: number; time: number | null },
): Scale {
  const of = (p: Pick<QualityPoint, 'commit' | 'time'>) =>
    axis === 'time' ? (p.time ?? 0) : p.commit;
  if (!ps.length) return () => 0;
  const lo = of(ps[0]);
  const hi = Math.max(of(ps[ps.length - 1]), end ? of(end) : lo);
  return (p) => (hi === lo ? 0 : (Math.min(Math.max(of(p), lo), hi) - lo) / (hi - lo)) * width;
}

const r1 = (n: number) => Math.round(n * 10) / 10;

/**
 * One series as SVG path data: a step at each commit, a break at each gap. The last
 * known count runs to `width` when `open`, since no later commit changed it.
 */
export function stepPath(
  ps: QualityPoint[],
  severity: Severity,
  x: Scale,
  height: number,
  max: number,
  width: number,
  open: boolean,
): string {
  const y = (n: number) => r1(max > 0 ? height - (n / max) * height : height);
  let d = '';
  let drawing = false;
  ps.forEach((p, i) => {
    const at = r1(x(p));
    if (!p.counts) {
      // the count holds up to the commit that was not validated
      if (drawing) d += `H${at}`;
      drawing = false;
      return;
    }
    const v = y(p.counts[severity]);
    d += drawing && !p.broken ? `H${at}V${v}` : `M${at} ${v}`;
    // a point between two gaps still shows
    if (!drawing || p.broken) d += 'h0.1';
    drawing = true;
    if (i === ps.length - 1 && open) d += `H${r1(width)}`;
  });
  return d;
}

/** The stretches without results, as positions: from a gap to the next validated commit. */
export function gapSpans(
  ps: QualityPoint[],
  x: Scale,
  width: number,
  current: boolean,
): { from: number; to: number }[] {
  const out: { from: number; to: number }[] = [];
  let from: number | null = null;
  ps.forEach((p, i) => {
    if (p.entry.missedBefore && i > 0 && from === null && p.counts) {
      out.push({ from: x(ps[i - 1]), to: x(p) });
    } else if (!p.counts) {
      from ??= x(p);
    } else if (from !== null) {
      out.push({ from, to: x(p) });
      from = null;
    }
  });
  if (from !== null) out.push({ from, to: width });
  else if (!current && ps.length) out.push({ from: x(ps[ps.length - 1]), to: width });
  return out.filter((s) => s.to >= s.from);
}

const plural = (n: number, one: string, many = `${one}s`) => `${fmtInt(n)} ${n === 1 ? one : many}`;

const NAMES: Record<Severity, [string, string]> = {
  violation: ['violation', 'violations'],
  warning: ['warning', 'warnings'],
  info: ['info', 'infos'],
};

export const severityName = (s: Severity, language: 'shacl' | 'shex') =>
  language === 'shex' ? 'nonconformant' : NAMES[s][1];

/** The results of a state in words, such as `32 violations, 210 warnings`. */
export function countsOf(c: Record<Severity, number>, language: 'shacl' | 'shex'): string {
  if (language === 'shex')
    return c.violation
      ? `${plural(c.violation, 'nonconformant association')}`
      : 'no nonconformant associations';
  const parts = SEVERITIES.filter((s) => c[s]).map((s) => plural(c[s], ...NAMES[s]));
  return parts.length ? parts.join(', ') : 'no results';
}

/** Whether a state is known to have no results. A truncated state can lack its groups. */
export const noResults = (r: Pick<ValidationResults, 'truncated' | 'groups' | 'bySeverity'>) =>
  !r.truncated && !r.groups.length && SEVERITIES.every((s) => !r.bySeverity[s]);

/** Which commits before the record were validated. A backfill can pass over commits. */
export const pastText = (first: number, recorded: number) =>
  first < recorded
    ? `Commits before ${recorded} were validated by a backfill from commit ${first}, which may have left some out.`
    : `Commits before ${recorded} are not validated.`;

/** Where results were introduced: one commit, or one of the commits after `after`. */
export const introducedText = (commit: number, after?: number | null) =>
  after == null ? `in commit ${commit}` : `after commit ${after}, by commit ${commit}`;

/** What a commit did to the results, such as `27 introduced, 3 resolved`. */
export function changeText(e: ValidationTimelineEntry): string {
  if (e.start) return 'the record begins';
  const parts: string[] = [];
  if (e.introducedCount) parts.push(`${fmtInt(e.introducedCount)} introduced`);
  if (e.resolvedCount) parts.push(`${fmtInt(e.resolvedCount)} resolved`);
  if (!parts.length && e.introducedCount == null) return '';
  return parts.length ? parts.join(', ') : 'no change';
}

/** `upload by etl`, from what the store still knows about a commit. */
export const byline = (c: { kind?: string; author?: string }) =>
  [c.kind ? commitKindLabel(c.kind) : '', c.author ? `by ${c.author}` : '']
    .filter(Boolean)
    .join(' ');

/** A point in words, for the tooltip, the table and assistive technology. */
export function describePoint(p: QualityPoint, language: 'shacl' | 'shex'): string {
  const e = p.entry;
  const parts = [`Commit ${e.commit}`];
  const by = byline(e);
  if (by) parts.push(by);
  if (!p.counts) {
    parts.push(e.gap === 'bypassed' ? 'not validated' : 'results not recorded');
  } else {
    parts.push(countsOf(p.counts, language));
    const change = changeText(e);
    if (change) parts.push(change);
    const base = e.after ?? e.base;
    if (base != null && base < e.commit - 1 && !e.start) parts.push(`compared with commit ${base}`);
    if (e.reconfigured) parts.push('the validation configuration changed');
    if (e.backfilled) parts.push('validated by a backfill');
  }
  if (e.message) parts.push(e.message);
  return parts.join(' · ');
}

/** The chart in one sentence. */
export function summary(ps: QualityPoint[], language: 'shacl' | 'shex'): string {
  const known = ps.filter((p) => p.counts);
  if (!known.length) return 'No validated commits in this range.';
  const [a, b] = [known[0], known[known.length - 1]];
  const what = language === 'shex' ? 'Nonconformant associations' : 'Violations';
  const [x, y] = [a.counts!.violation, b.counts!.violation];
  const span = `between commits ${a.commit} and ${b.commit}`;
  let s =
    a === b
      ? `${what}: ${fmtInt(x)} at commit ${a.commit}`
      : x === y
        ? `${what} ended where they began, at ${fmtInt(x)}, ${span}`
        : `${what} ${y > x ? 'rose' : 'fell'} from ${fmtInt(x)} to ${fmtInt(y)} ${span}`;
  const top = largestJump(ps);
  if (top) s += `, the largest jump at commit ${top.commit}`;
  return s + '.';
}

function largestJump(ps: QualityPoint[]): QualityPoint | null {
  let top: QualityPoint | null = null;
  for (const p of ps)
    if (p.jump && (!top || p.entry.introducedCount! > top.entry.introducedCount!)) top = p;
  return top;
}

/** The jumps to list, the latest first. */
export const jumps = (ps: QualityPoint[]) => ps.filter((p) => p.jump).reverse();

/** The point nearest to a position. */
export function nearest(ps: QualityPoint[], x: Scale, at: number): number {
  let best = 0;
  for (let i = 1; i < ps.length; i++)
    if (Math.abs(x(ps[i]) - at) <= Math.abs(x(ps[best]) - at)) best = i;
  return best;
}

/** A group's constraint: `minCount` of SHACL, or the kind of a ShEx failure. */
export const groupConstraint = (g: ValidationGroup, language: 'shacl' | 'shex') =>
  language === 'shacl' ? componentKind(g.component) : g.component;

/** The groups a commit introduced results in, the largest first. */
export function introducedGroups(
  t: Pick<ValidationTimeline, 'groups'>,
  e: ValidationTimelineEntry,
): { group: ValidationGroup; count: number }[] {
  return (e.introducedByGroup ?? [])
    .map((x) => ({ group: t.groups[x.group], count: x.count }))
    .filter((x) => x.group)
    .sort((a, b) => b.count - a.count);
}

export type Found = { text: string; commit: number | null; count: number };

/** What a search for introducing commits found, with the results of each commit together. */
export function foundCommits(results: IntroducedResult[]): Found[] {
  const by = new Map<string, Found>();
  for (const r of results) {
    const text =
      r.commit == null
        ? 'not found in the readable commits'
        : r.exact
          ? introducedText(r.commit)
          : r.after != null
            ? introducedText(r.commit, r.after)
            : `in commit ${r.commit} or before`;
    const f = by.get(text);
    if (f) f.count++;
    else by.set(text, { text, commit: r.exact ? r.commit : null, count: 1 });
  }
  return [...by.values()].sort((a, b) => (b.commit ?? -1) - (a.commit ?? -1));
}

/** Whether a response is the task that a request became. */
export const isTask = (x: object): x is Task => 'id' in x && 'state' in x;
