---
description: Native OWL 2 EL, Horn-SHIQ, and DL classification, kept taxonomies, Manchester DL Query, locality modules, and ROBOT pipelines.
---

# OWL 2 classification

Sparkles includes a native Rust OWL 2 engine that validates, edits, classifies, and queries ontologies without a JVM or external reasoner. It supports Functional-Style Syntax, Manchester expressions, RDF/XML, Turtle, and OBO workflows over local files or live datasets.

To inspect asserted and inferred hierarchies in the browser, start a server and open `/ui/datasets?demo=bio-demo`, then open the ontology workbench on `Myocarditis`.

## Tiered classification

Sparkles selects the lowest consequence-based tier required by the ontology's axioms, computing named-class hierarchies, equivalences, unsatisfiable classes, and consistency.

| Tier | OWL 2 constructs | Budget fallback |
|---|---|---|
| Tier E (OWL 2 EL) | Intersections, existentials, property chains, transitivity, reflexivity, self restrictions, EL datatypes, keys, individuals. | Always active; selectable alone with EL-only mode. |
| Tier H (Horn-SHIQ) | Inverses, universals, positive cardinality-1 maxima, simple-role minima, property characteristics, OWL 2 DL datatypes. | Bounded memory; falls back to EL (`horn_over_budget`). |
| Tier D (Disjunctive DL) | Unions, complements, left-hand universals, data restrictions, bounded counting, rooted individuals. | Bounded work and width; falls back to Horn (`dl_over_budget`). |

On quiet `forge` (Intel Core i5-13500), Sparkles classifies ChEBI lite (238,150 classes) in 393 ms at 8 threads versus 2,591 ms for ELK 0.6.0, and finishes 580 common strict ORE 2015 DL ontologies at 4 threads in 184.26 s versus 904.27 s for Konclude 0.7.0-1138 ([OWL 2 EL](../benchmarks/owl-el.md), [OWL 2 DL](../benchmarks/owl-dl.md)).

Classify a local ontology file directly from the command line:

```sh
sparkles graph reason classify ontology.ofn --profile el --format json
sparkles graph reason classify dl.ofn --timeout 10 --partial --format json
```

Responses report whole-input completeness (`complete`) separately from accepted-axiom completeness (`completeForTaken`) and list any excluded axioms or unmapped triples. Strict mode refuses incomplete runs before returning or publishing; partial mode returns proven subsumptions alongside a bounded incomplete set (CLI exit 2).

## Kept taxonomies and server API

On a running server, Sparkles caches unrestricted classifications per dataset and persists checksummed `SPKCLSF` v2 taxonomies on disk so restarts reload without reclassifying. Large ontologies can run as durable background jobs with automatic post-commit refresh.

```http
POST /api/v1/datasets/{ds}/ontology/classify
GET  /api/v1/datasets/{ds}/ontology/classification
POST /api/v1/datasets/{ds}/ontology/check
GET  /api/v1/datasets/{ds}/ontology/diff
```

Classify a dataset strictly and query the kept inferred parents of a class:

```sh
curl -X POST http://localhost:3030/api/v1/datasets/bio/ontology/classify \
  -H 'Content-Type: application/json' \
  -d '{"strict":true}'

curl -G http://localhost:3030/api/v1/datasets/bio/ontology/classification \
  --data-urlencode 'assertions=true' \
  --data-urlencode 'part=parents' \
  --data-urlencode 'about=http://ex.org/Professor'
```

Kept reads return hierarchies, equivalents, unsatisfiable classes, warnings, and paged property or individual views at an exact commit. The [Ontology and schema workbench](ui-ontology-workbench.md) displays asserted, inferred, and diff trees side by side and highlights minimal unsatisfiability justifications.

![Ontology workbench showing the asserted tree beside the kept inferred hierarchy with Professor under Teacher](../images/ontology-inferred.png)

## DL Query, modules, and templates

Sparkles evaluates Manchester, functional-style, and JSON class expressions for equivalent classes, superclasses, subclasses, and instances.

```http
POST /api/v1/datasets/{ds}/ontology/dl-query
POST /api/v1/datasets/{ds}/ontology/module
POST /api/v1/datasets/{ds}/ontology/imports/catalog
POST /api/v1/datasets/{ds}/ontology/patterns/preview
POST /api/v1/datasets/{ds}/ontology/patterns/apply
```

Run a DL query against a running server or a local store:

```sh
curl -X POST http://localhost:3030/api/v1/datasets/bio/ontology/dl-query \
  -H 'Content-Type: application/json' \
  -d '{"expression":"partOf some Cell"}'

sparkles graph reason dl-query "partOf some Cell" --store ./db
```

![DL Query tab answering a Manchester class expression beside the Professor frame](../images/ontology-dl-query.png)

### Locality modules and imports

Extract bottom, top, or star locality modules to isolate the minimal subset of axioms preserving every OWL 2 DL entailment over a seed signature. Both `graph ontology module` and the HTTP route support an evaluation mode that compares entailment recall against neighborhood slices. Live ontology reads resolve `owl:imports` under the server's outbound URL policy and accept uploaded XML catalog files.

### Axiom templates

Preview and atomically apply ROBOT-template or DOSDP/Cellfie parameterized axiom tables against a dataset through the patterns endpoints above. Failed rows abort the batch with HTTP 422 by default, or skip invalid rows when configured with `onError: "skip"`.

## ROBOT pipelines and openCAESAR

The top-level `sparkles robot` command implements seven ROBOT 1.9.11 subcommands: reason, reduce, relax, materialize, convert, extract, and validate-profile. Operations chain in memory inside one process without intermediate files. Selecting ELK runs EL rules alone, and selecting HermiT or JFact enables strict completeness by default.

Two commands intentionally differ from ROBOT 1.9.11. The `validate-profile` command defaults to OWL 2 DL and checks the EL, QL, RL, and DL profiles instead of OWL Full. The `convert` command allows repeated output files and runs either standalone or as an intermediate step in a chain.

Chain a full release pipeline on a local file or against a live server with conditional `If-Match` write-back:

```sh
sparkles robot reason --reasoner ELK --input ontology.owl relax reduce --output release.ofn
sparkles robot extract --input ontology.owl --method BOT --term GO:0005634 --output module.ofn
sparkles graph ontology reason --server http://localhost:3030 --dataset vocab \
  --write-back relax reduce -o release.ofn
```

Sparkles also loads openCAESAR OWL 2 exports with `owl:imports` and serves `.fuseki.ttl` datasets directly.

## Tradeoffs and limits

- **Bounded DL completeness:** disjunctive DL runs stay within fixed memory and width caps and can omit axioms; inspect `complete` even when `completeForTaken` is true.
- **Incremental reclassification scope:** small EL, Horn, and unrooted disjunctive edits reuse unaffected contexts, whereas rooted edits or changes to keys, datatypes, data properties, anonymous individuals, or role ranges trigger full reclassification.
- **Open-world cardinalities:** OWL classification treats missing values under the open-world assumption; compile closed-world write constraints with [SHACL, ShEx, and write guards](validation-and-guards.md).
- **Syntax boundaries:** textual OML syntax and ROBOT `--prevent-invalid-references true` are unsupported; non-EL DL queries evaluate against an in-memory copy of the ontology.

For exact CLI flags and HTTP payloads, see [CLI reference](../reference/cli.md) and [HTTP and protocol API](../reference/http-api.md). For Horn saturation, reduced automata, and module tableau internals, see [Reasoning and validation engine](../reference/architecture/reasoning-engine.md) and [Limits and tradeoffs](../reference/limits.md).
