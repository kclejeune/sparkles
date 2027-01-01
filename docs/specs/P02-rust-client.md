# P02: A Rust client for Sparkles and other SPARQL servers

> **Status:** implemented
>
> **Phases:** One phase. The crate, its contract test, the tests against a server and a
> mock, and the CLI's shared credentials module shipped. The [Outcome](#outcome) lists
> what was left out.
>
> **User docs:** [Usage: Rust client](../USAGE.md#rust-client) ·
> [Features](../integrations/README.md#libraries-and-bindings) ·
> [Comparison with Jena](../COMPARISON.md)
>
> This is the design as written before implementation. The [Outcome](#outcome) section at
> the end records how it landed.

This spec draws on the Sparkles code and its API reference, the OpenAPI description of
[X03](X03-openapi-and-completions.md), the W3C SPARQL 1.1 Protocol, Graph Store HTTP
Protocol and Query Results formats, RFC 9110, RFC 7617, RFC 6750, RFC 8187 and the IETF
draft on RateLimit header fields. The public documentation of Apache Jena's
`RDFConnection` and `RDFLink` (Apache-2.0) and of Oxigraph's Rust API and pyoxigraph (MIT
OR Apache-2.0) served as prior art for the shape of the API. The documentation of
progenitor and openapi-generator informed the choice in §2. No code was copied from any
of them.

## 1. Summary, goals, non-goals

A Rust program that talks to a Sparkles server today has two choices. It can embed the
engine with the `sparkles` crate, which does not reach a remote server, or it can build
HTTP requests by hand with the API reference open. The command line has its own client
code in the server crate for `--server`, `rsparql` and `rupdate`, which other programs
cannot use. This spec adds `crates/sparkles-client`, a library that speaks the SPARQL
1.1 Protocol to any server and the Sparkles API to a Sparkles server.

**Goals**

1. **Any SPARQL server.** Queries, updates and the Graph Store Protocol work against
   Fuseki, QLever, Oxigraph, Wikidata and Sparkles. Nothing Sparkles-specific is sent to
   a plain endpoint.
2. **Streaming results as RDF terms.** SELECT results arrive as an asynchronous stream
   of `sparesults::QuerySolution`, CONSTRUCT and Graph Store reads as streams of
   `oxrdf::Triple` or `oxrdf::Quad`. Nothing is collected unless the caller asks.
3. **Writes with receipts.** Every write returns the commit it produced, from the
   `Sparkles-Commit` header and the receipt body ([CI](CI-commit-identity.md)), along
   with dry-run reports ([C15](C15-write-previews.md)).
4. **The Sparkles API's most used parts.** These are point-in-time reads with `?at=`
   ([F06](F06-snapshots-and-point-in-time.md)), stored queries by name
   ([C16](C16-stored-queries.md)), uploads, commits, datasets, tasks, backups, statistics
   and the schema report ([C02](C02-schema-discovery.md)).
5. **Authentication as the server accepts it.** The client sends HTTP Basic, API tokens,
   OIDC access tokens and the token saved by `sparkles auth login`
   ([C09](C09-dataset-access-control.md)).
6. **Retries and timeouts by default.** Requests are retried with backoff when the server says so, as
   `Retry-After` and the RateLimit fields of the rate limiter tell it to. A write is
   retried only when the server refused it before doing any work. Calls take a deadline
   and a cancellation token.
7. **Async first, with a blocking facade.** The core runs on tokio and reqwest. A
   `blocking` module wraps it for programs without a runtime.
8. **Light.** The crate depends on neither the server crate nor the engine. Every
   dependency is already in the workspace's lock file.

**Non-goals**

- Client-side SPARQL parsing. The client does not parse queries to find their form. It
  reads the form of the result from the response's media type.
- A generated client for all 174 operations. Operations outside goal 4 are reachable
  through a generic JSON call on the operation table (§4.2).
- The interactive logins of `sparkles auth login`. The client reads the saved token but
  does not run the browser or device-code flows.
- The MCP endpoint, the change feed's server-sent events and the web UI's session
  cookies.
- Multi-request transactions. Neither Sparkles nor the SPARQL Protocol has them (§5.6).
  They are outside the design of this spec, and [ROADMAP](../ROADMAP.md) item 465 plans
  interactive multi-request transactions over HTTP in the Roadmap follow-ups of
  [C15](C15-write-previews.md).

## 2. Generated or hand-written

X03 made the OpenAPI description usable by generators, so generation was the first
option.

| Approach | For | Against |
|---|---|---|
| progenitor | Generates an idiomatic async reqwest client at build time, with typed builders. | It reads OpenAPI 3.0 through the `openapiv3` crate. The Sparkles document is 3.1 and uses 3.1 features such as type arrays (`["integer", "null"]`) and `const`, so it would need a downgrade step. Its responses are JSON or opaque byte streams, so the SPARQL results would still need the code this spec describes. |
| openapi-generator's `rust` target | Mature, and its recent versions read 3.1 documents. | A Java tool at build time. It generates one model per schema and a function per operation, with no streaming. The 58 open admin schemas become untyped maps. Content negotiation across a dozen media types, which is most of the SPARQL API, becomes a string body. |
| **Hand-written, with the document as the contract** | The API follows Jena and Oxigraph rather than the route table. Results stream as RDF terms, and the code stays small. | Someone has to keep it in step with the server. |

The design takes the last row. The checked-in `docs/openapi.json` is the contract, and a
test in the client crate keeps the two in step:

1. The client builds every URL from an operation table (`routes.rs`). Each entry names
   the `operationId`, the method, the path template and the query parameters the client
   may send. A debug assertion refuses a parameter the entry does not list.
2. The test reads `docs/openapi.json` and checks each entry. The operation must exist
   with that method and path, and every parameter the client sends must be declared on
   it, in the same place (query or header).
3. For each typed response (`Commit`, `Receipt`, `Task`, `DatasetInfo`, `CommitList`,
   `ServerInfo`, `Whoami`), the test builds two JSON objects from the schema, one with the
   required members only and one with every member, and deserializes both. A required
   member the client misses, or a member whose type changed, fails the test.

A route renamed or removed on the server therefore fails the client's test as soon as
`mise run openapi` rewrites the checked-in copy, which the server's own test forces.

## 3. Crate and dependencies

```
crates/sparkles-client/
  Cargo.toml
  src/lib.rs           re-exports and the crate documentation
  src/client.rs        Client, ClientBuilder, authentication, sending and retries
  src/retry.rs         RetryPolicy, Retry-After and RateLimit parsing
  src/credentials.rs   the saved credentials of `sparkles auth login`
  src/endpoint.rs      Endpoint: the SPARQL Protocol and the Graph Store Protocol
  src/dataset.rs       Dataset: a Sparkles dataset's own operations
  src/admin.rs         server, datasets, tasks, backups, stats
  src/results.rs       QueryResults, Solutions, Triples, Quads
  src/body.rs          RdfBody and upload parts
  src/types.rs         Receipt, Commit, Task and the other typed bodies
  src/routes.rs        the operation table and the contract test
  src/blocking.rs      the blocking facade
```

Dependencies, all in the lock file already:

| Crate | Use |
|---|---|
| `reqwest` 0.13 without default features, with `rustls`, `stream` and `multipart` | HTTP |
| `tokio` (`rt`, `time`, `macros`, `fs`, and `rt-multi-thread` for `blocking`) | the runtime |
| `tokio-util` (`io`) | `StreamReader` over the response body, `CancellationToken` |
| `futures-util` | stream adapters |
| `oxrdf`, `oxrdfio` and `sparesults` with `async-tokio` | terms, RDF parsers and result parsers |
| `serde`, `serde_json`, `toml` | bodies and the credentials file |
| `thiserror`, `percent-encoding`, `httpdate`, `bytes` | errors, URLs, `Retry-After` dates |

Cargo features: `blocking` (on by default) adds the facade, and `gzip`, `zstd` and
`brotli` turn on reqwest's response decompression.

## 4. The API

### 4.1 Clients, endpoints and datasets

```rust
use sparkles_client::{Client, Endpoint, QueryResults};

// a Sparkles server
let client = Client::builder("https://sparql.example.org")
    .saved_credentials()           // the token of `sparkles auth login`
    .build()?;
let ds = client.dataset("library");

// any SPARQL endpoint
let wikidata = Endpoint::new("https://query.wikidata.org/sparql")?;
```

`Client` holds the HTTP client, the authentication, the retry policy and the server's
base URL. It is cheap to clone and safe to share between tasks. `Endpoint` is a set of
SPARQL Protocol URLs: a query URL, and optionally an update URL and a Graph Store URL.
`Endpoint::fuseki(base, name)` builds Fuseki's (`/name/sparql`, `/name/update`,
`/name/data`). A `Dataset` is an `Endpoint` with Sparkles' URLs (`/{ds}/sparql`,
`/{ds}/update`, `/{ds}/data`) and the dataset's own operations. It dereferences to its
`Endpoint`, so every protocol method works on both. Only a `Dataset` sends Sparkles
parameters such as `receipt=true`.

The names follow Jena's `RDFLink` where Sparkles has the same concept, in Rust's case.

| Jena `RDFLink` | Client | Returns |
|---|---|---|
| `query` | `query`, `query_with` | `QueryResults` |
| `querySelect` | `select` | `Solutions` |
| `queryAsk` | `ask` | `bool` |
| `queryConstruct` | `construct` | `Triples` |
| `update` | `update`, `update_with` | `Receipt` |
| `fetch(graph)` | `get_graph` | `Triples` |
| `fetchDataset` | `get_dataset` | `Quads` |
| `load(graph, file)` | `load` | `Receipt` |
| `put(graph, data)` | `put_graph` | `Receipt` |
| `delete(graph)` | `delete_graph` | `Receipt` |
| `loadDataset`, `putDataset` | `post_dataset`, `put_dataset` | `Receipt` |

### 4.2 Queries

`query` sends the query by GET when the URL stays under 2,000 bytes, and as a form POST
otherwise, as `rsparql` does. `QueryOptions` can force either. The `Accept` header asks for
SPARQL JSON results first, then XML and TSV, then N-Triples and Turtle for graphs. The
response's `Content-Type` decides the variant of `QueryResults`:

```rust
pub enum QueryResults {
    Solutions(Solutions),   // SELECT
    Boolean(bool),          // ASK
    Graph(Triples),         // CONSTRUCT, DESCRIBE
}
```

`Solutions` wraps sparesults' async parser over the response body. `next().await` returns
the next `QuerySolution`, `variables()` the projection, and `into_stream()` a
`futures::Stream`. `Triples` and `Quads` wrap oxrdfio's async parser in the same way.
`collect()` gathers the rest into a `Vec`. Each of them carries `ResponseMeta` with the
status, `Sparkles-Commit`, `Sparkles-Dataset-Id`, `Sparkles-Head`, `Sparkles-At`, the
`ETag`, the request id and the RateLimit fields.

`QueryOptions` sets `at` (an `At`: head, a commit, a time or a snapshot), the server's
`timeout`, `reasoning`, `default-graph-uri`, `named-graph-uri`, and the common options of
§4.6. `construct_quads` asks for N-Quads and TriG, for CONSTRUCT templates with `GRAPH`
([G06](G06-arq-query-extensions.md)).

Operations the client has no method for are reachable with
`client.call_json(operation_id, path_params, query_params, body)`, which looks the
operation up in the table of §2 and returns the JSON body.

### 4.3 Updates and receipts

```rust
let r = ds.update("INSERT DATA { <urn:a> <urn:p> 1 }").await?;
println!("commit {}", r.commit_seq.unwrap());
```

`Receipt` has the response status, `commit_seq` and `dataset_id` from the headers, and for
a `Dataset` the parsed receipt (`committed` and the `Commit`). It also keeps the whole JSON
body, which holds an update's statistics, a Graph Store write's counts or a dry run's
report. `UpdateOptions` and `WriteOptions` set a commit message (sent as an RFC 8187
extended value when it is not ASCII, as the CLI does), `dry_run`, `validate`, the server's
`timeout`, `using-graph-uri` and `using-named-graph-uri` for updates, and `If-Match` and
`If-None-Match` for Graph Store writes. A plain endpoint's update returns a `Receipt`
with the status and the body only.

### 4.4 The Graph Store Protocol and uploads

`Graph` names the target: `Graph::Default`, `Graph::Named(NamedNode)` or, for reads,
`Graph::Union`. Reads ask for N-Triples first, and for N-Quads when the whole dataset is
read. `ReadOptions` sets `at` and `If-None-Match`. A `304` gives an empty stream whose
meta says so.

Bodies are `RdfBody` values. `RdfBody::file(path)` takes the syntax from the file name and
sends `.gz`, `.zst` and `.br` files compressed with the matching `Content-Encoding`, as
`sparkles load --server` does. `RdfBody::bytes(data, format)` sends a buffer, and
`RdfBody::triples` and `RdfBody::quads` serialize terms as N-Triples or N-Quads. A file
is opened again for each attempt, so file bodies can be retried.

`Dataset::upload` sends a multipart request to `/{ds}/upload`, with RDF files and CSV
or TSV tables ([C05](C05-tabular-imports.md)), in one commit.

### 4.5 Sparkles operations

| Method | Operation |
|---|---|
| `Dataset::run_stored(name, params)` | `POST /{ds}/queries/{name}` with a JSON body, so numbers and booleans keep their types |
| `stored_queries`, `stored_query`, `put_stored_query`, `delete_stored_query` | `/$/queries/{ds}…` |
| `commits(options)`, `commit(ref)` | `/$/commits/{ds}` and `/$/commits/{ds}/{ref}`, typed |
| `info`, `stats(at)`, `schema(options)` | `/$/datasets/{ds}`, `/$/stats/{ds}`, `/$/schema/{ds}` |
| `backups()`, `backup_nquads()` | the dataset's backups in the repositories, and Fuseki's N-Quads backup task |
| `Client::server`, `ping`, `whoami` | `/$/server`, `/$/ping`, `/$/whoami` |
| `Client::datasets`, `create_dataset`, `delete_dataset` | `/$/datasets` |
| `Client::tasks`, `task`, `cancel_task`, `wait_for_task` | `/$/tasks`; `wait_for_task` polls until the task ends |
| `Client::backup_files`, `stats` | Fuseki's `/$/backups-list` and `/$/stats` |

`Commit`, `CommitList`, `Task`, `DatasetInfo`, `ServerInfo` and `Whoami` are typed. Each
keeps members it does not know in a map, so a newer server does not break an older
client. The schema report, statistics, stored queries and backups are
`serde_json::Value`, because their schemas are open in the description.

### 4.6 Errors, deadlines and cancellation

`Error` separates a non-2xx response (`Error::Status`, with the status, the server's
`error`, `code`, `detail`, `line`, `column` and request id), a transport failure, a
deadline, a cancellation, a malformed result, a result of the wrong form (`select` on an
ASK) and configuration mistakes.

Every options type has the common options: `deadline` (a client-side limit on the whole
call, including retries and reading the body), `cancel` (a `CancellationToken`), extra
headers, and `no_retry`. The server's `timeout` parameter is a separate option, since
it limits the work on the server. Dropping a future or a result stream closes the
connection, and Sparkles then cancels the query or the write
([C01](C01-observability-and-budgets.md)). A cancelled token does the same for a call
already in flight, including a stream being read.

### 4.7 Authentication

| Builder method | Sends |
|---|---|
| `basic_auth(user, password)` | `Authorization: Basic …` (RFC 7617). A token as the password works too. |
| `bearer_token(token)` | `Authorization: Bearer …` (RFC 6750), for API tokens and OIDC access tokens. |
| `token_source(source)` | A bearer token from a callback, asked again once after a `401`, for OIDC tokens that expire. |
| `saved_credentials()` | The token `sparkles auth login` saved for this server, with `SPARKLES_TOKEN` taking precedence. |

`Client::from_env()` takes the server from `SPARKLES_SERVER` or the file's default, as the
CLI's `--server` does. The file is `$XDG_CONFIG_HOME/sparkles/credentials.toml`, by
default `~/.config/sparkles/credentials.toml`. Servers are keyed by their normalized URL,
and the client normalizes the same way as the CLI.

Credentials are never sent over plain http to a host other than localhost unless the
builder allows it with `allow_insecure_http()`. The rule is the CLI's.

### 4.8 Retries

`RetryPolicy` defaults to three retries. A response is retried when it is one of these:

| Response | Safe requests | Writes |
|---|---|---|
| Connection refused, or failed before the request was sent | yes | yes |
| Other transport errors | yes | no |
| `429` | yes | yes (the rate limiter refuses before any work) |
| `503` with `Retry-After` | yes | yes (a concurrency cap or a restore refuses before any work) |
| `503` without it, `502`, `504` | yes | no (the write may have run) |

Safe requests are GET, HEAD, PUT and DELETE, and queries sent by POST. The delay is
`Retry-After` (seconds or an HTTP date) when present, else the `t` of the `RateLimit`
field when it reports no requests left, else exponential backoff from 250 ms with full
jitter, capped at 30 s. A `Retry-After` beyond `max_retry_after` (60 s by default) is not
waited for, and the error is returned. Neither is a delay that would pass the call's
deadline.

### 4.9 Blocking

`sparkles_client::blocking::Client` owns a tokio runtime with one worker thread and
mirrors the async API. Its `Solutions`, `Triples` and `Quads` are `Iterator`s. Like
reqwest's blocking client, it must not be used from inside an async runtime.

## 5. Behaviour details

### 5.1 Plain endpoints

An `Endpoint` built with `Endpoint::new` or `Client::endpoint` sends only protocol
parameters: `query`, `update`, `default-graph-uri`, `named-graph-uri`, `using-graph-uri`,
`using-named-graph-uri`, `graph` and `default`. Options that only Sparkles understands
(`at`, `dry_run`, `validate`, the commit message) are refused with a configuration error
on a plain endpoint, so they never get silently ignored.

### 5.2 Content types

Result media types are matched without parameters and case-insensitively, through
`QueryResultsFormat::from_media_type` and `RdfFormat::from_media_type`. CSV results
cannot be parsed back into terms, so the client never asks for them. A response in a
media type the client cannot parse is an error that names it.

### 5.3 URLs

The base URL may have a path (`https://host/sparkles`). Each path parameter, such as a
dataset name, is percent-encoded as one segment. Graphs are named by `?graph=`, never by
Fuseki's direct naming.

### 5.4 Commit messages

A message is sent as it is when it is ASCII and does not itself look like an extended
value, and as `UTF-8''` followed by its percent-encoding otherwise.

### 5.5 Rate limits

`ResponseMeta::rate_limit` exposes the `RateLimit` field's remaining requests and reset
time, so a caller can pace itself. The client does not delay requests ahead of time,
because it cannot tell which limit class the next request belongs to.

### 5.6 Transactions

Jena's remote connections are transactional only on the client side. Their `begin` and
`commit` take a local lock and send nothing. Sparkles has no multi-request transactions
either, and item 465 plans them in the Roadmap follow-ups of
[C15](C15-write-previews.md). The client offers the two guarantees the server does have:
- `Dataset::batch()` collects updates and `INSERT DATA`/`DELETE DATA` operations and
  sends them as one update request. The server runs one request as one commit, so the
  batch applies entirely or not at all.
- Graph Store writes take `If-Match` with an entity tag from an earlier read, which the
  server checks under the writer lock. Together they give optimistic concurrency per
  graph or dataset.

## 6. The command line

The CLI's `--server` commands and `rsparql` write response bodies to standard output as
they arrive, in whatever format the user asked for. They do not parse results. Moving
them onto the client would replace a few lines of reqwest calls with the same number of
client calls and change their error messages. The part that is duplicated, and that must
agree between the two, is the credentials file and the URL normalization that keys it. The
CLI should use the client's `credentials` module for both, and keep its own request
code.

## 7. Testing

- **Contract.** The test of §2 against `docs/openapi.json`.
- **Against a server.** `crates/sparkles-server/tests/integration/rust_client.rs` starts `sparkles
  serve` on a port in 5540–5559, as `cli_tools.rs` does, and runs the acceptance
  examples below through the async API and the blocking facade. It lives in the server
  crate because that is where the binary is built. The client crate is only a
  dev-dependency there.
- **Retries.** Tests in the client crate run a small axum server that answers `429`,
  `503` with and without `Retry-After`, and `502`, and count the attempts it receives. They
  check that writes are not retried where §4.8 says not to, that a long `Retry-After`
  ends the retries, that a deadline stops the backoff, and that a cancelled token stops a
  stream.
- **Units.** URL normalization against the CLI's cases, the credentials file, the
  `Retry-After` and `RateLimit` parsers, and the commit-message encoding.

## 8. Acceptance examples

- **A1.** `ds.update("INSERT DATA {…}")` returns a `Receipt` whose `commit_seq` is the
  server's next commit and whose `commit.inserted` is the number of triples inserted.
- **A2.** `ds.select("SELECT ?s ?o {…}")` streams `QuerySolution`s whose terms are
  `oxrdf` terms equal to the inserted ones, including a language-tagged literal and a
  typed literal.
- **A3.** `ds.ask("ASK {…}")` is `true`, and `ds.select` on an ASK is
  `Error::UnexpectedResults`.
- **A4.** `ds.construct("CONSTRUCT WHERE {…}")` streams the triples.
- **A5.** After a second update, a query with `at(At::Commit(n))` sees the state of the
  first commit, and `meta().at` is `commit:n`.
- **A6.** `put_graph`, `get_graph`, `post_graph` and `delete_graph` round-trip a named
  graph. A `put_graph` with `If-Match` set to a stale entity tag fails with status `412`
  and code `precondition-failed`.
- **A7.** A stored query saved with `put_stored_query` runs by name with a typed
  parameter, and `meta().query_version` is set.
- **A8.** `client.datasets()` lists the dataset, `create_dataset` and `delete_dataset`
  work, `backup_nquads` returns a task, and `wait_for_task` sees it finish.
- **A9.** Against a server with an auth configuration, a call without credentials fails
  with status `401`, the same call with `bearer_token` succeeds, and `whoami` names the
  token's owner.
- **A10.** `Endpoint::new(".../ds/sparql")` with a separate update URL, used as a plain
  endpoint, queries and updates the server without sending any Sparkles parameter.
- **A11.** The mock answers `429` with `Retry-After: 1` twice and then `200`. The query
  succeeds after three attempts and about two seconds. An update against `502` is
  attempted once.
- **A12.** The blocking facade runs A1 to A4 from a plain `#[test]`.

## 9. Sources

- W3C SPARQL 1.1 Protocol, SPARQL 1.1 Graph Store HTTP Protocol, and SPARQL 1.1 Query
  Results JSON, XML, CSV and TSV Formats.
- RFC 9110 (HTTP semantics, `Retry-After`, conditional requests), RFC 7617 (Basic),
  RFC 6750 (Bearer), RFC 8187 (extended header values), and
  draft-ietf-httpapi-ratelimit-headers.
- The OpenAPI Specification 3.1.1, and `docs/openapi.json` (X03).
- Apache Jena's documentation of `RDFConnection` and `RDFLink` (Apache-2.0), for the
  operations and their names.
- Oxigraph's Rust API documentation and pyoxigraph's documentation (MIT OR Apache-2.0),
  for `QueryResults` and streaming solutions.
- The documentation of progenitor (MPL-2.0) and openapi-generator (Apache-2.0), for §2.
- The docs.rs documentation of reqwest, tokio, tokio-util, sparesults and oxrdfio.
- The Sparkles code (`crates/sparkles-runtime/src/remote/`, `src/tools/endpoint.rs`) and
  `docs/API.md`.

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [`P02-rust-client.md`](P02-rust-client.md), written on 2026-10-02
  independently from:
  - the Sparkles code and `docs/API.md`, and the OpenAPI description of X03
    (`docs/openapi.json`);
  - the W3C SPARQL 1.1 Protocol, Graph Store HTTP Protocol and Query Results formats;
  - RFC 9110, RFC 7617, RFC 6750, RFC 8187 and draft-ietf-httpapi-ratelimit-headers;
  - Apache Jena's documentation of `RDFConnection` and `RDFLink` (Apache-2.0), read for
    the operations and their names;
  - Oxigraph's Rust API documentation and pyoxigraph's documentation (MIT OR
    Apache-2.0), read for `QueryResults` and streaming solutions;
  - the documentation of progenitor (MPL-2.0) and openapi-generator (Apache-2.0), read to
    decide against generating the client;
  - the docs.rs documentation of reqwest, tokio, tokio-util, sparesults and oxrdfio.
- **Implementation** (2026-10-02): from the spec and the Sparkles code. No code was
  copied from Jena, Oxigraph or a generator. The URL normalization and the credentials
  file moved from the server crate into the client, which the CLI now uses.
  - **Dependencies:** none new to the lock file. The crate uses `reqwest` 0.13.5 (MIT OR
    Apache-2.0) with its `stream` and `multipart` features newly enabled, which bring in
    `mime_guess` 2.0.5 (MIT), already in the tree. It also uses `tokio` 1.53.1 (MIT),
    `tokio-util` 0.7.19 (MIT), `futures-util` 0.3.34 (MIT OR Apache-2.0), `httpdate`
    1.0.3 (MIT OR Apache-2.0), `toml` 1.1.6 (MIT OR Apache-2.0), and `oxrdfio` and
    `sparesults` (MIT OR Apache-2.0) with their `async-tokio` features newly enabled.
    The `sparkles` binary links the client through the server's `auth` feature, and
    `THIRD_PARTY_LICENSES.md` did not change.
  - **Test only:** `axum` 0.8.9 (MIT) for the mock server of the retry tests, already a
    dependency of the server.
- **Rejected** (spec §2 and §6):
  - a client generated by progenitor, which reads OpenAPI 3.0 only;
  - a client generated by openapi-generator, which cannot stream results;
  - moving the CLI's `--server`, `rsparql` and `rupdate` requests onto the client.

## Outcome

**Delivered.** The crate landed on 2026-10-02 as `crates/sparkles-client`, with the
layout of §3.
- `Client`, `ClientBuilder`, `Endpoint` and `Dataset` cover the methods of §4.1 to §4.5.
  `UpdateBatch` is §5.6's batch. `blocking` mirrors the async API with iterators.
- `routes.rs` holds the 31 operations the client calls. Three tests read
  `docs/openapi.json`. The first checks each operation's method, path, query parameters,
  headers and body media types. The second deserializes the typed bodies from the
  required and the full members of their schemas. The third checks that each typed
  operation answers the schema the client reads.
- The CLI reads and writes the credentials file through `sparkles_client::credentials`.
  The server crate's `auth` feature depends on the client without its blocking facade.
  Remote `load` and `patch` now use `Dataset::load_with` for RDF documents,
  multipart uploads and RDF Patch. The same checked receipts and transport
  apply to file, byte, reader and term inputs. One-shot inputs require explicit
  bounded staging for replay. The CLI retains table conversion, compression
  detection and legacy server preflight. Other remote commands keep their
  own request code.
- `scripts/lint-features.sh` lints the crate without default features.
- No new crate entered the lock file. The client turns on reqwest's `stream` and
  `multipart` features and the `async-tokio` features of oxrdfio and sparesults. The
  binary's license notices are unchanged.

**Deviations and decisions.**
- `QueryResults::Boolean` carries the response's metadata, like the other variants, so
  that an ASK's commit header is not lost.
- The contract test found that `GET /$/commits/{ds}/{ref}` answers a `CommitResponse`,
  which wraps the commit with the dataset's name and id. `Dataset::commit` unwraps it.
  The third test was added after this, so that a typed method cannot read the wrong
  schema again.
- `call_json` takes a method and a path instead of an `operationId`. The operation
  table lists only the operations the client has methods for, so an id lookup would
  have reached nothing new. Calls made this way get the client's authentication, retries
  and errors, but the contract test does not cover them.
- `Dataset::schema` takes only `at`. The report's other parameters are reachable through
  `call_json`.
- The `timeout` option is allowed on plain endpoints, because Fuseki reads the same
  parameter. `at`, `reasoning`, `dry_run`, `validate` and the commit message are refused
  there with `Error::Config`.
- The blocking runtime has one worker thread rather than a current-thread scheduler, so
  that pooled connections keep being driven between calls and several threads can share
  one blocking client.
- Basic credentials are encoded by a small Base64 function in the crate, which saves a
  dependency.
- With authentication on, an anonymous caller gets `401` on a dataset and a signed-in
  caller without access gets `404`, as C09 specifies. A9 was written for the first case.
  A static token from the configuration file has no owner, so A9 checks that `whoami`
  reports a token principal with the token's grant instead.

**Tests.**
- 19 unit tests cover the contract (§2), URL normalization with the CLI's cases, the
  credentials file, the `Retry-After` and `RateLimit` parsers, the retry rules, backoff
  bounds, commit messages, path encoding, file name syntaxes, N-Triples bodies, batches,
  dataset URLs, and the refusals on plain endpoints and plain http.
- `tests/retries.rs` runs A11 and the other rules of §4.8 against an axum mock on a port
  in 5550–5559, together with deadlines and cancellation of a stalled result stream and
  the token refresh after a `401`.
- `crates/sparkles-server/tests/integration/rust_client.rs` runs A1 to A10 through the async API
  against `sparkles serve` on a port in 5540–5544, and A9 and A12 through the blocking
  facade against a server with an auth configuration on a port in 5545–5549.
- `tests/cli_auth.rs` passes unchanged with the shared credentials module.

**Measurements.** None were taken. The client adds no work beyond reqwest's and the
parsers'. The machine was shared with other builds at landing, so a throughput figure
would have reflected that load rather than the client.

**Not built.**
- Proactive pacing from the `RateLimit` field (§5.5). It was added later and is recorded
  below.
- `Client::from_env` and `saved_credentials` are not covered by an integration test,
  because they read process-wide environment variables. The file format is tested.
- The original schema, statistics, stored-query and backup methods retain their
  `serde_json::Value` signatures. Typed counterparts are recorded below.
- The original landing left change feeds, diffs, snapshots, clones, search, reasoning
  and validation reachable through `call_json`. Later typed reads are recorded below.

### Typed administration models

The first item 47 tranche adds `*_typed` counterparts to the eight existing JSON
administration methods in both async and blocking clients. They expose
`SchemaSummary`, `DatasetStats`, `FusekiStats`, `StoredQuery`, `StoredQueryList`,
`BackupList` and `BackupFiles` through `sparkles_client::admin_types`. Existing method
signatures and `call_json` remain unchanged. The routes already have operation entries,
and their typed response schemas join the existing contract checks.

`mise run client:types` generates checked-in response models from the selected
OpenAPI schemas and their references. The generator has no build-time role. It retains
unknown members, leaves open objects as JSON maps and treats enum strings as extensible.
Nullable fields use `Option`, and optional fields are omitted during serialization
when absent. Integer fields use `i128` to retain signed and unsigned 64-bit JSON
integers. `BackupList` keeps both OpenAPI alternatives and tries the more specific
dataset listing first. Generated models represent shapes rather than enforce schema
bounds, enum choices or string formats.

The generator checks unsupported shapes and naming collisions. Its selected-schema
digest makes contract changes visible even when they do not alter a Rust field type.
The local gate checks regeneration and generator edge cases, and the client contract
suite checks the generated file, required and full schema samples and route mappings.
HTTP fixtures cover all eight calls in async and blocking form, encoded paths, point-in-time
parameters, JSON schema negotiation, stored-query bodies, malformed responses,
unknown members, nullable backup metadata, list alternatives and integer boundaries.
These fixtures need no credentials or server executable.

The added methods and public types extend the Rust client API. They do not change HTTP
or CLI contracts. Item 60's independent HTTP and CLI compatibility work does not freeze
these new Rust signatures. Rust library compatibility remains under its library phase.
No performance claim or benchmark result accompanies this tranche.

The sections below describe the remaining typed administration methods, opt-in pacing and
isolated credential integration tests of item 47.

### Typed retained-history reads

Item 47 adds five typed history reads to both async and blocking clients. `snapshots`
and `snapshot` return the retained snapshot list and one named snapshot. `branches`
and `branch` return branch metadata. `diff` reads the server's bounded JSON diff.
`HistoryOptions` carries deadlines and cancellation for metadata reads, and
`DiffOptions` selects retained states, branches, graph and term filters, limits and
class grouping. A union graph filter is refused before dispatch.

The existing generic and JSON methods keep their signatures. These reads do not add
RDF Patch streaming or change-feed streaming.
Generated response models retain unknown members and lossless JSON integers. Required
nullable fields must be present, including an explicit null. This keeps a diff group's
literal and IRI alternatives distinct from its nullable class alternative. Dot-only
snapshot and branch path segments are refused rather than normalized to another URL.

Independent HTTP fixtures cover both client forms, exact query parameters, retained
selectors, encoded path segments, required-nullable alternatives, unknown members,
integer boundaries, cancellation and deadlines. The default client suite passed 35
unit and integration tests plus two doctests. Without default features, 33 tests and
one doctest passed. These are correctness results and make no performance claim.

### Typed snapshot and branch mutations

Both client forms create and delete snapshots and branches with generated request and
response models. `SnapshotRequest` and `BranchCreate` carry the request bodies.
`HistoryOptions` supplies per-call controls, and `BranchDeleteOptions` adds the `force`
and `reparent` query flags independently of those controls. The generated scalar unions
preserve boolean or string values and string or integer values without coercion.

The methods use the existing path segment escaping and retry policy. A successful delete
returns unit for HTTP 204, while a missing resource retains the server's 404 error.
POST requests do not gain retries for ambiguous write outcomes. Independent HTTP fixtures
cover both client forms, request bodies, options, encoded paths, cancellation, deadlines
and error responses. The client suite passed 40 tests and two doctests with default
features, and 37 tests and one doctest without default features. Strict Clippy passed
for both profiles. These are correctness results and make no performance claim.

### Typed operations and rate limits

Both client forms gain typed methods for change feeds, clones, branch settings, merges,
cherry-picks and reverts, text and entity search, text and vector indexes, reasoning,
SHACL and ShEx validation, the write-time guard, settings, quotas and compaction. The
methods take one options argument instead of a second `_with` form. `AdminOptions` carries
the call controls of the methods without selectors.

- Merges, cherry-picks and reverts have an `_async` form that sends
  `Prefer: respond-async` and returns the task. The typed forms refuse `dry_run`, because
  a write preview answers another document.
- `reasoning_status` and the automatic reasoning calls return `None` when the server
  answers `"reasoning": null`, which the OpenAPI schema does not describe.
- SHACL reports have a hand-written model, since the description leaves them an open
  object.
- Validation, explanations, `link_entities` and `recall` are reads sent by POST and are
  retried as reads.
- The generator also handles recursive models, tuples, array references, `Default` for
  models without required members and constructors for selected request models.
- The new contract entry for `deleteBranch` lists `releaseHolds`. The option's method sent
  the parameter without it, which failed a debug assertion.

`ClientBuilder::rate_limit` takes a `RateLimitPolicy` in place of the planned `pace(true)`.
It holds the retry count after a `429`, the cap on a call's total wait and the switch for
pacing. The pacer learns which limits apply to a method and path from its last answer,
because the client cannot derive the limit class. Sparkles' reset time says when a limit is
full again, so the pacer computes the time of the next request from the quota and window of
`RateLimit-Policy` and waits for the reset only when that field is absent. The fields do
not carry the burst, so once the reported requests are spent the pacer sends one per
refill interval, or per second without a quota, until an answer reports what is left. The
interval runs from the last request and a reset does not shorten it, because the server
rounds the reset to seconds. It counts the requests sent since the last answer instead of
those in flight, so a long query does not occupy a place twice. It keeps at most 16 limits
of a route, and its tables are cleared at 1,024 entries.

The limiter's `429` carries no `writeOutcome`. A client with the policy accepts it as proof
that the write was not started, but only from a Sparkles operation and only in its exact
form. The body has a nonempty `error`, the reason `rate` with the class the server charges
the operation to or `failures` with `preauth`, `retryAfterSeconds` of at least 1 and equal
to the one `Retry-After` header, at most a `requestId` beside them and no other member.
A stored run accepts the class `query` or `update`, because the server runs stored updates
through the same operation and charges each run by its kind. For the same reason a stored
run is a write under every retry rule. Everything else keeps the rule of §4.8. A `401` no
longer refreshes the token of a call that must not be repeated.

In unions the generator orders alternatives by their required members through references
and checks string discriminators, so a named ShEx shape reads as a term and only `start`
as the start shape.

HTTP fixtures cover the requests and models of the new methods, retry delays, both caps,
deadlines, cancellation, writes and pacing. The contract tests cover the new operations,
request bodies and models. No performance claim accompanies this change.

### Typed jobs, reports, requests and event streams

These methods complete item 47. Both client forms have them, and the contract tests check
their operations and models against the OpenAPI description.

- **Durable jobs:** submission, listing, cancellation, retry and recovery of runs, worker
  leases with claim, renewal, publication and failure, deliveries and recurring jobs. A
  claimed payload is any JSON value, because the server stores `null` for a submission
  without one.
- **GraphRAG reports:** status, builds, refreshes, confirmation, migration, communities,
  memberships and report reviews.
- **Change and merge requests:** listing, creation, updates, reviews, merge previews and
  merges.
- **History retention:** reading and replacing the retention settings.
- **Change feed streams:** `changes_stream` follows the feed as server-sent events, and
  `changes_patch` reads a page as RDF Patches. A stream holds at most 64 MiB for one event
  and ends with an error beyond that.
- **Ontology typeahead:** `search_with` takes per-call controls, so a newer search can cancel
  a stale one. Cancellation applies to the client and not to work the server has started.

Mock-server tests cover each route. They also cover servers and tokens from the environment,
saved logins, a login file that others can read, and the opt-in rate limit policy for HTTP
dates, bursts and cancelled holds. No performance claim accompanies this change.

### Scope changes

**Multi-request transactions.** The non-goal in §1 and the description in §5.6 stated that Sparkles has no multi-request transactions. Interactive multi-request transactions over HTTP are now planned under [ROADMAP](../ROADMAP.md) item 465 in the Roadmap follow-ups of [C15](C15-write-previews.md).

### Roadmap follow-ups (2026-10-12)

**Typed admin calls, rate-limit pacing and credential tests** (item 47, delivered).

* **Delivered scope.** `routes.rs` holds the operations the client calls. The original
  `Client::stats` and `backup_files` and `Dataset::stats`, `schema`, `backups`,
  `stored_queries`, `stored_query` and `put_stored_query` retain their JSON signatures.
  Their additive `*_typed` counterparts cover the first group of generated models.
  Typed snapshot and branch reads and mutations and bounded JSON diffs are also available.
  The typed operations and rate limits above close the change feed, clone, merge, search,
  reasoning, validation and settings routes and the pacing. The
  [typed jobs, reports, requests and event streams](#typed-jobs-reports-requests-and-event-streams)
  cover the remaining routes, and `from_env` and `saved_credentials` have integration tests.
* **Typed bodies.** The OpenAPI description now names every admin body (X03's Phase 2
  left no open object), so the types can be generated from it rather than written by
  hand. A build-time step is rejected because it would make `docs/openapi.json` a build
  input of the crate. Instead `mise run client:types` writes `src/types/generated.rs`
  from the schemas the client uses, and the existing contract test fails when the
  checked-in file differs. Each new method gets an entry in `routes.rs`, so the first
  contract test covers it. The order follows use: `SchemaSummary`, statistics, stored
  queries and backups first, then the change feed (`ChangeFeed`, streamed as the result
  stream is), diffs, snapshots, clones, branches and merges, `TextHits`, reasoning and
  validation status, then settings. `call_json` stays for routes without a method.
* **Credential tests.** `from_env` reads `SPARKLES_SERVER`, `SPARKLES_TOKEN` and the
  credentials file. `tests/integration/credentials.rs` runs each case in a child process, so
  environment variables cannot race other tests. Planned cases: a token from the environment, a saved login for the URL, the
  environment taking precedence, a missing file, and a file with the wrong permissions,
  each against a `sparkles serve` with an auth configuration.
