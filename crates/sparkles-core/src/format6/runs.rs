//! The `lsm` format. A run holds canonical SPOG transitions and six sorted u32
//! projections. Cuts are local to this seed, independent of the WAL sequence.
use super::*;
use crate::id::Id;
use memmap2::Mmap;
use std::{
    io::{BufWriter, Write},
    sync::{Arc, LazyLock, Weak},
};

pub(crate) const VERSION: u32 = 7;
pub(crate) const READER: u32 = 20;
pub(crate) const FEATURE: &str = "delta-runs-v1";
/// Opt-in experimental writer switch (`SPARKLES_INDEX_FORMAT=lsm`, or the older
/// `SPARKLES_FORMAT7_LSM=1`, Unix only), read at process startup. Enabling it permanently raises the written generation's on-disk
/// `minimumReader` to 20 ([`READER`]).
pub(crate) static WRITE: LazyLock<bool> = LazyLock::new(|| {
    cfg!(unix)
        && (std::env::var_os("SPARKLES_FORMAT7_LSM").as_deref() == Some(std::ffi::OsStr::new("1"))
            || crate::builder::IndexFormat::process_default() == crate::builder::IndexFormat::Lsm)
});
const HEADER: usize = 72;
const ROW: usize = 33;
pub(crate) const MAX_RUNS: usize = 4;
const MAX_ROWS: usize = 1 << 22;

pub(super) fn check_version(version: u32) -> Result<()> {
    if version != 1 {
        return Err(Error::Unsupported(format!(
            "lsm run layout version {version}"
        )));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Layout {
    pub version: u32,
    #[serde(deserialize_with = "uuid")]
    pub seed: Uuid,
    pub seed_rows: u64,
    pub cut: u64,
    pub runs: Vec<Run>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Run {
    pub owner: Origin,
    pub first: u64,
    pub last: u64,
    pub inserts: u32,
    pub deletes: u32,
    pub file: File,
}

/// Reject unknown nested versions before replication cleanup or WAL repair.
/// A linked generation may have only a link descriptor in its local directory.
pub(crate) fn preflight(root: &Path, dir: &Path) -> Result<()> {
    use std::io::Read;
    let path = dir.join("meta.json");
    let info = path.symlink_metadata()?;
    if !info.is_file() || info.len() > LIMIT {
        return Err(bad("invalid meta.json"));
    }
    let bytes = std::fs::read(path)?;
    let version = crate::builder::index_meta_version(&bytes, "meta.json")?;
    if version < VERSION {
        return Ok(());
    }
    let meta = crate::builder::parse_index_meta(&bytes, "meta.json", None)?;
    if crate::commit::read_dataset_versions(root)?.is_none_or(|v| v.minimum_reader < READER) {
        return Err(bad("lsm requires dataset reader 20"));
    }
    let layout = meta
        .directory
        .as_ref()
        .and_then(|d| d.layout.as_ref())
        .ok_or_else(|| bad("missing run layout"))?;
    for run in &layout.runs {
        let path = dir.join(run.name());
        let info = path.symlink_metadata()?;
        if !info.is_file() || info.len() != run.file.bytes {
            return Err(bad("invalid run file"));
        }
        let mut header = [0; HEADER];
        std::fs::File::open(path)?.read_exact(&mut header)?;
        check_version(u32::from_le_bytes(header[8..12].try_into().unwrap()))?;
        if header[..] != run.header(layout.seed) {
            return Err(bad("run header"));
        }
    }
    Ok(())
}

impl Layout {
    pub fn seed(seed: Uuid, seed_rows: u64) -> Self {
        Self {
            version: 1,
            seed,
            seed_rows,
            cut: 0,
            runs: vec![],
        }
    }

    pub fn validate(&self, m: &IndexMeta) -> Result<()> {
        check_version(self.version)?;
        if self.runs.len() > MAX_RUNS {
            return Err(bad("too many immutable runs"));
        }
        let mut cut = 0;
        let mut rows = self.seed_rows;
        for r in &self.runs {
            if r.first <= cut
                || r.first > r.last
                || r.last > self.cut
                || r.owner.slot != 0
                || r.owner.build == self.seed
                || r.len() == 0
                || r.len() > MAX_ROWS
                || r.file.bytes != encoded_size(r.len())
            {
                return Err(bad("run bounds or size"));
            }
            rows = rows
                .checked_sub(r.deletes.into())
                .and_then(|n| n.checked_add(r.inserts.into()))
                .ok_or_else(|| bad("run count overflow"))?;
            cut = r.last;
        }
        if rows != m.quads {
            return Err(bad("logical run count"));
        }
        Ok(())
    }

    // Allow small seeds to amortize a flush. Bound both the working set
    // and the write amplification of a later consolidation.
    pub fn fits(&self, d: &Directory, extra: usize) -> bool {
        let budget = Perm::ALL
            .iter()
            .flat_map(|p| d.permutations.get(*p))
            .fold(0u64, |n, r| n.saturating_add(r.dat.bytes))
            / 8;
        let rows = self
            .runs
            .iter()
            .fold(extra, |n, r| n.saturating_add(r.len()));
        rows <= MAX_ROWS && encoded_size(rows) + (MAX_RUNS * HEADER) as u64 <= budget.max(1 << 20)
    }
}
fn encoded_size(n: usize) -> u64 {
    (HEADER + n * (ROW + 6 * 4)) as u64
}

impl Run {
    pub fn name(&self) -> String {
        format!("{}.bin", self.owner.stem("run"))
    }
    pub fn len(&self) -> usize {
        (u64::from(self.inserts) + u64::from(self.deletes)) as usize
    }
    fn header(&self, seed: Uuid) -> Vec<u8> {
        let mut b = Vec::with_capacity(HEADER);
        b.extend_from_slice(b"SPKRUN01");
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(seed.as_bytes());
        b.extend_from_slice(self.owner.build.as_bytes());
        b.extend_from_slice(&self.first.to_le_bytes());
        b.extend_from_slice(&self.last.to_le_bytes());
        b.extend_from_slice(&self.inserts.to_le_bytes());
        b.extend_from_slice(&self.deletes.to_le_bytes());
        b
    }
}

// A hard link changes ctime. Key this cache by the immutable descriptors
// and the actual files (including mtime), and keep no reader alive for it.
// Metered cold opens still perform their own admission and validation.
#[cfg(unix)]
pub(crate) fn vocabulary(dir: &Path, d: &Directory) -> Result<Arc<crate::vocab::Vocab>> {
    use crate::vocab::Vocab;
    use std::os::unix::fs::MetadataExt;
    type Cache = std::collections::HashMap<[u8; 32], Weak<Vocab>>;
    static CACHE: LazyLock<parking_lot::Mutex<Cache>> = LazyLock::new(Default::default);
    let mut hash = Sha256::new();
    hash.update([d.shift]);
    hash.update(serde_json::to_vec(&d.partitions).map_err(|_| bad("vocabulary identity"))?);
    for (name, _) in d
        .files()
        .into_iter()
        .filter(|(name, _)| name.starts_with("v-"))
    {
        let info = match dir.join(&name).symlink_metadata() {
            Ok(m) => m,
            Err(e) if name.ends_with(".num") && e.kind() == std::io::ErrorKind::NotFound => {
                hash.update([0]);
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        hash.update([1]);
        for n in [
            info.dev(),
            info.ino(),
            info.len(),
            info.mtime() as u64,
            info.mtime_nsec() as u64,
        ] {
            hash.update(n.to_le_bytes());
        }
    }
    let id: [u8; 32] = hash.finalize().into();
    if let Some(v) = CACHE.lock().get(&id).and_then(Weak::upgrade) {
        return Ok(v);
    }
    let v = Arc::new(Vocab::open_partitioned(dir, d, &mut crate::budgeted::Unlimited)?.value);
    let mut cache = CACHE.lock();
    cache.retain(|_, v| v.strong_count() != 0);
    cache.insert(id, Arc::downgrade(&v));
    Ok(v)
}

pub(crate) struct Mapped {
    pub validated: parking_lot::Mutex<(Weak<crate::vocab::Vocab>, bool)>,
    pub uid: u64,
    pub descriptor: Run,
    seed: Uuid,
    data: Arc<Mmap>,
    modified: Option<std::time::SystemTime>,
}
static LIVE: parking_lot::Mutex<Vec<Weak<Mapped>>> = parking_lot::Mutex::new(Vec::new());

impl Mapped {
    pub fn open(
        dir: &Path,
        seed: Uuid,
        r: &Run,
        check: impl Fn() -> Result<()>,
    ) -> Result<Arc<Self>> {
        let path = dir.join(r.name());
        let data = mappings::acquire(&path, &r.file, false)?;
        let modified = path.metadata()?.modified().ok();
        if modified.is_some()
            && let Some(view) = LIVE.lock().iter().filter_map(Weak::upgrade).find(|v| {
                Arc::ptr_eq(&v.data, &data)
                    && v.modified == modified
                    && v.seed == seed
                    && v.descriptor == *r
            })
        {
            return Ok(view);
        }
        if data.len() as u64 != encoded_size(r.len()) || &data[..8] != b"SPKRUN01" {
            return Err(bad("run length or magic"));
        }
        check_version(u32::from_le_bytes(data[8..12].try_into().unwrap()))?;
        let mut sha = Sha256::new();
        for chunk in data.chunks(65536) {
            check()?;
            sha.update(chunk);
        }
        if data[..HEADER] != r.header(seed) || key_hex(&sha.finalize()) != r.file.sha256 {
            return Err(bad("run header or digest"));
        }
        let view = Arc::new(Self {
            validated: Default::default(),
            uid: crate::index::next_uid(),
            descriptor: r.clone(),
            seed,
            data,
            modified,
        });
        let mut added = 0;
        for perm in Perm::ALL {
            let mut previous = None;
            for i in 0..r.len() {
                if i.is_multiple_of(4096) {
                    check()?;
                }
                let pos = view.ordinal(perm, i);
                if pos as usize >= r.len() {
                    return Err(bad("run ordinal"));
                }
                let key = view.key(perm, pos);
                if previous.replace(key).is_some_and(|k| k >= key) {
                    return Err(bad("run projection order"));
                }
                if perm == Perm::Spo {
                    for (pos, word) in key.into_iter().enumerate() {
                        if let Some(reason) = crate::check::id_problem(Id(word), pos, None, None) {
                            return Err(bad(&reason));
                        }
                    }
                    match view.data[HEADER + i * ROW + 32] {
                        0 => (),
                        1 => added += 1,
                        _ => return Err(bad("run opcode")),
                    }
                }
            }
        }
        if added != r.inserts {
            return Err(bad("run operation counts"));
        }
        let mut live = LIVE.lock();
        live.retain(|w| w.strong_count() != 0);
        live.push(Arc::downgrade(&view));
        Ok(view)
    }
    pub fn ordinal(&self, perm: Perm, i: usize) -> u32 {
        if perm == Perm::Spo {
            return i as u32;
        }
        let at = HEADER + (ROW + 4 * (perm.index() - 1)) * self.descriptor.len() + 4 * i;
        u32::from_le_bytes(self.data[at..at + 4].try_into().unwrap())
    }
    pub fn key(&self, perm: Perm, pos: u32) -> Key {
        let at = HEADER + ROW * pos as usize;
        perm.order().map(|c| {
            let off = at + 8 * c;
            u64::from_le_bytes(self.data[off..off + 8].try_into().unwrap())
        })
    }
    pub fn insert(&self, pos: u32) -> bool {
        self.data[HEADER + ROW * pos as usize + 32] == 1
    }
}

// Adjacent transitions alternate. Equal keys cancel only when their
// operations are opposite. This preserves the transition from the older cut.
pub(crate) fn consolidate(
    a: &Mapped,
    b: &Mapped,
    check: &dyn Fn() -> Result<()>,
) -> Result<Vec<(Key, bool)>> {
    fn rows(r: &Mapped) -> impl Iterator<Item = (Key, bool)> + '_ {
        (0..r.descriptor.len()).map(move |i| (r.key(Perm::Spo, i as u32), r.insert(i as u32)))
    }
    let mut left = rows(a).peekable();
    let mut right = rows(b).peekable();
    let mut out = Vec::with_capacity(a.descriptor.len() + b.descriptor.len());
    while let (Some(&(x, op)), Some(&(y, next))) = (left.peek(), right.peek()) {
        check()?;
        match x.cmp(&y) {
            std::cmp::Ordering::Less => out.push(left.next().unwrap()),
            std::cmp::Ordering::Greater => out.push(right.next().unwrap()),
            std::cmp::Ordering::Equal => {
                if op == next {
                    return Err(bad("non-alternating transitions"));
                }
                left.next();
                right.next();
            }
        }
    }
    out.extend(left);
    out.extend(right);
    Ok(out)
}

pub(crate) fn write(
    build: &writer::Build<'_>,
    seed: Uuid,
    first: u64,
    last: u64,
    rows: &[(Key, bool)],
) -> Result<Run> {
    if rows.is_empty() || rows.len() > MAX_ROWS {
        return Err(bad("run row limit"));
    }
    let inserts = rows.iter().filter(|(_, op)| *op).count() as u32;
    let mut r = Run {
        owner: build.origin(Uuid::new_v4(), 0)?,
        first,
        last,
        inserts,
        deletes: rows.len() as u32 - inserts,
        file: File {
            bytes: 0,
            sha256: String::new(),
        },
    };
    let path = build.dir.join(r.name());
    let mut file = BufWriter::new(fs::File::create_new(&path)?);
    file.write_all(&r.header(seed))?;
    for (i, (key, op)) in rows.iter().enumerate() {
        if i.is_multiple_of(4096) {
            (build.interrupt)()?;
        }
        for word in key {
            file.write_all(&word.to_le_bytes())?;
        }
        file.write_all(&[u8::from(*op)])?;
    }
    let mut ordinals: Vec<_> = (0..rows.len() as u32).collect();
    for perm in Perm::ALL.into_iter().skip(1) {
        (build.interrupt)()?;
        ordinals.sort_unstable_by_key(|&i| perm.order().map(|c| rows[i as usize].0[c]));
        for &i in &ordinals {
            file.write_all(&i.to_le_bytes())?;
        }
    }
    file.flush()?;
    file.get_ref().sync_all()?;
    drop(file);
    r.file = File::read(&path, build.interrupt)?;
    Ok(r)
}
