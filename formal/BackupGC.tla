---------------------------- MODULE BackupGC ----------------------------
EXTENDS Naturals

CONSTANT SkipLease
VARIABLES blobs, retained, writer, reader, phase, candidates, ttl

\* Three content addresses. Each manifest names one address. A writer
\* holds a shared lease from upload (or reuse) through publication. A
\* reader can outlive the manifest. Zero denotes an absent shared lease.
Keys == 1..3
Init ==
    /\ blobs = {}
    /\ retained = {}
    /\ writer = 0
    /\ reader = 0
    /\ phase = "idle"
    /\ candidates = {}
    /\ ttl = 0

Upload ==
    /\ ttl = 0 /\ writer = 0
    /\ \E k \in Keys :
          /\ writer' = k
          /\ blobs' = blobs \cup {k}
    /\ UNCHANGED <<retained, reader, phase, candidates, ttl>>

Publish ==
    /\ writer # 0
    /\ retained' = retained \cup {writer}
    /\ writer' = 0
    /\ UNCHANGED <<blobs, reader, phase, candidates, ttl>>

LoseWriter ==
    /\ writer # 0
    /\ writer' = 0
    /\ UNCHANGED <<blobs, retained, reader, phase, candidates, ttl>>

Pin ==
    /\ ttl = 0 /\ reader = 0
    /\ reader' \in retained
    /\ UNCHANGED <<blobs, retained, writer, phase, candidates, ttl>>

Unpin ==
    /\ reader # 0
    /\ reader' = 0
    /\ UNCHANGED <<blobs, retained, writer, phase, candidates, ttl>>

Prune ==
    /\ ttl = 0
    /\ \E k \in retained : retained' = retained \ {k}
    /\ UNCHANGED <<blobs, writer, reader, phase, candidates, ttl>>

\* The shared mark admits every orphan (zero grace). A writer can
\* publish before the exclusive re-list, including by reusing a blob.
Mark ==
    /\ phase = "idle"
    /\ candidates' = blobs \ retained
    /\ phase' = "marked"
    /\ UNCHANGED <<blobs, retained, writer, reader, ttl>>

Acquire ==
    /\ phase = "marked" /\ reader = 0 /\ writer = 0
    /\ ttl' = 2
    /\ phase' = "sweep"
    /\ candidates' = candidates \ retained
    /\ UNCHANGED <<blobs, retained, writer, reader>>

Tick ==
    /\ ttl > 0
    /\ ttl' = ttl - 1
    /\ UNCHANGED <<blobs, retained, writer, reader, phase, candidates>>

Renew ==
    /\ ttl = 1
    /\ ttl' = 2
    /\ UNCHANGED <<blobs, retained, writer, reader, phase, candidates>>

Break ==
    /\ ttl > 0
    /\ ttl' = 0
    /\ UNCHANGED <<blobs, retained, writer, reader, phase, candidates>>

\* One backend request per step. A lost sweep retains its local list.
Delete ==
    /\ phase = "sweep"
    /\ ttl > 0 \/ SkipLease
    /\ \E k \in candidates :
          /\ blobs' = blobs \ {k}
          /\ candidates' = candidates \ {k}
    /\ UNCHANGED <<retained, writer, reader, phase, ttl>>

Abort ==
    /\ phase = "sweep" /\ ttl = 0
    /\ phase' = "idle"
    /\ candidates' = {}
    /\ UNCHANGED <<blobs, retained, writer, reader, ttl>>

Finish ==
    /\ phase = "sweep" /\ ttl > 0 /\ candidates = {}
    /\ phase' = "idle"
    /\ ttl' = 0
    /\ UNCHANGED <<blobs, retained, writer, reader, candidates>>

Next == Upload \/ Publish \/ LoseWriter \/ Pin \/ Unpin \/ Prune \/ Mark
        \/ Acquire \/ Tick \/ Renew \/ Break \/ Delete \/ Abort \/ Finish

LiveChunks ==
    /\ retained \subseteq blobs
    /\ writer # 0 => writer \in blobs
    /\ reader # 0 => reader \in blobs
=============================================================================
