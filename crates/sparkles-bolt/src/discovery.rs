//! The server-level statements that client tools send when they connect (spec F29 §8.2).

use crate::packstream::Value;
use crate::status::{Failure, Status};
use std::sync::Arc;

/// The version of Neo4j whose clients the bridge serves.
pub const COMPATIBLE: &str = "5.26.0";

const COMPONENTS: &[&str] = &["name", "versions", "edition"];
const DATABASES: &[&str] = &[
    "name",
    "type",
    "aliases",
    "access",
    "address",
    "role",
    "writer",
    "requestedStatus",
    "currentStatus",
    "statusMessage",
    "default",
    "home",
    "constituents",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    /// `CALL dbms.components()`
    Components,
    /// `SHOW DATABASES`
    Databases,
    /// `SHOW DATABASE name`
    Database(String),
    /// `SHOW DEFAULT DATABASE` and `SHOW HOME DATABASE`
    Default,
}

/// A statement that the bridge answers, with the columns it asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    pub subject: Subject,
    pub columns: Vec<&'static str>,
}

/// A dataset that the caller can read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Database {
    pub name: Arc<str>,
    pub online: bool,
    /// why the dataset is not online
    pub message: String,
    /// whether it is the default database
    pub default: bool,
    /// whether it follows a primary
    pub replica: bool,
}

/// The words, quoted names and signs of a short statement, or `None` for a text that has
/// anything else.
fn tokens(text: &str) -> Option<Vec<(String, bool)>> {
    let mut out = Vec::new();
    let mut rest = text.trim_start();
    while let Some(c) = rest.chars().next() {
        // the longest statement names every column
        if out.len() > 40 {
            return None;
        }
        if let Some(t) = rest.strip_prefix("//") {
            rest = t.split_once('\n').map_or("", |(_, t)| t);
        } else if let Some(t) = rest.strip_prefix("/*") {
            rest = t.split_once("*/")?.1;
        } else if c == '`' {
            let (name, t) = rest[1..].split_once('`')?;
            out.push((name.to_string(), true));
            rest = t;
        } else if c.is_alphanumeric() || c == '_' {
            let end = rest
                .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '@')))
                .unwrap_or(rest.len());
            out.push((rest[..end].to_string(), false));
            rest = &rest[end..];
        } else if matches!(c, '(' | ')' | ',' | '*' | ';') {
            out.push((c.to_string(), false));
            rest = &rest[1..];
        } else {
            return None;
        }
        rest = rest.trim_start();
    }
    Some(out)
}

/// Read a statement of the bridge. `None` leaves the text to the Cypher compiler.
pub fn parse(text: &str) -> Option<Result<Statement, Failure>> {
    // most queries start with another word
    let first = text.trim_start();
    if !["CALL", "SHOW", "/"].iter().any(|w| {
        first
            .get(..w.len())
            .is_some_and(|f| f.eq_ignore_ascii_case(w))
    }) {
        return None;
    }
    let tokens = tokens(first)?;
    let mut rest = tokens.as_slice();
    if let [init @ .., (t, false)] = rest
        && t == ";"
    {
        rest = init;
    }
    let word = |t: &(String, bool), w: &str| !t.1 && t.0.eq_ignore_ascii_case(w);
    let (subject, all, rest) = match rest {
        [call, name, open, close, rest @ ..]
            if word(call, "CALL")
                && word(name, "dbms.components")
                && open.0 == "("
                && close.0 == ")" =>
        {
            (Subject::Components, COMPONENTS, rest)
        }
        [show, d, rest @ ..] if word(show, "SHOW") && word(d, "DATABASES") => {
            (Subject::Databases, DATABASES, rest)
        }
        [show, which, d, rest @ ..]
            if word(show, "SHOW")
                && (word(which, "DEFAULT") || word(which, "HOME"))
                && word(d, "DATABASE") =>
        {
            (Subject::Default, DATABASES, rest)
        }
        [show, d, name, rest @ ..]
            if word(show, "SHOW")
                && word(d, "DATABASE")
                && (name.1
                    || name
                        .0
                        .starts_with(|c: char| c.is_alphanumeric() || c == '_')) =>
        {
            (Subject::Database(name.0.clone()), DATABASES, rest)
        }
        _ => return None,
    };
    let columns = match rest {
        [] => all.to_vec(),
        [y, star] if word(y, "YIELD") && word(star, "*") => all.to_vec(),
        [y, list @ ..] if word(y, "YIELD") && !list.is_empty() => {
            let mut out = Vec::new();
            for (i, t) in list.iter().enumerate() {
                if i % 2 == 1 {
                    if !word(t, ",") {
                        return Some(Err(unsupported()));
                    }
                } else if let Some(c) = all.iter().find(|c| **c == t.0)
                    && !out.contains(c)
                {
                    out.push(*c);
                } else {
                    return Some(Err(Failure::new(
                        Status::Semantic,
                        format!(
                            "the statement yields no column '{}' or yields it twice",
                            t.0
                        ),
                    )));
                }
            }
            if list.len() % 2 == 0 {
                return Some(Err(unsupported()));
            }
            out
        }
        _ => return Some(Err(unsupported())),
    };
    Some(Ok(Statement { subject, columns }))
}

fn unsupported() -> Failure {
    Failure::new(
        Status::Unsupported,
        "this statement can only be followed by YIELD and the names of its columns",
    )
}

impl Statement {
    /// The rows of the answer. `databases` are those that the caller can read.
    pub fn rows(&self, version: &str, databases: &[Database], address: &str) -> Vec<Vec<Value>> {
        let text = |s: &str| Value::string(s);
        let pick = |all: &[&str], row: Vec<Value>| -> Vec<Value> {
            self.columns
                .iter()
                .filter_map(|c| {
                    let at = all.iter().position(|a| a == c)?;
                    row.get(at).cloned()
                })
                .collect()
        };
        if self.subject == Subject::Components {
            return [("Neo4j Kernel", COMPATIBLE), ("Sparkles", version)]
                .into_iter()
                .map(|(name, version)| {
                    let row = vec![
                        text(name),
                        Value::List(vec![text(version)]),
                        text("community"),
                    ];
                    pick(COMPONENTS, row)
                })
                .collect();
        }
        databases
            .iter()
            .filter(|d| match &self.subject {
                Subject::Database(name) => *d.name == **name,
                Subject::Default => d.default,
                _ => true,
            })
            .map(|d| {
                let row = vec![
                    Value::String(d.name.clone()),
                    text("standard"),
                    Value::List(vec![]),
                    text("read-only"),
                    text(address),
                    text(if d.replica { "secondary" } else { "primary" }),
                    Value::Boolean(false),
                    text("online"),
                    text(if d.online { "online" } else { "offline" }),
                    text(&d.message),
                    Value::Boolean(d.default),
                    Value::Boolean(d.default),
                    Value::List(vec![]),
                ];
                pick(DATABASES, row)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject(text: &str) -> Option<Subject> {
        parse(text).map(|r| r.unwrap().subject)
    }

    #[test]
    fn statements_are_recognized() {
        for (text, want) in [
            ("CALL dbms.components()", Subject::Components),
            ("call dbms.components ( ) ;", Subject::Components),
            ("SHOW DATABASES", Subject::Databases),
            ("  // hello\n/* x */ show databases;", Subject::Databases),
            ("SHOW DATABASE movies", Subject::Database("movies".into())),
            ("SHOW DATABASE `a b`", Subject::Database("a b".into())),
            ("SHOW DEFAULT DATABASE", Subject::Default),
            ("SHOW HOME DATABASE YIELD *", Subject::Default),
        ] {
            assert_eq!(subject(text), Some(want), "{text}");
        }
        for other in [
            "MATCH (n) RETURN n",
            "CALL db.labels()",
            "CALL dbms.procedures()",
            "SHOW INDEXES",
            "SHOW",
            "SHOW DATABASE",
            "",
            "/* open",
            "é",
        ] {
            assert!(parse(other).is_none(), "{other}");
        }
    }

    #[test]
    fn a_yield_picks_columns() {
        let s = parse("CALL dbms.components() YIELD versions, name")
            .unwrap()
            .unwrap();
        assert_eq!(s.columns, ["versions", "name"]);
        assert_eq!(
            s.rows("9.9", &[], ""),
            [
                vec![
                    Value::List(vec![Value::string("5.26.0")]),
                    Value::string("Neo4j Kernel")
                ],
                vec![
                    Value::List(vec![Value::string("9.9")]),
                    Value::string("Sparkles")
                ],
            ]
        );
        for bad in [
            "SHOW DATABASES YIELD nope",
            "SHOW DATABASES YIELD name, name",
            "SHOW DATABASES YIELD",
            "SHOW DATABASES YIELD name,",
            "SHOW DATABASES YIELD name type",
            "SHOW DATABASES WHERE name",
        ] {
            assert!(parse(bad).unwrap().is_err(), "{bad}");
        }
    }

    #[test]
    fn databases_are_rows() {
        let of = |name: &str, default: bool| Database {
            name: name.into(),
            online: !default,
            message: String::new(),
            default,
            replica: false,
        };
        let all = [of("a", false), of("b", true)];
        let names = |text: &str| {
            parse(text)
                .unwrap()
                .unwrap()
                .rows("", &all, "h:1")
                .into_iter()
                .map(|r| match &r[0] {
                    Value::String(s) => s.to_string(),
                    v => panic!("{v:?}"),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(names("SHOW DATABASES"), ["a", "b"]);
        assert_eq!(names("SHOW DATABASE a"), ["a"]);
        assert_eq!(names("SHOW DATABASE A"), [""; 0]);
        assert_eq!(names("SHOW DEFAULT DATABASE"), ["b"]);
        assert_eq!(
            names("SHOW DATABASES YIELD currentStatus"),
            ["online", "offline"]
        );
    }
}
