//! `sparkles ontology`: the OWL 2 ontology of a database's graphs (spec F21) on a local
//! database directory or on a server: its summary, its axioms, its profile checks,
//! edits and OWL 2 EL classification, and the check and classification of an ontology
//! file without a database.

use super::ontology_chain;
use crate::cli::progress::{Bar, QuietArg};
use crate::http::ontology::{
    AxiomQuery, ClassifyQuery, MAX_LIMIT, axiom_page, check_body, classify_body, edit_body,
    mentioned, page_body, summary_body,
};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Value as J, json};
use sparkles::handles::ontology::classify::ClassifyRequest;
use sparkles::handles::ontology::file::OntologyFile;
use sparkles::handles::ontology::wire::{
    ClassificationView, EntityQuery, classification_body, entities_body, entity_body, opened_json,
    parse_entity_kinds, reports_body,
};
use sparkles::handles::ontology::{
    self as onto, CheckRequest, EditRequest, OntologyRequest, check_opened,
};
use sparkles::owl::{self, Axiom, ofn::Renderer};
use sparkles::store::StoreOptions;
use sparkles_reasoner::inputs::{GraphRef, ImportMode};
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum OntologyCmd {
    /// The header, the counts of entities and axioms, the graphs read and the unmapped
    /// triples
    Summary {
        #[command(flatten)]
        at: Target,
        #[command(flatten)]
        read: Read,
        /// Also read the materialized inferences in urn:x-sparkles:inferred
        #[arg(long)]
        inferences: bool,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
    },
    /// The axioms, in functional-style syntax or JSON
    Axioms {
        #[command(flatten)]
        at: Target,
        #[command(flatten)]
        read: Read,
        /// Also read the materialized inferences in urn:x-sparkles:inferred
        #[arg(long)]
        inferences: bool,
        /// Axiom types, comma separated (SubClassOf,EquivalentClasses,…)
        #[arg(long = "type", value_name = "TYPES")]
        types: Option<String>,
        /// Only the axioms that mention this IRI
        #[arg(long)]
        about: Option<String>,
        /// Also the assertions the store holds
        #[arg(long)]
        assertions: bool,
        /// The most axioms listed
        #[arg(long, default_value_t = 1000)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// ofn, owx, omn, obo, obographs or json
        #[arg(long, default_value = "ofn")]
        format: String,
    },
    /// The entities declared or, in a lenient read, typed by use
    Entities {
        #[command(flatten)]
        at: Target,
        #[command(flatten)]
        read: Read,
        /// Also read the materialized inferences in urn:x-sparkles:inferred
        #[arg(long)]
        inferences: bool,
        /// Entity kinds, comma separated (Class,ObjectProperty,DataProperty,AnnotationProperty,Datatype,NamedIndividual)
        #[arg(long)]
        kind: Option<String>,
        /// The most entities listed
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Skip this many entities
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
    },
    /// What the ontology says about one entity IRI
    Entity {
        /// The entity IRI (or prefixed name with the dataset's prefixes)
        iri: String,
        #[command(flatten)]
        at: Target,
        #[command(flatten)]
        read: Read,
        /// Also read the materialized inferences in urn:x-sparkles:inferred
        #[arg(long)]
        inferences: bool,
        /// Answer one entity kind only (Class, ObjectProperty, DataProperty, AnnotationProperty, Datatype or NamedIndividual)
        #[arg(long)]
        kind: Option<String>,
        /// Also stream the assertions the store holds (instances, types, equalities, property assertions)
        #[arg(long)]
        assertions: bool,
        /// The most entries each streamed assertion list holds
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
    },
    /// Check the OWL 2 profiles; exits with status 1 when the ontology is outside one
    Check {
        /// An ontology file to check without a database (Turtle, RDF/XML, OWL
        /// functional-style syntax, N-Triples, TriG, JSON-LD, … by its extension)
        file: Option<PathBuf>,
        /// In a chain from FILE, write the ontology to this file after the command
        /// (repeatable)
        #[arg(short = 'o', long)]
        output: Vec<PathBuf>,
        #[command(flatten)]
        at: Target,
        #[command(flatten)]
        read: Read,
        /// Also read the materialized inferences in urn:x-sparkles:inferred
        #[arg(long)]
        inferences: bool,
        /// The profiles: el, ql, rl, dl or all, comma separated
        #[arg(long, default_value = "dl")]
        profile: String,
        /// Check the terminology alone, not the assertions
        #[arg(long)]
        no_assertions: bool,
        /// The most violations each report lists
        #[arg(long, default_value_t = 1000)]
        max_violations: usize,
        #[command(flatten)]
        quiet: QuietArg,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
        /// The commands that follow in a chain
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        rest: Vec<String>,
    },
    /// Classify by OWL 2 EL: the inferred class hierarchy and the unsatisfiable
    /// classes. Exits with status 1 when the ontology is inconsistent or has an
    /// unsatisfiable class, and with status 2 for a partial answer (--partial) that is
    /// otherwise clean
    #[command(hide = true)]
    Classify(ClassifyArgs),
    /// Assert the inferred axioms in the ontology, as `robot reason` does, with its
    /// options; other commands can follow in one chain. Exits with status 1 when the
    /// ontology is inconsistent or has an unsatisfiable class or property
    Reason(Box<ontology_chain::ReasonArgs>),
    /// Remove the subclass axioms that other subclass axioms entail, as `robot reduce`
    /// does, with its options; other commands can follow in one chain
    Reduce(ontology_chain::ReduceArgs),
    /// Add subclass axioms for the existentials and named conjuncts of equivalences, as
    /// `robot relax` does, with its options; other commands can follow in one chain
    Relax(ontology_chain::RelaxArgs),
    /// Assert the direct superclasses of the form ObjectSomeValuesFrom(p C) for the
    /// properties of --term and --term-file, as `robot materialize` does, with its options;
    /// other commands can follow in one chain. Exits with status 1 when the ontology is
    /// inconsistent or has an unsatisfiable class or property
    Materialize(ontology_chain::MaterializeArgs),
    /// Evaluate a DL query class expression (Manchester syntax by default, functional-style
    /// or JSON) for equivalent classes, superclasses, subclasses and instances
    #[command(hide = true)]
    DlQuery(DlQueryArgs),
    /// Compile the axioms that data can break, such as domains, cardinalities and
    /// disjointness, into closed-world SHACL shapes for a write guard
    Guards(GuardsArgs),
    /// Extract the axioms that preserve every OWL 2 DL entailment over a set of entities,
    /// or measure how many entailments slices of the ontology keep (--evaluate)
    Module(ModuleArgs),
    /// Parse OWL 2 Manchester syntax against an ontology's vocabulary and prefixes
    Parse {
        /// The Manchester syntax text to parse
        text: String,
        /// An ontology file providing vocabulary and prefixes without a database
        #[arg(long)]
        file: Option<PathBuf>,
        #[command(flatten)]
        at: Target,
        #[command(flatten)]
        read: Read,
        /// Grammar production: classExpression, dataRange, individual, literal or axiom
        #[arg(long = "as", default_value = "classExpression")]
        as_: String,
        /// text, ofn, omn or json
        #[arg(long, default_value = "text")]
        format: String,
    },
    /// Add and remove axioms in one commit
    Edit {
        #[command(flatten)]
        at: Target,
        #[command(flatten)]
        read: Read,
        /// A JSON file with a list of axioms to add (repeatable)
        #[arg(long, value_name = "FILE")]
        add: Vec<PathBuf>,
        /// A JSON file with a list of axioms to remove (repeatable)
        #[arg(long, value_name = "FILE")]
        remove: Vec<PathBuf>,
        /// The graph that takes the added axioms (the first graph read by default)
        #[arg(long)]
        target: Option<String>,
        /// Do not declare the entities the added axioms use
        #[arg(long)]
        no_declare: bool,
        /// The commit message
        #[arg(long)]
        message: Option<String>,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
    },
}

#[derive(Args)]
pub struct ClassifyArgs {
    /// An ontology file to classify without a database (Turtle, RDF/XML, OWL
    /// functional-style syntax, … by its extension)
    pub file: Option<PathBuf>,
    /// In a chain from FILE, write the ontology to this file after the command
    /// (repeatable)
    #[arg(short = 'o', long)]
    pub output: Vec<PathBuf>,
    #[command(flatten)]
    pub at: Target,
    #[command(flatten)]
    pub read: Read,
    /// Classify the terminology alone, not the assertions, which a classification
    /// reads by default
    #[arg(long, conflicts_with = "assertions")]
    pub no_assertions: bool,
    /// Classify with the assertions, as the default does
    #[arg(long, hide = true)]
    pub assertions: bool,
    /// Classify by the OWL 2 EL rules alone, as ELK does, leaving out every axiom
    /// outside OWL 2 EL
    #[arg(long)]
    pub el_only: bool,
    /// Write the taxonomy to this named graph in one commit
    #[arg(long)]
    pub target: Option<String>,
    /// The commit message of the write
    #[arg(long)]
    pub message: Option<String>,
    /// Describe this class: its equivalent classes, direct superclasses and
    /// subclasses, and all superclasses
    #[arg(long)]
    pub about: Option<String>,
    /// Worker threads (0: the algorithm pool's share for one call)
    #[arg(long, default_value_t = 0)]
    pub threads: usize,
    /// Exit with status 0 when classes are unsatisfiable but the ontology is
    /// consistent
    #[arg(long)]
    pub allow_unsatisfiable: bool,
    /// Stop the run after this many seconds (fractions allowed)
    #[arg(long)]
    pub timeout: Option<f64>,
    /// When the deadline, cancellation or memory budget stops a classification after
    /// saturation begins, answer what the active EL, Horn or disjunctive tier proved,
    /// with the classes it left open and the consistency it knows, and exit with
    /// status 2. Not with --target, --format ofn or a chain
    #[arg(long)]
    pub partial: bool,
    /// Refuse with an error, as HermiT does, when the classifier would leave an
    /// axiom out or use one only in part, so that the answer is complete for the
    /// whole ontology or there is none. The error names the axioms and the rules
    #[arg(long)]
    pub strict: bool,
    /// The expansion strategy of the disjunctive rules: cautious or eager
    #[arg(long, default_value = "cautious")]
    pub expansion: String,
    #[command(flatten)]
    pub quiet: QuietArg,
    /// ofn, owx, omn, obo, obographs, json or text
    #[arg(long, default_value = "ofn")]
    pub format: String,
    /// The commands that follow in a chain
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
    pub rest: Vec<String>,
}

#[derive(Args)]
pub struct DlQueryArgs {
    /// The class expression to query
    pub expression: String,
    /// An ontology file to query without a database
    #[arg(long)]
    pub file: Option<PathBuf>,
    #[command(flatten)]
    pub at: Target,
    #[command(flatten)]
    pub read: Read,
    /// Syntax of EXPRESSION: manchester, functional or json
    #[arg(long, default_value = "manchester")]
    pub syntax: String,
    /// Reasoning engine: auto, el or rl
    #[arg(long, default_value = "auto")]
    pub reasoning: String,
    /// Run the EL classifier in EL-only mode (ELK)
    #[arg(long)]
    pub el_only: bool,
    /// Answers to compute, comma separated (equivalents,superclasses,directSuperclasses,subclasses,directSubclasses,instances)
    #[arg(long)]
    pub answers: Option<String>,
    /// Maximum entries per answer list
    #[arg(long, default_value_t = 1000)]
    pub limit: usize,
    /// Worker threads for EL classification (0: the algorithm pool's share)
    #[arg(long, default_value_t = 0)]
    pub threads: usize,
    /// Maximum derived facts for OWL 2 RL demand reasoning
    #[arg(long)]
    pub max_derived: Option<usize>,
    /// Stop the query after this many seconds (fractions allowed)
    #[arg(long)]
    pub timeout: Option<f64>,
    /// text or json
    #[arg(long, default_value = "text")]
    pub format: String,
}

#[derive(Args)]
pub struct GuardsArgs {
    /// An ontology file to read without a database
    #[arg(long)]
    pub file: Option<PathBuf>,
    #[command(flatten)]
    pub at: Target,
    #[command(flatten)]
    pub read: Read,
    /// The severity of the shapes: violation, warning or info
    #[arg(long, default_value = "violation")]
    pub severity: String,
    /// Refuse an ontology that compiles to more shapes
    #[arg(long, default_value_t = onto::guards::DEFAULT_MAX_SHAPES)]
    pub max_shapes: usize,
    /// Stop after this many seconds (fractions allowed)
    #[arg(long)]
    pub timeout: Option<f64>,
    /// turtle for the shapes, with a summary on standard error, or json
    #[arg(long, default_value = "turtle")]
    pub format: String,
}

#[derive(Args)]
pub struct ModuleArgs {
    /// The IRI of a class, property, individual or datatype to preserve (repeatable)
    #[arg(long, required = true, value_name = "IRI")]
    pub seed: Vec<String>,
    /// An ontology file to read without a database
    #[arg(long)]
    pub file: Option<PathBuf>,
    #[command(flatten)]
    pub at: Target,
    #[command(flatten)]
    pub read: Read,
    /// The locality: star (the smallest module), bot or top
    #[arg(long, default_value = "star")]
    pub kind: String,
    /// Read the terminology alone, not the assertions
    #[arg(long)]
    pub no_assertions: bool,
    /// Also the annotation assertions, such as labels, about the module's entities
    #[arg(long)]
    pub annotations: bool,
    /// Refuse a module of more axioms
    #[arg(long, default_value_t = onto::locality::DEFAULT_MAX_AXIOMS)]
    pub max_axioms: usize,
    /// Classify the ontology and its slices, and report the entailments over the seed
    /// that each keeps (a local database or --file)
    #[arg(long)]
    pub evaluate: bool,
    /// With --evaluate, an ontology file with the slice of another retrieval strategy
    #[arg(long, requires = "evaluate", value_name = "FILE")]
    pub slice: Option<PathBuf>,
    /// Stop after this many seconds (fractions allowed)
    #[arg(long)]
    pub timeout: Option<f64>,
    /// ofn or json for a module, text or json with --evaluate
    #[arg(long)]
    pub format: Option<String>,
}

/// Where the ontology is: a database directory or a dataset on a server.
#[derive(Args, Debug, Clone)]
pub struct Target {
    /// Database directory
    #[arg(long)]
    pub loc: Option<PathBuf>,
    /// A server to ask instead of a local database (with --dataset)
    #[arg(long)]
    pub server: Option<String>,
    /// The dataset on --server
    #[arg(long, requires = "server")]
    pub dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long)]
    pub insecure_http: bool,
}

/// What ontology to read.
#[derive(Args, Debug, Clone)]
pub struct Read {
    /// A graph read: an IRI or `default` (repeatable; the default graph when none)
    #[arg(long)]
    pub graph: Vec<String>,
    /// Do not follow owl:imports to graphs of the dataset
    #[arg(long)]
    pub no_imports: bool,
    /// lenient or strict
    #[arg(long, default_value = "lenient")]
    pub mode: String,
    /// Validate IRIs in functional-style and OWL/XML files (strict or lenient)
    #[arg(long, env = "SPARKLES_IRI_MODE", default_value_t)]
    pub iri_mode: owl::IriMode,
}

impl Read {
    pub(crate) fn request(&self) -> Result<OntologyRequest> {
        let mut req = OntologyRequest::default();
        if !self.graph.is_empty() {
            req.graphs = self
                .graph
                .iter()
                .map(|g| {
                    GraphRef::parse(g.trim_start_matches('<').trim_end_matches('>'))
                        .map_err(anyhow::Error::msg)
                })
                .collect::<Result<_>>()?;
        }
        if self.no_imports {
            req.imports = ImportMode::None;
        }
        req.mode = owl::Mode::parse(&self.mode)
            .with_context(|| format!("--mode lenient or strict, not {}", self.mode))?;
        Ok(req)
    }

    /// The members of a request body that name the ontology.
    fn body(&self) -> J {
        let mut j = json!({ "imports": !self.no_imports, "mode": self.mode });
        if !self.graph.is_empty() {
            j["graph"] = json!(self.graph);
        }
        j
    }

    /// The query parameters that name the ontology.
    fn query(&self) -> Vec<(String, String)> {
        let mut q: Vec<(String, String)> = self
            .graph
            .iter()
            .map(|g| ("graph".into(), g.clone()))
            .collect();
        if self.no_imports {
            q.push(("imports".into(), "false".into()));
        }
        q.push(("mode".into(), self.mode.clone()));
        q
    }
}

/// Run a command; the exit status of `check` is 1 when a report does not conform.
pub fn run(cmd: OntologyCmd, opts: StoreOptions) -> Result<()> {
    match cmd {
        OntologyCmd::Summary {
            at,
            read,
            inferences,
            format,
        } => {
            let j = match local(&at)? {
                Some(loc) => {
                    let ds = crate::cli::common::open_dataset(loc, opts)?;
                    let mut req = read.request()?;
                    req.inferences = inferences;
                    let o = ds.ontology().open(&req, &Default::default())?;
                    summary_body(&name_of(loc), &o, &req, &renderer(&ds))
                }
                None => {
                    let mut q = read.query();
                    if inferences {
                        q.push(("inferences".into(), "true".into()));
                    }
                    remote_get(&at, "", &q)?
                }
            };
            print_summary(&j, &format)
        }
        OntologyCmd::Axioms {
            at,
            read,
            inferences,
            types,
            about,
            assertions,
            limit,
            offset,
            format,
        } => {
            if !["ofn", "owx", "omn", "obo", "obographs", "json"].contains(&format.as_str()) {
                bail!("unknown --format {format}: ofn, owx, omn, obo, obographs or json");
            }
            match local(&at)? {
                Some(loc) => {
                    let ds = crate::cli::common::open_dataset(loc, opts)?;
                    let mut req = read.request()?;
                    req.inferences = inferences;
                    let o = ds.ontology().open(&req, &Default::default())?;
                    let q = AxiomQuery {
                        types: types.as_deref().map(onto::parse_axiom_types).transpose()?,
                        about: about.clone(),
                        assertions,
                        limit: limit.max(1),
                        offset,
                    };
                    let page = axiom_page(&o, &q, &Default::default())?;
                    if let Some(a) = &about
                        && page.total == 0
                        && !mentioned(&o, a)
                    {
                        bail!("the ontology neither declares nor uses <{a}>");
                    }
                    let r = renderer(&ds);
                    if format == "json" {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&page_body(
                                &name_of(loc),
                                &o,
                                &req,
                                &r,
                                &page
                            ))?
                        );
                    } else {
                        if inferences
                            && let Some(inf) =
                                format_inferences(&opened_json(&name_of(loc), &o, &req))
                        {
                            progress_note!("inferences: {inf}");
                        }
                        let doc = render_ontology_doc(
                            &format,
                            &r,
                            &o.ontology.header,
                            page.items.iter().map(|(a, _)| a),
                        )?;
                        print!("{doc}");
                    }
                }
                None => {
                    let mut q = read.query();
                    if inferences {
                        q.push(("inferences".into(), "true".into()));
                    }
                    if let Some(t) = types {
                        q.push(("type".into(), t));
                    }
                    if let Some(a) = about {
                        q.push(("about".into(), a));
                    }
                    if assertions {
                        q.push(("assertions".into(), "true".into()));
                    }
                    q.push(("limit".into(), limit.to_string()));
                    q.push(("offset".into(), offset.to_string()));
                    let wire_fmt = if format == "json" { "json" } else { "ofn" };
                    q.push(("format".into(), wire_fmt.to_string()));
                    let (text, inf_hdr) = remote_text_with_inferences(&at, "/axioms", &q)?;
                    if format == "json" {
                        let j: J = serde_json::from_str(&text)?;
                        println!("{}", serde_json::to_string_pretty(&j)?);
                    } else {
                        if inferences {
                            progress_note!(
                                "inferences: {}",
                                format_inferences_header(inf_hdr.as_deref())
                            );
                        }
                        if format == "ofn" {
                            print!("{text}");
                        } else {
                            let parsed = owl::ofn_read::parse(&text)?;
                            let r = Renderer::new(parsed.prefixes);
                            let doc = render_ontology_doc(
                                &format,
                                &r,
                                &parsed.header,
                                parsed.axioms.iter(),
                            )?;
                            print!("{doc}");
                        }
                    }
                }
            }
            Ok(())
        }
        OntologyCmd::Entities {
            at,
            read,
            inferences,
            kind,
            limit,
            offset,
            format,
        } => {
            if !["text", "json"].contains(&format.as_str()) {
                bail!("unknown --format {format}: text or json");
            }
            if limit == 0 || limit > MAX_LIMIT {
                bail!("--limit must be an integer from 1 to {MAX_LIMIT}");
            }
            let j = match local(&at)? {
                Some(loc) => {
                    let ds = crate::cli::common::open_dataset(loc, opts)?;
                    let mut req = read.request()?;
                    req.inferences = inferences;
                    let kinds = kind.as_deref().map(parse_entity_kinds).transpose()?;
                    let o = ds.ontology().open(&req, &Default::default())?;
                    entities_body(&name_of(loc), &o, &req, kinds.as_ref(), limit, offset)
                }
                None => {
                    let mut q = read.query();
                    if inferences {
                        q.push(("inferences".into(), "true".into()));
                    }
                    if let Some(k) = kind {
                        q.push(("kind".into(), k));
                    }
                    q.push(("limit".into(), limit.to_string()));
                    q.push(("offset".into(), offset.to_string()));
                    remote_get(&at, "/entities", &q)?
                }
            };
            print_entities(&j, &format)
        }
        OntologyCmd::Entity {
            iri,
            at,
            read,
            inferences,
            kind,
            assertions,
            limit,
            format,
        } => {
            if !["text", "json"].contains(&format.as_str()) {
                bail!("unknown --format {format}: text or json");
            }
            if limit == 0 || limit > MAX_LIMIT {
                bail!("--limit must be an integer from 1 to {MAX_LIMIT}");
            }
            let parsed_kind = match &kind {
                None => None,
                Some(k) => Some(owl::EntityKind::parse(k).ok_or_else(|| {
                    anyhow::anyhow!(
                        "--kind must be one of {}, not '{k}'",
                        owl::EntityKind::ALL.map(|k| k.name()).join(", ")
                    )
                })?),
            };
            let trimmed = iri
                .strip_prefix('<')
                .and_then(|s| s.strip_suffix('>'))
                .unwrap_or(iri.as_str());
            if trimmed.is_empty() {
                bail!("entity IRI must not be empty");
            }
            let j = match local(&at)? {
                Some(loc) => {
                    let ds = crate::cli::common::open_dataset(loc, opts)?;
                    let expanded = crate::http::ontology::expand_iri_arg(&iri, &ds.prefixes());
                    let mut req = read.request()?;
                    req.inferences = inferences;
                    let o = ds.ontology().open(&req, &Default::default())?;
                    let q = EntityQuery {
                        iri: expanded,
                        kind: parsed_kind,
                        assertions,
                        limit,
                    };
                    entity_body(
                        &name_of(loc),
                        &o,
                        &req,
                        &renderer(&ds),
                        &q,
                        &Default::default(),
                    )?
                }
                None => {
                    let resolved_iri = if !(iri.starts_with('<') && iri.ends_with('>'))
                        && !iri.contains("://")
                        && iri.contains(':')
                    {
                        let prefixes = remote_prefixes(&at)?;
                        crate::http::ontology::expand_iri_arg(&iri, &prefixes)
                    } else {
                        trimmed.to_string()
                    };
                    let mut q = read.query();
                    if inferences {
                        q.push(("inferences".into(), "true".into()));
                    }
                    q.push(("iri".into(), resolved_iri));
                    if let Some(k) = kind {
                        q.push(("kind".into(), k));
                    }
                    if assertions {
                        q.push(("assertions".into(), "true".into()));
                    }
                    q.push(("limit".into(), limit.to_string()));
                    remote_get(&at, "/entity", &q)?
                }
            };
            print_entity(&j, &format)
        }
        OntologyCmd::Check {
            file,
            output,
            at,
            read,
            inferences,
            profile,
            no_assertions,
            max_violations,
            quiet,
            format,
            rest,
        } => {
            if file.is_some() && inferences {
                bail!(
                    "--inferences reads a database's materialized inferences: name --loc or --server, not a FILE"
                );
            }
            let chain = chain_head(&file, &at, &rest, &output)?;
            let profiles = onto::parse_profiles(&profile)?;
            if profiles.is_empty() {
                bail!("--profile names no profile: el, ql, rl, dl or all");
            }
            let check = CheckRequest {
                profiles: profiles.clone(),
                assertions: !no_assertions,
                max_violations: max_violations.max(1),
            };
            let loc = if file.is_some() {
                at.loc.as_deref()
            } else {
                local(&at)?
            };
            let bar = Bar::new(quiet.quiet);
            let j = match (file, loc) {
                (Some(f), Some(_)) => {
                    not_a_chain(&f)?;
                    bail!("check a FILE or a database (--loc), not both")
                }
                (Some(f), None) => check_file(&f, &read, &check, &bar)?,
                (None, Some(loc)) => {
                    let ds = crate::cli::common::open_dataset(loc, opts.clone())?;
                    let mut req = read.request()?;
                    req.inferences = inferences;
                    bar.report(0.0, READING);
                    let o = ds.ontology().open(&req, &Default::default())?;
                    bar.report(0.3, CHECKING);
                    let reports = check_opened(&o, &check, &Default::default())?;
                    check_body(
                        &name_of(loc),
                        &o,
                        &req,
                        &renderer(&ds),
                        &reports,
                        check.assertions,
                    )
                }
                (None, None) => {
                    let mut body = read.body();
                    if inferences {
                        body["inferences"] = json!(true);
                    }
                    body["profiles"] =
                        json!(profiles.iter().map(|p| p.as_str()).collect::<Vec<_>>());
                    body["assertions"] = json!(!no_assertions);
                    body["maxViolations"] = json!(check.max_violations);
                    bar.report(0.0, CHECKING);
                    remote_post(&at, "/check", &body)?
                }
            };
            bar.finish();
            let ok = finish_check(&j, &format)?;
            match chain {
                Some(f) => ontology_chain::resume(&f, &read, 0, output, rest, ok, opts),
                None if !ok => std::process::exit(1),
                None => Ok(()),
            }
        }
        OntologyCmd::Classify(ClassifyArgs {
            file,
            output,
            at,
            read,
            no_assertions,
            assertions: _,
            el_only,
            target,
            message,
            about,
            threads,
            allow_unsatisfiable,
            timeout,
            partial,
            strict,
            expansion,
            quiet,
            format,
            rest,
        }) => {
            if !["ofn", "owx", "omn", "obo", "obographs", "json", "text"].contains(&format.as_str())
            {
                bail!("unknown --format {format}: ofn, owx, omn, obo, obographs, json or text");
            }
            let assertions = !no_assertions;
            let chain = chain_head(&file, &at, &rest, &output)?;
            if chain.is_some() && target.is_some() {
                bail!("--target writes to a database: a chain from a FILE writes files");
            }
            if partial && chain.is_some() {
                bail!(
                    "--partial answers in part, which a chain does not transform: leave out --partial"
                );
            }
            if partial && is_doc_format(&format) {
                bail!(
                    "--format {format} has no place to say that an answer is partial: name --format json or text"
                );
            }
            if partial && target.is_some() {
                bail!("--target writes a complete taxonomy: leave out --partial");
            }
            let timeout_dur = checked_timeout(timeout)?;
            let expansion = sparkles::handles::ontology::wire::expansion_of(Some(&expansion))
                .map_err(|e| anyhow::anyhow!("--{e}"))?;
            let qopts = sparkles::sparql::QueryOptions {
                timeout: timeout_dur,
                ..Default::default()
            };
            let about = about
                .as_deref()
                .map(|a| a.trim_start_matches('<').trim_end_matches('>').to_string());
            let c = ClassifyRequest {
                assertions,
                threads,
                target: target
                    .as_deref()
                    .map(|g| {
                        GraphRef::parse(g.trim_start_matches('<').trim_end_matches('>'))
                            .map_err(anyhow::Error::msg)
                    })
                    .transpose()?,
                message: message.clone(),
                about: about.clone(),
                el_only,
                partial,
                strict,
                skip_coverage: false,
                expansion,
            };
            let q = ClassifyQuery {
                projection: None,
                languages: Vec::new(),
                about: about.clone(),
                nodes: false,
                limit: MAX_LIMIT,
                offset: 0,
            };
            let loc = if file.is_some() {
                at.loc.as_deref()
            } else {
                local(&at)?
            };
            let bar = Bar::new(quiet.quiet);
            let local_run = |ds: &sparkles::Dataset, name: &str| -> Result<(J, String)> {
                let req = read.request()?;
                bar.report(0.3, CLASSIFYING);
                let out = ds.ontology().classify(&req, &c, &qopts)?;
                let r = renderer(ds);
                let j = classify_body(name, &out, &req, &r, &q)?;
                let doc = if is_doc_format(&format) {
                    render_ontology_doc(
                        &format,
                        &r,
                        &owl::Header::default(),
                        out.classification.taxonomy.axioms().iter(),
                    )?
                } else {
                    String::new()
                };
                Ok((j, doc))
            };
            let (j, doc) = match (file, loc) {
                (Some(f), Some(_)) => {
                    not_a_chain(&f)?;
                    bail!("classify a FILE or a database (--loc), not both")
                }
                (Some(_), None) if c.target.is_some() => {
                    bail!("--target writes to a database: name --loc or --server, not a FILE")
                }
                (Some(f), None) => {
                    let req = read.request()?;
                    bar.report(0.0, READING);
                    match OntologyFile::read_with_iri_mode(&f, &req, 0, read.iri_mode)? {
                        // the file's axioms, read without a database
                        Some(file) => {
                            bar.report(0.3, CLASSIFYING);
                            classify_body_of_file(&file, &c, &read, about.clone(), &format, &qopts)?
                        }
                        None => {
                            let ds = load_file_dataset(&f, read.iri_mode)?;
                            local_run(&ds, &f.display().to_string())?
                        }
                    }
                }
                (None, Some(loc)) => {
                    let ds = crate::cli::common::open_dataset(loc, opts.clone())?;
                    local_run(&ds, &name_of(loc))?
                }
                (None, None) => {
                    let mut body = read.body();
                    body["assertions"] = json!(assertions);
                    body["threads"] = json!(threads);
                    body["limit"] = json!(MAX_LIMIT);
                    if partial {
                        body["partial"] = json!(true);
                    }
                    if el_only {
                        body["elOnly"] = json!(true);
                    }
                    if strict {
                        body["strict"] = json!(true);
                    }
                    if c.expansion == sparkles::owl::classify::Expansion::Eager {
                        body["expansion"] = json!("eager");
                    }
                    if let Some(t) = &target {
                        body["target"] = json!(t);
                    }
                    if let Some(m) = &message {
                        body["message"] = json!(m);
                    }
                    if let Some(a) = &q.about {
                        body["about"] = json!(a);
                    }
                    let path = match timeout {
                        Some(t) => format!("/classify?timeout={t}"),
                        None => "/classify".to_string(),
                    };
                    bar.report(0.0, CLASSIFYING);
                    let j = remote_post(&at, &path, &body)?;
                    let doc = if is_doc_format(&format) {
                        // the kept classification answers the second request
                        if let Some(o) = body.as_object_mut() {
                            o.remove("target");
                            o.remove("message");
                            o.remove("about");
                        }
                        let sep = if path.contains('?') { '&' } else { '?' };
                        let ofn_text =
                            remote_post_text(&at, &format!("{path}{sep}format=ofn"), &body)?;
                        if format == "ofn" {
                            ofn_text
                        } else {
                            let parsed = owl::ofn_read::parse(&ofn_text)?;
                            let r = Renderer::new(parsed.prefixes);
                            render_ontology_doc(&format, &r, &parsed.header, parsed.axioms.iter())?
                        }
                    } else {
                        String::new()
                    };
                    (j, doc)
                }
            };
            bar.finish();
            let ok = finish_classify(&j, &doc, &format, allow_unsatisfiable)?;
            match chain {
                Some(f) => ontology_chain::resume(&f, &read, threads, output, rest, ok, opts),
                None if !ok => std::process::exit(1),
                None if j["partial"].as_bool() == Some(true) => std::process::exit(2),
                None => Ok(()),
            }
        }
        OntologyCmd::Reason(a) => ontology_chain::run(ontology_chain::Step::Reason(a), opts),
        OntologyCmd::Reduce(a) => ontology_chain::run(ontology_chain::Step::Reduce(a), opts),
        OntologyCmd::Relax(a) => ontology_chain::run(ontology_chain::Step::Relax(a), opts),
        OntologyCmd::Materialize(a) => {
            ontology_chain::run(ontology_chain::Step::Materialize(a), opts)
        }
        OntologyCmd::DlQuery(DlQueryArgs {
            expression,
            file,
            at,
            read,
            syntax,
            reasoning,
            el_only,
            answers,
            limit,
            threads,
            max_derived,
            timeout,
            format,
        }) => {
            if !["text", "json"].contains(&format.as_str()) {
                bail!("unknown --format {format}: text or json");
            }
            if !["manchester", "functional", "json"].contains(&syntax.as_str()) {
                bail!("unknown --syntax {syntax}: manchester, functional or json");
            }
            if file.is_some() && at.loc.is_some() {
                bail!("query a --file or a database (--loc), not both");
            }
            if file.is_some() && at.dataset.is_some() {
                bail!("query a --file or a dataset on --server, not both");
            }
            let timeout_dur = checked_timeout(timeout)?;
            let expr_val = if syntax == "json" {
                let v: J = serde_json::from_str(&expression)
                    .context("EXPRESSION: invalid JSON class expression")?;
                if !v.is_object() {
                    bail!("EXPRESSION: JSON class expression must be an object");
                }
                v
            } else {
                J::String(expression)
            };
            let mut wire = serde_json::Map::new();
            wire.insert("expression".into(), expr_val.clone());
            if syntax != "json" {
                wire.insert("syntax".into(), J::String(syntax.clone()));
            }
            wire.insert("reasoning".into(), J::String(reasoning.clone()));
            if el_only {
                wire.insert("elOnly".into(), json!(true));
            }
            if let Some(a) = &answers {
                wire.insert("answers".into(), J::String(a.clone()));
            }
            wire.insert("limit".into(), json!(limit));
            wire.insert("threads".into(), json!(threads));
            if let Some(m) = max_derived {
                wire.insert("maxDerived".into(), json!(m));
            }
            let qopts = sparkles::sparql::QueryOptions {
                timeout: timeout_dur,
                ..Default::default()
            };
            let run_local = |ds: &sparkles::Dataset, name: &str| -> Result<J> {
                let req = read.request()?;
                let (q, limit) = onto::wire::dl_query_of(&wire)?;
                let handle = ds.ontology();
                let opts = handle.anchored(&qopts)?;
                let opened = handle.open(&req, &opts)?;
                let prefixes: Vec<(String, String)> = ds.prefixes().into_iter().collect();
                let (q, parsed_vocab) = onto::wire::dl_expression_with_vocabulary(
                    &handle, &opened, &wire, q, &prefixes, &opts,
                )
                .map_err(|e| format_manchester_cli_err(e, &format))?;
                let dl_opts = match &parsed_vocab {
                    Some(v) => sparkles::sparql::QueryOptions {
                        max_memory_bytes: opts
                            .max_memory_bytes
                            .map(|limit| limit.saturating_sub(v.admitted_bytes())),
                        ..opts.clone()
                    },
                    None => opts.clone(),
                };
                let out = handle.dl_query_opened_admitted(opened, &req, &q, &dl_opts)?;
                let vocab = match parsed_vocab {
                    Some(v) => v,
                    None => {
                        let vocab_opts = sparkles::sparql::QueryOptions {
                            max_memory_bytes: opts
                                .max_memory_bytes
                                .map(|limit| limit.saturating_sub(out.admitted_bytes())),
                            ..opts.clone()
                        };
                        handle.vocabulary_admitted(&out.opened, &vocab_opts)?
                    }
                };
                Ok(onto::wire::dl_query_body(
                    name,
                    &out,
                    &req,
                    &renderer(ds),
                    &vocab,
                    limit,
                ))
            };
            let j = if let Some(f) = file {
                let ds = load_file_dataset(&f, read.iri_mode)?;
                run_local(&ds, &f.display().to_string())?
            } else {
                match local(&at)? {
                    Some(loc) => {
                        let ds = crate::cli::common::open_dataset(loc, opts)?;
                        run_local(&ds, &name_of(loc))?
                    }
                    None => {
                        let mut body = read.body();
                        if let Some(obj) = body.as_object_mut() {
                            for (k, v) in wire {
                                obj.insert(k, v);
                            }
                        }
                        let path = match timeout {
                            Some(t) => format!("/dl-query?timeout={t}"),
                            None => "/dl-query".to_string(),
                        };
                        remote_post(&at, &path, &body)?
                    }
                }
            };
            print_dl_query(&j, &format)
        }
        OntologyCmd::Guards(g) => guards(g, opts),
        OntologyCmd::Module(m) => module(m, opts),
        OntologyCmd::Parse {
            text,
            file,
            at,
            read,
            as_,
            format,
        } => {
            if !["text", "ofn", "omn", "json"].contains(&format.as_str()) {
                bail!("unknown --format {format}: text, ofn, omn or json");
            }
            if file.is_some() && at.loc.is_some() {
                bail!("parse against a --file or a database (--loc), not both");
            }
            if file.is_some() && at.dataset.is_some() {
                bail!("parse against a --file or a dataset on --server, not both");
            }
            let what = onto::wire::what_of(Some(&as_))?;
            let run_local = |ds: &sparkles::Dataset, name: &str| -> Result<J> {
                let req = read.request()?;
                let handle = ds.ontology();
                let qopts = sparkles::sparql::QueryOptions::default();
                let opts = handle.anchored(&qopts)?;
                let opened = handle.open(&req, &opts)?;
                let (parsed, vocab) = handle
                    .parse_manchester_with_vocabulary(&opened, &text, what, &opts)
                    .map_err(|e| format_manchester_cli_err(e, &format))?;
                Ok(onto::wire::parse_body(
                    name,
                    &opened,
                    &req,
                    &renderer(ds),
                    &vocab,
                    what,
                    &parsed,
                ))
            };
            let j = if let Some(f) = file {
                let ds = load_file_dataset(&f, read.iri_mode)?;
                run_local(&ds, &f.display().to_string())?
            } else {
                match local(&at)? {
                    Some(loc) => {
                        let ds = crate::cli::common::open_dataset(loc, opts)?;
                        run_local(&ds, &name_of(loc))?
                    }
                    None => {
                        let mut body = read.body();
                        body["text"] = json!(text);
                        body["as"] = json!(as_);
                        remote_post(&at, "/parse", &body)?
                    }
                }
            };
            print_parse(&j, &format)
        }
        OntologyCmd::Edit {
            at,
            read,
            add,
            remove,
            target,
            no_declare,
            message,
            format,
        } => {
            let add = axioms_of(&add)?;
            let remove = axioms_of(&remove)?;
            if add.is_empty() && remove.is_empty() {
                bail!("name axioms to add (--add FILE) or remove (--remove FILE)");
            }
            let j = match local(&at)? {
                Some(loc) => {
                    let ds = crate::cli::common::open_dataset(loc, opts)?;
                    let req = read.request()?;
                    let edit = EditRequest {
                        add,
                        remove,
                        declare: Some(!no_declare),
                        graph: target
                            .as_deref()
                            .map(|g| GraphRef::parse(g).map_err(anyhow::Error::msg))
                            .transpose()?,
                        message,
                    };
                    let e = ds.ontology().edit(&req, &edit, &Default::default())?;
                    edit_body(&e, &renderer(&ds))
                }
                None => {
                    let mut body = read.body();
                    body["add"] = J::Array(add.iter().map(owl::json::axiom).collect());
                    body["remove"] = J::Array(remove.iter().map(owl::json::axiom).collect());
                    body["declare"] = json!(!no_declare);
                    if let Some(t) = target {
                        body["target"] = json!(t);
                    }
                    if let Some(m) = message {
                        body["message"] = json!(m);
                    }
                    remote_post(&at, "/axioms", &body)?
                }
            };
            match format.as_str() {
                "json" => println!("{}", serde_json::to_string_pretty(&j)?),
                "text" => {
                    let n = |k: &str| j[k].as_u64().unwrap_or(0);
                    println!(
                        "added {} axioms ({} already present), removed {} ({} absent); {} triples inserted, {} deleted, {} kept",
                        n("added"),
                        n("present"),
                        n("removed"),
                        j["absent"].as_array().map_or(0, Vec::len),
                        n("inserted"),
                        n("deleted"),
                        n("kept"),
                    );
                    for d in j["declared"].as_array().into_iter().flatten() {
                        println!("declared {}", d.as_str().unwrap_or(""));
                    }
                }
                f => bail!("unknown --format {f}: text or json"),
            }
            Ok(())
        }
    }
}

/// The file a chain that starts with `classify FILE` or `check FILE` reads, or `None`
/// when the command is alone. FILE is the first positional argument, and the next
/// command of the chain is the second, so the boundary between them is exact.
fn chain_head(
    file: &Option<PathBuf>,
    at: &Target,
    rest: &[String],
    output: &[PathBuf],
) -> Result<Option<PathBuf>> {
    if rest.is_empty() && output.is_empty() {
        return Ok(None);
    }
    match file {
        Some(f) if at.loc.is_none() && at.server.is_none() => Ok(Some(f.clone())),
        _ => bail!(
            "a chain from classify or check starts with a FILE; a chain from a database starts with reason, reduce, relax or materialize and --loc"
        ),
    }
}

/// Refuse a command name where FILE stands beside `--loc`, which would start a chain from
/// a database, with the commands that can.
fn not_a_chain(f: &Path) -> Result<()> {
    if matches!(
        f.to_str(),
        Some("reason" | "reduce" | "relax" | "classify" | "check")
    ) {
        bail!(
            "a chain from a database starts with reason, reduce, relax or materialize and --loc, not with classify or check"
        );
    }
    Ok(())
}

fn is_doc_format(format: &str) -> bool {
    matches!(format, "ofn" | "owx" | "omn" | "obo" | "obographs")
}

fn render_ontology_doc<'a>(
    format: &str,
    r: &Renderer,
    header: &owl::Header,
    axioms: impl IntoIterator<Item = &'a Axiom>,
) -> Result<String> {
    match format {
        "ofn" => Ok(owl::ofn::document(r, header, axioms)),
        "owx" => Ok(owl::owx::document(r, header, axioms)?),
        "omn" => {
            let (s, rep) =
                owl::manchester::document(r, header, axioms, owl::WriteOptions::default())?;
            if rep.skipped_count > 0 {
                progress_note!(
                    "WARN --format omn omitted {} axioms that Manchester syntax cannot represent",
                    rep.skipped_count
                );
            }
            if rep.skipped_header_count > 0 {
                progress_note!(
                    "WARN --format omn omitted {} header annotations that Manchester syntax cannot represent",
                    rep.skipped_header_count
                );
            }
            Ok(s)
        }
        "obo" => {
            let (s, rep) = owl::obo::document(r, header, axioms, owl::WriteOptions::default())?;
            if rep.skipped_count > 0 {
                progress_note!(
                    "WARN --format obo omitted {} axioms that OBO 1.4 cannot represent",
                    rep.skipped_count
                );
            }
            if rep.skipped_header_count > 0 {
                progress_note!(
                    "WARN --format obo omitted {} header annotations that OBO 1.4 cannot represent",
                    rep.skipped_header_count
                );
            }
            Ok(s)
        }
        "obographs" => {
            let (s, rep) =
                owl::obographs::document(r, header, axioms, owl::WriteOptions::default())?;
            if rep.skipped_count > 0 {
                progress_note!(
                    "WARN --format obographs omitted {} axioms that OBO Graphs JSON cannot represent",
                    rep.skipped_count
                );
            }
            if rep.skipped_header_count > 0 {
                progress_note!(
                    "WARN --format obographs omitted {} header annotations that OBO Graphs JSON cannot represent",
                    rep.skipped_header_count
                );
            }
            Ok(s)
        }
        f => bail!("unknown --format {f}: ofn, owx, omn, obo, obographs, json or text"),
    }
}

/// The classification of an ontology file read without a database, as the answer's
/// JSON body and the taxonomy in the requested ontology document syntax.
pub(crate) fn classify_body_of_file(
    file: &OntologyFile,
    c: &ClassifyRequest,
    read: &Read,
    about: Option<String>,
    format: &str,
    opts: &sparkles::sparql::QueryOptions,
) -> Result<(J, String)> {
    let req = read.request()?;
    let q = ClassifyQuery {
        projection: None,
        languages: Vec::new(),
        about,
        nodes: false,
        limit: MAX_LIMIT,
        offset: 0,
    };
    let out = file.classify(c, opts)?;
    let r = file.renderer();
    let view = file.view();
    let j = classification_body(
        &file.name,
        &ClassificationView {
            read: &view,
            classification: &out.classification,
            excluded: &out.excluded,
            reused: false,
            written: None,
        },
        &req,
        &r,
        &q,
    )?;
    let doc = if is_doc_format(format) {
        render_ontology_doc(
            format,
            &r,
            &owl::Header::default(),
            out.classification.taxonomy.axioms().iter(),
        )?
    } else {
        String::new()
    };
    Ok((j, doc))
}

/// Print a classification; false when the exit status is 1: the ontology is
/// inconsistent, or it has unsatisfiable classes and they are not allowed. A partial
/// answer also gets a note on stderr, since its exit status of 2 is a usage error's too.
pub(crate) fn finish_classify(
    j: &J,
    doc: &str,
    format: &str,
    allow_unsatisfiable: bool,
) -> Result<bool> {
    match format {
        "ofn" | "owx" | "omn" | "obo" | "obographs" => print!("{doc}"),
        "json" => println!("{}", serde_json::to_string_pretty(j)?),
        "text" => print_classify(j)?,
        f => bail!("unknown --format {f}: ofn, owx, omn, obo, obographs, json or text"),
    }
    if j["partial"].as_bool() == Some(true) {
        crate::cli::report::diagnostic(
            "incomplete-classification",
            format_args!(
                "partial answer: the run stopped before it finished, {} classes may miss superclasses, consistency {}",
                j["incompleteCount"].as_u64().unwrap_or(0),
                j["consistency"].as_str().unwrap_or("unknown"),
            ),
            "Review coverage and classification limits.",
        );
    } else if j["stats"]["coverageStopped"].as_bool() == Some(true) {
        crate::cli::report::diagnostic(
            "incomplete-classification",
            format_args!(
                "incomplete answer: a deadline, a cancellation or the memory budget stopped the check of which classes keep their answer, so all {} classes may miss entailments. Consistency is unknown.",
                j["incompleteCount"].as_u64().unwrap_or(0),
            ),
            "Review coverage and classification limits.",
        );
    } else if j["complete"].as_bool() == Some(false) {
        // as ELK warns of the axioms outside its fragment
        crate::cli::report::diagnostic(
            "incomplete-classification",
            format_args!(
                "incomplete answer: {} axioms left out or used in part, {} triples that map to no axiom, {} classes may miss entailments, consistency {}; --strict refuses instead",
                j["excludedCount"].as_u64().unwrap_or(0),
                j["stats"]["unmapped"].as_u64().unwrap_or(0),
                j["incompleteCount"].as_u64().unwrap_or(0),
                j["consistency"].as_str().unwrap_or("unknown"),
            ),
            "Review coverage and classification limits.",
        );
    }
    let consistent = j["consistent"].as_bool().unwrap_or(false);
    let unsat = j["unsatisfiableCount"].as_u64().unwrap_or(0);
    Ok(consistent && (unsat == 0 || allow_unsatisfiable))
}

/// Print the profile reports; false when one does not conform.
pub(crate) fn finish_check(j: &J, format: &str) -> Result<bool> {
    print_check(j, format)?;
    Ok(j["conforms"].as_bool().unwrap_or(false))
}

/// `sparkles ontology guards`: print the shapes, and what they leave unenforced.
fn guards(g: GuardsArgs, opts: StoreOptions) -> Result<()> {
    if !["turtle", "json"].contains(&g.format.as_str()) {
        bail!("unknown --format {}: turtle or json", g.format);
    }
    if g.file.is_some() && (g.at.loc.is_some() || g.at.dataset.is_some()) {
        bail!("read a --file or a dataset, not both");
    }
    let mut wire = serde_json::Map::new();
    wire.insert("severity".into(), json!(g.severity));
    wire.insert("maxShapes".into(), json!(g.max_shapes));
    let request = onto::wire::guard_request_of(&wire)?;
    let qopts = sparkles::sparql::QueryOptions {
        timeout: checked_timeout(g.timeout)?,
        ..Default::default()
    };
    let run_local = |ds: &sparkles::Dataset, name: &str| -> Result<J> {
        let req = g.read.request()?;
        let handle = ds.ontology();
        let opts = handle.anchored(&qopts)?;
        let out = handle.shacl_guards(&req, &request, &opts)?;
        Ok(onto::wire::guards_body(name, &out, &req, &opts)?.into_json())
    };
    let j = if let Some(f) = &g.file {
        let ds = load_file_dataset(f, g.read.iri_mode)?;
        run_local(&ds, &f.display().to_string())?
    } else if let Some(loc) = local(&g.at)? {
        let ds = crate::cli::common::open_dataset(loc, opts)?;
        run_local(&ds, &name_of(loc))?
    } else {
        let mut body = g.read.body();
        for (k, v) in wire {
            body[k.as_str()] = v;
        }
        let mut path = "/guards".to_string();
        if let Some(t) = g.timeout {
            path.push_str(&format!("?timeout={t}"));
        }
        remote_post(&g.at, &path, &body)?
    };
    if g.format == "json" {
        println!("{}", serde_json::to_string_pretty(&j)?);
        return Ok(());
    }
    print!("{}", j["shapes"].as_str().unwrap_or(""));
    progress_note!(
        "{} shapes enforce {} axioms, and {} axioms are not enforced as a whole",
        j["shapeCount"],
        j["enforcedAxioms"],
        j["unenforcedAxioms"]
    );
    for u in j["unenforced"].as_array().into_iter().flatten() {
        let part = if u["partial"] == J::Bool(true) {
            " in part"
        } else {
            ""
        };
        progress_note!(
            "not enforced{part}: {}: {}",
            u["axiom"].as_str().unwrap_or(""),
            u["reason"].as_str().unwrap_or("")
        );
    }
    if j["unmapped"].as_u64().unwrap_or(0) > 0 {
        progress_note!(
            "{} triples map to no axiom, and no shape enforces them",
            j["unmapped"]
        );
    }
    Ok(())
}

/// `sparkles ontology module`: print a module, or the evaluation of the slices of a seed.
fn module(m: ModuleArgs, opts: StoreOptions) -> Result<()> {
    let text = if m.evaluate { "text" } else { "ofn" };
    let format = m.format.as_deref().unwrap_or(text);
    if ![text, "json"].contains(&format) {
        bail!("unknown --format {format}: {text} or json");
    }
    if m.file.is_some() && (m.at.loc.is_some() || m.at.dataset.is_some()) {
        bail!("read a --file or a dataset, not both");
    }
    let mut wire = serde_json::Map::new();
    wire.insert("seed".into(), json!(m.seed));
    wire.insert("kind".into(), json!(m.kind));
    wire.insert("assertions".into(), json!(!m.no_assertions));
    wire.insert("annotations".into(), json!(m.annotations));
    wire.insert("maxAxioms".into(), json!(m.max_axioms));
    let request = onto::wire::module_request_of(&wire)?;
    let qopts = sparkles::sparql::QueryOptions {
        timeout: checked_timeout(m.timeout)?,
        ..Default::default()
    };
    let slice = m
        .slice
        .as_deref()
        .map(|f| -> Result<Vec<Axiom>> {
            let handle = load_file_dataset(f, m.read.iri_mode)?.ontology();
            let opts = handle.anchored(&qopts)?;
            Ok(handle
                .open(&OntologyRequest::default(), &opts)?
                .logical_axioms(&opts)?)
        })
        .transpose()?;
    let run_local = |ds: &sparkles::Dataset, name: &str| -> Result<J> {
        let req = m.read.request()?;
        let handle = ds.ontology();
        let opts = handle.anchored(&qopts)?;
        let body = if m.evaluate {
            let e = handle.evaluate_slices(&req, &request.seed, slice.as_deref(), &opts)?;
            onto::wire::slices_body(name, &e, &req, &opts)?
        } else {
            let out = handle.module(&req, &request, &opts)?;
            if format == "ofn" {
                let header = owl::Header::default();
                print!(
                    "{}",
                    owl::ofn::document(&renderer(ds), &header, &out.axioms)
                );
            }
            onto::wire::module_body(name, &out, &req, &renderer(ds), &opts)?
        };
        Ok(body.into_json())
    };
    let j = if let Some(f) = &m.file {
        let ds = load_file_dataset(f, m.read.iri_mode)?;
        run_local(&ds, &f.display().to_string())?
    } else if let Some(loc) = local(&m.at)? {
        let ds = crate::cli::common::open_dataset(loc, opts)?;
        run_local(&ds, &name_of(loc))?
    } else {
        if m.evaluate {
            bail!("--evaluate reads a database (--loc) or a --file");
        }
        let mut body = m.read.body();
        for (k, v) in wire {
            body[k.as_str()] = v;
        }
        let mut path = "/module".to_string();
        if let Some(t) = m.timeout {
            path.push_str(&format!("?timeout={t}"));
        }
        let j = remote_post(&m.at, &path, &body)?;
        if format == "ofn" {
            println!("Ontology(");
            for a in j["axioms"].as_array().into_iter().flatten() {
                let axiom = owl::json::read_axiom(&a["axiom"])
                    .map_err(|e| anyhow::anyhow!("the server's module: {e}"))?;
                println!("{axiom}");
            }
            println!(")");
        }
        j
    };
    if format == "json" {
        println!("{}", serde_json::to_string_pretty(&j)?);
    } else if m.evaluate {
        println!(
            "{} entailments over {} entities",
            j["entailments"],
            request.seed.len()
        );
        for s in j["slices"].as_array().into_iter().flatten() {
            println!(
                "{}: {} axioms, {} entailments kept, {} lost",
                s["name"].as_str().unwrap_or(""),
                s["axioms"],
                s["kept"],
                s["lost"]
            );
            for x in s["missing"].as_array().into_iter().flatten() {
                println!("  - {}", x.as_str().unwrap_or(""));
            }
        }
        if j["complete"] != J::Bool(true) {
            progress_note!(
                "the classification of the ontology is incomplete, so it can miss entailments that no slice is charged for"
            );
        }
    } else {
        progress_note!(
            "{} of {} logical axioms ({} module)",
            j["logicalAxioms"],
            j["ontologyAxioms"],
            j["kind"].as_str().unwrap_or("")
        );
        for u in j["unknown"].as_array().into_iter().flatten() {
            progress_note!(
                "the ontology does not mention <{}>",
                u.as_str().unwrap_or("")
            );
        }
        if j["unmapped"].as_u64().unwrap_or(0) > 0 {
            progress_note!(
                "{} triples map to no axiom, and no module holds their meaning",
                j["unmapped"]
            );
        }
    }
    Ok(())
}

/// The database directory, or `None` for a server; one of them is needed.
fn local(at: &Target) -> Result<Option<&Path>> {
    match (&at.loc, &at.server) {
        (Some(l), _) => Ok(Some(l.as_path())),
        (None, Some(_)) => Ok(None),
        (None, None) => {
            bail!("name a database directory (--store) or a server (--server with --dataset)")
        }
    }
}

fn name_of(loc: &Path) -> String {
    loc.file_name().map_or_else(
        || loc.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn renderer(ds: &sparkles::Dataset) -> Renderer {
    Renderer::new(ds.prefixes())
}

fn load_file_dataset(f: &Path, iri_mode: owl::IriMode) -> Result<sparkles::Dataset> {
    onto::file::load_dataset(f, iri_mode).with_context(|| format!("cannot read {}", f.display()))
}

fn checked_timeout(timeout: Option<f64>) -> Result<Option<std::time::Duration>> {
    match timeout {
        None => Ok(None),
        Some(t) if !(t.is_finite() && t > 0.0) => bail!("--timeout: a positive number of seconds"),
        Some(t) => std::time::Duration::try_from_secs_f64(t)
            .map(Some)
            .map_err(|_| anyhow::anyhow!("--timeout: value out of range")),
    }
}

fn format_manchester_cli_err(e: sparkles::Error, format: &str) -> anyhow::Error {
    if let sparkles::Error::Component(c) = &e
        && c.component == "owl"
        && let Some(f) = c
            .source
            .as_ref()
            .and_then(|s| s.downcast_ref::<onto::dl_query::ManchesterFailure>())
    {
        let j = f.json();
        if format == "json" {
            return anyhow::anyhow!(
                "{}",
                serde_json::to_string_pretty(&j).unwrap_or_else(|_| j.to_string())
            );
        }
        let reason = j["reason"].as_str().unwrap_or("syntax");
        let start = j["start"].as_u64().unwrap_or(0);
        let end = j["end"].as_u64().unwrap_or(start);
        let mut msg = format!("{e} (reason: {reason}, span: {start}..{end})");
        if let Some(cands) = j["candidates"].as_array().filter(|a| !a.is_empty()) {
            let list: Vec<String> = cands
                .iter()
                .map(|c| {
                    let iri = c["iri"].as_str().unwrap_or("");
                    match c["label"].as_str() {
                        Some(l) => format!("{iri} ({l})"),
                        None => iri.to_string(),
                    }
                })
                .collect();
            msg.push_str(&format!("; candidates: {}", list.join(", ")));
        }
        return anyhow::anyhow!(msg);
    }
    e.into()
}

/// The axioms of JSON files, each a list of axioms or one axiom.
fn axioms_of(files: &[PathBuf]) -> Result<Vec<Axiom>> {
    let mut out = Vec::new();
    for f in files {
        let text =
            std::fs::read_to_string(f).with_context(|| format!("cannot read {}", f.display()))?;
        let j: J = serde_json::from_str(&text)
            .with_context(|| format!("{}: invalid JSON", f.display()))?;
        let items = match j {
            J::Array(a) => a,
            j => vec![j],
        };
        for (i, v) in items.iter().enumerate() {
            out.push(
                owl::json::read_axiom(v)
                    .map_err(|e| anyhow::anyhow!("{}: axiom {i}: {e}", f.display()))?,
            );
        }
    }
    Ok(out)
}

// The steps of a check and of a classification. Neither has a known length.
const READING: &str = "reading the ontology";
const CHECKING: &str = "checking the profiles";
const CLASSIFYING: &str = "classifying the ontology";

/// Check an ontology file: read its axioms without a database when the file is one
/// graph, else read it into a database in memory and check its graphs. The imports of a
/// file are followed only to the graphs of the file.
fn check_file(f: &Path, read: &Read, check: &CheckRequest, bar: &Bar) -> Result<J> {
    let req = read.request()?;
    bar.report(0.0, READING);
    if let Some(file) = OntologyFile::read_with_iri_mode(f, &req, 0, read.iri_mode)? {
        bar.report(0.3, CHECKING);
        let reports = file.check(check, &Default::default())?;
        return Ok(reports_body(
            &file.name,
            &file.view(),
            &req,
            &file.renderer(),
            &reports,
            check.assertions,
        ));
    }
    let ds = load_file_dataset(f, read.iri_mode)?;
    let o = ds.ontology().open(&req, &Default::default())?;
    bar.report(0.3, CHECKING);
    let reports = check_opened(&o, check, &Default::default())?;
    Ok(check_body(
        &f.display().to_string(),
        &o,
        &req,
        &renderer(&ds),
        &reports,
        check.assertions,
    ))
}

fn remote_text_with_inferences(
    at: &Target,
    path: &str,
    query: &[(String, String)],
) -> Result<(String, Option<String>)> {
    let q = crate::cli::common::encode_query_pairs(query);
    crate::cli::common::remote_dataset_text(
        at.server.as_deref(),
        at.dataset.as_deref(),
        at.insecure_http,
        "GET",
        |ds| format!("/api/v1/datasets/{ds}/ontology{path}?{q}"),
        None,
        Some("sparkles-inferences"),
    )
}

fn remote_prefixes(at: &Target) -> Result<std::collections::BTreeMap<String, String>> {
    #[cfg(not(feature = "auth"))]
    {
        let _ = at;
        Ok(std::collections::BTreeMap::new())
    }
    #[cfg(feature = "auth")]
    {
        let j = crate::cli::common::remote_dataset_json(
            at.server.as_deref(),
            at.dataset.as_deref(),
            at.insecure_http,
            "GET",
            |ds| format!("/api/v1/datasets/{ds}/settings/prefixes"),
            None,
        )?;
        let ds = at.dataset.as_deref().unwrap_or_default();
        let map = j["prefixes"].as_object().ok_or_else(|| {
            anyhow::anyhow!(
                "invalid /api/v1/datasets/{ds}/settings/prefixes response: missing prefixes object"
            )
        })?;
        Ok(map
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect())
    }
}

/// Read a single committed ontology. Pin every request to the summary
/// validator. OFN preserves the header, while the first JSON page includes
/// unmapped assertions and terminology from the same scan as the axioms.
#[cfg(feature = "auth")]
pub(super) fn read_chain(
    at: &Target,
    read: &Read,
) -> Result<(onto::transform::WorkingOntology, String)> {
    use crate::cli::common::{encode_query_pairs, open_remote_dataset};
    use crate::remote::JsonBody;
    let (client, ds) = open_remote_dataset(
        at.server.as_deref(),
        at.dataset.as_deref(),
        at.insecure_http,
    )?;
    if !sparkles::catalog::valid_name(ds) {
        bail!("invalid --dataset {ds:?}");
    }
    let mut query = read.query();
    let path = |suffix: &str, query: &[(String, String)]| {
        format!(
            "/api/v1/datasets/{ds}/ontology{suffix}?{}",
            encode_query_pairs(query)
        )
    };
    let response = client.check(
        client.req(reqwest::Method::GET, &path("", &query)).send(),
        Some(ds),
    )?;
    let etag = response
        .headers()
        .get("etag")
        .context("missing ontology ETag")?
        .to_str()?
        .to_owned();
    let identity = |r: &reqwest::blocking::Response| -> Result<_> {
        let headers = r.headers();
        Ok((
            headers
                .get("sparkles-dataset-id")
                .context("missing dataset identity")?
                .clone(),
            headers.get("sparkles-branch-id").cloned(),
            headers
                .get("sparkles-commit")
                .context("missing commit")?
                .to_str()?
                .parse::<u64>()?,
        ))
    };
    let source = identity(&response)?;
    let summary = response.json_value()?;
    let commit = source.2;
    if summary["commit"].as_u64() != Some(commit) {
        bail!("inconsistent ontology summary");
    }
    let mut unmapped = None;
    query.push(("assertions".into(), "true".into()));
    // Pin the OFN header and all JSON pages to one storage generation.
    // The commit and import tag alone survive a reordering compaction.
    let mut generation = None::<String>;
    let mut page = |offset: usize, limit: usize, format: &str| {
        let mut q = query.clone();
        if let Some(token) = &generation {
            q.push(("pageGeneration".into(), token.clone()));
        }
        q.push(("format".into(), format.into()));
        q.push(("offset".into(), offset.to_string()));
        q.push(("limit".into(), limit.to_string()));
        let request = client
            .req(reqwest::Method::GET, &path("/axioms", &q))
            .header("if-match", &etag);
        let response = client.check(request.send(), Some(ds))?;
        if identity(&response)? != source
            || response
                .headers()
                .get("sparkles-ontology-etag")
                .context("missing ontology page validator")?
                .to_str()?
                != etag
        {
            bail!("the dataset or import map changed while reading its axioms, retry the command");
        }
        let token = response
            .headers()
            .get("sparkles-ontology-generation")
            .context("missing ontology page generation")?
            .to_str()?;
        if token.is_empty() || generation.as_deref().is_some_and(|g| g != token) {
            bail!("the storage generation changed while reading axioms, retry the command");
        }
        generation.get_or_insert_with(|| token.to_owned());
        Ok(response)
    };
    let header = owl::ofn_read::parse(&page(0, 1, "ofn")?.text()?)?;
    let mut doc = owl::transform::Document::new(header.header, []);
    let mut offset = 0;
    let mut total = None;
    loop {
        let j = page(offset, onto::wire::DEFAULT_LIMIT, "json")?.json_value()?;
        let count = usize::try_from(j["total"].as_u64().context("missing axiom total")?)?;
        let rows = j["axioms"].as_array().context("missing axioms")?;
        let next = offset
            .checked_add(rows.len())
            .context("axiom offset overflow")?;
        if j["commit"].as_u64() != Some(commit)
            || j["offset"].as_u64() != Some(offset as u64)
            || total.is_some_and(|n| n != count)
            || next > count
            || (next < count && (next == offset || j["next"].as_u64() != Some(next as u64)))
            || (next == count && !j["next"].is_null())
        {
            bail!("inconsistent ontology page at offset {offset}");
        }
        if offset == 0 {
            let count = usize::try_from(j["unmapped"].as_u64().context("missing unmapped count")?)?;
            let triples = j["unmappedTriples"]
                .as_array()
                .context("missing unmapped samples")?
                .iter()
                .map(|v| -> Result<_> {
                    Ok(v.as_str()
                        .context("invalid unmapped sample")?
                        .parse::<sparkles::oxrdf::Triple>()?)
                })
                .collect::<Result<Vec<_>>>()?;
            if triples.len() > count {
                bail!("inconsistent unmapped count");
            }
            unmapped = Some(owl::classify::Unmapped::from_sample(count, triples));
        }
        for row in rows {
            doc.axioms
                .insert(onto::wire::axiom_of(&row["axiom"], "axioms", &[])?);
        }
        if next == count {
            break;
        }
        offset = next;
        total = Some(count);
    }
    Ok((
        onto::transform::WorkingOntology {
            name: ds.to_owned(),
            doc,
            prefixes: header.prefixes.into_iter().collect(),
            unmapped: unmapped.context("missing assertion diagnostics")?,
        },
        etag,
    ))
}

/// Publish only after the last successful step, as one conditional axiom edit.
#[cfg(feature = "auth")]
pub(super) fn write_chain(
    at: &Target,
    read: &Read,
    etag: &str,
    before: &owl::transform::Document,
    after: &owl::transform::Document,
) -> Result<()> {
    if before.header != after.header {
        bail!("--write-back cannot replace an ontology header. Use --output instead");
    }
    if before.axioms == after.axioms {
        return Ok(());
    }
    let mut body = read.body();
    body["declare"] = json!(false);
    body["add"] = J::Array(
        after
            .axioms
            .difference(&before.axioms)
            .map(owl::json::axiom)
            .collect(),
    );
    let remove: Vec<_> = before
        .axioms
        .difference(&after.axioms)
        .map(owl::json::axiom)
        .collect();
    let expected = remove.len();
    body["remove"] = J::Array(remove);
    let (client, ds) = crate::cli::common::open_remote_dataset(
        at.server.as_deref(),
        at.dataset.as_deref(),
        at.insecure_http,
    )?;
    let request = client
        .req(
            reqwest::Method::POST,
            &format!("/api/v1/datasets/{ds}/ontology/axioms"),
        )
        .header("if-match", etag)
        .header("content-type", "application/json")
        .body(body.to_string());
    use crate::remote::JsonBody;
    let result = client.check(request.send(), Some(ds))?.json_value()?;
    check_chain_edit(&result, expected)
}

#[cfg(feature = "auth")]
fn check_chain_edit(result: &J, expected: usize) -> Result<()> {
    let removed = result["removed"]
        .as_u64()
        .context("missing removed axiom count")?;
    let absent = result["absent"]
        .as_array()
        .context("missing absent axiom list")?;
    if removed != expected as u64 || !absent.is_empty() {
        bail!(
            "server edit removed {removed} of {expected} expected axioms and reported {} absent. Check the dataset before retrying",
            absent.len()
        );
    }
    Ok(())
}

#[cfg(all(test, feature = "auth"))]
#[test]
fn chain_edit_detects_missing_removals_even_when_the_list_is_truncated() {
    assert!(check_chain_edit(&json!({"removed": 1, "absent": []}), 1).is_ok());
    assert!(check_chain_edit(&json!({"removed": 1, "absent": ["missing"]}), 1).is_err());
    assert!(check_chain_edit(&json!({"removed": 0, "absent": []}), 1).is_err());
}

fn remote_get(at: &Target, path: &str, query: &[(String, String)]) -> Result<J> {
    Ok(serde_json::from_str(
        &remote_text_with_inferences(at, path, query)?.0,
    )?)
}

fn remote_post(at: &Target, path: &str, body: &J) -> Result<J> {
    crate::cli::common::remote_dataset_json(
        at.server.as_deref(),
        at.dataset.as_deref(),
        at.insecure_http,
        "POST",
        |ds| format!("/api/v1/datasets/{ds}/ontology{path}"),
        Some(body),
    )
}

fn remote_post_text(at: &Target, path: &str, body: &J) -> Result<String> {
    Ok(crate::cli::common::remote_dataset_text(
        at.server.as_deref(),
        at.dataset.as_deref(),
        at.insecure_http,
        "POST",
        |ds| format!("/api/v1/datasets/{ds}/ontology{path}"),
        Some(body),
        None,
    )?
    .0)
}

fn format_inferences_header(hdr: Option<&str>) -> String {
    match hdr.map(str::trim) {
        Some("none") => "none included".to_string(),
        Some(h) if !h.is_empty() => h.to_string(),
        _ => "freshness unavailable (server did not send Sparkles-Inferences header)".to_string(),
    }
}

fn format_inferences(j: &J) -> Option<String> {
    let inf = j.get("inferences")?.as_object()?;
    if inf.get("included").and_then(J::as_bool) != Some(true) {
        return Some("none included".to_string());
    }
    let profile = inf.get("profile").and_then(J::as_str).unwrap_or("unknown");
    let graph = inf
        .get("graph")
        .and_then(J::as_str)
        .unwrap_or("urn:x-sparkles:inferred");
    let reason = inf
        .get("reason")
        .and_then(J::as_str)
        .filter(|r| !r.is_empty());
    let freshness = match inf.get("stale").and_then(J::as_bool) {
        Some(false) => "fresh".to_string(),
        Some(true) => {
            let commits = inf.get("commitsSince").and_then(J::as_u64);
            match (commits, reason) {
                (Some(n), Some(r)) => format!("stale, {n} commits since ({r})"),
                (Some(n), None) => format!("stale, {n} commits since"),
                (None, Some(r)) => format!("stale ({r})"),
                (None, None) => "stale".to_string(),
            }
        }
        None => match reason {
            Some(r) => format!("freshness unknown ({r})"),
            None => "freshness unknown".to_string(),
        },
    };
    Some(format!("{profile} ({freshness}, {graph})"))
}

fn print_summary(j: &J, format: &str) -> Result<()> {
    match format {
        "json" => println!("{}", serde_json::to_string_pretty(j)?),
        "text" => {
            let h = &j["header"];
            println!("ontology:  {}", h["iri"].as_str().unwrap_or("(anonymous)"));
            if let Some(v) = h["versionIri"].as_str() {
                println!("version:   {v}");
            }
            for i in h["imports"].as_array().into_iter().flatten() {
                println!("imports:   {}", i.as_str().unwrap_or(""));
            }
            let graphs: Vec<&str> = j["graphs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(J::as_str)
                .collect();
            println!("graphs:    {}", graphs.join(" "));
            if let Some(inf) = format_inferences(j) {
                println!("inferences: {inf}");
            }
            println!("axioms:    {}", j["axiomCount"]);
            for (t, n) in j["axioms"].as_object().into_iter().flatten() {
                println!("  {t:<32} {n}");
            }
            println!("entities:");
            for (k, n) in j["entities"].as_object().into_iter().flatten() {
                println!("  {k:<32} {n}");
            }
            println!(
                "triples:   {} read, {} unmapped",
                j["triples"], j["unmapped"]
            );
            let d = &j["diagnostics"];
            println!(
                "notes:     {} warnings, {} errors",
                d["warnings"], d["errors"]
            );
            for n in d["list"].as_array().into_iter().flatten() {
                println!(
                    "  {} {}: {}",
                    n["severity"].as_str().unwrap_or(""),
                    n["code"].as_str().unwrap_or(""),
                    n["message"].as_str().unwrap_or("")
                );
            }
            for w in j["warnings"].as_array().into_iter().flatten() {
                println!("warning:   {}", w.as_str().unwrap_or(""));
            }
        }
        f => bail!("unknown --format {f}: text or json"),
    }
    Ok(())
}

fn print_entities(j: &J, format: &str) -> Result<()> {
    match format {
        "json" => println!("{}", serde_json::to_string_pretty(j)?),
        "text" => {
            if let Some(inf) = format_inferences(j) {
                println!("inferences: {inf}");
            }
            let list = j["entities"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            for e in list {
                println!(
                    "{:<20} {}",
                    e["kind"].as_str().unwrap_or(""),
                    e["iri"].as_str().unwrap_or("")
                );
            }
            if let Some(next) = j["next"].as_u64() {
                println!(
                    "({} of {} shown; next --offset {})",
                    list.len(),
                    j["total"].as_u64().unwrap_or(list.len() as u64),
                    next
                );
            }
        }
        f => bail!("unknown --format {f}: text or json"),
    }
    Ok(())
}

fn format_literal(l: &J) -> String {
    let val = l["@value"].as_str().unwrap_or("");
    if let Some(lang) = l["@language"].as_str() {
        format!("\"{val}\"@{lang}")
    } else if let Some(ty) = l["@type"].as_str() {
        format!("\"{val}\"^^<{ty}>")
    } else {
        format!("\"{val}\"")
    }
}

fn print_ofn_list(heading: &str, arr: &J) {
    let items: Vec<&str> = arr
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x["ofn"].as_str().or_else(|| x.as_str()))
        .collect();
    if !items.is_empty() {
        println!("  {heading}:");
        for item in items {
            println!("    {item}");
        }
    }
}

fn print_entity(j: &J, format: &str) -> Result<()> {
    match format {
        "json" => println!("{}", serde_json::to_string_pretty(j)?),
        "text" => {
            println!("entity:     {}", j["iri"].as_str().unwrap_or(""));
            let kinds: Vec<&str> = j["kinds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(J::as_str)
                .collect();
            println!("kinds:      {}", kinds.join(", "));
            if let Some(inf) = format_inferences(j) {
                println!("inferences: {inf}");
            }
            let labels = j["labels"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            if !labels.is_empty() {
                println!("labels:");
                for l in labels {
                    println!("  {}", format_literal(l));
                }
            }
            let anns = j["annotations"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if !anns.is_empty() {
                println!("annotations:");
                for a in anns {
                    println!("  {}", a["ofn"].as_str().unwrap_or(""));
                }
            }
            if let Some(c) = j.get("class").filter(|v| v.is_object()) {
                println!("class:");
                print_ofn_list("superClasses", &c["superClasses"]);
                print_ofn_list("subClasses", &c["subClasses"]);
                print_ofn_list("equivalentClasses", &c["equivalentClasses"]);
                print_ofn_list("disjointClasses", &c["disjointClasses"]);
                if let Some(dus) = c["disjointUnions"].as_array().filter(|a| !a.is_empty()) {
                    println!("  disjointUnions:");
                    for du in dus {
                        let members: Vec<&str> = du
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|x| x["ofn"].as_str())
                            .collect();
                        println!("    {}", members.join(", "));
                    }
                }
                if let Some(keys) = c["keys"].as_array().filter(|a| !a.is_empty()) {
                    println!("  keys:");
                    for k in keys {
                        let ops: Vec<&str> = k["objectProperties"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|x| x["ofn"].as_str())
                            .collect();
                        let dps: Vec<&str> = k["dataProperties"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(J::as_str)
                            .collect();
                        println!("    object=[{}] data=[{}]", ops.join(", "), dps.join(", "));
                    }
                }
                print_ofn_list("instances", &c["instances"]);
            }
            if let Some(p) = j.get("objectProperty").filter(|v| v.is_object()) {
                println!("objectProperty:");
                print_ofn_list("domains", &p["domains"]);
                print_ofn_list("ranges", &p["ranges"]);
                print_ofn_list("superProperties", &p["superProperties"]);
                print_ofn_list("subProperties", &p["subProperties"]);
                print_ofn_list("equivalentProperties", &p["equivalentProperties"]);
                print_ofn_list("disjointProperties", &p["disjointProperties"]);
                print_ofn_list("inverseProperties", &p["inverseProperties"]);
                print_ofn_list("characteristics", &p["characteristics"]);
            }
            if let Some(p) = j.get("dataProperty").filter(|v| v.is_object()) {
                println!("dataProperty:");
                print_ofn_list("domains", &p["domains"]);
                print_ofn_list("ranges", &p["ranges"]);
                print_ofn_list("superProperties", &p["superProperties"]);
                print_ofn_list("subProperties", &p["subProperties"]);
                print_ofn_list("equivalentProperties", &p["equivalentProperties"]);
                print_ofn_list("disjointProperties", &p["disjointProperties"]);
                if p["functional"].as_bool() == Some(true) {
                    println!("  functional: true");
                }
            }
            if let Some(p) = j.get("annotationProperty").filter(|v| v.is_object()) {
                println!("annotationProperty:");
                print_ofn_list("superProperties", &p["superProperties"]);
                print_ofn_list("subProperties", &p["subProperties"]);
                print_ofn_list("domains", &p["domains"]);
                print_ofn_list("ranges", &p["ranges"]);
            }
            if let Some(d) = j.get("datatype").filter(|v| v.is_object()) {
                println!("datatype:");
                print_ofn_list("definitions", &d["definitions"]);
            }
            if let Some(i) = j.get("namedIndividual").filter(|v| v.is_object()) {
                println!("namedIndividual:");
                print_ofn_list("types", &i["types"]);
                print_ofn_list("sameIndividuals", &i["sameIndividuals"]);
                print_ofn_list("differentIndividuals", &i["differentIndividuals"]);
                print_ofn_list("assertions", &i["assertions"]);
            }
            if j["truncated"].as_bool() == Some(true) {
                println!("truncated:  yes");
            }
        }
        f => bail!("unknown --format {f}: text or json"),
    }
    Ok(())
}

pub(crate) fn format_check(j: &J, format: &str) -> Result<String> {
    use std::fmt::Write as _;

    let mut out = String::new();
    match format {
        "json" => {
            out.push_str(&serde_json::to_string_pretty(j)?);
            out.push('\n');
        }
        "text" => {
            if let Some(inf) = format_inferences(j) {
                let _ = writeln!(out, "inferences: {inf}");
            }
            for r in j["reports"].as_array().into_iter().flatten() {
                let title = r["title"].as_str().unwrap_or("");
                if r["conforms"].as_bool() == Some(true) {
                    let _ = writeln!(out, "{title}: conforms ({} axioms checked)", r["checked"]);
                    continue;
                }
                let _ = writeln!(out, "{title}: {} violations", r["total"]);
                for v in r["violations"].as_array().into_iter().flatten() {
                    match v["axiom"].as_str() {
                        Some(a) => {
                            let _ = writeln!(
                                out,
                                "  {}: {}\n    {a}",
                                v["rule"].as_str().unwrap_or(""),
                                v["message"].as_str().unwrap_or("")
                            );
                        }
                        None => {
                            let _ = writeln!(
                                out,
                                "  {}: {}",
                                v["rule"].as_str().unwrap_or(""),
                                v["message"].as_str().unwrap_or("")
                            );
                        }
                    }
                }
                if r["truncated"].as_bool() == Some(true) {
                    let _ = writeln!(out, "  (more violations not listed)");
                }
            }
        }
        f => bail!(
            "unknown --format {}: text or json",
            crate::cli::style::sanitize_inline(f)
        ),
    }
    Ok(out)
}

fn print_check(j: &J, format: &str) -> Result<()> {
    print!("{}", format_check(j, format)?);
    Ok(())
}

fn print_classify(j: &J) -> std::io::Result<()> {
    let mut diagnostic = crate::cli::diagnostic::Diagnostic::default();
    let n = |k: &str| j[k].as_u64().unwrap_or(0);
    let consistency = match j["consistency"].as_str() {
        Some("unknown") => "consistency unknown",
        _ if j["consistent"].as_bool().unwrap_or(false) => "consistent",
        _ => "inconsistent",
    };
    println!(
        "{consistency}: {} classes in {} nodes, {} unsatisfiable",
        n("classes"),
        n("nodeCount"),
        n("unsatisfiableCount"),
    );
    for c in j["unsatisfiable"].as_array().into_iter().flatten() {
        diagnostic.show(
            &mut std::io::stdout().lock(),
            "error[unsatisfiable]",
            c.as_str().unwrap_or(""),
            &[("class", "Equivalent to owl:Nothing".into())],
        )?;
    }
    if j["partial"].as_bool() == Some(true) {
        println!(
            "partial: the run stopped, {} classes incomplete",
            n("incompleteCount")
        );
        for c in j["incomplete"].as_array().into_iter().flatten() {
            diagnostic.show(
                &mut std::io::stdout().lock(),
                "warning[incomplete]",
                c.as_str().unwrap_or(""),
                &[],
            )?;
        }
    }
    if j["complete"].as_bool() != Some(true) && n("excludedCount") > 0 {
        println!(
            "incomplete: {} axioms left out or used in part",
            n("excludedCount")
        );
        for e in j["excluded"].as_array().into_iter().flatten() {
            let why = e["partial"]
                .as_str()
                .map(|p| format!("partly used ({p})"))
                .unwrap_or_else(|| {
                    format!(
                        "{}: {}",
                        e["rule"].as_str().unwrap_or(""),
                        e["message"].as_str().unwrap_or("")
                    )
                });
            diagnostic.show(
                &mut std::io::stdout().lock(),
                "warning[excluded]",
                e["ofn"].as_str().unwrap_or(""),
                &[("reason", why)],
            )?;
        }
    }
    let unmapped = j["stats"]["unmapped"].as_u64().unwrap_or(0);
    if j["complete"].as_bool() != Some(true) && unmapped > 0 {
        println!("incomplete: {unmapped} triples of the input map to no axiom");
        let listed = j["unmappedTriples"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for t in listed.iter().take(10) {
            let term = |k: &str| t[k].as_str().unwrap_or("").to_string();
            println!(
                "  {} {} {} .",
                term("subject"),
                term("predicate"),
                term("object")
            );
        }
        if unmapped as usize > listed.len().min(10) {
            println!("  and {} more", unmapped as usize - listed.len().min(10));
        }
    }
    if j["complete"].as_bool() != Some(true)
        && j["partial"].as_bool() != Some(true)
        && (n("excludedCount") > 0 || n("incompleteCount") > 0)
    {
        println!(
            "  {} classes may miss entailments, consistency {}",
            n("incompleteCount"),
            j["consistency"].as_str().unwrap_or("unknown")
        );
        for c in j["incomplete"].as_array().into_iter().flatten() {
            diagnostic.show(
                &mut std::io::stdout().lock(),
                "warning[incomplete]",
                c.as_str().unwrap_or(""),
                &[],
            )?;
        }
    }
    let s = &j["stats"];
    println!(
        "{} {} run on {} threads: index {:.1} ms, saturation {:.1} ms, taxonomy {:.1} ms",
        if s["incremental"].as_bool() == Some(true) {
            "incremental"
        } else {
            "full"
        },
        j["tier"].as_str().unwrap_or("el"),
        s["threads"],
        s["indexMs"].as_f64().unwrap_or(0.0),
        s["saturationMs"].as_f64().unwrap_or(0.0),
        s["taxonomyMs"].as_f64().unwrap_or(0.0),
    );
    let c = &j["class"];
    if c.is_object() {
        let list = |k: &str| -> String {
            c[k].as_array()
                .into_iter()
                .flatten()
                .filter_map(J::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        };
        println!("class {}", c["iri"].as_str().unwrap_or(""));
        if c["incomplete"].as_bool() == Some(true) {
            println!("  incomplete   yes (superclasses may be missing)");
        }
        println!("  equivalent   {}", list("classes"));
        println!("  parents      {}", list("parentClasses"));
        println!("  children     {}", list("childClasses"));
        println!("  superclasses {}", list("superClasses"));
    }
    if let Some(w) = j["written"].as_object() {
        println!(
            "wrote the taxonomy: {} axioms added, {} removed",
            w.get("added").and_then(J::as_u64).unwrap_or(0),
            w.get("removed").and_then(J::as_u64).unwrap_or(0)
        );
    }
    Ok(())
}

fn print_dl_query(j: &J, format: &str) -> Result<()> {
    match format {
        "json" => println!("{}", serde_json::to_string_pretty(j)?),
        "text" => {
            println!(
                "expression: {}",
                j["expression"]["manchester"].as_str().unwrap_or("")
            );
            let r = &j["reasoning"];
            let complete = if r["complete"].as_bool() == Some(true) {
                "complete"
            } else {
                "incomplete"
            };
            let el_only = if r["elOnly"].as_bool() == Some(true) {
                ", el-only"
            } else {
                ""
            };
            println!(
                "reasoning:  {} ({}{}, {})",
                r["title"].as_str().unwrap_or(""),
                r["engine"].as_str().unwrap_or(""),
                el_only,
                complete,
            );
            if let Some(why) = r["why"].as_str().filter(|s| !s.is_empty()) {
                println!("  why:      {why}");
            }
            println!(
                "status:     {}, {}",
                match j["satisfiable"].as_bool() {
                    Some(true) => "satisfiable",
                    Some(false) => "unsatisfiable",
                    None => "satisfiability unknown",
                },
                match j["consistent"].as_bool() {
                    Some(true) => "consistent",
                    Some(false) => "inconsistent",
                    None => "consistency unknown",
                },
            );
            for (key, label) in [
                ("equivalents", "equivalents"),
                ("directSuperclasses", "direct superclasses"),
                ("superclasses", "superclasses"),
                ("directSubclasses", "direct subclasses"),
                ("subclasses", "subclasses"),
                ("instances", "instances"),
            ] {
                if let Some(items) = j[key].as_array() {
                    let count = j["counts"][key].as_u64().unwrap_or(items.len() as u64);
                    println!("{label} ({count}):");
                    for item in items {
                        println!("  {}", item.as_str().unwrap_or(""));
                    }
                    if (count as usize) > items.len() {
                        println!("  (and {} more)", count as usize - items.len());
                    }
                }
            }
            let gap_count = r["gapCount"].as_u64().unwrap_or(0);
            if gap_count > 0 {
                println!("gaps ({gap_count}):");
                for g in r["gaps"].as_array().into_iter().flatten() {
                    println!("  {}", g["message"].as_str().unwrap_or(""));
                }
            }
        }
        f => bail!("unknown --format {f}: text or json"),
    }
    Ok(())
}

fn print_parse(j: &J, format: &str) -> Result<()> {
    match format {
        "json" => println!("{}", serde_json::to_string_pretty(j)?),
        "ofn" => println!("{}", j["ofn"].as_str().unwrap_or("")),
        "omn" => match j["manchester"].as_str() {
            Some(s) => println!("{s}"),
            None => bail!("the parsed value has no Manchester rendering"),
        },
        "text" => {
            println!("as:         {}", j["as"].as_str().unwrap_or(""));
            println!("ofn:        {}", j["ofn"].as_str().unwrap_or(""));
            if let Some(m) = j["manchester"].as_str() {
                println!("manchester: {m}");
            }
        }
        f => bail!("unknown --format {f}: text, ofn, omn or json"),
    }
    Ok(())
}
