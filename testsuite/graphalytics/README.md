# Graphalytics reference adapter

`scripts/graphalytics-reference.py` prepares RDF and SPARQL queries for small
Graphalytics examples and compares saved Sparkles SELECT JSON with their reference
outputs. It supports BFS, WCC, PageRank, CDLP, LCC and weighted SSSP. It never downloads data, starts an engine
or measures performance. Its unit tests validate the adapter alone. A separate script,
`scripts/graphalytics-native.sh`, runs a Sparkles binary on the prepared cases, and the
section on native validation below records its results.

This is part of [F14](../../docs/specs/F14-graph-algorithms.md#outcome) and
[X06 acceptance A13](../../docs/specs/X06-benchmark-coverage.md). It is not the official
Graphalytics driver, a certified result or an implementation of the benchmark process.

## Native algorithm tests

Run `mbx test -p sparkles-graph --test graphalytics` to verify all 18 pinned
file hashes and compare BFS, WCC, PageRank, CDLP, LCC and weighted SSSP on both
examples. These tests call the Rust kernels directly. They check each vertex,
compare WCC partitions up to renaming and use a relative tolerance of 0.0001
for finite scores and distances. Zero must match exactly.

For a local sorted EVLP graph, set `GRAPHALYTICS_PREFIX` to its absolute
path without a suffix and run
`mbx test -p sparkles-graph --test graphalytics external_graph -- --ignored`.
The directory must contain the example layout with a properties file, a
vertex file, a weighted edge file and six sorted reference files. An undirected
edge appears once, smaller endpoint first. The graph and edge arrays must fit
in memory. This checks correctness and collects no benchmark timings.

## Input provenance

The unchanged files in `upstream/` come from the public
[Graphalytics repository](https://github.com/ldbc/ldbc_graphalytics/tree/7b8bde76cf7aab5e90b25ecd4b38829e2f98b292),
at commit `7b8bde76cf7aab5e90b25ecd4b38829e2f98b292`. The two example graphs have 10
vertices and 17 edges, and 9 vertices and 12 edges. Their configurations select two
PageRank iterations with damping 0.85, and BFS sources 1 and 2. The third edge column
is the edge weight, which only SSSP uses. The configurations also select two CDLP
iterations and the SSSP sources, which equal the BFS sources.

`provenance.json` records each original repository path and SHA256. The upstream
Apache-2.0 license is retained in [upstream/LICENSE](upstream/LICENSE). The vertex,
edge, configuration and reference files are copied without modification. New Python
code and adapter metadata are part of Sparkles. The independent algorithm definitions
and comparison rules come from the
[Graphalytics specification](https://ldbcouncil.org/ldbc_graphalytics_docs/graphalytics_spec.pdf),
sections 2.2–2.4, and the pinned upstream validator rules.

## Preparation and comparison

Run from the repository root. Preparation requires an output directory that does not
exist and never overwrites an input or existing directory.

```sh
python3 scripts/graphalytics-reference.py prepare example-directed /tmp/graphalytics-directed
```

The directory contains `graph.nt`, one query for each algorithm (`bfs.rq`, `wcc.rq`,
`pr.rq`, `cdlp.rq`, `lcc.rq` and `sssp.rq`) and a versioned `preparation.json` with input
parameters and file hashes. Every vertex has a type
triple, and each query selects that class so isolated vertices remain in the projection.
Vertex IRIs retain the exact unsigned 64-bit identifier, padded with zeros to 20 digits so
that IRI order is numeric order. Each edge has an RDF 1.2 reifier that carries its weight
in the lexical form of the input, and only the SSSP query names that weight property.
Queries select the declared direction, the fixed PageRank and CDLP iteration counts and
one algorithm thread. WCC uses its native undirected semantics. The `algo:wcc` and
`algo:labelPropagation` services take no `graphalytics` parameter, because their ordinary
results already follow the benchmark's definitions.

To run one query by hand, the Sparkles CLI accepts this form:

```sh
sparkles query --data /tmp/graphalytics-directed/graph.nt --query /tmp/graphalytics-directed/bfs.rq --results json > /tmp/graphalytics-directed/bfs.json
python3 scripts/graphalytics-reference.py validate example-directed bfs /tmp/graphalytics-directed/bfs.json
```

Use fresh result files and require a successful engine exit before comparison. The
adapter's success receipt hashes the supplied JSON and manifest. It does not verify that
an engine produced the JSON and explicitly reports that limitation.
`scripts/graphalytics-native.sh [binary] [output-directory]` does the whole sequence for
both example graphs and all six algorithms. It prepares each case, runs the binary,
compares every vertex, keeps the stdout, stderr and receipts in the output directory and
exits nonzero on any failure.

Comparison requires one binding per reference vertex and rejects duplicates, missing
or extra vertices, unexpected IRIs, unbound values and incorrect RDF types. BFS compares
integer depths exactly and maps Sparkles' string `inf` to the reference sentinel
9223372036854775807. WCC compares component partitions with a two-way label mapping.
PageRank, LCC and SSSP require nonnegative doubles with relative error at most 0.0001 of
the reference value and no absolute-error allowance. A zero reference must match zero.
An unreachable SSSP vertex must be `INF` where the reference has `Infinity`, and no other
infinite value is accepted. CDLP labels must match exactly. The service names a community
by the position of its label's vertex among the projection's nodes, which the adapter maps
back to the vertex identifier. The smallest identifier wins a tie in CDLP, so the padded
IRIs also keep the engine's tie rule equal to the benchmark's.
Failures exit nonzero without a success receipt.

## Supported input subset

The manifest and generated metadata carry a format kind and version. The manifest
reader refuses unknown versions and fields. Files are pinned by SHA256 and must stay
inside the manifest directory, including through symlinks. Parameters must agree with
the retained Graphalytics properties file. Inputs are ASCII EVLP with sorted unique
vertices and edges, no loops or parallel edges, no vertex properties, and either no
edge property or one finite nonnegative real `weight`. A case without weights has no SSSP
source, reference or query. An undirected edge lists its
lower identifier first. Unsupported shapes and algorithms are refused.

This adapter materializes small reference data with explicit limits of 16 MiB per
input file, 100,000 vertices and 1,000,000 edges. Large S/M benchmark runs, Parquet,
other property schemas, arbitrary result variable names and damping 1 are outside
this subset. Native PageRank currently accepts damping below 1, and the engine stores weights as `f32`.
Preparing an input
does not establish that it fits the native engine's separate resource limits.

## Native validation

`scripts/graphalytics-native.sh` ran a debug build of Sparkles from commit 2f5906169 on
both example graphs. The binary's SHA256 was
c486707184868a9a342fe90be2ef507a0d3919e5014a26eb82b9a12a09d7f4f6. All twelve
runs exited successfully and matched the reference outputs for every vertex. They cover
BFS, WCC, PageRank, CDLP, LCC and weighted SSSP on the directed example of 10 vertices and
the undirected example of 9 vertices. The directed BFS and SSSP references each have four
unreachable vertices, which the engine returned as `inf` and `INF`. The runs measured no
time. They show that Sparkles agrees with the official reference files on two tiny graphs.
They are not the official Graphalytics driver, not a certified result and not a run on its
benchmark datasets.

## Tests

Run the deterministic adapter tests without an engine:

```sh
python3 -m unittest discover -s scripts/bench-tests -p test_graphalytics_reference.py -v
```
