//! Replays the seeds of the fuzz target in `fuzz/` (see its README.md), and reads batches
//! that are damaged at every byte.

#[path = "../fuzz/src/checks.rs"]
mod checks;
// The library sets a global allocator of its own, so the replay does not count allocations.
#[path = "../../sparkles-io/tests/support/corpus.rs"]
mod corpus;

use corpus::{on_small_stack, replay, write_seed};
use oxrdf::{BlankNode, Literal, NamedNode, Term, Triple};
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

/// Triple terms nested as deep as the harness goes decode on a small stack, and every
/// prefix of one is refused.
#[test]
fn nested_triple_terms_read_and_their_prefixes_do_not() {
    on_small_stack(|| {
        let deep = nested(checks::MAX_TRIPLE_TAGS);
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
