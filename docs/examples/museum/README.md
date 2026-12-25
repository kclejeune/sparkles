# Museum catalog tutorial

Real knowledge graphs rarely break on their first bulk load. They break on day-two
maintenance: merging two identifiers suddenly pulls an erroneous record into search
results, a quick manual fix threatens data invariants, and months later an auditor asks why
an earlier answer changed and which document supported it.

This tutorial exists to prove that one local Sparkles store handles that entire change
lifecycle without a server, external workflow engine, or language model. Using a small
museum catalog, it stages an identity merge linking `Mira Vale` and `M. Vale` on a branch
to surface a misattributed engraving (*Salt Marsh*, 1952) before live readers see it,
enforces single-engraver cardinality with a write-time SHACL guard, replaces the erroneous
credit with cited provenance, and uses named snapshots to compare and explain the original
and corrected query answers.

## Branches, write guards and provenance

Each step exercises a core Sparkles mechanism on a single local store without a server, model, or API key.

| Production problem | Sparkles mechanism |
|---|---|
| Staging risky identity or schema edits without affecting readers | Zero-copy branches (`sparkles branch create`, `--branch`) |
| Enforcing domain invariants before bad writes commit | Write-time SHACL guards (`sparkles settings validation set --mode reject`) |
| Replacing outdated claims while retaining source provenance | Cited memory assertions with `replace` supersession (`sparkles memory assert`) |
| Auditing changed query answers against historical states | Named snapshots and time-travel reads (`sparkles snapshot create`, `--at`, `sparkles memory recall`) |

In the scenario, a museum learns that artist Mira Vale (1908-1948) signed her plates "M. Vale". Linking the two identifiers brings *Salt Marsh*, a plate engraved in 1952 after her death, into her catalog. Start by [loading the collection](#load-the-collection), then run the three tasks in order in the same shell.

1. [Review the identity link](#review-the-identity-link). Stage the link on a branch, inspect which credits change, enforce a SHACL cardinality guard, and correct the register.
2. [Test the catalog query](#test-the-catalog-query). Compare application query results across the `original` and `corrected` snapshots.
3. [Cite a retained attribution](#cite-a-retained-attribution). Trace both the superseded and current credits back to their source documents and commits.

## Load the collection

Sparkles is experimental. Keep the input files so the store can be rebuilt.
This exercise uses the [Sparkles CLI](../../GETTING-STARTED.md#build-from-source)
on `PATH`, a POSIX shell, `mktemp`, and `jq`. Start at the repository root and
run the steps in order in the same shell. Each run uses a fresh temporary
directory.

```sh
cd docs/examples/museum
scratch=$(mktemp -d)
db="$scratch/museum"
echo "$db"
sparkles load --create --loc "$db" collection.ttl
sparkles memory assert --loc "$db" --file register.json --json
sparkles snapshot create --loc "$db" original
sparkles query --loc "$db" --query vale.rq --results csv
```

The search returns one work.

```csv
title,year,credit
West Pier,1934,Mira Vale
```

[The Turtle file](collection.ttl) puts names, dates, and two archive excerpts
in the default graph. The prefix `m:` stands for `https://museum.example/`.
[The register](register.json) supplies three engraving credits and their quotes.
`memory assert` writes them to the named graph `m:plates` and records the source
`m:register-1`. The `original` snapshot pins that commit for later comparison.

## Review the identity link

The artist file says "Mira Vale (1908-1948) signed her plates M. Vale."
The curator proposes [one triple](identity.ru), `m:mv owl:sameAs m:vale`.
It says the two identifiers denote the same person. An attribution such as
`m:p3 m:engraver m:mv` makes a separate claim about who engraved one plate.

After [loading the collection](#load-the-collection), try the identity link
on a branch before changing the catalog on `main`.

```sh
sparkles branch create --loc "$db" review
sparkles update --loc "$db" --branch review --update identity.ru
sparkles query --loc "$db" --branch review --query vale.rq --results csv
```

The review branch returns three works, adding both credits under "M. Vale".

```csv
title,year,credit
West Pier,1934,Mira Vale
Breakwater,1941,M. Vale
Salt Marsh,1952,M. Vale
```

[The application query](vale.rq) reads the credited artist from `m:plates`.
The path `(owl:sameAs|^owl:sameAs)*` follows zero or more identity links in
either direction in the default graph. Zero steps match Mira herself. One
step brings both credits under her initials into the result. The query
follows these links explicitly and needs no OWL inference step.

*Breakwater* fits Vale's lifetime. For *Salt Marsh*, the workshop ledger
reads "1952. Theo Reed engraved P3 after a sketch by Mira Vale." The curator
accepts the identity evidence and requests a correction to P3 before
publishing the link.

> **Engravings by Mira Vale**
>
> - **Original catalog · 1 work**
>   West Pier
> - **Review branch · 3 works**
>   West Pier, Breakwater, *Salt Marsh (1952)*
> - **Proposed correction · 2 works**
>   West Pier, Breakwater

### Correct the register

This register allows at most one engraving credit per plate. Install its
[SHACL shape](shapes.ttl) on `main` for the plates graph. The second command
deliberately tries to add Reed alongside the old credit. Expect it to fail
with exit status 3 and a `MaxCountConstraintComponent` finding for `m:p3`.

```sh
sparkles settings validation set --loc "$db" --mode reject \
  --shapes shapes.ttl --data-graph https://museum.example/plates
sparkles update --loc "$db" 'PREFIX m: <https://museum.example/>
  INSERT DATA { GRAPH m:plates { m:p3 m:engraver m:reed } }'
```

The [guard](../../reasoning/validation.md#write-time-validation) rejects
the write without a commit. It checks the number of credits. The curator
still has to decide which credit the evidence supports.

[The corrected entry](correction.json) cites the revised register
`m:register-2`. Its `"mode": "replace"` supersedes the old engraving credit
for P3 in the same graph. Check that the receipt reports `committed: true`
and lists `m:p3 m:engraver m:mv` under `superseded` before continuing.

```sh
sparkles memory assert --loc "$db" --file correction.json --json
```

Apply the reviewed identity link to the corrected catalog and pin the result.
The review branch stays available for comparison.

```sh
sparkles update --loc "$db" --update identity.ru
sparkles snapshot create --loc "$db" corrected
```

## Test the catalog query

After [loading the collection](#load-the-collection) and
[correcting the register](#correct-the-register), run the same search
against the original snapshot and the current catalog.

```sh
sparkles query --loc "$db" --query vale.rq --results csv --at snapshot:original
sparkles query --loc "$db" --query vale.rq --results csv
```

The original still returns *West Pier* alone. The current result adds
*Breakwater* under its recorded credit. *Salt Marsh* is absent.

```csv
title,year,credit
West Pier,1934,Mira Vale
Breakwater,1941,M. Vale
```

To check who received the credit instead, run this query against the
`original` and `corrected` snapshots. Both return one row. The value changes
from `m:mv` to `m:reed`, so checking the count alone would miss the edit.

```sparql
PREFIX m: <https://museum.example/>
SELECT ?artist WHERE {
  GRAPH m:plates { m:p3 m:engraver ?artist }
}
```

An application test can check the two lists of titles in year order. This prints `true`
and exits successfully only when both match.

```sh
for version in original corrected; do
  sparkles query --loc "$db" --query vale.rq --results json --at "snapshot:$version"
done | jq -es 'map([.results.bindings[].title.value]) ==
  [["West Pier"], ["West Pier", "Breakwater"]]'
```

A local command opens the store directly. If a server holds the directory
and the command reports a lock, stop that server or use its
[HTTP query endpoint](../../API.md#per-dataset-sparql-protocol-fuseki-compatible).

### Run the catalog query over HTTP and reconnect

Serve the same store over HTTP after finishing the local `--loc` commands so no other process holds `sparkles.lock`:

```sh
sparkles serve --data "$scratch/data" --loc museum="$db" --port 3030
```

In a second terminal from the same `docs/examples/museum` directory, wait for dataset readiness and run `vale.rq` against the HTTP endpoint to confirm the same corrected two-row result:

```sh
curl --retry 5 -fsS 'http://127.0.0.1:3030/$/ready/museum'
curl -fsS http://127.0.0.1:3030/museum/sparql \
  -H 'Accept: text/csv' \
  --data-urlencode query@vale.rq
```

Stop the server with Ctrl+C and start it again with the same `sparkles serve` command to verify persistence across a restart, then reconnect and read the pinned `original` snapshot over HTTP:

```sh
curl --retry 5 -fsS 'http://127.0.0.1:3030/$/ready/museum'
curl -fsS 'http://127.0.0.1:3030/museum/sparql?at=snapshot:original' \
  -H 'Accept: text/csv' \
  --data-urlencode query@vale.rq
```

The pinned HTTP read returns only *West Pier*, matching the local `--at snapshot:original` result. Stop the server before running the local `sparkles memory recall` commands in the next section.

## Cite a retained attribution

A research assistant needs to explain an earlier answer about *Salt Marsh*.
After [loading the collection](#load-the-collection) and
[correcting the register](#correct-the-register), look up the dataset ID
and recall P3 from the plates graph. Zero hops keeps the focus on that plate.

```sh
sparkles log --loc "$db" --format json --limit 1 | jq -r .datasetId
for version in original corrected; do
  sparkles memory recall --loc "$db" --at "snapshot:$version" \
    --graph https://museum.example/plates --seed https://museum.example/p3 \
    --hops 0 --include-superseded --json
done
```

In each response, find the `m:engraver` fact in `entities[].facts`. Match its
`citation` to an `id` in that response's `citations`. Both citations name the
graph `m:plates`. The source and quoted text change.

| Snapshot | Engraver | Source | Quote |
|---|---|---|---|
| `original` | `m:mv` | `m:register-1` | P3. Salt Marsh. Engraved by M. Vale. |
| `corrected` | `m:reed` | `m:register-2` | P3. Salt Marsh. Engraved by Theo Reed after a sketch by Mira Vale. |

Compare `superseded[].reifier` in the corrected response with
`citations[].reifier` in the original. The matching values identify the
credit that was replaced. Both responses use citation ID `1` because IDs
are local to a response. Check that both report `truncated: false`.
A truncated recall may omit evidence.

The assistant can now explain that the first register credited Vale, while
the revision credits Reed for engraving and Vale for the sketch. Cite the
dataset ID, branch `main`, returned `commit`, graph, source, and quote together.
The commit identifies the state the assistant read. In a fresh run the
original answer comes from commit 2. Commit 3 records the correction and
commit 4 adds the identity link. The corrected answer cites commit 4 even
though the engraving dates to 1952. Sparkles stores the quotes as supplied
in the two input files.

Keep the [named snapshots](../../storage/versioning.md#time-travel-and-snapshots)
while the answers need to be reproducible. A commit number alone cannot
keep history readable across compaction. The snapshots live inside the
store, so they disappear when the temporary directory is removed. For the
provenance attached to each assertion, see [memory writes](../../API.md#memory-writes).

## Companion museum tutorials

Continue with the same museum collection to explore reasoning, validation baselines, and evidence governance in depth:

- [Museum ontology and validation tutorial](ontology-and-validation.md) traces attributions to their owning graphs, previews an `owl:sameAs` link on a branch, catches an unintended inference, explains reasoning coverage and fallback, and compares `warn`, `--grandfather`, and `reject` validation baselines while verifying `main` stays untouched.
- [Museum memory and evidence tutorial](memory-and-evidence.md) reviews, recalls, corrects, and withdraws a museum claim without a model while checking citations, recorded revisions, valid time, last-support removal, grants, privacy, costs, and evaluation.

## Next guides

Continue with the separate guides for search, spatial and graph queries, tooling, and server administration:

| Topic | What it covers | Guide |
|---|---|---|
| Search, spatial, and graph queries | Full-text BM25, HNSW vectors, hybrid search, path search, graph algorithms, and GeoSPARQL 1.1. | [Search and graph analysis](../../search/README.md) |
| Tools and editor integration | RDF 1.2 formats, CLI file tools, SPARQL formatter, linter, and language server. | [Formats and tooling](../../querying/formats-and-tooling.md), [Editors](../../editors.md) |
| Storage, locking, and history expiry | Exclusive `sparkles.lock` ownership, WAL crash recovery, optional encryption, snapshot pins, and history retention expiry. | [Storage and history](../../storage/README.md), [Versioning and history](../../storage/versioning.md) |
| Server security and replication grants | Authentication, dataset and graph grants, triple protections, and replication endpoint permissions. | [Server and security](../../server/README.md) |
| Administration, spill, and recovery | Readiness checks, query memory and disk spill limits, isolated backup restore drills, and replication. | [Deployment and operations](../../operations/README.md) |
