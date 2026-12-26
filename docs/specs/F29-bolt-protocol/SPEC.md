# F29: Bolt v5 protocol bridge

> **Status:** implemented. Checks with the .NET driver, `cypher-shell` and Neo4j Browser, a
> replica test and the export comparison of §12 remain.
>
> **Roadmap:** [item 1791](../../ROADMAP-DETAILS.md#tier-4-worth-doing-not-urgent) holds the remaining checks.
>
> **User docs:** [API](../../API.md#bolt) and [Usage](../../USAGE.md#neo4j-drivers-over-bolt).
>
> Sections 1 to 15 are the design as written before implementation, and the
> [Outcome](#outcome) records what differs.

This design was written from the public Bolt protocol documentation, the Neo4j status code
reference, the Sparkles code and the specs it builds on. Those are the Cypher frontend
([F01](../F01-cypher.md)), budgets ([C01](../C01-observability-and-budgets.md)), access
control ([C09](../C09-dataset-access-control.md), [C12](../C12-graph-access-control.md)),
streaming execution ([X05](../X05-streaming-query-execution.md)), commit identity
([CI](../CI-commit-identity.md)), branches ([F09](../F09-branches-and-merges.md)) and
commit waits ([F10](../F10-replication.md)).

## 1. Summary, goals, non-goals

Neo4j's drivers, `cypher-shell` and Neo4j Browser speak Bolt, a binary protocol with
sessions, transactions and bookmarks. None of them can use the HTTP endpoint of F01. This
spec adds a Bolt listener to `sparkles serve` that accepts those clients and runs their
queries through F01's compiler, on the same snapshots, permissions and budgets as an HTTP
query.

**Goals**

1. A dedicated Bolt listener for protocol versions 5.4, 5.6 and 5.8 over TCP and TLS,
   disabled by default (§2).
2. PackStream version 1 with a defined mapping between Cypher values, RDF terms and Bolt
   structures (§3).
3. The complete Bolt v5 state machine, including pipelining, `RESET` and re-authentication
   (§4, §5).
4. One identity model. Bolt credentials resolve through the server's existing
   authenticator, and there is no Bolt user database (§5).
5. Datasets and branches as Bolt databases, commits as bookmarks, and explicit read
   transactions that pin one snapshot (§6).
6. Results that stream from the engine's cursor in the batches the client asks for, under
   the C01 budgets (§7).
7. Routing and discovery answers that let `neo4j://` URIs, `cypher-shell` and Neo4j Browser
   connect without special configuration (§8).

**Non-goals.** Cypher writes, which need a spec of their own, are refused (§6.4). Bolt
versions 1 to 4 and 6 are not negotiated. The bridge does not emulate Neo4j's
administration commands, its procedures beyond §8, impersonation, clustering or server-side
routing. It adds no SPARQL over Bolt.

## 2. Listener, framing and handshake

### 2.1 Listener and configuration

| Flag | Default | Meaning |
|---|---|---|
| `--bolt-bind ADDR:PORT` | off | Start the Bolt listener on this address. The conventional value is `127.0.0.1:7687`. |
| `--bolt-default-dataset NAME` | none | The dataset, or `dataset@branch`, for clients that name no database or name `neo4j`. |
| `--bolt-advertised-address HOST:PORT` | none | The address that `ROUTE` and `LOGON` report, for servers behind a port mapping or load balancer. |
| `--bolt-max-connections N` | `1024` | Open Bolt connections, counted from accept. |
| `--bolt-idle-timeout S` | `3600` | Close an authenticated connection with no open result or transaction after this long without a message. |
| `--bolt-transaction-idle-timeout S` | `60` | End a transaction or paused result after this long without a message. |

The exposure rules of the HTTP listener apply. A server without `--auth-config` refuses to
bind Bolt to a non-loopback address unless `--allow-open-network` is given. A
non-loopback bind without TLS logs a warning at startup, because `LOGON` then carries
credentials in the clear.

### 2.2 TLS

The Bolt listener serves TLS when `--tls-cert` and `--tls-key` are set. It does so with the server's own
certificates, reload rules, handshake limits and client-certificate settings. It then
accepts only TLS, for `bolt+s://` and `neo4j+s://` URIs. Without them it is plaintext.

The listener takes its server configuration from `sparkles-tls`, which
[item 63](../../ROADMAP-DETAILS.md) extends with the TLS 1.3 default profile, X.509 principal
mapping and the strict CNSA 2.0 profile. Bolt adds no TLS options of its own, so a profile
selected for the server applies to both listeners. A client must support the selected
profile, and drivers that cannot negotiate the CNSA 2.0 suite fail in the TLS handshake.
Until item 63 lands, the server's TLS code is in `sparkles-runtime`, speaks TLS 1.2 and
1.3, and has neither the profiles nor certificate principals. The bridge depends on item
63 for those properties and on nothing else in it.

The Bolt configuration sets no ALPN protocols and disables early data.

### 2.3 Bolt over WebSocket

Neo4j Browser and the JavaScript driver in a web page cannot open a TCP socket. They send
Bolt through a WebSocket on the same port. The listener therefore reads the first four
bytes of a connection. The bytes `60 60 B0 17` start a Bolt handshake and `47 45 54 20`,
the ASCII text `GET `, starts a WebSocket upgrade. Anything else closes the connection.

After the upgrade, the payloads of binary frames form the same byte stream as a TCP
connection. A frame boundary has no meaning, and a text frame closes the connection.

A web page is allowed to open a WebSocket to any address, so the upgrade applies the HTTP
listener's cross-site checks. The `Host` must pass the host check, or the answer is `421`.
A request with an `Origin` that is neither the server's own nor in `--cors-origin` or
`cors.origins` gets `403`. An operator who uses a hosted Neo4j Browser adds its origin
explicitly. Without this rule, any page open in the operator's browser could query an
unauthenticated loopback server.

### 2.4 Version negotiation

A client sends the identification bytes and four 32-bit proposals in order of preference.
The server walks the proposals in that order.

* A proposal `00 RR mm 05` names minor versions `mm - RR` to `mm` of Bolt 5. The server
  picks the highest of 5.8, 5.6 and 5.4 in that range and answers `00 00 mm 05`.
* The proposal `00 00 01 FF` asks for handshake manifest version 1. The server answers with
  `00 00 01 FF`, the count `03`, the offers `00 00 08 05`, `00 00 06 05` and
  `00 00 04 05`, and the capability mask `00`. The client then sends its chosen version and
  a capability mask, which must be zero.
* No match, or a manifest choice that was not offered, gets `00 00 00 00` or a closed
  connection respectively.

Bolt 5.5 was never negotiated by a Neo4j server. A client whose newest version is 5.7
agrees on 5.6, because its range proposal covers both.

| Version | What the bridge does differently |
|---|---|
| 5.4 | `TELEMETRY` exists. Notifications are in `notifications`, filtered by `notifications_disabled_categories`. |
| 5.6 | GQL status objects replace notifications in `statuses`, filtered by `notifications_disabled_classifications`. |
| 5.8 | `FAILURE` carries `gql_status`, `description`, `diagnostic_record` and `cause` with `neo4j_code`. `LOGON` returns `advertised_address`, and a transaction without a requested database returns the resolved `db`. |

### 2.5 Chunked messages

A message is a sequence of chunks, each with a 16-bit big-endian length, and ends with a
zero-length chunk. A zero-length chunk between messages is a keep-alive and is ignored.
Each reassembled message holds exactly one PackStream structure, and trailing bytes are a
protocol error.

The server writes chunks of at most 65,535 bytes and packs several small messages into one
socket write. While a request runs without output, it sends a keep-alive chunk at least
every 30 seconds between messages, and it advertises `connection.recv_timeout_seconds` as
120.

## 3. PackStream v1 and values

### 3.1 Codec

The codec implements Null, Boolean, Integer, Float, Bytes, String, List, Dictionary and
Structure of PackStream version 1. It writes the shortest encoding of each value and
accepts every valid encoding. Reserved markers, invalid UTF-8, duplicate dictionary keys
and dictionary keys that are not strings are errors.

The decoder reads from a complete message. It checks a declared length against the bytes
that remain before it allocates, so a header that claims four billion elements allocates
nothing. Nesting is limited to 64 levels, and decoded values are charged at their in-memory
size, because a one-byte Null can occupy many bytes once decoded.

### 3.2 Values sent to the client

F01's result shaper returns typed Cypher values, and the bridge encodes them without going
through JSON. Names follow [F01 §3.3](../F01-cypher.md#33-names-in-results) and multi-valued
properties follow [F01 §4.4](../F01-cypher.md#44-multi-valued-properties).

| Cypher value or RDF term | Bolt value |
|---|---|
| null | Null |
| `xsd:boolean` | Boolean |
| `xsd:integer` and derived types | Integer within the signed 64-bit range, otherwise a String (§3.3) |
| `xsd:double`, `xsd:float` | Float, including `NaN` and the infinities |
| `xsd:decimal` | Float, rounded to the nearest double |
| `xsd:string`, `rdf:langString`, `rdf:dirLangString` | String without the language tag |
| `xsd:date` without a timezone | `Date` (`44`) |
| `xsd:time` with and without a timezone | `Time` (`54`) and `LocalTime` (`74`) |
| `xsd:dateTime` with and without a timezone | `DateTime` (`49`) and `LocalDateTime` (`64`) |
| `xsd:duration` and its two subtypes | `Duration` (`45`) |
| Any other datatype, or an ill-typed literal | String with the lexical form |
| List and Map | List and Dictionary |
| Node | `Node` (`4E`) |
| Relationship | `Relationship` (`52`) |
| Path | `Path` (`50`) of `Node` and `UnboundRelationship` (`72`) values |

`DateTime` carries the UTC instant and the offset in seconds, as Bolt 5.0 and later define
it. A `Duration` holds the months of the XSD value, and its seconds split into days of
86,400 seconds, seconds and nanoseconds, because XSD does not distinguish `P1D` from
`PT24H`. WKT literals stay strings, and the bridge never sends `Point2D` or `Point3D`.

A node's `element_id` is `elementId()` of [F01 §5.4](../F01-cypher.md#54-expressions-and-functions),
which is an IRI or a blank-node label. A relationship's is a triple term in N-Triples
syntax, which contains the relationship's triple and its reifier when it has one.

No two entities of a transaction share an `element_id`. A reifier that annotates two triples
gives two relationships with different identifiers, and the same reifier returned as a node
has a third. The identifiers are stable, can be parsed back into the entity and work as
query parameters. A relationship's `start_node_element_id` and `end_node_element_id` are the
identifiers of its nodes.

Bolt also requires a legacy integer `id`. Sparkles has no integer identity to expose, since
its internal ids change with compaction. The bridge sends the first 53 bits of the SHA-256
digest of the `element_id`, which is stable, positive and exact in JavaScript numbers. Two
entities can share an `id`, so it is a display aid and not a key. `id(n)` in a query still
returns the string of F01, and a query that compares it with the integer matches nothing.

### 3.3 Values that do not fit

An integer outside the 64-bit range, a date or time outside the range of the Bolt
structure, a date with a timezone, and fractional seconds finer than a nanosecond have no
exact Bolt form. The bridge sends the lexical form as a String and adds the notification
`value-as-string` once per column. It never truncates such a value. `xsd:decimal` is the one
documented rounding, because F01 classes it as a Float. `toString()` returns its exact form.

### 3.4 Parameters from the client

| Bolt value | RDF term or Cypher value |
|---|---|
| Null, Boolean, String | as in [F01 §4.6](../F01-cypher.md#46-parameters) |
| Integer, Float | `xsd:integer`, `xsd:double` |
| List, Dictionary | list, map |
| `Date`, `Time`, `LocalTime`, `LocalDateTime` | `xsd:date`, `xsd:time`, `xsd:time`, `xsd:dateTime` |
| `DateTime` | `xsd:dateTime` with its offset |
| `DateTimeZoneId` | `xsd:dateTime` in UTC at the same instant, without the zone name |
| `Duration` | `xsd:duration` |

XSD's temporal types are narrower than Bolt's, so some values change their form and others
are refused.

* **Offsets.** XSD allows offsets from -14:00 to +14:00 in whole minutes. A `Time` or
  `DateTime` with a larger offset, or one that is not a whole number of minutes, is refused.
* **Named zones.** XSD has no zone names. A `DateTimeZoneId` keeps its instant and comes back
  as a `DateTime` with offset 0. The zone name is not read, so an unknown name is not an
  error.
* **Durations.** XSD stores one count of months and one of seconds under a single sign. Days
  of 86,400 seconds, seconds and nanoseconds are first added into one signed amount without
  overflow. The `Duration` is refused when that amount and the months have opposite signs,
  and zero agrees with either sign. The signs of days, seconds and nanoseconds may differ
  from each other. One month, one day and -3,600 seconds are valid as `P1MT23H`, while one
  month and -1 day are refused.
* **Returned durations.** Each field of a returned `Duration` carries the sign of the whole.
  Seconds stay within one day and nanoseconds within one second. A duration of 90,000
  seconds comes back as 1 day and 3,600 seconds.
* **Ranges.** A time of day outside 24 hours, nanoseconds of a date-time outside
  0 to 999,999,999, and a value beyond the range of the engine's XSD types are refused.

`Bytes`, points, nodes, relationships, paths and unknown structures are refused as well. Each
refusal is a `TypeError` that names the parameter. Parameters become terms in the algebra and
are never spliced into text.

## 4. State machine

### 4.1 States and requests

| State | Requests accepted | Next state on success |
|---|---|---|
| `NEGOTIATION` | `HELLO` | `AUTHENTICATION` |
| `AUTHENTICATION` | `LOGON` | `READY` |
| `READY` | `RUN` | `STREAMING` |
| | `BEGIN` | `TX_READY` |
| | `ROUTE`, `TELEMETRY`, `RESET` | `READY` |
| | `LOGOFF` | `AUTHENTICATION` |
| `STREAMING` | `PULL`, `DISCARD` | `STREAMING` while records remain, otherwise `READY` |
| `TX_READY` | `RUN` | `TX_STREAMING` |
| | `COMMIT`, `ROLLBACK` | `READY` |
| `TX_STREAMING` | `RUN` | `TX_STREAMING` |
| | `PULL`, `DISCARD` | `TX_STREAMING` while any result is open, otherwise `TX_READY` |
| `FAILED` | `RESET` | `READY` |

`GOODBYE` is accepted in every state and closes the connection without an answer. `RESET`
returns every authenticated state to `READY`. A failed `HELLO` or `LOGON` sends `FAILURE`
and closes the connection.

A request that the state does not accept is a protocol error. The server sends `FAILURE`
with `Neo.ClientError.Request.Invalid` and closes the connection. A request that is valid
for the state and fails moves the connection to `FAILED`. Every later request except
`RESET` and `GOODBYE` is then answered with `IGNORED`, so a pipelined batch cannot continue
past an error. Entering `FAILED` ends an open transaction at once and releases its snapshot
and memory, without waiting for the `RESET`.

### 4.2 Reading ahead

Each connection has a reader and an executor. The reader decodes messages into a bounded
queue while the executor works, so that a `RESET`, a `GOODBYE` or a closed socket is seen
during a long query. Requests run and are answered strictly in order.

A `RESET` sets the cancellation flag of the running request when it is read. Every request
still gets exactly one summary, and the summaries keep the order of the requests.

1. The interrupted request is answered with `IGNORED`. This also holds for a `PULL` that has
   already sent some `RECORD` messages. No `RECORD` follows the `IGNORED`, and the client
   drops the earlier ones, which are tentative until a `SUCCESS`.
2. Each request queued between it and the `RESET` is answered with `IGNORED` and does not run.
3. The `RESET` is answered with `SUCCESS {}` once every cursor and the transaction are closed.

An interrupted request never gets a `FAILURE` because of the `RESET`. A request that had
already chosen its `SUCCESS` or `FAILURE` when the `RESET` was read keeps it. The choice is
made once, so a race gives one of the two summaries and never both. A `RECORD` that is partly
written is completed first, because a message cut short would corrupt the stream. A `RESET`
that finds no request running or queued gets only its own `SUCCESS`.

The protocol documentation defines `IGNORED` for requests handled in its `INTERRUPTED` state
and does not name the summary of the request that was running. `IGNORED` is this bridge's
choice, since the request did not finish and nothing went wrong with it. Other causes of
cancellation, such as a timeout, a budget or an administrator, end the request with the
`FAILURE` of §9.

The queue holds at most 1,024 messages and twice the message ceiling in bytes. A client
that exceeds either gets a `FAILURE` and a closed connection. Pausing the reader instead
would hide a `RESET` behind the backlog.

### 4.3 HELLO and TELEMETRY

`HELLO` requires `user_agent` and `bolt_agent`, which are truncated to 256 bytes each in
logs. The answer contains `connection_id`, the hints of §2.5 and the `server` agent
`Neo4j/5.26.0 compatible Sparkles/VERSION`. The prefix has the form that the protocol
documentation shows, for clients that parse it, and the rest names the actual product.
[Memgraph documents](https://memgraph.com/docs/database-management/configuration) the same
convention. The `telemetry.enabled` hint is false. A `TELEMETRY` message that arrives anyway
is validated, answered and not stored.

## 5. Authentication and authorization

### 5.1 Credentials

`LOGON` resolves to one principal through the authenticator that serves HTTP requests
([C09](../C09-dataset-access-control.md)).

| Scheme | Fields | Resolves as |
|---|---|---|
| `basic` | `principal`, `credentials` | The `Authorization: Basic` rules. A configured user and password, or an API token as the password with any user name. |
| `bearer` | `credentials` | The `Authorization: Bearer` rules. A Sparkles API token, or a JWT of the OIDC provider when `oidc.api_audience` is set. |
| `none` | | The certificate principal of a mapped client certificate once item 63 supplies one, otherwise the anonymous principal with the grants of `[anonymous]`. |
| Any other scheme | | Refused with `Neo.ClientError.Security.Unauthorized`. |

Explicit credentials take precedence over a client certificate, and wrong credentials never
fall back to another principal. An anonymous `LOGON` fails when `[anonymous]` grants
nothing. Session cookies, trusted proxy headers and Cloudflare Access assertions are HTTP
mechanisms and do not exist on this listener.

A server without `--auth-config` has no credentials to check. It accepts any `LOGON` as the
local principal, as the HTTP listener does.

### 5.2 Long-lived connections

An HTTP request is authenticated each time, while a Bolt connection can stay open for
hours. The bridge keeps the resolved principal with its credential and authority version,
and checks both before every `RUN`, `BEGIN`, `COMMIT`, `ROUTE`, `PULL` and `DISCARD`.

* An expired or revoked credential fails with `Neo.ClientError.Security.TokenExpired` for
  `bearer` and `Neo.ClientError.Security.Unauthorized` for `basic`.
* A change to the principal's grants applies to the next auto-commit query. An open
  transaction or result was opened under the old grants, so it fails with
  `Neo.ClientError.Security.AuthorizationExpired` instead of continuing to stream.

`LOGOFF` followed by `LOGON` changes the principal without a new connection, which drivers
use to share a pool between users. `LOGOFF` drops everything derived from the principal.

### 5.3 Authorization

A Bolt query is a `query` request under [C12](../C12-graph-access-control.md) and needs
`read` on its dataset. It runs on the caller's graph view, with the protections, statistics
and name candidates that [F01 §9](../F01-cypher.md#9-access-control) describes. There is no
separate `bolt` or `cypher` endpoint name. A grant limited to endpoints other than `query`
does not admit Bolt.

A database the principal cannot read answers exactly as one that does not exist. This holds
for `RUN`, `BEGIN`, `ROUTE`, `SHOW DATABASES` and bookmarks. A non-empty `imp_user` fails
with `Neo.ClientError.Security.Forbidden`.

Each `RUN` counts as one request of the `query` rate-limit class, for the peer address or
principal that C09 uses. Failed `LOGON` attempts count against `preauth`, and an address
over that limit is refused before its password is hashed. The peer address is the socket's
address. The bridge does not read a proxy protocol header, so connections through a TCP
proxy share the proxy's budget.

## 6. Databases, transactions and bookmarks

### 6.1 Databases and branches

| `db` in `RUN`, `BEGIN` or `ROUTE` | Resolves to |
|---|---|
| `movies` | the `main` branch of dataset `movies` |
| `movies@dev` | branch `dev` of `movies`, as in the HTTP path form of [F09](../F09-branches-and-merges.md) |
| absent, null, `""` | the value of `--bolt-default-dataset` |
| `neo4j` | a dataset with that name if one exists, otherwise the default dataset |
| `system` | a dataset with that name if one exists, otherwise a database that answers only the server-level statements of §8.2 |

Names are matched exactly, including case. When no default is configured, a request without
a database fails with `Neo.ClientError.Database.DatabaseNotFound`, and the message names
`--bolt-default-dataset`. The server-level statements of §8.2 work without a database.
Point-in-time selectors are not part of a database name. A client reads history through
`?at=` over HTTP.

### 6.2 Auto-commit queries

`RUN` in `READY` waits for its bookmarks, takes the dataset's current snapshot, compiles the
query and opens a cursor. Compile errors fail the `RUN`. Its `SUCCESS` returns `fields` and
`t_first`, and on Bolt 5.8 the resolved `db` when the client named none. The snapshot is
released when the result is consumed, discarded, failed or reset.

### 6.3 Explicit read transactions

`BEGIN` waits for its bookmarks and pins one snapshot, one graph view and one set of
statistics. Every `RUN` until `COMMIT` or `ROLLBACK` reads that snapshot, so a transaction
sees one commit however long it lasts. Several results can be open at once. Each `RUN`
returns a `qid`, and `PULL` and `DISCARD` address it, with `-1` meaning the most recent one.

`COMMIT` returns a bookmark for the pinned commit. `ROLLBACK` releases the snapshot and
returns nothing. Both do the same work, because the transaction has no changes.

A pinned snapshot keeps the files of its generation on disk after a compaction. The
transaction idle timeout and the transaction deadline of §7.3 therefore bound how long a
client can hold one. With `--max-timeout 0` and no `tx_timeout`, only the idle timeout does.
An open transaction counts as use of the dataset for `--idle-unload`.

### 6.4 Access mode and writes

`mode` is `"r"` or `"w"`, and the protocol defines an absent value as `"w"`. Drivers send
`"w"` or nothing for every session that does not ask for read access, including the default
session of `session.run()`, `cypher-shell` and Neo4j Browser. A server that refused `BEGIN`
in that mode would refuse most read-only programs, and the mode alone does not show that a
write is coming.

The bridge therefore refuses the write and not the default mode.

| Transaction mode | Read clause | Write clause of F01 §5.6 |
|---|---|---|
| `"r"` | runs | `Neo.ClientError.Statement.AccessMode` |
| `"w"` or absent | runs on the pinned read snapshot | `Neo.ClientError.Statement.UnsupportedOperationError` |

A write clause fails at compile time, before any data is read, and the message points to
SPARQL Update. A transaction that attempts a write is failed as a whole, and nothing in it
is ever committed. Any other `mode` is a protocol error.

`UnsupportedOperationError` is the published status code for an operation the server does
not support. Neo4j's reference has no code named `Neo.ClientError.Statement.Unsupported`.

### 6.5 Bookmarks

A bookmark names the commit that a transaction read, as `sparkles:DATABASE:COMMIT`.

```
sparkles:movies:3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa.42
sparkles:movies@dev:9d0c41e2-51c7-4b0e-8f3a-6a2f0d1c7b94.7
```

The commit part is the full commit identity of [CI §2.1](../CI-commit-identity.md#21-identifiers),
which is the lineage id followed by the decimal sequence number. The lineage id is the
dataset id on `main` and the branch id on another branch. The sequence number alone would be
ambiguous, because a dataset that is deleted and created again, or a replica promoted after
losing commits, reuses numbers for different data. Dataset and branch names cannot contain a
colon.

`BEGIN` and an auto-commit `RUN` accept a list of bookmarks. `ROUTE` accepts one too, checks
its format and does not wait, because the routing table does not depend on a commit.

* A bookmark for the requested database makes the server wait until that commit is visible,
  under the rules of `minCommit` in [F10 §2.5](../F10-replication.md). On a primary the wait ends at once for any
  acknowledged commit. On a replica it lasts until the commit is applied, for at most
  `--min-commit-wait` or the remaining transaction time.
* A wait that ends first fails with `Neo.TransientError.Transaction.BookmarkTimeout`, which
  drivers retry.
* A bookmark whose lineage does not belong to the database, or whose commit was lost in a
  failover, fails with `Neo.ClientError.Transaction.InvalidBookmark`.
* A well-formed bookmark for another database is ignored, whether or not that database
  exists. Drivers send the bookmarks of every database a session group has used, and
  Sparkles has no order between commits of different datasets.
* Text in any other format fails with `InvalidBookmark`.

The snapshot is taken after the wait, so it contains every bookmarked commit. Passing the
bookmark of one transaction to the next gives monotonic reads and causal order across
connections and replicas.

Writes go through HTTP in this phase. The response to a SPARQL Update has
`Sparkles-Dataset-Id` and `Sparkles-Commit`, and `Sparkles-Branch-Id` on a branch. Those
values form a bookmark in the format above, so a client that updates over HTTP can read its
own write over Bolt.

## 7. Streaming, cancellation and budgets

### 7.1 PULL and DISCARD

`PULL {n}` encodes up to `n` rows as `RECORD` messages directly from the engine's cursor
([X05](../X05-streaming-query-execution.md)). It never collects the result first. `n` is a
positive number, or `-1` for all remaining rows, and any other value is a protocol error.
The cursor pauses between two `PULL` requests, and the client's batch size is the
backpressure.

The shaper of F01 reads late properties for one engine batch at a time, bounded by the rows
the `PULL` still needs. Plans that X05 cannot stream materialize their blocking operators
inside the budget, as they do over HTTP.

After the last requested row, `SUCCESS` has `has_more: true` when rows remain. The final
`SUCCESS` has `db`, `type: "r"`, `t_last`, the notifications or status objects, and
the bookmark for an auto-commit query. `EXPLAIN` and `PROFILE` add the plan of
[F01 §7.3](../F01-cypher.md#73-explain-and-profile) as `plan` or `profile`. Counters that
Sparkles does not measure, such as database hits, are left out and not reported as zero.

`DISCARD {n: -1}` closes the cursor without computing the remaining rows, which is safe
because a query has no effects. An error that only the skipped rows would have raised is
therefore not reported. `DISCARD {n: k}` advances the cursor by `k` rows.

A failure during streaming ends the response with `FAILURE`. The records sent before it are
tentative, as the protocol states, and drivers raise the error to the caller.

### 7.2 Cancellation

`RESET`, `GOODBYE`, a closed socket and a write that stays blocked for
`--stream-idle-timeout` set the query's cancellation flag, as a disconnect does over HTTP.
Closing a cursor releases its memory grant, spill files and snapshot. A Bolt query appears
in `/$/running` and is cancelled there like any other query.

### 7.3 Budgets and time

The C01 budgets apply to each query with the server's defaults: `memory`, `rows`,
`rows-produced`, `spill` and `result-bytes`, which counts the bytes of `RECORD` messages with
their framing. A row that would pass the limit is refused before any of it is sent. The message
of one row has at most 4 GiB, and a result without a limit has no ceiling of its own. Memory held
by a paused cursor stays charged to the query and to the server's query memory pool. A
transaction can have at most 16 open results, so its total is bounded as well. Bolt has no
fields for the per-request budget overrides, and the bridge invents none.

Time is wall-clock time from the `RUN` or `BEGIN`, including the client's pauses. It covers the
opening of the dataset, the wait for a bookmark and the admission of the query, and a transaction
that opens after its deadline is released and reported as timed out.

* `tx_timeout` is a number of milliseconds.
* An auto-commit query has the server's `--timeout`. A `tx_timeout` in the `RUN` replaces it.
* A transaction has the `tx_timeout` of its `BEGIN` as its deadline, or `--max-timeout`
  without one. Each of its queries also has the `--timeout` deadline, cut short by the
  transaction's. A `tx_timeout` in a `RUN` inside a transaction is ignored.
* `--max-timeout` caps `tx_timeout` in `BEGIN` and in an auto-commit `RUN` alike. A larger
  value is lowered to the cap and not refused, as `timeout=` is over HTTP.
* A `tx_timeout` of zero asks for no limit and gets `--max-timeout`. A negative one is
  refused.
* `--max-timeout 0` means unlimited. A positive `tx_timeout` then applies as sent, and a
  `tx_timeout` of zero gives no deadline. A `BEGIN` without one has no transaction deadline
  either, while its queries keep `--timeout`. `--bolt-transaction-idle-timeout` still ends a
  transaction or a paused result that the client has abandoned.

A deadline also runs while a cursor is paused between two `PULL` requests. When it passes, the
server closes the cursor at once and releases its snapshot, memory grant and spill files. In a
transaction it closes the other cursors and the transaction as well. Bolt lets a server send
only answers, so nothing is sent at that moment. The next request that is not a `RESET` or a
`GOODBYE` gets the timeout `FAILURE`, and the connection is then in `FAILED`. A `RESET`
gets its `SUCCESS` and clears the pending failure.

The code is `TransactionTimedOutClientConfiguration` when the deadline that passed is the
client's own `tx_timeout`. It is `TransactionTimedOut` when the deadline is `--timeout` or
`--max-timeout`, which includes a `tx_timeout` lowered to the cap.

`tx_metadata` is attached to the entry in `/$/running`, limited to 2 KiB. It does not reach
the access log or metric labels, because applications put identifiers in it.

## 8. Routing and discovery

### 8.1 ROUTE

A `neo4j://` URI makes the driver ask for a routing table before its first query. The
bridge answers `ROUTE` with one table for the resolved database.

```
{ "rt": { "ttl": 300, "db": "movies", "servers": [
    { "role": "ROUTE", "addresses": ["db.example.org:7687"] },
    { "role": "READ",  "addresses": ["db.example.org:7687"] },
    { "role": "WRITE", "addresses": ["db.example.org:7687"] } ] } }
```

The server lists itself in all three roles. A driver sends a default-mode session to a
`WRITE` address and fails with no server available when there is none, even if every query
only reads. The role is a routing hint and grants nothing, so writes stay refused by §6.4.

The address is `--bolt-advertised-address` when set, then the `address` in the client's
routing context, then the socket's local address. The client's value is checked to be a host
and port of at most 261 bytes and is returned only to that client.

A replica answers with its own address too. The table does not describe other nodes, and a
client reaches a replica through a URI of its own.

### 8.2 Discovery statements

Client tools send a few statements when they connect. The bridge answers this fixed list.

| Statement | Columns | Answer |
|---|---|---|
| `CALL dbms.components()` | `name`, `versions`, `edition` | A `Neo4j Kernel` row with the compatibility version `5.26.0`, edition `community`, then a `Sparkles` row with the real version. |
| `SHOW DATABASES`, `SHOW DATABASE name`, `SHOW DEFAULT DATABASE`, `SHOW HOME DATABASE` | `name`, `type`, `aliases`, `access`, `address`, `role`, `writer`, `requestedStatus`, `currentStatus`, `statusMessage`, `default`, `home`, `constituents` | One row per dataset the caller can read, with `access` `read-only`, `writer` false and `currentStatus` `online` or `offline`. |
| `CALL db.labels()` | `label` | The labels of the caller's view |
| `CALL db.relationshipTypes()` | `relationshipType` | The relationship types of the caller's view |
| `CALL db.propertyKeys()` | `propertyKey` | The property keys of the caller's view |

The first two are server-level statements of the bridge. They stand alone, with an optional
`YIELD *` or `YIELD` of listed columns, and never reach the Cypher compiler. Branches are
not listed, because a dataset can have many short-lived ones.

The three `db.` procedures belong to the Cypher frontend, which answers them from the
statistics of the caller's view with names as in
[F01 §3.3](../F01-cypher.md#33-names-in-results). They work the same over `/{ds}/cypher` and
combine with other clauses through `CALL … YIELD`. This slice ships them, and F01's phases do
not include them.

Any other `CALL` or `SHOW` fails with a clean unsupported error and leaves the connection
usable after a `RESET`. The conformance run of §12 records which statements each pinned
client sends. A pinned client that cannot connect without another read-only statement
blocks the release until that statement is added to this table with a recorded reason.

## 9. Error and status mapping

Drivers decide whether to retry from the classification in the code. `TransientError` is
used only where the same request can succeed later. Bolt 5.4 and 5.6 receive `code` and
`message`, and Bolt 5.8 receives both codes of the table.

| Condition | Neo4j code | GQLSTATUS |
|---|---|---|
| Message invalid for the state | `Neo.ClientError.Request.Invalid` | `08N06`, cause `08N10` |
| Malformed PackStream or framing | `Neo.ClientError.Request.InvalidFormat` | `08N06` |
| Wrong or revoked credentials | `Neo.ClientError.Security.Unauthorized` | `42NFF` |
| Too many failed logins | `Neo.ClientError.Security.AuthenticationRateLimit` | `42NFF` |
| Expired bearer token | `Neo.ClientError.Security.TokenExpired` | `42NFE` |
| Grants changed during a transaction | `Neo.ClientError.Security.AuthorizationExpired` | `42NFE` |
| Identity provider unreachable | `Neo.TransientError.Security.AuthProviderFailed` | `51N66` |
| Impersonation, or an endpoint grant without `query` | `Neo.ClientError.Security.Forbidden` | `42NFF` |
| Unknown or unreadable database | `Neo.ClientError.Database.DatabaseNotFound` | `22N51` |
| Dataset opening or offline | `Neo.TransientError.General.DatabaseUnavailable` | `08N09` |
| `cypher-syntax` | `Neo.ClientError.Statement.SyntaxError` | `42001` |
| `cypher-semantic`, `cypher-ambiguous-name`, `cypher-unknown-prefix` | `Neo.ClientError.Statement.SemanticError` | `42000` |
| `cypher-unsupported`, `cypher-unbounded-path`, `cypher-path-too-long` | `Neo.ClientError.Statement.UnsupportedOperationError` | `51N26` |
| Write clause with mode `"r"` | `Neo.ClientError.Statement.AccessMode` | `42N02` |
| Unknown procedure | `Neo.ClientError.Procedure.ProcedureNotFound` | `42N08` |
| Missing parameter | `Neo.ClientError.Statement.ParameterMissing` | `42N51` |
| Parameter of a refused type, `cypher-multi-valued-property` | `Neo.ClientError.Statement.TypeError` | `22N01`, `22G03` |
| Malformed, foreign-format or lost bookmark | `Neo.ClientError.Transaction.InvalidBookmark` | `08N12` |
| Bookmark not reached in time | `Neo.TransientError.Transaction.BookmarkTimeout` | `08N13` |
| Server timeout, or a `tx_timeout` lowered to the cap | `Neo.ClientError.Transaction.TransactionTimedOut` | `25N14` |
| Client's `tx_timeout`, when not lowered to the cap (§7.3) | `Neo.ClientError.Transaction.TransactionTimedOutClientConfiguration` | `25N14` |
| `memory` budget, or a message that needs more than the whole input allowance (§11) | `Neo.ClientError.General.TransactionOutOfMemoryError` | `51N73` |
| Other per-query budgets, transaction idle timeout, administrator cancel | `Neo.ClientError.Transaction.Terminated` | `25N14` |
| Server memory pool or input allowance in use | `Neo.TransientError.General.MemoryPoolOutOfMemoryError` | `51N72` |
| Rate limit | `Neo.TransientError.Request.NoThreadsAvailable` | `51N66` |
| Too many open results in a transaction | `Neo.ClientError.Request.Invalid` | `51N66` |
| Internal error | `Neo.DatabaseError.General.UnknownError` | `50N42` |

The message is the text of the equivalent HTTP error, preceded by its Sparkles `code` or
budget name and followed by the request id. Compile errors keep their line and column in the
text. An internal error shows only the request id, and the detail goes to the server log.
`diagnostic_record` has `_classification`, plus `_position` for a compile error.

F01's notifications map to status objects in the same way.

| Notification | GQLSTATUS | Severity |
|---|---|---|
| `unknown-name` for a label, type or key | `01N50`, `01N51`, `01N52` | `WARNING` |
| `multi-valued-property`, `path-multiplicity`, `hint-ignored`, `value-as-string` | `03N42` | `INFORMATION` |

On Bolt 5.6 and later, the final `SUCCESS` of every result has exactly one outcome status in
`statuses`. Bolt 5.4 has `notifications` instead and reports no outcome status (§2.4).

| Outcome | GQLSTATUS |
|---|---|
| The query produced at least one row, sent by `PULL` or skipped by `DISCARD` | `00000` |
| The query ran to its end and produced no row | `02000` |
| `EXPLAIN`, which does not run the query | `00001` |
| `DISCARD {n: -1}` closed the cursor before it produced a row or reached its end | `00001` |

An empty result and an omitted one are therefore different. `02000` states that nothing
matched, and `00001` states that the client did not ask for the rows.

`statuses` is sorted by the precedence that Neo4j publishes, and its first entry is the
primary status. No data (`02`) comes first, then warnings (`01`), then successful completion
(`00`), then informational conditions (`03`). Entries of one class keep the order in which the
query raised them. A query with rows, an unknown label and a multi-valued property reports
`01N50`, `00000` and `03N42` in that order.

The severity and classification filters of `HELLO`, `BEGIN` and `RUN` apply to notifications
in both forms. They never remove the outcome status.

## 10. Implementation shape

`sparkles-bolt` is a new crate with three layers. The codec handles PackStream and framing
on byte slices. The state machine consumes decoded messages and emits responses without
doing I/O, which makes it testable from recorded transcripts and usable under a fuzzer. The
connection driver owns the socket, the timeouts and the queue.

The crate defines a `Backend` trait for authentication, database resolution, snapshots,
query execution and discovery. The server implements it with the services that the HTTP
routes use, so authorization, budgets and accounting are not written twice. The crate
depends on no external Bolt or PackStream library. WebSocket framing uses `tungstenite`,
which the workspace already locks through the HTTP server.

F01 Phase 1 must provide four things for this. The compiler accepts a caller-supplied
snapshot and graph view. The result shaper yields typed values row by row before any
serialization. A query opens as a resumable cursor. Errors and notifications keep their
structured codes and positions until the protocol layer formats them.

The server's `bolt` Cargo feature requires `cypher`. Access log lines have `op="cypher"` and
`protocol="bolt"`. Metrics add open connections, handshakes by result, authentication
failures, open transactions and messages by type, with no database or user labels beyond
those that HTTP queries have.

On shutdown the listener stops accepting, open work has `--shutdown-grace` to finish, and
idle connections close at once. After the grace the server cancels what is left and interrupts
writes that wait for a client, whether or not they have a time limit.

## 11. Security and hardening limits

The listener parses binary input from unauthenticated peers, so each stage has a ceiling.

| Limit | Value | Applies |
|---|---|---|
| TLS handshake | 10 s, 1,024 at once | the existing server TLS limits |
| Accept to successful `LOGON` | 30 s in total | one deadline that partial progress does not extend |
| Message size before `LOGON` succeeds | 64 KiB | the `/$/auth/*` body limit |
| Message size after `LOGON` | `--max-query-body-mb`, 16 MiB by default | the query body limit, also the total of its chunks |
| Partial message or WebSocket frame | 30 s without a byte | authenticated connections |
| WebSocket upgrade request | 8 KiB of headers | §2.3 |
| Keep-alive chunks | 1 per second on average | prevents an idle connection from costing CPU |
| Nesting | 64 levels | PackStream values |
| Queue | 1,024 messages, twice the message ceiling | §4.2 |
| Bookmarks | 100 per request, 512 bytes each | §6.5 |
| Open results | 16 per transaction | §7.3 |
| Connections | `--bolt-max-connections` in total, one quarter of it unauthenticated | §2.1 |

A connection over the total or the unauthenticated limit is closed at accept. The separate
unauthenticated share keeps peers that never log in from occupying every slot. The buffered
input of authenticated connections and what open results and transactions keep of it are charged
to an allowance of one sixteenth of the available memory, from 4 to 256 MiB. This allowance is
separate from the query memory pool, because a request holds its input while it waits for the
grant of its query. While a message is decoded, its bytes and its values are held together. A
message that does not fit beside the credentials of its user, even when nobody else sends
anything, fails with a `ClientError`, so that drivers do not send it again. When the allowance
is only in use, the failure is a `TransientError`.

Logs never contain `credentials`, parameter values or `tx_metadata`. A `LOGON` failure
answers with the same message whether the user or the password was wrong.

A certificate, token or password that is valid over HTTP has the same rights over Bolt. The
listener adds an entry point and no new authority, and `--read-only` changes nothing for it.

## 12. Delivery

The bridge ships in one phase, Slice 2 of
[F01's delivery sequence](../F01-cypher.md#delivery-sequence). It contains everything in §2
to §11 and these checks.

* Codec tests against the byte examples of the PackStream and Bolt documentation, and
  property tests that every value survives a round trip.
* Fuzz targets for the chunk reader, the PackStream decoder and the state machine.
* A table-driven test of every request in every state, including pipelined requests after a
  failure and a `RESET` in the middle of a query.
* `mise run test:bolt`, which runs the official Python, JavaScript, Java, Go and .NET
  drivers at pinned versions against a server, over `bolt://`, `neo4j://` and their `+s`
  forms. The set includes a driver for each of 5.4, 5.6 and 5.8.
* Connection and query tests with `cypher-shell` and Neo4j Browser. Both are GPL-3.0
  programs. The tests run them as separate downloaded programs, and nothing of them is
  copied into the repository or linked into a binary.
* A comparison of 500,000 exported rows over Bolt and Cypher JSON on one host, with the
  server's peak memory for `PULL` sizes of 1,000 and `-1`.
* User documentation in the server guide, `docs/API.md` and `docs/USAGE.md`, the feature
  matrix and the property-graph comparison.

The listener is a separate accept path, so an HTTP-only server must show no change in the
batch query screen.

Later work belongs to other specs or slices. Cypher writes and their transactions need the
write spec. Bolt 6 and PackStream 1.1 wait for a driver that no longer offers Bolt 5.8.
A routing table with replicas waits for a client workload that spreads reads.

## 13. Acceptance examples

The examples use the data of [F01 §14](../F01-cypher.md#14-acceptance-examples) in dataset
`t` with `--bolt-default-dataset t`.

- **B1. Off by default.** `sparkles serve` without `--bolt-bind` opens no Bolt port.
  `--bolt-bind 0.0.0.0:7687` without `--auth-config` or `--allow-open-network` stops the
  start with an error.
- **B2. Negotiation.** The proposals `00 08 08 05` with three zero words get `00 00 08 05`.
  `00 03 07 05` gets `00 00 06 05`, and `00 00 04 05` gets `00 00 04 05`. `00 00 05 05`,
  `00 02 04 04` or `00 00 00 03` alone get `00 00 00 00` and a closed connection. A manifest
  proposal lists 5.8, 5.6 and 5.4.
- **B3. A driver query.** The Python driver's
  `execute_query("MATCH (p:Person) WHERE p.age > $min RETURN p", min=35)` with default
  settings returns one `Node` with label `Person`, `name` `["Bob", "Robert"]`, `age` 41 and
  `element_id` `http://example.org/bob`. The summary reports a read query on database `t`.
- **B4. Relationships and paths.** `MATCH p = (:Person {name: 'Carol'})-[:WORKS_FOR]->(c)
  RETURN p` returns two paths whose relationships have different element ids, which are those
  of F01's A5. With the data of F01's A20, one transaction returns the three relationships and
  the node `ex:job1`, and the four `element_id` values are distinct. Each one passed back
  through `elementId()` finds its own entity.
- **B5. Values.** Every row of §3.2 and §3.4 is tested in all five drivers, through `RETURN $v`
  or a stored literal, against the outcome that those sections document.
  - Null, booleans, 64-bit integers, floats, strings, lists, maps, dates, local times, local
    date-times, and times and date-times with offsets of whole minutes up to ±14:00 come back
    unchanged.
  - A date-time in `Europe/Berlin` comes back as the same instant with offset 0. A duration of
    90,000 seconds comes back as 1 day and 3,600 seconds. One month, one day and -3,600 seconds
    come back as one month and 82,800 seconds. An `xsd:decimal` arrives as the nearest double.
  - The stored integer `9223372036854775808` arrives as a string with `value-as-string`.
  - `Bytes`, the offsets +14:01, -18:00 and +01:00:30, and a duration of one month and -1 day
    each fail with a `TypeError` that names the parameter.
  - A driver that cannot encode one of these invalid values is replaced for that value by a
    recorded raw message, sent to the server over a plain Bolt connection.
- **B6. Streaming.** `PULL {n: 2}` on a four-row result returns two records and
  `has_more: true`. After the first `PULL {n: 1000}` of a ten-million-row scan, server memory
  stays within the cursor's budget while the client waits. `DISCARD {n: -1}` then returns
  without scanning the rest.
- **B7. Snapshot.** A transaction opens with `BEGIN {mode: "r"}` and counts the persons. An
  HTTP update adds one. A second `RUN` in the transaction returns the same count, and a new
  auto-commit query returns one more.
- **B8. Read your writes.** On a replica whose follower is paused, a query with a bookmark
  built from the response headers of an update on the primary fails with `BookmarkTimeout`
  after the wait. With the follower running, it returns the new data.
- **B9. Bookmark lineage.** After dataset `t` is deleted and created again, a bookmark of the
  old dataset fails with `InvalidBookmark`, even when the new dataset has a commit with the
  same number. A bookmark for another dataset is ignored, and the answer does not depend on
  whether that dataset exists.
- **B10. Writes.** `CREATE (n:Person {name: 'Eve'})` fails with `AccessMode` in a read
  transaction and with `UnsupportedOperationError` in a default one. The dataset's commit does
  not change, and the connection works again after `RESET`.
- **B11. Databases.** `db: "t@dev"` reads branch `dev`. An absent `db` and `"neo4j"` both read
  `t`, and Bolt 5.8 reports `t` as the resolved name. `db: "nope"` and a dataset the caller
  cannot read return the same `DatabaseNotFound` message for the requested name.
- **B12. Authentication.** A configured user with `basic`, an API token as a `basic` password
  and as `bearer`, and an OIDC access token as `bearer` give the same principal as over HTTP.
  A revoked token stops an open connection at its next request. Removing a grant fails an open
  transaction with `AuthorizationExpired`.
- **B13. Access control.** F01's A16 gives the same answers over Bolt. A grant for the
  `gsp-r` endpoint alone does not admit a Bolt query.
- **B14. RESET.** The test reads the raw messages and compares the whole transcript, so an
  extra, missing or reordered summary fails it. `/$/running` does not list the query after the
  last `SUCCESS`, and a new `RUN` on the connection works.

  The first case interrupts an aggregation that has produced no row. The client reads the
  `SUCCESS` of the first `RUN` before it sends the next three requests. It sends the `RESET`
  only after the test backend has signalled that the first `PULL` is executing. The backend's
  cursor then blocks until it is cancelled, so the `PULL` cannot finish first:

  ```
  C: RUN "MATCH (a)-->(b)-->(c) RETURN count(*) AS n" {} {}
  S: SUCCESS {"fields": ["n"], ...}
  C: PULL {"n": -1}
  C: RUN "RETURN 1 AS x" {} {}
  C: PULL {"n": -1}
     (the backend signals that the first PULL is executing)
  C: RESET
  S: IGNORED
  S: IGNORED
  S: IGNORED
  S: SUCCESS {}
  ```

  The same holds after partial delivery. The client sends the `RESET` once it has read two
  records of a long scan. The server may send more records before it reads the `RESET`, and
  none after the `IGNORED`:

  ```
  C: RUN "MATCH (a)-->(b) RETURN elementId(a) AS a" {} {}
  C: PULL {"n": -1}
  S: SUCCESS {"fields": ["a"], ...}
  S: RECORD [...]
  S: RECORD [...]
  C: RESET
  S: RECORD [...]    (zero or more)
  S: IGNORED
  S: SUCCESS {}
  ```

  A `RESET` sent after a `PULL {n: 2}` has been answered with `has_more: true` gets one
  `SUCCESS {}` and no `IGNORED`.
- **B15. Routing.** `neo4j://host:7687` connects with all five drivers in read and default
  mode. The routing table has the advertised address in all three roles.
- **B16. Tools.** `cypher-shell` and Neo4j Browser connect, list the readable datasets and
  labels, run a query and draw its graph. Neo4j Browser connects over a WebSocket after its
  origin is added with `--cors-origin`, and gets `403` before.
- **B17. Hostile input.** A list header that claims 2^32 - 1 elements, 65 nested lists, a
  message above the ceiling, a chunk that never completes and a client that sends one byte per
  second before `LOGON` each end the connection within the limits of §11, without a large
  allocation.
- **B18. TLS.** `bolt+s://` works with the server's certificate, and a certificate renewed on
  disk is used by new connections. With the CNSA 2.0 profile of item 63 selected, a client that
  offers only classical groups fails in the TLS handshake.
- **B19. Timeout cap.** The server runs with `--timeout 2 --max-timeout 5`. After
  `BEGIN {tx_timeout: 3600000}` and 6 seconds, the next `RUN` fails with `TransactionTimedOut`.
  An auto-commit `RUN` of a query that needs a minute, with the same `tx_timeout`, fails with
  that code after 5 seconds. `tx_timeout: 0` behaves the same in both forms. With
  `--timeout 2 --max-timeout 0`, the transaction still accepts a `RUN` after 6 seconds, and the
  auto-commit query completes.
- **B20. Deadline of a paused cursor.** An auto-commit `RUN` with `tx_timeout: 1000` and
  `PULL {n: 1}` returns one record and `has_more: true`. After 2 seconds without a message,
  `/$/running` does not list the query, and its snapshot and memory are released. The next
  `PULL` gets a `FAILURE` with `TransactionTimedOutClientConfiguration`, and the connection
  works again after a `RESET`. The same `tx_timeout` on `BEGIN` gives the same result for a
  paused cursor in a transaction, and a `COMMIT` in place of the `PULL` fails too.
- **B21. Status order.** On Bolt 5.8, the codes in `statuses` are exactly these. `MATCH
  (n:Nope) RETURN n` gives `02000`, `01N50`, and `EXPLAIN` of it gives `01N50`, `00001`.
  `MATCH (p:Person) WHERE p.age > 35 RETURN p.name` gives `00000`, `03N42`.
  `MATCH (p:Person) OPTIONAL MATCH (p)-[:NOPE]->(x) RETURN p.name` gives `01N51`, `00000`,
  `03N42`. `DISCARD {n: -1}` straight after the `RUN` of a long scan gives `00001`.

## 14. Rejected alternatives

- **Refusing `BEGIN` unless its mode is `"r"`.** The default mode of every driver is write
  access, so this would refuse `session.run()`, `cypher-shell` and Neo4j Browser for
  programs that only read (§6.4).
- **A routing table without a `WRITE` server.** It states more precisely that Sparkles is
  read-only over Bolt, and makes default-mode sessions fail before they send a query.
- **Bolt on the HTTP port.** Protocol detection on one port would put a second parser in
  front of every HTTP connection, and Bolt clients expect a port of their own. The WebSocket
  upgrade is on the Bolt port because that is where browser clients look for it.
- **Legacy Bolt versions.** Bolt 4 needs authentication inside `HELLO`, a different date-time
  encoding and integer-only identity. Neo4j 5.13 and later negotiate 5.4 with current drivers.
- **A Bolt user database,** or a Bolt-only password. It would be a second place to revoke
  access.
- **An external Bolt library.** The server side is a small codec and a state machine. It
  handles unauthenticated input, so Sparkles must control its allocation, limits and tests.
- **Translating Bolt to HTTP in a separate proxy.** It could not pin a snapshot across
  queries, pause a cursor between `PULL` requests or react to `RESET` without new HTTP
  features.
- **Sequence-only bookmarks,** such as `sparkles:t:42`. They would be satisfied by a different
  commit after a dataset is replaced or a failover loses commits (§6.5).
- **Bookmarks from an opaque server table.** Bookmarks would not survive a restart and could
  not be built from an HTTP response.
- **Internal ids as the legacy integer `id`.** They change with compaction, and a sequence
  number per connection would differ between two queries for the same node.
- **Silent rounding of values that do not fit.** A client would store a wrong number. A string
  with a notification is visible.
- **Emulating Neo4j's administration surface.** Users, roles, indexes and constraints have
  Sparkles counterparts with other semantics, and a partial imitation would mislead tools.

## 15. Open questions

1. **Replica routing.** Should a primary list its replicas as `READ` servers, once clients
   need reads spread by the driver?
2. **History over Bolt.** Should a database name accept a commit selector, or a setting in
   `tx_metadata`, for point-in-time reads?
3. **Branch listing.** Should `SHOW DATABASE t` list the branches of one dataset, so that tools
   can offer them?
4. **Address behind a proxy.** Should the listener accept the PROXY protocol from a trusted
   peer, so that rate limits see the client's address?

## Provenance

This record preserves design sources, licensing and adoption decisions. Current
capabilities are described by the spec status and Outcome.

- **Protocol.** The design is clean-room work from the public Bolt documentation at
  neo4j.com/docs/bolt, checked on 2026-12-25. The pages used are the handshake, message, server
  state, structure semantics, PackStream, connection hints, message exchange examples, version 5
  state transition and version compatibility pages.
- **Status codes.** The Neo4j status code reference at neo4j.com/docs/status-codes, checked on
  2026-12-25, for the error list, the GQL error list and the notification list.
- **Client behavior.** The Neo4j operations manual for `dbms.components()` and
  `SHOW DATABASES`, the Python driver manual and the Neo4j Browser settings page for the default
  write access mode, and the Memgraph configuration reference for the compatible server agent
  string, all checked on 2026-12-25.
- **Not used.** No source code of Neo4j, its drivers, `cypher-shell`, Neo4j Browser, Memgraph
  or another Bolt implementation was read for this design. An implementation follows the same
  rule.
- **Sparkles.** The code of `sparkles-runtime` TLS and authentication, the query cursor and
  commit waits, and the specs named at the top.
- **Dependencies.** The design plans no new runtime dependency. Test clients run as separate
  programs and are not distributed with Sparkles.
- **Names.** Neo4j, Bolt and Cypher are used to describe compatibility only.

## Outcome

The bridge of §2 to §11 is built. `crates/sparkles-bolt` holds the codec, the state machine, the
connection driver and the discovery statements, without `unsafe` code and without a dependency on
another Bolt or PackStream library. `crates/sparkles-http/src/bolt.rs` implements its `Backend`
over the authenticator, grants, rate limits, memory pool, running queries and Cypher cursor of the
HTTP server, and `sparkles serve` has the six options of §2.1. The three schema procedures of §8.2
are part of `sparkles-cypher` and also work over HTTP and in the CLI.

### Tests

* `sparkles-bolt` tests the codec with the documented byte examples and round trips, every request
  in every state, the pipelining and `RESET` transcripts of B14 and the limits of §11 with a
  backend that the test controls.
* `sparkles-http` tests B2 to B7, B9 to B14 and B17 to B21 with raw clients over TCP, TLS and
  WebSockets against a real server state, and B8 and B15 without a replica and without a driver.
* `sparkles-server` tests the options, the exposure rules, the start and the shutdown of B1.
* `mise run test:bolt` runs the official Python, JavaScript, Go and Java drivers over the four
  address schemes. The pinned Python versions agree on 5.4, 5.6 and 5.8.
* `mise run bolt:fuzz` has the three fuzz targets of §12. It found that nested containers could
  each claim all remaining bytes of a message, which allocated up to 64 times its size. A decoder
  now reserves the bytes that the open containers still need.

### Remaining checks

Item 1791 holds what §12 asks for and nobody has run. These are the .NET driver, `cypher-shell`
and Neo4j Browser, the bookmark wait of B8 on a replica, and the comparison of 500,000 exported
rows over Bolt and Cypher JSON with its memory. No measurement supports a claim about the speed of
the bridge.

The driver suite covers only part of the matrix of B5, and these cases remain.

* No driver tests a date-time in a named zone such as `Europe/Berlin`, a duration of one month, one
  day and -3,600 seconds, a stored `xsd:decimal`, or a stored integer beyond 64 bits with its
  notification `value-as-string`. Raw clients test these four.
* Only Python tests a duration of 90,000 seconds.
* Go does not test the round trips of a local time and of a time with an offset.
* The invalid offsets differ between the drivers. Go and JavaScript test only +14:01, Python and
  Java also test -18:00, and none tests +01:00:30 or records a raw message in its place.

### What the implementation settled

**TLS.** The TLS profiles and the certificate principals of item 63 were already in the server, so
both apply to Bolt (§2.2, §5.1). The listener offers no ALPN protocol.

**Connections.** After a `LOGOFF`, the message ceiling stays at that of a logged-in client. Any
change of the access policy ends an open transaction or result with `AuthorizationExpired`, even
when the grants of the user stay the same. A fault in the input while a request runs is
reported after the answer to that request. Keep-alive chunks and WebSocket pings have a burst of 60
that refills by one a second. Messages of 128 KiB or more are decoded on a blocking thread.
The bytes of a message stay charged until it is decoded, and its values as long as a login, a
transaction or a result keeps them. With `--max-query-body-mb 0`, only the allowance of §11 limits
a message. A client can always ask for `--timeout`, even when `--max-timeout` is shorter, as over HTTP.

**Databases.** `dataset@main` is reported as `dataset`. An unreadable dataset with the name `neo4j`
or `system` counts as absent. `DatabaseNotFound` messages have no request id, so that a missing and
an unreadable database give the same text. A transaction on `system` accepts only the statements of
the server.

**Logins.** A `basic` user name that contains a colon is refused, because the equal HTTP header
cannot hold one.

**Results.** `DISCARD {n: -1}` of a `PROFILE` query runs it to its end, so that the counts are
whole. `EXPLAIN` returns its fields, no rows and the plan. A plan has at most 60 levels, because
drivers read it by recursion, and an operator whose children are left out has the argument
`Truncated`. The generated SPARQL query and the algebra are arguments of the root operator.

**Errors.** A query whose memory limit is larger than the whole pool fails with
`TransactionOutOfMemoryError`, which drivers do not retry. Each open result of a transaction holds
its own grant, so a pool that is close to the size of one initial grant can refuse a second open
result with `MemoryPoolOutOfMemoryError`. Bookmark waits follow the rules of
`minCommit` on a primary too, so a bookmark of a commit that does not exist yet waits there.

### Approved decisions

The maintainer approved these decisions before implementation.

| Decision | Section |
|---|---|
| Bolt 5.4, 5.6 and 5.8 on a separate listener that is off by default, with TLS from `sparkles-tls` and no Bolt 1 to 4 | §2 |
| `db` as a dataset name or `dataset@branch`, with `--bolt-default-dataset` for absent and `neo4j` names | §6.1 |
| `basic` and `bearer` through the existing authenticator, with no Bolt users | §5 |
| Auto-commit queries and explicit read transactions on one pinned snapshot, with commits as bookmarks and writes refused | §6 |
| A clean-room PackStream v1 codec and state machine in `sparkles-bolt`, streaming from the cursor under the C01 budgets | §3, §4, §7 |
| `ROUTE` for a single node and a minimal set of discovery answers | §8 |
| Bolt queries under C12's existing `query` endpoint | §5.3 |

### Refinements of the approved decisions

Writing the contracts out settled five points that the approved text left open or stated
differently.

* **Default access mode.** Write transactions are refused at the first write clause and not at
  `BEGIN`, because drivers open default sessions in write mode (§6.4).
* **Unsupported status code.** The code is
  `Neo.ClientError.Statement.UnsupportedOperationError`, the published name for the approved
  `Neo.ClientError.Statement.Unsupported`.
* **Bookmark commit id.** The commit part of `sparkles:<ds>:<commit_id>` is the full commit
  identity with its lineage id (§6.5).
* **WebSocket.** Neo4j Browser needs Bolt over WebSocket on the same port, which brings the
  origin and host checks of §2.3 with it.
* **TLS profiles.** The TLS 1.3 default, certificate principals and the CNSA 2.0 profile come
  with item 63, which is separate work (§2.2).
