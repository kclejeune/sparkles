---
description: Trace vulnerability blast radius across service dependencies and package aliases, stage patches on branches, and audit pre-incident state.
---

# Software operations and advisory triage

Security incidents require knowing which deployed services depend on a vulnerable library, who owns each service, and how the exposure changed after a patch. Sparkles keeps services, dependency chains, package aliases, and advisories in one versioned graph so operators and triage agents trace exact paths and audit historical snapshots.

## Failure modes in conventional stores

Incident responders often stitch together a service catalog, SBOM files, and ticket trackers during an outage. That split breaks down under pressure.

- **Deep dependency walks:** relational schemas need brittle recursive joins across separate service, container, and package tables.
- **Duplicate package identities:** separate scanners record one library under different names, hiding exposure unless aliases resolve during traversal.
- **Lost pre-incident state:** updating a live CMDB after patching erases which services were vulnerable when the advisory arrived.
- **Risky automation:** giving triage bots direct writes to production inventory mixes speculative fixes with verified fleet state.

## Graph model and triage workflow

Services, owners, libraries, and advisories share one versioned graph. Dependency edges and alias links compose in property paths and shortest-path searches, while branches isolate remediation changes until a merge preview passes.

How does a security advisory connect to affected teams and a verified remediation diff?

```mermaid
flowchart LR
    cve["Advisory (CVE)"] -->|affects| lib["Library (canonical)"]
    alias["Library alias"] -->|aliasOf| lib
    svcA["Checkout"] -->|dependsOn| svcB["Payments"]
    svcB -->|dependsOn| lib
    svcC["Webhooks"] -->|dependsOn| alias
    lib --> branch["Patch branch + dry-run merge"]
    branch --> audit["Diff and pre-patch snapshot"]
```

Named snapshots pin the pre-patch commit before remediation starts, so post-patch diffs and historical queries remain reproducible.

## Worked example

The following synthetic inventory models three services, their owning teams, one aliased cryptographic library, and a critical advisory. Every command runs locally on a fresh database.

### Tracing blast radius across aliases

Load the service inventory and pin a named snapshot before changing any dependency.

```sh
cat > inventory.ttl <<'EOF'
@prefix ops: <https://ops.example/> .

ops:checkout a ops:Service ;
    ops:owner ops:team-commerce ;
    ops:dependsOn ops:payments .

ops:payments a ops:Service ;
    ops:owner ops:team-billing ;
    ops:dependsOn ops:lib-crypto-1 .

ops:webhooks a ops:Service ;
    ops:owner ops:team-platform ;
    ops:dependsOn ops:lib-crypto-alias .

ops:lib-crypto-alias ops:aliasOf ops:lib-crypto-1 .

ops:cve-2026-1042 a ops:Advisory ;
    ops:severity "critical" ;
    ops:affects ops:lib-crypto-1 .
EOF

sparkles load --create --loc ./sec inventory.ttl
sparkles snapshot create --loc ./sec pre-patch
```

Query every affected service and owning team by traversing both dependency and alias predicates in one property path.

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

The query identifies all three exposed services, including `webhooks` reached through `lib-crypto-alias`:

```text
?service                       ?owner
<https://ops.example/checkout> <https://ops.example/team-commerce>
<https://ops.example/payments> <https://ops.example/team-billing>
<https://ops.example/webhooks> <https://ops.example/team-platform>
```

A property path reports reachability without showing intermediate hops. Run `SERVICE path:search` to return the exact dependency chain for a triage ticket.

```sparql
PREFIX ops: <https://ops.example/>
PREFIX path: <urn:x-sparkles:path#>

SELECT ?path ?i ?s ?o WHERE {
  SERVICE path:search {
    [] path:source ops:checkout ;
       path:target ops:lib-crypto-1 ;
       path:predicate ops:dependsOn ;
       path:algorithm path:allShortest ;
       path:pathIndex ?path ;
       path:edgeIndex ?i ;
       path:edgeSubject ?s ;
       path:edgeObject ?o .
  }
}
ORDER BY ?path ?i
```

The path search returns each hop in order:

```text
?path ?i ?s                             ?o
0     0  <https://ops.example/checkout> <https://ops.example/payments>
0     1  <https://ops.example/payments> <https://ops.example/lib-crypto-1>
```

### Patching on a branch and auditing history

Stage the library upgrade for `payments` on a zero-copy branch, preview the merge, and commit it to `main`.

```sh
sparkles branch create --loc ./sec patch-cve-1042
sparkles update --loc ./sec --branch patch-cve-1042 '
PREFIX ops: <https://ops.example/>
DELETE DATA { ops:payments ops:dependsOn ops:lib-crypto-1 . } ;
INSERT DATA { ops:payments ops:dependsOn ops:lib-crypto-2 . }
'
sparkles merge --loc ./sec patch-cve-1042 --dry-run
sparkles merge --loc ./sec patch-cve-1042
```

Inspect the exact triple delta between commits, then re-run the exposure query against `snapshot:pre-patch` to prove what was vulnerable before the upgrade.

```sh
sparkles diff --loc ./sec commit:1 commit:2
sparkles query --loc ./sec --at snapshot:pre-patch '
PREFIX ops: <https://ops.example/>
SELECT ?service WHERE {
  ops:cve-2026-1042 ops:affects ?vuln .
  ?service (ops:dependsOn|ops:aliasOf)+ ?vuln ; a ops:Service .
}
ORDER BY ?service
'
```

The diff outputs the single removed dependency on `lib-crypto-1` and the added dependency on `lib-crypto-2`. Querying main at head leaves only the webhooks service exposed, while `snapshot:pre-patch` still reports all three services from commit 1.

## Identity resolution, triage agents, and limits

The web History view plots active remediation branches and commit lineage alongside conflict-checked merge previews.

![Dataset branches and commit history graph](../images/branches.png)

- **Managed alias maps:** the evidence profile maintains immutable `ev:resolvesTo` mappings via `claims/identities` without collapsing unrelated properties through `owl:sameAs`.
- **Bottleneck ranking:** `algo:betweenness` and `algo:pageRank` rank shared libraries and internal gateways by blast radius.
- **Scoped triage agents:** the MCP `explore` profile exposes `explain_path`, `impact_analysis`, and bounded SPARQL, while write-enabled agents stage patches on expiring scratch branches.
- **Operational limits:** omitting `path:predicate` traverses every triple in the active graph, so always name dependency predicates. Commits outside both the retention window and named snapshots return `HistoryGone`.

## Related guides

- [Graph analysis](../guides/analyze.md) compares property paths, path search, and graph algorithms.
- [Path search](../search/README.md#path-search) documents shortest-path modes, edge filters, and weights.
- [Time travel and snapshots](../storage/versioning.md#time-travel-and-snapshots) covers retention windows and named pins.
- [Branches and merges](../storage/versioning.md#branches-and-merges) explains zero-copy branches, conflicts, and protected gates.
- [Evidence profile](../ai/graphrag-and-ingestion.md#evidence-profile) covers managed `ev:resolvesTo` identity resolution.
- [MCP server](../ai/README.md#mcp-server) describes tool profiles and scratch-branch governance for agents.
