import { describe, expect, it } from 'vitest';
import { normalizeResult, resultLength, type SparklesResult } from './api';
import { triplesToGraph, type Triple } from './graph';
import { emptyPreview, downloadFormats, graphRows, resultPreview, type Quad } from './query-result';
import { iri } from './rdf';
import { compareResults } from './rowdiff';

const triple: Triple = [iri('urn:s'), iri('urn:p'), iri('urn:o')];
const a: Quad = [...triple, iri('urn:a')];
const b: Quad = [...triple, iri('urn:b')];
const d: Quad = [...triple, null];
const result = (quads: Quad[], triples?: Triple[]) =>
  normalizeResult({ queryType: 'CONSTRUCT', triples, quads } as SparklesResult);

describe('graph answers', () => {
  it('preserves the default graph and each named copy in eager and streaming order', () => {
    const eager = result([a, b], [triple]);
    const streamed = result([a, d, b]);
    expect(graphRows(eager)).toEqual([d, a, b]);
    expect(graphRows(streamed)).toEqual([a, d, b]);
    expect(compareResults(eager, streamed)).toMatchObject({ unchanged: 3, added: 0, removed: 0 });
    expect(compareResults(result([a]), result([b]))).toMatchObject({
      rows: [b, a],
      marks: ['added', 'removed'],
      unchanged: 0,
    });
    expect(compareResults(eager, streamed, 2)).toEqual({ tooLarge: true, left: 3, right: 3 });
    expect(eager.meta.sentRows).toBe(3);
    expect(streamed.meta.totalRows).toBe(3);
  });

  it('draws named-only statements with identifiable, separately marked edges', () => {
    const rows = graphRows(result([b, a], []));
    const graph = triplesToGraph(rows, {}, { marks: ['added', 'removed'] });
    expect(graph.edges.map((e) => e.change)).toEqual(['added', 'removed']);
    expect(graph.edges.map((e) => e.title)).toEqual(['<urn:p> in <urn:b>', '<urn:p> in <urn:a>']);
    expect(graph.edges[0].id).not.toBe(graph.edges[1].id);
  });

  it('applies one 500-statement preview cap without altering the received result', () => {
    const mixed = result([a, d, ...Array<Quad>(510).fill(b)], [triple]);
    const preview = resultPreview(mixed);
    expect(resultLength(preview)).toBe(500);
    expect(graphRows(preview)).toEqual(graphRows(mixed).slice(0, 500));
    expect(resultLength(mixed)).toBe(513);
    expect(resultPreview(result(Array<Quad>(501).fill(a))).quads).toHaveLength(500);
    expect(resultPreview(result([a], Array<Triple>(501).fill(triple))).quads).toHaveLength(0);
  });

  it('does not compare a short graph as complete or offer default-only formats', () => {
    const prefix = result([d]);
    prefix.meta.sentRows = prefix.meta.totalRows = 2;
    expect(compareResults(result([d, a]), prefix)).toMatchObject({ tooLarge: true, cut: true });
    expect(downloadFormats(prefix).map((f) => f.ext)).toEqual(['nq', 'trig', 'jsonld']);
  });

  it('offers only dataset formats for named graphs and potentially incomplete graphs', () => {
    const cut = result([], [triple]);
    cut.meta.totalRows = 2;
    const stopped = result([], [triple]);
    stopped.meta.status = 'stopped';
    for (const r of [result([a]), result([b], [triple]), cut, stopped]) {
      expect(downloadFormats(r).map((f) => f.accept)).toEqual([
        'application/n-quads',
        'application/trig',
        'application/ld+json',
      ]);
    }
    expect(downloadFormats(result([d])).map((f) => f.ext)).toContain('ttl');
  });
});

it('distinguishes empty answers from zero-row prefixes', () => {
  const graph = result([]);
  expect(emptyPreview(graph)).toBe(false);
  graph.meta.describeTruncated = true;
  expect(emptyPreview(graph)).toBe(true);
  const select: SparklesResult = { queryType: 'SELECT', rows: [], meta: result([]).meta };
  expect(emptyPreview(select)).toBe(false);
  select.meta.totalRows = 5;
  expect(emptyPreview(select)).toBe(true);
  select.meta.totalRows = null;
  select.meta.status = 'stopped';
  expect(emptyPreview(select)).toBe(true);
  expect(emptyPreview({ ...select, queryType: 'ASK', boolean: false })).toBe(false);
});
