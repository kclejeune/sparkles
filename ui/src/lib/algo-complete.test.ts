import { readFileSync } from 'node:fs';
import { CompletionContext } from '@codemirror/autocomplete';
import { EditorState } from '@codemirror/state';
import { describe, expect, it } from 'vitest';
import {
  ALGO_NS,
  ALGO_SERVICES,
  algoOptions,
  COMMON_OUTPUTS,
  COMMON_PARAMS,
  PROJECTION_PARAMS,
  REPEATABLE,
  VALUES,
} from './algo-complete';
import { WELL_KNOWN, type PrefixMap } from './rdf';
import { sparqlCompletions } from './sparql-lang';

const ns = (p: string) => WELL_KNOWN[p];
const at = (before: string, kind?: string) =>
  algoOptions(before, ns)
    .filter((o) => !kind || o.kind === kind)
    .map((o) => o.local);

describe('the table and the engine', () => {
  const source = readFileSync(
    new URL('../../../crates/sparkles-core/src/sparql/algosvc.rs', import.meta.url),
    'utf8',
  );
  const strings = (s: string) => [...s.matchAll(/"([^"]+)"/g)].map((m) => m[1]);
  const between = (start: string, end: string) => {
    const from = source.indexOf(start);
    expect(from, start).toBeGreaterThan(-1);
    return source.slice(from, source.indexOf(end, from));
  };
  const names = new Map(
    [...between('fn from_iri', '_ => return None').matchAll(/"(\w+)" => Algo::(\w+)/g)].map((m) => [
      m[2],
      m[1],
    ]),
  );
  /** The lists that a `match self` function returns, by algorithm name. */
  const lists = (fn: string) => {
    const out: Record<string, string[]> = {};
    const arms = between(fn, '\n    }\n').matchAll(/((?:Algo::\w+[\s|]*)+)=> &\[([^\]]*)\]/g);
    for (const [, algos, list] of arms) {
      for (const [, a] of algos.matchAll(/Algo::(\w+)/g)) out[names.get(a)!] = strings(list).sort();
    }
    return out;
  };
  const table = (f: (a: (typeof ALGO_SERVICES)[string]) => string[]) =>
    Object.fromEntries(Object.entries(ALGO_SERVICES).map(([k, a]) => [k, f(a).sort()]));

  it('agree on the namespace, the algorithms, their outputs and their parameters', () => {
    expect(source).toContain(`pub const NS: &str = "${ALGO_NS}"`);
    expect(names.size).toBe(15);
    expect(Object.keys(ALGO_SERVICES).sort()).toEqual([...names.values()].sort());
    expect(table((a) => [...a.outputs])).toEqual(lists('pub fn outputs'));
    expect(table((a) => Object.keys(a.params))).toEqual(lists('fn params'));
  });

  it('agree on the shared parameters and on which repeat', () => {
    expect(Object.keys(COMMON_PARAMS)).toEqual(strings(between('const COMMON:', ';')));
    const projection = strings(between('let projection_param = matches!(', ');'));
    expect(Object.keys(PROJECTION_PARAMS).sort()).toEqual(projection.sort());
    expect(REPEATABLE).toEqual(strings(between('let repeatable = matches!(', ');')));
    expect(source).toContain('|| matches!(name, "node" | "summary")');
    expect(COMMON_OUTPUTS).toEqual(['node', 'summary']);
  });
});

describe('algoOptions', () => {
  it('offers the algorithms after SERVICE and outside of a call', () => {
    const all = Object.keys(ALGO_SERVICES);
    for (const before of [
      'SELECT * WHERE { SERVICE ',
      'SELECT * WHERE { SERVICE SILENT ',
      'SELECT * WHERE { SERVICE algo:wcc { [] algo:node ?n } SERVICE ',
      'SELECT * WHERE { SERVICE <http://ex.org/sparql> { ',
    ]) {
      expect(at(before), before).toEqual(all);
    }
  });

  it('offers what the algorithm of the block takes', () => {
    const bfs = at('SELECT * { SERVICE algo:bfs { [] ');
    expect(bfs).toEqual(expect.arrayContaining(['depth', 'node', 'source', 'predicate', 'limit']));
    expect(bfs).not.toContain('score');
    expect(bfs).not.toContain('dampingFactor');
    expect(bfs).not.toContain('bfs');
    expect(at('{ SERVICE silent <urn:x-sparkles:algo#pageRank> { [] ')).toContain('dampingFactor');
    expect(at('{ SERVICE algo:wcc { [] ')).not.toContain('source');
  });

  it('leaves out a parameter that is already given, unless it repeats', () => {
    const next = at(
      '{ SERVICE algo:bfs { [] algo:predicate ex:p ; algo:source ex:a ; algo:node ?n ; ',
    );
    expect(next).toEqual(expect.arrayContaining(['predicate', 'source', 'nodeClass', 'depth']));
    expect(next).not.toContain('node');
  });

  it('offers the values of a parameter that takes a term', () => {
    const call = '{ SERVICE algo:nodeSimilarity { [] ';
    for (const [param, values] of Object.entries(VALUES)) {
      expect(at(`${call}algo:${param} `)).toEqual(values);
    }
    expect(at(`${call}algo:predicate (ex:p `)).toEqual(VALUES.direction);
    expect(at(`${call}algo:weight `)).toEqual([]);
    expect(at(`${call}algo:constructor `)).toEqual([]);
  });

  it('ignores braces and names in strings, IRIs and comments', () => {
    const call = '{ SERVICE algo:kCore { [] ';
    expect(at(`${call}algo:projection "} algo:limit" ; # } algo:node\n `)).toEqual(
      expect.arrayContaining(['core', 'node', 'limit']),
    );
    expect(at('{ ?s ?p "SERVICE algo:kCore {" . ', 'algorithm')).toHaveLength(15);
  });

  it('treats a nested pattern of edges as ordinary query text', () => {
    const nested = '{ SERVICE algo:wcc { [] algo:start ?a ; algo:end ?b . { ?a ex:p ?b ';
    expect(at(nested, 'param')).toEqual([]);
    expect(at(`${nested}} `, 'output')).toContain('component');
  });
});

describe('completion in the editor', () => {
  const complete = (doc: string, prefixes: PrefixMap = WELL_KNOWN) =>
    sparqlCompletions({ prefixes: () => prefixes, vocab: () => [] })(
      new CompletionContext(EditorState.create({ doc }), doc.length, false),
    );
  const labels = (doc: string, prefixes?: PrefixMap) =>
    complete(doc, prefixes)?.options.map((o) => o.label) ?? [];

  it('completes from the well-known prefix and replaces the whole name', () => {
    const doc = 'SELECT * { SERVICE algo:pa';
    expect(complete(doc)?.from).toBe(doc.length - 'algo:pa'.length);
    expect(labels(doc)).toContain('algo:pageRank');
    expect(labels('SELECT * { SERVICE algo:pageRank { [] algo:')).toContain('algo:dampingFactor');
  });

  it("follows the query's own prefix declarations", () => {
    const g = `PREFIX g: <${ALGO_NS}> SELECT * { SERVICE g:`;
    expect(labels(g)).toContain('g:wcc');
    expect(labels(`${g}wcc { [] g:`)).toContain('g:component');
    expect(labels('PREFIX algo: <http://ex.org/> SELECT * { SERVICE algo:')).toEqual([]);
  });

  it('offers algo: among the prefixes', () => {
    expect(labels('SELECT * { SERVICE al')).toContain('algo:');
  });
});
