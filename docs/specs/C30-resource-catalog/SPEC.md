# C30: Resource catalog

> **Status:** implemented in part (Phases 1, 2 and 3A).
>
> **Roadmap:** [item 458](../../ROADMAP-DETAILS.md#tier-3-big-bets) holds this work. Each candidate phase below gets
> its own numbered roadmap item when it is ready to start, and the items already numbered
> are named in their phase.

The design covers a server-level catalog of versioned sources, vocabularies and datasets with a content-addressed source store, recipes and harvesters, load manifests, pinned imports, mirrors, IRI minting and licence records.

## Problem and goal

Loading a public dataset means finding its files, fetching them, choosing graphs and
index settings and remembering which version built which graph. Vocabularies have no
managed lifecycle, imports are not pinned, and the licence of a source is not recorded.

The goal is one server-level catalog of versioned resources that makes loading
reproducible and source upgrades safe.

## Scope

A resource has a kind, which is source, vocabulary or dataset, an ownership policy,
which is owned, mirrored or synced, versions and pinned imports. The catalog is
described in DCAT 3, PROV and SPDX, with a Croissant export for ML consumers. Raw sources
live in a local content-addressed store shared across datasets.
Vocabularies are per server.

## Candidate phases

[Phase 3A](#phase-3a-source-storage-and-transfer) provides the raw source store.
[Phase 3B](#phase-3b-permissions-monitoring-mirrors-and-accounting) and
[Phase 3C](#phase-3c-first-class-dataset-and-source-management) define the remaining
mirror, monitoring and dataset manager work.

**Curated catalog with recipes and harvesters.** Ship a versioned catalog of datasets and vocabularies with distributions, file globs, graph assignment and recommended index settings, harvest OBO Foundry, Bioregistry, LOV, the Databus and CKAN or DCAT-AP portals, and read Qleverfiles. Recipes make loading one click, and Qleverfiles are a proven declarative model.

**Dataset manager UI and API.** Add a sources page to browse the catalog, add sources from a URL, upload, S3, Hugging Face Hub or git, check for updates, pin and delete, plus create-dataset-from-sources dialogs, a `/$/sources` API, a sparkles source CLI, MCP tools and a server-wide view of storage used per source.

**Load manifests and load provenance.** Record which source versions built which graphs in a versioned manifest and in commit metadata, and offer reload-from-sources and upgrade-source as one replace-mode commit. It makes datasets reproducible and source upgrades safe.

**Lockfile of pinned imports.** Record each resource's imports with resource, version and digest, and propose lock bumps on a branch with diffs and gate results. It makes imports reproducible and upgrades safe.

**Immutable mirrors.** Register a dataset's graphs as managed under a mirror owner, update them only by pulling a new upstream version, and tag a snapshot per upstream version. External datasets become usable but never edited in place. Managed graphs already refuse every write path. It depends on item 81.

**Vocabulary resource with namespaces.** Make a vocabulary a catalog resource that owns namespaces and prefixes, its graphs, header metadata (version, licence, VANN) and release history, scoped per server. It turns shared vocabularies into managed units.

**IRI minting service and policies.** Mint IRIs by label-slug template, UUID or ULID, padded sequence or OBO ID ranges per editor, with collision checks and reservation in the commit, for forms, the editor and imports. Every editor needs it and OBO practice depends on ID ranges.

**Term editing forms from a built-in term shape.** Ship SHACL term shapes for RDFS and OWL classes and properties and SKOS concepts so U02 forms edit vocabulary terms without user-written shapes. It reuses U02 for the common case instead of a new editor. It depends on item 21.

**Cross-dataset term usage index.** Aggregate every dataset's schema report into a server-level usage index keyed by term. It powers usage pages, breaking-change gates and search, and every dataset already keeps exact class and predicate counts.

**Unified resource catalog.** Keep a server-level catalog of versioned resources of kind source, vocabulary or dataset, each with an ownership policy (owned, mirrored, synced), versions and pinned imports, described in DCAT 3, PROV and SPDX with Croissant export for ML consumers. One model serves the dataset manager, vocabulary manager and mirrors, and it supersedes the asset-collection and registry pieces.

**Linkset sources for cross-dataset identity.** Offer published linksets such as DBpedia to Wikidata sameAs and Bioregistry mappings as catalog entries loaded as separate graphs for item 9's canonical equality. Semantic deduplication across datasets belongs in linksets, not storage. It depends on items 9 and 396.

**Prefix and vocabulary bundles.** Install C20 prefix sets (prefix.cc, Bioregistry) and common vocabulary graphs (schema.org, SKOS, PROV, DCAT, QUDT) into a dataset in one step. It lowers the friction of every new dataset.

**Documented library-plus-branches sharing pattern.** Document one library dataset with user branches as the pattern for shared public knowledge graphs, with grant presets and branch compaction guidance. It gives most of the sharing benefit with shipped F09 features.

**Deprecation and obsolescence lifecycle.** Deprecate with replacement, reason and consider, refuse deletion or reuse of issued IRIs, and apply the obsolete-label convention by policy. OBO and general vocabulary hygiene require it.

**Licence records, propagation and policy gates.** Record an SPDX identifier or LicenseRef on every source, treating unknown as no redistribution, and sort licences into four classes (open, attribution, share-alike, restricted). Ship catalog recipes but never data, with recorded administrator acceptance and the administrator's own credentials for restricted sources. Propagate obligations per graph through imports with a generated NOTICE, apply gates only from explicit operator policy that warns by default, and allow publication or export only when the data is redistributable, sharing restricted sources as recipes only. Several catalog sources carry share-alike, non-commercial or restricted terms (DBpedia, OSM, IMDb, HPO).

**Overlays on mirrors.** Let an owned dataset pin a mirror and add graphs, first as a branch of the mirror upgraded by merging the new upstream, later as a union view over a multi-base reference. It allows local additions without forking upstream.

**Source update monitoring.** Check ETag, Last-Modified or Databus and OBO version IRIs on a schedule, notify through C21 and optionally fetch under a pin policy. It keeps catalogued sources current. It uses the [delivered job and schedule substrate](../C26-durable-jobs-and-delivery.md#outcome) and needs a catalog-specific consumer.

**Per-server vocabulary scope.** Record in a spec Outcome why a vocabulary shared across datasets is not adopted (lifecycle coupling, renumbering, term-existence leak, format blast radius). Sharing one vocabulary across datasets would couple their lifecycles, force renumbering, leak which terms exist and widen the reach of a format change, so each dataset keeps its own.

**Canonical content hashing of sources.** Hash sorted canonical quads after parsing, with RDFC-1.0 for small blank-node graphs, to detect the same data across formats and mirrors. LOD Laundromat shows the value. The formatter already canonicalizes.

## Phase 1: catalog model, licences and vocabularies

Phase 1 builds the parts of the unified resource catalog, the licence records, the
vocabulary resource and the prefix bundles that need neither durable jobs nor storage
backends. Nothing in it fetches a file, so the outbound policy, the source store and
update monitoring stay with their phases.

### Model

The catalog is one file of the data directory, `resources.json`. A resource has an id,
a kind, a title and an ownership policy, and it may carry a description, a homepage, a
licence and an attribution text. An id has 1 to 64 letters, digits, `.`, `_` and `-` and
starts with a letter or digit. The kind is `source`, `vocabulary` or `dataset`.

* The ownership policy is `owned`. A `mirrored` resource needs the immutable mirrors
  that build on item 81, and a `synced` resource needs the update monitoring of item
  339. The catalog refuses both and names the dependency, rather than recording a
  policy that nothing enforces.
* A vocabulary resource owns namespaces, each a prefix and a namespace IRI, and lists
  the dataset graphs that hold it. A namespace IRI and a prefix belong to at most one
  vocabulary resource on the server. Other kinds refuse namespaces and graph locations.
* A dataset resource may name the server dataset it describes.
* A version has a version string of 1 to 64 letters, digits, `.`, `_`, `+` and `-`,
  unique in its resource. It may carry an issue date, notes, a licence that overrides
  the resource's licence, distributions and pinned imports. A distribution has a
  download URL, a media type, a byte size and a SHA-256 digest, and only the URL is
  required. An import names an existing resource and one of its existing versions.
* A version of a dataset resource lists its graphs, each with the source versions it
  was built from. These references are pinned in the same way as imports.
* A version cannot change once it is added, so a pin always names the same record. A
  correction is a new version. Removing a version or a resource that another version
  references is refused with `409 resource-in-use`. A version can reference only
  versions that already exist, so references never form a cycle.

The catalog records who created and last changed each resource and when, and who
added each version and when.

### Licences

A licence is an SPDX licence expression of identifiers, `LicenseRef-` references,
`AND`, `OR`, `WITH`, `+` and parentheses. A built-in table sorts the common data and
software licences into the four classes of open, attribution, share-alike and
restricted. An expression that names an identifier outside the table, or a
`LicenseRef-`, needs an explicit class. A class given for an expression that the table
classifies, or for `NOASSERTION` and `NONE`, must restate the table's class, so a record
cannot loosen it. `WITH` follows a single licence. `A AND B` takes the more restrictive class and
`A OR B` the less restrictive one, and `WITH` keeps the class of its licence. A missing
licence, `NOASSERTION` and `NONE` have the class unknown. Unknown and restricted data is
not redistributable.

A restricted resource needs administrator acceptance, which
`POST /$/resources/{id}/acceptance` records with the principal and the time. A change
of the resource's licence withdraws the acceptance, and so does `DELETE` on the same
route.

Obligations propagate through references. The obligations of a version are its own
licence and, transitively, the licences of the versions it imports. Each graph of a
dataset version adds the obligations of its source versions. The dataset's own
obligations apply to every graph, including the default graph. The class of a graph is the
most restrictive class among its obligations, in the order open, attribution,
share-alike, restricted and unknown. `GET /$/resources/{id}/license` reports the
obligations of a version for each graph, whether the data is redistributable and the
verdict of the licence gate. `GET /$/resources/{id}/notice` writes the NOTICE as plain
text, with each licence, its attribution, its URL and the graphs it covers.

The gate is `serve --license-policy`, which is `warn` by default. Under `warn`, a version
that is not redistributable gets the verdict `warn`. Only `enforce`, which the operator
sets explicitly, gives the verdict `refuse`. A restricted resource without acceptance is
always reported. Acceptance permits a restricted source to be loaded. Its
redistribution verdict remains restricted. Open, attribution and share-alike records
allow redistribution with their recorded obligations. Attribution text is optional
in the catalog and, when supplied, appears in the administrator's NOTICE.

The gate covers Graph Store downloads, N-Quads dumps, repository backup creation,
Git export and canonical tree writes, hosted IRI negotiation, and ontology and resource
HTML documentation and static export. HTTP responses in warn mode carry
`Sparkles-License-Warning: license-policy-warning`. Enforce mode answers
`403` with code `license-policy-refused`. The response gives no catalog identifiers.
Offline commands accept the same two policies and write one warning to standard error.
A Graph Store client can request enforcement with `Sparkles-License-Policy: enforce`.
Backup policy runs apply the verdict to each dataset they capture.

Read routes apply permissions before checking the data they can send. They combine
matching catalog declarations with pins from the latest verified whole-graph source
replacement at the selected snapshot. A later load of another graph leaves those pins
in force. A fork uses its ancestor cut from main, and a branch that merges or replays
after its fork checks retained main manifests through main's head. At a merge or replay,
any graph with a retained source manifest at or before the break has unknown provenance
until a new verified replacement settles it. Read routes need a verified manifest to
attribute source terms to a graph. Pruning preserves the source digests needed at the
retention boundary. In-memory commit-ring eviction keeps the same graph provenance.
If a retained manifest sidecar is unreadable before the selected graphs are
settled, the server logs a warning and fails closed on unresolved visible data instead of
falling back to an older manifest. Per-commit Git exports check the selected range.
Repository backup creation also checks older source manifests because a backup can
carry earlier data and source records.

Catalog search and OLS4 JSON discovery apply the verdict after graph selection
and triple masking. They count matching terms before pagination for facets and
totals, and include the visible terms used by hierarchy links and counts. An OLS
ontology list counts all readable scopes even on an empty page. An authorized
blank-node object can establish graph visibility without a searchable fact. Offline
repository-to-repository copies follow item 1471. Those copies currently check neither
catalog declarations nor Phase 2 manifests retained inside a backup.

### Description in DCAT 3, PROV-O, SPDX, VANN and VoID

`GET /$/resources` and `GET /$/resources/{id}` answer JSON by default and RDF on
`Accept` or `format=`. The catalog is `urn:x-sparkles:resources`, a `dcat:Catalog`, and
each resource is `urn:x-sparkles:resource:{id}`, a `dcat:Dataset` with `dct:type` naming
its kind. Each version is `urn:x-sparkles:resource:{id}/{version}`, linked with
`dcat:hasVersion`, `dcat:hasCurrentVersion` and `dcat:previousVersion` and carrying
`dcat:version`. A distribution is a `dcat:Distribution` with `dcat:downloadURL`,
`dcat:mediaType`, `dcat:byteSize` and an `spdx:checksum`. A licence is `dct:license`,
which is the SPDX licence page for a single listed identifier and a
`dct:LicenseDocument` labelled with the expression otherwise. Imports and graph sources
are `prov:wasDerivedFrom`. Each graph of a dataset version is a `void:Dataset` of that
version, linked with `dct:hasPart` and naming its graph with `dct:identifier`, so two
versions that reuse a graph IRI keep their own sources. A
namespace is `vann:preferredNamespacePrefix` and `vann:preferredNamespaceUri`, and a
vocabulary's graph location is a `void:Dataset` with `void:inDataset`. The Croissant
export for ML consumers is item 526.

### Vocabulary header and prefix bundles

`GET /$/resources/{id}/header` reads the header of each graph that holds a vocabulary,
which is the `owl:Ontology` or `skos:ConceptScheme` with its `owl:versionIRI`,
`owl:versionInfo`, `dct:license`, `dct:title`, `vann:preferredNamespacePrefix` and
`vann:preferredNamespaceUri`. It runs the read through the caller context of the
graph's dataset, so it reads only what the caller may query, under the server's query
timeout and budgets, and the rate limits and memory admission count it as a query.
`owl:versionInfo` must equal the current version, and without it one segment of the
version IRI's path, or its fragment, must. SPDX licence pages compare by identifier, and any other licence IRI
compares exactly. It reports where the header disagrees with the current version
record, and it changes nothing.

`POST /$/resources/{id}/install/{ds}` installs the namespaces of a vocabulary, and of
the vocabularies its current version imports transitively, as prefixes of the dataset in
one write. The write goes through the prefixes settings kind, so it honours the
operator's locks and the prefix limit. A prefix that the dataset already binds to a
different IRI is a `409 prefix-conflict` unless the request sets `replace=true`. The
write carries the entity tag of the prefixes the install read, so a concurrent prefix
write makes the install plan again instead of overwriting a binding it did not see.
Loading the vocabulary graphs themselves and the C20 prefix sets of prefix.cc and
Bioregistry needs the fetch of the source store and stays with the bundle phase.

### Routes and access

Phase 1 required server `admin` on every `/$/resources` route except the install route,
which needs `admin` on its dataset. The [catalog grants](#catalog-grants) of Phase 3B
replace that requirement. Writes answer `403 server-read-only` on a read-only server. A
resource's JSON carries an `ETag`, and `PUT` and `DELETE` honour `If-Match`. `PUT`
replaces the descriptive members and refuses `versions`, which change only through
`POST /$/resources/{id}/versions` and `DELETE /$/resources/{id}/versions/{version}`.

### Format

`resources.json` carries `format` 1 and is registered in `sparkles::formats`. A file
with an unknown format, or one that does not parse, is never rewritten. Every catalog
route then answers `503 catalog-unreadable` with the reason, and the server keeps
serving its datasets. A missing file is an empty catalog, and a server without a data
directory keeps its catalog in memory. The file is written atomically. Each write checks
the whole catalog. A version names each import and each graph source once. The catalog refuses more than 4,096 resources, 1,000 versions of a
resource, 256 namespaces, distributions, imports or graphs on one record and a file
larger than 16 MiB, which it reads no further than the limit.

### Tests and gates

Unit tests cover the licence table and expressions, the class order, the model's checks,
the propagation of obligations, the NOTICE and the RDF description. Router tests cover
the routes, `ETag` and `If-Match`, the read-only refusal, references that block removal,
namespace ownership, acceptance withdrawal, both licence policies, the header read and
its disagreements, and installation with and without conflicts. A
format test writes a file of format 2 and checks that every route refuses it and that
the file is unchanged. The OpenAPI description, the generated client types and
`api-compat.py --check-manifest` cover the new routes.

The phase meets the third acceptance gate for the verdict. Item 525 adds router and
CLI coverage for warning, refusal and permissive data. The tests also check that a
graph outside the authorized response cannot affect the verdict, and that an earlier
source remains relevant on a fork and in an exported history. The first two gates
need the source store and stay open.

## Phase 2: verified source loads and vocabulary policies

A versioned recipe resolves pinned catalog records and file patterns into a sorted
load plan. Each distribution has a raw SHA-256 digest and may have a byte size. The
server stages downloads under the data directory using its outbound destination and
redirect checks. It enforces a six-hour and 64 GiB limit on the downloads of one
request alongside any lower update deadline and upload ceiling. The request yields
between chunks and cancel or shutdown aborts a pending network read. Startup removes
abandoned request staging. Private partial files survive under the pinned digest
and URL hash. Each retry repeats authorization, outbound checks and authentication,
validates the returned byte range and hashes the complete distribution. A full
response restarts the transfer. An operator bearer token is required for directly
restricted distributions and is scoped to one exact URL. Credentialed downloads
refuse redirects and require verified HTTPS or an allowed loopback IP. A load
refuses restricted terms without recorded acceptance,
including restrictions inherited from the selected versions' imports.

Recipes target named graphs outside `urn:x-sparkles:` and accept single-graph RDF
formats only. Each load verifies every source before starting a replace-mode write.
The writer applies validation, storage admission and graph protection and publishes
the listed replacements in one commit. Explicit prefix bindings use the same prefix
layer, locks and limits as loads. An existing different binding refuses the load.

The commit records a digest of its load manifest. The versioned manifest names the
authoring dataset, the recipe, the resolved distribution URLs and digests and the
original commit on reload. The manifest is persisted before publication, and only a
commit with a matching digest exposes it. Before pruning either commit log, the
writer raises `minimumReader` to 14 and atomically saves the contributing digests
and latest provenance break at the retention boundary in `source-current.json`
format 1. Older readers refuse the dataset. Backups read annotations before the
checkpoint and require reader 14 whenever they carry that checkpoint. In-memory
backups of main keep the original load numbers and remove replaced or absent graphs from
shared recipes and plans before binding the filtered documents.

A new identity preserves the authoring ID in each verified manifest. Snapshot
clones bind one filtered recipe at commit zero. The writer captures provenance
with the RDF snapshot. Branch clones and standalone branch backups resolve the
upstream cut on main and carry forward uncertainty from merges and replay.
Materialized branch backups include only graphs present in the snapshot.
The memory store tracks the range of historical cuts that may have lost source
bindings to eviction. Exports and clones at those cuts treat provenance as
unknown, even when a fork still holds the RDF snapshot. Streamed replication can deliver a
digest without the corresponding file. Pruning retains that digest. A clone or
generation adoption with unresolved source bindings marks its provenance unknown
so the redistribution policy covers all visible data. Startup removes abandoned
files. The reader refuses unrecognized manifest formats before interpreting
their fields. A reload
recalculates the plan from the catalog and verifies the original checksums again.

An import lock gives the root and a sorted set of transitive pins. Version digest
format 1 hashes UTF-8 compact JSON. The tuple contains the tag
`sparkles-version-digest-1`, version string, a four-element tuple of version IRI,
snapshot, issue date and notes, a three-element tuple of licence expression, class
and URL, sorted distributions as URL, media type, size and raw digest tuples, sorted
resource/version import pairs, and sorted graph/source-pin pairs. Absent scalar fields
are JSON null. Stamps and mutable resource descriptions are outside the digest. A
diamond that pins distinct versions of one resource reports a conflict. The lock
verifier compares the complete closure and each digest. A lock proposal verifies
the old lock and resolves the new vocabulary closure. It records both locks, the
added and removed pins and acceptance and redistribution results in a JSON literal
on an existing review branch. No source data moves during review.

The dataset manager previews public metadata supplied by the operator. It reads OBO
Foundry and Bioregistry JSON, LOV vocabulary metadata, CKAN package metadata, Databus
SPARQL SELECT results, DCAT Turtle and the declarative file and graph fields of a
Qleverfile. It treats metadata and Qleverfile strings as data and registers sources
only through a separate catalog write. Versioned example records are kept in the
[curated catalog](../../examples/resource-catalog/README.md).

A bundle assigns each pinned vocabulary version its own stable graph and includes the
namespaces of its imported vocabularies. Vocabulary policies mint IRIs by a label
slug, UUID, ULID or a padded sequence, with per-principal ranges for OBO identifiers.
The main-branch writer tests for the IRI in its term dictionary while holding the
write lock and records it in the vocabulary's dedicated reservation graph. The
dictionary can retain a deleted term until compaction, so that term can still block
a mint. A reservation that remains in the graph survives compaction. Item 81 provides
the managed-graph protection needed to reserve identifiers against general graph
edits and deletions.

## Phase 3A: source storage and transfer

Phase 3A keeps the existing catalog, recipe, manifest and authorization contracts.
The server resolves every URL and SHA-256 pin before loading. A pin identifies the raw
distribution as its origin sends it, including any upstream compression. The URL still
determines the parser base, filename, provenance and credential scope. The load rechecks
terms, target permissions and the operator's source policy even when a local copy exists.

### Source boundaries

Every HTTP and HTTPS request goes through the outbound client. One client serves a whole
transfer. It follows the redirects of the first request, checks each hop, and sends the
later ranges straight to the URL that answered, so a PURL is resolved once. When that URL
stops answering, the transfer resolves the original URL once more. Credentialed HTTP keeps
the Phase 2 exact-URL bearer policy and follows no redirect. S3 reads use the backup
backend's `object_store` client, default AWS credential provider and outbound resolver.
The operator enables each bucket with `--source-s3-bucket` in builds with backup support.
A catalog entry supplies only the bucket and key. It cannot select a service endpoint,
credential provider or signing parameters.

On Unix each `--source-file-root` supplies a canonical absolute directory. The default
list of roots and buckets is empty. The server refuses to start with a root that is `/`,
that contains the data directory or a dataset location, or that lies inside one, since
such a root would expose source credentials, tokens and other datasets. A load also
refuses a file beneath the data directory or an open dataset, which covers datasets
attached after startup.

A file URL has an empty authority and an absolute path beneath a root at a component
boundary. File and S3 paths are checked before URL normalization. The loader decodes each
segment once and refuses empty or dot components, encoded separators, NUL, backslashes,
queries, fragments and URL user information. It opens local files from the filesystem root
one component at a time with directory descriptors and follows no symbolic link, the
configured root included. Only a regular file can supply bytes. Other platforms refuse
file sources, which [item 1813](../../ROADMAP-DETAILS.md#tier-3-big-bets) tracks.

File and S3 sources are read with the server's own authority. A failed open, a wrong size
and a wrong digest therefore give one answer, `502 source-fetch-failed` with one message,
so that a catalog writer cannot learn which files or objects exist or how large they are.
The server log keeps the reason.

### Store format 2

The server data directory owns a private `.source-store`:

```text
.source-store/
  FORMAT                    "sparkles-source-store 2" and LF
  ID                        16 random bytes
  objects/<sha256>.manifest object manifest, never rewritten
  objects/<sha256>.access   access record, replaced atomically
  chunks/<aa>/<sha256>.zst  one zstd frame for each chunk
```

The marker, the identifier and the empty directories are published together. The marker
is registered in `sparkles::formats`. A missing or malformed marker or identifier and an
unknown version each refuse the load with `503 source-store-unreadable` before any entry
is used, replaced or removed, while the catalog and datasets stay readable. Format 1 held
one frame for each file and never shipped in a release, so it has no migration. Its
refusal tells the operator to stop the server, move `.source-store` away and load again.

A file is cut with `fastcdc-2016-64k/1`. Its minimum, average and maximum chunk sizes are
16, 64 and 256 KiB. The masks are `0x0000a5a5a5a5a000` below the average size and
`0x00002525a5258000` from there on. They are the masks of `fastcdc-2016/1` without their six
lowest bits. That profile, with sizes of 1, 4 and 16 MiB, stays the chunker of the
[F11 backup vocabulary](../F11-encryption-at-rest.md#6-content-defined-chunking-and-write-only-repositories-phase-2).
Both profiles share the code in `sparkles::chunking`, and golden tests pin the cut points of
each. The [release measurements](#chunk-sharing-between-releases) give the reason for the
smaller sizes. The gear table is derived with HKDF-SHA256 from the store's `ID` and the info
string `sparkles/c30/fastcdc-2016-64k/1/gear`, so cut points differ between servers. Each
chunk is a checksummed level 1 zstd frame.

An object manifest is text. Its first line is a JSON object with the members `format`, which
is 1, `chunker`, `encoding`, `size` and `sha256`. Each further line is one chunk in file
order, with its raw SHA-256 digest, raw size and stored size separated by spaces. Manifests
are read and written as streams, so neither needs memory for the chunk list, which takes
about 80 bytes for each chunk and can reach 340 MB for a 64 GiB file. The encoding `wire`
means that the chunks hold the bytes as the origin sent them. An unknown member, format,
chunker or encoding refuses that object and changes nothing.

Compressed archives are chunked as they are, because the pin covers the wire bytes and is
verified both at the fetch and on every read. zstd stores incompressible input almost
verbatim, so the overhead of a compressed archive stays under 1%. Such archives share
chunks only when long runs of their bytes are equal. Chunking the decompressed stream would
need another `encoding` value and is [item 1814](../../ROADMAP-DETAILS.md#tier-3-big-bets).

### Installation, eviction and recovery

Object manifests are the only durable truth. Reference counts are never stored. A full
store can hold millions of chunks, so no step keeps a list of all of them in memory either.
The only state a server process keeps for a store is its total size, which it recomputes
after a restart or a failure.

An install reads the verified raw file once. For each chunk it either finds the stored one,
decodes it and compares the bytes, or compresses and stores a new one. Comparing keeps a
damaged chunk out of further manifests. New chunks and their directories are synced in
groups of 1,024. When all chunks are durable, the install publishes the manifest without
overwriting one, syncs `objects/`, and writes the access record last. A crash before the
manifest leaves chunks that nothing names. A crash before the access record leaves an object
that nothing may read until a later fetch binds it again.

An eviction removes the access record and the manifest, syncs `objects/`, and then removes
the chunks that no other manifest names, including the manifest of the running install. It
finds them by streaming the other manifests against a group of candidate digests. The group
grows to at most a quarter of the memory for decoded transfers, and a larger object takes
several passes. A crash in between again leaves only orphans.

The first install of a server process and the failure path of an install sweep the store in
the same way. They remove orphaned chunks, access records without a manifest and unfinished
access records. No other step deletes a chunk. Before a sweep removes anything it reads
every manifest to its end. A manifest that cannot be read, or whose sizes do not add up,
refuses the sweep and with it new installs, since its chunks could not be told from orphans.
Sweeps and evictions stream the list of objects and hold only one candidate for eviction.

`--source-store-bytes` defaults to 128 GiB and bounds the stored bytes of unique chunks
together with the manifests. Access records are not counted, and each is at most 64 KiB. Neither is the space that the
file system loses by rounding each chunk up to a block.
Eviction is first in, first out by install time. A hit does not refresh an object, since
that would turn each read into a write. Repeated `--source-pin` arguments name whole-file
digests that are never evicted, which also keeps every chunk they share. A pin does not
start a fetch. When no unpinned object is left to evict, the install removes its new chunks
and answers `507 source-quota`.

A read decodes one chunk at a time, holds it to its declared sizes and compares the digest
of the whole file with the pin before parsing. A damaged entry fails closed on every load
of that digest until the operator removes its manifest and access record, as the
[source manager guide](../../API.md#source-manager) describes. A `verify` and `repair`
command is [item 1812](../../ROADMAP-DETAILS.md#tier-3-big-bets).

The lock on the marker is shared for a hit and exclusive for an install, and it is never
held during a transfer. A slow origin delays only loads of the same digest and URL, which
wait for the running transfer and then use its result. Parsing and dataset publication
also happen outside the lock.

A server without a data directory keeps the store and the partial files in the root of the
target dataset. Its datasets then share neither.

### Reuse across URLs

Knowing a digest is not a right to its bytes. The access record of an object says which
catalog URLs may read it, with the members `format`, which is 1, `public` and `urls`. A
completed fetch sets `public` when the bytes arrived over HTTP or HTTPS, no credential was
sent and the source carries no restricted terms. Every other fetch, which is a
credentialed or restricted one or one from `file://` or `s3://`, adds the SHA-256 digest of
its exact URL to `urls`. A record keeps the newest 256 URLs.

A load reads a hit when the object is public or its own URL is listed. Otherwise it fetches
from its own URL, verifies the bytes and adds its binding to the stored object, which is
not stored twice. The location and credential checks run before the lookup. A missing or
damaged record grants nothing, and a record of an unknown format grants nothing and is left
unchanged. Withdrawing a file root or a bucket thus ends access to the cached copy, also
through an HTTP URL with the same digest. The same rule applies to equal digests within one
request. Reuse makes no claim that every mirror was contacted.

### Range protocol

A partial file is `.source-partials/<digest>-<SHA-256 of exact URL>.<class>.part`, and its
length is the progress. The class is `public` when the completed fetch would make the object
public, and `bound` otherwise. A load whose class has changed since the interruption starts
its own file, so a prefix fetched with a credential or under restricted terms is never
published as a public object. The old file stays idle until it is evicted or its class
returns. There are no sparse holes, saved hash states or separate offsets. Each
completed block of 512 KiB is synced before the next one is written. A retry hashes the
saved prefix again. A prefix that is already the whole verified file is installed without
contacting the origin. Any other prefix is cut back to its last block boundary, so a tail
that a power loss damaged is never extended. A prefix shorter than one block starts again.

HTTP starts with a GET or, after a saved prefix, a suffix request. With advertised byte
ranges and a known length, or a validated suffix, the loader keeps the first block and
requests the rest in parallel. S3 starts with the object's metadata. At most four 512 KiB
ranges are in flight. The loader reserves each buffer before its request, charges transport
frames and appends only complete ranges in order. Blocks behind a failed one are discarded.
Dropping the request drops its pending futures. A shutdown, a cancellation or the earlier
of the update and six-hour deadlines stops the transfer.

* Ranges carry `If-Range` with the strong entity tag of the first response, and S3 ranges
  carry `If-Match`. A changed entity tag or total restarts the transfer once. A second
  change ends it.
* A block that answers `429`, `500`, `502`, `503` or `504`, or whose connection breaks, is
  tried three times with a growing pause or the origin's `Retry-After`. A request for more
  than 60 seconds ends the load and keeps the prefix. The status of the first request is
  retried in the same way.
* An origin that ignores or refuses ranges gets one plain GET. Other S3 failures keep the
  prefix and end the load.
* A `Content-Encoding` other than `identity` on an HTTP response or an S3 object is refused
  by name before the body is read, because the pin covers the encoded file and not a transport coding.
* A `206` that does not describe exactly the requested interval ends the load.

The digest stays authoritative whatever the validators say. One transfer owns a partial
file at a time. `--source-partial-bytes` bounds the prefixes to 64 GiB by default and
evicts the oldest inactive ones. Raw bytes from the store, partials and transports count
toward the same 64 GiB request ceiling and any smaller upload limit. Request staging and
new chunks also need free disk space under the server reserve. A load may need room for
both the raw file and its chunks.

Whether four parallel ranges beat one stream on a fast link is unmeasured, and
[item 1815](../../ROADMAP-DETAILS.md#tier-3-big-bets) holds the comparison.

### Chunk sharing between releases

A measurement of three pairs of consecutive OBO releases set the chunk sizes. The
percentages are the bytes of the newer file whose chunks the older file already has. Each
column scales the minimum, average and maximum sizes together.

| Pair | 4 MiB average | 1 MiB | 256 KiB | 64 KiB |
|---|---|---|---|---|
| GO 2024-09-08 to 2024-11-03 | 0.0% | 0.0% | 3.7% | 40.1% |
| HP 2024-12-12 to 2025-01-16 | 0.0% | 16.8% | 46.1% | 76.8% |
| Mondo 2024-12-03 to 2025-01-07 | 0.0% | 1.8% | 4.1% | 28.6% |

Edits in these files are scattered, so almost every chunk of the 4 MiB backup profile holds
one. The store uses the 64 KiB profile. The gzip form of each pair shares nothing at any
size. The cost of small chunks is one file for about each 80 KiB of raw data, a manifest
line of about 80 bytes for each, and an eviction or a sweep that reads every manifest. The
install rate at this size is unmeasured and belongs to the timing in item 1815.

### Phase 3A acceptance

* One distribution is served and its origin is shut down. A second graph and dataset load
  the same digest, before and after a restart. The store holds one object, the graphs are
  correct and the manifests name their own URLs.
* A multi-chunk file round-trips. A second file with the same prefix stores only its new
  chunks, and evicting it leaves the first readable. A pinned object survives a `507` and
  keeps a chunk that it shared with an evicted one.
* Stopping an install after its chunks and stopping an eviction after its manifest each
  leave a readable store, and the next process removes the orphans.
* Edits in the middle of a file store only the chunks around them.
* A new process refuses to install beside a manifest with an inflated size, even when the
  store holds no chunks, and removes nothing.
* A truncated, swapped or missing chunk and a manifest whose sizes do not add up refuse the
  load without a head advance or a rewrite. The markers 1 and 3, a missing identifier and
  an unknown chunker or encoding refuse without changing any file.
* A restricted, credentialed source gives no hit to another URL with the same digest. A
  public source serves a second URL after its origin is gone. A cached local file is
  refused after its root is withdrawn, and through an HTTP URL.
* While one origin withholds its response, a hit and another URL load into another dataset.
  Two loads of the withheld distribution make one request.
* A complete prefix that a credentialed load saved is not resumed by a load without the
  credential. A reopened prefix counts toward the quota as soon as it is active.
* A redirecting origin sees one redirect for a transfer until its target expires. A change
  between ranges restarts once. A block that fails once with `503` succeeds without losing
  the prefix, and so does one failed S3 range. A zeroed tail resumes from the last boundary.
* The server refuses unsafe file roots at startup. A missing file, a wrong size and a wrong
  digest beneath a root give the same status, code and message. Sibling prefixes, encoded
  traversal and symbolic links at every depth are refused.
* Installs and reads work within 4 MiB of admitted memory. With less they answer `503` and
  return every credit.

## Phase 3B: permissions, monitoring, mirrors and accounting

Phase 3B consumes the 3A store. It adds one authorization decision that HTTP, CLI and MCP
share, scheduled checks, fetch and load tasks, immutable mirrors and storage accounting.

### Catalog grants

`source-grants.json` format 1 is a server file registered in `sparkles::formats`. It holds
a list of grants, each with three members:

| Member | Value |
|---|---|
| `subject` | `user:`, `oidc:`, `proxy:`, `cert:`, `token:`, `role:` or `group:` with a name, or `anonymous`. |
| `scope` | One resource id, an id prefix followed by `*`, or `*` for every resource. |
| `tier` | `read-only` or `read-write`. |

There are no deny rules. The tier of a principal for an id is the highest tier among the
grants that match both, and without a match it is hidden. Server administrators always
have read-write. A missing file means that only they see the catalog. A file of an unknown
format, or one that does not parse, hides the catalog from everyone else and is never
rewritten. Administrators keep read access and the route that replaces the file.

The server reads the file when it starts, and `PUT /$/source-grants` is the only change
while it runs. Token and OAuth scopes bound server permissions and the catalog belongs to the
server, so a token whose scopes do not hold every server permission has only the grants that
name the token itself.

| Tier | Contract |
|---|---|
| Hidden | The resource is absent from discovery, navigation, counts and task lists. Direct reads and writes answer exactly as for an id that does not exist. |
| Read-only | The caller lists and inspects the resource, its versions, mirrors, provenance, usage and stored bytes. A mutation answers `403` before any task or transfer starts. |
| Read-write | The caller also registers, edits, checks, fetches, pins, mirrors, loads and retires within the scope. Creating and replacing a dataset keep their own grants. |

One function returns the tier of a principal and an id. Licence gates and read-only server
mode restrict actions and never change the tier. Each visible record lists the actions that
the caller may take now, with these restrictions applied.

* The hidden answer is `404` with the body and code of an unknown id, on reads and writes.
  It is decided before any catalog lookup that could take a different time. Lists are
  filtered before pagination, totals and facets. Error text, task messages and storage
  figures never name a hidden resource.
* Creating a resource outside the caller's read-write scope answers one `403`, whether or
  not the id exists. A conflict is reported only inside the scope.
* A read-write principal may register HTTP and HTTPS distributions that need no
  credential. Registering a `file://`, `s3://` or credentialed distribution needs server
  administration, since those are read with the server's own authority. Restricted terms
  are accepted for the whole server, so acceptance also needs it.
* A record that names a dataset changes the vocabularies and licence checks of that
  dataset, so naming one needs write access to it. The refusal does not tell whether the
  dataset exists.
* A visible record leaves out its references to hidden resources and to datasets and graphs
  that the caller may not read, and writing the record back keeps them. The entity tag covers the
  whole record. An operation that expands a closure with a hidden member answers
  `409 hidden-dependency` without naming it.
* A load needs read-write on every source in its recipe and the existing grants of its
  target. A change to `source-grants.json` advances the same access generation as any other
  grant change. A task checks its caller when it starts, and `before_publish` checks again,
  so a revocation during a transfer ends the load without a commit.

A reader of a dataset may read a whole graph whose source is hidden from them, and the
licence obligations of that graph still apply to them. The NOTICE, the licence report and
the provenance of a dataset therefore name the resource id, version, licence and digest of a
source to every caller who may read the whole graph. They give no URL, upstream state,
title, consumer list or storage figure, which need the catalog tier. This is the only
exception to the hidden tier for sources. A grant for `query`, `gsp-r` or `gsp-rw` lets a
caller read whole graphs, and one for `info` alone does not. A catalog grant only adds to
it. A caller who sees the record of the dataset gets the obligations of every graph that its
dataset grants show it, also when they cover a single endpoint such as `query`.

Minting, `owl:imports` resolution and linked-data publishing keep the dataset grants of
Phase 2 and C32. They disclose a vocabulary only to a caller who may read the dataset graphs
that hold it.

### Routes

`/$/sources/{ds}/...` names a dataset, as it does since Phase 2. Actions on one resource are
below `/$/resources/{id}/`, so that a dataset name and a resource id never share a position.

| Route | Purpose |
|---|---|
| `GET /$/resources/{id}/usage` | Datasets, graphs, commits, versions and digests that use the resource. |
| `POST /$/resources/{id}/check` | Check upstream now. |
| `POST /$/resources/{id}/versions/{version}/fetch` | Fill the store from a pinned version. |
| `POST /$/resources/{id}/versions/{version}/mirror` | Promote a version to a mirror dataset. |
| `POST /$/resources/{id}/versions/{version}/retire` | Retire a version. |
| `GET` and `PUT /$/resources/{id}/schedule` | Read and set the check schedule. |
| `GET /$/sources/storage` | Store totals, for server administrators. |
| `GET` and `PUT /$/source-grants` | Read and replace the grants, for server administrators. |

`storage` is a reserved name in the position of a dataset, and dataset creation refuses it.
Usage lists only the datasets that the caller may read.

Checks, fetches, mirrors and loads with `async=true` answer `202` with a task handle. The
existing task interface reports the phase, which is connecting, transferring, verifying,
installing or publishing, together with the bytes received, the total when it is known, the
offset a transfer resumed from and the source's position in the recipe. `DELETE` on the
task cancels it through the same flag that ends the synchronous request, and a cancelled
load leaves no commit. A synchronous load stays available for scripts. A task is visible to
its creator and to server administrators.

### Checks and fetches

A check or a fetch belongs to the server and not to a dataset, while each
[C26 ledger](../C26-durable-jobs-and-delivery.md#outcome) lives in one dataset. Checks and
fetches are therefore idempotent server tasks. Their durable state is `source-state.json`
format 1, a server file registered in `sparkles::formats` and replaced atomically. It holds
for each source the validators, the time and result of the last check, the next due time,
the failure count, the schedule with its creator, and any proposal. A restart reads it and
continues with what is due. Repeating an interrupted check or fetch is harmless, because a
proposal is keyed by source and digest and a fetch resumes from its partial file. An
unknown format disables checks and schedules and is never rewritten. While the file cannot
be read, a new resource is refused with `503 source-state-unreadable`, because its identity
cannot be recorded and the file can come back with the state of an earlier resource with its
id.

* At most four checks run at once and at most one for each host. The shortest interval of
  a source is 15 minutes, and each due time carries jitter. Failures back off exponentially
  to one day and honour `Retry-After`.
* An HTTP check is a conditional GET that stops reading after the headers. An S3 check
  compares the object metadata, and a file check compares size and modification time.
  Validators are hints. A `304` changes only the check time. A stored validator is at most
  1 KiB of visible ASCII. Registry and DCAT documents are at most 16 MiB and are parsed as
  data.
* Every request goes through the outbound policy of Phase 3A. A credentialed check follows
  no redirect.
* When the validators change, the server fetches the file, records its digest and proposes
  one immutable version for it. A known digest proposes nothing. Automatic fetches obey a
  byte budget for each source and day and the limit of 1,000 versions.
* A proposal has no upstream pin, because its digest is whatever arrived. It records every
  redirect hop. Automatic promotion needs HTTPS on every hop unless the operator exempts
  the source.
* An upstream version string is used when it fits the version grammar. Otherwise the
  version is `auto-<date>-<first 8 hexadecimal digits of the digest>`.
* A stable URL can serve a new file while its registry document does not change, so a `304`
  for the document still checks the files of the entry.
* Only completed files count against the byte budget. Scheduled checks show in the state of
  the source and are not listed as tasks. A completed file is counted before the next one
  starts, whatever becomes of the check.
* A check records its result, and adds a version, only while the schedule and the resource
  are the ones it started with. Both are compared under the lock of the state file, and
  each replacement of the schedule counts as a change, also when the members come back. The
  state of a removed resource is not written again. A new resource gets a random identity
  in `source-state.json` right before the catalog is written, and the state of an earlier
  resource with its id goes in the same write. Checks compare that identity and not only
  the creation time, which can repeat after the clock was set back. It is internal, so the
  catalog file and the API do not show it. A failure counts as long as the watched entry
  and the resource are the same, so that the origin's `Retry-After` is kept.
* A schedule runs with the authority of its creator. Each run evaluates the creator's tier
  and does nothing when it is below read-write. The roles and the tier are evaluated again
  before the run adds a version.

### Mirrors and retirement

A mirror is a dataset whose graphs the new managed owner `OwnerKind::Mirror` protects under
item 81, with its own settings file and profile. Ordinary graph writes are refused. A build
that does not know the owner refuses writes to that dataset, as the `managed.json` rules
already require. Promotion publishes into one dataset, so it is a C26 durable job of that
dataset. It pins the digest, stages the graphs and publishes them in one commit with a
source manifest.

The current version of a mirror is the one named by the source manifest of the mirror's
head commit. `source-state.json` cannot commit together with a dataset, so it stores only
the proposal and never a pointer. A restart during promotion leaves either the old or the
new snapshot, and running the job again is idempotent. A failed check or promotion leaves
the previous snapshot available.

* `mirror.json` format 1 names the resource, the graph and the head commit when the graph
  became the mirror, and the managed registry holds its digest. A dataset mirrors one
  resource in one graph, which has to be empty before the first promotion. The current
  version is the one of the newest source manifest that names the graph after that commit,
  because the ledger commits after it. The graph itself does not tell, since a version can
  be empty. A mirror that holds a version, also an empty one, keeps its resource and graph.
* The job kind `source-mirror` is reserved for the route and its worker. The commit of the
  graph and the end of the run are two commits. The first is fenced by the run's lease, which
  a promotion renews during a long transfer and checks before it publishes. A run that is
  claimed again finds its own commit and ends without another one.
* The newest request decides, so it cancels the unfinished runs for other files, also when
  the mirror already holds its version. It finds them in one scan in the order of
  submission, so a run that a worker claims meanwhile is not missed. A run stores a digest
  of the files that the version named, since a removed version can come back with others.
  An unchanged answer and the commit both need the same files. A run stores its requester,
  whose roles and grants on the source and the dataset are resolved when it executes and
  again when it publishes. Only identities that the server can resolve without a credential
  can request one.
* A promotion is transactional and holds the parsed version in memory, because a bulk
  rebuild carries no managed-write capability.

Retiring a version hides it from new loads and keeps its record and provenance. The
retained digest stays pinned until no mirror, binding or schedule depends on it. The API
and the UI call this action retiring a version, because withdrawing a source already means
removing its data from a dataset.

A catalog with a retired version has format 4. A reload repeats an earlier load and stays
allowed. The digests that mirrors and retired versions pin are computed from the bindings
under the exclusive lock of the store when an installation has to evict, and nothing is
stored. Retiring a version and writing a schedule hold the shared lock, so an eviction sees
their pins. A promotion and a fetch name their digests in memory until they end, and a
reload names those of retired versions. When the provenance of a dataset is not known, every
retired version keeps its files.

### Accounting

* Logical bytes are the raw size of a file for each binding of a graph to it. The stored
  bytes of a digest are the sum of the stored sizes of its chunks. They are counted in full
  for each digest, whatever it shares.
* Store totals, savings from shared chunks, reclaimable bytes and partial files are shown to
  server administrators only. Other callers see the stored bytes of each visible digest and
  the logical bytes of each visible binding. No figure they see changes when a hidden object
  is added or removed.
* The store total equals the bytes on disk below `chunks/` and the object manifests. Pinned
  bytes are the unique chunks that pinned objects reach.
* Usage is rebuilt from verified manifests and current bindings after a restart, and equals
  the usage before it.
* The figures are computed for each request and nothing is stored. A binding is a graph whose
  newest source manifest names the resource, when the graph still holds triples. The stored
  bytes of a digest are shown only when one of the resource's URLs may read the object, so
  that a credentialed copy which another URL fetched stays unknown.

### Phase 3B acceptance

* A table-driven test runs every catalog and source route and every MCP tool at each tier.
  Hidden answers are byte-identical to those of an unknown id. Creation does not
  distinguish a hidden id from a free one. A revocation during a transfer ends it without a
  commit. An unknown grants format hides the catalog and leaves the file unchanged. A graph
  reader gets the NOTICE of a hidden source and no URL.
* The accounting rules hold for two bindings of one digest, for shared chunks, for pins and
  across a restart. A hidden source that shares chunks changes no visible figure.
* Checks replay a PURL redirect, a `304`, a changed DCAT record, an S3 change, a timeout
  and a `429` with `Retry-After`. They propose one version for each digest. A restart
  during a fetch resumes from the partial file. A redirect to a private address is refused.
  An unknown state format disables checks and changes no file.
* A cancelled load task leaves no commit, and a second one reports the offset it resumed
  from.
* A restart during promotion leaves the old or the new snapshot. An ordinary write to a
  mirror graph is refused, and the previous build refuses the dataset. Retirement keeps the
  provenance and releases the pin after the last dependency.
* OpenAPI, the generated clients and the API compatibility check cover the new routes.

The phase lands as four lanes in this order, which are grants and routes, accounting,
checks and tasks, and mirrors.

## Phase 3C: first-class dataset and source management

Phase 3C consumes the capabilities, tasks and accounting of Phase 3B. It adds a top-level
Datasets and Sources view with the stable pages `/sources`, `/sources/{id}` and
`/sources/{id}/versions/{version}` and a Sources tab on each dataset page. `/admin/sources`
redirects there.

* The UI is a static application whose server answers every page with `index.html`, so a
  hidden page cannot answer `404` itself. The capability probe answers `404` instead.
  Navigation then omits the entry, and a direct link renders the same not-found view as an
  unknown page without sending any request about the source.
* `/sources/` has no static child pages, because `storage` and `new` are valid resource ids.
  Store totals extend the existing `/admin/storage` page, and registration is a dialog.
* Controls come from the action list of each record and never from a role name. A reader
  sees no mutating control, and a request that is forced anyway answers `403`.
* A record shows the licence, provenance, upstream state, last check, logical and stored
  bytes, pin state and tasks. Dataset graphs link to their source versions and sources link
  to the datasets that use them.
* Fetches and loads run as tasks. The page shows the received and total bytes, the offset a
  transfer resumed from and the verifying and installing states, and offers cancel and
  retry.
* The action on a catalog version is called "Retire version". "Withdraw" keeps its meaning
  of removing a source's data from a dataset.
* The UI never asks for provider secrets. Only server administrators see whether a source
  has a credential file.
* A capability refresh after a grant change clears the cached records of sources that are
  no longer visible and stops their polls.

The workflows cover registration for the schemes that the caller may register, metadata
preview, update checks, mirror and pin management, loads into a new or existing dataset,
graph assignment, replacement confirmation and retirement with the affected consumers. They
handle stale versions and the `403`, `404`, `409` and `507` answers.

Acceptance opens each direct link and the redirect at every tier. The network log of a
hidden principal shows no request about a source beyond the capability probe. After a
revocation no stale detail remains and no poll runs. A withheld origin shows progress, a
cancel leaves no commit and a retry shows the resumed offset. A writer registers a source,
loads two datasets, refreshes a mirror and retires a version, with one stored figure and
two logical ones. Keyboard navigation passes. The client checks and the UI suite run
against the Phase 3B contract.

## Phase 3D: built-in registries and trust on first use

Phase 3D reads public registries through adapters and lets a person pin a file that its
registry does not pin.

* The registries are the server-wide settings kind `registries`, whose defaults are the
  built-in entries. An override of `endpoint` names a mirror, and clearing it restores the
  public address. The layers and locks are those of [C19](../C19-layered-settings.md).
* An adapter turns one page of a registry's answer into candidates. It receives a reader and
  opens no connection itself, so every request follows the outbound policy, and the tests
  replace the reader with recorded documents.
* The bundled registry `core` holds the metadata of W3C and core vocabularies with pinned
  digests, and never their data. A build adds entries only with digests that two separate
  downloads confirmed. An address that carries a commit or a date is preferred, because a
  publisher can change a file in place, and a load then refuses the changed file.
* A candidate lists all files of its entry or none. An entry with more distinct files than a
  version takes reports only their number, because a shortened list would load as if it were
  the whole entry.
* The documents of one page keep their memory credit until they have been read, and share one
  budget. A page that does not fit is refused as a whole and never answered with entries that
  lack their files.
* Only a SHA-256 digest becomes a pin. Other sums that a registry publishes are shown for
  information.
* A pin on first use is always a request of a person with a read-write grant. Recipes,
  bundles and schedules refuse a file without a digest. The request adds a digest where none
  was and never replaces one, so the rule that a version does not change gets this single
  exception. Every hop must use TLS, since nothing else vouches for the bytes.
* A pin closes its cancellation under the catalog lock, right before the write. A cancelled
  pin therefore changes nothing, also when it waited for another write of the catalog.
* The offline switch refuses requests and not files. The URL, credential and grant checks of a
  load come first, then the lookup in the source store, and the switch is read only for a
  file that has to be transferred.
* The credential of a registry belongs to its exact endpoint and is never sent to another
  origin that an answer names.

## Dependencies

* The policy and plumbing stage of [item 453](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation), items 480 to 483, lands first, so that
  catalog surfaces call one request builder and one execution policy.
* Item 339 supplies durable jobs for fetching and update monitoring, item 61 the storage
  backends and item 81 the managed graphs that mirrors use.

## Acceptance gates

* A dataset built from the catalog records the source versions behind each graph, and
  reload from sources reproduces it.
* A fetch verifies its digest, resumes after interruption and goes through the outbound
  policy.
* Licence gates warn by default and refuse only under explicit operator policy.

## Non-goals

* A vocabulary shared across datasets. Sharing one vocabulary would couple the
  lifecycles of datasets, force renumbering, leak which terms exist and widen the reach of
  a format change.
* Federation between servers. Vocabularies are per server and would be replicated with
  high availability if that lands.

## Design constraints

Each source records an SPDX identifier or a LicenseRef, and an unknown licence
means no redistribution. Licences fall into four classes, which are open, attribution,
share-alike and restricted. The catalog ships recipes and never data. A restricted source
needs recorded administrator acceptance and the administrator's own credentials.
Obligations propagate per graph through imports with a generated NOTICE. Gates apply only
from explicit operator policy and warn by default. Publication and export are allowed only
for redistributable data, and restricted sources are shared as recipes only.

## Provenance

This design derives from Sparkles' existing specs and code. Its phases also draw on the published papers, standards and public documentation of these sources: DVC, DBpedia Databus, Hugging Face Hub, qlever-control, Databus, CKAN, OBO Foundry, LOV, GraphDB server files, Kaggle, Virtuoso load list, Qleverfile MULTI_INPUT_JSON, ODK import refresh, QLever Qleverfiles, TopBraid EDG, VocBench, OBO idranges, EDG, WebProtégé forms, OLS, OntoPortal, MLCommons Croissant, Databus linksets, SSSOM, prefix.cc, Bioregistry, OBO conventions, SPDX, TopBraid EDG includes and LOD Laundromat. No code from another project is copied.

Phase 1 was written from the W3C Recommendations DCAT 3 (Data Catalog Vocabulary,
Version 3), PROV-O and the VoID Vocabulary, the VANN vocabulary for annotating
vocabulary descriptions, and the SPDX specification's License Expression syntax, License
List identifiers and checksum terms. The licence table classifies SPDX License List
identifiers by the terms of their licence texts. No Fluree source or documentation was
used, and no code from another project is copied.

The Phase 2 harvesters use the published OBO Foundry and Bioregistry registry exports,
LOV vocabulary API, CKAN Action API, Databus data-download guide, DCAT 3 and Qleverfile
settings documentation. The curated records link their publisher sources.

The Phase 3D adapters use the public API documentation of LOV, the Databus, Zenodo,
Dataverse, OLS4, OntoPortal, the Hugging Face Hub and the GitHub contents API.

## Outcome

The [surveillance replay](../../benchmarks/recovery/README.md#application-replays)
checks a credentialed range retry, manifest retention through compaction and
restart, and licence refusals in search and OLS4. It proposes a new import lock
and checks the separate review and merge receipt for the case definition.

[Catalog model and vocabulary policies](#phase-1-catalog-model-licences-and-vocabularies)
and [verified source loads](#phase-2-verified-source-loads-and-vocabulary-policies)
are available. The web UI manages the catalog as [Phase 3C](#phase-3c-first-class-dataset-and-source-management) describes. The [X18 compose path](../X18-fragment-composition/README.md)
remains planned.
Phase 2 verifies and resumes pinned HTTP and HTTPS distributions, including
operator-authenticated ingestion. Graph provenance survives pruning, backup,
restore and snapshot cloning. Standalone branch restores retain inherited
restrictions. Historical memory snapshots with evicted bindings fail closed
under enforcement. Search and OLS4 discovery check redistribution
against authorized matches and hierarchy data. Vocabulary lock proposals record
the closure diff and licence gates on a review branch. The
[source manager API](../../API.md#source-manager) describes the credential file,
resume behavior and review workflow.

Phase 3A adds the local source store, quota and pin controls, parallel
resumable HTTP and S3 ranges and allowlisted Unix file imports. The store has format 2,
which cuts files into shared zstd chunks and records which URLs may reuse an object. The
loader reuses the backup S3 client. The FastCDC code moved from the backup crate to
`sparkles::chunking` without a change to the backup cut points. A registry in the server process
gives each partial file one owner, since a data directory belongs to one process. The
Phase 2 manifest and catalog formats are unchanged. Chunks of 64 KiB on average share
29% to 77% of the bytes of the [measured releases](#chunk-sharing-between-releases). The
parallel ranges are not timed against one stream.
Phase 3D adds the built-in registries, the bundled vocabulary metadata, pins on first use
and the size probe. The adapters are in `resources/harvest/adapters.rs`, the settings kind in
`resources/harvest/registry.rs` and the pin in `resources/load/pin.rs`. The catalog formats
are unchanged, since a pinned distribution already had these members.
Fragment composition follows item 455. Cross-dataset term usage and the full deprecation lifecycle remain under item 458 and its dependencies.

The server keeps the catalog in `resources.json`, which `sparkles::formats`
registers as a server settings file. Basic records use format 1, version IRI or
snapshot fields use format 2, IRI policies use format 3, and retired versions use format 4. The code is `crates/sparkles-runtime/src/resources`.
The model, the licences, the propagation of obligations, the NOTICE, the DCAT
description, the vocabulary header read and the prefix install follow the plan above.
The header read runs through `CallerContext::read_options`, so it meets the server's
query timeout and budgets. The install writes through the prefixes settings kind. The
administrative routes read the file under one lock and parse at most 16 MiB per
request. Export checks on Unix reuse one parsed catalog while the file's identity
and timestamps match, so they also pick up operator edits. Commit catalogs index the
sequence numbers of retained merges, cherry-picks and reverts in memory, adding one
sequence number per break. Replays are found through the merge records the store
already keeps in memory.

A version of a dataset resource can record its graphs and their sources by hand.
Phase 2 can also load that record as a recipe and record its provenance automatically.
Item 525 applies the licence verdict to dumps, downloads, repository backup creation,
Git export and linked-data documents. The Croissant
export is item 526.

Phase 3B adds the catalog grants. `resources::grants` holds the one decision that HTTP, MCP
and the loader share, and `Resources::acting` applies it to every write. The CLI calls the
HTTP routes. A caller without a grant gets `404` from the two list routes, which serves
clients as the capability probe.

`GET /$/resources/{id}/usage` and `GET /$/sources/storage` report the
[accounting](#accounting). The first walks the source manifests of the datasets that the
caller may read, and the second reads every object manifest under the store's shared lock.

`resources::monitor` holds the [checks](#checks-and-fetches) and their schedules, and
`resources::mirror` the [promotions](#mirrors-and-retirement). A one-second tick starts due
checks and continues promotions that an earlier server left. Loads, checks, fetches and
promotions share one task type, whose progress and cancellation the web UI displays. Item
[1816](../../ROADMAP-DETAILS.md#tier-3-big-bets) covers promotions beyond the memory of a
transaction and the release of a mirror graph.

Phase 3C adds the Sources pages, the Sources tab of a dataset and the source store panel of
`/admin/storage`. `lib/source-catalog.svelte.ts` holds the capability probe and everything
read beside it, so an answer of `404` drops the records and aborts the reads together. The
probe repeats every minute, and also when a request finds a source missing or refused.
Navigation, routes and controls follow that one state and the `access.actions` of each
record. A dialog closes when its action is lost, and each request checks the action again
as it is sent. A change of the grants also discards the manifest on screen and reads it
again, since the server leaves hidden sources out of it. Installing a bundle and retrying it
take the load grant on every pinned import, as the server's expansion of the bundle does. The
version page reads the import lock for this, since a record leaves out hidden imports and the
lock is refused when there are any. A change of the grants reads the lock again, and so does
each start and retry of an install, since a version can be added again with other imports. A load task
names only the source that it transfers now, so a tab that did not start a load offers its
cancellation to administrators only.
The dataset tab offers a withdrawal and its draft branch only after the usage of every
visible source has been read in full. Each write of a withdrawal checks the access again
after the read of the head, and the confirmed one also checks the consent. The consent
belongs to the confirmed caller who gave it. A loss of access, a new read of the caller or a
change of caller takes it back, and a later grant does not restore it. A comparison on a
draft branch stops in the same cases. Its draft branch remains, and the dialog names it
only to the caller who ran the comparison, also after that caller lost the access. The task feed
of the shell polls source tasks, and a retry starts the same operation again, which resumes from the partial file.

A load reviews the plan of the server first and names the graphs that hold data. A load that
replaces one asks for a confirmation and sends `If-Match` with the reviewed head, so its task
fails without a commit when the dataset changed since then. A retry sends the same tag. A
general catalog load into new graphs sends no tag, so an unrelated commit does not end it.
Registry harvest installs always bind `If-Match` to the reviewed revision of an existing
dataset or to the initial `main` revision of a newly created dataset, retain that tag across
retries and revalidate live distributions on every attempt. Promotion, retirement, version
removal and deletion list the affected graphs. The manifest reader, the reload and the
withdrawal preview of the earlier administration page moved to the Sources tab.

A version named `.` or `..` has no address of its own in a browser, which resolves the
segment and its escapes away. Its page uses the segment `~.` or `~..`, and the controls whose
routes would name it are absent. Item [1818](../../ROADMAP-DETAILS.md#tier-3-big-bets) covers
such versions.

The usage route reports one resource, so the dataset tab reads the usage of every visible
resource, four at a time. The state file keeps the last check of a source and no earlier
ones, which is all that its page shows. Item [1817](../../ROADMAP-DETAILS.md#tier-3-big-bets) covers both.
A mock of the Phase 3B routes answers the browser tests, and no browser test drives a
transfer of a real server.

The catalog is per server, as the non-goals require. A vocabulary resource names the
dataset graphs that hold the vocabulary, and each dataset keeps its own term dictionary.
An ontology read of that dataset resolves an `owl:imports` of one of the resource's
namespaces to those graphs, as U12's
[import resolution](../U12-ontology-workbench/SPEC.md#import-resolution) describes.
A dictionary shared across datasets is not adopted, because it would couple the
lifecycles of the datasets, force renumbering when one changes, reveal through shared
ids which terms another dataset holds and widen the reach of every change to its format.

Unit tests cover the licence expressions and table, the class order, the model's checks,
references, propagation, the NOTICE, the DCAT description and the file format. Router
tests cover every route, the entity tags, the read-only refusal, an unreadable file on
every route, both licence policies, acceptance, the header read and the install with and
without conflicts.
