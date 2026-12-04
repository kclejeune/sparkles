//! Sparkles branch history collection, commit message formatting, and mapping path checks.

use super::*;

// ------------------------------------------------------------ history gathering ----

pub(super) struct PlannedCommit {
    pub(super) commit: CommitInfo,
    pub(super) branch: Option<String>,
    pub(super) branch_id: Uuid,
    pub(super) merged_from: Option<NamedCommitRef>,
    pub(super) replayed_from: Option<NamedCommitRef>,
    pub(super) message: Option<String>,
    pub(super) digest_hex: Option<String>,
    pub(super) author: Option<String>,
}

pub(super) struct BranchHistory {
    pub(super) dataset_id: Uuid,
    pub(super) branch_id: Uuid,
    pub(super) prefixes: BTreeMap<String, String>,
    pub(super) commits: Vec<PlannedCommit>,
    pub(super) dropped_empty_root: Option<PlannedCommit>,
}

pub(super) fn collect_branch_history(
    owner_store: &Store,
    pinned_store: &PinnedBranchStore<'_>,
    target_branch: &str,
    options: &GitExportOptions,
) -> GitResult<BranchHistory> {
    if let (Some(from), Some(to)) = (options.from_seq, options.to_seq)
        && from > to
    {
        return Err(GitError::HistoryUnavailable(format!(
            "invalid commit range: from_seq ({from}) is greater than to_seq ({to})"
        )));
    }

    let dataset_id = owner_store.owner_dataset_id();
    let target_store = pinned_store.as_store();
    let branch_id = target_store.branch_id();
    let head_seq = target_store.head_commit().seq;
    let prefixes = target_store.prefixes();

    let raw_commits =
        match owner_store.branch_commits_pinned(target_store, CommitRange::Latest, usize::MAX) {
            Ok(mut list) => {
                list.reverse();
                list
            }
            Err(e) if target_branch == MAIN && branch_id == owner_store.branch_id() => {
                // Fallback for stores where branch operations are unsupported.
                let mut page = owner_store.commits(CommitRange::Latest, usize::MAX).commits;
                page.reverse();
                let _ = e;
                page.into_iter()
                    .map(|c| BranchCommit {
                        annotation: owner_store.annotation(c.seq),
                        commit: c,
                        branch: Some(MAIN.to_string()),
                        branch_id,
                        merged_from: None,
                        replayed_from: None,
                    })
                    .collect()
            }
            Err(e) => return Err(GitError::Store(e)),
        };

    if let Some(from) = options.from_seq
        && from > head_seq
    {
        return Err(GitError::HistoryUnavailable(format!(
            "requested from_seq ({from}) exceeds branch {target_branch:?} head ({head_seq})"
        )));
    }
    if let Some(to) = options.to_seq
        && to > head_seq
    {
        return Err(GitError::HistoryUnavailable(format!(
            "requested to_seq ({to}) exceeds branch {target_branch:?} head ({head_seq})"
        )));
    }

    let mut planned: Vec<PlannedCommit> = raw_commits
        .into_iter()
        .map(|bc| {
            let message = bc
                .annotation
                .as_ref()
                .and_then(|a| a.message.as_ref().map(|m| m.to_string()));
            let digest_hex = bc.annotation.as_ref().and_then(|a| a.digest_hex());
            PlannedCommit {
                commit: bc.commit,
                branch: bc.branch,
                branch_id: bc.branch_id,
                merged_from: bc.merged_from,
                replayed_from: bc.replayed_from,
                message,
                digest_hex,
                author: None,
            }
        })
        .collect();

    // Apply optional from_seq / to_seq bounds and validate that explicitly requested
    // endpoints were not silently dropped by catalog retention.
    if let Some(from) = options.from_seq {
        planned.retain(|p| p.commit.seq >= from);
        if planned.first().is_none_or(|p| p.commit.seq != from) {
            return Err(GitError::HistoryUnavailable(format!(
                "requested from_seq ({from}) on branch {target_branch:?} is outside retained \
                 commit metadata"
            )));
        }
    }
    if let Some(to) = options.to_seq {
        planned.retain(|p| p.commit.seq <= to);
        if planned.last().is_none_or(|p| p.commit.seq != to) {
            return Err(GitError::HistoryUnavailable(format!(
                "requested to_seq ({to}) on branch {target_branch:?} is outside retained \
                 commit metadata"
            )));
        }
    }

    // In per-commit mode, ensure the selected range has no missing catalog gaps.
    if options.mode == GitExportMode::Commits {
        for pair in planned.windows(2) {
            if pair[1].commit.seq != pair[0].commit.seq.saturating_add(1) {
                return Err(GitError::HistoryUnavailable(format!(
                    "commit {} on branch {target_branch:?} is missing from retained catalog \
                     metadata",
                    pair[0].commit.seq + 1
                )));
            }
        }
    }

    // Skip an unannotated empty root `Create` commit 0 when later commits exist, unless
    // explicitly requested via `include_empty_root` or `from_seq == Some(0)`. Keep a copy
    // so continuation can preserve commit 0 if an earlier export already mapped it.
    let dropped_empty_root = if !options.include_empty_root
        && options.from_seq != Some(0)
        && planned.len() > 1
        && planned[0].commit.seq == 0
        && planned[0].commit.kind == CommitKind::Create
        && planned[0].commit.quads == 0
        && planned[0].message.is_none()
    {
        Some(planned.remove(0))
    } else {
        None
    };

    Ok(BranchHistory {
        dataset_id,
        branch_id,
        prefixes,
        commits: planned,
        dropped_empty_root,
    })
}

/// Populate `(author, message)` from each owning branch store's change log for ONLY the
/// commits about to be exported. Flushes pending change-log records automatically, resolves
/// retired ancestor branches by UUID, and returns a typed error on corrupt or unreadable
/// change-log segments instead of silently substituting default authors.
pub(super) fn populate_changelog_metadata(
    store: &Store,
    commits: &mut [PlannedCommit],
) -> GitResult<()> {
    let mut seqs_by_branch: HashMap<Uuid, Vec<u64>> = HashMap::new();
    for item in commits.iter() {
        if item.commit.seq > 0 {
            seqs_by_branch
                .entry(item.branch_id)
                .or_default()
                .push(item.commit.seq);
        }
    }

    let mut metas_by_branch: HashMap<Uuid, HashMap<u64, crate::store::CommitChangeMeta>> =
        HashMap::new();
    for (bid, seqs) in seqs_by_branch {
        let map = if bid == store.branch_id() {
            store.commit_change_metas(&seqs)?
        } else {
            store.branch_commit_change_metas(bid, &seqs)?
        };
        metas_by_branch.insert(bid, map);
    }

    for item in commits.iter_mut() {
        if let Some((author, message)) = metas_by_branch
            .get(&item.branch_id)
            .and_then(|m| m.get(&item.commit.seq))
        {
            if item.author.is_none() {
                item.author = author.as_ref().map(|s| s.to_string());
            }
            if item
                .message
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            {
                item.message = message.as_ref().map(|s| s.to_string());
            }
        }
    }
    Ok(())
}

pub(super) fn snapshot_for_commit(
    owner_store: &Store,
    pinned_store: &PinnedBranchStore<'_>,
    target_branch: &str,
    item: &PlannedCommit,
) -> GitResult<Arc<Snapshot>> {
    let seq = item.commit.seq;
    let at = At::Commit(seq);
    let opts = HistoryOptions::default();
    let target = pinned_store.as_store();
    let res = match owner_store.snapshot_at_with_branch(target, &at, &opts) {
        Ok(v) => Ok(v),
        Err(_) if target_branch == MAIN && target.branch_id() == owner_store.branch_id() => {
            owner_store
                .snapshot_at(&at, &opts)
                .map(|(snap, resolved)| (snap, resolved, owner_store.branch_id()))
        }
        Err(e) => Err(e),
    };
    match res {
        Ok((snap, resolved, owner_bid)) => {
            if resolved.commit.seq != seq
                || (owner_bid != item.branch_id && owner_bid != target.branch_id())
            {
                return Err(GitError::HistoryUnavailable(format!(
                    "resolved snapshot ({owner_bid}, {}) does not match planned commit ({}, {seq}) \
                     on branch {target_branch:?}",
                    resolved.commit.seq, item.branch_id
                )));
            }
            Ok(snap)
        }
        Err(crate::Error::HistoryGone(gone)) => Err(GitError::HistoryUnavailable(format!(
            "commit {seq} on branch {target_branch:?} is no longer retained ({gone}); \
             use GitExportMode::Squash or widen history retention"
        ))),
        Err(crate::Error::HistoryUnsupported(msg)) => Err(GitError::HistoryUnavailable(format!(
            "commit {seq} on branch {target_branch:?} cannot be reconstructed ({msg}); \
             use GitExportMode::Squash or a persistent dataset with history retention"
        ))),
        Err(e) => Err(GitError::Store(e)),
    }
}

// ------------------------------------------------------------ message & author -----

pub(super) struct CommitMessageInput<'a> {
    pub(super) dataset_id: Uuid,
    pub(super) target_branch: &'a str,
    pub(super) branch_id: Uuid,
    pub(super) item: &'a PlannedCommit,
    pub(super) mode: GitExportMode,
    pub(super) squash_message: Option<&'a str>,
    pub(super) squashed_from: Option<u64>,
    pub(super) extra_trailers: &'a [(String, String)],
}

pub(super) fn build_commit_message(input: CommitMessageInput<'_>) -> String {
    let CommitMessageInput {
        dataset_id,
        target_branch,
        branch_id,
        item,
        mode,
        squash_message,
        squashed_from,
        extra_trailers,
    } = input;
    let clean_msg = |raw: Option<&str>| -> Option<String> {
        raw.map(|s| s.replace('\0', ""))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let subject = match mode {
        GitExportMode::Squash => clean_msg(squash_message)
            .or_else(|| clean_msg(item.message.as_deref()))
            .unwrap_or_else(|| {
                format!(
                    "Sparkles export of {} at commit {}",
                    target_branch, item.commit.seq
                )
            }),
        GitExportMode::Commits => clean_msg(item.message.as_deref()).unwrap_or_else(|| {
            format!(
                "Sparkles commit {} ({})",
                item.commit.seq,
                item.commit.kind.name()
            )
        }),
    };

    let mut trailers: Vec<(String, String)> = vec![
        ("Sparkles-Dataset-Id".into(), dataset_id.to_string()),
        ("Sparkles-Branch".into(), target_branch.to_string()),
        ("Sparkles-Branch-Id".into(), branch_id.to_string()),
        ("Sparkles-Commit".into(), item.commit.seq.to_string()),
        (
            "Sparkles-Commit-Kind".into(),
            item.commit.kind.name().to_string(),
        ),
        (
            "Sparkles-Timestamp".into(),
            rfc3339_ms(item.commit.timestamp_ms),
        ),
        (
            "Sparkles-Format-Version".into(),
            MANIFEST_FORMAT_VERSION.to_string(),
        ),
        ("Sparkles-Export-Mode".into(), mode.as_str().to_string()),
    ];

    if item.branch_id != branch_id {
        let origin = format_named_commit(&NamedCommitRef {
            branch: item.branch.clone(),
            branch_id: item.branch_id,
            seq: item.commit.seq,
        });
        trailers.push(("Sparkles-Origin-Commit".into(), origin));
    }
    if let Some(digest) = &item.digest_hex {
        trailers.push(("Sparkles-Commit-Digest".into(), digest.clone()));
    }
    if let Some(merged) = &item.merged_from {
        trailers.push(("Sparkles-Merged-From".into(), format_named_commit(merged)));
    }
    if let Some(replayed) = &item.replayed_from {
        trailers.push((
            "Sparkles-Replayed-From".into(),
            format_named_commit(replayed),
        ));
    }
    if let Some(from) = squashed_from {
        trailers.push(("Sparkles-Squashed-From".into(), from.to_string()));
    }
    if let Some(raw_author) = &item.author {
        let clean = raw_author.replace(['\r', '\n', '\0'], " ");
        if !clean.trim().is_empty() {
            trailers.push(("Sparkles-Author".into(), clean.trim().to_string()));
        }
    }
    for (k, v) in extra_trailers {
        trailers.push((k.clone(), v.clone()));
    }

    let mut out = String::new();
    out.push_str(subject.trim_end());
    out.push_str("\n\n");
    for (k, v) in trailers {
        out.push_str(&k);
        out.push_str(": ");
        out.push_str(&v);
        out.push('\n');
    }
    out
}

pub(super) fn format_named_commit(r: &NamedCommitRef) -> String {
    match &r.branch {
        Some(name) => format!("{name}@{} ({})", r.seq, r.branch_id),
        None => format!("{}@{}", r.branch_id, r.seq),
    }
}

/// Strip characters forbidden by Git's `ident.c` and ensure the resulting string is not
/// reduced to empty by Git's `strbuf_addstr_without_crud` trimming.
pub(super) fn sanitize_git_ident_part(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | '\r' | '\n' | '\0') && !c.is_control())
        .collect();
    let trimmed = cleaned.trim();
    // Git's ident parser strips leading/trailing crud characters: `.`, `,`, `:`, `;`,
    // `<`, `>`, `"`, `\`, `'`, and whitespace. Ensure meaningful content remains.
    let without_crud = trimmed.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '.' | ',' | ':' | ';' | '<' | '>' | '"' | '\\' | '\'')
    });
    if without_crud.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(super) fn resolve_author(
    raw: Option<&str>,
    default_name: &str,
    default_email: &str,
) -> (String, String) {
    let fallback_name = sanitize_git_ident_part(default_name).unwrap_or_else(|| "Sparkles".into());
    let fallback_email =
        sanitize_git_ident_part(default_email).unwrap_or_else(|| "sparkles@localhost".into());

    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (fallback_name, fallback_email);
    };
    let clean = raw.replace(['\r', '\n', '\0'], " ");

    // `Display Name <email@example.com>`
    if let (Some(lt), Some(gt)) = (clean.find('<'), clean.rfind('>'))
        && lt < gt
    {
        let raw_name = clean[..lt].trim();
        let raw_email = clean[lt + 1..gt].trim();
        if let Some(email) = sanitize_git_ident_part(raw_email) {
            let name = sanitize_git_ident_part(raw_name).unwrap_or_else(|| email.clone());
            return (name, email);
        }
    }

    let Some(sanitized) = sanitize_git_ident_part(&clean) else {
        return (fallback_name, fallback_email);
    };

    // Bare email address
    if sanitized.contains('@') && !sanitized.contains(' ') {
        return (sanitized.clone(), sanitized);
    }

    // Plain principal/username
    let local: String = sanitized
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    let local = local.trim_matches('.');
    let email = if local.is_empty() {
        fallback_email
    } else {
        format!("{local}@sparkles.local")
    };
    (sanitized, email)
}

pub(super) fn validate_extra_trailers(trailers: &[(String, String)]) -> GitResult<()> {
    for (k, v) in trailers {
        if k.is_empty()
            || k.starts_with('-')
            || k.ends_with('-')
            || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(GitError::InvalidMapping(format!(
                "invalid trailer key {k:?}: expected ASCII letters, digits, and interior '-'"
            )));
        }
        if k.to_ascii_lowercase().starts_with("sparkles-") {
            return Err(GitError::InvalidMapping(format!(
                "trailer key {k:?} uses reserved prefix Sparkles-"
            )));
        }
        if v.contains('\n') || v.contains('\r') || v.contains('\0') {
            return Err(GitError::InvalidMapping(format!(
                "invalid trailer value for {k:?}: newlines and NUL are not allowed"
            )));
        }
    }
    Ok(())
}

/// Validate a Git branch name against `git-check-ref-format --branch` rules.
pub(super) fn validate_git_branch_name(name: &str) -> GitResult<()> {
    let invalid = || GitError::UnsafePath {
        path: name.to_string(),
        reason: "invalid git branch name".into(),
    };
    if name.is_empty()
        || name == "@"
        || name == "HEAD"
        || name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
    {
        return Err(invalid());
    }
    for segment in name.split('/') {
        if segment.is_empty()
            || segment.starts_with('.')
            || segment.ends_with('.')
            || segment.ends_with(".lock")
        {
            return Err(invalid());
        }
    }
    Ok(())
}

/// Resolve a mapping path read-only (WITHOUT creating any missing parent
/// directories), rejecting symlinks on existing ancestors or the destination file, and
/// returning one canonical absolute destination path for overlap checks, journals, and
/// persistence, together with its deepest existing parent directory.
pub(super) fn resolve_mapping_path_readonly(path: &Path) -> GitResult<(PathBuf, PathBuf)> {
    let parent = effective_parent(path)?;
    let label = path.display().to_string();
    verify_no_symlink_components(&parent, &label)?;
    let file_name = path.file_name().ok_or_else(|| GitError::UnsafePath {
        path: label.clone(),
        reason: "mapping path must name a file".into(),
    })?;

    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut probe = parent;
    let existing_base = loop {
        match fs::symlink_metadata(&probe) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(GitError::UnsafePath {
                        path: label,
                        reason: format!(
                            "mapping ancestor {} must not be a symlink",
                            probe.display()
                        ),
                    });
                }
                if !meta.file_type().is_dir() {
                    return Err(GitError::UnsafePath {
                        path: label,
                        reason: format!("mapping ancestor {} is not a directory", probe.display()),
                    });
                }
                break probe;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let Some(name) = probe.file_name() else {
                    return Err(GitError::io(&probe, e));
                };
                missing.push(name.to_os_string());
                match probe.parent() {
                    Some(p) if !p.as_os_str().is_empty() => probe = p.to_path_buf(),
                    _ => {
                        let dot = PathBuf::from(".");
                        verify_existing_dir_no_symlink(&dot, ".")?;
                        break dot;
                    }
                }
            }
            Err(e) => return Err(GitError::io(&probe, e)),
        }
    };

    let sync_base =
        fs::canonicalize(&existing_base).map_err(|e| GitError::io(&existing_base, e))?;
    let mut canon_parent = sync_base.clone();
    let parent_existed = missing.is_empty();
    for seg in missing.into_iter().rev() {
        canon_parent.push(seg);
    }
    let resolved = canon_parent.join(file_name);
    if parent_existed {
        check_dest_file_not_symlink(&resolved)?;
    }
    Ok((resolved, sync_base))
}

/// Refuse any mapping destination that aliases internal Git/pending metadata or published
/// canonical tree directories (`.sparkles-git/`, `graphs/`). Custom `--mapping` paths are
/// never permitted anywhere inside `.git/`.
pub(super) fn validate_mapping_destination_no_overlap(
    mapping_path: &Path,
    canon_repo: &Path,
    git_dir: &Path,
    pending_path: &Path,
    is_custom_mapping: bool,
) -> GitResult<()> {
    let sparkles_dir = git_dir.join(DEFAULT_SPARKLES_GIT_SUBDIR);
    let pending_dir = sparkles_dir.join(DEFAULT_PENDING_SUBDIR);
    let staging_dir = sparkles_dir.join(DEFAULT_STAGING_SUBDIR);
    let lock_path = sparkles_dir.join("export.lock");
    let forbidden_reason = if is_custom_mapping
        && (mapping_path == git_dir || mapping_path.starts_with(git_dir))
    {
        Some("custom mapping path must not lie inside internal Git metadata directory (.git/)")
    } else if mapping_path == pending_path || mapping_path.starts_with(&pending_dir) {
        Some("mapping path must not alias Sparkles pending publication directory")
    } else if mapping_path.starts_with(&staging_dir) {
        Some("mapping path must not alias Sparkles staging directory")
    } else if mapping_path == lock_path {
        Some("mapping path must not alias Sparkles export lock")
    } else if mapping_path == git_dir.join("index")
        || mapping_path == git_dir.join("index.lock")
        || mapping_path == git_dir.join("HEAD")
        || mapping_path == git_dir.join("HEAD.lock")
        || mapping_path.starts_with(git_dir.join("refs"))
        || mapping_path.starts_with(git_dir.join("objects"))
    {
        Some("mapping path must not alias internal Git repository metadata")
    } else if mapping_path.starts_with(canon_repo.join(METADATA_DIR))
        || mapping_path.starts_with(canon_repo.join(GRAPHS_DIR))
    {
        Some(
            "mapping path must not lie inside published canonical tree paths (.sparkles-git/ or graphs/)",
        )
    } else {
        None
    };
    if let Some(reason) = forbidden_reason {
        return Err(GitError::UnsafePath {
            path: mapping_path.display().to_string(),
            reason: reason.into(),
        });
    }
    Ok(())
}

/// Verify that `mapping_path` does not alias any tracked path in `tracked_paths`.
pub(super) fn ensure_mapping_not_tracked(
    mapping_path: &Path,
    canon_repo: &Path,
    tracked_paths: &HashSet<String>,
) -> GitResult<()> {
    for rel in tracked_paths {
        if mapping_path == canon_repo.join(rel) {
            return Err(GitError::UnsafePath {
                path: mapping_path.display().to_string(),
                reason: format!("mapping path must not alias repository tracked path {rel:?}"),
            });
        }
    }
    Ok(())
}
