//! Parser and translator for ChaseBench tuple-generating dependencies (TGDs).
//!
//! ChaseBench scenarios express TGDs in the form:
//!
//! ```text
//! src_dept(X, Y), src_emp(Z, X) -> dept(X, Y), emp(Z, X, W) .
//! student(?s) -> advisor(?s, ?a), person(?a, "unknown") .
//! ```
//!
//! Supported features:
//! - Conjunctive bodies and conjunctive heads (multiple head atoms sharing existential
//!   variables).
//! - Per-rule variable scoping: bare identifiers (`X`, `x1`), `?var` variables, and
//!   explicit `!var` existentials (rejected in bodies and when bound by body).
//! - Constants: single- or double-quoted string literals (with escape handling), `<IRI>`
//!   constants, prefixed IRIs (`ex:foo`), and integer/floating-point numeric literals.
//! - Schema arity validation across the entire TGD set (and optional extra relation arities).
//! - Translation to Sparkles Datalog program text (`.decl` declarations + `head :- body .`
//!   clauses) and parsed [`crate::Rule`]s.

use crate::parser::{Rule, parse_rules};
use std::collections::{BTreeMap, HashSet};
use std::fmt;

/// A term inside a ChaseBench TGD atom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TgdTerm {
    /// A variable (`X`, `?x`, or `!x` normalized to `name`; `explicit_existential` marks
    /// `!name`).
    Var {
        name: String,
        explicit_existential: bool,
    },
    /// A quoted string literal constant.
    StringLit(String),
    /// A numeric literal constant (stored as canonical lexical form).
    NumberLit(String),
    /// An IRI constant (`<http://...>`).
    Iri(String),
    /// A prefixed constant (`prefix:local`).
    Prefixed(String),
}

/// An atom `pred(t_1, ..., t_k)` in a ChaseBench TGD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TgdAtom {
    pub pred: String,
    pub args: Vec<TgdTerm>,
}

/// A parsed ChaseBench TGD rule `body -> head .`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TgdRule {
    pub body: Vec<TgdAtom>,
    pub head: Vec<TgdAtom>,
    pub line: usize,
}

/// A validated collection of ChaseBench TGDs with inferred predicate arities.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChaseBenchProgram {
    /// Predicate name -> validated arity (sorted deterministically).
    pub relations: BTreeMap<String, usize>,
    pub rules: Vec<TgdRule>,
}

/// Syntax or arity error while parsing ChaseBench TGDs.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("ChaseBench TGD error at line {line}, column {column}: {message}")]
pub struct ChaseBenchError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

fn err(line: usize, column: usize, message: impl Into<String>) -> ChaseBenchError {
    ChaseBenchError {
        line,
        column,
        message: message.into(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    LParen,
    RParen,
    Comma,
    Arrow,
    Dot,
    Iri(String),
    Str(String),
    Word(String),
}

#[derive(Clone, Debug)]
struct Token {
    tok: Tok,
    line: usize,
    col: usize,
}

fn is_word_end(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '(' | ')' | ',' | '.' | '\'' | '"' | '<' | '>' | '#' | '%'
        )
}

fn lex(input: &str) -> Result<Vec<Token>, ChaseBenchError> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut line, mut col) = (0usize, 1usize, 1usize);
    macro_rules! bump {
        () => {{
            let c = chars[i];
            i += 1;
            if c == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
            c
        }};
    }
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            bump!();
            continue;
        }
        if c == '#' || c == '%' || (c == '/' && chars.get(i + 1) == Some(&'/')) {
            while i < chars.len() && chars[i] != '\n' {
                bump!();
            }
            continue;
        }
        let (tl, tc) = (line, col);
        match c {
            '(' => {
                bump!();
                out.push(Token {
                    tok: Tok::LParen,
                    line: tl,
                    col: tc,
                });
            }
            ')' => {
                bump!();
                out.push(Token {
                    tok: Tok::RParen,
                    line: tl,
                    col: tc,
                });
            }
            ',' => {
                bump!();
                out.push(Token {
                    tok: Tok::Comma,
                    line: tl,
                    col: tc,
                });
            }
            '.' => {
                bump!();
                out.push(Token {
                    tok: Tok::Dot,
                    line: tl,
                    col: tc,
                });
            }
            '-' if chars.get(i + 1) == Some(&'>') => {
                bump!();
                bump!();
                out.push(Token {
                    tok: Tok::Arrow,
                    line: tl,
                    col: tc,
                });
            }
            '<' => {
                bump!();
                let mut iri = String::new();
                loop {
                    match chars.get(i) {
                        None => return Err(err(tl, tc, "unterminated IRI (missing '>')")),
                        Some('>') => {
                            bump!();
                            break;
                        }
                        Some(ch) if ch.is_whitespace() => {
                            return Err(err(tl, tc, "whitespace inside IRI"));
                        }
                        Some(_) => iri.push(bump!()),
                    }
                }
                out.push(Token {
                    tok: Tok::Iri(iri),
                    line: tl,
                    col: tc,
                });
            }
            '"' | '\'' => {
                let q = bump!();
                let mut s = String::new();
                loop {
                    match chars.get(i) {
                        None => {
                            return Err(err(
                                tl,
                                tc,
                                format!("unterminated string literal (missing {q})"),
                            ));
                        }
                        Some(&ch) if ch == q => {
                            bump!();
                            break;
                        }
                        Some('\\') => {
                            bump!();
                            let Some(&esc) = chars.get(i) else {
                                return Err(err(tl, tc, "unterminated string escape"));
                            };
                            bump!();
                            s.push(match esc {
                                'n' => '\n',
                                't' => '\t',
                                'r' => '\r',
                                other => other,
                            });
                        }
                        Some(_) => s.push(bump!()),
                    }
                }
                out.push(Token {
                    tok: Tok::Str(s),
                    line: tl,
                    col: tc,
                });
            }
            _ => {
                let mut w = String::new();
                while let Some(&ch) = chars.get(i) {
                    // Allow `.` inside numbers like `1.5`, stop before trailing `.`
                    if ch == '.' {
                        let numeric_dot = !w.is_empty()
                            && w.chars()
                                .all(|d| d.is_ascii_digit() || d == '-' || d == '+')
                            && chars.get(i + 1).is_some_and(|n| n.is_ascii_digit());
                        if numeric_dot {
                            w.push(bump!());
                            continue;
                        }
                        break;
                    }
                    if ch == '-' && chars.get(i + 1) == Some(&'>') {
                        break;
                    }
                    if ch == '/' && chars.get(i + 1) == Some(&'/') {
                        break;
                    }
                    if is_word_end(ch) {
                        break;
                    }
                    w.push(bump!());
                }
                if w.is_empty() {
                    return Err(err(tl, tc, format!("unexpected character '{c}'")));
                }
                out.push(Token {
                    tok: Tok::Word(w),
                    line: tl,
                    col: tc,
                });
            }
        }
    }
    Ok(out)
}

fn is_ident(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn looks_numeric(s: &str) -> bool {
    let mut cs = s.chars();
    let Some(first) = cs.next() else {
        return false;
    };
    first.is_ascii_digit()
        || (matches!(first, '-' | '+') && cs.next().is_some_and(|c| c.is_ascii_digit()))
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    eof: (usize, usize),
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Result<Token, ChaseBenchError> {
        let t = self
            .toks
            .get(self.pos)
            .cloned()
            .ok_or_else(|| err(self.eof.0, self.eof.1, "unexpected end of input"))?;
        self.pos += 1;
        Ok(t)
    }

    fn parse_atom(&mut self) -> Result<TgdAtom, ChaseBenchError> {
        let name_tok = self.next()?;
        let Tok::Word(pred) = name_tok.tok else {
            return Err(err(
                name_tok.line,
                name_tok.col,
                format!("expected predicate name, found {:?}", name_tok.tok),
            ));
        };
        if !is_ident(&pred) {
            return Err(err(
                name_tok.line,
                name_tok.col,
                format!("invalid predicate name '{pred}'"),
            ));
        }
        let open = self.next()?;
        if open.tok != Tok::LParen {
            return Err(err(
                open.line,
                open.col,
                format!("expected '(' after predicate '{pred}'"),
            ));
        }
        let mut args = Vec::new();
        if self.peek().is_some_and(|t| t.tok == Tok::RParen) {
            self.pos += 1;
            return Ok(TgdAtom { pred, args });
        }
        loop {
            let t = self.next()?;
            let term = match t.tok {
                Tok::Str(s) => TgdTerm::StringLit(s),
                Tok::Iri(iri) => TgdTerm::Iri(iri),
                Tok::Word(w) => {
                    if let Some(v) = w.strip_prefix('?') {
                        if !is_ident(v) {
                            return Err(err(t.line, t.col, format!("invalid variable '?{v}'")));
                        }
                        TgdTerm::Var {
                            name: v.to_string(),
                            explicit_existential: false,
                        }
                    } else if let Some(v) = w.strip_prefix('!') {
                        if !is_ident(v) || v == "_" {
                            return Err(err(
                                t.line,
                                t.col,
                                format!("invalid existential variable '!{v}'"),
                            ));
                        }
                        TgdTerm::Var {
                            name: v.to_string(),
                            explicit_existential: true,
                        }
                    } else if looks_numeric(&w) {
                        TgdTerm::NumberLit(w)
                    } else if w.contains(':') {
                        TgdTerm::Prefixed(w)
                    } else if is_ident(&w) {
                        TgdTerm::Var {
                            name: w,
                            explicit_existential: false,
                        }
                    } else {
                        return Err(err(
                            t.line,
                            t.col,
                            format!("unexpected term '{w}' inside '{pred}(…)'"),
                        ));
                    }
                }
                other => {
                    return Err(err(
                        t.line,
                        t.col,
                        format!("unexpected token {other:?} inside '{pred}(…)'"),
                    ));
                }
            };
            args.push(term);
            match self.peek().map(|t| &t.tok) {
                Some(Tok::Comma) => {
                    self.pos += 1;
                }
                Some(Tok::RParen) => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    let (l, c) = self.peek().map_or(self.eof, |t| (t.line, t.col));
                    return Err(err(l, c, format!("expected ',' or ')' in '{pred}(…)'")));
                }
            }
        }
        Ok(TgdAtom { pred, args })
    }

    fn parse_rule(&mut self) -> Result<TgdRule, ChaseBenchError> {
        let first = self
            .peek()
            .ok_or_else(|| err(self.eof.0, self.eof.1, "unexpected end of input"))?;
        let line = first.line;
        let mut body = Vec::new();
        if self.peek().is_some_and(|t| t.tok != Tok::Arrow) {
            loop {
                body.push(self.parse_atom()?);
                if self.peek().is_some_and(|t| t.tok == Tok::Comma) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        let arrow = self.next()?;
        if arrow.tok != Tok::Arrow {
            return Err(err(
                arrow.line,
                arrow.col,
                format!("expected '->' in TGD rule, found {:?}", arrow.tok),
            ));
        }
        let mut head = Vec::new();
        if self.peek().is_some_and(|t| t.tok != Tok::Dot) {
            loop {
                head.push(self.parse_atom()?);
                if self.peek().is_some_and(|t| t.tok == Tok::Comma) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        if head.is_empty() {
            return Err(err(
                arrow.line,
                arrow.col,
                "TGD head must contain at least one atom",
            ));
        }
        let dot = self.next()?;
        if dot.tok != Tok::Dot {
            return Err(err(
                dot.line,
                dot.col,
                format!("expected '.' at end of TGD rule, found {:?}", dot.tok),
            ));
        }
        // Validate explicit existentials per rule: forbidden in bodies and when bound by body.
        let mut body_vars = HashSet::new();
        for a in &body {
            for arg in &a.args {
                if let TgdTerm::Var {
                    name,
                    explicit_existential,
                } = arg
                {
                    if *explicit_existential {
                        return Err(err(
                            line,
                            1,
                            format!("existential variable '!{name}' cannot appear in a TGD body"),
                        ));
                    }
                    body_vars.insert(name.as_str());
                }
            }
        }
        for a in &head {
            for arg in &a.args {
                if let TgdTerm::Var {
                    name,
                    explicit_existential: true,
                } = arg
                    && body_vars.contains(name.as_str())
                {
                    return Err(err(
                        line,
                        1,
                        format!("existential variable '!{name}' is already bound by the TGD body"),
                    ));
                }
            }
        }
        Ok(TgdRule { body, head, line })
    }
}

/// Parse ChaseBench `body -> head .` TGD text and validate predicate arities across all
/// rules.
pub fn parse_tgds(input: &str) -> Result<ChaseBenchProgram, ChaseBenchError> {
    parse_tgds_with_schema(input, &BTreeMap::new())
}

/// Parse ChaseBench `body -> head .` TGD text, validating predicate arities against both
/// `schema` and all rules in `input`.
pub fn parse_tgds_with_schema(
    input: &str,
    schema: &BTreeMap<String, usize>,
) -> Result<ChaseBenchProgram, ChaseBenchError> {
    let toks = lex(input)?;
    let lines: Vec<&str> = input.split('\n').collect();
    let eof = (
        lines.len().max(1),
        lines.last().map_or(0, |l| l.chars().count()) + 1,
    );
    let mut parser = Parser { toks, pos: 0, eof };
    let mut rules = Vec::new();
    while parser.peek().is_some() {
        rules.push(parser.parse_rule()?);
    }
    let mut relations = schema.clone();
    for r in &rules {
        for atom in r.body.iter().chain(&r.head) {
            if let Some(&expected) = relations.get(&atom.pred) {
                if expected != atom.args.len() {
                    return Err(err(
                        r.line,
                        1,
                        format!(
                            "predicate '{}' has arity {expected}, but atom gives it {} arguments",
                            atom.pred,
                            atom.args.len()
                        ),
                    ));
                }
            } else {
                relations.insert(atom.pred.clone(), atom.args.len());
            }
        }
    }
    Ok(ChaseBenchProgram { relations, rules })
}

impl fmt::Display for TgdTerm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TgdTerm::Var {
                name,
                explicit_existential: true,
            } => write!(f, "!{name}"),
            TgdTerm::Var {
                name,
                explicit_existential: false,
            } => write!(f, "?{name}"),
            TgdTerm::StringLit(s) => {
                let escaped = s
                    .replace('\\', "\\\\")
                    .replace('\'', "\\'")
                    .replace('\n', "\\n")
                    .replace('\t', "\\t")
                    .replace('\r', "\\r");
                write!(f, "'{escaped}'")
            }
            TgdTerm::NumberLit(n) => f.write_str(n),
            TgdTerm::Iri(iri) => write!(f, "<{iri}>"),
            TgdTerm::Prefixed(p) => f.write_str(p),
        }
    }
}

impl fmt::Display for TgdAtom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}(", self.pred)?;
        for (i, a) in self.args.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{a}")?;
        }
        f.write_str(")")
    }
}

impl ChaseBenchProgram {
    /// Emit Sparkles Datalog rule text (`.decl` declarations followed by `head :- body .`
    /// clauses), optionally prepending prefix declarations and extra bridge rules.
    pub fn to_rule_text(&self, prefixes: &str, extra_rules: &str) -> String {
        let mut out = String::new();
        if !prefixes.is_empty() {
            out.push_str(prefixes);
            if !prefixes.ends_with('\n') {
                out.push('\n');
            }
        }
        for (pred, &arity) in &self.relations {
            out.push_str(".decl ");
            out.push_str(pred);
            out.push('(');
            for i in 0..arity {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format!("c{i}"));
            }
            out.push_str(")\n");
        }
        for r in &self.rules {
            for (i, h) in r.head.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&h.to_string());
            }
            out.push_str(" :-");
            if !r.body.is_empty() {
                out.push(' ');
                for (i, b) in r.body.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&b.to_string());
                }
            }
            out.push_str(" .\n");
        }
        if !extra_rules.is_empty() {
            out.push_str(extra_rules);
            if !extra_rules.ends_with('\n') {
                out.push('\n');
            }
        }
        out
    }

    /// Translate directly to parsed Sparkles [`Rule`]s.
    pub fn to_rules(
        &self,
        prefixes: &str,
        extra_rules: &str,
    ) -> Result<Vec<Rule>, crate::RuleParseError> {
        parse_rules(&self.to_rule_text(prefixes, extra_rules))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chasebench_tgds_with_conjunctive_heads_constants_and_scoping() {
        let text = r#"
            # ChaseBench-style source-to-target and target TGDs
            src_dept(X, Y), src_emp(Z, X) -> dept(X, Y), emp(Z, X, W) .
            emp(?e, ?d, ?mgr) -> person(?mgr, "unknown \"role\""), active() .
            active() -> report(<http://ex.org/summary>, 42, -1.5, 'ok\'s', !id) .
        "#;
        let prog = parse_tgds(text).unwrap();
        assert_eq!(prog.rules.len(), 3);
        assert_eq!(prog.relations.get("src_dept"), Some(&2));
        assert_eq!(prog.relations.get("src_emp"), Some(&2));
        assert_eq!(prog.relations.get("dept"), Some(&2));
        assert_eq!(prog.relations.get("emp"), Some(&3));
        assert_eq!(prog.relations.get("person"), Some(&2));
        assert_eq!(prog.relations.get("active"), Some(&0));
        assert_eq!(prog.relations.get("report"), Some(&5));

        // Verify escaped string literal and explicit existential
        assert_eq!(
            prog.rules[1].head[0].args[1],
            TgdTerm::StringLit("unknown \"role\"".into())
        );
        assert_eq!(
            prog.rules[2].head[0].args[3],
            TgdTerm::StringLit("ok's".into())
        );
        assert_eq!(
            prog.rules[2].head[0].args[4],
            TgdTerm::Var {
                name: "id".into(),
                explicit_existential: true,
            }
        );

        // Translates cleanly to valid Sparkles rules that round-trip through parse_rules
        let rules = prog.to_rules("", "").unwrap();
        assert_eq!(rules.len(), 3);
        assert!(crate::uses_program(&rules));
        assert_eq!(rules[0].head.len(), 2);
        assert_eq!(rules[2].existentials, vec!["id"]);
    }

    #[test]
    fn validates_arity_and_existential_scope() {
        // Arity mismatch across rules
        let e = parse_tgds("r(X, Y) -> s(X) .\ns(X, Y) -> t(X) .").unwrap_err();
        assert!(
            e.message.contains("'s'") && e.message.contains("arity 1"),
            "{e}"
        );

        // Arity mismatch against external schema
        let mut schema = BTreeMap::new();
        schema.insert("r".to_string(), 3);
        let e = parse_tgds_with_schema("r(X, Y) -> s(X) .", &schema).unwrap_err();
        assert!(e.message.contains("arity 3"), "{e}");

        // Explicit existential in body rejected
        let e = parse_tgds("r(!x, Y) -> s(Y) .").unwrap_err();
        assert!(e.message.contains("cannot appear in a TGD body"), "{e}");

        // Bound explicit existential rejected
        let e = parse_tgds("r(X) -> s(X, !X) .").unwrap_err();
        assert!(e.message.contains("already bound"), "{e}");

        // Empty head rejected
        let e = parse_tgds("r(X) -> .").unwrap_err();
        assert!(e.message.contains("at least one atom"), "{e}");
    }

    #[test]
    fn rejects_stray_angle_bracket_and_punctuation_without_looping() {
        // P0-1 regression: stray `>` previously spun forever in the fallback word loop
        // because `is_word_end('>')` broke before consuming any character.
        for bad in [
            ">",
            ">>>",
            "p(X) > q(X) .",
            "p(X>) -> q(X) .",
            "p(X) -> q(X)> .",
            ";",
            "{}",
            "[p(X) -> q(X)]",
            "@",
        ] {
            let err = parse_tgds(bad).unwrap_err();
            assert!(
                !err.message.is_empty(),
                "expected non-empty syntax error for {bad:?}"
            );
        }
    }
}
