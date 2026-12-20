# A01: Shared entity representation, convergence and evolution

> **Status:** implemented

A01 defines the shared entity representation profile (item 396, complete). Versioned
profile resources, independent acceptance fixtures, bounded offline replay and managed
integration over live C25, C27, C26 and F22 records are available.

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
