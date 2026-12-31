use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

fn one_row_batches() -> QueryExecution {
    sparkles::sparql::query_execution(
        Store::in_memory(StoreOptions::default()).snapshot(),
        "SELECT ?v { VALUES ?v { 1 2 3 } }",
        &QueryOptions::default(),
        &sparkles::sparql::cursor::CursorOptions {
            batch_rows: 1,
            ..Default::default()
        },
        sparkles::sparql::ExecutionMode::Streaming,
    )
    .unwrap()
}

// Cancel the next pull or fail the next write once the first record is complete.
#[derive(Default)]
struct FirstRecord {
    bytes: Vec<u8>,
    cancel: Option<Arc<AtomicBool>>,
}

impl Write for FirstRecord {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.bytes.ends_with(b"\n") {
            return Err(io::Error::other("delivery failed"));
        }
        self.bytes.extend_from_slice(bytes);
        if self.bytes.ends_with(b"\n")
            && let Some(cancel) = &self.cancel
        {
            cancel.store(true, Ordering::Relaxed);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn json_lines_only_classify_producer_failures_after_output_as_partial() {
    let mut cursor = one_row_batches();
    let mut out = FirstRecord {
        cancel: Some(cursor.cancellation_token()),
        ..Default::default()
    };
    let error = write_lines(&mut cursor, &mut out).unwrap_err();
    let record: serde_json::Value = serde_json::from_slice(&out.bytes).unwrap();
    assert_eq!(record["type"], "binding");
    assert!(matches!(
        error.downcast_ref::<sparkles::Error>(),
        Some(sparkles::Error::Cancelled)
    ));
    assert!(error.is::<report::Partial>());

    let mut cursor = one_row_batches();
    cursor.cancellation_token().store(true, Ordering::Relaxed);
    let mut empty = Vec::new();
    let error = write_lines(&mut cursor, &mut empty).unwrap_err();
    assert!(empty.is_empty());
    assert!(!error.is::<report::Partial>());

    let error = write_lines(&mut one_row_batches(), &mut FirstRecord::default()).unwrap_err();
    assert!(error.to_string().contains("delivery failed"));
    assert!(!error.is::<report::Partial>());
}

#[test]
fn preview_stops_at_complete_lines_even_when_a_scalar_spans_writes() {
    let mut preview = Preview::new(Vec::new());
    preview.write_all(b"a\n\xc3").unwrap();
    assert_eq!(preview.out, b"a\n");
    preview.write_all(b"\xa9\n").unwrap();
    let remaining = PREVIEW_BYTES - preview.bytes;
    preview.write_all(&vec![b'x'; remaining]).unwrap();
    assert!(preview.write_all(b"\n").is_err());
    assert!(preview.truncated);
    assert_eq!(preview.out, "a\né\n".as_bytes());
}

#[test]
fn preview_stops_pulling_at_the_first_line_beyond_the_limit() {
    let mut preview = Preview::new(Vec::new());
    preview.write_all(&b"x\n".repeat(PREVIEW_LINES)).unwrap();
    assert!(!preview.truncated);
    assert!(preview.write_all(b"x").is_err());
    assert!(preview.truncated);
    assert_eq!(preview.out.len(), PREVIEW_LINES * 2);
}

#[test]
fn explain_renders_plain_without_ansi_and_styled_with_plan_header() {
    use crate::cli::style::{Style, strip_ansi};

    let snap = Store::in_memory(StoreOptions::default()).snapshot();
    let (sse, plan) = sparkles::sparql::explain(
        snap,
        "SELECT ?s ?o WHERE { ?s <urn:p> ?o }",
        &QueryOptions::default(),
    )
    .unwrap();

    let mut plain_buf = Vec::new();
    print_explain(&sse, &plan, Style::plain(), &mut plain_buf).unwrap();
    let plain = String::from_utf8(plain_buf).unwrap();
    assert!(!plain.contains('\x1b'));
    assert!(plain.contains("[est "));
    assert!(plain.contains(&sse));

    let mut styled_buf = Vec::new();
    print_explain(&sse, &plan, Style::styled(), &mut styled_buf).unwrap();
    let styled = String::from_utf8(styled_buf).unwrap();
    assert!(styled.contains("\x1b[1;36mSPARQL Plan\x1b[0m"));
    assert!(styled.contains('\x1b'));
    let stripped = strip_ansi(&styled);
    assert!(stripped.contains("SPARQL Plan\n"));
    assert!(stripped.contains("[est "));
}

#[test]
fn explain_suppresses_styled_headers_for_machine_formats() {
    use crate::cli::style::Style;

    let snap = Store::in_memory(StoreOptions::default()).snapshot();
    let (sse, plan) = sparkles::sparql::explain(
        snap,
        "SELECT ?s ?o WHERE { ?s <urn:p> ?o }",
        &QueryOptions::default(),
    )
    .unwrap();

    // Local explain with non-text machine formats must emit zero ANSI and no styled headers.
    for fmt in ["tsv", "csv", "xml", "jsonl"] {
        let mut buf = Vec::new();
        write_local_explain(&sse, &plan, None, fmt, Style::styled(), &mut buf).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(!text.contains('\x1b'), "{fmt}: {text:?}");
        assert!(!text.contains("SPARQL Algebra"), "{fmt}: {text:?}");
        assert!(!text.contains("SPARQL Plan"), "{fmt}: {text:?}");
        assert!(text.contains(&sse), "{fmt}: {text:?}");
    }

    // Local explain with JSON format emits valid JSON envelope without ANSI.
    let mut json_buf = Vec::new();
    write_local_explain(&sse, &plan, None, "json", Style::styled(), &mut json_buf).unwrap();
    let json_text = String::from_utf8(json_buf).unwrap();
    assert!(!json_text.contains('\x1b'));
    let parsed: serde_json::Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(parsed["type"], "plan");

    // Remote explain with non-text formats must suppress styled headers and ANSI.
    let remote_doc = json!({
        "algebra": "(bgp (triple ?s <urn:p> ?o))",
        "plan": {"operator": "Scan", "estimatedRows": 1}
    });
    for fmt in ["json", "tsv", "csv", "xml"] {
        let mut buf = Vec::new();
        write_remote_explain(&remote_doc, fmt, Style::styled(), &mut buf).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(!text.contains('\x1b'), "remote {fmt}: {text:?}");
        assert!(!text.contains("SPARQL Algebra"), "remote {fmt}: {text:?}");
        assert!(!text.contains("SPARQL Plan"), "remote {fmt}: {text:?}");
        assert!(text.starts_with("(bgp (triple ?s <urn:p> ?o))\n"));
    }

    // Remote explain with text format still renders styled headers when style is enabled.
    let mut text_buf = Vec::new();
    write_remote_explain(&remote_doc, "text", Style::styled(), &mut text_buf).unwrap();
    let text = String::from_utf8(text_buf).unwrap();
    assert!(text.contains("\x1b[1;36mSPARQL Plan\x1b[0m"));
}

#[test]
fn explain_sanitizes_control_sequences_in_remote_and_local_text_while_preserving_json() {
    use crate::cli::style::{Style, strip_ansi};

    let evil_algebra = "(bgp\n  (triple ?s <urn:p> \"\x1b[31mred\x1b]0;pwn\x07\u{9b}31m\"))";
    let remote_doc = json!({
        "algebra": evil_algebra,
        "plan": {"operator": "Scan\u{9b}1m", "description": "val\x1b]0;title\x07"}
    });

    for style in [Style::plain(), Style::styled()] {
        let mut buf = Vec::new();
        write_remote_explain(&remote_doc, "text", style, &mut buf).unwrap();
        let rendered = String::from_utf8(buf).unwrap();
        let stripped = strip_ansi(&rendered);
        assert!(
            !stripped.contains('\x1b'),
            "remote explain leaked ESC: {rendered:?}"
        );
        assert!(
            !stripped.contains('\x07'),
            "remote explain leaked BEL: {rendered:?}"
        );
        assert!(
            !stripped.contains('\u{9b}'),
            "remote explain leaked C1 CSI: {rendered:?}"
        );
        assert!(stripped.contains("\\u{1b}[31mred"));
        assert!(stripped.contains("\\u{9b}31m"));
        assert!(stripped.contains("\\u009b1m"));
        let plan_start = stripped.find("\n{\n").expect("plan JSON object") + 1;
        let parsed_plan: serde_json::Value = serde_json::from_str(&stripped[plan_start..]).unwrap();
        assert_eq!(parsed_plan, remote_doc["plan"]);
    }

    let snap = Store::in_memory(StoreOptions::default()).snapshot();
    let (_, mut plan) = sparkles::sparql::explain(
        snap,
        "SELECT ?s ?o WHERE { ?s <urn:p> ?o }",
        &QueryOptions::default(),
    )
    .unwrap();
    plan.operator = "Filter\x1b[31m".into();
    plan.description = "x = \"\x1b]0;pwn\x07\u{9b}31m\"".into();
    plan.children.clear();
    for style in [Style::plain(), Style::styled()] {
        let mut buf = Vec::new();
        write_local_explain(evil_algebra, &plan, Some("text"), "text", style, &mut buf).unwrap();
        let rendered = String::from_utf8(buf).unwrap();
        let stripped = strip_ansi(&rendered);
        assert!(
            !stripped.contains('\x1b'),
            "local text explain leaked ESC: {rendered:?}"
        );
        assert!(
            !stripped.contains('\x07'),
            "local text explain leaked BEL: {rendered:?}"
        );
        assert!(
            !stripped.contains('\u{9b}'),
            "local text explain leaked C1 CSI: {rendered:?}"
        );
        assert!(stripped.contains("\\u{1b}[31m"));
    }

    // Machine JSON local explain preserves raw plan payload untouched.
    let mut json_buf = Vec::new();
    write_local_explain(
        evil_algebra,
        &plan,
        Some("json"),
        "json",
        Style::styled(),
        &mut json_buf,
    )
    .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&json_buf).unwrap();
    assert_eq!(parsed["plan"]["operator"], "Filter\x1b[31m");
    assert_eq!(parsed["plan"]["description"], plan.description);
}

#[test]
fn remote_explain_json_preserves_valid_json_with_c1_controls() {
    use crate::cli::style::Style;

    let remote_doc = json!({
        "algebra": "(bgp (triple ?s <urn:p> ?o))\x1b[31m\u{009b}1m",
        "plan": {
            "operator": "Scan\u{009b}1m",
            "description": "val\x1b]0;title\x07\u{009b}31m"
        }
    });
    let expected_algebra =
        crate::cli::style::sanitize_terminal_text(remote_doc["algebra"].as_str().unwrap());
    let expected_plan_json = serde_json::to_string_pretty(&remote_doc["plan"]).unwrap();

    for style in [Style::plain(), Style::styled()] {
        let mut buf = Vec::new();
        write_remote_explain(&remote_doc, "json", style, &mut buf).unwrap();
        let rendered = String::from_utf8(buf).unwrap();
        let (algebra_part, plan_part) = rendered
            .split_once('\n')
            .expect("algebra line followed by plan json");
        let plan_part = plan_part.trim_end_matches('\n');
        assert_eq!(algebra_part, expected_algebra);
        assert!(!algebra_part.contains('\x1b'));
        assert!(!algebra_part.contains('\u{009b}'));
        assert!(algebra_part.contains("\\u{1b}[31m"));
        assert!(algebra_part.contains("\\u{9b}1m"));
        assert_eq!(plan_part, expected_plan_json);
        assert!(!plan_part.contains("\\u{9b}"));
        let parsed: serde_json::Value = serde_json::from_str(plan_part).unwrap();
        assert_eq!(parsed, remote_doc["plan"]);
        assert_eq!(parsed["operator"], "Scan\u{009b}1m");
    }
}

#[test]
fn explain_renders_ql_rewriting_summary_when_rewrite_nodes_are_present() {
    use crate::cli::style::{Style, strip_ansi};
    use sparkles::sparql::PlanInfo;

    let mut counters = serde_json::Map::new();
    counters.insert("patterns".into(), 2.into());
    counters.insert("branches".into(), 5.into());
    let plan = PlanInfo {
        operator: "Union".into(),
        description: "rewritten query".into(),
        children: vec![PlanInfo {
            operator: "Rewrite".into(),
            description: "OWL 2 QL rewriting of 2 patterns into 5 branches".into(),
            counters: Some(counters),
            ..Default::default()
        }],
        ..Default::default()
    };

    let mut plain_buf = Vec::new();
    print_explain("(union ...)", &plan, Style::plain(), &mut plain_buf).unwrap();
    let plain = String::from_utf8(plain_buf).unwrap();
    assert!(!plain.contains('\x1b'));
    assert!(
        plain.contains("OWL 2 QL Rewriting (2 patterns -> 5 branches)\n"),
        "{plain}"
    );
    assert!(
        plain.contains("  └─ OWL 2 QL rewriting of 2 patterns into 5 branches\n"),
        "{plain}"
    );

    let mut styled_buf = Vec::new();
    print_explain("(union ...)", &plan, Style::styled(), &mut styled_buf).unwrap();
    let styled = String::from_utf8(styled_buf).unwrap();
    assert!(styled.contains("\x1b[1;35mOWL 2 QL Rewriting\x1b[0m"));
    assert!(
        strip_ansi(&styled).contains("OWL 2 QL Rewriting  (2 patterns → 5 branches)\n"),
        "{styled}"
    );
}
