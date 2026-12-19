//! A snapshot-dependent proof for callers whose guards bind. Only projection
//! outputs can lose an earlier stored-fact support. Compare those graphs under
//! the two masks on the exact publication, outside all runtime locks.

use super::*;
use sparkles_core::access::{Preparation, triples::evidence::EvidenceConfig};
use sparkles_core::index::Perm;
use sparkles_core::view_contract::bridge::{
    prepare_view_read, snapshot_evidence_projection_config,
};

/// The circuit owns the mask and its preparation credit. Readers can
/// briefly pin it without making the catalog retain superseded masks.
pub(crate) struct BuildMask {
    pub(crate) view: sparkles_core::access::PreparedView,
    pub(crate) bytes: u64,
}

#[derive(Clone, Debug)]
pub(super) struct Publication {
    pub(super) version: Weak<ViewVersion>,
    stamp: crate::live::EvidenceStamp,
    principal: Option<Weak<BuildMask>>,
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
            principal: c.evidence_mask.as_ref().map(Arc::downgrade),
        })
    }

    pub(super) fn covers(
        &self,
        rt: &Runtime,
        caller: &Arc<GraphAccess>,
        view: &Arc<GraphAccess>,
        control: Control,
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
        // A hold can be released and the supporting commit collected without
        // changing either stamp. A fresh principal mask could then hide a quad
        // the published rows still disclose.
        let Some(principal) = self.principal.as_ref().and_then(Weak::upgrade) else {
            return Ok(false);
        };
        let limit = views::DEFAULT_MEMORY_BYTES;
        let budget = crate::budget::ViewBudget::new(Some(limit), rt.circuit_parent());
        let (parent, grant) = budget.handle().preparation_parent(rt.pool.as_ref())?;
        let prep = Preparation::with_parent(control, limit, parent, grant)?;
        let reader = prepare_view_read(caller, &snap, &prep)?;
        let source = principal.view.snapshot_arc();
        let target = reader.snapshot_arc();
        for policy in config.settings.policies.values() {
            prep.check()?;
            if !principal.view.allows_read_iri(&policy.output) {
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
