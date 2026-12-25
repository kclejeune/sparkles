import { render } from 'svelte/server';
import { describe, expect, it, vi } from 'vitest';
import type { ClassProfile, ConstraintsLayer, PropertyConstraint } from './api';
import ClassChecks from './components/ClassChecks.svelte';
import {
  checkBadges,
  classChecks,
  edgeNote,
  focusTypesQuery,
  MAX_RESULTS,
  resultBadges,
  resultsByClass,
} from './schema-overlay';
import type { VResult } from './validation-overlay';

const EX = 'http://example.org/';
const XSD = 'http://www.w3.org/2001/XMLSchema#';
const short = (i: string) => i.replace(EX, 'ex:').replace(XSD, 'xsd:');

const layer = (...properties: Partial<PropertyConstraint>[]): ConstraintsLayer => ({
  sources: [
    {
      kind: 'guard',
      graphs: [],
      shapes: 1,
      otherTargets: 0,
      classes: [
        {
          class: EX + 'Person',
          shapes: [],
          closed: false,
          otherPaths: 0,
          properties: properties.map((p) => ({
            path: EX + 'worksFor',
            severity: 'sh:Violation',
            enforcement: 'reject-on-write',
            ...p,
          })),
        },
      ],
    },
  ],
});
/** Three people, of whom two have one employer and one has two (U07 A8). */
const profile = (over: object = {}): ClassProfile => ({
  class: EX + 'Person',
  builtin: false,
  instances: 3,
  incoming: [],
  properties: [
    {
      predicate: EX + 'worksFor',
      instances: 3,
      triples: 4,
      minPerInstance: 1,
      maxPerInstance: 2,
      objects: { iri: 4 },
      objectClasses: [],
      ...over,
    },
  ],
});
const checksOf = (l: ConstraintsLayer, p?: ClassProfile) =>
  classChecks(l, new Map(p ? [[EX + 'Person', p]] : []), short).get(EX + 'Person')!;

describe('declared constraints against a profile', () => {
  it('finds a class outside a declared bound', () => {
    const [c] = checksOf(layer({ maxCount: 1 }), profile());
    expect(c).toMatchObject({
      state: 'differs',
      observed: '1..2',
      reasons: ['max 1 declared, 2 observed'],
      enforcement: 'enforced on write',
    });
    expect(edgeNote([c], EX + 'worksFor')).toBe('declared 0..1 ⚠');
    expect(edgeNote([c], EX + 'other')).toBe('');
  });

  it('counts an instance without a value as zero values', () => {
    expect(checksOf(layer({ minCount: 1 }), profile({ instances: 2 }))[0]).toMatchObject({
      state: 'differs',
      observed: '0..2',
      reasons: ['min 1 declared, 0 observed'],
    });
    // a property no instance uses is not in the profile
    const none = { ...profile(), properties: [] };
    expect(checksOf(layer({ minCount: 1 }), none)[0].observed).toBe('0..0');
    expect(checksOf(layer({ maxCount: 1 }), none)[0].state).toBe('agrees');
  });

  it('counts the values with another datatype', () => {
    const objects = {
      iri: 1,
      literals: [
        { datatype: XSD + 'string', triples: 5 },
        { datatype: XSD + 'date', triples: 2 },
      ],
    };
    expect(checksOf(layer({ datatype: XSD + 'string' }), profile({ objects }))[0].reasons).toEqual([
      '3 values not of xsd:string',
    ]);
  });

  it('claims no agreement for what a profile cannot tell', () => {
    for (const c of [{ class: [EX + 'Org'] }, { nodeKind: 'sh:IRI' }, { other: ['x#Pattern'] }])
      expect(checksOf(layer({ minCount: 1, ...c }), profile())[0].state).toBe('unknown');
    expect(checksOf(layer({ maxCount: 1, inverse: true }), profile())[0].state).toBe('unknown');
    expect(checksOf(layer({ maxCount: 1 }))[0]).toMatchObject({ state: 'unknown', observed: null });
    const empty = { ...profile(), instances: 0, properties: [] };
    expect(checksOf(layer({ minCount: 1 }), empty)[0].state).toBe('unknown');
  });

  it('marks the classes with constraints, and warns only where one differs', () => {
    const checks = classChecks(
      layer({ maxCount: 1 }, { minCount: 1 }),
      new Map([[EX + 'Person', profile()]]),
      short,
    );
    expect(checkBadges(checks).get(EX + 'Person')).toEqual({
      count: 1,
      worst: 'warning',
      text: '⚠1',
      words: '1 of 2 declared constraints differs from the data',
    });
    const fine = classChecks(layer({ minCount: 1 }), new Map([[EX + 'Person', profile()]]), short);
    expect(checkBadges(fine).get(EX + 'Person')).toMatchObject({ worst: 'info', text: 'ⓘ1' });
  });
});

describe('validation results by class', () => {
  const result = (focus: string, over: Partial<VResult> = {}): VResult => ({
    lang: 'shacl',
    focus: focus.startsWith('_:')
      ? { type: 'bnode', value: focus.slice(2) }
      : { type: 'uri', value: EX + focus },
    shape: EX + 'S',
    kind: 'maxCount',
    path: null,
    pathText: null,
    value: null,
    severity: 'violation',
    messages: [],
    ...over,
  });
  const uri = (v: string) => ({ type: 'uri', value: EX + v });

  it('counts a result for each class of its focus node', async () => {
    const select = vi.fn(async (_: string) => [
      { n: uri('a'), c: uri('Person') },
      { n: uri('a'), c: uri('Agent') },
      // the same class in another graph
      { n: uri('a'), c: uri('Agent') },
      { n: uri('b'), c: uri('Person') },
    ]);
    const r = await resultsByClass(
      [result('a'), result('b', { severity: 'warning' }), result('c'), result('_:x')],
      select,
    );
    expect(r.total).toBe(4);
    expect(r.unplaced).toBe(2);
    expect(resultBadges(r).get(EX + 'Person')).toMatchObject({ text: '✕2', worst: 'violation' });
    expect(resultBadges(r).get(EX + 'Agent')?.count).toBe(1);
    expect(select).toHaveBeenCalledTimes(1);
  });

  it('asks in batches, leaves unsafe IRIs out, and says what it skipped', async () => {
    const select = vi.fn(async (_: string) => []);
    const many = Array.from({ length: MAX_RESULTS + 3 }, (_, i) => result(`n${i}`));
    many[0] = result('x> } DROP ALL #');
    const r = await resultsByClass(many, select);
    expect(r.skipped).toBe(3);
    expect(select).toHaveBeenCalledTimes(MAX_RESULTS / 200);
    expect(select.mock.calls.some(([q]) => q.includes('DROP'))).toBe(false);
    expect(focusTypesQuery([EX + 'a'])).toContain(`VALUES ?n { <${EX}a> }`);
  });

  it('lists the results of a class, or its constraints beside the data', () => {
    const results = render(ClassChecks, {
      props: { cls: 'ex:Person', name: short, results: [result('a', { messages: ['too many'] })] },
    }).body;
    expect(results).toContain('ex:S, maxCount');
    expect(results).toContain('too many');
    const checks = checksOf(layer({ maxCount: 1 }), profile());
    const declared = render(ClassChecks, { props: { cls: 'ex:Person', name: short, checks } }).body;
    expect(declared).toContain('max 1 declared, 2 observed');
    expect(declared).toContain('1..2');
    const none = render(ClassChecks, { props: { cls: 'ex:X', name: short, checks: [] } }).body;
    expect(none).toContain('declare nothing');
  });
});
