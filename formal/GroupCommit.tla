--------------------------- MODULE GroupCommit ---------------------------
EXTENDS Naturals, Sequences

CONSTANTS Limit, BadTicket
VARIABLES queued, sealed, stage, wal, durable, publishing, visible, acked,
          refused, mode
vars == <<queued, sealed, stage, wal, durable, publishing, visible, acked,
          refused, mode>>

\* Ticket numbers identify unique payloads. Each counter is the last
\* ticket of a prefix. Only the syncing stage owns the WAL tail.
Order(n) == [i \in 1..n |-> i]
Init ==
    /\ queued = 0 /\ sealed = 0 /\ stage = "idle" /\ wal = <<>>
    /\ durable = 0 /\ publishing = 0 /\ visible = <<>> /\ acked = <<>>
    /\ refused = {} /\ mode = "up"

Enqueue ==
    /\ mode = "up" /\ queued < Limit
    /\ queued' = queued + 1
    /\ UNCHANGED <<sealed, stage, wal, durable, publishing, visible,
                   acked, refused, mode>>

Seal ==
    /\ mode = "up" /\ stage = "idle" /\ queued > sealed
    /\ sealed' = queued /\ stage' = "sealed"
    /\ UNCHANGED <<queued, wal, durable, publishing, visible, acked, refused, mode>>

Write ==
    /\ mode = "up" /\ stage = "sealed"
    /\ wal' = wal \o SubSeq(Order(sealed), durable + 1, sealed)
    /\ stage' = "written"
    /\ UNCHANGED <<queued, sealed, durable, publishing, visible, acked, refused, mode>>

Sync ==
    /\ mode = "up" /\ stage = "written"
    /\ durable' = sealed /\ stage' = "synced"
    /\ UNCHANGED <<queued, sealed, wal, publishing, visible, acked, refused, mode>>

\* A synced leader waits for the preceding publisher's final ticket.
Handoff ==
    /\ mode = "up" /\ stage = "synced" /\ Len(acked) = publishing
    /\ publishing' = sealed /\ stage' = "idle"
    /\ UNCHANGED <<queued, sealed, wal, durable, visible, acked, refused, mode>>

Publish ==
    /\ mode \in {"up", "poisoned"}
    /\ Len(visible) < publishing /\ visible = acked
    /\ visible' = Append(visible, wal[Len(visible) + 1])
    /\ UNCHANGED <<queued, sealed, stage, wal, durable, publishing, acked, refused, mode>>

Ack ==
    /\ mode \in {"up", "poisoned"} /\ Len(acked) < Len(visible)
    /\ acked' = visible
    /\ UNCHANGED <<queued, sealed, stage, wal, durable, publishing, visible, refused, mode>>

\* Both errors revoke the syncing and queued tickets, never those of
\* the older publisher. A torn frame contributes no complete payload.
Fail ==
    /\ mode = "up"
    /\ refused' = (durable + 1)..queued
    /\ mode' = "poisoned"
    /\ UNCHANGED <<queued, sealed, stage, durable, publishing, visible, acked>>

PartialWrite ==
    /\ stage = "sealed" /\ Fail
    /\ \E n \in durable..(sealed - 1) :
          wal' = wal \o SubSeq(Order(sealed), durable + 1, n)

SyncError ==
    /\ stage = "written" /\ Fail
    /\ UNCHANGED wal

\* Negative control: completion of the older publisher wakes the
\* failed batch as successful too.
AckFailed ==
    /\ BadTicket /\ mode = "poisoned" /\ stage = "written"
    /\ publishing > 0 /\ Len(acked) = publishing
    /\ acked' = wal
    /\ UNCHANGED <<queued, sealed, stage, wal, durable, publishing, visible, refused, mode>>

Crash ==
    /\ mode \in {"up", "poisoned"}
    /\ mode' = "down"
    /\ \E n \in durable..Len(wal) : wal' = SubSeq(wal, 1, n)
    /\ UNCHANGED <<queued, sealed, stage, durable, publishing, visible, acked, refused>>

Recover ==
    /\ mode = "down"
    /\ visible' = wal /\ mode' = "recovered"
    /\ UNCHANGED <<queued, sealed, stage, wal, durable, publishing, acked, refused>>

Done == mode = "recovered" /\ UNCHANGED vars
Next == Enqueue \/ Seal \/ Write \/ Sync \/ Handoff \/ Publish \/ Ack
        \/ PartialWrite \/ SyncError \/ AckFailed \/ Crash \/ Recover \/ Done

TicketSafety ==
    /\ Len(acked) <= durable
    /\ acked = SubSeq(visible, 1, Len(acked))
    /\ \A i \in 1..Len(acked) : acked[i] \notin refused

IntactPrefix ==
    /\ wal = Order(Len(wal))
    /\ Len(wal) >= durable
    /\ visible = SubSeq(wal, 1, Len(visible))
    /\ IF mode = "recovered" THEN visible = wal
       ELSE Len(visible) <= publishing /\ publishing <= durable

Preserved == [][acked = SubSeq(acked', 1, Len(acked))
                /\ visible = SubSeq(visible', 1, Len(visible))
                /\ (mode = "down" => visible' = wal)]_vars
=============================================================================
