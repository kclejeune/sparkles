import { describe, expect, it } from 'vitest';
import type { ValidationTimelineEntry } from './api';
import {
  countsOf,
  describePoint,
  drawnSeverities,
  foundCommits,
  gapSpans,
  hasTimes,
  introducedGroups,
  jumps,
  introducedText,
  nearest,
  noResults,
  pastText,
  qualityPoints,
  stepPath,
  summary,
  timelineStamp,
  xScale,
} from './quality';

const entry = (
  commit: number,
  violation: number,
  introducedCount: number | null = 0,
  more: Partial<ValidationTimelineEntry> = {},
): ValidationTimelineEntry => ({
  commit,
  bySeverity: { violation, warning: 0, info: 0 },
  introducedCount,
  resolvedCount: 0,
  ...more,
});
const gap = (commit: number): ValidationTimelineEntry => ({ commit, gap: 'bypassed' });

describe('series', () => {
  it('steps at each commit and runs to the head', () => {
    const ps = qualityPoints([entry(1, 0), entry(2, 3, 3), entry(3, 2)]);
    const x = xScale(ps, 'commit', 100, { commit: 5, time: null });
    expect(ps.map(x)).toEqual([0, 25, 50]);
    expect(stepPath(ps, 'violation', x, 30, 3, 100, true)).toBe('M0 30h0.1H25V0H50V10H100');
  });

  it('breaks at commits without results', () => {
    const ps = qualityPoints([entry(1, 1), gap(2), gap(3), entry(4, 1), entry(5, 0)]);
    const x = xScale(ps, 'commit', 40);
    expect(stepPath(ps, 'violation', x, 10, 1, 40, true)).toBe('M0 0h0.1H10M30 0h0.1H40V10H40');
    expect(gapSpans(ps, x, 40, true)).toEqual([{ from: 10, to: 30 }]);
  });

  it('breaks where commits are missing, and after a head without results', () => {
    const ps = qualityPoints([entry(1, 1), entry(5, 1, 0, { missedBefore: true }), gap(9)]);
    const x = xScale(ps, 'commit', 80);
    expect(ps.map((p) => p.broken)).toEqual([false, true, false]);
    expect(gapSpans(ps, x, 80, false)).toEqual([
      { from: 0, to: 40 },
      { from: 80, to: 80 },
    ]);
  });

  it('places one commit, no results and no commits', () => {
    const ps = qualityPoints([entry(7, 0)]);
    const x = xScale(ps, 'commit', 50, { commit: 7, time: null });
    expect(stepPath(ps, 'violation', x, 10, 0, 50, true)).toBe('M0 10h0.1H50');
    expect(xScale([], 'commit', 50)({ commit: 1, time: null })).toBe(0);
  });

  it('uses times only when every commit has one', () => {
    const at = (s: number) => ({ time: new Date(s * 1000).toISOString() });
    const ps = qualityPoints([
      entry(1, 0, 0, at(0)),
      entry(2, 0, 0, at(10)),
      entry(3, 0, 0, at(40)),
    ]);
    expect(hasTimes(ps)).toBe(true);
    expect(ps.map(xScale(ps, 'time', 40))).toEqual([0, 10, 40]);
    expect(hasTimes(qualityPoints([entry(1, 0, 0, at(0)), entry(2, 0)]))).toBe(false);
  });

  it('draws violations always, other severities when they occur, one series for ShEx', () => {
    const ps = qualityPoints([
      entry(1, 0, 0, { bySeverity: { violation: 0, warning: 2, info: 0 } }),
    ]);
    expect(drawnSeverities(ps, 'shacl')).toEqual(['violation', 'warning']);
    expect(drawnSeverities(ps, 'shex')).toEqual(['violation']);
  });

  it('finds the nearest commit, the later of two at the same distance', () => {
    const ps = qualityPoints([entry(1, 0), entry(2, 0), entry(3, 0)]);
    const x = xScale(ps, 'commit', 100);
    expect([0, 20, 30, 75, 999].map((v) => nearest(ps, x, v))).toEqual([0, 0, 1, 2, 2]);
  });
});

describe('jumps', () => {
  it('marks more than 10 introduced results, or more than 10% of the total', () => {
    const ps = qualityPoints([
      entry(1, 500, null, { start: true }),
      entry(2, 510, 10),
      entry(3, 521, 11),
      entry(4, 20, 2),
      entry(5, 19, 2),
      gap(6),
    ]);
    expect(jumps(ps).map((p) => p.commit)).toEqual([5, 3]);
  });

  it('does not mark a new configuration, which can share its commit', () => {
    const ps = qualityPoints([
      entry(1, 0, null, { start: true }),
      entry(2, 20, 20),
      entry(2, 60, 40, { base: 2, reconfigured: true }),
    ]);
    expect(jumps(ps).map((p) => p.entry.introducedCount)).toEqual([20]);
    expect(describePoint(ps[2], 'shacl')).toBe(
      'Commit 2 · 60 violations · 40 introduced · the validation configuration changed',
    );
    const x = xScale(ps, 'commit', 10);
    expect(stepPath(ps, 'violation', x, 60, 60, 10, true)).toBe('M0 60h0.1H10V40H10V0H10');
  });

  it('orders the groups a commit introduced results in', () => {
    const groups = [
      { shape: 'a', component: 'x' },
      { shape: 'b', component: 'x' },
    ];
    const e = entry(2, 5, 5, {
      introducedByGroup: [
        { group: 0, count: 1 },
        { group: 1, count: 4 },
      ],
    });
    expect(introducedGroups({ groups }, e).map((g) => g.group.shape)).toEqual(['b', 'a']);
  });
});

describe('words', () => {
  it('summarizes the violations and the largest jump', () => {
    const ps = qualityPoints([entry(120, 3, null), entry(241, 30, 27), entry(318, 32, 4)]);
    expect(summary(ps, 'shacl')).toBe(
      'Violations rose from 3 to 32 between commits 120 and 318, the largest jump at commit 241.',
    );
    expect(summary(qualityPoints([entry(4, 0)]), 'shacl')).toBe('Violations: 0 at commit 4.');
    expect(summary(qualityPoints([gap(1)]), 'shacl')).toBe('No validated commits in this range.');
  });

  it('describes commits', () => {
    const [a, b, c] = qualityPoints([
      entry(1, 1, 1, { kind: 'update', author: 'ana', message: 'import' }),
      gap(2),
      entry(4, 2, 1, { base: 1, backfilled: true }),
    ]);
    expect(describePoint(a, 'shacl')).toMatch(
      /^Commit 1 · .+ by ana · 1 violation · 1 introduced · import$/,
    );
    expect(describePoint(b, 'shacl')).toBe('Commit 2 · not validated');
    expect(describePoint(c, 'shacl')).toBe(
      'Commit 4 · 2 violations · 1 introduced · compared with commit 1 · validated by a backfill',
    );
    expect(countsOf({ violation: 1, warning: 0, info: 0 }, 'shex')).toBe(
      '1 nonconformant association',
    );
  });

  it('says no results only of a state known to have none', () => {
    const none = { violation: 0, warning: 0, info: 0 };
    expect(noResults({ truncated: false, groups: [], bySeverity: none })).toBe(true);
    const many = { ...none, violation: 300_000 };
    expect(noResults({ truncated: true, groups: [], bySeverity: many })).toBe(false);
    expect(noResults({ truncated: true, groups: [], bySeverity: none })).toBe(false);
  });

  it('keeps the commits apart that a record did not observe', () => {
    expect(introducedText(7)).toBe('in commit 7');
    expect(introducedText(7, 4)).toBe('after commit 4, by commit 7');
    // commit 0 is a commit too
    expect(introducedText(7, 0)).toBe('after commit 0, by commit 7');
    const [p] = qualityPoints([entry(7, 3, 3, { after: 4 })]);
    expect(describePoint(p, 'shacl')).toBe(
      'Commit 7 · 3 violations · 3 introduced · compared with commit 4',
    );
  });

  it('does not claim that a backfill validated every commit', () => {
    expect(pastText(3, 10)).toBe(
      'Commits before 10 were validated by a backfill from commit 3, which may have left some out.',
    );
    expect(pastText(10, 10)).toBe('Commits before 10 are not validated.');
  });

  it('groups what a search found', () => {
    const r = (commit: number | null, exact: boolean, after?: number) => ({
      key: 'k',
      commit,
      exact,
      after,
      source: null,
    });
    expect(
      foundCommits([
        r(4, true),
        r(9, true),
        r(4, true),
        r(7, false, 5),
        r(1, false),
        r(null, false),
      ]),
    ).toEqual([
      { text: 'in commit 9', commit: 9, count: 1 },
      { text: 'in commit 4', commit: 4, count: 2 },
      { text: 'after commit 5, by commit 7', commit: null, count: 1 },
      { text: 'in commit 1 or before', commit: null, count: 1 },
      { text: 'not found in the readable commits', commit: null, count: 1 },
    ]);
  });
});

describe('polling', () => {
  it('sees every change of the record, also at one commit with equal counts', () => {
    const at = (revision: string, more = {}) => ({ head: 7, current: true, revision, ...more });
    const seen = [at('a-1'), at('a-2'), at('a-3')].map(timelineStamp);
    expect(new Set(seen).size).toBe(3);
    expect(timelineStamp(at('a-1'))).toBe(seen[0]);
    // a commit the record has no line for
    expect(timelineStamp(at('a-1', { head: 8, current: false }))).not.toBe(seen[0]);
  });
});
