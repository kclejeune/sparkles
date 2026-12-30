---
description: SPARQL 1.0 to 1.2 queries and updates, Jena ARQ extensions, federated SERVICE, GraphQL, stored queries, streaming execution, disk spill, and explain plans.
---

# SPARQL, protocols, and execution

Sparkles compiles SPARQL 1.0 through 1.2 and Apache Jena ARQ queries through one planner to eager or streaming execution over compressed quad indexes. On an Intel Core i5-13500 workstation (12 GiB memory cap, 10.97M triples), Sparkles averages a 4.46 ms WatDiv geometric mean across 20 templates versus 6.97 ms for Fluree and 13.6 ms for Fuseki ([benchmarks](../BENCHMARKS.md)).

![Query execution pipeline from one planner to collected or streaming results with disk spill](../images/querying-overview.svg)

## SPARQL and ARQ extensions

A running server exposes standard Fuseki-compatible query, update, and Graph Store endpoints alongside native plan, stored-query, and running-query endpoints on every dataset:

```http
GET|POST /{dataset}/sparql
POST     /{dataset}/update
GET|POST /api/v1/datasets/{dataset}/sparql/plan
GET|POST /api/v1/datasets/{dataset}/stored-queries/{name}/run
GET      /api/v1/server/queries/{id}
```

Run a SPARQL 1.2 query against a live dataset using standard HTTP content negotiation:

```sh
curl -G http://localhost:3030/org/sparql \
  -H 'accept: application/sparql-results+json' \
  --data-urlencode 'query=SELECT ?person (COUNT(?team) AS ?teams) WHERE { ?person <urn:memberOf> ?team } GROUP BY ?person'
```

Sparkles supports the full SPARQL 1.1 query algebra, all 10 update forms, RDF 1.2 triple terms `<<( s p o )>>`, reifiers, annotations, directional literals, and SPARQL 1.2 functions.

Apache Jena ARQ extensions are enabled by default. They cover lateral joins, counted paths, graph-scoped construct forms, composite datatypes (`cdt:List` and `cdt:Map` with fold and unfold operators), ARQ property functions, statistical aggregates, and configurable `DESCRIBE` modes (CBD, symmetric CBD, outgoing, stored queries, and library callbacks).

### Aggregate error modes

Error handling in min, max, average, and group-concatenation aggregates is configurable per request or through the dataset aggregate-error settings route (default `jena`):

| Mode | `MIN` and `MAX` on error | All-error `AVG` | `GROUP_CONCAT` on IRI or number |
|---|---|---|---|
| `jena` | Unbound (ARQ) | Unbound | Lexical form |
| `sparkles` | Bound values decide | Unbound | Lexical form |
| `spec` | `MIN` unbound; bound decide `MAX` | `0` | Unbound |

### Federated queries

`SERVICE` and `SERVICE SILENT` enforce the server outbound policy (public hosts only by default, allowlists, DNS pinning, validated redirects, timeouts, and transfer caps). Jena enhancer prefixes support looping, bulk batching, caller-partitioned disk caching, parallel waves, and self queries:

```sparql
SELECT ?item ?label
WHERE {
  ?item a :Product .
  SERVICE <loop:bulk+50:cache:https://catalog.example/sparql> { ?item rdfs:label ?label }
}
```

## GraphQL, openCypher, and linked data

Alongside SPARQL, Sparkles serves schema-mapped GraphQL, read-only openCypher, stored parameterized queries, and linked-data resolution over the same dataset snapshot and access grants:

```http
GET|POST /api/v1/datasets/{dataset}/graphql
GET      /api/v1/datasets/{dataset}/graphql/schema
GET|POST /api/v1/datasets/{dataset}/cypher
GET      /ld?iri={iri}
GET      /ols4/api/ontologies
```

Administrators draft GraphQL schemas from SHACL shapes or observed graph data, optionally enable commit-pinned mutations with dry-run previews, and restrict readers to stored GraphQL queries. Linked-data routes publish dereferenceable HTML and RDF documents alongside an OLS4-compatible ontology API.

## Streaming, spill, and explain

One pull executor serves both eager and streamed responses. In `execution=auto` mode, Sparkles streams results with a cursor (including initial bindings) whenever every operator in the plan supports streaming, canceling work automatically when the HTTP client disconnects. Write transactions collect eagerly and reject explicit streaming modes.

Disk spill is enabled by default on the server to keep large sorts, hash-partitioned grouping, distinct operations, and hash or merge joins within query memory budgets. Pass `--spill encrypted` for AES-256-GCM spill frame encryption or `--spill off` to disable disk spill.

The explain route returns estimated costs, operator trees, and deterministic diagnostics (misestimates, join blowups, late filters, open paths, and budget pressure) without calling an LLM.

Sending header `Sparkles-Progress: true` exposes live per-operator row counts, wall time, CPU time, memory, and spilled bytes on the running-query route and in the browser **Plan on pattern** overlay.

![Plan on pattern comparing estimated and actual rows beside the execution plan tree](../images/plan-pattern.png)

## Tradeoffs and limits

- **Streaming coverage:** streaming and disk spill cover eligible operators; some order-dependent `DISTINCT` queries cannot spill, and write transactions collect eagerly.
- **ARQ omissions:** Sparkles omits ARQ JavaScript functions, legacy syntax variants, and JSON-output query forms.
- **Stream timeouts:** live HTTP streams enforce an idle timeout (60 s by default) and an optional transfer deadline.

## Reference

- **HTTP endpoints and headers:** [HTTP and protocol API](../reference/http-api.md) documents SPARQL, GraphQL, stored queries, linked data, explain, and running-query routes.
- **Internals:** [Query planner and executor](../reference/architecture/query-engine.md) covers characteristic sets, join ordering, Leapfrog Triejoin, and memory accounting.
- **Standards and limits:** [Standards and compatibility](../CAPABILITIES.md) lists W3C conformance counts; [Limits and tradeoffs](../reference/limits.md) covers execution caps.
