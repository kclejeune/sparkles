# Who engraved Salt Marsh?

A single edit can change the answers an application returns. In this
tutorial, you’ll test an edit on a branch, compare two versions of a
catalog and trace the difference back to the records behind each answer.

A fictional museum has learned that Mira Vale signed her work “M. Vale”.
Searching under both names turns up *Salt Marsh*, a plate engraved four
years after she died. Should it appear in her catalog?

Start by [loading the collection](#load-the-collection). The three steps
use the same store and run in order.

1. [Review the identity link](#review-the-identity-link). Try the link on a branch and check which credits need a second look.
2. [Test the catalog query](#test-the-catalog-query). Compare the list of works before and after the correction.
3. [Cite a retained attribution](#cite-a-retained-attribution). Find the quote and commit that support each answer.

## Load the collection

Sparkles is experimental. Keep the input files so the store can be rebuilt.
This exercise uses the [Sparkles CLI](../../GETTING-STARTED.md#build-from-source)
on `PATH`, a POSIX shell, `mktemp` and `jq`. It runs offline without a server,
model or API key. Start at the repository root and run the steps in order
in the same shell. Each run uses a fresh temporary directory.

```sh
cd docs/examples/museum
scratch=$(mktemp -d)
db="$scratch/museum"
echo "$db"
sparkles load --loc "$db" collection.ttl
sparkles memory assert --loc "$db" --file register.json --json
sparkles snapshot create --loc "$db" original
sparkles query --loc "$db" --query vale.rq --results csv
```

The search returns one work.

```csv
title,year,credit
West Pier,1934,Mira Vale
```

[The Turtle file](collection.ttl) puts names, dates and two archive excerpts
in the default graph. The prefix `m:` stands for `https://museum.example/`.
[The register](register.json) supplies three engraving credits and their quotes.
`memory assert` writes them to the named graph `m:plates` and records the source
`m:register-1`. The `original` snapshot pins that commit for later comparison.

## Review the identity link

The artist file says “Mira Vale (1908–1948) signed her plates M. Vale.”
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

The review branch returns three works, adding both credits under “M. Vale”.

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
reads “1952. Theo Reed engraved P3 after a sketch by Mira Vale.” The curator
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
dataset ID, branch `main`, returned `commit`, graph, source and quote together.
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
