// The profile strip's states and numbers, the tree's keys, and the strip and the tree as
// the server renders them.

import { describe, expect, it } from 'vitest';
import { render } from 'svelte/server';
import type { PlanNode } from './api';
import PlanProfile from './components/PlanProfile.svelte';
import PlanView from './components/PlanView.svelte';
import { flatten } from './plan-pattern';
import {
  measuresOf,
  NO_MEASURES,
  profileStatus,
  spokenProfile,
  treeMove,
} from './plan-pattern-profile';
import type { PlanTrace } from './plan-pattern-trace.svelte';

function node(extra: Partial<PlanNode> = {}, children: PlanNode[] = []): PlanNode {
  return {
    operator: 'IndexScan',
    description: '',
    columns: [],
    sortedOn: [],
    estimatedRows: 400,
    estimatedCost: 400,
    actualRows: 12000,
    timeMs: 5,
    cached: false,
    children,
    ...extra,
  };
}
const status = (plan: PlanNode, executed = true, stale = false) =>
  profileStatus(plan, flatten(plan), { executed, stale });
const measure = (plan: PlanNode, name: string, executed = true) =>
  measuresOf(flatten(plan)[0], executed).find((m) => m.name === name)!;

describe('the state of a profile', () => {
  it('tells measured, partial, estimated and unavailable apart', () => {
    expect(status(node()).state).toBe('measured');
    expect(status(node({}, [node({ complete: false })])).state).toBe('partial');
    expect(status(node({ actualRows: -1 }), false).state).toBe('estimate');
    expect(status(node({ actualRows: -1, timeMs: 0 })).state).toBe('unavailable');
    expect(profileStatus(null, [], { executed: true }).state).toBe('unavailable');
  });
  it('agrees with the measures: unavailable only when none of them shows', () => {
    const none = node({ actualRows: -1, timeMs: 0 });
    for (const m of measuresOf(flatten(none)[0], true)) expect(m.measured).toBeNull();
    const timed = node({ actualRows: -1, timeMs: 5 });
    expect(status(timed)).toMatchObject({ state: 'partial' });
    expect(status(timed).detail).toContain('no row counts');
    expect(measure(timed, 'Total time').measured).toBe('5.0 ms');
    const peak = node({ actualRows: -1, timeMs: 0, counters: { peakBytes: 2048 } });
    expect(status(peak).state).toBe('partial');
    expect(measure(peak, 'Memory').measured).toBe('2.0 KiB');
    // a run that took no measurable time still has its rows
    expect(measure(node({ timeMs: 0 }), 'Total time').measured).not.toBeNull();
    // an incomplete time counts as partial beside complete rows
    const cut = node({}, [node({ actualRows: -1, complete: false })]);
    expect(status(cut).state).toBe('partial');
  });
  it('names the format of a plan it cannot read', () => {
    const s = profileStatus(node({ planFormat: 9 }), [], { executed: true });
    expect(s.state).toBe('unavailable');
    expect(s.detail).toContain('format 9');
  });
  it('is stale beside its state, not instead of it', () => {
    expect(status(node(), true, true)).toMatchObject({ state: 'measured', stale: true });
    expect(status(node({ actualRows: -1 }), false, true)).toMatchObject({
      state: 'estimate',
      stale: true,
    });
  });
});

describe('an operator’s numbers side by side', () => {
  it('shows estimated and measured rows with the misestimate', () => {
    expect(measure(node(), 'Rows')).toMatchObject({
      estimated: '400',
      measured: '12,000',
      ratio: '×30',
      partial: false,
    });
  });
  it('takes the children’s time off the operator’s own', () => {
    const plan = node({ timeMs: 9 }, [node({ timeMs: 4 })]);
    expect(measure(plan, 'Own time').measured).toBe('5.0 ms');
    expect(measure(plan, 'Total time').measured).toBe('9.0 ms');
  });
  it('reports memory from the counters, and says when there is none', () => {
    expect(measure(node(), 'Memory')).toMatchObject({ measured: null, missing: 'not reported' });
    const n = node({ counters: { peakBytes: 2048, spilledBytes: 1048576 } });
    expect(measure(n, 'Memory').measured).toBe('2.0 KiB, 1.0 MiB spilled');
    expect(measure(node({ counters: { peakBytes: 'x' } }), 'Memory').measured).toBeNull();
  });
  it('never shows a missing number as zero', () => {
    const plan = node({ estimatedRows: -1, actualRows: -1, timeMs: undefined as never });
    expect(measure(plan, 'Rows')).toMatchObject({
      estimated: null,
      unestimated: 'hidden',
      measured: null,
      missing: 'not reported',
    });
    expect(measure(plan, 'Own time').measured).toBeNull();
    for (const m of measuresOf(flatten(node({ skipped: 'empty side' }))[0], true)) {
      expect(m.measured).toBeNull();
      expect(m.missing).toBe('skipped');
    }
    for (const m of measuresOf(flatten(node())[0], false)) {
      expect(m.measured).toBeNull();
      expect(m.missing).toBe('did not run');
    }
  });
  it('marks a partial count and gives it no ratio', () => {
    expect(measure(node({ complete: false }), 'Rows')).toMatchObject({
      measured: '12,000',
      partial: true,
      ratio: null,
    });
  });
  it('speaks the numbers and what is highlighted', () => {
    const said = spokenProfile(flatten(node())[0], true, 2);
    expect(said).toContain('IndexScan 0, estimated 400 rows, measured 12,000 rows');
    expect(said).toContain('2 parts of the query highlighted');
    expect(spokenProfile(flatten(node())[0], true, 0)).toContain('no pattern of the query');
    expect(spokenProfile(flatten(node())[0], false, null)).toBe('IndexScan 0, estimated 400 rows');
  });
});

describe('the keys of the plan tree', () => {
  // 0 ─ 0.0 ─ 0.0.0, 0.0.1 and 0.1
  const rows = [
    { id: '0', depth: 0, hasKids: true },
    { id: '0.0', depth: 1, hasKids: true },
    { id: '0.0.0', depth: 2, hasKids: false },
    { id: '0.0.1', depth: 2, hasKids: false },
    { id: '0.1', depth: 1, hasKids: false },
  ];
  const none = new Set<string>();
  it('moves through the visible rows and stops at the ends', () => {
    expect(treeMove('ArrowDown', rows, '0', none)).toEqual({ focus: '0.0' });
    expect(treeMove('ArrowDown', rows, '0.1', none)).toEqual({ focus: '0.1' });
    expect(treeMove('ArrowUp', rows, '0', none)).toEqual({ focus: '0' });
    expect(treeMove('End', rows, '0', none)).toEqual({ focus: '0.1' });
    expect(treeMove('Home', rows, '0.1', none)).toEqual({ focus: '0' });
  });
  it('opens and enters with Right, closes and leaves with Left', () => {
    expect(treeMove('ArrowRight', rows, '0.0', none)).toEqual({ focus: '0.0.0' });
    expect(treeMove('ArrowRight', rows, '0.0', new Set(['0.0']))).toEqual({ toggle: '0.0' });
    expect(treeMove('ArrowRight', rows, '0.1', none)).toBeNull();
    expect(treeMove('ArrowLeft', rows, '0.0', none)).toEqual({ toggle: '0.0' });
    expect(treeMove('ArrowLeft', rows, '0.0.1', none)).toEqual({ focus: '0.0' });
    expect(treeMove('ArrowLeft', rows, '0', new Set(['0']))).toBeNull();
  });
  it('leaves other keys and unknown rows alone', () => {
    expect(treeMove('Enter', rows, '0', none)).toBeNull();
    expect(treeMove('ArrowDown', rows, null, none)).toBeNull();
  });
});

describe('the components', () => {
  const plan = node({ operator: 'HashJoin', joinVars: ['b'] }, [node(), node()]);
  const ops = flatten(plan);
  const trace = (over: Partial<PlanTrace> = {}) =>
    ({
      stale: false,
      problem: null,
      status: profileStatus(plan, ops, { executed: true }),
      op: (id: string | null) => ops.find((o) => o.id === id) ?? null,
      matched: () => 2,
      unmatched: () => 0,
      ...over,
    }) as unknown as PlanTrace;

  it('makes the tree one Tab stop whose buttons say their numbers', () => {
    const { body } = render(PlanView, { props: { plan, selected: '0.1' } });
    expect(body.match(/class="name[^>]*tabindex="0"/g)).toHaveLength(1);
    expect(body).toContain('aria-label="IndexScan, level 2, estimated 400 rows, measured 12,000');
    expect(body.match(/aria-pressed="true"/g)).toHaveLength(1);
  });
  it('says on the focused button whether a parent is open', () => {
    const { body } = render(PlanView, { props: { plan } });
    const names = body.match(/<button[^>]*class="name[^>]*>/g)!;
    expect(names.map((b) => /aria-expanded="(\w+)"/.exec(b)?.[1])).toEqual([
      'true',
      undefined,
      undefined,
    ]);
  });
  it('shows no time for a node that reported none', () => {
    const { body } = render(PlanView, { props: { plan: node({ actualRows: -1, timeMs: 0 }) } });
    expect(body).toContain('time not reported');
  });
  it('shows a selected operator’s numbers and announces it', () => {
    const { body } = render(PlanProfile, {
      props: { trace: trace(), executed: true, shown: '0.1', selected: '0.1', peakBytes: 2048 },
    });
    expect(body).toContain('data-state="measured"');
    expect(body).toContain('⚠ ×30');
    expect(body).toContain('Whole query, peak');
    expect(body).toContain('2.0 KiB');
    expect(body).toContain('2 parts of the query highlighted');
  });
  it('keeps the table without an operator, so the strip does not change size', () => {
    expect(NO_MEASURES.map((m) => m.name)).toEqual(measuresOf(ops[0], true).map((m) => m.name));
    const { body } = render(PlanProfile, { props: { trace: trace(), executed: true } });
    expect(body.match(/<tr/g)).toHaveLength(3);
  });
  it('says that a profile is stale and why nothing is highlighted', () => {
    const status = profileStatus(plan, ops, { executed: true, stale: true });
    const { body } = render(PlanProfile, {
      props: { trace: trace({ stale: true, status }), executed: true },
    });
    expect(body).toContain('Stale');
    expect(body).toContain('the editor is not highlighted');
  });
});
