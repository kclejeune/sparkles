//! JSON shared by the editor and the server. Adapters supply their own
//! admission limits, offset indexes and transport-specific error details.

use crate::lint::{self, LintError, LintOptions};
use crate::options::{self, Value};
use crate::{Detection, FormatError, Formatted, Language, Options, byte_to_utf16, utf16_to_byte};
use serde_json::{Value as J, json};

/// A bad entry of a JSON `options` object: the option's camelCase name (`None` when the
/// object itself is wrong) and what is wrong with it.
pub struct JsonOptionError {
    pub option: Option<String>,
    pub message: String,
}

/// Request keys must use the camelCase spelling even when the value is null.
pub fn option_key(name: &str) -> Result<&'static str, JsonOptionError> {
    options::KEYS
        .iter()
        .find(|(_, camel)| *camel == name)
        .map(|(kebab, _)| *kebab)
        .ok_or_else(|| JsonOptionError {
            option: Some(name.into()),
            message: "unknown option".into(),
        })
}

/// Apply a JSON `options` object with camelCase keys (`POST /$/format`, the MCP `format`
/// tool) to `o`. `null` values are skipped.
pub fn json_options(v: &serde_json::Value, o: &mut Options) -> Result<(), JsonOptionError> {
    let Some(obj) = v.as_object() else {
        return Err(JsonOptionError {
            option: None,
            message: "`options` must be an object".into(),
        });
    };
    let bad = |name: &str, message: String| JsonOptionError {
        option: Some(name.to_string()),
        message,
    };
    for (name, v) in obj {
        let key = option_key(name)?;
        let value = match v {
            J::Null => continue,
            J::Bool(b) => Value::Bool(*b),
            J::Number(n) => match n.as_i64() {
                Some(i) => Value::Int(i),
                None => Value::Str(n.to_string()),
            },
            J::String(s) => Value::Str(s.clone()),
            J::Array(groups) => {
                let groups: Option<Vec<Vec<String>>> = groups
                    .iter()
                    .map(|g| {
                        g.as_array()?
                            .iter()
                            .map(|l| l.as_str().map(str::to_string))
                            .collect()
                    })
                    .collect();
                match groups {
                    Some(g) => Value::Groups(g),
                    None => {
                        return Err(bad(
                            name,
                            "expected an array of arrays of prefix labels".into(),
                        ));
                    }
                }
            }
            J::Object(_) => Value::Str(v.to_string()),
        };
        options::set(o, key, value).map_err(|e| bad(name, e.message))?;
    }
    Ok(())
}

/// HTTP sends the status separately. The browser embeds it in the error object.
#[derive(Debug)]
pub struct Error {
    pub status: u16,
    pub body: J,
}

fn error(status: u16, message: &str, code: Option<&str>) -> Error {
    let mut body = json!({ "error": message });
    if let Some(code) = code {
        body["code"] = json!(code);
    }
    Error { status, body }
}

pub fn bad_request(message: impl AsRef<str>) -> Error {
    error(400, message.as_ref(), Some("bad-request"))
}

impl From<JsonOptionError> for Error {
    fn from(e: JsonOptionError) -> Self {
        let Some(name) = e.option else {
            return bad_request(e.message);
        };
        let mut err = bad_request(format!("{name}: {}", e.message));
        err.body["option"] = J::String(name);
        err
    }
}

pub fn rdf_xml() -> Error {
    error(415, crate::RDF_XML_MESSAGE, None)
}

fn document<'a>(body: &'a J, action: &str) -> Result<&'a str, Error> {
    if !body.is_object() {
        return Err(bad_request("expected a JSON object"));
    }
    body.get("text")
        .and_then(J::as_str)
        .ok_or_else(|| bad_request(format!("expected `text`, the document to {action}")))
}

fn name(body: &J) -> Result<Option<&str>, Error> {
    match body.get("language") {
        None | Some(J::Null) => Ok(None),
        Some(J::String(n)) => Ok(Some(n)),
        Some(_) => Err(bad_request("`language` must be a string")),
    }
}

/// An explicit name wins over the media type, followed by text detection.
pub fn language(
    name: Option<&str>,
    by_type: Option<Language>,
    text: &str,
    reject_xml: fn() -> Error,
) -> Result<Language, Error> {
    if let Some(name) = name {
        if name.eq_ignore_ascii_case("rdfxml") {
            return Err(reject_xml());
        }
        return Language::from_name(name).ok_or_else(|| {
            bad_request(format!(
                "unknown language '{name}': sparql, turtle, trig, ntriples, nquads, jsonld or shaclc"
            ))
        });
    }
    if let Some(l) = by_type {
        return Ok(l);
    }
    match crate::detect(None, text) {
        Detection::Lang(l) => Ok(l),
        Detection::RdfXml => Err(reject_xml()),
        _ => Err(bad_request(
            "cannot tell the language of the text: set `language`",
        )),
    }
}

/// Apply the body over any options and language from the query string.
pub fn format_request<'a>(
    body: &'a J,
    query_language: Option<&str>,
    opts: &mut Options,
) -> Result<(&'a str, Language), Error> {
    let text = document(body, "format")?;
    if let Some(o) = body.get("options") {
        json_options(o, opts)?;
    }
    let language = language(name(body)?.or(query_language), None, text, rdf_xml)?;
    opts.cursor = match body.get("cursorOffset") {
        None | Some(J::Null) => None,
        Some(v) => {
            let units = v
                .as_u64()
                .ok_or_else(|| bad_request("`cursorOffset` must be a non-negative integer"))?;
            Some(
                utf16_to_byte(text, units)
                    .ok_or_else(|| bad_request("`cursorOffset` is beyond the end of the text"))?,
            )
        }
    };
    Ok((text, language))
}

pub struct LintRequest<'a> {
    pub text: &'a str,
    pub language: Language,
    pub opts: LintOptions,
    pub fix: bool,
}

/// HTTP lint has a distinct unsupported-language error for RDF/XML.
pub fn lint_request(body: &J, reject_xml: fn() -> Error) -> Result<LintRequest<'_>, Error> {
    let text = document(body, "lint")?;
    let language = language(name(body)?, None, text, reject_xml)?;
    let mut opts = LintOptions::default();
    match body.get("rules") {
        None | Some(J::Null) => {}
        Some(J::Object(rules)) => {
            for (rule, level) in rules {
                let level = level.as_str().ok_or_else(|| {
                    bad_request(format!("{rule}: expected a severity or \"off\""))
                })?;
                opts.set(rule, level).map_err(bad_request)?;
            }
        }
        Some(_) => return Err(bad_request("`rules` must be an object")),
    }
    let fix = match body.get("fix") {
        None | Some(J::Null) => false,
        Some(J::Bool(b)) => *b,
        Some(_) => return Err(bad_request("`fix` must be true or false")),
    };
    Ok(LintRequest {
        text,
        language,
        opts,
        fix,
    })
}

pub fn formatted(f: &Formatted) -> J {
    let warnings: Vec<J> = f
        .warnings
        .iter()
        .map(
            |w| json!({ "code": w.code, "message": w.message, "line": w.line, "column": w.column }),
        )
        .collect();
    json!({
        "cursorOffset": f.cursor.map(|c| byte_to_utf16(&f.text, c)),
        "text": f.text,
        "changed": f.changed,
        "language": f.language.name(),
        "warnings": warnings,
    })
}

/// Build the offset index on the text the findings describe, after any fixes.
pub fn lint_response(
    text: &str,
    language: Language,
    opts: &LintOptions,
    fix: bool,
    diagnostics: impl FnOnce(&str, &[lint::Diagnostic]) -> Result<Vec<J>, LintError>,
) -> Result<J, LintError> {
    if fix {
        let f = lint::fix(text, language, opts)?;
        Ok(json!({
            "language": language.name(),
            "diagnostics": diagnostics(&f.text, &f.diagnostics)?,
            "text": f.text,
            "applied": f.applied,
        }))
    } else {
        let l = lint::lint(text, language, opts)?;
        Ok(json!({
            "language": language.name(),
            "diagnostics": diagnostics(text, &l.diagnostics)?,
        }))
    }
}

/// A finding as `POST /$/lint` writes it: lines and columns as `sparkles lint` prints
/// them, and `from`/`to` in UTF-16 code units. The fix is there only for rules whose
/// fixes are safe.
pub fn diagnostic(d: &lint::Diagnostic, u16: impl Fn(usize) -> usize) -> J {
    let mut j = json!({
        "rule": d.rule,
        "severity": d.severity.name(),
        "message": d.message,
        "line": d.line,
        "column": d.column,
        "endLine": d.end_line,
        "endColumn": d.end_column,
        "from": u16(d.start),
        "to": u16(d.end),
    });
    if let Some(f) = d
        .fix
        .as_ref()
        .filter(|_| lint::rule(d.rule).is_some_and(|r| r.safe_fix))
    {
        j["fix"] = json!({
            "title": f.title,
            "edits": f.edits.iter().map(|e| json!({
                "from": u16(e.start),
                "to": u16(e.end),
                "insert": e.insert,
            })).collect::<Vec<J>>(),
        });
    }
    j
}

/// The endpoint's answer to a linting error.
pub fn lint_error(e: &LintError) -> Error {
    let status = match e {
        LintError::UnsupportedLanguage(_) => 415,
        LintError::Timeout => 408,
        LintError::TooLarge => 413,
        LintError::UnsafeFix => 422,
    };
    error(status, &e.to_string(), Some(e.code()))
}

/// The endpoint's answer to a formatting error.
pub fn format_error(e: &FormatError, lang: Language) -> Error {
    match e {
        FormatError::Syntax {
            message,
            line,
            column,
            ..
        } => {
            // the head of the parser's message; the whole of it in `detail`
            let short = short_message(message);
            let mut j = error(
                400,
                &format!(
                    "{} syntax error at line {line}, column {column}: {short}",
                    lang.display_name()
                ),
                Some("syntax"),
            );
            j.body["line"] = json!(line);
            j.body["column"] = json!(column);
            j.body["language"] = json!(lang.name());
            if short != message.trim() {
                j.body["detail"] = json!(message);
            }
            j
        }
        FormatError::UnsupportedLanguage { message, .. } => error(415, message, None),
        FormatError::Timeout => error(408, &e.to_string(), None),
        FormatError::TooLarge => error(413, &e.to_string(), None),
        FormatError::Unsupported { .. } | FormatError::Unsafe { .. } => {
            error(422, &e.to_string(), Some(e.code()))
        }
    }
}

/// A parser message cut to its first line and about 120 characters, at a list separator,
/// as the endpoint and `sparkles fmt` print it (spargebra lists every token it expected).
pub fn short_message(message: &str) -> String {
    const MAX: usize = 120;
    let message = message.trim();
    let first = message.lines().next().unwrap_or("").trim_end();
    if first.len() == message.len() && first.chars().count() <= MAX {
        return first.to_string();
    }
    let end = first
        .char_indices()
        .nth(MAX)
        .map_or(first.len(), |(i, _)| i);
    let head = &first[..end];
    match head.rfind(", ") {
        Some(i) if i > 0 => format!("{}, …", &head[..i]),
        _ => format!("{}…", head.trim_end()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_is_exposed_only_for_a_known_safe_rule() {
        let text = "<urn:s> <urn:p> \"😀\"@EN .\n";
        let mut finding = lint::lint(text, Language::NTriples, &LintOptions::default())
            .unwrap()
            .diagnostics
            .remove(0);
        let offset = |b| byte_to_utf16(text, b);
        let edit = &diagnostic(&finding, offset)["fix"]["edits"][0];
        assert_eq!(edit["insert"], "@en");
        assert_eq!(edit["from"], offset(text.find('@').unwrap()));

        // Even if a producer attaches the same edit to another rule, the
        // protocol must withhold it unless the registry marks that rule safe.
        for rule in ["syntax", "unknown-rule"] {
            finding.rule = rule;
            assert!(diagnostic(&finding, offset).get("fix").is_none());
        }
    }
}
