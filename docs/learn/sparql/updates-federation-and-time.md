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

The engine evaluates the pattern once and instantiates both templates from those
solutions. A repeat finds no old edge and makes no further change. A successful request
with no matches says nothing about whether another writer already completed the move
or changed the owner. Checking the postcondition distinguishes those cases.

Sparkles runs the update request in one write transaction. Sending a deletion and an
insertion as separate requests creates two commit boundaries. A failure between them
leaves the deletion visible.

## Graph Store Protocol

A publisher that owns the entire telemetry graph can replace it with one HTTP request.
The [Graph Store Protocol](https://www.w3.org/TR/sparql11-http-rdf-update/) identifies
the graph in the request URL. The body describes its triples.

| Method | Operation on the selected graph | Effect on an omitted incident |
|---|---|---|
| GET | Read its contents. | The graph stays unchanged. |
| POST | Add the supplied triples. | The incident remains. |
| PUT | Replace its contents. | The incident disappears. |
| DELETE | Remove the named graph. | The incident disappears with the graph. |

A Sparkles graph read returns a commit ETag. A replacement carrying that tag in
`If-Match` checks the head under the writer lock. A stale tag yields HTTP 412.
The publisher must reconcile the intervening changes before retrying. A concurrent
change to another graph can also advance the dataset head.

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

If the directory has one contact for payments and none for other teams, billing and
the refund worker each yield one row. A successful empty response contributes no
matches. An endpoint failure normally fails the query. With `SERVICE SILENT` a
service error contributes the empty mapping, so the local rows survive without
contacts. An optional group preserves local rows on a successful empty response.

[Federation](../../querying/README.md#federated-queries) can send bound team identifiers
to the remote server. Sparkles applies its outbound policy to the call. A local
transaction cannot freeze the directory's contents.

## Commit time and event time

The [pre-migration snapshot](../sparql.md#updates-and-historical-snapshots) pins the
local facts. With the query selector `at=snapshot:before-migration`, the ledger still
matches. At the new head it does not. A commit number identifies a revision within its
dataset, and a time selector resolves a revision under the store's
[history policy](../../storage/versioning.md#time-travel-and-snapshots).

A trace received today might describe a call from last week. A historical read answers
what the store recorded by a given commit. Answering when the call occurred requires
an event timestamp in the data. Replaying a federated answer also requires a version
of the directory or a captured response linked to the query.
