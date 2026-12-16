import { describe, expect, it } from 'vitest';
import type { Term } from './api';
import { toSparql, WELL_KNOWN } from './rdf';
import { moveCell, sortedOrder, sortKey } from './table';

const int = (v: string): Term => ({
  type: 'literal',
  value: v,
  datatype: WELL_KNOWN.xsd + 'integer',
});
const str = (v: string): Term => ({ type: 'literal', value: v });
const iri = (v: string): Term => ({ type: 'uri', value: v });

describe('sortKey', () => {
  it('uses numbers for numeric literals and text otherwise', () => {
    expect(sortKey(int('10'), WELL_KNOWN)).toBe(10);
    expect(sortKey(int('NaN-ish'), WELL_KNOWN)).toBe('NaN-ish');
    expect(sortKey(str('10'), WELL_KNOWN)).toBe('10');
    expect(sortKey(iri(WELL_KNOWN.rdf + 'type'), WELL_KNOWN)).toBe('rdf:type');
    expect(sortKey(null, WELL_KNOWN)).toBeNull();
  });

  it('sorts triple terms by their RDF 1.2 syntax', () => {
    const t: Term = {
      type: 'triple',
      value: { subject: iri('http://a'), predicate: iri('http://p'), object: str('x') },
    };
    expect(sortKey(t, WELL_KNOWN)).toBe('<<( <http://a> <http://p> "x" )>>');
  });
});

describe('sortedOrder', () => {
  const rows: (Term | null)[][] = [[int('10')], [null], [int('9')], [int('100')], [null]];

  it('keeps row order without a sort', () => {
    expect(sortedOrder(rows, null, WELL_KNOWN)).toEqual([0, 1, 2, 3, 4]);
  });

  it('sorts numbers numerically and keeps unbound cells last in both directions', () => {
    expect(sortedOrder(rows, { col: 0, dir: 1 }, WELL_KNOWN)).toEqual([2, 0, 3, 1, 4]);
    expect(sortedOrder(rows, { col: 0, dir: -1 }, WELL_KNOWN)).toEqual([3, 0, 2, 1, 4]);
  });

  it('compares text with numeric collation, case-insensitively, stable on ties', () => {
    const r = [[str('item10')], [str('Item2')], [str('item2')], [str('apple')]];
    expect(sortedOrder(r, { col: 0, dir: 1 }, WELL_KNOWN)).toEqual([3, 1, 2, 0]);
  });

  it('treats a missing column as unbound', () => {
    expect(sortedOrder([[str('b')], [], [str('a')]], { col: 0, dir: 1 }, WELL_KNOWN)).toEqual([
      2, 0, 1,
    ]);
  });
});

it('moves by visible pages and clamps keyboard focus at table edges', () => {
  expect(moveCell(2, 1, 10000, 4, 'PageDown', 20, false)).toEqual({ row: 22, col: 1 });
  expect(moveCell(2, 1, 10000, 4, 'End', 20, true)).toEqual({ row: 9999, col: 3 });
  expect(moveCell(2, 1, 10000, 4, 'Home', 20, false)).toEqual({ row: 2, col: 0 });
  expect(moveCell(0, 0, 10000, 4, 'ArrowLeft', 20, false)).toEqual({ row: 0, col: 0 });
  expect(moveCell(0, 0, 0, 4, 'ArrowRight', 20, false)).toBeNull();
});

it('keeps lexical, datatype, language and direction in RDF clipboard syntax', () => {
  expect(toSparql(int('001'))).toBe('"001"^^<http://www.w3.org/2001/XMLSchema#integer>');
  expect(toSparql({ type: 'literal', value: 'a\nb', 'xml:lang': 'ar', 'its:dir': 'rtl' })).toBe(
    '"a\\nb"@ar--rtl',
  );
  expect(toSparql(iri('urn:a'))).toBe('<urn:a>');
});

it('orders mixed keys consistently and preserves numeric ties in both directions', () => {
  const mixed = [[int('-2')], [str('-3')], [int('-10')], [int('-02')], [null]];
  expect(sortedOrder(mixed, { col: 0, dir: 1 }, {})).toEqual([2, 0, 3, 1, 4]);
  expect(sortedOrder(mixed, { col: 0, dir: -1 }, {})).toEqual([1, 0, 3, 2, 4]);
});

it('sorts repeated IRIs by the label at each comparison row’s revision', () => {
  const rows = [[iri('urn:s')], [iri('urn:s')], [iri('urn:s')]];
  const labels = ['Zulu', 'Alpha', 'Zulu'];
  expect(sortedOrder(rows, { col: 0, dir: 1 }, {}, (_, row) => labels[row])).toEqual([1, 0, 2]);
});

it('breaks equally collating text ties by row index in both directions', () => {
  const rows = [[str('A')], [str('a')], [str('A')]];
  expect(sortedOrder(rows, { col: 0, dir: 1 }, {})).toEqual([0, 1, 2]);
  expect(sortedOrder(rows, { col: 0, dir: -1 }, {})).toEqual([0, 1, 2]);
});
