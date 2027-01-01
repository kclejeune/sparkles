use super::*;
use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};
use std::io::Write;

#[test]
fn multi_batch_permutation_digests() {
    let input = tempfile::tempdir().unwrap();
    let plain = input.path().join("data.nq");
    let gzip = input.path().join("data.nq.gz");
    let mut data = Vec::new();
    for i in 0..320_000u64 {
        let j = i % 270_001;
        let p = if j % 2 == 0 { 0 } else { j % 101 };
        let s = if j % 37 == 0 {
            "_:shared".to_string()
        } else {
            format!("<urn:s{}>", j % 8191)
        };
        let g = if j % 7 == 0 {
            String::new()
        } else {
            format!("<urn:g{}>", j % 11)
        };
        writeln!(data, "{s} <urn:p{p}> <urn:o{}> {g} .", j * 97 % 4093).unwrap();
    }
    std::fs::write(&plain, &data).unwrap();
    let mut encoder = GzEncoder::new(std::fs::File::create(&gzip).unwrap(), Compression::fast());
    encoder.write_all(&data).unwrap();
    encoder.finish().unwrap();
    let build = |path: &Path, threads, limit, bytes| {
        let dir = tempfile::tempdir().unwrap();
        let opts = BuildOptions {
            batch_quads: Some(16384),
            sort_mem_quads: Some(limit),
            hot_key_bytes: Some(0),
            threads,
            memory_budget: Some(bytes),
            vocab_codec: Some(VocabCodec::Front),
            ..Default::default()
        };
        let builder = Builder::new(dir.path(), opts).unwrap();
        builder
            .add_source(&Source::from_path(path, None).unwrap())
            .unwrap();
        assert!(builder.batches.lock().len() >= 20);
        let meta = builder.finish_format6(uuid::Uuid::from_u128(1), 1).unwrap();
        assert_eq!(meta.quads, 270_001);
        let packed = meta.has_feature(FEATURE_BP128);
        let directory = meta.directory.unwrap();
        directory.verify(dir.path(), true, || Ok(())).unwrap();
        let manifest = std::fs::read_to_string(dir.path().join("meta.json"))
            .unwrap()
            .replace(&directory.build.to_string(), "BUILD")
            .replace(&meta.created, "CREATED");
        let digests = directory
            .files()
            .into_iter()
            .map(|(_, f)| f.sha256.clone())
            .collect::<Vec<_>>();
        (digests, manifest, packed)
    };
    let reference = build(&plain, 1, 320_000, 4 << 30);
    // Pin the concatenated SHA-256 digests in directory order from the
    // unoptimized writer. Verify actual bytes above, excluding only the
    // build-specific names, UUID and creation time from the comparison.
    let (digests, _, packed) = &reference;
    assert_eq!(digests.len(), 27);
    if !packed {
        assert_eq!(
            crate::format6::key_hex(&Sha256::digest(digests.concat())),
            "c722af9714a07a93edeb28a186381c40e495f664af5d8196b1028ea2c20706e6"
        );
    }
    for path in [&plain, &gzip] {
        // Exercise the threaded cursors and stable PSO distribution, then
        // exceed the eight-reader limit for a parallel range merge.
        assert_eq!(build(path, 16, 65536, 4 << 30), reference);
        assert_eq!(build(path, 16, 32768, 5 << 30), reference);
    }
    assert_eq!(build(&plain, 16, 65536, 128 << 20), reference);
}
