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

    pub(super) fn propagate(&self, renamed: Option<&Runtime>, rebuild: Option<&str>) {
        let _operation = Operation::enter();
        let mut deferred = DeferredDrops::default();
        let mut followers = self.followers.lock();
        if followers.is_empty() {
            return;
        }
        let definitions: Vec<_> = self
            .reg
            .lock()
            .views
            .iter()
            .filter(|(_, e)| e.failed.is_none() && !e.paused)
            .map(|(name, e)| (name.clone(), e.def.clone()))
            .collect();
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
                if rebuild == Some(name.as_str()) {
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
