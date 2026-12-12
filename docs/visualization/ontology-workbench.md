---
description: Browser workspaces for OWL 2 ontology authoring, DL Query, OLS-style term browsing, SKOS thesauri, visual SHACL shape editing, and nested shape-driven forms.
---

# Ontology and shape workbench

Sparkles separates read-focused term pages in **Browse** from tree-and-frame editors in **Workbench** (Ontology, Thesaurus, and SHACL shapes) and shape-driven editing forms. Return to the [Visualization overview](README.md) for the app shell, command palette, and administration panels.

## Browse and the Workbench

Links cross-navigate between **Browse** and **Workbench** with the active IRI revealed, while read-only callers see trees, DL Query, headers, history, and validation with editing hidden. Editor trees virtualize rows with keyboard navigation as one ARIA tab stop, sticky ancestor headers, and **Show more** pagination past 1,000 children to keep DOM size constant on million-class ontologies. Previews and history share one subject-grouped change-set view with an **N-Quads** tab.

| Address | View |
|---|---|
| `/ui/browse?ds=NAME&iri=IRI` | Reference term page (`edit=1` opens inline edit mode; `view=graph` opens the local graph). |
| `/ui/workbench/ontology?ds=NAME` | Ontology editor (`kind=ObjectProperty|DataProperty|AnnotationProperty|NamedIndividual`, `iri`, `view=usage`, `tab=dlquery|header|history`). |
| `/ui/workbench/thesaurus?ds=NAME` | Thesaurus editor (`kind=collections`, `scheme`, `view=labels|relations|members|notes`, `tab=history|validation`). |
| `/ui/workbench/shapes?ds=NAME` | Visual SHACL shape editor on the selected branch and shapes graph. |

## Ontology editor

The **Ontology** editor (`/ui/workbench/ontology`) authors OWL 2 classes, properties, and individuals in Manchester or functional-style syntax ([U12](../specs/U12-ontology-workbench/SPEC.md#outcome), [OWL 2 classification guide](../reasoning/owl-classification.md)). It loads headers and top levels lazily, groups named individuals by type (100/page; [individuals](../images/ontology-individuals.png)), computes on-demand [Ontology metrics](../images/ontology-metrics.png) and DL expressivity up to SROIQ(D), displays kept **Inferred** trees beside asserted trees, and evaluates **DL Query** expressions.

| Workflow | Behavior and bounds |
|---|---|
| Previews and co-editing | Edits run dry-run previews on the active or session branch. Frame edits support axiom-level merge (`merge: true`) with presence badges and live SSE deltas ([API.md](../API.md#ontology)). |
| History and discussions | Pages entity commits (200/position; [history](../images/entity-history.png)) with single-commit revert beside WebProtégé-style W3C Web Annotation threads (up to 1,000 items; [discussions](../images/ontology-discussions.png)). |
| Watches and governance | Watches entities or subtrees with unread badges and email digests ([API: Watches](../API.md#watches)). Governed vocabularies enforce **Approve**, **Ask for changes**, **Merge**, and **Reject** on change requests ([API: Change requests](../API.md#change-requests)). |
| Bulk edits, patterns, and imports | Single-commit bulk edits handle up to 1,000 entities ([bulk](../images/ontology-bulk.png)); patterns compile ROBOT/DOSDP CSV templates (up to 5,000 rows); imports plot the `owl:imports` tree ([imports](../images/ontology-imports.png)). |

| ![Ontology editor class tree and Manchester frame](../images/ontology-editor.png) | ![Asserted and EL-inferred class trees side by side](../images/ontology-inferred.png) |
|---|---|
| Class and property trees beside a Manchester-syntax frame. | Asserted and classifier-inferred hierarchies side by side. |
| ![DL Query answering a Manchester expression via OWL 2 EL](../images/ontology-dl-query.png) | ![Ontology edit preview listing axioms and triples](../images/ontology-preview.png) |
| DL Query evaluates expressions and labels the answering tier. | Edits preview exact axiom and triple diffs before commit. |

![Watches page listing commits under a watched subtree](../images/watches.png)

*Entity and subtree watches list commits that modified watched terms.*

## Ontology browser

**Browse** (`/ui/browse`) serves OLS- and Ontobee-style reference pages at constant cost on large ontologies such as GO and ChEBI ([U12](../specs/U12-ontology-workbench/SPEC.md#ontology-browser)). Landing pages show metadata, search, top classes, and counts; term pages combine lead definitions, disclosed secondary texts, logical definitions, synonyms, Manchester axioms, mappings, cross-dataset hits, downloads, and a **Tree**/**Graph** hierarchy rail ([phone view](../images/browse-phone.png)).

Class frames read direct parents and equivalences from kept classification; property and individual pages read fresh materialized RDFS or OWL RL frames ([materialized properties](../images/ontology-materialized-properties.png), [individual](../images/browse-materialized-individual.png)). Writers press `E` for inline editing on a session branch with shared undo/redo and dry-run previews ([phone edit](../images/browse-edit-phone.png)).

| ![Browse landing page with search and top classes](../images/browse-landing.png) | ![Browse term page for mitochondrion with hierarchy rail](../images/browse-term.png) |
|---|---|
| Browse landing page with search, top classes, and counts. | Reference term page with definitions, axioms, and hierarchy. |
| ![Browse term page in branch-aware inline edit mode](../images/browse-edit.png) | ![Browse edit preview showing dry-run triple diffs](../images/browse-edit-preview.png) |
| Inline edit mode supports session branches, undo, and redo. | Edits preview exact dry-run triple diffs before committing. |

## Thesaurus editor

The **Thesaurus** editor (`/ui/workbench/thesaurus`) manages SKOS concept schemes, concepts, collections, and SKOS-XL labels ([U12](../specs/U12-ontology-workbench/SPEC.md#thesaurus-editor)). Trees expand `skos:broader`/`skos:narrower` lazily with polyhierarchy badges and multilingual search. Dragging a concept moves it (`Ctrl`/`Alt` adds a broader parent) while previewing both directions and refusing cycles. Tabs edit **Labels**, **Relations**, **Members**, and **Notes**, while **Validation** runs built-in SKOS Reference SHACL shapes ([API: SKOS shapes](../API.md#skos-shapes)) and can install them as the write guard. Edits share the ontology session-branch model.

| ![Thesaurus polyhierarchical tree and multilingual labels](../images/thesaurus-editor.png) | ![Thesaurus drag preview moving a concept atomically](../images/thesaurus-move.png) |
|---|---|
| Polyhierarchical SKOS tree with SKOS-XL label controls. | Dragging previews both hierarchy directions as one commit. |

![Thesaurus validation flagging an S13 clash with write-guard install](../images/thesaurus-checks.png)

*Built-in SHACL shapes verify SKOS Reference integrity and can guard writes.*

## Visual SHACL shape editor

**SHACL shapes** (`/ui/workbench/shapes`) edits node and property shapes on a selected branch and shapes graph, covering Core targets, SHACL 1.2 lists, logical constraints, and recursive paths (up to 64 levels). Local drafts keep 30 undo/redo states, **Preview commit** pins up to 50 changed triples to the source commit, and debounced sample validation checks up to 100 targets (5 s server deadline). Graphs cap at 5,000 triples and 2 MiB, preserving unrecognized RDF under **Additional RDF**.

| ![SHACL shape tree beside the Employer property shape form](../images/shape-editor.png) | ![SHACL shape edit preview showing a commit-pinned RDF patch](../images/shape-editor-preview.png) |
|---|---|
| Shape tree paired with forms for targets, paths, and constraints. | Shape edits preview a commit-pinned RDF patch before saving. |

## Nested forms, lists and alternatives

SHACL editing forms open from Explore's **Edit** button or `/datasets/{name}/edit?iri=…` (Rust `Dataset::forms()`, Python `Dataset.forms`; [U02](../specs/U02-shape-driven-forms/SPEC.md#outcome), [API.md](../API.md#editing-forms)). Forms merge shapes via `sh:group`, `sh:order`, and DASH widgets with live client/server validation, **Preview**, and **Save** to `main` or a session branch when protected.

`sh:node` shapes render blank-node children as nested forms committed atomically; SHACL 1.2 lists edit ordered `rdf:List` entries with live length and uniqueness checks; path-free `sh:or`/`sh:xone` shapes offer a **Kind of** selector per value. Requests admit up to 64 nested identities, 512 field views, and 16 levels before falling back to a flat read-only view.

| ![SHACL form flagging an invalid email and server check](../images/forms.png) | ![Editing form saved to a session branch with review banner](../images/forms-branch.png) |
|---|---|
| SHACL forms validate values inline and against the server. | Saves on protected `main` commit to a session branch. |
| ![SKOS form editing nested SKOS-XL label sub-forms](../images/forms-nested.png) | ![SKOS collection form choosing an sh:or ordered member](../images/forms-list.png) |
| `sh:node` blank nodes render atomic nested sub-forms. | SHACL 1.2 lists and `sh:or`/`sh:xone` validate inline. |

## Known gaps

| Area | Current limitation | Roadmap |
|---|---|---|
| Editing forms | Node-level `sh:or`/`sh:xone` sub-forms, complex nested paths, blank-named graph contexts, blank-node lists, ShEx forms, and graph-reading target filters are unsupported (500-target cap without a SHACL heap cap). | [Items 395, 612–615](../ROADMAP-DETAILS.md#contents) |
| Ontology editor and DL Query | Classifier-backed property/individual entailments and explanation links wait on F24; IRI policy stays in browser storage, rename skips triple terms, non-EL DL Query copies into memory, and inferred frames cap at 1,000 rows/part. | [Items 457, 610, 662, 1380, 1381](../ROADMAP-DETAILS.md#contents) |
| Thesaurus editor | Caps at 2,000 narrower concepts, 5,000 roots, and 100 search hits; cross-dataset mappings show local IRIs, `skosxl:labelRelation` is unedited, notes/members are read-only in multi-graph datasets, and SKOS guards replace existing guards. | [Items 638–642](../ROADMAP-DETAILS.md#graph-interaction-ui) |
| Browse, history, and governance | Browse edit defers SKOS-XL, collections, property assertions, keys, and chains and keeps derived frames read-only; writes check dataset-level access, entity history omits blank-node-only commits, and store-wide co-edit broadcasts remain open. | [Items 611, 658, 660, 706, 707, 736, 749, 751, 765, 769, 770, 772, 1630, 1631, 1655–1659](../ROADMAP-DETAILS.md#graph-interaction-ui) |
