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
use anyhow::{Result, ensure};
use serde_json::Value as J;
use sparkles::reasoning::explain::term_json;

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
        '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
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

/// A child of a tree node: its line and what hangs below it.
enum Child<'a> {
    Fact(&'a J),
    Via(&'a J),
    Text(String),
}

pub(super) struct ProofTree {
    names: Diagnostic,
    repeated: bool,
    cut: bool,
    out: String,
}

impl ProofTree {
    pub fn new(prefixes: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            names: Diagnostic::new(prefixes),
            repeated: false,
            cut: false,
            out: String::new(),
        }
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

    /// The line of a node and whether its derivation hangs below it.
    fn node(&mut self, node: &J) -> (String, bool) {
        let fact = self.fact(node);
        match node["kind"].as_str() {
            Some("asserted") if node["missing"] == true => (format!("missing: {fact}"), false),
            Some("asserted") => {
                let graph = self.graph(&node["graph"]);
                (format!("asserted: {fact} {graph}"), false)
            }
            Some("axiom") => (format!("axiom: {fact} [{}]", Self::rule(node)), false),
            Some("ref") => {
                self.cut = true;
                (format!("{fact} …"), false)
            }
            Some("unexplained") => (
                format!("{fact} [not explained within the search budget]"),
                false,
            ),
            _ if node["shared"] == true => {
                self.repeated = true;
                (format!("{fact} (*)"), false)
            }
            _ => (fact, true),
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
            let (tee, bar) = if i == last {
                ("└─ ", "   ")
            } else {
                ("├─ ", "│  ")
            };
            let mut below = Vec::new();
            let line = match child {
                Child::Text(call) => format!("where {}", plain(&self.names.compact(&call))),
                Child::Via(node) => {
                    Self::children(node, &mut below);
                    format!("via {}", Self::rule(node))
                }
                Child::Fact(node) => {
                    let (line, derived) = self.node(node);
                    if derived {
                        below.push(Child::Via(node));
                    }
                    line
                }
            };
            self.out.push_str(&format!("{indent}{tee}{line}\n"));
            self.branch(&format!("{indent}{bar}"), below);
        }
    }

    /// One tree with its fact at the root.
    fn tree(&mut self, root: &J) {
        let (line, derived) = self.node(root);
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
            self.out.push_str(&format!(
                "{fact}\n└─ no derivation from facts you can read was found\n"
            ));
            return self.finish();
        }
        let trees = answer["trees"].as_array().map_or(&[][..], Vec::as_slice);
        let more = answer["more"] == true;
        for (i, tree) in trees.iter().enumerate() {
            if trees.len() > 1 {
                let gap = if i == 0 { "" } else { "\n" };
                self.out.push_str(&format!(
                    "{gap}derivation {} of {}{}\n",
                    i + 1,
                    trees.len(),
                    if more { "+" } else { "" }
                ));
            }
            self.tree(tree);
        }
        self.out.push('\n');
        if answer["partial"] == true {
            self.out.push_str(&format!(
                "note: the derivation is partial: {}\n",
                plain(answer["reason"].as_str().unwrap_or("a limit was reached"))
            ));
        } else if more {
            self.out
                .push_str("note: other rules also derive this fact; raise --max-trees for more\n");
        }
        if answer["stale"] == true {
            self.out.push_str(
                "note: the inferences are stale: this explains the closure as its run computed it\n",
            );
        }
        if let Some(commit) = answer["commit"].as_u64() {
            let depth = trees.iter().filter_map(|t| t["depth"].as_u64()).max();
            self.out.push_str(&format!(
                "depth {}, from commit {commit}\n",
                depth.unwrap_or(0)
            ));
        }
        self.finish()
    }

    fn why_not(&mut self, asked: &J, answer: &J) {
        let fact = self.triple(asked);
        if answer["entailed"] == true {
            self.out
                .push_str(&format!("{fact}\n└─ the triple is already entailed\n"));
            return;
        }
        self.out.push_str(&format!("{fact}\n└─ not entailed\n"));
        for rule in answer["rules"].as_array().into_iter().flatten() {
            for block in rule["blockedBy"].as_array().into_iter().flatten() {
                let call = self
                    .names
                    .compact(block["call"].as_str().unwrap_or_default());
                self.out.push_str(&format!(
                    "note: {} is blocked by {}\n",
                    plain(rule["name"].as_str().unwrap_or("a rule")),
                    plain(&call)
                ));
            }
        }
        let found = items(&answer["hypotheses"]);
        for (i, h) in found.iter().enumerate() {
            let missing = items(&h["missing"]);
            let n = missing.len();
            self.out.push_str(&format!(
                "\nhypothesis {} of {}: {n} missing fact{} would entail it\n",
                i + 1,
                found.len(),
                if n == 1 { "" } else { "s" }
            ));
            // the tree can be cut above these facts, so the list does not depend on it
            for t in missing {
                let fact = self.triple(t);
                self.out.push_str(&format!("+ {fact}\n"));
            }
            let holes: Vec<String> = items(&h["placeholders"])
                .iter()
                .filter_map(J::as_str)
                .map(|p| format!("_:{}", plain(p)))
                .collect();
            if !holes.is_empty() {
                self.out.push_str(&format!(
                    "note: {} stand{} for any resource that satisfies these facts\n",
                    holes.join(", "),
                    if holes.len() == 1 { "s" } else { "" }
                ));
            }
            self.out.push('\n');
            self.tree(&h["tree"]);
            match h["inconsistent"].as_bool() {
                Some(true) => self
                    .out
                    .push_str("note: adding these facts introduces a new inconsistency\n"),
                Some(false) => {}
                None => self
                    .out
                    .push_str("note: the consistency check is incomplete\n"),
            }
        }
        self.out.push('\n');
        if found.is_empty() {
            self.out
                .push_str("no verified hypotheses within the limits\n");
        }
        if answer["complete"] == false {
            self.out
                .push_str("note: the search is incomplete; other hypotheses may exist\n");
        }
    }

    /// The minimal asserted supports of diagnostics findings, from the report's JSON.
    pub fn justifications(mut self, report: &J) -> String {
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

    fn finish(mut self) -> String {
        if self.repeated {
            self.out
                .push_str("(*) the proof of this fact is shown above\n");
        }
        if self.cut {
            self.out
                .push_str("…   the proof goes deeper; raise --max-depth to see it\n");
        }
        for ns in self.names.generated() {
            self.out.push_str(&format!("prefix {}\n", plain(&ns)));
        }
        self.out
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
mod tests {
    use super::*;
    use oxrdf::{Literal, NamedNode, Term};
    use serde_json::json;
    use sparkles::explain::{Derivation, DerivationKind, RelationAtom, RuleRef, finish};
    use sparkles::reasoning::explain::derivation_json;

    const SUB: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";

    fn iri(s: &str) -> Term {
        let full = if s.contains(':') {
            s.to_owned()
        } else {
            format!("http://ex.org/{s}")
        };
        NamedNode::new_unchecked(full).into()
    }
    fn fact(s: &str, p: &str, o: &str) -> [Term; 3] {
        [iri(s), iri(p), iri(o)]
    }
    fn leaf(s: &str, p: &str, o: &str) -> Derivation {
        Derivation::asserted(fact(s, p, o), Some("default".into()))
    }
    fn rule(name: &str, profile: &str) -> RuleRef {
        RuleRef {
            name: name.into(),
            profile: profile.into(),
            owl2rl: None,
        }
    }
    fn sco(s: &str, from: &str, to: &str, premise: Derivation) -> Derivation {
        Derivation::derived(
            fact(s, RDF_TYPE, to),
            rule("cax-sco", "owl-rl"),
            vec![leaf(from, SUB, to), premise],
        )
    }
    fn render(mut trees: Vec<Derivation>, max_depth: u32, extra: J) -> String {
        finish(&mut trees, max_depth);
        let mut answer = json!({"mode":"why","entailed":true,"commit":4,"more":false,
            "trees": trees.iter().map(derivation_json).collect::<Vec<_>>()});
        for (k, v) in extra.as_object().into_iter().flatten() {
            answer[k] = v.clone();
        }
        let asked = triple_json(&trees[0].triple);
        ProofTree::new([("ex".into(), "http://ex.org/".into())]).explanation(&asked, &answer)
    }

    #[test]
    fn a_chain_nests_each_rule_under_its_fact() {
        let cat = sco("tom", "Cat", "Mammal", leaf("tom", RDF_TYPE, "Cat"));
        let tree = sco("tom", "Mammal", "Animal", cat);
        assert_eq!(
            render(vec![tree], 32, json!({})),
            "\
ex:tom a ex:Animal
└─ via cax-sco (subclass membership) [owl-rl]
   ├─ asserted: ex:Mammal rdfs:subClassOf ex:Animal [graph: default]
   └─ ex:tom a ex:Mammal
      └─ via cax-sco (subclass membership) [owl-rl]
         ├─ asserted: ex:Cat rdfs:subClassOf ex:Mammal [graph: default]
         └─ asserted: ex:tom a ex:Cat [graph: default]

depth 2, from commit 4
"
        );
    }

    #[test]
    fn a_shared_premise_is_proved_once() {
        let base = || sco("tom", "Cat", "Pet", leaf("tom", RDF_TYPE, "Cat"));
        let tree = Derivation::derived(
            fact("tom", RDF_TYPE, "Friend"),
            rule("mine", "custom"),
            vec![
                sco("tom", "Pet", "Tame", base()),
                sco("tom", "Pet", "Loved", base()),
            ],
        );
        let text = render(vec![tree], 32, json!({}));
        assert_eq!(
            text,
            "\
ex:tom a ex:Friend
└─ via mine [custom]
   ├─ ex:tom a ex:Tame
   │  └─ via cax-sco (subclass membership) [owl-rl]
   │     ├─ asserted: ex:Pet rdfs:subClassOf ex:Tame [graph: default]
   │     └─ ex:tom a ex:Pet
   │        └─ via cax-sco (subclass membership) [owl-rl]
   │           ├─ asserted: ex:Cat rdfs:subClassOf ex:Pet [graph: default]
   │           └─ asserted: ex:tom a ex:Cat [graph: default]
   └─ ex:tom a ex:Loved
      └─ via cax-sco (subclass membership) [owl-rl]
         ├─ asserted: ex:Pet rdfs:subClassOf ex:Loved [graph: default]
         └─ ex:tom a ex:Pet (*)

depth 3, from commit 4
(*) the proof of this fact is shown above
"
        );
    }

    #[test]
    fn the_depth_limit_marks_the_cut() {
        let mut tree = leaf("tom", RDF_TYPE, "C0");
        for i in 0..5 {
            tree = sco("tom", &format!("C{i}"), &format!("C{}", i + 1), tree);
        }
        let text = render(vec![tree], 1, json!({}));
        assert!(text.contains("   └─ ex:tom a ex:C4 …\n"), "{text}");
        assert!(text.contains("raise --max-depth"), "{text}");
        assert!(!text.contains("ex:C3"), "{text}");
    }

    #[test]
    fn asserted_axiomatic_and_empty_answers() {
        assert_eq!(
            render(vec![leaf("tom", "knows", "ann")], 32, json!({})),
            "asserted: ex:tom ex:knows ex:ann [graph: default]\n\ndepth 0, from commit 4\n"
        );
        let mut named = leaf("tom", "knows", "ann");
        named.graph = Some("http://ex.org/g".into());
        assert!(render(vec![named], 32, json!({})).contains("[graph: ex:g]"));
        let axiom = Derivation::derived(fact("p", "q", "r"), rule("rdfs8", "rdfs"), vec![]);
        assert!(
            render(vec![axiom], 32, json!({})).starts_with("axiom: ex:p ex:q ex:r [rdfs8 [rdfs]]")
        );
        let asked = triple_json(&fact("tom", RDF_TYPE, "Plant"));
        let none = ProofTree::new([("ex".into(), "http://ex.org/".into())])
            .explanation(&asked, &json!({"mode":"why","commit":4,"entailed":false}));
        assert_eq!(
            none,
            "ex:tom a ex:Plant\n└─ no derivation from facts you can read was found\n"
        );
    }

    #[test]
    fn an_answer_that_is_no_explanation_is_refused() {
        let tree = derivation_json(&sco("tom", "Cat", "Pet", leaf("tom", RDF_TYPE, "Cat")));
        let t = triple_json(&fact("tom", RDF_TYPE, "Cat"));
        let hypothesis = json!({"missing":[t],"placeholders":[],"tree":tree});
        for (mode, answer) in [
            ("why", json!({"mode":"why","entailed":true,"trees":[tree]})),
            ("why", json!({"mode":"why","entailed":false})),
            ("whyNot", json!({"mode":"whyNot","entailed":true})),
            (
                "whyNot",
                json!({"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[]}),
            ),
            (
                "whyNot",
                json!({"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[hypothesis]}),
            ),
        ] {
            check_answer(mode, &answer).unwrap_or_else(|e| panic!("{answer}: {e}"));
        }
        let mut deep = tree.clone();
        deep["premises"][1]["triple"]["o"] = json!({"value":"x"});
        for (mode, answer) in [
            ("why", J::Null),
            ("why", json!({})),
            ("why", json!([])),
            ("why", json!({"status":"ok"})),
            ("why", json!({"mode":"why"})),
            ("why", json!({"mode":"whyNot","entailed":false})),
            ("why", json!({"mode":"why","entailed":true})),
            ("why", json!({"mode":"why","entailed":true,"trees":[]})),
            ("why", json!({"mode":"why","entailed":true,"trees":[{}]})),
            ("why", json!({"mode":"why","entailed":true,"trees":[deep]})),
            ("whyNot", json!({"mode":"whyNot","entailed":false})),
            (
                "whyNot",
                json!({"mode":"whyNot","entailed":false,"complete":true,
                    "hypotheses":[{"missing":[{}],"tree":tree}]}),
            ),
        ] {
            assert!(check_answer(mode, &answer).is_err(), "{answer}");
        }
    }

    #[test]
    fn a_nested_field_that_is_no_list_is_refused() {
        let mut tree = derivation_json(&sco(
            "tom",
            "Cat",
            "Pet",
            sco("tom", "Kitten", "Cat", leaf("tom", RDF_TYPE, "Kitten")),
        ));
        tree["builtins"] = json!([{"call":"notEqual(1, 2)","holds":true}]);
        tree["premises"][0]["relation"] = json!({"name":"near","args":[term_json(&iri("a"))]});
        let missing = triple_json(&fact("tom", RDF_TYPE, "Kitten"));
        let why = json!({"mode":"why","entailed":true,"trees":[tree]});
        let why_not = json!({"mode":"whyNot","entailed":false,"complete":true,
            "rules":[{"name":"r","blockedBy":[{"call":"notEqual(1, 1)"}]}],
            "hypotheses":[{"missing":[missing],"placeholders":["y1"],"tree":tree}]});
        for (mode, answer, paths) in [
            (
                "why",
                &why,
                &[
                    "/trees",
                    "/trees/0/premises",
                    "/trees/0/premises/1/premises",
                    "/trees/0/premises/0/relation",
                    "/trees/0/premises/0/relation/args",
                    "/trees/0/builtins",
                    "/trees/0/builtins/0",
                ][..],
            ),
            (
                "whyNot",
                &why_not,
                &[
                    "/rules",
                    "/rules/0/blockedBy",
                    "/rules/0/blockedBy/0",
                    "/hypotheses",
                    "/hypotheses/0/missing",
                    "/hypotheses/0/placeholders",
                    "/hypotheses/0/placeholders/0",
                    "/hypotheses/0/tree/premises",
                    "/hypotheses/0/tree/premises/1/premises",
                ][..],
            ),
        ] {
            check_answer(mode, answer).unwrap_or_else(|e| panic!("{answer}: {e}"));
            for path in paths {
                for bad in [json!(false), json!(3), json!({}), J::Null] {
                    let mut broken = answer.clone();
                    *broken.pointer_mut(path).unwrap() = bad.clone();
                    assert!(check_answer(mode, &broken).is_err(), "{path} = {bad}");
                }
            }
            for path in paths.iter().filter(|p| !p.ends_with("/placeholders/0")) {
                let mut broken = answer.clone();
                *broken.pointer_mut(path).unwrap() = json!("invalid");
                assert!(check_answer(mode, &broken).is_err(), "{path}");
            }
        }
        // an answer that needs none of its lists still has to hold valid entries
        for (mode, answer) in [
            ("why", json!({"mode":"why","entailed":false,"trees":"none"})),
            (
                "whyNot",
                json!({"mode":"whyNot","entailed":true,"hypotheses":false}),
            ),
            (
                "whyNot",
                json!({"mode":"whyNot","entailed":true,"hypotheses":[{"missing":false}]}),
            ),
            (
                "whyNot",
                json!({"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[],"rules":[null]}),
            ),
            (
                "whyNot",
                json!({"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[],"rules":["r"]}),
            ),
            (
                "whyNot",
                json!({"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[],"rules":[false]}),
            ),
        ] {
            assert!(check_answer(mode, &answer).is_err(), "{answer}");
        }
    }

    #[test]
    fn unicode_and_unsafe_names_stay_readable() {
        let tree = Derivation::derived(
            [
                iri("Zürich"),
                iri("http://other.test/v/größe"),
                Literal::new_simple_literal("a \"q\"\n\u{1b}[2J\u{202e}é").into(),
            ],
            rule("r", "custom"),
            vec![
                leaf("urn:x", "a/b", "日本"),
                Derivation::asserted(
                    [
                        iri("x"),
                        iri("n"),
                        Literal::new_typed_literal(
                            "007",
                            NamedNode::new_unchecked(format!("{XSD}integer")),
                        )
                        .into(),
                    ],
                    None,
                ),
                leaf("http://ex.org/", "p", "o"),
            ],
        );
        assert_eq!(
            render(vec![tree], 32, json!({})),
            "\
ex:Zürich ns1:größe \"a \\\"q\\\"\\n\\u001B[2J\\u202Eé\"
└─ via r [custom]
   ├─ asserted: <urn:x> ns2:b ex:日本 [graph: default]
   ├─ asserted: ex:x ex:n 007 [RDFS-on-read schema]
   └─ asserted: <http://ex.org/> ex:p ex:o [graph: default]

depth 1, from commit 4
prefix ns1: <http://other.test/v/>
prefix ns2: <http://ex.org/a/>
"
        );
    }

    #[test]
    fn builtins_relations_partial_and_stale_answers() {
        let mut part = Derivation::derived(
            fact("reach", "reach", "reach"),
            rule("reach", "custom"),
            vec![],
        );
        part.kind = DerivationKind::Unexplained;
        part.relation = Some(RelationAtom {
            name: "reach".into(),
            args: vec![iri("a"), iri("b")],
        });
        let mut tree = Derivation::derived(fact("a", "p", "b"), rule("r", "custom"), vec![part]);
        tree.builtins = vec!["notEqual(<http://ex.org/a>, <http://ex.org/b>)".into()];
        let text = render(
            vec![tree],
            32,
            json!({"partial":true,"reason":"timeout","stale":true}),
        );
        assert!(
            text.contains("├─ where notEqual(ex:a, ex:b)\n   └─ reach(ex:a, ex:b) [not explained"),
            "{text}"
        );
        assert!(
            text.contains("the derivation is partial: timeout"),
            "{text}"
        );
        assert!(text.contains("the inferences are stale"), "{text}");
    }

    #[test]
    fn several_derivations_are_numbered() {
        let one = || sco("tom", "Cat", "Animal", leaf("tom", RDF_TYPE, "Cat"));
        let text = render(vec![one(), one()], 32, json!({"more":true}));
        assert!(text.starts_with("derivation 1 of 2+\nex:tom"), "{text}");
        assert!(text.contains("\n\nderivation 2 of 2+\nex:tom"), "{text}");
        assert!(text.contains("raise --max-trees"), "{text}");
    }

    #[test]
    fn why_not_marks_the_missing_facts() {
        let mut gap = leaf("tom", RDF_TYPE, "Cat");
        gap.missing = true;
        let missing = triple_json(&gap.triple);
        let tree = derivation_json(&sco("tom", "Cat", "Pet", gap));
        let asked = triple_json(&fact("tom", RDF_TYPE, "Pet"));
        let names = [("ex".to_owned(), "http://ex.org/".to_owned())];
        let text = ProofTree::new(names).explanation(
            &asked,
            &json!({"mode":"whyNot","entailed":false,"complete":false,"rules":[],
                "hypotheses":[{"missing":[missing],"placeholders":[],"tree":tree,"inconsistent":false}]}),
        );
        assert!(text.starts_with("ex:tom a ex:Pet\n└─ not entailed\n\nhypothesis 1 of 1: 1 missing fact would entail it\n+ ex:tom a ex:Cat\n\nex:tom a ex:Pet\n"), "{text}");
        assert!(text.contains("└─ missing: ex:tom a ex:Cat\n"), "{text}");
        assert!(!text.contains("any resource"), "{text}");
        assert!(text.contains("the search is incomplete"), "{text}");
    }

    #[test]
    fn why_not_lists_missing_facts_that_the_tree_does_not_reach() {
        let hole = || Term::from(oxrdf::BlankNode::new_unchecked("y1"));
        let owns = [iri("tom"), iri("owns"), hole()];
        let toy = [hole(), iri(RDF_TYPE), iri("Toy")];
        let missing = [triple_json(&owns), triple_json(&toy)];
        let gap = |t: &[Term; 3]| {
            let mut d = Derivation::asserted(t.clone(), None);
            d.missing = true;
            d
        };
        let mid = Derivation::derived(
            fact("tom", RDF_TYPE, "Owner"),
            rule("r", "custom"),
            vec![gap(&owns), gap(&toy)],
        );
        // one tree is cut by the depth limit and the other by the search budget
        let mut cut = vec![sco("tom", "Owner", "Pet", mid.clone())];
        finish(&mut cut, 1);
        let mut partial = sco("tom", "Owner", "Pet", mid);
        partial.premises[1].kind = DerivationKind::Unexplained;
        partial.premises[1].premises.clear();
        for tree in [&cut[0], &partial] {
            let text = ProofTree::new([("ex".into(), "http://ex.org/".into())]).explanation(
                &triple_json(&fact("tom", RDF_TYPE, "Pet")),
                &json!({"mode":"whyNot","entailed":false,"complete":true,"rules":[],
                    "hypotheses":[{"missing":missing,"placeholders":["y1"],
                        "tree":derivation_json(tree),"inconsistent":false}]}),
            );
            assert!(!text.contains("missing: "), "{text}");
            assert!(
                text.contains(
                    "2 missing facts would entail it\n+ ex:tom ex:owns _:y1\n+ _:y1 a ex:Toy\n\
                     note: _:y1 stands for any resource that satisfies these facts\n"
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn supports_list_schema_and_assertions() {
        let t = |s: &str, p: &str, o: &str| {
            json!([term_json(&iri(s)), term_json(&iri(p)), term_json(&iri(o))])
        };
        let report = json!({"results":[{"finding":{"check":"cax-dw","focus":term_json(&iri("x"))},
            "complete":false,"justifications":[{"facts":[
                {"triple":t("A", SUB, "B"),"graph":"default","role":"schema"},
                {"triple":t("x", RDF_TYPE, "A"),"graph":term_json(&iri("g")),"role":"assertion"}]}]}]});
        assert_eq!(
            ProofTree::new([("ex".into(), "http://ex.org/".into())]).justifications(&report),
            "\
justification for cax-dw at ex:x
├─ schema: ex:A rdfs:subClassOf ex:B [graph: default]
└─ asserted: ex:x a ex:A [graph: ex:g]
note: support search incomplete
"
        );
    }
}
