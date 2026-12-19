//! A snapshot-dependent proof for callers whose guards bind. Only projection
//! outputs can lose an earlier stored-fact support. Compare those graphs under
//! the two masks on the exact publication, outside all runtime locks.

use super::*;
use sparkles_core::access::{Preparation, triples::evidence::EvidenceConfig};
use sparkles_core::index::Perm;
use sparkles_core::view_contract::bridge::{
    prepare_view_read, snapshot_evidence_projection_config,
};

#[derive(Clone, Debug)]
pub(super) struct Publication {
    pub(super) version: Weak<ViewVersion>,
    stamp: crate::live::EvidenceStamp,
}

pub(crate) fn patterned(a: &GraphAccess) -> bool {
    a.triples.as_ref().is_some_and(|t| {
        t.rules
            .iter()
            .any(|r| !r.read.is_all() && r.protection.pattern.is_some())
    })
}

impl Publication {
    pub(super) fn capture(c: &Circuit) -> Option<Self> {
        if !c.access.as_deref().is_some_and(patterned) {
            return None;
        }
        Some(Self {
            version: Arc::downgrade(c.version.as_ref()?),
            stamp: c.evidence_stamp(),
        })
    }

    pub(super) fn covers(
        &self,
        rt: &Runtime,
        caller: &Arc<GraphAccess>,
        view: &Arc<GraphAccess>,
        deadline: Option<Instant>,
    ) -> Result<bool> {
        let Some(version) = self.version.upgrade() else {
            return Ok(false);
        };
        let snap = version.snap.pin_live_evidence();
        if snap.commit != version.commit
            || snap.has_mask()
            || snap.managed_generation() != self.stamp.managed_gen
            || snap.evidence_visibility_key() != self.stamp.key
        {
            return Ok(false);
        }
        caller.validate_bound_snapshot(&snap)?;
        let config = match snapshot_evidence_projection_config(&snap) {
            EvidenceConfig::None => return Ok(true),
            EvidenceConfig::Unavailable(_) => return Ok(false),
            EvidenceConfig::Active(cfg) => cfg,
        };
        let view = view.settled();
        if !config.has_readable_policy_output_uncontrolled(&view) {
            return Ok(true);
        }
        // Re-evaluation is a proof only for a repeatable principal mask.
        if view.triples.as_ref().is_some_and(|t| {
            t.rules
                .iter()
                .any(|r| !r.read.is_all() && !super::contain::stable(&r.protection, &t.caller))
        }) {
            return Ok(false);
        }
        let mut control = rt.control();
        if let Some(d) = deadline {
            control.deadline = Some(control.deadline.map_or(d, |limit| limit.min(d)));
        }
        let limit = views::DEFAULT_MEMORY_BYTES;
        let budget = crate::budget::ViewBudget::new(Some(limit), rt.circuit_parent());
        let (parent, grant) = budget.handle().preparation_parent(rt.pool.as_ref())?;
        let prep = Preparation::with_parent(control, limit, parent, grant)?;
        let principal = prepare_view_read(&view, &snap, &prep)?;
        let reader = prepare_view_read(caller, &snap, &prep)?;
        let source = principal.snapshot_arc();
        let target = reader.snapshot_arc();
        for policy in config.settings.policies.values() {
            prep.check()?;
            if !principal.allows_read_iri(&policy.output) {
                continue;
            }
            let Some(id) = prep.lookup_iri(&source, &policy.output)? else {
                continue;
            };
            let mut contained = true;
            prep.scan(&source, Perm::Gspo, &[id.0], |quad| {
                contained =
                    reader.allows_read_iri(&policy.output) && prep.contains(&target, &quad)?;
                Ok(contained)
            })?;
            if !contained {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
