//! Lexical forms of JSON values: the JSON Canonicalization Scheme (RFC 8785) and XSD
//! numbers.

use super::value::Map;
use serde_json::{Number, Value};
use std::fmt::Write;

/// The canonical text of a value. Integers beyond the range that a double holds exactly
/// keep all their digits, where the scheme would round them.
pub(super) fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_value(value, &mut out);
    out
}

/// At least the length of the canonical text of a value, with the lists of map entries that
/// writing it sorts.
pub(super) fn canonical_size(value: &Value) -> u64 {
    match value {
        // the longest numbers have 21 digits, or 17 after five zeros
        Value::Null | Value::Bool(_) | Value::Number(_) => 32,
        Value::String(s) => string_size(s),
        Value::Array(a) => 2 + a.iter().map(|v| canonical_size(v) + 1).sum::<u64>(),
        Value::Object(m) => {
            let entry = |(k, v): (&String, &Value)| {
                string_size(k) + canonical_size(v) + 2 + size_of::<(&String, &Value)>() as u64
            };
            2 + m.iter().map(entry).sum::<u64>()
        }
    }
}

fn string_size(s: &str) -> u64 {
    let escaped = s.bytes().map(|b| match b {
        b'"' | b'\\' => 2,
        b if b < b' ' => 6,
        _ => 1,
    });
    2 + escaped.sum::<u64>()
}

fn write_value(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => write_number(n, out),
        Value::String(s) => write_string(s, out),
        Value::Array(a) => {
            out.push('[');
            for (i, v) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(v, out);
            }
            out.push(']');
        }
        Value::Object(m) => write_map(m, out),
    }
}

fn write_map(map: &Map, out: &mut String) {
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    out.push('{');
    for (i, (k, v)) in entries.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_string(k, out);
        out.push(':');
        write_value(v, out);
    }
    out.push('}');
}

fn write_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A number as ECMAScript writes it.
fn write_number(n: &Number, out: &mut String) {
    let f = match n.as_f64() {
        Some(f) if n.is_f64() => f,
        _ => {
            let _ = write!(out, "{n}");
            return;
        }
    };
    if f == 0.0 {
        out.push('0');
        return;
    }
    if f < 0.0 {
        out.push('-');
    }
    let text = format!("{:e}", f.abs());
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let digits = mantissa.replace('.', "");
    let exponent: i32 = exponent.parse().unwrap_or(0);
    // the position of the decimal point in the digits
    let point = exponent + 1;
    let zeros = |n: i32| "0".repeat(n.max(0) as usize);
    let len = digits.len() as i32;
    if (len..=21).contains(&point) {
        out.push_str(&digits);
        out.push_str(&zeros(point - len));
    } else if (1..=21).contains(&point) {
        let (whole, fraction) = digits.split_at(point as usize);
        let _ = write!(out, "{whole}.{fraction}");
    } else if (-5..=0).contains(&point) {
        let _ = write!(out, "0.{}{digits}", zeros(-point));
    } else {
        let _ = write!(out, "{mantissa}e{exponent:+}");
    }
}

/// The canonical `xsd:double` of a finite number, such as `5.5E0`.
pub(super) fn xsd_double(f: f64) -> String {
    let text = format!("{f:E}");
    match text.split_once('E') {
        Some((mantissa, exponent)) if !mantissa.contains('.') => {
            format!("{mantissa}.0E{exponent}")
        }
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_follow_ecmascript() {
        for (number, text) in [
            (json!(0.0), "0"),
            (json!(-0.0), "0"),
            (json!(1.0), "1"),
            (json!(-1.5), "-1.5"),
            (json!(1e20), "100000000000000000000"),
            (json!(1e21), "1e+21"),
            (json!(1.25e30), "1.25e+30"),
            (json!(0.000001), "0.000001"),
            (json!(1.5e-7), "1.5e-7"),
            (json!(333333333.3333333), "333333333.3333333"),
            (json!(9007199254740993_i64), "9007199254740993"),
        ] {
            assert_eq!(canonical_json(&number), text);
            assert!(canonical_size(&number) >= text.len() as u64);
        }
        // the parser rounds to the nearest double
        let parsed = serde_json::from_str("333333333.33333329").unwrap();
        assert_eq!(canonical_json(&parsed), "333333333.3333333");
    }

    #[test]
    fn keys_sort_by_utf16_code_units() {
        // U+1F600 is above U+FB33 as a code point and below it in UTF-16
        let value = json!({"\u{fb33}": 1, "\u{1f600}": 2, "a": [null, true, "\u{7}\n\"é"]});
        assert!(canonical_size(&value) >= canonical_json(&value).len() as u64);
        assert_eq!(
            canonical_json(&value),
            "{\"a\":[null,true,\"\\u0007\\n\\\"é\"],\"\u{1f600}\":2,\"\u{fb33}\":1}"
        );
    }

    #[test]
    fn doubles_have_a_fraction_and_an_exponent() {
        assert_eq!(xsd_double(5.5), "5.5E0");
        assert_eq!(xsd_double(1e21), "1.0E21");
        assert_eq!(xsd_double(-0.001), "-1.0E-3");
    }
}
