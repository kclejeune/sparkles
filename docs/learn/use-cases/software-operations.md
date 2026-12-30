---
description: Trace vulnerability blast radius across service dependencies and package aliases, stage patches on branches, and audit pre-patch state.
---

# Software operations

Security incidents stall when teams cannot tell which services depend on a vulnerable package (its blast radius across downstream components), which team owns each service, and how exposure changed after patching. Expanding on the shared operations catalog from [the Semantic Web book](../README.md), Sparkles stores services, dependencies, aliases, and [CVE](https://www.cve.org/) (Common Vulnerabilities and Exposures) advisories in one versioned graph for exact blast-radius queries and pre-patch audits.

## Problem and graph model

Splitting service catalogs, Software Bills of Materials (SBOMs), and tickets across separate relational tables turns multi-hop dependency walks into brittle recursive joins while hiding scanner package aliases. SBOM formats such as [SPDX](https://spdx.dev/) and [CycloneDX](https://cyclonedx.org/) inventory software packages and their dependencies, while a Configuration Management Database (CMDB) tracks deployed services and hosts. Updating a live CMDB overwrites pre-patch exposure, and letting automation write straight to production mixes unreviewed changes with verified inventory.

```mermaid
flowchart TD
    cve["Advisory (CVE)"] -->|"affects"| lib["Library<br/>(canonical)"]
    alias["Library alias"] -->|"aliasOf"| lib
    svcA["Checkout<br/>(team-commerce)"] -->|"dependsOn"| svcB["Payments<br/>(team-billing)"]
    svcB -->|"dependsOn"| lib
    svcC["Webhooks<br/>(team-platform)"] -->|"dependsOn"| alias
    svcB --> branch["Patch branch +<br/>dry-run merge"]
    branch --> audit["Commit diff +<br/>pre-patch snapshot"]
```

- **Unified inventory:** `ops:Service`, `ops:owner`, canonical libraries, `ops:aliasOf`, and `ops:Advisory` live in one typed graph.
- **Transitive and alias walks:** [SPARQL property paths](../sparql.md) (or [OWL transitivity](../vocabularies-and-ontologies.md)) and `SERVICE path:search` traverse dependencies and scanner aliases without denormalized closure tables (precomputed ancestor-descendant tables maintained on every write).
- **Zero-copy staging:** patch upgrades stage on isolated branches (created without duplicating unchanged data) with conflict-checked three-way merges (reconciling two divergent branches against their common ancestor commit) and named pre-patch snapshots for compliance audits.

## Queries and branch workflow

Trace every exposed service and owning team across arbitrary dependency hops and package aliases:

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

Before applying a patch batch on a live server, pin a pre-patch snapshot, stage changes on a branch, and preview conflicts or diffs over HTTP:

```http
POST /api/v1/datasets/{ds}/snapshots
POST /api/v1/datasets/{ds}/branches
POST /api/v1/datasets/{ds}/merge
GET  /api/v1/datasets/{ds}/diff?from=snapshot:pre-patch&to=head
```

Send `{"source":"patch-1042","target":"main","dryRun":true}` to the merge endpoint to
preview conflicts without publishing changes:

```sh
curl -X POST http://localhost:3030/api/v1/datasets/ops-demo/merge \
  -H 'Content-Type: application/json' \
  -d '{"source":"patch-1042","target":"main","dryRun":true}'
```

In the browser, `/ui/datasets/{name}/merge` groups conflicting changes by subject so reviewers inspect per-triple choices before committing.

![Merge preview comparing a branch against main with per-triple conflict choices before commit](../../images/merge.png)

## Tradeoffs and limits

- **Explicit predicate filters:** when calling `SERVICE path:search`, always specify `path:predicate` so path traversal skips metadata triples.
- **Snapshot retention:** point-in-time queries return `HistoryGone` once commits age past retention unless pinned by a named snapshot.
- **Multi-scanner identity:** `ops:aliasOf` handles direct alias hops; entity resolution (reconciling conflicting scanner identifiers that refer to the same underlying package without collapsing nodes via `owl:sameAs`) uses the evidence profile.

## Demo preset and related guides

Open `/ui/datasets?demo=ops-demo` on a running server to seed `ops-demo` with the service catalog, monitoring alias graphs, OWL deployment policy, and starter queries for advisory exposure and regulated regions.

- [Paths and graph algorithms](../../features/paths-and-graph-algorithms.md)
- [Versions and branches](../../features/versions-and-branches.md)
- [Reasoning and rules](../../features/reasoning-and-rules.md)
- [Agent memory, GraphRAG, and ingestion](../../features/agent-memory-and-graphrag.md)
