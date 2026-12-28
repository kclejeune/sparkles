//! Replays the seeds of the fuzz target in `fuzz/` (see its README.md), and reads batches
//! that are damaged at every byte.

#[path = "../fuzz/src/checks.rs"]
mod checks;
// The library sets a global allocator of its own, so the replay does not count allocations.
#[path = "../../sparkles-io/tests/support/corpus.rs"]
mod corpus;

use corpus::{on_small_stack, replay, write_seed};
use oxrdf::{BlankNode, Literal, NamedNode, Term, Triple};
use sparkles::nesting::MAX_TRIPLE_TERMS;
use sparkles_ffi::encode::{self, Item, Reader};
use std::path::{Path, PathBuf};

fn seeds() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/seeds/ffi_reader")
}

#[test]
fn reader_corpus() {
    replay(&seeds(), checks::reader, 512);
}

fn nested(levels: usize) -> Term {
    let p = NamedNode::new_unchecked("urn:p");
    let mut term = Term::from(NamedNode::new_unchecked("urn:o"));
    for _ in 0..levels {
        term = Triple::new(p.clone(), p.clone(), term).into();
    }
    term
}

fn written(terms: &[Term]) -> Vec<u8> {
    let mut out = Vec::new();
    for t in terms {
        encode::write_term(&mut out, t, &|_| None);
    }
    out
}

/// The error of the first item of `bytes`, for which the harness gives the same answer.
fn refusal(bytes: &[u8]) -> String {
    let e = checks::reader(bytes).unwrap_err();
    let item = Reader::new(bytes, &|_| None).item().unwrap_err();
    assert_eq!(e, item.to_string());
    e
}

/// Triple terms nested up to the limit decode on a small stack, and every prefix of one is
/// refused. One more level is refused.
#[test]
fn triple_terms_nest_up_to_the_limit() {
    assert_eq!(MAX_TRIPLE_TERMS, 256);
    on_small_stack(|| {
        let deep = nested(MAX_TRIPLE_TERMS);
        let bytes = written(std::slice::from_ref(&deep));
        checks::reader(&bytes).unwrap();
        assert_eq!(
            Reader::new(&bytes, &|_| None).item().unwrap(),
            Item::Term(deep)
        );
        for end in 1..bytes.len() {
            assert!(
                Reader::new(&bytes[..end], &|_| None).item().is_err(),
                "a prefix of {end} bytes reads"
            );
        }
        let e = refusal(&written(&[nested(MAX_TRIPLE_TERMS + 1)]));
        assert!(e.contains("nesting limit"), "{e}");
    });
}

/// A long malformed run of triple terms is refused without a stack that grows with it.
#[test]
fn long_malformed_triple_terms_are_refused() {
    on_small_stack(|| {
        let tags = vec![encode::TRIPLE; 1 << 20];
        assert!(refusal(&tags).contains("subject"));
        let open = [encode::TRIPLE, encode::IRI, 1, b's', encode::IRI, 1, b'p'];
        let unclosed = open.repeat(100_000);
        assert!(refusal(&unclosed).contains("nesting limit"));
        // within the limit, with a tag that no object has after the last level
        let mut wrong_object = open.repeat(MAX_TRIPLE_TERMS);
        wrong_object.push(encode::DEFAULT_GRAPH);
        assert!(refusal(&wrong_object).contains("tag"));
        // each level is complete but for its predicate
        let no_predicate = [encode::TRIPLE, encode::IRI, 1, b's'].repeat(100_000);
        assert!(refusal(&no_predicate).contains("predicate"));
    });
}

/// A batch of shallow terms with hundreds of bytes equal to the tag of a triple term.
fn many_tag_bytes() -> Vec<u8> {
    let tag = char::from(encode::TRIPLE).to_string();
    let mut terms = vec![
        Literal::new_simple_literal(tag.repeat(600)).into(),
        // strings of eight bytes, whose length is the byte
        Literal::new_simple_literal(tag.repeat(8)).into(),
    ];
    terms.extend((0..300).map(|_| nested(1)));
    written(&terms)
}

#[test]
fn shallow_batches_may_hold_many_bytes_equal_to_the_triple_tag() {
    let batch = many_tag_bytes();
    assert!(batch.iter().filter(|b| **b == encode::TRIPLE).count() > 900);
    on_small_stack(move || {
        checks::reader(&batch).unwrap();
        let mut reader = Reader::new(&batch, &|_| None);
        let mut items = 0;
        while !reader.at_end() {
            reader.item().unwrap();
            items += 1;
        }
        assert_eq!(items, 302);
    });
}

/// Writes the seeds. Run it by name after changing the encoding: `mbx test --manifest-path
/// crates/sparkles-ffi/Cargo.toml --test decoder_corpus -- --ignored write_seeds`.
#[test]
#[ignore = "rewrites the tracked seeds"]
fn write_seeds() {
    let iri = NamedNode::new_unchecked("http://example.org/s");
    let mut batch = written(&[
        iri.clone().into(),
        BlankNode::new_unchecked("known").into(),
        Literal::new_simple_literal("plain \u{e9}\u{1f980}").into(),
        Literal::new_language_tagged_literal_unchecked("chat", "fr").into(),
        Literal::new_directional_language_tagged_literal_unchecked(
            "text",
            "ar",
            oxrdf::BaseDirection::Rtl,
        )
        .into(),
        Literal::new_typed_literal("42", NamedNode::new_unchecked(encode::DATATYPES[0])).into(),
        Literal::new_typed_literal("x", NamedNode::new_unchecked("http://example.org/d")).into(),
        nested(3),
    ]);
    batch.extend([
        encode::NONE,
        encode::DEFAULT_GRAPH,
        encode::UNION_GRAPH,
        encode::REPEAT,
        0,
        encode::REPEAT,
        7,
    ]);
    let dir = seeds();
    write_seed(&dir, "valid-every-tag", &batch);
    write_seed(&dir, "valid-nested", &written(&[nested(20)]));
    write_seed(&dir, "valid-nested-256", &written(&[nested(256)]));
    write_seed(&dir, "refused-nested-257", &written(&[nested(257)]));
    write_seed(&dir, "valid-tag-bytes", &many_tag_bytes());
    write_seed(
        &dir,
        "valid-iris",
        &written(&[iri.clone().into(), iri.into()]),
    );
    let refused: [(&str, &[u8]); 8] = [
        ("refused-repeat", &[encode::REPEAT, 0]),
        ("refused-tag", &[12]),
        (
            "refused-string-length",
            &[encode::IRI, 0xff, 0xff, 0xff, 0xff, 0x0f, b'a'],
        ),
        (
            "refused-long-length",
            &[
                encode::STRING,
                0x80,
                0x80,
                0x80,
                0x80,
                0x80,
                0x80,
                0x80,
                0x80,
                0x80,
                0x02,
            ],
        ),
        ("refused-utf8", &[encode::STRING, 2, 0xc3, 0x28]),
        ("refused-datatype", &[encode::COMMON, 1, b'1', 200]),
        (
            "refused-literal-subject",
            &[encode::TRIPLE, encode::STRING, 1, b'a'],
        ),
        (
            "refused-truncated-triple",
            &[encode::TRIPLE, encode::IRI, 1, b'a', encode::IRI, 1, b'b'],
        ),
    ];
    for (name, bytes) in refused {
        write_seed(&dir, name, bytes);
    }
}
