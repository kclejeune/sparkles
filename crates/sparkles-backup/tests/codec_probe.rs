//! Compare candidate frame encodings without writing a repository zstd tag.
use sparkles_backup::{Source, blob, layout};
use sparkles_core::codec::{Codec, Level};
use std::{
    io::{Read, Write},
    path::Path,
    time::{Duration, Instant},
};

// Linux user and system CPU ticks for this single-test process. Convert
// with getconf CLK_TCK on the measurement host.
#[cfg(target_os = "linux")]
fn cpu_ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    stat.rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .skip(11)
        .take(2)
        .map(|n| n.parse::<u64>().unwrap())
        .sum()
}

#[test]
#[ignore = "needs sparkles-core/zstd and SPARKLES_CHUNKING_SAMPLE from compaction_upload_gate"]
fn repository_codec_probe() {
    let sample = std::env::var("SPARKLES_CHUNKING_SAMPLE").unwrap();
    let sample = Path::new(&sample);
    let source = Source::from_closed_dir(sample).unwrap();
    assert!(Codec::Zstd.supported());
    for codec in [Codec::Lz4, Codec::Zstd, Codec::Zstd, Codec::Lz4] {
        let dir = tempfile::tempdir_in(sample.parent().unwrap()).unwrap();
        #[cfg(target_os = "linux")]
        let start_cpu = cpu_ticks();
        let mut encoded = Duration::ZERO;
        let mut restored = Duration::ZERO;
        let mut total = 0;
        let mut uploaded = 0;
        let mut seen = std::collections::HashSet::new();
        for (i, file) in source.files.iter().enumerate() {
            let mut target = std::fs::File::create(dir.path().join(i.to_string())).unwrap();
            for (offset, n) in blob::pieces(file.len, layout::PIECE_BYTES) {
                let mut plain = vec![0; n as usize];
                file.read_exact_at(offset, &mut plain).unwrap();
                let id = blob::blob_id(&plain);
                let start = Instant::now();
                let mut frame = Vec::with_capacity(plain.len() / 2);
                let mut writer = codec.writer(&mut frame, Some(Level(3)), 1).unwrap();
                writer.write_all(&plain).unwrap();
                writer.finish().unwrap();
                let compress = !plain.is_empty() && frame.len() * 10 <= plain.len() * 9;
                let (payload, selected) = if compress {
                    (&frame, codec)
                } else {
                    (&plain, Codec::None)
                };
                if seen.insert(id.clone()) {
                    uploaded += blob::HEADER_LEN + payload.len();
                    encoded += start.elapsed();
                }
                total += plain.len();
                let start = Instant::now();
                let mut copy = Vec::with_capacity(plain.len());
                selected
                    .reader(payload.as_slice(), Some(n))
                    .unwrap()
                    .read_to_end(&mut copy)
                    .unwrap();
                assert_eq!(blob::blob_id(&copy), id);
                target.write_all(&copy).unwrap();
                restored += start.elapsed();
                assert_eq!(copy, plain);
            }
            let start = Instant::now();
            target.sync_all().unwrap();
            restored += start.elapsed();
        }
        #[cfg(target_os = "linux")]
        println!("{codec} round_trip_cpu_ticks={}", cpu_ticks() - start_cpu);
        println!(
            "{codec} logical={total} uploaded={uploaded} encode={encoded:?} decode_verify_write_sync={restored:?}"
        );
    }
}
