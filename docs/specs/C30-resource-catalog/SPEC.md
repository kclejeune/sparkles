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

Every `/$/resources` route needs server `admin`, except the install route, which needs
`admin` on its dataset. Writes answer `403 server-read-only` on a read-only server. A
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
The server resolves every URL and SHA-256 pin before loading. A pin identifies
the raw distribution, including any upstream compression. The URL still determines
the parser base, filename, provenance and credential scope. Equal bytes can serve
different URLs, graphs and datasets. Reuse makes no claim that every mirror was
contacted. The load rechecks terms, target permissions and the operator's source
policy even when a local copy exists.

### Source boundaries

HTTP and HTTPS use the outbound client on every request, including bounded ranges,
suffix retries and redirects from public OBO Foundry PURLs. Credentialed HTTP
keeps the Phase 2 exact-URL bearer policy. S3 reads use the backup backend's
`object_store` client, default AWS credential provider and outbound resolver. The
operator enables each bucket with `--source-s3-bucket` in builds with backup support.
A catalog entry supplies only the bucket and key. It cannot select a service endpoint,
credential provider or signing parameters. S3 failures omit provider diagnostics.

On Unix each `--source-file-root` supplies a canonical absolute directory.
The default list of roots and buckets is empty. A file URL must have an empty
authority and an absolute path beneath a root at a component boundary. File and
S3 paths are checked before URL normalization. Decode each segment once and refuse
empty or dot components, encoded separators, NUL, backslashes, queries and fragments.
Refuse URL user information. Open local files from the filesystem root one component
at a time with directory descriptors and no symlink following, including the
configured root. Only a regular file can supply bytes. Other platforms refuse file
sources. Operators keep credentials and the data directory outside import roots.

### Storage and recovery

The server data directory owns a private `.source-store`. The ASCII marker
`FORMAT` contains `sparkles-source-store 1` followed by LF. Initialization publishes
the synced marker and its directory together. A missing marker in an existing
store, a malformed marker or an unknown version refuses the load before any
entry is used or replaced. The catalog and datasets remain readable. A file named
`<lowercase raw SHA-256>.zst` contains a checksummed zstd frame with at most a
1 MiB window. This local cache is separate from dataset backups. S3 is an upstream
source in this phase.

The loader takes an exclusive lock on the marker for each distribution. It checks
for a hit under that lock, streams decompression into private request staging
and verifies size and digest before parsing. Corrupt entries fail closed. On a
miss it verifies the entire raw file, streams compression to a private temporary
file, syncs it, installs it without overwriting another entry and syncs the store
directory. A crash before publication leaves no visible incomplete blob. Startup
clears abandoned staging. A complete saved raw prefix can finish installation
without contacting the origin. The lock serializes independent fills and cache
reads, including eviction. Parsing and dataset publication happen outside it.

`--source-store-bytes` defaults to 128 GiB of installed compressed payloads.
On admission evict the oldest modification times first, breaking ties by path.
Repeated `--source-pin` arguments protect raw digests. A pin prevents eviction
and does not initiate a fetch. Insufficient unpinned space refuses admission with
507. `--source-partial-bytes` separately bounds raw partials to 64 GiB by default,
evicting older inactive transfers as needed. Request-private staging and the
temporary compressed copy also require free disk space under the server reserve.
A load may need both raw and compressed space while installing a distribution.

### Range protocol

Format 1 retains the Phase 2 raw prefix layout
`.source-partials/<digest>-<SHA-256 of exact URL>.part`. File length is progress.
There are no sparse holes, saved hash states or separately committed offsets.
A retry reads and hashes the prefix again. HTTP starts with a GET or a suffix
request. With advertised byte ranges and a known length, or a validated suffix,
the loader saves the first block and requests the rest in parallel. S3 uses
the pinned length or object metadata. At most four 512 KiB ranges are in flight.
The loader reserves each buffer before issuing its request, charges transport
frames and appends only complete ranges in order, syncing each completed block.
Later blocks waiting behind a failed block are discarded. Dropping the request
drops pending futures. A shutdown, cancellation or the earlier of the update and
six-hour deadlines stops progress.

A 206 must describe exactly the requested interval and total. HTTP origins that
ignore ranges return a full body, which replaces any prefix. An unsupported
range transfer falls back to a single GET. Changed bytes, wrong sizes and malformed
ranges cannot publish a dataset. The digest is authoritative across retries.
Raw bytes from cache, partials and transports count toward the same 64 GiB
request ceiling and any smaller upload limit.

### Phase 3A acceptance

* Serve one distribution and shut down its origin. Load a second graph and dataset
  with the same digest, reopen and reload. Verify one compressed object, correct
  graph contents and distinct manifest URLs.
* Withhold two bounded HTTP responses until both requests arrive. Truncate the
  second, reopen the partial and require the next request to start after the
  first completed range. Check full-body fallback, malformed ranges, changed
  suffixes, credential scoping, deadline expiry and cancellation without a commit.
* Round-trip a compressible multi-block file. Truncate its frame, substitute a
  different digest and replace the marker with version 2 in separate trials.
  Require refusal without a head advance or silent replacement. Fill the quota,
  prove pins survive a 507 and prove an unpinned entry can be evicted.
* Load a regular file. Refuse sibling prefixes, encoded traversal, symlinks at the
  root, intermediate and final components, and disabling access on a cache hit.
  Exercise the S3 range path against a local object store with a saved prefix.
  With insufficient memory expect 503 and all credits returned.

## Phase 3B: permissions, monitoring, mirrors and accounting

Phase 3B consumes the 3A store and adds a single server-side authorization
decision shared by HTTP, CLI and MCP. The effective tier is the intersection of
catalog grants, dataset and whole-graph visibility, licence gates and server
read-only mode. Existing server administrators retain full access on writable
servers. New principals default to hidden.

| Tier | Contract |
|---|---|
| Hidden | Omit discovery, navigation, counts and jobs. Direct reads and writes return 404 without revealing existence. |
| Read-only | List and inspect authorized sources, datasets, mirrors, provenance, usage and storage. Mutations return 403 before any job or transfer. |
| Read-write | Also register, edit, poll, fetch, pin, mirror, load, create datasets and withdraw within the caller's scope. Dataset creation and replacement retain their own grants. |

Expose capabilities and allowed actions with each visible record. Filter before
pagination and aggregation. Never reveal a hidden reference through totals, error
details, shared-object savings, identifiers or job messages. Reauthorize at job
start and before publication. Withdrawal hides a version from new loads, preserves
retained provenance and releases its storage pin only after the last dependency.

Use C26 durable jobs for on-demand and scheduled checks. Under the Phase 3A
transport policy resolve public PURLs and DCAT distributions, send conditional
HTTP requests with ETag and Last-Modified and compare S3 object metadata or
local file identity. Treat validators as hints. A 304 updates the check time only.
A change proposes a new immutable version with verified bytes and digest.
Deduplicate retries by source, version and digest. Only an explicit mirror policy
may promote it automatically. Stage a protected snapshot under the mirror owner,
pin the blob and advance the current pointer atomically. Ordinary graph writes
must fail under item 81. A failed check or interrupted promotion leaves the
previous snapshot available.

Add `GET /$/sources/{id}/usage`, `GET /$/sources/storage` and per-source
`POST` actions for `check`, `fetch`, `mirror` and `withdraw`. Return job handles
for long operations. Join verified manifests and current bindings to report
dataset, graph, commit, source version and digest. Report logical raw bytes per
binding and physical compressed bytes once per visible digest. Separate partials,
pinned bytes and reclaimable bytes. Keep monitor validators, schedules, mirror
pointers and pin ownership in an atomically replaced `source-state.json` format 1.
Use a separately versioned format 1 for catalog grants. Unknown formats disable
dependent actions and access without rewriting files or widening grants. Rebuild
usage from durable records on restart.

Acceptance exercises every tier on every route and tool, mixed visibility,
revocation while a job runs, a read-only server and two datasets sharing one
digest. Check one physical charge and two logical bindings. Replay a PURL redirect,
304, changed DCAT record, S3 change, timeout and restart during promotion.
Assert one new version per digest, unchanged old snapshots, refused ordinary
writes and safe withdrawal. Unknown state and grant formats must fail closed.
Update OpenAPI and generated clients with API compatibility checks.

## Phase 3C: first-class dataset and source management

Phase 3C consumes the 3B capabilities and accounting API. Add a top-level
Datasets and Sources view with stable dataset, source, version and mirror URLs.
Preserve `/admin/sources` as an authorized redirect. Link dataset graphs to their
source versions and sources back to consuming datasets. Show licence, provenance,
upstream status, last check, logical and compressed bytes, pin state and job
progress. Hidden principals receive no navigation or data. Read-only principals
can inspect these records. Read-write principals see only permitted actions.

Support registration for all four schemes, metadata preview, update checks,
mirror and pin management, load into a new or existing dataset, graph assignment,
replacement confirmation and withdrawal with affected consumers. Show cancellation,
retry and stale-version conflicts. Never collect provider secrets. Refresh
capabilities on grant changes and clear stale data after revocation.

Acceptance runs UI and browser tests for all three tiers, direct links and the
legacy redirect. Assert no hidden requests or stale details after revocation,
no mutation controls for readers, and a writer workflow from registration through
two dataset loads, mirror refresh and withdrawal. Verify one physical storage
charge, graph provenance links, keyboard navigation, cancellation, 403, 404,
409 and 507 states. Run the client checks and UI suite against the 3B contract.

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

## Outcome

The [surveillance replay](../../benchmarks/recovery/README.md#application-replays)
checks a credentialed range retry, manifest retention through compaction and
restart, and licence refusals in search and OLS4. It proposes a new import lock
and checks the separate review and merge receipt for the case definition.

[Catalog model and vocabulary policies](#phase-1-catalog-model-licences-and-vocabularies)
and [verified source loads](#phase-2-verified-source-loads-and-vocabulary-policies)
are available. [Item 458](../../ROADMAP-DETAILS.md#tier-3-big-bets) keeps mirrors, monitoring, permissions and the management UI open. The [X18 compose path](../X18-fragment-composition/README.md)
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

Phase 3A adds the local versioned zstd store, quota and pin controls, parallel
resumable HTTP and S3 ranges and allowlisted Unix file imports. The loader
reuses the backup S3 client. The Phase 2 manifest and catalog formats are unchanged.
Automated updates, immutable mirrors and fragment composition follow items 339,
81 and 455. Storage accounting, cross-dataset
term usage and the full deprecation lifecycle remain under item 458 and its dependencies.

The server keeps the catalog in `resources.json`, which `sparkles::formats`
registers as a server settings file. Basic records use format 1, version IRI or
snapshot fields use format 2, and IRI policies use format 3. The code is `crates/sparkles-runtime/src/resources`.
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
export is item 526. Only server administrators read the catalog, and a filtered read
for dataset administrators belongs to the dataset manager phase.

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
