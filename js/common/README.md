# @sparkles-rdf/common

Use `SparqlDataset` for code that should run against either an
[embedded Node.js dataset](../engine/README.md#query-a-local-file) or a
[remote SPARQL endpoint](../client/README.md#query-a-server). Both packages
re-export these RDF/JS terms, bindings, receipts and errors. The common package
itself needs neither Node.js APIs nor a native addon at runtime.

## Share a query

Write query helpers against `SparqlDataset` so the same function runs on either an embedded `Dataset` or a remote `SparklesClient`.

```ts
import type { SparqlDataset } from '@sparkles-rdf/common';

export function hasTitle(dataset: SparqlDataset) {
  return dataset.ask('ASK { <https://example.org/book> <https://example.org/title> ?title }');
}
```

The function resolves to `true` for the book in the embedded example.
The caller opens the dataset or chooses the server and branch. Pass a handle
with the right scope before calling the function.

Both packages accept `queryDefaults` at construction. Each client copies the
values, including nested options, and keeps the supplied RDF/JS factory by
reference. An option on a query replaces the whole field for that call.
Initial bindings and abort signals belong to individual calls.

`dataset.describe('DESCRIBE <urn:book>', { describe: { labels: true } })`
returns a quad stream. The embedded engine and a Sparkles server inherit
omitted fields from the dataset. A request can select `cbd`, `scbd` or
`outgoing`, set `labels` and `reifiers`, and lower the dataset's `maxDepth`
or `maxTriples` limit. `QueryAdministration` describes the shared
`explain()`, `settings.describe` and `settings.aggregateErrors` methods.
Each setting has `get()`, `set(value)` and `reset()` methods that return
the effective setting.

The embedded engine also accepts a synchronous function as `describe`, or as `handler`
beside the other options. It receives one RDF/JS term and returns the text of a CONSTRUCT
that reads the term as `?resource`. The remote client refuses it with `UnsupportedError`.

Unsupported controls raise `UnsupportedError`. Malformed values raise
`InvalidInputError`. A retained SELECT row remains readable after close.
`row.detach()` resolves its bound terms and returns an independent `Bindings`.

## Keep integer precision

Construct large integer literals from `bigint` and build directional RDF 1.2 language literals without losing lexical form or precision.

```ts
import { factory } from '@sparkles-rdf/common';

const id = factory.fromJs(9007199254740993n);
console.log(id.value); // "9007199254740993"
console.log(id.toJs()); // 9007199254740993n
console.log(factory.fromJs(42n).toJs()); // 42
const label = factory.literal('مرحبا', { language: 'ar', direction: 'rtl' });
console.log(label.direction); // rtl
```

An `xsd:integer` keeps its lexical form in `value`. For a valid integer,
`toJs()` returns a `number` in the safe integer range and a `bigint` outside it.
Pass large integers as `bigint` from the start. `fromJs()` rejects unsafe integer
numbers because rounding may already have occurred. Commit numbers and counts
in typed receipts use `bigint` even for small values.

Factories accept Unicode blank-node labels and terms from other RDF/JS factories.

## Transaction limits

`SparqlDataset` defines `query`, `select`, `ask`, `construct` and `update`.
A read and a later update through this interface are separate calls. They
do not guarantee a shared snapshot or an atomic read followed by a write.

- For a decision based on pending changes, use an [embedded transaction](../engine/README.md#transactions).
- To send several updates together, use a [remote batch](../client/README.md#writes-and-batches). Its synchronous callback collects update text and cannot read pending results.
