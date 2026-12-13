# @sparkles-rdf/client

A streaming TypeScript client for Sparkles and plain SPARQL endpoints, with RDF/JS terms and generated types for the complete Sparkles administrative API. The client uses standard Fetch and Web Streams APIs in Node.js 22.12+ and browsers.

```ts
import { SparklesClient, factory } from '@sparkles-rdf/client';

const client = new SparklesClient('http://localhost:3030', { token: 'your-token' });
const dataset = client.dataset('wiki', 'work');
const result = await dataset.select('SELECT ?s WHERE { ?s ?p ?o }');
try {
  for await (const row of result) console.log(row.get('s')?.value);
} finally {
  await result.close();
}

const update = await dataset.update('INSERT DATA { <urn:s> <urn:p> 1 }', {
  message: 'Add an example',
});
console.log(update.inserted, update.receipt?.commit.seq); // bigint

const response = await dataset.graphs.get(factory.namedNode('urn:graph'));
console.log(await response.text());

const { data, error } = await client.api.GET('/$/datasets/{name}', {
  params: { path: { name: 'wiki' } },
});
```

`query()` returns a bindings stream, a quads stream, or `{ type: 'boolean', value }`. `select()`, `ask()`, and `construct()` check that result kind. SELECT JSON and N-Quads are decoded incrementally, including RDF 1.2 triple terms and directional language literals. Supply `factory` in query options to construct terms with another RDF/JS factory. Break from iteration or call `close()` to cancel the body and release reader ownership; `toArray()` consumes and closes the stream.

A SELECT result exposes a frozen `variables` array in the order declared by the server, including variables that never bind. When the JSON response lists the bindings before the head, the client stages at most 10,000 rows and 8 Mi UTF-16 token units before the declaration. A larger staged result rejects with `BudgetExceededError`.

Queries accept `baseIri`, `prefixes`, `defaultGraph`, `namedGraphs`, `timeout` in milliseconds, `signal`, `at`, `includeInferred`, `maxRows`, `maxRowsProduced`, `noCache`, and `describe`. The union default graph setting cannot be overridden per remote request. Remote `maxMemoryBytes` must be a whole positive number of MiB, matching the HTTP budget parameter. Unsupported native options, such as pre-bound variables and transfer batch sizes, throw `UnsupportedError` before dispatch. Commit receipts, update counts and the `commits()` history helper use bigint; unsafe JSON numbers are rejected rather than silently rounded. The generated `api` surface retains the wire JSON types and returns `{ data, error, response }`.

Graph Store operations are `graphs.get`, `put`, `post`, and `delete`. A graph is a NamedNode or DefaultGraph. Omitting it targets the default graph. Writes take an RDF body and `contentType`. `put` also accepts `ifMatch` from a prior read's ETag. Sparkles writes forward `message`. Remote write methods reject `dryRun`, `noWait` and `ifHead` before dispatch. The `commits({ limit, before, after, signal })` helper preserves the selected branch in pagination links.

On a named Sparkles dataset, `previewUpdate(text, { changes: 10 })` returns a typed report with the head, candidate commit, outcome and per-graph changes. The client sends one request using the Sparkles preview media type and requires a marked preview response. This representation requires server support. Older Sparkles servers reject the request before evaluating the update. Marked validation and storage refusals return the preview report, with the refusal in `outcome`. Generic SPARQL endpoints reject `previewUpdate()`. The storage byte fields and the refusal's `limit` and `requested` fields are JavaScript numbers. Values outside the safe integer range can be rounded by JSON decoding.

`update(text)` submits a single SPARQL Update request. `batch([first, second])` checks the boundaries of individual operations and assembles one request. Each entry can end in a semicolon. Sparkles accepts declarations in the first entry or as shared `baseIri` and `prefixes` options. It executes the request in one transaction, rolling back if any operation fails. Plain endpoints govern their own atomicity. A server body-size refusal reports the batch's statement count and UTF-8 size. The `batch(callback)` overload collects statements synchronously. Interactive transactions with reads and writes between steps are available through the embedded engine's `transaction()` API.

Batch and preview POSTs refuse redirects. Write requests are never retried. Queries and safe reads retry 429/502/503/504 responses up to `maxRetries` (default 3), honoring a bounded Retry-After and cancellation. `signal` and local timeout cover request and streamed body consumption, including injected Fetch implementations. A lost response to a write can leave its final outcome unknown. Consult history before retrying it.

For browser cookie sessions, set `credentials: 'include'`. Unsafe calls obtain the current session's CSRF token through `/$/whoami`, or use a supplied `csrfToken` string/function. Basic credentials, bearer tokens and injected `fetch` are also supported. The typed administrative client shares the same authentication, credentials and cancellation handling.

```ts
const endpoint = SparklesClient.endpoint('https://example.org/sparql?tenant=a', {
  updateUrl: 'https://example.org/update?tenant=a',
  graphStoreUrl: 'https://example.org/data?tenant=a',
});
console.log(await endpoint.ask('ASK { ?s ?p ?o }'));
```

Plain endpoints preserve existing URL parameters and support protocol graph selection, BASE/PREFIX declarations and local cancellation. Sparkles-specific snapshots, inferred overlays, budgets, DESCRIBE overrides, history and commit messages throw `UnsupportedError`. A successful 204 Update carries no counts: the result sets both counts to zero with `countsReported: false`.
