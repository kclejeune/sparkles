use super::*;
use crate::test_control::Control;

fn enabled() -> Settings {
    Settings {
        enabled: true,
        source_records: vec!["urn:z".into(), "urn:a".into()],
        proposals: vec!["urn:p".into()],
        ..Settings::default()
    }
}

#[test]
fn canonical_settings_are_sorted_explicit_and_match_an_independent_golden() {
    let settings = enabled();
    let canonical = settings.canonical(&Control::none()).unwrap();
    assert_eq!(canonical.bytes(), br#"{"decisions":[],"enabled":true,"format":1,"identity":[],"matchingPolicies":{},"policies":{},"profile":1,"projections":[],"proposals":["urn:p"],"sourceRecords":["urn:a","urn:z"],"supports":[]}"#);
    assert_eq!(
        canonical.digest().to_string(),
        "sha256:31ae14441a76c5997057785d3bd60f5e658d15708611adc18f006b8e08c7e9cf"
    );
    assert_eq!(
        serde_json::to_vec(canonical.value()).unwrap(),
        canonical.bytes()
    );
    let decoded = Settings::from_slice(canonical.bytes(), &Control::none()).unwrap();
    assert_eq!(
        decoded.canonical(&Control::none()).unwrap().digest(),
        canonical.digest()
    );
    let mut reordered = settings.clone();
    reordered.source_records.reverse();
    assert_eq!(
        reordered.canonical(&Control::none()).unwrap().digest(),
        canonical.digest()
    );
    let default = Settings::default().canonical(&Control::none()).unwrap();
    assert_eq!(
            default.bytes(),
            br#"{"decisions":[],"enabled":false,"format":1,"identity":[],"matchingPolicies":{},"policies":{},"profile":1,"projections":[],"proposals":[],"sourceRecords":[],"supports":[]}"#
        );
    assert_eq!(
        default.digest().to_string(),
        "sha256:824b515f8aa27bb74ca59d2395e1e025ddcb895570ade6bb4975fee237bad518"
    );
}

fn reviewed() -> Settings {
    let mut settings = enabled();
    settings.decisions = vec!["urn:d".into()];
    settings.supports = vec!["urn:s".into()];
    settings.identity = vec!["urn:i".into()];
    settings.projections = vec!["urn:out".into()];
    settings.policies.insert(
        "advisories".into(),
        Policy {
            version: 2,
            admitted_kinds: vec![ClaimKind::Reported, ClaimKind::Observation],
            required_scope: vec!["urn:scope:release".into()],
            conflicts: ConflictMode::AdmitLabelled,
            boundary: vec!["urn:p".into(), "urn:a".into()],
            decisions: "urn:d".into(),
            supports: "urn:s".into(),
            output: "urn:out".into(),
        },
    );
    settings
}

#[test]
fn policies_and_review_roles_have_an_independent_canonical_golden() {
    let settings = reviewed();
    let canonical = settings.canonical(&Control::none()).unwrap();
    assert_eq!(
            canonical.bytes(),
            br#"{"decisions":["urn:d"],"enabled":true,"format":1,"identity":["urn:i"],"matchingPolicies":{},"policies":{"advisories":{"admittedKinds":["observation","reported"],"boundary":["urn:a","urn:p"],"conflicts":"admitLabelled","decisions":"urn:d","output":"urn:out","requiredScope":["urn:scope:release"],"supports":"urn:s","version":2}},"profile":1,"projections":["urn:out"],"proposals":["urn:p"],"sourceRecords":["urn:a","urn:z"],"supports":["urn:s"]}"#
        );
    assert_eq!(
        canonical.digest().to_string(),
        "sha256:7a2edb8c95bf9f818e9cdd0ced09077b50230c4ae144e7a64d69c3504d95c084"
    );
    let decoded = Settings::from_slice(canonical.bytes(), &Control::none()).unwrap();
    assert_eq!(
        decoded.canonical(&Control::none()).unwrap().bytes(),
        canonical.bytes()
    );
    assert_eq!(
        settings.managed_graphs(),
        [
            "urn:a", "urn:d", "urn:i", "urn:out", "urn:p", "urn:s", "urn:z"
        ]
    );
    // an object that names only the first two roles reads with empty review roles
    let old = br#"{"format":1,"profile":1,"enabled":true,"sourceRecords":["urn:a"],"proposals":["urn:p"]}"#;
    let old = Settings::from_slice(old, &Control::none()).unwrap();
    assert!(old.decisions.is_empty() && old.policies.is_empty());
}

#[test]
fn policies_must_reference_their_roles_and_projections_stay_dedicated() {
    let check = |change: &dyn Fn(&mut Settings)| {
        let mut settings = reviewed();
        change(&mut settings);
        settings.validate(&Control::none())
    };
    assert!(check(&|_| {}).is_ok());
    let policy = |s: &mut Settings| s.policies.get_mut("advisories").unwrap().clone();
    let set = |s: &mut Settings, p: Policy| {
        s.policies.insert("advisories".into(), p);
    };
    type Change = Box<dyn Fn(&mut Settings)>;
    let refusals: Vec<(&str, Change)> = vec![
        (
            "projection reused",
            Box::new(|s| s.proposals.push("urn:out".into())),
        ),
        (
            "projection as identity",
            Box::new(|s| s.identity.push("urn:out".into())),
        ),
        (
            "output not a projection",
            Box::new(move |s| {
                let mut p = policy(s);
                p.output = "urn:d".into();
                set(s, p)
            }),
        ),
        (
            "decisions not a decisions graph",
            Box::new(move |s| {
                let mut p = policy(s);
                p.decisions = "urn:s".into();
                set(s, p)
            }),
        ),
        (
            "supports not a supports graph",
            Box::new(move |s| {
                let mut p = policy(s);
                p.supports = "urn:d".into();
                set(s, p)
            }),
        ),
        (
            "boundary outside the evidence roles",
            Box::new(move |s| {
                let mut p = policy(s);
                p.boundary = vec!["urn:d".into()];
                set(s, p)
            }),
        ),
        (
            "empty boundary",
            Box::new(move |s| {
                let mut p = policy(s);
                p.boundary.clear();
                set(s, p)
            }),
        ),
        (
            "duplicate boundary",
            Box::new(move |s| {
                let mut p = policy(s);
                p.boundary = vec!["urn:a".into(), "urn:a".into()];
                set(s, p)
            }),
        ),
        (
            "no kinds",
            Box::new(move |s| {
                let mut p = policy(s);
                p.admitted_kinds.clear();
                set(s, p)
            }),
        ),
        (
            "kind twice",
            Box::new(move |s| {
                let mut p = policy(s);
                p.admitted_kinds = vec![ClaimKind::Reported, ClaimKind::Reported];
                set(s, p)
            }),
        ),
        (
            "version zero",
            Box::new(move |s| {
                let mut p = policy(s);
                p.version = 0;
                set(s, p)
            }),
        ),
        (
            "relative scope",
            Box::new(move |s| {
                let mut p = policy(s);
                p.required_scope = vec!["release".into()];
                set(s, p)
            }),
        ),
        (
            "scope twice",
            Box::new(move |s| {
                let mut p = policy(s);
                p.required_scope = vec!["urn:x".into(), "urn:x".into()];
                set(s, p)
            }),
        ),
        (
            "two policies, one output",
            Box::new(move |s| {
                let p = policy(s);
                s.policies.insert("second".into(), p);
            }),
        ),
        (
            "bad name",
            Box::new(move |s| {
                let p = policy(s);
                s.policies.insert("Upper".into(), p);
            }),
        ),
        (
            "leading dash",
            Box::new(move |s| {
                let p = policy(s);
                s.policies.clear();
                s.policies.insert("-x".into(), p);
            }),
        ),
    ];
    for (case, change) in refusals {
        assert!(check(&*change).is_err(), "{case}");
    }
    // too many policies
    let mut settings = reviewed();
    let template = settings.policies["advisories"].clone();
    settings.policies.clear();
    settings.projections.clear();
    for index in 0..=MAX_POLICIES {
        let output = format!("urn:out:{index}");
        settings.projections.push(output.clone());
        settings.policies.insert(
            format!("p{index}"),
            Policy {
                output,
                ..template.clone()
            },
        );
    }
    assert!(settings.validate(&Control::none()).is_err());
    let (_, last) = settings.policies.pop_last().unwrap();
    settings.projections.retain(|g| *g != last.output);
    assert!(settings.validate(&Control::none()).is_ok());
    // every projection graph needs its policy
    settings.projections.push("urn:out:unowned".into());
    assert!(settings.validate(&Control::none()).is_err());
    let mut settings = reviewed();
    settings.policies.clear();
    assert!(settings.validate(&Control::none()).is_err());
    settings.projections.clear();
    assert!(settings.validate(&Control::none()).is_ok());
}

fn matched() -> Settings {
    let mut settings = reviewed();
    settings.identity.push("urn:m".into());
    settings.projections.push("urn:map".into());
    settings.matching_policies.insert(
        "people".into(),
        MatchingPolicy {
            version: 3,
            boundary: vec!["urn:p".into(), "urn:i".into()],
            decisions: "urn:d".into(),
            maps: "urn:m".into(),
            output: "urn:map".into(),
        },
    );
    settings
}

#[test]
fn matching_policies_have_an_independent_golden_and_reference_their_roles() {
    let settings = matched();
    let canonical = settings.canonical(&Control::none()).unwrap();
    assert_eq!(
            canonical.bytes(),
            br#"{"decisions":["urn:d"],"enabled":true,"format":1,"identity":["urn:i","urn:m"],"matchingPolicies":{"people":{"boundary":["urn:i","urn:p"],"decisions":"urn:d","maps":"urn:m","output":"urn:map","version":3}},"policies":{"advisories":{"admittedKinds":["observation","reported"],"boundary":["urn:a","urn:p"],"conflicts":"admitLabelled","decisions":"urn:d","output":"urn:out","requiredScope":["urn:scope:release"],"supports":"urn:s","version":2}},"profile":1,"projections":["urn:map","urn:out"],"proposals":["urn:p"],"sourceRecords":["urn:a","urn:z"],"supports":["urn:s"]}"#
        );
    assert_eq!(
        canonical.digest().to_string(),
        "sha256:603171de274f97d4af635aeb6b7f6ddcd170aafde6dbffa0c6d1bb56b9642303"
    );
    let decoded = Settings::from_slice(canonical.bytes(), &Control::none()).unwrap();
    assert_eq!(
        decoded.canonical(&Control::none()).unwrap().bytes(),
        canonical.bytes()
    );
    assert_eq!(decoded.matching_policies, {
        let mut m = settings.matching_policies.clone();
        m.get_mut("people").unwrap().boundary.sort();
        m
    });
    let text = std::str::from_utf8(canonical.bytes()).unwrap();
    for (from, to) in [
        (
            r#""version":3"#,
            r#""version":3,"relations":["possibleMatch"]"#,
        ),
        (r#""maps":"urn:m""#, r#""maps":["urn:m"]"#),
    ] {
        assert!(text.contains(from), "{from}");
        let changed = text.replace(from, to);
        assert!(Settings::from_slice(changed.as_bytes(), &Control::none()).is_err());
    }
    let check = |change: &dyn Fn(&mut Settings)| {
        let mut settings = matched();
        change(&mut settings);
        settings.validate(&Control::none())
    };
    assert!(check(&|_| {}).is_ok());
    type Change = Box<dyn Fn(&mut Settings)>;
    let with = |f: fn(&mut MatchingPolicy)| -> Change {
        Box::new(move |s: &mut Settings| f(s.matching_policies.get_mut("people").unwrap()))
    };
    let refusals: Vec<(&str, Change)> = vec![
        ("version zero", with(|p| p.version = 0)),
        ("maps outside identity", with(|p| p.maps = "urn:p".into())),
        (
            "decisions outside decisions",
            with(|p| p.decisions = "urn:s".into()),
        ),
        (
            "output outside projections",
            with(|p| p.output = "urn:i".into()),
        ),
        (
            "output of a review policy",
            with(|p| p.output = "urn:out".into()),
        ),
        (
            "boundary without identity",
            with(|p| p.boundary = vec!["urn:p".into()]),
        ),
        (
            "boundary outside roles",
            with(|p| p.boundary = vec!["urn:i".into(), "urn:d".into()]),
        ),
        (
            "boundary twice",
            with(|p| p.boundary = vec!["urn:i".into(), "urn:i".into()]),
        ),
        ("empty boundary", with(|p| p.boundary.clear())),
        (
            "shared name",
            Box::new(|s| {
                let p = s.matching_policies.remove("people").unwrap();
                s.matching_policies.insert("advisories".into(), p);
            }),
        ),
        (
            "bad name",
            Box::new(|s| {
                let p = s.matching_policies.remove("people").unwrap();
                s.matching_policies.insert("People".into(), p);
            }),
        ),
        (
            "unowned map output",
            Box::new(|s| {
                s.matching_policies.clear();
            }),
        ),
    ];
    for (case, change) in refusals {
        assert!(check(&*change).is_err(), "{case}");
    }
    // the two kinds of policy share one bound
    let mut settings = matched();
    let template = settings.matching_policies["people"].clone();
    for index in 0..(MAX_POLICIES - 1) {
        let output = format!("urn:map:{index}");
        settings.projections.push(output.clone());
        settings.matching_policies.insert(
            format!("m{index}"),
            MatchingPolicy {
                output,
                ..template.clone()
            },
        );
    }
    assert!(settings.validate(&Control::none()).is_err());
    settings.matching_policies.remove("m0");
    settings.projections.retain(|g| g != "urn:map:0");
    assert!(settings.validate(&Control::none()).is_ok());
}

#[test]
fn policy_objects_refuse_duplicate_names_unknown_members_and_bad_enums() {
    let base = reviewed().canonical(&Control::none()).unwrap();
    let text = std::str::from_utf8(base.bytes()).unwrap();
    let body = r#"{"admittedKinds":["reported"],"boundary":["urn:a"],"conflicts":"refuse","decisions":"urn:d","output":"urn:out","requiredScope":[],"supports":"urn:s","version":1}"#;
    let twice = text.replace(
        r#""policies":{"#,
        &format!(r#""policies":{{"advisories":{body},"#),
    );
    assert!(Settings::from_slice(twice.as_bytes(), &Control::none()).is_err());
    for (from, to) in [
        (r#""version":2"#, r#""version":2,"reviewers":["urn:x"]"#),
        (r#""conflicts":"admitLabelled""#, r#""conflicts":"merge""#),
        (
            r#""admittedKinds":["observation","reported"]"#,
            r#""admittedKinds":["claim"]"#,
        ),
        (r#""output":"urn:out""#, r#""output":["urn:out"]"#),
        (r#""advisories""#, r#""Advisories""#),
    ] {
        assert!(text.contains(from), "{from}");
        let changed = text.replace(from, to);
        assert!(
            Settings::from_slice(changed.as_bytes(), &Control::none()).is_err(),
            "{to}"
        );
    }
    let without_scope = text.replace(r#""requiredScope":["urn:scope:release"],"#, "");
    let decoded = Settings::from_slice(without_scope.as_bytes(), &Control::none()).unwrap();
    assert!(decoded.policies["advisories"].required_scope.is_empty());
}

#[test]
fn role_overlap_does_not_merge_field_meaning_or_iri_lexical_values() {
    let mut settings = enabled();
    settings.proposals = settings.source_records.clone();
    assert!(settings.validate(&Control::none()).is_ok());
    let first = settings.canonical(&Control::none()).unwrap().digest();
    settings.enabled = false;
    assert_ne!(
        settings.canonical(&Control::none()).unwrap().digest(),
        first
    );
    settings.enabled = true;
    settings.source_records = vec!["urn:é".into()];
    let composed = settings.canonical(&Control::none()).unwrap().digest();
    settings.source_records = vec!["urn:e\u{301}".into()];
    assert_ne!(
        settings.canonical(&Control::none()).unwrap().digest(),
        composed
    );
    settings.source_records = vec!["urn:%61".into()];
    let percent = settings.canonical(&Control::none()).unwrap().digest();
    settings.source_records = vec!["urn:a".into()];
    assert_ne!(
        settings.canonical(&Control::none()).unwrap().digest(),
        percent
    );
    let escaped = br#"{"format":1,"profile":1,"enabled":true,"sourceRecords":["urn:\u0061"],"proposals":["urn:p"]}"#;
    let normal = br#"{"format":1,"profile":1,"enabled":true,"sourceRecords":["urn:a"],"proposals":["urn:p"]}"#;
    assert_eq!(
        Settings::from_slice(escaped, &Control::none())
            .unwrap()
            .canonical(&Control::none())
            .unwrap()
            .digest(),
        Settings::from_slice(normal, &Control::none())
            .unwrap()
            .canonical(&Control::none())
            .unwrap()
            .digest()
    );
}

#[test]
fn unsupported_versions_refuse_before_future_shapes_without_default_fallback() {
    for input in [
        r#"{"format":2,"profile":1,"future":{"shape":"different"}}"#,
        r#"{"format":1,"profile":2,"sourceRecords":{"new":"shape"}}"#,
        r#"{"format":0,"profile":1}"#,
    ] {
        assert!(
            matches!(
                Settings::from_slice(input.as_bytes(), &Control::none()),
                Err(Error::Unsupported(_))
            ),
            "{input}"
        );
    }
    for version in [0, 2, u32::MAX] {
        assert!(matches!(
            Settings {
                profile: version,
                ..Settings::default()
            }
            .validate(&Control::none()),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            Settings {
                format: version,
                ..Settings::default()
            }
            .validate(&Control::none()),
            Err(Error::Unsupported(_))
        ));
    }
}

#[test]
fn unknown_roles_duplicate_fields_and_invalid_shapes_are_refused_while_disabled() {
    for input in [
        r#"{"format":1,"profile":1,"enabled":false,"sourceRecords":[],"proposals":[],"reviews":[]}"#,
        r#"{"format":1,"profile":1,"enabled":false,"sourceRecords":[],"proposals":[],"decisions":[],"decisions":[]}"#,
        r#"{"format":1,"profile":1,"enabled":false,"sourceRecords":[],"proposals":[],"normalization":{"version":2}}"#,
        r#"{"format":1,"profile":1,"enabled":false,"sourceRecords":[],"proposals":[],"receipt":{"actor":"urn:forged"}}"#,
        r#"{"format":1,"profile":1,"enabled":false,"sourceRecords":[],"sourceRecords":[],"proposals":[]}"#,
        r#"{"format":1,"format":1,"profile":1,"enabled":false,"sourceRecords":[],"proposals":[]}"#,
        r#"{"format":1.0,"profile":1,"enabled":false,"sourceRecords":[],"proposals":[]}"#,
        r#"{"format":1,"profile":1,"enabled":false,"sourceRecords":"urn:a","proposals":[]}"#,
        r#"{"format":1,"profile":1,"enabled":false,"sourceRecords":[null],"proposals":[]}"#,
        r#"{"format":1,"profile":1,"enabled":false,"sourceRecords":[]}"#,
    ] {
        assert!(
            Settings::from_slice(input.as_bytes(), &Control::none()).is_err(),
            "{input}"
        );
    }
}

#[test]
fn roles_validate_native_values_and_format_graph_bounds() {
    for graph in ["", "relative", "_:blank", "urn:has space"] {
        let mut settings = enabled();
        settings.source_records = vec![graph.into()];
        assert!(settings.validate(&Control::none()).is_err(), "{graph}");
    }
    let mut settings = enabled();
    settings.source_records.push("urn:a".into());
    assert!(settings.validate(&Control::none()).is_err());
    let mut settings = enabled();
    settings.proposals.clear();
    assert!(settings.validate(&Control::none()).is_err());
    settings.enabled = false;
    assert!(settings.validate(&Control::none()).is_ok());
    settings.source_records = vec![format!(
        "urn:{}",
        "a".repeat(MAX_SETTINGS_GRAPH_IRI_BYTES - 4)
    )];
    assert!(settings.validate(&Control::none()).is_ok());
    settings.source_records[0].push('a');
    assert!(settings.validate(&Control::none()).is_err());
    settings.source_records = (0..MAX_SETTINGS_GRAPHS)
        .map(|index| format!("urn:{index}"))
        .collect();
    settings.proposals = vec![settings.source_records[0].clone()];
    assert!(settings.validate(&Control::none()).is_ok());
    settings.proposals = vec!["urn:additional".into()];
    assert!(settings.validate(&Control::none()).is_err());
    settings.source_records.push("urn:too-many".into());
    assert!(settings.validate(&Control::none()).is_err());
    let bytes = serde_json::to_vec(&settings).unwrap();
    assert!(Settings::from_slice(&bytes, &Control::none()).is_err());
}

fn escaped(value: &str) -> String {
    value
        .encode_utf16()
        .map(|unit| format!("\\u{unit:04x}"))
        .collect()
}

#[test]
fn preflight_preserves_limit_escaped_ascii_unicode_and_surrogate_iris_in_both_roles() {
    for graph in [
        format!("urn:{}", "a".repeat(MAX_SETTINGS_GRAPH_IRI_BYTES - 4)),
        format!("urn:{}", "é".repeat((MAX_SETTINGS_GRAPH_IRI_BYTES - 4) / 2)),
        format!(
            "urn:{}",
            "🚀".repeat((MAX_SETTINGS_GRAPH_IRI_BYTES - 4) / 4)
        ),
    ] {
        assert_eq!(graph.len(), MAX_SETTINGS_GRAPH_IRI_BYTES);
        let encoded = escaped(&graph);
        let json = format!(
            r#"{{"format":1,"profile":1,"enabled":true,"sourceRecords":["{encoded}"],"proposals":["{encoded}"]}}"#
        );
        let settings = Settings::from_slice(json.as_bytes(), &Control::none()).unwrap();
        assert_eq!(
            settings.source_records.as_slice(),
            std::slice::from_ref(&graph)
        );
        assert_eq!(settings.proposals, [graph]);
        settings.canonical(&Control::none()).unwrap();
    }
    for graph in [r"urn:\uD800", r"urn:\uDC00", r"urn:\uD800\u0061"] {
        let json = format!(
            r#"{{"format":1,"profile":1,"enabled":true,"sourceRecords":["{graph}"],"proposals":["urn:p"]}}"#
        );
        assert!(Settings::from_slice(json.as_bytes(), &Control::none()).is_err());
    }
}

#[test]
fn string_preflight_does_not_decode_or_drop_escaped_field_and_version_semantics() {
    let valid =
        br#"{"\u0066ormat":1,"profile":1,"enabled":false,"source\u0052ecords":[],"proposals":[]}"#;
    assert_eq!(
        Settings::from_slice(valid, &Control::none()).unwrap(),
        Settings::default()
    );
    let duplicate = br#"{"format":1,"profile":1,"enabled":false,"sourceRecords":[],"source\u0052ecords":[],"proposals":[]}"#;
    assert!(Settings::from_slice(duplicate, &Control::none()).is_err());
    let future = br#"{"\u0066ormat":2,"profile":1,"sourceRecords":{"future":"shape"}}"#;
    assert!(matches!(
        Settings::from_slice(future, &Control::none()),
        Err(Error::Unsupported(_))
    ));
    // Universal syntax/resource bounds precede version interpretation, as the
    // raw-input and nesting limits already do.
    let oversized = format!(
        r#"{{"format":1,"profile":1,"{}":0}}"#,
        "a".repeat(MAX_RAW_STRING_BYTES + 1)
    );
    assert!(matches!(
        Settings::from_slice(oversized.as_bytes(), &Control::none()),
        Err(Error::BudgetExceeded(_))
    ));
    let mut scanner = StringBounds::default();
    scanner.feed(br#""a\""#).unwrap();
    scanner.feed(br#"b\\c""#).unwrap();
    assert!(!scanner.quoted);
}

#[test]
fn settings_bound_input_nesting_cancellation_and_deadline() {
    assert!(matches!(
        Settings::from_slice(&vec![b' '; MAX_SETTINGS_BYTES + 1], &Control::none()),
        Err(Error::BudgetExceeded(_))
    ));
    let nested = format!(
        "{}0{}",
        "[".repeat(nesting::MAX_ELEMENTS + 1),
        "]".repeat(nesting::MAX_ELEMENTS + 1)
    );
    assert!(Settings::from_slice(nested.as_bytes(), &Control::none()).is_err());
    let control = Control::none();
    control.cancel.cancel();
    assert!(matches!(
        Settings::default().canonical(&control),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        Settings::from_slice(b"{}", &control),
        Err(Error::Cancelled)
    ));
    let control = Control {
        deadline: Some(std::time::Instant::now()),
        ..Control::none()
    };
    assert!(matches!(
        Settings::default().canonical(&control),
        Err(Error::Timeout)
    ));
}
