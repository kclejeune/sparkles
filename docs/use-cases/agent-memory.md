---
description: Store cited agent memory in per-source graphs with RDF 1.2 provenance, supersession chains, review queues, and time-travel audits.
---

# Cited agent memory

An assistant that saves unverified notes into flat storage repeats stale instructions after an infrastructure change. Sparkles records each remembered claim in a per-source named graph with an RDF 1.2 provenance record, so operators and agents can verify, supersede, or audit facts without losing history.

## Drift and overwrites in flat stores

Flat memory files, relational key-value tables, and chunk-only vector indexes break down as agents accumulate operational facts over weeks.

- **Stale recall:** vector search retrieves an outdated runbook beside a newer ticket and leaves the model to guess which value holds.
- **Silent overwrites:** updating a row destroys the prior value, quote, and timestamp needed to audit bad actions.
- **Schema drift:** free-form JSON writers invent near-duplicate keys across sessions, fragmenting facts about one entity.
- **Unreviewed leakage:** newly extracted notes enter live answers unless pending claims stay separate from reviewed graphs.

## Per-source graphs and supersession

Sparkles writes agent assertions through a validated path into per-source named graphs. Each fact gets a reifier, an RDF 1.2 node that attaches metadata to a statement, carrying PROV-O (the W3C provenance vocabulary) links for the generating activity, timestamp, principal, source IRI, and verbatim quote.

How does a remembered claim move from extraction to audited recall and later replacement?

```mermaid
flowchart LR
    extract["Agent claim and quote"] --> check["Schema and entity checks"]
    check -->|"unknown predicate"| reject["422 error (nothing written)"]
    check -->|"valid"| claims["Per-source named graph + PROV-O reifier"]
    claims -->|"later replace"| supersede["Invalidate old reifier + link wasRevisionOf"]
    claims --> recall["Cited recall or review inbox"]
    supersede --> recall
```

Schema checks refuse undeclared predicates before commit, keeping vocabulary control with humans. A later replacement deletes the active triple, stamps `prov:invalidatedAtTime` on the old reifier, and links the new reifier via `prov:wasRevisionOf`.

Explore surfaces cited facts, review status, supporting quotes, and supersession history beside each entity so reviewers can inspect claims without writing SPARQL.

![Explore Memory tab showing cited facts, review status, quotes, and supersession timeline](../images/memory-facts.png)

## Worked example

The following synthetic example tracks the primary deployment region of a billing service as an operations runbook drifts behind a migration ticket. Every command runs locally without a model or API key.

### Recording a cited fact

Declare the service class and property first, then load the schema into a local store. Attempting to assert an undeclared predicate returns `unknown-predicate` (HTTP 422) and writes nothing.

```sh
cat > schema.ttl <<'EOF'
@prefix ops: <https://ops.example/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .

ops:Service a owl:Class .
ops:primaryRegion a owl:DatatypeProperty, owl:FunctionalProperty .
ops:billing a ops:Service .
EOF

sparkles load --create --loc ./mem schema.ttl
```

Assert the initial claim from the January runbook with its source IRI and supporting quote.

```sh
cat > runbook-claim.json <<'EOF'
{
  "source": {"iri": "urn:doc:runbook-2026-01"},
  "facts": [{
    "s": "<https://ops.example/billing>",
    "p": "<https://ops.example/primaryRegion>",
    "o": "\"us-east-1\"",
    "quote": "Billing primary region: us-east-1"
  }]
}
EOF

sparkles memory assert --loc ./mem --file runbook-claim.json --json
```

Sparkles commits nine quads into `urn:doc:runbook-2026-01`: the asserted triple, its RDF 1.2 reifier, the `prov:Activity`, and the verbatim quote.

### Superseding a drifted claim

After the billing service moves to Europe, a second agent asserts the migration ticket using `mode: "replace"` and `replaceScope: "writable"` so the update supersedes the earlier value across writable graphs.

```sh
cat > migration-claim.json <<'EOF'
{
  "source": {"iri": "urn:ticket:ops-418"},
  "replaceScope": "writable",
  "facts": [{
    "s": "<https://ops.example/billing>",
    "p": "<https://ops.example/primaryRegion>",
    "o": "\"eu-central-1\"",
    "mode": "replace",
    "quote": "Migrated billing primary region to eu-central-1"
  }]
}
EOF

sparkles memory assert --loc ./mem --file migration-claim.json --json
```

The JSON response lists the old `us-east-1` triple and its reifier under `superseded`. Calling recall now returns only the active claim with citation `[1]` pointing to `urn:ticket:ops-418`.

```sh
sparkles memory recall --loc ./mem --seed https://ops.example/billing --json
```

Save the following query as `audit-claims.rq` to inspect the full supersession history across reifiers.

```sparql
PREFIX ops: <https://ops.example/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX spk: <urn:x-sparkles:>

SELECT ?region ?source ?quote ?invalidated WHERE {
  GRAPH ?g {
    ?reifier rdf:reifies <<( ops:billing ops:primaryRegion ?region )>> ;
             prov:wasDerivedFrom ?source ;
             spk:quote ?quote .
    OPTIONAL { ?reifier prov:invalidatedAtTime ?invalidated }
  }
}
ORDER BY ?source
```

Run the query against `./mem`.

```sh
sparkles query --loc ./mem --query audit-claims.rq
```

The query returns the retired runbook claim with its invalidation timestamp beside the active ticket claim (timestamp trimmed for display):

```text
?region        ?source                   ?quote                                             ?invalidated
"us-east-1"    <urn:doc:runbook-2026-01> "Billing primary region: us-east-1"                "2026-12-25T05:32:44Z"^^xsd:dateTime
"eu-central-1" <urn:ticket:ops-418>      "Migrated billing primary region to eu-central-1"
```

To verify what the agent believed before the migration, query commit 2 directly with point-in-time reads.

```sh
sparkles query --loc ./mem --at commit:2 \
  'PREFIX ops: <https://ops.example/> SELECT ?region ?g WHERE { GRAPH ?g { ops:billing ops:primaryRegion ?region } }'
```

That historical read returns `"us-east-1"` from `urn:doc:runbook-2026-01`.

## Limits

- **Cross-graph conflict boundaries:** when `mode: "replace"` encounters an older triple in a graph the caller cannot write, Sparkles leaves that triple intact and reports a `not-writable` conflict.
- **Unreviewed claims:** session and import graphs stay unreviewed until promoted from `sparkles memory inbox`; pass `--reviewed-only` in the CLI or filter by `statuses` in the API to exclude them.
- **Scratch-branch expiry:** MCP scratch branches do not expire by default; configure a duration via `--mcp-scratch-branch-ttl` or `memory.scratchBranches.ttl` to prune idle branches automatically.
- **Store locking:** local directory commands hold an exclusive lock and return a lock error while a server runs; use `--server` and `--dataset` for concurrent agents.

## Related guides

- [Agent memory](../ai/README.md#agent-memory) covers embedded bindings, recall parameters, review inboxes, and harness sync.
- [MCP server](../ai/README.md#mcp-server) documents tool profiles, OAuth 2.1, and scratch-branch handoffs.
- [Time travel and snapshots](../storage/versioning.md#time-travel-and-snapshots) details commit selectors and retention windows.
- [Branches and merges](../storage/versioning.md#branches-and-merges) covers isolated review branches and conflict previews.
- [Write-time validation](../reasoning/validation.md#write-time-validation) explains SHACL and ShEx commit guards for agent writes.
