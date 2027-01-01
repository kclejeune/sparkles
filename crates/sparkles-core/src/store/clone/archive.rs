//! Portable clones. The digest covers the magic, header, length-prefixed
//! blocks of whole RDF Thrift statements, end marker and quad count.
use super::*;
use crate::builder::Builder;
use crate::jena_formats::{DecodeError, JenaFormat, RdfWriter};
use crate::sparql::pool::QueryPool;
use crate::store::{DefinitionFile, definitions};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

const MAGIC: &[u8; 8] = b"SPKX\0\0\0\x01";
pub(super) const MAX_BLOCK: usize = crate::formats::MAX_SETTINGS_BYTES as usize;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Header {
    source: ForkedFrom,
    branch_id: uuid::Uuid,
    version: u64,
    generation: String,
    timestamp_ms: i64,
    next_bnode: u64,
    next_ordinal: u64,
    quads: u64,
    graphs: u64,
    prefixes: BTreeMap<String, String>,
    settings: BTreeMap<String, String>,
    views: BTreeMap<String, (u32, String)>,
}

const INDEX_SETTINGS: [&str; 3] = [
    "text.json",
    crate::geo::CONFIG_FILE,
    crate::vector::config::CONFIG_FILE,
];

pub(super) fn settings() -> impl Iterator<Item = &'static str> {
    crate::guard::config::FILES
        .into_iter()
        .chain([
            crate::stored::FILE,
            crate::stored_mappings::FILE,
            crate::algo::catalog::FILE,
            "graphql.json",
            "cypher.json",
            "gate.json",
            crate::store::DESCRIBE_FILE,
            crate::store::AGGREGATE_ERRORS_FILE,
            crate::store::SERVICE_CACHE_FILE,
        ])
        .chain(INDEX_SETTINGS)
}

fn write_block(out: &mut impl Write, hash: &mut Sha256, data: &[u8]) -> Result<()> {
    if data.len() > MAX_BLOCK {
        return Err(Error::invalid("archive block exceeds 64 MiB"));
    }
    let length = (data.len() as u32).to_be_bytes();
    out.write_all(&length)?;
    out.write_all(data)?;
    hash.update(length);
    hash.update(data);
    Ok(())
}

// Pay for both the wire bytes and the decoded statement or owned metadata.
// Small map entries have much more overhead per byte than a Thrift block.
fn read_block(
    input: &mut impl Read,
    hash: &mut Sha256,
    pool: Option<&Arc<QueryPool>>,
    metadata: bool,
) -> Result<(Vec<u8>, Option<sparkles_budget::MemoryLease>)> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let size = u32::from_be_bytes(length) as usize;
    if size > MAX_BLOCK {
        return Err(Error::invalid("archive block exceeds 64 MiB"));
    }
    let requested = size as u64 * if metadata { 32 } else { 4 };
    let lease = pool
        .filter(|_| size != 0)
        .map(|pool| {
            pool.work_parent().reserve(requested).map_err(|_| {
                Error::BudgetExceeded(crate::error::Budget {
                    kind: crate::error::BudgetKind::ServerMemory,
                    limit: pool.capacity(),
                    requested,
                })
            })
        })
        .transpose()?;
    let mut data = vec![0; size];
    input.read_exact(&mut data)?;
    hash.update(length);
    hash.update(&data);
    Ok((data, lease))
}

impl Store {
    /// Stream a complete, unfiltered snapshot. A failed transfer has no valid trailer.
    pub fn export_archive(&self, mut out: impl Write, opts: &CloneOptions) -> Result<()> {
        if opts.graphs.is_some() || !opts.exclude_graphs.is_empty() {
            return Err(Error::invalid("archives require the complete dataset"));
        }
        let cap = self.clone_capture(opts, SettingsScope::Archive, None)?;
        if cap.activated.is_some() || !cap.managed.is_empty() || cap.sources.is_some() {
            return Err(Error::unsupported(
                "archive transfer of managed or provenance-bearing data",
            ));
        }
        let configuration = cap
            .settings
            .files
            .into_iter()
            .map(|(file, bytes)| {
                String::from_utf8(bytes)
                    .map_err(|_| Error::invalid(format!("{file} is not UTF-8")))
                    .map(|text| (file, text))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        definitions::check_all(&cap.definitions)?;
        let mut views = BTreeMap::new();
        for d in cap.definitions {
            if d.kind != "view" {
                return Err(Error::unsupported(
                    "archive transfer of non-runnable definitions or proposals",
                ));
            }
            let body =
                std::str::from_utf8(&d.bytes).map_err(|_| Error::invalid("non-UTF-8 view"))?;
            views.insert(d.path, (d.format, body.to_owned()));
        }
        let snap = cap.snap;
        let header = Header {
            source: ForkedFrom {
                id: self.owner_dataset_id(),
                seq: snap.commit,
            },
            branch_id: self.branch_id(),
            version: snap.version,
            generation: snap.generation.name.clone(),
            timestamp_ms: self.clone_root_time(&snap),
            next_bnode: cap.next_bnode,
            next_ordinal: self.branching.next_ordinal.load(Ordering::Relaxed).max(1),
            quads: snap.len(),
            graphs: snap.distinct_first(Perm::Gspo)?.len() as u64,
            prefixes: cap.prefixes,
            settings: configuration,
            views,
        };
        let mut hash = Sha256::new();
        out.write_all(MAGIC)?;
        hash.update(MAGIC);
        write_block(
            &mut out,
            &mut hash,
            &serde_json::to_vec(&header).map_err(|e| Error::invalid(e.to_string()))?,
        )?;
        let mut block = Vec::new();
        let mut count = 0u64;
        snap.for_each_quad(|ids| {
            if count.is_multiple_of(1024) {
                check_control(opts)?;
            }
            let q = snap
                .quad_to_terms(ids)
                .ok_or_else(|| Error::Corrupt("undecodable export quad".into()))?;
            let mut writer = RdfWriter::new(JenaFormat::Thrift, &mut block);
            writer.quad(&q)?;
            writer.finish()?;
            if block.len() >= 1 << 20 {
                write_block(&mut out, &mut hash, &block)?;
                block.clear();
            }
            count += 1;
            Ok(())
        })?;
        if count != header.quads {
            return Err(Error::Corrupt("inconsistent export count".into()));
        }
        if !block.is_empty() {
            write_block(&mut out, &mut hash, &block)?;
        }
        check_control(opts)?;
        write_block(&mut out, &mut hash, &[])?;
        hash.update(count.to_be_bytes());
        out.write_all(&count.to_be_bytes())?;
        out.write_all(&hash.finalize())?;
        out.flush()?;
        Ok(())
    }

    /// Rebuild an archive under a private directory. Only a verified, complete
    /// generation may replace the absent or empty destination.
    pub fn import_archive(
        input: impl Read,
        dst: &Path,
        options: &StoreOptions,
        opts: &CloneOptions,
    ) -> Result<CloneReport> {
        Self::import_archive_with(input, dst, options, opts, None, || Ok(()))
    }

    /// A server supplies the catalog's shared pool and closes admission to
    /// cancellation before the first externally visible change.
    #[doc(hidden)]
    pub fn import_archive_with(
        mut input: impl Read,
        dst: &Path,
        options: &StoreOptions,
        opts: &CloneOptions,
        pool: Option<&Arc<QueryPool>>,
        before_publish: impl FnOnce() -> Result<()>,
    ) -> Result<CloneReport> {
        let started = std::time::Instant::now();
        check_control(opts)?;
        if opts.control.is_some() {
            return Err(Error::invalid("an archive carries no job records"));
        }
        options.build.check_index_format()?;
        let parent = dst
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if dst.try_exists()? && std::fs::read_dir(dst)?.next().is_some() {
            return Err(Error::Conflict("archive destination is not empty".into()));
        }
        let mut magic = [0; 8];
        input.read_exact(&mut magic)?;
        if magic[..4] != MAGIC[..4] {
            return Err(Error::invalid(
                "not a Sparkles archive (missing SPKX signature)",
            ));
        }
        if &magic != MAGIC {
            let version = u32::from_be_bytes(magic[4..].try_into().unwrap());
            return Err(Error::unsupported(format!(
                "unsupported SPKX archive version {version}"
            )));
        }
        let mut hash = Sha256::new();
        hash.update(magic);
        let (block, _metadata) = read_block(&mut input, &mut hash, pool, true)?;
        let h: Header =
            serde_json::from_slice(&block).map_err(|e| Error::invalid(e.to_string()))?;
        drop(block);
        if h.source.id.is_nil()
            || h.branch_id.is_nil()
            || h.next_bnode >= Id::LOCAL_BNODE_BIT
            || crate::branch::bnode_ordinal(h.next_bnode) >= h.next_ordinal
            || !(1..=u16::MAX as u64 + 1).contains(&h.next_ordinal)
            || h.settings.keys().any(|n| !settings().any(|file| n == file))
        {
            return Err(Error::invalid("invalid archive metadata"));
        }
        if crate::branch::advance_bnode(h.next_bnode).is_none() {
            return Err(Error::invalid("archive blank node range exhausted"));
        }
        let views: Vec<_> = h
            .views
            .into_iter()
            .map(|(path, (format, s))| DefinitionFile {
                kind: "view",
                path,
                format,
                bytes: s.into_bytes().into(),
            })
            .collect();
        definitions::check_all(&views)?;
        let tmp = tempfile::Builder::new()
            .prefix(".archive-")
            .tempdir_in(parent)?;
        let dir = tmp.path();
        let name = "gen-0001";
        let gen_dir = dir.join(name);
        let mut build = options.build.clone();
        build.first_bnode = h.next_bnode;
        let interrupt = opts.clone();
        let builder = Builder::admitted(&gen_dir, build, pool)?
            .with_interrupt(Arc::new(move || check_control(&interrupt)));
        builder.add_prefixes(h.prefixes.clone());
        let mut encoder = builder.archive_encoder(h.next_ordinal);
        let mut count = 0u64;
        loop {
            check_control(opts)?;
            let (block, _credit) = read_block(&mut input, &mut hash, pool, false)?;
            if block.is_empty() {
                break;
            }
            let mut failure = None;
            let result = sparkles_io::jena_formats::read_archive_block(&block, &mut |q| {
                count += 1;
                if count > h.quads {
                    return Err(DecodeError("archive count exceeded".into()));
                }
                encoder.push_quad(&q).map_err(|e| {
                    failure = Some(e);
                    DecodeError("archive build failed".into())
                })
            });
            if let Some(e) = failure {
                return Err(e);
            }
            result.map_err(|e| Error::invalid(e.to_string()))?;
        }
        let mut total = [0; 8];
        let mut digest = [0; 32];
        input.read_exact(&mut total)?;
        input.read_exact(&mut digest)?;
        hash.update(total);
        if count != h.quads
            || count != u64::from_be_bytes(total)
            || digest[..] != hash.finalize()[..]
            || input.read(&mut [0])? != 0
        {
            return Err(Error::invalid(
                "archive count, digest or end marker mismatch",
            ));
        }
        encoder.flush()?;
        drop(encoder);
        let id = uuid::Uuid::new_v4();
        let forced = *crate::format6::WRITE_DEFAULT_GSPO || *crate::format6::runs::WRITE;
        let format = options
            .build
            .index_format
            .unwrap_or_else(crate::builder::IndexFormat::process_default);
        let meta = if forced || format != crate::builder::IndexFormat::Flat {
            builder.finish_format6(id, 1)?
        } else {
            builder.finish()?
        };
        if meta.quads != count {
            return Err(Error::invalid("archive contains duplicate quads"));
        }
        let now = commit::now_ms().max(h.timestamp_ms);
        let root = root_commit(now, count, 1);
        let mut dataset = commit::clone_dataset_file_bytes(id, now, h.source);
        dataset = commit::with_reader(
            &dataset,
            meta.required_reader(gen_dir.join("stats.bin").try_exists()?),
        )?;
        write_atomic(&dir.join("dataset.json"), &dataset)?;
        // Keep the fork pointer compatible with other clones. The informational
        // origin also identifies the branch whose sequence number it names.
        let origin = serde_json::json!({
            "originFormat": 1, "clonedAt": crate::builder::now_rfc3339(),
            "source": {"name": h.source.id.to_string(), "id": h.source.id,
                "branchId": h.branch_id, "version": h.version,
                "generation": h.generation, "quads": h.quads},
            "forkedFrom": h.source, "inferences": "copy", "method": "rebuild",
        });
        write_atomic(
            &dir.join("origin.json"),
            &serde_json::to_vec_pretty(&origin).expect("origin serializes"),
        )?;
        write_synced(
            &gen_dir.join("commit.json"),
            &commit::gen_commit_bytes(id, "clone", &root),
        )?;
        crate::store::wal::create(&gen_dir.join("wal.log"), crate::store::wal::PLAIN_VERSION)?;
        sync_dir(&gen_dir)?;
        Catalog::create(&dir.join("commits.bin"), id, root)?;
        write_atomic(
            &dir.join("prefixes.json"),
            &serde_json::to_vec_pretty(&h.prefixes).expect("prefixes serialize"),
        )?;
        // Opening a configured index can start workers that retain generation
        // files after the verifier closes. Windows then refuses the directory
        // rename. Leave index startup to the first open at the published path.
        let mut settings = h.settings;
        for (file, value) in
            settings.extract_if(.., |name, _| !INDEX_SETTINGS.contains(&name.as_str()))
        {
            write_atomic(&dir.join(file), value.as_bytes())?;
        }
        definitions::write_all(dir, &views, Some("cloned"))?;
        if h.next_ordinal > 1 {
            crate::store::branching::write_initial_table(dir, id, h.next_ordinal)?;
        }
        write_atomic(&dir.join("CURRENT"), name.as_bytes())?;
        let check = Store::open_existing(dir, options.clone(), Some(id))?;
        let graphs = check.snapshot().distinct_first(Perm::Gspo)?.len() as u64;
        if graphs != h.graphs {
            return Err(Error::invalid("archive graph count mismatch"));
        }
        drop(check);
        for (file, value) in settings {
            write_atomic(&dir.join(file), value.as_bytes())?;
        }
        sync_dir(dir)?;
        let bytes = dir_size(dir);
        if options.max_disk_bytes.is_some_and(|limit| bytes > limit) {
            return Err(Error::invalid("archive exceeds the destination disk quota"));
        }
        check_control(opts)?;
        before_publish()?;
        check_control(opts)?;
        std::fs::rename(dir, dst)?;
        sync_dir(parent)?;
        Ok(CloneReport {
            dataset_id: id,
            forked_from: h.source,
            version: h.version,
            generation: h.generation,
            source_quads: count,
            quads: count,
            graphs,
            millis: started.elapsed().as_millis() as u64,
            method: CloneMethod::Rebuild,
            bytes,
            rebuild_reason: Some("archive transfer"),
            jobs: None,
        })
    }
}
