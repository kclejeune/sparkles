# @sparkles-rdf/client

Use this TypeScript client when a server owns the dataset. It uses Fetch and
Web Streams in Node.js 22.12 or later and in browsers. For a database directory
owned by the application, use the [embedded engine](../engine/README.md). Both
packages re-export the [shared RDF/JS types and `SparqlDataset` interface](../common/README.md).

## Query a server

The packages are unpublished. Run `mise run node:build` from the repository
root to build the workspace. The HTTP client itself needs no native addon.
For this exercise, start a loopback server in an empty directory with
`sparkles serve --data-dir ./data --mem books`. Wait for
[`/api/v1/datasets/books/ready`](../../docs/operations/README.md#startup-and-shutdown) to return
`200`. The dataset is temporary and disappears when the server stops.

Save the following as `js/client/example.mjs` and run `node js/client/example.mjs`
from the repository root. The first query prints `false` on an empty dataset.
The insert makes the second query print `A book`.

```js
import { SparklesClient } from '@sparkles-rdf/client';

const client = new SparklesClient('http://127.0.0.1:3030');
const books = client.dataset('books');
const pattern = '<https://example.org/book> <https://example.org/title>';
console.log(await books.ask(`ASK { ${pattern} ?title }`));
await books.update(`INSERT DATA { ${pattern} "A book" }`, { message: 'Add a title' });
const rows = await books.select(`SELECT ?title WHERE { ${pattern} ?title }`);
try {
  for await (const row of rows) console.log(row.get('title')?.value);
} finally {
  await rows.close();
}
```

A SELECT result exposes its frozen `variables` array in projection order before
iteration starts. The array includes variables that are unbound in every row
and survives an empty answer. A response with `results` before `head.vars`
can stage up to 10,000 rows and 8 Mi UTF-16 code units of row tokens. Exceeding
either limit cancels the response with `BudgetExceededError`. A missing
projection or an undeclared binding raises `RdfSyntaxError`.

The example uses a constant RDF pattern. For a named branch that already
exists, use `client.dataset('books', 'work')`. The branch applies to writes
as well as reads.

## Read and close results

`query()` returns a bindings stream, a quad stream or `{ type: 'boolean', value }`.
Use `select()`, `construct()`, `describe()` or `ask()` to check the expected kind.
The client decodes SELECT JSON and N-Quads incrementally, including directional
literals and RDF 1.2 triple terms. Pass `factory` to build terms with another
RDF/JS factory.

Consume the stream to completion before treating an answer as complete. Breaking
out of a loop or calling `close()` cancels the body and releases the reader.
`toArray()` collects the entire stream and closes it. A query's `signal` and
local `timeout` in milliseconds cover the request, retry delays and body consumption.
Zero expires immediately. The optional client setting `transferIdleTimeout` limits
the wait for each chunk in milliseconds. Both timers accept whole milliseconds
up to 2,147,483,647 and the idle timeout must be positive.

## Query options

`new SparklesClient(url, { queryDefaults: { timeout: 3000 } })` gives each
query a three-second default. The datasets and branches of this client share
the [same defaults and DESCRIBE options](../common/README.md#share-a-query).

- Set `baseIri`, `prefixes`, `defaultGraph` and `namedGraphs` to control name resolution and graph selection.
- On Sparkles, use `at` for a historical read and `noCache` to bypass the cache. The server also accepts `execution`, `describe` and `aggregateErrors`.
- Queries and `explain()` inherit the current inference policy even at an older commit. Set `inference: { mode: 'demand', profile: 'owl-ql', maxDerived: 1000 }` to override those fields. Query mode `auto` selects how to answer patterns. Profile `auto` selects rules. Mode `off` reads only assertions. A profile or positive derived fact limit requires demand or auto. The legacy `includeInferred` option conflicts with an explicit mode.
- Limit work with `maxRows`, `maxRowsProduced` and `maxMemoryBytes`. The remote memory limit must be a positive whole number of MiB expressed in bytes, such as `16 * 1024 * 1024`.
- Remote queries reject `bindings`, `batchSize`, `batchBytes`, `unionDefaultGraph`, `noWait`, `allowMaterialization` and `onProgress` with `UnsupportedError` before dispatch. Plain endpoints also reject explicit execution modes.

## Preview a change

On a named Sparkles dataset, `previewUpdate(text, { changes: 10 })` returns a typed report with the head, candidate commit, outcome and per-graph changes. The client checks `/api/v1/openapi.json` before each preview. It sends a preview-only POST only when the update route advertises the representation and requires a marked preview response. Marked validation and storage refusals return the preview report, with the refusal in `outcome`. Generic SPARQL endpoints reject `previewUpdate()`. The report exposes exact `bigint` values in `quotaBytes.storage` and, for a refusal, `quotaBytes.limit` and `quotaBytes.requested`. The original numeric fields can round large values.

The client refuses redirects on previews, updates, batches, Graph Store writes and generated administration writes.

## Writes and batches

`batch([first, second])` submits one request. Each update may end in a semicolon.
Sparkles accepts declarations in the first entry or shared `baseIri` and `prefixes`
options. Sparkles rolls back the whole batch if any operation fails. Other servers
control their own atomicity. The optional `maxRequestBytes` limit applies before dispatch to the complete UTF-8 body,
including shared declarations and separators. A body-size refusal reports the statement count and UTF-8 size.

`batch(callback)` joins synchronous `batch.update(text)` calls into one SPARQL
Update request. It rejects empty batches and asynchronous callbacks. For
queries against pending changes, use an [embedded transaction](../engine/README.md#transactions).

The following example continues with the disposable `books` dataset. It changes
the title and then checks the result in a separate request.

```js
await books.batch((batch) => {
  batch.update(`DELETE DATA { ${pattern} "A book" }`);
  batch.update(`INSERT DATA { ${pattern} "Second edition" }`);
});
console.log(await books.ask(`ASK { ${pattern} "Second edition" }`)); // true
```

Sparkles accepts a commit `message`. Remote writes reject `dryRun: true`,
`noWait: true` and `ifHead`. Typed update counts and commit numbers use
`bigint`. Unsafe JSON integers in those fields cause an error.

The client reads at most 64 KiB of error diagnostics. Errors retain the server's
request identifier in `details.requestId` when available. An empty write success
sets `countsReported` to false. A malformed receipt sets `details.writeOutcome`
to `unknown` on the error.

The client never retries updates. A lost response can leave the outcome
unknown. Check the selected branch with `books.commits({ limit: 10 })`
before resubmitting. History accepts `before`, `after` and `signal` and
keeps the branch in pagination links. Queries and safe reads retry
`429`, `502`, `503` and `504` up to `maxRetries` times, three by default,
with a bounded wait for `Retry-After`.

## Graph Store and administration

Use `books.graphs.get`, `put`, `post` or `delete` with a named or default graph.
Omitting the graph selects the default graph. Supply the RDF body and
`contentType` for PUT or POST. To guard a replacement, pass the ETag from a
prior GET as `ifMatch` on PUT.

On a named Sparkles dataset, `await books.settings.describe.set({ mode: 'scbd' })`
sets the dataset policy. `await books.settings.aggregateErrors.get()` returns
the current aggregate error policy. Both settings accept a timeout and abort
signal. A branch handle or plain endpoint rejects these dataset-wide calls
with `UnsupportedError`.

Use the typed `client.api` handle to call `/api/v1/` administration endpoints directly.

```js
const { data, error, response } = await client.api.GET('/api/v1/datasets/{ds}', {
  params: { path: { ds: 'books' } },
});
if (error) throw new Error(`Dataset lookup failed: ${response.status}`);
console.log(data);
```

The generated `api` keeps the wire JSON types. It shares the client's authentication,
credentials and cancellation handling. Configure Basic credentials or a bearer
`token` on the client. For browser cookie sessions set `credentials: 'include'`.
Unsafe requests can obtain a CSRF token from `/api/v1/auth/me` or use a supplied
`csrfToken` string or function. An injected `fetch` is also supported.

## Other SPARQL servers

Replace the example URLs with the service's protocol endpoints.

```js
const endpoint = SparklesClient.endpoint('https://example.org/sparql?tenant=a', {
  updateUrl: 'https://example.org/update?tenant=a',
  graphStoreUrl: 'https://example.org/data?tenant=a',
});
console.log(await endpoint.ask('ASK { ?s ?p ?o }'));
```

Plain endpoints preserve URL parameters and support graph selection, BASE,
PREFIX and local cancellation. Sparkles snapshots, inferred overlays, budgets,
DESCRIBE overrides, history and commit messages are unavailable.
A successful `204` update reports `countsReported: false`. Its two zero counts
mean the server supplied no counts.
