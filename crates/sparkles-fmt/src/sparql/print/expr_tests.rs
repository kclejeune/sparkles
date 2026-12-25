use super::*;
use crate::sparql::parse::expr;
use crate::trivia::Comments;
use crate::{Options, QuoteStyle};

/// `FILTER` and the constraint `src`, printed one level deep (as in a `WHERE`
/// group) with `opts`.
fn filter_with(src: &str, opts: &Options) -> String {
    let tree = expr::parse_with(src, expr::constraint);
    let comments = Comments::attach(&tree, &super::super::RULES);
    let mut cx = Ctx::new(&tree, &comments, opts);
    let c = tree.child_nodes(tree.root()).next().unwrap();
    let doc = node(&mut cx, c);
    let nl = cx.arena.hard_line();
    let kw = cx.arena.text("FILTER");
    let sp = if tree.kind(c) == NodeKind::Bracketed {
        cx.arena.nil()
    } else {
        cx.arena.text(" ")
    };
    let all = cx.arena.concat([nl, kw, sp, doc]);
    let all = cx.arena.indent(all);
    let printed = crate::doc::print(
        &cx.arena,
        all,
        tree.src,
        opts.line_width,
        opts.indent_width,
        None,
    )
    .unwrap();
    printed.text.strip_prefix('\n').unwrap().to_string()
}

fn filter(src: &str) -> String {
    filter_with(src, &Options::default())
}

#[test]
fn spaces_around_binary_operators_and_tight_unary() {
    assert_eq!(filter("(?a+?b*2>=3)"), "  FILTER(?a + ?b * 2 >= 3)");
    assert_eq!(filter("(!bound(?x))"), "  FILTER(!BOUND(?x))");
    assert_eq!(filter("(-?x<-1)"), "  FILTER(-?x < -1)");
    assert_eq!(filter("(!!?x)"), "  FILTER(!!?x)");
    // a sign stays apart from an unsigned number
    assert_eq!(filter("(- 1 = + 2.5)"), "  FILTER(- 1 = + 2.5)");
    assert_eq!(filter("(--1 = -?x)"), "  FILTER(--1 = -?x)");
}

#[test]
fn a_signed_number_after_an_operand_gets_its_spaces() {
    assert_eq!(filter("(?v+1)"), "  FILTER(?v + 1)");
    assert_eq!(
        filter("(?v-1.5e3*2/?y = 0)"),
        "  FILTER(?v - 1.5e3 * 2 / ?y = 0)"
    );
    assert_eq!(filter("(?v * -1 +-1)"), "  FILTER(?v * -1 + -1)");
    assert_eq!(filter("((?v)+1)"), "  FILTER((?v) + 1)");
    assert_eq!(filter("(NOW()-1)"), "  FILTER(NOW() - 1)");
}

#[test]
fn calls_keywords_and_lists() {
    assert_eq!(
        filter("( lang(?name)=\"en\" || lang(?name)=\"\" )"),
        "  FILTER(LANG(?name) = \"en\" || LANG(?name) = \"\")"
    );
    assert_eq!(
        filter("regex(?a,'x' , \"i\")"),
        "  FILTER REGEX(?a, \"x\", \"i\")"
    );
    let preserve = Options {
        quote_style: QuoteStyle::Preserve,
        ..Options::default()
    };
    assert_eq!(
        filter_with("regex(?a,'x' , \"i\")", &preserve),
        "  FILTER REGEX(?a, 'x', \"i\")"
    );
    assert_eq!(
        filter("<http://e/f>(?a,?b)"),
        "  FILTER <http://e/f>(?a, ?b)"
    );
    assert_eq!(
        filter("(sameterm(?a, ?b) && isiri(?a))"),
        "  FILTER(sameTerm(?a, ?b) && isIRI(?a))"
    );
    assert_eq!(filter("(?x in(1,2))"), "  FILTER(?x IN (1, 2))");
    assert_eq!(filter("(?x not  in ( ))"), "  FILTER(?x NOT IN ())");
    assert_eq!(
        filter("(bnode( ) != uuid())"),
        "  FILTER(BNODE() != UUID())"
    );
    assert_eq!(
        filter("(count(distinct *) > sum(DISTINCT ?x))"),
        "  FILTER(COUNT(DISTINCT *) > SUM(DISTINCT ?x))"
    );
    assert_eq!(
        filter("(group_concat(?n;separator=\", \") != ex:agg(distinct ?n))"),
        "  FILTER(GROUP_CONCAT(?n; SEPARATOR = \", \") != ex:agg(DISTINCT ?n))"
    );
    // Jena ARQ's aggregates
    assert_eq!(
        filter(
            "(median(distinct ?x) > stdev_samp(?y) + agg  <http://e/a>(?z) + Agg ex:b(DISTINCT ?w))"
        ),
        "  FILTER(MEDIAN(DISTINCT ?x) > STDEV_SAMP(?y) + AGG <http://e/a>(?z) + AGG ex:b(DISTINCT ?w))"
    );
    assert_eq!(
        filter("(agg ex:n( ) = Agg ex:w(distinct ?x,?y+1) + AGG ex:v(?x ,?y))"),
        "  FILTER(AGG ex:n() = AGG ex:w(DISTINCT ?x, ?y + 1) + AGG ex:v(?x, ?y))"
    );
    assert_eq!(
        filter("(haslangdir(?x) || STRLANGDIR(\"a\", \"en\", \"ltr\") = triple(?s,?p,?o))"),
        "  FILTER(hasLANGDIR(?x) || STRLANGDIR(\"a\", \"en\", \"ltr\") = TRIPLE(?s, ?p, ?o))"
    );
    assert_eq!(filter("(?b = TRUE)"), "  FILTER(?b = true)");
}

#[test]
fn exists() {
    assert_eq!(
        filter("not  exists {?s ?p ?o}"),
        "  FILTER NOT EXISTS {\n    ?s ?p ?o .\n  }"
    );
    assert_eq!(filter("(exists{} || ?a)"), "  FILTER(EXISTS {} || ?a)");
}

fn opts(width: u16, position: OperatorPosition) -> Options {
    Options {
        line_width: width,
        operator_position: position,
        ..Options::default()
    }
}

const LONG: &str = "(?price > \"10\"^^<http://www.w3.org/2001/XMLSchema#decimal> && ?price < 1000 && contains(lcase(str(?s)), \"sale\") && ?currency != \"GBP\")";

#[test]
fn a_long_chain_breaks_with_leading_operators() {
    assert_eq!(
        filter(LONG),
        "  FILTER(
    ?price > \"10\"^^<http://www.w3.org/2001/XMLSchema#decimal>
      && ?price < 1000
      && CONTAINS(LCASE(STR(?s)), \"sale\")
      && ?currency != \"GBP\"
  )"
    );
}

#[test]
fn a_long_chain_breaks_with_trailing_operators() {
    assert_eq!(
        filter_with(LONG, &opts(100, OperatorPosition::Trailing)),
        "  FILTER(
    ?price > \"10\"^^<http://www.w3.org/2001/XMLSchema#decimal> &&
      ?price < 1000 &&
      CONTAINS(LCASE(STR(?s)), \"sale\") &&
      ?currency != \"GBP\"
  )"
    );
}

#[test]
fn short_chains_break_only_when_they_do_not_fit() {
    let src = "(?price > 10 && ?currency != \"GBP\")";
    assert_eq!(
        filter_with(src, &opts(43, OperatorPosition::Leading)),
        "  FILTER(?price > 10 && ?currency != \"GBP\")"
    );
    assert_eq!(
        filter_with(src, &opts(30, OperatorPosition::Leading)),
        "  FILTER(
    ?price > 10
      && ?currency != \"GBP\"
  )"
    );
    assert_eq!(
        filter_with(src, &opts(30, OperatorPosition::Trailing)),
        "  FILTER(
    ?price > 10 &&
      ?currency != \"GBP\"
  )"
    );
}

#[test]
fn nested_chains_go_one_level_deeper() {
    assert_eq!(
        filter_with("(?a || (?b && ?c))", &opts(12, OperatorPosition::Leading)),
        "  FILTER(
    ?a
      || (
        ?b
          && ?c
      )
  )"
    );
    assert_eq!(
        filter_with("(?a || (?b && ?c))", &opts(12, OperatorPosition::Trailing)),
        "  FILTER(
    ?a ||
      (
        ?b &&
          ?c
      )
  )"
    );
    // an && chain is an operand of the || chain without brackets
    assert_eq!(
        filter_with(
            "(?a || ?bb && ?cc || ?d)",
            &opts(20, OperatorPosition::Leading)
        ),
        "  FILTER(
    ?a
      || ?bb && ?cc
      || ?d
  )"
    );
    assert_eq!(
        filter_with(
            "(?aaaa || ?bbbb && ?cccc)",
            &opts(16, OperatorPosition::Leading)
        ),
        "  FILTER(
    ?aaaa
      || ?bbbb
        && ?cccc
  )"
    );
}

#[test]
fn argument_lists_and_in_lists_break_one_item_per_line() {
    assert_eq!(
        filter_with(
            "concat(?aaaa, ?bbbb, \"cccc\")",
            &opts(20, OperatorPosition::Leading)
        ),
        "  FILTER CONCAT(
    ?aaaa,
    ?bbbb,
    \"cccc\"
  )"
    );
    assert_eq!(
        filter_with(
            "(?x not in (?aaaa, ?bbbb))",
            &opts(24, OperatorPosition::Leading)
        ),
        "  FILTER(
    ?x NOT IN (
      ?aaaa,
      ?bbbb
    )
  )"
    );
    assert_eq!(
        filter_with(
            "(group_concat(distinct ?label; separator=\", \") != \"\")",
            &opts(40, OperatorPosition::Leading)
        ),
        "  FILTER(
    GROUP_CONCAT(
      DISTINCT ?label; SEPARATOR = \", \"
    ) != \"\"
  )"
    );
}

#[test]
fn comments_after_operators() {
    for src in ["(?a && # c\n ?b)", "(?a # c\n && ?b)"] {
        assert_eq!(
            filter(src),
            "  FILTER(
    ?a # c
      && ?b
  )",
            "{src:?}"
        );
        assert_eq!(
            filter_with(src, &opts(100, OperatorPosition::Trailing)),
            "  FILTER(
    ?a && # c
      ?b
  )",
            "{src:?}"
        );
    }
    // an own-line comment before an operand stays right before it: after the operator
    let src = "(?a &&\n # c\n ?b || ?d)";
    assert_eq!(
        filter(src),
        "  FILTER(
    ?a
      &&
      # c
      ?b
      || ?d
  )"
    );
    assert_eq!(
        filter_with(src, &opts(100, OperatorPosition::Trailing)),
        "  FILTER(
    ?a &&
      # c
      ?b ||
      ?d
  )"
    );
    // a comment before an operator trails the operand the operator ends, not the
    // last operand of the nested chain before it, so the nested chain need not
    // break; a comment after the operator too would end the same line, so it leads
    // the next operand
    let src = "(?a && ?b # c\n || # d\n ?e)";
    assert_eq!(
        filter(src),
        "  FILTER(
    ?a && ?b # c
      ||
      # d
      ?e
  )"
    );
    assert_eq!(
        filter_with(src, &opts(100, OperatorPosition::Trailing)),
        "  FILTER(
    ?a && ?b || # c
      # d
      ?e
  )"
    );
}

#[test]
fn comments_in_argument_lists() {
    assert_eq!(
        filter("concat(?a, # c\n ?b)"),
        "  FILTER CONCAT(
    ?a, # c
    ?b
  )"
    );
    assert_eq!(
        filter("(?a\n # dangling\n)"),
        "  FILTER(
    ?a
    # dangling
  )"
    );
}
