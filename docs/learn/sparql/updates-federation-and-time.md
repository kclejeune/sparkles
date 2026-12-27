---
description: A dependency migration illustrates atomic SPARQL updates, HTTP graph replacement, federated reads and the limits of historical replay.
---

# Updates, federation and time

A migration replaces the ledger dependency with a token vault. A reader that sees
neither edge during the change could approve the wrong deployment. Sparkles publishes
the change at a single commit boundary.

## Conditional replacement

The [lesson graph](../rdf-graphs.md#named-graphs-and-the-operations-dataset) contains
one matching dependency. The update below also requires that the service still belongs
to the payments team.

```sparql
PREFIX ops: <https://ops.example/>
DELETE { ops:billing-api ops:dependsOn ops:ledger-db }
INSERT { ops:billing-api ops:dependsOn ops:token-vault }
WHERE {
  ops:billing-api ops:owner ops:team-payments ;
                  ops:dependsOn ops:ledger-db .
}
```

The engine evaluates the `WHERE` pattern once and instantiates both templates from those
solutions, so repeating the update finds no old edge and makes no further change. Because
a successful request with zero matches cannot distinguish an already completed migration
from a changed owner, verifying the postcondition is necessary when another writer may
have intervened.

Sparkles executes the entire update request inside one write transaction. Splitting the
deletion and insertion into two separate requests creates two commit boundaries, leaving
the deletion visible if a failure occurs between them.

## Graph Store Protocol

A publisher that owns the entire telemetry graph can replace it in a single HTTP request.
The [Graph Store Protocol](https://www.w3.org/TR/sparql11-http-rdf-update/) names the
target graph in the request URL and carries its triples in the body.

| Method | Operation on the selected graph | Effect on an omitted incident |
|---|---|---|
| GET | Read its contents. | The graph stays unchanged. |
| POST | Add the supplied triples. | The incident remains. |
| PUT | Replace its contents. | The incident disappears. |
| DELETE | Remove the named graph. | The incident disappears with the graph. |

A Sparkles graph read returns a commit ETag, and sending that tag back in `If-Match`
verifies the head under the writer lock. A stale tag returns HTTP 412 so the publisher
can reconcile intervening changes before retrying, including commits to another graph that
advanced the dataset head.

## Federated reads

A team directory might publish contacts at a separate SPARQL endpoint. The illustrative
endpoint below joins through the same team IRI as the local catalog.

```sparql
PREFIX ops: <https://ops.example/>
SELECT ?service ?team ?contact WHERE {
  ?service ops:owner ?team .
  SERVICE <https://directory.example/sparql> {
    ?team ops:onCall ?contact .
  }
}
```

If the directory holds one contact for payments and none for other teams, billing and the
refund worker each produce one row. Missing contacts and network errors require separate
handling: a successful empty response contributes zero matches unless wrapped in
`OPTIONAL`. An endpoint failure aborts the query unless `SERVICE SILENT` converts the error
into an empty mapping that preserves the local rows.

[Federation](../../querying/README.md#federated-queries) can transmit bound team IRIs to
the remote endpoint under Sparkles's outbound policy, and a local transaction cannot
freeze the directory's remote state.

## Commit time and event time

The [pre-migration snapshot](../sparql.md#updates-and-historical-snapshots) pins the
local graph state, so `at=snapshot:before-migration` still matches the ledger while the
new head does not. A commit number identifies an exact revision within its dataset, and a
timestamp selector resolves a revision under the store's
[history policy](../../storage/versioning.md#time-travel-and-snapshots).

Commit time still differs from event time, because a trace ingested today may report a
call from last week. A historical read answers what the store had recorded by a given
commit, whereas answering when the call happened requires an event timestamp in the data.
Replaying a federated answer also requires a versioned directory or a captured response
linked to the query.
