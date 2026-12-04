use super::*;

/// A point's text and an answer's text reach the provider before their labels.
#[test]
fn texts_come_before_their_labels() {
    let map = String::from_utf8(crate::models::body_bytes(&map_schema().schema)).unwrap();
    assert!(map.find(r#""text""#).unwrap() < map.find(r#""findings""#).unwrap());
    assert!(!map.contains("x-sparkles-order"));
    let reduce = String::from_utf8(crate::models::body_bytes(&reduce_schema().schema)).unwrap();
    assert!(reduce.find(r#""text""#).unwrap() < reduce.find(r#""citations""#).unwrap());
}

#[test]
fn batches_fill_the_budget() {
    let blocks: Vec<String> = ["a".repeat(40), "b".repeat(40), "c".repeat(400)]
        .into_iter()
        .collect();
    assert_eq!(batches(&blocks, 20), vec![vec![0, 1], vec![2]]);
    assert_eq!(batches(&blocks, 1000), vec![vec![0, 1, 2]]);
    assert!(batches(&[], 10).is_empty());
}

#[test]
fn points_keep_only_labels_of_their_batch() {
    let reports = vec![
        json!({ "findings": [{ "iri": "r1#f1" }, { "iri": "r1#f2" }] }),
        json!({ "findings": [{ "iri": "r2#f1" }] }),
    ];
    let v = json!({ "points": [
        { "text": "A", "score": 80, "reports": ["R1"], "findings": ["F1.2", "F1.9", "F2.1"] },
        { "text": "B", "score": 30, "reports": ["R7"], "findings": [] },
        { "text": "", "score": 99, "reports": ["R1"], "findings": [] },
    ] });
    let p = points_of(&v, &[0], &shown_all(&reports));
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].reports, vec![0]);
    assert_eq!(p[0].findings, vec![(0, 1)]);
}

#[test]
fn a_point_needs_a_finding_that_exists() {
    let reports = vec![json!({ "findings": [{ "iri": "r1#f1" }] })];
    let v = json!({ "points": [
        { "text": "A", "score": 80, "reports": ["R1"], "findings": ["F1.999"] },
        { "text": "B", "score": 80, "reports": ["R1"], "findings": [] },
    ] });
    assert!(points_of(&v, &[0], &shown_all(&reports)).is_empty());
}

/// Every finding of every report, as a batch that shows them all.
fn shown_all(reports: &[Value]) -> Vec<(usize, usize)> {
    reports
        .iter()
        .enumerate()
        .flat_map(|(r, v)| (0..v["findings"].as_array().map_or(0, Vec::len)).map(move |f| (r, f)))
        .collect()
}

#[test]
fn a_split_report_cites_only_findings_its_part_shows() {
    let findings: Vec<Value> = (0..2)
        .map(|i| json!({ "text": format!("finding {i} {}", "x".repeat(600)) }))
        .collect();
    let r = json!({ "title": "T", "summary": "S", "findings": findings });
    let parts = report_blocks(1, &r, 200);
    assert!(parts.len() >= 2, "{}", parts.len());
    let first: Vec<(usize, usize)> = parts[0].1.iter().map(|f| (0, *f)).collect();
    assert!(!first.contains(&(0, 1)), "{:?}", parts[0].1);
    let v = json!({ "points": [
        { "text": "A", "score": 80, "reports": ["R1"], "findings": ["F1.2"] },
    ] });
    assert!(points_of(&v, &[0], &first).is_empty());
    let shown: Vec<(usize, usize)> = parts
        .iter()
        .flat_map(|p| p.1.iter().map(|f| (0, *f)))
        .collect();
    assert_eq!(shown, vec![(0, 0), (0, 1)]);
}

#[test]
fn a_long_report_is_split_and_keeps_its_labels() {
    let findings: Vec<Value> = (0..12)
        .map(|i| json!({ "text": format!("finding {i} {}", "x".repeat(400)) }))
        .collect();
    let r = json!({ "title": "T", "summary": "S", "findings": findings });
    let parts = report_blocks(3, &r, 300);
    assert!(parts.len() > 1, "{}", parts.len());
    for (p, _) in &parts {
        assert!(
            p.chars().count() as u64 <= 300 * CHARS_PER_TOKEN,
            "{}",
            p.len()
        );
        assert!(p.starts_with("R3 T"));
    }
    let all: String = parts.iter().map(|(p, _)| p.as_str()).collect();
    for i in 1..=12 {
        assert!(all.contains(&format!("F3.{i} ")), "F3.{i}");
    }
    // a short report stays whole
    let short = json!({ "title": "T", "summary": "S", "findings": [{ "text": "f" }] });
    assert_eq!(
        report_blocks(1, &short, 300),
        vec![("R1 T\nSummary: S\nF1.1 f\n".to_string(), vec![0])]
    );
}

#[test]
fn uncited_sentences_are_found() {
    assert_eq!(
        uncited_sentences("Supported. [1] Unsupported."),
        vec!["Unsupported.".to_string()]
    );
    assert_eq!(
        uncited_sentences("Payments lead [1]. Nobody knows why. Platform runs builds. [2]"),
        vec!["Nobody knows why.".to_string()]
    );
    assert!(uncited_sentences("All cited [1].").is_empty());
}

#[test]
fn report_blocks_includes_identity_lines_and_keeps_finding_labels() {
    let members: Vec<String> = (0..10).map(|i| format!("http://ex/m{i}")).collect();
    let r = json!({
        "title": "Payments",
        "summary": "Summary text",
        "findings": [
            { "text": "Alice owns ledger" },
            { "text": "Bob reviews PRs" },
        ],
        "identities": [{
            "entity": "http://ex/m1",
            "representative": "http://ex/m0",
            "members": members,
            "membersComplete": false,
        }],
    });
    let parts = report_blocks(2, &r, 500);
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].1, vec![0, 1]);
    let text = &parts[0].0;
    assert!(text.contains("F2.1 Alice owns ledger"), "{text}");
    assert!(text.contains("F2.2 Bob reviews PRs"), "{text}");
    assert!(
        text.contains("Identity: <http://ex/m1> resolvesTo <http://ex/m0>"),
        "{text}"
    );
    assert!(text.contains("+2 more, truncated"), "{text}");
}

#[test]
fn referenced_entities_collects_about_and_cited_triple_terms() {
    let findings = json!([
        {
            "about": ["http://ex/a"],
            "cites": [
                "<<( <http://ex/a> <http://ex/knows> <http://ex/b> )>>",
                "<urn:uuid:11111111-1111-4111-8111-111111111111>",
                "<urn:x-sparkles:graphrag:r1#f1>"
            ]
        }
    ]);
    let got: Vec<String> = referenced_entities(&findings).into_iter().collect();
    assert_eq!(got, vec!["http://ex/a", "http://ex/b"]);
}

#[test]
fn report_blocks_pairs_identity_with_long_finding_under_small_budget() {
    let budget = 160;
    let max_chars = (budget * CHARS_PER_TOKEN) as usize;
    let r = json!({
        "title": "Payments",
        "summary": "Short summary.",
        "findings": [{
            "text": format!("Alice leads payments {}", "x".repeat(900)),
            "about": ["http://ex/alice_dup"],
            "cites": ["<<( <http://ex/alice_dup> <http://ex/leads> <http://ex/pay> )>>"],
        }],
        "identities": [{
            "entity": "http://ex/alice_dup",
            "representative": "http://ex/alice",
            "members": ["http://ex/alice", "http://ex/alice_dup"],
            "membersComplete": true,
        }],
    });
    let parts = report_blocks(1, &r, budget);
    assert_eq!(parts.len(), 1, "{parts:?}");
    assert_eq!(parts[0].1, vec![0], "{parts:?}");
    let text = &parts[0].0;
    assert!(
        text.chars().count() <= max_chars,
        "{}",
        text.chars().count()
    );
    assert!(text.contains("F1.1 Alice leads payments"), "{text}");
    assert!(
        text.contains("Identity: <http://ex/alice_dup> resolvesTo <http://ex/alice>"),
        "{text}"
    );
    // The batch that sees the identity link also shows F1.1, so points_of accepts it.
    let shown: Vec<(usize, usize)> = parts[0].1.iter().map(|f| (0, *f)).collect();
    let v = json!({ "points": [{ "text": "Mapped", "score": 90, "reports": ["R1"], "findings": ["F1.1"] }] });
    assert_eq!(points_of(&v, &[0], &shown).len(), 1);
}

#[test]
fn report_blocks_bounds_many_identities_without_empty_finding_blocks() {
    let about: Vec<String> = (0..100).map(|i| format!("http://ex/e{i}")).collect();
    let identities: Vec<Value> = (0..100)
        .map(|i| {
            json!({
                "entity": format!("http://ex/e{i}"),
                "representative": "http://ex/rep",
                "members": ["http://ex/rep", format!("http://ex/e{i}")],
                "membersComplete": true,
            })
        })
        .collect();
    let r = json!({
        "title": "Large",
        "summary": "Many mapped entities.",
        "findings": [
            { "text": "First finding", "about": about },
            { "text": "Second finding", "about": [] },
        ],
        "identities": identities,
    });
    let parts = report_blocks(1, &r, 256);
    assert!(!parts.is_empty());
    let mut identity_lines = 0usize;
    let mut saw_omitted = false;
    for (text, shown) in &parts {
        assert!(
            !shown.is_empty(),
            "empty-finding continuation block emitted: {text}"
        );
        for line in text.lines() {
            if line.starts_with("Identity: <") {
                identity_lines += 1;
            }
            if line.contains("more identities)") {
                saw_omitted = true;
            }
        }
    }
    assert!(
        identity_lines <= PROMPT_IDENTITIES_PER_REPORT,
        "too many identity lines: {identity_lines}"
    );
    assert!(saw_omitted, "expected truncation note across {parts:?}");
}

#[test]
fn report_blocks_preserves_complete_long_bare_link_within_256_token_budget() {
    let budget = 256;
    let max_chars = (budget * CHARS_PER_TOKEN) as usize;
    let ent = format!("http://example.org/entity/{}", "e".repeat(274));
    let rep = format!("http://example.org/entity/{}", "r".repeat(274));
    assert_eq!(ent.len(), 300);
    assert_eq!(rep.len(), 300);
    let bare = format!("Identity: <{ent}> resolvesTo <{rep}>");
    let r = json!({
        "title": "Payments",
        "summary": "Short summary.",
        "findings": [{
            "text": "Alice leads payments.",
            "about": [ent],
        }],
        "identities": [{
            "entity": ent,
            "representative": rep,
            "members": [rep, ent],
            "membersComplete": true,
        }],
    });
    let parts = report_blocks(1, &r, budget);
    assert_eq!(parts.len(), 1, "{parts:?}");
    assert_eq!(parts[0].1, vec![0], "{parts:?}");
    let text = &parts[0].0;
    assert!(
        text.chars().count() <= max_chars,
        "exceeded budget: {}",
        text.chars().count()
    );
    assert!(text.contains("F1.1 Alice leads payments."), "{text}");
    assert!(text.contains(&bare), "complete bare link was cut: {text}");
}

#[test]
fn report_blocks_preserves_first_finding_that_fits_before_summary() {
    let budget = 256;
    let max_chars = (budget * CHARS_PER_TOKEN) as usize;
    let summary = "s".repeat(700);
    let finding = format!("START_{}_END", "f".repeat(790));
    assert_eq!(finding.len(), 800);
    let r = json!({
        "title": "Payments",
        "summary": summary,
        "findings": [{ "text": finding }],
    });
    let parts = report_blocks(1, &r, budget);
    assert_eq!(parts.len(), 1, "{parts:?}");
    assert_eq!(parts[0].1, vec![0], "{parts:?}");
    let text = &parts[0].0;
    assert!(
        text.chars().count() <= max_chars,
        "exceeded budget: {}",
        text.chars().count()
    );
    assert!(
        text.contains(&format!("F1.1 {finding}")),
        "finding was truncated despite fitting in budget: {text}"
    );
}

#[test]
fn report_blocks_omits_unfittable_bare_link_with_marker_instead_of_clipping() {
    let budget = 256;
    let max_chars = (budget * CHARS_PER_TOKEN) as usize;
    let ent = format!("http://example.org/entity/{}", "e".repeat(574));
    let rep = format!("http://example.org/entity/{}", "r".repeat(574));
    let r = json!({
        "title": "Payments",
        "summary": "Short summary.",
        "findings": [{
            "text": "Alice leads payments.",
            "about": [ent],
        }],
        "identities": [{
            "entity": ent,
            "representative": rep,
            "members": [rep, ent],
            "membersComplete": true,
        }],
    });
    let parts = report_blocks(1, &r, budget);
    assert_eq!(parts.len(), 1, "{parts:?}");
    assert_eq!(parts[0].1, vec![0], "{parts:?}");
    let text = &parts[0].0;
    assert!(
        text.chars().count() <= max_chars,
        "exceeded budget: {}",
        text.chars().count()
    );
    assert!(text.contains("F1.1 Alice leads payments."), "{text}");
    assert!(
        !text.contains("Identity: <"),
        "unfittable bare link was emitted clipped: {text}"
    );
    assert!(
        text.contains("Identity: (+1 more identities)"),
        "expected explicit omission marker: {text}"
    );
}

#[test]
fn report_blocks_shortens_continuation_title_for_long_second_finding() {
    let budget = 256;
    let max_chars = (budget * CHARS_PER_TOKEN) as usize;
    let title = "T".repeat(200);
    let second = format!("SECOND_START_{}_SECOND_END", "f".repeat(826));
    assert_eq!(second.len(), 850);
    let r = json!({
        "title": title,
        "summary": "Short summary.",
        "findings": [
            { "text": "Short first finding." },
            { "text": second },
        ],
    });
    let parts = report_blocks(1, &r, budget);
    assert_eq!(parts.len(), 2, "{parts:?}");
    assert_eq!(parts[0].1, vec![0], "{parts:?}");
    assert_eq!(parts[1].1, vec![1], "{parts:?}");
    for (text, _) in &parts {
        assert!(
            text.chars().count() <= max_chars,
            "exceeded budget: {}",
            text.chars().count()
        );
    }
    assert!(
        parts[1].0.contains(&format!("F1.2 {second}")),
        "second finding was truncated by repeated continuation title: {}",
        parts[1].0
    );
}

#[test]
fn report_blocks_shortens_continuation_title_to_keep_complete_identity_link() {
    let budget = 256;
    let max_chars = (budget * CHARS_PER_TOKEN) as usize;
    let title = "T".repeat(200);
    let ent = format!("http://example.org/entity/{}", "e".repeat(364));
    let rep = format!("http://example.org/entity/{}", "r".repeat(364));
    assert_eq!(ent.len(), 390);
    assert_eq!(rep.len(), 390);
    let bare = format!("Identity: <{ent}> resolvesTo <{rep}>");
    assert!(bare.len() > 800, "bare len={}", bare.len());
    let second_text = "Second finding near the continuation boundary.";
    let r = json!({
        "title": title,
        "summary": "Short summary.",
        "findings": [
            { "text": "Short first finding." },
            { "text": second_text, "about": [ent] },
        ],
        "identities": [{
            "entity": ent,
            "representative": rep,
            "members": [rep, ent],
            "membersComplete": true,
        }],
    });
    let parts = report_blocks(1, &r, budget);
    assert_eq!(parts.len(), 2, "{parts:?}");
    assert_eq!(parts[0].1, vec![0], "{parts:?}");
    assert_eq!(parts[1].1, vec![1], "{parts:?}");
    for (text, _) in &parts {
        assert!(
            text.chars().count() <= max_chars,
            "exceeded budget: {}",
            text.chars().count()
        );
    }
    assert!(
        parts[1].0.contains(&format!("F1.2 {second_text}")),
        "second finding was truncated in continuation: {}",
        parts[1].0
    );
    assert!(
        parts[1].0.contains(&bare),
        "complete bare link was displaced by repeated continuation title: {}",
        parts[1].0
    );
    assert!(
        !parts[1].0.contains("more identities)"),
        "bare link should fit without omission: {}",
        parts[1].0
    );
}

#[test]
fn report_blocks_first_block_summary_preserves_multiple_complete_identity_links() {
    let budget = 256;
    let max_chars = (budget * CHARS_PER_TOKEN) as usize;
    let title = "T".repeat(200);
    let summary = "S".repeat(300);
    let finding = format!("FIRST_START_{}_FIRST_END", "f".repeat(828));
    assert_eq!(finding.len(), 850);

    // Two complete bare identity lines of exactly 202 chars each including trailing '\n'
    // ("Identity: <" 11 + ent 88 + "> resolvesTo <" 14 + rep 87 + ">" 1 = 201 chars + '\n').
    let ent1 = format!("http://example.org/entity/a/{}", "1".repeat(60));
    let rep1 = format!("http://example.org/entity/r/{}", "1".repeat(59));
    let ent2 = format!("http://example.org/entity/b/{}", "2".repeat(60));
    let rep2 = format!("http://example.org/entity/r/{}", "2".repeat(59));
    let bare1 = format!("Identity: <{ent1}> resolvesTo <{rep1}>");
    let bare2 = format!("Identity: <{ent2}> resolvesTo <{rep2}>");
    assert_eq!(bare1.len() + 1, 202);
    assert_eq!(bare2.len() + 1, 202);

    let r = json!({
        "title": title,
        "summary": summary,
        "findings": [{
            "text": finding,
            "about": [ent1, ent2],
        }],
        "identities": [
            {
                "entity": ent1,
                "representative": rep1,
                "members": [rep1, ent1],
                "membersComplete": true,
            },
            {
                "entity": ent2,
                "representative": rep2,
                "members": [rep2, ent2],
                "membersComplete": true,
            },
        ],
    });
    let parts = report_blocks(1, &r, budget);
    assert_eq!(parts.len(), 1, "{parts:?}");
    assert_eq!(parts[0].1, vec![0], "{parts:?}");
    let text = &parts[0].0;
    assert!(
        text.chars().count() <= max_chars,
        "exceeded budget: {}",
        text.chars().count()
    );
    assert!(
        text.contains(&bare1),
        "first complete bare identity link was dropped: {text}"
    );
    assert!(
        text.contains(&bare2),
        "second complete bare identity link was displaced by block-0 summary: {text}"
    );
    assert!(
        !text.contains("more identities)"),
        "both complete bare identity links should fit without omission: {text}"
    );
}
