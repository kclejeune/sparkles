//! `sparkles memory` (spec C18 §10.1): the commands a person, a hook or a skill uses for
//! agent memory.
//!
//! Every subcommand calls an operation the server already has over HTTP, with the same
//! access control (§10.3): Graph Store `PUT` and `DELETE`, `/$/memory/{ds}` with its
//! inbox, promotion and rejection, `/$/validation/{ds}`, `/$/merge/{ds}`,
//! `/{ds}/sparql`, `POST` and `GET /{ds}/sources`, `POST /{ds}/facts`,
//! `POST /{ds}/recall` and `POST /{ds}/memory/brief`. The commands talk to a server by default and take `--loc`
//! for a database no server holds, which they serve in the process through the same
//! router (§10.2).

pub mod conn;
mod maintain;
mod ops;
mod sync;
mod transcripts;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use sparkles::store::StoreOptions;
use std::path::PathBuf;

/// Exit statuses of §10.1.
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_PARTIAL: i32 = 3;
pub const EXIT_UNREACHABLE: i32 = 75;

#[derive(Args, Debug, Clone)]
pub struct Common {
    /// The server (else SPARKLES_SERVER, the configuration's `server`, or the saved
    /// default of `sparkles auth login`)
    #[arg(long, global = true, env = "SPARKLES_SERVER")]
    pub server: Option<String>,
    /// The dataset (else SPARKLES_MEMORY_DATASET or the configuration's `dataset`)
    #[arg(long, global = true)]
    pub dataset: Option<String>,
    /// A database directory to open in this process instead of a server; refused with
    /// `locked` while a server holds it
    #[arg(long, global = true)]
    pub loc: Option<PathBuf>,
    /// The branch the facts are written to (default main)
    #[arg(long, global = true)]
    pub branch: Option<String>,
    /// Allow plain http to a server other than localhost
    #[arg(long, global = true)]
    pub insecure_http: bool,
    /// Exit 0 without output when the server cannot be reached (one attempt, 2 seconds)
    #[arg(long, global = true)]
    pub if_reachable: bool,
    /// One JSON document per run (one object per line for `sync --watch`)
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct MemoryArgs {
    #[command(flatten)]
    pub common: Common,
    #[command(subcommand)]
    pub cmd: MemoryCmd,
}

/// The import flags of `import` and `sync`.
#[derive(Args, Debug, Clone, Default)]
pub struct ImportFlags {
    /// The adapters: claude-code, codex, generic (default: every adapter whose files
    /// exist)
    pub harnesses: Vec<String>,
    /// The project directory (default: the current directory)
    #[arg(long, value_name = "DIR")]
    pub project: Option<PathBuf>,
    /// A Markdown file for the generic adapter (repeatable)
    #[arg(long = "path", value_name = "FILE")]
    pub paths: Vec<PathBuf>,
    /// Also the user-scope files: ~/.claude/CLAUDE.md and rules, ~/.codex/AGENTS.md and
    /// Codex's memories, ~/.gemini/GEMINI.md and the managed CLAUDE.md
    #[arg(long)]
    pub user_scope: bool,
    /// Import session transcripts of the projects opted in, when the dataset allows them
    /// (imports.transcripts)
    #[arg(long)]
    pub transcripts: bool,
    /// What a transcript keeps: the text of the messages, or also tool calls and the
    /// first 2,000 characters of each tool result
    #[arg(long, value_parser = ["text", "tools"], default_value = "text")]
    pub transcript_content: String,
    /// Import subagent transcripts as sources of their own
    #[arg(long)]
    pub subagents: bool,
    /// Skip sessions older than this, such as 30d, 12h or 90m
    #[arg(long, value_name = "DURATION", default_value = "30d")]
    pub since: String,
    /// The most transcript text one sync imports; the rest waits for the next sync
    #[arg(long, value_name = "N", default_value_t = 32 << 20)]
    pub max_transcript_bytes: u64,
    /// A transcript file to import, whatever its harness: the adapter that recognizes
    /// it reads it, and the generic adapter reads one that none claims. It is imported
    /// even when it is recent, which is how a session end hook names its transcript
    #[arg(long, value_name = "FILE")]
    pub transcript: Option<PathBuf>,
    /// Who extracts facts from prose: agent (the skill, default), server or none. With
    /// server, the sync starts an extraction task on the server's extract role for each
    /// memory or instruction file it wrote that needs one
    #[arg(long, value_parser = ["agent", "server", "none"])]
    pub extract: Option<String>,
    /// Extra redaction patterns: one `name regex` per line
    #[arg(long, value_name = "FILE")]
    pub redact_patterns: Option<PathBuf>,
    /// Extra known secret values to redact: one value per line (at least 8 characters)
    #[arg(long, value_name = "FILE")]
    pub redact_known_values: Option<PathBuf>,
    /// Show what would be written without writing
    #[arg(long)]
    pub dry_run: bool,
    /// Instruction files only (for a hook that runs when a turn stops)
    #[arg(long)]
    pub instructions_only: bool,
    /// Only this file (set by `--from-hook` and `--detach`)
    #[arg(long, hide = true, value_name = "FILE")]
    pub only: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum MemoryCmd {
    /// Write the memory vocabulary, install its shapes in the guard (as an admin), set
    /// the import base in the dataset's memory settings, and turn on server-side
    /// ingestion (assistant enabled, ingest and send: documents) for the fields that
    /// still have their built-in default
    Init {
        /// The prefix of every import graph (default: the current one, else
        /// urn:x-sparkles:import/)
        #[arg(long, value_name = "IRI")]
        import_base: Option<String>,
        /// Leave the guard alone
        #[arg(long)]
        no_shapes: bool,
        /// Leave the assistant settings alone
        #[arg(long)]
        no_ingest: bool,
    },
    /// Start a consolidation pass, which proposes the facts that several agent graphs
    /// repeat for the consolidated graph, and wait for its result
    Consolidate {
        /// branch proposes on a review branch, auto also merges it when every fact
        /// passes (default: the memory settings)
        #[arg(long, value_parser = ["branch", "auto"])]
        mode: Option<String>,
        /// How many graphs must assert a fact, from 2 to 100 (default: the memory
        /// settings)
        #[arg(long, value_name = "N")]
        min_sources: Option<u32>,
        /// Report what the pass would propose without writing
        #[arg(long)]
        dry_run: bool,
        /// The commit message
        #[arg(long)]
        message: Option<String>,
        #[command(flatten)]
        task: TaskFlags,
    },
    /// Start a retention pass, which deletes old session graphs, and wait for its result
    Retention {
        /// Delete graphs older than this, such as 365d (default: the memory settings)
        #[arg(long, value_name = "DURATION")]
        after: Option<String>,
        /// An IRI pattern with * of the graphs to look at (repeatable; default: the
        /// memory settings, else graphs whose IRI contains /sessions/)
        #[arg(long = "graph", value_name = "PATTERN")]
        graphs: Vec<String>,
        /// Keep a graph unless a reviewed graph asserts each of its facts
        #[arg(long, conflicts_with = "no_require_consolidated")]
        require_consolidated: bool,
        /// Delete old graphs whether or not their facts were reviewed
        #[arg(long)]
        no_require_consolidated: bool,
        /// List what the pass would delete without deleting
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        task: TaskFlags,
    },
    /// Show the consolidation and retention settings, the last scheduled runs and the
    /// next
    Maintenance,
    /// Import every file the adapters find, once
    Import {
        #[command(flatten)]
        flags: ImportFlags,
    },
    /// Import what changed since the last import
    Sync {
        #[command(flatten)]
        flags: ImportFlags,
        /// Keep watching the files and sync 2 seconds after the last change
        #[arg(long, conflicts_with = "detach")]
        watch: bool,
        /// Read a hook's JSON from standard input: claude-code or codex
        #[arg(long, value_name = "HARNESS", value_parser = ["claude-code", "codex"])]
        from_hook: Option<String>,
        /// Run the sync as a background process and return at once
        #[arg(long)]
        detach: bool,
        /// No output on success
        #[arg(long)]
        quiet: bool,
    },
    /// List the imported sources
    Sources {
        #[arg(long)]
        harness: Option<String>,
        /// A project directory or key
        #[arg(long)]
        project: Option<String>,
        /// Only sources without facts extracted from their prose
        #[arg(long)]
        needs_extraction: bool,
        /// Only sources whose file was deleted
        #[arg(long)]
        deleted: bool,
    },
    /// Summarize one project: files against sources, unresolved links, unreviewed facts
    /// and the last sync
    Status {
        #[arg(long, value_name = "DIR")]
        project: Option<PathBuf>,
        #[arg(long)]
        harness: Option<String>,
    },
    /// Render the brief of what the graph knows for a project, an entity or a session
    Brief {
        #[arg(long, value_name = "DIR")]
        project: Option<PathBuf>,
        /// A project key such as github.com/acme/shop
        #[arg(long, value_name = "KEY", conflicts_with = "project")]
        project_key: Option<String>,
        /// An entity IRI, or a label that must link exactly
        #[arg(long, conflicts_with_all = ["project", "project_key", "session"])]
        entity: Option<String>,
        /// The session scope: recall with --query
        #[arg(long, requires = "query", conflicts_with_all = ["project", "project_key"])]
        session: bool,
        #[arg(long)]
        query: Option<String>,
        /// Add unreviewed facts, each marked
        #[arg(long)]
        include_unreviewed: bool,
        #[arg(long, default_value_t = 8000)]
        max_chars: u64,
        #[arg(long, default_value_t = 60)]
        max_facts: u64,
        /// Days after which a fact's weight halves
        #[arg(long, value_name = "DAYS", default_value_t = 90.0)]
        half_life: f64,
        /// Read a session start hook's JSON from standard input: claude-code or codex
        #[arg(long, value_name = "HARNESS", value_parser = ["claude-code", "codex"])]
        hook: Option<String>,
        /// Explain a skipped hook on stderr. The brief alone goes to stdout.
        #[arg(long, requires = "hook")]
        diagnose: bool,
        /// Write the brief into FILE with the generated marker
        #[arg(long, value_name = "FILE", conflicts_with = "hook")]
        write: Option<PathBuf>,
    },
    /// Link mentions using link_entities JSON arguments, without dataset
    Link {
        /// JSON request file, or - for stdin
        #[arg(long)]
        file: PathBuf,
    },
    /// List shape templates or prepare an assert_facts preview from shape_template JSON
    Template {
        /// JSON request file, or - for stdin. Omit to list the guard's classes
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// List what was recorded about an entity from entity_timeline JSON arguments
    Timeline {
        /// JSON request file, or - for stdin
        #[arg(long)]
        file: PathBuf,
    },
    /// Record an episode and its facts as evidence from ingest_episode JSON arguments
    Episode {
        /// JSON request file, or - for stdin
        #[arg(long)]
        file: PathBuf,
    },
    /// Run recall and print its text
    Recall {
        text: Option<String>,
        #[arg(long = "seed", value_name = "IRI")]
        seeds: Vec<String>,
        #[arg(long = "type", value_name = "IRI")]
        types: Vec<String>,
        #[arg(long = "graph", value_name = "IRI")]
        graphs: Vec<String>,
        #[arg(long)]
        hops: Option<u64>,
        #[arg(long)]
        reviewed_only: bool,
        #[arg(long)]
        include_superseded: bool,
        /// A commit or time: N, commit:N, time:<RFC 3339>
        #[arg(long)]
        at: Option<String>,
    },
    /// Ask a question through the server (POST /{ds}/ask), or run SPARQL with --sparql
    Query {
        question: Option<String>,
        #[arg(long)]
        preview: bool,
        #[arg(long)]
        reviewed_only: bool,
        #[arg(long, value_name = "ID")]
        try_harder: Option<String>,
        /// Run the SPARQL query of FILE (`-` for standard input) instead
        #[arg(long, visible_alias = "file", value_name = "FILE",
              conflicts_with_all = ["question", "try_harder", "preview", "reviewed_only"])]
        sparql: Option<String>,
        /// The results format of --sparql: json, csv, tsv or xml
        #[arg(long, value_name = "FORMAT", default_value = "tsv", requires = "sparql", value_parser = ["tsv", "csv", "xml", "json"])]
        results: String,
    },
    /// Write facts with assert_facts, from flags or from a JSON file
    Assert {
        #[arg(long, value_name = "IRI")]
        graph: Option<String>,
        #[arg(long, value_name = "IRI")]
        source: Option<String>,
        /// One fact as `S P O` (repeatable)
        #[arg(long = "fact", value_name = "S P O")]
        facts: Vec<String>,
        /// The tool's arguments as JSON, or - for standard input
        #[arg(long, value_name = "FILE", conflicts_with_all = ["facts", "retract", "graph", "source"])]
        file: Option<PathBuf>,
        #[arg(long = "retract", value_name = "REIFIER")]
        retract: Vec<String>,
        #[arg(long)]
        message: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Delete import graphs for good, with their reifiers
    Forget {
        #[arg(long = "source", value_name = "IRI")]
        sources: Vec<String>,
        /// A project directory or key
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        harness: Option<String>,
        /// Only session graphs
        #[arg(long)]
        sessions: bool,
        /// Do not ask
        #[arg(long)]
        yes: bool,
    },
    /// List the review inbox: unreviewed facts with an id each, and review branches
    Inbox {
        /// Only facts of this agent or person
        #[arg(long)]
        agent: Option<String>,
        /// session or import for facts; ingest, proposal, consolidation or inbox for
        /// branches
        #[arg(long)]
        kind: Option<String>,
        /// Only import facts of this harness
        #[arg(long)]
        harness: Option<String>,
        /// Only facts of this project (a directory or key)
        #[arg(long)]
        project: Option<String>,
        /// The most facts read from the inbox
        #[arg(long, default_value_t = 200)]
        limit: u64,
    },
    /// Walk the inbox: promote, reject or skip each fact, one choice per line of input
    Review {
        /// Only facts of this agent or person
        #[arg(long)]
        agent: Option<String>,
        /// session or import for facts; ingest, proposal, consolidation or inbox for
        /// branches
        #[arg(long)]
        kind: Option<String>,
        /// Only import facts of this harness
        #[arg(long)]
        harness: Option<String>,
        /// Only facts of this project (a directory or key)
        #[arg(long)]
        project: Option<String>,
        /// The most facts read from the inbox
        #[arg(long, default_value_t = 200)]
        limit: u64,
        /// The graph promoted facts go to (default: consolidatedGraph)
        #[arg(long, value_name = "GRAPH")]
        into: Option<String>,
    },
    /// Promote inbox facts onto a review branch and print the merge preview
    Promote {
        /// Inbox ids, or unique prefixes of them
        ids: Vec<String>,
        /// The graph the facts go to (default: consolidatedGraph)
        #[arg(long, value_name = "GRAPH")]
        into: Option<String>,
        /// Also every inbox fact whose signals all pass
        #[arg(long)]
        all_that_pass: bool,
        /// Only facts that another source corroborates
        #[arg(long)]
        require_corroboration: bool,
        /// Merge the branch after the preview, with the preview's heads as expect
        #[arg(long)]
        merge: bool,
    },
    /// Retract unreviewed facts in one commit whose message names you
    Reject {
        ids: Vec<String>,
        #[arg(long)]
        message: Option<String>,
    },
    /// Write the stored sources as a copy: byte-identical for the same harness, converted
    /// with a copy comment for another
    Export {
        /// Export the stored source files (the only kind of export)
        #[arg(long, required = true)]
        sources: bool,
        /// The harness the files are written for: claude-code, codex or generic
        #[arg(long, value_name = "HARNESS")]
        to: String,
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
        /// A project directory or key (default: the current directory's project)
        #[arg(long)]
        project: Option<String>,
        /// Only sources of this harness
        #[arg(long)]
        harness: Option<String>,
        /// Also the user-scope files
        #[arg(long)]
        user_scope: bool,
        /// Overwrite existing files
        #[arg(long)]
        force: bool,
    },
    /// Print, or merge with --write, the hooks, the skill and the MCP configuration of a
    /// harness
    Setup {
        #[arg(value_parser = ["claude-code", "codex"])]
        harness: String,
        #[arg(long)]
        write: bool,
        #[arg(long, default_value = "user", value_parser = ["user", "project"])]
        scope: String,
        /// Only the session start hook that prints the brief
        #[arg(long)]
        brief: bool,
        /// Import the session's transcript at its end (the dataset and the project must
        /// allow transcripts too)
        #[arg(long)]
        transcripts: bool,
    },
}

/// How a command that starts a server task waits for it.
#[derive(Args, Debug, Clone)]
pub struct TaskFlags {
    /// Print the task once it starts instead of waiting for its result
    #[arg(long, conflicts_with = "loc")]
    pub no_wait: bool,
    /// The most seconds the task may run on the server
    #[arg(long, value_name = "SECONDS")]
    pub deadline: Option<f64>,
}

/// Print one JSON document.
pub fn print_json(v: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
    );
}

/// `sparkles memory`: run, print, and exit with the status of §10.1.
pub fn run(args: MemoryArgs, opts: StoreOptions) -> Result<()> {
    run_with_hooks(args, opts, crate::hooks(), crate::AssistHooks::default())
}

/// `sparkles memory` with explicitly injected runtime [`crate::state::McpHooks`] and
/// [`crate::AssistHooks`] so `--loc` serves the full MCP + Assist router.
pub fn run_with_hooks(
    args: MemoryArgs,
    opts: StoreOptions,
    mcp_hooks: crate::state::McpHooks,
    assist_hooks: crate::AssistHooks,
) -> Result<()> {
    let json_mode = args.common.json;
    let if_reachable = args.common.if_reachable;
    match ops::dispatch(args, opts, mcp_hooks, assist_hooks) {
        Ok(code) => {
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Err(e) if e.exit == EXIT_UNREACHABLE && if_reachable => Ok(()),
        Err(e) => {
            if json_mode {
                let mut j = json!({ "error": e.message, "code": e.code });
                if let Some(d) = &e.detail {
                    j["detail"] = d.clone();
                }
                print_json(&j);
            } else {
                eprintln!("error: {}", e.message);
                if let Some(d) = &e.detail {
                    eprintln!("{}", serde_json::to_string_pretty(d).unwrap_or_default());
                }
            }
            std::process::exit(e.exit);
        }
    }
}
