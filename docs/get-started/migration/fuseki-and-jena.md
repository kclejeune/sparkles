---
description: Migrate datasets, configurations, HTTP clients, and embedded Java code from Apache Jena and Fuseki to Sparkles.
---

# Apache Jena and Fuseki

Standard SPARQL Query, Update, Graph Store, and RDF Patch requests carry over from Apache Jena Fuseki to Sparkles, so `RDFConnectionFuseki`, `RDFConnectionRemote`, `QueryExecHTTP`, and `UpdateExecHTTP` connect without changing client protocol code. TDB2 storage directories dump and reload as N-Quads, and custom Java handlers move to the JVM library or external services. For measured results against Fuseki and TDB2, see [Engine comparison](../../COMPARISON.md) and [Benchmarks](../../BENCHMARKS.md).

## Configuration import and data transfer

Sparkles reads Fuseki `config.ttl` assemblers, service files under `configuration/`, and `shiro.ini` or `fuseki:passwd` files directly. Inspect an existing Fuseki base directory first without writing files to check conversion coverage:

```sh
sparkles config check fuseki /srv/fuseki/run
```

Generate a standalone output directory holding `serve.sh`, `load.sh`, `auth.toml`, dataset index settings, and `report.txt`:

```sh
sparkles config import fuseki /srv/fuseki/run --out sparkles-config/
```

Review `report.txt` and `auth.toml` before loading data. Pre-hashed passwords in `shiro.ini` stay commented out until replaced with argon2id hashes from `sparkles auth hash`, and partial URL rules narrow grants so callers never gain wider access than Fuseki allowed.

Stop Fuseki so TDB2 flushes cleanly, run the generated loader to dump via `tdb2.tdbdump` and bulk-load into Sparkles, verify store integrity, and start the server:

```sh
sh sparkles-config/load.sh
sparkles check --data ./data
sh sparkles-config/serve.sh
```

To trial a Fuseki directory without generating scripts first, pass `--fuseki-config` to `sparkles serve`. Startup stops immediately if the conversion report contains any unsupported entry.

## Protocol and endpoint parity

Sparkles exposes Fuseki's dataset endpoints, RDF Thrift serialization, and core `/$/` administration routes so existing scripts and monitoring keep working:

```http
POST /{dataset}/sparql
POST /{dataset}/update
PUT  /{dataset}/data?default
POST /{dataset}/patch
GET  /$/datasets
POST /$/datasets/{dataset}?state=offline
GET  /$/stats
GET  /$/backups-list
POST /$/validate/query
```

When clients read or write graphs directly at `/{dataset}/{path}`, opt in to direct Graph Store naming with `--gsp-direct-naming` on `sparkles serve`. When Prometheus dashboards expect `fuseki_requests` counters, add `--metrics-fuseki-names`. Direct naming keeps the union graph read-only and executes each HTTP request as its own transaction. See [HTTP and protocol API](../../reference/http-api.md) for the full route list.

## Feature and ARQ translation

| Fuseki or Jena feature | Sparkles equivalent | Migration note |
|---|---|---|
| `jena-text` indexes | [Text, vector, entity, and spatial search](../../features/search-and-spatial.md) | Snowball analyzers are default; verify language tags and stop-word queries. |
| GeoSPARQL (Apache SIS) | [Text, vector, entity, and spatial search](../../features/search-and-spatial.md) | WGS 84 geodesics are default; set `"distance": "haversine"` in `geo.json` for spherical distance. |
| RDFS, Jena rules, OWL | [Reasoning and rules](../../features/reasoning-and-rules.md) | Separate rule materialization from [OWL 2 classification](../../features/owl-classification.md). |
| SHACL validation | [SHACL, ShEx, and write guards](../../features/validation-and-guards.md) | Attach shapes as write-time guards; review [Limits and tradeoffs](../../reference/limits.md). |
| Java `java:` ARQ functions | [JVM library](../../reference/libraries/jvm.md) | Native server loads no Java code; port to typed stored queries or embedded JVM. |
| `.nq.gz` backups and patches | [Backup, restore, and replication](../../deploy/backup-and-replication.md) | Keep gzip dumps or use backup repositories; multi-transaction patches apply as one commit. |

## Embedded JVM cutover

Java applications that call Jena's `DatasetGraph` directly can open `DatasetGraphSparkles` through the [JVM library](../../reference/libraries/jvm.md) against a dedicated database directory. Opening a directory locked by a running server throws `SparklesDatasetLockedException`.

Inspect `dsg.stats()` during testing to separate native Sparkles queries from ARQ fallbacks. The default `AUTO` policy routes custom `java:` functions and small lookups to ARQ, while `NEVER` rejects unsupported queries immediately so gaps surface before cutover. Jena TIM remains faster on microsecond single-call lookups because Sparkles crosses JNI on each call, while Sparkles leads joins, aggregations, and bulk loads ([Benchmarks](../../BENCHMARKS.md)).

## Rollback and cutover checks

1. Compare default and named graph counts against TDB2 before retiring the original directory.
2. Diff SPARQL JSON result bags on representative queries, checking decimal formatting and `DESCRIBE` reifier settings ([Engine comparison](../../COMPARISON.md)).
3. Confirm server defaults before exposing endpoints: Sparkles binds `127.0.0.1` by default, caps query responses at 1 GiB, enforces a 60 s query timeout, and requires explicit CORS origins ([Configuration and sizing](../../deploy/configure.md)).
4. Keep the stopped TDB2 directory intact until production traffic and restore drills pass.
