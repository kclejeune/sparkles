---
description: Verify an answer against cited rows, compare team membership across commits and inspect an inferred class in the Sparkles browser interface.
---

# Visualization and editing capabilities

Open `/ui/` on a server built with UI assets, then select a dataset and branch in the top bar. See the [UI tour and gallery](ui-tour.md) for full screenshots.

## Web UI tour

The workbench links answers, commit history, and ontology reasoning to the active snapshot.

### Team membership queries

In **Ask**, selecting a citation highlights its backing row (Ana Lima at commit 4) beneath the executed SPARQL query. Notes about Ana’s start date appear under **Memory and documents**.

![Ask query, Ana Lima and Kai Ito at commit 4, and highlighted citation.](../images/ask-answer.png)

### Commit and branch comparisons

In **Query**, **History** compares commits 2 and 4. On `reorg-2027`, Lea Brandt moves to payments; on `main`, she moves from checkout to platform. [Review conflicts](../storage/versioning.md#branches-and-merges) before merging.

![Query history diff for Lea’s checkout and platform rows.](../images/time-slider.png)

See [history](explore-and-query.md#history-and-time-travel) or the [museum tutorial](../examples/museum/README.md#cite-a-retained-attribution).

### Inferred relationships

The [ontology editor](ontology-workbench.md#ontology-editor) compares asserted and inferred trees, showing why `Professor` classifies under `Teacher`. For individual triples, [inspect proofs in Explore](explore-and-query.md#explore).

### Source withdrawals

**Preview withdrawal** on a source or a named graph lists the facts, inferences and registered answers that would be lost, survive or stay unknown. See [Withdrawing a source](../USAGE.md#withdrawing-a-source).

## Web UI

The shell provides global search, term display modes, and admin views.

### App shell

Press `Ctrl+K`, `Cmd+K`, or `/` outside inputs to search: `@` entity, `#` dataset/branch, `?` saved query, `>` command. The top bar switches labels, prefixes, and full IRIs; copying preserves the full IRI.

### Administration, validation, and schema

- **Datasets:** Indexes, uploads, quotas, compaction ([deployment](../operations/README.md#deployment)).
- **Schema / Validate:** Observed counts and [SHACL/ShEx validation](../reasoning/validation.md).
- **Admin:** Readiness, backups, tokens, notifications, [model settings](../USAGE.md#changing-models-and-keys-at-runtime).

## Configuration and usage

[Edit a term](ontology-workbench.md#ontology-browser) · [Write a query](explore-and-query.md#query-page) · [Explore a map](explore-and-query.md#maps) · [Review saved facts](explore-and-query.md#ask-graphrag-and-agent-memory)

## Known gaps

Browser workbench features inherit server-side access control and dataset limits, with detailed constraints documented in the editing and query guides.

### Web UI

Actions depend on branch, grants, and graph size ([web workbench limits](../guides-limitations.md#web-workbench)).
