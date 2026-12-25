//! The additive bounded path. Legacy read/write entry points retain their behavior.
use super::*;
use crate::access::preparation::{Buffer, Map, Text, compare_text, sort_by};
use crate::access::{Exemptions, GraphGuard, GraphRule, Preparation, PreparedView, Reservation};
use crate::store::{Delta, KeySet};
mod key;

#[derive(Clone, Copy)]
pub(crate) enum Binding {
    Reviewed,
    ReadOnly,
    ReadWrite,
}

pub(crate) enum Input<'a> {
    Legacy {
        binding: Binding,
        original: &'a GraphAccess,
        snap: &'a Arc<Snapshot>,
    },
    /// A reasoning session owns its mask. Check its binding without sharing
    /// credits or cancellation callbacks through the weak cache.
    Session {
        original: &'a GraphAccess,
        snap: &'a Arc<Snapshot>,
    },
    Rebuild {
        original: &'a GraphAccess,
        snap: &'a Arc<Snapshot>,
    },
    Selected(crate::store::bound_read_source::PreparedRead, Binding),
    Evidence {
        evidence: crate::store::BoundEvidenceView,
        policy: Arc<GraphAccess>,
        binding: Binding,
    },
    Transaction {
        txn: crate::store::bound_read_source::PreparedTxn,
        original: &'a GraphAccess,
    },
}

impl Input<'_> {
    pub(crate) fn prepare(self, preparation: &Preparation) -> Result<PreparedView> {
        self.prepare_with_policy(preparation, None)
    }

    pub(crate) fn prepare_with_policy(
        self,
        preparation: &Preparation,
        review_policy: Option<&str>,
    ) -> Result<PreparedView> {
        let binding = match &self {
            Self::Legacy { binding, .. }
            | Self::Selected(_, binding)
            | Self::Evidence { binding, .. } => *binding,
            Self::Session { .. } => Binding::ReadOnly,
            Self::Rebuild { .. } | Self::Transaction { .. } => Binding::ReadWrite,
        };
        prepare_input(self, preparation, binding, review_policy)
    }

    fn original(&self) -> &GraphAccess {
        match self {
            Self::Legacy { original, .. }
            | Self::Session { original, .. }
            | Self::Rebuild { original, .. }
            | Self::Transaction { original, .. } => original,
            Self::Selected(selected, _) => selected.policy(),
            Self::Evidence { policy, .. } => policy,
        }
    }

    fn snapshot(&self) -> &Arc<Snapshot> {
        match self {
            Self::Legacy { snap, .. } | Self::Session { snap, .. } | Self::Rebuild { snap, .. } => {
                snap
            }
            Self::Selected(selected, _) => selected.snapshot(),
            Self::Evidence { evidence, .. } => evidence.shared_snapshot(),
            Self::Transaction { txn, .. } => txn.snapshot(),
        }
    }

    fn into_owners(
        self,
    ) -> (
        Option<crate::store::bound_read_source::PreparedRead>,
        Option<crate::store::BoundEvidenceView>,
        Option<std::sync::Weak<GraphAccess>>,
        Option<crate::store::bound_read_source::PreparedTxn>,
    ) {
        match self {
            Self::Legacy { .. } | Self::Session { .. } | Self::Rebuild { .. } => {
                (None, None, None, None)
            }
            Self::Selected(selected, _) => (Some(selected.into_identity()), None, None, None),
            Self::Evidence {
                evidence, policy, ..
            } => (None, Some(evidence), Some(Arc::downgrade(&policy)), None),
            Self::Transaction { txn, .. } => (None, None, None, Some(txn)),
        }
    }
}

fn finish(
    access: Arc<GraphAccess>,
    snapshot: Arc<Snapshot>,
    held: Reservation,
    preparation: &Preparation,
    input: Input<'_>,
) -> Result<PreparedView> {
    // Binding is complete, so strict and evidence views drop their strong reference
    // to the original policy and keep only the admitted weak identity alongside any
    // source owner and reservation.
    let (selected, evidence, evidence_policy, txn) = input.into_owners();
    PreparedView::new_owned(
        access,
        snapshot,
        held,
        preparation,
        selected,
        evidence,
        evidence_policy,
        txn,
    )
}

fn prepare_input(
    input: Input<'_>,
    preparation: &Preparation,
    binding: Binding,
    review_policy: Option<&str>,
) -> Result<PreparedView> {
    let reviewed = matches!(binding, Binding::Reviewed);
    let bind_write = matches!(binding, Binding::ReadWrite);
    // Strict Store-minted, BoundEvidenceView and WriteTxn preparations never publish
    // into any base snapshot deduplication table. Controlled raw-snapshot preparations
    // use only the dedicated non-owning controlled weak table, separate from legacy
    // GraphAccess::masked slots.
    let use_controlled_cache = matches!(&input, Input::Legacy { .. });
    let original = input.original();
    let snap = input.snapshot();
    preparation.stage("preparing permission view")?;
    if matches!(&input, Input::Session { .. }) && snap.has_mask() && !original.read.undecided() {
        let source = snap
            .mask
            .as_ref()
            .and_then(|mask| mask.source)
            .filter(|base| {
                base.dataset_id == snap.dataset_id
                    && base.generation_uid == snap.generation.uid
                    && base.commit == snap.commit
            });
        original.check_binding(snap, source)?;
    } else {
        original.check_bound_snapshot(snap)?;
    }
    // For Legacy inputs, the caller owns and pays for the input snapshot. Selected,
    // Evidence and Transaction inputs already carry their own admitted reservations.
    let mut held = preparation.reserve(PreparedView::header_bytes()?)?;
    if matches!(&input, Input::Selected(..) | Input::Evidence { .. }) {
        // Strict and evidence views keep only a weak identity of the invocation's
        // original policy, so a replacement policy can be refused without extending
        // the lifetime of its contents or opaque guard providers.
        held.merge(preparation.reserve(weak_policy_bytes()?)?);
    }
    // Only the top-level graph sets are copied and bound. The rest is
    // shared, including any still-undecided nested providers.
    GuardRetention::new(preparation, &mut held)?.shared(original)?;
    let mut access = bind_policy(original, snap, preparation, bind_write, &mut held)?;
    if reviewed {
        // Bind and charge the original grants before adding the support requirement.
        let view = Arc::get_mut(&mut access).expect("freshly bound policy");
        view.read = std::mem::replace(&mut view.read, Graphs::none()).supported();
    }
    let ev_config = if access.reads_everything() {
        evidence::EvidenceConfig::None
    } else {
        snap.evidence_projection_config()
    };
    let ev_cfg = match &ev_config {
        evidence::EvidenceConfig::None => None,
        evidence::EvidenceConfig::Active(cfg) => Some(cfg),
        evidence::EvidenceConfig::Unavailable(reason) => {
            return Err(evidence::unavailable_error(reason));
        }
    };
    let ev_policy_applicable = match ev_cfg {
        Some(cfg) => cfg.has_readable_policy_output(&access, preparation)?,
        None => false,
    };
    // The projection mask below authenticates live decisions and checks all
    // evidence dependencies. Readable proposals and ordinary assertions alone
    // must never count as accepted leaves, even for unrestricted callers.
    let mut outputs = Buffer::new(preparation)?;
    if reviewed
        && matches!(input, Input::Evidence { .. })
        && let Some(cfg) = ev_cfg
    {
        for (name, policy) in &cfg.settings.policies {
            preparation.check()?;
            // Check the same grants as policy resolution before comparing
            // names. Even the budget spent checking a hidden graph must be
            // independent of whether the requested policy exists.
            if preparation.allows_named_graph_iri(&access.read, &policy.decisions)?
                && preparation.allows_named_graph_iri(&access.read, &policy.supports)?
                && preparation.allows_named_graph_iri(&access.read, &policy.output)?
                && review_policy.is_none_or(|selected| selected == name)
                && let Some(id) = preparation.lookup_iri(snap, &policy.output)?
            {
                outputs.push(id)?;
            }
        }
    }
    let mut generation = super::support::generation(&access, snap);
    if reviewed && (outputs.is_empty() || generation == Some(0)) {
        // A whole-graph denial needs no per-quad mask. In particular this
        // covers physical fallback, which has no authenticated outputs.
        let view = Arc::get_mut(&mut access).expect("freshly bound policy");
        let Graphs::Only(rule) = &mut view.read else {
            unreachable!()
        };
        let cap = rule.excluded.capacity();
        if rule.excluded.len() == cap {
            let slot = size_of::<String>() as u64;
            held.merge(preparation.reserve((cap as u64 + 1) * slot)?);
            rule.excluded.reserve_exact(1);
            drop(held.split(cap as u64 * slot));
        }
        held.merge(preparation.reserve(INFERRED_GRAPH.len() as u64)?);
        rule.excluded.push(INFERRED_GRAPH.to_owned());
        rule.supported_inferences = false;
        generation = None;
    }
    let reviewed_outputs = reviewed.then_some(&outputs[..]);
    // Class membership can reveal a denied premise even for a graph-only
    // restriction. A restricted view recomputes from its own readable inputs.
    let asserted;
    let keep_layer = reviewed && access.read.allows_named_iri(INFERRED_GRAPH);
    let snap = if snap.derived.is_some() && !access.reads_everything() && !keep_layer {
        asserted = snap.asserted();
        &asserted
    } else {
        snap
    };
    let mut hides = false;
    if let Some(rules) = &access.triples {
        for rule in &rules.rules {
            preparation.check()?;
            if !rule.read.is_all() {
                hides = true;
                break;
            }
        }
    }
    let rules = access.triples.as_ref().filter(|_| hides);
    if let Some(mask) = snap.mask.as_ref() {
        if rules.is_none() && !ev_policy_applicable && !access.read.requires_support() {
            // A policy that hides no triples keeps an existing mask, which only hides more.
            preparation.check()?;
            return finish(access, snap.clone(), held, preparation, input);
        }
        let ev_fp = ev_policy_applicable
            .then(|| ev_cfg.map(|c| c.fingerprint.as_str()))
            .flatten();
        let (key, key_held) = key::serialize_with_evidence(
            &access,
            rules.map(Arc::as_ref),
            ev_fp,
            generation,
            reviewed_outputs,
            preparation,
        )?;
        // A mask left by another policy could show triples this policy hides, so only
        // this exact policy's own mask can be returned as its prepared view.
        if !preparation.compare(&mask.key, &key)?.is_eq() {
            return Err(already_masked());
        }
        drop(key_held);
        super::support::validate(&access, snap, generation)?;
        preparation.check()?;
        return finish(access, snap.clone(), held, preparation, input);
    }
    let ev_active = match ev_cfg {
        Some(cfg) if ev_policy_applicable => {
            cfg.has_applicable_output(&access, snap, preparation)?
        }
        _ => false,
    };
    if rules.is_none() && !ev_active && !access.read.requires_support() {
        preparation.check()?;
        return finish(access, snap.clone(), held, preparation, input);
    }
    let ev_fp = ev_policy_applicable
        .then(|| ev_cfg.map(|c| c.fingerprint.as_str()))
        .flatten();
    let (key, key_held) = key::serialize_with_evidence(
        &access,
        rules.map(Arc::as_ref),
        ev_fp,
        generation,
        reviewed_outputs,
        preparation,
    )?;
    let text = crate::text::MaskTextIdentity::of(snap);
    let existing = if use_controlled_cache {
        snap.counts.prepared_mask_slot(&key, text, preparation)?
    } else {
        None
    };
    let cached = if let Some(slot) = &existing {
        let guard = preparation.lock(slot)?;
        guard.upgrade()
    } else {
        None
    };
    if let Some(cached) = cached {
        // The slot lock is already released, so an error during reservation or finish
        // can drop `cached` and evict a dead slot immediately without contention.
        // The view may outlive any other live holder, so it owns the mask's own storage.
        super::support::validate(&access, snap, generation)?;
        held.merge(preparation.reserve(mask_storage(&cached))?);
        preparation.check()?;
        return finish(access, cached, held, preparation, input);
    }
    // Build outside the slot lock. User progress and controlled provider helpers
    // never execute while this cache lock is owned. A cold race may build twice.
    let mut hidden = match rules {
        Some(rules) => hidden(&access, rules, snap, preparation)?,
        None => Buffer::new(preparation)?,
    };
    if ev_active && let Some(cfg) = ev_cfg {
        let limits = rules.map_or_else(Limits::default, |r| r.limits);
        let mut extra = Buffer::new(preparation)?;
        evidence::append_hidden(
            &access,
            &hidden,
            cfg,
            snap,
            &limits,
            preparation,
            &mut extra,
        )?;
        if !extra.is_empty() {
            if hidden.len().saturating_add(extra.len()) as u64 > limits.max_hidden {
                return Err(too_many(
                    &limits,
                    hidden.len().saturating_add(extra.len()) as u64,
                ));
            }
            for &k in extra.iter() {
                preparation.check()?;
                hidden.push(k)?;
            }
            drop(extra);
            preparation.stage("ordering permission mask")?;
            crate::access::preparation::sort_keys(&mut hidden, preparation)?;
            let mut kept = 0;
            for index in 0..hidden.len() {
                preparation.check()?;
                if kept == 0 || hidden[kept - 1] != hidden[index] {
                    hidden.swap(kept, index);
                    kept += 1;
                }
            }
            hidden.truncate(kept);
        }
    }
    super::support::filter(
        &access,
        snap,
        preparation,
        &mut hidden,
        generation,
        reviewed_outputs,
    )?;
    super::support::validate(&access, snap, generation)?;
    let (mut snapshot, derived) = apply_controlled(snap, hidden, &key, preparation)?;
    if matches!(&input, Input::Session { .. }) {
        // Still unpublished. The fixed snapshot admission covers the Arc
        // backing. Retain only the physical allocation, never the view itself.
        let hold = Arc::new(derived);
        let fresh = Arc::get_mut(&mut snapshot).expect("new session snapshot");
        fresh.delta.retain_session_mask(hold.clone());
        let mask = fresh.mask.as_mut().expect("new session mask");
        Arc::get_mut(mask)
            .expect("unshared session mask")
            .session_hold = Some(hold);
    } else {
        held.merge(derived);
    }
    preparation.check()?;
    if use_controlled_cache
        && let Some(slot) = snap
            .counts
            .cache_prepared_mask(key, text, &snapshot, preparation)?
        && let Some(mask) = &snapshot.mask
    {
        mask.attach_cache(
            &snap.counts,
            crate::sparql::stats::MaskCacheKind::Controlled,
            text,
            slot,
        );
    }
    drop(key_held);
    preparation.check()?;
    finish(access, snapshot, held, preparation, input)
}

/// Mask a retained historical snapshot for nested `ev:StoredFact` verification under
/// `access`, `preparation`, and recursion `depth`. Never populates any shared mask cache.
pub(super) fn prepare_stored_fact_snapshot(
    access: &GraphAccess,
    snap: &Arc<Snapshot>,
    preparation: &Preparation,
    depth: u8,
) -> Result<(Arc<Snapshot>, Reservation)> {
    preparation.check()?;
    // Class membership can reveal a denied premise even for a graph-only
    // restriction. A restricted view recomputes from its own readable inputs.
    let asserted;
    let snap = if snap.derived.is_some() && !access.reads_everything() {
        asserted = snap.asserted();
        &asserted
    } else {
        snap
    };
    let mut hides = false;
    if let Some(rules) = &access.triples {
        for rule in &rules.rules {
            preparation.check()?;
            if !rule.read.is_all() {
                hides = true;
                break;
            }
        }
    }
    let rules = access.triples.as_ref().filter(|_| hides);
    let ev_config = if access.reads_everything() {
        evidence::EvidenceConfig::None
    } else {
        snap.evidence_projection_config()
    };
    let ev_cfg = match &ev_config {
        evidence::EvidenceConfig::None => None,
        evidence::EvidenceConfig::Active(cfg) => Some(cfg),
        evidence::EvidenceConfig::Unavailable(reason) => {
            return Err(evidence::unavailable_error(reason));
        }
    };
    let ev_active = match ev_cfg {
        Some(cfg) => cfg.has_applicable_output(access, snap, preparation)?,
        None => false,
    };
    if rules.is_none() && !ev_active && !access.read.requires_support() {
        return Ok((snap.clone(), preparation.reserve(0)?));
    }
    let mut hid = match rules {
        Some(rules) => hidden(access, rules, snap, preparation)?,
        None => Buffer::new(preparation)?,
    };
    if ev_active && let Some(cfg) = ev_cfg {
        let limits = rules.map_or_else(Limits::default, |r| r.limits);
        let mut extra = Buffer::new(preparation)?;
        evidence::append_hidden_with_depth(
            access,
            &hid,
            cfg,
            snap,
            &limits,
            preparation,
            &mut extra,
            depth,
        )?;
        if !extra.is_empty() {
            if hid.len().saturating_add(extra.len()) as u64 > limits.max_hidden {
                return Err(too_many(
                    &limits,
                    hid.len().saturating_add(extra.len()) as u64,
                ));
            }
            for &k in extra.iter() {
                preparation.check()?;
                hid.push(k)?;
            }
            drop(extra);
            crate::access::preparation::sort_keys(&mut hid, preparation)?;
            let mut kept = 0;
            for index in 0..hid.len() {
                preparation.check()?;
                if kept == 0 || hid[kept - 1] != hid[index] {
                    hid.swap(kept, index);
                    kept += 1;
                }
            }
            hid.truncate(kept);
        }
    }
    let generation = super::support::generation(access, snap);
    super::support::filter(access, snap, preparation, &mut hid, generation, None)?;
    super::support::validate(access, snap, generation)?;
    apply_controlled(snap, hid, "", preparation)
}

fn already_masked() -> Error {
    Error::Unsupported(
        "controlled permission preparation cannot apply a policy to a snapshot masked by another policy".into(),
    )
}

/// The storage a masked snapshot owns apart from the snapshot it was made from: its
/// copied delta nodes, hidden keys, key text and the snapshot and mask headers.
fn mask_storage(snap: &Snapshot) -> u64 {
    snap.mask.as_ref().map_or(0, |mask| {
        (mask.hidden.capacity() as u64)
            .saturating_mul(32)
            .saturating_add(mask.key.capacity() as u64)
            .saturating_add(mask.retained)
            .saturating_add(SNAPSHOT_HEADERS)
    })
}

/// The allocations of a masked snapshot, its mask and their shared counters.
const SNAPSHOT_HEADERS: u64 = 4096;

fn strings_bytes(values: &Vec<String>, preparation: &Preparation) -> Result<u64> {
    let mut bytes = 64u64.saturating_add(
        (values.capacity() as u64).saturating_mul(std::mem::size_of::<String>() as u64),
    );
    for value in values {
        preparation.check()?;
        bytes = bytes
            .saturating_add(value.capacity() as u64)
            .saturating_add(64);
    }
    Ok(bytes)
}

/// The Arc allocation of a policy that a weak identity keeps after its
/// contents are dropped.
fn weak_policy_bytes() -> Result<u64> {
    let counters = std::alloc::Layout::new::<[std::sync::atomic::AtomicUsize; 2]>();
    let (layout, _) = counters
        .extend(std::alloc::Layout::new::<GraphAccess>())
        .map_err(|_| Error::invalid("policy layout overflows"))?;
    u64::try_from(layout.pad_to_align().size())
        .map_err(|_| Error::invalid("policy layout overflows"))
}

/// A single view's traversal of shared policy allocations. The identity table
/// is scratch. Only the admitted backing follows the returned view.
pub struct GuardRetention<'a> {
    preparation: &'a Preparation,
    held: &'a mut Reservation,
    seen: Map<usize, ()>,
    depth: usize,
}

impl<'a> GuardRetention<'a> {
    fn new(preparation: &'a Preparation, held: &'a mut Reservation) -> Result<Self> {
        Ok(Self {
            preparation,
            held,
            seen: Map::new(preparation)?,
            depth: 0,
        })
    }

    /// Shared controls for polling and admitting temporary work.
    pub fn preparation(&self) -> &Preparation {
        self.preparation
    }

    /// Retain owned storage, including spare capacity, until the view drops.
    pub fn charge(&mut self, bytes: u64) -> Result<()> {
        self.held.grow_by(bytes)
    }

    fn first<T: ?Sized>(&mut self, owner: &Arc<T>) -> Result<bool> {
        let address = Arc::as_ptr(owner).cast::<()>() as usize;
        Ok(self.seen.insert(address, ())?.is_none())
    }

    /// Account for a provider's embedded policy, including any shared rules
    /// already encountered elsewhere in this view. Bound recursion separately
    /// from memory so even an arbitrarily deep provider chain fails cleanly.
    pub fn policy(&mut self, access: &GraphAccess) -> Result<()> {
        if self.depth >= 64 {
            return Err(Error::Unsupported(
                "nested guard retention depth exceeded".into(),
            ));
        }
        self.depth += 1;
        for graphs in [&access.read, &access.write] {
            let bytes = self.graphs_bytes(graphs)?;
            self.charge(bytes)?;
        }
        self.shared(access)?;
        self.depth -= 1;
        Ok(())
    }

    fn shared(&mut self, access: &GraphAccess) -> Result<()> {
        let preparation = self.preparation;
        let names = &access.views.names;
        if !names.is_empty() && self.first(names)? {
            self.charge((std::mem::size_of_val(&**names) as u64).saturating_add(32))?;
            for name in names.iter() {
                self.charge(name.capacity() as u64)?;
            }
        }
        if let Some(id) = &access.views.audit_id
            && self.first(id)?
        {
            self.charge((id.len() as u64).saturating_add(32))?;
        }
        let Some(rules) = &access.triples else {
            return Ok(());
        };
        if !self.first(rules)? {
            return Ok(());
        }
        let mut bytes = 1024u64
            .saturating_add(
                (rules.rules.capacity() as u64).saturating_mul(std::mem::size_of::<Rule>() as u64),
            )
            .saturating_add(strings_bytes(&rules.caller.roles, preparation)?)
            .saturating_add(strings_bytes(&rules.caller.groups, preparation)?);
        if let Some(user) = &rules.caller.user {
            bytes = bytes.saturating_add(user.capacity() as u64);
        }
        for rule in &rules.rules {
            preparation.check()?;
            if self.first(&rule.protection)? {
                bytes = bytes.saturating_add(self.protection_bytes(&rule.protection)?);
            }
            bytes = bytes.saturating_add(self.graphs_bytes(&rule.read)?);
            bytes = bytes.saturating_add(self.graphs_bytes(&rule.write)?);
        }
        self.charge(bytes)
    }

    fn graphs_bytes(&mut self, graphs: &Graphs) -> Result<u64> {
        let preparation = self.preparation;
        let Graphs::Only(rule) = graphs else {
            return Ok(0);
        };
        let mut bytes = 512u64.saturating_add(
            (rule.guards.capacity() as u64)
                .saturating_mul(std::mem::size_of::<GraphGuard>() as u64),
        );
        for values in [&rule.iris, &rule.patterns, &rule.protected, &rule.excluded] {
            bytes = bytes.saturating_add(strings_bytes(values, preparation)?);
        }
        for guard in &rule.guards {
            preparation.check()?;
            if let Some(provider) = &guard.decide
                && self.first(&provider.0)?
            {
                let headers = std::alloc::Layout::new::<[usize; 2]>();
                let (layout, _) = headers
                    .extend(std::alloc::Layout::for_value(&*provider.0))
                    .map_err(|_| preparation.exhausted())?;
                self.charge(layout.pad_to_align().size() as u64)?;
                provider.0.retain_controlled(self)?;
            }
            bytes = bytes
                .saturating_add(guard.pattern.capacity() as u64)
                .saturating_add(128)
                .saturating_add(strings_bytes(&guard.exempt, preparation)?);
        }
        Ok(bytes)
    }

    fn protection_bytes(&mut self, protection: &Protection) -> Result<u64> {
        let preparation = self.preparation;
        let mut bytes = 1024u64.saturating_add(protection.name.capacity() as u64);
        for values in [&protection.predicates, &protection.classes]
            .into_iter()
            .flatten()
        {
            bytes = bytes.saturating_add(strings_bytes(values, preparation)?);
        }
        if let Some(graphs) = &protection.graphs {
            bytes = bytes.saturating_add(self.graphs_bytes(graphs)?);
        }
        if let Some(pattern) = &protection.pattern {
            bytes = bytes.saturating_add(pattern.capacity() as u64);
        }
        for (key, value) in &protection.prefixes {
            preparation.check()?;
            bytes = bytes
                .saturating_add(key.capacity() as u64)
                .saturating_add(value.capacity() as u64)
                .saturating_add(256);
        }
        Ok(bytes)
    }
}

fn copy_strings(
    values: &[String],
    preparation: &Preparation,
) -> Result<(Vec<String>, Reservation)> {
    let mut output = Exemptions::new(preparation)?;
    for value in values {
        output.push(value)?;
    }
    output.into_parts(preparation)
}

fn normalize_strings(values: &mut Vec<String>, preparation: &Preparation) -> Result<()> {
    sort_by(values, preparation, |a, b| compare_text(a, b, preparation))?;
    let mut kept = 0;
    for index in 0..values.len() {
        preparation.check()?;
        if kept == 0 || !compare_text(&values[kept - 1], &values[index], preparation)?.is_eq() {
            values.swap(kept, index);
            kept += 1;
        }
    }
    values.truncate(kept);
    Ok(())
}

fn compare_guards(
    a: &GraphGuard,
    b: &GraphGuard,
    preparation: &Preparation,
) -> Result<std::cmp::Ordering> {
    let order = compare_text(&a.pattern, &b.pattern, preparation)?;
    if !order.is_eq() {
        return Ok(order);
    }
    for (a, b) in a.exempt.iter().zip(&b.exempt) {
        let order = compare_text(a, b, preparation)?;
        if !order.is_eq() {
            return Ok(order);
        }
    }
    Ok(a.exempt
        .len()
        .cmp(&b.exempt.len())
        .then_with(|| a.bound_to.cmp(&b.bound_to)))
}

impl Reservation {
    /// Bind a caller-owned policy for adapters which also need graph decisions
    /// outside the read mask, for example a form with distinct write grants.
    /// Keep this reservation and the original policy through the last use of the
    /// returned alias. Only newly allocated graph sets and exemptions are charged
    /// here. The caller still owns the shared definitions. This applies no mask.
    pub fn bind_policy(
        &mut self,
        policy: &Arc<GraphAccess>,
        snap: &Arc<Snapshot>,
    ) -> Result<Arc<GraphAccess>> {
        let preparation = self.preparation().clone();
        preparation.check()?;
        policy.validate_bound_snapshot(snap)?;
        if !policy.read.undecided() && !policy.write.undecided() {
            return Ok(policy.clone());
        }
        let mut held = preparation.reserve(weak_policy_bytes()?)?;
        let access = bind_policy(policy, snap, &preparation, true, &mut held)?;
        self.merge(held);
        Ok(access)
    }
}

/// The identity of what the bound policy `access` reads at `snap`. It names the graphs,
/// the exemptions of the guards, the rules that hide triples, the caller when a rule reads
/// its attributes, and the state of the evidence projection. Two callers read the same
/// quads of a snapshot when their identities are equal.
pub(crate) fn read_identity(
    access: &GraphAccess,
    snap: &Snapshot,
    preparation: &Preparation,
) -> Result<(String, Reservation)> {
    let rules = access.triples.as_deref().filter(|rules| rules.hides());
    let evidence = snap.evidence_visibility_key();
    key::serialize_with_evidence(
        access,
        rules,
        evidence.as_deref(),
        super::support::generation(access, snap),
        None,
        preparation,
    )
}

/// [`read_identity`] of `policy` once its read guards are decided at `snap`, bound the way
/// [`GraphAccess::masked_controlled_read_only`] binds them, without preparing a mask.
pub(crate) fn bound_read_identity(
    policy: &GraphAccess,
    snap: &Arc<Snapshot>,
    preparation: &Preparation,
) -> Result<(String, Reservation)> {
    policy.check_bound_snapshot(snap)?;
    let mut held = preparation.reserve(weak_policy_bytes()?)?;
    let access = bind_policy(policy, snap, preparation, false, &mut held)?;
    read_identity(&access, snap, preparation)
}

fn bind_policy(
    original: &GraphAccess,
    snap: &Arc<Snapshot>,
    preparation: &Preparation,
    bind_write: bool,
    held: &mut Reservation,
) -> Result<Arc<GraphAccess>> {
    let normalize = original.read.undecided() || (bind_write && original.write.undecided());
    let bound = crate::access::BoundSnapshot::of(snap);
    let (read, read_held) = bind_graphs(&original.read, snap, preparation, normalize, bound)?;
    held.merge(read_held);
    let write = if bind_write {
        let (write, write_held) =
            bind_graphs(&original.write, snap, preparation, normalize, bound)?;
        held.merge(write_held);
        write
    } else {
        Graphs::none()
    };
    Ok(Arc::new(GraphAccess {
        read,
        write,
        triples: original.triples.clone(),
        views: original.views.clone(),
    }))
}

fn bind_graphs(
    graphs: &Graphs,
    snap: &Arc<Snapshot>,
    preparation: &Preparation,
    normalize: bool,
    bound: crate::access::BoundSnapshot,
) -> Result<(Graphs, Reservation)> {
    let mut held = preparation.reserve(512)?;
    let Graphs::Only(rule) = graphs else {
        return Ok((Graphs::All, held));
    };
    // Legacy binding normalizes both sides when either side is undecided.
    // With no provider on either side, preserve deliberately static ordering.
    let (iris, charge) = copy_strings(&rule.iris, preparation)?;
    held.merge(charge);
    let (patterns, charge) = copy_strings(&rule.patterns, preparation)?;
    held.merge(charge);
    let (protected, charge) = copy_strings(&rule.protected, preparation)?;
    held.merge(charge);
    let (excluded, charge) = copy_strings(&rule.excluded, preparation)?;
    held.merge(charge);
    let mut guards = Buffer::new(preparation)?;
    for guard in &rule.guards {
        preparation.check()?;
        let mut pattern = Text::new(preparation)?;
        pattern.push_str(&guard.pattern)?;
        let (pattern, charge) = pattern.finish()?;
        held.merge(charge);
        let guard_snap = crate::access::GuardSnapshot::new(snap);
        let (mut exempt, charge) = match &guard.decide {
            Some(provider) => provider
                .0
                .exempt_controlled(&guard_snap, preparation)?
                .into_parts(preparation)?,
            None => copy_strings(&guard.exempt, preparation)?,
        };
        held.merge(charge);
        if normalize {
            normalize_strings(&mut exempt, preparation)?;
        }
        let bound_to = if guard.decide.is_some() {
            Some(bound)
        } else {
            guard.bound_to
        };
        guards.push(GraphGuard {
            pattern,
            exempt,
            decide: None,
            bound_to,
        })?;
    }
    if normalize {
        sort_by(&mut guards, preparation, |a, b| {
            compare_guards(a, b, preparation)
        })?;
        let mut kept = 0;
        for index in 0..guards.len() {
            preparation.check()?;
            if kept == 0 || !compare_guards(&guards[kept - 1], &guards[index], preparation)?.is_eq()
            {
                guards.swap(kept, index);
                kept += 1;
            }
        }
        guards.truncate(kept);
    }
    let (guards, charge) = guards.into_parts();
    held.merge(charge);
    let mut rule = GraphRule {
        default_graph: rule.default_graph,
        supported_inferences: rule.supported_inferences,
        blank_nodes: rule.blank_nodes,
        iris,
        patterns,
        protected,
        excluded,
        guards,
    };
    if normalize {
        for values in [
            &mut rule.iris,
            &mut rule.patterns,
            &mut rule.protected,
            &mut rule.excluded,
        ] {
            normalize_strings(values, preparation)?;
        }
    }
    preparation.check()?;
    Ok((Graphs::Only(rule), held))
}

#[cfg(test)]
fn cache_key_with_evidence(
    access: &GraphAccess,
    rules: Option<&TripleRules>,
    evidence_fingerprint: Option<&str>,
    preparation: &Preparation,
) -> Result<(String, Reservation)> {
    key::serialize_with_evidence(access, rules, evidence_fingerprint, None, None, preparation)
}

fn closure(
    snap: &Snapshot,
    names: &[String],
    subclasses: bool,
    preparation: &Preparation,
) -> Result<Map<u64, ()>> {
    let mut classes = Map::new(preparation)?;
    let mut frontier = Buffer::new(preparation)?;
    for name in names {
        if let Some(id) = preparation.lookup_iri(snap, name)?
            && classes.insert(id.0, ())?.is_none()
        {
            frontier.push(id.0)?;
        }
    }
    if subclasses && let Some(predicate) = preparation.lookup_iri(snap, SUB_CLASS_OF)? {
        preparation.stage("preparing permission class closure")?;
        while let Some(class) = frontier.pop() {
            preparation.scan(snap, Perm::Pos, &[predicate.0, class], |quad| {
                if classes.insert(quad[0].0, ())?.is_none() {
                    frontier.push(quad[0].0)?;
                }
                Ok(true)
            })?;
        }
    }
    preparation.check()?;
    Ok(classes)
}

fn members(
    snap: &Snapshot,
    classes: &Map<u64, ()>,
    preparation: &Preparation,
) -> Result<Map<u64, ()>> {
    let mut members = Map::new(preparation)?;
    if let Some(predicate) = preparation.lookup_iri(snap, RDF_TYPE)? {
        for &class in classes.keys() {
            preparation.check()?;
            preparation.scan(snap, Perm::Pos, &[predicate.0, class], |quad| {
                members.insert(quad[0].0, ())?;
                Ok(true)
            })?;
        }
    }
    Ok(members)
}

fn predicates(
    snap: &Snapshot,
    protection: &Protection,
    preparation: &Preparation,
) -> Result<Option<Map<u64, ()>>> {
    let Some(patterns) = &protection.predicates else {
        return Ok(None);
    };
    let mut ids = Map::new(preparation)?;
    let mut wildcard = false;
    for pattern in patterns {
        preparation.check()?;
        if preparation.has_star(pattern)? {
            wildcard = true;
        } else if let Some(id) = preparation.lookup_iri(snap, pattern)? {
            ids.insert(id.0, ())?;
        }
    }
    if wildcard {
        let mut previous = None;
        preparation.scan(snap, Perm::Pso, &[], |quad| {
            if previous != Some(quad[1]) {
                previous = Some(quad[1]);
                preparation.with_iri(snap, quad[1], |iri| {
                    if let Some(iri) = iri
                        && preparation.covers_predicate(protection, iri)?
                    {
                        ids.insert(quad[1].0, ())?;
                    }
                    Ok(())
                })?;
            }
            Ok(true)
        })?;
    }
    Ok(Some(ids))
}

fn allows_blank_nodes(graphs: &Graphs) -> bool {
    match graphs {
        Graphs::All => true,
        Graphs::Only(rule) => rule.blank_nodes,
    }
}

fn is_empty_graphs(graphs: &Graphs) -> bool {
    match graphs {
        Graphs::All => false,
        Graphs::Only(rule) => {
            !rule.default_graph
                && !rule.blank_nodes
                && rule.iris.is_empty()
                && rule.patterns.is_empty()
        }
    }
}

fn exact_named_graph_ids(
    graphs: &Graphs,
    snap: &Snapshot,
    preparation: &Preparation,
) -> Result<Option<Map<u64, ()>>> {
    let Graphs::Only(rule) = graphs else {
        return Ok(None);
    };
    if !rule.patterns.is_empty() {
        return Ok(None);
    }
    let mut ids = Map::new(preparation)?;
    if rule.default_graph
        && let Some(id) = preparation.lookup_iri(snap, crate::sparql::ctx::DEFAULT_GRAPH_IRI)?
    {
        ids.insert(id.0, ())?;
    }
    for iri in &rule.iris {
        preparation.check()?;
        if preparation.allows_named_graph_iri(graphs, iri)?
            && let Some(id) = preparation.lookup_iri(snap, iri)?
        {
            ids.insert(id.0, ())?;
        }
    }
    Ok(Some(ids))
}

fn hidden(
    access: &GraphAccess,
    rules: &TripleRules,
    snap: &Arc<Snapshot>,
    preparation: &Preparation,
) -> Result<Buffer<Key>> {
    let mut hidden = Buffer::new(preparation)?;
    let mut read = Map::new(preparation)?;
    let exact_readable = exact_named_graph_ids(&access.read, snap, preparation)?;
    for rule in &rules.rules {
        preparation.check()?;
        if rule.read.is_all() {
            continue;
        }
        preparation.stage("preparing permission rule")?;
        let protection = &rule.protection;
        let predicates = predicates(snap, protection, preparation)?;
        let members = protection
            .classes
            .as_ref()
            .map(|names| {
                members(
                    snap,
                    &closure(snap, names, protection.subclasses, preparation)?,
                    preparation,
                )
            })
            .transpose()?;
        let exact_protected = match &protection.graphs {
            Some(graphs) => exact_named_graph_ids(graphs, snap, preparation)?,
            None => None,
        };
        let covers_all_named = protection.graphs.as_ref().is_none_or(Graphs::is_all);
        let rule_allows_none = is_empty_graphs(&rule.read);
        let mut by_graph = Map::new(preparation)?;
        let mut pass: Option<Pass> = None;
        let mut visit = |quad: [Id; 4]| -> Result<bool> {
            preparation.check()?;
            #[cfg(test)]
            tests::record_hidden_visit();
            let graph = quad[3];
            let hide = if let Some(&hide) = by_graph.get(&graph.0) {
                hide
            } else {
                let hide = if graph == Id::DEFAULT_GRAPH {
                    let readable = if let Some(&readable) = read.get(&graph.0) {
                        readable
                    } else {
                        let readable = access.read.default_graph();
                        read.insert(graph.0, readable)?;
                        readable
                    };
                    readable
                        && preparation.covers_graph(protection, None)?
                        && !preparation.allows(&rule.read, None)?
                } else if graph.tag() == crate::id::Tag::BNode {
                    let readable = if let Some(&readable) = read.get(&graph.0) {
                        readable
                    } else {
                        let readable = allows_blank_nodes(&access.read);
                        read.insert(graph.0, readable)?;
                        readable
                    };
                    readable
                        && protection.graphs.as_ref().is_none_or(allows_blank_nodes)
                        && !allows_blank_nodes(&rule.read)
                } else if exact_protected
                    .as_ref()
                    .is_some_and(|exact| !exact.contains_key(&graph.0))
                {
                    false
                } else {
                    let eval_hide_iri = |iri: Option<&str>| -> Result<bool> {
                        match iri {
                            Some(iri) => Ok(preparation.covers_named_graph_iri(protection, iri)?
                                && !preparation.allows_named_graph_iri(&rule.read, iri)?),
                            None => Ok(covers_all_named),
                        }
                    };
                    if let Some(&readable) = read.get(&graph.0) {
                        if !readable {
                            false
                        } else if covers_all_named && rule_allows_none {
                            true
                        } else {
                            preparation.with_iri(snap, graph, eval_hide_iri)?
                        }
                    } else if let Some(exact) = &exact_readable {
                        let readable = exact.contains_key(&graph.0);
                        read.insert(graph.0, readable)?;
                        if !readable {
                            false
                        } else if covers_all_named && rule_allows_none {
                            true
                        } else {
                            preparation.with_iri(snap, graph, eval_hide_iri)?
                        }
                    } else if access.read.is_all() {
                        read.insert(graph.0, true)?;
                        if covers_all_named && rule_allows_none {
                            true
                        } else {
                            preparation.with_iri(snap, graph, eval_hide_iri)?
                        }
                    } else {
                        let (readable, hide) = preparation.with_iri(snap, graph, |iri| {
                            let readable = match iri {
                                Some(iri) => {
                                    preparation.allows_named_graph_iri(&access.read, iri)?
                                }
                                None => false,
                            };
                            let hide = if !readable {
                                false
                            } else if covers_all_named && rule_allows_none {
                                true
                            } else {
                                eval_hide_iri(iri)?
                            };
                            Ok((readable, hide))
                        })?;
                        read.insert(graph.0, readable)?;
                        hide
                    }
                };
                by_graph.insert(graph.0, hide)?;
                hide
            };
            if hide {
                if let Some(pattern) = &protection.pattern {
                    let resolved = match &mut pass {
                        Some(pass) => pass,
                        None => pass.insert(passes(
                            snap,
                            protection,
                            pattern,
                            &rules.caller,
                            &rules.limits,
                            preparation,
                        )?),
                    };
                    if resolved.passes(&quad) {
                        return Ok(!matches!(resolved, Pass::All));
                    }
                }
                if hidden.len() as u64 >= rules.limits.max_hidden {
                    return Err(too_many(
                        &rules.limits,
                        rules.limits.max_hidden.saturating_add(1),
                    ));
                }
                hidden.push([quad[0].0, quad[1].0, quad[2].0, quad[3].0])?;
            }
            Ok(true)
        };
        match (&members, &predicates) {
            (Some(members), predicates) => {
                for &subject in members.keys() {
                    #[cfg(test)]
                    tests::record_hidden_range();
                    let mut stop = false;
                    preparation.scan(snap, Perm::Spo, &[subject], |quad| {
                        if predicates
                            .as_ref()
                            .is_none_or(|ids| ids.contains_key(&quad[1].0))
                            && !visit(quad)?
                        {
                            stop = true;
                            return Ok(false);
                        }
                        Ok(true)
                    })?;
                    if stop {
                        break;
                    }
                }
            }
            (None, Some(predicates)) => {
                for &predicate in predicates.keys() {
                    #[cfg(test)]
                    tests::record_hidden_range();
                    let mut stop = false;
                    preparation.scan(snap, Perm::Pso, &[predicate], |quad| {
                        if !visit(quad)? {
                            stop = true;
                            return Ok(false);
                        }
                        Ok(true)
                    })?;
                    if stop {
                        break;
                    }
                }
            }
            (None, None) => {
                #[cfg(test)]
                tests::record_hidden_range();
                preparation.scan(snap, Perm::Gspo, &[], &mut visit)?;
            }
        }
    }
    preparation.stage("ordering permission mask")?;
    crate::access::preparation::sort_keys(&mut hidden, preparation)?;
    let mut kept = 0;
    for index in 0..hidden.len() {
        preparation.check()?;
        if kept == 0 || hidden[kept - 1] != hidden[index] {
            hidden.swap(kept, index);
            kept += 1;
        }
    }
    hidden.truncate(kept);
    Ok(hidden)
}

/// The solutions of a protection's pattern, as [`super::Passes`] holds them for the
/// legacy path, in a map charged to the preparation.
enum Pass {
    All,
    None,
    Keys {
        cols: [bool; 3],
        set: Map<[u64; 3], ()>,
    },
}

impl Pass {
    fn passes(&self, quad: &[Id; 4]) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::Keys { cols, set } => {
                let mut key = [0; 3];
                for (index, on) in cols.iter().enumerate() {
                    if *on {
                        key[index] = quad[index].0;
                    }
                }
                set.contains_key(&key)
            }
        }
    }
}

/// Write the query of [`pattern_query`] into charged text: the same prefixes, the
/// same projection and the caller's values as escaped literals. `None` when the caller
/// lacks an attribute the pattern uses, so the pattern matches nothing.
fn pattern_text(
    text: &mut Text,
    protection: &Protection,
    pattern: &str,
    caller: &Caller,
    preparation: &Preparation,
) -> Result<Option<[bool; 3]>> {
    for (prefix, iri) in &protection.prefixes {
        for part in ["PREFIX ", prefix, ": <", iri, ">\n"] {
            text.push_str(part)?;
        }
    }
    let used = |var: &str| -> Result<bool> {
        let bytes = pattern.as_bytes();
        for (at, byte) in bytes.iter().enumerate() {
            if at.is_multiple_of(4096) {
                preparation.check()?;
            }
            if matches!(byte, b'?' | b'$')
                && bytes[at + 1..].starts_with(var.as_bytes())
                && !bytes
                    .get(at + 1 + var.len())
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
            {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let subject = if used("this")? { "this" } else { "s" };
    let cols = [used(subject)?, used("p")?, used("o")?];
    text.push_str("SELECT DISTINCT")?;
    for (on, var) in cols.iter().zip([subject, "p", "o"]) {
        if *on {
            text.push_str(" ?")?;
            text.push_str(var)?;
        }
    }
    if !cols.iter().any(|on| *on) {
        text.push_str(" (1 AS ?any)")?;
    }
    text.push_str(" WHERE {\n")?;
    let user = caller.user.as_slice();
    for (var, values) in [
        ("user", user),
        ("role", caller.roles.as_slice()),
        ("group", caller.groups.as_slice()),
    ] {
        if !used(var)? {
            continue;
        }
        if values.is_empty() {
            return Ok(None);
        }
        text.push_str("  VALUES ?")?;
        text.push_str(var)?;
        text.push_str(" { ")?;
        for (at, value) in values.iter().enumerate() {
            if at != 0 {
                text.push_str(" ")?;
            }
            push_literal(text, value, preparation)?;
        }
        text.push_str(" }\n")?;
    }
    text.push_str("  { ")?;
    text.push_str(pattern)?;
    text.push_str("\n  }\n}")?;
    Ok(Some(cols))
}

/// A simple literal in SPARQL syntax, with runs of plain characters copied whole.
fn push_literal(text: &mut Text, value: &str, preparation: &Preparation) -> Result<()> {
    text.push_str("\"")?;
    let mut start = 0;
    for (index, (at, c)) in value.char_indices().enumerate() {
        if index.is_multiple_of(1024) {
            preparation.check()?;
        }
        let escaped = match c {
            '"' => "\\\"",
            '\\' => "\\\\",
            '\n' => "\\n",
            '\r' => "\\r",
            '\t' => "\\t",
            c if c.is_control() => "",
            _ => continue,
        };
        text.push_str(&value[start..at])?;
        if escaped.is_empty() {
            let mut code = [0u8; 6];
            let code = hex_escape(c, &mut code);
            text.push_str(code)?;
        } else {
            text.push_str(escaped)?;
        }
        start = at + c.len_utf8();
    }
    text.push_str(&value[start..])?;
    text.push_str("\"")
}

/// The `\uXXXX` escape of a control character, which is always below U+10000.
fn hex_escape(c: char, out: &mut [u8; 6]) -> &str {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let code = c as u32;
    out[0] = b'\\';
    out[1] = b'u';
    for (at, shift) in [12, 8, 4, 0].into_iter().enumerate() {
        out[2 + at] = HEX[((code >> shift) & 0xF) as usize];
    }
    std::str::from_utf8(out).expect("ASCII escape")
}

/// Evaluate a protection's pattern as [`super::passes`] does, with every graph merged
/// into the default graph by graph ID and `GRAPH` for the named ones. The query text,
/// the default graph ID set and the pattern's query are charged to `preparation`, and
/// the query runs under its controls on the unmasked snapshot without copying graph IRIs.
fn passes(
    snap: &Arc<Snapshot>,
    protection: &Protection,
    pattern: &str,
    caller: &Caller,
    limits: &Limits,
    preparation: &Preparation,
) -> Result<Pass> {
    preparation.check()?;
    let mut text = Text::new(preparation)?;
    let Some(cols) = pattern_text(&mut text, protection, pattern, caller, preparation)? else {
        return Ok(Pass::None);
    };
    let (text, _text_held) = text.finish()?;
    let _setup = preparation.reserve(2048)?;
    let opts = crate::sparql::QueryOptions {
        max_rows: Some(usize::try_from(limits.max_pattern_rows).unwrap_or(usize::MAX)),
        ..preparation.nested_query_options()
    };
    let rows_refused = |requested| {
        Error::BudgetExceeded(Budget {
            kind: BudgetKind::Rows,
            limit: limits.max_pattern_rows,
            requested,
        })
    };
    let view = GraphAccess::all().masked_controlled(snap, preparation)?;
    let mut longest_prefix = 0;
    for iri in protection.prefixes.values() {
        preparation.check()?;
        longest_prefix = longest_prefix.max(iri.len());
    }
    crate::sparql::query_prepared_pattern_source(
        view.read_source(),
        &text,
        longest_prefix,
        &opts,
        |result| {
            let table = result.table();
            if table.len() as u64 > limits.max_pattern_rows {
                return Err(rows_refused(table.len() as u64));
            }
            if !cols.iter().any(|on| *on) {
                return Ok(if table.is_empty() {
                    Pass::None
                } else {
                    Pass::All
                });
            }
            let mut set = Map::new(preparation)?;
            for row in 0..table.len() {
                preparation.check()?;
                let mut key = [0; 3];
                let mut column = 0;
                for (index, on) in cols.iter().enumerate() {
                    if *on {
                        key[index] = table.get(row, column)?.0;
                        column += 1;
                    }
                }
                set.insert(key, ())?;
            }
            Ok(Pass::Keys { cols, set })
        },
    )
    .map_err(|error| match error {
        Error::BudgetExceeded(Budget {
            kind: BudgetKind::Rows,
            ..
        }) => rows_refused(limits.max_pattern_rows.saturating_add(1)),
        // The policy name and syntax diagnostic can both be arbitrarily
        // large. Do not copy them after releasing the parser reservation.
        Error::SparqlSyntax(_) => Error::invalid("invalid protection pattern syntax"),
        error => error,
    })
}

/// Lower the predicate statistics for the hidden quads the delta had inserted, by
/// predicate with their distinct subjects and objects, as the legacy path does.
fn forget_removed(
    delta: &mut Delta,
    hidden: &[Key],
    inserted: &[bool],
    preparation: &Preparation,
    check: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let mut by_subject = Buffer::new(preparation)?;
    let mut by_object = Buffer::new(preparation)?;
    for (at, (key, &was_inserted)) in hidden.iter().zip(inserted).enumerate() {
        if at.is_multiple_of(1024) {
            check()?;
        }
        if was_inserted {
            let [s, p, o, _] = *key;
            by_subject.push([p, s, o, 0])?;
            by_object.push([p, o, s, 0])?;
        }
    }
    crate::access::preparation::sort_keys(&mut by_subject, preparation)?;
    crate::access::preparation::sort_keys(&mut by_object, preparation)?;
    let mut subjects = Buffer::new(preparation)?;
    let mut objects = Buffer::new(preparation)?;
    let (mut a, mut b) = (0, 0);
    while a < by_subject.len() {
        check()?;
        let p = by_subject[a][0];
        let start = a;
        subjects.truncate(0);
        while a < by_subject.len() && by_subject[a][0] == p {
            if a.is_multiple_of(1024) {
                check()?;
            }
            if subjects.last() != Some(&by_subject[a][1]) {
                subjects.push(by_subject[a][1])?;
            }
            a += 1;
        }
        objects.truncate(0);
        while b < by_object.len() && by_object[b][0] == p {
            if b.is_multiple_of(1024) {
                check()?;
            }
            if objects.last() != Some(&by_object[b][1]) {
                objects.push(by_object[b][1])?;
            }
            b += 1;
        }
        delta.forget_removed(p, (a - start) as u64, &subjects, &objects, check)?;
    }
    check()
}

/// One extra level covers a root split during a batch.
fn permutation_mutation_bound(ins: &KeySet, del: &KeySet) -> u64 {
    ins.mutation_bound()
        .max(del.mutation_bound())
        .saturating_add(KeySet::level_bound())
}

/// The budget observation can become stale before a concurrent reservation.
fn reserve_mutation_batch(
    preparation: &Preparation,
    owned: &Reservation,
    bound: u64,
    writers: u64,
    max_batch: usize,
) -> Result<(usize, Reservation)> {
    let room = preparation.available_room();
    // Size the batch against the retained charge and a fraction of current headroom.
    let share = (owned.bytes() / 4).max(room / 8 / writers).min(room);
    let mut batch = usize::try_from(share / bound)
        .unwrap_or(usize::MAX)
        .clamp(1, max_batch);
    loop {
        match preparation.reserve(bound.saturating_mul(batch as u64)) {
            Ok(held) => return Ok((batch, held)),
            Err(Error::BudgetExceeded(_)) if batch > 1 => batch /= 2,
            Err(error) => return Err(error),
        }
    }
}

/// Hide `hidden` in one permutation: remove the keys the delta inserted and add the
/// others to its deletions. Returns the admission of the nodes the writes allocated.
fn write_permutation(
    perm: Perm,
    ins: &mut KeySet,
    del: &mut KeySet,
    hidden: &[Key],
    inserted: &[bool],
    preparation: &Preparation,
    owned: &mut Reservation,
) -> Result<()> {
    // `owned` belongs to the caller, which keeps it until the sets these writes change
    // are dropped. A refused or interrupted batch keeps its whole admission there too,
    // so no other writer can reuse the allowance of nodes that are still alive.
    let mut at = 0;
    while at < hidden.len() {
        let bound = permutation_mutation_bound(ins, del);
        let (batch, mut headroom) = reserve_mutation_batch(
            preparation,
            owned,
            bound,
            Perm::ALL.len() as u64,
            (hidden.len() - at).min(4096),
        )?;
        let mut allocated = 0u64;
        let written = (at..at + batch).try_for_each(|index| {
            if index.is_multiple_of(64) {
                preparation.check()?;
            }
            let key = perm.to_key(&Perm::Spo.to_quad(&hidden[index]));
            if inserted[index] {
                ins.remove_metered(&key, &mut allocated);
            } else {
                del.insert_metered(key, &mut allocated);
            }
            Ok(())
        });
        let grown = written.and_then(|()| headroom.grow_to(allocated));
        if grown.is_ok() {
            headroom.release_to(allocated);
        }
        owned.merge(headroom);
        grown?;
        at += batch;
    }
    preparation.check()
}

/// Remove hidden inserted `rdf:reifies` quads from `delta.reifiers_ins`, admitting
/// every copied path under `preparation` before mutating the persistent tree.
fn write_reifiers(
    generation: &crate::store::Generation,
    reifiers_ins: &mut KeySet,
    hidden: &[Key],
    inserted: &[bool],
    preparation: &Preparation,
    owned: &mut Reservation,
) -> Result<()> {
    if reifiers_ins.is_empty() {
        return Ok(());
    }
    const MAX_BATCH: usize = 64;
    let mut pending = [[0u64; 4]; MAX_BATCH];
    let mut count = 0usize;
    let flush = |pending: &[Key],
                 reifiers_ins: &mut KeySet,
                 preparation: &Preparation,
                 owned: &mut Reservation|
     -> Result<()> {
        let mut at = 0;
        while at < pending.len() {
            let bound = reifiers_ins
                .mutation_bound()
                .saturating_add(KeySet::level_bound());
            let (batch, mut headroom) =
                reserve_mutation_batch(preparation, owned, bound, 1, pending.len() - at)?;
            let mut allocated = 0u64;
            for key in &pending[at..at + batch] {
                reifiers_ins.remove_metered(key, &mut allocated);
            }
            let grown = headroom.grow_to(allocated);
            if grown.is_ok() {
                headroom.release_to(allocated);
            }
            owned.merge(headroom);
            grown?;
            at += batch;
        }
        Ok(())
    };
    for (index, key) in hidden.iter().enumerate() {
        if index.is_multiple_of(64) {
            preparation.check()?;
        }
        if !inserted[index] {
            continue;
        }
        let quad = Perm::Spo.to_quad(key);
        let Some((hs, ho)) =
            generation.is_rdf_reifies_triple_prepared(quad[1], quad[2], preparation)?
        else {
            continue;
        };
        for h in [hs, ho].into_iter().flatten() {
            let reifier_key = [quad[3].0, h, quad[0].0, quad[2].0];
            if !reifiers_ins.contains(&reifier_key) {
                continue;
            }
            pending[count] = reifier_key;
            count += 1;
            if count == MAX_BATCH {
                flush(&pending[..count], reifiers_ins, preparation, owned)?;
                count = 0;
            }
        }
    }
    if count > 0 {
        flush(&pending[..count], reifiers_ins, preparation, owned)?;
    }
    preparation.check()
}

fn apply_controlled(
    snap: &Snapshot,
    hidden: Buffer<Key>,
    key: &str,
    preparation: &Preparation,
) -> Result<(Arc<Snapshot>, Reservation)> {
    preparation.stage("applying permission mask")?;
    let mut held = preparation.reserve(SNAPSHOT_HEADERS)?;
    // The clone shares every node of the input delta, and hiding quads copies the
    // nodes on their paths. Each batch of key-set writes is admitted at an upper bound
    // before it runs and then keeps only the bytes it allocated, so the view is charged
    // for the nodes it owns and the cap holds at the peak of every batch.
    // A layer row never belongs in the asserted delta. Keep its key in
    // the complete mask for the shared layer's seeks and range counts.
    let all_hidden = hidden;
    let mut physical = Buffer::new(preparation)?;
    let hidden = if let Some(layer) = snap.derived_layer() {
        for key in all_hidden.iter() {
            preparation.check()?;
            if key[3] != layer.graph().0 {
                physical.push(*key)?;
            }
        }
        &physical
    } else {
        &all_hidden
    };
    let removed = (all_hidden.len() - hidden.len()) as u64;
    let mut inserted = Buffer::new(preparation)?;
    for key in hidden.iter() {
        inserted.push(snap.delta.ins[Perm::Spo.index()].contains(key))?;
    }
    let mut predicates = preparation.reserve(0)?;
    if inserted.iter().any(|&i| i) {
        // the statistics map is persistent too, and cannot copy more than its nodes
        predicates.merge(preparation.reserve(snap.delta.predicate_bytes_bound())?);
    }
    let mut copies = Perm::ALL
        .iter()
        .map(|_| preparation.reserve(0))
        .collect::<Result<Vec<_>>>()?;
    let mut reifiers_owned = preparation.reserve(0)?;
    // Declared after the reservations, so an early return drops the copied nodes
    // before it releases their admission.
    let mut delta = snap.delta.clone();
    let parallel_headroom = delta
        .ins
        .iter()
        .zip(&delta.del)
        .fold(0u64, |sum, (ins, del)| {
            sum.saturating_add(permutation_mutation_bound(ins, del))
        });
    let write = |delta: &mut Delta, copies: &mut [Reservation], parallel| {
        let write_one = |((perm, (ins, del)), owned)| {
            write_permutation(perm, ins, del, hidden, &inserted, preparation, owned)
        };
        if parallel {
            use rayon::prelude::*;
            Perm::ALL
                .into_par_iter()
                .zip(delta.ins.par_iter_mut().zip(delta.del.par_iter_mut()))
                .zip(copies.par_iter_mut())
                .map(write_one)
                .collect::<Result<()>>()
        } else {
            Perm::ALL
                .into_iter()
                .zip(delta.ins.iter_mut().zip(delta.del.iter_mut()))
                .zip(copies)
                .try_for_each(write_one)
        }
    };
    // The first batch can fit concurrently even when later batches cannot. Wait for
    // the parallel writers to stop and drop their copied nodes before releasing their
    // reservations. Serial writers can then reuse the same transient headroom.
    let parallel = !hidden.is_empty() && parallel_headroom <= preparation.available_room();
    match write(&mut delta, &mut copies, parallel) {
        Err(Error::BudgetExceeded(_)) if parallel => {
            delta = snap.delta.clone();
            for copy in &mut copies {
                copy.release_to(0);
            }
            write(&mut delta, &mut copies, false)?;
        }
        result => result?,
    }
    write_reifiers(
        &snap.generation,
        &mut delta.reifiers_ins,
        hidden,
        &inserted,
        preparation,
        &mut reifiers_owned,
    )?;
    forget_removed(&mut delta, hidden, &inserted, preparation, &mut || {
        preparation.check()
    })?;
    drop(inserted);
    for copy in copies {
        held.merge(copy);
    }
    held.merge(reifiers_owned);
    held.merge(predicates);
    let retained = held.bytes().saturating_sub(SNAPSHOT_HEADERS);
    let mut text = Text::new(preparation)?;
    text.push_str(key)?;
    let (key, charge) = text.finish()?;
    held.merge(charge);
    let (hidden, charge) = all_hidden.into_parts();
    held.merge(charge);
    preparation.check()?;
    let mask = Arc::new(Mask {
        source: Some(crate::access::BoundSnapshot::of(snap)),
        id: MASK_IDS.fetch_add(1, Ordering::Relaxed),
        key,
        hidden,
        retained,
        #[cfg(feature = "text")]
        text_delta: Mask::text_delta(snap),
        cache_link: std::sync::OnceLock::new(),
        session_hold: None,
    });
    let derived = snap.derived_layer().and_then(|layer| {
        (removed < layer.len()).then(|| Arc::new(layer.masked(mask.clone(), removed)))
    });
    let snapshot = Arc::new(Snapshot {
        delta,
        counts: Default::default(),
        derived,
        mask: Some(mask),
        ..snap.clone()
    });
    Ok((snapshot, held))
}

#[cfg(test)]
#[path = "controlled_tests.rs"]
mod tests;
