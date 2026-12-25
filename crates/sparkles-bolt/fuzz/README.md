# Fuzzing the Bolt codec

This directory holds the [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets for
`sparkles-bolt`. It is a Cargo workspace of its own, with its own `Cargo.lock`, so that
`libfuzzer-sys` and the nightly toolchain stay out of the repository's workspace, its
lockfile, its third-party license notices and the Nix build. `mise run ci` never builds it.

| Target | Input | Checks |
|---|---|---|
| `bolt_chunks` | A byte stream | The reader returns the same messages for reads of any size and holds no more than the limit allows. |
| `bolt_packstream` | One message | The decoder refuses the input or returns a value that survives a round trip. It never asks for more memory than a fixed multiple of the input. |
| `bolt_state` | A sequence of messages with the outcome of each | The state machine never panics, keeps the limit of open results and drops them after a failure. |

The targets need a nightly toolchain and cargo-fuzz, installed for the user rather than by
`mise`:

```sh
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked
```

Then, from the repository root:

```sh
mise run bolt:fuzz                               # every target, 30 minutes each, 2 jobs
mise run bolt:fuzz --time 600 bolt_state         # one target, 10 minutes
```

The first run writes a small seed corpus for each target. Findings are under
`artifacts/<target>/`, which git ignores like `corpus/` and `target/`. A fixed finding
becomes a test in the crate.
