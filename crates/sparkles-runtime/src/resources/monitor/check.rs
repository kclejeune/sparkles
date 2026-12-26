//! One check of a source: what upstream serves, compared with the catalog by digest.
use super::super::grants::View;
use super::super::load::{self, Failed, Seen};
use super::super::{Distribution, MAX_FILE_BYTES, Pin, message, valid_version};
use super::*;
use crate::resources::task::Progress;
use std::result::Result;

/// The most files that one check reads.
const MAX_FILES: usize = 32;

/// The answer of a check.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Report {
    resource: String,
    #[serde(flatten)]
    checked: Checked,
    /// The bytes that this check fetched.
    received_bytes: u64,
    /// The version that a schedule added.
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    proposal: Option<Proposal>,
}

/// What a check learned, before it is stored.
struct Found {
    files: BTreeMap<String, Known>,
    document: Option<Document>,
    verdict: Verdict,
    proposal: Option<Proposal>,
}

/// Refuse a check that the origin asked to delay.
pub(super) fn ready(s: &Source) -> ApiResult<()> {
    match parsed(s.retry_at.as_ref()) {
        Some(at) if at > Utc::now() => Err(err_code(
            StatusCode::TOO_MANY_REQUESTS,
            "source-retry-later",
            format!("the origin accepts no request before {}", text(at)),
        )),
        _ => Ok(()),
    }
}

/// End a check when the server stops.
fn stoppable(st: &Arc<AppState>, opts: &WriteOptions) -> WriteOptions {
    let state = Arc::downgrade(st);
    let stop = sparkles::task::Cancellation::from_check(move || {
        state.upgrade().is_none_or(|st| {
            st.phase() == crate::obs::Phase::Draining
                || st.resources.stop.load(std::sync::atomic::Ordering::Relaxed)
        })
    });
    WriteOptions {
        cancellation: Some(stop),
        ..opts.clone()
    }
}

/// A check that a caller asked for. It proposes and never adds a version.
pub(super) fn requested(
    st: &Arc<AppState>,
    p: &Principal,
    id: &str,
    opts: &WriteOptions,
    progress: &Progress,
) -> ApiResult<Report> {
    let opts = &stoppable(st, opts);
    let view = st.resources.grants.view(p);
    view.changes(id)?;
    let _turn = st.resources.monitor.begin(id, opts)?;
    run(st, &view, id, None, opts, progress)
}

/// A check that is due. It needs the grants that the schedule's creator has now.
pub(super) fn scheduled(st: &Arc<AppState>, id: &str, _turn: Turn) {
    let monitor = &st.resources.monitor;
    let Ok(r) = resource(st, id) else {
        // an unreadable catalog keeps the state
        if st.resources.read().is_ok() {
            monitor.forget(id);
        }
        return;
    };
    let creator = match monitor.read(&r) {
        Ok(s) => s.schedule.and_then(|s| s.creator),
        Err(_) => return,
    };
    let principal = creator
        .as_ref()
        .and_then(|o| crate::watches::follow::owner_principal(st, o));
    let view = principal.as_ref().map(|p| st.resources.grants.view(p));
    let (Some(p), Some(view)) = (principal, view.filter(|v| v.writes(id))) else {
        let skipped = monitor.update(&r, |s| {
            let now = Utc::now();
            s.checked = Some(Checked {
                at: text(now),
                result: Verdict::Skipped,
                message: Some("the creator of the schedule may not change the resource".into()),
            });
            s.succeed(now);
        });
        if let Err(e) = skipped {
            tracing::warn!(target: "sparkles::resources", error = %message(&e), "cannot record a source check");
        }
        return;
    };
    let opts = stoppable(st, &WriteOptions::default());
    let by = p.id();
    match run(st, &view, id, Some(&by), &opts, &Progress::default()) {
        Ok(report) => {
            tracing::info!(target: "sparkles::resources", resource = id, result = ?report.checked.result, "checked a source");
        }
        Err(e) => {
            tracing::warn!(target: "sparkles::resources", resource = id, reason = %e.1, "a scheduled source check failed");
        }
    }
}

/// Check `id` and record the result. `promoter` names the creator of a schedule, which
/// may add the version it finds.
fn run(
    st: &Arc<AppState>,
    view: &View,
    id: &str,
    promoter: Option<&str>,
    opts: &WriteOptions,
    progress: &Progress,
) -> ApiResult<Report> {
    crate::resources::http::writable(st)?;
    let monitor = &st.resources.monitor;
    let r = resource(st, id)?;
    let before = monitor.read(&r).map_err(api)?;
    ready(&before)?;
    let mut spent = before.spent.clone();
    let start = *spent.today(Utc::now());
    let result = upstream(st, view, &r, &before, &mut spent, opts, progress);
    let received_bytes = spent.bytes.saturating_sub(start);
    let now = Utc::now();
    let mut found = match result {
        Ok(found) => found,
        Err(failed) => {
            // a cancelled request says nothing about the origin
            if opts.check().is_ok() {
                let text = failed.error.1["error"]
                    .as_str()
                    .unwrap_or("the check failed")
                    .to_owned();
                monitor
                    .update(&r, |s| {
                        s.spent = spent;
                        s.fail(now, text, failed.retry_after);
                    })
                    .map_err(api)?;
            }
            return Err(failed.error);
        }
    };
    let mut version = None;
    if let (Some(by), Some(proposal)) = (promoter, found.proposal.as_mut())
        && before.plan().promote
    {
        match promote(st, view, id, proposal, by) {
            Ok(()) => {
                version = Some(proposal.version.version.clone());
                found.verdict = Verdict::Promoted;
                found.proposal = None;
            }
            Err(reason) => proposal.blocked = Some(reason),
        }
    }
    let checked = Checked {
        at: text(now),
        result: found.verdict,
        message: None,
    };
    let after = monitor
        .update(&r, |s| {
            s.files = found.files;
            s.document = found.document;
            s.proposal = found.proposal;
            s.checked = Some(checked.clone());
            s.spent = spent;
            s.succeed(now);
        })
        .map_err(api)?;
    Ok(Report {
        resource: id.to_owned(),
        checked,
        received_bytes,
        version,
        proposal: after.proposal,
    })
}

/// Add a proposal to the catalog, or say why it waits for a person.
fn promote(
    st: &AppState,
    view: &View,
    id: &str,
    proposal: &Proposal,
    by: &str,
) -> Result<(), String> {
    let insecure = proposal
        .hops
        .values()
        .flatten()
        .any(|hop| hop.starts_with("http://"));
    if insecure
        && !st
            .source_store
            .source_insecure_promotion
            .iter()
            .any(|x| x == id)
    {
        return Err("the file was reached without HTTPS".into());
    }
    st.resources
        .acting(view.clone())
        .add_version(id, proposal.version.clone(), by)
        .map_err(|e| message(&e))?;
    tracing::info!(
        target: "sparkles::audit",
        event = "resource_version_add",
        resource = id,
        principal = by
    );
    Ok(())
}

fn refused(detail: impl Into<String>) -> Failed {
    err_code(
        StatusCode::BAD_GATEWAY,
        "source-fetch-failed",
        detail.into(),
    )
    .into()
}

/// The entry of a registry document with the greatest version.
fn entry(watch: &Watch, kind: harvest::Kind, document: String) -> ApiResult<harvest::Candidate> {
    let preview = harvest::preview(harvest::Request { kind, document })?;
    let found = preview
        .candidates
        .into_iter()
        .filter(|c| watch.entry.as_ref().is_none_or(|id| *id == c.id))
        .max_by(|a, b| a.version.cmp(&b.version));
    Ok(found.ok_or_else(|| {
        Error::Conflict(
            "source-entry-missing",
            "the registry document has no such entry".into(),
        )
    })?)
}

/// Whether the version `v` pins every file of `found`.
fn held(v: Option<&VersionInput>, found: &[Distribution]) -> bool {
    v.is_some_and(|v| {
        found
            .iter()
            .all(|f| v.distributions.iter().any(|d| d.sha256 == f.sha256))
    })
}

/// Read what upstream serves. A file is fetched only when its validators changed, and
/// only its digest decides whether it is new.
fn upstream(
    st: &AppState,
    view: &View,
    r: &Resource,
    before: &Source,
    spent: &mut Spent,
    opts: &WriteOptions,
    progress: &Progress,
) -> Result<Found, Failed> {
    let monitor = &st.resources.monitor;
    let limited = r.restricted();
    if limited && !r.accepted() {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "license-unaccepted",
            format!("restricted terms need acceptance for {}", r.id),
        )
        .into());
    }
    let current = r.current().map(|v| &v.input);
    let (mut document, mut name) = (None, None);
    let targets: Vec<Distribution> = match before.plan().watch {
        Some(watch) => match watch.kind {
            Some(kind) => {
                let known = before.document.as_ref().filter(|d| d.url == watch.url);
                let _host = monitor.host(load::host(&watch.url), opts)?;
                let read = load::read_document(
                    st,
                    &watch.url,
                    known.map(|d| &d.validators),
                    MAX_FILE_BYTES,
                    opts,
                )?;
                let entry = match (read, known) {
                    (None, Some(known)) => known.clone(),
                    (None, None) => return Err(refused("unexpected answer without a body")),
                    (Some((validators, text)), _) => {
                        let found = entry(&watch, kind, text)?;
                        Document {
                            url: watch.url.clone(),
                            validators,
                            version: found.version,
                            distributions: found.distributions,
                        }
                    }
                };
                name = entry.version.clone();
                let targets = entry.distributions.clone();
                document = Some(entry);
                // the document comes from elsewhere, so it names public files only
                let files = VersionInput {
                    distributions: targets,
                    ..Default::default()
                };
                for d in &files.distributions {
                    if !matches!(load::Location::parse(&d.url)?, load::Location::Http) {
                        return Err(refused(
                            "the registry entry names a file that is not public",
                        ));
                    }
                }
                view.registers(Some(&st.data_dir), &files)?;
                files.distributions
            }
            None => vec![Distribution {
                url: watch.url,
                media_type: current
                    .and_then(|v| v.distributions.first())
                    .and_then(|d| d.media_type.clone()),
                byte_size: None,
                sha256: None,
            }],
        },
        None => current
            .into_iter()
            .flat_map(|v| &v.distributions)
            .map(|d| Distribution {
                sha256: None,
                byte_size: None,
                ..d.clone()
            })
            .collect(),
    };
    if targets.is_empty() {
        return Err(Error::Conflict(
            "source-not-checkable",
            format!("{} names no upstream file to check", r.id),
        )
        .into());
    }
    if targets.len() > MAX_FILES {
        return Err(Error::Limit(format!(
            "a check reads at most {MAX_FILES} files, and {} names {}",
            r.id,
            targets.len()
        ))
        .into());
    }

    let pin = Pin {
        resource: r.id.clone(),
        version: current.map(|v| v.version.clone()).unwrap_or_default(),
    };
    let mut files = BTreeMap::new();
    let mut found = Vec::with_capacity(targets.len());
    let mut changed = false;
    let count = targets.len();
    for (i, d) in targets.into_iter().enumerate() {
        opts.check()?;
        progress.source(&pin, i + 1, count, None);
        let _host = monitor.host(load::host(&d.url), opts)?;
        let known = before.files.get(&d.url);
        let seen = load::probe(st, &d.url, limited, known.map(|k| &k.validators), opts)?;
        let file = match (seen, known) {
            (Seen::Unchanged, Some(known)) => known.clone(),
            (Seen::Unchanged, None) => return Err(refused("unexpected answer without a body")),
            (Seen::Changed(validators), _) => {
                changed = true;
                let today = spent.today(Utc::now());
                let left = st.source_store.source_check_bytes.saturating_sub(*today);
                if left == 0 || validators.byte_size.is_some_and(|n| n > left) {
                    return Err(err_code(
                        StatusCode::TOO_MANY_REQUESTS,
                        "source-check-budget",
                        "the source's checks have used their bytes for today",
                    )
                    .into());
                }
                let new = load::fetch_new(st, &d.url, limited, &validators, left, opts, progress)?;
                *today += new.byte_size;
                Known {
                    validators,
                    sha256: new.sha256,
                    byte_size: new.byte_size,
                    hops: new.hops,
                }
            }
        };
        if d.sha256
            .as_ref()
            .is_some_and(|sha256| !sha256.eq_ignore_ascii_case(&file.sha256))
        {
            return Err(refused(
                "a file did not match the checksum of its registry entry",
            ));
        }
        found.push(Distribution {
            byte_size: Some(file.byte_size),
            sha256: Some(file.sha256.clone()),
            ..d
        });
        files.insert(found[i].url.clone(), file);
    }

    let known = digests(r);
    let fresh = found
        .iter()
        .find_map(|d| d.sha256.clone().filter(|s| !known.contains(s.as_str())));
    let pending = before.proposal.clone().filter(|p| !p.adopted(r));
    let (verdict, proposal) = match fresh {
        None if held(current, &found) => (Verdict::Unchanged, None),
        None => (Verdict::Known, None),
        Some(_)
            if pending
                .as_ref()
                .is_some_and(|p| p.version.distributions == found) =>
        {
            (
                if changed {
                    Verdict::Proposed
                } else {
                    Verdict::Unchanged
                },
                pending,
            )
        }
        Some(digest) => {
            let now = Utc::now();
            let version = name
                .filter(|v| valid_version(v) && r.version(v).is_none())
                .unwrap_or_else(|| format!("auto-{}-{}", now.format("%Y-%m-%d"), &digest[..8]));
            let hops = files
                .iter()
                .map(|(url, k)| (url.clone(), k.hops.clone()))
                .collect();
            let proposal = Proposal {
                at: text(now),
                version: VersionInput {
                    version,
                    distributions: found,
                    ..Default::default()
                },
                hops,
                blocked: None,
            };
            (Verdict::Proposed, Some(proposal))
        }
    };
    Ok(Found {
        files,
        document,
        verdict,
        proposal,
    })
}
