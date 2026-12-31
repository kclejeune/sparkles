//! Input handling shared by load and patch. Files staged for a second parse
//! or for decompression have the same lifetime as the command.
use anyhow::{Result, ensure};
use sparkles::codec::Codec;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub(super) struct InputOptions {
    /// Maximum temporary bytes for stdin and local decompression (8 GiB by default)
    #[arg(long, default_value_t = 8_u64 << 30, value_name = "BYTES")]
    pub max_stage_bytes: u64,
    /// Allow the SDK to retry staged stdin under its normal write retry policy
    #[arg(long, requires = "server", conflicts_with = "loc")]
    pub replay_stdin: bool,
}

impl InputOptions {
    pub fn check(&self, stdin: bool) -> Result<()> {
        ensure!(!self.replay_stdin || stdin, "--replay-stdin requires -");
        Ok(())
    }
}

pub(super) struct Staging {
    left: u64,
    files: Vec<tempfile::TempPath>,
}

impl Staging {
    pub fn new(opts: &InputOptions) -> Self {
        Self {
            left: opts.max_stage_bytes,
            files: Vec::new(),
        }
    }

    pub fn copy(&mut self, input: impl Read) -> Result<PathBuf> {
        let mut file = tempfile::NamedTempFile::new()?;
        self.left -= copy_limited(input, &mut file, self.left)?;
        let path = file.into_temp_path();
        let name = path.to_path_buf();
        self.files.push(path);
        Ok(name)
    }
}

fn copy_limited(input: impl Read, mut file: impl std::io::Write, limit: u64) -> Result<u64> {
    let mut input = input.take(limit);
    let n = std::io::copy(&mut input, &mut file)?;
    ensure!(
        input.into_inner().read(&mut [0])? == 0,
        "input exceeds --max-stage-bytes"
    );
    Ok(n)
}

pub(super) fn codec(
    input: &mut impl Read,
    path: &Path,
    explicit: Option<Codec>,
) -> Result<(Codec, Vec<u8>)> {
    let mut head = Vec::new();
    input.take(Codec::MAGIC_LEN as u64).read_to_end(&mut head)?;
    let (codec, _) = Codec::detect(explicit, &head, Some(path))?;
    ensure!(codec.supported(), "built without {codec}");
    Ok((codec, head))
}

#[cfg(feature = "auth")]
pub(super) use remote::Writer;

#[cfg(feature = "auth")]
mod remote {
    use super::*;
    use crate::cli::report;
    use anyhow::{Context, bail};
    use sparkles::io::{RdfSyntax, Source, SourceData};
    use sparkles_client::{
        Client, Dataset, Load, PatchBody, PatchFormat, RdfBody, Receipt, UploadOptions, UploadPart,
    };
    use std::fs::File;

    pub(crate) struct Writer {
        rt: tokio::runtime::Runtime,
        ds: Dataset,
        target: String,
        opts: UploadOptions,
        report: Option<String>,
    }

    impl Writer {
        pub fn new(
            server: &str,
            insecure: bool,
            dataset: &str,
            message: Option<&str>,
            report: Option<String>,
        ) -> Result<Self> {
            let (base, builder) = if server.starts_with("@desktop/") {
                let session = sparkles_runtime::config::session::Connection::open(server)?;
                let builder = Client::builder(&session.base)
                    .http_client_builder(session.http())
                    .bearer_token(session.token);
                (session.base, builder)
            } else {
                let base = crate::remote::normalize(server, insecure)?;
                let builder = Client::builder(&base).saved_credentials();
                (base, builder)
            };
            let client = if insecure {
                builder.allow_insecure_http()
            } else {
                builder
            }
            .build()?;
            let ds = client.dataset(dataset);
            let (name, branch) = dataset.split_once('@').unwrap_or((dataset, "main"));
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let mut opts = UploadOptions::new();
            if let Some(message) = message {
                opts = opts.message(message);
            }
            Ok(Self {
                rt,
                ds,
                target: format!("{base} /{name} @ {branch}"),
                opts,
                report,
            })
        }

        pub fn run(self, f: impl FnOnce(&Self) -> Result<()>) -> Result<()> {
            let result = f(&self);
            // A refusal or cancellation can arrive during a blocking stdin
            // read. The CLI must be able to exit without waiting for EOF.
            self.rt.shutdown_background();
            result
        }

        fn send(&self, request: Load, options: &UploadOptions) -> sparkles_client::Result<Receipt> {
            self.rt.block_on(async {
                tokio::select! {
                    biased;
                    Ok(()) = tokio::signal::ctrl_c() => Err(sparkles_client::Error::Cancelled),
                    result = self.ds.load_with(request, options) => result,
                }
            })
        }

        fn receipt(&self, command: &str, r: &Receipt) -> Result<()> {
            if self.report.is_some() {
                let (name, branch) = self
                    .ds
                    .name()
                    .split_once('@')
                    .unwrap_or((self.ds.name(), "main"));
                let mut url = self.ds.client().base_url().expect("remote server").clone();
                url.path_segments_mut()
                    .expect("server URL")
                    .pop_if_empty()
                    .push(name);
                report::write_receipt(
                    url.as_str(),
                    branch,
                    command,
                    &r.body,
                    r.committed == Some(true),
                    r.body["aborted"] == true,
                )?;
            }
            Ok(())
        }

        pub fn load(
            &self,
            sources: &[Source],
            stdin: Option<usize>,
            input: &InputOptions,
            stage: &mut Staging,
        ) -> Result<()> {
            let first = &sources[0];
            let mut opts = self.opts.clone();
            if let Some(graph) = &first.graph {
                opts = opts.graph(graph.as_str());
            }
            let graph = first.graph.as_ref().map_or("dataset", |g| g.as_str());
            let target = format!("{} · {graph}", self.target);
            let atomic = sources.len() > 1 && self.rt.block_on(self.ds.supports_upload())?;
            let requests = if atomic {
                vec![multipart(sources)?]
            } else {
                if sources.len() > 1 {
                    ensure!(
                        self.report.as_deref() != Some("json"),
                        "legacy server writes each file separately, use --receipt jsonl"
                    );
                    for s in sources {
                        sparkles::io::parse_source_into(s, |_| Ok(()))
                            .with_context(|| s.name.clone())?;
                    }
                }
                // Finish local decoding and preflight every file before the
                // first legacy write. Never split a failed atomic request.
                sources
                    .iter()
                    .map(|s| single(s, stage).map(Load::Rdf))
                    .collect::<Result<Vec<_>>>()?
            };
            let names: Vec<_> = sources.iter().map(|s| s.name.as_str()).collect();
            let mut previous = None;
            for (i, request) in requests.into_iter().enumerate() {
                let end = if atomic { names.len() } else { i + 1 };
                let current = &names[i..end];
                let unknown = || {
                    format!(
                        "{target} · receipt unknown for {current:?} · completed {:?} · pending {:?} · check the server before retrying",
                        &names[..i],
                        &names[end..]
                    )
                };
                let mut options = opts.clone();
                if stdin.is_some_and(|index| (i..end).contains(&index)) {
                    options = input.stdin_options(options);
                }
                let r = self.send(request, &options).map_err(|error| {
                    let refused = match &error {
                        sparkles_client::Error::Config(_) | sparkles_client::Error::Io { .. } => {
                            true
                        }
                        sparkles_client::Error::Status(status) => {
                            status.retryable || (400..500).contains(&status.status)
                        }
                        _ => false,
                    };
                    let context = if refused {
                        format!(
                            "{target} · failed {current:?} · completed {:?} · pending {:?}",
                            &names[..i],
                            &names[i..]
                        )
                    } else {
                        unknown()
                    };
                    anyhow::Error::new(error).context(context)
                })?;
                if let Some(last) = &previous {
                    check_after(&r, last).with_context(unknown)?;
                }
                self.receipt("load", &r)?;
                let count = r.body["count"]
                    .as_u64()
                    .map(|n| format!(" {n} quads"))
                    .unwrap_or_default();
                let inputs = r.body["inputCount"]
                    .as_u64()
                    .map(|n| format!(" from {n} input quads"))
                    .unwrap_or_default();
                let kind = if r.committed == Some(true) {
                    "commit"
                } else {
                    "unchanged head"
                };
                progress_note!(
                    "{target} · loaded{count}{inputs} · {current:?} · {kind} {}:{}",
                    r.dataset_id.as_deref().unwrap(),
                    r.commit_seq.unwrap()
                );
                previous = Some(r);
            }
            Ok(())
        }

        /// Preview a load as the one request that would commit it. Files that a server
        /// takes only in separate requests have no single candidate state to report.
        pub fn preview_load(
            &self,
            sources: &[Source],
            stdin: Option<usize>,
            input: &InputOptions,
            stage: &mut Staging,
        ) -> Result<()> {
            let mut opts = self.opts.clone();
            if let Some(graph) = &sources[0].graph {
                opts = opts.graph(graph.as_str());
            }
            if stdin.is_some() {
                opts = input.stdin_options(opts);
            }
            let request = if sources.len() > 1 {
                ensure!(
                    self.rt.block_on(self.ds.supports_upload())?,
                    "--dry-run previews one commit, and the server loads several files in separate commits. Preview one file at a time"
                );
                multipart(sources)?
            } else {
                Load::Rdf(single(&sources[0], stage)?)
            };
            self.report_preview("load", self.send(request, &opts.dry_run()))
        }

        pub fn preview_patch(
            &self,
            path: &Path,
            format: Option<&str>,
            input: &InputOptions,
        ) -> Result<()> {
            let result = self.rt.block_on(async {
                tokio::select! {
                    biased;
                    Ok(()) = tokio::signal::ctrl_c() => {
                        Err(anyhow::Error::new(sparkles_client::Error::Cancelled))
                    }
                    result = async {
                        let (request, options, _staged) = self.patch_request(path, format, input).await?;
                        Ok::<_, anyhow::Error>(
                            self.ds.load_with(request, &options.dry_run()).await,
                        )
                    } => result,
                }
            })?;
            self.report_preview("patch", result)
        }

        /// Print a preview as `load --loc --dry-run` does, and fail for a refused one.
        fn report_preview(
            &self,
            command: &str,
            result: sparkles_client::Result<Receipt>,
        ) -> Result<()> {
            let (mut doc, refused) = match result {
                Ok(r) => (r.body, false),
                Err(sparkles_client::Error::Status(status)) if status.body["dryRun"] == true => {
                    check_refusal(&status, self.ds.name()).with_context(|| self.target.clone())?;
                    (status.body, true)
                }
                Err(error) => {
                    return Err(anyhow::Error::new(error).context(self.target.clone()));
                }
            };
            let outcome = doc["outcome"].as_str().unwrap_or_default().to_owned();
            report::envelope(&mut doc, command, "preview");
            println!("{doc}");
            ensure!(!refused, "preview outcome: {outcome}");
            Ok(())
        }

        pub fn patches(
            &self,
            paths: &[PathBuf],
            format: Option<&str>,
            input: &InputOptions,
        ) -> Result<()> {
            let mut committed = 0;
            let batch = paths.len() > 1 && self.report.as_deref() == Some("json");
            let mut receipts = Vec::new();
            let mut previous = None;
            // Keep one listener registered between requests, including while
            // the next input is waiting for its first bytes or being decoded.
            let interrupt = tokio::signal::ctrl_c();
            tokio::pin!(interrupt);
            for path in paths {
                let result = (|| -> Result<()> {
                    let r = self.rt.block_on(async {
                        tokio::select! {
                            biased;
                            signal = &mut interrupt => {
                                signal?;
                                Err(anyhow::Error::new(sparkles_client::Error::Cancelled)
                                    .context(format!("{} · {} · check the server before retrying", self.target, path.display())))
                            }
                            result = self.patch(path, format, input) => result,
                        }
                    })?;
                    if let Some(last) = &previous {
                        check_after(&r, last)?;
                    }
                    committed += usize::from(r.committed == Some(true));
                    if batch {
                        receipts.push(r.body.clone());
                    } else {
                        self.receipt("patch", &r)?;
                    }
                    let outcome = if r.body["aborted"] == true {
                        "aborted · head"
                    } else if r.committed == Some(true) {
                        "commit"
                    } else {
                        "no change · head"
                    };
                    let prefix = if paths.len() > 1 {
                        format!("{}: ", path.display())
                    } else {
                        String::new()
                    };
                    progress_note!(
                        "{prefix}{} · inserted {} · deleted {} · {outcome} {}",
                        self.target,
                        r.body["inserted"],
                        r.body["deleted"],
                        r.commit_seq.unwrap()
                    );
                    previous = Some(r);
                    Ok(())
                })();
                if let Err(e) = result {
                    if committed > 0 {
                        if batch {
                            report::patch_batch(&self.target, &receipts, true)?;
                        }
                        return Err(e.context(report::Partial(format!(
                            "partial patch application after {committed} commit(s)"
                        ))));
                    }
                    return Err(e);
                }
            }
            if batch {
                report::patch_batch(&self.target, &receipts, false)?;
            }
            Ok(())
        }

        async fn patch(
            &self,
            path: &Path,
            format: Option<&str>,
            input: &InputOptions,
        ) -> Result<Receipt> {
            let (request, options, _staged) = self.patch_request(path, format, input).await?;
            self.ds.load_with(request, &options).await.map_err(|error| {
                let hint = match &error {
                    sparkles_client::Error::Config(_) | sparkles_client::Error::Io { .. } => "",
                    _ => " · check the server before retrying",
                };
                anyhow::Error::new(error).context(format!(
                    "{} · {}{hint}",
                    self.target,
                    path.display()
                ))
            })
        }

        /// The request that sends a patch, with the decoded file it reads, which must
        /// live until the request ends.
        async fn patch_request(
            &self,
            path: &Path,
            format: Option<&str>,
            input: &InputOptions,
        ) -> Result<(Load, UploadOptions, Option<tempfile::TempPath>)> {
            let form = if super::super::patch::binary(path, format) {
                PatchFormat::Binary
            } else {
                PatchFormat::Text
            };
            let stdin = path.as_os_str() == "-";
            let mut options = self.opts.clone();
            if stdin {
                options = input.stdin_options(options);
            }
            let source = path.to_owned();
            let (codec, head, reader) = tokio::task::spawn_blocking(move || -> Result<_> {
                let mut reader: Box<dyn Read + Send> = if stdin {
                    Box::new(std::io::stdin())
                } else {
                    super::super::csv::check_input(&source)?;
                    Box::new(File::open(&source)?)
                };
                let (codec, head) = codec(&mut reader, &source, None)?;
                Ok((codec, head, reader))
            })
            .await??;
            let mut staged = None;
            let body = if codec != Codec::None {
                // Keep the path in the cancellable future. A blocking read
                // can outlive it, but the temporary file must be unlinked.
                let (file, name) = tempfile::NamedTempFile::new()?.into_parts();
                let limit = input.max_stage_bytes;
                tokio::task::spawn_blocking(move || {
                    let decoded = codec.reader(head.as_slice().chain(reader), None)?;
                    copy_limited(decoded, file, limit)
                })
                .await??;
                PatchBody::file(&*staged.insert(name), form)
            } else if stdin {
                PatchBody::reader(stdin_bytes(head), form)
            } else {
                PatchBody::file(path, form)
            };
            Ok((Load::Patch(body), options, staged))
        }
    }

    impl InputOptions {
        fn stdin_options(&self, opts: UploadOptions) -> UploadOptions {
            if self.replay_stdin {
                opts.stage_for_replay(self.max_stage_bytes)
            } else {
                opts.no_retry()
            }
        }
    }

    fn stdin_bytes(head: Vec<u8>) -> impl tokio::io::AsyncRead {
        tokio::io::AsyncReadExt::chain(std::io::Cursor::new(head), tokio::io::stdin())
    }

    /// The files as one atomic upload.
    fn multipart(sources: &[Source]) -> Result<Load> {
        Ok(Load::Multipart(
            sources.iter().map(part).collect::<Result<_>>()?,
        ))
    }

    /// A refused preview arrives as an error status. Accept it as a report only when the
    /// status, the headers, the outcome and the target agree.
    fn check_refusal(refusal: &sparkles_client::StatusError, target: &str) -> Result<()> {
        let doc = &refusal.body;
        let expected = match doc["outcome"].as_str() {
            Some("precondition-failed") => 412,
            Some("rejected") => 422,
            Some("storage-refused") => 507,
            _ => bail!("invalid preview outcome"),
        };
        let (dataset, branch) = target.split_once('@').unwrap_or((target, "main"));
        ensure!(
            refusal.status == expected
                && refusal.preview_outcome.as_deref() == doc["outcome"].as_str()
                && doc["committed"] == false
                && doc["head"].is_u64()
                && doc["error"].is_string()
                && (doc["dataset"] == dataset || doc["dataset"] == target)
                && doc.get("branch").is_none_or(|name| name == branch),
            "invalid preview summary"
        );
        Ok(())
    }

    fn part(s: &Source) -> Result<UploadPart> {
        let codec = s.codec()?;
        let original = if s.name == "<stdin>" {
            "stdin"
        } else {
            Path::new(&s.name)
                .file_name()
                .and_then(|s| s.to_str())
                .context("invalid upload filename")?
        };
        let name = if RdfSyntax::from_path(original.as_ref()) == Some(s.format) {
            format!("{}{}", Codec::strip_extension(original), codec.extension())
        } else {
            let ext = match s.format {
                RdfSyntax::Rdf(f) => f.file_extension(),
                RdfSyntax::Jena(f) => f.file_extension(),
                RdfSyntax::OwlFunctional => "ofn",
            };
            format!("input.{ext}{}", codec.extension())
        };
        Ok(UploadPart::document(name, original, document(s, path(s)?))?)
    }

    fn single(s: &Source, stage: &mut Staging) -> Result<RdfBody> {
        let (body, codec) = if matches!(s.data, SourceData::Reader(_)) {
            let (codec, head) = codec(&mut std::io::stdin().lock(), Path::new("-"), s.compression)?;
            if codec != Codec::None && codec.content_encoding().is_none() {
                let reader = codec.reader(head.as_slice().chain(std::io::stdin().lock()), None)?;
                return Ok(document(s, &stage.copy(reader)?));
            }
            (
                RdfBody::reader_with_media_type(
                    stdin_bytes(head),
                    s.format.media_type(),
                    s.format.supports_datasets(),
                ),
                codec,
            )
        } else {
            let path = path(s)?;
            let codec = s.codec()?;
            let file = File::open(path).with_context(|| s.name.clone())?;
            if codec != Codec::None && codec.content_encoding().is_none() {
                return Ok(document(s, &stage.copy(codec.reader(file, None)?)?));
            }
            (document(s, path), codec)
        };
        Ok(match codec.content_encoding() {
            Some(coding) => body.content_encoding(coding)?,
            None => body,
        })
    }

    fn path(s: &Source) -> Result<&Path> {
        let SourceData::File(p) = &s.data else {
            bail!("expected a file or staged stdin")
        };
        Ok(p)
    }

    fn document(s: &Source, path: &Path) -> RdfBody {
        RdfBody::file_with_media_type(path, s.format.media_type(), s.format.supports_datasets())
    }

    fn check_after(r: &Receipt, last: &Receipt) -> Result<()> {
        ensure!(
            r.dataset_id == last.dataset_id && r.branch_id == last.branch_id,
            "receipt unknown, dataset or branch identity changed"
        );
        ensure!(
            r.commit_seq > last.commit_seq
                || (r.committed == Some(false) && r.commit_seq == last.commit_seq),
            "receipt unknown, inconsistent commit sequence"
        );
        Ok(())
    }
}
