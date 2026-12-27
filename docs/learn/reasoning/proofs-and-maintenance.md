---
description: Independent derivations of one approval requirement explain why deleting a premise sometimes leaves the answer unchanged.
---

# Proofs and incremental reasoning

The refund worker reaches the ledger through an alias supplied by telemetry. Removing
that alias breaks one proof of the approval requirement. The requirement survives if a
second proof still has all its premises.

## The leaves of a proof

In the [operations policy](../ontologies-and-reasoning.md#derived-facts-and-proofs)
the catalog names the payments gateway and telemetry equates it with billing. Equality
substitution supplies a dependency on billing. Transitivity extends the dependency to
the ledger. Its type and the policy restriction then imply approval.

A derivation tree labels each internal node with a rule application. Its leaves identify
assertions and axioms. Expanding the same premise twice gives two subtrees, so a system
that shares repeated subproofs can store a directed acyclic graph.

Suppose the catalog also acquires this direct edge.

```turtle
PREFIX ops: <https://ops.example/>
ops:refund-worker ops:dependsOn ops:ledger-db .
```

The approval now has a proof that uses neither equality nor transitivity. A request
limited to one proof can miss the alternative. An explanation of the current answer
therefore cannot by itself predict the effect of deleting a premise.

## Justifications and repairs

A justification is a subset of the premises sufficient for a conclusion such that
removing any member destroys that sufficiency. Minimality under inclusion permits two
justifications of different sizes. A proof may also use redundant premises.

With both routes present, deleting the alias leaves the direct edge. Deleting only the
direct edge leaves the alias route. Eliminating every proof requires hitting every
justification. A shared premise such as the sensitive-store classification can do that
at the cost of changing the policy for other services too.

Sparkles exposes [derivations and entailment diffs](../../reasoning/README.md#explanations-entailment-diffs-and-justifications)
and computes minimal justifications for inconsistency and unsatisfiable classes.
A diff under the same rule program tests a proposed repair against other conclusions.

## Maintenance under recursion

For positive rules, repeated application grows the set of known facts until a pass
adds nothing. This least fixed point is the closure. On insertion, semi-naive evaluation
requires a newly added premise in each candidate rule application after the first round.
It avoids repeating joins between facts already processed together.

Deletion is harder. Suppose A implies B and B implies A. Removing the sole assertion
of A leaves a cycle in which a naive support count gives each fact one supporter.
Neither fact belongs to the closure of the empty input.

Delete and rederive (DRed) handles this case in two passes. The first pass provisionally
removes every consequence reachable from a deleted premise. The second restores facts
derivable from surviving inputs. The unsupported cycle stays empty. In the refund
example, the direct ledger edge restores the approval after withdrawal of the alias.

## Timing the work

Materialization stores a closure for repeated reads. Sparkles tracks changes to watched
graphs and reports freshness. [Incremental maintenance](../../reasoning/README.md#materialization-and-incremental-maintenance)
handles eligible edits. A change to the input graph selection or a large deletion can
require a full refresh.

Query rewriting moves work to the read. Given a single subclass inclusion, a query
for sensitive stores can look for asserted sensitive stores or asserted PII stores.
A store in both branches needs duplicate handling. OWL 2 QL supports rewrites of this
kind within its profile. A transitive closure over arbitrary dependencies requires a
different evaluation strategy.
