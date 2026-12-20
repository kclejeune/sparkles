//! Measure just the RDF reverse mapping, excluding fixture generation.
use oxrdf::{NamedNode, Triple};
use sparkles_owl::{ReadOptions, read, vocab as v};
use std::time::Instant;

fn main() {
    let n: usize = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "100000".into())
        .parse()
        .unwrap();
    let class = |i| NamedNode::new_unchecked(format!("https://example.org/taxonomy/C{i:08}"));
    let mut triples = Vec::with_capacity(2 * n);
    for i in 0..n {
        triples.push(Triple::new(
            class(i),
            NamedNode::new_unchecked(v::RDF_TYPE),
            NamedNode::new_unchecked(v::OWL_CLASS),
        ));
        if i > 0 {
            triples.push(Triple::new(
                class(i),
                NamedNode::new_unchecked(v::RDFS_SUB_CLASS_OF),
                class((i - 1) / 4),
            ));
        }
    }
    let start = Instant::now();
    let o = read::read_graph(
        triples,
        ReadOptions {
            terminology_only: true,
            ..Default::default()
        },
    );
    let elapsed = start.elapsed();
    assert_eq!(o.len(), 2 * n - 1);
    assert!(o.unmapped.is_empty());
    println!(
        "{} triples, {elapsed:?}, {:.0} ns/triple, {} retained bytes",
        o.len(),
        elapsed.as_nanos() as f64 / o.len() as f64,
        o.retained_bytes()
    );
}
