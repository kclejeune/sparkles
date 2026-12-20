//! F11 §6.4. Set SPARKLES_CHUNKING_INPUT to the absolute path of an N-Triples
//! file from scripts/gen-data.py 1000000. No network or remote store is required.
use super::*;
use crate::{blob, layout};
use sparkles_core::{id::Id, io::Source, store::Store};
use std::collections::HashSet;
use std::path::Path;

#[derive(Clone, Default)]
struct Upload {
    ids: HashSet<String>,
    vocabulary: usize,
    other: usize,
}

impl Upload {
    // Count exactly the objects an empty or incrementally populated plaintext
    // repository would PUT, including headers and the raw/LZ4 selection rule.
    fn record(&mut self, plain: &[u8], vocab: bool) {
        let id = blob::blob_id(plain);
        if self.ids.insert(id.clone()) {
            let size = blob::encode_with_id(plain, id, true).bytes.len();
            if vocab {
                self.vocabulary += size;
            } else {
                self.other += size;
            }
        }
    }
}

fn measure(store: &Store, baseline: &[Upload; 3], percent: usize) -> [Upload; 3] {
    let mut uploads = baseline.clone();
    let gear = gear(Uuid::from_u128(1755), &Default::default()).unwrap();
    for upload in &mut uploads {
        upload.vocabulary = 0;
        upload.other = 0;
    }
    let capture = store.backup_capture("gate").unwrap();
    for file in &capture.files {
        if file.kind != FileKind::Immutable
            || !(file.path.ends_with(".dat") || file.path.ends_with("/vocab.off"))
        {
            continue;
        }
        let vocab = eligible(&file.path, file.kind);
        for (i, upload) in uploads.iter_mut().enumerate() {
            let mut offset = 0;
            let mut buf = vec![0; file.len.min(layout::PIECE_BYTES) as usize];
            while offset < file.len {
                let len = (file.len - offset).min(buf.len() as u64) as usize;
                file.read_exact_at(offset, &mut buf[..len]).unwrap();
                let n = match i {
                    0 => len,
                    1 => Boundaries::default().take(&buf[..len], &gear).0,
                    // Half the lengths and remove one set bit from each mask.
                    _ => {
                        let mut hash = 0_u64;
                        let end = len.min(MAX / 2);
                        (MIN / 2..=end)
                            .find(|&n| {
                                hash = (hash << 1).wrapping_add(gear[buf[n - 1] as usize]);
                                let mask = if n < AVG / 2 { MASK_SMALL } else { MASK_LARGE };
                                hash & (mask & (mask - 1)) == 0
                            })
                            .unwrap_or(end)
                    }
                };
                upload.record(&buf[..n], vocab);
                offset += n as u64;
            }
        }
    }
    for (kind, measured) in ["fixed", "cdc4", "cdc2"].into_iter().zip(&uploads) {
        println!(
            "new_terms={percent}% {kind} vocab={} other={}",
            measured.vocabulary, measured.other
        );
    }
    uploads
}

#[test]
#[ignore = "F11 upload gate needs the 10.5M input and three generation builds"]
fn compaction_upload_gate() {
    let path = std::env::var("SPARKLES_CHUNKING_INPUT").unwrap();
    let root = tempfile::tempdir_in(Path::new(&path).parent().unwrap()).unwrap();
    let store = Store::open(&root.path().join("base"), Default::default()).unwrap();
    let quads = store
        .load(&[Source::from_path(Path::new(&path), None).unwrap()])
        .unwrap();
    let vocab = store.snapshot().generation.vocab.clone();
    println!("quads={quads} terms={}", vocab.len());
    let baseline = measure(&store, &Default::default(), 0);
    let base = store.backup_capture("gate").unwrap();
    if let Some(dir) = std::env::var_os("SPARKLES_CHUNKING_SAMPLE") {
        base.write_to(Path::new(&dir)).unwrap();
    }
    for percent in [1, 10] {
        let dir = root.path().join(percent.to_string());
        base.write_to(&dir).unwrap();
        let next = Store::open(&dir, Default::default()).unwrap();
        let mut write = next.write();
        let p = write
            .lookup_key(b"<http://xmlns.com/foaf/0.1/name")
            .unwrap();
        let count = vocab.len() * percent / 100;
        for i in 0..count {
            let mut key = vocab
                .get(sparkles_core::vocab::VocabRank(i * vocab.len() / count))
                .unwrap();
            match key[0] {
                b'<' => key.push(b'~'),
                b'"' => {
                    let sep = key.iter().position(|&b| b == 0xff).unwrap();
                    key.truncate(sep);
                    key.extend_from_slice(b"~\xff");
                }
                _ => panic!("unexpected term in generated input"),
            }
            let object = write.intern_key(&key).unwrap();
            assert!(write.insert([p, p, object, Id::DEFAULT_GRAPH]).unwrap());
        }
        write.commit().unwrap();
        next.compact().unwrap();
        assert_eq!(next.snapshot().generation.vocab.len(), vocab.len() + count);
        measure(&next, &baseline, percent as usize);
    }
}
