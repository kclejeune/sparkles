use super::in_value_space;
use oxrdf::{Literal, NamedNode};

fn typed(lex: &str, dt: &str) -> Literal {
    Literal::new_typed_literal(
        lex,
        NamedNode::new_unchecked(format!("http://www.w3.org/2001/XMLSchema#{dt}")),
    )
}

fn xsd(local: &str) -> String {
    format!("http://www.w3.org/2001/XMLSchema#{local}")
}

#[test]
fn the_table_decides_value_space_membership() {
    let yes = |l: Literal, r: &str| assert_eq!(in_value_space(&l, &xsd(r)), Some(true), "{l} {r}");
    let no = |l: Literal, r: &str| assert_eq!(in_value_space(&l, &xsd(r)), Some(false), "{l} {r}");
    yes(typed("1.0", "decimal"), "integer");
    no(typed("1.5", "decimal"), "integer");
    yes(typed("1.5", "decimal"), "decimal");
    no(typed("abc", "integer"), "integer");
    no(typed("300", "integer"), "byte");
    yes(typed("-128", "integer"), "byte");
    yes(
        typed("18446744073709551615", "unsignedLong"),
        "unsignedLong",
    );
    no(typed("-1", "integer"), "nonNegativeInteger");
    no(typed("1", "integer"), "double");
    yes(typed("1", "float"), "double");
    no(typed("NaNx", "double"), "double");
    no(typed("1", "integer"), "string");
    yes(typed("en-US", "string"), "language");
    no(typed("not a token ", "string"), "token");
    no(typed("1abc", "string"), "NCName");
    no(typed("a:b", "string"), "NCName");
    yes(typed("a:b", "string"), "Name");
    no(typed("yes", "boolean"), "boolean");
    yes(typed("0", "boolean"), "boolean");
    yes(typed("2020-01-01T00:00:00Z", "dateTimeStamp"), "dateTime");
    no(typed("2020-01-01T00:00:00", "dateTime"), "dateTimeStamp");
    no(typed("2020-13-01T00:00:00", "dateTime"), "dateTime");
    no(typed("abc", "hexBinary"), "hexBinary");
    yes(typed("0FAB", "hexBinary"), "hexBinary");
    yes(typed("aGk=", "base64Binary"), "base64Binary");
    no(typed("true", "boolean"), "dateTime");
    let tagged = Literal::new_language_tagged_literal_unchecked("x", "en");
    no(tagged.clone(), "string");
    let lang = "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString";
    let plain = "http://www.w3.org/1999/02/22-rdf-syntax-ns#PlainLiteral";
    assert_eq!(in_value_space(&tagged, lang), Some(true));
    assert_eq!(in_value_space(&tagged, plain), Some(true));
    assert_eq!(
        in_value_space(&Literal::new_simple_literal("x"), lang),
        Some(false)
    );
    assert_eq!(
        in_value_space(&Literal::new_simple_literal("x"), plain),
        Some(true)
    );
    // what the table leaves open
    let custom = Literal::new_typed_literal("x", NamedNode::new_unchecked("http://ex.org/dt"));
    assert_eq!(in_value_space(&custom, &xsd("integer")), None);
    assert_eq!(in_value_space(&typed("1", "integer"), &xsd("date")), None);
    assert_eq!(
        in_value_space(
            &typed("1", "integer"),
            "http://www.w3.org/2000/01/rdf-schema#Literal"
        ),
        None
    );
}

fn check(l: &Literal, r: &str, want: Option<bool>) {
    assert_eq!(in_value_space(l, &xsd(r)), want, "{l} in xsd:{r}");
}

fn rdf(local: &str) -> String {
    format!("http://www.w3.org/1999/02/22-rdf-syntax-ns#{local}")
}

#[test]
fn f11_integers_are_compared_exactly() {
    let yes = |lex: &str, dt: &str, r: &str| check(&typed(lex, dt), r, Some(true));
    let no = |lex: &str, dt: &str, r: &str| check(&typed(lex, dt), r, Some(false));
    let two127 = "170141183460469231731687303715884105728";
    let max127 = "170141183460469231731687303715884105727";
    let neg_two127 = "-170141183460469231731687303715884105728";
    let neg_max127 = "-170141183460469231731687303715884105727";
    for v in [two127, max127, neg_two127, neg_max127] {
        yes(v, "integer", "integer");
        yes(v, "integer", "decimal");
        no(v, "integer", "long");
        no(v, "integer", "byte");
    }
    // a huge integer is in no bounded type
    let huge = "100000000000000000000000000000000000000000000000000";
    no(huge, "integer", "byte");
    no(huge, "integer", "unsignedLong");
    yes(huge, "integer", "positiveInteger");
    yes(huge, "integer", "nonNegativeInteger");
    no(huge, "integer", "nonPositiveInteger");
    no(huge, "integer", "negativeInteger");
    yes(two127, "positiveInteger", "positiveInteger");
    yes(two127, "positiveInteger", "integer");
    no(two127, "positiveInteger", "nonPositiveInteger");
    let neg_huge = "-100000000000000000000000000000000000000000000000000";
    yes(neg_huge, "integer", "negativeInteger");
    yes(neg_huge, "negativeInteger", "nonPositiveInteger");
    no(neg_huge, "integer", "nonNegativeInteger");
    no(neg_huge, "integer", "positiveInteger");
    // the bounds of xsd:unsignedLong
    yes("18446744073709551615", "integer", "unsignedLong");
    no("18446744073709551616", "integer", "unsignedLong");
    no("18446744073709551616", "unsignedLong", "integer");
    yes("-9223372036854775808", "integer", "long");
    no("-9223372036854775809", "integer", "long");
    // leading zeros and signed zeros
    yes("000000000000000000000000000000000000000001", "byte", "byte");
    yes(
        "-000000000000000000000000000000000000000128",
        "integer",
        "byte",
    );
    no(
        "-000000000000000000000000000000000000000129",
        "integer",
        "byte",
    );
    for z in ["-0", "+0", "-000", "0"] {
        yes(z, "integer", "nonNegativeInteger");
        yes(z, "integer", "nonPositiveInteger");
        no(z, "integer", "positiveInteger");
        no(z, "integer", "negativeInteger");
    }
    yes("-0.0", "decimal", "nonNegativeInteger");
    // integral decimals beyond i128 are integers
    let big_dec = "170141183460469231731687303715884105728.000";
    yes(big_dec, "decimal", "integer");
    yes(big_dec, "decimal", "decimal");
    no(big_dec, "decimal", "long");
    let frac = "170141183460469231731687303715884105728.5";
    no(frac, "decimal", "integer");
    yes(frac, "decimal", "decimal");
    // the lexical spaces: XSD 1.1 decimals allow "1." and ".5", integers do not
    yes("1.", "decimal", "decimal");
    yes("1.", "decimal", "integer");
    yes(".5", "decimal", "decimal");
    no(".5", "decimal", "integer");
    no("1.", "integer", "integer");
    no(".", "decimal", "decimal");
    no("1e3", "integer", "integer");
    no("1e3", "decimal", "decimal");
    no("+-1", "integer", "integer");
    no("+-1", "decimal", "decimal");
    no("", "integer", "integer");
    no("", "decimal", "decimal");
    no("-", "integer", "integer");
    yes("+7", "integer", "byte");
}

#[test]
fn f12_xml_names_follow_the_xml_productions() {
    let s = |v: &str| typed(v, "string");
    let yes = |v: &str, r: &str| check(&s(v), r, Some(true));
    let no = |v: &str, r: &str| check(&s(v), r, Some(false));
    // a combining mark is a NameChar but not a NameStartChar
    yes("a\u{0301}", "NCName");
    yes("a\u{0301}", "NMTOKEN");
    yes("\u{0301}", "NMTOKEN");
    no("\u{0301}a", "NCName");
    yes("a:b", "Name");
    no("a:b", "NCName");
    yes(":a", "Name");
    // the start character ranges and their endpoints
    for c in [
        '\u{10000}',
        '\u{EFFFF}',
        '\u{2070}',
        '\u{C0}',
        '\u{37F}',
        '\u{FFFD}',
    ] {
        yes(&format!("{c}x"), "NCName");
    }
    for c in [
        '\u{F0000}',
        '\u{37E}',
        '\u{D7}',
        '\u{F7}',
        '\u{2000}',
        '\u{FFFE}',
    ] {
        no(&format!("{c}x"), "NCName");
        no(&format!("x{c}"), "NCName");
        no(&format!("x{c}"), "NMTOKEN");
    }
    // NameChars that cannot start a name
    for c in [
        '\u{B7}', '\u{300}', '\u{36F}', '\u{203F}', '\u{2040}', '-', '.', '1',
    ] {
        no(&format!("{c}a"), "NCName");
        no(&format!("{c}a"), "Name");
        yes(&format!("a{c}"), "NCName");
        yes(&format!("{c}a"), "NMTOKEN");
    }
    no("", "NMTOKEN");
    no("", "Name");
    // no whitespace processing of the raw lexical form
    check(&typed(" a\t b ", "token"), "token", Some(false));
    check(
        &typed("\t", "normalizedString"),
        "normalizedString",
        Some(false),
    );
    check(&typed(" a", "NCName"), "string", Some(false));
}

#[test]
fn f13_overlapping_value_spaces() {
    let yes = |lex: &str, dt: &str, r: &str| check(&typed(lex, dt), r, Some(true));
    let no = |lex: &str, dt: &str, r: &str| check(&typed(lex, dt), r, Some(false));
    // xsd:hexBinary and xsd:base64Binary are disjoint (OWL 2 section 4.5)
    no("", "hexBinary", "base64Binary");
    no("", "base64Binary", "hexBinary");
    no("0FAB", "hexBinary", "base64Binary");
    no("D6s=", "base64Binary", "hexBinary");
    yes("0FAB", "hexBinary", "hexBinary");
    yes("D6s=", "base64Binary", "base64Binary");
    no("zz", "hexBinary", "base64Binary");
    no("abc", "base64Binary", "hexBinary");
    // a dateTime with a timezone is a dateTimeStamp
    for v in [
        "2020-01-01T00:00:00Z",
        "2020-01-01T00:00:00+05:30",
        "2020-01-01T00:00:00-08:00",
    ] {
        yes(v, "dateTime", "dateTimeStamp");
        yes(v, "dateTimeStamp", "dateTime");
    }
    no("2020-01-01T00:00:00", "dateTime", "dateTimeStamp");
    no("2020-13-01T00:00:00Z", "dateTime", "dateTimeStamp");
    // known disjoint pairs stay decided
    no("true", "boolean", "dateTime");
    no("http://ex.org/", "anyURI", "boolean");
    no("1", "integer", "boolean");
    no("0FAB", "hexBinary", "string");
}

#[test]
fn f14_plain_literals_include_the_derived_strings() {
    let plain = rdf("PlainLiteral");
    let in_plain = |l: Literal| in_value_space(&l, &plain);
    for (lex, dt) in [
        ("abc", "token"),
        ("a b", "normalizedString"),
        ("a:b", "Name"),
        ("ab", "NCName"),
        ("-1", "NMTOKEN"),
        ("en-US", "language"),
        ("a  b\t", "string"),
    ] {
        assert_eq!(in_plain(typed(lex, dt)), Some(true), "{lex} {dt}");
    }
    assert_eq!(in_plain(Literal::new_simple_literal("x")), Some(true));
    assert_eq!(
        in_plain(Literal::new_language_tagged_literal_unchecked("x", "en")),
        Some(true)
    );
    // ill-typed sources and non-strings are outside
    for (lex, dt) in [
        ("a  b", "token"),
        ("a\tb", "normalizedString"),
        ("1a", "NCName"),
        ("a:b", "NCName"),
        ("", "NMTOKEN"),
        ("1", "integer"),
        ("true", "boolean"),
    ] {
        assert_eq!(in_plain(typed(lex, dt)), Some(false), "{lex} {dt}");
    }
}

#[test]
fn f15_unsupported_source_datatypes_are_undecided() {
    let custom = typed("1", "custom");
    let external = Literal::new_typed_literal("1", NamedNode::new_unchecked("http://ex.org/dt"));
    let date = typed("2020-01-01", "date");
    for l in [&custom, &external, &date, &typed("P1D", "duration")] {
        for r in [
            "integer",
            "string",
            "decimal",
            "dateTime",
            "boolean",
            "hexBinary",
        ] {
            check(l, r, None);
        }
        assert_eq!(in_value_space(l, &rdf("PlainLiteral")), None, "{l}");
        assert_eq!(in_value_space(l, &rdf("langString")), None, "{l}");
    }
    check(&typed("2020", "gYear"), "integer", None);
    // the known disjoint pairs are still decided
    check(&typed("1", "integer"), "string", Some(false));
    check(&typed("true", "boolean"), "decimal", Some(false));
    check(&typed("1.5", "double"), "decimal", Some(false));
    assert_eq!(
        in_value_space(&typed("1", "integer"), &rdf("langString")),
        Some(false)
    );
}
