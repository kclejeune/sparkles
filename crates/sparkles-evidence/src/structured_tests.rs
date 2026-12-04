use super::*;
use crate::test_control::Control;

fn selected<'a>(source: &'a str, pointer: &str) -> SelectedJsonValue<'a> {
    select_json_lexical_utf8(source, pointer, &Control::none()).unwrap()
}

#[test]
fn selection_preserves_all_json_types_lexical_bytes_and_pointer_escapes() {
    let source = r#" {"a/b":{"m~n":[null,true,false,-0,1.00000000000000000000000001,1e999999,"\u0041",{"": "Café"}]},"01":"object key","~1":"escaped once"} "#;
    for (pointer, expected) in [
        ("/a~1b/m~0n/0", "null"),
        ("/a~1b/m~0n/1", "true"),
        ("/a~1b/m~0n/2", "false"),
        ("/a~1b/m~0n/3", "-0"),
        ("/a~1b/m~0n/4", "1.00000000000000000000000001"),
        ("/a~1b/m~0n/5", "1e999999"),
        ("/a~1b/m~0n/6", r#""\u0041""#),
        ("/a~1b/m~0n/7/", "\"Café\""),
        ("/01", "\"object key\""),
        ("/~01", "\"escaped once\""),
    ] {
        let value = selected(source, pointer);
        assert_eq!(value.utf8, expected, "{pointer}");
        assert_eq!(
            value.digest,
            Sha256Digest::of_bytes(expected.as_bytes(), &Control::none()).unwrap()
        );
    }
    assert_eq!(selected(source, "").utf8, source.trim());
    assert_eq!(selected(r#" { "x" : [ 1, 2 ] } "#, "/x").utf8, "[ 1, 2 ]");
    for source in ["[]", "{}", "null", "true", "1", r#""value""#] {
        assert_eq!(selected(source, "").utf8, source);
    }
    // Independent hashlib SHA-256 golden of the exact selected ASCII bytes.
    assert_eq!(
        selected("[true]", "/0").digest.to_string(),
        "sha256:b5bea41b6c623f7c09f1bf24dcae58ebab3c0cdd90ad966bc43a45b44867e12b"
    );
}

#[test]
fn lexical_normalization_does_not_collapse_distinct_spellings_or_unicode() {
    for (first, second) in [
        ("1", "1.0"),
        (r#""A""#, r#""\u0041""#),
        ("\"é\"", "\"e\u{301}\""),
    ] {
        assert_ne!(selected(first, "").digest, selected(second, "").digest);
    }
    let huge = format!("[{}]", "9".repeat(5000));
    assert_eq!(selected(&huge, "/0").utf8.len(), 5000);
    let magic = r#"{"$serde_json::private::RawValue":"ordinary data","$serde_json::private::Number":"also data"}"#;
    assert_eq!(
        selected(magic, "/$serde_json::private::RawValue").utf8,
        "\"ordinary data\""
    );
}

#[test]
fn ambiguous_or_missing_selectors_and_invalid_json_are_refused() {
    for (source, pointer) in [
        (r#"{"x":1,"x":2}"#, "/x"),
        (r#"{"x":1,"\u0078":2}"#, "/x"),
        (r#"{"selected":1,"other":{"x":1,"x":2}}"#, "/selected"),
        ("[1]", "/01"),
        ("[1]", "/-"),
        ("[1]", "/1"),
        ("[1]", "/-1"),
        ("[1]", "/+0"),
        ("[1]", "/9999999999999999999999999999999999"),
        (r#"{"x":1}"#, "/missing"),
        (r#"{"x":1}"#, "/x/child"),
        ("null", "/"),
        ("{}", "#"),
        ("{}", "/bad~"),
        ("{}", "/bad~2"),
        ("", ""),
        ("[1,]", ""),
        (r#"{"x":1,}"#, ""),
        ("01", ""),
        ("1e", ""),
        ("+1", ""),
        ("NaN", ""),
        ("true false", ""),
        (r#""\uD800""#, ""),
        (r#"{"bad":"\uDC00","ok":1}"#, "/ok"),
        (r#"{"\uD800":1}"#, ""),
    ] {
        assert!(
            select_json_lexical_utf8(source, pointer, &Control::none()).is_err(),
            "{source} {pointer}"
        );
    }
    assert_eq!(selected(r#"{"\uD83D\uDE80":7}"#, "/🚀").utf8, "7");
    assert_eq!(selected(r#"{"\u0000":7}"#, "/\0").utf8, "7");
}

#[test]
fn iterative_selection_agrees_with_an_independent_value_pointer_walk() {
    fn document(seed: u64, depth: usize) -> serde_json::Value {
        use serde_json::{Value, json};
        if depth == 0 {
            return match seed % 5 {
                0 => Value::Null,
                1 => json!(seed.is_multiple_of(2)),
                2 => json!(seed % 100_000),
                3 => json!(format!("Café/{seed}~\n\"")),
                _ => json!(format!("e\u{301}🚀{seed}")),
            };
        }
        if seed.is_multiple_of(2) {
            Value::Array(
                (0..3)
                    .map(|index| document(seed.wrapping_mul(17).wrapping_add(index), depth - 1))
                    .collect(),
            )
        } else {
            let keys = ["", "a/b", "m~n", "\"\\", "🚀", "\0"];
            Value::Object(
                (0..3)
                    .map(|index| {
                        let key = keys[(seed as usize + index) % keys.len()];
                        (
                            key.to_owned(),
                            document(seed.wrapping_mul(13).wrapping_add(index as u64), depth - 1),
                        )
                    })
                    .collect(),
            )
        }
    }
    fn paths(value: &serde_json::Value, path: String, result: &mut Vec<String>) {
        result.push(path.clone());
        match value {
            serde_json::Value::Array(array) => {
                for (index, child) in array.iter().enumerate() {
                    paths(child, format!("{path}/{index}"), result);
                }
            }
            serde_json::Value::Object(object) => {
                for (key, child) in object {
                    let token = key.replace('~', "~0").replace('/', "~1");
                    paths(child, format!("{path}/{token}"), result);
                }
            }
            _ => {}
        }
    }
    for seed in 0..16 {
        let value = document(seed, 3);
        let mut pointers = Vec::new();
        paths(&value, String::new(), &mut pointers);
        for source in [
            serde_json::to_string(&value).unwrap(),
            serde_json::to_string_pretty(&value).unwrap(),
        ] {
            let pointer_refs: Vec<_> = pointers.iter().map(String::as_str).collect();
            let batch =
                select_json_lexical_utf8_batch(&source, &pointer_refs, &Control::none()).unwrap();
            for (pointer, batched) in pointers.iter().zip(batch) {
                let selected = selected(&source, pointer);
                assert_eq!(selected, batched);
                let actual: serde_json::Value = serde_json::from_str(selected.utf8).unwrap();
                assert_eq!(
                    Some(&actual),
                    value.pointer(pointer),
                    "seed {seed}, pointer {pointer:?}"
                );
            }
        }
    }
}

#[test]
fn batched_pointers_preserve_duplicates_parent_child_and_output_order() {
    let source = r#"{ "array": [{"a/b":1}, {"a/b":2}], "~":7 }"#;
    let pointers = [
        "/array/1",
        "",
        "/array/1",
        "/~0",
        "/array/0/a~1b",
        "/array/1/a~1b",
    ];
    JSON_REVISION_VALIDATIONS.with(|count| count.set(0));
    let values = select_json_lexical_utf8_batch(source, &pointers, &Control::none()).unwrap();
    assert_eq!(JSON_REVISION_VALIDATIONS.with(std::cell::Cell::get), 1);
    assert_eq!(
        values.iter().map(|value| value.utf8).collect::<Vec<_>>(),
        [r#"{"a/b":2}"#, source, r#"{"a/b":2}"#, "7", "1", "2"]
    );
    assert_eq!(values[0].utf8.as_ptr(), values[2].utf8.as_ptr());
    for pointers in [
        ["/array/0", "/missing"],
        ["/array/0", "/array/01"],
        ["/array/0", "/bad~2"],
    ] {
        assert!(select_json_lexical_utf8_batch(source, &pointers, &Control::none()).is_err());
    }
    assert!(
        select_json_lexical_utf8_batch(r#"{"x":1,"x":2}"#, &["", "/x"], &Control::none()).is_err()
    );
    assert!(
        select_json_lexical_utf8_batch(source, &[], &Control::none())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn repeated_deep_pointers_release_temporary_tokens_and_keep_the_shared_trie() {
    let source = format!("{}0{}", "{\"\":".repeat(1024), "}".repeat(1024));
    let pointer = "/".repeat(1024);
    let pointers = vec![pointer.as_str(); 2000];
    let values = select_json_lexical_utf8_batch(&source, &pointers, &Control::none()).unwrap();
    assert_eq!(values.len(), 2000);
    assert!(values.iter().all(|value| value.utf8 == "0"));
    let mut once = Memory::<Error>::new(0, MEMORY_LIMIT).unwrap();
    let one = pointer_trie(&[&pointer], &mut once, &Control::none()).unwrap();
    let mut repeated = Memory::<Error>::new(0, MEMORY_LIMIT).unwrap();
    let many = pointer_trie(&pointers, &mut repeated, &Control::none()).unwrap();
    assert_eq!(one.len(), 1025);
    assert_eq!(many.len(), one.len());
    assert!(repeated.used() < once.used() + pointers.len() * 64);
    let source = format!("{}0{}", "{\"é/x~\":".repeat(1024), "}".repeat(1024));
    let pointer = "/é~1x~0".repeat(1024);
    let values =
        select_json_lexical_utf8_batch(&source, &vec![pointer.as_str(); 200], &Control::none())
            .unwrap();
    assert_eq!(values.len(), 200);
    assert!(values.iter().all(|value| value.utf8 == "0"));
}

#[test]
fn unique_and_duplicate_escaped_unicode_tokens_keep_exact_owned_keys() {
    let source = format!(
        "{{{}}}",
        (0..64)
            .map(|index| format!("\"é/{index}~\":{index}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let pointers: Vec<_> = (0..128)
        .map(|index| format!("/é~1{}~0", index % 64))
        .collect();
    let references: Vec<_> = pointers.iter().map(String::as_str).collect();
    let values = select_json_lexical_utf8_batch(&source, &references, &Control::none()).unwrap();
    for (index, value) in values.iter().enumerate() {
        assert_eq!(value.utf8, (index % 64).to_string());
    }
}

#[test]
fn cancellation_during_trie_insertion_stops_at_the_next_edge() {
    let pointer = "/".repeat(120_000);
    let control = Control::none();
    TRIE_INSERTIONS.with(|steps| steps.set(0));
    CANCEL_TRIE_AT.with(|target| target.set(Some(256)));
    let result = select_json_lexical_utf8("{}", &pointer, &control);
    CANCEL_TRIE_AT.with(|target| target.set(None));
    let steps = TRIE_INSERTIONS.with(std::cell::Cell::get);
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(steps, 256);
}

#[test]
fn checked_json_reads_preserve_cancellation_and_deadline_errors() {
    let control = Control::none();
    let mut reader = ControlledRead {
        bytes: b"true",
        until_check: 0,
        control: &control,
        failure: None,
    };
    let mut one = [0];
    assert_eq!(reader.read(&mut one).unwrap(), 1);
    control.cancel.cancel();
    reader.until_check = 0;
    assert!(reader.read(&mut one).is_err());
    assert!(matches!(reader.failure, Some(Error::Cancelled)));
    let control = Control {
        deadline: Some(std::time::Instant::now()),
        ..Control::none()
    };
    assert!(matches!(
        select_json_lexical_utf8("{}", "", &control),
        Err(Error::Timeout)
    ));
}

#[test]
fn reference_nesting_memory_input_and_control_bounds_are_enforced() {
    let at_limit = format!(
        "{}0{}",
        "[".repeat(nesting::MAX_ELEMENTS),
        "]".repeat(nesting::MAX_ELEMENTS)
    );
    assert_eq!(selected(&at_limit, "").utf8, at_limit);
    let too_deep = format!("[{at_limit}]");
    assert!(select_json_lexical_utf8(&too_deep, "", &Control::none()).is_err());
    let source = " ".repeat(RecordKey::MAX_BYTES + 1);
    assert!(matches!(
        select_json_lexical_utf8(&source, "", &Control::none()),
        Err(Error::BudgetExceeded(Budget {
            kind: BudgetKind::DecompressedBytes,
            ..
        }))
    ));
    let pointer = "/".repeat(1_500_000);
    assert!(matches!(
        select_json_lexical_utf8("{}", &pointer, &Control::none()),
        Err(Error::BudgetExceeded(Budget {
            kind: BudgetKind::Memory,
            ..
        }))
    ));
    let control = Control::none();
    control.cancel.cancel();
    assert!(matches!(
        select_json_lexical_utf8("{}", "", &control),
        Err(Error::Cancelled)
    ));
    let mut memory = Memory::new(MEMORY_LIMIT, MEMORY_LIMIT).unwrap();
    assert!(matches!(
        memory.add(1),
        Err(Error::BudgetExceeded(Budget {
            kind: BudgetKind::Memory,
            ..
        }))
    ));
}

#[test]
fn tight_budget_refuses_grammar_validation_scratch_before_parsing() {
    // A shallow root document whose traversal requires well under 1 KiB, so a 2 KiB
    // budget would succeed without `VALIDATE_SCRATCH_BYTES` (4 KiB) admission and
    // fails strictly at grammar-scratch admission.
    let shallow = r#"{"a":1}"#;
    let tight_limit = 2048;
    assert!(matches!(
        select_json_lexical_utf8_batch_optional(shallow, &[""], tight_limit, &Control::none()),
        Err(Error::BudgetExceeded(Budget {
            kind: BudgetKind::Memory,
            ..
        }))
    ));
    // Adding room for grammar scratch succeeds.
    let enough = tight_limit + VALIDATE_SCRATCH_BYTES;
    let out =
        select_json_lexical_utf8_batch_optional(shallow, &[""], enough, &Control::none()).unwrap();
    assert_eq!(out[0].as_ref().unwrap().utf8, shallow);
}
