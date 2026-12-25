---
description: Trace vulnerability blast radius across service dependencies and package aliases, stage patches on branches, and audit pre-patch state.
---

# Software operations and advisory triage

Security incidents stall when responders cannot trace which deployed services depend on a
vulnerable package, which team owns each service, and how exposure changed after a patch.
Sparkles keeps services, dependency chains, package aliases, and advisories in one
versioned graph so operators and triage agents trace exact paths and audit pre-patch
snapshots.

## The problem

Splitting a service catalog, SBOM exports, and ticket trackers across relational tables
and ad-hoc scripts breaks down during an outage. Multi-hop dependency walks need brittle
recursive joins across separate service, container, and package tables, while duplicate
scanner names hide exposure unless aliases resolve mid-traversal. Updating a live CMDB
after patching also erases which services were exposed before remediation landed, and
giving triage bots direct writes to production inventory mixes speculative fixes with
verified fleet state.

## The graph model

How does a security advisory connect to affected teams and a verified remediation diff?

```mermaid
flowchart TD
    cve["Advisory (CVE)"] -->|affects| lib["Library (canonical)"]
    alias["Library alias"] -->|aliasOf| lib
    svcA["Checkout (team-commerce)"] -->|dependsOn| svcB["Payments (team-billing)"]
    svcB -->|dependsOn| lib
    svcC["Webhooks (team-platform)"] -->|dependsOn| alias
    svcB --> branch["Patch branch + dry-run merge"]
    branch --> audit["Commit diff + pre-patch snapshot"]
```

- **Inventory entities:** services (`ops:Service`), owning teams (`ops:owner`), canonical
  libraries, scanner aliases (`ops:aliasOf`), and security advisories (`ops:Advisory`)
  share one typed graph.
- **Transitive and alias paths:** dependency edges (`ops:dependsOn`) and alias bridges
  compose inside SPARQL property paths and `SERVICE path:search`, so indirect exposure
  surfaces without denormalized lookup tables.
- **Zero-copy branches:** candidate library upgrades stage on isolated branches and pass
  dry-run merge conflict checks before landing on `main`.
- **Named snapshots:** pinning a pre-patch commit preserves the exact pre-remediation
  graph for post-incident audits and commit diffs.

```sparql
PREFIX ops: <https://ops.example/>

SELECT ?service ?owner WHERE {
  ops:cve-2026-1042 ops:affects ?vuln .
  ?service (ops:dependsOn|ops:aliasOf)+ ?vuln ;
           a ops:Service ;
           ops:owner ?owner .
}
ORDER BY ?service
```

## Answers and workbench view

- **Blast-radius inventory:** lists every exposed service and owning team across arbitrary
  dependency depths and scanner aliases in one query.
- **Hop-by-hop path traces:** returns the ordered sequence of intermediate services and
  `ops:aliasOf` bridges connecting an affected service to the vulnerable library.
- **Branch merge review:** stages candidate patches off `main`, computes the exact triple
  delta, and flags overlapping edits from concurrent teams before commit.
- **Pre-patch exposure audits:** runs the same exposure query against the pinned snapshot
  and the current head, and compares the two to show which services cleared.

When two teams update overlapping triples on separate branches, the web Merge preview
highlights per-triple conflicts before any commit lands on `main`.

![Merge preview comparing a branch against main with per-triple conflict choices before commit](../images/merge.png)

## Limits

- **Predicate bounds in path search:** omitting `path:predicate` traverses every triple in
  the active graph, so large inventories must name dependency and alias predicates.
- **History retention:** point-in-time queries return `HistoryGone` once a commit falls
  outside both the retention window and all named snapshots.
- **Alias reconciliation:** direct `ops:aliasOf` edges cover straightforward traversal,
  whereas multi-scanner fleets that reconcile identifiers without `owl:sameAs` collapse
  need the managed identity maps in the evidence profile.

## Local preview and guides

### Workbench demo

Start a local server (source builds require the optional UI build for `/ui/`):

```sh
sparkles serve
```

Open [http://localhost:3030/ui/datasets?demo=ops-demo](http://localhost:3030/ui/datasets?demo=ops-demo)
to launch the **Service operations and agent memory** preset in **Load a demo dataset**.
**Load demo data** creates the `ops-demo` dataset with the service catalog, monitoring
graphs, OWL deployment policy, and a superseded billing-region claim and its replacement,
then offers four prefilled starter queries and a **See what is known about Billing** link
to Explore:

- **Services exposed to the advisory:** follows dependencies and library aliases from each
  service to the affected library.
- **What the agent claimed, and when it changed:** lists each claim about the billing
  region with its source, quote, and end time.
- **One service under its monitoring names:** joins the metrics and traces graphs to the
  catalog through their aliases.
- **Regulated services and their regions:** checks where each regulated service runs
  against the approved regions.

### Related guides

- [Graph analysis](../guides/analyze.md) compares property paths, path search, and graph
  algorithms such as `algo:betweenness` and `algo:pageRank`.
- [Path search](../search/README.md#path-search) documents shortest-path modes, edge
  filters, and weights.
- [Time travel and snapshots](../storage/versioning.md#time-travel-and-snapshots) covers
  retention windows and named pins.
- [Branches and merges](../storage/versioning.md#branches-and-merges) explains zero-copy
  branches, conflict resolution, and protected gates.
- [Evidence profile](../ai/graphrag-and-ingestion.md#evidence-profile) covers managed
  identity resolution across feeds.
