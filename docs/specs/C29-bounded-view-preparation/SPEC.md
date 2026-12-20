# C29: Bounded preparation of read views

> **Status:** implemented through Phase 3.
>
> **Phases:** Phase 1 provides bounded historical reads. Phase 2 prepares permission
> masks and guard providers. Phase 3 shares the allowance with guarded callers.

## Goals

A request can need substantial work before its query or fact lookup begins. Retained
state may require WAL replay, while a permission view may require class closure,
pattern evaluation and a mask. A query execution limit alone does not bound that
preparation. A shared history-cache capacity also does not express one request's limit.

Provide explicit memory, cancellation and deadline limits across this work. A
successful bounded read preserves the exact requested state, RDF terms and access
policy. A refused read returns no partial view. The same preparation supports evidence
references, guarded analysis inputs, exports and ordinary historical queries.

For example, an advisory analysis can verify an inventory fact at a retained commit
under its caller's grants. It either obtains that exact authorized view within its
limit or refuses. It cannot substitute the latest inventory or omit a costly policy.

## Existing behavior and boundary

C12b already limits hidden quads and pattern results. F06 bounds its shared history
cache and accepts cancellation and deadlines for historical operations. This design
adds a request-scoped preparation contract, including work before those existing
checks and fast paths that reuse state.

Existing entry points retain their established store-level limits when no request
cap is selected. A bounded caller must never fall back to them after a refusal. No
on-disk layout, source authority, managed-writer permission or historical selector
meaning changes.

## Shared preparation budget

Use one cap across retained delta state, replay and decode buffers, permission work,
and derived indexes or masks needed by the view. Sequential helpers consume the
remaining allowance rather than each receiving an independent full allowance.
Immutable index mappings and the store's shared caches retain their existing store
accounting. Their reuse cannot bypass the bounded view's declared retained-state cap.

Charge conservative peak allocation before growth. Account for vector relocation,
sparse maps, temporary decode storage and ownership transfer. Release temporary
charges when their storage is dropped. Cached views carry enough internal accounting
to check the same cap without rebuilding them or creating one cache entry per cap.

Check cancellation and deadlines before locks, while waiting, through long loops and
before every successful early return. A failure installs no partial cache entry and
publishes no data. Limit errors must not disclose hidden physical cardinalities or
exact private-control storage sizes. A limit-plus-one requested value is sufficient
when a precise value would disclose such information.

## Bounded historical reads

Add bounded variants of `Store::snapshot_at` and `Store::snapshot_at_with_branch`.
Keep existing `HistoryOptions` construction compatible. The new variants accept an
explicit per-read memory cap and share an internal optional-cap implementation with
the existing methods.

The effective memory cap cannot exceed the store's existing cache capacity. Do not
shrink that global capacity or evict unrelated entries to serve a smaller request.
Check live and cached results as well as cold reconstruction. Skip a nearby seed
that cannot fit before cloning it when a valid bounded reconstruction is available.
Preflight transaction buffers before reading them into memory, and check replay
incrementally rather than only after a large transaction has been retained.

Preserve the existing branch and inherited-origin rules. Resolve the requested
selector exactly, return its actual origin, and refuse unavailable retained state.
Never search another branch or select head because reconstruction failed. Managed
control indexes, transition indexes and origin rebinding share the same budget when
present, even though their rows are hidden from ordinary reads.

## Controlled permission preparation

Add a controlled bounded variant of `GraphAccess::masked`. Propagate its budget and
Control through graph and predicate enumeration, class closure, pattern evaluation,
caller attributes, exemptions, hidden-key ordering and the final mask structures.
A cached mask must satisfy the request cap before use.

Pattern-query planning, execution and results consume this same allowance. Preserve
all rules and existing visibility semantics. Do not approximate a class or pattern
policy with point checks merely because that would be cheaper.

Guard providers need an explicit controlled preparation contract. A compatible
default may refuse a provider that cannot guarantee it. It must not call an
uncontrolled callback and present the result as bounded. Adopt the built-in providers
used by the supported bounded entry points. Unsupported providers produce a clear
incomplete or limit refusal without a partial authorized view.

## Caller adoption

Expose bounded Dataset reads and use them for operations that promise a complete
preparation limit, including exact retained evidence resolution under C25. Wire the
same contract into query entry points that already accept the relevant request
limits. Preserve term, graph, branch and error semantics under sufficient budgets.

A returned view or verification result is data, not a managed-write or authenticity
token. C25 still verifies record identity and any typed admission origin separately.
Provider-specific inability to prepare a bounded view cannot be treated as proof
that a requested fact is absent.

## Phases and acceptance

Phase 1 delivers bounded history entry points and trusted Dataset history handles.
Those handles prepare physical snapshots without preparing permission masks or query
guards. Phase 3 adopts the complete controlled preparation contract for guarded callers.
Tests cover live, cached and cold
states, oversized seeds, transaction buffers, lock contention, cancellation, missing
retained state and inherited branch origins. Sufficient limits return the same state
as the existing read. Actual allocation controls prove early refusal where a final
budget error alone would miss an oversized temporary allocation.

Phase 2 delivers controlled permission preparation and provider support. Differential
tests compare all current graph, predicate, class, subclass, caller, pattern and
exemption behavior. Exercise low caps, cached masks, temporary-charge release, large
enumerations and cancellation within preparation. Failure returns no partial mask.

Phase 3 adopts the contract in guarded Dataset and query paths and C25's exact
reference reader. Test caller changes, historical selectors, guarded views and uniform
hidden-or-missing behavior. Old signatures retain their documented scope. The item
is complete only when the adopted bounded callers use the real preparation contract.

Run affected history and access suites, strict Clippy, the full integration gate and
the regression screen. Measure material changes to preparation memory and latency.
Record accepted costs and follow-ups under the repository's performance rules.

## Provenance

This design derives from Sparkles' existing C01 resource limits, C12b permission
semantics, F06 history APIs and C25 reference requirements. It extends the current
implementation rather than importing an external engine or dependency. No external
implementation source is used.

## Outcome

A cold controlled disclosure index joins the coverage and disclosure rows by
dictionary ID within one pinned snapshot. Only a graph with a coverage record
can qualify for an exemption. A disclosure in that graph must reference a
validated footprint subject that covers it. Other graphs allocate no index
entries. The local IDs never enter the shared cache. The distinct-graph test
checks the legacy answer under a 1 MiB cap before and after compaction.

Phase 1 provides `Store::snapshot_at_limited` and
`Store::snapshot_at_with_branch_limited`, with matching trusted methods on
`Dataset::history()`. A request cap covers retained delta state, replay and decoding,
cold origin metadata and newly decoded historical provider configuration. Cancellation and deadlines
apply to preparation and lock waiting, including transaction checksums in forward and
reverse WAL replay. Sufficient caps preserve the exact selected
commit, terms and origin. Refusal does not retry an unbounded read, repair a retained
store or substitute another branch's state.

Cold inherited reads reconcile supported missing catalog tails without writing and
preserve original commit metadata across compaction. Historical full-text behavior
remains unchanged. Historical spatial views retain their configuration without
rebuilding a live index. A pruned branch-time selector whose commit cannot be resolved
returns `HistoryGone` with an absent sequence and its original time selector. Time
inheritance is allowed only strictly before the proven fork time.

Phase 2 adds `GraphAccess::masked_controlled` and a shared `Preparation` for graph,
predicate, class and subclass rules. Cancellation, absolute deadlines and a request
memory cap cover policy binding, caller attributes, provider exemptions, physical
scans, term reconstruction, class closure, hidden-key ordering and mask construction.
The same context checks cached results and lock waits. `with_no_wait(true)` refuses
an already held preparation lock. Failure returns no view and installs no partial
mask. Existing entry points retain their established behavior.

A `PreparedView` keeps the bound access policy, physical triple mask and retained-state
reservations together. Consumers must apply its graph policy while reading its
snapshot. The snapshot alone does not enforce graph restrictions. Its accessors
borrow that owner. Independent raw clones and caller-owned copies need separate
accounting. An input snapshot that is already masked is accepted only when its mask
belongs to the requested policy or the policy hides no triples, and any other masked
input returns `Unsupported`. The cap covers conservative peak working storage and
the policy and mask allocations the view retains, including spare container capacity.
The input snapshot and the persistent delta it shares with the view belong to the
caller and are not charged again. A cold mask admits each batch of delta writes at an
upper bound before it runs and keeps the bytes of the nodes those writes copied or
created, so the view is charged for the storage it alone owns. A cached mask records
that amount, and a later view of it is charged the same. The cap does not replace
immutable index mappings, shared store cache accounting or query execution limits.

`GuardDecision::exempt_controlled` is an additive provider contract. Its default
returns `Unsupported` without invoking the legacy callback. The built-in GraphRAG
disclosure guard supports this contract with controlled index reads, digest checking,
typed footprint parsing and exact policy coverage. A cold controlled call keeps its
index local. A compatible existing index can be reused after retained-state admission.
These checks preserve disclosure visibility; they confer no source authenticity or
managed-write authority.

Nested graph rules retain their original undecided providers. Binding them against
the current snapshot would change the policy. `GuardDecision::retain_controlled`
accounts for provider-owned storage without deciding exemptions. Its default returns
`Unsupported`. One traversal counts shared provider, rule and protection allocations
once per view and releases the identity table before building the mask. The disclosure
guard accounts for its embedded reader policy. The service owns its shared caches.
Provider chains deeper than 64 embedded policies refuse.

Protection patterns use the same checked source and allowance as the enclosing
permission view. Before parsing, preparation admits source-dependent scratch and
estimates resolved IRI storage from the source and declared prefixes. If parser
backtracking exhausts that estimate, a retry must first admit a larger allowance.
Parsing, measurement and algebra destruction use the cursor parser's stack
protection. An allocation-free traversal measures the retained syntax and releases
surplus expansion credit before the checked planner and executor admit their
own allocations. The pass set shares the allowance with the still-live query
result. Conservative syntax admission can refuse a pattern whose final plan
alone would fit.

Phase 3 applies this contract to restricted eager, prepared and cursor queries
with a memory cap, pool or grant. In-process `SERVICE` cursors admit their guards
against the caller's remaining allowance. A timeout or cancellation token alone
keeps ordinary planning and caching. A policy that permits every read and has
no guards also keeps this path, even with write-only triple rules. A cursor's
own deadline excludes consumer pauses. An independently prepared source keeps
its original absolute deadline. The query context retains the mask and bound
policy. Dataset snapshots pinned before a query keep their existing ownership. Exact
evidence references use `Store::snapshot_of_branch_limited` and `masked_controlled`
under a shared preparation. Unsupported providers yield incomplete evidence.

Form reads use controlled scans, graph and predicate keys, value decoding and
permission masks. Historical forms retain the selected state through the read.
Flat fields admit value vectors and temporary sort keys before allocation.
Each field comparison releases its input values when it finishes. Conflict
copies stay charged through the preview or save handoff. Nested traversal spends
its preparation units from the same request. Source-shape parsing and prefix
metadata remain under U02 item 614. The limits cover the physical reader and
nested traversal, without imposing a total SHACL heap limit.

Controlled delta-vocabulary lookup probes the vocabulary's index once, holding its
read lock only for that probe. A key longer than 1 MiB is instead compared entry by
entry in polled pieces, since hashing it could not be interrupted. The seven
permutations of a cold mask are written in parallel, as the legacy path writes them,
and hidden keys are sorted in pieces of 16,384 merged through an admitted buffer.
Writes to the shared delta report the nodes they copy, split or grow, which is how
each batch keeps only the bytes it allocated. A batch that is refused or interrupted
keeps its whole admission until the copied nodes are dropped, so a writer still
running cannot reuse it. The statistics update for the hidden inserted quads polls
its controls every 1,024 values. A cached disclosure index is read in
place without charging the shared index to the request. A cold disclosure index skips
a row whose graph and footprint match a row in a fixed table of 256 recent pairs,
since a repeated pair cannot change the index.

A release diagnostic (`controlled_preparation_cost_diagnostic`) compared these changes
with the previous controlled path on one host, interleaving three runs of each under
a load average of about 13. Results matched the legacy masks. On stores of 20,000 and
100,000 quads held in an uncompacted delta, the smallest cap that admitted a cold mask
fell from 87 MB to 8.0 MB and from 431 MB to 41 MB. On a compacted store of 100,000
quads it fell from 22 MB to 5.8 MB. A delta-vocabulary lookup fell from 61–80 µs and
0.2–0.6 ms to about 0.2 µs. Cold mask medians fell from 5.1 ms to 2.8 ms, from 15 ms
to 14 ms and from 5.0 ms to 2.9 ms. Cached views stayed between 3 and 16 µs. Total
allocation of a cold mask is unchanged within 7%, since it is the copied delta nodes
themselves. Legacy masks now meter their writes for the shared cache, and repeated
runs showed no difference outside the host's noise. Item 409 tracks a check on a quiet
host.

The provider diagnostic (`controlled_provider_preparation_cost_diagnostic`) compared
the disclosure guard the same way under a load average of about 16, and every
controlled answer matched the legacy guard. With 2,000 and 20,000 report rows that
link one footprint, a cold controlled index fell from 3.0 ms to 38 µs and from 24 ms
to 0.18 ms, against 0.67 ms and 4.5 ms for the legacy index. Cached calls fell from
1.2–2.0 µs to 0.7–1.5 µs. When each of 20,000 rows sits in its own guarded graph, no
pair repeats and a cold controlled index originally took 25 ms against 5.4 ms for the
legacy index. Wave D3 (`bc2f6e0a9`) narrowed item 409 by joining covered disclosure
rows by snapshot ID under the preparation budget; item 409 remains open for quiet
Intel confirmation of both legacy mask preparation and the guarded per-row disclosure
cost. These loaded-host diagnostics are not published benchmark results.

Bounded history reads and their callers (`snapshot_at_limited`,
`snapshot_at_with_branch_limited`, `snapshot_of_branch_limited`, `evidence_view`,
`prepare_read` and clean `WriteTxn::prepare_read_view`) distinguish already-resident
shared snapshots from states that need size-based delta accounting. A live snapshot
or a persistent history-cache hit charges a fixed 4 KiB handle for its shared delta.
An in-memory historical view charges its retained delta by size because it can
outlive the last store pin or retention-window entry. Bounded reads still check
cancellation, deadlines, the effective shared history capacity and any non-live sealed
or pre-compaction generation's owned dictionary. A cached snapshot's store-level
history-budget hold stays attached to the snapshot and any derived triple-masked
snapshot until all views pinning its delta nodes drop, so cache eviction cannot release
the shared budget early. Freshly materialized WAL replays, unopened cold branch
replays and dirty transaction views keep full pre-admitted delta accounting before
allocation. The release diagnostic (`evidence_resolution_delta_charge_diagnostic`) on
Boat worker `bx_z8s55a5v`, which is a local diagnostic and not a published
benchmark-host result, confirmed constant 6,400-byte retained preparation for shared
live and cached stored-fact resolution across 10,000 to 100,000 uncompacted delta
quads, while uncached private WAL replays refused cleanly with `incomplete-evidence` at
50,000 and 100,000 quads.

The shared authorized, commit-pinned read contract in `sparkles::access::contract` and
`sparkles::evidence::contract` prepares bounded views through one shared `Preparation`,
admitting historical evidence views, pre-decode settings peak and retained allocations,
opt-in physical fallback snapshots, and `ActiveGrants::prepare_controlled` within one
combined allowance, and reusing the prepared view, charged `Arc<Settings>`, and ledger in
review claim reads. Unsupported guard providers and combined budget exhaustion fail closed
without falling back to unbounded preparation, while retained payloads drop before their
snapshot, parsed settings, and `PreparedView` reservations release their credits.
