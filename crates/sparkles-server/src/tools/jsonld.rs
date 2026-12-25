//! The JSON-LD forms that `convert`, `dump` and `query` write with `--jsonld-mode`. The
//! document is built in memory, unlike the plain JSON-LD output, which streams.

use anyhow::{Context, Result, bail};
use oxrdf::Quad;
use oxrdfio::{LoadedDocument, RdfFormat, RdfParser, ReaderQuadParser};
use serde_json::Value;
use sparkles::jsonld::{self, Form, JsonLdError, MapLoader, Options};
use std::io::{Read, Write};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(clap::Args, Clone, Default)]
pub struct JsonLdArgs {
    /// Write one JSON-LD document of this form, built in memory: `expand` spells out
    /// every IRI, `compact` shortens the document with --context, `flatten` lists each
    /// node once, and `frame` arranges the nodes in the tree that --frame describes
    #[arg(long, value_name = "MODE", value_parser = ["expand", "compact", "flatten", "frame"])]
    pub jsonld_mode: Option<String>,
    /// The JSON-LD context that `compact` and `flatten` use. Without one, `compact`
    /// declares the prefixes of the data and `flatten` writes the expanded form.
    #[arg(
        long,
        value_name = "FILE",
        requires = "jsonld_mode",
        conflicts_with = "frame"
    )]
    pub context: Option<PathBuf>,
    /// The JSON-LD frame of `--jsonld-mode frame`
    #[arg(long, value_name = "FILE", requires = "jsonld_mode")]
    pub frame: Option<PathBuf>,
    /// Read the remote context IRI from FILE (repeatable). Contexts are never fetched,
    /// so a document that names any other remote context is refused.
    #[arg(long, value_name = "IRI=FILE", requires = "jsonld_mode")]
    pub jsonld_context: Vec<String>,
}

impl JsonLdArgs {
    /// What the options ask for, with their files read.
    pub fn plan(&self) -> Result<Option<JsonLd>> {
        let Some(mode) = self.jsonld_mode.as_deref() else {
            return Ok(None);
        };
        if self.context.is_some() && mode == "expand" {
            bail!("--context applies to --jsonld-mode compact and flatten");
        }
        if self.frame.is_some() && mode != "frame" {
            bail!("--frame requires --jsonld-mode frame");
        }
        let context = self.context.as_deref().map(read_json).transpose()?;
        let form = match mode {
            "expand" => Some(Form::Expanded),
            "compact" => context.map(Form::Compacted),
            "flatten" => Some(Form::Flattened(context)),
            _ => {
                let frame = self
                    .frame
                    .as_deref()
                    .context("--jsonld-mode frame requires --frame FILE")?;
                Some(Form::Framed(read_json(frame)?))
            }
        };
        Ok(Some(JsonLd {
            form,
            options: Options {
                loader: Arc::new(local_documents(&self.jsonld_context)?),
                ..Options::default()
            },
        }))
    }
}

impl JsonLdArgs {
    /// The files that the options read, which an output may not replace.
    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.context
            .iter()
            .chain(&self.frame)
            .map(PathBuf::as_path)
            // an entry without a file is refused where the options are read
            .chain(
                self.jsonld_context
                    .iter()
                    .filter_map(|entry| Some(Path::new(entry.rsplit_once('=')?.1))),
            )
    }
}

/// The documents of `--jsonld-context IRI=FILE` options.
pub fn local_documents(entries: &[String]) -> Result<MapLoader> {
    let mut loader = MapLoader::new();
    for entry in entries {
        let (iri, file) = entry
            .rsplit_once('=')
            .with_context(|| format!("--jsonld-context {entry}: expected IRI=FILE"))?;
        oxiri::Iri::parse(iri).map_err(|e| anyhow::anyhow!("--jsonld-context {entry}: {e}"))?;
        loader.insert(iri, read_json(Path::new(file))?);
    }
    Ok(loader)
}

fn read_json(path: &Path) -> Result<Value> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))
}

/// A JSON-LD form to write.
pub struct JsonLd {
    /// None compacts with the prefixes of the data, or with the document's own context.
    form: Option<Form>,
    pub options: Options,
}

impl JsonLd {
    /// Let a parser of RDF read the registered contexts, which matters for JSON-LD only.
    pub fn with_contexts<R: Read>(&self, parser: ReaderQuadParser<R>) -> ReaderQuadParser<R> {
        let loader = AssertUnwindSafe(self.options.loader.clone());
        parser.with_document_loader(move |iri| {
            let loader = &loader;
            let loaded = loader.load(iri)?;
            Ok(LoadedDocument {
                url: loaded.document_url,
                content: serde_json::to_vec(&*loaded.document)?,
                format: RdfFormat::JsonLd {
                    profile: Default::default(),
                },
            })
        })
    }

    /// Write a JSON-LD document in the form.
    pub fn document(&self, input: &Value, base: Option<&str>) -> Result<Value, JsonLdError> {
        let own;
        let form = match &self.form {
            Some(form) => form,
            None => {
                own = Form::Compacted(match input.get("@context") {
                    Some(context) => serde_json::json!({ "@context": context }),
                    None => serde_json::json!({}),
                });
                &own
            }
        };
        let options = Options {
            base: base.map(str::to_string),
            ..self.options.clone()
        };
        jsonld::transform(input, form, &options)
    }

    /// Write quads in the form.
    fn quads(&self, quads: &[Quad], prefixes: &[(String, String)]) -> Result<Value, JsonLdError> {
        let own;
        let form = match &self.form {
            Some(form) => form,
            None => {
                own = Form::Compacted(jsonld::prefix_context(
                    prefixes.iter().map(|(p, ns)| (p, ns)),
                ));
                &own
            }
        };
        jsonld::transform_rdf(quads, form, &self.options)
    }
}

/// Print a document.
fn write_document(document: &Value, w: &mut dyn Write) -> Result<()> {
    serde_json::to_writer_pretty(&mut *w, document)
        .map_err(std::io::Error::from)
        .context("writing the output")?;
    writeln!(w).context("writing the output")
}

/// Gathers the quads of an output that is one JSON-LD document.
pub struct Collector<'a> {
    plan: &'a JsonLd,
    prefixes: Vec<(String, String)>,
    quads: Vec<Quad>,
    bytes: u64,
    document: Option<Value>,
    failed: bool,
}

impl<'a> Collector<'a> {
    pub fn new(
        plan: &'a JsonLd,
        prefixes: impl IntoIterator<Item = (String, String)>,
    ) -> Collector<'a> {
        Collector {
            plan,
            prefixes: prefixes.into_iter().collect(),
            quads: Vec::new(),
            bytes: 0,
            document: None,
            failed: false,
        }
    }

    /// The quads and the prefixes of a JSON-LD response.
    pub fn read(plan: &'a JsonLd, text: &[u8]) -> Result<Collector<'a>> {
        let format = RdfFormat::JsonLd {
            profile: Default::default(),
        };
        let mut parser = RdfParser::from_format(format).lenient().for_slice(text);
        let mut collector = Collector::new(plan, []);
        while let Some(quad) = parser.next() {
            // the prefixes are in scope while the parser is inside the document
            if collector.quads.is_empty() {
                collector.prefixes = parser
                    .prefixes()
                    .map(|(prefix, iri)| (prefix.to_string(), iri.to_string()))
                    .collect();
            }
            collector.push(quad?)?;
        }
        Ok(collector)
    }

    pub fn push(&mut self, quad: Quad) -> Result<()> {
        let size = std::mem::size_of::<Quad>() as u64 + sparkles::jena_formats::nquads_len(&quad);
        self.bytes = self.bytes.saturating_add(size);
        let limit = self.plan.options.limits.max_bytes;
        if self.bytes > limit {
            bail!("--jsonld-mode holds its input in memory, and this one exceeds {limit} bytes");
        }
        self.quads.push(quad);
        Ok(())
    }

    /// Write this document rather than the quads.
    pub fn set_document(&mut self, document: Value) {
        self.document = Some(document);
    }

    /// Write nothing, since the only input was not read.
    pub fn fail(&mut self) {
        self.failed = true;
    }

    pub fn finish(self, w: &mut dyn Write) -> Result<()> {
        if self.failed {
            return Ok(());
        }
        let document = match self.document {
            Some(document) => document,
            None => self.plan.quads(&self.quads, &self.prefixes)?,
        };
        write_document(&document, w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use serde_json::json;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        jsonld: JsonLdArgs,
    }

    fn plan(args: &[&str]) -> Result<Option<JsonLd>> {
        Cli::try_parse_from(std::iter::once("x").chain(args.iter().copied()))?
            .jsonld
            .plan()
    }

    #[test]
    fn options_that_do_not_fit_the_mode_are_refused() {
        assert!(plan(&[]).unwrap().is_none());
        for args in [
            &["--jsonld-mode", "tree"][..],
            &["--context", "c.jsonld"],
            &["--jsonld-mode", "frame"],
            &["--jsonld-mode", "expand", "--context", "c.jsonld"],
            &["--jsonld-mode", "compact", "--frame", "f.jsonld"],
            &["--jsonld-mode", "expand", "--jsonld-context", "c.jsonld"],
            &["--jsonld-mode", "compact", "--context", "/missing.jsonld"],
        ] {
            assert!(plan(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn compaction_without_a_context_declares_the_prefixes() {
        let plan = plan(&["--jsonld-mode", "compact"]).unwrap().unwrap();
        let prefixes = [("ex".to_string(), "http://e/".to_string())];
        let mut c = Collector::new(&plan, prefixes);
        c.push(Quad::new(
            oxrdf::NamedNode::new_unchecked("http://e/a"),
            oxrdf::NamedNode::new_unchecked("http://e/p"),
            oxrdf::Literal::from("v"),
            oxrdf::GraphName::DefaultGraph,
        ))
        .unwrap();
        let mut out = Vec::new();
        c.finish(&mut out).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&out).unwrap(),
            json!({"@context": {"ex": "http://e/"}, "@id": "ex:a", "ex:p": "v"})
        );
    }

    #[test]
    fn a_registered_context_serves_its_iri_and_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("c.jsonld");
        std::fs::write(&file, r#"{"@context": {"name": "http://e/name"}}"#).unwrap();
        let entry = format!("http://e/c?v=1={}", file.display());
        let args = ["--jsonld-mode", "expand", "--jsonld-context", &entry];
        let cli = Cli::try_parse_from(["x"].iter().chain(&args)).unwrap();
        assert_eq!(cli.jsonld.files().collect::<Vec<_>>(), [file.as_path()]);
        let plan = plan(&args).unwrap().unwrap();
        // the same for a parser of RDF
        let parse = |context: &str| {
            let text = format!(r#"{{"@context": "{context}", "@id": "http://e/a", "name": "A"}}"#);
            let format = RdfFormat::JsonLd {
                profile: Default::default(),
            };
            plan.with_contexts(RdfParser::from_format(format).for_reader(text.as_bytes()))
                .collect::<Result<Vec<_>, _>>()
                .map(|quads| quads.len())
        };
        assert_eq!(parse("http://e/c?v=1").unwrap(), 1);
        assert!(parse("http://e/other").is_err());
        assert_eq!(
            plan.document(&json!({"@context": "http://e/c?v=1", "name": "A"}), None)
                .unwrap(),
            json!([{"http://e/name": [{"@value": "A"}]}])
        );
        assert!(
            plan.document(&json!({"@context": "http://e/other", "name": "A"}), None)
                .is_err()
        );
    }
}
