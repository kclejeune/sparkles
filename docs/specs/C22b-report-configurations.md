# C22b: Report configurations for distinct audiences

> **Status:** implemented in part, Phase 1.
>
> **Phases:** Phase 1 has named configurations with an explicit default, migration of the
> single configuration, separate guarded states, a shared daily budget and selection over
> HTTP and the command line. Phase 2 remains and connects Ask, the memory tools, the web
> UI, durable refresh and backups.
>
> **User docs:** [Report configurations](../USAGE.md#report-configurations) and the
> [GraphRAG routes](../API.md#graphrag).
>
> The [Outcome](#outcome) records implementation when it ships.

This extends [C22](C22-graph-rag-community-summaries.md) for roadmap item 100. It reuses
the disclosure footprint and guard of C22, settings of [C19](C19-layered-settings.md),
access control of [C12](C12-graph-access-control.md) and
[C12b](C12b-triple-access-control.md), and the maintenance contracts of
[F22](F22-analysis-lifecycle.md) and [C26](C26-durable-jobs-and-delivery.md).

## 1. Goals and boundaries

Readers with different views need reports built from the facts each audience may use.
A report built from all facts cannot be made safe by removing citations afterward.
Different projections and languages also need distinct report identities and review
histories. A cybersecurity team might summarize internal inventories while a supplier
receives reports built only from the shared advisory and product graphs.

This design adds independently configured report builds within one dataset. Each has
an immutable identity, its own principal, input projection, reports graph, language,
state and review history. Dataset and provider spending caps still apply across them.

The extension does not let a reader pick another principal, weaken a disclosure guard,
or declassify a report. It does not create a probabilistic interpretation of a generated
summary. It does not require one model request per user when several users share an
authorized configuration.

## 2. Configuration identity and selection

Settings format 2 accepts a map of named configurations and one explicit default.
Each entry uses C22's existing configuration fields. Names are unique within the
dataset. A server-assigned configuration UUID is stable across renaming, while every
material edit creates an immutable revision. The settings API returns both identities.

```json
{
  "format": 2,
  "defaultConfiguration": "shared",
  "budget": {"tokensPerDay": 500000},
  "configurations": {
    "shared": {
      "principal": "shared-reports",
      "projection": {"graphs": ["urn:advisories:accepted"]},
      "reportsGraph": "urn:x-sparkles:graphrag:shared",
      "language": "en",
      "budget": {"tokensPerBuild": 100000, "tokensPerDay": 200000}
    },
    "internal": {
      "principal": "internal-reports",
      "projection": {"graphs": ["urn:advisories:accepted", "urn:inventory:accepted"]},
      "reportsGraph": "urn:x-sparkles:graphrag:internal",
      "language": "en",
      "budget": {"tokensPerBuild": 150000, "tokensPerDay": 300000}
    }
  }
}
```

The default names an existing enabled configuration. Omitting `config` selects that
default, not the first configuration the caller can access. If the default is
unavailable to the caller, report retrieval returns the same unavailable response as
an absent configuration, and Ask follows C22's ordinary query fallback. It never
silently switches to another audience's reports.

An explicit `config` selects one authorized named configuration. Names are not bearer
credentials. The settings API is administrator-only. Reader-facing pickers list only
configurations whose current reports the reader may see, without counts or labels for
hidden configurations. An explicit invisible name does not produce a distinguishable
existence error.

Two configurations must have distinct reports graphs and managed identity prefixes.
They may read overlapping facts. A direct write or reconfiguration that aliases their
managed output scopes is refused with `report-graph-conflict`.

## 3. Disclosure and caches

A build captures configuration UUID and revision, dataset and branch UUID, source
commit, principal access fingerprint, projection digest, model configuration and
language. It computes communities and report inputs from that principal's visible
snapshot. Global hierarchy metadata is not computed first and filtered afterward.

C22's footprint includes every fact sent to the model and the transitive footprints
of child reports. It applies separately to each configuration and revision. The guard
is checked when listing communities, reading reports, searching report text or vectors,
answering Ask, recalling memory, exporting reports and opening a citation. Shared graph
grants alone do not make a disclosure footprint valid.

Cache keys include configuration identity and revision, branch and commit, access
fingerprint, model and language. A stored conversation or continuation cannot cross
configuration boundaries. Cross-configuration reuse is initially disabled, even for
matching report text. A later optimization needs an explicit proof that both visible
inputs and disclosure requirements are identical.

After access revocation or a changed guard, existing reports become unavailable to
affected readers immediately. Rebuilding may later produce reports over a reduced
view. Returning a stale broad-view report while that rebuild runs is forbidden. Hidden
configuration names, member counts and cache hits must not be observable through public
status or error details.

## 4. Runs, review and budgets

Each configuration has an independent run frontier, hierarchy and immutable report
revisions. A configuration edit invalidates pending estimates and confirmations. Every
provider attempt rechecks the current definition, principal, provider send level and
remaining budget, as C22 already requires for one configuration.

A source commit can schedule several refreshes. F22 tracks the read dependencies and
freshness of each independently. C26 supplies durable jobs when automatic refresh is
enabled. A failure in one configuration cannot advance another one's frontier.

Review targets a report revision within a configuration UUID. A report copied into
another configuration has new provenance and starts unreviewed. Renaming a configuration
does not invalidate review, while a changed report or supporting input must follow
F22's explicit carry-forward policy. Deleting a configuration does not delete historical
source evidence or authorize publication of its previous reports.

Budget admission reserves against the build, configuration and dataset caps in one
atomic dataset-ledger operation. Provider-wide admission still uses the provider's
existing accounting protocol. No request is sent until both reservations are held.
A refusal releases the other reservation through an idempotent accounting transition,
and an uncertain reservation remains charged until reconciled. No cross-dataset
transaction is implied. Configuration caps subdivide the dataset allowance; adding
or renaming configurations cannot multiply or reset it.
Retries and outstanding reservations remain charged under their original configuration
UUID. An unresolved charge blocks new work under C22's existing conservative policy.

The ledger remains one dataset-wide accounting authority, with configuration dimensions
on entries. Per-configuration summaries are derived views, not independent ledgers
whose races could overspend the shared cap. A fair scheduler limits active requests per
configuration and per dataset without reserving unbounded work in memory.

## 5. Routes, migration and compatibility

C22 routes accept `?config=NAME`, including status, build, refresh, confirmation,
communities and review. An estimate or task records the UUID and revision so a rename
cannot redirect confirmation. CLI calls accept `--config`. Ask, `community_reports`,
recall and the memory brief accept an optional configuration selector. Each response
records the actual selected configuration when it is visible to the caller.

Existing single-object settings are read as one configuration named `default`, with
the same principal, output graph, report identities and budget. An explicit migration
assigns its stable configuration UUID and writes settings format 2 atomically. No
existing report is rewritten or reviewed during migration, and migration cannot trigger
new model calls. Unnamed routes retain their behavior through that explicit default.

The current format registry records GraphRAG state version 3 and ledger version 1.
State version 3 holds the evidence pairs of reports on accepted evidence, which C25
describes, and version 2 states are still read. This extension registers state version 4 and ledger version 2,
with configuration identity in every new record and each configuration's evidence pairs
kept in its own state. Migration stages and verifies the new files before
publishing the settings and state pointer under the dataset's management lock. A
versioned migration marker makes crash recovery complete the same conversion or retain
the old consistent set. Readers refuse unknown versions without truncation. The
dataset minimum-reader gate is advanced before the new durable capability is exposed,
using the existing compatibility mechanism rather than assuming old settings readers
will reject unfamiliar fields.

Ledger migration preserves all settled and unresolved charges. Renaming files or
starting a second configuration cannot create a new daily allowance. An operator
downgrade requires an explicit export to the older single-configuration format and
refuses any unresolved reservation. No automatic downgrade discards configurations.

Phase 1 retains C22's current main-branch build scope. It does not imply that GraphRAG
is available on arbitrary historical branches. Backup captures settings, state,
configuration identities, guards and the ledger consistently. Restore and clone leave
automatic work paused, revalidate principals and references, and preserve outstanding
budget liabilities before any approved resumption.

## 6. Acceptance and delivery

| Example | Required result |
|---|---|
| A1. Two audiences read different source graphs. | Their communities and reports are built independently. The restricted reader learns nothing from the other configuration. |
| A2. The configured default is invisible. | An omitted selector follows the documented unavailable or query-fallback behavior. It does not choose another configuration. |
| A3. A user guesses a hidden configuration name. | The response does not reveal its existence, principal, counts or language. |
| A4. Two builds race for the dataset's remaining budget. | Atomic reservations prevent the sum from exceeding the dataset or provider cap. |
| A5. An administrator renames a configuration with an outstanding request. | Its confirmation, task, review and accounting still address the same UUID and revision. |
| A6. Access is revoked after generation. | Search, cached answers, report text and citations all stop exposing the old report. |
| A7. A shared child report cites restricted evidence. | The transitive footprint prevents disclosure through a higher-level report. |
| A8. Migration crashes between state and settings writes. | Recovery exposes one consistent version and preserves all charges. Unsupported readers refuse the capability. |
| A9. A configuration is added or restored under another name. | Shared spending is not reset and deliveries remain paused until authorized resumption. |
| A10. Reports are byte-identical across configurations. | Their identities, access checks and review histories remain separate. |

Tests cover migration fixtures, every crash boundary, concurrent reservations, access
revocation and inference-dependent guards. Noninterference tests compare public
responses with and without an invisible configuration, including counts, errors and
cache behavior. Budget tests use fake providers and exact ledgers. No paid evaluation
is required to verify these invariants.

Phase 1 ships identity, settings migration, separate guarded states, budget dimensions
and explicit HTTP and CLI selection. Phase 2 adds all retrieval surfaces, UI selection
and durable refresh through F22 and C26. A phase that leaves a surface on a single
configuration must refuse its explicit unsupported selector rather than ignore it.

The first-readable selection proposed in C22's open questions is rejected because
settings order and permission changes could silently change an answer's evidence.
Independent daily ledgers are rejected because they do not enforce one dataset cap.
Filtering broad reports after generation is rejected because it cannot remove their
implicit disclosure.

## Sources

The sources are the current Sparkles settings, GraphRAG implementation, format registry
and C22's published design sources. This spec adopts no external code, ontology or
runtime dependency.

## Provenance

This design shares the [evidence and analysis provenance record](shared/PROVENANCE.md#evidence-durable-work-and-maintained-analysis)
with C25, C26, C27, F22 and C22b. The record preserves their common standards
and each profile's adopted and rejected decisions. It does not imply shared
implementation status. This spec's status and Outcome describe its delivery.

## Outcome

Phase 1 is implemented. Phase 2 remains under roadmap item 100.

### Phase 1

The `graphrag` settings kind has two forms. The single form is the object that C22
defines, and it reads as one configuration named `default`. The named form holds
`configurations`, `defaultConfiguration` and the dataset's `budget`. A document that is
ambiguous is refused when it is written, and one that became ambiguous through the
settings file makes every configuration of the dataset unavailable, also under the name
`default`. An empty `configurations` object is a named form without an entry and is refused
the same way. A build or refresh reports unusable settings before it looks for the
configuration that it was asked for. Two configurations with one reports graph are refused
with `409 report-graph-conflict`, two with the same identity are refused, and a default
that is missing or disabled is refused.

The routes of `/$/graphrag/{ds}` take `?config=NAME`, and `sparkles graphrag` takes
`--config`. A request without a name reads the default configuration and never another
one. A hidden configuration answers a reader byte for byte as a name that no
configuration has, and the status lists only configurations whose reports the caller may
read. In the named form, reading the settings needs `admin` on the dataset.

A run compares its configuration by identity before every model request and commit. A
rename or a change of the default leaves it running, and an edit of its content, its
removal or a change of the dataset's cap ends it. A confirmation reaches the run through
its task, and a `config` in it only checks the identity.

Each configuration has its own build state, hierarchy, community identities and review
history. Footprints are named by their content, so two reports graphs may share one, and
removing it from one graph keeps it for the other.

A reports graph names the configuration whose reports it holds. Every commit of a build
writes `<G> gr:reportConfiguration "UUID"` into the graph, together with the reports, and
the same statement about each community and report. The identity `default` writes no such
statement, so its graph is unchanged, and communities and reports without one belong to it.
A graph into which a direct write put two histories therefore shows both owners, and it is
unavailable under either configuration. A settings write that gives an enabled
configuration another one's graph is refused with `409 report-graph-conflict`. Settings
that reach that state without a request, such as through the settings file, read as
disabled for that configuration, so nothing lists, reviews, answers from or builds over
the other one's reports. A build holds the write lock of the settings from its last check
of them to its commit, so a settings request sees the reports of a first build or ends that
build. The record is part of the data, so a copy of the reports carries
it. Dropping the graph frees it.

The owner of a reports graph is checked in the same snapshot that the reports are read
from. This holds for the routes, the review inbox, the Explore overview, Ask,
`community_reports`, `recall` and the memory brief, and a reader of an evidence view
asks that view. That question is not under the row limits of the request, since a
reports graph with more reports than the limit would otherwise read as disabled. A
review holds the write lock of the settings and checks the owner once more under the
writer lock of the store, on the state that it is written to. It also looks for the
report and its link from the community there. A direct write that mixes the graph or
drops the report right before it therefore refuses the review. Each commit of a build
checks the owner under the same lock, and compares the levels, report links and statuses
of the graph with those of its last check.

The Explore overview applies the same rules to a graph that a request names and to the
graph in a group id, before it looks for a cached answer. A withheld graph is answered
without a query. Unusable settings withhold every graph. A graph that no configuration names
stays readable while it holds the reports of one configuration, so that a group of an
earlier answer still opens after the settings moved. An owner record that is not a non-nil
UUID names no configuration and withholds the graph, and reports without a record belong to
the default identity. The reason of a withheld answer follows the caller's coverage of the
graph that was asked for, or of the default configuration's graph. A caller without coverage
gets the same answer for a withheld, an unproven and an absent graph.

A refresh writes a report again when the language of its text is not the configured one,
because no fact shows that change. The levels, the resolution and the smallest community
act through the membership, and the projection, the principal and the largest number of
facts act through the facts, which the refresh compares already.

Migration checks for an active task and replaces the settings under the lock that admits
GraphRAG tasks. A task admitted first refuses the migration. A task admitted after it
reads its configuration again by identity and runs with the named one.

`sparkles graphrag build` and `refresh` with `--config` first read the status and send
the run only when the answer names that configuration, since releases before this item
ignore the parameter.

Every run reserves against its build cap, its configuration's daily cap and the dataset's
daily cap in one operation on the dataset's ledger. The configuration dimension is a
division of the dataset's total. What the single form spent belongs to the configuration
`default`, so naming configurations during a day keeps its charges.

### Differences from the design

- **Identities are derived instead of stored by the server.** An entry without an `id`
  has the UUID computed from its name, which gives every server and restart the same one
  and lets a settings file declare configurations. A rename therefore has to state the
  `id` that the settings API returned. A rename without it is a configuration with a new
  identity and an empty state, and it is refused while it keeps a reports graph that has
  reports.
- **The revision is a content digest.** It is recorded in tasks and in the build state.
  Earlier revisions of the settings are not kept.
- **Migration replaces one file.** The configuration `default` keeps
  `graphrag/state.json` and the ledger where they are, so
  `POST /$/graphrag/{ds}/migrate` writes only `graphrag.json`. A crash leaves the old
  form or the new one, and no marker or staged copy is needed.
- **Older releases are kept out by the file formats.** The named form is `graphrag.json`
  format 2, a named configuration's state is version 4, and a ledger with charges of a
  configuration other than `default` is version 2. Older releases refuse each of them.
  A dataset in the single form keeps writing format 1, state version 3 and ledger
  version 1. The dataset's minimum reader is unchanged.
- **One run at a time.** A dataset still runs one GraphRAG task at a time over all of its
  configurations, so no fair scheduler is needed yet.
- **Automatic refresh follows the default configuration only.** `refresh.mode: auto` on
  another configuration is refused. The task is admitted only while the configuration is
  still the enabled default with `refresh.mode: auto`. The write lock of the settings is
  held from that check until the task is listed.

### Remaining work

- Ask, `community_reports`, `recall`, the memory brief, the review inbox, the Explore
  overview and the web UI read the default configuration. Ask and `community_reports`
  refuse a `config` member. The UI's settings fields edit the single form only.
- Durable and automatic refresh of every configuration through F22 and C26.
- Backups do not contain the GraphRAG settings, states and ledger, as they did not before
  this item, so a restored dataset needs its configurations written again.
- An export to the single form for a downgrade. A downgrade today restores the earlier
  `graphrag.json` by hand, and it is refused by the older release once the state or the
  ledger has the newer version.

### Tests

Tests with stub providers cover A1 to A5, and A10 for identities and review histories,
including renames without an `id`, exchanged graphs, graphs with two histories, invalid
settings, an empty named form and settings stored without a request.
Others cover a change of language, both orders of a migration and a build, a reassignment
during the commit of a first build, settings that change right before an automatic refresh
is admitted or while its task is listed, direct writes between the check of an owner and
the read, review or build of its reports, reviews of reports that are dropped meanwhile,
requests of the overview for unavailable graphs, and a command with `--config` against a
server that ignores it.
A6 and A7 rest on the guard of C22, whose tests run per reports graph. A8 is covered as
the refusal of unknown versions and the single settings replacement, without a
crash-injection test. The part of A9 about restores waits for the backup work above.
