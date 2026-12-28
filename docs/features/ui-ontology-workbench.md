---
description: Browser workspaces for term browsing, OWL 2 ontology editing, DL Query, SKOS thesauri, visual SHACL shapes, stored mappings, and shape-driven nested forms.
---

# Ontology and schema workbench

Sparkles separates read-focused term pages in **Browse** from tree-and-frame authoring tools in **Workbench** and shape-driven editing forms. All views cross-link on the selected IRI, respect branch and revision selectors, and hide write controls from read-only callers.

| Route | Workspace |
|---|---|
| `/ui/browse?ds=NAME` | Read-focused term pages and inline branch editing |
| `/ui/workbench/ontology?ds=NAME` | OWL 2 class, property, and individual editor |
| `/ui/workbench/thesaurus?ds=NAME` | SKOS concept schemes, collections, and validation |
| `/ui/workbench/shapes?ds=NAME` | Visual SHACL shape editor and diagram |
| `/ui/workbench/mappings?ds=NAME` | Stored R2RML, RML, YARRRML, and CSVW mappings |
| `/ui/datasets/NAME/edit` | Shape-driven nested data entry forms |

## Ontology browser and inline editing

**Browse** presents human-readable term pages with definitions, synonyms, cross-dataset matches, and hierarchy rails backed by kept OWL classifications. **Why?** displays a checked support for an inferred placement at the active revision, while materialized RDFS and OWL RL facts appear in a separate section with freshness indicators.

Press `E` on a term page to open inline edit mode on desktop or mobile. When `main` is protected, Browse creates or switches to a **Session** branch automatically and displays a subject-grouped triple diff before committing. Dedicated fields cover definitions, keys, property chains, individual assertions, SKOS-XL labels, and collection members.

![Browse inline edit preview showing removed and added triples for mitochondrion](../images/browse-edit-preview.png)

## OWL 2 ontology editor and review

The **Ontology** workbench pairs virtualized class, property, and individual trees with Manchester-syntax frames, OWL 2 EL classification, and collaborative governance. Virtualized trees stay navigable across large biomedical ontologies and paginate with **Show more** past 1,000 sibling children.

Choose **Classes** then **Diff** after classifying to compare asserted parents, inferred parents, and newly added inferred edges side by side alongside indexing, saturation, and taxonomy timings.

![Ontology Diff view marking inferred superclasses beside the Professor frame](../images/ontology-diff.png)

### Classification, debugging, and scale edits

- **DL Query and unsatisfiability:** evaluate Manchester class expressions directly beside the active frame, and separate root unsatisfiability conflicts from inheriting subclasses with **Why?** justifications.
- **Bulk edits and imports:** run find-and-replace queries across up to 1,000 entities, apply ROBOT and DOSDP CSV templates up to 5,000 rows, and inspect `owl:imports` closure graphs for cycles or missing modules.
- **Review and refactoring:** preview Manchester axiom additions, run rename, merge, deprecation, or graph-move refactors, compute cross-branch semantic diffs, and inspect schema diagrams overlaid with declared SHACL or ShEx constraints.

### Collaboration and change requests

Frame saves support axiom-level merge, live presence badges, SSE updates, and entity history with single-commit revert. Curators attach W3C Web Annotation discussion threads to terms, subscribe to asserted or inferred subtree watches, and approve or merge governed change requests at `/ui/workbench/change-requests`.

## SKOS thesaurus and visual SHACL shapes

### SKOS thesaurus editor

The **Thesaurus** workspace edits polyhierarchical concept schemes, collections, and SKOS-XL labels on session branches. Drag and drop concepts to reparent them atomically (`Ctrl` or `Alt` adds a second broader concept) with automatic cycle rejection and a two-sided preview. Tabs cover **Labels**, **Relations**, **Members**, **Notes**, and **Validation** against SKOS Reference SHACL shapes, with one-click installation as a write guard.

![Thesaurus drag-and-drop preview showing an atomic move of Bats under Flying animals](../images/thesaurus-move.png)

### Visual SHACL shape editor

The **SHACL shapes** workspace edits node and property shapes on the chosen branch and shapes graph, covering SHACL Core, SHACL 1.2 lists, logical operators, and recursive property paths. It retains 30 undo states, preserves unrecognized triples in **Additional RDF**, validates up to 100 sample targets before saving, and draws an interactive **Diagram** linking shapes, property paths, target classes, and live violation badges.

![Visual SHACL Employer shape showing property path and target classes](../images/shape-editor.png)

## Stored mappings and nested forms

### Stored mappings

The **Mappings** workspace edits R2RML, RML, YARRRML, CSVW, and `CONSTRUCT` mappings shared across a dataset's branches, using version checks so concurrent saves never overwrite unseen edits. **Preview the run** executes a dry run against uploaded input files and lists the first 50 quad changes before **Run and commit** publishes the pinned preview as a cancellable task.

### Shape-driven nested forms

Open a resource form from Explore **Edit** or `/ui/datasets/{name}/edit` to enter or update RDF data through SHACL-generated controls with grouped sections, field ordering, and DASH widgets. Forms render atomic blank-node subforms for nested shapes (`sh:node`), ordered editors for SHACL 1.2 `rdf:List` properties, and **Kind of** selectors for `sh:or` and `sh:xone` alternatives. Every preview and save checks commit ETags and returns HTTP 412 if the branch head moved.

![Nested SKOS label form previewing validated triple changes before saving](../images/forms-nested.png)

## Reference and next steps

- **Reasoning and validation guides:** [OWL 2 classification](owl-classification.md) and [SHACL, ShEx, and write guards](validation-and-guards.md) cover CLI and server workflows behind these screens.
- **API and limits:** [HTTP and protocol API](../reference/http-api.md) documents ontology, SKOS, form, and mapping endpoints; [Limits and tradeoffs](../reference/limits.md) lists tree, form, and shape-editor caps.
