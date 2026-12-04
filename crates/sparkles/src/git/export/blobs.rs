//! Git tree/index parsing, streaming blob inspection, and worktree entry hashing.

use super::*;

pub(super) fn git_symbolic_ref_opt(repo_dir: &Path) -> Option<String> {
    run_git(repo_dir, &["symbolic-ref", "-q", "HEAD"], &[])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(super) fn git_core_filemode(repo_dir: &Path) -> bool {
    #[cfg(not(unix))]
    {
        let _ = repo_dir;
        false
    }
    #[cfg(unix)]
    {
        match run_git(
            repo_dir,
            &["config", "--bool", "--get", "core.fileMode"],
            &[],
        ) {
            Ok(v) => v.trim() != "false",
            Err(_) => true,
        }
    }
}

pub(super) fn read_commit_tree_entries(
    clean_repo: &Path,
    commit_sha: Option<&str>,
) -> GitResult<BTreeMap<String, TreeBlobEntry>> {
    let Some(sha) = commit_sha else {
        return Ok(BTreeMap::new());
    };
    let raw = run_git_bytes(clean_repo, &["ls-tree", "-r", "-z", sha], &[])?;
    let mut entries = BTreeMap::new();
    for rec in raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let Some(tab) = rec.iter().position(|&b| b == b'\t') else {
            return Err(GitError::InvalidMapping(
                "malformed git ls-tree output".into(),
            ));
        };
        let header = std::str::from_utf8(&rec[..tab])
            .map_err(|_| GitError::InvalidMapping("non-UTF-8 git ls-tree header".into()))?;
        let rel = std::str::from_utf8(&rec[tab + 1..])
            .map_err(|_| GitError::InvalidMapping("non-UTF-8 path in git tree".into()))?;
        let mut parts = header.split_whitespace();
        let mode = parts
            .next()
            .ok_or_else(|| GitError::InvalidMapping("missing mode in git ls-tree".into()))?;
        let _kind = parts
            .next()
            .ok_or_else(|| GitError::InvalidMapping("missing kind in git ls-tree".into()))?;
        let oid = parts
            .next()
            .ok_or_else(|| GitError::InvalidMapping("missing OID in git ls-tree".into()))?;
        entries.insert(
            rel.to_string(),
            TreeBlobEntry {
                mode: mode.to_string(),
                oid: oid.to_ascii_lowercase(),
            },
        );
    }
    Ok(entries)
}

pub(super) fn read_index_entries(clean_repo: &Path) -> GitResult<BTreeMap<String, TreeBlobEntry>> {
    parse_index_entries(&run_git_bytes(
        clean_repo,
        &["ls-files", "--stage", "-z"],
        &[],
    )?)
}

pub(super) fn parse_index_entries(raw: &[u8]) -> GitResult<BTreeMap<String, TreeBlobEntry>> {
    let mut entries = BTreeMap::new();
    for rec in raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let Some(tab) = rec.iter().position(|&b| b == b'\t') else {
            return Err(GitError::InvalidMapping(
                "malformed git ls-files --stage output".into(),
            ));
        };
        let header = std::str::from_utf8(&rec[..tab])
            .map_err(|_| GitError::InvalidMapping("non-UTF-8 git ls-files header".into()))?;
        let rel = std::str::from_utf8(&rec[tab + 1..])
            .map_err(|_| GitError::InvalidMapping("non-UTF-8 path in git index".into()))?;
        let mut parts = header.split_whitespace();
        let mode = parts
            .next()
            .ok_or_else(|| GitError::InvalidMapping("missing mode in git index".into()))?;
        let oid = parts
            .next()
            .ok_or_else(|| GitError::InvalidMapping("missing OID in git index".into()))?;
        let stage = parts
            .next()
            .ok_or_else(|| GitError::InvalidMapping("missing stage in git index".into()))?;
        if stage != "0" {
            return Err(GitError::InvalidMapping(format!(
                "refusing to export into a Git repository with unmerged index entry {rel:?}"
            )));
        }
        entries.insert(
            rel.to_string(),
            TreeBlobEntry {
                mode: mode.to_string(),
                oid: oid.to_ascii_lowercase(),
            },
        );
    }
    Ok(entries)
}

/// Stream blobs from `git cat-file --batch` in request order without deadlocking on pipe
/// buffers and without materializing the batch stdout in memory.
///
/// Feeds OIDs into `stdin` on a scoped writer thread and drains bounded `stderr` on a
/// second scoped thread while the calling thread streams each `<oid> blob <size>\n<body>\n`
/// entry directly into `on_blob`.
pub(super) fn stream_git_blobs<F>(clean_repo: &Path, oids: &[&str], mut on_blob: F) -> GitResult<()>
where
    F: FnMut(usize, &str, u64, &mut dyn Read) -> GitResult<()>,
{
    if oids.is_empty() {
        return Ok(());
    }
    let clean = normalize_dir_for_lstat(clean_repo)?;
    let mut cmd = git_command(&clean);
    cmd.args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| GitError::GitCommand {
        args: vec!["cat-file".into(), "--batch".into()],
        status: None,
        stderr: e.to_string(),
    })?;
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let mut reader_err: Option<GitError> = None;
    let (write_res, stderr_bytes) = std::thread::scope(|scope| {
        let writer_handle = scope.spawn(move || -> io::Result<()> {
            let mut bw = BufWriter::new(stdin);
            for oid in oids {
                if let Err(e) = bw
                    .write_all(oid.as_bytes())
                    .and_then(|()| bw.write_all(b"\n"))
                {
                    if e.kind() == io::ErrorKind::BrokenPipe {
                        return Ok(());
                    }
                    return Err(e);
                }
            }
            if let Err(e) = bw.flush()
                && e.kind() != io::ErrorKind::BrokenPipe
            {
                return Err(e);
            }
            Ok(())
        });
        let stderr_handle = scope.spawn(move || -> Vec<u8> {
            let mut buf = Vec::new();
            let mut limited = stderr.take(64 * 1024);
            let _ = limited.read_to_end(&mut buf);
            let mut rest = limited.into_inner();
            let _ = io::copy(&mut rest, &mut io::sink());
            buf
        });

        let mut reader = BufReader::with_capacity(64 * 1024, stdout);
        let mut header_buf = Vec::with_capacity(128);
        for (idx, &req_oid) in oids.iter().enumerate() {
            header_buf.clear();
            let read_hdr = read_line_bounded(&mut reader, &mut header_buf, 1024);
            let n = match read_hdr {
                Ok(n) => n,
                Err(e) => {
                    reader_err = Some(e);
                    break;
                }
            };
            if n == 0 {
                reader_err = Some(GitError::InvalidMapping(format!(
                    "truncated git cat-file --batch header for {req_oid}"
                )));
                break;
            }
            let header = match std::str::from_utf8(&header_buf) {
                Ok(s) => s.trim_end_matches(['\r', '\n']),
                Err(_) => {
                    reader_err = Some(GitError::InvalidMapping(
                        "non-UTF-8 git cat-file header".into(),
                    ));
                    break;
                }
            };
            let parts: Vec<&str> = header.split_whitespace().collect();
            if parts.len() != 3 || parts[1] != "blob" {
                reader_err = Some(GitError::InvalidMapping(format!(
                    "unexpected git cat-file --batch entry for {req_oid}: {header:?}"
                )));
                break;
            }
            let size: u64 = match parts[2].parse() {
                Ok(sz) => sz,
                Err(_) => {
                    reader_err = Some(GitError::InvalidMapping(format!(
                        "invalid git cat-file --batch size for {req_oid}: {:?}",
                        parts[2]
                    )));
                    break;
                }
            };
            let mut limited = reader.by_ref().take(size);
            if let Err(e) = on_blob(idx, req_oid, size, &mut limited) {
                reader_err = Some(e);
                break;
            }
            if limited.limit() > 0 {
                match io::copy(&mut limited, &mut io::sink()) {
                    Ok(_) if limited.limit() == 0 => {}
                    Ok(_) => {
                        reader_err = Some(GitError::InvalidMapping(format!(
                            "truncated git cat-file --batch body for {req_oid}"
                        )));
                        break;
                    }
                    Err(e) => {
                        reader_err = Some(GitError::GitCommand {
                            args: vec!["cat-file".into(), "--batch".into()],
                            status: None,
                            stderr: e.to_string(),
                        });
                        break;
                    }
                }
            }
            let mut nl = [0u8; 1];
            match reader.read_exact(&mut nl) {
                Ok(()) if nl[0] == b'\n' => {}
                Ok(()) => {
                    reader_err = Some(GitError::InvalidMapping(
                        "missing trailing newline in git cat-file --batch output".into(),
                    ));
                    break;
                }
                Err(_) => {
                    reader_err = Some(GitError::InvalidMapping(format!(
                        "truncated trailing newline in git cat-file --batch output for {req_oid}"
                    )));
                    break;
                }
            }
        }
        drop(reader);
        if reader_err.is_some() {
            let _ = child.kill();
        }
        let write_res = writer_handle
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("cat-file stdin writer thread panicked")));
        let stderr_bytes = stderr_handle.join().unwrap_or_default();
        (write_res, stderr_bytes)
    });

    let status = child.wait().map_err(|e| GitError::GitCommand {
        args: vec!["cat-file".into(), "--batch".into()],
        status: None,
        stderr: e.to_string(),
    })?;
    if let Some(err) = reader_err {
        return Err(err);
    }
    write_res.map_err(|e| GitError::GitCommand {
        args: vec!["cat-file".into(), "--batch".into()],
        status: status.code(),
        stderr: e.to_string(),
    })?;
    if !status.success() {
        return Err(GitError::GitCommand {
            args: vec!["cat-file".into(), "--batch".into()],
            status: status.code(),
            stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        });
    }
    Ok(())
}

pub(super) fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_len: usize,
) -> GitResult<usize> {
    let mut total = 0usize;
    loop {
        let avail = reader.fill_buf().map_err(|e| GitError::GitCommand {
            args: vec!["cat-file".into(), "--batch".into()],
            status: None,
            stderr: e.to_string(),
        })?;
        if avail.is_empty() {
            return Ok(total);
        }
        let (take, done) = match avail.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (avail.len(), false),
        };
        if total + take > max_len {
            return Err(GitError::InvalidMapping(
                "git cat-file --batch header exceeds maximum length".into(),
            ));
        }
        out.extend_from_slice(&avail[..take]);
        reader.consume(take);
        total += take;
        if done {
            return Ok(total);
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct ExpectedFileContent {
    pub(super) mode: String,
    pub(super) len: u64,
    pub(super) sha256: String,
}

pub(super) fn drain_and_hash_reader(
    reader: &mut dyn Read,
    hasher: &mut Sha256Stream,
) -> io::Result<u64> {
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok(total)
}

/// Stream-compare a working-tree path against a raw Git blob reader in bounded chunks while
/// computing the blob's SHA-256 digest.
///
/// On Unix, walks ancestor directories via `VerifiedDir` (`O_DIRECTORY | O_NOFOLLOW`) and
/// reads leaves with `fstatat` / `readlinkat` / `openat(..., O_NOFOLLOW | O_NONBLOCK)` so
/// changed ancestor symlinks cannot escape the verified worktree. Checks Git's owner
/// execute bit (`0o100`).
pub(super) fn stream_compare_and_hash_worktree_entry(
    clean_repo: &Path,
    rel: &str,
    expected: &TreeBlobEntry,
    blob_size: u64,
    blob_reader: &mut dyn Read,
    check_filemode: bool,
) -> GitResult<(bool, String)> {
    #[cfg(unix)]
    {
        let root_dir = dirfd::VerifiedDir::open_root(clean_repo)?;
        unix_worktree::stream_compare_and_hash_worktree_entry_at(
            &root_dir,
            rel,
            expected,
            blob_size,
            blob_reader,
            check_filemode,
        )
    }
    #[cfg(not(unix))]
    {
        let mut hasher = Sha256Stream::new();
        if expected.mode == "120000" {
            const MAX_SYMLINK_TARGET_BYTES: u64 = 64 * 1024;
            if blob_size > MAX_SYMLINK_TARGET_BYTES {
                let _ = drain_and_hash_reader(blob_reader, &mut hasher);
                return Ok((false, hasher.finalize_hex()));
            }
            let mut target_blob = Vec::with_capacity(blob_size as usize);
            blob_reader
                .read_to_end(&mut target_blob)
                .map_err(|e| GitError::GitCommand {
                    args: vec!["cat-file".into(), "--batch".into()],
                    status: None,
                    stderr: e.to_string(),
                })?;
            hasher.update(&target_blob);
            let digest = hasher.finalize_hex();
            let full = resolve_safe_path_allow_leaf_symlink(clean_repo, rel)?;
            let meta = match fs::symlink_metadata(&full) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((false, digest)),
                Err(e) => return Err(GitError::io(&full, e)),
            };
            if !meta.file_type().is_symlink() {
                return Ok((false, digest));
            }
            let target = fs::read_link(&full).map_err(|e| GitError::io(&full, e))?;
            return Ok((
                target.as_os_str().as_encoded_bytes() == target_blob.as_slice(),
                digest,
            ));
        }

        if expected.mode != "100644" && expected.mode != "100755" {
            let _ = drain_and_hash_reader(blob_reader, &mut hasher);
            return Ok((false, hasher.finalize_hex()));
        }

        let full = resolve_safe_path(clean_repo, rel)?;
        let meta = match fs::symlink_metadata(&full) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let _ = drain_and_hash_reader(blob_reader, &mut hasher);
                return Ok((false, hasher.finalize_hex()));
            }
            Err(e) => return Err(GitError::io(&full, e)),
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            let _ = drain_and_hash_reader(blob_reader, &mut hasher);
            return Ok((false, hasher.finalize_hex()));
        }
        let _ = check_filemode;

        if meta.len() != blob_size {
            let _ = drain_and_hash_reader(blob_reader, &mut hasher);
            return Ok((false, hasher.finalize_hex()));
        }
        let (mut file, actual_len) = open_regular_file_no_symlink(&full, rel)?;
        if actual_len != blob_size {
            let _ = drain_and_hash_reader(blob_reader, &mut hasher);
            return Ok((false, hasher.finalize_hex()));
        }
        stream_compare_open_file_and_blob(&mut file, &full, blob_reader, hasher)
    }
}

pub(super) fn stream_compare_open_file_and_blob(
    file: &mut File,
    path_for_err: &Path,
    blob_reader: &mut dyn Read,
    mut hasher: Sha256Stream,
) -> GitResult<(bool, String)> {
    let mut blob_buf = [0u8; 64 * 1024];
    let mut file_buf = [0u8; 64 * 1024];
    let mut matched = true;
    loop {
        let n = blob_reader
            .read(&mut blob_buf)
            .map_err(|e| GitError::GitCommand {
                args: vec!["cat-file".into(), "--batch".into()],
                status: None,
                stderr: e.to_string(),
            })?;
        if n == 0 {
            break;
        }
        hasher.update(&blob_buf[..n]);
        if matched {
            let mut got = 0usize;
            while got < n {
                let r = file
                    .read(&mut file_buf[got..n])
                    .map_err(|e| GitError::io(path_for_err, e))?;
                if r == 0 {
                    matched = false;
                    break;
                }
                got += r;
            }
            if matched && file_buf[..n] != blob_buf[..n] {
                matched = false;
            }
        }
    }
    if matched {
        let mut extra = [0u8; 1];
        if file
            .read(&mut extra)
            .map_err(|e| GitError::io(path_for_err, e))?
            != 0
        {
            matched = false;
        }
    }
    Ok((matched, hasher.finalize_hex()))
}

#[cfg(target_os = "linux")]
pub(super) fn renameat2_noreplace_path(src: &Path, dst: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let ca = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let cb = CString::new(dst.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    // SAFETY: `ca` and `cb` are valid NUL-terminated C strings passed to Linux `renameat2`
    // with `AT_FDCWD` and `RENAME_NOREPLACE`.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            ca.as_ptr(),
            libc::AT_FDCWD,
            cb.as_ptr(),
            libc::RENAME_NOREPLACE as libc::c_uint,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(super) fn replacement_moveout_name(lock_token: &str, rel: &str) -> String {
    let mut input = Vec::with_capacity(lock_token.len() + 1 + rel.len());
    input.extend_from_slice(lock_token.as_bytes());
    input.push(0);
    input.extend_from_slice(rel.as_bytes());
    let tag = sha256_hex(&input);
    format!(".sparkles-moveout-{}", &tag[..32])
}

pub(super) fn removal_moveout_name(lock_token: &str, rel: &str) -> String {
    let mut input = Vec::with_capacity(lock_token.len() + 1 + rel.len());
    input.extend_from_slice(lock_token.as_bytes());
    input.push(0);
    input.extend_from_slice(rel.as_bytes());
    let tag = sha256_hex(&input);
    format!(".sparkles-remove-{}", &tag[..32])
}
