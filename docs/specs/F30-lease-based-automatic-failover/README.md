# F30: Lease-based automatic primary failover

> **Status:** specified (0.2.0)

This spec defines opt-in automatic primary failover for a persistent dataset's `main`
branch using a compare-and-swap external lease, monotonic fencing epochs, bounded
asynchronous loss and optional zero-loss semi-synchronous follower receipts. It builds on
the replication architecture in [F10 §13](../F10-replication.md#13-replication-and-high-availability-design)
and the formal verification gate in [X20](../X20-formal-verification/README.md).
[Roadmap item 1821](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation)
tracks delivery for `0.2.0` alongside [item 66](../../ROADMAP-DETAILS.md#tier-6-later-operational-completion).

| Phase | Scope | Status |
|---|---|---|
| 1 | `LeaseBackend` contract (S3 and Kubernetes adapters), HA WAL and checkpoint formats, closed-by-default writer permit and `formal/PrimaryFailover.tla` X20 model with seeded counterexamples and live trace replay | specified |
| 2 | Automatic candidate election, freeze and recovery RPCs, hard-fence exclusion proofs, bounded-RPO backpressure (`ha.max_loss_commits`), demotion and retained divergence salvage | specified |
| 3 | Helm chart HA values and primary-label controller, Kustomize overlay, NixOS module HA options, `/$/live`, `/$/ready/member` and `/$/health/primary` probes, metrics and operator recovery drills | specified |
| 4 | Optional semi-synchronous receipts (`--replication-sync=1` and `--replication-sync=quorum`) delivering zero RPO for acknowledged commits over the same ordered stream and fencing contract | specified |

The `LeaseBackend` interface stays storage-agnostic so an optional embedded Raft or
external etcd linearizable consensus backend (Option B) can plug into the same CAS,
fencing epoch and `PrimaryFailover.tla` safety model in `0.3.0+` without altering on-disk
formats or failover semantics.

Read the [design](SPEC.md), its [protocol and fencing rules](SPEC.md#protocol), its
[mandatory X20 model](SPEC.md#mandatory-x20-model) and its
[implementation phases](SPEC.md#implementation-phases-for-020). Its
[Provenance](SPEC.md#provenance) records the design sources, and the
[replication guide](../../deploy/backup-and-replication.md#replication) covers the
current manual replication workflow.
