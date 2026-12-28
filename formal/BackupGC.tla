---------------------------- MODULE BackupGC ----------------------------
EXTENDS Naturals

CONSTANTS SkipLease, SkipRetirement
VARIABLES blobs, retained, writer, reader, phase, candidates, ttl, retired, target, pending

\* Three content addresses. Each manifest names one address. A writer
\* holds a shared lease from upload (or reuse) through publication. A
\* reader can outlive the manifest. Zero denotes an absent shared lease.
\* Address 4 is the second generation of content 2. Bound the other
\* contents to one generation each. A retired address is never allocated
\* again, even if a retry outlives its original delete response.
Keys == (IF 2 \in retired THEN 1..4 ELSE 1..3) \ retired
Init ==
    /\ blobs = {}
    /\ retained = {}
    /\ writer = 0
    /\ reader = 0
    /\ phase = "idle"
    /\ candidates = {}
    /\ ttl = 0
    /\ retired = {}
    /\ target = 0
    /\ pending = FALSE

Upload ==
    /\ ttl = 0 /\ writer = 0
    /\ \E k \in Keys :
          /\ writer' = k
          /\ blobs' = blobs \cup {k}
    /\ UNCHANGED <<retained, reader, phase, candidates, ttl, retired, target, pending>>

Publish ==
    /\ writer # 0
    /\ retained' = retained \cup {writer}
    /\ writer' = 0
    /\ UNCHANGED <<blobs, reader, phase, candidates, ttl, retired, target, pending>>

LoseWriter ==
    /\ writer # 0
    /\ writer' = 0
    /\ UNCHANGED <<blobs, retained, reader, phase, candidates, ttl, retired, target, pending>>

Pin ==
    /\ ttl = 0 /\ reader = 0
    /\ reader' \in retained
    /\ UNCHANGED <<blobs, retained, writer, phase, candidates, ttl, retired, target, pending>>

Unpin ==
    /\ reader # 0
    /\ reader' = 0
    /\ UNCHANGED <<blobs, retained, writer, phase, candidates, ttl, retired, target, pending>>

Prune ==
    /\ ttl = 0
    /\ \E k \in retained : retained' = retained \ {k}
    /\ UNCHANGED <<blobs, writer, reader, phase, candidates, ttl, retired, target, pending>>

\* The shared mark admits every orphan (zero grace). A writer can
\* publish before the exclusive re-list, including by reusing a blob.
Mark ==
    /\ phase = "idle"
    /\ candidates' = blobs \ retained
    /\ phase' = "marked"
    /\ UNCHANGED <<blobs, retained, writer, reader, ttl, retired, target, pending>>

Acquire ==
    /\ phase = "marked" /\ reader = 0 /\ writer = 0
    /\ ttl' = 2
    /\ phase' = "sweep"
    /\ candidates' = candidates \ retained
    /\ UNCHANGED <<blobs, retained, writer, reader, retired, target, pending>>

Tick ==
    /\ ttl > 0
    /\ ttl' = ttl - 1
    /\ UNCHANGED <<blobs, retained, writer, reader, phase, candidates, retired, target, pending>>

Renew ==
    /\ ttl = 1
    /\ ttl' = 2
    /\ UNCHANGED <<blobs, retained, writer, reader, phase, candidates, retired, target, pending>>

Break ==
    /\ ttl > 0
    /\ ttl' = 0
    /\ UNCHANGED <<blobs, retained, writer, reader, phase, candidates, retired, target, pending>>

\* A retirement PUT can finish after loss. It is harmless on its own.
\* Admission checks the exclusive lease *after* the marker is visible.
Retire ==
    /\ phase = "sweep" /\ target = 0
    /\ \E k \in candidates :
          /\ retired' = IF SkipRetirement THEN retired ELSE retired \cup {k}
          /\ target' = k
    /\ UNCHANGED <<blobs, retained, writer, reader, phase, candidates, ttl, pending>>

Admit ==
    /\ target # 0 /\ ~pending
    /\ ttl > 0 \/ SkipLease
    /\ pending' = TRUE
    /\ UNCHANGED <<blobs, retained, writer, reader, phase, candidates, ttl, retired, target>>

\* The backend can execute the same request repeatedly without any lease.
Retry ==
    /\ pending /\ target \in blobs
    /\ blobs' = blobs \ {target}
    /\ UNCHANGED <<retained, writer, reader, phase, candidates, ttl, retired, target, pending>>

Complete ==
    /\ pending
    /\ blobs' = blobs \ {target}
    /\ candidates' = candidates \ {target}
    /\ pending' = FALSE
    /\ target' = 0
    /\ UNCHANGED <<retained, writer, reader, phase, ttl, retired>>

Abort ==
    /\ phase = "sweep" /\ ttl = 0 /\ ~pending
    /\ phase' = "idle"
    /\ candidates' = {}
    /\ target' = 0
    /\ UNCHANGED <<blobs, retained, writer, reader, ttl, retired, pending>>

Finish ==
    /\ phase = "sweep" /\ ttl > 0 /\ candidates = {}
    /\ phase' = "idle"
    /\ ttl' = 0
    /\ UNCHANGED <<blobs, retained, writer, reader, candidates, retired, target, pending>>

Next == Upload \/ Publish \/ LoseWriter \/ Pin \/ Unpin \/ Prune \/ Mark
        \/ Acquire \/ Tick \/ Renew \/ Break \/ Retire \/ Admit \/ Retry
        \/ Complete \/ Abort \/ Finish

LiveChunks ==
    /\ retained \subseteq blobs
    /\ writer # 0 => writer \in blobs
    /\ reader # 0 => reader \in blobs
=============================================================================
