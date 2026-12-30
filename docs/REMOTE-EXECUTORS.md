# Remote build and validation executors

Available local hosts take implementation, builds, and gates first. Boat provides explicit
overflow capacity on an isolated 8-vCPU, 16-GiB `large` worker running one heavy job at a
time. The reference Intel Core i5-13500 benchmark host runs benchmarks only, a secondary
Intel Core i5-13500 benchmark host remains available for benchmarks (or as an explicitly
permitted quiet migration fallback), and a local build/gate host handles default gates.

| Rule | Policy |
|---|---|
| Default placement | Local build and gate hosts first; Boat (`boat:bx_ID`) for explicit overflow or isolation. |
| Benchmark host | Runs benchmarks only, never builds, CI, or gates. |
| Worker concurrency | One heavy job per 8-vCPU, 16-GiB Boat worker under a 12-GiB `MemoryMax` (no swap). |
| Sandbox lifecycle | Remote commands never create, resume, extend, snapshot, or stop a worker; the lifecycle owner qualifies it once and holds the deadline and stop guard. |
| Quota & provider boundary | Each create, resume, fork, and CI start counts against the shared 200 starts/day allowance. Failed Boat operations never silently retry on another provider or host. |

* [Qualification boundary](#qualification-boundary)
* [Qualification and job admission](#qualification-and-job-admission)
* [Warm worker commands](#warm-worker-commands)
  * [Remote CI](#remote-ci)
* [Source, results and cleanup](#source-results-and-cleanup)

## Qualification boundary

The Boat transport and workload adapters are separate from provider qualification. The
batch query screen on a quiet Intel Core i5-13500 benchmark host is the screen of record,
while a screen on an admitted Boat worker is an approximate quick screen that decides
nothing. Namespace is retired and not used. Local contract tests check quoting, exact
source identities, result bounds, and cleanup without establishing provider behavior or
performance equivalence. Remaining command qualification and a write screen are tracked in
[ROADMAP.md](ROADMAP.md) (items 762 and 1134).

A lifecycle owner must establish startup quiescence, actual tool and source identities,
cache authentication, available memory and disk, worker exclusivity, and a finite lifetime
before handing over a worker. A ready provider state or `setupStatus: null` does not prove
tool readiness.

- **Quiescence and bootstrap lock:** the worker's bootstrap lock must be idle, its
  toolchain manifest must match the handoff, and only the provider's own desktop-session
  processes are permitted by exact name and parent. Every refusal records a bounded reason
  code ([startup closure](../scripts/boat/README.md#startup-closure)).
- **Shared MBX setup:** MBX 1.29.1 and its matching child Cargo shim use the shared host
  cache and each source directory's managed target.

### Memory and headroom checks

The memory check counts only unreclaimable memory: anonymous, shared, unevictable, and
unreclaimable kernel memory on the host, plus the same fields from `memory.stat` for every
ancestor cgroup with a limit. Each limit must leave room for a 12-GiB job, the 512-MiB
metadata service, and a 1-GiB host reserve. Page cache is excluded, so a slice holding
several gigabytes of cache still qualifies; a slice without `memory.stat` is refused.

On a 16-GiB worker, this leaves 2.1 GiB for unreclaimable host memory. Restored workers
start with 1.4 to 2.2 GiB of unreclaimable memory (about 0.9 GiB in the provider's restore
filesystem, part of it transient during restore).

- **Retry window:** if admission fails only on memory headroom, the probe re-reads every
  2 seconds for up to 60 seconds before inspecting any source, bounded by the 120-second
  qualification phase and the last 40 seconds of the metadata unit.
- **Passing rule:** admission requires two consecutive passing readings so a single dip
  never admits; a missing or malformed `memory.stat` fails immediately, and all readings
  are recorded with the qualification or refusal.
- **Job memory cap:** every job unit on a Boat worker carries a 12-GiB `MemoryMax`
  (covering lane CI `scripts/remote-ci.sh`, gates `scripts/gate/gate.sh`, screen workloads
  `scripts/remote-screen.sh`, and screen builds `scripts/build-host.sh`).
  `BOAT_JOB_MEMORY_GIB` in `scripts/boat/metadata-probe.py` defines that cap, enforced
  across scripts by tests. The worker's user slice allows no swap regardless of
  `MemorySwapMax`. The largest single process is `rustc` building the server's unit-test
  binary, peaking near 11.4 GiB.

### Toolchains, local-only MBX cache and hydration

- **Pinned toolchains:** `admit` resolves `mbx` and `rustc` in the same environment jobs
  receive: the pinned mise MBX install on `PATH`, `RUSTUP_TOOLCHAIN` fixed to the pin, and
  automatic toolchain installation disabled. Missing or mismatched `mbx`, `rustc`, or
  `rustdoc` refuses admission by name. Because the worker image places rustup's `rustdoc`
  proxy only in `/usr/local/cargo/bin`, the job `PATH` appends that directory after
  `/usr/local/bin` for doctests.
- **Credential isolation:** development credentials stay on the owned worker and never
  enter source packets, result manifests, or reusable snapshot seeds (GitHub Actions keeps
  its separate OIDC setup). A mode-0600 worker environment file holds only literal `PATH`,
  `RUSTUP_TOOLCHAIN`, `RUSTUP_AUTO_INSTALL`, `MBX_REMOTE_URL`, `MBX_CACHE_DIR`,
  `MBX_GC_MAX_TOTAL_SIZE`, and `MBX_GC_MIN_FREE_SIZE` assignments, bound by digest at
  admission.
- **Local-only MBX cache:** Boat jobs clear inherited tokens and override any worker
  remote cache with an empty `MBX_REMOTE_URL`. Because provider snapshots preserve the home
  directory but not `~/.cache`, jobs set `MBX_CACHE_DIR` to `~/.local/share/mbx-cache` so
  normal stops retain the shared store, managed targets, and incremental state. Its 40-GiB
  budget fits a cold workspace build on the 146-GiB disk, its 45-GiB free-space floor
  preserves qualification headroom, and active builds are never evicted mid-run. `admit`
  verifies these settings and refuses any mismatch; local hosts and other SSH hosts keep
  their own MBX settings.
- **Cold vs. warm builds:** a cold server build on an 8-vCPU worker takes about 29 minutes,
  leaving roughly 5 GiB of store objects and a 5-GiB managed target. After a normal stop
  and resume onto a new machine, rebuilding the same commit at its stable path takes about
  4 minutes with zero misses and produces the same binary. Keeping saved files under the
  111 GB restore budget is tracked in [ROADMAP.md](ROADMAP.md) (item 762).
- **Snapshot hydration:** resuming onto a new machine downloads snapshot files in the
  background. If a file arrives while a compiler reads it, MBX discards the action and
  fails the build. `admit` therefore refuses any worker until the provider reports it
  `hydrated` (about 90 seconds for a 45-GB snapshot), and callers re-admit once hydration
  completes.

## Qualification and job admission

The tracked [owned-worker package](../scripts/boat/README.md) supplies the qualification,
environment preparation, and verified-stop sequence. Its example fixtures cannot authorize
a provider operation; private, independently reviewed profile and release files bind the
actual worker, environment, source seal, account limits, nonsecret cache endpoint and
namespace, startup scope, and local guard. Maintained defaults select no live identity.

### Admission receipts and environment preparation

- **Qualification receipt:** qualification publishes an immutable
  `sparkles.boat.qualified-worker-admission` version-1 receipt only after an explicit job
  handoff. The shared `validate_admission` consumer binds the exact profile, worker and
  environment, effective UTC deadline, local guard boot and invocation, actual manifest
  and bootstrap lock, and source/job review hashes. Its `runtime_env_file` stays null.
- **Job environment receipt:** `boat:job-env` validates that receipt and writes a
  deterministic mode-0600 worker file holding literal `PATH`, Rust, and local-only MBX
  values. Its `sparkles.boat.job-admission` version-1 record references the unchanged
  qualification file and SHA-256 plus the environment path, SHA-256, byte count, mode, and
  UID without adding authority or lifetime. Adapters validate both before dispatch and
  pass known values literally without sourcing arbitrary shell values.
- **Caller configuration:** set `SPARKLES_BOAT_PROFILE` to the private reviewed profile
  and `SPARKLES_BOAT_ADMISSION` to the job-admission record (either setting can also name
  a directory of exact-worker `bx_ID.json` files). Unknown schemas, altered qualification
  bytes, profile or source drift, a replaced local guard, or insufficient remaining
  lifetime are refused.

### Lifetime enforcement and extensions

Remaining lifetime comes from the original operation receipts on every call. Controller
intent, guard observation, and handoff fix an original wall end and the same instant on
`CLOCK_BOOTTIME` for the guard's boot and invocation. Each check takes the earlier
remaining time and subtracts the 30-second closure reserve, so moving the wall clock
backward cannot lengthen lifetime and host suspends still count. A different boot refuses
admission, and a warm worker reused across jobs keeps that single original end.

The lifecycle owner can extend a running worker's lifetime through an explicit, receipted
act:

- **Adoption checks:** require matching local boot, live guard invocation, qualification
  worker boot, provider environment version, and fresh environment/hook facts.
- **Extension bounds:** each extension adds at most 10,500 seconds on both clocks, capped
  at 12 hours from the original controller intent. The provider lifetime updates and
  confirms before writing a numbered `sparkles.boat.lifetime-extension` version-1 receipt
  to the operation directory.
- **Strict chain validation:** admission and the guard apply only a consecutive chain of
  valid receipts accepted before the previous end; any malformed or unknown receipt refuses
  admission and retains the conservative original deadline. When the guard decides to stop,
  it holds the extension lock and records the stop trigger so admission refuses stopping
  operations.
- **Adapter observations:** `admit --minimum`, environment preparation, and active
  transfers check both clocks. `admit` outputs a version-2
  `sparkles.boat.adapter-observation` carrying both original ends and an `expires_at` never
  later than the original; scripts compute job runtimes with
  `remote-executor.py runtime FILE --reserve SECONDS`, refusing other versions, boots, or
  exhausted lifetimes.

## Warm worker commands

The [complete sequence](../scripts/boat/README.md#one-warm-worker-sequence) runs
`boat:qualify` with explicit unit, worker, profile, and release inputs, observes
qualification, prepares `boat:job-env`, runs ordinary jobs, and finishes with verified
closure evidence. Once both validated receipt paths are set, ordinary jobs need no remote
shell preparation.

```sh
worker="boat:$OWNED_WORKER"
python3 scripts/remote-executor.py admit "$worker" --minimum 1800
scripts/build-remote.sh --host "$worker" --out .artifacts/builds/candidate HEAD
mise run bench:remote --executor "$worker" path/to/baseline path/to/candidate
mise run bench:remote-writes --executor "$worker" base=path/to/baseline head=path/to/candidate
mise run bench:jena-remote --executor "$worker" --no-build -- --arm sparkles=sparkles-mem --people 100 --small-people 10 --rounds 1 --seconds 1 --warmup-seconds 1 --threads 1 --jvm-heap 2g
mise run test:partitioned --hosts "$worker" --no-local
scripts/gate/setup-host.sh "$worker" "$GATE_HOST"  # $GATE_HOST is the suites-source SSH host (optional; defaults to wally)
scripts/gate/gate.sh --host "$worker" --helper none HEAD
python3 scripts/remote-executor.py exec "$worker" 'python3 -I ~/gate/bin/disk_clean.py --force --log ~/gate/disk-clean.jsonl'
mise run boat:finish --operation "$OWNED_OPERATION" --job-closure "$PRIVATE_JOB_CLOSURE"
```

### Runtime reserves, closure watch, and disk cleanup

- **Prerequisites and minimum lifetimes:** the Jena example requires prepared bindings, and
  gates require running `setup-host.sh` once per worker seed to copy public suites and
  prepare pytest (Boat jobs retain pinned tools without implicit reinstall). Screens and
  builds request at least 1,800 remaining seconds, gates request at least 7,200 through
  `SPARKLES_REMOTE_MIN_LIFETIME`, and partitions request `TEST_PARTITION_TIMEOUT` (rechecked
  after archive transfer). The `--duration` screen option applies only to the retired
  Namespace executor.
- **Gate timing reserves:** a gate unit ends `GATE_BOAT_RESERVE` seconds (default 1,200)
  before the admitted end, leaving the closure watch its 900-second lead. Gate setup runs
  in transient scope `gate-prep-NAME`, which systemd stops after `GATE_BOAT_PREP_SECONDS`
  (default 900); the unit runtime includes that bound so late activation still ends in time
  (slow dispatch before sending the start is tracked in [ROADMAP.md](ROADMAP.md), item 762).
- **Scheduled closure and disk cleanup:** a worker kept warm past its jobs runs
  `boat:closure-watch` to verify job closure shortly before the guard's end and finish the
  operation ([scheduled closure](../scripts/boat/README.md#scheduled-closure)). When root
  disk usage reaches 90% and before every stop's job-closure receipt, disk cleanup removes
  finished gate worktrees and runs `mbx gc` while preserving live store entries and active
  job files ([disk cleanup](../scripts/boat/README.md#disk-cleanup)).

### Boat screens and build caps

A Boat screen builds both revisions on the worker with `mbx` because binaries compiled on
a host with a newer glibc do not run there. Pass the worker as `--build-host` with two
revisions instead of binary paths:

```sh
mise run bench:remote --executor "$worker" --build-host "$worker" origin/main HEAD
```

- **On-worker binary reuse:** when the build host is also the executor, each ~1 GB release
  binary stays on the worker and only build records return (requiring `readelf`, `ldd`,
  and `sha256sum` on the worker). The local cache stores the worker path and SHA-256;
  subsequent screens reuse the binary only after the worker confirms its digest, and the
  remote run verifies the executed binary's SHA-256 against the manifest. Write screens
  and cross-worker builds still transfer binaries back into the local cache.
- **Build memory cap:** workers build in a swapless scope with 6 compile jobs. The default
  12-GiB cap can OOM a cold release build because the server's final `rustc` peaks above
  12 GiB. A 13-GiB build requires a dedicated worker, a job release verifying 14.5 GiB of
  headroom, and `SPARKLES_BOAT_BUILD_MEMORY_MAX=13G` (`OOMPolicy=continue` limits kills to
  build processes; variable resumed memory is tracked in [ROADMAP.md](ROADMAP.md),
  item 762). Valid ranges are `8G` to `13G` for `SPARKLES_BOAT_BUILD_MEMORY_MAX` and `2`
  to `8` for `SPARKLES_BOAT_BUILD_JOBS`. Because a cold two-revision build takes most of
  an hour, ensure the worker's admitted lifetime covers both builds, the screen, and reruns.
- **Comparability:** binaries built on Boat differ from binaries built elsewhere, so never
  compare timings across providers or hosts. Boat and Namespace screens of identical
  batches differed by roughly 10% in geometric mean (archived calibration evidence lives in
  [CHANGELOG.md](../CHANGELOG.md#key-matching-optional-probes-and-remote-calibration)).

### Closure, transfer limits, and Ctrl-C teardown

The operator establishes native, cgroup, and lease closure before supplying the fresh
job-closure receipt. `boat:finish` validates that evidence and observes the guard's clean
stop; an unresolved request fails release and must be reconciled by existing worker,
operation, and unit IDs before any new action.

- **Stream bounds:** raw Boat command streams share the original deadline minus a
  30-second reserve, capping stdin at 64 GiB, stdout at 4 GiB, and stderr at 64 MiB.
  Stalled pipes fail within that bound, and every terminal outcome retires the exact owned
  local CLI process group while remote native jobs keep their named units until verified
  closure.
- **Signal handling:** from process start through teardown, Ctrl-C is recorded rather than
  raised immediately. Transfers act on it within ~0.2 seconds and enter a fixed 5-second
  teardown window (TERM, KILL, reaping, and empty-group check) that extra interrupts never
  reset. Transfer errors remain primary and report the interrupt count; clean commands
  cancel with `KeyboardInterrupt` after teardown, and unconfirmed closure after exit 0 is
  refused.

### Remote CI

`scripts/remote-ci.sh` runs a lane's `scripts/ci.sh --fast --changed <base>` or a batch's
`scripts/premerge.sh` on a gate host or an admitted Boat worker.

```sh
scripts/remote-ci.sh --host "$worker" --base origin/main HEAD
scripts/remote-ci.sh --host "$worker" --premerge HEAD
scripts/remote-ci.sh --host "$worker" --status ci-1234abcd-5678ef90
scripts/remote-ci.sh --host "$worker" --fetch ci-1234abcd-5678ef90
```

The command bundles the commit and (for `--changed`) its merge base, verifies both on the
host, and starts `scripts/gate/remote/ci-job.sh` as user unit `gate-NAME`. Inside that
unit, the job cleans disk at 90% usage, acquires `~/gate/.lock`, creates a worktree, runs
the check, and removes the worktree. Starts on one host serialize, and a reused job name
waits for the earlier unit to stop.

* **Runtime bounds:** on a Boat worker, the job ends `REMOTE_CI_RESERVE` seconds (default
  1,200) before the admitted end, refusing to start with fewer than `REMOTE_CI_MIN_SECONDS`
  (default 600) left and stopping its own unit at that deadline (with a 60-second shutdown
  bound). SSH hosts allow up to 6 hours; the benchmark host is always refused.
* **Disk floors and monitoring:** under the heavy lock, every job requires
  `REMOTE_CI_MIN_FREE_GIB` free (default 85), exiting 4 if still short after Boat disk
  cleanup or SSH `mbx gc`. On SSH hosts, the job checks free space every
  `REMOTE_CI_WATCH_SECONDS` (default 30) and after any failure, stopping with exit 5 below
  `REMOTE_CI_RUN_FLOOR_GIB` (default 4; server tests need 1 GiB). Either refusal writes
  `disk-below-floor` to `outcome`, and a 1 MiB up-front reservation keeps outcome files
  writable on a full disk.
* **Process cleanup and temp space:** SSH units run delegated with the check in a child
  cgroup so every descendant terminates before copying results and deleting the worktree
  (exit 6 keeps the worktree if processes survive). SSH checks place `TMPDIR` at sibling
  `~/gate/tmp-NAME.XXXXXX` instead of `/tmp`; Boat workers keep their own temp directory
  and 95%-disk watchdog timer (a 1-minute recovery check, not a hard guarantee).
* **Boat cache sizing:** a cold workspace test build adds roughly 67.8 GiB to a large
  worker's disk and stores about 48 GiB of outputs, exceeding the 40-GiB MBX store budget;
  repeating the same commit hit only 3 of 343 lookups and grew disk usage by 65.7 GiB.
* **Results and invocation:** each start records a unique ID so waiting callers fetch only
  their own run into `.artifacts/remote-ci/NAME.ID` (`NAME` links to the newest).
  `SPARKLES_REMOTE_CI_HOST` sets the default host, `--cmd` runs one command under the
  commit's pinned compiler, and `--worktree` checks uncommitted changes (combined by
  `mise run check:remote`).

## Source, results and cleanup

Query and write commands keep the current worker scripts, A/B order, compiler checks,
answer checks, default query selection, rerun settings, and regression thresholds. A Boat
screen holds the host's heavy lock across both arms, result collection, and flagged reruns
in exact named memory-capped units. Cleanup stops those units before releasing the lock;
uncertain cleanup keeps the lock and artifacts for the lifecycle owner to reconcile.

Each build receives an exact commit archive in a fresh source directory so deleted files
never leak across warm runs. While holding the heavy lock, the build moves the directory
to a stable path keyed by commit and Cargo flag hash, compiles there, and moves it back.
Because MBX indexes predicted compiler actions by checkout path, rebuilding an unchanged
commit at its stable path reuses cached crates and produces an identical binary, whereas
fresh paths cause path-embedded metadata misses.

### Detached builds and gate bundles

- **Detached build scopes:** remote builds run detached from SSH in named `screen-build-*`
  scopes, polled over fresh connections for logs and exit status. Steps are idempotent
  with bounded retries on dropped connections; lost start replies resolve from recorded
  state, refused starts fail immediately, cancellation takes the start lock to fence late
  scopes, and a scope that does not start within 30 seconds cancels itself.
- **Absolute expiries and watchdogs:** remote builds and Boat screen lock or workload
  units carry an absolute expiry (admitted lifetime minus the closure watch's lead and one
  minute), checked against the host clock. Each scope or unit runs an internal watchdog
  that stops it 30 seconds before expiry regardless of activation delay; the lock unit
  starts its watchdog before signaling its readiness FIFO (waiting at most 15 seconds for
  a reader). If contact fails past the retry bound, cleanup stops the scope or names it
  for reconciliation.
- **Gate Git bundles:** gates transfer a bounded Git bundle of the commit and comparison
  base using temporary refs outside the caller's repository. The first seed preserves full
  history and merge-base selection; later jobs reuse an exact verified commit or send an
  incremental bundle after proving complete coverage of its prerequisite (falling back to
  a bounded full seed or refusing otherwise). Gate source receipts record mode, bundle
  digest, and prerequisite digests, excluding untracked credentials, compiler targets,
  agent auth, and private evidence history.

### Artifact transport and retired Namespace tasks

Boat artifacts travel over explicit SSH transport with byte-preserving stdin and stdout,
per-file SHA-256 verification, and a shared deadline capped by the original admission end.
Archive creation validates byte, member, and expanded limits during traversal:

- **Screen and gate transfers:** cap at 4 GiB and 100,000 members, refusing escaping
  paths, links, and device entries.
- **Nextest archives:** cap at 32 GiB expanded (`TEST_PARTITION_ARCHIVE_MAX_BYTES` up to
  64 GiB) with SHA-256 verification.
- **Atomic fetch swaps:** `fetch --delete` keeps the prior tree beside the destination and
  validates the staged tree before swapping so failed fetches never leave a stale
  `gate.exit`. Failed or interrupted runs keep worker directories and local receipts, and
  cleanup never stops another job or the warm sandbox.

The `bench:nsc`, `bench:nsc-writes`, and `bench:jena-nsc` tasks, the `nsc` executor, the
`nsc` and `nsc:MACHINE` test shares, and the `nsc-*` scripts are retired and removed.
`bench:remote`, `bench:remote-writes`, `bench:jena-remote`, and SSH build hosts run
through `scripts/bench-remote.sh`, `scripts/writes-remote.sh`, `scripts/jena-remote.sh`,
`scripts/build-host.sh`, and the `scripts/screen-*.sh` helpers (`SPARKLES_SCREEN_*`).
Item 1134 tracks live Boat or local A/A noise qualification for `bench:remote-writes`.
Failed Boat operations never fall back silently to another provider or local host, and
historical benchmark records keep their original provider and host attribution.
