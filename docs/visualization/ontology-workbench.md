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
| `/ui/workbench/ontology?ds=NAME` | Ontology editor (`kind=ObjectProperty`, `kind=DataProperty`, `kind=AnnotationProperty`, `kind=NamedIndividual`, `iri`, `view=usage`, `tab=dlquery`, `tab=header`, `tab=history`). |
| `/ui/workbench/thesaurus?ds=NAME` | Thesaurus editor (`kind=collections`, `scheme`, `view=labels`, `view=relations`, `view=members`, `view=notes`, `tab=history`, `tab=validation`). |
| `/ui/workbench/shapes?ds=NAME` | Visual SHACL shape editor on the selected branch and shapes graph. |

## Ontology editor

Open **Workbench → Ontology**, select **Classes** in the tree and choose **Diff**.
If the hierarchy is missing, run **Classify tree**. **Asserted** shows the
relationships people entered. **Inferred** puts the classified tree beside them.
**Diff** marks what classification adds.

In the university example, **Professor** has the explicit parent **Employee**
and a restriction that every professor teaches some course. The classifier
also places **Professor** under **Teacher**. Open **Teacher** and compare its definition
with the restrictions on **Professor**. A teacher is a person who teaches
some course. Every employee is a person, and every professor meets the
teaching requirement.

![The Diff view marks Professor under Employee and Teacher. Its frame lists the explicit restriction and both inferred direct parents.](../images/ontology-diff.png)

Read the classification status before interpreting the highlights. An unexamined
class may still have inferred parents. The timing bar separates indexing,
saturation and taxonomy construction.

If a class cannot have any instances, the **Unsatisfiability debugger** lists
it. With enough of the asserted hierarchy loaded, the debugger separates root
causes from subclasses that inherit the conflict. Start with a root and choose
**Why?** to inspect the axioms.

Use **DL Query** to [test a class expression](../reasoning/owl-classification.md#dl-query-and-robot-commands).
Edit class and property frames in Manchester or functional-style syntax.
A preview shows the proposed axioms and RDF changes before they become a commit.

| Workflow | Behavior and bounds |
|---|---|
| Previews and co-editing | Edits run dry-run previews on the active or session branch. Frame edits support axiom-level merge (`merge: true`) with presence badges and live SSE deltas ([API.md](../API.md#ontology)). |
| History and discussions | Pages entity commits (200 per page) with single-commit revert beside WebProtégé-style W3C Web Annotation threads (up to 1,000 items). |
| Watches and governance | Watches entities or subtrees with unread badges and email digests ([API: Watches](../API.md#watches)). Governed vocabularies enforce **Approve**, **Ask for changes**, **Merge**, and **Reject** on change requests ([API: Change requests](../API.md#change-requests)). |
| Bulk edits, patterns, and imports | Single-commit bulk edits handle up to 1,000 entities; patterns compile ROBOT/DOSDP CSV templates (up to 5,000 rows); imports plot the `owl:imports` tree. |

Select **Discussion** on a class to review a proposed definition with another editor.

![Discussion of the selected Professor class alongside its place in the hierarchy.](../images/ontology-discussions.png)

## Ontology browser

Search for a term in **Browse** and open its definition, synonyms, mappings and
position in the hierarchy. Class frames use kept classification. A property
or individual can also show fresh materialized RDFS or OWL RL facts.

Press `E` to edit on the current branch. On writable `main`, a commit goes
straight to `main`. To isolate the edit, choose **Start session** first and
check the branch name before editing. Protected `main` requires a session.

Choose **Preview change**
and compare the removed definition with its replacement. Expanding the RDF
changes shows why a single edit can affect several triples.

![A curator adds ATP synthesis to the definition of mitochondrion. The preview shows six triples removed and six added.](../images/browse-edit-preview.png)

## Thesaurus editor

The **Thesaurus** editor (`/ui/workbench/thesaurus`) manages SKOS concept schemes, concepts, collections, and SKOS-XL labels ([thesaurus editor](../specs/U12-ontology-workbench/SPEC.md#thesaurus-editor)). Trees expand `skos:broader`/`skos:narrower` lazily with polyhierarchy badges and multilingual search. Dragging a concept moves it (`Ctrl`/`Alt` adds a broader parent) while previewing both directions and refusing cycles. Tabs edit **Labels**, **Relations**, **Members**, and **Notes**, while **Validation** runs built-in SKOS Reference SHACL shapes ([API: SKOS shapes](../API.md#skos-shapes)) and can install them as the write guard. Edits share the ontology session-branch model.

![Moving Bats under Flying animals previews the change to both sides of the hierarchy.](../images/thesaurus-move.png)

## Visual SHACL shape editor

**SHACL shapes** (`/ui/workbench/shapes`) edits node and property shapes on a selected branch and shapes graph, covering Core targets, SHACL 1.2 lists, logical constraints, and recursive paths (up to 64 levels). Local drafts keep 30 undo/redo states, **Preview commit** pins up to 50 changed triples to the source commit, and debounced sample validation checks up to 100 targets (5 s server deadline). Graphs cap at 5,000 triples and 2 MiB, preserving unrecognized RDF under **Additional RDF**.

![The Employer shape shows the path from worksFor to organization beside Targets.](../images/shape-editor.png)

## Nested forms, lists and alternatives

SHACL editing forms open from Explore's **Edit** button or `/datasets/{name}/edit?iri=…` (Rust `Dataset::forms()`, Python `Dataset.forms`; [form generation](../specs/U02-shape-driven-forms/SPEC.md#outcome), [API.md](../API.md#editing-forms)). Forms merge shapes via `sh:group`, `sh:order`, and DASH widgets with live client/server validation, **Preview**, and **Save** to `main` or a session branch when protected.

`sh:node` shapes render blank-node children as nested forms committed atomically; SHACL 1.2 lists edit ordered `rdf:List` entries with live length and uniqueness checks; path-free `sh:or`/`sh:xone` shapes offer a **Kind of** selector per value. Requests admit up to 64 nested identities, 512 field views, and 16 levels before falling back to a flat read-only view.

![A nested SKOS label form shows the proposed changes before saving.](../images/forms-nested.png)

## Known gaps

| Area | Current limitation |
|---|---|
| Forms | Forms support up to 500 targets without a separate SHACL heap cap. They exclude ShEx, graph-reading target filters, blank graph names and lists of blank nodes. |
| Nested forms | Complex nested paths and node-level `sh:or` or `sh:xone` subforms are unsupported. |
| Ontology editor | The browser stores the IRI policy locally. Rename skips triple terms. Inferred frames show up to 1,000 rows per part and omit property and individual entailments. **Why?** looks for a triple derivation. It can return no proof for a classified parent. |
| DL Query | Queries outside OWL 2 EL copy the ontology into memory. |
| Thesaurus | The editor shows up to 2,000 narrower concepts, 5,000 roots and 100 search hits. Cross-dataset mappings display local IRIs. |
| SKOS edits | The editor cannot change `skosxl:labelRelation`. Notes and members are read-only across multiple graphs. Installing a SKOS guard replaces any existing guard. |
| Browse | Derived frames are read-only. Browse cannot edit SKOS-XL, collections, property assertions, keys or chains. |
| History and collaboration | Writes check dataset-level access. Entity history omits commits that affect only blank nodes. Co-editing events do not broadcast across the store. |
