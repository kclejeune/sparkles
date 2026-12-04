//! Fault-injection hooks for `git::export` crash-recovery and concurrency tests.

use super::*;
use std::cell::RefCell;

type IndexLockUnlinkHook = Box<dyn FnOnce(&Path) -> io::Result<()>>;
type PathHook = Box<dyn FnOnce(&Path)>;
#[cfg(unix)]
type LeafMutationHook = (String, Box<dyn FnOnce(&Path, &std::ffi::CStr)>);
#[cfg(unix)]
type RelPathHook = (String, Box<dyn FnOnce(&Path, &str)>);

#[derive(Default)]
pub(super) struct FaultState {
    pub fail_before_update_ref: bool,
    pub fail_mapping_write: bool,
    pub fail_worktree_sync: bool,
    pub fail_dir_sync_when_visible: Option<(PathBuf, PathBuf)>,
    pub fail_after_first_blob_write: bool,
    pub exit_after_first_blob_write: Option<i32>,
    pub fail_after_first_removal: bool,
    pub fail_after_symbolic_ref: bool,
    pub fail_before_remove_pending: bool,
    pub inject_concurrent_stage: Option<(String, Vec<u8>)>,
    pub inject_stage_before_sync: Option<(String, Vec<u8>)>,
    pub inject_tracked_edit_after_clean: Option<(String, Vec<u8>)>,
    pub inject_tracked_edit_before_sync: Option<(String, Vec<u8>)>,
    pub inject_edit_after_preflight: Option<(String, Vec<u8>)>,
    pub simulate_index_lock_hard_link_unsupported: bool,
    pub simulate_index_lock_noreplace_unsupported: bool,
    pub after_index_lock_unlink_action: Option<IndexLockUnlinkHook>,
    #[cfg(unix)]
    pub fail_moveout_sync: bool,
    #[cfg(unix)]
    pub disable_moveout_rename: bool,
    #[cfg(target_os = "linux")]
    pub simulated_mount: Option<PathBuf>,
    #[cfg(unix)]
    pub fail_install_parent_sync: bool,
    #[cfg(unix)]
    pub abort_after_move_out: Option<String>,
    #[cfg(unix)]
    pub before_existing_replace_action: Option<LeafMutationHook>,
    #[cfg(unix)]
    pub after_move_out_action: Option<LeafMutationHook>,
    #[cfg(unix)]
    pub before_removal_move_action: Option<LeafMutationHook>,
    #[cfg(unix)]
    pub after_removal_move_action: Option<LeafMutationHook>,
    #[cfg(unix)]
    pub before_open_checkout_staging_action: Option<PathHook>,
    #[cfg(unix)]
    pub after_index_open_action: Option<PathHook>,
    #[cfg(unix)]
    pub before_slot_capture_action: Option<PathHook>,
    #[cfg(unix)]
    pub after_displaced_parent_sync_action: Option<PathHook>,
    #[cfg(unix)]
    pub after_index_staging_precheck_action: Option<PathHook>,
    #[cfg(unix)]
    pub after_blob_staged_action: Option<RelPathHook>,
    #[cfg(unix)]
    pub after_parent_open_action: Option<RelPathHook>,
    pub before_worktree_mutations_action: Option<PathHook>,
}

thread_local! {
    static FAULTS: RefCell<FaultState> = RefCell::new(FaultState::default());
}

pub(super) struct FaultGuard;

impl Drop for FaultGuard {
    fn drop(&mut self) {
        FAULTS.with(|f| *f.borrow_mut() = FaultState::default());
    }
}

pub(super) fn install(state: FaultState) -> FaultGuard {
    FAULTS.with(|f| *f.borrow_mut() = state);
    FaultGuard
}

pub(super) fn before_update_ref() -> GitResult<()> {
    FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        if s.fail_before_update_ref {
            s.fail_before_update_ref = false;
            return Err(GitError::Io {
                path: None,
                source: io::Error::other("injected failure before git update-ref"),
            });
        }
        Ok(())
    })
}

pub(super) fn before_directory_sync(parent: &Path) -> io::Result<()> {
    FAULTS.with(|f| {
        let mut state = f.borrow_mut();
        if state
            .fail_dir_sync_when_visible
            .as_ref()
            .is_some_and(|(dir, entry)| dir == parent && entry.exists())
        {
            state.fail_dir_sync_when_visible = None;
            return Err(io::Error::other("injected directory sync failure"));
        }
        Ok(())
    })
}

pub(super) fn during_mapping_write() -> GitResult<()> {
    FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        if s.fail_mapping_write {
            s.fail_mapping_write = false;
            return Err(GitError::Io {
                path: None,
                source: io::Error::other("injected failure during mapping checkpoint write"),
            });
        }
        Ok(())
    })
}

pub(super) fn during_worktree_sync(repo_dir: &Path) -> GitResult<()> {
    let (stage_inj, edit_inj, fail) = FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        let fail = std::mem::take(&mut s.fail_worktree_sync);
        (
            s.inject_stage_before_sync.take(),
            s.inject_tracked_edit_before_sync.take(),
            fail,
        )
    });
    if let Some((rel, bytes)) = stage_inj {
        let p = repo_dir.join(&rel);
        fs::write(&p, bytes).unwrap();
        let status = Command::new("git")
            .args(["-C", repo_dir.to_str().unwrap(), "add", &rel])
            .status()
            .unwrap();
        assert!(status.success());
    }
    if let Some((rel, bytes)) = edit_inj {
        fs::write(repo_dir.join(&rel), bytes).unwrap();
    }
    if fail {
        return Err(GitError::Io {
            path: None,
            source: io::Error::other("injected failure during worktree sync"),
        });
    }
    Ok(())
}

pub(super) fn before_worktree_mutations(repo_dir: &Path) {
    let (edit, action) = FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        (
            s.inject_edit_after_preflight.take(),
            s.before_worktree_mutations_action.take(),
        )
    });
    if let Some((rel, bytes)) = edit {
        let p = repo_dir.join(&rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, bytes).unwrap();
    }
    if let Some(cb) = action {
        cb(repo_dir);
    }
}

pub(super) fn simulate_index_lock_hard_link_unsupported() -> bool {
    FAULTS.with(|f| f.borrow().simulate_index_lock_hard_link_unsupported)
}

pub(super) fn simulate_index_lock_noreplace_unsupported() -> bool {
    FAULTS.with(|f| f.borrow().simulate_index_lock_noreplace_unsupported)
}

pub(super) fn after_index_lock_unlink_before_sync(lock_path: &Path) -> GitResult<()> {
    let action = FAULTS.with(|f| f.borrow_mut().after_index_lock_unlink_action.take());
    if let Some(f) = action {
        f(lock_path).map_err(|e| GitError::io(lock_path, e))?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn crosses_simulated_mount(src: &Path, dest: &Path) -> bool {
    FAULTS.with(|f| {
        f.borrow()
            .simulated_mount
            .as_ref()
            .is_some_and(|mount| src.starts_with(mount) != dest.starts_with(mount))
    })
}

#[cfg(unix)]
pub(super) fn disable_moveout_rename() -> bool {
    FAULTS.with(|f| f.borrow().disable_moveout_rename)
}

#[cfg(unix)]
pub(super) fn take_fail_moveout_sync() -> bool {
    FAULTS.with(|f| std::mem::take(&mut f.borrow_mut().fail_moveout_sync))
}

#[cfg(unix)]
pub(super) fn take_fail_install_parent_sync() -> bool {
    FAULTS.with(|f| std::mem::take(&mut f.borrow_mut().fail_install_parent_sync))
}

#[cfg(unix)]
pub(super) fn before_slot_capture(path: &Path) {
    if let Some(action) = FAULTS.with(|f| f.borrow_mut().before_slot_capture_action.take()) {
        action(path);
    }
}
#[cfg(unix)]
pub(super) fn after_displaced_parent_sync(path: &Path) {
    if let Some(action) = FAULTS.with(|f| f.borrow_mut().after_displaced_parent_sync_action.take())
    {
        action(path);
    }
}

#[cfg(unix)]
pub(super) fn after_index_open(path: &Path) {
    if let Some(action) = FAULTS.with(|f| f.borrow_mut().after_index_open_action.take()) {
        action(path);
    }
}

#[cfg(unix)]
pub(super) fn after_index_staging_precheck_before_read_tree(git_dir: &Path) {
    let action = FAULTS.with(|f| f.borrow_mut().after_index_staging_precheck_action.take());
    if let Some(cb) = action {
        cb(git_dir);
    }
}

#[cfg(unix)]
pub(super) fn before_existing_replace_mutation(parent_dir: &Path, leaf: &std::ffi::CStr) {
    let action = FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        let matches = s
            .before_existing_replace_action
            .as_ref()
            .is_some_and(|(target, _)| target.is_empty() || leaf.to_bytes() == target.as_bytes());
        if matches {
            s.before_existing_replace_action.take().map(|(_, cb)| cb)
        } else {
            None
        }
    });
    if let Some(f) = action {
        f(parent_dir, leaf);
    }
}

#[cfg(unix)]
pub(super) fn after_move_out_before_verify(leaf: &std::ffi::CStr) -> GitResult<()> {
    FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        let matches = s
            .abort_after_move_out
            .as_ref()
            .is_some_and(|target| target.is_empty() || leaf.to_bytes() == target.as_bytes());
        if matches {
            s.abort_after_move_out = None;
            return Err(GitError::Io {
                path: None,
                source: io::Error::other("simulated abrupt exit after move-out"),
            });
        }
        Ok(())
    })
}

#[cfg(unix)]
pub(super) fn before_open_checkout_staging(git_dir: &Path) {
    let action = FAULTS.with(|f| f.borrow_mut().before_open_checkout_staging_action.take());
    if let Some(cb) = action {
        cb(git_dir);
    }
}

#[cfg(unix)]
pub(super) fn after_move_out_before_install(parent_dir: &Path, leaf: &std::ffi::CStr) {
    let action = FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        let matches = s
            .after_move_out_action
            .as_ref()
            .is_some_and(|(target, _)| target.is_empty() || leaf.to_bytes() == target.as_bytes());
        if matches {
            s.after_move_out_action.take().map(|(_, cb)| cb)
        } else {
            None
        }
    });
    if let Some(f) = action {
        f(parent_dir, leaf);
    }
}

#[cfg(unix)]
pub(super) fn before_removal_move(parent_dir: &Path, leaf: &std::ffi::CStr) {
    let action = FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        let matches = s
            .before_removal_move_action
            .as_ref()
            .is_some_and(|(target, _)| target.is_empty() || leaf.to_bytes() == target.as_bytes());
        if matches {
            s.before_removal_move_action.take().map(|(_, cb)| cb)
        } else {
            None
        }
    });
    if let Some(f) = action {
        f(parent_dir, leaf);
    }
}

#[cfg(unix)]
pub(super) fn after_removal_move_before_verify(parent_dir: &Path, leaf: &std::ffi::CStr) {
    let action = FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        let matches = s
            .after_removal_move_action
            .as_ref()
            .is_some_and(|(target, _)| target.is_empty() || leaf.to_bytes() == target.as_bytes());
        if matches {
            s.after_removal_move_action.take().map(|(_, cb)| cb)
        } else {
            None
        }
    });
    if let Some(f) = action {
        f(parent_dir, leaf);
    }
}

#[cfg(unix)]
pub(super) fn after_blob_staged_before_parent_open(repo_dir: &Path, rel: &str) {
    let action = FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        let matches = s
            .after_blob_staged_action
            .as_ref()
            .is_some_and(|(prefix, _)| rel.starts_with(prefix.as_str()));
        if matches {
            s.after_blob_staged_action.take().map(|(_, cb)| cb)
        } else {
            None
        }
    });
    if let Some(f) = action {
        f(repo_dir, rel);
    }
}

#[cfg(unix)]
pub(super) fn after_parent_open_before_install(repo_dir: &Path, rel: &str) {
    let action = FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        let matches = s
            .after_parent_open_action
            .as_ref()
            .is_some_and(|(prefix, _)| rel.starts_with(prefix.as_str()));
        if matches {
            s.after_parent_open_action.take().map(|(_, cb)| cb)
        } else {
            None
        }
    });
    if let Some(f) = action {
        f(repo_dir, rel);
    }
}

pub(super) fn after_first_worktree_blob_write() -> GitResult<()> {
    FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        if let Some(code) = s.exit_after_first_blob_write.take() {
            std::process::exit(code);
        }
        if s.fail_after_first_blob_write {
            s.fail_after_first_blob_write = false;
            return Err(GitError::Io {
                path: None,
                source: io::Error::other("injected failure after first worktree blob write"),
            });
        }
        Ok(())
    })
}

pub(super) fn after_first_worktree_removal() -> GitResult<()> {
    FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        if s.fail_after_first_removal {
            s.fail_after_first_removal = false;
            return Err(GitError::Io {
                path: None,
                source: io::Error::other("injected failure after first worktree removal"),
            });
        }
        Ok(())
    })
}

pub(super) fn after_symbolic_ref_before_index() -> GitResult<()> {
    FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        if s.fail_after_symbolic_ref {
            s.fail_after_symbolic_ref = false;
            return Err(GitError::Io {
                path: None,
                source: io::Error::other("injected failure after symbolic-ref before index"),
            });
        }
        Ok(())
    })
}

pub(super) fn before_remove_pending() -> GitResult<()> {
    FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        if s.fail_before_remove_pending {
            s.fail_before_remove_pending = false;
            return Err(GitError::Io {
                path: None,
                source: io::Error::other("injected failure before removing pending journal"),
            });
        }
        Ok(())
    })
}

pub(super) fn after_clean_check(repo_dir: &Path) {
    let (stage_inj, edit_inj) = FAULTS.with(|f| {
        let mut s = f.borrow_mut();
        (
            s.inject_concurrent_stage.take(),
            s.inject_tracked_edit_after_clean.take(),
        )
    });
    if let Some((rel, bytes)) = stage_inj {
        let p = repo_dir.join(&rel);
        fs::write(&p, bytes).unwrap();
        let status = Command::new("git")
            .args(["-C", repo_dir.to_str().unwrap(), "add", &rel])
            .status()
            .unwrap();
        assert!(status.success());
    }
    if let Some((rel, bytes)) = edit_inj {
        fs::write(repo_dir.join(&rel), bytes).unwrap();
    }
}
