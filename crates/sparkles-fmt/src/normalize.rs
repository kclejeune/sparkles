//! The normalizations: prefix scopes, prefix sorting and grouping (N5), IRI compaction
//! (N7), `rdf:type` → `a` (N8), numeric and boolean shorthand (N9) and quote style
//! (N10). Pure functions over the tree; printers pass what they return to
//! [`crate::doc::DocArena::token`].

pub mod prune;

use crate::lex::{TokenKind, is_pn_chars, is_pn_chars_u};
use crate::sparql::keywords::Kw;
use crate::tree::{NodeId, TokenId, Tree};

/// `rdf:type`
pub const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
/// The namespace of the XML Schema datatypes.
pub const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// One prefix declaration as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    /// the label without its `:` (`""` for the empty prefix)
    pub label: String,
    /// the namespace IRI without its `<` `>` (escapes as written)
    pub iri: String,
    /// the declaration's token: it is in scope after it
    pub at: TokenId,
    /// whether `iri` is a plain absolute IRI (eligible for IRI compaction / `rdf:type`)
    plain_absolute: bool,
}

/// The prefix declarations of a document, to know which are in scope at a token.
#[derive(Clone, Debug, Default)]
pub struct PrefixScope {
    declared: Vec<Declared>,
    /// true when no two declarations share a label (enables zero-alloc compaction)
    no_shadowing: bool,
    /// the token id of the last declaration
    max_at: Option<TokenId>,
    /// indices into `declared` with `plain_absolute`, ordered longest namespace first,
    /// breaking ties by earliest declaration
    compact_order: Vec<usize>,
}

impl PrefixScope {
    /// Every `PREFIX label: <iri>` of the tree, in source order. A declaration is in
    /// scope from its IRI token on: in an update request a prologue's prefixes stay
    /// declared for the later operations.
    pub fn from_tree(tree: &Tree<'_>) -> PrefixScope {
        let mut declared = Vec::new();
        let mut prev2: Option<TokenId> = None;
        let mut prev1: Option<TokenId> = None;
        for (i, t) in tree.tokens.iter().enumerate() {
            if t.kind.is_trivia() {
                continue;
            }
            let cur = TokenId(i as u32);
            if let (Some(w0), Some(w1)) = (prev2, prev1)
                && t.kind == TokenKind::IriRef
                && tree.token_kind(w1) == TokenKind::PnameNs
            {
                let is_prefix = match tree.token_kind(w0) {
                    TokenKind::Kw(Kw::Prefix) => true,
                    TokenKind::Word => tree.token_text(w0).eq_ignore_ascii_case("prefix"),
                    // Turtle's `@prefix` (case-sensitive)
                    TokenKind::LangDir => tree.token_text(w0) == "@prefix",
                    _ => false,
                };
                if is_prefix {
                    let label = tree.token_text(w1);
                    let iri = tree.token_text(cur);
                    let iri_inner = &iri[1..iri.len() - 1];
                    declared.push(Declared {
                        label: label[..label.len() - 1].to_string(),
                        iri: iri_inner.to_string(),
                        at: cur,
                        plain_absolute: plain_absolute(iri_inner),
                    });
                }
            }
            prev2 = prev1;
            prev1 = Some(cur);
        }
        let max_at = declared.last().map(|d| d.at);
        let mut no_shadowing = true;
        if declared.len() > 1 {
            let mut seen = std::collections::HashSet::with_capacity(declared.len());
            for d in &declared {
                if !seen.insert(d.label.as_str()) {
                    no_shadowing = false;
                    break;
                }
            }
        }
        let mut compact_order: Vec<usize> = declared
            .iter()
            .enumerate()
            .filter(|(_, d)| d.plain_absolute)
            .map(|(i, _)| i)
            .collect();
        compact_order.sort_by(|&a, &b| {
            declared[b]
                .iri
                .len()
                .cmp(&declared[a].iri.len())
                .then_with(|| a.cmp(&b))
        });
        PrefixScope {
            declared,
            no_shadowing,
            max_at,
            compact_order,
        }
    }

    /// The declarations in scope at `token`, a later one of a label shadowing an earlier
    /// one.
    pub fn at(&self, token: TokenId) -> Vec<&Declared> {
        let mut seen = std::collections::HashSet::new();
        let mut v: Vec<&Declared> = self
            .declared
            .iter()
            .rev()
            .filter(|d| d.at < token && seen.insert(d.label.as_str()))
            .collect();
        v.reverse();
        v
    }

    /// The namespace `label` stands for at `token`.
    pub fn resolve(&self, label: &str, token: TokenId) -> Option<&str> {
        self.declared
            .iter()
            .rev()
            .find(|d| d.at < token && d.label == label)
            .map(|d| d.iri.as_str())
    }
}

// ----------------------------------------------------------------------- N5 ------

/// A prefix declaration of a prologue, for [`plan_runs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefixDecl {
    pub node: NodeId,
    pub label: String,
    pub iri: String,
    /// it has comments of its own (it is never dropped as a duplicate)
    pub has_comments: bool,
    /// a run ends before it whatever the options: a `BASE`, a `VERSION` or a detached
    /// comment block between it and the previous declaration
    pub barrier_before: bool,
    /// the source has a blank line between it and the previous declaration: a run ends
    /// there when no prefix groups are configured; with groups the formatter owns the
    /// blank lines
    pub blank_before: bool,
}

/// How to print one run of declarations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Run {
    /// indexes into the declarations, in printing order
    pub order: Vec<usize>,
    /// indexes of exact, comment-free duplicates that are not printed
    pub drop: Vec<usize>,
    /// positions in `order` before which a blank line separates two groups
    pub group_breaks: Vec<usize>,
    /// `false` when the run is printed as written (a label bound to two different
    /// IRIs): neither sorted nor grouped, its source blank lines kept
    pub sorted: bool,
}

/// Sort and group the prefix declarations within their runs (N5 and `prefix-groups`).
///
/// A run is a contiguous stretch of declarations without a barrier. Within it, exact
/// duplicates (same label and IRI) that carry no comment are dropped, keeping one;
/// the rest are ordered by group (configured order, unlisted labels last), then by label
/// in codepoint order (the empty label first), stably. A run that binds a label to two
/// different IRIs is left as written: sorting it would change which binding wins.
pub fn plan_runs(decls: &[PrefixDecl], groups: &[Vec<String>]) -> Vec<Run> {
    let mut bounds: Vec<std::ops::Range<usize>> = Vec::new();
    for (i, d) in decls.iter().enumerate() {
        let new_run = i == 0 || d.barrier_before || (groups.is_empty() && d.blank_before);
        if new_run {
            bounds.push(i..i + 1);
        } else {
            bounds.last_mut().expect("a run").end = i + 1;
        }
    }
    bounds
        .into_iter()
        .map(|r| plan_run(decls, r, groups))
        .collect()
}

fn plan_run(decls: &[PrefixDecl], run: std::ops::Range<usize>, groups: &[Vec<String>]) -> Run {
    let idx: Vec<usize> = run.collect();
    let conflict = idx.iter().any(|&i| {
        idx.iter()
            .any(|&j| decls[i].label == decls[j].label && decls[i].iri != decls[j].iri)
    });
    if conflict {
        return Run {
            order: idx,
            ..Run::default()
        };
    }
    // of identical declarations, keep those with comments, or else the first
    let mut drop = Vec::new();
    for &i in &idx {
        let d = &decls[i];
        if d.has_comments {
            continue;
        }
        let twins = || {
            idx.iter()
                .filter(|&&j| j != i && decls[j].label == d.label && decls[j].iri == d.iri)
        };
        let commented_twin = twins().any(|&j| decls[j].has_comments);
        let earlier_plain_twin = twins().any(|&j| j < i && !decls[j].has_comments);
        if commented_twin || earlier_plain_twin {
            drop.push(i);
        }
    }
    let group_of = |label: &str| {
        groups
            .iter()
            .position(|g| g.iter().any(|l| l == label))
            .unwrap_or(groups.len())
    };
    let mut order: Vec<usize> = idx.into_iter().filter(|i| !drop.contains(i)).collect();
    order.sort_by(|&a, &b| {
        let (a, b) = (&decls[a], &decls[b]);
        (group_of(&a.label), a.label.as_str()).cmp(&(group_of(&b.label), b.label.as_str()))
    });
    let group_breaks = (1..order.len())
        .filter(|&k| group_of(&decls[order[k - 1]].label) != group_of(&decls[order[k]].label))
        .collect();
    Run {
        order,
        drop,
        group_breaks,
        sorted: true,
    }
}

// ----------------------------------------------------------------------- N7 ------

/// The prefixed name for a full IRI token (`<…>` as written) when a prefix in scope at
/// `at` covers it (N7).
///
/// Only an absolute IRI without `\u` escapes or dot segments is compacted, with a
/// namespace that is itself absolute and plain; the rest must be a `PN_LOCAL` that needs
/// no `\` escape and does not end in `.` (it may be empty; `%HH` stays as it is). The
/// longest namespace wins, a tie goes to the earliest declaration. Printers never call
/// it for the IRI of a `PREFIX` or `BASE`.
pub fn compact_iri(iri_token: &str, scope: &PrefixScope, at: TokenId) -> Option<String> {
    if scope.compact_order.is_empty() {
        return None;
    }
    let iri = iri_token.strip_prefix('<')?.strip_suffix('>')?;
    if !plain_absolute(iri) {
        return None;
    }
    // Fast path: no shadowed labels and every declaration precedes `at`.
    // `compact_order` is already sorted longest-namespace-first, earliest-declaration-first.
    if scope.no_shadowing && scope.max_at.is_some_and(|m| m < at) {
        for &idx in &scope.compact_order {
            let d = &scope.declared[idx];
            if iri.starts_with(d.iri.as_str()) && is_pn_local(&iri[d.iri.len()..]) {
                let mut out = String::with_capacity(d.label.len() + 1 + iri.len() - d.iri.len());
                out.push_str(&d.label);
                out.push(':');
                out.push_str(&iri[d.iri.len()..]);
                return Some(out);
            }
        }
        return None;
    }
    let mut best: Option<&Declared> = None;
    for d in scope.at(at) {
        let longer = best.is_none_or(|b| d.iri.len() > b.iri.len());
        if longer
            && d.plain_absolute
            && iri.starts_with(d.iri.as_str())
            && is_pn_local(&iri[d.iri.len()..])
        {
            best = Some(d);
        }
    }
    best.map(|d| format!("{}:{}", d.label, &iri[d.iri.len()..]))
}

/// An absolute IRI (it has a scheme) that is written without escapes and without `.` or
/// `..` path segments, which resolution would remove.
fn plain_absolute(iri: &str) -> bool {
    let scheme_end = match iri.find(':') {
        Some(i) if i > 0 => i,
        _ => return false,
    };
    let scheme = &iri[..scheme_end];
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        && !iri.contains('\\')
        && !iri
            .split(['/', '?', '#'])
            .any(|seg| seg == "." || seg == "..")
}

/// Whether `s` can follow `label:` as written: `PN_LOCAL` without `\` escapes, or empty.
fn is_pn_local(s: &str) -> bool {
    if s.ends_with('.') {
        return false;
    }
    let b = s.as_bytes();
    let mut i = 0;
    while i < s.len() {
        let c = s[i..].chars().next().expect("not at the end");
        if c == '%' {
            if !(b.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit))
            {
                return false;
            }
            i += 3;
            continue;
        }
        let ok = if i == 0 {
            is_pn_chars_u(c) || c == ':' || c.is_ascii_digit()
        } else {
            is_pn_chars(c) || c == '.' || c == ':'
        };
        if !ok {
            return false;
        }
        i += c.len_utf8();
    }
    true
}

// ----------------------------------------------------------------------- N8 ------

/// Whether a verb token denotes `rdf:type` (an `IRIREF` or a prefixed name), for N8.
/// Only plain spellings count: an IRI with escapes or a relative IRI never does.
pub fn is_rdf_type(tree: &Tree<'_>, token: TokenId, scope: &PrefixScope) -> bool {
    let text = tree.token_text(token);
    match tree.token_kind(token) {
        TokenKind::IriRef => {
            text.strip_prefix('<').and_then(|t| t.strip_suffix('>')) == Some(RDF_TYPE)
        }
        TokenKind::PnameLn => {
            let (label, local) = text.split_once(':').expect("a prefixed name has a colon");
            scope
                .resolve(label, token)
                .is_some_and(|ns| RDF_TYPE.strip_prefix(ns) == Some(local) && plain_absolute(ns))
        }
        _ => false,
    }
}

// ----------------------------------------------------------------------- N9 ------

/// The numeric or boolean token a typed literal can be written as: `lexical` is the
/// string token as written (quotes included), `datatype` the datatype's full IRI (with
/// or without `<` `>`) (N9).
///
/// The shorthand is the string's content, and only when that content is exactly the
/// token the grammar reads as a literal of that datatype with that lexical form:
/// `"01"^^xsd:integer` → `01`, `".5"^^xsd:decimal` → `.5`, `"1e3"^^xsd:double` → `1e3`,
/// `"true"^^xsd:boolean` → `true`. Never for `"1"^^xsd:decimal` (`1` is an integer),
/// `"1."^^xsd:decimal`, `"INF"^^xsd:double`, `"TRUE"`/`"1"^^xsd:boolean`, or a string
/// with escapes.
pub fn literal_shorthand<'a>(lexical: &'a str, datatype: &str) -> Option<&'a str> {
    let datatype = datatype
        .strip_prefix('<')
        .and_then(|d| d.strip_suffix('>'))
        .unwrap_or(datatype);
    let content = string_content(lexical)?;
    let ok = match datatype.strip_prefix(XSD)? {
        "integer" => is_integer(content),
        "decimal" => is_decimal(content),
        "double" => is_double(content),
        "boolean" => content == "true" || content == "false",
        _ => false,
    };
    ok.then_some(content)
}

/// The characters between the quotes of a string token.
fn string_content(s: &str) -> Option<&str> {
    for q in ["\"\"\"", "'''"] {
        if s.len() >= 6 && s.starts_with(q) && s.ends_with(q) {
            return Some(&s[3..s.len() - 3]);
        }
    }
    for q in ["\"", "'"] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            return Some(&s[1..s.len() - 1]);
        }
    }
    None
}

/// `s` without a leading `+` or `-`.
fn unsigned(s: &str) -> &str {
    s.strip_prefix(['+', '-']).unwrap_or(s)
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `[+-]? [0-9]+`
fn is_integer(s: &str) -> bool {
    digits(unsigned(s))
}

/// `[+-]? [0-9]* '.' [0-9]+`
fn is_decimal(s: &str) -> bool {
    match unsigned(s).split_once('.') {
        Some((int, frac)) => (int.is_empty() || digits(int)) && digits(frac),
        None => false,
    }
}

/// `[+-]? ( [0-9]+ '.' [0-9]* EXPONENT | '.' [0-9]+ EXPONENT | [0-9]+ EXPONENT )`,
/// `EXPONENT ::= [eE] [+-]? [0-9]+`
fn is_double(s: &str) -> bool {
    let s = unsigned(s);
    let Some(e) = s.find(['e', 'E']) else {
        return false;
    };
    let (mantissa, exp) = (&s[..e], &s[e + 1..]);
    let mantissa_ok = match mantissa.split_once('.') {
        Some((int, frac)) => {
            (digits(int) && (frac.is_empty() || digits(frac))) || (int.is_empty() && digits(frac))
        }
        None => digits(mantissa),
    };
    mantissa_ok && digits(unsigned(exp))
}

// ---------------------------------------------------------------------- N10 ------

/// A string token rewritten with double quotes, if it can be (N10): `'…'` → `"…"` and
/// `'''…'''` → `"""…"""` when the content holds no `"`, with `\'` unescaped. Every
/// other escape stays as written; double-quoted strings are already right (`None`).
pub fn requote(text: &str, kind: TokenKind) -> Option<String> {
    let (content, quote) = match kind {
        TokenKind::String1 => (text.strip_prefix('\'')?.strip_suffix('\'')?, "\""),
        TokenKind::StringLong1 => (text.strip_prefix("'''")?.strip_suffix("'''")?, "\"\"\""),
        _ => return None,
    };
    if content.contains('"') {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    out.push_str(quote);
    let mut chars = content.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\'') => out.push('\''),
            Some(n) => {
                out.push('\\');
                out.push(n);
            }
            None => out.push('\\'),
        }
    }
    out.push_str(quote);
    Some(out)
}

#[cfg(test)]
#[path = "normalize_tests.rs"]
mod tests;
