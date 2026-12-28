//! Ontology (OWL 2 / SKOS / ROBOT / co-editing) and SHACL editing form routes.

use super::{DELETE, GET, PATCH, POST, PUT, binary, commit_headers, text, write_params};
use crate::builders::*;
use crate::{Op, Paths, op, sref};

pub(super) fn ontology(p: &mut Paths) {
    let sel = |o: Op| {
        o.q_str(
            "graph",
            "A graph read: an IRI or `default` (repeatable). The default graph when none is named.",
        )
        .q_bool(
            "imports",
            "Follow `owl:imports` to graphs of the dataset (the default).",
        )
        .q_enum(
            "mode",
            &["lenient", "strict"],
            "How the reverse mapping reads the graphs: `lenient` (the default) types undeclared entities from their use, `strict` keeps every triple outside the mapping unmapped.",
        )
    };
    let read = |o: Op| sel(o.param("branch"));
    let edited = array(obj_schema! {
        "type": string(),
        "ofn": string(),
        "axiom": any_obj(),
    })
    .desc("The axioms the edit wrote or removed, at most 10,000, each with its `type`, its functional-style form `ofn` and its JSON form `axiom`, so that a client can undo the edit.");
    let sel_props = props! {
        "graph": any() => "A graph IRI or `default`, or a list of them.",
        "imports": boolean(),
        "mode": string_enum(&["lenient", "strict"]),
    };
    let remote_axiom = obj_schema! { "axiom": any(), "ofn": string() };
    // ontology reads and the check also take `fetch`, which fetches the missing imports
    // first (roadmap item 559)
    let fetching_imports = || {
        one_of([
            boolean(),
            string_enum(&["true", "false", "dataset", "none", "fetch"]),
        ])
    };
    let fetching_imports_doc = "Follow `owl:imports` to graphs of the dataset (`true` or `dataset`, the default), read no import (`false` or `none`), or first fetch each import that resolves to no graph through the outbound policy (`fetch`), which commits the fetched graphs and needs admin access; a session caller sends the CSRF token with it.";

    let name_props = props! {
        "iri": string(),
        "label": nullable("string") => "The `rdfs:label`, `skos:prefLabel` or SKOS-XL preferred label in the caller's best language.",
        "labelLang": nullable("string"),
        "shortForm": nullable("string") => "The `oboInOwl:id`, `skos:notation`, prefixed name or local name.",
        "kinds": strings(),
        "deprecated": boolean(),
    };
    let node = obj_schema! {
        ..name_props.clone(),
        "children": int() => "The number of direct children.",
        "parents": int() => "The number of direct parents.",
        "equivalenceCount": int1(),
    };
    let name = obj_schema! { ..name_props.clone() };
    let incoming = obj_schema! {
        "property": string(),
        "count": int() => "The statements counted, at most 10,000.",
        "more": boolean(),
        "subjects": strings(),
    };
    let axiom_in = one_of([
        any_obj().desc("The axiom's JSON form."),
        string().desc("The axiom in functional-style syntax with the dataset's prefixes."),
    ]);

    let import_entry = obj_schema! {
        "iri": string() => "The import IRI or version IRI.",
        "graph": string(),
        "source": string_enum(&["manual", "catalog", "fetch"]),
        "file": string() => "The catalog's path of the file loaded into the graph.",
        "location": string() => "The URL fetched.",
        "branch": string(),
        "commit": int(),
        "etag": string(),
        "digest": string() => "`sha256:` and the hex digest of the bytes loaded.",
        "fetched": date_time(),
    };
    let set_entry = import_entry
        .clone()
        .closed_obj()
        .extra("required", J::Array(vec!["graph".into(), "source".into()]))
        .desc("An entry of the map, with or without its `iri`, kept as given.");
    let import_map = obj_schema! {
        "dataset": string(),
        "revision": string() => "The map's entity tag, which a PATCH's `If-Match` names.",
        "admin": boolean() => "Whether the caller sees every entry.",
        "maxEntries": int(),
        "entries": array(import_entry.clone()),
    };

    let pattern_table = closed_schema! {
        *"data": string() => "CSV or TSV spreadsheet text (at most 2 MiB and 5,000 data rows).",
        "format": string_enum(&["auto", "csv", "tsv"]) => "Delimiter selection (`auto` by default).",
    };
    let pattern_spec = closed_schema! {
        *"mode": string_enum(&["robot", "pattern"]) => "`robot` for ROBOT-template column directives, or `pattern` for DOSDP/Cellfie-style parameterized axiom rules.",
        "baseIri": nullable("string") => "Optional base IRI for resolving bare local names.",
        "prefixes": map_of(string()) => "Extra prefix bindings merged on top of the dataset's prefixes.",
        "headerTemplateRow": boolean() => "In `robot` mode, whether row 2 carries the directive strings.",
        "columns": array(closed_schema! {
            *"column": string(),
            *"directive": string(),
            "split": nullable("string"),
        }),
        "rules": array(closed_schema! {
            *"template": string(),
            "name": nullable("string"),
            "syntax": string_enum(&["manchester", "functional"]),
            "skipIfEmpty": boolean(),
            "requiredColumns": strings(),
            "split": map_of(string()),
            "annotations": array(closed_schema! {
                *"property": string(),
                *"value": string(),
                "lang": nullable("string"),
                "datatype": nullable("string"),
                "iri": boolean(),
            }),
        }),
        "declarations": array(closed_schema! {
            *"column": string(),
            *"kind": string_enum(&["Class", "ObjectProperty", "DataProperty", "AnnotationProperty", "NamedIndividual", "Datatype"]),
            "split": nullable("string"),
        }),
    };
    let pattern_diag = obj_schema! {
        "row": int() => "1-based source line number.",
        "column": nullable("string"),
        "severity": string_enum(&["error", "warning"]),
        "code": string(),
        "message": string(),
    };
    let preview_headers = commit_headers().extra(
        "ETag",
        hdr_str("A weak entity tag naming the commit, ontology import-target digest, and dataset prefix digest, reusable as `If-Match` on apply."),
    );
    let dry_run_outcome = hdr(
        "The dry-run outcome (`commit`, `no-change`, `precondition-failed`, `rejected`, or `storage-refused`), present on dry-run responses.",
        string_enum(&[
            "commit",
            "no-change",
            "precondition-failed",
            "rejected",
            "storage-refused",
        ]),
    );
    let dry_run_flag = hdr("Present and `true` on dry-run responses.", boolean());
    let apply_headers = commit_headers()
        .extra("Sparkles-Dry-Run", dry_run_flag.clone())
        .extra("Sparkles-Dry-Run-Outcome", dry_run_outcome.clone());
    let dry_run_headers = headers! {
        "Sparkles-Dry-Run": dry_run_flag,
        "Sparkles-Dry-Run-Outcome": dry_run_outcome,
    };
    let pattern_apply_ok = obj_schema! {
        "added": int(),
        "present": int(),
        "removed": int(),
        "absent": strings(),
        "declared": strings(),
        "addedAxioms": edited.clone(),
        "removedAxioms": edited.clone(),
        "axiomsTruncated": boolean(),
        "inserted": int(),
        "deleted": int(),
        "kept": int(),
        "committed": boolean(),
        "pattern": obj_schema! {
            "delimiter": string(),
            "headers": strings(),
            "rowsProcessed": int(),
            "rowsSkipped": int(),
            "rowsWithErrors": int(),
            "generated": int(),
            "valid": boolean(),
            "diagnostics": array(pattern_diag.clone()),
            "diagnosticsTruncated": boolean(),
        },
    };
    let pattern_errors = obj_schema! {
        *"error": string(),
        *"code": str_const("pattern-errors"),
        *"rowsProcessed": int(),
        *"rowsSkipped": int(),
        *"rowsWithErrors": int(),
        *"diagnostics": array(pattern_diag.clone()),
        *"diagnosticsTruncated": boolean(),
    };
    let coedit_editor = obj_schema! {
        "sessionId": string(),
        "user": string(),
        "displayName": string(),
        "mode": string_enum(&["viewing", "editing"]),
        "joinedAt": int(),
        "lastSeen": int(),
    };
    let coedit_presence = obj_schema! {
        "dataset": string(),
        "branch": string(),
        "graph": nullable("string"),
        "entity": string(),
        "sessionId": string(),
        "ttlSeconds": int(),
        "editors": array(coedit_editor.clone()),
    };

    // the members a read with `imports=fetch` adds to its answer (roadmap item 559)
    let fetch_report = open_schema! {
        "fetchedImports": strings() => "With `imports=fetch`, the imports fetched, each into its own graph and commit.",
        "fetchWarnings": strings() => "With `imports=fetch`, why each import that could not be fetched was left unresolved.",
    };
    routes! { p, tag = "Ontology", see = "ontology", wrap = read => {
        GET "/$/ontology/{ds}" => "getOntology", "Ontology summary"
            .doc("The ontology header, the counts of declared entities by kind and of axioms by type in the terminology, the graphs read with the imports that resolved, the triples read, the unmapped triples and the diagnostics of the read. The entity tag names the commit read, and an edit's `If-Match` can name it. With `imports=fetch`, the read first fetches each import that resolves to no graph through the outbound policy, each into its own graph and commit, answers `fetchedImports` and `fetchWarnings` and no entity tag, and needs admin access on every branch, since the import map is shared, a writable dataset and the head. Its `If-Match` and `If-None-Match` then hold as on a write and are checked before anything is fetched.")
            .requery("imports", fetching_imports(), fetching_imports_doc)
            .param("at")
            .q_bool("inferences", "Also read the materialized inferences while the dataset has them, so that the axioms include the materialized closure. The answer's `inferences` says whether they were read and whether they are stale.")
            .param("ifMatch")
            .param("ifNoneMatch")
            .q_enum("view", &["full", "head", "diagram"], "The diagram returns bounded nodes and labelled edges with a truncation flag. It refuses metrics and fetching imports. `full` (the default) or `head`. The head answers the header, the counts of declared entities, the graphs read, the imports and the imports closure from bounded index reads, without mapping the whole graph into axioms, and leaves out `axioms`, `axiomCount`, `triples`, `unmapped`, `diagnostics` and `cached`. Its entity tag also names the commit for an edit's `If-Match`. It refuses `metrics`.")
            .q_bool("metrics", "Also stream assertions and return scoped axiom counts, distinct signature entities, a conservative containing DL and bounded EL, QL, RL and DL reports in metrics. Refuses scopes over 1000000 mapped axioms and assertion triples or signature entities. Ordinary summaries omit this work.")
            .ok_inline("The summary or the read-only diagram.", open_schema! {
                "commit":int(), "dataset":string(), "graphs":strings(),
                "fetchedImports":strings(), "fetchWarnings":strings(),
                "view":string(), "truncated":boolean(),
                "nodes":array(obj_schema! { *"iri":string(), *"kinds":strings() }),
                "edges":array(obj_schema! {
                    *"source":string(), *"target":string(), *"kind":string(),
                    "property":nullable("string"), "inverse":boolean(), "count":nullable("integer"),
                }),
            })
            .resp("304", "The summary is still at the tagged commit.", None)
            .errors(&[400, 403, 404, 408, 412, 422, 503, 504, 507]);

        GET "/$/ontology/{ds}/axioms" => "getOntologyAxioms", "Ontology axioms"
            .requery("imports", fetching_imports(), fetching_imports_doc)
            .doc("The axioms of the ontology with a type in `type` and mentioning `about`, one page at a time, in functional-style syntax and in their JSON form, or as one functional-style document with `format=ofn`. The assertions the store holds are listed with `assertions=true`. The first unfiltered JSON page with assertions includes the classification count `unmapped` and up to 100 `unmappedTriples` in N-Triples syntax. Asserted pages without fetching honor the ontology summary tag in `If-Match` and refuse a changed commit or import resolution with `412`. In an asserted listing, `about` an IRI that the ontology neither declares nor uses is `404`. A `classification=kept` listing instead answers `200` with `entity.present: false` and no axioms for a class the kept result does not hold. A kept listing is admitted to the server's query memory pool and counts the rows it builds against the request's memory limit and the pool. A page past the request's limit or the whole pool is `507`, and one that the busy pool cannot take is `503`.")
            .param("ifMatch")
            .param("at")
            .q_bool("inferences", "Also read the materialized inferences while the dataset has them, so that the axioms include the materialized closure. The answer's `inferences` says whether they were read and whether they are stale.")
            .q_str("type", "Axiom types, comma separated, such as `SubClassOf,EquivalentClasses`.")
            .q_str("about", "An entity IRI the axioms mention.")
            .q_bool("assertions", "Also list the assertions the store holds.")
            .q_enum("format", &["json", "ofn"], "`json` (the default) or `ofn`.")
            .q_int("limit", "The most axioms listed, from 1 to 10,000 (100 by default), or to 1,000 with `classification=kept`.")
            .q_int("offset", "The axioms skipped. With `classification=kept`, a nonzero offset needs `resultId` and `at=commit:N`.")
            .q_str("pageGeneration", "Echo the first asserted page's Sparkles-Ontology-Generation alongside If-Match. A change of storage generation returns 412. Unavailable with fetching or kept classification.")
            .q_enum("classification", &["kept"], "`kept` lists the axioms that the dataset's kept classification infers instead of the asserted axioms, without classifying on a miss. Each group of several equivalent classes gives an `EquivalentClasses` axiom and each direct parent group a `SubClassOf` axiom between the groups' first classes. The answer has the kept read's `status`, `reason`, `result` and `outcome`, and `axioms` and `total` are null unless the status is `available`. It is `Cache-Control: no-store` and refuses `inferences`, `assertions` and `format=ofn`.")
            .q_bool("elOnly", "With `classification=kept`, read the kept EL-only classification.")
            .query("resultId", uuid(), "With `classification=kept`, the immutable result to read.")
            .resp_h("200", "One page of axioms.", Some(media_content([("application/json", any_obj()), ("text/owl-functional", string())])), commit_headers().extra("Sparkles-Ontology-ETag", hdr_str("The summary validator for this asserted page, covering the commit and import targets.")).extra("Sparkles-Ontology-Generation", hdr_str("The storage generation token for asserted pages without fetching imports.")))
            .errors(&[400, 404, 408, 412, 503, 507]);

        GET "/$/ontology/{ds}/entities" => "listOntologyEntities", "Ontology entities"
            .requery("imports", fetching_imports(), fetching_imports_doc)
            .doc("The entities the ontology declares or, in a lenient read, types by their use, with their kinds, in IRI order and one page at a time.")
            .param("at")
            .q_bool("inferences", "Also read the materialized inferences while the dataset has them.")
            .q_str("kind", "Entity kinds, comma separated, such as `Class,ObjectProperty` (all kinds by default).")
            .q_int("limit", "The most entities listed, from 1 to 10,000 (100 by default).")
            .q_int("offset", "The entities skipped.")
            .ok_obj("One page of entities.")
            .errors(&[400, 404, 408]);

        GET "/$/ontology/{ds}/entity" => "getOntologyEntity", "Ontology entity"
            .requery("imports", fetching_imports(), fetching_imports_doc)
            .doc("What the ontology says about one entity: its kinds, labels and annotations, and for each kind the superclasses, subclasses, equivalent and disjoint classes, keys and instances of a class, the domains, ranges, hierarchy, inverses and characteristics of a property, the definitions of a datatype, and the types, equalities and property assertions of an individual. Each expression comes in functional-style syntax and in its JSON form. With `assertions=true`, the instances of a class and the types and property assertions of an individual also come from the assertions the store holds, at most `limit` of each. An IRI that the ontology neither declares nor uses as an entity, or as the `kind` asked for, is `404`.")
            .param("at")
            .q_bool("inferences", "Also read the materialized inferences while the dataset has them, so that the superclasses include the materialized closure.")
            .q_str("iri", "The entity's IRI.")
            .q_str("kind", "The one entity kind answered, such as `Class` (every kind the IRI has by default).")
            .q_bool("assertions", "Also read the instances, types and property assertions the store holds.")
            .q_int("limit", "The most entries of each streamed list, from 1 to 10,000 (100 by default), and of each kept page, from 1 to 1,000, with `classification=kept`.")
            .q_enum("classification", &["kept"], "`kept` adds a `classification` member read from the dataset's kept classification without classifying on a miss: the read's `status`, `reason`, `result` and `outcome`, the class's `entity` status, and the first pages of its direct `parents`, direct `children` and named `equivalents`, which are null unless the class is present in an available result. It covers named classes only, is `Cache-Control: no-store` and refuses `inferences`.")
            .q_bool("elOnly", "With `classification=kept`, read the kept EL-only classification.")
            .query("resultId", uuid(), "With `classification=kept`, the immutable result to read.")
            .q_str("lang", "With `classification=kept`, comma-separated preferred label languages of the kept pages, otherwise Accept-Language.")
            .ok_obj("The entity.")
            .errors(&[400, 404, 408]);
    }}

    p.add(
        op(POST, "/$/ontology/{ds}/check", "checkOntology", "Ontology", "Check OWL 2 profiles")
            .param("branch")
            .doc("One report per profile in `profiles` (`el`, `ql`, `rl`, `dl` or `all`; `dl` by default), over the terminology and, unless `assertions` is false, the assertions the store holds. Each report lists the violations with the rule of the OWL 2 Profiles or the structural specification that each breaks. The EL, QL and RL reports also list the OWL 2 DL violations. With `imports` set to `fetch`, the check first fetches the missing imports as the summary does, and its `If-Match` and `If-None-Match` hold as on a write.")
            .see("ontology")
            .param("timeout")
            .params(&["ifMatch", "ifNoneMatch"])
            .json_inline_body(false, "The ontology and the profiles.", closed_schema! {
                ..sel_props.clone(),
                "imports": fetching_imports() => fetching_imports_doc,
                "inferences": boolean() => "Also read the materialized inferences while the dataset has them.",
                "profiles": array(string_enum(&["el", "ql", "rl", "dl", "all"])),
                "assertions": boolean() => "Check the assertions the store holds (the default).",
                "maxViolations": int_range(1, 10000) => "The most violations each report lists (1,000 by default).",
            })
            .ok_inline("The reports.", fetch_report.clone())
            .errors(&[400, 403, 404, 408, 412, 422, 503, 504, 507]),
    );

    routes! { p, tag = "Ontology", see = "ontology", wrap = read => {
        GET "/$/ontology/{ds}/classification" => "keptClassification", "Read an existing immutable classification"
            .requery("imports", fetching_imports(), fetching_imports_doc)
            .doc("Reads kept state. Only explicit fetch writes. Only explicit justify runs private classifier trials. Status is available, running, mismatch or unavailable. Restricted graph/triple views and synthetic snapshots return unavailable without observing the shared slot. A kept result names its exact store/branch, source commit, input/content/source fingerprints and original producer options. Named-class roots, direct children/parents, equivalents and unsatisfiability are available, with the named object and data property hierarchies and, for a result with assertions, the direct named types of individuals. A property or individual part answers no class `entity`, and one whose entailments the result does not hold, as after a version 1 reload, is refused with 422 `entailments-unavailable` instead of an empty page. Outcome distinguishes partial, exclusions and consistency. Nonzero offsets require resultId and at=commit:N. Replacement or eviction refuses a pin instead of switching results. Sources pages include every typed requested graph, resolved graph, import and warning row in digest order. Page output and name buffers are bounded; counts and ordering can scan retained vectors. Historical names use the pinned authorized snapshot and full IRI fallback. Every response is Cache-Control: no-store and bypasses commit-only conditional 304. Unknown selectors, duplicate singleton selectors, inferences (even false), computing options and invalid pins are refused.")
            .param("at")
            .q_enum("part", &["status", "roots", "parents", "children", "equivalents", "sources", "excluded", "objectRoots", "objectParents", "objectChildren", "objectEquivalents", "dataRoots", "dataParents", "dataChildren", "dataEquivalents", "typeRoots", "types", "members"], "The bounded portion to read, status by default. The `object` and `data` parts page the property hierarchies, `types` the direct named types of an individual and `members` the individuals of a class, both with `assertions=true`.")
            .q_str("justify", "The target IRI at the page offset of a parent, equivalence or direct type, or owl:Nothing for unsatisfiable status. Requires about, resultId and at=commit:N. Rechecks a bounded support from the same authorized input.")
            .q_str("about", "An absolute named-class IRI, required for parents/equivalents and optional for status, a property IRI for the property parts other than the roots, an individual IRI for `types` and a class IRI for `members`.")
            .query("resultId", uuid(), "The immutable result to read, required for continuation.")
            .query("offset", int0(), "The first row, zero by default. Nonzero offsets require an exact commit and resultId.")
            .query("limit", int_range(1, 1000), "At most this many rows, 100 by default.")
            .q_str("lang", "Comma-separated preferred label languages, otherwise Accept-Language.")
            .q_bool("assertions", "Read the kept classification with assertions instead of the terminology-only classification (false by default).")
            .q_bool("elOnly", "Read the kept EL-only classification instead of the default classification (false by default).")
            .query("timeout", num().min(0), "The read deadline in milliseconds.")
            .ok("Availability and an optional bounded page from one immutable result.", "KeptClassification")
            .errors(&[400, 403, 404, 408, 410, 422]);
    }}

    routes! { p, tag = "Ontology", see = "ontology" => {
        POST "/$/ontology/{ds}/classify" => "classifyOntology", "Classify an ontology and optionally project a bounded class frame"
            .pipe(write_params)
            .doc("Classifies the ontology, its terminology and by default the assertions the store holds, using the OWL 2 EL, Horn or disjunctive rules that the axioms need, and answers whether it is consistent, the unsatisfiable classes, the axioms that the classification left out or used only in part, and the run's statistics. `about` adds one class's direct and inferred superclasses and subclasses, its equivalent classes and whether it is in the incomplete set, which is `404` for a class the ontology does not mention, and `nodes` adds the taxonomy one page of nodes at a time. With `projection` set to `frame`, `about` returns bounded direct parents, equivalents, source samples and exclusion samples instead of the full taxonomy payload. The dataset keeps the last eligible classification and reuses it incrementally when the ontology changes. `target` writes the direct taxonomy into that named graph as one commit with PROV-O provenance on its ontology header, which needs write access, and replaces the taxonomy the graph held. A graph read that changed after the classification is `409`. `format=ofn` answers the direct taxonomy in functional-style syntax. A run past the memory budget is `507` and past its deadline `408`, unless `partial` asks for what the active EL, Horn or disjunctive run proved after saturation began. `complete` is false when the run stopped early, left axioms out or used them only in part, left assertions unread or saw unmapped triples, and `incomplete` lists the classes whose superclasses may be missed while `consistency` is `consistent`, `inconsistent` or `unknown`. A finished run has `partial` false and `completeForTaken` true, and still leaves affected classes in `incomplete` when excluded axioms, unread assertions or unmapped triples could affect them. `tier` names the rules the axioms need, `el`, `horn` or `disjunctive`. `partial` cannot go with `target` or `format=ofn`.")
            .q_enum("format", &["json", "ofn"], "`json` (the default) or `ofn`.")
            .q_bool("elOnly", "Classify by the OWL 2 EL rules alone, as ELK does, leaving out every axiom outside OWL 2 EL. Refused if repeated, malformed, or also set in the JSON body.")
            .query("assertions", boolean().default_val(true), "Classify with the assertions the store holds, true by default. `false` classifies the terminology alone, which counts an assertion with logical content as left out. An `assertions` value in the JSON body takes precedence.")
            .json_inline_body(false, "The ontology and what to answer.", closed_schema! {
                ..sel_props.clone(),
                "engine": string_enum(&["external"]) => "Run the operator-installed sandboxed DL adapter. A target publishes the validated taxonomy.",
                "justify": any() => "An OFN string or JSON axiom for a checked minimal support. Only graph selectors and assertions apply.",
                "assertions": boolean().default_val(true) => "Classify with the assertions the store holds (the default), which can make the ontology inconsistent. False classifies the terminology alone, which counts an assertion with logical content as left out. The dataset keeps assertion-inclusive classifications separately from terminology-only runs.",
                "elOnly": boolean() => "Classify by the OWL 2 EL rules alone, as ELK does, leaving out every axiom outside OWL 2 EL. The dataset keeps EL-only classifications separately from default runs.",
                "target": string() => "A named graph outside the graphs read that takes the direct taxonomy.",
                "message": string() => "The commit message of the write, also kept as a comment on the header.",
                "about": string() => "A class IRI to describe.",
                "projection": nullable("string").extra("enum", J::Array(vec!["frame".into(), J::Null])) => "With frame, require about and return bounded direct-parent/equivalence/source/exclusion samples with exact source/outcome. Limit is at most 1,000. False nodes, zero/null offset and null target retain their defaults. Effective nodes, offset, target and OFN output are refused before computing. Ineligible results remain local and advertise no shared continuation. Missing/null projection retains legacy output.",
                "lang": one_of([string(), strings(), null()]) => "Preferred labels for frame projection only.",
                "nodes": boolean() => "List the taxonomy's nodes.",
                "limit": int_range(1, 10000) => "The most nodes, unsatisfiable classes, incomplete classes and excluded axioms listed (100 by default).",
                "offset": int0() => "The first node listed.",
                "threads": int_range(0, 1024) => "The worker threads, within the algorithm pool's grant (0 for the grant).",
                "partial": boolean() => "Answer what the active EL, Horn or disjunctive run proved when its deadline, cancellation or memory budget stops it after saturation begins, instead of failing.",
                "strict": boolean() => "Refuse with `422` and code `classification-incomplete` when the classifier would leave an axiom out or use one only in part, or the run stopped, so that an answer is always complete for the whole ontology, as HermiT refuses what it does not support. The message names the axioms and the rules they break.",
                "expansion": string_enum(&["cautious", "eager"]) => "The expansion strategy of the disjunctive rules, `cautious` by default. Both give the same answer.",
            })
            .resp("200", "The classification, or the receipt-bearing classification under `application/x-sparkles+json` when a `target` write asks for a receipt.", Some(media_content([
                ("application/json", one_of([sref("OntologyClassification"), sref("OntologyFrameClassification"), obj_schema! { *"support": array(any_obj()), *"goal": any_obj(), "commit":int() }, sref("OntologyExternalClassification")])),
                ("application/x-sparkles+json", one_of([sref("OntologyClassificationReceipt"), sref("OntologyExternalClassificationReceipt")])),
                ("text/owl-functional", string()),
            ])))
            .errors(&[400, 403, 404, 408, 409, 422, 507]);

        POST "/$/ontology/{ds}/parse" => "parseManchester", "Read Manchester syntax"
            .param("branch")
            .doc("Reads `text` in OWL 2 Manchester syntax as `as` (`classExpression` by default, or `dataRange`, `individual`, `literal` or `axiom`) and answers its JSON form, its functional-style text and its Manchester rendering. Names are full IRIs in angle brackets, prefixed names with the dataset's prefixes, local names, and labels in single quotes when they hold a space. They resolve against the entities and the `rdfs:label` and `skos:prefLabel` values of the ontology. Text that does not read is `400` with `code` `invalid-manchester`, `reason` (`syntax`, `unknown`, `ambiguous` or `kind`), the span `start` and `end` in UTF-16 code units, and for an ambiguous name the `candidates` with their IRIs, kinds and labels.")
            .json_inline_body(true, "The ontology and the text. Document input uses its own prefixes and returns the header, axioms and both document renderings.", closed_schema! {
                ..sel_props.clone(),
                *"text": string() => "The Manchester text.",
                "as": string_enum(&["classExpression", "dataRange", "individual", "literal", "axiom", "document"]) => "What the text is (`classExpression` by default).",
            })
            .ok_inline("The parsed value or a Manchester document with its header and axioms.", open_schema! {
                "as":string(), "value":any(), "ofn":string(), "manchester":nullable("string"),
                "header":any_obj(), "axioms":array(any_obj()),
            })
            .errors(&[400, 404, 408]);

        POST "/$/ontology/{ds}/dl-query" => "dlQueryOntology", "Answer a DL query"
            .param("branch")
            .doc("Answers the class expression `expression` with its equivalent classes, its direct and inferred superclasses and subclasses, and its instances, as `answers` selects (every one by default). When the expression and every logical axiom of the ontology are in OWL 2 EL, the EL classifier answers it completely by classifying the expression as a fresh class with the dataset's kept classification, incrementally, and leaves the kept taxonomy as it was. Otherwise the OWL 2 RL rules answer it by demand reasoning over a copy of the terminology and the assertions, which can miss class answers. `reasoning` (`auto`, `el` or `rl`) chooses the engine, and `el` keeps to the classifier outside EL, leaving out the axioms it cannot use. The answer's `reasoning` names the engine, why it was chosen, whether the answers are complete, and the axioms outside the profile that can make them incomplete. `syntax` reads a text expression as Manchester syntax (the default) or functional-style syntax, and an object expression is read as the JSON form. A Manchester expression that does not read is `400` as `POST /api/v1/datasets/{ds}/ontology/parse` answers it. A caller whose grants limit endpoints needs the `query` endpoint.")
            .param("timeout")
            .json_inline_body(true, "The ontology, the expression and the answers.", closed_schema! {
                ..sel_props.clone(),
                *"expression": any() => "The class expression: Manchester or functional-style text, or the JSON form.",
                "syntax": string_enum(&["manchester", "functional"]) => "The syntax of a text expression (`manchester` by default). An object is read as the JSON form.",
                "reasoning": string_enum(&["auto", "el", "rl"]) => "The engine (`auto` by default).",
                "elOnly": boolean() => "Classify by the OWL 2 EL rules alone, as ELK does, leaving out every axiom outside OWL 2 EL and using the dataset's EL-only kept saturation. Refused with `reasoning: \"rl\"` or an expression outside OWL 2 EL.",
                "answers": array(string_enum(&["equivalents", "superclasses", "directSuperclasses", "subclasses", "directSubclasses", "instances"])),
                "limit": int_range(1, 10000) => "The most IRIs each answer and the gaps list (1,000 by default).",
                "threads": int_range(0, 1024) => "The worker threads of the EL classifier, within the algorithm pool's grant (0 for the grant).",
                "maxDerived": int1() => "The most facts the classifier derives before the run stops with `507`.",
            })
            .ok_obj("The answers, each a list of IRIs with its count, and the reasoning that found them.")
            .errors(&[400, 404, 408, 507]);

        POST "/$/ontology/{ds}/guards" => "compileOntologyGuards", "Compile an ontology into SHACL write guards"
            .param("branch")
            .doc("Compiles the asserted terminology into closed-world SHACL Core shapes in Turtle. Domains, ranges, quantified restrictions, cardinalities, functional and inverse functional properties, disjoint classes and unions, and disjoint and asymmetric properties become constraints that data can break. The reading names individuals uniquely, so two IRIs count as two values of a functional property. Nothing is installed: the shapes go to `PUT /api/v1/datasets/{ds}/settings/validation` as inline shapes, or to any SHACL processor. `sh:class` and `sh:targetClass` follow `rdfs:subClassOf` in the validated graphs, so those graphs have to hold the class hierarchy. `unenforced` lists axioms that no shape enforces as a whole, each with a reason, and `partial` tells whether a shape enforces another part. An ontology that compiles to more than `maxShapes` shapes is `400`, and a compilation that passes the memory budget is `507`. A caller whose grants limit endpoints needs the `query` endpoint.")
            .param("timeout")
            .json_inline_body(false, "The ontology and the severity of the shapes.", closed_schema! {
                ..sel_props.clone(),
                "severity": string_enum(&["violation", "warning", "info"]) => "The `sh:severity` of the shapes (`violation` by default).",
                "maxShapes": int_range(1, 100000) => "The most shapes to compile (10,000 by default).",
            })
            .ok_inline("The shapes and the axioms that they leave unenforced.", open_schema! {
                "shapes": string() => "The shapes graph in Turtle. The IRI of a shape is derived from its axiom and stays the same when other axioms change.",
                "shapeCount": int(),
                "enforcedAxioms": int() => "The axioms that at least one shape enforces.",
                "unenforcedAxioms": int() => "The axioms that no shape enforces as a whole.",
                "unenforced": array(obj_schema! {
                    *"axiom": string() => "The axiom in functional-style syntax, or the name of its type when its text is longer than 1 KiB.",
                    *"reason": string() => "Why no shape enforces it as a whole.",
                    *"partial": boolean() => "Whether a shape enforces another part of it.",
                }) => "The first 1,000 of them.",
                "unmapped": int() => "The triples that map to no axiom.",
            })
            .errors(&[400, 404, 408, 507]);

        POST "/$/ontology/{ds}/module" => "extractOntologyModule", "Extract a locality module"
            .param("branch")
            .doc("Extracts the syntactic locality module of the entities that `seed` names. For any axiom whose entities all lie in the answer's `signature`, the module entails it exactly when the ontology's axioms do, under the OWL 2 direct semantics. A `bot` module keeps what the seed's entities are subsumed by, a `top` module keeps what they subsume, and a `star` module, the default, repeats both until neither removes an axiom and is contained in each. The module holds logical axioms and the declarations of its entities, and `annotations` adds the annotation assertions about them. It is cut from the asserted axioms, so a request for `inferences` is refused. A module of more than `maxAxioms` axioms is `400` rather than cut, and one that passes the memory budget is `507`. `unknown` lists the seed's entities that the ontology does not mention, and `unmapped` counts the triples that map to no axiom, whose meaning no module holds. A caller whose grants limit endpoints needs the `query` endpoint.")
            .param("timeout")
            .json_inline_body(true, "The ontology and the seed.", closed_schema! {
                ..sel_props.clone(),
                *"seed": one_of([string(), strings()]) => "The IRIs of the classes, properties, individuals and datatypes whose entailments the module preserves, at most 10,000.",
                "kind": string_enum(&["star", "bot", "top"]) => "The locality (`star` by default).",
                "assertions": boolean() => "Read the assertions with the terminology (true by default). Without them the module preserves the entailments of the terminology alone.",
                "annotations": boolean() => "Add the annotation assertions, such as labels, about the module's entities.",
                "maxAxioms": int_range(1, 100000) => "The most axioms the module holds (10,000 by default). A larger module is refused.",
            })
            .ok_inline("The module's axioms, each with its JSON form and renderings, the signature it covers and the counts.", open_schema! {
                "kind": string_enum(&["star", "bot", "top"]),
                "axioms": array(obj_schema! {
                    *"type": string() => "The type of the axiom, such as `SubClassOf`.",
                    *"ofn": string() => "The axiom in functional-style syntax with the dataset's prefixes.",
                    *"axiom": open_schema! { *"type": string() } => "The axiom's JSON form, whose other members depend on its type.",
                }),
                "logicalAxioms": int() => "The module's axioms that are neither declarations nor annotations.",
                "ontologyAxioms": int() => "The ontology's logical axioms, declarations left out.",
                "signature": strings(),
                "unknown": strings(),
                "unmapped": int(),
            })
            .errors(&[400, 404, 408, 507]);
    }}

    routes! { p, tag = "Ontology", see = "ontology", wrap = read => {
        GET "/$/ontology/{ds}/diff" => "diffOntology", "Diff the axioms of two commits"
            .doc("The axioms that differ between the commits `from` and `to` (the head by default), with the graph of each. The terminology of each state is read as the summary reads it, and the two sets of axioms are compared. With `assertions=true`, the assertions that the triples changed between the two commits carry are added and removed too. When no triple of the graphs read changed, the diff is empty. `format=text` answers `+ axiom` and `- axiom` lines in functional-style syntax. With `entity`, only the axioms that mention that IRI are kept, which is how the entity frame's history reads one commit. A caller whose grants limit endpoints needs the `diff` endpoint.")
            .q_str("fromBranch", "Branch containing from. Defaults to the request branch. Both branches must allow diff reads of the selected graphs.")
            .q_str("toBranch", "Branch containing to. Defaults to the request branch.")
            .q_bool("semantic", "Classify both revisions and include hierarchy changes, Manchester text and clause effects in JSON. Unsupported effects are unknown.")
            .q_str("from", "The earlier state: a commit number, a timestamp or a named snapshot, as `at` takes them.")
            .q_str("to", "The later state (the head by default).")
            .q_bool("assertions", "Also diff the assertions that the changed triples carry.")
            .q_str("entity", "An entity IRI. Only the axioms that mention it are listed and counted.")
            .q_enum("format", &["json", "text"], "`json` (the default) or `text`.")
            .q_int("limit", "The most axioms listed on each side, from 1 to 10,000 (1,000 by default).")
            .resp("200", "The axioms added and removed.", Some(media_content([("application/json", any_obj()), ("text/plain", string())])))
            .errors(&[400, 404, 408, 410]);

        GET "/$/ontology/{ds}/iri-policy" => "getOntologyIriPolicy", "Discover vocabulary IRI policies"
            .doc("Returns the caller's C30 vocabulary policies and resource IDs for this dataset, optionally filtered to one named graph. Reserve an IRI with mintVocabularyIri on main.")
            .ok_inline("Matching policies.", obj_schema! {
                "dataset": string(), "reservationBranch": string(),
                "policies": array(obj_schema! { "resource": string(), "graphs": strings(), "policy": any_obj() }),
            })
            .errors(&[400,403,404]);

        GET "/$/ontology/{ds}/search" => "searchOntology", "Search the entities of an ontology"
            .requery("imports", fetching_imports(), fetching_imports_doc)
            .doc("The entities whose labels, synonyms, short forms, IRIs or definitions match `q`, in any language and with typo tolerance, ranked for a typeahead: a label equal to the query first, then labels that start with it, synonyms, short forms and IRIs equal to it or starting with it, labels and then synonyms that contain its words, matches within a few edits, and definitions that contain its words. Within each tier the order is the edits, the field, entities that are not deprecated first, the caller's language, the length of the matched text, the text and the IRI. The search reads the head of the branch from an entity index that each commit's changes keep current, and the caller sees only the graphs their grants allow. A query of 1 to 3 characters takes no edits as typed, 4 to 7 characters take one and longer queries two. Retained revisions use a temporary index.")
            .param("at")
            .q_bool("inferences","Include readable materialized types and labels.")
            .q_str("q", "The text searched for.")
            .q_str("kind", "Entity kinds, comma separated: `class`, `property` (every kind of property), `objectProperty`, `dataProperty`, `annotationProperty`, `individual`, `datatype`, `concept`, `conceptScheme` or `collection` (all kinds by default).")
            .q_str("lang", "The caller's languages, comma separated and most preferred first, as BCP 47 tags. `Accept-Language` is read when it is absent. Values in these languages rank first within a tier, then untagged values, then English, then the others.")
            .q_int("limit", "The most entities listed, from 1 to 100 (10 by default).")
            .q_int("offset", "The entities skipped. `offset` and `limit` together reach at most 10,000, and `next` is null when no later page fits in that window although `more` is true.")
            .q_bool("fuzzy", "Rank the matches within a few edits (true by default).")
            .q_bool("definitions", "Rank the matches in definitions (true by default).")
            .ok_inline("One page of ranked entities.", obj_schema! {
                "dataset": string(),
                "commit": int(),
                "graphs": strings(),
                "query": string(),
                "fetchedImports": strings(), "fetchWarnings": strings(),
                "results": array(obj_schema! {
                    "type": string_enum(&["entity"]),
                    "iri": string(),
                    "kinds": strings(),
                    "label": nullable("string") => "The label in the caller's best language.",
                    "labelLang": nullable("string"),
                    "shortForm": nullable("string") => "The `oboInOwl:id`, `skos:notation`, prefixed name or local name.",
                    "deprecated": boolean(),
                    "match": obj_schema! {
                        "field": string_enum(&["label", "synonym", "shortForm", "definition"]),
                        "property": nullable("string") => "The property of the value, or null for the IRI and its local name.",
                        "text": string(),
                        "lang": nullable("string"),
                        "kind": string_enum(&["exact", "prefix", "words", "fuzzy"]),
                        "distance": int(),
                        "tier": int(),
                        "highlight": array(array(int())) => "The matched ranges of `text` as `[start, end]` pairs in UTF-16 code units.",
                    },
                }.desc("One entity. `type` is `entity`, so that lists which mix kinds of result tell them apart.")),
                "offset": int(),
                "limit": int(),
                "more": boolean(),
                "next": nullable("integer"),
                "inferences": obj_schema! {
                    *"included": boolean(), "graph": string(), "profile": string(),
                    "stale": nullable("boolean"), "commitsSince": nullable("integer"), "reason": nullable("string"),
                },
                "index": string_enum(&["current", "updated", "built"]) => "Whether the index reflected the head, applied the changes of later commits or was built for this search.",
            })
            .errors(&[400, 404, 408, 409]);

        GET "/$/ontology/{ds}/individuals" => "ontologyIndividuals", "Page named individuals by asserted type"
            .requery("imports", fetching_imports(), fetching_imports_doc)
            .doc("Without a selector, list asserted named-type buckets and an Untyped bucket whose type is null. With type=IRI, page named members of that asserted class; with untyped=true, page named individuals without an asserted named class. With iri=IRI, locate one named individual and its memberships. These selectors are mutually exclusive. Anonymous individuals are excluded. Multiple types place a named individual once in each bucket, with duplicate memberships across graphs removed. Pages use lexical IRI order and an exclusive after/next cursor. Reuse the response commit as at for every continuation. Labels follow lang or Accept-Language. No classification or materialization runs. With inferences=true, buckets and memberships include all named types in the fresh recorded materialization, including indirect types, and continuation also requires sourceId. The authorized scope and F21 terminology are read on the server; root discovery and Untyped pages scan the scope and typed pages scan that type's membership. A bounded response does not imply bounded server work. Root discovery refuses more than 100,000 type buckets. A typed page refuses more than 1,000 named types on a returned individual. Candidates before the cursor or outside that page do not trigger this type-list cap. Root discovery and Untyped reads apply the cap to every individual examined, and direct lookup applies it to its individual. No type list is truncated.")
            .param("timeout")
            .q_bool("inferences", "Strict fresh recorded materialization browsing. Requires an exact at=commit:N and a complete authorized producer input scope. Never computes on a miss. Source replacement, stale/unknown evidence and hidden inputs are refused.")
            .q_str("sourceId", "Reuse inferenceSource.sourceId with the exact commit for a continuation or a matching frame/tree source.")
            .param("at")
            .q_str("type", "The asserted named class whose members to list.")
            .q_bool("untyped", "List named individuals without an asserted named class.")
            .q_str("iri", "Locate a named individual and its memberships.")
            .q_str("after", "The exclusive lexical IRI key from next, including an empty key after Untyped. Continue at the same commit.")
            .q_int("limit", "The most buckets or members listed, from 1 to 1,000, with 100 by default.")
            .q_str("lang", "Preferred label languages, comma separated and most preferred first.")
            .ok_inline("One page or one individual's memberships.", obj_schema! {
                "inferenceSource": sref("OntologyMaterializationSource"),
                "typeBasis": str_const("materializedNamedTypes"),
                "dataset": string(),
                "commit": int(),
                "order": string_enum(&["iri"]),
                "groups": array(obj_schema! {
                    "type": or_null(name.clone()),
                    "total": nullable("integer") => "Distinct named members, or null in a direct membership lookup.",
                }),
                "individuals": array(obj_schema! {
                    "iri": string(),
                    "label": nullable("string"),
                    "labelLang": nullable("string"),
                    "shortForm": nullable("string"),
                    "kinds": strings(),
                    "deprecated": boolean(),
                    "types": array(name),
                }),
                "total": int(),
                "next": nullable("string"),
                "warnings": strings(),
            })
            .errors(&[400, 403, 404, 408, 409, 507]);

        GET "/$/ontology/{ds}/hierarchy" => "ontologyHierarchy", "List one level of an entity hierarchy"
            .requery("imports", fetching_imports(), fetching_imports_doc)
            .doc("One level of the class, object property, data property, annotation property or SKOS concept hierarchy, read from the store's indexes without reading the whole ontology: the direct children of `iri`, or the roots, a page at a time in label order with deprecated entities last, each with the numbers of its own children and parents. Classes follow `rdfs:subClassOf` between named classes, properties `rdfs:subPropertyOf`, and concepts `skos:broader` and `skos:narrower` in either direction. The roots of the class hierarchy are the ontology header's `IAO_0000700` root terms when it names some, and otherwise the classes without a parent; the roots of a scheme are its top concepts with its concepts that have no broader one. `ancestors=true` adds the ancestors of `iri` up to the roots, with the edges between them, at most 2,000. The caller sees only the graphs and triples their grants allow. Materialized reads collapse equivalence groups and reduce transitive edges, use lexical after pages and never classify or materialize.")
            .param("at")
            .param("timeout")
            .q_bool("inferences", "Strict fresh recorded materialization browsing. Requires an exact at=commit:N and a complete authorized producer input scope. Never computes on a miss. Source replacement, stale/unknown evidence and hidden inputs are refused.")
            .q_str("sourceId", "Reuse inferenceSource.sourceId with the exact commit for a continuation or a matching frame/tree source.")
            .q_enum("kind", &["class", "objectProperty", "dataProperty", "annotationProperty", "concept"], "The hierarchy (`class` by default).")
            .q_str("iri", "The node whose children to list; the roots when absent.")
            .q_bool("ancestors", "Also list the ancestors of `iri`.")
            .q_str("scheme", "Keep the concepts of this scheme, and start the roots at its top concepts.")
            .q_bool("deprecated", "List deprecated children (true by default, after the others).")
            .q_str("lang", "The caller's languages for labels, comma separated and most preferred first. `Accept-Language` is read when it is absent.")
            .q_int("limit", "The most children listed, from 1 to 1,000 (100 by default).")
            .q_int("offset", "The asserted children skipped. Materialized hierarchy pages use after instead and refuse nonzero offset.")
            .q_str("after", "Exclusive canonical IRI key from nextAfter for a materialized hierarchy. Requires sourceId and the exact commit.")
            .ok_inline("The node, a page of its children or of the roots, and its ancestors when asked for.", obj_schema! {
                "dataset": string(),
                "commit": int(),
                "graphs": strings(),
                "kind": string(),
                "node": or_null(node.clone()),
                "children": array(node.clone()),
                "total": int(),
                "offset": int(),
                "limit": int(),
                "next": nullable("integer"),
                "nextAfter": nullable("string"),
                "hierarchyBasis": str_const("directEquivalenceGroups"),
                "inferenceSource": sref("OntologyMaterializationSource"),
                "order": string_enum(&["label", "iri"]) => "`iri` for a node with more than 20,000 children, which are listed in IRI order.",
                "roots": string_enum(&["ontology", "scheme", "computed"]) => "Where the roots came from, for a list of roots.",
                "deprecatedRoots": int() => "The deprecated roots `deprecated=false` left out.",
                "ancestors": obj_schema! {
                    "nodes": array(node),
                    "edges": array(strings()) => "`[child, parent]` IRI pairs.",
                    "truncated": boolean(),
                },
            })
            .errors(&[400, 403, 404, 408, 409, 507]);

        GET "/$/ontology/{ds}/term" => "ontologyTerm", "Describe one entity"
            .requery("imports", fetching_imports(), fetching_imports_doc)
            .doc("What the graphs read say about one entity, read from the store's indexes without reading the whole ontology: its triples with a named or literal object and the annotations their reifications give (`statements`), the axioms the triples about it map to by the OWL 2 reverse mapping (`axioms`), the axioms of other entities that hold it inside a class expression (`mentions`), the statements of named subjects that point at it by predicate (`incoming`), the statements that use it as their predicate (`usage`), and the label, short form and kinds of every IRI the answer uses (`names`). `format` downloads the triples about the entity, its blank nodes and the reifications of its annotated triples in Turtle, N-Triples, RDF/XML or JSON-LD, or its axioms in functional-style syntax, as an attachment. The caller sees only the graphs and triples their grants allow. With inferences=true only JSON is supported, the answer carries a strict materialization source and every statement/axiom retains its graph provenance.")
            .param("at")
            .param("timeout")
            .q_bool("inferences", "Strict fresh recorded materialization browsing. Requires an exact at=commit:N and a complete authorized producer input scope. Never computes on a miss. Source replacement, stale/unknown evidence and hidden inputs are refused.")
            .q_str("sourceId", "Reuse inferenceSource.sourceId with the exact commit for a continuation or a matching frame/tree source.")
            .q_str("iri", "The entity.")
            .q_int("mentions", "The most axioms of other entities listed, from 0 to 2,000 (200 by default).")
            .q_int("incoming", "The subjects listed per incoming predicate, from 0 to 200 (20 by default).")
            .q_str("lang", "The caller's languages for labels, comma separated and most preferred first. `Accept-Language` is read when it is absent.")
            .q_enum("format", &["json", "ttl", "nt", "rdfxml", "jsonld", "ofn"], "`json` (the default), or a download format.")
            .resp("200", "The entity's description, or a download.", Some(media_content([
                ("application/json", obj_schema! {
                    "inferenceSource": sref("OntologyMaterializationSource"),
                    "dataset": string(),
                    "commit": int(),
                    "graphs": strings(),
                    "iri": string(),
                    "label": nullable("string"),
                    "labelLang": nullable("string"),
                    "shortForm": nullable("string"),
                    "kinds": strings(),
                    "deprecated": boolean(),
                    "types": strings(),
                    "ontologies": array(obj_schema! { "graph": string(), "ontology": nullable("string") }),
                    "statements": array(obj_schema! {
                        "property": string(),
                        "value": any() => "An IRI as a string, or a literal as `{\"@value\", \"@language\"?, \"@type\"?}`.",
                        "graph": string(),
                        "annotations": array(obj_schema! { "property": string(), "value": any() }),
                    }),
                    "statementsTruncated": boolean(),
                    "xlLabels": array(obj_schema! {
                        "property": string(),
                        "value": any() => "A literal as `{\"@value\", \"@language\"?, \"@type\"?}`.",
                        "graph": string(),
                    }) => "The literal forms of the entity's SKOS-XL labels, with the label property and the graph.",
                    "axioms": array(any_obj().desc("An axiom with `type`, `ofn`, `axiom` (its JSON form) and `graph`.")),
                    "mentions": obj_schema! { "axioms": array(any_obj()), "total": int(), "truncated": boolean() },
                    "incoming": array(incoming.clone()),
                    "usage": or_null(incoming),
                    "names": map_of(obj_schema! { ..name_props }),
                }),
                ("text/turtle", string()),
                ("application/n-triples", string()),
                ("application/rdf+xml", string()),
                ("application/ld+json", any_obj()),
                ("text/owl-functional", string()),
            ])))
            .errors(&[400, 403, 404, 408, 409, 507]);
    }}

    routes! { p, tag = "Ontology", see = "ontology" => {
        POST "/$/ontology/{ds}/axioms" => "editOntology", "Add and remove axioms"
            .pipe(write_params)
            .doc("Adds and removes axioms, each in its JSON form or in functional-style syntax with the dataset's prefixes, as one commit. The ontology is read from the head under the writer lock. For a non-merge edit, the summary tag in `If-Match` also pins import targets. A removed axiom takes its triples with it, except those another axiom or triple still uses, and removing an axiom the ontology does not hold is not an error. An added axiom goes to `target` (the first graph read by default) with the declarations of the entities it uses that the ontology lacks, unless `declare` is false. An axiom the forward mapping cannot write is `400` with code `invalid-axiom`.")
            .param("ifMatch")
            .json_inline_body(true, "The axioms.", closed_schema! {
                ..sel_props.clone(),
                "add": array(axiom_in.clone()),
                "remove": array(axiom_in),
                "refactor": closed_schema! {
                    *"op": string_enum(&["rename","merge","deprecate","delete","move"]),
                    "iri":string(), "replacement":string(), "target":string(), "axioms":array(any()),
                } => "Preview a graph-scoped refactor with dryRun and commit it with If-Match. Move takes a target and axioms. Delete takes an IRI and refuses references. Other operations take an IRI and a replacement.",
                "declare": boolean(),
                "target": string() => "The graph that takes the added axioms.",
                "message": string(),
                "ifHead": int0() => "Base commit sequence for concurrent axiom-level merge when `merge` is true.",
                "merge": boolean() => "When true, plan a concurrent axiom-level rebase from `ifHead` (or `If-Match`) onto the published head, verify that the opened head still matches under the writer lock, and commit non-conflicting edits (`merged: true`) or return `409` (`coedit-conflict`) if the same axiom or entity was concurrently modified or removed.",
                "entity": string() => "Optional entity IRI being co-edited, used to scope conflict reports and broadcast delta events.",
            })
            .ok_inline("What the edit did, with the receipt when asked for.", obj_schema! {
                "commit":int(),
                "added": int(),
                "present": int(),
                "removed": int(),
                "absent": strings(),
                "declared": strings(),
                "addedAxioms": edited.clone(),
                "removedAxioms": edited.clone(),
                "axiomsTruncated": boolean() => "Whether `addedAxioms` or `removedAxioms` was cut at 10,000.",
                "inserted": int(),
                "deleted": int(),
                "kept": int(),
                "committed": boolean(),
                "merged": boolean() => "Whether a concurrent commit was merged under `merge: true`.",
                "baseCommit": int() => "Base commit sequence used for concurrent merge.",
                "remoteAdded": array(remote_axiom.clone()),
                "remoteRemoved": array(remote_axiom.clone()),
                "remoteTruncated": boolean() => "Whether `remoteAdded` or `remoteRemoved` was capped.",
            })
            .json_inline("409", "Concurrent merge conflict (`coedit-conflict`), moved head (`head-moved`) or unavailable merge base (`merge-base-unavailable`).", obj_schema! {
                *"error": string(),
                *"code": string(),
                "baseCommit": int(),
                "headCommit": int(),
                "conflicts": array(obj_schema! {
                    *"kind": string_enum(&["axiom-removed-remotely", "axiom-modified-remotely", "entity-removed-remotely"]),
                    *"message": string(),
                    "axiom": any(),
                    "ofn": string(),
                }),
                "remoteAdded": array(remote_axiom.clone()),
                "remoteRemoved": array(remote_axiom),
                "remoteTruncated": boolean(),
            })
            .errors(&[400, 403, 404, 408, 412, 422, 507]);

        GET "/$/ontology/{ds}/imports" => "getOntologyImportMap", "The import map"
            .pipe(read)
            .doc("The dataset's import map, which sends an import IRI to a graph of the dataset before a read looks for the graph the IRI names. Every branch shares it. A caller with `admin` sees every entry, and another caller sees the entries whose graph holds triples it can read. The entity tag is the map's revision.")
            .ok_inline("The map.", import_map.clone())
            .errors(&[404]);

        PATCH "/$/ontology/{ds}/imports" => "patchOntologyImportMap", "Change the import map"
            .doc("Sets and removes entries of the import map. A graph given as a string makes a manual entry, and an entry object, such as one that an `import-map-unwritten` answer lists, is kept as given. The map holds at most 4,096 entries, and each IRI and graph is at most 4 KiB. The `If-Match` header must name the map's revision. Without it, or with `*`, the change is `428`, and a stale revision is `412`.")
            .header_req("If-Match", string(), "The map's revision that the change starts from, as `GET` gives it. `*` is refused.")
            .json_inline_body(true, "The change.", closed_schema! {
                "set": map_of(one_of([
                    string().desc("The graph, for a manual entry."),
                    set_entry,
                ])) => "Import IRI to graph or entry.",
                "remove": strings(),
            })
            .ok_inline("The map after the change.", import_map)
            .errors(&[400, 403, 404, 412, 428]);
    }}

    routes! { p, tag = "Ontology", see = "automatic-classification" => {
        GET "/$/ontology/{ds}/auto" => "getAutoClassification", "The automatic classification"
            .pipe(read)
            .doc("The dataset's automatic classification and the checkpoint of the latest successful run of its definition. A caller who does not read every graph sees neither the payload nor the checkpoint.")
            .ok("The setting.", "AutoClassifyStatus")
            .errors(&[404]);

        PUT "/$/ontology/{ds}/auto" => "setAutoClassification", "Set the automatic classification"
            .doc("Turns the automatic classification on or off. While it is on, the server's worker submits a run of the named `classify` definition once the head has not changed for the debounce, or the maximum delay after the classified commit went stale while writes continue. A definition that is not an enabled `classify` definition, or whose submitters leave out the built-in worker, is `409`.")
            .json_req("AutoClassifyRequest")
            .ok("The setting.", "AutoClassifyStatus")
            .errors(&[400, 403, 404, 409]);

        DELETE "/$/ontology/{ds}/auto" => "clearAutoClassification", "Turn the automatic classification off"
            .ok("The setting.", "AutoClassifyStatus")
            .errors(&[403, 404]);
    }}

    routes! { p, tag = "Ontology", see = "ontology" => {
        POST "/$/ontology/{ds}/imports/catalog" => "loadOntologyImportCatalog", "Load an XML catalog"
            .doc("Loads an OASIS XML catalog and the files it names in one commit on the branch, and writes its entries to the import map with source `catalog`. Each `uri` entry maps its `name` to a graph. A relative `uri` whose file is a part of the body replaces the graph named by `name`, and an absolute `uri` maps the name to that graph. Other entries, entries under an `xml:base` and missing files are listed in `skipped`. A document type or entity declaration is refused, and nothing outside the body is read. The catalog is at most 1 MiB with 1,000 entries.")
            .param("ifMatch")
            .body(true, "The `catalog` part, and one part per file, named by the path the catalog gives.", media_content([(
                "multipart/form-data",
                obj_schema! {
                    *"catalog": string().extra("contentMediaType", "application/xml"),
                }
                .extra("additionalProperties", string().extra("contentMediaType", "application/octet-stream")),
            )]))
            .ok_inline("What the upload loaded and mapped, with the receipt when asked for.", obj_schema! {
                "loaded": array(obj_schema! { "graph": string(), "file": string(), "triples": int() }),
                "entries": array(import_entry.clone()),
                "skipped": array(obj_schema! { "entry": string(), "reason": string() }),
                "changed": boolean(),
                "revision": string(),
            })
            .pipe(write_params)
            .errors(&[400, 403, 404, 412, 415]);

        POST "/$/ontology/{ds}/imports/fetch" => "fetchOntologyImport", "Fetch an import into a graph"
            .doc("Fetches an import's document through the server's outbound policy and makes the graph hold it in one commit on the branch, then records the map entry with source `fetch`, the location, the branch and commit, the ETag, the SHA-256 digest and the time. The location defaults to the entry's and then to the IRI, and must be http or https. The graph defaults to the entry's and then to the IRI. A refresh is the same request, and a document without blank nodes that equals the graph makes no commit. A refused destination is `403`, a document that does not parse is `422`, a spent outbound byte budget is `507`, a spent outbound time budget is `504` (`outbound-time-budget`) and a cancelled request is `503`.")
            .param("ifMatch")
            .json_inline_body(true, "The import.", closed_schema! {
                *"iri": string(),
                "location": string(),
                "graph": string(),
            })
            .ok_inline("The entry written, with the receipt when asked for.", obj_schema! {
                "entry": import_entry,
                "triples": int(),
                "changed": boolean(),
                "revision": string(),
            })
            .pipe(write_params)
            .errors(&[400, 403, 404, 408, 412, 422, 503, 504, 507]);

        POST "/$/ontology/{ds}/patterns/preview" => "previewOntologyPatterns", "Preview axioms generated from a table"
            .pipe(read)
            .doc("Evaluates CSV or TSV spreadsheet rows against a ROBOT-template or DOSDP/Cellfie-style parameterized axiom pattern specification using the ontology's vocabulary and prefixes, without modifying the dataset. Returns deduplicated generated axioms (bounded by `limit`, default 200, max 2,000), counts of new and existing axioms matching the store, auto-declarations that `declare=true` would add, estimated RDF triples, and per-row diagnostics. The response carries the pattern preview entity tag (encoding the head commit, import-target digest, and dataset prefix binding digest) and commit headers for `If-Match` on apply.")
            .param("at")
            .param("timeout")
            .json_inline_body(true, "The table, pattern specification, and preview options.", closed_schema! {
                ..sel_props.clone(),
                *"table": pattern_table.clone(),
                *"spec": pattern_spec.clone(),
                "declare": boolean() => "Whether missing entity declarations would be added on apply (true by default).",
                "target": string() => "The graph that would take the added axioms.",
                "limit": int_range(1, 2000) => "The most generated axioms listed in `axioms` (200 by default).",
            })
            .json_inline_h("200", "The preview of generated axioms, diff summary, and row diagnostics.", obj_schema! {
                "dataset": string(),
                "commit": int(),
                "graphs": strings(),
                "target": string(),
                "delimiter": string_enum(&["csv", "tsv"]),
                "headers": strings(),
                "valid": boolean(),
                "rowsProcessed": int(),
                "rowsSkipped": int(),
                "rowsWithErrors": int(),
                "generated": int(),
                "newAxioms": int(),
                "existingAxioms": int(),
                "autoDeclarations": array(obj_schema! { "iri": string(), "kind": string() }),
                "estimatedTriples": int(),
                "axioms": array(obj_schema! {
                    "type": string(),
                    "ofn": string(),
                    "manchester": nullable("string"),
                    "axiom": any_obj(),
                    "rows": array(int()),
                    "status": string_enum(&["new", "existing"]),
                }),
                "axiomsTruncated": boolean(),
                "diagnostics": array(pattern_diag),
                "diagnosticsTruncated": boolean(),
            }, preview_headers)
            .errors(&[400, 403, 404, 408, 413, 507]);

        POST "/$/ontology/{ds}/patterns/apply" => "applyOntologyPatterns", "Generate and commit axioms from a table"
            .pipe(write_params)
            .doc("Evaluates CSV or TSV spreadsheet rows against a ROBOT-template or DOSDP/Cellfie-style parameterized axiom pattern specification under the writer lock and commits all generated axioms as one atomic ontology edit. Honors dataset write authorization, protected branches, target graph write grants, `If-Match` preconditions (including import-target and dataset prefix binding digest parity), `receipt=true`, and `dryRun=true` preview parity. With `onError: \"abort\"` (the default), any row diagnostic error refuses the commit with `422` (`pattern-errors`) and writes nothing; `onError: \"skip\"` discards erroneous rows atomically and commits the axioms from valid rows. Request-wide budget and structural specification errors refuse the commit under either policy.")
            .param("ifMatch")
            .json_inline_body(true, "The table, pattern specification, and commit options.", closed_schema! {
                ..sel_props,
                *"table": pattern_table,
                *"spec": pattern_spec,
                "declare": boolean(),
                "target": string() => "The graph that takes the added axioms.",
                "message": string(),
                "onError": string_enum(&["abort", "skip"]) => "Whether row errors refuse the commit (`abort`, the default) or skip erroneous rows (`skip`).",
            })
            .resp_h("200", "What the commit wrote with pattern counts and diagnostics, a receipt-bearing response when `receipt=true` or `Accept: application/x-sparkles+json`, or a dry-run report (JSON, or RDF Patch when `Accept` prefers `application/rdf-patch`, `text/rdf-patch`, or `application/rdf-patch+thrift`) when `dryRun=true`.", Some({
                let mut m = Map::new();
                m.insert("application/json".into(), props! { "schema": any_of([pattern_apply_ok.clone(), sref("DryRunReport")]) });
                m.insert("application/x-sparkles+json".into(), props! { "schema": all_of([sref("Receipt"), pattern_apply_ok]) });
                m.insert("application/rdf-patch".into(), text());
                m.insert("text/rdf-patch".into(), text());
                m.insert("application/rdf-patch+thrift".into(), binary());
                J::Object(m)
            }), apply_headers)
            .errors(&[400, 403, 404, 408, 413])
            .json_inline_h("412", "Precondition failed (`If-Match` did not match the current head, import-target digest, or dataset prefix binding digest), or a dry-run precondition failure report.", any_of([sref("DryRunReport"), sref("Error")]), dry_run_headers.clone())
            .json_inline_h("422", "Pattern evaluation errors (`pattern-errors`), write validation refusal, or a dry-run validation rejection report.", any_of([pattern_errors, sref("DryRunReport"), sref("Error")]), dry_run_headers.clone())
            .json_inline_h("507", "Projected RDF triple or payload budget refusal (`triple-limit`), storage limit refusal, or a dry-run storage refusal report.", any_of([sref("DryRunReport"), sref("Error")]), dry_run_headers);

        GET "/$/ontology/{ds}/coedit/presence" => "getOntologyCoeditPresence", "List active co-editors on an entity"
            .doc("Lists active co-editing sessions for one entity in a dataset, branch and graph. Requires read access to the dataset, branch and graph.")
            .param("ds")
            .q_req_str("entity", "The entity IRI.")
            .q_str("graph", "Optional named graph IRI (defaults to the default graph).")
            .ok_inline("Active co-editors and session TTL.", coedit_presence.clone())
            .errors(&[400, 403, 404]);

        POST "/$/ontology/{ds}/coedit/presence" => "updateOntologyCoeditPresence", "Join or refresh co-editing presence on an entity"
            .doc("Registers or refreshes an editor presence session on one entity and broadcasts the update to connected co-editing streams. Setting `mode: \"editing\"` requires write access to the dataset, branch and graph. Presence carries only viewing or editing mode and no axiom text.")
            .param("ds")
            .json_inline_body(true, "Presence heartbeat payload.", closed_schema! {
                *"entity": string(),
                *"sessionId": string(),
                "graph": nullable("string"),
                "displayName": string(),
                "mode": string_enum(&["viewing", "editing"]),
            })
            .ok_inline("Updated active co-editors list.", coedit_presence)
            .errors(&[400, 403, 404, 429]);

        DELETE "/$/ontology/{ds}/coedit/presence" => "leaveOntologyCoeditPresence", "Leave co-editing presence on an entity"
            .doc("Removes an active presence session owned by the caller (or any session as dataset admin) and broadcasts the departure.")
            .param("ds")
            .q_req_str("entity", "The entity IRI.")
            .q_req_str("sessionId", "The session identifier to remove.")
            .q_str("graph", "Optional named graph IRI.")
            .ok_inline("Whether the session was removed and the remaining editors.", obj_schema! {
                "removed": boolean(),
                "editors": array(coedit_editor),
            })
            .errors(&[400, 403, 404]);

        GET "/$/ontology/{ds}/coedit/stream" => "streamOntologyCoedit", "Stream live co-editing presence and entity deltas"
            .doc("Opens a Server-Sent Events stream (`text/event-stream`) delivering `presence`, `delta`, `resync` and `error` events for one entity in a dataset, branch and graph. Enforces read grants, masked delta recomputation under graph, triple and evidence restrictions, global and per-principal capacity limits, access revocation and clean shutdown drain.")
            .param("ds")
            .q_req_str("entity", "The entity IRI.")
            .q_str("graph", "Optional named graph IRI.")
            .q_str("sessionId", "Optional presence session identifier bound to this stream's lifetime.")
            .resp("200", "Server-Sent Events stream of co-editing events.", Some(media_content([("text/event-stream", string())])))
            .errors(&[400, 403, 404, 429]);

        DELETE "/$/ontology/{ds}/entity" => "removeOntologyEntity", "Remove an entity"
            .pipe(sel)
            .pipe(write_params)
            .doc("Removes an entity in one commit: its declarations, the axioms of the graphs read that mention it and the assertions about it that the store holds there. The ontology is read from the head under the writer lock. The answer is an edit's, and `removedAxioms` lists what the removal took. An IRI the ontology does not mention removes nothing and makes no commit.")
            .param("ifMatch")
            .q_str("iri", "The entity's IRI.")
            .q_str("message", "The commit message, as the `Sparkles-Commit-Message` header gives it.")
            .ok_inline("What the removal did, with the receipt when asked for.", obj_schema! {
                "removed": int(),
                "removedAxioms": edited,
                "axiomsTruncated": boolean(),
                "deleted": int(),
                "kept": int(),
                "committed": boolean(),
            })
            .errors(&[400, 403, 404, 408, 412, 422, 507]);
    }}
}

/// Editing forms generated from SHACL shapes (U02).
pub(super) fn forms(p: &mut Paths) {
    let term = any_obj().desc("A term in the SPARQL JSON results form: `{\"type\": \"uri\", \"value\": …}` or `{\"type\": \"literal\", \"value\": …, \"datatype\"?: …, \"xml:lang\"?: …}`. A blank node `{\"type\": \"bnode\", \"value\": label}` names a nested child: a stored one by the label the nested model gives it, or a new one that `nested` describes.");
    let field_changes = array(obj_schema! {
        *"field": string() => "The field's id, its path in SPARQL syntax.",
        "remove": array(term.clone()) => "Values to remove. A stored blank node of a field that declares `sh:node` also removes the child's visible quads when nothing else refers to it. A value with `readOnly` cannot be removed.",
        "add": array(term.clone()) => "Values to add. A blank node is a new child that `nested` describes. In a field with `addable: false`, each value takes the place of the value of `remove` at the same position, so `add` is no longer than `remove`. Such a value may equal another one that `remove` names, which moves it.",
        "list": array(term.clone()) => "For a list field, the members its `rdf:List` takes in order, replacing the stored list. `remove` and `add` stay empty.",
    });
    let change = closed_schema! {
        *"changes": field_changes.clone(),
        "focus": string() => "The IRI of the resource. Give either `focus` or `class`.",
        "class": string() => "The class of a new instance, whose IRI the server mints from the `forms` setting's `newIri`. The change also adds the instance's `rdf:type`.",
        "branch": string() => "The branch the form was opened on. A form opened on `main` saves where the dataset's `forms` setting says, which may be the caller's session branch.",
        "graph": string() => "Restrict checks and edits to this stored graph IRI or `default`. Requires the model's If-Match tag.",
        "shapes": string_enum(&["guard", "graphs", "drafted", "skos"]) => "The shapes the form was built from, when not the setting's. `skos` names the built-in SKOS shapes.",
        "expect": map_of(array(term.clone())) => "The values the form loaded, by field id, for every changed field, and for a list field the members of its list in order.",
        "nested": array(closed_schema! {
            *"node": term.clone(),
            *"field": string() => "The parent's field id.",
            "parent": term.clone(),
            "changes": field_changes,
            "expect": map_of(array(term)) => "For a stored child, the values the form loaded for every changed field.",
        }) => "Changes to nested blank-node children, committed atomically with `changes`. Each entry names its `node`, the `parent` it hangs from (absent for the root, else another entry's node) and the parent's `field`. A stored child must be a visible value of that field now, and every node between it and the root needs an entry.",
        "message": string() => "The commit message.",
    };

    routes! { p, tag = "Validation", see = "editing-forms" => {
        GET "/$/forms/{ds}" => "getForm", "The form of a resource"
            .doc("The fields that the property shapes of the node shapes targeting `focus` describe, laid out by `sh:group` and `sh:order` and labelled by `sh:name`, with the resource's values read under the caller's view, the widget of each field, the constraints the browser checks and the triples no property shape covers. Fields the caller's protections hide from reads are absent, and fields it cannot write are read-only with a `reason`. Reads follow the caller's query endpoint grants and writeability its update endpoint grants on the branch saves go to. A focus no shape targets answers `200` with no fields. With `class` instead of `focus`, the form is that of a new instance of the class, with the fields of the node shapes whose class targets select it and no values, and `focus` is `null`. `save` says where a save goes, and `guard` gives the write guard's mode.")
            .q_str("focus", "The IRI of the resource. Give either `focus` or `class`.")
            .q_str("class", "The class of a new instance.")
            .q_str("graph", "Read and edit one stored graph IRI or `default`, including nested nodes and lists.")
            .q_enum("shapes", &["guard", "graphs", "drafted", "skos"], "Where the shapes come from, when not the dataset's `forms` setting. `skos` names the built-in SKOS shapes of `GET /api/v1/tools/skos/shapes`, which only a request can choose.")
            .q_str("lang", "The language labels are picked in, then English, then untagged.")
            .q_bool("nested", "Also answer the blank-node children that fields declaring `sh:node` reach (`nestedNodes`) and the empty forms of new children (`templates`). A nested model past its allowances answers the flat form with `nested.refused`.")
            .params(&["branch", "at", "timeout"])
            .ok_inline("The form model.", obj_schema! {
                "dataGraph": string() => "The explicit graph selection, when requested.",
                *"formFormat": int().extra("enum", J::Array(vec![1.into()])),
                *"focus": nullable("string"),
                *"types": strings(),
                *"commit": int(),
                *"branch": string(),
                *"editable": boolean() => "The caller may save changes through this form.",
                *"shapes": any_obj() => "`{source, nodeShapes, missing?, unknownHints}`.",
                *"groups": array(any_obj().desc("`{iri, label, order}`.")),
                *"fields": array(any_obj().desc("`{id, path, inverse, editable, reason?, label, description?, group, order, widget, editor?, viewer?, constraints, sources, values, truncated?, addable?}`, where each value is `{term, graph, label?, readOnly?, reason?, items?}` and `items` lists the members of a list field's `rdf:List`. A value with `readOnly` cannot be changed, and its `reason` is `complex-path` when no single triple holds it on the field's path. `addable` is present only as `false`, for a path that ends at several places, where a new value only takes the place of a removed one. `truncated` says that the field has more values than it lists, and such a field is read-only. `constraints.list` holds a list field's lengths and member constraints, and `constraints.or` the options of `sh:or` or `sh:xone` over value shapes.")),
                "alternatives": array(obj_schema! {
                    *"kind": string_enum(&["or", "xone"]),
                    *"options": array(obj_schema! {
                        *"shape": string(),
                        "label": nullable("string"),
                        *"fields": array(obj_schema! {
                            *"id": string(),
                            *"common": boolean(),
                            *"widget": string(),
                            "label": nullable("string"),
                            *"constraints": any_object("The SHACL constraints for this option, including counts and datatype when present."),
                        }),
                    }),
                }) => "Node choices refer to the model's fields by id. Common fields also apply outside the choice.",
                *"other": array(any_obj().desc("`{predicate, values}`.")),
                *"graph": nullable("string") => "The target graph, or `null` for the default graph. A blank graph name starts with `_:` and is read-only.",
                *"closed": boolean(),
                *"save": any_obj() => "`{to, branch, exists, mainProtected}`: `to` is `main` or `branch`.",
                "guard": nullable("object") => "`{language, mode}` of the write guard.",
                "nestedNodes": array(any_obj()) => "With `nested=true`: `{id, term, anchors, …}` of each stored child, with the fields of a form model. Each anchor is `{parent, field, graph, inverse}`, where `parent` is `root` or another child's `id`.",
                "templates": array(any_obj()) => "With `nested=true`: `{node, …}`, the empty form of a new child under a field whose `constraints.node` is `node`.",
                "nested": any_obj() => "`{refused}`: why the nested model was refused, when it was.",
            })
            .errors(&[400, 403, 404, 408, 501]);

        GET "/$/skos/shapes" => "getSkosShapes", "The built-in SKOS shapes"
            .doc("The SHACL shapes that lay out the forms of concept schemes, concepts, collections, ordered collections and SKOS-XL labels and check the integrity conditions of the SKOS Reference: S9, S13, S14, S27, S37 and S46, with S51, S52 and S58 of SKOS-XL and the literal forms of SKOS-XL labels counted for S13 and S14. Each result's message names its condition. Forms read them with `shapes=skos`, and `POST /api/v1/datasets/{ds}/validation/shacl` and `PUT /api/v1/datasets/{ds}/settings/validation` take the text as shapes.")
            .see("skos-shapes")
            .resp("200", "The shapes.", Some(media_content([("text/turtle", string())])));

        POST "/$/forms/{ds}/check" => "checkForm", "Check a form's changes"
            .doc("Turns the changes, with those of nested children, into the quads one update deletes and inserts, runs it as a dry run and validates the nodes it touches at the state it would make against the form's shapes, whether or not the dataset has a guard. The answer is `200` with the write preview, the update, the fields another commit changed since the form loaded them (`conflicts`, which a save would refuse), and the validation results, each with the `field` it belongs to or `null`. A check of a session branch that does not exist yet previews its first commit on `main`'s head, which `main`'s protection does not refuse. A caller whose view hides part of the data gets no validation (`withheld`), as the validation routes refuse such callers. It needs write on the branch, through the update endpoint.")
            .hdr_str("If-Match", "The form model's branch UUID and head tag. Required with graph and optional otherwise. A stale tag returns 412.")
            .json_inline_body(true, "The changes.", change.clone())
            .ok_inline("The preview and the validation.", obj_schema! {
                *"branch": string(),
                *"preview": any_obj() => "The dry run, as a write preview answers it.",
                *"update": string(),
                *"conflicts": array(any_obj()) => "`{id, node?, now}` of each changed field whose stored values differ from `expect`, with the nested `node` it belongs to, and of each parent field a stored child no longer hangs from.",
                *"validation": any_obj() => "`{checked, withheld, timedOut, conforms, results}`.",
            })
            .errors(&[400, 403, 404, 408, 412]);

        POST "/$/forms/{ds}/save" => "saveForm", "Save a form's changes"
            .doc("Commits the changes, with those of nested children, as one update with the message, when the stored values of every changed field are still those `expect` names and every stored child still hangs from its parent, compared under the writer lock. Otherwise it answers `409` with code `form-conflict` and the fields with their stored values `now` and nested `node`. The write guard runs as for any write. A save of a form opened on `main` while the `forms` setting sends saves to a branch creates the caller's session branch from `main`'s head when it does not exist.")
            .hdr_str("If-Match", "The form model's branch UUID and head tag. Required with graph and optional otherwise. A stale tag returns 412.")
            .json_inline_body(true, "The changes.", change)
            .ok_inline("The commit receipt.", obj_schema! {
                *"committed": boolean(),
                *"commit": any_obj(),
                *"branch": string(),
                *"branchCreated": boolean(),
                "focus": string() => "The resource saved, which for a new instance is the IRI minted for it.",
                "dataset": string(),
                "datasetId": string(),
                "validation": any_obj(),
            })
            .errors(&[400, 403, 404, 408, 409, 412, 422, 507]);
    }}
}
