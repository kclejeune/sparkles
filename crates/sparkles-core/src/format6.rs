//! The generation directory. Names are derived from physical identities, never
//! accepted from the manifest as paths.
use crate::{
    Error,
    budgeted::{BudgetControl, Control},
    builder::{IndexMeta, VocabCodec},
    index::{Key, Perm},
};
use serde::{
    Deserialize, Serialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fmt, fs, io::Read, path::Path};
use uuid::Uuid;
type Result<T, E = Error> = std::result::Result<T, E>;

pub(crate) mod mappings;
pub(crate) mod runs;
pub(crate) mod writer;
pub const LIMIT: u64 = 64 << 20;
pub const READER: u32 = 15;
pub(crate) const BP128_READER: u32 = 18;
pub(crate) const DEFAULT_GSPO_READER: u32 = 19;
pub const VERSION: u32 = 6;

/// When a build of a base that holds only the default graph omits physical GSPO and
/// projects it from SPO. A generation written that way needs reader 19
/// ([`DEFAULT_GSPO_READER`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DefaultGspo {
    /// The first partitioned build of a new dataset. Later builds keep its choice, and a
    /// dataset that a reader of partitioned bases before 19 may open stays readable by it.
    New,
    /// Every build, which also converts partitioned bases with physical GSPO.
    Always,
    /// Only builds that replace a base whose GSPO is virtual already.
    Never,
}

/// The writer setting `SPARKLES_FORMAT6_DEFAULT_GSPO`, read once per process: `1` is
/// [`DefaultGspo::Always`], `0` is [`DefaultGspo::Never`] and unset is
/// [`DefaultGspo::New`].
pub(crate) static DEFAULT_GSPO: std::sync::LazyLock<DefaultGspo> = std::sync::LazyLock::new(|| {
    let Some(value) = std::env::var_os("SPARKLES_FORMAT6_DEFAULT_GSPO") else {
        return DefaultGspo::New;
    };
    match value.to_str() {
        Some("1") => DefaultGspo::Always,
        Some("0") => DefaultGspo::Never,
        _ => {
            tracing::warn!(
                target: "sparkles::store",
                "SPARKLES_FORMAT6_DEFAULT_GSPO must be 0 or 1, using the default"
            );
            DefaultGspo::New
        }
    }
});

/// Whether every build prefers virtual GSPO, and so converts existing bases.
pub(crate) static WRITE_DEFAULT_GSPO: std::sync::LazyLock<bool> =
    std::sync::LazyLock::new(|| *DEFAULT_GSPO == DefaultGspo::Always);

/// Whether the first partitioned build of a dataset prefers virtual GSPO.
pub(crate) fn new_base_prefers_virtual_gspo() -> bool {
    *DEFAULT_GSPO != DefaultGspo::Never || *runs::WRITE
}

pub(crate) fn bad(reason: &str) -> Error {
    Error::Corrupt(format!("index directory: {reason}"))
}

// Consume even unrecognised extensions. Serde's IgnoredAny and Value both lose
// evidence of duplicate names. MapAccess has already unescaped each name.
pub(crate) struct Header(pub u32, bool, bool);
struct Unique;
impl<'de> Visitor<'de> for Unique {
    type Value = Unique;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("JSON with unique object keys")
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Self, A::Error> {
        while a.next_element::<Unique>()?.is_some() {}
        Ok(self)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Self, A::Error> {
        let mut seen = HashSet::new();
        while let Some(key) = a.next_key::<String>()? {
            if !seen.insert(key) {
                return Err(de::Error::custom("duplicate JSON key"));
            }
            a.next_value::<Unique>()?;
        }
        Ok(self)
    }
}
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Unique)
    }
}
impl<'de> Deserialize<'de> for Header {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Top;
        impl<'de> Visitor<'de> for Top {
            type Value = Header;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("index metadata")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Header, A::Error> {
                let mut seen = HashSet::new();
                let mut version = None;
                while let Some(key) = a.next_key::<String>()? {
                    if key == "format_version" {
                        version = Some(a.next_value::<u32>()?)
                    } else {
                        a.next_value::<Unique>()?;
                    }
                    if !seen.insert(key) {
                        return Err(de::Error::custom("duplicate JSON key"));
                    }
                }
                version
                    .map(|v| Header(v, seen.contains("features"), seen.contains("layout")))
                    .ok_or_else(|| de::Error::custom("format_version is missing or not a u32"))
            }
        }
        d.deserialize_map(Top)
    }
}

pub(crate) fn parse<C: BudgetControl>(
    bytes: &[u8],
    label: &str,
    by: Option<&str>,
    control: &mut C,
) -> Result<crate::store::cold::Loaded<IndexMeta>> {
    if bytes.len() as u64 > LIMIT {
        return Err(bad("meta.json exceeds 64 MiB"));
    }
    let h = control.json::<Header>(bytes, "meta.json")?;
    control.release(h.charge);
    crate::formats::INDEX.check(label, h.value.0, by)?;
    if !h.value.1 {
        return Err(bad("features is missing"));
    }
    if h.value.0 == runs::VERSION {
        #[derive(Deserialize)]
        struct Probe {
            layout: LayoutVersion,
        }
        #[derive(Deserialize)]
        struct LayoutVersion {
            version: u32,
        }
        let probe = control.json::<Probe>(bytes, "lsm layout")?;
        control.release(probe.charge);
        runs::check_version(probe.value.layout.version)?;
    }
    let mut loaded = control.json::<IndexMeta>(bytes, "meta.json")?;
    let meta = &mut loaded.value;
    crate::builder::check_features(label, &meta.features, by)?;
    let layered = meta.format_version == runs::VERSION;
    if layered != h.value.2 || layered != meta.has_feature(runs::FEATURE) {
        return Err(bad("lsm requires layout and delta-runs-v1 together"));
    }
    if meta.format_version == VERSION || layered {
        let directory = meta
            .directory
            .as_ref()
            .ok_or_else(|| bad("missing or invalid partitioned directory"))?;
        directory.validate(meta)?;
    } else {
        if meta.has_feature(crate::builder::FEATURE_DEFAULT_GSPO) {
            return Err(bad("default-gspo-v1 requires partitioned"));
        }
        if meta.has_feature(crate::builder::FEATURE_BP128) {
            return Err(bad("bp128-columns requires partitioned"));
        }
        meta.directory = None;
    }
    Ok(loaded)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub bytes: u64,
    pub sha256: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    #[serde(deserialize_with = "uuid")]
    pub dataset: Uuid,
    pub generation: u32,
    #[serde(deserialize_with = "uuid")]
    pub build: Uuid,
    pub slot: u32,
}
pub(crate) fn uuid<'de, D: de::Deserializer<'de>>(d: D) -> Result<Uuid, D::Error> {
    let s = String::deserialize(d)?;
    Uuid::parse_str(&s)
        .ok()
        .filter(|u| !u.is_nil() && u.to_string() == s)
        .ok_or_else(|| de::Error::custom("invalid build or dataset UUID"))
}
fn present<'de, D: de::Deserializer<'de>>(d: D) -> Result<Option<File>, D::Error> {
    File::deserialize(d).map(Some)
}
/// A member that is present must name a codec. An `Option` would read `null` as an absent
/// member, and the derived enum also reads the map `{"fsst":null}`.
fn codec_name<'de, D: de::Deserializer<'de>>(d: D) -> Result<Option<VocabCodec>, D::Error> {
    let name = String::deserialize(d)?;
    name.parse().map(Some).map_err(de::Error::custom)
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Partition {
    pub owner: Origin,
    pub first: String,
    pub last: String,
    pub terms: u64,
    pub first_id: u64,
    pub last_id: u64,
    pub grid_start: u64,
    pub grid_count: u64,
    pub exceptions: u64,
    pub codec: VocabCodec,
    pub dat: File,
    pub off: File,
    pub idx: File,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub fsst: Option<File>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub num: Option<File>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub ids: Option<File>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Range {
    pub owner: Origin,
    // Omitted in legacy directories. Each range keeps its codec when linked.
    #[serde(default, skip_serializing_if = "Codec::legacy")]
    pub codec: Codec,
    pub first: Key,
    pub last: Key,
    pub rows: u64,
    pub blocks: u32,
    pub dat: File,
    pub meta: File,
    pub seg: File,
}
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permutations {
    pub spo: Vec<Range>,
    pub sop: Vec<Range>,
    pub pso: Vec<Range>,
    pub pos: Vec<Range>,
    pub osp: Vec<Range>,
    pub ops: Vec<Range>,
    pub gspo: Vec<Range>,
}
impl Permutations {
    pub(crate) fn outputs(&mut self) -> impl Iterator<Item = (Perm, &mut Vec<Range>)> {
        Perm::ALL.into_iter().zip([
            &mut self.spo,
            &mut self.sop,
            &mut self.pso,
            &mut self.pos,
            &mut self.osp,
            &mut self.ops,
            &mut self.gspo,
        ])
    }

    pub fn get(&self, p: Perm) -> &[Range] {
        match p {
            Perm::Spo => &self.spo,
            Perm::Sop => &self.sop,
            Perm::Pso => &self.pso,
            Perm::Pos => &self.pos,
            Perm::Osp => &self.osp,
            Perm::Ops => &self.ops,
            Perm::Gspo => &self.gspo,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Directory {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) layout: Option<runs::Layout>,
    #[serde(deserialize_with = "uuid")]
    pub build: Uuid,
    pub shift: u8,
    pub partitions: Vec<Partition>,
    /// The codec that a vocabulary without partitions was built with, when it is not
    /// the default. It keeps the codec of an emptied dataset for its next build. The
    /// `fsst-vocab` feature cannot say so, since it promises an FSST-coded partition.
    /// Readers that do not know the member ignore it and take the default.
    #[serde(
        default,
        deserialize_with = "codec_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) empty_vocab_codec: Option<VocabCodec>,
    pub permutations: Permutations,
    pub stats: File,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub stats_binary: Option<File>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub patterns_file: Option<File>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub reifiers_file: Option<File>,
}
impl Origin {
    pub fn stem(&self, kind: &str) -> String {
        format!("{kind}-{}-{:08x}", self.build.simple(), self.slot)
    }
}
fn hex(s: &str) -> bool {
    !s.is_empty()
        && s.len().is_multiple_of(2)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
pub fn key_hex(bytes: &[u8]) -> String {
    use fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(s, "{b:02x}").unwrap();
    }
    s
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    #[default]
    #[serde(skip)]
    Lz4,
    #[serde(rename = "BP01")]
    Bp01,
    // Keep unknown names visible to validation even though IndexMeta
    // flattens an optional directory and can discard a serde error.
    #[serde(other)]
    Unsupported,
}

impl Codec {
    fn legacy(&self) -> bool {
        *self == Self::Lz4
    }
}

impl Directory {
    /// The codec of the partitions, which one build writes alike and a partial build
    /// inherits, or the recorded one when there are none.
    pub(crate) fn vocab_codec(&self) -> VocabCodec {
        if self.partitions.iter().any(|p| p.codec == VocabCodec::Fsst) {
            return VocabCodec::Fsst;
        }
        self.empty_vocab_codec.unwrap_or_default()
    }

    /// The bytes that the boxed directory owns, independently of the opened
    /// vocabulary, range mappings and run views. The sum is checked, and the caller
    /// admits it, so an open can keep its parse allowance until the total is known.
    pub(crate) fn retained_bytes(&self, control: &impl Control) -> Result<u64> {
        let mut total = size_of::<Self>() as u64;
        let mut add = |count: usize, size: usize| -> Result<()> {
            control.check(0)?;
            total = count
                .checked_mul(size)
                .and_then(|bytes| total.checked_add(bytes as u64))
                .ok_or_else(|| control.refused())?;
            Ok(())
        };
        for file in [
            Some(&self.stats),
            self.stats_binary.as_ref(),
            self.patterns_file.as_ref(),
            self.reifiers_file.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            add(file.sha256.capacity(), 1)?;
        }
        if let Some(layout) = &self.layout {
            add(layout.runs.capacity(), size_of::<runs::Run>())?;
            for run in &layout.runs {
                add(run.file.sha256.capacity(), 1)?;
            }
        }
        add(self.partitions.capacity(), size_of::<Partition>())?;
        for p in &self.partitions {
            add(p.first.capacity(), 1)?;
            add(p.last.capacity(), 1)?;
            for file in [
                Some(&p.dat),
                Some(&p.off),
                Some(&p.idx),
                p.fsst.as_ref(),
                p.num.as_ref(),
                p.ids.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                add(file.sha256.capacity(), 1)?;
            }
        }
        let perms = &self.permutations;
        for ranges in [
            &perms.spo,
            &perms.sop,
            &perms.pso,
            &perms.pos,
            &perms.osp,
            &perms.ops,
            &perms.gspo,
        ] {
            add(ranges.capacity(), size_of::<Range>())?;
            for range in ranges {
                for file in [&range.dat, &range.meta, &range.seg] {
                    add(file.sha256.capacity(), 1)?;
                }
            }
        }
        Ok(total)
    }

    fn has_packed_ranges(&self) -> bool {
        Perm::ALL.into_iter().any(|p| {
            self.permutations
                .get(p)
                .iter()
                .any(|r| r.codec == Codec::Bp01)
        })
    }

    pub(crate) fn reader(&self) -> u32 {
        if self.layout.is_some() {
            runs::READER
        } else if self.has_packed_ranges() {
            BP128_READER
        } else if self.stats_binary.is_some() {
            crate::builder::binary::READER
        } else {
            READER
        }
    }

    // A partial build can inherit packed ranges even with the writer disabled.
    pub(crate) fn set_codec_feature(&self, m: &mut IndexMeta) {
        use crate::builder::FEATURE_BP128;
        m.features.retain(|f| f != FEATURE_BP128);
        if self.has_packed_ranges() {
            m.features.push(FEATURE_BP128.into());
        }
    }

    pub fn validate(&self, m: &IndexMeta) -> Result<()> {
        use crate::builder::{FEATURE_FSST_VOCAB, FEATURE_VOCAB_DIGEST};
        let virtual_gspo = m.has_feature(crate::builder::FEATURE_DEFAULT_GSPO);
        let packed = m.has_feature(crate::builder::FEATURE_BP128);
        if self.layout.is_some() != (m.format_version == runs::VERSION)
            || self.layout.is_some() != m.has_feature(runs::FEATURE)
        {
            return Err(bad("inconsistent run layout"));
        }
        if self.shift > 59
            || m.terms >= 1 << 60
            || (m.terms == 0 && self.shift != 0)
            || crate::access::parse_rfc3339_ms(&m.created).is_none()
            || !m.has_feature(FEATURE_VOCAB_DIGEST)
            || m.has_feature(FEATURE_FSST_VOCAB)
                != self.partitions.iter().any(|p| p.codec == VocabCodec::Fsst)
            || m.features.len()
                != 1 + usize::from(m.has_feature(FEATURE_FSST_VOCAB))
                    + usize::from(packed)
                    + usize::from(virtual_gspo)
                    + usize::from(self.layout.is_some())
        {
            return Err(bad("shift, date or features"));
        }
        if self.empty_vocab_codec.is_some() && !self.partitions.is_empty() {
            return Err(bad("empty vocabulary codec with partitions"));
        }
        if m.patterns
            .as_ref()
            .filter(|p| p.format != 0)
            .map(|p| p.bytes)
            != self.patterns_file.as_ref().map(|f| f.bytes)
            || m.reifiers.as_ref().filter(|p| p.bytes > 0).map(|p| p.bytes)
                != self.reifiers_file.as_ref().map(|f| f.bytes)
        {
            return Err(bad("derived file descriptors"));
        }
        let mut owners = std::collections::HashMap::new();
        let mut slots = HashSet::new();
        let mut claim = |o: &Origin, k: &'static str| -> Result<()> {
            let pair = (o.dataset, o.generation);
            if owners.insert(o.build, pair).is_some_and(|old| old != pair)
                || !slots.insert((o.build, k, o.slot))
            {
                return Err(bad("duplicate slot or conflicting origin"));
            }
            Ok(())
        };
        if let Some(layout) = &self.layout {
            layout.validate(m)?;
            for run in &layout.runs {
                claim(&run.owner, "run")?;
            }
        }
        let (mut terms, mut grid) = (0u64, 1u64);
        for (i, p) in self.partitions.iter().enumerate() {
            claim(&p.owner, "v")?;
            if p.terms == 0
                || p.grid_count.checked_add(p.exceptions) != Some(p.terms)
                || p.grid_start != grid
                || p.ids.is_some() != (p.exceptions > 0)
                || p.fsst.is_some() != (p.codec == VocabCodec::Fsst)
                || !hex(&p.first)
                || !hex(&p.last)
                || p.first > p.last
                || p.first_id == 0
                || p.last_id >= 1 << 60
                || p.first_id > p.last_id
                || (i > 0
                    && (self.partitions[i - 1].last >= p.first
                        || self.partitions[i - 1].last_id >= p.first_id))
            {
                return Err(bad("partition order, bounds or counts"));
            }
            terms = terms
                .checked_add(p.terms)
                .filter(|n| *n <= m.terms)
                .ok_or_else(|| bad("partition terms"))?;
            grid += p.grid_count;
        }
        if terms != m.terms || grid > (1 << 60) >> self.shift {
            return Err(bad("grid or vocabulary size"));
        }
        let mut has_packed_ranges = false;
        for perm in Perm::ALL {
            let ranges = self.permutations.get(perm);
            if virtual_gspo && perm == Perm::Gspo {
                if !ranges.is_empty() {
                    return Err(bad("virtual GSPO has physical ranges"));
                }
                continue;
            }
            let mut rows = 0u64;
            for (i, r) in ranges.iter().enumerate() {
                if virtual_gspo
                    && (r.first[3] != crate::id::Id::DEFAULT_GRAPH.0
                        || r.last[3] != crate::id::Id::DEFAULT_GRAPH.0)
                {
                    return Err(bad("non-default range fence with virtual GSPO"));
                }
                claim(&r.owner, perm.name())?;
                match r.codec {
                    Codec::Unsupported => return Err(bad("unsupported range codec version")),
                    Codec::Bp01 => has_packed_ranges = true,
                    Codec::Lz4 => {}
                }
                if r.rows == 0
                    || r.blocks == 0
                    || r.rows > u64::from(r.blocks) * crate::index::BLOCK_ROWS as u64
                    || r.meta.bytes != u64::from(r.blocks) * crate::index::META_BYTES as u64
                    || r.first > r.last
                    || (i > 0 && ranges[i - 1].last >= r.first)
                {
                    return Err(bad("range order, bounds or counts"));
                }
                rows = rows
                    .checked_add(r.rows)
                    .ok_or_else(|| bad("row overflow"))?;
            }
            if rows != self.layout.as_ref().map_or(m.quads, |l| l.seed_rows) {
                return Err(bad("permutation row count"));
            }
        }
        if packed != has_packed_ranges || (packed && self.shift == 0) {
            return Err(bad(
                "range codec disagrees with shift or bp128-columns feature",
            ));
        }
        for (_, f) in self.files() {
            if f.bytes == 0 || f.sha256.len() != 64 || !hex(&f.sha256) {
                return Err(bad("file length or digest"));
            }
        }
        Ok(())
    }
    pub fn files(&self) -> Vec<(String, &File)> {
        let mut files = vec![("stats.json".into(), &self.stats)];
        if let Some(layout) = &self.layout {
            files.extend(layout.runs.iter().map(|r| (r.name(), &r.file)));
        }
        if let Some(f) = &self.stats_binary {
            files.push(("stats.bin".into(), f))
        }
        if let Some(f) = &self.patterns_file {
            files.push(("patterns.bin".into(), f))
        }
        if let Some(f) = &self.reifiers_file {
            files.push(("reifiers.bin".into(), f))
        }
        for p in &self.partitions {
            let stem = p.owner.stem("v");
            for (ext, f) in [
                ("dat", Some(&p.dat)),
                ("off", Some(&p.off)),
                ("idx", Some(&p.idx)),
                ("fsst", p.fsst.as_ref()),
                ("num", p.num.as_ref()),
                ("ids", p.ids.as_ref()),
            ] {
                if let Some(f) = f {
                    files.push((format!("{stem}.{ext}"), f))
                }
            }
        }
        for perm in Perm::ALL {
            for r in self.permutations.get(perm) {
                let stem = r.owner.stem(perm.name());
                for (ext, f) in [("dat", &r.dat), ("meta", &r.meta), ("seg", &r.seg)] {
                    files.push((format!("{stem}.{ext}"), f))
                }
            }
        }
        files
    }
    pub fn verify(&self, dir: &Path, full: bool, check: impl FnMut() -> Result<()>) -> Result<()> {
        self.verify_with(dir, full, check, |_, pin| {
            if full {
                pin.open()?;
            }
            Ok(())
        })
    }

    pub(crate) fn verify_with(
        &self,
        dir: &Path,
        full: bool,
        mut check: impl FnMut() -> Result<()>,
        mut cold: impl FnMut(&str, crate::store::tier::PinnedRange) -> Result<()>,
    ) -> Result<()> {
        let files = self.files();
        let names: HashSet<_> = files.iter().map(|(name, _)| name.as_str()).collect();
        #[cfg(unix)]
        let mut inodes = HashSet::new();
        for entry in fs::read_dir(dir)? {
            check()?;
            let entry = entry?;
            let os = entry.file_name();
            let Some(name) = os.to_str() else { continue };
            if name.ends_with(".tier") {
                crate::store::tier::verify_evidence(self, dir, name)?;
                continue;
            }
            let Some((kind, _)) = name.split_once('-') else {
                continue;
            };
            if (matches!(kind, "v" | "run") || Perm::ALL.iter().any(|p| p.name() == kind))
                && !names.contains(name)
                && !name.ends_with(".tmp")
            {
                return Err(bad(&format!("undeclared member {name}")));
            }
        }
        for (name, f) in files {
            check()?;
            let path = dir.join(&name);
            let derived =
                matches!(name.as_str(), "patterns.bin" | "reifiers.bin") || name.ends_with(".num");
            let md = match fs::symlink_metadata(&path) {
                Ok(md) => md,
                Err(e) if !full && derived && e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        && name.ends_with(".dat")
                        && !name.starts_with("v-") =>
                {
                    cold(
                        &name,
                        crate::store::tier::verify_evidence(self, dir, &name)?,
                    )?;
                    continue;
                }
                Err(e) => return Err(bad(&format!("{name}: {e}"))),
            };
            if !md.is_file() {
                return Err(bad(&format!("not a regular file: {name}")));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if !inodes.insert((md.dev(), md.ino())) {
                    return Err(bad("aliased generation members"));
                }
            }
            if !full && derived {
                continue;
            }
            if md.len() != f.bytes
                || ((full || name == "stats.json") && *f != File::read(&path, &mut check)?)
            {
                return Err(bad(&format!("invalid {name}")));
            }
        }
        Ok(())
    }
}
impl File {
    pub(crate) fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.len() as u64,
            sha256: key_hex(&Sha256::digest(bytes)),
        }
    }

    pub fn read(path: &Path, mut check: impl FnMut() -> Result<()>) -> Result<Self> {
        let mut input = fs::File::open(path)?;
        let mut sha = Sha256::new();
        let mut buf = [0; 16384];
        let mut bytes = 0;
        loop {
            check()?;
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            sha.update(&buf[..n]);
            bytes += n as u64;
        }
        Ok(Self {
            bytes,
            sha256: key_hex(&sha.finalize()),
        })
    }
}

/// Streaming SHA-256 + byte-length tee around an append-only output writer,
/// avoiding a second pass over the written file on disk in [`writer::Build::install_hashed`].
pub(crate) struct HashingWriter<W> {
    inner: W,
    hash: Sha256,
    bytes: u64,
}

impl<W> HashingWriter<W> {
    pub(crate) fn new(inner: W) -> Self {
        Self {
            inner,
            hash: Sha256::new(),
            bytes: 0,
        }
    }

    pub(crate) fn finish(self) -> (W, File) {
        (
            self.inner,
            File {
                bytes: self.bytes,
                sha256: key_hex(&self.hash.finalize()),
            },
        )
    }
}

impl<W: std::io::Write> std::io::Write for HashingWriter<W> {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hash.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }

    #[inline]
    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.inner.write_all(buf)?;
        self.hash.update(buf);
        self.bytes += buf.len() as u64;
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
