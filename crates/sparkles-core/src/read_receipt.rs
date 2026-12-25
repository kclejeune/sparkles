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
use serde::{Deserialize, Serialize};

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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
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
    #[serde(untagged)]
    Other(String),
}

/// Whether the inferences an answer used were current at its commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct EffectiveReasoning {
    /// the resolved profile, such as `rdfs` or `owl-rl`, or `none`
    pub profile: String,
    pub freshness: ReasoningFreshness,
    /// the commits since the materialization, when stale and countable
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ReadCaps {
    /// result rows, triples or items
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    /// bytes of the serialized result
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// the deadline in milliseconds
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u64>,
}

/// A signature over a receipt. Reserved: version 1 defines the members and no algorithm.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptSignature {
    /// names the signature scheme and the canonical form of the signed bytes
    pub algorithm: String,
    pub key_id: String,
    pub value: String,
}

/// What a read answered from (spec C35 §2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ReadReceiptV1 {
    pub version: ReadReceiptVersion,
    /// the dataset's name at the time of the read, without a branch
    pub dataset: String,
    /// the durable id, which a rename keeps
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset_id: Option<DatasetId>,
    /// the branch's name, `main` included
    pub branch: String,
    /// the branch's durable id, which on `main` is the dataset's
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<DatasetId>,
    /// the sequence number of the commit the read resolved to, never a selector
    pub commit: u64,
    pub evidence_source: EvidenceSource,
    pub effective_reasoning: EffectiveReasoning,
    pub completion_status: CompletionStatus,
    pub caps: ReadCaps,
    /// Reserved: the digest of the meaning reference the read was evaluated under, as
    /// `<algorithm>:<lowercase hex>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meaning_digest: Option<String>,
    /// Reserved: the valid time the read selected. Leave it `None` rather than
    /// [`ValidTimeSelection::Any`], which the wire contract does not have.
    #[serde(
        default,
        skip_serializing_if = "no_valid_time",
        deserialize_with = "valid_time"
    )]
    pub valid_time: Option<ValidTimeSelection>,
    /// Reserved: an opaque digest of the read's footprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalidation_token: Option<String>,
    /// Reserved: a signature over the receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<ReceiptSignature>,
}

fn no_valid_time(v: &Option<ValidTimeSelection>) -> bool {
    matches!(v, None | Some(ValidTimeSelection::Any))
}

fn valid_time<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<ValidTimeSelection>, D::Error> {
    let v = Option::<ValidTimeSelection>::deserialize(d)?;
    match v {
        Some(ValidTimeSelection::Any) => Err(serde::de::Error::custom(
            "a read receipt leaves validTime out when no valid time was selected",
        )),
        Some(s) => s.validate().map_err(serde::de::Error::custom).map(|()| v),
        None => Ok(None),
    }
}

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
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value as J, json};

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

    #[test]
    fn valid_time_is_a_selection_or_absent() {
        let mut r: ReadReceiptV1 = serde_json::from_value(minimal()).unwrap();
        r.valid_time = Some(ValidTimeSelection::Any);
        assert_eq!(serde_json::to_value(&r).unwrap(), minimal());
        for bad in [
            json!({ "kind": "any" }),
            json!({ "kind": "between", "start_ms": 5, "end_ms": 5 }),
        ] {
            let mut j = minimal();
            j["validTime"] = bad.clone();
            assert!(serde_json::from_value::<ReadReceiptV1>(j).is_err(), "{bad}");
        }
    }
}
