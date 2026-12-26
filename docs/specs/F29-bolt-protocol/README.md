# F29: Bolt v5 protocol bridge

> **Status:** implemented, with checks remaining

This spec covers a read-only Bolt v5 listener, so that Neo4j drivers, `cypher-shell` and
Neo4j Browser can query a Sparkles dataset with the openCypher subset of
[F01](../F01-cypher.md). The listener is off by default.
[Roadmap item 1791](../../ROADMAP-DETAILS.md#tier-4-worth-doing-not-urgent) holds the checks that
remain, with the .NET driver, `cypher-shell`, Neo4j Browser, a replica and a large export.
The [API guide](../../API.md#bolt) and the [usage guide](../../USAGE.md#neo4j-drivers-over-bolt)
describe the listener for users.

The bridge is the second of the three slices in
[F01's delivery sequence](../F01-cypher.md#delivery-sequence). It is one phase. Cypher
writes over Bolt wait for a separate write spec.

Read the [design](SPEC.md), its [limits](SPEC.md#11-security-and-hardening-limits), its
[acceptance examples](SPEC.md#13-acceptance-examples) and its
[delivery plan](SPEC.md#12-delivery). Its [Provenance](SPEC.md#provenance) records the
design sources, and the [Outcome](SPEC.md#outcome) records how it was built.
