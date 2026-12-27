---
description: Independent derivations of one approval requirement explain why deleting a premise sometimes leaves the answer unchanged.
---

# Proofs and incremental reasoning

The refund worker reaches the ledger through an alias supplied by telemetry. Removing
that alias breaks one proof of the approval requirement, yet the requirement still stands
whenever an independent proof retains all of its premises.

## The leaves of a proof

In the [operations policy](../ontologies-and-reasoning.md#derived-facts-and-proofs),
the catalog names the payments gateway and telemetry equates it with billing. Equality
substitution supplies a dependency on billing, transitivity extends that dependency to the
ledger, and the ledger's store type triggers the approval restriction.

A derivation tree labels each internal node with a rule application and its leaves with
asserted facts and axioms. Because expanding a shared premise twice duplicates its
subtree, systems that share repeated subproofs store a directed acyclic graph instead.

Suppose the catalog also acquires this direct edge.

```turtle
PREFIX ops: <https://ops.example/>
ops:refund-worker ops:dependsOn ops:ledger-db .
```

The approval requirement now has a shorter proof that relies on neither equality nor
transitivity. Because a query returning a single proof can overlook that alternative, one
derivation alone cannot predict whether deleting a premise removes the conclusion.

## Justifications and repairs

A justification is a minimal subset of premises sufficient to entail a conclusion, meaning
that removing any single premise breaks sufficiency. Minimality under set inclusion allows
two justifications for the same conclusion to have different sizes, while an arbitrary
proof may still include redundant premises.

With both dependency routes present, deleting the alias leaves the direct edge intact and
deleting only the direct edge leaves the alias route intact. Removing the entailment
requires hitting every justification; dropping a shared policy axiom such as the
sensitive-store subclass achieves that at the cost of altering policy outcomes for other
services too.

Sparkles exposes [derivations and entailment diffs](../../reasoning/README.md#explanations-entailment-diffs-and-justifications)
and computes minimal justifications for inconsistencies and unsatisfiable classes, so an
entailment diff under the same rule program checks a proposed repair for collateral
changes.

## Maintenance under recursion

For positive rules, repeated application grows the set of known facts until a pass adds
nothing, reaching the least fixed point known as the closure. On insertion, semi-naive
evaluation requires at least one newly derived premise in every candidate rule firing
after the first round, avoiding redundant joins among facts already combined.

Deletion is harder when rules form cycles. Suppose A implies B and B implies A. Removing
the sole assertion of A leaves a self-supporting cycle where a naive reference count still
gives each fact one supporter, even though neither belongs to the closure of the empty
input.

Delete and rederive (DRed) resolves cycles in two passes. The first pass over-deletes by
provisionally removing every consequence reachable from a deleted premise, and the second
restores every fact still derivable from surviving inputs. The unsupported cycle stays
empty, while in the refund example the direct ledger edge restores the approval after the
alias is withdrawn.

## Timing the work

Materialization stores a closure for fast repeated reads while Sparkles tracks edits to
watched graphs and reports freshness. [Incremental maintenance](../../reasoning/README.md#materialization-and-incremental-maintenance)
updates eligible edits directly, whereas changing the input graph selection or applying a
large deletion can trigger a full refresh.

Query rewriting moves inference to read time. Given a single subclass inclusion, a query
for sensitive stores rewrites into a union of asserted sensitive stores and asserted PII
stores, deduplicating any store asserted in both classes. OWL 2 QL guarantees this kind
of rewriting within its profile, whereas transitive closure over arbitrary dependency
chains requires a different evaluation strategy.
