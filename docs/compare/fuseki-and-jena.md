---
description: Move datasets, configurations, HTTP clients and Java code from Apache Jena and Fuseki to Sparkles.
---

# Fuseki and Jena

Standard SPARQL Query, Update, Graph Store and RDF Patch requests carry over from Apache Jena
Fuseki to Sparkles, and Jena's HTTP clients connect directly. TDB2 files must be dumped and
reloaded, and custom Java handlers move to the JVM binding or external services. See
[Sparkles versus Jena and Fuseki](../COMPARISON.md#vs-apache-jena--fuseki) for semantic
details and [Benchmarks](../BENCHMARKS.md) for measured performance against Fuseki 5.1.0,
TDB2 6.2.0 and Jena 5.6.0.

## Migration topology

How do Fuseki configuration files, TDB2 storage and Jena clients map onto a Sparkles
deployment?

```mermaid
flowchart LR
  F["Fuseki config.ttl + shiro.ini"] --> I["sparkles config import fuseki"]
  T["TDB2 directory"] --> D["tdb2.tdbdump to N-Quads"]
  I --> S["sparkles serve + auth.toml"]
  D --> S
  H["HTTP and RDFConnectionFuseki clients"] --> S
  D --> E["Embedded Sparkles store"]
  J["Java DatasetGraph callers"] --> B["JVM binding (sparkles-jena)"]
  B --> E
```

- **HTTP protocols and clients:** `RDFConnectionFuseki`, `RDFConnectionRemote`, `QueryExecHTTP`
  and `UpdateExecHTTP` connect directly, including RDF Thrift and core Fuseki admin routes
  ([Fuseki clients](../USAGE.md#fuseki-and-jena-clients)).
- **Configuration importer:** converts supported assemblers, `shiro.ini`, `fuseki:allowedUsers`,
  text, GeoSPARQL and RDFS settings and flags every unsupported item explicitly.
- **Storage and Java code:** TDB2 stores cannot open directly, and Java servlets cannot load in
  the native server; use the [JVM binding](../reference/bindings.md#jvm-sparkles-jena) where
  in-process `DatasetGraph` or `java:` functions remain necessary.

## Configuration and data transfer

1. Inspect the existing Fuseki directory without writing files to check conversion coverage.

   ```sh
   sparkles config check fuseki /srv/fuseki/run
   ```

2. Generate a standalone directory holding `serve.sh`, `load.sh`, `auth.toml`, dataset index
   files and `report.txt`.

   ```sh
   sparkles config import fuseki /srv/fuseki/run --out sparkles/
   ```

3. Review `report.txt` and `auth.toml`. Pre-hashed passwords in `shiro.ini` stay commented out
   until replaced with argon2id hashes from `sparkles auth hash`, and partial rules narrow
   grants so callers never gain extra access.
4. Stop Fuseki so TDB2 flushes cleanly, then run the generated loader to dump via `tdb2.tdbdump`
   and load into Sparkles.

   ```sh
   sh sparkles/load.sh
   ```

5. Start Sparkles and retain the original TDB2 directory until verification passes.

   ```sh
   sh sparkles/serve.sh
   ```

To trial a Fuseki setup without generating files first, start `sparkles serve` with
`--fuseki-config` ([Fuseki migration reference](../USAGE.md#migrating-from-fuseki)); startup
stops if the conversion report contains any unsupported item.

## Client and JVM cutover

- **Direct Graph Store naming:** opt in with `--gsp-direct-naming` when clients write directly
  to graph URLs. The union graph stays read-only and each HTTP request runs its own transaction.
- **Embedded Java datasets:** open `DatasetGraphSparkles` via the
  [JVM binding](../reference/bindings.md#jvm-sparkles-jena) against its own store directory;
  opening a directory held by an active server throws `SparklesDatasetLockedException`.
- **ARQ fallback policy:** inspect `dsg.stats()` to track native execution versus ARQ
  fallback. Default `AUTO` routes `java:` functions and tiny lookups to ARQ, while `NEVER`
  fails unsupported queries immediately ([Jena queries and updates](../USAGE.md#jena-queries-and-updates)).
- **Small single-JVM lookups:** Jena TIM leads microsecond single-call lookups because
  Sparkles crosses JNI on each call, while Sparkles leads joins, aggregations and bulk loads
  ([known tradeoffs](../BENCHMARKS.md#known-tradeoffs)).

## Feature mapping

- **Text and GeoSPARQL:** check `jena-text` analyzers against
  [full-text search](../search/README.md#full-text-search); set `"distance": "haversine"` in
  `geo.json` for Apache SIS spherical distance ([GeoSPARQL differences](../COMPARISON.md#geosparql)).
- **Inference and validation:** pick
  [rule materialization or rewriting](../reasoning/README.md#choosing-a-reasoning-mode)
  separately from [OWL 2 classification](../reasoning/owl-classification.md), and test shapes
  against [reasoning and validation limits](../guides-limitations.md#reasoning-and-validation).
- **Backups and patches:** pick gzip for Fuseki-style `.nq.gz` dumps or adopt
  [incremental backup repositories](../operations/README.md#backups). Multi-transaction RDF
  Patch uploads apply as one commit.

## Cutover checks

Verify default and named graph counts, diff query results across both servers and check
[server defaults](../COMPARISON.md#server-defaults) (1 GiB response cap, loopback bind, CORS
and 60 s query timeout) before routing production traffic to Sparkles.
