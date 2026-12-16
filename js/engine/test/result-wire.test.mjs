import assert from 'node:assert/strict';
import test from 'node:test';
import { Parser } from 'n3';
import { Dataset, InvalidInputError, BudgetExceededError } from '../dist/index.js';

const graph = 'CONSTRUCT { <urn:s> <urn:p> <urn:o> } WHERE {}';
const mixed =
  'CONSTRUCT { <urn:s> <urn:p> <urn:o> . GRAPH <urn:g> { <urn:s> <urn:p> <urn:o> } } WHERE {}';
const select = 'SELECT ?x { VALUES ?x { <urn:é> } }';
const json = 'application/sparql-results+json';
const thrift = 'application/sparql-results+thrift';

for (const execution of ['eager', 'streaming', 'auto']) {
  test(`the ${execution} result writer determines contentType and wire bytes`, async (t) => {
    const ds = Dataset.memory();
    t.after(() => ds.close());
    const query = (text, accept, format) => ds.queryToStream(text, { execution, accept, format });
    const read = async (text, media, accept, format) => {
      const stream = await query(text, accept, format);
      assert.equal(stream.contentType, media);
      return new Response(stream);
    };

    const result = await (await read(select, json)).json();
    assert.deepEqual(result.head.vars, ['x']);
    assert.deepEqual(result.results.bindings, [{ x: { type: 'uri', value: 'urn:é' } }]);
    const ask = await read('ASK {}', json, thrift + ', application/json;q=.5');
    assert.equal((await ask.json()).boolean, true);
    for (const [accept, format] of [['tsv'], ['*/*;q=0', 'tsv'], ['text/csv;q=0, text/*']]) {
      const answer = await read(select, 'text/tab-separated-values; charset=utf-8', accept, format);
      assert.equal((await answer.text()).trim(), '?x\n<urn:é>');
    }
    const turtle = await read(graph, 'text/turtle; charset=utf-8');
    assert.equal(
      new Parser({ format: 'Turtle' }).parse(await turtle.text())[0].subject.value,
      'urn:s',
    );
    const nt = await read(graph, 'application/n-triples', 'TEXT/TURTLE;q=0, */*');
    const triples = new Parser({ format: 'N-Triples' }).parse(await nt.text());
    assert.deepEqual(
      triples.map((q) => q.object.value),
      ['urn:o'],
    );
    const quads = await read(mixed, 'application/n-quads', 'application/n-quads;q=0', 'nq');
    assert.deepEqual(
      new Parser({ format: 'N-Quads' })
        .parse(await quads.text())
        .map((q) => q.graph.value)
        .sort(),
      ['', 'urn:g'],
    );
    const native = await (await read(mixed, 'application/x-sparkles+json', 'sparkles')).json();
    assert.deepEqual(
      native.quads.map((q) => q[3]?.value ?? null),
      [null, 'urn:g'],
    );
    const pb = await read(mixed, 'application/rdf+protobuf', 'application/x-protobuf');
    const bytes = Buffer.from(await pb.arrayBuffer());
    assert.deepEqual(readProtobuf(bytes), [
      ['urn:s', 'urn:p', 'urn:o'],
      ['urn:s', 'urn:p', 'urn:o', 'urn:g'],
    ]);
    assert.throws(() => readProtobuf(bytes.subarray(0, -1)), /truncated/);
    for (const [text, accept, format] of [
      ['ASK {}', thrift],
      [select, 'text/turtle'],
      [select, json + ';q=0'],
      [graph, '*/*;q=0'],
      [graph, json],
      [graph, '*/*', 'tsv'],
    ])
      await assert.rejects(query(text, accept, format), InvalidInputError);
  });
}

// Decode the fixture's delimited RDF_StreamRow messages independently of the
// addon. All lengths fit in one octet, and each term is an IRI.
function readProtobuf(bytes) {
  function field(input, number) {
    if (number !== undefined) assert.equal(input[0], number * 8 + 2);
    const offset = number === undefined ? 0 : 1;
    const end = offset + 1 + input[offset];
    assert.ok(end <= input.length && input[offset] < 128, 'truncated RDF Protobuf field');
    return [input.subarray(offset + 1, end), input.subarray(end)];
  }
  function single(input, number) {
    const [value, rest] = field(input, number);
    assert.equal(rest.length, 0);
    return value;
  }
  const rows = [];
  while (bytes.length) {
    const [row, tail] = field(bytes);
    bytes = tail;
    const count = row[0] === 0x12 ? 3 : 4;
    let statement = single(row, count - 1);
    const terms = [];
    for (let i = 1; i <= count; i++) {
      const [term, rest] = field(statement, i);
      terms.push(single(single(term, 1), 1).toString('utf8'));
      statement = rest;
    }
    assert.equal(statement.length, 0);
    rows.push(terms);
  }
  return rows;
}

test('a late query budget error rejects the byte reader after a valid prefix', async (t) => {
  const ds = Dataset.memory();
  t.after(() => ds.close());
  const values = Array.from({ length: 5000 }, (_, i) => `<urn:subject:${i}>`).join(' ');
  const reader = (
    await ds.queryToStream(`SELECT ?x { VALUES ?x { ${values} } }`, {
      execution: 'streaming',
      batchSize: 64,
      maxRowsProduced: 5000,
    })
  ).getReader();
  let prefix = '';
  await assert.rejects(async () => {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return;
      prefix += new TextDecoder().decode(value);
    }
  }, BudgetExceededError);
  assert.match(prefix, /urn:subject:0/);
  assert.throws(() => JSON.parse(prefix), SyntaxError);
});
