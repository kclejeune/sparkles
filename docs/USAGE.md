---
description: Operational reference for the Sparkles server, CLI tools, embedded libraries, MCP agent workflows and Docker, NixOS and Helm deployments.
---

# Usage

Use this reference to look up command syntax, server options and library calls.
For a first run, [Quick start](get-started/quick-start.md) walks through creating a dataset, uploading RDF, and running a query over HTTP.
For an existing database, check which process owns it before running a command. Use [HTTP](API.md) while a server holds the directory.
Use [local commands](#command-line-tools) or an [embedded library](#embedded-libraries-and-clients)
when the application owns it.

Sparkles 0.1.1-rc.3 ships a versioned on-disk format and versioned
HTTP, CLI, and language-binding interfaces. Readers verify format versions and refuse
unknown versions cleanly. Take a backup or snapshot before upgrading across minor `0.x`
versions, inspect the installed build with `sparkles tools version`, and
[test restores separately](deploy/backup-and-replication.md).

## Quick navigation

| Task | Start here | Check the result |
|---|---|---|
| Start a service | [Run the server](#running-the-server) and [set limits](#serve-options). | [Check readiness](#endpoints-and-operations) for the named dataset. |
| Grant access | Choose [network exposure](#network-exposure), [TLS](#tls) and [graph grants](#restricting-users-to-some-graphs). | Compare [what each caller sees](deploy/access-control.md). |
| Import or change data | [Load and query RDF](#load-and-query-rdf) or [preview an update](#previewing-a-write). | Inspect the [commit log and changes](#reading-a-past-state). |
| Investigate a revision | [Read a snapshot](#reading-a-past-state) or [create a branch](#branches-and-merges). | [Compare commits visually](#commit-diffs-on-the-graph) or [follow changes](#track-a-resource-across-commits). |
| Work with an ontology | [Inspect and classify](#inspect-and-classify-an-ontology) or [derive facts](#materialize-and-check-inferences). | [Validate the data](#validating-with-shacl-and-shex) or [inspect an inference](#why-is-this-inferred). |
| Recover a database | [Capture a backup](#backup-repositories) and [restore a separate copy](deploy/backup-and-replication.md). | [Check integrity](#checking-a-database) before [upgrading](#upgrading-databases). |
| Connect an application | Choose an [embedded library or HTTP client](#embedded-libraries-and-clients). | Check [when a result is complete](#incremental-query-execution). |
| Connect an agent | Choose [stdio](#mcp-server-llm-agents) or [HTTP](#over-http) and [select tools](#selecting-mcp-tools). | Check [memory grants](#agent-memory-grants) before enabling writes. |

### Full section index

| Topic | Sections |
|---|---|
| Server administration | [Fuseki clients](#fuseki-and-jena-clients), [migration](#migrating-from-fuseki), [triple protections](#hiding-some-triples-from-some-users), [outbound requests](#outbound-requests-service-and-load), [memory and caches](#memory-and-caches), [notifications](#sending-notifications) and [durable jobs](#running-durable-jobs). |
| Data tools | [CLI commands](#command-line-tools), [CSV and TSV](#loading-csv-and-tsv), [RDF mappings](#mappings-r2rml-rml-and-yarrrml), [catalog sources](#resource-catalog-commands), [file tools](#file-tools), [formatting](#formatting), [linting](#linting) and [exit status](#cli-exit-status). |
| Query interfaces | [Stored queries](#stored-queries), [incremental views](#incremental-views), [DESCRIBE](#describe-modes), [aggregate errors](#aggregate-errors), [GraphQL](#graphql), [Cypher](#cypher), [Neo4j drivers](#neo4j-drivers-over-bolt) and [linked data](#publishing-linked-data). |
| Storage | [Exports](#export-and-clone-a-database), [compaction](#automatic-compaction), [replication](#replication), [backups](#backup-repositories), [encryption](#encrypted-repositories), [integrity](#checking-a-database) and [migration](#upgrading-databases). |
| Graph analysis | [Paths](#finding-paths), [algorithms](#graph-algorithms), [embeddings on write](#embeddings-computed-on-write) and [local models](#local-embedding-models). |
| Explore | [Overview](#the-explore-overview), [map](#arcs-on-the-map), [facets](#facets-and-use-in-query), [embedding map](#the-embedding-map), [patterns](#the-pattern-pane), [lenses](#lenses-on-the-graph), [validation](#the-validation-overlay), [editing forms](#editing-forms) and [time slider](#the-time-slider). |
| Agents and models | [MCP](#mcp-server-llm-agents), [OAuth](#connecting-with-oauth), [memory](#agent-memory), [transcripts](#session-transcripts), [document ingestion](#ingesting-documents-in-the-server), [Ask](#asking-questions-with-a-model), [model settings](#changing-models-and-keys-at-runtime) and [GraphRAG](#community-reports-graphrag). |
| Embedded libraries and clients | [Rust](#embedding-the-library), [Python](#python), [Jena](#jvm-apache-jena), [JavaScript and TypeScript](#javascript-and-typescript) and [Rust HTTP](#rust-client). |
| Deployment | [Docker](#docker), [Compose](#compose-profiles), [Kubernetes](#kubernetes-helm), [NixOS](#deploying-on-nixos) and [Home Manager](#home-manager). |

See [source builds and testing](DEVELOPMENT.md#building-from-source) for development
and [architecture](reference/architecture/overview.md) for the engine design.

## Running the server

Linux is the primary production server platform. The CLI also supports macOS for
local administration, imports, queries and encrypted backup operations.
Linux HTTP clients use the system CA store when available. The server and CLI
also start on [minimal images without a CA store](#images-and-variants).

```sh
sparkles serve --data-dir ./data --port 3030   # UI at http://localhost:3030/ui/
```

Set `--port 0` to let the operating system choose the TCP port. The server logs the
bound address on stderr during startup when INFO logging is enabled. Use `/api/v1/server/ready` to check when the
datasets are open.

The server and CLI use the [mimalloc](https://github.com/microsoft/mimalloc) allocator,
through the default `mimalloc` Cargo feature of `sparkles-server`. A build with
`--no-default-features --features reasoning,shacl` uses the system allocator and
`malloc_trim` instead. `sparkles serve` returns free heap memory to the operating system
once no request has been active for one second. While requests run, mimalloc returns pages
about 250 ms after they are freed instead of its default of one second, which holds less
memory resident and faults more pages back in. `sparkles graph reason run` and
`sparkles graph reason export` return them at once. `MIMALLOC_PURGE_DELAY` sets another delay in
milliseconds.

The `sparkles` library leaves the allocator to the application that embeds it. The Python
extension, the JVM library and the Node.js addon use mimalloc for their own allocations by
default.

The binary includes EPSG-derived definitions of projected coordinate reference systems
through the default `geo-epsg` feature of `sparkles-server` (via `crs-definitions`), so
GeoSPARQL literals can name codes such as `EPSG:27700` without a `--geo-crs` file.

The underlying EPSG Dataset belongs to IOGP under the
[EPSG terms of use](https://epsg.org/terms-of-use.html), included in
`THIRD_PARTY_LICENSES.md`. Those terms permit free use and redistribution, forbid selling
the data, require passing the terms to recipients, and forbid presenting modified data as
EPSG data. Build without `geo-epsg` to omit the definitions.

```sh
cargo build --release -p sparkles-server --no-default-features \
  --features reasoning,shacl,shex,mimalloc,text,geo,otel,auth,mcp,backup,fmt,tls
```

The `sparkles` library and the Python package do not include the definitions.
[API.md](API.md#epsg-codes) describes which codes resolve and how accurate their datum
shifts are.

### Network exposure

`serve` listens on `127.0.0.1` by default. It refuses to start on a non-loopback `--host`,
such as `0.0.0.0`, without `--auth-config`, because without authentication every caller
may read, write and administer every dataset. `--allow-open-network` (or
`SPARKLES_ALLOW_OPEN_NETWORK=1`) serves it open anyway and logs a warning. A network
listener without request rate limits (`query`, `update` or `admin`) also logs a warning,
with or without auth.

An authenticating reverse proxy in front does not make an open backend safe. Bind the
backend to loopback or a Unix socket (`--unix-socket`), or firewall it, so that nothing
can bypass the proxy.

A server without `--auth-config` also guards against web pages that its operator opens:

* It answers only requests whose `Host` is an IP address, `localhost` or `*.localhost`,
  `--host`, or a `--public-host` name. Anything else gets `421`. This stops a page that
  rebinds its own DNS name to the server.
* It refuses unsafe requests, and anything that writes or administers, when they come
  from another site. It decides by `Origin` and `Sec-Fetch-Site`, and answers
  `403 cross-origin request refused`.
* It sends no CORS headers unless `--cors-origin` names an origin.

These checks do not affect the UI that the server itself serves, the CLI, or other
non-browser clients. Behind a reverse proxy, pass the name that clients use to reach the
proxy with `--public-host`. The NixOS module does this for its nginx virtual host.
The host check also applies to trusted proxy headers from loopback or a Unix
socket with authentication enabled. Each `--cors-origin` adds a browser origin
to the configured list. On a server without authentication, an allowed origin
has the same unrestricted access as a local caller.

Every response carries `X-Content-Type-Options: nosniff` and `X-Frame-Options: DENY`.
The UI's pages have a Content Security Policy that forbids framing and allows scripts
only from the UI itself, with its inline start-up scripts allowed by hash. Their
`script-src` also has `'wasm-unsafe-eval'` so the page can compile the formatter's
WebAssembly module. That permits WebAssembly compilation only, not JavaScript's `eval`.
API responses have `Content-Security-Policy: default-src 'none'; frame-ancestors 'none'`.

### Limits that are off by default

Several limits are off or generous by default on purpose, so that a server on a laptop
or behind trusted callers never refuses a large but legitimate request. A server that
untrusted callers can reach should set them:

* `--max-export-mb` is `0`, so a Graph Store GET may export a whole dataset of any size.
  The query budgets do not apply to it.
* `--update-timeout` is `0`, so an update without a `timeout` parameter runs until it
  finishes. `--max-timeout` only caps the timeout that a request asks for.
* `--max-dataset-mb` is `0`, so a persistent dataset has no storage quota. Only the
  free-disk reserve (`--min-free-disk-mb`) stops writes.
* `--max-decompressed-mb` is `65536` (64 GiB), the most that a request body or an RDF
  source may decompress to.
* `--rate-limit` is off without `--auth-config`. With it, the default limits only
  authentication failures per address (`preauth`), and queries, updates and admin
  requests have no limit.

The [`serve` options](#serve-options) table describes the flags, and
[API.md](API.md#compression) describes `--max-decompressed-mb`.

### TLS

Most deployments terminate TLS at a reverse proxy, such as the nginx virtual host of the
NixOS module, and keep the server on loopback or a Unix socket. When nothing sits in
front of it, the server can serve HTTPS itself:

```sh
sparkles serve --host 0.0.0.0 --port 443 --auth-config /etc/sparkles/auth.toml \
  --tls-cert /etc/sparkles/fullchain.pem --tls-key /etc/sparkles/key.pem --mount wiki=db/wiki
```

`--tls-cert` is a PEM file with the server's certificate first and its intermediates
after it. `--tls-key` is its PEM private key (PKCS#8, PKCS#1 or SEC1). The server checks
that the key fits the certificate before it binds. It speaks TLS 1.3 with AES-256-GCM and
a post-quantum key exchange by default, and [TLS profiles](#tls-profiles) select other
cryptography. Clients choose HTTP/2 or HTTP/1.1 through ALPN. Plain HTTP on the same port
gets no answer.

The server reads both files again on SIGHUP and when either file changes, which it
checks once a minute. A certificate renewed by an ACME client is therefore picked up
without a restart. A pair that does not load, such as a new certificate next to the old
key, is logged as an error, and the server keeps the pair it has. Connections that are
open keep their certificate. Handshakes run beside the accept loop, at most 1024 at once
and each for at most 10 seconds, so slow clients cannot hold up others.

Requests to this listener always count as `https`, whatever `X-Forwarded-Proto` they carry.
Session cookies therefore get `Secure` and the `__Host-` prefix, and origin checks see
`https`, unless the auth configuration sets `server.public_url`. That URL then decides both
on every listener, so an `http` URL leaves the cookies without `Secure` even here. It should
be the `https` URL that browsers use.

`--hsts-max-age 31536000` adds `Strict-Transport-Security` to every response of the
listener, errors included, so that browsers use only HTTPS for the host for a year. It is
off by default because browsers remember it, and `--hsts-max-age 0` makes them forget it.
The header covers one host name and not its subdomains.

The `--metrics-addr` listener and `--unix-socket` stay plain HTTP, and `--tls-cert` cannot
be combined with `--unix-socket`.

#### TLS profiles

`--tls-profile` (or `SPARKLES_TLS_PROFILE`) names the protocol versions, key exchange and
certificate signatures. It applies to the HTTPS listener, to the CLI and the MCP bridge
when they connect to a server, and to replication. `rsparql` and `rupdate` use it for any
endpoint, so an endpoint of another vendor that has only TLS 1.2 needs `legacy`.

| Profile | Protocol | Key exchange, most preferred first |
|---|---|---|
| `hybrid` (default) | TLS 1.3 | X25519MLKEM768, SecP256r1MLKEM768, ML-KEM-1024, then P-384 for a peer without post-quantum support |
| `hybrid-only` | TLS 1.3 | X25519MLKEM768, SecP256r1MLKEM768, ML-KEM-1024 |
| `post-quantum` | TLS 1.3 | ML-KEM-1024, ML-KEM-768 |
| `cnsa2` | TLS 1.3 | ML-KEM-1024, with ML-DSA-87 certificates only |
| `classical` | TLS 1.3 | P-384, X25519, P-256 |
| `legacy` | TLS 1.2 and 1.3 | Every group and cipher suite that rustls enables |

Every profile but `legacy` offers `TLS_AES_256_GCM_SHA384` as its only cipher suite.
`legacy` exists for a peer that has no TLS 1.3. It also admits AES-128, so it is not
suitable for a new deployment. TLS 1.0, TLS 1.1, SHA-1 signatures and RSA key transport
are not implemented and no option enables them.

The default suits a server that must reach current browsers and libraries while it
protects recorded traffic against a later quantum computer. `hybrid-only` and
`post-quantum` refuse a peer that has no post-quantum key exchange. `post-quantum`
changes the key exchange alone and still accepts elliptic-curve and RSA certificates.

`cnsa2` is the only profile limited to the algorithms of the NSA's Commercial National
Security Algorithm Suite 2.0, which are ML-KEM-1024, ML-DSA-87, AES-256 and SHA-384. The
hybrid groups use ML-KEM-768, which is below that suite's level. With `cnsa2`, the
certificates of the server, its clients and their CAs all need ML-DSA-87 keys, so
certificates of public CAs and the keys on current smart cards do not work with it. The
profile selects algorithms. It does not make a build a validated FIPS module.

ML-DSA-44, ML-DSA-65 and ML-DSA-87 (FIPS 204) certificates work with every profile except
`cnsa2`, which takes ML-DSA-87 alone. The TLS library implements neither the
SecP384r1MLKEM1024 hybrid nor SLH-DSA (FIPS 205), so no profile has them.

The profile does not apply to requests that leave for other services, such as `SERVICE`,
`LOAD`, webhooks and the identity provider. Those prefer X25519MLKEM768 and accept
TLS 1.2, because the operator of the remote service chooses what it supports.

#### Client certificates

`--tls-client-ca` asks each TLS client for a certificate and verifies it against a PEM
bundle of CAs. Smart cards such as a CAC, a PIV card or a YubiKey work this way, and so do
[replication peers](#replication).

```sh
sparkles serve --host 0.0.0.0 --port 443 --auth-config /etc/sparkles/auth.toml \
  --tls-cert /etc/sparkles/fullchain.pem --tls-key /etc/sparkles/key.pem \
  --tls-client-ca /etc/sparkles/client-cas.pem --tls-client-auth optional \
  --tls-client-crl /var/lib/sparkles-crl --mount wiki=db/wiki
```

The handshake only verifies the certificate. The `[tls]` table of the auth configuration
decides [which principal it names](API.md#client-certificates) and which key usages and
certificate policies it needs. Without that table, a certificate gives access to nothing
except the replication routes of a listed peer.

With `--tls-client-auth optional`, a client without a certificate can still use a
password, a token or a session. With `required`, the handshake fails without a verified
certificate, and that includes health checks and metrics scrapes on the same port.
`sparkles server ready` presents the certificate that `--tls-identity` or `SPARKLES_TLS_IDENTITY`
names, so a container's health check works once that variable is set.

`--tls-client-crl` names a CRL in PEM or DER, or a directory of `.crl`, `.pem` and `.der`
files, and can be repeated. The server reads CRLs from disk only. A timer or cron job has
to download them, and should replace each file by renaming a complete one over it. Changed
files are read within a minute and on SIGHUP. A set that does not load is logged, and the
server keeps the CRLs it has until they expire.

Without `--tls-client-crl`, revocation is not checked. With it, a certificate that a CRL
lists is always refused, and `--tls-client-crl-mode` decides what happens without a current
CRL:

* `require`, the default, fails closed. Every certificate below the trust anchor needs an
  unexpired CRL of its issuer, so an expired CRL locks its holders out.
* `best-effort` accepts the certificate when the CRL is missing or expired.

Revocation also ends the access of connections that are already open, within about a
minute of the new CRL being read. OCSP is not supported.

RSA keys in a client's chain need 3072 bits by default. Some older smart cards hold RSA
keys of 2048 bits, which `--tls-client-min-rsa-bits 2048` admits. Reissuing those cards
with P-384 or RSA-3072 keys is the better course, since 2048 bits is below the CNSA
minimum. The CA bundle is read once at startup, so a change to it needs a restart.

#### Connecting with a client certificate

Every command that takes `--server`, along with `sparkles auth`, `sparkles server ready` and the
MCP bridge, can present a client certificate. `--tls-identity FILE` reads a certificate
chain and its private key from one PEM file:

```sh
sparkles query --server https://sparql.example.org --dataset wiki \
  --tls-identity ~/.config/sparkles/client.pem 'ASK {}'
```

A key on a smart card is used through its PKCS#11 module, and it never leaves the card:

```sh
# a CAC or PIV card, through OpenSC
sparkles auth status --server https://sparql.example.org \
  --tls-pkcs11-module /usr/lib/x86_64-linux-gnu/opensc-pkcs11.so

# a YubiKey's PIV authentication slot (9a), through Yubico's module
sparkles query --server https://sparql.example.org --dataset wiki \
  --tls-pkcs11-module /usr/local/lib/libykcs11.so \
  --tls-pkcs11-uri 'pkcs11:id=%01;type=private' 'ASK {}'
```

`--tls-pkcs11-uri` takes an RFC 7512 URI that selects the token and certificate. Omit it
when only one token and certificate are present; otherwise the error lists candidates.

Supported selection attributes are `token`, `manufacturer`, `model`, `serial`, `slot-id`,
`object`, `id` and `type`, plus query parameters `module-path`, `pin-source` and
`pin-value`. Any other attribute is an error, and `module-path` must match any explicit
module path.

By default or with `type=cert`, `object` names the certificate. With `type=private`,
Sparkles selects the key first (matching `object` if given) and locates the certificate
sharing its `id`.

| Flag | Environment variable |
|---|---|
| `--tls-profile` | `SPARKLES_TLS_PROFILE` |
| `--tls-identity` | `SPARKLES_TLS_IDENTITY` |
| `--tls-pkcs11-module` | `SPARKLES_TLS_PKCS11_MODULE` |
| `--tls-pkcs11-uri` | `SPARKLES_TLS_PKCS11_URI` |
| none | `SPARKLES_TLS_PKCS11_PIN` |

The command asks for the PIN on the terminal. Without a terminal, the PIN comes from
`SPARKLES_TLS_PKCS11_PIN` or from the file that `pin-source` names. A `pin-value` in the
URI works but is visible in the process list.

When a token rejects a PIN, Sparkles stops further PIN logins to that token in the
same process, including from other clients. Before each automatic login, Sparkles
checks the token's retry flags and stops if the token reports a locked PIN or a
single attempt left. [PKCS#11](https://docs.oasis-open.org/pkcs11/pkcs11-base/v2.40/os/pkcs11-base-v2.40-os.html)
allows tokens to withhold the last-attempt warning in `CK_TOKEN_INFO`. Check the PIN
before starting another process because a card can lock after a few failures.

Only the holder's own certificate is sent from a card, without the CA that issued it. The
server's `--tls-client-ca` bundle therefore has to contain the issuing CAs, and not just
their root.

The module is loaded when a command first connects, so neither the build nor a machine
without a card needs any PKCS#11 library. The module's path must be absolute, and the
module runs as code inside the process, so it must come from a trusted source. A module
that cannot be used from several threads is refused. On Unix the client signs with
ECDSA on P-256 or P-384, or with RSA-PSS. The `legacy` profile also allows RSA
PKCS#1 v1.5 when a TLS 1.2 peer requests it without offering PSS.
The `pkcs11` Cargo feature is on by default in the `sparkles` binary and off in
the Rust client crate.

### Behind a proxy

When a reverse proxy terminates TLS, the server learns the scheme from `X-Forwarded-Proto`.
It reads the header only from a trusted proxy, because any client can send one. A proxy is
trusted when `--rate-limit-trusted-proxy`, `trustedProxies` in the rate limit configuration
or `proxy.trusted` in the auth configuration names its address, or `unix` for the Unix
socket.

```sh
sparkles serve --unix-socket /run/sparkles/http.sock --rate-limit-trusted-proxy unix \
  --auth-config /etc/sparkles/auth.toml --mount wiki=db/wiki
```

When the header holds several values, the last one counts. The proxy should overwrite the
header, as nginx does with `proxy_set_header X-Forwarded-Proto $scheme`. From any other peer
the server ignores the header and logs a warning once. `server.public_url` in the auth
configuration takes precedence over the header.

Without either setting, session cookies are not marked `Secure`, and service descriptions
and graph names use `http`. HSTS belongs in the proxy's configuration in this case, since
`--hsts-max-age` applies only to `--tls-cert`.

### Connection limits

The server limits its connections before authentication, rate limits and query budgets,
which only see complete requests. `--max-connections` bounds all open connections and
`--max-connections-per-peer` those of one address. Both are checked when a connection is
accepted, before a TLS handshake. A connection over a limit is closed without an answer,
because answering it would cost more than refusing it. On a Unix socket, only the total
applies.

The limit per address leaves out loopback peers, since a proxy on the same host carries
every client over one address. It also leaves out the proxies that
`--rate-limit-trusted-proxy` or the auth configuration's `proxy.trusted` names. A proxy on
another host that neither setting names shares one limit of 256 connections among all its
clients, so it should be listed.

`--http-header-timeout` starts when a connection opens and again after each response on
HTTP/1. A client that sends its headers a byte at a time is therefore disconnected when the
time is up. Request bodies and responses have limits of their own, such as
`--stream-idle-timeout`. `--http-idle-timeout` closes a connection that has no request in
flight. A long query, a streamed response and an open WebSocket count as requests in
flight. Once an HTTP/2 connection has carried a WebSocket, it has no idle limit, and only
its pings close it.

On HTTP/1 the header timeout also covers the wait between requests, so the shorter of the
two ends an idle connection. The default of 75 seconds is above the 60 seconds for which
nginx and AWS load balancers keep idle connections to a server. If the server closed them
first, the proxy could send a request to a closing connection and answer `502`. A server
that clients reach directly can use a shorter time, such as `--http-header-timeout 30`.

Both timeouts also run from the moment a connection opens until its first complete request.
The shorter of the two closes the connection, and the metrics name it as the reason. When
the two are equal, the reason is the header timeout. A timeout of `0` leaves only the other.

The `sparkles_http_connections*` [metrics](API.md#connection-metrics) report open, accepted
and refused connections, and those that a timeout closed. The `--metrics-addr` listener has
the same limits with counts of its own, so it still answers when the main listener is full.

### Endpoints and operations

A dataset `ds` has the Fuseki-style endpoints `/ds/sparql`, `/ds/update`, `/ds/data`
(GSP), `/ds/upload` and `/ds/patch` (RDF Patch). The server also has `/$/datasets`, `/$/stats/ds`,
`/$/compact/ds`, `/$/backup/ds` and `/$/tasks` (see [API.md](API.md)). `--mem NAME` adds
an in-memory dataset, and `--mount NAME=PATH` serves an existing database.

`/$/ping` is the liveness check and `/api/v1/server/ready` the readiness check. The server listens
before its datasets open, so `/$/ping` answers while they open and says nothing about
them. A dataset that fails to open leaves the others serving and the server `degraded`
and not ready. `--ready-ignore-failed` keeps it ready and `--require-all-datasets` stops
it instead ([API.md](API.md#startup)).

By default the server opens registered datasets at startup and keeps them and their branches
open. Two independent options reduce what idle datasets hold in memory:

- `--lazy-open` leaves an eligible persistent dataset closed until its first authorized request.
  A dataset that needs configuration or background work still opens at startup. An idle dataset
  counts as ready, and readiness probes leave it closed. `--require-all-datasets` forces eager
  startup.
- `--idle-unload SECONDS` periodically closes quiet branches and then their parent datasets. A
  store stays open while it has active streams, cursors, history leases, jobs, delivery retries
  or retention timers, even when the next deadline is far away.

Each health check has one purpose:

- **`/$/ping`:** liveness and startup checks that wait only for the process. A server opening large datasets, or one with a failed dataset, still answers.
- **`/api/v1/server/ready`:** traffic routing and script readiness checks before sending the first query.
- **`/api/v1/datasets/{ds}/ready`:** routers and monitors that depend on one dataset. It requires the server to be ready, so another failed dataset returns `503` unless `--ready-ignore-failed` is set.

`/api/v1/server/ready` returns `503` once shutdown starts on SIGINT or SIGTERM. After `--shutdown-grace`
seconds the server cancels outstanding requests. A write already committing finishes its
commit, so check the [shutdown rules](API.md#shutdown) and the commit history before retrying
an interrupted write.

`/$/metrics` serves Prometheus metrics. Every response carries an `X-Request-Id`, and each
request is logged once under the `sparkles::access` target.

### Previewing a write

Run `sparkles update --store` with `--dry-run` to preview a SPARQL update against the head
of an existing local database. Use `--branch NAME` to select an existing branch. Sparkles
takes the normal exclusive writer locks and runs startup recovery, which can repair
existing files and record the process ID in each lock file. The update runs through
the same engine, validation and storage checks as a real write and rolls back its changes.

```sh
sparkles update --store db --dry-run --format json --changes 20 --update migration.ru
```

The default report is human-readable. `--format json` writes the preview document to
standard output with `dataset` (local path), `branch`, `datasetId` and `branchId`.
`--changes N` lists up to `N` changed quads (0 through 10,000, default 0).

Exit status is 0 for `commit` and `no-change`, and 1 for a refused candidate (which still
prints a report). In JSON, `wouldCommit: true` accompanies a candidate receipt,
`wouldCommit: false` accompanies the unchanged head receipt, and `outcome` holds the
admission result. `--commit-digests` conflicts with `--dry-run`, and remote update
previews require the server's preview-only update representation.

Write previews with `--dry-run` print a JSON report for `load`, `patch` and
`graph reason run` against an existing local database or a dataset on a server. A patch preview takes one file.
Inference previews use graph storage and cannot fetch or refresh imports.

```sh
sparkles load --server http://localhost:3030 --dataset ds --dry-run people.ttl
sparkles patch --server http://localhost:3030 --dataset ds --dry-run change.rdfp
sparkles graph reason run --server http://localhost:3030 --dataset ds --dry-run --profile rdfs
```

The command reads the server's API description first and sends no data if previews for
that write are not advertised. Multiple files preview together only when the server
accepts one atomic upload; otherwise preview one file at a time.

Exit status is 0 for `commit` and `no-change`, and 1 for a refusal (whose report still
prints). A self-aborting patch reports `no-change`. A read-only server accepts write
previews only with `--allow-dry-runs`, and the
[bulk estimate](API.md#write-previews) sizes an upload before running it.

Without `--profile` or `--rules`, a remote inference preview uses the endpoint default
instead of the previous run's inputs, and the server limit applies unless
`--max-inferred` is given. With `--dry-run`, `graph reason run --server` previews without
committing; without `--dry-run`, it starts materialization through
`POST /api/v1/datasets/{ds}/reasoning`.

Add `dryRun=true` to an update, a Graph Store write or an upload to see what it would do
without doing it. The write runs against the current data, passes the dataset's
validation and quota checks, and rolls back. The response gives the commit it would
create, its counts per graph, the validation result and whether it fits the quota, and
its status is the one the write would get. `changes=N` lists up to `N` changed quads:

```sh
curl 'localhost:3030/ds/update?dryRun=true&changes=20' \
  -H 'Content-Type: application/sparql-update' --data-binary @migration.ru
```

A preview of a migration answers `422` if the dataset's SHACL or ShEx guard would reject
it, and `507` if it would go over the storage quota, so a script can stop there. A
Graph Store write can then be made only if nothing changed since the preview, by sending
it with `If-Match: W/"<datasetId>:<head>:ttl"`, built from the `datasetId` and `head`
of the preview. With `Accept: application/rdf-patch`, the preview is the change as an
RDF Patch. The MCP `sparql_update` tool takes `dryRun: true` too.
[API.md](API.md#write-previews) describes the response.

Sparkles has no upsert verb. To replace the values of some properties, delete the old
values and insert the new ones in one update, which commits atomically:

```sparql
DELETE { GRAPH <urn:g> { ?s ?p ?o } }
WHERE  { VALUES (?s ?p) { (<urn:a> <urn:title>) (<urn:b> <urn:title>) } GRAPH <urn:g> { ?s ?p ?o } } ;
INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:title> "A" . <urn:b> <urn:title> "B" } }
```

To make a graph equal to a file, `PUT` the file to `/ds/data?graph=…`. The commit records
only the quads that changed.

### Fuseki and Jena clients

For SPARQL and Graph Store requests, Jena's `RDFConnectionRemote` and
`RDFConnectionFuseki` connect to `http://host:3030/ds`, and `GSP`, `DSP`,
`QueryExecHTTP` and `UpdateExecHTTP` to the endpoints under it. `RDFConnectionFuseki`
sends and asks for RDF Thrift, which the server reads and writes. Fuseki's admin calls
work too: `POST /$/datasets?dbName=ds&dbType=tdb2`, a `config.ttl` body on
`POST /$/datasets`, `POST /$/backup/ds` and its alias `POST /$/backups/ds`,
`GET /$/backups-list`, `POST /$/compact/ds?deleteOld=true`, `GET /$/tasks/{id}`,
`GET /$/stats`, `POST /$/datasets/ds?state=offline` and the `/$/validate/*` services.
[API.md](API.md#assembler-bodies) lists where Sparkles differs, such as the assembler
settings it refuses.

Fuseki's `patch` operation is `/ds/patch`, which applies an RDF Patch in one commit.
It takes `POST` and `PATCH`, the text form `application/rdf-patch`, and also the binary
form `application/rdf-patch+thrift` that Fuseki refuses. A `POST` of a patch to `/ds`
works too. A patch whose `prev` header names a commit of the dataset applies only while
that commit is the head, so a chain of patches from `/api/v1/datasets/ds/diff` or `/api/v1/datasets/ds/change-feed` stops at
the first gap. [API.md](API.md#applying-rdf-patch) has the details.

```sh
curl -X POST http://localhost:3030/ds/patch -H 'Content-Type: application/rdf-patch' \
  --data-binary @changes.rdfp
```

Fuseki's direct Graph Store naming, where the request URL names the graph, is off by
default. `sparkles serve --gsp-direct-naming` turns it on for every dataset, so that
`curl -X PUT -H 'Content-Type: text/turtle' --data-binary @g.ttl
http://localhost:3030/ds/graphs/one` writes the graph
`<http://localhost:3030/ds/graphs/one>`. Behind a [trusted proxy](#behind-a-proxy), the
graph IRI takes its scheme from `X-Forwarded-Proto`. It takes its host from
`X-Forwarded-Host` when a request carries one.

Use `--gsp-direct-naming=books=read` to restrict direct naming to reads on
`books`. A write through that route returns `405`. Repeat the flag for other
datasets. An explicit name overrides that dataset's Fuseki configuration.
The bare flag leaves configured datasets alone. A renamed dataset loses its
name-specific setting.

`mise run test:jena-clients` runs Jena's own clients against a server on a temporary
directory. It takes Jena and a JDK from nixpkgs, or from `JENA_HOME` and `JAVA`
([DEVELOPMENT.md](DEVELOPMENT.md)).

### Migrating from Fuseki

`sparkles config import fuseki PATH --check` previews how a Fuseki configuration converts
to Sparkles without writing files. The command reads a `config.ttl`, any service files, or
a Fuseki base directory such as `run/` (including `configuration/` and `shiro.ini`):

```sh
sparkles config import fuseki /srv/fuseki/run --check
sparkles config import fuseki /srv/fuseki/run --check --format json
```

The report lists every element of the configuration as converted, approximated, a manual
step, ignored or unsupported, with the reason. Pre-hashed passwords in `shiro.ini` require
replacement with argon2id hashes from `sparkles auth config hash`, and partial URL rules
narrow grants so callers never gain wider access than Fuseki allowed. The exit status is 1
when something important has no Sparkles equivalent (such as custom Java code or an
unsupported dataset assembler) and 2 when the configuration cannot be read.

Sparkles cannot read TDB2 files directly; dump each TDB2 database with Jena's
`tdb2.tdbdump` and load it with `sparkles load`, then run `sparkles dataset verify`.

`sparkles serve --fuseki-config PATH` converts the configuration at each start and
serves the result. It loads `ja:data` files into in-memory datasets at each start, as
Fuseki does, keeps its persistent datasets in `<data>/fuseki/`, and refuses to start when
the report has an unsupported item. Flags given on the command line win over the
converted ones. For lasting deployments, translate the reviewed settings into a version 1
`--config` document. The [Fuseki configuration guide](specs/G08-fuseki-configuration.md)
lists the conversion for each setting.

### Restricting users to some graphs

With `--auth-config`, a grant can cover only some named graphs of a dataset, or only some
of its endpoints. A dataset that keeps each tenant's data in its own named graphs can
then be shared without splitting it:

```toml
# a tenant reads the shared reference data and writes its own graphs
[[roles.tenant-a.grants]]
dataset = "crm"
level = "read"
graphs = ["urn:x-arq:DefaultGraph", "https://example.org/reference/*"]
[[roles.tenant-a.grants]]
dataset = "crm"
level = "write"
graphs = ["https://example.org/tenant/a/*"]

# analysts query every graph but cannot download the data through the Graph Store
[[roles.analysts.grants]]
dataset = "crm"
level = "read"
endpoints = ["query", "info"]

[[users]]
name = "ann"
password = "$argon2id$…"
roles = ["tenant-a"]
```

A member of `tenant-a` sees the default graph, the reference graphs and its own graphs.
Its queries, Graph Store reads, searches, schema pages and diffs cover those graphs only,
and the other tenants' graphs behave as if they did not exist. Its writes may change only
`https://example.org/tenant/a/*`. Routes that summarize the whole dataset, such as
`/$/stats/crm`, refuse it with `403`. `sparkles auth config check --config FILE` validates the
grants. [API.md](API.md#graph-level-access-control) describes every rule and maps
Fuseki's `access:entry` and `fuseki:allowedUsers` settings onto grants.

### Hiding some triples from some users

A protection hides some triples of a dataset from everyone whose grants do not lift it.
It can match triples by predicate, by the class of their subject, or by a SPARQL pattern
that sees the caller's name and roles:

```toml
# only HR reads and writes salaries
[[protections]]
name = "salaries"
dataset = "staff"
predicates = ["https://example.org/salary"]

[[roles.hr.grants]]
dataset = "staff"
level = "write"
lifts = ["salaries"]

# expense reports are visible to their submitter and to finance
[[protections]]
name = "expenses"
dataset = "staff"
classes = ["https://example.org/ExpenseReport"]
pattern = "?s ex:submittedBy ?user"
prefixes = { ex = "https://example.org/" }

[[roles.finance.grants]]
dataset = "staff"
level = "read"
lifts = ["expenses"]
```

Everyone with `staff = "read"` reads the dataset without salaries and without other
people's expense reports. A member of `hr` also reads and writes salaries. The triples
stay hidden in every answer, including counts, searches, schema pages, exports and diffs,
and writing a protected triple without the protection lifted fails with `403`.
`sparkles auth config check --config FILE` validates the protections and their patterns.
[API.md](API.md#protections-of-triples) describes the rules, the caller variables, what
happens to materialized inferences, and the limits.

### `serve` options

Flags marked as global below are store or engine options. They can come before the command
name, as in `sparkles --cache-mb 512 serve`, or after it, and every command that opens a
database or runs a server reads them. Commands that open no database, such as `ping`, `fmt`
and `openapi`, ignore them.

`sparkles serve -h` lists the common flags. `sparkles serve --help` lists every flag by topic,
with the fine-grained limits and tuning flags in the *Advanced* groups at the end.

- [Listening and browser access](#listening-and-browser-access) · [Deadlines and execution](#deadlines-and-execution) · [Query memory and spill](#query-memory-and-spill) · [Response and request sizes](#response-and-request-sizes)
- [Storage and background tasks](#storage-and-background-tasks) · [Formatting and graph algorithms](#formatting-and-graph-algorithms) · [Dataset configuration and spatial indexes](#dataset-configuration-and-spatial-indexes) · [Logging and metrics](#logging-and-metrics)
- [Rate limits and proxies](#rate-limits-and-proxies) · [Outbound requests and remote caches](#outbound-requests-and-remote-caches) · [Process caches and warm-up](#process-caches-and-warm-up) · [Imports and external resources](#imports-and-external-resources)
- [Storage engine settings](#storage-engine-settings) · [Inference limits](#inference-limits)

#### Deployment limits

The server, `config check` and `config show --effective` use the same version 1
configuration. Each `--config PATH` adds a document. Without the flag,
`SPARKLES_CONFIG` supplies one path. The older `--deployment` spelling still works.

```sh
sparkles config check --preflight --config server.jsonc --config policies.yaml
sparkles config check --no-preflight --config server.jsonc
sparkles config show --effective --config server.jsonc --port 3031
sparkles config schema
```

The [JSON Schema](schemas/sparkles.schema.json) describes the default build.
JSON and JSONC allow line and block comments, trailing commas and a string
`$schema`. YAML uses core scalar types. For example, `0440` is decimal 440 and
`no` is a string. Quote a mode to preserve leading zeroes. YAML anchors, aliases,
tags and multiple documents in one file are refused.

Each file requires `version: 1`. Entries in `include` resolve relative to the including
file. An embedded instance's `dataDir` and the
[dashboard directories](reference/configuration.md#dashboard-directories) resolve relative
to the file that declares them, while other paths resolve relative to the working directory.

Files across all roots and includes can add distinct names to `instances`,
`settings.datasets`, `settings.defaults.prefixes`, `models.providers`, `sources.registries`
and `connections.connections`. Each name belongs to one file, and so does every other
setting, including lists such as `datasets`, `pinned` and the dashboard directories. Two
files that define the same name or setting fail validation, even with equal values, and the
error identifies the key and both files. Duplicate keys within a file, missing includes and
cycles also fail. [Composing configuration
files](deploy/configure.md#composing-configuration-files) gives an example.

The default `--preflight` check verifies local references and requires each
`--source-file-root` to be an existing canonical directory separate from data and dataset
directories. `--no-preflight` validates only configuration documents and includes, so
directories, external policies and credentials need not exist in a build sandbox. The two
flags are mutually exclusive.

The `settings`, `models`, `rateLimits`, `connections` and `sources` sections take
an object or a path string. The `auth`, `backup` and `replication` sections take
paths to their existing policy files. A section and its older path under
`server` cannot both be present. Inline models use the bare provider, role and
routing object. The settings section keeps its runtime layers and field locks.

```yaml
version: 1
include: [limits.jsonc]
connections:
  connections:
    orders: {kind: sqlite, path: /data/orders.db}
    archive: {kind: s3, bucket: example, auth: {secret: archive}}
sources:
  registries:
    lov: {endpoint: https://mirror.example.org/lov/api/v2}
    zenodo: {enabled: false}
  resources: []
outbound: {disabled: false}
rateLimits:
  classes:
    query: {rate: 60/min}
```

The `connections` document uses the named map from `connections.json` and cannot
accompany `settings.server.connections`. SQLite entries supply mapping connections, while
source entries describe S3, GCS, Azure or HTTP endpoints with an optional `auth.secret`
name. Declaring metadata does not install a transfer client, and source loads follow
existing HTTP, file and S3 access rules.

The `sources` section uses the versioned `resources.json` catalog. A declared catalog
serves reads and refuses edits while leaving the runtime file intact. Homepages, license
URLs and distribution URLs must use HTTP, HTTPS, file or S3 without credentials, query
strings or fragments. The optional `sources.registries` map points a
[source registry](API.md#source-registries) at a mirror, disables it or adds one. Declaring a
registry fetches and imports nothing, and each field it sets is locked against runtime changes.

The `outbound` section holds the [offline switch](API.md#kill-switches). With `disabled: true`
the server makes no outbound request, and no runtime change can turn the switch off.

The plan prints server values, their `provenance` (default, file, environment variable or
flag), domain `owners` and computed memory budgets. The effective `rateLimits` policy
merges `--rate-limit` class overrides, trusted proxy flags and the default preauth limit
when authentication is on.

The file watcher follows roots, includes and live references, keeping the previous
generation and watch set if a reload fails. Settings, models, rate limits, connections
and sources reload together, and edits inside the original auth, backup and replication
policy files reload live. Listener, dataset and policy-path changes require a restart and
appear under `pendingRestartFields` in `GET /api/v1/server/settings`.

```json
{
  "version": 1,
  "server": {
    "maxRows": 5000000,
    "maxUpdateBodyMb": 32,
    "streamIdleTimeout": 15,
    "memoryProfile": "small",
    "queryMemoryMb": 512,
    "totalQueryMemoryMb": 1024,
    "maxTasks": 2
  },
  "pinned": ["maxUpdateBodyMb"]
}
```

Field names follow CLI flags in camel case, durations are in seconds, memory and disk
sizes are in MiB, and zero matches the CLI meaning. Precedence runs from explicit flag to
environment variable, deployment file and default.

A `pinned` field requires a declared value and rejects conflicting overrides. Version 1
still accepts the legacy `locked` spelling, cannot combine `locked` with `pinned` across
files, and emits `pinned` in plans. An unknown field or unsupported version stops
startup. The [deployment reference](../deploy/README.md#server-limits) lists all fields.

#### Listening and browser access

| Flag | Default | Meaning |
|---|---|---|
| `--host ADDR` | `127.0.0.1` | Listen address. A non-loopback address needs `--auth-config` or `--allow-open-network`. |
| `--allow-open-network` | off | Serve without `--auth-config` on a non-loopback address, and log a warning. Also `SPARKLES_ALLOW_OPEN_NETWORK=1`. |
| `--public-host NAME` | | Register a public host name. Repeat for each name. The [host check](#network-exposure) returns `421` for unrecognized names. |
| `--tls-cert FILE`, `--tls-key FILE` | | Serve HTTPS with this PEM certificate chain and key (see [TLS](#tls)). Both are re-read on SIGHUP and when they change. |
| `--tls-profile PROFILE` | `hybrid` | The [TLS profile](#tls-profiles) of the listener, the CLI and replication. |
| `--tls-client-ca FILE` | | Verify client certificates against this PEM bundle (see [Client certificates](#client-certificates)). |
| `--tls-client-auth MODE` | `optional` | `required` refuses a TLS client without a verified certificate. |
| `--tls-client-crl PATH` | | Check client certificates against this CRL file or directory. Repeat for more. |
| `--tls-client-crl-mode MODE` | `require` | `best-effort` accepts a certificate whose issuer has no current CRL. |
| `--tls-client-min-rsa-bits N` | `3072` | The smallest RSA key in a client's chain, at least 2048. |
| `--hsts-max-age SECS` | off | With `--tls-cert`, send `Strict-Transport-Security` with this `max-age` on every response. |
| `--cors-origin ORIGIN` | none | Allow this browser origin. Repeat for additional origins and review the [access implications](#network-exposure). |

#### Connections

| Flag | Default | Meaning |
|---|---|---|
| `--max-connections N` | `4096` | Most open connections, WebSockets and TLS handshakes included; `0` means unlimited. |
| `--max-connections-per-peer N` | `256` | Most open connections of one address or IPv6 /64; `0` means unlimited. Loopback counts only when the flag is given, and trusted proxies never count. |
| `--http-header-timeout S` | `75` | Close a connection that does not complete a request's headers in this time; `0` means never. |
| `--http-idle-timeout S` | `75` | Close a connection that has had no request in flight for this time; `0` means never. |
| `--http-max-headers N` | `100` | Most header fields of an HTTP/1 request. Larger requests get `431`. |
| `--http-max-header-kb N` | `408` | Largest header block of an HTTP/1 request in KiB. HTTP/2 requests are also held to 16 KiB. |
| `--http2-max-streams N` | `200` | Most requests in flight on one HTTP/2 connection. |
| `--http2-ping-interval S` | `30` | Time between the pings that find dead HTTP/2 peers; `0` sends none. |

[Connection limits](#connection-limits) explains how they work together.

#### Deadlines and execution

| Flag | Default | Meaning |
|---|---|---|
| `--timeout S` | `60` | Default query timeout in seconds. `timeout=` sets it per request. |
| `--stream-idle-timeout S` | `60` | Stop a finite streamed response when ready application data or its final end remains unread for this many seconds. This is separate from the query timeout. |
| `--stream-transfer-timeout S` | unset | Optional whole-transfer deadline in seconds, measured from publication of a streamed response. Progress does not reset it. |
| `--update-timeout S` | `0` | Default SPARQL update timeout in seconds; `0` means none. `timeout=` sets it per request. An update that times out changes nothing. |
| `--max-timeout S` | `1800` | Largest `timeout=` a query or update may ask for; `0` means unlimited. Never below `--timeout` or `--update-timeout`. |

#### Query memory and spill

| Flag | Default | Meaning |
|---|---|---|
| `--query-memory-mb N` | host-scaled, capped at `8192` (`small`: capped at `1024`) | Budget for the estimated memory of a query's intermediate results; `0` means unlimited. |
| `--classify-memory-mb N` | `--query-memory-mb` | Maximum memory in MiB for each durable `classify` job (`1..=17592186044415`), admitted through the shared query memory pool. |
| `--max-ontology-triples N` | `5000000` | Maximum number of triples in an ontology terminology read; larger reads return `507` with code `ontology-size`, and `0` allows only an empty terminology. |
| `--total-query-memory-mb N` | Half the memory left after caches, up to 2048 MiB on `small` | Set the shared [query and update pool](#memory-and-caches) in MiB. Zero disables admission against the pool. |
| `--query-admission-wait S` | `2` | Seconds a request waits for its share of the pool before it answers `503` with `Retry-After: 1`. |
| `--spill MODE` | `on` | Choose `on`, `encrypted` or `off` for [temporary query files](#memory-and-caches). |
| `--spill-dir DIR` | `<data>/.spill` | Use local disk owned by the server user. Other users must have no write access. |
| `--spill-max-mb N` | a quarter of the free space, at most 65536 | Reserve at least 1 MiB. Queries share this disk allowance in 64 MiB extents and release them as files close. |
| `--query-spill-mb N` | `16384` | Disk that one query's spill files may reserve. A request may lower it with `spill-mb`. |

#### Response and request sizes

| Flag | Default | Meaning |
|---|---|---|
| `--max-result-mb N` | `1024` | Budget for the body of a SPARQL query response; `0` means unlimited. |
| `--max-export-mb N` | `0` | Budget for the body of a Graph Store GET, which exports a graph or the whole dataset, and of a projection export; `0` means unlimited. |
| `--max-rows N` | `200000000` | Rows in any intermediate result. |
| `--max-rows-produced N` | `0` | Rows that all the operators of one query produce together; `0` means unlimited. It caps the work of a query independently of the machine's speed. |
| `--max-query-body-mb N` | `16` | Largest SPARQL query body, which also covers explain and `/shacl` shapes; `0` means unlimited. A larger body gets `413`. |
| `--max-update-body-mb N` | `256` | Largest SPARQL update body; `0` means unlimited. Bulk data goes through the Graph Store or `/upload`. |
| `--max-admin-body-mb N` | `16` | Largest `/api/v1/…`, `/$/…`, or prefix-change body; `0` means unlimited. `/api/v1/auth/*` bodies are capped at 64 KiB. |
| `--max-upload-mb N` | `4096` | Largest Graph Store write or upload body; `0` means unlimited. The body is streamed to a temporary file and counted after HTTP decompression. |

#### Storage and background tasks

| Flag | Default | Meaning |
|---|---|---|
| `--min-free-disk-mb N` | `1024` | Spooling and storage writes must leave this much free. Zero adds no reserve, but other writers’ reservations still apply. |
| `--max-mem-dataset-mb N` | host-scaled (half of available RAM, `1..=4096`) | Largest in-memory dataset; `0` means unlimited. A commit that would grow one past it fails with `507`. |
| `--max-dataset-mb N` | `0` | Set the persistent quota per dataset in MiB. Zero allows unlimited storage. See [quota overrides](API.md#storage-quotas). |
| `--shutdown-grace S` | `20` | Allow active requests this many seconds to drain on SIGTERM or SIGINT. See [shutdown](API.md#shutdown). |
| `--watch-config[=BOOL]` | on (Unix, with a reloadable file) | Watch reloadable files for changes. Disable with `--watch-config=false` or `SPARKLES_WATCH_CONFIG=0`. |
| `--max-tasks N` | CPU-scaled (`2..=8`) | Background tasks that may run at once: compaction, clones, reasoning, full-text, spatial and vector index builds, and N-Quads backups. More tasks wait as `queued`. `0` means no limit. |
| `--max-clones N` | CPU-scaled (`1..=4`) | Clones that may run at once, within `--max-tasks`. More clones wait as `queued`, and other tasks still start in free slots. `0` leaves only the limit of `--max-tasks`. |
| `--no-auto-compact` | | Never compact automatically. `POST /$/compact/{ds}` and `sparkles dataset compact` still work. See [Automatic compaction](#automatic-compaction). |
| `--backup-config FILE` | | TOML file with the backup repositories, policies, credential sources and the limits on repositories registered through the API. Also `$SPARKLES_BACKUP_CONFIG`. Re-read on SIGHUP, and read-only through the API. |
| `--segment-tier-config FILE` | | TOML file with the S3 bucket and the local cache for the cold ranges of `partitioned` datasets. Also `$SPARKLES_SEGMENT_TIER_CONFIG`. Read at startup only. See [Segment tier](#segment-tier). |
| `--backup-max-tasks N` | CPU-scaled (`1..=4`) | Backup, restore, verify and GC tasks that may run at once. More wait as `queued`. |

Low free space returns `507`. Use `sparkles config show quota` or `/api/v1/datasets/{ds}/settings/quota` to
override a dataset's limit. Growth beyond the quota returns `507`.
Deletes and shrinking replacements can bring usage down if the disk has enough free space.

File watching reloads the same files as SIGHUP, including settings, models,
authentication, backup, rate limits, replication and the peer roster.
See [configuration reload](#configuration-reload) for mounted files.

#### Formatting and graph algorithms

| Flag | Default | Meaning |
|---|---|---|
| `--format-endpoint on\|authenticated\|off` | `on` | Allow [formatting](API.md#formatting) for all admitted callers, require authentication (`401`) or disable the route (`404`). |
| `--format-max-mb N` | `16` | Largest `POST /api/v1/tools/format` body; `0` means unlimited. |
| `--format-timeout S` | `10` | Seconds a `POST /api/v1/tools/format` request may take, including the wait for a free slot (one per core). A slower request gets `408`. |
| `--vector-memory-mb N` | `4096` | Limit packed vectors and HNSW graphs per index generation. Excess builds report `over-budget` and searches return `507`. This flag is global. |
| `--algo-threads N` | half the cores | Share these threads across graph algorithms. Waiting for threads counts against the timeout. This flag is global. |
| `--algo-max-threads-per-call N` | `4` | Threads one graph-algorithm call may take, whatever `algo:concurrency` asks for. A global flag. |
| `--algo-cache-mb N` | `256` | Share cached projections across datasets and evict the least recently used first. Zero disables this global cache. |
| `--algo-exact-betweenness-max N` | `100000` | Limit exact betweenness by node count. Larger projections require `algo:samples` below the node count. This flag is global. |

#### Dataset configuration and spatial indexes

| Flag | Default | Meaning |
|---|---|---|
| `--text NAME[=FILE]` | | Enable full-text search for a dataset. `FILE` is a `text.json`-shaped configuration file. |
| `--validate NAME[=FILE]` | | Validate the whole dataset at startup with stored settings or a [guard file](API.md#write-time-validation). |
| `--rdfs NAME=FILE` | | Save the schema for [RDFS on read](API.md#rdfs-on-read), as with `PUT /api/v1/datasets/{ds}/settings/rdfs`. |
| `--fuseki-config PATH` | | Convert a [Fuseki configuration](#migrating-from-fuseki) at startup. CLI flags take precedence and unsupported entries stop startup. |
| `--gsp-direct-naming[=NAME[=read\|read-write]]` | off | Interpret request URLs as graph names for all datasets or a [specific dataset](#fuseki-and-jena-clients). |
| `--geo NAME[=FILE]` | | Enable a spatial index during startup, optionally using a `geo.json` configuration file. |
| `--geo-mb N` | `4096` | Memory for each dataset's spatial index (geometry column and trees). A build that would exceed it is refused, the status says `over-budget`, and queries run without the index. |
| `--geo-op-vertices N` | `2000000` | Largest total of input vertices for one geometry operation (overlay, buffer, hull, relate). A larger operation is a type error. |
| `--geo-grids DIR` | | Load NTv2 and NADCON datum shift grids before registering CRS definitions. |
| `--geo-crs FILE` | | Register [projected CRSs](API.md#crss-from-proj4-definitions) with a JSON map of IRIs to proj4 definitions. This global flag also reads `SPARKLES_GEO_CRS`. Unreadable files stop the command. |

The `--validate` file uses the `PUT /api/v1/datasets/{ds}/settings/validation` request format.
Shape and schema paths in `source` resolve relative to that file.
With `--validate NAME=FILE`, a failed `reject` check stops startup. On success,
the guard also checks subsequent writes. With `--validate NAME`, the server logs
violations of an existing guard and continues startup. Subsequent writes follow the
stored mode and baseline. A warning allows the write. A reject guard with a
grandfather baseline can retain existing violations.

#### Logging and metrics

| Flag | Default | Meaning |
|---|---|---|
| `--log-format text\|json` | `text` | Log format on stderr. A global flag. `RUST_LOG` filters as usual. |
| `--no-access-log` | | No per-request log lines. |
| `--no-metrics` | | `/$/metrics` answers `404`, and no request metrics are kept. |
| `--metrics-max-datasets N` | `100` | Datasets that get their own metric labels. The rest share `$other`. |
| `--metrics-fuseki-names` | off | Also expose Fuseki's metric names (`fuseki_requests`, `fuseki_requests_good`, `fuseki_requests_bad`) on `/$/metrics`, for dashboards built for Fuseki. See [API.md](API.md#fuseki-metric-names). |
| `--metrics-addr HOST:PORT` | | Also serve `/$/metrics` on this address, with the same authentication. Without `--auth-config`, an address that is not loopback needs `--allow-open-network`. |
| `--otel` | off | Export traces and metrics over OTLP. `OTEL_EXPORTER_OTLP_ENDPOINT` also turns this on, and the standard `OTEL_*` variables apply (see [API.md](API.md), OpenTelemetry). |
| `--otel-logs` | off | Export log events over OTLP as well. |
| `--otel-query-text` | off | Record query text (`db.query.text`) and plan operator descriptions in spans. These may hold data. |
| `--otel-plan-spans` | off | One span per executed plan operator. |

#### Rate limits and proxies

| Flag | Default | Meaning |
|---|---|---|
| `--rate-limit SPEC` | off (`preauth=30/min,burst=60` with `--auth-config`) | Limit a request class per client, for example `query=100/s,burst=200,concurrency=64` or `auth=10/min,burst=5`. `preauth=…` limits authentication failures per address before credentials are checked. Repeatable; see [API.md](API.md), Rate limiting. |
| `--rate-limit-config FILE` | | JSON rate-limit configuration, re-read on SIGHUP. `--rate-limit` applies on top. |
| `--rate-limit-trusted-proxy CIDR` | | Trust client addresses and [`X-Forwarded-Proto`](#behind-a-proxy) from this proxy. List only proxies that overwrite or append to `X-Forwarded-For`. Repeat as needed or use `unix` for the socket. |
| `--rate-limit-trusted-proxy-header H` | `x-forwarded-for` | The one header in which trusted proxies name the client: `x-forwarded-for` or `forwarded` (RFC 7239). The other is ignored. |

#### Outbound requests and remote caches

| Flag | Default | Meaning |
|---|---|---|
| `--offline` | off | Refuse every outbound request, including those to loopback addresses (see [Offline mode](#offline-mode)). |
| `--disable-ai` | off | Turn off every AI feature that calls a model provider, whatever the model configuration says. Embedding models that run in the server process keep working. |
| `--no-service` | | Refuse `SERVICE` for everyone. |
| `--outbound-allow-private` | off | Let `SERVICE` and `LOAD <http…>` reach loopback, private, shared (CGNAT) and unique-local addresses (see [Outbound requests](#outbound-requests-service-and-load)). |
| `--outbound-block-private` | | Refuse those addresses on the local `query` and `update`, which allow them by default. `serve` and `mcp` refuse them already, so their help leaves the flag out. |
| `--outbound-allow HOST_OR_CIDR` | | Contact only these destinations. Repeatable. |
| `--outbound-timeout S` | `60` | Total time of one outbound request, until the end of its response. |
| `--outbound-max-mb N` | `32` | Largest outbound response, after decompression. |
| `--outbound-request-max-mb N` | 4 × `--outbound-max-mb` (`128`) | Bytes that all the SERVICE calls and LOADs of one query or update may receive together. Past it, the request gets `507`. |
| `--outbound-request-timeout S` | 4 × `--outbound-timeout` (`240`) | Time that all the SERVICE calls and LOADs of one query or update may take, summed. |
| `--service-bulk-size N` | `10` | Inputs per request of `SERVICE <loop:bulk:…>` (see [Correlated and cached SERVICE](#correlated-bulk-and-cached-service)). |
| `--service-bulk-max N` | `100` | The most inputs per request of any bulk SERVICE. `bulk+n` is capped to it. |
| `--service-parallel-max N` | `4` | The most requests of one `SERVICE <loop:parallel+n:…>` in flight at once. `parallel+n` is capped to it. |
| `--service-cache-mb N` | `64` (`small`: `16`) | The cache of remote results that `SERVICE <cache:…>` uses, for the whole server. `0` turns it off. A global flag. |
| `--service-cache-ttl S` | `3600` | Seconds a cached remote result answers after it was stored, unless the dataset's `service-cache.json` sets another. `0` keeps entries until they are evicted. A global flag. |
| `--service-cache-disk-mb N` | `256` | The disk a persistent dataset's SERVICE cache may take when its `service-cache.json` sets `disk` without `diskMb`. A global flag. |
| `--service-cache-mgmt` | off | Let callers with `admin` on a dataset remove their entries of its SERVICE cache with `se:cacheRm`. A global flag. |

#### Process caches and warm-up

| Flag | Default | Meaning |
|---|---|---|
| `--cache-mb N` | `1024` (`small`: `256`) | The block cache, for the whole server. A global flag. Each profile scales it down on a small host, as [Memory and caches](#memory-and-caches) describes. |
| `--prewarm` | off | Record the decoded blocks and file pages each persistent dataset used, and read the recorded ones again in the background after the next start is ready. See [Memory and caches](#memory-and-caches). |
| `--prewarm-interval S` | `300` | Seconds between two recordings of the prewarm lists while the server runs, with `--prewarm`, from 1 to 1e9. The shutdown records them too. |
| `--result-cache-mb N` | `256` (`small`: `64`) | The query result cache, for the whole server. `0` turns it off. A global flag. |
| `--derived-table-cache-mb N` | `256` (`small`: `64`) | The retained-table estimate budget for demand reasoning, shared by the process. `0` disables retention. A global flag when reasoning is built. |
| `--history-cache-mb N` | `512` (`small`: `128`) | Materialized past states for point-in-time reads, for the whole server. A global flag. |
| `--memory-profile NAME` | `default` | `default` or `small`. A profile sets the defaults of the cache, query budget and pool flags above, and a flag given on the command line overrides it. A global flag. |

#### Imports and external resources

| Flag | Default | Meaning |
|---|---|---|
| `--shex-max-imports N` | `64` | Most schemas that the imports of one ShEx schema may bring in, directly or through other imports. `shex validate` and `validation` take it too. |
| `--shex-max-import-mb N` | `16` | Most schema text that the imports of one ShEx schema may read, from files and the network together. `shex validate` and `validation` take it too. |
| `--shex-import-timeout S` | `10` | Time that one http(s) import may take. The import is also held to `--outbound-timeout` and the request's budget. |
| `--load-dir DIR` | | Let `LOAD <file:…>` read the regular files under `DIR`, with symbolic links resolved and nothing outside it. Without this flag, the server refuses file loads. |
| `--git-sync-root DIR` | | Share one operator-managed directory of Git repositories across all datasets. Git sync is disabled without a shared root or dataset mappings. |
| `--git-sync-dataset-root DATASET=DIR` | | Restrict Git sync to mapped datasets. Repeat for each dataset. This option conflicts with `--git-sync-root`. |
| `--embedding-secret NAME=SOURCE` | | A secret that vector indexes may name as their embedding API key: `NAME=env:VARIABLE` or `NAME=file:PATH`, read when a request is made. Repeatable. See [Embeddings computed on write](#embeddings-computed-on-write). |
| `--no-embedding` | | Compute no embeddings. No worker sends text to a provider, and searches cannot pass text. The configurations are kept. |

#### Storage engine settings

| Flag | Default | Meaning |
|---|---|---|
| `--no-patterns` | | This global flag skips predicate patterns unless dataset index settings enable them. Predicate listings read the permutations when the tables are absent. |
| `--pattern-memory-mb N` | `1024` | Budget for predicate patterns during bulk loads and compaction. Above it the generation omits patterns, records the reason in `meta.json` and uses permutations. This flag is global. |
| `--vocab-codec front\|fsst` | | Set the global vocabulary codec of new index builds. Rebuilds inherit the current codec unless configured. Switching requires full compaction. |
| `--max-prefixes N` | `1000` | Limit prefixes per dataset globally. Declared prefixes count and well-known ones do not. Zero removes the limit. |

A prefix added beyond the limit returns `400`. Imports stop adding prefixes
at the limit.

#### Inference limits

| Flag | Default | Meaning |
|---|---|---|
| `--reason-cache-triples N` | `10000000` | Cache up to this many derived triples for incremental materialization. Zero disables the in-memory closure cache. |
| `--reason-threads N` | half the cores | Share a materialization thread pool across runs. Zero uses the query pool. |
| `--reason-max-inferred N` | `50000000` | Cap derived triples per materialization, including automatic runs. Zero removes this cap. |
| `--reason-max-derived N` | `1000000` | Cap facts per [demand query](API.md#query-time-reasoning), excluding internal magic facts. Zero removes this cap. |

A request can lower `threads`, `maxInferred` or `maxDerived`. Materializations
wait for capacity in arrival order. Above the inference limit a run commits
nothing and identifies the rule that produced the most candidates. A demand
query over budget returns `422 reasoning-budget`. Memory and time budgets
still apply when the corresponding count limit is zero.

A cached closure costs about 40 bytes per derived triple. With the cache off,
a persistent store reads the closure from disk for the next run and an
in-memory store recomputes it.

#### Log space and commit durability

The write-ahead log grows in preallocated steps of up to 4 MiB when space permits.
The store writes and syncs zero padding ahead of the next records, and closing the
store trims unused padding. Group commit is enabled by default and can be disabled
with `SPARKLES_GROUP_COMMIT=off`.

- The update vocabulary grows by up to 1 MiB at a time and commit annotations
  by up to 256 KiB. Readers and quotas count through the last valid record.
  Backups exclude unused log and vocabulary space but can copy annotation
  padding from an open store.
- On Linux, small writes that fit can use direct synchronous I/O. If the file
  system refuses direct I/O the store uses buffered writes and `fdatasync`.
- Concurrent persistent commits normally share a synchronization. Each is
  acknowledged only after it is durable. The queue holds up to 64 commits
  or 4 MiB of log records per dataset plus the snapshots of pending writes.
  Text index recovery or rebuild and spatial index builds or failures can
  force individual commits.

Disable grouping by setting `SPARKLES_GROUP_COMMIT` to
`off`, `false`, `no` or `0`. Unrecognized values log a warning and are ignored.
Node.js accepts `groupCommit: false` and Python accepts `group_commit=False`.
The JVM binding has no corresponding option. See [storage engine](reference/architecture/storage-engine.md)
for the write path.

#### Request budgets and cancellation

`sparkles serve --help` lists the other options. They include `--read-only`,
`--union-default-graph`, `--auto-reason`, `--auth-config`, `--unix-socket`,
`--map-style-url`, the GraphQL limits ([GraphQL](#graphql)), `--cypher-max-path-length`
([Cypher](#cypher)), the `--bolt-*` options ([Bolt](#neo4j-drivers-over-bolt)), the `--mcp-*` options
([MCP over HTTP](#over-http)), response compression (`--http-compression`), the remote
JSON-LD contexts that requests may name (`--jsonld-context IRI=FILE`,
[JSON-LD forms](API.md#json-ld-forms)) and the schema limits.

A request that exceeds a resource budget before its response starts can return `507` with a
JSON body that names the budget, such as `outbound-bytes` for the outbound total. A query can
lower its own budgets with the `memory-mb`, `spill-mb`, `max-rows`, `max-rows-produced` and
`max-result-mb` parameters, but cannot raise them ([API.md](API.md#budgets)). On the command
line there is no memory limit by default, and `sparkles query --memory-mb N` sets one.

A disconnect can cancel work, but a lost response does not prove that a write failed. Check
the commit history before retrying.

The server runs short requests on the thread that received them, so they do not wait for
the query pool's threads to wake up. A request on the receiving thread runs to
its end or its timeout even if the client disconnects. A request on the pool stops when the
client disconnects.

These requests run on the receiving thread:

- A query that the server remembers as quick from an earlier run of the same kind.
- The first run of a query on an idle server, when no other request is in flight and none
  has ended in the last 10 ms. The query must have a timeout, and its text must not contain
  `SERVICE` or a Unicode escape. This saves about 1.8 ms.
- An update of up to 64 KiB that uses only `INSERT DATA` and `DELETE DATA`, on a dataset without
  write-time validation, when no other write holds the dataset.

Other queries and updates run on the pool. Queries that read a past state with `at`, request
`execution=streaming` or call a graph algorithm always do. A query with another kind of
`SERVICE` call starts on the pool, and its later runs can move to the receiving thread once
one is quick.

The server keeps this history separately for each combination of dataset, branch, query text,
bindings, inference settings, response format and `send` limit. Only a complete response that
took under 10 ms marks a combination as quick. A slow or failed run sends the next run to the
pool. A response that `send` stops early does not count as quick, but it leaves an earlier
quick result in place. The server remembers up to 4,096 combinations and clears the whole
record when another arrives.

### Threads on hybrid processors

A request runs its sequential parts on the thread that serves it and its parallel parts on
the query pool, which by default has one thread per logical CPU. On a processor with
performance and efficiency cores, that arrangement can leave a request finishing on a slow
core.

On Linux with an Intel hybrid processor, `sparkles serve` places the work itself. It does so
when the kernel lists both kinds of core, in `/sys/devices/cpu_core/cpus` and
`/sys/devices/cpu_atom/cpus`, and the server may run on both:

- Request work runs on the performance cores while at most one request per physical
  performance core is in flight. The count includes responses still being sent. Above that,
  request work runs on every CPU.
- The pool's threads run on every CPU, and the pool leaves one CPU free for every four
  efficiency cores, or part of four.

The server logs the split and the request limit at startup. `RAYON_NUM_THREADS` sets the pool
size on any system. In every other case, including other operating systems and a CPU affinity
that covers one kind of core, all threads run on all available CPUs.

On an Intel Core i5-13500, with six performance and eight efficiency cores, the pool has
18 threads. The third instance of BSBM BI `q3` at 10M takes 23 to 24 ms with this
placement and 37 to 44 ms without it. With four readers and a writer the server answers
1,019 reads a second against 977, and with sixteen readers the rates match. The
[hybrid placement run](benchmarks/writes/runs/2026-11-02-hybrid-mixed-atlas/README.md)
records the mixed-load measurements.

### Memory and caches

The server shares its caches across all datasets, so their memory does not grow with the
number of datasets. A dataset in use keeps its entries, and an idle one loses them to the
others.

| Cache | Holds | Flag |
|---|---|---|
| Block cache | Decoded index blocks | `--cache-mb` |
| Result cache | Results of query subtrees | `--result-cache-mb` |
| SERVICE cache | Results from remote endpoints | `--service-cache-mb` |
| History cache | Materialized past states | `--history-cache-mb` |
| Derived-table cache | Tables from demand reasoning | `--derived-table-cache-mb` |

`/api/v1/server/memory` shows the size and use of each cache. It breaks down the block, result and
SERVICE caches by dataset, and reports the history and derived-table caches for the whole
server.
`POST /api/v1/datasets/{ds}/cache/evictions` empties the result and SERVICE entries of one dataset.

#### Choosing a memory profile

Use `--memory-profile small` on a host with little memory. Flags on the command line override
the values of either profile, and `serve` logs the resolved values at startup. The cache and
query sizes below are upper limits, and the automatic values can be lower on a small host.

| Automatic value | `default` profile | `small` profile |
|---|---:|---:|
| Block cache | 1024 MiB | 256 MiB |
| Result cache | 256 MiB | 64 MiB |
| SERVICE cache | 64 MiB | 16 MiB |
| History cache | 512 MiB | 128 MiB |
| Derived-table cache | 256 MiB | 64 MiB |
| Memory of one query | at most 8192 MiB | at most 1024 MiB |
| Automatic query pool | half the memory left after caches | the same, at most 2048 MiB |

The automatic budget for one query also cannot exceed the query pool. With the pool turned
off, it cannot exceed half the available memory. The budget is never set below 1 MiB, even when
the pool has zero capacity. Admission is a separate check, so such a pool still refuses every
query that needs memory.

The block cache matters most when the working set is larger than it. The 10.5M-triple
benchmark touched about 378 MiB of blocks and ran at the same speed with 256 MiB as with
1 GiB, while data at the scale of DBpedia touches more.

#### Automatic cache scaling

Both profiles keep the automatic caches together within a quarter of the memory available at
startup. When the profile sizes do not fit, the caches shrink in proportion, rounded down to
whole MiB, and a cache can shrink to zero. Explicit cache sizes take priority and can exceed
this allowance.

The available memory is the smaller of physical RAM and the room left in each Linux cgroup
that contains the server. Sparkles checks `memory.max` and `memory.high` on cgroup v2 and the
memory controller's limits on v1. It subtracts current usage from each finite limit and gives
credit for reclaimable inactive file pages. Without a RAM or cgroup figure, the server assumes
512 MiB.

The vector and spatial index budgets are added to the cache allowances to size one retained
pool for all datasets. These budgets can exceed physical memory, so set `--vector-memory-mb`
and `--geo-mb` on a small host. An index that is being rebuilt needs room for the old and new
copies. Under pressure a cache can skip an insertion, and a spatial index that does not fit
falls back to scans.

#### Reuse of cached results after a write

A cached query subtree, algorithm projection or RDFS schema can answer a later commit when no
quad it reads has changed. To check, the server walks the changes between the two commits in
the graphs that the cached value reads. It stops after 4,096 changed quads or 262,144 steps and
computes the value again.

A cached query subtree qualifies when all its scans have a constant predicate and its
expressions call no extension function. Values are never reused across a compaction, from
a linked branch generation, or for restricted, historical and uncommitted views. The first
write that introduces a new predicate or graph beside the value's data causes one
recomputation.

Entries tracked for reuse keep some extra memory that the cache budgets do not count. It
consists of the index nodes that later writes copied, for at most 256 result entries per
dataset and 64 projections per process.

The derived-table cache limits an estimate of retained table memory, not resident memory. A
running query can keep a table alive after eviction, which reduces the allowance until the
query ends. Operators with the metrics permission see its size, hits and misses in `/$/stats`
and `/api/v1/server/memory`. Other dataset readers do not receive these counters.

#### Warming up after a restart

`--prewarm` lets a restarted server read back the blocks and pages that the last run used. The
server records them in `prewarm.json` in each persistent dataset's directory, at shutdown and
every `--prewarm-interval` seconds. After the next start is ready, a background thread at lower
CPU priority reads the list and logs `prewarm of /NAME finished`. It stops when the block cache
is full, and it ignores a list that a compaction made stale.

At 10.5M triples, a cold `star-lookup` took 3.3 ms after a 15 ms background read and 11.4 ms
without one, and the time to ready stayed at 52 ms. Prewarming is off by default because it
can read data that no query needs.

With or without `--prewarm`, `serve` shortens the first request in two ways. It runs one
query on an empty in-memory dataset before reporting ready, which clients never see in
logs or metrics. It also reads the executable's code into the page cache in the background.
Requests map the code pages they execute, and kernel fault-around can bring neighbouring pages into the resident set as well. The kernel can
drop the cached pages under memory pressure. The embedded library takes neither step.

#### Query memory pool

The pool limits what all running queries may hold together, so that several queries within
`--query-memory-mb` cannot exhaust the host between them. A request that finds the pool full
waits up to `--query-admission-wait` seconds and then receives `503` with `Retry-After`.

The automatic pool takes half the memory left after the configured caches. Each query starts
with a grant of at most 16 MiB, which cannot exceed the pool or the request's limit. If
explicit cache sizes use up the available memory, the pool has zero capacity and refuses
every query that needs memory. `--total-query-memory-mb 0` turns the pool off.

A SERVICE call to this server's own query endpoint runs in process when its IRI names the
endpoint exactly. It uses the caller's principal, memory grant and deadline, so it does not
wait for a grant of its own. An exact IRI starts with the configured public base URL, or
with the scheme, address and port of the bound listener. `localhost`, `127.0.0.1` and
`[::1]` also match when the listener accepts loopback connections.

Any other name stays an ordinary HTTP request, even if it resolves to this server. So does an
IRI with a query string or a branch. Such a request is admitted separately and can wait for
the pool while its caller holds memory, then answer `503`. [API.md](API.md#query-memory-pool)
describes the pool.

#### Disk spill

Spill lets a streamed query that outgrows its memory budget finish by writing to disk. It is on
by default and covers sorts without LIMIT, groupings, DISTINCT, hash joins and merge joins with
long runs of equal keys. The files go to `--spill-dir` without a name and disappear when the
query ends or the process dies.

| Setting | Behaviour |
|---|---|
| No `--spill` flag | Spill is on. If the directory is unusable, for example on tmpfs or a read-only disk, the server warns and runs without spill. |
| `--spill on` | Startup stops if the directory is unusable or on tmpfs or ramfs. |
| `--spill encrypted` | As `on`, with files encrypted under keys held only in memory. |
| `--spill off` | Query data stays off the disk, and the directory is not opened. |

A sort at 10.5M triples that spilled to a local SSD held about 50 MB, against 580 MB in
memory. It took 0.72 to 0.85 times the in-memory time on one thread and 1.9 to 2.2 times on
eight. [API.md](API.md#disk-spill) has the details.

## Publishing linked data

Register a vocabulary with a namespace and the datasets and graphs that hold its
terms. Serve IRI lookups through `/ld` or `/ld/ns/{prefix}`. The
[resource catalog API](API.md#resource-catalog) manages the registration.

Open `/ld/resources/{id}/doc` to browse a registered vocabulary or dataset, or
`/api/v1/datasets/{ds}/ontology/doc` to document the asserted ontology of a server dataset.
Use `download=true` to save a standalone HTML file. Exporting with an administrator's
session includes all data that session can query, so use a caller with the intended
reader's permissions when preparing a restricted export.

```sh
curl -o anatomy.html 'http://localhost:3030/ld/resources/anatomy/doc?download=true'
curl 'http://localhost:3030/ld/search?q=cardiac&ontology=anatomy&mode=prefix'
```

Point OLS clients at `http://localhost:3030/ols4/api` for search, autocomplete,
ontology metadata and term hierarchy. Supply the same credentials the client would
use for a dataset query. The [publishing API](API.md#linked-data-publishing) lists
the routes and their parameters.

## Command-line tools

Run `sparkles --help` to find commands by task. Use `sparkles help COMMAND` for
arguments or [check the exit status](#cli-exit-status) when scripting.

| Target | How to select it |
|---|---|
| A persistent database owned by the CLI | Use `--store DIR`. Stop any server using the directory before opening it for writes. |
| A dataset on a running server | Use `--server URL --dataset NAME` on commands that support HTTP. For other operations, use the [HTTP API](API.md). |
| RDF files for one query | Use `sparkles query --input FILE --file QUERY.rq` to read the files in memory. |

Use one target per invocation. The command lists show alternatives. Replace
`db`, file names and URLs with the intended targets. Before writing, check the
[branch](#branches-and-merges) and whether the operation replaces existing data.

- [Load RDF](#load-and-query-rdf), [choose inference at query time](#query-asserted-or-derived-facts) or [export a graph](#export-and-clone-a-database).
- [Record a change](#record-a-change), [compare revisions](#reading-a-past-state) or [follow a resource](#track-a-resource-across-commits).
- [Inspect an ontology](#inspect-and-classify-an-ontology), [materialize inferences](#materialize-and-check-inferences), [validate](#validating-with-shacl-and-shex) or [configure a write guard](#managing-the-write-time-guard).
- [Build search indexes](#build-and-inspect-search-indexes), [index vectors](#building-a-vector-index) or [set quotas](#manage-disk-and-server-settings).

### Named instances

An instance names a catalog or a server. Registering a name leaves its datasets
and credentials untouched. The following commands register a managed workspace,
an existing catalog and a remote server.

```sh
sparkles instance add desk --embedded --environment local --layout xdg --dataset main
sparkles instance add archive --data-dir /data/archive --environment local
sparkles instance add test --server https://test.example.org/graphs --environment staging --dataset books
sparkles instance list --format json
sparkles instance set-default test
sparkles instance set-startup desk
sparkles --profile test query 'ASK {}'
sparkles query --server @test --dataset books 'ASK {}'
```

Put `--profile NAME` before the command to select an instance. Commands that have
no profile of their own also accept it after the command. For example,
`sparkles --profile desk query --profile owl-rl --reasoning demand 'ASK {}'`
selects the local catalog and requests OWL RL reasoning. The dataset must exist.
A server option accepts `@NAME` for a remote instance. Bare hostnames still
identify hosts.

An explicit target wins. Where ambient selection applies, `SPARKLES_SERVER`
precedes `defaultInstance`. A query with `--dataset books` can use that default.
A bare query keeps its in-memory fallback. Local inputs, explicit stores,
catalogs and external endpoints bypass instance defaults. Health probes keep
their probe address. Use an explicit target for stored mappings and for writes
such as `update`. On a remote target, `--dataset` overrides `SPARKLES_DATASET`,
which overrides the instance dataset. A branch suffix must agree with `--branch`.

The [configuration reference](reference/configuration.md#named-instances)
describes discovery and layout. Repeat `--config PATH` to compose roots and
select one with `--edit-root PATH` for edits. Edit included definitions in their
own files. Clear references before removing a definition.

If the other layout has data for the same managed name, the CLI reports both
paths before opening a catalog. Use `--data-dir PATH` in place of the profile
to choose one or set an explicit `dataDir` in the definition.

```sh
sparkles instance set-default --clear
sparkles instance set-startup --clear
sparkles instance remove test
```

### Workbench launch

```sh
sparkles ui --profile desk
sparkles ui --browser --server @test
sparkles ui --desktop --store /data/books
```

`sparkles ui` looks for `sparkles-desktop` beside the CLI and on the executable
search path. On macOS it also checks the installed application bundle.
Setting `SPARKLES_DESKTOP_BIN` replaces this search with one absolute executable
path. An empty value or a missing file makes Desktop unavailable. Without
Desktop the launcher opens the system browser. Use either `--desktop` or
`--browser` to require a mode. A failed launch leaves the target unchanged.

An explicit profile, server, catalog directory or store takes precedence over
`SPARKLES_SERVER`, then `startupInstance`, then `defaultInstance`. Without a
selection the launcher opens the local Desktop workspace. Use `--data-dir` for
a catalog or `--store` for one existing database. A single database appears as
`main` in a temporary catalog. Close the current writer before opening it here.

A remote browser opens the deployment's own workbench and signs in there.
For a local browser, enter the terminal code within five minutes. It works once.
The session cookie lasts thirty minutes. Keep the terminal open and press
Ctrl-C to drain the listener and release the workspace.

[Local recovery](../desktop/README.md#local-recovery) requires a managed
workspace opened in Desktop. A browser, a connection to another process,
a registered directory and a temporary store have no recovery controls.

### Running local owners

A busy catalog stays with its current writer. When Sparkles verifies a local
owner, the error includes a connection hint. Repeat the command with the
suggested `--server` in place of the catalog selector. A standalone loopback
server uses its normal [login](#saved-logins). An unverified owner gets no
connection hint.

For an embedded workspace, first choose **File → Share Workspace with CLI**
in [Desktop](../desktop/README.md#sharing-a-workspace). Use the same configuration
and layout in both applications. The unnamed workspace uses `@desktop/desktop`.

```sh
sparkles query --server @desktop/desk --dataset books 'ASK {}'
sparkles query --server @desktop/desktop --dataset main 'ASK {}'
```

Sharing permits queries, updates, loads, patches, dataset statistics and graph
schema reads. Each command uses a short-lived capability from the local owner.
It ignores `SPARKLES_TOKEN`, client certificates and saved logins, even for the
same loopback address. A failed handshake ends the command. Closing the last
window or choosing **File → Revoke CLI Access** ends sharing.

### Saved logins

```sh
sparkles auth login --server @test
sparkles auth status --server @test
sparkles auth migrate --server @test
sparkles auth logout --server @test
```

Login verifies the token before saving it. The CLI, Rust client and
[Desktop](../desktop/README.md#remote-instances) share a login for each
normalized server URL, including its deployment path. A different path needs
its own login. Ordinary CLI requests prefer a nonempty `SPARKLES_TOKEN`.
Login management and Desktop ignore that variable.

The preferred provider is macOS Keychain, Linux Secret Service or Windows
Credential Manager. Login reports the storage class. If the service is absent,
the fallback stores plaintext readable by the account owner. Unlock the
keychain or grant access after a refusal. Sparkles never substitutes an old
file token for an unavailable keychain record.

Login storage stays in `$XDG_CONFIG_HOME/sparkles`, normally
`~/.config/sparkles`, regardless of workspace layout. On Unix the directory
requires mode `0700` and each file requires `0600`. Windows requires a private
access control list. The version 1 `logins.json` index holds metadata and the
saved default. The version 1 `login-journal.json` records which generations
need cleanup after an interrupted replacement or logout. Sparkles retries
cleanup and removes abandoned temporary login files when it next opens
login storage. Only fallback records use version 1 `login-secrets.json`.
Keep these files outside deployment documents and backups.

The CLI still reads private `credentials.toml` logins. Migration or the next
login verifies a fresh entry before changing the index and removing the old
secret. Run `auth migrate` again when a keychain becomes available. Logout
attempts server revocation, forgets the selected login and clears its default.
If revocation fails, revoke the token separately on the server.

### Inspect a build

`sparkles --version`, `sparkles -V` and `sparkles tools version` print the package version
on one line. `sparkles tools version --verbose` and `sparkles --version --verbose` also
show the Git commit, target triple, build profile, server features, allocator and
available parallelism. The format list gives the reader and writer versions for
each file kind and the version range for each settings file.

`sparkles tools version --format json`, `sparkles --version --format json` and
`sparkles -V --format json` print the build details and the complete
`formats` registry used by [migration checks](#upgrading-databases). It needs
no database. A source archive without Git metadata reports `unknown` for
`commit` unless the builder sets `SPARKLES_BUILD_COMMIT` to the full commit ID.

The language bindings report the same members for their own native library.
`features` lists the Cargo features of the binding, whose names match the server's
for shared features.

| Binding | Call | Result |
|---|---|---|
| Python | `sparkles.build_info()` | A `dict` |
| JVM | `Sparkles.buildInfo()` | A Jena `JsonObject` |
| Node.js | `buildInfo()` from `@sparkles-db/engine` | A typed `BuildInfo` object |

```python
import sparkles

info = sparkles.build_info()
print(info["version"], info["commit"], info["target"], info["features"])
```

### Load and query RDF

In an empty directory, load a sample Turtle file into a local store (see [Quick start](get-started/quick-start.md) for the HTTP workflow).
The CSV output has a `title` header and one row, `A book`.

```sh
printf '%s\n' '<https://example.org/book> <https://example.org/title> "A book" .' > books.ttl
sparkles load --create --store books books.ttl
sparkles query --store books --format csv 'SELECT ?title { ?book <https://example.org/title> ?title }'
```

For other inputs, choose a file syntax and a destination. To inspect a plan
without running the query, add `--explain`. Use `--time` for the executed plan
and timing. Use `--progress` to profile a local query. It reports the slowest operator
every second while the query runs. It then prints each operator's rows, time, processor
time, peak memory and spilled bytes and ranks the slowest operators. Both go to standard
error. For a query on a server, see
[live query progress](API.md#live-query-progress).

```sh
sparkles load    --store db data/*.ttl.gz       # parallel bulk load (tdb2.tdbloader)
sparkles load    --store db data.trix data.rt   # TriX and Jena's binary syntaxes, read like the others
sparkles load    --store db people.csv --base http://ex.org/p/ --key id   # CSV and TSV tables, see below
sparkles query   --store db 'SELECT ?s { ?s ?p ?o } LIMIT 10'        # --format text|json|xml|csv|tsv, --explain, --time
sparkles query   --input file.ttl --file q.rq # query files in memory (arq --data)
```

A single `-` reads RDF from standard input. The required `--format` names its
syntax or media type. Other files keep their own syntax. For example, both
commands below read gzip data directly from a pipe.

```sh
cat books.ttl.gz | sparkles load --store books --input-format ttl --receipt json -
cat books.ttl.gz | sparkles load --server http://localhost:3030 --dataset books --input-format ttl --receipt json -
```

On an empty dataset, Sparkles inserts a small first file load or buffered Graph Store
POST into the delta in one transaction. It estimates one quad per 80 bytes after
allowing for compression. A file load above 8,192 estimated quads or a lower configured
bulk threshold builds a base generation. A zero threshold forces a bulk file load.
Reads include the delta immediately. Compaction builds the base statistics and
characteristic sets. Local vector and spatial index creation can also compact the
dataset when its base is empty.

A local load shows its phase, the percentage done and the predicted remaining time on
standard error, and `--quiet` turns this off. With several files, a terminal also shows a
bar for each file, or for up to eight of them and a count of the rest. Backups, dumps,
clones, compactions, index builds, reasoning runs, graph algorithms and view builds draw
the same bar on a terminal. The [command reference](reference/cli.md#progress-on-stderr)
describes the output. A load over HTTP and the background tasks of a server appear in the
[task list](API.md#task-progress) with the same fields, and the **Upload data** panel of the
web console shows the progress of each file.

Standard input streams through the local parser or into one remote request, and local
loads refuse `--parse-mode buffered` on stdin. Operations that need a second pass (such
as `--check`, mixed files and stdin on a remote load, or compression without an HTTP
content coding) stage into temporary files against one shared 8 GiB allowance per load
(`--max-stage-bytes BYTES`), deducting each staged file from the same budget.

When staging OWL functional syntax from stdin, Sparkles counts decoded bytes and reuses
the plain file for preflight and loading. A staging limit failure sends no write. Pass
`--compression brotli` for Brotli on stdin because Brotli has no magic number.

A remote `sparkles load` opens every source before writing. When the server advertises
multipart upload, it sends multiple files in one atomic request with distinct file names
as document bases and per-document blank node labels. Older servers receive one write per
file after local parsing.

Standard error reports each confirmed commit and server counts, while failures list
completed and pending files. If a reply is missing or inconsistent, Sparkles identifies
files with unknown receipts and stops. Check server history before retrying.

`sparkles patch` streams text or binary RDF Patch, with one transaction per
input. A final compression extension such as `.trp.gz` preserves the patch
syntax. Standard input defaults to text and accepts `--format binary`.
Compressed remote patches use the staging limit per patch. Both commands
accept `--receipt jsonl` for a versioned record per confirmed write.
`load --receipt json` requires a single transaction. Receipts go to stdout
and progress goes to stderr. An aborted patch reports the unchanged head.

Remote writes that include stdin make one attempt by default, even if another
option required staging. `--replay-stdin` stages a one-shot stream within
the same limit and permits [the SDK's write retries](#credentials-retries-and-deadlines).
An interrupted write may already have committed. Check the log before repeating it.

`load` reads gzip, zstd, brotli, LZ4, `.xz` and `.bz2` files. The parse mode decides how much of
a document is held in memory:

- **`auto` (default):** parse in parallel where possible. Documents under 128 MiB decompressed for Turtle and TriG, or under 8 MiB for other syntaxes, load into memory whole, while larger documents stream.
- **`streaming`:** always parse with a sequential reader.
- **`buffered`:** allow a whole decompressed document in memory.

`--auto-buffer-bytes BYTES` changes the cutoff for `auto`, and zero skips the size check. The
cutoff applies to each source, so lower it when several loads share a memory budget. In
`auto`, plain Turtle is parsed from a memory-mapped file, and compressed N-Triples and N-Quads
are parsed in bounded parallel blocks. The bulk loader also parses RDF/XML documents of 4 MiB
or more on several threads, including documents that use `rdf:ID`. In `auto`, compressed
documents and streams past the cutoff are cut as they are read, with at most 64 MiB of pieces
in memory. [The API reference](API.md#compression) lists the documents that one thread parses.
Streaming the parse does not reduce the memory that
index building or a transactional change needs.

```sh
sparkles load --store db --parse-mode streaming clusters.rdf.xz
sparkles load --store db --parse-mode auto data.ttl.gz
sparkles load --store db --parse-mode streaming --jsonld-streaming ordered.jsonld.gz
```

Ordinary JSON-LD allows keys in any order, so the parser may hold a large object in
memory. `--jsonld-streaming` reads the streaming profile instead and checks that each
object puts its context and type keys first. Python's `Dataset.load` and `load_files`
also accept `parse_mode="auto"`, `"streaming"` or `"buffered"`, and `auto_buffer_bytes`
sets the automatic cutoff. `format="jsonld-streaming"` selects ordered streaming JSON-LD
for `load` and `sparkles.parse`. Very large terms and the map of blank-node labels still
take memory. [Input parsing and compression](API.md#compression) describes how the
parser is chosen and its limits.

### Query asserted or derived facts

`sparkles query --store` and `sparkles graph stored run` use the dataset's own settings, as the server
does. RDFS on read follows `rdfs.json`, DESCRIBE follows `describe.json`, and the facts that
`sparkles graph reason run` materialized are part of the default graph while `reasoning.json` records them.
These options change the inference for one query:

| Option | Effect |
|---|---|
| `--rdfs FILE`, `--rdfs-graph` | Set RDFS on read for this query. |
| `--reasoning demand` | Derive only the facts this query needs, and leave the materialized graph out. |
| `--profile`, `--rules FILE` | Choose the rules for demand reasoning. The default is the last materialization's profile. A Jena rule file can contain backward rules. |
| `--max-derived N` | Cap the facts that demand reasoning derives. |
| `--reasoning false` | Read asserted data only. |

`--explain` shows a `Derive` node for each pattern that demand reasoning answers. `DESCRIBE`
also derives facts in this mode, and OWL 2 QL first rewrites the `WHERE` clause that selects the
resources. See [query-time reasoning](API.md#query-time-reasoning).

```sh
sparkles query   --store db --rdfs schema.ttl 'SELECT ?s { ?s ?p ?o } LIMIT 10'   # RDFS on read (--rdfs-graph IRI|default)
sparkles query   --store db --reasoning demand --profile owl-rl 'SELECT ?s { ?s ?p ?o } LIMIT 10'   # derive on demand (--rules FILE, --max-derived N)
sparkles query   --store db --describe scbd 'DESCRIBE <http://ex.org/a>'   # cbd|scbd|outgoing, --describe-labels
sparkles query   --store db --aggregate-errors spec 'SELECT (MIN(?v) AS ?m) { ?s ?p ?v }'   # jena (default)|sparkles|spec
```

### Record a change

Apply SPARQL updates or RDF Patch files directly to a local database.

```sh
sparkles update  --store db 'INSERT DATA { <urn:book> <urn:title> "A book" }' # also LOAD <http…>
sparkles patch   --store db changes.rdfp        # apply RDF Patch files, one commit per file
```

`sparkles patch` applies RDF Patch files to a database, one commit per file, as the
patch endpoint applies them, and prints each commit as `sparkles update` does. `-` reads
standard input. A file ending in `.trp` is in the binary form and any other in the text
form, as Jena names them, unless `--format text|binary` says otherwise. With `--server URL
--dataset NAME` the files go to the server's `/{ds}/patch` instead.

`sparkles update`, `sparkles load` and `sparkles patch` take `--message TEXT`, which is stored with the
commit they make and shown by `sparkles log` and `/api/v1/datasets/{ds}/commits`. With `--server`, the
message travels in the `Sparkles-Commit-Message` header, and each file that `load` sends
becomes its own commit with the same message. A message is at most 1024 bytes of UTF-8
with no control characters.

```sh
sparkles update --store db --message 'Add a title' 'INSERT DATA { <urn:book> <urn:title> "Second edition" }'
sparkles load   --server http://localhost:3030 --dataset ds --message 'Nightly import' data.ttl
sparkles log    --store db                      # the message follows each commit's columns
```

A commit that skipped the dataset's write-time validation, through `--no-validate` or an
HTTP bypass, shows `[unvalidated]` before its message in `sparkles log`.

### Reading a past state

Past states are read with `--at`, which takes a commit number, `commit:N`,
`time:<RFC 3339>` or `snapshot:NAME`. Every commit since the last compaction or bulk
commit can be read, and `sparkles log` marks them with `*`. A named snapshot or the
retention window keeps older ones. `sparkles diff` shows the quads added and removed
between two states, and `--format json`, `--format count` or `--format patch` change its
output. `patch` writes an RDF Patch that Jena's tools read, and `patch-binary` writes it
as RDF Thrift.

Continue the [one-book example](#load-and-query-rdf) with the server stopped.
Pin the state before adding a second book. The current count is `2` and
the snapshot count stays `1`. The diff shows the added title.

```sh
sparkles branch snapshot create --store books one-book
sparkles update --store books 'INSERT DATA { <https://example.org/second> <https://example.org/title> "Another book" }'
count='SELECT (COUNT(*) AS ?n) { ?book <https://example.org/title> ?title }'
sparkles query --store books --format csv "$count"
sparkles query --store books --at snapshot:one-book --format csv "$count"
sparkles diff --store books --from snapshot:one-book --to head
```

For other databases, choose a retained commit or snapshot before exporting,
cloning or changing retention. The following commands illustrate the options.

```sh
sparkles query    --store db --at snapshot:release-1 'SELECT ?s { ?s ?p ?o } LIMIT 10'
sparkles dump     --store db --at time:2026-09-30T14:00:00Z > then.nq
sparkles dataset clone    --store db --to sandbox --at commit:40
sparkles diff     --store db --from snapshot:release-1 --to head --graph http://ex.org/g
sparkles diff     --store db --from 40 --to head --format patch > changes.rdfp
sparkles branch snapshot create   --store db release-1 --note 'before the migration'
sparkles branch snapshot create   --store db tmp --expires 7d
sparkles branch snapshot create   --store db hot --at commit:40 --warm   # kept materialized
sparkles branch snapshot history  --store db        # show retained generations, pins and retention
sparkles branch snapshot gc       --store db        # expire pins, make scheduled ones, collect, prune
```

Inspect or update retention windows, pin schedules and the commit catalog horizon on a
running server via `GET` and `PUT /api/v1/datasets/{ds}/settings/retention`:

```sh
curl -X PUT http://localhost:3030/api/v1/datasets/db/settings/retention \
  -H 'Content-Type: application/json' \
  -d '{"keepAge":"7d","maxBytes":21474836480,"schedules":[{"prefix":"daily-","every":"1d","keepLast":7}],"catalog":{"keepCommits":100000,"keepAge":"90d"}}'
```

A running server does the work of `branch snapshot gc` every minute. `catalog` sets how
long the commit catalog keeps the metadata of commits that can no longer be read. Without
it, every commit stays listed. Over HTTP the same features are `?at=`, `GET /api/v1/datasets/{ds}/diff`,
`/api/v1/datasets/{ds}/snapshots` and `/api/v1/datasets/{ds}/settings/retention`
([API: Point-in-time reads and snapshots](API.md#point-in-time-reads-and-snapshots)).

### Track a resource across commits

`sparkles log --changes` lists the recorded changes of a subject, predicate, object or graph
across commits, with each commit's time, author and message. It reads the change log,
which keeps the changes after a compaction too
([API: History queries](API.md#history-queries)).

```sh
sparkles log --changes --store db --subject http://example.org/alice
sparkles log --changes --store db --predicate http://example.org/price --from time:2026-10-01T00:00:00Z
sparkles log --changes --store db --subject http://example.org/alice --desc --limit 1   # the last change
```

With `--periods` the command lists the range of commits during which each quad held, in
place of its changes. An open end is printed as `now`, and a bound that the log cannot
tell as `?`.

```sh
sparkles log --changes --store db --subject http://example.org/alice --periods
```

The same queries run in SPARQL through `SERVICE <urn:x-sparkles:history#changes>` and
`SERVICE <urn:x-sparkles:history#periods>`, and over HTTP as `GET /api/v1/datasets/{ds}/changes`.

A server also offers a change feed, `GET /api/v1/datasets/{ds}/change-feed?after=N`. It lists the commits after
commit N with their changes, as JSON or as one RDF Patch per commit. With `wait=30` a
request waits for the next commit, and with `Accept: text/event-stream` the commits arrive
as server-sent events that resume after the last one a client saw. `graph=IRI` limits the
feed to the commits that touch one graph
([API: Change feed](API.md#change-feed)).

```sh
curl 'http://localhost:3030/api/v1/datasets/ds/change-feed?after=41&wait=30'
curl -H 'Accept: application/rdf-patch' 'http://localhost:3030/api/v1/datasets/ds/change-feed?after=41'
curl -N -H 'Accept: text/event-stream' 'http://localhost:3030/api/v1/datasets/ds/change-feed?after=41'
curl 'http://localhost:3030/api/v1/datasets/ds/change-feed?after=41&graph=http://example.org/staff'
```

The global flag `--commit-digests` makes a command record a change digest with every
commit of the databases it opens. A database keeps the setting once it is on, so later
commands and servers record digests too. See [API: Commits](API.md#commits).

### Export and clone a database

`sparkles dump` writes N-Quads by default, from one snapshot. `--at` dumps a past state.

The syntax comes from `--format` or the extension of `--output`. The choices are TriG, N-Triples,
Turtle, JSON-LD, RDF/XML, TriX, RDF Thrift (`rt`), RDF Protobuf (`rpb`) and RDF/JSON (`rj`). A
further extension such as `.gz` compresses the output. Turtle, TriG and RDF/XML declare the
dataset's prefixes.

`--graph default` or `--graph IRI` selects a graph, and repeating it selects several. A syntax
without graph names needs one graph or `--merge`, which writes all selected triples to the
default graph.

With `--server URL --dataset NAME`, the dump comes from the server's Graph Store endpoint. When
the endpoint cannot return that selection in that syntax, the command reads N-Triples or
N-Quads and converts them locally. Separate graph requests are pinned to one commit. If history
retention is short, concurrent writes can expire that commit and the server returns `410 Gone`.

An `--output` file replaces an existing one only after the new file is complete and synchronized.
Standard output can contain a partial dump after a failure, and the diagnostic reports the
bytes confirmed. `--max-bytes` limits the encoded output, including any compression footer.

A dump, backup, `sparkles branch git export` or `sparkles branch git write-tree` can check the licences in the
resource catalog. `--license-policy warn`, the default, prints a warning for data whose licence
blocks redistribution. `--license-policy enforce` refuses the export.

For databases under `DATA/databases/NAME`, the commands find `resources.json` in the server data
directory. For an attached database, give `--license-catalog DATA`, and `--license-dataset NAME`
if its name differs from the directory name. Offline `sparkles backup policy run` applies the
policy to each backup it creates, using the catalog in its `--data-dir` directory. A remote dump
uses the server's policy, and can request enforcement from a Sparkles version that supports the
licence policy header.

```sh
sparkles dump    --store db > dump.nq
sparkles dump    --store db --output dump.nq.zst   # compression from the extension, or --compress
sparkles dump    --store db --output dump.trig.gz  # syntax from the extension too, or --format
sparkles dump    --store db --format ttl --merge   # every graph as one Turtle graph
sparkles dump    --store db --format nt --graph http://ex.org/g   # one graph's triples
sparkles dump    --server URL --dataset ds --output ds.rt   # a server's dataset, in RDF Thrift
sparkles branch git write-tree --store db --output tree/  # canonical per-graph Turtle/N-Quads tree (--branch, --at, --syntax)
sparkles branch git verify     --dir tree/           # stream-verify manifest, layout, checksums and RDF (--no-checksums)
sparkles branch git export     --store db --output repo/  # export branch history to Git (--branch, --git-branch, --mode commits|squash)
sparkles dump    --store db --format nq --compress zstd --output-dir backups/   # N-Quads backup; --compress gzip --level 9, --threads 8
sparkles dataset clone   --store db --to sandbox        # independent copy with a new dataset ID
sparkles dataset clone   --store db --to fork --jobs copy  # with its job records, unfinished work paused
sparkles dataset clone   --store db --to part --graph default --graph 'http://ex.org/g/*'
```

### Materialize and check inferences

The `sparkles graph reason` family handles rule materialization, read-only export,
consistency checks, entailment diffs, explanations, OWL 2 classification and DL queries:

- **Local materialization (`graph reason run`):** writes derived facts using `auto`
  profile selection when no profile or rules file is given, and `--check` runs
  consistency diagnostics after materialization.
- **Remote materialization (`graph reason run --server`):** defaults to RDFS when no
  profile or rules file is given and rejects `--check`.
- **Read-only checks and export:** `graph reason diagnostics` runs consistency checks
  without writing, and `graph reason export` prints exact counts with `--count-only` or
  streams derived N-Triples to `--output` without modifying the local database.

The CLI rejects retired spellings such as `sparkles infer`, `graph ontology classify` and
`graph ontology dl-query`. Run `sparkles help --search infer` or
`sparkles help --search ontology` to map old flags and subcommands.

```sh
sparkles graph reason run --store db --profile owl-rl    # materialize inferences, updating the last run when it can
sparkles graph reason run --store db --profile owl-rl --full   # materialize in full
sparkles graph reason run --store db --profile owl-rl --check  # materialize, then check
sparkles graph reason export --store db --profile owl-rl --count-only --format json   # exact derived counts without writing
sparkles graph reason export --store db --profile owl-rl --output derived.nt          # stream derived N-Triples to a file or stdout (-)
sparkles graph reason status   --store db             # are the inferences up to date?
sparkles graph reason diagnostics --store db          # check the current data (exit 1 on violations)
sparkles graph reason explain   --store db --why 'ex:tom a ex:Animal'   # derivation trees of an inferred triple (exit 1 on none)
sparkles graph reason run --store db --profile owl-rl --threads 8   # evaluate the rules on 8 threads
sparkles graph reason run --store db --profile rdfs --max-inferred 200000000   # allow 200 million derived triples
sparkles graph reason run --store db --vocab geosparql --geo-default-geometry   # + GeoSPARQL axioms, default geometries
sparkles graph reason run --store db --ontology-graph http://ex.org/onto --imports fetch   # input graphs and owl:imports
```

`sparkles graph reason run` updates the materialization that `reasoning.json` records when its
rules are the same and monotonic and the commit diff still reaches its commit. It reads
the previous closure from the database, removes what the removed triples no longer
support and derives what the added triples support. It prints whether the run was
full or incremental and, for a full run that could have been incremental, why
([API.md](API.md#reasoning-status-and-diagnostics)).

A run reads the default graph and the graphs its `owl:imports` lead to, unless
`--data-graph` and `--ontology-graph` name other graphs. `--imports none|dataset|fetch`
decides what happens to imports, and with `fetch` the missing ones are loaded into the
database, each into the graph named by its IRI, as `LOAD` would. `--location-mapping
FILE` reads a Jena location-mapping file, and `--refresh-imports` loads the fetched
imports again. A run without these options reads the graphs the recorded status names
([API.md](API.md#input-graphs-and-imports)).

### Inspect and classify an ontology

Classification includes assertions by default. Pass `--no-assertions` for terminology alone.
See [OWL 2 classification](features/owl-classification.md),
[pinned kept reads](API.md#reading-a-kept-classification) and
[automatic classification after restart](API.md#automatic-classification).

Use `summary`, `axioms` or `entities` for inspection. `edit` commits the
specified changes. Examples with `ex:` assume the dataset declares that prefix.

```sh
sparkles graph ontology summary  --store db --inferences   # OWL 2 header, axiom and entity counts, unmapped triples, inference freshness
sparkles graph ontology axioms   --store db --type SubClassOf --about http://ex.org/Person   # functional-style syntax (--format json|owx|omn|obo|obographs, --inferences)
sparkles graph ontology entities --store db --kind Class --inferences   # list declared or inferred entities (--format text|json)
sparkles graph ontology entity   ex:Professor --store db --assertions --inferences   # entity report by IRI or prefixed name (--format text|json)
sparkles graph ontology check    --store db --profile el,rl --inferences   # OWL 2 profile checks (exit 1 when outside one)
sparkles graph ontology check   onto.ttl --profile all     # check a file without a database
sparkles graph ontology edit    --store db --add new.json --remove old.json   # JSON axioms, in one commit
```

For OWL functional-style syntax (`.ofn`) and OWL/XML (`.owx`), `sparkles graph ontology`
and `el_classify` require RFC 3987 IRIs by default. The `--iri-mode strict|lenient`
option overrides `SPARKLES_IRI_MODE`. Both accept either value in any letter case.
In lenient mode, the reader retries an invalid IRI after percent-encoding illegal
characters as UTF-8 bytes. For example, `<urn:class[A]>` becomes
`<urn:class%5BA%5D>`. Valid IRIs, existing escapes and quoted text stay unchanged.
An IRI that still fails validation raises the original error. The separate
`--mode` option controls how RDF triples map to OWL axioms.

Classification reports a taxonomy. Check the result for unsatisfiable classes
or partial coverage before relying on it. `--target` writes to a named graph.

```sh
sparkles graph reason classify --store db --format text   # OWL 2 taxonomy (exit 1 when unsatisfiable)
sparkles graph reason classify --store db --no-assertions   # the terminology alone, without the assertions
sparkles graph reason classify go.ofn > go-taxonomy.ofn  # classify a file without a database (--format ofn|owx|omn|obo|obographs)
sparkles graph reason classify go.ofn --el-only --format text   # OWL 2 EL rules alone: ELK's taxonomy
sparkles graph reason classify --store db --target http://ex.org/taxonomy   # write the taxonomy to a graph
sparkles graph reason classify dl.ofn --timeout 10 --partial --format json   # what 10 s proved (exit 2 when partial)
sparkles graph reason dl-query "partOf some Cell" --store db                   # DL query in Manchester syntax (--syntax functional|json, --file, --server)
sparkles graph ontology parse "partOf some Cell" --store db --format ofn         # parse Manchester syntax (--as axiom|dataRange|individual|literal)
sparkles graph ontology guards --store db > guards.ttl                           # axioms that data can break as closed-world SHACL shapes (--file, --server)
sparkles graph ontology module --seed http://ex.org/Nucleus --kind bot --store db   # the axioms that preserve every entailment over the seed (--file, --server)
sparkles graph ontology module --seed http://ex.org/Nucleus --seed http://ex.org/Cell --file go.ofn --evaluate --slice retrieved.ttl   # entailments each slice keeps
```

`sparkles graph ontology guards` prints the [shapes](API.md#ontology) and lists on standard error
the axioms they do not enforce, with the reasons. `--severity warning` or `info` lowers
their severity. The file is an ordinary shapes graph that a write guard takes:

```sh
sparkles config set validation --store db --mode reject --shapes guards.ttl
```

`sparkles graph ontology module` prints a locality module as a functional-style document, and
`--format json` prints the [API's answer](API.md#ontology). `--evaluate` classifies the
ontology and its `bot`, `top` and `star` modules, the axioms that mention a seed entity,
and the file `--slice` names. It reports how many of the subsumptions, unsatisfiable
classes and individual types over the seed each of them keeps, and lists the first that
each loses. The evaluation classifies the whole ontology, so it runs on a database or a
file and is refused with `--server`.

For standalone files, choose the output syntax by extension. Chained
operations pass their result to the next operation in the same process.
Sparkles exposes these pipelines under `sparkles graph ontology` and through
the top-level `sparkles robot` front door, which implements the seven
supported ROBOT 1.9.11 subcommands (`reason`, `reduce`, `relax`,
`materialize`, `convert`, `extract`, and `validate-profile`) with in-memory
chaining. Two behaviors intentionally differ from ROBOT 1.9.11:
`validate-profile` defaults to OWL 2 DL and covers EL, QL, RL, and DL
instead of OWL Full, and `convert` allows repeated `--output` paths as well
as intermediate chaining.

```sh
sparkles robot reason --reasoner ELK --input go.owl relax reduce --output release.ofn
sparkles robot convert --input go.ofn --output go.owl
sparkles robot extract --input go.ofn --method BOT --term GO:0005634 --output module.ofn
sparkles robot validate-profile --input go.ofn --profile EL
sparkles graph ontology reason --input go.owl --output go-reasoned.ofn   # robot reason: writes .ofn, .owx, .omn, .obo, .json, .owl, .ttl or .nt (optional .gz)
sparkles graph ontology reason --input go.owl --reasoner ELK --output go-elk.obo   # OWL 2 EL rules alone, writing OBO 1.4
sparkles graph ontology reason --server http://localhost:3030 --dataset vocab relax reduce --output release.ofn
sparkles graph ontology reduce --server http://localhost:3030 --dataset vocab --write-back
sparkles graph ontology reduce --input x.owl --output y.json   # robot reduce: without the entailed subclass axioms, writing OBO Graphs JSON
sparkles graph ontology relax  --input x.owl --output y.owx    # robot relax: subclass axioms from equivalences, writing OWL/XML
sparkles graph ontology reason --input x.owl relax reduce --output y.omn   # a chain in one process, writing Manchester OWL syntax
sparkles graph ontology materialize --input go.owl --term BFO:0000050 --output y.ofn   # robot materialize: direct part-of superclasses
sparkles graph ontology materialize --input x.owl --term-file terms.txt reduce --output y.ofn   # properties from a file, then reduce
```

### Build and inspect search indexes

Build, inspect and manage full-text indexes, spatial indexes and CJK tokenizing dictionaries from the CLI.

```sh
sparkles index text build --store db --predicate http://www.w3.org/2000/01/rdf-schema#label --language en
sparkles index text status --store db
sparkles index geo build --store db --wgs84
sparkles index geo rebuild --store db
sparkles index text dict fetch ja-dict
sparkles index text dict install zh-dict --from dict.txt --license LICENSE
sparkles index text dict list --format json
```

The operations below apply to text and spatial indexes. `sparkles index --help` lists the other
index families.

- **`build`:** enable a missing index with default settings and save the configuration. Passing configuration flags enables or reconfigures the index and builds it before returning.
- **`rebuild`:** rebuild with the saved configuration, or enable with defaults if missing. Passing configuration flags behaves like `build`.
- **`status`:** print JSON status on standard output. Spatial status waits for the index first.
- **`disable`:** remove saved settings and index files.

`status` opens the database, so it can create a missing one and recover pending index state,
including promoting pending text settings to `text.json`. Build and rebuild summaries go to
standard error.

When a persistent dataset opens with a missing or damaged text index, Sparkles rebuilds
the index in the background. RDF queries and writes keep working. Text queries return
`503` until the index is ready, and its state is `rebuilding` or `failed`. A disabled
index answers `400`. `sparkles index text build --store DB` completes a pending rebuild or
retries a failed one.

Closing the dataset, disabling text search or changing its configuration cancels the rebuild
and waits for its cleanup. A rebuild that is already publishing its files finishes that step
first. See [full-text search](API.md#full-text-search).

`sparkles index geo build` reports the existing spatial index after opening the database
when it is already enabled and no configuration flags are given. Give it the same
`--geo-crs` file as the server, or literals in those CRSs are left out of the index and
the server rebuilds it when it opens the database. The `index geo` operations
exit 2 in builds without `geo`. The `index text` operations likewise exit 2
in builds without `text`.

The `ja-dict`, `zh-dict` and `ko-dict` analyzers need dictionaries that `sparkles index text dict`
installs, in a build with the `text-cjk-dict` feature. `fetch` downloads a pinned source, checks
its SHA-256, compiles it and installs it with its license.

| Dictionary | Source for `fetch` | Accepted by `install --from` |
|---|---|---|
| `ja-dict` | IPADIC 2.7.0, with the entry for `令和` that Lucene adds | A MeCab directory |
| `ko-dict` | mecab-ko-dic 2.0.3, which Lucene's Nori is built from | A MeCab directory |
| `zh-dict` | Lucene 9.11.1 SmartCN | A Lucene jar, a directory with `coredict` and `bigramdict` in `.mem` or `.txt` format, or a legacy word-frequency file |

`sparkles index text dict install-user ja-dict --from words.csv` installs a UTF-8 Kuromoji user
dictionary. For Nori, the command takes `ko-dict` and a UTF-8 word list.

An install writes `NAME.sdict`, the license and `NAME.json` to `--dir`, to `--data-dir DATA` as
`DATA/text-dicts`, or to `$SPARKLES_TEXT_DICTS`. Commands look for dictionaries in these places:

- `serve` reads `--text-dicts`, which defaults to `DATA/text-dicts`.
- `index text` reads `--text-dicts` or `$SPARKLES_TEXT_DICTS`.
- Other commands that open a dataset with such an index read `$SPARKLES_TEXT_DICTS`.

The server keeps each dictionary it uses in memory. When an installed dictionary has changed, a
store rebuilds its text index the next time it opens.

#### Migrating index configurations to the admin API

A text or spatial `PUT` returns `202` and a build task. Check the task before
using the index. A configuration version the server cannot read returns `400`
before it starts a build. Existing files remain in place.

- `PUT /api/v1/datasets/{ds}/indexes/text` accepts an unversioned object or a `text.json` object
  with `format` equal to 1. Omitting `languages` leaves language stemming off.
  A change to this default requires measurements of stemming and rebuild costs.
- `PUT /api/v1/datasets/{ds}/indexes/geo` accepts `formatVersion` 1. An old `geo.json` without
  `wgs84` keeps that option off on disk. Send `"wgs84": false` explicitly to
  preserve that behaviour because a new request defaults to true.
- `PUT /api/v1/datasets/{ds}/indexes/vector/{name}` takes one definition from the `indexes` map in
  `vector.json`. Send each entry under its own name. Sending the whole file
  returns `400`. Creation returns `201` and replacement returns `200`. Both
  responses include `index` and `task`.

### Building a vector index

`--quantization` selects HNSW traversal precision. The default is `sq8`, also
spelled `i8`. The other choices are `f32`, `f16`, `bq` and `pq`. An exact-only
index with `--no-hnsw` takes no traversal setting.

Create, inspect and populate named HNSW vector indexes locally or against a running server.

```sh
sparkles index vector create --store db --name emb --predicate http://example.org/emb   # dimension of the loaded vectors
sparkles index vector list --store db
sparkles index vector status --server URL --dataset NAME --name emb
sparkles index vector create --store db --name docs --predicate http://example.org/emb --dim 768 \
    --embed-url http://127.0.0.1:11434/v1/embeddings --embed-model nomic-embed-text \
    --embed-from http://www.w3.org/2000/01/rdf-schema#label
sparkles index vector embed --store db
sparkles index vector reembed --store db --name docs
```

`sparkles index vector create` saves a named index in `vector.json`, builds it and waits for the
build. `rebuild` rebuilds a named index from RDF, `drop` removes its configuration and files,
`list` prints a table and `status` prints JSON.

Without `--dim`, `create` takes the dimension from the first valid vector in the first 4,096
rows of the predicate. On a server it can also take it from a loaded local embedding model named
in `--embed-config`, even before any vectors exist. Pass `--dim` when neither is available. A
local `create` without `--dim` opens only an existing database.

With the `auth` build feature, `create`, `rebuild`, `drop`, `list`, `status` and `reembed`
accept `--server URL --dataset NAME` in place of `--store`. `embed` runs only on a local
database. See [vector indexes](API.md#vector-indexes).

The web UI manages the same indexes. The dataset page has a card for each index, and an
admin of the dataset can create, edit, rebuild and drop indexes there. Anyone who can
read the dataset can measure an index's recall from its card. The **Similar** page
(`/ui/similar`) searches an index from an entity's vector or from a pasted vector, with
controls for k, the metric, `ef` and exact search, and it shows how the server ran each
search.

### Manage disk and server settings

Inspect the store before scheduling maintenance. `sparkles log` and
`sparkles dataset verify` can inspect a database held by a server. Run compaction
against a stopped database or through its server.

```sh
sparkles dataset stats --store db --patterns
sparkles log --store db
sparkles diff --store db --from 41 --to 42
sparkles dataset verify --store db
```

Run `sparkles dataset compact --store db` to merge updates into a new generation.
Add `--if-due` to respect the [automatic compaction policy](#automatic-compaction).
For a disk limit, `sparkles config show quota --store db` prints the quota. Set a new
limit with `--max-mb`, use `0` for unlimited storage or restore the default
with `--default`.

```sh
sparkles config set quota --store db --max-mb 10240
sparkles config set quota --server URL --dataset db --max-mb 10240
sparkles config set compaction --store db  deltaRatio=0.02
sparkles config set describe --store db  mode=scbd
```

Use `sparkles auth login` for remote queries, updates and loads.
`sparkles server ready 127.0.0.1:3030` checks `/api/v1/server/ready` and exits with status 0
on HTTP `200`. For a single dataset, use [the named readiness check](#endpoints-and-operations).

### Shell completions and man pages

`sparkles tools completions SHELL` prints a completion script for `bash`, `zsh`, `fish`,
`elvish` or `powershell`. The scripts complete subcommands, flags and the values of flags
that take one of a fixed set, and they come from the same definition as `--help`, so they
match the binary that printed them. Write the script where your shell looks for
completions:

```sh
sparkles tools completions bash > ~/.local/share/bash-completion/completions/sparkles
sparkles tools completions zsh > ~/.zfunc/_sparkles      # a directory in $fpath
sparkles tools completions fish > ~/.config/fish/completions/sparkles.fish
sparkles tools completions powershell >> $PROFILE
```

`sparkles tools man --dir DIR` writes a man page for `sparkles` and one for each subcommand,
such as `sparkles-serve.1` and `sparkles-auth-login.1`. Without `--dir` it prints
`sparkles.1`. The Nix package installs the bash, zsh and fish completions and the man
pages, so `man sparkles-serve` works after `nix profile install`.

`sparkles tools openapi` prints the OpenAPI 3.1 description of the HTTP API, and
`--format yaml` prints it as YAML. A running server serves the same document at
`/api/v1/openapi.json` ([API.md](API.md#openapi-description)).

`SPARKLES_IO_HINTS=off` maps the index and vocabulary files without access hints, so
a page fault uses the device's normal read-ahead policy. With hints enabled, each
scan targets 4 MiB of compressed bytes requested ahead. A refill counts existing
unconsumed advice and coalesced gaps in that budget. Whole-block progress can
extend it through one next block and its bridged gap of at most 64 KiB. The target
measures requested coverage. Cached columns evicted before consumption receive
fallback advice at the block they need. An index build sends its permutation and
vocabulary files to the device as it writes them.

`SPARKLES_UI_DIR=DIR` makes the server read the web UI from a UI build directory, such as
`ui/build`, instead of the copy embedded in the binary. The Nix package sets it to its UI
build, so that its binary needs no UI at compile time.

`sparkles graph schema --store db --format void` prints the schema report as a VoID description
in Turtle, and `--format turtle` adds the declared RDFS/OWL schema. The server answers
`GET /api/v1/datasets/{ds}/schema` the same way when the request asks for Turtle or another RDF syntax
([API.md](API.md#schema-discovery)).

### Constraints next to the counts

The schema report keeps what the data shows apart from what its SHACL shapes require.
When a database has write-time SHACL validation, `sparkles graph schema` ends with the
constraints of its shapes per class, and each line says whether a write that breaks the
constraint is refused, committed with a warning, or not checked at all. `--shapes` names
other shapes graphs to read, and `--shapes none` leaves the constraints out.
`--subject-classes` adds, under each predicate, the classes of its subjects with their
triple counts:

```sh
sparkles graph schema --store db                                     # counts, then the guard's constraints
sparkles graph schema --store db --shapes http://example.org/shapes  # constraints of a shapes graph
sparkles graph schema --store db --subject-classes                   # which classes use each predicate
```

An observed `max/subject 1` only describes the current data. A constraint such as
`max 1  [reject-on-write]` is what stops the next write from adding a second value. The
server gives the same layer in `GET /api/v1/datasets/{ds}/schema` and `GET /api/v1/datasets/{ds}/schema/constraints`,
and the UI's schema browser shows it as SHACL chips next to the observed counts
([API](API.md#constraints-layer)).

### What each class uses, and what changed

`--profiles` lists, for each class, the predicates its instances use, and `--diff`
compares the schema of two states of the database:

```sh
sparkles graph schema --store db --profiles                        # every class
sparkles graph schema --store db --profiles --class http://ex.org/Person --format json
sparkles graph schema --store db --diff 41                         # from commit 41 to the head
sparkles graph schema --store db --diff snapshot:before-import --to commit:57
```

A profile line such as
`<http://ex.org/name>  instances 1890/2000  triples 2210  values 1..3  string 2210`
shows that 1,890 of 2,000 people have a name and one person has three. An arrow lists
value classes, and a leading `←` marks an incoming predicate pointing at the class's instances.

A diff prints one line per added or removed class or predicate, plus changed counts,
declarations or labels (such as `~ class http://ex.org/Person: observed.instances 2000 -> 2004`).
Both states must remain readable as for `query --at`. The same data is served at
`GET /api/v1/datasets/{ds}/schema/profiles` and `GET /api/v1/datasets/{ds}/schema/diff`,
and appears in the UI schema browser and its **Compare** dialog
([API](API.md#class-profiles)).

### CLI exit status

An exit status of `0` means the command completed successfully. A successful SPARQL ASK
query returns `true` or `false` in its result and exits `0` in either case. The meaning
of a nonzero status depends on the command.

| Command | Status | Meaning |
| --- | --- | --- |
| Commands parsed by the CLI | `2` | The invocation has an unknown option or another usage error. |
| `check` | `1`, `2` | Errors or a failed check use `1`. A check that found only warnings uses `2`. |
| `graph validate shacl`, `graph validate shex`, `graph reason diagnostics` | `1` | The reported data do not conform or have a finding. Inference checks and `graph reason run --check` use `2` for an incomplete check. |
| `compare` | `1`, `2` | Different RDF graphs use `1`. A comparison error uses `2`. |
| `fmt --check`, `lint` | `1`, `2` | A formatting change or lint finding uses `1`. A tool error uses `2`. |
| `merge`, `revert`, `cherry-pick` | `2` | Conflicts prevent the operation from completing. |
| `update`, `load`, `patch`, `graph reason run` with `--dry-run` | `0`, `1` | An admitted or no-change write uses `0`. A refusal uses `1` with the preview on standard output. An operational error uses `1` with diagnostics on standard error. |
| Local `update` or `load` rejected by the validation guard | `3` | The guard refused the write. See the findings on standard error. |
| Remote `update`, `load`, or `patch` rejected by the server | `1` | The HTTP refusal is a command error. See the returned status and message on standard error. |
| `memory` | `3`, `75` | A partial operation uses `3`. An unreachable server uses `75`. |
| Backup and branch operations with interrupt handling | `130` | The operation was interrupted. |

Use a command's documented result format for scripts. `query --format json` emits a
SPARQL results document, and `check --format json` emits an integrity report. Some
commands use the same nonzero status for an operational error and a negative result.

### JSON-LD forms

`convert`, `dump` and `query` write JSON-LD expanded, compacted, flattened or framed with
`--jsonld-mode`, which selects JSON-LD as the output syntax. `query` accepts it for
CONSTRUCT and DESCRIBE.

```sh
sparkles tools convert data.ttl --jsonld-mode compact                 # declare the prefixes of the data
sparkles tools convert doc.jsonld --jsonld-mode expand                # expand an existing document
sparkles dump --store db --jsonld-mode flatten --context ctx.jsonld -o db.jsonld
sparkles query --store db --jsonld-mode frame --frame person.jsonld \
  'CONSTRUCT WHERE { ?s ?p ?o }'
sparkles tools convert doc.jsonld --jsonld-mode compact --context ctx.jsonld \
  --jsonld-context https://schema.org/=schema.jsonld            # supply a remote context
```

`--context FILE` applies to `compact` and `flatten`, and `--frame FILE` is required by
`frame`. Remote contexts are never fetched. `--jsonld-context IRI=FILE` supplies one from a
file and can be repeated, and a document that names any other remote context is refused.

`convert` transforms a single JSON-LD input as a document, without converting it to RDF.
Several inputs, another input syntax, `--merge`, `--check` and `--lenient` go through RDF,
where a JSON-LD document loses data that has no RDF meaning. The registered contexts apply
there too. `--count`, `--sink` and
`--validate` cannot be combined with `--jsonld-mode`.

The forms are built in memory, up to an estimated 4 GiB, while plain JSON-LD output
streams. With `--server`, the command reads the data from the server and builds the form
locally.

### File tools

These [file tools](specs/G05-command-line-tools.md) work on files and endpoints.
They match Jena's `riot`, `qparse`, `uparse`, `rdfdiff`, `rdfcompare`, `iri`, `langtag`,
`rsparql`, `rupdate`, `rset` and [`rdfpatch`](specs/F10-replication.md). The `convert`
and `compare` commands also accept Jena's names as aliases.

```sh
sparkles tools convert data.ttl.gz --output nt      # stream to N-Triples (default output: N-Quads)
sparkles tools convert --syntax ttl --output trig < in # standard input needs --syntax, else N-Quads
sparkles tools convert data.trig --output ttl --merge   # named graphs into the default graph
sparkles tools convert big.nt --output nq --compress zstd > big.nq.zst   # --compress alone is gzip
sparkles tools convert --count *.ttl                # triples (or quads) per file and a total
sparkles tools convert --validate data.ttl          # syntax errors and term warnings, exit 1 on any
sparkles tools convert --check data.ttl > out.nq    # convert, and warn about IRIs and language tags
sparkles tools convert data.trix --output ttl       # Jena's TriX, RDF Thrift, RDF Protobuf and RDF/JSON too
sparkles tools convert -r data/ -o all.nq.zst       # a directory tree into one file
sparkles tools convert -r data/ --out-dir nt/ --format nt -j 4   # one file per input, 4 at a time
sparkles tools convert -r data/ --include '*.ttl' --exclude 'drafts/**' --count
sparkles tools convert people.csv --base http://ex.org/p/ --key id --output ttl   # CSV and TSV tables
sparkles load --store db --check --strict data.ttl   # the same checks before a load
sparkles tools parse-query 'SELECT ...'                  # the query, formatted
sparkles tools parse-query --print algebra,plan --query q.rq  # SPARQL algebra (SSE) and the physical plan
sparkles tools parse-query --syntax sparql --query q.rq  # strict SPARQL, without ARQ's extensions
sparkles tools parse-update --print algebra 'DELETE ...'  # the update as SPARQL algebra
sparkles tools compare a.ttl b.nt                   # exit 0 when isomorphic, 1 with a diff, 2 on errors
sparkles tools iri '<http://Example.org:80/a/../b>' # components, normal form, warnings
sparkles tools langtag en-us zh-yue-HK en--ltr      # subtags, canonical case, warnings
sparkles query --endpoint --service https://query.wikidata.org/sparql --query q.rq --format csv
sparkles update --endpoint --service http://localhost:3030/ds/update 'INSERT DATA {...}'
sparkles tools result-set results.srj --format text      # JSON, XML or TSV results to another format
sparkles tools patch changes.rdfp                # the rows of RDF Patch files, and their counts
```

`convert` reads files or standard input (when no file or `-` is given), resolving syntax
from `--syntax`, then file extension, and finally sniffing the first 8 KiB after
decompression: XML becomes RDF/XML or TriX by root element; JSON becomes RDF/JSON when
its top level maps subjects to predicate-object maps and JSON-LD otherwise; binary data
matches RDF Thrift or RDF Protobuf; single-line statement text matches N-Quads or
N-Triples; Turtle-like text with `GRAPH` or `{` matches TriG and Turtle otherwise; and
uniformly delimited lines match TSV or CSV. Ambiguous content (such as `{}`) errors and
names both candidates, while unmatched stdin defaults to N-Quads.

Besides the W3C syntaxes, `convert`, `load` and `query --format` support Jena's TriX
(`trix`), RDF Thrift (`rt`), RDF Protobuf (`rpb`) and RDF/JSON (`rj`). Compressed inputs
are auto-detected as in `load`. Conversion streams in bounded memory, preserving input
prefix declarations for Turtle, TriG and RDF/XML output. Quads in named graphs cannot be
written to triple syntaxes, so `convert` drops them with a warning unless `--merge` folds
them into the default graph.

A directory is read with `--recursive` (`-r`), file by file in path order. `--include`
and `--exclude` take repeatable globs (patterns without `/` match file names; patterns
with `/` match paths below the directory, with `**` crossing directories). Files whose
syntax cannot be detected are skipped with a warning. CSV and TSV inputs honor `load`'s
mapping flags (`--mapping`, `--template`, `--key`, `--base`), and sibling
`-metadata.json` files are read alongside their table rather than converted separately.

Output goes to stdout or to `--output` (`-o`), whose extension selects syntax and
compression unless `--output-format` (`--format`) or `--compress` overrides them.
Single-file output writes to a sibling temporary file and swaps atomically on success,
leaving existing files untouched on error and refusing any output path (including symlinks
or hard links) that matches an input.

`--out-dir DIR` writes one output file per input under the relative path, running `--jobs`
(`-j`) files in parallel (default: one per CPU, up to 8). Existing files are replaced only
with `--overwrite`, failed conversions leave no partial files, and inputs can never
overwrite themselves. Directory and `--out-dir` runs print per-file statement counts plus
a summary; syntax errors report file, line and column and exit 1.

`--count`, `--sink` and `--validate` write no data. Files are then parsed in parallel, as
`load` parses them. When a file has a syntax error, it is parsed again in order so that
up to 20 errors are reported with their exact line and column. `--validate` is `--sink
--check --strict`, as in Jena. The exit status is 1 when an input had errors, or warnings
under `--strict`.

`--check` reports suspicious IRIs and language tags that parsers accept, reporting each
distinct value once per file. IRI checks flag uppercase schemes and hosts, lowercase or
needless percent-encodings, user info, dot segments, empty or default ports, hostless
`http` IRIs, and malformed `urn:` (`uuid`, `oid`), `file:` and `did:` syntax.
Language-tag checks flag grandfathered tags, extended subtags and unusual primary tags.

`load --check` runs these checks in a separate pass before loading, and `--strict` aborts
the load on any warning. `iri` and `langtag` inspect a single value (with components,
RFC 3986 normal form or canonical case, and `--format json`), and `/$/validate/iri`
returns the same warnings.

`qparse` uses the engine's own parser, and a syntax error exits with status 1. `--print` chooses
the output:

- The default is the query as `sparkles tools fmt` formats it.
- `--print algebra` prints the SPARQL algebra in SSE, the form of Jena's
  `qparse --print=op`. The operators are close to Jena's but not the same, and generated
  names of aggregates and blank nodes print as `?.0` and `_:b0`.
- `--print plan` prints the physical plan of `query --explain`. It is planned against an
  empty database unless `--store` or `--input` supplies one with real statistics.

Like Fuseki, `qparse` and `uparse` accept
[Jena ARQ's syntax extensions](API.md#arq-syntax-extensions) by default.
`--syntax sparql`, or Jena's `SPARQL_11` and `SPARQL_12`, rejects them. In SSE, ARQ's
forms print as Jena prints them, such as `(assign …)`, `(unfold …)`, `(semijoin …)`,
`(antijoin …)` and `(fold …)`.

`compare` reads both files into memory and compares them as RDF datasets up to
blank-node isomorphism. The diff lists quads only in the first file with `<` and quads
only in the second with `>`. Blank nodes are labeled by RDFC-1.0 canonicalization, one
group of connected blank nodes at a time, so a change shows only the group it touches.
`--merge` ignores graph names, and `-q` prints nothing.

`rsparql` and `rupdate` take any SPARQL 1.1 Protocol endpoint as a full URL, such as a
Fuseki, QLever or Wikidata endpoint. For a Sparkles server, `query --server` names the
server and dataset and sends the token of `sparkles auth login`.

`rsparql` sends a query by GET, or as a POST form when it is long or `--post` is given.
`--format text`, the default, prints result sets as a table and graphs as Turtle. The
other formats are `json`, `xml`, `csv` and `tsv`, and for graphs `ttl`, `nt`, `nq`,
`trig`, `jsonld` and `rdfxml`.

`--header 'Name: value'` and `--user NAME[:PASSWORD]` add credentials. They are refused
over plain HTTP to a host other than localhost unless `--insecure-http` is given.
`--default-graph-uri` and `--named-graph-uri` set the protocol's dataset, and `rupdate`
has `--using-graph-uri` and `--using-named-graph-uri`.

`rdfpatch` reads RDF Patch files, or standard input for `-`, and writes their rows back
in the text form, or in the binary form with `--binary-out`. As Jena's `rdfpatch` does, it
prints the counts of data rows, prefix rows and transaction rows of each file to standard
error. The input form follows the file extension, `.trp` for binary, or `--format`. An
error exits with status 1 and names the line and column, or the row of a binary patch.

### Validating with SHACL and ShEx

`sparkles graph validate shacl` and `sparkles graph validate shex` validate a database or data files
on request and exit with status 1 when the data does not conform. The original
`sparkles graph validate shacl --shapes FILE` spelling also validates.

```sh
sparkles graph validate shacl --store db --shapes shapes.ttl                  # a Turtle report; --format json|text
sparkles graph validate shacl --input data.ttl --shapes shapes.shaclc --graph union
sparkles graph validate shex --store db --schema people.shex --shape-map '{FOCUS a ex:Person}@ex:PersonShape'
sparkles graph validate shacl --parse-only --file shapes.ttl > shapes.shaclc              # Turtle to SHACLC; --output turtle|nt|jsonld|rdfxml
sparkles graph validate shex --parse-only --file people.shex --output shexr > people.ttl     # ShExC to ShExR, ShExJ or ShExC
```

Both commands read the default graph unless `--graph` names another, and include the
materialized inferences unless `--no-inferences` is given. `shex validate` also takes a
shape map file (`--map`) or a single node (`--node`), and Jena's flag names as aliases.
`shex parse` prints schemas without resolving their imports.

### Managing the write-time guard

Use `sparkles config show validation` to inspect, install or disable the guard on a local
database. The guard validates the state each write would commit. See the
[write-time validation API](API.md#write-time-validation) for server-managed datasets.

```sh
sparkles config show validation --store db --format json
sparkles config set validation --store db --mode reject --shapes shapes.ttl
sparkles config set validation --store db --mode warn --schema people.shex --shape-map '{FOCUS a ex:Person}@ex:PersonShape'
sparkles config set validation --store db --mode reject --lang combined --shapes shapes.ttl \
  --schema people.shex --schema-graph urn:schemas:shared \
  --shape-map 'PREFIX ex: <http://example.org/> {FOCUS a ex:Person}@ex:PersonShape'
sparkles config reset validation --store db
```

All three commands require `--store`. The location selects the database when
`SPARKLES_SERVER` contains valid UTF-8. A non-UTF-8 value makes these nested
commands exit with status 2 before opening the database. Explicit `--server` and `--insecure-http` are for
remote settings. Use `--format json` on `config show validation` for JSON output.

Both `graph validate shex` and `config set validation` accept the
[outbound flags](#outbound-requests-service-and-load) for HTTP imports.
`--shex-max-imports` and `--shex-max-import-mb` bound what a schema's imports may read,
with defaults of 64 schemas and 16 MiB. The local commands allow private destinations
by default. Use `--outbound-block-private` for the server's private-address policy, and
repeat `--outbound-allow` to restrict destinations.

`config set validation --lang combined` uses one mode and baseline policy for both
guards. Use a [format 4 configuration](API.md#write-time-validation) with
`serve --validate NAME=CONFIG.json` or `PUT /api/v1/datasets/{ds}/settings/validation` to set those independently.
Local SHACL shapes files passed to `set` or a startup configuration can be up to 16 MiB.
`--schema-graph` may accompany `--schema` or supply the whole ShEx schema. Load the
named graph as ShExR before enabling the guard.
`settings validation set --grandfather` blocks only the results a write introduces, so
a guard in `reject` mode can be installed on data that does not conform.

### Authoring SHACL shapes

The Workbench's **SHACL shapes** page authors stored shapes through trees and forms.
Open `/ui/workbench/shapes?ds=NAME`, choose the branch and shapes graph, create a node or
property shape and apply its targets, path and constraints. Enter sample focus nodes and
a data graph to check the draft, then choose **Preview commit** and **Commit** to store
the changes. The [visual editor guide](features/ui-ontology-workbench.md#visual-shacl-shape-editor)
describes draft undo, concurrent changes, permissions and graph limits. The dataset's
Validate panel retains its Turtle and SHACLC text editors.

### Drafting shapes from the data

`sparkles graph schema --draft-shapes` writes SHACL shapes for the classes of a database, with
the cardinalities, node kinds, datatypes, classes, small value sets and languages that
its instances have. Review the draft, then use it for write-time validation:

```sh
sparkles graph schema --store db --draft-shapes > shapes.ttl                 # the data conforms
sparkles graph schema --store db --draft-shapes --support 0.95 --closed      # rules most instances follow
sparkles graph schema --store db --draft-shapes --format shaclc > shapes.shaclc  # the SHACL Compact Syntax
sparkles graph schema --store db --draft-shapes --format shexc               # a ShEx schema and its shape map
sparkles config set validation --store db --mode warn --shapes shapes.ttl
```

Shapes files may be in any RDF syntax or in the SHACL Compact Syntax. `sparkles graph validate shacl`
and `sparkles config set validation` read a file ending in `.shaclc` or `.shc` as
SHACLC. The database keeps write-time shapes as Turtle whatever syntax they came in
([API.md](API.md#shacl-compact-syntax-shaclc)).

`sparkles graph validate shacl --parse-only --file FILE` converts a shapes file between syntaxes, like Jena's `shacl
parse`. It checks that the file is well-formed SHACL and prints it in the syntax of
`--output`, which is `shaclc` by default and can also be `turtle`, `nt`, `jsonld` or
`rdfxml`. Passing `-` reads stdin, which is Turtle unless `--in` names another syntax. A graph with triples that
SHACLC cannot express, such as labels on shapes, fails with `--output shaclc` and names the
triples. A SHACLC file without `BASE` is read without a base IRI, so the output has no
`owl:Ontology` triple for the file's location, and `--base` sets one.

With the default support of 1, every constraint holds for every instance, so the current
data conforms. With `--support 0.95`, a constraint is drafted when 95% of the instances
it applies to satisfy it. The comments in the output say how many instances each
constraint would exclude, and list the candidates that missed the threshold. Turning the
guard on in `warn` mode first shows what later writes would break before anything is
rejected. The server offers the same as `GET /api/v1/datasets/{ds}/schema/shapes`, and the UI's schema
browser has a **Draft shapes** action that opens the draft in the dataset page's shapes
editor or installs it as a guard in `warn` mode ([API](API.md#drafted-shapes)).

### Stored queries

A database can keep named queries with typed parameters. Applications and agents then
run them by name instead of building query text, and the values can never change the
query, because each one is bound to its variable as a term.

```sh
cat > adults.rq <<'EOF'
PREFIX ex: <http://ex.org/>
SELECT ?name WHERE { ?p ex:age ?age ; ex:name ?name FILTER(?age >= ?minAge) }
EOF
sparkles graph stored put --store db adults --query adults.rq --param minAge:integer=18 \
    --description "People at least minAge years old" --message "first version"
sparkles graph stored run --store db adults --set minAge=40
sparkles graph stored list --store db
sparkles graph stored versions --store db adults
```

`sparkles graph stored run` runs the query with the database's DESCRIBE setting and RDFS on
read, as the server does. A repeated `--set` gives a list parameter its values, and a
stored update runs through the update engine and prints its counts and commit. `list`,
`get` and `versions` read the stored queries without locking the database, so they also
work while a server has it open. `put`, `delete` and `run` need the database to
themselves when using `--store`. Local commands use dataset-visible queries.

All six commands accept `--server URL --dataset NAME`. The server authenticates
the caller, resolves private definitions and enforces the dataset's access rules.
For example, the following command requests the first version as JSON.

```sh
sparkles graph stored run adults --server http://localhost:3030 --dataset people \
    --version 1 --set minAge=40 --format json
```

The optional `--owner NAME` selects a private definition for a named operation.
A remote `put` keeps that definition private unless the JSON input explicitly
sets `"visibility": "dataset"`. Without `--owner`, an edit with no visibility
uses the current definition's visibility and checks its version before saving.
The list includes only definitions visible to the caller. A remote run streams the
server response to standard output. JSON definitions can specify `"kind": "update"`.
In Python and Node.js, `ds.queries.update(name, params)` runs a stored update.
The JVM equivalent is `ds.queries().update(name, params)`. Python's embedded
catalog takes `owner=` for private definitions. JVM query parameters accept
JSON arrays for list variables.

On a server, `PUT /api/v1/datasets/{ds}/stored-queries/{name}` stores a definition, which needs `admin`
unless it is a private query of the caller's own, and
`GET /api/v1/datasets/{ds}/stored-queries/{name}/run?minAge=40` runs it with the caller's permissions, budgets and
rate limits:

```sh
curl -X PUT localhost:3030/api/v1/datasets/books/stored-queries/adults -H 'Content-Type: application/json' \
  -d '{"query": "PREFIX ex: <http://ex.org/> SELECT ?name WHERE { ?p ex:age ?age ; ex:name ?name FILTER(?age >= ?minAge) }",
       "parameters": {"minAge": {"type": "integer", "default": 18}}}'
curl 'localhost:3030/api/v1/datasets/books/stored-queries/adults/run?minAge=40' -H 'Accept: text/csv'
```

A definition with `kind: "update"` stores a SPARQL Update, which a `POST` runs through
the write path of `/{ds}/update` with the caller's write grant:

```sh
curl -X PUT localhost:3030/api/v1/datasets/books/stored-queries/finish -H 'Content-Type: application/json' \
  -d '{"kind": "update",
       "query": "PREFIX ex: <http://ex.org/> DELETE { ?b ex:status ?s } INSERT { ?b ex:status \"done\" } WHERE { ?b ex:status ?s FILTER(?b = ?book) }",
       "parameters": {"book": {"type": "iri"}}}'
curl -X POST 'localhost:3030/api/v1/datasets/books/stored-queries/finish/run?dryRun=true' --data-urlencode 'book=<http://ex.org/b1>'
```

A stored update can carry `preconditions`, each an ASK query or SHACL shapes with the
message of a refusal. The server checks them under the writer lock, so the state that was
checked is the state that the update changes. `review: true` keeps the update off `main`
and lets it write a branch, whose merge is the approval. `ifHead`, `ifVersion` and
`ifDigest` make a run conditional on the reviewed head and definition.
[Guarded stored updates](API.md#guarded-stored-updates) describes the rules.

```sh
sparkles graph stored put finish --server http://localhost:3030 --dataset books --definition finish.json
curl -X POST 'localhost:3030/books@review/queries/finish?ifVersion=1' \
  --data-urlencode 'book=<http://ex.org/b1>'
```

A stored SELECT query with a `metric` is a governed metric. The definition names the
measure, the unit, the variables that identify one fact and the dimensions a run may group
by. A run refuses to count a fact twice, and its JSON answer names the approved version and
the commit behind the value. A metric is stored from a JSON definition, and `--by` groups
the run. [Governed metrics](API.md#governed-metrics) describes the definition, the review
of new versions and the refusals.

```sh
sparkles graph stored put net-revenue --store db --definition net-revenue.json
sparkles graph stored run net-revenue --store db --by country
curl 'localhost:3030/api/v1/datasets/sales/stored-queries/net-revenue/run?by=country'
```

Ask answers a question that names an approved metric or one of its aliases, such as
"net revenue by country", with that metric and without calling a model.

A parameter with `list: true` takes several values, as `?city=a&city=b` or a JSON array,
and an empty list matches nothing. A definition with `visibility: "private"` belongs to
the caller that stores it and is shown to nobody else but the dataset's admins.

Each change is a new version with its time, author and message. The MCP server offers
every stored query as a tool named `<dataset>__<query>`, and stored updates as tools
when updates are enabled. The UI's query page lists the stored queries with a form for
their parameters. [API.md](API.md#stored-queries) describes the definitions, the
parameter types, stored updates, private queries and the versions.

### Incremental views

A view keeps the result of a SELECT or CONSTRUCT query current after every commit. A
commit updates the view by the rows its changes affect, so a dashboard query over a large
dataset costs little to keep current. A live query sends a client the same changes as
they happen.

```sh
sparkles graph view put --store db team-sizes \
    'PREFIX org: <http://www.w3.org/ns/org#> SELECT ?team (COUNT(?p) AS ?n) WHERE { ?p org:memberOf ?team } GROUP BY ?team'
sparkles graph view list --store db
sparkles graph view get --store db team-sizes
sparkles graph view explain --store db 'SELECT ?p ?q WHERE { ?p <http://xmlns.com/foaf/0.1/knows>+ ?q }'
sparkles query --store db 'PREFIX view: <urn:x-sparkles:view#> SELECT * WHERE { SERVICE view:read { [] view:name "team-sizes" ; view:bind ?team, ?n } }'
```

`put` defines the view and waits for its first evaluation, and `get` shows its state, its
size and its plan, with each operator marked `incremental` or `recompute`. `explain`
shows the plan a query would have without defining it. The same commands work on a
server with `--server URL --dataset NAME`, where `put`, `delete` and `rebuild` need
`admin` on the dataset.

`put --as-graph` keeps the result of a CONSTRUCT query as the triples of a named graph,
which ordinary queries read. `--graph` names the graph, and the default is
`urn:x-sparkles:view:NAME`. Only the view writes the graph. `delete` leaves the triples in
place unless `--drop-graph` is given.

```sh
sparkles graph view put --store db colleagues --as-graph \
    'PREFIX org: <http://www.w3.org/ns/org#> CONSTRUCT { ?a <urn:colleague> ?b } WHERE { ?a org:memberOf ?t . ?b org:memberOf ?t }'
sparkles query --store db 'SELECT * WHERE { GRAPH <urn:x-sparkles:view:colleagues> { ?a ?p ?b } }'
sparkles graph view graphs --store db
sparkles graph view delete --store db colleagues --drop-graph
```

A server keeps the graphs current after each commit. Commands on a local database update
them only while `sparkles graph view` or a program that uses the views has it open, so the
graph of a local database can be behind after `sparkles update`.

A server whose policy restricts reads of the dataset requires `--declassify`, which
releases the graph's triples to whoever may read the graph. `views graphs` lists the
graphs that views wrote without it, and `views declassify IRI` releases one
([incremental views](features/incremental-views.md)).

On a dataset with RDFS on read or materialized inferences, a view evaluates its whole
query again with them at each commit that touches it, so its rows match the one-off
query. `list` and `get` then show `recompute` and the reason. Turning RDFS on read or the
inferences on or off later switches the existing views and live queries between the two
modes, and they stay attached.

`sparkles query --live` follows a query on a server. It prints the result, then a block
for each commit that changes it, with `+` before the rows the commit added and `-` before
the rows it removed. `--format json` prints one JSON object per event instead.

```sh
sparkles query --live --server http://localhost:3030 --dataset books \
    'SELECT ?book WHERE { ?book a <http://ex.org/Book> }'
curl -N 'localhost:3030/api/v1/datasets/books/live?query=SELECT%20%3Fb%20WHERE%20%7B%20%3Fb%20a%20%3Chttp%3A%2F%2Fex.org%2FBook%3E%20%7D'
```

The server counts live queries across all its datasets. `serve --max-live-queries`
limits the total to 1,000 by default, and `--max-live-queries-per-principal` limits
each principal to 20 by default. `--view-pass-timeout` suspends a view whose pass
runs longer, 30 seconds by default, and `--views-memory-mb` bounds the state of a dataset's
views together (defaulting to a quarter of available memory when omitted). [API.md](API.md#incremental-views) describes the definitions, the
states, `SERVICE view:read` and the events of a live query.

### DESCRIBE modes

A DESCRIBE query returns the concise bounded description of each resource by default.
That is the resource's triples, the triples of the blank nodes they lead to, and the
descriptions of the reifiers of those triples. It reads the default graph and each named
graph in which the resource appears, as Jena does. A dataset's setting can choose the
symmetric description (`scbd`), which adds the triples that point at the resource, or
only the resource's own triples (`outgoing`). It can also add the labels of linked IRIs
and limit the size and depth of a description:

```sh
sparkles config show describe --store db                                  # print the setting
sparkles config set describe --store db --set mode=scbd --set labels=true
sparkles config set describe --store db --set maxTriples=10000 --set maxDepth=4
sparkles config reset describe --store db                                 # back to the defaults
sparkles config set --server URL --dataset db describe.mode=outgoing
```

The dataset page of the web UI shows the setting too. An admin of the dataset can change
the mode, the labels and reifiers and the two limits there, or go back to the defaults.

A request can choose another mode with `describe=scbd`, or a
[stored handler](API.md#describe) with `describe=query:NAME`, and lower the limits with
`describe-max-triples` and `describe-max-depth`. `sparkles query` takes the same options
as `--describe MODE`, `--describe-labels`, `--describe-reifiers`, `--describe-max-triples
N` and `--describe-max-depth N`. They apply to a local query, and with `--server` they
travel to the server as the request parameters. [API.md](API.md#describe) describes the
modes and options.

### Read receipts

`sparkles query --server URL --dataset NAME --receipt` prints the
[read receipt](API.md#read-receipts) of the answer as one line of JSON on standard error,
after the answer has arrived. The receipt names the commit, the evidence, the reasoning in
effect, the completion status and the limits. With `--format sparkles` the receipt is
part of the answer's metadata and nothing is printed on standard error. A server without
receipts, or a streamed answer that could still be cut, gives a message in its place.
`--receipt` needs a server and does not apply to `--explain` or `--live`.

```sh
sparkles query --server http://localhost:3030 --dataset books --receipt \
  --format csv 'SELECT * { ?s ?p ?o } LIMIT 10' > rows.csv 2> receipt.json
```

The query page of the web UI asks for a receipt with every query. A badge above the
results reads **Complete**, **Stale** or **Incomplete**, and opens the receipt with
**Copy JSON** and **Download receipt**. A receipt for another dataset, branch or commit
than the page asked for is marked **Not verified**.

### Aggregate errors

`--aggregate-errors jena|sparkles|spec` chooses how MIN, MAX, AVG and GROUP_CONCAT treat
errors such as unbound values. `jena` is the default and gives Apache Jena's answers.
`sparkles query` and `sparkles update` run their request under the reading, locally or
with `--server` as the request parameter `aggregate-errors`. `sparkles serve` uses it for the datasets that have
no setting of their own, and the NixOS module's `services.sparkles.aggregateErrors`
passes it on. [API.md](API.md#aggregate-errors) describes the readings, the per-dataset
setting at `/api/v1/datasets/{ds}/settings/aggregate-errors` and the parameter, and the Python, Node.js and JVM
bindings take them as `aggregate_errors`, `aggregateErrors` and
`Sparkles.AGGREGATE_ERRORS`, with the setting under `settings.aggregate_errors`,
`settings.aggregateErrors` and `settings().aggregateErrors()`.

### GraphQL

A dataset can also answer GraphQL queries, for front-end code and typed clients that do
not speak SPARQL. An administrator installs a mapping schema, GraphQL SDL whose types and
fields name classes and predicates. The server drafts one from the write-time guard's
SHACL shapes or from the data, and nothing is installed until someone reviews and puts it.

```sh
sparkles graph graphql schema draft --store db --source observed > schema.graphql
# review schema.graphql: rename types and fields, make fields lists or single values
sparkles graph graphql schema put --store db schema.graphql --message "first schema"
echo '{ allPerson(first: 10) { nodes { name knows { name } } } }' | sparkles graph graphql run --store db
sparkles graph graphql schema get --store db --api
```

A drafted type looks like this. The comments say what each decision rests on, such as a
field drafted as one value because the data never had two.

```graphql
extend schema @prefix(name: "ex", iri: "http://example.org/")

type Person @rdf(iri: "ex:Person") {
  # observed at most one value per instance at commit 12; nothing enforces this
  name: String @rdf(iri: "ex:name")
  knows: [Person!]! @rdf(iri: "ex:knows")
}
```

On a server the same steps are `GET /api/v1/datasets/{ds}/graphql/config/draft`, `PUT /api/v1/datasets/{ds}/graphql/config` (it
needs `admin`) and `POST /api/v1/datasets/{ds}/graphql`. A GraphQL client such as GraphiQL or a code
generator works against `/api/v1/datasets/{ds}/graphql` with introspection:

```sh
curl 'localhost:3030/api/v1/datasets/books/graphql/config/draft?source=observed' > schema.graphql
curl -X PUT 'localhost:3030/api/v1/datasets/books/graphql/config' -H 'Content-Type: application/graphql' \
  --data-binary @schema.graphql
curl localhost:3030/api/v1/datasets/books/graphql -H 'Content-Type: application/json' \
  -d '{"query": "{ allPerson(first: 2, orderBy: [NAME_ASC]) { nodes { name } pageInfo { endCursor } } }"}'
```

A request runs as a fixed number of SPARQL queries, one per level of nested objects and
per group of list fields, whatever the number of nodes, and `explain=true` shows them.
The server bounds each request with `serve --graphql-max-depth` (default 12),
`--graphql-max-nodes` (100,000), `--graphql-default-first` (100, the page size of a list
without `first` or `last`) and `--graphql-max-first` (1,000).
The caller's graph view, protections of triples, budgets and rate limits apply as on
`/{ds}/sparql`, and a grant can be limited to the `graphql` endpoint. Pages of a
connection read the commit of their cursor, so they stay consistent while the data
changes.

A list of nodes has a connection form of its own, with a count and cursors per parent.

```graphql
{ allPerson(first: 10) { nodes { name knowsConnection(first: 3) { totalCount nodes { name } pageInfo { endCursor hasNextPage } } } } }
```

A reviewed document is stored under a name and runs by that name.

```bash
echo 'query($name: String!) { allPerson(filter: { name: { eq: $name } }) { nodes { id } } }' > named.graphql
sparkles graph stored put --store db PeopleNamed --query named.graphql --graphql --description "People with a name"
sparkles graph stored run --store db PeopleNamed --set name=Ann
curl 'localhost:3030/api/v1/datasets/books/stored-queries/PeopleNamed/run?name=Ann'
```

Setting `persistedOnly` to `true` in the configuration limits callers without `admin` to
these stored queries. `schema put` and `schema delete` refuse a change that would break a
stored query and name it, and `--force` makes the change anyway.
[API.md](API.md#graphql) describes the directives, the generated schema, the
filters and the errors.

A schema serves queries only until its configuration has `mutations`. The configuration
is then installed as JSON, and callers with write access can create, update and delete
nodes of each type:

```sh
jq -Rs '{sdl: ., mutations: {}}' schema.graphql |
  curl -X PUT 'localhost:3030/api/v1/datasets/books/graphql/config' -H 'Content-Type: application/json' -d @-
curl localhost:3030/api/v1/datasets/books/graphql -H 'Content-Type: application/json' \
  -d '{"query": "mutation { createPerson(input: { name: \"Dee\" }) { id name } }"}'
```

A request's mutations make one commit, which the write-time guard validates, or none.
[GraphQL mutations](API.md#graphql-mutations) describes the inputs, the graph that is
written and the refusals.

The web UI's [GraphQL page](features/ui-query-and-explore.md#graphql-playground-and-configuration) runs queries
and mutations, shows the generated schema, and drafts, edits and installs configurations.

### Cypher

`sparkles graph cypher` runs read-only openCypher queries on the same data as SPARQL, without a
mapping or a copy. Nodes are resources, labels are their `rdf:type` classes, properties
are literal values, and relationships are triples between resources, whose properties come
from RDF 1.2 reifiers.

```sh
sparkles graph cypher --store db 'MATCH (p:Person)-[:knows]->(f) RETURN p.name, f.name ORDER BY p.name'
sparkles graph cypher --store db --param min=30 --format json 'MATCH (p:Person) WHERE p.age > $min RETURN p'
sparkles graph cypher --store db --file query.cypher --at commit:12
sparkles graph cypher --store db --sparql 'MATCH (p:Person) RETURN count(p)'
sparkles graph cypher --server http://localhost:3030 --dataset books 'MATCH (b:Book) RETURN b.title LIMIT 5'
```

A bare name such as `Person` stands for the one class or predicate in use with that local
name. `PREFIX` lines and names such as `ex::Person` select an IRI exactly. `--format`
takes `tsv` (the default), `csv`, `json`, `srj`, `xml` and `sparkles`, and `json` returns
nodes and relationships with their properties. `--sparql` prints the SPARQL query that a
Cypher query compiles to. Notifications, such as a name that nothing in the data has, go
to standard error after the rows.

On a server, `POST /api/v1/datasets/{ds}/cypher` runs a query, and `PUT /api/v1/datasets/{ds}/settings/cypher` sets the dataset's
namespace, its names for IRIs, its language preference and its limit on path length:

```sh
curl -X PUT 'localhost:3030/api/v1/datasets/books/settings/cypher' -H 'Content-Type: application/json' \
  -d '{"namespace": "http://example.org/", "languages": ["en"]}'
curl localhost:3030/api/v1/datasets/books/cypher -H 'Content-Type: application/json' \
  -d '{"query": "MATCH (b:Book {title: $t}) RETURN b", "parameters": {"t": "Emma"}}'
```

A variable-length pattern can have an upper bound of up to `serve
--cypher-max-path-length` (default 10). [API.md](API.md#cypher) describes the
property-graph view, the supported language, the formats and the errors.

### Neo4j drivers over Bolt

`--bolt-bind` starts a listener for the official Neo4j drivers, which send read-only Cypher over
the Bolt protocol:

```sh
sparkles serve --bolt-bind 127.0.0.1:7687 --bolt-default-dataset books
```

```python
from neo4j import GraphDatabase

with GraphDatabase.driver("bolt://localhost:7687", auth=None) as driver:
    records, summary, keys = driver.execute_query(
        "MATCH (b:Book {title: $title}) RETURN b", title="Emma", database_="books")
```

The database of a session is a dataset or `dataset@branch`. With `--auth-config`, the user names,
passwords and API tokens are those of HTTP. With `--tls-cert`, the listener accepts only
`bolt+s://` and `neo4j+s://` addresses.

| Option | Default | Effect |
|---|---|---|
| `--bolt-bind HOST:PORT` | | Start the listener. Without `--auth-config`, an address that is not loopback needs `--allow-open-network`. |
| `--bolt-default-dataset NAME` | | The dataset or `dataset@branch` of clients that name no database or name `neo4j`. |
| `--bolt-advertised-address HOST:PORT` | | The address that `neo4j://` clients are sent to, for a server behind a port mapping or a load balancer. |
| `--bolt-max-connections N` | `1024` | The most open connections. |
| `--bolt-idle-timeout SECS` | `3600` | Close a connection without an open result or transaction after this time without a message. |
| `--bolt-transaction-idle-timeout SECS` | `60` | End a transaction or a paused result after this time without a message. |

An open transaction keeps its commit readable and the files of that commit on disk, and a paused
result also keeps its memory. The last two options bound how long an absent client can hold them.
[API.md](API.md#bolt) describes the values, bookmarks, time limits and errors.

### Loading CSV and TSV

`sparkles load` reads `.csv` and `.tsv` files, compressed or not, next to RDF files, and
loads them all in one commit. [Tabular imports](specs/C05-tabular-imports.md) map
each table to triples in one of three ways.

Without options, every row becomes one subject and every column one predicate. `--base`
sets the namespace of both, and `--key` names the column whose value names the row:

```sh
printf 'id,name\n7,Ann\n8,Bob\n' > people.csv
sparkles load --store db people.csv --base http://ex.org/p/ --key id
# <http://ex.org/p/7> <http://ex.org/p/name> "Ann" .   and so on
```

Without `--key`, a row is named by its position in the file, as
`<file:///…/people.csv#row=2>`, and without `--base` the namespace is the file's URL
followed by `#`. Every value is a plain string, and an empty cell gives no triple.

A CSVW metadata file gives the columns datatypes, null values, list separators and their
own subjects, predicates and objects. It follows the W3C Metadata Vocabulary for Tabular
Data, so other CSVW tools read the same files. `sparkles tools map draft --input-format csv --format csvw` prints the default
mapping as such a file, which is the easiest way to start one:

```sh
sparkles tools map draft --input-format csv --format csvw people.csv --base http://ex.org/p/ --key id > people.csv-metadata.json
# edit it: "datatype": "integer", "propertyUrl": "schema:name", "lang": "en", ...
sparkles load --store db people.csv --mapping people.csv-metadata.json
```

A file named `people.csv-metadata.json` next to `people.csv` is used without
`--mapping`, and the command says so. With `--mapping` and no table file, the tables of
the mapping are loaded from their `url`.

A CONSTRUCT template, as in Tarql, maps each row with SPARQL. Each column is a variable
named after its header, `?ROWNUM` is the row number, and an empty cell leaves its
variable unbound:

```sh
cat > people.rq <<'EOF'
PREFIX schema: <http://schema.org/>
CONSTRUCT { ?person a schema:Person ; schema:name ?name }
WHERE { BIND (IRI(CONCAT("http://ex.org/person/", ?id)) AS ?person) }
EOF
sparkles load --store db people.csv --template people.rq
```

With `--mapping` as well, the template sees the mapping's typed values. `LIMIT`,
`ORDER BY`, aggregates, `FROM` and `SERVICE` are refused, because rows are mapped in
batches of 10,000. A file may hold several CONSTRUCT queries, and each runs for every
batch. Tarql's `tarql:expandPrefix("ex")` gives the namespace of a prefix as a string and
`tarql:expandPrefixedName("ex:a")` the IRI, from the template's prefixes and then the
dataset's, and `apf:strSplit` splits a cell into several values.

A template runs against an empty dataset unless `--lookup` lets its WHERE clause read the
database it loads into, as it was when the conversion started. That links rows to
resources the database already has:

```sh
cat > link.rq <<'EOF'
PREFIX ex: <http://ex.org/>
CONSTRUCT { ?person ex:country ?c }
WHERE { BIND (IRI(CONCAT("http://ex.org/person/", ?id)) AS ?person) ?c ex:isoCode ?code }
EOF
sparkles load --store db people.csv --template link.rq --lookup
# people.csv: the template read commit 12
```

A blank node that the lookup reads stays the same node in the loaded triples. This holds
for `sparkles load`, uploads, Graph Store table bodies, Python and
[stored mapping runs](API.md#stored-mappings). Blank nodes that the template makes are new
for each input file, and the labels of an RDF file loaded beside the tables never name a
stored node. A server lookup reads only graphs the caller may read.

CSVW processing is strict by default. With `--csvw-errors warn`, `sparkles tools convert --input-format csv`
and `sparkles load` report recoverable metadata and cell errors as warnings
and use the CSVW defaults. An HTTP upload accepts `csvwErrors=warn` or
`csvwErrors=strict`.

CSVW's standard mode, with `--csvw-mode standard`, adds a description of the table
group, of each table and of each row, with its row number and source URL, around the
triples of the default minimal mode. In standard mode, or with `--csvw-check keys`, the
metadata's `primaryKey` and `foreignKeys` are checked across the tables of the load. The
tables are converted in the order their foreign keys need, a duplicate key fails with
both rows, and a reference that matches no row fails with its row, column and value:

```sh
sparkles load --store db --mapping shop-metadata.json --csvw-mode standard
# Error: …/orders.csv: row 3, column 2 (customer): the value "2" is not among the values of column id of table customer.csv
```

The key values are held in memory while the load runs.

A cell that fails its datatype, or a row with the wrong column count, aborts the load
with the file, row and column and commits nothing. In the library,
`tabular::Options.lenient` follows CSVW lenient rules instead, logging warnings and
falling back to defaults or plain strings; the CLI and HTTP uploads do not offer lenient
mode.

`sparkles tools convert --input-format csv` outputs N-Triples, N-Quads (`--graph`) or
Turtle without loading. `--output` replaces an existing file only on success and refuses
to overwrite an input file. With `--server`, the CLI converts tables locally and uploads
triples; `POST /{ds}/upload` also accepts tables directly
([API](API.md#csv-and-tsv-uploads)).

### Mappings (R2RML, RML and YARRRML)

`sparkles tools map render`, `sparkles graph mapping apply`, and `sparkles load --mapping` run [R2RML, RML and YARRRML mappings](specs/F19-mappings-and-virtual-graphs/README.md)
over CSV, TSV, JSON, JSON Lines, Parquet and SQLite sources. Sparkles detects the
mapping language from the file contents. Use `--mapping-kind` when the language
is ambiguous. This YARRRML mapping joins two CSV files.

```yaml
prefixes:
  ex: http://ex.org/
mappings:
  person:
    sources:
      - [people.csv~csv]
    s: ex:person/$(id)
    po:
      - [a, ex:Person]
      - [ex:name, $(name)]
      - p: ex:city
        o:
          mapping: city
          condition:
            function: equal
            parameters:
              - [str1, $(city)]
              - [str2, $(id)]
  city:
    sources:
      - [cities.csv~csv]
    s: ex:city/$(id)
    po:
      - [ex:label, $(label)]
```

```sh
sparkles tools map check people.yml               # triples maps, sources, joins, missing columns
sparkles tools map render people.yml -o people.nq # the quads, without loading them
sparkles load --store db --mapping people.yml
sparkles tools map convert people.yml             # the same mapping as RML-Core Turtle
```

`map render FILE` takes `--format nq|nt|ttl`, `--output FILE` or `-o FILE`, and the
input options. It reads mapping sources, including read-only SQLite connections,
without opening a Sparkles store. It refuses `--store`, `--server`, `--dataset`,
`--insecure-http`, `--mode`, `--dry-run` and `--message` with usage status `2`.

File sources resolve relative to the mapping file's directory, and `--source NAME=PATH`
maps a source by name. Each source is read once row by row across all triples maps.
SQLite columns keep native types (such as `xsd:integer`), while CSV columns produce
strings unless a sibling `FILE-metadata.json` CSVW file defines datatypes.

JSON documents parse whole up to `--max-json-mb` (512 MiB), while JSON Lines streams line
by line. `--base` sets the default base IRI unless a triples map sets `rml:baseIRI`.
`sparkles load --graph G` writes every quad into `G` and refuses mappings whose graph
maps target another graph.

R2RML logical tables and RML database sources read connections given with
`--connection NAME=URL`, where the URL is `sqlite:PATH`. An R2RML mapping reads the only
connection, or the one named `default`, and an RML source names one as
`urn:x-sparkles:connection:NAME`. A mapping never holds a password. Two tables of one
connection join in one SQL statement, and other joins hold the parent's rows in memory.
`sparkles tools map draft` prints an R2RML mapping in the shape of the W3C Direct Mapping for
the tables of a SQLite database, to edit:

```sh
sparkles tools map draft --connection shop=sqlite:shop.sqlite --base http://ex.org/shop/ > shop.ttl
sparkles load --store db --mapping shop.ttl --connection shop=sqlite:shop.sqlite
```

A join condition compares the values of two references. An RML-Core mapping can also write
either side as an expression map with `rml:childMap` and `rml:parentMap`, which take a
reference, a constant, a template or a function. The join compares the strings the two
maps make, and such a join runs in memory. The `rml:UnsafeIRI` term type inserts a
template's values as they are, where the other IRI term types encode them, and the run
fails when the result is not a valid IRI.

Function maps call the GREL and IDLab functions of RML's function descriptions and
Sparkles' own `urn:x-sparkles:fn:` functions, which `sparkles tools map check --functions`
lists. A function the list lacks fails, and a CONSTRUCT template can then do the job with
any SPARQL function.

A database keeps stored mappings of every kind in `mappings.json`, with versions, and a
stored R2RML, RML or YARRRML mapping runs again by name. `--mode replace` replaces the
graphs the mapping writes in one commit, so a run over sources that did not change
changes nothing:

```sh
sparkles graph mapping put people people.yml --store db --description "People and cities"
sparkles graph mapping list --store db
sparkles graph mapping apply people --store db --mode replace --dry-run
sparkles graph mapping apply people --store db --mode replace
```

With `--server URL --dataset ds` instead of `--store`, `put`, `get`, `list`, `delete` and
`apply` act on a server. Server targets require a build with the `auth` feature.
`apply` sends the `--source` files. On a server, uploads take mappings as a part or by
name, and the Graph Store protocol takes CSV bodies
([API](API.md#stored-mappings)).

`map apply NAME` requires one stored target: `--store DIR`, or `--server URL` with
`--dataset NAME`. A missing, partial or second target, or any file option (`-o`,
`--output`, `--format`, `--mapping-kind`), exits with status `2` before opening a
database or sending a request. No `map` command reads `SPARKLES_SERVER` or a saved login
default, preventing environment variables from turning a render into a write.

Use `--connection` and `--max-json-mb` with `--store`, and `--insecure-http` with
`--server`. `map apply --dry-run` requires `--store` (a remote dry run exits with status
`2`) and reports generated rows and quads without submitting a write for validation or
quota checks. Reported counts reflect generated RDF, so some quads may already exist in
the store.

`map run` renders a mapping file when neither `--store` nor `--server` is given. With
either option it runs the named stored mapping against the selected target. It accepts the options of both actions and ignores `--format`
and `-o` on a stored run. When both spellings accept an invocation, `map render` and
`map apply` give the same output and status as the matching `map run` invocation.

### Resource catalog commands

The `sparkles catalog` commands read a stopped server's `--data-dir` or connect
to a running server with `--url`. Without either option they use
`SPARKLES_SERVER` or the saved login. The remote commands use the server's
catalog grants. Local commands read `resources.json` by default. The optional
`--sources-file FILE` selects a JSON sources declaration including named
registries for that invocation. Without it, local commands also read the registries that the
server's settings changed in the data directory. A local download needs `--outbound-allow-private` for an origin
on a private network or loopback address.

```sh
sparkles catalog list --data-dir data --limit 20
sparkles catalog search "gene ontology" --url http://localhost:3030 --registry obo --license CC
sparkles catalog sources --url http://localhost:3030 --json
sparkles catalog harvest core --query provenance --data-dir data
sparkles catalog harvest obo-foundry --query gene --limit 5 --url http://localhost:3030
sparkles catalog fetch obo-go --version 1 --data-dir data
sparkles catalog install obo-go --dataset books --dry-run --data-dir data
sparkles catalog install obo-go --dataset books --yes --data-dir data --json
```

The list and search commands accept `--registry`, `--license`, `--offset` and
`--limit`. The registry filter matches the id prefix or text in a source URL.
A harvest previews one of the [source registries](API.md#source-registries), which
`sparkles catalog sources` lists. The registry `core` is part of the program and needs no
network. A harvest never registers candidates. The command
`sparkles dataset catalog add` registers a resource document on a running
server. The [example catalog records](examples/resource-catalog/README.md)
include distributions and a recipe.

Loads verify every file against a pinned SHA-256 digest, and many registries publish none.
`sparkles dataset catalog pin` asks a running server to download the unpinned files of a
version once and to record their digests and sizes:

```sh
sparkles dataset catalog pin obo-go 2026-12-15 --server http://localhost:3030
```

The digest proves that later downloads are the same file and not who published it.
[Trust on first use](API.md#trust-on-first-use) lists the checks of this request.

Fetch stages verified files in the source store. Install downloads missing
files and replaces named graphs on main. A source uses
`urn:sparkles-source:ID`. A vocabulary includes its pinned imports and prefixes.
A dataset uses its pinned graph recipe. Without `--version`, both commands
select the last active version added. The option `--dry-run` previews the
selection without downloading files or writing a commit. A vocabulary preview
shows the graphs and prefixes of the root and all pinned imports. Noninteractive installs
require `--yes`. The progress bar uses terminal stderr unless `--quiet` is set.
Both `--json` and `--format json` select a single JSON report on stdout.

The [source manager API](API.md#source-manager) describes permissions, import
locks, manifests, recipes and reloads. The async and blocking Rust clients
expose these catalog searches through `client.catalog()`. Fetch, load and
install methods with the `_with_progress` suffix report each task observation.
The callback reads byte counts and phase through `task.catalog_progress()`.
Catalog transfers use the client timeout or six hours by default.
`client.catalog().with_wait(&options)` takes `WaitOptions` to set the polling
interval, absolute deadline and cancellation token. Stopping the wait leaves
the server task running.

## Formatting

`sparkles tools fmt` formats SPARQL queries and updates (`.rq`, `.ru`, `.sparql`), Turtle
(`.ttl`, `.turtle`), TriG (`.trig`), N-Triples (`.nt`), N-Quads (`.nq`), JSON-LD
(`.jsonld`) and SHACL Compact Syntax (`.shaclc`, `.shc`). It follows Prettier's modes
and exit codes. It exits 0 when everything is formatted or was written, and 1 when
`--check` or `-l` found a file that would change. It exits 2 on any error: a syntax
error, a refused output, an unreadable file or a bad option. It processes every file, so
one run reports every problem, and it formats files in parallel (`--threads N`).

```sh
sparkles tools fmt q.rq                    # print the formatted query (stdin to stdout without a path)
sparkles tools fmt --write queries/        # rewrite in place: temporary file, fsync, rename; unchanged files keep their mtime
sparkles tools fmt --check queries/        # [warn] per unformatted file on stderr; --diff adds unified diffs on stdout
sparkles tools fmt -l queries/             # names of the files that would change
sparkles tools fmt --stdin-filepath queries/q.rq < q.rq   # stdin named for detection, config and ignore files
sparkles tools fmt --sort data.nq          # N-Triples / N-Quads sorted (external sort past --sort-memory)
sparkles tools fmt --canonicalize data.nq  # RDFC-1.0 canonical form (drops comments)
```

- **Files:** directories are walked recursively for the extensions above. The walk
  applies `.gitignore`, `.git/info/exclude` and the global gitignore. It includes hidden
  files but never enters `.git`, `node_modules` or `target`. A file named on the command
  line is formatted whatever its extension. `--language` names its language; otherwise
  the extension does. With an unknown extension, the content decides, and it is never
  detected as N-Triples, because N-Triples is also valid Turtle. Walks skip `.n3` and
  `.json` files, which need `--language` when named. RDF/XML and compressed files are
  refused.
- **Ignore file:** `.sparklesfmtignore` in the current directory, in gitignore syntax, or
  `--ignore-path FILE` (repeatable). It applies to walks and to named files. A named file
  that it matches is skipped silently. An ignored `--stdin-filepath` passes stdin through
  unchanged.
- **Config:** `.sparklesfmt.toml` or `sparklesfmt.toml`, found by walking up from each
  file's directory. The nearest one wins, and files are not merged. Flags override it.
  `--config FILE` uses one file for every input, and `--no-config` uses the defaults. An
  unknown key or a bad value is an error that names the key and the file.

  ```toml
  line-width = 100               # 40..=400
  indent-width = 2               # 1..=8
  prefix-groups = []             # e.g. [["rdf", "rdfs", "xsd", "owl"]]; --prefix-group rdf,rdfs,xsd,owl
  type-shorthand = true          # rdf:type → a (and a entries first)
  compact-iris = true            # full IRI → prefixed name
  quote-style = "double"         # "double" | "preserve"
  operator-position = "leading"  # "leading" | "trailing": where a broken || or && chain puts its operator
  align-values = false           # SPARQL: pad multi-variable VALUES rows into columns; SHACLC: pad runs of one-line properties
  prune-prefixes = false         # SPARQL, Turtle, TriG, SHACLC: drop prefix declarations nothing uses
  directive-style = "sparql"     # Turtle, TriG: "sparql" (PREFIX, GRAPH) | "turtle" (@prefix, no GRAPH)
  turtle-layout = "diff"         # Turtle, TriG: "diff" | "conventional"
  sort = false                   # Turtle, TriG, JSON-LD terms, N-Triples, N-Quads
  ```

  Every key has a flag of the same name (`--no-type-shorthand`, `--quote-style preserve`, …).
- **Messages:** errors read `path:LINE:COL: error: …`, with 1-based lines and columns
  counted in characters. A refused output reads
  `path: error: formatter refused its own output (algebra differs); input left unchanged; please report`.
- **Size:** a document is formatted in memory up to `--max-bytes` (default `256MiB`).
  Sizes take a `KiB`, `MiB`, `GiB` or `TiB` suffix. A larger file is an error, with two
  exceptions:
  - N-Triples and N-Quads always stream. A file or stdin of any size is formatted in one
    pass in bounded memory. With `--diff`, they are formatted in memory.
  - Turtle and TriG over `--max-bytes` stream statement by statement unless sorted.
    `--max-bytes` then bounds the largest statement. With `prune-prefixes`, the input is
    read twice, and stdin is kept in a temporary file.

  Sorting N-Triples and N-Quads spills sorted runs to the temporary directory past
  `--sort-memory` (default `1GiB`). `--canonicalize` holds at most
  `--max-canonicalize-quads` quads (default 20,000,000).

`sparkles tools lsp` serves the same formatting to editors over the Language Server Protocol,
with syntax errors and the formatter's warnings as diagnostics. [Editor integration](features/editor-integration.md)
has the editor setups. `POST /api/v1/tools/format` is the HTTP form ([API.md](API.md#formatting)).
The UI formats in the page when it is built with the formatter's WebAssembly module.

## Linting

`sparkles tools lint` finds mistakes and doubtful constructs in SPARQL queries and updates
(`.rq`, `.ru`, `.sparql`) and in Turtle (`.ttl`), TriG (`.trig`), N-Triples (`.nt`),
N-Quads (`.nq`), JSON-LD (`.jsonld`) and SHACL Compact Syntax (`.shaclc`, `.shc`)
documents. It walks directories and reads ignore files and config files as `sparkles tools fmt`
does. The [linter](specs/X04-linter.md) skips RDF/XML and applies only the term rules
to line formats. It reads a whole document at once and refuses files larger than
`--max-bytes`.

```sh
sparkles tools lint queries/ shapes/            # path:line:column: severity [rule] message
sparkles tools lint --fix queries/              # apply the safe fixes in place
sparkles tools lint --strict --format json .    # warnings fail too; a JSON report
sparkles tools lint --rule cartesian-product=error --rule single-use-variable=off q.rq
sparkles tools lint --stdin-filepath q.rq < q.rq
sparkles tools lint --ontology school.ttl q.rq   # patterns the ontology leaves without a match
sparkles tools lint --list-rules                # every rule with its default severity
```

The exit status is 0 when no finding is an error, 1 when one is (or a warning is under
`--strict`), and 2 when a file, flag or config file cannot be used. With `--fix` and
stdin, the fixed text goes to stdout and the remaining findings go to stderr.

| Rule | Default | What it finds |
|---|---|---|
| `syntax` | error | The document does not parse. This rule cannot be turned off. |
| `undefined-prefix` | error | A prefixed name whose prefix is not declared before it. |
| `unused-prefix` | warning | A prefix declaration nothing uses. `--fix` removes it. |
| `unused-variable` | warning | A variable bound by `BIND` or `VALUES` that nothing reads. |
| `single-use-variable` | hint | A variable that occurs once in a pattern and is not projected. It is a wildcard or a typo. |
| `unbound-variable` | warning | A variable that is projected, filtered, ordered or used in a template but never bound. |
| `cartesian-product` | warning | A pattern that shares no variable with the patterns before it in its group. |
| `select-star-group-by` | error | `SELECT *` in a query that groups. |
| `ungrouped-variable` | error | A projected variable that is neither grouped nor aggregated. |
| `filter-scope` | warning | A FILTER in a nested group that tests a variable bound only outside the group, so it removes every row. |
| `filter-equality` | hint | `FILTER(?v = <iri>)` where the IRI could go in the triple pattern. |
| `unsatisfiable-pattern` | warning | A pattern that no data consistent with the `--ontology` files matches. |
| `iri-space` | warning | An IRI, an `IRI("…")` argument or an `xsd:anyURI` that holds whitespace. |
| `language-tag-case` | warning | A language tag not written as BCP 47 recommends (`en-US`). `--fix` rewrites it. |
| `deprecated-language-tag` | warning | A deprecated language tag or subtag, with its replacement. |
| `suspicious-datatype` | warning | An invalid lexical form, an unknown XML Schema datatype, a misspelled XML Schema namespace, or `rdf:langString` as a datatype. |
| `redundant-datatype` | info | `"…"^^xsd:string`, which is the plain string. `--fix` drops the datatype. |
| `deprecated-syntax` | warning | Jena's old `jena.hpl.hp.com` function namespaces, or `owl:DataRange`. |
| `unused-context-term` | hint | A term of a JSON-LD `@context` that no key, value or other definition uses. `--fix` removes it. |
| `unmapped-key` | warning | A JSON-LD key that no context in effect maps, which JSON-LD drops without a word. |

`unsatisfiable-pattern` reads the classes and properties of each `--ontology FILE`, which
may be repeated, and reports nothing without one. It finds a node typed with disjoint
classes, a type that contradicts the domain or range of a property, and a literal where a
resource is needed. The files are Turtle, TriG, N-Triples, N-Quads or JSON-LD, and imports
are not followed. The rule compares the query with the ontology alone, so data that
disagrees with the ontology may still match. The MCP tool `check_query` makes the same
check against the classes and properties declared in a dataset.

The prefix rules apply to SPARQL, Turtle, TriG and SHACLC, and the variable and scope
rules to SPARQL. The term rules (`iri-space`, the language tag and datatype rules, and
`deprecated-syntax`) apply to every language.

In JSON-LD they read value objects, terms with a datatype coercion, and the IRIs of
`@id`, `@type` and `@context`. `unmapped-key` stays silent for a document without a
context, beside a context given by URL, and under `@vocab`, because any of them may
define the key. Names expand as JSON-LD expands them, through the `@vocab` IRI, keyword
aliases such as a term for `@value`, and the default language. The values of a JSON
literal and of a map container are data, so nothing inside a JSON literal counts as a
context or a term, and a term's own scoped context applies to its value.

A JSON-LD fix is offered only when the document with that edit expands to the same
dataset, so a document that names a context by URL gets no fixes and keeps its text.

In a Turtle, TriG or JSON-LD document, plain string objects of `sh:select`, `sh:ask`,
`sh:construct` and `sh:update` are linted as SPARQL under all rules above, with diagnostic
positions mapped back into the literal despite escapes or line breaks. Each query sees the
prefixes of `sh:prefixes` and `sh:declare` (including `owl:imports` closure) plus document
prefixes, as well as the holding node's parameters; ambiguous literals (such as identical
query strings on two blank nodes) are skipped rather than misattributed. JSON-LD documents
with remote URL contexts or exceeding 8 MiB receive no embedded query findings, and
verification expansion is bounded at four times document size (1 MiB to 64 MiB).

SHACL pre-bound variables (`$this`, `$shapesGraph`, `$currentShape`, `$value`, `$PATH`)
and constraint component parameters count as bound, and document prefixes used by embedded
queries count as used for `--fix`. Safe fixes apply only inside escape-free long strings
(`"""` or `'''`) when semantics remain unchanged. Because the SHACL-SPARQL engine resolves
only `sh:declare` prefixes at validation time, a query relying solely on document prefixes
lints clean here but fails during validation. SHACLC has no syntax for these properties.

The SPARQL rules look at variables in their scope. A subquery's variables are its own,
and `MINUS` and `EXISTS` patterns bind nothing outside themselves. A variable whose name
starts with `_` is exempt from the two unused-variable rules. A safe fix never changes
what the document means. `--fix` checks this, and it writes nothing when the fixed text
does not parse to the same algebra, graph or dataset.

The `[lint]` table of `.sparklesfmt.toml` sets the rules' severities for the files under
it, and `--rule` overrides it. The formatter ignores the table.

```toml
[lint]
unused-prefix = "error"
single-use-variable = "off"
```

`sparkles tools lsp` publishes the same findings in editors and offers the safe fixes as quick
fixes ([Editor integration](features/editor-integration.md)). The same file's `[prefixes]` and `[lsp]` tables give
`sparkles tools lsp` the prefixes it completes and declares, and the formatter and the lint only
check them ([Editor integration](features/editor-integration.md)). The UI's query editor lints while you type, and its
Format menu fixes the safe findings. The shapes editor on a dataset's page lints Turtle and
SHACLC shapes the same way, and marks the findings in the queries of
`sh:select` and the like. `POST /api/v1/tools/lint` is the HTTP form ([API.md](API.md#linting)), and
the MCP server has a `lint` tool.

## Automatic compaction

Updates collect in a delta beside the main index. A server merges that delta into new
index files in the background, and writes continue while it does. A compaction becomes due
when one of these triggers fires:

| Trigger | Default |
|---|---|
| Delta size relative to the base | 10,000 quads plus 5% of the base, up to a million quads. Deletions and recent writes lower the threshold toward 10,000. |
| Delta memory | 512 MiB |
| Log data | 1 GiB |
| Quiet period | 5 minutes without a commit, for a delta of at least 10,000 quads |
| Age | Any change is compacted within a day. |

The build uses a quarter of the cores at a lower priority, and one automatic compaction
runs on the server at a time. [API.md](API.md#automatic-compaction) describes when a due
compaction waits and the status at `/api/v1/datasets/{ds}/settings/compaction`.

`sparkles serve` exposes `--no-auto-compact` and `--auto-compact-max-running`
for server-wide compaction control. Per-dataset thresholds are configured through
`sparkles config show compaction` or `PUT /api/v1/datasets/{ds}/settings/compaction`.

| Flag | Default | Meaning |
|---|---|---|
| `--no-auto-compact` | | Automatic compaction is off for every dataset. |
| `--auto-compact-max-running N` | `1` | At most this many automatic compactions run on the server at once. |

Embedded Rust applications opt in with
`let worker = dataset.auto_compact(Default::default())?;` or
`CompactionScheduler::start(store.clone(), options)?` for an `Arc<Store>`.
Both `CompactionScheduler` and `AutoCompactionOptions` are in `sparkles::store`.
The worker keeps the dataset open and checks it once per second. Dropping
the guard cancels any build and joins the thread. When a guard callback
drops the scheduler on its own worker, the thread exits after publication.
Set `options.policy`,
`options.threads` and `options.io_bytes_per_sec` before starting it. A disabled
base policy keeps the worker idle even if the dataset enables compaction.

A dataset can override every setting but the threads, the rate and the running limit.
The settings are stored in `compaction.json` in its directory:

```sh
sparkles config show compaction --store db                                  # the policy, the delta and the verdict
sparkles config set compaction --store db --set deltaRatio=0.02 --set idleSeconds=60
sparkles config set compaction --store db --set enabled=false              # off for this dataset
sparkles config reset compaction --store db                                # back to the server's settings
sparkles config set --server URL --dataset db compaction.maxAgeSeconds=0
curl -X PUT 'localhost:3030/api/v1/datasets/db/settings/compaction' -H 'Content-Type: application/json' -d '{"deltaRatio": 0.02}'
```

A database that no server holds is never compacted on its own. `sparkles dataset compact --store db
--if-due` compacts it only when its policy says so, which suits a cron job.

A partial compaction rewrites the index blocks the delta touches and copies the
others. It can extend a nonempty vocabulary when every new term is an IRI that
sorts after its last key. Existing term IDs then stay fixed. A new literal or a key
between existing keys requires a full build. A binding memory limit also selects
the full builder, which admits its working storage against the limit.

The `partial` setting defaults to `auto`, which estimates whether a partial build
will cost less. The value `always` requests a partial build whenever the layout and
settings allow it. The value `off` requests a full rebuild, which also drops unused
terms. The task message and the status field `last` report which build ran.

```sh
sparkles config set compaction --store db --set partial=off     # always rebuild this dataset's index
sparkles dataset compact --store db --partial always         # request one partial compaction
```

Each compaction makes the next incremental backup upload the whole new generation, and a
retention window keeps the old generation until its commits age out. Raise the ratio or
the minimum interval for datasets where that costs too much.

## Replication

Sparkles runs single-dataset asynchronous read replicas on `main` through `sparkles serve`
flags, a TOML configuration file reloaded on `SIGHUP`, the `sparkles server replication` CLI, or
the NixOS module. See [API.md](API.md#replication) for the HTTP endpoints and headers.

A replica starts against an HTTPS primary using CLI flags or a configuration file. Hold and
capture retention flags accept duration strings such as `1h` or `30m` as well as integer
seconds.

```sh
sparkles serve --port 3031 --data-dir /srv/replica \
  --replica-of https://primary.example.org:3030 \
  --replicate catalog \
  --replication-token-file /run/secrets/replication-token \
  --replication-hold-ttl 1h \
  --replication-capture-ttl 1h

sparkles serve --port 3031 --data-dir /srv/replica \
  --replication-config /etc/sparkles/replication.toml
```

A primary serving static mutual TLS peers passes `--tls-cert`, `--tls-key`,
`--tls-client-ca`, and `--peer-roster-file` with entries mapping `node_id`, `role`, and
leaf `leaf_spki_sha256`. The [client certificate](#client-certificates) options for CRLs
and key sizes apply to peers too, so a peer whose certificate or CA has an RSA-2048 key
needs `--tls-client-min-rsa-bits 2048` or a new certificate. The peer roster reloads on `SIGHUP` and file modification, and
followers re-read `token_file` on every request so bearer credentials rotate without a
restart.

`sparkles server replication` manages replicas online through `--server URL --dataset DS` or
offline through `--store DB_PATH` for `status` and `promote`. Offline `status` inspects
`dataset.json`, `commits.bin`, and `replication.json` read-only without creating or
mutating database files. Promotion returns `forkedFrom` with `id` and `seq`, and
`--catch-up` accepts either a duration string such as `10s` or integer seconds.

```sh
sparkles server replication status --server https://replica.example.org:3031 --dataset catalog
sparkles server replication pause --server https://replica.example.org:3031 --dataset catalog
sparkles server replication resume --server https://replica.example.org:3031 --dataset catalog
sparkles server replication promote --server https://replica.example.org:3031 --dataset catalog --catch-up 10s
sparkles server replication demote --server https://primary.example.org:3030 --dataset catalog
sparkles server replication follow --server https://replica2.example.org:3031 --dataset catalog \
  --primary https://replica.example.org:3031
sparkles server replication reseed --server https://replica2.example.org:3031 --dataset catalog
sparkles server replication status --mount /srv/replica/databases/catalog
sparkles server replication promote --mount /srv/replica/databases/catalog
```

On NixOS, `services.sparkles.replication` exposes `configFile`, `peerRosterFile`,
`tokenFile`, `replicaOf`, `replicate`, `minCommitWaitSeconds`, `holdTtlSeconds`,
`captureTtlSeconds` and `maxCaptures`, alongside `services.sparkles.tls.clientCaFile`.
Both `tokenFile` and `configFile` must be absolute paths outside `/nix/store`.

## Segment tier

A server can keep most of each `partitioned` index in an S3 bucket and a bounded part of it
on local disk. The option takes a TOML file:

```sh
sparkles serve --data-dir /srv/sparkles --segment-tier-config tier.toml
```

```toml
version = 1
cache_dir = "/var/cache/sparkles/segments"   # <data>/segment-cache by default
cache_mb = 51200                             # the most the cache may hold, in MiB
max_transfers = 1                            # datasets that transfer at the same time

[backend]
type = "s3"
id = "5b0e6a5c-2f0f-4c37-9d3a-3c8a4c7f7d10"  # a UUID of your own, from uuidgen
bucket = "kg-segments"
prefix = "prod/sparkles"
region = "eu-west-1"
credentials = { source = "file", path = "/run/secrets/sparkles-s3.json" }
```

The backend also takes `endpoint`, `path_style`, `allow_http`, `sse`, `kms_key_id` and
`max_concurrency`, with the meaning they have for an S3
[backup repository](#backup-repositories). Credentials use the same sources except
`named`, and never appear in the file. The server reads the file at startup, so a change
needs a restart, and `--watch-config` does not watch it. `serve --dry-run` checks every
setting of the file without reading the credentials, creating the cache or contacting the
bucket.

After a compaction or a load publishes a generation, a background task uploads the data
files of every sort order but SPO, which updates read. Each upload is read back
and compared by its SHA-256 before the local file goes. The vocabulary, SPO, the
statistics, the log and the delta stay on local disk. [API.md](API.md#segment-tier)
describes when a transfer waits and the status at `/api/v1/datasets/{ds}/tiering`, which the Storage
page of the web UI shows.

A query that needs a range which is not in the cache downloads the whole range, checks it
and maps it like any other index file. Queries that need the same range share one
download, and it stops when all of them have ended. At most 16 downloads run at the same
time, and further queries wait for their turn within their own timeout. The first query on
a cold range therefore waits for the download, and later ones read local files. When the
cache is full, it drops the ranges it downloaded first. A range in use stays on disk until
its last reader is done, so the disk can briefly hold more than `cache_mb`.

A range larger than `cache_mb` could never be read back, so a transfer leaves it on local
disk and the status counts it as oversized. A larger `cache_mb` lets the next transfer move
it. Lowering `cache_mb` below the size of a range that has already moved makes the queries
that need that range fail until the setting is raised again.

### Bucket requirements

Versioning must be on, because every read names the exact version that the
server checked. A service that returns no object versions, such as Cloudflare R2, is
refused at the first upload.

The server only creates and reads objects and never deletes one, so its credentials need
`s3:PutObject`, `s3:GetObject` and `s3:GetObjectVersion`. A bucket policy that denies
`s3:DeleteObjectVersion`, with no lifecycle rule expiring objects or versions, protects
the only copy of a cold range. Objects of old generations stay in the bucket. The server
holds one range in memory for each running transfer, up to the 5 GiB limit of one S3
upload.

### Keeping the tier configuration

The `id`, bucket and prefix name the location of cold ranges, so they must stay unchanged
while any dataset uses them. A dataset with cold ranges cannot be read without the option,
and only one server at a time can use a cache directory.

The offline commands have no such option, so they do not read a dataset with cold ranges
([item 1800](ROADMAP-DETAILS.md#tier-5-backlog)). To leave the tier, make a backup
through the running server, which includes the cold ranges, and restore it on a server
without the option. A backup repository does not depend on the bucket.

## Backup repositories

For a first recovery exercise, [capture one title and restore it to a separate
directory](deploy/backup-and-replication.md). For an existing installation,
check [what the backup retains](deploy/backup-and-replication.md) before
choosing the repository and retention policy.

Backup repositories (see [API.md](API.md#backup-repositories)) also work offline, on a
stopped database. A server's own datasets are backed up through its HTTP API or UI, or by
its policies.

Use `sparkles backup repo` to manage repositories. The top-level `sparkles backup repo` spelling
supports the same subcommands, options, and output. Both require the `backup` build
feature, which is enabled by default.

The server also backs up in-memory datasets (`--mem`, or `dbType=mem`). Each backup first
writes the dataset's current state to a temporary index in `<data>/tmp`, which needs about
as much free disk as the compacted dataset on top of the `--min-free-disk-mb` reserve. The
copy is removed when the upload ends. The backup restores as a new persistent dataset with
the same content, prefixes, validation and index settings.

An in-memory dataset gets a new id at each server start, and retention keeps `min_count` backups
per id. Its policy should therefore set `expire_after` with `min_count = 0` (see
[API.md](API.md#lifecycle-policies)).

`--repo` takes either a name from the backup config file or a URL. The config file is
`--backup-config FILE` or `$SPARKLES_BACKUP_CONFIG`, and defaults to
`$XDG_CONFIG_HOME/sparkles/backup.toml`. A URL is `file:///srv/backups/r`,
`s3://bucket/prefix?region=…&endpoint=…&path_style=true&allow_http=true` or `memory://`.
Credentials never go in URLs. They come from the environment or a credentials file.

Only `backup repo add` and `backup create` initialize an empty location. The other commands
attach to an existing repository. Manifests are cached in
`$XDG_CACHE_HOME/sparkles/backup/`. On a terminal, the commands that move or check data draw
a [progress bar](reference/cli.md#progress-on-stderr) on standard error, also while
they wait for the task of a remote server, and `--quiet` turns it off. Ctrl-C cancels, and a
second Ctrl-C quits. The commands that print a result take `--format json`. The exit code is 0 on success, 1 on errors, and 2 on warnings only, such as
orphaned blobs in `backup repo verify`.

```sh
sparkles backup repo add local --path /srv/backups/r    # edits the config file (mode 0600), initializes, tests
sparkles backup repo add s3 --s3 kg-backups --prefix prod --region eu-central-1 --credentials env
#   --endpoint URL --path-style --allow-http (MinIO, R2, …); --credentials default | env |
#   env:KEY_VAR,SECRET_VAR[,TOKEN_VAR] | file:PATH; --readonly; --no-init (attach only)
sparkles backup repo add lab --s3 lab --endpoint http://127.0.0.1:9000 --path-style --allow-http \
  --credentials-name minio --credentials env:MINIO_ACCESS_KEY,MINIO_SECRET_KEY
#   keeps the source as [credentials.minio], which the repository names (without
#   --credentials: uses the one defined); a server reading the file can then name it too
sparkles backup repo list
sparkles backup repo show local
sparkles backup repo test local
sparkles backup repo verify local --level data    # every backup, plus orphaned blobs
sparkles backup repo copy local archive [--dataset ds] [--since 2026-10-01T00:00:00Z]
sparkles backup repo gc local --dry-run --grace 24h # report unreferenced blobs
sparkles backup repo locks local [--break ID]
sparkles backup create  --store db --repo local [--name N] [--note T] [--dataset NAME] [--include-history]  # refused while a server has db open
sparkles backup create  --data-dir /srv/sparkles --whole-server --repo local [--dataset ds1,ds2]  # offline catalog run
sparkles backup create  --server https://kg.example --repo local --whole-server [--no-wait]    # remote server run using saved credentials
sparkles backup create  --store db --branch dev --repo local  # standalone capture of dev
sparkles backup list    --repo file:///srv/backups/r [--dataset ds | --dataset-id UUID] [--policy P]
sparkles backup show    --repo local b2
sparkles backup verify  --repo local b2 --level restore   # exists | data | restore; exit 1 on failure
sparkles backup restore --repo local b2 --to /srv/dr/ds [--replace]
sparkles backup restore --repo local b2 --data-dir /srv/sparkles [--as ds]  # into a stopped server
sparkles backup restore-server nightly --repo local --data-dir /srv/sparkles-restored  # offline server or multi-dataset run into an empty directory
sparkles backup delete  --repo local b1          # blobs go at the next gc
sparkles backup policy list | show P | history P # policies of the config file
sparkles backup policy run P --data-dir /srv/sparkles --backup-config backup.toml [--format json]
sparkles backup policy preview '30 2 * * *' --tz Europe/Berlin [--count 5]
```

`sparkles backup repo remove local` removes the entry from the backup config file and
leaves the repository contents alone. `sparkles backup repo add` also accepts `--fastcdc`
to require FastCDC vocabulary chunking and S3 options (`--storage-class`, `--object-lock`,
`--retention-days` and `--legal-hold`) that Sparkles pins in a companion
`*.storage.json` file and checks on every repository open. Passing `--server URL` (with
optional `--no-wait` and `--insecure`) runs `backup create`, `list`, `show`, `restore`,
`verify` and `delete`, as well as `repo list`, `show`, `test`, `verify`, `copy`, `gc` and
`locks`, against a running server with saved credentials.

A whole-server or multi-dataset run publishes one atomic manifest.
`sparkles backup restore-server` (alias `restore-run`) restores it offline into an absent
or empty data directory.

Server restore places backup policies, repository registrations and their storage files,
notifications, watches, connections, `models.json` and dataset embedding settings under
`restore-paused/`. Each dataset also has its own quarantine for Git sync, GraphRAG,
memory and automatic ontology classification, including on standalone restore.
Standalone restore keeps the original embedding configuration in the dataset's
`restore-paused/vector.json` and leaves vector search available.
The [recovery guide](deploy/backup-and-replication.md#dataset-configuration-and-recovery)
covers the checklist, configuration provenance and atomic restore on a mounted volume.

A server run captures `auth/tokens.json` and the sealed files under `secrets/`, but not
`secrets.key`. That key is generated inside `<data>` unless `--secrets-key` supplies an
external key or disables sealing. Recovering a server also needs these files, so keep
independent copies:

- `secrets.key`, or the key given to `--secrets-key`
- files outside `<data>`, such as `auth.toml`, the `--backup-config` and `--settings` files
- repository encryption keys

`--include-history` (`--history`) on a persistent `main` dataset adds the retained
generations, named snapshot pins and `history.json`. The restore verifies each generation,
and retention expiry resumes at the first normal open.

`restore --identity auto|new|keep` picks the dataset id. `auto` keeps the id unless a
dataset in the target data directory already has it. `--check quick|full|none` picks the
integrity check that runs before the restored database is published. `sparkles serve`
holds a lock on `<data>/sparkles-server.lock`, which allows one server per data
directory, and `backup restore --data-dir` refuses while a server holds it.

`backup policy run` opens the data directory of a stopped server and takes the same
directory lock. It runs the named policy from the TOML file against the repositories
that file configures. It backs up the selected datasets, applies retention and runs
garbage collection when the policy asks for it. A policy whose schedule is disabled can
still be run this way. Datasets that have not changed since their last backup can be
skipped. JSON output lists the result for each dataset, and the exit status is nonzero
when a backup or retention step fails. Ctrl-C cancels the run and keeps the backups
that already finished.

A backup captures one branch, and both the default and scheduled policies capture
`main`. A branch that still shares its upstream's index is written out as standalone
files, and the branch itself is left unchanged. The manifest records the dataset and
branch the backup came from. Restoring a branch backup with `--identity auto` or `new`
gives it a fresh dataset id and records the captured branch as its origin. `keep` is
refused. The restored dataset keeps its blank-node labels but is not attached to the
source's branch history.

A server started with `sparkles serve --backup-config FILE` serves the file's
repositories and policies through its API, read-only. It also accepts repositories
registered through its API and UI (`POST /api/v1/server/backups/repositories`), within the operator's limits
from that file:

* Their credentials can only name a source defined in the file. The caller cannot choose
  environment variables, files or the instance's default chain.
* Their S3 endpoints go through the [outbound policy](#outbound-requests-service-and-load),
  so a MinIO on localhost needs `--outbound-allow 127.0.0.1` or
  `--outbound-allow-private`. They never go through a proxy from the environment
  (`HTTPS_PROXY`). The config file's repositories and the CLI's do use that proxy.
* `fs` repositories must stay out of the data directory and the config files'
  directories. When `[api] fs_roots` is set, they must lie under it:

```toml
[credentials.minio]              # named by {"source": "named", "name": "minio"}
source = "env"
access_key_id_var = "MINIO_ACCESS_KEY"
secret_access_key_var = "MINIO_SECRET_KEY"

[api]
fs_roots = ["/srv/backups"]
```

To register an S3 repository through the API, first define its credential source in the
file. Write it by hand, or run
`sparkles backup repo add … --credentials-name minio --credentials …` on the same file.
Start the server with the file, or send it SIGHUP. Then `POST /api/v1/server/backups/repositories` with
`"credentials": {"source": "named", "name": "minio"}`.

### Recover protected S3 versions

S3 Object Lock protects versions. An unconditional write can still hide
them. Export the inventory while the current backup is trusted and keep it
in a separate location that repository writers cannot change. A new export
after an incident could record the replacement versions.

```sh
sparkles backup protected export --repo archive --name b1 > /safe/b1.json
sparkles backup protected check --repo archive --inventory /safe/b1.json --format json
sparkles backup protected restore --repo archive --inventory /safe/b1.json --to recovered
```

The inventory is JSON and may occupy up to 16 MiB. The check and
`restore-protected --dry-run` verify version metadata and report shadowed
keys. They exit with 0 when all versions are current, 2 for shadowed keys
and 1 on error. Restore verifies the contents and publishes the dataset or
complete run in an absent or empty directory. Offline `restore-protected`
uses `Identity::Auto` and preserves the original dataset ID. A backup of a
selected branch gets a new ID. The [admin routes](API.md#protected-s3-versions)
recover a single dataset under a new name and always assign a new ID.

### Encrypted repositories

The standard CLI and server support encrypted repositories, and a repository stays
plaintext unless encryption is configured. The CLI and a server started with
`serve --backup-config FILE` support the same local key providers. The HTTP API refuses
encryption settings when it registers or updates a repository, so only the operator
controls keys and the references to them.

Keys are kept out of core dumps and zeroed before their memory is released. Linux and
Android use locked pages. On macOS, an encrypted CLI operation sets both core-dump limits
of the process to zero before it reads a key. An unprivileged process cannot raise that
limit again, and child processes inherit it. Embedded callers on macOS must call
`sparkles_backup::crypto::prepare_key_memory_for_process` or set the same limits, because
the key constructors refuse an unprepared process.

Store keys outside datasets, catalogs and the backup repository. Configuration and flags
hold references to keys, never the keys themselves. A key file must be a regular file
owned by root or by the user that runs Sparkles, with no group or other permissions.

| Source | Accepted content |
|---|---|
| Local key | Exactly 32 raw bytes, 64 hexadecimal characters or the canonical base64 encoding of 32 bytes. ASCII whitespace may surround the hex and base64 forms. |
| Passphrase file | 1 to 4096 bytes, used exactly as written, so a final newline is part of the passphrase. |
| Provider output | At most 4096 bytes. |

A raw key made only of printable ASCII is refused, because a typed 32-character password
would otherwise become the key. If an existing key is such text, give the same bytes in
hex, for example from `xxd -p -c 64 key`. The existing slots keep opening.

```sh
sparkles backup repo add secure --path /srv/backups/secure --encrypt \
  --key-file /run/keys/backup-online --key-file /run/keys/backup-recovery
sparkles backup create --store db --repo secure --name b1
sparkles backup repo key list --repo secure --format json
sparkles backup repo key add --repo secure --passphrase-file /run/keys/recovery-phrase --key-label offline
sparkles backup repo key rotate-master --repo secure
sparkles backup repo key remove --repo secure --slot UUID
sparkles backup repo key retire --repo secure --epoch 1
```

Creating an encrypted repository requires two independent keys, unless `--single-key-ok` accepts
one. Keep a recovery key offline. A [recovery identity](#recovery-identities-and-key-policies)
is a recovery key whose private half never has to be on the host that writes backups.

- `backup repo key add` gives a key access to every readable epoch without adding its
  reference to the online configuration. It requires `--key-label`. Repeating it with the
  same label and key finishes an interrupted addition without creating a duplicate.
- `backup repo key remove` refuses to remove the last available key of an epoch.
- `backup repo key rotate-master` starts a new master-key epoch for new backups. Older
  backups stay readable.
- `backup repo key retire` removes an epoch that no remaining manifest or blob uses.
  Delete obsolete backups and run garbage collection first. It works even when offline
  recovery keys are not available.

Creation and `backup repo key add` also accept `--key-env VARIABLE`,
`--key-credential NAME` (from `$CREDENTIALS_DIRECTORY`) or
`--key-command-argv '["/absolute/provider","argument"]'`. Credential names are simple
identifiers, and their files must remain inside the credential directory. A variable named
by `--key-env` stays in the environment of the Sparkles process after it is read.

Sparkles runs a provider command without a shell and with these limits:

- The timeout is 10 seconds, and `--key-command-timeout` sets it between 1 and 300
  seconds. On a timeout or cancellation, Sparkles kills the provider's process group.
- The command gets no stdin, and its stderr is discarded.
- Its environment holds only `PATH`, `HOME`, `LANG`, `XDG_RUNTIME_DIR` and
  `CREDENTIALS_DIRECTORY`, so it never sees other repositories' keys or cloud credentials.
  Pass another non-secret setting through `/usr/bin/env NAME=value` in the argv.
- Secrets belong in the provider's input source, never in its argv.

Rotation is protected against rollback. The repository marker records the active key
epoch, authenticated by the active master key. Each host also remembers the newest epoch
it has seen, in memory and in `.key-epoch.json` in the repository's cache directory.
Someone who can write to the bucket and holds the old key therefore cannot make Sparkles
seal new backups with it. They can still put back an older backup under its name without
Sparkles detecting it.

If a whole repository is deliberately restored from an older copy of its bucket, delete
`.key-epoch.json` and restart before opening it.

New repositories derive their keys with HKDF-SHA384 and name blobs with HMAC-SHA384, and
older releases refuse to open them. A repository created by an older release keeps its
SHA-256 scheme and stays readable and writable. `backup repo copy` into a new repository
moves its backups to the current scheme. Hashing with SHA-384 instead of SHA-256 can make
backups slower on a processor with SHA-256 instructions, and the difference has not been
measured.

Sparkles can open an older repository whose marker lacks an authentication tag, and the
next `backup repo key rotate-master` or `backup repo key retire` adds the tag. Adding a
key with `backup repo key add` and rotating the master key write key slots in a format that
older releases cannot read. Retiring an epoch only removes slots.

A local key can move between file, environment, credential and command providers
without changing its bytes or adding a slot. The slot still records the original
source, but only the key bytes decide whether it opens.

Other repository commands can override the configured references with
`--repository-key-file`, `--repository-key-env`, `--repository-credential`,
`--repository-passphrase-file`, `--repository-identity-file` or
`--repository-key-command-argv`. The configured key policy, recipients and write-only
setting still apply.
`--repository-key-command-timeout` sets the command's timeout. Passphrase recovery also needs the original
slot label, because it identifies the stored Argon2 salt. An identity file can stand beside
the passphrase for a write-only repository, and the label is still the passphrase's:

```sh
sparkles backup restore --repo file:///srv/backups/secure b1 --to /srv/recovered \
  --repository-passphrase-file /run/keys/recovery-phrase --repository-key-label offline
```

`backup policy run` also works with a configured encrypted repository. After it takes
the stopped catalog's lock, it reads the credentials and key providers of the policy's
repository and of no other. The repository key override flags are refused for policy
runs. Key files must stay outside the catalog and the configured repository
directories, and a key file stored inside another Sparkles dataset is also refused. An
offline run does not see datasets that a server attached only for its session. Ctrl-C
cancels retention and garbage collection as it cancels backups, and completed backups
are kept.

The Rust TOML API keeps key references in `ConfiguredRepository`, which
`RepoToml::configured` and `ConfigFile::configured_repositories` return.
`RepoToml::to_config` and `ConfigFile::repository_configs` return `Result` and
refuse encrypted tables, so an encrypted repository cannot be turned into a plaintext
one by accident. `backup repo list` and `backup repo show` print key references and the
public metadata of key slots, never resolved keys or passphrases. Sparkles has no support
for cloud KMS, Vault or encrypting the database directory.

### Recovery identities and key policies

A recovery identity is a key pair. The recipient file holds the public key, which any
host can use to give the identity access to a repository. The identity file holds the
private key and is needed only to restore, so it can stay offline.

```sh
sparkles backup repo key generate --identity-file recovery.identity --recipient-file recovery.recipient
sparkles backup repo add secure --path /srv/backups/secure --encrypt \
  --key-file /run/keys/backup-online --recipient-file /etc/sparkles/recovery.recipient \
  --key-policy cnsa-2.0
sparkles backup restore --repo secure b1 --to /srv/recovered \
  --repository-identity-file /media/offline/recovery.identity
```

`repo key generate` never replaces an existing file, gives the identity file mode 0600
and prints only the public fingerprint. Losing every key of a repository, including the
identity, loses its backups. `--suite` selects how the master key is wrapped:

| Suite | Kind | Key establishment |
|---|---|---|
| `ml-kem-1024` (default) | Post-quantum | ML-KEM-1024, the choice of CNSA 2.0 |
| `p384-ml-kem-1024` | Hybrid | ML-KEM-1024 and ECDH on P-384. An attacker has to break both. |
| `p384` | Classical | ECDH on P-384. A quantum computer could break it, and `repo key generate` warns about it. |

`repo key add --recipient-file FILE --key-label NAME` gives an identity access to an
existing repository. A rotation wraps the new epoch only to the keys and recipients in the
configuration, so a recipient added this way must be added again after each rotation.

An identity opens a repository read-only for listing, verifying, restoring and copying
backups, never for writes or key management. Listings mark it read-only, and backup
policies refuse it as a destination. Combining an identity with another key works only
for a [write-only repository](#write-only-repositories).

Anyone with bucket write access and the public key could substitute another repository
without the identity detecting it, so use a symmetric key or passphrase when the bucket
is untrusted. `--repository-identity-file` applies to every repository a command opens;
when copying from a recovered repository, configure the identity on the source repository
instead.

A repository's `policy` limits the algorithms that Sparkles accepts for it, both in the
configured keys and in every key slot it finds:

| Policy | Accepts |
|---|---|
| `standard` (default) | Every supported key, recipient suite and repository scheme. |
| `post-quantum` | The same without the classical suite `p384`. |
| `cnsa-2.0` | 32-byte symmetric keys, `ml-kem-1024` recipients and repositories of the current scheme. It refuses passphrases. |

A server or command that already has the repository open also applies the policy to slots
that are added later. While the repository holds a slot that the policy refuses, every
operation fails, including `repo key remove`. Set the policy to one that accepts the slot
before removing it.

A policy selects algorithms and is not a compliance claim, because the standard builds do
not use a FIPS-validated cryptographic module. It also does not cover the
[sealed runtime secrets](API.md#model-secrets) or spill files.

The backup configuration file holds the same settings:

```toml
[repositories.secure.encryption]
policy = "cnsa-2.0"
keys = [{ label = "online", key = { source = "file", path = "/run/keys/backup-online" } }]
recipients = [{ label = "offline", path = "/etc/sparkles/recovery.recipient" }]
```

A repository entry for recovery uses the key source `identity-file` with a `path`. A
recipient file must not be writable by its group or by others, and an identity file
follows the rules for key files. Each may hold up to 16 KiB.

### Write-only repositories

A write-only repository separates creating backups from reading them. The host that makes
backups holds a writer key, and only the identity files of the repository's recipients
open the backups. An intruder on the backup host who copies its keys cannot read the
stored datasets.

```sh
sparkles backup repo key generate --identity-file reader.identity --recipient-file reader.recipient
sparkles backup repo key generate --identity-file spare.identity --recipient-file spare.recipient
sparkles backup repo add vault --path /srv/backups/vault --encrypt --write-only \
  --key-file /run/keys/writer --key-file /run/keys/writer-recovery \
  --recipient-file /etc/sparkles/reader.recipient \
  --recipient-file /etc/sparkles/spare.recipient
sparkles backup create --store db --repo vault --name b1
sparkles backup repo verify vault                 # checks that every blob exists
sparkles backup restore --repo vault b1 --to /srv/recovered \
  --repository-identity-file /media/offline/reader.identity
sparkles backup repo verify vault --level data --repository-identity-file /media/offline/reader.identity
```

Generate the key pairs on another machine and copy only the recipient files to the backup
host. A repository accepts at most eight keys and recipients in total, and any one of the
identities reads its backups. Creating it with a single recipient requires
`--single-key-ok`, because the backups cannot be recovered after the only identity is
lost. The suites and [key policies](#recovery-identities-and-key-policies) are those of
recovery identities.

Backups, deduplication, listing, retention, garbage collection and existence checks work
with the writer key alone. Restore, `--level data` verification and copying from the
repository need an identity. Without one, the CLI exits with 1 and the server answers
`403 read-capability-required`. The writer can still read manifests, which hold file
names, sizes and commit metadata, and it can test whether content that it guesses is in
the repository.

Each backup or copy to the repository first checks that every recipient still has its key
slot, also in a server that keeps the repository open. If a slot is missing or was
replaced, the operation fails with `invalid-backup` and stores nothing. A key rotation
writes the slots of the configured recipients again.

To change the recipients, edit `recipients` in the configuration and run
`sparkles backup repo key rotate-master --repo vault`. Until then Sparkles keeps using the
repository's own recipients and logs a warning that the configuration differs. A rotation
changes the blob ids, so the next backup uploads everything again. Earlier backups stay
readable only to their original recipients, and a removed recipient keeps that access.
Reading them with a removed recipient's identity also requires the writer key, given with
`--repository-key-file` beside `--repository-identity-file`. Data verification of the
whole repository requires the identities of every epoch that still holds backups.

The writer cannot notice that an identity was lost, so test a restore regularly on the
host that holds one. An identity alone does not prove who wrote a repository, since anyone
can encrypt to a public recipient and a bucket writer could replace the whole repository.
When the storage is not trusted, also give the reading host the writer key. Sparkles then
refuses a repository that this key does not open. Copying to an ordinary encrypted
repository ends the write-only protection for the copy.

Every stored blob is about 1.7 KB larger for each recipient of the default suite. Older
releases refuse write-only repositories, and an existing repository cannot be turned into
one. Copy its backups into a new write-only repository instead. The configuration file
holds the setting beside the recipients:

```toml
[repositories.vault.encryption]
write_only = true
keys = [{ label = "writer", key = { source = "file", path = "/run/keys/writer" } }]
recipients = [
  { label = "reader", path = "/etc/sparkles/reader.recipient" },
  { label = "spare", path = "/etc/sparkles/spare.recipient" },
]
```

### Encrypted repositories in the server

With `backup-encryption` enabled, `serve --backup-config FILE` also opens the encrypted
repositories that the operator defines in that file. Persistent repositories can use the
same key files, environment variables, systemd credentials, passphrase files and command
providers. An encrypted `type = "memory"` repository is refused, because it cannot keep
its identity and data across a reload or restart. A server that only creates backups can
use a [write-only repository](#write-only-repositories). Secret files must stay outside the
server's data directory and the repository directories.

The server reads a repository's keys when it first needs them, and then caches the opened
repository in protected memory for backups, restores, verification, garbage collection and
scheduled policies. Background checks at startup and after SIGHUP also open repositories,
but the listener does not wait for them.

On SIGHUP, the server validates the new configuration and then drops every opened
encrypted repository, even when its key references are unchanged. Send SIGHUP after
replacing the contents of a key file or credential. A missing or wrong key makes the
repository unavailable or locked, and the server never opens a plaintext repository in its
place. A repository that stays at the same location still has its registered UUID checked.

Operations that had already started can finish with the repository they opened, and later
ones use the new configuration. Cancelling a backup or scheduled-policy task interrupts
provider commands and the wait for another task that is opening the same repository.
Opening the storage backend keeps its own deadlines.

The Rust registry methods `load` and `replace_config` still accept only plaintext
repositories. A server integration that needs the trusted encryption references uses
`load_configured` and `replace_configured`. API views and the registry the API persists
leave those references out.

## Checking a database

`sparkles dataset verify --store db` verifies a database directory without modifying it. It takes no
lock and repairs nothing, so it can run next to a server that holds the database.
`--data-dir DIR` checks every database in a server's data directory. It leaves out directories
whose names start with a dot, which hold unfinished clones and the copies that
`sparkles dataset migrate` builds or keeps.

Each check prints one line, `ok`, `warning` or `error`, and lists the location of every
problem below it. `--format json` prints the same report as JSON. The exit status is 0
when everything is clean, 1 when any check found an error and 2 when there are only
warnings.

- **`layout`:** `CURRENT` resolves to a generation, dataset and commit metadata agree on identity, and prefixes parse. An old generation counts as removable only when `history.json` can be read.
- **`generation`:** `meta.json` and `stats.json` agree on quad count, and the build supports the index format.
- **`vocabulary`:** keys decode in strictly increasing order, and sizes, permutation IDs, sparse entries and FSST tables agree.
- **`delta-vocabulary`:** update terms are unique and well formed. The report includes remaining preallocated space.
- **`perm.spo` … `perm.gspo`:** blocks fit the file, decode to the recorded counts, and have the expected boundary keys with valid, strictly increasing IDs.
- **`permutations`:** all seven indexes agree on row count and the order-independent hash of their quads.
- **`wal`:** records, checksums, term IDs and commit sequence agree with the generation, and the reader recognizes the log version.
- **`catalog`:** `commits.bin` matches the dataset and log with continuous records and valid checksums.
- **`text`:** `text.json` parses, the index opens read-only, its commit matches the log, and segment files verify.
- **`geo`:** spatial configuration and generation agree with the index headers, footers and checksums.
- **`patterns`:** predicate patterns have a valid layout. Full checks compare subjects, patterns and predicate totals with SPO.
- **`reifiers`:** the reifier index has a valid layout. Full checks compare its checksum, key order and entries with POS.
- **`reasoning`:** `reasoning.json` parses and names an existing commit.

### Interpret an integrity report

- Leftover temporary files, old or unfinished generations, `text.new`,
  `text.old` and set-aside catalogs produce warnings. Inspect ongoing work
  before removing anything.
- A full vocabulary check validates every FSST suffix code. The sparse
  `vocab.idx` must match the offset and first key of each indexed block.
  Both open and check reject a mismatch. Version 2 also verifies the digest
  of all index entries. Version 1 remains readable.
- The log check reports the version in the log's header record. A log without a
  header, from an early build, or with an unsupported version is an error. Trailing
  zero padding after a commit is [reserved space](#log-space-and-commit-durability).
- A torn vocabulary tail or damaged final transaction can produce a warning.
  Opening the store can truncate a final transaction with missing terms or
  no records. The catalog can catch up from the log. Losing history before
  the generation is an error.
- An older generation whose log cannot be read, or whose log has commit numbers
  that are not consecutive, makes the open fail when the catalog does not record
  that generation's commits. A generation newer than `CURRENT` with such a log
  is set aside. Neither is removed.
- The server can rebuild a damaged spatial index or catch up a stale text
  index. Full spatial checks also verify the data checksums of `geo/rtree.spkg`
  and `geo/column.spkg`. Missing expected pattern or reifier files and
  unsupported versions produce warnings. Queries can fall back to reading
  permutations or scanning for claims until compaction.

Errors are states that `Store::open` refuses, that lose acknowledged data or history, or
that queries would read wrongly. Warnings are states that open handles by itself. A
server that writes during the check can cause transient warnings, because an in-flight
transaction looks like a torn tail, but never errors. If compaction switches the current generation,
the check starts again. History upkeep can retire older generations without a switch,
so a failed configuration-history check also rereads the complete history. Each check
makes up to three attempts. Errors on the final attempt remain errors.

If full-text commits or merges keep replacing files during inspection, the text check
warns that the index changed and asks for another run. It inspects up to three metadata
snapshots before issuing that warning.

`--quick` reads metadata only. It reads block metadata instead of every block, the first
key of each vocabulary block, and whether segment files exist instead of their
checksums. On the 10.5M-quad benchmark database, a full check takes about 0.3 s and a
quick one 20 ms (16 cores, warm page cache). The same check is a library call:
`sparkles::check::check(root, &CheckOptions::default())` returns a serializable
`CheckReport`.

## Upgrading databases

This checkout reads the format versions supported by its
[registry](../crates/sparkles-core/src/formats.rs). `GET /$/server` lists them under
`formats`. Run `sparkles dataset migrate --check` offline to compare a database's versions
with the current build before attempting an upgrade.

The Sparkles 0.1.0
[format cutoff policy](specs/X16-storage-consolidation/SPEC.md#phase-1-first-release-format-cutoff-item-479)
refuses pre-cutoff index generations outside the supported window. For an unsupported
store, run `sparkles dump` with the build that wrote it, then `sparkles load` into a
fresh store. Keep the original until the new copy is verified. Without `--check`,
migration can replace the database directory with an upgraded copy. Stop the server and
verify a backup before upgrading across minor `0.x` versions.

```sh
sparkles dataset migrate --data-dir /srv/sparkles --check            # every database of a stopped server
sparkles dataset migrate --data-dir /srv/sparkles --dataset books    # upgrade one dataset
sparkles dataset migrate --store db --keep-old                     # one database, keeping the old files
sparkles dataset migrate --store db --check --format json
```

`sparkles dataset migrate` works offline. With `--data-dir` it takes the catalog lock, so it fails
while a server holds the data directory, and it upgrades the persistent datasets that
`config.json` registers, or those that `--dataset` names.

`--check` plans without changing anything. For each database it lists the versions in
`dataset.json`, the version of every generation's index, log and update vocabulary,
whether the current build opens the database, and the steps an upgrade would run. A
generation whose `meta.json` has no usable version is listed as refused, and the report
continues.

The exit status is 1 when a database is outside the supported versions or has an
interrupted migration, and 0 otherwise. An interrupted migration is reported as
`interrupted`, and a server refuses that database until `sparkles dataset migrate` runs without
`--check`. The JSON report gives `inWindow` for the formats and `opens` for whether this
build opens the database now.

The format check covers the root of a database and every branch. An incompatible settings
file in any active or retained branch refuses the whole dataset before startup changes any
file, and the other datasets stay available. The informational files `origin.json` and
`restore.json` are exceptions, since a store ignores a newer one with a warning.
Unpublished `.create-*` directories and `.deleting` tombstones are left out of the check,
and startup removes them after it passes.

A database path that contains `..` is resolved through the filesystem before anything
changes, so it follows symlinked parents. If an interrupted run made such a path
unresolvable, recover through the database's stable parent path.

Without `--check`, the command copies each database that has steps to run into a sibling
directory named `.migrate-<name>`, runs the steps on the copy, checks it as
`sparkles dataset verify` does and swaps it in with two renames. The dataset id, commit numbers,
commit catalog, branches and snapshots do not change.

Before a run, make sure of the following:

- The disk has as much free space as the database occupies.
- The command runs as root or as the user that owns the database, because the copy keeps
  the mode and owner of every file. The owner must be able to write the directory.
- The path names the database directory itself. A database named through a symlink is
  refused.
- The database contains only regular files and directories. The command refuses a symlink
  or other entry inside it, because the copy would leave it out. Replace the entry with
  the files it points to.
- No kept copy from an earlier run exists. `--keep-old` keeps the original in
  `.pre-migrate-<version>-<name>`, and the command refuses to start while that directory
  exists. A dataset delete does not remove it. Without `--keep-old` the original is
  removed after the swap.

The command holds the database's own lock and a second one, `.migrate.lock-<name>`, which
stays in place afterwards. It therefore fails with a locked error while a server or
another process has the database open, and two migrations of one database cannot run
together. A server refuses a database with a pending `.migrate-<name>` until
`sparkles dataset migrate` has run on it again. If a migration replaces the directory while a
server is starting, the open fails with a locked error and can be retried.

An interrupted or failed run is safe to repeat:

- Any error before the copy passes its check removes the copy and leaves the database as
  it was.
- If the command stops before the swap, the next run removes the copy and the database is
  unchanged.
- If it stops between the two renames, the next run moves the checked copy into place. A
  copy that never passed its check is not moved, and the command reports it and leaves
  both directories alone.

A checked copy carries a durable mark that names the exact original directory and whether
to keep it, so recovery preserves unrelated kept copies. An unknown or damaged mark
refuses recovery without changing the copies. So does a bare `keep-old` or `remove-old`
mark from an older build, because it does not name the original directory. In those cases,
inspect the sibling copies and restore by hand.

A backup restore refuses to replace a database while a migration is pending, including
when the database directory is missing between the two renames. An offline restore also
checks that its lock belongs to the current database directory before it publishes, and
refuses a stale lock with `dataset-busy`, leaving both directories intact.

This build registers no format upgrade steps. `sparkles dataset migrate` can therefore check a
database and finish an interrupted migration, but it cannot convert an unsupported format.

A server that finds a dataset in a version it does not read leaves that dataset closed,
logs why and serves the others. The cause can be an index, log or `dataset.json`
version outside the supported range, a settings file such as `describe.json`, `rdfs.json`
or `assistant.json` with a newer `format`, or an interrupted migration.

The dataset stays registered. `GET /$/server` lists it under `refusedDatasets`, and the
server reports itself `degraded` and not ready ([API.md](API.md#startup)). A caller sees
the refused datasets it may read. Only a server administrator gets the full reason, which
names paths.

To keep the data, stop the server and run `sparkles dataset migrate --check` to find the cause. A
refused dataset cannot be renamed through the API while it is closed.

- **Interrupted migration:** run `sparkles dataset migrate` without `--check`. The next start opens the dataset if its formats are supported.
- **Format newer than this build reads:** open the database with the build that wrote it or a later compatible release.
- **Format older than this build reads:** run `sparkles dump` with a build that reads the database, then `sparkles load` into a fresh database with this build.

To discard the data, send `DELETE /$/datasets/{ds}` once startup is over, which removes
the directory and frees the name. The delete answers `503` during startup and shutdown. It
answers `409` when the directory's identity does not match `config.json`, when
`config.json` records no identity for an existing directory, or when the path is not a
directory. Remove such a dataset by hand while the server is stopped, using the details in
the server log.

A dataset that an interrupted delete, rename or restore left closed can be neither deleted
nor created again until the server restarts and recovers it.

## Outbound requests (SERVICE and LOAD)

`SERVICE <url>` and `LOAD <http…>` make the server open connections, so they follow a
network policy. With authentication on, they also need the `federate` permission. The
local `sparkles query` and `sparkles update` follow the same policy with a different
default, described below. The policy works as follows:

* Only `http` and `https` URLs are allowed.
* The host is resolved once, and the connection goes to exactly the addresses that were
  checked, so DNS rebinding cannot swap in another address. If any address that a name
  resolves to is refused, the name is refused.
* By default, only public addresses are contacted. The policy refuses loopback
  (`127.0.0.0/8`, `::1`), private (`10/8`, `172.16/12`, `192.168/16`), shared
  (`100.64.0.0/10`), link-local (`169.254.0.0/16`, which holds the `169.254.169.254`
  metadata service, and `fe80::/10`), unique-local (`fc00::/7`), multicast, broadcast,
  unspecified, documentation, benchmarking and reserved ranges. It also refuses the
  IPv4-mapped, IPv4-compatible, NAT64 and 6to4 IPv6 forms of those.
* Every redirect hop is checked the same way, for at most 5 hops.
* Each request has a 10 s connect timeout and a total timeout (`--outbound-timeout`,
  default 60 s) that never runs past the query's own timeout. Its response has a ceiling
  (`--outbound-max-mb`, default 32), counted as the body streams in and, for a
  compressed `LOAD`, after decompression.
* One budget covers all the SERVICE calls and LOADs of a query or update, so that many
  requests cannot add up to more than a few large ones. It limits the bytes they receive
  (`--outbound-request-max-mb`, by default 4 × `--outbound-max-mb`), and a compressed
  `LOAD` counts its decompressed bytes. It also limits the time they take, summed
  (`--outbound-request-timeout`, by default 4 × `--outbound-timeout`). Past the byte
  limit, the request fails with `507` (`"budget": "outbound-bytes"`) and an update
  commits nothing. Past the time limit, the next call gets only the time that is left and
  then fails like a timeout.
* A `LOAD` is parsed as its response streams in. It is not buffered first.

`SERVICE` sends the SPARQL query as a form field in a POST. After a 301, 302 or 303
redirect, it sends the same query in the GET URL, which can appear in the endpoint's
access logs. If the encoded URL exceeds 8,000 bytes, a 301 or 302 can retain the
original POST. A redirect that requires an oversized GET fails. A 307 or 308 keeps
the current method and query.

A refused destination fails with `403` before any connection is made. `SILENT` hides
neither that refusal nor a spent budget. It hides failures of the remote side, such as
timeouts. Proxy environment variables (`HTTP_PROXY`, …) are ignored for these requests.

Error messages name the URL and its host. They do not say what the host resolved to, and
they do not include the connection's own error. A refused name answers
`… is refused by the outbound policy`, and a failed connection answers `cannot connect`.
The server logs the details under the target `sparkles::outbound`: the resolved address,
its kind and the OS error. An operator can see why a request failed, but a caller cannot
use the errors to map internal names to addresses.

`--outbound-allow-private` opens loopback, private, shared and unique-local addresses,
for example to reach a local Fuseki during development:

```sh
sparkles serve --data-dir ./data --outbound-allow-private
# SELECT * { SERVICE <http://localhost:3030/ds/sparql> { ?s ?p ?o } }
```

Link-local addresses, including the metadata service, stay refused. In production,
prefer an allowlist. With `--outbound-allow` (repeatable), only the listed destinations
are contacted. An entry is one of:

* A host name (`--outbound-allow sparql.example.org`), or `*.example.org` for the
  subdomains of a name. The name is contacted at public addresses, and at private ones
  too with `--outbound-allow-private`.
* An address or CIDR network (`--outbound-allow 10.20.0.0/16`). Any address in it is
  contacted, including private and link-local ones.

Listing a name vouches for the name, not for the addresses it resolves to. To reach a
name that resolves to a private or link-local address, list that address or network as
well (`--outbound-allow fuseki.internal --outbound-allow 10.20.0.0/16`). A hijacked or
mistyped DNS record then cannot open the metadata service. `sparkles ai mcp` takes the same
flags. Library users set `QueryOptions::outbound`
(`sparkles::outbound::OutboundPolicy`), which has the same defaults. Embedding requests
([Embeddings computed on write](#embeddings-computed-on-write)) follow the server's policy
too, and library users set theirs with `sparkles::vector::embed::set_environment`. The default refusal
of non-public addresses is the constant `BLOCK_PRIVATE_BY_DEFAULT`.

### Offline mode

`serve --offline` refuses every outbound request of the server, so an air-gapped deployment
fails at once with a clear error instead of waiting for a timeout:

```sh
sparkles serve --data-dir ./data --offline
```

The mode covers `SERVICE`, `LOAD` over HTTP, `owl:imports`, source registries and downloads,
notifications, replication, remote backups, the identity provider, telemetry exporters and AI
providers. Loopback addresses are refused too. Local queries and updates, `file:` sources,
files in the source store and the bundled vocabularies keep working.

Without the flag, a server administrator can switch the mode at runtime in the **Network**
section of the server page, or through the [`outbound` setting](API.md#kill-switches). The flag
and the setting `outbound: {disabled: true}` of the configuration lock the switch.

`--disable-ai` is the narrower switch. It turns off Ask, document extraction, community
summaries and embeddings from a provider, and leaves all other outbound requests to the rest
of the policy. Embedding models that run in the server process keep working. The runtime setting is `models.enabled`, in the **Models** section.

### Local models without external access

A server can use Ollama, vLLM or another model server on its own host while it refuses every
external destination. An allowlist that holds only loopback addresses does this:

```sh
sparkles serve --data-dir ./data --model-config models.json --outbound-allow 127.0.0.0/8 --outbound-allow ::1/128
```

AI features stay on, `http://127.0.0.1:11434` is reachable, and a request to any other host is
refused. `--offline` is not the right switch here, since it refuses loopback addresses as well.

### Local commands

`sparkles query` and `sparkles update` without `--server` run on the operator's own
machine, so they allow loopback, private, shared and unique-local destinations by default
(matching `--outbound-allow-private` on a server). A SERVICE call to a local Fuseki or a
`LOAD` from an intranet host needs no flag, while link-local addresses and metadata
services stay refused.

Local commands accept the same `--outbound-*` flags. Pass `--outbound-block-private` to
restore the strict default of `serve` and `mcp` when running an untrusted query:

```sh
sparkles query --input local.ttl 'SELECT * { SERVICE <http://localhost:3030/ds/sparql> { ?s ?p ?o } }'
sparkles query --input local.ttl --outbound-block-private --file untrusted.rq
```

With `--server`, the request runs on that server under its own policy, and these flags
do not apply.

### Local files

`LOAD <file:…>` over HTTP requires `serve --load-dir DIR`, plus `server-admin` when
authentication is on. The file must be a regular file under `DIR` after resolving `..` and
symbolic links. A link inside `DIR` may point elsewhere inside it, and `DIR` may not hold
the data directory. Without the flag, the server refuses file loads with `403`.

The local `sparkles update` reads any file its user can read. Library callers configure
`QueryOptions::file_loads` to `FileLoads::Anywhere` (default), `FileLoads::under(dir)` or
`FileLoads::Disabled`.

### Correlated, bulk and cached SERVICE

A SERVICE that depends on the solutions before it runs once per solution with `loop:` in
front of its IRI, as Jena's service enhancer does. `bulk+n:` sends `n` solutions in one
request, and `cache:` keeps each solution's remote result for the next query:

```sparql
SELECT ?film ?label WHERE {
  ?film a :Film ; :wikidata ?item .
  SERVICE <loop:bulk+50:cache:https://query.wikidata.org/sparql> {
    SELECT ?label { ?item rdfs:label ?label FILTER(lang(?label) = "en") } LIMIT 1
  }
}
```

Without `loop:`, the endpoint evaluates the sub-select once over all of its items, and
every film gets the same label. With `loop:` and no `bulk`, it gets one request per film.
With `bulk+50`, 1,000 films take 20 requests, and with `cache:` a second run takes none.
The requests follow the outbound policy and its budgets like any SERVICE call.

`parallel+4:` keeps four of those requests in flight at once, which cuts the wall time
of a loop over a slow endpoint by about as much, with the same answer.

The cache is shared by the datasets, holds `--service-cache-mb` (64) in all, and keeps each
caller's entries apart. An entry answers for an hour (`--service-cache-ttl`), and a
request whose LIMIT and OFFSET lie inside an entry's solutions is answered from it.
`cache+clear:` refreshes the entries a query reads, and `POST /api/v1/datasets/{ds}/cache/evictions` drops
them all. A persistent dataset can keep its entries on disk across restarts, and
`se:cacheLs` and `se:cacheRm` list and remove a caller's entries. `SERVICE <loop:> { … }` and
`SERVICE <urn:x-arq:self> { … }` read the dataset itself without a request. The options
and the request shapes are in [API.md](API.md#service-options-loop-bulk-and-cache).

## Running durable jobs

An external worker runs a registered `quads` definition. A dataset administrator
enables jobs through `PUT /api/v1/datasets/{ds}/settings/jobs`. The worker claims a run and publishes
its changes and checkpoint under the lease. A worker retries an interrupted
publication with the same UUID. A committed publication returns its original receipt.
[Durable jobs API](API.md#durable-jobs)

The embedded Python and Node.js handles are `ds.jobs` and `ds.gate`. The JVM
handles are `ds.jobs()` and `ds.gate()`. These local handles have administrator
authority. The jobs handle takes a versioned settings document and submits a
definition name, payload and idempotency key. It lists runs, inspects one run by
UUID, requests cancellation, reads deliveries and manages recurring definitions.
A replay with the same key and payload returns the original run.

The same handle runs a worker for `quads` definitions:

- `claim` leases the oldest ready run and returns its token, and `renew` extends the lease.
  `claim` never returns `analysis`, `classify` or Git sync runs.
- `publish` commits inserted and deleted quads with a checkpoint under an operation UUID,
  returning the original receipt on repeat UUIDs. `fail` records a transient or final
  failure.
- A lost lease or stale version returns a conflict error, and cancellation or a deadline
  stops `publish` before commit while leaving the run leased.
- `resume` releases work held by a restored backup, and `resolve_delivery`
  (`resolveDelivery` in Node.js and JVM) retries or discards a dead-letter delivery.

The C library reaches these same operations through its generic dataset operation call.

```python
import uuid

lease = ds.jobs.claim(["collect-advisories"])
if lease is not None:
    ds.jobs.publish(
        lease["run"],
        lease["token"],
        str(uuid.uuid4()),
        insert=['<urn:a> <urn:p> "1" <https://example.org/advisories> .'],
        checkpoint="page-42",
    )
```

The gate handle reads and sets required suite IRIs by branch and pages through
previous runs. The [C interface](#merge-gates-from-c) offers the same operations. A gate override through `gate.merge` requires `source`, `target`,
`expectSource`, `expectTarget`, `expectSourceId`, `expectTargetId`, a nonempty
`reason` and the blocking check IRIs in `checks`. The two IDs pin branch identity
and the two commit numbers pin the compared heads.

A profile 2 jobs destination references a signed webhook channel from
[Notifications](#sending-notifications). Its recipient needs query access to the
definition's graphs. An event in the worker's publication commits with the data
and reaches receivers with a stable signed webhook ID for deduplication.
Dataset administrators inspect retry and dead-letter status at
`GET /api/v1/datasets/{ds}/jobs/deliveries`.

A recurring job names a registered definition and effective principal. Its interval
or UTC cron cursor survives restart. The default policy coalesces missed intervals
and skips a slot while an earlier occurrence is active. The recurring API reports
the next slot and skipped count.
[Recurring jobs API](API.md#recurring-jobs)

A restored backup holds runs, deliveries and schedules for dataset administrators
to review before resuming them. A clone accepts new work under the copied registered
definitions and starts with no scheduled occurrences or deliveries. With `--jobs copy`,
`jobs=copy` over HTTP, the `jobs` option of the language bindings or **Copy job records** in
the web UI's clone dialog, a clone also receives the runs, deliveries and recurring jobs
under new identities, and holds the unfinished ones for review as a restore does
([job records in a clone](API.md#job-records-in-a-clone)).

### Maintained analyses

A maintained analysis counts the quads of its named graphs at a pinned commit and keeps
the result with the manifest of its inputs. `sparkles graph analysis` manages analyses in a
local database with `--store`, or on a server with `--server URL --dataset NAME`, where
they need unrestricted `admin` on the dataset.

```sh
sparkles graph analysis define facts --graph https://example.org/facts --store db
sparkles graph analysis run facts --predicate https://example.org/cites --store db
sparkles graph analysis results facts --store db
sparkles graph analysis reconcile facts --store db
```

`define` registers the graphs and the administrator that owns the analysis, and keeps
the other job definitions. It refuses to change an analysis whose run has not ended,
including a private run of another administrator, which it does not identify. It also
refuses when another client changed the settings after it read them. Any change of the
jobs settings makes earlier results stale.

`run` pins the current commit and evaluates the plan that `--predicate`, `--automatic`,
`--valid-for-ms` and `--destination` describe, or the JSON plan in `--plan`. A local
command evaluates the run before it returns. On a server the background reconciler
evaluates it, and `--wait SECONDS` waits up to one day for the end of the run. With
`--wait 0` the command reports the receipt of the submission and does not ask for the
run again. The report names the durable run and, for a server, its route
`/api/v1/datasets/{ds}/jobs/{run}`, which stays valid after a restart. The command exits with code 1 when the run failed or the wait ended first.

`results` prints the installed result with its freshness, and `status` prints the
definition with its newest run or the run in `--run`. `reconcile` evaluates the newest
plan again when its result is not current, and starts nothing when it is. It fails with
a conflict when another run was requested or the definition changed in the meantime. After a change
of the definition or another jobs setting, `run` starts the next evaluation.

## Sending notifications

The server can tell a person when something needs them. It sends a notification to a
webhook, an ntfy topic or mail addresses when agent memory has waited for review too long, when a
backup policy run fails, and when a model provider's daily token budget is used up.
Notifications are off until the configuration turns them on.

The configuration is the server-wide settings kind `notifications`. An operator declares
it in the settings file under `server.notifications`, and a server administrator changes
it at runtime unless the settings file locks a field, as for the model configuration.
A channel never holds a credential. It names a secret, which comes from
`--model-secret NAME=file:PATH` or from a value stored with `sparkles server secrets set`.

```json
{
  "server": {
    "notifications": {
      "enabled": true,
      "baseUrl": "https://sparkles.example.org",
      "channels": {
        "phone": { "type": "ntfy", "topic": "sparkles-ops", "token": { "secret": "ntfy-token" } },
        "ops": { "type": "webhook", "url": "https://hooks.example.org/sparkles", "signingSecret": { "secret": "hook-signing" } }
      },
      "routes": { "memory.review.pending": ["phone"], "backup.*": ["phone", "ops"], "*": ["ops"] }
    },
    "locked": ["notifications.channels.phone"]
  }
}
```

```sh
sparkles serve --mount data/org --settings settings.json \
  --model-secret ntfy-token=file:/run/secrets/ntfy-token \
  --model-secret hook-signing=file:/run/secrets/hook-signing
sparkles server notify test phone
sparkles server notify status
```

`sparkles server notify test CHANNEL` sends a test notification to one channel at once, even
while notifications are off, and prints the HTTP status the channel answered or the
error. `sparkles server notify status` prints each channel with its last success and its last
failure, the routes, and the conditions that were notified. The same configuration can
be changed from the command line:

```sh
sparkles config set --scope server notifications.enabled=true \
  'notifications.routes.*=["ops"]'
sparkles server secrets set hook-signing < hook-signing.key
```

A server administrator can do the same on the UI's server page. Its Notifications
section lists each channel with its target, its secrets, the routes that reach it and
its last delivery, sends a test to a channel, and adds and removes channels and routes.
Below it, the recent deliveries and the conditions that were notified are listed, and
the configuration panel edits every field with its source and lock, as the Models
section does for the model configuration.

A webhook receives the notification as a JSON body. With `signingSecret`, the request
carries the `webhook-id`, `webhook-timestamp` and `webhook-signature` headers of
Standard Webhooks, and the libraries of that specification verify them. A webhook URL
that holds a token, as many chat services' incoming webhooks do, goes into a secret
with `"urlSecret": {"secret": NAME}` in place of `url`. An ntfy channel publishes to
`https://ntfy.sh` unless `server` names another ntfy server. A topic on the public
server can be read by anyone who guesses its name, so use an access token with a
reserved topic, or a server of your own.

An email channel submits a message to a mail server with STARTTLS on port 587, or with
TLS on port 465 when `tls` is `tls`. It never sends in the clear, so a server that does
not offer STARTTLS is refused. The password goes into a secret like any other
credential:

```json
{ "type": "email", "host": "smtp.example.org", "username": "sparkles", "password": { "secret": "smtp" }, "from": "sparkles@example.org", "to": ["ops@example.org"] }
```

The subject is the notification's title, and the body holds the summary, the link and
the event's data.

Each dataset decides how long its memory review may wait. The event fires when the
oldest open review branch, such as a scheduled consolidation's, is older than
`notifyAfter`, and then at most once per `repeatEvery` until no review branch is open:

```sh
sparkles config set --dataset org memory.review.notifyAfter=2d memory.review.repeatEvery=1d
```

A backup policy that fails notifies once, then at most once per the kind's
`repeatEvery` (one day by default) until a run of the policy succeeds. A backup started
by hand that fails, a verification that finds a damaged backup and a GC that fails
notify the same way, with the types `backup.failed`, `backup.verify.failed` and
`backup.gc.failed`, and a policy that has missed two scheduled runs since its last
success, or since it was enabled when it has none, sends `backup.overdue`. The route
`backup.*` sends all of them. A spent model budget notifies once per provider and day.

A dataset can also ask to hear about a backup repository that the server cannot read.
The event `repository.refresh.failed` fires when the background refresh of a repository
that a policy backs the dataset up into fails this many times in a row, and then at most
once per `repeatEvery` until a refresh succeeds:

```sh
sparkles config set --dataset org backup.refresh.notifyAfterFailures=3
```

Requests to the channels go through the
outbound policy, so a channel on a private address needs `--outbound-allow-private`.
A failed delivery is retried with backoff, five attempts by default.
[API.md](API.md#notifications) lists every member, the events and their data, and the
metrics.

On NixOS the settings file comes from `services.sparkles.settings` and the secrets from
`services.sparkles.models.secrets`, which also serves the model providers' keys:

```nix
services.sparkles = {
  settings.server.notifications = {
    enabled = true;
    baseUrl = "https://sparkles.example.org";
    channels.phone = { type = "ntfy"; topic = "sparkles-ops"; token.secret = "ntfy-token"; };
    routes."*" = [ "phone" ];
  };
  settings.server.locked = [ "notifications.channels.phone" ];
  settings.datasets.org.memory.review.notifyAfter = "2d";
  models.secrets.ntfy-token.file = config.sops.secrets."ntfy-token".path;
};
```

## Branches and merges

A branch lets a change take several steps, or several people, before it reaches the data
everyone reads. Every persistent or in-memory dataset has the branch `main`. A new
persistent branch starts from a commit of another branch and shares that branch's index
files until it compacts. An in-memory branch shares the unchanging base data of the
branch it starts from and copies the vocabulary of terms added since. Its writes,
indexes and validation state stay separate. Reads and writes choose a branch with `--branch` on the command line,
`?branch=NAME` over HTTP, or the endpoint URL `/{ds}@{branch}/sparql`.
[API.md](API.md#branches-and-merges) describes the routes, the merge rules and the
conflict report.

```sh
sparkles branch create --store db dev --note "schema migration"
sparkles update --store db --branch dev 'INSERT DATA { <urn:a> <urn:p> 1 }'
sparkles query --store db --branch dev 'SELECT * { ?s ?p ?o }'
sparkles branch list --store db
sparkles branch merge --store db dev                    # into main; exits 2 on conflicts
```

`branch list` prints one line per branch, with its head, the commit it started from,
the commits it is ahead of and behind its upstream, and whether it still shares its
upstream's index (`linked`):

```
branch  head  from     ahead  behind  storage           note
main      61  -            -       -  gen-0004
dev       57  main@42     15      19  linked (2.1 MiB)  schema migration
```

When a server holds the database, `branch list` reads files directly and shows heads and
starting points without ahead and behind counts. `branch create` takes `--from BRANCH`
and `--at REF` to branch from outside `main`'s head, plus `--protected` to allow only
merges.

The remaining commands are `branch protect NAME [--off]`, `branch show NAME`,
`branch rename NAME NEW` (keeping commits and storage while retiring the old name), and
`branch delete NAME [--force] [--reparent] [--release-holds]`. `--reparent` moves child
branches to the deleted branch's upstream (retaining needed storage), and
`--release-holds` releases [evidence holds](API.md#evidence-holds) before deletion. Every
command also accepts `--server URL --dataset NAME`.

A persistent branch that still shares an index can move onto main's current index
without changing its data, UUID or commit head:

```sh
sparkles branch relink --store db dev
sparkles branch relink --store db dev --format json
sparkles branch relink --server http://localhost:3030 --dataset ds dev
```

Remote relinking waits for the server task and prints its result.
Local relinking takes the stopped database's exclusive directory lock. The
branch's own writes are kept as a sparse overlay on main's index, and older indexes stay
on disk while readers or history need them. `main` and branches that already have their
own index cannot be relinked. Progress goes to stderr, and Ctrl-C cancels the
operation. Ordinary compaction still gives a branch an index of its own. On a running
server, `POST /api/v1/datasets/{ds}/branches/{name}/relink` does the same (see
[API: Relinking](API.md#relinking)).

`merge` prints the result, or the conflicts that stopped it:

```
merge dev (commit 57) into main (commit 61), base main@42
CONFLICT  <http://ex.org/a> <http://ex.org/age>  (default graph)
  base    30
  ours    31   (main)
  theirs  32   (dev)
1 conflict, nothing merged. Resolve with --on-conflict or --resolve FILE.
```

A conflict is a cell (a subject and predicate in a graph) that both sides changed
differently. `--on-conflict ours`, `theirs` or `union` resolves every conflict uniformly,
while `--resolve FILE.json` supplies per-graph, per-subject or per-cell resolutions (such
as `[{"graph": null, "subject": "<http://ex.org/a>", "predicate": "<http://ex.org/age>",
"take": "objects", "objects": ["33"]}]`). `--expect-source N` and `--expect-target N`
guard against concurrent head movement, `--exempt IRI` (or dataset-wide `branch exempt
--store db IRI…`, cleared with `--clear`) keeps both sides' changes to a predicate, and
`--conflicts subject` or `--conflicts quad` changes conflict granularity.

`--replay` fast-forwards by replaying source commits individually with their kind, message
and author, while `--squash` applies changes as one commit without a second parent so the
source retains independent history. `--dry-run` previews the merge without committing.
Exit status is 0 on merge or already up-to-date, 2 on conflicts, and 1 on other errors,
which include a merge or a dry run that a [required gate suite](#merge-gates) refuses.

When two branches have merged into each other, they can have several best common
ancestors. If those ancestors' changes combine without conflicts, the merge combines
them into a virtual merge base. Otherwise, the merge needs an explicit base. A virtual
base is reported as `null` and is not stored as a commit. `--replay` needs a real base.

`sparkles branch revert N` undoes commit N of the `--branch` branch, `main` by default, with
a new commit of kind `revert`. Later changes to the same cells conflict as in a merge,
and `revert` takes the conflict options of `merge` and exits the same way:

```sh
sparkles branch revert --store db 57                     # undo commit 57 on main
sparkles branch revert --store db --branch dev 61 --on-conflict theirs
```

`sparkles branch cherry-pick SOURCE N` applies the changes of commit N of branch SOURCE to the
`--branch` branch, `main` by default, as one commit of kind `cherry-pick`. It records no
second parent, so a later merge of SOURCE still brings its other commits:

```sh
sparkles branch cherry-pick --store db dev 57             # commit 57 of dev, applied to main
sparkles branch cherry-pick --store db --branch qa dev 57
```

`--branch NAME` works with `query`, `update`, `load`, `dump`, `log`, `diff`, `snapshot`,
`compact`, `stats`, `clone`, `patch`, `revert` and `cherry-pick`. With `--server`, these commands send the
dataset's name in the path form, `ds@NAME`. The web UI has a branch menu next to the
dataset's name, and its Branches panel creates, protects, deletes and merges branches.

The panel's Merge button merges a conflict-free branch after a preview. When conflicts
exist, it opens `/ui/datasets/NAME/merge?source=dev&target=main`, showing the merge base,
counts, and conflicts grouped by graph and subject with base, ours and theirs side by
side.

Select a side per row, per subject, or via a default rule, then inspect the resulting
changes as signed N-Quads lines. The merge submits the heads displayed on the page, so a
concurrent branch update reloads both branches instead of merging. If the target's
write-time guard rejects the result, the page displays the guard report and writes
nothing.

The History panel's Graph button draws a line of commits for each branch in time
order, as `git log --graph` does. Each line starts at the branch's original commit, and a merge commit links to the commit it merged. Long runs of
commits on one branch fold into a segment that opens on a click. Clicking a commit shows
its changes and a link that opens the query page at that commit.

A branch costs almost nothing while it stays linked. Its memory then holds the upstream's
delta at the starting commit, and its first compaction builds a full index, about what a
clone costs. `--max-branches` (64) limits the branches of a dataset, and the dataset's
storage quota covers every branch.

### Merge gates

A protected branch can require [gate suites](API.md#required-gate-suites) on every merge.
`branch gate set` pins each suite at the revision the branch holds now and replaces the
earlier list, and `--clear` removes the requirement. `branch gate get` lists the suites
with their state, and `branch gate runs` pages through the records of past merges:

```sh
sparkles branch protect --store db main
sparkles branch gate set --store db main urn:example:release
sparkles branch gate get --store db main
sparkles branch gate runs --store db main --limit 20 --format json
```

A merge that fails a suite writes nothing, exits with status 1 and prints the verdict. When
an administrator can override it, the output ends with the options that do:

```
GATE  <urn:example:release> failed
  blocked by <urn:example:release#no-bad>
An administrator of the target can override it with:
  --gate-override-reason REASON \
  --expect-source 57 --expect-source-id 0f1e… \
  --expect-target 61 --expect-target-id 7a2b… \
  --gate-override-check 'urn:example:release#no-bad'
nothing merged
```

The override needs a reason, every blocking check, both heads and both branch ids, so it
applies only to the branch states the verdict was about. The options that shape the
merge, such as `--on-conflict`, `--resolve`, `--exempt` and `--include-inferences`, are
not part of that binding, and other values can produce another candidate. Repeat them
as they were in the refused merge. The gate judges the new candidate as well, and a
blocking check that the override does not name still refuses it. A suite that is missing, invalid or
changed since it was required was not judged, and no override covers it.

Each command also takes `--server URL --dataset NAME`. The server requires `read` on the
branch to list suites and runs, and `admin` to change them or to override a gate, and the
run record names the authenticated caller. With `--store` the operating system's access to
the directory is the only check, and the record names `local:` and the login name.
`--format json` prints the documents of the HTTP API.

## Finding paths

A property path tells whether two nodes are connected. A path search returns the
connections themselves, one row per edge or per path, through the local service
[`SERVICE path:search`](specs/F07-path-search.md). The [path search API](API.md#path-search)
lists the parameters.

The shortest chain of `foaf:knows` between two people, edge by edge:

```sh
sparkles query --store ./db '
PREFIX path: <urn:x-sparkles:path#>
PREFIX foaf: <http://xmlns.com/foaf/0.1/>
SELECT ?i ?s ?o WHERE {
  SERVICE path:search {
    [] path:source <http://example.org/person/0> ;
       path:target <http://example.org/person/999999> ;
       path:predicate foaf:knows ;
       path:edgeIndex ?i ; path:edgeSubject ?s ; path:edgeObject ?o .
  }
} ORDER BY ?i'
```

The ends can come from the rest of the query. This finds the distance from each of two
people to everyone who works for one organization:

```sparql
SELECT ?a ?b ?len WHERE {
  VALUES ?a { <http://example.org/person/1> <http://example.org/person/2> }
  ?b <http://example.org/worksFor> <http://example.org/org/7> .
  SERVICE path:search {
    [] path:source ?a ; path:target ?b ; path:predicate foaf:knows ; path:length ?len .
  }
}
```

`path:algorithm path:allShortest` returns every shortest path, `path:kShortest` with
`path:k 5` the five shortest, and `path:all` with `path:maxLength 4` every path of up to
four edges. `path:direction path:both` ignores the direction of the triples. Name the
predicates where possible, because a search without them follows every triple, including
`rdf:type`. A search stops with an error when it visits more than 10 million nodes. Raise
the limit with `path:maxVisited`, or narrow the search with `path:maxLength` or
predicates.

When the predicates to follow are not known in advance, name the ones to skip instead.
`path:excludePredicate rdf:type, owl:sameAs` follows every other triple. A node with
thousands of edges, such as a country or a popular class, connects almost everything
through itself, so a path through it says little. `path:maxDegree 1000` keeps paths from
passing through a node with more than 1,000 edges in the search's direction, while the
source and the target may have any number. EXPLAIN ANALYZE reports the nodes skipped this
way as `skippedHubs`.

A predicate can be followed in its own direction. A family tree stored with
`ex:parent` from child to parent and `ex:sibling` both ways is searched from an
ancestor down to a person with `path:predicate (ex:parent path:backward), (ex:sibling
path:both)`. When the edges are not single triples, a nested pattern can give them.
`path:start` and `path:end` name its variables of each edge's ends, and this search
follows co-authorship, two people who wrote the same paper:

```sparql
SELECT ?len WHERE {
  SERVICE path:search {
    [] path:source <http://example.org/person/1> ; path:target <http://example.org/person/2> ;
       path:start ?x ; path:end ?y ; path:length ?len .
    ?x <http://example.org/authorOf> ?doc . ?y <http://example.org/authorOf> ?doc .
    FILTER(?x != ?y)
  }
}
```

The pattern is evaluated once, before the search, so it suits edges that a predicate
list cannot describe rather than large graphs that predicates can.

Paths are computed per query and nothing is indexed ahead of time. On the 10.5M-triple
benchmark data, the shortest path between two people 17 edges apart takes about 3 ms,
where `ASK { … foaf:knows+ … }` for the same pair takes about 125 ms, because the search
runs from both ends at once ([BENCHMARKS.md](benchmarks/graph/RESULTS.md#path-search)).

### Finding paths in Explore

Explore's **Paths** button, or `Shift+P`, opens a panel beside the graph that runs these
searches. **From** and **To** search the dataset as Explore's search box does, and they
also take a pasted IRI, a prefixed name or a quoted literal. A right click or a long press
on a node offers **Paths from here** and **Paths to here**, and so do the buttons of the
side panel, and the panel then fills **From** with the node selected before. **Mode**
chooses the shortest path, every shortest path up to 50 or the k shortest paths, with k
from 2 to 20.

**Filters** sets the length, up to 8 edges, the direction, the hub limit and the
predicates. By default a search goes both ways, skips nodes with more than 1,000 edges and
follows every predicate except those of the dataset's `paths` setting, which are
`rdf:type` and `owl:sameAs` unless an administrator changes them. **only** follows the
listed predicates instead, and the predicate box suggests those of the schema.

The paths are drawn over the graph one edge at a time, in order of length, with each edge
labelled by the paths that use it. With reduced motion they appear at once. The list under
the form describes each path in words.

| Control | Effect |
|---|---|
| `1` to `9` | Show one path and dim the elements off it. |
| `A` | Show all paths. |
| `Escape` | Show all paths, then close the panel. |
| **Open in editor** | Open the query in the query page. |
| **Add to graph** | Keep the paths' nodes in the explored graph. |
| **Clear** | Remove the overlay. |

A path's dimming is separate from the [shared selection](#arcs-on-the-map), and an element
dimmed by both is dimmer still. Under the inferred-edge [lens](#lenses-on-the-graph), an
inferred edge on a path keeps its dash and takes the path's colour. Paths are drawn on the
graph and not on the map, so opening the panel switches Explore to the graph, and **Map**
and `Shift+M` wait until it closes. At phone width the panel is a sheet at the bottom of
the screen.

The search reads the commit of `main` that Explore shows. It stops after a million visited
nodes or ten seconds, and the panel then suggests a shorter length, a lower hub limit or
fewer predicates.

**Weight** in the filters orders the paths by a number on the reifiers of their edges
instead of by their length. When the list is first opened, it asks the dataset for the
properties that reifiers carry with numeric values of zero or more, most used first, and
offers up to 20 of them. With a weight chosen, the search adds up that property along each
path, as `path:weight` does, and an edge without a reifier or without the property weighs
1. Each path in the list then shows its cost after its length, and the announcement names
the cheapest cost. The default, **none, count edges**, counts the edges as before.

### Finding paths on the query page

The same panel opens over a query's graph results, from the **Paths** button of the graph
toolbar or `Shift+P` while the graph has the focus. A right click or a long press on a
node of the canvas offers **Paths from here** and **Paths to here**. In the WebGL view,
the selected node fills **From**.

The search reads the state and branch the result was read at, and the header names them.
The paths are drawn on the result's own nodes and edges. Any that the result lacks are
added while the paths are shown, and closing the panel or running a query again removes
them. The WebGL view highlights the path without the step-by-step animation and keeps its
layout.

The keys `1` to `9`, `A` and `Escape` work as in Explore. **Open in editor** opens the
paths' query in a new tab at the result's state. **Add to graph** is not offered, because
a result graph is the query's answer and not a graph to build on.

## Graph algorithms

To rank nodes linked by `http://ex.org/knows`, run PageRank on that
predicate. Save a named projection to reuse the same edge selection.

```sh
sparkles graph algo run --store db pageRank --predicate http://ex.org/knows
sparkles graph algo projections put --store db people --predicate http://ex.org/knows
```

PageRank, betweenness, components, communities, node similarity, triangle counts,
k-cores, breadth-first and shortest-path distances, and two kinds of node embeddings run
inside the server on a projection of the graph. A query reaches them through
`SERVICE algo:<name>`, and `sparkles graph algo` and `POST /api/v1/datasets/{ds}/algorithms/runs` run them without
writing a query. The [API reference](API.md#graph-algorithms) lists the parameters
and outputs of each [graph algorithm](specs/F14-graph-algorithms.md).

FastRP reads `iterationWeights` and `nodeSelfInfluence` with the meaning they have in
Neo4j GDS. The list has one weight for each propagation over the graph, and
`nodeSelfInfluence` weights the random starting vectors. The default propagates three
times and weights the second and third rounds. Embeddings computed with two rounds
differ from those computed with the defaults. Sparkles uses its own random vectors
and final normalization, so its results differ from GDS. A list with no non-zero weight
and a zero `nodeSelfInfluence` is refused, as is a dimension above 16384, the largest of
a vector index.

Weighted betweenness accepts only finite, strictly positive weights in the stored
`f32` representation. A zero, negative or nonfinite weight refuses the whole call,
including a SERVICE value that rounds to zero or infinity during conversion. A
refused call returns no score rows. Unweighted betweenness uses unit edges, SSSP
accepts zero weights, and PageRank keeps its nonnegative weight domain.

Some finite positive graphs are also refused during computation. If a competitive
edge cannot increase the distance at `f64` precision, or a computed distance is
nonfinite, the invocation fails with `Invalid` and publishes no score rows, success
statistics or write-back commits. A tiny edge that cannot improve or tie its target
does not trigger this refusal. Accepted distances and path counts remain approximate,
and sampling checks only the selected source searches.

The ten most central people of a social graph:

```sh
sparkles query --store ./db '
PREFIX algo: <urn:x-sparkles:algo#>
PREFIX foaf: <http://xmlns.com/foaf/0.1/>
SELECT ?person ?rank WHERE {
  SERVICE algo:pageRank { [] algo:predicate foaf:knows ; algo:node ?person ; algo:score ?rank }
} ORDER BY DESC(?rank) LIMIT 10'
```

The same run from the command line, and a community detection that is written back to a
graph in commits of 50,000 triples:

```sh
sparkles graph algo run --store ./db pageRank --predicate http://xmlns.com/foaf/0.1/knows --param maxIterations=30
sparkles graph algo run --store ./db leiden --predicate http://xmlns.com/foaf/0.1/knows --direction undirected \
  --param seed=7 --write-graph http://example.org/analytics \
  --write community=http://example.org/community --write level=http://example.org/level --batch-size 50000
```

`--summary` prints the statistics of the run instead of its rows, and `--request FILE`
takes the whole request as JSON, as the HTTP route does. A write-back run records itself
in the output graph with the commit it computed at, so a reader knows which state the
numbers describe. It commits in batches so that a large result does not hold the writer
lock for long.

A write-back run is an update, so `--update-timeout` (or a per-request `timeout`) governs
it rather than the query timeout. Without a deadline, a run waiting for `--algo-threads`
blocks until slots free up or it is cancelled (admission is unordered, so single-thread
calls can slip ahead of multi-thread requests). On a server with a query memory pool, a
write-back task claims its initial pool grant at startup (waiting up to
`--query-admission-wait`) and holds it while waiting for threads; at most one write-back
runs per dataset, so queued write-backs can hold up to one initial grant per dataset and
cause `503` responses if the pool is tight.

During write-back, the run keeps result term identifiers in memory (up to `--max-rows`)
and decodes one batch of terms at a time, plus an 8-byte-per-row node-ordered index
charged to the memory pool so each node's rows write together without full up-front term
decoding.

Query and task cancellation reach computation, result preparation and writer admission. A
supplied timeout and task deadline share the earlier absolute bound through completion,
including built-in SHACL and ShEx validation. History SERVICE calls check the same bounds
at native change-log scan points, and Rust history queries accept composed or single
cancellation flags plus an absolute deadline.

Checks are cooperative and do not preempt history indexing, reads or flushing, and
committed batches stay committed after cancellation. A partial run tries to record its
final status without waiting for another writer under one 100 ms cooperative cleanup
budget that never interrupts durability calls (leaving the record unfinished if that
fails). Cancellation arriving after the final batch commits leaves the run `complete`.

Define a projection once under a name when several queries use it:

```sh
sparkles graph algo projections put --store ./db people --predicate http://xmlns.com/foaf/0.1/knows --direction undirected
sparkles graph algo projections list --store ./db
```

A query then writes `algo:projection "people"` instead of the predicates. The server
keeps built projections in memory (`--algo-cache-mb`), so a second call on unchanged
data skips the build. `--algo-threads` and `--algo-max-threads-per-call` bound the CPU
that algorithms take, and a call that is over its memory budget fails with a message that
names the parameter that would make it fit.

A projection can also leave the store. [Projection export](#projection-export) writes its
nodes and edges as Arrow tables for other analytics tools.

An algorithm checks cancellation and the deadline in its loops over nodes, edges and
heap entries, with at most 128K units of work between two checks. A unit is a node, an
edge of a row or a heap entry. The one exception is a single row of a node of high
degree, whose edges most loops read without a check.

A sort runs as one step that cannot be interrupted. Triangle counting sorts all node
indexes by degree, which takes time proportional to `n log n` for `n` nodes. Triangle
counting, clustering, community detection and label propagation also sort one row, the
neighbouring communities of one community or the labels around one node, and the degree
of that row or community bounds each of those sorts. Building a projection sorts all of
its edge keys. A cancel or deadline that arrives inside a sort takes effect when the
sort ends.

The Rust library, Python and Node.js reach the same runs and projections through the
dataset's `algorithms` handle. A request is the JSON of the HTTP route as a dict or an
object:

```python
ds.algorithms.projections.put("people", {"predicates": ["http://xmlns.com/foaf/0.1/knows"]})
rows = list(ds.algorithms.run({"algorithm": "pageRank", "projection": "people"}))
ds.algorithms.run_write({"algorithm": "leiden", "projection": "people",
                         "write": {"graph": "http://example.org/analytics",
                                   "predicates": {"community": "http://example.org/community"}}})
```

In Node.js the calls are `ds.algorithms.run(request)` and `ds.algorithms.runWrite(request)`
with the same `projections` methods. The JVM binding reaches algorithms only
through `SERVICE algo:…` queries.

For a clustering request with `params: {"graphalytics": true}`, the Rust, Python and
Node.js handles return `node` and `coefficient`. The default direction is forward,
and an explicit projection or predicate direction takes precedence. Summary requests
remain available. A write mapping for `triangles` is refused before computation,
while ordinary clustering continues to expose triangle counts.

### Projection export

An export writes the graph that an algorithm would run on as two Arrow tables, so that
DuckDB, a data frame library or a GPU or machine learning library can run an analysis that
Sparkles does not have. The `nodes` table pairs a number with each IRI or blank node, and
the `edges` table refers to those numbers in `src` and `dst`, with a `weight` when the
projection has one. Both tables come from one commit and hold only what the caller may
read. The [API reference](API.md#projection-export) describes the columns, directions,
parallel edges and schema metadata.

From the command line, the tables become two files in the Arrow IPC stream format:

```sh
sparkles graph algo export --store ./db --output ./people --predicate http://xmlns.com/foaf/0.1/knows
sparkles graph algo export --store ./db --output ./people --projection people --at 42
```

The command writes `people/nodes.arrows` and `people/edges.arrows` and prints the commit,
the counts and the definition as JSON. It takes the options `--direction`, `--node-class`,
`--weight`, `--default-weight`, `--aggregate`, `--graph` and `--timeout`, which also covers
the reading of a past state. A server streams both tables, one after the other, from
`POST /api/v1/datasets/{ds}/algorithms/export`.

The numeric IDs in both tables are valid only within one export, so both files belong
together. The command writes and syncs both files under temporary names before replacing
an earlier export, restoring prior files if any write or directory sync fails.

Directory locking on Linux and macOS prevents concurrent exports from mixing files. If a
crash happens between the two renames, readers can verify the matching `sparkles.export`
UUID stored in both files' schema metadata.

In Python the tables are read in the process, without a file:

```python
import duckdb
import pyarrow as pa
from sparkles.projections import register_duckdb, write_parquet

con = duckdb.connect()
with ds.algorithms.export_projection("people") as export:
    print(export.info["commit"], export.info["nodes"], export.info["edges"])
    edges = pa.table(export.edges)                # any reader of the Arrow PyCapsule interface
    register_duckdb(con, export)                  # the views nodes and edges
    con.sql("""SELECT n.node, count(*) AS degree
               FROM edges JOIN nodes n ON n.index = src
               GROUP BY ALL ORDER BY degree DESC LIMIT 10""").show()
    write_parquet(export, "people", compression="zstd")
```

`export_projection` takes a name or a definition, and `graph`, `at`, `include_inferred`,
`inference`, `timeout`, `max_memory_bytes` and `cancel`. Reading a table needs `pyarrow`,
which the wheel does not install, and DuckDB is the caller's own connection. The Arrow
buffers point into the memory that the engine wrote, so no cell is copied on the way. Each
reader starts at the first row, and DuckDB reads a view again for each query. The export
holds the projection's memory until it is closed, and batches that were already read stay
valid after that. The time between two reads does not count against the timeout.

`register_duckdb` refuses two names that differ only in the case of ASCII letters, because
DuckDB takes them for one view. `write_parquet` writes `nodes.parquet` and `edges.parquet`
through pyarrow, keeps the schema metadata and replaces the two files together, as the
command does. Sparkles itself writes only the Arrow stream format. Other layouts, such as
GraphAr or a PostgreSQL table, are made from these tables with the tools of that format.

The async API has the same call, and the export it returns is read synchronously. The Rust
library has `ds.algorithms().export(&request, &options)`, whose result writes a table with
`write_ipc` or gives its record batches one at a time. Node.js and the JVM have no export
call and can read the HTTP stream.

## Embeddings computed on write

A vector index can compute its vectors from the dataset's text through an embeddings
endpoint that speaks OpenAI's `POST /v1/embeddings` protocol. That covers OpenAI and most
hosted providers, and also local models served by Ollama, vLLM, LM Studio, llama.cpp's
server or Text Embeddings Inference. A build with the `embed-local` feature can also run
a model in the server process, as [Local embedding models](#local-embedding-models)
describes. The [embedding API](API.md#embeddings-on-write) lists the fields and
endpoints for [embeddings on write](specs/F08-embeddings-on-write.md).

With Ollama on the same machine:

```sh
ollama pull nomic-embed-text
sparkles serve --data-dir ./data --outbound-allow 127.0.0.1/32 --outbound-allow api.openai.com
curl -X PUT http://localhost:3030/api/v1/datasets/ds/indexes/vector/docs -H 'Content-Type: application/json' -d '{
  "predicate": "http://example.org/embedding", "dimension": 768,
  "embedding": {
    "url": "http://127.0.0.1:11434/v1/embeddings", "model": "nomic-embed-text",
    "predicates": ["http://www.w3.org/2000/01/rdf-schema#label"],
    "inputPrefix": "search_document: ", "queryPrefix": "search_query: "
  }
}'
```

The server refuses loopback and private destinations by default, also for embeddings,
so a local provider needs `--outbound-allow` with its address, or
`--outbound-allow-private`. An allowlist limits SERVICE and `LOAD` to the same
destinations, which is why the example lists the hosted endpoint too.

With OpenAI, the key comes from a secret the operator defines. The configuration names
the secret, never the key:

```sh
OPENAI_API_KEY=sk-… sparkles serve --data-dir ./data --embedding-secret openai=env:OPENAI_API_KEY
# "embedding": { "url": "https://api.openai.com/v1/embeddings", "model": "text-embedding-3-small",
#                "apiKey": {"secret": "openai"}, "predicates": ["http://www.w3.org/2000/01/rdf-schema#label"] }
```

`file:PATH` reads the key from a file, such as a systemd credential, each time a request
is made, so a rotated key takes effect without a restart.

After that, writes are embedded in the background. A write commits at once and its
vectors follow in a commit of kind `embed`. The index's card on the dataset page shows
the worker's state, the backlog and the last error, and has a "Re-embed" action.
`sparkles index vector status` prints the same as JSON. A search can pass text instead of a
vector:

```sparql
PREFIX spk: <urn:x-sparkles:>  PREFIX ex: <http://example.org/>
SELECT ?s ?score WHERE { (?s ?score) spk:vectorSearch (ex:embedding "rivers of southern France" 10) }
```

### Data sent to embedding endpoints

Selected literal texts and search query strings go to the configured endpoint with the
model name and API key when set. Nothing else leaves the machine, and indexes without an
`embedding` object send nothing. `--no-embedding` disables all outbound embedding calls on
a server, and `queryText: false` rejects query-text embedding for read callers.

Local commands (`sparkles update --store` and peers) do not embed.
The next server start, or `sparkles index vector embed --store db`, catches up on those
writes and sends nothing for text that was already embedded. The local commands use the local
outbound policy, which allows private addresses, and take `--embedding-secret` for keys
named by a secret. The Python package does the same with
`Dataset.indexes.vector.embed_until_idle()`.

## Local embedding models

The standard server includes the local embedding runtime and can run sentence-embedding
models without a separate embedding service. Compiling it does not load a model.
A local provider must be configured with a model snapshot before it can run.
Custom builds that omit `embed-local` still read the configuration below and report
each local model with `runtime: false`.

The models come from a model store, a directory of pinned snapshots that
`sparkles ai models` fills from the Hugging Face Hub. Each snapshot is named by its
repository and a full commit id, and every file is checked against its hash:

```sh
sparkles ai models pull sentence-transformers/all-MiniLM-L6-v2@1110a243fdf4706b3f48f1d95db1a4f5529b4d41 --data-dir ./data
sparkles ai models list --data-dir ./data
sparkles ai models verify --data-dir ./data
```

`--data-dir DIR` uses `DIR/models`, the server's default store. `--dir` names any other
directory, and so does `$SPARKLES_MODELS_DIR`. A branch or tag such as `main` is refused
unless `--allow-unpinned` is given, and then the commit it points to is recorded. A
snapshot already in the store is not downloaded again. `--manifest FILE` pulls a list
of `{"repo", "revision", "files"}` entries, and `files` limits a snapshot to the files
named. `sparkles ai models rm REPO@REVISION` deletes a snapshot.

The model configuration then names the model under a provider of the `local` kind, and a
vector index names that provider instead of a URL:

```sh
cat > models.json <<'EOF'
{ "providers": { "embed": { "kind": "local", "models": {
    "minilm": { "repo": "sentence-transformers/all-MiniLM-L6-v2",
                "revision": "1110a243fdf4706b3f48f1d95db1a4f5529b4d41" } } } } }
EOF
sparkles serve --data-dir ./data --model-config models.json
curl -X PUT http://localhost:3030/api/v1/datasets/ds/indexes/vector/docs -H 'Content-Type: application/json' -d '{
  "predicate": "http://example.org/embedding", "dimension": 384,
  "embedding": { "provider": "embed", "model": "minilm",
                 "predicates": ["http://www.w3.org/2000/01/rdf-schema#label"] }
}'
```

The server reads models from `<data>/models` unless `--models-dir` names another
directory (which may be read-only). It downloads nothing unless `--models-download on`
enables background fetches of missing pinned snapshots under the outbound policy. Both
`sparkles ai models pull` and the server read `$SPARKLES_HUB_ENDPOINT` for mirrors and
`$HF_TOKEN` for gated repositories (`pull` also accepts `--hub-token-file`).

Weights load on first use and unload after ten idle minutes (`idleUnloadSecs`). Each
model runs on its own pool of two threads by default (`threads`). On every platform,
query embeddings take priority ahead of document embeddings in the queue, and on Linux
the pool threads run at lower scheduling priority to limit how much large embedding
backlogs slow searches.

At startup, the server sets `CANDLE_NUM_THREADS=1` and `CANDLE_CPU_MASK` unless already
set in the environment, keeping Candle work inside those pools (`CANDLE_NUM_THREADS > 1`
spawns external Candle threads). `GET /api/v1/server/models` and the index card report
each model's state (`absent`, `downloading`, `present`, `unloaded`, `loading`, or
`loaded`) and memory usage.

The architectures are BERT (all-MiniLM, BGE), XLM-RoBERTa (multilingual-e5), NomicBERT
(nomic-embed-text) and Qwen3 (Qwen3-Embedding), with safetensors weights.
`"dtype": "bf16"` halves the memory of NomicBERT and Qwen3 models. A provider of the
`openai` or `ollama` kind works the same way in an index's `embedding`, with the
provider's endpoint and key, so an index need not repeat them. The [provider API](API.md#model-providers)
lists the fields for [local embedding models](specs/F12-local-embeddings.md) and
remote providers.

## The Explore overview

Explore opens on a picture of the dataset when no resource is selected. Each class with
instances is a node sized by its instance count, and each predicate between instances of
two classes is an edge weighted by its triples. The picture comes from the class
profiles of [API.md](API.md#class-profiles), and it is laid out with ForceAtlas2 in a web
worker and drawn with WebGL, so it settles while the page stays responsive. The search
box stays at the top: a resource found there, or an IRI pasted into it, opens the
resource graph as before.

Resource captions prefer RDF labels. Without a label, the graph and details use the
dataset's prefixes to shorten the IRI and update when those prefixes finish loading.

Clicking or tapping a class opens it in place. Classes with up to 5,000 instances open
directly into their members and links. Larger classes open into stored
[graph algorithm](#graph-algorithms) communities when present, or into groups split by
the most informative property (distinct values, numeric ranges, date years, or top values
plus remainder).

The line under the toolbar names the active property, and **Group by** switches properties
or lists members directly. Groups drill down the same way, members open in the resource
view, and edges between a group and the rest of the graph display link counts.

The breadcrumb above the picture shows the open path, such as `Overview › Researcher ›
30 – 39`. A crumb, or `Backspace`, closes the levels below it, and the other classes
and groups stay where they were. Pinching or the mouse wheel zooms, and dragging pans.
**List** (`Shift+O`) shows the drawn nodes as a table with their size, class and links, which
is also how a screen reader reads the picture. With the picture focused, `Tab` moves
through the largest nodes on screen, `Enter` opens one, the arrow keys pan, `+` and `−`
zoom and `0` fits the picture.

**Build a query** in the details of a selected class opens the query page on the instances
of that class, such as `?person a ex:Person`, with [the Pattern pane](#the-pattern-pane)
open beside the text. When the overview shows a past state, the query reads that state.

The counts are those the signed-in user may read: a user limited to some graphs or
under protections of triples sees the classes, groups and members of their own view
only. Opening a large group runs queries under the user's timeout and memory budget, and
a group that needs more stays closed with the budget's message. Without WebGL the
picture is drawn with the canvas renderer of the resource graph. **Built-in** shows or
hides the classes of the RDF, RDFS, OWL and SHACL vocabularies, which are shown by
default only when the dataset has no other classes.

**Group by** also offers **GraphRAG communities**, drawing communities from a
[GraphRAG build](#community-reports-graphrag) instead of classes. Each node is sized by
member count and colored by report status (or per community via **Colour by**). **Level**
sets the starting hierarchy depth (0 is coarsest), opening a community drills into
sub-communities down to individual members, and the breadcrumb tracks the path (such as
`Communities › Engineering › The payments team`).

Selecting or opening a community displays its report beside the graph with the same
summary, findings and review actions as the Communities tab. Choosing a finding highlights
its entities (with **Draw the members** to expand closed communities), while **Open
report** and **Show in Explore** switch between the two views.

The communities are those of main, so on another branch the overview says so and draws
nothing. A user whose access does not cover the reports graph is told that the
communities are not available to them and learns nothing else about them, and a dataset
that has no build says that none were built. Both notices offer to go back to the
classes. The same grouping is `by: {"reports": {}}` in
[API.md](API.md#graph-overview) and in the bindings.

The query page's graph view uses the same WebGL view for results of more than 2,000
nodes. **Max nodes** then offers 10,000, 50,000 and 100,000, and **Renderer** switches
between the canvas and WebGL views.

## Arcs on the map

The maps draw relations as well as places. In Explore, the **Map** button beside **Graph**
in the graph toolbar, or `Shift+M`, shows the drawn graph on a map. Each drawn entity that
has a geometry becomes a marker at its point, or at the centre of its line or polygon. Each
drawn edge between two located entities becomes an arc. An arc is a great circle, bowed a
little to the left of its direction so that the arcs of both directions between two places
stay apart, and it ends in an arrowhead at its target. An arc that crosses the antimeridian
is cut there and drawn on both sides.

The map finds the entities by querying for their geometries, 200 at a time with four
requests in flight. The queries run in your own view, at the state the graph slider reads,
so an entity whose geometry you may not read is not located. Entities without a geometry
are listed under the map as not located, and their edges are not drawn. The map draws only
the edges the graph already shows and asks for no relations of its own.

Arcs are colored by predicate with a checkbox and legend entry per predicate, and **Width
by** switches between count-scaled and uniform widths. Markers closer than 20 px cluster
into one marker showing its place count (internal links count on the marker), and
same-direction arcs of one predicate between two markers merge with a count label.

Zooming in splits clustered markers and arcs again. Comparing two states with the graph
slider renders added arcs in green with a `+` label and removed arcs as dashed red lines
with a `-` label.

On the query page, any result with two geometry columns, or two columns of entities that
have geometries, enables **Arcs** on the Map tab. Each row draws an arc from the first
column to the second, with **Label** selecting an optional third column.

Results with two entity columns and no geometry column gain the Map tab when looking up
the first 200 entities finds a geometry (paused while the time slider is open). Lookups
run on the result's branch and commit, using the earlier commit for entities present only
in removed rows during comparisons. Picking a row in the side list highlights its arc.

Clicking a marker or arc selects its entities and opens the selection bar with counts,
**Clear**, **Use in query**, and (in Explore) **Open as graph**. Everything outside the
selection dims across both the map and graph canvas (`Escape` clears it), persisting
across query result views until the next run.

Keyboard navigation uses `Tab` (largest markers first), `Enter` to select, and
`Shift+Enter` to add to the selection. **List of places and links in view** below the map
provides an accessible table for screen readers and touch devices, and mobile widths
resize controls to 44 px with a full-width map.

A map draws at most 20,000 places and 20,000 links before merging, and says when a result
had more. The [map measurements](specs/U11-linked-views.md#outcome) cover rendering at scale.

## Facets and Use in query

**Facets** beside the graph show how the values of the entities' properties are spread, and
brushing a facet narrows the graph to the entities in the brush. In Explore, the **Facets**
button in the graph toolbar, or `Shift+F`, opens the panel beside the properties panel. It
counts the instances of the selected entity's class, or the drawn entities when that
entity has no single class, and **Count** switches between the two when both apply. The
counts come from the server for every entity of the set, not only the drawn ones.

The panel opens with the three properties that the most entities of the set have, and **+
facet** adds others, up to six. Numbers and dates become a histogram of up to 40 bins,
with dates counted by year. Any other property becomes a list of its 12 most frequent
values, with counts for other values and none.

Drag across a histogram, or move the handles under it, to brush a range. Click a value in
a list to add it to the brush or take it out. Every other facet then counts only the
entities in the brush. The brushed facet keeps its own counts, showing what a wider brush
would add, and faint bars show the counts before any other facet was brushed.

The **Reasoning** selector above Explore's facets sets the mode they count with, and
**Demand** and **Auto** also take a rule profile. The page shares the mode with the query
page's **Options** and with Ask, so **Apply to query** opens a query that reads the same
facts. A badge beside the title names a mode other than the dataset's default. Changing the
mode counts again and clears the brushes.

The line at the bottom says how many of the set every brush keeps. Drawn entities outside
the brushes are dimmed through the selection, which then reads "selected by the facets".
**Apply to query** opens a new query for the set with a triple and a `FILTER` per brush.

On the query page, a `SELECT` result has a **Facets** tab. It counts the values of a
variable in every solution, not only the rows on screen, and **Count the values of**
chooses the variable. The result entities that the brushes keep become the selection, so
the **Graph** and **Map** tabs dim the others.

**Apply to query** adds a triple and a `FILTER` to the editor's query for each brush, such
as `?person ex:age ?age .` and `FILTER(?age >= 30 && ?age < 45)`, and leaves the rest of
the text as it was. The query's distinct count of the variable then equals the panel's
count. `Mod+Z` undoes the edit. A query with `LIMIT`, `OFFSET`, `GROUP BY` or `HAVING`
would count other entities once the filters are inside its `WHERE` group, so **Apply to
query** refuses it and says why.

With a histogram focused, the arrow keys move a cursor over the bins, `Shift` with an arrow
brushes from where the cursor was, `Enter` brushes the bin under the cursor, and `Escape`
clears the brush. The handles are sliders that the arrow keys move by a bin, and they read
out the brush and its count. **Table** lists the bins with their counts, and `Space` toggles
the focused value of a list. At a phone's width **Graph**, **Map** and **Facets** become tabs
of Explore while the facets are open. The **Facets** tab fills the screen, the selection bar
stays at the bottom of every tab, and the values and handles are 44 px targets.

**Use in query** in the selection bar writes the selected entities into the query as a
`VALUES` block at the start of the `WHERE` group. On the query page it edits the query in the
editor and binds the variable chosen beside the button, which starts as the result column
that holds the most selected entities. In Explore it opens a new query with the selected
entities and their labels. A block holds at most 1,000 entities, the first ones selected,
and a note says how many were left out. [The Pattern pane](#the-pattern-pane) draws the
block as a node whose panel adds and removes values.

## The embedding map

The embedding map draws the entities of a vector index as points on a plane, so that
entities with alike vectors sit close together. **Embedding map** on an index's card on the
dataset page, in Explore's graph toolbar and on the Similar page opens it at
`/ui/similar/map?ds=…&index=…`. The server computes the projection the first time the map is
opened and keeps it, so later visits draw at once. A persistent dataset also writes it beside
the index, and a restart reads it back while the data is unchanged.

**Layout** selects point placement (entities with multiple vectors sit at their mean):

- **PCA:** projects vectors onto the two principal variance directions, reporting explained
  variance above the map, inline for indexes up to one million vectors.
- **Neighbours:** starts from PCA coordinates and runs a force layout on the HNSW neighbor
  graph to tighten clusters (unavailable without HNSW). It runs as a background task with
  a progress bar and **Cancel** button over the dimmed previous view.

**Colour by** colours the points by their class, which is the first `rdf:type` of each
entity, or by the first value of a predicate you type, such as a community predicate that a
graph algorithm wrote back. Numbers with more than eight distinct values are coloured in up
to five ranges of equal count. The legend names the eight largest categories with their
counts and puts the rest under "other".

**Leiden communities** under **Colour by** (or `Shift+C`) runs the
[Leiden algorithm](API.md#graph-algorithms) and colors points by community. **Relations**
selects all relations, a predicate list, or a stored projection; **Resolution** tunes
community granularity, **Seed** makes runs repeatable, and **Run** executes the detection.

The run reads the map's vector commit without writing, and the server caches the result
for zooming. The legend compares drawn community counts against full-graph sizes (listing
unreached entities as "in no community"), and the URL preserves the settings.

Drag to pan, scroll to zoom, or use **Fit**, **+** and **−**. **Lasso** (`L`) and **Box**
(`B`) draw selection shapes (`Shift` adds, `Alt` subtracts). Hovering a point shows its
label, class and five nearest neighbors, and clicking opens it in Explore.

**Use in query** opens a new query with up to 1,000 selected entities (nearest the
selection center, noting any omitted) in a `VALUES` block. **Open as graph** draws the
selection in Explore, and **List** displays visible points as a selectable table.

An index of more than 50,000 entities is drawn as a density shading of every entity with a
sample of 50,000 on top. Zooming into a region fetches that region's entities, again at most
50,000, and a lasso in a sampled view selects every entity inside it, not only the drawn
ones. When the data changes after the projection was built, the line above the map shows
**Stale** and **Recompute** builds a new one. The map always shows the head of the dataset,
because vector indexes answer only at the head.

A caller whose access covers only part of the dataset gets a map of the vectors that it can
read, computed from those alone, so the map tells nothing about the others. **Index** offers
only the indexes that hold such a vector. **Neighbours** is not offered, because the
neighbour graph links readable vectors through hidden ones. Explore's toolbar links to the
map for this caller as well, and the Similar page does not.

At a phone's width the pointer modes give way to a **Lasso** toggle, so that a
plain drag still pans.

## The Pattern pane

The query page can draw the graph pattern of the editor's query. Click **Pattern** (or
press `Alt+P`) to open a resizable pane beside the editor:

- **Nodes and edges:** variables are round nodes, IRIs are prefixed rectangles, literals
  are rounded boxes, triple patterns are predicate-labeled edges (dashed for variable
  predicates, path-labeled for simple paths like `ex:partOf+`), and `?x a ex:Person`
  renders the class under its node.
- **Filters and groups:** single-variable constant filters (such as `STRSTARTS(?name, "A")`)
  render as chips on the variable, `OPTIONAL` draws a dashed hull, and `GRAPH`, `MINUS`,
  `FILTER NOT EXISTS` and `UNION` branches draw tinted labeled hulls (negations in red).
- **Values and modifiers:** single-variable `VALUES` blocks attach as linked nodes, and
  the bottom strip lists projection, `DISTINCT`, `LIMIT`, `OFFSET` and other modifiers.

The pane draws any query that parses, but it edits only a part of SPARQL. That part holds
triple patterns, filters, one level of `OPTIONAL`, `UNION`, nested groups and `GRAPH`. It
also holds `VALUES` with one variable and at most 1,000 terms, and `MINUS` and
`FILTER NOT EXISTS` around triple patterns alone. Everything else, such as `BIND`,
subqueries, `SERVICE`, `FILTER EXISTS`, a `UNION` inside a `UNION` and a `VALUES` of
several variables, is a locked block. A locked block shows its kind and its text, comments included, and dotted lines join it to the
variables it shares. The editor edits locked blocks, and edits made in the pane never
change their text.

The pane builds and edits queries. **+ Node** (`N`) asks for a variable, an IRI or a
class, and the picker lists the dataset's classes with their instance counts. The new
node waits on the canvas, dimmed and dashed, because SPARQL has no free variables, and
nothing is written until an edge uses it. A class becomes a variable named after it, such
as `?person` for `ex:Person`, and the edge that first uses it writes `?person a
ex:Person` too. With an empty editor the pane offers **+ Node** and the five classes with
the most instances, and the first edge writes the whole query.

**+ Edge** (`Shift+E`, or **Edge from here** in a node's panel) writes a triple pattern from a
source, a predicate and a target. The predicate picker lists predicates that instances of
the source's class use, then those whose values are instances of the target's class, each
with its count, then the rest. It also accepts a full IRI or a prefixed name that the list
lacks.

The triple goes into the group that holds the source's patterns, after the last part of it
the pane edits and after any following locked block that uses a variable the triple binds.
If the dataset declares a prefix that the query lacks, the edit adds its `PREFIX` line. A
prefix that neither declares is refused.

The schema and counts come from the query page's branch and **At** state, under the
reader's own view, so a predicate the reader cannot see is not listed. When the schema
cannot be read, the pickers say why and take typed names only.

Selecting an element opens a panel with its edits:

- An edge's panel changes the predicate, offers the paths `p+`, `p*`, `p?` and `^p`, and
  takes a typed sequence or alternative such as `ex:a/ex:b`. **Optional** moves the triple
  into `OPTIONAL { … }` or back out, and **Delete** removes it.
- A variable's panel renames the variable everywhere the pane edits. When a locked block
  uses the variable, the pane shows the block and asks whether to rename it there too.
- **Delete** on a node removes every triple that touches it and the filter chips left
  without a bound variable.

A variable's panel also adds a filter (`F`), and the form depends on the datatypes the
variable's values were seen with. Numbers and dates get ranges, strings get `CONTAINS`,
`STRSTARTS`, `STRENDS` and `REGEX`, and language-tagged strings get `LANGMATCHES`.
`BOUND`, `isIRI` and `isLiteral` are also offered. The filter goes after the last triple
that binds the variable, and its chip opens the form again to change or delete it.

A locked block is deleted only after a confirmation that shows its text. A locked block
that uses a variable nothing binds any more gets a red border and the note "uses ?y, which
nothing binds now".

An edge's panel places the edge into a group: **Minus** and **Not exists** exclude
matching edges (requiring another pattern sharing a variable), **Graph…** scopes the edge
to a named graph, **Or…** adds a second predicate as a `UNION`, and **Take out of** moves
the edge back out.

A group handle's panel adds edges, adds `UNION` branches, edits a `GRAPH` target, or
deletes the group (after any locked block or filter inside it is removed). The pane
refuses to detach an edge from a filter, `MINUS` or `BIND` that depends on a variable
only that edge binds, and removes a group once its last triple is deleted. **Values** in
a variable's panel attaches a `VALUES` node whose panel lists and edits the first 50
entries.

The strip under the drawing has a checkbox per variable, and the first change turns
`SELECT *` into the list of variables. It also sets `DISTINCT`, `LIMIT` and `OFFSET`.
**Count matches** runs `SELECT (COUNT(*) AS ?n)` over the pattern with a five-second
timeout and shows the count, or "The count timed out after 5 seconds" when the time runs
out.

Each edit changes only the text it must, as one change to the editor, so `Ctrl+Z` (`⌘Z`
on a Mac) in the editor or anywhere in the pane undoes it in one step, the same as typing.
The pane makes an edit only when the server would accept the result and the result holds
exactly the change asked for.

The pane redraws 150 ms after typing stops. Text that does not parse leaves the last
drawing on screen, dimmed, with the line and column of the error, and the pane makes no
edits until the text parses again. A node keeps its place while the text around it
changes, a new node appears next to the nodes it connects to, and a variable renamed in
the editor keeps its position. **Tidy** lays the whole pattern out again. The browser
keeps the positions of each query, at most 200 queries, so a query opened again from the
history or as a stored query draws the same picture.

**List** shows the same elements as rows in the order of the text, which is also how a
screen reader reads the pattern. With the canvas focused, `Tab` and `Shift+Tab` move
through the elements in text order, the arrow keys move to the nearest element in that
direction, `Shift` with an arrow moves the focused node by 16 pixels, `Enter` opens the
element's panel, `Delete` removes the focused element, `O` toggles optional on an edge,
`N`, `Shift+E` and `F` add a node, an edge from the focused node and a filter on the focused
variable, and `Escape` closes a form or panel, then returns to the editor. A polite live
region announces each edit.

A result has a **Pattern** tab that draws the query that produced it, read-only, and
**Edit** puts that query in the editor with the pane open. On a phone the editor and the
pane are two tabs, **Text** and **Pattern**, over the same query, and every control
keeps a 44-pixel touch target. The strip folds into a **Query options** sheet, and
**+ Edge** takes two taps, on the source and on the target or **New node**, then opens
the predicate picker on the whole screen. The pane needs the formatter's WebAssembly module (see
[ui/README.md](../ui/README.md#formatting-in-the-browser)). Without it the pane says so
and draws nothing.

### The plan on the pattern

**Plan on pattern** draws the plan of the query that ran on its pattern. The switch is in
the toolbar of the Plan tab and in the header of the Pattern tab and the Pattern pane. It
is one setting for all three, kept per viewer. The handle of a `MINUS`, a `UNION` or a
`FILTER NOT EXISTS` of the `WHERE` group shows the numbers of the operator that evaluates
it when it is the only block of its kind and the plan has one such operator.

- **Edge:** estimated and actual rows of the triple-pattern operator (such as `est 214 · rows 214`), scaled in width by the logarithm of its rows.
- **Orange edge with `⚠`:** actual rows are more than ten times or less than a tenth of the estimate, shown with the ratio (`×1,338` or `÷40`).
- **Class under a node:** row numbers for its `?x a C` pattern.
- **Filter chip:** rows entering the filter and rows passing it.
- **Numbered badge:** join on that variable in plan order, with its operator and row count.
- **Locked block:** operator numbers when it is the only block of its kind and maps to one plan operator.

**Rows** and **Time** in the bar above the drawing switch between rows and each operator's
own time. In **Time**, the operator with the largest share is marked `●`. A star join that
reads several triples shows its numbers on each of their edges and says it is shared.
Patterns that match nothing on the drawing, such as those the planner rewrote, are listed
under **N operators not drawn**.

On the Pattern tab the plan tree sits beside the drawing. Clicking an edge, badge or chip
selects its operator in the tree, and selecting an operator lights the edges and nodes it
reads. Hovering over or focusing a join badge lights the edges below that join. With the
canvas focused, `J` moves through the join badges in plan order and `T` switches between
rows and time, and a screen reader hears each element's numbers after its description. On
a phone the tree is the Plan tab, and a tap on an edge opens a sheet whose **Show in
plan** switches to it.

The numbers come from the plan the page already has, and the bar names its commit and
branch. An **Explain** shows estimates only. A reader whose view a graph grant limits gets
actual rows only and no `⚠`. The Pattern pane beside the editor draws the plan only while
its text is the text that ran. The result's Pattern tab always draws the text that ran.

### The plan of a running query

A query that runs longer than a second shows its plan before its result. Each operator has
a state, which is `waiting`, `running`, `done` or `skipped`, with its rows and times so
far. A scan also shows how much of its range it has read. The line above the tree gives
the elapsed time, the rows sent, the memory that the operators hold and the spilled bytes.

`●` marks the operator that took over half of the time so far, and `⚠` marks one whose
rows reached ten times its estimate. With **Plan on pattern** on, the Pattern pane shows
the same counts on the drawing. When the query ends, its result replaces the plan. The
plan stays open if the Plan tab was chosen during the run. When an earlier result is still
on screen, that result stays and the Plan tab opens the live plan.

**Stop** cancels the query and keeps its plan with the last counts, which are partial.
**Stop and explain** also opens the explanation of that plan. **Cancel** in the toolbar
discards the run instead.

**Running queries** on the **Admin > Server** page lists the queries that the reader may
see, which for a server administrator are those of everyone. **Live plan** opens the plan
of a query and **Stop** cancels it. The list on the dataset page has the same two actions.
A query from another client has a live plan only when that client
[asked for its progress](API.md#live-query-progress).

### From an operator to its patterns

Hovering over, focusing or selecting an operator of a plan marks the triple patterns,
filters and blocks that it and the operators below it evaluate. The marks appear in the
editor and on the Pattern pane, with or without **Plan on pattern**. Placing the caret in
a pattern of the editor, or clicking its edge in the pane, selects the operator that reads
it. This works in the Plan tab, the Explain view, the result's Pattern tab and the partial
plan under **Explain why**.

In the plan tree, the up and down arrow keys, `Home` and `End` move between operators. The
right arrow opens an operator and the left arrow closes it or moves to its parent. `Enter`
selects an operator, and `Escape` clears the selection.

A strip under the plan shows the operator's estimated and measured rows, its own and total
time, and its memory. The planner estimates rows only. Memory comes from the operator's
counters, which few operators report, and the strip names a missing number instead of
showing zero. The peak memory of the whole query is shown apart from the operator's.

| State | Meaning |
|---|---|
| **Measured** | The plan ran to its end. |
| **Partial** | The query stopped early, so some numbers are incomplete, or the server sent times or memory without row counts. |
| **Estimate only** | The plan comes from **Explain** and did not run. |
| **Unavailable** | The plan ran, but the server sent no rows, times or memory with it. |
| **Stale** | The editor's text differs from the text the plan is of. The numbers stay and the marks in the editor go. |

A pattern that the pane draws only as part of a locked block, such as one inside a
`UNION`, is not marked by itself, and the strip counts it as not highlighted. A saved query runs from
the text on the server, so its plan shows the numbers without marks.

## Lenses on the graph

A lens changes how the graph draws its nodes and edges from data about them. The resource
graph in Explore and the query page's graph view have a **Lenses** menu in their toolbar
(shortcut `Shift+L`) with one row per channel, and each channel has at most one lens on at
a time.

Explore keeps **Fit to view** and **Re-run layout** in the graph toolbar. The lens menu
opens below the toolbar, and its phone sheet scrolls within the space below those controls.

* **Size** draws a node's area in five steps of the drawn values, so that one outlier does
  not flatten the rest. It offers the degree in the drawn graph, the degree in the dataset
  and a numeric property of the drawn nodes. A node without a value keeps the smallest
  size, and the legend counts it as "no value".
* **Colour** gives twelve colours to the categories with the most nodes and "other" to the
  rest. It offers the node's class, the named graph it is used in and a property's values.
  The class lens reads the asserted classes, since with reasoning every node would also
  be in each superclass. A node with several values takes the one most drawn nodes share.
* **Badges** puts a pill with an `i` and a count in the corner of each node that has
  inferred edges. In Explore it also offers **validation results**, the
  [validation overlay](#the-validation-overlay).
* **Edges** draws the edges that the reasoner added dashed, with an `i` before their
  label. An edge counts as inferred when the graph shows it and a read without reasoning
  does not, which covers materialized inferences and RDFS on read alike. A triple that is
  both asserted and inferred stays solid. While the lens is on, `rdf:type` edges are no
  longer dashed, so that a dash means one thing.

The edge lens is on by default when the dataset has materialized inferences or RDFS on
read, and the badge and edge lenses are absent when it has neither. `Shift+1` to `Shift+4`
turn the size, colour, badge and edge lens off and on again.

The legend in the canvas's corner lists each encoding in words, such as "size is degree
in the dataset, larger is higher" and "colour 3 is `ex:Employee`", with the number of nodes
of each entry. Clicking an entry, or `Enter` on it, rings its nodes and fades the rest,
and a second click clears them. **List** shows the drawn nodes as a table with a column
per active lens, ordered by the size lens's value when one is on, and a screen reader
hears each lens's result in a polite announcement. On a phone the menu is a bottom sheet
and the legend a strip along the top of the graph that opens on a tap.

The lenses read the drawn nodes with one query per 200 terms and at most four queries in
flight, at the state the graph shows, so they follow the time slider. They read under the
signed-in user's view, and a grown graph reads only its new nodes. Nothing they compute is
saved. Lenses apply to at most 20,000 drawn nodes. On the query page, the edges of a
`CONSTRUCT` result are also read with reasoning, so that a constructed triple that is not
in the data is not taken for an inferred one.

In compare mode on the time slider, a size lens whose values come from the dataset shows
each node's value at the right handle and its change since the left handle in the tooltip
and the list.

### Algorithm lenses

The size channel also offers PageRank, betweenness, BFS depth from a node, k-core and
triangles, and the colour channel WCC components, label propagation, Louvain and Leiden
communities. These lenses run the [graph algorithms](#graph-algorithms) without writing
anything back.

Each algorithm lens has a **scope**.

* **drawn graph** runs over the drawn nodes and the edges among them, as one
  `SERVICE algo:` query. It is the default, takes at most 1,500 drawn nodes, and runs
  again once the graph has been still for a second.
* **projection** runs over the whole dataset, on the drawn edges' predicates, one of them,
  or a stored projection, and the drawn nodes show their values in that larger graph. The
  run goes on in the background with a progress bar and **Cancel**, and the server keeps
  its result, so changing the drawing reads the kept result instead of running again.

The menu also shows the parameters a person would change, such as damping and iterations
for PageRank or resolution and seed for Leiden, and a changed value runs the lens again.
Louvain and Leiden show their last level unless another is picked, and BFS asks for the
node to start from. The lens's row shows the run's summary, such as the iterations and
whether PageRank converged, or the modularity of the communities.

Community colours stay with their communities. When a new run, such as Leiden with another
seed, finds a community that holds half or more of an earlier community's members, it keeps
that community's colour. The legend gives each community's size, such as "community 12, 41
drawn of 3,980" for a projection run.

When the dataset has [GraphRAG reports](API.md#graphrag) that you may read, the colour
channel offers **GraphRAG community**, with a level picker, and each legend entry links to
the community's report in the Communities tab. The lens is absent on a branch and at a past
state, and the menu says why.

A projection run waits while the time slider plays, with the note "paused while playing",
and runs when play stops. Above 20,000 drawn nodes only a size lens with projection scope
runs, and it shows the top 1,000 drawn nodes by value, with the rest at the smallest size.
A server older than the view-only runs leaves projection scope disabled with the reason,
and drawn-graph scope still works.

### Why is this inferred?

Clicking a dashed edge, clicking **Why?** beside an inferred property value, or pressing
`W` while that button has focus opens **Why is this inferred?** in place of resource
details.

The header summarizes the conclusion and supporting facts in one line, followed by the
derivation tree from
[`POST /api/v1/datasets/{ds}/reasoning/explain`](API.md#explanations). Derived nodes name
their rule (such as `rdfs9` or `cax-sco`), leaves name their asserting graph (clickable
to view the exact statement), repeated premises show "as above", and depth-truncated
subtrees offer **Expand**.

**Plain**, **Manchester** and **Raw RDF** switch how the facts are written, as sentences,
as OWL axioms in Manchester syntax or as triples with full IRIs. A triple that is no axiom
of its own is written as subject, property and value in Manchester syntax. The justification
panels have the same switch.

**Show on graph** draws every premise of the tree on the canvas and highlights them with
the explained edge, so the chain that produced the edge can be followed on the picture.
It shows the type edges and literals when the tree needs them. **Next** moves to another
derivation whose top rule differs, up to five, and the footer gives the derivation's
number, its depth and the commit the inferences were computed at.

When the inferences are stale, a note above the tree says that it shows them as they were
computed, and how many commits came since. A triple whose derivations all need facts you
cannot read answers "No derivation found", the same answer as a triple that is not
entailed. A derivation deeper than the search limit says so. While the time slider shows a
past commit, the panel says that it explains inferences at the latest commit only, instead
of showing a tree that may not hold at that state.
`Escape` closes the panel, and at phone width it is a full-height sheet.

The same trees come from `sparkles graph reason explain --why`, which takes the triple in Turtle with the
database's prefixes and prints the tree as text or, with `--format json`, as the route's
answer. Each derived fact has one `via` branch with its rule, profile and premises, and `(*)`
marks a fact whose proof is shown above:

```text
ex:tom a ex:Animal
└─ via rdfs9 (subclass membership) [rdfs]
   ├─ asserted: ex:Cat rdfs:subClassOf ex:Animal [graph: default]
   └─ asserted: ex:tom a ex:Cat [graph: default]

depth 1, from commit 2
```

`--raw` prints the indented listing of earlier releases. With `--server`, `--raw` prints the
answer as one line of JSON, which was the only form there. The command exits with 1 when
no derivation is found and 2 when the search runs out of its budget, also with `--server`.
The MCP tool `explain_inference` and the library call `Dataset::reasoning().explain`
return the same trees as JSON.

A derived node also shows the conditions the instance passed, and in **Raw RDF** the values
its rule bound. Generalized intermediate facts are labeled, and a partial response marks the
premises that need a separate explanation.

![Explore showing a verified hypothesis for a missing type](images/explore-why-not.png)

Expand **Why not…?** in a resource's properties, enter a property and value, and choose
**Find missing facts**. The panel lists small sets of facts that would derive that
triple, with a verified tree for each set. Blank-node placeholders stand for a fresh
resource shared by those facts. A failed condition is shown with its blocking fact when
available. The search changes no data and says when other possibilities may exist.

Use `sparkles graph reason explain --store DB --why-not '<http://ex.org/rex> a ex:Pet' --max-missing 2`
for the same answer in the CLI. Each hypothesis lists its missing facts with a `+` above the
tree, also when `--max-depth` cuts the tree before it reaches them. `--source demand`
derives from current inputs, and `--profile owl-rl` selects a program when none is
recorded. `--source materialized` explains the recorded materialization at its original
commit, including stale facts.

The Diagnostics panel can show minimal supports for a finding and probe a class for
unsatisfiability. Expand a support to see ontology axioms and assertions separately.
Choose **Remove on a branch** beside a support fact, then **Create branch and preview**
to create a draft from the finding's commit and preview deleting that exact asserted
fact, including its reasoning changes. Review the candidate before choosing
**Apply removal on branch**. The source branch is unchanged.

![Preview a support fact removal and its reasoning changes](images/reasoning-support-preview.png)

The merge page's **Include reasoning changes** option compares the complete merged
candidate with the target before the merge. Its program selector also permits an explicit
profile. A branch review has **Compare entailments**, pinned to the upstream and review
heads, so it shows the reasoning consequences alongside proposed facts.

### Reviewing write consequences

**Consequences** on the merge page and **Review consequences** in an editor's write preview
open one drawer over the pending write. The editors are the ontology, thesaurus and shapes
workbenches and the entity page. **Preview** opens the same drawer for an update on the
Query page and for the files in a dataset's **Upload data** panel. The drawer leaves the page or dialog behind it usable,
Escape closes it and returns the focus to the button that opened it, and it has four tabs.

- **Facts** lists the asserted additions and removals as N-Quads statements with their
  exact terms, and copies one statement or the whole listed set.
- **Inferences:** computes gained and lost entailments plus new consistency findings under
  a selected program. Lost triples show derivations at the pre-write commit, while gained
  triples show derivations using added facts when found within bounds. Proofs display only
  when explanations match the preview's program and graphs with all premises known;
  otherwise the drawer reports an unverified proof (including for recorded custom rule
  sets, where explanations apply backward rules the preview skips).

  Fast-forward merges carry the source's facts, so new findings or unsatisfiable classes
  show minimal supports under a named program (or as an inspection under **Recorded
  program**, since source and target rules can differ). Non-fast-forward merges have no
  commit before landing, so justifications are unavailable; **Inspect on the source**
  checks the source branch alone without target facts.
- **Shapes** shows the write-time guard's SHACL or ShEx outcome, with the blocking results
  the write introduces, the ones it resolves and the ones that remain. A dataset without a
  guard has no result here.
- **Answers** shows the merge gate's required checks, or the refusal that a previewed
  override sets aside with the reason for it, and the removed facts, each with a
  **Preview removal** action. It creates a draft branch after a confirmation and shows
  what stops being inferred when only that fact is removed.
  Sparkles does not report which stored answers a write changes, and the tab says that they
  are unknown.

Each tab states when its content is loading, stale, incomplete, unavailable, unsupported or
refused for lack of access. A preview becomes stale when a branch that it read moves or is replaced, which
the drawer checks every ten seconds, and its contents stay listed under the warning until
it is refreshed. A capped list gives the number listed and the total. An editor computes
inferences in a separate dry run, so a comparison that exceeds the reasoning budget leaves
the edit's own preview and its **Commit** button as they were.

### Previewing an update or upload

**Preview** beside **Run update** on the Query page runs the editor's update as a dry run
on the selected branch and lists its first 200 changes. **Commit update** makes the write,
and **Cancel** closes the drawer without one. **Preview** in the **Upload data** panel does
the same for the queued files with their target graph and table options.

A commit is conditional on the head that the preview read. If another write lands first,
the server refuses it and nothing changes, so the preview has to be made again. **Commit**
also stays disabled after the update text, the files or their options change, until
**Refresh the preview** runs the new input. A write that would change nothing or be refused
shows its reason and cannot be committed.

The **Upload data** panel also takes an RDF Patch in Jena's text form (`.rdfp`) or Thrift
form (`.trp`). A patch is applied by itself in one commit and names its own graphs, so the
panel accepts neither other files nor a target graph beside it. Previews of files and
patches need a server that confirms conditional uploads.

For scripts, compare two retained states with
`sparkles graph reason diff --store DB  main..feature --format json`. Use
`sparkles graph reason run --store DB --check --justify --format json` for findings and their first
minimal supports. [Entailment diffs](API.md#entailment-diffs) and
[minimal justifications](API.md#minimal-justifications) document the HTTP and library forms.

## The Quality card

The dataset page shows a **Quality** card when the dataset's write-time guard keeps its
[data quality history](API.md#data-quality-history). It draws the number of violations,
warnings and infos after each recorded commit, or of nonconformant associations for a ShEx
guard, each on its own scale. The axis counts commits, or time when every commit's time is
known. A shaded stretch marks commits without recorded results, such as those written with
validation bypassed. The card shows the last 500 recorded commits, and **Range** widens it
to 10,000. On a page that shows an earlier commit, a dashed line marks that commit and the
results are those of that commit.

Hovering a commit shows who made it and what it changed. The arrow keys move between
commits when the chart has the focus, and **Table** lists the same values as rows. A `▲`
marks a commit that introduced more than 10 results, or more than a tenth of the results
after it. A new validation configuration adds its own row, which has no `▲` because no
commit introduced the difference. The five latest of these are listed under the chart.

The table below the chart groups current results by shape, constraint and path and names
the commits that introduced them (**diff** opens the History panel for that commit, while
unvalidated ranges show captions like *after commit 4, by commit 7* without **diff**).
Expanding a shape opens its results with focus nodes linking to Explore.

Older pre-record results offer **Find** to locate their introducing commits, and states
exceeding the tracking cap display totals or unattributed groups. Dataset admins can click
**Backfill** (every commit, or 1 in 10 / 100) to populate historical points, or enable
**Validate past commits after saving** when creating a guard.

The card is hidden from a caller whose grants cover only some graphs of the dataset.

## The validation overlay

Explore can badge SHACL and ShEx results on drawn nodes. When a dataset has a
[write-time guard](API.md#write-time-validation), the **validation results** badge lens
([Lenses on the graph](#lenses-on-the-graph)) is on by default (`Shift+3` re-enables it,
and the browser remembers the toggle). Callers whose grants cover only selected graphs do
not see the lens because validation requires full-dataset read access.

The overlay validates up to the first 1,500 drawn nodes in sequential batches of 500, so
cost scales with the view instead of the whole dataset. When reading the head against the
active guard, it reuses [data quality history](API.md#data-quality-history) without
re-validating unless the head is absent or ambiguous.

While the lens is on, the **Shapes** picker under the menu's channels chooses where the
shapes come from. The write-time guard is the default, and a ShEx guard validates with
its own schema and shape map. A shapes graph of the dataset can be named by its IRI. The
shapes the Validate panel of the dataset page last validated with can be used too, and
without a guard they are the default.

A node with results gets a badge with its count and its worst severity, `✕` for a
violation, `⚠` for a warning and `ⓘ` for an info. A literal drawn as the value of a
result gets the same mark. The overlay validates every node the canvas draws, including
the nodes the path finder adds. The legend groups the nodes by their worst severity, and
a click on an entry selects its nodes. The canvas's **List** view has a **validation
results** column, such as "✕ 1 violation".

A click on a badge opens the node's results, grouped by shape and constraint, with the
path, the value and the messages. `V` opens the results of the selected node, and
`Shift+V` selects the next node with results. **Show triples** draws the focus node, the
edge of the result's path and the value, and marks them. At 390 px the results open as a
sheet at the bottom of the screen.

**Suggest fix** drafts a SPARQL Update for common single-predicate constraints
(`sh:minCount`, `sh:maxCount`, `sh:datatype`, `sh:class`, `sh:in`, `sh:hasValue`,
`sh:closed`, and the ShEx cardinality, datatype, value-set and closed failures). Missing
terms appear as placeholders such as `?value` that must be filled in before **Preview**.
When the guard covers one named graph, the update targets it; for multi-graph guards or
`--union-default-graph` servers, it wraps triples in `GRAPH ?graph`.

**Preview** runs a [dry run](specs/C15-write-previews.md), listing changes and
whether the guard still flags the issue (or noting when partial validation leaves other
results unchecked). **Run** commits only after previewing the same update text and
re-validates the drawn nodes; **Open in Query** sends the draft to the query editor
instead. Complex paths, `sh:pattern`, `sh:sparql`, `sh:node` and qualified shapes receive
no suggestion.

With the graph's **History** open, the overlay validates the state the slider shows, and it
pauses while the history plays. It validates the drawn nodes as focus nodes, so a
SHACL-SPARQL constraint that looks beyond its focus node can give different results in a
full validation, and the overlay says so when such a result appears. A caller whose
grants cover only some graphs of the dataset cannot validate it, and the overlay shows
"Validation needs access to every graph". A validation over the server's result budget
shows the error and no badges.

## Editing forms

A dataset's SHACL shapes double as [editing forms](specs/U02-shape-driven-forms/README.md).
When a node shape targets the resource selected
in Explore and the caller may save, the side panel shows **Edit**, which turns the
properties into a form. `/ui/datasets/{name}/edit?iri=…&branch=…` opens the same form on
a page of its own, for links from other tools. The shapes come from the dataset's
write-time SHACL guard by default ([Write-time validation](API.md#write-time-validation)),
and the dataset's `forms` setting can name shapes graphs instead or draft shapes from the
data. Forms from drafted shapes say that the shapes are not enforced.

The form merges property shapes from every applicable node shape, groups fields by
`sh:group`, orders them by `sh:order` and labels them by `sh:name` with `sh:description`
help text. Inputs adapt to constraints (radio buttons or selects for `sh:in`, checkboxes
or three-way selects for booleans, date/number inputs with type steps and bounds,
language-tagged text for `rdf:langString`, text areas for long strings, full-text-backed
entity pickers for `sh:class` and IRIs, and generic term inputs otherwise), and honor
known `dash:editor` and `dash:viewer` overrides.

Unshaped triples appear read-only under **Other properties**. Hidden fields are omitted,
and `dash:readOnly` or write-protected fields are shown read-only with the
reason beside them (values in unwritable graphs stay read-only inside editable fields).
A field on a sequence, alternative or repeated path, such as the name of an employer, edits
the statement at the end of the path, which may belong to another resource. A value that
several statements lead to stays read-only. When the path ends at several resources, a new
value takes the place of an existing one, and the form offers no other way to add one.
Date-time values preserve their timezone on edit, and new `xsd:dateTimeStamp` values take
the browser's offset.

The form's fields follow the property shapes:

- A field with `sh:node` shows each blank-node value as a nested form of that shape, so a
  SKOS-XL label or an address is edited under its resource. **Add** starts a new child
  from the shape's empty form. Removing a child deletes its triples and the edge to it,
  unless another resource or a hidden triple still refers to the child, in which case only
  the edge goes. Values that repeat through a cycle are shown once, with a note.
- A field with SHACL 1.2 list constraints such as `sh:memberShape` edits its `rdf:List` as
  an ordered list whose members can move or be removed. A save replaces the stored list. A
  field without a list gets one with its first member. A malformed list is read-only.
- A field whose `sh:or` or `sh:xone` names alternative value shapes offers a **Kind of**
  select for each value, which chooses the constraints the browser checks and the widget
  that edits the value.
- Nested values at the end of a sequence, alternative or repeated path open as nested forms
  too.

A class that a node shape targets gets **New instance** in the schema tab, which opens an
empty form at `/ui/datasets/{name}/edit?class=…`. The first save mints the resource's IRI
from the `forms` setting's `newIri`, a `urn:uuid:` IRI by default, writes its `rdf:type`
with the values, and opens the form of the new resource.

The browser validates values live as you type (XSD lexical forms, patterns, lengths,
numeric and date ranges, allowed values, counts, `sh:languageIn` and `sh:uniqueLang`),
reporting issues inline and totaling problems and changes in the footer bar. **Preview**
runs a server dry run covering all constraints, including `sh:class`, `sh:node` and
SHACL-SPARQL, following shapes beyond a fixed radius and refusing if full discovery
exceeds its allowance (invalidating any earlier approval).

**Save** writes one commit with the entered message. Under a `reject` guard, Save checks
first and blocks failing writes; otherwise a save with problems asks to confirm via
**Save with problems**. Failed saves show a clickable error summary at the top of the
form, and fields lock during save and reload so in-progress edits are not lost.

Saves go to `main` when the caller may write it and it is not protected. When `main` is
protected, or the `forms` setting's `saveTo` is `branch`, the first save creates the
editor's branch `edits.{user}.{yyyymmdd}` from `main`'s head, and the form then edits that
branch. Its banner counts the branch's commits and links to the merge page with
**Review and merge**. The branch menu in the form's header opens the form on another
branch.

A save sends the values the form loaded for each field it changes. When another commit
changed one of those fields meanwhile, the form lists the value it loaded, the value now
stored and the person's own, and **Keep mine** or **Take the stored values** settles each
field before saving again. On a field whose values each stand at a fixed place of a longer
path, **Keep mine** keeps only removals, because the form cannot tell where another commit
put a value. Changes to other fields never conflict. The changes to nested
children and lists go into the same commit as the rest of the form, and a child that
another commit removed meanwhile shows a conflict on its parent's field.

The `forms` settings kind sets the shapes source, the shapes graphs, where saves go, the
branch name template, the graph that new values go to and how new instances get IRIs
([API](API.md#the-forms-settings-kind)). The dataset page's **Settings** tab edits it.

## The time slider

The web UI reads a past state of a dataset with a slider. It is a bar under the toolbar of
a view, and moving its handle reads that view again at another commit. It writes the same
`at` selector that the query page's **At** field and `?at=` take, so the two always name
the same state. The slider needs a dataset whose history is readable, which
[Point-in-time reads and snapshots](API.md#point-in-time-reads-and-snapshots) describes.
A commit that retention has dropped is hatched on the track and labelled **gone**.

The slider appears over five views.

* **Query results:** the **History** button on the query page (shortcut `H`) opens it.
  The query runs again at the commit the handle names, and the result says which state it
  read.
* **An entity:** in Explore, the properties panel of a selected resource has a **History**
  button (`H`). Its track holds only the commits that changed the resource's triples.
* **The graph:** **Graph history** (`Shift+H`) reads the drawn neighbourhood at a commit.
  Expanded nodes stay expanded at that commit, and appearing or disappearing nodes fade
  unless reduced motion is enabled.
* **The schema:** **Schema history** on the schema tab reads the class tree and the
  property list at a commit.
* **Agent memory:** the Memory tab's **As of** control is the same slider.

Press `C`, or use **Compare**, to add a second handle. The view then shows the state at the
right handle and marks what changed since the left one. A row only the later state has
carries a `+` and a row only the earlier state has carries a `−`, and the chips above the
table filter by **added**, **removed** and **unchanged**. In the graph, added elements are
solid with a `+` badge and removed ones stay as dashed ghosts. The schema tab shows the
change of each count, such as `+120`. On the map, added features are drawn larger and
removed ones faded. Each change is marked by a symbol and a shape as well as colour.

The arrow keys move the focused handle by one commit and `PageUp` and `PageDown` by ten.
`Home` and `End` go to the oldest readable commit and to head. `S` and `Shift+S` jump to the
next and previous named snapshot, `Space` plays through the commits, and `Escape` closes the
slider. **Play** waits for each read to finish before it takes the next step. **Follow**
keeps a view at head up to date by listening to the dataset's change feed.

When a branch has more than 2,000 commits, the track shows buckets of commits with the
size of their changes, and zooming narrows the range until each commit is listed. The
buckets come from `GET /api/v1/datasets/{ds}/commits/timeline` ([API](API.md#the-commit-timeline)).

Compare mode also takes the head of another branch as its left side. Choose it in the
**Compare with** menu. The query page then runs the query on both branches and the Explore
graph and schema tab compare the two heads, which shows what a branch has changed before a
merge.

A comparison in the browser lists at most 10,000 rows on each side, and it compares only
complete results. When a result is larger, or the row limit cut it, the page compares the
counts, marks no row and says so, because a prefix of the rows says nothing about the rows
after it. For a query that was typed in, and not for a stored query or a comparison with
another branch, the page then offers **Compare on the server**. It calls
`POST /api/v1/datasets/{ds}/sparql/diff`, which runs the query at both states and returns the rows only
one of them has ([API](API.md#comparing-a-query-between-two-states)). The table then
lists those rows.

The address keeps the view. The query page adds `ds`, `at`, `from`, `against` and `branch`
to its URL while the slider is open, and Explore uses `at`, `from` and `against` next to its
existing `ds`, `iri` and `tab`. Opening such a link restores the same handles and the same
table.

### Scrubbing through meaning

**Scrub** in the dataset page's History panel opens the slider over the branch's commits with
three deltas below it. They compare the commit under the handle with its parent, or the two
handles in compare mode. Dragging updates them when the handle pauses, and the arrow keys
step from commit to commit.

* **Class hierarchy** lists the classes, subclass and equivalence axioms added and removed in
  the default graph and its imports ([ontology diff](API.md#ontology)).
* **Entailments** counts the inferred triples gained and lost under the dataset's recorded
  reasoning program on the selected branch ([entailment diff](API.md#entailment-diffs)).
* **Shape violations** validates both commits against the shapes of the write-time SHACL
  guard and lists the results introduced and resolved ([SHACL](API.md#shacl-validation)).

Each delta names the commits it compares and has a state of its own. **Stale** marks a delta
of the previous position while the next one loads. **Unavailable** marks a read that failed or
a commit whose state is no longer kept, and is never shown as a commit without changes.
**Unsupported** marks a question the server or the dataset cannot answer, such as shape
violations without a SHACL guard. Each position derives and validates two whole states, so
large datasets take longer to scrub. A move cancels the reads of the position before it.

A square under a commit marks a change to the ontology, to rules or to shapes, and the History
list and the commit graph name which. The marks come from the
[change log](API.md#history-queries), so a commit that the log does not hold is marked **not
classified** instead of passing for a data commit. The log starts at commit 1, so the commit
that created the dataset is not classified. The marks recognize the terms of RDFS, OWL, SHACL
and SWRL. A change only to a `sparql:` or custom function in a node expression counts as data.
Changes to the reasoning program or to the
guard's configuration are not commits and carry no mark.

**Current meaning** reads every commit under the rules and shapes in force now. **Recorded
meaning** would read each commit under those in force when it was made. The server does not
report them, so entailments and shape violations are unsupported in that mode.

### Commit diffs on the graph

**Show on graph** opens the diff between two commits as a dedicated graph in Explore (from
History commits, commit graph details, write receipts, or the slider's compare caption).
Added triples are solid with a `+` badge, removed triples are dashed ghosts with a `−`
badge, and **context** adds up to 20 unchanged edges around each changed resource.

Shortcuts: `A` toggles additions, `R` toggles removals, `X` toggles context, `L` lists
rows, arrow keys step both commits together while keeping the window size, and `Escape`
exits. The URL records the state in `diff`, `diffFrom`, `diffBranch` and `group`.

A diff with more than 500 changes draws its first 500 and offers **Group by class** (`G`).
The grouped view draws a node for each class with its change, such as `Person +600`, and
an edge for each predicate between classes, such as `worksFor +600`. Classes are read in
the state where each change was seen, so a reader who cannot read a resource's type sees
it under no class.

**Play** on the diff graph runs a commit-by-commit time-lapse where additions fade in and
removals appear as ghosts until the next step (unless **Keep ghosts** is on). Ranges over
500 commits step by timeline buckets, and oversized steps switch the remaining playback to
class grouping. Playback speeds are 1, 2, 5 and 10 steps per second (at 5 and 10, new
nodes attach beside a neighbor without running layout).

Both the graph slider and the overview slider include a **Play mode** menu: **Re-read**
reloads the view at each commit, while **Time-lapse** applies each commit's diff directly
to the drawn resources.

The Explore overview has its own slider, opened with **Overview history** or `Shift+H`.
Moving it reads the class level at that commit. Compare mode labels each class and
predicate edge with its change from the grouped diff, and the time-lapse updates the counts
in place with the layout held still. The slider reads classes only, so the overview does
not offer it while **Group by** draws the GraphRAG communities, and switching to the
communities closes it.

At 390 px the diff graph's options fold into a sheet, the play controls stay in a bar at
the bottom, and the change list opens as a second tab beside the graph.

## MCP server (LLM agents)

Use stdio when the host can open the files itself. If a server already owns
the database, [connect over HTTP](#over-http). Start with the
[explore profile](#selecting-mcp-tools) for read-only discovery. Use
[agent memory grants](#agent-memory-grants) to scope writes independently of
the tool list.

### Opening a dataset over stdio

With the [one-book file](#load-and-query-rdf), configure the MCP host to run
`sparkles ai mcp --input books.ttl --name books --profile explore` from the
directory containing the file. Call `list_datasets` and check that `books`
appears. The file loads into memory and needs no model configuration.

For persistent directories or multiple inputs, choose one of these commands.

```sh
sparkles ai mcp --store /data/books                 # a database directory (name: books)
sparkles ai mcp --store books=/data/books --store films=/data/films
sparkles ai mcp --store /data/books --model-config models.json --model-secret openai=env:OPENAI_API_KEY
sparkles ai mcp --input a.ttl b.nt --name demo    # files, in one in-memory dataset
```

To enable the `ask` tool in a standalone stdio session, open a persistent database with
`--store` whose `assistant.json` sets `"enabled": true`, and pass `--model-config` (with
any `--model-secret` sources its providers name). An in-memory `--input` dataset starts
with its assistant disabled, and `--url` refuses `--model-config` and `--model-secret`
because a bridged server uses its own model configuration. Without `--allow-update`, the
session runs read-only and keeps Ask usage and retry state in memory without writing
`asks.json`.

Configure the host in `claude_desktop_config.json`, or in a project's `.mcp.json` for
Claude Code. For Claude Code, `claude mcp add sparkles -- sparkles ai mcp --store /data/books`
does the same:

```json
{
  "mcpServers": {
    "sparkles": { "command": "sparkles", "args": ["ai", "mcp", "--store", "/data/books"] }
  }
}
```

### Finding an MCP operation

Tool availability depends on the selected profile, write settings and caller grants.
Start with `list_datasets` to find a readable dataset. For a consistent sequence
of queries, [reuse the reported commit](#attach-schema-and-query-resources).

#### Inspect and search the graph

* `list_datasets`, `describe_schema`, `sparql_query`, `explain_query`,
  `describe_resource` and `list_commits`. `describe_schema` with
  `section: "constraints"` lists the SHACL constraints per class, and with
  `subjectClasses: true` it names the classes that use each predicate. With
  `section: "profiles"` it lists the predicates the instances of each class use.
  `describe_resource` with `mode` (`cbd`, `scbd` or `outgoing`) adds the resource's
  DESCRIBE in that mode.
* `find_paths` finds the shortest path, all shortest paths, the k shortest or all paths
  up to a length between two nodes, or from one node, as
  [`SERVICE path:search`](#finding-paths) does, and returns each path's edges.
  `excludePredicates` skips predicates and `maxDegree` skips hubs.
* `graph_algorithm` runs PageRank, communities, similarity, components or embeddings on
  a projection of the graph, as [`SERVICE algo:…`](#graph-algorithms) does, and returns
  the best rows with the statistics of the run. It never writes.
* `list_changes` lists the recorded changes of a range of commits, each quad added or
  removed with its commit, time, author and message, filtered by subject, predicate,
  object and graph. It answers when a fact changed and who changed it.
* `graphql_query` runs read-only GraphQL on a dataset with a GraphQL schema installed.
  Called without a query, it returns the API schema to write queries against. It is
  listed only while such a dataset exists. A dataset whose schema sets `persistedOnly`
  runs only the tools of its stored GraphQL queries for a caller without `admin`.
* `draft_shapes` drafts SHACL shapes or a ShEx schema from the data, with the number of
  instances each constraint would exclude.
* `diff_schema` lists the classes and predicates that changed between two commits or
  named snapshots, with each count or declaration before and after.
* Each stored query of a dataset is a tool of its own, `<dataset>__<query>`, whose
  arguments are the query's parameters ([below](#stored-queries)). `--no-stored-queries`
  (or `serve --mcp-no-stored-queries`) leaves them out.
* `search_text` runs BM25 search over a full-text index. `--text` indexes `--input` files.
* `similar_entities` runs exact search over stored `spk:vector` embeddings. It never
  computes embeddings.
* `search_semantic` embeds a question with the provider of the dataset's vector index,
  which can be a local model or a remote endpoint, and fuses the nearest entities with
  the full-text ranking as `spk:hybridSearch` does. Without a full-text index it ranks
  by the vector alone, and without an index that embeds query text it refuses with
  `no-embedder`.
* `check_query` checks a SPARQL query against what the caller can see without running
  it. It reports syntax errors with their line and column, unknown predicates and
  classes with the nearest known ones, and warnings such as a simple literal matched
  against labels that all carry a language tag.
* `similar_queries` ranks the stored queries the caller may run by their similarity to
  a question, using their descriptions, parameters and example `questions`, so an agent
  can reuse a reviewed query instead of writing one.
* `link_entities` maps names from a question to the entities they may denote, by exact
  label, full-text and vector search, with a verdict of `exact`, `ambiguous`,
  `candidates` or `none` and a few triples to tell candidates apart. Each candidate also
  says how many facts the caller's view records about it and whether they are reviewed.
* `entity_timeline` lists what was recorded about an entity, and keeps the time of each
  record apart from the time its source says it held.
#### Retrieve evidence and ask questions

* `recall` collects the facts around the entities that best match a question, or around
  given seeds, and returns them as compact text with a citation for each fact. A
  citation names the fact's graph and, when a reifier records it, the source, time,
  author, confidence and quote. Superseded facts are listed on request, and facts that
  two graphs disagree on are marked.
* `ask` answers a plain-language question using the server's checked, self-repairing
  question-to-SPARQL pipeline over the caller's view. It is listed only while model
  providers are configured and a visible dataset has an enabled assistant with an allowed
  draft pair, and carries `openWorldHint: true` because prompts go to configured model
  providers.
#### Validate and edit data

* `validate_shacl` and `validate_shex` check a shapes graph, or a ShEx schema with a
  shape map, against a snapshot. They return counts and the first 20 results with node,
  shape and reason. They do not follow imports. `validate_shacl` takes the shapes in
  Turtle, or in SHACLC with `shapesFormat: "shaclc"`.
* `format` formats a SPARQL query or update, Turtle, TriG, N-Triples, N-Quads or JSON-LD
  the way `sparkles tools fmt` does, and returns the text with any warnings. It reads no
  dataset.
* `sparql_update` runs SPARQL Update, or applies an RDF Patch given as `patch`. It is
  offered only with `--allow-update` (or `serve --mcp-allow-update`), never on a
  read-only server. Writes pass the dataset's write-time validation, the call's
  `message` becomes the commit message, and `LOAD` is refused. `ifHead` makes the write
  conditional. It happens only while that commit is still the head, so an agent that
  read commit 42 does not overwrite a change it has not seen. Hosts that confirm
  destructive tools ask before each call.
* `assert_facts` is how an agent remembers. It writes facts into one named graph per
  source or session, each with a reifier that records the source, the time, the caller
  and, when given, a confidence and a supporting quote. New entities get minted IRIs.
  The call refuses unknown predicates and classes, IRIs that occur nowhere and likely
  duplicates of existing entities, and reports every problem at once. `mode: "replace"`
  supersedes an old value and keeps the record of it, and `retract` removes a fact the
  same way. An `idempotencyKey` makes a retried call write nothing. It is offered with
  `sparql_update`.
* `list_branches`, `create_branch`, `merge_branch` and `delete_branch` let an agent try
  writes on a scratch branch and keep `main` unchanged. Every tool that reads or writes
  a dataset takes `branch`. `merge_branch` previews by default and refuses merges with
  conflicts. The write tools among them are offered with `sparql_update`.

### Attach schema and query resources

Hosts can attach the schema summary
(`sparkles://{ds}/schema`) and the prefixes (`sparkles://{ds}/prefixes`) of each
dataset, and the definition of each stored query (`sparkles://{ds}/queries/{name}`).
The prompts `explore_dataset` and `answer_question` start a session with the tool
workflow and the dataset's prefixes. `answer_question` points the agent to `recall`,
`similar_queries` and `check_query` before it writes a query of its own.
`run_stored_query` runs a stored query with its parameters explained, and
`explain_term` explains a class, predicate or resource. `agent_memory` sets out the
loop of an agent that answers from the dataset and remembers what it learns with
`link_entities` and `assert_facts`. Hosts
that offer completion suggest dataset names, stored queries and their parameters, named
graphs and prefixes for these arguments, from what the caller may see.

[API.md](API.md#mcp-server) defines the tool schemas. Query rows return as compact,
prefixed tables capped at 100 rows or 64 KiB by default, with escaped values and explicit
truncation totals plus continuation instructions.

Every result reports its commit so multi-call explorations can pin one snapshot via
`atCommit`. The server retains the last 4 read commits per dataset for 10 minutes, and
older states remain readable while [history](API.md#point-in-time-reads-and-snapshots)
keeps them. Pass `at` by commit, timestamp (`"at": "time:2026-09-01T00:00:00Z"`), or
snapshot (`"at": "snapshot:release-3"`), and call `list_commits` to list readable states.

A call of a host that supports the tasks extension becomes a task when it runs longer
than 2 seconds (`--task-after-ms`). The host polls for its result and can cancel it.
Hosts that subscribe to changes hear when tools appear or go away, for example when a
stored query is saved, and when a subscribed resource changes.

### Selecting MCP tools

Limit the tools a host loads for a session. `--profile NAME` offers only the tools of a profile, and
`--tools a,b` offers only the tools it names. Both flags repeat, and together they offer
the tools of both. `serve` takes them as `--mcp-profile` and `--mcp-tools`, and
`sparkles ai mcp` accepts those spellings too. An unknown profile or tool stops the command
with the list of valid names.

| Profile | Tools |
|---|---|
| `all` | Every tool. This is the default. |
| `explore` | Discovery, schema, querying, search, paths, algorithms, history and query diagnostics, with no write tool. |
| `memory` | Agent memory, which is `recall`, `link_entities`, `entity_timeline`, `assert_facts`, `ingest_episode`, the search tools, document sources and the claim proposal tools. |
| `admin` | Updates, branches, validation, formatting, ontology axioms, reviews, history, [catalog tools](API.md#tool-profiles), views, jobs, query reasoning and merge gates. |

`watch_query` returns a session resource URI. Each read consumes the pending
snapshot, reset or changes. A reset replaces the previous answer. The session
owns the subscription, so stateless HTTP clients must use a live HTTP endpoint
instead. `list_views` and `read_view` check the caller's access. The write tools
`put_view`, `rebuild_view` and `delete_view` require administrator access.

`list_jobs` and `get_job` return redacted run records. `submit_job` takes a
definition, payload and idempotency key. `cancel_job` takes the returned run UUID.
`list_deliveries` and `list_recurring_jobs` inspect delivery and schedule state.
`get_query_reasoning` reads the query policy and `set_query_reasoning` accepts
a setting or null. `get_gate`, `set_gate` and `gate_runs` take a branch name.
An administrator overriding a merge supplies `gateOverride.reason`,
`gateOverride.checks` and both branch IDs and heads in `expect`.

A profile only narrows the tools. Write tools still need `--allow-update`, a read-only
server offers none, `--disable-tool` removes a tool from any profile, and every caller
still sees only the tools its grants allow. Stored queries stay tools of their own unless
`--no-stored-queries` is given. The `initialize` and `server/discover` results report the
active set as the experimental capability `io.sparkles/toolSet`, whose `profiles` names
the profiles and whose `tools` lists the tools the server offers.

Every call runs under the query timeout, a memory budget (`--query-memory-mb`, default
2048), the intermediate-row cap and, with `--max-rows-produced`, a cap on the rows all of
a query's operators produce. The timeout is 30 s by default, and `--timeout` is
the maximum. At most `--max-concurrent` calls (4) run at a time. SERVICE is off unless
`--allow-service` is given, because a prompt-injected model could otherwise send data to
any URL. When allowed, SERVICE follows the
[outbound policy](#outbound-requests-service-and-load). `--disable-tool NAME` removes a
tool. A database held by a running `sparkles serve` is refused, because the server holds
its lock. Use the server's HTTP endpoint for such a database. Logs go to stderr, and
stdout carries JSON-RPC only.

### Over HTTP

`sparkles serve --mcp` serves the same tools at `/mcp` with the Streamable HTTP
transport, next to the SPARQL endpoints:

```sh
sparkles serve --data-dir ./data --mcp                       # read-only tools
sparkles serve --data-dir ./data --mcp --mcp-allow-update    # plus the write tools
sparkles serve --data-dir ./data --mcp --mcp-dataset 'wiki*' # only these datasets
```

Each call runs as the HTTP request's caller. With `--auth-config`, an agent sees only
the datasets its credentials may read, and the write tools appear only when they may
write to one of them. Give the agent its own API token, scoped to what it needs:

```sh
sparkles auth token create --name agent --dataset wiki=write --dataset 'docs-*=read'
```

Then point the host at the endpoint with the token as a bearer header. In a project's
`.mcp.json` for Claude Code, `${SPARKLES_TOKEN}` is read from the environment:

```json
{
  "mcpServers": {
    "sparkles": {
      "type": "http",
      "url": "https://sparql.example.org/mcp",
      "headers": { "Authorization": "Bearer ${SPARKLES_TOKEN}" }
    }
  }
}
```

The command line does the same with
`claude mcp add --transport http sparkles 'https://sparql.example.org/mcp' --header
"Authorization: Bearer $SPARKLES_TOKEN"`. Other hosts take the same URL and header. A
server without auth needs no header, and it listens on loopback only.

A host that only launches stdio servers can reach the endpoint through
`sparkles ai mcp --url`, which forwards each message to the server. It signs in with the
token that `sparkles auth login` saved for that server, or with `--token` or
`SPARKLES_TOKEN`:

```sh
sparkles auth login --server https://sparql.example.org
claude mcp add sparkles -- sparkles ai mcp --url https://sparql.example.org
```

This is also the way to give a stdio host a database that a running server holds, since
`sparkles ai mcp --store` cannot open it while the server has its lock.

An agent that keeps memory in a dataset needs `write` only on its own graphs. A grant
limited to graphs such as `https://example.org/memory/*` lets it write facts there with
`assert_facts`, while everything else stays read-only to it. Such an agent may still
create scratch branches with `create_branch`, write its graphs on them, and merge or
delete the scratch branches it created, but never a change to a graph it may not write.
Leave the `merge` endpoint out of its grant to keep it from merging at all.
`--mcp-scratch-branch-ttl 24h` deletes scratch branches that have been idle for a day:

```toml
[[tokens]]
name = "agent-7"
hash = "sha256:…"                 # sparkles auth token create --offline --name agent-7
datasets = { org = "read" }
[[tokens.grants]]
dataset = "org"
level = "write"
graphs = ["https://example.org/memory/agents/agent-7/*"]
```

A dataset can set its own idle time for scratch branches, which overrides the flag for
that dataset. Set `memory.scratchBranches.ttl` to a duration from `1m` to `3650d`, or to
`off` to keep the dataset's scratch branches although the flag sets a duration:

```sh
sparkles config set --dataset org memory.scratchBranches.ttl=7d
```

The dataset's `memory.json` then has format 2, which an older release refuses with a
message that names the newer release. `sparkles ai mcp --store` applies the setting as well.
With `--allow-update` it deletes the idle scratch branches of each dataset that has the
setting when it opens the databases and every ten minutes while the session lasts, and
`--no-scratch-expiry` turns that off for a session. A session has no default duration,
so a dataset without the setting never expires its branches there.

An agent that wants a scratch branch to last passes `keep: true` to `create_branch`, and
the branch then never expires. A dataset can also cap the scratch branches each
principal has and warn before a branch expires:

```sh
sparkles config set --dataset org memory.scratchBranches.maxPerPrincipal=20
sparkles config set --dataset org memory.scratchBranches.notifyBefore=1d
```

With the cap, `create_branch` fails with `scratch-branch-limit` once the caller has 20
scratch branches in the dataset, kept ones included. A merge leaves the branch and its
mark in place, so the caller frees a place by deleting a branch, after merging it when
its writes should stay, or an administrator frees one by clearing a mark.
With the warning window, `list_branches`, the caller's `sparkles://org/branches`
resource and the memory brief name the branches that expire within a day. On a server
that expires branches, the `memory.review.pending` notification names those with
unmerged commits, so a person can merge one or keep it. An administrator keeps a branch
by clearing its scratch mark, which turns it into an ordinary branch:

```sh
curl -X PATCH -H 'content-type: application/json' -d '{"scratch": false}' \
  http://localhost:3030/api/v1/datasets/org/branches/scratch-notes
```

The two settings make the dataset's `memory.json` format 3, and a kept branch makes its
`branches.json` format 3. Older releases refuse both files by their versions rather than
misread them.

MCP calls follow the server's rules. The rate limits of the `query` and `update` classes
apply per dataset, as for `/{ds}/sparql` and `/{ds}/update`, and the memory budget is the
smaller of `--mcp-query-memory-mb` and `--query-memory-mb`. A call may ask for up to the
server's `--timeout`. Requests from web pages pass the same Origin and Host checks as the
rest of the API. Hosts that still use the older `initialize` handshake get a session,
which belongs to the caller that opened it. [API.md](API.md#http-endpoint-mcp) lists the
flags and the transport details.

### Connecting with OAuth

With an OIDC provider in the auth configuration, `/mcp` is an OAuth protected
resource, and an MCP host signs the user in by itself. The host calls the endpoint,
gets a `401` that points to the server's protected-resource metadata, finds the provider
there, opens the provider's login page in a browser and then sends the provider's access
token with each request. Nobody copies a token by hand.

The server side needs `server.public_url`, an `[oidc]` section and `--mcp`. The resource
identifier is `server.public_url` followed by `/mcp`. `--mcp-require-auth` makes every
anonymous request to `/mcp` answer `401`, which a host needs to start the sign-in when
anonymous callers may read some dataset:

```toml
[server]
public_url = "https://sparql.example.org"

[oidc]
issuer = "https://idp.example.org/realms/main"
client_id = "sparkles"                     # the web UI's client
client_secret_file = "/etc/sparkles/oidc-secret"

[roles.wiki-editors]
datasets = { wiki = "write" }

[external]
allowed_groups = ["sparkles"]
[external.group_roles]
"kg-editors" = ["wiki-editors"]
```

```sh
sparkles serve --data-dir ./data --auth-config auth.toml --mcp --mcp-allow-update --mcp-require-auth
```

The provider must issue access tokens whose `aud` is the resource identifier, with the
user's email (or the claim `api_name_claim` names) and groups, and with the Sparkles
scopes. In Keycloak, for the realm `main`:

1. Create the client scopes `sparkles:read` and `sparkles:update` as optional scopes,
   and `sparkles:admin` if agents should administer datasets.
2. Give each of them an Audience mapper whose included custom audience is
   `https://sparql.example.org/mcp`, added to the access token, and a Group Membership
   mapper with the token claim name `groups`, without full group paths.
3. Let MCP hosts register. Either allow anonymous dynamic client registration under the
   realm's client registration policies, or create a public client with standard flow
   and PKCE for each host, with the host's loopback redirect URIs, and give the host its
   client ID.

Other providers work the same way. The provider's issuer goes into `oidc.issuer`, and
its tokens must name the resource identifier as their audience exactly as the metadata
spells it.

The host needs only the URL. In a project's `.mcp.json` for Claude Code:

```json
{
  "mcpServers": {
    "sparkles": {
      "type": "http",
      "url": "https://sparql.example.org/mcp"
    }
  }
}
```

The host asks for `sparkles:read` first, because the `401` names it. A call of a write
tool then gets a `403` that names `sparkles:update`, and the host asks the user again
for the larger scope. A scope only narrows what the user's groups allow. A user who may
only read `wiki` cannot write it with `sparkles:update`, and `sparkles:read:wiki` keeps a
token to `wiki` even when the user may read more. A token issued for the resource works
only at `/mcp`, so a host cannot replay it against the SPARQL endpoints.
[API.md](API.md#oauth-for-the-mcp-endpoint) has the metadata, the challenges and the
scope rules.

### Handing a query to the web UI

An agent that wrote a query for a person's question can open it in the web UI, where
the person reads the question, the agent's explanation and the terms the query uses
before running it. The `share_query` tool checks the query and returns a link to a new
tab of the query page. The query, the question and the explanation travel in the link's
fragment, so they never reach a server log, and the page does not run the query until
the person presses **Run**. Over `/mcp` the link points at the server itself. A stdio
server needs the UI's address:

```sh
sparkles ai mcp --store ./data/org --ui-url https://sparql.example.org
```

The `ask_graph` prompt gives a host the steps to follow for a question, from grounding
through `check_query`, the run and `why_empty` to `share_query`. When a query returns
nothing, `why_empty` names the first pattern, join or filter without solutions.

### Agent memory grants

`sparkles auth config grant --template agent` prints the grants that let an agent keep its own
memory without changing curated data on `main`. The agent reads the dataset, writes its
own graphs on `main` and on its proposal branches, writes the curated graphs only on its
proposal branches, and never merges:

```sh
sparkles auth config grant --template agent --agent agent-7 --dataset org \
  --session-graphs https://example.org/memory/agents/agent-7/ \
  --curated https://example.org/hr --curated https://example.org/memory/consolidated
```

Paste the output into the auth configuration and give the agent's token or user
`roles = ["agent-7"]`. The proposal branches are named `proposals.agent-7.*`, because
branch names cannot hold a slash. `PUT /api/v1/datasets/{ds}/settings/memory` then names the agent graphs, so
that `recall` marks the facts found only there as unreviewed
([API.md](API.md#memory-settings)).

Add `--import --import-base IRI` to let the agent import harness memory as well. The
template then also grants writes on `<base><agent>/*` on `main`, where `sparkles ai memory
import` writes for that principal.

## Agent memory

[Transcripts](#session-transcripts) · [Review](#reviewing-imported-memory-in-the-terminal) · [Export](#exporting-memory) · [Local use](#local-use-and-output) · [Ingestion](#ingesting-documents-and-reviewing-memory) · [Server ingestion](#ingesting-documents-in-the-server) · [Maintenance](#maintaining-agent-memory)

`sparkles ai memory` imports the memory and instruction files of coding agents into a
dataset, keeps them current, and prints a brief of what the graph knows when a session
starts. It reads Claude Code's memory files, its `MEMORY.md` index and its `CLAUDE.md`
files and rules, Codex's `AGENTS.md` files and generated memories, `GEMINI.md`, Cursor
rules and GitHub Copilot's instructions. The [memory importer](specs/C18-natural-language-questions-and-ingest/SPEC.md#810-importing-memory-from-coding-agent-harnesses)
stores each file in a separate named graph. Each fact has a reifier that quotes
the source line. Imported facts are unreviewed until a person promotes them.

The commands talk to a server with the token of `sparkles auth login` or
`SPARKLES_TOKEN`. An administrator prepares the dataset once:

```sh
sparkles ai memory init --server https://sparql.example.org --dataset org \
  --import-base https://example.org/memory/import/
```

`init` writes the vocabulary graph `urn:x-sparkles:vocab:mem`, sets `imports.base` and
the matching `agentGraphs` entry in the memory settings, and adds the memory shapes to
the write-time guard in `warn` mode. It also turns on server-side ingestion, as
[Ingesting documents in the server](#ingesting-documents-in-the-server) describes, unless
`--no-ingest` is given. Each person then grants themselves, or is granted,
the template of [Agent memory grants](#agent-memory-grants) with `--import`, and keeps
the server and dataset in `~/.config/sparkles/memory.toml`:

```toml
server = "https://sparql.example.org"
dataset = "org"
skip-projects = ["github.com/acme/secret"]

[[redact]]
name = "internal-token"
regex = "itk_[A-Za-z0-9]{32}"
```

An absent file leaves the command-line, environment and saved login defaults in
effect. An unreadable file stops the command with `settings-unreadable`. Invalid
UTF-8, TOML or settings fields give `settings-invalid`. The `connection` object in
`sparkles ai memory setup codex --format json` reports the settings path and status, target,
dataset and MCP arguments without connecting. A local database uses `mcp --store`.
A server uses `mcp --url` with the server's tools and limits.

The local stdio server holds the database lock for its lifetime. A Codex setup
preview with `--store` shows the standalone MCP entry and omits the competing hooks.
A combined `--write` requires a server. Run `sparkles serve --mcp` with the database
and point setup at it with `--server`. For a session start hook alone, use `--brief`
without a local MCP server holding the database. Before writing local hooks, setup
checks the harness's user and project MCP entries for a `sparkles ai mcp --store` command
that opens the same database, regardless of the server name.

From a project's directory:

```sh
sparkles ai memory import                    # every adapter whose files exist
sparkles ai memory import claude-code --user-scope
sparkles ai memory sync --dry-run            # what changed since the last import
sparkles ai memory status                    # files against sources, unresolved links
sparkles ai memory sources --needs-extraction
sparkles ai memory brief --include-unreviewed
sparkles ai memory recall --seed urn:uuid:…
sparkles ai memory timeline --file timeline.json   # entity_timeline arguments
sparkles ai memory episode --file episode.json     # ingest_episode arguments
sparkles query --file q.rq --format csv
sparkles ai memory inbox --kind import       # unreviewed facts with an id each
sparkles ai memory review                    # promote, reject or skip one at a time
sparkles ai memory export --sources --to codex --output ~/backup/shop
sparkles ai memory forget --harness codex --yes
```

The graph of a file is `<base><principal>/<harness>/<project>/memory/<name>`, `…/index`
for `MEMORY.md`, or `…/instructions/<path>`. The project is the git remote, such as
`github.com.acme.shop`. The import registers each file's text as the source of its graph,
and every fact it writes cites the line it came from.

Running `import` or `sync` again writes only what changed:

- **Edited:** registers the new text and replaces single values such as the description. Facts move to the updated quote location, and facts whose quote disappeared are retracted.
- **Moved:** updates only the stored path.
- **Renamed with unchanged body:** replaces the old graph via `dcterms:replaces` and carries extracted facts along.
- **Deleted:** retracts the facts while keeping the source text and deletion timestamp.

The import replaces matches of secret patterns with `[redacted:NAME]` in source text,
titles and file paths before it sends them. Built-in patterns and the dataset's
`memory.redaction.patterns` always apply, including legacy `imports.secretPatterns`. Local
patterns come from `--redact-patterns FILE` or `memory.toml`. The dataset can also enable
entropy and personal data detectors and allow specific matches. See
[memory redaction](API.md#memory-redaction) for the settings.

By default the CLI also matches exact values of local environment variables whose names
contain `KEY`, `SECRET`, `TOKEN` or `PASSWORD`. Set `redaction.knownValues` to false in
the dataset settings to turn this off. To add local values, pass
`--redact-known-values FILE` or set `known-values = ["path/to/values.txt"]` in
`memory.toml`. Each file holds one value per line. Blank lines, comments beginning with
`#` and values shorter than eight characters are skipped.

Status and export use the caller's own imports, and directory selectors match the original
or the redacted project key. Status matches each source to its stored file path. It
reports `ambiguous` when several files could own the source, when the stored path cannot
establish ownership, or when the scanner cannot read a file. If two sources export to the
same path, select one with its explicit project key. When a file exceeds the redaction
budget, sync keeps the sources it cannot account for until a later complete sync.

### Sync read and removal scope

A sync always connects to the server, to read the memory settings and resolve the
dataset's context. A local cache under `$XDG_STATE_HOME/sparkles/memory` tells it when
nothing has changed since the last sync, and it then skips listing and reconciling the
sources.

On Unix, a file whose device, inode, length and timestamps match the cache is not read
again. An edit that keeps the length and restores the modification time is still noticed,
because it moves the status-change time. A file changed within three seconds of its last
read, and every file on other platforms, is read again at the next sync.

These cases make a sync reconcile with the server even if no file changed:

- The redaction patterns or known values changed, since redaction can change a memory's
  key.
- A cached file is missing from the scan, for example because a symbolic link replaced it.
- The policy has known values. The cache then stores no fingerprint of the policy, because
  a digest would let anyone holding the cache file test guesses of those values. Every
  sync reads every file.

A sync deletes the sources under a directory or file only after a scan that can read it. A
Codex sync lists the `AGENTS.md` files from the repository root down to the working
directory and reconciles only those, so a sync from the root keeps what a sync from a
subdirectory imported.

When a new redaction pattern changes a file's key within the same project, the sync
publishes the new key with the old key's extracted facts and then retracts the old key. A
failed publish leaves the old facts live. When a pattern changes the project's identity,
the old source stays under the old project, and `sparkles ai memory forget` removes it.

A direct registration under the import base, or in any graph when
`redaction.everywhere` is true, fails with `secret-detected` when the server detects a
match. Redaction coverage depends on the configured detectors.

The prose of a memory becomes facts when an agent extracts them. `sparkles ai memory
sources --needs-extraction` lists the files whose current text no extraction has cited
yet, and the extraction skill that `setup` installs works through that list with the
MCP tools. Facts an agent extracts are usable at once and unreviewed, like the import's
own.

When the server configures an `extract` role model (see
[Ingesting documents in the server](#ingesting-documents-in-the-server)), setting
`imports.extract: "server"` or passing `sync --extract server` makes one
needs-extraction request capped at 200 sources and triggers server extraction only for
matching new, edited or renamed memory or instruction graphs, excluding transcripts and
`/sessions/` graphs. Task IDs are reported under `extractions`.
Extracted facts land unreviewed in the file's graph on `main`; non-main branches reject
server extraction before writing.

Pass `--extract none` or `--extract agent` to override the dataset setting. Each branch
maintains its own sync cache and lock. Local `--store` runs wait for extraction to finish,
while remote runs report task IDs trackable via
`GET /api/v1/datasets/{ds}/ai/ingestions/{task}`.

`sparkles ai memory setup claude-code` prints hooks, the extraction skill and (for Codex)
the MCP entry for
[harness integration](specs/C18-natural-language-questions-and-ingest/SPEC.md#104-harness-integration).
`--write` merges them into `~/.claude/settings.json` (`.claude/settings.json` with
`--scope project`) or `~/.codex/hooks.json`, replacing earlier generated Sparkles entries
on repeat runs. `--brief` keeps only the session-start hook.

Full Codex setup also writes the MCP entry to `~/.codex/config.toml` (or project-local
`.codex/hooks.json` and `.codex/config.toml` with `--scope project`, which Codex loads
only for trusted projects per
[project settings](https://developers.openai.com/codex/config-basic#configuration-precedence)).
Setup checks both user and project files and stops before editing if it detects a
conflicting custom entry or cross-scope destination.

The hooks sync memory files on write, sync the project at session end, and print the
brief at session start. Because `--if-reachable` exits 0 when the server is unreachable,
hooks never fail a session. The session-start hook runs within a two-second total budget;
run `sparkles ai memory brief --hook codex --diagnose` (or `claude-code`) to print skip
reasons to stderr while keeping brief text on stdout.

Harnesses without hooks can read a scheduled file generated with
`sparkles ai memory brief --write AGENTS.sparkles.md`. The file begins with a generated
marker so imports skip it and `--write` never overwrites an unmarked file.

### Session transcripts

Transcripts hold the most and the riskiest content, so they are imported only when
both sides opt in. A dataset admin sets `imports.transcripts: true` in the memory
settings, and the person names the project in `memory.toml` or passes `--transcripts`
on one run:

```toml
transcripts = ["github.com/acme/shop"]
```

Each session becomes the source of the graph `…/sessions/<id>`, rendered as Markdown
with one `## user` or `## assistant` heading per turn, so recall and full-text search
can cite a turn. The graph describes the session with its id, branch, model, harness
version and times, and links each memory file the session wrote to it with
`prov:wasGeneratedBy`.

By default only the text of the user's and the assistant's messages is kept.
`--transcript-content tools` adds tool calls and the first 2,000 characters of each tool
result, and `--subagents` adds subagent transcripts. Thinking, reasoning and attachments
are never kept, and every transcript passes the redaction step. A session longer than 2
MiB is split at turn boundaries into at most 8 parts.

A sync imports at most 32 MiB of transcript text (`--max-transcript-bytes`), skips
sessions older than `--since` (30 days by default), and skips a session whose last line
is less than 10 minutes old unless the session's end hook named it. `status` warns about
Claude Code transcripts that its `cleanupPeriodDays` will delete soon.
`setup --transcripts` adds `--transcripts` to the session end hook.

Besides Claude Code and Codex, transcript import discovers Gemini CLI
(`~/.gemini/tmp/<project hash>/chats`, override `GEMINI_CLI_HOME`), Cursor
(`~/.cursor/projects/<project>/agent-transcripts`), GitHub Copilot CLI
(`~/.copilot/session-state/<session>/events.jsonl`, override `COPILOT_HOME`) and Aider
(`.aider.chat.history.md`, override `AIDER_CHAT_HISTORY_FILE`). Adapter names
`gemini-cli`, `cursor`, `copilot` and `aider` select individual harnesses; running without
a name reads all of them, while their instruction files use the generic adapter.

Because Gemini CLI, Cursor and Copilot do not document their log formats, newer releases
may omit turns. Aider's markdown log lacks explicit speaker tags, so level-4 headings mark
user turns, `> ` lines are dropped as notices, and session IDs hash the file path below
the repository. Cursor's text format splits turns on lines starting with `A:` or `user:`.
`--transcript FILE` imports a single file from anywhere; unrecognized files fall back to
the generic adapter (JSONL/JSON speaker-text messages, `## User` / `## Assistant`
Markdown, or `User:` / `Assistant:` text).

### Reviewing imported memory in the terminal

Review inbox commands manage candidate facts from the terminal:

- **`sparkles ai memory inbox`:** lists candidate facts with signals and short IDs,
  filterable by `--agent`, `--kind`, `--harness` and `--project`.
- **`promote ID…`:** copies selected facts into the consolidated graph (or `--into GRAPH`)
  on a new review branch, previews the merge, and merges when `--merge` is set. Use
  `--all-that-pass` for passing facts and `--require-corroboration` to require a second
  source. Agents without `review.*` permission promote onto
  `proposals.{agent}.review-{date}-{n}` for human merge.
- **`reject ID… --message TEXT`:** retracts facts in one attributed commit.
- **`review`:** steps through the inbox interactively to promote, reject, skip or open in
  the web UI, then commits one batch promotion and one batch rejection.

### Exporting memory

`sparkles ai memory export --sources --to HARNESS --output DIR` writes the files the import
stored, as a copy, for a backup or a move to another machine or harness. It writes
only under `--output` and refuses to overwrite a file without `--force`. Transcripts are
not exported.

- **Original harness:** writes each file at its stored path byte for byte. Files with redacted secrets keep their redaction markers and report as `redacted`.
- **Claude Code memory to Codex:** writes one `AGENTS.md` with project instructions first, followed by one section per memory in index order with its description and kind on the first line.
- **Claude Code memory to `generic`:** writes one Markdown file per memory with `name`, `description` and `type` in frontmatter.
- **Instruction files to another harness:** writes under the target harness name (such as `CLAUDE.md` to `AGENTS.md`). Rule `paths` frontmatter is omitted with a warning when unsupported.

A converted file starts with `<!-- sparkles:copy-of <iri> exported DATE -->` for each
source it holds. When the copy is imported again, under another harness or on another
machine, the import records `mem:copyOf` the original, from that comment or, for a
byte-identical copy, from an equal digest. The brief and the inbox then count the copy
and its original as one source when they weigh corroboration.

### Local use and output

`--store DIR` opens a database that no server holds in the process instead, and acts as
the operating-system user. Every command takes `--format json` and prints one JSON document,
or one line per sync with `sync --watch`. The exit status is 0 when done, 1 on an
error, 2 on a usage error, 3 when some files failed, and 75 when the server cannot be
reached.

### Ingesting documents and reviewing memory

An MCP agent turns a document into passage-cited facts using the `ingest_document`
prompt: it opens a branch (such as `proposals.agent-7.ingest-standup-1`), calls
`register_source`, inspects vocabulary with `ingest_profile`, reads passages with
`read_chunks`, and writes cited facts with `assert_facts` and a verified `span`.

Re-registering a modified document creates a new rendition, and passing `retractStale` on
the final `assert_facts` call retracts facts no longer supported by the updated text. The
`consolidate_memory` prompt consolidates session graphs on a branch the same way. See
[API.md](API.md#ingest-profiles) for the tools and routes.

The Memory page of the web UI has an **Ingest** card where a dataset admin chooses
whether sources keep their text and edits the ingest profiles, which name the classes
and predicates an agent may extract.

The **Inbox** tab of the Memory page is where a person reviews what agents wrote. It
lists the unreviewed facts of the agent graphs by session, each with its span, link,
guard and corroboration signals, and the open review branches. **Accept all that
pass** selects the facts whose span, link and guard checks pass, whatever their
confidence. **Promote selected** writes the selected facts into the consolidated graph
on a new branch `review.{person}.{date}-{n}` and opens its merge page, and the merge
makes them reviewed. **Reject selected** retracts them with a message that names the
reviewer and the optional reason.

Each review branch opens on its own page at `/ui/datasets/{name}/review/{branch}`. The
page shows the source text with the cited passages highlighted, the facts the branch
proposes with their signals, the facts of `main` it retracts, and the entities it
would create with their possible duplicates. **Use existing** makes the branch name an
existing entity instead of a new one, **Edit value** replaces a fact's object, and
**Reject** retracts a fact on the branch. **Merge** opens the merge preview.

### Withdrawing a source

**Preview withdrawal** answers what stops being true if a source is removed. The
**Sources** card of the Memory page offers it for each cited source, the **Graphs** table
of a dataset for each named graph, and the **Sources** tab of a dataset for each graph of a load.
**Preview a claim withdrawal** on the Memory page opens the same dialog for a claim IRI.
A preview writes nothing, but it is a dry run of the write, so the server refuses it to a
caller without `write` permission.

The dialog puts each dependent fact, inference and registered answer in one list.

| List | Meaning |
|---|---|
| **Lost** | The result no longer holds after the withdrawal. |
| **Survives via other support** | Another source, graph or derivation still supports the result. |
| **Unknown / capped** | A limit, a stale closure or a failed read leaves the result unproven. It does not count as surviving. |

A list states how many results it leaves out, or that they were not counted. **Show
proof** opens the derivations of an inference. One preview lists up to 100 facts of a
source or graph and reads the derivations of up to 40 related inferences.

Registered answers stay unknown until **Compare answers on a draft branch** runs. It
creates a draft branch, withdraws the target there and runs up to 20 stored queries of up
to 1,000 rows on both states. An answer stays unknown when its query takes parameters or
changes during the comparison, or when it used outdated inferences. The draft branch
remains until someone deletes it.

**Withdraw** needs an explicit consent. A commit made after the preview clears it, and
so does each new check of who is signed in, so consent never passes to another caller. The
server refuses the write if the branch has moved. What the withdrawal writes depends on
the target.

- A source keeps its records. The facts that only it supports are deleted, and the source
  and their reifiers get `prov:invalidatedAtTime`. A source withdrawn earlier does not
  count as support, and neither do passages of its registered renditions. A `#char=` IRI
  outside the recorded length of a rendition counts as a source of its own.
- A named graph is dropped.
- A claim is only previewed. `POST /api/v1/datasets/{ds}/claims/withdraw` accepts an expected commit but
  not an expected branch identity, so the page cannot tie the write to the preview.

![Dataset Sources tab listing graphs loaded from catalog resources, storage savings, and the commit 7 provenance manifest with reload and withdrawal controls.](images/dataset-sources.png)

![Withdraw a source dialog categorizing dependent facts, inferences, and registered queries into Lost, Survives via other support, and Unknown or capped buckets with draft branch comparison and explicit consent.](images/source-withdrawal.png)

With `conversationFacts: "review"` for an agent in the memory settings, that agent's
writes to `main` land on its branch `proposals.{agent}.inbox` and wait in the inbox.
`recall` on a review branch reports the facts only that branch asserts as `proposed`.

`scripts/eval-ingest` compares an ingestion of the labelled sample in
`testsuite/ingest/sample.json` with its gold facts. The [ingestion metrics](specs/C18-natural-language-questions-and-ingest/SPEC.md#112-ingestion)
include fact precision and recall, linking accuracy, duplicate rate and span failures.
`scripts/eval-ingest --self-test` runs it against a local server with a scripted agent
and needs no model.

### Ingesting documents in the server

The server can ingest a document without an agent when it has a model for the
`extract` role. Start it with a model configuration whose `roles` list `extract`, and
enable ingestion in the dataset's assistant settings with `"ingest": true` and
`"send": "documents"`, so that the document's text may go to the provider. The section
[Asking questions with a model](#asking-questions-with-a-model) describes the model
configuration, and
[Turning on the assistant in the server](#turning-on-the-assistant-in-the-server)
describes the settings file that turns these settings on for every dataset or for
datasets by name:

```json
{
  "defaults": { "assistant": { "enabled": true } },
  "datasets": { "org": { "assistant": { "ingest": true, "send": "documents" } } }
}
```

Without a settings file, `sparkles config set` turns these fields on for one dataset,
and `sparkles ai memory init` turns them on for the dataset it prepares. `memory init`
changes only the fields that still have their built-in default, so a value from the
settings file, a value set earlier and a locked field stay as they are. Its output lists
the fields it changed, the fields it left alone with their source, and the providers of
the `extract` role that will receive document text. `send: "documents"` also lets result
rows go to the `summarize` providers for summaries, and the output says so.

An operator who wants no document text to leave the server locks `assistant.send` in the
settings file, and `memory init` then reports the lock. On NixOS,
[`services.sparkles.settings`](#declarative-dataset-settings) declares the settings
file.

In the web UI, the dataset's **Ingest** panel and the memory page's ingest settings show
the active document recipients. A dataset admin can turn on ingestion after confirming
the proposed changes and recipients. A changed proposal requires another confirmation. A
setting from server config or a prior runtime change can block enablement, in which case
the panel links to that field in **Settings**. Turning ingestion off changes only the
`ingest` field.

The server keeps the fields changed at runtime in `assistant.json` in a persistent
dataset's database directory. With the
default server data directory, a dataset created through the UI or API keeps it at
`/var/lib/sparkles/databases/{dataset}/assistant.json`, and a Nix-declared dataset
with no explicit `path` at `/var/lib/sparkles/declarative/{dataset}/assistant.json`.
A complete `assistant.json` sets every field. The server reads the settings for
each operation. These settings are separate from the provider file of
`--model-config` and the client's
`~/.config/sparkles/memory.toml`. A deployment that reinstalls the file replaces later
runtime settings changes, which the settings file of `--settings` avoids.

The localhost example below assumes a server without authentication. On an
authenticated server, changing settings needs `admin` on the dataset, and the CLI uses
the token of `sparkles auth login` or `SPARKLES_TOKEN`. The command sends
`PATCH /api/v1/datasets/{dataset}/settings/assistant`, which changes only the fields of its body. See
[Settings](API.md#settings) for the routes and access requirements.

```bash
sparkles serve --mount org=/data/org --model-config models.json \
  --model-secret anthropic=env:ANTHROPIC_API_KEY
sparkles config set --dataset org assistant.enabled=true assistant.ingest=true \
  assistant.send=documents
curl -F file=@standup.md http://localhost:3030/api/v1/datasets/org/ai/ingestions
```

The request returns a task. Poll `GET /api/v1/datasets/org/ai/ingestions/{task}?wait=30`
for status, model call counts, estimated cost, and the finished review branch (such as
`ingest.standup-1`) with proposed fact and entity counts; the branch review page displays
each fact beside its passage.

Tasks exceeding `confirmTokens` pause for
`POST /api/v1/datasets/org/ai/ingestions/{task}/confirm`, and `mode=preview` holds facts
until `POST /api/v1/datasets/org/ai/ingestions/{task}/approve`. When ingestion is off,
the panel asks before sending `extract: false`, and the chosen mode still controls
placement: branch mode writes to the review branch, preview waits for approval to write
to main, and automatic mode merges into main when checks pass.

The server applies `memory.redaction.serverIngest` to converted text before it
stores a source or contacts an extraction provider. The default `redact` replaces
matches and reports counts by detector. `refuse` stops on a match and `off` passes
the text through. Exact matching against the server's secret inventory applies to
server-wide administrators and the local operator. Dataset principals use the
configured patterns and other detectors. A stored rendition that needs redaction
must be replaced before it can be used for extraction. Table mapping drafts report
counts for the model's sample. The mapping preview and the subsequent table upload
operate on the original rows.

On the dataset page of the web UI, the **Ingest** section uploads a document with the
same options, shows the task's progress, asks for the confirmation or the approval when
the task waits for one, and links to the review page. A CSV or TSV file gets a CSVW
mapping draft there instead, which the **Upload** section takes with a dry run first.

PDF documents need a build with the `pdf` feature, which is on by default. Each page
of the text starts with a `<!-- Page N -->` marker, and the review page shows the page
of each fact. A scanned page fails the task with `needs-ocr` and the list of pages.
`allowPartial=true` ingests the readable pages and records the others as left out. A
standard server reads scanned pages with the PP-OCR models in the
directory of `--pdf-ocr-models`. It loads PDFium from `--pdfium-lib` and ONNX Runtime
from `--onnxruntime-lib`, or from their usual library paths, and never downloads a model.
`--pdf-workers` (2 by default) limits the conversions that run at once.

On Linux, each PDF and Office conversion runs in a dedicated child process spawned from
`sparkles` (~10 ms startup overhead) under an address-space cap (`--convert-memory`,
default 2,048 MiB, minimum 256 MiB; raise to at least 4,096 MiB for OCR), a CPU-time limit
and (without OCR) a zero file-size limit. The child inherits a cleared environment without
server secrets, caps parsing at four threads and two glibc malloc arenas, and is killed on
task deadline (`conversion-timeout` or `conversion-failed`, quoting stderr tail on crash).
It runs as the server user, so this provides resource bounds rather than a security
sandbox.

At startup the server probes one child process; if the environment blocks resource limits
(for example under a strict seccomp filter), PDF and Office uploads return `500` until
restarted with `--convert-in-process` (also used on macOS and other platforms without
address-space enforcement). In-process conversions run on server threads where deadline
overruns hold worker slots until completion. OCR in a child process has not been measured.

Word, PowerPoint and OpenDocument files (`.docx`, `.pptx`, `.odt`, `.odp`) require the
default `office` feature and convert to Markdown with headings, lists, tables and
footnotes (slides add `<!-- Page N -->` markers, `# Slide N: Title` headings and speaker
notes). Unreadable styles, numbering, notes or relationships, as well as encrypted or
legacy binary files (`.doc`, `.ppt`, `.xls`), are refused.

Excel and OpenDocument spreadsheets (`.xlsx`, `.ods`) generate per-sheet CSVW mapping
drafts for up to 20 visible sheets with distinct default namespaces. Hidden sheets,
slides and Word text are omitted, hidden rows and columns on visible sheets are kept, and
hyperlinks over 2,048 bytes keep only their text. Conversions share `--pdf-workers` and
child processes with PDF, capping output at 128 MiB (`too-large` above that).

When a drafted mapping maps a column to IRIs of an existing dataset class, Sparkles looks
up the top 500 column values by label and writes exact matches into
`urn:x-sparkles:lookup` so previews, uploads and repeat imports reuse existing entity
IRIs. No cell values are sent to a model or embedding provider during linking, and other
CSVW tools ignore the lookup and mint IRIs.

Ambiguous values with multiple matches appear under `links` in the draft with their
candidates while keeping a minted IRI. Add the chosen value-to-IRI pair to the column
lookup and re-run the dry run to resolve an ambiguity.

`sparkles ai ingest` runs the same steps on a database directory while no server holds it,
one file after another, and prints each result:

```bash
sparkles ai ingest --store /data/org org notes/standup.md report.pdf \
  --model-config models.json --pair anthropic/claude-haiku-4-5 --confirm
sparkles ai ingest --store /data/org org people.csv --mode preview
```

`--pair` replaces the dataset's `extract` list and can repeat, in escalation order.
`--mode`, `--branch`, `--profile`, `--graph`, `--title`, `--format` (the input media
type), `--allow-partial`, `--no-extract` and `--base` are the options of the HTTP
request.

`scripts/eval-text2kg` runs Text2KGBench through the server. It takes the directory of
one of the benchmark's parts, a model configuration and the pairs to measure, loads each
ontology with an ingest profile of its own, ingests every test sentence, and reports
precision, recall, F1, ontology conformance, hallucination and cost per sentence.
`scripts/eval-text2kg --self-test` runs it on a small benchmark of its own against a
mock provider and needs no key.

`POST /api/v1/datasets/{ds}/ai/ingestions` with `{"source": IRI}` extracts from a source that is already
registered, such as an imported memory file, instead of a new document. `mode: "memory"`
writes the facts on `main` into the source's graph, which must be an agent graph, and
the other modes work as for a document.

### Maintaining agent memory

Memory that many sessions write repeats itself and grows. The server has two
maintenance tasks for it, both off until the memory settings name them.

**Consolidation** asserts once, in the consolidated graph, each fact that at least
`minSources` agent graphs repeat and no reviewed graph asserts yet. Each consolidated
fact cites the session facts it summarizes with `prov:wasDerivedFrom`, and a copy made by
`export` counts as the same source as its original. The task also lists possible
duplicate entities and conflicting facts for a person, and never merges entities. It
calls no model. In `branch` mode it proposes the facts on `consolidation.{date}-{n}`,
which the inbox lists. In `auto` mode, which needs `admin`, it merges the branch when
every fact passes its checks.

**Retention** deletes old session graphs. A graph is deleted when its IRI matches the
retention's `graphs` patterns (session graphs, whose IRI contains `/sessions/`, by
default), its newest recorded time is older than `after`, and, with
`requireConsolidated` (the default), every fact in it is also in a reviewed graph. A
graph with no recorded time or more than 5,000 facts is kept. Deleting a graph removes
it from the current state only. History and backups still hold it.

The schedules are memory settings, which `sparkles config set` changes like any other
field:

```bash
sparkles config set --dataset org \
  memory.consolidatedGraph=https://example.org/memory/consolidated \
  memory.consolidation.every=1d memory.consolidation.minSources=2 \
  memory.retention.after=365d
sparkles ai memory consolidate --dataset org --dry-run
sparkles ai memory retention --dataset org --dry-run
sparkles ai memory maintenance --dataset org
```

The server checks schedules every minute and skips scheduled consolidation while a
previous consolidation branch awaits review. Run passes manually with
`sparkles ai memory consolidate` (`--mode`, `--min-sources`, `--message`) or
`sparkles ai memory retention` (`--after`, `--graph`, `--require-consolidated`,
`--no-require-consolidated`), overriding saved settings for that run.

Both commands wait for completion by default, accept `--dry-run` and `--no-wait`, and
support `--format json`. Run `sparkles ai memory maintenance` to inspect saved settings,
last outcomes and next scheduled runs.

The commands call `POST /api/v1/datasets/{ds}/memory/consolidate`, `POST /api/v1/datasets/{ds}/memory/retention`
and `GET /api/v1/datasets/{ds}/memory/maintenance`, which answer with a task under `/api/v1/datasets/{ds}/ai/ingestions`
for the two passes. [Memory maintenance](API.md#memory-maintenance) describes them.

In the web UI, the memory section of the dataset's **Settings** tab sets the schedules
and shows, for consolidation and for retention, when the last pass ran, how it ended
and when the next scheduled pass is due. A dataset admin can start either pass with
**Run now** and follow its progress. Retention first runs a dry run and asks for a
confirmation that lists the session graphs it would delete.

`recall` takes `recency`, a half-life such as `"90d"`, that ranks recent facts and facts
that several graphs assert first. Old facts are never deleted for their age alone.

#### Noticing a forgotten review

While a consolidation branch waits for review, scheduled consolidation only reports
`pending-review`, and retention with `requireConsolidated` keeps every session graph
whose facts no reviewed graph asserts. A review that nobody does therefore stalls both
without an error. The server counts what waits in each dataset's inbox and reports it in
four places.

- The metrics `sparkles_memory_review_pending{dataset,kind}` and
  `sparkles_memory_review_oldest_seconds{dataset,kind}` give the open items of each kind
  and the age of the oldest. The kinds are `session` and `import` for unreviewed facts,
  and the kinds of review branches (`consolidation`, `ingest`, `review`, `inbox` and
  `proposal`), where a branch counts once.
- `sparkles ai memory maintenance` prints the open items, how long the oldest has waited,
  and the count of each kind. `GET /api/v1/datasets/{ds}/memory/maintenance` has them in its `review`
  member.
- In the web UI, the **Memory** entry of the sidebar and the dataset page show a count
  badge while something waits. The dataset page's badge opens the inbox.
- The brief that `sparkles ai memory brief` prints at a session start has a `# review:` line
  for each open review branch and each kind of unreviewed fact, such as
  `# review: 3 consolidated facts on branch consolidation.2026-10-10-1 await review since
  2026-10-10T03:00:00.000Z`. MCP clients can read and subscribe to
  `sparkles://{ds}/memory/review`.

Only datasets with memory settings report, and only to callers with `write` on the
dataset. The server counts again every minute and right after the actions that change
the inbox, such as an assertion, a promotion, a rejection or a merge. It reads at most
5,000 unreviewed facts per dataset. A fact's age is the time its reifier records, and a
fact without one, such as an imported memory, is as old as the time the server first
counted its graph.

A Prometheus rule that warns when a review has waited for more than two days:

```yaml
groups:
  - name: sparkles-memory
    rules:
      - alert: SparklesMemoryReviewWaiting
        expr: max by (dataset, kind) (sparkles_memory_review_oldest_seconds) > 2 * 86400
        for: 15m
        labels:
          severity: warning
        annotations:
          summary: "{{ $labels.kind }} items in {{ $labels.dataset }} have waited for review for over 2 days"
          description: "Run `sparkles ai memory inbox --dataset {{ $labels.dataset }}` or open the Memory page's Inbox."
```

## Asking questions with a model

[Enable Ask](#turning-on-the-assistant-in-the-server) · [Dataset settings](#changing-dataset-settings-from-the-command-line) · [Settings tab](#the-settings-tab) · [Prefixes](#declared-prefixes) · [Models and keys](#changing-models-and-keys-at-runtime) · [Provider presets](#provider-presets) · [Certificates](#internal-certificates-and-tls-options) · [Prompt caching](#prompt-caching) · [Escalation](#escalation) · [Ask bar](#the-ask-bar) · [Measurement](#measuring-models) · [Explanations](#explaining-a-query)

`sparkles ai ask` answers a question about a database with a language model. It grounds
the question in the dataset's schema, its stored example queries and the entities the
question names, asks the model for a query, checks it with `check_query`, runs it,
repairs it at most twice from the check's issues or from `why_empty`, and asks the
model to summarize the rows. The model has no tools, every query it writes is checked
before it runs, and an update is refused. A `SELECT` without a limit gets `LIMIT 1000`.

The providers and models come from a JSON file, the same one that `serve
--model-config` reads ([API.md](API.md#model-providers)). Keys are named secrets that
the command reads from the environment or a file:

```json
{
  "models": {
    "providers": {
      "local": { "kind": "ollama", "endpoint": "http://127.0.0.1:11434",
                 "models": { "qwen3:14b": { "contextTokens": 32768 } } },
      "claude": { "kind": "anthropic", "endpoint": "https://api.anthropic.com",
                  "apiKey": { "secret": "anthropic" } }
    },
    "roles": {
      "draft": [{ "provider": "local", "model": "qwen3:14b" }],
      "summarize": [{ "provider": "local", "model": "qwen3:14b" }]
    }
  }
}
```

```sh
sparkles ai ask --store ./data/org org "Which team has the most members?" \
  --model-config models.json --model-secret anthropic=env:ANTHROPIC_API_KEY
```

The first argument after the options is the dataset's name and the second is the question.
`--input FILE…` asks over files loaded into memory instead of a database, and `--text`
indexes them for full-text search.

The output gives the query, the explanation and assumptions, the first rows, the summary
and the tokens used. `--format json` prints one JSON object with every attempt, the result and
the usage of each model call. `--events` prints each step as a JSON line as it happens.
`--no-run` stops after the check, and `--no-summary` leaves the summary out.

Each role starts with the first provider and model pair of its list and moves to the next
when that pair fails, as [Escalation](#escalation) describes. `--pair ROLE=PROVIDER/MODEL`
forces one pair for a role, such as `--pair draft=claude/claude-sonnet-5`, and
`--try-harder N` starts the draft at the pair after position `N`. A role without a list is
off, except `repair`, which uses the draft list. With `--store`, the command also applies
the role lists and routing in the dataset's `assistant.json`.

`--review-policy POLICY` and `--matching-policy POLICY` apply
[evidence claim policies](specs/C25-evidence-and-assessments.md#recall-and-ask-with-claims)
with the same checks and JSON output as `POST /api/v1/datasets/{ds}/ai/asks`. Both require a database whose
configuration history is activated. They refuse `--mode global`, unknown policies and
wrong policy kinds before any model call.

| | `--review-policy` | `--matching-policy` |
|---|---|---|
| Effect | The summary sees claims about the linked entities and may cite them as `[c1]`. | Linked entities expand across the policy's resolution map. |
| Text output | A `# claims` section below the summary | A `# resolution` line |
| `--format json` and `--questions` | `claims`, and `summary.claimCitations` when a summary runs | `resolution` |

In `--events`, the same members appear on the `summary` event, or on a final `policy`
event when no summary runs. A `# prefixes` line follows text sections that use compacted
IRIs. The summary step enforces the dataset's `send`, `sendByProvider` and
`rowsForSummary` settings for these questions, even with `--pair summarize=...`.

`--questions FILE` asks every question of a JSON-lines file, or of standard input with
`-`. Each line is `{"id", "question", "clarification"?, "tryHarder"?, "modelSecrets"?}`,
and the command prints one JSON result per line with its `id`, in input order. The store
and the model configuration open once, so caches stay warm across the questions.
`--jobs N` asks up to N questions at once.

Every other option applies to each question, and each question keeps its own deadline,
token budget and query memory budget. An invalid or failed line gets its own error result
while the rest go on. A line's `modelSecrets`, as `NAME=SOURCE` strings, replace the
`--model-secret` of the same name for that question. All lines share each provider's
concurrency, request spacing and daily token limits.

When a draft gives no query, or its query still returns no rows after the usual repairs,
Ask explores the data once. It shows the model more link candidates for the question's
mentions and the predicates those entities use, with counts, and drafts again.
`--no-explore` turns this off.

Three more options are off by default because they did not raise accuracy measurably in the
[evaluation](benchmarks/natural-language/RESULTS.md).

- **`--shape-check`:** repairs once when a result does not fit the question (such as multiple rows for a count), keeping the first answer if the repair fails.
- **`--drafts N`:** generates N first drafts and keeps the checked, complete result shared by the most drafts, at the cost of N draft calls.
- **`--type-hints`:** links each mention with classes named by surrounding words.

Sample values from the exploration and first rows from a shape repair reach the model only
when the dataset's `send` policy lets the draft and repair providers receive rows.

Each query of an Ask runs under a memory budget of 2048 MiB, as in `sparkles ai mcp`, and
`--query-memory-mb N` changes it, with `0` for no budget. On a database of more than ten
million quads, the schema that grounds the question and checks the query comes from the
index statistics, so an Ask on a billion quads starts in seconds and stays within that
budget ([API.md](API.md#schema-reports-from-statistics)). `--schema-statistics-above`
moves that threshold, and `off` scans the whole dataset as smaller ones are.

When a name in the question matches several entities, or the model finds two readings
of the question, the command prints the choices and stops. Ask again with
`--clarification` and the chosen value. A model with a context window under 16,384
tokens gets the 30 classes and 60 predicates that match the question best and two
stored examples, and under 8,192 the rows are shown without a summary. A model that
cannot return JSON answers in plain text with a fenced query, and the output says so.

### Turning on the assistant in the server

A server started with `--model-config` has model providers, but each dataset's
assistant stays off until its settings turn it on. The standard way to turn it on for
every dataset, including datasets created later, is a settings file that the server
reads with `--settings`:

```json
{
  "defaults": {
    "assistant": { "enabled": true, "send": "schema" },
    "locked": ["assistant.send"]
  }
}
```

```sh
sparkles config check settings.json --model-config models.json
sparkles serve --data-dir ./data --model-config models.json --settings settings.json \
  --model-secret anthropic=env:ANTHROPIC_API_KEY
```

`defaults` applies to every dataset. A dataset admin can still turn the assistant off
for one dataset, unless the file also lists `assistant.enabled` under `locked`. The
lock in the example keeps every dataset at `send: "schema"`, so no dataset admin can
let result rows or document text leave the server. `sparkles config check` validates
the file without a server, and with `--model-config` it also checks that role lists
name configured providers and models they allow.

The file can also declare values for one dataset by name, under `datasets`:

```json
{
  "defaults": { "assistant": { "enabled": true } },
  "datasets": {
    "org": {
      "assistant": { "ingest": true, "send": "documents" },
      "memory": { "agentGraphs": ["urn:x-sparkles:import/*"] },
      "locked": ["assistant.send"]
    }
  }
}
```

An entry for a name that matches no dataset waits, and applies as soon as a dataset
with that name is created. The file holds the `assistant`, `memory`, `ingest` and
`prefixes` settings that [API.md](API.md#settings) describes. It must not contain `endpoint` or
`apiKey` members, since only the model configuration names providers and keys.

A declared value is a default. A dataset admin can change any field that is not
locked, and the change is kept in the dataset's directory across restarts and reloads.
A change to a locked field is refused with `409` and the code `locked-by-config`.

SIGHUP, or `systemctl reload sparkles`, reads the settings file and the model
configuration again. A file that does not validate is logged and the server keeps the
previous one, while at start it fails the start. `GET /api/v1/server/settings` reports when each
file was read and the last reload error.

On NixOS, `services.sparkles.settings.defaults.assistant.enabled = true;` declares the
same file, and the build checks it. The section
[Declarative dataset settings](#declarative-dataset-settings) shows the option.

### Changing dataset settings from the command line

The remote `sparkles config` commands read and change a dataset's settings on a
running server. They find the server from `--server`, `SPARKLES_SERVER` or the saved
login of `sparkles auth login`, and the token from `SPARKLES_TOKEN` or the credentials file.
Reading needs `read` on the dataset, and changing needs `admin`. These commands take
`--format json` to print the server's answers. For a local database, see
[Managing the write-time guard](#managing-the-write-time-guard).

```sh
sparkles config show --dataset org                    # every kind, each field with its source
sparkles config show --dataset org assistant --layer runtime
sparkles config set --dataset org assistant.historyDays=7 assistant.send=documents
sparkles config edit --dataset org memory
sparkles config reset --dataset org assistant.historyDays
sparkles config reset --dataset org memory
sparkles config diff
sparkles config apply settings.json
```

`config show` prints each field of the effective settings with its source, which is `default`,
`declared`, `runtime` or `locked`, and marks a runtime value that a lock overrides.
When a runtime value replaces a value of the settings file, the source names the
declared value too, as in `runtime, overrides declared 30`. A provider or another
member that the runtime layer removes is listed with `(removed)`. `--layer declared`
and `--layer runtime` print one layer instead, and with `--format json` only that layer's
object.

`set` takes `KIND.FIELD=VALUE` pairs and sends one `PATCH` per kind. A value is read as
JSON when it parses, else as a string, so `assistant.send=documents` and
`assistant.budget.perRequest=80000` both work, and `null` removes the runtime value. A
field path uses dots between members, and a member name that holds a dot writes it as
`\.`. A locked field is refused, and the error names the field and says that only the
server's settings file can change it.

`edit` opens the runtime layer of one kind in `$VISUAL` or `$EDITOR` as JSON, and sends
the difference as a `PATCH` with `If-Match`. When someone else changed the settings in
the meantime, the server answers `412`. The command then keeps your version in a file,
says where, and offers to open the editor again on the current settings. It offers the
same when the server refuses the edit as invalid or locked.

`reset` removes the runtime value of one field, or the whole runtime layer of a kind,
so that the declared value or the default applies again. It prints the value that
applies now and where it comes from, for example
`assistant.historyDays on /org = 30, the declared value applies`. A reset of a whole kind
lists each field it reset in the same way.

`diff` lists the runtime values that differ from the declared value or, where the
settings file declares nothing, from the built-in default. Without a dataset it covers
every dataset the caller can see and the server-wide settings.

With `--scope server`, the commands work on the server-wide `models` kind instead of a
dataset, which needs the `server-admin` permission:

```sh
sparkles config show --scope server                 # the model configuration and its sources
sparkles config set --scope server models.providers.claude.budget.tokensPerDay=200000
sparkles config edit --scope server
sparkles config reset --scope server models.providers.claude.budget
sparkles config diff --scope server
```

A field the settings file locks under `server.locked` is refused as it is for a dataset.
`apply` lists the file's `server.locked` and changes nothing at server scope, since
only the server's own settings file can lock a field.

`apply` reads a file in the format of `--settings`, for a server that is started
without one. It patches every dataset on the server with `defaults`, and each dataset
named under `datasets` with its entry as well. A named dataset that does not exist is
skipped. Locks in the file are listed and not applied, since only the server's own
settings file can lock a field. A patch that the server refuses, for example because the
server's settings file locks the field, is reported, the other datasets are still
patched, and the exit status is 1. Datasets created later do not get the values, which
is what the settings file of `--settings` is for.

For the `index` kind, `sparkles config diff` compares overrides with the server's
resolved base, including the invocation flags and the current generation's codec.
Standalone `load --store` and `compact` report when saved index settings override an
invocation flag.

### The Settings tab

The dataset page of the web UI has a **Settings** tab with a section for the assistant,
memory and ingest settings. Each section has a form for the common fields and, under
**Advanced**, an editor for the whole runtime layer as JSON, next to the values of the
settings file. Role lists, routing and secret patterns are edited there.

Each field labels its value source: "server config" for values from the settings file, a
lock icon for locked fields (noting when a lock ignores an older runtime override), and
"changed" with **Reset to default** for runtime-only changes.

Runtime overrides of a server config value show "overrides server config", display the
underlying value (`server config: 30`), and offer **Use server config**. **Reset all**
clears all runtime changes in a group, and the section flags invalid effective settings.

A section with changes that override the settings file says how many fields do so, and
its **Use server config for all** button lists them with both values and, once
confirmed, removes those changes. The section's other runtime changes stay.

Saving sends only the fields that changed, with the `ETag` the section read. When
someone else changed the settings in the meantime, the server refuses the save, and the
section reloads and says so. A change to a locked field is refused and the field is
highlighted. Users without `admin` on the dataset see the tab read-only.

The memory section also shows memory maintenance, which
[Maintaining agent memory](#maintaining-agent-memory) describes.

### Declared prefixes

A dataset's prefixes are a settings kind, `prefixes`, with the same layers as the other
settings. The well-known prefixes such as `rdf`, `xsd`, `spk` and `mem` are its
defaults, the settings file declares more, and the prefixes the dataset stores are its
runtime layer. A settings file can declare prefixes for every dataset and lock some of
them:

```json
{
  "defaults": {
    "prefixes": {
      "kclj": "https://kclj.io/sparkles/",
      "memory": "https://kclj.io/sparkles/memory/"
    },
    "locked": ["prefixes.kclj"]
  },
  "datasets": {
    "slurp": { "prefixes": { "notes": "https://kclj.io/sparkles/memory/notes/" } }
  }
}
```

Every dataset then has `kclj:` and `memory:`, including datasets created later, and
`slurp` has `notes:` as well. `GET /api/v1/datasets/{ds}/settings/prefixes` lists the effective prefixes, the
query editor completes them, and query results and Graph Store answers are written with
them. A query still declares the prefixes it uses, and the editor adds the `PREFIX` line
when you complete a prefixed name.

A dataset admin changes the prefixes with `sparkles config`, the Settings tab or the
older `/{ds}/prefixes` routes:

```sh
sparkles config set slurp prefixes.ex=https://example.org/
sparkles config set slurp prefixes.memory=null    # remove a declared prefix
sparkles config reset slurp prefixes.memory       # bring it back
sparkles config show slurp prefixes
sparkles config check settings.json --max-prefixes 1000
```

Removing a declared or well-known prefix is kept across restarts until a reset brings
the declared value back. A locked prefix cannot be changed or removed, and the server
answers `409` with the code `locked-by-config`. Data you load adds the prefixes it
declares, but never replaces a declared or locked prefix and never brings back a
removed one.

A declared prefix whose name is well-known but whose IRI differs, such as `mem` bound to
`https://example.org/mem#`, is allowed. `sparkles config check` prints a warning for
it, and the Settings tab shows the warning next to the prefix. The **Prefixes** section
of the Settings tab lists every prefix with its source, which is `well-known`,
`server config`, `changed`, `locked` or `removed`, and adds, edits, deletes and resets
them.

Offline prefix packs add several bindings at once. `discover` lists the namespaces that a
dataset uses without a prefix, and `import` adds the names of a pack that no layer binds or
removes:

```sh
sparkles config prefixes list
sparkles config prefixes show obo
sparkles config prefixes discover --server http://127.0.0.1:3030 --dataset slurp
sparkles config prefixes import obo --server http://127.0.0.1:3030 --dataset slurp
sparkles config prefixes import obo --defaults settings.json
```

The bundled packs are `bioregistry`, `lov`, `prefix.cc` and `obo`. `--refresh` takes newer
IRIs for the names of a pack from a JSON file or an HTTPS URL. The
[API reference](API.md#prefix-packs-and-discovery) describes the locks and the HTTP calls.

`GET /{ds}/prefixes` still answers only the stored prefixes, as Fuseki's prefixes
service does. [API.md](API.md#prefixes) describes the kind, its limits and its answers.

### Changing models and keys at runtime

The file of `--model-config` is the operator's declared model configuration. A server
administrator can change it at runtime without a restart, by adding a provider,
changing a budget or replacing a role list, and can store a provider's key through the
API. The changes are kept in the data directory, in `models.json` and the `secrets`
directory, and they survive restarts and reloads. A server started without
`--model-config` can get all of its providers this way.

```sh
curl -X PATCH http://localhost:3030/api/v1/server/settings/models \
  -H 'Content-Type: application/json' -d '{
    "providers": {
      "gateway": {
        "kind": "openai",
        "endpoint": "https://llm.internal.example/v1",
        "apiKey": { "secret": "gateway" }
      }
    },
    "roles": { "draft": [{ "provider": "gateway", "model": "qwen3-32b" }] }
  }'
printf '{"value": "%s"}' "$GATEWAY_KEY" | curl -X PUT \
  http://localhost:3030/api/v1/server/secrets/gateway \
  -H 'Content-Type: application/json' --data-binary @-
```

The next question uses the new provider. Questions already running finish with the
configuration they started with. The key is written to `<dataDir>/secrets/gateway`
with mode 0600, and no route ever returns it. `GET /api/v1/server/secrets` lists each
secret with its source and the providers that use it, and `DELETE
/api/v1/server/secrets/gateway` removes the stored value so that the `--model-secret`
source applies again. Reading the key from standard input, as above, keeps it out of
the shell history and the process list.

The CLI does the same with `sparkles config show --scope server` and `sparkles config set --scope server`, described in
[Changing dataset settings from the command line](#changing-dataset-settings-from-the-command-line),
and `sparkles server secrets`:

```sh
sparkles config set --scope server models.providers.gateway.kind=openai \
  models.providers.gateway.endpoint=https://llm.internal.example/v1 \
  models.providers.gateway.apiKey.secret=gateway
sparkles server secrets set gateway < gateway.key   # or type it at the prompt
sparkles server secrets list
sparkles server secrets unset gateway
```

`sparkles server secrets set NAME` reads the key from standard input when that is not a
terminal, and otherwise asks for it without echoing it. It never takes the key from an
argument or an environment variable, and it never prints it. `sparkles server secrets list`
prints each secret with its source, whether it is locked, when its runtime value was
set, the providers that use it, and whether a runtime value overrides the declared
source. `--format json` prints the server's answer. When the server keeps stored values
without encryption, or seals them with a key it generated, the list ends with a note
that says so.

Every build with the default `backup` feature (the default cargo build, the Docker
image and the Nix package) seals every stored value with a 32-byte key. A build without
that feature keeps the values as plaintext files with mode 0600 and refuses
`--secrets-key` with any source other than `none`. The key comes from the first of
these that exists:

1. `serve --secrets-key SOURCE`, with `file:PATH`, `ring-file:PATH`,
   `env:VARIABLE`, `credential:NAME` or `command:PROGRAM ARGS`.
2. The systemd credential `sparkles-secrets-key` in `$CREDENTIALS_DIRECTORY`.
3. `<data>/secrets.key`, which the server generates with mode 0400 when it first stores
   a value.

A generated key lives beside the values it seals, so it does not protect them from
someone who can read the whole data directory. It does protect copies of `secrets/`
made without the key file, such as a backup, a support archive or a copy of the
directory that leaves `secrets.key` out. To keep the key elsewhere, create one with
`openssl rand -hex 32 > /etc/sparkles/secrets.key`, `chmod 600` it and start the
server with `--secrets-key file:/etc/sparkles/secrets.key`. A configured key file may
not lie inside the data directory. Relative `file:` paths resolve against the working
directory at startup. A `ring-file:` path must be absolute. `--secrets-key none` keeps stored values as
plaintext files with mode 0600, as releases before sealing did.

Plaintext values stored before are sealed at the next start, and a start with a key
that does not open the stored values fails with an error that names them, as
[Model secrets](API.md#model-secrets) describes. On Linux the key is kept in a locked
page that core dumps leave out. On other platforms, or when the page cannot be locked,
it is kept in a heap buffer that is zeroed on release, and `GET /api/v1/server/secrets`
reports which as `keyMemory`.

The server generates `secrets.key` only in a data directory that belongs to the user it
runs as. In any other directory, the first `PUT` of a value fails, and so does a start
that finds plaintext values. The operator can give the directory to that user, start the
server with `--secrets-key SOURCE`, or start it with `--secrets-key none` to keep the
values as plaintext. The Docker image runs as uid 10001, so a bind mount that belongs to
the host user and was made writable with `chmod 0777` stops an upgrade this way. Running
`chown -R 10001 DIR` on the mount fixes it.

A generated key's parent directory is synced before any value is sealed with it.
Loading an existing generated key repeats that check before migration or use, so a
restart finishes an interrupted key publication. If the sync fails, startup refuses
and preserves the key and stored values. Retry after resolving the filesystem error.

The first start of a release that seals by default seals the plaintext values it finds
and generates `secrets.key` for them. An older release then refuses to start on the
sealed values until `sparkles server secrets unseal --data-dir DIR` writes them back as plaintext.

#### Saving a recovery kit

Run `sparkles server secrets rekey --recovery-kit --data-dir DIR --output FILE` on the server host.
It reads the catalog without taking its lock
and creates a new file outside the data directory with mode 0600. The file contains
the dataset names, backup locations without URL credentials or queries, key source,
primary fingerprint, ordered key fingerprints and recovery instructions. The inventory
reflects the server's last accepted configuration and the registrations visible during
export. It does not represent a transactional backup.

For a generated key the kit also holds `generatedKeyHex`. Keep the kit offline.
After restoring a server backup, write those 64 digits to `secrets.key` in the
restored data directory with mode 0400 as the service user before starting Sparkles.
A full volume snapshot already includes this key. For external sources the kit contains
only metadata. Archive the matching keys separately. The command checks the local
`secrets-recovery.json` inventory written by the server and refuses to infer ownership
from a leftover key file. A separate `secrets-recovery.lock` coordinates the CLI
with the server while it publishes an inventory. HTTP exposes only metadata.

When a generated key exists but `recoveryKit.ready` is false, check the data
directory for permission or storage errors. After correcting them, send SIGHUP
or call `POST /api/v1/server/secrets/rotate` as a server administrator. Both retry
inventory publication without a restart or another edit. Check that
`recoveryKit.ready` is true, then run the recovery command.

#### Rotating the sealing key online

Start with `--secrets-key ring-file:/run/secrets/sparkles/ring.json`. The JSON file
has the shape `{"format":1,"keys":["PRIMARY_HEX","RETIRED_HEX"]}`. Replace each
placeholder with a distinct 64-digit hexadecimal key. The file holds 1 to 16 keys
in at most 4096 bytes. The first key seals new values. All entries can open them.
Only external `file:` and `ring-file:` sealing files may use mode 0440 with a group
equal to the process effective GID. Root or the service user must own the file.
Generated keys, systemd credentials and backup repository keys remain owner-only.

1. Atomically replace the file with the new key first and every required old key
   after it. Mount the directory so replacements remain visible. The configuration
   watcher and SIGHUP both reload sealing files. Systemd credentials need a restart.
2. Check `GET /api/v1/server/secrets` for the expected `activeKeyId`. A rejected key
   reload leaves the previous ring active and sets `keyReloadRejected`.
3. Send `POST /api/v1/server/secrets/rotate` as a server administrator. Keep the full ring
   in place and retry the same request after an interruption. Each replacement is
   atomic. The server verifies the result with the primary alone.
4. A zero `staleKeyCount` covers live values only. A failed scan returns `null`.
   Retain old keys for every backup that still needs them. Supply those keys in the
   ring when starting a restored server and repeat the rotation.

#### Changing keys offline

Before moving away from a generated key, save its recovery kit for older backups.
Two offline commands change the stored values of a stopped server. Both hold the
catalog lock of the data directory, so they refuse to run while a server uses it, and
both take `--secrets-key SOURCE` when the values are sealed with a key that `serve`
would not find by itself.

```sh
# before a downgrade to a release that does not seal: plaintext files again
sparkles server secrets unseal --data-dir /var/lib/sparkles
# move the values from the generated key to a key outside the data directory
sparkles server secrets rekey --data-dir /var/lib/sparkles --new-key file:/etc/sparkles/secrets.key
```

`unseal` keeps `secrets.key` in place, so restarting a sealing release reseals values
with that key. `rekey` opens every value before writing any and resumes safely if
interrupted, keeping values already re-sealed under the new key while cleaning up stale
temporary files and syncing the data directory on retry.

Every migration leaves the generated `secrets.key` on disk for historical backups; keep
it until a recovery kit with the same fingerprint is verified and all dependent backups
have expired or have separate key access. Start the server with `--secrets-key` pointing
to the new source afterwards. An empty catalog needs no secrets directory, and an
incomplete directory listing halts migration or verification until permissions or I/O
errors are fixed and the command is re-run.

Sealing a plaintext value in place and `rekey` write a new file and rename it over the
old one. They do not erase the plaintext or the old key from freed disk blocks, from
filesystem snapshots or from earlier copies of the directory. After a migration from
plaintext, replace any API keys that an earlier copy may hold. Sealing also does not
stop someone with write access to `secrets/` from putting back an older sealed value of
the same secret, because sealing does not record a value's revision.

The **Server** tab of the web UI's **Admin** page has a **Models** section for users with
`server-admin`. It lists the providers with their protocol, endpoint and whether their
key can be read, and has a form to add a provider. Below it, the model configuration is
a form with a group of fields for each provider, the role lists and the routing, with the
same sources, locks, resets and **Use server config for all** as the dataset's Settings
tab. A provider has a **Remove** button unless the operator locked it or one of its
fields, and a declared provider removed at runtime is listed with a **Use server config**
button that brings it back.

The form is built from the `ModelsSettings` schema of the OpenAPI description, so labels,
help text, limits and choices come from the schema, and a provider shows only the fields
its protocol takes.

- **API key** names a secret and shows whether a key is stored under that name without
  showing the key. **Set key** opens a password field for it.
- **Allowed models** is an ordered list that suggests the models named elsewhere in the
  configuration.
- **Per-model options** has a card for each model, and an empty field shows the value
  inherited from the provider. A model that the server's configuration declares cannot be
  removed at runtime.
- Extra headers of the `openai` protocol are rows of name and value.
- Each role list has a row per entry with a provider, a model and optional caps, and the
  entries can be moved. A list that is not set says whether it falls back to another
  role's list or leaves the role off.

Every field is checked as it is edited, and an error shows under the field it concerns,
such as a temperature above 2, text in a token field or a role entry whose model the
provider's allowed models do not include. **Save** sends nothing while a field has an
error. When the server refuses a save, its answer names the field that fails, and the form
shows the message under that field as well as above the **Save** button.

**Advanced** shows the runtime layer as JSON, including the form's unsaved changes. Either
view can finish a change that the other started. Members that the form has no field for
stay as they are when it saves, and a member removed from the JSON goes back to the server
config or the default.

The **API keys** panel lists each secret and whether it is set. **Replace** opens a
password field, and the key typed there is sent once and is not kept in the page. A
runtime key over a declared one is marked "overrides server config" and has a **Use server
config** button, and a key that exists only at runtime has **Remove runtime value**. The
panel notes whether stored keys are encrypted with a configured key, encrypted with a key
that the server generated beside the data, or kept unencrypted.

`GET /api/v1/server/settings/models` answers the effective configuration with the source of
each field, as for a dataset's settings. A `PATCH` with `null` for a provider removes
it, and `DELETE /api/v1/server/settings/models?field=providers.NAME` brings a declared
provider back. A change that leaves the configuration invalid is refused with a `400`
whose `field` names the field that fails, such as
`providers.claude.models.claude-haiku-5-5.temperature`. Only users with `server-admin` can use these routes. Requests to a
provider still pass through the outbound policy, so a provider on a private address,
such as Ollama on the same host, needs `--outbound-allow-private`.

The operator keeps control through `server.locked` in the settings file. A locked field
cannot be changed at runtime, a locked provider can be neither changed nor removed, and
a locked secret always uses its `--model-secret` source, so no key is stored on disk
for it:

```json
{
  "server": {
    "locked": ["models.providers.claude", "models.roles.draft", "secrets.anthropic"]
  }
}
```

`sparkles config check settings.json --model-config models.json` checks these locks
too, and warns about a lock that names a provider the configuration does not define or
a secret that no provider uses. Every change is logged under the `sparkles::audit`
target with the person who made it and the fields it changed, and a secret's change
names only the secret.

### Provider presets

Anthropic, OpenAI and a local Ollama have presets that fill in a new provider's kind,
endpoint, key secret and a model to start with. A preset is a template and not a kind,
so every field it fills can be changed. In the web UI, the **Add provider** form has a
**Preset** picker, and **Custom** keeps the empty form. On the command line, `sparkles
config set --scope server --preset NAME PROVIDER` adds the provider, and each `FIELD=VALUE`
after it replaces one of the preset's fields:

```sh
sparkles config set --scope server --preset anthropic claude
sparkles config set --scope server --preset openai oai apiKey.secret=team-openai
sparkles config set --scope server --preset ollama local endpoint=http://10.0.0.5:11434
sparkles server secrets set anthropic < anthropic.key
```

| Preset | Kind | Endpoint | Key secret | Model |
|---|---|---|---|---|
| `anthropic` | `anthropic` | `https://api.anthropic.com` | `anthropic` | `claude-sonnet-5-5` |
| `openai` | `openai` | `https://api.openai.com/v1` | `openai` | `gpt-6-luna` |
| `ollama` | `ollama` | `http://127.0.0.1:11434` | none | `qwen3:8b` |

The models of the two hosted presets come from the Ask comparison in the
[natural-language benchmark](benchmarks/natural-language/RESULTS.md#ask-across-providers).
Each is the cheapest model per correct answer whose score on 150 held-out questions is
within the noise of its provider's best model. GPT-6 Luna is also the cheapest of all six
models measured that meets that bar against the best of them. The preset's entry for its
model also sets the settings that the comparison used, a 200,000-token context, effort
`medium` and an output limit of 4,096 tokens for Sonnet and 16,384 for Luna, whose
reasoning counts toward it. Without a context size the server treats a model as a small
one and trims Ask's grounding.

The command refuses a provider name that is already in use. An OpenAI-compatible
gateway, such as vLLM or LiteLLM, has no preset. Add it with the `openai` kind and its
own endpoint, as in the examples above.

### Internal certificates and TLS options

A provider behind an internal CA or a self-signed certificate fails with "the server's
TLS certificate is not trusted". Give the provider the CA certificate with
`tls.caCert`, and the server trusts it for that provider in addition to the system
roots. The certificate is named by an absolute path on the server or by a secret, and
never written into the configuration:

```json
{
  "providers": {
    "internal": {
      "kind": "openai", "endpoint": "https://llm.internal.example/v1",
      "apiKey": { "secret": "internal" },
      "tls": { "caCert": { "file": "/etc/ssl/internal-ca.pem" } }
    }
  }
}
```

`{"secret": "internal-ca"}` in place of the file reads the PEM text from a
`--model-secret` source or a value stored with `sparkles server secrets set internal-ca`. The
file or secret is read for each request, so a renewed certificate needs no reload.
`GET /api/v1/server/models` reports whether it can be read.

`tls.insecureSkipVerify: true` turns certificate verification off for one provider.
Anyone on the network path can then read the API key and every prompt sent to that
provider, so use it only to diagnose a connection and prefer `caCert`. The server logs
a warning each time it loads a configuration with it, `GET /api/v1/server/models` marks the
provider `unverified`, and the web UI marks it too and asks for an acknowledgement
before saving it. An operator can pin verification on by locking the field, as in
`models.providers.internal.tls.insecureSkipVerify` under `server.locked`. Neither
option is accepted for an `http://` endpoint, and neither changes the outbound policy,
so a private address still needs `--outbound-allow-private`.

### Prompt caching

An `anthropic` provider marks the stable start of each prompt for Anthropic's prompt
cache. Each Ask on a dataset reads the system text and the dataset's common prefixes,
classes and predicates from the cache when another Ask with the same pair ran in the
last five minutes, and a repair reads its question's grounding too. A cache read costs a
tenth of the input price and a write 1.25 times it. To check that the cache works, run
two asks in a row with `--format json` and compare `cacheReadInputTokens` in their `usage`.
Turn caching off for a provider, or keep prefixes for an hour at twice the write price
when asks on a dataset come more than five minutes apart:

```sh
sparkles config set --scope server models.providers.claude.promptCaching.enabled=false
sparkles config set --scope server models.providers.claude.promptCaching.ttl=1h
```

[API.md](API.md#model-providers) lists what each caller marks and how budgets count
the cache's tokens.

### Escalation

A role's list goes from the cheapest pair to the strongest. A step moves to the next
pair only on a signal the server checks for itself.

- `check-failed` means that a repaired draft still fails its check or its run.
- `empty-query` means that a repaired draft still returns no rows and `why_empty` says
  the query is at fault.
- `provider-failure` means that a call timed out, was refused, or gave output that does
  not match the schema after its retry.
- `complexity` means that the first draft, the closest stored example or the previous
  question's query is complex.
- `try-harder` means that the person asked to **Try harder**.

A role moves at most twice per question, and a question allows at most two failed calls.
An empty result whose `why_empty` verdict is `data` ends the question at once, because
another model cannot find rows that do not exist. The `usage` of every answer lists each
model step with its pair and signal, so the answer shows which model wrote the final
query.

### The Ask bar

When a dataset has an assistant, the query page shows an **Ask** bar above the tabs.
The settings file of [Turning on the assistant in the server](#turning-on-the-assistant-in-the-server)
turns the assistant on for every dataset. A dataset admin can also turn it on for one
dataset with its settings, which name what may leave the server and may override the
server's role lists:

```sh
curl -X PATCH http://localhost:3030/api/v1/datasets/org/settings/assistant \
  -H 'Content-Type: application/json' \
  -d '{"enabled": true, "send": "rows", "sendByProvider": {"claude": "schema"}}'
```

With `send: "schema"`, the default, models see the schema, examples, labels and queries
but never a result row, so answers come without a summary. `rows` also sends up to 50
rows for the summary, and `sendByProvider` keeps a hosted provider at a lower level than
a local one. [API.md](API.md#assistant-settings) lists every setting.

A question opens in a new tab. In **Preview first**, the default, the tab shows the
question, the explanation, the assumptions and the checked query, and **Run** runs it.
In **Run, then show**, the tab opens with the rows and a summary. The page remembers the
mode for each person. While the server works, the bar names the step, such as "Writing
a query" or "Repairing (1 of 2)", and **Stop** cancels it.

The rows use the same table, graph, map and plan views as any query. Each `[n]` in the
summary selects row `n` of the table, and a row under the pointer lights the markers
that cite it. A question whose draft names graph variables opens in the graph view with
those columns picked. When a name in the question matches several entities, the tab
asks which one is meant. Editing the query clears the summary, and **Summarize again**
summarizes the rows of the edited query.

Under the result, the bar names the model that wrote the final query, and its tooltip
lists every step. **Correct** and **Not correct** tell the server how the answer did,
and **Try harder** asks again from the next model of the draft list. A question asked
in a tab that holds an answer is a follow-up and carries the earlier question and query,
until **New question** starts over. The server keeps each person's questions for
`historyDays`, 30 by default, and the **Asked** list in the Saved menu shows them.
Explore's search box offers **Ask a question…**, which takes the search text to the Ask
bar.

The Ask page and the Ask drawer have a **Reasoning** selector under the question. It holds
the same mode and rule profile as the query page's **Options**, and the browser keeps them.
The mode decides which facts the check and the query of an answer read. Each answer names
the mode it asked for, unless that was the dataset's default. **Try harder** and **Show
rows** use the mode of their answer and not the selector's current one.

### Measuring models

`scripts/eval-ask` runs `sparkles ai ask` for each model pair on a question set and
reports accuracy (overall and by complexity), first-try schema match rate, per-call
latency, tokens, and estimated cost per question and per correct answer.

When given two or more pairs, it also computes an ordered cascade row: any failed Ask
(provider error, refusal or timeout) advances to the next pair, summing costs across
tried pairs and reporting overall cascade accuracy, cost and per-pair answer share.

```sh
scripts/eval-ask --model-config models.json --model-secret anthropic=env:ANTHROPIC_API_KEY \
  --pair local/qwen3:14b --pair claude/claude-sonnet-5
```

The default set is `testsuite/ask/demo.json`, 68 questions with gold queries over the
organisation graph of the UI's mock server. The report goes to a new temporary
directory, or to `--out` outside the repository. `scripts/eval-ask --self-test` runs the
matrix against a local mock provider and needs no key.

### Explaining a query

The Plan tab (both after execution and in **Explain**) has an **Explanation** switch that
opens a side panel with a one-to-four-sentence query summary and notes on notable
operators (slowest operator, estimates off by 10× or more, row-multiplying joins,
selective filters, or unexecuted nodes).

Each note ends with operator links such as ‹Filter› that select, expand and scroll to
that node in the plan tree, while hovering a tree node highlights matching notes. Tree
markers show each note's severity.

When a query stops at its timeout or a budget, the error offers **Explain why**. It
opens the plan as it stood when the query stopped. The note on the budget comes first,
then the operator that spent most of it, and counts that stopped early carry a small
`p` for partial.

The notes and the plain description need no model. When the dataset's assistant
settings turn on `explain`, the `explain` role rewrites them as prose. The server checks
that prose against the plan. A sentence that names an operator the plan lacks is dropped,
and a note with a number the plan does not hold is replaced by the computed one. The
panel marks the model's text as generated, and **Show template text** shows the
computed description instead.

```sh
curl -X PUT http://localhost:3030/api/v1/datasets/org/settings/assistant -H 'Content-Type: application/json' \
  -d '{"enabled": true, "explain": true}'
```

Scripts and agents get the same explanation from `POST /api/v1/datasets/{ds}/ai/query-explanations`, described
in [API.md](API.md#explaining-a-query), and from the MCP tool `explain_query` with
`notes: true`. `profile: "run"` runs the query read-only and explains the executed plan.
The MCP tool calls the server's models only with `useServerModel: true`, which needs a
grant with `server_models = true` and a dataset with these settings.

## Community reports (GraphRAG)

A community report summarizes one group of closely connected resources, such as a team
and its projects, with findings that cite the facts they come from. A build groups the
resources of the projection's graphs into the Leiden hierarchy, has the `community`
model role write one report per community, and stores the reports as triples in the
reports graph `urn:x-sparkles:graphrag:reports`. Reports start `unreviewed`, and a
person marks them `reviewed` or `rejected` or edits them.

Turn the build on in the dataset's `graphrag` settings. `principal` names the user whose
view the build reads, and the reports are readable only by callers whose access covers
everything that view read.

```sh
sparkles config set org graphrag.enabled=true graphrag.principal=reports \
  'graphrag.projection.graphs=["urn:graph:org"]'
sparkles config set org assistant.send=rows
```

The build sends facts to the model provider, so the provider must be allowed to receive
rows, through `assistant.send` or `assistant.sendByProvider`. The build's queries run
under `--max-rows`, the query memory and rows-produced budgets, the spill budget and
`--update-timeout`, which sets no limit by default. The `/api/v1/datasets/{ds}/ai/graphrag` read routes run
under `--timeout` and the same budgets.

```sh
sparkles ai graphrag --dataset org build            # shows the estimate and asks
sparkles ai graphrag --dataset org build --confirm  # sends without asking
sparkles ai graphrag --dataset org status
sparkles ai graphrag --dataset org reports --status unreviewed
sparkles ai graphrag --dataset org refresh --confirm
```

Before calling a model, a build reports an upper token bound and waits for confirmation
unless `--confirm` is passed. Non-interactive runs require `--confirm` or `--no-wait`.
With `--no-wait` alone, the command returns the pending task for confirmation in the
Communities tab or via `POST /api/v1/datasets/{ds}/ai/graphrag/confirm`. With
`--confirm`, it authorizes the build immediately and returns without waiting when
combined with `--no-wait`. Builds stop before any reservation exceeding
`budget.tokensPerBuild` or `budget.tokensPerDay`, leaving remaining communities pending.

`refresh` rewrites only communities whose members changed or whose facts changed by at
least `refresh.minChangedFraction`. With `"refresh": {"mode": "auto"}`, the server
refreshes automatically without confirmation once enough facts change and
`refresh.debounceSeconds` pass without a commit, staying within `budget.tokensPerDay`.

Reports can read reviewed evidence instead of raw graph content. `graphrag.reviewPolicy`
names a review policy of the dataset's evidence settings, and the store needs activated
configuration history. The build then reads the policy's output graph with the
projection's graphs, and an accepted fact enters a report only when the principal may
see the claim that supports it. Each finding cites the claims and decisions behind its
facts, and the report records the policy and its version. Withdrawing or reversing a
claim rewrites the reports that read it at the next refresh.

With `refresh.mode: auto`, a change of the policy's decisions, supports or withdrawals,
of the evidence configuration or of the access policy, and a server start, first run a
check of the refresh's plan without any model call or commit, and a refresh starts only
when a report's input changed. A projection that names no graph reads the accepted
evidence alone.

```sh
sparkles config set org graphrag.reviewPolicy=main 'graphrag.projection.graphs=[]'
```

### Report configurations

A dataset whose readers have different access can hold one report configuration per
audience. Each has its own `principal`, projection, reports graph, language and reviews,
and no report of one configuration appears in another. `migrate` turns the settings of a
dataset that has one configuration into the named form. It calls no model and keeps the
reports, their reviews and the tokens used that day, under the name `default`.

```sh
sparkles ai graphrag --dataset org migrate
sparkles config set --dataset org \
  graphrag.configurations.partners.principal=partner-reports \
  'graphrag.configurations.partners.projection.graphs=["urn:graph:public"]' \
  graphrag.configurations.partners.reportsGraph=urn:x-sparkles:graphrag:partners
sparkles ai graphrag --dataset org --config partners build
sparkles ai graphrag --dataset org --config partners reports
```

Without `--config`, commands use `graphrag.defaultConfiguration`.
`graphrag.budget.tokensPerDay` caps total dataset spending while per-configuration
`budget.tokensPerDay` caps each share, and every configuration requires its own reports
graph under `urn:x-sparkles:graphrag:`. Builds with `--config` run only against servers
confirming the configuration.

To rename a configuration, declare it under the new name with the `id` shown by
`sparkles config`; omitting `id` creates a new configuration that fails if its reports
graph already belongs to another one. Dropping that graph discards its existing reports
and frees it for reuse. Changing
`language` causes the next `refresh` or `build` to rewrite every report. Automatic
refresh, Ask, memory tools and the web UI use the default configuration, and the web UI
settings form edits single-configuration datasets only.

An older release refuses a dataset's GraphRAG settings once its configurations are named.

With `--store DB` the command opens a database directory in the process and reads the
model configuration from `--model-config`, as `serve` does.

```sh
sparkles ai graphrag --store ./org-db --dataset org --model-config models.json build --confirm
```

The dataset **Communities** tab displays report status, **Build** and **Refresh** buttons
for dataset admins with pre-run cost confirmation, and the community hierarchy (coarsest
level first). Selecting a community shows its members, findings, citations, and review
actions (**Reviewed**, **Reject**, and **Edit**, which saves a superseding reviewed
report; reviewing requires unrestricted dataset write access).

The tab shows reports on `main` (prompting a switch from other branches), the Settings
tab configures GraphRAG fields, and the review inbox lists unreviewed reports. **Show in
Explore** opens the selected community in the [Explore overview](#the-explore-overview).
See [API.md](API.md#graphrag) for the routes.

Once community reports exist, Ask can answer dataset-wide questions (such as "What are
the main areas of work in this organisation?") from those summaries, while questions
naming a single entity always run a SPARQL query. Global answers list each point with its
source reports, findings and cited facts.

Use **Answer from the data** or **Answer from summaries** in the UI, or pass
`--mode global` to `sparkles ai ask` (`"mode": "global"` in
`POST /api/v1/datasets/{ds}/ai/asks`), to choose the mode explicitly. Callers without read
access to the reports graph receive a data-backed answer with a note that summaries are
unavailable.

Agents read the reports with the MCP tool `community_reports`, which also accepts `reviewPolicy` to restrict selection to reports built under that policy and `matchingPolicy` to resolve identities referenced by their findings. Global `POST /api/v1/datasets/{ds}/ai/asks` accepts the same two options. `recall` with `"communities": true` adds the report of each seed's community after its facts. A project brief lists the best rated reports of the coarsest level.

## Embedded libraries and clients

Choose by ownership first. An embedded application opens the files or
creates an in-memory store. A client sends requests to a server that owns
the files and enforces its access policy. Build packages from this checkout.

| Interface | Setup | First operation |
|---|---|---|
| Rust in process | Use the `sparkles` library. | [Open a dataset and select rows](#embedding-the-library). |
| Python in process | [Build an abi3 wheel](DEVELOPMENT.md#python-bindings) for CPython 3.10 or later. | [Load and query](#datasets-loading-and-queries) or [iterate asynchronously](#async-datasets-and-cursors). |
| Apache Jena in process | [Build the JVM binding](DEVELOPMENT.md#jvm-bindings) for Java 17 or later. | [Open a Jena dataset](#opening-a-jena-dataset) and [query in a transaction](#jena-queries-and-updates). |
| Node.js in process | [Build the addon](DEVELOPMENT.md#javascript-bindings) for Node.js 22.12 or later. | [Read a local file](../js/engine/README.md#query-a-local-file). |
| JavaScript or TypeScript over HTTP | [Build the client](#javascript-and-typescript) for Node.js 22.12 or later or a browser with Fetch and Web Streams. | [Query a server](../js/client/README.md#query-a-server). |
| Rust over HTTP | Use [`sparkles-client`](#rust-client) with Tokio or its [blocking API](#blocking). | [Send a query or update](#queries-and-updates). |

## Embedding the library

[Cursor execution](#incremental-query-execution) · [Scalar functions](#registered-scalar-functions) · [Aggregates](#registered-aggregates) · [Property functions](#registered-property-functions) · [Administration](#dataset-administration) · [Errors](#library-errors)

`sparkles::Dataset` opens one database, and `sparkles::Catalog` manages named datasets
in the server's data-directory layout. Queries, transactions and administration run
in-process through the same library calls that the server uses. HTTP authentication,
routing, task admission and scheduling belong to the server. A database directory
holds `sparkles.lock` while it is open, like TDB2's `tdb.lock`.

```rust
use sparkles::{Dataset, io::RdfFormat};
use sparkles::querybuilder::{SelectBuilder, UpdateBuilder, expr, lit, var};

let ds = Dataset::open("mydb")?;                 // or Dataset::memory()
ds.load_file("data.ttl.gz")?;                    // parallel bulk path for large inputs
ds.load_file("export.rt")?;                      // Jena's TriX, RDF Thrift, RDF Protobuf, RDF/JSON
ds.load_bytes(&thrift, sparkles::jena_formats::JenaFormat::Thrift, None, None)?; // memory, binary too

// SPARQL text
let q = "PREFIX foaf: <http://xmlns.com/foaf/0.1/>
         SELECT ?s ?name WHERE { ?s foaf:name ?name } LIMIT 10";
for row in &ds.select(q)? {
    println!("{} {}", row.get("s").unwrap(), row.get("name").unwrap());
}

// fluent builder (jena-querybuilder): typed terms, escaped literals, prepared queries
let adults = SelectBuilder::new()
    .select("?name")
    .where_("?p", "foaf:name", "?name")
    .where_("?p", "foaf:age", "?age")
    .filter(expr::gt(var("age"), 17))
    .order_by("?name")
    .limit(100)
    .execute(&ds)?;
UpdateBuilder::new()
    .insert_data("<http://ex/carol>", "foaf:name", lit(user_input))
    .execute(&ds)?;

// term-level graph access (Jena Graph / DatasetGraph)
let g = ds.default_graph();                       // named_graph(iri), union_graph()
let knows = g.find(Some(&alice), Some(&foaf_knows), None)?;
ds.transaction(|tx| {                              // committed on Ok, rolled back on Err
    tx.remove_triple(&knows[0])?;
    tx.insert_triple(&new_triple)?;
    Ok(())
})?;
ds.dump(std::io::stdout(), RdfFormat::TriG)?;
ds.dump(std::fs::File::create("out.trix")?, sparkles::jena_formats::JenaFormat::TriX)?;
```

| Jena | Sparkles |
|---|---|
| `TDB2Factory.connectDataset(dir)` / `DatasetFactory.createTxnMem()` | `Dataset::open(dir)` / `Dataset::memory()` |
| `RDFDataMgr.read` / `RDFParser` | `Dataset::load_file`, `load_str`, `load_*_into(graph)`; `sparkles::io` |
| `QueryExecution` / `RDFConnection.query` | `Dataset::query`, `select`, `ask`, `construct` (`QueryOptions` for timeouts, datasets, initial bindings) |
| `UpdateExecution` / `RDFConnection.update` | `Dataset::update` |
| `Graph.find/add/delete/size`, `DatasetGraph.find` | `GraphView::find/insert/remove/len`, `Dataset::find` |
| `Txn.executeWrite` | `Dataset::transaction` |
| `jena-querybuilder` `SelectBuilder` & co. | `sparkles::querybuilder` |
| `QueryExec.substitution` / `setVar` | `QueryOptions::initial_bindings` / builder `set_var` |
| reasoners (`InfModel`) | `ds.reasoning().run` (feature `reasoning`) |
| `ShaclValidator` | `sparkles_shacl::validate` (crate `sparkles-shacl`) |
| `ShexValidator` | `sparkles_shex::validate` (crate `sparkles-shex`) |

Opening a database sets it up as the server does. `Dataset::open` installs the write
guard that the database's `validation.json` configures, loads RDFS on read, and opens
the stored queries, the GraphQL configuration and the reasoning record. When the guard
cannot be installed, for example because the build lacks the `shacl` or `shex` feature,
writes fail with `Error::GuardMissing`, and `Dataset::guard_error` says why.

Queries run with the dataset's defaults, just as on the server: RDFS on read applies when
enabled, `urn:x-sparkles:inferred` joins the default graph when a reasoning record
exists, and `DESCRIBE` follows dataset settings. `Dataset::query`, `select`, `ask` and
`construct` use these defaults directly.

`Dataset::query_with`, transaction `query_with`, `explain` and `ds.queries().run` fill
any `QueryOptions` field left at its `Default` (`rdfs: None`, empty
`default_graph_extra`, `DescribeOptions::default()`), while explicit fields win. To turn
a default off for one query, start from `ds.query_options()` and override the field.
Updates take their options as given.

```rust
let q = "ASK { <urn:s> a <urn:parent> }";
ds.ask(q)?;                                        // with RDFS on read and the inferences
let mut opts = ds.query_options();
opts.default_graph_extra.clear();                  // without the inferences
opts.rdfs = None;                                  // and without RDFS on read
ds.query_with(q, &opts)?;
```

### Prepared queries and pinned reads

`Dataset::read_snapshot` pins the current state. `read_at` resolves a historical
selector once. A `ReadSnapshot` keeps reading that state across writes, compaction,
branch renames and reuse of the old branch name.

```rust
use sparkles::{QueryRequest, oxrdf::{NamedNode, Variable}};

let read = ds.read_snapshot();
let query = ds.prepare("SELECT ?value WHERE { ?item <urn:p> ?value }")?;
let request = QueryRequest::new(&ds)
    .bind(Variable::new("item")?, NamedNode::new("urn:a")?);
let answer = query.query(&read, &request)?;
assert_eq!(answer.variables(), query.metadata().variables);
```

A `PreparedQuery` owns the parsed query. Each execution takes a snapshot and a fresh
request with its own graph access, extensions, budgets, cancellation and deadline.
`PreparedQuery::parse` also accepts a base IRI and prefixes. The last binding of a
variable wins. `bind_list` preserves duplicate values. Lists and graph bindings that
require a VALUES clause reparse with the original base and prefixes. A list
binding for a filter variable leaves the prepared `SELECT *` columns unchanged,
including during duplicate elimination. Unknown parameters return an error.
Unbound columns keep their positions and contain `None`.
`execute` accepts cursor options and an execution mode for streaming results.

### Search, reports and progress

`ReadSnapshot::search_text`, `search_vector` and `search_hybrid` return hits with the
commit they read. A `VectorSearch` accepts coordinates, an entity IRI or text for a
configured embedding provider. `HybridSearch` sets separate text and vector candidate
limits and a final limit. A hit has a rank for each list it appeared in. Text and
hybrid search require the text feature and a suitable index. A remote embedding
request and its retry delays share the search deadline and cancellation controls.

`graph_report`, `facets_report` and `explain` return typed reports on the same snapshot.
A graph or facet request may omit its selector or specify the pinned commit. With the
ontology feature, `ontology_report` returns the summary and warnings for that state.

The vector handle's `prepare_put` and the text and spatial handles' `prepare_enable`
return an `IndexWork`. Calling `run` applies the configuration. The vector build runs
in the background. `wait_with` observes an index under a `task::Control` and reports
progress. Its `Observation` distinguishes readiness, failure, disappearance,
cancellation and timeout. It retains the last status seen, if any. Embedded and
HTTP waits continue through `building` and `rebuilding`. A `stale` text index has
fallen behind after an update failure and returns `WaitState::Failed`.

`Dataset::compaction_work` returns the work and a separate observer. The caller
chooses where to run the work. The observer exposes the latest phase through
`status`. Cancelling a `wait` or reaching its deadline leaves the work running.
`CompactionObserver::cancel` requests cancellation of the work itself.

### Incremental query execution

Rust callers can open a cursor and consume one owned batch at a time:

```rust
let mut cursor = ds.select_cursor("SELECT ?s ?o { ?s <urn:p> ?o }")?;
while let Some(batch) = cursor.next_batch()? {
    for row in 0..batch.len() {
        let subject = batch.term(row, 0)?;
        let object = batch.term(row, 1)?;
        // Process this row before requesting more.
    }
}
let stats = cursor.stats();
```

The cursor reads from its own snapshot, so later writes and compactions do not change
the answer. A batch can still resolve its terms after the cursor is closed. Batches
that the application keeps count against the query's memory budget, so drop them once
they are processed. An owned term keeps its query credit. An application that clones
the underlying RDF value pays for its own copy.
`close()` stops the query, and dropping the cursor closes it. A failed pull returns the
error once. Later pulls return no batch, and the cursor's status and stats still show
the failure. `collect()` reads a fresh cursor into memory and refuses a cursor that has
already returned batches.

`BoundedCursor::select` and `BoundedCursor::graph` take over the remaining batches.
`CursorLimits` bounds the number and estimated bytes of live exports. Each projected
slot counts, including repeated terms. `detach_term` copies a single term and
`detach_bytes` copies an encoded buffer under the same limits. Each detached item holds its query memory credit until its last
clone drops. Keeping it after `close` retains neither the snapshot nor the batch.

`pull` returns `Item`, `Full` or `End`. After `Full`, dropping earlier items frees
space to retry the same row. `collect_page` stops at either limit or the end of the
stream. An empty page with an open cursor means earlier items still hold credit.
An oversized row or a read error closes the cursor and returns an error for the
whole page. Use `pull` to keep a successful prefix when a later row fails.

`select_cursor_with(query, &QueryOptions, &CursorOptions)` sets the budgets, the batch
size and the fallback policy. By default a batch aims for 4,096 rows and 1 MiB of IDs.
Operators differ in how much they hold:

| Operators | Behaviour under a cursor |
|---|---|
| Scans, range scans, VALUES, FILTER and BIND without EXISTS, projection, OFFSET, LIMIT and UNION | Run incrementally. |
| Merge joins and eligible OPTIONAL joins | Resume across batches. |
| Hash joins, DISTINCT and eligible aggregates | Keep their build side, seen keys or group state in memory. |
| Sorting and unsupported operators | Read their whole input first. The plan marks where they do. |

An operator that cannot run incrementally falls back to eager execution when its input is
first needed. `FallbackPolicy::RejectMaterialization` refuses such plans when the cursor
opens.

Kept state and terms the query creates count against the budget, and a query that exceeds
the budget fails. If `QueryOptions::spill` holds a `sparkles::spill::Spill` opened on a
local directory, a sort without LIMIT, a grouping, a DISTINCT over unordered input or a
join writes what does not fit to disk instead. The ordinary `query` and `select` calls run
eagerly. Cursors inside a native transaction are not supported.

`graph_cursor` and `graph_cursor_with` return batches of decoded quads for CONSTRUCT
and DESCRIBE. CONSTRUCT reads WHERE solutions incrementally, and the set it uses to drop
duplicate triples counts against the budget. DESCRIBE reads its whole input first, and
the plan shows this. `query_cursor_with` accepts SELECT, ASK and graph queries. ASK
stops at the first matching solution.

`results::write_cursor_solutions` writes JSON, XML, CSV, TSV or native Sparkles JSON
straight from the batches. A writer error can leave partial output, so check the
result it returns. `results::write_cursor_native_json` also writes the native snapshot
metadata.

#### HTTP result delivery

Ordinary HTTP queries default to automatic execution (`execution=auto`). Both `auto`
and `streaming` execute through the cursor executor, including queries with initial
bindings. With `auto`, the response buffers small answers up to 1 MiB before
committing HTTP headers so pre-commit errors return an error status, and switches to
streaming once the body passes 1 MiB. With `execution=streaming`, headers commit at
the first batch:

```sh
curl --fail --get http://localhost:3030/ds/sparql \
  --data-urlencode 'query=SELECT ?s ?o { ?s <urn:p> ?o }' \
  --data-urlencode 'execution=streaming' --data-urlencode 'format=json'
```

A streamed grouping can concatenate a `GROUP_CONCAT` in another order than an ordered
subquery, since SPARQL leaves that order open. Concatenating over an ordered subquery
fixes the order. The UI's result table and its downloads use automatic execution. When
the row limit stops a streamed answer, the table shows the rows it received with an
unknown total, since there may be more.

When a client reads a streamed answer slowly, the query pauses once the bounded output
buffers are full. A disconnect stops the query even while it waits. Three separate limits
apply:

- **`timeout`:** query execution time only, excluding time spent waiting for the client.
- **`--stream-idle-timeout` (60 seconds):** how long ready response data, or the final end, remains unread. Pauses while the engine has no ready output.
- **`--stream-transfer-timeout` (unset):** total transfer duration from response start, including computation and waiting, without resetting on progress.

A stream that keeps progressing has no total time limit by default. Progress means that
the next layer accepted a nonempty uncompressed chunk, which does not prove that the
remote client received it. Both stream settings accept finite positive seconds.
`SPARKLES_STREAM_IDLE_TIMEOUT` and `SPARKLES_STREAM_TRANSFER_TIMEOUT` set them through the
environment, and command-line flags win.

These limits cover queries, finite Graph Store exports, diffs and changes responses. They
do not alter SSE or the timeouts of inbound request bodies. When a limit expires, the
server aborts the body and asks the producer to stop. The producer keeps its memory grant
and its share of query concurrency until its work stops.

An error after the response has started aborts the transfer, although the status was
already `200`. In a line format such as TSV or N-Triples, the rows before the cut can be
well formed, so only a transfer that finishes successfully is a complete answer.
`curl --fail` does not catch this case, but curl exits with an error for a transfer that
ends early. The Rust client, the CLI, the TypeScript client and the UI report a cut-off
transfer as an error.

With `send=N`, the native metadata reports `stopped` and an unknown total when the cursor
stops after the first N rows. [API.md](API.md#applicationx-sparklesjson-ui-result-format)
describes the metadata and plan fields.

#### CLI and Rust execution modes

`sparkles query` accepts `--execution eager`, `streaming` or `auto` locally and with
`--server` (remote queries inherit the server default). Local queries default to
automatic execution unless the consumer requires a complete answer or a plan; the default
`text` table buffers to measure column widths, whereas streamed `text` prints TSV. A
local streaming `--timeout` includes time blocked on a slow pipe.

In Rust, `Dataset::query_execution_with` selects a mode (`Dataset::query_execution` uses
`ExecutionMode::Auto`), while `Dataset::query` and `Dataset::query_with` always collect
eagerly. Applications serving their own consumers can describe each one with
`sparkles::sparql::Consumer` and call `sparkles::sparql::choose_execution`.

#### Cursor lifetime by language

| Binding | Choose execution | When reading stops |
|---|---|---|
| [Python](#datasets-loading-and-queries) | `Dataset.select_cursor` and `Dataset.graph_cursor` return cursors. `query` and `select` collect their answers. | Use a context manager or call `close()`. After iteration or serialization fails, `next()` raises `InvalidInputError`. |
| [Node.js](#javascript-and-typescript) | `query`, `select`, `construct` and `queryToStream` default to automatic execution. Transaction queries run eagerly. | A stream can fail during consumption and has no `size`. Break out of iteration or close it explicitly. |
| [Jena](#jena-queries-and-updates) | SELECT normally streams batches. Write transactions run eagerly. | Close result sets and iterators early if needed. Reads after the transaction ends throw `JenaTransactionException`. |

Python cursors expose stats and support `serialize()` with Ctrl-C handling.
Iteration decodes up to 255 rows ahead, capped at about 1 MiB of text while retaining
each row's originating query credit until handoff. A failed cursor reports `failed`.

Node.js accepts `'auto'`, `'streaming'` and `'eager'` outside transactions.
For Jena, set `Sparkles.STREAMING_EXECUTION` to `false` for eager results
or `true` to request streaming. Handle `QueryCancelledException` and other
query errors from `hasNext()`.

### Registered scalar functions

Rust applications can register scalar functions by absolute IRI for one query. Build
an immutable registry and pass it through `QueryOptions::extensions`. Two registries
may implement the same IRI differently. A running result keeps its registry alive even
after the application drops its own reference.

```rust
use oxrdf::Term;
use sparkles::Dataset;
use sparkles::sparql::QueryOptions;
use sparkles::sparql::extensions::{
    ExtensionRegistry, ScalarContext, ScalarDescriptor, Volatility,
};

let ds = Dataset::memory();
let mut registry = ExtensionRegistry::builder();
let mut identity = ScalarDescriptor::new(
    "urn:app:identity",
    1..=1,
    |ctx: &ScalarContext<'_>, args: &[Term]| {
        ctx.check()?;
        Ok(args[0].clone())
    },
)?;
identity.volatility = Volatility::Immutable;
registry.register_scalar(identity)?;
let options = QueryOptions {
    extensions: Some(registry.build()),
    ..ds.query_options()
};
let result = ds.query_with(
    "SELECT (<urn:app:identity>(\"hello\") AS ?value) WHERE {}",
    &options,
)?;
```

A callback receives owned RDF terms and a context that checks cancellation, deadline and
memory budget. Return `ScalarError::Expression` for data errors (treated as SPARQL
expression errors); any other error aborts the query and prevents an enclosing write
transaction from committing even if the caller catches it. Callbacks cannot run nested
queries or writes on the same dataset or its branches.

Callbacks are trusted code and must poll cancellation during long work. The engine makes
no guarantee about batch sizing across releases or optimizer settings, so callbacks
observing shared state (such as a local SERVICE target or work hook) may see batch sizes
change.

The default volatility is `Volatile`. Queries that call registered functions skip the
result cache. A computed target such as `fn:apply(?f, ?x)` also reaches registered
functions.

A closure receives one row of arguments per call. A type that implements
`ScalarFunction` can override `call_batch`, which receives up to 1024 rows in input order
and returns one result per row. The engine fills those batches for calls that every row
reaches in a projection, BIND, FILTER, group key or the argument of a built-in aggregate.
Other calls, such as one in a later arm of `IF`, receive single rows. Batches use more memory,
and the batches of one call run in sequence. Override `batch_rows` to return 1 for a
function that gains nothing from batches, so that its calls can use the worker pool.

Java applications can register functions as [the JVM section](#java-query-functions)
describes. Python and Node.js applications cannot.

### Registered aggregates

Rust applications can register an aggregate by absolute IRI in the same per-query
registry. Each group gets its own accumulator. A query calls a registered aggregate
with the explicit `AGG` keyword, so parsing and preparing a query do not depend on the
registry that is supplied when it runs:

```rust
use oxrdf::{Literal, Term};
use sparkles::{Dataset, sparql::QueryOptions};
use sparkles::sparql::extensions::{
    AggregateAccumulator, AggregateContext, AggregateDescriptor,
    ExtensionRegistry, ScalarError, ScalarResult,
};

struct CountValues(i64);
impl AggregateAccumulator for CountValues {
    fn add(&mut self, ctx: &AggregateContext<'_>, _: &Term)
        -> Result<(), ScalarError>
    {
        ctx.check()?;
        self.0 += 1;
        Ok(())
    }
    fn finish(&mut self, _: &AggregateContext<'_>) -> ScalarResult {
        Ok(Literal::from(self.0).into())
    }
}

let ds = Dataset::memory();
let mut registry = ExtensionRegistry::builder();
registry.register_aggregate(AggregateDescriptor::new(
    "urn:app:count-values", 1,
    |_: &AggregateContext<'_>| {
        Ok(Box::new(CountValues(0)) as Box<dyn AggregateAccumulator>)
    },
)?)?;
let options = QueryOptions {
    extensions: Some(registry.build()),
    ..ds.query_options()
};
let result = ds.query_with(
    "SELECT (AGG <urn:app:count-values>(DISTINCT ?v) AS ?count) \
     WHERE { VALUES ?v { 1 2 2 } }",
    &options,
)?;
```

`AggregateDescriptor::new` sets the aggregate's arity (0 to 128), called as `AGG <iri>()`
or `AGG <iri>(?x, ?y)`; mismatched argument counts fail during planning. Zero- and
multi-argument accumulators implement `add_row` (and optionally `add_rows` for batches of
up to 1,024 solutions from a group), while single-argument accumulators use `add` and
`add_batch`. Implement `settle` when deferred work or cleanup can fail, as it runs
instead of `finish` after a later argument error.

`DISTINCT` deduplicates argument tuples and requires at least one argument. Empty input
produces one finished accumulator without `GROUP BY` and none with `GROUP BY`, while an
unbound argument or expression error leaves the group unbound. Values arrive in input
order under both execution modes; streaming cursors read or sort by group key and buffer
only the active group plus at most one extra batch.

Call `context.retain(bytes)` before an accumulator keeps more state. The engine
releases those bytes when the accumulator is destroyed. Cancellation, execution errors,
protocol errors and failing destructors abort the query, and the transaction it belongs
to does not commit partially. Aggregates follow the same rules as scalar callbacks for
nested access to the dataset and for living no longer than the query.

Registration cannot override built-in scalar or aggregate IRIs. Parallel partial
aggregation is not supported.

### Registered property functions

Rust applications can register a fixed predicate IRI that turns each input solution
into zero or more solutions. The per-query registry declares the shape of the subject
and object arguments, which inputs are required and which outputs the function may
bind. A shape is either one RDF term or a bounded RDF list written in the query. The two
sides take at most 128 arguments in total.

The example below emits a descending sequence from each bound count:

```rust
use oxrdf::{Literal, Term};
use sparkles::{Dataset, sparql::QueryOptions};
use sparkles::sparql::extensions::{ArgumentShape, ExtensionRegistry, PropertyContext,
    PropertyDescriptor, PropertyFunction, PropertyInput, PropertyPosition, PropertyRow,
    PropertyStream, ScalarError};

struct Sequence;
struct Remaining(u64);
impl PropertyFunction for Sequence {
    fn open<'query>(&self, context: PropertyContext<'query>, input: PropertyInput)
        -> Result<Box<dyn PropertyStream + 'query>, ScalarError>
    {
        context.check()?;
        let Some(Term::Literal(count)) = &input.subject[0] else {
            return Err(ScalarError::Expression);
        };
        let count = count.value().parse().map_err(|_| ScalarError::Expression)?;
        context.retain(64)?;
        Ok(Box::new(Remaining(count)))
    }
}
impl PropertyStream for Remaining {
    fn next(&mut self, context: &PropertyContext<'_>)
        -> Result<Option<PropertyRow>, ScalarError>
    {
        context.check()?;
        if self.0 == 0 { return Ok(None); }
        let value = self.0;
        self.0 -= 1;
        Ok(Some(PropertyRow { subject: vec![None],
            object: vec![Some(Literal::from(value).into())] }))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ds = Dataset::memory();
    let mut registry = ExtensionRegistry::builder();
    registry.register_property(PropertyDescriptor::new(
        "urn:app:sequence", ArgumentShape::Term, ArgumentShape::Term,
        vec![PropertyPosition::Subject(0)], vec![PropertyPosition::Object(0)], Sequence,
    )?)?;
    let options = QueryOptions { extensions: Some(registry.build()),
        max_rows_produced: Some(10_000), ..ds.query_options() };
    let result = ds.query_with(
        "SELECT ?n WHERE { VALUES ?count { 2 0 } ?count <urn:app:sequence> ?n } ORDER BY ?n",
        &options,
    )?;
    assert_eq!(result.rows(), vec![
        vec![Some(Literal::from(1u64).into())],
        vec![Some(Literal::from(2u64).into())],
    ]);
    Ok(())
}
```

The callback runs only for a fixed registered predicate in a basic graph pattern.
Variable predicates and property paths still match RDF data as usual. Within a group,
the engine plans the ordinary triple patterns first and then adds the callbacks in the
order their inputs require. Planning fails when a required input is missing or when
callbacks depend on each other in a cycle. When an input variable can be bound in the
group but is unbound in a particular row, the callback is not called for that row. Each
duplicate input solution opens its own stream, and duplicate output rows are kept.

`None` in an output slot leaves that binding as it was. A returned value for a
variable that is already bound must match it, and only the declared output positions
may bind new values. When a call returns `ScalarError::Expression`, all the rows it had
produced are discarded. Execution errors, invalid outputs, panics, cancellation,
exceeded budgets and failing destructors abort the query, and an update that contains
it does not commit partially. Streams run synchronously, one after another, and the
results are fully built before the query returns.

A streaming cursor collects a function's whole input before its first call, because a
LIMIT above it could otherwise skip input rows whose calls have effects the function
relies on. Set `prefix_output` on the descriptor when the rows for a prefix of the input
are a prefix of the rows for all of it and nothing depends on how much input the
function saw. The cursor then calls the function a batch of input at a time, so a LIMIT
stops its input early. Each batch has its own context, so a blank node that a call
received in one batch cannot be returned by a call in another.

`context.view().scan(subject, predicate, object)` returns a read-only SPO cursor over the
active graph scoped to the caller's grants, yielding at most 1,024 triples and 1 MiB per
`next_batch()`. Contexts, cursors and batches borrow the query and cannot outlive it.
Every visited permitted triple counts toward the shared work budget (including duplicates
collapsed by merged graphs), while skipped unreadable triples check cancellation and
deadlines without leaking counts.

Charge temporary buffers with `context.charge(bytes)`, reserve retained state with
`context.retain(bytes)`, and poll cancellation inside long callback loops. Parsing a
composite literal adds a conservative memory estimate that can still exceed a tight query
budget.

RDFS on read calls a registered function only where the query writes it
([API.md](API.md#rdfs-on-read)). A schema that declares the predicate a subproperty of
another, or gives it a domain or range, adds no call, and the seeds of query-time
reasoning are not read through one. An OWL 2 QL ontology that relates the predicate to
another property can still add a call. A callback
reached from a query that was not prepared for it fails that query with an error.

The default volatility is `Volatile`. Queries that call registered callbacks skip the
result cache and any optimization that would move a callback to another place in the
plan. OPTIONAL and LATERAL still call the function once per input row. EXISTS is still
planned when it runs, so a missing required input fails only when the query enters that
EXISTS. Property function IRIs are registered separately from scalar function and
aggregate IRIs. Property functions written in other languages and batching their calls
across rows are not supported.

### Dataset administration

A dataset's administration goes through handles that `Dataset` returns. Each handle is
cheap to clone and can move to another thread. Settings have `get`, `set` and `reset`,
and long-running calls take a `sparkles::task::Control`, which carries a cancel flag, a
progress callback and a deadline.

```rust
use sparkles::history::{At, SnapshotOptions};
use sparkles::reasoning::rdfs::NewSchema;
use sparkles::task::{Control, Progress};

let (snap, _created) = ds.snapshots().create("before", &At::Head, &SnapshotOptions::default())?;
let diff = ds.history().diff(&At::Snapshot("before".into()), &At::Head, &Default::default())?;
ds.settings().quota().set(2 << 30)?;               // reset() returns to the default
ds.indexes().vector().list();                      // also text() and geo()
ds.queries().run("by-author", &params, &Default::default())?;
ds.reasoning().rdfs().set(NewSchema::Graph("http://ex.org/schema".into()))?;
ds.reasoning().run(&Default::default())?;          // materialize RDFS (feature reasoning)
let report = ds.schema().report(&Default::default())?;   // classes(), predicates(), summary()
let stats = ds.stats(&Default::default())?;        // the counts of GET /$/stats/{ds}
let ctl = Control { progress: Progress::new(|f, msg| eprintln!("{f:.2} {msg}")), ..Control::none() };
ds.compact_with(&Default::default(), &ctl)?;
```

The handles that need another crate sit behind the `sparkles` crate's Cargo features.
`reasoning`, `shacl`, `shex`, `graphql`, `backup` and `fmt` turn on the reasoner's
calls, the validators, the GraphQL configuration, `ds.backups(&repo)` with
`sparkles::backup`, and `sparkles::fmt`. The feature `full` turns on what the server
has. The default is empty. `ds.backups(&repo).create_with` captures a consistent state,
including its reasoning record and validation configuration, and uploads it to the
repository. `Catalog::restore` downloads and verifies a backup, then registers a new
dataset or replaces a persistent dataset that the catalog manages. If a replacement
fails, the original database is reopened. An in-place restore has to close the store,
so release every handle to the dataset and its branches first.

`sparkles::terms` checks IRIs and language tags, and `sparkles::io::check_data` finds
the first syntax error of RDF data, as the server's validators do.

A catalog uses the same `config.json`, `databases/`, `backups/` and `backup/` layout
as the server. `Catalog::open` takes an exclusive `catalog.lock` before it recovers or
opens any store, and a second opener gets `Error::Locked { path, pid }`. Clones of a
catalog handle share the lock. Keep data directories on a local disk.
`Catalog::inspect` reads the registry without locking it or opening databases, so it
can list a running server's persistent datasets. It reports a nil UUID for memory
datasets, because their identity is not stored.

```rust
use sparkles::Catalog;
use sparkles::catalog::{Attach, CloneRequest, CreateDataset};
use sparkles::task::Control;

let catalog = Catalog::open("server-data", Default::default())?;
let ds = catalog.create("wiki", &CreateDataset::default())?;
ds.update("INSERT DATA { <urn:page> <urn:title> \"Home\" }")?;
let info = catalog.info("wiki").unwrap();
assert_eq!(catalog.get_by_id(info.id).unwrap().dataset_id(), ds.dataset_id());
let sandbox = catalog.clone_dataset("wiki", "sandbox", &CloneRequest::default(), &Control::none())?;
catalog.attach("scratch", Attach::Memory)?;       // omitted from config.json
let branches = ds.branches()?;                    // branches belong to their dataset
ds.create_branch("dev", &Default::default())?;
let dev = ds.branch("dev")?;
drop((ds, sandbox, dev));                         // release handles before a rename
let renamed = catalog.rename("wiki", "pages")?;  // UUID and commit IRIs stay valid
```

`Catalog::memory` has no registry directory and holds only memory or attached datasets.
`attach` opens an external directory or a temporary memory dataset without registering
it on disk. A reservation holds a target name during a clone or restore and releases
it when dropped. A dataset name has 1 to 64 ASCII letters, digits, `_`, `-` and `.`. It
cannot start with `.` and cannot be `ui` or `$`. Renaming a persistent dataset fails
while handles to it are open. Otherwise the rename closes the store, moves its
directory and updates the registry.

A catalog shares one block cache, result cache, SERVICE cache and history cache among the
datasets it opens, so its memory does not grow with their number. The cache options of its
`StoreOptions` set the sizes. `CatalogOptions::memory` can size them separately
(`CatalogCaches::Sizes`) or give each dataset its own (`CatalogCaches::PerDataset`). A
dataset opened on its own keeps its own caches.

`MemoryOptions::pool_bytes` adds a query memory pool, which limits the estimated bytes
that all the catalog's queries and updates hold together. There is no pool by default. A
query that the pool cannot cover fails with `BudgetKind::ServerMemory`, and nothing
queues. Python takes `total_query_memory_bytes` in `Catalog(...)` and
`Catalog.memory(...)`, and Node.js takes `totalQueryMemoryBytes` in the catalog options.
The JVM bindings do not expose the pool.

An eager result keeps its share of the pool until it is dropped or collected, so a program
that holds many results should release them when it is done. A SELECT or ASK result keeps
the estimate of its own rows, and a CONSTRUCT or DESCRIBE result keeps its query's peak
estimate.

With the feature `backup`, `catalog.repositories()` manages `backup/repositories.json`.
Its `list`, `get`, `add`, `update`, `remove` and `open` calls share the configuration
and the opened repositories. `with_fixed` adds read-only entries defined by the
operator to the same set of names. `catalog.run_policy` backs up the datasets that a
`PolicyConfig` selects and applies retention. `catalog.apply_retention` with
`dry_run: true` lists what it would delete. The embedding application decides when to
call these operations.

The [binding reference](../crates/sparkles/bindings.toml) lists the Python, JVM and
Node.js names for each supported [library operation](specs/P06-library-admin-api.md).

`Dataset::store()` and the `store`, `index` and `builder` modules give lower-level
access: ids, snapshots, raw index scans and the bulk `Builder`. `mise run doc` builds
the API documentation of the library crates.

A stopped server's catalog can also be managed with the dataset CLI:

```sh
sparkles dataset list --data-dir server-data
sparkles dataset create wiki --data-dir server-data
sparkles dataset clone wiki sandbox --data-dir server-data --at snapshot:before
sparkles dataset rename sandbox review --data-dir server-data
sparkles dataset delete review --data-dir server-data
sparkles dataset list --server http://localhost:3030 --format json
```

Every dataset command also accepts `--server` for a running server and uses the saved
login or `SPARKLES_TOKEN`. Remote clones wait for the clone task. Renames preserve the
dataset identity and require server administration. They refuse live requests,
reservations, and grants or active token scopes covering the old or new name, with the
grants named in the error. `--data-dir` takes the catalog lock and requires a stopped
server. A delete leaves alone a copy that `sparkles dataset migrate --keep-old` kept in
`databases/.pre-migrate-<version>-<name>`, which must be removed by hand once it is no
longer needed.

### Library errors

Every call of the Rust library that can fail returns `sparkles::Error`, and
`Error::code()` gives a stable kebab-case name alongside canonical
`sparkles::error_class::ErrorCategory` classification. The server answers an
`Error` with the HTTP status in the last column. The table lists the codes of the
engine's own errors. The Python, JVM and Node.js bindings map `ErrorCategory` to their own
exception and error classes, so a program that uses a
binding follows that binding's error documentation instead of this table.

| Code | Meaning | HTTP status |
|---|---|---|
| `io` | An operating system I/O failure. | 500 |
| `locked` | The directory is open in another opener, as `Error::Locked { path, pid }`. | 409 |
| `sparql-syntax` | A SPARQL query or update that does not parse. | 400 |
| `rdf-parse` | RDF data that does not parse. | 400 |
| `timeout` | A request ran past its time limit. | 408 |
| `cancelled` | A request was cancelled. | 503 |
| `budget-exceeded` | A request passed a budget. The status is 413 for decompressed bytes, 503 when the server's query memory is in use and a retry can succeed, and 507 otherwise. | 413, 503 or 507 |
| `unsupported` | A feature this build or dataset lacks. | 501 |
| `invalid` | A refused argument or request. | 400 |
| `corrupt` | An index or other stored file failed a check. | 500 |
| `service` | A `SERVICE` call to a remote endpoint failed. | 502 |
| `poisoned` | A write-ahead log or generation write failed, so later writes are refused until the store is reopened. | 503 |
| `text-unavailable` | The full-text index is stale or rebuilding for the queried snapshot. | 503 |
| `not-found` | A commit, snapshot or other named thing does not exist. | 404 |
| `history-gone` | A commit existed but its data is no longer kept. | 410 |
| `history-unsupported` | A past-state read that this dataset or feature cannot serve. | 501 |
| `conflict` | The request conflicts with the current state, such as a name in use. | 409 |
| `rejected` | Write-time validation rejected the commit and nothing was written. | 422 |
| `guard-missing` | The dataset needs a write guard that this process has not installed. | 501 |
| `not-permitted` | The caller lacks a permission such as outbound `SERVICE` or `LOAD`. | 403 |
| `storage-full` | The commit would leave too little free disk space or grow an in-memory store past its limit. | 507 |
| `precondition-failed` | A write's precondition did not hold. | 412 |
| `writer-busy` | A write that asked not to wait would have had to wait. It can be retried. | 503 |
| `dry-run` | A dry run stopped where the write would have committed. `preview::catch` turns it into a result. | 500 |
| `patch` | An RDF Patch that cannot be read or applied. | 400, or 412 when `prev` is not the head |

Three variants carry a code of their own instead. A branch error uses a code such as
`no-such-branch` or `invalid-branch`, and its status is 400, 403, 404, 409, 410 or 501
according to its kind. A managed-graph error is `profile-managed-graph` or
`unsupported-profile` with status 409, or `managed-unavailable` with status 503. A
component error, from a backup repository, the reasoner, the GraphQL adapter or the views
runtime, keeps the component's own code. The server gives it status 500, except for the views
runtime, which has its own statuses, and the reasoner's `reasoning-budget` and
`reasoning-rules`, which are 422. A program that wants the details can downcast its
`source`.

## Python

[HTTP datasets](#python-http-datasets) · [Async cursors](#async-datasets-and-cursors) · [Loading](#datasets-loading-and-queries) · [Arrow](#arrow-export) · [Terms](#terms) · [Transactions](#quads-and-transactions) · [Catalog](#catalog-and-administration-handles) · [History](#history-snapshots-and-clones) · [Indexes](#search-indexes-and-write-time-validation) · [Query builder](#query-builder) · [rdflib](#rdflib) · [Errors](#errors-and-threads)

The `sparkles` Python package embeds the same engine. It is built from
`crates/sparkles-py` with PyO3 and maturin into an abi3 wheel, which works on CPython
3.10 and later. The release workflow builds wheels for manylinux 2.28, musllinux
1.2 and Windows on x64 and arm64, and for Apple Silicon macOS. It also builds a
source distribution. The package is not on PyPI. These commands build and
install it from the repository.

```sh
mise run py:build                                  # target/wheels/sparkles_db-*.whl
pip install target/wheels/sparkles_db-*.whl
pip install ./crates/sparkles-py                   # or build from source with pip (needs Rust)
mise run py:sdist                                  # the source distribution
nix build .#sparkles-py                            # or the flake's package for nixpkgs' Python
```

The API stubs for the [Python bindings](specs/P01-python-bindings.md) are in
`crates/sparkles-py/python/sparkles/_sparkles.pyi`. Editors and type checkers use
these signatures.

### Python HTTP datasets

`sparkles.http.Dataset` and `sparkles.http.AsyncDataset` use the server base URL,
dataset name and optional `branch`. A bearer `token` requires HTTPS outside
loopback. The [notebook](../crates/sparkles-py/examples/http.ipynb) runs the same
query locally and over HTTP. It reads the server address from `SPARKLES_URL`
and enables writes only with `SPARKLES_EXAMPLE_WRITE=1`. Set `SPARKLES_EXAMPLE_LIMIT=1`
to exercise a query that exceeds the server's row budget.

```python
from sparkles.http import Dataset, QueryOptions

with Dataset("http://127.0.0.1:3030", "demo") as remote:
    caps = remote.capabilities()
    options = QueryOptions(streaming="execution" in caps.query_options)
    with remote.select("SELECT ?s { ?s ?p ?o }", options=options) as rows:
        print(next(rows, None))
    if caps.update_preview:
        preview = remote.preview_update("INSERT DATA { <urn:s> <urn:p> 1 }")
        print(preview.head, preview.outcome)
```

Async calls take the same arguments. Use `async with await remote.select(query) as rows`
and `async for row in rows` for incremental results. Early exit closes the response
on context exit. A broken stream raises during iteration, even after earlier rows
were delivered. The server's OpenAPI document determines which query options and
preview requests the client can send. `preview_upload` requires the server to
advertise both the dry-run parameter and header. Dataset administration uses
the owning dataset. Unsupported options raise `UnsupportedError`.

`update` and `upload` request verified receipts. Uploads take a byte string and
an optional filename whose extension selects the RDF format. Clients never follow
redirects. A missing or contradictory receipt raises `UnknownWriteOutcome`.
Check the branch history before issuing another write. Retries default to zero.
A positive `write_retries` permits replay only after an explicit retryable refusal
with a bounded `Retry-After` delay. Quota changes are always sent at most once.
The [generator](../crates/sparkles-py/generate_http.py) derives the routes from
OpenAPI and emits both interfaces from the same operation signatures.

### Async datasets and cursors

`sparkles.aio` provides awaited queries, updates, bounded cursors and transactions.
The constructor opens the native dataset on its first awaited operation or async
context entry. It takes the same `path`, `union_default_graph` and `group_commit`
options as the synchronous constructor.

```python
import asyncio
from sparkles import aio

async def main():
    async with aio.Dataset("mydb") as ds:
        async with ds.transaction(timeout=5) as tx:
            await tx.update("INSERT DATA { <urn:alice> <urn:name> 'Alice' }")
        async with (await ds.select_cursor(
            "SELECT ?s ?name { ?s <urn:name> ?name }",
            batch_rows=256, batch_bytes=1 << 20, timeout=5,
        )) as cursor:
            async for row in cursor:
                print(row["s"], row["name"])

asyncio.run(main())
```

`query`, `select`, `ask` and `update` retain the synchronous API's query options,
native terms and result types. Timeouts are in seconds and include time waiting for
dispatch. `select_cursor` and `graph_cursor` fetch one bounded batch at a time.
Their `stats`, `plan` and `aclose` methods are awaited, and SELECT cursor variables
remain `Variable` objects. The async signatures are in
`crates/sparkles-py/python/sparkles/aio.pyi`.

`await ds.quad_cursor(predicate=p)` scans a pattern and
`await ds.probe_cursor(quads)` tests membership in input order. Each captures
one snapshot when opened. The worker consumes the probe iterable incrementally.
`batch_rows` and `batch_bytes` bound each delivery by count and estimated decoded
size. One oversized item can travel alone, and the worker can hold one more quad
for the next batch. `quads_for_pattern` and `contains_all` collect lists.

`await cursor.serialize()` consumes a fresh SELECT or graph cursor. After iteration
starts, `await cursor.serialize(partial=True)` writes the remaining rows, including
the unread portion of the current batch. It uses the original execution and closes
the cursor. The [administration types](../crates/sparkles-py/python/sparkles/administration.py)
describe cursor plans and statistics, explanations, schema reports, history and
settings. These results retain their native dictionary keys.

Use async context management or `await cursor.aclose()` when stopping early. A bare
`async for` followed by `break` does not immediately close its cursor. Transactions
commit on normal context exit and roll back on an exception while still open.
`await ds.aclose()` stops in-flight dataset work and rejects new calls. Idle retained
cursors and transactions keep their captured state and worker lease until they end,
so close those handles before reopening a persistent directory.

Each dataset uses one worker for native submissions, and each async handle belongs to
one event loop. Separate async datasets can run concurrently. Task cancellation sets
an owned native cancellation flag and awaits execution and cleanup before propagating
`asyncio.CancelledError`. A caller-supplied `CancelToken` stays unchanged. When a direct
update or commit has already succeeded, its successful result is returned even if task
cancellation races its acknowledgement. Other native errors keep their existing classes
and fields.

The worker consumes file iterables for `await ds.load_files(paths)` and applies
RDF Patch with `await ds.apply_patch(patch)`. Both use the same format checks as
the synchronous API. If an old dataset requires migration, dump it with the
writer release and load the dump into a new dataset. An unsupported dataset
fails to open before any bulk write starts.

`sparkles.aio` provides full `Dataset` handle parity across all 26 handles (including
`graph`, `forms`, `agent_memory`, `evidence`, `ontology`, `jobs`, `gate`, `views`,
`graphql`, stored queries, mappings, projections and algorithms).
`await ds.algorithms.stats(request, at="snapshot:base")` reads a named snapshot.
`await tx.algorithm_stats(request)` sees pending edits inside a transaction.
The synchronous calls take the same arguments. A transaction fixes its own
view, so only the dataset call accepts `at`. A historical read that would
wait on the caller's own transaction raises `ConflictError`. The memory
limit covers both snapshot reconstruction and the algorithm.

`await ds.clone_to_memory()` returns an independent async dataset. Close it
separately, even after closing the source. For backups, open a named dataset
with `async with await aio.Dataset.from_catalog(catalog, "books") as ds`.
Keep the synchronous catalog open for the duration. Closing this async handle
leaves other catalog handles usable. With an open `BackupRepository`,
`await ds.backups(repository).create("first")` saves the dataset and
`await ds.backups(repository).verify("first")` checks the backup.

### Datasets, loading and queries

Open an in-memory or persistent dataset, load RDF or tabular files, and run SPARQL queries, updates and patches in Python.

```python
from sparkles import Dataset, Literal, NamedNode, Quad, Triple, Variable

ds = Dataset()                                     # in memory
ds = Dataset("mydb")                               # a database directory, locked while open
ds.load(path="data.ttl.gz")                        # format and compression from the name
ds.load(text, "turtle", to_graph="http://ex.org/g")
ds.load(open("data.nq.zst", "rb"), "nq")           # read as it is parsed, in one commit
ds.load(path="data.trix")                          # Jena's TriX, RDF Thrift, RDF Protobuf, RDF/JSON
ds.load(path="people.csv", base_iri="http://ex.org/p/", key="id")   # a CSV or TSV table
ds.load(path="people.csv", template="link.rq", lookup=True)   # the template reads the dataset
ds.dump("dump.rt.gz")                              # RDF Thrift, gzipped

rows = ds.query("""
    PREFIX foaf: <http://xmlns.com/foaf/0.1/>
    SELECT ?person ?name WHERE { ?person foaf:name ?name } ORDER BY ?name""")
print(rows.variables)                              # [Variable('person'), Variable('name')]
for row in rows:
    print(row["name"], row[0], row.as_dict())      # by name, by position, as a dict
    person, name = row                             # a row is also a tuple of terms

ds.ask("ASK { ?s ?p ?o }")                         # True or False
for t in ds.construct("CONSTRUCT WHERE { ?s ?p ?o }"):
    print(t.subject, t.predicate, t.object)
ds.update("INSERT DATA { <http://ex.org/a> <http://ex.org/p> 1 }").inserted   # 1
ds.apply_patch(open("changes.rdfp").read()).commit   # an RDF Patch in one commit
ds.apply_patch(open("changes.trp", "rb").read(), binary=True)   # the RDF Thrift form

ds.select(query).serialize("results.srj")          # SPARQL results: json, xml, csv or tsv
ds.construct(query).serialize(format="turtle")     # bytes of Turtle
```

`query` returns a `QuerySolutions` for SELECT, a `bool` for ASK and a `QueryTriples` for
CONSTRUCT and DESCRIBE. `select`, `ask` and `construct` check the query form and raise
`InvalidInputError` on another one. The query methods take these keyword arguments:

* `bindings` pre-binds variables, as in `bindings={"s": NamedNode("http://ex.org/a")}`.
* `default_graph` and `named_graphs` replace the query's dataset, like the SPARQL
  protocol's `default-graph-uri` and `named-graph-uri`.
* `include_inferred=True` adds the reasoner's inferences to the default graph. RDFS on
  read applies whenever the dataset has it set, as on the server.
* `prefixes` declares prefixes, `base_iri` sets the base, and `timeout` is in seconds.
* `max_rows`, `max_memory_bytes` and `max_rows_produced` are budgets. A query past one
  raises `BudgetExceededError`.
* `cancel` takes a `CancelToken`, and `at` reads a past state (see below).
* `describe` changes how DESCRIBE describes a resource for this query. It takes a mode
  (`"cbd"`, `"scbd"` or `"outgoing"`) or a dict of `mode`, `labels`, `reifiers`,
  `max_triples` and `max_depth`, where `None` removes a limit. The options apply over the
  dataset's setting ([DESCRIBE modes](#describe-modes)). A transaction's `query` takes
  it too.

`update` takes the same `timeout`, budgets and `cancel`. `apply_patch` applies an RDF
Patch from a `str` or `bytes` as the server's patch endpoint does, and returns a
`PatchStats` with the commit and the counts of the rows that took effect. A row is `None` at an unbound
variable, and `row.get("name", default)` returns the default instead.
`QuerySolutions.serialize` must come before the rows are iterated, and it consumes them.

Remote `SERVICE` is off by default. A disabled call raises `ServiceError`, even with
`SILENT`. A query can enable federation for one request and limit it to a trusted host.

```python
rows = ds.query(
    "SELECT ?name { SERVICE <https://data.example.org/sparql> { <urn:alice> <urn:name> ?name } }",
    allow_service=True,
    service_allowlist=["data.example.org"],
)
```

`Dataset`, `Dataset.memory`, `Dataset.open` and `aio.Dataset` take the same options as
defaults for queries, including prepared reads, cursors and transactions. On
`Dataset.query` and `Transaction.query`, omitted options and `None` inherit the defaults.
An explicit list may narrow the dataset's list to a subset of its entries.
These settings leave updates and `LOAD` unchanged.

Without an allowlist, an enabled query can contact any public HTTP or HTTPS destination.
`service_allowlist` takes host names, subdomain patterns such as `*.example.org` and
literal IP addresses, without schemes, ports, paths or CIDR ranges. An empty list
disables remote calls. A literal matches only that address in a URL. Loopback and private
addresses require `allow_private_service=True` even when listed. Link-local addresses
remain blocked. The [outbound policy](#outbound-requests-service-and-load) checks DNS
answers and redirects. A blocked destination raises `PermissionDeniedError`, even with
`SILENT`. A remote failure raises `ServiceError` unless `SILENT` preserves the input row.

`RdfFormat` names oxrdfio's syntaxes and Jena's TriX (`RdfFormat.TRIX`), RDF Thrift
(`RDF_THRIFT`), RDF Protobuf (`RDF_PROTOBUF`) and RDF/JSON (`RDF_JSON`). `load`, `dump`,
`parse` and `serialize` take all of them, by name, extension or media type as well.
An input in one of Jena's syntaxes streams through the engine's reader on a thread of
its own. `parse` takes the quads as the reader finds them. `load` passes a path, bytes
or a file object to the loader, which reads these syntaxes as it reads the W3C ones and
writes no temporary copy. The reader of RDF/JSON reads its whole document first. RDF/JSON holds one
graph, so `dump` writes the default graph, or `from_graph`.

`load` reads a CSV or TSV table when the format is `"csv"` or `"tsv"`, or the path ends
in `.csv`, `.tsv` or `.tab`, before any compression extension. The table is mapped as
`sparkles load` maps it ([Loading CSV and TSV](#loading-csv-and-tsv)). `base_iri` is the
default mapping's namespace and `key` names the column of each row's subject. `mapping`
names a CSVW metadata file, and `template` a SPARQL CONSTRUCT query run for each row. A
`-metadata.json` file next to the table is used when none of them is given. Warnings of
the conversion are Python warnings.

`Dataset.run_mapping` runs an R2RML, RML or YARRRML mapping text and loads its quads in
one commit, and `Dataset.mappings` stores mappings and runs them by name. `sources` maps
the names a mapping gives its files to paths, `directory` resolves the other names, and
`connections` maps connection names to `sqlite:PATH` URLs. The wheel is built without
SQLite and Parquet sources, so these read CSV, TSV, JSON and JSON Lines
([Mappings](#mappings-r2rml-rml-and-yarrrml)).

```python
ds.run_mapping(open("people.yml").read(), directory="data")
ds.mappings.put("people", open("people.yml").read(), description="People")
ds.mappings.run("people", sources={"people.csv": "data/people.csv"}, replace=True)
```

`sparkles.parse` parses as it reads, from a path, bytes or a file object, so the first
quads come before the input has been read to the end. A syntax error is raised by the
iteration, after the quads that came before it.

`Dataset.load` and `Dataset.replace` read a file object once, as it arrives, in every
syntax. In automatic and streaming mode they never copy it to a temporary file. The
compression is detected from the first bytes. Each read asks the file object for at most
64 KiB, or 64 Ki characters of a text-mode file, whose text is encoded as UTF-8.

- **`load` into an empty dataset:** commits in one transaction if decompressed input ends within 8 MiB, otherwise uses the parallel bulk loader.
- **`load` into a non-empty dataset:** commits in one transaction because the total size is unknown before reading.
- **`replace`:** runs from memory up to about 20 MB of decompressed data, otherwise uses bounded bulk replacement.

A path uses the file size estimate described under the `sparkles load` command.

N-Triples and N-Quads streams are parsed in parallel in chunks of about 2 MiB, and at most
64 MiB of chunks are in flight at once. A line longer than a chunk extends it.

A stream in another syntax is read ahead up to `auto_buffer_bytes`. If it ends within that
allowance it is parsed in memory, and otherwise from the stream. `parse_mode="buffered"`
reads the whole decoded stream into memory up to `auto_buffer_bytes` and continues into an
unnamed temporary file, which is removed when the parse ends.

An exception that the file object's `read` raises propagates as itself and leaves the
dataset unchanged. Ctrl-C stops the reading at the next read and raises
`KeyboardInterrupt`. An interrupt before publication changes nothing, because the store
runs pending signal handlers and checks the timeout and cancellation just before it
publishes. A signal that arrives during publication can raise after the commit. `replace`
from a file object also stops for its `cancel` token and `timeout`.

A signal handler that returns lets the load go on. It may read the dataset and write other
datasets, but a write to the dataset that is loading raises `ConflictError` at once.

### Arrow export

`QuerySolutions` implements the Arrow PyCapsule interface, so libraries that read Arrow
streams take the result of `select` without a Python object for each cell. The export
needs `pyarrow`, which the wheel does not install.

```python
import duckdb
import polars as pl
import pyarrow as pa

frame = pl.DataFrame(ds.select(query))                       # Polars
reader = pa.RecordBatchReader.from_stream(ds.select(query))  # pyarrow
duckdb.sql("SELECT class, avg(age) FROM reader GROUP BY class")   # DuckDB reads the reader
text = pa.table(ds.select(query).arrow("ntriples"))          # every cell as N-Triples text
```

A graph projection has [an export of its own](#projection-export).

Opening the stream consumes the solutions that have not been iterated. DuckDB can open an
object more than once, so it takes a `pyarrow` reader or table rather than the solutions.

A column gets a native type when all its bound cells have the same datatype and the type
holds each value exactly. Unbound cells are null.

| Bound cells of the column | Arrow type | `sparkles.term` |
|---|---|---|
| `xsd:integer` and the types derived from it, within 64 bits | `int64` | `literal` |
| `xsd:double` | `float64` | `literal` |
| `xsd:float` | `float32` | `literal` |
| `xsd:decimal`, up to 38 digits with 18 after the point | `decimal128(38, 18)` | `literal` |
| `xsd:boolean` | `bool` | `literal` |
| `xsd:date` without a time zone | `date32` | `literal` |
| `xsd:dateTime` or `xsd:dateTimeStamp`, all with the same UTC offset or all without one | `timestamp[us]`, with that offset as its time zone | `literal` |
| `xsd:string` | `string` | `literal` |
| IRIs | `dictionary<int32, string>` of the IRIs without angle brackets | `iri` |
| None | `null` | `unbound` |
| Anything else | `dictionary<int32, string>` of N-Triples terms | `term` |

The last row covers blank nodes, triple terms, language-tagged strings, other datatypes,
invalid or out-of-range values, and columns that mix kinds, datatypes or UTC offsets. A
term such as `"chat"@fr` keeps its syntax, so nothing about it is lost.

Field metadata records what a native column leaves out. `sparkles.term` has the value in
the table and `sparkles.datatype` has the datatype IRI. `sparkles.lexical` is `canonical`
when the terms can be made again from the values. It is `normalized` when some cell was
written another way, as `"01"^^xsd:integer` or `"1.0"^^xsd:decimal` is, and then only the
value is kept.

The types depend on the rows, so the same query can give another schema after an update.
`arrow("ntriples")` gives every column as `large_string` in N-Triples syntax with a schema
that depends only on the projection. It keeps each lexical form as it is stored.

The typed export reads the remaining rows once before the first batch to choose the types.
It decodes literals that the engine does not store inline a second time for that. Each
batch has at most 1,024 rows and its own dictionaries, and `Table.unify_dictionaries`
merges those of a table. The query's memory budget covers each batch until its last buffer
is released.

### Terms

`NamedNode`, `BlankNode`, `Literal`, `Triple`, `Quad`, `DefaultGraph` and `Variable` are
immutable and hashable, and they compare as RDF terms. `str()` gives their N-Triples
form. A `Literal` is made from a string with a `language` or a `datatype`, or from a
Python value:

```python
Literal("chat", language="fr")
Literal("مرحبا", language="ar", direction="rtl")   # an RDF 1.2 directional string
Literal("42", datatype=NamedNode("http://www.w3.org/2001/XMLSchema#integer"))
Literal(42), Literal(1.5), Literal(True), Literal(Decimal("9.99"))
Literal(datetime.date(2024, 1, 2)), Literal(b"bytes")   # xsd:date, xsd:base64Binary
Literal(42).to_python()                            # 42
```

`to_python()` returns a `bool`, `int`, `float`, `Decimal`, `datetime`, `date`, `time` or
`bytes` for the matching XSD datatypes, and the lexical form for anything else. A
`Triple` can be the object of another triple, as an RDF 1.2 triple term.

Every argument that takes a term also accepts rdflib's `URIRef`, `BNode` and `Literal`.
The package recognizes them without importing rdflib. `sparkles.rdflib.to_rdflib` and
`from_rdflib` convert explicitly.

### Quads and transactions

Add, remove and scan individual quads directly, or group mutations and reads inside a transaction context.

```python
alice = NamedNode("http://ex.org/alice")
ds.add(Quad(alice, NamedNode("http://ex.org/p"), Literal(1)))   # a commit; True if new
ds.extend(triples_or_quads)                       # many quads in one commit
ds.remove(quad)
quad in ds; len(ds); ds.named_graphs()
ds.contains_all(quads)                            # a list of bool, one per quad

for q in ds.quads_for_pattern(alice, None, None):  # None matches anything
    print(q.predicate, q.object, q.graph_name)

with ds.transaction() as tx:                       # commits at the end of the block
    tx.add(quad)
    tx.remove(other)
    tx.quads_for_pattern(alice)                    # sees the transaction's own changes
    tx.update("DELETE WHERE { ?s <http://ex.org/old> ?o }")
    tx.query("SELECT ?s WHERE { ?s ?p ?o }")       # also sees them
```

`graph_name=None` matches all graphs, and `DefaultGraph()` matches only the default
graph. `quads_for_pattern` streams batches from one snapshot so large matches stay
bounded, and `contains_all` tests an iterable of quads or triples in order on one
snapshot (releasing the GIL for batches over 256 quads or on-disk datasets).

Transactions roll back on exceptions or garbage collection without `commit()`, and
dataset queries read only committed data. Writing from the same thread that holds an open
transaction raises `ConflictError` immediately, while other threads wait. Because the
full-text index covers committed data only, `text:query` raises inside a transaction
after uncommitted writes ([API](API.md#full-text-search)).

An update in a transaction that fails after it began to change data may have done part
of its work. The transaction is then aborted. Later writes raise `InvalidInputError`, and
`commit()` rolls it back and raises. A SPARQL syntax error changes nothing, so it does
not abort the transaction.

A blank node read from the dataset has a label like `_:b1f` that names the stored node.
It names that node in later patterns, removals, bindings and writes. Any other label,
such as `BlankNode("x")`, names a new node in each write. The same label within one
`extend` or transaction names one node. pyoxigraph keeps a label's node across writes. A
blank node that a query makes, such as with `BNODE()`, has a label like `_:q0`. It is not
stored, so a later pattern finds nothing for it and a query binding takes it for a new
node.

### Catalog and administration handles

A `Catalog` owns a registry of datasets, and each dataset owns its branches. Leaving a
catalog's `with` block closes every dataset view it opened, including branch views.
`Dataset.close()` also invalidates the dataset's administration handles. Closing a
`main` view that was opened on its own leaves its branch views open. A rename or
deletion fails while a view of the dataset is open, so close the views first.

```python
from sparkles import Catalog, BackupRepository

with Catalog("server-data") as cat:
    ds = cat.create("wiki", kind="persistent")
    ds.load('@prefix ex: <http://ex.org/> . ex:ann a ex:Person; ex:name "Ann" .', "turtle")
    ds.snapshots.create("before")
    ds.schema.report()                             # camelCase report dict
    ds.schema.profiles(classes=["http://ex.org/Person"])
    ds.queries.put("names", "SELECT ?name WHERE {?s <http://ex.org/name> ?name}")
    rows = list(ds.queries.run("names"))            # QuerySolutions, as for query()
    draft = ds.graphql.draft()
    ds.graphql.config.set({"sdl": draft["sdl"]})
    ds.graphql.execute("{ allPerson { nodes { name } } }")
    ds.branches.create("work")
    work = ds.branch("work")
    ds.branches.preview_merge("work")
    repo = BackupRepository.open("file:///srv/backups")
    backup = ds.backups(repo).create(progress=lambda fraction, message: print(fraction, message))
    copy = cat.restore(repo, backup.name, name="copy")
```

`Catalog.inspect(path)` lists a registry without taking its lock. `get(name)` and
`info(name)` return `None` for a missing dataset, and `cat[name]` raises `KeyError`.
`Catalog.memory()` manages temporary datasets. `attach` opens an external dataset, and
`clone_dataset` copies a dataset to another name in the catalog with a new identity.
Repository configuration is on `cat.repositories`. `cat.run_policy` runs a backup
schedule, and `sparkles.preview_schedule` previews one.

A history diff iterates over `(op, Quad)` pairs, where `op` is `"+"` or `"-"`.
`history.changes(after)` returns a fixed page of commit changes, and each commit change
iterates over the same pairs. Snapshots, commits and backup records are immutable.
`branches.update(name, note=None)` clears an existing branch note, whereas omitting `note`
leaves it unchanged. `settings` holds the compaction, DESCRIBE, quota, retention and change-log settings.
`reasoning` holds materialization, its status and diagnostics, and the RDFS
configuration. `validation` holds SHACL, ShEx and the write guard, and `indexes.geo`
controls spatial indexing. These handles replace the earlier flat administration
methods.

#### Editing forms in Python

`ds.forms` builds the editing forms of [Editing forms](#editing-forms) from SHACL shapes.
`ds.forms.model(focus)` returns the form of a resource as a dict with the shape of the
HTTP route's answer, and `ds.forms.model(class_=iri)` returns the empty form of a new
instance. Every call takes `settings`, a dict with the members of the `forms` setting such
as `{"shapes": "graphs", "graphs": ["urn:shapes"]}`. Without it the form reads the shapes
of the dataset's SHACL guard.

```python
model = ds.forms.model("http://ex.org/ann", settings=settings)
name = next(f for f in model["fields"] if f["label"] == "Name")
loaded = [v["term"] for v in name["values"]]
change = {
    "focus": "http://ex.org/ann",
    "changes": [{"field": name["id"], "remove": loaded, "add": [Literal("Ann Lee")]}],
    "expect": {name["id"]: loaded},     # the values the form loaded
    "message": "rename Ann",
}
report = ds.forms.check(change, settings=settings)   # a dry run, nothing is written
if report["validation"]["conforms"]:
    ds.forms.save(change, settings=settings)
```

A term in a change is a model dict (such as `{"type": "literal", "value": "Ann"}`), a
`NamedNode`, or a `Literal`. `check` holds the writer lock while returning the update
preview, update text, save `conflicts`, and `validation` for touched nodes. `save`
commits once on the open branch (use `ds.branch(name).forms` for a session branch) and
both calls accept `author`, `timeout` and `cancel`.

If another commit modified a loaded field, `save` writes nothing and raises
`ConflictError` with code `form-conflict` and `fields` listing the current stored values.
`InvalidInputError` reports fields not in the form, and `WriteRejectedError` reports a
rejecting guard refusal.

`ds.forms.model(focus, nested=True)` also returns `nestedNodes`, the blank-node children
that `sh:node` fields reach, and `templates`, the empty forms of new children. A change
then takes `nested`, a list of entries that each name a child's `node`, its `parent` and
the parent's `field`, with the child's own `changes` and `expect`. A new child is a blank
node term whose label the request chooses and which the parent field's `add` names.
Removing a stored child's term from the parent field deletes the child. A list field's
change gives the whole new list as `list`, and its `expect` holds the members the form
loaded, in order.

Long administration operations accept `cancel`, `progress` and `timeout`. A progress
callback receives a fraction and a message. Reports come at most once per 100 ms, and
the final report is always delivered. An exception in a callback cancels the work and
is raised once the work stops. Ctrl-C cancels the work as it does a query.

### History, snapshots and clones

Inspect commit history, pin named snapshots for point-in-time queries, set retention policies and clone a snapshot to a new directory.

```python
ds.head_commit                                     # Commit(seq, kind, inserted, deleted, quads, timestamp)
ds.history.commits(10)                                     # the latest ten, newest first
ds.snapshots.create("before-cleanup", note="…")     # keeps the head readable under a name
ds.query(q, at="snapshot:before-cleanup")          # also at=42, "commit:42" or "time:<RFC 3339>"
ds.settings.retention.set(keep_commits=100, keep_age=86400) # keep recent states readable
ds.history.status()                                       # the readable ranges, retention and snapshots
ds.clone_to("copy-db", at="snapshot:before-cleanup")
```

A past state is readable while a snapshot or the retention window holds it. Reading one
that is gone raises `NotFoundError`. An in-memory dataset keeps the states its snapshots
and window hold. `clone_to` writes a new database directory with its own dataset id and
selects graphs with `graphs=["default", "http://ex.org/graph"]`. `jobs="copy"` copies the
[job records](API.md#job-records-in-a-clone) with their unfinished work paused.

### Search indexes and write-time validation

Configure full-text and vector indexes, run local embedding catch-up and install a SHACL write-time guard from Python.

```python
ds.indexes.text.enable({"predicates": ["http://www.w3.org/2000/01/rdf-schema#label"]})
ds.query("""PREFIX text: <http://jena.apache.org/text#>
            SELECT ?s WHERE { ?s text:query 'fox' }""")
ds.indexes.vector.put("emb", {"predicate": "http://ex.org/embedding", "dimension": 384, "metric": "cosine"})
ds.indexes.vector.wait("emb")                  # the status once the build is done
ds.indexes.vector.put("docs", {"predicate": "http://ex.org/docEmb", "dimension": 768, "embedding": {
    "url": "http://127.0.0.1:11434/v1/embeddings", "model": "nomic-embed-text",
    "predicates": ["http://www.w3.org/2000/01/rdf-schema#label"]}})
ds.indexes.vector.embed_until_idle(timeout=600)                              # embed the waiting text on this thread

ds.validation.guard.set({"mode": "reject", "shapes": {"inline": shapes_turtle}})
ds.add(quad_that_breaks_the_shapes)                # raises WriteRejectedError
ds.validation.guard.get()                              # the configuration and its status
ds.validation.guard.reset()                      # removes it
```

The configurations and statuses are dicts in the server's JSON shape: `text.json` for
the text index ([API](API.md#full-text-search)), the vector index configuration, and
`validation.json` with the shapes or ShEx schema given inline
([API](API.md#write-time-validation)). A ShEx configuration has `"language": "shex"`,
a `schema` and a `shapeMap`. Opening a database directory installs the write-time
validation its `validation.json` sets up, as the server does. When the configuration
cannot be loaded, the package warns and writes stay refused. `indexes.text` also has
`status`, `rebuild` and `disable`, and `indexes.vector` has `drop`, `rebuild`,
`reembed` and `list`.

### Query builder

`sparkles.querybuilder` has `SelectBuilder`, `AskBuilder`, `ConstructBuilder`,
`DescribeBuilder`, `UpdateBuilder` and `WhereBuilder`, the bindings of the Rust builder.
Each method returns a new builder, so a partly built query serves as a template.

```python
from sparkles.querybuilder import SelectBuilder, WhereBuilder

by_name = (SelectBuilder()
    .select("?age")
    .where_("?p", "foaf:name", "?name")
    .optional(WhereBuilder().where_("?p", "foaf:age", "?age")))
ds.query(by_name.set_var("?name", Literal(user_input)).build())
```

A `str` argument is SPARQL term syntax, such as `"?x"`, `"<http://ex.org/a>"`,
`"foaf:name"` or a property path in predicate position. Terms, numbers and booleans are
values, which are always escaped, so `set_var` with a term makes a prepared query.
Expressions are SPARQL text. `build()` checks the text with the SPARQL parser, and
`str(builder)` returns it unchecked.

### rdflib

The wheel registers an rdflib store plugin, `Sparkles`, which keeps rdflib's triples in
a Sparkles dataset:

```python
import rdflib

g = rdflib.Graph("Sparkles", identifier="http://ex.org/g")
g.open("mydb", create=True)                        # or leave it in memory
g.parse("data.ttl")                                # one commit for the whole parse
g.query("SELECT ?s WHERE { ?s ?p ?o }")            # runs in Sparkles' engine
g.close()

ds = rdflib.Dataset("Sparkles")                    # rdflib's default graph is Sparkles'
store = sparkles.rdflib.SparklesStore(dataset=sparkles_dataset, autocommit=False)
```

`Graph`, `ConjunctiveGraph` and `Dataset` all work on this context-aware, formula-aware
and graph-aware store:

- **Graph mapping:** rdflib's default graph maps to the dataset's default graph, IRI
  contexts map to named graphs, blank-node contexts map to
  `urn:x-sparkles:rdflib:graph:<label>`, and N3 formulae live under
  `urn:x-sparkles:rdflib:formula:` outside the context union. Empty graphs stay listed
  only until the store closes.
- **Terms and IRIs:** IRIs must be absolute. Blank nodes keep their rdflib labels for the
  store's lifetime, literals preserve lexical forms (such as `"01"^^xsd:integer`), plain
  strings normalize per RDF 1.1 (`"a"^^xsd:string` reads as `"a"`), and language tags
  read lowercase.
- **Lifecycle:** an on-disk dataset opens in one store at a time and cannot be pickled.

SPARQL queries and updates run in Sparkles' engine, with `initNs` and `initBindings`,
and not in rdflib's evaluator. The literals of a query result are normalized, as rdflib
normalizes them. These requests fall back to rdflib's evaluator over the store:

- a prepared query, an update with `initBindings`, and an update of a graph other than the
  default graph,
- a request that calls a function of rdflib's `register_custom_function`, by the IRI that
  the request resolves to, and every request while rdflib's `CUSTOM_EVALS` has an entry,
- a query with a binding that Sparkles cannot store, such as a relative IRI,
- a query that Sparkles cannot parse, so that a syntax error is the `ParseException` that
  rdflib raises.

An update that Sparkles cannot parse raises `ParseException` and never runs, also when it
is prepared or uses an undeclared prefix. rdflib's own parser accepts some updates that are
not SPARQL, such as `INSERT DATA` with a variable, which its evaluator would store. An
update that was parsed with rdflib's `translateUpdate` keeps no text that Sparkles could
check, so it is refused in the same way, and `prepareUpdate` takes its place.

The text of a query or update may use the prefixes that are bound in the store beside those
of `initNs`, which take precedence, wherever it runs. A prepared request has only the
prefixes that it was prepared with.

`SparklesStore` takes the [dataset's federation options](#datasets-loading-and-queries).
The store requires its own opt-in even when a supplied dataset enables remote calls.

```python
from sparkles.rdflib import SparklesStore

store = SparklesStore(allow_service=True, service_allowlist=["data.example.org"])
graph = rdflib.Graph(store=store)
```

Only the native engine enforces this policy. It reads the graphs of `FROM`, `FROM NAMED`
and `USING` from the dataset. The store checks requests before falling back to rdflib's
evaluator, which would call remote endpoints and load missing graphs from the web.

- Fallback refuses `SERVICE` with `ServiceError`, even with `allow_service=True` or `SILENT`.
- `LOAD` of anything but a `file:` IRI raises `PermissionDeniedError`. The engine's own
  `LOAD` also reads public web addresses, which rdflib's evaluator does not check.
- `USING`, and `FROM` or `FROM NAMED` with a graph that the dataset lacks, raise
  `PermissionDeniedError`. They are allowed when `rdflib.plugins.sparql.SPARQL_LOAD_GRAPHS`
  is `False`, since rdflib then takes the graphs from the dataset.

These checks belong to the store. A call to `Graph.query` or `Graph.update` with
`use_store_provided=False` bypasses it and runs in rdflib's evaluator with the network
access that rdflib allows. The same holds for the code of a custom function.

Aggregates treat unbound values as [the dataset's setting](#aggregate-errors) says.

With `autocommit=True`, the default, every write is committed. Writes are
gathered and committed together before the next read or query through the store,
`commit()` or `close()`, so a parse is one commit. Another handle on the same dataset
sees them after that. With `autocommit=False`, writes go into a transaction that reads
and queries through the store see, and `commit()` or `rollback()` ends it. `close()`
without `commit_pending_transaction=True` rolls it back.

On 100,000 triples, compared with rdflib's in-memory store on the same machine, a parse
into the plugin takes about as long, iterating every triple takes about four times as
long, and a SPARQL join with grouping runs about 40 times faster.

### Errors and threads

Every engine error is a `sparkles.SparklesError`. Most classes also derive from the
built-in exception Python code expects:

| Exception | Also a | Raised for |
|---|---|---|
| `SparqlSyntaxError`, `RdfSyntaxError` | `SyntaxError` (through `ParseError`) | queries, data, rules, shapes or ShEx text that does not parse |
| `InvalidInputError` | `ValueError` | refused arguments, a closed dataset, the wrong query form |
| `UnsupportedError` | `NotImplementedError` | a feature the engine or the build lacks |
| `QueryTimeoutError` | `TimeoutError` | a query past its `timeout` |
| `StorageError`, `DatasetLockedError` | `OSError` | corruption, a full disk, a directory that another process or `Dataset` holds |
| `NotFoundError` | `LookupError` | a missing graph or snapshot, and a past state that is no longer kept |
| `ConflictError` | | write conflicts, and a write that would wait for its own thread's transaction |
| `BudgetExceededError` | | a request past a budget, with `kind`, `limit` and `requested` |
| `CancelledError` | | a request cancelled through its `CancelToken` |

I/O failures raise the built-in `OSError` subclasses, such as `FileNotFoundError`. The
other classes are `PermissionDeniedError`, `ServiceError` and `WriteRejectedError`.

Queries, updates, loads, dumps, reasoning and validation release the GIL, so other
Python threads keep running and several threads can query one dataset at once. Ctrl-C
stops a running query or update and raises `KeyboardInterrupt`. On the main thread a
request runs on a helper thread while the main thread waits and handles signals, which
adds a few microseconds to each request. A `CancelToken` passed as `cancel=` stops the
requests it was given from any thread.

## JVM (Apache Jena)

[Kept classification](#reading-a-kept-classification-on-the-jvm) · [Opening a dataset](#opening-a-jena-dataset) · [Transactions](#jena-transactions) · [Queries](#jena-queries-and-updates) · [TDB2 import](#loads-receipts-and-the-tdb2-import) · [Catalog](#catalog-history-and-administration) · [Assembler](#fuseki-assembler) · [ARQ fallback](#queries-that-fall-back-to-arq) · [Blank nodes](#blank-node-labels) · [Exceptions](#jena-exceptions) · [Differences from TDB2](#differences-from-tdb2)

The `sparkles-jena` library embeds the same engine in a JVM process behind Apache Jena's
own interfaces. `SparklesDatasets.open` returns a `DatasetGraph`, and code written for
TDB2 runs on it after a change to the line that opens the dataset. Jena's `Model`,
RIOT, `Txn`, `QueryExecution` and `UpdateExecution` APIs work on it. Queries and updates
run in Sparkles' planner and executor, and a query that uses a function registered only
in Java runs in ARQ instead.

The library is written in Kotlin and is meant to be used from Java. It needs Java 17 or
later. The compatibility workflow tests it with Jena 5.6 on Java 17 and Jena 6.2 on
Java 21. The native part is the `crates/sparkles-ffi` crate, which the library calls through UniFFI and JNA. The library
is not published to Maven Central. Build the jar from the repository:

```sh
mise run jvm:build            # jvm/sparkles-jena/build/libs/sparkles-jena-0.1.1-rc.3.jar
nix build .#sparkles-jena     # or the flake's package, in result/share/java
```

The SDK jar depends on `sparkles-jena-natives`, which holds the verified native
libraries for each platform. The release workflow collects x64 and arm64 builds
for glibc Linux and Windows, and arm64 builds for macOS. The Nix package includes
the host library. For Fuseki, `sparkles-jena-all` bundles the SDK, its supporting
libraries and the available native libraries. Local checks run on Linux x86_64.
The loader extracts the native library into the temporary directory on first use.
The system property
`sparkles.native.dir` chooses another directory, and `sparkles.native.path` names a
library file to load instead, such as one built for another platform with
`cargo build --release --manifest-path crates/sparkles-ffi/Cargo.toml`.
On Java 24 and later, the JVM warns when JNA loads native code unless the program runs
with `--enable-native-access=ALL-UNNAMED`.

The library depends on `jena-arq`, JNA, the Kotlin standard library and JSpecify. The
TDB2 import also needs `jena-tdb2` on the classpath. The Java example in
`jvm/sample-java` uses the public [JVM bindings](specs/P04-jvm-bindings/README.md).

### Reading a kept classification on the JVM

`dsg.ontology().keptClassification()` reads availability without classifying on a miss.
`KeptClassificationQuery` selects bounded direct-parent, equivalent-class, source or
exclusion pages. Continue with the returned result ID and a matching
`OntologyRead(at = "commit:N")`; the read stays on the live dataset's bound branch and
uses its exact graphs, imports and mapping mode. An explicit
`classify(read, ClassifyQuery(about = iri, projection = "frame"))` computes bounded
frame clauses when the caller chooses to classify.

`dsg.ontology().keptAxioms(read, KeptAxiomQuery(about = iri))` pages the axioms that the
kept classification infers, and `dsg.ontology().keptEntity(iri, read)` adds a
`classification` member to the entity's report with its direct parents, children and
equivalents. Both answer null pages on a miss rather than classifying.

Frame projection and materialized hierarchy, individual and term reads honor `at()` and
active read transactions at their pinned commit, while live reads outside a transaction
use the head or `OntologyRead.at`. Pinning fixes the commit, not the shared
classification, so a newer commit's classification can replace it (causing pinned reads
to return `mismatch` or `unavailable`), and strict materialized reads require a matching
recorded materialization.

Inside a write transaction, these reads throw `JenaTransactionException` immediately
without native work or flushing buffered writes because they never read uncommitted
changes. Other ontology methods keep their existing behavior; see the
[ontology API](API.md#ontology) for read states, provenance and paging contracts.

### Opening a Jena dataset

Open a persistent Sparkles store through `SparklesDatasets`, wrap it as an Apache Jena `Dataset` and run read and write transactions.

```java
import io.github.kclejeune.sparkles.jena.*;

try (DatasetGraphSparkles dsg = SparklesDatasets.open(Path.of("DB"))) {
    Dataset ds = DatasetFactory.wrap(dsg);
    dsg.loadFiles(List.of(Path.of("data.ttl.gz")));         // one bulk commit
    Txn.executeWrite(ds, () -> ds.getDefaultModel().add(s, p, o));
    Txn.executeRead(ds, () -> {
        try (QueryExecution qe = QueryExecution.dataset(ds)
                .query("SELECT ?s WHERE { ?s a <http://ex.org/T> }").build()) {
            ResultSetFormatter.out(qe.execSelect());
        }
    });
    CommitReceipt r = dsg.lastReceipt();                     // the last commit of this thread
}
```

`SparklesDatasets.open(path)` opens or creates a database directory, and
`SparklesDatasets.memory()` makes an in-memory dataset. Two opens of one directory in a
JVM share the native dataset, and its directory lock is released when the last of them
is closed. Another process that has the directory open makes `open` throw
`SparklesDatasetLockedException`.

`SparklesOptions.builder()` sets the options of a dataset, and `SparklesOptions.DEFAULT`
holds the defaults.

| Option | Default | Effect |
|---|---|---|
| `unionDefaultGraph` | false | Queries and updates see the union of the named graphs as their default graph. |
| `fallback` | `AUTO` | `NEVER` makes a query that needs ARQ fail, and `ALWAYS` runs every query in ARQ. |
| `blankNodeLabels` | `DATASET` | `TRANSACTION` scopes the labels that Jena makes to the transaction that writes them. |
| `autocommit` | false | A write outside a transaction commits on its own instead of throwing. |
| `readOnly` | false | Every write fails. |
| `outboundPolicy` | `OPEN` | `SERVER` applies the server's rules to SERVICE and `LOAD`, which refuse private addresses. |
| `termCacheSize` | 262,144 | The most distinct terms that one result keeps decoded at a time. |

### Jena transactions

A dataset has many readers and one writer, as TDB2 does. Jena's `begin`, `commit`,
`abort`, `end` and `promote` keep their meaning. A read transaction reads one commit for
its whole length. A write transaction runs on a worker thread that holds the writer
lock, so a transaction may move between threads, as a virtual thread does. `add` and
`delete` collect their changes in a buffer, which goes to the worker in batches of 4,096
operations, before every read in the transaction, and at the commit.

A write in a `READ_PROMOTE` transaction promotes it. The promotion succeeds only if no
commit has landed since the transaction began, and otherwise the write throws
`JenaTransactionException`. In a `READ_COMMITTED_PROMOTE` transaction, the promotion waits
for the writer lock and continues from the newest commit. A write outside a transaction
throws `JenaTransactionException`, as in TDB2, unless the dataset was opened with
`autocommit(true)`. Each such write is then a commit of its own, which is slow for many
writes.

`DatasetGraphSparkles.containsAll(quads)` answers many `contains` tests in one native
call and returns a `BooleanArray` with the answer for each quad in order. A term that
several quads share crosses once, and every answer is read from the thread's
transaction, or from the newest commit outside one. `containsAll(graph, triples)` does
the same for the triples of one graph. The whole batch is encoded into one request, so
its memory grows with the batch.

An iterator from `find` inside a transaction throws `JenaTransactionException` once the
transaction has ended. Outside a transaction, an iterator reads the commit that was the
newest when it was made. Close or exhaust iterators, because an open one keeps its
commit's data alive.

### Jena queries and updates

A query through `QueryExecution` or `QueryExec` runs in Sparkles when the dataset is a
`DatasetGraphSparkles` or a plain wrapper of one. Its solutions come back to Jena in
batches. CONSTRUCT and DESCRIBE queries also run in the engine when they take the
native path. Timeouts and `abort()` cancel the native query.

A query falls back to ARQ over `find()` whenever it uses features Sparkles cannot execute
directly: a `java:` or Jena `FunctionRegistry` function not
[marked as pure](#java-query-functions), a Jena-only property function or custom
aggregate, a dataset description naming `urn:x-arq:UnionGraph` or
`urn:x-arq:DefaultGraph`, or syntax Sparkles rejects.

Functions known to both engines (such as `afn:localname` and `geof:`) execute natively in
Sparkles. Each fallback logs its reason at debug level, and `dsg.stats()` tracks counts
by engine.

An update request through `UpdateExecution` or `UpdateExec` outside a transaction is one
commit. Inside a write transaction it joins the transaction. `INSERT DATA` and
`DELETE DATA` go to the transaction as quad batches. The other operations run in
Sparkles as one request, except an operation that needs Java, which runs in ARQ in its
place in the request. When an operation fails after it began to change data, Sparkles
aborts the transaction, and `commit()` then throws `JenaTransactionException`.

These context symbols apply to a query or update. They can be set in the global context,
in the dataset's `getContext()` or on one execution.

| Symbol | Meaning |
|---|---|
| `Sparkles.UNION_DEFAULT_GRAPH`, TDB2's `tdb2:unionDefaultGraph` | The default graph is the union of the named graphs. |
| `Sparkles.FALLBACK` | The fallback mode, as a `SparklesFallback` or its name. |
| `Sparkles.INCLUDE_INFERRED` | The reasoner's `urn:x-sparkles:inferred` graph is part of the default graph. |
| `Sparkles.MAX_ROWS`, `MAX_MEMORY_BYTES`, `MAX_ROWS_PRODUCED` | The request's budgets. |
| `Sparkles.FUNCTIONS` | The [Java functions](#java-query-functions) of the request, in place of the dataset's. |
| `Sparkles.NO_CACHE` | The request neither reads nor fills the result cache. |
| `Sparkles.AGGREGATE_ERRORS` | Set [aggregate error handling](#aggregate-errors) with an `AggregateErrors` value or its name. |
| `Sparkles.AT` | A historical reference such as `snapshot:before-edit` or `commit:42`. |
| `ARQ.httpServiceAllowed` | `false` refuses SERVICE. |

ARQ uses Jena's aggregate error handling. With another setting, a query
using MIN, MAX, AVG or GROUP_CONCAT fails if it would need ARQ fallback.
The `ALWAYS` fallback mode runs the query in ARQ.

The union default graph has TDB2's scope. It changes what queries and updates see as the
default graph, while `getDefaultGraph()` and `find` on the default graph still reach the
stored default graph.

### Java query functions

`SparklesFunctions` registers scalar functions and aggregates in Java or Kotlin that the
Sparkles engine calls while it runs a query. The rest of the query stays in the engine.

```java
var functions = SparklesFunctions.builder()
    .function("urn:app:initial", 1, args ->
        NodeFactory.createLiteralString(args.get(0).getLiteralLexicalForm().substring(0, 1)))
    .aggregate("urn:app:longest", 1, Longest::new)
    .build();
var options = SparklesOptions.builder().functions(functions).build();
var dataset = SparklesDatasets.open(Path.of("db"), options);
```

A query calls a function as `<urn:app:initial>(?name)` and an aggregate as
`AGG <urn:app:longest>(?name)`. The context symbol `Sparkles.FUNCTIONS` gives one query
other functions than its dataset's.

`function` takes one solution's arguments per call. `batchFunction` takes a list of up to
1024 solutions and returns one value for each. Both cross from the engine into Java once
per batch where every solution reaches the call. An aggregate's `SparklesAccumulator`
receives its group's solutions through `add` and gives the value in `result`, and `close` runs
once when the group ends. A function or aggregate can take 0 to 128 arguments. Functions are volatile
unless they are registered with another `SparklesVolatility`.

Returning `null` or throwing Jena's `ExprEvalException` is a SPARQL expression error.
Any other exception ends the query with an error that names the exception's class. The
full exception goes to the debug log. Functions can run on several of the engine's
threads at once. They must not use or close the dataset that the query reads, or use a
transaction that the query's thread has open, and the query fails if one does. The
values that a function returns for one batch may take at most 1 MiB in total, and the
query fails above that. Cancellation takes effect between batches and does not interrupt
a function that is running.

A function in Jena's `FunctionRegistry` normally sends its query to ARQ. When the
function's class or its factory implements the marker interface `SparklesPureFunction`, the
query runs in Sparkles and calls the function in batches. The marker declares that the
value depends only on the arguments and that the function ignores its `FunctionEnv`.
Prepared plans from `dsg.prepare` call the functions of `SparklesFunctions` and do not
call marked Jena functions.

ARQ does not know the functions of `SparklesFunctions`, so a query that needs ARQ and calls
one fails with an error. The native library keeps the functions alive while the
`SparklesFunctions` object is reachable. A function that refers to that object, or to a
dataset that uses it, is never collected.

### Loads, receipts and the TDB2 import

`loadFiles(paths)` and `loadFiles(paths, graph)` load files with Sparkles' parsers in one
commit, taking each file's format from its extension. `load(InputStream, Lang)` loads data
from a stream the same way. `bulkSink()` returns a `StreamRDF` for Jena's parsers. It sends
quads in batches of 65,536 to one write transaction and commits at `finish()`. These run
outside a Jena transaction and throw `JenaTransactionException` when the thread is in
one. `lastReceipt()` returns the receipt of the last commit the thread made on the
dataset, and `headCommit()` returns the newest commit.

For RDF files on disk, use `loadFiles`, which hands the file paths straight to the
native parsers and index builder. The stream overload reads the entire input into JVM
memory before it sends it to Rust. `bulkSink` parses with Jena and converts its nodes
into native batches. Opening an existing Sparkles directory reuses its native indexes.

`SparklesDatasets.importTdb2(tdbDir, sparklesDir)` copies a TDB2 database into an empty
Sparkles database in one commit. It reads the TDB2 database with Jena's own code, so
literals come back as TDB2 stored them, and it copies the prefixes. It returns an
`ImportReport` with the counts, the receipt and the time taken.

### Catalog, history and administration

`SparklesCatalog` manages datasets, and each dataset owns its branches. The catalog's
handles cover backup repositories, backups and restores, clones, name reservations and
offline policy runs. A dataset's handles cover history and snapshots, branches and
merges, settings, stored queries, schema and GraphQL, index administration, reasoning
and validation. Nested administration documents are Jena `JsonObject` and `JsonArray`
trees, so callers never pass serialized JSON strings.

```java
try (var catalog = SparklesCatalog.open(Path.of("catalog"))) {
    var ds = catalog.get("wiki");
    if (ds == null) ds = catalog.create("wiki");
    UpdateAction.parseExecute("INSERT DATA { <urn:example:s> <urn:example:p> 1 }", ds);
    ds.snapshots().create("before-edit");
    try (var past = ds.at("snapshot:before-edit")) {
        try (var query = QueryExec.dataset(past).query("ASK { ?s ?p ?o }").build()) {
            System.out.println(query.ask());
        }
    }
    ds.branches().create("draft");
    try (var draft = ds.branch("draft")) {
        UpdateAction.parseExecute("INSERT DATA { <urn:example:new> <urn:example:p> 2 }", draft);
    }
    System.out.println(ds.branches().previewMerge("draft"));
    System.out.println(ds.schema().report());
}
```

Handles that the catalog returns close with the catalog. Close branch and historical
views yourself. Renaming a persistent dataset requires every handle to it to be closed
first. Handles to the same dataset UUID share one transaction owner. If the thread that
holds the write transaction calls an operation that captures a snapshot, or previews a
branch merge, the call fails at once instead of waiting for the writer lock it already holds. Read-only
options prevent changes to the dataset, while backup repository operations keep their
own access controls.

`SparklesOperation` carries cancellation, a deadline and progress for long operations.
`ds.dump(output, lang)` writes bounded batches of bytes from the engine into an output
stream that the caller owns. `ds.dump(path)` takes the format from the path. Historical views are read-only.

### Fuseki assembler

With the bundle on Fuseki's classpath, a dataset can be opened from an assembler file:

```turtle
@prefix sparkles: <urn:x-sparkles:assembler#> .
<#dataset> a sparkles:DatasetSparkles ; sparkles:location "DB" .
```

Use `sparkles:memory true` instead of `location` for an in-memory dataset. The assembler
also accepts `readOnly`, `autocommit`, `unionDefaultGraph`, `fallback`,
`blankNodeLabels` and `aggregateErrors`, and merges Jena context settings.
`sparkles:aggregateErrors "sparkles"` sets the dataset's reading of errors in aggregates
when the dataset has no setting of its own, and a query whose context sets
`Sparkles.AGGREGATE_ERRORS` keeps its own reading.

### Queries that fall back to ARQ

A query that uses something only Java can evaluate, such as a function registered with
Jena, runs in ARQ. In the `AUTO` fallback mode Sparkles still runs the query's basic graph
patterns, over the default graph, a named graph or the union graph.

* A pattern of two or more triple patterns with nothing to join runs as one native query.
  `GRAPH ?g` does this for the first 16 graphs of a query, and later graphs use `find`.
* A pattern that joins earlier solutions runs as one native query for each chunk of them.
  Chunks grow from 16 to 1,024 solutions, so a query that stops early reads little.

ARQ reads the other patterns with `find`. These are patterns inside a `GRAPH` or a
subpattern that ARQ evaluates once per outer solution, patterns with triple terms, and
chunks that bind a blank node or an IRI that cannot be written in a query. A query with
`FROM`, a custom stage generator or a dataset view that wraps the Sparkles dataset also
keeps ARQ's own evaluation. A budget such as `Sparkles.MAX_ROWS` applies to each native
query on its own.

### Blank node labels

A stored blank node's label is `b` followed by a hexadecimal number, and that label names
the node in every read and write. A label that Jena made, such as the label of
`NodeFactory.createBlankNode()`, is mapped to the stored node when its transaction
commits. Later transactions find the node by that label, and reads return the label. The
mapping costs about 150 bytes of memory per label and lasts while the dataset is open, so
after a restart the node has its `b…` label. `blankNodeLabels(BlankNodeLabels.TRANSACTION)`
turns the mapping off, which suits programs that write many new blank nodes through `add`.
Bulk loads never add to the mapping.

### Jena exceptions

Each error of the engine becomes the exception that Jena raises in the same situation, and
each also implements `SparklesError`, which gives the engine's kind and message.

| Exception | Base class | Raised for |
|---|---|---|
| `SparklesQueryParseException` | `QueryParseException` | a query or update that Sparkles cannot parse |
| `SparklesRiotException` | `RiotException` | data that does not parse |
| `QueryCancelledException` | | a timeout or a cancelled query |
| `SparklesBudgetExceededException` | `QueryExecException` | a request past a budget, with the budget, limit and amount |
| `SparklesUnsupportedException` | `QueryExecException` | a feature this build lacks |
| `SparklesTransactionException` | `JenaTransactionException` | a write conflict, or a transaction aborted by a failed update |
| `SparklesStorageException`, `SparklesDatasetLockedException` | `JenaException` | corruption, a full disk, a directory open in another process |

The other classes are `SparklesInvalidException`, `SparklesWriteRejectedException`,
`SparklesNotFoundException`, `SparklesNotPermittedException` and
`SparklesInternalException`.

### Differences from TDB2

* TDB2 stores many literals by value, so `"01"^^xsd:integer` reads back as
  `"1"^^xsd:integer`. Sparkles keeps the lexical form a literal was written with. Value
  comparisons and `=` in SPARQL agree on both.
* Sparkles makes no commit for a write transaction that changed nothing, so such a
  transaction does not make a later promotion fail, as it does in TDB2.
* Prefixes are saved at once and outside the write transaction, so a prefix set in a
  transaction that aborts stays.
* A failed SPARQL Update aborts the transaction it ran in. TDB2 keeps the partial changes
  and leaves the decision to the caller.
* Sparkles stores RDF triples only. A triple whose predicate is a blank node or a literal,
  or whose subject is a literal, fails at the next flush of the write buffer.
* Graph listeners see changes made through the `Graph` and `Model` APIs, and not those of
  SPARQL Update in Sparkles or of bulk loads, as in TDB2.
* A query keeps its whole result in native memory while Jena reads it. That memory is
  outside the Java heap and `-Xmx`, and `Sparkles.MAX_MEMORY_BYTES` bounds it.

## Merge gates from C

The native library of the JVM bindings, `libsparkles_ffi`, also exports a small C interface
for the [merge gates](#merge-gates) of an existing database. The header
[`sparkles.h`](../crates/sparkles-ffi/include/sparkles.h) documents every function, status
and ownership rule, and [`gate.c`](../crates/sparkles-ffi/examples/gate.c) is a complete
program that lists a gate and its runs:

```sh
cargo build --release --manifest-path crates/sparkles-ffi/Cargo.toml --target-dir target
cc -std=c11 -I crates/sparkles-ffi/include crates/sparkles-ffi/examples/gate.c \
  -L target/release -lsparkles_ffi -o gate
LD_LIBRARY_PATH=target/release ./gate db main
```

`sparkles_gate_get`, `sparkles_gate_set` and `sparkles_gate_runs` return JSON.
`sparkles_gate_merge` merges with an override and takes the request of the other embedded
gate handles. A refusal by the gate has the status `SPARKLES_REJECTED` and the code
`gate-failed`, and `sparkles_error_details` returns the verdict with the branch ids, heads
and blocking checks that an override names. The interface holds the directory's lock while
a dataset is open and has full authority over it, so it checks no identity.

## JavaScript and TypeScript

Run `mise run node:build` from the repository root to build the three ES modules,
their TypeScript declarations and the host addon. The packages are unpublished.
`nix build .#sparkles-node` produces npm archives with the host addon and
pinned dependencies. See the [JavaScript build instructions](DEVELOPMENT.md#javascript-bindings).

The release workflow packages x64 and arm64 addons for Linux with glibc or
musl and for Windows. On macOS it packages only the arm64 addon. The engine
selects the installed addon for the host.
`await ds.algorithms.stats(request, { at })` reads a retained commit, timestamp
or named snapshot. In a transaction, `await tx.algorithmStats(request)` includes
private edits. Both calls accept a signal, timeout and memory limit. Historical
reads charge replay to this limit and raise `ConflictError` if the caller
holds the writer.

### Query in Node.js

Use `@sparkles-db/engine` for local data. This example creates a temporary
dataset, inserts a title and prints `A book`. The [file-based example](../js/engine/README.md#query-a-local-file)
shows where to save and run the script in a source checkout.

```js
import { Dataset } from '@sparkles-db/engine';

const ds = Dataset.memory();
try {
  await ds.update('INSERT DATA { <https://example.org/book> <https://example.org/title> "A book" }');
  const rows = await ds.select('SELECT ?title { ?book <https://example.org/title> ?title }');
  for await (const row of rows) console.log(row.get('title')?.value);
} finally {
  await ds.close();
}
```

Use `await Dataset.open(path)` for persistent storage and `ds.load({ path })`
for a file. Close results when stopping early. Use the transaction handle
for reads of pending changes. A thrown error or timeout rolls back an
[embedded transaction](../js/engine/README.md#transactions).

### Query over HTTP

Use `@sparkles-db/client` for a running server. With the quickstart's
`books` dataset, this read prints `A book`. A branch name as the second
argument to `dataset` selects that branch for both reads and writes.

```js
import { SparklesClient } from '@sparkles-db/client';

const client = new SparklesClient('http://127.0.0.1:3030');
const books = client.dataset('books');
const rows = await books.select(
  'SELECT ?title { <https://example.org/book> <https://example.org/title> ?title }',
);
for await (const row of rows) console.log(row.get('title')?.value);
```

The client closes the HTTP body at the end of iteration or on `break`.
A [remote batch](../js/client/README.md#writes-and-batches) combines updates
into one request. Its synchronous callback cannot query pending changes.
Check history before repeating a write whose response was lost.

Both implementations re-export `@sparkles-db/common`. Its `SparqlDataset`
interface shares queries and updates. Commit numbers and counts in typed
receipts use `bigint`. The [client reference](../js/client/README.md)
covers Graph Store, authentication, generated administration methods and
plain SPARQL endpoints. The [engine reference](../js/engine/README.md)
covers RDF/JS integration, standalone parsing, indexes and backup policies.

## Rust client

[Queries](#queries-and-updates) · [Graph Store](#graph-store-uploads-and-the-admin-api) · [Other servers](#other-sparql-servers) · [Retries](#credentials-retries-and-deadlines) · [Rate limits](#rate-limits) · [Blocking](#blocking)

`crates/sparkles-client` is a client library for a Sparkles server, and for any server
that speaks the SPARQL 1.1 Protocol, such as Fuseki, QLever, Oxigraph or Wikidata. It is
async on tokio and reqwest, with a blocking form for programs without a runtime. It does
not depend on the engine or the server crate. `cargo doc -p sparkles-client` builds
the API reference for the [Rust client](specs/P02-rust-client.md).

```toml
[dependencies]
sparkles-client = { git = "https://github.com/kclejeune/sparkles" }
```

### Queries and updates

Connect to a remote Sparkles server with saved credentials, commit an update, stream `SELECT` rows and query an earlier commit.

```rust
use sparkles_client::{At, Client, QueryOptions};

let client = Client::builder("https://sparql.example.org")
    .saved_credentials()                     // the token of `sparkles auth login`
    .build()?;
let ds = client.dataset("library");

let receipt = ds.update("INSERT DATA { <urn:a> <urn:p> 1 }").await?;
println!("commit {:?}", receipt.commit_seq);

let mut rows = ds.select("SELECT ?s ?o WHERE { ?s ?p ?o }").await?;
while let Some(row) = rows.next().await {
    let row = row?;                          // a sparesults::QuerySolution of oxrdf terms
    println!("{:?} {:?}", row.get("s"), row.get("o"));
}

let before = ds
    .query_with("SELECT * { ?s ?p ?o }", &QueryOptions::new().at(At::Commit(41)))
    .await?;
```

`query` returns `QueryResults`, whose variant comes from the response's media type.
`Solutions` stream SELECT results, `Boolean` is an ASK's answer, and `Graph` streams the
triples of a CONSTRUCT or DESCRIBE. `select`, `ask` and `construct` expect one form and
return an error for another. Results are parsed as they arrive, and dropping a stream
closes the connection, which cancels the query on the server. Every result carries
`meta()`, with the commit it read (`Sparkles-Commit`), the state of an `at` read, the
entity tag and the rate-limit fields. `QueryOptions::read_receipt(true)` and
`ReadOptions::read_receipt(true)` ask for a [read receipt](API.md#read-receipts), which
`meta().read_receipt` holds as JSON.

Both the async and blocking clients offer `bounded(CursorLimits)` on solutions,
triples and quads. The resulting cursor supports `pull`, `collect_page`, `retained`
and `close`. The same live export limits and retry rules apply as for embedded
cursors. The byte estimate excludes transport and parser buffers and one parsed
candidate waiting for credit. Closing releases the response immediately. Detached
items keep only their data and shared credit until their last clone drops.

`Dataset::index_status` reads a text, spatial or named vector index.
`Dataset::compact` starts a compaction and returns its task. `wait_for_index`
and `Client::wait_for_task_with` report each observation to a callback. The
`WaitOptions` deadline and cancellation token cover requests and polling intervals.
A timeout, cancellation or disappearance preserves the last known status and
leaves the underlying job alone.

An update returns a `Receipt` with the commit it produced, the commit's counts and the
server's whole JSON answer. `UpdateOptions` sets a commit message, a dry run,
`using-graph-uri` and the server's `timeout`. `ds.batch()` collects updates and quads
for `INSERT DATA` and `DELETE DATA`, and sends them as one request, which commits all of
them or none. Declarations belong at the start of the first entry. The optional
`max_request_bytes(n)` limit counts the complete UTF-8 body including separators.

The names follow Jena's `RDFConnection`:

| Jena | Rust client |
|---|---|
| `query`, `querySelect`, `queryAsk`, `queryConstruct` | `query`, `select`, `ask`, `construct` |
| `update` | `update`, `batch().…commit()` |
| `fetch(graph)`, `fetchDataset` | `get_graph`, `get_dataset` |
| `load(graph, file)`, `put`, `delete` | `load`, `load_into`, `post_graph`, `put_graph`, `delete_graph` |
| `loadDataset`, `putDataset` | `post_dataset`, `put_dataset` |
| `RDFConnectionRemote.service(url)` | `Endpoint::new(url)`, `Endpoint::fuseki(base, name)` |

### Graph Store, uploads and the admin API

The async and blocking clients share `Dataset::load_with`. A `Load::Rdf`
sends triples to the default graph and quads to the dataset unless
`UploadOptions::graph` selects a graph. `Load::Multipart` sends all parts
together. `Load::Patch` applies one text or RDF Thrift patch. Each returns
a checked `Receipt`. A missing or inconsistent success receipt returns
`Error::UnknownReceipt`. For a non-main branch, a full receipt must identify
the branch in the qualified dataset name, the `branch` field or the
`Sparkles-Branch` header. An aborted patch must report zero insertions and
deletions.

```rust
use sparkles_client::{Load, PatchBody, PatchFormat, RdfBody, RdfFormat, UploadOptions};

let options = UploadOptions::new().message("Import books");
let input = RdfBody::reader(tokio::io::stdin(), RdfFormat::Turtle);
let loaded = ds.load_with(Load::Rdf(input), &options).await?;
let patch = PatchBody::file("changes.rdfp", PatchFormat::Text);
let applied = ds.load_with(Load::Patch(patch), &options).await?;
```

`RdfBody` and `PatchBody` accept files, bytes and asynchronous readers.
`RdfBody::triple_stream` and `quad_stream` consume fallible streams of owned
terms on demand. The encoder holds up to 64 KiB of encoded data in memory
before spilling to disk. The borrowed `triples` and `quads` constructors finish
encoding before returning and stage up to 8 GiB. For live streams this limit
applies to an individual statement.

A reader or term stream is single-use across clones. One such part disables
retries for the entire request. `UploadOptions::stage_for_replay(bytes)` or
`WriteOptions::stage_for_replay(bytes)` stages readers before submission and
shares the byte limit across them. Cancellation and the call deadline cover
staging and retries. An error during staging leaves the server unchanged.

```rust
use sparkles_client::{RdfBody, UploadOptions, UploadPart, WriteOptions};
use sparkles_client::oxrdf::NamedNode;

let g = NamedNode::new("http://example.org/g")?;
ds.put_graph(g.clone(), RdfBody::file("data.ttl.gz")?).await?;   // sent gzipped
let triples = ds.get_graph(g.clone()).await?;
let etag = triples.meta().etag.clone().unwrap();
// replace the graph only if nobody wrote since the read
ds.put_graph_with(g, RdfBody::file("new.ttl")?, &WriteOptions::new().if_match(etag)).await?;

ds.upload(vec![UploadPart::file("people.csv")?],
          &UploadOptions::new().base("http://example.org/p/").key("id")).await?;
let rows = ds.run_stored("older", &serde_json::json!({ "min": 40 })).await?;

let task = ds.backup_nquads().await?;
client.wait_for_task(&task.id, std::time::Duration::from_secs(1)).await?;
```

`Dataset` also has `commits`, `commit`, `info`, `stats`, `schema`, `backups` and the
stored query calls, and `Client` has `server`, `whoami`, `datasets`, `create_dataset`,
`delete_dataset`, `tasks`, `task` and `cancel_task`.

The rest of a dataset's administration is typed too, with request and response models in
`sparkles_client::admin_types`:

| Area | Methods of `Dataset` |
|---|---|
| Change feed and clones | `changes`, `changes_stream` for server-sent events, `changes_patch` for RDF Patches, `clone_dataset` |
| Branches and merges | `update_branch`, `update_branch_settings`, `merge`, `cherry_pick`, `revert`, each with a `preview_` and an `_async` form for the last three |
| Search | `text_search`, `link_entities`, `recall` |
| Text and vector indexes | `text_index`, `configure_text_index`, `vector_indexes`, `put_vector_index`, and calls that rebuild or delete an index |
| Reasoning | `reason`, `reasoning_status`, `clear_inferences`, `explain_inference`, and the automatic, query-time and RDFS settings |
| Validation | `shacl`, `shacl_stored`, `shex`, `shex_guard`, `write_validation`, `set_write_validation` |
| Durable jobs | `submit_job`, `jobs`, `job`, `cancel_job`, `retry_job`, the worker calls `claim_job`, `renew_job`, `publish_job` and `fail_job`, deliveries and recurring jobs |
| GraphRAG reports | `graphrag`, `build_graphrag`, `refresh_graphrag`, `graphrag_communities`, `graphrag_memberships`, `review_graphrag_report` |
| Change and merge requests | `change_requests`, `merge_requests`, and calls that create, update, review and merge one |
| Retention | `retention`, `set_retention` |
| Settings | `settings`, `settings_kind`, `put_settings`, `patch_settings`, `reset_settings`, `quota`, `compaction` |

```rust
use sparkles_client::admin_types::{ConflictReport, MergeRequest};
use sparkles_client::{AdminOptions, ChangesOptions, TextSearchOptions};

let page = ds.changes(&ChangesOptions::new().after(41).limit(100)).await?;
let hits = ds.text_search("rust book", &TextSearchOptions::new().limit(10)).await?;

match ds.merge(&MergeRequest::new("draft"), &AdminOptions::new()).await {
    Ok(result) => println!("merged: {}", result.merged),
    Err(error) => match ConflictReport::from_error(&error) {
        Some(report) => println!("{:?} conflicts", report.conflicts),
        None => return Err(error.into()),
    },
}
```

Each call takes an options value that carries its deadline, cancellation token and
headers. The models keep members they do not know in `extra`, and an explicit JSON null in
a request goes there as well. The merge calls refuse `dry_run`, whose reply has another
shape, in favour of the previews. Vector similarity itself is part of
[SPARQL](#building-a-vector-index), and `recall` and `link_entities` use it for entity search.
`client.call_json(method, path, query, body)` reaches the JSON operations that have no
typed method.

### Other SPARQL servers

Use `Endpoint` to query standard SPARQL 1.1 or Apache Fuseki endpoints that do not implement Sparkles extensions.

```rust
use sparkles_client::Endpoint;

let wikidata = Endpoint::new("https://query.wikidata.org/sparql")?;
let answer = wikidata.ask("ASK { wd:Q42 wdt:P31 wd:Q5 }").await?;

let fuseki = Endpoint::fuseki("http://localhost:3030", "ds")?;   // /ds/sparql, /update, /data
```

A plain endpoint gets only the protocol's parameters. Options that only Sparkles
understands, such as `at` or a commit message, are refused with `Error::Config` rather
than sent and ignored. A query goes as a GET while its URL stays under 2,000 bytes, and as
a POST form otherwise.

### Credentials, retries and deadlines

The builder takes `basic_auth(user, password)`, `bearer_token(token)` for API tokens and
OIDC access tokens, `token_source(…)` for tokens that expire and are refreshed after a
`401` to a read that can be repeated, and `saved_credentials()` for the token of
`sparkles auth login`. `SPARKLES_TOKEN` takes precedence over the saved token.
`Client::from_env()` picks the server as the CLI's `--server` does. Credentials are never
sent over plain http to a host other than localhost unless the builder calls
`allow_insecure_http()`.

The client retries reads on transport failures and on `429`, `502`, `503` and
`504`. A replayable write can retry when the connection was never made. After
submission, a `429` or a `503` with `Retry-After` also needs a complete JSON
refusal with `"writeOutcome": "not-committed"` and `"retryable": true`.
Timeouts, cancellation and uncertain outcomes stop retries. The client never
follows a write redirect. These rules also apply to `PUT` and `DELETE`, and to
`run_stored`, because the name may be that of a stored update.

`RetryPolicy` controls the retry count and delays. The default allows three
retries. The client respects `Retry-After` and exhausted rate limits, falling
back to exponential backoff with jitter. Each options type takes a `deadline`
for the whole call, a `CancellationToken`, extra headers and `no_retry()`.

### Rate limits

By default a `429` counts against `RetryPolicy` like any other refusal.
`ClientBuilder::rate_limit` opts into a separate `RateLimitPolicy`:

```rust
use sparkles_client::{Client, RateLimitPolicy};
use std::time::Duration;

let client = Client::builder("https://sparql.example.org")
    .rate_limit(RateLimitPolicy {
        max_retries: 5,                      // the defaults are 5, 60 s and true
        max_wait: Duration::from_secs(20),
        proactive: true,
    })
    .build()?;
```

A `429` is then retried after its `Retry-After`, up to `max_retries` times. `max_wait`
caps the total time one call waits for rate limits. A longer delay returns the `429` at
once, and a delay beyond the call's deadline returns `Error::Deadline`. Cancellation ends
a wait, and `no_retry()` still sends a call only once.

With `proactive`, the client also remembers the `RateLimit` and `RateLimit-Policy` fields
of each method and path, shared by its clones. It holds a request until the server would
admit it. After the requests the server reported as left, it sends one per refill interval
until an answer reports more, since the fields do not tell the burst. When that takes
longer than the deadline or `max_wait` allows, the call fails with `Error::RateLimited`
before anything is sent. The server counts every client of a principal, so a request can
still be refused and is then retried.

Under the policy a write is also repeated after a refusal by the server's own limiter,
which answers before it starts the request. The reply has to match that refusal exactly, in
its members, its `Retry-After` and the limit class of the operation. Any other `429`, such
as one from a proxy, and any `429` from a plain SPARQL endpoint or to `call_json` still
needs `"writeOutcome": "not-committed"`.

### Blocking

Use `sparkles_client::blocking::Client` in synchronous applications that do not run a Tokio runtime.

```rust
let client = sparkles_client::blocking::Client::new("http://localhost:3030")?;
for row in client.dataset("ds").select("SELECT * { ?s ?p ?o } LIMIT 10")? {
    println!("{:?}", row?);
}
```

The blocking client runs its own tokio runtime with one worker thread, and its results
are iterators. Like reqwest's blocking client, it must not be called from inside an async
runtime. Without the default `blocking` feature, the crate has only the async API.

## Docker

[Images](#images-and-variants) · [Nix](#nix-images-and-binaries) · [Compose](#compose-profiles) · [Exposure](#network-exposure-in-a-container) · [Authentication](#authentication-in-a-container) · [Configuration](#configuring-the-container) · [Upgrades](#upgrading-the-container) · [Backups](#backing-up-the-containers-data)

The repository's `Dockerfile` builds an image with the server and its web UI, and
`compose.yaml` runs it with the data in a named volume:

```sh
docker compose up --build -d     # UI at http://localhost:3030/ui/
docker compose logs -f sparkles
docker compose down              # stops and removes the container; the volume stays
```

The multi-stage build compiles the formatter's WebAssembly module (`mise run ui:wasm`),
builds the web UI (`mise run ui:build`), and runs
`cargo build --release --locked -p sparkles-server` to embed the UI with pinned Node,
pnpm, Rust and `wasm-bindgen` versions.

The Debian 13 (`trixie`) slim runtime image includes CA certificates for outbound HTTPS
and runs as unprivileged user `sparkles` (uid and gid 10001). The image is about 430 MB
(153 MB compressed; 341 MB binary) after stripping release line tables while keeping
backtrace symbol tables; pass `--build-arg KEEP_DEBUGINFO=1` to keep line tables.

A first build took 17 minutes on a 16-core machine that was busy with other work, with
8 compile jobs. The server's compilation took 11 of those minutes. BuildKit cache mounts
keep the cargo registry, the pnpm store and the cargo target directories, so a rebuild
compiles only the crates that changed. On the same machine, a rebuild without changes
took 14 seconds, and one after a change to the server crate took 5 minutes.
`SPARKLES_BUILD_JOBS=4 docker compose build` caps the parallel compile jobs on a busy
machine, and `mise run docker:build` runs the same build. The cache mounts live in
Docker's build cache, about 3.5 GB after a build, and `docker builder prune` removes
them.

### Images and variants

[Release builds](DEVELOPMENT.md#server-artifact-candidates) use the audited GNU
binary for each Linux architecture. Both the standard and OCR images include
CA certificates. On Linux, the server and CLI use bundled Mozilla roots for
HTTP, including OTLP HTTP and S3, when the default system store is absent or empty.
Restart the process after installing a system store to refresh that choice.

Setting `SSL_CERT_FILE` or `SSL_CERT_DIR` disables the bundled fallback. Client
construction fails if the configured paths supply no usable roots. Extra PEM
roots for outbound requests and a replica's `ca_file` also suppress the fallback.
They supplement the native store when one exists.

The `Dockerfile` builds two images. The default target is the image described above. The
`ocr` target builds the server with the `pdf-ocr` feature and adds PDFium and ONNX
Runtime as shared libraries:

```sh
docker build -t registry.example.org/sparkles:0.1.1-rc.3 .
docker build --target ocr -t registry.example.org/sparkles:0.1.1-rc.3-ocr .
docker push registry.example.org/sparkles:0.1.1-rc.3
docker push registry.example.org/sparkles:0.1.1-rc.3-ocr
```

The OCR image downloads PDFium from bblanchon/pdfium-binaries (release `chromium/7988`,
the one pdf-inspector's PDFium binding is tested with) and ONNX Runtime 1.30.0 from
Microsoft's releases. The build checks both archives against sha256 sums recorded in the
`Dockerfile` and fails when they differ. The libraries are in `/usr/local/lib/sparkles`,
their license notices in `/usr/share/doc/pdfium` and `/usr/share/doc/onnxruntime`.
`PDFIUM_LIB_PATH` and `ORT_DYLIB_PATH` point the server at them, so `--pdfium-lib` and
`--onnxruntime-lib` are not needed. OCR still needs the PP-OCR models, which the server
never downloads. Mount their directory and pass `--pdf-ocr-models DIR`, as described in
[Ingesting documents in the server](#ingesting-documents-in-the-server). The OCR image is
about 37 MB larger than the default one.

Both targets build on Debian 13 (trixie) by default. `DEBIAN_RELEASE=bookworm` selects
Debian 12 for the builders and the runtime image together, so the binary always runs on the
glibc it was linked against. Any combination of release and target works:

| Image | Debian 13 (default) | Debian 12 |
|---|---|---|
| Standard | `docker build -t sparkles .` | `docker build --build-arg DEBIAN_RELEASE=bookworm -t sparkles:bookworm .` |
| OCR | `docker build --target ocr -t sparkles:ocr .` | `docker build --build-arg DEBIAN_RELEASE=bookworm --target ocr -t sparkles:ocr-bookworm .` |

Compose reads the same name from the environment or `.env`, as in
`DEBIAN_RELEASE=bookworm docker compose build`. Each release keeps its own cargo target
cache, so the first build after a switch compiles everything. Debian 12 receives only
long-term support updates until June 2028, while Debian 13 has regular security support
until August 2028. Released images use Debian 13. An image on Debian 12 suits a site that
standardizes on that release.

`--build-arg FEATURES="..."` sets the cargo features of `sparkles-server` that both builds
add to the standard defaults, and defaults to empty. Local embeddings, encrypted
repositories and OCR code are already in the standard binary. OCR libraries and
models remain separate runtime inputs. `--build-arg NO_DEFAULT_FEATURES=1` starts
from no default features, as `cargo build`
does. Compose passes `SPARKLES_FEATURES` as `FEATURES`, and an empty value keeps
the standard capabilities. The two server builds keep separate cargo
target directories in the build cache, so building both does not recompile either one
from scratch.

### Nix images and binaries

The Nix flake builds the same images without Docker on x86_64 and arm64 Linux.
`nix build .#image` and `nix build .#image-ocr` write a script to `./result` that streams
the image as a Docker archive. `docker load` reads the stream, and `skopeo` copies it to a
registry or converts it to an OCI archive:

```sh
nix build .#image
./result | docker load                                    # sparkles:0.1.1-rc.3
nix build .#image-ocr
./result | docker load                                    # sparkles:0.1.1-rc.3-ocr
./result | skopeo copy docker-archive:/dev/stdin docker://registry.example.org/sparkles:0.1.1-rc.3-ocr
./result | skopeo copy docker-archive:/dev/stdin oci-archive:sparkles-ocr.tar
```

`nix build .#sparkles` builds the release binary of these images with the UI, on macOS too,
and `nix build .#sparkles-cli` builds it without the UI. Both put it at
`result/bin/sparkles`. The binary depends on libraries in the Nix store, so
`nix copy --to ssh://HOST .#sparkles` moves it to another machine. Hosts without Nix use
the [release archives](DEVELOPMENT.md#server-artifact-candidates).

`skopeo` needs a containers `policy.json`, which most distributions install and some hosts
that take it from nixpkgs lack.

The two Nix images hold the same server binary, since OCR support is a default feature.

The Nix OCR image takes PDFium and ONNX Runtime from nixpkgs (`pdfium` and
`onnxruntime`). It is about 700 MB, against about 390 MB for the Nix default image, because
nixpkgs builds ONNX Runtime with OpenVINO and its other dependencies. The Nix images hold no
Debian packages and no shell, so they have no `sparkles-healthcheck` script. Their health
check runs `sparkles server ready` on port 3030 directly, and `SPARKLES_HEALTHCHECK_PORT` and
`SPARKLES_HEALTHCHECK_URL` have no effect on it.

### Compose profiles

Both server profiles mount `sparkles-data` at `/var/lib/sparkles` and store
mutable state in its `catalog` child. The read-only `--config` directory
defaults to `./deploy/config`. Follow the [migration instructions](../deploy/README.md#container-storage-and-upgrades)
before upgrading an existing volume.

`compose.yaml` has two services that only run when their profile is named, so
`docker compose up` is unchanged.

The `ocr` profile adds `sparkles-ocr`, the same server from the `ocr` image, with the
PP-OCR models of `./ocr-models` mounted at `/ocr-models`. It uses the same data volume
as `sparkles`, and the two must never run together, so stop one before you start the
other:

```sh
docker compose stop sparkles
docker compose --profile ocr up --build -d sparkles-ocr
```

The `models-pull` profile adds a one-shot service that fetches the pinned snapshots of
`./models-manifest.json` into the volume `sparkles-models`. Both server services mount
that volume read-only at `/models` and set `SPARKLES_MODELS_DIR=/models`, so a `local`
provider finds the snapshots there. The images build with the `embed-local` feature
unless `SPARKLES_FEATURES` names other features:

```sh
docker compose --profile models-pull run --rm models-pull
```

### Network exposure in a container

A published port cannot reach a loopback listener inside a container, so the image runs
`sparkles serve --host 0.0.0.0`. Without `--auth-config`, the server refuses to start on
that address unless `SPARKLES_ALLOW_OPEN_NETWORK=1` is set, as described in
[Network exposure](#network-exposure). `compose.yaml` sets the variable and publishes the
port on the host's loopback address only, as `127.0.0.1:3030:3030`. The server is then
reachable from the host as a server listening on the host's loopback address would be,
and not from the network. Other users of the host and other containers on the same
Docker network can still reach it. `SPARKLES_PORT=8080 docker compose up -d` publishes it
on another host port.

Browsers reach the server as `localhost` or `127.0.0.1`, which an open server answers,
so the UI works through the published port without further flags. The host and origin
checks of an open server stay on. Requests usually arrive from the address of Docker's
bridge gateway rather than the client's, so limits per client address
(`--rate-limit`) count every client as one.

Without Compose, the same container runs like this. Without the variable or
`--auth-config`, it exits at once with the server's explanation.

```sh
docker build -t sparkles .
docker run -d --name sparkles -p 127.0.0.1:3030:3030 -v sparkles-data:/data \
  -e SPARKLES_ALLOW_OPEN_NETWORK=1 --stop-timeout 30 sparkles
```

### Authentication in a container

Turn on authentication before you publish the port beyond the host's loopback address,
or when you do not trust every user and container on the host. Write an auth
configuration as described in [API.md](API.md#configuration). The image hashes passwords
for it:

```sh
docker compose run --rm -T sparkles auth config hash < password.txt
```

Then mount the file, pass `--auth-config` and remove `SPARKLES_ALLOW_OPEN_NETWORK`.
`compose.yaml` has the lines for both commented out. With them in place, the service
reads:

```yaml
    command: [serve, --data-dir, /var/lib/sparkles/catalog, --host, 0.0.0.0, --port, "3030",
              --log-format, "${SPARKLES_LOG_FORMAT:-text}",
              --config, /etc/sparkles/config/sparkles.json, --auth-config, /etc/sparkles/auth.toml]
    volumes:
      - sparkles-data:/var/lib/sparkles
      - ./deploy/config:/etc/sparkles/config:ro
      - ./auth.toml:/etc/sparkles/auth.toml:ro
```

The file must be readable by uid 10001 and should not be readable by others, so run
`chown 10001:10001 auth.toml && chmod 600 auth.toml` on the host. With authentication on,
`ports` can publish the port on every interface, as `"3030:3030"` does. Serve it over
HTTPS, because plain HTTP sends passwords and tokens in the clear. Use a reverse proxy in
front of the container, or `--tls-cert` and `--tls-key` on mounted files ([TLS](#tls)).

The image's health check runs `sparkles server ready`, which asks for `/api/v1/server/ready` over plain HTTP
and then over HTTPS. On the loopback address it accepts the server's certificate without
checking the name, since the certificate names the public host. A server with
`--tls-client-auth required` also needs `SPARKLES_TLS_IDENTITY` in the container's
environment, with a mounted client certificate and key.
`SPARKLES_HEALTHCHECK_PORT` sets the port when `serve` listens on another one than 3030.
`SPARKLES_HEALTHCHECK_URL` sets the whole target, such as `https://127.0.0.1:8443`.

### Configuring the container

Other `serve` flags go into the `command` list of `compose.yaml`. Files that a flag
names, such as a `--text` or `--validate` configuration or a `--load-dir` directory, are
mounted into the container like the auth configuration. The compose file reads a few
variables from the environment or from an `.env` file next to it:

| Variable | Default | Meaning |
|---|---|---|
| `SPARKLES_PORT` | `3030` | The host port, on `127.0.0.1`. |
| `RUST_LOG` | the server's default filter | The log filter. |
| `SPARKLES_LOG_FORMAT` | `text` | `text` or `json`, passed as `--log-format`. |
| `SPARKLES_BUILD_JOBS` | all cores | Parallel compile jobs of the image build. |

The server logs to stderr, which `docker compose logs` shows. The container's health
check asks for `GET /api/v1/server/ready` every 30 seconds, and every 2 seconds during the first five
minutes until the first success, so that a large database can open first. The container
is therefore unhealthy, but keeps running, while a dataset is failed, unless the server
has `--ready-ignore-failed`. On
`docker compose down` or `docker stop`, the server gets SIGTERM and finishes the
requests in flight within `--shutdown-grace` (20 seconds). `compose.yaml` waits 30
seconds before it kills the server.

Request bodies are spooled to `/tmp` in the container's writable layer. For uploads of
several gigabytes, mount a volume at `/tmp`. The commented `deploy.resources` block of
`compose.yaml` limits CPU and memory. Keep `--query-memory-mb`, `--max-mem-dataset-mb`
and `--vector-memory-mb` below the memory limit, so that a budget refuses a large request
before the kernel ends the container.

Commands other than `serve` run in the same image. The CLI can talk to the running
server from inside its container:

```sh
docker compose exec sparkles sparkles query --server http://localhost:3030 --dataset films \
  'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
docker compose run --rm sparkles help    # a new container with the same image and volume
```

### Upgrading the container

Pull new source changes and rebuild the container against the existing data volume.

```sh
git pull
docker compose up --build -d
```

Compose rebuilds the image and replaces the container, and the volume keeps the data.
Take a backup or snapshot and check format compatibility with `sparkles tools version --verbose`
or `sparkles dataset migrate --data-dir <DIR> --check` before upgrading across minor `0.x` versions.

Each build reads a range of dataset versions. The `minimumReader` field in `dataset.json`
names the oldest reader that can open the database, and this build accepts 5 to 21. It
refuses a higher value because the database needs a newer build. It refuses a lower value,
or a file without the field, because the database predates the supported formats.

Opening a supported database for writing records the build in `writtenBy` and keeps
`minimumReader` as it is. Enabling a feature that needs a later reader raises the value,
such as 6 for graphs managed through `managed.json`, 7 for durable source holds in
`holds.json` and 21 for the output graphs of views in `view-graphs.json`. Builds that do not read the new value then refuse the database.

To move a refused database to this build, or to return to an older build, dump it with
`sparkles dump` from a build that reads it and load the dump with the target build.
[Upgrading databases](#upgrading-databases) describes the supported versions and
`sparkles dataset migrate`.

### Backing up the container's data

The `sparkles-data` volume holds the dataset registry, the databases and the server's
own state. Docker names it after the Compose project, such as `sparkles_sparkles-data`.
Backup repositories ([Backup repositories](#backup-repositories)) work in the container
as on a host. To back up to a directory of the host, mount it and a backup configuration
that names it:

```toml
version = 1

[repositories.local]
type = "fs"
path = "/backups"
```

```yaml
    environment:
      SPARKLES_BACKUP_CONFIG: /etc/sparkles/backup.toml
    volumes:
      - sparkles-data:/var/lib/sparkles
      - ./deploy/config:/etc/sparkles/config:ro
      - ./backups:/backups
      - ./backup.toml:/etc/sparkles/backup.toml:ro
```

The host directory must be writable by uid 10001 (`chown 10001:10001 backups`). Backups
are then taken through the UI, the API or the configuration's policies, and an S3
repository works the same way without the mount. Copying the volume's files is a
consistent backup only while the server is stopped:

```sh
docker compose stop
docker run --rm -v sparkles_sparkles-data:/data:ro -v "$PWD":/out debian:trixie-slim \
  tar -C /data -czf /out/sparkles-data.tar.gz .
docker compose start
```

## Kubernetes (Helm)

[Install](#installing-the-chart) · [Secrets](#settings-models-and-secrets) · [Reload](#configuration-reload) · [Local models](#local-models) · [OCR](#ocr-in-kubernetes) · [Upgrades](#upgrades-and-backups) · [Resources](#resources)

The Helm chart in `deploy/helm/sparkles` runs the server as a StatefulSet with one pod
and a ReadWriteOnce data volume. Sparkles keeps each database on local disk with a single
writer, so the chart never runs a second replica, and an upgrade stops the old pod before
the new one starts. The chart does not deploy [read replicas](specs/F10-replication.md).
[The chart's README](../deploy/helm/sparkles/README.md) lists every value.

### Installing the chart

The chart defaults to `ghcr.io/kclejeune/sparkles` at its application version.
For an unpublished version, [build an image](#images-and-variants) and push it
to a registry the cluster can reach. Set the repository and tag as shown below.
Prepare an `auth.toml` file before creating the Secret. For the Ingress
example, supply the matching host, controller and TLS Secret in the namespace.

```yaml
# values.yaml
image:
  repository: registry.example.org/sparkles
  tag: "0.1.1-rc.3"
auth:
  enabled: true
  existingSecret: sparkles-auth      # key auth.toml
ingress:
  enabled: true
  className: nginx
  hosts:
    - host: sparql.example.org
      paths: [{path: /, pathType: Prefix}]
  tls:
    - hosts: [sparql.example.org]
      secretName: sparql-tls
```

```sh
kubectl create namespace sparkles
kubectl -n sparkles create secret generic sparkles-auth --from-file=auth.toml
helm install sparkles deploy/helm/sparkles -n sparkles -f values.yaml
kubectl -n sparkles port-forward svc/sparkles 3030:3030   # UI at http://localhost:3030/ui/
```

The server listens on the pod's address, so the chart refuses to render until you choose
between authentication and an open server. `auth.enabled` with an auth configuration is
the first. `server.allowOpenNetwork=true` is the second, and it lets every client that
reaches the Service read, write and administer every dataset, as described in
[Network exposure](#network-exposure). The chart passes the Service's DNS names, the
Ingress hosts and the HTTPRoute host names as `--public-host`, so the host checks of an
open server accept them. `server.publicHosts` adds other names. Behind an Ingress
controller with authentication on, add `--rate-limit-trusted-proxy` with the controller's
pod network to `server.extraArgs`, so that rate limits count clients rather than the
proxy.

`ingress` and `httpRoute` are both off by default. `httpRoute` creates a Gateway API
`HTTPRoute` for the `parentRefs` you give it, and its `hostnames` are passed as
`--public-host` too.

The pod runs as uid 10001 with a read-only root filesystem, no privilege escalation and
every capability dropped. The server writes only to the data volume and to `/tmp`, an
emptyDir where large request bodies are spooled. `tmp.sizeLimit` bounds it.

The probes need no credentials and follow the model of
[endpoints and operations](#endpoints-and-operations):

- The startup and liveness probes use `GET /api/v1/server/live`, so Kubernetes never restarts a server
  that is still opening datasets or is degraded. The startup probe runs every 5 seconds.
- The readiness probe uses `/api/v1/server/ready`, so the Service sends requests only once the
  datasets are open. A dataset that failed to open keeps the server unready. Add
  `--ready-ignore-failed` to `server.extraArgs` to keep routing requests to the others.

`terminationGracePeriodSeconds` (40) must be longer than `server.shutdownGrace` (20), so
that requests in flight can finish after SIGTERM. The chart refuses values where it is
not.

### Settings, models and secrets

The values `settings`, `models.config` and `rateLimits` are written as JSON into the
chart's ConfigMap. The server reads them as `--settings`, `--model-config` and
`--rate-limit-config`, and an empty value passes no flag. These files hold no secrets. A
provider's API key is named in the model configuration (`"apiKey": {"secret": "openai"}`)
and comes from an existing Secret through `models.secrets`:

```yaml
settings:
  defaults:
    assistant: {enabled: true}
models:
  config:
    models:
      providers:
        openai:
          kind: openai
          endpoint: https://api.openai.com/v1
          apiKey: {secret: openai}
      roles:
        draft: [{provider: openai, model: gpt-6-luna}]
  secrets:
    openai: {secretName: model-keys, key: openai}
```

Each entry becomes `--model-secret openai=file:/run/secrets/sparkles/models/model-keys/openai`
with the Secret mounted read-only. The server reads the file at each request, so a
rotated key takes effect without a reload.

The auth and backup configurations come from `auth.existingSecret` or
`backup.existingSecret`, from an existing ConfigMap, or from the inline TOML of
`auth.config` or `backup.config`. The chart renders inline TOML into a Secret, never into
the ConfigMap, because an auth configuration may hold password and token hashes. An
existing ConfigMap suits an auth configuration without hashes, such as one whose users
log in through an OIDC public client.

### Configuration reload

Kubernetes updates mounted ConfigMaps and Secrets by swapping symlinks without signaling
the process, so `serve` polls `--settings`, `--model-config`, `--auth-config`,
`--backup-config`, `--rate-limit-config`, `--replication-config` and `--peer-roster-file`
every 2 seconds on Unix. Once contents change and stabilize for one second, it triggers a
SIGHUP-equivalent reload and logs changed files; invalid files log an error and keep the
running configuration.

After `helm upgrade`, kubelet syncs volumes within its sync period (usually under two
minutes). The chart mounts each ConfigMap and Secret as a directory because Kubernetes
never updates `subPath` mounts.

The watch works outside Kubernetes too. `--watch-config=false` or
`SPARKLES_WATCH_CONFIG=0` turns it off. The chart leaves the watch setting to a unified
document by default. Set `server.watchConfig=false` to disable watching even
when the only reloadable file comes through `server.extraArgs`.

The `restartOnConfigChange=true` setting adds a checksum of the rendered
ConfigMap and inline Secrets to the pod's annotations instead, so that a
changed value restarts the pod. It does not cover existing Secrets and ConfigMaps.

### Local models

Local embedding models are data. The image never contains them, and the server reads
them from its model store (`--models-dir`, `<data>/models` by default) as snapshots
pinned to a revision. `models.delivery` chooses how the snapshots reach the store, and
each choice other than `none` needs a build that has the `sparkles ai models` command.

`download` passes `--models-download on`, and the server fetches the pinned snapshots
that the model configuration names when it first needs them. The store is
`<data>/models` on the data volume, or a PVC of its own with
`models.persistence.enabled`. The pod then needs outbound access to Hugging Face.

`pull` keeps the server offline. An init container runs
`sparkles ai models pull --manifest` with the manifest from `models.manifest`, and the
server mounts the store read-only with `--models-download off`. Snapshots that are
already present and verified need no network, so with `models.persistence.enabled` only
the first start downloads. Without it, the store is an emptyDir that each start fills
again. `server.extraEnv` reaches the init container too, for `HF_TOKEN` or a proxy.

```yaml
models:
  delivery: pull
  manifest:
    models:
      - repo: Qwen/Qwen3-Embedding-0.6B
        revision: <40-hex commit>
  persistence: {enabled: true, size: 5Gi}
```

`image` mounts an OCI model store as a read-only image volume so nodes pull and cache it
like any image. Image volumes require Kubernetes 1.31+ with `ImageVolume` (beta/default
in 1.35, stable in 1.36), containerd 2.1+ or CRI-O 1.31+, and Kubernetes 1.33+ for the
chart's `subPath` mount on `models.image.path`.

Where image volumes are unavailable, `imageCopy` runs an init container (`sh` and `cp`
from the model image) to copy the store into an `emptyDir` or PVC before startup. Build
the image from a store populated by `sparkles ai models pull`:

```sh
sparkles ai models pull Qwen/Qwen3-Embedding-0.6B@<40-hex commit> --dir models
cat > Containerfile <<'EOF'
FROM busybox:1.37.0
COPY models /models
EOF
docker build -f Containerfile -t registry.example.org/sparkles-models:qwen3-0.6b .
docker push registry.example.org/sparkles-models:qwen3-0.6b
```

```yaml
models:
  delivery: image            # or imageCopy
  image:
    reference: registry.example.org/sparkles-models:qwen3-0.6b
```

### OCR in Kubernetes

`ocr.enabled` runs the OCR image variant, whose tag defaults to the server's tag with
`-ocr` appended, and passes `--pdf-ocr-models`. The PP-OCR models come from an existing
PVC (`ocr.models.existingClaim`, with `ocr.models.subPath`) or from an OCI image mounted
as an image volume (`ocr.models.imageReference`). The server never downloads them.

### Upgrades and backups

`helm upgrade` with a new `image.tag` replaces the pod. The StatefulSet stops the old pod
before it starts the new one, so the service is down while the new server opens the
datasets. Take a backup or volume snapshot and verify format compatibility before
upgrading across minor `0.x` versions, as described in
[Upgrading the container](#upgrading-the-container).

The data PVC survives `helm uninstall` and a scale-down
(`persistence.retentionPolicy`), and so does the models PVC. Take backups with backup
repositories ([Backup repositories](#backup-repositories)). Give `backup.existingSecret`
a backup configuration, and use an S3 repository, or mount a volume for an `fs`
repository with `extraVolumes` and `extraVolumeMounts`. A snapshot of the data PVC is a
consistent backup only while the pod is stopped
(`kubectl scale statefulset sparkles --replicas 0`).

### Resources

The defaults request 500m CPU and 1 GiB and limit memory to 4 GiB. Size the memory limit
above the query budgets (`--query-memory-mb`, `--max-mem-dataset-mb`,
`--vector-memory-mb`), so that a budget refuses a large request before the kernel ends
the container. Add the local models that the server loads. Qwen3-Embedding-0.6B takes
about 1.2 GB in bf16 while it is loaded. With OCR, add the PP-OCR models and ONNX
Runtime's working memory for each of the `--pdf-workers` conversions that run at once.
Each conversion runs in a child process that may use up to `--convert-memory` (2 GiB by
default), so the container's limit should leave room for `--pdf-workers` of them.

## Deploying on NixOS

[Credentials](#model-providers-and-credentials) · [Embeddings](#local-embedding-models-on-nixos) · [Dataset settings](#declarative-dataset-settings) · [Shutdown](#shutdown)

The flake's `nixosModules.default` provides `services.sparkles`, which runs the server
as a hardened systemd service. [DEVELOPMENT.md](DEVELOPMENT.md#nix) lists the packages
and other flake outputs. The service keeps its state in `/var/lib/sparkles`: the dataset
registry, databases created from the UI or admin API, and backups. The module can put an
nginx virtual host in front of the server, which you then extend through the usual
`services.nginx.virtualHosts.<name>` options:

```nix
{
  inputs.sparkles.url = "github:kclejeune/sparkles";
  outputs = { nixpkgs, sparkles, ... }: {
    nixosConfigurations.host = nixpkgs.lib.nixosSystem {
      modules = [
        sparkles.nixosModules.default
        {
          services.sparkles = {
            enable = true;
            datasets = {
              wiki = { };                       # persistent: /var/lib/sparkles/declarative/wiki
              scratch.type = "mem";
              archive.path = "/srv/rdf/archive"; # an existing database directory
            };
            queryTimeout = 120;
            resultCacheMb = 1024;
            # users, tokens, OIDC (docs/API.md); a secret, never in the Nix store
            auth.configFile = "/run/secrets/sparkles-auth.toml";
            # readOnly = true; allowService = false; unionDefaultGraph = true;
            nginx = {
              enable = true;
              virtualHost = "sparql.example.org";
            };
          };
          # standard nginx semantics: TLS, extra locations …
          services.nginx.virtualHosts."sparql.example.org" = {
            enableACME = true;
            forceSSL = true;
          };
          security.acme.acceptTerms = true;
          security.acme.defaults.email = "admin@example.org";
        }
      ];
    };
  };
}
```

The server listens on `127.0.0.1:3030` by default (`listenAddress`, `port`,
`openFirewall`). Any other `listenAddress` needs `auth.configFile` or
`allowOpenNetwork = true`, and an assertion checks this. The nginx location sets:

* `client_max_body_size` to `nginx.clientMaxBodySize` (default 4g), for bulk uploads;
* proxy timeouts to `queryTimeout + 30` seconds;
* request/response buffering off, so large uploads and results stream through;
* `X-Forwarded-For` to the client's address (`$remote_addr`, replacing whatever the
  client sent), and `Forwarded` to nothing.

The server always trusts nginx for `X-Forwarded-For`, whether or not `rateLimits` is
set. It passes `--rate-limit-trusted-proxy` for 127.0.0.1 and ::1, or `unix` with
`unixSocket`. Failed logins and rate limits therefore count each client rather than
nginx. Behind another proxy or CDN, set up nginx's realip module so that `$remote_addr`
is the client.

`loadDir` passes `--load-dir`, so `LOAD <file:…>` over HTTP may read from that
directory only. The service gets the directory read-only. It must not contain `dataDir`
or lie under `/tmp`.

`mcp.enable = true` passes `--mcp` and serves the [MCP tools](#over-http) at `/mcp`.
`mcp.allowUpdate` passes `--mcp-allow-update`, and `mcp.datasets` passes one
`--mcp-dataset` per name or pattern. Other `--mcp-*` flags go in `extraArgs`.

`metrics.fusekiNames = true` passes `--metrics-fuseki-names`, and
`metrics.listenAddress = "127.0.0.1:9464"` passes `--metrics-addr` for a scrape port of
its own. The firewall is not opened for that port.

With `auth.configFile`, the service starts with `--auth-config`, and
`systemctl reload sparkles` re-reads the file (SIGHUP). Keep the file out of the Nix
store (agenix, sops-nix), owned by the `sparkles` user. Do not also set nginx
`basicAuthFile`. nginx would forward its own `Authorization` header, which Sparkles
would then reject. `unixSocket` makes the server listen on a Unix socket that nginx
proxies to, so trusted proxy headers can be limited to it (`proxy.trusted = ["unix"]`).

`tls.certFile` and `tls.keyFile` pass `--tls-cert` and `--tls-key` for a server that
serves HTTPS itself. `systemctl reload sparkles` re-reads them, and the server also
notices when they change. The service user must be able to read both files. For a
certificate from `security.acme`, add the user to the certificate's group, for example
`users.users.sparkles.extraGroups = [ "acme" ]`. With `nginx.enable` as well, nginx
connects to the server over https. The key file must lie outside the Nix store.

`services.sparkles.config` renders a public version 1 JSON document in the Nix
store. Alternatively, `configFile` names a JSONC or YAML document. `configFiles`
appends disjoint documents in order. `lockConfig` passes `--lock-config`.
`secretsKey` accepts `file:/run/secrets/key` or `ring-file:/run/secrets/ring`
instead of the activation-time systemd credential `secretsKeyFile`. Only
references belong in Nix expressions.

The module derives the listener, data directory and shutdown budget from
inline server settings. Explicit listener and storage options must agree
with the document. With external files, match the listener and data directory
to the module options so systemd and the firewall use the correct paths and
ports. A unified document controls the query timeout and shutdown grace unless
the module sets either explicitly. For a long grace in an external file, set
`shutdownGrace` to the same value to extend the systemd stop timeout.

`backup.settings` and `replication.settings` generate TOML in the Nix store.
Each accepts `configFile` instead of inline settings. Use credential references
in those files and keep token and key files outside the store. Supply private
file names as absolute strings such as `"/run/secrets/replica"`. Both modules
reject Nix path literals in inline declarations because serialization can
copy the referenced files into the store. The public policy files themselves
may live in the store. The command `systemctl reload sparkles` reads them again.

`backup.maxTasks` passes `--backup-max-tasks`. `backup.fsRoots` lists the
directories of `fs` repositories. The module creates them for the service user and makes
them writable, while the service sees the rest of the file system read-only:

```nix
services.sparkles.backup = {
  configFile = "/run/secrets/sparkles-backup.toml";  # [repositories.local] path = "/srv/backups/sparkles/local"
  fsRoots = [ "/srv/backups/sparkles" ];             # also [api] fs_roots, for API registrations
  maxTasks = 1;
};
```

On Linux the flake's packages are built with `backup-encryption`, so the service can
open [encrypted repositories](#encrypted-repositories-in-the-server). Pass each key as a
systemd credential with `LoadCredential`. systemd copies the file into the service's
`$CREDENTIALS_DIRECTORY` at the start, so the file can stay readable by root alone, such
as a sops-nix secret, and no key enters the Nix store. The backup config file then names
the key with a `credential` source:

```nix
systemd.services.sparkles.serviceConfig.LoadCredential = [
  "backup-online:/run/secrets/backup-online"
  "backup-recovery:/run/secrets/backup-recovery"
];
```

```toml
[repositories.secure.encryption]
keys = [
  { label = "online", key = { source = "credential", name = "backup-online" } },
  { label = "recovery", key = { source = "credential", name = "backup-recovery" } },
]
```

The server seals the keys that administrators store at runtime through
`sparkles server secrets set` or the UI, as [Model secrets](API.md#model-secrets) describes.
Without `secretsKeyFile` it seals them with a key that it generates in the data
directory, `/var/lib/sparkles/secrets.key`. `secretsKeyFile` keeps the key outside the
data directory instead. The module passes the file with `LoadCredential` and the server
reads it with `--secrets-key credential:secrets-key`. Values stored before are sealed at
the next start, and values sealed with a generated key need
`sparkles server secrets rekey --data-dir /var/lib/sparkles --new-key file:PATH` with the service
stopped before the server starts with the new key:

```nix
services.sparkles.secretsKeyFile = config.sops.secrets."sparkles-secrets-key".path;
```

`maxTasks` and `maxClones` pass `--max-tasks` and `--max-clones`. The options under
`compaction.auto` control server-wide [automatic compaction](#automatic-compaction):
`compaction.auto.enable = false` passes `--no-auto-compact`, and
`compaction.auto.maxRunning` passes `--auto-compact-max-running`. Per-dataset
thresholds are configured through `PUT /api/v1/datasets/{ds}/settings/compaction`:

```nix
services.sparkles = {
  maxClones = 1;
  compaction.auto = {
    enable = true;
    maxRunning = 1;
  };
};
```

### Model providers and credentials

`services.sparkles.models.settings` generates the operator's model configuration
and passes it to the server. Use the JSON field names from
[Model providers](API.md#model-providers), including provider defaults, per-model
options, ordered role lists and routing settings:

```nix
services.sparkles.models = {
  settings = {
    providers.claude = {
      kind = "anthropic";
      endpoint = "https://api.anthropic.com";
      apiKey.secret = "anthropic";
      contextTokens = 100000;
      maxOutputTokens = 4096;
    };
    roles = {
      draft = [ { provider = "claude"; model = "claude-haiku-5-5"; } ];
      extract = [ {
        provider = "claude";
        model = "claude-sonnet-5-5";
        maxOutputTokens = 8192;
      } ];
    };
  };
  secrets.anthropic.file = config.sops.secrets."anthropic-api-key".path;
};

sops.secrets."anthropic-api-key" = {
  owner = config.services.sparkles.user;
  group = config.services.sparkles.group;
  mode = "0400";
};
```

The module generates the settings as `/etc/sparkles/models.json`. A change reloads
the service with SIGHUP instead of restarting it, and requests in flight keep the
configuration they started with. The bare object above and the JSON schema's `models`
wrapper are both supported. `models.configFile` names an existing JSON file by its
absolute path instead, and it cannot be combined with `models.settings`. After a
change to that file's contents, `systemctl reload sparkles` reads it again. With both
options `null`, the module supplies no model configuration.

`models.secrets.<name>` supplies the source for `apiKey.secret = "<name>"`. Set
exactly one of `file` (an absolute path outside the Nix store) or `environment`
(an environment variable's name). File credentials are reread at each request,
so a sops-nix or agenix rotation does not require a restart. The file must be
readable by the service user within its sandbox; home and temporary directories
are hidden. For an environment source, provide the variable at runtime through
`systemd.services.sparkles.serviceConfig.EnvironmentFile`, and restart after
updating that file.

A provider behind an internal CA names the CA certificate with `tls.caCert`, as
[Internal certificates and TLS options](#internal-certificates-and-tls-options)
describes. The path must be readable by the service user, and the file is read again
for each request, so a renewed certificate needs no reload. Locking
`tls.insecureSkipVerify` keeps administrators from turning verification off at runtime:

```nix
services.sparkles = {
  models.settings.providers.internal = {
    kind = "openai";
    endpoint = "https://llm.internal.example/v1";
    apiKey.secret = "internal";
    tls.caCert.file = "/etc/ssl/certs/internal-ca.pem";
  };
  settings.server.locked = [ "models.providers.internal.tls.insecureSkipVerify" ];
};
```

The generated configuration is the declared layer. Server administrators can still
change providers and store keys at runtime, as
[Changing models and keys at runtime](#changing-models-and-keys-at-runtime) describes,
unless `services.sparkles.settings.server.locked` locks them. A common split declares
the providers in Nix, locks the parts that the deployment owns, and lets administrators
tune the rest with `sparkles config set --scope server`, `sparkles server secrets` or the **Models**
section of the UI:

```nix
services.sparkles = {
  models = {
    settings = {
      providers.claude = {
        kind = "anthropic";
        endpoint = "https://api.anthropic.com";
        apiKey.secret = "anthropic";
        budget.tokensPerDay = 2000000;
      };
      roles.draft = [ { provider = "claude"; model = "claude-haiku-5-5"; } ];
    };
    secrets.anthropic.file = config.sops.secrets."anthropic-api-key".path;
  };
  # the endpoint, the routing and the key stay as deployed; budgets, models and
  # role lists can change at runtime
  settings.server.locked = [
    "models.providers.claude.endpoint"
    "models.routing"
    "secrets.anthropic"
  ];
};
```

An administrator can then lower the budget with
`sparkles config set --scope server models.providers.claude.budget.tokensPerDay=500000`.
The change is kept in the data directory and survives reloads, restarts and new
deployments. A change of the endpoint is refused with `409` and the code
`locked-by-config`, and `sparkles server secrets set anthropic` is refused too, since the
locked secret always reads its file. Locking `models.providers.claude` keeps the whole
provider as declared, and the build refuses a lock path that names no field, such as
`models.providers.claude.endpont`.

Only credential references belong in Nix: generated settings are in the Nix store.
The module does not copy key files into the store or read their contents during
evaluation. Do not place API keys in settings, headers or Nix service environment
values. The server validates the model schema at startup and on each reload, and a
reload that does not validate is logged while the server keeps the previous
configuration. Remove corresponding
`--model-config` and `--model-secret` arguments from `extraArgs` when migrating to
these options.

### Local embedding models on NixOS

The flake builds a model store in the Nix store from snapshot manifests, the
`sparkles-manifest.json` files that `sparkles ai models pull` writes. Each file of each
snapshot is a fixed-output download of the Hub's URL, checked against the SHA-256 in
the manifest, so the build needs no other hash and the store is read-only.
`services.sparkles.models.dir` passes it to the server as `--models-dir`:

```nix
{ inputs, pkgs, ... }:
let
  models = inputs.sparkles.legacyPackages.${pkgs.stdenv.hostPlatform.system}.modelSnapshots {
    # pulled once with `sparkles ai models pull … --dir ./models` and copied into the
    # configuration's repository
    manifests = [ ./models/minilm.sparkles-manifest.json ];
  };
in
{
  services.sparkles = {
    models.dir = models;
    models.settings.providers.embed = {
      kind = "local";
      models.minilm = {
        repo = "sentence-transformers/all-MiniLM-L6-v2";
        revision = "1110a243fdf4706b3f48f1d95db1a4f5529b4d41";
      };
    };
  };
}
```

A manifest may also be written in Nix as an attribute set with `repo`, `revision` and
`files`, each file with `path`, `size` and `sha256`. The helper takes `endpoint` for a
Hub mirror. It cannot fetch gated or private repositories, which need a mirror or a
store filled with `sparkles ai models pull` and a token.

`services.sparkles.models.download = "on"` lets the server download missing snapshots
itself. A `models.dir` outside the Nix store and the data directory is then added to
the service's writable paths, and with downloads off to its read-only paths. With
`models.dir` unset, the store is `models/` in the data directory.

The flake's `sparkles` package uses the standard Cargo defaults, including local
embeddings, encrypted repositories and OCR support. Its `features` argument adds
features to those defaults. An empty list keeps the standard runtime capabilities.
Model snapshots and OCR libraries are configured separately.

### Declarative dataset settings

The assistant stays off on every dataset until a setting turns it on, even when
`services.sparkles.models` configures providers. The standard way to turn it on for
the whole server is one line:

```nix
services.sparkles.settings.defaults.assistant.enabled = true;
```

`services.sparkles.settings` holds the settings file that
[Turning on the assistant in the server](#turning-on-the-assistant-in-the-server)
describes, written as a Nix attribute set. `defaults` applies to every dataset,
including datasets created later through the API or the UI and in-memory datasets.
`datasets.<name>` declares values for one dataset by name, and a `locked` list in
either fixes fields so that nobody can change them at runtime. The values use the
field names of the [assistant](API.md#assistant-settings),
[memory](API.md#memory-settings), ingest and [prefixes](API.md#prefixes) settings in
API.md:

```nix
services.sparkles.settings = {
  defaults = {
    assistant.enabled = true;
    # every dataset completes and writes these prefixes
    prefixes = {
      kclj = "https://kclj.io/sparkles/";
      memory = "https://kclj.io/sparkles/memory/";
    };
    # no dataset admin can let result rows or document text leave the server,
    # or rebind kclj:
    locked = [ "assistant.send" "prefixes.kclj" ];
  };
  # slurp may be declared in `datasets` or created later through the UI or the API
  datasets.slurp = {
    assistant = {
      ingest = true;
      send = "documents";
    };
    memory = {
      agentGraphs = [ "urn:x-sparkles:import/*" ];
      imports = { base = "urn:x-sparkles:import/"; extract = "server"; };
    };
  };
};
```

A dataset entry that sets a field locked in `defaults` keeps it locked at its own
value, so `slurp` above sends documents while every other dataset stays at `schema`.
The option does not create datasets. An entry whose name matches no dataset waits and
applies as soon as a dataset with that name is created, without a restart.

A declared value is a default and not a fixed value. A dataset admin can change any
field that is not locked through `PATCH /api/v1/datasets/{dataset}/settings/{kind}` or
`PUT /api/v1/datasets/{dataset}/settings/{kind}`. The server keeps the change in the dataset's directory, or in the process for an
in-memory dataset, and it overrides the declared value across reloads, restarts and
new deployments. Clearing it with `DELETE /api/v1/datasets/{dataset}/settings/{kind}?field=PATH`
brings the declared value back. A change to a locked field is refused with `409` and
the code `locked-by-config`. The module never writes into dataset directories.

The module generates `/etc/sparkles/settings.json` and passes it as `--settings`. A
change to `services.sparkles.settings` or to `services.sparkles.models.settings`
reloads the service with SIGHUP when the system switches, so the server keeps running
and keeps its runtime values. A reload during the start waits until the server has
opened its datasets.

The build runs `sparkles config check` on the generated file, together with the
generated model configuration when `models.settings` is set, so a misspelled kind, a
value the server does not accept, an `endpoint` or `apiKey` member, or a provider that
the model configuration lacks fails `nixos-rebuild` before anything is deployed. The
check reads only these two files and needs neither the network nor the data
directory. With `models.configFile`, the build does not check providers, and the
server reports a mismatch when it starts or reloads.

Datasets declared in `services.sparkles.datasets` cannot be deleted through the API,
which answers `409` with the code `declared-dataset`. Remove them from the module
instead.

`sparkles ai memory init` still installs the memory vocabulary and validation shapes when
importing harness memory.

### Shutdown

When the service stops, requests in flight get `shutdownGrace` seconds (default 20) to
finish before they are cancelled. The unit's `TimeoutStopSec` is `shutdownGrace + 15`,
which leaves time for the cancelled requests to stop and for the final flush.

The CLI goes on the system path unless `installCli = false`. The server holds a lock on
its databases, so stop the service before offline work such as `sparkles load` or
`compact`, or use the HTTP API instead.

## Home Manager

The flake's `homeModules.default` provides `programs.sparkles`, which installs the CLI
for one user and writes its configuration files. It is the client-side companion of the
NixOS module, and the package defaults to the flake's build for the host. The output
follows Home Manager's own name, `homeModules`. The flake has no home-manager input, so
importing the module adds nothing to your lock file.

The same `config`, `configFile`, `configFiles`, `lockConfig` and `secretsKey`
options as on NixOS install a `sparkles-serve` launcher when set. It starts
only on invocation and accepts additional arguments such as `--data-dir DIR`.
`backup` and `replication` each accept `settings` or `configFile` for the
launcher. The ordinary `sparkles` command keeps its client defaults.

```nix
{
  inputs.sparkles.url = "github:kclejeune/sparkles";
  outputs = { home-manager, sparkles, ... }: {
    homeConfigurations.me = home-manager.lib.homeManagerConfiguration {
      # pkgs = …;
      modules = [
        sparkles.homeModules.default
        {
          programs.sparkles = {
            enable = true;
            server = "https://sparkles.example.lan";
            memory.dataset = "slurp";
          };
        }
      ];
    };
  };
}
```

This replaces a hand-written `xdg.configFile."sparkles/memory.toml"`. The module writes
these files:

| Option | File | Read by |
| --- | --- | --- |
| `memory.server`, `memory.dataset`, `memory.settings` | `$XDG_CONFIG_HOME/sparkles/memory.toml` | `sparkles ai memory` |
| `backup.settings` | `$XDG_CONFIG_HOME/sparkles/backup.toml` | `sparkles backup`, including `backup repo` |
| `fmt.settings` | `~/.sparklesfmt.toml` | `sparkles tools fmt`, `lint` and `lsp` |

`memory.toml` is written only when `memory.dataset` or `memory.settings` is set.
`memory.server` defaults to the top-level `server`. The Home Manager `server` option
only feeds `memory.toml` and the Codex MCP entry described below. Other remote
commands support [named instances](#named-instances) and their usual server
and login settings. `memory.settings` takes any other key of
[`memory.toml`](#agent-memory), such as `skip-projects`, `transcripts`, `redact`,
`claude-dir` or `codex-dir`, and is merged over `server` and `dataset`:

```nix
programs.sparkles.memory.settings = {
  skip-projects = [ "github.com/acme/secret" ];
  redact = [ { name = "internal-token"; regex = "itk_[A-Za-z0-9]{32}"; } ];
};
```

`backup.settings` has the format of the [backup config file](API.md#backup-repositories).
The generated file lands in the world-readable Nix store, so it may name environment
variables and files that hold credentials but never the credentials themselves. The file
is read-only, so `sparkles backup repo add` and `sparkles backup repo remove` cannot edit it.
The CLI warns that the file is readable by others, which is expected for a file in the store.

`fmt.settings` writes the formatter options and the `[lint]` table to
`~/.sparklesfmt.toml`. The CLI uses the nearest config file above each input, so this
one applies to every file under the home directory without a nearer one. A project's
own `.sparklesfmt.toml` replaces it, since config files are never merged.

The module leaves [saved logins](#saved-logins) to the CLI. Run `sparkles auth login` once per
machine. A headless account can export `SPARKLES_TOKEN` instead, for example from a
secret file in its shell profile.

`memory.hooks.harnesses = [ "claude-code" "codex" ]` declares what
`sparkles ai memory setup` would merge into the agents' settings. It needs Home Manager's
`programs.claude-code` or `programs.codex` enabled. The module adds the memory hooks and
the extraction skill there, and for Codex with a server it adds the Sparkles MCP server.
`memory.hooks.briefOnly` keeps only the session start hook, and
`memory.hooks.transcripts` imports each session's transcript at its end. The flake's
`home-module` check compares these hooks with the CLI's own `setup` output.

The package installs the bash, zsh and fish completions and the man pages. Home
Manager's `programs.bash`, `programs.zsh` and `programs.fish` load completions from the
profile when their completion support is on, and `programs.man` indexes the man pages, so
the module needs no completion options of its own.
