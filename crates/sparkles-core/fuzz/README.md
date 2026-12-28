# Fuzzing the index, vocabulary, log and record decoders

This directory holds the [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets for
the on-disk decoders of `sparkles-core`. It is a Cargo workspace of its own, with its own
`Cargo.lock`, so that `libfuzzer-sys` and the nightly toolchain stay out of the repository's
workspace, its lockfile, its third-party license notices and the Nix build. `mise run ci`
never builds it.

| Target | Input | Checks |
|---|---|---|
| `core_index` | A byte for the decoder, its parameters and a segment header, a column frame, a sparse vocabulary index or FSST tables. | Accepted values survive another round trip, and no code of a table reads outside it. |
| `core_meta` | The `meta.json` of a generation in index format 5, 6 or 7. | A version that this build does not read is refused as unsupported, whatever else the file holds. |
| `core_wal` | A byte for the first commit and a write-ahead log. | The commits read are numbered in order. A log of an unknown version is refused. |
| `core_records` | A byte for the decoder and a control frame, a control checkpoint, a control log, a commit catalog or a delta vocabulary. | A decoded frame encodes to the same bytes, and the good part of a torn log reads. |
| `core_database` | A byte for the index format, a byte for a file, and edits to that file. | `sparkles check` reports on a small database with the edited file. |

Every target also checks that the decoder returns or refuses the input without a panic or a
stack overflow. `run.sh` gives libFuzzer a limit of 2 GiB on the memory of the process.
`src/checks.rs` holds the checks.

The decoders are private to the crate. `src/fuzzing.rs` of `sparkles-core` exposes them
under its `failpoints` feature, which only tests enable. A reader of an open database trusts
the files that a finished build published, so the targets damage a database only under
`sparkles check`, which reads every file as untrusted.

## Seeds

`seeds/<target>/` holds a small tracked corpus. A `valid-*` seed has to be accepted, a
`refused-*` seed has to be refused, and a `crash-*` seed is a past finding.
`tests/decoder_corpus.rs` of the crate replays the seeds through the same checks, together with
truncated and changed copies of each, as an ordinary test on the stable toolchain:

```sh
mbx test -p sparkles-core --test decoder_corpus
```

After each input the replay compares the largest single allocation of the thread that ran the
check with a limit of 32 MiB. The allocation has happened by then, so this reports an
oversized one and does not prevent it. Allocations of other threads are not measured.

The ignored test `write_seeds` in the same file writes the binary seeds again after a change
to an encoder.

## Running

The targets need a nightly toolchain and cargo-fuzz, installed for the user rather than by
`mise`:

```sh
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked
```

Then, from the repository root:

```sh
mise run core:fuzz                                # every target, 30 minutes each, 2 jobs
mise run core:fuzz --time 600 core_database      # one target, 10 minutes
```

Findings are under `artifacts/<target>/`, which git ignores like `corpus/` and `target/`. A
fixed finding becomes a `crash-*` seed.
