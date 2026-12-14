# OWL 2 QL comparison with Ontop

[Ontop 5.5.0](https://github.com/ontop/ontop/releases/tag/ontop-5.5.0)
queries H2 2.3.232 through a mapping. Sparkles runs demand reasoning with
`--profile owl-ql` on the corresponding assertions and the same ontology.
The [Nix package](../../nix/reasoners/default.nix) pins both downloads and
provides Java 17, the upstream CLI and a driver compiled against its jars.
The driver uses Ontop's RDF4J repository to retain RDF term types in SPARQL
Results JSON. The CLI writes CSV.
The driver enables Ontop's existential reasoning for queries with
unprojected witnesses, including NPD queries 22 through 30.

## Running the comparison

Run from the checkout on a Linux host with user systemd, Nix, Python 3,
curl and a reasoning-enabled Sparkles binary. The default binary is
`target/release/sparkles`. The smoke case checks that the CLI and driver
infer that a student is a person and compares that answer with Sparkles.

```sh
nix build .#ontop-cli --out-link .artifacts/ontop-cli
.artifacts/ontop-cli/bin/ontop --version
scripts/bench-ql-ontop.sh smoke --rl
scripts/bench-ql-ontop.sh npd
scripts/bench-ql-ontop.sh lubm --rl
scripts/bench-ql-ontop.sh owl2bench-1
scripts/bench-ql-ontop.sh owl2bench-5
```

On a benchmark host, stage the built Nix closures and Sparkles binary
before the run. With the Ontop package linked at `.artifacts/ontop-cli`
and Sparkles on PATH, the following runs all NPD queries without building.
For OWL2Bench, also set `JAVA8` to the staged `jdk8_headless/bin/java`.

```sh
ONTOP_HOME="$PWD/.artifacts/ontop-cli" SPARKLES="$(command -v sparkles)" scripts/bench-ql-ontop.sh npd
```

Append `--queries q1 q28` to select individual queries. The optional
`--rl` materializes OWL 2 RL on a separate copy of the store and records
both additional comparisons. RL has different entailments, so an RL
difference alone does not fail the QL check. Any engine error or timeout,
an unexpected smoke answer or a QL disagreement gives a nonzero exit.

## Inputs

The runner verifies checksums on every use of its download cache.
It keeps the cache and fresh run directories under `.artifacts/bench-ql`
unless `QL_WORK` sets another directory.

- The [NPD benchmark](https://github.com/ontop/npd-benchmark/tree/5b1eeb39c36c0dd5c69c835fd93d204d19be30dd)
  supplies the original PostgreSQL dump, native mapping, QL ontology and 31
  fixed queries. The [archive pin](pins.tsv) covers all four. H2 runs in
  PostgreSQL mode without the dump's transaction settings and deferred
  constraints. Two table names in the mapping need quoting to retain case.
  Queries 28 through 30 get the missing `xsd:` declaration. Ontop exports
  the asserted graph without the ontology for Sparkles. This tests answers
  on the original data with H2, outside the OBDA-Mixer timing protocol.
- [UBA 1.7](../bench-lubm/pins.tsv) generates one university with seed and
  index zero. The OWL API removes axioms reported outside OWL 2 QL, checks
  the remaining ontology and logs the exclusions. Both engines run the
  [14 LUBM queries](../bench-lubm/queries.txt) on that fragment.
- [OWL2Bench](../bench-owl2bench/pins.tsv) uses the pinned Java 8 generator
  with profile QL, seed 1 and one or five universities. The
  [query extractor](../bench-owl2bench/queries.py) selects the ten QL
  queries from the [Zenodo record](https://doi.org/10.5281/zenodo.3838735).
  The runner separates the named individuals from the schema.
- For both university suites, the driver streams assertions into
  N-Triples and keyed H2 tables by class or property and object type.
  R2RML column mappings preserve whole IRIs, lexical forms and datatypes.

## Reading a run

The runner prints a fresh directory name and runs setup and queries
sequentially in a named systemd scope with 12 GiB of memory and 2 GiB of
swap. Each engine has 60 seconds per query. Wall times include process
startup, the JVM and mapping initialization for Ontop, store opening for
Sparkles and result serialization. They measure cold commands and cannot
stand in for warm endpoint latency.

The read-only `record.json` identifies the host, revision, binaries,
configuration and SHA-256 digests of inputs, queries and results. The run
keeps setup logs, per-query logs and raw answers. The comparison sorts
projected variable names, compares solution bags with multiplicity by RDF term
identity, and checks `ORDER BY` key sequences while allowing ties when the
query defines orderable sort keys. It normalizes language tag case and implicit
`xsd:string`, preserves unbound positions and rejects blank-node results.
Missing and extra occurrence counts describe the first engine relative to the
second.
`python3 -m unittest discover -s scripts/ql-compare` checks the comparator
without downloading inputs.
