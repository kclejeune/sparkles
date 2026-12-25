---
description: Trace vulnerability blast radius across service dependencies and package aliases, stage patches on branches, and audit pre-patch state.
---

# Software operations and advisory triage

Security incidents stall when responders cannot trace which deployed services depend on a vulnerable package, which team owns each service, and how exposure changed after a patch. Sparkles keeps services, dependency chains, package aliases, and advisories in one versioned graph so operators and triage agents trace exact paths and audit pre-patch snapshots.

## Dependency gaps in tables and trackers

Incident responders often stitch together a service catalog, SBOM files, and ticket trackers during an outage. That split breaks down under pressure.

- **Deep dependency walks:** relational schemas need brittle recursive joins across separate service, container, and package tables.
- **Duplicate package identities:** separate scanners record one library under different names, hiding exposure unless aliases resolve during traversal.
- **Lost pre-patch state:** updating a live CMDB after patching erases which services were vulnerable before remediation landed.
- **Risky automation:** giving triage bots direct writes to production inventory mixes speculative fixes with verified fleet state.

## Unified inventory and branch remediation

Services, owners, libraries, and advisories share one versioned graph. Dependency edges and alias links compose in property paths and shortest-path searches, while branches isolate remediation changes until a merge preview passes.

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

Named snapshots pin the pre-patch commit before remediation starts, so post-patch diffs and historical exposure queries remain reproducible.

## Worked example

The following synthetic inventory models three services, their owning teams, one aliased cryptographic library, and a critical advisory. Every command runs locally on a fresh database.

### Tracing exposure across dependencies and aliases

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

Save the following query as `affected-services.rq` to list every exposed service and owning team across both dependency and alias predicates.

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

Run the query against `./sec`.

```sh
sparkles query --loc ./sec --query affected-services.rq
```

The query identifies all three exposed services, including `webhooks` reached through `lib-crypto-alias`:

```text
?service                       ?owner
<https://ops.example/checkout> <https://ops.example/team-commerce>
<https://ops.example/payments> <https://ops.example/team-billing>
<https://ops.example/webhooks> <https://ops.example/team-platform>
```

A property path reports reachability without showing intermediate hops. Save the following `SERVICE path:search` query as `dependency-paths.rq` to return the exact dependency and alias hops for `checkout` and `webhooks`.

```sparql
PREFIX ops: <https://ops.example/>
PREFIX path: <urn:x-sparkles:path#>

SELECT ?service ?path ?i ?s ?p ?o WHERE {
  VALUES ?service { ops:checkout ops:webhooks }
  SERVICE path:search {
    [] path:source ?service ;
       path:target ops:lib-crypto-1 ;
       path:predicate ops:dependsOn, ops:aliasOf ;
       path:algorithm path:allShortest ;
       path:pathIndex ?path ;
       path:edgeIndex ?i ;
       path:edgeSubject ?s ;
       path:edgePredicate ?p ;
       path:edgeObject ?o .
  }
}
ORDER BY ?service ?path ?i
```

Run the path query against `./sec`.

```sh
sparkles query --loc ./sec --query dependency-paths.rq
```

The path search returns each hop in order, including the `ops:aliasOf` bridge from `webhooks` (`?p` IRIs shortened for display):

```text
?service                       ?path ?i ?s                               ?p            ?o
<https://ops.example/checkout> 0     0  <https://ops.example/checkout>   ops:dependsOn <https://ops.example/payments>
<https://ops.example/checkout> 0     1  <https://ops.example/payments>   ops:dependsOn <https://ops.example/lib-crypto-1>
<https://ops.example/webhooks> 1     0  <https://ops.example/webhooks>   ops:dependsOn <https://ops.example/lib-crypto-alias>
<https://ops.example/webhooks> 1     1  <https://ops.example/lib-crypto-alias> ops:aliasOf <https://ops.example/lib-crypto-1>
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

When two teams update overlapping triples on separate branches, the web Merge preview highlights per-triple conflicts before any commit lands on `main`.

![Merge preview comparing a branch against main with per-triple conflict choices before commit](../images/merge.png)

Inspect the exact triple delta between commits, then re-run `affected-services.rq` against `snapshot:pre-patch` to verify pre-patch exposure.

```sh
sparkles diff --loc ./sec commit:1 commit:2
sparkles query --loc ./sec --at snapshot:pre-patch --query affected-services.rq
```

The diff outputs the single removed dependency on `lib-crypto-1` and the added dependency on `lib-crypto-2`. Querying main at head leaves only the webhooks service exposed, while `snapshot:pre-patch` still reports all three services from commit 1.

## Limits

- **Predicate bounds in path search:** omitting `path:predicate` traverses every triple in the active graph, so always name dependency and alias predicates on large inventories.
- **History retention:** point-in-time queries return `HistoryGone` once a commit falls outside both the configured retention window and all named snapshots.
- **Scratch-branch expiry:** MCP triage branches do not expire unless a duration is configured via `--mcp-scratch-branch-ttl` or `memory.scratchBranches.ttl`.
- **Alias semantics:** manual `ops:aliasOf` links work for direct traversal, while multi-scanner fleets that must reconcile identifiers without `owl:sameAs` collapse need the managed identity maps in the evidence profile.

## Related guides

- [Graph analysis](../guides/analyze.md) compares property paths, path search, and graph algorithms such as `algo:betweenness` and `algo:pageRank`.
- [Path search](../search/README.md#path-search) documents shortest-path modes, edge filters, and weights.
- [Time travel and snapshots](../storage/versioning.md#time-travel-and-snapshots) covers retention windows and named pins.
- [Branches and merges](../storage/versioning.md#branches-and-merges) explains zero-copy branches, conflict resolution, and protected gates.
- [Evidence profile](../ai/graphrag-and-ingestion.md#evidence-profile) covers managed `ev:resolvesTo` identity resolution via `claims/identities`.
- [MCP server](../ai/README.md#mcp-server) describes the `explore` tool profile (`explain_path`, `impact_analysis`) and scratch-branch governance for triage agents.
