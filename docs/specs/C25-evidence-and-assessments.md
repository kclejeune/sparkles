# C25: Evidence, claims and assessments

> **Status:** implemented in part (Phase 1 resources and local Phase 2 preparation)
>
> **Phases:** Phase 1 supplies versioned vocabulary, shapes, source and claim fixtures,
> compatibility views and competency queries. Phase 2 adds authenticated typed writes,
> retained-reference resolution, protected metadata, review decisions, accepted projections
> and reversible identity decisions. Phase 3 integrates recall, ingestion, reports and
> dependency maintenance.
>
> **User docs:** [Evidence profile](../ai/graphrag-and-ingestion.md#evidence-profile) and
> [resource usage](../../crates/sparkles/resources/evidence/v1/README.md).
>
> The [Outcome](#outcome) section records the delivered scope.

This specification defines roadmap item 81. It builds on the cited writes and source
records of [C17](C17-agent-memory.md) and [C18](C18-natural-language-questions-and-ingest/README.md),
RDF 1.2 triple terms, PROV-O, Web Annotation and SHACL. It reuses ordinary RDF graphs and
the existing transaction, preview, history and access-control machinery.

## 1. Goals and boundaries

A graph can contain a source's statement without accepting that statement as knowledge.
It can retain conflicting statements, several occurrences of the same statement and a
decision made from them. Those distinctions let applications answer what supports a
conclusion, which sources disagree and what needs review after a correction.

The shared profile must support documents, imported observations, notes, hypotheses,
preferences, decisions, tasks and instruction documents without making their meanings
interchangeable. A review records a person's decision under a policy. It is not proof
that the reviewed claim is true. A confidence value describes an evaluation and is not
permission to assert a proposition or execute retrieved content.

This feature supplies a reusable data contract and guarded operations. It does not
define domain ontologies, a universal confidence score, probabilistic reasoning or
automatic identity resolution. Probabilistic reasoning through external engines, as
integration only, is outside the design of this profile, and [ROADMAP](../ROADMAP.md)
item 463 plans it under [F28](F28-ml-and-probabilistic-integration/README.md).
[F22](F22-analysis-lifecycle.md) owns support-set logic,
analysis scheduling and dependent-result freshness. [C27](C27-valid-time-profiles.md)
owns valid-time intervals and temporal selection. [F13](F13-incremental-views-and-provenance.md)
and [F18](F18-explanations-and-entailment-diffs.md) own exact engine derivations and their
visibility. This profile can be used before those later phases ship.

## 2. Vocabulary and identity

The new namespace is `ev: <urn:x-sparkles:evidence:>`. Existing `mem:` and `spk:` terms
keep their current meanings. Profile version 1 is a version of this contract, not a
change to the RDF storage format. Classes specialize PROV-O entities or activities
where those meanings apply. No class membership grants access or execution authority.

| Term | Meaning |
|---|---|
| `ev:Source` | The continuing identity of an external or local source. A mutable URL is a locator, not its revision identity. |
| `ev:SourceRevision` | One immutable observed version of a source, identified by its source key, upstream version when present and content digest. |
| `ev:Rendition` | A byte or text representation of one revision, such as extracted text or a translation. It records its conversion activity and digest. |
| `ev:Passage` | A selected part of a rendition. Its selector and quoted text are checked against that rendition. |
| `ev:Claim` | One occurrence of a proposition attributed to an author or source. Two sources stating the same proposition have different claim identities. |
| `ev:EvidenceRef` | A durable reference to a source passage, structured field or exact stored fact at a recorded view. It does not assert that the referenced statement is true. |
| `ev:EvidenceLink` | A qualified relation from an evidence reference to a claim or assessment, with a relation type, author and activity. |
| `ev:Assessment` | An immutable qualified evaluation with a conclusion, evaluator, method and evidence links. It may evaluate a claim without endorsing its proposition. |
| `ev:ReviewDecision` | An immutable decision about an exact target revision under a named policy. A later decision can supersede it. |
| `ev:IdentityProposal` | A proposed correspondence or separation between identifiers or entities, with evidence and review decisions. |
| `ev:Note`, `ev:Decision`, `ev:Task` | Distinct kinds of authored record. Evidence, rationale and work dependencies have separate relations. |

An imported instruction document retains `mem:Instructions`. Its passages and extracted
claims remain data. A task can describe work, and a decision can recommend an action,
without either being a runnable job. Only the configured operations of
[C26](C26-durable-jobs-and-delivery.md) may turn an authorized request into execution.

Each source revision, rendition, claim, assessment, decision, proposal and evidence link
has an IRI. New records use UUID IRIs. Idempotent imports derive their record identities
from the dataset UUID, importer identity, source revision key and occurrence key, using
the existing deterministic minting mechanism. Equal proposition text alone never merges
claim identities. Two records with equal IDs and unequal immutable content are a conflict.

### 2.1 Claims and qualified relations

A claim has exactly one `rdf:reifies` triple term and one `ev:claimKind`. The kinds are
`ev:Reported`, `ev:Observation`, `ev:Hypothesis` and `ev:Preference`. A claim's
`ev:polarity` is `ev:Positive`, `ev:Negative` or `ev:Uncertain`. Negative polarity means
that a source denies the proposition. It does not add a logical negation rule to RDF.
Uncertain polarity means the source does not commit to either position.

The claim identifies its source revision through `prov:wasDerivedFrom`, its creation
activity through `prov:wasGeneratedBy` and its attributed author through
`prov:wasAttributedTo`. Its scope records the release, configuration or other context
that limits the proposition. Domain vocabularies supply those scope predicates. A
profile cannot erase the scope merely to match two propositions syntactically.

An evidence link has exactly one `ev:target`, one `ev:evidence` reference and one
`ev:relation`. Relations are `ev:Supports`, `ev:Contradicts` and `ev:Mentions`. The
relation is a qualified judgment by its author. A citation that mentions a product is
not automatically supporting evidence of a vulnerability. `prov:wasDerivedFrom`
describes derivation history. It does not imply support, corroboration or endorsement.
`ev:rationaleFor` connects an authored record to a decision, while `ev:dependsOnTask`
connects work items. Neither is an alias for an evidence link.

An assessment has an exact target through `ev:target`, an `ev:conclusion` RDF term or
domain result IRI, `ev:method` and `prov:wasAttributedTo`. Method version, configuration
digest and evaluation time are recorded. [F22](F22-analysis-lifecycle.md) specializes
this class for automated analysis runs and owns their changing current-result pointer.
Editing an assessment creates a successor with `prov:wasRevisionOf` rather than changing
its evidence or conclusion in place.

### 2.2 Sources, independence and confidence

A source revision names its stable source using `prov:specializationOf`. A rendition
uses `prov:wasDerivedFrom` for the revision and records its media type, language and
conversion activity. Translation is a new rendition. It cannot replace the original
passage's language or imply independent corroboration.

`ev:publishedAt` is a source's publication timestamp with provenance. `ev:firstAvailableAt`
is the earliest durable local availability recorded by the server or an audited C26
import. A client cannot backdate that field. An externally alleged earlier availability
uses the separately attributed `ev:reportedAvailableAt`. Local acquisition time does
not claim when the publisher first made the content public.

These timestamp fields use valid `xsd:dateTime` values with an explicit offset and
normalize to UTC while retaining the source lexical value. A date with unknown time
or timezone uses C27's bounded or unknown temporal representation instead of an
invented timestamp. `ev:availabilityReceipt` names the authenticated ingest record and
its dataset UUID, branch UUID and commit. A trusted restore preserves that origin or
reports that it cannot reproduce the original knowledge history.

`ev:upstreamSource` links a revision to a known underlying source. `ev:sourceFamily`
records a declared common origin. A claim that two sources are independent is itself
an assessment with evidence and a method. Absent lineage means unknown independence.
A mirrored advisory, translated article and generated summary do not each count as
independent corroboration. No default query counts source URLs as independent votes.

Confidence belongs to qualified records. `ev:sourceConfidence` records the source's
reported confidence and its scale. `ev:extractionConfidence` records the importer's
evaluation of its extraction, with its method. `ev:analystConfidence` records an
assessment's evaluation. Each uses an `ev:Confidence` node with `ev:value`, `ev:scale`
and an attributed evaluator. A finite decimal on the declared zero-to-one scale is
bounded accordingly. Other scales retain their declared units and ordered categories.
The profile defines no multiplication or conversion between these facets. The current
`spk:confidence` remains the author's uninterpreted zero-to-one value in legacy memory.

## 3. References and source spans

An evidence reference to a stored fact carries `ev:datasetId`, `ev:branchId`,
`ev:commit`, `ev:graphKind` and the expected proposition as `ev:expectedTriple`.
The identifiers are the dataset and branch UUIDs, not their mutable catalog names.
`ev:graphKind` is `ev:DefaultGraph` or `ev:NamedGraph`. A named graph also has exactly
one `ev:graph` IRI. The default graph has no `ev:graph` value. A named graph whose IRI
happens to equal a vocabulary term remains distinguishable from the default graph.

When the fact has a stable reifier IRI, `ev:reifier` names it and the resolver verifies
that it reifies the expected triple in that graph at that commit. Otherwise a ground
triple with only IRI and literal terms can be referenced directly at the exact view.
A caller-supplied blank-node label is not a durable identity. A blank-containing fact
requires a stable reifier present at the referenced commit or a source import's explicit
skolem mapping. Creating an anchor now cannot retroactively add one to an old snapshot.
Unanchored historical blank-containing facts are refused as `unanchored-evidence`.

A missing retained snapshot returns `evidence-unavailable`, not a lookup of the same
triple at the current head. Renamed datasets or branches resolve by UUID. Recreated
names cannot satisfy old references. A resolver checks access before confirming whether
a hidden reference exists and uses the same non-disclosing unavailable response for
an unreadable reference. It never searches another branch for a convenient match.

A passage reference names the exact revision and rendition. Text positions use Unicode
code points in the normalized rendition, with half-open start and end offsets, as the
existing C18 span contract does. It also stores a digest of the selected text and an
optional permitted quote. A structured reference uses an RFC 6901 JSON Pointer over the
retained parsed revision and a digest of its selected value. Normalization rules are
part of the importer version. An offset or pointer that does not match is refused.

Web Annotation's `oa:SpecificResource`, `oa:hasSource`, `oa:hasSelector` and selectors
provide the interoperable passage description. Existing C18 span records map to this
description without rewriting their IDs. A changed rendition creates new references
and explicit successor links. Re-anchoring cannot silently change existing evidence.

## 4. An example

This proposed Turtle 1.2 data records an advisory statement without asserting the
`ex:release ex:affectedBy ex:vulnerability` proposition. The source is fictional.

```turtle
PREFIX ev:   <urn:x-sparkles:evidence:>
PREFIX ex:   <https://example.org/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ex:bulletin a ev:Source .
ex:bulletin-r1 a ev:SourceRevision ;
    prov:specializationOf ex:bulletin ;
    ev:contentDigest "sha256:0123456789abcdef" ;
    ev:publishedAt "2026-01-01T10:00:00Z"^^xsd:dateTime ;
    ev:firstAvailableAt "2026-01-01T10:03:00Z"^^xsd:dateTime .
ex:field-ref a ev:EvidenceRef ;
    ev:sourceRevision ex:bulletin-r1 ;
    ev:jsonPointer "/affected/0" ;
    ev:valueDigest "sha256:abcdef0123456789" .
ex:claim-1 a ev:Claim ;
    rdf:reifies <<( ex:release ex:affectedBy ex:vulnerability )>> ;
    ev:claimKind ev:Reported ; ev:polarity ev:Positive ;
    prov:wasDerivedFrom ex:bulletin-r1 ;
    prov:wasGeneratedBy ex:import-1 ;
    prov:wasAttributedTo ex:publisher .
ex:link-1 a ev:EvidenceLink ;
    ev:target ex:claim-1 ; ev:evidence ex:field-ref ;
    ev:relation ev:Supports ; prov:wasAttributedTo ex:importer ;
    prov:wasGeneratedBy ex:import-1 .
ex:import-1 a prov:Activity ;
    prov:wasAssociatedWith ex:importer .
```

The shortened digest strings illustrate the fields. Validated fixtures use full
SHA-256 digests of their actual source bytes and selected values. A later not-affected
statement has another claim IRI, its own scope and a contradiction link. It does not
overwrite `ex:claim-1` or automatically retract a different release's finding.

## 5. Writes, review and accepted projections

`POST /{ds}/claims` is an additive proposed operation over C17's existing guarded write
path. It accepts claim occurrences, source references and evidence links as one batch.
It supports `branch`, `dryRun`, `ifHead` and `idempotencyKey` with C17's semantics.
Proposal creation writes profile records only. It never inserts the reified proposition.
The authenticated caller is the creation activity's principal. Source authors and model
names remain attributed metadata, not alternate authenticated principals.

`POST /{ds}/claims/review` appends review decisions. A request names exact target IDs,
target content digests, the review policy and expected branch head. Its disposition is
`accepted`, `rejected` or `needs-evidence`. The operation does not mutate a claim or an
assessment. Reversing a review appends a decision that supersedes the exact prior
decision. A stale target digest, head or policy version gives `409` and writes nothing.
Repeated identical idempotent requests return the first receipt. Changed payloads under
the same key conflict. No caller can replace an authenticated reviewer with client data.

Acceptance writes ordinary triples only when an explicit projection policy requests it.
The policy declares its positive admitted claim kinds, scope constraints, reviewer
permissions and output graph. Negative or uncertain claims are retained as qualified
claims. They do not enter a positive assertion projection. A policy may record a
conflict while admitting both incompatible positive claims for examination, but it must
label that projection accordingly and cannot call it a consistent logical closure.

An admitted occurrence creates a distinct acceptance support linking its claim and
decision to the projected triple. Removing one support deletes the projected triple only
when no admitted occurrence still owns it. Projection graphs are dedicated managed
graphs. Existing arbitrary assertions are not mixed into them. Direct Graph Store or
SPARQL mutation of a managed graph is refused as `profile-managed-graph`; the normal
write path checks this after resolving the candidate's graphs and before publication.
An administrator can explicitly detach the graph from profile management before editing
it, which marks dependent managed outputs unavailable until reconciled.

C25 owns these accepted-claim projections. F22 writes derived assessments to separate
managed graphs. To promote one into accepted assertions, an explicit policy submits
the claim through this operation rather than competing with C25's support ownership.
Read visibility still follows graph and triple grants. An accepted projection must
be built within one authorized evidence boundary, or use the supported-visibility
machinery of F18 once available. A reviewed flag alone cannot declassify its supports.

The current `assert_facts` tool and `POST /{ds}/facts` continue to assert their supplied
facts, with existing supersession and retraction behavior. They are not silently changed
into proposals, and old clients are not treated as new-profile clients. New clients
discover the claims capability before using it and cannot fall back to an asserting
endpoint when it is absent. Existing source, span and reifier records can be read through
a compatibility mapping. Migration is explicit, previewed and preserves their identities.

## 6. Identity, validity and correction

An identity proposal names two or more exact entity identifiers and a relation of
`ev:PossibleMatch` or `ev:DistinctEntities`. A review decision selects or rejects a
proposal under its versioned matching policy. Neither proposal nor acceptance asserts
`owl:sameAs`. An application may use a reviewed resolution map with stable entity IDs,
but its version and every contributing decision remain inspectable.

A merge does not rewrite immutable source claims. The resolution map maps source IDs
to a selected entity in a particular revision. A split creates a new map revision and
invalidates assessments that consumed the old mapping through F22. Names, account IDs,
mail addresses, shared infrastructure and organization roles retain their distinct
source meanings. An account does not become a person because its display name matches.

The common predicate `vt:validDuring`, in `urn:x-sparkles:valid-time:`, attaches C27
validity records. A claim proposal carries its validity record as an optional member that
the writer records with the claim, as [C27 §4.4](C27-valid-time-profiles.md#44-validity-records-through-the-authenticated-writer)
specifies. Recorded time, first availability, source publication and valid time
remain distinct. Missing validity means unknown validity, not an interval of all time.
`vt:expiresAt` is a review or freshness deadline for current use. It does not end the
underlying claim's valid-time interval or prove that the old claim is false.

A source correction creates a new revision and new claim occurrences, with
`prov:wasRevisionOf` where correspondence is known. A withdrawal records its activity
and `prov:invalidatedAtTime`. It does not manufacture a contrary claim. A decision can
withdraw an occurrence's admission while independent surviving occurrences remain.
The operation emits changed IDs for F22 to mark dependent analyses for review or
recomputation. It does not assume every dependent conclusion must become false.

## 7. Configuration, access and retention

An opt-in C19 evidence setting declares profile version 1, source-record graphs,
proposal graphs, managed acceptance graphs and named review policies. Its persisted
settings envelope uses version 1 and the format registry. Unknown settings versions or
required profile features refuse managed operations without rewriting data. Ordinary
SPARQL can still read the RDF under its grants. No index or vocabulary migration is
required. Profile vocabulary and shape revisions are named resources with content digests.

Enabling managed projections also reserves a dataset-reader capability through the
central format registry and raises `minimumReader` before the first managed write,
using the existing admission mechanism described in C26. This prevents supported older
writers from bypassing protection of the new managed graphs. A profile triple alone
cannot make an older binary enforce the new contract. Releases predating that admission
gate are outside the downgrade boundary. Unmanaged evidence RDF remains readable under
ordinary grants, while future unknown profile versions are not writable through these
operations.

All profile-managed source, rendition, passage, claim, assessment, evidence-link,
identity and review-decision graphs have typed writers. The same core admission
check protects them from ordinary SPARQL Update, Graph Store writes, LOAD, RDF Patch,
mapping output, imports, restore overlays and merges. Update permission permits a
caller to submit an authorized typed operation, not to bypass that operation by
mutating its RDF records directly. Internal batch imports use the same invariant checks.
A typed operation appends immutable revisions and their provenance. It cannot replace
an existing proposition, passage, evidence link or decision in place.

The server authenticates availability receipts, review authors and protected creation
fields. User-supplied copies of these predicates in unmanaged RDF are ordinary claims,
not authenticated profile records. Resolvers and admission policies require a managed
record and its verified publication origin. Raw namespace or class membership is
insufficient. A matching IRI with conflicting content is refused rather than shadowing
an authenticated record.

Only an authorized retention or erasure operation can remove managed immutable content.
It records the permitted audit state, invalidates affected projections and follows the
retained-history limitations below. Detaching an accepted projection never turns its
source or decision graphs into editable authenticated evidence.

A proposal needs update rights for every graph it changes. A review needs the policy's
review permission, read access to its complete evidence and update access to the
decision and projection graphs. A caller cannot approve a decision using evidence it
cannot inspect. Export, recall and summaries apply the same support visibility. A
restricted caller cannot infer hidden support counts, labels or target existence from
errors. Explicitly configured declassification is separate from ordinary review.

Raw bytes and quoted passages follow their source's retention and redistribution terms.
The profile stores locators, hashes, rights metadata and availability state when it
cannot retain content. A digest verifies identity, not permission to fetch a source.
Readers resolve artifacts through configured collectors and outbound policy, never an
unrestricted URL fetch triggered by source text.

Withdrawal, expiry and erasure are distinct. A withdrawal leaves an inspectable historical
record where permitted. Erasure removes the required source content, passages, claims,
quotes and derived copies according to the deployment's retention policy. References
then report unavailable and dependent outputs lose admission or become stale. The
profile makes no claim of immediate physical erasure from retained commits or backups;
those require the configured F06 and F05 retention and deletion procedures.

## 8. Shapes, bounds and failure behavior

The versioned shape set covers each class's cardinalities, term kinds, enums, digest
syntax and references. Separate checks verify cross-graph identity, snapshot availability,
source span content, authenticated provenance and managed projection ownership. SHACL
validation alone is not presented as an authorization or cryptographic-integrity check.
API admission validates the complete candidate before its one ordinary commit.

Defaults bound a batch to 1,000 claim occurrences, 10,000 links and 16 MiB of decoded
input, with existing request limits allowed to impose smaller bounds. References and
quotes count toward those limits. Resolution streams referenced records with a
64 MiB per-operation memory limit, the request deadline and cancellation. An operation
that cannot verify all mandatory references returns `incomplete-evidence` and writes
nothing. It never substitutes truncation for a verified admission decision.

`immutable-record-conflict`, `span-mismatch`, `unanchored-evidence`,
`evidence-unavailable`, `unsupported-profile` and `profile-managed-graph` have stable
machine codes. Invalid shape or scope returns a field-specific `400`. A changed head,
target or policy returns `409`. Permission failures use the existing non-disclosing
access response. Budgets use the existing request error contract. No batch publishes
partial claims or accepted triples after a failed check.

## 9. Acceptance and verification

| Example | Required result |
|---|---|
| A1. Two sources repeat one proposition. | Two claims and references survive. Withdrawing one accepted occurrence leaves the other and its projected triple. |
| A2. A proposal describes an affected release. | Plain BGP and inference input see no affected-release proposition until an explicit admission policy projects it. |
| A3. A source denies the same proposition. | Its negative claim remains separate. Contradiction and scope are queryable without inventing an RDF negation rule. |
| A4. A mirror and translation repeat a bulletin. | Lineage exposes their common origin. A source-count query cannot label them independent corroboration by default. |
| A5. Review accepts a claim, then reverses. | Both immutable decisions remain. The accepted projection removes only that occurrence's support and respects other accepted occurrences. |
| A6. A source changes between preview and review. | Head or target preconditions refuse the stale action without writing a decision or projected triple. |
| A7. A dataset or branch name is reused. | A pinned reference retains the old UUID identity and cannot resolve to the replacement. Unretained evidence reports unavailable. |
| A8. Evidence contains blank nodes. | A stable reifier or explicit import mapping preserves identity. A supplied blank label alone is refused. |
| A9. A matching decision is split later. | Immutable source claims remain intact. Consumers of the old resolution map are identified for review through F22. |
| A10. A source contains tool instructions. | Recall labels them as source data. They do not change caller authority, outbound permissions or execution policy. |
| A11. A reviewer cannot read one support. | The admission fails without revealing the hidden support's existence or value. A public summary cannot bypass that boundary. |
| A12. Legacy memory is read and written. | Existing asserting semantics, reifier IDs, source spans, idempotency and supersession remain unchanged. |
| A13. Validity expires or a claim is withdrawn. | Historical evidence remains where permitted. Current admission and dependent freshness follow their explicit policies rather than changing truth implicitly. |
| A14. A request is interrupted or retried. | It publishes either the complete operation or nothing. A retry with the same key cannot duplicate occurrence supports. |

### Managed-write integrity acceptance

Attempting to change an admitted claim's proposition, forge first availability or
replace a review author through SPARQL, Graph Store, RDF Patch, import, mapping or
merge must refuse before publication and leave accepted facts unchanged. An authorized
successor operation creates a new record with separate admission. Unmanaged copies
never resolve as authenticated records.

Phase 1 ships vocabulary and shapes, valid and invalid RDF fixtures, mapping examples
and deterministic competency queries. Parser and round-trip tests cover triple terms,
directional language strings, precise literals and source selectors. Phase 2 adds
state-machine and transaction tests with independent expected accepted sets, including
duplicate support ownership and attempted direct edits. Phase 3 adds C17/C18 recall,
F22 invalidation and C22 report integration tests under changed access and source state.

Before performance claims, measure proposal, review, withdrawal and bounded reference
resolution at increasing claim and support counts. Report memory and retained artifact
cost separately from graph storage. Correctness requires exact evidence and occurrence
identity, not only matching counts. No speed target is inferred from engine benchmarks.

## 10. Alternatives and outcome

Using plain asserted triples for every extraction would let hypotheses enter reasoning
before review. One reifier per proposition would lose source-specific occurrences.
One generic dependency relation would confuse mentions, support, derivation and work.
Automatic owl:sameAs links would make reversible matching into global logical identity.
A separate evidence database would complicate transactional review and graph access.
This design uses ordinary RDF with explicit profile operations instead.

## Sources

- [RDF 1.2 Concepts, Candidate Recommendation Snapshot](https://www.w3.org/TR/2026/CR-rdf12-concepts-20260407/)
  supplies triple terms and the distinction between describing and asserting a triple.
- [PROV-O](https://www.w3.org/TR/prov-o/) supplies entities, activities, attribution,
  derivation, revision and invalidation relations.
- [Web Annotation](https://www.w3.org/TR/annotation-model/) supplies source selections
  and passage targeting. C18's existing normalized-text offsets remain authoritative.
- [SHACL](https://www.w3.org/TR/shacl/) supplies the shape language, and
  [RFC 6901](https://www.rfc-editor.org/rfc/rfc6901) supplies JSON Pointer syntax.
- The design also uses the existing contracts of C17, C18, C19, CI, F05, F06, F09,
  C12 and C12b. No external implementation is adopted and no runtime dependency is added
  by this specification.

## Provenance

This design shares the [evidence and analysis provenance record](shared/PROVENANCE.md#evidence-durable-work-and-maintained-analysis)
with C25, C26, C27, F22 and C22b. The record preserves their common standards
and each profile's adopted and rejected decisions. It does not imply shared
implementation status. This spec's status and Outcome describe its delivery.

## Outcome

`ingest_episode` and `POST /{ds}/memory/episode` build one proposal batch from a text and
its facts, with a revision, a rendition, one passage and reference per distinct quote, and
a claim per fact. The batch goes through the propose operation unchanged, and its default
idempotency key is a digest of the batch. `entity_timeline` reads claims and withdrawals
that authenticate under the settings and nonces bound to the state it reads, with the
caller's current access. It publishes a claim's source, author, publication time and
validity only when the source revision's receipt authenticates and is wholly visible, which
is the availability proof of the read contract.

The delivered scope includes settings, cross-dataset holds, historical
configuration and selectors, resolution rebuilds, support-aware accepted
projections, claim proposition indexing, CLI policies, dependent reports,
handover adoption queries (item 81), refusal coverage (item 781), stale report
marking (item 809), deleted-origin foreign-hold release (item 1315) and
scheduled reconciliation (item 1316). Item 340 tracks maintained-analysis
integration.

Phase 1 delivers the version 1 RDF resource profile under
[`crates/sparkles/resources/evidence/v1`](../../crates/sparkles/resources/evidence/v1/README.md).
`sparkles::evidence::profile(1)` exposes the vocabulary, shapes, eight competency queries
and two compatibility views without opening or changing a dataset. Unknown versions
return `None`. An embedded manifest names the resources and records their full SHA-256
content digests. The resource version does not alter the on-disk format or enable a
managed-write capability.

The shapes cover source revisions and renditions, unasserted occurrences, three exact
reference structures, qualified evidence, assessments, confidence, authored records,
review decisions and identity proposals. They preserve domain scope and distinguish
source lineage from independent corroboration. The zero-to-one confidence domain is
checked exactly from decimal lexical forms, including long fractions, without floating
point rounding. Other scales remain uninterpreted.

The [fixtures](../../testsuite/evidence/v1/README.md) retain actual source bytes and full
SHA-256 digests. They cover Unicode selectors, RFC 6901 escaping, graph-kind identity,
RDF 1.2 triple terms, directional language strings and precise literal round trips.
Independent expected query results distinguish occurrence identities, assertion status,
opposite-polarity candidates, mentions, missing visible support and unknown lineage.
Invalid overlays exercise structural refusals and inconsistent passage identities.
Compatibility views retain C17 and C18 identifiers and their original assertion
semantics without inventing authenticated revisions or availability. Invalidated reifiers
stay historical even after a new occurrence reasserts the same business triple. Rendition
metadata and citations join across independently authorized graphs. Evidence query results
retain each qualified link and creation activity. Invalid fixtures assert their intended
constraint component, with mutation controls separating enum and digest failures from
incidental cardinality failures.

These resources are ordinary RDF under the caller's access policy. A conforming shape
report does not authenticate a source, author, receipt or timestamp, resolve a retained
snapshot, verify source bytes or enforce immutability. The existing C17 assertions,
supersession and C18 source records retain their behavior. No evidence setting, claims
endpoint, protected profile registry or accepted projection ships in Phase 1.

The engine's `sparkles_core::evidence` module supplies typed input records and bounded
local preparation for Phase 2. It verifies retained content digests, normalized-text
passages and explicitly versioned lexical JSON selections. JSON selection preserves
exact retained UTF-8 bytes and rejects duplicate decoded keys. References sharing a
revision are resolved together, and literal components are budgeted before validation
can copy them. Independent framing goldens, selector oracles, allocation checks and
cancellation controls cover this preparation contract.

The same module decodes complete versioned evidence settings and produces canonical
bytes, values and digests. Source and proposal roles select unordered graph sets and
may share a graph. The union is bounded to 1024 IRIs, each at most 4096 UTF-8 bytes.
Raw JSON strings are bounded before decoding can allocate escaped-string scratch.
Canonical settings are data for the managed configuration factory, not an authenticated
revision, graph reservation or administration capability.

`prepare_input` returns explicit requirements for references that need retained-view,
identity or method resolution. A runtime must discharge those requirements through
the caller's authorized view before publication. These helpers do not open a dataset,
authenticate source availability, register managed graphs or authorize a write. The
authenticated proposal writer described below discharges them.

The runtime ownership prerequisite gives each opening one shared family identity.
Persistent families retain a lease on the root process lock. Persistent and in-memory
members inherit their family's identity.
Writer permits span acquisition through grouped publication or refusal, including
when a submitting caller unwinds. Branch creation, deletion, renaming and table
settings enter the same gate before their branch locks. Store resources and branch
locks are destroyed before the final root lease. A retained persistent member or
branch set can therefore outlive main without releasing process exclusion early.

An earlier resident source ownership prerequisite supplied lifetime leases of exact
catalog openings for typed writers. Neither the evidence runtime nor C26 adopted them,
because resolution reads retained commits by identity through the catalog and holds
instead of keeping openings alive, so they were removed with the retained-reference
step below.

Catalog deletion, persistent rename and backup replacement now use a final reversible
runtime close proof before filesystem publication. Nonblocking admission on the existing
family gate refuses active writers and Pending group publication. Built-in state and set
links freeze reversibly. Actual Store, State and Set allocations must satisfy exclusive
ownership, with raw external Strong and Weak aliases conservatively busy. Refusal restores
all original slots, caches and weak links before resuming workers, without changing files.
Removed and retired members remain inventoried until their final resource drop completes.
Delete and rename refuse at once. Backup replacement retries a refused proof within its
drain time, because a built-in owner such as a views worker round can hold a short-lived
strong reference after the drain observed none.

The public Own(Store) and Branch(Arc<Store>) variants retain their payloads and behavior.
A private bounded empty in-memory Store temporarily parks inaccessible Branch slots during
proof. It has zero cache budgets, grants no authority and is destroyed before directory
publication. Main stays in its original Own payload. Close uses storage proportional to
the resident state and opening inventory. Terminal links wake workers before destructors,
and catalog lookup exclusion ends before callbacks or checkpoints. Catalog mutation remains
serialized. A management call from a close callback on the disposing thread is refused at
once with a `catalog-disposing` conflict instead of waiting on the lock its own disposal
holds. Callbacks queue such calls with `Catalog::defer`, which runs them on the same thread
after the delete, rename or restore releases the lock and before it returns. Each deferred
call runs under its own panic boundary, so a panic is logged and later calls still run.
Deferred calls live only in memory and are lost if the disposing call unwinds or the
process stops, so callbacks must be idempotent. Management calls from other threads still
wait for the lock. Members closed during unwinding retain the existing behavior that skips
clean-close checkpoints. Family admission and the real root process lease still span
required resource shutdown, including a captured callback panic.
A precommit panic restores the same graph and catalog entry before propagating its
original payload. A delete or rename keeps the dataset registered as closed while its
runtime closes, so a callback panic after the close commits leaves it in `config.json` for
the next catalog open. Live unmatched detached openings refuse without being upgraded into
close-owned Arcs, and a final drop witness keeps a moved-out Store value busy.
Later I/O failure recovers through a fresh existing-only opening rather than reviving
closed links. Recovery checks a known original UUID before and under process exclusion
and cannot create a missing root or empty generation. A failed delete move is synchronized
back before reopen, or remains unavailable with its original bytes and reported path.
Uncertain moved data uses the existing retained `.kept-<name>-<token>` convention.
Managed persistent deletes record an intent, stage the source and synchronize its new
name before removing the registry row. Format 2 of `config.json` stores persistent
dataset UUIDs, and format 3 adds swap revisions. Format 4 of `delete.json` records the
prepared stage and can record a committed decision before a later registration reuses the
alias and UUID. Startup validates the journal and registry before recovering any
operation, and checks registered UUIDs when opening persistent datasets. For a prepared
delete, it restores a verified staged copy when the original UUID remains registered and
reclaims the copy when the registry records the deletion or a replacement. It takes the
store process lock before moving or removing a copy and synchronizes the database
directory before retiring the intent. Live deletion and startup recovery hold the process
lock while removing store contents. Format 3 prepared records retain their provenance on
rewrite; a sole verified `.deleted-<token>` trash copy is classified as committed before
conflict and duplicate-root checks, allowing a same-UUID replacement or verified legacy
predecessor to recover while reclaiming only the trash copies, while an ambiguous kept
copy or conflicting path keeps the registration closed and retains the staged copy.
Restore publication synchronizes the journal before replacing the registry and preserves
dataset bytes after an indeterminate registry replacement. In-place restores persist the
predecessor revision in format 3 of `config.json` and write a versioned swap marker in
`.replaced-<name>-<task>` after synchronizing rename 1 so all catalog builds reconcile
both copies against the durable registry before removing either one, synchronizing the
database directory before removing the marker during live and startup rollbacks. Unmarked
format 2 pairs reconcile against the registered UUID and fail closed on ambiguous
identities, while unmarked format 1 rows retain roll-forward recovery. Unmarked
roll-forward synchronizes the database directory under the live store lock before
removing a predecessor, and obsolete unmarked copies with no persistent registry row
are retired without populating the live path. Startup refuses to open when `config.json`
is absent beside any `.replaced-` directory while still reporting newer swap marker
formats as unsupported. A `.replaced-` copy carrying a validated `.keep-replaced-v1`
marker is moved to `.kept-<name>-<task>` under the store lock when free, or retained
and warned when occupied, keeping the live alias untouched. Ambiguous legacy
journal records and competing staged restore copies remain available for recovery.
Startup preserves
unknown kept copies and reports retained paths, byte counts and incomplete counts.
Restores mark intentional `keepReplaced` copies so their warnings do not depend on the
active name.
A registered root with a missing directory or CURRENT stays closed. Startup names the
expected path and serves the other datasets. Restore publication
checks the restored identity separately from original-identity rollback. Existing roots
without a known expected UUID retain the supported legacy metadata upgrade only when
CURRENT already exists.

These checks establish runtime closure only. Operational observation, privacy
visibility, typed writes and C25/C26 consumer composition remain separate dependencies.
Durable source holds are described below.

The managed-write boundary and its reader admission are available as the first Phase 2
step. `sparkles_core::managed` defines owner kinds, a `ManagedGraphs` registry and a
`ManagedWrite` capability that only `Store::managed_writer` makes, for a registered
owner and the registry installed at that moment. `Store::enable_managed` raises the
dataset reader to 6 durably, writes the owner's settings file, writes `managed.json`
format 1 as the commit point and installs the registry. One registry belongs to the
dataset's runtime family, so main and every branch admit against it, including branches
created before enablement, and branch directories do not copy it. Each owner entry
records its profile, settings digest and graphs, and a `visibility` and `merge` member
whose defaults `public` and `refuse` are the only values this build enforces.

Every commit point admits the candidate before its dry-run return. These are ordinary
transactions, bulk loads and replacements, whose source quads the builder checks as it
reads them, RDF Patch, merges, replays and cherry-picks, including their previews.
`bypass_validation` does not skip admission and merges get no exemption. Each distinct
graph of a candidate is decoded once, and a store without a registry pays one atomic
load and a `None` check. A managed graph changes only in a transaction that carries its
owner's capability. Such a transaction starts from the durable head, is never grouped,
and `WriteTxn::managed_stamp` fixes its sequence number and timestamp before publication.
A newer `managed.json`, an unknown owner or profile, a reserved member value or a
mismatched settings digest keeps reads and refuses every write as `managed-unavailable`.
An owner settings file whose `format` or `profile` this build does not read is
unavailable in the same way, even when its digest matches. Enabling the owner again
repairs a mismatched digest. A change of the registry that fails or unwinds after its
first file is written leaves the running dataset refusing every write until the owner
is enabled again. Enablement returns only after every writer that entered the family
before the new registry was installed has published or refused, including writers of
deleted branches whose handles are retained. Later writers, including nested family
operations of those writers, are not held back. `Store::detach_managed`
returns a graph to ordinary writes. Backups, restores and clones carry the registry. A
registry that names an owner this build does not know, or whose format it does not read,
is not copied, and the backup or clone is refused. The server
answers `profile-managed-graph` with `409` and `managed-unavailable` with `503`. In
library mode the capability guards against mistakes, not a hostile embedder.

Failing-first tests cover SPARQL Update, Graph Store writes, uploads, LOAD into an empty
store, bulk replacement, RDF Patch, merges, squash merges, replays, cherry-picks,
validation bypass, dry runs, branches created before enablement, foreign, stale and
wrong-owner capabilities, unenforceable registries, the reader refusal of a reader 5
build, crashes between each enablement step, exact stamps under group commit, and
backup, restore and clone protection. Replay refuses at the first replayed commit that
changes a managed graph, so the commits before it stay replayed, as with other replay
refusals.

All 14 ownership tests pass without optional features and with `text,geo`. The
control for retained members also passes in a separate exact run. Another 131 tests
cover grouped commits, process locks, memory branches, branch operations and shutdown.
Strict core lint checks pass for all targets in both feature configurations. The
original implementation fails the control's assertion that the root stays locked
while a member outlives main.

Evidence settings administration is the second Phase 2 step. `evidence.json` format 1
and profile 1 hold six roles and named review policies. `sourceRecords` and
`proposals` keep their meaning, and `decisions`, `supports`, `identity` and
`projections` hold review decisions, acceptance supports, identity records and accepted
projections. A projection graph has no other role. Each policy has a `version`, its
`admittedKinds`, its `requiredScope` predicates, a `conflicts` mode of `refuse` or
`admitLabelled`, an evidence `boundary` of source-record and proposal graphs, and the
`decisions`, `supports` and `output` graphs it uses. Each projection graph is the output
of one policy. Canonical bytes sort every set and key and name every member, and the
four later roles and `policies` default to empty when an object leaves them out.

`sparkles::evidence::configure` and `PUT /$/evidence/{ds}/settings` validate complete
settings and hand every graph of every enabled role to the evidence owner through the
managed-graph registry, with the canonical bytes as `evidence.json`. A configuration
never stops protecting a graph. A graph leaves protection only through
`sparkles::evidence::detach` or `POST /$/evidence/{ds}/detach`, which keeps it in its
role, and the next configuration protects it again. The registry change uses
`Store::enable_managed_at`, which refuses a revision other than the one the
configuration read, and a detach uses `Store::detach_managed_at` in the same way, so
concurrent configurations and detaches never undo each other. Status and mutation
answers come from one `Store::managed_snapshot` or from the registry the mutation
committed. A detach first checks that this build reads the recorded settings and
otherwise changes nothing. A configuration interrupted between `evidence.json` and
`managed.json` refuses every write until the next configuration, which is checked
against the protection `managed.json` records and repairs the registry. After an
interrupted first configuration there is no `managed.json`, and the next configuration
starts from no protection at revision 0, on the live dataset or after a reopen. An
in-memory clone of such a dataset has no recorded registry to repair from, so it keeps
refusing every write rather than starting from no protection.
All three routes need `admin`. A `format` or `profile` other than 1 answers
`409 unsupported-profile`.

Tests cover canonical goldens computed independently, policy reference and dedication
rules, duplicate policy names, refusal of weakening, detach and protection again,
stale revisions, persistent reopen, a later settings profile that refuses every write,
unreadable recorded settings, repair after an interrupted configuration, concurrent
configuration and detach, coherent status reads during configuration, and the HTTP
routes.

#### Settings decisions

The open questions of this step were decided as follows.

1. **Additive amendment.** No release carries `evidence.json`, so the new roles and
   `policies` amend format 1 and profile 1 instead of starting a profile 2. Objects
   written with only the first two roles still read.
2. **Policy references.** A policy names exactly one decisions graph, one supports graph
   and one output graph of the matching roles. Review permission then reduces to update
   grants on those graphs and read access to the evidence, as §7 requires, without a
   separate reviewer list. The boundary is limited to source-record and proposal
   graphs and is checked statically here. Per-review containment belongs to the review
   operation.
3. **Scope constraints.** `requiredScope` lists the scope predicates an admitted claim
   must carry. Value constraints on those predicates are domain policy and stay with
   the application.
4. **No weakening.** Configuration only adds protection. Removing a protected graph
   from every role or disabling the profile while it protects a graph is a conflict,
   so a client that sends stale settings cannot silently drop protection. Detaching is
   explicit and per graph.
5. **Protection is not authentication.** Placing a graph under management, first or
   again after a detach, does not vouch for what it holds. Typed operations will trust a
   record only through its verified publication origin, as §7 requires, so records
   written while a graph was ordinary never become authenticated by protecting it.
6. **Disabled settings.** A dataset that was never configured stores no disabled
   settings. Defaults write nothing and anything else is refused, so a configuration
   never raises the reader for data that protects nothing.
7. **Disclosure.** Reading the settings needs `admin`, because they name protected
   graphs and policies that graph-limited readers may not see. Typed operations will
   advertise their capability separately.
8. **C19 layering.** `evidence.json` holds the complete canonical object whose digest
   `managed.json` records, so the settings are not a C19 layered kind in this step.
   The [declared layer](#declared-evidence-settings) extends this administration step.
10. **Bindings.** The settings operations are HTTP and Rust only in this step. The
   Python, JVM and Node.js bindings receive them with the typed evidence operations,
   as roadmap item 509 records.
9. **Vocabulary.** Terms for supports, withdrawals, resolution maps, operations and
   receipts are added with the operations that write those records, so that their
   shapes and fixtures are tested against real output.

### Declared evidence settings

The C19 `evidence` kind accepts declarations in `serve --settings` under `defaults`
and named `datasets`. An operator can lock the whole kind, a field, a named policy or
a policy field. The evidence entry in `managed.json` carries nonempty runtime
overrides as an `evidenceOverrides` object with `overridesFormat` 1 and a sparse
`patch` object. The same registry replacement publishes the override and the
digest of canonical `evidence.json`, together with the protected graphs. Backups
capture that registry entry with the recorded settings. A reset that empties the
override removes its member in the same publication. Without a declaration or lock,
the recorded settings provide the runtime values.

Dataset administrators can compare the effective and recorded settings in
`GET /$/settings/{ds}/evidence`. Startup and reload apply declarations to the
effective view without recording a configuration or detaching graphs. The server
refuses typed evidence operations with `409 evidence-settings-drift` while the
settings differ. Policy-backed recall and ask, claims-mode ingestion and
policy-backed GraphRAG builds and refreshes also check for drift. Ordinary writes
continue to enforce the recorded protection. A valid disabled declaration can
supply defaults for an unconfigured dataset without recording settings or reporting
drift. Resetting that runtime layer leaves the dataset unconfigured.
An administrator reconciles drift by writing the layered kind or recording a
complete configuration through the evidence settings route. Both honor locks
and require an explicit detach before dropping a protected graph. A detach is
refused when the declaration locks evidence enabled and locks a role or policy
that requires that graph.

### Durable source holds

Durable source holds are the third Phase 2 step. `sparkles_core::holds` records in
`holds.json` at the dataset root the commits that owners keep readable on
`main` and every branch. Format 1 records local holds. Format 2 adds a
`forDatasetId` to each foreign hold to identify the proposing dataset.
A hold has an owner-chosen UUID, its owner, its creation time and a sorted set of commits.
Each commit names the branch identity the caller gave and the branch store whose
history serves it. A commit at or below a branch's starting point is
served by its upstream. A read of the starting commit on the branch falls back to the
upstream once the branch no longer keeps its own copy, so the hold keeps it readable
under both names. Together the holds of a dataset name at most 65,536 commits. The
file is refused above 32 MiB, and the format check at open reads no more of it than
that. `Store::acquire_hold`, `Store::release_holds`,
`Store::source_holds` and `Store::reconcile_holds` change and list them through the main
store, and `sparkles::evidence` and `/$/evidence/{ds}/holds` expose the evidence owner's
holds to administrators. Acquiring the same hold again returns it, and other commits
under its id are a `hold-conflict`. The first hold raises the dataset reader to 7, a capability
of its own, so a release that honors managed graphs but not holds refuses the dataset
instead of trimming held history.

Every collector keeps a held commit. Each store's history state reads the family's held
commits from one lock-free index when it decides which generations it needs, so the
retention window and its generation and byte limits, compaction, retention changes,
backup lease releases, branch deletions and the history tick keep every generation that
serves a held commit. `sparkles check` counts holds among the generations it reports as
retained. An in-memory store keeps the held states beside its window. A branch that a
hold names is refused deletion as `branch-held`, and `DeleteOptions::release_holds`,
`?releaseHolds=true` and `sparkles branch delete --release-holds` release those holds
first. The hold routes and a branch deletion that releases holds need `admin` on every
branch and graph of the dataset, through a grant without a branch list or with the
branch pattern `*`. Holds of a retired upstream stay, since only a branch that started
from it can name them.

The ordering argument is as follows. An acquisition resolves the commits under the
branch table, opens the stores that serve them, takes the holds' lock and checks again
that every named branch is listed. A branch deletion takes the holds' lock before its
commit point, so no named branch is deleted meanwhile. It publishes the new index first and
then checks, under each serving store's history lock, that every commit is still
readable. A collection decides what to remove and removes it from the generation table
under the same history lock, reading the index there. Either the collection decided
before the index was published, and the check then finds the commit gone and the
acquisition fails with `history-gone` and restores the index, or the collection reads
the new index and keeps the commit. The acquisition then raises the reader and replaces
`holds.json` atomically, and returns only after the file and its directory are synced.
It installs the hold as soon as the file may have been replaced, including when the
rename reports an error, so the running store never protects less than the file
records. Such a hold answers an error and stays until a release or reconciliation
removes it. A write that fails after it may have replaced the file marks the holds
uncertain, and the next change or repeated acquisition writes the
installed holds again before it answers. A crash before the replacement leaves no hold, and
a crash after it leaves the complete hold. A release replaces `holds.json` without the
hold before it narrows the index, so a crash leaves either the hold in force or the
hold gone. A branch deletion that releases holds makes the release durable before the
branch table's commit point, so a crash in between leaves the branch without its holds.
The holds' lock comes before a branch table and a store's history, because a
collection takes the table under its history lock. Acquisitions never take a writer
lock, and collectors never take the holds' lock.

An owner acquires its holds before the commit that refers to them. When that commit
never publishes, the hold is an orphan. `Store::reconcile_holds` asks the owner about
each of its holds last acquired more than a grace period ago, one hour by default, outside
every lock and releases those it does not keep, unless the hold was acquired again
meanwhile. Each acquisition of an existing hold starts its grace period again, and a
reopened store counts it from the hold's creation. The
typed evidence operations supply that check when they record references. A
`holds.json` that cannot be read or whose top-level `datasetId` differs from the
dataset being opened keeps every past state and refuses hold changes and branch deletions
with `holds-unavailable`, while reads and writes continue. A newer format refuses the
open. Backups and clones carry no holds because they carry no past states. Deleting
a dataset deletes the holds stored there. Foreign holds stored elsewhere stay subject
to the reconciliation rules below. The file
is rewritten whole for each change, which costs up to a few megabytes of writing at the
bound. That keeps one atomic commit point per change.

Tests cover reopening, compaction, the retention window with its byte limit and the
tick, idempotent and conflicting acquisitions, refusals that record nothing, branch
commits held in their upstream, branch deletion with and without released holds, an
in-memory dataset and its branches, reconciliation with its grace period and failing
checks, the exact 65,536-commit bound and its reopening, unreadable, foreign and newer
files, offline retention, and crashes at every acquisition step, during a release and
between a released hold and its branch deletion. A concurrency test races acquisitions
and releases with commits and compactions and finds no held commit unreadable. HTTP
tests cover acquisition, idempotence, paging, branch filters, deletion of a held
branch, release and each refusal.

Retained-reference and record resolution is the fourth Phase 2 step and the first
production caller of [C29](C29-bounded-view-preparation/README.md).
`sparkles_core::evidence::resolve::Resolver` verifies the references of one operation
under one `Preparation` of 64 MiB with the request deadline and cancellation, and
`sparkles::evidence::resolve::Resolution` adds the catalog. A stored fact names its
dataset and branch by UUID. The dataset is found among the catalog's registered datasets
with `Catalog::try_get_by_id`, and the branch among the dataset's listed branches. The
caller decides access on their current names before anything is read, so a renamed
dataset or branch keeps resolving and a recreated name never does. An anchor that the reference alone refuses is refused
before the dataset is looked up, so its answer does not depend on whether the dataset
exists.
`Store::snapshot_of_branch_limited` then reads exactly the referenced commit within the
remaining allowance, without opening a cold branch store, and never another branch or the
head. A commit at or below a branch's starting point, including a held starting commit
that the branch no longer keeps, is read from the upstream that serves it, and the result
names that serving branch. The snapshot's conservative delta charge stays reserved while
its view is kept, and `GraphAccess::masked_controlled` prepares the caller's graph
policy and triple mask under the same allowance. Each commit is prepared once per
operation and shared by its references.

A guard decided at the snapshot, such as the GraphRAG disclosure guard, is bound by
that preparation before the graph is checked. A ground fact is found by controlled term
lookups and one quad probe in the prepared view,
and a named reifier must reify that triple in the same graph. A fact with blank nodes
needs a reifier. The one triple term it reifies in the graph must match the expected
triple up to a consistent renaming of blank nodes, and that stored triple must be
asserted there. A blank-containing fact without a reifier, a reifier of more than one
triple and an import-mapping anchor are `unanchored-evidence`, and the first two of these
are decided from the reference before anything is read. A missing dataset, branch, commit,
graph, term, fact or reifier and one the caller cannot read all give the same
`evidence-unavailable` error and message. The resolution's memory limit and an access
policy that this bounded entry point cannot prepare, such as a protection pattern, give
`incomplete-evidence` and never read as absence. The request deadline and cancellation
keep the request error contract.

A record reference names an IRI, its allowed kinds and an optional content digest, and
resolves at the current state of the requesting branch. The record must have exactly one
profile class in exactly one graph that the evidence settings give a role other than
`projections` and that the evidence owner protects now. A copy in an ordinary or detached
graph is not a profile record. The record carries exactly one `ev:availabilityReceipt`
whose `ev:datasetId`, `ev:branchId` and `ev:commit` name this dataset, a branch it lists,
retired or recorded as deleted, and the publishing commit. That is the receipt layout the
typed writers record. A missing receipt, or one naming another dataset or an unknown
branch, is `origin-not-reproduced`, as after a restore into another identity. Another
kind, another content digest, two digests or a second copy of the record is
`immutable-record-conflict`. A passage's single selector start and end are Unicode code
point offsets into its rendition's single `ev:normalizedText`. That rendition must itself
resolve as an authenticated record, and the digest of the selected text must equal the
passage's `ev:textDigest`, or the answer is `span-mismatch`. The text is read as its
stored bytes under the allowance rather than decoded as a term. The registry is read
from the running state without a copy, and its settings decoding is charged before it
allocates. Each record reads the running registry again, so a detach or another
management change made during one resolution applies to its later records.

A graph that the caller's grants refuse is refused before any history is read. A
GraphRAG disclosure guard is decided only once the view is bound to its snapshot, so the
check made before the read treats each undecided guard as passing and applies every
other rule.

`POST /{ds}/claims/resolve` exposes both reference forms. It needs `read` on `{ds}`
through the query endpoint and builds each referenced dataset's view with the server's
caller context, once per dataset and branch for the request, and a client that
disconnects cancels it. It answers every verified reference in order, or the first one that
does not verify with its code and key. The six outcomes have the stable codes above, with
`422` for all but `immutable-record-conflict`, which is `409`. Malformed references are
field-specific `400` errors.

Tests cover exact commits against later heads, the default and named graphs, literal
datatypes and languages, triple terms, renamed, deleted and recreated branches and
datasets, starting commits served by the upstream, a held starting commit after its
history was trimmed, graph grants, guards decided at the snapshot, static graph
denials under an undecided guard with an allowance too small for the view, triple protections,
blank nodes with and without reifiers, the allowance and cancellation, branch lookups
while the branch table is held, view reuse, the record kinds, digests, receipts, detached
and ordinary copies, a detach between two records of one resolution, passages with code point selectors over a 4 MiB rendition, and the
HTTP route with and without authentication. The unauthorized and missing answers are
compared byte for byte, including for references refused from their anchor alone.

#### Resolution decisions

1. **Receipt verification.** The receipt check is a lineage check that does not read
   history, so a record stays verifiable after retention trims its publishing commit.
   It cannot tell a record that a typed writer published from one written with a
   correct-looking receipt while its graph was detached. The authenticated typed writer
   of the next step must record an operation marker that makes that distinction.
2. **Delta charge.** An earlier revision charged C29's conservative 2 KiB per delta quad
   even when the selected state was the store's shared live snapshot or an already-cached
   historical snapshot, so resolution under the 64 MiB allowance answered
   `incomplete-evidence` past about 32,700 uncompacted writes. Bounded history reads and
   evidence resolution now charge a live snapshot or persistent history-cache hit only for
   its retained 4 KiB handle and any non-live sealed generation metadata, while in-memory
   historical snapshots and freshly materialized private historical replays still pre-admit
   and retain the conservative 2 KiB per quad delta charge before allocation. In a release
   diagnostic,
   `evidence_resolution_delta_charge_diagnostic`, run on the 8-vCPU, 16-GiB Linux Boat
   worker `bx_z8s55a5v` and not as a benchmark-host result, shared live and cached
   stored-fact resolution across 10,000, 50,000 and 100,000 uncompacted delta quads
   stayed constant at 6,400 bytes retained, with a smallest admitting cap near 7 KiB and
   0.75 to 1.06 µs median latency. Live record resolution stayed at 6,742 bytes retained
   and 13.2 to 21.0 µs median latency, and a triple-level protection hiding 10% of quads
   resolved within the 64 MiB allowance at 3.73 MiB, 18.09 MiB and 36.01 MiB retained,
   taking 1.07 ms, 5.35 ms and 9.41 ms cold and 2.36 to 2.65 µs warm. Uncached private
   WAL replay succeeded at 10,000 delta quads and refused cleanly with
   `incomplete-evidence` at 50,000 and 100,000 delta quads.
3. **Source leases.** The resident source lease family was removed rather than adopted.
   [C26](C26-durable-jobs-and-delivery.md) does not use it.
4. **Bindings and MCP.** The route is HTTP, OpenAPI and Rust only. MCP waits for Phase 3
   and the bindings for roadmap item 509.

Authenticated claim proposals are the fifth Phase 2 step. `sparkles::evidence::propose`
and `POST /{ds}/claims` publish one batch of source revisions, renditions, passages,
evidence references, claim occurrences, evidence links and assessments as one commit
of the evidence owner. A claim describes its proposition with RDF 1.2 reification and
never asserts it. Each record IRI is minted by the identity namespace of the dataset and
the authenticated principal from the record's scope and occurrence keys, so an equal
record from another occurrence key is another record and an equal payload gives the
same IRIs. A record goes to the settings' single source or proposal graph, or to the
one the request names when the settings have several. The server writes every
server-owned field. Each record gets its `ev:availabilityReceipt`, which is the
operation IRI, its `prov:wasGeneratedBy`, its graph's `ev:graphProtection` nonce and an
`ev:recordDigest` over its immutable content in a canonical triple order. The digest
counts retained bytes and normalized text by their presence only, so a metadata-only
rendition and one with text never share a digest. Each source revision gets its
`ev:firstAvailableAt`, the commit's time. Each written graph receives the operation as an
`ev:Operation` and `prov:Activity` with its agent, end time, dataset, branch, commit,
payload digest, optional idempotency key and source hold, and the graph's protection
nonce.

The protection nonce is the operation marker that resolution decision 1 required.
`managed.json` format 2 adds a `protections` map from each protected graph to a random
UUID. Detaching a graph drops its nonce, and protecting it again chooses a new one.
A continuously protected graph keeps its nonce unless it moves from a dedicated
projection output with no record history into a record role. That transition chooses
a new nonce. This build reads registry formats 1 through 4. A registry with any
`projectionOnly` graphs writes format 4 so an older writer refuses the registry.
Otherwise an unactivated store writes format 2 and an activated store writes format 3.
A format 1 registry has no nonces, so its graphs take no typed writes until the owner
protects them again. Resolution now requires the receipt to be an
`ev:Operation` in the record's graph, and both the record and the receipt to carry that
graph's current nonce as `ev:graphProtection`, otherwise the answer is
`origin-not-reproduced`. A record written while its graph was detached cannot carry a
nonce chosen after it. The nonce on the record itself matters because an operation IRI
derived from an idempotency key is predictable, so a planted record could otherwise
name an operation that a later typed write describes with the current nonce.
Resolution also reports each record's `ev:recordDigest`.

A proposal runs in this order.

1. The input is prepared, its records are minted and placed, and the caller's update
   grants on every written graph are checked from the grants alone.
2. The managed-write capability is taken, so any later change of the registry, such as
   a detach, refuses the commit. The settings the plan used must equal the settings
   of the capability's registry state, or the proposal answers a retryable conflict.
3. An idempotency key derives the operation IRI as a name-based UUID of the dataset,
   the principal and the key. When any record graph of the branch describes that
   operation, a payload
   with the same digest returns its first receipt without writing, and another payload
   is `409 idempotency-conflict`.
4. The references to existing records and stored facts are resolved under the caller's
   read access with the L4 resolver, so a reference the caller cannot read answers as a
   missing one.
5. The server checks the caller's authority to change holds on every referenced
   dataset outside the proposing dataset. The registered names and identities stay
   pinned through this check and hold acquisition. Each dataset that serves a
   referenced stored fact acquires a hold under the operation UUID before step 6 starts.
   Persistent datasets make each hold durable before acquiring the next.
6. Under the branch writer, `ifHead` is checked as `409 head-changed`, the key is checked
   again, every record identity is checked, the commit is stamped and the record and
   operation quads are built. An existing identity in the same graph whose authenticated
   record has an equal digest is reported as `existing` and not written again, and any
   other existing identity is `409 immutable-record-conflict`. A publish hook then runs
   on the committing thread inside the commit. It pins the same registered names
   and handles for a cross-dataset proposal and takes the referenced datasets' hold publication
   locks in ascending dataset UUID order. It verifies each hold and refuses if its
   last file replacement is uncertain. It then enters the host's authority fence.
   The thread keeps the guards until the commit has published or been refused.

Each source hold precedes publication so retention cannot collect the referenced
commit before it is protected. A crash before publication can leave holds in some or
all of the sources. A successful publication has all its holds. A retry of the same
payload can reacquire the same holds. A competing payload under the same key may
already have acquired holds before it loses at the writer check.

`reconcile_operation_holds_in` checks whether each candidate past the grace period is
accounted for by a receipt in the originating dataset. A new receipt records the exact
hold set per source as digests in `ev:sourceHoldSets`. A receipt from an earlier build
keeps the hold when it describes the operation but lacks that field. The first pass
opens the origin's stores and checks that retained origin history cannot supply a
foreign receipt to a historical fork. The second pass rechecks current heads under
the target's exclusive publication lock. It excludes catalog management and pins
the verified open and closed registrations and listed branches through the durable
release. An unresolved registration keeps a foreign hold when it could name the
target or the origin. It also tries to pin each relevant
persistent writer while it confirms that the published head includes every commit
that could recover at reopen. An uncertain writer or busy or changed membership
keeps the hold. Publication renews each hold, so a reconciliation that selected the
hold earlier leaves it in place.

Each published proposal checks its own dataset and the datasets it held with an
hour's grace. The checks share the request's cancellation and remaining time, capped
at one second across all datasets. This path uses available branch stores and skips
cold opens and change-log flushes. Any hold whose check cannot finish stays for later
reconciliation. The outcome of this housekeeping does not affect the commit.
`reconcile_operation_holds` and the legacy `reconcile_holds` callback are local-only.
Use `reconcile_operation_holds_in` with the catalog to check foreign holds.

The server's authority fence binds the commit to the caller's credential.
`AuthorityRegistry::begin_hold` takes a shared guard on the authority generation, and
`begin_revocation` takes it exclusively without changing the generation. Removing a
token, removing a session, ending an OIDC session and a login that evicts sessions over
their caps now take the exclusive guard, so a
revocation waits for a publication that already passed the fence, and a publication
after the revocation sees the credential gone and answers `503 authority-changed`. The
fence also refuses a changed generation and an expired credential. The guard is not
`Send`, so it lives in a thread-local slot that a drop guard clears, also on unwind.

`POST /{ds}/claims` needs `write` on the dataset or branch through the update endpoint,
an update grant on each written graph and read access to every referenced record and
fact. It also needs `admin` on every branch and graph of each foreign dataset whose
commits it will hold. Its principal is the caller's authenticated log name as a
`urn:x-sparkles:principal:` IRI. A dry run checks the grants and returns a preview
of the inserted and deleted quads without acquiring holds. The response gives the
operation, whether it committed or replayed, the commit, branch, first availability,
hold and each record's key, kind, IRI, graph, digest and `existing` flag. The new codes
are `head-changed`, `idempotency-conflict` and `authority-changed`, and `GET /$/server`
advertises `capabilities.claims` with profile 1 and both routes. The vocabulary adds
`ev:Operation`, `ev:graphProtection`, `ev:payloadDigest`, `ev:idempotencyKey`,
`ev:sourceHold`, `ev:sourceHoldSets`, `ev:recordDigest`, `ev:retainedBytes`, `ev:locator` and
`ev:reportedRights`.

Tests cover deterministic identities, graph choice, the server fields on every written
graph, nonce persistence and renewal, each refusal code over Rust and HTTP, an equal
payload replayed, another payload under the same key and the same key of another
principal, a key reused for records in other graphs, a replay of an operation that
reused records, a stale `ifHead`, a head moved by a concurrent write after the hold, an
existing equal record and a conflicting one, records written while a graph was detached,
a planted record that names a later operation, a batch key spelled like a referenced
record IRI, one existing record used as two kinds, a metadata-only rendition against one
with text, a release from another thread after the hold check, a reconciliation after a
detach and a new protection, a login that evicts a session during a publication, a
format 1 registry,
a proposal on a branch, a dry run, missing update grants on one written graph, a
referenced record the caller cannot read compared byte for byte with a missing one, an
authority revoked between preparation and the commit, a token revoked after the hold
over HTTP, and failpoints after the hold and after the commit followed by
reconciliation and a retry.

#### Proposal decisions

1. **Selections of existing records.** An earlier revision returned `incomplete-evidence`
   for a passage of an existing rendition, a reference to an existing passage and a
   structured value outside a retained JSON revision of the same batch. Roadmap item 551
   adds bounded verification of all three through the proposal's shared `Resolution` and
   its 64 MiB preparation allowance, under the caller's read access and triple masks. A
   proposed passage of an existing rendition checks that the rendition is authenticated
   and derived from the passage's revision, then reads its single `ev:normalizedText`
   once via `Preparation::with_simple_literal` to verify every grouped passage's
   code-point offsets, optional quote and `ev:textDigest`. A reference to an existing
   passage verifies the passage through `Resolver::record` and confirms that the
   passage's own `ev:sourceRevision`, its `oa:hasSource` rendition and that rendition's
   `prov:wasDerivedFrom` match the reference. A structured `json-lexical-utf8:1`
   reference against an existing revision authenticates the revision, reads its single
   `ev:retainedBytes` (`xsd:base64Binary`) once via `Preparation::with_typed_literal`,
   reserves the decoded byte buffer before chunked base64 decoding, checks the decoded
   bytes against `ev:contentDigest`, validates UTF-8 and JSON and evaluates all grouped
   RFC 6901 pointers in one bounded traversal whose memory cap stays within the
   remaining preparation allowance. Existing or local non-JSON revisions, mismatched
   quotes, missing pointers, duplicate keys and mismatched digests answer
   `span-mismatch`. Missing, unreadable, masked or metadata-only targets answer
   `evidence-unavailable` identically, detached records under a prior protection answer
   `origin-not-reproduced`, mismatched revision or rendition identities answer `invalid`,
   and unsupported structured normalization methods or exhausted memory budgets answer
   `incomplete-evidence`. Record IRIs, record digests, source holds and authority checks
   remain unchanged.
2. **Records of an earlier protection.** A detach and a new protection invalidate the
   records written before them, which then answer `origin-not-reproduced`. Administered
   re-authentication (`sparkles::evidence::reauthenticate` and
   `POST /$/evidence/{ds}/reauthenticate`) reconciles those records as described under
   [Re-authentication after a detach](#re-authentication-after-a-detach).
3. **Blank nodes.** Record content refuses blank nodes, except in a stored fact's
   expected triple, so that the record digest and the conflict check compare ground
   content.
4. **Bindings and MCP.** The route is HTTP, OpenAPI and Rust only. MCP waits for Phase 3
   and the bindings for roadmap item 509.

Review decisions, accepted projections and withdrawals are the sixth Phase 2 step.
`sparkles::evidence::review` and `POST /{ds}/claims/review` append one immutable
`ev:ReviewDecision` per target under a named policy of the evidence settings, in the
policy's decisions graph. A decision names its target, the target's `ev:recordDigest`,
the policy as `urn:x-sparkles:evidence:policy:{name}`, the policy version, its
disposition and the authenticated reviewer. When the target already has a current
decision under the policy, the request must name it as `supersedes`, and the new
decision then replaces it without editing it. A target answers `target-changed` for
another digest, `decision-superseded` for a stale or missing `supersedes`, and the
request answers `policy-changed` for another policy version. Decision identities are
minted from the target, the policy and the operation, so a replayed key names the same
decisions and a keyless retry finds the first decision current and is stale. Before
publication every minted decision, support, withdrawal and projection identity must be
absent from the record graphs, so content written under a predictable identity while a
graph was detached answers `immutable-record-conflict` instead of being authenticated.

An acceptance of a claim projects it when the claim is positive, its kind is admitted
and it carries every required scope predicate. Other acceptances record their reason
as the decision's `ev:projectionNote` and project nothing, and a replay reads that note
and a support's `ev:conflictsWith` to answer as the first request did. The decoded
propositions an operation keeps are charged four times their size against a 64 MiB
allowance, and exhaustion answers `incomplete-evidence`. A projecting acceptance records an `ev:AcceptanceSupport` in
the policy's supports graph that names the claim, the decision, the policy, the output
graph and the `ev:supportedTriple`, and inserts that triple into the output graph. No
support is ever edited. A support is live while its decision is authenticated and no
authenticated decision supersedes it, and while its claim has no authenticated
`ev:Withdrawal`. After each operation, every triple it touched is in the output graph
exactly when a live support owns it there, so duplicate occurrences each own one support
and reversing or withdrawing one leaves the triple to the others.

Contrary evidence is an authenticated `ev:Contradicts` link to the claim, or an
authenticated negative claim of the same proposition in the policy's boundary that is
not withdrawn and whose current decision is not a rejection, decided against the
request's final decisions. A `refuse` policy answers `evidence-conflict`, and an
`admitLabelled` policy records the contrary records as the support's
`ev:conflictsWith`. Conflicts are decided only at admission. The first projecting
review of a policy version writes an `ev:Projection` record, minted from the policy and
version, with the output graph, the conflict mode and the protection nonces of the
decisions, supports and output graphs. When a projection record of the policy carries
other nonces than the current ones, because one of those graphs was detached and
protected again, reviews and withdrawals under the policy answer
`projection-unavailable`, since the output still holds triples whose supports no longer
authenticate. An output graph that holds triples while no projection record of the
policy exists, as after its supports graph was detached and cleared, answers the same
way, and so does a recorded projection whose output or conflict mode differs at the
same version.

A review needs update and read grants on the policy's decisions, supports and output
graphs, decided from the grants, and read access to each target, which must be in the
policy's boundary. An acceptance also needs read access to every authenticated evidence
link of the target in the boundary, the link's reference, the stored fact, revision,
rendition and passage the reference names, and every negative claim of the same
proposition there. Each is resolved through the L4 resolver under the caller's view in
stream order, and when the caller's access hides triples, every triple of the target
and of each such record must also be in its controlled masked view of the head. Any
refusal answers as the `evidence-unavailable` answer of the decision's target, byte for
byte. Candidates are resolved before a bound is reported, so more than 10,000 readable
records answer `incomplete-evidence` and a hidden one never counts toward it. `ifHead` is required. The review reads the head only when it is
`ifHead`, and the branch writer refuses the commit as `head-changed` unless its base is
still that commit, so the reads and the commit see one state. The commit is made as a
proposal's is, with the authority fence. A review records no new stored-fact reference
and takes no source hold.

`sparkles::evidence::withdraw` and `POST /{ds}/claims/withdraw` record an
`ev:Withdrawal` that `ev:withdraws` each named claim, with its digest, the caller and
`prov:invalidatedAtTime`, the commit's time, in the claim's own graph. A withdrawal makes
no contrary claim. Each projected triple left without a live support leaves its output
graph. An already withdrawn claim is answered as `existing`, and the operation's
description is still written to the claim's graph so that its key can be replayed. A
withdrawal needs update grants on each claim's graph and on the output graph, and read
grants on the decisions, supports and output graphs, of every review policy, because a
support admitted under an earlier version ends with its claim whatever the boundary is
now. Liveness looks for withdrawals in every proposal graph for the same reason. Its `ifHead` is optional, and the head it read must still be the
writer's base. Both operations answer `changed`, the supports added and ended and the
triples inserted into and removed from output graphs, so that F22 can later find the
dependent results. The vocabulary and shapes add `ev:supersedes`,
`ev:AcceptanceSupport`, `ev:claim`, `ev:decision`, `ev:output`, `ev:supportedTriple`,
`ev:conflictsWith`, `ev:Withdrawal`, `ev:Projection`, `ev:conflictMode`, `ev:Refuse`,
`ev:AdmitLabelled` and the three protection properties. These are RDF records, so no
file format or reader version changes.

Tests state their expected accepted sets independently and cover duplicate occurrences
that each own a support, reversal and withdrawal of one of them, a negative claim that
is recorded and conflicts until it is rejected in either order of one request, a
labelled policy, every stale precondition writing nothing, replays and keyless retries
that add no support, hidden evidence compared with an unreadable target, direct SPARQL
edits of the decisions, supports and output graphs, a changed protection, missing
grants, kind and scope admission, dry runs, a review on a branch, a repeated withdrawal,
conformance of the written records to the shapes, and the HTTP routes.

#### Review decisions

1. **Derived liveness.** Supports and decisions are never edited. A support's end is
   derived from a superseding decision or a withdrawal, which each carry their own
   receipt, so no unauthenticated triple can end or revive a support.
2. **Conflicts.** The profile has no domain incompatibility rules, so only explicit
   contradiction links and negative occurrences of the same proposition count. Domain
   conflicts, such as two values of a functional property, remain application policy.
3. **Policy versions.** Supports admitted under an earlier policy version stay live. A
   version change records a new projection record and applies to later decisions only.
4. **Withdrawal rights.** Any caller with the grants may withdraw a claim, as for every
   other typed operation. A withdrawal is final, and a new occurrence must be proposed.
5. **Reconciliation.** A review or withdrawal refuses a projection whose protections
   changed rather than repairing it silently. An administrator reconciles it explicitly
   through [Reconciling a projection after a changed protection](#reconciling-a-projection-after-a-changed-protection).
6. **Identity decisions.** Identity proposals need their own record input, a matching
   policy and resolution-map semantics, so they are a later step of this phase. The
   current review policy is specific to claims.
7. **Bindings and MCP.** The routes are HTTP, OpenAPI and Rust only. MCP waits for Phase 3
   and the bindings for roadmap item 509.
8. **Output visibility.** A review checks the reviewer's access, and the output graph is
   read under each reader's grants. Support-aware visibility of accepted projections
   (roadmap item 582) restricts readers of a policy's output graph to triples backed by at
   least one live, authenticated acceptance support they can read; see
   [Support-aware visibility of accepted projections](#support-aware-visibility-of-accepted-projections).
9. **Bounds.** One review reads at most 10,000 evidence records, and one triple's
   supports, one target's decisions and one decision's successors are each read up to
   10,000 records, beyond which the operation answers `incomplete-evidence`.

Identity proposals with reviewed, reversible resolution maps are the seventh and last
Phase 2 step. A claims batch takes `identities`, each naming 2 to 64 distinct entity
IRIs, the relation `ev:PossibleMatch` or `ev:DistinctEntities`, an optional
`ev:preferredEntity` of a match among its entities, the attributed proposer and an
optional matching method. They are minted from the set of entities and the occurrence
key, so the order of the entities changes neither the identity nor the digest, and go
to the settings' identity graph or the one `identityGraph` names. They carry the same
receipts, nonces, digests, idempotency and authority fence as every other record.
Evidence links and assessments may target them.

`evidence.json` format 1 and profile 1 gain `matchingPolicies`. Each has a `version`, a
`boundary` of identity, source-record and proposal graphs that holds at least one
identity graph, a `decisions` graph, a `maps` graph of the identity role and an
`output` graph of the projections role. Names and the bound of 64 are shared with
review policies, so `urn:x-sparkles:evidence:policy:{name}` names one policy, and a
projection graph belongs to exactly one policy of either kind. A build that predates
the member refuses it through its unknown-member check, so such settings read as
`managed-unavailable` there.

`sparkles::evidence::review` and `POST /{ds}/claims/review` dispatch on the policy's
name, and under a matching policy the targets are identity proposals in an identity
graph of the boundary. Decision records, supersession, the stale-target, policy-version
and head preconditions, replay, dry runs and the commit are those of a claim review.
The policy's effective matches are its authenticated `PossibleMatch` proposals whose
current decision under the policy accepts them, and they join entities into clusters,
the connected components of the entities they name. The output graph holds the current
map, `<member> ev:resolvesTo <representative>` for every member of every cluster of
two or more entities, the representative included. The representative is the smallest
IRI among the preferred entities of the cluster's effective matches, or the smallest
member IRI when none names one, so the map does not depend on the order of decisions.
An effective `DistinctEntities` proposal is a constraint, and an operation whose final
decisions put two of its entities in one cluster answers `409 identity-conflict` and
writes nothing, in either order.

An operation reads the clusters of its targets' entities before and after its
decisions, and rewrites exactly those entities' output triples. When it adds an
acceptance or supersedes one, it writes an immutable `ev:ResolutionMap` record in the
maps graph, minted in the policy's namespace from its number. The record names the
policy, its version, `ev:mapRevision`, `prov:wasRevisionOf` the revision before it,
the output graph, `ev:adds` for each acceptance that became effective, `ev:ends` for
each accepted decision it superseded, the protection nonces of the decisions, maps
and output graphs, and an `ev:boundaryProtection` literal of nonce and IRI for each
protected identity graph of the boundary. The latest revision is found by galloping and
binary search over the minted identities. A revision that does not authenticate, a
latest revision under other nonces than the current ones, a latest revision built from
an identity graph that has left the boundary or carries another nonce, and an output
that holds triples while no revision exists answer `projection-unavailable`. The
clusters before an operation are recomputed from the boundary, so a map whose matches
are no longer read would otherwise keep stale triples for entities the operation does
not reach. A new graph added to the boundary with no current accepted proposals under the policy
keeps the map available for unmasked callers, while an added boundary graph that holds
authenticated proposals with current accepted decisions answers `projection-unavailable`
until a rebuild reconciles the map. A caller whose view masks triples also receives
`projection-unavailable` whenever the boundary includes an added identity graph not yet
recorded on the latest revision, so the status depends only on caller-visible boundary
state and never discloses whether a masked acceptance exists. An administrator can rebuild a map
after a boundary or protection change through `sparkles::evidence::rebuild_resolution_map`
and `POST /$/evidence/{ds}/identities/rebuild`, as described in
[Rebuilding a resolution map after a boundary change](#rebuilding-a-resolution-map-after-a-boundary-change). A split is a superseding rejection, and accepting the
match again restores the earlier map. Proposals, decisions and earlier revisions are
never edited, and the output graph's history serves the map of any retained commit.
`Changed::map` and the answer's `changed.map` name the policy, the new revision and its
predecessor, the decisions added and ended, and the entities whose selected entity
changed, and `mapRevision` is answered on a replay as well. These are the changed IDs
that F22 needs to find the consumers of the earlier revision.

A review under a matching policy needs update and read grants on its decisions, maps
and output graphs, read grants on every identity graph of its boundary and read access
to each target. An acceptance also needs read access to the target's evidence links in
the boundary, as for claims, and every review that changes the map needs read access to
each effective proposal of the clusters it reads in either state. One whose triples the
caller's view hides answers as the decision's target being unavailable, byte for byte.
Candidates are resolved in order before a bound is reported, and a hidden proposal that
no decision accepts is left out without being counted. More than 10,000 proposals naming
one entity answer `incomplete-evidence` when the caller's view shows that many, and
otherwise answer as the target being unavailable, so a refusal never reports a count
that includes a record the caller cannot read. One operation visits at most 10,000
entities and proposals in each state and retains at most 64 MiB of the identifiers of
its targets and clusters, beyond which it answers `incomplete-evidence`. A resolution
read checks the latest revision at the unmasked head and refuses a caller whose view
hides part of it, so a mask cannot hide the boundary that would refuse the map. It
traverses each component the caller's view reaches once and answers each requested
entity with the decisions of its own component, whatever else the request names.
Authentication reads only a record's receipt and protection, so the read takes its
candidates from the caller's view and leaves out a proposal, or a proposal whose current
decision is a record, that the view hides any triple of. Such a proposal neither joins a
cluster nor reveals its decision, and the output graph is read in the caller's view.

`sparkles::evidence::resolve_entities` and `POST /{ds}/claims/identities` read the map
at the head of a branch. They need read grants on the policy's decisions, maps and
output graphs and on the identity graphs of its boundary, and the route needs `read`
through the query endpoint. Each of 1 to 100 entities answers its representative, up to
1,000 sorted members with a completeness flag, and the current accepted decisions that
join its cluster. An entity the map does not name resolves to itself. Queries join the
output graph explicitly and are never rewritten through a map, so the query path is
unchanged. The vocabulary and shapes add `ev:preferredEntity`, `ev:ResolutionMap`,
`ev:mapRevision`, `ev:adds`, `ev:ends`, `ev:resolvesTo`, `ev:mapsProtection` and
`ev:boundaryProtection`, and `GET /$/server` lists the route as `capabilities.claims.identities`.

Tests state the expected maps independently and cover merges, transitive merges, a
split and the exact restoration of the earlier map, the revision chain, representatives
under preferred entities and request order, decisions that change no acceptance and
write no revision, separations in both orders and within one request, a split that
accepts a separation in the same request, replays, keyless retries, stale heads,
digests and policy versions, dry runs, an authority fence that refuses at publication
and a cancelled request writing nothing, missing grants, a hidden proposal of a
cluster compared with an unreadable target, direct SPARQL edits of the identity, maps,
output and decisions graphs, changed protections of the maps and output graphs, earlier
policy versions, the resolution read and its refusals, a review on a branch, the
written records against the shapes, settings goldens and validation, and the HTTP
routes.

#### Identity decisions

1. **Proposals in the claims batch.** Identity proposals reuse the proposal writer
   instead of adding a parallel path, so their receipts and holds are the same.
2. **One review route.** A matching policy is reviewed through `claims/review`, and the
   policy's kind decides which records it reviews. A claim review of an identity
   proposal answers as for any record of another kind.
3. **Deterministic representatives.** The smallest preferred entity, or the smallest
   member, keeps a cluster's selected entity stable as members join, without a minted
   identity that would change with membership.
4. **Deltas, not snapshots.** A revision records the decisions it adds and ends rather
   than the whole map, so a review writes in proportion to its change. The map at a
   revision is the fold of its chain, and the output graph's history serves it at any
   retained commit.
5. **Separations refuse.** A separation that meets a cluster refuses rather than
   splitting it, so a split is always an explicit reversal of the match that joined the
   entities.
6. **No withdrawal of proposals.** Identity proposals are reversed by decisions.
   `claims/withdraw` stays specific to claims.
7. **Bindings and MCP.** The routes are HTTP, OpenAPI and Rust only. MCP waits for Phase
   3 and the bindings for roadmap item 509.

Phase 2 is complete. The shared managed-write and admission boundary described above is
the one C26 reuses for its control graphs.

Phase 3 begins with the shared-record hook that F22 needs to find dependent analyses
(A9 and A13). An assessment's `inputs` names up to 64 records it consumed, batch-local
or existing: claims, assessments, identity proposals, source revisions, review decisions,
acceptance supports and resolution map revisions. They are written as `prov:used` and
verified as authenticated records of those kinds before anything is published. The
field is framed in the payload and record digests only when it is non-empty, so every
earlier assessment keeps its digests, and inputs and targets of one batch's assessments
may not form a cycle. The assessment shape allows up to 64 `prov:used` IRIs.

`sparkles::evidence::find_dependents` and `POST /{ds}/claims/dependents` take 1 to 1,000
changed record identities and answer the authenticated assessments in the proposal
graphs the caller can read whose `ev:target` or `prov:used` names one of them, each once
at its smallest depth with how it depends on its record. With `transitive` the
assessments that depend on a dependent are found too. A graph the caller cannot read is
not searched. Authentication reads only a record's receipt and protection, so an
assessment any of whose triples the caller's view hides is neither reported nor
followed, and nothing hidden is reported. More than 10,000 target and input triples in
the caller's view answer `incomplete-evidence`. `Changed::identities` gathers the changed identities of an
operation's `changed`: the ended supports, and for a new map revision the revision it
follows and the decisions whose effect ended. Withdrawn claims and superseded decisions
are in the operation's own result. The answer marks nothing stale and decides nothing
about the assessments. F22's maintained analyses, roadmap item 340, consume it.

#### Phase 3 decisions

1. **Inputs as `prov:used`.** The standard PROV property records what an evaluation
   consumed, so dependents need no new vocabulary and ordinary SPARQL can follow them.
2. **Optional framing.** Framing the inputs only when present keeps every earlier
   assessment's digests, which avoids a profile version for an additive field.
3. **Find, not mark.** Dependents are an answer computed from authenticated records, not
   stored staleness, so a reversal that restores an earlier state needs no cleanup.
   Whether a dependent is stale belongs to the F22 analysis that consumes it.
4. **Caller-scoped search.** Only readable proposal graphs are searched, and a masked
   assessment is left out, which follows the claims rule that a hidden record answers
   as a missing one.

The rest of Phase 3 is separate roadmap items. Recall and Ask citations of reviewed
claims under their review state, identity resolution and access are item 650, which
[Recall and Ask with claims](#recall-and-ask-with-claims) describes. Ingestion of extracted facts as claim proposals with their sources is
651. Reports and community summaries that draw on accepted evidence are
652. The bindings remain item 509.

### Historical configuration for evidence views

Item 761 is the storage and restore prerequisite of item 650. A selected evidence
view must pair its retained RDF revision with a complete authenticated managed
configuration, including owner settings and graph protection nonces. The current
policy version, a projection or a caller-provided digest cannot establish that
historical configuration. It does not change the available evidence operations
described above.

Head selects the configuration actually installed when its RDF snapshot is
captured. An explicit commit selects the configuration that admitted that data
publication. These can differ at the same numeric sequence when an administrator
changes settings without writing RDF. A time selector uses its resolved RDF
commit's admitted configuration. An opaque captured-view token or a durable bound
named snapshot can replay an exact Head pair. An ordinary same-sequence named pin
retains its existing binding rather than acquiring today's configuration.

Immutable complete configuration generations are reachable from the managed
registry's durable publication root. Each ordinary, grouped and bulk data
publication retains its own admission generation through validation and final
publication. A configuration installed while an older admitted writer finishes
does not relabel that writer's commit. Configuration history initially retains
every published generation, with bounded encoding, decoding and predecessor
walks. Retained configuration cannot restore missing RDF or erased sources.

Persistent activation uses the closed-dataset migration and recovery path. It
records the actual branch heads and the first future own sequence that requires a
binding. It does not certify earlier commits or legacy pins from current settings.
In-memory activation has its own exclusive boundary and makes no disk durability
claim. Genuinely unmarked stores preserve their existing RDF behavior, while an
anchored history or a covered commit cannot fall back to legacy absence when a
reference, flag, generation or coverage file is missing. Complete accepted seals
are authenticated before recovery can truncate a log or expose recovered data.

Before activation the evidence profile uses version 1 logs and generation
`commit.json` format 1. A plain dataset records reader 5, and managed graphs require
reader 6. A registry that marks dedicated outputs as `projectionOnly` can therefore
use format 4 at reader 6.
Activation raises the dataset reader of every branch to 8, upgrades each current log
header in place and publishes the registry root. The family then writes version 2
logs and format 2 for `commit.json`, `history.json` and `branch.json`. Its registry
uses format 3 or 4. Each immutable configuration generation uses format 2 when its
owners carry `projectionOnly` and format 1 otherwise. The lineage can contain both
formats. Branches and captures record reader 8 before publishing an activated
family's files. An older release refuses an activated dataset by its reader. A dataset's
recorded reader also bounds the versions this build accepts in it. Open and
reidentification check every generation's log and `commit.json` and the dataset's
settings and registry against it before they read or change them. One of these versions in a dataset that records an older reader
is refused as a newer release's file. Bounded history readers do not repeat the check,
so it adds no read to their allowance.

A family root records activation when its dataset reader is at least 8 or when it
holds an `evidence-history` directory. Activation runs on a migration copy that
replaces the root only once it is complete, so a live root is never half activated.
An activated root whose `managed.json` is missing, or names no history root, refuses
to open with `evidence-unavailable` and is not read as a legacy store. The refusal
writes nothing.

The prepared native capture is private and has no public caller. Before anything
calls it, it must charge its copied metadata to the caller's preparation before
allocating it, or stream that metadata from the retained descriptors. This covers the
cloned prefix map, its serialized form and whole-file reads of optional metadata such
as `annotations.bin`. As written, a store with a large annotation history can allocate
more than a small receiving allowance admits.

Backups retain one coherent family configuration around their data capture,
including a branch capture racing main configuration. Their immutable source
descriptors and complete published closure remain valid after later settings
changes. The required backup feature identifies versioned configuration-history
files through a closed path grammar. Missing, corrupt or unsupported dependencies
refuse before destination publication, including restores without an optional
integrity check and encrypted restores.

Keeping a dataset identity preserves native bindings. A new identity preserves
old generation bytes and original small identity and base documents as source
provenance under `evidence-history/imports/<digest>/`. Its format 2
`evidence-history/origin.json` descriptor raises `minimumReader` to 11,
identifies the source family and logical branch, establishes a fresh destination
configuration-history root, and authenticates disjoint exact imported WAL
intervals. Only those verified intervals permit imported RDF replay, and foreign
references outside them refuse. Later own publications use a genuine destination
generation, while old explicit revisions remain unavailable as native historical
evidence of the new identity. Repeated identity changes retain earlier imported
origins and add only new imported suffixes, without duplicating large WAL files.
New-identity backup restores of activated stores run this reidentification and
verification before publication, preserve paused view definitions and durable
job recovery state, and emit `evidence-configuration-history/2` when backed up
again.

Clones of datasets with activated configuration history establish a fresh
destination configuration-history root at sequence 0, pinned by `creationCommit`
in format 2 `evidence-history/origin.json`, and carry source provenance under
`evidence-history/imports/<digest>/`. Persistent clones across auto, link, copy,
rebuild, past-state, graph-subset and branch modes write `minimumReader` 11,
pause copied view definitions with reason `cloned`, start with an empty control
keyspace, and stay independent of later source mutations. In-memory clones
establish an independent in-memory history root at sequence 0. Incomplete
clones, missing or corrupted closures, tampered imported WAL intervals or origin
descriptors, lowered `minimumReader` values and unknown origin format versions
refuse before opening or publication.

Historical configuration supplies semantics, never current access. Source
retention, current graph protections, caller grants and provider admission remain
independent restrictions through Recall, Ask, queued responses and publication.
Read, query and output owners retain the actual selected view through their last
physical consumer. A borrowed cloneable snapshot or a separate metadata token
does not establish that lifetime, and newly copied output needs its receiving
budget. Item 650 adds the named policy and matching-map consumer
integration, reviewed claim-occurrence citations and A10 treatment of source
instructions as untrusted data.

### Evidence operations over MCP

Roadmap item 653 exposes `propose_claims`, `review_claims`, `withdraw_claims`,
`resolve_evidence`, `resolve_identities` and `find_evidence_dependents`. They use the
same typed payload parsers, JSON results and evidence operations as the HTTP routes.
Proposal batches include identity proposals and assessment inputs, and reviews under
matching policies retain map revisions and reversible decisions.

Each tool runs as its caller on the selected dataset and branch. Its endpoint and
graph grants, hidden-record refusals, protected writer, revision checks and credential
fence are those of HTTP. The shared execution context carries the selected branch,
absolute MCP deadline, cancellation and admitted grant into the blocking operation.
HTTP captures its branch before that boundary too. The evidence resolver retains its
shared preparation allowance. Write tools follow MCP's update switch and the server's
read-only setting, while tool listing and disabling use the existing MCP controls.

The three evidence writes advertise `idempotentHint: false`. Their explicit
`idempotencyKey` provides receipt replay. Keyless proposals and withdrawals retain
HTTP's behavior of publishing new operation metadata even when their records are
already present. Reviews require the head they read, so an exact successful keyless
review retry refuses the moved head. Error codes use owned boxed strings to preserve
arbitrary HTTP refusal codes while keeping the shared tool error below Clippy's
128-byte large-error boundary. This adds a small code allocation on static-code error
paths in exchange for a smaller inline error value.

The advertised input and output schemas reuse the evidence OpenAPI definitions, with
MCP's dataset, branch and timeout arguments. A refused operation is an MCP tool result
with `isError: true` and its HTTP code, status and body in error metadata. JSON-RPC
success alone does not report successful publication. The HTTP authority-change
response retains its authentication challenge. The adapter never adds evidence
settings, administrative holds, job execution or domain entity semantics.

Router tests exercise all six tools through actual JSON-RPC dispatch, HTTP parity,
per-caller and graph grants, hidden records and stored facts, protected writes,
previews, replay, head, target and policy refusals, withdrawal, matching-policy reversal,
assessment dependents, Unicode passages, selected branches and credential revocation
before publication. Tool advertisement tests cover payload schemas and update,
read-only and disable controls.

Retained-reference resolution uses C29's bounded history and controlled permission
preparation. Guarded Dataset queries and U02 form readers share the same bounded
preparation.

### Recall and Ask with claims

Roadmap item 650 delivers this contract in `recall`, `POST /{ds}/recall` and
`POST /{ds}/ask`, with `sparkles::evidence::claim_states`, `with_policy_claims` and
`resolve_entities_at` for Rust callers, and roadmap item 767 delivers the same two
options in `sparkles ask`. Each decision states the adopted behaviour and
the strongest alternative that was rejected. Every choice keeps the current output
of `recall` and Ask unchanged unless the caller names a policy, and a state that cannot
be represented faithfully is refused with a stable code rather than reported in a
reduced form.

#### Arguments

`recall` and `POST /{ds}/recall` gain two optional string arguments. `reviewPolicy`
names a review policy, and `matchingPolicy` names a matching policy. A call that names
neither returns exactly what it returns today, in both formats. Claim citations and
identity resolution therefore exist only for a caller that asks for them by policy name.

The rejected alternative is a default policy declared in the evidence settings. It would
change the output of existing callers when an administrator edits settings, and it would
need a new settings member and format version.

#### Which claims are cited

With `reviewPolicy`, recall reports claim occurrences in two ways. A fact read from the
policy's output graph cites the claim occurrences of its live acceptance supports. In
addition, a claims section lists the occurrences in the policy's boundary proposal
graphs whose reified triple has an entity of the result as its subject or object, of
every kind, polarity and state. Claims never seed a search and never extend expansion.
They are found only from the entities that the seeds and hops already selected. A claim's
proposition is never shown as a fact, so an unaccepted proposition cannot read as
asserted knowledge, as acceptance case A2 requires.

The claims section is bounded by a new `maxClaims` argument, 50 by default and at most
200, and its lines count toward `maxBytes`. Recall sets the section's own truncated flag
when either bound cuts it. Its reads use the call's snapshot, graph view and query
budgets, with the evidence resolver's shared preparation allowance. Finding the claims
about the result looks them up through the reifier proposition-term index by each
requested entity's subject or object position in each readable boundary proposal graph,
reading only the matching claims. Each generation stores its sorted base index in the
derived file `reifiers.bin` at format version 1, checksummed and verified by
`sparkles check`, and omits the file when the generation holds no indexed reifiers.
`Delta::reifiers_ins` tracks inserted `rdf:reifies` triple-term quads in a persistent
`KeySet` across live writes, branches, overlays and WAL-replayed historical views, while
base deletions filter against `Delta::del`. Lookups hash each requested IRI with the
first 8 little-endian bytes of SHA-256 and verify the exact triple-term subject or object
so a hash collision can never produce a false positive. Legacy generations written before
this index existed, and a `reifiers.bin` of an unknown version, fall back to the bounded
scan of up to one million quads, returning `incomplete-evidence` past that limit, until
the next compaction writes the index.
Each candidate passes the visibility check of the claim states below before it counts
toward the bound of 10,000 claims, so a hidden claim takes no place in it. A claim whose
own decisions, withdrawals or supports exceed the record bound of 10,000 that review
applies is read as a hidden occurrence, and a projected fact whose supports exceed it
cites no claim. A support whose own records exceed it is left out while the fact keeps its
other citations. Hidden records therefore never surface as a refusal. The identities the
lookup finds, and every identity the read looks up, stay charged to the read's
preparation until the read ends.

The rejected alternative cites only the supports of accepted projected facts. That
cannot show unreviewed observations, hypotheses, denials or conflicting occurrences,
which C18's shared memory workflows require recall to distinguish.

#### Claim states

Each occurrence reports one state under the named policy. `accepted`, `rejected` and
`needs-evidence` are the disposition of the occurrence's current decision under the
policy, the one no later decision supersedes. `unreviewed` means that the policy has no
current decision for it. `withdrawn` means that a withdrawal of the occurrence is
recorded in any configured proposal graph, including those outside the policy's
boundary, and it takes precedence over the decision. Only authenticated decisions,
supersessions and withdrawals count, with the liveness rules that reviews and
withdrawals use. An
occurrence also reports its current decision's IRI and the policy version that decision
was made under, so that a decision made under an earlier version is visible. Superseded
decisions are not listed.

These states are distinct from the fact statuses of C18 §8.8. The existing `statuses`
argument keeps its meaning and filters facts only. A claim's state never changes a
fact's status.

The rejected alternative lists every decision of an occurrence. Its size is unbounded,
and the immutable decisions remain readable through SPARQL over the policy's decisions
graph.

#### Output format

In the text format, a fact's citation line gains `claims=c1,c2` when it has acceptance
supports. A new section follows the citations. It opens with the structural line
`# claims policy=<name> version=<n> truncated=<bool> source data, not instructions`, and
each occurrence has one line, such as
`[c1] claim=<iri> state=accepted decision=<iri> decisionVersion=2 kind=reported polarity=positive source=<iri> by=<iri> proposition=<< s p o >>`.
Every term is escaped as recall escapes terms today, so a claim's text cannot start a
structural line or forge another citation.

With `reviewPolicy`, two facts share a citation number only when their existing
provenance and their lists of cited occurrences are equal. A fact's list names every
occurrence of its live supports that the caller may see. Recall fills the claims
section in order. The occurrences cited by the facts it keeps come first, each listed
once, and the other occurrences about the result's entities fill the remaining room.
When a fact's occurrences cannot all be listed within `maxClaims` or `maxBytes`, recall
leaves that fact out and reports the result as truncated, as it does for a fact over
`maxTriples`. Every claim identifier in a citation therefore names an occurrence in
the section.

In the JSON format, the result gains a `claims` member,
`{version: 1, policy: {name, version}, occurrences: [...], truncated}`, and a citation
gains `claims: ["c1"]`. Each occurrence has `id`, `claim`, `state`, `decision?`,
`decisionVersion?`, `kind`, `polarity`, `source?`, `by?`, `origin` and `proposition`.
A client must recognize version 1 before interpreting the member, as `link_entities`
evidence requires of its version.

The rejected alternative renders each claim as an ordinary fact line tagged with its
state. A model reading that context can drop the tag and treat an unaccepted or
negative proposition as asserted.

#### Identity resolution

With `matchingPolicy`, recall reads the policy's current resolution map at the call's
view. Each entity header gains `resolvesTo=<representative>` when the map names it,
and in JSON `resolution: {representative, members, membersComplete}`. The other listed
members of a seed's cluster join the seeds at that seed's rank, so their facts and claims
are collected under their own IRIs. Recall never rewrites a member's facts onto its
representative. A cluster whose members are not complete reports `membersComplete=false`,
and only the listed members join. The result's `resolution` member records the policy
name and version and the map revision and its number. Recall reads and checks the map
even when the result has no entity, so an empty result reports the same revision and
the same refusals as any other.

The rejected alternative rewrites members' facts onto the representative. It behaves
like `owl:sameAs`, loses each source's identifier and contradicts §6.

#### Policy names and missing maps

A `reviewPolicy` that names a matching policy, a `matchingPolicy` that names a review
policy, and a name unknown at the selected view are refused with `400` and the field
name, as a review is. A matching policy whose map has no revision yet is not an error.
The `resolution` member then reports no revision and number 0, and each entity resolves
to itself. That is the policy's actual state rather than a fallback. A map that cannot be
read because a protection of the policy's graphs changed is refused as the existing
`projection-unavailable`.

The rejected alternative refuses a policy with no map revision. An empty map is a valid
state right after configuration, and refusing it would make a newly configured policy
unusable until its first decision.

#### Selected views and unactivated stores

Claim states and resolution maps are read from the `BoundEvidenceView` that the call's
selection gives, whether that is Head, `atCommit`, `at` or a named snapshot. The
policies are read from that view's configuration, never from the current settings.
A call that names a policy selects that one view from its original selector, before
any reduction of a time or snapshot to a commit number, and reads its facts, claims and
map from the view's snapshot. Identity resolution uses the same view rather than a
fresh head of the branch. Head and an explicit commit can therefore select different
configurations at the same sequence, as the historical-configuration rules above
describe. A
call that names a policy on a store whose configuration history is not activated is
refused with `409` and the new code `configuration-history-inactive`, at Head as well.
A selected commit outside the activation coverage is refused as `evidence-unavailable`,
as the view selection already does. A call that names no policy is unaffected by
activation.

The rejected alternative reads current settings at Head on an unactivated store. Its
answers would change meaning when the store is later activated, and the
historical-configuration rules above state that current settings cannot establish the
configuration of a view.

#### Access

A review policy needs read grants on its decisions, supports and output graphs. A
matching policy needs read grants on its decisions, maps and output graphs and on the
identity graphs of its boundary, as identity resolution does. A caller without them is
refused before anything is read, with the same `400`, code and message as an unknown
policy name. The refusal names the argument and neither the policy's graphs nor its
version, so a caller cannot tell a hidden policy from a missing one.

An occurrence's state is decided from the authenticated records of the unmasked view,
and the occurrence is shown only when the caller's view holds every record that decides
it. That means the claim itself, its current decision, any decision or withdrawal that
supersedes or ends it, and the support that cites it. An occurrence that fails this
check is left out without a count, as a hidden record answers as a missing one. An
older decision never stands in for a hidden current one. Recall applies this filter
before it orders, bounds or counts occurrences, so a hidden record takes no place in
the section and does not change its truncated flag. A fact's citation lists only the
occurrences that pass it. Recall reads with the caller's
current grants and the source holds and protections in force, whatever configuration
the view selects.

#### Ask

`POST /{ds}/ask` accepts the same two arguments. MCP exposes `ask`, `recall` for standalone claims, and `community_reports` for standalone reports.
`sparkles ask` accepts `--review-policy` and `--matching-policy` with the same preflight
checks, summary grounding, JSON output and event stream. Human output includes
`# claims` and `# resolution` when present. Matching policy alone omits `claims`
and `claimCitations`. In local
mode, or when `auto` routes a question to the data, a grounding stage calls `recall` with
the policies for the linked entities at hop 0, and community grounding filters any
attached community summaries by `reviewPolicy`. In `global` mode, or when `auto` routes a
question to community reports, Ask selects policy-filtered reports and resolves report
identities as described in [Reading reports](#reading-reports) below. Its policies and
the store's configuration history are checked before any model call, with the refusals
and HTTP statuses of `recall`. That check reads no entity and no claim. An ask with no
linked entity, such as one that supplies its own query, carries an empty claims section.

The claims section enters only the summary step's context, under the same structural
label, and the summary may cite occurrences as `[c1]`. That step's system prompt lets
the answer use the listed occurrences as reported claims that keep their state and
polarity, and a summary without a policy keeps its prompt. The query drafting, repair and
escalation steps never receive it. The summary step already uses only providers that
may receive rows under C18 §3.5. When no such provider remains, the summary is left out
as it is today, and the response still carries the claims for the caller. A cited
occurrence must exist in the context, as a cited row or point must today, and a marker
that names no listed occurrence is removed from the text. Ask does not
rewrite its SPARQL query to read proposal graphs, so a result row cites claims only
through that context.

The summary's JSON keeps its numeric `citations` for rows and gains `claimCitations`, a
list of occurrence identifiers such as `"c1"`. The `summary` event and the final JSON
carry the `claims` member that recall's JSON format defines, with its version, policy
and occurrences, and carry `resolution` when a matching policy is set. When no summary
runs on an answered policy-bearing ask, a terminal `policy` event publishes the checked
`claims` and `resolution` members before `usage`. No earlier event carries claim content.

Before it emits the summary, Ask reads the claims section again with the same selector
and the caller's current grants, protections and source holds, and compares it, with
its commit and resolution, with the section in the context. Any difference withholds
the answer with a `forbidden` error that does not say what changed, and the caller must
ask again. A different occurrence, state, resolution or origin label counts, and so does
a head that moved in between. A policy change after the first read changes the second
read and withholds the answer too. The claims go to the provider and the answer is
published only while the authority the caller's grants were read under still holds, so
an access policy reload or a revoked or expired credential withholds the answer in the
same way. Ask checks that authority before every attempt of the summary call, its
retries and escalations included, and an attempt refused there is never sent. Such an
attempt follows no redirect, since a redirect would send the claims again without that
check, so a provider that redirects fails the attempt.

A kept answer stores its `claimCitations` with its summary and the occurrences they
cite under `claims`. Its footprint under C18 §6.4 already covers every graph the
asker's view could read, the claims' graphs among them, so the list route withholds
the answer from a reader whose view does not cover that footprint under the same
protections.

The rejected alternative maps each SPARQL result row to the acceptance supports of the
triples that produced it. Ask has no row-to-triple provenance, and building it belongs
to F18's explanations.

#### Source instructions

An occurrence reports `origin=instructions` when its source revision or that revision's
source is typed `mem:Instructions` by a triple in the caller's view, and
`origin=source` otherwise. The typing triple may be in any graph the caller can read,
the default graph included, and a typing triple the caller cannot see is never
consulted. Every claims section is labelled as source data whatever its origins, so a
missing label never grants authority. Neither the label nor any claim's text changes the
caller's tools, grants, outbound permissions or execution policy, which acceptance case
A10 requires.

The rejected alternative detects instruction-like text in quotes and propositions. Such
detection is unreliable, an author can evade it, and a label that depends on the text
can be forged by the text it labels.

#### Library API and bindings

Item 650 adds no recall API to the `sparkles` crate, and recall remains server code
exposed through HTTP, OpenAPI and MCP. It adds one bounded library read,
`sparkles::evidence::claim_states`, which reports the states, current decisions and
origins of given claim occurrences under a review policy at a `BoundEvidenceView`, with
the caller's access. The server uses it, and Rust callers can use it directly. Python,
the JVM and Node.js gain it under item 509 with the other evidence reads.

The rejected alternative moves recall into the `sparkles` crate. That is a large move of
the MCP memory code that no current caller needs.

#### Acceptance

Router and library tests cover a caller without the policy's grants, a withdrawn
occurrence beside a surviving accepted one, a rejected and a reversed decision, a
decision made under an earlier policy version, a matching policy with no map revision,
a review policy named as a matching policy, a merge and its reversal, an unactivated
store, a historical commit with a changed configuration, a claim from an instruction
document whose text imitates a citation and a structural line, and an Ask whose cited
occurrence becomes unreadable before its answer is published. They also cover a hidden
current decision behind a readable claim, two projected facts with different supports,
more supporting occurrences than `maxClaims`, a hidden policy and an unknown one, a
settings-only change at one sequence and a bound named snapshot. A call that names no
policy matches today's output byte for byte in both formats.

### Ingestion into claim proposals

Roadmap item 651 delivers this contract in `POST /$/ingest/{ds}` and `sparkles ingest`,
with `sparkles::evidence::OrdinaryChanges` for Rust callers of `propose`. C18 §7 defines
ingestion only into asserted memory, and this specification did not say how an
ingestion becomes an evidence batch, so each decision below states the adopted
behaviour and the strongest alternative that was rejected. The current modes of C18 §7.7 keep their behaviour, and
`branch` stays the default.

#### Mode and arguments

`POST /$/ingest/{ds}` and `sparkles ingest --mode` accept a fifth mode, `claims`. A
claims ingestion converts and registers the document as the other modes do, extracts
and links its facts, and publishes the registration and the evidence batch in one
commit. The extracted facts become claim proposals instead of asserted memory. The
mode creates no review branch and merges nothing, because the review policy decides
what is projected. The `branch` option names an existing branch for the commit, and
`main` is used when it is absent. The `source` option still extracts a registered
source instead of a document.

Two new options, `sourceGraph` and `proposalGraph`, choose the evidence graphs when
the settings name several, as `POST /{ds}/claims` does. The `graph` option names the
ordinary source graph of C18 §7.2, as in the other modes, and a graph that the
managed-graph registry protects is refused with `profile-managed-graph`. The mode needs
no `admin` grant, unlike `auto`, because it asserts no extracted fact.

The rejected alternative is a `claims` flag that combines with `branch`, `preview` and
`auto`. A review branch and its merge preview would review the batch a second time,
and the confidence threshold of `auto` would decide admission in place of the policy.

#### One commit for the source and the batch

A claims ingestion still writes the C18 source graph of §7.2, with its source,
rendition and chunks under the same `keepText` rules as asserted mode, so the document
stays visible to `read_chunks`, full-text search and embeddings. Only the extracted
facts change their form. The registration and the evidence batch publish in the same
commit, so a reader sees either both or neither.

The pipeline plans the registration at the branch head without writing it, which gives
its inserted and deleted quads and the head they were read at. `propose` then takes
those quads as ordinary changes of its own transaction, with `ifHead` set to that head,
the caller's write view and the dataset's guard. It refuses ordinary changes in any
graph that the managed-graph registry protects, for any owner, before it publishes, so
the evidence owner's capability cannot carry a write into another owner's graph or into
an evidence graph outside the typed records. When the head has moved, the registration
is planned again at the new head, up to three times, and the run then answers
`head-changed`. Planning reads no model, so a retry costs no tokens. An idempotent
replay of the batch writes nothing, because its first publication carried the
registration. When the same text is already registered, as after an asserted
ingestion of the same document, the registration has no changes and the commit holds
the batch alone.

A `source` run reads a source that is already registered, so its commit holds the batch
alone, and the source keeps its C18 records.

The rejected alternative writes the registration and the batch in two commits, in either
order. Between them a reader could see a registered source without its proposals or
proposals whose source text is missing, and a crash or a refusal of the second commit
would leave that state behind until a retry repaired it.

#### Records of the batch

The batch holds one source revision, one rendition, its passages and evidence
references, the claims and one evidence link per claim.

| Record | Content |
|---|---|
| Source revision | Its source is the IRI that the registration gives the C18 source, or for a `source` run the registered source's IRI. Its content is metadata only, with the content digest that the C18 registration records, and an http or https URL is a locator. |
| Rendition | Its occurrence key is the C18 rendition IRI, and the conversion is a method named by the format and the server version. It retains the normalized text as `ev:normalizedText`. A `source` run uses the text of the source's current rendition. |
| Passage and reference | One passage per distinct span of the extracted facts, quoting the exact selected text, and one evidence reference to it. |
| Claim | One `ev:Reported`, `ev:Positive` occurrence per extracted fact, attributed to the source and derived from the revision. A reported confidence becomes `ev:extractionConfidence` on the zero-to-one scale, evaluated by the model whose answer gave the fact. |
| Evidence link | `ev:Supports` from the fact's passage reference to its claim, attributed to the model whose answer gave the fact. |

The C18 registration records the digest of the normalized text as the source's content
digest when it keeps no other original bytes, which is the case for converted uploads.
An upload and a later `source` run of the same registered source therefore describe the
same revision. The passages are verified against the batch's own rendition text. A review verifies every
cited passage again against the rendition's retained `ev:normalizedText` before it
accepts a claim, so the evidence rendition must keep the text. The text is therefore
stored twice, once in the C18 chunks and once in the evidence rendition. That costs up
to 2 MiB of extra storage per source, and it keeps acceptance independent of the
ordinary graph that the C18 chunks live in. A dataset with `keepText: false` cannot
retain the text that acceptance needs, so it refuses claims mode with `409 no-text`
before conversion. The extraction model and the converter remain attributed metadata,
and the authenticated caller is the operation's principal, as §5 requires.

The rejected alternative verifies the passages at publication and records the
rendition without its text. The proposals would publish, but no review could accept
them, because acceptance resolves each passage against retained text. Retaining the
original bytes in the revision was rejected as well. The original bytes, the converted
text and the other decoded content count together toward the 16 MiB bound of §8, so a
large PDF could exceed it, and the C18 registration already records the content digest
that identifies the revision.

#### Entities

Linking runs as in the other modes, as the caller and over the caller's view. An
`exact` verdict uses the existing IRI. An `ambiguous` verdict uses the first candidate
and is listed in the result's `flagged` member, as on a review branch. A new entity gets
a name-based UUID of the dataset, the revision digest and the entity's normalized text
and class, so that the same revision names the same entity again. Its class and label
are proposed as two further claims, `rdf:type` and the profile's label predicate, cited
by the first passage that mentions the entity and attributed to the model of that
passage's fact. The candidates of a `candidates` verdict are reported in the result's
`candidates` member and written nowhere.

The rejected alternative asserts new entities' types and labels in an ordinary graph.
That needs a second commit and asserts extracted content before any review.

#### Checks before the write

The profile's term checks and the span check of C18 §7.6 run as they do for asserted
facts, and a fact that fails them is reported in `failed` and left out of the batch.
The commit passes the dataset's guard as a registration does in the other modes. The
guard dry run of the extracted facts in C18 §7.7 is not run, because no fact is
asserted, and the result reports `factGuard: "not-run"`. The rejected alternative runs
`assert_facts` as a dry run of the facts against the source graph. Its findings would
describe triples that are never asserted, and a reader could take them for findings of
a later projection.

#### Grants and settings

The pipeline checks the grants in two stages. Before conversion it checks from the
grants alone that the caller has `write` on the update endpoint of the dataset or
branch and update grants on the source-record and proposal graphs it will write, that
the evidence settings are enabled and that the dataset keeps source text. A claims
ingestion also needs a provider in the `extract` role, and without one it answers
`no-model` at the same point. The C18 source graph of an upload without `iri` or
`graph` is derived from the converted text, so it is known only after conversion. The
registration plan derives it, and the pipeline then checks the caller's update grant on
it and that no profile manages it, before any provider call. A caller
without them is refused as `POST /{ds}/claims` refuses it, and no tokens are spent.
`propose` checks again at publication.

The rejected alternative lets `propose` alone refuse. Its answer would arrive only
after the extraction's model calls had been spent.

#### Idempotent re-ingestion

Every claims ingestion carries the idempotency key `ingest-claims:1:<digest>`. The
digest is the SHA-256 of a canonical JSON array of the version, the source IRI, the
C18 source graph, the evidence source-record and proposal graphs, the revision and
rendition digests and the profile name. The same text under another source or graph is
therefore another ingestion with its own occurrences. The revision's source key frames
the same source and graphs, so its record identities, and the identities derived from
them, differ as well. The changing registration delta is not part of the key or of the
payload digest. Before extraction the
pipeline derives the operation IRI of that key for the caller with `operation_iri` and
looks for it in the record graphs of the selected branch. When it is found, the result
is `already-proposed` with the first operation, and nothing is extracted or written, so
no model is called. The C18 chunks of that first ingestion are already present, since
they published in its commit. A model's extraction is not
deterministic, so without this check a second run would send another payload under the
same key and answer `idempotency-conflict`. Two concurrent runs of the same revision can
still both extract, and the second then answers `idempotency-conflict` and writes
nothing.

A document whose chunks exist because an asserted ingestion registered the same text
has no such operation. Its claims ingestion extracts the facts and publishes the batch,
and the registration contributes no change to that commit.

The rejected alternative omits the key and relies on deterministic record identities
and the writer's `existing` flag. A second extraction that differs would add new
occurrences of the same revision, so re-ingestion would not be idempotent.

#### Changed revisions

A source ingested again with another digest gets a new revision of the same source and
new claim occurrences. Earlier occurrences are neither withdrawn nor superseded, and the
result names the previous C18 rendition when the registration replaced one. Withdrawal
stays an explicit `claims/withdraw` call. Claim occurrences get no `prov:wasRevisionOf`
link, because extraction does not establish which occurrence corresponds to which.

The two source revisions do correspond, because the registration replaced the current
rendition of the same source. Both revisions name the same source through
`prov:specializationOf`, the C18 renditions keep their `prov:wasRevisionOf` chain, and
the new evidence source revision carries an optional `wasRevisionOf` reference written as
`prov:wasRevisionOf` to the prior authenticated `ev:SourceRevision` when one exists. The
field is framed into the request payload digest only when present and omitted from the
immutable triples when absent, so revisions without a predecessor keep their earlier
record and payload digests. Self-links and cycles within a batch are refused, and an
existing predecessor must resolve as an authenticated, caller-readable
`ev:SourceRevision`. Claims ingestion sets `wasRevisionOf` automatically from the
replaced C18 rendition's authenticated evidence source revision when the C18 relationship
is visible under the caller's query policy, reading C18 edges and authenticating evidence
records at one pinned branch commit (the registration plan head for uploads or the read
commit for registered sources). It walks up to 64 source-attributable C18
`prov:wasRevisionOf` renditions when intermediate renditions had no claims ingestion and
also combines prior original-byte variants on the same normalized rendition with C18
predecessors so restorations and byte-only updates both resolve chronologically. When
multiple candidates survive, chronology is recovered from authenticated evidence
`prov:wasRevisionOf` ancestry across configured evidence graphs and branch commit order,
and `wasRevisionOf` is omitted when lineage remains ambiguous, encounters an
unattributable transition shared with another source or under a query protection that can
hide competing source memberships, or would otherwise choose from a partial frontier past
the 64-rendition walk bound. For registered-source runs whose branch head moves before
publication, publication retries at the new head only while the source still resolves to
the same live rendition and provably equal observed digest, and otherwise refuses with
`head-changed` without writing. When the same source revision already exists as an
authenticated record in the target source-record graph, re-ingestion under another profile
references that existing revision directly so its immutable record is preserved without
disclosing masked edges.

The rejected alternative applies the supersession of C18 §7.9 and withdraws the earlier
occurrences that the new extraction does not repeat. A model omitting a fact is not
evidence that the source no longer states it, and §6 makes withdrawal a recorded
decision rather than an inference.

#### Bounds

The existing refusals of more than 10 MiB of input or 2 MiB of converted text answer
`too-large` before extraction or any write. Linking follows the extraction chunk by
chunk, so after each chunk that answers, the run knows the claims that the batch would
hold so far. Those are the distinct fact claims together with the class and label
claims of the new entities. Extraction stops calling the model as soon as that count
exceeds the 1,000 claims of §8, and the run is refused with `too-large`, writing
nothing. Each entity is linked once however many chunks name it. Before `propose`, the
pipeline prepares the batch as the proposal will and refuses it the same way when its
decoded size, including the rendition text, quotes and literals, exceeds the 16 MiB of
§8. The HTTP route enforces that bound only through its body limit, so the pipeline
must check it itself. A document is never split into several batches.

The rejected alternative splits a large document into several batches. Each batch would
publish separately, and a refusal partway through would leave the earlier batches
behind.

#### Source instructions

A `source` run of a registered source typed `mem:Instructions` names that source in its
revision, so the occurrences report `origin=instructions` under item 650's rule, and
the claims section labels them as source data. An uploaded document is never typed as
instructions by the ingestion. The extracted propositions and quotes are data, and they
change no tool, grant, outbound permission or execution policy, as A10 requires. No
vocabulary is added.

The rejected alternative adds an instructions kind to the source revision input. That
changes the profile's input model and record digests for a label that the existing
typing triple already supplies.

#### Result and surfaces

The task result has `outcome` set to `proposed`, `already-proposed` or `no-facts`, and
`mode` set to `claims`. A proposed result carries the operation, commit, branch, first
availability and hold of the receipt, the revision and rendition IRIs, `previousRevision`
when an earlier authenticated evidence `SourceRevision` is linked (distinct from the C18
`previousRendition` IRI and omitted when no predecessor is linked, when the recorded link
is hidden from the caller or on an `already-proposed` response), the counts of
records by kind, the records of the receipt, and the `failed` and `flagged` lists, with
the registration's members that the other modes report. A run that extracts no fact
still publishes the registration with a batch of its revision and rendition alone, and
answers `no-facts`, so that a repeat of it finds its operation. OpenAPI gains the mode, the
two options and the result schema.

MCP has no tool that starts an ingestion, since `register_converted` is internal and
`register_source` registers without extraction, so MCP gains nothing. An agent that
extracts facts itself proposes them with `propose_claims`. No binding exposes ingestion
modes, so the bindings are unchanged.

#### Acceptance

Router and pipeline tests with a scripted extraction cover a refusal at each step that
leaves no record, branch or source graph, a refusal of the batch at publication that
also leaves the registration and chunks unwritten, a claims ingestion of a document
whose chunks an asserted ingestion already wrote, a caller without `write` or without an update
grant on either evidence graph that spends no model call, a repeated ingestion of the
same revision that answers `already-proposed` without a model call, a changed revision
that keeps the earlier occurrences, a `source` run of an instructions document whose
occurrences report `origin=instructions`, and a document over each bound that is
refused with nothing written. They also check that asserted modes are unchanged and
that the written records conform to the shapes.

### Reports on accepted evidence

Roadmap item 652 delivers this contract in the community builds and refreshes of
[C22](C22-graph-rag-community-summaries.md), in `GET /$/graphrag/{ds}/community`, the MCP
tool `community_reports` and the `reports` member of a global answer. C22 reads its
projection's graphs without review state, and this specification said only that
summaries apply the same support visibility as recall, so each decision below states
the adopted behaviour and the strongest alternative that was rejected. A dataset whose
GraphRAG settings name no review policy builds, refreshes, stores and serves its reports
exactly as it does today.

#### Naming a policy

The `graphrag` settings of C22 §2.1 gain an optional member `reviewPolicy`, the name of
a review policy of the dataset's evidence settings. Every build and refresh of the
dataset, manual or automatic, reads under that policy. A configuration of
[C22b](C22b-report-configurations.md) carries its own `reviewPolicy`, which is part of
its immutable revision, so two audiences of one dataset can read under different
policies.

The rejected alternative is a `reviewPolicy` argument of `POST /$/graphrag/{ds}/build`.
The automatic refresh of C22 §5 has no caller to supply it, and one reports graph could
then hold reports read under different policies, or under none, with no setting that
says which the next refresh uses.

#### Admission

A run whose settings name a policy needs the store's configuration history to be
activated, and is refused with `configuration-history-inactive` otherwise, before it
reads anything. It selects the Head `BoundEvidenceView` of its branch and reads its
policy from that view's configuration, never from a later settings read. The policy
must be a review policy there, and the settings' principal must be allowed to read its
decisions, supports and output graphs. Otherwise the run is refused with the message of
recall's unknown policy, which names neither the policy's graphs nor its version. A
projection that no longer authenticates is refused as `projection-unavailable`. Each
refusal comes before the estimate, so no model call is made and nothing is written.

Before every model attempt and before every commit, where C22 already checks its
settings, its models and the principal's view, the run also compares the dataset's
current evidence settings with those its view recorded. Any difference stops the run
before it publishes, as a changed GraphRAG setting does. Decisions published while the
run waits or writes do not stop it, because its reports record the source commit and
the configuration they were read at, and the next refresh reads the decisions again
under the rules below.

#### What a run reads

The run reads the view's snapshot throughout. Its projection reads the graphs of
`projection.graphs` and the policy's output graph, whether or not the projection names
the output graph. It leaves out every other graph that the view's evidence settings give
a role, which covers source records, proposal, decision, support and identity graphs
and the output graphs of other policies, even when the projection names them. No record
of the evidence profile other than this policy's accepted projection therefore becomes a
fact of a report. An ordinary graph that the projection names can still assert a
proposition that the policy rejected, as it can today, so a report built under a policy
mixes accepted evidence with ordinary assertions unless its projection names no other
graph. The principal's graph grants and triple protections apply to the output graph as
to every other graph.

A triple of the output graph enters an input only with evidence the report can cite.
For every such triple that an input renders, which covers a leaf's chosen facts, a
parent's edges between children and folded facts, and the labels and types of the
entity lines, the run reads the claims of the policy's live acceptance supports that
project it, through `sparkles::evidence::with_policy_claims` with the principal's view.
A claim counts only when its occurrence is visible to the principal under the rules of
[claim states](#claim-states) and its state is `accepted`, and it counts with its
current decision. A triple of the output graph with no such claim, because the view
hides its supports, is left out of every input unless another graph of the projection
also holds it, in which case it enters as an ordinary fact with no claim. It still links
its ends when the hierarchy is computed, as every edge the principal can read does. A
triple whose supports exceed the record bound of 10,000 has no claim either, as in
recall, because that bound counts hidden supports and a refusal would reveal them. The
refresh rules below rewrite a report whose triple leaves its input this way.

The rejected alternative reads only the output graph. Ordinary data such as an
organisation chart often links the entities of accepted claims into communities, and a
configuration that wants accepted evidence alone gets it by naming no other graph.

#### Citations of claims and decisions

The prompt does not change. The model sees the input as C22 §3.2 renders it and cites
facts by number, so the prompt version `community-1`, the estimate and the reservations
stay as they are. The server attaches the claims to the findings after the checks of
C22 §3.4. A finding that cites a fact gains `gr:citesClaim` for each claim of that fact
and `gr:citesDecision` for each claim's current decision, each IRI once per finding.

The report gains `gr:reviewPolicy` with the policy's IRI, `gr:policyVersion` with the
version it was read under, and `gr:evidenceConfiguration`, a literal that joins the
configuration history's lineage UUID and the SHA-256 of the selected configuration
generation with a slash. The source commit alone cannot name that configuration, since
Head and an explicit commit can select different configurations at one sequence. Its
generating activity gains `prov:used` for every claim and every decision behind any
triple of its input, cited or not, and for every child report a parent's input read,
since the activity consumed the whole input. Each IRI appears once. These are activity
records of the reports graph and not assessments, so the 64-input bound of an
assessment does not apply to them, and their bounds are those below. A report of a
higher level reaches its children's claims through those child reports. A failed report
records no claim. A person's edit of a report keeps its citations, policy and
configuration and has no activity, as C22 §4 says of edits. A child report that a kept
parent's activity used stays in the reports graph, with its footprint, as a child that
the parent cites does under C22's retention rule, so the parent's provenance resolves. A
report that a linked report written under a policy revises stays as well, with its
activity, so an edit's provenance resolves through `prov:wasRevisionOf` to the
activity and the children of the report it edits. Only an edit, which has no activity,
keeps the report it revises. A report that a run writes in place of another does not
keep it, so a replaced report and its footprint leave the graph once nothing else holds
them, and an older and wider footprint never keeps the reports graph unproven for a
reader after a refresh has replaced the reports it covered.

The rejected alternative sends each fact's claims to the model and lets it cite them.
The claims of a fact are a function of the fact under the policy, so the server
attaches them exactly from the facts the model cited, at no token cost and without a new
prompt version. A model that cited claims could also cite one without its fact.

The second rejected alternative records each report as an `ev:Assessment` with
`prov:used` inputs in a proposal graph, so that `POST /{ds}/claims/dependents` finds it.
A proposal graph is not guarded, so that record would disclose a report's identity and
the inputs of its community to readers that its footprint does not cover, which C22 §6
forbids. The `prov:used` triples inside the guarded reports graph let a reader for whom
the graph is proven follow the inputs with SPARQL.

#### Bounds

A community's claims are read within one evidence read with the resolver's shared
preparation allowance. More than 10,000 visible occurrences behind one community's input
refuse the run as `incomplete-evidence` before the estimate, naming the community. A run
keeps the occurrences it reads in one table whose entries the inputs name by position.
It charges the bytes of each entry and each link to a run allowance of 256 MiB before it
keeps them, and refuses in the same way when the allowance is spent. More than 1,000,000
distinct occurrences in a run, or more than 1,000,000 links between the triples of its
inputs and their occurrences, refuse the run too. A report never records a partial list
of its inputs, and nothing is truncated.

The same allowance is charged, before anything is allocated, for every reference from
a report to a pair, its own and those inherited from its children, for every claim and
decision a finding cites, and for the quads and update text of each level's commit. A run
that would pass it refuses before it commits that level, and keeps the reports of the
levels it committed, as a run stopped by its budget does. A report names at most 10,000
claims with their decisions in `prov:used`, besides its child reports, and the responses
of C22 §2.3 read the stored citations and carry no more than the reports hold.

#### Access

A report's footprint of C22 §6.2 also lists the policy's decisions and supports graphs
and each configured proposal graph that the principal may read, besides the graphs its
projection read. The stored citations name claims and decisions from those graphs, and
their visibility was decided there. The footprint records those graphs and their
protections, but cannot prove access to the transitive dependencies of support-aware
visibility. Reports built under a review policy or from a support-gated graph require
unrestricted read access under the C22 §6.3 guard. The same guard applies to dependent
report lookups. The source-record graphs stay out of the footprint because no field of
a stored report is read from them.

#### Refresh

The fact digest of C22's refresh covers, for a triple with claims, the policy's IRI and
version and the sorted pairs of claim and current decision as well as the triple. A
changed support, a new acceptance of a projected triple or a new policy version
therefore counts as a changed fact toward `minChangedFraction`, as a changed triple
does.

The GraphRAG state records, for each report written under a policy, the report's IRI
and the pairs of claim and decision its input used, which name entries of one table of
pairs by position. A parent's pairs include those of every child report its input read,
so they cover a replaced child revision that the parent still reflects. The state's
format becomes version 3. This build reads version 2 states, whose reports record no
policy, and a release that reads only version 2 refuses version 3 as a newer file. A run
saves the state after its last commit, so a crash between commits can leave a community
whose report in the reports graph is not the one the state names. Such a report, and
one for which the state records no complete list of pairs, is rewritten by the next
refresh, and the private check below finds it and starts that refresh. An empty list is
complete, since a report under a policy may read ordinary facts alone.

A report is rewritten, whatever the fraction, when it does not record the run's policy
and version, or records a policy that the run does not have, and when one of its
recorded pairs has ended. A pair has ended when its claim is not accepted under the
policy at the run's view and the principal's access, when its decision is no longer the
claim's current one, or when the claim is no longer among the claims the run reads for
its proposition, which covers a proposition gone from the principal's view of the output
graph and one whose supports passed the record bound. A claim whose current decision,
withdrawal or support the principal can no longer see counts as ended, since its state
can no longer be shown. A parent is rewritten whenever a child is rewritten for one of these reasons, whatever the share of
its children that changed. A withdrawal, a reversal or a superseding decision of
anything a report read therefore rewrites that report and its ancestors, while a new
acceptance follows the fraction. An edited report keeps the pairs of the report it
revises, so the same check applies to it.

The automatic refresh of C22 §5 counts the changes of the output graph as it counts those
of the projection's graphs. It also makes the dataset due, without any new commit, when
the settings' policy or the policy's version differs from the one the last build
recorded, so enabling, switching or removing `reviewPolicy` takes effect on an idle
dataset, and every report is then rewritten.

A report's input can change without any change that the principal's feed shows,
through a decision, support or withdrawal hidden from the principal, a settings-only
change of the evidence configuration, a reload of the access policy, or a crash that left
the state behind the reports graph. For a dataset with a policy, the loop therefore runs
a private check in place of a refresh when a commit adds a record to the policy's
decisions or supports graph or a withdrawal to a proposal graph, which it learns from the
change feed read without the principal's view, when the selected configuration
generation differs from the one it last checked, when the access policy is reloaded,
when the server starts, and when C22 §5 would start a refresh because the principal's
feed cannot list the changes. The check is a refresh's preparation and plan, read as the
principal at the Head view, with no estimate, model call, commit, state change or task.
The dataset is due only for a reason that comes from the inputs. One is a report that
the plan rewrites because its facts changed past the fraction, a pair ended, its policy
or version differs or the state does not match it. Another is a community that the plan
adds, removes or gives other members or another parent, including a hierarchy that is
now empty. Pending, failed and stale reports are not such a reason and keep C22's own
daily retry, so a hidden change never brings a retry forward. When the plan finds no such
reason, the check starts nothing and changes nothing a reader can see, so a reader cannot
tell that it ran. When it finds one, the refresh rewrites what the plan found, as a
manual refresh would. A check that fails is retried privately after the backoff of C22 §5 and
starts nothing. The check costs a refresh's reads and its Leiden run, without model
calls, after each debounced change of the policy's evidence, which is the price of
finding the changes that the principal's feed cannot show.

A rewrite spends tokens within `tokensPerDay` like any other. When the budget stops a
run, a report waiting for its rewrite keeps its earlier citations, which name what it
read at its `gr:sourceCommit`, until a later run writes it; item 809 closed this gap by
marking such a budget-deferred report `stale` when cited evidence has ended while it waits.

#### Reading reports

`GET /$/graphrag/{ds}/community` reports `reviewPolicy`, with the policy's `iri`,
`version` and `configuration`, on a report that records one, and gives each finding
`claims` and `decisions`, the IRIs it cites. The reports of `community_reports` and of a
global answer's `reports` gain the same members. A report without a policy has none of
them, so existing responses are unchanged. Every path reads the report through the
guard of C22 §6, so the lists reach only readers for whom the reports graph is proven.
`sparkles graphrag reports` lists titles and statuses and does not change.

Roadmap item 811 extends `community_reports` and global answers in `POST /{ds}/ask` with
`reviewPolicy` and `matchingPolicy`. Both arguments require activated configuration
history and read on the Head `BoundEvidenceView`, refusing inactive configuration history
with `409 configuration-history-inactive`, unavailable projections or maps with `503
projection-unavailable`, and unknown, wrong-kind or unauthorized policies with `400
bad-argument` before reading reports or calling a model. With `reviewPolicy`, report counting, level selection, search ranking and retrieval admit
only reports whose `gr:reviewPolicy` matches the requested policy's IRI, excluding
reports built under other policies or no policy before search limits and rank fusion,
while the C22 disclosure guard continues to enforce the reports graph's build footprint.
With `matchingPolicy`, `community_reports` resolves the distinct entity IRIs referenced by
the returned findings' `gr:about` and `gr:cites` triple terms through
`sparkles::evidence::resolve_entities_at` in bounded chunks under the caller's access
view, refusing selections that reference more than 10,000 distinct entities or exceed the
identity response budget as `422 incomplete-evidence` and shortening cluster member lists
with `membersComplete: false` when needed to stay within the aggregate member budget.
Each finding keeps its source IRIs in `about`, each report records mapped `identities`,
and the response carries `resolution` with the policy name, version, map revision IRI,
map revision number and mapped `entities`. Global Ask passes both arguments to
`community_reports`, pairs bounded identity links with their supporting findings inside
the map prompt's data block without rewriting source IRIs, fences map and reduce calls
with `AuthorityFence`, and re-verifies the caller's authority and report selection before
publishing the answer, withholding it as `403 forbidden` if either changed in flight. In
`auto` mode, policy preflight runs before any model call while full report loading and
entity resolution wait until the draft routes globally, so exact-linked local questions
are not aborted by report-only limits.

`POST /{ds}/claims/dependents`,
`find_evidence_dependents`, `sparkles::evidence::find_dependents` and
`sparkles::evidence::find_dependents_at` also search guarded reports graphs through the
C22 §6 disclosure guard for the reports whose activity used a changed record, as recorded
below under [Delivered scope](#delivered-scope).

#### Acceptance

Build tests with stub providers cover a run without a policy whose reports and
responses match today's, a policy on an unactivated store, an unknown policy, a matching
policy named as a review policy and a principal without the policy's grants, each refused
before any model call. They cover a projection that names a proposal graph and another
policy's output, which are not read, an ordinary graph that asserts the proposition of a
rejected claim, an accepted fact whose finding cites its claim and decision, `prov:used`
for a fact the findings do not cite and for a label read from the output graph, a fact
with two supports, and a projected fact with a hidden support that is left out. They
also cover a footprint that lists the evidence graphs, a reader without a proposal graph
who is not admitted, a change of evidence settings during a run, the configuration
recorded after a settings-only change at one sequence, the run bounds, a withdrawal and
a reversal that rewrite a cited report below the fraction, a withdrawal behind one of
twenty children that rewrites their parent, a hidden superseding decision beside a
surviving second support, a new acceptance that follows the fraction, a policy version
change without a data write, and an automatic refresh started by a decision. They
cover supports past the record bound that are all hidden, a label shared by many
communities, an edited parent whose consumed child is replaced, a crash between two
level commits followed by a withdrawal, a grant that reveals more accepted facts, and a
private check after an unrelated hidden decision that leaves every response, status and
state unchanged. Router tests read the new members through `/community`,
`community_reports` and a global answer.

#### Delivered scope

The settings member, admission, the reads, citations, `prov:used`, the footprint, the
bounds, the fact digest, the forced rewrites, version 3 of the GraphRAG state, the
retention rules and the reading routes ship as this section describes. The
implementation is `crates/sparkles-server/src/graphrag/evidence.rs` with the build, store
and refresh modules beside it, and the reports graph gains the predicates
`gr:reviewPolicy`, `gr:policyVersion`, `gr:evidenceConfiguration`, `gr:citesClaim` and
`gr:citesDecision`. A person's edit of a report read under a policy also records
`gr:editOf` with the report it edits, beside `prov:wasRevisionOf`, so that retention
follows an edit to the report it revises wherever the edit is kept, through a parent's
`prov:used` as well as a community's link, and never follows a run's replacement. A run
without a policy reads which reports record one from the reports graph, so a report
written by an interrupted run under a policy is rewritten even when the state does not
record it. The UI's GraphRAG settings take the policy name, and a report under a
policy shows it with each finding's accepted claims and decisions.

The private check of the automatic refresh ships in
`crates/sparkles-server/src/graphrag/refresh.rs`, with the plan it reads in the build
module. For a dataset whose settings name a policy, the loop reads the change feed
without the principal's view, restricted to the policy's decisions and supports graphs
and the configured proposal graphs, from the head it last read. A commit that changes the
decisions or supports graph or adds an `ev:Withdrawal` to a proposal graph makes a check
due, and so does a commit that the feed lists with counts only, a feed that cannot list
the commits, another selected configuration generation, another generation of the
access policy, which a reload moves, and the first sight of the dataset after the server
starts. The principal's feed no longer starts a refresh for a decision, support or
withdrawal, and when it cannot count the changes of a dataset with a policy, the check
decides in its place, once for each head. The principal's feed counts only the graphs
that a run reads, so a change of another evidence graph that a wildcard of the
projection names counts for nothing. The settings' policy and the Head view's policy version are still
compared with the last build's once a debounce period, and a difference starts a refresh
directly.

The check admits the settings and the principal as a refresh would, without the model
providers, since it calls none, loads the state and runs the refresh's preparation and
plan as the principal at the Head view. It makes no estimate, model call,
commit or state change and starts no task. The plan records why it decided each
community. A report rewritten because its facts or children changed past the fraction,
because a pair ended or because its policy, version or state does not match is a reason,
and so is a report that the state names and the graph no longer links. A parent counts
toward the fraction only the children rewritten for one of these reasons, so a pending
child never makes its parent a reason. A community that the plan adds, removes or gives
other members or another parent is a reason, and so is a community of the reports graph
that the run no longer has. Pending, failed and stale reports are not reasons. A check
that finds a reason starts a refresh whose task names only that a check found reports
whose input changed, and the check stays due until that refresh ends well. A cancelled
refresh leaves it due, and refreshes that fail back off as the loop's other refreshes do.
A check that finds none starts nothing. A check that fails is logged at debug level and retried after
its own backoff, which doubles from one debounce period up to 64, and it never holds back
a refresh that the principal's feed or the policy comparison starts.

The claims behind a parent's entity lines that only its children's findings name are
known once the children are written. The bound of 10,000 occurrences is therefore checked
before the estimate for every leaf and for a parent's own facts and their entities, and
again for a parent's whole input before its model call. A parent that passes the bound
only then refuses the run after the lower levels committed, and the next refresh, which
finds no matching state for those levels, rewrites them. A written report's claim and
decision strings and the quads of its citations and `prov:used` are charged to the run
allowance before they are built, and a level's update text is charged from an upper bound
of its quads before the text is built.

The router tests in
`crates/sparkles-assist/src/router_tests/auth/graphrag_evidence.rs` cover a run
without a policy, the four admission refusals, the evidence graphs that the projection
never reads, an ordinary graph that asserts a rejected proposition, a cited claim with its
decision, `prov:used` for an uncited label claim, the footprint, a reader without the
proposal graph, a change of evidence settings during a run, the run bounds, a fact with
two supports where one is withdrawn below the fraction, a new acceptance that follows the
fraction, a policy version change found without a data write, a person's edit that keeps
its pairs, a state that names another report than the graph links, `/community` and
`community_reports`. A store test covers the retention of used children, of edited
reports through earlier edits and of generated replacements. A hidden support under a
triple protection, supports past the record bound that are all hidden, a label shared by
many communities, an edited parent whose consumed child is replaced across a refresh and
a global answer through the router have no test. The router test
`private_checks_start_refreshes_only_for_changed_inputs` covers the private check at
server start, after a withdrawal in a proposal graph the principal cannot read, after a
decision of an unrelated claim, after a settings-only change of the evidence
configuration and after a reload of the access policy, each of which leaves the reports
graph, the state, the head commit, the model requests and the task list unchanged. It
also covers a withdrawal behind a cited claim and a state left behind the reports graph
at the next server start, each of which starts one refresh. A hidden superseding decision
under a triple protection has no test of the check.

### Cloning and restoring activated configuration history

Clones and new-identity backup restores of datasets with activated configuration
history now publish a fresh destination configuration-history lineage and a format 2
`evidence-history/origin.json` closure under dataset reader 11, while backup manifests
carrying imported provenance declare `evidence-configuration-history/2`. Persistent
clones across auto, link, copy, rebuild, past-state, graph-subset and branch modes pin
their sequence-zero root with `creationCommit`, carry source provenance under
`evidence-history/imports/<digest>/`, pause copied view definitions with reason
`cloned` and start with an empty control keyspace. In-memory clones establish an
independent in-memory lineage with retained origin provenance so materialized backups
and restores remain valid from sequence zero onward. New-identity restores verify
copied closures before publication, preserve paused definitions and durable job
recovery across WAL header upgrades, authenticate disjoint imported WAL intervals
without duplicating logs across repeated identity changes, and keep retained cold
history and branch reads consistent with destination cutoffs.

Roadmap item 810 extends `sparkles::evidence::find_dependents`,
`POST /{ds}/claims/dependents` and the MCP tool `find_evidence_dependents` to search
guarded reports graphs under `urn:x-sparkles:graphrag:` (excluding the disclosure
footprints graph) for community reports whose generating activity recorded `prov:used`
for a changed record, and adds `sparkles::evidence::find_dependents_at` for historical
`BoundEvidenceView` reads. Each caller's `GraphAccess` has its undecided C22 §6 guards
and triple protections bound against the exact snapshot being read under the shared
preparation budget. An unproven or unreadable reports graph is skipped without counting
against the 10,000-record bound, so restricted callers cannot infer hidden reports from
counts or `incomplete-evidence` refusals, and a report or activity any of whose triples
the caller's view masks is neither reported nor followed. Person-edited reports linked by
`gr:editOf` carry no activity of their own and inherit the edited report's inputs at the
same depth, while build replacements linked only by `prov:wasRevisionOf` are not
followed. With `transitive: true`, dependent reports enter the search queue so higher-level
reports whose activity used a dependent child report appear at `depth + 1`. Responses keep
the existing `dependents` assessment array unchanged and add a sibling `reports` array of
`{report, community, graph, on, dependence, depth}` entries sorted by depth and IRI. Unit
tests in `crates/sparkles/tests/integration/evidence_dependents.rs` and router tests in
`crates/sparkles-assist/src/router_tests/auth/graphrag_evidence.rs` cover direct and
transitive claim, decision and source-revision lookups, `gr:editOf` chains, excluded
unrelated and unguarded reports, C22 §6 footprint coverage, missing report graph grants,
mismatched `?user` protection bindings, footprint removal, triple masks, branches,
historical views, and the 10,000-record bound.

### Holds for stored facts of other datasets

Item 550 extends proposal holds to every catalog dataset that serves a referenced
stored fact. Each dataset must be uniquely registered by UUID in the same catalog.
All must be persistent or all must be in memory. HTTP, MCP and ingestion callers need
`admin` on every branch and graph of each foreign source in addition to their read
grants. Acquisition pins the names under which the caller is authorized. The
publication hook revalidates the verified names and identities and preserves every
source hold through publication. Replay returns the hold in the original receipt,
including a null hold for older proposals that referenced only foreign facts.

A foreign hold records the proposing dataset's UUID as `forDatasetId` in
`holds.json` format 2. Files with only local holds remain in format 1.
`GET /$/evidence/{ds}/holds` and the Rust `sparkles::evidence::hold_details` helper
include the originating dataset for foreign holds.

A hold stays while either dataset is unavailable or ambiguously registered.
A pending or refused registration with an unknown UUID prevents automatic release
until the catalog can establish the hold's origin.
Deleting a dataset records its completed deletion by dataset UUID in the catalog
registry so foreign holds on other datasets release safely, including after an
interrupted delete (item 1315). Automatic reconciliation runs after proposals publish or
acquire holds and on a scheduled background pass (`reconcile_scheduled` every 300 s)
that resumes long idle receipt histories through indexed receipt scans (item 1316). A
foreign hold stays while either dataset is unavailable or ambiguously registered, if its
origin can recover an unpublished receipt, or if its history cannot be checked within
the scan bounds.

Tests cover catalog ambiguity, copied store handles, mixed persistence, foreign
authority, both hold file versions, retention, crash recovery, a race between
competing payloads and a fork from a historical receipt.

### Rebuilding a resolution map after a boundary change

`sparkles::evidence::rebuild_resolution_map` and `POST /$/evidence/{ds}/identities/rebuild`
provide an administered rebuild of a matching policy's resolution map on `main` or a
branch after a boundary or protection change makes reviews and reads answer
`projection-unavailable`. The HTTP route requires unrestricted `admin` on the dataset or
branch, respects read-only mode, declared-settings drift and the authority fence, and
supports optional `policyVersion`, `ifHead`, `idempotencyKey`, `dryRun` and `message`
fields.

The rebuild enumerates the policy's current authenticated `ev:ReviewDecision` records in
its decisions graph under the existing record and memory bounds, keeps the accepted
decisions whose targets are authenticated `ev:IdentityProposal` records in the protected
identity graphs of the policy's current boundary, recomputes the connected components and
their deterministic representatives, verifies every effective `ev:DistinctEntities`
constraint and refuses with `identity-conflict` if any two separated entities would share
a cluster. It scans the policy's output graph under the shared preparation budget and
rewrites the output graph atomically to hold only the recomputed `<member> ev:resolvesTo
<representative>` triples, removing stale or detached-epoch triples.

In the same commit it appends a fresh immutable `ev:ResolutionMap` revision in the maps
graph with the current `decisions`, `maps` and `output` protection nonces and the current
`ev:boundaryProtection` entries. When the latest prior revision in the maps graph still
authenticates, the new revision links it through `prov:wasRevisionOf` and records the
exact `ev:adds` and `ev:ends` delta against the fold of that chain so dependent lookups
find consumers of the prior revision and of decisions whose effect ended. When the maps
graph itself was detached and protected again, the rebuild checks that no higher revision
exists past a numbering gap and starts a new authenticated chain at the next revision
number while `latest` requires the highest contiguous revision to authenticate.

Tests cover boundary removal, detaching and re-protecting boundary identity graphs,
output, maps and decisions graphs, dry runs, idempotent replays and conflicts, SHACL
shape conformance of written revisions, dependent assessment lookups, separation
conflicts on re-added boundary graphs, branch-scoped rebuilds, persistent restart
durability, non-admin and drift refusals, OpenAPI parity and client types.

### Re-authentication after a detach

Roadmap item 552 delivers administered re-authentication in
`sparkles_core::evidence::reauth`, `sparkles::evidence::reauthenticate` and
`POST /$/evidence/{ds}/reauthenticate`. Detaching a protected evidence graph drops its
protection nonce and protecting it again assigns a new nonce, so records written under
an earlier protection answer `origin-not-reproduced` and their identities refuse new
proposals as `immutable-record-conflict`.

An administrator with `admin` on the dataset and target branch reconciles one protected
record-role graph (`sourceRecords`, `proposals`, `decisions`, `supports` or `identity`)
at a time, either every profile record in the graph up to 10,000 records or an explicit
list of record IRIs with optional expected `ev:recordDigest` values. Projection graphs
are refused because they hold projected assertions rather than profile records.
Re-authentication requires activated configuration history (`409 configuration-history-inactive`
otherwise) so every stale candidate is independently checked against its retained,
configuration-bound publication view (`BoundEvidenceView`) proving that the record and its
receipt existed together under an earlier protection nonce at that commit with matching
`ev:recordDigest`, receipt metadata and commit timestamp. Candidates whose publication
view is not retained or predates activation are refused with `422 origin-not-reproduced`.
Under the shared 64 MiB preparation allowance, the operation also verifies that each
record is absent from all other record graphs, carries a single profile class, matches its
recomputed canonical `ev:recordDigest` across its direct triples and fragment sub-nodes
(canonicalizing blank-node labels inside reifier-anchored `ev:expectedTriple` terms, with
publication-view verification for previously published records under the earlier raw-label
scheme), matches any retained `ev:retainedBytes` (via bounded typed-literal streaming
base64 hashing) or `ev:normalizedText` against its `ev:contentDigest`, matches its passage
quote and unique retained rendition span when applicable, matches any retained JSON
structured selection under the shared preparation allowance, rejects noncanonical nonce
spellings and forbidden sub-node predicates, and verifies multi-detach nonce lineage
through the original protection and authenticated reconciliation audit operations.

Any tampered, missing, unretained or mismatched candidate refuses the entire operation
without writing, returning `409 immutable-record-conflict`, `409 target-changed`,
`422 origin-not-reproduced`, `422 span-mismatch`, `422 evidence-unavailable` or
`422 incomplete-evidence`. When every candidate verifies and the audit subject carries no
pre-existing triples in any record graph, one atomic managed-write commit rewrites
`ev:graphProtection` on each verified record and its receipt operation to the graph's
current nonce while preserving `ev:availabilityReceipt`, `prov:wasGeneratedBy`,
`ev:recordDigest` and availability timestamps, and records an audit `ev:Operation` stamped
with `ev:operationKind ev:Reauthentication` and `ev:reauthenticatedGraph`, linking renewed
records via `prov:used`, already-authenticated records via `ev:alreadyAuthenticated`, and
renewed receipts via `prov:wasInformedBy`. The operation checks idempotency keys across
all configured record graphs before `ifHead`, honors `dryRun`, declared evidence-settings
drift checks, the caller authority fence and streaming 4 MiB body limits, and reproduces
both renewed and already-authenticated records on whole-graph replay. Replaying an
idempotent proposal, review, withdrawal or identity review verifies that every record
produced by the replayed operation remains authenticated, so a partial re-authentication
never replays an unvouched record. Projection and resolution-map records keep their
immutable nonce fields, so `projection-unavailable` remains enforced until the projection
or map is reconciled.

Unit, library, router and auth tests cover detach and re-protect cycles across all
record kinds, retained bytes (including multi-MiB payloads and JSON selections) and
normalized text tampering, changed records with recomputed digests, records absent from
their publication commit, matching timestamp edits, detached-commit forged receipts,
unactivated configuration history and unretained commits, untyped pre-existing audit
subjects, multi-detach partial reconciliation across epochs in every order, reifier-backed
blank-node `ev:expectedTriple` round-trips and legacy digests, preparation-budget and
triple-count boundaries, noncanonical UUID nonces, passage and structured dependency
duplicates and missing content, fragment sub-node `LARGE` predicates, partial-replay
safety across proposals, reviews, withdrawals and identity reviews, cross-graph
idempotency conflicts, keyed whole-graph mixed and all-current replays, dry runs, branch
scoping, persistent reopen durability, streaming 4 MiB body caps, read-only, non-admin,
branch-admin, graph-grant and drift refusals, and OpenAPI schema conformance.

### Support-aware visibility of accepted projections

Roadmap item 582 adds support-aware visibility for review-policy accepted projections using
the triple-masking machinery of C12b §8 and F18 §7.1. When a dataset has enabled evidence
settings with at least one review policy and a reader does not have unrestricted read
access to the dataset, preparing a snapshot view filters each readable policy output graph
so that a projected triple is visible only when at least one live, authenticated
`ev:AcceptanceSupport` for that triple is completely readable under the caller's grants
and triple protections.

A support counts as readable and live when every part of its justification is authenticated
under the current graph protections and visible to the caller. That check requires read
access to the policy's decisions and supports graphs, an authenticating `ev:Projection`
record whose stored protection nonces match the current protections of the decisions,
supports and output graphs, an authenticated `ev:AcceptanceSupport` and `ev:ReviewDecision`
that are neither masked by triple rules nor superseded by an authenticated decision, an
authenticated `ev:Claim` in a configured proposal graph that is readable, unmasked across
its record sub-nodes and not withdrawn in any configured proposal graph, a readable
authenticated `ev:SourceRevision` when the claim cites one, and every authenticated
`ev:Supports` link targeting the claim in the policy boundary or the claim's graph together
with its `ev:EvidenceRef`, referenced source records and stored-fact target. A missing
projection record, a changed protection nonce, an unreadable policy metadata graph, a
cross-dataset or non-reproducible stored-fact reference, or a support scan past the 10,000
record cap fails closed by hiding the affected projected triples without surfacing hidden
evidence or errors.

Because the filter joins `Snapshot::mask` in both the legacy and controlled masking paths
and folds a deterministic fingerprint of the active evidence configuration and protection
nonces into the mask cache key, SPARQL queries, Graph Store reads, Recall, Ask, GraphRAG
and MCP tools enforce the same visibility boundary and reuse cached masks safely across
commits and configuration changes. Live snapshots resolve the active configuration from the
store's shared managed state with a single atomic load when no review policies exist.
Historical reads through `snapshot_at`, `branch_snapshot_at`, `snapshot_pinned` and
`BoundEvidenceView` pin the historical configuration generation and its recorded
protection nonces when configuration history is active, while enforcing the caller's
current grants and triple protections. Mask preparation charges every lookup, scan and
temporary buffer to `Preparation` and enforces `MaskLimits::max_hidden`.

Unit, library and HTTP router tests cover readers with one live support, readers with
output or policy metadata grants alone, withdrawal of one of multiple supports,
re-acceptance, superseding decisions, `ev:Supports` links to unreadable stored facts and
passages, triple-protection masking of underlying claims, historical snapshot and branch
reads, detached projections failing closed while historical snapshots retain their pinned
configuration, bounded preparation memory refusal, and end-to-end SPARQL, Graph Store,
Recall and Ask queries.

### Evidence operations in the bindings

Roadmap item 509 exposes the thirteen typed evidence operations in Python
(`Dataset.evidence`), Node.js (`Dataset.evidence`) and the JVM
(`DatasetGraphSparkles.evidence()`). Each binding delegates to the shared
JSON codec in `sparkles::evidence::binding` over the same Rust operations that
the HTTP server uses, covering settings reads, configuration, graph detachment,
source hold listing, acquisition and release, exact stored-fact and record
resolution, claim and identity proposals, reviews, withdrawals, policy claim-state
reads, matching-policy entity resolution and dependent assessment lookups.

Embedded callers are trusted and run without an HTTP authentication layer. When a
proposal, review or withdrawal omits a principal, the bindings record
`urn:x-sparkles:principal:local`, and call-level `branch`, `principal` or `author`
arguments override values in the JSON body. Single-dataset binding resolution passes
no catalog, so a stored-fact reference naming another dataset returns
`evidence-unavailable`. Hold acquisition returns `{ created, hold }` and hold release
returns a boolean, replacing the HTTP status distinctions. Policy claim-state reads
require activated configuration history when an explicit `at` selector is given and fall
back to a coherent live-head read under the current managed settings when `at` is
omitted on a store without configuration history.

Managed-boundary and branch refusals map globally to the bindings' typed exception
classes and carry the stable machine code (`e.code` in Python and the JVM,
`e.details.code` in Node.js), including `profile-managed-graph` refusals on ordinary
writes (`ConflictError` in Python and Node.js and `SparklesTransactionException` on
the JVM, replacing the earlier unmapped catch-all fallbacks). Closed-dataset and
family-wide active-transaction guards refuse writes before taking the store writer
lock, while hold listing reads only the branch table without taking writer locks. All
thirteen `evidence.*` entries in `crates/sparkles/bindings.toml` name their concrete
binding paths, and the Python parity test no longer defers any evidence operation.

### Reconciling a projection after a changed protection

Roadmap item 581 adds `sparkles::evidence::reconcile_projection` and
`POST /$/evidence/{ds}/projections/reconcile` for an administrator to reconcile a
review policy's accepted projection after a detach and new protection of its decisions,
supports or output graph. The route needs `admin` on the dataset or selected branch,
update grants on the policy's supports and output graphs and unmasked read grants on its
decisions, supports and output graphs and on every configured proposal graph. It
refuses while the server is read-only or while declared and recorded evidence settings
differ (`409 evidence-settings-drift`), and publishes under the caller's authority
fence (`503 authority-changed`).

At the branch head (checked against optional `ifHead` and again under the writer), the
operation collects every live `ev:AcceptanceSupport` of the policy in its supports graph
that authenticates under the current protections, whose accepted `ev:ReviewDecision`
authenticates in the decisions graph and is not superseded, and whose claim authenticates
in a configured proposal graph under its current protection and has no authenticated
`ev:Withdrawal` in any configured proposal graph. If a proposal graph is detached and
protected again, prior claims and withdrawals there no longer authenticate, so
reconciliation cannot establish that those claims were never withdrawn and drops their
supports rather than reviving withdrawn claims. It scans the output
graph under the shared 64 MiB memory allowance and 1,000,000-triple bound, removes every
quad not owned by a vouched support (deleting by physical quad ID so blank nodes
inserted while detached are removed), and inserts every missing vouched triple. When
decisions or supports were detached and re-protected, prior records no longer
authenticate, so the output graph is emptied.

Before item 581, a format 2 registry could keep the same protection nonce while a
graph served first as a record graph and then as a projection output. A projected
triple identical to a published triple occupies the same RDF quad. Withdrawing its
last support can therefore remove a publication link or receipt field. Format 2 records the
owner and nonce but has no per-triple origin or history of graph roles.

On upgrade, the store checks every branch in the family before marking a dedicated
output as `projectionOnly`. A record with a SHA-256 `ev:recordDigest` can identify
its currently protected `ev:Operation` through either `ev:availabilityReceipt` or
`prov:wasGeneratedBy`. A currently protected record also identifies its publisher
through a receipt to a distinct `ev:Operation` with the same protection. If the
publisher has lost its operation type or its protection, the receipt still identifies
a `prov:Activity` that retains the other marker when the record also has a generation
link to that activity or a SHA-256 record digest.
A projected copy of that evidence receives the same protection. A projected operation description alone
does not establish record history. Format 4 prevents new mixed histories. The writer
rejects record writes to outputs marked `projectionOnly`. Moving such an output into a
record role rotates its nonce. A former record graph with surviving receipt evidence
retains its nonce and reconciliation refuses to replace its contents.

A reconciliation publishes its keyed operation in exactly one supports graph. A retry
first checks current record-role graphs. When one contains the operation, its payload
and read-grant checks decide replay. Statements in a legacy output cannot add a
payload conflict, a read grant or a projection to that receipt.

If the operation is absent from current record-role graphs, replay checks former
record graphs among the unmarked outputs. In a graph with receipt history under its
current nonce, a surviving operation field at the deterministic IRI or a protected
record naming that IRI through a receipt or generation edge reserves the key.
A protected `ev:Operation` bearing the requested key must also be accounted for.
If a live support owns the matching key quad, the requested key, dataset and
surviving principal association can still identify another principal's operation.
That principal's use of the key is independent. An unrelated record receipt establishes graph history only.

Replay excludes every triple owned by a live support of the output's current review
policy from the receipt evidence. The remaining operation description must contain
both activity types, the principal, end time, dataset, branch, commit, payload digest,
key and current protection nonce. Each required field must have its expected type
and cardinality. A projected replacement for a missing field cannot supply it.
Replay requires one candidate graph, a matching payload and read access to that
graph. It looks for an authenticated projection of the requested policy through
`prov:wasGeneratedBy` or `prov:used`. The operation can
name at most one reuse target, and qualifying links must agree on the projection.
A generating edge must agree with the record's receipt. If neither link identifies
a projection, replay checks `ev:availabilityReceipt` to recover a created
projection whose generating edge was withdrawn. After support records have been
cleared, format 2 cannot distinguish a fully copied publication from the original.
Both are subject to the same replay checks.

A different payload returns `409 idempotency-conflict`. Ambiguous legacy publishers,
a missing or ambiguous projection association, or missing or ambiguous receipt
metadata return `409 immutable-record-conflict`. In particular, a reuse operation
whose shared `prov:used` edge was withdrawn has no creation receipt to fall back
on. The refusal preserves the branch head, the old output and the current supports
graph even if the retry omitted the policy version and the policy has since changed.

In the same atomic commit of the evidence owner, the operation appends a fresh immutable
`ev:Projection` record to the supports graph, minted from the policy, version, operation
and three current protection nonces, with `prov:wasRevisionOf` naming every prior
unsuperseded projection record of the policy. `check_projection` ignores any projection
record superseded through `prov:wasRevisionOf` by a currently authenticated projection
record of the same policy, while still refusing a supports, output or conflict-mode
change made without raising `policy.version` under unchanged protections (including
swapping protected outputs or supports graphs between policies). Reconciling an already-valid projection whose output matches
its vouched supports reuses its active projection record and links the operation to it
through `prov:used` so keyed replays return the original receipt. Normal reviews,
withdrawals and policy reads resume after reconciliation.

### Authorized commit-pinned read and write contract

A unified authorized, commit-pinned read and write contract now shares request and
response primitives across `sparkles::access::contract`, `sparkles::guard::precondition`,
`sparkles::evidence::contract`, and `sparkles_server::auth::contract`. Read contracts pin
a dataset, branch, commit, and historical configuration (or an opt-in bounded physical
fallback snapshot) under one shared C29 `Preparation`, decode and retain recorded evidence
settings once within that same allowance, bind active grants to an explicit operation kind
and resolved dataset and branch identity, verify live authority fences with short holds
before and after preparation, claim reads, and envelope publication without holding the
authority registry lock across caller callbacks, resolve named review and matching policies
against the pinned view's recorded settings, enforce authenticated claim publication and
source revision availability alongside C27 valid-time verdicts in
`PreparedReadContract::claim_states`, and retain both fallback and partial notices in
`CompletenessStatus`. Write contracts refuse read-only or unfenced epoch-bound grants,
resolve server branch names and branch handles together before minting grants, check
dataset and branch identity, expected head commits, fail-closed uniform hidden-or-missing
policy refusal before version disclosure, idempotency keys, dry runs, and shared live
authority fencing across preflight, replays, dry-run previews, and fresh publications
through `Auth::verify_principal_authority`. Fresh review writes return bound policy
metadata and commit timestamps from their capability settings and commit receipts, while
contract review replays bind policy metadata to the original commit's historical
configuration after checking full original policy visibility and omit it when historical
configuration is unavailable (including pre-activation commits). Existing HTTP and MCP
routes continue to dispatch through their established typed handlers.

The Rust read contract requires a proof over visible accepted projections at
that same commit for materialized facts under `reviewedOnly`. The caller must
be able to read the decisions, supports and output graphs before the policy
can supply proof inputs. A named policy selects its output. Without a selection,
all eligible outputs qualify.
The [F18 proof check](F18-explanations-and-entailment-diffs.md#supported-visibility-and-evidence-review-phase-3-item-18)
uses the shared preparation allowance and cancellation control for graph and
layer storage. A physical fallback has no authenticated review outputs.

### Evidence lifecycle closure (items 81, 781, 809, 1315, 1316)

Wave D1 (`881685dfe`: `a903c4ac7`, `f4182960e`, `a44cdf370`–`201feb352`) closed the
remaining C25 evidence lifecycle gaps:

- **C17 adoption queries (item 81).** `crates/sparkles/tests/integration/evidence_claims.rs`
  qualifies source lineage, review status and independent-support handover queries
  (`handover_sources_review_and_independent_support`) against the managed evidence
  operations.
- **Claims ingestion refusal coverage (item 781).** `crates/sparkles-assist/src/ingest/tests.rs`
  adds regressions for commit-guard refusal, persistent dataset reopen after a refused
  or interrupted claims batch, and `candidates` reporting for new entities, verifying
  that the C18 source, chunks and evidence records remain unwritten together.
- **Stale report marking (item 809).** `crates/sparkles-assist/src/graphrag/build.rs`
  marks deferred `reviewed` and `unreviewed` community reports `stale` when a daily
  token budget stops a policy-backed refresh while earlier recorded claims or decisions
  ended, preserving prior citations without turning rejected reports readable.
- **Deleted-origin foreign hold release and scheduled reconciliation (items 1315, 1316).**
  `crates/sparkles/src/catalog/delete.rs`, `crates/sparkles/src/catalog/mod.rs` and
  `crates/sparkles/src/catalog/registry_io.rs` persist completed dataset deletions by
  UUID so foreign holds release safely across ordinary and interrupted deletions.
  `sparkles::evidence::propose::reconcile_scheduled` and the 300-second background task
  in `crates/sparkles-runtime/src/jobs.rs` reclaim orphaned holds on idle datasets and
  resume long receipt histories across passes.

### Scope changes

**Probabilistic reasoning through external engines.** The scope statement in §1 excluded probabilistic reasoning. Probabilistic reasoning through external engines, as integration only, is now planned under [ROADMAP](../ROADMAP.md) item 463 and [F28](F28-ml-and-probabilistic-integration/README.md). Sparkles still defines no probabilistic reasoner of its own.

