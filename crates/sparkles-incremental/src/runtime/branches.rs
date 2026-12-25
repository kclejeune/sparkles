//! Branch handles own their circuits, budget and commit subscription. Only
//! main owns definitions. Serialize propagation with registration and rename
//! so an older snapshot cannot replace the result of a concurrent edit.
use super::*;

pub(super) struct Branch {
    pub name: RwLock<String>,
    pub root: Option<PathBuf>,
    pub fork_root: Option<PathBuf>,
}

pub(super) fn selected(def: &ViewDef, branch: &str) -> bool {
    def.branches
        .iter()
        .any(|pattern| sparkles_core::access::glob(pattern, branch))
}

impl Runtime {
    pub(super) fn state_root(&self) -> Option<&std::path::Path> {
        self.root
            .as_deref()
            .or_else(|| self.branch.get()?.root.as_deref())
    }

    pub(super) fn main_only(&self) -> Result<()> {
        if self.branch.get().is_some() {
            return Err(crate::error(
                "unsupported-option",
                "view definitions belong to main",
            ));
        }
        Ok(())
    }

    /// Register an opened branch. A branch directory is already scoped to its
    /// immutable branch id, independent of display names and branch renames.
    #[doc(hidden)]
    pub fn follow_branch(
        &self,
        child: &Arc<Runtime>,
        name: &str,
        root: Option<PathBuf>,
        fork_root: Option<PathBuf>,
    ) -> Result<()> {
        self.main_only()?;
        if std::ptr::eq(self, child.as_ref())
            || child.root.is_some()
            || child
                .branch
                .set(Branch {
                    name: RwLock::new(name.into()),
                    root,
                    fork_root,
                })
                .is_err()
        {
            return Err(crate::error(
                "invalid-view",
                "expected a fresh branch runtime",
            ));
        }
        self.followers.lock().push(Arc::downgrade(child));
        self.notify_branches();
        Ok(())
    }

    #[doc(hidden)]
    pub fn rename_view_branch(&self, child: &Runtime, name: &str) {
        if let Some(branch) = child.branch.get() {
            *branch.name.write() = name.into();
            self.propagate(Some(child), None);
        }
    }

    pub(super) fn notify_branches(&self) {
        self.propagate(None, None);
    }

    pub(super) fn propagate(&self, renamed: Option<&Runtime>, rebuild: Option<(&str, &Arc<()>)>) {
        let _operation = Operation::enter();
        let mut deferred = DeferredDrops::default();
        let mut followers = self.followers.lock();
        if followers.is_empty() {
            return;
        }
        let reg = self.reg.lock();
        // Rebuild released the registry before taking the followers lock.
        // Only the authorized revision may resume its children.
        if let Some((name, revision)) = rebuild
            && !reg
                .views
                .get(name)
                .is_some_and(|e| Arc::ptr_eq(&e.revision, revision))
        {
            return;
        }
        let definitions: Vec<_> = reg
            .views
            .iter()
            .filter(|(_, e)| e.failed.is_none() && !e.paused)
            .map(|(name, e)| (name.clone(), e.def.clone()))
            .collect();
        drop(reg);
        followers.retain(|weak| {
            let Some(child) = weak.upgrade().filter(|c| !c.is_closed()) else {
                return false;
            };
            let branch = child.branch.get().unwrap().name.read().clone();
            let mut reg = child.reg.lock();
            let mut old = std::mem::take(&mut reg.views);
            for (name, def) in &definitions {
                if !selected(def, &branch) {
                    continue;
                }
                let mut entry = if !renamed.is_some_and(|r| std::ptr::eq(r, child.as_ref()))
                    && old.get(name).is_some_and(|e| e.def == *def)
                {
                    old.remove(name).unwrap()
                } else {
                    ViewEntry::new(name, def.clone(), None)
                };
                if rebuild.is_some_and(|(target, _)| target == name) {
                    entry.resume();
                }
                reg.views.insert(name.clone(), entry);
            }
            for (name, entry) in old {
                if let Some(cell) = entry.cell {
                    cell.release_view(&name, &mut deferred.retired);
                    deferred.cells.push(cell);
                }
            }
            child.auth.clear();
            child.list_commit_cells(&reg);
            drop(reg);
            child.kick();
            true
        });
        drop(followers);
        Operation::after(move || drop(deferred));
    }
}

#[test]
fn main_rebuild_resumes_suspended_and_failed_branch_views() {
    let main = Store::in_memory(Default::default());
    let child = Store::in_memory(Default::default());
    let parent = Runtime::open(None, main.dataset_id(), Default::default());
    let branch = Runtime::open(None, child.dataset_id(), Default::default());
    parent.set_host(Arc::new(OpenHost));
    branch.set_host(Arc::new(OpenHost));
    parent.follow_branch(&branch, "dev", None, None).unwrap();
    let mut def = ViewDef::table("SELECT ?s WHERE { ?s ?p ?o }");
    def.branches = vec!["*".into()];
    parent.put(&main, "v", def).unwrap();
    branch.round(&child);
    for suspended in [true, false] {
        {
            let mut reg = branch.reg.lock();
            let e = reg.views.get_mut("v").unwrap();
            if suspended {
                e.suspended = Some("over-budget".into());
                let c = e.cell.take().unwrap();
                c.release_view("v", &mut Vec::new());
            } else {
                e.error = Some("failed".into());
            }
        }
        parent.rebuild("v").unwrap();
        branch.round(&child);
        assert!(matches!(
            branch.get(&child, "v").unwrap().state,
            ViewState::Current
        ));
    }
}

#[test]
fn main_only_rebuild_cannot_resume_a_concurrent_dev_replacement() {
    use std::sync::mpsc;
    let main = Store::in_memory(Default::default());
    let child = Store::in_memory(Default::default());
    let parent = Runtime::open(None, main.dataset_id(), Default::default());
    let branch = Runtime::open(None, child.dataset_id(), Default::default());
    parent.set_host(Arc::new(OpenHost));
    branch.set_host(Arc::new(OpenHost));
    parent.follow_branch(&branch, "dev", None, None).unwrap();
    let mut def = ViewDef::table("SELECT ?s WHERE { ?s ?p ?o }");
    parent.put(&main, "v", def.clone()).unwrap();

    // Pause after the registry has been unlocked, before propagation takes
    // its snapshot. The replacement must finish propagating first.
    let (authorized, ready) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let timeout = Duration::from_secs(10);
    *parent.before_rebuild_propagation_hook.lock() = Some(Arc::new(move || {
        authorized.send(()).unwrap();
        wait.lock().recv_timeout(timeout).unwrap();
    }));
    std::thread::scope(|scope| {
        let rebuild = scope.spawn(|| {
            parent.rebuild_authorized("v", |def| {
                if def.branches == ["main"] {
                    Ok(())
                } else {
                    Err(crate::error("view-access", "admin on main only"))
                }
            })
        });
        ready.recv_timeout(timeout).unwrap();
        def.branches = vec!["dev".into()];
        parent.put(&main, "v", def).unwrap();
        branch.reg.lock().views.get_mut("v").unwrap().suspended = Some("over-budget".into());
        resume.send(()).unwrap();
        rebuild.join().unwrap().unwrap();
    });
    branch.round(&child);
    assert!(matches!(
        branch.get(&child, "v").unwrap().state,
        ViewState::Suspended { reason } if reason == "over-budget"
    ));
    parent.rebuild("v").unwrap();
    branch.round(&child);
    assert!(matches!(
        branch.get(&child, "v").unwrap().state,
        ViewState::Current
    ));
}
