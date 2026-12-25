# G08: Converting a Fuseki configuration

> **Status:** implemented
>
> **Phases:** One phase, shipped on 2026-10-03: `sparkles config import fuseki`, its
> `--check` report (also `sparkles config check fuseki`), and `serve --fuseki-config`.
>
> **User docs:** [Usage: Migrating from Fuseki](../USAGE.md#migrating-from-fuseki) ·
> [Features](../server/README.md#server-and-protocols) ·
> [Comparison with Jena](../COMPARISON.md#vs-apache-jena--fuseki)
>
> This is the design as written before implementation. The [Outcome](#outcome) section at
> the end records how it landed.

This spec draws on the Sparkles code and on Apache Jena's sources (Apache-2.0): Fuseki's
configuration reader (`FusekiConfig`, `FusekiServer.Builder`, `FusekiVocab`, `Auth`,
`FMod_Shiro`), the assemblers of TDB2, text indexes (`TextVocab`), GeoSPARQL
(`GeoAssembler`, `VocabGeoSPARQL`) and graph access control (`VocabSecurity`), the
example configurations in `jena-fuseki2/examples` and the test configurations in
`jena-fuseki2/jena-fuseki-main/testing`. Apache Shiro's documentation of `shiro.ini` and
Eclipse Jetty's documentation of its realm properties file describe the user files.

## 1. Summary

A Fuseki deployment is described by assembler files. `config.ttl` names the server and
its services, and Fuseki's full server also reads every file in `run/configuration/`.
The services name their endpoints and their datasets, and the datasets are TDB2
databases, in-memory datasets, text-indexed datasets, GeoSPARQL datasets, inference
models, RDFS views or access-controlled views. Users and passwords come from `shiro.ini`
or from the password file that `fuseki:passwd` names, and `fuseki:allowedUsers` limits
who may use a service or an endpoint.

Sparkles reads the part of such a description that maps to one dataset in
`POST /$/datasets` and refuses the rest. Migrating a deployment therefore means reading
each file and translating it by hand into `serve` flags, settings files and an auth
configuration. This spec adds a converter that does the translation and says what it
could not translate:

```
sparkles config import fuseki config.ttl --out sparkles/
sparkles config check fuseki run/
sparkles serve --fuseki-config config.ttl
```

Goals:
- Every element of a Fuseki configuration is accounted for in a report, as converted,
  approximated, a manual step, ignored or unsupported. Nothing is dropped silently.
- The output starts a Sparkles server that serves the same datasets at the same URLs,
  with the same text and spatial indexes, inference, timeouts and access rules, as far
  as Sparkles has them.
- Access never widens. Where Sparkles cannot express a Fuseki rule exactly, the converted
  rule grants less, and the report says so.
- Passwords are hashed with argon2id when they are in plain text. A password never
  appears in the report, in logs or in any file other than the hashed auth
  configuration.
- The exit status tells a script whether something important could not be converted.

Non-goals:
- Copying data out of TDB2 or TDB1 databases. Sparkles cannot read their files. The
  output says how to export each one with Jena's `tdb2.tdbdump` and load it.
- Custom Java code: `ja:loadClass`, `fuseki:implementation` and custom operations.
- A general assembler interpreter. Graphs assembled from parts of other datasets
  (`ja:UnionModel`, a `tdb2:GraphTDB2` that renames a graph) have no Sparkles equivalent.
- Shiro realms other than the `[users]` section of `shiro.ini`, such as LDAP. The report
  points to OIDC or a forward-auth proxy instead.

## 2. Input

`config import fuseki` takes one or more paths. A file is read as RDF in the syntax its
extension names (Turtle, TriG, N-Triples, N-Quads, RDF/XML or JSON-LD). A directory is
read as a Fuseki base directory: its `config.ttl`, every RDF file in its `configuration/`
subdirectory, and its `shiro.ini`. When the input is a file, a `shiro.ini` and a
`configuration/` directory next to it are read too, and the report names them.
`--shiro FILE` and `--passwd FILE` name the user files explicitly.

Each file is parsed into its own graph with its own blank nodes, as Fuseki does. The
server resource (`rdf:type fuseki:Server`) may be in any one file, and a second one is an
error. Services are those that the server lists in `fuseki:services`, else every
`fuseki:Service` of every file. Relative paths in `ja:data`, `ja:externalContent`,
`ja:rdfsSchema`, `ja:rulesFrom` and `fuseki:passwd` are resolved against the directory
of the file that names them, and the report shows the resolved path. Fuseki resolves
some of them against its working directory, which is usually the same directory.

## 3. Output

`config import` writes into `--out DIR` (default `sparkles-config`), which must be empty
or missing unless `--force` is given:

| File | Content |
|---|---|
| `serve.sh` | `sparkles serve` with the flags of §4, run from its own directory. Extra arguments are passed on. |
| `load.sh` | The steps that move the data: `tdb2.tdbdump` and `sparkles load` for each TDB database, `sparkles load` for data files, and `sparkles infer` for inference. |
| `auth.toml` | The auth configuration of §6, mode `0600`, when the configuration has users or access rules. |
| `datasets/NAME/text.json` | The full-text configuration of §5.3. |
| `datasets/NAME/geo.json` | The spatial index configuration of §5.4. |
| `datasets/NAME/*` | Copies of the RDFS schema, inference schema and rule files a dataset uses. |
| `report.txt` | The report of §7. |

Persistent datasets live in `db/NAME` under the output directory and are served with
`--loc NAME=db/NAME`. In-memory datasets are served with `--mem NAME`. `--check` writes
nothing and only prints the report. `config check` is the same as
`config import --check`. `--format json` prints the report as JSON.

`serve --fuseki-config PATH` runs the same conversion when the server starts and applies
the result directly. It refuses to start when the report has an unsupported item. It
loads the data files of in-memory datasets at each start, as Fuseki does. Its persistent
datasets live in `<data>/fuseki/NAME`, and the auth configuration it generates is
written to `<data>/fuseki/auth.toml` unless `--auth-config` is given. Flags given on the
command line win over the converted ones.

## 4. Server settings

| Fuseki | Sparkles | Report |
|---|---|---|
| `fuseki:Server` with `fuseki:services` | the datasets of the listed services | converted |
| `ja:context [ ja:cxtName "arq:queryTimeout" ; ja:cxtValue "N" ]` | `--timeout N/1000` | converted |
| `arq:queryTimeout "N,M"` (first result, overall) | `--timeout M/1000` | approximated: Sparkles has no time limit for the first result |
| `arq:updateTimeout` | `--update-timeout` | converted |
| `tdb:unionDefaultGraph`, `tdb2:unionDefaultGraph` in a context | `--union-default-graph` | converted when it holds for every dataset |
| `aggregateErrors` (`urn:x-sparkles:symbol#aggregateErrors`) in the server's context | `--aggregate-errors` | converted, and a value other than `jena`, `sparkles` or `spec` is unsupported |
| `aggregateErrors` in a dataset's or an endpoint's context | the dataset's reading of errors in aggregates, set at the start unless the dataset has one | converted, approximated for an endpoint, and reported with the `PUT /$/aggregate-errors/{ds}` to run for a converted directory |
| `fuseki:contextPath "/ABC"` | none | unsupported: datasets are served at the root, so a reverse proxy has to strip the prefix |
| `fuseki:pingEP`, `fuseki:statsEP`, `fuseki:metricsEP`, `fuseki:compactEP` | always served; `metricsEP true` adds `--metrics-fuseki-names` | converted |
| `fuseki:passwd`, `fuseki:realm`, `fuseki:auth "basic"` | §6 | converted |
| `fuseki:auth "digest"` | Basic | approximated |
| `fuseki:allowedUsers` | §6 | converted |
| `ja:loadClass` | none | unsupported |
| other `ja:context` symbols | none | ignored, each named |

Fuseki listens on every interface and Sparkles on loopback. `serve.sh` keeps Sparkles'
default and the report says how to listen on the network, which needs `--auth-config` or
`--allow-open-network` (see [Network exposure](../USAGE.md#network-exposure)).

A timeout in the context of a dataset or an endpoint applies to that dataset in Fuseki.
Sparkles' timeouts are per server, so the converter takes the server's value when there
is one, else the largest of the others, and reports the difference as approximated.

## 5. Services and datasets

### 5.1 Endpoints

Endpoints come from `fuseki:endpoint` and from the older `fuseki:serviceQuery`,
`fuseki:serviceUpdate`, `fuseki:serviceUpload`, `fuseki:serviceShacl`,
`fuseki:serviceReadGraphStore` and `fuseki:serviceReadWriteGraphStore`. Sparkles serves
the standard operations at fixed names, the same table that the assembler bodies of
`POST /$/datasets` use. Queries are served at the dataset URL, `sparql` and `query`.
Updates are served at the dataset URL and `update`. `gsp-rw` is served at the dataset
URL and `data`, `gsp-r` also at `get`, `patch` at the dataset URL and `patch`, `upload`
and `shacl` at their names, and `prefixes-r` and `prefixes-rw` at `prefixes`. An endpoint
at one of these names converts. Any other name is unsupported, because clients would
find nothing at its URL. The report names the URL Sparkles serves instead.
`gsp-direct-r` and `gsp-direct-rw` turn on `--gsp-direct-naming=NAME=read` or
`--gsp-direct-naming=NAME=read-write` for the service's dataset. A custom operation or
`fuseki:implementation` is unsupported.

Sparkles serves every operation on every dataset. A Fuseki service without write
endpoints is read-only. When every service is read-only, `serve.sh` gets `--read-only`.
When only some are, the auth configuration of §6 grants the anonymous caller, and each
user, only the endpoints that Fuseki served.

### 5.2 Datasets

The dataset of a service is resolved through its wrappers:

| Fuseki | Sparkles | Report |
|---|---|---|
| `tdb2:DatasetTDB2`, `tdb2:DatasetTDB`, `tdb:DatasetTDB` with a location | a persistent dataset, with a `tdb2.tdbdump` step in `load.sh` | manual step |
| the same at `--mem--`, `ja:MemoryDataset`, `ja:DatasetTxnMem` | an in-memory dataset | converted |
| `ja:data` on an in-memory dataset | a persistent dataset loaded by `load.sh`; `serve --fuseki-config` loads it into memory at each start | approximated for `config import`, converted for `serve` |
| `tdb2:unionDefaultGraph true` | `--union-default-graph` when every dataset agrees | converted, else unsupported |
| `ja:RDFDataset` whose graphs are `ja:MemoryModel`s with `ja:externalContent` | the files loaded into the default graph or into each `ja:graphName` | as `ja:data` |
| `ja:RDFDataset` whose graphs are the default graph or the union graph of one TDB2 dataset, under their own names | that dataset, with `--union-default-graph` for `urn:x-arq:UnionGraph` | converted |
| `ja:RDFDataset` that selects or renames graphs of a TDB2 dataset, `ja:UnionModel` | none | unsupported, with a pointer to clones of selected graphs |
| `ja:InfModel` in the default graph | §5.5 | approximated |
| `ja:DatasetRDFS` with `ja:rdfsSchema` | `--rdfs NAME=FILE` | converted |
| `text:TextDataset` | §5.3 | converted or approximated |
| `geosparql:GeosparqlDataset` | §5.4 | converted or approximated |
| `access:AccessControlledDataset` | §6.3 | converted |
| one dataset shared by two services | one dataset, served under the first service's name | unsupported for the other names, since Sparkles has no aliases |

### 5.3 Text indexes

`text:TextDataset` with a `text:TextIndexLucene` becomes `datasets/NAME/text.json` and
`--text NAME=…`. The entity map's `text:map` gives `predicates`, the list of every
`text:predicate`. Sparkles indexes literals per predicate, so the field names do not
matter, and the report lists them with their predicates. These parts are approximated
and named in the report:

- A search without a property searches every indexed predicate in Sparkles, and only the
  `text:defaultField` in Jena. This differs when the map has more than one field.
- Lucene's analyzers. Sparkles splits words, lowercases and folds to ASCII. A
  `text:LocalizedAnalyzer` with `text:language` adds that language to `languages`, and
  `text:multilingualSupport true` adds the 20 languages that jena-text analyzes and
  Sparkles has an analyzer for. Each language gets the analyzer closest to Lucene's,
  which is the one that follows Lucene's for English, French, Spanish, Italian,
  Portuguese, German, Dutch, Russian, Swedish, Chinese, Japanese and Korean, and the
  Snowball one for the others ([F03](F03-full-text-search/SPEC.md#outcome)). Stop words,
  keyword analyzers, `text:ConfigurableAnalyzer`, `text:DefinedAnalyzer` and
  `text:queryAnalyzer` have no equivalent.
- `text:propLists`.

`text:directory`, `text:entityField`, `text:uidField`, `text:graphField`,
`text:langField` and `text:storeValues` are ignored, because Sparkles keeps the index in
the database, always records graphs and languages, and always can highlight. Any other
index type, such as Elasticsearch, is unsupported.

### 5.4 GeoSPARQL

`geosparql:GeosparqlDataset` (or `geosparql:geosparqlDataset`) becomes
`datasets/NAME/geo.json` and `--geo NAME=…`, since Jena always builds a spatial index
for it. `geosparql:queryRewrite` (true by default) sets `queryRewrite`.
`geosparql:inference` (true by default) adds `sparkles infer --vocab geosparql` to
`load.sh`, and `geosparql:applyDefaultGeometry` adds `--geo-default-geometry`.
`geosparql:spatialIndexFile`, `geosparql:indexEnabled`, `geosparql:indexSizes` and
`geosparql:indexExpiries` concern Jena's index files and caches and are ignored.
`geosparql:srsUri` is approximated, because Sparkles' index works on WGS 84 coordinates
whatever the preferred CRS is.

### 5.5 Inference

A `ja:InfModel` becomes a materialization in `load.sh` and `--auto-reason 5` in
`serve.sh`, which re-runs it a few seconds after writes stop. Jena's inference models
answer queries over the current data at once, so this is approximated.

| `ja:reasonerURL` | Sparkles |
|---|---|
| `…/RDFSExptRuleReasoner` | `--profile rdfs` |
| `…/TransitiveReasoner` | `--profile rdfs`, a superset |
| `…/OWLFBRuleReasoner`, `…/OWLMiniFBRuleReasoner`, `…/OWLMicroFBRuleReasoner` | `--profile owl-rl` |
| `…/GenericRuleReasoner` with `ja:rulesFrom` or `ja:rule` | `--rules FILE`, copied or written into `datasets/NAME/` |

`ja:schema` on the reasoner is loaded into the graph `urn:x-sparkles:fuseki:schema` and
passed to `infer` with `--ontology-graph`. Its base model is loaded as data, as in
§5.2.

A GenericRuleReasoner's rule mode chooses the dataset's query-time reasoning
([F17](F17-query-time-reasoning.md) §5.3). Jena reads `jr:ruleMode`
(`http://jena.hpl.hp.com/2003/RuleReasoner#ruleMode`) from the configuration resource
that its InfModel assembler passes, the `ja:InfModel` itself, and the converter reads it
there.

| `jr:ruleMode` | Sparkles |
|---|---|
| `hybrid`, or none, which is Jena's default | The rules are materialized, and the query-time default is `auto`. Queries read the materialization and derive the facts of backward rules on demand. The setting also records the rules, so queries derive on demand while no materialization is there. |
| `backward` | Nothing is materialized. `infer --query-default demand --query-only` records the rules as the dataset's query-time reasoning, and every query derives what it needs. |
| `forward`, `forwardRETE` | The rules are materialized, and queries read the materialization. |

## 6. Users and access

### 6.1 Users

Users come from `shiro.ini`'s `[users]` section (`name = password, role…`) or from the
Jetty realm file that `fuseki:passwd` names (`name: password[, role…]`). A password in
plain text becomes an argon2id hash with the parameters of `sparkles auth hash`. A
password in another form is unsupported for that user: Shiro hashes (`$shiro1$…`, or a
`[main]` section that sets a hashing credentials matcher) and Jetty's `MD5:`, `CRYPT:`
and `OBF:` forms. The user is then written to `auth.toml` as a comment, and the operator
sets a new password with `sparkles auth hash`. `--check` hashes nothing.

### 6.2 Who may use what

Fuseki applies two filters in turn. Shiro's `[urls]` rules come first, by the first
pattern that matches the request path. `fuseki:allowedUsers` on the server, the service
and the endpoint all must allow the user. The converter evaluates both for each dataset
and operation and for each principal, which is the anonymous caller or a named user:

- `anon` allows everyone. `authcBasic`, `authc` and `user` allow every user.
  `roles[a,b]` allows the users that have all of the roles. `localhostFilter` and
  `perms[…]` allow nobody here and are reported as approximated, since Sparkles cannot
  test them and access must not widen.
- `fuseki:allowedUsers "*"` allows every user, `"_"` everyone, `"!"` or an empty list
  nobody, and a list of names those users.

The result is written as grants. A principal that may use a write operation gets
`write` on the dataset, otherwise `read`. When its operations include queries (and
updates, for `write`), it can already do what the other endpoints do, so the grant has
no `endpoints`. Otherwise the grant lists them, mapped as in [C12](C12-graph-access-control.md):
`query`, `update`, `gsp-r`, `gsp-rw`, `upload`, `patch`, `shacl`, and `info` for the
prefixes operations. The anonymous caller's grants go under `[anonymous]`.

Shiro rules for `/$/**` decide who administers the server. A role that the rule
requires becomes a Sparkles role with `server = ["server-admin"]`. A rule that requires
only authentication gives `server-admin` to every user, as in Fuseki, and the report
says so. `localhostFilter`, the default of Fuseki's own `shiro.ini`, has no equivalent
once authentication is on, so the report asks for a user with `server-admin`.

A configuration without users and without access rules gets no `auth.toml`, and the
server stays open on loopback, as Sparkles always is without authentication.

### 6.3 Graph access control

`access:AccessControlledDataset` with an `access:SecurityRegistry` becomes grants
limited to graphs, following the table in
[API: Mapping Fuseki's configuration](../API.md#mapping-fusekis-configuration). Each
`access:entry`, in list form `("user" <g1> <g2>)` or as `access:user` and
`access:graphs`, adds the graphs to that user's `read` grant on the dataset. A user
without an entry gets no grant. `<urn:x-arq:DefaultGraph>` keeps its name. Fuseki
allows graph access control on read-only services only, so the grants are `read`.

## 7. The report

Each element of the configuration becomes one line with its kind, the place in the
configuration (`service /ds`, `dataset /ds`, `server`, `shiro.ini [urls]`), and what
happened. The kinds are:

| Kind | Meaning |
|---|---|
| `converted` | Sparkles behaves as Fuseki did. |
| `approximated` | Sparkles behaves close to Fuseki, and the line says how it differs. |
| `manual` | The output says what to run, such as exporting a TDB2 database. |
| `ignored` | The element has no effect in Sparkles, such as `tdb2:location` or `rdfs:label`. |
| `unsupported` | Sparkles has no equivalent, and clients or users will notice. |

The exit status is 0 when nothing is unsupported, 1 when something is, and 2 when the
input cannot be read or holds no Fuseki service. `config import` still writes its output
when the status is 1, so that the operator can fix the rest by hand.

## 8. Acceptance examples

- A1. `config-1-mem.ttl` from Jena's examples converts with status 0 to `--mem dataset`.
- A2. `config-tdb2.ttl` converts to `--loc dataset=db/dataset`, with a `tdb2.tdbdump`
  step in `load.sh` and `--union-default-graph` from the endpoint's context.
- A3. `config-text-tdb2.ttl` gives a `text.json` whose `predicates` is `[rdfs:label]`.
- A4. `config-inference-1.ttl` gives `sparkles infer --profile owl-rl` and loads
  `Data/data.ttl`.
- A5. `config-timeout-server.ttl` gives `--timeout 10`, and `config-timeout-endpoint.ttl`
  gives `--timeout 60` with an approximated line.
- A6. `rdfs/config-rdfs.ttl` gives `--rdfs dataset=…/vocabulary.ttl`.
- A7. `tdb2-select-graphs.ttl` exits with status 1 and names the selected graphs.
- A8. The access test configuration `config-server-1.ttl` with a password file gives an
  `auth.toml` that `sparkles auth check` accepts, in which `user1` and `user3` read
  `database1` and nobody else does.
- A9. A `shiro.ini` with `admin = pw, administrator` and `/$/** = authcBasic,roles[administrator]`
  gives a user `admin` with an argon2id hash and the role `administrator` with
  `server-admin`. The report never contains `pw`.
- A10. For every Jena example that the assembler bodies of `POST /$/datasets` accept, the
  converter gives a dataset of the same name and type.
- A11. `serve --fuseki-config` on a configuration with `ja:data` serves the loaded data.

## 9. Rejected alternatives

- **Reading assembler files at every start as Sparkles' own configuration.** The
  assembler vocabulary is open-ended and tied to Java classes, and Sparkles' settings live
  with each dataset. `serve --fuseki-config` exists for trying a deployment out, and the
  converted files are what a migration keeps.
- **Approximating `localhostFilter` with anonymous grants.** Sparkles cannot tell a local
  caller from a remote one once the server listens on the network, so this would widen
  access.
- **Per-dataset timeouts.** They would be a new server feature for one migration case.
  The report names the datasets whose timeout changes.
- **Dataset aliases.** A second name for the same store would complicate the registry,
  the metrics and the access checks. The report names the services that share a dataset.

## 10. Code layout

`crates/sparkles-runtime/src/fuseki_config/` holds the reader of configuration graphs
(`graph.rs`), the user files (`users.rs`), the conversion into a plan with its report
(`convert.rs` and `access.rs`), the writer of the output directory (`write.rs`) and the
command (`mod.rs`). The endpoint table of §5.1 moves out of
`http/fuseki/assembler.rs` so that both readers share it. The Jena configurations used by
the tests are copied unchanged into `testsuite/fuseki/jena` with Jena's license
and notice.

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [`G08-fuseki-configuration.md`](G08-fuseki-configuration.md), written on
  2026-10-03 independently from:
  - the Sparkles code, including the assembler bodies of `POST /$/datasets`, the auth
    configuration and the settings files of each dataset;
  - Apache Jena's sources (Apache-2.0): Fuseki's `FusekiConfig`, `FusekiServer.Builder`,
    `FusekiVocab`, `Auth`, `Users`, `BuildLib` and `FMod_Shiro`, the assemblers' vocabularies
    `TextVocab`, `VocabGeoSPARQL` with `GeoAssembler`, and `VocabSecurity`, read for
    behaviour and defaults. No code was copied;
  - Jena's example configurations in `jena-fuseki2/examples` and the test
    configurations in `jena-fuseki2/jena-fuseki-main/testing` and
    `jena-integration-tests/src/test/files/GeoAssembler`, copied unchanged into
    `testsuite/fuseki/jena` with Jena's license and notice;
  - Apache Shiro's documentation of `shiro.ini` and Eclipse Jetty's documentation of its
    realm properties file.
- **Implementation** (2026-10-03): from the spec and the Sparkles code. **Dependencies:**
  none new.
- **Rejected** (spec §9):
  - reading assembler files as Sparkles' own configuration;
  - approximating `localhostFilter` with anonymous grants;
  - per-dataset timeouts;
  - dataset aliases.

## Outcome

The HTTP assembler reads the same configuration graph and legacy endpoint
vocabulary as startup. It accepts resource-valued legacy endpoints and checks
write operations after alias resolution. A request still describes one service
and cannot install arbitrary wrappers or change server permissions.

**Delivered.** All of §2 to §7 landed on 2026-10-03 in
`crates/sparkles-runtime/src/fuseki_config/`. The conversion is split over more files than
§10 planned: `service.rs` reads services, endpoints and the dataset wrappers, `parts.rs`
reads text indexes, GeoSPARQL, registries, assembled datasets and reasoners, and
`report.rs` holds the report. `endpoints.rs` holds the table of §5.1, which the assembler
bodies of `POST /$/datasets` now use too. `sparkles config import fuseki` writes the
files of §3, and `serve --fuseki-config` writes its settings files and auth configuration
under `<data>/fuseki/`.

**Deviations and decisions.**
- A Fuseki configuration in which every service is read-only gets `--read-only` and no
  auth configuration. When only some services are read-only, the converter writes an
  auth configuration whose anonymous grants follow each service's endpoints, as §5.1
  says, so a server that was open in Fuseki starts with authentication on.
- `--auto-reason 5` is left out on a read-only server, where the data cannot change.
- A query grant has no `endpoints` limit, because a query can read whatever the Graph
  Store endpoints return. A grant is limited to endpoints only when the operations lack
  queries, or lack updates for a `write` grant.
- A shared dataset is found through its wrappers too, so a plain service and an
  access-controlled view of the same TDB2 dataset count as sharing it.
- A union-default-graph setting in an endpoint's context applies to the whole dataset,
  and the report says so.
- `serve --timeout` and `--update-timeout` have no clap default any more, so that a
  converted timeout applies unless the flag is given. The defaults stay 60 and 0 seconds.
  A converted timeout above 30 minutes also raises `--max-timeout`.
- `serve --fuseki-config` materializes inferences at the first start of a dataset that
  has none recorded, and loads a reasoner's `ja:schema` files into in-memory datasets.
  A persistent dataset starts empty and logs the `tdb2.tdbdump` step.
- A user that access rules name but no user file defines is reported as ignored, since
  Fuseki could not authenticate it either.
- Paths in the report are relative to the working directory, and the scripts use
  absolute ones.

**Tests.** `fuseki_config/tests.rs` converts every configuration in
`testsuite/fuseki/jena` and checks A1 to A10: memory and TDB datasets, the union
default graph, the text index against `TextConfig`, inference with and without a schema,
the three timeout examples, RDFS on read, selected graphs, endpoint names, the context
path, `allowedUsers` with a password file, endpoint users, graph access control, a
Fuseki base directory with `shiro.ini` whose `auth.toml` passes `FileConfig::load`, and
GeoSPARQL against `GeoConfig`. A10 compares five of Jena's examples with the assembler
bodies. `users.rs` and `access.rs` have unit tests for Shiro's sections and filters,
password forms, Ant patterns and Fuseki's `allowedUsers` rules.
`tests/cli_config.rs` runs the binary: the exit statuses 0, 1 and 2, `--check` and
`config check`, `--format json`, `--force`, a base directory whose `auth.toml` passes
`sparkles auth check`, the converted `serve.sh` of a text and a GeoSPARQL configuration
started on a port in 5540–5559, and A11 with `serve --fuseki-config`.

**Command rename.** On 2026-10-03 the converter moved from a Fuseki-specific command
group to `sparkles config import fuseki`, and `sparkles config check fuseki` became the
shorthand for `config import fuseki --check`. The first argument names the kind of
configuration, so that other servers' configurations can be added beside Fuseki's. The
behaviour, the exit statuses and the report did not change. The output files changed
only in the command that the header comments of `serve.sh` and `auth.toml` name, and
`serve --fuseki-config` kept its name. The CLI code is in `config_cmd.rs`, which calls
`fuseki_config`, and the Jena configurations moved to `testsuite/fuseki/jena`. This spec
uses the new command names throughout.

**Not built.** Per-dataset timeouts, dataset aliases, Shiro realms other than `[users]`,
custom operations and Java code (§1 non-goals and §9). Jetty's `OBF:` passwords are not
decoded, although the obfuscation is reversible, so that the converter never handles a
recoverable secret that the operator did not write in plain text. `ja:literalContent`
is unsupported.

### Rule modes and query-time reasoning

Built for roadmap item 19 with [F17](F17-query-time-reasoning.md) Phase 2. Before it,
every GenericRuleReasoner was materialized forward, and the converter reported a
`ja:mode` that Jena does not read. The converter now reads `jr:ruleMode` from the
`ja:InfModel`, where Jena's InfModel assembler passes it to the reasoner, and §5.5's
table maps each mode to a query-time default. The hybrid mode, which is Jena's default,
maps to `auto` rather than the `demand` that F17 §5.3 first named, since `auto` reads the
materialization for the patterns forward rules answer and derives the facts of backward
rules, as Jena's hybrid engine does. The backward mode materializes nothing and records
the rules in the dataset's query-time setting. `load.sh` does that with the new
`infer --query-default demand --query-only`, which records `--rules` or `--profile` and
the input graph options without a run, and `serve --fuseki-config` does it with
`Dataset::set_query_reasoning` at the first start of an in-memory dataset. Under the
hybrid mode that setting holds the rules too, since a query that arrives before the first
materialization ends, or after one fails, has nothing else to derive with. A dataset whose
setting already names a default keeps it. `--auto-reason` is left out when every
inference model is backward, since nothing is materialized. An unknown `jr:ruleMode` is
reported as unsupported. The hybrid mode's rule text starts with `@hybrid jena .`, so a
forward rule's nested backward rules run at query time as F17 §5.2 describes. The tests
are `rule_modes_choose_the_query_time_default` in
`fuseki_config/tests.rs` and `a_hybrid_configuration_derives_before_a_materialization` in
the server's reasoning router tests.

### Roadmap follow-ups (2026-10-12)

**Landed for item 5 (2026-10-13): read-only direct endpoints.** A `gsp-direct-r` endpoint
was served read-write because the converter turned both direct operations into the one
server-wide flag, and only grants limited the writes. Direct naming now has a mode per
dataset. `serve --gsp-direct-naming` alone still means every dataset with writes, and
`--gsp-direct-naming=NAME` and `--gsp-direct-naming=NAME=read|read-write` (repeatable)
name datasets. The `direct` handler in `http/fuseki.rs` answers `404` for a dataset with
no mode and `405` with `Allow: GET, HEAD, OPTIONS` for a write to a dataset in `read`
mode, before authorization is consulted. The converter writes one value per dataset
(`read-write` when a service lists both operations) and no longer reports the endpoint
as approximated. A dataset's description lists `gsp-direct-r` or `gsp-direct-rw` as its
mode says. The tests are `read_only_direct_naming_refuses_writes` in
`http/router_tests/fuseki.rs` and `direct_naming_is_per_dataset_and_keeps_its_mode` in
`fuseki_config/tests.rs`. Under `--fuseki-config`, a command-line value for a dataset wins
over the converted one in both directions, and a bare flag covers only the datasets that no
entry names. The test is `direct_naming_flags_win_over_the_fuseki_config` in `state.rs`. With auth on,
a write to a read-only direct endpoint needs only read access, as `/{ds}/patch` does for a
refused method, so readers get the `405` and callers without read access keep the usual
401, 403 or 404. The test is `read_only_direct_naming_answers_readers_with_405` in
`http/router_tests/auth/mod.rs`. An assembler body on `POST /$/datasets` that lists
`gsp-direct-rw` or `gsp-direct-r` is accepted only when `--gsp-direct-naming` covers that
dataset, and `gsp-direct-rw` is refused for a dataset the flag makes read-only. The test is
`direct_endpoints_need_their_dataset_named` in `http/fuseki/assembler.rs`.
The modes come from the command line, so the setting and its
route in C19's settings, and assembler bodies, remain with item 76 below.

**Item 76 (Tier 5, [ROADMAP](../ROADMAP.md)): complete assembler bodies, and Graph Store
direct naming per dataset.** The item's third part, JVM metrics, belongs to
[P04](P04-jvm-bindings/README.md).

* **What is missing today: assembler bodies.** `POST /$/datasets` with a Fuseki service
  description is read by `crates/sparkles-http/src/fuseki/assembler.rs`, not by the
  converter. Its module comment lists what it refuses with a `400` that names the
  element: dataset types other than TDB1, TDB2 and the in-memory ones (so text indexes,
  inference models and GeoSPARQL datasets), `ja:data`, access control, contexts, custom
  endpoint names and services without a write endpoint. The converter of this spec reads
  all of those (`parts.rs` for text indexes, GeoSPARQL, registries, assembled datasets and
  reasoners; `service.rs` for wrappers and endpoints), and `serve --fuseki-config` applies
  them at start through `fuseki_config::prepare_serve` and `fuseki_config::start`. So the same
  `config.ttl` works at start and fails at runtime.
  [COMPARISON](../COMPARISON.md) says assembler bodies are read "for the part that maps to
  a Sparkles dataset".
* **Design: one reader for both paths.** The assembler body handler calls the converter
  on the body as a one-service configuration, in a new entry point
  `fuseki_config::for_dataset(body, format, server) -> DatasetPlan`, which returns the
  dataset's kind and name, its settings (text, GeoSPARQL, RDFS on read, reasoning with its
  schema), data to load and a report. The handler then:
  1. refuses the body with the converter's report when any element is `unsupported`, as
     today, and answers with the report when `?dryRun=true`;
  2. creates the dataset, writes its settings through the same library calls that
     `/$/text/{ds}`, `/$/geo/{ds}`, `/$/rdfs/{ds}` and `/$/reason/{ds}` use, so they are
     the dataset's runtime settings like any others;
  3. runs the loads of `ja:data` and the first materialization as a task under
     `/$/tasks`, as `fuseki_config::start` runs them at start, and answers `202` with the
     task when there is work, `200` otherwise.
  `ja:data` reads files on the server, so it needs `server-admin` and a path under
  `serve --load-dir`, the rule SPARQL `LOAD <file:…>` follows (`FileLoads` in
  `crates/sparkles-core/src/sparql/mod.rs`).
* **What stays refused.** Access control in the description (`fuseki:allowedUsers` and
  graph access), because grants live in the auth configuration file and have no runtime
  API; the report says which `auth.toml` entries the converter would write. Per-dataset
  timeouts and custom endpoint names, which §1's non-goals and the Outcome's "Not built"
  keep out. Java classes in `ja:` descriptions.
* **What is missing today: direct naming.** `serve --gsp-direct-naming` sets one
  server-wide `AppState::gsp_direct_naming` (`crates/sparkles-runtime/src/state.rs`), and
  `http/fuseki.rs` serves `/{ds}/{path}` as the graph named by the request URL for every
  dataset when it is on. The converter turns a `fuseki:gsp-direct-rw` or
  `fuseki:gsp-direct-r` endpoint on any one service into that flag and reports it as
  approximated ("--gsp-direct-naming, which applies to every dataset", `service.rs`), and
  an assembler body with such an endpoint is refused unless the flag is on. A read-only
  `gsp-direct-r` endpoint gets the same routes as `gsp-direct-rw`; only grants limit
  writes. The mode follows the name, so a renamed dataset loses it.
* **Design: a per-dataset setting.** Direct naming becomes a dataset setting,
  `gspDirectNaming: "off" | "read" | "read-write"`, stored with the dataset's other
  Fuseki-compatibility settings and changed through C19's settings routes as a member of
  a new `fuseki` settings kind, so the settings file can declare and lock it. The flag
  takes values: `--gsp-direct-naming` alone keeps meaning every dataset with
  `read-write`, and `--gsp-direct-naming NAME[=read|read-write]` (repeatable) names
  datasets. The `direct` handler reads the dataset's value: `off` is `404` as today, and
  `read` answers `405` with `Allow: GET, HEAD, OPTIONS` to writes, before authorization
  decides anything else. The converter writes the per-dataset form for each service
  that has a direct endpoint and stops reporting it as approximated, and assembler
  bodies with such an endpoint set the dataset's value.
* **Order.** Direct naming per dataset first (S), since it changes one handler and one
  setting. Assembler bodies second (M), since they need the task path and the
  settings writes.
* **Tests.** A10's comparison of Jena's examples with assembler bodies extends to the
  text, GeoSPARQL and inference examples of `testsuite/fuseki/jena`, which must now be
  accepted and produce the settings `serve --fuseki-config` produces for the same file.
  A body with `fuseki:allowedUsers` is still refused with its report. Two datasets, one
  with `read` and one with `off`, answer a direct `GET`, a direct `PUT` and a request to
  the other dataset as the setting says.

**Landed for item 76: assembler bodies.** `POST /$/datasets` reads a service description
with the converter of this spec. `fuseki_config::runtime` holds the entry point, and
`Mode::Runtime` marks what differs from a configuration file: data loads once, a setting
that would be ignored at start is refused, and files are resolved under `serve --load-dir`
without probing outside it. Text indexes, GeoSPARQL, RDFS on read, aggregate errors,
`ja:data` and inference are applied. The load commits every file or none and runs as a
task, and the first materialization is a second task. `?dryRun=true` answers with the
report. [API.md](../API.md#assembler-bodies) describes the contract. The tests are the
`an_assembler_*` and `a_dry_run_reports_a_refused_assembler` cases in
`router_tests/fuseki.rs`, the unit tests in `fuseki/assembler.rs`, and A10 in
`runtime_tests/fuseki_assembler.rs`, which compares the settings of a posted description
with those of `serve --fuseki-config` for the same file.

The implementation departs from the design above in three ways.

* The answer without a task stays `201`, as for every other created dataset, and not `200`.
* A service without a write endpoint is still refused. Sparkles would serve the update
  endpoints that the description leaves out, so the query-only GeoSPARQL and inference
  examples of `testsuite/fuseki/jena` need an update endpoint. A10 adds one to them.
* Direct naming keeps its modes per dataset on the command line. The `gspDirectNaming`
  setting and its route are not built and remain with item 76.

#### Interop and query surfaces workstream

These phases belong to [ROADMAP](../ROADMAP.md) item 465, the interop and query surfaces workstream. Each phase gets its own numbered item when it is ready to start.

**Triple and quad pattern fragments endpoints.** Serve TPF and QPF with hypermedia controls and paging, and brTPF. No LDF support exists.

**Fuseki-exact status codes.** Return `204` for updates without a JSON `Accept` and `201` only on created graphs. Drop-in clients branch on these codes.
