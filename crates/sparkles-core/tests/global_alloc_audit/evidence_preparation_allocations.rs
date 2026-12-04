//! Native input payloads must be charged before a temporary literal clone is made.
//! This isolated integration-test binary measures actual allocations, following the
//! counting allocator used by projection_memory rather than inferring copies from errors.

use super::caller_allocations::{measure_global as measure, serial};
use oxrdf::{Literal, NamedNode, Triple, vocab::xsd};
use sparkles_core::{
    Budget, BudgetKind, Error,
    evidence::{
        AssessmentInput, ClaimInput, ClaimKind, Confidence, ConfidenceFacets, EvidenceInput,
        MethodRef, Polarity, RecordKey, RecordRef, RecordVersion, Sha256Digest, SourceContent,
        SourceLineage, SourceMetadata, SourceRevisionInput, SourceTimes, prepare_input,
    },
    task::Control,
};
use std::collections::BTreeMap;

fn node(value: &str) -> NamedNode {
    NamedNode::new(value).unwrap()
}
fn key(value: &str) -> RecordKey {
    RecordKey::new(value).unwrap()
}
fn digest() -> Sha256Digest {
    Sha256Digest::of_bytes(b"configuration", &Control::none()).unwrap()
}
fn method() -> MethodRef {
    MethodRef {
        method: node("urn:method"),
        version: key("1"),
    }
}

fn input(kind: &str) -> EvidenceInput {
    let value = Literal::new_typed_literal("0".repeat(RecordKey::MAX_BYTES + 1), xsd::DATE_TIME);
    let mut input = EvidenceInput::default();
    match kind {
        "publishedAt" | "reportedAvailableAt" => {
            let times = if kind == "publishedAt" {
                SourceTimes {
                    published_at: Some(value),
                    ..SourceTimes::default()
                }
            } else {
                SourceTimes {
                    reported_available_at: Some(value),
                    ..SourceTimes::default()
                }
            };
            input.revisions.push(SourceRevisionInput {
                version: RecordVersion::V1,
                key: key("source"),
                source: node("urn:source"),
                source_key: key("revision"),
                upstream_version: None,
                content: SourceContent::MetadataOnly { digest: digest() },
                metadata: SourceMetadata::default(),
                times,
                lineage: SourceLineage::default(),
                was_revision_of: None,
            });
        }
        "confidence" => input.claims.push(ClaimInput {
            version: RecordVersion::V1,
            key: key("claim"),
            occurrence_key: key("one"),
            revision: RecordRef::Existing(node("urn:revision")),
            proposition: Triple::new(node("urn:s"), node("urn:p"), node("urn:o")),
            kind: ClaimKind::Reported,
            polarity: Polarity::Positive,
            attributed_author: node("urn:author"),
            scope: BTreeMap::new(),
            confidence: ConfidenceFacets {
                source: Some(Confidence {
                    scale: node("urn:uninterpreted-scale"),
                    value,
                    evaluator: node("urn:evaluator"),
                    method: None,
                }),
                ..ConfidenceFacets::default()
            },
            validity: None,
        }),
        "evaluatedAt" => input.assessments.push(AssessmentInput {
            version: RecordVersion::V1,
            key: key("assessment"),
            occurrence_key: key("one"),
            target: RecordRef::Existing(node("urn:claim")),
            conclusion: node("urn:conclusion").into(),
            method: method(),
            configuration_digest: digest(),
            evaluated_at: value,
            attributed_evaluator: node("urn:evaluator"),
            confidence: None,
            scope: BTreeMap::new(),
            inputs: Vec::new(),
        }),
        _ => unreachable!(),
    }
    input
}

#[test]
fn oversized_native_literal_fields_are_refused_without_copying_the_payload() {
    let _measure = serial();
    let mut observations = Vec::new();
    for kind in [
        "publishedAt",
        "reportedAvailableAt",
        "confidence",
        "evaluatedAt",
    ] {
        // Allocate the caller's input and any runtime initialization before measuring.
        let input = input(kind);
        let control = Control::none();
        let (result, largest, _) = measure(|| prepare_input(&input, &control));
        let budget = matches!(result, Err(Error::BudgetExceeded(Budget {
            kind: BudgetKind::DecompressedBytes,
            limit,
            ..
        })) if limit == RecordKey::MAX_BYTES as u64);
        observations.push((kind, largest, budget));
    }
    eprintln!("preparation allocations: {observations:?}");
    assert!(observations.iter().all(|(_, _, budget)| *budget));
    // Small alias/reference maps are permitted. A 16 MiB temporary input copy is not.
    assert!(
        observations
            .iter()
            .all(|(_, largest, _)| *largest < 1024 * 1024)
    );
}

#[test]
fn sparse_pointer_refuses_before_actual_working_memory_exceeds_64_mib() {
    let _measure = serial();
    let pointer = "/".repeat(180_000);
    let control = Control::none();
    let (result, largest, peak) =
        measure(|| sparkles_core::evidence::select_json_lexical_utf8("{}", &pointer, &control));
    let memory_budget = matches!(
        result,
        Err(Error::BudgetExceeded(Budget {
            kind: BudgetKind::Memory,
            ..
        }))
    );
    eprintln!("sparse pointer allocation: largest={largest} peak={peak} budget={memory_budget}");
    assert!(memory_budget);
    assert!(peak.saturating_add(pointer.len() + 2) <= 64 * 1024 * 1024);
}

#[test]
fn complete_literal_components_are_budgeted_before_owned_or_decimal_validation() {
    let _measure = serial();
    let mut observations = Vec::new();
    for component in [
        "value",
        "datatype",
        "language",
        "combined",
        "invalid-decimal",
    ] {
        let mut input = input("confidence");
        let confidence = input.claims[0].confidence.source.as_mut().unwrap();
        confidence.value = match component {
            "value" => Literal::new_simple_literal("0".repeat(RecordKey::MAX_BYTES + 1)),
            "datatype" => Literal::new_typed_literal(
                "x",
                NamedNode::new_unchecked(format!("urn:{}", "a".repeat(RecordKey::MAX_BYTES))),
            ),
            "language" => Literal::new_language_tagged_literal_unchecked(
                "x",
                "a".repeat(RecordKey::MAX_BYTES + 1),
            ),
            "combined" => Literal::new_language_tagged_literal_unchecked(
                "0".repeat(RecordKey::MAX_BYTES / 2),
                "a".repeat(RecordKey::MAX_BYTES / 2),
            ),
            "invalid-decimal" => {
                confidence.scale = node("urn:x-sparkles:evidence:ZeroToOne");
                Literal::new_typed_literal(
                    "invalid".repeat(RecordKey::MAX_BYTES / 7 + 1),
                    xsd::DECIMAL,
                )
            }
            _ => unreachable!(),
        };
        let control = Control::none();
        let (result, largest, _) = measure(|| prepare_input(&input, &control));
        let budget = matches!(
            result,
            Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::DecompressedBytes,
                ..
            }))
        );
        observations.push((component, largest, budget));
    }
    eprintln!("literal component allocations and budget precedence: {observations:?}");
    assert!(observations.iter().all(|(_, _, budget)| *budget));
    assert!(
        observations
            .iter()
            .all(|(_, largest, _)| *largest < 1024 * 1024)
    );
}

#[test]
fn oversized_escaped_settings_iris_and_field_names_refuse_before_serde_scratch_copies() {
    let _measure = serial();
    let mut observations = Vec::new();
    for target in ["sourceRecords", "proposals", "fieldName"] {
        let large = format!(r"urn:\u0061{}", "a".repeat(12 * 1024 * 1024));
        let json = match target {
            "sourceRecords" => format!(
                r#"{{"format":1,"profile":1,"enabled":false,"sourceRecords":["{large}"],"proposals":[]}}"#
            ),
            "proposals" => format!(
                r#"{{"format":1,"profile":1,"enabled":false,"sourceRecords":[],"proposals":["{large}"]}}"#
            ),
            "fieldName" => format!(
                r#"{{"format":1,"profile":1,"enabled":false,"sourceRecords":[],"proposals":[],"{large}":0}}"#
            ),
            _ => unreachable!(),
        };
        let control = Control::none();
        let (result, largest, _) =
            measure(|| sparkles_core::evidence::Settings::from_slice(json.as_bytes(), &control));
        let budget = matches!(
            result.map_err(Error::from),
            Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::DecompressedBytes,
                ..
            }))
        );
        observations.push((target, largest, budget));
    }
    eprintln!("escaped settings allocations: {observations:?}");
    assert!(observations.iter().all(|(_, _, budget)| *budget));
    assert!(
        observations
            .iter()
            .all(|(_, largest, _)| *largest < 1024 * 1024)
    );
}
