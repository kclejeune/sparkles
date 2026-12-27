# X20: Formal verification

> **Status:** implemented in part

This spec covers model checking, bounded proofs and mechanized proofs for the parts of
Sparkles where tests over a corpus can miss whole classes of wrong answers.
The [bounded models](SPEC.md#outcome) check WAL recovery, overlapping group commits
and backup collection after lease loss. [Roadmap item 1223](../../ROADMAP-DETAILS.md#workstreams)
tracks the remaining work.

Read the [design](SPEC.md), its [candidate phases](SPEC.md#candidate-phases) and its
[acceptance gates](SPEC.md#acceptance-gates). Its [Provenance](SPEC.md#provenance) records
the design sources.
