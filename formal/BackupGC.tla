---------------------------- MODULE BackupGC ----------------------------
EXTENDS Naturals

CONSTANTS SkipLease, SkipRetirement, SkipClaim, AllowRetry
VARIABLES blobs, retained, writer, publishing, reader, phase, candidates, ttl, retired, target, pending, delayed

\* Three content addresses. Each manifest names one address. A writer
\* must hold a shared lease through admission of its manifest PUT. A
\* reader can outlive the manifest. Zero denotes an absent shared lease.
\* Address 4 is the second generation of content 2. Bound the other
\* contents to one generation each. A retired address is never allocated
\* again, even if a retry outlives its original delete response.
Keys == (IF 2 \in retired THEN 1..4 ELSE 1..3) \ retired
Init ==
    /\ blobs = {}
    /\ retained = {}
    /\ writer = 0
    /\ publishing = 0
    /\ delayed = 0
    /\ reader = 0
    /\ phase = "idle"
    /\ candidates = {}
    /\ ttl = 0
    /\ retired = {}
    /\ target = 0
    /\ pending = FALSE

Upload ==
    /\ ttl = 0 /\ writer = 0 /\ publishing = 0
    /\ \E k \in Keys :
          /\ writer' = k
          /\ blobs' = blobs \cup {k}
    /\ UNCHANGED <<retained, publishing, reader, phase, candidates, ttl, retired, target, pending, delayed>>

\* A unique durable claim precedes the last shared-lease check. Losing
\* the lease before that check cannot admit a PUT. Once admitted, the
\* PUT may finish without its lease, including during an exclusive sweep.
AdmitPublish ==
    /\ writer # 0 /\ publishing = 0
    /\ publishing' = writer
    /\ UNCHANGED <<blobs, retained, writer, reader, phase, candidates, ttl, retired, target, pending, delayed>>

\* Both the application and the HTTP transport refuse to resend this PUT.
\* An ambiguous outcome leaves the claim in place. Model its eventual
\* completion with immediate cleanup, the least protection for the blob.
Publish ==
    /\ publishing # 0
    /\ retained' = retained \cup {publishing}
    /\ publishing' = 0
    /\ writer' = 0
    /\ UNCHANGED <<blobs, reader, phase, candidates, ttl, retired, target, pending, delayed>>

\* Fault: the retry succeeds and releases the claim, but the original
\* request can still complete once pruning makes the name available.
RetryPublish ==
    /\ AllowRetry /\ publishing # 0 /\ delayed = 0
    /\ delayed' = publishing
    /\ retained' = retained \cup {publishing}
    /\ publishing' = 0
    /\ writer' = 0
    /\ UNCHANGED <<blobs, reader, phase, candidates, ttl, retired, target, pending>>

LatePublish ==
    /\ delayed # 0 /\ delayed \notin retained
    /\ retained' = retained \cup {delayed}
    /\ delayed' = 0
    /\ UNCHANGED <<blobs, writer, publishing, reader, phase, candidates, ttl, retired, target, pending>>

LoseWriter ==
    /\ writer # 0
    /\ writer' = 0
    /\ UNCHANGED <<blobs, retained, publishing, reader, phase, candidates, ttl, retired, target, pending, delayed>>

Pin ==
    /\ ttl = 0 /\ reader = 0
    /\ reader' \in retained
    /\ UNCHANGED <<blobs, retained, writer, publishing, phase, candidates, ttl, retired, target, pending, delayed>>

Unpin ==
    /\ reader # 0
    /\ reader' = 0
    /\ UNCHANGED <<blobs, retained, writer, publishing, phase, candidates, ttl, retired, target, pending, delayed>>

Prune ==
    /\ ttl = 0
    /\ \E k \in retained : retained' = retained \ {k}
    /\ UNCHANGED <<blobs, writer, publishing, reader, phase, candidates, ttl, retired, target, pending, delayed>>

\* The shared mark admits every orphan (zero grace). A writer can
\* publish before the exclusive re-list, including by reusing a blob.
Mark ==
    /\ phase = "idle"
    /\ candidates' = blobs \ retained
    /\ phase' = "marked"
    /\ UNCHANGED <<blobs, retained, writer, publishing, reader, ttl, retired, target, pending, delayed>>

Acquire ==
    /\ phase = "marked" /\ reader = 0 /\ writer = 0
    /\ ttl' = 2
    /\ phase' = "claims"
    /\ candidates' = IF SkipClaim THEN candidates ELSE candidates \ {publishing}
    /\ UNCHANGED <<blobs, retained, writer, publishing, reader, retired, target, pending, delayed>>

\* Read claims before visible manifests so publication between the two
\* observations cannot disappear from both. Claims never expire with a lease.
Relist ==
    /\ phase = "claims"
    /\ phase' = "sweep"
    /\ candidates' = candidates \ retained
    /\ UNCHANGED <<blobs, retained, writer, publishing, reader, ttl, retired, target, pending, delayed>>

Tick ==
    /\ ttl > 0
    /\ ttl' = ttl - 1
    /\ UNCHANGED <<blobs, retained, writer, publishing, reader, phase, candidates, retired, target, pending, delayed>>

Renew ==
    /\ ttl = 1
    /\ ttl' = 2
    /\ UNCHANGED <<blobs, retained, writer, publishing, reader, phase, candidates, retired, target, pending, delayed>>

Break ==
    /\ ttl > 0
    /\ ttl' = 0
    /\ UNCHANGED <<blobs, retained, writer, publishing, reader, phase, candidates, retired, target, pending, delayed>>

\* A retirement PUT can finish after loss. It is harmless on its own.
\* Admission checks the exclusive lease *after* the marker is visible.
Retire ==
    /\ phase = "sweep" /\ target = 0
    /\ \E k \in candidates :
          /\ retired' = IF SkipRetirement THEN retired ELSE retired \cup {k}
          /\ target' = k
    /\ UNCHANGED <<blobs, retained, writer, publishing, reader, phase, candidates, ttl, pending, delayed>>

Admit ==
    /\ target # 0 /\ ~pending
    /\ ttl > 0 \/ SkipLease
    /\ pending' = TRUE
    /\ UNCHANGED <<blobs, retained, writer, publishing, reader, phase, candidates, ttl, retired, target, delayed>>

\* The backend can execute the same request repeatedly without any lease.
Retry ==
    /\ pending /\ target \in blobs
    /\ blobs' = blobs \ {target}
    /\ UNCHANGED <<retained, writer, publishing, reader, phase, candidates, ttl, retired, target, pending, delayed>>

Complete ==
    /\ pending
    /\ blobs' = blobs \ {target}
    /\ candidates' = candidates \ {target}
    /\ pending' = FALSE
    /\ target' = 0
    /\ UNCHANGED <<retained, writer, publishing, reader, phase, ttl, retired, delayed>>

Abort ==
    /\ phase = "sweep" /\ ttl = 0 /\ ~pending
    /\ phase' = "idle"
    /\ candidates' = {}
    /\ target' = 0
    /\ UNCHANGED <<blobs, retained, writer, publishing, reader, ttl, retired, pending, delayed>>

Finish ==
    /\ phase = "sweep" /\ ttl > 0 /\ candidates = {}
    /\ phase' = "idle"
    /\ ttl' = 0
    /\ UNCHANGED <<blobs, retained, writer, publishing, reader, candidates, retired, target, pending, delayed>>

Next == Upload \/ AdmitPublish \/ Publish \/ LoseWriter \/ Pin \/ Unpin \/ Prune \/ Mark
        \/ Acquire \/ Relist \/ Tick \/ Renew \/ Break \/ Retire \/ Admit \/ Retry
        \/ Complete \/ Abort \/ Finish \/ RetryPublish \/ LatePublish

LiveChunks ==
    /\ retained \subseteq blobs
    /\ writer # 0 => writer \in blobs
    /\ reader # 0 => reader \in blobs
=============================================================================
