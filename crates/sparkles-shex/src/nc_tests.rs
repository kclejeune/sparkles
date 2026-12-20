use super::*;
use crate::ast::NumericLiteral as N;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};

const XSDNS: &str = "http://www.w3.org/2001/XMLSchema#";

/// A store whose base vocabulary holds the data below, and whose delta holds
/// `ex:sub/3`, `"delta"@en-GB` and `"01"^^xsd:integer` (added by a later write).
fn store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    let ttl = r#"
            @prefix ex: <http://ex.org/> .
            @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
            ex:a ex:p "ab", "abc", "abcd", "𝒳𝒴", "x"@en, "y"@en-US, "z"@fr, 1, 5, 150, 151,
                1.5e2, "NaN"^^xsd:double, "1.0"^^xsd:decimal, "5"^^xsd:byte, "128"^^xsd:byte,
                "abc"^^xsd:integer, 1.2345, 1.23456, "01.23450"^^xsd:decimal, 123450, 1234560,
                "1.2345"^^xsd:float, "12345"^^xsd:integer, _:b1, <<( ex:a ex:p ex:b )>> .
            ex:b ex:p <http://ex.org/sub/1>, <http://ex.org/sub/2>, <http://other.org/z> .
        "#;
    s.load(&[Source::from_bytes(
        ttl.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s.compact().unwrap();
    let mut txn = s.write();
    let p = txn.intern(&iri("http://ex.org/p")).unwrap();
    let b = txn.intern(&iri("http://ex.org/b")).unwrap();
    for t in [
        iri("http://ex.org/sub/3"),
        lang("delta", "en-GB"),
        typed("01", "integer"),
    ] {
        let o = txn.intern(&t).unwrap();
        txn.insert([b, p, o, Id::DEFAULT_GRAPH]).unwrap();
    }
    txn.commit().unwrap();
    s
}

fn iri(s: &str) -> Term {
    NamedNode::new_unchecked(s).into()
}

fn typed(lex: &str, dt: &str) -> Term {
    Literal::new_typed_literal(lex, NamedNode::new_unchecked(format!("{XSDNS}{dt}"))).into()
}

fn plain(s: &str) -> Term {
    Literal::new_simple_literal(s).into()
}

fn lang(s: &str, l: &str) -> Term {
    Literal::new_language_tagged_literal(s, l).unwrap().into()
}

fn plan(snap: &Arc<Snapshot>, nc: NodeConstraint) -> NcPlan {
    NcPlan::new(snap, &[NcIr { nc, regex: None }])
}

/// Check `term` (which the store must hold) against `nc`, twice (the second time
/// from the cache), and check that `explain` agrees.
fn holds(snap: &Arc<Snapshot>, nc: NodeConstraint, term: &Term) -> bool {
    let plan = plan(snap, nc);
    let id = snap
        .lookup_term(term)
        .unwrap_or_else(|| panic!("{term} is not in the store"));
    let a = plan.check(NcId(0), id).unwrap();
    assert_eq!(plan.check(NcId(0), id).unwrap(), a);
    assert_eq!(plan.explain(NcId(0), id).unwrap().is_none(), a, "{term}");
    a
}

fn values(vs: Vec<ValueSetValue>) -> NodeConstraint {
    NodeConstraint {
        values: Some(vs),
        ..Default::default()
    }
}

fn objects(snap: &Snapshot, s: &str) -> Vec<Id> {
    let s = snap.lookup_iri(s).unwrap();
    let p = snap.lookup_iri("http://ex.org/p").unwrap();
    let mut found = Vec::new();
    snap.scan(sparkles_core::index::Perm::Spo, &[s.0, p.0], |c| {
        match c {
            sparkles_core::store::Chunk::Row(k) => found.push(Id(k[2])),
            sparkles_core::store::Chunk::Block(b, s, e) => {
                found.extend((s..e).map(|i| Id(b.key(i)[2])))
            }
        }
        Ok(true)
    })
    .unwrap();
    found
}

#[test]
fn node_kinds() {
    let store = store();
    let snap = store.snapshot();
    let kind = |k| NcIr {
        nc: NodeConstraint {
            node_kind: Some(k),
            ..Default::default()
        },
        regex: None,
    };
    let objs = objects(&snap, "http://ex.org/a");
    let b = *objs.iter().find(|o| o.tag() == Tag::BNode).unwrap();
    let triple = *objs
        .iter()
        .find(|&&o| snap.term_kind(o) == TermKind::Triple)
        .unwrap();
    let plan = NcPlan::new(
        &snap,
        &[
            kind(NodeKind::Iri),
            kind(NodeKind::BNode),
            kind(NodeKind::NonLiteral),
            kind(NodeKind::Literal),
        ],
    );
    let row = |id: Id| {
        (0..4)
            .map(|i| plan.check(NcId(i), id).unwrap())
            .collect::<Vec<_>>()
    };
    let a = snap.lookup_iri("http://ex.org/a").unwrap();
    let sub3 = snap.lookup_iri("http://ex.org/sub/3").unwrap();
    assert_eq!(sub3.tag(), Tag::Delta);
    assert_eq!(row(a), [true, false, true, false]);
    assert_eq!(row(sub3), [true, false, true, false]);
    assert_eq!(row(b), [false, true, true, false]);
    assert_eq!(row(Id::from_i64(1).unwrap()), [false, false, false, true]);
    let ab = snap.lookup_term(&plain("ab")).unwrap();
    assert_eq!(row(ab), [false, false, false, true]);
    // a triple term is none of the kinds
    assert_eq!(row(triple), [false; 4]);
    match plan.explain(NcId(0), Id::from_i64(1).unwrap()).unwrap() {
        Some(ShexFailure::NodeKind { constraint, .. }) => assert_eq!(constraint, "IRI"),
        other => panic!("{other:?}"),
    }
    // terms that are not in the store
    let lit = plain("not stored");
    assert!(plan.check_term(NcId(3), &lit).unwrap());
    assert!(!plan.check_term(NcId(0), &lit).unwrap());
    assert!(plan.check_term(NcId(0), &iri("http://ex.org/new")).unwrap());
}

#[test]
fn datatypes_need_valid_lexical_forms() {
    let store = store();
    let snap = store.snapshot();
    let dt = |d: &str| NodeConstraint {
        datatype: Some(d.to_string()),
        ..Default::default()
    };
    let int = || dt(&format!("{XSDNS}integer"));
    assert!(holds(&snap, int(), &typed("1", "integer")));
    assert!(holds(&snap, int(), &typed("01", "integer")));
    assert!(!holds(&snap, int(), &typed("abc", "integer")));
    assert!(!holds(&snap, int(), &typed("5", "byte")));
    assert!(!holds(&snap, int(), &typed("1.0", "decimal")));
    let byte = || dt(&format!("{XSDNS}byte"));
    assert!(holds(&snap, byte(), &typed("5", "byte")));
    assert!(!holds(&snap, byte(), &typed("128", "byte")));
    assert!(holds(
        &snap,
        dt(&format!("{XSDNS}double")),
        &typed("NaN", "double")
    ));
    assert!(holds(&snap, dt(&format!("{XSDNS}string")), &plain("ab")));
    assert!(!holds(
        &snap,
        dt(&format!("{XSDNS}string")),
        &lang("x", "en")
    ));
    let ls = || dt(rdf::LANG_STRING.as_str());
    assert!(holds(&snap, ls(), &lang("x", "en")));
    assert!(holds(&snap, ls(), &lang("delta", "en-GB")));
    assert!(!holds(&snap, ls(), &plain("ab")));
    assert!(!holds(&snap, int(), &iri("http://ex.org/a")));
    let p = plan(&snap, int());
    assert!(!p.check_term(NcId(0), &typed("12x", "integer")).unwrap());
    assert!(p.check_term(NcId(0), &typed("+0012", "integer")).unwrap());
}

#[test]
fn string_facets_count_code_points() {
    let store = store();
    let snap = store.snapshot();
    let len = |l: [Option<u64>; 3]| NodeConstraint {
        length: l[0],
        min_length: l[1],
        max_length: l[2],
        ..Default::default()
    };
    // the length is at least MINLENGTH and at most MAXLENGTH
    assert!(!holds(&snap, len([None, Some(3), None]), &plain("ab")));
    assert!(holds(&snap, len([None, Some(3), None]), &plain("abc")));
    assert!(holds(&snap, len([None, Some(3), None]), &plain("abcd")));
    assert!(holds(&snap, len([None, None, Some(3)]), &plain("ab")));
    assert!(holds(&snap, len([None, None, Some(3)]), &plain("abc")));
    assert!(!holds(&snap, len([None, None, Some(3)]), &plain("abcd")));
    assert!(holds(&snap, len([Some(3), None, None]), &plain("abc")));
    assert!(!holds(&snap, len([Some(3), None, None]), &plain("abcd")));
    // two characters outside the BMP: 2 code points (4 UTF-16 units, 8 bytes)
    assert!(holds(&snap, len([Some(2), None, None]), &plain("𝒳𝒴")));
    assert!(!holds(&snap, len([None, Some(3), None]), &plain("𝒳𝒴")));
    // IRIs by their string, literals of any datatype by their lexical form
    assert!(holds(
        &snap,
        len([Some(15), None, None]),
        &iri("http://ex.org/a")
    ));
    assert!(holds(
        &snap,
        len([Some(19), None, None]),
        &iri("http://ex.org/sub/3")
    ));
    assert!(holds(
        &snap,
        len([Some(3), None, None]),
        &typed("150", "integer")
    ));
    match plan(&snap, len([None, Some(3), None]))
        .explain_term(NcId(0), &plain("ab"))
        .unwrap()
    {
        Some(ShexFailure::Facet { constraint, value }) => {
            assert_eq!(
                (constraint.as_str(), value.as_term()),
                ("MINLENGTH 3", &plain("ab"))
            )
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn patterns() {
    let store = store();
    let snap = store.snapshot();
    let pat = |p: &str, f: Option<&str>| NodeConstraint {
        pattern: Some(p.to_string()),
        flags: f.map(str::to_string),
        ..Default::default()
    };
    assert!(holds(&snap, pat("^ab", None), &plain("abcd")));
    assert!(!holds(&snap, pat("^AB", None), &plain("abcd")));
    assert!(holds(&snap, pat("^AB", Some("i")), &plain("abcd")));
    assert!(holds(&snap, pat("^𝒳.$", None), &plain("𝒳𝒴")));
    assert!(holds(
        &snap,
        pat("/sub/", None),
        &iri("http://ex.org/sub/3")
    ));
    assert!(!holds(&snap, pat("a.c", Some("q")), &plain("abc")));
    // an invalid pattern matches nothing
    assert!(!holds(&snap, pat("(", None), &plain("ab")));
    // the compiled pattern of the IR is used when there is one
    let ir = NcIr {
        nc: pat("never used", None),
        regex: Some(compile_pattern("^a", None).unwrap()),
    };
    let p = NcPlan::new(&snap, &[ir]);
    assert!(p.check_term(NcId(0), &plain("ab")).unwrap());
    assert!(compile_pattern("(", None).is_err());
    assert_eq!(
        unescape_shexc_pattern(r"a\/bA\.\\/").as_deref(),
        Some(r"a/bA\.\\/")
    );
    assert_eq!(unescape_shexc_pattern(r"\u00"), None);
}

#[test]
fn numeric_facets() {
    let store = store();
    let snap = store.snapshot();
    let max_incl = |n: N| NodeConstraint {
        max_inclusive: Some(n),
        ..Default::default()
    };
    let i = |s: &str| N::Integer(s.to_string());
    assert!(holds(&snap, max_incl(i("150")), &typed("150", "integer")));
    assert!(!holds(&snap, max_incl(i("150")), &typed("151", "integer")));
    assert!(holds(&snap, max_incl(i("150")), &typed("1.5e2", "double")));
    let dec150 = || max_incl(N::Decimal("150.0".into()));
    assert!(holds(&snap, dec150(), &typed("150", "integer")));
    let dbl150 = || max_incl(N::Double("1.5e2".into()));
    assert!(!holds(&snap, dbl150(), &typed("151", "integer")));
    // NaN compares with nothing
    assert!(!holds(&snap, max_incl(i("150")), &typed("NaN", "double")));
    // derived integer types are numeric; non-numeric values and invalid ones fail
    assert!(holds(&snap, max_incl(i("5")), &typed("5", "byte")));
    assert!(!holds(&snap, max_incl(i("500")), &typed("128", "byte")));
    assert!(!holds(&snap, max_incl(i("150")), &plain("ab")));
    assert!(!holds(&snap, max_incl(i("150")), &typed("abc", "integer")));
    assert!(!holds(&snap, max_incl(i("150")), &iri("http://ex.org/a")));
    let excl = |min: &str, max: &str| NodeConstraint {
        min_exclusive: Some(i(min)),
        max_exclusive: Some(i(max)),
        ..Default::default()
    };
    assert!(holds(&snap, excl("4", "6"), &typed("5", "integer")));
    assert!(!holds(&snap, excl("5", "6"), &typed("5", "integer")));
    assert!(!holds(&snap, excl("4", "5"), &typed("5", "integer")));
    let min_incl = || NodeConstraint {
        min_inclusive: Some(i("1")),
        ..Default::default()
    };
    assert!(holds(&snap, min_incl(), &typed("01", "integer")));
    assert!(holds(&snap, min_incl(), &typed("1.0", "decimal")));
    // the acceptance example: foaf:age 200 against xsd:integer MAXINCLUSIVE 150
    let p = plan(
        &snap,
        NodeConstraint {
            datatype: Some(format!("{XSDNS}integer")),
            max_inclusive: Some(i("150")),
            ..Default::default()
        },
    );
    let carol_age = typed("200", "integer");
    assert!(!p.check_term(NcId(0), &carol_age).unwrap());
    match p.explain_term(NcId(0), &carol_age).unwrap() {
        Some(ShexFailure::Facet { constraint, value }) => {
            assert_eq!(constraint, "MAXINCLUSIVE 150");
            assert_eq!(value.as_term(), &carol_age);
        }
        other => panic!("{other:?}"),
    }
    assert!(p.check_term(NcId(0), &typed("30", "integer")).unwrap());
    assert_eq!(
        p.explain_term(NcId(0), &typed("30", "integer")).unwrap(),
        None
    );
}

#[test]
fn digit_facets() {
    let store = store();
    let snap = store.snapshot();
    let td = |n| NodeConstraint {
        total_digits: Some(n),
        ..Default::default()
    };
    let fd = |n| NodeConstraint {
        fraction_digits: Some(n),
        ..Default::default()
    };
    let dec = |s: &str| typed(s, "decimal");
    // the number of digits is at most TOTALDIGITS
    assert!(holds(&snap, td(5), &dec("1.2345")));
    assert!(!holds(&snap, td(5), &dec("1.23456")));
    assert!(holds(&snap, td(6), &dec("1.23456")));
    // leading and trailing zeros do not count (the canonical form)
    assert!(holds(&snap, td(5), &dec("01.23450")));
    assert!(holds(&snap, td(6), &typed("123450", "integer")));
    assert!(!holds(&snap, td(6), &typed("1234560", "integer")));
    assert!(holds(&snap, td(5), &typed("12345", "integer")));
    assert!(holds(&snap, td(2), &typed("5", "byte")));
    assert!(!holds(&snap, td(2), &typed("128", "byte")));
    // float and double fail, as do non-numbers
    assert!(!holds(&snap, td(5), &typed("1.2345", "float")));
    assert!(!holds(&snap, td(5), &typed("1.5e2", "double")));
    assert!(!holds(&snap, td(5), &plain("ab")));
    // the number of fraction digits is at most FRACTIONDIGITS
    assert!(holds(&snap, fd(4), &dec("1.2345")));
    assert!(!holds(&snap, fd(4), &dec("1.23456")));
    assert!(holds(&snap, fd(4), &dec("01.23450")));
    assert!(holds(&snap, fd(0), &typed("12345", "integer")));
    assert!(!holds(&snap, fd(5), &typed("1.2345", "float")));
    let v = |lex: &str, dt: &str| Value::from_typed(lex, &format!("{XSDNS}{dt}"));
    assert_eq!(digits(&v("0.05", "decimal")), Some((2, 2)));
    assert_eq!(digits(&v("-100", "integer")), Some((3, 0)));
    assert_eq!(digits(&v("-0.0", "decimal")), Some((0, 0)));
}

#[test]
fn value_sets_are_term_equality() {
    let store = store();
    let snap = store.snapshot();
    let literal = |value: &str, language: Option<&str>, datatype: Option<&str>| {
        ValueSetValue::Object(ObjectValue::Literal(ObjectLiteral {
            value: value.into(),
            language: language.map(str::to_string),
            datatype: datatype.map(|d| format!("{XSDNS}{d}")),
        }))
    };
    let vs = || values(vec![literal("1", None, Some("integer"))]);
    assert!(holds(&snap, vs(), &typed("1", "integer")));
    // NumericEquivalence: "01"^^xsd:integer is not 1, nor is 1.0
    assert!(!holds(&snap, vs(), &typed("01", "integer")));
    assert!(!holds(&snap, vs(), &typed("1.0", "decimal")));
    assert!(!holds(&snap, vs(), &plain("ab")));
    let a = ValueSetValue::Object(ObjectValue::Iri("http://ex.org/a".into()));
    let absent = ValueSetValue::Object(ObjectValue::Iri("http://ex.org/absent".into()));
    let vs = || {
        values(vec![
            literal("abc", None, None),
            literal("x", Some("EN"), None),
            a.clone(),
            absent.clone(),
        ])
    };
    assert!(holds(&snap, vs(), &plain("abc")));
    assert!(holds(&snap, vs(), &lang("x", "en")));
    assert!(holds(&snap, vs(), &iri("http://ex.org/a")));
    assert!(!holds(&snap, vs(), &iri("http://ex.org/b")));
    assert!(!holds(&snap, vs(), &plain("ab")));
    // terms that are not in the store compare as terms
    let p = plan(&snap, vs());
    assert!(p.check_term(NcId(0), &iri("http://ex.org/absent")).unwrap());
    assert!(
        !p.check_term(NcId(0), &iri("http://ex.org/absent2"))
            .unwrap()
    );
    // the empty value set matches nothing
    assert!(!holds(&snap, values(vec![]), &iri("http://ex.org/a")));
    match plan(&snap, vs())
        .with_prefixes(&vec![("ex".into(), "http://ex.org/".into())])
        .explain_term(NcId(0), &plain("q"))
        .unwrap()
    {
        Some(ShexFailure::ValueSet { constraint, .. }) => {
            assert_eq!(constraint, r#"["abc" "x"@EN ex:a ex:absent]"#)
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn iri_stems_on_vocabulary_and_delta_ids() {
    let store = store();
    let snap = store.snapshot();
    let tag = |s: &str| snap.lookup_iri(s).unwrap().tag();
    assert_eq!(tag("http://ex.org/sub/1"), Tag::Vocab);
    assert_eq!(tag("http://ex.org/sub/3"), Tag::Delta);
    let stem = || values(vec![ValueSetValue::IriStem("http://ex.org/sub/".into())]);
    assert!(holds(&snap, stem(), &iri("http://ex.org/sub/1")));
    assert!(holds(&snap, stem(), &iri("http://ex.org/sub/2")));
    assert!(holds(&snap, stem(), &iri("http://ex.org/sub/3")));
    assert!(!holds(&snap, stem(), &iri("http://other.org/z")));
    assert!(!holds(&snap, stem(), &iri("http://ex.org/a")));
    let p = plan(&snap, stem());
    assert!(
        p.check_term(NcId(0), &iri("http://ex.org/sub/new"))
            .unwrap()
    );
    // a literal whose lexical form starts with the stem is not an IRI
    let ab = values(vec![ValueSetValue::IriStem("ab".into())]);
    assert!(!holds(&snap, ab, &plain("abc")));
    let range = |stem: Stem| {
        values(vec![ValueSetValue::IriStemRange {
            stem,
            exclusions: vec![
                Exclusion::Value("http://ex.org/sub/2".into()),
                Exclusion::Value("http://ex.org/sub/3".into()),
                Exclusion::Stem("http://ex.org/b".into()),
            ],
        }])
    };
    let ex = || range(Stem::Value("http://ex.org/".into()));
    assert!(holds(&snap, ex(), &iri("http://ex.org/sub/1")));
    assert!(!holds(&snap, ex(), &iri("http://ex.org/sub/2")));
    assert!(!holds(&snap, ex(), &iri("http://ex.org/sub/3")));
    assert!(!holds(&snap, ex(), &iri("http://ex.org/b")));
    assert!(holds(&snap, ex(), &iri("http://ex.org/a")));
    assert!(!holds(&snap, ex(), &iri("http://other.org/z")));
    // the wildcard: anything not excluded, literals included
    assert!(holds(
        &snap,
        range(Stem::Wildcard),
        &iri("http://other.org/z")
    ));
    assert!(holds(&snap, range(Stem::Wildcard), &plain("ab")));
    assert!(!holds(
        &snap,
        range(Stem::Wildcard),
        &iri("http://ex.org/sub/3")
    ));
    // a delta id against an exclusion stem
    let stem_excl = || {
        values(vec![ValueSetValue::IriStemRange {
            stem: Stem::Wildcard,
            exclusions: vec![Exclusion::Stem("http://ex.org/sub/".into())],
        }])
    };
    assert!(!holds(&snap, stem_excl(), &iri("http://ex.org/sub/3")));
    assert!(!holds(&snap, stem_excl(), &iri("http://ex.org/sub/1")));
    assert!(holds(&snap, stem_excl(), &iri("http://ex.org/a")));
}

#[test]
fn literal_and_language_stems() {
    let store = store();
    let snap = store.snapshot();
    let lit = || values(vec![ValueSetValue::LiteralStem("ab".into())]);
    assert!(holds(&snap, lit(), &plain("abcd")));
    assert!(holds(&snap, lit(), &plain("ab")));
    assert!(!holds(&snap, lit(), &lang("x", "en")));
    assert!(!holds(&snap, lit(), &iri("http://ex.org/a")));
    let lit_range = || {
        values(vec![ValueSetValue::LiteralStemRange {
            stem: Stem::Value("ab".into()),
            exclusions: vec![
                Exclusion::Value("abc".into()),
                Exclusion::Stem("abcd".into()),
            ],
        }])
    };
    assert!(holds(&snap, lit_range(), &plain("ab")));
    assert!(!holds(&snap, lit_range(), &plain("abc")));
    assert!(!holds(&snap, lit_range(), &plain("abcd")));

    // @en matches the tag exactly (case-insensitively); @en~ by basic filtering
    let en = || values(vec![ValueSetValue::Language("EN".into())]);
    assert!(holds(&snap, en(), &lang("x", "en")));
    assert!(!holds(&snap, en(), &lang("y", "en-us")));
    assert!(!holds(&snap, en(), &plain("ab")));
    let en_stem = || values(vec![ValueSetValue::LanguageStem("en".into())]);
    assert!(holds(&snap, en_stem(), &lang("x", "en")));
    assert!(holds(&snap, en_stem(), &lang("y", "en-us")));
    assert!(holds(&snap, en_stem(), &lang("delta", "en-gb")));
    assert!(!holds(&snap, en_stem(), &lang("z", "fr")));
    assert!(!holds(&snap, en_stem(), &plain("ab")));
    let p = plan(&snap, en_stem());
    assert!(!p.check_term(NcId(0), &lang("q", "english")).unwrap());
    // @~ matches every language-tagged literal, and nothing else
    let any = || values(vec![ValueSetValue::LanguageStem(String::new())]);
    assert!(holds(&snap, any(), &lang("z", "fr")));
    assert!(holds(&snap, any(), &lang("delta", "en-gb")));
    assert!(!holds(&snap, any(), &plain("ab")));
    assert!(!holds(&snap, any(), &iri("http://ex.org/a")));
    // [@~ - @en-US] and [. - @en~]
    let range =
        |stem, exclusions| values(vec![ValueSetValue::LanguageStemRange { stem, exclusions }]);
    let not_us = || {
        range(
            Stem::Value(String::new()),
            vec![Exclusion::Value("en-US".into())],
        )
    };
    assert!(holds(&snap, not_us(), &lang("x", "en")));
    assert!(!holds(&snap, not_us(), &lang("y", "en-us")));
    assert!(!holds(&snap, not_us(), &plain("ab")));
    let not_en = || range(Stem::Wildcard, vec![Exclusion::Stem("en".into())]);
    assert!(holds(&snap, not_en(), &lang("z", "fr")));
    assert!(holds(&snap, not_en(), &plain("ab")));
    assert!(!holds(&snap, not_en(), &lang("delta", "en-gb")));
    assert!(!holds(&snap, not_en(), &lang("x", "en")));
}

#[test]
fn every_part_must_hold() {
    let store = store();
    let snap = store.snapshot();
    let nc = || NodeConstraint {
        node_kind: Some(NodeKind::Literal),
        datatype: Some(format!("{XSDNS}integer")),
        min_inclusive: Some(N::Integer("2".into())),
        values: Some(vec![
            ValueSetValue::LiteralStem("1".into()),
            ValueSetValue::LiteralStem("5".into()),
        ]),
        ..Default::default()
    };
    assert!(holds(&snap, nc(), &typed("5", "integer")));
    assert!(holds(&snap, nc(), &typed("150", "integer")));
    // the stem holds, MININCLUSIVE does not
    assert!(!holds(&snap, nc(), &typed("1", "integer")));
    // the wrong datatype
    assert!(!holds(&snap, nc(), &typed("5", "byte")));
    // not in the value set
    assert!(!holds(&snap, nc(), &typed("abc", "integer")));
}

#[test]
fn owned_explanation_inspection_borrows_the_actual_retained_literal() {
    use sparkles_core::sparql::{QueryOptions, pool::QueryPool};
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let pool = QueryPool::new(16 << 20);
    let root = crate::shapemap::output_root(
        &snap,
        &crate::ValidateOptions {
            selector_query: Some(QueryOptions {
                pool: Some(pool.clone()),
                max_memory_bytes: Some(4 << 20),
                no_cache: true,
                ..Default::default()
            }),
            ..Default::default()
        },
        None,
    )
    .unwrap();
    let input: Term = Literal::new_simple_literal("x".repeat(64 << 10)).into();
    let value = root.budget().copy_term(input.as_ref()).unwrap();
    drop(input);
    let original = value.as_term() as *const Term;
    let node = Node::unstored(&snap, value.as_term());
    let same_actual_term = std::ptr::eq(node.term().unwrap(), value.as_term());
    drop(node);
    assert!(
        same_actual_term,
        "inspection must borrow the original actually owned Term, not deep-clone its payload"
    );
    let p = plan(
        &snap,
        NodeConstraint {
            node_kind: Some(NodeKind::Iri),
            ..Default::default()
        },
    );
    let failure = p
        .explain_owned_term(NcId(0), value.clone())
        .unwrap()
        .unwrap();
    let last = match failure {
        ShexFailure::NodeKind { value, constraint } => {
            assert_eq!(constraint, "IRI");
            assert_eq!(value.as_term() as *const Term, original);
            value
        }
        other => panic!("wrong actual literal-vs-IRI explanation: {other:?}"),
    };
    drop(p);
    drop(value);
    drop(root);
    drop(snap);
    drop(store);
    assert!(pool.granted() >= 64 << 10);
    assert!(matches!(last.as_term(), Term::Literal(l) if l.value().len() == 64 << 10));
    drop(last);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn owned_explanation_nested_inspection_uses_no_clone_or_recursive_drop_on_small_stack() {
    use sparkles_core::sparql::{QueryOptions, pool::QueryPool};
    let levels = sparkles_core::nesting::MAX_TRIPLE_TERMS;
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let pool = QueryPool::new(16 << 20);
    let root = crate::shapemap::output_root(
        &snap,
        &crate::ValidateOptions {
            selector_query: Some(QueryOptions {
                pool: Some(pool.clone()),
                max_memory_bytes: Some(4 << 20),
                no_cache: true,
                ..Default::default()
            }),
            ..Default::default()
        },
        None,
    )
    .unwrap();
    let input = sparkles_core::sparql::depth::with_stack(levels, || {
        let mut input: Term = Literal::new_simple_literal("leaf").into();
        for _ in 0..levels {
            input = Term::Triple(Box::new(oxrdf::Triple::new(
                NamedNode::new_unchecked("urn:s"),
                NamedNode::new_unchecked("urn:p"),
                input,
            )));
        }
        input
    });
    let value = root.budget().copy_term(input.as_ref()).unwrap();
    sparkles_core::sparql::depth::with_stack(levels, || drop(input));
    let (value, snap) = std::thread::Builder::new()
        .stack_size(32 << 10)
        .spawn(move || {
            let node = Node::unstored(&snap, value.as_term());
            assert!(std::ptr::eq(node.term().unwrap(), value.as_term()));
            assert_eq!(node.kind(), TermKind::Triple);
            let mut object = node.term().unwrap();
            let mut seen = 0;
            while let Term::Triple(triple) = object {
                seen += 1;
                object = &triple.object;
            }
            assert_eq!(seen, levels);
            drop(node); // only the borrow retires on this small stack
            (value, snap)
        })
        .unwrap()
        .join()
        .unwrap();
    drop(root);
    drop(snap);
    drop(store);
    assert!(pool.granted() > 0);
    // The real owner retains protected physical destruction on the parent.
    drop(value);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn compile_pattern_xpath_dot_and_flags() {
    let re = compile_pattern("^a.b$", None).unwrap();
    assert!(re.is_match("axb"));
    assert!(!re.is_match("a\rb"));
    assert!(!re.is_match("a\nb"));

    let re_s = compile_pattern("^a.b$", Some("s")).unwrap();
    assert!(re_s.is_match("a\rb"));
    assert!(re_s.is_match("a\nb"));

    let re_x = compile_pattern("^[ ]a.b$", Some("x")).unwrap();
    assert!(re_x.is_match(" axb"));
    assert!(!re_x.is_match(" a\rb"));

    let scoped_on = compile_pattern("^(?s:.)$", None).unwrap();
    assert!(scoped_on.is_match("\r"));
    let scoped_off = compile_pattern("^(?-s:.)$", Some("s")).unwrap();
    assert!(!scoped_off.is_match("\r"));
}
