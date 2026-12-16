---
description: Trace a museum attribution to its graph, preview an artist identity assertion on a branch, catch an unintended inference, and verify reasoning coverage and write-time SHACL validation baselines.
---

# Museum ontology and validation tutorial

This walkthrough extends the [museum catalog tutorial](README.md) with graph tracing, branch-isolated reasoning previews, reasoning coverage and fallback checks, and write-time SHACL validation baselines. Every command runs locally against one Sparkles store without a server, external reasoner, or model.

## Trace an attribution to its graph

Start from a loaded museum store. If the shell from the [museum catalog tutorial](README.md#load-the-collection) is closed, rebuild the temporary store from the repository fixtures in `docs/examples/museum`.

```sh
cd docs/examples/museum
scratch=$(mktemp -d)
db="$scratch/museum"
sparkles load --create --loc "$db" collection.ttl
sparkles memory assert --loc "$db" --file register.json --json
sparkles snapshot create --loc "$db" original
```

Before changing an identity link, locate which graph owns the disputed engraving credit for *Salt Marsh* (`m:p3`). The museum splits biographical metadata in the default graph from register-sourced credits in the named graph `https://museum.example/plates`.

```sh
sparkles query --loc "$db" --results csv '
PREFIX m: <https://museum.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?graph ?title ?year ?credit WHERE {
  {
    ?plate m:engraver ?artist .
    BIND("default" AS ?graph)
  } UNION {
    GRAPH ?graph { ?plate m:engraver ?artist }
  }
  ?plate rdfs:label ?title ; m:plateYear ?year .
  ?artist rdfs:label ?credit .
}
ORDER BY ?year'
```

All three engraving credits resolve to `https://museum.example/plates`, while `m:vale m:died 1948` and `m:p3 m:plateYear 1952` remain in the default graph. Recalling `m:p3` with zero hops confirms the source document and quote attached to the triple in `m:plates`.

```sh
sparkles memory recall --loc "$db" \
  --graph https://museum.example/plates \
  --seed https://museum.example/p3 \
  --hops 0 --json
```

The recall payload points `m:p3 m:engraver m:mv` to graph `https://museum.example/plates` and citation source `https://museum.example/register-1` (`"P3. Salt Marsh. Engraved by M. Vale."`).

## Preview an identity assertion on a branch

Create a dedicated branch so `main` remains unaffected while testing both ontology axioms and the proposed `owl:sameAs` link.

```sh
sparkles branch create --loc "$db" review-ontology
```

Add minimal OWL class and property axioms on `review-ontology` that classify plates engraved by Mira Vale (`m:ValeEngraving`) and mark post-1948 plates (`m:Post1948Plate`) as disjoint from `m:ValeEngraving`, then stage `m:mv owl:sameAs m:vale` on the same branch.

```sh
sparkles update --loc "$db" --branch review-ontology '
PREFIX m: <https://museum.example/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

INSERT DATA {
  m:engraver a owl:ObjectProperty .
  m:ValeEngraving a owl:Class ;
    owl:equivalentClass [
      a owl:Restriction ;
      owl:onProperty m:engraver ;
      owl:hasValue m:vale
    ] .
  m:Post1948Plate a owl:Class ;
    owl:disjointWith m:ValeEngraving .
  m:p3 a m:Post1948Plate .
  m:p1 m:engraver m:vale .
  m:p2 m:engraver m:mv .
  m:p3 m:engraver m:mv .
}'

sparkles update --loc "$db" --branch review-ontology --update identity.ru
```

When running against an HTTP server, send candidate updates through [write previews](../../API.md#write-previews) (`POST /museum/update?branch=review-ontology&dryRun=true&changes=20&entailments=true&profile=owl-rl`) or open the [Ontology workbench](../../visualization/ontology-workbench.md#ontology-editor) on a session branch (`/ui/workbench/ontology?ds=museum`) to inspect asserted and inferred diffs before committing.

![Ontology Diff view marking inferred class edges beside asserted edges](../../images/ontology-diff.png)

## Catch an unintended inference

Local materialization, diagnostics, explanation, and classification commands operate on a database root rather than a `--branch` flag. Clone `review-ontology` into an isolated scratch database first, then run OWL 2 RL reasoning against the clone to inspect what `m:mv owl:sameAs m:vale` entails.

```sh
review_db="$scratch/review-ontology"
sparkles clone --loc "$db" --branch review-ontology --to "$review_db"
sparkles reason run --loc "$review_db" --profile owl-rl
sparkles reason query --loc "$review_db" --reasoning materialized --results csv '
PREFIX m: <https://museum.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?title ?year WHERE {
  ?plate a m:ValeEngraving ;
    rdfs:label ?title ;
    m:plateYear ?year .
}
ORDER BY ?year'
```

The materialized closure brings all three plates into `m:ValeEngraving`, including *Salt Marsh* (`1952`). Because `m:p3` is also declared a `m:Post1948Plate` and `m:Post1948Plate` is disjoint with `m:ValeEngraving`, diagnostics flag the conflict immediately.

```sh
sparkles reason diagnostics --loc "$review_db"
sparkles infer --loc "$review_db" \
  --why '<https://museum.example/p3> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <https://museum.example/ValeEngraving>'
```

The explanation tree traces the unintended inference step by step: `m:mv owl:sameAs m:vale` merges the object of `m:p3 m:engraver m:mv` with `m:vale`, which satisfies the `owl:hasValue` restriction for `m:ValeEngraving`. Compare entailments across the two branches locally with `sparkles reason diff --loc "$db" main..review-ontology --profile owl-rl --format json` (passing `--profile owl-rl` when `main` has no recorded reasoning program), or over HTTP with `GET /$/reason/{ds}/diff` and `POST /$/reason/{ds}/justify` ([explanations and entailment diffs](../../reasoning/README.md#explanations-entailment-diffs-and-justifications)).

To test OWL 2 class classification directly against the cloned branch state without materializing rules, run the native classifier:

```sh
sparkles ontology classify --loc "$review_db" --strict --format json
```

The classifier evaluates the clone's OWL axioms and assertions together (pass `--no-assertions` to classify terminology alone) and reports consistency, unsatisfiable classes, and completeness metadata.

## Reasoning choices, coverage, and fallback

Different checks in the museum workflow need different reasoning modes. Choosing the narrowest profile that covers the ontology's constructs keeps latency and memory predictable.

| Mode or tier | What it covers | When it falls back or refuses |
|---|---|---|
| **RDFS on read (`--rdfs`, `/$/rdfs/{ds}`)** | `rdfs:subClassOf`, `rdfs:subPropertyOf`, `rdfs:domain`, `rdfs:range` with zero write cost. | Ignores `owl:sameAs`, restrictions, and disjointness; never blocks writes. |
| **OWL 2 QL rewriting (`--profile owl-ql`)** | Rewrites SPARQL basic graph patterns into unions over asserted graphs without storing derived triples. | Falls back to QL demand evaluation past `budget.maxUnion`; ignores constructs outside OWL 2 QL. |
| **Rule materialization (`rdfs`, `owl-rl`, `shacl-af`, Jena/Datalog)** | Stores derived triples in `urn:x-sparkles:inferred`, handles `owl:sameAs` equality, and updates incrementally on monotonic commits. | Non-monotonic rules, blank-node minting, list edits, or large deletions trigger a full refresh; stops at the derived-triple or memory cap (50M triples default). |
| **Query-time demand (`--reasoning demand`)** | Derives only facts needed by a query's patterns while enforcing caller graph and triple grants. | Charges the query memory pool and caches derived tables within `--derived-table-cache-mb`; cancels on query deadline or memory cap. |
| **Native OWL 2 classification (`sparkles ontology classify`)** | Tiered consequence-based classification across **OWL 2 EL**, **Horn-SHIQ**, and **Disjunctive Tier D** (unions, complements, counting, nominals, keys, datatypes). | Activates higher tiers only when axioms require them. Under budget pressure, Horn retries with `horn_deferred` before EL fallback (`horn_over_budget`), and Tier D falls back to Horn (`dl_over_budget`) while certifying class bounds. |

Every classification response distinguishes whole-input completeness (`complete`) from completeness over accepted axioms (`completeForTaken`), and lists excluded axioms and unmapped triples ([completeness and partial results](../../reasoning/owl-classification.md#completeness-partial-results-and-benchmarks)).

- Passing `--strict` or `strict: true` refuses incomplete taxonomies before writing a target graph (HTTP 422 `classification-incomplete`), which fits automated release gates where silent omissions are unacceptable.
- Passing `--partial` or `partial: true` returns all proven subsumptions, a bounded list of `incomplete` classes, and consistency (`consistent`, `inconsistent`, or `unknown`) with CLI exit status `2` after saturation starts on timeout, cancellation, or budget exhaustion, without caching or writing the partial taxonomy.
- Strict RDF mapping preserves unmapped triples and rejects malformed shared list cells, while lenient mapping infers undeclared entity types and records structured diagnostics.

## Validation baselines and warn or reject outcomes

Reasoning catches logical contradictions across an ontology, while SHACL and ShEx write guards enforce structural data contracts before commits publish ([write-time validation](../../reasoning/validation.md#write-time-validation)).

Because persistent branches inherit validation settings at creation time, clone the store into an independent scratch database (`val_db`) for the guard exercise. That keeps `main` in `"$db"` untouched while ensuring every guard mode applies directly to the test writes.

```sh
val_db="$scratch/museum-validation"
sparkles clone --loc "$db" --to "$val_db"
```

### Warn mode during migration

In `warn` mode, commits that violate the shape still publish, while Sparkles logs warnings and increments `sparkles_validation_*` metrics so curators can audit incoming writes before tightening enforcement.

```sh
sparkles settings validation set --loc "$val_db" --mode warn \
  --shapes shapes.ttl --data-graph https://museum.example/plates
sparkles update --loc "$val_db" '
PREFIX m: <https://museum.example/>
INSERT DATA { GRAPH m:plates { m:p3 m:engraver m:reed } }'
```

The write commits on `val_db` and reports a validation warning count (while `sparkles validate --loc "$val_db" --shapes shapes.ttl --data-graph https://museum.example/plates` inspects the `MaxCountConstraintComponent` violation on `m:p3` because `m:p3` now carries both `m:mv` and `m:reed`).

### Grandfathered baselines for existing debt

Enabling `--grandfather` compares each candidate write's before-and-after validation findings so pre-existing debt does not block unrelated edits, while any write that introduces a new violation fails in `reject` mode or warns in `warn` mode.

```sh
sparkles settings validation set --loc "$val_db" --mode reject --grandfather \
  --shapes shapes.ttl --data-graph https://museum.example/plates

# Unrelated edit to a plate label commits cleanly even though m:p3 already violates maxCount.
sparkles update --loc "$val_db" '
PREFIX m: <https://museum.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
INSERT DATA { m:p1 rdfs:comment "Checked against plate register." }'

# Adding a second engraver to m:p2 introduces a new violation and is rejected (exit status 3).
sparkles update --loc "$val_db" '
PREFIX m: <https://museum.example/>
INSERT DATA { GRAPH m:plates { m:p2 m:engraver m:reed } }'
```

### Strict reject mode and fail-closed checks

Before removing `--grandfather`, repair existing violations in `m:plates` so the dataset conforms cleanly. Without `--grandfather`, strict `reject` mode evaluates every matching focus node and rejects any non-conforming write with CLI exit status `3` (or HTTP `422` over HTTP) without modifying the store.

```sh
# Repair the pre-existing duplicate engraver on m:p3 first.
sparkles update --loc "$val_db" '
PREFIX m: <https://museum.example/>
DELETE DATA { GRAPH m:plates { m:p3 m:engraver m:reed } }'

sparkles settings validation set --loc "$val_db" --mode reject \
  --shapes shapes.ttl --data-graph https://museum.example/plates
sparkles settings validation status --loc "$val_db" --format json
```

Write guards fail closed if a configured shapes file or ShEx digest cannot be verified, localize incremental checks to affected focus nodes on ordinary updates, and fall back to full validation when shapes change. For protected branches, [gate suites](../../reasoning/validation.md#gate-suite-validation) combine pinned SHACL shapes, ShEx schemas, and SPARQL assertions under finite budgets before a merge commits. In the web UI, Explore displays violation badges and previews guarded fixes before applying them.

![Explore showing SHACL violation badges, severity legend, and guarded fix preview](../../images/validation-overlay.png)

## Verify the source branch stays untouched

Confirm that every experiment on `review-ontology` and the scratch clones left `main` and its configuration intact in `"$db"`.

```sh
sparkles branch list --loc "$db"
sparkles query --loc "$db" --query vale.rq --results csv
sparkles query --loc "$db" --at snapshot:original --query vale.rq --results csv
```

Both queries on `main` return only `West Pier,1934,Mira Vale`. None of the staged ontology axioms, the `owl:sameAs` link, or the scratch validation settings reached `main`. Delete the temporary branch and scratch clones once review ends, or return to the [museum catalog tutorial](README.md#correct-the-register) to supersede `m:p3`'s credit cleanly before merging.

```sh
sparkles branch delete --loc "$db" review-ontology
rm -rf "$review_db" "$val_db"
```

## Related tutorials and guides

- Follow the [museum catalog tutorial](README.md) for the end-to-end branch, guard, correction, and snapshot walkthrough.
- Follow the [museum memory and evidence tutorial](memory-and-evidence.md) for claim review, recall, supersession, withdrawal, valid time, and last-support checks without a model.
- Read [Reasoning and validation](../../reasoning/README.md), [OWL 2 classification](../../reasoning/owl-classification.md), and [SHACL and ShEx](../../reasoning/validation.md) for full configuration and API details.
