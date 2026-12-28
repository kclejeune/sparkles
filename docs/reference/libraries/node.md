---
description: Node.js and TypeScript reference for @sparkles-rdf/engine (embedded N-API addon), @sparkles-rdf/client (HTTP client), and @sparkles-rdf/common.
---

# Node.js and TypeScript libraries

Sparkles ships three ES module packages: `@sparkles-rdf/engine` embeds the Rust engine in
Node.js via Node-API (standalone local directories under `sparkles.lock` or in-memory
stores), `@sparkles-rdf/client` connects to `sparkles serve` or any SPARQL 1.1 server over
HTTP from Node.js or browsers, and `@sparkles-rdf/common` provides shared RDF/JS and result
types. Worked examples live in [USAGE.md](../../USAGE.md#javascript-and-typescript).

## Installation

Requires Node.js 22.12 or later (browsers require standard `fetch` and Web Streams for
`@sparkles-rdf/client` only; WebAssembly database builds are unsupported):

```sh
mise run node:build
# Or build npm archives with Nix:
nix build .#sparkles-node
```

Set `SPARKLES_NODE_NATIVE` to override the `.node` addon path loaded by
`@sparkles-rdf/engine`. The native addon uses `mimalloc` by default for its own allocations.

## Embedded versus HTTP quick start

Both packages implement the shared `SparqlDataset` interface from `@sparkles-rdf/common`,
using `bigint` for commit numbers and quad counts so code runs identically against a local
store or a live server:

```ts
import { factory, type SparqlDataset } from '@sparkles-rdf/common';
import { Dataset } from '@sparkles-rdf/engine';
import { SparklesClient } from '@sparkles-rdf/client';

async function countTitles(ds: SparqlDataset): Promise<string | undefined> {
  const rows = await ds.select('SELECT (COUNT(*) AS ?n) { ?s <https://example.org/title> ?o }');
  try {
    const [row] = await rows.toArray();
    return row?.get('n')?.value;
  } finally {
    await rows.close();
  }
}

// Standalone local or in-memory store (persistent paths acquire sparkles.lock)
const title = factory.literal('A book');
const local = Dataset.memory(); // or await Dataset.open('./catalog')
await local.update(`INSERT DATA { <https://example.org/b1> <https://example.org/title> ${title} }`);
console.log(await countTitles(local));
await local.close();

// Remote HTTP server (no local lock)
const remote = new SparklesClient('http://127.0.0.1:3030').dataset('books');
console.log(await countTitles(remote));
```

## Entry points and handles

| Area | Embedded (`@sparkles-rdf/engine`) | HTTP (`@sparkles-rdf/client`) |
|---|---|---|
| Opening stores | `Dataset.memory()`, `await Dataset.open(path)`, `Catalog.open(dir)` | `new SparklesClient(url)`, `client.dataset(name, branch?)` |
| Queries | `await ds.select(q)` (async iterable), `ask`, `construct`, `query` | Streaming `select`, `ask`, `construct`, `query` (closes on end or `break`) |
| Updates and transactions | `update`, `transaction` / `beginTransaction` (reads pending writes) | `update`, single-request batch writes (no pending-read callback) |
| Bulk I/O and dumps | `load`, `loadFiles`, `applyPatch`, `dump`, `dumpToFile`, `dumpToString` | Graph Store helpers and upload endpoints |
| History, snapshots, branches | `ds.history`, `ds.snapshots`, `ds.branches`, `ds.gate`, `ds.waitForCommit` | Typed commit, snapshot, and branch endpoints |
| Reasoning, ontology, validation | `ds.reasoning`, `ds.ontology` (commit-pinned JSON pages), `ds.validation`, `ds.schema` | Typed admin methods generated from OpenAPI |
| Search, views, mappings, GraphQL | `ds.indexes.{text,vector,geo}`, `ds.views`, `ds.live`, `ds.queries`, `ds.mappings`, `ds.graphql` | Typed search, view, live, and GraphQL endpoints |
| Algorithms, evidence, jobs | `ds.algorithms`, `ds.evidence`, `ds.jobs`, `ds.backups`, `ds.settings` | Admin HTTP routes |
| RDF/JS and formatting | RDF/JS `DataFactory`, `match`, `hasAll`, `format`, `lint`, `checkData` | Shared `@sparkles-rdf/common` RDF/JS types and read receipts |

## Ownership, cancellation, and errors

- **Native handle cleanup:** always call `await ds.close()` in a `finally` block and close
  async iterators stopped early so native handles and `sparkles.lock` release immediately.
- **Abort, deadlines, and byte bounds:** embedded dumps and query byte streams accept
  deadlines, `maxBytes`, and `chunkBytes`. Mappings and dumps support cancellation.
  `ds.indexes.vector.embedUntilIdle` accepts a bounded `waitMs` without `AbortSignal`.
- **Disconnected HTTP writes:** if an HTTP update disconnects before receiving a receipt,
  inspect commit history before retrying to avoid duplicate writes.
- **Error mapping:** native and HTTP failures carry the shared Sparkles error code and
  category from `ErrorCategory`.
- **Limits:** `@sparkles-rdf/engine` omits a table loader, Arrow exports, custom JS query
  functions, and `ds.forms`; ordered live queries resume with a `reset`. See
  [Limits and tradeoffs](../limits.md#libraries-server-and-deployment).
