---
description: Browser workspaces for OWL 2 ontology authoring, DL Query, OLS-style term browsing, SKOS thesauri, visual SHACL shape editing, and nested shape-driven forms.
---

# Ontology and shape workbench

Sparkles separates read-focused term pages in **Browse** from tree-and-frame editors in **Workbench** (Ontology, Thesaurus, SHACL shapes) and shape-driven forms ([Web UI tour](ui-tour.md)).

## Browse and the Workbench

**Browse** and **Workbench** cross-link on the active IRI while hiding edit controls for read-only callers. Virtualized trees use one ARIA tab stop, sticky ancestor headers, and **Show more** pagination past 1,000 children; previews and history share a subject-grouped diff view with **N-Quads**.

| Address | View |
|---|---|
| `/ui/browse?ds=NAME&iri=IRI` | Term page (`edit=1` inline edit; `view=graph` local graph) |
| `/ui/workbench/ontology?ds=NAME` | Ontology editor (`kind=ObjectProperty\|DataProperty\|AnnotationProperty\|NamedIndividual`, `iri`, `view=usage`, `tab=dlquery\|header\|history\|review`) |
| `/ui/workbench/thesaurus?ds=NAME` | Thesaurus editor (`kind=collections`, `scheme`, `view=labels\|relations\|members\|notes`, `tab=history\|validation`) |
| `/ui/workbench/shapes?ds=NAME` | Visual SHACL shape editor on the selected branch and shapes graph |

## Ontology editor

**Workbench → Ontology** pairs asserted and classified trees with Manchester/functional frame editing, DL Query, unsatisfiability debugging, and governed reviews.

Choose **Classes → Diff** (running **Classify tree** if needed) to compare **Asserted**, **Inferred**, and added **Diff** edges (e.g., **Professor** asserted under **Employee** and inferred under **Teacher**). Verify classification status first; the timing bar separates indexing, saturation, and taxonomy.

![Ontology Diff view marking Professor under Employee and Teacher](../images/ontology-diff.png)

The **Unsatisfiability debugger** separates root conflicts from inheriting subclasses with **Why?** proofs. **DL Query** [tests class expressions](../reasoning/owl-classification.md#dl-query-and-robot-commands); frame edits preview axiom and RDF diffs before commit.

- Previews run on the active or session branch, and frame edits support axiom-level merge (`merge: true`), presence badges, and SSE deltas ([API.md](../API.md#ontology)). History pages 200 entity commits with single-commit revert beside W3C Web Annotation threads up to 1,000 items.
- Entity and subtree watches send unread badges and email digests ([API: Watches](../API.md#watches)), and governed vocabularies enforce **Approve**, **Ask for changes**, **Merge**, and **Reject** ([API: Change requests](../API.md#change-requests)). The editor also supports 1,000-entity bulk edits, 5,000-row ROBOT/DOSDP CSV patterns, and `owl:imports` trees.

![Discussion thread on Professor beside the class hierarchy](../images/ontology-discussions.png)

## Ontology review

Open **Workbench → Ontology → Review** and select a tool. **Manchester
document** converts a document with its own prefixes and previews adding
its axioms without changing the graph header. **Refactor** previews rename,
merge, deprecation, deletion or a move to a named graph. The preview and
commit use the same graph, operation and revision tag.

**Semantic diff** compares two retained commits. Each side has its own
branch selector and starts on the current branch. The comparison requires
read access to the ontology graphs on both branches. A change
outside the classifier's coverage can have an unknown effect. **Classification**
offers the native classifier and an [operator-installed DL adapter](../API.md#ontology-review-and-refactoring).
**Justification** requests a checked support for a functional or JSON axiom.
Frames and Review display the full support the server returns and explain
when a byte limit or timeout prevents verification.
**Schema diagram** shows a selected entity, declared relationships and observed
instance counts at the same revision. Selecting another node changes the focus.

Editing follows the selected branch's grants. A vocabulary with an IRI policy
requires **Reserve IRI** before preview. A reservation on main remains in force
after cancellation. In the entity's **History**, expand **Compare axiom history**
to check adjacent retained commits for changes inside blank-node structures.

## Ontology browser

**Browse** shows definitions, synonyms, mappings, and hierarchy using kept classifications for classes, properties and direct individual types.
Individuals require an assertion-inclusive result. The Why drawer checks one bounded
support against the selected classification at the displayed revision. Fresh materialized
RDFS and OWL RL facts appear separately. Press `E` to edit on the current branch (start a **Session** branch to isolate edits; required on protected `main`), and use **Preview change** to inspect triple diffs before committing.

![Browse edit preview showing six removed and six added triples](../images/browse-edit-preview.png)

Browse searches the revision selected by `at`. In Workbench the same selector
limits search to that revision and opens matches in Browse. The editor
stays read-only and shows the branch head. **Include materialized
inferences** reports stale or unknown freshness. Edit mode has separate fields
for keys, property chains, individual assertions, SKOS-XL labels and collection
members. Entering OWL edit mode starts a background read to warm the mapping.

## Thesaurus editor

**Thesaurus** (`/ui/workbench/thesaurus`) edits SKOS concept schemes, concepts, collections, and SKOS-XL labels ([spec](../specs/U12-ontology-workbench/SPEC.md#thesaurus-editor)) on session branches. Trees expand `skos:broader`/`skos:narrower` lazily with polyhierarchy badges and multilingual search; drag-and-drop moves concepts (`Ctrl`/`Alt` adds broader) with cycle rejection. Tabs edit **Labels**, **Relations**, **Members**, and **Notes**; **Validation** runs or installs SKOS Reference SHACL shapes ([API: SKOS shapes](../API.md#skos-shapes)).

![Thesaurus drag-and-drop move preview for Bats under Flying animals](../images/thesaurus-move.png)

**Show more roots** and **Show more** page the concept tree. Label and
relation pickers use ranked entity search. **Relations** also lists incoming
mappings and looks for preferred labels in other readable datasets.

## Visual SHACL shape editor

**SHACL shapes** (`/ui/workbench/shapes`) edits node and property shapes on a branch and shapes graph (Core targets, SHACL 1.2 lists, logical constraints, recursive paths up to 64 levels). Keeps 30 undo/redo states, pins up to 50 changed triples in **Preview commit**, and runs debounced validation on up to 100 targets (5 s deadline). Caps at 5,000 triples and 2 MiB, preserving unrecognized RDF in **Additional RDF**.

![Visual SHACL Employer shape showing worksFor path and Targets](../images/shape-editor.png)

## Nested forms, lists and alternatives

Thesaurus notes and members edit only the selected graph, including nested values
and list cells. A commit since the page loaded or a replacement branch requires
a refresh before saving.

SHACL forms open from Explore **Edit** or `/datasets/{name}/edit?iri=…` (Rust `Dataset::forms()`, Python `Dataset.forms`; [spec](../specs/U02-shape-driven-forms/SPEC.md#outcome), [API.md](../API.md#editing-forms)), merging `sh:group`, `sh:order`, and DASH widgets with live validation, **Preview**, and **Save**.

`sh:node` renders atomic nested blank-node forms; SHACL 1.2 lists edit `rdf:List` entries with length/uniqueness checks; path-free `sh:or`/`sh:xone` expose a **Kind of** selector. Caps at 64 nested identities, 512 field views, and 16 levels before flat read-only fallback.

Node-level `sh:or` and `sh:xone` forms check the chosen fields alongside shared
constraints. Switching choices removes editable values unique to the previous
choice in the same save. Values from graphs named by blank nodes are read-only.
A preview or save on the opened branch checks the loaded commit. An automatic
redirect to an editing branch checks the original field values.

Form readers share one [request budget](../server/README.md#read-view-preparation-limits)
across historical selection, permission masks, scans and dictionary decoding.
Nested traversal also spends this allowance. Shape parsing and prefix metadata
remain separate.

![Nested SKOS label form previewing changes before save](../images/forms-nested.png)
