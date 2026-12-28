# Fuzzing the term batch reader of the bindings

This directory holds the [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets for
the term batches of the JVM and C bindings. It is a Cargo workspace of its own, with its own
`Cargo.lock`, so that `libfuzzer-sys` and the nightly toolchain stay out of the repository's
workspace, its lockfile, its third-party license notices and the Nix build. `mise run ci`
never builds it.

| Target | Input | Checks |
|---|---|---|
| `ffi_reader` | A batch of terms. | The three ways to read an item agree, and a decoded term survives a round trip. |

Every target also checks that the decoder returns or refuses the input without a panic or a
stack overflow. `run.sh` gives libFuzzer a limit of 2 GiB on the memory of the process.
`src/checks.rs` holds the checks.

The reader decodes nested triple terms without recursion and refuses more than 256 levels.
`tests/decoder_corpus.rs` checks both sides of that limit, long malformed runs of triple
terms, and shallow batches with hundreds of bytes equal to the tag of a triple term.

## Seeds

`seeds/<target>/` holds a small tracked corpus. A `valid-*` seed has to be accepted, a
`refused-*` seed has to be refused, and a `crash-*` seed is a past finding.
`tests/decoder_corpus.rs` of the crate replays the seeds through the same checks, together with
truncated and changed copies of each, as an ordinary test on the stable toolchain:

```sh
mbx test --manifest-path crates/sparkles-ffi/Cargo.toml --test decoder_corpus
```

The library of this crate sets a global allocator of its own, so the replay does not measure
allocations.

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
mise run ffi:fuzz                                # every target, 30 minutes each, 2 jobs
mise run ffi:fuzz --time 600 ffi_reader      # one target, 10 minutes
```

Findings are under `artifacts/<target>/`, which git ignores like `corpus/` and `target/`. A
fixed finding becomes a `crash-*` seed.
