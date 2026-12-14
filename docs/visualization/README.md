---
description: Verify an answer against cited rows, compare team membership across commits and inspect an inferred class in the Sparkles browser interface.
---

# Visualization and editing capabilities

Open `/ui/` on a Sparkles server with the browser interface enabled.
Choose a dataset and check the branch in the top bar before making changes.
For screenshots of every workflow across the browser interface, open the
[Web UI tour and screenshot gallery](ui-tour.md).

## Web UI tour

### Who is on the payments team?

In this example, **Ask** returns two rows at commit 4. Select the first citation.
The highlighted row names Ana Lima. The query above it shows exactly what counted
as membership. A note about Ana’s start date appears separately under **Memory and documents**.

![Ask shows the team query, Ana Lima and Kai Ito at commit 4, and a citation highlighting Ana’s row.](../images/ask-answer.png)

### Did Lea join payments?

Open **Query** and compare the team memberships at commits 2 and 4 in **History**.
The answer depends on the branch. A proposal on `reorg-2027` would move Lea
Brandt to payments. On `main`, the comparison shows that she moved from
checkout to platform. [Review the conflict](../storage/versioning.md#branches-and-merges)
before merging the proposal.

![Query history marks Lea’s checkout row as removed and her platform row as added. Kai and Noor are unchanged.](../images/time-slider.png)

[Compare retained commits](explore-and-query.md#history-and-time-travel) or
[trace a citation after a correction](../examples/museum/README.md#cite-a-retained-attribution)
in the offline museum tutorial.

### Where did a relationship come from?

A class can have a parent that nobody entered directly. In the
[ontology editor](ontology-workbench.md#ontology-editor), compare the asserted
and inferred trees to see why a professor also counts as a teacher.
For an individual fact, [follow the proof in Explore](explore-and-query.md#explore).

## Web UI

### App shell

Press `Ctrl+K` or `Cmd+K` to search. Outside text fields, `/` also opens the palette.
Start with `@` for an entity, `#` for a dataset or branch, `?` for a saved query
or `>` for a command. On a phone, open the menu to switch workspaces.

The top bar switches between labels, prefixed names and full IRIs. Copying a
term preserves its IRI even when the screen shows a translated label.

### Administration, validation, and schema

- **Datasets** manages indexes, uploads, quotas and compaction. Check [deployment settings](../operations/README.md#deployment) before changing limits.
- **Schema** shows observed counts beside constraints. **Validate** checks [shapes and data](../reasoning/validation.md).
- **Admin** covers server readiness, backups, access tokens, notifications and [model settings](../USAGE.md#changing-models-and-keys-at-runtime).

## Configuration and usage

[Edit a term](ontology-workbench.md#ontology-browser) · [Write a query](explore-and-query.md#query-page) · [Explore a map](explore-and-query.md#maps) · [Review saved facts](explore-and-query.md#ask-graphrag-and-agent-memory)

## Known gaps

### Web UI

Some operations depend on the active branch, access rights or graph size.
Check the limits for [editing](ontology-workbench.md#known-gaps) and
[exploration and queries](explore-and-query.md#known-gaps).
