//! Incremental comparison of a verified Git listing and one immutable tracking head.
//! Cache only proofs of prior verification, never the branch or its RDF payload.
use super::*;
use crate::id::Id;
use crate::store::Snapshot;
use profile::{CanonicalGraphEntry, CanonicalManifest, CanonicalSyntax};
use std::sync::Weak;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Blob {
    pub oid: String,
    pub size: u64,
}

impl Blob {
    pub(super) fn read(&self, repo: &GitRepo) -> GitResult<Vec<u8>> {
        let bytes = repo.run(
            &["cat-file", "blob", &self.oid],
            usize::try_from(self.size).unwrap_or(usize::MAX),
        )?;
        if bytes.len() as u64 != self.size {
            return Err(GitError::InvalidManifest("git blob size mismatch".into()));
        }
        Ok(bytes)
    }
}

pub(super) struct ImportTree {
    pub manifest: CanonicalManifest,
    pub graphs: HashMap<String, Blob>,
}

struct Proof {
    entry: CanonicalGraphEntry,
    blob: Blob,
    labels: HashSet<String>,
}

#[derive(Default)]
pub(super) struct Verified {
    syntax: CanonicalSyntax,
    graphs: HashMap<String, Arc<Proof>>,
    // The transaction assigns fresh store labels. Keep their correspondence
    // only while we know it exactly. A relabelled isomorphic match proves
    // equality but does not establish a correspondence.
    labels: Option<HashMap<String, String>>,
}

// A sequence alone can be reused by a restored dataset. Require the exact
// snapshot, and compare both the Git object and the manifest's SHA-256 so
// an edited blob with a stale manifest can never take the skip path.
type Cache = Vec<(Weak<Snapshot>, Arc<Verified>)>;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

impl Verified {
    pub(super) fn inserted(&mut self, assigned: &HashMap<String, Id>) {
        if let Some(labels) = &mut self.labels {
            for (label, id) in assigned {
                labels.insert(crate::store::bnode_for(*id).into_string(), label.clone());
            }
        }
    }

    fn lookup(snap: &Arc<Snapshot>) -> Option<Arc<Self>> {
        let weak = Arc::downgrade(snap);
        CACHE
            .lock()
            .iter()
            .find(|(s, _)| s.ptr_eq(&weak))
            .map(|(_, v)| v.clone())
    }

    pub(super) fn remember(self, snap: &Arc<Snapshot>) {
        let mut cache = CACHE.lock();
        let weak = Arc::downgrade(snap);
        cache.retain(|(s, _)| s.strong_count() != 0 && !s.ptr_eq(&weak));
        if cache.len() >= 16 {
            cache.remove(0);
        }
        if !self.graphs.is_empty() {
            cache.push((weak, Arc::new(self)));
        }
    }
}

#[derive(Default)]
pub(super) struct NetChange {
    pub to_delete: Vec<[Id; 4]>,
    pub to_insert: Vec<Quad>,
    pub verified: Verified,
}

// Partition blank-node quads by shared labels across graphs, quoted triples
// and composite literals. Old and new labels have independent scopes.
#[derive(Default)]
struct Partitions<T> {
    groups: Vec<Vec<(Quad, T)>>,
    parent: Vec<usize>,
    labels: HashMap<String, usize>,
}

impl<T> Partitions<T> {
    fn root(&mut self, mut i: usize) -> usize {
        while self.parent[i] != i {
            self.parent[i] = self.parent[self.parent[i]];
            i = self.parent[i];
        }
        i
    }

    fn push(&mut self, q: Quad, value: T, labels: &HashSet<String>) {
        let mut group: Option<usize> = None;
        for label in labels {
            if let Some(&i) = self.labels.get(label) {
                let mut i = self.root(i);
                if let Some(mut old) = group
                    && old != i
                {
                    if self.groups[old].len() > self.groups[i].len() {
                        std::mem::swap(&mut i, &mut old);
                    }
                    self.parent[old] = i;
                    let mut rows = std::mem::take(&mut self.groups[old]);
                    self.groups[i].append(&mut rows);
                }
                group = Some(i);
            }
        }
        let i = group.unwrap_or_else(|| {
            let i = self.groups.len();
            self.groups.push(Vec::new());
            self.parent.push(i);
            i
        });
        for label in labels {
            self.labels.entry(label.clone()).or_insert(i);
        }
        self.groups[i].push((q, value));
    }
}

/// Recover the profile labels of one stored quad, including nested positions.
fn repository_quad(q: &Quad, labels: &HashMap<String, String>) -> Option<Quad> {
    use oxrdf::BlankNode;
    fn subject(t: &mut NamedOrBlankNode, labels: &HashMap<String, String>) -> Option<()> {
        if let NamedOrBlankNode::BlankNode(b) = t {
            *b = BlankNode::new_unchecked(labels.get(b.as_str())?.clone());
        }
        Some(())
    }
    let mut q = q.clone();
    subject(&mut q.subject, labels)?;
    if let GraphName::BlankNode(b) = &mut q.graph_name {
        *b = BlankNode::new_unchecked(labels.get(b.as_str())?.clone());
    }
    let mut object = &mut q.object;
    while let Term::Triple(t) = object {
        subject(&mut t.subject, labels)?;
        object = &mut t.object;
    }
    match object {
        Term::BlankNode(b) => *b = BlankNode::new_unchecked(labels.get(b.as_str())?.clone()),
        Term::Literal(l) => {
            let mut complete = true;
            if let Some(mapped) = sparkles_core::sparql::cdt::relabel_literal(l, &mut |b| {
                labels.get(b).cloned().unwrap_or_else(|| {
                    complete = false;
                    b.to_owned()
                })
            }) {
                *l = mapped;
            }
            if !complete {
                return None;
            }
        }
        _ => {}
    }
    Some(q)
}

impl Partitions<()> {
    /// Discard an exact component match before invoking RDFC on the remaining
    /// candidates. A joined or split component cannot pass the set comparison.
    fn take_exact(&mut self, rows: &[(Quad, [Id; 4])], labels: &HashMap<String, String>) -> bool {
        let mut names = HashSet::new();
        profile::collect_quad_bnodes(&rows[0].0, &mut names);
        let Some(i) = names
            .iter()
            .find_map(|name| self.labels.get(labels.get(name)?).copied())
        else {
            return false;
        };
        let i = self.root(i);
        let group = &mut self.groups[i];
        if group.len() != rows.len() {
            return false;
        }
        let target: HashSet<_> = group.iter().map(|(q, _)| q).collect();
        if rows
            .iter()
            .all(|(q, _)| repository_quad(q, labels).is_some_and(|q| target.contains(&q)))
        {
            group.clear();
            true
        } else {
            false
        }
    }
}

fn signature<T>(rows: &[(Quad, T)]) -> GitResult<String> {
    #[cfg(test)]
    CANONICALIZATIONS.set(CANONICALIZATIONS.get() + 1);
    let canonical = profile::canonicalize_dataset_bounded(
        rows.iter().map(|(q, _)| q.clone()),
        profile::DEFAULT_MAX_QUADS,
        profile::DEFAULT_MAX_BLANK_NODES,
        profile::DEFAULT_MAX_AMBIGUOUS_GROUP,
    )?;
    let mut lines: Vec<_> = canonical.iter().map(|q| q.to_string()).collect();
    lines.sort_unstable();
    let mut hash = sparkles_core::jobs::Sha256Stream::new();
    for line in lines {
        hash.update(&(line.len() as u64).to_le_bytes());
        hash.update(line.as_bytes());
    }
    Ok(hash.finalize_hex())
}

#[derive(Default)]
struct Comparison {
    net: NetChange,
    old: Partitions<[Id; 4]>,
    new: Partitions<()>,
    total: u64,
}

impl Comparison {
    fn reuse(&mut self, proof: Arc<Proof>, opts: &ReadOptions) -> GitResult<()> {
        self.total = self
            .total
            .checked_add(proof.entry.quads)
            .filter(|&n| n <= opts.max_quads)
            .ok_or_else(|| {
                GitError::InvalidManifest(format!(
                    "tree exceeds maximum quad limit ({})",
                    opts.max_quads
                ))
            })?;
        self.net
            .verified
            .graphs
            .insert(proof.entry.path.clone(), proof);
        Ok(())
    }

    fn current(
        &mut self,
        snap: &Snapshot,
        id: Id,
        replay: Option<&HashMap<String, String>>,
    ) -> GitResult<HashMap<Quad, [Id; 4]>> {
        let mut ground = HashMap::new();
        snap.for_each_quad_in(&[id.0], |ids| {
            let q = snap
                .quad_to_terms(ids)
                .ok_or_else(|| crate::Error::Corrupt("unreadable tracking quad".into()))?;
            if quad_has_blank_node(&q) {
                let mut labels = HashSet::new();
                profile::collect_quad_bnodes(&q, &mut labels);
                if let Some(mapping) = replay {
                    let mapped = repository_quad(&q, mapping).ok_or_else(|| {
                        crate::Error::Corrupt("missing verified Git blank-node label".into())
                    })?;
                    let mut names = HashSet::new();
                    profile::collect_quad_bnodes(&mapped, &mut names);
                    self.new.push(mapped, (), &names);
                }
                self.old.push(q, *ids, &labels);
            } else if replay.is_none() {
                ground.insert(q, *ids);
            }
            Ok(())
        })?;
        Ok(ground)
    }

    fn finish(mut self) -> GitResult<NetChange> {
        // Match a multiset: two disconnected isomorphic components are
        // still two distinct occurrences. Preserve stored IDs of matches.
        let mut old = HashMap::<String, Vec<Vec<[Id; 4]>>>::new();
        for rows in self.old.groups.into_iter().filter(|g| !g.is_empty()) {
            if let Some(labels) = &mut self.net.verified.labels {
                if self.new.take_exact(&rows, labels) {
                    continue;
                }
                let mut names = HashSet::new();
                for (q, _) in &rows {
                    profile::collect_quad_bnodes(q, &mut names);
                }
                for name in names {
                    labels.remove(&name);
                }
            }
            old.entry(signature(&rows)?)
                .or_default()
                .push(rows.into_iter().map(|(_, id)| id).collect());
        }
        for rows in self.new.groups.into_iter().filter(|g| !g.is_empty()) {
            // Even a first insert must pass the same admission as a cold
            // reread. Otherwise a later sync could not even delete it.
            if old.get_mut(&signature(&rows)?).and_then(Vec::pop).is_some() {
                self.net.verified.labels = None;
            } else {
                self.net.to_insert.extend(rows.into_iter().map(|(q, _)| q));
            }
        }
        self.net
            .to_delete
            .extend(old.into_values().flatten().flatten());
        Ok(self.net)
    }
}

impl ImportTree {
    pub(super) fn compare(
        &self,
        repo: &GitRepo,
        snap: &Arc<Snapshot>,
        opts: &ReadOptions,
    ) -> GitResult<NetChange> {
        let mut comparison = Comparison::default();
        let strict = opts.strict_layout && opts.verify_checksums;
        let previous =
            Verified::lookup(snap).filter(|v| strict && v.syntax == self.manifest.syntax);
        comparison.net.verified.syntax = self.manifest.syntax;
        let labels = previous.as_ref().and_then(|p| p.labels.as_ref());
        comparison.net.verified.labels = if snap.is_empty() {
            Some(HashMap::new())
        } else {
            labels.cloned()
        };
        let mut current = HashMap::new();
        current.insert(GraphName::DefaultGraph, Id::DEFAULT_GRAPH);
        let mut anonymous = Vec::new();
        for id in snap.graph_ids()? {
            match snap.term(id) {
                Some(Term::NamedNode(n)) => {
                    current.insert(GraphName::NamedNode(n), id);
                }
                Some(Term::BlankNode(b)) => {
                    if let Some(label) = labels.and_then(|m| m.get(b.as_str())) {
                        current.insert(
                            GraphName::BlankNode(oxrdf::BlankNode::new_unchecked(label.clone())),
                            id,
                        );
                    } else {
                        anonymous.push(id);
                    }
                }
                _ => {
                    return Err(GitError::InvalidManifest(
                        "invalid tracking graph name".into(),
                    ));
                }
            }
        }
        let mut pending = Vec::new();
        let mut unchanged = HashMap::new();
        let mut touched = HashSet::new();
        let mut blank_graph_changed = false;
        let entries: HashMap<_, _> = self
            .manifest
            .graphs
            .iter()
            .map(|e| (e.path.as_str(), e))
            .collect();
        if let Some(old) = &previous {
            for (path, proof) in &old.graphs {
                if entries.get(path.as_str()).copied() == Some(&proof.entry)
                    && self.graphs.get(path) == Some(&proof.blob)
                {
                    unchanged.insert(path.as_str(), proof.clone());
                } else {
                    touched.extend(proof.labels.iter().cloned());
                    blank_graph_changed |= proof.entry.label.is_some();
                }
            }
        }
        for entry in &self.manifest.graphs {
            if !unchanged.contains_key(entry.path.as_str()) {
                pending.push(entry);
                blank_graph_changed |= entry.label.is_some();
            }
        }
        // A changed file can connect to a previously separate graph. Expand
        // through both old and new labels before deciding what can be skipped.
        let mut by_label: HashMap<String, Vec<&str>> = HashMap::new();
        for (path, proof) in &unchanged {
            for label in &proof.labels {
                by_label.entry(label.clone()).or_default().push(path);
            }
        }
        let mut linked: HashMap<&str, Arc<Proof>> = HashMap::new();
        let mut queue: Vec<_> = touched.into_iter().collect();
        let mut read_blank_graphs = previous.is_none() || labels.is_some();
        loop {
            while let Some(entry) = pending.pop() {
                let blob = &self.graphs[&entry.path];
                let id = current.remove(&entry.graph_name()?);
                // A linked, unchanged graph only contributes its stored blank
                // rows. Read its blob again only without a known label map.
                if let (Some(id), Some(mapping), Some(proof)) =
                    (id, labels, linked.remove(entry.path.as_str()))
                {
                    comparison.current(snap, id, Some(mapping))?;
                    queue.extend(proof.labels.iter().cloned());
                    comparison.reuse(proof, opts)?;
                    continue;
                }
                let mut ground = match id {
                    Some(id) => comparison.current(snap, id, None)?,
                    None => HashMap::new(),
                };
                #[cfg(test)]
                GRAPH_READS.set(GRAPH_READS.get() + 1);
                let bytes = blob.read(repo)?;
                let mut labels = HashSet::new();
                profile::scan_graph(
                    bytes.as_slice(),
                    blob.size,
                    entry,
                    self.manifest.syntax,
                    opts,
                    &mut comparison.total,
                    |q| {
                        if quad_has_blank_node(&q) {
                            let mut names = HashSet::new();
                            profile::collect_quad_bnodes(&q, &mut names);
                            labels.extend(names.iter().cloned());
                            comparison.new.push(q, (), &names);
                        } else if ground.remove(&q).is_none() {
                            comparison.net.to_insert.push(q);
                        }
                        Ok(())
                    },
                )?;
                comparison.net.to_delete.extend(ground.into_values());
                queue.extend(labels.iter().cloned());
                if strict {
                    comparison.net.verified.graphs.insert(
                        entry.path.clone(),
                        Arc::new(Proof {
                            entry: entry.clone(),
                            blob: blob.clone(),
                            labels,
                        }),
                    );
                }
            }
            while let Some(label) = queue.pop() {
                if let Some(paths) = by_label.remove(label.as_str()) {
                    for path in paths {
                        if let Some(proof) = unchanged.remove(path) {
                            blank_graph_changed |= proof.entry.label.is_some();
                            linked.insert(path, proof);
                            pending.push(entries[path]);
                        }
                    }
                }
            }
            // Without a label map, blank graph names can only be
            // reconciled together when any one of them is touched.
            if blank_graph_changed && !read_blank_graphs {
                read_blank_graphs = true;
                unchanged.retain(|path, p| {
                    if p.entry.label.is_some() {
                        pending.push(entries[path]);
                        false
                    } else {
                        true
                    }
                });
            }
            if pending.is_empty() {
                break;
            }
        }
        for proof in unchanged.into_values() {
            current.remove(&proof.entry.graph_name()?);
            comparison.reuse(proof, opts)?;
        }
        if !read_blank_graphs {
            anonymous.clear();
        }
        for id in current.into_values().chain(anonymous) {
            let ground = comparison.current(snap, id, None)?;
            comparison.net.to_delete.extend(ground.into_values());
        }
        comparison.finish()
    }
}
