use sparkles_core::vector::PredicateVectors;

#[test]
fn predicate_vectors_supports_literals_and_exhaustive_patterns() {
    let vectors = PredicateVectors {
        by_dim: Default::default(),
        malformed: 2,
        bytes: 0,
    };
    let PredicateVectors {
        by_dim,
        malformed,
        bytes,
    } = vectors;
    assert!(by_dim.is_empty());
    assert_eq!((malformed, bytes), (2, 0));
}

#[test]
fn predicate_vectors_supports_exhaustive_public_slice_variants() {
    use sparkles_core::vector::persist::Slice;
    let data = Slice::<u64>::default();
    match data {
        Slice::Owned(v) => assert!(v.is_empty()),
        Slice::Mapped(_) => panic!("unexpected backing"),
    }
}
