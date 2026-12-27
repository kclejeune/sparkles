-------------------------- MODULE CommitRecovery --------------------------
EXTENDS Naturals, Sequences

CONSTANTS MaxAttempts, EarlyAck
VARIABLES phase, attempts, wal, seals, digests, fenced, catalog, visible, acked
vars == <<phase, attempts, wal, seals, digests, fenced, catalog, visible, acked>>

\* Sequence indices are commit numbers. Payloads are fresh attempt IDs, so
\* reusing a rolled-back number cannot disguise a different transaction.
Prefix(s, n) == SubSeq(s, 1, n)
Extends(old, new) == Len(old) <= Len(new) /\ Prefix(new, Len(old)) = old

Init ==
    /\ phase = "ready"
    /\ attempts = 0
    /\ wal = <<>>
    /\ seals = <<>>
    /\ digests = <<>>
    /\ fenced = 0
    /\ catalog = <<>>
    /\ visible = <<>>
    /\ acked = <<>>

\* One or two transactions share a fence. A symbolic digest extends the
\* previous annotation, independently of the data in the WAL.
Write ==
    /\ phase \in {"ready", "writing"}
    /\ attempts < MaxAttempts
    /\ Len(wal) < fenced + 2
    /\ phase' = "writing"
    /\ attempts' = attempts + 1
    /\ wal' = Append(wal, attempts + 1)
    /\ seals' = Append(seals, Len(wal) + 1)
    /\ LET parent == IF Len(digests) = 0 THEN <<>> ELSE digests[Len(digests)]
       IN digests' = Append(digests, Append(parent, attempts + 1))
    /\ UNCHANGED <<fenced, catalog, visible, acked>>

Sync ==
    /\ phase = "writing"
    /\ phase' = "synced"
    /\ fenced' = Len(wal)
    /\ UNCHANGED <<attempts, wal, seals, digests, catalog, visible, acked>>

Record ==
    /\ phase = "synced"
    /\ phase' = "recorded"
    /\ catalog' = Append(catalog, seals[Len(catalog) + 1])
    /\ UNCHANGED <<attempts, wal, seals, digests, fenced, visible, acked>>

Publish ==
    /\ phase = "recorded"
    /\ phase' = "published"
    /\ visible' = Append(visible, wal[Len(visible) + 1])
    /\ UNCHANGED <<attempts, wal, seals, digests, fenced, catalog, acked>>

Ack ==
    /\ phase = "published"
    /\ phase' = IF Len(visible) = fenced THEN "ready" ELSE "synced"
    /\ acked' = visible
    /\ UNCHANGED <<attempts, wal, seals, digests, fenced, catalog, visible>>

\* The negative control admits a successful response before the fence.
AckBeforeSync ==
    /\ EarlyAck
    /\ phase = "writing"
    /\ phase' = "premature"
    /\ acked' = wal
    /\ UNCHANGED <<attempts, wal, seals, digests, fenced, catalog, visible>>

\* Complete WAL markers and annotations can persist independently. One
\* additional payload without a complete marker represents a torn frame.
\* commits.bin is rebuildable. The last visible prefix remains as history.
Crash ==
    /\ phase # "down"
    /\ phase' = "down"
    /\ \E m \in fenced..Len(seals), a \in fenced..Len(digests),
          c \in 0..Len(catalog) :
          /\ seals' = Prefix(seals, m)
          /\ digests' = Prefix(digests, a)
          /\ catalog' = Prefix(catalog, c)
          /\ \E d \in m..Len(wal) :
                /\ d <= m + 1
                /\ wal' = Prefix(wal, d)
    /\ UNCHANGED <<attempts, fenced, visible, acked>>

\* Store::open replays the common complete prefix and settles it before
\* accepting the next write. No digest is recomputed to repair a torn tail.
Recover ==
    /\ phase = "down"
    /\ phase' = "ready"
    /\ LET n == IF Len(seals) < Len(digests) THEN Len(seals) ELSE Len(digests)
       IN /\ wal' = Prefix(wal, n)
          /\ seals' = Prefix(seals, n)
          /\ digests' = Prefix(digests, n)
          /\ fenced' = n
          /\ catalog' = catalog \o SubSeq(seals, Len(catalog) + 1, n)
          /\ visible' = Prefix(wal, n)
    /\ UNCHANGED <<attempts, acked>>

Next == Write \/ Sync \/ Record \/ Publish \/ Ack \/ AckBeforeSync \/ Crash \/ Recover

Acknowledged == phase = "ready" => Extends(acked, visible)

IntactPrefix ==
    /\ Extends(visible, wal)
    /\ Len(visible) <= fenced
    /\ fenced <= Len(seals)
    /\ fenced <= Len(digests)
    /\ Len(seals) <= Len(wal)
    /\ Len(catalog) <= fenced
    /\ Extends(catalog, seals)
    /\ \A i \in 1..Len(seals) : seals[i] = i
    /\ \A i \in 1..fenced : digests[i] = Prefix(wal, i)
    /\ phase # "down" => Len(visible) <= Len(catalog)
    /\ phase = "ready" =>
          /\ visible = wal
          /\ Len(visible) = Len(catalog)
          /\ Len(visible) = Len(digests)

\* A restart must retain every complete pair and exclude every partial one.
StepOK ==
    /\ Extends(visible, visible')
    /\ Extends(acked, acked')
    /\ phase = "down" =>
          \A i \in 1..Len(wal) :
              (i <= Len(visible')) <=> (i <= Len(seals) /\ i <= Len(digests))

MonotonicRecovery == [][StepOK]_vars
=============================================================================
