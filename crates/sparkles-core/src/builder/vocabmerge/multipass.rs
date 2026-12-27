//! Preserve the original batch number through every pass. Equal keys from
//! different batches remain adjacent until the last pass, so no intermediate
//! rank maps need to be composed. Only the final vocabulary deduplicates them.
//! Scratch files never escape this build.

use super::*;
use crate::builder::ParseDisk;

const RUN: &[u8; 8] = b"VOC-RN01";
const MAP: &[u8; 8] = b"VOC-MP01";

enum Source {
    Batch(usize),
    Run {
        path: tempfile::TempPath,
        keys: u64,
        max_key: usize,
    },
}

fn retire(sources: Vec<Source>, disk: &ParseDisk) -> Result<()> {
    for source in sources {
        if let Source::Run { path, .. } = source {
            let bytes = std::fs::metadata(&path)?.len();
            path.close()?;
            disk.release(bytes);
        }
    }
    Ok(())
}

fn cursors(
    group: &[Source],
    parts: &[Partial],
    check: &dyn Fn() -> Result<()>,
) -> Result<Vec<Cursor>> {
    let mut inputs = Vec::with_capacity(group.len());
    for src in group {
        check()?;
        let c = match src {
            Source::Batch(i) => {
                let p = &parts[*i];
                let f = Input::Sequential(File::open(&p.voc)?);
                open_cursor(f, *i, p.keys, p.max_key, Some((0, None)), check)?
            }
            Source::Run {
                path,
                keys,
                max_key,
            } => {
                let mut f = File::open(path)?;
                let mut header = [0; 8];
                f.read_exact(&mut header)?;
                if &header != RUN {
                    return Err(Error::Corrupt(
                        "unknown vocabulary merge run version".into(),
                    ));
                }
                open_cursor(Input::Sequential(f), 0, *keys, *max_key, None, check)?
            }
        };
        if let Some(c) = c {
            inputs.push(c);
        }
    }
    Ok(inputs)
}

fn compact(
    tmp: &Path,
    inputs: &mut [Cursor],
    stats: &TmpBytes,
    disk: &ParseDisk,
    check: &dyn Fn() -> Result<()>,
) -> Result<Source> {
    let (file, path) = tempfile::NamedTempFile::new_in(tmp)?.into_parts();
    let mut writer = BufWriter::with_capacity(MIB, file);
    disk.admit(RUN.len() as u64)?;
    writer.write_all(RUN)?;
    let mut prev = Vec::new();
    let mut raw = Vec::new();
    let mut comp = Vec::new();
    let mut keys = 0u64;
    let mut max_key = 0;
    tournament(inputs, None, check, |c| {
        // Leave room for the additional source varint within the decoder's
        // existing raw block bound, including for a single over-sized key.
        if raw.len() >= BLOCK_BYTES - 10 || (!raw.is_empty() && keys.is_multiple_of(BLOCK_KEYS)) {
            write_block(&mut writer, &raw, &mut comp, disk)?;
            raw.clear();
        }
        let shared = if raw.is_empty() {
            0
        } else {
            prev.iter().zip(&c.key).take_while(|(a, b)| a == b).count()
        };
        write_varint(&mut raw, shared as u64);
        write_varint(&mut raw, (c.key.len() - shared) as u64);
        raw.extend_from_slice(&c.key[shared..]);
        write_varint(&mut raw, c.part as u64);
        prev.clone_from(&c.key);
        max_key = max_key.max(c.key.len());
        keys = keys
            .checked_add(1)
            .ok_or_else(|| Error::invalid("vocabulary run overflow"))?;
        Ok(())
    })?;
    if !raw.is_empty() {
        write_block(&mut writer, &raw, &mut comp, disk)?;
    }
    writer.flush()?;
    stats.add(Tmp::VocabRanges, writer.get_ref().metadata()?.len());
    Ok(Source::Run {
        path,
        keys,
        max_key,
    })
}

// Each batch owns one bounded buffer. Flushing appends delta-coded ids and
// a 16-byte footer. Walking the links backwards fills the caller's output
// from the end without retaining a record directory or opening a file per batch.
#[derive(Default)]
struct Chain {
    end: u64,
    last: u64,
    count: u32,
    data: Vec<u8>,
}

struct Output {
    writer: BufWriter<File>,
    pos: u64,
    capacity: usize,
    disk: ParseDisk,
}

impl Chain {
    fn push(&mut self, id: u64, out: &mut Output) -> Result<()> {
        if (self.count != 0 || self.end != 0) && id <= self.last {
            return Err(bad_map());
        }
        if self.data.is_empty() {
            self.data.reserve_exact(out.capacity);
        }
        let delta = if self.count == 0 { id } else { id - self.last };
        write_varint(&mut self.data, delta);
        self.last = id;
        self.count += 1;
        if self.data.len() + 10 > out.capacity || self.count as usize == MAP_BUF {
            self.flush(out)?;
        }
        Ok(())
    }

    fn flush(&mut self, out: &mut Output) -> Result<()> {
        if self.count != 0 {
            let len = self.data.len() as u32;
            out.disk.admit(16 + u64::from(len))?;
            out.writer.write_all(&self.data)?;
            out.writer.write_all(&self.end.to_le_bytes())?;
            out.writer.write_all(&len.to_le_bytes())?;
            out.writer.write_all(&self.count.to_le_bytes())?;
            out.pos = out
                .pos
                .checked_add(16 + u64::from(len))
                .ok_or_else(bad_map)?;
            self.end = out.pos;
            self.count = 0;
            self.data.clear();
        }
        Ok(())
    }
}

fn bad_map() -> Error {
    Error::Corrupt("linked vocabulary map".into())
}

impl Maps {
    pub(super) fn read_linked(
        &self,
        mut end: u64,
        out: &mut [u64],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        let mut header = [0; 8];
        self.file.read_exact_at(&mut header, 0)?;
        if &header != MAP {
            return Err(Error::Corrupt("unknown vocabulary map version".into()));
        }
        let _tile = self
            .read_pool
            .reserve(MAP_TILE as u64)
            .map_err(memory::refused)?;
        let mut data = vec![0; MAP_TILE];
        let mut remaining = out.len();
        let mut upper = *self.starts.last().ok_or_else(bad_map)?;
        while end != 0 {
            check()?;
            let mut footer = [0; 16];
            let at = end.checked_sub(16).ok_or_else(bad_map)?;
            self.file.read_exact_at(&mut footer, at)?;
            end = u64::from_le_bytes(footer[..8].try_into().unwrap());
            let len = u32::from_le_bytes(footer[8..12].try_into().unwrap()) as usize;
            let count = u32::from_le_bytes(footer[12..].try_into().unwrap()) as usize;
            let start = at.checked_sub(len as u64).ok_or_else(bad_map)?;
            if start < MAP.len() as u64
                || end > start
                || !(1..=MAP_BUF).contains(&count)
                || count > remaining
            {
                return Err(bad_map());
            }
            let buf = data.get_mut(..len).ok_or_else(bad_map)?;
            self.file.read_exact_at(buf, start)?;
            let (mut pos, mut id) = (0, 0u64);
            let rows = &mut out[remaining - count..remaining];
            for (i, row) in rows.iter_mut().enumerate() {
                let delta = read_varint_checked(buf, &mut pos).ok_or_else(bad_map)?;
                id = id.checked_add(delta).ok_or_else(bad_map)?;
                if (i != 0 && delta == 0) || id >= upper {
                    return Err(bad_map());
                }
                *row = id;
            }
            if pos != len {
                return Err(bad_map());
            }
            upper = rows[0];
            remaining -= count;
        }
        if remaining != 0 {
            return Err(bad_map());
        }
        Ok(())
    }
}

pub(super) fn merge(
    tmp: &Path,
    parts: &[Partial],
    plan: BuildPlan,
    mut vocab: Vocabulary<'_>,
    stats: &TmpBytes,
    disk: &ParseDisk,
    check: &dyn Fn() -> Result<()>,
) -> Result<(u64, Maps)> {
    let largest = parts.iter().map(|p| p.max_key).max().unwrap_or(0);
    let per_input = (160 * 1024usize).saturating_add(largest.saturating_mul(8));
    let pool = plan.share(1280);
    let fan = (pool.saturating_sub(8 * MIB) / per_input).min(MAX_INPUTS);
    let mut sources: Vec<_> = parts
        .iter()
        .enumerate()
        .filter(|(_, p)| p.keys != 0)
        .map(|(i, _)| Source::Batch(i))
        .collect();
    if fan < sources.len().min(2) {
        return Err(memory::exceeded(
            pool,
            per_input
                .saturating_mul(sources.len().min(2))
                .saturating_add(8 * MIB),
        ));
    }
    let fan = fan.max(2);
    while sources.len() > fan {
        let mut next = Vec::with_capacity(sources.len().div_ceil(fan));
        let mut iter = sources.into_iter();
        while iter.len() > 0 {
            let group: Vec<_> = iter.by_ref().take(fan).collect();
            if group.len() == 1 {
                next.extend(group);
            } else {
                let mut inputs = cursors(&group, parts, check)?;
                next.push(compact(tmp, &mut inputs, stats, disk, check)?);
                drop(inputs);
                retire(group, disk)?;
            }
        }
        sources = next;
    }
    let mut inputs = cursors(&sources, parts, check)?;
    let capacity = (plan.share(256) / parts.len().max(1))
        .saturating_sub(128)
        .min(MAP_TILE);
    if capacity < 10 {
        return Err(memory::exceeded(
            plan.share(256),
            parts.len().saturating_mul(138),
        ));
    }
    let mut chains: Vec<Chain> = (0..parts.len()).map(|_| Chain::default()).collect();
    let path = tmp.join("vocab-map");
    let mut out = Output {
        writer: BufWriter::with_capacity(MIB, File::create(&path)?),
        pos: MAP.len() as u64,
        capacity,
        disk: disk.clone(),
    };
    disk.admit(MAP.len() as u64)?;
    out.writer.write_all(MAP)?;
    let mut last = Vec::new();
    tournament(&mut inputs, None, check, |c| {
        if vocab.len() == 0 || last != c.key {
            if c.key < last {
                return Err(Error::Corrupt("unsorted vocabulary run".into()));
            }
            vocab.push(&c.key)?;
            last.clone_from(&c.key);
        }
        chains
            .get_mut(c.part)
            .ok_or_else(bad_map)?
            .push(vocab.len() - 1, &mut out)
    })?;
    drop(inputs);
    retire(sources, disk)?;
    let mut ends = Vec::with_capacity(parts.len());
    for mut chain in chains {
        check()?;
        chain.flush(&mut out)?;
        ends.push(chain.end);
    }
    out.writer.flush()?;
    stats.add(Tmp::Maps, out.pos);
    let terms = vocab.finish()?;
    Ok((
        terms,
        Maps {
            file: Positioned::new(File::open(&path)?),
            path,
            disk: disk.clone(),
            bytes: out.pos,
            directory: Directory::Linked { ends },
            starts: vec![0, terms],
            read_pool: memory::pool(plan.share(192)),
            #[cfg(test)]
            reads: AtomicUsize::new(0),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_legacy_and_unknown_vocab_run_versions() {
        let dir = tempfile::tempdir().unwrap();
        for magic in [b"VOC-RN00", b"VOC-RN99"] {
            let path = dir.path().join("bad.run");
            std::fs::write(&path, magic).unwrap();
            let src = Source::Run {
                path: tempfile::TempPath::try_from_path(&path).unwrap(),
                keys: 1,
                max_key: 8,
            };
            let err = cursors(&[src], &[], &|| Ok(()))
                .err()
                .expect("legacy/unknown run magic must be refused");
            assert!(matches!(err, Error::Corrupt(_)), "{err}");
        }
    }
}
