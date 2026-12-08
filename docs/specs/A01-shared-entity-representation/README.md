# A01: Shared entity representation, convergence and evolution

> **Status:** implemented in part

A01 defines roadmap item 396. Versioned profile resources, independent acceptance
fixtures and bounded private offline replay are available; managed integration remains.

The application profile separates source descriptions from domain entities and makes
identity resolution, qualified relationships and changes reproducible. It reuses C25
claims and review decisions and C27 temporal records. It introduces no new storage
format, logical equality machinery or managed-write authority.

Phase 1 provides versioned vocabulary, shapes, fixed fixtures and eight competency
queries through `sparkles::shared_entity::profile(1)`.
Phase 2 provides bounded offline reference replay and selected fixture mappings. Phase 3
integrates the profile with the actual shared evidence, temporal, durable execution
and analysis runtimes after their required contracts pass acceptance.

Read the [design and acceptance](SPEC.md), its [Outcome](SPEC.md#outcome) and
[Provenance](SPEC.md#provenance). Current runtime capabilities are described in the
[evidence guide](../../ai/graphrag-and-ingestion.md#evidence-profile) and
[valid-time guide](../../ai/graphrag-and-ingestion.md#valid-time-profile).
