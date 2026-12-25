//! Bodies about the data's changes and its shapes, member by member: diffs, the change
//! feed, write previews and their validation summary, the constraints layer, and the
//! requests of history settings, snapshots and stored query versions.

use super::*;

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    changes(put);
    previews(put);
    constraints(put);
    history(put);
}

fn changes(put: &mut dyn FnMut(&str, J)) {
    put_obj! { put, "ChangedQuad", "A quad added or removed.", "diffs-between-commits" => {
        *"op": string_enum(&["+", "-"]) => "`+` added, `-` removed.",
        *"subject": string() => "In N-Triples syntax, as are the other terms.",
        *"predicate": string(),
        *"object": string(),
        *"graph": nullable("string") => "`null` for the default graph.",
    }};
    let side = obj_schema! {
        *"selector": string() => "The state as asked for, such as `commit:4` or `head`.",
        *"commit": sref("Commit"),
    };
    put_obj! { put, "Diff", "The net change between two states: counts, the quads with `quads=true`, or the counts by class with `group=class`.", "diffs-between-commits" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"from": side.clone(),
        *"to": side,
        *"added": int(),
        *"removed": int(),
        *"method": string_enum(&["same", "log", "compare"]),
        "logChanges": int() => "Changes read from the write-ahead logs. Left out for a caller limited to some graphs.",
        "compared": int() => "Quads compared state against state. Left out for a caller limited to some graphs.",
        "quads": sref_array("ChangedQuad") => "With `quads=true`: removals first, then additions, up to `limit`.",
        "group": string_enum(&["class"]) => "With `group=class`: the changes are counted in `groups` instead of listed.",
        "groupCount": int() => "With `group=class`: the groups found, of which `groups` lists up to `limit`.",
        "truncated": boolean() => "With `group=class`: more groups were found than `groups` lists.",
        "groups": sref_array("DiffGroup") => "With `group=class`: the largest groups first.",
    }};
    put_obj! { put, "DiffGroup", "The changes of a diff with one subject class, predicate and object class or kind.", "diffs-between-commits" => {
        *"subjectClass": nullable("string") => "The class of the subject, an IRI, read at the `to` state for an added quad and at the `from` state for a removed one. `null` for a subject without a class the caller can read.",
        *"predicate": string() => "The predicate IRI.",
        *"object": one_of([
            obj_schema! { *"class": nullable("string") },
            obj_schema! { *"literal": string() },
            obj_schema! { *"iri": boolean().extra("enum", json!([true])) },
        ]) => "`{class}` for a resource by its class (`null` for a blank node without one; the object of `rdf:type` is the class it names), `{literal}` for a literal by its datatype IRI, `{iri: true}` for an IRI without a class.",
        *"added": int(),
        *"removed": int(),
    }};
    put_obj! { put, "ChangeFeed", "The commits after `after`, oldest first, with their changes, and `next`.", "change-feed" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"after": int() => "The commit the page starts after.",
        *"next": int() => "The commit to ask after next.",
        "graph": nullable("string") => "In the feed of one graph, the graph in N-Triples syntax, `null` for the default graph.",
        *"head": sref("Commit"),
        *"commits": array(obj_schema! {
            *"commit": sref("Commit"),
            "added": int() => "Left out of an incomplete commit when only the counts of the whole commit are known and the caller or the feed is limited to some graphs.",
            "removed": int(),
            *"complete": boolean() => "False for a commit whose changes are not listed: over the rows budget, or a bulk commit the change log holds only the counts of.",
            "changes": sref_array("ChangedQuad"),
        }),
    }};
}

fn previews(put: &mut dyn FnMut(&str, J)) {
    put_obj! { put, "ValidationSummary", "What write-time validation found about a write.", "write-time-validation" => {
        *"language": string_enum(&["shacl", "shex", "combined"]),
        *"status": string_enum(&["passed", "warned", "rejected", "skipped", "bypassed"]),
        *"mode": string_enum(&["reject", "warn", "off"]),
        *"strategy": string_enum(&["full", "incremental", "none"]),
        *"threshold": string_enum(&["violation", "warning", "info"]),
        *"conforms": boolean(),
        *"blocking": int() => "Results at or above the threshold.",
        *"total": int(),
        *"bySeverity": obj_schema! { *"violation": int(), *"warning": int(), *"info": int() },
        *"limit": int(),
        *"truncated": boolean(),
        *"millis": int(),
        *"results": array(any_object("A SHACL result, or a ShEx result-map entry.")) => "The first `limit` results, blocking first.",
        "guards": sref_array("ValidationSummary"),
        "shapesError": string(),
        "introduced": int() => "Grandfather mode: the blocking results the write introduced.",
        "focused": obj_schema! {
            *"nodes": array(any_object("A requested focus term.")),
            *"conforms": boolean(),
            *"results": array(any_object("A SHACL result for the requested focus nodes.")),
        } => "The complete SHACL report on the requested nodes of the dry-run candidate.",
        "focusNodes": int() => "The focus nodes an incremental validation validated.",
        "fallback": string() => "Why the write, or a shape, was validated in full.",
        "head": int() => "Rejections: the commit the write ran against.",
        "kind": string() => "Rejections: the kind of the commit the write would have made.",
    }};
    put_obj! { put, "DryRunEstimate", "The size estimate for an RDF upload with `dryRun=estimate`. The server reads the declared length and leaves the dataset unchanged.", "write-previews" => {
        *"dryRun": string_enum(&["estimate"]),
        *"estimatedQuads": int(),
        *"estimatedBuildQuads": int(),
        *"estimatedDiskBytes": int(),
        *"estimatedMillis": int(),
        *"bulk": boolean(),
    }};
    put_obj! { put, "DryRunReport", "The preview of a write run with `dryRun=true`: the commit it would make, its changes, validation, preconditions and storage.", "write-previews" => {
        *"dryRun": const_val(true),
        *"dataset": string(),
        *"datasetId": string(),
        "branch": string() => "The branch serving the preview.",
        "branchId": uuid() => "The serving branch UUID, even when the head was inherited.",
        *"committed": const_val(false),
        *"wouldCommit": boolean(),
        *"outcome": string_enum(&["commit", "no-change", "precondition-failed", "rejected", "storage-refused"]),
        *"head": int() => "The commit the write ran against.",
        *"commit": sref("Commit") => "The commit the write would create, without `timestamp` and `digest`, or the head when it would create none.",
        *"graphs": array(obj_schema! { *"graph": nullable("string"), *"inserted": int(), *"deleted": int() }),
        "changes": obj_schema! { *"total": int(), *"limit": int(), *"truncated": boolean(), *"quads": sref_array("ChangedQuad") },
        "validation": sref("ValidationSummary"),
        "entailments": any_or_null(sref("EntailmentDiff")),
        "entailmentsUnavailable": string(),
        "precondition": obj_schema! { *"status": string_enum(&["passed", "failed"]), "error": string() },
        *"storage": obj_schema! {
            *"status": string_enum(&["fits", "refused"]),
            "limit": int(),
            "used": int(),
            "projected": int(),
            "budget": string(),
            "code": string(),
            "error": string(),
        },
        "error": string() => "The error the write would get.",
        "code": string(),
        "budget": string(),
        "limit": int(),
        "requested": int(),
    }};
}

fn constraints(put: &mut dyn FnMut(&str, J)) {
    let property = obj_schema! {
        *"path": string(),
        "shape": string(),
        *"severity": string() => "An IRI, `sh:Violation` unless the shape says otherwise.",
        *"enforcement": string_enum(&["reject-on-write", "warn-on-write", "validated-on-request"]),
        "minCount": int(),
        "maxCount": int(),
        "datatype": string(),
        "class": strings(),
        "nodeKind": string(),
        "other": strings() => "The components of the other constraints, such as `sh:PatternConstraintComponent`.",
    };
    let class = obj_schema! {
        *"class": string(),
        *"shapes": strings(),
        *"closed": boolean(),
        *"properties": array(property),
        *"otherPaths": int() => "Property shapes whose path is not a single predicate.",
    };
    let source = obj_schema! {
        *"kind": string_enum(&["guard", "graphs"]),
        *"graphs": strings() => "The shapes graphs read, `default` for the default graph.",
        "file": const_val(true) => "The guard also has shapes from a file or given inline.",
        "mode": string_enum(&["reject", "warn"]),
        "threshold": string_enum(&["violation", "warning", "info"]),
        *"shapes": int(),
        *"otherTargets": int() => "Active shapes whose targets are not classes.",
        *"classes": array(class),
    };
    put_obj! { put, "ConstraintsLayer", "The SHACL constraints layer of a schema report.", "constraints-layer" => {
        *"sources": array(source),
    }};
    put_obj! { put, "ConstraintsReport", "The constraints layer alone, without counting anything.", "constraints-layer" => {
        *"schemaFormat": const_val(1),
        *"dataset": string(),
        *"snapshot": obj_schema! { *"version": int(), *"generation": string() },
        *"constraints": sref("ConstraintsLayer"),
    }};
}

fn history(put: &mut dyn FnMut(&str, J)) {
    let age = types_of(&["string", "integer", "null"])
        .desc("Seconds, or a duration such as `90s`, `30m`, `12h`, `7d` or `2w`.");
    let size = types_of(&["integer", "string", "null"])
        .desc("Bytes, or a size such as `512MiB` or `10GiB`.");
    put_obj! { put, "HistoryRequest", "The retention window, and optionally the pin schedules, the catalog horizon and the change log settings.", "named-snapshots-and-retention" => {
        "keepCommits": nullable("integer"),
        "keepAge": age.clone(),
        "maxBytes": size.clone(),
        "schedules": nullable("array")
            .extra("items", obj_schema! {
                *"prefix": string(),
                *"every": types_of(&["string", "integer"]) => "Seconds, or a duration.",
                *"keepLast": int(),
            }) => "Replaces the pin schedules when present. `null` removes them.",
        "catalog": nullable("object")
            .extra("properties", props! { "keepCommits": nullable("integer"), "keepAge": age.clone() })
            => "Replaces the commit catalog's horizon when present.",
        "changeLog": nullable("object")
            .closed_obj()
            .extra("properties", props! {
                "enabled": nullable("boolean"),
                "keepCommits": nullable("integer"),
                "keepAge": age,
                "maxBytes": size,
            }) => "Replaces the change log settings when present. `null` restores the server's.",
    }};
    put_obj! { put, "SnapshotRequest", "A named snapshot to create. Each member can also be a query parameter.", "named-snapshots-and-retention" => {
        "name": string() => "Required, here or in the query string.",
        "at": types_of(&["string", "integer"]) => "A point-in-time selector; the head by default.",
        "note": string(),
        "expires": types_of(&["string", "integer"]) => "An RFC 3339 time, a duration from now, or seconds.",
        "warm": types_of(&["boolean", "string"]) => "Keep the snapshot materialized.",
        "text": types_of(&["boolean", "string"]) => "Build and keep a full-text index for the snapshot.",
    }};
    put_obj! { put, "StoredQueryVersions", "The kept versions of a stored query, newest first.", "stored-queries" => {
        *"dataset": string(),
        *"name": string(),
        *"versions": array(obj_schema! {
            *"version": int(),
            "parent": int(),
            *"created": string(),
            "author": string(),
            "message": string(),
            "datasetCommit": int() => "The dataset's head when the version was saved.",
            *"digest": string() => "Hex SHA-256 over the parent's digest and the definition.",
        }),
    }};
}
