---
description: Reproduce catalog recovery, the two application replays and process startup checks with staged Sparkles artifacts.
---

# Recovery and startup checks

## Functional replay

Run from the repository root on Linux with Python 3.10 or later, Bash, `curl`, Node 24, and a default-feature server. The drivers accept an unpacked [server candidate](../../DEVELOPMENT.md#server-artifact-candidates) or a local executable staged under the build lease, using temporary directories, random credentials, and ephemeral loopback ports with no external provider account.

Each driver stops at the first failure and writes to a fresh directory. For an installed release, pass the installed executable and a new output path. The two Rust test commands exercise the source fixtures separately.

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

The fixture creates datasets with pinned claim and source revisions, a review branch, and post-compaction commits on `main`, then takes the original catalog offline before restoring it.

- **Branch archiving:** the default run captures both frozen review heads before enabling jobs; `--capture-after-jobs` captures them after enabling jobs on `north`. Each run saves a one-commit RDF Patch per branch at the pinned fork, while the stopped whole-server capture includes history and records one omitted branch per member.
- **Verification and branch recreation:** the driver checks that standalone manifests omit main's jobs and control checkpoint, runs `backup verify` at restore level, and compares each restored branch across default and named graphs. Recreated branches receive new identities and cover the fixture's named RDF terms and single edit per branch (not arbitrary branch trees, metadata, or blank-node allocation histories).
- **Access, search, and delivery checks:** the operator supplies the current access file and encryption key separately. The driver verifies downgraded and revoked tokens, restart durability for a second writer, full-text, spatial, and HNSW queries, evidence pin digests, and webhook retry quarantine and explicit release (exactly one successful delivery with the original ID and payload digest while paused runs stay paused).
- **Timing boundaries:** elapsed times start immediately before offline catalog restore (including standalone verification) and end at the first successful authorized response for each dataset, before the second restart. Replay depth equals the recovered main head minus the generation base; zero missing commits at a quiescent cut says nothing about a live backup schedule.

### Application replays

- **Demo 2.1 (agent memory):** runs the [fixture verifier and walkthroughs](../../../testsuite/memory/agent-memory/README.md) against the staged CLI and an authenticated server. Shell, Python, and TypeScript clients each create a dataset, and the shell discovers all three MCP data-change templates. The Rust tests also exercise the [shared request fixture](../../../testsuite/memory/demo21-core.json) and release replay.
- **Demo 2.4 fixture and imports:** generates six synthetic FHIR Condition records (Synthea-shaped), fictional counties, and a small versioned vocabulary using an IDO identifier, avoiding external corpus downloads. The replay tests licence refusal versus missing bearer credentials, byte-range retry on truncated transfer, restart-persistent import metadata, licensed and public search and OLS4 lookups, protected-branch review of versioned IDO pins, and EL classification (the [incremental ELK comparison](../el-classification/RESULTS.md#incremental-classification-against-elk) uses a separate corpus).
- **Demo 2.4 surveillance and policy:** a stored GeoSPARQL query counts distinct cases by county per reporting day, checking historical commit definitions and half-open validity intervals. Only cells with at least three cases reach the public dataset via a deterministic template, and the public principal cannot query or explain underlying cases. Maintained views and automatic analyses must agree after late corrections, rule revisions, and withdrawals; demoted analysts lose access, withdrawals invalidate stale results during demotion, and reauthorization republishes with the last authorized run as predecessor. [Remaining Demo 2.4 checks](../../ROADMAP-DETAILS.md#demo-24-public-health-outbreak-surveillance-wave-f-f8) require a larger fixture and independent checks.

## Quiet Intel measurements

Build release artifacts on a build host and stage them under `.artifacts/f8`: the extracted server (`bin/sparkles`), its archive (`sparkles.tar.gz`), one Python wheel (`wheels/`), the [entity search inputs](../entity-search/README.md) (`go.owl` from GO 2026-07-26 and `chebi_lite.owl` from ChEBI lite 256), and the generated taxonomy probe built at the same revision. Record compiler, revision, build options, and a `SHA256SUMS` manifest with the staged files.

```sh
PATH="$PWD/scripts:$PATH" mbx sparkles-task -- bash -ec '
  mbx build --release --locked -p sparkles-owl --example cold_mapping
  install -D target/release/examples/cold_mapping .artifacts/f8/bin/cold_mapping
'
```

On the idle measurement host, verify the staged manifest, install the wheel offline into a fresh virtual environment, and run once per artifact set into a fresh output directory so measured commands consume only installed files:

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

Each probe isolates one startup or preview contract with the OS file cache intact (local smoke runs do not qualify these items):

- **Cell 12 (startup and write durability):** times process creation through the first checked query on a seeded persistent dataset, ending writes at acknowledgement and verifying the new triple on reopen. Records package size, RSS, and peak RSS separately for embedded Python and HTTP; comparator engines require separate runs.
- **Item 657 (branch search warm-up):** measures first and repeat searches on `main` and `review` after each restart, recording commit, index state (`current` on repeat), and post-search server memory.
- **Item 707 (GO edit preview):** measures the GO HTTP edit preview in a fresh process and repeats the dry run at the same head, excluding browser rendering.
- **Item 736 (ChEBI summaries and cold mapping):** measures first and repeat ontology summaries on ChEBI lite in a separate process; the generated million-class probe isolates reverse mapping and checks every triple was mapped.
