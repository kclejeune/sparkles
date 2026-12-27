---
description: Signed changes maintain a query result as sources withdraw claims, while access grants determine which evidence a reader may inspect.
---

# Incremental views and access control

Two publishers report the same dependency. A dashboard shows one row for the service,
but withdrawing one report must leave that row visible. An incremental view needs
enough information to distinguish the first withdrawal from the last.

## Source graphs and multiplicity

This standalone dataset separates the service owner from two sources of evidence.

```trig
PREFIX ops: <https://ops.example/>
ops:billing-api ops:owner ops:team-payments .
GRAPH ops:design {
  ops:billing-api ops:dependsOn ops:ledger-db .
}
GRAPH ops:traces {
  ops:billing-api ops:dependsOn ops:ledger-db .
}
```

A query joins the sources to the catalog and projects away the source name.

```sparql
PREFIX ops: <https://ops.example/>
SELECT DISTINCT ?team WHERE {
  GRAPH ?source { ?service ops:dependsOn ops:ledger-db }
  ?service ops:owner ?team .
}
```

The join produces two solutions that both project onto the payments team, so the
`DISTINCT` operator emits the team once while tracking the multiplicity of its supporting
inputs.

| Source change | Input multiplicity | Change to the distinct answer |
|---|---|---|
| Design supplies the edge. | 1 | Insert the team. |
| Traces confirm it. | 2 | No change. |
| Design withdraws it. | 1 | No change. |
| Traces withdraw it. | 0 | Remove the team. |

Taking a graph union before running the query would collapse the duplicate dependency edge
and erase the source graph binding, whereas separate source graphs retain the provenance
needed to audit each step.

## Signed changes through a join

Incremental view maintenance models each relation as rows paired with signed integer
weights, adding `+1` for an insertion and `-1` for a deletion. For prior relations L and R
and commit deltas ΔL and ΔR, distributivity gives the exact join delta.

```text
Δ(L ⋈ R) = (ΔL ⋈ R) + (L ⋈ ΔR) + (ΔL ⋈ ΔR)
```

The final term (`ΔL ⋈ ΔR`) captures facts introduced together in one commit, such as a
service owner and its first dependency. Because neither prior relation contains a matching
row, the first two terms are empty and only joining the two deltas produces the new row.
Retaining those multiplicities trades extra memory for incremental updates even when the
visible output remains small.

Sparkles [table views](../../querying/incremental-views.md#maintenance-at-commit) refresh
either asynchronously or, for eligible plans, synchronously inside the commit. Synchronous
maintenance adds write latency, while an asynchronous reader relies on the view's revision
to tell whether a missing row reflects a deletion or a pending refresh.

## Visibility of a result

A graph-level access control list (ACL) can grant an operator access to the catalog and
the design graph while withholding traces. That reader starts with a multiplicity of one,
so withdrawing the design report removes the team for that caller while a reader holding
grants to both source graphs still sees it.

Sparkles combines [user and role grants](../../deploy/access-control.md#grant-evaluation)
by union, and a named graph grant still requires explicit permission on the default graph;
without catalog access, the owner join fails even when both dependency edges are visible.
Current grants also govern historical reads.

Because a stored view computed with wider grants could leak a hidden report, Sparkles
[checks view access](../../querying/incremental-views.md#access-control-budgets-and-mode-changes)
against the view principal's grants or an explicit result authorization. Permission to
read a published answer alone never grants permission to inspect its underlying evidence.

## Withdrawal and explanation

Different audit questions call for different provenance levels. A multiplicity count shows
how many solutions support a row, lineage identifies contributing quads, and a witness
gives one sufficient subset of facts, here one source edge paired with the owner
assertion. Sparkles [provenance annotations](../../querying/incremental-views.md#internal-circuits-and-provenance)
flag truncated evidence, and a single retained witness cannot establish that a source is
indispensable.

Withdrawing a claim removes its current support without erasing history: a pinned snapshot
can still read the earlier graph, and a separate
[review record](../rdf/rdf-12-and-provenance.md) can document the retired claim. Data
retention policies and current-answer rules govern distinct stages of that lifecycle.
