use super::*;
use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};
use std::io::Write;

const BATCH: usize = 16384;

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
    let build = |path: &Path, threads, limit, bytes, force_wide| {
        let dir = tempfile::tempdir().unwrap();
        let opts = BuildOptions {
            batch_quads: Some(BATCH),
            sort_mem_quads: Some(limit),
            hot_key_bytes: Some(0),
            threads,
            memory_budget: Some(bytes),
            vocab_codec: Some(VocabCodec::Front),
            ..Default::default()
        };
        let messages = Arc::new(Mutex::new(Vec::new()));
        let log = messages.clone();
        let builder = Builder::new(dir.path(), opts)
            .unwrap()
            .with_progress(Arc::new(move |s| log.lock().push(s.to_owned())));
        builder
            .add_source(&Source::from_path(path, None).unwrap())
            .unwrap();
        {
            let mut batches = builder.batches.lock();
            assert!(batches.len() >= 20);
            if force_wide {
                // One batch without packed rows widens the sort of every batch.
                batches[0].narrow = false;
                batches[0].triple = false;
            }
        }
        let dispatch = builder.dispatch.clone();
        let meta = builder.finish_format6(uuid::Uuid::from_u128(1), 1).unwrap();
        let width = if force_wide { 32 } else { 16 };
        let messages = messages.lock();
        assert!(
            messages.contains(&format!("sorting with {width}-byte keys")),
            "{messages:?}"
        );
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
        ((digests, manifest, packed), dispatch)
    };
    let (reference, dispatch) = build(&plain, 1, 320_000, 4 << 30, false);
    assert_eq!(dispatch.sort_pool.load(Ordering::Relaxed), 0);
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
    for (path, force_wide) in [(&plain, false), (&gzip, false), (&plain, true)] {
        // Every chunk but the last holds more than the limit less one batch,
        // however the parsers divide the rows. That gives at most three chunks
        // here, so one has at least 90,000 distinct rows and derives its PSO run
        // on the expanded pool. Three runs are too few for a range merge.
        let (got, d) = build(path, 16, 131_072, 4 << 30, force_wide);
        assert_eq!(got, reference);
        assert!(d.derived.load(Ordering::Relaxed) > 0);
        assert_eq!(d.sort_pool.load(Ordering::Relaxed), 16);
        assert_eq!(d.range_merges.load(Ordering::Relaxed), 0);
        // Between 9 and 15 runs exceed the eight-reader limit and need no
        // compaction, so all four orders merge by range. Their chunks are too
        // small to derive PSO.
        let (got, d) = build(path, 16, 38_912, 5 << 30, force_wide);
        assert_eq!(got, reference);
        assert_eq!(d.derived.load(Ordering::Relaxed), 0);
        assert_eq!(d.sort_pool.load(Ordering::Relaxed), 16);
        assert_eq!(d.range_merges.load(Ordering::Relaxed), 4);
        assert!(d.range_splits.load(Ordering::Relaxed) >= 4);
        assert_eq!(d.merge_pool.load(Ordering::Relaxed), 16);
    }
    let (got, d) = build(&plain, 16, 65536, 128 << 20, false);
    assert_eq!(got, reference);
    assert_eq!(d.sort_pool.load(Ordering::Relaxed), 1);
    assert_eq!(d.range_merges.load(Ordering::Relaxed), 0);
}

#[test]
fn an_interrupt_during_pso_derivation_stops_the_build() {
    let dir = tempfile::tempdir().unwrap();
    let opts = BuildOptions {
        batch_quads: Some(BATCH),
        sort_mem_quads: Some(131_072),
        threads: 4,
        memory_budget: Some(4 << 30),
        ..Default::default()
    };
    let builder = Builder::new(dir.path(), opts).unwrap();
    let dispatch = builder.dispatch.clone();
    let seen = dispatch.clone();
    let builder = builder.with_interrupt(Arc::new(move || {
        if seen.scatters.load(Ordering::Relaxed) > 0 {
            return Err(Error::Cancelled);
        }
        Ok(())
    }));
    let mut encoder = builder.encoder(builder.new_scope());
    for i in 0..200_000i64 {
        encoder
            .push_slots([
                Slot::Id(Id::from_i64(i).unwrap()),
                Slot::Id(Id::from_i64(i % 7).unwrap()),
                Slot::Id(Id::from_i64(i).unwrap()),
                Slot::Id(Id::DEFAULT_GRAPH),
            ])
            .unwrap();
    }
    encoder.finish().unwrap();
    assert!(matches!(
        builder.finish_format6(uuid::Uuid::from_u128(1), 1),
        Err(Error::Cancelled)
    ));
    // The SPO sort is the only one, and no PSO run was written.
    assert_eq!(dispatch.scatters.load(Ordering::Relaxed), 1);
    assert_eq!(dispatch.sorts.load(Ordering::Relaxed), 1);
    assert_eq!(dispatch.derived.load(Ordering::Relaxed), 0);
    assert!(!dir.path().join("meta.json").exists());
}
