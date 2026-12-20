//! Immutable classification identity, bounded reads and explicit frame projection.

use super::*;

pub(super) fn put_all(put: &mut impl FnMut(&str, J)) {
    let n = || int0();
    let null_ref = |name: &str| any_or_null(sref(name));
    put_obj! { put, "ClassificationName" => {
        *"iri": string(),
        *"label": nullable("string"),
        *"labelLang": nullable("string"),
    }};
    put_obj! { put, "ClassificationHierarchyNode" => {
        *"iri": string(),
        *"label": nullable("string"),
        *"labelLang": nullable("string"),
        *"equivalenceCount": n(),
        *"children": n(),
        *"parents": n(),
    }};
    put_obj! { put, "OntologyMaterializationSource" => {
        *"kind": str_const("materialization"),
        *"sourceId": string().pattern("^sha256:[a-f0-9]{64}$"),
        *"profile": string_enum(&["rdfs", "owl-rl"]),
        *"producerCommit": n(),
        *"commit": n(),
        *"boundStoreId": string(),
        *"familyId": string(),
        *"inputGraphs": strings().max_items(64),
        *"inputGraphCount": n(),
        *"inputGraphsTruncated": boolean(),
        *"warnings": strings().max_items(100),
        *"warningCount": n(),
        *"warningsTruncated": boolean(),
        *"complete": nullable("boolean").extra("enum", json!([null])),
        *"consistency": str_const("unknown"),
        *"justifications": str_const("unavailable"),
    }};
    put_obj! { put, "ClassificationParent" => {
        *"iri": string(),
        *"label": nullable("string"),
        *"labelLang": nullable("string"),
        *"equivalenceCount": n(),
    }};
    put(
        "ClassificationSourceRow",
        one_of([
            obj_schema! { *"kind": const_val("requestedGraph"), *"ordinal": n(), *"graph": string() },
            obj_schema! { *"kind": const_val("resolvedGraph"), *"ordinal": n(), *"graph": string(), *"requested": boolean() },
            obj_schema! { *"kind": const_val("import"), *"ordinal": n(), *"iri": string(), *"location": nullable("string"), *"graph": nullable("string") },
            obj_schema! { *"kind": const_val("warning"), *"ordinal": n(), *"message": string() },
        ]),
    );
    let structural_axiom = || any_object("An OWL axiom in the public structural JSON form.");
    put_obj! { put, "ClassificationExcluded" => {
        *"type": string(),
        *"ofn": string(),
        *"axiom": structural_axiom(),
        *"gap": one_of([
            obj_schema! { *"kind": const_val("omitted"), *"rule": string(), *"message": string() },
            obj_schema! { *"kind": const_val("partiallyUsed"), *"reason": string() },
        ]),
    }};
    let producer = obj_schema! {
        *"assertions": boolean(),
        *"elOnly": boolean(),
        *"partialRequested": boolean(),
        *"expansion": string_enum(&["cautious", "eager"]),
    };
    put_obj! { put, "ClassificationSourceIdentity" => {
        *"boundStoreId": string(),
        *"familyId": string(),
        *"commit": n(),
        *"inputFingerprint": string(),
        *"contentFingerprint": string(),
        *"producer": producer,
    }};
    put_obj! { put, "ClassificationResult" => {
        *"resultId": uuid(),
        *"classifiedCommit": n(),
        *"boundStoreId": string(),
        *"familyId": string(),
        *"inputFingerprint": string(),
        *"sourceFingerprint": string(),
        *"contentFingerprint": string(),
        *"imports": string_enum(&["dataset", "none"]),
        *"mode": string_enum(&["lenient", "strict"]),
        *"assertions": boolean(),
        *"elOnly": boolean(),
        *"partialRequested": boolean(),
        *"expansion": string_enum(&["cautious", "eager"]),
        *"sourceCounts": obj_schema! { *"requestedGraphs": n(), *"resolvedGraphs": n(), *"imports": n(), *"warnings": n() },
        *"capabilities": array(string_enum(&["namedClassDirectParents", "namedClassDirectChildren", "namedClassRoots", "namedClassEquivalents", "namedClassUnsatisfiability", "objectPropertyHierarchy", "dataPropertyHierarchy", "namedIndividualTypes"])),
        *"justifications": string_enum(&["unavailable", "partial"]),
        *"entailments": obj_schema! {
            *"objectProperties": string_enum(&["available", "unavailable", "tooLarge", "notRequested"]),
            *"dataProperties": string_enum(&["available", "unavailable", "tooLarge", "notRequested"]),
            *"individuals": string_enum(&["available", "unavailable", "tooLarge", "notRequested"]),
            *"propertyBasis": const_val("roleClosure"),
            *"objectPropertyCount": n(),
            *"dataPropertyCount": n(),
            *"individualCount": n(),
        },
    }};
    put_obj! { put, "ClassificationOutcome" => {
        *"tier": string_enum(&["el", "horn", "disjunctive"]),
        *"partial": boolean(),
        *"complete": boolean(),
        *"consistency": string_enum(&["consistent", "inconsistent", "unknown"]),
        *"excludedCount": n(),
        *"incompleteCount": n(),
        *"unmappedCount": n(),
    }};
    let parts = string_enum(&[
        "status",
        "roots",
        "parents",
        "children",
        "equivalents",
        "sources",
        "excluded",
        "objectRoots",
        "objectParents",
        "objectChildren",
        "objectEquivalents",
        "dataRoots",
        "dataParents",
        "dataChildren",
        "dataEquivalents",
        "typeRoots",
        "types",
        "members",
    ]);
    put_obj! { put, "KeptClassification" => {
        "justification": array(string()).max_items(256),
        "fetchedImports": array(string()),
        "fetchWarnings": array(string()),
        *"dataset": string(),
        *"commit": n(),
        *"status": string_enum(&["available", "running", "mismatch", "unavailable"]),
        *"reason": nullable("string"),
        *"result": null_ref("ClassificationResult"),
        *"outcome": null_ref("ClassificationOutcome"),
        *"entity": null_or_any(obj_schema! {
            *"iri": string(),
            *"present": boolean(),
            *"unsatisfiable": nullable("boolean"),
            *"incomplete": nullable("boolean"),
            "representative": nullable("string"),
            "equivalenceCount": nullable("integer"),
            "children": nullable("integer"),
            "parents": nullable("integer"),
        }),
        *"activity": null_or_any(obj_schema! { *"kind": string(), *"commit": n() }),
        *"page": null_or_any(obj_schema! {
            *"part": parts,
            *"about": nullable("string"),
            *"offset": n(),
            *"limit": int_range(1, 1000),
            *"total": n(),
            *"items": array(any_of([
                sref("ClassificationName"),
                sref("ClassificationParent"),
                sref("ClassificationHierarchyNode"),
                sref("ClassificationSourceRow"),
                sref("ClassificationExcluded"),
            ])).max_items(1000),
            *"nextOffset": nullable("integer").min(0),
        }),
        *"staleCommit": nullable("integer").min(0),
    }};
    let projected = |item: &str| {
        obj_schema! {
            *"total": n(),
            *"limit": int_range(1, 1000),
            *"truncated": boolean(),
            *"items": sref_array(item).max_items(1000),
        }
    };
    let num0 = || num().min(0);
    let import_entry = open_schema! { *"iri": string(), *"graph": nullable("string") };
    let excluded_entry = open_schema! {
        *"type": string(),
        *"ofn": string(),
        *"axiom": structural_axiom(),
        "rule": string(),
        "message": string(),
        "partial": string(),
    };
    let stats_obj = open_schema! {
        *"incremental": boolean(),
        *"added": n(),
        *"removed": n(),
        *"cleared": n(),
        *"contexts": n(),
        *"conclusions": n(),
        *"estimatedBytes": n(),
        *"threads": n(),
        *"indexMs": num0(),
        *"saturationMs": num0(),
        *"taxonomyMs": num0(),
        *"coverageMs": num0(),
        *"coverageOver": boolean(),
        *"coverageStopped": boolean(),
        *"unmapped": n(),
    };
    let node_entry = obj_schema! {
        *"node": n(),
        *"classes": strings(),
        *"parents": array(n()),
        *"parentClasses": strings(),
        *"children": n(),
    };
    let axiom_entry =
        obj_schema! { *"type": string(), *"ofn": string(), *"axiom": structural_axiom() };
    let written_obj = open_schema! {
        *"added": n(),
        *"present": n(),
        *"removed": n(),
        *"absent": strings(),
        *"declared": strings(),
        *"addedAxioms": array(axiom_entry.clone()),
        *"removedAxioms": array(axiom_entry),
        *"axiomsTruncated": boolean(),
        *"inserted": n(),
        *"deleted": n(),
        *"kept": n(),
        *"committed": boolean(),
    };
    let external = props! {
        "engine": string_enum(&["external"]),
        "consistent": boolean(),
        "axioms": strings(),
        "unsatisfiable": strings(),
        "commit": n(),
        "written": written_obj.clone(),
    };
    let mut required = vec!["engine", "consistent", "axioms", "unsatisfiable", "commit"];
    put(
        "OntologyExternalClassification",
        obj(&required, external.clone()),
    );
    required.extend(["dataset", "datasetId", "committed", "written"]);
    put(
        "OntologyExternalClassificationReceipt",
        obj(
            &required,
            props! {
                ..external,
                "dataset": string(),
                "datasetId": string(),
                "committed": boolean(),
                "commit": sref("Commit"),
                "validation": sref("ValidationSummary"),
            },
        ),
    );
    let classification_required = [
        "dataset",
        "commit",
        "mode",
        "graphs",
        "imports",
        "warnings",
        "consistent",
        "consistency",
        "complete",
        "completeForTaken",
        "partial",
        "tier",
        "incompleteCount",
        "incomplete",
        "reused",
        "classes",
        "nodeCount",
        "unsatisfiableCount",
        "unsatisfiable",
        "unmappedTriples",
        "unmappedTruncated",
        "excludedCount",
        "excluded",
        "stats",
        "classificationSource",
        "resultId",
    ];
    let classification_props = props! {
        "dataset": string(),
        "commit": n(),
        "mode": string_enum(&["lenient", "strict"]),
        "graphs": strings(),
        "imports": array(import_entry),
        "warnings": strings(),
        "consistent": boolean(),
        "consistency": string_enum(&["consistent", "inconsistent", "unknown"]),
        "complete": boolean() => "Whether the answer is complete for the whole ontology: false when an axiom is left out or used only in part, or the run stopped. The classes outside `incomplete` have their complete answer either way.",
        "completeForTaken": boolean() => "Whether the answer is complete for the axioms the run took, as a profile reasoner such as ELK reports it. False only for a partial answer.",
        "partial": boolean(),
        "tier": string_enum(&["el", "horn", "disjunctive"]),
        "incompleteCount": n(),
        "incomplete": strings(),
        "reused": boolean(),
        "classes": n(),
        "nodeCount": n(),
        "unsatisfiableCount": n(),
        "unsatisfiable": strings(),
        "unmappedTriples": array(obj_schema! { *"subject": string(), *"predicate": string(), *"object": string() })
            => "The first 100 triples of the input that map to no axiom, in the order the input gave them, as N-Triples terms. Each leaves the answer incomplete, and `stats.unmapped` counts them all. The OWL API calls such triples unparsed.",
        "unmappedTruncated": boolean() => "Whether `stats.unmapped` counts more triples than `unmappedTriples` lists.",
        "excludedCount": n(),
        "excluded": array(excluded_entry),
        "stats": stats_obj,
        "classificationSource": sref("ClassificationSourceIdentity"),
        "resultId": uuid(),
        "nodes": array(node_entry),
        "offset": n(),
        "next": n(),
        "class": obj_schema! {
            *"node": n(),
            *"classes": strings(),
            *"parents": array(n()),
            *"parentClasses": strings(),
            *"children": n(),
            *"iri": string(),
            *"unsatisfiable": boolean(),
            *"incomplete": boolean(),
            *"childClasses": strings(),
            *"superClasses": strings(),
        },
        "written": written_obj,
    };
    let receipt_props = props! {
        ..classification_props.clone(),
        "datasetId": string(),
        "committed": boolean(),
        "commit": sref("Commit"),
        "validation": sref("ValidationSummary"),
    };
    let mut receipt_required: Vec<&str> = classification_required.to_vec();
    receipt_required.extend(["datasetId", "committed", "written"]);
    put(
        "OntologyClassification",
        obj(&classification_required, classification_props),
    );
    put(
        "OntologyClassificationReceipt",
        obj(&receipt_required, receipt_props),
    );
    put_obj! { put, "OntologyFrameClassification" => {
        *"dataset": string(),
        *"commit": n(),
        *"classificationSource": sref("ClassificationSourceIdentity"),
        *"frame": obj_schema! {
            *"iri": string(),
            *"result": sref("ClassificationResult"),
            *"outcome": sref("ClassificationOutcome"),
            *"unsatisfiable": boolean(),
            *"incomplete": boolean(),
            *"parents": projected("ClassificationParent"),
            *"equivalents": projected("ClassificationName"),
            *"excluded": projected("ClassificationExcluded"),
            *"sources": obj_schema! {
                *"total": n(),
                *"truncated": boolean(),
                *"items": sref_array("ClassificationSourceRow").max_items(1000),
            },
            *"retention": obj_schema! { *"kept": boolean(), *"resultId": nullable("string") },
        },
    }};
}
