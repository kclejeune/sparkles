# Persistent collections on a development laptop

This record holds the collection microbenchmarks of item 1246, which compare
`store::pmap::PMap` before and after its nodes moved into one allocation, each with `imbl`
7.0.2. It is a manual record. The TSV and text files are the raw output of the runs, and
`SHA256SUMS` identifies them with the harness.

The runs used `wally`, a laptop with an Intel Core i7-12800H, pinned to CPU 6, a performance
core, with `taskset`. Other builds ran on the machine throughout, and `load.txt` gives the
load averages around the four runs. The timings are approximate and decide nothing. The
ratios compare two arms that alternate in one process, so they hold up better than the
times, which differ by up to a factor of two between runs.

Both builds used Rust 1.99.1, mbx 1.29.1 and the release profile in `harness/Cargo.toml.txt`.
The base is `pmap.rs` of 2f590616 (binary SHA-256 `66a258cc…`) and the tip is the `pmap.rs` of
the change that adds this record (`622e401c…`). `harness/main.rs.txt` is the harness of the
[Boat record](../2026-11-27-persistent-collections-boat/README.md), except that the tip names
16-entry leaves for the control map, as the store does. The base ran with that record's own
harness. The runs alternated as base, tip, tip, base.

| File | What ran |
|---|---|
| `run-1-base.tsv`, `run-2-tip.tsv`, `run-3-tip.tsv`, `run-4-base.tsv` | The collection harness, eight rounds for each case. |
| `bulk-build.txt` | `from_sorted_iter` against inserts in key order, in nanoseconds an entry, as the median of 11 runs. |
| `variants-search-and-sharing.txt` | Intermediate builds with other node sizes (`s1632` has 16-entry leaves and 32-child branches), `Arc::get_mut` in place of the count check (`cas`) and a binary search over integers (`bin`). |
| `variants-node-sizes.txt` | Leaves of 12 to 32 entries (`l`) and branches of 12 or 16 children (`b`), for both kinds of map. |
| `variants-routing.txt`, `variants-routing-order.txt` | The comparison of the last child's bound kept (`fin1`) and dropped (`fin2`, the tip), with the two arms in either order. |

The variant runs use the harness in `variants.rs.txt`, which times every arm in one process
in rotating order. Its case names give the map, `p` for predicates and `c` for control
entries, and the operation. `harness/variants-gen.sh.txt` writes the sources of the arms, and
takes the leaf capacity of the control map as its own field. These arguments give the node
sizes of two of the runs.

| File | Arguments |
|---|---|
| `variants-node-sizes.txt` | `l16b16:16:16:16 l32b16:32:16:32 l24b16:24:16:24 l31b16:31:16:31 l32b12:32:12:32 l12b12:12:12:12` |
| `variants-routing.txt` | `fin2:32:16:16 fin1:32:16:16:FILE`, where `FILE` is the tip with the last child's bound kept |

The runs used an earlier generator without that field. The source behind
`variants-node-sizes.txt` had one leaf capacity for both maps, so its control map had the
leaves that each arm's name gives. The source behind the routing runs had the capacity as a
parameter, and the generator fixed the control map at 16. The generator here was corrected
after the runs and has not been used for a timing. The intermediate sources were not kept in
this record, so a repeat of the node sizes varies the tip and its times can differ from the
output here.

The harness checks no answers. The unit tests of `pmap.rs`
compare the map with `BTreeMap`.
