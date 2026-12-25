---
description: Plan a move to Sparkles from Fuseki, another RDF store or a property graph, and see what carries over.
---

# Migration to Sparkles

A migration moves data, queries and server policy, and each carries over to a different
degree. Load a copy into a fresh Sparkles store and compare the application's own queries
before changing a production URL. Keep the source system until the answers match.

## Data transfer

Export each dataset as N-Quads to keep its named graphs, then load the file.

```sh
sparkles load --create --loc ./db export.nq.gz
```

Inference rules, access policy and vendor query extensions stay behind. Check the
[supported SPARQL](../querying/README.md#standards-conformance), choose a
[reasoning mode](../reasoning/README.md#choosing-a-reasoning-mode) and set
[access control](../server/README.md#access-control-and-security).

## Source systems

### Fuseki and Jena

Standard SPARQL and Graph Store requests carry over. TDB2 files must be dumped and
reloaded, and custom Java handlers need a replacement.

- [Migration checklist](../COMPARISON.md#fuseki-migration-checklist)
- [Convert a Fuseki configuration](../USAGE.md#migrating-from-fuseki)
- [Jena clients](../USAGE.md#fuseki-and-jena-clients) and the
  [JVM binding](../reference/bindings.md#jvm-sparkles-jena)

### QLever

Load the RDF files that the QLever index was built from. Check that both engines return
the same answers before comparing times. [Sparkles and QLever](../COMPARISON.md#vs-qlever)
lists the differences.

### Oxigraph

Move the data as N-Quads, then replace the embedded calls with a
[Sparkles binding](../reference/bindings.md). An application that runs its store inside a
browser cannot move. [Sparkles and Oxigraph](../COMPARISON.md#vs-oxigraph) has the details.

### GraphDB, Stardog and Blazegraph

Export RDF and translate the parts that are specific to the product, such as custom rule
sets, query hints and search predicates. Sparkles does not offer virtual graphs over a
relational database, so [map that data to RDF](../USAGE.md#mappings-r2rml-rml-and-yarrrml)
instead.

### Property graphs

Export nodes and edges as tables, then map them to RDF.

- [Load CSV and TSV](../USAGE.md#loading-csv-and-tsv) for a direct conversion.
- [Write a mapping](../USAGE.md#mappings-r2rml-rml-and-yarrrml) to choose the IRIs, classes
  and predicates.
- [Learn RDF graphs](../learn/rdf-graphs.md) to see how a statement can describe another
  statement, which can hold edge properties.

Sparkles does not run openCypher, so queries must be rewritten in SPARQL.

## Next steps

[Validate the new graph](../reasoning/validation.md) against its expected shapes,
[test a restore](../operations/README.md#test-a-restore), and use the
[benchmarks](../BENCHMARKS.md) to choose which queries to measure.
