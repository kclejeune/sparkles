//! Inference proofs as a tree for a terminal, in the manner of `cargo tree`.
//!
//! The input is the JSON answer of an explanation, so a local run and a server's answer
//! print alike. A derived fact has one `via` branch, which names the rule and holds the
//! premises:
//!
//! ```text
//! ex:tom a ex:Animal
//! └─ via rdfs9 (subclass membership) [rdfs]
//!    ├─ asserted: ex:Cat rdfs:subClassOf ex:Animal [graph: default]
//!    └─ asserted: ex:tom a ex:Cat [graph: default]
//! ```

use super::diagnostic::Diagnostic;
use super::style::Style;
use anyhow::{Result, ensure};
use serde_json::Value as J;
use sparkles::reasoning::explain::term_json;
use std::collections::{BTreeSet, HashMap};

const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// What a rule concludes, in words. The rule's name stays beside it, so a rule without an
/// entry only loses the gloss.
fn gloss(rule: &str) -> Option<&'static str> {
    Some(match rule {
        "cax-sco" | "rdfs9" => "subclass membership",
        "scm-sco" | "rdfs11" => "subclass chain",
        "prp-spo1" | "rdfs7" => "subproperty",
        "scm-spo" | "rdfs5" => "subproperty chain",
        "prp-dom" | "rdfs2" => "property domain",
        "prp-rng" | "rdfs3" => "property range",
        "prp-trp" => "transitive property",
        "prp-symp" => "symmetric property",
        "prp-fp" | "prp-fp-sub" => "functional property",
        "prp-ifp" | "prp-ifp-sub" => "inverse functional property",
        "eq-sym" => "sameAs symmetry",
        "eq-trans" => "sameAs transitivity",
        "eq-rep-s" | "eq-rep-p" | "eq-rep-o" => "sameAs replacement",
        "cls-int1" | "cls-int2" => "class intersection",
        "cls-uni" => "class union",
        "cls-svf1" | "cls-svf1-dt" | "cls-svf2" => "some values from",
        "cls-avf" => "all values from",
        "cls-hv1" | "cls-hv2" => "has value",
        "cls-oo" => "enumerated class",
        "scm-eqc1" | "scm-eqc2" => "equivalent classes",
        "scm-eqp1" | "scm-eqp2" => "equivalent properties",
        _ if rule.starts_with("prp-inv") => "inverse property",
        _ if rule.starts_with("prp-spo2") => "property chain",
        _ if rule.starts_with("prp-key") => "key",
        _ => return None,
    })
}

/// Show characters that would act on the terminal or reorder the line as escapes.
fn visible(out: &mut String, c: char) {
    match c {
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\u{200e}'
        | '\u{200f}'
        | '\u{2028}'
        | '\u{2029}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}' => {
            out.push_str(&format!("\\u{:04X}", c as u32));
        }
        c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
        c => out.push(c),
    }
}

fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        visible(&mut out, c);
    }
    out
}

fn mermaid_label(text: &str) -> String {
    let safe = plain(text);
    let mut out = String::with_capacity(safe.len());
    for c in safe.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '#' => out.push_str("#35;"),
            ';' => out.push_str("#59;"),
            '[' => out.push_str("#91;"),
            ']' => out.push_str("#93;"),
            '(' => out.push_str("#40;"),
            ')' => out.push_str("#41;"),
            '{' => out.push_str("#123;"),
            '}' => out.push_str("#125;"),
            '`' => out.push_str("#96;"),
            '|' => out.push_str("#124;"),
            '\\' => out.push_str("#92;"),
            _ => out.push(c),
        }
    }
    out
}

/// A child of a tree node: its line and what hangs below it.
enum Child<'a> {
    Fact(&'a J),
    Via(&'a J),
    Text(String),
}

pub(super) struct ProofTree {
    names: Diagnostic,
    style: Style,
    repeated: bool,
    cut: bool,
    out: String,
}

impl ProofTree {
    pub fn new(prefixes: impl IntoIterator<Item = (String, String)>) -> Self {
        Self::render_with_style(prefixes, Style::plain())
    }

    pub fn render_with_style(
        prefixes: impl IntoIterator<Item = (String, String)>,
        style: Style,
    ) -> Self {
        Self {
            names: Diagnostic::new(prefixes),
            style,
            repeated: false,
            cut: false,
            out: String::new(),
        }
    }

    #[allow(dead_code)]
    pub fn with_style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    fn term(&mut self, t: &J) -> String {
        let value = t["value"].as_str().unwrap_or_default();
        match t["type"].as_str() {
            Some("uri") => plain(&self.names.name(value)),
            Some("bnode") => format!("_:{}", plain(value)),
            Some("triple") => {
                let t = &t["value"];
                let s = self.term(&t["subject"]);
                let p = self.predicate(&t["predicate"]);
                let o = self.term(&t["object"]);
                format!("<<( {s} {p} {o} )>>")
            }
            _ => self.literal(t, value),
        }
    }

    fn literal(&mut self, t: &J, value: &str) -> String {
        let datatype = t["datatype"].as_str().unwrap_or_default();
        let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
        let number = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
        match datatype.strip_prefix(XSD) {
            Some("integer") if number => return value.to_owned(),
            Some("boolean") if matches!(value, "true" | "false") => return value.to_owned(),
            _ => {}
        }
        let mut out = String::from("\"");
        for c in value.chars() {
            if matches!(c, '"' | '\\') {
                out.push('\\');
            }
            visible(&mut out, c);
        }
        out.push('"');
        if let Some(lang) = t["xml:lang"].as_str() {
            out.push_str(&format!("@{}", plain(lang)));
            if let Some(dir) = t["its:dir"].as_str() {
                out.push_str(&format!("--{}", plain(dir)));
            }
        } else if !datatype.is_empty() {
            out.push_str(&format!("^^{}", plain(&self.names.name(datatype))));
        }
        out
    }

    fn predicate(&mut self, t: &J) -> String {
        if t["type"] == "uri" && t["value"] == RDF_TYPE {
            return "a".into();
        }
        self.term(t)
    }

    fn triple(&mut self, t: &J) -> String {
        format!(
            "{} {} {}",
            self.term(&t["s"]),
            self.predicate(&t["p"]),
            self.term(&t["o"])
        )
    }

    fn fact(&mut self, node: &J) -> String {
        let mut text = match node["relation"]["name"].as_str() {
            Some(name) => {
                let args: Vec<String> = node["relation"]["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| self.term(a))
                    .collect();
                format!("{}({})", plain(name), args.join(", "))
            }
            None => self.triple(&node["triple"]),
        };
        if node["generalized"] == true {
            text.push_str(" (generalized, never stored)");
        }
        text
    }

    fn graph(&mut self, graph: &J) -> String {
        match graph {
            J::String(g) if g == "default" => "[graph: default]".into(),
            J::String(g) => format!("[graph: {}]", plain(&self.names.name(g))),
            J::Object(_) => format!("[graph: {}]", self.term(graph)),
            _ => "[RDFS-on-read schema]".into(),
        }
    }

    fn rule(node: &J) -> String {
        let name = node["rule"]["name"].as_str().unwrap_or("a rule");
        let mut text = plain(name);
        if let Some(words) = gloss(name) {
            text.push_str(&format!(" ({words})"));
        }
        if let Some(profile) = node["rule"]["profile"].as_str() {
            text.push_str(&format!(" [{}]", plain(profile)));
        }
        text
    }

    fn styled_rule(&self, node: &J) -> String {
        if !self.style.is_enabled() {
            return Self::rule(node);
        }
        let raw_name = node["rule"]["name"].as_str().unwrap_or("a rule");
        let name = plain(raw_name);
        let mut text = if let Some(words) = gloss(raw_name) {
            format!("{} {}", self.style.bold_rule(words), self.style.dim(&name))
        } else {
            self.style.bold_rule(&name)
        };
        if let Some(profile) = node["rule"]["profile"].as_str() {
            text.push(' ');
            text.push_str(&self.style.dim(format!("[{}]", plain(profile))));
        }
        text
    }

    /// The line of a node, whether its derivation hangs below it, and whether it is a
    /// missing fact from a `--why-not` hypothesis.
    fn node(&mut self, node: &J, is_root: bool) -> (String, bool, bool) {
        let fact = self.fact(node);
        if !self.style.is_enabled() {
            return match node["kind"].as_str() {
                Some("asserted") if node["missing"] == true => {
                    (format!("missing: {fact}"), false, true)
                }
                Some("asserted") => {
                    let graph = self.graph(&node["graph"]);
                    (format!("asserted: {fact} {graph}"), false, false)
                }
                Some("axiom") => (
                    format!("axiom: {fact} [{}]", Self::rule(node)),
                    false,
                    false,
                ),
                Some("ref") => {
                    self.cut = true;
                    (format!("{fact} …"), false, false)
                }
                Some("unexplained") => (
                    format!("{fact} [not explained within the search budget]"),
                    false,
                    false,
                ),
                _ if node["shared"] == true => {
                    self.repeated = true;
                    (format!("{fact} (*)"), false, false)
                }
                _ => (fact, true, false),
            };
        }
        match node["kind"].as_str() {
            Some("asserted") if node["missing"] == true => (
                format!(
                    "{} {}",
                    self.style.bold_warn("? missing:"),
                    self.style.warn(&fact)
                ),
                false,
                true,
            ),
            Some("asserted") => {
                let graph = self.graph(&node["graph"]);
                (
                    format!(
                        "{} {} {}",
                        self.style.ok("asserted:"),
                        fact,
                        self.style.accent(&graph)
                    ),
                    false,
                    false,
                )
            }
            Some("axiom") => (
                format!(
                    "{} {} {}{}{}",
                    self.style.accent("axiom:"),
                    fact,
                    self.style.dim("["),
                    self.styled_rule(node),
                    self.style.dim("]")
                ),
                false,
                false,
            ),
            Some("ref") => {
                self.cut = true;
                (format!("{fact} {}", self.style.dim("…")), false, false)
            }
            Some("unexplained") => (
                format!(
                    "{fact} {}",
                    self.style.warn("[not explained within the search budget]")
                ),
                false,
                false,
            ),
            _ if node["shared"] == true => {
                self.repeated = true;
                (format!("{fact} {}", self.style.dim("(*)")), false, false)
            }
            _ => (
                if is_root {
                    self.style.bold(&fact)
                } else {
                    fact
                },
                true,
                false,
            ),
        }
    }

    fn children<'a>(node: &'a J, out: &mut Vec<Child<'a>>) {
        for b in node["builtins"].as_array().into_iter().flatten() {
            if let Some(call) = b["call"].as_str() {
                out.push(Child::Text(call.to_owned()));
            }
        }
        for p in node["premises"].as_array().into_iter().flatten() {
            out.push(Child::Fact(p));
        }
    }

    fn branch(&mut self, indent: &str, children: Vec<Child<'_>>) {
        let last = children.len().saturating_sub(1);
        for (i, child) in children.into_iter().enumerate() {
            let mut below = Vec::new();
            let mut missing_leaf = false;
            let line = match child {
                Child::Text(call) => {
                    let text = plain(&self.names.compact(&call));
                    if self.style.is_enabled() {
                        format!("{} {}", self.style.dim("where"), self.style.warn(text))
                    } else {
                        format!("where {text}")
                    }
                }
                Child::Via(node) => {
                    Self::children(node, &mut below);
                    if self.style.is_enabled() {
                        format!("{} {}", self.style.dim("via"), self.styled_rule(node))
                    } else {
                        format!("via {}", Self::rule(node))
                    }
                }
                Child::Fact(node) => {
                    let (line, derived, is_missing) = self.node(node, false);
                    missing_leaf = is_missing;
                    if derived {
                        below.push(Child::Via(node));
                    }
                    line
                }
            };
            let (tee, bar) = if !self.style.is_enabled() {
                if i == last {
                    ("└─ ".to_owned(), "   ".to_owned())
                } else {
                    ("├─ ".to_owned(), "│  ".to_owned())
                }
            } else if i == last {
                let tee = if missing_leaf {
                    self.style.warn("└┄ ")
                } else {
                    self.style.dim("└─ ")
                };
                (tee, "   ".to_owned())
            } else {
                let tee = if missing_leaf {
                    self.style.warn("├┄ ")
                } else {
                    self.style.dim("├─ ")
                };
                (tee, self.style.dim("│  "))
            };
            self.out.push_str(&format!("{indent}{tee}{line}\n"));
            self.branch(&format!("{indent}{bar}"), below);
        }
    }

    /// One tree with its fact at the root.
    fn tree(&mut self, root: &J) {
        let (line, derived, _) = self.node(root, true);
        self.out.push_str(&line);
        self.out.push('\n');
        if derived {
            self.branch("", vec![Child::Via(root)]);
        }
    }

    /// The answer of an explanation for the triple `asked`, an object with `s`, `p`, `o`.
    pub fn explanation(mut self, asked: &J, answer: &J) -> String {
        if answer["mode"] == "whyNot" {
            self.why_not(asked, answer);
            return self.finish();
        }
        if answer["entailed"] != true {
            let fact = self.triple(asked);
            if self.style.is_enabled() {
                self.out.push_str(&format!(
                    "{}  {}\n{} {}\n",
                    self.style.badge_err("Not entailed"),
                    self.style.bold(&fact),
                    self.style.dim("└─"),
                    self.style
                        .dim("no derivation from facts you can read was found")
                ));
            } else {
                self.out.push_str(&format!(
                    "{fact}\n└─ no derivation from facts you can read was found\n"
                ));
            }
            return self.finish();
        }
        let trees = answer["trees"].as_array().map_or(&[][..], Vec::as_slice);
        let more = answer["more"] == true;
        if self.style.is_enabled() {
            let fact = self.triple(asked);
            self.out.push_str(&format!(
                "{}  {}\n",
                self.style.badge_ok("Entailed"),
                self.style.bold(&fact)
            ));
        }
        for (i, tree) in trees.iter().enumerate() {
            if trees.len() > 1 {
                let gap = if i == 0 { "" } else { "\n" };
                let label = format!(
                    "derivation {} of {}{}",
                    i + 1,
                    trees.len(),
                    if more { "+" } else { "" }
                );
                if self.style.is_enabled() {
                    self.out
                        .push_str(&format!("{gap}{}\n", self.style.dim(&label)));
                } else {
                    self.out.push_str(&format!("{gap}{label}\n"));
                }
            }
            self.tree(tree);
        }
        self.out.push('\n');
        if answer["partial"] == true {
            let msg = format!(
                "note: the derivation is partial: {}",
                plain(answer["reason"].as_str().unwrap_or("a limit was reached"))
            );
            if self.style.is_enabled() {
                self.out.push_str(&format!("{}\n", self.style.warn(msg)));
            } else {
                self.out.push_str(&format!("{msg}\n"));
            }
        } else if more {
            let msg = "note: other rules also derive this fact; raise --max-trees for more";
            if self.style.is_enabled() {
                self.out.push_str(&format!("{}\n", self.style.dim(msg)));
            } else {
                self.out.push_str(&format!("{msg}\n"));
            }
        }
        if answer["stale"] == true {
            let msg =
                "note: the inferences are stale: this explains the closure as its run computed it";
            if self.style.is_enabled() {
                self.out.push_str(&format!("{}\n", self.style.warn(msg)));
            } else {
                self.out.push_str(&format!("{msg}\n"));
            }
        }
        if let Some(commit) = answer["commit"].as_u64() {
            let depth = trees.iter().filter_map(|t| t["depth"].as_u64()).max();
            let msg = format!("depth {}, from commit {commit}", depth.unwrap_or(0));
            if self.style.is_enabled() {
                self.out.push_str(&format!("{}\n", self.style.dim(msg)));
            } else {
                self.out.push_str(&format!("{msg}\n"));
            }
        }
        self.finish()
    }

    fn why_not(&mut self, asked: &J, answer: &J) {
        let fact = self.triple(asked);
        if answer["entailed"] == true {
            if self.style.is_enabled() {
                self.out.push_str(&format!(
                    "{}  {}\n{} {}\n",
                    self.style.badge_ok("Entailed"),
                    self.style.bold(&fact),
                    self.style.dim("└─"),
                    self.style.dim("the triple is already entailed")
                ));
            } else {
                self.out
                    .push_str(&format!("{fact}\n└─ the triple is already entailed\n"));
            }
            return;
        }
        let found = items(&answer["hypotheses"]);
        if self.style.is_enabled() {
            let badge = if found.is_empty() {
                String::new()
            } else {
                let noun = if found.len() == 1 {
                    "hypothesis"
                } else {
                    "hypotheses"
                };
                format!(
                    "  {}",
                    self.style.badge_warn(&format!("{} {noun}", found.len()))
                )
            };
            self.out.push_str(&format!(
                "{}  {}{badge}\n",
                self.style.badge_err("Not entailed"),
                self.style.bold(&fact)
            ));
        } else {
            self.out.push_str(&format!("{fact}\n└─ not entailed\n"));
        }
        for rule in answer["rules"].as_array().into_iter().flatten() {
            for block in rule["blockedBy"].as_array().into_iter().flatten() {
                let call = self
                    .names
                    .compact(block["call"].as_str().unwrap_or_default());
                let msg = format!(
                    "note: {} is blocked by {}",
                    plain(rule["name"].as_str().unwrap_or("a rule")),
                    plain(&call)
                );
                if self.style.is_enabled() {
                    self.out.push_str(&format!("{}\n", self.style.warn(msg)));
                } else {
                    self.out.push_str(&format!("{msg}\n"));
                }
            }
        }
        for (i, h) in found.iter().enumerate() {
            let missing = items(&h["missing"]);
            let n = missing.len();
            if self.style.is_enabled() {
                self.out.push_str(&format!(
                    "\n{} {n} missing fact{} would entail it\n",
                    self.style
                        .bold_warn(format!("hypothesis {} of {}:", i + 1, found.len())),
                    if n == 1 { "" } else { "s" }
                ));
            } else {
                self.out.push_str(&format!(
                    "\nhypothesis {} of {}: {n} missing fact{} would entail it\n",
                    i + 1,
                    found.len(),
                    if n == 1 { "" } else { "s" }
                ));
            }
            // the tree can be cut above these facts, so the list does not depend on it
            for t in missing {
                let fact = self.triple(t);
                if self.style.is_enabled() {
                    self.out.push_str(&format!(
                        "{} {}\n",
                        self.style.bold_warn("? +"),
                        self.style.warn(&fact)
                    ));
                } else {
                    self.out.push_str(&format!("+ {fact}\n"));
                }
            }
            let holes: Vec<String> = items(&h["placeholders"])
                .iter()
                .filter_map(J::as_str)
                .map(|p| format!("_:{}", plain(p)))
                .collect();
            if !holes.is_empty() {
                let msg = format!(
                    "note: {} stand{} for any resource that satisfies these facts",
                    holes.join(", "),
                    if holes.len() == 1 { "s" } else { "" }
                );
                if self.style.is_enabled() {
                    self.out.push_str(&format!("{}\n", self.style.dim(msg)));
                } else {
                    self.out.push_str(&format!("{msg}\n"));
                }
            }
            self.out.push('\n');
            self.tree(&h["tree"]);
            match h["inconsistent"].as_bool() {
                Some(true) => {
                    let msg = "note: adding these facts introduces a new inconsistency";
                    if self.style.is_enabled() {
                        self.out
                            .push_str(&format!("{}\n", self.style.bold_err(msg)));
                    } else {
                        self.out.push_str(&format!("{msg}\n"));
                    }
                }
                Some(false) => {}
                None => {
                    let msg = "note: the consistency check is incomplete";
                    if self.style.is_enabled() {
                        self.out.push_str(&format!("{}\n", self.style.warn(msg)));
                    } else {
                        self.out.push_str(&format!("{msg}\n"));
                    }
                }
            }
        }
        self.out.push('\n');
        if found.is_empty() {
            let msg = "no verified hypotheses within the limits";
            if self.style.is_enabled() {
                self.out.push_str(&format!("{}\n", self.style.dim(msg)));
            } else {
                self.out.push_str(&format!("{msg}\n"));
            }
        }
        if answer["complete"] == false {
            let msg = "note: the search is incomplete; other hypotheses may exist";
            if self.style.is_enabled() {
                self.out.push_str(&format!("{}\n", self.style.warn(msg)));
            } else {
                self.out.push_str(&format!("{msg}\n"));
            }
        }
    }

    /// The minimal asserted supports of diagnostics findings, from the report's JSON.
    ///
    /// When styling is enabled, groups `TBox axioms` and `ABox assertions` feeding into
    /// `✗ <check> at <focus>`; in plain mode keeps the compact flat listing for backwards
    /// compatibility with existing CLI tests.
    pub fn justifications(mut self, report: &J) -> String {
        if self.style.is_enabled() {
            return self.justifications_grouped(report);
        }
        for result in report["results"].as_array().into_iter().flatten() {
            let finding = &result["finding"];
            if let Some(check) = finding["check"].as_str() {
                let focus = self.term(&finding["focus"]);
                self.out
                    .push_str(&format!("justification for {} at {focus}\n", plain(check)));
            }
            let supports = result["justifications"]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            for (i, support) in supports.iter().enumerate() {
                if supports.len() > 1 {
                    self.out
                        .push_str(&format!("support {} of {}\n", i + 1, supports.len()));
                }
                let mut facts = Vec::new();
                for fact in support["facts"].as_array().into_iter().flatten() {
                    let t = &fact["triple"];
                    let triple = format!(
                        "{} {} {}",
                        self.term(&t[0]),
                        self.predicate(&t[1]),
                        self.term(&t[2])
                    );
                    let role = if fact["role"] == "schema" {
                        "schema"
                    } else {
                        "asserted"
                    };
                    let graph = self.graph(&fact["graph"]);
                    facts.push(format!("{role}: {triple} {graph}"));
                }
                if facts.is_empty() {
                    facts.push("the rules entail this without asserted facts".into());
                }
                let last = facts.len() - 1;
                for (i, fact) in facts.iter().enumerate() {
                    let tee = if i == last { "└─" } else { "├─" };
                    self.out.push_str(&format!("{tee} {fact}\n"));
                }
            }
            if result["complete"] == false {
                self.out.push_str("note: support search incomplete\n");
            }
        }
        self.finish()
    }

    /// Minimal justifications grouped into `TBox axioms` and `ABox assertions` feeding
    /// into `✗ <check> at <focus>`, emitting zero ANSI when `self.style` is plain.
    pub fn justifications_grouped(mut self, report: &J) -> String {
        for result in report["results"].as_array().into_iter().flatten() {
            let finding = &result["finding"];
            if let Some(check) = finding["check"].as_str() {
                let focus = self.term(&finding["focus"]);
                let check = plain(check);
                if self.style.is_enabled() {
                    self.out.push_str(&format!(
                        "{} {} {}\n",
                        self.style.badge_err(&check),
                        self.style.dim("at"),
                        self.style.bold(&focus)
                    ));
                } else {
                    self.out.push_str(&format!("✗ {check} at {focus}\n"));
                }
            }
            let supports = result["justifications"]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            for (i, support) in supports.iter().enumerate() {
                if supports.len() > 1 {
                    let label = format!("support {} of {}", i + 1, supports.len());
                    if self.style.is_enabled() {
                        self.out.push_str(&format!("{}\n", self.style.dim(&label)));
                    } else {
                        self.out.push_str(&format!("{label}\n"));
                    }
                }
                let mut tbox = Vec::new();
                let mut abox = Vec::new();
                for fact in support["facts"].as_array().into_iter().flatten() {
                    let t = &fact["triple"];
                    let triple = format!(
                        "{} {} {}",
                        self.term(&t[0]),
                        self.predicate(&t[1]),
                        self.term(&t[2])
                    );
                    let graph = self.graph(&fact["graph"]);
                    if fact["role"] == "schema" {
                        tbox.push((triple, graph));
                    } else {
                        abox.push((triple, graph));
                    }
                }
                if tbox.is_empty() && abox.is_empty() {
                    let msg = "the rules entail this without asserted facts";
                    if self.style.is_enabled() {
                        self.out.push_str(&format!(
                            "{} {}\n",
                            self.style.dim("└─"),
                            self.style.dim(msg)
                        ));
                    } else {
                        self.out.push_str(&format!("└─ {msg}\n"));
                    }
                    continue;
                }
                let mut groups = Vec::new();
                if !tbox.is_empty() {
                    groups.push(("TBox axioms", true, tbox));
                }
                if !abox.is_empty() {
                    groups.push(("ABox assertions", false, abox));
                }
                let last_group = groups.len() - 1;
                for (gi, (title, is_tbox, entries)) in groups.into_iter().enumerate() {
                    let is_last_group = gi == last_group;
                    let group_tee = if self.style.is_enabled() {
                        self.style.dim(if is_last_group { "└─ " } else { "├─ " })
                    } else if is_last_group {
                        "└─ ".to_owned()
                    } else {
                        "├─ ".to_owned()
                    };
                    let bar = if is_last_group {
                        "   ".to_owned()
                    } else if self.style.is_enabled() {
                        self.style.dim("│  ")
                    } else {
                        "│  ".to_owned()
                    };
                    let heading = if !self.style.is_enabled() {
                        title.to_owned()
                    } else if is_tbox {
                        self.style.bold_rule(title)
                    } else {
                        self.style.bold_accent(title)
                    };
                    self.out.push_str(&format!("{group_tee}{heading}\n"));
                    let last_entry = entries.len() - 1;
                    for (ei, (triple, graph)) in entries.into_iter().enumerate() {
                        let entry_tee = if self.style.is_enabled() {
                            self.style.dim(if ei == last_entry {
                                "└─ "
                            } else {
                                "├─ "
                            })
                        } else if ei == last_entry {
                            "└─ ".to_owned()
                        } else {
                            "├─ ".to_owned()
                        };
                        if self.style.is_enabled() {
                            self.out.push_str(&format!(
                                "{bar}{entry_tee}{triple} {}\n",
                                self.style.accent(&graph)
                            ));
                        } else {
                            self.out
                                .push_str(&format!("{bar}{entry_tee}{triple} {graph}\n"));
                        }
                    }
                }
            }
            if result["complete"] == false {
                let msg = "note: support search incomplete";
                if self.style.is_enabled() {
                    self.out.push_str(&format!("{}\n", self.style.warn(msg)));
                } else {
                    self.out.push_str(&format!("{msg}\n"));
                }
            }
        }
        self.finish()
    }

    /// Render a `--why` or `--why-not` explanation as a Mermaid `flowchart TD` diagram.
    pub fn explanation_mermaid(mut self, asked: &J, answer: &J) -> String {
        let mut flow = MermaidFlow::default();
        if let Some(commit) = answer["commit"].as_u64() {
            flow.comment(&format!("commit: {commit}"));
        }
        if answer["mode"] == "whyNot" {
            let fact = self.triple(asked);
            if answer["entailed"] == true {
                let id = flow.node("C", &format!("✓ Already entailed: {fact}"), "conclusion");
                let _ = id;
            } else {
                for rule in answer["rules"].as_array().into_iter().flatten() {
                    for block in rule["blockedBy"].as_array().into_iter().flatten() {
                        let call = self
                            .names
                            .compact(block["call"].as_str().unwrap_or_default());
                        let msg = format!(
                            "⚠ Blocked rule: {} blocked by {}",
                            plain(rule["name"].as_str().unwrap_or("a rule")),
                            plain(&call)
                        );
                        let _ = flow.node("W", &msg, "warning");
                    }
                }
                let found = items(&answer["hypotheses"]);
                if found.is_empty() {
                    let target = flow.node("C", &format!("✗ Not entailed: {fact}"), "missing");
                    let note =
                        flow.node("N", "No verified hypotheses within limits", "unexplained");
                    flow.edge(&note, &target, true);
                } else {
                    for (i, h) in found.iter().enumerate() {
                        let missing = items(&h["missing"]);
                        let n = missing.len();
                        let title = format!(
                            "Hypothesis {}: {n} missing fact{}",
                            i + 1,
                            if n == 1 { "" } else { "s" }
                        );
                        flow.open_subgraph(&format!("H{}", i + 1), &title);
                        let mut seen_ids = HashMap::new();
                        let mut emitted_missing = BTreeSet::new();
                        let root_id = self.mermaid_node(
                            &h["tree"],
                            true,
                            true,
                            &mut flow,
                            &mut seen_ids,
                            &mut emitted_missing,
                        );
                        for t in missing {
                            let text = self.triple(t);
                            if !emitted_missing.contains(&text) {
                                let mid = flow.node("M", &format!("? missing: {text}"), "missing");
                                flow.edge(&mid, &root_id, true);
                            }
                        }
                        match h["inconsistent"].as_bool() {
                            Some(true) => {
                                let wid = flow.node(
                                    "W",
                                    "⚠ Inconsistency warning: adding these facts introduces a new inconsistency",
                                    "finding",
                                );
                                flow.edge(&root_id, &wid, true);
                            }
                            Some(false) if h["consistencyComplete"] == false => {
                                let wid = flow.node(
                                    "W",
                                    "⚠ Note: consistency check is incomplete",
                                    "warning",
                                );
                                flow.edge(&root_id, &wid, true);
                            }
                            Some(false) => {}
                            None => {
                                let wid = flow.node(
                                    "W",
                                    "⚠ Note: consistency check is incomplete",
                                    "warning",
                                );
                                flow.edge(&root_id, &wid, true);
                            }
                        }
                        flow.close_subgraph();
                    }
                }
                if answer["complete"] == false {
                    let _ = flow.node(
                        "W",
                        "⚠ Search incomplete: other hypotheses may exist",
                        "warning",
                    );
                }
            }
            self.emit_mermaid_answer_notes(answer, &mut flow);
            return flow.finish();
        }
        if answer["entailed"] != true {
            let fact = self.triple(asked);
            let _ = flow.node("C", &format!("✗ Not entailed: {fact}"), "missing");
            self.emit_mermaid_answer_notes(answer, &mut flow);
            return flow.finish();
        }
        let trees = answer["trees"].as_array().map_or(&[][..], Vec::as_slice);
        let multi = trees.len() > 1;
        let mut seen_ids = HashMap::new();
        for (i, tree) in trees.iter().enumerate() {
            if multi {
                flow.open_subgraph(&format!("D{}", i + 1), &format!("Derivation {}", i + 1));
            }
            let mut emitted_missing = BTreeSet::new();
            let _ = self.mermaid_node(
                tree,
                true,
                false,
                &mut flow,
                &mut seen_ids,
                &mut emitted_missing,
            );
            if multi {
                flow.close_subgraph();
            }
        }
        self.emit_mermaid_answer_notes(answer, &mut flow);
        flow.finish()
    }

    fn emit_mermaid_answer_notes(&self, answer: &J, flow: &mut MermaidFlow) {
        if answer["partial"] == true {
            let reason = plain(answer["reason"].as_str().unwrap_or("a limit was reached"));
            let _ = flow.node("W", &format!("⚠ Partial derivation: {reason}"), "warning");
        } else if answer["more"] == true {
            let _ = flow.node(
                "W",
                "Note: other rules also derive this fact (raise --max-trees)",
                "unexplained",
            );
        }
        if answer["stale"] == true {
            let _ = flow.node(
                "W",
                "⚠ Stale inferences: explains closure as previously computed",
                "warning",
            );
        }
        if answer["readAtHead"] == true {
            let _ = flow.node(
                "W",
                "⚠ History fallback: explains current data at head",
                "warning",
            );
        }
    }

    fn mermaid_node(
        &mut self,
        node: &J,
        is_root: bool,
        hypothetical: bool,
        flow: &mut MermaidFlow,
        seen_ids: &mut HashMap<u64, String>,
        emitted_missing: &mut BTreeSet<String>,
    ) -> String {
        if node["shared"] == true {
            if let Some(nid) = node["id"].as_u64()
                && let Some(existing) = seen_ids.get(&nid)
            {
                return existing.clone();
            }
            let fact = self.fact(node);
            let sid = flow.node("S", &format!("shared ref (*): {fact}"), "shared");
            if let Some(nid) = node["id"].as_u64() {
                seen_ids.entry(nid).or_insert_with(|| sid.clone());
            }
            return sid;
        }
        let fact = self.fact(node);
        let kind = node["kind"].as_str().unwrap_or("derived");
        let id = match kind {
            "asserted" if node["missing"] == true => {
                emitted_missing.insert(fact.clone());
                flow.node("M", &format!("? missing: {fact}"), "missing")
            }
            "asserted" => {
                let graph = self.graph(&node["graph"]);
                flow.node("F", &format!("asserted: {fact} {graph}"), "asserted")
            }
            "axiom" => {
                let r = Self::rule(node);
                flow.node("A", &format!("axiom: {fact} [{r}]"), "axiom")
            }
            "ref" => flow.node("U", &format!("{fact} …"), "unexplained"),
            "unexplained" => flow.node("U", &format!("{fact} [not explained]"), "unexplained"),
            _ => {
                let (prefix, label, class) = if is_root && hypothetical {
                    ("C", format!("? Hypothetical: {fact}"), "hypothetical")
                } else if is_root {
                    ("C", format!("✓ {fact}"), "conclusion")
                } else {
                    ("N", fact, "derived")
                };
                let fid = flow.node(prefix, &label, class);
                let rule_label = Self::rule(node);
                let rid = flow.rule_node(&rule_label);
                flow.edge(&rid, &fid, is_root && hypothetical);
                for b in node["builtins"].as_array().into_iter().flatten() {
                    if let Some(call) = b["call"].as_str() {
                        let compacted = plain(&self.names.compact(call));
                        let bid = flow.node("B", &format!("where {compacted}"), "builtin");
                        flow.edge(&bid, &rid, true);
                    }
                }
                for p in node["premises"].as_array().into_iter().flatten() {
                    let is_missing = p["kind"] == "asserted" && p["missing"] == true;
                    let pid =
                        self.mermaid_node(p, false, hypothetical, flow, seen_ids, emitted_missing);
                    flow.edge(&pid, &rid, is_missing);
                }
                fid
            }
        };
        if let Some(nid) = node["id"].as_u64() {
            seen_ids.entry(nid).or_insert_with(|| id.clone());
        }
        id
    }

    /// Render minimal justifications (or diagnostics findings) as a Mermaid `flowchart TD`.
    pub fn justifications_mermaid(mut self, report: &J) -> String {
        let mut flow = MermaidFlow::default();
        let results = report["results"].as_array().map_or(&[][..], Vec::as_slice);
        if !results.is_empty() {
            let multi_results = results.len() > 1;
            let mut emitted_incomplete = false;
            for (ri, result) in results.iter().enumerate() {
                let finding = &result["finding"];
                let check = plain(finding["check"].as_str().unwrap_or("finding"));
                let focus = self.term(&finding["focus"]);
                let supports = result["justifications"]
                    .as_array()
                    .map_or(&[][..], Vec::as_slice);
                if multi_results {
                    flow.open_subgraph(&format!("F{}", ri + 1), &format!("{check} at {focus}"));
                }
                let finding_id = flow.node("X", &format!("✗ {check} at {focus}"), "finding");
                for (si, support) in supports.iter().enumerate() {
                    if supports.len() > 1 {
                        flow.open_subgraph(
                            &format!("S{}_{}", ri + 1, si + 1),
                            &format!("Support {}", si + 1),
                        );
                    }
                    let facts = support["facts"].as_array().map_or(&[][..], Vec::as_slice);
                    if facts.is_empty() {
                        let rid = flow.rule_node("Rule program (no asserted facts)");
                        flow.edge(&rid, &finding_id, false);
                    } else {
                        for fact in facts {
                            let t = &fact["triple"];
                            let triple = format!(
                                "{} {} {}",
                                self.term(&t[0]),
                                self.predicate(&t[1]),
                                self.term(&t[2])
                            );
                            let graph = self.graph(&fact["graph"]);
                            let is_schema = fact["role"] == "schema";
                            let prefix = if is_schema { "TBox" } else { "ABox" };
                            let class = if is_schema { "tbox" } else { "abox" };
                            let fid = flow.node(
                                if is_schema { "T" } else { "A" },
                                &format!("{prefix}: {triple} {graph}"),
                                class,
                            );
                            flow.edge(&fid, &finding_id, false);
                        }
                    }
                    if supports.len() > 1 {
                        flow.close_subgraph();
                    }
                }
                if result["complete"] == false {
                    emitted_incomplete = true;
                    let wid = flow.node(
                        "W",
                        "⚠ Support search incomplete: other justifications may exist",
                        "warning",
                    );
                    flow.edge(&wid, &finding_id, true);
                }
                if multi_results {
                    flow.close_subgraph();
                }
            }
            if !emitted_incomplete
                && (report["complete"] == false || report["justificationsComplete"] == false)
            {
                let _ = flow.node(
                    "W",
                    "⚠ Support search incomplete: other justifications may exist",
                    "warning",
                );
            }
            self.emit_mermaid_report_notes(report, &mut flow);
            return flow.finish();
        }
        // Fallback for diagnostics JSON (`findings` array, with or without attached justification)
        let mut emitted_incomplete = false;
        for finding in report["findings"].as_array().into_iter().flatten() {
            let check = plain(finding["check"].as_str().unwrap_or("finding"));
            let focus = self.term(&finding["focus"]);
            let finding_id = flow.node("X", &format!("✗ {check} at {focus}"), "finding");
            if let Some(facts) = finding["justification"]["facts"].as_array() {
                if facts.is_empty() {
                    let rid = flow.rule_node("Rule program (no asserted facts)");
                    flow.edge(&rid, &finding_id, false);
                } else {
                    for fact in facts {
                        let t = &fact["triple"];
                        let triple = format!(
                            "{} {} {}",
                            self.term(&t[0]),
                            self.predicate(&t[1]),
                            self.term(&t[2])
                        );
                        let graph = self.graph(&fact["graph"]);
                        let is_schema = fact["role"] == "schema";
                        let prefix = if is_schema { "TBox" } else { "ABox" };
                        let class = if is_schema { "tbox" } else { "abox" };
                        let fid = flow.node(
                            if is_schema { "T" } else { "A" },
                            &format!("{prefix}: {triple} {graph}"),
                            class,
                        );
                        flow.edge(&fid, &finding_id, false);
                    }
                }
            } else if let Some(rule) = finding["rule"].as_str() {
                let rid = flow.rule_node(&plain(rule));
                flow.edge(&rid, &finding_id, false);
            }
            if finding["justificationComplete"] == false {
                emitted_incomplete = true;
                let wid = flow.node(
                    "W",
                    "⚠ Support search incomplete: other justifications may exist",
                    "warning",
                );
                flow.edge(&wid, &finding_id, true);
            }
        }
        if !emitted_incomplete
            && (report["complete"] == false || report["justificationsComplete"] == false)
        {
            let _ = flow.node(
                "W",
                "⚠ Support search incomplete: other justifications may exist",
                "warning",
            );
        }
        self.emit_mermaid_report_notes(report, &mut flow);
        flow.finish()
    }

    fn emit_mermaid_report_notes(&self, report: &J, flow: &mut MermaidFlow) {
        if report["status"] == "incomplete" {
            let _ = flow.node(
                "W",
                "⚠ Diagnostics incomplete: one or more checks did not finish",
                "warning",
            );
        }
        for check in report["checks"].as_array().into_iter().flatten() {
            let id = plain(check["id"].as_str().unwrap_or("check"));
            match check["status"].as_str() {
                Some("truncated") => {
                    let _ = flow.node(
                        "W",
                        &format!("⚠ Check {id} truncated: raise --limit for more findings"),
                        "warning",
                    );
                }
                Some("timeout") => {
                    let _ = flow.node("W", &format!("⚠ Check {id} timed out"), "warning");
                }
                Some("error") => {
                    let err = plain(check["error"].as_str().unwrap_or("error"));
                    let _ = flow.node("W", &format!("⚠ Check {id} error: {err}"), "warning");
                }
                _ => {}
            }
        }
        let inf = &report["scope"]["inferences"];
        if inf["included"] == true && inf["stale"].as_bool() != Some(false) {
            let label = match (inf["stale"].as_bool(), inf["commitsSince"].as_u64()) {
                (Some(true), Some(n)) if n > 0 => format!(
                    "⚠ Stale inferences ({n} {} behind): findings using inferences may be outdated",
                    if n == 1 { "commit" } else { "commits" }
                ),
                (None, _) => {
                    "⚠ Stale inferences (freshness unknown): findings using inferences may be outdated"
                        .to_owned()
                }
                _ => "⚠ Stale inferences: findings using inferences may be outdated".to_owned(),
            };
            let _ = flow.node("W", &label, "warning");
        }
    }

    fn finish(mut self) -> String {
        if self.repeated {
            let msg = "(*) the proof of this fact is shown above";
            if self.style.is_enabled() {
                self.out.push_str(&format!("{}\n", self.style.dim(msg)));
            } else {
                self.out.push_str(&format!("{msg}\n"));
            }
        }
        if self.cut {
            let msg = "…   the proof goes deeper; raise --max-depth to see it";
            if self.style.is_enabled() {
                self.out.push_str(&format!("{}\n", self.style.dim(msg)));
            } else {
                self.out.push_str(&format!("{msg}\n"));
            }
        }
        let generated = self.names.generated();
        if !generated.is_empty() {
            if self.style.is_enabled() {
                self.out
                    .push_str(&format!("{}\n", self.style.dim("Prefixes:")));
                for ns in generated {
                    self.out
                        .push_str(&format!("  {}\n", self.style.dim(plain(&ns))));
                }
            } else {
                for ns in generated {
                    self.out.push_str(&format!("prefix {}\n", plain(&ns)));
                }
            }
        }
        self.out
    }
}

#[derive(Default)]
struct MermaidFlow {
    counter: usize,
    indent: usize,
    lines: Vec<String>,
    classes: BTreeSet<&'static str>,
}

impl MermaidFlow {
    fn pad(&self) -> String {
        "  ".repeat(self.indent + 1)
    }

    fn next_id(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}{}", self.counter)
    }

    fn node(&mut self, prefix: &str, label: &str, class: &'static str) -> String {
        let id = self.next_id(prefix);
        let escaped = mermaid_label(label);
        self.classes.insert(class);
        self.lines
            .push(format!("{}{id}[\"{escaped}\"]:::{class}", self.pad()));
        id
    }

    fn rule_node(&mut self, label: &str) -> String {
        let id = self.next_id("R");
        let escaped = mermaid_label(label);
        self.classes.insert("rule");
        self.lines
            .push(format!("{}{id}([\"{escaped}\"]):::rule", self.pad()));
        id
    }

    fn edge(&mut self, from: &str, to: &str, dashed: bool) {
        let arrow = if dashed { "-.->" } else { "-->" };
        self.lines
            .push(format!("{}{from} {arrow} {to}", self.pad()));
    }

    fn comment(&mut self, text: &str) {
        self.lines.push(format!("{}%% {}", self.pad(), plain(text)));
    }

    fn open_subgraph(&mut self, id: &str, title: &str) {
        let escaped = mermaid_label(title);
        self.lines
            .push(format!("{}subgraph {id}[\"{escaped}\"]", self.pad()));
        self.indent += 1;
    }

    fn close_subgraph(&mut self) {
        self.indent = self.indent.saturating_sub(1);
        self.lines.push(format!("{}end", self.pad()));
    }

    fn finish(self) -> String {
        let mut out = String::from("flowchart TD\n");
        for line in self.lines {
            out.push_str(&line);
            out.push('\n');
        }
        for class in self.classes {
            let def = match class {
                "asserted" => "classDef asserted fill:#ecfdf5,stroke:#059669,color:#065f46",
                "axiom" => "classDef axiom fill:#eff6ff,stroke:#2563eb,color:#1e40af",
                "rule" => "classDef rule fill:#fdf4ff,stroke:#9333ea,color:#6b21a8",
                "derived" => "classDef derived fill:#f8fafc,stroke:#475569,color:#0f172a",
                "conclusion" => {
                    "classDef conclusion fill:#ecfdf5,stroke:#059669,stroke-width:2px,color:#064e3b"
                }
                "hypothetical" => {
                    "classDef hypothetical fill:#fffbeb,stroke:#d97706,stroke-width:2px,stroke-dasharray:5 5,color:#92400e"
                }
                "missing" => {
                    "classDef missing fill:#fffbeb,stroke:#d97706,stroke-dasharray:5 5,color:#92400e"
                }
                "warning" => {
                    "classDef warning fill:#fffbeb,stroke:#d97706,stroke-width:1.5px,stroke-dasharray:4 4,color:#92400e"
                }
                "shared" => {
                    "classDef shared fill:#f1f5f9,stroke:#64748b,stroke-dasharray:3 3,color:#334155"
                }
                "builtin" => "classDef builtin fill:#fefce8,stroke:#ca8a04,color:#854d0e",
                "unexplained" => {
                    "classDef unexplained fill:#f1f5f9,stroke:#64748b,stroke-dasharray:3 3,color:#334155"
                }
                "tbox" => "classDef tbox fill:#fdf4ff,stroke:#9333ea,color:#6b21a8",
                "abox" => "classDef abox fill:#ecfeff,stroke:#0891b2,color:#155e75",
                "finding" => {
                    "classDef finding fill:#fef2f2,stroke:#dc2626,stroke-width:2px,color:#991b1b"
                }
                _ => continue,
            };
            out.push_str("  ");
            out.push_str(def);
            out.push('\n');
        }
        out
    }
}

fn items(list: &J) -> &[J] {
    list.as_array().map_or(&[], Vec::as_slice)
}

/// The list `node[key]`, empty when the key is absent. A value of any other type is refused,
/// because reading it as empty would print a proof without its causes.
fn list<'a>(node: &'a J, key: &str) -> Result<&'a [J]> {
    match node.get(key) {
        None => Ok(&[]),
        Some(J::Array(list)) => Ok(list),
        Some(_) => anyhow::bail!("its field {key} is not a list"),
    }
}

/// The list `node[key]` of conditions, each of which has a `call`.
fn check_calls(node: &J, key: &str) -> Result<()> {
    ensure!(
        list(node, key)?.iter().all(|c| c["call"].is_string()),
        "a condition has no call"
    );
    Ok(())
}

/// Fail unless `answer` has the shape of an explanation in `mode`, so that an empty or
/// unrelated document is not printed as "no derivation".
pub(super) fn check_answer(mode: &str, answer: &J) -> Result<()> {
    ensure!(answer["mode"] == mode, "its mode is not {mode}");
    let Some(entailed) = answer["entailed"].as_bool() else {
        anyhow::bail!("it does not say whether the triple is entailed");
    };
    if mode == "why" {
        let trees = list(answer, "trees")?;
        ensure!(!entailed || !trees.is_empty(), "it holds no derivation");
        return trees.iter().try_for_each(check_node);
    }
    let hypotheses = list(answer, "hypotheses")?;
    for rule in list(answer, "rules")? {
        ensure!(rule.is_object(), "a rule is not an object");
        check_calls(rule, "blockedBy")?;
    }
    for h in hypotheses {
        let missing = list(h, "missing")?;
        ensure!(!missing.is_empty(), "a hypothesis names no missing fact");
        missing.iter().try_for_each(check_triple)?;
        ensure!(
            list(h, "placeholders")?.iter().all(J::is_string),
            "a placeholder is no name"
        );
        check_node(&h["tree"])?;
    }
    if !entailed {
        ensure!(
            answer["hypotheses"].is_array() && answer["complete"].is_boolean(),
            "it holds no result of the search"
        );
    }
    Ok(())
}

fn check_node(node: &J) -> Result<()> {
    let kind = node["kind"].as_str().unwrap_or_default();
    ensure!(
        matches!(
            kind,
            "asserted" | "axiom" | "derived" | "ref" | "unexplained"
        ),
        "a derivation has a node of an unknown kind"
    );
    if let Some(relation) = node.get("relation") {
        ensure!(relation["name"].is_string(), "a relation has no name");
        list(relation, "args")?.iter().try_for_each(check_term)?;
    } else {
        check_triple(&node["triple"])?;
    }
    check_calls(node, "builtins")?;
    list(node, "premises")?.iter().try_for_each(check_node)
}

fn check_triple(t: &J) -> Result<()> {
    ["s", "p", "o"].iter().try_for_each(|k| check_term(&t[*k]))
}

fn check_term(t: &J) -> Result<()> {
    let v = &t["value"];
    match t["type"].as_str() {
        Some("uri" | "bnode" | "literal") if v.is_string() => Ok(()),
        Some("triple") => ["subject", "predicate", "object"]
            .iter()
            .try_for_each(|k| check_term(&v[*k])),
        _ => anyhow::bail!("a fact has a malformed term"),
    }
}

/// A triple as the object that [`ProofTree::explanation`] takes.
pub(super) fn triple_json(t: &[oxrdf::Term; 3]) -> J {
    serde_json::json!({"s": term_json(&t[0]), "p": term_json(&t[1]), "o": term_json(&t[2])})
}

#[cfg(test)]
#[path = "proof_tree_tests.rs"]
mod tests;
