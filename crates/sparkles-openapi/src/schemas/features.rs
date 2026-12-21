//! Feature bodies described member by member: reasoning requests and diagnostics,
//! full-text hits, vector index answers, spatial conversion, RDFS on read and ShEx.

use super::*;

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    reasoning(put);
    entailments(put);
    search(put);
    rdfs(put);
    shex(put);
}

fn location_mapping() -> J {
    array(any_of([
        obj_schema! { *"name": string(), *"altName": string() },
        obj_schema! { *"prefix": string(), *"altPrefix": string() },
    ]))
}

fn reasoning(put: &mut dyn FnMut(&str, J)) {
    let graphs = || strings().desc("`default` or graph IRIs.");
    let imports = || string_enum(&["none", "dataset", "fetch"]);
    put_obj! { put, "ReasonRequest", "A reasoning run: the profile, its rules and extras, and the input graphs.", "input-graphs-and-imports" => {
        "profile": string().default_val("rdfs").examples(json!(["auto", "rdfs", "rdfs-simple", "owl-rl", "rules"])),
        "promotionCeiling": string().examples(json!(["rdfs-simple", "rdfs", "owl-rl", "unbounded"])) => "Maximum profile automatic routing may promote to.",
        "rules": string() => "The rules of the `rules` profile, in Jena's rule syntax.",
        "vocabularies": strings().examples(json!([["geosparql"]])) => "Built-in vocabularies added to the profile.",
        "geoDefaultGeometry": boolean(),
        "rerun": boolean() => "Re-run the recorded profile, rules, extras and input graphs.",
        "full": boolean() => "A full run instead of an incremental one.",
        "dataGraphs": graphs(),
        "ontologyGraphs": graphs(),
        "imports": imports(),
        "locationMapping": location_mapping(),
        "skipImports": strings() => "Import IRIs excluded before mapping, watching or fetching.",
        "maxImports": int_range(0, 1000).default_val(100) => "Maximum distinct imports to follow.",
        "ontPolicy": string() => "Inline Jena ontology document policy in RDF/XML or Turtle.",
        "refreshImports": boolean() => "Load again the imports that earlier runs fetched.",
        "threads": int1() => "Threads the run evaluates rules on, at most those of the server's reasoning pool.",
        "maxInferred": int1() => "The derived triples the run may produce before it fails, at most the server's `--reason-max-inferred`, which is also the default.",
    }};
    put_obj! { put, "AutoReasonRequest", "The dataset's own setting for automatic re-runs.", "reasoning-status-and-diagnostics" => {
        *"enabled": boolean(),
        "debounceSeconds": num().min(0),
        "maxDelaySeconds": num().min(0),
        "promotionCeiling": string().examples(json!(["rdfs-simple", "rdfs", "owl-rl", "unbounded"])) => "Maximum profile automatic scheduled reruns may promote to.",
    }};
    put_closed! { put, "ClassifyPayload", "The payload of a `classify` run. Every member is optional, and the defaults are those of an interactive classification.", "automatic-classification" => {
        "graph": one_of([string(), strings()]) => "The graph or graphs that hold the ontology, as `POST /$/ontology/{ds}/classify` names them: an IRI, `default` or `union`.",
        "imports": boolean() => "Whether the run follows `owl:imports`.",
        "mode": string_enum(&["lenient", "strict"]),
        "assertions": boolean() => "Whether the run also classifies the assertions the store holds.",
        "elOnly": boolean() => "Whether the run classifies the OWL 2 EL part only.",
        "expansion": string_enum(&["cautious", "eager"]),
        "threads": int_range(0, 1024),
    }};
    put_obj! { put, "ClassifyCheckpoint", "The checkpoint of a `classify` run, which its record keeps.", "automatic-classification" => {
        *"commit": int0() => "The commit that was classified.",
        "assertions": boolean() => "Whether the run classified the assertions the store holds.",
        *"elOnly": boolean(),
        *"complete": boolean() => "Whether no axiom was left out or used only in part.",
        *"consistency": string_enum(&["consistent", "inconsistent", "unknown"]),
        *"classes": int0(),
        *"unsatisfiable": int0(),
        *"retained": boolean() => "Whether the dataset kept the classification as its kept classification.",
        *"reused": boolean() => "Whether the dataset's kept classification of the same state answered.",
        "graph": string() => "The graph that holds the taxonomy, when the definition names one.",
    }};
    put_obj! { put, "AutoClassifyRequest", "The dataset's automatic classification. A disabled one takes no other member.", "automatic-classification" => {
        *"enabled": boolean(),
        "definition": string() => "The `classify` definition whose runs the worker submits, `classify` by default.",
        "payload": sref("ClassifyPayload"),
        "debounceSeconds": num().min(0).max(31_536_000),
        "maxDelaySeconds": num().min(0).max(31_536_000),
    }};
    put_obj! { put, "AutoClassifyStatus", "The dataset's automatic classification and the commit its latest run classified.", "automatic-classification" => {
        *"enabled": boolean(),
        "definition": string(),
        "payload": sref("ClassifyPayload"),
        "debounceSeconds": num(),
        "maxDelaySeconds": num(),
        "active": boolean() => "False on a read-only server, which runs no automatic classification.",
        "classified": sref("ClassifyCheckpoint"),
        "stale": boolean() => "Whether the head moved past the classified commit.",
    }};
    put_obj! { put, "QueryReasoningSetting", "The dataset's query-time reasoning setting: the mode of a query that names none, the profile and rules that derive on demand, the input graphs, the budget of a derivation and the policy for a stale materialization.", "automatic-choice" => {
        "queryReasoningFormat": int1(),
        "default": string_enum(&["auto", "demand", "materialized", "false"]),
        "profile": string_enum(&["auto", "rdfs", "rdfs-simple", "owl-rl", "owl-ql", "rules"]),
        "requestedProfile": string(),
        "rules": string() => "The Jena rule text of the profile `rules`.",
        "inputs": obj_schema! {
            "dataGraphs": graphs(),
            "ontologyGraphs": graphs(),
            "imports": imports(),
            "locationMapping": location_mapping(),
            "skipImports": strings(),
            "maxImports": int_range(0, 1000),
        } => "The input graphs, as a reasoning request names them.",
        "budget": obj_schema! { "maxDerived": int1(), "maxMillis": int1(), "maxUnion": int1() },
        "stale": string_enum(&["derive", "allow"]),
        "routing": one_of([
            obj_schema! {
                *"requestedProfile": string(),
                *"resolvedProfile": string(),
                *"routerVersion": int1(),
                *"routeReasons": strings(),
                *"sourceCommit": int(),
                *"accessScope": string_enum(&["all", "restricted"]),
                *"programDigest": string(),
                "outsideRlAxioms": int0(),
            },
            obj_schema! { *"error": string() },
        ]) => "The live routing decision or its error for an automatic profile. Only responses include this field.",
        "tables": any_object("The process-wide cache of derived tables, for callers with the metrics permission (responses only)."),
    }};
    put_obj! { put, "DiagnosticsReport", "OWL 2 RL inconsistency checks and their findings.", "reasoning-status-and-diagnostics" => {
        *"diagnosticsFormat": const_val(1),
        *"dataset": string(),
        *"commit": int() => "The commit checked.",
        *"computedAt": string(),
        *"scope": obj_schema! {
            *"graph": string_enum(&["default", "graphs"]),
            "graphs": strings(),
            *"inferences": obj_schema! {
                *"included": boolean(),
                "profile": string(),
                "stale": nullable("boolean"),
                "commitsSince": nullable("integer"),
            },
            *"closure": string_enum(&["subclass", "none"]),
        },
        *"status": string_enum(&["violations-found", "none-found", "incomplete"]),
        *"note": string() => "The report never claims consistency.",
        *"checks": array(obj_schema! {
            *"id": string(),
            *"rules": strings(),
            *"severity": string_enum(&["inconsistency", "warning"]),
            *"status": string_enum(&["violations", "none", "truncated", "timeout", "error"]),
            *"findings": int(),
            *"millis": int(),
            "error": string(),
        }),
        *"findings": sref_array("DiagnosticFinding"),
        "justificationsComplete": boolean(),
        "justificationChecks": int(),
    }};
    let triple =
        || obj_schema! { *"s": sref("RdfTerm"), *"p": sref("RdfTerm"), *"o": sref("RdfTerm") };
    put_obj! { put, "InferenceExplainRequest", "The triple to explain and the limits of the search.", "explanations" => {
        *"triple": triple(),
        "mode": string_enum(&["why", "whyNot"]),
        "source": string_enum(&["materialized", "demand"]),
        "profile": string(),
        "maxMissing": int_range(1, 4),
        "maxHypotheses": int_range(1, 100),
        "maxTrees": int_range(1, 10),
        "maxDepth": int_range(1, 64),
        "timeout": num().excl_min(0) => "Seconds, 10 by default, capped at `--max-timeout`.",
    }};
    put_obj! { put, "DerivationRead" => {
        *"commit": int(),
        *"source": string_enum(&["materialized", "rdfsOnRead", "demand"]),
        "readAtHead": boolean(),
    }};
    put_obj! { put, "Derivation", "A node of a derivation tree.", "explanations" => {
        *"id": int(),
        *"triple": triple(),
        *"kind": string_enum(&["asserted", "axiom", "derived", "ref", "unexplained"]),
        "bindings": map_of(sref("RdfTerm")),
        "builtins": array(obj_schema! { *"call": string(), *"holds": const_val(true) }),
        "generalized": boolean(),
        "read": sref("DerivationRead"),
        "missing": boolean(),
        *"depth": int(),
        "graph": string() => "For an asserted node, `default` or the IRI of the graph that holds the triple. Absent for a triple of an RDFS-on-read schema given as a document.",
        "rule": obj_schema! { *"name": string(), *"profile": string(), "owl2rl": string() },
        "premises": sref_array("Derivation"),
        "shared": boolean() => "The node repeats one given earlier with the same id, without its premises.",
    }};
    put_obj! { put, "ExplainBlocker" => {
        *"call": string(),
        "fact": triple(),
    }};
    put_obj! { put, "ExplainCandidate" => {
        *"name": string(),
        "line": int(),
        *"unifier": map_of(sref("RdfTerm")),
        "blockedBy": sref_array("ExplainBlocker"),
    }};
    put_obj! { put, "ExplainHypothesis" => {
        *"missing": array(triple()),
        *"placeholders": strings(),
        *"tree": sref("Derivation"),
        "inconsistent": nullable("boolean"),
        "consistencyComplete": boolean(),
    }};
    put_obj! { put, "Explanation", "Derivation trees of a triple, from facts the caller reads.", "explanations" => {
        *"mode": string_enum(&["why", "whyNot"]),
        *"entailed": boolean(),
        *"commit": int() => "The commit the search read.",
        "trees": sref_array("Derivation"),
        "more": boolean(),
        "source": string_enum(&["materialized", "rdfsOnRead", "demand"]),
        "partial": boolean(),
        "reason": string(),
        "complete": boolean(),
        "rules": sref_array("ExplainCandidate"),
        "hypotheses": sref_array("ExplainHypothesis"),
        "readAtHead": boolean(),
        "stale": nullable("boolean"),
        "commitsSince": int(),
        "staleReason": string(),
    }};
}

/// Shared explicit-program and bounded-analysis request members.
pub(super) fn analysis_properties() -> J {
    props! {
        "profile": string() => "The same profile for both states. Omit the program to use the dataset's recorded program. Without a record, an explicit program is required; empty rules select asserted-only analysis.",
        "rules": string(),
        "inputs": sref("AnalysisInputs"),
        "vocabularies": strings(),
        "geoDefaultGeometry": boolean(),
        "timeout": num().excl_min(0) => "Seconds. Capped at the server timeout.",
        "maxMemory": int1() => "Bytes for retained states and the analysis, capped at the server budget.",
        "maxInferred": int1(),
        "threads": int1() => "Library callers may choose parallelism. HTTP uses the server reasoning pool.",
    }
}

fn entailments(put: &mut dyn FnMut(&str, J)) {
    let evidence_map = || map_of(any_of([sref("RdfTerm"), sref_array("RdfTerm")]));
    put_obj! { put, "AnalysisInputs" => {
        "dataGraphs": strings().default_val(json!(["default"])),
        "ontologyGraphs": strings(),
        "imports": string_enum(&["none", "dataset", "fetch"]),
        "locationMapping": location_mapping(),
    }};
    put_obj! { put, "DiagnosticFinding" => {
        *"check": string(),
        *"rule": string(),
        *"severity": string_enum(&["inconsistency", "warning"]),
        *"focus": sref("RdfTerm"),
        *"evidence": evidence_map(),
        *"basis": string_enum(&["asserted", "uses-inferences"]),
        *"message": string(),
        "justification": any_or_null(sref("Justification")),
        "justificationComplete": boolean(),
    }};
    put(
        "RdfTripleTerms",
        type_schema("array")
            .extra(
                "prefixItems",
                json!([sref("RdfTerm"), sref("RdfTerm"), sref("RdfTerm")]),
            )
            .min_items(3)
            .max_items(3),
    );
    put_obj! { put, "SupportFact" => {
        *"triple": sref("RdfTripleTerms"),
        *"graph": any_of([const_val("default"), sref("RdfTerm")]),
        *"role": string_enum(&["schema", "assertion"]),
    }};
    put_obj! { put, "Justification" => { *"facts": sref_array("SupportFact") }};
    put_obj! { put, "JustifiedTarget" => {
        *"class": nullable("string"),
        *"finding": any_or_null(sref("DiagnosticFinding")),
        *"holds": boolean(),
        *"complete": boolean(),
        *"justifications": sref_array("Justification"),
    }};
    put_obj! { put, "JustificationReport", "Subset-minimal asserted supports. A negative result is conclusive only when complete is true.", "explanations" => {
        *"justificationFormat": const_val(1),
        *"commit": int(),
        *"checks": int(),
        *"complete": boolean(),
        *"results": sref_array("JustifiedTarget"),
    }};
    put(
        "JustifyRequest",
        obj_schema! {
            ..analysis_properties(),
            "at": string(),
            "class": string(),
            "classes": const_val("all"),
            "finding": obj_schema! {
                *"check": string(),
                "rule": string(),
                *"focus": sref("RdfTerm"),
                *"evidence": evidence_map(),
            },
            "maxChecks": int_range(1, 100_000).default_val(500),
            "maxJustifications": int_range(1, 100).default_val(5),
        }
        .extra(
            "oneOf",
            json!([{ "required": ["finding"] }, { "required": ["class"] }, { "required": ["classes"] }]),
        )
        .doc("Exactly one finding, class IRI or classes=all target, with one bounded analysis program.", "explanations"),
    );
    let state = obj_schema! { *"selector": string(), *"commit": int() };
    let counts = obj_schema! { *"added": int(), *"removed": int() };
    put_obj! { put, "EntailmentDiff", "Complete entailment counts over two retained states under the same program, with bounded samples and new inconsistency findings.", "explanations" => {
        *"entailmentDiffFormat": const_val(1),
        *"from": state.clone(),
        *"to": state,
        *"added": int(),
        *"removed": int(),
        *"byPredicate": map_of(counts.clone()),
        *"byClass": map_of(counts),
        *"sample": obj_schema! { *"added": sref_array("RdfTripleTerms"), *"removed": sref_array("RdfTripleTerms") },
        *"sampleTruncated": boolean(),
        *"newFindings": sref_array("DiagnosticFinding"),
        *"findingsComplete": boolean(),
        *"warnings": strings(),
    }};
}

fn search(put: &mut dyn FnMut(&str, J)) {
    put_obj! { put, "TextHits", "Full-text search hits, best first.", "full-text-search" => {
        *"dataset": string(),
        *"commit": int(),
        *"limited": boolean() => "As many hits as the limit.",
        *"hits": array(obj_schema! {
            *"s": sref("RdfTerm"),
            *"score": nullable("number"),
            *"literal": sref("RdfTerm") => "The literal, or with highlighting its fragments.",
            "snippet": string() => "With highlighting: the fragments as HTML, escaped, with the matches in `<mark>`.",
            "g": sref("RdfTerm"),
            "p": sref("RdfTerm"),
        }),
    }};
    put_obj! { put, "VectorIndexCreated", "The index as created, and the task that builds it.", "vector-indexes" => {
        *"index": sref("VectorIndexStatus"),
        *"task": sref("Task"),
    }};
    put_obj! { put, "RecallReport", "Recall@k of the graph search against the exact search.", "vector-indexes" => {
        *"k": int(),
        *"samples": int(),
        *"ef": int() => "The graph search's width.",
        *"recall": nullable("number").min(0).max(1) => "Recall@k against the exact search, `null` when the index has no vector to sample.",
        *"hnswMs": num() => "Mean milliseconds per search through the graph.",
        *"exactMs": num() => "Mean milliseconds per exact search.",
    }};
    put_obj! { put, "GeoConvertRequest", "Geometry literals to convert to GeoJSON.", "hulls-aggregates-jena-filter-functions-utm-and-conversion" => {
        *"literals": array(obj_schema! {
            *"value": string() => "The lexical form.",
            *"datatype": string().examples(json!(["http://www.opengis.net/ont/geosparql#wktLiteral"])),
        }).max_items(10_000),
    }};
    put_obj! { put, "GeoConvertResult", "One result per literal, in order: its geometry, or why it has none.", "hulls-aggregates-jena-filter-functions-utm-and-conversion" => {
        *"results": array(one_of([
            closed_schema! { *"geometry": any_object("A GeoJSON geometry in CRS84.") },
            closed_schema! { *"error": string() },
        ])),
    }};
}

fn rdfs(put: &mut dyn FnMut(&str, J)) {
    put(
        "RdfsStatus",
        any_of([
            closed_schema! { *"enabled": const_val(false) },
            obj_schema! {
                *"enabled": const_val(true),
                *"source": string_enum(&["upload", "graph"]),
                "graph": string() => "`source: graph`: the schema graph, or `default`.",
                *"schema": obj_schema! {
                    *"classesWithSuperclasses": int(),
                    *"propertiesWithSuperproperties": int(),
                    *"propertiesWithDomains": int(),
                    *"propertiesWithRanges": int(),
                    *"skipped": int() => "Schema triples with a blank node or a literal, which are left out.",
                },
                "warnings": strings(),
            },
        ])
        .doc("The dataset's RDFS-on-read setting and the schema it gives at the head, or `{enabled: false}`.", "rdfs-on-read"),
    );
    put_obj! { put, "RdfsRequest", "The graph that holds the schema. A schema document in an RDF syntax is sent with its own media type instead.", "rdfs-on-read" => {
        *"graph": string() => "A graph IRI, or `default`.",
    }};
}

fn shex(put: &mut dyn FnMut(&str, J)) {
    put_closed! { put, "ShexRequest", "The JSON envelope of a ShEx validation: the schema and everything that goes with it.", "shex-validation" => {
        *"schema": string() => "The schema text.",
        "schemaFormat": string_enum(&["shexc", "shexj", "shexr"]),
        "map": types_of(&["string", "array", "object"]) => "A compact shape map, or a JSON one.",
        "externs": string() => "Definitions of the schema's EXTERNAL shapes.",
        "imports": map_of(string()) => "Bodies of imported schemas, by IRI.",
        "base": string(),
    }};
    let term = || sref("RdfTerm");
    let value = |kinds: &[&str]| {
        obj_schema! { *"kind": string_enum(kinds), *"value": term(), *"constraint": string() }
    };
    let failure = any_of([
        value(&["nodeKind", "datatype", "facet", "valueSet"]),
        obj_schema! { *"kind": const_val("cardinality"), *"predicate": string(), *"inverse": boolean(), *"min": int(), *"max": nullable("integer"), *"count": int() },
        obj_schema! { *"kind": string_enum(&["closed", "extra"]), *"predicate": string(), *"value": term() },
        obj_schema! { *"kind": const_val("noMatch"), *"detail": string() },
        obj_schema! { *"kind": const_val("reference"), *"shape": string(), *"value": term() },
        obj_schema! { *"kind": string_enum(&["not", "external"]), *"shape": string() },
        obj_schema! { *"kind": const_val("semAct"), *"extension": string(), *"message": string() },
    ]);
    let appinfo = obj_schema! {
        *"failures": array(failure) => "Up to 8 failures.",
        "prints": strings(),
    };
    let status = || string_enum(&["conformant", "nonconformant"]);
    put_obj! { put, "ShexReport", "A ShEx validation result, in shape-map order.", "shex-validation" => {
        *"conforms": boolean() => "Every association conforms.",
        *"counts": obj_schema! { *"conformant": int(), *"nonconformant": int() },
        *"results": array(obj_schema! {
            *"node": term(),
            *"shape": any_of([term(), closed_schema! { *"type": const_val("start") }]),
            *"status": status(),
            "reason": string() => "The first failure, in one line.",
            "appinfo": appinfo.clone(),
        }),
        *"warnings": strings(),
        *"millis": int(),
        "stats": obj_schema! { *"pairs": int(), *"evaluations": int(), *"waves": array(int()) },
    }};
    put(
        "ShexResultMap",
        array(obj_schema! {
            *"node": string() => "In compact syntax.",
            *"shape": string() => "`<iri>`, `_:label` or `START`.",
            *"status": status(),
            "reason": string(),
            "appinfo": appinfo,
        })
        .doc(
            "The ShapeMap draft's JSON result map (`format=shapemap`).",
            "shex-validation",
        ),
    );
}
