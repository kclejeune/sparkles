---
description: Browser workspaces for OWL 2 ontology authoring, DL Query, term browsing, SKOS thesauri, visual SHACL shape editing, stored mappings and nested forms.
---

# Ontology and shape workbench

Sparkles separates read-focused term pages in **Browse** from tree-and-frame editors in
**Workbench** (Ontology, Thesaurus, SHACL shapes, Mappings) and shape-driven forms ([UI tour](ui-tour.md)).

## Browse and the Workbench

Both views cross-link on the active IRI and hide edit controls from read-only callers.
Virtualized trees use one ARIA tab stop, sticky ancestor headers and **Show more** past
1,000 children; previews and history share a subject-grouped diff view with **N-Quads**.

| Address | View |
|---|---|
| `/ui/browse?ds=NAME&iri=IRI` | Term page (`edit=1` inline edit; `view=graph` local graph) |
| `/ui/workbench/ontology?ds=NAME` | Ontology editor (`kind`, `iri`, `view=usage`, `tab=dlquery\|header\|history\|review`) |
| `/ui/workbench/thesaurus?ds=NAME` | Thesaurus editor (`kind=collections`, `scheme`, `view`, `tab=history\|validation`) |
| `/ui/workbench/shapes?ds=NAME` | Visual SHACL shape editor on the selected branch and shapes graph |
| `/ui/workbench/mappings?ds=NAME` | Stored mappings (`name` opens one, `branch` is where a run writes) |

## Ontology editor

**Workbench → Ontology** pairs asserted and classified trees with Manchester/functional
frame editing, DL Query, unsatisfiability debugging and governed reviews. Choose
**Classes → Diff** (after **Classify tree**) to compare **Asserted**, **Inferred** and
added **Diff** edges; the timing bar splits indexing, saturation and taxonomy.

![Ontology Diff view marking Professor under Employee and Teacher](../images/ontology-diff.png)

- **Reasoning and queries:** the **Unsatisfiability debugger** separates root conflicts
  from inheriting subclasses with **Why?** proofs. **DL Query** runs Manchester class
  expressions ([OWL guide](../reasoning/owl-classification.md#dl-query-and-robot-commands)).
- **Collaboration:** frame edits support axiom-level merge (`merge: true`), presence
  badges, SSE deltas, entity history in pages of 200 commits with single-commit revert,
  W3C Web Annotation threads (up to 1,000 items), watches on asserted or inferred
  subtrees and **Approve** / **Merge** change requests.
- **Scale tools:** 1,000-entity bulk edits, 5,000-row ROBOT/DOSDP CSV patterns and
  `owl:imports` closure trees.

![Discussion thread on Professor beside the class hierarchy](../images/ontology-discussions.png)

## Ontology review

**Workbench → Ontology → Review** collects governance and debugging tools that operate on
pinned revisions and branch grants.

- **Manchester document:** previews adding axioms using document-local prefixes without
  modifying the graph header.
- **Refactor:** previews rename, merge, deprecation, deletion or named-graph moves against
  one graph, operation and revision tag.
- **Semantic diff:** compares two retained commits across branches requiring read access
  to ontology graphs on both sides; changes outside classifier coverage report unknown.
- **Classification and justification:** runs the native classifier or an
  operator-installed DL adapter and displays checked supports within byte and timeout
  limits ([API](../API.md#ontology-review-and-refactoring)).
- **Schema diagram:** displays declared relationships and observed counts at one revision
  (read-only). Its **Validation overlay** has two sources. **Declared constraints** compares
  the write-time SHACL or ShEx shapes with the observed values of each class, marks a class
  outside a bound with `⚠`, and lists every constraint of the focal class, such as "max 1
  declared, 2 observed". **Validation results** validates the commit against the write-time
  SHACL shapes and counts the results on the instances of each class.
- **IRI policies:** Vocabularies with an IRI policy require **Reserve IRI**
  before preview; reservations on `main` remain after cancellation. **Compare axiom
  history** inspects blank-node changes across adjacent commits.

## Ontology browser

**Browse** shows definitions, synonyms, mappings and hierarchies using kept
classifications for classes, properties and assertion-inclusive individual types. **Why?**
checks one bounded support at the displayed revision, while materialized RDFS and OWL RL
facts appear separately. Press `E` to edit on the active or **Session** branch (required
on protected `main`) and inspect triple diffs with **Preview change**.

![Browse edit preview showing six removed and six added triples](../images/browse-edit-preview.png)

Search respects the `at` revision selector while the editor always targets branch head.
**Include materialized inferences** reports stale or unknown freshness. Edit mode offers
dedicated fields for keys, property chains, individual assertions, SKOS-XL labels and
collection members.

## Thesaurus editor

**Thesaurus** (`/ui/workbench/thesaurus`) manages SKOS concept schemes, concepts,
collections and SKOS-XL labels on session branches. Trees expand lazily with polyhierarchy
badges, multilingual search and **Show more** paging; drag-and-drop moves concepts
(`Ctrl`/`Alt` adds broader) with cycle rejection. Tabs cover **Labels**, **Relations**
(including incoming and cross-dataset mappings), **Members**, **Notes** and
**Validation** (SKOS Reference SHACL shapes; [API](../API.md#skos-shapes)). Notes and
members edit the selected graph only, requiring refresh after concurrent commits.

![Thesaurus drag-and-drop move preview for Bats under Flying animals](../images/thesaurus-move.png)

## Visual SHACL shape editor

**SHACL shapes** (`/ui/workbench/shapes`) edits node and property shapes on a branch and
shapes graph (Core targets, SHACL 1.2 lists, logical constraints and recursive paths up
to 64 levels). It keeps 30 undo/redo states, pins up to 50 changed triples in **Preview
commit**, validates up to 100 targets (5 s deadline) and caps at 5,000 triples and 2 MiB,
preserving unrecognized RDF in **Additional RDF**.

**Diagram** draws the draft as a graph of shapes, property constraints and the classes they
name, with links for targets, nested shapes and `sh:and`, `sh:or`, `sh:xone` and `sh:not`.
Selecting a shape opens its definition, and a badge counts the sample results that a shape
with an IRI raised. A drawing shows up to 120 nodes around the selection, and the list below it
has all of them. **Schema diagram** in the dataset page's ShEx validator draws a ShExC schema
in the same way.

![Visual SHACL Employer shape showing worksFor path and Targets](../images/shape-editor.png)

## Stored mappings

**Mappings** (`/ui/workbench/mappings`) lists the dataset's
[stored mappings](../API.md#stored-mappings) with their kind, version, sources and last run.
Every branch of the dataset shares them. The editor highlights R2RML and RML as Turtle,
YARRRML as YAML, CSVW metadata as JSON and CONSTRUCT templates as SPARQL. Storing or deleting
a mapping needs `admin` access. A save replaces only the version that was opened, so an edit
never overwrites a version stored in the meantime. An older version opens in the editor as a
draft of the current one.

A run takes one file for each file name in the mapping, and further files such as CSVW
descriptions. **Preview the run** makes a dry run on the selected branch and shows how many
quads it would add and remove, with the first 50 changes. **Run and commit** becomes available
after a preview, uses the previewed version and inputs, and is refused when the branch has moved
since. It stays unavailable when the server's answer does not confirm the branch and the
commit that the preview read. Any changed input needs a new preview. A run that takes longer than ten seconds shows
its task and can be cancelled before it commits.

**Run history** shows the counts and warnings of the last run on any branch. It also lists the
runs that the selected branch's commits record, and scans 200 commits at a time.

The rail shows the Workbench to callers with write access. A reader can open the address
directly and sees the mappings without the controls that store or run them.

## Nested forms, lists and alternatives

SHACL forms open from Explore **Edit** or `/datasets/{name}/edit?iri=…`
([API](../API.md#editing-forms)), combining `sh:group`, `sh:order` and DASH widgets with
live validation, **Preview** and **Save**.

- **Nested structures:** `sh:node` renders atomic blank-node subforms, SHACL 1.2 lists
  edit `rdf:List` entries, and node-level `sh:or`/`sh:xone` expose **Kind of** selectors
  (switching removes values unique to the prior choice in the same save). Fields on
  sequence, alternative and repeated paths edit the values that
  [one triple holds](../API.md#the-form-model).
- **Concurrency and limits:** previewing or saving on the opened branch checks `If-Match`
  and returns `412` on any head move, even if the loaded fields still match. Redirecting
  to an editing branch checks the original field values. Blank-node-named graphs stay
  read-only. Forms cap at 64 nested identities, 512 field views and 16 levels before flat
  read-only fallback, sharing one
  [request budget](../server/README.md#read-view-preparation-limits).

![Nested SKOS label form previewing changes before save](../images/forms-nested.png)
