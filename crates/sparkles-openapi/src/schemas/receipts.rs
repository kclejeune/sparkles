//! The read receipt envelope (spec C35). `sparkles_core::read_receipt` is its Rust type.

use super::*;

/// The largest integer that every JSON reader holds exactly, 2^53 - 1.
const MAX_INTEGER: i64 = (1 << 53) - 1;

fn count() -> J {
    int_range(0, MAX_INTEGER)
}

fn time_ms() -> J {
    int_range(-MAX_INTEGER, MAX_INTEGER)
}

/// A UUID in its canonical form.
fn id() -> J {
    uuid().pattern(crate::CANONICAL_UUID)
}

/// The selection that temporal select returns, open to members of a later release.
fn valid_time() -> J {
    one_of([
        obj_schema! { *"kind": str_const("at"), *"instant_ms": time_ms() },
        obj_schema! { *"kind": str_const("between"), *"start_ms": time_ms(), *"end_ms": time_ms() }
            .desc("The half-open interval from `start_ms` to `end_ms`. `start_ms` is less than `end_ms`.")
            .extra("x-sparkles-increasing", json!(["start_ms", "end_ms"])),
    ])
}

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    let a = "read-receipts";
    put_obj! { put, "EffectiveReasoning", "The reasoning in effect for a read, after defaults and `auto` are resolved.", a => {
        *"profile": string().examples(json!(["none", "rdfs", "rdfs-simple", "owl-rl", "owl-ql", "rules"])) => "The resolved profile, or `none` when the answer used no inferences.",
        *"freshness": string_enum(&["fresh", "stale", "unknown", "notApplicable"]) => "Whether the inferences were current at `commit`. `notApplicable` when the answer used none.",
        "commitsSince": count() => "The commits since the materialization, when it is stale and they can be counted.",
    }};
    put_obj! { put, "ReadCaps", "The limits that applied to a read. An absent member means that no limit applied, and zero is a limit of zero. A `LIMIT` in the query text is not a cap.", a => {
        "rows": count() => "Result rows, triples or items.",
        "bytes": count() => "Bytes of the serialized result.",
        "timeMs": count() => "The deadline in milliseconds.",
    }};
    put_obj! { put, "ReadReceiptV1", "What a read answered from. A SPARQL query and a Graph Store read return it when the request has `receipt=true`. Later releases add optional members only, so a reader ignores members it does not know and refuses a `version` it does not know. An absent member is left out and never null.", a => {
        *"version": int().extra("const", 1) => "The version of the envelope.",
        *"dataset": string() => "The dataset's name at the time of the read, without a branch.",
        "datasetId": id() => "The dataset's durable id, which a rename keeps.",
        *"branch": string() => "The branch's name, `main` included.",
        "branchId": id() => "The branch's durable id, which on `main` is the dataset's.",
        *"commit": count() => "The sequence number of the commit the read resolved to.",
        *"evidenceSource": string().examples(json!(["asserted", "materialized", "derived", "mixed", "classification", "external"])) => "The facts the answer was computed from. The set is open, and a client shows a value it does not know as given.",
        *"effectiveReasoning": sref("EffectiveReasoning"),
        *"completionStatus": string_enum(&["complete", "truncated", "partial", "timedOut"]) => "Whether the answer is whole, was cut at a row or byte limit, left out an input or stopped at the time limit.",
        *"caps": sref("ReadCaps"),
        "meaningDigest": string() => "Reserved. The digest of the meaning reference the read was evaluated under, as `<algorithm>:<lowercase hex>`.",
        "validTime": valid_time() => "Reserved. The valid time the read selected, in Unix milliseconds. Absent when it selected none.",
        "invalidationToken": string() => "Reserved. An opaque digest of the read's footprint.",
        "signature": obj_schema! {
            *"algorithm": string() => "Names the signature scheme and the canonical form of the signed bytes.",
            *"keyId": string(),
            *"value": string(),
        } => "Reserved. A signature over the receipt.",
    }};
}
