# Curated resource catalog records

These catalog documents register public RDF releases by URL, version, and SHA-256.
Work from `docs/examples/resource-catalog` with `SPARKLES_SERVER` set to the server URL
and a catalog administrator holding write access to a disposable dataset named
`example-dataset`.

Registration adds catalog records, and loading replaces `urn:example:dcat`,
`urn:example:prov`, and `urn:example:skos` in that dataset.

Register the records and check the plan before loading.

```sh
sparkles dataset catalog add --server "$SPARKLES_SERVER" skos.json
sparkles dataset catalog add --server "$SPARKLES_SERVER" prov.json
sparkles dataset catalog add --server "$SPARKLES_SERVER" dcat.json
sparkles dataset catalog add --server "$SPARKLES_SERVER" w3c-vocabularies.json
sparkles dataset catalog recipe --server "$SPARKLES_SERVER" w3c-vocabularies 1 > w3c-recipe.json
sparkles dataset catalog plan --server "$SPARKLES_SERVER" w3c-recipe.json
```

If the plan names those three graphs, load the recipe and verify that each graph
has triples.

```sh
sparkles dataset catalog load --server "$SPARKLES_SERVER" --dataset example-dataset w3c-recipe.json
sparkles query --server "$SPARKLES_SERVER" --dataset example-dataset \
  'SELECT ?g (COUNT(*) AS ?n) WHERE {
    VALUES ?g { <urn:example:dcat> <urn:example:prov> <urn:example:skos> }
    GRAPH ?g { ?s ?p ?o }
  } GROUP BY ?g'
```

To install a vocabulary's named graph and namespaces directly, register its record and run:

```sh
sparkles dataset catalog bundle --dataset example-dataset skos 2009
```

The files [qudt.json](qudt.json) and [schema.json](schema.json) register QUDT and Schema.org releases.

The pinned distributions come from the vocabulary publishers. Some publishers update
their namespace documents at the same URL. If one changes, verify the new bytes
and register them under a new version before loading the updated distribution.

The DCAT document declares CC BY 4.0, QUDT uses CC BY 4.0, and Schema.org uses CC BY-SA 3.0.
The SKOS and PROV records leave the license unspecified.

Review the upstream specifications and terms for [DCAT 3](https://www.w3.org/ns/dcat3),
[SKOS vocabularies](https://www.w3.org/2004/02/skos/vocabs),
[PROV-O](https://www.w3.org/TR/prov-o/),
[QUDT license](https://github.com/qudt/qudt-public-repo/blob/main/LICENSE.md), and
[Schema.org terms](https://schema.org/docs/terms.html).
