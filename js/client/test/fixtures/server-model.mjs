import assert from 'node:assert/strict';
import { Parser } from 'n3';
import { factory, NotFoundError } from '../../dist/index.js';

// The generated vocabulary uses only IRIs. Keep triples in their N-Triples spelling
// so the oracle needs neither an RDF store nor a SPARQL evaluator.
export const graphs = ['', 'urn:g'];
export const graphTerm = (g) => (g ? factory.namedNode(g) : undefined);
export const inGraph = (g, pattern) => (g ? `GRAPH <${g}> { ${pattern} }` : pattern);
const triple = (...terms) =>
  terms
    .map((term) => {
      assert.equal(term.termType, 'NamedNode');
      return `<${term.value}>`;
    })
    .join(' ') + ' .';

export class Branch {
  constructor(name, id, source, at = source?.head) {
    this.name = name;
    this.id = id;
    // Snapshot reads follow shared history upstream. A change feed starts
    // at the fork point and lists only this branch’s own commits.
    this.base = at ?? 0;
    this.history = source
      ? source.history.slice(0, at + 1)
      : [new Map(graphs.map((g) => [g, new Set()]))];
  }

  get head() {
    return this.history.length - 1;
  }

  get current() {
    return this.history.at(-1);
  }

  // Each edit replaces a graph set. Unchanged sets can be shared with older
  // snapshots and with forks because subsequent edits never mutate them.
  commit(...edits) {
    const next = new Map(this.current);
    for (const [g, mode, ...values] of edits) {
      next.set(g, new Set(mode === 'add' ? [...next.get(g), ...values] : values));
    }
    this.history.push(next);
  }

  checkChange(entry, seq) {
    assert.equal(entry.commit.seq, seq);
    assert.equal(entry.complete, true);
    const expected = [];
    const before = this.history[seq - 1],
      after = this.history[seq];
    for (const g of graphs) {
      const graph = g ? `<${g}>` : null;
      for (const t of before.get(g)) if (!after.get(g).has(t)) expected.push(['-', graph, t]);
      for (const t of after.get(g)) if (!before.get(g).has(t)) expected.push(['+', graph, t]);
    }
    const actual = entry.changes.map(({ op, graph, subject, predicate, object }) => [
      op,
      graph,
      `${subject} ${predicate} ${object} .`,
    ]);
    assert.deepEqual(actual.sort(), expected.sort());
  }

  async checkReads(ds, at) {
    const snapshot = this.history[at ?? this.head];
    const options = at === undefined ? {} : { at: BigInt(at) };
    const result = await ds.select(
      'SELECT ?g ?s ?p ?o WHERE { { ?s ?p ?o } UNION { GRAPH ?g { ?s ?p ?o } } }',
      options,
    );
    const rows = (await result.toArray()).map((row) => [
      row.get('g')?.value ?? '',
      triple(row.get('s'), row.get('p'), row.get('o')),
    ]);
    const expected = [...snapshot].flatMap(([g, values]) => [...values].map((t) => [g, t]));
    assert.deepEqual(rows.sort(), expected.sort(), `${this.name} at ${at ?? 'head'}`);
    for (const [g, values] of snapshot) {
      const ask = `ASK { ${inGraph(g, '?s ?p ?o')} }`;
      assert.equal(await ds.ask(ask, options), values.size > 0);
      const read = ds.graphs.get(graphTerm(g), options);
      if (g && !values.size) {
        await assert.rejects(read, NotFoundError);
      } else {
        const quads = new Parser({ format: 'N-Quads' }).parse(await (await read).text());
        assert.deepEqual(
          quads.map((q) => triple(q.subject, q.predicate, q.object)).sort(),
          [...values].sort(),
        );
      }
    }
  }
}
