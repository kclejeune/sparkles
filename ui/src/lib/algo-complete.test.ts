import { readFileSync } from 'node:fs';
import { CompletionContext, type CompletionResult } from '@codemirror/autocomplete';
import { EditorState, type TransactionSpec } from '@codemirror/state';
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
const at = (before: string, kind?: string, after = '') =>
  algoOptions(before, after, ns)
    .options.filter((o) => !kind || o.kind === kind)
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

  it('leaves out explicit projection parameters beside a stored projection', () => {
    const explicit = Object.keys(PROJECTION_PARAMS).filter((p) => p !== 'projection');
    const named = at('{ SERVICE algo:wcc { [] algo:projection "people" ; ');
    for (const p of explicit) expect(named).not.toContain(p);
    expect(named).toEqual(expect.arrayContaining(['component', 'node', 'limit']));
    for (const p of explicit) {
      expect(at(`{ SERVICE algo:wcc { [] algo:${p} ?x ; `), p).not.toContain('projection');
    }
  });

  it('keeps stored edges and a nested pattern of edges apart', () => {
    const pattern = at('{ SERVICE algo:sssp { [] algo:start ?a ; ');
    expect(pattern).toEqual(expect.arrayContaining(['end', 'edgeWeight', 'direction']));
    for (const p of ['predicate', 'nodeClass', 'weight']) expect(pattern).not.toContain(p);
    const stored = at('{ SERVICE algo:sssp { [] algo:predicate ex:p ; ');
    expect(stored).toEqual(expect.arrayContaining(['predicate', 'weight', 'direction']));
    for (const p of ['start', 'end', 'edgeWeight']) expect(stored).not.toContain(p);
    const nested = at('{ SERVICE algo:sssp { { ?a ex:p ?b } [] ');
    expect(nested).toContain('start');
    for (const p of ['projection', 'predicate']) expect(nested).not.toContain(p);
  });

  it('recognizes edge triples beside the parameters', () => {
    const call = '{ SERVICE algo:wcc { ';
    const refused = ['predicate', 'nodeClass', 'weight', 'projection'];
    for (const [before, after] of [
      ['[] algo:node ?n ; ', ' . ?s <urn:p> ?e }'],
      ['[] algo:node ?n ; ', ' ?c . ?s a ex:C }'],
      ['?s ex:p ?e . [] ', ' }'],
      ['?s ?p ?e . [] ', ' }'],
      ['_:c algo:limit "5"^^xsd:integer. ?s foaf:knows ?e . _:c ', ' }'],
      ['?始 foaf:knows ?終 . [] ', ' }'],
      ['algo:mine foaf:knows ?e . [] ', ' }'],
      ['[] ', ' ?n . algo:mine foaf:knows ?e . }'],
      ['[] algo:source ex:a.b. ?s ex:p ?e. [] ', ' }'],
      ['?s ex:p "x"@en, 1.5 ; ex:q _:b . [] ', ' }'],
      ['_:s ^ex:p/ex:q ?e . [] ', ' }'],
      ['?s (ex:p|ex:q) ?e . [] ', ' }'],
    ]) {
      const options = at(call + before, undefined, after);
      for (const p of refused) expect(options, before + after).not.toContain(p);
      expect(options, before + after).toEqual(expect.arrayContaining(['start', 'end']));
    }
  });

  it('does not take parameters and their values for edges', () => {
    const call = '{ SERVICE algo:pageRank { ';
    for (const [before, after] of [
      ['[] algo:predicate (ex:p algo:backward), ex:q ; ', ' ; algo:source ex:a, _:b . }'],
      ['_:c algo:dampingFactor 0.85 ; algo:tolerance 1e-7 ; algo:maxIterations 20 . _:c ', ' }'],
      ['[] algo:graphalytics "true"^^xsd:boolean ; algo:source ?s ; ', ' ?n ; algo:limit 5 }'],
      ['[ algo:direction algo:forward ; algo:limit +5 ; ', ' ?n ] }'],
      ['[] ', ' ex:p ; algo:score ?v }'],
      ['', ' ?n ; algo:score ?v }'],
      ['algo:node ?n ; algo:predicate ex:p, ex:q ; ', ' }'],
    ]) {
      expect(at(call + before, undefined, after), before + after).toContain('predicate');
    }
  });

  it('offers triangles of clustering only outside of Graphalytics mode', () => {
    const call = '{ SERVICE algo:clustering { [] ';
    for (const on of ['true', '1', '"true"']) {
      const options = at(`${call}algo:graphalytics ${on} ; `);
      expect(options, on).not.toContain('triangles');
      expect(options, on).toContain('coefficient');
    }
    expect(at(`${call}algo:graphalytics false ; `)).toContain('triangles');
    expect(at(`${call}algo:triangles ?t ; `)).not.toContain('graphalytics');
  });

  it('reads the block behind the cursor, and no further', () => {
    const call = '{ SERVICE algo:clustering { [] ';
    expect(at(call, undefined, ' ; algo:graphalytics true }')).not.toContain('triangles');
    expect(at(call, undefined, ' ; algo:projection "p" }')).not.toContain('predicate');
    const outside = at(call, undefined, ' } SERVICE algo:wcc { [] algo:projection "p" } }');
    expect(outside).toEqual(expect.arrayContaining(['predicate', 'projection']));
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
  const complete = (doc: string, prefixes: PrefixMap = WELL_KNOWN, vocab: string[] = []) =>
    sparqlCompletions({ prefixes: () => prefixes, vocab: () => vocab })(
      new CompletionContext(EditorState.create({ doc }), doc.length, false),
    );
  /** Take an option as the editor does, on a view reduced to its state. */
  const accept = (doc: string, label: string) => {
    const view = {
      state: EditorState.create({ doc, selection: { anchor: doc.indexOf('|') } }),
      dispatch(spec: TransactionSpec) {
        this.state = this.state.update(spec).state;
      },
    };
    const pos = doc.indexOf('|');
    view.dispatch({ changes: { from: pos, to: pos + 1 } });
    const ctx = new CompletionContext(view.state, pos, false);
    const result = sparqlCompletions({ prefixes: () => WELL_KNOWN, vocab: () => [] })(ctx)!;
    const option = result.options.find((o) => o.label === label)!;
    (option.apply as (...a: unknown[]) => void)(view, option, result.from, pos);
    return view.state;
  };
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

  it('does not let the dataset vocabulary around the filter', () => {
    const vocab = [`${ALGO_NS}triangles`, `${ALGO_NS}mine`, `${WELL_KNOWN.foaf}knows`];
    const offered = (doc: string) => complete(doc, WELL_KNOWN, vocab)!.options.map((o) => o.label);
    const call = 'SELECT * { SERVICE algo:clustering { [] algo:graphalytics true ; ';
    for (const typed of ['algo:', 'tri']) {
      expect(offered(call + typed), typed).not.toContain('algo:triangles');
      expect(offered(call + typed), typed).not.toContain('algo:mine');
    }
    expect(offered(`${call}algo:`)).toContain('algo:coefficient');
    expect(offered(`${call}kno`)).toContain('foaf:knows');
    expect(offered('SELECT * { SERVICE algo:')).not.toContain('algo:mine');
    // the terms stay available to ordinary triple patterns
    expect(offered('SELECT * { ?s algo:')).toContain('algo:mine');
    expect(offered('SELECT * { ?s tri')).toContain('algo:triangles');
  });

  it('asks again at the colon while a name is typed', () => {
    // CodeMirror keeps a result while the typed text matches its anchored `validFor`
    const type = (start: string, text: string) => {
      let state = EditorState.create({ doc: start });
      const source = sparqlCompletions({ prefixes: () => WELL_KNOWN, vocab: () => [] });
      let result: CompletionResult | null = null;
      return [...text].map((ch) => {
        state = state.update({ changes: { from: state.doc.length, insert: ch } }).state;
        const kept =
          result && (result.validFor as RegExp).test(state.sliceDoc(result.from))
            ? result
            : source(new CompletionContext(state, state.doc.length, false));
        result = kept;
        const typed = kept ? state.sliceDoc(kept.from) : '';
        return kept?.options.map((o) => o.label).filter((l) => l.startsWith(typed)) ?? [];
      });
    };
    const service = type('SELECT * { SERVICE ', 'algo:p');
    expect(service[3]).toEqual(['algo:']);
    expect(service[4]).toHaveLength(15);
    expect(service[5]).toEqual(['algo:pageRank']);
    const value = type('SELECT * { SERVICE algo:wcc { [] algo:direction ', 'algo:f');
    expect(value[4]).toEqual(['algo:forward', 'algo:backward', 'algo:undirected']);
    expect(value[5]).toEqual(['algo:forward']);
  });

  it('declares the prefix inside a single-line query', () => {
    const state = accept('PREFIX ex: <urn:ex:> SELECT * { SERVICE algo:pa| }', 'algo:pageRank');
    const decl = `PREFIX algo: <${ALGO_NS}>`;
    const head = `PREFIX ex: <urn:ex:> ${decl} SELECT * { SERVICE algo:pageRank`;
    expect(state.doc.toString()).toBe(`${head} }`);
    expect(state.selection.main.head).toBe(head.length);
  });

  it('is not misled by a declaration in a comment', () => {
    const doc = '# PREFIX algo: <urn:other>\nSELECT * { SERVICE algo:pa';
    expect(labels(doc)).toContain('algo:pageRank');
    expect(accept(`${doc}| }`, 'algo:pageRank').doc.toString()).toContain(
      `PREFIX algo: <${ALGO_NS}>\n`,
    );
  });

  it('offers algo: among the prefixes', () => {
    expect(labels('SELECT * { SERVICE al')).toContain('algo:');
  });
});
