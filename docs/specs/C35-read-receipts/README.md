# C35: Read receipts

> **Status:** implemented in part (Phase 1)

A read receipt says which dataset, branch and commit an answer came from, which facts and
reasoning it used, whether it is whole and which limits applied. The engine, the HTTP
description and the web UI share one versioned shape.

| Phase | Scope | Status |
|---|---|---|
| 1 | The version 1 envelope as a Rust type, an OpenAPI schema and generated TypeScript type, with the web UI's receipt reader and read states | implemented |
| 2 | Servers return receipts for reads, and the web UI's pages use them | specified |
| 3 | The reserved members receive values | specified |

[Roadmap item 1767](../../ROADMAP-DETAILS.md#tier-5-backlog) tracks Phases 2 and 3. Read
the [design](SPEC.md), its [Outcome](SPEC.md#outcome) and the
[API reference](../../API.md#read-receipts).
