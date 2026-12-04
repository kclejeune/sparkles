use super::*;
use crate::lex::{LexMode, lex};
use crate::sparql::Unit;

fn tree(src: &str) -> Tree<'_> {
    crate::sparql::parse::parse(src, lex(src, LexMode::Sparql), Unit::Query).unwrap()
}

/// The id of the first token whose text is `text`.
fn tok(t: &Tree<'_>, text: &str) -> TokenId {
    (0..t.tokens.len() as u32)
        .map(TokenId)
        .find(|&i| t.token_text(i) == text)
        .unwrap_or_else(|| panic!("no token {text}"))
}

/// The id of the last token whose text is `text`.
fn last_tok(t: &Tree<'_>, text: &str) -> TokenId {
    (0..t.tokens.len() as u32)
        .rev()
        .map(TokenId)
        .find(|&i| t.token_text(i) == text)
        .unwrap_or_else(|| panic!("no token {text}"))
}

#[test]
fn scope_follows_the_declarations() {
    let src = "PREFIX ex: <http://e/1/>\nprefix : <http://e/>\nSELECT * { ?s ex:p <http://e/1/a> }";
    let t = tree(src);
    let scope = PrefixScope::from_tree(&t);
    let labels = |at| -> Vec<String> { scope.at(at).iter().map(|d| d.label.clone()).collect() };
    assert_eq!(labels(tok(&t, "ex:")), Vec::<String>::new());
    assert_eq!(labels(tok(&t, ":")), ["ex"]);
    assert_eq!(labels(tok(&t, "?s")), ["ex", ""]);
    assert_eq!(scope.resolve("ex", tok(&t, "?s")), Some("http://e/1/"));
    assert_eq!(scope.resolve("ex", tok(&t, "ex:")), None);
}

#[test]
fn a_later_declaration_shadows() {
    let src = "PREFIX ex: <http://e/1/> PREFIX ex: <http://e/2/> PREFIX ex2: <http://e/2/> SELECT * { ?s ?p <http://e/2/a> }";
    let t = tree(src);
    let scope = PrefixScope::from_tree(&t);
    let at = tok(&t, "<http://e/2/a>");
    assert_eq!(scope.resolve("ex", at), Some("http://e/2/"));
    assert_eq!(scope.at(at).len(), 2);
    // a tie goes to the earliest declaration in scope
    assert_eq!(
        compact_iri("<http://e/2/a>", &scope, at).as_deref(),
        Some("ex:a")
    );
    assert_eq!(compact_iri("<http://e/1/a>", &scope, at), None);
}

fn compact(src: &str, iri: &str) -> Option<String> {
    let t = tree(src);
    let scope = PrefixScope::from_tree(&t);
    compact_iri(iri, &scope, last_tok(&t, iri))
}

#[test]
fn compacts_iris_under_the_conditions() {
    let p = "PREFIX ex: <http://e/> PREFIX exa: <http://e/a/> PREFIX : <http://f/> SELECT * { ";
    let q = |iri: &str| compact(&format!("{p}?s ?p {iri} }}"), iri);
    assert_eq!(q("<http://e/x>").as_deref(), Some("ex:x"));
    // the longest namespace
    assert_eq!(q("<http://e/a/x>").as_deref(), Some("exa:x"));
    assert_eq!(q("<http://f/x>").as_deref(), Some(":x"));
    // an empty local name
    assert_eq!(q("<http://e/>").as_deref(), Some("ex:"));
    assert_eq!(q("<http://e/a/>").as_deref(), Some("exa:"));
    // allowed local names: digits first, inner dots, colons, %HH, non-ASCII
    assert_eq!(q("<http://e/1a>").as_deref(), Some("ex:1a"));
    assert_eq!(q("<http://e/a.b>").as_deref(), Some("ex:a.b"));
    assert_eq!(q("<http://e/a:b>").as_deref(), Some("ex:a:b"));
    assert_eq!(q("<http://e/a%20b>").as_deref(), Some("ex:a%20b"));
    assert_eq!(q("<http://e/café>").as_deref(), Some("ex:café"));
    assert_eq!(q("<http://e/_x-y>").as_deref(), Some("ex:_x-y"));
    // local names that would need a `\` escape, or end in `.`
    for iri in [
        "<http://e/a.>",
        "<http://e/a/b/c>",
        "<http://e/-a>",
        "<http://e/.a>",
        "<http://e/a~b>",
        "<http://e/a?b>",
        "<http://e/a#b>",
        "<http://e/a&b>",
        "<http://e/a%2>",
        "<http://e/a%zz>",
    ] {
        assert_eq!(q(iri), None, "{iri}");
    }
    // no namespace covers it
    assert_eq!(q("<http://g/x>"), None);
    // UCHAR escapes, relative IRIs, dot segments
    assert_eq!(q("<http://e/\\u0061>"), None);
    assert_eq!(q("<x>"), None);
    assert_eq!(q("<http://e/../e/x>"), None);
}

#[test]
fn only_declared_prefixes_in_scope_compact() {
    // declared after the use (in a later update operation) or never: no
    let t = tree("SELECT * { ?s ?p <http://e/x> }");
    let scope = PrefixScope::from_tree(&t);
    assert_eq!(
        compact_iri("<http://e/x>", &scope, tok(&t, "<http://e/x>")),
        None
    );
    let src = "INSERT DATA { <http://e/x> <http://e/p> 1 } ; PREFIX ex: <http://e/> INSERT DATA { <http://e/x> <http://e/p> 2 }";
    let t = crate::sparql::parse::parse(src, lex(src, LexMode::Sparql), Unit::Update).unwrap();
    let scope = PrefixScope::from_tree(&t);
    assert_eq!(
        compact_iri("<http://e/x>", &scope, tok(&t, "<http://e/x>")),
        None
    );
    assert_eq!(
        compact_iri("<http://e/x>", &scope, last_tok(&t, "<http://e/x>")).as_deref(),
        Some("ex:x")
    );
    // relative and escaped namespaces are never used
    let src = "PREFIX r: <e/> PREFIX u: <http://\\u0065/> SELECT * { ?s ?p <http://e/x>, <e/x> }";
    assert_eq!(compact(src, "<http://e/x>"), None);
    assert_eq!(compact(src, "<e/x>"), None);
}

#[test]
fn rdf_type_spellings() {
    let src = "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> PREFIX r: <http://www.w3.org/1999/02/22-rdf-syntax-ns#ty> PREFIX x: <http://e/> SELECT * { ?a rdf:type ?b . ?a r:pe ?b . ?a <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> ?b . ?a x:type ?b . ?a rdf:types ?b . ?a rdf:Type ?b . ?a undeclared:type ?b }";
    let t = tree(src);
    let scope = PrefixScope::from_tree(&t);
    let is = |text: &str| is_rdf_type(&t, tok(&t, text), &scope);
    assert!(is("rdf:type"));
    assert!(is("r:pe"));
    assert!(is("<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>"));
    assert!(!is("x:type"));
    assert!(!is("rdf:types"));
    assert!(!is("rdf:Type"));
    assert!(!is("undeclared:type"));
    assert!(!is("?a"));
    // before its declaration
    let t = tree("SELECT * { ?a rdf:type ?b }");
    assert!(!is_rdf_type(
        &t,
        tok(&t, "rdf:type"),
        &PrefixScope::from_tree(&t)
    ));
}

#[test]
fn literal_shorthand_table() {
    let xsd = |t: &str| format!("{XSD}{t}");
    let cases: &[(&str, &str, Option<&str>)] = &[
        ("\"1\"", "integer", Some("1")),
        ("\"01\"", "integer", Some("01")),
        ("\"+1\"", "integer", Some("+1")),
        ("\"-0\"", "integer", Some("-0")),
        ("'7'", "integer", Some("7")),
        ("\"\"\"7\"\"\"", "integer", Some("7")),
        ("'''7'''", "integer", Some("7")),
        ("\"1.5\"", "decimal", Some("1.5")),
        ("\".5\"", "decimal", Some(".5")),
        ("\"-.5\"", "decimal", Some("-.5")),
        ("\"1e3\"", "double", Some("1e3")),
        ("\"1.E-3\"", "double", Some("1.E-3")),
        ("\".5e+1\"", "double", Some(".5e+1")),
        ("\"-1.5e3\"", "double", Some("-1.5e3")),
        ("\"true\"", "boolean", Some("true")),
        ("\"false\"", "boolean", Some("false")),
        // the lexical form is not the token
        ("\"1\"", "decimal", None),
        ("\"1.\"", "decimal", None),
        ("\"1.0\"", "integer", None),
        ("\"1\"", "double", None),
        ("\"1.5\"", "double", None),
        ("\"e3\"", "double", None),
        ("\"1e\"", "double", None),
        ("\"INF\"", "double", None),
        ("\"NaN\"", "double", None),
        ("\"TRUE\"", "boolean", None),
        ("\"1\"", "boolean", None),
        ("\" 1\"", "integer", None),
        ("\"1 \"", "integer", None),
        ("\"\"", "integer", None),
        ("\"+\"", "integer", None),
        ("\"\\u0031\"", "integer", None),
        ("\"١\"", "integer", None),
        // other datatypes
        ("\"1\"", "int", None),
        ("\"1\"", "string", None),
    ];
    for &(lexical, dt, want) in cases {
        assert_eq!(
            literal_shorthand(lexical, &xsd(dt)),
            want,
            "{lexical}^^xsd:{dt}"
        );
    }
    assert_eq!(
        literal_shorthand("\"1\"", &format!("<{XSD}integer>")),
        Some("1")
    );
    assert_eq!(literal_shorthand("\"1\"", "http://e/integer"), None);
}

#[test]
fn requote_rules() {
    use TokenKind::*;
    assert_eq!(requote("'a'", String1).as_deref(), Some("\"a\""));
    assert_eq!(requote("''", String1).as_deref(), Some("\"\""));
    assert_eq!(requote(r"'it\'s'", String1).as_deref(), Some("\"it's\""));
    // other escapes stay as written
    assert_eq!(
        requote(r"'a\nb\\'", String1).as_deref(),
        Some(r#""a\nb\\""#)
    );
    assert_eq!(requote(r"'a\\\'b'", String1).as_deref(), Some(r#""a\\'b""#));
    assert_eq!(
        requote(r"'\u0022'", String1).as_deref(),
        Some(r#""\u0022""#)
    );
    // a `"` in the content: unchanged
    assert_eq!(requote(r#"'say "hi"'"#, String1), None);
    assert_eq!(requote(r#"'say \"hi\"'"#, String1), None);
    // long strings stay long
    assert_eq!(
        requote("'''a\nb's'''", StringLong1).as_deref(),
        Some("\"\"\"a\nb's\"\"\"")
    );
    assert_eq!(requote(r#"'''a"b'''"#, StringLong1), None);
    // double quotes already
    assert_eq!(requote("\"a\"", String2), None);
    assert_eq!(requote("\"\"\"a\"\"\"", StringLong2), None);
}

fn decl(label: &str, iri: &str) -> PrefixDecl {
    PrefixDecl {
        node: NodeId(0),
        label: label.to_string(),
        iri: iri.to_string(),
        has_comments: false,
        barrier_before: false,
        blank_before: false,
    }
}

/// The labels of each run, in printing order, with `|` at group breaks.
fn printed(decls: &[PrefixDecl], groups: &[&[&str]]) -> Vec<String> {
    let groups: Vec<Vec<String>> = groups
        .iter()
        .map(|g| g.iter().map(|l| l.to_string()).collect())
        .collect();
    plan_runs(decls, &groups)
        .iter()
        .map(|r| {
            let mut s = Vec::new();
            for (k, &i) in r.order.iter().enumerate() {
                if r.group_breaks.contains(&k) {
                    s.push("|".to_string());
                }
                let l = &decls[i].label;
                s.push(if l.is_empty() {
                    "\"\"".to_string()
                } else {
                    l.clone()
                });
            }
            s.join(" ")
        })
        .collect()
}

#[test]
fn sorts_by_label_empty_first() {
    let d = [
        decl("foaf", "http://f/"),
        decl("ex", "http://e/"),
        decl("", "http://d/"),
        decl("Z", "http://z/"),
        decl("é", "http://x/"),
        decl("a", "http://a/"),
    ];
    // codepoint order: uppercase before lowercase, non-ASCII last
    assert_eq!(printed(&d, &[]), ["\"\" Z a ex foaf é"]);
    let runs = plan_runs(&d, &[]);
    assert!(runs[0].sorted && runs[0].drop.is_empty() && runs[0].group_breaks.is_empty());
}

#[test]
fn drops_identical_comment_free_duplicates() {
    // the S1 example: the second foaf is identical
    let d = [
        decl("foaf", "http://f/"),
        decl("ex", "http://e/"),
        decl("foaf", "http://f/"),
    ];
    let runs = plan_runs(&d, &[]);
    assert_eq!(runs[0].order, [1, 0]);
    assert_eq!(runs[0].drop, [2]);
    // a duplicate with comments is kept, and its plain twin goes instead
    let mut d2 = d.clone();
    d2[2].has_comments = true;
    let runs = plan_runs(&d2, &[]);
    assert_eq!(runs[0].order, [1, 2]);
    assert_eq!(runs[0].drop, [0]);
    // two with comments: both kept, in source order
    d2[0].has_comments = true;
    let runs = plan_runs(&d2, &[]);
    assert_eq!(runs[0].order, [1, 0, 2]);
    assert!(runs[0].drop.is_empty());
}

#[test]
fn a_label_bound_twice_leaves_the_run() {
    let d = [
        decl("z", "http://z/"),
        decl("ex", "http://e/1/"),
        decl("ex", "http://e/2/"),
        decl("z", "http://z/"),
    ];
    let runs = plan_runs(&d, &[vec!["z".to_string()]]);
    assert_eq!(
        runs,
        [Run {
            order: vec![0, 1, 2, 3],
            drop: vec![],
            group_breaks: vec![],
            sorted: false,
        }]
    );
}

#[test]
fn barriers_and_blank_lines_split_runs() {
    let mut d = vec![
        decl("c", "http://c/"),
        decl("b", "http://b/"),
        decl("a", "http://a/"),
        decl("z", "http://z/"),
        decl("y", "http://y/"),
    ];
    // a BASE between b and a
    d[2].barrier_before = true;
    assert_eq!(printed(&d, &[]), ["b c", "a y z"]);
    // a blank line between z and y: a barrier without groups
    d[4].blank_before = true;
    assert_eq!(printed(&d, &[]), ["b c", "a z", "y"]);
    // with groups the formatter owns blank lines, but BASE still ends a run
    assert_eq!(printed(&d, &[&["y", "c"]]), ["c | b", "y | a z"]);
    // the same label on both sides of a barrier is not a conflict
    let d = [
        decl("ex", "http://e/1/"),
        PrefixDecl {
            barrier_before: true,
            ..decl("ex", "http://e/2/")
        },
    ];
    assert!(plan_runs(&d, &[]).iter().all(|r| r.sorted));
}

#[test]
fn prefix_groups_goimports_style() {
    let d = [
        decl("foaf", "http://xmlns.com/foaf/0.1/"),
        decl("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
        decl("ex", "http://example.org/"),
        decl("xsd", "http://www.w3.org/2001/XMLSchema#"),
    ];
    // the T6 example: groups sorted inside, unlisted labels last, absent ones skipped
    assert_eq!(
        printed(&d, &[&["rdf", "rdfs", "xsd", "owl"]]),
        ["rdf xsd | ex foaf"]
    );
    // groups in configured order; labels sorted whatever the configured order
    assert_eq!(
        printed(&d, &[&["xsd", "foaf"], &["rdf"]]),
        ["foaf xsd | rdf | ex"]
    );
    // empty groups are skipped: no break for them
    assert_eq!(
        printed(&d, &[&["owl"], &["rdf", "xsd", "foaf", "ex"]]),
        ["ex foaf rdf xsd"]
    );
    // the empty label in a group
    let d = [
        decl("ex", "http://e/"),
        decl("", "http://d/"),
        decl("b", "http://b/"),
    ];
    assert_eq!(printed(&d, &[&["", "ex"]]), ["\"\" ex | b"]);
    assert_eq!(printed(&d, &[&["b"]]), ["b | \"\" ex"]);
    let runs = plan_runs(&d, &[vec!["b".to_string()]]);
    assert_eq!(runs[0].group_breaks, [1]);
}
