# C08: Inference freshness and inconsistency diagnostics

> **Status:** implemented (Phases 1, 2, 3 and 4).
>
> **Phases:** Phase 1 shipped. It covers commit-based freshness, `GET /$/reason/{ds}`,
> the `Sparkles-Inferences` header, re-runs, opt-in automatic re-materialization, the
> seven diagnostics checks, `sparkles infer --status/--check` and the UI panel. It is
> built on durable commit identity, so the §5.1 stopgap was never needed. Phase 2
> shipped as well: staleness limited to default-graph commits, the remaining OWL 2 RL
> checks, the Turtle report, a per-dataset auto setting and superseded automatic runs.
> Phase 3 shipped incremental materialization with the backward/forward algorithm and
> diagnostics over chosen graphs. Phase 4 shipped input graphs, `owl:imports` and RDFS
> on read.
>
> **User docs:** [API: Reasoning status and diagnostics](../API.md#reasoning-status-and-diagnostics) ·
> [API: Input graphs and imports](../API.md#input-graphs-and-imports) ·
> [API: RDFS on read](../API.md#rdfs-on-read) ·
> [Features](../reasoning/README.md#reasoning-validation-and-schema)
>
> This is the design as written before implementation. The [Outcome](#outcome) section at
> the end records how it landed.

This spec builds on the durable commit sequence `seq` from the commit
identity spec ([CI](CI-commit-identity.md)). It uses `Snapshot::commit`,
`Store::head_commit()` and the `Receipt` that `WriteTxn::commit()` returns. In case C08 is
implemented first, §5.1 defines a stopgap counter.

## 1. Summary

Sparkles materializes entailments into the graph `urn:x-sparkles:inferred`. The library
call is `sparkles_reasoner::materialize`, the endpoint is `POST /$/reason/{ds}` and the
command is `sparkles infer`. A run records `{profile, inferred, at}` in
`<db>/reasoning.json` and in the registry. Queries include the inferred graph by default.
Two things are missing:

1. **Freshness is invisible.** After an update, the inferences can lack new entailments
   or keep entailments of deleted triples. Nothing tells the user, the UI or the CLI. The
   README only says "must be re-run after updates".
2. **Inconsistencies go undetected.** The OWL 2 RL rule set leaves inconsistency
   detection out. The header of `rules/owl-rl.rules` says "Not covered: validation /
   inconsistency detection". A contradiction such as an individual in two disjoint
   classes goes unnoticed.

**Goals**

- Record the store position at which the inferences were generated.
- Report `stale` and `commitsSince` in a new status endpoint, in `DatasetInfo`, in
  `/$/stats`, in the CLI, and as a response header on queries that use inferences.
- Offer debounced automatic re-materialization as an opt-in. It is **off** by default.
- Offer an explicit diagnostics report (`GET /$/reason/{ds}/diagnostics`,
  `sparkles infer --check`). It checks a documented, sound subset of the OWL 2 RL
  inconsistency rules with SPARQL over data ∪ inferences.

**Non-goals**

- Claiming OWL consistency. The report can say "violations found" or "none of these
  checks found a violation", never "consistent".
- Incremental maintenance with DRed or similar counting algorithms.
- Explanations beyond the matched evidence.
- Datatype reasoning (`dt-not-type`).
- Checking named graphs other than the default graph.

## 2. User-visible behavior

### 2.1 Reasoning status

The new route `GET /$/reason/{ds}` returns the `ReasoningStatus` below. When nothing is
materialized, it returns `{"reasoning": null, "head": 17}`.

```ts
type ReasoningStatus = {
  profile: string;            // "rdfs" | "rdfs-simple" | "owl-rl" | "rules"
  inferred: number;
  at: string;                 // RFC 3339, when the run committed
  commit: number | null;      // seq at which the inferences were materialized; null = unknown (older Sparkles, or other lineage)
  head: number;               // current head seq (same value as DatasetInfo.head in the CI spec)
  stale: boolean | null;      // null = unknown (commit missing or not comparable)
  commitsSince: number | null;
  staleReason?: string;       // "3 commits since materialization", "inherited from source at clone time", …
  auto: { enabled: boolean; debounceSeconds?: number; scheduledAt?: string /* next planned run */ };
  warnings: string[];         // the last run's warnings (e.g. generalized triples dropped)
};
```

The status also appears in three other places:

- `DatasetInfo.reasoning` gains `commit`, `stale` and `commitsSince`. The existing
  `profile`, `inferred` and `at` fields do not change.
- `DatasetStats` gains `reasoning: ReasoningStatus | null`.
- **A query response header.** When a SPARQL query or a SHACL validation includes the
  inferred graph and the status is stale, the response carries
  `Sparkles-Inferences: stale; commits-since=3`. When `stale` is `null`, the value is
  `unknown`. Fresh inferences send no header. The header is informational and the body
  does not change.

`POST /$/reason/{ds}` keeps its current contract and gains a re-run form. The body
`{"rerun": true}`, or the parameter `?rerun=true`, re-runs the recorded profile with the
stored custom rules text. With no recorded status, it returns 409
`"no recorded reasoning to re-run"`.

### 2.2 Automatic re-materialization (opt-in)

```
sparkles serve --auto-reason 5 [--auto-reason-max-delay 60]
```

With the flag set, a background loop checks every dataset that has a reasoning status
once per second. It starts a `reason` task with the recorded profile when all of these
hold:

- `stale == true`;
- the dataset's `head` has not changed for `--auto-reason` seconds (the debounce);
- no `reason` task for that dataset is running.

The task message starts with `auto:`.

`--auto-reason-max-delay` forces a run when writes never pause for the debounce period.
It defaults to 12 × the debounce. After a failed automatic run, the loop waits for the
next change of `head` before it tries again.

Automatic runs never happen on a `--read-only` server, or for a dataset whose status has
`stale == null`. The loop does not guess.

The default is **off** because each run is costly. `materialize` holds the store's writer
lock for the whole run (`sparkles-reasoner/src/lib.rs`), so every update stalls until it
finishes. Each run recomputes everything, costs O(default graph) and can rebuild a
generation. An operator has to opt into that latency. The UI shows whether auto mode is
on.

### 2.3 Diagnostics

`GET /$/reason/{ds}/diagnostics` takes these parameters:

| Param | Default | Meaning |
|---|---|---|
| `checks` | all Phase 1 checks | Comma-separated check ids (§4.3). |
| `limit` | 100 (max 10000) | Findings reported per check. |
| `reasoning` | `true` if inferences exist | Whether to include `urn:x-sparkles:inferred`. |
| `closure` | `subclass` | With `subclass`, type tests follow `rdfs:subClassOf*`, which is sound under RDFS and OWL 2 RL `cax-sco`. With `none`, only stated types count. |
| `timeout` | server query timeout | Deadline for the whole report. |

The response is `200` whatever the findings:

```ts
type DiagnosticsReport = {
  diagnosticsFormat: 1;
  dataset: string; commit: number /* snapshot seq */; computedAt: string;
  scope: { graph: "default";            // the query default graph, as queries see it
           inferences: { included: boolean; profile?: string; stale?: boolean | null; commitsSince?: number | null };
           closure: "subclass" | "none" };
  status: "violations-found" | "none-found" | "incomplete";
  note: "Checks a fixed subset of OWL 2 RL inconsistency rules; 'none-found' does not establish OWL consistency.";
  checks: { id: string; rules: string[]; severity: "inconsistency" | "warning";
            status: "violations" | "none" | "truncated" | "timeout" | "error";
            findings: number; millis: number; error?: string }[];
  findings: {
    check: string; rule: string; severity: "inconsistency" | "warning";
    focus: Term;                        // Term as in docs/API.md
    evidence: Record<string, Term | Term[]>;
    basis: "asserted" | "uses-inferences";
    message: string;
  }[];
};
```

The overall `status` is the first of these that applies:

1. `violations-found` if any check with `severity: "inconsistency"` has findings;
2. `incomplete` if any check timed out or failed;
3. `none-found` otherwise.

Warnings never make the status `violations-found`.

Errors:

- 400: an unknown check id, or a bad `limit` or `closure`;
- 404: an unknown dataset;
- 501: a build without the `reasoning` feature.

There is no `408` for the report timeout. A timeout marks the remaining checks
`timeout`. The status follows the precedence above. If the report budget expires
before freshness is established, the report keeps its findings and reports unknown
freshness for the included inferences.

### 2.4 CLI

```
sparkles infer --loc DB --status                    # prints the ReasoningStatus as text
sparkles infer --loc DB --check [--checks a,b] [--limit N] [--no-inferences]
               [--closure subclass|none] [--format text|json]
sparkles infer --loc DB --profile owl-rl --check    # materialize, then check
```

`sparkles stats` prints a line such as
`reasoning       owl-rl, 1234 inferred at commit 40 (STALE: 3 commits since)`.

`--check` exits with:

- 0 for `none-found`;
- 1 for `violations-found`, like `sparkles shacl`;
- 2 for `incomplete` or an error.

### 2.5 UI (dataset page, Reasoning panel)

- **Status line and badge.**
  - **Up to date** (green): "owl-rl · 1,234 inferred · at commit 40 · 2 h ago".
  - **Stale · 3 commits since** (amber), with a primary **Re-run reasoning** button
    that calls `POST /$/reason/{ds}` with `{"rerun": true}`.
  - **Freshness unknown** (grey) for a legacy status. It also shows the re-run button.
- **Auto mode.** When auto mode is on, the panel shows "Auto re-run: on (5 s after the
  last update)". When a run is scheduled, it adds "next run in 3 s".
- **Diagnostics sub-panel.**
  - A "Run checks" button, check toggles and a closure toggle.
  - A permanent scope banner with the `note` text. When the inferences are stale, the
    banner adds "inferences are stale: findings marked *uses inferences* may be
    outdated".
  - A findings table with the check, the rule id, the focus, the evidence terms, a basis
    badge and the message. The rule id links to the OWL 2 RL rule table in the docs.
    Clicking the focus opens the explorer.
  - A truncated check shows "first 100 of more" and a "Load 1000" action, which repeats
    the request with a higher `limit`.
- **Query page.** When the response carries `Sparkles-Inferences: stale…`, a thin
  notice appears above the results: "Includes inferences that are 3 commits out of
  date." It links to the dataset page.

## 3. Standards basis

- **OWL 2 Web Ontology Language Profiles, §4.3** (W3C Rec). These rules have `false` in
  the head: `eq-diff1`, `eq-diff2`, `eq-diff3`, `prp-irp`, `prp-asyp`, `prp-pdw`,
  `prp-adp`, `prp-npa1`, `prp-npa2`, `cls-nothing2`, `cls-com`, `cls-maxc1`,
  `cls-maxqc1`, `cls-maxqc2`, `cax-dw`, `cax-adc`, `dt-not-type`. Theorem PR1 states
  that the OWL 2 RL/RDF rules are sound. Every Phase 1 check is one of these rules, or
  combines one with rules from the same tables (`eq-ref`, `eq-sym`, `eq-trans`,
  `cax-sco`, `prp-fp`, `dt-diff`). A finding is therefore a genuine inconsistency of the
  input graph. The converse does not hold, so the report never claims consistency.
- **RDF 1.1 Semantics, RDFS entailment.** The rules `rdfs9` and `rdfs11` justify
  `closure=subclass`.
- **SPARQL 1.1 Query.** The checks are SPARQL SELECTs, and literal inequality uses
  SPARQL `!=`. A type error counts as "not different", so the functional-literal check
  can only under-report.
- **SHACL** (W3C Rec). The Phase 2 Turtle rendering reuses its result vocabulary:
  `sh:focusNode`, `sh:resultSeverity`, `sh:resultMessage` and
  `sh:sourceConstraintComponent`.

## 4. Semantics

### 4.1 Store position and staleness

- **Position.** The store position is `seq` from the CI spec. It is gap-free and
  strictly increasing, with one value per data-changing commit. It survives restart and
  compaction, and compaction does not advance it. `head` is `Store::head_commit().seq`.
- **Recording.** A materialization records the dataset id and the `seq` of **its own
  commit** (`Receipt.commit.seq`, of kind `reason`). A run that changed nothing
  (`Receipt.committed == false`) records the unchanged head, which is where it read the
  data.
- **Deriving the status.** The status follows from `head` and the recorded `commit`:

  | Recorded `commit` | Condition | `stale` | `commitsSince` |
  |---|---|---|---|
  | Absent, or recorded under another dataset id or another position source (§5.1) | any | `null` | `null` |
  | Present | `head == commit` | `false` | 0 |
  | Present | `head > commit` | `true` | `head − commit` |
  | Present | `head < commit` (a restored or replaced database) | `true` | `null`, with `staleReason: "store position moved backwards"` |
  | Any, with `inheritedStale: true`, which a [C06](C06-clone-to-sandbox.md) clone writes | any | `true` | `null`, with `staleReason: "inherited from source at clone time"` |

- **Phase 1 is conservative.** Any commit makes the inferences stale, including a
  commit that only touches named graphs the reasoner does not read. Phase 2 narrows this
  to commits that touch the default graph or the inferred graph (§6).
- **Clearing.** `DELETE /$/reason/{ds}` removes the status, as it does today.

### 4.2 Diagnostics scope and soundness

- **Data.** The checks run on one snapshot, over the query default graph. With
  `reasoning=true`, the default graph also includes `urn:x-sparkles:inferred` through
  `QueryOptions::default_graph_extra`, the same way queries include it.
- **Stale inferences.** Stale inferences can contain entailments of deleted triples. So
  every finding is checked again with the same bindings against asserted data only, as
  an ASK with `reasoning=false`. `basis` is `asserted` when that ASK holds and
  `uses-inferences` otherwise. With fresh inferences, both kinds of finding are sound.
  With stale inferences, only `asserted` findings are guaranteed to hold for the current
  data, and the UI and the CLI say so.
- **No unique name assumption.** Two different IRIs are never reported as different
  individuals unless `owl:differentFrom` or `owl:AllDifferent` says so.

### 4.3 Phase 1 checks

`T(x, C)` means `?x rdf:type ?C`, or `?x rdf:type/rdfs:subClassOf* ?C` with
`closure=subclass`. `S(x, y)` means `?x (owl:sameAs|^owl:sameAs)* ?y`, which covers
`eq-ref`, `eq-sym` and `eq-trans`.

| id | Rules | Severity | Condition | Evidence |
|---|---|---|---|---|
| `nothing-member` | `cls-nothing2` (+`cax-sco`) | inconsistency | `T(x, owl:Nothing)` | `type`, the stated type |
| `disjoint-classes` | `cax-dw` | inconsistency | `c1 owl:disjointWith c2` in either direction, with `T(x,c1)` and `T(x,c2)`. Reported once per `x` and unordered `{c1,c2}`. | `classes: [c1, c2]` |
| `all-disjoint-classes` | `cax-adc` | inconsistency | `d a owl:AllDisjointClasses ; owl:members/rdf:rest*/rdf:first c1, c2`, with `c1 ≠ c2`, `T(x,c1)` and `T(x,c2)` | `axiom: d`, `classes` |
| `same-different` | `eq-diff1` (+`eq-ref`, `eq-sym`, `eq-trans`, `dt-eq`) | inconsistency | `x owl:differentFrom y` and `S(x, y)`, or `S(x, v1)` and `S(y, v2)` for literals of one data value (roadmap item 1742). This includes `x owl:differentFrom x`. | `other: y`, and `values: [v1, v2]` for a value |
| `functional-literal-conflict` | `prp-fp` + `dt-diff` + `eq-diff1` | inconsistency | `p a owl:FunctionalProperty`, `x p v1` and `x p v2`, where both values are literals whose data values differ under the OWL 2 datatype map (roadmap item 518). Reported once per unordered pair. | `property: p`, `values: [v1, v2]` |
| `thing-empty` | OWL semantics (the domain is non-empty) | inconsistency | `owl:Thing rdfs:subClassOf owl:Nothing`, or `owl:Thing owl:equivalentClass owl:Nothing` in either direction | `axiom` |
| `unsatisfiable-class` | lint | **warning** | `c rdfs:subClassOf+ owl:Nothing`, `c ≠ owl:Nothing`, and `c` has no members. A class with members is reported by `nothing-member`. | `path` |

Phase 1 leaves out the following rules. They are candidates for Phase 2 and use the same
machinery:

- `prp-irp`, `prp-asyp`, `prp-pdw`, `prp-adp`;
- `cls-com`, `cls-maxc1`, `cls-maxqc1`/`cls-maxqc2`;
- `eq-diff2`/`eq-diff3` (`owl:AllDifferent`);
- `prp-npa1`/`prp-npa2`.

Two things are never checked: `dt-not-type`, and anything that needs
`owl:equivalentClass` or `owl:intersectionOf` reasoning beyond what the materialized
graph contains.

Two details of the functional-property check:

- **Literal value comparison.** `30` and `"30"^^xsd:decimal` are the same value and give
  no finding. `30` and `31` are different values and give a finding. Phase 1 compared
  values with SPARQL and left out pairs such as `"1"^^xsd:integer` and `"1"`, which raise
  a type error. Roadmap item 518 compares data values under the OWL 2 datatype map
  instead, which reports such a pair, since the value spaces are disjoint.
- **IRI values.** Two IRI values of a functional property only entail `owl:sameAs`.
  They are reported only by `same-different`, when they are also `owl:differentFrom`.

### 4.4 Limits and errors

- Each check is one SPARQL SELECT with `max_rows = 2·limit + 2`. Rust code deduplicates
  the rows for unordered pairs. A check is `truncated` when more than `limit` findings
  remain.
- The checks share the report's deadline. A check that would start after the deadline
  is marked `timeout` and does not run.
- A SPARQL error in a check sets the check's status to `error` and records the message.
  Such an error is a bug, so the report shows it instead of hiding it.
- Diagnostics only read, so they run on `--read-only` servers and take no writer lock.
- Configuration: `--auto-reason SECS` (default off) and `--auto-reason-max-delay SECS`.
  Phase 1 has no per-dataset auto setting.

## 5. Design sketch

### 5.1 Store position

**Preferred: implement after CI Phase 1.** C08 then uses:

- `Store::head_commit().seq` for `head`;
- the `Receipt` from `WriteTxn::commit()` for the materialization's own commit. Reading
  the head after committing would race with other writers. The reasoner writes with
  `write_as(Reason)` / `write_as(ReasonClear)`, as the CI spec defines;
- `Store::dataset_id()`, stored next to the position, so that a clone or a re-created
  dataset never compares positions from another lineage.

**Stopgap, only if C08 must ship before CI.** `Snapshot::version` cannot serve as the
position. It counts the WAL commits replayed since the current generation, so it resets
at restart, and pure compactions bump it in memory. The stopgap adds a durable counter
instead:

- **Format.** `IndexMeta.data_version: u64` with `#[serde(default)]`.
- **`Store::open`.** `data_version = meta.data_version + committed WAL transactions
  replayed`.
- **`publish_log`.** Adds 1 when the log is non-empty.
- **`rebuild_locked`.** Takes `data_changed: bool`, which is false for `compact()`, and
  writes `snap.data_version + data_changed` into the new `meta.json`. That file is
  durable before `CURRENT` switches. After a crash, either the old generation and its
  WAL survive or the new generation with an empty WAL does, and both give the right
  counter.
- **Commit.** `WriteTxn::commit_data_version()` returns the value it published.

A stopgap status records `"positionSource": "data-version"` instead of `"commit"`. When
CI lands, its baseline commit restarts the numbering, so a status recorded under the
stopgap reads as `stale: null`. The UI then shows "Freshness unknown" and offers a
re-run. CI does not reuse the stopgap field, and the stopgap uses none of the WAL spare
bytes that CI claims.

### 5.2 Reasoning status file

`reasoning.json` gains new fields. All of them are `#[serde(default)]`, so older files
still parse:

```json
{ "reasoningFormat": 2, "profile": "owl-rl", "inferred": 1234, "at": "2026-09-30T10:00:00Z",
  "commit": 40, "positionSource": "commit", "datasetId": "3f1c9a2e-…",
  "rules": null, "warnings": [], "millis": 812 }
```

`positionSource` is `"commit"` under CI and `"data-version"` under the stopgap. The
stopgap writes no `datasetId`.

- `rules` holds the custom rules text for the `rules` profile, so that a re-run or auto
  mode can repeat it.
- `ReasoningInfo` in `state.rs` gets the same fields, and the registry entry still
  embeds it.
- `write_reasoning_file` becomes atomic, with the same pattern as
  `save_registry_locked`: write a temporary file, `sync_all`, rename, then sync the
  directory. Today it calls a plain `std::fs::write`, and a torn file silently loses the
  status.
- **Ordering.** The data commit comes first, then the status file. A crash in between
  leaves the old status with an older `commit`, which reads as *stale*. That errs on the
  safe side. `clear` uses the same order: it removes the data first and the file second.
  A crash in between leaves a status whose `commit` is behind, which again reads as
  stale.

### 5.3 Reasoner and server changes

**`sparkles-reasoner`**

- With CI, `materialize` returns its `Receipt` in `ReasonReport.receipt`. Under the
  stopgap it returns the data version instead.
- A new module, `diagnostics.rs`, exposes
  `pub fn diagnose(snap: Arc<Snapshot>, opts: &DiagnoseOptions) -> Result<DiagnosticsReport>`.
  It runs the check queries through `sparkles::sparql::query` and sets
  `default_graph_extra = [INFERRED_GRAPH]` when inferences are included.
- The query texts live in `crates/sparkles-reasoner/diagnostics/*.rq`, one file per
  check, loaded with `include_str!`. The `closure` setting is substituted as `rdf:type`
  or `rdf:type/rdfs:subClassOf*`. `docs/API.md` links the files so that anyone can audit
  the checks.
- The basis re-check runs one ASK per finding, with `initial_bindings` set and
  `default_graph_extra` empty.

**`sparkles-server`**

- `http.rs` adds the routes `get(reason_status)` on `/$/reason/{ds}` and
  `/$/reason/{ds}/diagnostics`.
- `dataset_info` and `stats` add the status fields.
- `query_endpoint` and `shacl` add the `Sparkles-Inferences` header when
  `default_graph_extra` includes the inferred graph and the status is not fresh.
- `reason` accepts `rerun`.
- `state.rs` adds `auto_reason: Option<AutoReason { debounce, max_delay }>` to
  `AppState`, and `serve` starts one thread for it.
  - The thread keeps `HashMap<ds, (last_head, first_seen: Instant, stale_since: Instant)>`.
  - It skips datasets that have a running `reason` task, which it finds by scanning
    `tasks`.
  - It calls `start_task` with the same closure as `reason`, factored out into
    `fn run_reason(ds, profile, trigger)`.

**`main.rs`:** the `infer` command becomes
`Infer { status, check, checks, limit, no_inferences, closure, format }`.

**UI:**

- `api.ts` adds `reasonStatus`, `diagnostics`, `rerunReasoning` and their types.
- The Reasoning panel works as §2.5 describes.
- The `query` page reads the response header.

## 6. Phasing

**Phase 1 (MVP, about one day):**

- the store position from CI, or the §5.1 stopgap if CI is not there;
- `ReasonReport.receipt`, and `reasoning.json` v2 written atomically;
- `GET /$/reason/{ds}`, plus the status fields in `DatasetInfo` and `/$/stats`;
- the `Sparkles-Inferences` header;
- `rerun`;
- `--auto-reason` with debounce and max delay;
- diagnostics with the seven checks of §4.3, JSON only, with the basis re-check;
- `sparkles infer --status/--check`;
- the UI badge, re-run button and diagnostics panel;
- tests for §7.

**Phase 2:**

- **Precise staleness.** Each commit records one bit that says whether it touched the
  default graph or the inferred graph. The reasoner's only input is the default graph.
  The status then compares the last such commit (`inputCommit`) with the recorded
  `commit`, while `commitsSince` still counts all commits. This needs an extension to
  CI, coordinated with that spec. CI's WAL commit record keeps bytes `27..29` reserved,
  and its catalog record has free flag bits in byte 45.
- **More checks:** `prp-irp`, `prp-asyp`, `prp-pdw`, `prp-adp`, `cls-com`,
  `cls-maxc1`, `cls-maxqc1`/`2`, `eq-diff2`/`3`, `prp-npa1`/`2`.
- **Turtle rendering** as `spx:DiagnosticsReport` with SHACL result properties. It
  omits `sh:conforms`, which would overclaim.
- **A per-dataset auto setting**, stored in `reasoning.json`.
- **Task cancellation**, so that a newer commit can supersede a running automatic run.

**Phase 3:** incremental, DRed-style materialization to make auto mode cheap, and
diagnostics over chosen named graphs.

**Phase 4:** input graphs other than the default graph, `owl:imports`, staleness over
every input graph, and Jena's RDFS on read. §11 describes it.

## 7. Acceptance examples

The examples use dataset `t`, with `ex:` = `http://ex.org/`.

**A. Freshness lifecycle:**

1. Bulk-load `ex:C rdfs:subClassOf ex:B . ex:x a ex:C .`, then `POST /$/reason/t`
   `{"profile":"rdfs"}` and wait for the task. Then `GET /$/reason/t` →
   `stale:false, commitsSince:0, commit:S, head:S`.
2. `INSERT DATA { ex:y a ex:C }` → `stale:true, commitsSince:1, head:S+1`.
   `SELECT * { ?s a ex:B }` responds with `Sparkles-Inferences: stale; commits-since=1`.
3. `POST /$/compact/t` → still `commitsSince:1`.
4. Restart the server → still `commitsSince:1`.
5. `POST /$/reason/t {"rerun":true}` → `stale:false` and `commit:S+2`, a commit of kind
   `reason`. The query returns `ex:x` and `ex:y` with no header.

**B. Legacy or foreign status.** Write `reasoning.json` without `commit` and restart. The
status shows `stale:null` and `commitsSince:null`, and the UI shows "Freshness unknown".
Auto mode never triggers on it. A status whose `datasetId` differs from
`Store::dataset_id()` behaves the same way.

**C. Auto mode.** Run `serve --auto-reason 1 --auto-reason-max-delay 3`.

- One insert: within about 2 s, a task `kind:"reason"` with message `auto: …` completes
  and the status is fresh.
- Inserts every 200 ms for 6 s: at least one automatic run starts within 3 s of the
  first insert, and the status becomes fresh after the writes stop.
- With `--read-only`, no automatic run happens.

**D. Disjointness with closure:**

```turtle
ex:Cat owl:disjointWith ex:Dog . ex:Kitten rdfs:subClassOf ex:Cat .
ex:tom a ex:Kitten, ex:Dog .
```

With no reasoning, `GET /$/reason/t/diagnostics` gives `status:"violations-found"` and
one finding:

```json
{"check":"disjoint-classes","rule":"cax-dw","severity":"inconsistency",
 "focus":{"type":"uri","value":"http://ex.org/tom"},
 "evidence":{"classes":[{"type":"uri","value":"http://ex.org/Cat"},{"type":"uri","value":"http://ex.org/Dog"}]},
 "basis":"asserted","message":"ex:tom is an instance of the disjoint classes ex:Cat and ex:Dog"}
```

With `closure=none`, the result is `status:"none-found"`. This shows that the scope is
explicit.

**E. `owl:Nothing`:**

- `ex:x a owl:Nothing .` → `nothing-member`, rule `cls-nothing2`.
- `ex:E rdfs:subClassOf owl:Nothing .` with no members → an `unsatisfiable-class`
  warning and `status:"none-found"`.
- Adding `ex:e a ex:E` → a `nothing-member` finding with evidence `type: ex:E`, and
  `violations-found`.

**F. sameAs / differentFrom:**

- `ex:a owl:sameAs ex:b . ex:b owl:differentFrom ex:a .` → one `same-different`
  finding.
- `ex:c owl:differentFrom ex:c .` → one finding.
- `ex:d owl:sameAs ex:e . ex:e owl:sameAs ex:f . ex:d owl:differentFrom ex:f .` → one
  finding, through the transitive path.
- `ex:g owl:sameAs 1 . ex:h owl:sameAs "01"^^xsd:int . ex:g owl:differentFrom ex:h .` →
  one finding, through two forms of one value. With `"1.0E0"^^xsd:double` in place of
  `"01"^^xsd:int` there is none, since the value spaces are disjoint.

**G. Functional literals:**

```turtle
ex:age a owl:FunctionalProperty .
ex:p ex:age 30, "30"^^xsd:decimal, 31 .
ex:q ex:age ex:v1, ex:v2 .
```

There are two findings, both with focus `ex:p`, for the value pairs `{30, 31}` and
`{"30"^^xsd:decimal, 31}`. The pair `30` and `"30"^^xsd:decimal` gives no finding. `ex:q` gives none
either, because its values are IRIs and there is no unique name assumption.

**H. AllDisjointClasses:**
`[] a owl:AllDisjointClasses ; owl:members (ex:A ex:B ex:C) . ex:z a ex:A, ex:C .` →
one finding with `classes [A, C]`.

**I. Stale basis:**

- Load `ex:K rdfs:subClassOf ex:Cat . ex:Cat owl:disjointWith ex:Dog . ex:k a ex:K, ex:Dog .`
  and materialize rdfs.
- Run `DELETE DATA { ex:k a ex:K }`.
- Run diagnostics with `closure=none`. The finding for `ex:k` is still reported, through
  the stale inferred triple `ex:k a ex:Cat`, with `basis:"uses-inferences"`. The scope
  shows `stale:true`, and the UI banner warns.
- After `rerun`, there is no finding.

**J. Truncation.** 150 individuals are each typed `ex:Cat` and `ex:Dog`. With
`limit=100`, the check has `status:"truncated"` and `findings:100`, and the overall
status is `violations-found`. With `limit=1000`, all 150 are reported.

**K. `thing-empty`:** `owl:Thing rdfs:subClassOf owl:Nothing .` → one inconsistency
finding.

**L. CLI:**

- `sparkles infer --loc db --check` on data D → exit 1, and the text output lists
  `cax-dw ex:tom …`.
- On clean data → exit 0, with the output `none-found (7 checks; this is not a full OWL
  consistency check)`.
- `--checks bogus` → exit 2.
- `sparkles infer --loc db --status` after an update prints `STALE (1 commit since)`.

## 8. Rejected alternatives

- **Timestamp-based freshness**, comparing `at` with the last write time. Clocks move,
  and write times are not recorded durably. A commit counter is exact.
- **Using `Snapshot::version`.** It is not durable, and compaction changes it (§5.1).
- **Auto re-materialization on by default.** It holds the writer lock and recomputes
  everything after every burst of writes. Users who did not ask for the feature would
  see surprising latency.
- **Re-materializing synchronously inside each update request.** It has the same cost,
  and it makes update latency unbounded.
- **Inconsistency rules inside the forward rule set**, as derived facts in the style of
  Jena's `rb:violation`. Diagnostics would then sit in the inferred graph and go stale
  with it, and the data would need a violation vocabulary. Separate SPARQL checks stay
  explicit, auditable and on demand.
- **Full OWL consistency checking** with a DL tableau reasoner. It would contradict the
  rule that a subset checker never claims consistency, so it is outside the design of
  this spec. [ROADMAP](../ROADMAP.md) item 457 plans a bridge to external DL reasoners
  under [F24](F24-owl-classification/README.md).
- **Reusing `sh:ValidationReport` with `sh:conforms`.** `sh:conforms true` would read
  as a guarantee.

## 9. Open questions

1. Should `closure` default to `none` when fresh materialized inferences exist, since
   RDFS already provides the closure? The spec always keeps `subclass`, which is sound
   and makes the checks useful without reasoning.
2. Should the `Sparkles-Inferences` header also be sent on fresh results
   (`fresh; commit=40`)? The spec sends it only when the inferences are not fresh, so
   responses stay unchanged in the common case.
3. `unsatisfiable-class` is a warning, not an inconsistency. Should warnings be off by
   default?
4. Should auto mode be allowed per dataset in Phase 1? The spec makes it server-wide to
   keep the MVP small.
5. Should the §5.1 stopgap be skipped entirely, so that C08 waits for CI Phase 1? The
   spec prefers that order. The stopgap exists only so that C08 is not blocked.

## 10. Sources

- Sparkles repository:
  - [CI-commit-identity.md](CI-commit-identity.md), a sibling spec: `seq`,
    `head`, `Receipt`, `write_as(Reason)`, the dataset id, and the layouts of the WAL
    commit record and the catalog.
  - `crates/sparkles-reasoner/src/lib.rs`: `materialize`, which holds the writer lock
    for the whole run, reads the default graph and commits in bulk. Also `clear` and
    `ReasonReport`.
  - `crates/sparkles-reasoner/rules/owl-rl.rules`: the covered and uncovered rules.
  - `crates/sparkles-core/src/store.rs`: `Snapshot::version`, the WAL record layout
    (`WAL_REC`, `WAL_COMMIT`, spare bytes), the replay in `Store::open`,
    `rebuild_locked`, and `WriteTxn::commit`/`publish_log`.
  - `crates/sparkles-core/src/builder.rs`: `IndexMeta`, `FORMAT_VERSION`.
  - `crates/sparkles-core/src/sparql/mod.rs`: `QueryOptions::{default_graph_extra,
    initial_bindings, max_rows}`, `query`.
  - `crates/sparkles-runtime/src/state.rs`: `ReasoningInfo`, `read_reasoning_file`/
    `write_reasoning_file`, the registry, tasks.
  - `crates/sparkles-runtime/src/http.rs`: `reason`/`unreason`, `query_options`,
    `dataset_info`, `stats`.
  - `crates/sparkles-server/src/main.rs`: `infer`, `stats`.
  - `ui/src/routes/datasets/[name]/+page.svelte`: the Reasoning panel.
  - `README.md`, whose known gaps said "must be re-run after updates; no inconsistency
    detection", and `docs/API.md`.
- W3C, *OWL 2 Web Ontology Language Profiles (Second Edition)*, §4.3, rule tables and
  Theorem PR1: https://www.w3.org/TR/owl2-profiles/. Fetched for this spec to confirm
  the list of rules with a `false` conclusion.
- W3C RDF 1.1 Semantics (RDFS entailment rules), SPARQL 1.1 Query (operator mapping
  and `!=` type errors) and SHACL (result vocabulary). Cited from working knowledge and
  not re-fetched.
- Apache Jena documentation on `rb:violation`-style validation in rule reasoners. Cited
  from working knowledge, only as a rejected alternative, and not re-fetched.

## 11. Phase 4: input graphs, imports and RDFS on read

Phases 1 to 3 reason over the default graph alone. An ontology kept in a named graph, or
one that the data imports with `owl:imports`, takes no part. Jena's `OntModel` follows
imports, and Fuseki can answer queries over the RDFS closure of a dataset without
materializing it (`--rdfs FILE`, `ja:DatasetRDFS`). Phase 4 adds both.

### 11.1 Input graphs

A materialization reads a set of input graphs. The request names them:

| Field | Default | Meaning |
|---|---|---|
| `dataGraphs` | `["default"]` | Graphs whose triples the rules read: `default` or graph IRIs. |
| `ontologyGraphs` | `[]` | Graphs that hold the ontology, read the same way. |
| `imports` | `"dataset"` | `none` ignores `owl:imports`. `dataset` follows them to graphs of the dataset. `fetch` also fetches missing ones (§11.2). |
| `locationMapping` | none | Jena-style mappings from an import IRI to another location (§11.2). |
| `refreshImports` | `false` | Fetch again the imports that an earlier run fetched. |

The reasoner reads the union of the triples of every input graph. A blank node that
occurs in two graphs is one node, as in the union default graph. The rules make no
difference between data and ontology graphs. The split records what each graph is for,
and the inferred graph can never be an input. Every derived triple that is in none of
the input graphs goes to `urn:x-sparkles:inferred`, so queries that add the inferred
graph to the default graph see the entailments of the whole input. The ontology triples
themselves stay in their graphs.

`sparkles infer` takes `--data-graph`, `--ontology-graph`, `--imports`,
`--location-mapping FILE` and `--refresh-imports`. The status records the request, so
re-runs and automatic runs read the same graphs.

### 11.2 `owl:imports`

An import is a triple `?o owl:imports <I>` in an input graph, imported graphs included.
Objects that are not IRIs are ignored with a warning. A location mapping first turns `I`
into a location `L`. An exact entry (`name` → `altName`) wins over a prefix rewrite
(`prefix` → `altPrefix`), and among prefixes the longest match wins. Without a mapping,
`L` is `I`. Jena's location-mapping files use the same two forms (`lm:name`/`lm:altName`
and `lm:prefix`/`lm:altPrefix`), and the CLI reads such a file.

The import then resolves to the first of these that exists:

1. the named graph `I`;
2. the named graph `L`, when it differs from `I`;
3. with `imports: "fetch"`, the document at `L`, when `L` is an `http`, `https` or `file`
   URL. The run loads it with `LOAD <L> INTO GRAPH <I>`, so the copy is kept in the
   dataset as graph `I`.

Fetches follow the rules of `LOAD`. That means the outbound policy (`--outbound-*`),
the response ceiling and timeouts, content negotiation and compressed bodies, and for
`file:` URLs `serve --load-dir`. The fetches of one run share one request budget
(`--outbound-request-max-mb`, `--outbound-request-timeout`), and a run follows at most
100 imports. A run fetches before it takes the writer lock, each document in its own
commit, and then reads the dataset as usual. A later run finds the copy in the dataset
and does not fetch it again, so the inferences do not depend on the network and a run
can be repeated. `refreshImports` replaces the copies that an earlier run fetched, each
in one commit.

An import that does not resolve gives a warning, and the run goes on without it. Its
graph name still counts as an input for staleness, so loading the graph later makes the
inferences stale. Cycles and repeated imports are read once. A failed fetch is a warning,
except that a refused destination or a spent budget fails the run, as it fails an update.

### 11.3 Staleness

The status records the configuration and the resolved input graphs, including the names
of imports that did not resolve. The inferences are fresh while no commit after the
recorded one changed one of these graphs. The commit's flag answers for the default
graph, as in Phase 2. For named inputs the server checks the changes of each commit
through the requested position. Suppose a run records commit N. Adding a triple to a
watched graph at N+1 and removing it at N+2 makes both positions stale. A transaction
that cancels its own addition and commits only an unrelated change leaves the run fresh.

The server reads the change log in bounded windows and compares each missing commit
with its parent for the watched graphs. A complete log prefix can be reused within the
same open generation while the log retains it. The first changed commit makes that
position and later positions stale. Earlier positions use only the changes through
their own commit. A witnessed change after a gap proves staleness at that position
without establishing freshness before it. After a same-head replica replacement,
the durable generation floor excludes the previous log and cached answers, including
after reopen. A reader holding a snapshot from below that floor cannot use the
replacement history to establish freshness, even at an equal commit. Compaction
alone leaves earlier snapshots eligible. The server compares consecutive retained
states within the read budget.
If the check cannot establish whether the inputs changed, the status
is stale with the reason "the changes since the materialization can no longer be read".
A commit that adds or removes an
`owl:imports` triple changes an input graph, so it makes the inferences stale too.

### 11.4 Incremental runs

An incremental run takes the changes of the union of the input graphs. A triple joins
the union when it is added to a graph and was in no input graph before. It leaves the
union when it is removed and remains in no input graph. The closure kept in memory, and
the state saved with a persistent dataset, record the input graphs.

A run materializes in full, with the fallback reason "the input graphs changed", when
the set of input graphs differs from the recorded one. That happens when the request
names other graphs, an import is added or removed, a mapping changes, or a missing
import now resolves. Changes to the content of an ontology graph do not force a full
run. Backward/forward maintains schema triples like any other, and the rule for large
deletions counts the triples of the union.

### 11.5 RDFS on read

RDFS on read answers queries over the RDFS closure of each graph with respect to a fixed
schema, without materializing anything. It follows Jena's `MatchRDFS` exactly, which
covers a subset of RDFS:

- `rdfs:subClassOf` and `rdfs:subPropertyOf` are closed transitively over the schema. A
  class is its own superclass only through a cycle or an explicit `C rdfs:subClassOf C`.
- `rdfs:domain` and `rdfs:range` apply to the property that declares them. A domain or
  range is not inherited by subproperties.
- Only the schema defines the vocabulary. Data triples with these predicates are matched
  as plain triples and change no answer.
- The schema's own triples are not added to the data.

Jena answers a triple pattern by its shape. Writing `sup(C)` for the strict superclasses
of `C` and `psup(p)` for the strict superproperties of `p`, a pattern matches:

| Pattern | Matches |
|---|---|
| `s p o`, `p` a property other than the three below | Stored `s p o`, plus `s q o` for each subproperty `q` of `p`. |
| `s rdfs:subClassOf o`, `s rdfs:subPropertyOf o` | Stored triples only. |
| `s rdf:type o` with `s` or `o` constant | Stored types, the domains of the properties of `s`, the ranges of the properties pointing at `s`, and their superclasses. A literal gets a range type. |
| `?s rdf:type ?o` | The same, except that a literal gets no range type, and `s q o` counts as a type when `rdf:type` is in `psup(q)` and the schema has a class hierarchy. |
| `s ?p o` with `s` constant | The triples with subject `s` and what one rule step adds to them. Superproperties apply only when the schema has a class hierarchy. |
| `?s ?p o` with `o` constant | Stored triples with object `o`, the instances of `o` as for `rdf:type`, and the superproperties of every predicate. |
| `?s ?p ?o` | The union of the cases above. |

A schema without `rdfs:subClassOf`, `rdfs:domain` and `rdfs:range` triples answers type
patterns from stored triples. Jena's applies the shape that its evaluation sees. In a
join, a variable that an earlier pattern bound makes the pattern a constant one, so
Jena's answers to the `?s rdf:type ?o` and `s ?p o` shapes can depend on the order in
which it evaluates. Sparkles takes the shape from the pattern as written. Jena may also
return a derived triple more than once, for example a type that two stored types share.
Sparkles returns each triple once per graph. The derived triples differ only in two edge
cases, literals with a range type and subproperties of `rdf:type`.

**Where it applies.** The planner rewrites the query algebra before it plans it. Each
triple pattern whose answer can change becomes a union of stored-triple patterns with
the schema's terms as constants, under `DISTINCT` on the pattern's variables. Patterns
that cannot change stay as they are, so they keep every index optimization. The rewrite
applies in every graph, including `GRAPH ?g`, the union graph and a merged default
graph. Each graph is closed on its own, as in Jena, where every graph of the dataset is
wrapped with the schema. It applies to SELECT, ASK, CONSTRUCT and DESCRIBE patterns,
`EXISTS`, subqueries and update `WHERE` clauses. A property path link `p` becomes
`p|q…` for the subproperties `q`. Sequences, alternatives and inverses that contain
`rdf:type` or a negated property set are split into triple patterns. Inside `*`, `+` and
`?`, an `rdf:type` link and a negated property set match stored triples only.

Graph Store reads, DESCRIBE's descriptions, the reasoner, schema reports, SHACL and
full-text search read stored triples. Updates write to the stored graphs, as in Jena.

**Configuration.** RDFS on read is a dataset setting. `PUT /$/rdfs/{ds}` sets it with
`{"graph": IRI}`, a graph of the dataset whose current triples are the schema, or with
an RDF body, which is stored with the dataset. `GET` reports it and `DELETE` removes it.
`serve --rdfs NAME=FILE` sets it at startup, like Fuseki's `--rdfs`, and
`sparkles query --rdfs FILE` applies it to one local query. The setting of a persistent
dataset is kept in `rdfs.json`. A schema graph is read again after a commit, when a query
needs it, unless the later state is a plain snapshot that resolves the graph and the
subclass, subproperty, domain and range predicates to the same IDs and a bounded walk of
the delta finds no changed triple of those predicates in the graph. Such a state reuses
the schema, as [Memory and caches](../USAGE.md#memory-and-caches) describes. Schema terms
that are blank nodes cannot be constants of the rewritten query, so they are left out
with a warning. Everyone who may query the dataset sees the
consequences of the schema, whatever graphs they may read.

**Testing.** Fixtures run the same queries over the same data and schema in Jena 6.2
(`sparql --desc` with a `ja:DatasetRDFS` assembler) and in Sparkles, and compare the
answers as sets. A script regenerates the expected answers from Jena.

### 11.6 Acceptance examples

**M. Ontology in a named graph.** Load `ex:Cat rdfs:subClassOf ex:Animal` into graph
`ex:onto` and `ex:tom a ex:Cat` into the default graph. Materialize with
`ontologyGraphs: ["http://ex.org/onto"]`. Then `ex:tom a ex:Animal` is in the inferred
graph, and the subclass triple is not. Inserting `ex:Animal rdfs:subClassOf ex:Thing`
into `ex:onto` makes the status stale, and an incremental re-run adds `ex:tom a
ex:Thing`.

**N. Imports.** The default graph holds `<> owl:imports <http://ex.org/onto>` and the
dataset has the graph `http://ex.org/onto`. A run reads it without configuration. With
`imports: "fetch"` and the graph missing, a run loads it from the URL into the graph
`http://ex.org/onto`, and a second run makes no request. With a mapping from
`http://ex.org/` to `http://mirror.example/`, the document comes from the mirror and is
still kept as graph `http://ex.org/onto`.

**O. RDFS on read.** With the schema `ex:Cat rdfs:subClassOf ex:Animal .
ex:owns rdfs:range ex:Pet .` and the data `ex:tom a ex:Cat . ex:ann ex:owns ex:rex .`,
`SELECT ?x { ?x a ex:Animal }` returns `ex:tom`, and `SELECT ?t { ex:rex a ?t }` returns
`ex:Pet`, as Jena does. Nothing is written to the dataset.

## Provenance

The [design source list](#10-sources) records this spec's existing sources.
Its Outcome records implementation decisions and departures. No separate
adoption entry existed in the former central provenance registry.

## Outcome

Named input graphs use the same intervening-commit rule for status and automatic
reasoning. A removal in a later commit cannot undo a change for freshness purposes.
The tests in `auto_reasoning::named_freshness` cover reversed edits, backward reads,
reopens and distinct copies with matching dataset identifiers and commit numbers.

**Delivered.** Phase 1 landed on 2026-09-30, after durable commit identity. Freshness
was therefore based on commit `seq` and the dataset id from the start, and the §5.1
data-version stopgap was never built (open question 5). Phase 1 shipped:

- a versioned `reasoning.json`, written atomically, that records the dataset id and the
  run's own commit, or the unchanged head the run read;
- `GET /$/reason/{ds}`, with the same status in dataset info and `/$/stats`;
- the `Sparkles-Inferences` header on queries and SHACL validations that include stale
  or unknown inferences;
- `POST /$/reason/{ds}` with `{"rerun": true}`, custom rules included;
- `serve --auto-reason SECS [--auto-reason-max-delay SECS]`. It is off by default and
  never runs for unknown freshness or on read-only servers;
- `sparkles_reasoner::diagnostics`, with the seven checks of §4.3 and the basis re-check
  against asserted data. Each check is one SPARQL file under
  `crates/sparkles-reasoner/diagnostics/`, linked from the API reference;
- `sparkles infer --status` / `--check`, a reasoning line in `sparkles stats`, and the
  UI's reasoning panel with a freshness badge, a re-run button, the auto-mode line and a
  diagnostics sub-panel.

**Decisions.** The maintainer decided that automatic re-reasoning stays off by default
and that the status keeps the canonical profile name. The other open questions kept the
spec's proposals: `closure=subclass` by default, the header only when inferences are not
fresh, the `unsatisfiable-class` warning in the default run, and auto mode as a
server-wide setting.

**Later additions.** Clones rebase the status ([C06](C06-clone-to-sandbox.md)).
GeoSPARQL added the optional `vocabularies` and `geoDefaultGeometry` fields to the status
([G01](G01-geosparql/README.md)). Write-time validation can refuse a reasoning run's commit and
puts the reason in the task's error ([C10](C10-write-time-validation.md)).

**Phase 2.** Phase 2 landed on 2026-10-02 with these parts:

- **Precise staleness.** Each commit records one bit that says whether it may have
  changed the default graph. The catalog keeps it in flag bit 3 of byte 45, set when
  the default graph is known to be unchanged, so older records read as changed. A bulk
  commit keeps it in `commit.json`, and replay recomputes it from the WAL's data
  records. The WAL commit record therefore stays as CI defines it. The status is fresh
  while no commit after the recorded one has the bit, and `commitsSince` still counts
  every commit. Automatic runs follow the same rule.
- **More checks.** Nine checks cover the twelve rules of §4.3's candidate list. Rules
  that differ only in their vocabulary share a check: `all-different` reports `eq-diff2`
  or `eq-diff3`, `max-qualified-cardinality-zero` reports `cls-maxqc1` or `cls-maxqc2`,
  and `negative-property-assertion` reports `prp-npa1` or `prp-npa2`. List members are
  matched by position, so a member listed twice counts as two members, as the rules
  say. Cardinalities match the value 0 of any numeric datatype. Roadmap item 1742 later
  made `same-different`, `all-different` and `negative-property-assertion` compare
  literals by data value as well as by term, so two members whose `owl:sameAs` classes
  hold `1` and `"01"^^xsd:int` are the same individual, and a target value of `1` is
  denied by `"01"^^xsd:int`. Their candidates are read in pages that the limit on
  findings does not cut, as [F23](F23-reasoner-core/SPEC.md#literal-value-equality)
  describes.
- **Turtle rendering.** `format=turtle`, or an `Accept` header that prefers Turtle,
  returns a `spk:DiagnosticsReport`. The prefix is `spk:` instead of `spx:`, because
  `urn:x-sparkles:` already has that prefix for the vector terms ([F04](F04-vector-search.md)).
  Findings use the SHACL result properties, and
  `sh:sourceConstraintComponent` names the check. There is no `sh:conforms`.
  `sparkles infer --check --format turtle` prints the same.
- **Per-dataset auto setting.** `PUT /$/reason/{ds}/auto` stores
  `{enabled, debounceSeconds?, maxDelaySeconds?}` in `reasoning.json`, and `DELETE`
  removes it. It takes precedence over `--auto-reason` and also works without it, so
  `serve` always runs the loop unless the server is read-only. Re-runs and
  `sparkles infer` keep the setting.
- **Superseding automatic runs.** A run holds the writer lock for its whole duration,
  so a newer commit cannot arrive while it runs. A write that waits for the lock
  supersedes it instead. The store counts the write transactions waiting for the lock,
  and the task cancels the run when one waits. Only runs started after the debounce
  yield, and a run forced by the maximum delay always finishes. Reasoning tasks also
  accept `DELETE /$/tasks/{id}`.

**Phase 2 decisions.** §6 counted commits to the inferred graph as input changes. The
reasoner never reads that graph, and every run rewrites it, so changes to it leave the
inferences fresh. The status does not expose an `inputCommit` field. The UI gained a
button that turns the dataset's own automatic re-runs on or off.

**Phase 3.** Phase 3 landed on 2026-10-02 with these parts:

- **Incremental materialization.** `sparkles_reasoner::materialize_incremental` takes
  the commit of the recorded materialization and updates it instead of computing it
  again. It reads the default graph's changes since that commit from the commit diff. It
  removes the derived triples that lost their last proof, derives the consequences of
  the added triples semi-naively, and writes the difference to the inferred graph. The
  inferred graph it writes is the one a full run writes. Re-runs, automatic runs and
  `sparkles infer` all use it, and `{"full": true}` or `--full` asks for a full run.
- **The closure between runs.** Each dataset of a server keeps the closure of its last
  run in memory, up to `serve --reason-cache-triples` triples. Without it, after a
  restart and in `sparkles infer`, a run builds the closure again from the default graph
  and the inferred graph as of the recorded commit, which it recovers from their state
  now and the commit diff. The closure also holds derived triples that are not valid RDF,
  such as a literal subject or a blank node predicate. They never reach the inferred
  graph, but they take part in derivations: with `ex:p rdfs:subPropertyOf _:q` and
  `_:q rdfs:domain ex:C`, `ex:x ex:p ex:y` entails `ex:x a ex:C` only through
  `ex:x _:q ex:y`. A persistent dataset keeps them as term keys in
  `reasoning-generalized.bin`, with a log of later changes in
  `reasoning-generalized.log` and their commit, rules digest and checksums in
  `reasoning-generalized.json`.
- **Fallbacks.** A run materializes in full, and the status says why, for rules with
  `noValue`, `now`, `makeTemp`, `makeSkolem`, head actions or blank nodes in heads, and
  for a `listForAll` that no `listMember` and atom of the same rule cover. It does the
  same for GeoSPARQL default geometries, for an RDF list that changed or is derived under
  rules that read lists, for changed rules, for a commit the diff no longer reaches, and
  for the removal of more than one in twenty triples of a default graph of 10,000 or
  more.
- **Reporting.** The status gains `run`, with the method, the fallback reason, the
  inferred graph's additions and removals, and for incremental runs the explicit
  changes, the triples searched, removed and derived, and where the closure came from.
  The reason task's `detail` holds the same, and its message and `sparkles infer` say it
  in one line.
- **Diagnostics over chosen graphs.** `graph=default|IRI`, repeatable, and
  `sparkles infer --check --graph` run the checks over the merge of those graphs, so an
  ontology and its data in separate named graphs are checked together. The inferences
  are included by default only when the default graph is among them, because they
  follow from it alone. The report's scope lists the graphs.

**Phase 3 decisions.** The non-goals of §1 left out incremental maintenance with DRed.
Phase 3 built it with the backward/forward algorithm of Motik, Nenov, Piro and Horrocks
(AAAI 2015) instead of DRed (Gupta, Mumick and Subrahmanian, 1993). DRed deletes every
fact with a derivation through a removed fact before it derives the survivors again.
Under RDFS that reaches most of the closure from a single `rdf:type` triple: the type
makes its class an `rdfs:Class`, the class axioms make it a subclass of `rdfs:Resource`,
and through that every instance's types. Backward/forward searches for another proof
before it deletes a fact, and keeps the fact when it finds one. The search explores the
rule instances that derive a fact, depth first, and counts the unproved facts of each
instance. A fact is proved when it is explicit or one of its instances has none left.
When the search ends without a proof, it has explored every instance of every fact it
reached, so none of them has a proof, and they are all remembered as unprovable for the
rest of the run. The measurements below show the difference.

- The commit diff takes the writer lock, which the run holds while it updates the
  inferred graph. The run reads the changes before it takes the lock. When a commit lands
  in between, the run compares the kept closure's snapshot with the locked one instead,
  or reads the changes again.
- In-memory datasets keep no log. A kept closure holds the snapshot of its commit, and
  the changes come from comparing its deltas with the head's.
- Ids are local to a generation, so a compaction or a bulk load drops the kept closure,
  and the next run builds it from the dataset when the diff still reaches the recorded
  commit.
- What list builtins see depends on the order of derivation when a list cell has more
  than one `rdf:first`. Incremental runs therefore need every list triple to be explicit
  and unchanged when the rules read lists. OWL 2 RL's `cls-int1` reads the types of an
  individual through `listForAll`, and its `listMember` and `(?y rdf:type ?ci)` atom make
  every type it reads a body atom of some instance, which incremental runs need.
- The saved state is written without syncing. A file lost or torn in a crash only makes
  the next run a full one, because the commit and the checksums are checked on reading.
- A kept closure takes about 135 bytes per triple, about 530 MB for the 3.95 million
  facts of the benchmark's closure, so the default limit is 10 million triples.

**Exactness.** The unit tests compare the whole closure, generalized triples and explicit
flags included, with a full derivation after each of 25 random steps of inserts and
deletes, for 24 seeds each of RDFS, RDFS simple, OWL 2 RL with RDF lists, and Jena rules
with builtins. The store tests compare the inferred graph with a full run's after random
changes, with the closure kept in memory, read from the dataset, and kept for a
persistent dataset, and across compaction, bulk loads, a restart and edits of the
inferred graph. The server tests cover re-runs, automatic runs on an in-memory dataset,
a restart and changed rules, and a CLI test runs `sparkles infer` as separate processes.
A search that always finds a proof, and one that marks facts unprovable when the root
was proved, both fail these tests.

**Measurements.** `cargo run --release -p sparkles-reasoner --example incremental -- DIR`
measures the `bench:reasoner` data, 1,000,418 triples in a persistent dataset, whose
RDFS closure has 3,953,414 facts. Each change is timed with the closure kept in memory
(memory), read back from the dataset (dataset), and as a full run (full). The numbers
are medians of three runs in milliseconds. Other builds shared the machine (load 35 to
50), so full runs took 7 to 15 s instead of the 3.9 s of a quiet machine. The ratios are
what matters.

| Change | RDFS memory | RDFS dataset | RDFS full | OWL 2 RL memory | OWL 2 RL dataset | OWL 2 RL full |
|---|---|---|---|---|---|---|
| insert 1 | 17 | 3,804 | 13,022 | 19 | 2,679 | 8,340 |
| delete 1 | 11 | 5,501 | 9,087 | 15 | 2,936 | 6,873 |
| insert 100 | 4 | 2,247 | 8,062 | 37 | 2,368 | 7,099 |
| delete 100 | 53 | 4,656 | 7,621 | 25 | 2,194 | 6,415 |
| insert 10,000 | 350 | 3,292 | 6,849 | 251 | 2,411 | 15,069 |
| delete 10,000 | 2,154 | 10,666 | 8,839 | 4,849 | 4,566 | 11,819 |

Reading the closure back from the dataset costs about 2 to 3 s, which dominates the
dataset column. Deleting 10,000 triples from the dataset's closure took longer than a
full RDFS run, and on 100,000 triples deleting 10,000 took longer than a full run even
from memory, which set the limit for large deletions.

For the same deletions, the example also counts what DRed would delete first. Under RDFS
one triple reaches 1,829,224 of the 3,953,414 facts, where backward/forward searched 6
and removed 2. 100 triples reach 2,446,823 facts against 823 searched and 339 removed,
and 10,000 reach 2,461,880 against 60,342 searched and 32,891 removed. OWL 2 RL is
similar, with 1,829,454 facts for one triple. DRed would then derive almost all of them
again, so it costs more than a full run for any deletion.


**Not built.** Rules that are not monotonic, list changes under OWL 2 RL and large
deletions still run in full. The UI shows the run's method only in the task message.
`dt-not-type` is still never checked.

**Phase 4.** Phase 4 landed on 2026-10-02 as §11 describes, with these parts:

- **Input graphs.** `ReasonOptions::inputs` names the data and ontology graphs, the
  imports mode and the location mapping, and defaults to the default graph with its
  imports followed in the dataset. `POST /$/reason/{ds}` takes the same fields, a form
  takes `dataGraph`, `ontologyGraph` and `imports`, and `sparkles infer` takes
  `--data-graph`, `--ontology-graph`, `--imports`, `--location-mapping` and
  `--refresh-imports`. The status records the configuration when it is not the default,
  and `inputGraphs`, `watchedGraphs`, `imports` and `fetchedImports` when the run read
  more than the default graph or found imports. Re-runs, automatic runs and
  `sparkles infer` without input options read the recorded graphs.
- **Imports.** `sparkles_reasoner::fetch_imports` loads each missing import with a
  SPARQL `LOAD` in its own commit, with the caller's `QueryOptions`. All the fetches of
  one run share one outbound budget through the new `QueryOptions::outbound_budget`. The
  server passes its outbound policy and `--load-dir`, and the CLI its local policy.
  `refreshImports` drops and loads again, in one commit each, the copies that the status
  lists as fetched.
- **Staleness.** The default graph keeps the commit flag of Phase 2. Named graphs
  use per-commit changes. Repeated reads reuse complete change log evidence for the
  open generation, dataset, recorded commit and watched names. Reopening a dataset,
  replacing its history or dropping log entries invalidates that evidence. The
  server checks gaps again because a retained state can disappear at the same head.
- **Incremental runs.** The commit diff of each input graph, or the deltas of a kept
  closure, give the changes of each graph, and a triple joins or leaves the union only
  when no other input graph holds it. The kept closure and `reasoning-generalized.json`
  record the input graphs, and a different set is the fallback "the input graphs changed
  since the previous run". The graphs are resolved again under the writer lock, and a
  set that changed between reading the changes and taking the lock runs in full.
- **RDFS on read.** `sparkles::sparql::rdfs` builds the schema (Jena's `SetupRDFS`) and
  rewrites the algebra per Jena's `MatchRDFS` shapes. `QueryOptions::rdfs` carries it,
  either fixed or read from a graph of the snapshot, and the query, EXPLAIN and update
  `WHERE` entry points apply it. The server keeps the setting per dataset
  (`/$/rdfs/{ds}`, `rdfs.json`, `serve --rdfs NAME=FILE`), and `sparkles query --rdfs
  FILE` or `--rdfs-graph GRAPH` sets it for one local query. The MCP tools apply the
  dataset's setting too.

**Phase 4 decisions.**

- Jena's answers come from a small Java program that wraps the data with
  `RDFSFactory.datasetRDFS`, the call behind `ja:DatasetRDFS`. `sparql --desc` refuses
  an assembler file with both the RDFS dataset and its base dataset, because it finds
  two dataset roots. `scripts/rdfs-jena-expected.sh` runs the program and writes
  `crates/sparkles-core/tests/rdfs/expected.json`.
- Reading Jena's `MatchRDFS` showed three behaviours that Sparkles follows. A pattern
  with a constant subject applies superproperties only when the schema has a class
  hierarchy, because `ApplyRDFS` guards them with the class test. Type patterns with a
  constant give range types to literals, while `?s rdf:type ?o` does not. Subproperties
  of `rdf:type` count only in `?s rdf:type ?o` and in patterns with a variable
  predicate. The fixtures have a schema without a class hierarchy and one of
  subproperties only to pin these down.
- Jena's `LocationMapper` picks, among matching prefixes, the one with the longest
  replacement. Sparkles picks the longest matching prefix, which is what a mapping of a
  namespace and one of its sub-namespaces means.
- A class with more than 16 subclasses is matched by one type scan joined with a table
  of the subclasses, instead of a union of scans, and the planner now looks each
  repeated term of a VALUES table up once. On the 1,000,418-triple benchmark data, that
  took `?x a C` for the root class from 469 ms to 86 ms, and a constant subject from
  32 ms to 5.7 ms.
- Changes to the content of ontology graphs are maintained incrementally, as schema
  triples in the default graph already were. Only a change of the set of input graphs
  forces a full run.

**Phase 4 measurements.** The RDFS-on-read figures are in the
[API reference](../API.md#rdfs-on-read), measured with
`cargo run --release -p sparkles-reasoner --example rdfs_on_read -- 1000000` while other
builds shared the machine (load about 36). RDFS on read answered selective patterns in
under 6 ms and patterns with 30,000 to 2 million answers 8 to 35 times slower than
materialized inferences, which took 11.7 s and 2.5 million triples to build.

**Phase 4 tests.** The reasoner's tests compare incremental runs with full runs over the
same input graphs after random inserts and deletes spread over the default graph, a data
graph, an ontology graph and a graph that is not an input, with copies of triples in
several graphs. They run for RDFS and OWL 2 RL, with the closure kept in memory, read
from the dataset, and kept for a persistent dataset. Other tests cover ontology graphs,
imports in the dataset and through a mapping, a new import set, Jena location-mapping
files, fetches from files and over HTTP under the outbound policy, refreshes and
refused loads. The RDFS-on-read tests compare 55 queries over three schemas with Jena
6.2's answers, and cover updates, a schema graph that changes, and large class
hierarchies. The server tests cover the input fields, the recorded status, staleness
from named graphs before and after a restart, re-runs, fetched imports under
`--load-dir` with a refresh, and `/$/rdfs/{ds}` with persistence.

**Phase 4 not built.** The UI has no input graph or RDFS-on-read settings. The Python
bindings lacked them at first and have them now, as `inputs` on `reasoning.run` and the
`reasoning.rdfs` setting. Inside `*`, `+` and `?`, an `rdf:type` link and a negated property set match
stored triples only, and Graph Store reads and DESCRIBE's descriptions show stored
triples. Diagnostics still include the inferences by default only when the default graph
is checked. Jena's ontology document manager also reads an `ont-policy.rdf`, can skip
imports by IRI and caches models in memory, and Sparkles has none of these.

### Scope changes

**External OWL DL reasoner bridge.** The rejected alternative in §8 set DL consistency checking with a tableau reasoner out of scope. A bridge to external DL reasoners is now planned under [ROADMAP](../ROADMAP.md) item 457 and [F24](F24-owl-classification/README.md). The diagnostics of this spec still never claim consistency.

### Roadmap follow-ups (2026-10-12)

The [ROADMAP](../ROADMAP.md) of 2026-10-12 takes up what this spec left out, in new specs
and in the items below. The design above and the earlier Outcome stay as they were.

- **Materialization at scale, item 9 →
  [F16](F16-materialization-at-scale.md).** Rule evaluation over the store's index
  permutations instead of the copy that `load_graphs` makes (memory then follows the
  derived facts), a parallel merge and deduplication on top of the per-iteration rayon
  evaluation that `engine::run` already does, a derived-fact layer kept apart from the
  base indexes so that compaction, the WAL, the change log and backups do not carry the
  inferred graph, and `owl:sameAs` through canonical representatives with expansion at
  query time in place of the `eq-sym`, `eq-trans` and `eq-rep-*` rules. F16 §7.3 revisits
  the Phase 3 fallbacks listed under "Not built" above: GeoSPARQL default geometries
  become incremental in its Phase 1; rules with `noValue` (by strata) and changed RDF lists
  (by tracking list members) in its Phase 4; the large-deletion rule becomes a cost
  estimate capped by today's constant; `now`, `makeTemp`, `makeSkolem`, head actions and
  blank nodes in heads keep running in full. Equality maintained under deletion follows
  Motik et al. (IJCAI 2015) in F16 Phase 4. Measurements on LUBM and OWL2Bench go through
  [X06](X06-benchmark-coverage.md), and the remap of the layer at a generation switch is
  part of item 14 (the C13 addendum).
- **`dt-not-type`, item 9 → [F16 §8](F16-materialization-at-scale.md#8-the-dt-not-type-check).**
  §4.3 above says `dt-not-type` is never checked, and the Phase 3 Outcome repeats it. F16
  adds the check `literal-not-in-datatype`: ill-typed literals of the OWL 2 RL datatype
  map, and literal objects of properties whose `rdfs:range` is such a datatype, closed
  over `rdfs:subPropertyOf*`, whose value is outside the range's value space. A literal
  the value-space table cannot decide is not reported, so the check stays sound and the
  report still never claims consistency.
- **Query-time reasoning, item 19 → [F17](F17-query-time-reasoning.md).** Derivation on
  demand through the magic-sets transformation of the rule program, a per-pattern choice
  between fresh materialized facts and derived ones (`reasoning=auto`), so a stale
  materialization is no longer the only answer between re-runs, Jena backward and hybrid
  rules (skipped with a warning by `engine::compile` today), OWL 2 QL rewriting, tables
  cached per snapshot, and budgets. RDFS on read (§11.5) stays the Jena-compatible RDFS
  mode, and F17 §4.4 makes the two exclusive per query. F17 §9 takes Jena's rule
  language as the Datalog syntax for rules over triples.
- **Explanations, item 18 → [F18](F18-explanations-and-entailment-diffs.md).** §1 left
  out "explanations beyond the matched evidence". F18 adds derivation trees for any
  inferred triple, bounded "why not?", entailment diffs between commits and branches in
  F09 merge previews and C15 write previews, minimal justifications for diagnostics
  findings and unsatisfiable classes, and, with [F13](F13-incremental-views-and-provenance.md)'s
  per-fact provenance (item 17), protections and `reviewedOnly` that keep the inferred
  triples a caller's visible facts support.
- **Item 53: inference settings in the UI, the remaining RDFS-on-read surfaces and
  import-policy controls.** The Phase 4 Outcome lists them as not built. Each is a short
  piece of work on this spec's code.
  1. *UI settings.* The reasoning panel's run form gains data-graph and ontology-graph
     pickers filled from the dataset's graph list, the imports mode (`none`, `dataset`,
     `fetch`), an upload for a location-mapping file and a **Refresh imports** action.
     The status line shows `inputGraphs`, `watchedGraphs` and `fetchedImports` when the
     status has them, and the last run's method, fallback reason and counts from `run`,
     which today appear only in the task message. An **RDFS on read** card reads and
     writes `/$/rdfs/{ds}`: off, a schema graph of the dataset, or an uploaded schema, with
     the schema's counts and its warnings about blank-node terms. Locked C19 fields show
     as read-only.
  2. *RDFS-on-read surfaces.* Inside `*`, `+` and `?`, `rdf:type` links and negated
     property sets match stored triples only, because `rdfs.rs` rewrites a path's links
     only by their subproperties (`links`, `path_changes`). The fix gives the path
     evaluator a virtual link: for `rdf:type` it enumerates a node's `MatchRDFS` types
     (stored types, domains, ranges and their superclasses) from the schema and the
     node's triples, and for a negated property set it enumerates the node's triples plus
     the subproperty and type triples one rule step adds, as the `s ?p o` row of the
     §11.5 table does. Graph Store reads and DESCRIBE's descriptions read stored triples
     today. Jena's RDFS dataset wrapper answers its finds through `MatchRDFS`, so a
     Graph Store `GET` and DESCRIBE over it include the closure. Sparkles follows that
     for datasets with RDFS on read: a Graph Store `GET` becomes the rewritten
     `CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }` for the graph, DESCRIBE's pattern for the
     resource is rewritten the same way, and `rdfs=false` on either request reads stored
     triples. The Jena fixtures of §11.5 gain these requests. Diagnostics keep their rule
     of including inferences by default only when the default graph is checked.
  3. *Import-policy controls.* Jena's ontology document manager reads an
     `ont-policy.rdf`, can skip imports by IRI and caches models. The input options gain
     `skipImports: [IRI]`, which drops those imports and their graph names from the
     watched graphs, and `maxImports`, which replaces the fixed `MAX_IMPORTS` of 100 in
     `crates/sparkles-reasoner/src/inputs.rs` up to a server ceiling. `sparkles infer
     --ont-policy FILE` and the request field `ontPolicy` read an `ont-policy.rdf`: its
     `publicURI` and `altURL` pairs become exact location-mapping entries, its prefix
     entries prefix rewrites, and its switch for processing imports the `imports` mode.
     Entries Sparkles cannot use are listed as warnings. Jena's in-memory model cache
     needs no counterpart, because fetched imports are kept as graphs of the dataset and
     a later run does not fetch them again. G08's converter maps a configuration's policy
     file to these fields.
