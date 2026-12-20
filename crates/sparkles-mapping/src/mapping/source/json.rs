//! JSON and JSON Lines sources (spec F19 §4.2). The iterator is a JSONPath and each
//! match is one iteration. References are JSONPaths relative to the match, and a
//! reference that matches several values gives one value each. A JSON document is
//! parsed whole, up to a size limit. JSON Lines is read one line at a time, with the
//! iterator applied to each line, so its memory stays flat.

use super::{Cell, Dt, Row, RowSource, check_file};
use crate::mapping::RunOptions;
use crate::mapping::jsonpath::Path as JPath;
use serde_json::Value as J;
use sparkles_core::error::{Error, Result};
use std::borrow::Cow;
use std::io::BufRead;
use std::path::PathBuf;

pub(super) struct JsonSource {
    path: PathBuf,
    name: String,
    lines: bool,
    iterator: JPath,
    refs: Vec<JPath>,
    names: Vec<String>,
    opts: RunOptions,
}

impl JsonSource {
    pub(super) fn new(
        path: PathBuf,
        name: &str,
        lines: bool,
        iterator: Option<&str>,
        refs: &[String],
        opts: &RunOptions,
    ) -> Result<JsonSource> {
        check_file(&path, name)?;
        let bad = |e: String| Error::invalid(format!("{name}: {e}"));
        let iterator = JPath::parse(iterator.unwrap_or("$")).map_err(bad)?;
        let names = refs;
        let refs = refs
            .iter()
            .map(|r| JPath::parse(r).map_err(bad))
            .collect::<Result<Vec<_>>>()?;
        Ok(JsonSource {
            path,
            name: name.to_string(),
            lines,
            iterator,
            refs,
            names: names.to_vec(),
            opts: opts.clone(),
        })
    }
}

/// Consume each event once. The DOM stores indices into an owned number
/// table so the input buffer can be released before JSONPath evaluation.
fn document(
    bytes: &[u8],
    opts: &RunOptions,
    location: impl Fn() -> String,
) -> Result<(J, Vec<Box<str>>)> {
    use json_event_parser::{JsonEvent, SliceJsonParser};
    enum Frame {
        Array(Vec<J>),
        Object(serde_json::Map<String, J>, Option<String>),
    }
    let invalid = |message: &str| Error::invalid(format!("{}: {message}", location()));
    let mut parser = SliceJsonParser::new(bytes);
    let mut numbers = Vec::new();
    let mut stack = Vec::new();
    let mut root = None;
    for i in 0usize.. {
        if i.is_multiple_of(1024)
            && let Some(check) = &opts.check
        {
            check()?;
        }
        let event = parser.parse_next().map_err(|e| invalid(&e.to_string()))?;
        let value = match event {
            JsonEvent::StartArray | JsonEvent::StartObject => {
                if stack.len() >= 128 {
                    return Err(invalid("JSON recursion limit exceeded"));
                }
                stack.push(if matches!(event, JsonEvent::StartArray) {
                    Frame::Array(Vec::new())
                } else {
                    Frame::Object(serde_json::Map::new(), None)
                });
                continue;
            }
            JsonEvent::ObjectKey(key) => {
                let Some(Frame::Object(_, pending)) = stack.last_mut() else {
                    return Err(invalid("unexpected object key"));
                };
                *pending = Some(key.into_owned());
                continue;
            }
            JsonEvent::EndArray | JsonEvent::EndObject => match stack.pop() {
                Some(Frame::Array(items)) => J::Array(items),
                Some(Frame::Object(fields, _)) => J::Object(fields),
                None => return Err(invalid("unexpected end of container")),
            },
            JsonEvent::String(s) => J::String(s.into_owned()),
            JsonEvent::Boolean(b) => J::Bool(b),
            JsonEvent::Null => J::Null,
            JsonEvent::Number(token) => {
                let index = numbers.len();
                numbers.push(token.into_owned().into_boxed_str());
                J::from(index)
            }
            JsonEvent::Eof => break,
        };
        match stack.last_mut() {
            Some(Frame::Array(items)) => items.push(value),
            Some(Frame::Object(fields, key)) => {
                fields.insert(
                    key.take().ok_or_else(|| invalid("missing object key"))?,
                    value,
                );
            }
            None if root.is_none() => root = Some(value),
            None => return Err(invalid("multiple JSON values")),
        }
    }
    Ok((root.ok_or_else(|| invalid("missing JSON value"))?, numbers))
}

struct JsonRow<'r> {
    numbers: &'r [Box<str>],
    node: &'r J,
    refs: &'r [JPath],
    names: &'r [String],
    pos: &'r dyn Fn() -> String,
}

/// The value of a JSON node: none for `null`. An array or an object is not a value
/// (RML-Core): a reference selects the items of an array with `[*]`.
fn push<'a>(
    v: &'a J,
    numbers: &'a [Box<str>],
    out: &mut Vec<Cell<'a>>,
) -> std::result::Result<(), ()> {
    match v {
        J::Null => {}
        J::Bool(b) => out.push(Cell {
            lex: Cow::Borrowed(if *b { "true" } else { "false" }),
            dt: Dt::Boolean,
        }),
        J::Number(n) => {
            let lex = numbers[n.as_u64().unwrap() as usize].as_ref();
            let dt = if lex.contains(['e', 'E']) {
                Dt::Double
            } else if lex.contains('.') {
                Dt::Decimal
            } else {
                Dt::Integer
            };
            out.push(Cell {
                lex: Cow::Borrowed(lex),
                dt,
            });
        }
        J::String(s) => out.push(Cell::str(s)),
        J::Array(_) | J::Object(_) => return Err(()),
    }
    Ok(())
}

impl Row for JsonRow<'_> {
    fn get<'a>(&'a self, r: usize, out: &mut Vec<Cell<'a>>) -> Result<()> {
        for v in self.refs[r].select_with_numbers(self.node, self.numbers) {
            if push(v, self.numbers, out).is_err() {
                return Err(Error::invalid(format!(
                    "{}: the reference {:?} selects a JSON {}, not a value; select the items of an array with [*]",
                    (self.pos)(),
                    self.names[r],
                    if v.is_array() { "array" } else { "object" }
                )));
            }
        }
        Ok(())
    }

    fn position(&self) -> String {
        (self.pos)()
    }
}

impl RowSource for JsonSource {
    fn scan(&mut self, f: &mut dyn FnMut(&dyn Row) -> Result<()>) -> Result<()> {
        let input = crate::tabular::open(&self.path, self.opts.max_decompressed)?;
        let name = self.name.clone();
        let io = |e: std::io::Error| Error::invalid(format!("{name}: {e}"));
        let mut n = 0u64;
        if self.lines {
            let mut r = std::io::BufReader::with_capacity(1 << 20, input);
            let mut ln = 0u64;
            loop {
                if let Some(check) = &self.opts.check {
                    check()?;
                }
                let mut line = String::new();
                if r.read_line(&mut line).map_err(io)? == 0 {
                    break;
                }
                ln += 1;
                if line.trim().is_empty() {
                    continue;
                }
                let (doc, numbers) = document(line.as_bytes(), &self.opts, || {
                    format!("{}: line {ln}", self.name)
                })?;
                drop(line);
                for node in self.iterator.select_with_numbers(&doc, &numbers) {
                    n += 1;
                    if n.is_multiple_of(65_536)
                        && let Some(c) = &self.opts.check
                    {
                        c()?;
                    }
                    let k = n;
                    let pos = || format!("{}, line {ln}, iteration {k}", self.name);
                    f(&JsonRow {
                        numbers: &numbers,
                        node,
                        refs: &self.refs,
                        names: &self.names,
                        pos: &pos,
                    })?;
                }
            }
            return Ok(());
        }
        let limit = self.opts.max_json_bytes;
        let mut bytes = Vec::new();
        use std::io::Read;
        let mut reader = input.take(limit.saturating_add(1));
        let mut buffer = [0u8; 65536];
        loop {
            if let Some(check) = &self.opts.check {
                check()?;
            }
            let read = reader.read(&mut buffer).map_err(io)?;
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..read]);
        }
        if bytes.len() as u64 > limit {
            return Err(Error::invalid(format!(
                "{}: the JSON document is larger than {}; JSON Lines is read one line at a time, or raise --max-json-mb",
                self.name,
                sparkles_core::error::human_bytes(limit)
            )));
        }
        let (doc, numbers) = document(&bytes, &self.opts, || format!("{}: not JSON", self.name))?;
        drop(bytes);
        for node in self.iterator.select_with_numbers(&doc, &numbers) {
            n += 1;
            if n.is_multiple_of(65_536)
                && let Some(c) = &self.opts.check
            {
                c()?;
            }
            let k = n;
            let pos = || format!("{}, iteration {k}", self.name);
            f(&JsonRow {
                numbers: &numbers,
                node,
                refs: &self.refs,
                names: &self.names,
                pos: &pos,
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[test]
    fn json_events_check_cancellation_within_one_document() {
        let checked = AtomicBool::new(false);
        let options = RunOptions {
            check: Some(Arc::new(move || {
                if checked.swap(true, Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                Ok(())
            })),
            ..Default::default()
        };
        let input = format!("[{}0]", "0,".repeat(1024));
        assert!(matches!(
            document(input.as_bytes(), &options, String::new),
            Err(Error::Cancelled)
        ));
        for invalid in ["[", "{} []", "", "{\"x\":}", "1."] {
            assert!(
                document(invalid.as_bytes(), &Default::default(), String::new).is_err(),
                "{invalid}"
            );
        }
    }
}
