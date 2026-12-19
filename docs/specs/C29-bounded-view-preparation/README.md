# C29: Bounded preparation of read views

> **Status:** implemented through Phase 3

This design adds request-scoped limits while preparing historical snapshots and
permission-filtered views. It preserves the selected state and the caller's exact
policy when replay, caches or derived masks need substantial work.

Phase 1 provides capped Store snapshots and trusted Dataset history handles, including
retained branch origins. Phase 2 adds bounded protection patterns, permission masks
and controlled guard providers. Phase 3 shares the request allowance across guarded
queries and form readers as well as exact evidence references. The Outcome describes
the scope of retained storage and the preparation cost diagnostics.

Read the [design and acceptance](SPEC.md). Its [Outcome](SPEC.md#outcome) records the
delivery boundary, and its [Provenance](SPEC.md#provenance) records the design sources.
