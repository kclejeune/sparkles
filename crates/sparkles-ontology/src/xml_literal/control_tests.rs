use super::*;

fn continue_work(_: usize) -> Result<(), std::convert::Infallible> {
    Ok(())
}

#[test]
fn checked_lexical_keeps_strict_answers() {
    for (s, expected) in [
        ("", true),
        ("a = b", true),
        ("<a/>", false),
        ("<é α=\"1\"></é>", true),
        ("<é:a xmlns:é=\"urn:n\"></é:a>", true),
        ("<a><!--keep--><?pi data?>&#xD;</a>", true),
        ("<a><!--malformed---></a>", false),
        ("<a>&#x+41;</a>", false),
        ("<a>&#x110000;</a>", false),
        ("<a>&#x000D;</a>", false),
        ("<a><![CDATA[x]]></a>", false),
        ("<a xmlns=\"relative\"></a>", false),
        ("<a xmlns:p=\"urn:x\"></a>", false),
        ("<a xmlns:p=\"urn:x\" p:b=\"1\"></a>", true),
        (
            "<a xmlns:p=\"urn:x\" xmlns:q=\"urn:&#x78;\" p:y=\"1\" q:y=\"2\"></a>",
            false,
        ),
        (
            "<a xmlns:p=\"urn:x\" xmlns:q=\"urn:x\" p:y=\"1\" q:z=\"2\"></a>",
            true,
        ),
        (
            "<p:a xmlns:p=\"urn:x\"><p:b xmlns:p=\"urn:y\"></p:b><p:c></p:c></p:a>",
            true,
        ),
        ("<a xmlns=\"urn:x\"><b xmlns=\"\"></b></a>", true),
        (
            "<p:a xmlns:p=\"urn:x\"><p:b xmlns:p=\"urn:x\"></p:b></p:a>",
            false,
        ),
        ("<a xmlns=\"x://[v1.a:b]:8080/n?z#f\"></a>", true),
        ("<a xmlns=\"x://[v1.a%20b]/n\"></a>", false),
        ("<a xmlns=\"x://[::ffff:192.0.2.1]/n\"></a>", true),
        ("<a xmlns=\"x://[::ffff:0192.0.2.1]/n\"></a>", false),
        ("<a xmlns=\"urn:é\"></a>", false),
        ("<a xmlns=\"urn:%C3%A9\"></a>", true),
    ] {
        assert_eq!(lexical(s), expected, "ordinary {s:?}");
        assert_eq!(
            lexical_checked(s, &mut continue_work),
            Ok(expected),
            "{s:?}"
        );
    }
    for padding in (CHUNK - 4)..=(CHUNK + 4) {
        let text = format!("{}{}", "é".repeat(padding / 2), "x".repeat(padding % 2));
        for (s, expected) in [
            (format!("<!--{text}-->"), true),
            (format!("<!--{text}--->"), false),
            (format!("<?pi {text}?>"), true),
            (format!("<![CDATA[{text}]]>"), false),
            (format!("{text}]]>"), false),
            (format!("<a x=\"{text}&amp;\"></a>"), true),
        ] {
            assert_eq!(
                lexical_checked(&s, &mut continue_work),
                Ok(expected),
                "{s:?}"
            );
        }
    }
    assert!(matches!(
        xml_literal_value("<a></a>"),
        Some(Cow::Borrowed(_))
    ));
    assert!(matches!(xml_literal_value("<a/>"), Some(Cow::Owned(_))));
}

#[test]
fn checked_estimate_counts_once_and_stops_before_a_full_scan() {
    let s = "é<x=a=".repeat(CHUNK * 4);
    let mut units = 0;
    assert_eq!(
        lexical_scratch_checked(&s, &mut |n| {
            assert!(n <= 1_024);
            units += n;
            if units >= CHUNK * 2 {
                Err("stopped")
            } else {
                Ok(())
            }
        }),
        Err("stopped"),
    );
    assert_eq!(units, CHUNK * 2);
    units = 0;
    let bound = lexical_scratch_checked(&s, &mut |n| {
        units += n;
        Ok::<_, ()>(())
    });
    assert!(bound.unwrap() > 0);
    assert_eq!(units, s.len());
    assert_eq!(
        lexical_scratch_checked("text = &amp;", &mut continue_work),
        Ok(0)
    );
}

#[test]
fn checked_recognition_stops_in_each_pass_before_late_failure() {
    let text = "é".repeat(CHUNK * 16);
    let bad_content = format!("{text}]]>");
    let bad_canonical = format!("{text}<a/>");
    let mut units = 0;
    let check = lexical_checked(&bad_content, &mut |n| {
        assert!(n <= 1_024);
        units += n;
        if units >= CHUNK * 2 {
            Err("content")
        } else {
            Ok(())
        }
    });
    assert_eq!(check, Err("content"));
    assert!(units < bad_content.len());
    let mut content_units = 0;
    let mut count = |n| {
        content_units += n;
        Ok::<_, ()>(())
    };
    let mut work = Controlled::new(&mut count).unwrap();
    let first = content(&bad_canonical, true, &mut work);
    assert_eq!(work.finish(first), Ok(Some(())));

    units = 0;
    let check = lexical_checked(&bad_canonical, &mut |n| {
        assert!(n <= 1_024);
        units += n;
        if units >= content_units + CHUNK * 2 {
            Err("canonical")
        } else {
            Ok(())
        }
    });
    assert_eq!(check, Err("canonical"));
    assert!(units < content_units + bad_canonical.len());
    assert_eq!(lexical_checked(&bad_content, &mut continue_work), Ok(false));
    assert_eq!(
        lexical_checked(&bad_canonical, &mut continue_work),
        Ok(false)
    );
}

#[derive(Default)]
struct MeasuredWork {
    visited: usize,
    stop_at: Option<usize>,
}

impl Work for MeasuredWork {
    type Error = usize;
    const CONTROLLED: bool = true;

    fn step(&mut self, units: usize) -> ParseResult<(), Self> {
        self.visited += units;
        if self.stop_at.is_some_and(|stop| self.visited >= stop) {
            return Err(work::ParseError::Stopped(self.visited));
        }
        Ok(())
    }
}

fn stopping_at(stop_at: usize) -> MeasuredWork {
    MeasuredWork {
        visited: 0,
        stop_at: Some(stop_at),
    }
}

#[test]
fn checked_scans_stop_inside_single_tokens_and_long_comparisons() {
    let n = CHUNK * 16;
    let zeros = format!("#x{}D", "0".repeat(n));
    assert_eq!(reference_character(&zeros), Some('\r'));
    assert!(matches!(
        reference_char(&zeros, &mut stopping_at(512)),
        Err(work::ParseError::Stopped(512))
    ));

    let uri = format!("http://[v1.{}]:9/n", "a".repeat(n));
    assert!(oxiri::IriRef::parse(uri.as_str()).is_ok());
    assert!(matches!(
        namespace_uri(&uri, true, &mut stopping_at(512)),
        Err(work::ParseError::Stopped(512))
    ));

    let pad = "é".repeat(n);
    let attr = format!("a x=\"{pad}\">");
    assert!(matches!(
        parse_start_tag(&attr, &mut stopping_at(1024)),
        Err(work::ParseError::Stopped(_))
    ));
    assert!(matches!(
        canonical_start_tag(
            &attr,
            &mut CanonicalScope::new::<MeasuredWork>(),
            &mut stopping_at(1024)
        ),
        Err(work::ParseError::Stopped(_)),
    ));
    let comment = format!("<!--{pad}-->");
    assert!(matches!(
        content(&comment, true, &mut stopping_at(1024)),
        Err(work::ParseError::Stopped(_))
    ));
    assert!(matches!(
        canonical(&comment, &mut stopping_at(comment.len() + 1024)),
        Err(work::ParseError::Stopped(_))
    ));

    let left = format!("{pad}a");
    let right = format!("{pad}b");
    assert!(matches!(
        stopping_at(1024).compare(&left, &right),
        Err(work::ParseError::Stopped(1024))
    ));
    let s = format!("<a {left}=\"x\" {right}=\"y\"></a>");
    assert_eq!(lexical_checked(&s, &mut continue_work), Ok(true));
}

#[test]
fn checked_tag_visits_and_scope_restoration_poll() {
    use std::fmt::Write;

    let mut tag = String::from("root");
    for i in 0..256 {
        write!(tag, " xmlns:p{i:03}=\"urn:{i:03}\"").unwrap();
    }
    for i in 0..256 {
        write!(tag, " p{i:03}:x=\"v\"").unwrap();
    }
    tag.push('>');
    let s = format!("<{tag}</root>");
    assert_eq!(lexical_checked(&s, &mut continue_work), Ok(true));

    let mut measure = MeasuredWork::default();
    let mut scope = CanonicalScope::new::<MeasuredWork>();
    assert!(canonical_start_tag(&tag, &mut scope, &mut measure).is_ok());
    let top = scope.undo.len();
    assert_eq!(top, 256);
    assert!(matches!(
        scope.restore(0, &mut stopping_at(512)),
        Err(work::ParseError::Stopped(_))
    ));
    assert!(!scope.undo.is_empty() && scope.undo.len() < top);

    let mut namespaces = XmlNamespaces::new::<MeasuredWork>(true);
    let mut open = Vec::new();
    for i in 0..256 {
        let input = if i % 2 == 0 {
            "p:a xmlns:p=\"urn:a\">"
        } else {
            "p:a xmlns:p=\"urn:b\">"
        };
        let parsed = parse_start_tag(input, &mut measure).ok().unwrap();
        open.push(namespaces.enter(&parsed, &mut measure).ok().unwrap());
    }
    let top = namespaces.undo.len();
    let mut stop = stopping_at(512);
    let stopped = open
        .into_iter()
        .rev()
        .try_for_each(|checkpoint| namespaces.restore(checkpoint, &mut stop));
    assert!(matches!(stopped, Err(work::ParseError::Stopped(_))));
    assert!(!namespaces.undo.is_empty() && namespaces.undo.len() < top);

    let parsed = parse_start_tag(&tag, &mut measure).ok().unwrap();
    let mut namespaces = XmlNamespaces::new::<MeasuredWork>(true);
    let mut stop = stopping_at(512);
    assert!(matches!(
        namespaces.enter(&parsed, &mut stop),
        Err(work::ParseError::Stopped(_))
    ));
}

#[test]
fn checked_namespace_syntax_matches_pinned_oxiri() {
    fn agrees(s: &str) {
        let expected = s.is_empty() || (s.is_ascii() && oxiri::IriRef::parse(s).is_ok());
        let expected_absolute = s.is_empty() || (s.is_ascii() && oxiri::Iri::parse(s).is_ok());
        let mut work = MeasuredWork::default();
        assert_eq!(
            namespace_uri(s, false, &mut work).is_ok(),
            expected,
            "relative {s:?}"
        );
        assert_eq!(
            namespace_uri(s, true, &mut work).is_ok(),
            expected_absolute,
            "absolute {s:?}"
        );
    }

    for authority in [
        "",
        "user@host",
        "u:p@host:80",
        "host:",
        "host:abc",
        "%41",
        "a%2",
        "[1:2:3:4:5:6:7:8]",
        "[ffff:ffff:ffff:ffff:ffff:ffff:192.192.192.192]",
        "[::]",
        "[::ffff:192.0.2.1]",
        "[::ffff:192.0.2.01]",
        "[00000::]",
        "[::]extra",
        "[v1.a:b]",
        "[VF.!$&'()*+,;=]",
        "[v.a]",
        "[v1.]",
        "[v1.a%20b]",
        "u@[::]:42",
        "a[b]",
        "a@b@c",
        "é",
        "[v1.é]",
    ] {
        for prefix in ["//", "x://"] {
            for suffix in ["", "/a%2F?", "?a/?#b?:@", "#f", "/a#", "/a#b#c"] {
                agrees(&format!("{prefix}{authority}{suffix}"));
            }
        }
    }

    let alphabet = b"a1:/?#@%20[]";
    for prefix in ["", "x:", "x://"] {
        for &a in alphabet {
            for &b in alphabet {
                for &c in alphabet {
                    agrees(&format!(
                        "{prefix}{}{}{}",
                        char::from(a),
                        char::from(b),
                        char::from(c)
                    ));
                }
            }
        }
    }
    let long = "a".repeat(CHUNK * 12);
    agrees(&format!(
        "{long}://{long}:{long}@{long}:80/{long}?{long}#{long}"
    ));
    agrees(&format!("x://[vF.{long}]:80/"));
    agrees(&format!("x://[{long}]/"));
}
