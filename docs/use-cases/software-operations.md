---
description: Trace vulnerability blast radius across service dependencies and package aliases, stage patches on branches and audit pre-patch state.
---

# Software operations and advisory triage

Security incidents stall when teams cannot trace which services depend on a vulnerable
package, who owns each service and how exposure changed after patching. Sparkles keeps
services, dependencies, aliases and advisories in one versioned graph for exact path
traces and pre-patch audits.

## Problem

Splitting catalogs, SBOMs and tickets across relational tables turns multi-hop dependency
walks into brittle recursive joins while hiding scanner aliases. Updating a live CMDB
erases pre-patch exposure, and granting bots direct production writes mixes drafts with
verified inventory.

## Graph model

Advisories resolve across dependencies and aliases, while candidate upgrades stage on
branches before merging and diffing against pinned snapshots.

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

- **Inventory entities:** `ops:Service`, `ops:owner`, canonical libraries, `ops:aliasOf`
  and `ops:Advisory` share one typed graph.
- **Transitive and alias paths:** property paths and `SERVICE path:search` traverse
  dependencies and aliases without denormalized tables.
- **Branches and snapshots:** upgrades stage on zero-copy branches with conflict-checked
  merges; named snapshots preserve pre-patch state for audits.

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

## Queries and workbench

- **Blast radius and paths:** lists exposed services, owners and ordered intermediate
  hops including `ops:aliasOf` bridges.
- **Merge review and audits:** compares patch branches for per-triple conflicts and diffs
  head against pinned pre-patch snapshots.

![Merge preview comparing a branch against main with per-triple conflict choices before commit](../images/merge.png)

## Status and limits

- **Predicate filter:** omit `path:predicate` and traversal walks every triple in the
  graph; name dependency and alias predicates explicitly.
- **History retention:** point-in-time reads return `HistoryGone` once commits expire
  past retention and lack a named snapshot.
- **Alias reconciliation:** direct `ops:aliasOf` covers simple traversal; multi-scanner
  reconciliation without `owl:sameAs` collapse needs the evidence profile.

## Demo and guides

Start a server with UI assets, then open
[http://localhost:3030/ui/datasets?demo=ops-demo](http://localhost:3030/ui/datasets?demo=ops-demo)
to load `ops-demo`. It seeds the service catalog, monitoring graphs, OWL policy and
billing-region claim history with starter queries (exposed services, agent claim history,
monitoring aliases, regulated regions) and a link to Billing in Explore.

```sh
sparkles serve
```

- [Graph analysis](../guides/analyze.md)
- [Path search](../search/README.md#path-search)
- [Time travel and snapshots](../storage/versioning.md#time-travel-and-snapshots)
- [Branches and merges](../storage/versioning.md#branches-and-merges)
- [Evidence profile](../ai/graphrag-and-ingestion.md#evidence-profile)
