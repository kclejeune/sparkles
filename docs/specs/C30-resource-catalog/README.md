# C30: Resource catalog

> **Status:** implemented in part (Phases 1 to 3C)

This spec covers a server-level catalog of versioned sources, vocabularies and datasets with a content-addressed source store, recipes and harvesters, load manifests, pinned imports, mirrors, IRI minting and licence records. The [Outcome](SPEC.md#outcome) records the shipped phases and
[roadmap item 458](../../ROADMAP-DETAILS.md#tier-3-big-bets) holds the remaining work.

Phase 1 keeps versioned resources with pinned references, SPDX licence classes with
propagated obligations, a NOTICE and a licence gate that warns by default, vocabulary
namespaces and prefix installs, described in DCAT 3. The
[server guide](../../server/README.md#resource-catalog) and the
[API reference](../../API.md#resource-catalog) describe its use.

Phase 2 adds resumable authenticated loads, reloads after commit pruning, metadata
harvest previews, import locks and branch proposals, vocabulary graph bundles and
IRI reservations. The
[source manager API](../../API.md#source-manager) and
[curated resource records](../../examples/resource-catalog/README.md) cover the workflow.

[Phase 3A](SPEC.md#phase-3a-source-storage-and-transfer) shares verified sources across
datasets in a chunked store with access rules for each file, and supports resumable
downloads, S3 and allowlisted local files. The [catalog grants](SPEC.md#catalog-grants) of
Phase 3B give callers read-only or read-write access to resources and hide the others, and
[accounting](SPEC.md#accounting) reports usage and storage. [Checks](SPEC.md#checks-and-fetches)
propose what an origin publishes, and [mirrors](SPEC.md#mirrors-and-retirement) hold one
version in a graph that only promotions write. [Phase 3C](SPEC.md#phase-3c-first-class-dataset-and-source-management)
manages all of it in the web UI.

Read the [design](SPEC.md), its [candidate phases](SPEC.md#candidate-phases), the
[Phase 1 plan](SPEC.md#phase-1-catalog-model-licences-and-vocabularies) and its
[acceptance gates](SPEC.md#acceptance-gates). The [Outcome](SPEC.md#outcome) records the
delivery and its [Provenance](SPEC.md#provenance) the design sources. Item 526 tracks
Croissant export. Discovery routes apply the redistribution verdict. Item 1471 tracks offline repository copies.
