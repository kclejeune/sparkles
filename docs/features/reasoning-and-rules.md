---
description: Rule-based inference across RDFS, OWL 2 RL, OWL 2 QL, SWRL, Jena rules, and Datalog with explanations and entailment diffs.
---

# Reasoning and rules

Sparkles derives implicit facts from ontologies and rule sets without mutating asserted graphs. Workloads can materialize closures once for repeated reads, expand triples on demand per query, or rewrite queries under OWL 2 QL directly over stored data.

To try reasoning interactively in the browser, start a server and open `/ui/datasets?demo=bio-demo`, then open the Query editor reasoning selector or inspect inferred edges in Explore.

## Reasoning modes

Materialization pays rule evaluation cost once at refresh time so later queries read inferred triples at native index speed; query-time modes store no closure and evaluate rules against live asserted snapshots.

| Mode | Execution point | Target workload |
|---|---|---|
| Materialized (RDFS, OWL 2 RL, Jena, Datalog) | At refresh or post-commit. | Read-heavy workloads over stable closures. |
| RDFS on read | Query time over a schema graph. | Fuseki-compatible RDFS overlays without write cost. |
| Query-time demand | Execution time for matched patterns. | Frequent writes, ad-hoc queries, or restricted views. |
| OWL 2 QL rewriting | Query time via union rewrites. | Existential queries over asserted data without materialization. |

On the LUBM(100) workload on quiet `forge` (Intel Core i5-13500, 20 threads), Sparkles materializes 10,907,379 OWL 2 RL triples in 21.08 s versus 305.34 s total wall time for Nemo 0.10.1 (14.5× faster; see [OWL 2 RL and QL benchmarks](../benchmarks/owl-rl-ql.md)).

## Materialization

Materialization evaluates RDFS, OWL 2 RL, SHACL-AF, Jena, or Datalog programs and exposes derived triples in the `urn:x-sparkles:inferred` graph. When the profile is omitted, Sparkles inspects the ontology and selects simple RDFS, RDFS, or OWL 2 RL automatically up to any configured promotion ceiling.

Run a local materialization and consistency check from the command line:

```sh
sparkles graph reason run --store ./db --profile owl-rl --check
sparkles graph reason status --store ./db
```

On a running server, trigger materialization, configure post-commit auto-reasoning, or manage the dataset's default query policy over HTTP:

```http
POST /api/v1/datasets/{ds}/reasoning
GET  /api/v1/datasets/{ds}/reasoning
PUT  /api/v1/datasets/{ds}/settings/reason-auto
PUT  /api/v1/datasets/{ds}/settings/reason-query
```

```sh
curl -X POST http://localhost:3030/api/v1/datasets/catalog/reasoning \
  -H 'Content-Type: application/json' \
  -d '{"profile":"owl-rl"}'

curl -X PUT http://localhost:3030/api/v1/datasets/catalog/settings/reason-auto \
  -H 'Content-Type: application/json' \
  -d '{"enabled":true}'
```

### Graph vs. layered storage

By default, materialized triples live in a named graph (`urn:x-sparkles:inferred`) alongside asserted data. Layered storage (`storage: "layer"` over HTTP or `--storage layer` on local runs) keeps the same logical graph backed by a canonical-equality index that avoids expanding large `owl:sameAs` cliques on disk. Clear existing inferences before switching storage modes; direct updates to the inferred graph are refused.

### Custom rules, SWRL, and imports

OWL 2 RL loads DL-safe `swrl:Imp` rules from selected input graphs and resolved `owl:imports` into the same fixpoint, supporting standard SWRL built-ins and inferred equalities. Custom rule files accept Jena forward and backward rules (with `@hybrid jena .` keeping backward rules at query time) and `.decl` Datalog relations with stratified negation:

```text
.decl chain(x, h, rest, y)
chain(?x, ?h, ?r, ?y) :- (?h owl:propertyChainAxiom ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x ?p ?y).
chain(?x, ?h, ?r2, ?z) :- chain(?x, ?h, ?r, ?y), (?r rdf:first ?p), (?r rdf:rest ?r2), (?y ?p ?z).
(?x ?h ?y) :- chain(?x, ?h, rdf:nil, ?y).
```

Imports honor Jena location mappings and the server's outbound URL policy.

## Query-time reasoning

Query-time reasoning runs per request without materializing a graph, and works over HTTP, the Query UI selector, MCP, and client bindings.

```http
GET  /{ds}/sparql?reasoning=demand&reasoningProfile=owl-rl
POST /{ds}/sparql
```

Request demand derivation or OWL 2 QL rewriting on a live server:

```sh
curl -G http://localhost:3030/catalog/sparql \
  --data-urlencode 'query=PREFIX ex: <https://example.org/> SELECT ?x { ?x a ex:Person }' \
  --data-urlencode 'reasoning=demand' \
  --data-urlencode 'reasoningProfile=owl-rl'
```

For local file or directory queries, `sparkles query` runs the same modes directly:

```sh
sparkles query --store ./db --reasoning demand --reasoning-profile owl-ql \
  'PREFIX ex: <https://example.org/> ASK { ex:ann ex:teaches ?c }'
```

Setting `reasoning=auto` reads a fresh materialization when one exists and falls back to demand derivation when the closure is stale or absent. RDFS on read provides a Fuseki-compatible schema overlay over a named graph or uploaded file, including property paths, `DESCRIBE`, and Graph Store reads.

![Query editor options popover running Demand reasoning with the RDFS profile and reporting 322 derived facts](../images/query-reasoning.png)

## Explanations, diagnostics, and entailment diffs

When a query returns an unexpected triple, or misses an expected one, Sparkles traces the derivation without manual rule debugging.

```http
POST /api/v1/datasets/{ds}/reasoning/explain
GET  /api/v1/datasets/{ds}/reasoning/diagnostics
GET  /api/v1/datasets/{ds}/reasoning/diff
POST /api/v1/datasets/{ds}/reasoning/justify
```

Request a derivation tree (`why`) or blocked-rule diagnosis (`whyNot`) over HTTP:

```sh
curl -X POST http://localhost:3030/api/v1/datasets/catalog/reasoning/explain \
  -H 'Content-Type: application/json' \
  -d '{"triple":{"s":{"type":"uri","value":"https://example.org/alice"},"p":{"type":"uri","value":"http://www.w3.org/1999/02/22-rdf-syntax-ns#type"},"o":{"type":"uri","value":"https://example.org/Employee"}},"mode":"why","maxTrees":3}'
```

The command line prints the same proof as a tree, with one `via` branch for each rule and the graph of each asserted fact:

```sh
sparkles graph reason explain --store DB --why 'ex:tom a ex:Animal'
```

Explore shows the proof with a one-line summary and a switch between **Plain**, **Manchester** and **Raw RDF**.

Diagnostics run 19 OWL 2 RL inconsistency checks, minimal justifications pinpoint the smallest conflicting axiom set, and entailment diffs compare derived triples across two commits or branches before a write or merge commits. In Explore, pressing `W` opens the Why and Why-not panel on any inferred edge.

![Explore graph highlighting inferred edges with a derivation tree tracing Alice Ng from ex:Manager through ex:Employee to ex:Person](../images/explore-why.png)

## Tradeoffs and limits

- **Materialization cap:** rule materialization defaults to 50 million derived triples and 70% of visible RAM on standalone runs (overridden with `SPARKLES_REASONER_MAX_MEMORY`).
- **Layered storage boundaries:** SHACL-AF, generated default geometries, backups, and local clones omit layered closures; restricted callers exclude layers unless proof verification is enabled, and demand mode evaluates over caller-visible premises instead.
- **SWRL and Datalog scope:** SWRL rules require a nonempty assertion head and cap at 256 head atoms and 256 body clauses; Datalog omits existential heads and standalone `?-` queries.
- **OWL 2 QL and RL nuances:** OWL 2 QL rewrites fall back to demand derivation past the union budget, and `why` explanations omit witnesses under `owl-ql`.

For exact CLI flags and HTTP payloads, see [CLI reference](../reference/cli.md) and [HTTP and protocol API](../reference/http-api.md). For OWL 2 EL and DL ontology classification, see [OWL 2 classification](owl-classification.md). For incremental maintenance, equality classes, and auto-refresh scheduling internals, see [Reasoning and validation engine](../reference/architecture/reasoning-engine.md) and [Limits and tradeoffs](../reference/limits.md).
