---
description: Reproduce catalog recovery, the two application replays and process startup checks with staged Sparkles artifacts.
---

# Recovery and startup checks

## Functional replay

Run from the repository root on Linux with Python 3.10 or later, Bash, curl,
Node 24 and a default-feature server.
The drivers work with an unpacked [server candidate](../../DEVELOPMENT.md#server-artifact-candidates)
or a local executable staged under the build lease. Each driver uses temporary
directories, random credentials and ephemeral loopback ports. Only the test
servers allow private outbound addresses. No provider account is needed.

The driver stops at the first failure and writes each result to a fresh
directory. For an installed release, run the same driver with the installed
executable and a new output path. The two Rust commands exercise the source
fixtures separately.

```sh
set -eu
export PATH="$PWD/scripts:$PATH"
mbx sparkles-task -- bash -ec '
  mbx build --locked -p sparkles-server --bin sparkles
  install -D target/debug/sparkles .artifacts/f8/bin/sparkles
'
bin=.artifacts/f8/bin/sparkles
scripts/test-f8/run.sh "$bin" .artifacts/f8/functional
mbx test --locked -p sparkles-mcp --lib demo21
mbx test --locked -p sparkles-server --test integration demo21
```

### Catalog recovery

Each dataset has a pinned claim and source revision, a review branch and new
commits on main after compaction. The driver archives the two frozen review heads
separately. The default run captures both branches before enabling jobs.
The second run uses `--capture-after-jobs` and captures both branches after
enabling jobs on north. Each run saves a one-commit RDF Patch per branch at the
pinned fork. The stopped whole-server capture includes history and records one
omitted branch per member. The original catalog goes offline before restore.

The driver checks that standalone manifests omit main's jobs and control
checkpoint. It runs `backup verify` at restore level and compares each restored
branch against the source across the default and named graphs. This checks the
inherited triples, evidence records and branch edit.

The driver recreates the named branches in the restored catalog from their original
forks and applies the patches. These branches have new identities. This procedure
covers the fixture's named RDF terms and single edit per branch. It does not
recreate arbitrary branch trees, metadata or blank-node allocation histories.

The operator supplies the current access file and encryption key separately.
A token minted before a downgrade must read but cannot write. A former writer
loses both operations. A second writer commits data that survives restart.
The driver checks full-text, spatial and HNSW results, resolves record digests
and reads the evidence pin. A local webhook returns a retryable error before
backup. The driver checks the pending retry before stopping the source.
After checking quarantine it restores the notification configuration and
restarts the server. Both runs and the delivery must stay paused past the retry
deadline. Explicit release must produce exactly one successful retry with the
original ID and payload digest while both runs stay paused.

All elapsed times start immediately before offline catalog restore. They include
standalone verification before startup. Each read and write ends at the first
successful authorized response for that dataset. Recovery time ends after
the online checks, before the second restart and retry observation. Replay
depth is the recovered main head minus the current generation base, measured
before new writes.
Branch patches are counted separately. Recovery point loss compares source and
restored heads at the stopped cut. Zero missing commits implies zero lost time
for this quiescent fixture. It says nothing about a live backup schedule.

### Application replays

Demo 2.1 runs the [fixture verifier and walkthroughs](../../../testsuite/memory/agent-memory/README.md)
against the staged CLI and an authenticated server. The shell, Python and
TypeScript clients each create their own dataset. The shell must discover
all three MCP data-change templates. The Rust tests also exercise
the [shared request fixture](../../../testsuite/memory/demo21-core.json), the
release replay and the CLI, HTTP and MCP assertions.

Demo 2.4 generates six synthetic
FHIR Condition records shaped like a Synthea export, fictional counties and a
small versioned vocabulary using an IDO identifier. It exercises the application
adapter without downloading a patient corpus or the full IDO distribution.

The replay distinguishes licence refusal from a missing bearer credential.
A truncated transfer forces a byte-range retry. The driver checks dataset,
graph, source, version, URL, byte count and digest before and after restart.
It tests both licensed and public vocabulary lookups through search and OLS4. A separate reviewer approves a protected
branch after a versioned import lock proposal. The replay checks both versions
of the root and transitive IDO pins on the review branch and merged main.
It checks EL classification against the fixture.
The [incremental ELK comparison](../el-classification/RESULTS.md#incremental-classification-against-elk)
uses a separate corpus.

A stored GeoSPARQL query counts distinct cases by county for one reporting day.
The replay reads the original definition at its historical commit and checks
both endpoints of its half-open validity interval. Only cells with at least
three cases reach the public dataset. Public answers use a deterministic
template over those rows. The public principal cannot query or explain the
underlying cases. A maintained view and an automatic analysis must agree after
a late correction, a rule revision and withdrawals. The analyst loses access
to the analysis on demotion. A withdrawal invalidates the result while the
analyst lacks permission. After reauthorization the scheduler must publish the
new count with the last authorized run as its predecessor, without a manual
submission. A permission change alone does not invalidate a current result.
The [remaining Demo 2.4 checks](../../ROADMAP-DETAILS.md#demo-24-public-health-outbreak-surveillance-wave-f-f8)
need a larger fixture and independent policy and classification checks.

## Quiet Intel measurements

Build release artifacts on a build host. Stage the extracted server as
`bin/sparkles`, its archive as `sparkles.tar.gz`, one Python wheel in `wheels/`
and the [entity search inputs](../entity-search/README.md) as `go.owl` and
`chebi_lite.owl` under `.artifacts/f8`. Use GO 2026-07-26 and ChEBI lite 256.
Build the generated taxonomy probe at the same revision and record the compiler,
revision, build options and SHA-256 manifest with the staged files.

```sh
PATH="$PWD/scripts:$PATH" mbx sparkles-task -- bash -ec '
  mbx build --release --locked -p sparkles-owl --example cold_mapping
  install -D target/release/examples/cold_mapping .artifacts/f8/bin/cold_mapping
'
```

On the idle measurement host, verify the staged manifest and install the wheel
offline into a fresh environment. Run once per artifact set with a fresh output
directory. The measured commands consume only installed files.

```sh
set -eu
a="$PWD/.artifacts/f8"
(cd "$a" && sha256sum -c SHA256SUMS)
uv venv "$a/venv" --python python3
uv pip install --no-index --python "$a/venv/bin/python" "$a"/wheels/*.whl
systemd-run --user --scope --unit=f8-startup -p MemoryMax=12G -p MemorySwapMax=2G -p OOMPolicy=continue \
  flock "$HOME/lanes/.bench.lock" flock "$HOME/lanes/.heavy.lock" bash -ec '
    a="$PWD/.artifacts/f8"
    out="$a/results"
    mkdir "$out"
    probe=scripts/test-f8/startup.py
    bin="$a/bin/sparkles"
    "$bin" version --format json > "$out/version.json"
    lscpu > "$out/cpu.txt"
    "$a/venv/bin/python" "$probe" embedded --package "$a"/wheels/*.whl --rounds 5 > "$out/embedded.jsonl"
    python3 "$probe" server --binary "$bin" --package "$a/sparkles.tar.gz" --rounds 5 > "$out/server.jsonl"
    python3 "$probe" ontology --binary "$bin" --ontology "$a/go.owl" --search metabolic --rounds 5 > "$out/go.jsonl"
    python3 "$probe" ontology --binary "$bin" --ontology "$a/chebi_lite.owl" --search glucose --rounds 5 > "$out/chebi.jsonl"
    for i in 1 2 3 4 5; do "$a/bin/cold_mapping" 1000000 > "$out/taxonomy-$i.txt"; done
  '
```

Cell 12 times process creation through the first checked query on a seeded
persistent dataset. The write interval ends at acknowledgement. Reopening must
find the new triple. Each row records package size, process RSS and peak RSS.
These are process starts with the OS file cache intact. Embedded Python and
HTTP have separate samples. Comparator engines require their own measurements.

Item 657 measures first and repeat searches on main and review after each
restart. Each sample records the commit and index state. The repeat search
must report `current` at the same head. The driver records server memory after
both searches. Repeat with a versioned
index build when available. Item 707 measures the GO HTTP edit preview in
a fresh process and repeats the dry run at the same head. Browser rendering
is outside this interval. Item 736 measures first and repeat ontology summaries
on ChEBI lite in another process. The generated million-class probe isolates
reverse mapping and checks every triple was mapped. Local smoke runs do not
qualify these items.
