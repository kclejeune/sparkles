//! `sparkles load`: bulk load RDF files and CSV/TSV tables into a database.

mod progress;

use super::csv as csv_cmd;
use super::writes::{InputOptions, Staging};
#[cfg(not(feature = "auth"))]
use crate::cli::common::no_remote;
use crate::cli::common::{open_for_write, remote_dataset, report_index_overrides, validation_note};
use crate::tools;
use anyhow::{Context, Result, bail, ensure};
use sparkles::io::{RdfSyntax, Source, SourceData};
use sparkles::store::StoreOptions;
use std::io::Read;
use std::path::PathBuf;
use std::time::Instant;

pub use crate::cli::progress::in_place as draws_progress;

#[derive(clap::Args)]
pub struct LoadArgs {
    #[arg(long, required_unless_present = "server")]
    pub loc: Option<PathBuf>,
    /// Report the candidate change as JSON without committing it, on a local database or
    /// on a server that advertises write previews. A remote preview is one request.
    #[arg(long, conflicts_with_all = ["create", "receipt"])]
    dry_run: bool,
    /// Write a versioned receipt to stdout for each completed write
    #[arg(long, value_parser = ["json", "jsonl"])]
    receipt: Option<String>,
    /// Create the local database if it is missing (main branch only).
    #[arg(long, requires = "loc", conflicts_with = "lookup")]
    pub create: bool,
    /// Load triples into this named graph
    #[arg(long)]
    pub graph: Option<String>,
    /// RDF or table files. Use - once with --format for RDF on stdin
    pub files: Vec<PathBuf>,
    /// RDF syntax for stdin, such as ttl, nt or nq. Files retain their own syntax
    #[arg(long, visible_alias = "stdin-format", value_name = "SYNTAX")]
    format: Option<String>,
    #[command(flatten)]
    input: InputOptions,
    #[command(flatten)]
    pub csv: csv_cmd::CsvArgs,
    /// Compression of the files: auto (magic bytes, then the extension), none, gzip,
    /// xz, bzip2, zstd, brotli or lz4
    #[arg(long, default_value = "auto")]
    pub compression: String,
    /// Input parsing: auto preserves parallel file parsing and streams large
    /// compressed documents; streaming uses a reader; buffered holds the whole
    /// decompressed document in memory
    #[arg(long, default_value = "auto", value_name = "auto|streaming|buffered")]
    pub parse_mode: sparkles::io::ParseMode,
    /// Per-source auto buffering cutoff in decompressed bytes (Turtle/TriG:
    /// 134217728; other structured formats: 8388608); zero skips probing
    #[arg(long, value_name = "BYTES")]
    pub auto_buffer_bytes: Option<usize>,
    /// JSON-LD inputs obey the streaming profile's context/type key ordering
    #[arg(long)]
    pub jsonld_streaming: bool,
    /// Skip the validation of IRIs and language tags, for data whose IRIs are not all
    /// valid (DBpedia's, for one); syntax errors still fail the load
    #[arg(long)]
    pub lenient: bool,
    /// Warn about suspicious IRIs and language tags before loading (scheme rules,
    /// percent-encoding, extlang, …), at the cost of a second parse of the files
    #[arg(long)]
    pub check: bool,
    /// With --check: load nothing when any IRI or language tag has a warning
    #[arg(long, requires = "check")]
    pub strict: bool,
    /// A message recorded with the commit (shown by `log` and in /api/v1/datasets/{ds}/commits)
    #[arg(long)]
    pub message: Option<String>,
    /// A server to send this to instead of a local database (with --dataset)
    #[arg(long, env = "SPARKLES_SERVER")]
    pub server: Option<String>,
    /// The dataset on --server
    #[arg(long)]
    pub dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long)]
    pub insecure_http: bool,
    /// Do not report the progress of a local load on stderr
    #[arg(long, short)]
    pub quiet: bool,
}

impl LoadArgs {
    pub(crate) fn validate_inputs(&self) -> Result<()> {
        ensure!(
            !self.files.is_empty() || self.csv.mapping.is_some(),
            "no files given"
        );
        crate::cli::common::single_stdin(
            self.files
                .iter()
                .chain(&self.csv.mapping)
                .chain(&self.csv.template),
        )
    }
}

pub fn run(
    args: LoadArgs,
    opts: StoreOptions,
    no_validate: bool,
    vocab_codec: Option<sparkles::builder::VocabCodec>,
    no_patterns: bool,
) -> Result<()> {
    args.validate_inputs()?;
    let LoadArgs {
        loc,
        create,
        receipt,
        dry_run,
        graph,
        mut files,
        format,
        input,
        csv,
        compression,
        parse_mode,
        auto_buffer_bytes,
        jsonld_streaming,
        lenient,
        check,
        strict,
        message,
        server,
        dataset,
        insecure_http,
        quiet,
    } = args;
    let stdin = files.iter().position(|p| p.as_os_str() == "-");
    input.check(stdin.is_some())?;
    let syntax = match (stdin, format.as_deref()) {
        (Some(_), None) => bail!("stdin requires --format SYNTAX"),
        (None, Some(_)) => bail!("--format requires - for stdin"),
        (Some(i), Some(name)) => {
            ensure!(
                parse_mode != sparkles::io::ParseMode::Buffered,
                "stdin does not support --parse-mode buffered"
            );
            files.remove(i);
            Some(
                RdfSyntax::from_name(name)
                    .with_context(|| format!("unknown RDF syntax '{name}'"))?,
            )
        }
        _ => None,
    };
    if loc.is_none() && (csv.lookup || no_validate) {
        bail!("--lookup and --no-validate require --loc");
    }
    let remote_target = loc
        .is_none()
        .then(|| remote_dataset("load", server.as_deref(), dataset.as_deref()))
        .transpose()?;
    let explicit = match compression.as_str() {
        "auto" => None,
        c => Some(sparkles::codec::Codec::parse(c)?),
    };
    let message = message
        .as_deref()
        .map(sparkles::annotations::validate_user_message)
        .transpose()?
        .flatten();
    // With an explicit kind this check reads no files. Reject incompatible
    // options before probing the input paths, just as csv convert does.
    if csv.mapping_kind.is_some() {
        csv.validate_mapping()?;
    }
    // Table conversion and mapping detection open the originals before
    // codec probing sees any temporary files.
    for path in files.iter().chain(&csv.mapping).chain(&csv.template) {
        csv_cmd::check_input(path)?;
    }
    // a template with --lookup reads the database's head before the load
    let early = match (&loc, csv.lookup) {
        (Some(loc), true) => Some(crate::cli::common::open_local_write(
            opts.clone(),
            no_validate,
            |opts| super::branch::open_existing_db(loc, opts),
        )?),
        _ => None,
    };
    let lookup = early.as_ref().map(|db| {
        let snapshot = db.snapshot();
        sparkles::tabular::template::Lookup {
            prefixes: db.prefixes().into_iter().collect(),
            commit: db.head_commit().seq,
            snapshot,
            graphs: None,
        }
    });
    // tables become temporary N-Triples files, kept until the load is done, and
    // a mapping's quads go into --graph when it is given
    let mut csv = csv;
    csv.graph = graph.clone();
    let direct = if loc.is_some()
        && stdin.is_none()
        && !check
        && !dry_run
        && parse_mode == sparkles::io::ParseMode::Auto
        && auto_buffer_bytes.is_none()
        && !lenient
    {
        csv_cmd::direct(&files, &csv)?
    } else {
        None
    };
    let prepared = if direct.is_some() {
        csv_cmd::Prepared::default()
    } else {
        csv_cmd::prepare(&files, &csv, lookup)?
    };
    let files = &prepared.files;
    let g = graph.map(oxrdf::NamedNode::new).transpose()?;
    let mut sources = files
        .iter()
        .zip(&prepared.names)
        .zip(&prepared.converted)
        .map(|((f, name), &converted)| -> Result<Source> {
            let mut s = Source::from_path(f, g.clone())?;
            s.name = name.clone();
            s.triples_only = g.is_some();
            // Table conversion writes plain RDF, even when the original inputs
            // require an explicit codec.
            s.compression = if converted {
                Some(sparkles::codec::Codec::None)
            } else {
                explicit
            };
            // Only a template's own output names the nodes its lookup read. The labels
            // of an RDF file given beside the tables stay scoped to that file.
            if converted && csv.lookup {
                s.stored_nodes = Some(sparkles::tabular::template::lookup_id);
            }
            s.lenient = lenient;
            s.parse_mode = parse_mode;
            s.auto_buffer_bytes = auto_buffer_bytes;
            if jsonld_streaming
                && let sparkles::io::RdfSyntax::Rdf(oxrdfio::RdfFormat::JsonLd { profile }) =
                    &mut s.format
            {
                *profile |= oxrdfio::JsonLdProfile::Streaming;
            }
            // fail before loading anything
            s.codec()?;
            Ok(s)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut stage = Staging::new(&input);
    let mut stdin_index = None;
    if let (Some(index), Some(format)) = (stdin, syntax) {
        let mut s = Source::from_reader(std::io::stdin(), format, g.clone());
        s.name = "<stdin>".into();
        s.base = Some("file:///stdin".into());
        s.triples_only = g.is_some();
        s.compression = explicit;
        s.lenient = lenient;
        s.parse_mode = sparkles::io::ParseMode::Streaming;
        if jsonld_streaming
            && let RdfSyntax::Rdf(oxrdfio::RdfFormat::JsonLd { profile }) = &mut s.format
        {
            *profile |= oxrdfio::JsonLdProfile::Streaming;
        }
        if check || (loc.is_none() && !sources.is_empty()) {
            let mut stdin = std::io::stdin().lock();
            // The whole-document OFN parser maps a plain file but inflates
            // a compressed file in memory. Charge the decoded bytes once
            // and reuse the file for preflight and the actual load.
            let staged = if format == RdfSyntax::OwlFunctional {
                let (codec, head) = super::writes::codec(&mut stdin, "-".as_ref(), explicit)?;
                s.compression = Some(sparkles::codec::Codec::None);
                stage.copy(codec.reader(head.as_slice().chain(stdin), None)?)
            } else {
                stage.copy(stdin)
            };
            s.data = SourceData::File(staged.context("staging stdin")?);
        }
        // A single remote input streams directly. Its HTTP encoder
        // probes the prefix once and forwards it with the remaining bytes.
        if loc.is_some() || matches!(s.data, SourceData::File(_)) {
            s.codec()?;
        }
        let index = index.min(sources.len());
        stdin_index = Some(index);
        sources.insert(index, s);
    }
    if sources.is_empty() && direct.is_none() {
        bail!("no files given");
    }
    if check {
        tools::convert::precheck(&sources, strict)?;
    }
    let Some(loc) = loc else {
        if parse_mode != sparkles::io::ParseMode::Auto
            || auto_buffer_bytes.is_some()
            || jsonld_streaming
        {
            bail!(
                "--parse-mode, --auto-buffer-bytes and --jsonld-streaming apply to a local database (--loc) only"
            );
        }
        if lenient {
            bail!("--lenient applies to a local database (--loc) only");
        }
        let ds = remote_target.expect("a remote target without --loc");
        #[cfg(feature = "auth")]
        return super::writes::Writer::new(
            server.as_deref().expect("validated remote server"),
            insecure_http,
            &ds,
            message.as_deref(),
            receipt,
        )?
        .run(|writer| {
            if dry_run {
                writer.preview_load(&sources, stdin_index, &input, &mut stage)
            } else {
                writer.load(&sources, stdin_index, &input, &mut stage)
            }
        });
        #[cfg(not(feature = "auth"))]
        {
            let _ = stdin_index;
            return no_remote(&ds, insecure_http);
        }
    };
    let store = match early {
        Some(db) => db,
        None => open_for_write(&loc, opts, no_validate, create)?,
    };
    report_index_overrides(&store, vocab_codec, no_patterns);
    let t = Instant::now();
    let reporter = (!quiet).then(progress::Reporter::stderr);
    let wopts = sparkles::guard::WriteOptions {
        message,
        dry_run: dry_run.then(Default::default),
        load_progress: reporter.as_ref().map(progress::Reporter::observer),
        ..Default::default()
    };
    let result = if let Some(produce) = direct {
        store.load_mapped_with(g.as_ref(), &wopts, produce)
    } else {
        store.load_counted_with(&sources, sparkles::commit::CommitKind::Load, &wopts)
    };
    if let Some(reporter) = &reporter {
        reporter.close();
    }
    if dry_run {
        return super::update::local_preview(
            "load",
            &loc,
            &store,
            &sparkles::preview::catch(result)?,
        );
    }
    let (input, r) = result?;
    if receipt.is_some() {
        crate::cli::report::receipt(&loc, &store.branch_name(), "load", &r, false)?;
    }
    let added = if r.committed { r.commit.inserted } else { 0 };
    let after = store.snapshot().len();
    let secs = t.elapsed().as_secs_f64();
    progress_note!(
        "{} @ {} · loaded {added} quads from {input} input quads in {:.2}s ({:.0} quads/s); database now has {after} quads; commit {}{}",
        loc.display(),
        store.branch_name(),
        secs,
        input as f64 / secs.max(1e-9),
        r.commit.seq,
        validation_note(r.validation.as_deref())
    );
    Ok(())
}
