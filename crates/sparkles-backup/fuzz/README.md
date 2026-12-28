# Fuzzing the backup repository readers

This directory holds the [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets for
the readers of a `sparkles-backup` repository. It is a Cargo workspace of its own, with its
own `Cargo.lock`, so that `libfuzzer-sys` and the nightly toolchain stay out of the
repository's workspace, its lockfile, its third-party license notices and the Nix build.
`mise run ci` never builds it.

| Target | Input | Checks |
|---|---|---|
| `backup_manifest` | A manifest, as JSON or in pages. | A manifest that validates names only paths inside the dataset, in formats that this build reads. |
| `backup_blob` | The 32 bytes of a blob id and a stored blob. | The decoded content has the length in the header and the hash in the id. |
| `backup_marker` | A repository marker. | An accepted marker has a known format and survives a round trip. |

Every target also checks that the decoder returns or refuses the input without a panic or a
stack overflow. `run.sh` gives libFuzzer a limit of 2 GiB on the memory of the process.
`src/checks.rs` holds the checks.

## Seeds

`seeds/<target>/` holds a small tracked corpus. A `valid-*` seed has to be accepted, a
`refused-*` seed has to be refused, and a `crash-*` seed is a past finding.
`tests/decoder_corpus.rs` of the crate replays the seeds through the same checks, together with
truncated and changed copies of each, as an ordinary test on the stable toolchain:

```sh
mbx test -p sparkles-backup --test decoder_corpus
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
mise run backup:fuzz                                # every target, 30 minutes each, 2 jobs
mise run backup:fuzz --time 600 backup_marker      # one target, 10 minutes
```

Findings are under `artifacts/<target>/`, which git ignores like `corpus/` and `target/`. A
fixed finding becomes a `crash-*` seed.
