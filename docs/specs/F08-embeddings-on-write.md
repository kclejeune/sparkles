# F08: Embeddings computed on write

> **Status:** implemented
>
> **Phases:** Phase 1 shipped: the configuration, the worker, the input record, full
> passes, `reembed`, status, text queries, the HTTP, CLI, Python and UI surfaces, and tests
> with a mock provider. Phase 2 shipped: the metrics, chunking of long texts and a
> token-based rate limit. The Similar page and the MCP tool `similar_entities` cannot
> search with text, chunk offsets are not stored, and the NixOS module has no embedding
> options.
>
> **User docs:** [API: Embeddings on write](../API.md#embeddings-on-write) · [Usage: Embeddings](../USAGE.md#embeddings-computed-on-write) · [Features](../search/README.md#search)
>
> This is the design as written before implementation. The [Outcome](#outcome) section at
> the end records how it landed.

The design builds on the configured vector indexes of [F04](F04-vector-search.md), the
outbound policy of SERVICE and `LOAD`, the commit sequence of
[CI](CI-commit-identity.md) and the write path of
[C10](C10-write-time-validation.md).

## 1. Summary, goals, non-goals

A configured vector index can name an embedding source and a provider. Sparkles then
computes the index's vectors itself. After each commit, a background worker finds the
subjects whose selected text changed, sends the text to an embeddings endpoint that
speaks the OpenAI embeddings API, and writes the returned vectors as ordinary
`spk:vector` literals under the index's predicate. Those writes are commits of their
own. Every search, function and build of F04 then works on them unchanged, because the
literal stays the source of truth. A search may also pass a text instead of a vector,
and Sparkles embeds it with the same model.

**Goals**
- Writes stay as fast as they are today. The commit path only notes which subjects a
  commit touched, and a provider outage never blocks or fails a write.
- The vectors converge on the text: inserted text gets a vector, changed text gets a new
  one, and deleted text loses its vector. Restarts, crashes, bulk loads and edits made
  while no server ran are caught up without re-embedding text that did not change.
- One provider protocol covers hosted and local models: OpenAI's `POST /v1/embeddings`,
  which Ollama, vLLM, LM Studio, llama.cpp's server, LocalAI, Text Embeddings Inference
  and most gateways also serve.
- Nothing leaves the machine unless an index's configuration names a provider. Every
  request goes through the server's outbound policy, and API keys never enter the
  dataset, its configuration files or the API's responses.
- Status that answers "is it done yet": the backlog, progress, errors and the last
  commit whose changes are embedded.

**Non-goals**
- A model runtime inside Sparkles (§8 explains why). Local models run behind Ollama or
  another OpenAI-compatible server.
- Chunking long text into several vectors. Text past a configured length is truncated.
- Other provider protocols (Cohere, Vertex AI, Bedrock). Gateways such as LiteLLM
  translate them to the OpenAI protocol.
- Image and other non-text inputs.
- Strong consistency between a text write and its vector. The vector follows the text
  eventually, and §4.6 says how a client waits for it.

## 2. User-visible behavior

### 2.1 Configuration

The embedding settings are an optional `embedding` object in the configuration of a
vector index, the body of `PUT /$/vector/{ds}/{name}`. They are stored with the index in
`vector.json`.

```json
{
  "predicate": "http://example.org/embedding",
  "dimension": 768,
  "metric": "cosine",
  "embedding": {
    "url": "http://127.0.0.1:11434/v1/embeddings",
    "model": "nomic-embed-text",
    "predicates": ["http://www.w3.org/2000/01/rdf-schema#label"],
    "languages": ["en", ""],
    "classes": ["http://example.org/Article"],
    "inputPrefix": "search_document: ",
    "queryPrefix": "search_query: "
  }
}
```

| Field | Default | Meaning |
|---|---|---|
| `url` | required | The embeddings endpoint, an `http` or `https` URL such as `https://api.openai.com/v1/embeddings`. |
| `model` | required | The `model` sent with each request. |
| `apiKey` | none | Where the bearer token comes from: `{"secret": NAME}`, `{"env": VAR}` or `{"file": PATH}` (§2.3). Without it, requests carry no `Authorization` header. |
| `sendDimensions` | `false` | Send the index's dimension as the request's `dimensions` parameter, for models that shorten their output on request. |
| `predicates` | — | The predicates whose literals are embedded. One of `predicates` and `query` is required. |
| `languages` | all | Language ranges a literal's tag must match (RFC 4647 basic filtering). `""` matches literals without a tag. |
| `classes` | all | The subject must have one of these `rdf:type`s in the literal's graph. |
| `query` | — | A SPARQL SELECT whose rows give `?s` and `?text`, and optionally `?g` (§4.2). |
| `combine` | `false` | Embed a subject's selected texts in one graph as one input, joined by newlines, instead of one vector per literal. |
| `inputPrefix` | `""` | Text put before every stored input, for models trained with instructions such as `passage: `. |
| `queryPrefix` | `""` | Text put before every query text (§2.5). |
| `queryText` | `true` | Whether searches may pass text for this index. |
| `batchSize` | 64 | Inputs per request, 1 to 2048. |
| `maxInputChars` | 8000 | Inputs are cut at this many characters. |
| `requestsPerMinute` | 0 | A ceiling on requests per minute. 0 sets none. |
| `maxRetries` | 5 | Retries of a request that failed with a network error, a timeout, `429` or `5xx`. |
| `timeoutSecs` | 60 | The time one request may take, within the outbound policy's own timeout. |

Only literals whose datatype is `xsd:string` or `rdf:langString` are embedded. The
index's predicate may not be one of the source predicates. The `embedding` object can
change without a rebuild of the index, because the index's files depend only on the
fields F04 lists.

### 2.2 Writes and vectors

For a predicate source, each selected literal `(s, p, "text", g)` yields one input, and
the vector is written as `(s, index-predicate, vector, g)`, in the literal's graph.
With `combine`, all of a subject's selected texts in a graph yield one input and one
vector. Identical inputs of one subject and graph yield one vector.

The worker owns the index's predicate for every subject it reconciles. After a
reconciliation, the subject's vectors in that graph are exactly the vectors of its
current inputs. A vector written by hand under that predicate is replaced the next time
the subject's text changes, and is removed if the subject has no selected text.

Embedding commits have the commit kind `embed` and the message
`embeddings of vector index NAME`. They go through the write-time validation, the
storage quota and the disk reserve like any other commit.

### 2.3 API keys and secrets

`apiKey` names a source, never the key itself.

- `{"secret": "openai"}` names a secret the server's operator defined with
  `serve --embedding-secret openai=env:OPENAI_API_KEY` or
  `--embedding-secret openai=file:/run/secrets/openai`. This is the only form the HTTP
  API accepts.
- `{"env": "OPENAI_API_KEY"}` and `{"file": "/run/secrets/openai"}` read an environment
  variable or a file directly. They are accepted from the local command line and the
  library, where the caller is the operator. The HTTP API refuses them with `400`,
  because a dataset administrator could otherwise send any of the server's environment
  variables or readable files to an endpoint of their choice.

The key is read when a request is made, so a rotated file takes effect without a
restart. A secret that is missing or empty fails the requests and shows in the status.

### 2.4 HTTP

| Method | Path | Description |
|---|---|---|
| PUT | `/$/vector/{ds}/{name}` | As in F04. The body may carry `embedding`. |
| GET | `/$/vector/{ds}/{name}` | As in F04. The status gains `embedding` (below). |
| POST | `/$/vector/{ds}/{name}/reembed` | Embeds every selected text again, for example after the model behind a name changed. Answers `202` with the index status. |

```ts
type EmbeddingStatus = {
  state: "idle" | "scanning" | "embedding" | "backoff" | "paused" | "disabled";
  model: string; endpoint: string;           // the URL without credentials or query
  backlog: number;                           // subjects (per graph) waiting
  scan?: { done: number; total: number };    // a full pass in progress
  appliedSeq: number;                        // every commit up to this one is embedded
  headSeq: number;
  embedded: number; requests: number; failed: number;   // since the process started
  lastError?: { at: string; message: string; subject?: string };
  retryAt?: string;                          // while in backoff
  lastBatch?: { at: string; inputs: number; ms: number };
};
```

`state` is `paused` on a read-only server and on a store opened without a worker, and
`disabled` when the server runs with `--no-embedding`.

Errors:
- `400`: an invalid `embedding` object, an `apiKey` of the `env` or `file` form through
  the API, an unknown secret name, or a URL the outbound policy refuses outright.
- `403`: a mutating request to a read-only server.
- `404`: an unknown dataset or index.

Authorization follows F04. `reembed` needs `admin` on the dataset.

### 2.5 Searching with text

```sparql
PREFIX spk: <urn:x-sparkles:>  PREFIX ex: <http://example.org/>
SELECT ?s ?score WHERE {
  (?s ?score) spk:vectorSearch (ex:embedding "rivers of southern France" 10) .
}
```

When the query argument of `spk:vectorSearch` is a string literal, Sparkles embeds
`queryPrefix + text` with the index's provider and searches with the result. A variable
query bound to a string literal works the same way, and so does the vector list of
`spk:hybridSearch`. Query texts are cached per index (up to 1024 texts, least recently
used first out). The cases that fail:

| Condition | Status |
|---|---|
| The predicate has no configured index, or its index has no `embedding`. | `400` "… has no embedding provider; pass an spk:vector literal" |
| The index has `queryText: false`. | `400` |
| The provider fails, refuses, or returns a vector of another dimension. | `502` (as a failed SERVICE call) |
| The outbound policy refuses the endpoint. | `403` |
| The server runs with `--no-embedding`. | `400` |

### 2.6 Command line

```sh
sparkles vector create --loc db --name docs --predicate http://example.org/embedding --dim 768 \
    --embed-url http://127.0.0.1:11434/v1/embeddings --embed-model nomic-embed-text \
    --embed-from http://www.w3.org/2000/01/rdf-schema#label [--embed-api-key-env VAR] \
    [--embed-config FILE.json]
sparkles vector embed   --loc db [--name docs]     # embed the backlog now and exit
sparkles vector reembed --loc db --name docs       # embed everything again
sparkles serve --embedding-secret openai=env:OPENAI_API_KEY [--no-embedding]
```

`vector create`, `reembed` and `status` also work against a server with `--server`.
`--embed-config` reads the whole `embedding` object from a JSON file, and the other
`--embed-*` flags override its fields. A local command such as `sparkles update --loc`
does not embed. The next server start or `vector embed` catches up (§4.5).

### 2.7 UI

The vector index card on the dataset page shows the provider's model and endpoint, the
state, the backlog, the scan's progress, the applied commit against the head, the counts
and the last error. Administrators get a "Re-embed" action. The create and edit dialog
takes the embedding settings as JSON.

### 2.8 Library

```rust
let mut cfg = VectorIndexConfig::new("http://example.org/embedding", 768);
cfg.embedding = Some(EmbeddingConfig::new(url, model).from_predicates(&[RDFS_LABEL]));
store.create_vector_index("docs", cfg)?;
store.embed_until_idle(deadline)?;              // embed on this thread
let st = store.vector_index("docs").unwrap().embedding;
```

A server runs one worker thread per dataset with an embedding index. An embedder of the
library runs `vector::embed::run_worker` on a thread of its own, or calls
`embed_until_idle` after its writes. `vector::embed::set_environment` sets the outbound
policy and the named secrets the process uses.

## 3. Standards and sources

- **OpenAI embeddings API.** `POST /v1/embeddings` takes `{model, input, dimensions?,
  encoding_format?}`, where `input` is a string or an array of up to 2048 strings, and
  answers `{data: [{index, embedding}], model, usage}`. The `dimensions` parameter
  shortens the output of models that support it. Ollama, vLLM, LM Studio, llama.cpp's
  server and Hugging Face's Text Embeddings Inference serve the same path.
- **RFC 9110** §15.5.20 and §10.2.3 define `429 Too Many Requests` (with RFC 6585 §4)
  and `Retry-After`, as seconds or an HTTP date. RFC 6750 §2.1 defines the bearer token
  in `Authorization`.
- **RFC 4647** §3.3.1 defines basic filtering of language tags, the rule `languages`
  uses.
- **SPARQL 1.1 Query** §15 (projection) and §10.2.2 (VALUES) for the query source.
- **Other engines**, read as documentation for behaviour:
  - *pgai Vectorizer* (Timescale) keeps a queue of changed rows filled by triggers, embeds
    them asynchronously in a worker, writes the embeddings to a separate table, retries
    failures and reports a pending count. Sparkles follows the same queue-and-worker
    shape.
  - *Weaviate vectorizer modules* (`text2vec-openai`, `text2vec-ollama`) vectorize an
    object from its text properties at import, synchronously, and vectorize `nearText`
    queries with the same module. Sparkles adopts the query side and makes the import
    side asynchronous.
  - *Elasticsearch inference endpoints and `semantic_text`* embed at ingest through a
    configured endpoint and embed queries with the same endpoint.
  - *Neo4j GenAI* offers `genai.vector.encode` and `encodeBatch` procedures that the user
    calls in Cypher to write embedding properties, with provider credentials passed per
    call.
  - *Qdrant* stores client-supplied vectors and offers FastEmbed-based inference in its
    clients and cloud.
  - *pgvector*, *Oxigraph* and *Apache Jena* compute no embeddings.

## 4. Semantics

### 4.1 Inputs of a subject

For a predicate source, the inputs of `(s, g)` are computed from the snapshot:

1. Take each quad `(s, p, l, g)` with `p` in `predicates` and `l` a string or
   language-tagged literal.
2. Keep `l` if `languages` is unset, or if its tag (lowercase, `""` for none) matches one
   of the ranges by basic filtering.
3. If `classes` is set, keep the literals only when `(s, rdf:type, c, g)` exists for some
   listed `c`.
4. An input is `inputPrefix + text`, cut to `maxInputChars` characters. With `combine`,
   the texts are sorted by predicate order in the list and then by literal, and joined
   with `\n` before the prefix is added.

The desired vectors of `(s, g)` are the embeddings of its distinct inputs.

### 4.2 Query sources

A `query` source is a SELECT query run over the dataset with the store's default graph
settings. Each row with `?s` bound to an IRI or blank node and `?text` bound to a
literal gives an input of `(s, g)`, where `g` is the row's `?g` if the query binds it to
an IRI or blank node, and the default graph otherwise. Unbound or other rows are
skipped. Because a change to any quad can change the query's result, a commit that
touches any predicate the query mentions schedules a full pass (§4.5), and the passes
of one index start at most once a second.

### 4.3 What a commit schedules

When a commit publishes through the write-ahead log, the store looks at its changes. For
each index with an embedding, a quad schedules `(s, g)` when its predicate is a source
predicate, or when it is `rdf:type` with a listed class as object. Commits of kind
`embed` schedule nothing. The scheduled pairs are kept as vocabulary keys, so they
survive compactions, which renumber terms. A commit that schedules more than 10,000
pairs schedules a full pass instead, which is cheaper than keeping that many keys. A
bulk commit, which rebuilds the generation without log records, also schedules a full
pass.

### 4.4 Reconciliation

The worker takes up to `batchSize` inputs' worth of scheduled pairs. For each pair it
computes the inputs on the current snapshot and looks up the input hash it recorded
the last time it reconciled that pair (§4.5). A pair whose hash is unchanged and whose
vector count matches its distinct inputs needs nothing. The other inputs are sent to the
provider in one request. Then, in one write transaction of kind `embed`, the worker
computes each pair's inputs again on the transaction's view. A pair whose inputs changed
since the request is skipped, since the change scheduled it again. For the others it
deletes the pair's vectors that are not desired and inserts the desired ones that are
missing. Vectors are written in the canonical form of F04 §4.1, so an unchanged text
keeps a byte-identical literal and causes no change.

### 4.5 The record of reconciled pairs, restarts and full passes

Each index keeps a map from a 64-bit hash of `(g, s)` to a 64-bit hash of the pair's
sorted inputs, recorded after each successful reconciliation. A persistent store appends
the records to `<root>/embed/<name>.log` and rewrites the file when it holds more than
twice as many records as the map. The file's header holds the provider identity: the
model, the dimension, `sendDimensions` and `combine`. A different identity discards the
map, so every input is embedded again. A new URL or API key keeps the vectors.

A **full pass** lists every pair that has a selected literal or a vector under the
index's predicate, and schedules those whose input hash differs from the record or whose
vector count differs from their distinct inputs. A pass needs no provider calls for
pairs that are up to date, so it costs one read of the source text. It runs:
- when a worker starts, which catches up commits made while no worker ran, including
  the local command line and crashes before the worker caught up;
- after a bulk commit, and after a commit that schedules too many pairs;
- after `reembed`, which first clears the map, so every pair is scheduled;
- for query sources, after commits that may change the query's result (§4.2).

A crash may lose the tail of the record file. Those pairs are embedded again at the next
pass, which costs provider calls but changes nothing when the model is deterministic.

### 4.6 Consistency and what queries see

Embeddings are eventually consistent. A query sees the vectors committed in its
snapshot, like any other data. Until the worker reconciles a pair, a new subject has no
vector and is not found by vector search, and a subject whose text changed still has its
old vector. Deleted text keeps its vector until the worker removes it, so a search may
still return such a subject for a short while.

`appliedSeq` in the status is the newest commit whose scheduled pairs have all been
reconciled or have failed for good. A client that needs read-your-writes waits until
`appliedSeq` reaches the seq of its own commit (from its commit receipt). During a full
pass, `appliedSeq` stays below the commit that started it.

### 4.7 Failures, retries and rate limits

- A network error, a timeout, `429` or a `5xx` answer is retried up to `maxRetries`
  times, with exponential backoff from 1 s to 60 s with jitter, or after `Retry-After`
  when the provider sends it. After the last retry the worker keeps the batch, enters
  `backoff` for up to five minutes, and tries again. Writes go on meanwhile, and the
  backlog grows.
- `401` and `403` put the worker in `backoff` for five minutes with the provider's
  message, since retrying sooner cannot help.
- Another `4xx` on a batch of several inputs is retried with each half of the batch, so
  one bad input cannot hold up the others. An input that fails alone, a response whose
  vector has the wrong dimension or is not finite, and a response with the wrong number
  of vectors count as `failed`. The pair is not tried again until its inputs change or a
  full pass runs.
- A commit refused by write-time validation, the quota or the disk reserve fails its
  pairs the same way, and the status shows the reason.
- `requestsPerMinute` spaces requests evenly. Every request uses the outbound policy:
  the allowed destinations, the connect and total timeouts, redirects checked hop by hop
  and the response ceiling.

### 4.8 Limits

| Setting | Value |
|---|---|
| Indexes with an embedding per dataset | as for indexes (64) |
| Source predicates, classes, languages | 16 each |
| `batchSize` | 1 to 2048 |
| `maxInputChars` | 1 to 1,000,000 |
| Pairs scheduled by one commit before a full pass replaces them | 10,000 |
| Query-text cache | 1024 texts per index |

## 5. Design sketch

- `crates/sparkles-core/src/vector/embed/` holds the configuration and its validation
  (`config.rs`), the OpenAI-compatible client (`client.rs`), the per-store worker state
  with its queue, record and status (`worker.rs`), and the process-wide environment: the
  outbound policy, the named secrets and the on-off switch.
- The client posts JSON through a new `outbound::post_json`, which reuses the policy's
  checked resolver, redirect checks, timeouts and response ceiling.
- The store's commit path (`publish_log`, next to `maintain_text`) calls a hook that
  matches the log against the watched predicate ids of the head generation and pushes
  the keys of the scheduled pairs. Generation switches schedule a full pass.
- The worker is split into three steps so that no store reference is held during a
  provider call: *prepare* (pick a batch and compute inputs), *request* (no store), and
  *apply* (one write transaction). The server's worker thread holds only a weak
  reference to its dataset between steps.
- `CommitKind::Embed` is a new commit kind (code 11, name `embed`).
- The planner's `VectorQuery` gains a `Text` variant, resolved when the search runs,
  so explaining a query sends nothing.

## 6. Phasing

**Phase 1.** Configuration, the worker, the record file, full passes, `reembed`, status,
text queries, the HTTP and CLI surfaces, the UI card, and tests with a mock provider.

**Phase 2.** Chunking of long texts into several vectors with a chunk predicate,
metrics in `/$/metrics`, and a token-based rate limit.

## 7. Acceptance examples

The examples use a mock provider whose vector for a text is a fixed function of the
text's bytes, with an index `docs` on `ex:emb`, dimension 8, embedding `rdfs:label`.

1. **Insert.** `INSERT DATA { ex:a rdfs:label "alpha" }`, then waiting until
   `appliedSeq` reaches the insert's seq: `ex:a ex:emb ?v` holds the mock's vector of
   `"alpha"`, and the commit after the insert has kind `embed`.
2. **Change.** Replacing the label with `"beta"` replaces the vector. Adding a second
   label adds a second vector. Deleting a label removes its vector, and deleting all of
   them removes all.
3. **Filters.** With `languages: ["en"]`, `"chat"@fr` gets no vector and `"cat"@en`
   does. With `classes: [ex:Doc]`, a subject gets a vector once it has the type, and
   loses it when the type goes.
4. **Graphs.** A label in `GRAPH ex:g` gets its vector in `ex:g`.
5. **Outage.** With the provider answering `503`, writes succeed, the backlog grows and
   the state is `backoff`. When the provider answers again, the backlog drains.
6. **Restart.** Labels written while the store was open without a worker are embedded
   when a worker starts, and labels already embedded cause no request.
7. **Re-embed.** `reembed` sends every label again. A changed `model` does the same.
8. **Bad input.** One input the provider rejects with `400` fails alone, and the rest
   of its batch is written.
9. **Text query.** `(?s ?score) spk:vectorSearch (ex:emb "alpha" 1)` returns `ex:a`.
   An index without `embedding` answers `400`.
10. **Secrets.** `PUT` with `"apiKey": {"env": "HOME"}` answers `400`. With
    `--embedding-secret k=env:VAR`, the mock receives `Authorization: Bearer` and the
    variable's value.
11. **Outbound policy.** On a server without `--outbound-allow-private`, an index whose
    URL is `http://127.0.0.1:…` is refused at `PUT`.

## 8. Rejected alternatives

- **Embedding on the commit path.** It would make every write wait for a network call
  and fail writes during a provider outage.
- **Vectors outside the RDF data,** in a side table keyed by subject. F04 already makes
  the literal the source of truth with an exact overlay of each snapshot. A side store
  would need its own MVCC, backups and history.
- **Replaying the change feed** to find what changed since a watermark. The feed reaches
  back only as far as history is retained, so after a compaction the worker could lose
  track. The input-hash record and full passes do not depend on retention.
- **API keys in `vector.json`** or in the API's bodies. Keys would end up in backups,
  clones and logs.
- **A model runtime in the binary.** fastembed-rs (Apache-2.0) runs models through ONNX
  Runtime, a native library its default features download at build time, which the
  sandboxed Nix build cannot do, and it fetches models from Hugging Face at run time.
  Candle (MIT OR Apache-2.0) is pure Rust, but a runtime brings model files, tokenizers
  and CPU-heavy inference into the server process, next to its query threads. Ollama,
  llama.cpp's server and Text Embeddings Inference run the same models locally behind
  the OpenAI protocol, so the provider route covers local models without them. The
  binary-size cost of either crate was not measured.

  *Superseded by [F12](F12-local-embeddings.md).* On 2026-10-10 the maintainer decided
  to run local embedding models in the server after all. F12 adds a Candle runtime
  behind the opt-in build feature `embed-local`, on its own thread pool at a lower
  priority, with model files from a pinned and verified store that a Nix build can
  provide. The provider route of this spec stays, and an index can now name a provider
  of the model configuration instead of a URL.
- **One vector per subject always** (Weaviate's default). Labels in several languages
  and several labels per subject are common in RDF, so the default is one vector per
  literal, and `combine` gives the document-style alternative.

## 9. Open questions (defaults chosen)

1. Whether the worker should own the index's predicate (the default) or only the
   vectors it wrote. Owning it keeps the reconciliation exact without per-vector
   provenance.
2. Whether an embedding commit should mark materialized inferences stale. It does now,
   like any commit to a watched graph.
3. Whether query texts should count against a per-caller quota.

## 10. Sources

- The Sparkles code: `vector/`, `store/vector.rs`, `store.rs` (`publish_log`,
  `rebuild_locked`), `outbound.rs`, `commit.rs`, `sparql/plan.rs` and `exec.rs`, and the
  server's `vector.rs`, `outbound.rs`, `state.rs`, `compaction.rs` and backup credential
  sources.
- The F04, CI, C10 and C13 specs.
- OpenAI API reference, "Embeddings": the request and response of `POST /v1/embeddings`,
  input limits and the `dimensions` parameter.
- Ollama documentation, "OpenAI compatibility" (`/v1/embeddings`); vLLM's
  OpenAI-compatible server; LM Studio's OpenAI-compatible endpoints; Hugging Face Text
  Embeddings Inference.
- Timescale pgai documentation: Vectorizer overview, the vectorizer worker and its queue.
- Weaviate documentation: vectorizer modules `text2vec-openai` and `text2vec-ollama`,
  `nearText`.
- Elastic documentation: inference API, `semantic_text`, `query_vector_builder`.
- Neo4j documentation: GenAI integrations, `genai.vector.encode` and `encodeBatch`.
- Qdrant documentation: FastEmbed integration.
- crates.io pages of `fastembed` (7.1.0, Apache-2.0, default features `ort` binary
  download and `hf-hub`) and `candle-core`.
- RFC 9110, RFC 6585, RFC 6750, RFC 4647, SPARQL 1.1 Query.

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [`F08-embeddings-on-write.md`](F08-embeddings-on-write.md), written on
  2026-10-02 independently from:
  - the Sparkles code and the [F04](F04-vector-search.md), [CI](CI-commit-identity.md),
    [C10](C10-write-time-validation.md) and [C13](C13-automatic-compaction.md) specs;
  - OpenAI's API reference for `POST /v1/embeddings`, and the OpenAI-compatible
    embeddings endpoints documented by Ollama, vLLM, LM Studio and Hugging Face Text
    Embeddings Inference;
  - the public documentation of Timescale pgai (the vectorizer and its worker), Weaviate
    (the `text2vec-openai` and `text2vec-ollama` modules, `nearText`), Elasticsearch (the
    inference API, `semantic_text`), Neo4j (the GenAI procedures) and Qdrant (FastEmbed),
    read for behaviour only;
  - RFC 9110, RFC 6585, RFC 6750 and RFC 4647, and the crates.io pages of `fastembed`
    and `candle-core`.

  The roadmap item that named the feature came from a review of other databases'
  public descriptions. The spec itself was written from the sources above.
- **Implementation** (2026-10-02): from the spec and the Sparkles code. The client, the
  worker, the input record and the mock endpoint are our own code. **Dependencies:**
  none new. Requests use the `reqwest` client and the outbound policy the engine already
  has, and the cache uses `quick_cache`, already a dependency.
- **Local models.** No model runtime was added. `fastembed` 7.1.0 (Apache-2.0) runs
  models through ONNX Runtime, a native library its default features download at build
  time, and fetches models from Hugging Face. Candle (MIT OR Apache-2.0) is pure Rust
  but would bring model files, a tokenizer and CPU-heavy inference into the server.
  Local models run behind Ollama or another OpenAI-compatible server instead. The binary
  size of either option was not measured.
- **Rejected** (spec §8):
  - embedding on the commit path;
  - vectors outside the RDF data;
  - replaying the change feed to find changed text;
  - API keys in `vector.json` or in API bodies;
  - a model runtime in the binary;
  - always one vector per subject.

## Outcome

Query cancellation and deadlines reach remote embedding attempts, response reads
and retry waits. The local batch queue removes abandoned requests. A caller can
also leave an active batch while inference finishes for the other callers.

**Delivered** on 2026-10-02, as Phase 1.

* **Configuration.** `VectorIndexConfig` has an optional `embedding` object with the
  fields of §2.1, validated with the index and stored in `vector.json`. The index's
  predicate cannot be a source, a query source cannot also set `classes` or `languages`,
  and changing the object keeps the index's build. The engine code is in
  `crates/sparkles-core/src/vector/embed/` (configuration, client, worker state and a mock
  endpoint) and `crates/sparkles-core/src/store/embed.rs` (scheduling, passes, the prepare and
  apply steps, status and text queries).
* **Scheduling.** `publish_log` calls a hook after it publishes a commit. The hook
  matches the commit's log against the source predicates and `rdf:type` with a listed
  class, and queues the (subject, graph) pairs as vocabulary keys, or schedules a full
  pass past 10,000 pairs. Commits of the new kind `embed` (code 11) schedule nothing. A
  bulk commit, a store's opening, a new embedding configuration and `reembed` schedule a
  full pass.
* **Record.** Each index keeps a map from a 64-bit FNV-1a hash of the pair's keys to a
  hash of its sorted inputs in `embed/<name>.log`. The file has a header with the provider
  identity and 16-byte records appended after each batch, and it is rewritten when it
  holds more than twice as many records as pairs. A pair needs work when its inputs hash
  differs from the record, or when its vector count differs from its distinct inputs.
* **Worker.** `Store::embed_prepare`, `Batch::run` and `Store::embed_apply` are the three
  steps, and `vector::embed::run_worker` loops over them with a closure that reaches the
  store. The server starts one worker thread per dataset with an embedding index, from a
  supervisor that looks every second and from the `PUT` and `reembed` handlers. The
  thread holds only a weak reference to its dataset between steps. Indexes of one
  dataset take turns, one batch at a time. The apply step skips the check of a batch's
  inputs when no commit came between the prepare step and the write.
* **Client.** Requests go through a new `outbound::post_json`, which uses the policy's
  checked resolver, redirect checks, timeouts and response ceiling. Retries follow
  §4.7. `Retry-After` is read as seconds. A batch rejected with another `4xx` is split
  in halves. The last 4096 inputs and query texts are cached per dataset, shared by the
  worker and the searches, and `reembed` clears the cache.
* **Server and CLI.** The server gained `serve --embedding-secret NAME=env:VAR|file:PATH`
  and `--no-embedding`, the route `POST /$/vector/{ds}/{name}/reembed`, and the
  `embedding` status in `GET /$/vector/{ds}/{name}`. `sparkles vector create` gained the
  `--embed-*` flags, and `vector embed` and `vector reembed` run the worker on a local
  database until nothing is left. A read-only server starts no worker.
* **Python.** The package gained `Dataset.embed(timeout=, allow_private=, secrets=)` and
  `Dataset.reembed_vector_index(name)`, and `create_vector_index` takes the `embedding`
  object in its options.
* **UI.** The index card shows the worker's state, model, endpoint, progress, counts and
  last error, and has a "Re-embed" action for administrators. The create and edit
  dialog takes the `embedding` object as JSON and keeps it when an index is edited. The
  mock server reports a worker that drains a backlog.

**Deviations.**
* A query source schedules a full pass after any commit that is not an `embed` commit,
  not only after commits that touch a predicate the query names (§4.2). The passes are
  still at least a second apart.
* The status also returns the `embedding` object as `config`, so that the UI can edit
  it. URLs with credentials are refused, so the object never holds a secret.
* The status is `paused` whenever work waits and no worker runs, which includes the
  pass every store owes when it is opened by a local command.
* The cache holds 4096 entries per dataset, not 1024 query texts per index, and it
  holds stored inputs as well.
* A batch takes up to `batchSize` pairs. Their inputs go out in requests of at most
  `batchSize` inputs each.
* `vector embed` and the local `vector reembed` take `--embed-timeout` and the local
  `--outbound-*` flags.
* Backups and clones do not hold the record, because it could be newer than the
  backup's commit. A restored or cloned dataset embeds its text again when its worker
  first runs.

**Decisions on the open questions (§9).** The worker owns the index's predicate.
Embedding commits make materialized inferences stale like any commit to a watched graph.
Query texts have no quota of their own beyond the rate limits.

**Tests at landing.**
* `crates/sparkles-core/tests/integration/embeddings.rs`: inserts, changes and deletions, languages,
  classes, graphs and combined inputs, query sources, outages and backoff, rejected
  inputs, restarts with the record, `reembed` and a new model, bulk loads, text
  searches, secrets, the outbound policy, `--no-embedding`, configuration errors, and
  text that changes while its request is out. They run against the mock endpoint in
  `vector::embed::mock`.
* Unit tests of the configuration, the language ranges and the response parsing in
  `vector/embed/`.
* The server's router tests (`http/router_tests/embeddings.rs`) cover the API's key and
  policy checks, the worker the server starts, text searches and `reembed`.
  `crates/sparkles-server/tests/integration/cli_vector.rs` covers the CLI. The Python suite runs a
  small embeddings server in Python. The UI has Vitest tests for the dialog's JSON and
  the status text.

**Performance.** Not measured against a real provider. The commit hook adds a few
lookups per commit and one hash check per changed quad, and a full pass reads every
selected literal once.

**Metrics** (Phase 2, 2026-10-02). `/$/metrics` has the `sparkles_embedding_*` series
per dataset label and index. Three counters give requests (retries included), inputs sent
and vectors written. `sparkles_embedding_failures_total` counts failures by kind: failed
batches (`transient`, `auth`, `refused`, `fatal`, `write`), inputs the provider refused
(`rejected`), and subjects whose text could not be read (`read`). Two gauges give the
backlog and the lag in commits behind the head. The datasets past
`--metrics-max-datasets` share `$other`, as in the other series. Their counters and
backlogs add up per index name, and the largest lag stands for them. The counters start
at zero when the dataset is opened, like those of the status. The store's
`embedding_metrics` returns them, and the library and router tests check them after an
outage, a rejected input and a caught-up worker.

**Chunking and token limits** (Phase 2, 2026-10-03). `EmbeddingConfig` gained
`chunking` (`size`, `overlap` and `unit`, characters or tokens) and `tokensPerMinute`.
`Chunking::split` cuts a text into windows of at most `size` characters that end after
whitespace where the second half of the window has some, and starts each next window
`overlap` characters back, moved forward to a word start within that stretch. Tokens
count as four characters each, for chunk sizes and for the rate limit, since a
tokenizer per model would be a large dependency and OpenAI's tokenizers average about
four characters of English text a token. At most 1024 chunks are taken from one text.

Each chunk becomes an input of its own, and so a vector of its own. §6 suggested a chunk
predicate, and averaging the chunks' vectors into one was the other choice. Keeping
each one fits the existing model: a subject already has one vector per literal, the
reconciliation already compares a subject's sorted inputs with its vectors, and vector
search already ranks a subject by its best vector and has `distinct:subject`. So a
search finds the passage that matches, where the mean of the chunks would blur a long
text into one point. The chunk's text is not stored, so a result names the subject but
not the chunk. Short texts give the same single input as before, so turning chunking on
re-embeds only the texts it splits.

The rate limit counts the characters of the inputs a batch sent, divides by four, and
holds the next batch for `60 × tokens / tokensPerMinute` seconds, or for the request
limit's wait when that is longer. `embeddings.rs` checks the chunk vectors of a long
label with an input prefix, a short label left whole, a search by the last chunk,
re-embedding when chunking is turned off, and the wait after a batch under a token
limit. A unit test checks the splitting, the overlap at word starts, hard cuts,
characters against bytes, tokens, and the validation.

**Not built.** The NixOS module has no vector settings, so it gained no embedding
options, and `--embedding-secret` goes through its `extraArgs`. The Similar page and the
MCP tool `similar_entities` do not search with text. A chunk's offsets are not stored
next to its vector.

**Incremental query sources** (R4 B3-3, 2026-12-07). The deviation above, a full pass
after every commit for a `query` source, is replaced by a static analysis of the query
in `crates/sparkles-core/src/vector/embed/scope.rs`. `QueryScope::of` parses the query
once when the index is configured. It records the footprint, which is the predicates
and graphs any pattern can match, and, when it can prove it, a locality: every solution
binds `?s`, and the solutions for one subject depend only on quads that hold the subject
in recorded positions per predicate. With `?g` selected from `GRAPH ?g`, a quad decides
the solutions of its own graph only.

* **Scheduling.** A commit that changes no quad in the footprint schedules nothing.
  With a locality, a commit inside the footprint queues the pairs of the nodes its quads
  name in the recorded positions, and the worker runs the query for each with `?s`
  bound. A changed quad of the index's predicate queues its own pair. A commit without a
  locality, one that names more than 1000 pairs, and a queue whose pairs from commits
  would grow past 1000 across commits schedule a full pass, which replaces the pairs
  commits queued. The limit also holds when a failed batch goes back to the queue. The
  pairs a full pass queues do not count toward it, so that an ordinary commit during a
  large initial embedding or `reembed` neither drops a pass's output nor starts the pass
  over. A running pass looks at its next 2000 pairs only once fewer than 2000 of the
  pairs it queued are waiting, which bounds its output. A pass that is due waits until
  the pairs the pass before it queued have drained, because its listing drops queued
  pairs as covered, and passes that each follow the one before would otherwise starve
  every batch.
* **Reading a pair's inputs.** The engine substitutes a bound variable into the query,
  which keeps the query's meaning only when the locality is proven. In another query it
  can remove the variable a `MINUS` shares or reach into a subquery that does not select
  `?s`. So the worker binds `?s` only for a query with a locality. For any other query a
  batch, and the check of a batch's inputs at write time, read their pairs from one run
  of the whole query, which streams from a cursor and keeps the rows of those pairs
  only. Before this change every batch of a query source bound `?s`, so a batch could
  write a vector for a row that `MINUS` removes. A batch and the check at write time
  reuse the locality analysis (`QueryScope`) made when the index was configured instead
  of analysing the query again, although each run of the query still parses it when it
  opens its cursor. The check at write time runs only when a commit since the batch was
  prepared changed a quad in the footprint, or for a predicate source a quad of its
  predicates or classes. A commit that names more than 1000 pairs still looks at the
  rest of its changes for a quad in the footprint, so that a batch out reads its inputs
  again. A commit of the worker marks the inputs it changes only for an index with a
  batch out, since any later batch is prepared from a snapshot that holds the commit.
* **What the analysis refuses.** The footprint is unknown, and every commit runs a full
  pass, for `SERVICE`, a property function or a predicate in an engine namespace, an
  unknown or volatile function (`NOW`, `RAND`, `UUID`, `STRUUID`, `BNODE` and the ARQ
  functions that `sparql::exprcache` treats as impure, the timezone ones included), a
  GeoSPARQL topological or metric property that query rewrite can derive, and a `GRAPH`
  pattern whose body does not match a quad of its own graph in every solution or holds
  another `GRAPH`. It is also unknown when `?s` or `?g` can hold a term no stored quad
  holds, from `VALUES`, `BIND`, an aggregate or a zero-length path to a constant, since
  a commit outside the footprint can intern that term. `MINUS` and a `GRAPH` pattern
  inside `EXISTS` or a subquery keep the footprint but have no locality, because binding
  `?s` can remove the variable `MINUS` shares, and the inner `GRAPH ?g` binds a graph of
  its own.
* **Applied commits.** Each queued pair keeps the oldest and the newest commit that
  dirtied it. `appliedSeq` waits for the oldest commit among the queued pairs, the batch
  out and a pending or running pass and its follow-up. A pass also records the newest
  commit it must read. A pass asked for while another runs from an older snapshot, a
  promotion of the queue while a pass runs, which can drop pairs the running pass has
  already looked at, and a promotion that comes while a pass lists its pairs from an
  older snapshot each leave a follow-up that starts when the running pass ends. A
  follow-up keeps the largest gap the requests it covers asked for, counted from the
  start of the pass it follows, so the passes of a query source stay a second apart.
  The running pass goes on, and no pair it cannot see is dropped. A pass that replaces the
  queue, `reembed` and a new configuration take over the oldest commit of the work they
  replace. A pass that starts drops the queued pairs that no commit after its snapshot
  dirtied and takes over their oldest commit, so that `appliedSeq` does not pass a
  commit whose pair the pass has not reconciled yet. A pass step that fails starts its
  pass again after the backoff instead of dropping it.
* **Failures.** A pair rejected for some inputs is tried again as soon as its inputs
  differ, including when it has none, so that a deleted and reinserted text is sent
  again after the provider recovers (§4.7).
* **Tests.** `scope.rs` unit tests cover local, wide and refused shapes, and
  `store/embed_tests.rs` compares the vectors after each kind of commit with a store that
  ran the same updates first and then embedded them in one full pass. It also checks
  `MINUS`, graphs and constant subjects that keep the full pass, the queue bound across
  commits, `appliedSeq` across a `reembed`, and a rejection that ends when its text is
  deleted and inserted again. It covers a promotion while a pass lists its pairs and the
  gap of the follow-up it leaves, a bulk commit after a queued change, commits during a
  pass larger than the backlog limit, passes that each follow the one before while
  their output drains, a commit past the pair limit that also changes a text, and the
  write-time check. `vector/embed/worker.rs` unit tests check the oldest
  commit of queued pairs and of passes, the follow-up pass, and the backlog limit on a
  promotion and on a failed batch.
* **Performance.** A query source no longer runs its query over the whole dataset after
  every commit. A commit outside the footprint costs a lookup per changed quad, and a
  subject-local commit runs the query once per pair it queues. A query without a
  locality runs the whole query once per batch, where it ran the query once per pair
  with `?s` bound before, which costs more on a large dataset with a small `batchSize`
  and is the price of correct results. The row collector keeps the texts of the batch's
  pairs only, since the rows of other pairs are dropped as they stream. That bounds
  what the collector retains, not the memory of the SPARQL executor, which an unbounded
  `ORDER BY` or a grouping can hold in full, nor the number of texts the rows of one
  pair give. A full pass of a query source holds every row's text while its query runs,
  because the rows of one pair can arrive anywhere in the stream. When the query ends it
  keeps only a hash and a count of each pair's inputs, about 40 bytes per pair with the
  map, so a pass held back by its output or by the provider's backoff holds no text.
  The tradeoff is that memory still grows with the number of pairs for the length of
  the pass. No measurement was taken against a hosted provider.

### Roadmap follow-ups (2026-10-12)

**Text queries in the UI and MCP, chunk offsets, NixOS settings** (item 41, Tier 4,
[ROADMAP](../ROADMAP.md)). *Not built* above lists the three.

* **Text in Similar and `similar_entities`.** `spk:vectorSearch` already takes a text as
  its query when the index embeds query text, through `embed_query_text` in
  `crates/sparkles-core/src/store/embed.rs`. The MCP tool's arguments
  (`similar_entities` in `crates/sparkles-mcp/src/mcp/search.rs`) accept only
  `entity` or `vector`, and its description still says "Exact nearest-neighbour
  search", which the HNSW indexes of F04 made out of date. The tool gains `text`, a
  third choice of exactly one, written into the search as a plain string literal, so
  the engine embeds it with the index's `queryPrefix` and cache. An index without
  query embedding answers the engine's `400`, which the tool maps to `no-vectors` with
  the hint to give an entity or a vector. `describe_schema` marks an embedding
  predicate whose index embeds text with `text=true`. The Similar page
  (`ui/src/routes/similar`) gains a third query mode, "Text", shown when the chosen
  index has an `embedding` object, and it puts the text into the generated SPARQL in
  the same way. Acceptance: with the mock endpoint, `similar_entities` with
  `{"predicate": …, "text": "brown fox"}` returns the subject whose label is "brown
  fox" first, and the Similar page does the same against the UI mock.
* **Chunk offsets.** A chunked text gives several vectors under the index's predicate,
  and *Chunking and token limits* above records that a result cannot say which passage
  matched. The worker knows each chunk's character range when `Chunking::split` cuts
  it. The embedding commit adds, for each chunk vector, an RDF 1.2 annotation on its
  triple: `spk:chunkStart` and `spk:chunkEnd` (character offsets, as `xsd:integer`) and
  `spk:chunkSource`, the source literal's predicate. A text left whole gets no
  annotation, so unchunked indexes do not grow. The reconciliation already replaces a
  subject's vectors when its inputs change and removes the annotations with them.
  `spk:vectorSearch` gains optional outputs for the three values, read through the
  reifier of the matched row, and `similar_entities` returns the passage cut from the
  current source literal. The record file and the inputs hash are unchanged, since the
  offsets follow from the inputs and the chunking configuration.
* **NixOS settings.** `nix/module.nix` has options for the model store (`models.dir`,
  `models.download`) from [F12](F12-local-embeddings.md), but none for
  `--vector-memory-mb`, `--embedding-secret` or `--no-embedding`, which go through
  `extraArgs`. The module gains `vector.memoryMB`, `embedding.enable` (mapped to
  `--no-embedding` when false) and `embedding.secrets`, an attribute set from a secret
  name to an environment variable or a file path, the file added to the unit's
  `LoadCredential` so that it is read from the systemd credentials directory. The
  module test checks the generated arguments and that a file secret is readable by the
  service user only through the credential.

#### Search depth workstream

These phases belong to [ROADMAP](../ROADMAP.md) item 464, the search depth workstream. Each phase gets its own numbered item when it is ready to start.

**Embedding record through backup, restore and clone.** Carry or rebuild each embedding index's reconciliation record so restored or cloned datasets do not re-embed. A restore repeats the whole embedding cost with a hosted provider. It depends on item 41.

**Tokenizer-exact chunking and token limits.** Use the model's tokenizer for chunk sizes and `tokensPerMinute`. Four characters per token can exceed model input limits. It depends on item 26.
