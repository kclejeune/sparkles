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

The join produces two solutions. Both project to the payments team. A distinct
operator emits the team once and tracks the multiplicity of its input.

| Source change | Input multiplicity | Change to the distinct answer |
|---|---|---|
| Design supplies the edge. | 1 | Insert the team. |
| Traces confirm it. | 2 | No change. |
| Design withdraws it. | 1 | No change. |
| Traces withdraw it. | 0 | Remove the team. |

A graph union taken before the query would collapse the duplicate edge and erase
the source binding. Separate graphs preserve the evidence needed to audit each step.

## Signed changes through a join

Incremental view maintenance represents a relation as rows with integer weights.
An insertion adds one and a deletion subtracts one. For old relations L and R and
changes ΔL and ΔR, distributivity gives the change to their join.

```text
Δ(L ⋈ R) = (ΔL ⋈ R) + (L ⋈ ΔR) + (ΔL ⋈ ΔR)
```

The final term matters when a single commit introduces a service owner and its first
dependency. Neither old relation contains a matching row, so the first two terms are
empty. Joining the two additions produces the new answer. Maintaining counts costs
memory even when the visible result stays small.

Sparkles [table views](../../querying/incremental-views.md#maintenance-at-commit)
can update asynchronously or, for eligible plans, inside a commit. Synchronous work
adds to write latency. An asynchronous consumer needs the view revision to tell
whether a missing row reflects a deletion or a pending refresh.

## Visibility of a result

A graph-level access control list (ACL) can give an operator the catalog and the
design graph while withholding traces. That reader starts with one supporting row.
When design withdraws its report, the query under those grants loses the team.
A reader with both source graphs still sees it.

Sparkles combines [user and role grants](../../deploy/access-control.md#grant-evaluation)
by union. A named graph grant requires an explicit addition for the default graph.
Without catalog access the owner join fails even if both dependency edges are visible.
Current grants also govern historical reads.

A stored view computed with wider access could disclose the hidden report. Sparkles
[checks view access](../../querying/incremental-views.md#access-control-budgets-and-mode-changes)
against the view principal's grants or an explicit authorization for the result.
Permission to read a published answer alone does not grant access to its underlying
evidence.

## Withdrawal and explanation

A count answers how many solutions support the row. Lineage identifies contributing
quads. A witness identifies a sufficient set of facts, here one source edge paired
with the owner assertion. Sparkles [provenance annotations](../../querying/incremental-views.md#internal-circuits-and-provenance)
can flag truncated evidence. A single retained witness cannot establish that a source
is indispensable.

Withdrawal removes current support. A historical snapshot can still contain the
source, and a separate [review record](../rdf/rdf-12-and-provenance.md) can describe
the retired claim. A retention policy and a rule for current answers govern different
parts of that lifecycle.
