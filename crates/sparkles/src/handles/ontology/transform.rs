//! Ontologies that commands transform in memory (spec F24): `reason`, `reduce`, `relax`
//! and `materialize` with the meaning of ROBOT 1.9.11's commands, run on an ontology read from a
//! file or a database and handed from one command of a chain to the next without a
//! file, and the writers of the result. The transformations are those of
//! [`sparkles_owl::transform`], and the classification is the OWL 2 EL classifier's,
//! with the threads, deadline and budgets of the caller's options.

use super::classify::{ClassifyRequest, classify_once};
use super::file::{self, OntologyFile};
use super::{OntologyRequest, Opened};
use crate::error::{Error, Result};
use crate::sparql::QueryOptions;
use sparkles_owl::classify::{Classification, Excluded, Unmapped};
use sparkles_owl::ofn::Renderer;
use sparkles_owl::transform::{
    self, Document, MaterializeOptions, ReasonOptions, ReduceOptions, RelaxOptions, Report,
};
use sparkles_owl::{Axiom, AxiomKind, IriMode, ofn_read};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

/// A transformation's failure: the classifier's error, or ROBOT's refusal.
pub type TransformError = transform::Error<Error>;

/// An ontology held in memory between commands.
pub struct WorkingOntology {
    /// the name of the input in messages
    pub name: String,
    pub doc: Document,
    /// the prefixes of the input, which the writers use
    pub prefixes: BTreeMap<String, String>,
    /// the triples of the input that map to no axiom, which every classification of the
    /// ontology counts as left out
    pub unmapped: Unmapped,
}

impl WorkingOntology {
    /// Read an ontology file as `req` asks. A functional-style document read as one
    /// default graph keeps its axioms as written,
    /// each with its annotations and an n-ary axiom as one, as OWL API reads them. A file
    /// of triples is read without a store when it is one graph ([`OntologyFile::read`]),
    /// else through a database in memory, as `ontology classify FILE` reads it.
    pub fn read(
        path: &Path,
        req: &OntologyRequest,
        threads: usize,
        opts: &QueryOptions,
    ) -> Result<WorkingOntology> {
        Self::read_with_iri_mode(path, req, threads, opts, IriMode::default())
    }

    /// Read the first document of a chain with an explicit OWL IRI policy.
    pub fn read_with_iri_mode(
        path: &Path,
        req: &OntologyRequest,
        threads: usize,
        opts: &QueryOptions,
        iri_mode: IriMode,
    ) -> Result<WorkingOntology> {
        req.validate()?;
        file::with_workers(threads, |threads| {
            Self::read_document(path, req, threads, opts, iri_mode)
        })
    }

    fn read_document(
        path: &Path,
        req: &OntologyRequest,
        threads: usize,
        opts: &QueryOptions,
        iri_mode: IriMode,
    ) -> Result<WorkingOntology> {
        // the native read answers the default graph of the file, leniently, at its only
        // state; any other request goes through the readers that honour it
        let plain = req.at.is_none()
            && !req.inferences
            && req.graphs() == [sparkles_reasoner::inputs::GraphRef::Default]
            && req.mode == sparkles_owl::read::Mode::Lenient;
        let owx = file::is_owx(path);
        if plain
            && (owx
                || crate::io::RdfSyntax::from_path(path)
                    == Some(crate::io::RdfSyntax::OwlFunctional))
        {
            let doc = if owx {
                file::read_owx(path, iri_mode)?
            } else {
                let source = crate::io::Source::from_path(path, None)?;
                crate::io::read_ofn_with_options(
                    &source,
                    threads,
                    ofn_read::ParseOptions {
                        iri_mode,
                        ..Default::default()
                    },
                )?
                .0
            };
            return Ok(WorkingOntology {
                name: path.display().to_string(),
                doc: Document::new(doc.header, doc.axioms),
                prefixes: doc.prefixes.into_iter().collect(),
                unmapped: Unmapped::default(),
            });
        }
        if let Some(file) = OntologyFile::read_with_iri_mode(path, req, threads, iri_mode)? {
            let prefixes = file.prefixes();
            let name = file.name.clone();
            let (doc, unmapped) = file.into_counted_document(opts)?;
            return Ok(WorkingOntology {
                name,
                doc,
                prefixes,
                unmapped,
            });
        }
        let ds = file::load_dataset(path, iri_mode)?;
        let opened = ds.ontology().open(req, opts)?;
        WorkingOntology::from_opened(path.display().to_string(), &opened, ds.prefixes(), opts)
    }

    /// The ontology a database's open ontology holds: its terminology and the assertions
    /// that map to axioms.
    pub fn from_opened(
        name: String,
        o: &Opened,
        prefixes: BTreeMap<String, String>,
        opts: &QueryOptions,
    ) -> Result<WorkingOntology> {
        let mut axioms: Vec<Axiom> = o.ontology.axioms.keys().cloned().collect();
        let mut unread = Unmapped::default();
        o.assertions(opts, |ax, t, _| {
            match ax {
                Some(ax) => axioms.push(ax),
                None => unread.push(t),
            }
            Ok(true)
        })?;
        let unmapped =
            super::classify::unmapped_of(&o.ontology, &unread, &std::cell::RefCell::new(None));
        Ok(WorkingOntology {
            name,
            doc: Document::new(o.ontology.header.clone(), axioms),
            prefixes,
            unmapped,
        })
    }

    /// The ontology as a file that `classify` and `check` read, whose classifications
    /// count the input's triples that map to no axiom as left out.
    pub fn to_file(&self) -> Result<OntologyFile> {
        OntologyFile::from_document(
            self.name.clone(),
            self.doc.clone(),
            self.prefixes.clone(),
            self.unmapped.clone(),
        )
    }

    /// A renderer with the input's prefixes.
    pub fn renderer(&self) -> Renderer {
        Renderer::new(self.prefixes.clone())
    }

    /// `reason`. The ontology is unchanged when it fails.
    pub fn reason(
        &mut self,
        o: &ReasonOptions,
        c: &ClassifyRequest,
        opts: &QueryOptions,
    ) -> std::result::Result<Report, TransformError> {
        transform::reason(&mut self.doc, o, &mut classifier(c, opts, &self.unmapped))
    }

    /// `reduce`.
    pub fn reduce(
        &mut self,
        o: &ReduceOptions,
        c: &ClassifyRequest,
        opts: &QueryOptions,
    ) -> std::result::Result<Report, TransformError> {
        transform::reduce(&mut self.doc, o, &mut classifier(c, opts, &self.unmapped))
    }

    /// `materialize`. The ontology is unchanged when it fails.
    pub fn materialize(
        &mut self,
        o: &MaterializeOptions,
        c: &ClassifyRequest,
        opts: &QueryOptions,
    ) -> std::result::Result<Report, TransformError> {
        transform::materialize(&mut self.doc, o, &mut classifier(c, opts, &self.unmapped))
    }

    /// `relax`, which classifies nothing.
    pub fn relax(&mut self, o: &RelaxOptions) -> Report {
        transform::relax(&mut self.doc, o)
    }

    /// Write the ontology to `path` in the syntax its extension names.
    pub fn write(&self, path: &Path) -> Result<()> {
        let _ = self.write_reported(path)?;
        Ok(())
    }

    /// Write the ontology to `path` in the syntax its extension names, returning the
    /// writer's report of written and any lossy/skipped axioms.
    pub fn write_reported(&self, path: &Path) -> Result<sparkles_owl::WriteReport> {
        let (format, gz) = OutputFormat::of(path)?;
        write_axioms_reported(
            path,
            format,
            gz,
            &self.prefixes,
            &self.doc.header,
            &self.doc.axioms,
        )
    }
}

/// The classification of a transformation: the classifier with the request's threads
/// and the options' deadline and budgets. A transformation asserts what the taxonomy
/// says, so it never takes a partial answer, and a stopped run fails. A strict request
/// fails when the classification leaves an axiom out, or the `unmapped` triples of the
/// input that map to no axiom.
fn classifier<'a>(
    c: &'a ClassifyRequest,
    opts: &'a QueryOptions,
    unmapped: &'a Unmapped,
) -> impl FnMut(&[&AxiomKind]) -> Result<(Classification, Vec<Excluded>)> + 'a {
    // a transformation reads the taxonomy and what was left out, not which classes keep
    // their answer
    let c = ClassifyRequest {
        threads: file::worker_count(c.threads),
        partial: false,
        skip_coverage: true,
        ..c.clone()
    };
    move |kinds: &[&AxiomKind]| {
        let (classification, excluded) =
            classify_once(kinds, &c, opts, None, &|| unmapped.clone())?;
        if c.strict && !classification.complete {
            return Err(super::classify::strict_refusal(&classification, &excluded));
        }
        Ok((classification, excluded))
    }
}

/// The syntaxes the writers write, by the extensions ROBOT reads them from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputFormat {
    /// `.ofn`
    Functional,
    /// `.owl`, as ROBOT writes it
    RdfXml,
    /// `.ttl`
    Turtle,
    /// `.nt`
    NTriples,
    /// `.owx` (OWL/XML)
    OwlXml,
    /// `.omn` (Manchester OWL Syntax)
    Manchester,
    /// `.obo` (OBO 1.4)
    Obo,
    /// `.json` (OBO Graphs JSON)
    OboGraphsJson,
}

impl OutputFormat {
    /// The syntax of an output path by its extension, after a `.gz` that compresses
    /// it, and whether it is compressed.
    pub fn of(path: &Path) -> Result<(OutputFormat, bool)> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let (name, gz) = match name.strip_suffix(".gz") {
            Some(n) => (n, true),
            None => (name, false),
        };
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e).to_lowercase();
        let f = match ext.as_str() {
            "ofn" => OutputFormat::Functional,
            "owl" | "rdf" => OutputFormat::RdfXml,
            "ttl" => OutputFormat::Turtle,
            "nt" => OutputFormat::NTriples,
            "owx" => OutputFormat::OwlXml,
            "omn" => OutputFormat::Manchester,
            "obo" => OutputFormat::Obo,
            "json" => OutputFormat::OboGraphsJson,
            _ => {
                return Err(Error::invalid(format!(
                    "io#INVALID FORMAT ERROR unknown format: {ext}"
                )));
            }
        };
        Ok((f, gz))
    }

    /// Human-readable syntax name for diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            OutputFormat::Functional => "OWL functional-style syntax (.ofn)",
            OutputFormat::RdfXml => "RDF/XML (.owl)",
            OutputFormat::Turtle => "Turtle (.ttl)",
            OutputFormat::NTriples => "N-Triples (.nt)",
            OutputFormat::OwlXml => "OWL/XML (.owx)",
            OutputFormat::Manchester => "Manchester OWL syntax (.omn)",
            OutputFormat::Obo => "OBO 1.4 (.obo)",
            OutputFormat::OboGraphsJson => "OBO Graphs JSON (.json)",
        }
    }
}

/// Write a header and axioms to `path` in `format`.
pub fn write_axioms<'a>(
    path: &Path,
    format: OutputFormat,
    gz: bool,
    prefixes: &BTreeMap<String, String>,
    header: &sparkles_owl::Header,
    axioms: impl IntoIterator<Item = &'a Axiom>,
) -> Result<()> {
    let _ = write_axioms_reported(path, format, gz, prefixes, header, axioms)?;
    Ok(())
}

/// Resolve `path` to the final target path for atomic replacement: follows existing
/// symlinks (including dangling symlink chains, bounded to 40 hops) so an output symlink
/// stays intact and points at the atomically replaced target, matching `File::create`.
/// Returns an error if resolution fails or exhausts the hop bound.
fn resolve_atomic_target(path: &Path) -> std::io::Result<std::path::PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(canon) => return Ok(canon),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut cur = path.to_path_buf();
    for _ in 0..=40 {
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = std::fs::read_link(&cur)?;
                cur = if link.is_absolute() {
                    link
                } else {
                    cur.parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map_or_else(|| link.clone(), |p| p.join(&link))
                };
            }
            Ok(_) => return Ok(cur),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(cur),
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "too many levels of symbolic links",
    ))
}

/// Create a private (`0o700` on Unix) temporary staging directory inside `parent` so
/// neither partial writes nor fresh umask-masked files are visible to other users or
/// group members before atomic publication.
fn create_private_stage_dir(parent: &Path) -> std::io::Result<tempfile::TempDir> {
    let mut stage_builder = tempfile::Builder::new();
    stage_builder.prefix(".sparkles-owl-stage-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        stage_builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    stage_builder.tempdir_in(parent)
}

/// Create a staged output file inside the private `stage_dir`.
///
/// Fresh outputs (`!preserve_existing`) request mode `0o666` so the kernel applies the
/// process umask (matching `File::create`) while `stage_dir`'s `0o700` keeps the file
/// private until publication. Overwrites of existing files stay `0o600` during
/// serialization and receive their preserved mode only after serialization and flush.
fn create_staged_file(
    stage_dir: &Path,
    _preserve_existing: bool,
) -> std::io::Result<tempfile::NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("out-").suffix(".tmp");
    #[cfg(unix)]
    if !_preserve_existing {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    builder.tempfile_in(stage_dir)
}

/// Write a header and axioms to `path` in `format`, returning the writer's report of
/// written and any skipped axioms.
pub fn write_axioms_reported<'a>(
    path: &Path,
    format: OutputFormat,
    gz: bool,
    prefixes: &BTreeMap<String, String>,
    header: &sparkles_owl::Header,
    axioms: impl IntoIterator<Item = &'a Axiom>,
) -> Result<sparkles_owl::WriteReport> {
    let io = |e: std::io::Error| Error::invalid(format!("cannot write {}: {e}", path.display()));
    let werr = |e: sparkles_owl::WriteError| {
        Error::invalid(format!("cannot write {}: {e}", path.display()))
    };
    let target = resolve_atomic_target(path).map_err(io)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let existing_perms = match std::fs::symlink_metadata(&target) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Err(io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "output destination must be a regular file",
                )));
            }
            Some(meta.permissions())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io(e)),
    };
    let stage_dir = create_private_stage_dir(parent).map_err(io)?;
    let mut tmp = create_staged_file(stage_dir.path(), existing_perms.is_some()).map_err(io)?;
    // Stage output beside the resolved destination so a writer or gzip error never
    // truncates or overwrites an existing file. Each layer is finished and flushed by
    // hand so an error writing the gzip trailer or final buffer fails the command.
    let report = {
        let mut buf = std::io::BufWriter::with_capacity(1 << 20, tmp.as_file_mut());
        if gz {
            let mut enc = flate2::write::GzEncoder::new(buf, flate2::Compression::default());
            let report = write_body(&mut enc, format, prefixes, header, axioms).map_err(werr)?;
            let mut buf = enc.finish().map_err(io)?;
            buf.flush().map_err(io)?;
            report
        } else {
            let report = write_body(&mut buf, format, prefixes, header, axioms).map_err(werr)?;
            buf.flush().map_err(io)?;
            report
        }
    };
    if let Some(perms) = existing_perms {
        tmp.as_file().set_permissions(perms).map_err(io)?;
    }
    tmp.as_file().sync_all().map_err(io)?;
    tmp.persist(&target).map_err(|e| io(e.error))?;
    drop(stage_dir);
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(report)
}

/// The document in the syntax `format` names.
fn write_body<'a>(
    out: &mut dyn Write,
    format: OutputFormat,
    prefixes: &BTreeMap<String, String>,
    header: &sparkles_owl::Header,
    axioms: impl IntoIterator<Item = &'a Axiom>,
) -> std::result::Result<sparkles_owl::WriteReport, sparkles_owl::WriteError> {
    let r = Renderer::new(prefixes.clone());
    match format {
        OutputFormat::Functional => write_functional(out, &r, header, axioms).map_err(Into::into),
        OutputFormat::OwlXml => sparkles_owl::owx::write_document(out, &r, header, axioms),
        OutputFormat::Manchester => sparkles_owl::manchester::write_document(
            out,
            &r,
            header,
            axioms,
            sparkles_owl::WriteOptions::default(),
        ),
        OutputFormat::Obo => sparkles_owl::obo::write_document(
            out,
            &r,
            header,
            axioms,
            sparkles_owl::WriteOptions::default(),
        ),
        OutputFormat::OboGraphsJson => sparkles_owl::obographs::write_document(
            out,
            &r,
            header,
            axioms,
            sparkles_owl::WriteOptions::default(),
        ),
        OutputFormat::RdfXml | OutputFormat::Turtle | OutputFormat::NTriples => {
            let rdf = match format {
                OutputFormat::RdfXml => oxrdfio::RdfFormat::RdfXml,
                OutputFormat::Turtle => oxrdfio::RdfFormat::Turtle,
                _ => oxrdfio::RdfFormat::NTriples,
            };
            let mut fresh = sparkles_owl::write::counter("genid");
            let axioms: Vec<&'a Axiom> = axioms.into_iter().collect();
            let written_axioms = axioms.len();
            let triples = sparkles_owl::write::ontology_triples(header, axioms, &mut fresh);
            // the input's prefixes and the standard ones, as the renderer has them
            let ser = crate::io::with_prefixes(
                oxrdfio::RdfSerializer::from_format(rdf),
                r.prefixes()
                    .into_iter()
                    .map(|(p, n)| (p.to_string(), n.to_string())),
            );
            let mut w = ser.for_writer(out);
            for t in &triples {
                w.serialize_triple(t)?;
            }
            w.finish()?;
            Ok(sparkles_owl::WriteReport {
                written_axioms,
                ..Default::default()
            })
        }
    }
}

/// [`sparkles_owl::ofn::document`], written as it goes.
fn write_functional<'a>(
    w: &mut dyn Write,
    r: &Renderer,
    header: &sparkles_owl::Header,
    axioms: impl IntoIterator<Item = &'a Axiom>,
) -> std::io::Result<sparkles_owl::WriteReport> {
    for (p, n) in r.prefixes() {
        writeln!(w, "Prefix({p}:=<{n}>)")?;
    }
    w.write_all(b"\nOntology(")?;
    if let Some(i) = &header.iri {
        write!(w, "<{}>", i.as_str())?;
        if let Some(v) = &header.version_iri {
            write!(w, " <{}>", v.as_str())?;
        }
    }
    w.write_all(b"\n")?;
    for i in &header.imports {
        writeln!(w, "Import(<{}>)", i.as_str())?;
    }
    for a in &header.annotations {
        writeln!(w, "{}", r.annotation(a))?;
    }
    w.write_all(b"\n")?;
    let mut written_axioms = 0usize;
    for ax in axioms {
        writeln!(w, "{}", r.axiom(ax))?;
        written_axioms += 1;
    }
    w.write_all(b")\n")?;
    Ok(sparkles_owl::WriteReport {
        written_axioms,
        ..Default::default()
    })
}

#[cfg(test)]
#[path = "transform_tests.rs"]
mod tests;
