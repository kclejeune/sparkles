//! HTML to Markdown for ingestion (spec C18 §7.1): the main content of a page, without
//! scripts, styles and navigation, with its headings, lists, tables and code kept as
//! Markdown so that chunking can follow them.
//!
//! The converter reads the markup with a small tolerant tokenizer rather than a full
//! HTML5 parser. When the page has a `<main>` or an `<article>`, only the first such
//! element that is shown is kept, with any others nested in it; `<nav>`, `<header>`,
//! `<footer>`, `<aside>` and `<form>` are dropped everywhere, as are `<script>`,
//! `<style>`, `<template>`, `<svg>` and the like. The output is deterministic, so the
//! same page always gives the same rendition.

use std::collections::HashMap;

/// Why a conversion stopped before its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// the deadline passed
    Timeout,
    Cancelled,
    /// the Markdown would exceed its limit
    TooLarge,
}

/// The work between two looks at the clock and the cancel flag, in bytes read or
/// written.
const CHECK_EVERY: usize = 1 << 16;
/// What a token costs besides its bytes.
const TOKEN_COST: usize = 64;
/// How many bytes a scan by character reads between two charges for them.
const SCAN: usize = 1 << 12;

/// The limits of one conversion.
struct Work<'a> {
    check: &'a dyn Fn() -> Result<(), Stop>,
    /// the most bytes of Markdown to write
    max: usize,
    /// work left before the next check
    left: usize,
}

impl Work<'_> {
    /// Account for one step that handles a token, row or block and writes `bytes`. The
    /// throttle is in [`spend`](Self::spend), so loops call this every time.
    fn step(&mut self, bytes: usize) -> Result<(), Stop> {
        self.spend(bytes.saturating_add(TOKEN_COST))
    }

    /// Account for `bytes` read or written, and check once they add up to [`CHECK_EVERY`].
    fn spend(&mut self, bytes: usize) -> Result<(), Stop> {
        if bytes < self.left {
            self.left -= bytes;
            return Ok(());
        }
        self.left = CHECK_EVERY;
        (self.check)()
    }

    /// `s.find(needle)`, in parts, so that a long search checks as it goes.
    fn find(&mut self, s: &str, needle: &str) -> Result<Option<usize>, Stop> {
        let mut at = 0;
        while at < s.len() {
            let end = ceil_char(s, at + CHECK_EVERY);
            // a match that starts in this part can end in the next
            let to = ceil_char(s, end + needle.len() - 1);
            if let Some(n) = s[at..to].find(needle) {
                self.spend(n + needle.len())?;
                return Ok(Some(at + n));
            }
            self.spend(end - at)?;
            at = end;
        }
        Ok(None)
    }

    /// The length of the longest prefix of `s` whose characters all pass `keep`.
    fn run(&mut self, s: &str, mut keep: impl FnMut(char) -> bool) -> Result<usize, Stop> {
        let mut read = 0;
        for (i, c) in s.char_indices() {
            if i - read >= SCAN {
                self.spend(i - read)?;
                read = i;
            }
            if !keep(c) {
                self.spend(i - read)?;
                return Ok(i);
            }
        }
        self.spend(s.len() - read)?;
        Ok(s.len())
    }

    /// Refuse Markdown of `bytes` in all, before it is written.
    fn fits(&self, bytes: usize) -> Result<(), Stop> {
        if bytes > self.max {
            return Err(Stop::TooLarge);
        }
        Ok(())
    }
}

/// `at`, or the end of the character it falls inside, or the end of `s`.
fn ceil_char(s: &str, mut at: usize) -> usize {
    while at < s.len() && !s.is_char_boundary(at) {
        at += 1;
    }
    at.min(s.len())
}

/// Elements whose content is never text.
const SKIP: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "math", "canvas", "iframe", "object", "head",
    "select", "button",
];
/// Elements of page furniture rather than content.
const FURNITURE: &[&str] = &["nav", "header", "footer", "aside", "form", "dialog"];
/// Void elements, which have no end tag.
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
/// Elements that start a block of their own.
const BLOCK: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "main",
    "body",
    "html",
    "figure",
    "figcaption",
    "address",
    "details",
    "summary",
    "dl",
    "dt",
    "dd",
    "center",
];

#[derive(Debug, PartialEq)]
enum Token {
    Open {
        name: String,
        attrs: Vec<(String, String)>,
        closed: bool,
    },
    Close(String),
    Text(String),
}

impl Token {
    /// The work of looking at this token, for [`Work::step`]: that of a tag's attributes,
    /// which [`hidden`] looks through. The text of a token is charged where it is read.
    fn cost(&self) -> usize {
        match self {
            Token::Open { attrs, .. } => attrs.len().saturating_mul(TOKEN_COST),
            Token::Close(_) | Token::Text(_) => 0,
        }
    }
}

/// The tokens of `html`: tags with lower-case names, text with its entities decoded.
/// Comments, doctypes and processing instructions are dropped, and the content of raw
/// text elements (`script`, `style`) is one text token.
fn tokens(html: &str, work: &mut Work) -> Result<Vec<Token>, Stop> {
    let mut out = Vec::new();
    let b = html.as_bytes();
    let mut i = 0;
    let mut text = String::new();
    while i < b.len() {
        work.step(0)?;
        if b[i] != b'<' {
            let next = work.find(&html[i..], "<")?.map_or(b.len(), |n| i + n);
            text.push_str(&html[i..next]);
            i = next;
            continue;
        }
        let rest = &html[i..];
        if rest.starts_with("<!--") {
            flush(&mut text, &mut out, work)?;
            i += work.find(rest, "-->")?.map_or(rest.len(), |n| n + 3);
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            flush(&mut text, &mut out, work)?;
            i += work.find(rest, ">")?.map_or(rest.len(), |n| n + 1);
            continue;
        }
        let close = rest.starts_with("</");
        let start = if close { 2 } else { 1 };
        let name_len = work.run(&rest[start..], |c| {
            c.is_ascii_alphanumeric() || c == '-' || c == ':'
        })?;
        if name_len == 0 || !rest.as_bytes()[start].is_ascii_alphabetic() {
            // a lone `<` is text
            text.push('<');
            i += 1;
            continue;
        }
        flush(&mut text, &mut out, work)?;
        let name = rest[start..start + name_len].to_ascii_lowercase();
        let Some(end) = tag_end(&rest[start + name_len..], work)? else {
            break;
        };
        let inner = &rest[start + name_len..start + name_len + end];
        i += start + name_len + end + 1;
        if close {
            out.push(Token::Close(name));
            continue;
        }
        let closed = inner.trim_end().ends_with('/');
        out.push(Token::Open {
            name: name.clone(),
            attrs: attributes(inner.trim_end().trim_end_matches('/'), work)?,
            closed,
        });
        // raw text elements end at their own end tag only
        if matches!(name.as_str(), "script" | "style" | "textarea" | "title") && !closed {
            let n = raw_text_len(&html[i..], &name, work)?;
            let raw = &html[i..i + n];
            if !raw.is_empty() {
                out.push(Token::Text(if name == "title" || name == "textarea" {
                    decode(raw, work)?
                } else {
                    raw.to_string()
                }));
            }
            i += n;
            if i < b.len() {
                i += work
                    .find(&html[i..], ">")?
                    .map_or(html.len() - i, |n| n + 1);
            }
            out.push(Token::Close(name));
        }
    }
    flush(&mut text, &mut out, work)?;
    Ok(out)
}

/// Move the text read so far, if any, to a token of its own.
fn flush(text: &mut String, out: &mut Vec<Token>, work: &mut Work) -> Result<(), Stop> {
    if !text.is_empty() {
        out.push(Token::Text(decode(text, work)?));
        text.clear();
    }
    Ok(())
}

/// The length of the raw text that `s` starts with, up to the end tag of `name` in any
/// case, or all of `s` without one.
fn raw_text_len(s: &str, name: &str, work: &mut Work) -> Result<usize, Stop> {
    let mut at = 0;
    while let Some(n) = work.find(&s[at..], "</")? {
        at += n;
        if s.as_bytes()[at + 2..]
            .get(..name.len())
            .is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes()))
        {
            return Ok(at);
        }
        at += 2;
    }
    Ok(s.len())
}

/// The position of the `>` that ends a tag, skipping quoted attribute values.
fn tag_end(s: &str, work: &mut Work) -> Result<Option<usize>, Stop> {
    let mut quote: Option<char> = None;
    let end = work.run(s, |c| {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return false,
            _ => {}
        }
        true
    })?;
    Ok((end < s.len()).then_some(end))
}

fn attributes(s: &str, work: &mut Work) -> Result<Vec<(String, String)>, Stop> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        work.step(0)?;
        i += work.run(&s[i..], char::is_whitespace)?;
        let a = i;
        i += work.run(&s[i..], |c| !c.is_whitespace() && c != '=')?;
        if a == i {
            // a `=` without a name, or the end
            i += 1;
            continue;
        }
        let name = s[a..i].to_ascii_lowercase();
        i += work.run(&s[i..], char::is_whitespace)?;
        let mut value = "";
        if s[i..].starts_with('=') {
            i += 1;
            i += work.run(&s[i..], char::is_whitespace)?;
            if let Some(q @ ('"' | '\'')) = s[i..].chars().next() {
                i += 1;
                let n = work.run(&s[i..], |c| c != q)?;
                value = &s[i..i + n];
                i += n + 1;
            } else {
                let n = work.run(&s[i..], |c| !c.is_whitespace())?;
                value = &s[i..i + n];
                i += n;
            }
        }
        out.push((name, decode(value, work)?));
    }
    Ok(out)
}

/// Decode character references: the numeric ones and the named ones that occur in
/// ordinary prose. An unknown name stays as written.
fn decode(s: &str, work: &mut Work) -> Result<String, Stop> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = work.find(rest, "&")? {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = 1 + work.run(&rest[1..], |c| c.is_ascii_alphanumeric() || c == '#')?;
        let name = &rest[1..end];
        let semi = rest[end..].starts_with(';');
        let ch = if let Some(num) = name.strip_prefix('#') {
            let v = match num.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok(),
                None => num.parse::<u32>().ok(),
            };
            v.map(|v| char::from_u32(v).unwrap_or('\u{FFFD}'))
        } else {
            named(name)
        };
        match ch {
            Some(c) if !name.is_empty() => {
                out.push(c);
                rest = &rest[end + usize::from(semi)..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

fn named(n: &str) -> Option<char> {
    Some(match n {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "deg" => '°',
        "middot" => '·',
        "bull" => '•',
        "times" => '×',
        "divide" => '÷',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "sect" => '§',
        "para" => '¶',
        "shy" => '\u{ad}',
        "zwj" => '\u{200d}',
        "zwnj" => '\u{200c}',
        "eacute" => 'é',
        "egrave" => 'è',
        "ecirc" => 'ê',
        "aacute" => 'á',
        "agrave" => 'à',
        "acirc" => 'â',
        "auml" => 'ä',
        "ouml" => 'ö',
        "uuml" => 'ü',
        "Auml" => 'Ä',
        "Ouml" => 'Ö',
        "Uuml" => 'Ü',
        "szlig" => 'ß',
        "ccedil" => 'ç',
        "ntilde" => 'ñ',
        "oacute" => 'ó',
        "iacute" => 'í',
        "uacute" => 'ú',
        _ => return None,
    })
}

/// A page converted: its Markdown and its title.
#[derive(Debug, Default, PartialEq)]
pub struct Page {
    pub markdown: String,
    pub title: Option<String>,
}

/// The list a `<li>` belongs to: ordered, and the next number.
struct List {
    ordered: bool,
    next: u32,
}

struct Writer<'a> {
    work: Work<'a>,
    out: String,
    /// text of the current block, before it is written
    line: String,
    /// `>` prefixes of enclosing quotes
    quote: usize,
    lists: Vec<List>,
    pre: usize,
    /// the open table's rows, each a list of cells
    table: Option<Vec<Vec<String>>>,
    cell: Option<String>,
    /// a pending link target: the text written since its start
    links: Vec<(String, usize)>,
}

impl Writer<'_> {
    fn text(&mut self, t: &str) -> Result<(), Stop> {
        if let Some(c) = &mut self.cell {
            return push_inline(c, t, &mut self.work);
        }
        if self.pre > 0 {
            self.line.push_str(t);
            return self.work.spend(t.len());
        }
        push_inline(&mut self.line, t, &mut self.work)
    }

    /// Write the current block, if any, with the quote's prefix.
    fn end_block(&mut self) -> Result<(), Stop> {
        // inside a list, blocks are tight and keep the item's indentation
        let in_list = !self.lists.is_empty() && self.pre == 0;
        let text = if self.pre > 0 {
            std::mem::take(&mut self.line)
        } else {
            let t = if in_list {
                self.line.trim_end()
            } else {
                self.line.trim()
            }
            .to_string();
            self.line.clear();
            t
        };
        if text.trim().is_empty() {
            return Ok(());
        }
        // every line repeats the prefix, and every line but the first the indentation
        let lines = text.lines().count();
        let mut size = text
            .trim_end()
            .len()
            .saturating_add(lines.saturating_mul(2 * self.quote));
        if !self.lists.is_empty() {
            size = size.saturating_add((lines - 1).saturating_mul(2 * self.lists.len()));
        }
        self.work.fits(self.out.len().saturating_add(size))?;
        let prefix = "> ".repeat(self.quote);
        let indent = "  ".repeat(self.lists.len().saturating_sub(1));
        if in_list {
            if !self.out.is_empty() && !self.out.ends_with('\n') {
                self.out.push('\n');
            }
        } else if !self.out.is_empty() && !self.out.ends_with("\n\n") {
            if self.out.ends_with('\n') {
                self.out.push('\n');
            } else {
                self.out.push_str("\n\n");
            }
        }
        for (i, l) in text.lines().enumerate() {
            self.work.step(prefix.len() + indent.len() + l.len())?;
            if i > 0 {
                self.out.push('\n');
            }
            self.out.push_str(&prefix);
            if i > 0 && !self.lists.is_empty() {
                self.out.push_str(&indent);
                self.out.push_str("  ");
            }
            self.out.push_str(l);
        }
        self.out.push_str(if in_list { "\n" } else { "\n\n" });
        Ok(())
    }

    /// A list item's first line goes right after the previous item, without a blank
    /// line.
    fn item(&mut self) -> Result<(), Stop> {
        self.end_block()?;
        let depth = self.lists.len().saturating_sub(1);
        let marker = match self.lists.last_mut() {
            Some(l) if l.ordered => {
                let m = format!("{}. ", l.next);
                l.next += 1;
                m
            }
            _ => "- ".to_string(),
        };
        self.line = format!("{}{marker}", "  ".repeat(depth));
        Ok(())
    }
}

/// Append inline text, collapsing whitespace as HTML does.
fn push_inline(s: &mut String, t: &str, work: &mut Work) -> Result<(), Stop> {
    work.run(t, |c| {
        if c.is_whitespace() && c != '\u{a0}' {
            if !s.is_empty() && !s.ends_with(' ') && !s.ends_with('\n') {
                s.push(' ');
            }
        } else {
            s.push(c);
        }
        true
    })?;
    Ok(())
}

/// The words of `s`, separated by single spaces.
fn words(s: &str, work: &mut Work) -> Result<String, Stop> {
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        i += work.run(&s[i..], char::is_whitespace)?;
        let n = work.run(&s[i..], |c| !c.is_whitespace())?;
        if n > 0 && !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&s[i..i + n]);
        i += n;
    }
    Ok(out)
}

/// For each token that opens an element, the index of its end tag, or the number of tokens
/// when it has none.
fn end_tags(toks: &[Token], work: &mut Work) -> Result<Vec<usize>, Stop> {
    let mut ends = vec![toks.len(); toks.len()];
    let mut open: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, t) in toks.iter().enumerate() {
        work.step(0)?;
        match t {
            Token::Open {
                name,
                closed: false,
                ..
            } if !VOID.contains(&name.as_str()) => open.entry(name).or_default().push(i),
            Token::Close(name) => {
                if let Some(start) = open.get_mut(name.as_str()).and_then(Vec::pop) {
                    ends[start] = i;
                }
            }
            _ => {}
        }
    }
    Ok(ends)
}

/// Whether an element is marked as not shown, or as navigation.
fn hidden(attrs: &[(String, String)]) -> bool {
    attrs.iter().any(|(k, v)| {
        k == "hidden" || (k == "aria-hidden" && v == "true") || (k == "role" && v == "navigation")
    })
}

/// Whether a token opens an element that is left out with its content.
fn dropped(t: &Token) -> bool {
    let Token::Open {
        name,
        attrs,
        closed: false,
    } = t
    else {
        return false;
    };
    let n = name.as_str();
    !VOID.contains(&n)
        && (SKIP.contains(&n) || FURNITURE.contains(&n) || n == "title" || hidden(attrs))
}

/// The text of the first `<title>` that has any.
fn title(toks: &[Token], work: &mut Work) -> Result<Option<String>, Stop> {
    let mut in_title = false;
    for t in toks {
        work.step(0)?;
        match t {
            Token::Open { name, .. } if name == "title" => in_title = true,
            Token::Close(name) if name == "title" => in_title = false,
            Token::Text(s) if in_title => {
                let s = words(s, work)?;
                if !s.is_empty() {
                    return Ok(Some(s));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

/// The tokens of the main content: those of the first `<main>` or `<article>` that is
/// neither left out nor inside an element that is, or the whole page. One that is never
/// closed runs to the end of the page.
///
/// The main content can still follow the start of an element that is left out in two cases.
/// The end tags of `<head>` and `<p>` may be omitted, and a `<main>` or `<article>` then
/// ends the element. A page may also wrap its whole body in a `<form>`. Any other element
/// without an end tag leaves out the rest of the page.
fn content(toks: &[Token], ends: &[usize], work: &mut Work) -> Result<(usize, usize), Stop> {
    let mut i = 0;
    while i < toks.len() {
        work.step(toks[i].cost())?;
        if let Token::Open {
            name,
            attrs,
            closed: false,
        } = &toks[i]
        {
            if dropped(&toks[i]) {
                let ended = ends[i] == toks.len() && (name == "head" || name == "p");
                let wrapper = name == "form" && !hidden(attrs);
                if !ended && !wrapper {
                    i = ends[i];
                }
            } else if name == "main" || name == "article" {
                return Ok((i + 1, ends[i]));
            }
        }
        i += 1;
    }
    Ok((0, toks.len()))
}

/// Convert a page to Markdown of at most `max` bytes. `check` says when to stop, because
/// of a deadline or a cancel. It is called at the start, then after every [`CHECK_EVERY`]
/// bytes of work, also inside a long token, and at the end.
pub fn to_markdown(
    html: &str,
    max: usize,
    check: &dyn Fn() -> Result<(), Stop>,
) -> Result<Page, Stop> {
    check()?;
    let mut work = Work {
        check,
        max,
        left: CHECK_EVERY,
    };
    let toks = tokens(html, &mut work)?;
    let ends = end_tags(&toks, &mut work)?;
    let title = title(&toks, &mut work)?;
    let range = content(&toks, &ends, &mut work)?;
    let page = render(&toks, &ends, range, title, work)?;
    check()?;
    Ok(page)
}

/// The Markdown of the tokens in `range`.
fn render(
    toks: &[Token],
    ends: &[usize],
    range: (usize, usize),
    title: Option<String>,
    work: Work,
) -> Result<Page, Stop> {
    let mut w = Writer {
        work,
        out: String::new(),
        line: String::new(),
        quote: 0,
        lists: Vec::new(),
        pre: 0,
        table: None,
        cell: None,
        links: Vec::new(),
    };
    let mut i = range.0;
    while i < range.1 {
        let t = &toks[i];
        w.work.step(t.cost())?;
        if dropped(t) {
            i = ends[i] + 1;
            continue;
        }
        i += 1;
        match t {
            Token::Text(s) => w.text(s)?,
            Token::Open { name, attrs, .. } => {
                let n = name.as_str();
                match n {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        w.end_block()?;
                        let level = (n.as_bytes()[1] - b'0') as usize;
                        w.line = format!("{} ", "#".repeat(level));
                    }
                    "br" => {
                        if let Some(c) = &mut w.cell {
                            c.push(' ');
                        } else {
                            w.line.push('\n');
                        }
                    }
                    "hr" => {
                        w.end_block()?;
                        w.line = "---".into();
                        w.end_block()?;
                    }
                    "pre" => {
                        w.end_block()?;
                        w.pre += 1;
                        w.line = "```\n".into();
                    }
                    "code" if w.pre == 0 => w.text("`")?,
                    "strong" | "b" => w.text("**")?,
                    "em" | "i" => w.text("*")?,
                    "blockquote" => {
                        w.end_block()?;
                        w.quote += 1;
                    }
                    "ul" | "ol" => {
                        w.end_block()?;
                        let start = attrs
                            .iter()
                            .find(|(k, _)| k == "start")
                            .and_then(|(_, v)| v.parse().ok())
                            .unwrap_or(1);
                        w.lists.push(List {
                            ordered: n == "ol",
                            next: start,
                        });
                    }
                    "li" => w.item()?,
                    "table" => {
                        w.end_block()?;
                        w.table = Some(Vec::new());
                    }
                    "tr" => {
                        if let Some(t) = &mut w.table {
                            t.push(Vec::new());
                        }
                    }
                    "td" | "th" => {
                        if w.table.is_some() {
                            w.cell = Some(String::new());
                        }
                    }
                    "a" => {
                        let href = attrs
                            .iter()
                            .find(|(k, _)| k == "href")
                            .map(|(_, v)| v.clone())
                            .unwrap_or_default();
                        let at = w.cell.as_ref().map_or(w.line.len(), String::len);
                        w.links.push((href, at));
                    }
                    "img" => {
                        if let Some((_, alt)) = attrs.iter().find(|(k, _)| k == "alt")
                            && !alt.trim().is_empty()
                        {
                            w.text(&format!("[{}]", alt.trim()))?;
                        }
                    }
                    _ if BLOCK.contains(&n) => w.end_block()?,
                    _ => {}
                }
            }
            Token::Close(name) => match name.as_str() {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "li" | "dt" | "dd" => {
                    w.end_block()?
                }
                "pre" if w.pre > 0 => {
                    if !w.line.ends_with('\n') {
                        w.line.push('\n');
                    }
                    w.line.push_str("```");
                    w.end_block()?;
                    w.pre -= 1;
                }
                "code" if w.pre == 0 => w.text("`")?,
                "strong" | "b" => w.text("**")?,
                "em" | "i" => w.text("*")?,
                "blockquote" => {
                    w.end_block()?;
                    w.quote = w.quote.saturating_sub(1);
                }
                "ul" | "ol" => {
                    w.end_block()?;
                    w.lists.pop();
                    if w.lists.is_empty() && w.out.ends_with('\n') && !w.out.ends_with("\n\n") {
                        w.out.push('\n');
                    }
                }
                "td" | "th" => {
                    if let (Some(c), Some(t)) = (w.cell.take(), &mut w.table)
                        && let Some(row) = t.last_mut()
                    {
                        row.push(c.trim().replace('|', "\\|"));
                    }
                }
                "table" => {
                    if let Some(rows) = w.table.take() {
                        let rows: Vec<Vec<String>> =
                            rows.into_iter().filter(|r| !r.is_empty()).collect();
                        let width = rows.iter().map(Vec::len).max().unwrap_or(0);
                        if width > 0 {
                            // every row is padded to the widest one, so a small table
                            // can be a long text: `| a | b |` and `| --- | --- |`
                            let text: usize = rows.iter().flatten().map(String::len).sum();
                            let size = rows
                                .len()
                                .saturating_mul(3 * width + 2)
                                .saturating_add(text + 6 * width + 1);
                            w.work.fits(w.out.len().saturating_add(size))?;
                            let mut md = String::new();
                            for (i, r) in rows.iter().enumerate() {
                                w.work.step(3 * width)?;
                                let mut cells = r.clone();
                                cells.resize(width, String::new());
                                md.push_str(&format!("| {} |\n", cells.join(" | ")));
                                if i == 0 {
                                    md.push_str(&format!("|{}\n", " --- |".repeat(width)));
                                }
                            }
                            w.line = md.trim_end().to_string();
                            let pre = w.pre;
                            w.pre = 1;
                            w.end_block()?;
                            w.pre = pre;
                        }
                    }
                }
                "a" => {
                    if let Some((href, at)) = w.links.pop() {
                        let target = if let Some(c) = &mut w.cell {
                            c
                        } else {
                            &mut w.line
                        };
                        let keep = !href.is_empty()
                            && !href.starts_with('#')
                            && !href.to_ascii_lowercase().starts_with("javascript:")
                            && at <= target.len();
                        if keep {
                            // nested links copy the same text once per link
                            w.work.step(target.len() - at)?;
                            let text = target[at..].trim().to_string();
                            if !text.is_empty() && text != href {
                                target.truncate(at);
                                target.push_str(&format!("[{text}]({href})"));
                            }
                        }
                    }
                }
                n if BLOCK.contains(&n) => w.end_block()?,
                _ => {}
            },
        }
    }
    w.end_block()?;
    let markdown = w.out.trim_end().to_string();
    Ok(Page {
        markdown: if markdown.is_empty() {
            markdown
        } else {
            markdown + "\n"
        },
        title,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn to_markdown(html: &str) -> Page {
        super::to_markdown(html, usize::MAX, &|| Ok(())).unwrap()
    }

    /// [`super::to_markdown`] with the number of checks it made, where the check at
    /// `stop_at` cancels.
    fn counted(html: &str, max: usize, stop_at: usize) -> (Result<Page, Stop>, usize) {
        let calls = Cell::new(0);
        let page = super::to_markdown(html, max, &|| {
            calls.set(calls.get() + 1);
            if calls.get() == stop_at {
                return Err(Stop::Cancelled);
            }
            Ok(())
        });
        (page, calls.get())
    }

    /// Run one stage of a conversion with a fresh [`Work`], whose check at `stop_at`
    /// cancels. Returns the stage's result and the number of checks it made.
    fn stage<T>(
        stop_at: usize,
        run: impl FnOnce(Work) -> Result<T, Stop>,
    ) -> (Result<T, Stop>, usize) {
        let calls = Cell::new(0);
        let check = || {
            calls.set(calls.get() + 1);
            if calls.get() == stop_at {
                return Err(Stop::Cancelled);
            }
            Ok(())
        };
        let done = run(Work {
            check: &check,
            max: usize::MAX,
            left: CHECK_EVERY,
        });
        (done, calls.get())
    }

    /// Every loop over a page's tokens checks as it goes and stops at any of its checks,
    /// also when it only passes over elements that are left out.
    #[test]
    fn a_cancel_stops_every_loop() {
        for (html, count, markdown) in [
            ("<p>a</p>", 60_000, 20_000 * 3 - 1),
            ("<nav></nav>", 40_000, 0),
        ] {
            let page = html.repeat(20_000);
            let toks = stage(0, |mut w| tokens(&page, &mut w)).0.unwrap();
            assert_eq!(toks.len(), count);
            let ends = stage(0, |mut w| end_tags(&toks, &mut w)).0.unwrap();
            let all = (0, toks.len());
            type Run<'a> = &'a dyn Fn(Work) -> Result<(), Stop>;
            let stages: [(&str, Run); 5] = [
                ("tokens", &|mut w| tokens(&page, &mut w).map(drop)),
                ("end_tags", &|mut w| end_tags(&toks, &mut w).map(drop)),
                ("title", &|mut w| title(&toks, &mut w).map(drop)),
                ("content", &|mut w| content(&toks, &ends, &mut w).map(drop)),
                ("render", &|w| render(&toks, &ends, all, None, w).map(drop)),
            ];
            // an element that is left out is one step for its two tokens in these stages
            let least = count / 2 * TOKEN_COST / CHECK_EVERY / 2;
            let mut sum = 0;
            for (name, run) in stages {
                let (done, checks) = stage(0, run);
                assert_eq!(done, Ok(()), "{name}");
                assert!(checks >= least, "{name} of {html}: {checks} checks");
                for stop_at in [1, checks] {
                    assert_eq!(
                        stage(stop_at, run),
                        (Err(Stop::Cancelled), stop_at),
                        "{name} of {html}"
                    );
                }
                sum += checks;
            }
            // a whole conversion runs all of them, with one more check at its start and
            // one at its end; the work left over from a stage carries into the next
            let (done, checks) = counted(&page, usize::MAX, 0);
            assert_eq!(done.unwrap().markdown.len(), markdown);
            assert!(checks > sum && checks <= sum + 6, "{checks} checks, {sum}");
            for stop_at in [1, 2, checks] {
                let stopped = counted(&page, usize::MAX, stop_at);
                assert_eq!(stopped, (Err(Stop::Cancelled), stop_at));
            }
        }
    }

    /// One tag with many attributes, or one long title, is checked by its size.
    #[test]
    fn large_tokens_are_checked_by_their_size() {
        let attrs = format!("<p{}>x</p>", " a".repeat(100_000));
        let toks = stage(0, |mut w| tokens(&attrs, &mut w)).0.unwrap();
        let ends = stage(0, |mut w| end_tags(&toks, &mut w)).0.unwrap();
        assert_eq!(stage(0, |mut w| content(&toks, &ends, &mut w)).1, 1);
        let text = format!("<title>{}</title>", "x".repeat(CHECK_EVERY));
        let toks = stage(0, |mut w| tokens(&text, &mut w)).0.unwrap();
        assert_eq!(stage(0, |mut w| title(&toks, &mut w)).1, 1);
    }

    /// A long token stops at any check while it is read, whatever it is, also as the last
    /// one of the page.
    #[test]
    fn a_cancel_stops_inside_a_long_token() {
        let parts = 4;
        let long = "x".repeat(parts * CHECK_EVERY);
        for html in [
            format!("<p>a</p><!--{long}-->"),
            format!("<p>a</p><!--{long}"),
            format!("<p>a</p><!doctype {long}>"),
            format!("<p>a</p><script>{long}</script>"),
            format!("<p>a</p><style>{long}"),
            format!("<p>a</p>{long}"),
            format!("<p>a</p><{long}>"),
            format!("<p>a</p><p title=\"{long}\">"),
            format!("<p>a</p><p title={long}>"),
            format!("<p>a</p><p {long}>"),
            format!("<p>a</p><p{}>", " ".repeat(long.len())),
            format!("<p>a</p><p>{}", "&amp;".repeat(long.len() / 5)),
            format!("<p>a</p><p>&{long};"),
            format!("<title>{long}</title>"),
        ] {
            let label = &html[..20];
            let (_, read) = stage(0, |mut w| tokens(&html, &mut w));
            assert!(read >= parts - 1, "{label}: {read} checks");
            for stop_at in 1..=read {
                let (stopped, calls) = stage(stop_at, |mut w| tokens(&html, &mut w));
                assert_eq!((stopped, calls), (Err(Stop::Cancelled), stop_at), "{label}");
            }
            // the check at the start is the first, and one inside the token the second
            let (_, all) = counted(&html, usize::MAX, 0);
            assert!(all >= 2 + read, "{label}: {all} checks");
            for stop_at in [2, all] {
                let (page, calls) = counted(&html, usize::MAX, stop_at);
                assert_eq!((page, calls), (Err(Stop::Cancelled), stop_at), "{label}");
            }
        }
    }

    /// A search in parts finds what one search does, also across the parts and beside
    /// characters of several bytes.
    #[test]
    fn a_search_in_parts_finds_the_first_match() {
        for at in CHECK_EVERY - 4..CHECK_EVERY + 4 {
            for fill in ["x", "é"] {
                let head = fill.repeat(at / fill.len());
                let s = format!("{head}--><b>-->");
                for needle in ["-->", "<", "&"] {
                    let found = stage(0, |mut w| w.find(&s, needle)).0;
                    assert_eq!(found, Ok(s.find(needle)), "{needle} after {at}");
                }
            }
        }
    }

    #[test]
    fn attributes_are_read_as_written() {
        let read = |s: &str| {
            let attrs = stage(0, |mut w| attributes(s, &mut w)).0.unwrap();
            attrs
                .iter()
                .map(|(k, v)| format!("{k}:{v}"))
                .collect::<Vec<_>>()
        };
        for (s, want) in [
            ("", vec![]),
            (" = ", vec![]),
            (" Hidden ", vec!["hidden:"]),
            (
                r#" a = "x y" B='é"' c=d&amp;e f"#,
                vec!["a:x y", "b:é\"", "c:d&e", "f:"],
            ),
            (r#"a="b"c=d"#, vec!["a:b", "c:d"]),
            ("a=", vec!["a:"]),
            ("a='open", vec!["a:open"]),
        ] {
            assert_eq!(read(s), want, "{s}");
        }
    }

    /// Each closing link copies the text of the links inside it. The checks follow the
    /// bytes copied, not the number of tokens.
    #[test]
    fn nested_links_are_checked_by_their_text() {
        let links = 500;
        let text = "x".repeat(CHECK_EVERY);
        let nested = |a: &str, b: &str| format!("{}{text}{}", a.repeat(links), b.repeat(links));
        let (_, plain) = counted(&nested("<i>", "</i>"), usize::MAX, 0);
        let (_, linked) = counted(&nested("<a href=u>", "</a>"), usize::MAX, 0);
        assert!(plain < 20, "{plain}");
        assert!(linked >= links, "{linked}");
    }

    #[test]
    fn raw_text_ends_at_its_own_end_tag() {
        for (text, name, len) in [
            ("var x</SCRIPT>", "script", 5),
            ("a</b></</script>", "script", 7),
            ("é</styl</Style >", "style", 8),
            ("</script>", "script", 0),
            ("no end </scrip", "script", 14),
            ("</", "title", 2),
        ] {
            let (found, _) = stage(0, |mut w| raw_text_len(text, name, &mut w));
            assert_eq!(found, Ok(len), "{text}");
        }
        // each search stops at the first end tag, so many elements are one pass
        let html = "<script></script>".repeat(300_000);
        assert_eq!(to_markdown(&html).markdown, "");
    }

    /// A page at the limit converts, and one byte less refuses it.
    #[test]
    fn the_limit_is_exact() {
        for html in [
            "<p>one</p><p>two</p>",
            "<blockquote><blockquote><p>a<br>b<br>c</p></blockquote></blockquote>",
            "<ul><li>a<ul><li>b<br>c</li></ul></li></ul>",
            "<p>x</p><table><tr><td>a<td>b</td></tr><tr><td>c</td></tr></table>",
            "<blockquote><table><tr><td>a</td></tr><tr><td></td></tr></table></blockquote>",
        ] {
            let page = to_markdown(html);
            // the line end after the last block is not counted
            let len = page.markdown.len() - 1;
            assert_eq!(counted(html, len, 0).0, Ok(page), "{html}");
            assert_eq!(counted(html, len - 1, 0).0, Err(Stop::TooLarge), "{html}");
        }
    }

    /// Markup whose Markdown would take gigabytes is refused before it is written.
    #[test]
    fn small_pages_do_not_expand_without_bound() {
        let table = format!(
            "<table><tr>{}</tr>{}</table>",
            "<td></td>".repeat(300_000),
            "<tr><td></td></tr>".repeat(100_000)
        );
        let quotes = format!(
            "{}{}",
            "<blockquote>".repeat(100_000),
            "<p>x</p>".repeat(100_000)
        );
        let breaks = format!(
            "{}<p>{}</p>",
            "<blockquote>".repeat(100_000),
            "x<br>".repeat(100_000)
        );
        let lists = "<ul><li>x".repeat(100_000);
        for html in [table, quotes, breaks, lists] {
            assert_eq!(counted(&html, 1 << 20, 0).0, Err(Stop::TooLarge));
        }
    }

    #[test]
    fn main_content_as_markdown() {
        let html = r#"<!doctype html><html><head><title>Team page &amp; notes</title>
<style>body { color: red }</style><script>var x = "<p>no</p>";</script></head>
<body><nav><a href="/">Home</a> <a href="/teams">Teams</a></nav>
<header><h1>Acme</h1></header>
<main>
  <h1>Payments team</h1>
  <p>Ana&nbsp;Lima moved to the <a href="/teams/payments">payments team</a> this week.</p>
  <h2>Members</h2>
  <ul><li>Ana Lima</li><li>Kai <b>Berg</b><ul><li>on call</li></ul></li></ul>
  <ol start="3"><li>three</li><li>four</li></ol>
  <table><tr><th>Name</th><th>Role</th></tr><tr><td>Ana</td><td>Engineer</td></tr></table>
  <pre><code>let x = 1;
let y = 2;</code></pre>
  <blockquote><p>Ship it.</p></blockquote>
  <!-- a comment -->
  <p hidden>secret</p>
</main>
<footer>© Acme</footer></body></html>"#;
        let p = to_markdown(html);
        assert_eq!(p.title.as_deref(), Some("Team page & notes"));
        let md = &p.markdown;
        assert!(md.starts_with("# Payments team\n\n"), "{md}");
        assert!(
            md.contains("Ana\u{a0}Lima moved to the [payments team](/teams/payments) this week."),
            "{md}"
        );
        assert!(md.contains("## Members"), "{md}");
        assert!(
            md.contains("- Ana Lima\n- Kai **Berg**\n  - on call"),
            "{md}"
        );
        assert!(md.contains("3. three\n4. four"), "{md}");
        assert!(
            md.contains("| Name | Role |\n| --- | --- |\n| Ana | Engineer |"),
            "{md}"
        );
        assert!(
            md.contains("```\n`let x = 1;\nlet y = 2;`\n```")
                || md.contains("```\nlet x = 1;\nlet y = 2;\n```"),
            "{md}"
        );
        assert!(md.contains("> Ship it."), "{md}");
        for gone in ["Home", "color", "var x", "secret", "Acme\n", "©"] {
            assert!(!md.contains(gone), "{gone} in {md}");
        }
    }

    #[test]
    fn nested_articles_do_not_replace_the_outer_element() {
        for (html, want) in [
            (
                "<p>before</p><main><h1>T</h1><article>a</article><article>b</article><p>c</p></main><p>after</p>",
                "# T\n\na\n\nb\n\nc\n",
            ),
            (
                "<article><p>post</p><article>one</article><article>two</article><p>end</p></article><article>next</article>",
                "post\n\none\n\ntwo\n\nend\n",
            ),
            // only the first of two siblings is kept
            ("<article>a</article><main>b</main>", "a\n"),
            // an element that is never closed runs to the end of the page
            (
                "<p>before</p><main><p>a</p><article>b</article><p>c</p>",
                "a\n\nb\n\nc\n",
            ),
        ] {
            assert_eq!(to_markdown(html).markdown, want, "{html}");
        }
    }

    #[test]
    fn main_content_is_not_taken_from_what_is_left_out() {
        for (html, want) in [
            ("<p>Visible</p><article hidden>Draft", "Visible\n"),
            ("<p>Visible</p><article hidden>Draft</article>", "Visible\n"),
            (
                "<article hidden>Draft</article><main>Shown</main>",
                "Shown\n",
            ),
            (
                "<div hidden><article>Draft</article></div><p>Visible</p>",
                "Visible\n",
            ),
            (
                "<p>Body</p><aside><article>Related</article></aside>",
                "Body\n",
            ),
            // an element that is never closed leaves out all that follows it
            ("<p>Visible</p><article hidden><article>Draft", "Visible\n"),
            (
                "<p>Visible</p><div hidden><article>Draft</article>",
                "Visible\n",
            ),
            // omitted end tags, and a form around the whole page
            ("<p hidden>Draft<main>Shown</main>", "Shown\n"),
            (
                "<head><title>T</title><body><p>before</p><main>Shown</main>",
                "Shown\n",
            ),
            ("<form><p>before</p><main>Shown</main></form>", "Shown\n"),
            (
                "<form hidden><main>Draft</main></form><p>Visible</p>",
                "Visible\n",
            ),
        ] {
            assert_eq!(to_markdown(html).markdown, want, "{html}");
        }
    }

    #[test]
    fn without_main_the_body_is_kept() {
        let p = to_markdown("<p>One &lt;two&gt; &#x41;&#66; &unknown; & done</p><div>Next</div>");
        assert_eq!(p.markdown, "One <two> AB &unknown; & done\n\nNext\n");
        assert_eq!(p.title, None);
    }
}
