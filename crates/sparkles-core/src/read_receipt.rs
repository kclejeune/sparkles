//! The read receipt envelope, version 1 (spec C35).
//!
//! A read receipt says what a read answered from: the dataset, branch and commit it
//! resolved, the facts it used, the reasoning in effect, whether the answer is whole and
//! the limits that applied. The engine, the HTTP description and the web UI share this one
//! shape. The receipt of a write is [`crate::commit::Receipt`].
//!
//! Later releases add optional members only. A reader ignores members it does not know and
//! refuses a `version` it does not know.

use crate::access::contract::ValidTimeSelection;
use crate::commit::DatasetId;
use serde::de::value::MapAccessDeserializer;
use serde::de::{Error as _, IntoDeserializer, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// The largest integer in a receipt, 2^53 - 1, which every JSON reader holds exactly.
/// Times go down to its negative. Writing or reading an integer outside is an error.
pub const MAX_INTEGER: u64 = (1 << 53) - 1;

/// Read and write each type through its private mirror, from the one JSON form that the
/// contract describes. Serde's derived code also takes a struct as an array and a unit
/// variant as an object, so only the mirrors derive it and the public types have no way
/// around these implementations. A mirror whose members differ from its type's does not
/// compile.
macro_rules! wire_form {
    ($expecting:literal, $method:ident, $visit:ident, $($ty:ident: $wire:ident),*) => {$(
        impl Serialize for $ty {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                $wire::serialize(self, s)
            }
        }

        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<$ty, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = $ty;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str($expecting)
                    }
                    $visit!($ty, $wire);
                }
                d.$method(V)
            }
        }
    )*};
}
macro_rules! from_object {
    ($ty:ident, $wire:ident) => {
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<$ty, A::Error> {
            $wire::deserialize(MapAccessDeserializer::new(map))
        }
    };
}
macro_rules! from_string {
    ($ty:ident, $wire:ident) => {
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<$ty, E> {
            $wire::deserialize(v.into_deserializer())
        }
    };
}
/// An optional member that is present, so `null` is refused.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// Integers from 0 to [`MAX_INTEGER`].
mod count {
    use super::*;

    pub fn serialize<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
        if *v > MAX_INTEGER {
            return Err(serde::ser::Error::custom(format!(
                "{v} is above {MAX_INTEGER}, the largest integer of a read receipt"
            )));
        }
        s.serialize_u64(*v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        let v = u64::deserialize(d)?;
        if v > MAX_INTEGER {
            return Err(D::Error::custom(format!(
                "{v} is above {MAX_INTEGER}, the largest integer of a read receipt"
            )));
        }
        Ok(v)
    }
}

/// An optional [`count`].
mod optional_count {
    use super::*;

    pub fn serialize<S: Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(v) => count::serialize(v, s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        count::deserialize(d).map(Some)
    }
}

/// A UUID in its canonical form, lowercase with hyphens.
fn canonical_uuid<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DatasetId>, D::Error> {
    let text = String::deserialize(d)?;
    DatasetId::parse_str(&text)
        .ok()
        .filter(|id| id.to_string() == text)
        .map(Some)
        .ok_or_else(|| D::Error::custom(format!("{text:?} is not a lowercase hyphenated UUID")))
}

/// The envelope's version, which is always the number 1 in JSON. Reading any other
/// version is an error.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct ReadReceiptVersion;

impl ReadReceiptVersion {
    pub const NUMBER: u64 = 1;
}

impl From<ReadReceiptVersion> for u64 {
    fn from(_: ReadReceiptVersion) -> u64 {
        ReadReceiptVersion::NUMBER
    }
}

impl TryFrom<u64> for ReadReceiptVersion {
    type Error = String;

    fn try_from(v: u64) -> Result<Self, String> {
        if v == Self::NUMBER {
            Ok(Self)
        } else {
            Err(format!(
                "read receipt version {v} is not supported; this reader knows version {}",
                Self::NUMBER
            ))
        }
    }
}

/// The facts an answer was computed from. The set is open: a reader keeps a value it does
/// not know as [`EvidenceSource::Other`] and shows it as given.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EvidenceSource {
    /// stored statements only, without the inferred graph
    Asserted,
    /// stored statements and the materialized inferences
    Materialized,
    /// stored statements and facts derived while the query ran
    Derived,
    /// stored statements, materialized inferences and facts derived while the query ran
    Mixed,
    /// a kept ontology classification
    Classification,
    /// data outside the dataset too, such as a `SERVICE` endpoint, which the commit does
    /// not pin. It takes precedence over the other values.
    External,
    /// a value that a later release added
    Other(String),
}

/// Whether the inferences an answer used were current at its commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningFreshness {
    Fresh,
    /// a commit since the materialization changed an input
    Stale,
    /// the store cannot tell
    Unknown,
    /// the answer used no inferences
    NotApplicable,
}

/// The reasoning in effect for a read, after the server resolved defaults and `auto`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EffectiveReasoning {
    /// the resolved profile, such as `rdfs` or `owl-rl`, or `none`
    pub profile: String,
    pub freshness: ReasoningFreshness,
    /// the commits since the materialization, when stale and countable
    pub commits_since: Option<u64>,
}

impl EffectiveReasoning {
    /// The profile of a read that used no inferences.
    pub const NONE: &str = "none";

    pub fn none() -> EffectiveReasoning {
        EffectiveReasoning::new(Self::NONE, ReasoningFreshness::NotApplicable)
    }

    pub fn new(profile: impl Into<String>, freshness: ReasoningFreshness) -> EffectiveReasoning {
        EffectiveReasoning {
            profile: profile.into(),
            freshness,
            commits_since: None,
        }
    }
}

/// Whether an answer is whole. When several reasons apply, a producer reports the first of
/// `timedOut`, `partial` and `truncated`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionStatus {
    /// everything the request asked for
    Complete,
    /// cut at a row or byte limit
    Truncated,
    /// an input was left out, such as a source that did not answer
    Partial,
    /// stopped at the time limit with what it had
    TimedOut,
}

/// The limits that applied to a read, each the smallest of the server's, the caller's and
/// the request's. An absent member means that no limit applied, and zero is a limit of
/// zero. A `LIMIT` in the query text is part of the question and not a cap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadCaps {
    /// result rows, triples or items
    pub rows: Option<u64>,
    /// bytes of the serialized result
    pub bytes: Option<u64>,
    /// the deadline in milliseconds
    pub time_ms: Option<u64>,
}

/// A signature over a receipt. Reserved: version 1 defines the members and no algorithm.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReceiptSignature {
    /// names the signature scheme and the canonical form of the signed bytes
    pub algorithm: String,
    pub key_id: String,
    pub value: String,
}

impl ReceiptSignature {
    pub fn new(
        algorithm: impl Into<String>,
        key_id: impl Into<String>,
        value: impl Into<String>,
    ) -> ReceiptSignature {
        ReceiptSignature {
            algorithm: algorithm.into(),
            key_id: key_id.into(),
            value: value.into(),
        }
    }
}

/// What a read answered from (spec C35 §2).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadReceiptV1 {
    pub version: ReadReceiptVersion,
    /// the dataset's name at the time of the read, without a branch
    pub dataset: String,
    /// the durable id, which a rename keeps
    pub dataset_id: Option<DatasetId>,
    /// the branch's name, `main` included
    pub branch: String,
    /// the branch's durable id, which on `main` is the dataset's
    pub branch_id: Option<DatasetId>,
    /// the sequence number of the commit the read resolved to, never a selector
    pub commit: u64,
    pub evidence_source: EvidenceSource,
    pub effective_reasoning: EffectiveReasoning,
    pub completion_status: CompletionStatus,
    pub caps: ReadCaps,
    /// Reserved: the digest of the meaning reference the read was evaluated under, as
    /// `<algorithm>:<lowercase hex>`.
    pub meaning_digest: Option<String>,
    /// Reserved: the valid time the read selected. Leave it `None` rather than
    /// [`ValidTimeSelection::Any`], which the wire contract does not have.
    pub valid_time: Option<ValidTimeSelection>,
    /// Reserved: an opaque digest of the read's footprint.
    pub invalidation_token: Option<String>,
    /// Reserved: a signature over the receipt.
    pub signature: Option<ReceiptSignature>,
}

fn no_valid_time(v: &Option<ValidTimeSelection>) -> bool {
    matches!(v, None | Some(ValidTimeSelection::Any))
}

/// The selection as the wire contract has it: an instant or a nonempty interval, with
/// every time in the integer range.
fn check_valid_time(v: &ValidTimeSelection) -> Result<(), String> {
    let in_range = |ms: &i64| ms.unsigned_abs() <= MAX_INTEGER;
    let times = match v {
        ValidTimeSelection::Any => return Err("validTime names no selection".into()),
        ValidTimeSelection::At { instant_ms } => [*instant_ms; 2],
        ValidTimeSelection::Between { start_ms, end_ms } => [*start_ms, *end_ms],
    };
    if !times.iter().all(in_range) {
        return Err(format!("a time in validTime is beyond {MAX_INTEGER} ms"));
    }
    v.validate().map_err(|e| e.to_string())
}

mod valid_time {
    use super::*;

    pub fn serialize<S: Serializer>(
        v: &Option<ValidTimeSelection>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        if let Some(v) = v {
            check_valid_time(v).map_err(serde::ser::Error::custom)?;
        }
        v.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<ValidTimeSelection>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ValidTimeSelection;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                ValidTimeSelection::deserialize(MapAccessDeserializer::new(map))
            }
        }
        let v = d.deserialize_map(V)?;
        check_valid_time(&v).map_err(D::Error::custom)?;
        Ok(Some(v))
    }
}

// The mirrors that carry the JSON names and rules of the public types.

#[derive(Serialize, Deserialize)]
#[serde(remote = "EvidenceSource", rename_all = "camelCase")]
enum EvidenceSourceWire {
    Asserted,
    Materialized,
    Derived,
    Mixed,
    Classification,
    External,
    #[serde(untagged)]
    Other(String),
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ReasoningFreshness", rename_all = "camelCase")]
enum ReasoningFreshnessWire {
    Fresh,
    Stale,
    Unknown,
    NotApplicable,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "EffectiveReasoning", rename_all = "camelCase")]
struct EffectiveReasoningWire {
    profile: String,
    freshness: ReasoningFreshness,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "optional_count"
    )]
    commits_since: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "CompletionStatus", rename_all = "camelCase")]
enum CompletionStatusWire {
    Complete,
    Truncated,
    Partial,
    TimedOut,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ReadCaps", rename_all = "camelCase")]
struct ReadCapsWire {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "optional_count"
    )]
    rows: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "optional_count"
    )]
    bytes: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "optional_count"
    )]
    time_ms: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ReceiptSignature", rename_all = "camelCase")]
struct ReceiptSignatureWire {
    algorithm: String,
    key_id: String,
    value: String,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ReadReceiptV1", rename_all = "camelCase")]
struct ReadReceiptV1Wire {
    version: ReadReceiptVersion,
    dataset: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "canonical_uuid"
    )]
    dataset_id: Option<DatasetId>,
    branch: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "canonical_uuid"
    )]
    branch_id: Option<DatasetId>,
    #[serde(with = "count")]
    commit: u64,
    evidence_source: EvidenceSource,
    effective_reasoning: EffectiveReasoning,
    completion_status: CompletionStatus,
    caps: ReadCaps,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    meaning_digest: Option<String>,
    #[serde(default, skip_serializing_if = "no_valid_time", with = "valid_time")]
    valid_time: Option<ValidTimeSelection>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    invalidation_token: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    signature: Option<ReceiptSignature>,
}

wire_form!(
    "an object",
    deserialize_map,
    from_object,
    EffectiveReasoning: EffectiveReasoningWire,
    ReadCaps: ReadCapsWire,
    ReceiptSignature: ReceiptSignatureWire,
    ReadReceiptV1: ReadReceiptV1Wire
);
wire_form!(
    "a string",
    deserialize_str,
    from_string,
    EvidenceSource: EvidenceSourceWire,
    ReasoningFreshness: ReasoningFreshnessWire,
    CompletionStatus: CompletionStatusWire
);

impl ReadReceiptV1 {
    /// A receipt without ids, caps or reserved members, which the caller sets.
    pub fn new(
        dataset: impl Into<String>,
        branch: impl Into<String>,
        commit: u64,
        evidence_source: EvidenceSource,
        effective_reasoning: EffectiveReasoning,
        completion_status: CompletionStatus,
    ) -> ReadReceiptV1 {
        ReadReceiptV1 {
            version: ReadReceiptVersion,
            dataset: dataset.into(),
            dataset_id: None,
            branch: branch.into(),
            branch_id: None,
            commit,
            evidence_source,
            effective_reasoning,
            completion_status,
            caps: ReadCaps::default(),
            meaning_digest: None,
            valid_time: None,
            invalidation_token: None,
            signature: None,
        }
    }

    /// The receipt of an answer that has ended without an error, with the status that its
    /// end decided. `partial` takes precedence over `truncated`.
    pub fn settled(mut self, truncated: bool, partial: bool) -> ReadReceiptV1 {
        self.completion_status = match (partial, truncated) {
            (true, _) => CompletionStatus::Partial,
            (false, true) => CompletionStatus::Truncated,
            (false, false) => CompletionStatus::Complete,
        };
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value as J, json};

    #[test]
    fn a_settled_receipt_names_the_first_reason() {
        let open = ReadReceiptV1::new(
            "uni",
            "main",
            3,
            EvidenceSource::Asserted,
            EffectiveReasoning::none(),
            CompletionStatus::Complete,
        );
        let status =
            |truncated, partial| open.clone().settled(truncated, partial).completion_status;
        assert_eq!(status(false, false), CompletionStatus::Complete);
        assert_eq!(status(true, false), CompletionStatus::Truncated);
        assert_eq!(status(false, true), CompletionStatus::Partial);
        assert_eq!(status(true, true), CompletionStatus::Partial);
    }

    fn minimal() -> J {
        json!({
            "version": 1,
            "dataset": "uni",
            "branch": "main",
            "commit": 42,
            "evidenceSource": "asserted",
            "effectiveReasoning": { "profile": "none", "freshness": "notApplicable" },
            "completionStatus": "complete",
            "caps": {},
        })
    }

    #[test]
    fn a_new_receipt_writes_the_required_members_only() {
        let r = ReadReceiptV1::new(
            "uni",
            "main",
            42,
            EvidenceSource::Asserted,
            EffectiveReasoning::none(),
            CompletionStatus::Complete,
        );
        assert_eq!(serde_json::to_value(&r).unwrap(), minimal());
        assert_eq!(
            serde_json::from_value::<ReadReceiptV1>(minimal()).unwrap(),
            r
        );
    }

    #[test]
    fn each_required_member_is_required() {
        for k in minimal().as_object().unwrap().keys() {
            let mut j = minimal();
            j.as_object_mut().unwrap().remove(k);
            assert!(serde_json::from_value::<ReadReceiptV1>(j).is_err(), "{k}");
        }
    }

    #[test]
    fn another_version_is_refused() {
        for v in [json!(0), json!(2), json!("1"), J::Null] {
            let mut j = minimal();
            j["version"] = v.clone();
            assert!(serde_json::from_value::<ReadReceiptV1>(j).is_err(), "{v}");
        }
        let text = minimal()
            .to_string()
            .replace("\"version\":1", "\"version\":2");
        let e = serde_json::from_str::<ReadReceiptV1>(&text).unwrap_err();
        assert!(e.to_string().contains("version 2 is not supported"), "{e}");
    }

    #[test]
    fn later_additions_are_tolerated() {
        let mut j = minimal();
        j["evidenceSource"] = json!("fromTheFuture");
        j["added"] = json!({ "a": 1 });
        j["caps"]["added"] = json!(1);
        let r: ReadReceiptV1 = serde_json::from_value(j).unwrap();
        assert_eq!(
            r.evidence_source,
            EvidenceSource::Other("fromTheFuture".into())
        );
        let back = serde_json::to_value(&r).unwrap();
        assert_eq!(back["evidenceSource"], "fromTheFuture");
        // the completion status and the freshness are closed, so nothing passes for whole
        for (at, v) in [
            ("/completionStatus", "mostly"),
            ("/effectiveReasoning/freshness", "perhaps"),
        ] {
            let mut j = minimal();
            *j.pointer_mut(at).unwrap() = json!(v);
            assert!(serde_json::from_value::<ReadReceiptV1>(j).is_err(), "{at}");
        }
    }

    /// The fixtures of spec C35, which the OpenAPI schema and the web UI's reader also run.
    #[test]
    fn the_shared_fixtures_agree() {
        let fixtures: J =
            serde_json::from_str(include_str!("../../../testsuite/read-receipt/v1.json")).unwrap();
        for c in fixtures["accepted"].as_array().unwrap() {
            let (name, j) = (&c["name"], &c["receipt"]);
            // members of a later release are read and dropped
            let written = c.get("written").unwrap_or(j);
            for r in [
                serde_json::from_value::<ReadReceiptV1>(j.clone()),
                serde_json::from_str(&j.to_string()),
            ] {
                let r = r.unwrap_or_else(|e| panic!("{name}: {e}"));
                assert_eq!(&serde_json::to_value(&r).unwrap(), written, "{name}");
            }
        }
        for c in fixtures["refused"].as_array().unwrap() {
            let (name, j) = (&c["name"], &c["receipt"]);
            assert!(
                serde_json::from_value::<ReadReceiptV1>(j.clone()).is_err(),
                "{name}"
            );
            assert!(
                serde_json::from_str::<ReadReceiptV1>(&j.to_string()).is_err(),
                "{name}"
            );
        }
    }

    /// `Type::deserialize` is what a caller writes, and an inherent function of that name
    /// would shadow the trait's.
    #[test]
    fn a_direct_call_refuses_the_other_forms() {
        assert!(ReadCaps::deserialize(json!({})).is_ok());
        assert!(ReadCaps::deserialize(json!([])).is_err());
        assert!(ReadCaps::deserialize(json!([1, 2, 3])).is_err());
        assert!(EffectiveReasoning::deserialize(json!(["none", "notApplicable"])).is_err());
        assert!(ReceiptSignature::deserialize(json!(["example", "k1", "c2ln"])).is_err());
        assert!(ReadReceiptV1::deserialize(minimal()).is_ok());
        assert!(CompletionStatus::deserialize(json!("complete")).is_ok());
        assert!(CompletionStatus::deserialize(json!({ "complete": null })).is_err());
        assert!(ReasoningFreshness::deserialize(json!({ "fresh": null })).is_err());
        assert!(EvidenceSource::deserialize(json!({ "asserted": null })).is_err());
        // an array in the order of the members, which derived code would take
        let ordered = json!([
            1, "uni", null, "main", null, 42, "asserted",
            { "profile": "none", "freshness": "notApplicable" }, "complete", {},
            null, null, null, null
        ]);
        assert!(ReadReceiptV1::deserialize(ordered).is_err());
    }

    #[test]
    fn values_outside_the_contract_are_not_written() {
        let r: ReadReceiptV1 = serde_json::from_value(minimal()).unwrap();
        let mut any = r.clone();
        any.valid_time = Some(ValidTimeSelection::Any);
        assert_eq!(serde_json::to_value(&any).unwrap(), minimal());

        let max = MAX_INTEGER as i64;
        let edits: [fn(&mut ReadReceiptV1); 4] = [
            |r| r.commit = MAX_INTEGER + 1,
            |r| r.caps.bytes = Some(MAX_INTEGER + 1),
            |r| r.effective_reasoning.commits_since = Some(MAX_INTEGER + 1),
            |r| {
                r.valid_time = Some(ValidTimeSelection::Between {
                    start_ms: 5,
                    end_ms: 5,
                });
            },
        ];
        for (i, edit) in edits.iter().enumerate() {
            let mut r = r.clone();
            edit(&mut r);
            assert!(serde_json::to_value(&r).is_err(), "{i}");
        }
        for (instant_ms, ok) in [
            (max, true),
            (-max, true),
            (max + 1, false),
            (i64::MIN, false),
        ] {
            let mut r = r.clone();
            r.valid_time = Some(ValidTimeSelection::At { instant_ms });
            assert_eq!(serde_json::to_value(&r).is_ok(), ok, "{instant_ms}");
        }
    }
}
