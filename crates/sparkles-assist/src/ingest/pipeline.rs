//! One ingestion, as its caller (spec C18 §7): conversion, registration on the review
//! branch, the estimate and its confirmation, extraction, linking and the proposals.
//!
//! The same [`run`] serves `POST /api/v1/datasets/{ds}/ai/ingestions`, which runs it as a task and reports
//! its progress, and `sparkles ingest`. A document that cannot be converted, such as a
//! PDF that needs OCR on a server without it, ends the run before anything is written:
//! no branch, no source.

use super::convert::{self, Converted, Format, Refusal};
use super::{PdfRuntime, Status, Task};
use crate::auth::{Level, Principal};
use crate::mcp::errors::ToolError;
use crate::mcp::{Call, McpServer};
use crate::models::{CallOptions, Models, Pair, StepRecord};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The default estimate above which a task waits for confirmation, in tokens (§7.9).
pub const DEFAULT_CONFIRM_TOKENS: u64 = 200_000;
/// The default confidence that `auto` mode needs of every fact (§7.7).
pub const DEFAULT_AUTO_CONFIDENCE: f64 = 0.8;

/// The review modes of §7.7.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// proposals on a scratch branch for a person to review and merge
    #[default]
    Branch,
    /// nothing written: the proposals wait in the task for an approval
    Preview,
    /// written to `main` when every check passes, else as `branch`
    Auto,
    /// a registered source of agent memory: its facts are written on `main` into the
    /// source's graph, which `agentGraphs` matches, so they are unreviewed (§8.10.5)
    Memory,
    /// the source registered and its facts proposed as claims of one evidence batch, in
    /// one commit, for a review policy to project (spec C25)
    Claims,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "branch" => Some(Mode::Branch),
            "preview" => Some(Mode::Preview),
            "auto" => Some(Mode::Auto),
            "memory" => Some(Mode::Memory),
            "claims" => Some(Mode::Claims),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Branch => "branch",
            Mode::Preview => "preview",
            Mode::Auto => "auto",
            Mode::Memory => "memory",
            Mode::Claims => "claims",
        }
    }
}

/// What to ingest and how.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub dataset: String,
    pub bytes: Vec<u8>,
    /// the file's name, which may say its format
    pub name: Option<String>,
    /// the declared media type
    pub media_type: Option<String>,
    /// where the document came from; the source's IRI by default
    pub url: Option<String>,
    pub title: Option<String>,
    /// the source's IRI
    pub iri: Option<String>,
    /// the named graph of the source and its facts
    pub graph: Option<String>,
    pub profile: Option<String>,
    pub mode: Mode,
    /// the review branch (default: `ingest.<slug>-<n>`, or `proposals.<agent>.ingest-…`
    /// for an agent of `memory.json`)
    pub branch: Option<String>,
    pub allow_partial: bool,
    /// extract facts with the `extract` role (default: when the dataset lets ingestion
    /// use its providers)
    pub extract: Option<bool>,
    /// the estimate is confirmed in advance
    pub confirm: bool,
    /// the namespace of the rows of a table's mapping draft
    pub base: Option<String>,
    pub message: Option<String>,
    /// the extract role's pairs, instead of the dataset's (`sparkles ingest --pair`)
    pub pairs: Vec<Pair>,
    /// extract from this registered source, named by its graph, instead of `bytes`
    pub source: Option<String>,
    /// claims mode: the evidence source-record graph, when the settings name several
    pub source_graph: Option<String>,
    /// claims mode: the evidence proposal graph, when the settings name several
    pub proposal_graph: Option<String>,
}

/// Where a run reports progress and waits for its confirmation.
pub trait Progress {
    fn status(&self, status: Status, progress: f32, message: Option<String>);
    fn estimate(&self, estimate: &Value);
    /// wait for the confirmation of the estimate: `false` when it did not come
    fn confirm(&self) -> bool;
    /// keep what an approval of a preview writes
    fn approval(&self, a: Approval);
}

/// A task reports to itself.
impl Progress for Task {
    fn status(&self, status: Status, progress: f32, message: Option<String>) {
        self.set(status, progress, message);
    }

    fn estimate(&self, estimate: &Value) {
        self.update(|s| s.estimate = Some(estimate.clone()));
    }

    fn confirm(&self) -> bool {
        let progress = self.state.lock().progress;
        self.set(
            Status::AwaitingConfirmation,
            progress,
            Some("the estimate is above the dataset's threshold: confirm to go on".into()),
        );
        self.wait_confirmation(super::CONFIRM_WAIT)
    }

    fn approval(&self, a: Approval) {
        self.update(|s| s.approval = Some(a));
    }
}

/// The command line reports nothing and never waits: an estimate above the threshold
/// needs `--confirm`.
pub struct Quiet;

impl Progress for Quiet {
    fn status(&self, _: Status, _: f32, _: Option<String>) {}
    fn estimate(&self, _: &Value) {}
    fn confirm(&self) -> bool {
        false
    }
    fn approval(&self, _: Approval) {}
}

/// What the approval of a preview writes to `main` (§7.7).
#[derive(Clone, Debug)]
pub struct Approval {
    /// `register_converted`'s arguments
    pub register: Map<String, Value>,
    /// `assert_facts` calls, in order, with `ifHead` set on the first
    pub asserts: Vec<Map<String, Value>>,
    /// `main`'s head when the preview was made
    pub head: u64,
}

/// What a run needs.
pub struct Ctx<'a> {
    pub server: &'a McpServer,
    pub models: Option<&'a Models>,
    pub principal: &'a Principal,
    pub progress: &'a dyn Progress,
    pub deadline: Instant,
    pub cancel: Arc<AtomicBool>,
    pub pdf: Arc<PdfRuntime>,
    pub request_id: String,
}

/// A failure of a run: its code, status and message, with details.
pub struct Failed(pub Value);

impl Failed {
    pub fn new(code: &str, message: impl Into<String>) -> Failed {
        Failed(json!({ "code": code, "message": message.into() }))
    }
}

impl From<ToolError> for Failed {
    fn from(e: ToolError) -> Failed {
        let mut j = json!({ "code": e.code, "message": e.message, "status": e.status });
        if let Some(h) = e.hint {
            j["hint"] = h.into();
        }
        if let Some(d) = e.data {
            j["data"] = d;
        }
        Failed(j)
    }
}

impl From<Refusal> for Failed {
    fn from(r: Refusal) -> Failed {
        let mut j = r.json();
        j["status"] = r.status.into();
        Failed(j)
    }
}

/// The steps a run's model calls took.
#[derive(Default)]
pub struct Usage {
    pub steps: Vec<StepRecord>,
    pub escalations: Vec<Value>,
    pub chunks: Vec<Value>,
}

impl Usage {
    pub fn json(&self, started: Instant) -> Value {
        let input: u64 = self.steps.iter().map(|s| s.input_tokens).sum();
        let output: u64 = self.steps.iter().map(|s| s.output_tokens).sum();
        let mut j = json!({
            "modelCalls": self.steps.iter().map(|s| u64::from(s.requests)).sum::<u64>(),
            "inputTokens": input,
            "outputTokens": output,
            "elapsedMs": started.elapsed().as_millis() as u64,
            "steps": self.steps.iter().map(StepRecord::json).collect::<Vec<_>>(),
        });
        crate::models::steps_json(&mut j, &self.steps);
        let costs: Vec<f64> = self.steps.iter().filter_map(|s| s.estimated_cost).collect();
        if !costs.is_empty() {
            j["estimatedCost"] = json!((costs.iter().sum::<f64>() * 1e6).round() / 1e6);
        }
        if !self.escalations.is_empty() {
            j["escalations"] = self.escalations.clone().into();
        }
        if !self.chunks.is_empty() {
            j["chunks"] = self.chunks.clone().into();
        }
        j
    }
}

pub struct Run<'a, 'c> {
    pub ctx: &'a Ctx<'c>,
    pub dataset: String,
    pub usage: Usage,
}

impl Run<'_, '_> {
    pub fn cancelled(&self) -> bool {
        self.ctx.cancel.load(Ordering::Relaxed)
    }

    pub fn check(&self) -> Result<(), Failed> {
        if self.cancelled() {
            return Err(Failed::new("cancelled", "the ingestion was cancelled"));
        }
        if Instant::now() >= self.ctx.deadline {
            return Err(Failed::new("timeout", "the ingestion's deadline passed"));
        }
        Ok(())
    }

    /// The options of a model call of this run. Its cancel interrupts the call, also while
    /// the provider has not answered. What the provider reports for an interrupted call
    /// still counts against the daily budgets of the dataset and the caller.
    pub fn call_options(&self) -> CallOptions<'_> {
        // the request's thread can outlive the run, so it must not hold the server's state
        let asks = self.ctx.server.state.asks.clone();
        let (dataset, principal) = (self.dataset.clone(), self.ctx.principal.id());
        CallOptions {
            cancel: Some(&self.ctx.cancel),
            on_abandoned: Some(Arc::new(move |_, tokens, _| {
                if tokens > 0 {
                    asks.add_tokens(&dataset, &principal, tokens);
                }
            })),
            ..Default::default()
        }
    }

    /// Call `name` as the caller, on `branch` when given.
    pub fn tool(&self, name: &str, args: Value, branch: Option<&str>) -> Result<Value, ToolError> {
        let mut m = match args {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        m.insert("dataset".into(), self.dataset.clone().into());
        let left = self.ctx.deadline.saturating_duration_since(Instant::now());
        let secs = left.min(self.ctx.server.cfg().max_timeout).as_secs_f64();
        if secs < 0.05 {
            return Err(ToolError::new(
                "timeout",
                504,
                "the ingestion's deadline passed",
            ));
        }
        if !m.contains_key("timeoutSeconds") && !matches!(name, "create_branch" | "delete_branch") {
            m.insert("timeoutSeconds".into(), json!(secs));
        }
        let mut call = Call {
            arrived: Instant::now(),
            cancel: self.ctx.cancel.clone(),
            request_id: self.ctx.request_id.clone(),
            principal: self.ctx.principal.clone().on_branch(branch),
            headers: None,
            held: None,
            grant: crate::server_memory::current_grant(),

            preparation: None,
            stored_writes: None,
        };
        Ok(self
            .ctx
            .server
            .run_now(name, m, &mut call)?
            .into_json_value())
    }
}

/// A lower-case slug of a title or file name for branch names: letters, digits and `-`,
/// at most 40.
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "document".into()
    } else {
        out
    }
}

/// The last path segment of a fetch URL can supply a file name for format detection.
pub(super) fn url_name(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    let name = url.path_segments()?.rfind(|s| !s.is_empty())?;
    Some(
        percent_encoding::percent_decode_str(name)
            .decode_utf8_lossy()
            .into_owned(),
    )
}

/// Run one ingestion. The value is the result; the usage is reported either way.
pub fn run(ctx: &Ctx, req: &Request) -> (Result<Value, Value>, Value) {
    let started = Instant::now();
    let mut r = Run {
        ctx,
        dataset: req.dataset.clone(),
        usage: Usage::default(),
    };
    let out = run_inner(&mut r, req).map_err(|f| f.0);
    let usage = r.usage.json(started);
    (out, usage)
}

/// The policy for one ingestion, shared by its text and retained metadata.
pub struct Redaction(crate::mcp::memory::ingest::LocatorRedaction);

impl Redaction {
    pub fn new(r: &Run, ds: &crate::state::Dataset) -> Self {
        Self::for_dataset(&r.ctx.server.state, ds, r.ctx.principal)
    }

    pub fn for_dataset(
        st: &crate::state::AppState,
        ds: &crate::state::Dataset,
        principal: &Principal,
    ) -> Self {
        Self(crate::mcp::memory::ingest::LocatorRedaction::for_dataset(
            st, ds, principal,
        ))
    }

    fn first_match(&self, r: &Run, text: &str) -> Result<Option<(String, usize)>, Failed> {
        if self.0.mode() == crate::assist::ServerIngestRedaction::Off {
            return Ok(None);
        }
        self.0.policy().first_match_checked(text, || r.check())
    }

    fn refusal(text: &str, name: &str, at: usize) -> Failed {
        let offset = text[..at].chars().count();
        Failed(json!({
            "code": "secret-detected",
            "status": 422,
            "message": format!(
                "the text matches the secret pattern {name} at character {offset}; nothing was written"
            ),
            "detector": name,
            "pattern": name,
            "offset": offset,
        }))
    }

    /// Keep the stored rendition and extraction coordinates identical.
    pub fn check_existing(&self, r: &Run, text: &str) -> Result<(), Failed> {
        if let Some((name, at)) = self.first_match(r, text)? {
            if self.0.mode() == crate::assist::ServerIngestRedaction::Refuse {
                return Err(Self::refusal(text, &name, at));
            }
            return Err(Refusal::new(
                "redaction-required",
                422,
                "the stored rendition requires redaction: ingest a new, redacted rendition before extracting facts",
            )
            .into());
        }
        Ok(())
    }

    pub fn text(
        &self,
        r: &Run,
        text: &str,
    ) -> Result<
        (
            sparkles_memory_import::redact::Redacted,
            Vec<sparkles_memory_import::redact::Edit>,
        ),
        Failed,
    > {
        use crate::assist::ServerIngestRedaction::{Redact, Refuse};
        if self.0.mode() == Redact {
            return self.0.policy().redact_bounded(text, convert::MAX_TEXT_BYTES, || r.check(), || {
                Refusal::new(
                    "too-large",
                    413,
                    "redaction would exceed the rendition's size or replacement limit: split the document",
                ).into()
            });
        }
        if self.0.mode() == Refuse
            && let Some((name, at)) = self.first_match(r, text)?
        {
            return Err(Self::refusal(text, &name, at));
        }
        Ok((
            sparkles_memory_import::redact::Redacted {
                text: text.to_string(),
                names: Vec::new(),
            },
            Vec::new(),
        ))
    }

    pub fn document(
        &self,
        r: &Run,
        converted: &mut Converted,
        title: Option<&str>,
    ) -> Result<(Option<String>, std::collections::BTreeMap<String, usize>), Failed> {
        let (redacted, edits) = self.text(r, &converted.text)?;
        let mut counts = redacted.counts();
        converted.replace_text(redacted.text, &edits);
        let title = if let Some(t) = title {
            let (redacted, _) = self.text(r, t)?;
            for (k, v) in redacted.counts() {
                *counts.entry(k).or_default() += v;
            }
            Some(redacted.text)
        } else {
            None
        };
        Ok((title, counts))
    }

    pub fn check_locator(&self, r: &Run, value: &str) -> Result<(), Failed> {
        if self.matches_locator(r, value)? {
            return Err(Refusal::new(
                "sensitive-locator",
                422,
                "a source or graph IRI matches the redaction policy: use a different IRI",
            )
            .into());
        }
        Ok(())
    }

    fn matches_locator(&self, r: &Run, value: &str) -> Result<bool, Failed> {
        self.matches_locator_checked(value, || r.check())
    }

    pub fn matches_locator_checked<E>(
        &self,
        value: &str,
        check: impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        self.0.matches_locator_checked(value, check)
    }

    /// Fetch URLs with userinfo or query strings may identify private resources.
    /// Use a generated source IRI when retaining a URL would disclose that metadata.
    pub fn fetched_locator(&self, r: &Run, url: Option<&str>) -> Result<Option<String>, Failed> {
        let Some(raw) = url else { return Ok(None) };
        let Ok(url) = url::Url::parse(raw) else {
            return Ok(None);
        };
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || self.matches_locator(r, raw)?
        {
            return Ok(None);
        }
        Ok(Some(raw.to_string()))
    }
}

/// The dataset's `ingest.json` members of Phase 4.
pub struct Limits {
    pub confirm_tokens: u64,
    pub auto_confidence: f64,
}

impl Limits {
    fn from_settings(ingest: &crate::mcp::memory::ingest::IngestSettings) -> Self {
        Self {
            confirm_tokens: ingest.confirm_tokens.unwrap_or(DEFAULT_CONFIRM_TOKENS),
            auto_confidence: ingest.auto_confidence.unwrap_or(DEFAULT_AUTO_CONFIDENCE),
        }
    }
}

fn run_inner(r: &mut Run, req: &Request) -> Result<Value, Failed> {
    if req.mode == Mode::Claims {
        return match &req.source {
            Some(src) => super::claims::run_source(r, req, src),
            None => super::claims::run(r, req),
        };
    }
    if let Some(src) = &req.source {
        return run_existing(r, req, src);
    }
    if req.mode == Mode::Memory {
        return Err(Failed::new(
            "bad-argument",
            "memory mode extracts a registered source: name it with source",
        ));
    }
    let ctx = r.ctx;
    let st = &ctx.server.state;
    let ds = ctx
        .server
        .dataset(ctx.principal, Some(&req.dataset))
        .map_err(Failed::from)?;
    let name = req
        .name
        .clone()
        .or_else(|| req.url.as_deref().and_then(url_name));
    let format = Format::detect(req.media_type.as_deref(), name.as_deref(), &req.bytes)?;
    if matches!(format, Format::Csv | Format::Tsv) {
        return super::csv::draft(r, req, &ds, format, name.as_deref());
    }
    if format.is_spreadsheet() {
        #[cfg(feature = "office")]
        return super::csv::workbook(r, req, &ds, format, name.as_deref());
        #[cfg(not(feature = "office"))]
        return Err(Refusal::new(
            "unsupported-format",
            415,
            "this server was built without Office conversion (the office feature)",
        )
        .into());
    }
    if req.mode == Mode::Auto && !ctx.principal.can(&ds.name, Level::Admin) {
        return Err(Failed::new(
            "forbidden",
            "only an admin of the dataset may ingest in auto mode",
        ));
    }
    // the providers this ingestion may use
    let settings = crate::assistant::settings(st, &ds);
    let pairs = if req.pairs.is_empty() {
        extract_pairs(ctx.models, &settings)
    } else {
        req.pairs.clone()
    };
    let extract = match req.extract {
        Some(true) if pairs.is_empty() => {
            return Err(Failed::new(
                "no-model",
                "the dataset's ingestion has no provider and model in the extract role: enable ingest in its assistant settings, with a provider that may receive documents",
            ));
        }
        Some(x) => x,
        None => !pairs.is_empty(),
    };
    // 1. conversion
    ctx.progress.status(Status::Converting, 0.05, None);
    r.check()?;
    let mut converted = convert::convert(
        &req.bytes,
        format,
        &convert::Options {
            allow_partial: req.allow_partial,
            max_input: convert::MAX_INPUT_BYTES,
            max_text: convert::MAX_TEXT_BYTES,
            deadline: ctx.deadline,
            cancel: ctx.cancel.clone(),
            pdf: ctx.pdf.clone(),
            max_images: 0,
        },
    )?;
    r.check()?;
    let raw_title = req
        .title
        .clone()
        .or_else(|| converted.title.clone())
        .or_else(|| name.clone());
    let redaction = Redaction::new(r, &ds);
    let (title, redactions) = redaction.document(r, &mut converted, raw_title.as_deref())?;
    for locator in [&req.iri, &req.graph].into_iter().flatten() {
        redaction.check_locator(r, locator)?;
    }
    let locator = redaction.fetched_locator(r, req.url.as_deref())?;
    let iri = req.iri.as_ref().or(locator.as_ref());
    let profile = req.profile.clone().unwrap_or_else(|| "default".into());
    let ingest = crate::mcp::memory::ingest::ingest_settings(st, &ds);
    let limits = Limits::from_settings(&ingest);
    // 2. the estimate, before anything is written
    let chunks = crate::mcp::memory::ingest::chunk_bounds(&converted.text, false);
    let vocab = if extract {
        Some(super::extract::Vocabulary::read(r, &profile)?)
    } else {
        None
    };
    if let (Some(v), Some(models)) = (&vocab, ctx.models) {
        confirm_estimate(
            r,
            req,
            models,
            &pairs,
            v,
            &converted.text,
            &chunks,
            &limits,
            (&ds, &settings),
        )?;
    }
    r.check()?;
    // 3. registration, on the review branch (a preview writes nothing)
    ctx.progress.status(Status::Registering, 0.15, None);
    let mut reg = Map::new();
    if let Some(g) = &req.graph {
        reg.insert("graph".into(), g.clone().into());
    }
    if let Some(i) = iri {
        reg.insert("iri".into(), i.clone().into());
    }
    if let Some(t) = &title {
        reg.insert(
            "title".into(),
            t.chars().take(1000).collect::<String>().into(),
        );
    }
    reg.insert("format".into(), converted.media_type.clone().into());
    reg.insert("text".into(), converted.text.clone().into());
    reg.insert("profile".into(), profile.clone().into());
    if let Some(m) = &req.message {
        reg.insert("message".into(), m.clone().into());
    }
    reg.insert("rendition".into(), rendition_extras(&converted));
    let base_head = ds.store.snapshot().commit;
    let branch = match req.mode {
        Mode::Preview | Mode::Memory | Mode::Claims => None,
        Mode::Branch | Mode::Auto => Some(review_branch(r, req, &ds, title.as_deref())?),
    };
    let registered = if req.mode == Mode::Preview {
        let mut dry = reg.clone();
        dry.insert("dryRun".into(), true.into());
        r.tool("register_converted", Value::Object(dry), None)?
    } else {
        match r.tool(
            "register_converted",
            Value::Object(reg.clone()),
            branch.as_deref(),
        ) {
            Ok(v) => v,
            Err(e) => {
                discard_branch(r, req, branch.as_deref());
                return Err(e.into());
            }
        }
    };
    if registered["alreadyRegistered"] == true {
        discard_branch(r, req, branch.as_deref());
        let mut out = json!({
            "outcome": "already-registered",
            "format": format.name(),
            "source": registered["source"],
            "graph": registered["graph"],
            "rendition": registered["rendition"],
            "digest": registered["digest"],
            "length": registered["length"],
            "message": "the same text is already registered in this graph; nothing was written",
            "prefixes": registered["prefixes"],
        });
        if !redactions.is_empty() {
            out["redactions"] = json!(redactions);
        }
        return Ok(out);
    }
    if req.mode == Mode::Preview {
        // Keep explicit locators in the form resolved by the dry run. Omitted
        // locators are derived deterministically from the text and these IRIs.
        for (arg, field) in [("iri", "source"), ("graph", "graph")] {
            if let Some(value) = reg.get_mut(arg) {
                *value = registered_iri(&registered, field).into();
            }
        }
    }
    let rendition = registered["rendition"].as_str().unwrap_or("").to_string();
    let mut out = json!({
        "outcome": "registered",
        "mode": req.mode.as_str(),
        "format": format.name(),
        "source": registered["source"],
        "graph": registered["graph"],
        "rendition": rendition,
        "digest": registered["digest"],
        "length": registered["length"],
        "chunks": chunks.len(),
        "profile": profile,
    });
    if !redactions.is_empty() {
        out["redactions"] = json!(redactions);
    }
    if let Some(b) = &branch {
        out["branch"] = b.clone().into();
        out["review"] = review_link(&ds.name, b).into();
    }
    if let Some(c) = registered.get("commit") {
        out["commit"] = c.clone();
    }
    if let Some(p) = registered.get("previousRendition") {
        out["previousRendition"] = p.clone();
        out["staleFacts"] = registered["staleFacts"].clone();
    }
    pages_json(&converted, &mut out);
    if !converted.notes.is_empty() {
        out["notes"] = converted.notes.clone().into();
    }
    if let Some(p) = registered.get("prefixes") {
        out["prefixes"] = p.clone();
    }
    let Some(vocab) = vocab else {
        if !extract && req.extract.is_none() {
            out["notes"] = json!([
                "no fact was extracted: the dataset's assistant does not let ingestion use a provider"
            ]);
        }
        match req.mode {
            Mode::Preview => {
                out["outcome"] = "preview".into();
                out["head"] = base_head.into();
                ctx.progress.approval(Approval {
                    register: reg,
                    asserts: Vec::new(),
                    head: base_head,
                });
            }
            Mode::Auto => {
                let b = branch.as_deref().expect("auto has a branch");
                let message = format!("Ingest {}", title.as_deref().unwrap_or("a document"));
                merge_if(r, b, &message, None, req.branch.is_none(), &mut out)?;
            }
            Mode::Branch | Mode::Memory | Mode::Claims => {}
        }
        return Ok(out);
    };
    let models = ctx.models.expect("an extraction has providers");
    // 6. extraction, linking and the proposals
    let ex = super::extract::extract(r, models, &pairs, &vocab, &converted.text, &chunks, None)?;
    let proposals = super::extract::propose(
        r,
        &vocab,
        &ex,
        &registered,
        branch.as_deref(),
        req.mode == Mode::Preview,
        &converted,
    )?;
    let facts_ok = proposals.summary["proposed"].as_u64().unwrap_or(0);
    out["outcome"] = if facts_ok > 0 { "proposed" } else { "no-facts" }.into();
    for (k, v) in proposals.summary.as_object().into_iter().flatten() {
        out[k] = v.clone();
    }
    match req.mode {
        Mode::Preview => {
            out["outcome"] = "preview".into();
            out["head"] = base_head.into();
            let mut asserts = proposals.calls.clone();
            if let Some(first) = asserts.first_mut() {
                first.insert("ifHead".into(), (base_head + 1).into());
            }
            ctx.progress.approval(Approval {
                register: reg,
                asserts,
                head: base_head,
            });
        }
        Mode::Auto => {
            let b = branch.as_deref().expect("auto has a branch");
            let message = format!("Ingest {}", title.as_deref().unwrap_or("a document"));
            let why = auto_blocker(&proposals, &limits);
            merge_if(r, b, &message, why, req.branch.is_none(), &mut out)?;
        }
        Mode::Branch | Mode::Memory | Mode::Claims => {}
    }
    ctx.progress.status(Status::Writing, 0.99, None);
    Ok(out)
}

/// Estimate an extraction, report the estimate, check the dataset's daily budget, and
/// wait for a confirmation when the estimate is above the dataset's threshold (§7.9).
#[allow(clippy::too_many_arguments)]
pub(super) fn confirm_estimate(
    r: &Run,
    req: &Request,
    models: &Models,
    pairs: &[Pair],
    v: &super::extract::Vocabulary,
    text: &str,
    chunks: &[(usize, usize)],
    limits: &Limits,
    (ds, settings): (&crate::state::Dataset, &crate::assistant::AssistantSettings),
) -> Result<(), Failed> {
    let ctx = r.ctx;
    let est = super::extract::estimate(models, pairs, v, text, chunks);
    let mut e = est.clone();
    e["threshold"] = limits.confirm_tokens.into();
    let tokens = est["tokens"].as_u64().unwrap_or(0);
    e["needsConfirmation"] = (tokens > limits.confirm_tokens).into();
    ctx.progress.estimate(&e);
    budget_check(&ctx.server.state, ds, settings, ctx.principal)?;
    if tokens > limits.confirm_tokens && !req.confirm && !ctx.progress.confirm() {
        return Err(Failed(json!({
            "code": if r.cancelled() { "cancelled" } else { "not-confirmed" },
            "message": format!(
                "the extraction would take about {tokens} tokens, above the dataset's threshold of {}, and was not confirmed",
                limits.confirm_tokens
            ),
            "estimate": e,
        })));
    }
    Ok(())
}

/// Merge `branch` into `main` when nothing blocks it and the merge preview finds no
/// conflict or guard finding. Clean up a task-created branch if its commits were
/// all merged. Otherwise report why the merge was skipped in `autoFallback`.
pub fn merge_if(
    r: &Run,
    branch: &str,
    message: &str,
    mut why: Option<String>,
    cleanup: bool,
    out: &mut Value,
) -> Result<(), Failed> {
    // the merge preview: the guard of main and conflicts keep the branch
    let preview = if why.is_none() {
        let p = r.tool(
            "merge_branch",
            json!({ "source": branch, "message": message }),
            None,
        )?;
        if p["mergeable"] != true {
            why = Some("the merge preview found conflicts or guard findings".into());
        }
        Some(p)
    } else {
        None
    };
    match (why, preview) {
        (None, Some(p)) => {
            let m = r.tool(
                "merge_branch",
                json!({ "source": branch, "message": message, "dryRun": false,
                        "expect": p["expect"] }),
                None,
            )?;
            out["outcome"] = "merged".into();
            out["merge"] = m;
            if cleanup {
                cleanup_merged_branch(r, branch, out);
            }
        }
        (w, _) => {
            out["autoFallback"] = w.unwrap_or_default().into();
        }
    }
    Ok(())
}

pub(super) fn cleanup_merged_branch(r: &Run, branch: &str, out: &mut Value) {
    if r.tool("delete_branch", json!({ "name": branch }), None)
        .is_ok()
        && let Some(o) = out.as_object_mut()
    {
        o.remove("review");
    }
}

/// A registration result's IRI as a SPARQL term independent of the live prefixes.
pub(super) fn registered_iri(registered: &Value, field: &str) -> String {
    registered["resolved"][field]
        .as_str()
        // Existing sources pass their already resolved terms directly.
        .or_else(|| registered[field].as_str())
        .expect("registration returns IRIs")
        .to_owned()
}

/// An IRI as a tool returned it, `<…>` or a prefixed name of `prefixes`, made bare.
pub fn expand_iri(s: &str, prefixes: &Value) -> String {
    if let Some(x) = s.strip_prefix('<').and_then(|x| x.strip_suffix('>')) {
        return x.to_string();
    }
    if let Some((p, local)) = s.split_once(':')
        && let Some(ns) = prefixes[p].as_str()
    {
        return format!("{ns}{local}");
    }
    s.to_string()
}

/// The review page of a branch.
fn review_link(ds: &str, branch: &str) -> String {
    format!(
        "/ui/datasets/{}/review/{}",
        percent_encoding::utf8_percent_encode(ds, percent_encoding::NON_ALPHANUMERIC),
        percent_encoding::utf8_percent_encode(branch, percent_encoding::NON_ALPHANUMERIC)
    )
}

/// Extract facts from a source that is already registered, named by its graph (or by
/// its IRI when that is its graph). The text of its current rendition goes through the
/// estimate, the `extract` role, linking and `assert_facts` as an upload's does. An
/// import of harness memory with `imports.extract: "server"` extracts its sources this
/// way, in `memory` mode (§8.10.5).
fn run_existing(r: &mut Run, req: &Request, source: &str) -> Result<Value, Failed> {
    let ctx = r.ctx;
    let st = &ctx.server.state;
    let ds = ctx
        .server
        .dataset(ctx.principal, Some(&req.dataset))
        .map_err(Failed::from)?;
    if req.mode == Mode::Preview {
        return Err(Failed::new(
            "bad-argument",
            "a registered source is extracted in branch, auto or memory mode",
        ));
    }
    if req.mode == Mode::Auto && !ctx.principal.can(&ds.name, Level::Admin) {
        return Err(Failed::new(
            "forbidden",
            "only an admin of the dataset may ingest in auto mode",
        ));
    }
    let settings = crate::assistant::settings(st, &ds);
    let pairs = if req.pairs.is_empty() {
        extract_pairs(ctx.models, &settings)
    } else {
        req.pairs.clone()
    };
    let Some(models) = ctx.models.filter(|_| !pairs.is_empty()) else {
        return Err(Failed::new(
            "no-model",
            "the dataset's ingestion has no provider and model in the extract role: enable ingest in its assistant settings, with a provider that may receive documents",
        ));
    };
    let ReadSource {
        found,
        graph,
        rendition,
        text,
        chunks,
        ..
    } = read_source(r, source, None)?;
    let raw_title = req
        .title
        .clone()
        .or_else(|| found["title"].as_str().map(str::to_string));
    let redaction = Redaction::new(r, &ds);
    redaction.check_existing(r, &text)?;
    let title = raw_title
        .map(|title| redaction.text(r, &title).map(|(value, _)| value.text))
        .transpose()?;
    if req.mode == Mode::Memory && !crate::assist::memory_settings(st, &ds).is_agent_graph(&graph) {
        return Err(Failed::new(
            "not-agent-memory",
            format!(
                "memory mode writes on main only into graphs that agentGraphs matches, and <{graph}> is not one: use branch mode"
            ),
        ));
    }
    let profile = req.profile.clone().unwrap_or_else(|| "default".into());
    let ingest = crate::mcp::memory::ingest::ingest_settings(st, &ds);
    let limits = Limits::from_settings(&ingest);
    let vocab = super::extract::Vocabulary::read(r, &profile)?;
    confirm_estimate(
        r,
        req,
        models,
        &pairs,
        &vocab,
        &text,
        &chunks,
        &limits,
        (&ds, &settings),
    )?;
    r.check()?;
    // 3. the branch, unless the facts are agent memory written on main
    let branch = match req.mode {
        Mode::Memory | Mode::Preview | Mode::Claims => None,
        Mode::Branch | Mode::Auto => Some(review_branch(r, req, &ds, title.as_deref())?),
    };
    let mut out = json!({
        "outcome": "proposed",
        "mode": req.mode.as_str(),
        "source": found["source"],
        "graph": graph,
        "rendition": rendition,
        "length": found["length"],
        "chunks": chunks.len(),
        "profile": profile,
    });
    if let Some(b) = &branch {
        out["branch"] = b.clone().into();
        out["review"] = review_link(&ds.name, b).into();
    }
    let converted = Converted {
        text,
        media_type: found["format"]
            .as_str()
            .unwrap_or("text/markdown")
            .to_string(),
        title: title.clone(),
        page_starts: Vec::new(),
        images: Vec::new(),
        ocr_pages: Vec::new(),
        omitted_pages: Vec::new(),
        notes: Vec::new(),
    };
    let registered =
        json!({ "rendition": format!("<{rendition}>"), "graph": format!("<{graph}>") });
    let ex =
        match super::extract::extract(r, models, &pairs, &vocab, &converted.text, &chunks, None) {
            Ok(ex) => ex,
            Err(e) => {
                discard_branch(r, req, branch.as_deref());
                return Err(e);
            }
        };
    let proposals = super::extract::propose(
        r,
        &vocab,
        &ex,
        &registered,
        branch.as_deref(),
        false,
        &converted,
    )?;
    let facts_ok = proposals.summary["proposed"].as_u64().unwrap_or(0);
    out["outcome"] = if facts_ok > 0 { "proposed" } else { "no-facts" }.into();
    for (k, v) in proposals.summary.as_object().into_iter().flatten() {
        out[k] = v.clone();
    }
    if req.mode == Mode::Auto {
        let b = branch.as_deref().expect("auto has a branch");
        let message = format!("Ingest {}", title.as_deref().unwrap_or("a source"));
        let why = auto_blocker(&proposals, &limits);
        merge_if(r, b, &message, why, req.branch.is_none(), &mut out)?;
    }
    ctx.progress.status(Status::Writing, 0.99, None);
    Ok(out)
}

/// A registered source, named by its graph or IRI, and the text of its current
/// rendition, captured at one branch commit.
pub(super) struct ReadSource {
    pub found: Value,
    pub prefixes: Value,
    pub graph: String,
    pub rendition: String,
    pub text: String,
    pub chunks: Vec<(usize, usize)>,
    pub commit: Option<u64>,
}

/// Read a registered source and its current rendition's text, chunk by chunk, on
/// `branch` or `main`.
pub(super) fn read_source(
    r: &Run,
    source: &str,
    branch: Option<&str>,
) -> Result<ReadSource, Failed> {
    let ctx = r.ctx;
    ctx.progress
        .status(Status::Registering, 0.05, Some("reading the source".into()));
    let listed = r.tool(
        "list_sources",
        json!({ "graphs": [format!("<{source}>")], "limit": 50 }),
        branch,
    )?;
    let commit = listed["commit"].as_u64();
    let prefixes = listed["prefixes"].clone();
    let found = listed["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s.get("invalidatedAt").is_none())
        .find(|s| {
            let g = expand_iri(s["graph"].as_str().unwrap_or(""), &prefixes);
            let i = expand_iri(s["source"].as_str().unwrap_or(""), &prefixes);
            g == source || i == source
        })
        .cloned()
        .ok_or_else(|| {
            Failed(json!({
                "code": "unknown-source",
                "status": 404,
                "message": format!("no live source you can read is registered in graph <{source}>"),
            }))
        })?;
    let graph = expand_iri(found["graph"].as_str().unwrap_or(""), &prefixes);
    let rendition = expand_iri(found["rendition"].as_str().unwrap_or(""), &prefixes);
    // 2. the text, chunk by chunk, pinned to the same commit as list_sources
    let mut text = String::new();
    let mut chunks: Vec<(usize, usize)> = Vec::new();
    let mut from = 0u64;
    loop {
        r.check()?;
        let mut page_args =
            json!({ "rendition": format!("<{rendition}>"), "from": from, "count": 20 });
        if let Some(c) = commit {
            page_args["atCommit"] = c.into();
        }
        let page = r.tool("read_chunks", page_args, branch)?;
        for c in page["chunks"].as_array().into_iter().flatten() {
            let (Some(a), Some(b), Some(t)) =
                (c["start"].as_u64(), c["end"].as_u64(), c["text"].as_str())
            else {
                continue;
            };
            let (a, b) = (a as usize, b as usize);
            if a != chunks.last().map_or(0, |c| c.1) {
                return Err(Failed::new(
                    "no-text",
                    "the rendition's chunks do not cover its text",
                ));
            }
            text.push_str(t);
            chunks.push((a, b));
        }
        match page["next"].as_u64() {
            Some(n) if n > from => from = n,
            _ => break,
        }
    }
    Ok(ReadSource {
        found,
        prefixes,
        graph,
        rendition,
        text,
        chunks,
        commit,
    })
}

/// Why `auto` mode keeps the proposals on the branch, if it does (§7.7).
fn auto_blocker(p: &super::extract::Proposals, limits: &Limits) -> Option<String> {
    let s = &p.summary;
    if s["proposed"].as_u64().unwrap_or(0) == 0 {
        return Some("no fact was proposed".into());
    }
    if s["failed"].as_array().is_some_and(|f| !f.is_empty()) {
        return Some("some facts failed their checks".into());
    }
    if s["entities"]["ambiguous"].as_u64().unwrap_or(0) > 0 {
        return Some("an entity is ambiguous".into());
    }
    if p.guard_findings {
        return Some("the dataset's guard reported findings".into());
    }
    if p.min_confidence < limits.auto_confidence {
        return Some(format!(
            "a fact's confidence is below {}",
            limits.auto_confidence
        ));
    }
    None
}

/// The pages, OCR pages and omitted pages of a rendition, for `register_converted`.
pub(super) fn rendition_extras(c: &Converted) -> Value {
    json!({
        "pageStarts": c.page_starts,
        "ocrPages": c.ocr_pages,
        "omittedPages": c.omitted_pages,
    })
}

fn pages_json(c: &Converted, out: &mut Value) {
    if !c.page_starts.is_empty() {
        out["pages"] = convert::PageMap::new(&c.text, &c.page_starts)
            .entries()
            .map(|(start, page)| json!({ "page": page, "start": start }))
            .collect::<Vec<_>>()
            .into();
    }
    if !c.ocr_pages.is_empty() {
        out["ocrPages"] = c.ocr_pages.clone().into();
    }
    if !c.omitted_pages.is_empty() {
        out["omittedPages"] = c.omitted_pages.clone().into();
    }
}

/// The `extract` role's pairs for a dataset: none unless its assistant is enabled with
/// `ingest`, and only providers that may receive documents (§3.5).
pub fn extract_pairs(
    models: Option<&Models>,
    s: &crate::assistant::AssistantSettings,
) -> Vec<Pair> {
    let Some(models) = models else {
        return Vec::new();
    };
    if !s.enabled || !s.ingest {
        return Vec::new();
    }
    crate::assistant::configured_extract_pairs(models, s)
        .into_iter()
        .filter(|p| s.send_to(&p.provider) >= crate::assistant::Send::Documents)
        .collect()
}

/// A daily cap of the dataset that is already spent (§3.5) refuses the extraction
/// before any call.
fn budget_check(
    st: &crate::state::AppState,
    ds: &crate::state::Dataset,
    s: &crate::assistant::AssistantSettings,
    p: &Principal,
) -> Result<(), Failed> {
    let over = |used: u64, cap: Option<u64>| cap.is_some_and(|c| used >= c);
    if over(
        st.asks.tokens_today(&ds.name, None),
        s.budget.per_dataset_per_day,
    ) || over(
        st.asks.tokens_today(&ds.name, Some(&p.id())),
        s.budget.per_principal_per_day,
    ) {
        return Err(Failed::new(
            "budget-exceeded",
            "this dataset's model budget for today is used up",
        ));
    }
    Ok(())
}

/// Create the review branch: the request's, or `ingest.<slug>-<n>` (an agent of
/// `memory.json` gets `proposals.<agent>.ingest-<slug>-<n>`, which its grants cover).
fn review_branch(
    r: &Run,
    req: &Request,
    ds: &Arc<crate::state::Dataset>,
    title: Option<&str>,
) -> Result<String, Failed> {
    let st = &r.ctx.server.state;
    let note = format!("Ingestion of {}", title.unwrap_or("a document"));
    let create = |name: &str| r.tool("create_branch", json!({ "name": name, "note": note }), None);
    if let Some(b) = &req.branch {
        if st.branch_dataset(ds, b).is_ok() {
            return Ok(b.clone());
        }
        create(b)?;
        return Ok(b.clone());
    }
    let s = slug(title.unwrap_or("document"));
    numbered_branch(
        r,
        ds,
        &|agent| match agent {
            Some(a) => format!("proposals.{a}.ingest-{s}"),
            None => format!("ingest.{s}"),
        },
        &note,
    )
}

/// Create the first free branch `<stem>-<n>`, where the stem depends on whether the
/// caller is an agent of `memory.json`, whose grants cover only its `proposals.{agent}.`
/// branches.
pub fn numbered_branch(
    r: &Run,
    ds: &Arc<crate::state::Dataset>,
    stem_for: &dyn Fn(Option<&str>) -> String,
    note: &str,
) -> Result<String, Failed> {
    let st = &r.ctx.server.state;
    let create = |name: &str| r.tool("create_branch", json!({ "name": name, "note": note }), None);
    let settings = crate::assist::memory_settings(st, ds);
    let caller = r.ctx.principal.caller();
    let agent = std::iter::once(caller.user.clone())
        .flatten()
        .chain(caller.roles.iter().cloned())
        .find(|n| settings.agents.contains_key(n));
    let stem = stem_for(agent.as_deref());
    let existing: std::collections::BTreeSet<String> = ds
        .store
        .branches()
        .map(|l| l.into_iter().map(|b| b.name).collect())
        .unwrap_or_default();
    for n in 1..1000 {
        let name = format!("{stem}-{n}");
        if existing.contains(&name) || !sparkles::branch::valid_name(&name) {
            continue;
        }
        match create(&name) {
            Ok(_) => return Ok(name),
            // created meanwhile by another ingestion
            Err(e) if e.code.as_ref() == "branch-exists" || e.status == 409 => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(Failed::new(
        "no-branch",
        format!("no free branch name {stem}-N"),
    ))
}

/// Delete a review branch that this run created and that holds nothing.
fn discard_branch(r: &Run, req: &Request, branch: Option<&str>) {
    if let Some(b) = branch
        && req.branch.as_deref() != Some(b)
    {
        let _ = r.tool("delete_branch", json!({ "name": b }), None);
    }
}

/// Approve a preview: register the source and write its facts on `main`, unless `main`
/// moved since the preview (`ifHead`).
pub fn approve(ctx: &Ctx, dataset: &str, a: &Approval) -> Result<Value, Value> {
    let r = Run {
        ctx,
        dataset: dataset.to_string(),
        usage: Usage::default(),
    };
    let mut args = a.register.clone();
    args.insert("ifHead".into(), a.head.into());
    let reg = r
        .tool("register_converted", Value::Object(args), None)
        .map_err(|e| Failed::from(e).0)?;
    let mut commits = Vec::new();
    for call in &a.asserts {
        let out = r
            .tool("assert_facts", Value::Object(call.clone()), None)
            .map_err(|e| Failed::from(e).0)?;
        if let Some(c) = out.get("commit") {
            commits.push(c.clone());
        }
    }
    Ok(json!({
        "outcome": "approved",
        "source": reg["source"],
        "rendition": reg["rendition"],
        "commits": commits,
    }))
}

/// How long a run may take by default.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(3600);
