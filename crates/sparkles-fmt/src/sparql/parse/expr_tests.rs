use super::*;
use crate::lex::{LexMode, lex};
use crate::sparql::parse::build;

/// The dump of the expression's tree, without the root line.
fn dump(src: &str) -> String {
    let t = parse_with(src, expression);
    t.dump().split_once('\n').unwrap().1.to_string()
}

fn error(src: &str) -> String {
    let tokens = lex(src, LexMode::Sparql);
    let mut p = Parser::new(src, &tokens);
    let root = p.start(NodeKind::QueryUnit);
    expression(&mut p);
    if !p.at(TokenKind::Eof) {
        p.error("expected the end of the input");
    }
    root.complete(&mut p);
    p.finish().unwrap_err().to_string()
}

#[test]
fn single_tokens_have_no_node() {
    for src in [
        "?x",
        "$x",
        "<http://e/>",
        "ex:a",
        "1",
        "-1.5",
        "true",
        "\"s\"",
    ] {
        let t = parse_with(src, expression);
        assert_eq!(t.child_nodes(t.root()).count(), 0, "{src}");
    }
    assert_eq!(dump("TRUE"), "  Kw(True) \"TRUE\"\n");
}

#[test]
fn chains_are_flat_and_nest_by_precedence() {
    assert_eq!(
        dump("?a || ?b && ?c || ?d"),
        "  OrChain
    ChainOperand
      Var1 \"?a\"
      OrOr \"||\"
    ChainOperand
      AndChain
        ChainOperand
          Var1 \"?b\"
          AndAnd \"&&\"
        ChainOperand
          Var1 \"?c\"
      OrOr \"||\"
    ChainOperand
      Var1 \"?d\"
"
    );
}

#[test]
fn binary_operators_are_left_associative() {
    assert_eq!(
        dump("?a - ?b - ?c * ?d = 3"),
        "  Binary
    Binary
      Binary
        Var1 \"?a\"
        Minus \"-\"
        Var1 \"?b\"
      Minus \"-\"
      Binary
        Var1 \"?c\"
        Star \"*\"
        Var1 \"?d\"
    Eq \"=\"
    Integer \"3\"
"
    );
}

#[test]
fn a_signed_number_after_an_operand_is_the_operator() {
    assert_eq!(
        dump("?v+1"),
        "  Binary\n    Var1 \"?v\"\n    IntegerPositive \"+1\"\n"
    );
    assert_eq!(
        dump("?v -1*2/?x"),
        "  Binary
    Var1 \"?v\"
    Binary
      Binary
        IntegerNegative \"-1\"
        Star \"*\"
        Integer \"2\"
      Slash \"/\"
      Var1 \"?x\"
"
    );
    // not after an operand: a literal
    assert_eq!(
        dump("?v * -1"),
        "  Binary\n    Var1 \"?v\"\n    Star \"*\"\n    IntegerNegative \"-1\"\n"
    );
}

#[test]
fn unary_operators() {
    assert_eq!(
        dump("!!BOUND(?x)"),
        "  Unary
    Bang \"!\"
    Unary
      Bang \"!\"
      Call
        Kw(Bound) \"BOUND\"
        ArgList
          LParen \"(\"
          Arg
            Var1 \"?x\"
          RParen \")\"
"
    );
    assert_eq!(dump("-?x"), "  Unary\n    Minus \"-\"\n    Var1 \"?x\"\n");
}

#[test]
fn in_and_not_in() {
    assert_eq!(
        dump("?x not in (1, 2)"),
        "  InList
    Var1 \"?x\"
    Kw(Not) \"not\"
    Kw(In) \"in\"
    ArgList
      LParen \"(\"
      Arg
        Integer \"1\"
        Comma \",\"
      Arg
        Integer \"2\"
      RParen \")\"
"
    );
    assert_eq!(
        dump("?x IN ()"),
        "  InList\n    Var1 \"?x\"\n    Kw(In) \"IN\"\n    ArgList\n      Nil \"()\"\n"
    );
}

#[test]
fn calls_and_aggregates() {
    assert_eq!(
        dump("ex:f(DISTINCT ?a)"),
        "  Call
    PnameLn \"ex:f\"
    ArgList
      LParen \"(\"
      Kw(Distinct) \"DISTINCT\"
      Arg
        Var1 \"?a\"
      RParen \")\"
"
    );
    assert_eq!(
        dump("count(distinct *)"),
        "  Aggregate
    Kw(Count) \"count\"
    ArgList
      LParen \"(\"
      Kw(Distinct) \"distinct\"
      Arg
        Star \"*\"
      RParen \")\"
"
    );
    assert_eq!(
        dump("group_concat(?n;separator=\", \")"),
        "  Aggregate
    Kw(GroupConcat) \"group_concat\"
    ArgList
      LParen \"(\"
      Arg
        Var1 \"?n\"
        Semicolon \";\"
        Kw(Separator) \"separator\"
        Eq \"=\"
        String2 \"\\\", \\\"\"
      RParen \")\"
"
    );
    assert_eq!(
        dump("now()"),
        "  Call\n    Kw(Now) \"now\"\n    ArgList\n      Nil \"()\"\n"
    );
    assert_eq!(
        dump("<http://e/f>( )"),
        "  Call\n    IriRef \"<http://e/f>\"\n    ArgList\n      Nil \"( )\"\n"
    );
}

#[test]
fn exists_and_literals() {
    assert_eq!(
        dump("not exists { }"),
        "  NotExists
    Kw(Not) \"not\"
    Kw(Exists) \"exists\"
    GroupGraphPattern
      LBrace \"{\"
      RBrace \"}\"
"
    );
    assert_eq!(
        dump("\"a\"@en = \"1\"^^xsd:int"),
        "  Binary
    Literal
      String2 \"\\\"a\\\"\"
      LangDir \"@en\"
    Eq \"=\"
    Literal
      String2 \"\\\"1\\\"\"
      HatHat \"^^\"
      PnameLn \"xsd:int\"
"
    );
}

#[test]
fn triple_terms() {
    assert_eq!(
        dump("<<( ?s a <<( ?a :p \"x\"@en )>> )>>"),
        "  TripleTerm
    LtLtParen \"<<(\"
    Var1 \"?s\"
    Kw(A) \"a\"
    TripleTerm
      LtLtParen \"<<(\"
      Var1 \"?a\"
      PnameLn \":p\"
      Literal
        String2 \"\\\"x\\\"\"
        LangDir \"@en\"
      ParenGtGt \")>>\"
    ParenGtGt \")>>\"
"
    );
    assert_eq!(dump("TRIPLE(?s, ?p, ?o)").lines().next(), Some("  Call"));
}

#[test]
fn constraint_and_bracketted() {
    let t = parse_with("(?a)", constraint);
    assert_eq!(
        t.dump(),
        "QueryUnit\n  Bracketed\n    LParen \"(\"\n    Var1 \"?a\"\n    RParen \")\"\n"
    );
    let t = parse_with("regex(?a, \"x\", \"i\")", constraint);
    let c = t.child_nodes(t.root()).next().unwrap();
    assert_eq!(t.kind(c), NodeKind::Call);
    let t = parse_with("<f>(?a)", constraint);
    let c = t.child_nodes(t.root()).next().unwrap();
    assert_eq!(t.kind(c), NodeKind::Call);
}

#[test]
fn errors() {
    assert!(
        error("?a +").contains("expected an expression"),
        "{}",
        error("?a +")
    );
    assert!(error("?a ||").contains("expected an expression"));
    assert!(error("foo(?a)").contains("expected an expression"));
    assert!(error("STR(?a").contains("expected RParen"));
    assert!(error("?a ?b").contains("expected the end"));
}

#[test]
fn stops_at_as_and_separators() {
    let src = "?a + ex:f(?b, ?c) AS ?x";
    let tokens = lex(src, LexMode::Sparql);
    let mut p = Parser::new(src, &tokens);
    let root = p.start(NodeKind::QueryUnit);
    expression(&mut p);
    assert!(p.at_kw(Kw::As));
    while !p.at(TokenKind::Eof) {
        p.bump();
    }
    root.complete(&mut p);
    let events = p.finish().unwrap();
    let t = build(src, tokens, events);
    let e = t.child_nodes(t.root()).next().unwrap();
    assert_eq!(t.text(e), "?a + ex:f(?b, ?c)");
}
